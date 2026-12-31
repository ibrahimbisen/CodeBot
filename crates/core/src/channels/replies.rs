//! `replies` (`IPC_ENDPOINTS.replies`), owner PREFS. Electron: `src/main/ipc/reply-handlers.ts`. The handlers and
//! stores are in `crate::prefs`.
//!
//! How to add a channel: `crates/tauri-shell/tools/tauri-ipc.md`, "How to add a channel".
use super::{Context, Group};
use codebot_bridge::server::Registry;

pub const GROUP: Group = Group {
    name: "replies",
    requests: &[
        "replies:get-rule",
        "replies:set-rule",
        "replies:get-working-style",
        "replies:set-working-style",
        "replies:get-thread-opening",
        "replies:set-thread-opening",
        "replies:read-turn-steps",
    ],
    // The channels whose Electron handler routes another server (`remote` branch, `crate::prefs::remote`).
    remote: crate::prefs::remote::REPLIES,
    events: &[],
    register,
};

fn register(registry: &mut Registry, context: &Context) {
    crate::prefs::register(registry, &crate::prefs::Prefs::shared(context), GROUP.requests);
}
