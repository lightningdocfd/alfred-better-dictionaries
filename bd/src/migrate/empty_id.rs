//! `bd` before 0.10.0 gave a bundle whose identifier is empty the id `""`, so its files lie in
//! the data folder itself and the entry is skipped like any other unsafe id.
use crate::graph::{self, Graph};
use crate::pack::{definition_hashes, index_ok, is_damaged};
use crate::store::{copy_atomic, imported_ids, is_safe_id, update_registry, DataDir};
use crate::text::content_hash;
use crate::{dict, ui};
use anyhow::{Context, Result};
use serde_json::Value;
use std::path::Path;

/// Move such a dictionary into a folder of its own and point its registry entry and its keyword
/// there; if the same definitions have been imported again since, drop the entry, pack and index
/// instead. Callers hold the data folder and keep other migrations out.
pub fn adopt(data: &DataDir, wf_dir: &Path) -> Result<()> {
    // a damaged registry is for the migration to report, and holds no upgrade back
    if imported_ids(data).is_err() {
        return Ok(());
    }
    let mut moved_pages = false;
    let adopted = update_registry(data, |items| {
        let Some(at) = items
            .iter()
            .position(|i| i["arg"] == "" && i["title"].is_string())
        else {
            return Ok((false, false));
        };
        let title = items[at]["title"].clone();
        let (pack, html) = (data.pack(""), data.legacy_html(""));
        // only a bundle without an identifier records its path as the source; the same title
        // alone could be another dictionary, so nothing goes unless the definitions match too
        let held = definition_hashes(&pack).ok().filter(|h| !h.is_empty());
        let again = items.iter().find_map(|i| {
            let id = i["arg"].as_str().filter(|id| is_safe_id(id))?;
            let same = i["title"] == title && i["source"].as_str()?.starts_with("path:");
            let copy = || definition_hashes(&data.pack(id)).ok();
            // an index that does not pair (a damaged header) would leave the copy unsearchable
            (same && held.is_some() && index_ok(data, id) && copy() == held).then(|| id.to_string())
        });
        let id = again.clone().unwrap_or_else(|| free_id(items));
        let here = pack.exists() || html.is_dir();
        // moved already by a run that stopped before the registry was written
        let moved = data.pack(&id).exists() || data.legacy_html(&id).is_dir();
        if !here && !moved {
            return Ok((false, false));
        }
        // read before anything moves, so a plist that cannot be read changes nothing
        let _wf_lock = graph::lock_workflow(wf_dir)?;
        let plist = wf_dir.join("info.plist");
        let wf = plist.exists().then(|| Graph::load(&plist)).transpose()?;
        if again.is_none() {
            std::fs::create_dir_all(data.dict_dir(&id))?;
            // linked, not moved: until the registry is written nothing may replace the only copy,
            // and an older bd still finds everything if the upgrade stops
            for (from, to) in [(&pack, data.pack(&id)), (&data.index(""), data.index(&id))] {
                if from.exists() {
                    link(from, &to)?;
                }
            }
            if html.is_dir() {
                link_dir(&html, &data.legacy_html(&id))
                    .with_context(|| format!("linking {}", html.display()))?;
                moved_pages = true;
            }
        }
        if let Some(mut wf) = wf {
            if wf.retarget_legacy_search("", &id) {
                wf.save()?;
            }
        }
        if again.is_some() {
            items.remove(at);
        } else {
            items[at]["arg"] = Value::from(id.as_str());
            items[at]["adopted"] = Value::from(true);
        }
        ui::log_line(
            data,
            &format!("{title}: stored without an identifier, now {id}"),
        );
        Ok((true, true))
    })?;
    if adopted {
        let _ = std::fs::remove_file(data.index(""));
        let _ = std::fs::remove_file(data.pack(""));
    }
    if adopted && moved_pages {
        let _ = std::fs::remove_dir_all(data.legacy_html(""));
    }
    Ok(())
}

/// Give `to` the contents of `from`, leaving `from` in place.
fn link(from: &Path, to: &Path) -> Result<()> {
    let _ = std::fs::remove_file(to);
    std::fs::hard_link(from, to).or_else(|_| copy_atomic(from, to))
}

/// [`link`] every page of a flat folder.
fn link_dir(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        link(&entry.path(), &to.join(entry.file_name()))?;
    }
    Ok(())
}

