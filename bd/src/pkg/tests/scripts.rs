//! The workflow's shell scripts, run under bash with stand-in programs.
use super::*;
use std::os::unix::fs::PermissionsExt;

/// Run `bash` with `args` in `dir`; retried while another test's fork still holds a freshly
/// written program open.
fn run_bash(dir: &Path, args: &[&str]) -> std::process::Output {
    (0..100)
        .find_map(|_| {
            let path = std::env::var("PATH").unwrap_or_default();
            let out = std::process::Command::new("/bin/bash")
                .args(args)
                .current_dir(dir)
                .env("alfred_workflow_data", dir.join("data"))
                .env("PATH", format!("{}:{path}", dir.join("path").display()))
                .output()
                .unwrap();
            if String::from_utf8_lossy(&out.stderr).contains("Text file busy") {
                std::thread::sleep(std::time::Duration::from_millis(20));
                let _ = std::fs::remove_file(dir.join("calls"));
                return None;
            }
            Some(out)
        })
        .unwrap()
}

fn run_ui(dir: &Path, query: &[&str]) -> std::process::Output {
    let ui = dir.join("lookup.alfredui");
    std::fs::create_dir_all(&ui).unwrap();
    std::fs::write(
        ui.join("ui.sh"),
        include_str!("../../../../lookup.alfredui/ui.sh"),
    )
    .unwrap();
    let mut args = vec![
        "-c",
        "cd lookup.alfredui && exec /bin/bash ./ui.sh \"$@\"",
        "ui.sh",
    ];
    args.extend_from_slice(query);
    run_bash(dir, &args)
}

