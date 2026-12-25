//! `leftover` (`IPC_ENDPOINTS.leftover`), owner CATALOG-B. Electron: `src/main/ipc/leftover-handlers.ts` and
//! `createLeftoverHost` of application-services.ts. The leftover host is in `codebot_app_catalog::leftover`; one host
//! per app (`Context::shared`), so that the team side of the host can use the same one.
//!
//! How to add a channel: `crates/tauri-shell/tools/tauri-ipc.md`, "How to add a channel".
use super::{Context, Group};
use codebot_app_catalog::leftover::host::{LeftoverHost, TEARDOWN_ORDER};
use codebot_bridge::server::Registry;
use std::sync::Arc;

pub const GROUP: Group = Group {
    name: "leftover",
    requests: &[
        "leftover:overview",
        "leftover:save-settings",
        "leftover:add-job",
        "leftover:remove-job",
        "leftover:start-job",
    ],
    // Every leftover channel routes a call for another server itself (`leftover-limits-v1`).
    remote: &[
        "leftover:overview",
        "leftover:save-settings",
        "leftover:add-job",
        "leftover:remove-job",
        "leftover:start-job",
    ],
    // `leftover-changed` and the reminders go out as events of the agent service; without an agent host the group
    // sends them as `agent:event` itself.
    events: &["agent:event"],
    register,
};

/// The leftover host of the app (`createLeftoverHost`), one per app.
pub struct SharedLeftover(pub Arc<LeftoverHost>);

pub fn shared(context: &Context) -> Arc<SharedLeftover> {
    context.shared(|context| SharedLeftover(LeftoverHost::new(&context.user_data, context.services.clone())))
}

fn register(registry: &mut Registry, context: &Context) {
    let host = Arc::clone(&shared(context).0);
    let emitter = context.clone();
    host.set_emitter(Arc::new(move |event, payload| emitter.emit(event, payload)));
    codebot_app_catalog::leftover::register(registry, &host, &context.services);
    // Electron starts the checks when the host service is ready (`leftover.start()`), and stops them at teardown.
    host.start();
    context.on_shutdown(TEARDOWN_ORDER, "the leftover limits checks", move || async move { host.stop() });
}
