//! `githubConnector` (`IPC_ENDPOINTS.githubConnector`), owner CONN. Electron: `src/main/ipc/github-connector-handlers.ts`.
//!
//! How to add a channel: `crates/tauri-shell/tools/tauri-ipc.md`, "How to add a channel".
use super::{Context, Group};
use codebot_bridge::server::Registry;

pub const GROUP: Group = Group {
    name: "githubConnector",
    requests: &[
        "github-connector:status",
        "github-connector:connect",
        "github-connector:cancel",
        "github-connector:disconnect",
        "github-connector:repositories",
        "github-connector:open-verification",
        "github-connector:open-install",
        "github-connector:host-status",
        "github-connector:host-connect",
        "github-connector:host-cancel",
        "github-connector:host-disconnect",
        "github-connector:host-repositories",
        "github-connector:host-open-verification",
        "github-connector:host-open-install",
    ],
    remote: &[
        "github-connector:host-status",
        "github-connector:host-connect",
        "github-connector:host-cancel",
        "github-connector:host-disconnect",
        "github-connector:host-repositories",
        "github-connector:host-open-verification",
        "github-connector:host-open-install",
    ],
    events: &["github-connector:changed"],
    register,
};

const TEARDOWN_ORDER: f64 = 107.0;

fn register(registry: &mut Registry, context: &Context) {
    let connectors = super::vault::connectors(context);
    codebot_connectors::github::ipc::register(registry, &connectors);
    context.on_shutdown(TEARDOWN_ORDER, "the GitHub connection", move || async move { connectors.stop_github().await });
}
