//! How soon a failed background job may be tried again.

use crate::store::{modified_within, write_atomic, DataDir, Job};
use std::path::PathBuf;

/// A failed upgrade is not retried for this long.
pub const MIGRATE_RETRY_SECS: u64 = 600;

/// Leave the marker of a failed job, which makes lookup back off and say why (best effort).
pub fn record_failure(data: &DataDir, job: Job, error: &anyhow::Error) {
    let why = error.to_string();
    if job == Job::Migrate {
        let _ = record_migrate_failure(data, &why);
        return;
    }
    let path = job.failed_path(data);
    // a marker another user left cannot be written, only replaced
    let _ = std::fs::write(&path, &why).or_else(|_| write_atomic(&path, &why));
}

/// Starts `migrate.failed`, naming the bd that wrote it: what one version could not convert says
/// nothing about another.
const FAILED_BY: &str = concat!("bd ", env!("CARGO_PKG_VERSION"), ": ");

/// Left, empty, when the reason cannot be written: a full disk may still take a new file, and its
/// name says which bd it was, which an empty `migrate.failed` (an older bd's too) does not.
const UNEXPLAINED: &str = concat!("migrate.failed.", env!("CARGO_PKG_VERSION"));

/// Record why a migration failed.
pub fn record_migrate_failure(data: &DataDir, why: &str) -> anyhow::Result<()> {
    // not write_atomic first: its temp file is never renamed into place on a full disk. It
    // replaces a marker another user left, which cannot be written
    let (path, text) = (Job::Migrate.failed_path(data), format!("{FAILED_BY}{why}"));
    let written = std::fs::write(&path, &text).or_else(|e| match e.kind() {
        // a full disk takes no temp file either; keep the one file it may have room for
        std::io::ErrorKind::StorageFull => Err(e.into()),
        _ => write_atomic(&path, &text),
    });
    if written.is_err() {
        // first free the file the failed write left: it may be the last one the disk had room for
        let _ = std::fs::remove_file(Job::Migrate.failed_path(data));
        std::fs::File::create(data.file(UNEXPLAINED))?;
    }
    written
}

/// Forget an earlier failure; a migration does so as it starts.
pub fn clear_migrate_failure(data: &DataDir) {
    let _ = std::fs::remove_file(Job::Migrate.failed_path(data));
    let _ = std::fs::remove_file(data.file(UNEXPLAINED));
}

/// Why a migration by this version failed, if it did so too recently to try again.
pub fn recent_migrate_failure(data: &DataDir) -> Option<String> {
    let recent = |path: &PathBuf| modified_within(path, MIGRATE_RETRY_SECS);
    let failed = Job::Migrate.failed_path(data);
    // bytes: a write cut short may end inside a character
    let text = std::fs::read(&failed).unwrap_or_default();
    if let Some(why) = String::from_utf8_lossy(&text).strip_prefix(FAILED_BY) {
        if recent(&failed) {
            return Some(why.trim().to_string());
        }
    }
    recent(&data.file(UNEXPLAINED))
        .then(|| "The reason could not be recorded (is the disk full?)".to_string())
}

/// Marker a migration leaves while it runs, holding how many runs before it never finished.
fn migrate_tried(data: &DataDir) -> PathBuf {
    data.file("migrate.tried")
}

fn migrate_attempts(data: &DataDir) -> Option<u32> {
    let text = std::fs::read_to_string(migrate_tried(data)).ok()?;
    Some(text.trim().parse().unwrap_or(0))
}

/// Record that a migration is starting; callers hold the migrate lock.
pub fn start_migration(data: &DataDir) -> anyhow::Result<()> {
    let attempts = migrate_attempts(data).map_or(0, |n| n.saturating_add(1));
    write_atomic(&migrate_tried(data), attempts.to_string())
}

/// Clear the marker of a migration that ran to its end, successfully or not.
pub fn end_migration(data: &DataDir) {
    let _ = std::fs::remove_file(migrate_tried(data));
}

/// True if a migration died before its end and it is too soon to start another.
pub fn migrate_crashed(data: &DataDir) -> bool {
    migrate_attempts(data)
        .is_some_and(|n| modified_within(&migrate_tried(data), retry_window_secs(n)))
        && !Job::Migrate.is_running(data)
}

/// Mark that dictionary `id`'s index was discarded and no migration has reached it since.
fn rebuild_wanted(data: &DataDir, id: &str) -> PathBuf {
    data.dict_dir(id).join("rebuild.wanted")
}

/// Record that the discarded index of `id` still needs a migration to reach it. Best effort.
pub fn want_rebuild(data: &DataDir, id: &str) {
    let _ = std::fs::write(rebuild_wanted(data, id), "");
}

/// Whether the mark is there. Only a migration clears it, so a spawn that is lost is tried again.
pub fn is_rebuild_wanted(data: &DataDir, id: &str) -> bool {
    rebuild_wanted(data, id).exists()
}

/// Clear the mark; callers hold the migrate lock.
pub fn clear_rebuild(data: &DataDir, id: &str) {
    let _ = std::fs::remove_file(rebuild_wanted(data, id));
}

/// Read the setup retry count if another attempt is due.
pub fn setup_attempt(data: &DataDir, have_dicts: bool) -> Option<u32> {
    let tried = data.file("setup.tried");
    let attempts = std::fs::read_to_string(&tried)
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0);
    (!modified_within(&tried, setup_window_secs(attempts, have_dicts))).then_some(attempts)
}

/// Seconds to wait before retrying setup after `attempts` failed retries: 60 s doubling, capped at 24 h.
pub fn retry_window_secs(attempts: u32) -> u64 {
    60u64
        .saturating_mul(1u64 << attempts.min(20))
        .min(24 * 3600)
}

/// Retry window for setup: backoff only for silent retries; with nothing imported the user is waiting, so 60 s.
pub fn setup_window_secs(attempts: u32, have_dicts: bool) -> u64 {
    if have_dicts {
        retry_window_secs(attempts)
    } else {
        retry_window_secs(0)
    }
}

/// The retry count to record when a setup retry starts.
pub fn next_attempts(attempts: u32, failed: bool) -> u32 {
    if failed {
        attempts.saturating_add(1)
    } else {
        attempts
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_doubles_and_caps_at_a_day() {
        assert_eq!(retry_window_secs(0), 60);
        assert_eq!(retry_window_secs(1), 120);
        assert_eq!(retry_window_secs(3), 480);
        assert_eq!(retry_window_secs(10), 61440);
        assert_eq!(retry_window_secs(11), 86400);
        assert_eq!(retry_window_secs(u32::MAX), 86400);
        // a user with nothing imported is retried every minute however often setup failed
        assert_eq!(setup_window_secs(10, false), 60);
        assert_eq!(setup_window_secs(10, true), 61440);
    }

    #[test]
    fn only_a_retry_after_failure_counts() {
        assert_eq!(next_attempts(0, false), 0);
        assert_eq!(next_attempts(0, true), 1);
        assert_eq!(next_attempts(u32::MAX, true), u32::MAX);
    }
}
