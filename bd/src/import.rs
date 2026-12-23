//! `bd import`: bring one Apple dictionary into the data folder and, optionally, the workflow.
use crate::graph::{self, Graph};
use crate::store::{register_import, share_data, storage_id, DataDir};
use crate::{appledict, dict, pack, ui};
use anyhow::{bail, Context, Result};
use std::path::Path;

/// Whether an import also gives the dictionary its own keyword and hotkey in the workflow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Objects {
    Create,
    Skip,
}

/// Import the dictionary at `dict_path`; the same source is rebuilt in place. Returns the
/// line that says what was imported.
/// Holds the data folder shared throughout, so a factory reset never runs halfway through.
pub fn import(data: &DataDir, wf_dir: &Path, dict_path: &Path, objects: Objects) -> Result<String> {
    import_with_paths(data, wf_dir, dict_path, objects, dict::all_paths)
}

fn import_with_paths(
    data: &DataDir,
    wf_dir: &Path,
    dict_path: &Path,
    objects: Objects,
    installed: impl FnOnce() -> Vec<std::path::PathBuf>,
) -> Result<String> {
    let _writing = share_data(data)?;
    let info = dict::read_info(dict_path)?;
    let name = dict::name_of(&info);
    if dict::is_impostor(&info, dict_path) {
        bail!("{name} claims to be one of Apple's built-in dictionaries but macOS did not install it; nothing was imported");
    }
    let id = storage_id(data, &info, dict_path)?;
    let source = dict::source_of(&info, dict_path)?;
    let body = dict::body_path(dict_path).context("no Body.data in dictionary")?;

    // found out before publishing, so a workflow that cannot take the keyword changes nothing
    if objects == Objects::Create {
        with_workflow_objects(&wf_dir.join("info.plist"), &name, &id)?;
    }

    ui::notify(data, &format!("Importing {name}"), "reading dictionary…");
    let definitions = appledict::definitions(&body)?;
    let total = definitions.len();
    let words = pack::group_by_title(definitions);
    let skipped = total - words.iter().map(|(_, defs)| defs.len()).sum::<usize>();
    if skipped > 0 {
        ui::log_line(
            data,
            &format!("{name}: {skipped} entries without a title were skipped"),
        );
    }
    // an import with nothing in it would replace a working dictionary with an empty one
    if words.is_empty() {
        bail!("{name} has no definitions; nothing was imported");
    }
    // An entry recorded in an earlier form (or with no source) is claimed unless another installed
    // bundle has the same id: then only a unique, unchanged name takes it. A renamed folder keeps
    // its entry while the name is unchanged and the recorded bundle is no longer installed.
    let may_claim = |recorded: Option<&str>, title_matches: bool| {
        let renamed = recorded.filter(|r| title_matches && dict::is_renamed_source(&info, r));
        if renamed.is_none()
            && recorded.is_some_and(|r| !dict::is_earlier_source(&info, dict_path, r))
        {
            return false;
        }
        let others: Vec<(String, String)> = installed()
            .into_iter()
            .filter_map(|path| {
                let info = dict::read_info(&path).ok()?;
                let other = dict::source_of(&info, &path).ok()?;
                (dict::id_of(&info, &path) == id && other != source)
                    .then(|| (other, dict::name_of(&info)))
            })
            .collect();
        if let Some(recorded) = renamed {
            return others.iter().all(|(other, _)| other != recorded);
        }
        match others.split_first() {
            None => true,
            Some(((_, first), rest)) => {
                title_matches && *first != name && rest.iter().all(|(_, n)| *n != name)
            }
        }
    };
    let (n, added) = pack::pack_import(data, &id, words, |publish| {
        register_import(data, &name, &id, &source, may_claim, publish)
    })?;

    if objects == Objects::Create {
        // two imports at once must not both load, edit and save the same plist
        let _wf_lock = graph::lock_workflow(wf_dir)?;
        if let Some(wf) = with_workflow_objects(&wf_dir.join("info.plist"), &name, &id)? {
            wf.save()?;
        }
    }
    let (title, detail) = if added {
        (format!("Imported {name}"), format!("{n} entries"))
    } else {
        (
            format!("Re-imported {name}"),
            format!("{n} entries (already in the workflow)"),
        )
    };
    let detail = match skipped {
        0 => detail,
        n => format!("{detail}, {n} entries without a readable title skipped"),
    };
    ui::notify(data, &title, &detail);
    Ok(format!("{title}: {detail}"))
}

