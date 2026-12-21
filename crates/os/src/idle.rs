//! Idle time (replaces `powerMonitor.getSystemIdleTime()` in computer-idle.ts).
//!
//! Uses the `user-idle` crate (IOKit on macOS, GetLastInputInfo on Windows, X11 screensaver / mutter on Linux).
//! Not covered (need OS event loops, so they belong to the Tauri shell): `suspend`/`resume`/`shutdown` events,
//! `getSystemIdleState(...) === "locked"` (screen lock), and the Linux Wayland fallback that tracks the app's own
//! window input (computer-idle.ts) because Wayland exposes no global idle time.

use std::time::Duration;

#[derive(Debug, thiserror::Error)]
pub enum IdleError {
    #[error("idle time unavailable: {0}")]
    Unavailable(String),
}

pub fn idle_duration() -> Result<Duration, IdleError> {
    if crate::test_sink::test_mode()
        && let Some(seconds) = crate::test_sink::idle_seconds()
    {
        return Ok(Duration::from_secs(seconds));
    }
    user_idle::UserIdle::get_time()
        .map(|idle| idle.duration())
        .map_err(|error| IdleError::Unavailable(error.to_string()))
}

/// Whole seconds, like Electron's `getSystemIdleTime()`.
pub fn idle_seconds() -> Result<u64, IdleError> {
    idle_duration().map(|duration| duration.as_secs())
}

/// Port of `getSystemIdleState(threshold)` minus "locked": "idle" once idle >= threshold seconds, else "active".
pub fn idle_state(threshold_seconds: u64, idle_seconds: u64) -> &'static str {
    if idle_seconds >= threshold_seconds { "idle" } else { "active" }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_threshold() {
        assert_eq!(idle_state(60, 59), "active");
        assert_eq!(idle_state(60, 60), "idle");
    }

    #[test]
    fn idle_reading_is_sane_when_available() {
        if let Ok(seconds) = idle_seconds() {
            assert!(seconds < 60 * 60 * 24 * 365);
        }
    }
}
