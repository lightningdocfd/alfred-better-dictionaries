//! What GitHub runs, and when.

/// A pull request branch in this repository is also a push. An unfiltered `push`
/// ran CI twice for it, each run asking for its own macOS runners.
#[test]
fn ci_runs_once_for_a_pull_request_branch() {
    let workflow = include_str!("../../.github/workflows/build.yml");
    assert!(
        workflow.contains(
            "\non:\n  push:\n    branches: [main]\n  pull_request:\n  workflow_dispatch:\n\n"
        ),
        "build.yml must run on pushes to main only, pull requests and on demand"
    );
}
