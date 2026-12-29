//! What `save_original` writes to `info.plist.orig`, and when it replaces one.
use super::tests::{original, workflow_with_data, CHANGED};
use super::{run, save_original};
use crate::graph;
use plist::Value;

#[test]
fn setup_replaces_a_backup_that_does_not_parse_and_keeps_a_copy() {
    let (root, wf, _) = workflow_with_data("torn-backup");
    let backup = wf.join("info.plist.orig");
    let kept = wf.join("info.plist.orig.damaged");
    let torn = &original()[..original().len() / 2];
    for bad in ["", torn] {
        // a live graph that could not be reset to never becomes the backup
        std::fs::write(wf.join("info.plist"), CHANGED).unwrap();
        std::fs::write(&backup, bad).unwrap();
        save_original(&wf, true).unwrap();
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), bad);
        std::fs::write(wf.join("info.plist"), original()).unwrap();
        save_original(&wf, true).unwrap();
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), original());
        assert_eq!(std::fs::read_to_string(&kept).unwrap(), bad);
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_new_backup_has_no_imported_dictionaries() {
    let (root, wf, data) = workflow_with_data("baseline");
    let (live, backup) = (wf.join("info.plist"), wf.join("info.plist.orig"));
    for torn in [None, Some("")] {
        std::fs::write(&live, original()).unwrap();
        let mut g = graph::Graph::load(&live).unwrap();
        let (argument, _) = g.add_dictionary_argument("a-book").unwrap();
        let mut gone = vec![argument.clone()];
        gone.push(g.new_keyword("search a", "a").unwrap());
        gone.push(g.new_hotkey("a").unwrap());
        gone.push(g.new_fallback("a", "search a").unwrap());
        for uid in &gone[1..] {
            g.connect(uid, &argument, 0, None).unwrap();
        }
        // a user's hotkey behind a junction, and one that also opens the lookup
        let junction = g.new_junction().unwrap();
        g.connect(&junction, &argument, 0, None).unwrap();
        let behind = g.new_hotkey("behind").unwrap();
        g.connect(&behind, &junction, 0, None).unwrap();
        let both = g.new_hotkey("both").unwrap();
        g.connect(&both, &argument, 0, None).unwrap();
        g.connect(&both, graph::LOOKUP_UI, 0, None).unwrap();
        gone.extend([junction, behind]);
        // arguments that name no imported dictionary stay
        let others: Vec<_> = ["", "{var:pick}"]
            .iter()
            .map(|id| g.add_dictionary_argument(id).unwrap().0)
            .collect();
        g.save().unwrap();
        match torn {
            Some(torn) => std::fs::write(&backup, torn).unwrap(),
            None => std::fs::remove_file(&backup).unwrap(),
        }
        save_original(&wf, true).unwrap();
        let saved = std::fs::read_to_string(&backup).unwrap();
        assert!(saved.contains(&both));
        assert!(others.iter().all(|uid| saved.contains(uid)));
        for uid in gone {
            assert!(!saved.contains(&uid), "{torn:?} kept an imported object");
        }
    }
    run(&data, &wf).unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn setup_replaces_a_backup_that_reset_would_refuse_and_keeps_a_copy() {
    let (root, wf, data) = workflow_with_data("unusable");
    let (live, backup) = (wf.join("info.plist"), wf.join("info.plist.orig"));
    std::fs::write(&live, original()).unwrap();
    let mut broken = graph::Graph::load(&live).unwrap().root;
    let objects = broken.get_mut("objects").and_then(Value::as_array_mut);
    objects.unwrap().retain(|o| {
        let uid = o.as_dictionary().and_then(|o| o.get("uid")?.as_string());
        uid != Some(graph::LOOKUP_DISPATCH)
    });
    graph::write_plist(&backup, &Value::Dictionary(broken)).unwrap();
    let bad = std::fs::read(&backup).unwrap();
    save_original(&wf, true).unwrap();
    assert_eq!(std::fs::read_to_string(&backup).unwrap(), original());
    assert_eq!(
        std::fs::read(wf.join("info.plist.orig.damaged")).unwrap(),
        bad
    );
    // another workflow's backup is left for reset to refuse, even one that is damaged too
    let foreign = original().replace("com.example.bd", "com.example.other");
    let torn = foreign.replace(graph::LOOKUP_DISPATCH, "gone");
    for theirs in [&foreign, &torn] {
        std::fs::write(&backup, theirs).unwrap();
        save_original(&wf, true).unwrap();
        assert_eq!(&std::fs::read_to_string(&backup).unwrap(), theirs);
    }
    // one that names no workflow is damaged: it is replaced, but never without a copy
    let kept = wf.join("info.plist.orig.damaged");
    for nameless in [
        original().replace("<key>bundleid</key>", "<key>was</key>"),
        original().replace("<string>com.example.bd</string>", "<integer>1</integer>"),
    ] {
        std::fs::write(&backup, &nameless).unwrap();
        save_original(&wf, true).unwrap();
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), original());
        assert_eq!(std::fs::read_to_string(&kept).unwrap(), nameless);
    }
    // an obsolete backup that still reads as a graph is not called damaged
    std::fs::remove_file(&kept).unwrap();
    let old = include_str!("../../testdata/info-0.11.0.plist")
        .replace("mr.pennyworth.betterDicts", "com.example.bd");
    std::fs::write(&backup, old).unwrap();
    save_original(&wf, true).unwrap();
    assert_eq!(std::fs::read_to_string(&backup).unwrap(), original());
    assert!(!kept.exists());
    run(&data, &wf).unwrap();
    std::fs::remove_dir_all(root).unwrap();
}
