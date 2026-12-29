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
