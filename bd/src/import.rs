//! `bd import`: bring one Apple dictionary into the data folder and, optionally, the workflow.
use crate::graph::{self, Graph};
use crate::store::{has_namesake, import_id, register_import, share_data, DataDir};
use crate::{appledict, dict, pack, ui};
use anyhow::{bail, Context, Result};
use std::cell::LazyCell;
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

pub(crate) fn import_with_paths(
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
    let installed = LazyCell::new(installed);
    let namesake = || has_namesake(&info, dict_path, &installed);
    let id = import_id(data, &info, dict_path, namesake)?;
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
    // bundle has the same id: then only a unique, unchanged name takes it. A renamed folder, such
    // as a new edition's, takes the entry, under any name, once the recorded bundle is gone. With
    // no identifier only the name tells which bundle it was, so the name must be unchanged and no
    // installed one may share it.
    let may_claim = |recorded: Option<&str>, title_matches: bool| {
        let renamed = recorded.filter(|r| dict::is_renamed_source(&info, dict_path, r));
        if renamed.is_none()
            && recorded.is_some_and(|r| !dict::is_earlier_source(&info, dict_path, r))
        {
            return false;
        }
        // moved or renamed without an identifier: only the name tells which bundle it was
        if let Some(recorded) = recorded.filter(|_| dict::is_unidentified(&info)) {
            if !title_matches || namesake() {
                return false;
            }
            // one moved under the same folder name competes by id too, as below
            if !dict::is_earlier_source(&info, dict_path, recorded) {
                return true;
            }
        }
        // A numbered id is no bundle's own, so rivals are those with this one's folder-derived
        // id. The shared `dict` entry belongs to no folder, so only that very id competes for it.
        let own = if id == dict::UNIDENTIFIED_ID {
            id.clone()
        } else {
            dict::id_of(&info, dict_path)
        };
        // a bundle imported from outside the dictionary folders is looked for beside this one
        let beside = renamed.and_then(|r| dict::old_bundle_beside(dict_path, r));
        let others: Vec<(String, String)> = installed
            .iter()
            .chain(beside.iter())
            .filter_map(|path| {
                let info = dict::read_info(path).ok()?;
                let other = dict::source_of(&info, path).ok()?;
                (dict::id_of(&info, path) == own && other != source)
                    .then(|| (other, dict::name_of(&info)))
            })
            .collect();
        if let Some(recorded) = renamed.filter(|_| !dict::is_unidentified(&info)) {
            return others.iter().all(|(other, _)| other != recorded);
        }
        match others.split_first() {
            None => true,
            Some(((_, first), rest)) => {
                title_matches && *first != name && rest.iter().all(|(_, n)| *n != name)
            }
        }
    };
    // publishing replaces the index that may be the only sign of an older --keep-backup
    crate::migrate::remember_earlier_keep(data)?;
    let (n, added) = pack::pack_import(data, &id, words, |publish| {
        register_import(data, &name, &id, &source, may_claim, publish)
    })?;

    // the dictionary is published by now, so a failure here must not be reported as a failed import
    let wired = match objects {
        Objects::Create => save_workflow_objects(wf_dir, &name, &id),
        Objects::Skip => Ok(false),
    };
    let title = if added {
        format!("Imported {name}")
    } else {
        format!("Re-imported {name}")
    };
    let mut detail = format!("{n} entries");
    if skipped > 0 {
        detail += &format!(", {skipped} entries without a readable title skipped");
    }
    match wired {
        Ok(true) if !added => detail += " (workflow updated)",
        Ok(false) if !added => detail += " (already in the workflow)",
        Ok(_) => {}
        Err(e) => {
            ui::log_line(data, &format!("ERROR (workflow, {name}): {e:?}"));
            // `.dict-import` does not offer a built-in dictionary again just for its keyword
            let retry = if dict::is_builtin(&id) {
                ""
            } else {
                "; run .dict-import again"
            };
            let why = format!("{e:#}").replace('\n', " ");
            detail += &format!(", but the workflow could not be updated: {why}{retry}");
        }
    }
    ui::notify(data, &title, &detail);
    Ok(format!("{title}: {detail}"))
}

/// Add or repair the dictionary's workflow objects; false if there was nothing to change, in
/// which case the workflow folder is not written to.
fn save_workflow_objects(wf_dir: &Path, name: &str, id: &str) -> Result<bool> {
    let plist = wf_dir.join("info.plist");
    // unlocked: the plist is replaced whole, and locking writes to the folder. A factory reset
    // can remove the objects after this returns, with or without a lock around the read.
    if with_workflow_objects(&plist, name, id)?.is_none() {
        return Ok(false);
    }
    // two imports at once must not both load, edit and save the same plist
    let _wf_lock = graph::lock_workflow(wf_dir)?;
    let Some(wf) = with_workflow_objects(&plist, name, id)? else {
        return Ok(false);
    };
    wf.save()?;
    Ok(true)
}

