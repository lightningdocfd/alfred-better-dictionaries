//! The stock graph, and installed graphs patched to it.
use super::*;
use crate::graph::{self, Graph};

#[test]
fn patching_an_installed_plist_takes_the_release_metadata() {
    let fields = |v: &str| {
        plist(&format!(
                "<dict><key>objects</key><array/><key>uidata</key><dict/><key>connections</key><dict/><key>version</key><string>{v}</string><key>createdby</key><string>{v}-author</string><key>webaddress</key><string>{v}-site</string><key>readme</key><string>{v}-readme</string><key>description</key><string>{v}-description</string></dict>"
            ))
    };
    let path = std::env::temp_dir().join(format!("bd-patch-{}.plist", uuid::Uuid::new_v4()));
    fields("old").to_file_xml(&path).unwrap();
    patch_plist(&path, &fields("new")).unwrap();
    let got = Value::from_file(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    let got = got.as_dictionary().unwrap();
    assert_eq!(got["version"].as_string(), Some("new"));
    assert_eq!(got["createdby"].as_string(), Some("new-author"));
    assert_eq!(got["webaddress"].as_string(), Some("new-site"));
    assert_eq!(got["readme"].as_string(), Some("new-readme"));
    assert_eq!(got["description"].as_string(), Some("new-description"));
}

#[test]
fn the_stock_graph_launches_the_ui_and_dispatches_its_result() {
    use crate::graph::{LOOKUP_INPUT, LOOKUP_OPENER, PRONOUNCE};
    let wf = read(LATEST);
    let root = wf.as_dictionary().unwrap();
    for (uid, kind) in [
        (LOOKUP_INPUT, "alfred.workflow.input.keyword"),
        (UI, "alfred.workflow.userinterface.alfredui"),
        (DISPATCH, "alfred.workflow.utility.conditional"),
    ] {
        assert_eq!(find_object(root, uid).and_then(object_type), Some(kind));
    }
    assert_eq!(
        config(&wf, LOOKUP_INPUT)["keyword"].as_string(),
        Some("lookup")
    );
    assert_eq!(
        config(&wf, LOOKUP_INPUT)["argumenttype"].as_signed_integer(),
        Some(1)
    );
    let ui = config(&wf, UI);
    assert_eq!(ui["path"].as_string(), Some("lookup.alfredui"));
    assert_eq!(ui["launchmode"].as_signed_integer(), Some(0));
    assert_eq!(ui["stackview"].as_boolean(), Some(false));
    let rules = config(&wf, DISPATCH)["conditions"].as_array().unwrap();
    let [empty, say] = rules.as_slice() else {
        panic!("{rules:?}")
    };
    let empty = empty.as_dictionary().unwrap();
    let say = say.as_dictionary().unwrap();
    assert_eq!(empty["inputstring"].as_string(), Some("{query}"));
    assert_eq!(empty["matchstring"].as_string(), Some(""));
    assert_eq!(say["inputstring"].as_string(), Some("{var:bd_action}"));
    assert_eq!(say["matchstring"].as_string(), Some("say"));
    assert_eq!(say["matchmode"].as_signed_integer(), Some(0));
    assert_eq!(
        config(&wf, PRONOUNCE)["scriptfile"].as_string(),
        Some("sayipa.sh")
    );
    let dispatch = root["connections"].as_dictionary().unwrap()[DISPATCH]
        .as_array()
        .unwrap();
    assert_eq!(dispatch.len(), 2);
    assert_eq!(edges(&wf, DISPATCH, LOOKUP_OPENER), 1);
    assert_eq!(edges(&wf, DISPATCH, PRONOUNCE), 1);
    for edge in dispatch {
        let edge = edge.as_dictionary().unwrap();
        let output = edge.get("sourceoutputuid").and_then(Value::as_string);
        assert_ne!(output, empty["uid"].as_string());
        assert_eq!(
            output == say["uid"].as_string(),
            edge["destinationuid"].as_string() == Some(PRONOUNCE)
        );
        assert_eq!(edge["modifiers"].as_signed_integer(), Some(0));
    }
    assert_eq!(edges(&wf, LOOKUP_INPUT, UI), 1);
    assert_eq!(edges(&wf, UI, DISPATCH), 1);
    assert_graph_integrity(&wf);
}

#[test]
fn upgrade_converts_both_generations_of_graph_and_preserves_customizations() {
    use crate::graph::{Graph, LOOKUP_INPUT, LOOKUP_OPENER, PRONOUNCE};
    for (bytes, direct_bd) in [(V011, true), (BEFORE, false)] {
        let t = Tmp::new();
        let repo = make_repo(&t.0, "new");
        std::fs::write(repo.join(PLIST), LATEST).unwrap();
        let dest = make_installed(&t.0);
        let path = dest.join(PLIST);
        std::fs::write(&path, bytes).unwrap();
        let mut old = Graph::load(&path).unwrap();
        let mut searches = Vec::new();
        for (index, id) in ["book-a", "book-b", "book-c"].into_iter().enumerate() {
            let script = if direct_bd {
                crate::graph::search_script(id)
            } else {
                generated_search(id)
            };
            let script = if index == 2 && !direct_bd {
                format!("echo edited\n{script}")
            } else {
                script
            };
            let uid = old
                .new_script_filter(&format!("title {id}"), &script, id)
                .unwrap();
            if index == 2 && direct_bd {
                let objects = old.root.get_mut("objects").unwrap().as_array_mut().unwrap();
                let edited = objects.last_mut().unwrap().as_dictionary_mut().unwrap();
                let config = edited
                    .get_mut("config")
                    .unwrap()
                    .as_dictionary_mut()
                    .unwrap();
                config.insert("type".into(), Value::Integer(8.into()));
                config.insert("scriptfile".into(), "my-search.sh".into());
            }
            let hotkey = old.new_hotkey(id).unwrap();
            let fallback = old.new_fallback(id, id).unwrap();
            let junction = old.new_junction().unwrap();
            old.connect(
                crate::graph::ROUTER,
                &junction,
                0,
                Some("92307DED-E117-458E-BCD0-06C64248AB1F"),
            )
            .unwrap();
            for feeder in [&hotkey, &fallback, &junction] {
                old.connect(feeder, &uid, 0, None).unwrap();
            }
            old.connect(&uid, LOOKUP_OPENER, 0, None).unwrap();
            old.connect(&uid, PRONOUNCE, 1048576, None).unwrap();
            old.connect(&uid, REMOVED[6], 524288, None).unwrap();
            searches.push((uid, id, [hotkey, fallback, junction]));
        }
        let lookup_hotkey = old.new_hotkey("lookup").unwrap();
        old.connect(&lookup_hotkey, LOOKUP_INPUT, 0, None).unwrap();
        if !direct_bd {
            old.root
                .get_mut("connections")
                .unwrap()
                .as_dictionary_mut()
                .unwrap()
                .remove(LOOKUP_INPUT);
            old.connect(LOOKUP_INPUT, REMOVED[0], 0, None).unwrap();
        }
        for (uid, keyword) in [(LOOKUP_INPUT, "words"), (&searches[0].0, "my-book")] {
            let objects = old.root.get_mut("objects").unwrap().as_array_mut().unwrap();
            let obj = objects
                .iter_mut()
                .find(|o| uid_of(o).as_deref() == Some(uid))
                .unwrap();
            let c = obj
                .as_dictionary_mut()
                .unwrap()
                .get_mut("config")
                .unwrap()
                .as_dictionary_mut()
                .unwrap();
            c.insert("keyword".into(), keyword.into());
            c.insert("withspace".into(), Value::Boolean(false));
            c.insert("subtext".into(), "my subtitle".into());
        }
        old.save().unwrap();
        let original = Value::Dictionary(old.root);
        let backup = dest.join("info.plist.orig");
        std::fs::copy(&path, &backup).unwrap();
        let run = || upgrade(&repo, Some(&dest), |_| Ok(()), |_, ()| Ok(())).unwrap();
        run();
        let results = [&path, &backup].map(|p| std::fs::read(p).unwrap());
        for bytes in &results {
            let wf = read(bytes);
            let after = wf.as_dictionary().unwrap();
            let before = original.as_dictionary().unwrap();
            let check_keyword = |uid: &str, keyword| {
                assert_eq!(
                    find_object(after, uid).and_then(object_type),
                    Some("alfred.workflow.input.keyword")
                );
                let cfg = config(&wf, uid);
                assert_eq!(cfg["keyword"].as_string(), Some(keyword));
                assert_eq!(cfg["text"], config(&original, uid)["title"]);
                assert!(!cfg.contains_key("script"));
                assert_eq!(
                    after["uidata"].as_dictionary().unwrap()[uid],
                    before["uidata"].as_dictionary().unwrap()[uid]
                );
            };
            check_keyword(LOOKUP_INPUT, "words");
            assert_eq!(
                config(&wf, LOOKUP_INPUT)["withspace"].as_boolean(),
                Some(false)
            );
            assert_eq!(edges(&wf, LOOKUP_INPUT, UI), 1);
            assert_eq!(edges(&wf, &lookup_hotkey, UI), 1);
            assert_eq!(edges(&wf, UI, DISPATCH), 1);
            for (index, (uid, id, feeders)) in searches.iter().enumerate() {
                if index == 2 {
                    assert_eq!(find_object(after, uid), find_object(before, uid));
                    for feeder in feeders {
                        assert_eq!(edges(&wf, feeder, uid), 1);
                    }
                    assert_eq!(edges(&wf, uid, LOOKUP_OPENER), 1);
                    assert_eq!(edges(&wf, uid, PRONOUNCE), 1);
                    assert_eq!(
                        after["connections"].as_dictionary().unwrap()[uid]
                            .as_array()
                            .unwrap()
                            .len(),
                        2
                    );
                    continue;
                }
                check_keyword(uid, if index == 0 { "my-book" } else { "" });
                if index == 0 {
                    assert_eq!(config(&wf, uid)["withspace"].as_boolean(), Some(false));
                    assert_eq!(config(&wf, uid)["subtext"].as_string(), Some("my subtitle"));
                }
                let out = after["connections"].as_dictionary().unwrap()[uid]
                    .as_array()
                    .unwrap();
                assert_eq!(out.len(), 1);
                let argument = out[0].as_dictionary().unwrap()["destinationuid"]
                    .as_string()
                    .unwrap();
                assert_eq!(
                    find_object(after, argument).and_then(object_type),
                    Some("alfred.workflow.utility.argument")
                );
                let cfg = config(&wf, argument);
                assert_eq!(
                    cfg["variables"].as_dictionary().unwrap()["dict_id"].as_string(),
                    Some(*id)
                );
                assert_eq!(cfg["passthroughargument"].as_boolean(), Some(true));
                assert_eq!(edges(&wf, argument, UI), 1);
                for feeder in feeders {
                    assert_eq!(edges(&wf, feeder, argument), 1);
                    assert_eq!(edges(&wf, feeder, uid), 0);
                }
            }
            assert_graph_integrity(&wf);
            let all_scripts = scripts(&wf);
            for gone in ["osascript", "./lookup.sh"] {
                assert!(all_scripts.iter().all(|script| !script.contains(gone)));
            }
        }
        let graph = Graph::load(&path).unwrap();
        for id in ["book-a", "book-b", "book-c"] {
            assert!(graph.has_search_for(id));
        }
        run();
        assert_eq!([&path, &backup].map(|p| std::fs::read(p).unwrap()), results);
        assert_eq!(
            std::fs::read(dest.join(concat!("info.plist.pre-", env!("CARGO_PKG_VERSION"))))
                .unwrap(),
            {
                let mut xml = Vec::new();
                original.to_writer_xml(&mut xml).unwrap();
                xml
            }
        );
    }
}

#[test]
fn upgrade_keeps_custom_lookup_scripts_and_their_surviving_edges() {
    let t = Tmp::new();
    let path = t.0.join(PLIST);
    for (key, edit) in [
        ("script", "exec ./bd lookup custom"),
        ("scriptfile", "my-lookup.sh"),
    ] {
        std::fs::write(&path, V011).unwrap();
        let mut old = Graph::load(&path).unwrap();
        let lookup = old
            .root
            .get_mut("objects")
            .unwrap()
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|o| uid_of(o).as_deref() == Some(graph::LOOKUP_INPUT))
            .unwrap()
            .as_dictionary_mut()
            .unwrap();
        lookup
            .get_mut("config")
            .unwrap()
            .as_dictionary_mut()
            .unwrap()
            .insert(key.into(), edit.into());
        let custom = lookup.clone();
        let hotkey = old.new_hotkey("custom lookup").unwrap();
        old.connect(&hotkey, graph::LOOKUP_INPUT, 0, None).unwrap();
        old.save().unwrap();
        patch_plist(&path, &read(LATEST)).unwrap();
        let after = Value::from_file(&path).unwrap();
        let lookup = graph::LOOKUP_INPUT;
        assert_eq!(
            find_object(after.as_dictionary().unwrap(), lookup),
            Some(&Value::Dictionary(custom))
        );
        assert_eq!(edges(&after, &hotkey, lookup), 1);
        assert_eq!(edges(&after, lookup, graph::LOOKUP_OPENER), 1);
        assert_eq!(edges(&after, lookup, graph::PRONOUNCE), 1);
        assert_eq!(edges(&after, lookup, REMOVED[6]), 0);
        assert_eq!(edges(&after, lookup, UI), 0);
        assert_graph_integrity(&after);
    }
}

