//! `customProviders` (`IPC_ENDPOINTS.customProviders`), owner PROV-ADMIN (agreed with CLIENT). Electron:
//! `src/main/ipc/custom-provider-handlers.ts`. The logic is in `codebot_provider_admin` (`custom`, `changes`,
//! `handlers`).
//!
//! How to add a channel: `crates/tauri-shell/tools/tauri-ipc.md`, "How to add a channel".
use super::provider_admin::provider_admin;
use super::{Context, Group};
use codebot_bridge::protocol::RpcError;
use codebot_bridge::server::Registry;
use codebot_provider_admin::handlers;
use std::sync::Arc;

pub const GROUP: Group = Group {
    name: "customProviders",
    requests: &["custom-providers:list", "custom-providers:save", "custom-providers:delete", "custom-providers:update"],
    remote: &[],
    events: &[],
    register,
};

fn register(registry: &mut Registry, context: &Context) {
    let admin = provider_admin(context);
    for channel in GROUP.requests {
        let admin = Arc::clone(&admin);
        registry.register(channel, move |call| {
            let admin = Arc::clone(&admin);
            async move { handlers::custom_providers(&admin, channel, &call.params).await.map_err(RpcError::from) }
        });
    }
}
