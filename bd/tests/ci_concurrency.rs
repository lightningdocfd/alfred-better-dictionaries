//! Which CI runs and jobs wait for each other.

/// A group shared by runs on the default branch holds the next push until every job of the
/// last one ends, and keeps only the newest waiting run.
#[test]
fn default_branch_runs_neither_wait_for_nor_replace_each_other() {
    let workflow = include_str!("../../.github/workflows/build.yml");
    assert!(
        workflow.contains(
            "github.ref == format('refs/heads/{0}', github.event.repository.default_branch) \
             && github.run_id || github.ref }}\n"
        ),
        "each run on the default branch needs a concurrency group of its own"
    );
    for group in ["build-${{ github.ref }}", "release"] {
        let queued = format!("    concurrency:\n      group: {group}\n      queue: max\n");
        assert!(workflow.contains(&queued), "`{group}` jobs must queue");
    }
}

/// Runs the release check step's script with a stub `gh`, which filters made-up API answers with
/// `jq` as `gh --jq` would. No release or tag exists yet. This is run 7; `other` is the number
/// and status of another push run, `theirs` its version, `release` its Release job's status.
#[cfg(unix)]
fn publishes(other: (u32, &str), theirs: &str, release: Option<&str>) -> bool {
    use std::process::Command;

    let workflow = include_str!("../../.github/workflows/build.yml");
    let step = workflow.split("id: check\n").nth(1).unwrap();
    let script: String = step
        .split_once("run: |\n")
        .unwrap()
        .1
        .lines()
        .take_while(|line| !line.starts_with("      - "))
        .map(|line| format!("{}\n", line.trim_start()))
        .collect();
    let stub = r#"gh() {
        case "$*" in
            *actions/workflows*) echo "$RUNS" | jq -r "$4" ;;
            *actions/runs/11/jobs*) echo "$JOBS" | jq -r "$4" ;;
            *contents/info.plist?ref=abc123*) printf '<plist><dict><key>version</key><string>%s</string></dict></plist>' "$THEIRS" ;;
            *) return 1 ;;
        esac
    }
    "#;
    let (number, status) = other;
    let runs = format!(
        r#"{{"workflow_runs":[{{"id":11,"run_number":{number},"status":"{status}","head_sha":"abc123"}}]}}"#
    );
    let job = release.map_or(String::new(), |status| {
        format!(r#",{{"name":"Release","status":"{status}"}}"#)
    });
    let dir = std::env::temp_dir().join(format!("bd-ci-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(dir.join("dist")).unwrap();
    std::fs::write(dir.join("dist/x.alfredworkflow"), "package").unwrap();
    let out = Command::new("bash")
        .args(["-c", &format!("{stub}{script}")])
        .current_dir(&dir)
        .env("GITHUB_OUTPUT", dir.join("output"))
        .env("RUNS", runs)
        .env(
            "JOBS",
            format!(r#"{{"jobs":[{{"name":"Lint","status":"completed"}}{job}]}}"#),
        )
        .env("THEIRS", theirs)
        .env("VERSION", "1.2.0")
        .env("GH_REPO", "o/r")
        .env("GITHUB_REF_NAME", "main")
        .env("GITHUB_RUN_NUMBER", "7")
        .env("GITHUB_SHA", "def456")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let output = std::fs::read_to_string(dir.join("output")).unwrap_or_default();
    std::fs::remove_dir_all(&dir).unwrap();
    output.contains("publish=true")
}

#[cfg(unix)]
#[test]
fn a_later_push_leaves_the_release_to_an_earlier_one_still_to_release() {
    let earlier = (6, "in_progress");
    assert!(!publishes(earlier, "1.2.0", None));
    assert!(!publishes(earlier, "1.2.0", Some("queued")));
    assert!(publishes(earlier, "1.2.0", Some("completed")));
    assert!(publishes(earlier, "1.1.0", None));
    assert!(publishes((6, "completed"), "1.2.0", None));
    assert!(publishes((8, "in_progress"), "1.2.0", None));
}