#[test]
fn upgrade_rewires_triggers_into_the_two_stage_router_before_removing_it() {
    let t = Tmp::new();
    let path = t.0.join(PLIST);
    for scoped in [false, true] {
        std::fs::write(&path, BEFORE).unwrap();
        let mut old = Graph::load(&path).unwrap();
        let lookup = graph::LOOKUP_INPUT;
        let router = graph::ROUTER;
        let input = old
            .root
            .get_mut("objects")
            .unwrap()
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|o| uid_of(o).as_deref() == Some(lookup))
            .unwrap()
            .as_dictionary_mut()
            .unwrap();
        input
            .get_mut("config")
            .unwrap()
            .as_dictionary_mut()
            .unwrap()
            .insert(
                "script".into(),
                r#"cat "$alfred_workflow_data/imported.json""#.into(),
            );
        old.connect(lookup, REMOVED[0], 0, None).unwrap();
        let hotkey = old.new_hotkey("router").unwrap();
        let fallback = old.new_fallback("router", "Router lookup").unwrap();
        old.connect(&hotkey, REMOVED[0], 0, None).unwrap();
        old.connect(&fallback, router, 0, None).unwrap();
        let mut search = None;
        if scoped {
            let junction = old.new_junction().unwrap();
            let keyword = old
                .new_script_filter("Book", &generated_search("book"), "book")
                .unwrap();
            old.connect(router, &junction, 0, None).unwrap();
            old.connect(&junction, &keyword, 0, None).unwrap();
            search = Some(keyword);
        }
        old.save().unwrap();
        patch_plist(&path, &read(LATEST)).unwrap();
        let after = Value::from_file(&path).unwrap();
        let conns = after.as_dictionary().unwrap()["connections"]
            .as_dictionary()
            .unwrap();
        let target = search.as_ref().map_or(UI, |uid| {
            conns[uid].as_array().unwrap()[0].as_dictionary().unwrap()["destinationuid"]
                .as_string()
                .unwrap()
        });
        assert_eq!(edges(&after, lookup, UI), 1);
        for trigger in [hotkey, fallback] {
            assert_eq!(edges(&after, &trigger, target), 1);
        }
        assert_graph_integrity(&after);
    }
}

