//! `customAgents` (`IPC_ENDPOINTS.customAgents`), owner CATALOG. Electron: `src/main/ipc/custom-agent-handlers.ts`. The
//! store, its changes, the agent check and the handlers are in `codebot_app_catalog::custom_agents`.
//!
//! The app has one custom agent store (`custom-agents.json`): [`custom_agents`] gives it to every group that needs it
//! (the agent service reads `store().configs()` to start the agents; the ACP registry install uses
//! `save_if_unchanged`).
//!
//! How to add a channel: `crates/tauri-shell/tools/tauri-ipc.md`, "How to add a channel".
use super::{Context, Group, SECRET_STORAGE_UNAVAILABLE};
use codebot_app_catalog::custom_agents::{self, CustomAgents, CustomAgentsOptions};
use codebot_bridge::server::Registry;
use std::sync::Arc;

pub const GROUP: Group = Group {
    name: "customAgents",
    requests: &[
        "custom-agents:list",
        "custom-agents:save",
        "custom-agents:delete",
        "custom-agents:check",
        "custom-agents:usage",
    ],
    // `list`, `save` and `delete` route a call for another server themselves (`remote(serverId, CUSTOM_AGENTS_ROUTES.x,
    // ...)`).
    remote: &["custom-agents:list", "custom-agents:save", "custom-agents:delete"],
    events: &[],
    register,
};

/// The app's custom agents (`customAgents` and `customAgentChanges` of application-services.ts), loaded once.
pub fn custom_agents(context: &Context) -> Arc<CustomAgents> {
    struct Shared(Arc<CustomAgents>);
    context
        .shared::<Shared>(|context| {
            let cipher = Box::new(context.cipher(SECRET_STORAGE_UNAVAILABLE));
            Shared(CustomAgents::new(CustomAgentsOptions::app(&context.user_data, cipher, context.services.clone())))
        })
        .0
        .clone()
}

fn register(registry: &mut Registry, context: &Context) {
    custom_agents::register(registry, &custom_agents(context));
}
