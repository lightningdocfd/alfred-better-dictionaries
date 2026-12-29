use super::*;

fn parsed(args: &[&str]) -> Result<Command> {
    parse(args.iter().map(Into::into).collect())
}

#[test]
fn upgrade_takes_the_folder_after_any_flag() {
    for args in [
        ["upgrade", ".", "--no-migrate", "/wf"],
        ["upgrade", ".", "/wf", "--no-migrate"],
    ] {
        let Ok(Command::Upgrade { dest, migrate, .. }) = parsed(&args) else {
            panic!("did not parse");
        };
        assert_eq!(dest.as_deref(), Some(Path::new("/wf")));
        assert!(!migrate);
    }
    let Ok(Command::Upgrade { dest, migrate, .. }) = parsed(&["upgrade", ".", "--no-migrate"])
    else {
        panic!("did not parse");
    };
    assert_eq!(dest, None);
    assert!(!migrate);
    assert!(matches!(
        parsed(&["upgrade", "."]),
        Ok(Command::Upgrade {
            dest: None,
            migrate: true,
            ..
        })
    ));
}

#[test]
fn keep_backup_applies_to_migrate_and_upgrade() {
    assert_eq!(
        parsed(&["migrate", "--keep-backup"]).unwrap(),
        Command::Migrate {
            data: None,
            backup: Backup::Keep
        }
    );
    assert_eq!(
        parsed(&["migrate", "/d"]).unwrap(),
        Command::Migrate {
            data: Some("/d".into()),
            backup: Backup::Discard
        }
    );
}

#[test]
fn a_flag_without_its_value_is_an_error_not_a_default() {
    assert!(parsed(&["say-ipa", "ipa", "--voice"]).is_err());
    let Ok(Command::SayIpa { voice, play, .. }) =
        parsed(&["say-ipa", "ipa", "--voice", "Joanna", "--no-play"])
    else {
        panic!("did not parse");
    };
    assert_eq!(voice, "Joanna");
    assert!(!play);
}

#[test]
fn unknown_options_are_rejected() {
    assert!(parsed(&["setup", "--bogus"]).is_err());
    assert!(parsed(&["upgrade", ".", "--keep-backups"]).is_err());
    assert!(parsed(&["frobnicate"]).is_err());
    assert!(parsed(&[]).is_err());
}

#[test]
fn every_other_subcommand_parses_with_its_options() {
    let data = || Some(PathBuf::from("/d"));
    let setup = |background| Command::Setup {
        data: data(),
        background,
    };
    for (args, want) in [
        (
            vec!["import", "/b.dictionary", "/d"],
            Command::Import {
                dict: "/b.dictionary".into(),
                data: data(),
            },
        ),
        (
            vec!["list-unimported", "/d"],
            Command::ListUnimported { data: data() },
        ),
        (vec!["setup", "/d"], setup(false)),
        (vec!["setup", "--background", "/d"], setup(true)),
        (
            vec!["prepare-workflow"],
            Command::PrepareWorkflow { no_orig: false },
        ),
        (
            vec!["prepare-workflow", "--no-orig"],
            Command::PrepareWorkflow { no_orig: true },
        ),
        (
            vec!["factory-reset", "/d"],
            Command::FactoryReset { data: data() },
        ),
        (
            vec!["package", ".", "/out"],
            Command::Package {
                repo: ".".into(),
                out: "/out".into(),
            },
        ),
    ] {
        assert_eq!(parsed(&args).unwrap(), want, "{args:?}");
    }
    // an option of one subcommand is unknown to the others
    assert!(parsed(&["setup", "--no-orig"]).is_err());
    assert!(parsed(&["prepare-workflow", "--background"]).is_err());
}

#[test]
fn lookup_text_may_start_with_dashes() {
    assert_eq!(
        parsed(&["lookup", "--weird", "/d"]).unwrap(),
        Command::Lookup {
            query: "--weird".into(),
            data: Some("/d".into())
        }
    );
}

