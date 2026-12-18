//! The `AgentService` methods that the mailbox answers (`impl AgentService` in `crate::service` forwards to these):
//! - the attachment drafts of `agent-service.ts`: `prepareAttachments`, `prepareImportedAttachments`,
//!   `prepareVoiceRecording` and `discardDraftAttachment` (each error is the mailbox's cause, as `runCauseEffect`
//!   throws it), and the mailbox's `resolveAttachment` that the attachment channels use;
//! - the mailbox reads that `application-services.ts` gives the workflows, the routine flows and the routine results:
//!   `delivery` (`getDelivery`), `filePath` (`resolveAttachment`), `keepPicture` (`keepDraft`) and `runTurns`
//!   (`routineRunTurns`).
//!
//! Each runs on the agent thread, as the TypeScript calls run on the event loop.
use super::files::AttachmentData;
use super::{Io, KeptDraft};
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::sync::Arc;

const STOPPED: &str = "The agent service has stopped.";

async fn on_agent_thread<T, F, Fut>(host: &AgentHost, work: F) -> AgentResult<T>
where
    T: Send + 'static,
    F: FnOnce(Arc<AgentHost>) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = AgentResult<T>> + 'static,
{
    let host = host.arc().ok_or_else(|| AgentError::new(STOPPED))?;
    host.run(work).await?
}

/// One `AttachmentDataInput` (`{ name, mimeType, bytes }`, as the channel's `parseAttachmentData` gives it; `bytes` as
/// [`crate::lifecycle::inputs::byte_array`] reads a `Uint8Array` over the bridge).
fn attachment_data(value: &Value) -> AgentResult<AttachmentData> {
    let invalid = || AgentError::invalid("Invalid attachment data.");
    let name = value.get("name").and_then(Value::as_str).ok_or_else(invalid)?;
    let mime_type = value.get("mimeType").and_then(Value::as_str).ok_or_else(invalid)?;
    let bytes = value.get("bytes").and_then(crate::lifecycle::inputs::byte_array).ok_or_else(invalid)?;
    Ok(AttachmentData { name: name.to_string(), mime_type: mime_type.to_string(), bytes })
}

/// `prepareAttachments(paths)`: drafts of the files.
pub async fn prepare_attachments(host: &AgentHost, paths: Vec<String>) -> AgentResult<Vec<Value>> {
    on_agent_thread(host, move |host| async move { host.mailbox().prepare_attachments(paths, Io::Spawn).await }).await
}

/// `prepareImportedAttachments(paths, data)`: drafts of the files and of the data.
pub async fn prepare_imported_attachments(host: &AgentHost, paths: Vec<String>, data: Vec<Value>) -> AgentResult<Vec<Value>> {
    let data = data.iter().map(attachment_data).collect::<AgentResult<Vec<_>>>()?;
    on_agent_thread(host, move |host| async move {
        host.mailbox().prepare_imported_attachments(paths, data, false, Io::Spawn).await
    })
    .await
}

pub async fn prepare_uploaded_attachment(host: &AgentHost, file: AttachmentData) -> AgentResult<Vec<Value>> {
    on_agent_thread(host, move |host| async move {
        host.mailbox().prepare_imported_attachments(Vec::new(), vec![file], false, Io::Spawn).await
    })
    .await
}

/// `prepareVoiceRecording(audio)`: the draft of a voice recording (`voice.webm`, `audio/webm`).
pub async fn prepare_voice_recording(host: &AgentHost, audio: Vec<u8>) -> AgentResult<Vec<Value>> {
    let data = vec![AttachmentData { name: "voice.webm".into(), mime_type: "audio/webm".into(), bytes: audio }];
    on_agent_thread(host, move |host| async move {
        host.mailbox().prepare_imported_attachments(Vec::new(), data, true, Io::Spawn).await
    })
    .await
}

/// `discardDraftAttachment(id)`.
pub async fn discard_draft_attachment(host: &AgentHost, id: &str) -> AgentResult<()> {
    let id = id.to_string();
    on_agent_thread(host, move |host| async move { host.mailbox().discard_draft(&id, Io::Spawn).await }).await
}

/// `resolveAttachment(attachmentId)`: `{ path, mimeType, name }` of the file, or none.
pub async fn resolve_attachment(host: &AgentHost, attachment_id: &str) -> AgentResult<Option<Value>> {
    let id = attachment_id.to_string();
    on_agent_thread(host, move |host| async move {
        Ok(host.mailbox().resolve_attachment(&id, Io::Spawn).await?.map(|file| file.to_value()))
    })
    .await
}

/// The workflows' and routine flows' `delivery(deliveryId)`: `{ status, turnId, error }` of the delivery, or none.
pub async fn workflow_delivery(host: &AgentHost, delivery_id: &str) -> Option<Value> {
    let id = delivery_id.to_string();
    on_agent_thread(host, move |host| async move {
        let found = host.mailbox().with(|m| m.get_delivery(&id))?;
        // `{ status, turnId, error }`: a key the delivery does not have stays out (`undefined` in JSON).
        Ok(found.and_then(|context| context.get("delivery").cloned()).map(|delivery| {
            let picked: Map<String, Value> = ["status", "turnId", "error"]
                .into_iter()
                .filter_map(|key| delivery.get(key).map(|value| (key.to_string(), value.clone())))
                .collect();
            Value::Object(picked)
        }))
    })
    .await
    .ok()
    .flatten()
}

