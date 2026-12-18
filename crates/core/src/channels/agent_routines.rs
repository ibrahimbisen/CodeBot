//! `agentRoutines` (`IPC_ENDPOINTS.agentRoutines`), owner REV-BD. Electron: `src/main/ipc/routine-handlers.ts`. The
//! checks and the calls of the agent service are in `crate::agent_groups::routines` (shared with `channelRoutines`).
//!
//! How to add a channel: `crates/tauri-shell/tools/tauri-ipc.md`, "How to add a channel".
use super::{Context, Group};
use crate::agent_groups::routines::RoutineChannels;
use codebot_bridge::protocol::RpcError;
use codebot_bridge::server::{Call, Registry};
use codebot_workflow_app::db::Database;
use std::sync::Arc;

const GROUP_REQUESTS: &[&str] = &[
    "agent:list-routines",
    "agent:create-routine",
    "agent:update-routine",
    "agent:delete-routine",
    "agent:test-routine",
    "agent:list-routine-runs",
    "agent:automation-run-command",
    "agent:routine-calendar",
];

pub const GROUP: Group = Group {
    name: "agentRoutines",
    requests: GROUP_REQUESTS,
    // Every routine channel also answers for another server (`crate::agent_groups::remote_routines`).
    remote: GROUP_REQUESTS,
    // `routines-changed` goes out as an event of the agent service (`agent:event`).
    events: &[],
    register,
};

/// The routine channels of both groups (one per app).
pub(super) fn routine_channels(context: &Context) -> Arc<RoutineChannels> {
    context.shared(|context| {
        let db = Database::new(Arc::clone(&context.db), context.user_data.clone(), context.app_version.clone());
        RoutineChannels::new(context.services.clone(), db)
    })
}

pub(super) fn register_routines(registry: &mut Registry, context: &Context, requests: &[&'static str]) {
    let routines = routine_channels(context);
    for method in requests {
        let routines = Arc::clone(&routines);
        registry.register(method, move |call: Call| {
            let routines = Arc::clone(&routines);
            async move {
                match routines.call(&call.method, &call.params).await {
                    Some(answer) => answer.map_err(RpcError::from),
                    None => Err(RpcError::internal(format!("{} is not a routine channel.", call.method))),
                }
            }
        });
    }
}

fn register(registry: &mut Registry, context: &Context) {
    register_routines(registry, context, GROUP.requests);
}
