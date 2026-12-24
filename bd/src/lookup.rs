//! Search results for Alfred script filters and the live lookup UI.
use crate::cache::{blank_page, pack_rev, read_definition, PageCache};
use crate::dict;
use crate::index::{DocView, Index, ShownView};
use crate::item::{self, Sel};
use crate::jobs;
use crate::pack::{open_paired, Paired};
use crate::query::{self, Hit};
use crate::retry::{migrate_crashed, setup_attempt, MIGRATE_RETRY_SECS};
use crate::scope::{parse_scope, search_order};
use crate::store::{
    check_writable, imported_dicts, imported_ids, is_safe_id, modified_within, try_lock_exclusive,
    DataDir, DictRef, Job,
};
use crate::text::content_hash;
use crate::text::unescape_entities;
use anyhow::{bail, Result};
use rayon::prelude::*;
use serde_json::{json, Value};
use std::fs::File;
use std::path::Path;

pub use crate::cache::prune as prune_cache;

const LIMIT: usize = 9;

const DAMAGED: (&str, &str) = (
    "A search index is damaged",
    "It is being rebuilt: run lookup again in a moment",
);

/// A dictionary with its opened index and pack.
#[derive(Debug)]
struct Opened {
    dict: DictRef,
    index: Index,
    pack: File,
}

/// A result row for an entry whose definition cannot be offered, saying why.
fn unavailable(d: &DocView<'_>, why: &str) -> Value {
    json!({"title": unescape_entities(d.title), "subtitle": why, "valid": false})
}

fn item_json(
    sel: &Sel,
    pages: &PageCache<'_>,
    id: &str,
    pack: &File,
    d: &DocView<'_>,
    shown: &ShownView<'_>,
    label: Option<&str>,
) -> Value {
    let Ok(html) = read_definition(pack, d) else {
        return unavailable(d, "Definition unavailable (try again)");
    };
    // without its page Alfred has nothing current to preview or open
    let path = match pack_rev(pack).and_then(|rev| pages.materialize(id, &rev, d, &html)) {
        Ok(p) => p.to_string_lossy().into_owned(),
        Err(e) => return unavailable(d, &format!("Couldn't save the definition page: {e:#}")),
    };
    // the index's precomputed line, unless it was derived from other bytes or is itself damaged
    let (sub, pron) = if shown.hash == item::seal(content_hash(&html), shown.subtitle, shown.pron) {
        (shown.subtitle.to_string(), shown.pron.to_string())
    } else {
        item::display(sel, &String::from_utf8_lossy(&html))
    };
    let subtitle = match label {
        Some(l) => format!("[{l}] {sub}"),
        None => sub,
    };
    let title = unescape_entities(d.title);
    let mut item = json!({"title": title, "subtitle": subtitle, "arg": path, "quicklookurl": path});
    if !pron.is_empty() {
        item["mods"] = json!({"cmd": {"arg": pron, "subtitle": format!("🗣 {pron}")}});
    }
    item
}

/// Convert the shared lookup results into one Alfred UI action.
pub fn ui_action(data: Option<&DataDir>, query: &str, result: &Value) -> Value {
    let items = result["items"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let messages = items.iter().filter(|item| item["valid"] == false).count();
    let blank = if messages > 0 || items.is_empty() {
        data.and_then(|data| blank_page(data).ok())
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_default()
    } else {
        String::new()
    };
    let mut definitions = LIMIT.saturating_sub(messages);
    let mut rows = Vec::with_capacity(items.len().min(LIMIT));
    for item in items {
        if rows.len() == LIMIT {
            break;
        }
        if item["valid"] != false {
            if definitions == 0 {
                continue;
            }
            definitions -= 1;
        }
        let open = item["arg"].as_str().unwrap_or_default();
        let page = if open.is_empty() {
            blank.as_str()
        } else {
            open
        };
        rows.push(json!({
            "uid": format!("row-{}", rows.len() + 1),
            "title.text": item["title"],
            "subtitle.text": item["subtitle"],
            "page": page,
            "open": open,
            "pron": item["mods"]["cmd"]["arg"].as_str().unwrap_or_default()
        }));
    }
    let preview = rows
        .first()
        .and_then(|row| row["page"].as_str())
        .unwrap_or(&blank);
    let pulse = match result["rerun"].as_u64() {
        Some(secs) => {
            json!({"src": "./ui.sh", "args": ["{var:bd_query}"], "intervalmode": "regular", "interval": secs})
        }
        None => json!({"interval": 0}),
    };
    let mut ids = json!({
        "results": {"data": {"type": "basic", "src": rows}, "select": "row-1"}
    });
    if !preview.is_empty() {
        ids["preview"] = json!({"src": preview});
    }
    json!({
        "variables": {"bd_query": query},
        "update": {"ids": ids},
        "pulse": pulse
    })
}

/// A script-filter result that only shows a message.
fn message(title: &str, subtitle: &str) -> Value {
    json!({"items": [{"title": title, "subtitle": subtitle, "valid": false}]})
}

/// A message that asks Alfred to run the script filter again in `secs` seconds.
fn message_rerun(title: &str, subtitle: &str, secs: u8) -> Value {
    let mut v = message(title, subtitle);
    v["rerun"] = json!(secs);
    v
}

/// Run `f`, turning a panic (a corrupt index) into `None`.
fn guarded<T>(f: impl FnOnce() -> T) -> Option<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).ok()
}

/// The row `render` builds for entry `d`, or an "unavailable" row if rendering panics, so a hit
/// never vanishes silently.
fn render_row(d: &DocView<'_>, render: impl FnOnce() -> Value) -> Value {
    guarded(render).unwrap_or_else(|| unavailable(d, "This definition could not be shown"))
}

/// Delete the damaged index `index` so the next lookup rebuilds it from the pack; left alone while
/// a writer holds the dictionary, or once a writer has already replaced it with a new one.
fn discard_index(data: &DataDir, id: &str, index: &Index) {
    if let Ok(Some(_lock)) = try_lock_exclusive(&data.dict_lock(id)) {
        if index.is_file_at(&data.index(id)) {
            let _ = std::fs::remove_file(data.index(id));
        }
    }
}

/// The message shown when lock files cannot be created in the data folder.
fn unwritable(e: &anyhow::Error) -> Value {
    message(
        "The workflow data folder is not writable",
        &format!("{e:#}"),
    )
}

/// Search one dictionary with the same pairing check and background repair as combined lookup.
pub fn search_dict(data: &DataDir, wf_dir: &Path, id: &str, q: &str) -> Result<Value> {
    search_dict_with(data, wf_dir, id, q, &jobs::spawn, &query::search)
}

