//! Workflow notices as desktop notifications (`forwardWorkflowNotice` of `src/main/renderer-forwarders.ts`).
//!
//! The workflows service (`codebot_core::channels::workflows::shared`) publishes `("notice", [WorkflowNotice])` when a
//! step waits for approval or a workflow has a new result. As in Electron: nothing when desktop notifications are off;
//! the title is the workflow's title; the body is the redacted text (at most 200 characters, the last one `…`) when
//! message previews are on, else the fallback text of the kind; the default sound plays.
//!
//! A click opens the workflow (`notifications:workflow-opened-event`) on Linux; macOS and Windows show the
//! notification but `codebot_os::notify::show_with_click` has no click source there yet (see `shell-features.md`).

use std::sync::Arc;

use serde_json::Value;
use tauri::{AppHandle, Manager};

use crate::prefs::NotificationPreference;

/// `WORKFLOW_NOTICE_LENGTH`.
pub const NOTICE_LENGTH: usize = 200;

/// The fallback bodies (`notification.workflowApproval`, `notification.workflowOutput` of
/// `packages/i18n/src/messages/en/notification.ts`).
pub mod text {
    pub const APPROVAL: &str = "A step waits for your approval.";
    pub const OUTPUT: &str = "A workflow has a new result.";
}

/// One notification to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shown {
    pub title: String,
    pub body: String,
    pub workflow_id: String,
}

/// The notification of a notice (`forwardWorkflowNotice` up to `new Notification`), or `None` when desktop
/// notifications are off or the notice is not one. `redact` is `redactText`.
pub fn notification(notice: &Value, preference: NotificationPreference, redact: impl Fn(&str) -> String) -> Option<Shown> {
    if !preference.desktop_notifications {
        return None;
    }
    let field = |name: &str| notice.get(name).and_then(Value::as_str);
    let (kind, workflow_id, title) = (field("kind")?, field("workflowId")?, field("workflowTitle")?);
    let preview = if preference.message_preview { redact(field("text").unwrap_or_default()).trim().to_owned() } else { String::new() };
    let fallback = if kind == "approval" { text::APPROVAL } else { text::OUTPUT };
    // JS string length and `slice` count UTF-16 units.
    let units: Vec<u16> = preview.encode_utf16().collect();
    let body = if units.len() > NOTICE_LENGTH {
        format!("{}…", String::from_utf16_lossy(&units[..NOTICE_LENGTH - 1]))
    } else if preview.is_empty() {
        fallback.to_owned()
    } else {
        preview
    };
    Some(Shown { title: title.to_owned(), body, workflow_id: workflow_id.to_owned() })
}

/// The notices of one `("notice", args)` event: `args` is `[WorkflowNotice]`.
fn notices<'a>(name: &str, args: &'a Value) -> impl Iterator<Item = &'a Value> {
    (name == "notice").then(|| args.as_array()).flatten().into_iter().flatten()
}

/// `workflows.on("notice", forwardWorkflowNotice)`: listens for the app's life. Nothing without the core's context
/// (no data folder).
pub fn start(app: &AppHandle) {
    let Some(core) = app.try_state::<Arc<crate::core::Core>>() else { return };
    let Some(context) = core.context() else { return };
    let workflows = codebot_core::channels::workflows::shared(context);
    let handle = app.clone();
    workflows
        .notices()
        .subscribe(move |name, args| {
            for notice in notices(name, args) {
                let (handle, notice) = (handle.clone(), notice.clone());
                tauri::async_runtime::spawn(async move { show(&handle, &notice).await });
            }
        })
        .keep();
}

