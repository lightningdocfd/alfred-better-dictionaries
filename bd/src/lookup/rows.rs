//! The rows and messages of a result: script-filter items, and the Alfred UI action made of them.
use super::LIMIT;
use crate::cache::{blank_page, pack_rev, read_definition, PageCache};
use crate::dict;
use crate::index::{DocView, ShownView};
use crate::item::{self, Sel};
use crate::store::{DataDir, DictRef};
use crate::text::{content_hash, unescape_entities};
use serde_json::{json, Value};
use std::fs::File;

/// The subtitle of a row whose definition could not be read from the pack.
pub(super) const UNREADABLE: &str = "Definition unavailable (try again)";

/// What to do about a damaged pack.
pub(super) const DAMAGED_PACK: &str = "Its data is damaged: re-import it with .dict-import";

/// A result row for an entry whose definition cannot be offered, saying why.
fn unavailable(d: &DocView<'_>, why: &str) -> Value {
    json!({"title": unescape_entities(d.title), "subtitle": why, "valid": false})
}

pub(super) fn item_json(
    sel: &Sel,
    pages: &PageCache<'_>,
    id: &str,
    pack: &File,
    d: &DocView<'_>,
    shown: &ShownView<'_>,
    label: Option<&str>,
) -> Value {
    let Ok(html) = read_definition(pack, d) else {
        return unavailable(d, UNREADABLE);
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

/// Convert the shared lookup results into one Alfred UI action. `shown` is the `bd_rows` of the
/// rows already on screen, which only the pulse passes back: the same rows are not sent again, as
/// that would move the selection to the first one.
pub fn ui_action(
    data: Option<&DataDir>,
    query: &str,
    result: &Value,
    shown: Option<&str>,
) -> Value {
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
            json!({"src": "./ui.sh", "args": ["{var:bd_query}", "{var:bd_rows}"], "intervalmode": "regular", "interval": secs})
        }
        None => json!({"interval": 0}),
    };
    let mut ids = json!({
        "results": {"data": {"type": "basic", "src": rows}, "select": "row-1"}
    });
    if !preview.is_empty() {
        ids["preview"] = json!({"src": preview});
    }
    let hash = format!("{:016x}", content_hash(ids.to_string().as_bytes()));
    let mut action = json!({
        "variables": {"bd_query": query, "bd_rows": hash},
        "pulse": pulse
    });
    if shown != Some(hash.as_str()) {
        action["update"] = json!({"ids": ids});
    }
    action
}

/// A script-filter result that only shows a message.
pub(super) fn message(title: &str, subtitle: &str) -> Value {
    json!({"items": [{"title": title, "subtitle": subtitle, "valid": false}]})
}

/// A message that asks Alfred to run the script filter again in `secs` seconds.
pub(super) fn message_rerun(title: &str, subtitle: &str, secs: u8) -> Value {
    let mut v = message(title, subtitle);
    v["rerun"] = json!(secs);
    v
}

/// Run `f`, turning a panic (a corrupt index) into `None`.
pub(super) fn guarded<T>(f: impl FnOnce() -> T) -> Option<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).ok()
}

/// The row `render` builds for entry `d`, or an "unavailable" row if rendering panics, so a hit
/// never vanishes silently.
pub(super) fn render_row(d: &DocView<'_>, render: impl FnOnce() -> Value) -> Value {
    guarded(render).unwrap_or_else(|| unavailable(d, "This definition could not be shown"))
}

/// The message shown when lock files cannot be created in the data folder.
pub(super) fn unwritable(e: &anyhow::Error) -> Value {
    message(
        "The workflow data folder is not writable",
        &format!("{e:#}"),
    )
}

/// The row for a registered dictionary that has no data to search or rebuild from.
pub(super) fn missing_row(d: &DictRef) -> Value {
    let how = if dict::is_builtin(&d.id) {
        "It is set up again when macOS has it; .dict-import also re-imports it"
    } else {
        "Re-import it with .dict-import"
    };
    let title = format!("{}: files are missing", d.title);
    json!({"title": title, "subtitle": how, "valid": false})
}

/// The row for a dictionary whose pack is damaged and whose index does not open.
pub(super) fn damaged_row(d: &DictRef) -> Value {
    let title = format!("{}: its data is damaged", d.title);
    let how = if dict::is_builtin(&d.id) {
        "It is set up again when macOS has it; .dict-import also re-imports it"
    } else {
        "Re-import it with .dict-import"
    };
    json!({"title": title, "subtitle": how, "valid": false})
}
