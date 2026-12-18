//! `hiddenReload` (`IPC_ENDPOINTS.hiddenReload`), owner WS. Electron: `src/main/ipc/hidden-reload-handlers.ts` and
//! `src/main/main-window-hidden-reload.ts`.
//!
//! The group's channels live in the Tauri shell (`crates/tauri-shell/src/ws_groups/`): the answer must come from the
//! main window and reaches the watch of that window. The window-free part (the policy, the watch, the answer check) is
//! `codebot_workspace_app::hidden_reload`, re-exported here for the shell, with the parity tests of
//! `crates/workspace-app/tests/hidden_reload.rs`.
//!
//! How to add a channel: `crates/tauri-shell/tools/tauri-ipc.md`, "How to add a channel".
use super::{Context, Group};
use codebot_bridge::server::Registry;

pub use codebot_workspace_app::hidden_reload as watch;

pub const GROUP: Group = Group { name: "hiddenReload", requests: &[], remote: &[], events: &[], register };

fn register(_registry: &mut Registry, _context: &Context) {}
