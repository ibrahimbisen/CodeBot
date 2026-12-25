//! `agentMemories` (`IPC_ENDPOINTS.agentMemories`), owner REV-BD. Electron: `src/main/ipc/memory-handlers.ts`. The
//! checks, the database work and the calls for other servers are in `crate::agent_groups` (shared with
//! `channelMemories` and `sharedTables`: one [`AgentGroups`] per app, [`agent_data`]).
//!
//! How to add a channel: `crates/tauri-shell/tools/tauri-ipc.md`, "How to add a channel".
use super::{Context, Group};
use crate::agent_groups::{AgentGroups, Folders};
use codebot_bridge::server::{Call, Registry};
use std::sync::Arc;

/// Every channel is scoped to a server; the handler sends a call for another server there itself (`remote`).
pub const GROUP: Group = Group {
    name: "agentMemories",
    requests: &[
        "agent:get-memory-selection",
        "agent:set-memory-inclusion",
        "agent:list-memories",
        "agent:create-memory",
        "agent:update-memory",
        "agent:delete-memory",
        "agent:clear-memories",
    ],
    remote: &[
        "agent:get-memory-selection",
        "agent:set-memory-inclusion",
        "agent:list-memories",
        "agent:create-memory",
        "agent:update-memory",
        "agent:delete-memory",
        "agent:clear-memories",
    ],
    // A change goes out as an event of the agent service (`agent:event`, in `RENDERER_EVENTS`).
    events: &[],
    register,
};

/// The agent data channels of the app (`agentMemories`, `channelMemories`, `sharedTables`), made once. The first caller
/// opens `codebot.db` off the runtime threads, as Electron main opens it at its start (with the app's version, for the
/// backup before an upgrade).
pub(super) fn agent_data(context: &Context) -> Arc<AgentGroups> {
    context.shared(|context| {
        let folders = Folders { db: Arc::clone(&context.db), shared_root: super::agent::codebot_folder(context).join("Shared") };
        let groups = AgentGroups::new(folders, Some(Arc::clone(&context.preferences.agent_memory_limit)))
            .with_agent_events(Arc::clone(context.services.agent_events()))
            .with_services(context.services.clone());
        let opening = (context.db.clone(), context.app_version.clone());
        tokio::task::spawn_blocking(move || crate::agent_groups::open_db(&opening.0, opening.1.as_deref()));
        groups
    })
}

/// Registers `requests` for the app's agent data channels.
pub(super) fn register_agent_data(registry: &mut Registry, context: &Context, requests: &[&'static str]) {
    let groups = agent_data(context);
    for method in requests {
        let groups = Arc::clone(&groups);
        registry.register(method, move |call: Call| Arc::clone(&groups).call(call));
    }
}

fn register(registry: &mut Registry, context: &Context) {
    register_agent_data(registry, context, GROUP.requests);
}
