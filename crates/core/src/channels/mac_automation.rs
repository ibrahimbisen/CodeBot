//! `macAutomation` (`IPC_ENDPOINTS.macAutomation`), owner WS. Electron: `src/main/ipc/mac-automation-handlers.ts` on
//! `requestMacAutomation` (`src/main/mac-automation.ts`). Rust: `codebot_workspace_app::mac_automation`, with the
//! parity tests of `crates/workspace-app/tests/mac_automation.rs` (recorded from the Electron handler with a fake
//! `osascript`).
//!
//! How to add a channel: `crates/tauri-shell/tools/tauri-ipc.md`, "How to add a channel".
use super::{Context, Group};
use codebot_bridge::server::Registry;
use codebot_workspace_app::mac_automation::{self, MacAutomation};
use std::sync::Arc;

pub const GROUP: Group =
    Group { name: "macAutomation", requests: &["mac-automation:request"], remote: &[], events: &[], register };

fn register(registry: &mut Registry, _context: &Context) {
    mac_automation::register(registry, &Arc::new(MacAutomation::default()));
}
