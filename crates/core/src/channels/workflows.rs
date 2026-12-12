//! `workflows` (`IPC_ENDPOINTS.workflows`), owner WF-B. Electron: `src/main/ipc/workflow-handlers.ts`.
//!
//! How to add a channel: `docs/rust-migration/status/tauri-ipc.md`, "How to add a channel".
//!
//! One `codebot_workflow_app::workflows::Workflows` per app ([`shared`]), on the app's database and shared services.
//! Another server: the channels of `remote` go to it (workflows-v1 routes); `export-file` saves its file here.
use super::{Context, Group};
use codebot_bridge::server::Registry;
use codebot_workflow_app::db::Database;
use codebot_workflow_app::workflows::{self, Workflows, WorkflowsConfig};
use std::sync::Arc;

pub const GROUP: Group = Group {
    name: "workflows",
    requests: &[
        "workflows:list",
        "workflows:get",
        "workflows:create",
        "workflows:rename",
        "workflows:setPaused",
        "workflows:export-file",
        "workflows:delete",
        "workflows:save-graph",
        "workflows:versions",
        "workflows:version-graph",
        "workflows:restore-version",
        "workflows:start-run",
        "workflows:run-step",
        "workflows:stop-step",
        "workflows:stop-run",
        "workflows:retry-step",
        "workflows:decide",
        "workflows:runs",
        "workflows:run",
        "workflows:step-settings",
        "workflows:rotate-webhook-secret",
        "workflows:github-catalog",
        "workflows:github-options",
        "workflows:github-history",
        "workflows:github-run-last-event",
        "workflows:keep-picture",
        "workflows:media-providers",
        "workflows:media-credits",
        "workflows:media-catalog",
        "workflows:media-price",
        "workflows:folders",
        "workflows:folder-action",
    ],
    remote: workflows::remote::REMOTE,
    events: &[],
    register,
};

/// The one workflows service of the app (for this group and any other that needs it).
pub fn shared(context: &Context) -> Arc<Workflows> {
    let holder = context.shared(|context| {
        let emitter = context.clone();
        WorkflowsService(Workflows::new(WorkflowsConfig {
            db: Database::new(Arc::clone(&context.db), context.user_data.clone(), context.app_version.clone()),
            services: context.services.clone(),
            emit: Arc::new(move |event, payload| emitter.emit(event, payload)),
        }))
    });
    Arc::clone(&holder.0)
}

/// The key of the shared instance.
struct WorkflowsService(Arc<Workflows>);

fn register(registry: &mut Registry, context: &Context) {
    let workflows = shared(context);
    // The agent events wake the run engine (`workflowNoticeEvent`); the agent host runs the first `sweep()`.
    // `workflowFiles` (application-services.ts): the app's version and `redactSecrets(text) !== text`.
    workflows.set_export_side(workflows::file_export::ExportSide {
        app_version: context.app_version.clone().unwrap_or_default(),
        has_secret: Arc::new(|text| codebot_runtime::redaction::redact_secrets(text) != text),
    });
    workflows.start();
    // The schedule triggers of the workflows wake with the routines (`WorkflowTriggers` is a source of the routine
    // timer in the TS app). Without this no scheduled workflow run starts.
    context.core.routines.add_source(workflows::triggers::WorkflowTriggers::new(Arc::clone(&workflows)));
    workflows::register(registry, &workflows);
}
