//! `passwordManagers` (`IPC_ENDPOINTS.passwordManagers`), owner CONN. Electron: `src/main/ipc/password-managers-handlers.ts`.
//!
//! How to add a channel: `crates/tauri-shell/tools/tauri-ipc.md`, "How to add a channel".
use super::{Context, Group};
use codebot_bridge::server::Registry;

pub const GROUP: Group = Group {
    name: "passwordManagers",
    requests: &[
        "password-managers:list",
        "password-managers:connect",
        "password-managers:cancel",
        "password-managers:disconnect",
        "password-managers:open-sign-in",
        "password-managers:host-list",
        "password-managers:host-connect",
        "password-managers:host-cancel",
        "password-managers:host-disconnect",
        "password-managers:host-open-sign-in",
    ],
    remote: &[
        "password-managers:host-list",
        "password-managers:host-connect",
        "password-managers:host-cancel",
        "password-managers:host-disconnect",
        "password-managers:host-open-sign-in",
    ],
    events: &["password-managers:changed"],
    register,
};

const TEARDOWN_ORDER: f64 = 106.75;

fn register(registry: &mut Registry, context: &Context) {
    let connectors = super::vault::connectors(context);
    codebot_connectors::password_managers::register(registry, &connectors);
    context.on_shutdown(TEARDOWN_ORDER, "the password managers", move || async move { connectors.stop_password_managers().await });
}
