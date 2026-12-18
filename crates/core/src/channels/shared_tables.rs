//! `sharedTables` (`IPC_ENDPOINTS.sharedTables`), owner REV-BD. Electron: `src/main/ipc/shared-table-handlers.ts`. The
//! work is in `crate::agent_groups` (see `agent_memories`).
//!
//! How to add a channel: `crates/tauri-shell/tools/tauri-ipc.md`, "How to add a channel".
use super::agent_memories::register_agent_data;
use super::{Context, Group};
use codebot_bridge::server::Registry;

/// Both channels are scoped to a server; the handler sends a call for another server there itself (`remote`).
pub const GROUP: Group = Group {
    name: "sharedTables",
    requests: &["shared:list-tables", "shared:delete-table"],
    remote: &["shared:list-tables", "shared:delete-table"],
    events: &[],
    register,
};

fn register(registry: &mut Registry, context: &Context) {
    register_agent_data(registry, context, GROUP.requests);
}