/// Where the first imported dictionary's objects sit on the canvas; each further one goes a row down.
const JUNCTION_AT: (i64, i64) = (550, 40);
const HOTKEY_AT: (i64, i64) = (650, 15);
const FALLBACK_AT: (i64, i64) = (810, 15);
const SEARCH_AT: (i64, i64) = (970, 15);
const ROW_HEIGHT: i64 = 180;

/// The workflow at `plist` with the dictionary's objects added and not yet saved, or `None` if it
/// already searches the dictionary.
fn with_workflow_objects(plist: &Path, name: &str, id: &str) -> Result<Option<Graph>> {
    let mut wf = Graph::load(plist)?;
    if wf.has_search_for(id) {
        return Ok(None);
    }
    add_workflow_objects(&mut wf, name, id)?;
    Ok(Some(wf))
}

/// Add the keyword, hotkey, fallback and wiring for one dictionary.
fn add_workflow_objects(wf: &mut Graph, name: &str, id: &str) -> Result<()> {
    for (uid, what) in [
        (graph::ROUTER, "router"),
        (graph::LOOKUP_OPENER, "object that opens definitions"),
    ] {
        if !wf.has_object(uid) {
            bail!(
                "the workflow's {what} is missing; reinstall the workflow (imported data is kept)"
            );
        }
    }
    let junction = wf.new_junction()?;
    let hotkey = wf.new_hotkey(name)?;
    let fallback = wf.new_fallback(name, &format!("search {name}"))?;
    let sf = wf.new_script_filter(&format!("search {name}"), &graph::search_script(id), name)?;
    let (router_out, rows) = wf.add_router_output(graph::ROUTER, id)?;
    wf.connect(&hotkey, &sf, 0, None)?;
    wf.connect(&fallback, &sf, 0, None)?;
    wf.connect(&junction, &sf, 0, None)?;
    if wf.has_object(graph::PRONOUNCE) {
        wf.connect(&sf, graph::PRONOUNCE, graph::CMD, None)?;
    }
    wf.connect(&sf, graph::LOOKUP_OPENER, 0, None)?;
    if wf.has_object(graph::TEXT_VIEW) {
        wf.connect(&sf, graph::TEXT_VIEW, graph::ALT, None)?;
    }
    wf.connect(graph::ROUTER, &junction, 0, Some(&router_out))?;

    let off = ROW_HEIGHT * (i64::try_from(rows)? - 1);
    for (obj, (x, y)) in [
        (&junction, JUNCTION_AT),
        (&hotkey, HOTKEY_AT),
        (&fallback, FALLBACK_AT),
        (&sf, SEARCH_AT),
    ] {
        wf.set_pos(obj, "xpos", x)?;
        wf.set_pos(obj, "ypos", y + off)?;
    }
    wf.set_pos(graph::LOOKUP_OPENER, "ypos", SEARCH_AT.1 + off)
}

