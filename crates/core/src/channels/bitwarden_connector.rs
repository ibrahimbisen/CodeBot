//! `bitwardenConnector` (`IPC_ENDPOINTS.bitwardenConnector`), owner CONN. Electron: `src/main/ipc/bitwarden-connector-handlers.ts`.
//!
//! How to add a channel: `crates/tauri-shell/tools/tauri-ipc.md`, "How to add a channel".
use super::{Context, Group};
use codebot_bridge::server::Registry;

pub const GROUP: Group = Group {
    name: "bitwardenConnector",
    requests: &[
        "bitwarden-connector:status",
        "bitwarden-connector:connect",
        "bitwarden-connector:disconnect",
        "bitwarden-connector:host-status",
        "bitwarden-connector:host-connect",
        "bitwarden-connector:host-disconnect",
    ],
    remote: &[
        "bitwarden-connector:host-status",
        "bitwarden-connector:host-connect",
        "bitwarden-connector:host-disconnect",
    ],
    events: &["bitwarden-connector:changed"],
    register,
};

const TEARDOWN_ORDER: f64 = 106.5;

fn register(registry: &mut Registry, context: &Context) {
    let connectors = super::vault::connectors(context);
    codebot_connectors::bitwarden::register(registry, &connectors);
    context.on_shutdown(TEARDOWN_ORDER, "the Bitwarden connection", move || async move { connectors.stop_bitwarden().await });
}
