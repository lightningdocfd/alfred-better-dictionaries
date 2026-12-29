//! What the record of a failed upgrade holds back.
use super::*;

#[test]
fn an_upgrade_failure_whose_reason_cannot_be_written_still_delays_the_retry() {
    let data = data_with_good_dict();
    add_broken_dict(&data);
    // a folder in the marker's place fails the write, as a full disk does
    std::fs::create_dir(Job::Migrate.failed_path(&data)).unwrap();
    assert!(crate::retry::record_migrate_failure(&data, "disk full").is_err());
    assert!(crate::pack::needs_reimport(&data, "bad"));
    let started = RefCell::new(vec![]);
    let spawn = |_: &DataDir, job: Job| started.borrow_mut().push(job);
    let v = lookup_with(&data, &data.file("wf"), "word", &spawn, &query::search).unwrap();
    assert!(titles(&v).iter().any(|t| t.ends_with("failed")));
    assert!(started.borrow().is_empty());
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn a_marker_left_without_its_reason_gives_its_place_to_the_fallback() {
    // on a disk with room for one more file, keeping both would leave only the one ignored
    let data = data_with_good_dict();
    let marker = Job::Migrate.failed_path(&data);
    std::os::unix::fs::symlink("/dev/full", &marker).unwrap();
    assert!(crate::retry::record_migrate_failure(&data, "disk full").is_err());
    assert!(marker.symlink_metadata().is_err());
    assert!(crate::retry::recent_migrate_failure(&data).is_some());
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn a_failure_reason_cut_inside_a_character_still_delays_the_retry() {
    let data = data_with_good_dict();
    crate::retry::record_migrate_failure(&data, "Petit Larouss\u{e9}").unwrap();
    let marker = Job::Migrate.failed_path(&data);
    let mut bytes = std::fs::read(&marker).unwrap();
    bytes.pop();
    std::fs::write(&marker, bytes).unwrap();
    let why = crate::retry::recent_migrate_failure(&data).unwrap();
    assert!(why.starts_with("Petit Larouss"), "{why}");
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn an_upgrade_failure_another_bd_recorded_does_not_delay_the_rebuild() {
    let data = data_with_good_dict();
    add_broken_dict(&data);
    // bd 0.12.2 and earlier wrote the reason alone, or nothing on a full disk; later versions put
    // their own first
    std::fs::write(data.file("migrate.failed.0.0.1"), "").unwrap();
    for marker in ["", "invalid gzip header", "bd 0.0.1: invalid gzip header"] {
        std::fs::write(Job::Migrate.failed_path(&data), marker).unwrap();
        assert!(!crate::pack::needs_reimport(&data, "bad"), "{marker}");
        let started = RefCell::new(vec![]);
        let spawn = |_: &DataDir, job: Job| started.borrow_mut().push(job);
        let v = lookup_with(&data, &data.file("wf"), "word", &spawn, &query::search).unwrap();
        assert_eq!(*started.borrow(), [Job::Migrate], "{marker}");
        assert!(titles(&v).iter().any(|t| t.starts_with("Upgrading your")));
    }
    std::fs::remove_dir_all(data.path()).unwrap();
}
