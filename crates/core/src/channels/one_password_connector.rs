//! `onePasswordConnector` (`IPC_ENDPOINTS.onePasswordConnector`), owner CONN. Electron: `src/main/ipc/onepassword-connector-handlers.ts`.
//!
//! How to add a channel: `crates/tauri-shell/tools/tauri-ipc.md`, "How to add a channel".
use super::{Context, Group};
use codebot_bridge::server::Registry;

pub const GROUP: Group = Group {
    name: "onePasswordConnector",
    requests: &[
        "onepassword-connector:status",
        "onepassword-connector:check-setup",
        "onepassword-connector:install-cli",
        "onepassword-connector:open-app",
        "onepassword-connector:connect",
        "onepassword-connector:connect-with-token",
        "onepassword-connector:cancel",
        "onepassword-connector:disconnect",
        "onepassword-connector:host-status",
        "onepassword-connector:host-connect-with-token",
        "onepassword-connector:host-disconnect",
    ],
    remote: &[
        "onepassword-connector:host-status",
        "onepassword-connector:host-connect-with-token",
        "onepassword-connector:host-disconnect",
    ],
    events: &["onepassword-connector:changed"],
    register,
};

const TEARDOWN_ORDER: f64 = 106.0;

fn register(registry: &mut Registry, context: &Context) {
    let connectors = super::vault::connectors(context);
    codebot_connectors::onepassword::ipc::register(registry, &connectors);
    context.on_shutdown(TEARDOWN_ORDER, "the 1Password connection", move || async move { connectors.stop_onepassword().await });
}
