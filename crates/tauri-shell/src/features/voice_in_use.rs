use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use tauri::{AppHandle, Manager};

const PROBE: &str = "document.documentElement.hasAttribute('data-voice-in-use')";
const ANSWER_LIMIT: Duration = Duration::from_secs(2);

async fn page_uses_voice(page: &tauri::Webview) -> bool {
    let (sender, receiver) = tokio::sync::oneshot::channel::<String>();
    let sender = Mutex::new(Some(sender));
    let asked = page.eval_with_callback(PROBE, move |answer| {
        if let Some(sender) = sender.lock().unwrap_or_else(PoisonError::into_inner).take() {
            let _ = sender.send(answer);
        }
    });
    asked.is_ok()
        && matches!(tokio::time::timeout(ANSWER_LIMIT, receiver).await, Ok(Ok(answer)) if answer.trim() == "true")
}

pub async fn held(app: &AppHandle) -> bool {
    for (label, page) in app.webviews() {
        let holds_voice =
            super::renderer_recovery::recovers(&label) || label.starts_with(crate::overlays::dock::LABEL_PREFIX);
        if holds_voice && page_uses_voice(&page).await {
            return true;
        }
    }
    false
}
