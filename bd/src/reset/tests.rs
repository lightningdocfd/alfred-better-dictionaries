use super::*;

const ALFRED_DATA_PARENT: &str = "Workflow Data";

/// Reset with Alfred's `Workflow Data` beside the workflow folder `wf`.
pub(super) fn run(data: &DataDir, wf: &Path) -> Result<()> {
    super::run(data, wf, &wf.with_file_name(ALFRED_DATA_PARENT))
}

fn tmp_root(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("bd-reset-{tag}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&d).unwrap();
    d.canonicalize().unwrap()
}

/// The edited workflow plist the tests start from.
pub(super) const CHANGED: &str = "<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>bundleid</key><string>com.example.bd</string></dict></plist>";

pub(super) fn original() -> String {
    include_str!("../../../info.plist").replace("mr.pennyworth.betterDicts", "com.example.bd")
}

pub(super) fn workflow_with_data(tag: &str) -> (PathBuf, PathBuf, DataDir) {
    let root = tmp_root(tag);
    let wf = root.join("wf");
    let data_path = root.join(ALFRED_DATA_PARENT).join("com.example.bd");
    std::fs::create_dir_all(&wf).unwrap();
    std::fs::write(wf.join("info.plist"), CHANGED).unwrap();
    std::fs::write(wf.join("info.plist.orig"), original()).unwrap();
    let data = DataDir::create(&data_path).unwrap();
    std::fs::write(data.file("imported.json"), "{}").unwrap();
    (root, wf, data)
}

#[test]
fn first_run_waits_for_upgrade_before_saving_the_plist() {
    let (root, wf, _) = workflow_with_data("backup");
    let backup = wf.join("info.plist.orig");
    std::fs::remove_file(&backup).unwrap();
    let upgrade_lock = graph::lock_workflow(&wf).unwrap();
    let (started, ready) = std::sync::mpsc::channel();
    let (finished, done) = std::sync::mpsc::channel();
    let setup = wf.clone();
    let worker = std::thread::spawn(move || {
        started.send(()).unwrap();
        finished.send(save_original(&setup, true)).unwrap();
    });
    ready.recv().unwrap();
    let early = done.recv_timeout(std::time::Duration::from_millis(150));
    let existed = backup.exists();
    std::fs::write(wf.join("info.plist"), original()).unwrap();
    drop(upgrade_lock);
    worker.join().unwrap();
    assert!(matches!(
        early,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout)
    ));
    assert!(!existed);
    done.recv().unwrap().unwrap();
    assert_eq!(std::fs::read_to_string(&backup).unwrap(), original());
    std::fs::write(wf.join("info.plist"), CHANGED).unwrap();
    save_original(&wf, true).unwrap();
    assert_eq!(std::fs::read_to_string(&backup).unwrap(), original());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn reset_clears_the_data_and_restores_the_plist() {
    let (root, wf, data) = workflow_with_data("ok");
    run(&data, &wf).unwrap();
    assert!(data.path().is_dir());
    assert!(!data.file("imported.json").exists());
    assert_eq!(
        std::fs::read_to_string(wf.join("info.plist")).unwrap(),
        original()
    );
    assert_eq!(
        std::fs::read_to_string(wf.join("info.plist.bkp")).unwrap(),
        CHANGED
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_later_reset_keeps_the_earlier_plist_backups() {
    let (root, wf, data) = workflow_with_data("bkp-twice");
    let read = |name: &str| std::fs::read_to_string(wf.join(name)).unwrap();
    // the second reset has only the restored plist to keep
    run(&data, &wf).unwrap();
    run(&data, &wf).unwrap();
    assert_eq!(read("info.plist.bkp"), CHANGED);
    assert_eq!(read("info.plist.bkp-2"), original());
    // another edited plist gets its own name, and a repeated one reuses it
    let edited = CHANGED.replace("</dict>", "<key>x</key><true/></dict>");
    for _ in 0..2 {
        std::fs::write(wf.join("info.plist"), &edited).unwrap();
        run(&data, &wf).unwrap();
    }
    assert_eq!(read("info.plist.bkp"), CHANGED);
    assert_eq!(read("info.plist.bkp-3"), edited);
    assert!(!wf.join("info.plist.bkp-4").exists());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn reset_clears_nothing_while_the_cache_is_being_written_or_pruned() {
    let (root, wf, data) = workflow_with_data("cache-lock");
    let writing = crate::store::lock_shared(&data.file("cache.lock")).unwrap();
    std::thread::scope(|s| {
        let reset = s.spawn(|| run(&data, &wf));
        std::thread::sleep(std::time::Duration::from_millis(300));
        let kept = data.file("imported.json").exists();
        drop(writing);
        reset.join().unwrap().unwrap();
        assert!(kept, "cleared while the cache was held");
    });
    assert!(!data.file("imported.json").exists());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn reset_refuses_folders_outside_alfreds_workflow_data() {
    let (root, wf, _data) = workflow_with_data("outside");
    let alfred = root.join(ALFRED_DATA_PARENT);
    let check = |p: &Path| checked_target(&DataDir::new(p).unwrap(), &wf, &alfred);
    for bad in [root.clone(), root.join("something")] {
        std::fs::create_dir_all(&bad).unwrap();
        assert!(check(&bad).is_err());
    }
    assert!(
        check(&alfred).is_err(),
        "the shared parent holds every workflow's data"
    );
    if let Some(home) = std::env::var_os("HOME") {
        assert!(check(Path::new(&home)).is_err());
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn reset_refuses_a_bundle_named_folder_not_directly_inside_workflow_data() {
    let (root, wf, _data) = workflow_with_data("copy");
    let nested = Path::new(ALFRED_DATA_PARENT).join("backup");
    let backup = Path::new("Documents/backup").join(ALFRED_DATA_PARENT);
    // Named for the bundle id, so only the parent tells these from the real data folder.
    for parent in [Path::new("Documents"), &nested, &backup] {
        let copy = DataDir::create(root.join(parent).join("com.example.bd")).unwrap();
        std::fs::write(copy.file("keep.txt"), "mine").unwrap();
        let res = run(&copy, &wf);
        assert!(copy.file("keep.txt").exists(), "emptied under {parent:?}");
        let err = res.unwrap_err();
        assert!(format!("{err}").contains("not a folder inside"), "{err}");
        assert_eq!(
            std::fs::read_to_string(wf.join("info.plist")).unwrap(),
            CHANGED
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn reset_refuses_another_workflows_data_folder() {
    let (root, wf, _data) = workflow_with_data("other");
    let other = DataDir::create(root.join(ALFRED_DATA_PARENT).join("com.example.other")).unwrap();
    std::fs::write(other.file("settings.json"), "theirs").unwrap();
    let err = run(&other, &wf).unwrap_err();
    assert!(format!("{err}").contains("not the data folder"), "{err}");
    assert!(other.file("settings.json").exists());
    assert_eq!(
        std::fs::read_to_string(wf.join("info.plist")).unwrap(),
        CHANGED
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn reset_deletes_nothing_without_the_original_plist() {
    let (root, wf, data) = workflow_with_data("noorig");
    std::fs::remove_file(wf.join("info.plist.orig")).unwrap();
    assert!(run(&data, &wf).is_err());
    assert!(data.file("imported.json").exists());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_damaged_or_foreign_original_plist_deletes_nothing() {
    let (root, wf, data) = workflow_with_data("badorig");
    let original = original();
    let truncated = &original[..original.len() / 2];
    let foreign = original.replace("com.example.bd", "com.example.other");
    let no_objects = CHANGED.to_string();
    for bad in [truncated, "original", &foreign, &no_objects] {
        std::fs::write(wf.join("info.plist.orig"), bad).unwrap();
        let err = run(&data, &wf).unwrap_err();
        assert!(format!("{err}").contains("damaged"), "{err}");
        assert!(format!("{err}").contains(".dict-import"), "{err}");
        assert!(data.file("imported.json").exists());
        assert_eq!(
            std::fs::read_to_string(wf.join("info.plist")).unwrap(),
            CHANGED
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn reset_accepts_the_ui_graph_and_legacy_backups_but_requires_the_ui_and_dispatcher() {
    let (root, wf, _) = workflow_with_data("graph-formats");
    let backup = wf.join("info.plist.orig");
    let bundle_id = "com.example.bd";
    let latest = Value::from_reader_xml(original().as_bytes()).unwrap();
    let graph = latest.as_dictionary().unwrap();
    let objects = graph["objects"].as_array().unwrap();
    let has = |wanted| {
        objects
            .iter()
            .any(|o| o.as_dictionary().unwrap()["uid"].as_string() == Some(wanted))
    };
    for (part, id) in [
        ("lookup UI", "5A9E0001-0000-4000-8000-000000000001"),
        ("dispatcher", "5A9E0002-0000-4000-8000-000000000002"),
    ] {
        assert!(has(id));
        let mut broken = graph.clone();
        broken
            .get_mut("objects")
            .unwrap()
            .as_array_mut()
            .unwrap()
            .retain(|o| o.as_dictionary().unwrap()["uid"].as_string() != Some(id));
        Value::Dictionary(broken).to_file_xml(&backup).unwrap();
        let checked = checked_original(&backup, bundle_id, true);
        assert!(checked.is_err(), "accepted without the {part}");
    }
    std::fs::write(&backup, original()).unwrap();
    assert_eq!(
        checked_original(&backup, bundle_id, true).unwrap(),
        original().as_bytes()
    );
    for old in [
        include_str!("../../testdata/info-0.11.0.plist"),
        include_str!("../../testdata/info-before-direct-bd.plist"),
    ] {
        let old = Value::from_reader_xml(old.as_bytes()).unwrap();
        assert_eq!(has_required_graph(old.as_dictionary().unwrap()), Some(true));
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn setup_upgrades_a_stale_original_after_importing_the_new_workflow() {
    for old in [
        include_str!("../../testdata/info-0.11.0.plist"),
        include_str!("../../testdata/info-before-direct-bd.plist"),
    ] {
        let (root, wf, data) = workflow_with_data("stale-backup");
        let live = wf.join("info.plist");
        let backup = wf.join("info.plist.orig");
        let old = old.replace("mr.pennyworth.betterDicts", "com.example.bd");
        std::fs::write(&backup, old).unwrap();
        std::fs::write(&live, original()).unwrap();
        let mut imported = graph::Graph::load(&live).unwrap();
        let (argument, _) = imported.add_dictionary_argument("a-book").unwrap();
        imported.save().unwrap();
        save_original(&wf, true).unwrap();
        assert!(!graph::Graph::load(&backup).unwrap().has_object(&argument));
        let upgraded = std::fs::read(&backup).unwrap();
        checked_original(&backup, "com.example.bd", true).unwrap();
        save_original(&wf, true).unwrap();
        assert_eq!(std::fs::read(&backup).unwrap(), upgraded);
        run(&data, &wf).unwrap();
        assert_eq!(std::fs::read(&live).unwrap(), upgraded);
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn setup_keeps_a_copy_of_a_stale_original_that_cannot_be_upgraded() {
    let (root, wf, _) = workflow_with_data("unpatchable");
    let backup = wf.join("info.plist.orig");
    std::fs::write(wf.join("info.plist"), original()).unwrap();
    let no_objects = CHANGED;
    let empty_objects = CHANGED.replace("</dict>", "<key>objects</key><array/></dict>");
    for stale in [no_objects, &empty_objects] {
        std::fs::write(&backup, stale).unwrap();
        save_original(&wf, true).unwrap();
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), original());
        let kept = wf.join("info.plist.orig.damaged");
        assert_eq!(std::fs::read_to_string(kept).unwrap(), stale);
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn reset_rejects_removed_runtime_references_without_deleting_data() {
    let (root, wf, data) = workflow_with_data("removed-runtime");
    let live = wf.join("info.plist");
    let backup = wf.join("info.plist.orig");
    std::fs::write(&live, original()).unwrap();
    for script in ["./bd text-view", "open -g ./AlfredExtraPane.app"] {
        let stale = original().replace("./bd list-unimported", script);
        assert_ne!(stale, original());
        std::fs::write(&backup, stale).unwrap();
        assert!(run(&data, &wf).is_err());
        assert!(data.file("imported.json").is_file());
        assert_eq!(std::fs::read_to_string(&live).unwrap(), original());
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn reset_refuses_to_roll_the_shared_ui_back_to_a_legacy_graph() {
    let (root, wf, data) = workflow_with_data("old-graph");
    let live = wf.join("info.plist");
    let old = include_str!("../../testdata/info-0.11.0.plist")
        .replace("mr.pennyworth.betterDicts", "com.example.bd")
        .replace("./bd text-view", "echo legacy");
    std::fs::write(wf.join("info.plist.orig"), old).unwrap();
    std::fs::write(&live, original()).unwrap();
    assert!(run(&data, &wf).is_err());
    assert!(data.file("imported.json").is_file());
    assert_eq!(std::fs::read_to_string(&live).unwrap(), original());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn reset_rejects_empty_incomplete_or_disconnected_backups() {
    let (root, wf, data) = workflow_with_data("unusable");
    let original = Value::from_reader_xml(original().as_bytes()).unwrap();
    for key in [
        "empty",
        "missing lookup",
        "missing opener",
        "missing action",
        "lookup edge",
        "reset edge",
        "empty reset script",
    ] {
        let mut bad = original.clone().into_dictionary().unwrap();
        let objects = bad.get_mut("objects").unwrap().as_array_mut().unwrap();
        let uid = |o: &Value| {
            o.as_dictionary().unwrap()["uid"]
                .as_string()
                .unwrap()
                .to_string()
        };
        match key {
            "empty" => objects.clear(),
            "missing lookup" => objects.retain(|o| !uid(o).starts_with("18D17FBB")),
            "missing opener" => objects.retain(|o| !uid(o).starts_with("07542750")),
            "missing action" => objects.retain(|o| !uid(o).starts_with("402C89C1")),
            "empty reset script" => {
                let action = objects
                    .iter_mut()
                    .find(|o| uid(o).starts_with("402C89C1"))
                    .unwrap();
                action
                    .as_dictionary_mut()
                    .unwrap()
                    .get_mut("config")
                    .unwrap()
                    .as_dictionary_mut()
                    .unwrap()
                    .insert("script".into(), "".into());
            }
            edge => {
                let source = if edge == "lookup edge" {
                    "18D17FBB"
                } else {
                    "B1C33335"
                };
                bad.get_mut("connections")
                    .unwrap()
                    .as_dictionary_mut()
                    .unwrap()
                    .retain(|uid, _| !uid.starts_with(source));
            }
        }
        graph::write_plist(&wf.join("info.plist.orig"), &Value::Dictionary(bad)).unwrap();
        assert!(run(&data, &wf).is_err(), "{key}");
        assert!(data.file("imported.json").exists());
        assert_eq!(
            std::fs::read_to_string(wf.join("info.plist")).unwrap(),
            CHANGED
        );
        assert!(!wf.join("info.plist.bkp").exists());
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn reset_refuses_while_a_job_runs() {
    let (root, wf, data) = workflow_with_data("busy");
    let _held = Job::Setup.acquire(&data).unwrap().unwrap();
    assert!(run(&data, &wf).is_err());
    assert!(data.file("imported.json").exists());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn reset_refuses_while_a_migration_runs() {
    let (root, wf, data) = workflow_with_data("migrating");
    let _held = Job::Migrate.acquire(&data).unwrap().unwrap();
    assert!(run(&data, &wf).is_err());
    assert!(data.file("imported.json").exists());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn reset_refuses_while_an_import_writes() {
    let (root, wf, data) = workflow_with_data("importing");
    let _writing = crate::store::share_data(&data).unwrap();
    assert!(run(&data, &wf).is_err());
    assert!(data.file("imported.json").exists());
    assert_eq!(
        std::fs::read_to_string(wf.join("info.plist")).unwrap(),
        CHANGED
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn reset_edits_the_workflow_only_under_its_lock() {
    let (root, wf, data) = workflow_with_data("wflock");
    let held = graph::lock_workflow(&wf).unwrap();
    std::thread::scope(|s| {
        let worker = s.spawn(|| run(&data, &wf).unwrap());
        std::thread::sleep(std::time::Duration::from_millis(300));
        let early = worker.is_finished();
        let plist = std::fs::read_to_string(wf.join("info.plist")).unwrap();
        drop(held);
        assert!(!early);
        assert_eq!(plist, CHANGED);
    });
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_symlinked_backup_name_is_occupied() {
    // to the live plist, so it compares equal; and to nothing
    for target in ["info.plist", "gone"] {
        let (root, wf, data) = workflow_with_data("linkbkp");
        let link = wf.join("info.plist.bkp");
        std::os::unix::fs::symlink(target, &link).unwrap();
        run(&data, &wf).unwrap();
        assert_eq!(std::fs::read_link(&link).unwrap(), Path::new(target));
        assert_eq!(
            std::fs::read_to_string(wf.join("info.plist.bkp-2")).unwrap(),
            CHANGED,
            "{target}"
        );
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn an_unreadable_earlier_backup_does_not_stop_a_reset() {
    use std::os::unix::fs::PermissionsExt;
    // a directory cannot be read even by root; a file without permissions only by others
    for is_dir in [false, true] {
        let (root, wf, data) = workflow_with_data("unreadbkp");
        let bak = wf.join("info.plist.bkp");
        if is_dir {
            std::fs::create_dir(&bak).unwrap();
        } else {
            std::fs::write(&bak, "older").unwrap();
            std::fs::set_permissions(&bak, std::fs::Permissions::from_mode(0o000)).unwrap();
        }
        run(&data, &wf).unwrap();
        assert_eq!(
            std::fs::read_to_string(wf.join("info.plist.bkp-2")).unwrap(),
            CHANGED
        );
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn a_plist_that_cannot_be_backed_up_deletes_nothing() {
    let (root, wf, data) = workflow_with_data("badbkp");
    // a directory where the backup's temp file goes makes the copy fail
    let tmp = format!("info.plist.bkp.{}.tmp", std::process::id());
    std::fs::create_dir_all(wf.join(tmp).join("x")).unwrap();
    assert!(run(&data, &wf).is_err());
    assert!(data.file("imported.json").exists());
    assert_eq!(
        std::fs::read_to_string(wf.join("info.plist")).unwrap(),
        CHANGED
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn reset_keeps_lock_files_so_their_holders_still_exclude_each_other() {
    let (root, wf, data) = workflow_with_data("locks");
    std::fs::create_dir_all(data.dict_dir("oxford")).unwrap();
    std::fs::write(data.file("oxford.lock"), "").unwrap();
    std::fs::create_dir_all(data.dict_dir("odd.lock")).unwrap();
    run(&data, &wf).unwrap();
    assert!(!data.dict_dir("oxford").exists());
    assert!(
        !data.dict_dir("odd.lock").exists(),
        "only lock files are kept"
    );
    assert!(data.file("oxford.lock").exists());
    assert!(Job::Setup.lock_path(&data).exists());
    let names: Vec<_> = std::fs::read_dir(data.path())
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .filter(|n| !is_lock_file(n))
        .collect();
    assert!(names.is_empty(), "left behind: {names:?}");
    std::fs::remove_dir_all(root).unwrap();
}
