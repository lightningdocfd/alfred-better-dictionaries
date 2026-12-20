//! How soon a failed background job may be tried again.

use crate::store::{modified_within, DataDir};

/// A failed upgrade is not retried for this long.
pub const MIGRATE_RETRY_SECS: u64 = 600;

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
