//! What GitHub runs, and when.

// one exact line: a rewording fails loudly, and the message shows what is expected
const GATE: &str = "if: github.event_name != 'push' || github.ref == format('refs/heads/{0}', github.event.repository.default_branch)";

/// The workflow without its comments and blank lines.
fn lines() -> Vec<&'static str> {
    include_str!("../../.github/workflows/build.yml")
        .lines()
        // no value this test reads holds a ` #`
        .map(|line| line.split(" #").next().unwrap_or(line).trim_end())
        .filter(|line| !line.is_empty() && !line.trim_start().starts_with('#'))
        .collect()
}

/// The lines indented under `header`.
fn block<'a>(lines: &'a [&'a str], header: &str) -> &'a [&'a str] {
    let indent = |line: &str| line.len() - line.trim_start().len();
    let start = lines.iter().position(|line| *line == header);
    let start = start.unwrap_or_else(|| panic!("build.yml has no `{header}`")) + 1;
    let len = lines[start..]
        .iter()
        .take_while(|line| indent(line) > indent(header))
        .count();
    &lines[start..start + len]
}

/// A trigger filter cannot name "the default branch", only a branch that may be renamed.
#[test]
fn ci_triggers_name_no_branch() {
    let lines = lines();
    let triggers = block(&lines, "on:");
    for trigger in ["  push:", "  pull_request:", "  workflow_dispatch:"] {
        assert!(
            triggers.contains(&trigger),
            "build.yml must run on {trigger}"
        );
    }
    // a `tags` or `paths` filter would skip pushes to the default branch too
    assert!(block(triggers, "  push:").is_empty(), "push is filtered");
    for line in triggers {
        assert!(
            !line.trim_start().starts_with("branches"),
            "a trigger names a branch: {line}"
        );
    }
}

/// A pull request branch in this repository is also a push. Running its jobs for
/// both asked for two sets of macOS runners.
#[test]
fn ci_runs_once_for_a_pull_request_branch() {
    let lines = lines();
    let jobs = block(&lines, "jobs:");
    let mut gated = 0;
    for job in jobs
        .iter()
        .filter(|line| line.starts_with("  ") && !line.starts_with("   "))
    {
        let keys = block(jobs, job);
        // a job that needs a skipped job is skipped too, unless its `if` overrides that
        if keys.iter().any(|key| key.starts_with("    needs:")) {
            let overrides = ["always()", "cancelled()", "failure()"];
            assert!(
                !keys.iter().any(|key| key.starts_with("    if:")
                    && overrides.iter().any(|status| key.contains(status))),
                "{job} would run although the jobs it needs were skipped"
            );
            continue;
        }
        assert!(
            keys.iter()
                .any(|key| key.strip_prefix("    ") == Some(GATE)),
            "{job} must skip pushes to other branches: {GATE}"
        );
        gated += 1;
    }
    assert!(gated > 0, "found no jobs in build.yml");
}
