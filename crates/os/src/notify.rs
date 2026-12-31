//! Desktop notifications through `notify-rust`.
//!
//! What this covers: show a notification (title, body). What still needs the Tauri shell:
//! - click / close / failed callbacks and the retained-notification set (`showRetainedNotification` in
//!   desktop-notifications.ts): notify-rust only reports actions on Linux, and macOS clicks need the app bundle's
//!   UNUserNotificationCenter delegate (tauri-plugin-notification or the shell's own delegate).
//! - the macOS permission prompt (`requestNotificationPermission`): needs the signed bundle identifier.
//! - Windows toast attribution: the app's AUMID (that of the installed shortcut), set once by the shell with
//!   [`set_windows_app_id`]; without it, toasts show as Windows PowerShell.
//! - `Notification.isSupported()`: approximated here by "a notification daemon / platform backend is usable".
//!
//! The pure level filter (`desktopAgentEventLevel`) stays in TypeScript until the agent event types move to Rust.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct NotificationRequest {
    pub title: String,
    pub body: String,
    #[serde(default)]
    pub silent: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum NotifyError {
    #[error("notification failed: {0}")]
    Failed(String),
    #[error("notification title is empty")]
    EmptyTitle,
}

/// Settings deep link per platform, same table as `notificationSettingsUrl` in desktop-notifications.ts.
pub fn notification_settings_url(platform: &str) -> Option<&'static str> {
    match platform {
        "darwin" | "macos" => Some("x-apple.systempreferences:com.apple.Notifications-Settings.extension"),
        "win32" | "windows" => Some("ms-settings:notifications"),
        _ => None,
    }
}

/// The Windows AppUserModelID of the app's toasts (Electron `app.setAppUserModelId`).
static WINDOWS_APP_ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Sets the AppUserModelID that every Windows toast names (the shell calls it once, at its start). Only the first call
/// counts; false for a later one.
pub fn set_windows_app_id(app_id: &str) -> bool {
    WINDOWS_APP_ID.set(app_id.to_owned()).is_ok()
}

/// The AppUserModelID of the Windows toasts, when the shell has set it.
pub fn windows_app_id() -> Option<&'static str> {
    WINDOWS_APP_ID.get().map(String::as_str)
}

/// The macOS application that posts the notifications when the shell did not set one (no packaged app bundle).
#[cfg(target_os = "macos")]
const MACOS_FALLBACK_APPLICATION: &str = "com.apple.Finder";

/// Gives notify-rust an application before its first notification. Without one, its macOS backend runs the AppleScript
/// `get id of application "use_default"`. No such app exists, so macOS opens the window "Choose Application: Where is
/// use_default?". This is the backend's own fallback. An application that is already set stays: only the first call
/// counts.
#[cfg(target_os = "macos")]
fn ensure_macos_application() {
    let _ = notify_rust::set_application(MACOS_FALLBACK_APPLICATION);
}

pub fn listen_for_clicks(on_earlier_click: impl Fn(serde_json::Value) + Send + Sync + 'static) {
    crate::notify_click::on_earlier_click(Box::new(on_earlier_click));
    #[cfg(target_os = "macos")]
    if !crate::test_mode::on() && crate::notify_click::in_app_bundle(std::env::current_exe().ok().as_deref()) {
        crate::notify_click::macos::listen();
    }
}

pub fn permission() -> &'static str {
    #[cfg(target_os = "macos")]
    if crate::notify_click::in_app_bundle(std::env::current_exe().ok().as_deref()) {
        return crate::notify_click::macos::permission();
    }
    "unknown"
}

pub fn take_failure() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        crate::notify_click::macos::take_failure()
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