#[test]
fn ui_takes_one_raw_query() {
    for query in ["", "--data", "-word", " d: word "] {
        assert_eq!(
            parsed(&["ui", query]).unwrap(),
            Command::Ui {
                query: query.into()
            }
        );
    }
    assert!(parsed(&["ui", "word", "extra"]).is_err());
}

#[test]
fn the_removed_text_view_is_not_a_subcommand() {
    assert!(parsed(&["text-view", "/p.html"]).is_err());
}

#[test]
fn an_empty_data_argument_means_the_default_folder() {
    assert_eq!(
        parsed(&["lookup", "word", ""]).unwrap(),
        Command::Lookup {
            query: "word".into(),
            data: None
        }
    );
}

#[test]
fn a_data_folder_that_cannot_be_created_still_gives_alfred_a_row() {
    let file = std::env::temp_dir().join(format!("bd-cli-{}", uuid::Uuid::new_v4()));
    std::fs::write(&file, "a file where the folder should be").unwrap();
    let out = script_filter(data_dir(Some(file.join("data")), Path::new(".")), |_| {
        panic!("never searched")
    });
    assert_eq!(out["items"][0]["valid"], false);
    assert!(out["items"][0]["title"]
        .as_str()
        .unwrap()
        .contains("not usable"));
    let failed = script_filter(DataDir::new("/x"), |_| bail!("imported.json is damaged"));
    assert!(failed["items"][0]["subtitle"]
        .as_str()
        .unwrap()
        .contains("damaged"));
    std::fs::remove_file(&file).unwrap();
}

#[test]
fn stray_arguments_are_rejected_not_ignored() {
    assert!(parsed(&["setup", "/d", "extra"]).is_err());
    assert!(parsed(&["upgrade", ".", "/wf", "extra"]).is_err());
    assert!(parsed(&["lookup", "word", "/d", "extra"]).is_err());
    assert!(parsed(&["version", "x"]).is_err());
    assert!(parsed(&["search", "id", "--q", "/d"]).is_ok());
}

