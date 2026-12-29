//! `bd` before 0.10.0 gave a bundle whose identifier is empty the id `""`, so its files lie in
//! the data folder itself and the entry is skipped like any other unsafe id.
use crate::graph::{self, Graph};
use crate::store::{is_safe_id, update_registry, DataDir};
use crate::{dict, ui};
use anyhow::{Context, Result};
use serde_json::Value;
use std::path::Path;

/// Move such a dictionary into a folder of its own and point its registry entry and its keyword
/// there; if it has been imported again since, drop the entry and its files instead. Callers
/// hold the migrate lock and the data folder.
pub fn adopt(data: &DataDir, wf_dir: &Path) -> Result<()> {
    update_registry(data, |items| {
        let Some(at) = items
            .iter()
            .position(|i| i["arg"] == "" && i["title"].is_string())
        else {
            return Ok(((), false));
        };
        let title = items[at]["title"].clone();
        // only a bundle without an identifier records its path as the source
        let again = items.iter().find_map(|i| {
            let id = i["arg"].as_str().filter(|id| is_safe_id(id))?;
            let same = i["title"] == title && i["source"].as_str()?.starts_with("path:");
            (same && data.pack(id).exists()).then(|| id.to_string())
        });
        let id = again.clone().unwrap_or_else(|| free_id(items));
        let (pack, html) = (data.pack(""), data.legacy_html(""));
        let here = pack.exists() || html.is_dir();
        // moved already by a run that stopped before the registry was written
        let moved = data.pack(&id).exists() || data.legacy_html(&id).is_dir();
        if !here && !moved {
            return Ok(((), false));
        }
        // read before anything moves, so a plist that cannot be read changes nothing
        let _wf_lock = graph::lock_workflow(wf_dir)?;
        let plist = wf_dir.join("info.plist");
        let wf = plist.exists().then(|| Graph::load(&plist)).transpose()?;
        if again.is_none() {
            std::fs::create_dir_all(data.dict_dir(&id))?;
            for (from, to) in [(&pack, data.pack(&id)), (&html, data.legacy_html(&id))] {
                if from.exists() {
                    std::fs::rename(from, &to)
                        .with_context(|| format!("moving {}", from.display()))?;
                }
            }
        }
        if let Some(mut wf) = wf {
            if wf.retarget_legacy_search("", &id) {
                wf.save()?;
            }
        }
        // the index is rebuilt from the pack; after a re-import the pack is not needed either
        let _ = std::fs::remove_file(data.index(""));
        if again.is_some() {
            let _ = std::fs::remove_file(&pack);
            items.remove(at);
        } else {
            items[at]["arg"] = Value::from(id.as_str());
        }
        ui::log_line(
            data,
            &format!("{title}: stored without an identifier, now {id}"),
        );
        Ok(((), true))
    })
}

/// `dict`, which a re-import of a bundle without an identifier takes over, or the first
/// numbered form of it that no entry holds.
fn free_id(items: &[Value]) -> String {
    let held = |id: &str| {
        items
            .iter()
            .filter_map(|i| i["arg"].as_str())
            .any(|arg| arg.eq_ignore_ascii_case(id))
    };
    std::iter::once(dict::UNIDENTIFIED_ID.to_string())
        .chain((2..).map(|n| format!("{}-{n}", dict::UNIDENTIFIED_ID)))
        .find(|id| !held(id))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pack::pack_and_index;
    use crate::store::{imported_ids, register_dict};

    /// A registry entry under the empty id, its pack and index in the data folder itself.
    fn old_layout() -> DataDir {
        let dir = std::env::temp_dir().join(format!("bd-empty-id-{}", uuid::Uuid::new_v4()));
        let data = DataDir::create(dir).unwrap();
        let d = r#"<d:entry d:title="a">x</d:entry>"#.to_string();
        pack_and_index(&data, "x", vec![("a".into(), vec![d])]).unwrap();
        std::fs::rename(data.pack("x"), data.pack("")).unwrap();
        std::fs::rename(data.index("x"), data.index("")).unwrap();
        let registry = r#"{"items":[{"title":"Book","arg":""}]}"#;
        std::fs::write(data.file("imported.json"), registry).unwrap();
        data
    }

    #[test]
    fn a_taken_id_is_never_overwritten() {
        let data = old_layout();
        register_dict(&data, "Other", "Dict").unwrap();
        adopt(&data, data.path()).unwrap();
        assert_eq!(imported_ids(&data).unwrap(), ["dict-2", "Dict"]);
        assert!(data.pack("dict-2").exists());
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn a_run_that_stopped_before_writing_the_registry_is_finished() {
        let data = old_layout();
        std::fs::create_dir_all(data.dict_dir("dict")).unwrap();
        std::fs::rename(data.pack(""), data.pack("dict")).unwrap();
        adopt(&data, data.path()).unwrap();
        assert_eq!(imported_ids(&data).unwrap(), ["dict"]);
        assert!(!data.index("").exists());
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn a_dictionary_imported_again_is_not_listed_twice() {
        let data = old_layout();
        let id = "dict-Book-1";
        let d = r#"<d:entry d:title="a">x</d:entry>"#.to_string();
        pack_and_index(&data, id, vec![("a".into(), vec![d])]).unwrap();
        let entry = r#"{"title":"Book","arg":"dict-Book-1","source":"path:/b"}"#;
        let registry = format!(r#"{{"items":[{{"title":"Book","arg":""}},{entry}]}}"#);
        std::fs::write(data.file("imported.json"), registry).unwrap();
        adopt(&data, data.path()).unwrap();
        assert_eq!(imported_ids(&data).unwrap(), [id]);
        assert!(!data.pack("").exists() && !data.index("").exists());
        assert!(!data.dict_dir("dict").exists());
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn a_plist_that_cannot_be_read_moves_nothing() {
        let data = old_layout();
        std::fs::write(data.file("info.plist"), "not a plist").unwrap();
        assert!(adopt(&data, data.path()).is_err());
        assert!(data.pack("").exists() && !data.dict_dir("dict").exists());
        std::fs::remove_dir_all(data.path()).unwrap();
    }
}
