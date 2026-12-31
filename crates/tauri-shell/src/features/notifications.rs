//! The app's identity for desktop notifications (Electron's `Notification` belongs to the app).
//!
//! The core shows notifications in this process (`os:notify.show`, notify-rust; `routes.rs`: the test and welcome
//! notifications). On macOS notify-rust posts them for `com.apple.Finder` unless the application is set: then the
//! banner shows Finder's name and icon, and a click opens Finder. In a packaged app bundle the shell sets the app's
//! bundle identifier first, so the banner is the app's and a click brings the app forward, as in Electron.
//!
//! The click events (`emit_opened`, `emit_workflow_opened`; payloads tested) are ready; the producers call them from
//! their click (`codebot_os::notify` has no click callback on macOS and Windows yet).
//! Not here yet (no producer in the Tauri app): the notifications with a click target (`notifications:opened-event`
//! for agent replies, requests and threads; `notifications:workflow-opened-event` for routines; machine alerts that
//! show the main window) and the retained set (`showRetainedNotification`, 50). They come with the agent, workflow
//! and machine services: the click then runs `lifecycle::show_main_window` and sends the event to the main window.

/// `setApplication` for the notifications of this process (macOS, packaged app bundle only; once, before any
/// notification). Windows: `app.setAppUserModelId` (`WINDOWS_APP_USER_MODEL_ID`: the taskbar group, the toasts and the
/// login item's name).
pub fn setup(app: &tauri::AppHandle) {
    #[cfg(windows)]
    {
        let id = windows_app_user_model_id(super::packaged());
        set_app_user_model_id(id);
        // Each toast of the core names the same id (notify-rust shows a toast as Windows PowerShell without it).
        codebot_os::notify::set_windows_app_id(id);
    }
    #[cfg(target_os = "macos")]
    if super::packaged() && in_app_bundle(std::env::current_exe().ok().as_deref()) {
        let identifier = app.config().identifier.clone();
        if let Err(error) = notify_rust::set_application(&identifier) {
            tracing::warn!(%error, "the notifications keep the default application");
        }
    }
    let handle = app.clone();
    codebot_os::notify::listen_for_clicks(move |payload| {
        tauri::async_runtime::spawn(open_when_the_page_listens(handle.clone(), payload));
    });
}

const PAGE_POLL: std::time::Duration = std::time::Duration::from_millis(250);
const PAGE_LISTENS_WITHIN: std::time::Duration = std::time::Duration::from_secs(60);

async fn open_when_the_page_listens(app: tauri::AppHandle, payload: serde_json::Value) {
    let latest = tokio::time::Instant::now() + PAGE_LISTENS_WITHIN;
    while !super::main_page_listens(&app) && tokio::time::Instant::now() < latest {
        tokio::time::sleep(PAGE_POLL).await;
    }
    open(&app, channel_of(&payload), payload);
}

fn channel_of(payload: &serde_json::Value) -> &'static str {
    if payload.get("workflowId").is_some() { WORKFLOW_OPENED_CHANNEL } else { OPENED_CHANNEL }
}

/// `WINDOWS_APP_USER_MODEL_ID` of `src/main/index.ts`.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn windows_app_user_model_id(packaged: bool) -> &'static str {
    if packaged { "app.codebot.desktop" } else { "app.codebot.desktop.dev" }
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn set_app_user_model_id(id: &str) {
    use windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
    let wide: Vec<u16> = id.encode_utf16().chain(std::iter::once(0)).collect();
    if let Err(error) = unsafe { SetCurrentProcessExplicitAppUserModelID(windows::core::PCWSTR(wide.as_ptr())) } {
        tracing::warn!(%error, "the app user model id is not set");
    }
}

/// True when the executable is the one of an app bundle (`*.app/Contents/MacOS/<name>`).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn in_app_bundle(executable: Option<&std::path::Path>) -> bool {
    let Some(folder) = executable.and_then(std::path::Path::parent) else { return false };
    folder.ends_with("Contents/MacOS")
        && folder.parent().and_then(std::path::Path::parent).and_then(|bundle| bundle.extension()).is_some_and(|extension| extension == "app")
}

/// `IPC_ENDPOINTS.notifications.opened` / `.workflowOpened`.
pub const OPENED_CHANNEL: &str = "notifications:opened-event";
pub const WORKFLOW_OPENED_CHANNEL: &str = "notifications:workflow-opened-event";
/// `LOCAL_SERVER_ID` (`packages/contracts/src/ipc-team-host.ts`): the server of workflow notifications.
pub const LOCAL_SERVER_ID: &str = "local";

/// `NotificationOpenedEvent` as the click handlers of `renderer-forwarders.ts` build it: `threadId` is always there
/// (`null` for channel replies); `channelId` only when it is a non-empty text (`...(content.channelId ? {..} : {})`).
pub fn opened_payload(server_id: &str, agent_id: &str, thread_id: Option<&str>, channel_id: Option<&str>) -> serde_json::Value {
    let mut payload = serde_json::json!({ "serverId": server_id, "agentId": agent_id, "threadId": thread_id });
    if let Some(channel_id) = channel_id.filter(|id| !id.is_empty()) {
        payload["channelId"] = serde_json::Value::String(channel_id.to_owned());
    }
    payload
}

