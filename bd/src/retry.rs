//! How soon a failed background job may be tried again.

use crate::store::{modified_within, write_atomic, DataDir, Job};
use std::path::PathBuf;

/// A failed upgrade is not retried for this long.
pub const MIGRATE_RETRY_SECS: u64 = 600;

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
