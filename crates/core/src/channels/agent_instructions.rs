//! `agentInstructions` (`IPC_ENDPOINTS.agentInstructions`), owner PREFS. Electron: `src/main/ipc/agent-instructions-handlers.ts`.
//! The handlers are in `crate::prefs`.
//!
//! How to add a channel: `crates/tauri-shell/tools/tauri-ipc.md`, "How to add a channel".
use super::{Context, Group};
use codebot_bridge::server::Registry;

pub const GROUP: Group = Group {
    name: "agentInstructions",
    requests: &["agent:instructions:read", "agent:instructions:save", "agent:instructions:reveal"],
    // The channels whose Electron handler routes another server (`remote` branch, `crate::prefs::remote`).
    remote: crate::prefs::remote::AGENT_INSTRUCTIONS,
    events: &[],
    register,
};

fn register(registry: &mut Registry, context: &Context) {
    crate::prefs::register(registry, &crate::prefs::Prefs::shared(context), GROUP.requests);
}
