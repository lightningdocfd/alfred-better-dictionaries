use super::*;

mod names;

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

#[test]
fn repairing_a_deleted_argument_keeps_the_users_triggers() {
    let root = template_in_tmp("orphaned-triggers");
    let data = DataDir::create(root.join("data")).unwrap();
    let a = book(&root, "A.dictionary", Some("x.a"), "Crash Book");
    let plist = root.join("info.plist");
    import(&data, &root, &a, Objects::Create).unwrap();
    // delete the argument as Alfred does, and set a keyword on the generated input
    let mut wf = Graph::load(&plist).unwrap();
    let of_type = |wf: &Graph, kind: &str| -> Vec<String> {
        graph::objects(&wf.root)
            .filter(|o| o["type"].as_string() == Some(kind))
            .filter_map(|o| Some(o["uid"].as_string()?.to_owned()))
            .filter(|uid| {
                let ui = wf.root["uidata"].as_dictionary().unwrap().get(uid);
                ui.and_then(plist::Value::as_dictionary)
                    .is_some_and(|ui| ui.contains_key("noexport"))
            })
            .collect()
    };
    let kinds = [graph::KEYWORD, graph::HOTKEY, graph::FALLBACK];
    let before = kinds.map(|kind| of_type(&wf, kind));
    let argument = of_type(&wf, graph::ARGUMENT).remove(0);
    for object in wf.root.get_mut("objects").unwrap().as_array_mut().unwrap() {
        let object = object.as_dictionary_mut().unwrap();
        if object["uid"].as_string() == Some(before[0][0].as_str()) {
            let config = object.get_mut("config").unwrap();
            let config = config.as_dictionary_mut().unwrap();
            config.insert("keyword".into(), "cb".into());
        }
    }
    let objects = wf.root.get_mut("objects").unwrap().as_array_mut().unwrap();
    objects.retain(|o| o.as_dictionary().unwrap()["uid"].as_string() != Some(argument.as_str()));
    for key in ["uidata", "connections"] {
        let map = wf.root.get_mut(key).unwrap().as_dictionary_mut().unwrap();
        map.remove(&argument);
    }
    // one trigger keeps a dangling edge, the others none, as a re-install could leave them
    for uid in [&before[0][0], &before[1][0]] {
        let map = wf.root.get_mut("connections").unwrap();
        map.as_dictionary_mut().unwrap().remove(uid);
    }
    // Alfred saves positions as reals
    for uid in before.iter().flatten() {
        let map = wf.root.get_mut("uidata").unwrap().as_dictionary_mut();
        let ui = map.unwrap().get_mut(uid).unwrap();
        let ui = ui.as_dictionary_mut().unwrap();
        ui.insert("ypos".into(), plist::Value::Real(4321.0));
    }
    wf.save().unwrap();

    let line = import(&data, &root, &a, Objects::Create).unwrap();
    assert!(line.contains("(workflow updated)"), "{line}");
    let wf = Graph::load(&plist).unwrap();
    assert!(wf.has_search_for("x-a"));
    assert_eq!(kinds.map(|kind| of_type(&wf, kind)), before);
    let argument = of_type(&wf, graph::ARGUMENT).remove(0);
    assert_eq!(wf.ypos(&argument), Some(4321));
    for uid in before.iter().flatten() {
        let edges = wf.root["connections"].as_dictionary().unwrap()[uid]
            .as_array()
            .unwrap();
        assert_eq!(edges.len(), 1);
        let edge = edges[0].as_dictionary().unwrap();
        assert_eq!(edge["destinationuid"].as_string(), Some(argument.as_str()));
    }
    let saved = std::fs::read(&plist).unwrap();
    let line = import(&data, &root, &a, Objects::Create).unwrap();
    assert!(line.contains("already in the workflow"), "{line}");
    assert_eq!(std::fs::read(&plist).unwrap(), saved);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_shared_name_does_not_hand_one_dictionarys_triggers_to_another() {
    let root = template_in_tmp("same-name-triggers");
    let data = DataDir::create(root.join("data")).unwrap();
    let a = book(&root, "A.dictionary", Some("x.a"), "Crash Book");
    let b = book(&root, "B.dictionary", Some("x.b"), "Crash Book");
    let plist = root.join("info.plist");
    import(&data, &root, &a, Objects::Create).unwrap();
    import(&data, &root, &b, Objects::Create).unwrap();
    let arguments = ["x-a", "x-b"].map(|id| argument_of(&Graph::load(&plist).unwrap(), id));
    let triggers = arguments
        .each_ref()
        .map(|argument| feeders(&plist, argument));
    assert_eq!(triggers.each_ref().map(Vec::len), [3, 3]);

    // only A's argument is gone: its own triggers are unambiguous and come back
    delete(&plist, &arguments[0]);
    import(&data, &root, &a, Objects::Create).unwrap();
    let new_a = argument_of(&Graph::load(&plist).unwrap(), "x-a");
    assert_eq!(feeders(&plist, &new_a), triggers[0]);
    assert_eq!(feeders(&plist, &arguments[1]), triggers[1]);

    // both are gone: nothing says whose triggers are whose, so neither takes them
    delete(&plist, &new_a);
    delete(&plist, &arguments[1]);
    for (bundle, id) in [(&a, "x-a"), (&b, "x-b")] {
        import(&data, &root, bundle, Objects::Create).unwrap();
        let wf = Graph::load(&plist).unwrap();
        let new = feeders(&plist, &argument_of(&wf, id));
        assert_eq!(new.len(), 3);
        assert!(new.iter().all(|uid| !triggers.concat().contains(uid)));
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_first_import_leaves_the_triggers_a_namesake_lost() {
    let root = template_in_tmp("namesake-first-import");
    let data = DataDir::create(root.join("data")).unwrap();
    let a = book(&root, "A.dictionary", Some("x.a"), "Crash Book");
    let b = book(&root, "B.dictionary", Some("x.b"), "Crash Book");
    let plist = root.join("info.plist");
    import(&data, &root, &b, Objects::Create).unwrap();
    let argument = argument_of(&Graph::load(&plist).unwrap(), "x-b");
    let lost = feeders(&plist, &argument);
    delete(&plist, &argument);
    import(&data, &root, &a, Objects::Create).unwrap();
    let new = feeders(&plist, &argument_of(&Graph::load(&plist).unwrap(), "x-a"));
    assert_eq!(new.len(), 3);
    assert!(new.iter().all(|uid| !lost.contains(uid)));
    std::fs::remove_dir_all(root).unwrap();
}

fn argument_of(wf: &Graph, id: &str) -> String {
    graph::objects(&wf.root)
        .find(|o| {
            let variables = o.get("config").and_then(plist::Value::as_dictionary);
            let variables = variables.and_then(|c| c.get("variables")?.as_dictionary());
            variables.and_then(|v| v.get("dict_id")?.as_string()) == Some(id)
        })
        .and_then(|o| o["uid"].as_string())
        .unwrap()
        .to_owned()
}

/// The objects connected to `uid`, sorted.
fn feeders(plist: &Path, uid: &str) -> Vec<String> {
    let wf = Graph::load(plist).unwrap();
    let mut from: Vec<String> = wf.root["connections"]
        .as_dictionary()
        .unwrap()
        .iter()
        .filter(|(_, edges)| {
            edges.as_array().unwrap().iter().any(|edge| {
                edge.as_dictionary().unwrap()["destinationuid"].as_string() == Some(uid)
            })
        })
        .map(|(src, _)| src.clone())
        .collect();
    from.sort();
    from
}

/// Delete an object as Alfred does, with the connections to it.
fn delete(plist: &Path, uid: &str) {
    let mut wf = Graph::load(plist).unwrap();
    let objects = wf.root.get_mut("objects").unwrap().as_array_mut().unwrap();
    objects.retain(|o| o.as_dictionary().unwrap()["uid"].as_string() != Some(uid));
    let connections = wf.root.get_mut("connections").unwrap();
    let connections = connections.as_dictionary_mut().unwrap();
    connections.remove(uid);
    for (_, edges) in connections.iter_mut() {
        edges.as_array_mut().unwrap().retain(|edge| {
            edge.as_dictionary().unwrap()["destinationuid"].as_string() != Some(uid)
        });
    }
    wf.save().unwrap();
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