/// The workflows' `filePath(attachmentId)`: the path of the stored file, or none.
pub async fn workflow_attachment_path(host: &AgentHost, attachment_id: &str) -> Option<String> {
    let id = attachment_id.to_string();
    on_agent_thread(host, move |host| async move { Ok(host.mailbox().resolve_attachment(&id, Io::Spawn).await?.map(|file| file.path)) })
        .await
        .ok()
        .flatten()
}

/// The workflows' `keepPicture(draftId, types)`: the kept attachment's id, or `"missing"` / `"type"`. (Electron then
/// marks the storage usage out of date; the Tauri app has no storage usage cache yet.)
pub async fn keep_workflow_picture(host: &AgentHost, draft_id: &str, types: &[&str]) -> AgentResult<String> {
    let id = draft_id.to_string();
    let types: HashSet<String> = types.iter().map(|kind| (*kind).to_string()).collect();
    on_agent_thread(host, move |host| async move {
        Ok(match host.mailbox().keep_draft(&id, &types, Io::Spawn).await? {
            KeptDraft::Kept(kept) => kept.get("id").and_then(Value::as_str).unwrap_or_default().to_string(),
            KeptDraft::Missing => "missing".into(),
            KeptDraft::Type => "type".into(),
        })
    })
    .await
}

/// `mailbox.routineRunTurns(deliveryId)`: `{ turnIds, waiting }`, or none.
pub async fn routine_run_turns(host: &AgentHost, delivery_id: &str) -> AgentResult<Option<Value>> {
    let id = delivery_id.to_string();
    on_agent_thread(host, move |host| async move {
        Ok(host.mailbox().with(|m| m.routine_run_turns(&id)).map(|(turn_ids, waiting)| json!({ "turnIds": turn_ids, "waiting": waiting })))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::AgentHostConfig;
    use codebot_app_services::AppServices;
    use codebot_db::endpoints::MainDb;

    /// A 1x1 PNG.
    const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";

    fn picture() -> Value {
        json!({ "name": "pic.png", "mimeType": "image/png", "bytes": { "$bytes": PNG } })
    }

    #[tokio::test]
    async fn the_agent_service_drafts_keeps_and_finds_files_through_the_mailbox() {
        let folder = tempfile::tempdir().expect("temp folder");
        let services = AppServices::not_ready();
        let host = AgentHost::new(AgentHostConfig {
            user_data: folder.path().join("user-data"),
            home: folder.path().join("home"),
            app_version: "0.0.0".into(),
            db: Arc::new(MainDb::new(None)),
            services: services.clone(),
        });
        services.install_agents(host.clone());
        host.run(|host| async move { host.mailbox().initialize(Io::Spawn).await }).await.unwrap().unwrap();
        let agents = services.agents();

        let drafts = agents.prepare_imported_attachments(Vec::new(), vec![picture(), picture()]).await.unwrap();
        assert_eq!(drafts.len(), 2);
        let first = drafts[0]["id"].as_str().unwrap().to_string();
        let second = drafts[1]["id"].as_str().unwrap().to_string();
        let path = agents.workflow_attachment_path(&first).await.expect("the draft's file");
        assert!(std::path::Path::new(&path).is_file());
        let resolved = agents.resolve_attachment(&first).await.unwrap().expect("the draft");
        assert_eq!((resolved["path"].as_str(), resolved["name"].as_str()), (Some(path.as_str()), Some("pic.png")));
        assert_eq!(agents.resolve_attachment("no-such-file").await, Ok(None));

        assert_eq!(agents.keep_workflow_picture("no-such-draft", &["image/png"]).await.unwrap(), "missing");
        assert_eq!(agents.keep_workflow_picture(&first, &["image/jpeg"]).await.unwrap(), "type");
        let kept = agents.keep_workflow_picture(&first, &["image/png"]).await.unwrap();
        assert!(!kept.is_empty() && kept != first);
        assert!(agents.workflow_attachment_path(&kept).await.is_some());
        assert_eq!(agents.workflow_attachment_path(&first).await, None, "a kept draft is gone");

        agents.discard_draft_attachment(&second).await.unwrap();
        assert_eq!(agents.workflow_attachment_path(&second).await, None);
        agents.discard_draft_attachment(&second).await.unwrap();

        let voice = agents.prepare_voice_recording(vec![0x1a, 0x45, 0xdf, 0xa3]).await.unwrap();
        assert_eq!(voice.len(), 1);
        assert_eq!(voice[0]["name"], "voice.webm");

        let bad = agents.prepare_imported_attachments(Vec::new(), vec![json!({ "name": "a", "mimeType": "b" })]).await;
        assert_eq!(bad.unwrap_err().message, "Invalid attachment data.");
        assert_eq!(agents.workflow_delivery("no-such-delivery").await, None);
        assert_eq!(agents.routine_run_turns("no-such-delivery").await, Ok(None));
    }

    #[test]
    fn attachment_data_reads_the_bridge_bytes() {
        let data = attachment_data(&json!({ "name": "a.txt", "mimeType": "text/plain", "bytes": { "$bytes": "aGk=" } })).unwrap();
        assert_eq!((data.name.as_str(), data.mime_type.as_str(), data.bytes.as_slice()), ("a.txt", "text/plain", &b"hi"[..]));
        assert_eq!(attachment_data(&json!({ "name": "a", "mimeType": "b", "bytes": "x" })).unwrap_err().message, "Invalid attachment data.");
        assert!(attachment_data(&json!({ "name": "a.txt", "bytes": { "$bytes": "" } })).is_err());
    }
}
