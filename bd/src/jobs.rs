//! Starting `bd setup` and `bd migrate` as detached background jobs.
use crate::store::{DataDir, Job};
use std::fs::OpenOptions;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};

/// Start `bd <job> <data_dir>` detached from this (short-lived) script-filter process.
/// Setup checks eligibility in the worker so a caller's lock probe cannot consume a retry.
pub fn spawn(data: &DataDir, job: Job) {
    if job == Job::Migrate && job.is_running(data) {
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let mut c = Command::new(exe);
    c.arg(job.command())
        .arg(data.path())
        .stdin(Stdio::null())
        .process_group(0);
    if job == Job::Setup {
        c.arg("--background");
    }
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(data.file("import.log"))
        .ok();
    match log.and_then(|l| l.try_clone().ok().map(|dup| (l, dup))) {
        Some((out, err)) => c.stdout(out).stderr(err),
        None => c.stdout(Stdio::null()).stderr(Stdio::null()),
    };
    // a failed spawn leaves nothing behind: the lock belongs to the child
    let _ = c.spawn();
}
