//! Search results for Alfred script filters and the live lookup UI.
mod repair;
mod rows;

pub use crate::cache::{prune as prune_cache, prune_due};
pub use rows::ui_action;

use crate::cache::PageCache;
use crate::dict::is_thesaurus;
use crate::index::Index;
use crate::item::Sel;
use crate::jobs;
use crate::pack::{check_damaged, is_damaged, open_paired, Paired};
use crate::query::{self, Hit};
use crate::scope::{parse_scope, search_order};
use crate::store::{
    check_writable, imported_dicts, is_safe_id, try_lock_exclusive, DataDir, DictRef, Job,
};
use anyhow::{bail, Result};
use rayon::prelude::*;
use repair::{
    attach_repair_notice, first_run, rebuild_discarded, start_repair, upgrade_status, Cause, Repair,
};
use rows::{
    damaged_row, guarded, item_json, message, missing_row, render_row, unwritable, DAMAGED_PACK,
    UNREADABLE,
};
use serde_json::{json, Value};
use std::cmp::Reverse;
use std::fs::File;
use std::path::Path;

const LIMIT: usize = 9;

/// A dictionary with its opened index and pack.
#[derive(Debug)]
struct Opened {
    dict: DictRef,
    index: Index,
    pack: File,
}

/// What searching found wrong with the indexes, and what became of them (worst last).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Damage {
    None,
    /// A damaged index was left to a writer.
    Left,
    /// A damaged index was deleted, so it has to be rebuilt.
    Discarded,
}

/// Delete the damaged index `index` so it is rebuilt from the pack; left alone while a writer
/// holds the dictionary, or once a writer has already replaced it with a new one.
fn discard_index(data: &DataDir, id: &str, index: &Index) -> Damage {
    if let Ok(Some(_lock)) = try_lock_exclusive(&data.dict_lock(id)) {
        if index.is_file_at(&data.index(id)) && std::fs::remove_file(data.index(id)).is_ok() {
            crate::retry::want_rebuild(data, id);
            return Damage::Discarded;
        }
    }
    Damage::Left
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
    let dicts = imported_dicts(data)?;
    if !dicts.iter().any(|d| d.id == id) {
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
        let repair = start_repair(data, spawn, &dicts, &broken);
        attach_repair_notice(&mut result, repair, Cause::Upgrade, status);
        return Ok(result);
    }
    if opened.is_empty() {
        if is_damaged(data, id) {
            return Ok(message("This dictionary's data is damaged", DAMAGED_PACK));
        }
        return Ok(message(
            "This dictionary's files are missing",
            "Re-import it with .dict-import",
        ));
    }
    let (mut result, damaged) = search_all(data, wf_dir, &opened, q, Labels::Hide, search)?;
    if let Some((repair, cause)) = repair_damage(data, spawn, damaged, None) {
        attach_repair_notice(&mut result, repair, cause, None);
    }
    Ok(result)
}

