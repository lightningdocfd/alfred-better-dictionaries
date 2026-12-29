//! `bd package`.
use super::*;
use crate::pkg::export::{check_package_out, empty_out, PACKAGE_MARKER};

#[test]
fn package_exports_the_ui_and_stock_graph_without_the_pane_or_local_searches() {
    use std::os::unix::fs::PermissionsExt;
    let t = Tmp::new();
    let repo = make_repo(&t.0, "new");
    let path = repo.join(PLIST);
    std::fs::write(&path, LATEST).unwrap();
    // the workflow's own About text: the GitHub README links files the package does not ship
    let about = "Type `lookup` to find words like café & résumé.\n";
    let mut wf = Value::from_file(&path).unwrap();
    let root = wf.as_dictionary_mut().unwrap();
    root.insert("readme".into(), Value::String(about.into()));
    wf.to_file_xml(&path).unwrap();
    let mut graph = crate::graph::Graph::load(&path).unwrap();
    let local = graph.new_hotkey("local").unwrap();
    graph
        .connect(crate::graph::LOOKUP_INPUT, &local, 0, None)
        .unwrap();
    graph.connect(&local, UI, 0, None).unwrap();
    graph.save().unwrap();
    std::fs::create_dir(repo.join("AlfredExtraPane.app")).unwrap();
    std::fs::write(repo.join("extra-pane-config.json"), "{}").unwrap();
    let out = t.0.join("output");
    package(&repo, &out).unwrap();
    assert!(out.join("lookup.alfredui/ui.json").is_file());
    let script = out.join("lookup.alfredui/ui.sh");
    assert_eq!(
        std::fs::read(&script).unwrap(),
        std::fs::read(repo.join("lookup.alfredui/ui.sh")).unwrap()
    );
    assert_ne!(
        std::fs::metadata(script).unwrap().permissions().mode() & 0o111,
        0
    );
    for gone in ["AlfredExtraPane.app", "extra-pane-config.json"] {
        assert!(!out.join(gone).exists(), "{gone}");
    }
    let wf = Value::from_file(out.join(PLIST)).unwrap();
    let root = wf.as_dictionary().unwrap();
    assert!(find_object(root, &local).is_none());
    assert_eq!(root.get("readme").and_then(Value::as_string), Some(about));
    assert_eq!(edges(&wf, crate::graph::LOOKUP_INPUT, UI), 1);
    assert_graph_integrity(&wf);
}

#[test]
fn package_never_empties_the_checkout_or_an_unrelated_folder() {
    let t = Tmp::new();
    let repo = make_repo(&t.0, "new");
    for out in [repo.clone(), t.0.clone()] {
        // with the marker, only the check for the checkout itself can refuse
        std::fs::write(out.join(PACKAGE_MARKER), "").unwrap();
        let error = package(&repo, &out).err().map(|e| e.to_string());
        assert!(
            repo.join("lookup.sh").exists(),
            "{} was emptied",
            out.display()
        );
        assert!(
            error
                .as_deref()
                .is_some_and(|e| e.ends_with("it holds the repository")),
            "{error:?}"
        );
    }
    let unrelated = t.0.join("documents");
    std::fs::create_dir_all(&unrelated).unwrap();
    std::fs::write(unrelated.join("thesis.docx"), "years of work").unwrap();
    assert!(package(&repo, &unrelated).is_err());
    assert!(unrelated.join("thesis.docx").exists());
    // an installed workflow has info.plist and bd too, plus the user's own settings
    let installed = make_installed(&t.0);
    std::fs::write(installed.join("bd"), "bd").unwrap();
    assert!(package(&repo, &installed).is_err());
    assert!(
        installed.join("lookup.sh").exists(),
        "the installed workflow was emptied"
    );
    // a new folder, then the same folder holding that earlier build, are fine
    let build = repo.join("wfbuild");
    package(&repo, &build).unwrap();
    package(&repo, &build).unwrap();
    assert!(build.join("bd").is_file() && build.join(PLIST).is_file());
}

#[test]
fn package_reports_an_output_folder_it_cannot_clear() {
    let t = Tmp::new();
    let repo = make_repo(&t.0, "new");
    let file = t.0.join("file");
    std::fs::write(&file, "").unwrap();
    let error = package(&repo, &file.join("out")).unwrap_err();
    assert!(error.to_string().starts_with("emptying "), "{error}");
}

#[test]
fn package_refuses_dotdot_after_a_missing_folder() {
    let t = Tmp::new();
    let repo = make_repo(&t.0, "new");
    let script = std::fs::read(repo.join("lookup.sh")).unwrap();
    let unrelated = t.0.join("documents");
    std::fs::create_dir_all(&unrelated).unwrap();
    std::fs::write(unrelated.join("thesis.docx"), "years of work").unwrap();
    // each names an existing folder once the missing one has been created
    for out in [repo.join("missing/.."), t.0.join("missing/../documents")] {
        // a second run would find the marker the first one left and empty the folder
        for _ in 0..2 {
            let error = package(&repo, &out).unwrap_err().to_string();
            assert!(error.starts_with("refusing to package into "), "{error}");
        }
    }
    // an unset variable in a script: every file would be written into the current folder
    let error = package(&repo, Path::new("")).unwrap_err().to_string();
    assert_eq!(error, "refusing to package into an empty path");
    assert_eq!(std::fs::read(repo.join("lookup.sh")).unwrap(), script);
    assert!(unrelated.join("thesis.docx").exists());
    assert!(!unrelated.join(".bd-package").exists());
    assert!(!repo.join("missing").exists() && !t.0.join("missing").exists());
    // `..` after folders that exist, and missing folders without it, still work
    package(&repo, &unrelated.join("../new/build")).unwrap();
    assert!(t.0.join("new/build/bd").is_file());
}

#[test]
fn package_does_not_empty_a_folder_that_appeared_after_the_check() {
    let t = Tmp::new();
    let repo = make_repo(&t.0, "new");
    let out = t.0.join("new/build");
    let existed = check_package_out(&repo, &out).unwrap();
    assert!(!existed);
    // another process gets there before the build does
    std::fs::create_dir_all(&out).unwrap();
    std::fs::write(out.join("thesis.docx"), "years of work").unwrap();
    let error = empty_out(&out, existed).unwrap_err().to_string();
    assert!(error.starts_with("creating "), "{error}");
    assert!(out.join("thesis.docx").exists());
    // the same for a `..` path, whose missing folder appeared before it was looked for
    std::fs::create_dir(t.0.join("missing")).unwrap();
    assert!(empty_out(&t.0.join("missing/../new/build"), false).is_err());
    assert!(out.join("thesis.docx").exists());
}

#[test]
fn package_rebuilds_a_build_named_through_its_own_dotdot() {
    let t = Tmp::new();
    let repo = make_repo(&t.0, "new");
    let out = t.0.join("build");
    package(&repo, &out).unwrap();
    for spelling in ["../build", "lookup.alfredui/.."] {
        package(&repo, &out.join(spelling)).unwrap();
        assert!(out.join("bd").is_file());
    }
}
