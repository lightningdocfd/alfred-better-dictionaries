//! First-run setup and the rebuild of indexes that do not open or turn out damaged.
use super::*;
use crate::lookup::repair::{attach_repair_notice, Cause, Repair, DAMAGED, STATUS_FRESH_SECS};
use crate::retry::MIGRATE_RETRY_SECS;

#[test]
fn an_index_found_damaged_while_searching_is_rebuilt_at_once() {
    let panics = |_: &Index, _: &str, _: usize| -> Vec<Hit> { panic!("corrupt index") };
    let data = data_with_good_dict();
    let started = RefCell::new(vec![]);
    let spawn = |_: &DataDir, job: Job| started.borrow_mut().push(job);
    let v = lookup_with(&data, &data.file("wf"), "word", &spawn, &panics).unwrap();
    assert_eq!(titles(&v), [DAMAGED.0]);
    assert!(!data.index("good").exists(), "the damaged index is deleted");
    assert_eq!(
        *started.borrow(),
        [Job::Migrate],
        "and its rebuild starts now"
    );
    // a dictionary keyword does the same
    pack_and_index(
        &data,
        "good",
        vec![(
            "word".into(),
            vec![String::from_utf8(HELLO.into()).unwrap()],
        )],
    )
    .unwrap();
    let v = search_dict_with(&data, &data.file("wf"), "good", "word", &spawn, &panics).unwrap();
    assert_eq!(titles(&v), [DAMAGED.0]);
    assert_eq!(*started.borrow(), [Job::Migrate, Job::Migrate]);
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn one_broken_index_does_not_block_the_healthy_dictionaries() {
    let data = data_with_good_dict();
    add_broken_dict(&data);
    let started = RefCell::new(vec![]);
    let spawn = |_: &DataDir, job: Job| started.borrow_mut().push(job);
    let v = lookup_with(&data, &data.file("wf"), "word", &spawn, &query::search).unwrap();
    let t = titles(&v);
    assert_eq!(t[0], "word", "results come first");
    assert!(t[1].starts_with("Upgrading your dictionaries"));
    assert!(
        v.get("rerun").is_none(),
        "a refresh would redraw the results being read"
    );
    assert_eq!(*started.borrow(), [Job::Migrate]);
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn an_index_that_no_longer_matches_its_pack_is_rebuilt() {
    let data = data_with_good_dict();
    let mut pack = std::fs::read(data.pack("good")).unwrap();
    pack.push(0);
    std::fs::write(data.pack("good"), pack).unwrap();
    assert!(!index_ok(&data, "good"));
    let started = RefCell::new(vec![]);
    let spawn = |_: &DataDir, job: Job| started.borrow_mut().push(job);
    let v = lookup_with(&data, &data.file("wf"), "word", &spawn, &query::search).unwrap();
    assert!(titles(&v)[0].starts_with("Upgrading"));
    assert_eq!(*started.borrow(), [Job::Migrate]);
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn a_dictionary_keyword_repairs_a_mismatched_index_like_lookup_does() {
    let data = data_with_good_dict();
    let started = RefCell::new(vec![]);
    let spawn = |_: &DataDir, job: Job| started.borrow_mut().push(job);
    let v = search_dict_with(
        &data,
        &data.file("wf"),
        "good",
        "word",
        &spawn,
        &query::search,
    )
    .unwrap();
    assert_eq!(titles(&v), ["word"]);
    assert!(started.borrow().is_empty());
    let mut pack = std::fs::read(data.pack("good")).unwrap();
    pack.push(0);
    std::fs::write(data.pack("good"), pack).unwrap();
    let v = search_dict_with(
        &data,
        &data.file("wf"),
        "good",
        "word",
        &spawn,
        &query::search,
    )
    .unwrap();
    assert!(titles(&v)[0].starts_with("Upgrading"));
    assert_eq!(v["rerun"], 2);
    assert_eq!(*started.borrow(), [Job::Migrate]);
    let v = search_dict_with(
        &data,
        &data.file("wf"),
        "never-imported",
        "word",
        &spawn,
        &query::search,
    )
    .unwrap();
    assert!(titles(&v)[0].contains("not imported"), "{v}");
    register_dict(&data, "Gone", "gone").unwrap();
    let v = search_dict_with(
        &data,
        &data.file("wf"),
        "gone",
        "word",
        &spawn,
        &query::search,
    )
    .unwrap();
    assert!(titles(&v)[0].contains("missing"));
    assert_eq!(
        *started.borrow(),
        [Job::Migrate],
        "nothing to repair for either"
    );
    // an id that is a path never reaches the filesystem, so no repair starts outside the folder
    for bad in ["../good", "/tmp", ".."] {
        assert!(
            search_dict_with(&data, &data.file("wf"), bad, "word", &spawn, &query::search).is_err()
        );
    }
    assert_eq!(*started.borrow(), [Job::Migrate]);
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn a_damaged_index_is_left_to_the_writer_holding_its_dictionary() {
    let data = data_with_good_dict();
    let ix = Index::open(data.index("good")).unwrap();
    let held = crate::store::lock_exclusive(&data.dict_lock("good")).unwrap();
    discard_index(&data, "good", &ix);
    assert!(data.index("good").exists(), "an import is replacing it");
    drop(held);
    discard_index(&data, "good", &ix);
    assert!(!data.index("good").exists());
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn a_new_index_published_since_the_damaged_one_was_opened_is_kept() {
    let data = data_with_good_dict();
    let old = Index::open(data.index("good")).unwrap();
    let fresh = data.file("fresh.bin");
    std::fs::copy(data.index("good"), &fresh).unwrap();
    std::fs::rename(&fresh, data.index("good")).unwrap();
    discard_index(&data, "good", &old);
    assert!(data.index("good").exists(), "the writer's new index stays");
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn a_recent_upgrade_failure_is_shown_not_retried() {
    let data = data_with_good_dict();
    add_broken_dict(&data);
    crate::retry::record_migrate_failure(&data, "disk full").unwrap();
    let started = RefCell::new(vec![]);
    let spawn = |_: &DataDir, job: Job| started.borrow_mut().push(job);
    let v = lookup_with(&data, &data.file("wf"), "word", &spawn, &query::search).unwrap();
    assert!(v["items"][1]["subtitle"]
        .as_str()
        .unwrap()
        .contains("disk full"));
    assert!(started.borrow().is_empty());
    // later the failure marker is old: retry
    let old = SystemTime::now() - Duration::from_secs(MIGRATE_RETRY_SECS + 60);
    std::fs::File::options()
        .write(true)
        .open(Job::Migrate.failed_path(&data))
        .unwrap()
        .set_modified(old)
        .unwrap();
    let retried = RefCell::new(vec![]);
    let spawn = |_: &DataDir, job: Job| retried.borrow_mut().push(job);
    lookup_with(&data, &data.file("wf"), "word", &spawn, &query::search).unwrap();
    assert_eq!(*retried.borrow(), [Job::Migrate]);
    assert!(v["items"][1]["subtitle"]
        .as_str()
        .unwrap()
        .contains(".dict-import"));
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn a_setup_failure_whose_reason_could_not_be_saved_still_says_something() {
    // what a full disk leaves
    let data = temp();
    std::fs::write(Job::Setup.failed_path(&data), "").unwrap();
    std::fs::write(data.file("setup.tried"), "0").unwrap();
    let spawn = |_: &DataDir, _: Job| {};
    let v = first_run(&data, &[], &spawn).unwrap();
    assert_eq!(
        v["items"][0]["subtitle"],
        "The reason could not be recorded (is the disk full?)"
    );
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn an_empty_setup_failure_is_shown_even_when_a_retry_is_due() {
    // a full disk cannot write setup.tried either, so a retry is always due
    let data = temp();
    std::fs::write(Job::Setup.failed_path(&data), "").unwrap();
    let started = RefCell::new(vec![]);
    let spawn = |_: &DataDir, job: Job| started.borrow_mut().push(job);
    let v = first_run(&data, &[], &spawn).unwrap();
    assert_eq!(
        v["items"][0]["subtitle"],
        "The reason could not be recorded (is the disk full?)"
    );
    assert_eq!(v["rerun"], 1, "the retry's results appear by themselves");
    assert_eq!(*started.borrow(), [Job::Setup]);
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn a_setup_failure_whose_attempt_could_not_be_recorded_is_shown() {
    // a disk that filled after an earlier failure: replacing setup.failed frees the room for the
    // new reason, but setup.tried stays as it was, or was never written
    let data = temp();
    std::fs::write(Job::Setup.failed_path(&data), "no space left\n").unwrap();
    let started = RefCell::new(vec![]);
    let spawn = |_: &DataDir, job: Job| started.borrow_mut().push(job);
    let v = first_run(&data, &[], &spawn).unwrap();
    assert_eq!(v["items"][0]["subtitle"], "no space left");
    assert_eq!(v["rerun"], 1);
    assert_eq!(*started.borrow(), [Job::Setup]);
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn an_upgrade_failure_without_a_reason_still_says_something() {
    let mut v = serde_json::json!({"items": []});
    attach_repair_notice(&mut v, Repair::Failed(String::new()), Cause::Upgrade, None);
    let subtitle = v["items"][0]["subtitle"].as_str().unwrap();
    assert!(
        subtitle.starts_with("The reason could not be recorded (is the disk full?). Details"),
        "{subtitle}"
    );
}

#[test]
fn with_only_broken_dictionaries_the_notice_stands_alone_and_reruns() {
    let data = temp();
    add_broken_dict(&data);
    std::fs::write(data.file("setup.done"), "").unwrap();
    let spawn = |_: &DataDir, _: Job| {};
    let v = lookup_with(&data, &data.file("wf"), "word", &spawn, &query::search).unwrap();
    assert_eq!(v["rerun"], 2);
    assert!(titles(&v).iter().any(|t| t.starts_with("Upgrading")));
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn an_unstarted_setup_worker_leaves_the_retry_window_open() {
    let data = temp();
    let started = RefCell::new(vec![]);
    let spawn = |_: &DataDir, job: Job| started.borrow_mut().push(job);
    let v = lookup_with(&data, &data.file("wf"), "word", &spawn, &query::search).unwrap();
    assert!(titles(&v)[0].starts_with("Setting up"));
    lookup_with(&data, &data.file("wf"), "word", &spawn, &query::search).unwrap();
    assert_eq!(*started.borrow(), [Job::Setup; 2]);
    assert!(!data.file("setup.tried").exists());
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn a_failed_setup_says_why_until_it_may_be_tried_again() {
    let data = temp();
    std::fs::write(Job::Setup.failed_path(&data), "disk full\n").unwrap();
    let tried = data.file("setup.tried");
    // the fifth attempt just failed
    std::fs::write(&tried, "5").unwrap();
    let started = RefCell::new(vec![]);
    let spawn = |_: &DataDir, job: Job| started.borrow_mut().push(job);
    let v = first_run(&data, &[], &spawn).unwrap();
    assert_eq!(v["items"][0]["subtitle"], "disk full");
    assert!(started.borrow().is_empty());
    // two minutes on, it is retried for someone with nothing to search, not for someone who has
    let earlier = SystemTime::now() - Duration::from_secs(120);
    for marker in [&tried, &Job::Setup.failed_path(&data)] {
        File::options()
            .write(true)
            .open(marker)
            .unwrap()
            .set_modified(earlier)
            .unwrap();
    }
    let other = DictRef {
        title: "Other".into(),
        id: "other".into(),
    };
    assert!(first_run(&data, &[other], &spawn).is_none());
    assert!(started.borrow().is_empty(), "the retries back off");
    let v = first_run(&data, &[], &spawn).unwrap();
    assert!(titles(&v)[0].starts_with("Setting up"));
    assert_eq!(*started.borrow(), [Job::Setup]);
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn an_older_setup_marker_with_only_the_dictionary_still_retries_setup() {
    let data = temp();
    std::fs::write(data.file("setup.done"), "").unwrap();
    let dict = |id: &str| DictRef {
        title: id.into(),
        id: id.into(),
    };
    let started = RefCell::new(vec![]);
    let spawn = |_: &DataDir, job: Job| started.borrow_mut().push(job);
    let noad = [dict("com-apple-dictionary-NOAD")];
    for id in ["com-apple-dictionary-NOAD", "com-apple-dictionary-OAWT"] {
        std::fs::create_dir_all(data.dict_dir(id)).unwrap();
        std::fs::write(data.pack(id), "").unwrap();
    }
    assert!(first_run(&data, &noad, &spawn).is_none());
    assert_eq!(*started.borrow(), [Job::Setup]);
    let both = [noad[0].clone(), dict("com-apple-dictionary-OAWT")];
    first_run(&data, &both, &spawn);
    assert_eq!(started.borrow().len(), 1, "both imported: setup is done");
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn a_registered_dictionary_without_files_gets_a_row_and_setup_runs_again() {
    let data = data_with_good_dict();
    std::fs::write(data.file("setup.done"), "").unwrap();
    register_dict(&data, "Lost Book", "lost").unwrap();
    let started = RefCell::new(vec![]);
    let spawn = |_: &DataDir, job: Job| started.borrow_mut().push(job);
    let v = lookup_with(&data, &data.file("wf"), "word", &spawn, &query::search).unwrap();
    assert_eq!(titles(&v), ["word", "Lost Book: files are missing"]);
    assert!(
        started.borrow().is_empty(),
        "setup only restores Apple's own"
    );
    for (title, id) in [
        ("NOAD", "com-apple-dictionary-NOAD"),
        ("Thesaurus", "com-apple-dictionary-OAWT"),
    ] {
        register_dict(&data, title, id).unwrap();
    }
    let v = lookup_with(&data, &data.file("wf"), "word", &spawn, &query::search).unwrap();
    assert!(
        titles(&v).contains(&"NOAD: files are missing".to_string()),
        "{v}"
    );
    assert_eq!(*started.borrow(), [Job::Setup]);
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn a_crashed_upgrade_is_not_restarted_at_once() {
    let data = data_with_good_dict();
    add_broken_dict(&data);
    crate::retry::start_migration(&data).unwrap();
    let spawn = |_: &DataDir, _: Job| panic!("restarted without delay");
    let v = lookup_with(&data, &data.file("wf"), "word", &spawn, &query::search).unwrap();
    assert!(titles(&v).iter().any(|t| t.contains("failed")), "{v}");
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn a_running_setup_shows_its_status_in_the_waiting_row() {
    let data = temp();
    let spawn = |_: &DataDir, _: Job| {};
    let waiting = || {
        first_run(&data, &[], &spawn).unwrap()["items"][0]["subtitle"]
            .as_str()
            .unwrap()
            .to_string()
    };
    crate::ui::notify(&data, "Importing Book", "reading dictionary…");
    assert!(!waiting().contains("Book"), "no setup is running");
    let _running = Job::Setup.acquire(&data).unwrap().unwrap();
    assert_eq!(waiting(), "Importing Book: reading dictionary…");
    let old = SystemTime::now() - Duration::from_secs(STATUS_FRESH_SECS + 60);
    File::options()
        .write(true)
        .open(data.file("progress.txt"))
        .unwrap()
        .set_modified(old)
        .unwrap();
    assert!(!waiting().contains("Book"), "left over from an earlier run");
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn a_running_upgrade_shows_its_status_in_the_upgrade_row() {
    let data = data_with_good_dict();
    add_broken_dict(&data);
    crate::ui::notify(&data, "Building search index", "40%");
    let _running = Job::Migrate.acquire(&data).unwrap().unwrap();
    let spawn = |_: &DataDir, _: Job| {};
    let v = lookup_with(&data, &data.file("wf"), "word", &spawn, &query::search).unwrap();
    let row = v["items"].as_array().unwrap().last().unwrap();
    assert_eq!(row["subtitle"], "Building search index: 40%");
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn an_index_of_the_previous_format_starts_the_upgrade_job() {
    let data = data_with_good_dict();
    let mut bytes = std::fs::read(data.index("good")).unwrap();
    bytes[..8].copy_from_slice(b"BDIDX003");
    std::fs::write(data.index("good"), &bytes).unwrap();
    let started = RefCell::new(vec![]);
    let spawn = |_: &DataDir, job: Job| started.borrow_mut().push(job);
    let v = lookup_with(&data, &data.file("wf"), "word", &spawn, &query::search).unwrap();
    assert_eq!(*started.borrow(), [Job::Migrate]);
    assert!(titles(&v)[0].starts_with("Upgrading"), "{:?}", titles(&v));
    std::fs::remove_dir_all(data.path()).unwrap();
}

/// Flip a byte inside the only block of the dictionary's pack, keeping its length.
fn damage_pack(data: &DataDir, id: &str) {
    let mut pack = std::fs::read(data.pack(id)).unwrap();
    let at = pack.len() - 6;
    pack[at] ^= 0xff;
    // written beside and renamed, as any restore would be: bd never edits a pack in place
    let new = data.pack(id).with_extension("new");
    std::fs::write(&new, pack).unwrap();
    std::fs::rename(new, data.pack(id)).unwrap();
}

#[test]
fn a_definition_lost_to_a_damaged_pack_says_to_reimport() {
    let data = data_with_good_dict();
    damage_pack(&data, "good");
    let started = RefCell::new(vec![]);
    let spawn = |_: &DataDir, job: Job| started.borrow_mut().push(job);
    let v = lookup_with(&data, &data.file("wf"), "word", &spawn, &query::search).unwrap();
    let row = v["items"][0]["subtitle"].as_str().unwrap();
    assert!(
        row.contains("damaged") && row.contains(".dict-import"),
        "{row}"
    );
    assert!(
        data.index("good").exists(),
        "the other definitions stay searchable"
    );
    assert!(started.borrow().is_empty(), "a rebuild would not help");
    assert!(crate::pack::needs_reimport(&data, "good"));
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn a_pack_with_its_blocks_swapped_says_to_reimport() {
    let data = data_with_good_dict();
    // two definitions too large to share a block, compressing to different lengths
    let big = |w: &str, filler: &str| {
        let html = format!("<d:entry d:title=\"{w}\">{}</d:entry>", filler.repeat(4000));
        (w.to_string(), vec![html])
    };
    let words = vec![big("word", "lorem "), big("other", "ipsum dolor ")];
    pack_and_index(&data, "good", words).unwrap();
    let pack = std::fs::read(data.pack("good")).unwrap();
    let (header, blocks) = pack.split_at(16);
    let second = (1..blocks.len())
        .find(|&i| blocks[i..].starts_with(&[0x1f, 0x8b, 8]))
        .unwrap();
    let (a, b) = blocks.split_at(second);
    std::fs::write(data.pack("good"), [header, b, a].concat()).unwrap();
    let started = RefCell::new(vec![]);
    let spawn = |_: &DataDir, job: Job| started.borrow_mut().push(job);
    let v = lookup_with(&data, &data.file("wf"), "word", &spawn, &query::search).unwrap();
    let row = v["items"][0]["subtitle"].as_str().unwrap();
    assert!(row.contains("damaged"), "{row}");
    assert!(data.index("good").exists());
    assert!(started.borrow().is_empty(), "a rebuild would not help");
    assert!(crate::pack::needs_reimport(&data, "good"));
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn a_damaged_pack_is_not_rebuilt_again_and_again() {
    let data = data_with_good_dict();
    damage_pack(&data, "good");
    std::fs::remove_file(data.index("good")).unwrap();
    let err = crate::pack::reindex_from_pack(&data, "good").unwrap_err();
    assert!(format!("{err:#}").contains(".dict-import"), "{err:#}");
    let started = RefCell::new(vec![]);
    let spawn = |_: &DataDir, job: Job| started.borrow_mut().push(job);
    for query in ["word", ""] {
        let v = lookup_with(&data, &data.file("wf"), query, &spawn, &query::search).unwrap();
        assert!(titles(&v).iter().any(|t| t.contains("damaged")), "{v}");
    }
    let v = search_dict_with(
        &data,
        &data.file("wf"),
        "good",
        "word",
        &spawn,
        &query::search,
    );
    assert!(titles(&v.unwrap())[0].contains("damaged"));
    assert!(started.borrow().is_empty());
    assert!(crate::pack::needs_reimport(&data, "good"));
    // a new pack in its place is judged afresh
    pack_and_index(&data, "good", vec![("word".into(), vec![defn_of("word")])]).unwrap();
    assert!(!crate::pack::needs_reimport(&data, "good"));
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn an_index_pointing_at_the_wrong_definition_is_rebuilt_from_a_sound_pack() {
    let data = data_with_good_dict();
    // as an older index without a checksum could be: well formed, but wrong
    let pack = std::fs::read(data.pack("good")).unwrap();
    let mut b = Builder::new();
    b.set_pack_len(pack.len() as u64);
    b.add(&Prepared {
        rec: DocRec {
            title: "word".into(),
            name: "n0.html".into(),
            off: 17,
            len: 4,
            ..Default::default()
        },
        full_terms: vec![],
        shown: Default::default(),
    });
    b.finish(data.index("good")).unwrap();
    let started = RefCell::new(vec![]);
    let spawn = |_: &DataDir, job: Job| started.borrow_mut().push(job);
    lookup_with(&data, &data.file("wf"), "word", &spawn, &query::search).unwrap();
    assert!(!data.index("good").exists());
    assert_eq!(*started.borrow(), [Job::Migrate]);
    assert!(!crate::pack::needs_reimport(&data, "good"));
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn a_definition_that_reads_like_the_failure_keeps_its_index() {
    let data = data_with_good_dict();
    let text = r#"<d:entry d:title="word">Definition unavailable (try again)</d:entry>"#;
    pack_and_index(&data, "good", vec![("word".into(), vec![text.into()])]).unwrap();
    let spawn = |_: &DataDir, _: Job| {};
    // one dictionary's own search, whose lines carry no label
    let wf = data.file("wf");
    let v = search_dict_with(&data, &wf, "good", "word", &spawn, &query::search).unwrap();
    let line = &v["items"][0]["subtitle"];
    assert_eq!(line, "Definition unavailable (try again)", "{v}");
    assert!(data.index("good").exists());
    std::fs::remove_dir_all(data.path()).unwrap();
}

fn defn_of(word: &str) -> String {
    format!(r#"<d:entry d:title="{word}">{word}</d:entry>"#)
}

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
