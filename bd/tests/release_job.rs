//! The CI release job: a package is attested only after it is published, so an attestation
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
fn attests_after_publishing() {
    let steps = release_steps();
    let check = position(&steps, "id: check\n");
    let publish = position(&steps, "gh release create");
    let attest = position(&steps, "uses: actions/attest@");
    assert!(check < publish, "publishes before the check");
    assert!(publish < attest, "attests before publishing");
    // without a status function in `if`, a failed publish skips the attestation
    for (at, output) in [(publish, "publish"), (attest, "attest")] {
        let condition = format!("\n        if: steps.check.outputs.{output} == 'true'\n");
        assert!(steps[at].contains(&condition), "{output}: wrong condition");
    }
    assert!(!steps[publish].contains("continue-on-error"));
    // no `|| true`, `--draft` or the like: the step succeeds only once the release is public
    let command = r#"run: gh release create "$VERSION" dist/*.alfredworkflow dist/*.alfredworkflow.sha256 --title "$VERSION" --target "$GITHUB_SHA""#;
    assert!(steps[publish].lines().any(|l| l.trim_start() == command));
}

const PACKAGE: &[u8] = b"package";
/// `shasum -a 256` of `PACKAGE`, as the releases API writes an asset's digest.
const DIGEST: &str = "sha256:bc4a71180870f7945155fbb02f4b0a2e3faa2a62d6d31b7039013055ed19869a";

/// Runs the check step's script with a `gh` that finds what `exists` names: a release, a tag.
/// `published` is the asset digest of the published release, if there is one.
fn check(exists: &[&str], published: Option<&str>) -> String {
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
    std::fs::create_dir(dir.join("dist")).unwrap();
    std::fs::write(
        dir.join("dist/Better Dictionaries.arm64.alfredworkflow"),
        PACKAGE,
    )
    .unwrap();
    let gh = dir.join("gh");
    std::fs::write(
        &gh,
        r#"#!/bin/sh
case "$1 $2" in
"release view") exit $RELEASE_STATUS ;;
"api repos/owner/repo/git/ref/tags/1.2.3") exit $TAG_STATUS ;;
"api repos/owner/repo/releases/tags/1.2.3")
    [ "$3 $4" = "--jq .assets[].digest" ] && [ -n "$PUBLISHED" ] || exit 1
    echo "$PUBLISHED"
    exit 0 ;;
"api repos/owner/repo/actions/"*) exit 0 ;;
esac
exit 2
"#,
    )
    .unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", dir.display(), std::env::var("PATH").unwrap());
    // captured, or CI would read the script's ::notice:: lines as its own
    let run = Command::new("bash")
        .args(["-c", &script])
        .current_dir(&dir)
        .env("PUBLISHED", published.unwrap_or_default())
        .env("PATH", path)
        .env("RELEASE_STATUS", code("release"))
        .env("TAG_STATUS", code("tag"))
        .env("VERSION", "1.2.3")
        .env("GH_REPO", "owner/repo")
        .env("GITHUB_REF_NAME", "main")
        .env("GITHUB_RUN_NUMBER", "7")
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
    assert_eq!(check(&[], None), "publish=true\nattest=true\n");
    let other = format!("sha256:{}", "0".repeat(64));
    for exists in [&["release"][..], &["tag"], &["release", "tag"]] {
        for published in [None, Some(other.as_str())] {
            assert_eq!(
                check(exists, published),
                "publish=false\nattest=false\n",
                "{exists:?} {published:?}"
            );
        }
    }
}

#[test]
fn a_rerun_attests_the_build_it_already_published() {
    for exists in [&["release"][..], &["release", "tag"]] {
        assert_eq!(
            check(exists, Some(DIGEST)),
            "publish=false\nattest=true\n",
            "{exists:?}"
        );
    }
}
