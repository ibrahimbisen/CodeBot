//! `remoteDesktop` (`IPC_ENDPOINTS.remoteDesktop`), owner SRV1-B. Electron: the `remoteDesktop` handlers of
//! `src/main/ipc/team-handlers.ts` and `src/main/remote-desktop-manager.ts` (`codebot_servers::remote_desktop`).
//!
//! How to add a channel: `crates/tauri-shell/tools/tauri-ipc.md`, "How to add a channel".
use super::servers::app_servers;
use super::{Context, Group};
use codebot_bridge::server::Registry;
use codebot_servers::remote_desktop::{RemoteDesktopManager, handlers};
use std::sync::Arc;

pub const GROUP: Group = Group {
    name: "remoteDesktop",
    requests: &[
        "remote-desktop:check-setup",
        "remote-desktop:open-setup",
        "remote-desktop:test",
        "remote-desktop:list",
        "remote-desktop:connect",
        "remote-desktop:select-display",
        "remote-desktop:disconnect",
        "remote-desktop:get-locked-access",
        "remote-desktop:set-locked-access",
    ],
    remote: &[],
    events: &["remote-desktop:event"],
    register,
};

/// `TEARDOWN_ORDER.remoteDesktop`.
const TEARDOWN_ORDER: f64 = 80.0;

fn register(registry: &mut Registry, context: &Context) {
    // `remoteDesktop.on("changed", forwardRemoteDesktopSessions)`: the list goes to the main window only.
    let events = context.clone();
    let manager = RemoteDesktopManager::new(
        context.services.clone(),
        Arc::new(move |sessions| events.emit_to_main_window(handlers::EVENT, sessions)),
    );
    let stopping = Arc::clone(&manager);
    context.on_shutdown(TEARDOWN_ORDER, "remote desktop", move || async move { stopping.stop().await });
    // Electron answers only after the server list is read (`remoteServers.load()` at the start).
    let servers = app_servers(context);
    for channel in GROUP.requests {
        let services = context.services.clone();
        let manager = Arc::clone(&manager);
        let servers = Arc::clone(&servers);
        registry.register(channel, move |call| {
            let services = services.clone();
            let manager = Arc::clone(&manager);
            let servers = Arc::clone(&servers);
            async move {
                servers.ready().await;
                handlers::answer(&services, &manager, &call.method, &call.params).await
            }
        });
    }
}
