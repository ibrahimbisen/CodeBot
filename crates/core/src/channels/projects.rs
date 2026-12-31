//! `projects` (`IPC_ENDPOINTS.projects`), owner WF-PORT. Electron: `src/main/ipc/project-handlers.ts`. The project
//! service and its handlers are in `codebot_workflow_app` (`projects`); `projects:choose-folder` opens the folder
//! dialog of the shell (`context.services.shell()`) through the app's one `FolderPicker`. The projects are the source of
//! the shared `ProjectContexts` (W-12).
//!
//! How to add a channel: `crates/tauri-shell/tools/tauri-ipc.md`, "How to add a channel".
use super::{Context, Group};
use codebot_bridge::server::Registry;
use codebot_workflow_app::{PickFuture, WorkflowApp, WorkflowAppConfig};
use codebot_workspace_app::ports::{FolderPicker, ProjectContexts};
use codebot_agent_host::providers::project_use::{ProjectProviderUseSource, set_project_provider_use_source, set_project_providers_changed};
use std::sync::Arc;
use std::time::Duration;

pub const GROUP: Group = Group {
    name: "projects",
    requests: &[
        "projects:list",
        "projects:get",
        "projects:create",
        "projects:update",
        "projects:set-provider-use",
        "projects:archive",
        "projects:restore",
        "projects:delete",
        "projects:add-folder",
        "projects:remove-folder",
        "projects:create-agent",
        "projects:update-agent",
        "projects:add-agent",
        "projects:set-agent-workspace",
        "projects:remove-agent",
        "projects:list-chats",
        "projects:get-chat",
        "projects:search-chats",
        "projects:start-chat",
        "projects:set-chat-archived",
        "projects:set-chat-pinned",
        "projects:set-chat-runtime",
        "projects:list-activity",
        "projects:get-sharing",
        "projects:set-sharing",
        "projects:list-share-chats",
        "projects:leave",
        "projects:choose-folder",
    ],
    remote: &[
        "projects:list",
        "projects:get",
        "projects:create",
        "projects:update",
        "projects:set-provider-use",
        "projects:archive",
        "projects:restore",
        "projects:delete",
        "projects:add-folder",
        "projects:remove-folder",
        "projects:create-agent",
        "projects:update-agent",
        "projects:add-agent",
        "projects:set-agent-workspace",
        "projects:remove-agent",
        "projects:list-chats",
        "projects:get-chat",
        "projects:search-chats",
        "projects:start-chat",
        "projects:set-chat-archived",
        "projects:set-chat-pinned",
        "projects:set-chat-runtime",
        "projects:list-activity",
        "projects:get-sharing",
        "projects:set-sharing",
        "projects:list-share-chats",
        "projects:leave",
    ],
    events: &["projects:changed", "projects:chats-changed", "projects:activity-changed", "projects:sharing-changed"],
    register,
};

/// `TEARDOWN_ORDER.projects` of application-services.ts.
const TEARDOWN_ORDER: f64 = 103.8;

/// The one project app of the core (the project service and what other services read of it,
/// [`WorkflowApp::project_contexts`]).
pub(crate) struct Projects(pub(crate) Arc<WorkflowApp>);

/// The project app, made at the first ask of any group.
pub(crate) fn projects(context: &Context) -> Arc<Projects> {
    context.shared(|context| {
        let emitter = context.clone();
        Projects(WorkflowApp::new(WorkflowAppConfig {
            user_data: context.user_data.clone(),
            app_version: context.app_version.clone(),
            db: Arc::clone(&context.db),
            services: context.services.clone(),
            emit: Arc::new(move |event, payload| emitter.emit(event, payload)),
        }))
    })
}

const FIRST_PAUSE: Duration = Duration::from_secs(1);
const LONGEST_PAUSE: Duration = Duration::from_secs(60);

fn pause_before_try(tries: u32) -> Duration {
    FIRST_PAUSE.saturating_mul(2u32.saturating_pow(tries)).min(LONGEST_PAUSE)
}

