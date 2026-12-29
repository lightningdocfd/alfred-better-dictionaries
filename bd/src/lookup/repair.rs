//! Background work a lookup starts, first-run setup and index repair, and what the user is told
//! while it runs or after it fails.
use super::rows::{message, message_rerun};
use super::Spawn;
use crate::migrate::failed_on;
use crate::retry::{migrate_crashed, setup_attempt, MIGRATE_RETRY_SECS};
use crate::store::{modified_within, DataDir, DictRef, Job};
use serde_json::{json, Value};

pub(super) const DAMAGED: (&str, &str) = (
    "A search index is damaged",
    "It is being rebuilt: run lookup again in a moment",
);

/// A job's status older than this is left over from an earlier run.
pub(super) const STATUS_FRESH_SECS: u64 = 60;

/// The last line a running job recorded, for the subtitle of the row that waits for it.
fn job_status(data: &DataDir) -> Option<String> {
    let file = data.file("progress.txt");
    if !modified_within(&file, STATUS_FRESH_SECS) {
        return None;
    }
    let text = std::fs::read_to_string(file).ok()?;
    let line = text.trim();
    (!line.is_empty()).then(|| line.to_string())
}

/// The status of a dictionary upgrade that is running now.
pub(super) fn upgrade_status(data: &DataDir) -> Option<String> {
    Job::Migrate
        .is_running(data)
        .then(|| job_status(data))
        .flatten()
}

/// While setup runs, or has just been (re)started, the message to show instead of results.
pub(super) fn first_run(data: &DataDir, dicts: &[DictRef], spawn: Spawn<'_>) -> Option<Value> {
    let setup_running = Job::Setup.is_running(data);
    let setting_up = || {
        let status = setup_running.then(|| job_status(data)).flatten();
        message_rerun(
            "Setting up the dictionary and thesaurus (first run)…",
            status
                .as_deref()
                .unwrap_or("This takes a few seconds; results appear automatically"),
            1,
        )
    };
    if setup_running && dicts.is_empty() {
        return Some(setting_up());
    }
    if setup_running || crate::setup::done(data, dicts.iter().map(|d| d.id.as_str())) {
        return None;
    }
    let failure = std::fs::read_to_string(Job::Setup.failed_path(data))
        .ok()
        .map(|t| t.trim().to_string());
    let due = setup_attempt(data, !dicts.is_empty()).is_some();
    if due {
        spawn(data, Job::Setup);
    }
    if !dicts.is_empty() {
        return None;
    }
    Some(match failure {
        Some(why) if !due => message("Couldn't set up the built-in dictionaries", &why),
        _ => setting_up(),
    })
}

/// What the user is told about the rebuild of broken indexes.
#[derive(Debug, PartialEq)]
pub(super) enum Repair {
    Running,
    Failed(String),
}

/// Whether the failure `why` is about all of `broken`. One it does not name among others it does,
/// such as an index discarded after the migration had passed it, is a new fault. A failure that
/// names no dictionary of `dicts` is about all of them.
fn covers(why: &str, dicts: &[DictRef], broken: &[DictRef]) -> bool {
    let named = |d: &DictRef| failed_on(why, &d.id);
    !dicts.iter().any(named) || broken.iter().all(named)
}

/// Start the upgrade of the `broken` indexes among `dicts`, unless it failed recently for them
/// (then say why, and retry later).
pub(super) fn start_repair(
    data: &DataDir,
    spawn: Spawn<'_>,
    dicts: &[DictRef],
    broken: &[DictRef],
) -> Repair {
    let failed = Job::Migrate.failed_path(data);
    match std::fs::read_to_string(&failed) {
        Ok(why)
            if modified_within(&failed, MIGRATE_RETRY_SECS)
                && covers(why.trim(), dicts, broken) =>
        {
            return Repair::Failed(why.trim().to_string());
        }
        _ => {}
    }
    if migrate_crashed(data) {
        return Repair::Failed("The upgrade stopped before it finished".to_string());
    }
    spawn(data, Job::Migrate);
    Repair::Running
}

/// Start the rebuild of an index just discarded as damaged, without the backoff: an earlier
/// failure or crash, maybe another dictionary's, says nothing about this new fault. A missing
/// index cannot be discarded again, so this cannot repeat until something rebuilds it.
pub(super) fn rebuild_discarded(data: &DataDir, spawn: Spawn<'_>) -> Repair {
    spawn(data, Job::Migrate);
    Repair::Running
}

/// Why indexes are being rebuilt: an older format or pack mismatch found on opening, or damage
/// found while searching.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Cause {
    Upgrade,
    Damage,
}

/// Add the rebuild notice to a result: its own screen when nothing else is shown, else a last row.
pub(super) fn attach_repair_notice(
    result: &mut Value,
    repair: Repair,
    cause: Cause,
    status: Option<String>,
) {
    let (title, subtitle) = match (&repair, cause) {
        (Repair::Running, Cause::Upgrade) => (
            "Upgrading your dictionaries (one time)…".to_string(),
            status.unwrap_or_else(|| "Other dictionaries search meanwhile".to_string()),
        ),
        (Repair::Running, Cause::Damage) => (DAMAGED.0.to_string(), DAMAGED.1.to_string()),
        (Repair::Failed(why), _) => (
            "Upgrading a dictionary failed".to_string(),
            format!(
                "{why}. Details are in import.log in the workflow data folder; if it keeps \
                 failing, re-import the dictionary with .dict-import"
            ),
        ),
    };
    let Some(items) = result["items"].as_array_mut() else {
        return;
    };
    let only_message = items.iter().all(|i| i["valid"] == false);
    items.push(json!({"title": title, "subtitle": subtitle, "valid": false}));
    if repair == Repair::Running && only_message {
        result["rerun"] = json!(2);
    }
}