/// Whether `id` holds an adopted dictionary that no import has claimed yet and `words` are
/// other definitions. Nothing but those tells whose it is: an older bd recorded no source.
/// A damaged pack is anyone's of that title to repair.
pub fn differs_from_adopted(
    data: &DataDir,
    id: &str,
    words: &[(String, Vec<String>)],
) -> Result<bool> {
    let unclaimed = update_registry(data, |items| {
        let found = items
            .iter()
            .any(|i| i["arg"] == id && i["adopted"] == true && i["source"].is_null());
        Ok((found, false))
    })?;
    if !unclaimed {
        return Ok(false);
    }
    let mut new: Vec<u64> = words
        .iter()
        .filter(|(word, _)| !word.is_empty())
        .flat_map(|(_, defs)| defs)
        .map(|d| content_hash(d.as_bytes()))
        .collect();
    new.sort_unstable();
    let pack = data.pack(id);
    let held = definition_hashes(&pack);
    let damaged = pack.exists() && (held.is_err() || is_damaged(data, id));
    Ok(!damaged && held.ok() != Some(new))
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
    use crate::store::{register_dict, temp_path};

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
        assert!(!data.index("").exists() && data.index("dict").exists());
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    /// `old_layout`, and a later import of an entry titled alike whose definition is `text`.
    fn imported_again(text: &str) -> DataDir {
        let data = old_layout();
        let id = "dict-Book-1";
        let d = format!(r#"<d:entry d:title="a">{text}</d:entry>"#);
        pack_and_index(&data, id, vec![("a".into(), vec![d])]).unwrap();
        let entry = r#"{"title":"Book","arg":"dict-Book-1","source":"path:/b"}"#;
        let registry = format!(r#"{{"items":[{{"title":"Book","arg":""}},{entry}]}}"#);
        std::fs::write(data.file("imported.json"), registry).unwrap();
        data
    }

    #[test]
    fn a_dictionary_imported_again_is_not_listed_twice() {
        let data = imported_again("x");
        adopt(&data, data.path()).unwrap();
        assert_eq!(imported_ids(&data).unwrap(), ["dict-Book-1"]);
        assert!(!data.pack("").exists() && !data.index("").exists());
        assert!(!data.dict_dir("dict").exists());
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn another_dictionary_of_the_same_title_loses_nothing() {
        let data = imported_again("something else");
        adopt(&data, data.path()).unwrap();
        assert_eq!(imported_ids(&data).unwrap(), ["dict", "dict-Book-1"]);
        assert!(data.pack("dict").exists() && data.index("dict").exists());
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn a_copy_whose_pack_no_longer_pairs_is_not_trusted() {
        let data = imported_again("x");
        // the generation id in the header
        let mut pack = std::fs::read(data.pack("dict-Book-1")).unwrap();
        pack[8] ^= 0xff;
        std::fs::write(data.pack("dict-Book-1"), pack).unwrap();
        adopt(&data, data.path()).unwrap();
        assert_eq!(imported_ids(&data).unwrap(), ["dict", "dict-Book-1"]);
        assert!(index_ok(&data, "dict"));
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn nothing_that_takes_dict_before_the_registry_is_written_replaces_the_only_copy() {
        let data = old_layout();
        // a folder where the registry's temp file goes stops its write
        let blocker = temp_path(&data.file("imported.json"));
        std::fs::create_dir(&blocker).unwrap();
        assert!(adopt(&data, data.path()).is_err());
        std::fs::remove_dir(&blocker).unwrap();
        // an import of a bundle identified as `dict`
        let d = r#"<d:entry d:title="b">y</d:entry>"#.to_string();
        pack_and_index(&data, "dict", vec![("b".into(), vec![d])]).unwrap();
        register_dict(&data, "Other", "dict").unwrap();
        let theirs = std::fs::read(data.pack("dict")).unwrap();
        adopt(&data, data.path()).unwrap();
        assert_eq!(imported_ids(&data).unwrap(), ["dict-2", "dict"]);
        assert!(index_ok(&data, "dict-2") && !data.pack("").exists());
        assert_eq!(std::fs::read(data.pack("dict")).unwrap(), theirs);
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn only_the_same_definitions_or_a_damaged_pack_let_an_import_claim_it() {
        let data = old_layout();
        register_dict(&data, "Other", "dict").unwrap();
        adopt(&data, data.path()).unwrap();
        let words = |text: &str| {
            let d = format!(r#"<d:entry d:title="a">{text}</d:entry>"#);
            vec![("a".to_string(), vec![d])]
        };
        let same = vec![(
            "a".into(),
            vec![r#"<d:entry d:title="a">x</d:entry>"#.into()],
        )];
        assert!(!differs_from_adopted(&data, "dict-2", &same).unwrap());
        assert!(differs_from_adopted(&data, "dict-2", &words("y")).unwrap());
        std::fs::write(data.pack("dict-2"), "damaged").unwrap();
        assert!(!differs_from_adopted(&data, "dict-2", &words("y")).unwrap());
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn old_pages_are_not_stranded_by_a_stop_before_the_registry_is_written() {
        let data = old_layout();
        std::fs::remove_file(data.pack("")).unwrap();
        std::fs::remove_file(data.index("")).unwrap();
        std::fs::create_dir(data.legacy_html("")).unwrap();
        std::fs::write(data.legacy_html("").join("a.html"), "page").unwrap();
        let blocker = temp_path(&data.file("imported.json"));
        std::fs::create_dir(&blocker).unwrap();
        assert!(adopt(&data, data.path()).is_err());
        std::fs::remove_dir(&blocker).unwrap();
        register_dict(&data, "Other", "dict").unwrap();
        adopt(&data, data.path()).unwrap();
        assert!(data.legacy_html("dict-2").join("a.html").exists());
        assert!(!data.legacy_html("").exists());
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