fn register(registry: &mut Registry, context: &Context) {
    let app = Arc::clone(&projects(context).0);
    // `pickFolder`: one folder dialog of the app at a time, shared with the agent and channel folders.
    let picker = context.shared(|_| FolderPicker::default());
    let shell_services = context.services.clone();
    app.set_folder_picker(Arc::new(move |options: serde_json::Value| -> PickFuture {
        let picker = Arc::clone(&picker);
        let shell = shell_services.shell();
        Box::pin(async move { picker.pick(shell, options).await })
    }));
    // `setAgentProjectContextSource((agentId) => this.#contextOf(agentId))` (the project service's constructor), read
    // by the agent folders and the agent host (the agents' working directory, `crate::agent_wiring`);
    // `setAgentProjectContextSource(() => null)` when the projects stop. Marked ready once the projects are read, so
    // that a reader can tell "in no project" from "the projects are not read yet" (`ProjectContexts::is_ready`).
    let contexts = context.shared(|_| ProjectContexts::default());
    let source = app.project_contexts();
    contexts.set(Arc::new(move |agent_id: &str| source.agent_project_context(agent_id)));
    set_project_provider_use_source(Some(Arc::new(ProjectProviderUse(app.project_contexts()))));
    // `projectProvidersChanged: () => providerRuntimes.providerUseChanged()`.
    let admin = super::provider_admin::provider_admin(context);
    set_project_providers_changed(Some(Arc::new(move || {
        let admin = Arc::clone(&admin);
        tokio::spawn(async move { admin.provider_use_changed().await });
    })));
    wire_local_sharing(context, &app);
    codebot_workflow_app::register(registry, &app);
    // Electron starts the project service with the app (`projects.start()`), before the window asks for the list.
    let starting = Arc::clone(&app);
    let emitter = context.clone();
    let started_contexts = Arc::clone(&contexts);
    let start = tokio::spawn(async move {
        let mut tries = 0;
        let events = loop {
            match starting.start().await {
                Ok(events) => break events,
                Err(error) => tracing::warn!(message = %error.message, tries, "the projects did not start"),
            }
            tokio::time::sleep(pause_before_try(tries)).await;
            tries += 1;
        };
        started_contexts.mark_ready();
        for (event, payload) in events {
            emitter.emit(event, payload);
        }
    });
    // `remoteServers.on("projectEvent", forwardRemoteProjectEvent)`.
    let emitter = context.clone();
    context
        .services
        .server_events()
        .subscribe(move |name, args| {
            if name != "projectEvent" {
                return;
            }
            let Some(server_id) = args.get(0).and_then(serde_json::Value::as_str) else { return };
            if let Some((event, payload)) = codebot_workflow_app::projects::remote_project_event(server_id, &args[1]) {
                emitter.emit(event, payload);
            }
        })
        .keep();
    context.on_shutdown(TEARDOWN_ORDER, "the projects", move || async move {
        start.abort();
        app.stop();
        contexts.clear();
        set_project_provider_use_source(None);
        set_project_providers_changed(None);
    });
}

/// The sharing requests of the local server (`LocalProjectSharing`): the person at this computer acts as the server
/// owner. The share store and the rules are the host's (`codebot_host::api_routes::project_sharing`), the same that
/// answers the members; a change of a share also tells the app windows (`projects:sharing-changed`).
fn wire_local_sharing(context: &Context, app: &Arc<codebot_workflow_app::WorkflowApp>) {
    use codebot_workflow_app::fail::Failure;
    let host = super::host::app_host(context);
    let Some(sharing) = host.team_api().routes().project_sharing().cloned() else { return };
    let emitter = context.clone();
    sharing.subscribe(Box::new(move |change| {
        emitter.emit("projects:sharing-changed", serde_json::json!({ "serverId": "local", "projectId": change.project_id }));
    }));
    app.set_local_sharing(Arc::new(move |channel, payload| {
        let (host, sharing) = (Arc::clone(&host), Arc::clone(&sharing));
        Box::pin(async move {
            let actor = {
                let store = host.team_api().store();
                let owner = store.lock().list_members().ok().and_then(|members| {
                    members.iter().find(|member| member.role == codebot_team::auth::TeamRole::Owner).map(codebot_host::api_routes::project_sharing::Actor::of)
                });
                owner.unwrap_or_else(|| codebot_host::api_routes::project_sharing::Actor::plain("local-owner", true))
            };
            let id = || payload.as_str().map(str::to_owned).ok_or_else(|| Failure::text("Invalid project request."));
            let answer = match channel {
                "projects:get-sharing" => sharing.get_sharing(&actor, &id()?),
                "projects:set-sharing" => sharing.set_sharing(&actor, &payload).await,
                "projects:list-share-chats" => sharing.list_share_chats(&actor, &payload).await,
                "projects:leave" => sharing.leave(&actor, &id()?).await.map(|()| serde_json::Value::Null),
                other => return Err(Failure::text(format!("Unknown project channel {other}"))),
            };
            answer.map_err(|error| Failure::text(error.message))
        })
    }));
}

/// `setProjectProviderUseSource` and `setChatRuntimeSource` of the project service: the agent service reads the
/// projects' provider rules (the turn start, the account pool, the providers in use) and the runtime of a project chat.
struct ProjectProviderUse(codebot_workflow_app::ProjectContexts);

impl ProjectProviderUseSource for ProjectProviderUse {
    fn block(&self, agent_id: &str, provider: &str, account_id: Option<&str>, globally_on: bool) -> Option<String> {
        self.0.provider_block(agent_id, provider, account_id, globally_on)
    }

    fn forces_on(&self, agent_id: &str, provider: &str) -> bool {
        self.0.forces_on(agent_id, provider)
    }

    fn account_on(&self, agent_id: &str, provider: &str, account_id: &str) -> bool {
        self.0.account_on(agent_id, provider, Some(account_id))
    }

    fn chat_runtime(&self, agent_id: &str, task_id: &str) -> serde_json::Value {
        self.0.chat_runtime(agent_id, task_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_projects_are_read_again_after_growing_pauses() {
        let pauses: Vec<u64> = (0..8).map(|tries| pause_before_try(tries).as_secs()).collect();
        assert_eq!(pauses, [1, 2, 4, 8, 16, 32, 60, 60]);
        assert_eq!(pause_before_try(u32::MAX), LONGEST_PAUSE);
    }
}
