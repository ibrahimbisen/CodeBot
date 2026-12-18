//! `agentImport` (`IPC_ENDPOINTS.agentImport`), owner CATALOG-B. Electron: `src/main/ipc/agent-import-handlers.ts`,
//! with `AgentImportService` (the zip export of another app) and `HermesImportService` (the Hermes profiles of this
//! computer). The services are in `codebot_app_catalog::import`.
//!
//! How to add a channel: `crates/tauri-shell/tools/tauri-ipc.md`, "How to add a channel".
use super::{Context, Group};
use codebot_app_catalog::import::{AgentImport, export_skill_directory};
use codebot_bridge::server::Registry;
use std::sync::Arc;

pub const GROUP: Group = Group {
    name: "agentImport",
    requests: &[
        "agent-import:choose",
        "agent-import:apply",
        "agent-import:discard",
        "agent-import:read-skill",
        "agent-import:save-skill",
        "agent-import:read-hermes",
        "agent-import:choose-hermes",
        "agent-import:apply-hermes",
        "agent-import:discard-hermes",
    ],
    // These channels route a call for another server themselves (`agent-import-v1`/`-v2`, `hermes-import-v1`).
    remote: &[
        "agent-import:choose",
        "agent-import:apply",
        "agent-import:discard",
        "agent-import:read-hermes",
        "agent-import:apply-hermes",
        "agent-import:discard-hermes",
    ],
    events: &[],
    register,
};

/// One import service per app (`Context::shared`): the staged exports live in it, so that the team side of the host
/// can use the same one.
fn register(registry: &mut Registry, context: &Context) {
    let import: Arc<AgentImport> = context.shared(|context| {
        let export_skills = export_skill_directory(context.resources.as_deref(), context.packaged);
        AgentImport::new(context.services.clone(), context.user_data.clone(), export_skills)
    });
    codebot_app_catalog::import::register(registry, &import);
}
