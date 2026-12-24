//! `remote-control-question.ts`: the question to the person at this computer before another person controls it, and the
//! notification when the control starts.
use std::time::Duration;

use codebot_os::notify::NotificationRequest;
use tauri::AppHandle;
use tauri_plugin_dialog::MessageDialogKind;

use super::{lifecycle, text};
use crate::dialogs::MessageRequest;

/// `REMOTE_CONTROL_QUESTION_MS`; the text of the question names it.
const QUESTION_TIME: Duration = Duration::from_secs(30);
const DENY: usize = 0;
const ALLOW: usize = 1;

/// The first button is the one that the Return key presses, so a person who types does not allow it by accident.
fn question(name: &str) -> MessageRequest {
    MessageRequest {
        kind: MessageDialogKind::Warning,
        title: Some(text::REMOTE_QUESTION_TITLE.replace("{name}", name)),
        text: text::REMOTE_QUESTION_DETAIL.replace("{name}", name),
        buttons: vec![text::REMOTE_DENY.into(), text::REMOTE_ALLOW.into()],
        cancel_index: DENY,
    }
}

/// `createRemoteControlQuestion`: the main window comes to the front with the question. No answer in time refuses.
pub async fn ask(app: &AppHandle, name: &str) -> bool {
    let (shown, done) = tokio::sync::oneshot::channel();
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        lifecycle::reopen_main_window(&handle);
        let _ = shown.send(());
    });
    let _ = done.await;
    let request = question(name);
    let answer = crate::dialogs::message(app, &request);
    matches!(tokio::time::timeout(QUESTION_TIME, answer).await, Ok(Ok(ALLOW)))
}

fn started(name: &str) -> NotificationRequest {
    NotificationRequest { title: text::REMOTE_STARTED_TITLE.into(), body: text::REMOTE_STARTED_BODY.replace("{name}", name), silent: false }
}

/// `notifyRemoteControlStarted`.
pub fn announce(name: &str) {
    let request = started(name);
    tauri::async_runtime::spawn_blocking(move || {
        if let Err(error) = codebot_os::notify::show(&request) {
            tracing::warn!(%error, "the notification of the remote control could not be shown");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dialogs::response_index;
    use tauri_plugin_dialog::MessageDialogResult;

    #[test]
    fn only_a_click_on_allow_allows_the_control() {
        let request = question("Ada");
        assert_eq!(request.title.as_deref(), Some("Ada wants to control this computer"));
        assert!(request.text.starts_with("Ada will see your screen") && request.text.contains(&format!("{} seconds", QUESTION_TIME.as_secs())));
        assert_eq!(response_index(&request, &MessageDialogResult::Custom("Allow".into())), ALLOW);
        for refused in [MessageDialogResult::Custom("Deny".into()), MessageDialogResult::Cancel, MessageDialogResult::Ok] {
            assert_eq!(response_index(&request, &refused), DENY);
        }
        assert_eq!(started("Ada").body, "Ada controls this computer now.");
    }
}
