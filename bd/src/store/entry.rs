//! What a registry entry records about the bundle last imported into it, and which entry a
//! bundle is.

use crate::dict;
use serde_json::{json, Value};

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