fn search_dict_with(
    data: &DataDir,
    wf_dir: &Path,
    id: &str,
    q: &str,
    spawn: Spawn<'_>,
    search: Search<'_>,
) -> Result<Value> {
    if !is_safe_id(id) {
        bail!("'{id}' is not a dictionary id");
    }
    if let Err(e) = check_writable(data) {
        return Ok(unwritable(&e));
    }
    if !imported_ids(data)?.iter().any(|imported| imported == id) {
        return Ok(message(
            "This dictionary is not imported",
            "Import it with .dict-import",
        ));
    }
    let dict = DictRef {
        title: String::new(),
        id: id.to_string(),
    };
    let (opened, broken) = open_indexes(data, std::slice::from_ref(&dict));
    if !broken.is_empty() {
        let mut result = json!({ "items": [] });
        let status = upgrade_status(data);
        let repair = start_repair(data, spawn);
        attach_repair_notice(&mut result, repair, Cause::Upgrade, status);
        return Ok(result);
    }
    if opened.is_empty() {
        return Ok(message(
            "This dictionary's files are missing",
            "Re-import it with .dict-import",
        ));
    }
    let (mut result, damaged) = search_all(data, wf_dir, &opened, q, Labels::Hide, search)?;
    if damaged {
        attach_repair_notice(&mut result, start_repair(data, spawn), Cause::Damage, None);
    }
    Ok(result)
}

/// How one index is searched; replaced in tests to simulate a damaged index.
type Search<'a> = &'a dyn Fn(&Index, &str, usize) -> Vec<Hit>;

/// Whether merged results name the dictionary they came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Labels {
    Show,
    Hide,
}

/// Order merged hits best first, across dictionaries.
fn order_hits(all: &mut [(usize, Hit)]) {
    // tier and title length (key >> 32) first, then dictionary order, then the in-dictionary key
    all.sort_by_key(|(i, h)| (std::cmp::Reverse(h.key >> 32), *i, std::cmp::Reverse(h.key)));
}

/// One merged result list across several opened dictionaries, in search order, and whether an
/// index turned out damaged (it is then deleted, for the caller to start its rebuild).
fn search_all(
    data: &DataDir,
    wf_dir: &Path,
    opened: &[Opened],
    q: &str,
    labels: Labels,
    search: Search<'_>,
) -> Result<(Value, bool)> {
    let mut all: Vec<(usize, Hit)> = vec![];
    let mut damaged = false;
    for (i, o) in opened.iter().enumerate() {
        match guarded(|| search(&o.index, q, LIMIT)) {
            Some(hits) => all.extend(hits.into_iter().map(|h| (i, h))),
            None => {
                discard_index(data, &o.dict.id, &o.index);
                damaged = true;
            }
        }
    }
    order_hits(&mut all);
    all.truncate(LIMIT);
    let sel = Sel::new()?;
    let pages = PageCache::new(data, wf_dir);
    let render = |(i, h): &(usize, Hit)| {
        let o = &opened[*i];
        let d = o.index.doc(h.doc);
        render_row(&d, || {
            item_json(
                &sel,
                &pages,
                &o.dict.id,
                &o.pack,
                &d,
                &o.index.shown(h.doc),
                (labels == Labels::Show).then_some(o.dict.title.as_str()),
            )
        })
    };
    // rows wait mostly on the file system, so they are built side by side (in order of `all`)
    let items = map_rows(&all, render, row_pool(all.len()).as_ref());
    Ok((json!({ "items": items }), damaged))
}

/// A pool with a thread per row (at most `LIMIT`), or none for fewer than two rows or if the
/// threads cannot start.
fn row_pool(rows: usize) -> Option<rayon::ThreadPool> {
    if rows < 2 {
        return None;
    }
    rayon::ThreadPoolBuilder::new()
        .num_threads(rows.min(LIMIT))
        .build()
        .ok()
}

/// `f` over `items` in order: on `pool` when there is one, else one after another.
fn map_rows<T: Sync, R: Send>(
    items: &[T],
    f: impl Fn(&T) -> R + Sync + Send,
    pool: Option<&rayon::ThreadPool>,
) -> Vec<R> {
    match pool {
        Some(pool) => pool.install(|| items.par_iter().map(&f).collect()),
        None => items.iter().map(f).collect(),
    }
}

/// What a job does when lookup asks for it; replaced in tests so no process starts.
type Spawn<'a> = &'a dyn Fn(&DataDir, Job);

/// The single `lookup` script filter: every imported dictionary, merged by
/// relevance. The first run imports the built-in dictionary and thesaurus.
pub fn lookup(data: &DataDir, wf_dir: &Path, query: &str) -> Result<Value> {
    lookup_with(data, wf_dir, query, &jobs::spawn, &query::search)
}

fn lookup_with(
    data: &DataDir,
    wf_dir: &Path,
    query: &str,
    spawn: Spawn<'_>,
    search: Search<'_>,
) -> Result<Value> {
    if let Err(e) = check_writable(data) {
        return Ok(unwritable(&e));
    }
    let dicts = imported_dicts(data)?;
    if let Some(waiting) = first_run(data, &dicts, spawn) {
        return Ok(waiting);
    }

    // Each index is opened once; one that won't open but has data (an older version's, or damaged)
    // is rebuilt without holding up the others.
    let (mut indexes, broken) = open_indexes(data, &dicts);
    // read before a repair is started, so the lock probe cannot turn the new job away
    let status = (!broken.is_empty()).then(|| upgrade_status(data)).flatten();
    let repair = (!broken.is_empty()).then(|| start_repair(data, spawn));

    let (scope, word) = parse_scope(query);
    let chosen = search_order(&dicts, scope);
    let (mut result, damaged) = if word.is_empty() {
        let m = message(
            "Look up a word",
            "Type a word, or d: word (dictionary only) / t: word (thesaurus only)",
        );
        (m, false)
    } else if chosen.is_empty() {
        let m = message(
            "Nothing imported for that scope",
            "Try without the d: / t: prefix",
        );
        (m, false)
    } else {
        let missing: Vec<Value> = chosen
            .iter()
            .filter(|d| !indexes.iter().any(|o| o.dict == **d) && !broken.contains(d))
            .map(missing_row)
            .collect();
        let picked: Vec<Opened> = chosen
            .iter()
            .filter_map(|d| {
                let at = indexes.iter().position(|o| &o.dict == d)?;
                Some(indexes.swap_remove(at))
            })
            .collect();
        let (mut result, damaged) = search_all(data, wf_dir, &picked, word, Labels::Show, search)?;
        if let Some(items) = result["items"].as_array_mut() {
            items.extend(missing);
        }
        (result, damaged)
    };
    // an index found damaged while searching is rebuilt now, not on some later lookup
    let cause = if repair.is_some() {
        Cause::Upgrade
    } else {
        Cause::Damage
    };
    if let Some(repair) = repair.or_else(|| damaged.then(|| start_repair(data, spawn))) {
        attach_repair_notice(&mut result, repair, cause, status);
    }
    Ok(result)
}

