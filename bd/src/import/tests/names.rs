//! Display names: what they are cleaned to, and which entry a bundle may take.

use super::*;

#[test]
fn a_hostile_display_name_leaves_the_workflow_well_formed() {
    let root = template_in_tmp("hostile-name");
    let data = DataDir::create(root.join("data")).unwrap();
    let a = book(&root, "A.dictionary", Some("x.a"), "A");
    // XML cannot hold these characters, so the bundle's plist has to be a binary one
    let mut info = dict::read_info(&a).unwrap();
    info.insert("CFBundleDisplayName".into(), "A\u{1}B\u{fffe}\nC".into());
    plist::Value::Dictionary(info)
        .to_file_binary(a.join("Contents/Info.plist"))
        .unwrap();
    let line = import(&data, &root, &a, Objects::Create).unwrap();
    assert_eq!(line, "Imported A B  C: 1 entries");
    let plist = std::fs::read_to_string(root.join("info.plist")).unwrap();
    assert!(plist.contains("search A B  C"));
    let forbidden = |c: char| !matches!(c, '\t' | '\n' | '\r' | ' '..='\u{fffd}' | '\u{10000}'..);
    assert!(!plist.contains(forbidden));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_title_recorded_before_names_were_cleaned_still_matches() {
    // the recorded title, the display name the bundle still has, and the name it gets now
    for (raw, cleaned) in [("A {1} ", "A (1)"), ("", "Real"), ("  ", "Real")] {
        let root = template_in_tmp("raw-title");
        let data = DataDir::create(root.join("data")).unwrap();
        // one entry from before sources were recorded, one whose bundle folder is renamed; a
        // blank name is no evidence for the former
        let shared = if raw.trim().is_empty() { "Other" } else { raw };
        let registry = serde_json::json!({"items": [
            {"title": shared, "arg": "dict"},
            {"title": raw, "arg": "x-a", "source": "bundle:x.a/Gone.dictionary"},
        ]});
        std::fs::write(data.file("imported.json"), registry.to_string()).unwrap();
        let mut bundles = vec![("A", Some("x.a"))];
        if !raw.trim().is_empty() {
            bundles.push(("B", None));
        }
        for (dir, id) in bundles {
            let bundle = book(&root, &format!("{dir}.dictionary"), id, raw);
            let mut info = dict::read_info(&bundle).unwrap();
            info.insert("CFBundleName".into(), "Real".into());
            plist::Value::Dictionary(info)
                .to_file_xml(bundle.join("Contents/Info.plist"))
                .unwrap();
            import(&data, &root, &bundle, Objects::Skip).unwrap();
        }
        let shared = if raw.trim().is_empty() {
            shared
        } else {
            cleaned
        };
        let expected = [("dict", shared), ("x-a", cleaned)]
            .map(|(id, title)| (id.to_string(), title.to_string()));
        assert_eq!(titles(&data), expected);
        std::fs::remove_dir_all(root).unwrap();
    }
}

/// A bundle whose display name is `display` and whose bundle name is "Real".
fn displayed(root: &Path, dir: &str, id: Option<&str>, display: &str) -> std::path::PathBuf {
    let bundle = book(root, dir, id, display);
    let mut info = dict::read_info(&bundle).unwrap();
    info.insert("CFBundleName".into(), "Real".into());
    plist::Value::Dictionary(info)
        .to_file_xml(bundle.join("Contents/Info.plist"))
        .unwrap();
    bundle
}

#[test]
fn names_that_only_look_alike_do_not_take_over_an_entry() {
    let long = "n".repeat(100);
    let (long_a, long_b) = (format!("{long}a"), format!("{long}b"));
    for (first, second) in [
        ("Book (UK)", "Book {UK}"),
        ("Book {UK}", "Book (UK)"),
        (long_a.as_str(), long_b.as_str()),
    ] {
        let root = template_in_tmp("alike");
        let data = DataDir::create(root.join("data")).unwrap();
        let a = displayed(&root, "A.dictionary", None, first);
        import(&data, &root, &a, Objects::Skip).unwrap();
        std::fs::remove_dir_all(&a).unwrap();
        let before = titles(&data);
        let b = displayed(&root, "B.dictionary", None, second);
        // a new edition with an identifier may change its name; without one only the name tells
        import(&data, &root, &b, Objects::Skip).unwrap();
        let after = titles(&data);
        assert_eq!(after.len(), 2);
        assert_eq!(after[0], before[0]);
        // the same name as written is still the same dictionary in a renamed folder
        let c = displayed(&root, "C.dictionary", None, first);
        import(&data, &root, &c, Objects::Skip).unwrap();
        assert_eq!(titles(&data), after);
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn a_legacy_entry_is_only_taken_by_the_name_it_records() {
    // the recorded title and the display name of a bundle that did not record it
    for (recorded, display) in [
        ("Real", ""),
        ("Book (UK)", "Book {UK}"),
        ("", ""),
        ("  ", "  "),
    ] {
        let root = template_in_tmp("legacy-name");
        let data = DataDir::create(root.join("data")).unwrap();
        let registry = serde_json::json!({"items": [{"title": recorded, "arg": "dict"}]});
        std::fs::write(data.file("imported.json"), registry.to_string()).unwrap();
        let b = displayed(&root, "B.dictionary", None, display);
        import(&data, &root, &b, Objects::Skip).unwrap();
        let after = self::recorded(&data);
        assert_eq!(after.len(), 2, "{recorded:?} {display:?}");
        assert_eq!(after[0], recorded);
        std::fs::remove_dir_all(root).unwrap();
    }
}

/// The titles `imported.json` holds, which older versions of `bd` compare names against.
fn recorded(data: &DataDir) -> Vec<String> {
    let text = std::fs::read_to_string(data.file("imported.json")).unwrap();
    let registry: serde_json::Value = serde_json::from_str(&text).unwrap();
    let items = registry["items"].as_array().unwrap();
    items
        .iter()
        .map(|i| i["title"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn the_registry_records_the_name_as_written_and_shows_it_cleaned() {
    for (written, shown) in [("Book {UK}", "Book (UK)"), ("A\nB ", "A B"), ("", "Real")] {
        let root = template_in_tmp("as-written");
        let data = DataDir::create(root.join("data")).unwrap();
        let a = displayed(&root, "A.dictionary", Some("x.a"), written);
        import(&data, &root, &a, Objects::Skip).unwrap();
        assert_eq!(recorded(&data), [written]);
        assert_eq!(titles(&data), [("x-a".to_string(), shown.to_string())]);
        std::fs::remove_dir_all(root).unwrap();
    }
}
