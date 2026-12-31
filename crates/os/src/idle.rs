//! Idle time (replaces `powerMonitor.getSystemIdleTime()` in computer-idle.ts).
//!
//! Uses the `user-idle` crate (IOKit on macOS, GetLastInputInfo on Windows), on X11 the screensaver extension and, on
//! Wayland, GNOME's idle monitor.
//! Not covered (need OS event loops, so they belong to the Tauri shell): `suspend`/`resume`/`shutdown` events,
//! `getSystemIdleState(...) === "locked"` (screen lock).
//!
//! A Wayland desktop without GNOME tells no idle time. [`presence_seconds`] then takes the last input in the app's
//! own windows ([`note_window_input`]), as computer-idle.ts did.

use std::sync::Mutex;
use std::time::{Duration, Instant};

static WINDOW_INPUT: Mutex<Option<Instant>> = Mutex::new(None);

#[derive(Debug, thiserror::Error)]
pub enum IdleError {
    #[error("idle time unavailable: {0}")]
    Unavailable(String),
}

pub fn idle_duration() -> Result<Duration, IdleError> {
    if crate::test_mode::on()
        && let Some(seconds) = crate::test_sink::idle_seconds()
    {
        return Ok(Duration::from_secs(seconds));
    }
    system_idle()
}

#[cfg(not(target_os = "linux"))]
fn system_idle() -> Result<Duration, IdleError> {
    crate_idle()
}

#[cfg(target_os = "linux")]
fn system_idle() -> Result<Duration, IdleError> {
    match linux_session(|name| std::env::var(name).ok()) {
        // XWayland counts only the input to its own windows, so its number is not used.
        LinuxSession::Wayland => mutter_idle(),
        LinuxSession::X11 => x11_idle(None),
        LinuxSession::None => Err(IdleError::Unavailable("no display".into())),
    }
}

#[cfg(not(target_os = "linux"))]
fn crate_idle() -> Result<Duration, IdleError> {
    user_idle::UserIdle::get_time()
        .map(|idle| idle.duration())
        .map_err(|error| IdleError::Unavailable(error.to_string()))
}

#[cfg(target_os = "linux")]
fn x11_idle(display: Option<&str>) -> Result<Duration, IdleError> {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::screensaver::ConnectionExt as _;
    fn said(error: impl std::fmt::Display) -> IdleError {
        IdleError::Unavailable(error.to_string())
    }
    let (connection, number) = x11rb::connect(display).map_err(said)?;
    let root = connection.setup().roots.get(number).ok_or_else(|| said("no screen"))?.root;
    let answer = connection.screensaver_query_info(root).map_err(said)?.reply().map_err(said)?;
    Ok(Duration::from_millis(u64::from(answer.ms_since_user_input)))
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Debug, PartialEq, Eq)]
enum LinuxSession {
    Wayland,
    X11,
    None,
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn linux_session(variable: impl Fn(&str) -> Option<String>) -> LinuxSession {
    let set = |name| variable(name).is_some_and(|value| !value.is_empty());
    if set("WAYLAND_DISPLAY") || variable("XDG_SESSION_TYPE").as_deref() == Some("wayland") {
        LinuxSession::Wayland
    } else if set("DISPLAY") {
        LinuxSession::X11
    } else {
        LinuxSession::None
    }
}

/// GNOME's idle monitor, asked with GLib's D-Bus tool.
#[cfg(target_os = "linux")]
fn mutter_idle() -> Result<Duration, IdleError> {
    let answer = std::process::Command::new("gdbus")
        .args(["call", "--session", "--timeout", "2", "--dest", "org.gnome.Mutter.IdleMonitor"])
        .args(["--object-path", "/org/gnome/Mutter/IdleMonitor/Core"])
        .args(["--method", "org.gnome.Mutter.IdleMonitor.GetIdletime"])
        // The AppImage's libraries are not for the system's tools.
        .env_remove("LD_LIBRARY_PATH")
        .output()
        .map_err(|error| IdleError::Unavailable(error.to_string()))?;
    mutter_answer(&String::from_utf8_lossy(&answer.stdout)).ok_or_else(|| IdleError::Unavailable("no GNOME idle monitor".into()))
}

/// `(uint64 1234,)`: milliseconds.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn mutter_answer(text: &str) -> Option<Duration> {
    text.trim().strip_prefix("(uint64 ")?.strip_suffix(",)")?.parse().ok().map(Duration::from_millis)
}

/// The user pressed a key or moved the pointer in a window of the app.
pub fn note_window_input() {
    if let Ok(mut last) = WINDOW_INPUT.lock() {
        *last = Some(Instant::now());
    }
}

/// How long the user has not used the computer, for the choice to alert the phone: the system's idle time, or else
/// the time since the last input in the app. An error when nothing is known (then the alert goes out).
pub fn presence_seconds() -> Result<u64, IdleError> {
    idle_seconds().or_else(|error| {
        let last = WINDOW_INPUT.lock().ok().and_then(|last| *last);
        last.map(|at| at.elapsed().as_secs()).ok_or(error)
    })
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
    fn a_wayland_session_does_not_count_as_x11() {
        let session = |set: &'static [(&str, &str)]| linux_session(|name| set.iter().find(|(key, _)| *key == name).map(|(_, value)| (*value).into()));
        assert_eq!(session(&[("WAYLAND_DISPLAY", "wayland-0"), ("DISPLAY", ":0")]), LinuxSession::Wayland);
        assert_eq!(session(&[("XDG_SESSION_TYPE", "wayland")]), LinuxSession::Wayland);
        assert_eq!(session(&[("DISPLAY", ":0")]), LinuxSession::X11);
        assert_eq!(session(&[]), LinuxSession::None);
        assert_eq!(mutter_answer("(uint64 1500,)\n"), Some(Duration::from_millis(1500)));
        assert_eq!(mutter_answer(""), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_display_that_does_not_answer_gives_an_error() {
        assert!(x11_idle(Some(":9999")).is_err());
    }

    #[test]
    fn idle_reading_is_sane_when_available() {
        if let Ok(seconds) = idle_seconds() {
            assert!(seconds < 60 * 60 * 24 * 365);
        }
    }
}
