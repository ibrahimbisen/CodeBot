//! `attachmentImports` (`IPC_ENDPOINTS.attachmentImports`), owner REV-BD. Electron: `src/main/ipc/attachment-handlers.ts`.
//! The checks and the uploads are in `crate::agent_groups::attachments`. The event `agent:attachment-import-progress`
//! forwards the remote servers' `attachmentImportProgress` (`forwardAttachmentImportProgress`).
//!
//! How to add a channel: `crates/tauri-shell/tools/tauri-ipc.md`, "How to add a channel".
use super::agent_attachments::{forward_server_event, register_attachments};
use super::{Context, Group};
use codebot_bridge::server::Registry;

const REQUESTS: &[&str] = &["agent:import-attachments"];

pub const GROUP: Group = Group { name: "attachmentImports", requests: REQUESTS, remote: REQUESTS, events: &["agent:attachment-import-progress"], register };

fn register(registry: &mut Registry, context: &Context) {
    register_attachments(registry, context, GROUP.requests);
    forward_server_event(context, "attachmentImportProgress", "agent:attachment-import-progress");
}
