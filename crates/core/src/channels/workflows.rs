//! `workflows` (`IPC_ENDPOINTS.workflows`), owner WF-B. Electron: `src/main/ipc/workflow-handlers.ts`.
//!
//! How to add a channel: `crates/tauri-shell/tools/tauri-ipc.md`, "How to add a channel".
//!
//! One `codebot_workflow_app::workflows::Workflows` per app ([`shared`]), on the app's database and shared services.
//! Another server: the channels of `remote` go to it (workflows-v1 routes); `export-file` saves its file here.
use super::{Context, Group};
use codebot_bridge::server::Registry;
use codebot_messaging::ingress::Ingress as _;
use codebot_messaging_app::github::{GitHubWorkflows, WorkflowsGitHubHandler};
use codebot_workflow_app::db::Database;
use codebot_workflow_app::workflows::github_side::ConnectorGitHub;
use serde_json::Value;
use codebot_workflow_app::workflows::{self, Workflows, WorkflowsConfig};
use std::pin::Pin;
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

/// `workflowRuntime.working()`: a step of a workflow makes something now, and a restart would stop it.
pub fn working(context: &Context) -> bool {
    shared(context).working()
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
    workflows.set_redaction(Box::new(codebot_runtime::redaction::redact_text));
    workflows.start();
    connect_github(context, &workflows);
    // The schedule triggers of the workflows wake with the routines (`WorkflowTriggers` is a source of the routine
    // timer in the TS app). Without this no scheduled workflow run starts.
    context.core.routines.add_source(workflows::triggers::WorkflowTriggers::new(Arc::clone(&workflows)));
    workflows::register(registry, &workflows);
}

/// GitHub in the workflows: the lists, outputs and "last event" run over the app's GitHub connection, and the events of
/// the watched repositories come over the relay socket (application-services.ts: `githubRest`, `githubRelay`).
fn connect_github(context: &Context, workflows: &Arc<Workflows>) {
    let github = Arc::clone(super::vault::connectors(context).github());
    let messaging = super::messaging::app(context);
    let relay = Arc::clone(messaging.github_relay());
    let watched = Arc::clone(&relay);
    workflows.set_github(Arc::new(ConnectorGitHub::new(
        Arc::clone(&github),
        Arc::new(move |repositories| watched.set_repositories(&repositories)),
    )));
    relay.handle(Some(Arc::new(WorkflowsGitHubHandler(Arc::new(RelayWorkflows(Arc::clone(workflows)))))));
    // A new or removed sign-in needs a new route ticket for the repositories that are watched.
    let held = Arc::clone(&relay);
    github.on_agent_access_changed(Arc::new(move || {
        if !held.repositories().is_empty() {
            messaging.relay_ingress().reconnect();
        }
    }));
    let workflows = Arc::clone(workflows);
    if let Ok(runtime) = tokio::runtime::Handle::try_current() {
        runtime.spawn(async move { workflows.watch_github_now().await });
    }
}

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The workflows as the GitHub relay gives them its deliveries (`receiveGitHubDelivery`).
struct RelayWorkflows(Arc<Workflows>);

impl GitHubWorkflows for RelayWorkflows {
    fn receive_github(&self, event: String, delivery_id: String, body: Value) -> BoxFuture<'static, Result<String, String>> {
        let workflows = Arc::clone(&self.0);
        Box::pin(async move {
            let kind = workflows.receive_github(&event, &delivery_id, &body).await.map_err(|failure| failure.message)?;
            Ok(kind.to_owned())
        })
    }

    fn github_offline(&self, from: u64, to: u64) -> BoxFuture<'static, Result<(), String>> {
        let workflows = Arc::clone(&self.0);
        Box::pin(async move { workflows.github_offline(from, to).await.map_err(|failure| failure.message) })
    }
}

/// Gives the agents' workflow tools (`codebot.list_workflows`, `edit_workflow`, ..., `workflow_answer`) the app's one
/// workflows service.
pub fn connect_agent_tools(host: &codebot_agent_host::AgentHost, context: &Context) {
    codebot_agent_host::tools::workflows::set_workflow_tools(host, Some(Arc::new(AgentWorkflowTools(context.clone()))));
}

struct AgentWorkflowTools(Context);

fn agent_answer(
    answer: codebot_workflow_app::fail::Outcome<workflows::agent_tools::ToolAnswer>,
) -> Result<codebot_agent_host::tools::workflows::WorkflowAnswer, String> {
    use codebot_agent_host::tools::workflows::WorkflowAnswer;
    use workflows::agent_tools::ToolAnswer;
    match answer.map_err(|failure| failure.message)? {
        ToolAnswer::Done(value) => Ok(WorkflowAnswer::Done(value)),
        ToolAnswer::Refused(message) => Ok(WorkflowAnswer::Refused(message)),
        ToolAnswer::ConfirmDelete(title) => Ok(WorkflowAnswer::ConfirmDelete(title)),
    }
}

impl codebot_agent_host::tools::workflows::WorkflowTools for AgentWorkflowTools {
    fn run(
        &self,
        tool: &str,
        args: serde_json::Value,
        call: codebot_agent_host::tools::workflows::WorkflowCall,
        delete_approved: bool,
    ) -> codebot_agent_host::providers::BoxFuture<Result<codebot_agent_host::tools::workflows::WorkflowAnswer, String>> {
        let workflows = shared(&self.0);
        let tool = tool.to_owned();
        Box::pin(async move {
            let context = workflows::agent_tools::ToolContext {
                caller_id: call.caller_id,
                call_key: call.call_key,
                agent_ids: call.agent_ids.into_iter().collect(),
                schedule_timezone: call.schedule_timezone,
            };
            agent_answer(workflows::agent_tools::handle(&workflows, &tool, &args, &context, delete_approved).await)
        })
    }

    fn answer(
        &self,
        delivery_ids: Vec<String>,
        answer: serde_json::Value,
    ) -> codebot_agent_host::providers::BoxFuture<Result<codebot_agent_host::tools::workflows::WorkflowAnswer, String>> {
        let workflows = shared(&self.0);
        Box::pin(async move { agent_answer(workflows::agent_tools::answer(&workflows, delivery_ids, &answer).await) })
    }
}
