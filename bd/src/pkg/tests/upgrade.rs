//! `bd upgrade` on an installed workflow folder.
use super::*;

#[test]
fn upgrade_changes_nothing_when_a_source_file_is_missing() {
    let t = Tmp::new();
    let repo = make_repo(&t.0, "new");
    let dest = make_installed(&t.0);
    std::fs::remove_file(repo.join("setup.sh")).unwrap();
    let before = std::fs::read(dest.join(PLIST)).unwrap();
    let err = upgrade(
        &repo,
        Some(&dest),
        |_| -> anyhow::Result<()> { panic!("prepared an incomplete upgrade") },
        |_, ()| Ok(()),
    )
    .unwrap_err();
    assert!(err.to_string().contains("setup.sh"), "{err}");
    for f in ["dict-entry.css", "lookup.sh"] {
        let kept = std::fs::read_to_string(dest.join(f)).unwrap();
        assert_eq!(kept, format!("{f} old"));
    }
    assert_eq!(std::fs::read(dest.join(PLIST)).unwrap(), before);
    assert!(!dest.join("bd").exists());
}

#[test]
fn upgrade_replaces_the_ui_directory_and_refreshes_workflow_files() {
    let t = Tmp::new();
    let repo = make_repo(&t.0, "new");
    let dest = make_installed(&t.0);
    std::fs::write(dest.join("lookup.alfredui.new"), "interrupted").unwrap();
    upgrade(&repo, Some(&dest), |_| Ok(()), |_, ()| Ok(())).unwrap();
    for f in ["dict-entry.css", "lookup.sh", "sayipa.sh"] {
        assert_eq!(
            std::fs::read_to_string(dest.join(f)).unwrap(),
            format!("{f} new")
        );
    }
    for f in ["ui.json", "ui.sh"] {
        assert_eq!(
            std::fs::read(dest.join("lookup.alfredui").join(f)).unwrap(),
            std::fs::read(repo.join("lookup.alfredui").join(f)).unwrap()
        );
    }
    for gone in [
        "lookup.alfredui/stale",
        "lookup.alfredui.new",
        "lookup.alfredui.old",
    ] {
        assert!(!dest.join(gone).exists(), "{gone}");
    }
    assert!(dest.join("bd").exists());
}

#[test]
fn upgrade_removes_the_old_pane_and_both_forms_of_staging_copy() {
    let t = Tmp::new();
    let repo = make_repo(&t.0, "new");
    let dest = make_installed(&t.0);
    std::fs::create_dir_all(dest.join("AlfredExtraPane.app.new/Contents")).unwrap();
    std::fs::write(dest.join("AlfredExtraPane.app.old"), "old").unwrap();
    std::fs::write(dest.join("extra-pane-config.json"), "{}").unwrap();
    std::fs::write(dest.join("extra-pane-config.json.new"), "{}").unwrap();
    std::fs::write(dest.join("extra-pane-config.json.old"), "{}").unwrap();
    upgrade(&repo, Some(&dest), |_| Ok(()), |_, ()| Ok(())).unwrap();
    for gone in [
        "AlfredExtraPane.app",
        "AlfredExtraPane.app.new",
        "AlfredExtraPane.app.old",
        "extra-pane-config.json",
        "extra-pane-config.json.new",
        "extra-pane-config.json.old",
    ] {
        assert!(!dest.join(gone).exists(), "{gone}");
    }
}