/// `WorkflowNotificationOpenedEvent` (the server is always the local one).
pub fn workflow_opened_payload(workflow_id: &str) -> serde_json::Value {
    serde_json::json!({ "serverId": LOCAL_SERVER_ID, "workflowId": workflow_id })
}

/// A click on a notification: not without a main window; the window comes forward (`showMainWindow`), then the
/// renderer hears the event (`sendToRenderer`). Returns false when there is no main window.
fn open(app: &tauri::AppHandle, channel: &str, payload: serde_json::Value) -> bool {
    use tauri::Manager;
    let Some(window) = app.get_webview_window(crate::shell::MAIN_LABEL) else { return false };
    super::lifecycle::show_main_window(app, &window);
    super::lifecycle::send_to_window(&window, channel, payload);
    true
}

/// The click of an agent reply, request or thread notification.
pub fn emit_opened(app: &tauri::AppHandle, payload: serde_json::Value) -> bool {
    open(app, OPENED_CHANNEL, payload)
}

/// Shows a notification whose click sends `notifications:opened-event` with `payload` (`opened_payload`): the one
/// call for the agent reply, request and thread producers. Blocking (run it with `spawn_blocking`). Returns whether
/// this platform reports the click.
pub fn show_opened(app: &tauri::AppHandle, request: &codebot_os::notify::NotificationRequest, payload: serde_json::Value) -> Result<bool, String> {
    let handle = app.clone();
    let opens = payload.clone();
    codebot_os::notify::show_with_click_opening(request, Some(&opens), move || {
        emit_opened(&handle, payload);
    })
    .map_err(|error| error.to_string())
}

/// The click of a workflow notification.
pub fn emit_workflow_opened(app: &tauri::AppHandle, workflow_id: &str) -> bool {
    open(app, WORKFLOW_OPENED_CHANNEL, workflow_opened_payload(workflow_id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn only_an_app_bundle_has_an_identity() {
        assert!(in_app_bundle(Some(Path::new("/Applications/OpenBot Code.app/Contents/MacOS/codebot-tauri-shell"))));
        assert!(!in_app_bundle(Some(Path::new("/Users/x/target/debug/codebot-tauri-shell"))));
        assert!(!in_app_bundle(Some(Path::new("/tmp/Contents/MacOS/codebot-tauri-shell"))));
        assert!(!in_app_bundle(None));
        let source = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../src/main/desktop-notifications.ts")).unwrap();
        assert!(source.contains("export const RETAINED_NOTIFICATION_LIMIT = 50;"));
        let index = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../src/main/index.ts")).unwrap();
        assert!(index.contains(&format!(
            "const WINDOWS_APP_USER_MODEL_ID = app.isPackaged ? \"{}\" : \"{}\";",
            windows_app_user_model_id(true),
            windows_app_user_model_id(false)
        )));
    }

    #[test]
    fn the_opened_payloads_are_the_electron_payloads() {
        use serde_json::json;
        // Request / thread click: `threadId` always, `channelId` only when set and not empty.
        assert_eq!(opened_payload("local", "a1", Some("t1"), None), json!({ "serverId": "local", "agentId": "a1", "threadId": "t1" }));
        assert_eq!(opened_payload("s", "a1", Some("t1"), Some("")), json!({ "serverId": "s", "agentId": "a1", "threadId": "t1" }));
        // Channel reply click: `threadId: null`, the channel.
        assert_eq!(
            opened_payload("s", "a1", None, Some("c1")),
            json!({ "serverId": "s", "agentId": "a1", "threadId": null, "channelId": "c1" })
        );
        assert_eq!(channel_of(&opened_payload("s", "a1", None, None)), OPENED_CHANNEL);
        assert_eq!(channel_of(&workflow_opened_payload("w1")), WORKFLOW_OPENED_CHANNEL);
        assert_eq!(workflow_opened_payload("w1"), json!({ "serverId": "local", "workflowId": "w1" }));
        assert_eq!(opened_payload("s", "a", None, None).as_object().unwrap().keys().collect::<Vec<_>>(), ["serverId", "agentId", "threadId"]);
    }

    #[test]
    fn the_channels_and_the_server_are_the_contract() {
        let endpoints = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../packages/contracts/src/ipc-endpoints.ts")).unwrap();
        assert!(endpoints.contains(&format!("\"{OPENED_CHANNEL}\"")));
        assert!(endpoints.contains(&format!("\"{WORKFLOW_OPENED_CHANNEL}\"")));
        let host = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../packages/contracts/src/ipc-team-host.ts")).unwrap();
        assert!(host.contains(&format!("LOCAL_SERVER_ID = \"{LOCAL_SERVER_ID}\"")));
    }
}
