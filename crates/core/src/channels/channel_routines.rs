//! `channelRoutines` (`IPC_ENDPOINTS.channelRoutines`), owner REV-BD. Electron:
//! `src/main/ipc/channel-routine-handlers.ts`. The checks and the calls of the agent service are in
//! `crate::agent_groups::routines` (shared with `agentRoutines`).
//!
//! How to add a channel: `docs/rust-migration/status/tauri-ipc.md`, "How to add a channel".
use super::agent_routines::register_routines;
use super::{Context, Group};
use codebot_bridge::server::Registry;

const GROUP_REQUESTS: &[&str] = &[
    "agent:channel-routines:list",
    "agent:channel-routines:create",
    "agent:channel-routines:update",
    "agent:channel-routines:delete",
    "agent:channel-routines:test",
    "agent:channel-routines:runs",
];

pub const GROUP: Group = Group {
    name: "channelRoutines",
    requests: GROUP_REQUESTS,
    // Every routine channel also answers for another server (`crate::agent_groups::remote_routines`).
    remote: GROUP_REQUESTS,
    // `channel-routines-changed` goes out as an event of the agent service (`agent:event`).
    events: &[],
    register,
};

pub(super) fn register(registry: &mut Registry, context: &Context) {
    register_routines(registry, context, GROUP.requests);
}
