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

#[path = "commands/earlier.rs"]
mod earlier;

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

/// The reset action runs `prepare-workflow --no-orig` and then the reset; a backup left by an
/// older workflow must not make every reset refuse, nor take over the keyword of a dictionary
/// imported while it was still there.
#[test]
fn the_reset_action_upgrades_an_original_left_by_an_older_workflow() {
    let s = Sandbox::new();
    let data = s.path("Library/Application Support/Alfred/Workflow Data/mr.pennyworth.betterDicts");
    let dir = data.to_str().unwrap();
    let saved = s.path("wf/info.plist.orig");
    std::fs::write(&saved, include_str!("../testdata/info-0.11.0.plist")).unwrap();
    let bundle = s.dictionary("one", "apple");
    let out = s.bd(&["import", bundle.to_str().unwrap(), dir]);
    assert!(out.status.success(), "{out:?}");
    assert!(s.bd(&["prepare-workflow", "--no-orig"]).status.success());
    let out = s.bd(&["factory-reset", dir]);
    assert!(out.status.success(), "{out:?}");
    assert!(!data.join("imported.json").exists());
    let shipped = uids(Path::new(PLIST));
    assert_eq!(uids(&saved), shipped);
    assert_eq!(uids(&s.path("wf/info.plist")), shipped);
}