/// Add one dictionary's objects to the workflow at `plist` and save it.
#[cfg(test)]
pub fn create_workflow_objects(plist: &Path, name: &str, id: &str) -> Result<()> {
    let mut wf = Graph::load(plist)?;
    add_workflow_objects(&mut wf, name, id)?;
    wf.save()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn template_in_tmp(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("bd-{tag}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::copy(
            concat!(env!("CARGO_MANIFEST_DIR"), "/../info.plist"),
            dir.join("info.plist"),
        )
        .unwrap();
        dir
    }

    #[test]
    fn distinct_bundle_ids_cannot_overwrite_one_import() {
        for (original, collision) in [
            ("cache", "dict-cache"),
            ("dict-cache", "cache"),
            ("book.a", "book-a"),
            ("Book.a", "book.a"),
        ] {
            let root = template_in_tmp("colliding-bundles");
            let data = DataDir::create(root.join("data")).unwrap();
            let first = root.join("first.dictionary");
            let second = root.join("second.dictionary");
            appledict::test_bundle(&first, original, "A Book", "first");
            appledict::test_bundle(&second, collision, "A Book", "second");
            import(&data, &root, &first, Objects::Create).unwrap();
            let id = dict::id_of(&dict::read_info(&first).unwrap(), &first);
            let files = [
                data.pack(&id),
                data.index(&id),
                data.file("imported.json"),
                root.join("info.plist"),
            ];
            let bytes = || {
                files
                    .iter()
                    .map(|p| std::fs::read(p).unwrap())
                    .collect::<Vec<_>>()
            };
            let before = bytes();
            let err = import(&data, &root, &second, Objects::Create).unwrap_err();
            assert!(err.to_string().contains("already used"));
            assert_eq!(bytes(), before);
            appledict::test_bundle(&first, original, "Renamed Book", "updated");
            import(&data, &root, &first, Objects::Create).unwrap();
            let after = bytes();
            assert_ne!(after[0], before[0]);
            assert!(String::from_utf8_lossy(&after[2]).contains("Renamed Book"));
            assert_eq!(after[3], before[3]);
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn an_ambiguous_legacy_registration_keeps_its_original_pack() {
        let root = template_in_tmp("legacy-collision");
        let data = DataDir::create(root.join("data")).unwrap();
        let first = root.join("first.dictionary");
        let second = root.join("second.dictionary");
        appledict::test_bundle(&first, "cache", "A Book", "first");
        appledict::test_bundle(&second, "dict-cache", "A Book", "second");
        let id = "dict-cache";
        crate::store::register_dict(&data, "A Book", id).unwrap();
        let def = r#"<d:entry d:title="first">a definition</d:entry>"#;
        pack::pack_and_index(&data, id, vec![("first".into(), vec![def.into()])]).unwrap();
        let before = std::fs::read(data.pack(id)).unwrap();
        let err = import_with_paths(&data, &root, &second, Objects::Skip, || {
            vec![first.clone(), second.clone()]
        })
        .unwrap_err();
        assert!(err.to_string().contains("already used"));
        assert_eq!(std::fs::read(data.pack(id)).unwrap(), before);
        assert!(!std::fs::read_to_string(data.file("imported.json"))
            .unwrap()
            .contains("source"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_publish_that_fails_registers_nothing() {
        let root = template_in_tmp("publish-fails");
        let data = DataDir::create(root.join("data")).unwrap();
        let bundle = root.join("book.dictionary");
        appledict::test_bundle(&bundle, "example.book", "Book", "book");
        let id = "example-book";
        // a non-empty folder where index.bin belongs cannot be removed
        std::fs::create_dir_all(data.index(id).join("blocker")).unwrap();
        assert!(import(&data, &root, &bundle, Objects::Skip).is_err());
        assert!(crate::store::imported_ids(&data).unwrap().is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_dictionary_with_no_definitions_leaves_the_existing_import_alone() {
        let root = std::env::temp_dir().join(format!("bd-empty-{}", uuid::Uuid::new_v4()));
        let bundle = root.join("Empty.dictionary");
        std::fs::create_dir_all(bundle.join("Contents/Resources")).unwrap();
        let mut info = plist::Dictionary::new();
        info.insert("CFBundleIdentifier".into(), "com.example.empty".into());
        info.insert("CFBundleName".into(), "Empty".into());
        plist::Value::Dictionary(info)
            .to_file_xml(bundle.join("Contents/Info.plist"))
            .unwrap();
        // a header whose body ends where it starts: no sections at all
        let mut body = vec![0u8; 0x4c];
        body[0x40..0x44].copy_from_slice(&4i32.to_le_bytes());
        std::fs::write(bundle.join("Contents/Resources/Body.data"), body).unwrap();
        let data = DataDir::create(root.join("data")).unwrap();
        let id = "com-example-empty";
        let defn = r#"<d:entry d:title="kept">x</d:entry>"#.to_string();
        pack::pack_and_index(&data, id, vec![("kept".into(), vec![defn])]).unwrap();
        let before = std::fs::read(data.pack(id)).unwrap();
        let err = import(&data, &root, &bundle, Objects::Skip).unwrap_err();
        assert!(format!("{err:#}").contains("no definitions"), "{err:#}");
        assert_eq!(std::fs::read(data.pack(id)).unwrap(), before);
        assert!(crate::pack::index_ok(&data, id));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_new_dictionary_search_gets_option_return_for_the_text_view() {
        let dir = template_in_tmp("textview-wiring");
        let plist_path = dir.join("info.plist");
        create_workflow_objects(&plist_path, "Extra", "extra-dict").unwrap();
        let v = plist::Value::from_file(&plist_path).unwrap();
        let conns = v.as_dictionary().unwrap()["connections"]
            .as_dictionary()
            .unwrap();
        let to_text = |c: &plist::Value| {
            let c = c.as_dictionary().unwrap();
            c["destinationuid"].as_string() == Some("5D7A3F10-2B4E-4C8A-9E61-7A1C0B94D2E3")
                && c["modifiers"].as_signed_integer() == Some(graph::ALT)
        };
        let wired = conns
            .values()
            .filter(|l| l.as_array().unwrap().iter().any(to_text))
            .count();
        assert_eq!(
            wired, 3,
            "the lookup search, the template search and the new one"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_new_dictionary_search_is_wired_to_everything_it_needs() {
        let dir = template_in_tmp("all-wiring");
        let plist = dir.join("info.plist");
        create_workflow_objects(&plist, "Extra", "extra-dict").unwrap();
        let root = plist::Value::from_file(&plist).unwrap();
        let root = root.as_dictionary().unwrap();
        let conns = root["connections"].as_dictionary().unwrap();
        let script = graph::search_script("extra-dict");
        let search = root["objects"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(plist::Value::as_dictionary)
            .find(|o| {
                let config = o.get("config").and_then(plist::Value::as_dictionary);
                config.and_then(|c| c.get("script")?.as_string()) == Some(&script)
            })
            .and_then(|o| o["uid"].as_string())
            .unwrap();
        let wires = |from: &str| -> Vec<(String, i64)> {
            let list = conns.get(from).and_then(plist::Value::as_array);
            list.into_iter()
                .flatten()
                .map(|c| {
                    let c = c.as_dictionary().unwrap();
                    let to = c["destinationuid"].as_string().unwrap().to_string();
                    (to, c["modifiers"].as_signed_integer().unwrap_or(0))
                })
                .collect()
        };
        let mut out = wires(search);
        out.sort();
        let mut expected = vec![
            (graph::PRONOUNCE.to_string(), graph::CMD),
            (graph::LOOKUP_OPENER.to_string(), 0),
            (graph::TEXT_VIEW.to_string(), graph::ALT),
        ];
        expected.sort();
        assert_eq!(out, expected);
        // the hotkey, the fallback and the router's junction each lead to the search
        let feeders: Vec<&String> = conns
            .keys()
            .filter(|from| wires(from).iter().any(|(to, _)| to == search))
            .collect();
        assert_eq!(feeders.len(), 3, "{feeders:?}");
        let routed = wires(graph::ROUTER)
            .iter()
            .any(|(to, _)| feeders.iter().any(|f| *f == to));
        assert!(routed, "the router does not reach the new search");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_new_search_is_found_afterwards_so_a_reimport_does_not_add_it_twice() {
        let dir = template_in_tmp("has-search");
        let plist_path = dir.join("info.plist");
        assert!(!Graph::load(&plist_path)
            .unwrap()
            .has_search_for("extra-dict"));
        create_workflow_objects(&plist_path, "Extra", "extra-dict").unwrap();
        let wf = Graph::load(&plist_path).unwrap();
        assert!(wf.has_search_for("extra-dict"));
        assert!(
            !wf.has_search_for("extra"),
            "ids match whole, not by suffix"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Rewrite a test bundle's `Info.plist` without its identifier, or with another.
    fn set_info(bundle: &Path, id: Option<&str>, name: &str) {
        let mut info = plist::Dictionary::new();
        if let Some(id) = id {
            info.insert("CFBundleIdentifier".into(), id.into());
        }
        info.insert("CFBundleDisplayName".into(), name.into());
        plist::Value::Dictionary(info)
            .to_file_xml(bundle.join("Contents/Info.plist"))
            .unwrap();
    }

    fn book(root: &Path, dir: &str, id: Option<&str>, name: &str) -> std::path::PathBuf {
        let path = root.join(dir);
        appledict::test_bundle(&path, "x", name, "word");
        set_info(&path, id, name);
        path
    }

    fn titles(data: &DataDir) -> Vec<(String, String)> {
        crate::store::imported_dicts(data)
            .unwrap()
            .into_iter()
            .map(|d| (d.id, d.title))
            .collect()
    }

    #[test]
    fn two_bundles_sharing_an_identifier_do_not_replace_each_other() {
        let root = template_in_tmp("same-id");
        let data = DataDir::create(root.join("data")).unwrap();
        let a = book(&root, "A.dictionary", Some("x.same"), "French Slang");
        let b = book(&root, "B.dictionary", Some("x.same"), "Medical Terms");
        let skip = Objects::Skip;
        import(&data, &root, &a, skip).unwrap();
        let before = std::fs::read(data.pack("x-same")).unwrap();
        let err = import(&data, &root, &b, skip).unwrap_err().to_string();
        assert!(
            err.contains("already used") && err.contains("A.dictionary"),
            "{err}"
        );
        assert_eq!(std::fs::read(data.pack("x-same")).unwrap(), before);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_entry_recorded_by_identifier_alone_still_reimports_and_takes_the_new_title() {
        let root = template_in_tmp("old-source");
        let data = DataDir::create(root.join("data")).unwrap();
        let a = book(&root, "A.dictionary", Some("x.old"), "New Name");
        std::fs::write(
            data.file("imported.json"),
            r#"{"items":[{"title":"Old Name","arg":"x-old","source":"bundle:x.old"}]}"#,
        )
        .unwrap();
        import_with_paths(&data, &root, &a, Objects::Skip, || vec![a.clone()]).unwrap();
        assert_eq!(titles(&data), [("x-old".into(), "New Name".into())]);
        let saved = std::fs::read_to_string(data.file("imported.json")).unwrap();
        assert!(saved.contains("bundle:x.old/A.dictionary"), "{saved}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_bundle_claiming_to_be_apples_is_refused_outside_apples_folders() {
        let root = template_in_tmp("impostor");
        let data = DataDir::create(root.join("data")).unwrap();
        let a = book(
            &root,
            "N.dictionary",
            Some("com.apple.dictionary.NOAD"),
            "Fake",
        );
        let err = import(&data, &root, &a, Objects::Skip)
            .unwrap_err()
            .to_string();
        assert!(err.contains("built-in"), "{err}");
        assert!(titles(&data).is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn bundles_without_an_identifier_are_told_apart_and_survive_a_move() {
        let root = template_in_tmp("no-id");
        let data = DataDir::create(root.join("data")).unwrap();
        let a = book(&root, "First.dictionary", None, "First");
        let b = book(&root, "Second.dictionary", None, "Second");
        import(&data, &root, &a, Objects::Skip).unwrap();
        import(&data, &root, &b, Objects::Skip).unwrap();
        assert_eq!(titles(&data).len(), 2);
        let moved = root.join("elsewhere/First.dictionary");
        std::fs::create_dir_all(moved.parent().unwrap()).unwrap();
        std::fs::rename(&a, &moved).unwrap();
        import(&data, &root, &moved, Objects::Skip).unwrap();
        assert_eq!(titles(&data).len(), 2);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_renamed_bundle_folder_reimports_under_the_same_title_only() {
        let root = template_in_tmp("renamed-folder");
        let data = DataDir::create(root.join("data")).unwrap();
        let v1 = book(&root, "v1.dictionary", Some("x.a"), "Book");
        import(&data, &root, &v1, Objects::Skip).unwrap();
        let other = book(&root, "other.dictionary", Some("x.a"), "Other");
        import(&data, &root, &other, Objects::Skip).unwrap_err();
        let v2 = book(&root, "v2.dictionary", Some("x.a"), "Book");
        let installed = || vec![v1.clone(), v2.clone()];
        import_with_paths(&data, &root, &v2, Objects::Skip, installed).unwrap_err();
        std::fs::remove_dir_all(&v1).unwrap();
        import(&data, &root, &v2, Objects::Skip).unwrap();
        assert_eq!(titles(&data), [("x-a".into(), "Book".into())]);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_existing_shared_dict_entry_keeps_its_id() {
        let root = template_in_tmp("legacy-dict");
        let data = DataDir::create(root.join("data")).unwrap();
        let a = book(&root, "First.dictionary", None, "First");
        let b = book(&root, "Second.dictionary", None, "Second");
        let source = dict::source_of(&dict::read_info(&a).unwrap(), &a).unwrap();
        for recorded in [Some(source), None] {
            let mut item = serde_json::json!({"title": "First", "arg": "dict"});
            if let Some(source) = recorded {
                item["source"] = source.into();
            }
            let registry = serde_json::json!({"items": [item]}).to_string();
            std::fs::write(data.file("imported.json"), registry).unwrap();
            import(&data, &root, &a, Objects::Skip).unwrap();
            assert_eq!(titles(&data), [("dict".into(), "First".into())]);
            import(&data, &root, &b, Objects::Skip).unwrap();
            assert_eq!(titles(&data).len(), 2);
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_workflow_that_cannot_take_the_keyword_publishes_nothing() {
        let root = template_in_tmp("unusable-graph");
        let data = DataDir::create(root.join("data")).unwrap();
        let a = book(&root, "A.dictionary", Some("x.a"), "A");
        let plist = root.join("info.plist");
        let text = std::fs::read_to_string(&plist).unwrap();
        for uid in [graph::ROUTER, graph::LOOKUP_OPENER] {
            std::fs::write(&plist, text.replace(uid, "GONE")).unwrap();
            let err = import(&data, &root, &a, Objects::Create)
                .unwrap_err()
                .to_string();
            assert!(err.contains("is missing"), "{err}");
            assert!(!data.pack("x-a").exists());
            assert!(titles(&data).is_empty());
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn workflow_objects_are_found_without_notes_or_layout_templates() {
        let root = template_in_tmp("no-notes");
        let data = DataDir::create(root.join("data")).unwrap();
        let a = book(&root, "A.dictionary", Some("x.a"), "router");
        let plist = root.join("info.plist");
        let mut wf = plist::Value::from_file(&plist)
            .unwrap()
            .into_dictionary()
            .unwrap();
        wf.insert(
            "uidata".into(),
            plist::Value::Dictionary(Default::default()),
        );
        let templates = ["144E72F0", "761778DB", "CE509E43", "EAFA3DE4"];
        wf.get_mut("objects")
            .unwrap()
            .as_array_mut()
            .unwrap()
            .retain(|o| {
                let uid = o.as_dictionary().unwrap()["uid"].as_string().unwrap();
                !templates.iter().any(|t| uid.starts_with(t))
            });
        graph::write_plist(&plist, &plist::Value::Dictionary(wf)).unwrap();
        import(&data, &root, &a, Objects::Create).unwrap();
        assert!(Graph::load(&plist).unwrap().has_search_for("x-a"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn skipped_entries_are_counted_in_the_result_line() {
        let root = template_in_tmp("skipped");
        let data = DataDir::create(root.join("data")).unwrap();
        let a = book(&root, "A.dictionary", Some("x.a"), "A");
        let defs = [
            r#"<d:entry d:title="ok">x</d:entry>"#,
            "<d:entry>y</d:entry>",
        ];
        appledict::test_body(&a, &defs);
        let line = import(&data, &root, &a, Objects::Skip).unwrap();
        assert!(
            line.contains("1 entries without a readable title skipped"),
            "{line}"
        );
        assert!(std::fs::read_to_string(data.file("import.log"))
            .unwrap()
            .contains("skipped"));
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Run `work` on a thread while `held` is kept: it must not finish until the lock is dropped.
    fn waits_for(held: std::fs::File, work: impl FnOnce() + Send, meanwhile: impl FnOnce()) {
        std::thread::scope(|s| {
            let worker = s.spawn(work);
            std::thread::sleep(std::time::Duration::from_millis(500));
            let early = worker.is_finished();
            meanwhile();
            drop(held);
            assert!(!early, "finished while the lock was held");
        });
    }

    #[test]
    fn an_import_waits_for_a_factory_reset_to_release_the_data() {
        let root = template_in_tmp("data-lock");
        let data = DataDir::create(root.join("data")).unwrap();
        let a = book(&root, "A.dictionary", Some("x.a"), "A");
        let held = crate::store::try_own_data(&data).unwrap().unwrap();
        waits_for(
            held,
            || {
                import(&data, &root, &a, Objects::Skip).unwrap();
            },
            || assert!(!data.pack("x-a").exists()),
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_import_edits_the_workflow_only_under_its_lock() {
        let root = template_in_tmp("wf-lock");
        let data = DataDir::create(root.join("data")).unwrap();
        let a = book(&root, "A.dictionary", Some("x.a"), "A");
        let plist = root.join("info.plist");
        let before = std::fs::read(&plist).unwrap();
        let held = graph::lock_workflow(&root).unwrap();
        waits_for(
            held,
            || {
                import(&data, &root, &a, Objects::Create).unwrap();
            },
            || assert_eq!(std::fs::read(&plist).unwrap(), before),
        );
        assert_ne!(std::fs::read(&plist).unwrap(), before);
        std::fs::remove_dir_all(root).unwrap();
    }
}
