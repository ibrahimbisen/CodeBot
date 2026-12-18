//! `marketplaceAgents` (`IPC_ENDPOINTS.marketplaceAgents`), owner CATALOG-B. Electron:
//! `src/main/ipc/marketplace-agent-handlers.ts`. The marketplace service is `codebot_app_catalog::marketplace`.
//!
//! How to add a channel: `crates/tauri-shell/tools/tauri-ipc.md`, "How to add a channel".
use super::{Context, Group};
use codebot_bridge::server::Registry;

pub const GROUP: Group = Group {
    name: "marketplaceAgents",
    requests: &[
        "marketplace-agents:list",
        "marketplace-agents:get",
        "marketplace-agents:get-listing",
        "marketplace-agents:list-mine",
        "marketplace-agents:preview",
        "marketplace-agents:submit",
        "marketplace-agents:install",
    ],
    remote: &[],
    events: &[],
    register,
};

fn register(registry: &mut Registry, context: &Context) {
    codebot_app_catalog::marketplace::register(registry, &context.services);
}