/// The row for a registered dictionary that has no data to search or rebuild from.
fn missing_row(d: &DictRef) -> Value {
    let how = if dict::is_builtin(&d.id) {
        "It is set up again when macOS has it; .dict-import also re-imports it"
    } else {
        "Re-import it with .dict-import"
    };
    let title = format!("{}: files are missing", d.title);
    json!({"title": title, "subtitle": how, "valid": false})
}

/// A job's status older than this is left over from an earlier run.
const STATUS_FRESH_SECS: u64 = 60;

/// The last line a running job recorded, for the subtitle of the row that waits for it.
fn job_status(data: &DataDir) -> Option<String> {
    let file = data.file("progress.txt");
    if !modified_within(&file, STATUS_FRESH_SECS) {
        return None;
    }
    let text = std::fs::read_to_string(file).ok()?;
    let line = text.trim();
    (!line.is_empty()).then(|| line.to_string())
}

/// The status of a dictionary upgrade that is running now.
fn upgrade_status(data: &DataDir) -> Option<String> {
    Job::Migrate
        .is_running(data)
        .then(|| job_status(data))
        .flatten()
}

/// While setup runs, or has just been (re)started, the message to show instead of results.
fn first_run(data: &DataDir, dicts: &[DictRef], spawn: Spawn<'_>) -> Option<Value> {
    let setup_running = Job::Setup.is_running(data);
    let setting_up = || {
        let status = setup_running.then(|| job_status(data)).flatten();
        message_rerun(
            "Setting up the dictionary and thesaurus (first run)…",
            status
                .as_deref()
                .unwrap_or("This takes a few seconds; results appear automatically"),
            1,
        )
    };
    if setup_running && dicts.is_empty() {
        return Some(setting_up());
    }
    if setup_running || crate::setup::done(data, dicts.iter().map(|d| d.id.as_str())) {
        return None;
    }
    let failure = std::fs::read_to_string(Job::Setup.failed_path(data))
        .ok()
        .map(|t| t.trim().to_string());
    let due = setup_attempt(data, !dicts.is_empty()).is_some();
    if due {
        spawn(data, Job::Setup);
    }
    if !dicts.is_empty() {
        return None;
    }
    Some(match failure {
        Some(why) if !due => message("Couldn't set up the built-in dictionaries", &why),
        _ => setting_up(),
    })
}

/// The dictionaries whose index opens, and those that don't but still have data to rebuild from.
fn open_indexes(data: &DataDir, dicts: &[DictRef]) -> (Vec<Opened>, Vec<DictRef>) {
    let mut opened = vec![];
    let mut broken = vec![];
    for d in dicts {
        match open_paired(data, &d.id) {
            Some(Paired { index, pack }) => opened.push(Opened {
                dict: d.clone(),
                index,
                pack,
            }),
            None if data.pack(&d.id).exists() || data.legacy_html(&d.id).is_dir() => {
                broken.push(d.clone());
            }
            None => {}
        }
    }
    (opened, broken)
}

/// What the user is told about the rebuild of broken indexes.
#[derive(Debug, PartialEq)]
enum Repair {
    Running,
    Failed(String),
}

/// Start the upgrade of broken indexes, unless one failed recently (then say why, and retry later).
fn start_repair(data: &DataDir, spawn: Spawn<'_>) -> Repair {
    let failed = Job::Migrate.failed_path(data);
    match std::fs::read_to_string(&failed) {
        Ok(why) if modified_within(&failed, MIGRATE_RETRY_SECS) => {
            return Repair::Failed(why.trim().to_string());
        }
        _ => {}
    }
    if migrate_crashed(data) {
        return Repair::Failed("The upgrade stopped before it finished".to_string());
    }
    spawn(data, Job::Migrate);
    Repair::Running
}

/// Why indexes are being rebuilt: an older format or pack mismatch found on opening, or damage
/// found while searching.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cause {
    Upgrade,
    Damage,
}

