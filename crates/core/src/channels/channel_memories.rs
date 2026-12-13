//! `channelMemories` (`IPC_ENDPOINTS.channelMemories`), owner REV-BD. Electron:
//! `src/main/ipc/channel-memory-handlers.ts`. The work is in `crate::agent_groups` (see `agent_memories`).
//!
//! How to add a channel: `docs/rust-migration/status/tauri-ipc.md`, "How to add a channel".
use super::agent_memories::register_agent_data;
use super::{Context, Group};
use codebot_bridge::server::Registry;

/// Every channel is scoped to a server; the handler sends a call for another server there itself (`remote`).
pub const GROUP: Group = Group {
    name: "channelMemories",
    requests: &[
        "agent:channel-memories:list",
        "agent:channel-memories:create",
        "agent:channel-memories:update",
        "agent:channel-memories:delete",
        "agent:channel-memories:clear",
    ],
    remote: &[
        "agent:channel-memories:list",
        "agent:channel-memories:create",
        "agent:channel-memories:update",
        "agent:channel-memories:delete",
        "agent:channel-memories:clear",
    ],
    // A change goes out as an event of the agent service (`agent:event`).
    events: &[],
    register,
};

pub(super) fn register(registry: &mut Registry, context: &Context) {
    register_agent_data(registry, context, GROUP.requests);
}