pub fn show(request: &NotificationRequest) -> Result<(), NotifyError> {
    if request.title.trim().is_empty() {
        return Err(NotifyError::EmptyTitle);
    }
    if crate::test_mode::on() {
        crate::test_sink::record_notification(&request.title, &request.body, request.silent, None);
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    if crate::notify_click::in_app_bundle(std::env::current_exe().ok().as_deref()) {
        return crate::notify_click::macos::show(&request.title, &request.body, request.silent, None, Box::new(|| {})).map_err(NotifyError::Failed);
    }
    let mut notification = notify_rust::Notification::new();
    notification.summary(&request.title).body(&request.body);
    #[cfg(target_os = "macos")]
    {
        ensure_macos_application();
        if !request.silent {
            notification.sound_name("default");
        }
    }
    #[cfg(windows)]
    if let Some(app_id) = windows_app_id() {
        notification.app_id(app_id);
    }
    notification.show().map(|_| ()).map_err(|error| NotifyError::Failed(error.to_string()))
}

/// Shows the notification and calls `on_click` once when the user clicks it (Electron's `Notification` `click`).
/// Linux: the notification server's default action, awaited on a thread. macOS: `UNUserNotificationCenter` and its
/// delegate (only in an app bundle; elsewhere the plain notification without a click). Windows: toast activation.
/// Returns whether the click can be reported.
pub fn show_with_click(request: &NotificationRequest, on_click: impl FnOnce() + Send + 'static) -> Result<bool, NotifyError> {
    show_with_click_opening(request, None, on_click)
}

pub fn show_with_click_opening(
    request: &NotificationRequest,
    opens: Option<&serde_json::Value>,
    on_click: impl FnOnce() + Send + 'static,
) -> Result<bool, NotifyError> {
    if request.title.trim().is_empty() {
        return Err(NotifyError::EmptyTitle);
    }
    if crate::test_mode::on() {
        crate::test_sink::record_notification(&request.title, &request.body, request.silent, opens);
        drop(on_click);
        return Ok(false);
    }
    #[cfg(target_os = "macos")]
    {
        if crate::notify_click::in_app_bundle(std::env::current_exe().ok().as_deref()) {
            crate::notify_click::macos::show(&request.title, &request.body, request.silent, opens, Box::new(on_click)).map_err(NotifyError::Failed)?;
            return Ok(true);
        }
        let _ = on_click;
        show(request).map(|()| false)
    }
    #[cfg(windows)]
    {
        let app_id = windows_app_id().unwrap_or(tauri_winrt_notification::Toast::POWERSHELL_APP_ID);
        crate::notify_click::windows::show(app_id, &request.title, &request.body, request.silent, Box::new(on_click)).map_err(NotifyError::Failed)?;
        Ok(true)
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let mut notification = notify_rust::Notification::new();
        notification.summary(&request.title).body(&request.body).action("default", "Open");
        let handle = notification.show().map_err(|error| NotifyError::Failed(error.to_string()))?;
        std::thread::spawn(move || {
            handle.wait_for_action(|action| {
                if action == "default" {
                    on_click();
                }
            });
        });
        Ok(true)
    }
}

/// True when this platform has a notification backend. On Linux it asks the daemon, elsewhere it is always true.
pub fn is_supported() -> bool {
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        notify_rust::get_server_information().is_ok()
    }
    #[cfg(not(all(unix, not(target_os = "macos"))))]
    {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_urls_match_ts_table() {
        assert_eq!(notification_settings_url("win32"), Some("ms-settings:notifications"));
        assert!(notification_settings_url("darwin").unwrap().starts_with("x-apple.systempreferences:"));
        assert_eq!(notification_settings_url("linux"), None);
    }

    #[test]
    fn the_windows_app_id_is_set_once() {
        assert!(set_windows_app_id("app.codebot.desktop"));
        assert!(!set_windows_app_id("other"));
        assert_eq!(windows_app_id(), Some("app.codebot.desktop"));
    }

    #[test]
    fn the_permission_is_not_known_outside_an_app_bundle() {
        assert_eq!(permission(), "unknown");
        assert_eq!(take_failure(), None);
    }

    #[test]
    fn empty_title_is_rejected_without_showing() {
        let request = NotificationRequest { title: "  ".into(), body: "b".into(), silent: true };
        assert!(matches!(show(&request), Err(NotifyError::EmptyTitle)));
    }
}
