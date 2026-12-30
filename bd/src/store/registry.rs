//! The registry of imported dictionaries (`imported.json`).

use super::{lock_exclusive, write_atomic_with, DataDir, Durability};
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::io::Write;
use std::path::PathBuf;

mod entry;
use entry::{record, shown_title};

/// True if `id` can name a dictionary's folder: one plain file name inside the data folder,
/// never a path (`/abs`, `a/b`), `.`, `..` or empty.
pub fn is_safe_id(id: &str) -> bool {
    !id.is_empty() && id != "." && id != ".." && !id.contains(['/', '\0'])
}

/// One imported dictionary as listed in `imported.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DictRef {
    pub title: String,
    pub id: String,
}

pub(super) fn registry_path(data: &DataDir) -> PathBuf {
    data.file("imported.json")
}

/// The registry; a missing file is an empty one, an unreadable or malformed one is an error
/// (so a damaged list is reported, never silently replaced).
pub fn read_registry(data: &DataDir) -> Result<Value> {
    let path = registry_path(data);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(json!({"items": []})),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let v: Value =
        serde_json::from_str(&text).with_context(|| format!("{} is damaged", path.display()))?;
    if !v["items"].is_array() {
        bail!("{} is damaged: it has no items list", path.display());
    }
    Ok(v)
}

/// The imported dictionaries, in import order; an entry whose id is not a safe folder name
/// (see [`is_safe_id`]) is skipped like one missing a field.
pub fn imported_dicts(data: &DataDir) -> Result<Vec<DictRef>> {
    let registry = read_registry(data)?;
    Ok(registry["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| {
            let id = i["arg"].as_str().filter(|id| is_safe_id(id))?;
            Some(DictRef {
                title: shown_title(i)?,
                id: id.to_string(),
            })
        })
        .collect())
}

/// Ids of the imported dictionaries.
pub fn imported_ids(data: &DataDir) -> Result<Vec<String>> {
    Ok(imported_dicts(data)?.into_iter().map(|d| d.id).collect())
}

/// Run `edit` on the registry under its lock; it returns true when it changed the list,
/// which is then written back atomically.
pub fn update_registry<T>(
    data: &DataDir,
    edit: impl FnOnce(&mut Vec<Value>) -> Result<(T, bool)>,
) -> Result<T> {
    let _lock = lock_exclusive(&data.file("imported.lock"))?;
    let mut registry = read_registry(data)?;
    let Some(items) = registry["items"].as_array_mut() else {
        bail!("imported.json has no items list");
    };
    let (out, changed) = edit(items)?;
    if changed {
        // flushed to disk: losing the registry loses track of every import
        let text = serde_json::to_string_pretty(&registry)?;
        write_atomic_with(&registry_path(data), Durability::Sync, |w| {
            Ok(w.write_all(text.as_bytes())?)
        })?;
    }
    Ok(out)
}

/// True if the registry file exists, whatever it holds.
pub fn has_registry(data: &DataDir) -> bool {
    registry_path(data).is_file()
}

/// Check an import's storage id against the registry under its lock, run `publish`, and only
/// then record the entry, so a failed publish leaves no entry. `may_claim` is given the source an
/// entry of the same id records (none for a legacy entry) and the name its bundle wrote, and says
/// whether this source may take it over. `written` is this bundle's name before cleaning, which
/// is recorded; `name` is what it is shown as.
pub fn register_import(
    data: &DataDir,
    name: &str,
    written: &str,
    id: &str,
    source: &str,
    may_claim: impl FnOnce(Option<&str>, Option<&str>) -> bool,
    publish: impl FnOnce() -> Result<()>,
) -> Result<bool> {
    register(data, (written, name), id, Some(source), may_claim, publish)
}

/// Register fixture data in the legacy registry format.
#[cfg(test)]
pub fn register_dict(data: &DataDir, title: &str, id: &str) -> Result<bool> {
    register(data, (title, title), id, None, |_, _| true, || Ok(()))
}

fn register(
    data: &DataDir,
    (written, name): (&str, &str),
    id: &str,
    source: Option<&str>,
    may_claim: impl FnOnce(Option<&str>, Option<&str>) -> bool,
    publish: impl FnOnce() -> Result<()>,
) -> Result<bool> {
    if !is_safe_id(id) {
        bail!("'{id}' cannot name a dictionary folder");
    }
    update_registry(data, |items| {
        let existing = items.iter_mut().find(|i| {
            i["arg"]
                .as_str()
                .is_some_and(|arg| arg.eq_ignore_ascii_case(id))
        });
        let Some(item) = existing else {
            publish()?;
            let mut item = json!({"title": written, "arg": id});
            if let Some(source) = source {
                record(&mut item, written, name, source);
            }
            items.push(item);
            return Ok((true, true));
        };
        let Some(source) = source else {
            return Ok((false, false));
        };
        if item["arg"] == id
            && (item["source"] == source
                || may_claim(item["source"].as_str(), item["title"].as_str()))
        {
            publish()?;
            return Ok((false, record(item, written, name, source)));
        }
        let from = item["source"]
            .as_str()
            .map_or_else(String::new, |s| format!(" (from {s})"));
        bail!(
            "'{name}' maps to storage id '{id}', already used by {:?}{from}; nothing was imported",
            shown_title(item).unwrap_or_default()
        );
    })
}