/// Add the rebuild notice to a result: its own screen when nothing else is shown, else a last row.
fn attach_repair_notice(result: &mut Value, repair: Repair, cause: Cause, status: Option<String>) {
    let (title, subtitle) = match (&repair, cause) {
        (Repair::Running, Cause::Upgrade) => (
            "Upgrading your dictionaries (one time)…".to_string(),
            status.unwrap_or_else(|| "Other dictionaries search meanwhile".to_string()),
        ),
        (Repair::Running, Cause::Damage) => (DAMAGED.0.to_string(), DAMAGED.1.to_string()),
        (Repair::Failed(why), _) => (
            "Upgrading a dictionary failed".to_string(),
            format!(
                "{why}. Details are in import.log in the workflow data folder; if it keeps \
                 failing, re-import the dictionary with .dict-import"
            ),
        ),
    };
    let Some(items) = result["items"].as_array_mut() else {
        return;
    };
    let only_message = items.iter().all(|i| i["valid"] == false);
    items.push(json!({"title": title, "subtitle": subtitle, "valid": false}));
    if repair == Repair::Running && only_message {
        result["rerun"] = json!(2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::page_path;
    use crate::index::Builder;
    use crate::item::{DocRec, Prepared};
    use crate::pack::{index_ok, pack_and_index, single_definition_pack};
    use crate::store::register_dict;
    use std::cell::RefCell;
    use std::time::{Duration, SystemTime};

    fn temp() -> DataDir {
        DataDir::create(std::env::temp_dir().join(format!("bd-lookup-{}", uuid::Uuid::new_v4())))
            .unwrap()
    }

    /// One-document index for dictionary `id` and its open pack; the definition is `pack` if
    /// given, else the pack holds bytes that are not a definition.
    fn one_doc(data: &DataDir, id: &str, pack: Option<&[u8]>) -> (Index, File) {
        std::fs::create_dir_all(data.dict_dir(id)).unwrap();
        let (bytes, off, len, start, size) = match pack {
            Some(html) => single_definition_pack(html),
            None => (vec![0u8; 10], 0, 10, 0, 0),
        };
        std::fs::write(data.pack(id), bytes).unwrap();
        let mut b = Builder::new();
        b.add(&Prepared {
            rec: DocRec {
                title: "word".into(),
                forms: String::new(),
                name: "n0.html".into(),
                off,
                len,
                start,
                size,
            },
            full_terms: vec![],
            shown: Default::default(),
        });
        b.finish(data.index(id)).unwrap();
        (
            Index::open(data.index(id)).unwrap(),
            File::open(data.pack(id)).unwrap(),
        )
    }

    const HELLO: &[u8] = br#"<d:entry d:title="word">hello</d:entry>"#;

    #[test]
    fn ui_rows_keep_the_result_actions_and_start_the_preview() {
        let out = ui_action(
            None,
            "word",
            &json!({"items": [{
                "title": "word",
                "subtitle": "[D] a definition",
                "arg": "/a path/w.html",
                "mods": {"cmd": {"arg": "wɜrd"}}
            }]}),
        );
        let ids = &out["update"]["ids"];
        assert_eq!(
            ids["results"]["data"],
            json!({"type": "basic", "src": [{
                "uid": "row-1",
                "title.text": "word",
                "subtitle.text": "[D] a definition",
                "page": "/a path/w.html",
                "open": "/a path/w.html",
                "pron": "wɜrd"
            }]}),
        );
        assert_eq!(ids["results"]["select"], "row-1");
        assert_eq!(ids["preview"]["src"], "/a path/w.html");
        assert_eq!(out["pulse"], json!({"interval": 0}));
    }

    #[test]
    fn ui_messages_show_a_blank_page_and_pulse_with_the_latest_query() {
        let data = temp();
        let out = ui_action(
            Some(&data),
            "word",
            &message_rerun("Waiting", "Progress", 2),
        );
        assert_eq!(out["variables"], json!({"bd_query": "word"}));
        let ids = &out["update"]["ids"];
        let row = &ids["results"]["data"]["src"][0];
        assert_eq!(row["title.text"], "Waiting");
        assert_eq!(row["subtitle.text"], "Progress");
        assert_eq!(row["open"], "");
        assert_eq!(row["pron"], "");
        assert_eq!(ids["preview"]["src"], row["page"]);
        let page = Path::new(row["page"].as_str().unwrap());
        assert!(page.starts_with(data.cache()));
        assert!(std::fs::read_to_string(page)
            .unwrap()
            .contains("<body></body>"));
        assert_eq!(
            out["pulse"],
            json!({"src": "./ui.sh", "args": ["{var:bd_query}"], "intervalmode": "regular", "interval": 2}),
        );

        let out = ui_action(
            None,
            "new word",
            &message("Error", "Data folder unavailable"),
        );
        assert_eq!(out["variables"], json!({"bd_query": "new word"}));
        assert_eq!(
            out["update"]["ids"]["results"]["data"]["src"][0]["page"],
            ""
        );
        assert!(out["update"]["ids"].get("preview").is_none());
        assert_eq!(out["pulse"], json!({"interval": 0}));
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn ui_keeps_repair_messages_within_the_row_limit() {
        let mut items = vec![json!({"title": "word", "arg": "/word.html"}); LIMIT];
        items.push(json!({"title": "Index repair", "valid": false}));
        let out = ui_action(None, "word", &json!({"items": items}));
        let rows = out["update"]["ids"]["results"]["data"]["src"]
            .as_array()
            .unwrap();
        assert_eq!(rows.len(), LIMIT);
        assert_eq!(rows[LIMIT - 1]["title.text"], "Index repair");
    }

    #[test]
    fn index_ok_checks_the_recorded_pack_length() {
        let data = temp();
        std::fs::create_dir_all(data.dict_dir("d")).unwrap();
        std::fs::write(data.pack("d"), [0u8; 30]).unwrap();
        let build = |pack_len: Option<u64>| {
            let mut b = Builder::new();
            if let Some(l) = pack_len {
                b.set_pack_len(l);
            }
            b.finish(data.index("d")).unwrap();
        };
        build(Some(30));
        assert!(index_ok(&data, "d"));
        build(Some(31));
        assert!(!index_ok(&data, "d"));
        // an index that records no pack length is still accepted
        build(None);
        assert!(index_ok(&data, "d"));
    }

    #[test]
    fn script_filter_rows_keep_quicklook_and_pronunciation_without_option_return() {
        let data = temp();
        let (ix, pack) = one_doc(&data, "d1", Some(HELLO));
        let v = item_json(
            &Sel::new().unwrap(),
            &PageCache::new(&data, data.path()),
            "d1",
            &pack,
            &ix.doc(0),
            &ix.shown(0),
            None,
        );
        assert!(v["mods"].get("alt").is_none());
        assert_eq!(v["quicklookurl"], v["arg"]);
        let ipa =
            r#"<d:entry d:title="word"><span d:prn="IPA" class="ph t_IPA">wɜrd</span></d:entry>"#
                .as_bytes();
        let (ix, pack) = one_doc(&data, "d2", Some(ipa));
        let v = item_json(
            &Sel::new().unwrap(),
            &PageCache::new(&data, data.path()),
            "d2",
            &pack,
            &ix.doc(0),
            &ix.shown(0),
            None,
        );
        assert!(v["mods"].get("alt").is_none());
        assert_eq!(v["mods"]["cmd"]["arg"], "wɜrd");
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn unreadable_definition_is_not_cached() {
        let data = temp();
        let (ix, pack) = one_doc(&data, "d1", None);
        let v = item_json(
            &Sel::new().unwrap(),
            &PageCache::new(&data, data.path()),
            "d1",
            &pack,
            &ix.doc(0),
            &ix.shown(0),
            None,
        );
        assert_eq!(v["title"], "word");
        assert_eq!(v["valid"], false);
        assert!(!page_path(&data, "d1", &pack_rev(&pack).unwrap(), "n0.html").exists());
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn readable_definition_is_cached() {
        let data = temp();
        let (ix, pack) = one_doc(&data, "d1", Some(HELLO));
        let v = item_json(
            &Sel::new().unwrap(),
            &PageCache::new(&data, data.path()),
            "d1",
            &pack,
            &ix.doc(0),
            &ix.shown(0),
            None,
        );
        let path = page_path(&data, "d1", &pack_rev(&pack).unwrap(), "n0.html");
        assert_eq!(v["arg"], path.to_string_lossy().as_ref());
        assert!(std::fs::read_to_string(&path).unwrap().contains("hello"));
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn a_stale_cached_page_is_rewritten() {
        let data = temp();
        let (ix, pack) = one_doc(&data, "d1", Some(HELLO));
        let path = page_path(&data, "d1", &pack_rev(&pack).unwrap(), "n0.html");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "<html><body></body></html>").unwrap();
        item_json(
            &Sel::new().unwrap(),
            &PageCache::new(&data, data.path()),
            "d1",
            &pack,
            &ix.doc(0),
            &ix.shown(0),
            None,
        );
        assert!(std::fs::read_to_string(&path).unwrap().contains("hello"));
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn another_entrys_definition_is_not_shown() {
        // an old index read against a newer pack: the offset now holds a different entry
        let data = temp();
        let (ix, pack) = one_doc(
            &data,
            "d1",
            Some(br#"<d:entry d:title="other">hi</d:entry>"#),
        );
        let v = item_json(
            &Sel::new().unwrap(),
            &PageCache::new(&data, data.path()),
            "d1",
            &pack,
            &ix.doc(0),
            &ix.shown(0),
            None,
        );
        assert_eq!(v["valid"], false);
        assert!(!page_path(&data, "d1", &pack_rev(&pack).unwrap(), "n0.html").exists());
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn a_lookup_reads_the_pack_its_index_was_paired_with_even_after_a_reimport() {
        let data = temp();
        let sense = |s: &str| {
            vec![(
                "word".to_string(),
                vec![format!(r#"<d:entry d:title="word">{s}</d:entry>"#)],
            )]
        };
        pack_and_index(&data, "d", sense("first sense")).unwrap();
        let p = open_paired(&data, "d").unwrap();
        // a re-import publishes a new pack whose entry at the same offset has the same title
        pack_and_index(&data, "d", sense("other sense")).unwrap();
        let v = item_json(
            &Sel::new().unwrap(),
            &PageCache::new(&data, data.path()),
            "d",
            &p.pack,
            &p.index.doc(0),
            &p.index.shown(0),
            None,
        );
        let page = std::fs::read_to_string(v["arg"].as_str().unwrap()).unwrap();
        assert!(page.contains("first sense"), "{page}");
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn a_page_that_cannot_be_saved_gives_no_stale_path() {
        let data = temp();
        let (ix, pack) = one_doc(&data, "d1", Some(HELLO));
        std::fs::write(data.cache(), "a file where the cache folder goes").unwrap();
        let v = item_json(
            &Sel::new().unwrap(),
            &PageCache::new(&data, data.path()),
            "d1",
            &pack,
            &ix.doc(0),
            &ix.shown(0),
            None,
        );
        assert_eq!(v["valid"], false);
        assert!(v.get("arg").is_none() && v.get("quicklookurl").is_none());
        assert!(v["subtitle"].as_str().unwrap().contains("Couldn't save"));
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn a_row_that_panics_while_rendering_is_shown_as_unavailable() {
        let data = temp();
        let (ix, _pack) = one_doc(&data, "d1", None);
        let v = render_row(&ix.doc(0), || panic!("bad definition"));
        assert_eq!(v["title"], "word");
        assert_eq!(v["valid"], false);
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn an_index_found_damaged_while_searching_is_rebuilt_at_once() {
        let panics = |_: &Index, _: &str, _: usize| -> Vec<Hit> { panic!("corrupt index") };
        let data = data_with_good_dict();
        let started = RefCell::new(vec![]);
        let spawn = |_: &DataDir, job: Job| started.borrow_mut().push(job);
        let v = lookup_with(&data, &data.file("wf"), "word", &spawn, &panics).unwrap();
        assert_eq!(titles(&v), [DAMAGED.0]);
        assert!(!data.index("good").exists(), "the damaged index is deleted");
        assert_eq!(
            *started.borrow(),
            [Job::Migrate],
            "and its rebuild starts now"
        );
        // a dictionary keyword does the same
        pack_and_index(
            &data,
            "good",
            vec![(
                "word".into(),
                vec![String::from_utf8(HELLO.into()).unwrap()],
            )],
        )
        .unwrap();
        let v = search_dict_with(&data, &data.file("wf"), "good", "word", &spawn, &panics).unwrap();
        assert_eq!(titles(&v), [DAMAGED.0]);
        assert_eq!(*started.borrow(), [Job::Migrate, Job::Migrate]);
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn reuse_refreshes_the_cache_mtime() {
        let data = temp();
        let (ix, _pack) = one_doc(&data, "d1", None);
        let path = PageCache::new(&data, data.path())
            .materialize("d1", "r1", &ix.doc(0), b"x")
            .unwrap();
        let old = SystemTime::now() - Duration::from_secs(10 * 86400);
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(old)
            .unwrap();
        assert!(!modified_within(&path, 3600));
        PageCache::new(&data, data.path())
            .materialize("d1", "r1", &ix.doc(0), b"x")
            .unwrap();
        assert!(modified_within(&path, 3600));
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    fn key(tier: u64, title_chars: u64, doc: u32) -> u64 {
        (tier << 48) | (0xFFFF - title_chars) << 32 | u64::from(u32::MAX - doc)
    }

    fn hit(doc: u32, tier: u64, chars: u64) -> Hit {
        Hit {
            doc,
            key: key(tier, chars, doc),
        }
    }

    fn order(mut v: Vec<(usize, Hit)>) -> Vec<(usize, u32)> {
        order_hits(&mut v);
        v.into_iter().map(|(i, h)| (i, h.doc)).collect()
    }

    #[test]
    fn equal_tier_and_length_follow_dictionary_order() {
        // dictionary 1's doc id is smaller, so its raw key is larger
        let got = order(vec![(1, hit(1, 5, 4)), (0, hit(900, 5, 4))]);
        assert_eq!(got, vec![(0, 900), (1, 1)]);
    }

    #[test]
    fn tier_and_title_length_beat_dictionary_order() {
        let got = order(vec![(0, hit(1, 4, 4)), (1, hit(9, 5, 4))]);
        assert_eq!(got, vec![(1, 9), (0, 1)]);
        let got = order(vec![(0, hit(1, 5, 9)), (1, hit(9, 5, 4))]);
        assert_eq!(got, vec![(1, 9), (0, 1)]);
    }

    #[test]
    fn same_dictionary_keeps_key_order() {
        let got = order(vec![(0, hit(7, 5, 4)), (0, hit(3, 5, 4))]);
        assert_eq!(got, vec![(0, 3), (0, 7)]);
    }

    /// A data folder with a healthy dictionary `good` ("word"), setup finished.
    fn data_with_good_dict() -> DataDir {
        let data = temp();
        let words = vec![(
            "word".to_string(),
            vec![String::from_utf8(HELLO.into()).unwrap()],
        )];
        pack_and_index(&data, "good", words).unwrap();
        register_dict(&data, "Good", "good").unwrap();
        std::fs::write(data.file("setup.done"), "").unwrap();
        data
    }

    /// Add a registered dictionary whose index is missing but whose pack exists.
    fn add_broken_dict(data: &DataDir) {
        let words = vec![(
            "word".to_string(),
            vec![String::from_utf8(HELLO.into()).unwrap()],
        )];
        pack_and_index(data, "bad", words).unwrap();
        register_dict(data, "Bad", "bad").unwrap();
        std::fs::remove_file(data.index("bad")).unwrap();
    }

    fn titles(v: &Value) -> Vec<String> {
        v["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["title"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn a_healthy_lookup_starts_no_job() {
        let data = data_with_good_dict();
        let started = RefCell::new(vec![]);
        let spawn = |_: &DataDir, job: Job| started.borrow_mut().push(job);
        let v = lookup_with(&data, &data.file("wf"), "word", &spawn, &query::search).unwrap();
        assert_eq!(titles(&v), ["word"]);
        assert!(started.borrow().is_empty());
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn one_broken_index_does_not_block_the_healthy_dictionaries() {
        let data = data_with_good_dict();
        add_broken_dict(&data);
        let started = RefCell::new(vec![]);
        let spawn = |_: &DataDir, job: Job| started.borrow_mut().push(job);
        let v = lookup_with(&data, &data.file("wf"), "word", &spawn, &query::search).unwrap();
        let t = titles(&v);
        assert_eq!(t[0], "word", "results come first");
        assert!(t[1].starts_with("Upgrading your dictionaries"));
        assert_eq!(*started.borrow(), [Job::Migrate]);
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn an_index_that_no_longer_matches_its_pack_is_rebuilt() {
        let data = data_with_good_dict();
        let mut pack = std::fs::read(data.pack("good")).unwrap();
        pack.push(0);
        std::fs::write(data.pack("good"), pack).unwrap();
        assert!(!index_ok(&data, "good"));
        let started = RefCell::new(vec![]);
        let spawn = |_: &DataDir, job: Job| started.borrow_mut().push(job);
        let v = lookup_with(&data, &data.file("wf"), "word", &spawn, &query::search).unwrap();
        assert!(titles(&v)[0].starts_with("Upgrading"));
        assert_eq!(*started.borrow(), [Job::Migrate]);
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn an_unwritable_data_folder_is_reported_not_papered_over() {
        let data = data_with_good_dict();
        std::fs::remove_dir_all(data.path()).unwrap();
        std::fs::write(data.path(), "a file where the folder should be").unwrap();
        let spawn = |_: &DataDir, _: Job| {};
        let v = lookup_with(&data, &data.file("wf"), "word", &spawn, &query::search).unwrap();
        assert!(titles(&v)[0].contains("not writable"));
        std::fs::remove_file(data.path()).unwrap();
    }

    #[test]
    fn a_dictionary_keyword_repairs_a_mismatched_index_like_lookup_does() {
        let data = data_with_good_dict();
        let started = RefCell::new(vec![]);
        let spawn = |_: &DataDir, job: Job| started.borrow_mut().push(job);
        let v = search_dict_with(
            &data,
            &data.file("wf"),
            "good",
            "word",
            &spawn,
            &query::search,
        )
        .unwrap();
        assert_eq!(titles(&v), ["word"]);
        assert!(started.borrow().is_empty());
        let mut pack = std::fs::read(data.pack("good")).unwrap();
        pack.push(0);
        std::fs::write(data.pack("good"), pack).unwrap();
        let v = search_dict_with(
            &data,
            &data.file("wf"),
            "good",
            "word",
            &spawn,
            &query::search,
        )
        .unwrap();
        assert!(titles(&v)[0].starts_with("Upgrading"));
        assert_eq!(v["rerun"], 2);
        assert_eq!(*started.borrow(), [Job::Migrate]);
        let v = search_dict_with(
            &data,
            &data.file("wf"),
            "never-imported",
            "word",
            &spawn,
            &query::search,
        )
        .unwrap();
        assert!(titles(&v)[0].contains("not imported"), "{v}");
        register_dict(&data, "Gone", "gone").unwrap();
        let v = search_dict_with(
            &data,
            &data.file("wf"),
            "gone",
            "word",
            &spawn,
            &query::search,
        )
        .unwrap();
        assert!(titles(&v)[0].contains("missing"));
        assert_eq!(
            *started.borrow(),
            [Job::Migrate],
            "nothing to repair for either"
        );
        // an id that is a path never reaches the filesystem, so no repair starts outside the folder
        for bad in ["../good", "/tmp", ".."] {
            assert!(
                search_dict_with(&data, &data.file("wf"), bad, "word", &spawn, &query::search)
                    .is_err()
            );
        }
        assert_eq!(*started.borrow(), [Job::Migrate]);
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn a_damaged_index_is_left_to_the_writer_holding_its_dictionary() {
        let data = data_with_good_dict();
        let ix = Index::open(data.index("good")).unwrap();
        let held = crate::store::lock_exclusive(&data.dict_lock("good")).unwrap();
        discard_index(&data, "good", &ix);
        assert!(data.index("good").exists(), "an import is replacing it");
        drop(held);
        discard_index(&data, "good", &ix);
        assert!(!data.index("good").exists());
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn a_new_index_published_since_the_damaged_one_was_opened_is_kept() {
        let data = data_with_good_dict();
        let old = Index::open(data.index("good")).unwrap();
        let fresh = data.file("fresh.bin");
        std::fs::copy(data.index("good"), &fresh).unwrap();
        std::fs::rename(&fresh, data.index("good")).unwrap();
        discard_index(&data, "good", &old);
        assert!(data.index("good").exists(), "the writer's new index stays");
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn entity_escaped_titles_are_shown_decoded() {
        let data = temp();
        let words = vec![(
            "Q &amp; A".to_string(),
            vec![r#"<d:entry d:title="Q &amp; A">questions</d:entry>"#.to_string()],
        )];
        pack_and_index(&data, "d", words).unwrap();
        register_dict(&data, "D", "d").unwrap();
        std::fs::write(data.file("setup.done"), "").unwrap();
        let spawn = |_: &DataDir, _: Job| {};
        let v = lookup_with(&data, &data.file("wf"), "Q&A", &spawn, &query::search).unwrap();
        assert_eq!(titles(&v), ["Q & A"]);
        assert_ne!(
            v["items"][0]["valid"], false,
            "the definition still pairs with its entry"
        );
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn a_recent_upgrade_failure_is_shown_not_retried() {
        let data = data_with_good_dict();
        add_broken_dict(&data);
        std::fs::write(Job::Migrate.failed_path(&data), "disk full").unwrap();
        let started = RefCell::new(vec![]);
        let spawn = |_: &DataDir, job: Job| started.borrow_mut().push(job);
        let v = lookup_with(&data, &data.file("wf"), "word", &spawn, &query::search).unwrap();
        assert!(v["items"][1]["subtitle"]
            .as_str()
            .unwrap()
            .contains("disk full"));
        assert!(started.borrow().is_empty());
        // later the failure marker is old: retry
        let old = SystemTime::now() - Duration::from_secs(MIGRATE_RETRY_SECS + 60);
        std::fs::File::options()
            .write(true)
            .open(Job::Migrate.failed_path(&data))
            .unwrap()
            .set_modified(old)
            .unwrap();
        let retried = RefCell::new(vec![]);
        let spawn = |_: &DataDir, job: Job| retried.borrow_mut().push(job);
        lookup_with(&data, &data.file("wf"), "word", &spawn, &query::search).unwrap();
        assert_eq!(*retried.borrow(), [Job::Migrate]);
        assert!(v["items"][1]["subtitle"]
            .as_str()
            .unwrap()
            .contains(".dict-import"));
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn with_only_broken_dictionaries_the_notice_stands_alone_and_reruns() {
        let data = temp();
        add_broken_dict(&data);
        std::fs::write(data.file("setup.done"), "").unwrap();
        let spawn = |_: &DataDir, _: Job| {};
        let v = lookup_with(&data, &data.file("wf"), "word", &spawn, &query::search).unwrap();
        assert_eq!(v["rerun"], 2);
        assert!(titles(&v).iter().any(|t| t.starts_with("Upgrading")));
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn an_unstarted_setup_worker_leaves_the_retry_window_open() {
        let data = temp();
        let started = RefCell::new(vec![]);
        let spawn = |_: &DataDir, job: Job| started.borrow_mut().push(job);
        let v = lookup_with(&data, &data.file("wf"), "word", &spawn, &query::search).unwrap();
        assert!(titles(&v)[0].starts_with("Setting up"));
        lookup_with(&data, &data.file("wf"), "word", &spawn, &query::search).unwrap();
        assert_eq!(*started.borrow(), [Job::Setup; 2]);
        assert!(!data.file("setup.tried").exists());
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn an_older_setup_marker_with_only_the_dictionary_still_retries_setup() {
        let data = temp();
        std::fs::write(data.file("setup.done"), "").unwrap();
        let dict = |id: &str| DictRef {
            title: id.into(),
            id: id.into(),
        };
        let started = RefCell::new(vec![]);
        let spawn = |_: &DataDir, job: Job| started.borrow_mut().push(job);
        let noad = [dict("com-apple-dictionary-NOAD")];
        for id in ["com-apple-dictionary-NOAD", "com-apple-dictionary-OAWT"] {
            std::fs::create_dir_all(data.dict_dir(id)).unwrap();
            std::fs::write(data.pack(id), "").unwrap();
        }
        assert!(first_run(&data, &noad, &spawn).is_none());
        assert_eq!(*started.borrow(), [Job::Setup]);
        let both = [noad[0].clone(), dict("com-apple-dictionary-OAWT")];
        first_run(&data, &both, &spawn);
        assert_eq!(started.borrow().len(), 1, "both imported: setup is done");
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn a_registered_dictionary_without_files_gets_a_row_and_setup_runs_again() {
        let data = data_with_good_dict();
        std::fs::write(data.file("setup.done"), "").unwrap();
        register_dict(&data, "Lost Book", "lost").unwrap();
        let started = RefCell::new(vec![]);
        let spawn = |_: &DataDir, job: Job| started.borrow_mut().push(job);
        let v = lookup_with(&data, &data.file("wf"), "word", &spawn, &query::search).unwrap();
        assert_eq!(titles(&v), ["word", "Lost Book: files are missing"]);
        assert!(
            started.borrow().is_empty(),
            "setup only restores Apple's own"
        );
        for (title, id) in [
            ("NOAD", "com-apple-dictionary-NOAD"),
            ("Thesaurus", "com-apple-dictionary-OAWT"),
        ] {
            register_dict(&data, title, id).unwrap();
        }
        let v = lookup_with(&data, &data.file("wf"), "word", &spawn, &query::search).unwrap();
        assert!(
            titles(&v).contains(&"NOAD: files are missing".to_string()),
            "{v}"
        );
        assert_eq!(*started.borrow(), [Job::Setup]);
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn a_crashed_upgrade_is_not_restarted_at_once() {
        let data = data_with_good_dict();
        add_broken_dict(&data);
        crate::retry::start_migration(&data).unwrap();
        let spawn = |_: &DataDir, _: Job| panic!("restarted without delay");
        let v = lookup_with(&data, &data.file("wf"), "word", &spawn, &query::search).unwrap();
        assert!(titles(&v).iter().any(|t| t.contains("failed")), "{v}");
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn a_running_setup_shows_its_status_in_the_waiting_row() {
        let data = temp();
        let spawn = |_: &DataDir, _: Job| {};
        let waiting = || {
            first_run(&data, &[], &spawn).unwrap()["items"][0]["subtitle"]
                .as_str()
                .unwrap()
                .to_string()
        };
        crate::ui::notify(&data, "Importing Book", "reading dictionary…");
        assert!(!waiting().contains("Book"), "no setup is running");
        let _running = Job::Setup.acquire(&data).unwrap().unwrap();
        assert_eq!(waiting(), "Importing Book: reading dictionary…");
        let old = SystemTime::now() - Duration::from_secs(STATUS_FRESH_SECS + 60);
        File::options()
            .write(true)
            .open(data.file("progress.txt"))
            .unwrap()
            .set_modified(old)
            .unwrap();
        assert!(!waiting().contains("Book"), "left over from an earlier run");
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn a_running_upgrade_shows_its_status_in_the_upgrade_row() {
        let data = data_with_good_dict();
        add_broken_dict(&data);
        crate::ui::notify(&data, "Building search index", "40%");
        let _running = Job::Migrate.acquire(&data).unwrap().unwrap();
        let spawn = |_: &DataDir, _: Job| {};
        let v = lookup_with(&data, &data.file("wf"), "word", &spawn, &query::search).unwrap();
        let row = v["items"].as_array().unwrap().last().unwrap();
        assert_eq!(row["subtitle"], "Building search index: 40%");
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn imported_dicts_need_an_items_array() {
        let data = temp();
        assert!(imported_dicts(&data).unwrap().is_empty());
        std::fs::write(data.file("imported.json"), r#"{"items": "x"}"#).unwrap();
        assert!(imported_dicts(&data).is_err());
        std::fs::write(
            data.file("imported.json"),
            r#"{"items": [{"title": "A", "arg": "a"}, {"title": "no arg"}]}"#,
        )
        .unwrap();
        assert_eq!(
            imported_dicts(&data).unwrap(),
            vec![DictRef {
                title: "A".into(),
                id: "a".into()
            }]
        );
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn the_precomputed_line_is_the_one_display_derives() {
        let data = temp();
        let ipa = r#"<d:entry d:title="word"><span class="infg">(words)</span><span d:prn="IPA" class="ph t_IPA">wɜrd, wərd</span><span d:def="1">a unit of language</span></d:entry>"#;
        pack_and_index(&data, "d", vec![("word".into(), vec![ipa.into()])]).unwrap();
        let p = open_paired(&data, "d").unwrap();
        let sel = Sel::new().unwrap();
        let pages = PageCache::new(&data, data.path());
        let (d, shown) = (p.index.doc(0), p.index.shown(0));
        assert_eq!(
            (shown.subtitle, shown.pron),
            (item::display(&sel, ipa).0.as_str(), "wɜrd"),
            "the index holds the line display() derives"
        );
        let row = item_json(&sel, &pages, "d", &p.pack, &d, &shown, Some("D"));
        // the same row as one rendered from the definition alone (no precomputed line)
        let none = ShownView {
            hash: 0,
            subtitle: "",
            pron: "",
        };
        assert_eq!(
            item_json(&sel, &pages, "d", &p.pack, &d, &none, Some("D")),
            row
        );
        assert_eq!(row["mods"]["cmd"]["arg"], "wɜrd");
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn a_precomputed_line_for_other_pack_bytes_is_not_shown() {
        let data = temp();
        let (ix, pack) = one_doc(&data, "d1", Some(HELLO));
        let sel = Sel::new().unwrap();
        let pages = PageCache::new(&data, data.path());
        // a line recorded for a definition the pack does not hold
        let wrong = ShownView {
            hash: content_hash(b"other"),
            subtitle: "stale line",
            pron: "stale",
        };
        let v = item_json(&sel, &pages, "d1", &pack, &ix.doc(0), &wrong, None);
        assert_eq!(v["subtitle"], "hello");
        assert!(v["mods"].get("cmd").is_none());
        // the line is used once it is the one for these bytes
        let right = ShownView {
            hash: item::seal(content_hash(HELLO), "stale line", "stale"),
            ..wrong
        };
        let damaged = ShownView {
            subtitle: "stale linf",
            ..right
        };
        let v = item_json(&sel, &pages, "d1", &pack, &ix.doc(0), &damaged, None);
        assert_eq!(v["subtitle"], "hello", "a damaged stored line is not shown");
        let v = item_json(&sel, &pages, "d1", &pack, &ix.doc(0), &right, None);
        assert_eq!(v["subtitle"], "stale line");
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn an_index_of_the_previous_format_starts_the_upgrade_job() {
        let data = data_with_good_dict();
        let mut bytes = std::fs::read(data.index("good")).unwrap();
        bytes[..8].copy_from_slice(b"BDIDX003");
        std::fs::write(data.index("good"), &bytes).unwrap();
        let started = RefCell::new(vec![]);
        let spawn = |_: &DataDir, job: Job| started.borrow_mut().push(job);
        let v = lookup_with(&data, &data.file("wf"), "word", &spawn, &query::search).unwrap();
        assert_eq!(*started.borrow(), [Job::Migrate]);
        assert!(titles(&v)[0].starts_with("Upgrading"), "{:?}", titles(&v));
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn rows_run_on_the_pool_or_in_sequence_and_keep_their_order() {
        let items: Vec<u32> = (0..9).collect();
        let here = std::thread::current().id();
        // later items finish first, so only the collect keeps the order
        let work = |n: &u32| {
            std::thread::sleep(Duration::from_millis(u64::from(9 - n) * 3));
            (*n, std::thread::current().id())
        };
        let pool = row_pool(items.len());
        let pooled = map_rows(&items, work, pool.as_ref());
        assert!(pooled.iter().all(|(_, t)| *t != here), "ran on the pool");
        let sequential = map_rows(&items, work, None);
        assert!(
            sequential.iter().all(|(_, t)| *t == here),
            "ran in sequence"
        );
        for rows in [pooled, sequential] {
            let order: Vec<u32> = rows.iter().map(|(n, _)| *n).collect();
            assert_eq!(order, items);
        }
        assert!(row_pool(0).is_none() && row_pool(1).is_none());
        assert!(row_pool(2).is_some());
    }

    #[test]
    fn rows_built_side_by_side_keep_the_ranked_order() {
        let data = temp();
        let words: Vec<(String, Vec<String>)> = [
            "wordiest",
            "word",
            "wordy",
            "words",
            "wordier",
            "wordplay",
            "wordless",
            "wording",
            "wordbook",
            "wordsmith",
        ]
        .iter()
        .map(|w| {
            (
                w.to_string(),
                vec![format!(r#"<d:entry d:title="{w}">{w} sense</d:entry>"#)],
            )
        })
        .collect();
        pack_and_index(&data, "d", words).unwrap();
        register_dict(&data, "D", "d").unwrap();
        std::fs::write(data.file("setup.done"), "").unwrap();
        let spawn = |_: &DataDir, _: Job| {};
        let v = lookup_with(&data, &data.file("wf"), "word", &spawn, &query::search).unwrap();
        assert_eq!(
            titles(&v),
            // shorter titles first, then the order the dictionary lists them in
            [
                "word", "wordy", "words", "wordier", "wording", "wordiest", "wordplay", "wordless",
                "wordbook"
            ]
        );
        for (i, item) in v["items"].as_array().unwrap().iter().enumerate() {
            let t = item["title"].as_str().unwrap();
            assert_eq!(item["subtitle"], format!("[D] {t} sense"), "row {i}");
        }
        std::fs::remove_dir_all(data.path()).unwrap();
    }
}
