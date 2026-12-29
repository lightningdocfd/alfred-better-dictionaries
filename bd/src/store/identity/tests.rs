use crate::import::{import, import_with_paths, Objects};
use crate::store::{imported_dicts, storage_id, DataDir};
use crate::{appledict, dict};
use std::path::{Path, PathBuf};

fn template_in_tmp(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("bd-{tag}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::copy(
        concat!(env!("CARGO_MANIFEST_DIR"), "/../info.plist"),
        dir.join("info.plist"),
    )
    .unwrap();
    dir
}

/// A bundle without an identifier that calls itself `name`.
fn book(root: &Path, dir: &str, name: &str) -> PathBuf {
    let path = root.join(dir);
    appledict::test_bundle(&path, "x", name, "word");
    let mut info = plist::Dictionary::new();
    info.insert("CFBundleDisplayName".into(), name.into());
    plist::Value::Dictionary(info)
        .to_file_xml(path.join("Contents/Info.plist"))
        .unwrap();
    path
}

fn titles(data: &DataDir) -> Vec<(String, String)> {
    imported_dicts(data)
        .unwrap()
        .into_iter()
        .map(|d| (d.id, d.title))
        .collect()
}

#[test]
fn a_renamed_folder_without_an_identifier_keeps_its_one_entry() {
    let root = template_in_tmp("no-id-renamed");
    let data = DataDir::create(root.join("data")).unwrap();
    let first = book(&root, "First.dictionary", "My Book");
    import(&data, &root, &first, Objects::Create).unwrap();
    let entry = titles(&data);
    let plist = std::fs::read(root.join("info.plist")).unwrap();
    let second = root.join("First v2.dictionary");
    std::fs::rename(&first, &second).unwrap();
    // the second time round, the entry is found by the path it now records
    for _ in 0..2 {
        import(&data, &root, &second, Objects::Create).unwrap();
        assert_eq!(titles(&data), entry);
        assert_eq!(std::fs::read(root.join("info.plist")).unwrap(), plist);
    }
    let info = dict::read_info(&second).unwrap();
    assert_eq!(storage_id(&data, &info, &second).unwrap(), entry[0].0);

    // renaming back and forth finds the entry again
    for (from, to) in [(&second, &first), (&first, &second)] {
        std::fs::rename(from, to).unwrap();
        import(&data, &root, to, Objects::Skip).unwrap();
        assert_eq!(titles(&data), entry);
    }

    // another book under the old folder name is not the renamed one
    let new = book(&root, "First.dictionary", "Other");
    let info = dict::read_info(&new).unwrap();
    let id = storage_id(&data, &info, &new).unwrap();
    assert_ne!(id, entry[0].0, "so .dict-import still offers it");
    import(&data, &root, &new, Objects::Skip).unwrap();
    assert_eq!(titles(&data).len(), 2);
    assert_eq!(storage_id(&data, &info, &new).unwrap(), id);

    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_renamed_folder_is_not_guessed_between_two_entries_or_without_a_name() {
    let root = template_in_tmp("no-id-ambiguous");
    let data = DataDir::create(root.join("data")).unwrap();
    let skip = Objects::Skip;
    let a = book(&root, "A.dictionary", "Same");
    let b = book(&root, "B.dictionary", "Same");
    import(&data, &root, &a, skip).unwrap();
    import(&data, &root, &b, skip).unwrap();
    std::fs::remove_dir_all(&a).unwrap();
    std::fs::remove_dir_all(&b).unwrap();
    let c = book(&root, "C.dictionary", "Same");
    import(&data, &root, &c, skip).unwrap();
    assert_eq!(titles(&data).len(), 3);

    // "Dictionary" stands for any bundle that names itself nothing
    let d = book(&root, "D.dictionary", "x");
    let e = root.join("E.dictionary");
    let unnamed = plist::Value::Dictionary(Default::default());
    unnamed.to_file_xml(d.join("Contents/Info.plist")).unwrap();
    import(&data, &root, &d, skip).unwrap();
    std::fs::rename(&d, &e).unwrap();
    import(&data, &root, &e, skip).unwrap();
    assert_eq!(titles(&data).len(), 5);

    // nor does an empty name say which bundle it was
    let f = book(&root, "F.dictionary", "");
    let g = root.join("G.dictionary");
    import(&data, &root, &f, skip).unwrap();
    std::fs::rename(&f, &g).unwrap();
    import(&data, &root, &g, skip).unwrap();
    assert_eq!(titles(&data).len(), 7);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_numbered_id_is_not_taken_from_another_installed_bundle() {
    let root = template_in_tmp("no-id-numbered");
    let data = DataDir::create(root.join("data")).unwrap();
    let skip = Objects::Skip;
    let first = book(&root, "First.dictionary", "Book");
    import(&data, &root, &first, skip).unwrap();
    let second = root.join("Second.dictionary");
    std::fs::rename(&first, &second).unwrap();
    import(&data, &root, &second, skip).unwrap();
    let new = book(&root, "First.dictionary", "Other");
    import(&data, &root, &new, skip).unwrap();
    std::fs::remove_dir_all(&new).unwrap();
    for dir in ["x", "y"] {
        std::fs::create_dir(root.join(dir)).unwrap();
    }
    let foo = book(&root, "x/First.dictionary", "Foo");
    let other = book(&root, "y/First.dictionary", "Other");
    let before = titles(&data);
    let installed = || vec![foo.clone(), other.clone()];
    let err = import_with_paths(&data, &root, &foo, skip, installed).unwrap_err();
    assert!(err.to_string().contains("already used"), "{err}");
    assert_eq!(titles(&data), before);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_retargeted_bundle_link_does_not_add_a_second_entry() {
    let root = template_in_tmp("no-id-link");
    let data = DataDir::create(root.join("data")).unwrap();
    let v1 = book(&root, "v1.dictionary", "Book");
    let v2 = book(&root, "v2.dictionary", "Book");
    let link = root.join("Link.dictionary");
    std::os::unix::fs::symlink(&v1, &link).unwrap();
    import(&data, &root, &link, Objects::Skip).unwrap();
    let entry = titles(&data);
    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(&v2, &link).unwrap();
    import(&data, &root, &link, Objects::Skip).unwrap_err();
    assert_eq!(titles(&data), entry);
    std::fs::remove_dir_all(&v1).unwrap();
    import(&data, &root, &link, Objects::Skip).unwrap();
    assert_eq!(titles(&data), entry);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_gone_bundle_of_another_name_keeps_its_entry() {
    let root = template_in_tmp("no-id-other-name");
    let data = DataDir::create(root.join("data")).unwrap();
    let a = book(&root, "A.dictionary", "Book");
    import(&data, &root, &a, Objects::Skip).unwrap();
    std::fs::remove_dir_all(&a).unwrap();
    let b = book(&root, "B.dictionary", "Other");
    import(&data, &root, &b, Objects::Skip).unwrap();
    assert_eq!(titles(&data).len(), 2);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn an_old_shared_entry_reimports_though_a_copy_is_installed_elsewhere() {
    let root = template_in_tmp("no-id-shared-copy");
    let data = DataDir::create(root.join("data")).unwrap();
    for dir in ["x", "y"] {
        std::fs::create_dir(root.join(dir)).unwrap();
    }
    let a = book(&root, "x/A.dictionary", "Book");
    let b = book(&root, "y/A.dictionary", "Book");
    let registry = r#"{"items":[{"title":"Book","arg":"dict"}]}"#;
    std::fs::write(data.file("imported.json"), registry).unwrap();
    let installed = || vec![a.clone(), b.clone()];
    import_with_paths(&data, &root, &a, Objects::Skip, installed).unwrap();
    assert_eq!(titles(&data), [("dict".into(), "Book".into())]);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_renamed_bundle_does_not_take_an_entry_while_a_namesake_is_installed() {
    let root = template_in_tmp("no-id-namesake");
    let data = DataDir::create(root.join("data")).unwrap();
    let skip = Objects::Skip;
    let a = book(&root, "A.dictionary", "Book");
    import(&data, &root, &a, skip).unwrap();
    let pack = std::fs::read(data.pack(&titles(&data)[0].0)).unwrap();
    let id = titles(&data)[0].0.clone();
    std::fs::remove_dir_all(&a).unwrap();
    let b = book(&root, "B.dictionary", "Book");
    let c = book(&root, "C.dictionary", "Book");
    let installed = || vec![b.clone(), c.clone()];
    // neither copy can be told to be the renamed one, even after the other has its own entry
    for copy in [&b, &c] {
        import_with_paths(&data, &root, copy, skip, installed).unwrap();
        assert_eq!(std::fs::read(data.pack(&id)).unwrap(), pack);
    }
    assert_eq!(titles(&data).len(), 3);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_link_in_a_renamed_folders_place_does_not_bypass_the_namesake() {
    let root = template_in_tmp("no-id-link-namesake");
    let data = DataDir::create(root.join("data")).unwrap();
    let v1 = book(&root, "v1.dictionary", "Book");
    let v2 = book(&root, "v2.dictionary", "Book");
    let other = book(&root, "other.dictionary", "Book");
    let link = root.join("Link.dictionary");
    std::os::unix::fs::symlink(&v1, &link).unwrap();
    import(&data, &root, &link, Objects::Skip).unwrap();
    let id = titles(&data)[0].0.clone();
    let pack = std::fs::read(data.pack(&id)).unwrap();
    std::fs::remove_dir_all(&v1).unwrap();
    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(&v2, &link).unwrap();
    let installed = || vec![link.clone(), other.clone()];
    import_with_paths(&data, &root, &link, Objects::Skip, installed).unwrap_err();
    assert_eq!(std::fs::read(data.pack(&id)).unwrap(), pack);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_recorded_path_that_cannot_be_examined_has_not_gone() {
    let root = template_in_tmp("no-id-unreadable");
    // a link to itself: looking through it fails with an error other than "not found"
    let shut = root.join("shut");
    std::os::unix::fs::symlink(&shut, &shut).unwrap();
    let info = plist::Dictionary::new();
    let recorded = format!("path:{}", shut.join("A.dictionary").display());
    let moved = root.join("A.dictionary");
    let renamed = root.join("B.dictionary");
    assert!(!dict::is_earlier_source(&info, &moved, &recorded));
    assert!(!dict::is_renamed_source(&info, &renamed, &recorded));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_case_only_rename_keeps_its_one_entry() {
    let root = template_in_tmp("no-id-case");
    let data = DataDir::create(root.join("data")).unwrap();
    let old = book(&root, "First.dictionary", "Book");
    import(&data, &root, &old, Objects::Skip).unwrap();
    let entry = titles(&data);
    let new = root.join("first.dictionary");
    std::fs::rename(&old, &new).unwrap();
    // a volume that ignores case still opens the old name; elsewhere a link stands in for that
    if !old.exists() {
        std::os::unix::fs::symlink(&new, &old).unwrap();
    }
    let installed = || vec![new.clone()];
    import_with_paths(&data, &root, &new, Objects::Skip, installed).unwrap();
    assert_eq!(titles(&data), entry);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn another_bundle_under_a_gone_folder_name_does_not_take_its_entry() {
    let root = template_in_tmp("no-id-same-folder");
    let data = DataDir::create(root.join("data")).unwrap();
    for dir in ["u", "l"] {
        std::fs::create_dir(root.join(dir)).unwrap();
    }
    let first = book(&root, "u/A.dictionary", "Book");
    import(&data, &root, &first, Objects::Skip).unwrap();
    let id = titles(&data)[0].0.clone();
    let pack = std::fs::read(data.pack(&id)).unwrap();
    let renamed = root.join("u/Old.dictionary");
    std::fs::rename(&first, &renamed).unwrap();
    // a namesake is installed elsewhere, or the name is not even the same
    for name in ["Book", "Unrelated"] {
        let other = book(&root, "l/A.dictionary", name);
        let installed = || vec![renamed.clone(), other.clone()];
        import_with_paths(&data, &root, &other, Objects::Skip, installed).unwrap_err();
        assert_eq!(std::fs::read(data.pack(&id)).unwrap(), pack, "{name}");
    }
    // nor does a different name take it with the original uninstalled
    std::fs::remove_dir_all(&renamed).unwrap();
    let other = root.join("l/A.dictionary");
    let installed = || vec![other.clone()];
    import_with_paths(&data, &root, &other, Objects::Skip, installed).unwrap_err();
    assert_eq!(std::fs::read(data.pack(&id)).unwrap(), pack);
    std::fs::remove_dir_all(root).unwrap();
}
