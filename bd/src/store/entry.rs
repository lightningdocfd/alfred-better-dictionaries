//! What a registry entry records about the bundle last imported into it, and which entry a
//! bundle is.

use super::{read_registry, DataDir};
use crate::dict;
use anyhow::Result;
use serde_json::{json, Value};
use std::path::Path;

/// The title to show for an entry. The registry holds the name as the bundle writes it, which
/// is what `bd`, old or new, matches on, so it is cleaned on the way out; `display` stands in for
/// a blank one and is never matched.
pub(super) fn shown_title(item: &Value) -> Option<String> {
    let title = item["title"].as_str()?;
    let shown =
        dict::clean_name(title).or_else(|| item["display"].as_str().and_then(dict::clean_name));
    Some(shown.unwrap_or_else(|| "Dictionary".to_string()))
}

/// Set what an entry records about the bundle last imported into it, which it writes as
/// `written` and which is shown as `name`; true if that changed it.
pub(super) fn record(item: &mut Value, written: &str, name: &str, source: &str) -> bool {
    let before = item.clone();
    item["title"] = json!(written);
    item["source"] = json!(source);
    if dict::clean_name(written).is_none() {
        item["display"] = json!(name);
    } else if let Some(fields) = item.as_object_mut() {
        fields.remove("display");
    }
    *item != before
}

/// The storage id for the bundle at `path`: [`dict::id_of`], except that a bundle without an
/// identifier keeps the shared `dict` entry an earlier import of it made.
pub fn storage_id(data: &DataDir, info: &plist::Dictionary, path: &Path) -> Result<String> {
    if dict::is_unidentified(info) {
        let registry = read_registry(data)?;
        let legacy = registry["items"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|i| i["arg"] == dict::UNIDENTIFIED_ID);
        if let Some(item) = legacy {
            let same = match item["source"].as_str() {
                // with no source the name is all there is, and a blank one names nothing
                None => item["title"].as_str().is_some_and(|t| {
                    dict::clean_name(t).is_some() && t == dict::written_name_of(info)
                }),
                Some(s) => {
                    s == dict::source_of(info, path)? || dict::is_earlier_source(info, path, s)
                }
            };
            if same {
                return Ok(dict::UNIDENTIFIED_ID.to_string());
            }
        }
    }
    Ok(dict::id_of(info, path))
}
