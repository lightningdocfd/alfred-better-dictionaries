//! The built `bd`, run as Alfred's scripts run it: that each subcommand reaches its work with the
//! arguments it was given, what it prints and its exit status. The unit tests cover the work itself.
//! Not run here: `package` (CI's smoke test does), a successful `setup` (it needs Apple's
//! dictionaries) and `say-ipa` (it needs the network).
use flate2::{write::ZlibEncoder, Compression};
use serde_json::Value;
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const PLIST: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../info.plist");
const REPO: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/..");
/// Data folders written by earlier releases, and the dictionary they imported.
const RELEASES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/releases");

/// A workflow folder and a data folder of its own, deleted when dropped.
struct Sandbox(PathBuf);

impl Sandbox {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("bd-commands-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("wf")).unwrap();
        std::fs::create_dir_all(root.join("data")).unwrap();
        std::fs::copy(PLIST, root.join("wf/info.plist")).unwrap();
        Sandbox(root)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn bd(&self, args: &[&str]) -> Output {
        self.bd_for("", args)
    }

    /// Run `bd` with the `dict_id` a dictionary's own keyword sets.
    fn bd_for(&self, dict_id: &str, args: &[&str]) -> Output {
        // a fresh attempt marker keeps a lookup from starting the background setup
        std::fs::write(self.path("data/setup.tried"), "").unwrap();
        Command::new(env!("CARGO_BIN_EXE_bd"))
            .args(args)
            .env("BD_WORKFLOW_DIR", self.path("wf"))
            .env("alfred_workflow_data", self.path("data"))
            .env("HOME", &self.0)
            .env("dict_id", dict_id)
            .output()
            .unwrap()
    }

    fn json(&self, args: &[&str]) -> Value {
        printed(&self.bd(args))
    }

    /// A made-up dictionary with one entry, where macOS keeps the user's own.
    fn dictionary(&self, name: &str, word: &str) -> PathBuf {
        let bundle = self.path(&format!("Library/Dictionaries/{name}.dictionary"));
        let contents = bundle.join("Contents");
        std::fs::create_dir_all(&contents).unwrap();
        let mut info = plist::Dictionary::new();
        info.insert("CFBundleIdentifier".into(), name.into());
        info.insert("CFBundleDisplayName".into(), name.into());
        plist::Value::Dictionary(info)
            .to_file_xml(contents.join("Info.plist"))
            .unwrap();
        let entry = format!(r#"<d:entry d:title="{word}">of {name}</d:entry>"#);
        let mut zip = ZlibEncoder::new(Vec::new(), Compression::fast());
        zip.write_all(entry.as_bytes()).unwrap();
        let zip = zip.finish().unwrap();
        // a 0x44-byte header ending in the body's length, then one section
        let mut body = vec![0; 0x40];
        for n in [zip.len() + 16, zip.len() + 8, 0, entry.len()] {
            body.extend((n as i32).to_le_bytes());
        }
        body.extend(zip);
        std::fs::write(contents.join("Body.data"), body).unwrap();
        bundle
    }

    /// Data from before 0.10.0: a dictionary `old` holding `word`, as pages not yet indexed.
    fn old_pages(&self) -> PathBuf {
        let registry = r#"{"items":[{"title":"Old","arg":"old"}]}"#;
        std::fs::write(self.path("data/imported.json"), registry).unwrap();
        let html = self.path("data/old/html");
        std::fs::create_dir_all(&html).unwrap();
        let page = r#"<html><body><d:entry d:title="word">x</d:entry></body></html>"#;
        std::fs::write(html.join("a.html"), page).unwrap();
        html
    }
}

fn printed(out: &Output) -> Value {
    assert!(out.status.success(), "{out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}

/// The titles of a script filter's rows.
fn titles(v: &Value) -> Vec<&str> {
    let rows = v["items"].as_array().unwrap();
    rows.iter().map(|r| r["title"].as_str().unwrap()).collect()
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
    assert!(titles(&s.json(&["lookup", "word"]))[0].starts_with("Setting up"));
    assert_eq!(
        titles(&s.json(&["search", "some-book", "word"])),
        ["This dictionary is not imported"]
    );
}

#[test]
fn ui_polls_only_while_something_is_still_running() {
    let s = Sandbox::new();
    // a book of the user's own and a finished setup, so none is due
    let registry = r#"{"items":[{"title":"Book","arg":"a-book"}]}"#;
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
fn import_adds_a_dictionary_and_its_keyword_and_the_listing_drops_it() {
    let s = Sandbox::new();
    let (one, _two) = (s.dictionary("one", "apple"), s.dictionary("two", "pear"));
    let listed = |name: &str| titles(&s.json(&["list-unimported"])).contains(&name);
    assert!(listed("one") && listed("two"));
    let out = s.bd(&["import", one.to_str().unwrap()]);
    assert!(out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("Imported one: 1 entries"));
    // listed again if the workflow had not been given its keyword
    assert!(!listed("one") && listed("two"));
    assert_ne!(
        std::fs::read(s.path("wf/info.plist")).unwrap(),
        std::fs::read(PLIST).unwrap()
    );
}

#[test]
fn a_search_reaches_the_dictionary_it_names_and_ui_the_one_in_dict_id() {
    let s = Sandbox::new();
    for (name, word) in [("one", "apple"), ("two", "apricot")] {
        let bundle = s.dictionary(name, word);
        assert!(s.bd(&["import", bundle.to_str().unwrap()]).status.success());
    }
    assert_eq!(titles(&s.json(&["search", "one", "ap"])), ["apple"]);
    assert_eq!(titles(&s.json(&["search", "two", "ap"])), ["apricot"]);
    assert_eq!(titles(&s.json(&["lookup", "ap"])), ["apple", "apricot"]);
    let shown = |dict_id| {
        let out = printed(&s.bd_for(dict_id, &["ui", "ap"])).to_string();
        (out.contains("\"apple\""), out.contains("\"apricot\""))
    };
    assert_eq!(shown(""), (true, true));
    assert_eq!(shown("two"), (false, true));
}

#[test]
fn factory_reset_deletes_the_dictionaries_only_in_alfreds_own_folder() {
    let s = Sandbox::new();
    let data = s.path("Workflow Data/mr.pennyworth.betterDicts");
    assert!(s.bd(&["prepare-workflow"]).status.success());
    let bundle = s.dictionary("one", "apple");
    let (bundle, dir) = (bundle.to_str().unwrap(), data.to_str().unwrap());
    assert!(s.bd(&["import", bundle, dir]).status.success());
    assert!(data.join("one/index.bin").exists());

    let refused = s.bd(&["factory-reset", s.path("data").to_str().unwrap()]);
    assert_eq!(refused.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&refused.stdout).starts_with("Factory reset failed: "));
    assert!(data.join("one/index.bin").exists());

    let out = s.bd(&["factory-reset", dir]);
    assert!(out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("All imported dictionaries were"));
    assert!(!data.join("one").exists() && !data.join("imported.json").exists());
    assert_eq!(
        std::fs::read(s.path("wf/info.plist")).unwrap(),
        std::fs::read(PLIST).unwrap()
    );
}

#[test]
fn migrate_builds_the_index_and_keeps_the_old_pages_only_when_told_to() {
    for (args, kept) in [
        (&["migrate"][..], false),
        (&["migrate", "--keep-backup"], true),
    ] {
        let s = Sandbox::new();
        let html = s.old_pages();
        let out = s.bd(args);
        assert!(out.status.success(), "{out:?}");
        assert_eq!(html.exists(), kept, "{args:?}");
        assert_eq!(titles(&s.json(&["search", "old", "word"])), ["word"]);
    }
}

#[test]
fn upgrade_migrates_the_data_and_keeps_the_old_pages_as_told() {
    // the option, whether the index is built, whether the old pages stay
    for (option, built, kept) in [
        (None, true, false),
        (Some("--keep-backup"), true, true),
        (Some("--no-migrate"), false, true),
    ] {
        let s = Sandbox::new();
        let html = s.old_pages();
        let dest = s.path("wf");
        let mut args = vec!["upgrade", REPO, Path::to_str(&dest).unwrap()];
        args.extend(option);
        let out = s.bd(&args);
        assert!(out.status.success(), "{out:?}");
        assert!(dest.join("bd").exists());
        assert_eq!(s.path("data/old/index.bin").exists(), built, "{option:?}");
        assert_eq!(html.exists(), kept, "{option:?}");
        // kept for a migration that a lookup starts later, too
        assert_eq!(
            s.path("data/migrate.keep-backup").exists(),
            option == Some("--keep-backup")
        );
    }
}

#[test]
fn upgrade_changes_nothing_while_a_migration_is_running() {
    let s = Sandbox::new();
    let migration = std::fs::File::create(s.path("data/migrate.lock")).unwrap();
    migration.lock().unwrap();
    let dest = s.path("wf");
    let out = s.bd(&["upgrade", REPO, Path::to_str(&dest).unwrap()]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("already running"));
    assert!(!dest.join("bd").exists());
}

/// Not on a Mac, where it would import Apple's dictionaries.
#[cfg(not(target_os = "macos"))]
#[test]
fn setup_says_when_there_is_no_built_in_dictionary() {
    let s = Sandbox::new();
    let out = s.bd(&["setup"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("No built-in dictionary found"));
    assert!(s.path("data/setup.failed").exists());
}

/// Not on a Mac, where a sync folder set in the user's own Alfred is used whatever `HOME` is, so
/// this could upgrade their real workflow.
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

#[test]
fn a_keyword_search_has_old_pages_pruned_by_another_process() {
    let s = Sandbox::new();
    let page = s.path("data/cache/x/rev/a.html");
    std::fs::create_dir_all(page.parent().unwrap()).unwrap();
    let file = std::fs::File::create(&page).unwrap();
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(30 * 86400);
    file.set_modified(old).unwrap();
    s.json(&["search", "x", ""]);
    // the pruning process outlives the search
    for _ in 0..500 {
        if !page.exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(!page.exists());
}

/// Copy a release's data folder into the sandbox.
fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let to = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &to);
        } else {
            std::fs::copy(entry.path(), to).unwrap();
        }
    }
}

/// Wait for the upgrade a lookup started in the background: its results, then its lock.
fn wait_for_upgrade(s: &Sandbox, release: &str) {
    let done = (0..1000).any(|_| {
        std::thread::sleep(std::time::Duration::from_millis(10));
        titles(&s.json(&["lookup", "glimmerwick"])) == ["glimmerwick"]
            && std::fs::File::open(s.path("data/migrate.lock")).is_ok_and(|f| f.try_lock().is_ok())
    });
    let last = || s.json(&["lookup", "glimmerwick"]);
    assert!(done, "{release}: the upgrade did not finish: {}", last());
}

/// Data written by real earlier releases (see `testdata/releases/README.md`), not by this code.
#[test]
fn data_written_by_earlier_releases_is_searched_and_reimported() {
    const ID: &str = "com-example-betterdict-madeup";
    let bundle = format!("{RELEASES}/MadeUp.dictionary");
    let file = |s: &Sandbox, name: &str| std::fs::read(s.path("data").join(name)).unwrap();
    let (pack, index) = (format!("{ID}/defs.pack"), format!("{ID}/index.bin"));
    let fresh = Sandbox::new();
    assert!(fresh.bd(&["import", &bundle]).status.success());

    // whether the first lookup has to rebuild the index, and leaves the pack as a fresh one
    for (release, rebuilds, converts) in [
        ("0.9.0", true, true), // one gzip member per definition, BDIDX002, no `source`
        ("0.10.0", true, false), // a pack with no generation id, BDIDX005
        ("0.12.0", false, false), // BDIDX006 without a checksum trailer or a pack generation id
        ("0.12.1", false, false), // with both
    ] {
        let s = Sandbox::new();
        let old = Path::new(RELEASES).join(release);
        copy_tree(&old, &s.path("data"));
        let original = |name: &str| std::fs::read(old.join(name)).unwrap();

        if rebuilds {
            let first = s.json(&["lookup", "glimmerwick"]);
            assert!(
                titles(&first)[0].starts_with("Upgrading your"),
                "{release}: {first}"
            );
            wait_for_upgrade(&s, release);
        }
        // an exact title and an inflected form
        for (query, title, text) in [
            ("glimmerwick", "glimmerwick", "only shines on Tuesdays"),
            ("snorbitted", "snorbit", "fold a map"),
        ] {
            let out = s.json(&["lookup", query]);
            assert_eq!(titles(&out), [title], "{release}");
            let row = &out["items"][0];
            assert!(row["subtitle"].as_str().unwrap().contains(text), "{row}");
            let shown = row["arg"].as_str().unwrap();
            // not the page 0.9.0 left loose in `cache/<id>/`
            let pages = s.path("data/cache").join(ID);
            assert_ne!(Path::new(shown).parent(), Some(pages.as_path()), "{row}");
            let page = std::fs::read_to_string(shown).unwrap();
            assert!(page.contains(text), "{release}: {page}");
        }
        let expected = |converted: bool, name: &str| {
            if converted {
                file(&fresh, name)
            } else {
                original(name)
            }
        };
        assert_eq!(file(&s, &pack), expected(converts, &pack), "{release}");
        if converts || !rebuilds {
            assert_eq!(file(&s, &index), expected(converts, &index), "{release}");
        } else {
            assert_ne!(file(&s, &index), original(&index), "{release}");
        }

        // nothing is rebuilt a second time
        let inode = || {
            std::fs::metadata(s.path("data").join(&index))
                .unwrap()
                .ino()
        };
        let before = inode();
        let again = s.json(&["lookup", "glimmerwick"]);
        assert_eq!(titles(&again), ["glimmerwick"], "{release}: {again}");
        assert_eq!(inode(), before, "{release}");

        // the pack's generation id still vouches for it when its index has to be rebuilt
        if release == "0.12.1" {
            std::fs::remove_file(s.path("data").join(&index)).unwrap();
            let out = s.bd(&["migrate"]);
            assert!(out.status.success(), "{out:?}");
            assert!(s.path("data").join(&index).exists(), "{out:?}");
            assert_eq!(file(&s, &pack), original(&pack));
            assert!(!s.path("data").join(ID).join("defs.pack.damaged").exists());
            let out = s.json(&["lookup", "snorbitted"]);
            assert_eq!(titles(&out), ["snorbit"], "{out}");
            let subtitle = out["items"][0]["subtitle"].as_str().unwrap();
            assert!(subtitle.contains("fold a map"), "{out}");
        }

        let out = s.bd(&["import", &bundle]);
        assert!(out.status.success(), "{release}: {out:?}");
        for name in [&pack, &index, &"imported.json".to_string()] {
            assert_eq!(file(&s, name), file(&fresh, name), "{release}: {name}");
        }
    }
}
