//! The built `bd`, run as Alfred's scripts run it: what it prints, its exit status, and what a
//! flag changes on disk. The details of each subcommand are covered by the unit tests.
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const PLIST: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../info.plist");
const REPO: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/..");

/// A workflow folder and a data folder of its own, deleted when dropped.
struct Sandbox(PathBuf);

impl Sandbox {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("bd-commands-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("wf")).unwrap();
        std::fs::create_dir_all(root.join("data")).unwrap();
        std::fs::copy(PLIST, root.join("wf/info.plist")).unwrap();
        // a fresh attempt marker keeps a lookup from starting the background setup
        std::fs::write(root.join("data/setup.tried"), "").unwrap();
        Sandbox(root)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn bd(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_bd"))
            .args(args)
            .env("BD_WORKFLOW_DIR", self.path("wf"))
            .env("alfred_workflow_data", self.path("data"))
            .env("HOME", &self.0)
            .env_remove("dict_id")
            .output()
            .unwrap()
    }

    fn json(&self, args: &[&str]) -> Value {
        let out = self.bd(args);
        assert!(out.status.success(), "{args:?}: {out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_mistyped_command_fails_and_prints_only_an_error() {
    let out = Sandbox::new().bd(&["frobnicate"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).starts_with("error: usage: bd "));
}

#[test]
fn a_failed_action_prints_the_line_for_the_notification_and_fails() {
    let out = Sandbox::new().bd(&["import", "/nowhere.dictionary"]);
    assert_eq!(out.status.code(), Some(1));
    let line = String::from_utf8(out.stdout).unwrap();
    assert!(line.starts_with("Import failed: "), "{line}");
    assert_eq!(line.lines().count(), 1);
}

#[test]
fn lookup_and_search_print_a_row_when_nothing_is_imported() {
    let s = Sandbox::new();
    let row = |v: &Value| v["items"][0]["title"].as_str().unwrap().to_string();
    assert!(row(&s.json(&["lookup", "word"])).starts_with("Setting up"));
    assert_eq!(
        row(&s.json(&["search", "some-book", "word"])),
        "This dictionary is not imported"
    );
}

#[test]
fn ui_polls_only_while_something_is_still_running() {
    let s = Sandbox::new();
    // two books registered as set up, so no setup is due
    let books = ["com-apple-dictionary-NOAD", "com-apple-dictionary-OAWT"];
    let items: Vec<Value> = books
        .iter()
        .map(|id| serde_json::json!({"title": id, "arg": id}))
        .collect();
    let registry = serde_json::json!({ "items": items }).to_string();
    std::fs::write(s.path("data/imported.json"), registry).unwrap();
    std::fs::write(s.path("data/setup.done"), "").unwrap();
    let idle = s.json(&["ui", ""]);
    assert_eq!(idle["pulse"], serde_json::json!({"interval": 0}), "{idle}");
    let setup = std::fs::File::create(s.path("data/setup.lock")).unwrap();
    setup.lock().unwrap();
    assert_eq!(s.json(&["ui", ""])["pulse"]["interval"], 1);
}

#[test]
fn prepare_workflow_saves_the_original_unless_told_not_to() {
    let s = Sandbox::new();
    let saved = s.path("wf/info.plist.orig");
    assert!(s.bd(&["prepare-workflow", "--no-orig"]).status.success());
    assert!(!saved.exists());
    assert!(s.bd(&["prepare-workflow"]).status.success());
    assert_eq!(std::fs::read(saved).unwrap(), std::fs::read(PLIST).unwrap());
}

#[test]
fn upgrade_migrates_the_data_unless_told_not_to() {
    let s = Sandbox::new();
    let dest = s.path("wf");
    let dest = Path::to_str(&dest).unwrap();
    let migrated = |out: &Output| {
        assert!(out.status.success(), "{out:?}");
        String::from_utf8_lossy(&out.stdout).contains("Building the search index")
    };
    assert!(!migrated(&s.bd(&["upgrade", REPO, dest, "--no-migrate"])));
    assert!(migrated(&s.bd(&["upgrade", REPO, dest])));
}

/// Not on a Mac, where the sync folder comes from the user's own Alfred settings whatever `HOME`
/// is, so this would upgrade their real workflow.
#[cfg(not(target_os = "macos"))]
#[test]
fn upgrade_finds_the_installed_workflow_among_others() {
    let s = Sandbox::new();
    let workflows = s.path("Library/Application Support/Alfred/Alfred.alfredpreferences/workflows");
    for name in ["ours", "other"] {
        let dir = workflows.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let mut plist = std::fs::read_to_string(PLIST).unwrap();
        if name == "other" {
            plist = plist.replace("mr.pennyworth.betterDicts", "com.example.other");
        }
        std::fs::write(dir.join("info.plist"), plist).unwrap();
    }
    let out = s.bd(&["upgrade", REPO, "--no-migrate"]);
    assert!(out.status.success(), "{out:?}");
    assert!(workflows.join("ours/bd").exists());
    assert!(!workflows.join("other/bd").exists());
}
