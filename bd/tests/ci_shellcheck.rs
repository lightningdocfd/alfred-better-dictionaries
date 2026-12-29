//! CI's ShellCheck step lists its files by hand, so keep that list complete.

use std::fs;
use std::path::Path;
use std::process::Command;

#[test]
fn ci_shellchecks_every_shell_script() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let workflow = fs::read_to_string(root.join(".github/workflows/build.yml")).unwrap();
    let args: Vec<&str> = workflow
        .lines()
        .filter_map(|line| line.trim().strip_prefix("run: shellcheck "))
        .flat_map(str::split_whitespace)
        .map(|arg| arg.trim_start_matches("./"))
        .collect();
    let listed = Command::new("git")
        .args(["ls-files", "*.sh"])
        .current_dir(&root)
        .output()
        .unwrap();
    assert!(listed.status.success(), "git ls-files failed");
    let scripts = String::from_utf8(listed.stdout).unwrap();
    assert!(!scripts.is_empty(), "no shell scripts found");

    // `*.sh` is the only glob the step uses, and it stays in the top folder.
    let missed: Vec<&str> = scripts
        .lines()
        .filter(|script| {
            !args
                .iter()
                .any(|arg| arg == script || (*arg == "*.sh" && !script.contains('/')))
        })
        .collect();
    assert!(missed.is_empty(), "CI does not shellcheck {missed:?}");
}
