//! `routineResults` (`IPC_ENDPOINTS.routineResults`), owner WF-PORT. Electron: `src/main/ipc/routine-result-handlers.ts`.
//! The routine results service and its handlers are in `codebot_workflow_app::routine_results`.
//!
//! How to add a channel: `crates/tauri-shell/tools/tauri-ipc.md`, "How to add a channel".
use super::{Context, Group};
use codebot_bridge::server::Registry;
use codebot_workflow_app::db::Database;
use codebot_workflow_app::routine_results::links::AppLinks;
use codebot_workflow_app::routine_results::{self, RoutineResults};
use std::sync::Arc;

pub const GROUP: Group = Group {
    name: "routineResults",
    requests: &[
        "routine-results:options",
        "routine-results:destination",
        "routine-results:set-destination",
        "routine-results:deliveries",
        "routine-results:resend",
    ],
    remote: &["routine-results:options", "routine-results:destination", "routine-results:set-destination"],
    events: &[],
    register,
};

/// `TEARDOWN_ORDER.routineResults` of application-services.ts.
const TEARDOWN_ORDER: f64 = 84.0;

/// The routine results service of the core (for the messaging owner: [`AppLinks::set_outbound`]).
pub(crate) struct Results {
    pub(crate) service: Arc<RoutineResults>,
    pub(crate) links: Arc<AppLinks>,
}

/// The routine results service, made at the first ask of any group.
pub(crate) fn results(context: &Context) -> Arc<Results> {
    context.shared(|context| {
        let db = Database::new(Arc::clone(&context.db), context.user_data.clone(), context.app_version.clone());
        let emitter = context.clone();
        let links = Arc::new(AppLinks::new(
            db.clone(),
            context.services.clone(),
            Arc::new(move |event, payload| emitter.emit(event, payload)),
        ));
        Results { service: RoutineResults::new(db, Arc::clone(&links) as _), links }
    })
}

fn register(registry: &mut Registry, context: &Context) {
    let service = Arc::clone(&results(context).service);
    routine_results::register(registry, &service, &context.services);
    // Electron: `routineResultRuntime.recover()` when the services start.
    let recovering = Arc::clone(&service);
    tokio::task::spawn_blocking(move || recovering.recover());
    context.on_shutdown(TEARDOWN_ORDER, "the routine results", move || async move { service.close() });
}