#[test]
fn the_ui_preview_starts_without_a_source() {
    let ui: serde_json::Value =
        serde_json::from_str(include_str!("../../../../lookup.alfredui/ui.json")).unwrap();
    let preview = ui["window"]["root"]["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|component| component["id"] == "preview")
        .unwrap();
    assert_eq!(preview["type"], "webkitview");
    assert!(preview.get("src").is_none());
}

#[test]
fn the_ui_runs_bd_after_setup_or_marker_failure_with_an_optional_query() {
    for (setup, query, expected) in [
        ("exit 1", vec!["retry"], "ui:2:<retry>"),
        ("exit 0", vec!["a b"], "ui:2:<a b>"),
        ("exit 0", vec![], "ui:2:<>"),
    ] {
        let t = Tmp::new();
        let bin = t.0.join("path");
        std::fs::create_dir(&bin).unwrap();
        write_program(&bin.join("xattr"), "exit 1");
        write_program(&bin.join("touch"), "exit 1");
        write_program(&t.0.join("setup.sh"), setup);
        write_program(&t.0.join("bd"), r#"printf '%s:%s:<%s>\n' "$1" "$#" "$2""#);
        let out = run_ui(&t.0, &query);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim_end(), expected);
        assert!(!t.0.join(".setup-ok").exists());
    }
}

#[test]
fn a_failed_backup_leaves_no_setup_marker_so_the_next_lookup_retries() {
    for (script, lookup) in [("ui.sh", "ui"), ("lookup.sh", "lookup")] {
        let t = Tmp::new();
        std::fs::create_dir(t.0.join("path")).unwrap();
        write_program(&t.0.join("path/xattr"), "exit 1");
        std::fs::write(t.0.join("setup.sh"), include_str!("../../../../setup.sh")).unwrap();
        std::fs::set_permissions(t.0.join("setup.sh"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        std::fs::write(t.0.join("lookup.sh"), include_str!("../../../../lookup.sh")).unwrap();
        write_program(
            &t.0.join("bd"),
            r#"[ "$1" != prepare-workflow ] || { [ ! -e fail ]; exit; }
echo "$1""#,
        );
        let run = || {
            let out = match script {
                "ui.sh" => run_ui(&t.0, &["word"]),
                _ => run_bash(&t.0, &["lookup.sh", "word"]),
            };
            assert!(out.status.success(), "{script}: {out:?}");
            assert_eq!(String::from_utf8_lossy(&out.stdout).trim_end(), lookup);
        };
        // left by a setup.sh that reported a failed backup as success
        std::fs::write(t.0.join(".setup-done"), "").unwrap();
        std::fs::write(t.0.join("fail"), "").unwrap();
        run();
        assert!(!t.0.join(".setup-ok").exists(), "{script}");
        std::fs::remove_file(t.0.join("fail")).unwrap();
        run();
        assert!(t.0.join(".setup-ok").exists(), "{script}");
    }
}

#[test]
fn a_missing_or_failing_ui_backend_prints_one_error_row_and_stops_the_pulse() {
    let t = Tmp::new();
    std::fs::write(t.0.join(".setup-ok"), "").unwrap();
    std::fs::write(t.0.join(".dequarantined"), "").unwrap();
    for fails in [false, true] {
        if fails {
            write_program(&t.0.join("bd"), "echo partial; exit 1");
        }
        let out = run_ui(&t.0, &["query"]);
        assert!(out.status.success());
        let action: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let rows = action["update"]["ids"]["results"]["data"]["src"]
            .as_array()
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0]["title.text"]
            .as_str()
            .is_some_and(|s| !s.is_empty()));
        assert_eq!(rows[0]["open"], "");
        assert_eq!(rows[0]["page"], "");
        assert!(action["update"]["ids"].get("preview").is_none());
        assert_eq!(action["pulse"], serde_json::json!({"interval": 0}));
    }
}

#[test]
fn the_ui_clears_quarantine_on_bd_even_with_an_existing_marker() {
    let t = Tmp::new();
    let bin = t.0.join("path");
    std::fs::create_dir(&bin).unwrap();
    std::fs::write(t.0.join(".setup-ok"), "").unwrap();
    std::fs::write(t.0.join(".dequarantined"), "").unwrap();
    std::fs::write(t.0.join("quarantine"), "").unwrap();
    write_program(
        &bin.join("xattr"),
        r#"
case "$1" in
  -p) [ "$2:$3" = "com.apple.quarantine:./bd" ] && [ -f quarantine ] ;;
  -dr) [ "$2:$3" = "com.apple.quarantine:." ] && rm quarantine ;;
esac"#,
    );
    write_program(&t.0.join("bd"), "test ! -e quarantine && echo ran");
    let out = run_ui(&t.0, &["query"]);
    assert!(out.status.success());
    assert_eq!(out.stdout, b"ran\n");
    assert!(!t.0.join("quarantine").exists());
}

#[test]
fn the_legacy_scripts_still_run_bd_without_a_marker_or_arguments() {
    let lookup = include_str!("../../../../lookup.sh");
    let search = include_str!("../../../../search.sh");
    for (script, setup, args, expected) in [
        (lookup, "exit 0", vec!["a b"], "<lookup><a b>"),
        (lookup, "exit 1", vec!["retry"], "<lookup><retry>"),
        (lookup, "exit 0", vec![], "<lookup><>"),
        (search, "exit 0", vec!["a b", "id"], "<search><id><a b>"),
        (search, "exit 0", vec!["a b"], "<search><><a b>"),
        (search, "exit 0", vec![], "<search><><>"),
    ] {
        let t = Tmp::new();
        let bin = t.0.join("path");
        std::fs::create_dir(&bin).unwrap();
        write_program(&bin.join("xattr"), "exit 1");
        write_program(&bin.join("touch"), "exit 1");
        write_program(&t.0.join("setup.sh"), setup);
        write_program(&t.0.join("bd"), r#"printf '<%s>' "$@""#);
        std::fs::write(t.0.join("legacy.sh"), script).unwrap();
        let out = run_bash(&t.0, &[&["legacy.sh"], args.as_slice()].concat());
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&out.stdout), expected);
        assert!(!t.0.join(".setup-ok").exists());
    }
}

