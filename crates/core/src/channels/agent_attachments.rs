//! `agentAttachments` (`IPC_ENDPOINTS.agentAttachments`), owner REV-BD. Electron: `src/main/ipc/attachment-handlers.ts`.
//! The checks, the uploads to other servers and the file previews are in `crate::agent_groups::attachments`; the
//! preview pages (`codebot-visual://preview/<uuid>`) in `crate::agent_groups::preview_pages`.
//!
//! Opening, showing and saving files go through the shell's effects (`ShellEffects::open_path`,
//! `show_item_in_folder`, `downloads_folder`); a file of another server is cached in `<user_data>/remote-*`.
//!
//! The event `agent:attachment-download` forwards the remote servers' `attachmentDownload` (`forwardAttachmentDownload`).
//! `agent:download-attachments` writes the zip archive of 3 to 10 attachments.
//!
//! How to add a channel: `crates/tauri-shell/tools/tauri-ipc.md`, "How to add a channel".
use super::{Context, Group};
use crate::agent_groups::attachments::AttachmentChannels;
use crate::agent_groups::preview_pages::FilePreviewPages;
use codebot_bridge::protocol::RpcError;
use codebot_bridge::server::{Call, Registry};
use std::sync::Arc;

const REQUESTS: &[&str] = &[
    "agent:import-attachment-data",
    "agent:choose-attachments",
    "agent:discard-draft-attachment",
    "agent:stop-attachment-download",
    "agent:list-workspace-directory",
    "agent:preview-shared-file",
    "agent:preview-workspace-file",
    "agent:release-file-preview",
    "agent:add-preview-page",
    "agent:open-attachment",
    "agent:open-shared-file",
    "agent:open-workspace-file",
    "agent:download-attachments",
];

/// The channels that take a server (`agentRequest` / `scopedHandler` in TypeScript).
const SCOPED: &[&str] = &[
    "agent:import-attachment-data",
    "agent:choose-attachments",
    "agent:discard-draft-attachment",
    "agent:stop-attachment-download",
    "agent:list-workspace-directory",
    "agent:preview-shared-file",
    "agent:preview-workspace-file",
    "agent:open-attachment",
    "agent:open-shared-file",
    "agent:open-workspace-file",
    "agent:download-attachments",
];

const EVENTS: &[&str] = &["agent:attachment-download"];

pub const GROUP: Group = Group { name: "agentAttachments", requests: REQUESTS, remote: SCOPED, events: EVENTS, register };

/// The file preview pages of this app: the shell's `codebot-visual` protocol serves them (`page`, `asset`).
pub fn preview_pages(context: &Context) -> Arc<FilePreviewPages> {
    context.shared(|_| FilePreviewPages::default())
}

fn attachment_channels(context: &Context) -> Arc<AttachmentChannels> {
    context.shared(|context| {
        AttachmentChannels::new(context.services.clone(), preview_pages(context)).with_user_data(context.user_data.clone())
    })
}

pub(super) fn register_attachments(registry: &mut Registry, context: &Context, requests: &[&'static str]) {
    let channels = attachment_channels(context);
    for method in requests {
        let channels = Arc::clone(&channels);
        registry.register(method, move |call: Call| {
            let channels = Arc::clone(&channels);
            async move {
                match channels.call(&call.method, &call.params).await {
                    Some(answer) => answer.map_err(RpcError::from),
                    None => Err(RpcError::internal(format!("{} is not an attachment channel.", call.method))),
                }
            }
        });
    }
}

/// `remoteServers.on(server_event, ...)`: sends the event's one argument to the windows as `event`
/// (`sendToRenderer(target, event, progress)` for every app window).
pub(super) fn forward_server_event(context: &Context, server_event: &'static str, event: &'static str) {
    let emitter = context.clone();
    context
        .services
        .server_events()
        .subscribe(move |name, args| {
            if name == server_event {
                emitter.emit(event, args.get(0).cloned().unwrap_or_default());
            }
        })
        .keep();
}

fn register(registry: &mut Registry, context: &Context) {
    register_attachments(registry, context, GROUP.requests);
    forward_server_event(context, "attachmentDownload", "agent:attachment-download");
}

#[cfg(test)]
mod tests {
    use super::super::{App, Emit, Renderer};
    use super::*;
    use crate::{Services, ServicesConfig};
    use serde_json::json;
    use std::sync::Mutex;

    /// `forwardAttachmentDownload` / `forwardAttachmentImportProgress`: the remote servers' event, its one argument
    /// sent to the app windows under the channel name; other events are not forwarded.
    #[tokio::test]
    async fn the_remote_progress_events_reach_the_app_windows() {
        let folder = tempfile::tempdir().unwrap();
        let services = Services::register_with(
            ServicesConfig::with_shared_folders(Vec::new()).with_user_data(folder.path().to_path_buf()),
        );
        let sent = Arc::new(Mutex::new(Vec::new()));
        let record = Arc::clone(&sent);
        let emit: Emit = Arc::new(move |event, payload| record.lock().unwrap().push((event, payload)));
        let context = Context::new(
            App { user_data: folder.path().to_path_buf(), ..App::default() },
            Arc::new(codebot_db::endpoints::MainDb::new(Some(folder.path().to_path_buf()))),
            services.background.app.clone().expect("the app's preference files"),
            services.background.clone(),
            Renderer { app_windows: Some(emit), main_window: None },
        );
        forward_server_event(&context, "attachmentDownload", "agent:attachment-download");
        forward_server_event(&context, "attachmentImportProgress", "agent:attachment-import-progress");
        let download = json!({ "serverId": "s1", "attachmentId": "a1", "received": 5, "total": 10 });
        let upload = json!({ "serverId": "s1", "requestId": "r1", "sent": 1, "total": 2 });
        let hub = context.services.server_events();
        hub.publish("attachmentDownload", &json!([download]));
        hub.publish("projectEvent", &json!(["s1", {}]));
        hub.publish("attachmentImportProgress", &json!([upload]));
        let sent = sent.lock().unwrap().clone();
        assert_eq!(
            sent,
            [("agent:attachment-download".to_owned(), download), ("agent:attachment-import-progress".to_owned(), upload)]
        );
    }
}