/// The search script earlier versions generated for an imported dictionary.
fn generated_search(id: &str) -> String {
    format!("open -g ./AlfredExtraPane.app\n\nquery=\"$1\"\n\n./search.sh \"$query\" \"{id}\"")
}

#[test]
fn upgrading_replaces_the_reset_dialog_and_adds_the_result_notifications_once() {
    use crate::graph::{IMPORT_NOTIFICATION, RESET_ACTION, RESET_KEYWORD, RESET_NOTIFICATION};
    let t = Tmp::new();
    let path = t.0.join(PLIST);
    let mut old = read(BEFORE);
    let objects = old
        .as_dictionary_mut()
        .unwrap()
        .get_mut("objects")
        .unwrap()
        .as_array_mut()
        .unwrap();
    let reset = objects
        .iter_mut()
        .find(|o| uid_of(o).as_deref() == Some(RESET_KEYWORD))
        .unwrap();
    reset
        .as_dictionary_mut()
        .unwrap()
        .get_mut("config")
        .unwrap()
        .as_dictionary_mut()
        .unwrap()
        .insert("keyword".into(), ".wipe".into());
    old.to_file_xml(&path).unwrap();
    for _ in 0..2 {
        patch_plist(&path, &read(LATEST)).unwrap();
    }
    let wf = Value::from_file(&path).unwrap();
    let root = wf.as_dictionary().unwrap();
    let reset = find_object(root, RESET_KEYWORD).unwrap();
    assert_eq!(
        object_type(reset),
        Some("alfred.workflow.input.scriptfilter")
    );
    assert_eq!(
        config(&wf, RESET_KEYWORD)["keyword"].as_string(),
        Some(".wipe")
    );
    assert_eq!(
        config(&wf, RESET_KEYWORD)["subtext"].as_string(),
        Some("keyword: '.wipe'")
    );
    assert!(config(&wf, RESET_KEYWORD)["script"]
        .as_string()
        .unwrap()
        .contains("\"arg\": \"delete\""));
    assert_eq!(edges(&wf, RESET_KEYWORD, RESET_ACTION), 1);
    assert_eq!(edges(&wf, RESET_ACTION, RESET_NOTIFICATION), 1);
    let added = root["objects"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|o| uid_of(o).as_deref() == Some(RESET_NOTIFICATION))
        .count();
    assert_eq!(added, 1);
    assert!(root["uidata"]
        .as_dictionary()
        .unwrap()
        .contains_key(RESET_NOTIFICATION));
    for uid in [IMPORT_NOTIFICATION, RESET_NOTIFICATION] {
        assert_eq!(config(&wf, uid)["text"].as_string(), Some("{query}"));
        assert_eq!(
            config(&wf, uid)["onlyshowifquerypopulated"].as_boolean(),
            Some(true)
        );
    }
}

#[test]
fn a_factory_reset_accepts_an_upgraded_backup() {
    let t = Tmp::new();
    let backup = t.0.join("info.plist.orig");
    std::fs::write(&backup, BEFORE).unwrap();
    patch_plist(&backup, &read(LATEST)).unwrap();
    std::fs::write(t.0.join(PLIST), LATEST).unwrap();
    let data = crate::store::DataDir::create(t.0.join("Workflow Data").join(BUNDLE_ID)).unwrap();
    crate::reset::run(&data, &t.0, &t.0.join("Workflow Data")).unwrap();
}