/// Run the script of object `uid` of the shipped plist `times` times, as Alfred would, in a
/// folder whose `bd` is `bd`. Returns what the last run printed and the calls made: `setup`,
/// or `bd` with its argument count and each argument.
fn run_script_times(uid: &str, arg: &str, bd: &str, times: usize) -> (String, String) {
    let t = Tmp::new();
    write_program(
        &t.0.join("setup.sh"),
        "echo setup >> calls\necho setup output",
    );
    let log = "printf 'bd %s' $# >> calls\nprintf ' [%s]' \"$@\" >> calls\necho >> calls";
    write_program(&t.0.join("bd"), &format!("{log}\n{bd}"));
    let wf = read(LATEST);
    let script = config(&wf, uid)["script"].as_string().unwrap().to_string();
    let mut out = Vec::new();
    for _ in 0..times {
        out = run_bash(&t.0, &["-c", &script, "bash", arg]).stdout;
    }
    (
        String::from_utf8(out).unwrap(),
        std::fs::read_to_string(t.0.join("calls")).unwrap_or_default(),
    )
}

fn run_script(uid: &str, arg: &str, bd: &str) -> (String, String) {
    run_script_times(uid, arg, bd, 1)
}

#[test]
fn the_import_and_reset_scripts_print_only_the_result_line() {
    let ok = "echo 'it worked'";
    let failed = "echo 'Import failed: why'; exit 1";
    let crashed = "exit 134";
    let import = "29F7F338-2B96-43C0-A429-19810757504C";
    assert_eq!(run_script(import, "/d", ok).0, "it worked");
    assert_eq!(run_script(import, "/d", failed).0, "Import failed: why");
    assert!(run_script(import, "/d", crashed)
        .0
        .starts_with("Import failed"));
    let reset = crate::graph::RESET_ACTION;
    let (shown, calls) = run_script(reset, "delete", ok);
    assert_eq!(shown, "it worked");
    assert!(calls.contains("[factory-reset]"), "{calls}");
    assert!(run_script(reset, "delete", crashed)
        .0
        .starts_with("Factory reset failed"));
    for other in ["cancel", ""] {
        assert_eq!(run_script(reset, other, ok), (String::new(), String::new()));
    }
}

#[test]
fn the_import_list_is_not_polluted_by_setup_output() {
    assert_eq!(
        run_script("C6850BD6-BCFE-456F-AF77-59A4F8F5D50A", "", "echo '{}'").0,
        "{}\n"
    );
}

#[test]
fn setup_never_calls_open_or_defaults() {
    let t = Tmp::new();
    std::fs::create_dir(t.0.join("path")).unwrap();
    write_program(&t.0.join("path/open"), "touch unexpected-open; exit 1");
    write_program(
        &t.0.join("path/defaults"),
        "touch unexpected-defaults; exit 1",
    );
    write_program(&t.0.join("path/xattr"), "exit 0");
    write_program(&t.0.join("bd"), "exit 0");
    std::fs::write(t.0.join("setup.sh"), include_str!("../../../../setup.sh")).unwrap();
    let out = run_bash(&t.0, &["setup.sh"]);
    assert!(out.status.success(), "{out:?}");
    assert!(!t.0.join("unexpected-open").exists());
    assert!(!t.0.join("unexpected-defaults").exists());
}

#[test]
fn the_shipped_workflow_holds_no_applescript() {
    assert!(!std::str::from_utf8(LATEST).unwrap().contains("osascript"));
}

#[test]
fn the_lookup_script_runs_bd_when_the_setup_marker_cannot_be_written() {
    let t = Tmp::new();
    std::fs::create_dir(t.0.join("path")).unwrap();
    write_program(&t.0.join("path/touch"), "exit 1");
    write_program(&t.0.join("setup.sh"), "exit 0");
    write_program(&t.0.join("bd"), "echo ran");
    std::fs::write(t.0.join("lookup.sh"), include_str!("../../../../lookup.sh")).unwrap();
    let out = run_bash(&t.0, &["lookup.sh", "word"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"ran\n");
}