/// The repair to tell the user about after searching, given the one already asked for because an
/// index would not open. A discarded index is rebuilt now if that one was held back; if that one
/// is running and has already passed this dictionary, the next lookup finds it broken.
fn repair_damage(
    data: &DataDir,
    spawn: Spawn<'_>,
    damage: Damage,
    opening: Option<Repair>,
) -> Option<(Repair, Cause)> {
    match (opening, damage) {
        (Some(Repair::Running), _) => Some((Repair::Running, Cause::Upgrade)),
        (_, Damage::Discarded) => Some((rebuild_discarded(data, spawn), Cause::Damage)),
        (Some(failed), _) => Some((failed, Cause::Upgrade)),
        (None, Damage::Left) => Some((start_repair(data, spawn, &[], &[]), Cause::Damage)),
        (None, Damage::None) => None,
    }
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
///
/// Matches by title, forms or typos (tier 50 and up) compare across dictionaries: tier and title
/// length (for exact titles, how closely they are spelled as typed), both in `key >> 32`, first,
/// then dictionary order, then the in-dictionary key. Definition-text
/// hits below them are scored against their own dictionary's words and entries, so the
/// dictionaries take turns, each in its own order: otherwise one full of synonym lists pushes
/// the other's entries out. A thesaurus entry with only some of the words matched them in
/// unrelated synonym lists, so it waits until every other hit is listed. In a turn, a match of
/// every word goes before a partial one.
fn order_hits(all: &mut [(usize, Hit)], thesaurus: impl Fn(usize) -> bool) {
    all.sort_by_key(|(i, h)| (*i, Reverse(h.key)));
    let (mut dict, mut turn) = (None, 0);
    let mut ranked: Vec<_> = all
        .iter()
        .map(|&(i, h)| {
            if query::tier_of(h.key) >= query::T_TYPO {
                return ((false, false, 0, false, Reverse(h.key >> 32), i), (i, h));
            }
            turn = if dict == Some(i) { turn + 1 } else { 0 };
            dict = Some(i);
            let partial = query::tier_of(h.key) < query::T_FULL;
            let weak = thesaurus(i) && partial;
            ((true, weak, turn, partial, Reverse(0), i), (i, h))
        })
        .collect();
    // stable: hits of one dictionary that tie here stay in key order
    ranked.sort_by_key(|r| r.0);
    for (slot, (_, hit)) in all.iter_mut().zip(ranked) {
        *slot = hit;
    }
}

/// One merged result list across several opened dictionaries, in search order, and what became
/// of any index that turned out damaged (the caller starts the rebuild).
fn search_all(
    data: &DataDir,
    wf_dir: &Path,
    opened: &[Opened],
    q: &str,
    labels: Labels,
    search: Search<'_>,
) -> Result<(Value, Damage)> {
    let mut all: Vec<(usize, Hit)> = vec![];
    let mut damaged = Damage::None;
    for (i, o) in opened.iter().enumerate() {
        match guarded(|| search(&o.index, q, LIMIT)) {
            Some(hits) => all.extend(hits.into_iter().map(|h| (i, h))),
            None => {
                damaged = damaged.max(discard_index(data, &o.dict.id, &o.index));
            }
        }
    }
    order_hits(&mut all, |i| is_thesaurus(&opened[i].dict.id));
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
    let mut items = map_rows(&all, render, row_pool(all.len()).as_ref());
    // a definition that cannot be read means either the pack is damaged, which only a re-import
    // fixes, or the index points to the wrong place, which a rebuild does
    for (i, o) in opened.iter().enumerate() {
        let failed: Vec<usize> = (0..items.len())
            // a definition's own line may read the same, but only a failed row is invalid
            .filter(|&k| all[k].0 == i && items[k]["valid"] == false)
            .filter(|&k| items[k]["subtitle"] == UNREADABLE)
            .collect();
        if failed.is_empty() {
            continue;
        }
        if is_damaged(data, &o.dict.id) || check_damaged(data, &o.dict.id, &o.pack) {
            for k in failed {
                items[k]["subtitle"] = json!(format!("Definition unavailable. {DAMAGED_PACK}"));
            }
        } else {
            damaged = damaged.max(discard_index(data, &o.dict.id, &o.index));
        }
    }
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
    let repair = (!broken.is_empty()).then(|| start_repair(data, spawn, &dicts, &broken));

    let (scope, word) = parse_scope(query);
    let chosen = search_order(&dicts, scope);
    let (mut result, damaged) = if word.is_empty() {
        let mut m = message(
            "Look up a word",
            "Type a word, or d: word (dictionary only) / t: word (thesaurus only)",
        );
        // said before anything is typed, as no upgrade notice will
        if let Some(items) = m["items"].as_array_mut() {
            items.extend(
                dicts
                    .iter()
                    .filter(|d| !indexes.iter().any(|o| o.dict == **d))
                    .filter(|d| is_damaged(data, &d.id))
                    .map(damaged_row),
            );
        }
        (m, Damage::None)
    } else if chosen.is_empty() {
        let m = message(
            "Nothing imported for that scope",
            "Try without the d: / t: prefix",
        );
        (m, Damage::None)
    } else {
        let missing: Vec<Value> = chosen
            .iter()
            .filter(|d| !indexes.iter().any(|o| o.dict == **d) && !broken.contains(d))
            .map(|d| {
                if is_damaged(data, &d.id) {
                    damaged_row(d)
                } else {
                    missing_row(d)
                }
            })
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
    if let Some((repair, cause)) = repair_damage(data, spawn, damaged, repair) {
        attach_repair_notice(&mut result, repair, cause, status);
    }
    Ok(result)
}

/// The dictionaries whose index opens, and those that don't but still have data to rebuild from
/// (not a pack known to be damaged).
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
            // rebuilding from a damaged pack fails every time
            None if is_damaged(data, &d.id) => {}
            None if data.pack(&d.id).exists() || data.legacy_html(&d.id).is_dir() => {
                broken.push(d.clone());
            }
            None => {}
        }
    }
    (opened, broken)
}

#[cfg(test)]
mod tests;
