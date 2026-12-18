//! `providerRuntimes` (`IPC_ENDPOINTS.providerRuntimes`), owner PROV-ADMIN. Electron: `src/main/ipc/provider-handlers.ts`
//! (the `providerRuntimes` part) and `forwardProviderRuntimeStatus` of `src/main/renderer-forwarders.ts`. The logic is
//! in `codebot_provider_admin` (`manager`, `handlers`).
//!
//! How to add a channel: `crates/tauri-shell/tools/tauri-ipc.md`, "How to add a channel".
use super::provider_admin::provider_admin;
use super::{Context, Group};
use codebot_bridge::protocol::RpcError;
use codebot_bridge::server::Registry;
use codebot_provider_admin::handlers;
use std::sync::Arc;

pub const GROUP: Group = Group {
    name: "providerRuntimes",
    requests: &[
        "provider-runtimes:get-status",
        "provider-runtimes:download",
        "provider-runtimes:cancel",
        "provider-runtimes:measure-download",
        "provider-runtimes:remove-download",
        "provider-runtimes:check-for-updates",
    ],
    remote: &[],
    events: &["provider-runtimes:event"],
    register,
};

fn register(registry: &mut Registry, context: &Context) {
    let admin = provider_admin(context);
    for channel in GROUP.requests {
        let admin = Arc::clone(&admin);
        registry.register(channel, move |call| {
            let admin = Arc::clone(&admin);
            async move { handlers::provider_runtimes(&admin, channel, &call.params).await.map_err(RpcError::from) }
        });
    }
}