/// The ids of a workflow plist's objects and of everything its connections name.
fn uids(plist: &Path) -> std::collections::BTreeSet<String> {
    let root = plist::Value::from_file(plist).unwrap();
    let root = root.as_dictionary().unwrap();
    let uid = |v: &plist::Value, key| v.as_dictionary().unwrap()[key].as_string().unwrap().into();
    let mut all: std::collections::BTreeSet<String> = root["objects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| uid(o, "uid"))
        .collect();
    for (from, edges) in root["connections"].as_dictionary().unwrap() {
        all.insert(from.clone());
        let edges = edges.as_array().unwrap();
        all.extend(edges.iter().map(|e| uid(e, "destinationuid")));
    }
    all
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
    let data = s.path("Library/Application Support/Alfred/Workflow Data/mr.pennyworth.betterDicts");
    assert!(s.bd(&["prepare-workflow"]).status.success());
    let bundle = s.dictionary("one", "apple");
    let (bundle, dir) = (bundle.to_str().unwrap(), data.to_str().unwrap());
    assert!(s.bd(&["import", bundle, dir]).status.success());
    assert!(data.join("one/index.bin").exists());

    let refused = s.bd(&["factory-reset", s.path("data").to_str().unwrap()]);
    assert_eq!(refused.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&refused.stdout).starts_with("Factory reset failed: "));
    assert!(data.join("one/index.bin").exists());

    // a copy of Alfred's folder elsewhere, such as in a backup, is not Alfred's
    let copy = s.path("backup/Workflow Data/mr.pennyworth.betterDicts");
    std::fs::create_dir_all(&copy).unwrap();
    std::fs::write(copy.join("keep.txt"), "mine").unwrap();
    let refused = s.bd(&["factory-reset", copy.to_str().unwrap()]);
    assert_eq!(refused.status.code(), Some(1));
    assert!(copy.join("keep.txt").exists());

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

#[cfg(unix)]
#[test]
fn an_argument_that_is_not_utf8_does_not_panic() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let sandbox = Sandbox::new();
    let run = |args: &[&[u8]]| {
        Command::new(env!("CARGO_BIN_EXE_bd"))
            .args(args.iter().map(|a| OsStr::from_bytes(a)))
            .env("BD_WORKFLOW_DIR", sandbox.path("wf"))
            .env("alfred_workflow_data", sandbox.path("data"))
            .env("HOME", &sandbox.0)
            .env("dict_id", "")
            .output()
            .unwrap()
    };
    std::fs::write(sandbox.path("data/setup.tried"), "").unwrap();
    // the script filters still answer with JSON
    for args in [
        &[&b"lookup"[..], b"caf\xe9"][..],
        &[b"search", b"d\xe9", b"caf\xe9"],
        &[b"ui", b"caf\xe9"],
    ] {
        printed(&run(args));
    }
    // a path is passed on as given, and a failure is the notification's usual line
    let out = run(&[b"import", b"/nowhere\xe9.dictionary"]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(out.stdout.starts_with(b"Import failed: "), "{out:?}");
}

#[test]
fn a_killed_writers_temp_files_are_cleared_by_later_runs() {
    let s = Sandbox::new();
    // above any pid the system hands out, so no process has it
    let dead = |name: &str| s.path(&format!("{name}.999999999.tmp"));
    let live = s.path(&format!("data/imported.json.{}.tmp", std::process::id()));
    std::fs::create_dir_all(s.path("data/gone")).unwrap();
    // a dictionary that is never written again, as a killed first import leaves it
    let in_data = [
        dead("data/imported.json"),
        dead("data/gone/defs.pack"),
        s.path("data/gone/index.bin.new"),
    ];
    let in_workflow = [dead("wf/info.plist"), dead("wf/bd")];
    for path in in_data.iter().chain(&in_workflow).chain([&live]) {
        std::fs::write(path, "half").unwrap();
    }

    let writing = std::fs::File::create(s.path("data/gone.lock")).unwrap();
    writing.lock().unwrap();
    assert!(s.bd(&["prune"]).status.success());
    assert!(
        in_data[2].exists(),
        "a locked dictionary's build was removed"
    );
    drop(writing);
    assert!(s.bd(&["prune"]).status.success());
    for path in &in_data {
        assert!(!path.exists(), "prune left {}", path.display());
    }
    assert!(live.exists(), "a running writer's temp file was removed");

    for path in &in_data {
        std::fs::write(path, "half").unwrap();
    }
    let book = s.dictionary("a-book", "word");
    let out = s.bd(&["import", book.to_str().unwrap()]);
    assert!(out.status.success(), "{out:?}");
    for path in in_data.iter().chain(&in_workflow) {
        assert!(!path.exists(), "import left {}", path.display());
    }
    assert!(live.exists(), "a running writer's temp file was removed");
}

#[test]
fn sweeping_takes_only_what_bd_left_behind() {
    let s = Sandbox::new();
    let book = s.dictionary("a-book", "word");
    let import = || s.bd(&["import", book.to_str().unwrap()]);
    assert!(import().status.success());
    std::fs::create_dir_all(s.path("data/gone")).unwrap();
    for dir in ["wf/lookup.alfredui.new", "wf/lookup.alfredui.old"] {
        std::fs::create_dir_all(s.path(dir)).unwrap();
        std::fs::write(s.path(dir).join("ui.sh"), "half").unwrap();
    }
    let me = std::process::id();
    // a user's own files, and a running lookup's sidecars, written without the dictionary lock
    let kept = [
        s.path("wf/notes.999999999.tmp"),
        s.path("data/notes.999999999.tmp"),
        s.path("data/gone/notes.999999999.tmp"),
        s.path(&format!("data/gone/index.bin.ok.{me}.tmp")),
        s.path(&format!("data/gone/defs.pack.damaged.{me}.tmp")),
    ];
    let left = [
        s.path("wf/info.plist.pre-1.0.999999999.tmp"),
        s.path("wf/dict-entry.css.pre-1.0-2.999999999.tmp"),
        s.path("wf/extra-pane-config.json.999999999.tmp"),
        s.path("data/gone/index.bin.ok.999999999.tmp"),
        s.path("data/gone/defs.pack.damaged.999999999.tmp"),
    ];
    for path in kept.iter().chain(&left) {
        std::fs::write(path, "half").unwrap();
    }

    assert!(s.bd(&["prune"]).status.success());
    let out = import();
    assert!(out.status.success(), "{out:?}");

    for path in &kept {
        assert!(path.exists(), "removed {}", path.display());
    }
    for path in &left {
        assert!(!path.exists(), "left {}", path.display());
    }
    assert!(!s.path("wf/lookup.alfredui.new").exists());
    assert!(s.path("wf/lookup.alfredui.old/ui.sh").exists());
}

/// A bundle with an empty identifier that calls itself "Book".
fn untitled_book(s: &Sandbox, folder: &str, word: &str) -> PathBuf {
    let bundle = s.dictionary(folder, word);
    let mut info = plist::Dictionary::new();
    info.insert("CFBundleIdentifier".into(), "".into());
    info.insert("CFBundleDisplayName".into(), "Book".into());
    plist::Value::Dictionary(info)
        .to_file_xml(bundle.join("Contents/Info.plist"))
        .unwrap();
    bundle
}

/// bd 0.9.0 gave a bundle whose identifier is empty the id `""`: its files lie in the data
/// folder itself, and its keyword searches `""`.
/// An install as 0.9.0 left it after importing such a bundle; returns the bundle.
fn empty_id_install(s: &Sandbox) -> PathBuf {
    let bundle = untitled_book(s, "Book", "apple");
    let dest = s.path("wf");
    // lay the import out as 0.9.0 did
    let out = s.bd(&["import", bundle.to_str().unwrap()]);
    assert!(out.status.success(), "{out:?}");
    let registry: Value =
        serde_json::from_slice(&std::fs::read(s.path("data/imported.json")).unwrap()).unwrap();
    let id = registry["items"][0]["arg"].as_str().unwrap().to_string();
    for f in ["defs.pack", "index.bin"] {
        std::fs::rename(
            s.path(&format!("data/{id}/{f}")),
            s.path(&format!("data/{f}")),
        )
        .unwrap();
    }
    std::fs::remove_dir_all(s.path(&format!("data/{id}"))).unwrap();
    std::fs::write(
        s.path("data/imported.json"),
        r#"{"items":[{"title":"Book","arg":""}]}"#,
    )
    .unwrap();
    let mut wf = plist::Value::from_file(PLIST).unwrap();
    let keyword: plist::Value = plist::from_bytes(
        br#"<plist version="1.0"><dict>
<key>type</key><string>alfred.workflow.input.scriptfilter</string>
<key>uid</key><string>OLD-SEARCH</string>
<key>version</key><integer>3</integer>
<key>config</key><dict>
<key>keyword</key><string>book</string>
<key>type</key><integer>0</integer>
<key>scriptargtype</key><integer>1</integer>
<key>scriptfile</key><string></string>
<key>script</key><string>open -g ./AlfredExtraPane.app

query="$1"

./search.sh "$query" ""</string>
</dict></dict></plist>"#,
    )
    .unwrap();
    let objects = wf.as_dictionary_mut().unwrap().get_mut("objects").unwrap();
    objects.as_array_mut().unwrap().push(keyword);
    wf.to_file_xml(dest.join("info.plist")).unwrap();
    bundle
}

#[test]
fn upgrade_keeps_a_dictionary_that_an_older_bd_stored_under_an_empty_id() {
    let s = Sandbox::new();
    let bundle = empty_id_install(&s);
    let bundle = bundle.to_str().unwrap();
    let dest = s.path("wf");

    let out = s.bd(&["upgrade", REPO, dest.to_str().unwrap()]);
    assert!(out.status.success(), "{out:?}");

    assert_eq!(titles(&s.json(&["search", "dict", "apple"])), ["apple"]);
    assert!(s.path("data/dict/index.bin").exists());
    assert!(!s.path("data/defs.pack").exists() && !s.path("data/index.bin").exists());
    // the keyword the user set now opens the shared interface on that dictionary
    let wf = std::fs::read_to_string(dest.join("info.plist")).unwrap();
    assert!(!wf.contains(r#"search.sh "$query""#));
    assert!(wf.contains("<string>book</string>"));
    assert!(wf.contains("<key>dict_id</key>"));
    // another bundle that only shares the title leaves it alone
    let other = untitled_book(&s, "Other", "pear");
    let out = s.bd(&["import", other.to_str().unwrap()]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(titles(&s.json(&["search", "dict", "apple"])), ["apple"]);
    // a re-import of the same bundle takes the entry over
    let out = s.bd(&["import", bundle]);
    assert!(out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("Re-imported Book"));
}

#[test]
fn an_upgrade_that_cannot_keep_that_dictionary_or_patch_the_workflow_changes_nothing() {
    let s = Sandbox::new();
    empty_id_install(&s);
    let dest = s.path("wf");
    let plist = std::fs::read(dest.join("info.plist")).unwrap();
    let upgrade = || s.bd(&["upgrade", REPO, dest.to_str().unwrap(), "--no-migrate"]);
    let unchanged = || {
        assert_eq!(std::fs::read(dest.join("info.plist")).unwrap(), plist);
        assert!(s.path("data/defs.pack").exists() && !dest.join("bd").exists());
    };
    // a file where the dictionary's folder goes
    std::fs::write(s.path("data/dict"), "").unwrap();
    assert!(!upgrade().status.success());
    unchanged();
    std::fs::remove_file(s.path("data/dict")).unwrap();
    std::fs::write(dest.join("info.plist.orig"), "not a plist").unwrap();
    assert!(!upgrade().status.success());
    unchanged();
    assert!(!s.path("data/dict").exists());
}
