//! Agent replies as desktop notifications (`notifyAgentEvent` of `src/main/renderer-forwarders.ts`).
//!
//! The rules (when it fires, the text, the focus) are `codebot_agent_host::reply_notifications`; this module gives it
//! the app's side: the notification preference, whether a main or chat window has the focus (`appFocused`), and the
//! notification itself, whose click sends `notifications:opened-event` (`notifications::show_opened`, the click brings
//! the main window forward).
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use codebot_core::channels::agent::reply_notifications::{Ports, Preference, Reply};
use tauri::{AppHandle, Manager};

/// A main or chat window has the focus (`appFocused`).
pub(crate) fn app_focused(app: &AppHandle) -> bool {
    app.webview_windows()
        .into_iter()
        .any(|(label, window)| {
            crate::shell::is_app_window(&label)
                && !label.starts_with(crate::shell::REMOTE_WINDOW_PREFIX)
                && window.is_focused().unwrap_or(false)
        })
}

static NEXT: AtomicU64 = AtomicU64::new(1);

/// `new Notification({ title, body })` with the click of `notifications:opened-event` (none for a leftover reminder).
/// Gives the number of the notification.
fn show(app: &AppHandle, reply: Reply) -> u64 {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    if !reply.opens {
        let request = codebot_os::notify::NotificationRequest { title: reply.title, body: reply.body, silent: false };
        tauri::async_runtime::spawn_blocking(move || {
            if let Err(error) = codebot_os::notify::show(&request) {
                tracing::warn!(%error, "a notification could not be shown");
            }
        });
        return id;
    }
    let request = codebot_os::notify::NotificationRequest { title: reply.title.clone(), body: reply.body.clone(), silent: false };
    let (handle, payload) = (app.clone(), reply.opened_payload());
    tauri::async_runtime::spawn(async move {
        let result = tauri::async_runtime::spawn_blocking(move || super::notifications::show_opened(&handle, &request, payload)).await;
        if let Ok(Err(error)) = result {
            tracing::warn!(%error, "an agent reply notification could not be shown");
        }
    });
    id
}

/// The app language preference (`language-preference-store`): `"system"` when it cannot be read.
fn language(app: &AppHandle) -> String {
    let preferences = app.try_state::<Arc<crate::core::Core>>().and_then(|core| core.app_preferences());
    preferences
        .and_then(|preferences| preferences.language.get().ok())
        .and_then(|value| value.get("language").and_then(|language| language.as_str().map(str::to_owned)))
        .unwrap_or_else(|| "system".to_owned())
}

/// `forwardAgentEvent` -> `notifyAgentEvent` for the local server. Nothing without the core's context (no data folder).
pub fn start(app: &AppHandle) {
    let Some(core) = app.try_state::<Arc<crate::core::Core>>() else { return };
    let Some(context) = core.context() else { return };
    let (for_preference, for_focus, for_show, for_language) = (app.clone(), app.clone(), app.clone(), app.clone());
    let ports = Ports {
        preference: Arc::new(move || {
            let app = for_preference.clone();
            Box::pin(async move {
                let preference = match app.try_state::<Arc<crate::routes::Routes>>() {
                    Some(routes) => routes.notification_preference().await,
                    None => return Preference { desktop_notifications: false, message_preview: false },
                };
                Preference { desktop_notifications: preference.desktop_notifications, message_preview: preference.message_preview }
            })
        }),
        language: Arc::new(move || language(&for_language)),
        app_focused: Arc::new(move || app_focused(&for_focus)),
        // The OS keeps no handle of a shown notification: there is nothing to close (the retained set is bookkeeping).
        close: Arc::new(|_| {}),
        show: Arc::new(move |reply| show(&for_show, reply)),
    };
    let pipeline = codebot_core::channels::agent::watch_replies(context, ports);
    app.manage(pipeline);
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_click_goes_through_the_opened_event() {
        let source = include_str!("agent_replies.rs");
        assert!(source.contains("super::notifications::show_opened(&handle, &request, payload)"));
        assert!(source.contains("reply.opened_payload()"));
    }
}