/// Prepare the dictionary's graph changes if the workflow has no working search for it.
fn with_workflow_objects(plist: &Path, name: &str, id: &str) -> Result<Option<Graph>> {
    let mut wf = Graph::load(plist)?;
    if wf.has_search_for(id) {
        return Ok(None);
    }
    add_workflow_objects(&mut wf, name, id)?;
    Ok(Some(wf))
}

/// Repair the existing argument or add the triggers and wiring for one dictionary.
fn add_workflow_objects(wf: &mut Graph, name: &str, id: &str) -> Result<()> {
    for (uid, what) in [
        (graph::LOOKUP_UI, "lookup interface"),
        (graph::LOOKUP_OPENER, "object that opens definitions"),
    ] {
        if !wf.has_object(uid) {
            bail!(
                "the workflow's {what} is missing; reinstall the workflow (imported data is kept)"
            );
        }
    }
    if wf.repair_dictionary_argument(id)? {
        return Ok(());
    }
    let title = format!("search {name}");
    let (argument, y) = wf.add_dictionary_argument(id)?;
    let keyword = wf.new_keyword(&title, name)?;
    let hotkey = wf.new_hotkey(name)?;
    let fallback = wf.new_fallback(name, &title)?;
    for (uid, x) in [(hotkey, 30), (fallback, 200), (keyword, 370)] {
        wf.set_pos(&uid, "xpos", x)?;
        wf.set_pos(&uid, "ypos", y)?;
        wf.connect(&uid, &argument, 0, None)?;
    }
    Ok(())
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
    fn a_re_import_before_the_migration_keeps_an_older_backup() {
        let root = template_in_tmp("older-backup");
        let data = DataDir::create(root.join("data")).unwrap();
        let book = root.join("book.dictionary");
        appledict::test_bundle(&book, "book", "A Book", "word");
        import(&data, &root, &book, Objects::Skip).unwrap();
        let mut index = std::fs::read(data.index("book")).unwrap();
        index[..8].copy_from_slice(b"BDIDX002");
        std::fs::write(data.index("book"), index).unwrap();
        std::fs::create_dir_all(data.file("db")).unwrap();
        // replaces the only index that shows an older bd kept the database
        import(&data, &root, &book, Objects::Skip).unwrap();
        crate::migrate::run(&data, &root, crate::migrate::Backup::Discard).unwrap();
        assert!(data.file("db").exists());
        std::fs::remove_dir_all(&root).unwrap();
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
    fn import_wires_all_three_triggers_through_one_dictionary_argument() {
        let dir = template_in_tmp("ui-wiring");
        let path = dir.join("info.plist");
        let data = DataDir::create(dir.join("data")).unwrap();
        let bundle = book(&dir, "Extra.dictionary", Some("extra.dict"), "Extra");
        import(&data, &dir, &bundle, Objects::Create).unwrap();
        let root = plist::Value::from_file(&path)
            .unwrap()
            .into_dictionary()
            .unwrap();
        let objects = root["objects"].as_array().unwrap();
        let ui_data = root["uidata"].as_dictionary().unwrap();
        let conns = root["connections"].as_dictionary().unwrap();
        let wires = |from: &str| {
            conns[from]
                .as_array()
                .unwrap()
                .iter()
                .map(|edge| {
                    let edge = edge.as_dictionary().unwrap();
                    assert_eq!(edge["modifiers"].as_signed_integer(), Some(0));
                    edge["destinationuid"].as_string().unwrap()
                })
                .collect::<Vec<_>>()
        };
        let mut added = objects
            .iter()
            .map(|o| o.as_dictionary().unwrap())
            .filter(|o| {
                let uid = o["uid"].as_string().unwrap();
                ui_data
                    .get(uid)
                    .and_then(plist::Value::as_dictionary)
                    .is_some_and(|ui| ui.contains_key("noexport"))
            })
            .collect::<Vec<_>>();
        added.sort_by_key(|o| o["type"].as_string().unwrap());
        let kinds: Vec<_> = added
            .iter()
            .map(|o| o["type"].as_string().unwrap())
            .collect();
        assert_eq!(
            kinds,
            [
                "alfred.workflow.input.keyword",
                "alfred.workflow.trigger.fallback",
                "alfred.workflow.trigger.hotkey",
                "alfred.workflow.utility.argument",
            ]
        );
        let [keyword, fallback, hotkey, argument] = added.as_slice() else {
            unreachable!()
        };
        let config = keyword["config"].as_dictionary().unwrap();
        assert_eq!(config["keyword"].as_string(), Some(""));
        assert_eq!(config["text"].as_string(), Some("search Extra"));
        assert_eq!(config["argumenttype"].as_signed_integer(), Some(1));
        let config = argument["config"].as_dictionary().unwrap();
        assert_eq!(config["passthroughargument"].as_boolean(), Some(true));
        assert_eq!(
            config["variables"].as_dictionary().unwrap()["dict_id"].as_string(),
            Some("extra-dict")
        );
        let argument_id = argument["uid"].as_string().unwrap();
        for feeder in [keyword, fallback, hotkey] {
            assert_eq!(wires(feeder["uid"].as_string().unwrap()), [argument_id]);
        }
        assert_eq!(wires(argument_id), ["5A9E0001-0000-4000-8000-000000000001"]);
        let before = std::fs::read(&path).unwrap();
        import(&data, &dir, &bundle, Objects::Create).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), before);
        // Alfred can retain an installed script filter when the user imports the new package.
        let legacy = book(&dir, "Legacy.dictionary", Some("legacy.dict"), "Legacy");
        let mut workflow = Graph::load(&path).unwrap();
        let script = workflow
            .new_script_filter(
                "search Legacy",
                "./search.sh \"$1\" \"legacy-dict\"",
                "Legacy",
            )
            .unwrap();
        workflow
            .connect(&script, graph::LOOKUP_OPENER, 0, None)
            .unwrap();
        workflow.save().unwrap();
        let before = std::fs::read(&path).unwrap();
        import(&data, &dir, &legacy, Objects::Create).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert!(pack::index_ok(&data, "legacy-dict"));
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
    fn a_new_edition_takes_over_once_the_recorded_bundle_is_gone() {
        let root = template_in_tmp("new-edition");
        let data = DataDir::create(root.join("data")).unwrap();
        let v1 = book(&root, "1e.dictionary", Some("x.a"), "Book (1st)");
        import(&data, &root, &v1, Objects::Skip).unwrap();
        let v2 = book(&root, "2e.dictionary", Some("x.a"), "Book (2nd)");
        // refused while the old one is installed, in the standard folders or beside the new one
        let elsewhere = root.join("new/2e.dictionary");
        std::fs::create_dir_all(elsewhere.parent().unwrap()).unwrap();
        book(&root, "new/2e.dictionary", Some("x.a"), "Book (2nd)");
        let installed = || vec![v1.clone(), elsewhere.clone()];
        import_with_paths(&data, &root, &elsewhere, Objects::Skip, installed).unwrap_err();
        import(&data, &root, &v2, Objects::Skip).unwrap_err();
        std::fs::remove_dir_all(&v1).unwrap();
        import(&data, &root, &v2, Objects::Skip).unwrap();
        assert_eq!(titles(&data), [("x-a".into(), "Book (2nd)".into())]);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_old_folder_name_that_opens_the_new_bundle_is_not_a_second_one() {
        let root = template_in_tmp("case-rename");
        let data = DataDir::create(root.join("data")).unwrap();
        let old = book(&root, "book.dictionary", Some("x.a"), "Book");
        import(&data, &root, &old, Objects::Skip).unwrap();
        let new = root.join("Book.dictionary");
        std::fs::rename(&old, &new).unwrap();
        // a volume that ignores case still opens the old name; elsewhere a link stands in for that
        if !old.exists() {
            std::os::unix::fs::symlink(&new, &old).unwrap();
        }
        import_with_paths(&data, &root, &new, Objects::Skip, Vec::new).unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_leftover_of_the_old_bundle_without_a_body_does_not_block_the_new_one() {
        let root = template_in_tmp("leftover");
        let data = DataDir::create(root.join("data")).unwrap();
        let old = book(&root, "1e.dictionary", Some("x.a"), "Book");
        import(&data, &root, &old, Objects::Skip).unwrap();
        std::fs::remove_file(dict::body_path(&old).unwrap()).unwrap();
        let new = book(&root, "2e.dictionary", Some("x.a"), "Book");
        import_with_paths(&data, &root, &new, Objects::Skip, Vec::new).unwrap();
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
        for uid in [graph::LOOKUP_UI, graph::LOOKUP_OPENER] {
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
    fn a_workflow_that_cannot_be_written_keeps_the_import_and_says_so() {
        for blocked in [
            ".info.plist.lock".to_string(),
            format!("info.plist.{}.tmp", std::process::id()),
        ] {
            let root = template_in_tmp("unwritable-workflow");
            let data = DataDir::create(root.join("data")).unwrap();
            let a = book(&root, "A.dictionary", Some("x.a"), "A");
            let plist = root.join("info.plist");
            let before = std::fs::read(&plist).unwrap();
            // a folder where a file belongs stops even root, unlike a read-only mode
            std::fs::create_dir(root.join(&blocked)).unwrap();
            let line = import(&data, &root, &a, Objects::Create).unwrap();
            assert!(line.contains("workflow could not be updated"), "{line}");
            assert!(line.contains(".dict-import again"), "{line}");
            assert_eq!(titles(&data).len(), 1);
            assert_eq!(std::fs::read(&plist).unwrap(), before);
            std::fs::remove_dir(root.join(&blocked)).unwrap();
            let line = import(&data, &root, &a, Objects::Create).unwrap();
            assert!(line.contains("(workflow updated)"), "{line}");
            assert!(Graph::load(&plist).unwrap().has_search_for("x-a"));
            // nothing left to add, so the workflow folder is not needed
            let _ = std::fs::remove_file(root.join(&blocked));
            std::fs::create_dir_all(root.join(&blocked).join("x")).unwrap();
            let line = import(&data, &root, &a, Objects::Create).unwrap();
            assert!(line.contains("(already in the workflow)"), "{line}");
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn workflow_objects_are_found_without_canvas_metadata() {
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