#[test]
fn a_failed_factory_reset_is_reported_where_the_user_sees_it() {
    let root = std::env::temp_dir().join(format!("bd-cli-reset-{}", uuid::Uuid::new_v4()));
    let data = DataDir::create(root.join("Workflow Data").join("x")).unwrap();
    // no info.plist.orig: the reset refuses
    let r = reported(&data, "Factory reset", reset::run(&data, &root));
    assert!(r.is_err());
    let status = std::fs::read_to_string(data.file("progress.txt")).unwrap();
    assert!(status.starts_with("Factory reset failed"), "{status}");
    let log = std::fs::read_to_string(data.file("import.log")).unwrap();
    assert!(log.contains("Factory reset"), "{log}");
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn an_upgrade_prepares_before_touching_anything() {
    let root = std::env::temp_dir().join(format!("bd-cli-up-{}", uuid::Uuid::new_v4()));
    let data = DataDir::create(&root).unwrap();
    let running = Job::Migrate.acquire(&data).unwrap().unwrap();
    assert!(prepare_upgrade(&data, Backup::Keep).is_err());
    assert!(!data.file("migrate.keep-backup").exists());
    drop(running);
    let writing = prepare_upgrade(&data, Backup::Keep).unwrap();
    assert!(
        data.file("migrate.keep-backup").exists(),
        "recorded before bd is replaced"
    );
    assert!(
        crate::store::try_own_data(&data).unwrap().is_none(),
        "a factory reset refuses while the upgrade runs"
    );
    // acquire retries: a child another test is starting can hold a closed lock until it execs
    assert!(
        Job::Migrate.acquire(&data).unwrap().is_some(),
        "the upgrade's own migration can start"
    );
    // unlock, not drop: unlocking also releases the copy such a child holds
    writing._writing.unlock().unwrap();
    assert!(crate::store::try_own_data(&data).unwrap().is_some());
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn unimported_dictionaries_are_told_apart_by_id_not_name() {
    let root = std::env::temp_dir().join(format!("bd-cli-lu-{}", uuid::Uuid::new_v4()));
    let data = DataDir::create(root.join("data")).unwrap();
    let bundle = |dir: &str, id: &str| {
        let p = root.join(dir);
        std::fs::create_dir_all(p.join("Contents")).unwrap();
        let mut info = plist::Dictionary::new();
        info.insert("CFBundleIdentifier".into(), id.into());
        info.insert("CFBundleDisplayName".into(), "Same Name".into());
        plist::Value::Dictionary(info)
            .to_file_xml(p.join("Contents/Info.plist"))
            .unwrap();
        p
    };
    let (a, b) = (bundle("a.dictionary", "x.a"), bundle("b.dictionary", "x.b"));
    crate::store::register_dict(&data, "Same Name", "x-a").unwrap();
    crate::pack::pack_and_index(
        &data,
        "x-a",
        vec![(
            "word".into(),
            vec![r#"<d:entry d:title="word">x</d:entry>"#.into()],
        )],
    )
    .unwrap();
    let out = list_unimported(&data, &root, vec![a.clone(), b.clone()]).unwrap();
    let args: Vec<&str> = out["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["arg"].as_str().unwrap())
        .collect();
    assert_eq!(args, [b.to_string_lossy()]);
    // an import whose workflow edit failed is offered again until its keyword exists
    std::fs::copy(
        concat!(env!("CARGO_MANIFEST_DIR"), "/../info.plist"),
        root.join("info.plist"),
    )
    .unwrap();
    let offered = |data: &DataDir| {
        let out = list_unimported(data, &root, vec![a.clone()]).unwrap();
        out["items"].as_array().unwrap().len()
    };
    assert_eq!(offered(&data), 1);
    import::create_workflow_objects(&root.join("info.plist"), "Same Name", "x-a").unwrap();
    assert_eq!(offered(&data), 0);
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn the_picker_offers_a_new_edition_and_says_when_the_old_one_is_in_the_way() {
    let root = std::env::temp_dir().join(format!("bd-picker-edition-{}", uuid::Uuid::new_v4()));
    let data = DataDir::create(root.join("data")).unwrap();
    let bundle = |dir: &str, name: &str| {
        let p = root.join(dir);
        crate::appledict::test_bundle(&p, "x.a", name, "word");
        p
    };
    let old = bundle("1e.dictionary", "Book (1st)");
    import::import(&data, &root, &old, Objects::Skip).unwrap();
    let new = bundle("2e.dictionary", "Book (2nd)");
    let pick = |paths: &[&PathBuf]| {
        let paths = paths.iter().map(|p| p.to_path_buf()).collect();
        list_unimported(&data, &root, paths).unwrap()["items"].clone()
    };

    let items = pick(&[&old, &new]);
    assert_eq!(items.as_array().unwrap().len(), 1, "{items}");
    assert_eq!(items[0]["arg"].as_str(), new.to_str());
    assert_eq!(items[0]["valid"], false);
    let why = items[0]["subtitle"].as_str().unwrap();
    assert!(
        why.contains("Book (1st)") && why.contains("1e.dictionary"),
        "{why}"
    );

    std::fs::remove_dir_all(&old).unwrap();
    let items = pick(&[&new]);
    assert_eq!(items[0]["arg"].as_str(), new.to_str());
    assert_ne!(items[0]["valid"], false);
    let why = items[0]["subtitle"].as_str().unwrap();
    assert!(
        why.contains("Replaces") && why.contains("Book (1st)"),
        "{why}"
    );

    import::import(&data, &root, &new, Objects::Skip).unwrap();
    assert_eq!(pick(&[&new]), json!([]));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn the_picker_offers_a_new_edition_of_an_entry_from_before_folders_were_recorded() {
    let root = std::env::temp_dir().join(format!("bd-picker-legacy-{}", uuid::Uuid::new_v4()));
    let data = DataDir::create(root.join("data")).unwrap();
    let new = root.join("2e.dictionary");
    crate::appledict::test_bundle(&new, "x.a", "Book (2nd)", "word");
    let other = root.join("other.dictionary");
    crate::appledict::test_bundle(&other, "x.a", "Other", "word");
    crate::pack::pack_and_index(
        &data,
        "x-a",
        vec![(
            "word".into(),
            vec![r#"<d:entry d:title="word">x</d:entry>"#.into()],
        )],
    )
    .unwrap();
    for source in ["", r#","source":"bundle:x.a""#] {
        let item = format!(r#"{{"title":"Book (1st)","arg":"x-a"{source}}}"#);
        std::fs::write(
            data.file("imported.json"),
            format!(r#"{{"items":[{item}]}}"#),
        )
        .unwrap();
        let pick = |paths| list_unimported(&data, &root, paths).unwrap()["items"].clone();
        let items = pick(vec![new.clone(), other.clone()]);
        assert_eq!(items.as_array().unwrap().len(), 2, "{items}");
        assert_eq!(items[0]["valid"], false);
        assert_eq!(pick(vec![new.clone()])[0]["valid"], true);
    }
    import::import(&data, &root, &new, Objects::Skip).unwrap();
    assert_eq!(
        list_unimported(&data, &root, vec![new]).unwrap()["items"],
        json!([])
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn the_picker_offers_a_new_edition_installed_under_the_same_folder_name() {
    let root = std::env::temp_dir().join(format!("bd-picker-retitled-{}", uuid::Uuid::new_v4()));
    let data = DataDir::create(root.join("data")).unwrap();
    let bundle = root.join("book.dictionary");
    crate::appledict::test_bundle(&bundle, "x.a", "Book (1st)", "word");
    import::import(&data, &root, &bundle, Objects::Skip).unwrap();
    let pick = || list_unimported(&data, &root, vec![bundle.clone()]).unwrap()["items"].clone();
    assert_eq!(pick(), json!([]));

    crate::appledict::test_bundle(&bundle, "x.a", "Book (2nd)", "word");
    let items = pick();
    assert_eq!(items[0]["arg"].as_str(), bundle.to_str(), "{items}");
    assert_ne!(items[0]["valid"], false);
    let why = items[0]["subtitle"].as_str().unwrap();
    assert!(why.contains("Book (1st)"), "{why}");

    import::import(&data, &root, &bundle, Objects::Skip).unwrap();
    assert_eq!(pick(), json!([]));
    std::fs::remove_dir_all(root).unwrap();
}

// discovery only lists folders ending in `.dictionary`, in that case
#[test]
fn the_picker_sees_an_old_bundle_beside_the_new_one_that_discovery_does_not_list() {
    let root = std::env::temp_dir().join(format!("bd-picker-unlisted-{}", uuid::Uuid::new_v4()));
    let data = DataDir::create(root.join("data")).unwrap();
    let old = root.join("1e.DICTIONARY");
    crate::appledict::test_bundle(&old, "x.a", "Book (1st)", "word");
    import::import(&data, &root, &old, Objects::Skip).unwrap();
    let new = root.join("2e.dictionary");
    crate::appledict::test_bundle(&new, "x.a", "Book (2nd)", "word");

    let items = list_unimported(&data, &root, vec![new.clone()]).unwrap()["items"].clone();
    assert_eq!(items[0]["valid"], false, "{items}");
    let why = items[0]["subtitle"].as_str().unwrap();
    assert!(why.contains("1e.DICTIONARY"), "{why}");
    import::import(&data, &root, &new, Objects::Skip).unwrap_err();
    std::fs::remove_dir_all(root).unwrap();
}

// import refuses it, although it has the source of the imported built-in
#[test]
fn the_picker_does_not_offer_a_bundle_claiming_to_be_apples() {
    let root = std::env::temp_dir().join(format!("bd-picker-impostor-{}", uuid::Uuid::new_v4()));
    let data = DataDir::create(root.join("data")).unwrap();
    let (identifier, id) = ("com.apple.dictionary.NOAD", "com-apple-dictionary-NOAD");
    let mine = root.join("mine.dictionary");
    crate::appledict::test_bundle(&mine, identifier, "My NOAD", "word");
    let word = r#"<d:entry d:title="word">x</d:entry>"#.to_string();
    crate::pack::pack_and_index(&data, id, vec![("word".into(), vec![word])]).unwrap();
    for source in ["", r#","source":"bundle:com.apple.dictionary.NOAD""#] {
        let item = format!(r#"{{"title":"NOAD","arg":"{id}"{source}}}"#);
        std::fs::write(
            data.file("imported.json"),
            format!(r#"{{"items":[{item}]}}"#),
        )
        .unwrap();
        let items = list_unimported(&data, &root, vec![mine.clone()]).unwrap()["items"].clone();
        assert_eq!(items, json!([]), "{source}");
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_failed_lookup_repair_leads_to_a_working_reimport() {
    let root = std::env::temp_dir().join(format!("bd-picker-repair-{}", uuid::Uuid::new_v4()));
    let data = DataDir::create(root.join("data")).unwrap();
    std::fs::copy(
        concat!(env!("CARGO_MANIFEST_DIR"), "/../info.plist"),
        root.join("info.plist"),
    )
    .unwrap();
    let bundle = root.join("book.dictionary");
    let id = "example-book";
    crate::appledict::test_bundle(&bundle, "example.book", "Book", "book");
    import::import(&data, &root, &bundle, Objects::Create).unwrap();
    // The legacy registry lacks the original bundle identifier.
    std::fs::write(
        data.file("imported.json"),
        r#"{"items":[{"title":"Book","arg":"example-book"}]}"#,
    )
    .unwrap();
    let pick = || list_unimported(&data, &root, vec![bundle.clone()]).unwrap();
    assert_eq!(pick()["items"], json!([]));
    std::fs::write(data.file("setup.done"), "").unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(data.pack(id))
        .unwrap()
        .set_len(2)
        .unwrap();
    migrate::run(&data, &root, Backup::Keep).unwrap_err();
    let notice = lookup::lookup(&data, &root, "").unwrap();
    assert!(notice["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["subtitle"]
            .as_str()
            .is_some_and(|s| s.contains(".dict-import"))));
    let selected = pick();
    let arg = selected["items"][0]["arg"].as_str().unwrap();
    assert_eq!(Path::new(arg), bundle);
    import::import(&data, &root, Path::new(arg), Objects::Create).unwrap();
    assert!(crate::pack::index_ok(&data, id));
    assert_eq!(pick()["items"], json!([]));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn the_picker_offers_disconnected_searches_and_reimport_repairs_them_in_place() {
    let root = std::env::temp_dir().join(format!("bd-picker-wire-{}", uuid::Uuid::new_v4()));
    let data = DataDir::create(root.join("data")).unwrap();
    let root = root.canonicalize().unwrap();
    let path = root.join("info.plist");
    std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/../info.plist"), &path).unwrap();
    let bundle = root.join("book.dictionary");
    let id = "example-book";
    crate::appledict::test_bundle(&bundle, "example.book", "Book", "book");
    import::import(&data, &root, &bundle, Objects::Create).unwrap();
    let original = graph::Graph::load(&path).unwrap();
    let mut disconnected = graph::Graph::load(&path).unwrap();
    let connections = disconnected
        .root
        .get_mut("connections")
        .unwrap()
        .as_dictionary_mut()
        .unwrap();
    let (_, argument_edges) = connections
        .iter_mut()
        .find(|(uid, edges)| {
            uid.as_str() != graph::LOOKUP_INPUT
                && edges.as_array().unwrap().iter().any(|edge| {
                    edge.as_dictionary().unwrap()["destinationuid"].as_string()
                        == Some(graph::LOOKUP_UI)
                })
        })
        .unwrap();
    argument_edges.as_array_mut().unwrap().clear();
    disconnected.save().unwrap();
    let pick = || list_unimported(&data, &root, vec![bundle.clone()]).unwrap();
    assert_eq!(pick()["items"][0]["arg"].as_str(), bundle.to_str());
    assert!(!disconnected.has_search_for(id));
    import::import(&data, &root, &bundle, Objects::Create).unwrap();
    assert_eq!(graph::Graph::load(&path).unwrap().root, original.root);
    assert_eq!(pick()["items"], json!([]));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn the_picker_flags_only_dictionaries_that_lookup_cannot_repair() {
    let root = std::env::temp_dir().join(format!("bd-picker-flag-{}", uuid::Uuid::new_v4()));
    let data = DataDir::create(root.join("data")).unwrap();
    std::fs::copy(
        concat!(env!("CARGO_MANIFEST_DIR"), "/../info.plist"),
        root.join("info.plist"),
    )
    .unwrap();
    let bundle = root.join("book.dictionary");
    let id = "example-book";
    crate::appledict::test_bundle(&bundle, "example.book", "Book", "book");
    import::import(&data, &root, &bundle, Objects::Create).unwrap();
    let offered = |data: &DataDir| {
        list_unimported(data, &root, vec![bundle.clone()]).unwrap()["items"]
            .as_array()
            .unwrap()
            .len()
    };
    assert_eq!(offered(&data), 0);
    // a missing or stale index next to a readable pack is rebuilt by lookup
    std::fs::remove_file(data.index(id)).unwrap();
    assert_eq!(offered(&data), 0, "missing index");
    std::fs::write(data.index(id), b"OLDMAGIC").unwrap();
    assert_eq!(offered(&data), 0, "older index format");
    // a recently failed migration means the repair does not work
    crate::retry::record_migrate_failure(&data, "boom").unwrap();
    assert_eq!(offered(&data), 1, "failed repair");
    std::fs::remove_file(Job::Migrate.failed_path(&data)).unwrap();
    // no pack and no legacy pages: nothing to rebuild from
    std::fs::remove_file(data.index(id)).unwrap();
    std::fs::remove_file(data.pack(id)).unwrap();
    assert_eq!(offered(&data), 1, "nothing to rebuild from");
    std::fs::remove_dir_all(root).unwrap();
}

/// Stands in for a running older `bd` when a copy of this test binary named `bd` runs it.
#[test]
#[ignore = "helper process for an_upgrade_waits_for_an_older_bds_migration"]
fn older_bd_stand_in() {
    if std::env::var_os("BD_FAKE_OLD_BD").is_some() {
        std::thread::sleep(std::time::Duration::from_secs(60));
    }
}

/// Start a long-running process whose program is named `bd`, as an older `bd`'s is.
fn older_bd(root: &std::path::Path) -> std::process::Child {
    // a copy of this (linker-signed) test binary named bd, sleeping in a helper test
    let fake = root.join("bd");
    std::fs::copy(std::env::current_exe().unwrap(), &fake).unwrap();
    // a fork by another test thread may briefly hold the new copy open for writing
    let mut child = (0..100)
        .find_map(|_| {
            match std::process::Command::new(&fake)
                .args(["--ignored", "--exact", "cli::tests::older_bd_stand_in"])
                .env("BD_FAKE_OLD_BD", "1")
                .stdout(std::process::Stdio::piped())
                .spawn()
            {
                Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    None
                }
                r => Some(r.unwrap()),
            }
        })
        .unwrap();
    // macOS kills a program that is moved or deleted while it is still starting
    let output = child.stdout.as_mut().unwrap();
    std::io::BufRead::read_line(&mut std::io::BufReader::new(output), &mut String::new()).unwrap();
    child
}

#[test]
fn an_upgrade_waits_for_an_older_bds_migration() {
    let root = std::env::temp_dir().join(format!("bd-cli-old-{}", uuid::Uuid::new_v4()));
    let data = DataDir::create(&root).unwrap();
    let mut old = older_bd(&root);
    std::fs::write(Job::Migrate.lock_path(&data), old.id().to_string()).unwrap();
    assert!(Job::Migrate.held_by_older_bd(&data, "bd"));
    assert!(prepare_upgrade(&data, Backup::Discard).is_err());
    assert!(
        !Job::Migrate.held_by_older_bd(&data, "sleep"),
        "another program's pid"
    );
    old.kill().unwrap();
    old.wait().unwrap();
    assert!(!Job::Migrate.held_by_older_bd(&data, "bd"), "it has exited");
    let upgrading = prepare_upgrade(&data, Backup::Discard).unwrap();
    let claim = || std::fs::read_to_string(Job::Migrate.lock_path(&data)).unwrap();
    assert_eq!(
        claim(),
        std::process::id().to_string(),
        "an older bd's lookup sees a live pid and starts no migration"
    );
    drop(upgrading);
    assert_eq!(claim(), "", "no pid is left behind");
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn an_older_bd_is_recognised_after_its_binary_is_moved_or_deleted() {
    let root = std::env::temp_dir().join(format!("bd-cli-old-gone-{}", uuid::Uuid::new_v4()));
    let data = DataDir::create(&root).unwrap();
    for moved in [Some(root.join("trashed")), None] {
        let mut old = older_bd(&root);
        std::fs::write(Job::Migrate.lock_path(&data), old.id().to_string()).unwrap();
        match &moved {
            Some(to) => std::fs::rename(root.join("bd"), to).unwrap(),
            None => std::fs::remove_file(root.join("bd")).unwrap(),
        }
        let held = Job::Migrate.held_by_older_bd(&data, "bd");
        old.kill().unwrap();
        old.wait().unwrap();
        assert!(held, "moved to {moved:?}");
    }
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn a_migration_leaves_an_older_bds_migration_alone() {
    let root = std::env::temp_dir().join(format!("bd-cli-old-mig-{}", uuid::Uuid::new_v4()));
    let data = DataDir::create(&root).unwrap();
    std::fs::create_dir_all(data.legacy_html("old")).unwrap();
    std::fs::write(
        data.legacy_html("old").join("a.html"),
        r#"<body><d:entry d:title="a">x</d:entry></body>"#,
    )
    .unwrap();
    crate::store::register_dict(&data, "Old", "old").unwrap();
    let mut old = older_bd(&root);
    std::fs::write(Job::Migrate.lock_path(&data), old.id().to_string()).unwrap();
    let during = migrate::run(&data, &root, Backup::Discard);
    let touched = data.pack("old").exists();
    old.kill().unwrap();
    old.wait().unwrap();
    during.unwrap();
    assert!(!touched, "migrated beside the older bd");
    migrate::run(&data, &root, Backup::Discard).unwrap();
    assert!(data.pack("old").exists(), "its stale pid does not block");
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn an_action_prints_one_line_that_depends_on_success() {
    let ok: Result<String> = Ok("Imported Book: 3 entries".into());
    assert_eq!(result_line("Import", &ok), "Imported Book: 3 entries");
    let failed: Result<String> = Err(anyhow::anyhow!("bad\nfile"));
    assert_eq!(result_line("Import", &failed), "Import failed: bad file");
}

#[test]
fn required_arguments_are_enforced() {
    assert!(parsed(&["import"]).is_err());
    assert!(parsed(&["search"]).is_err());
    assert!(parsed(&["package", "repo"]).is_err());
    assert_eq!(parsed(&["version"]).unwrap(), Command::Version);
}

/// Each `bd ui` probes the job locks, often while another one is doing the same.
#[test]
fn probes_do_not_read_each_other_as_a_running_job() {
    let root = std::env::temp_dir().join(format!("bd-cli-probe-{}", uuid::Uuid::new_v4()));
    let data = DataDir::create(&root).unwrap();
    for job in [Job::Setup, Job::Migrate] {
        let probe = || (0..20_000).filter(|_| job.is_running(&data)).count();
        let seen = std::thread::scope(|s| {
            let other = s.spawn(probe);
            probe() + other.join().unwrap()
        });
        assert_eq!(seen, 0, "{job:?}: no job holds the lock");
    }
    std::fs::remove_dir_all(&root).unwrap();
}

/// Over NFSv4 a shared lock on a write-only handle can be refused, so a held one would read as free.
#[test]
fn lock_files_are_opened_for_reading() {
    use std::io::Read;
    let path = std::env::temp_dir().join(format!("bd-cli-lock-{}", uuid::Uuid::new_v4()));
    let mut held = crate::store::lock_shared(&path).unwrap();
    assert!(held.read(&mut [0]).is_ok(), "a lock file must be readable");
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn a_renamed_bundle_without_an_identifier_is_offered_until_reimported() {
    let root = std::env::temp_dir().join(format!("bd-picker-renamed-{}", uuid::Uuid::new_v4()));
    let data = DataDir::create(root.join("data")).unwrap();
    let first = root.join("First.dictionary");
    let second = root.join("Second.dictionary");
    crate::appledict::test_bundle(&first, "x", "Book", "word");
    let info = plist::Value::Dictionary(plist::Dictionary::from_iter([(
        "CFBundleDisplayName".to_string(),
        plist::Value::String("Book".into()),
    )]));
    info.to_file_xml(first.join("Contents/Info.plist")).unwrap();
    import::import(&data, &root, &first, import::Objects::Skip).unwrap();
    std::fs::rename(&first, &second).unwrap();
    let offered = || {
        let out = list_unimported(&data, &root, vec![second.clone()]).unwrap();
        out["items"].as_array().unwrap().len()
    };
    assert_eq!(offered(), 1);
    import::import(&data, &root, &second, import::Objects::Skip).unwrap();
    assert_eq!(offered(), 0);
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn the_picker_offers_a_renamed_dictionary_that_import_would_rebind() {
    let root = std::env::temp_dir().join(format!("bd-cli-rebind-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let data = DataDir::create(root.join("data")).unwrap();
    let book = |dir: &str, name: &str| {
        let path = root.join(dir);
        crate::appledict::test_bundle(&path, "x", name, "word");
        let mut info = plist::Dictionary::new();
        info.insert("CFBundleDisplayName".into(), name.into());
        plist::Value::Dictionary(info)
            .to_file_xml(path.join("Contents/Info.plist"))
            .unwrap();
        path
    };
    for dir in ["x", "y"] {
        std::fs::create_dir(root.join(dir)).unwrap();
    }
    let other = book("x/New.dictionary", "Other");
    let old = book("Old.dictionary", "Book");
    for bundle in [&other, &old] {
        import::import(&data, &root, bundle, Objects::Skip).unwrap();
    }
    // renamed to the folder name whose id another entry holds
    let new = root.join("y/New.dictionary");
    std::fs::rename(&old, &new).unwrap();
    let out = list_unimported(&data, &root, vec![other, new.clone()]).unwrap();
    let args: Vec<_> = out["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| {
            i["subtitle"]
                .as_str()
                .is_some_and(|s| s.contains("old folder"))
        })
        .map(|i| i["arg"].as_str().unwrap())
        .collect();
    assert_eq!(args, [new.to_str().unwrap()], "{out}");
    std::fs::remove_dir_all(root).unwrap();
}