async fn show(app: &AppHandle, notice: &Value) {
    let Some(routes) = app.try_state::<Arc<crate::routes::Routes>>() else { return };
    let preference = routes.notification_preference().await;
    let Some(shown) = notification(notice, preference, codebot_runtime::redaction::redact_text) else { return };
    let request = codebot_os::notify::NotificationRequest { title: shown.title.clone(), body: shown.body.clone(), silent: false };
    // The click opens the workflow (`notifications:workflow-opened-event`) where the platform reports clicks.
    let handle = app.clone();
    let workflow_id = shown.workflow_id;
    let result = tauri::async_runtime::spawn_blocking(move || {
        let opens = super::notifications::workflow_opened_payload(&workflow_id);
        codebot_os::notify::show_with_click_opening(&request, Some(&opens), move || {
            super::notifications::emit_workflow_opened(&handle, &workflow_id);
        })
    })
    .await;
    if let Ok(Err(error)) = result {
        tracing::warn!(%error, "a workflow notification could not be shown");
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const ON: NotificationPreference = NotificationPreference { desktop_notifications: true, message_preview: true };

    fn plain(text: &str) -> String {
        text.to_owned()
    }

    fn notice(kind: &str, text: &str) -> Value {
        json!({ "kind": kind, "workflowId": "w1", "workflowTitle": "Morning report", "text": text })
    }

    #[test]
    fn the_texts_are_the_catalog_texts() {
        let catalog = include_str!("../../../../packages/i18n/src/messages/en/notification.ts");
        assert!(catalog.contains(&format!("\"notification.workflowApproval\": \"{}\"", text::APPROVAL)));
        assert!(catalog.contains(&format!("\"notification.workflowOutput\": \"{}\"", text::OUTPUT)));
        let forwarders = include_str!("../../../../src/main/renderer-forwarders.ts");
        assert!(forwarders.contains(&format!("const WORKFLOW_NOTICE_LENGTH = {NOTICE_LENGTH};")));
    }

    #[test]
    fn the_title_is_the_workflow_and_the_body_the_redacted_text() {
        let shown = notification(&notice("output", "  the key is sk-1 \n"), ON, |text| text.replace("sk-1", "[redacted]"));
        assert_eq!(
            shown,
            Some(Shown { title: "Morning report".into(), body: "the key is [redacted]".into(), workflow_id: "w1".into() })
        );
    }

    #[test]
    fn without_a_preview_or_a_text_the_kind_says_it() {
        let off = NotificationPreference { message_preview: false, ..ON };
        assert_eq!(notification(&notice("approval", "secret"), off, plain).unwrap().body, text::APPROVAL);
        assert_eq!(notification(&notice("output", "  "), ON, plain).unwrap().body, text::OUTPUT);
        assert_eq!(notification(&notice("approval", ""), ON, plain).unwrap().body, text::APPROVAL);
    }

    #[test]
    fn long_texts_end_with_an_ellipsis_at_200_units() {
        let exact = "a".repeat(200);
        assert_eq!(notification(&notice("output", &exact), ON, plain).unwrap().body, exact);
        let long = notification(&notice("output", &"b".repeat(201)), ON, plain).unwrap().body;
        assert_eq!(long, format!("{}…", "b".repeat(199)));
        // An emoji is two UTF-16 units, as in JS.
        let wide = notification(&notice("output", &"😀".repeat(150)), ON, plain).unwrap().body;
        assert_eq!(wide.encode_utf16().count(), 200);
    }

    #[test]
    fn nothing_when_desktop_notifications_are_off_or_the_notice_is_broken() {
        let off = NotificationPreference { desktop_notifications: false, ..ON };
        assert_eq!(notification(&notice("output", "x"), off, plain), None);
        assert_eq!(notification(&json!({ "kind": "output" }), ON, plain), None);
    }

    #[test]
    fn only_notice_events_count() {
        let args = json!([notice("output", "x")]);
        assert_eq!(notices("notice", &args).count(), 1);
        assert_eq!(notices("other", &args).count(), 0);
        assert_eq!(notices("notice", &json!({})).count(), 0);
    }

    #[test]
    fn a_click_routes_the_notices_workflow_to_the_workflow_event() {
        let shown = notification(&notice("output", "x"), ON, plain).unwrap();
        assert_eq!(
            super::super::notifications::workflow_opened_payload(&shown.workflow_id),
            json!({ "serverId": "local", "workflowId": "w1" })
        );
        let source = include_str!("workflow_notices.rs");
        assert!(source.contains("emit_workflow_opened(&handle, &workflow_id)"));
    }
}
