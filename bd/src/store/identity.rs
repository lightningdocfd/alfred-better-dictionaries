//! Which registry entry an installed bundle belongs to. A bundle without an identifier takes its
//! id from its folder name, so the entry also has to be found once that folder is renamed.
use super::{is_safe_id, read_registry, DataDir};
use crate::dict;
use anyhow::Result;
use serde_json::Value;
use std::path::{Path, PathBuf};

/// The storage id for the bundle at `path`: [`dict::id_of`], except for a bundle without an
/// identifier. That keeps the entry recording its path, or the shared `dict` entry an earlier
/// import of it made, and takes a numbered id while its own belongs to a renamed folder.
pub fn storage_id(data: &DataDir, info: &plist::Dictionary, path: &Path) -> Result<String> {
    let own = dict::id_of(info, path);
    if !dict::is_unidentified(info) {
        return Ok(own);
    }
    let registry = read_registry(data)?;
    let source = dict::source_of(info, path)?;
    if let Some(id) = recording(&registry, &source) {
        return Ok(id.to_string());
    }
    if let Some(item) = entries(&registry).find(|i| i["arg"] == dict::UNIDENTIFIED_ID) {
        let same = match item["source"].as_str() {
            // with no source the name is all there is, and a blank one names nothing
            None => item["title"]
                .as_str()
                .is_some_and(|t| dict::clean_name(t).is_some() && t == dict::written_name_of(info)),
            Some(s) => dict::is_earlier_source(info, path, s),
        };
        if same {
            return Ok(dict::UNIDENTIFIED_ID.to_string());
        }
    }
    let renamed_away = |id: &str| {
        entries(&registry).any(|i| {
            i["arg"]
                .as_str()
                .is_some_and(|arg| arg.eq_ignore_ascii_case(id))
                && i["source"]
                    .as_str()
                    .is_some_and(|r| dict::is_other_folder(info, path, r))
        })
    };
    let mut id = own.clone();
    let mut n = 1;
    // a link records its target, so a retargeted one must not look like a renamed folder
    while !path.is_symlink() && renamed_away(&id) {
        n += 1;
        id = format!("{own}-{n}");
    }
    Ok(id)
}

/// The id to import the bundle at `path` under: [`storage_id`], unless no entry records a bundle
/// without an identifier and exactly one of its name records a path that has gone, as after its
/// folder was renamed, and no `namesake` is installed that it could be instead.
pub fn import_id(
    data: &DataDir,
    info: &plist::Dictionary,
    path: &Path,
    namesake: impl FnOnce() -> bool,
) -> Result<String> {
    let name = dict::name_of(info);
    // "Dictionary" also stands for any bundle that names itself nothing
    if dict::is_unidentified(info) && !name.is_empty() && name != "Dictionary" {
        let registry = read_registry(data)?;
        if recording(&registry, &dict::source_of(info, path)?).is_none() {
            let mut left = entries(&registry)
                .filter(|i| {
                    i["title"] == dict::written_name_of(info)
                        && i["source"]
                            .as_str()
                            .is_some_and(|r| dict::is_renamed_source(info, path, r))
                })
                .filter_map(|i| i["arg"].as_str().filter(|id| is_safe_id(id)));
            if let (Some(id), None) = (left.next(), left.next()) {
                if !namesake() {
                    return Ok(id.to_string());
                }
            }
        }
    }
    storage_id(data, info, path)
}

/// True if another bundle of `installed` without an identifier has the name of the one at `path`,
/// so a renamed folder cannot be told from it.
pub fn has_namesake(info: &plist::Dictionary, path: &Path, installed: &[PathBuf]) -> bool {
    let name = dict::written_name_of(info);
    let Ok(source) = dict::source_of(info, path) else {
        return true;
    };
    installed.iter().any(|other| {
        dict::read_info(other).is_ok_and(|info| {
            dict::is_unidentified(&info)
                && dict::written_name_of(&info) == name
                && dict::source_of(&info, other).is_ok_and(|s| s != source)
        })
    })
}

fn entries(registry: &Value) -> impl Iterator<Item = &Value> {
    registry["items"].as_array().into_iter().flatten()
}

/// The id of the entry that records `source`.
fn recording<'a>(registry: &'a Value, source: &str) -> Option<&'a str> {
    entries(registry)
        .filter(|i| i["source"] == source)
        .find_map(|i| i["arg"].as_str().filter(|id| is_safe_id(id)))
}

#[cfg(test)]
mod tests;