#[cfg(target_os = "macos")]
#[test]
fn upgrade_stops_only_the_pane_running_inside_the_destination() {
    struct Pane(std::process::Child);

    impl Drop for Pane {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let t = Tmp::new();
    let repo = make_repo(&t.0, "new");
    let dest = make_installed(&t.0);
    let start = |base: &Path| {
        std::fs::create_dir_all(base).unwrap();
        let exe = base.join("AlfredExtraPane");
        std::fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
        Pane(
            std::process::Command::new(exe)
                .args(["--ignored", "--exact", "legacy_server::tests::fake_server"])
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap(),
        )
    };
    let mut inside = start(&dest);
    let mut outside = start(&t.0.join("installed-other"));
    assert!(inside.0.try_wait().unwrap().is_none());
    assert!(outside.0.try_wait().unwrap().is_none());
    upgrade(&repo, Some(&dest), |_| Ok(()), |_, ()| Ok(())).unwrap();
    for _ in 0..100 {
        if inside.0.try_wait().unwrap().is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(inside.0.try_wait().unwrap().is_some());
    assert!(outside.0.try_wait().unwrap().is_none());
}

#[test]
fn upgrading_the_checkout_onto_itself_is_refused_and_truncates_nothing() {
    let t = Tmp::new();
    let repo = make_repo(&t.0, "new");
    let link = t.0.join("installed-link");
    std::os::unix::fs::symlink(&repo, &link).unwrap();
    let before = std::fs::read_to_string(repo.join("lookup.sh")).unwrap();
    assert!(upgrade(&repo, Some(&link), |_| Ok(()), |_, ()| Ok(())).is_err());
    assert_eq!(
        std::fs::read_to_string(repo.join("lookup.sh")).unwrap(),
        before
    );
    assert!(!before.is_empty());
}

#[test]
fn upgrade_refuses_an_incomplete_ui_before_installing_anything() {
    for part in ["ui.sh", "ui.json"] {
        let t = Tmp::new();
        let repo = make_repo(&t.0, "new");
        let dest = make_installed(&t.0);
        let before = std::fs::read(dest.join(PLIST)).unwrap();
        std::fs::remove_file(repo.join("lookup.alfredui").join(part)).unwrap();
        let error = upgrade(&repo, Some(&dest), |_| Ok(()), |_, ()| Ok(())).unwrap_err();
        assert!(error.to_string().contains("lookup.alfredui"), "{error}");
        assert!(!dest.join("bd").exists());
        assert_eq!(std::fs::read(dest.join(PLIST)).unwrap(), before);
        assert_eq!(
            std::fs::read_to_string(dest.join("lookup.alfredui/ui.json")).unwrap(),
            "old"
        );
    }
}

#[test]
fn upgrade_moves_an_inline_script_object_to_the_external_script_form() {
    let t = Tmp::new();
    let repo = make_repo(&t.0, "new");
    let dest = make_installed(&t.0);
    upgrade(&repo, Some(&dest), |_| Ok(()), |_, ()| Ok(())).unwrap();
    let c = say_config(&dest.join(PLIST));
    assert_eq!(c["type"].as_signed_integer(), Some(8));
    assert_eq!(c["scriptargtype"].as_signed_integer(), Some(1));
    assert_eq!(c["escaping"].as_signed_integer(), Some(102));
    assert_eq!(c["script"].as_string(), Some(""));
    assert_eq!(c["scriptfile"].as_string(), Some("sayipa.sh"));
    let v = Value::from_file(dest.join(PLIST)).unwrap();
    assert_eq!(
        v.as_dictionary().unwrap()["version"].as_string(),
        Some("2.0")
    );
    assert!(dest.join("info.plist.pre-2.0").exists());
    let temps: Vec<_> = std::fs::read_dir(&dest)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(temps.is_empty(), "{temps:?}");
}

#[test]
fn a_failed_plist_write_leaves_the_original_intact() {
    let t = Tmp::new();
    let dest = make_installed(&t.0);
    let path = dest.join(PLIST);
    let before = std::fs::read(&path).unwrap();
    // a folder where the temp file goes fails the write for root too, unlike permission bits
    let tmp = crate::store::temp_path(&path);
    std::fs::create_dir(&tmp).unwrap();
    let err = patch_plist(&path, &say_plist(false, "2.0")).unwrap_err();
    let err = format!("{err:#}");
    assert!(
        err.contains(&format!("creating {}", tmp.display())),
        "{err}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn upgrade_leaves_the_live_graph_untouched_if_the_original_cannot_be_patched() {
    let t = Tmp::new();
    let repo = make_repo(&t.0, "new");
    std::fs::write(repo.join(PLIST), LATEST).unwrap();
    let dest = make_installed(&t.0);
    let live = dest.join(PLIST);
    std::fs::write(&live, V011).unwrap();
    std::fs::write(dest.join("info.plist.orig"), "broken plist").unwrap();
    let err = upgrade(&repo, Some(&dest), |_| Ok(()), |_, ()| Ok(())).unwrap_err();
    assert!(format!("{err:#}").contains("delete it"), "{err:#}");
    assert_eq!(std::fs::read(&live).unwrap(), V011);
}

#[test]
fn a_failed_file_copy_leaves_the_plist_unpatched() {
    let t = Tmp::new();
    let repo = make_repo(&t.0, "new");
    let dest = make_installed(&t.0);
    let before = std::fs::read(dest.join(PLIST)).unwrap();
    std::fs::remove_file(repo.join("sayipa.sh")).unwrap();
    assert!(upgrade(&repo, Some(&dest), |_| Ok(()), |_, ()| Ok(())).is_err());
    assert_eq!(
        std::fs::read(dest.join(PLIST)).unwrap(),
        before,
        "the plist must not name scripts that were not installed"
    );
}

#[test]
fn upgrade_waits_for_another_plist_editor() {
    let t = Tmp::new();
    let repo = make_repo(&t.0, "new");
    let dest = make_installed(&t.0);
    let (tx, rx) = std::sync::mpsc::channel();
    let held_dest = dest.clone();
    let editor = std::thread::spawn(move || {
        let _lock = crate::graph::lock_workflow(&held_dest).unwrap();
        tx.send(()).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(300));
    });
    rx.recv().unwrap();
    let start = std::time::Instant::now();
    upgrade(&repo, Some(&dest), |_| Ok(()), |_, ()| Ok(())).unwrap();
    assert!(start.elapsed() >= std::time::Duration::from_millis(250));
    editor.join().unwrap();
}

#[test]
fn upgrade_installs_nothing_while_another_upgrade_holds_the_folder() {
    let t = Tmp::new();
    let repo = make_repo(&t.0, "new");
    let dest = make_installed(&t.0);
    let (tx, rx) = std::sync::mpsc::channel();
    let held_dest = dest.clone();
    let other = std::thread::spawn(move || {
        let _lock = crate::graph::lock_workflow(&held_dest).unwrap();
        tx.send(()).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(300));
        let ui = held_dest.join("lookup.alfredui");
        (
            std::fs::read_to_string(ui.join("ui.json")).unwrap(),
            std::fs::read_to_string(held_dest.join("lookup.sh")).unwrap(),
            held_dest.join("lookup.alfredui.new").exists(),
        )
    });
    rx.recv().unwrap();
    upgrade(&repo, Some(&dest), |_| Ok(()), |_, ()| Ok(())).unwrap();
    let (config, script, staging) = other.join().unwrap();
    assert_eq!(
        (config.as_str(), script.as_str(), staging),
        ("old", "lookup.sh old", false)
    );
}

#[test]
fn upgrade_waits_for_another_plist_editor_before_removing_retired_files() {
    let t = Tmp::new();
    let repo = make_repo(&t.0, "new");
    let dest = make_installed(&t.0);
    let retired = dest.join("sayipa.py");
    std::fs::write(&retired, "old").unwrap();
    let removed_under_lock = std::rc::Rc::new(std::cell::Cell::new(false));
    let mut watch = None;
    let migrate = |dest: &Path, ()| {
        // another editor takes the lock, and lets go once the upgrade is waiting for it
        let mut held = Some(crate::graph::lock_workflow(dest)?);
        let (retired, seen) = (retired.clone(), std::rc::Rc::clone(&removed_under_lock));
        watch = Some(crate::store::lock_tests::watch(move || {
            seen.set(retired.exists());
            held.take();
        }));
        Ok(())
    };
    upgrade(&repo, Some(&dest), |_| Ok(()), migrate).unwrap();
    assert!(removed_under_lock.get(), "removed under the lock");
    assert!(!retired.exists());
}

#[test]
fn a_deferred_migration_still_finds_the_old_server_binary() {
    let t = Tmp::new();
    let repo = make_repo(&t.0, "new");
    let dest = make_installed(&t.0);
    std::fs::write(dest.join("alfred-dict-server"), "old").unwrap();
    std::fs::write(dest.join("sayipa.py"), "old").unwrap();
    upgrade(&repo, Some(&dest), |_| Ok(()), |_, ()| Ok(())).unwrap();
    assert!(dest.join("alfred-dict-server").exists());
    assert!(!dest.join("sayipa.py").exists());
}

#[test]
fn upgrade_refuses_another_workflow_and_writes_nothing() {
    let t = Tmp::new();
    let repo = make_repo(&t.0, "new");
    let dest = make_installed(&t.0);
    let other = std::fs::read_to_string(dest.join(PLIST))
        .unwrap()
        .replace(BUNDLE_ID, "com.example.other");
    std::fs::write(dest.join(PLIST), &other).unwrap();
    let err = upgrade(&repo, Some(&dest), |_| Ok(()), |_, ()| Ok(())).unwrap_err();
    assert!(format!("{err}").contains("another workflow"), "{err}");
    assert_eq!(std::fs::read_to_string(dest.join(PLIST)).unwrap(), other);
    assert_eq!(
        std::fs::read_to_string(dest.join("lookup.sh")).unwrap(),
        "lookup.sh old"
    );
    assert!(!dest.join("bd").exists());
}

#[test]
fn a_failed_preparation_changes_nothing_in_the_workflow() {
    let t = Tmp::new();
    let repo = make_repo(&t.0, "new");
    let dest = make_installed(&t.0);
    let before = std::fs::read(dest.join(PLIST)).unwrap();
    let migrated = std::cell::Cell::new(false);
    let err = upgrade(
        &repo,
        Some(&dest),
        |_| -> anyhow::Result<()> { anyhow::bail!("a migration is running") },
        |_, ()| {
            migrated.set(true);
            Ok(())
        },
    )
    .unwrap_err();
    assert!(format!("{err}").contains("running"));
    assert!(!migrated.get());
    assert!(!dest.join("bd").exists(), "bd was installed");
    assert_eq!(
        std::fs::read_to_string(dest.join("lookup.sh")).unwrap(),
        "lookup.sh old"
    );
    assert_eq!(std::fs::read(dest.join(PLIST)).unwrap(), before);
}

#[test]
fn an_edited_stylesheet_is_kept_as_a_backup() {
    let t = Tmp::new();
    let repo = make_repo(&t.0, "new");
    let dest = make_installed(&t.0);
    std::fs::write(dest.join("dict-entry.css"), "my colours").unwrap();
    upgrade(&repo, Some(&dest), |_| Ok(()), |_, ()| Ok(())).unwrap();
    assert_eq!(
        std::fs::read_to_string(dest.join("dict-entry.css.pre-2.0")).unwrap(),
        "my colours"
    );
    // an unchanged stylesheet leaves no backup
    let t2 = Tmp::new();
    let repo2 = make_repo(&t2.0, "new");
    let dest2 = make_installed(&t2.0);
    std::fs::copy(repo2.join("dict-entry.css"), dest2.join("dict-entry.css")).unwrap();
    upgrade(&repo2, Some(&dest2), |_| Ok(()), |_, ()| Ok(())).unwrap();
    assert!(!dest2.join("dict-entry.css.pre-2.0").exists());
    // a second edit before upgrading to the same version again gets its own backup
    std::fs::write(dest.join("dict-entry.css"), "my new colours").unwrap();
    upgrade(&repo, Some(&dest), |_| Ok(()), |_, ()| Ok(())).unwrap();
    let read = |n: &str| std::fs::read_to_string(dest.join(n)).unwrap();
    assert_eq!(read("dict-entry.css.pre-2.0"), "my colours");
    assert_eq!(read("dict-entry.css.pre-2.0-2"), "my new colours");
}

#[test]
fn upgrade_changes_nothing_if_a_plist_cannot_be_patched() {
    let t = Tmp::new();
    let repo = make_repo(&t.0, "new");
    std::fs::write(repo.join(PLIST), LATEST).unwrap();
    let dest = make_installed(&t.0);
    // the right workflow, but with no objects to patch
    plist("<dict><key>bundleid</key><string>mr.pennyworth.betterDicts</string></dict>")
        .to_file_xml(dest.join(PLIST))
        .unwrap();
    std::fs::write(dest.join("info.plist.orig"), V011).unwrap();
    let script = std::fs::read(dest.join("sayipa.sh")).ok();
    assert!(upgrade(&repo, Some(&dest), |_| Ok(()), |_, ()| Ok(())).is_err());
    assert_eq!(std::fs::read(dest.join("info.plist.orig")).unwrap(), V011);
    assert_eq!(std::fs::read(dest.join("sayipa.sh")).ok(), script);
    assert!(!dest.join("bd").exists());
}

#[test]
fn upgrade_takes_the_about_text_a_fresh_install_gets() {
    let t = Tmp::new();
    let repo = make_repo(&t.0, "new");
    let mut release = read(LATEST);
    let root = release.as_dictionary_mut().unwrap();
    root.insert(
        "readme".into(),
        Value::String("the plist's own text".into()),
    );
    release.to_file_xml(repo.join(PLIST)).unwrap();
    let dest = make_installed(&t.0);
    std::fs::write(dest.join(PLIST), V011).unwrap();
    std::fs::write(dest.join("info.plist.orig"), V011).unwrap();
    let out = t.0.join("output");
    package(&repo, &out).unwrap();
    upgrade(&repo, Some(&dest), |_| Ok(()), |_, ()| Ok(())).unwrap();
    let readme = |p: PathBuf| {
        let wf = Value::from_file(p).unwrap();
        wf.as_dictionary().unwrap()["readme"].clone()
    };
    let fresh = readme(out.join(PLIST));
    for name in [PLIST, "info.plist.orig"] {
        assert_eq!(readme(dest.join(name)), fresh, "{name}");
    }
}
