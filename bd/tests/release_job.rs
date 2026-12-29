//! The CI release job: a package is attested only when it is also published, so an attestation
//! never vouches for an unreleased build that carries a released version number.
#![cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

const WORKFLOW: &str = include_str!("../../.github/workflows/build.yml");

/// The steps of the `release` job, each as the text of its list item.
fn release_steps() -> Vec<String> {
    let (_, job) = WORKFLOW.split_once("\n  release:\n").expect("release job");
    let (_, steps) = job.split_once("\n    steps:\n").expect("steps");
    let mut all: Vec<String> = Vec::new();
    for line in steps.lines() {
        if line.starts_with("      - ") {
            all.push(String::new());
        }
        if let Some(step) = all.last_mut() {
            step.push_str(line);
            step.push('\n');
        }
    }
    all
}

fn position(steps: &[String], needle: &str) -> usize {
    let found = steps.iter().position(|s| s.contains(needle));
    found.unwrap_or_else(|| panic!("no release step has {needle:?}"))
}

#[test]
fn attests_only_what_it_publishes() {
    let steps = release_steps();
    let check = position(&steps, "id: check\n");
    for needle in ["uses: actions/attest@", "gh release create"] {
        let at = position(&steps, needle);
        assert!(check < at, "{needle} runs before the check");
        assert!(
            steps[at].contains("\n        if: steps.check.outputs.publish == 'true'\n"),
            "{needle} is not conditional on the check"
        );
    }
}

/// Runs the check step's script with a `gh` that finds what `exists` names: a release, a tag.
fn check(exists: &[&str]) -> String {
    let code = |what: &str| if exists.contains(&what) { "0" } else { "1" };
    let steps = release_steps();
    let step = &steps[position(&steps, "id: check\n")];
    let (_, run) = step.split_once("run: |\n").expect("run block");
    let script: String = run
        .lines()
        .map(|l| format!("{}\n", l.trim_start()))
        .collect();

    let dir = std::env::temp_dir().join(format!("bd-release-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let gh = dir.join("gh");
    std::fs::write(
        &gh,
        "#!/bin/sh\ncase $1 in release) exit $RELEASE_STATUS ;; api) exit $TAG_STATUS ;; esac\nexit 2\n",
    )
    .unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", dir.display(), std::env::var("PATH").unwrap());
    // captured, or CI would read the script's ::notice:: lines as its own
    let run = Command::new("bash")
        .args(["-c", &script])
        .env("PATH", path)
        .env("RELEASE_STATUS", code("release"))
        .env("TAG_STATUS", code("tag"))
        .env("VERSION", "1.2.3")
        .env("GH_REPO", "owner/repo")
        .env("GITHUB_OUTPUT", dir.join("output"))
        .output()
        .unwrap();
    assert!(run.status.success());
    let output = std::fs::read_to_string(dir.join("output")).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    output
}

#[test]
fn publishes_only_a_new_version() {
    assert_eq!(check(&[]), "publish=true\n");
    for exists in [&["release"][..], &["tag"], &["release", "tag"]] {
        assert_eq!(check(exists), "publish=false\n", "{exists:?}");
    }
}
