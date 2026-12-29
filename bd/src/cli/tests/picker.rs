//! What `.dict-import` offers.
use super::*;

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
