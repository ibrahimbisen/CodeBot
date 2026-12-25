//! `agent` (`IPC_ENDPOINTS.agent`), owner RT-WIRE3. Electron: `src/main/ipc/agent-handlers.ts` over `AgentService`
//! (`src/backend/agent-service.ts`).
//!
//! One `codebot_agent_host::AgentHost` per app ([`host`]; `backgroundProcesses` shares it): the app's data folder,
//! database and shared services, and the provider settings of the start (`providerUse`, the setup state). It is the
//! app's `AgentService` (`context.services.install_agents`). Its start (`AgentService.initialize`) runs at the first
//! renderer call of an agent channel; its stop is `TEARDOWN_ORDER.service` (110).
//!
//! The requests are channels whose handler the host has (`codebot_agent_host::agent_methods`). A part of the host
//! that adds a channel asks RT-WIRE3 to list it here (the test checks that each listed channel has its handler).
//!
//! How to add a channel: `crates/tauri-shell/tools/tauri-ipc.md`, "How to add a channel".
use super::{Context, Group};
use codebot_agent_host::host::HostHooks;
use codebot_agent_host::member_rules::MemberRules as _;
use codebot_agent_host::providers::runtime::ProviderRuntimeOptions;
use codebot_agent_host::{AgentHost, AgentHostConfig};
use codebot_bridge::server::Registry;
use serde_json::Value;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

pub const GROUP: Group = Group {
    name: "agent",
    requests: &[
        // status (AGENT-PROV)
        "agent:get-status",
        "agent:get-peer-messages",
        "agent:set-peer-messages",
        "agent:list-peer-agents",
        "agent:get-runtime-snapshot",
        "agent:list-models",
        // lifecycle (AGENT-STORE)
        "agent:list",
        "agent:update",
        "agent:set-avatar",
        "agent:delete",
        "agent:clear-context",
        "agent:delete-history",
        "agent:compact-context",
        "agent:list-installed-skills", // RT-WIRE3-B
        "agent:duplicate", // RT-WIRE3-B
        "agent:set-message-reaction", // RT-WIRE3-B
        "agent:withdraw-feedback", // RT-WIRE3-B
        "agent:save-profile", // RT-WIRE3-B
        "agent:generate-profile", // AGENT-MODEL
        "agent:ask-side-question", // AGENT-MODEL
        "agent:draft-git-text",
        "agent:create", // GAPS2
        "agent:save-skill-suggestion", // GAPS2
        "host:get-analytics", // GAPS2
        // channels (AGENT-TASKS)
        "agent:channels:read", // RT-WIRE3-B
        "agent:channels:list", // GAPS2 (markdown preview port, channel_store parity)
        "agent:channels:delete", // GAPS2 (channel_store parity, service-delete-channel)
        "agent:channels:delete-message", // GAPS2 (channel_store parity)
        "agent:channels:set-image", // GAPS2
        "agent:channels:clear-context", // GAPS2
        "agent:channels:compact-context", // AGENT-ROWS-2
        "agent:channels:compact-availability", // AGENT-ROWS-2
        "agent:channels:delete-history", // GAPS2
        "agent:channels:command", // COMMAND (ChannelService.apply)
        "agent:channels:set-people", // group chats (plan 020)
        "agent:channels:typing", // group chats (plan 020)
        "agent:channels:invites",
        "agent:channels:guests",
        "agent:channels:invitations",
        "agent:channels:server-guests",
        "agent:channels:guest-view",
        "agent:channels:visiting",
        // analytics (RT-WIRE3-B)
        "agent:get-analytics", // RT-WIRE3-B
        "agent:get-usage", // BOOT
        "agent:session-settings:read", // RT-WIRE3-B
        "agent:session-settings:set", // RT-WIRE3-B
        "agent:session-settings:reset", // RT-WIRE3-B
        "agent:steer-queued-message", // LAST2 (queue_steer)
        "agent:goal:get",
        "agent:goal:set",
        "agent:goal:update",
        "agent:goal:stop",
        "agent:goal:clear",
        "agent:checker:list",
        "agent:checker:start",
        "agent:checker:control",
        // conversation and delivery (RT-WIRE3)
        "agent:read-conversation",
        "agent:send-message",
        "agent:acknowledge-failed-turn",
        "agent:interrupt",
        "agent:stop-subagents",
        "agent:read-subagent-transcript",
        // attention (AGENT-ATTN)
        "agent:respond-to-prompt",
        "agent:respond-to-approval",
        "agent:read-pending-approval",
        "agent:list-pending-prompts",
        "agent:respond-to-browser-secret",
        "agent:respond-to-browser-takeover",
        // tasks (AGENT-TASKS)
        "agent:tasks:list",
        "agent:tasks:list-archived",
        "agent:tasks:read",
        "agent:tasks:read-page",
        "agent:tasks:read-around",
        "agent:tasks:start",
        "agent:tasks:run-queued-message",
        "agent:tasks:branch",
        "agent:tasks:stop",
        "agent:tasks:close",
        "agent:tasks:reopen",
        "agent:tasks:rename",
        "agent:tasks:delete",
        "agent:tasks:reads",
        "agent:tasks:mark-read",
        "agent:tasks:compact-context",
        // waits and pins (AGENT-TASKS)
        "agent:list-waits",
        "agent:cancel-wait",
        "agent:list-pinned-messages",
        "agent:set-message-pinned",
        // reads (AGENT-STORE)
        "agent:read-conversation-page",
        "agent:search-conversation-messages",
        "agent:search-conversation-files",
        "agent:open-message-link",
        "agent:paste-message-link",
        "agent:cancel-message-link",
        "agent:list-conversation-reads",
        "agent:mark-conversation-read",
        "agent:mark-conversation-unread",
        "agent:delete-conversation-message",
        "agent:read-chat-rewind",
        "agent:rewind-chat",
        "agent:undo-chat-rewind",
        // admin (AGENT-STORE)
        "agent:get-sidebar-layout",
        "agent:mutate-sidebar-layout",
        "agent:sidebar-pins:get",
        "agent:sidebar-pins:set",
        "agent:sidebar-pins:seed",
        "agent:sidebar-placements:get",
        "agent:sidebar-placements:set",
        "agent:sidebar-archive:get",
        "agent:sidebar-archive:set",
        "agent:hidden:list",
        "agent:hidden:set",
        "agent:notification-levels:list",
        "agent:notification-levels:set",
        // queue (AGENT-MAILBOX)
        "agent:list-queue",
        "agent:list-active-queues",
        "agent:cancel-queued-message",
        "agent:edit-queued-message",
        "agent:update-queued-message",
        "agent:reorder-queue",
    ],
    remote: crate::prefs::agent_remote::AGENT_ROUTED,
    events: &["agent:event"],
    register,
};

/// `TEARDOWN_ORDER.service`: the agent service stops after the parts that use it.
const TEARDOWN_ORDER: f64 = 110.0;

/// The places of an agent outside the agent service: the team roles of the host admin and the Library folders. Each
/// is found at the call (the shared services may not exist yet when the agent host is made).
struct AppAgentPlaces(Context);

impl codebot_agent_host::lifecycle::removal::AgentPlaces for AppAgentPlaces {
    fn copy_agent_access(&self, source_agent_id: &str, agent_id: &str) {
        let host = super::host::app_host(&self.0);
        let Some(server_id) = host.service.store().lock().identity().map(|identity| identity.server_id) else { return };
        let admin = super::host_admin::host_admin(&self.0);
        if admin.access().copy_agent(&server_id, source_agent_id, agent_id).is_err() {
            tracing::warn!("The duplicated agent's roles did not save.");
        }
    }

    fn remove_library_folders(&self, agent_id: &str) {
        if let Err(error) = super::storage::remove_agent_library_folders(&self.0, agent_id) {
            tracing::warn!(error = %error, "The Library folders of a deleted agent were not removed.");
        }
    }

    fn settle_library_folders(&self, agent_ids: &HashSet<String>, file_ids: &HashSet<String>) {
        if let Err(error) = super::storage::settle_library_folders(&self.0, agent_ids, file_ids) {
            tracing::warn!(error = %error, "The Library folders of deleted agents and files were not removed.");
        }
    }

    fn revoke_approval(&self, agent_id: &str, known_agent_ids: &[String]) -> Result<(), String> {
        crate::prefs::Prefs::shared(&self.0)
            .approval()
            .begin_delete(agent_id, known_agent_ids)
            .map_err(|failure| failure.to_string())
    }

    fn end_approval_delete(&self, agent_id: &str, remaining_agent_ids: &[String]) {
        if let Err(failure) = crate::prefs::Prefs::shared(&self.0).approval().end_delete(agent_id, remaining_agent_ids) {
            tracing::warn!(error = %failure, "The approval rule of a deleted agent was not removed.");
        }
    }

    fn workflows_of_agent(&self, agent_id: &str) -> Vec<String> {
        super::workflows::shared(&self.0).workflows_of_agent(agent_id).unwrap_or_default()
    }

    fn workflows_changed(&self, workflow_ids: &[String]) {
        let workflows = super::workflows::shared(&self.0);
        for workflow_id in workflow_ids {
            workflows.changed(workflow_id, None);
        }
    }
}

/// The app's agent host (one per app, [`Context::shared`]).
struct AppAgentHost(Arc<AgentHost>);

/// The agent host of the app: made once (the groups register one after the other), installed as the app's
/// `AgentService`. The first renderer call of an agent channel starts it (`HostHooks::start_on_first_call`: the
/// renderer reads the agents at its launch); a core without a renderer (a test) starts no provider.
pub fn host(context: &Context) -> Arc<AgentHost> {
    let made = context.shared(|context| {
        bring_tables(context);
        let host = AgentHost::with_hooks(config(context), hooks(context));
        context.services.install_agents(Arc::clone(&host) as Arc<dyn codebot_app_services::AgentService>);
        // The app's preference stores and the MCP access store behind the host's options (replyRule, workingStyle,
        // agent defaults, `mcpAgentAccess`).
        crate::agent_wiring::connect(&host, context);
        host.lifecycle().set_places(Arc::new(AppAgentPlaces(context.clone())));
        host.set_mcp_server_owners(Arc::new(AgentMcpServerOwners {
            owners: crate::channels::host::team_api_routes::mcp_server_owners(context),
            access: crate::channels::mcp_servers::mcp_access_store(context),
        }));
        host.set_member_rules(crate::member_rules::member_rules(context));
        let rules = crate::member_rules::member_rules(context);
        context.core.workspace.set_git_refusal(Arc::new(move |agent_id| rules.member_of_agent(agent_id).is_some()));
        let stopping = Arc::clone(&host);
        context.on_shutdown(TEARDOWN_ORDER, "the agent service", move || async move {
            let host = Arc::clone(&stopping);
            let stopped = stopping.run(move |_| async move { codebot_agent_host::startup::stop(&host).await }).await;
            if let Err(error) = stopped {
                tracing::warn!(error = %error.message, "The agent service did not stop in order.");
            }
        });
        AppAgentHost(host)
    });
    Arc::clone(&made.0)
}

struct AgentMcpServerOwners {
    owners: Arc<crate::agent_groups::mcp_owners::McpServerOwnersStore>,
    access: Arc<crate::agent_groups::mcp_access::McpAccessStore>,
}

impl codebot_agent_host::host::McpServerOwners for AgentMcpServerOwners {
    fn added_by(&self, mcp_server_id: &str, person_id: &str) -> bool {
        self.owners.added_by(mcp_server_id, person_id)
    }

    fn add(&self, mcp_server_id: &str, person_id: &str) -> Result<(), String> {
        self.owners.add(mcp_server_id, person_id).map_err(|failure| failure.to_string())
    }

    fn remove(&self, mcp_server_id: &str) -> Result<(), String> {
        self.owners.remove(mcp_server_id).map_err(|failure| failure.to_string())?;
        self.access.remove(mcp_server_id).map_err(|failure| failure.to_string())
    }
}

pub use codebot_agent_host::reply_notifications;

/// Starts the desktop notifications of agent replies (`notifyAgentEvent`): the shell gives the preference, the focus
/// and the way to show a notification (`codebot_agent_host::reply_notifications`).
pub fn watch_replies(
    context: &Context,
    ports: codebot_agent_host::reply_notifications::Ports,
) -> Arc<codebot_agent_host::reply_notifications::Pipeline> {
    let pipeline = codebot_agent_host::reply_notifications::install(&host(context), ports);
    let _ = reply_pipeline(context).set(Arc::clone(&pipeline));
    pipeline
}

/// The desktop notification pipeline of the app, once the shell started it (the push notifications ask it whether the
/// host computer shows an event).
pub struct ReplyPipeline(std::sync::OnceLock<Arc<codebot_agent_host::reply_notifications::Pipeline>>);

impl ReplyPipeline {
    fn set(&self, pipeline: Arc<codebot_agent_host::reply_notifications::Pipeline>) -> Result<(), ()> {
        self.0.set(pipeline).map_err(|_| ())
    }

    pub fn get(&self) -> Option<&Arc<codebot_agent_host::reply_notifications::Pipeline>> {
        self.0.get()
    }
}

pub fn reply_pipeline(context: &Context) -> Arc<ReplyPipeline> {
    context.shared(|_| ReplyPipeline(std::sync::OnceLock::new()))
}

fn config(context: &Context) -> AgentHostConfig {
    AgentHostConfig {
        user_data: context.user_data.clone(),
        home: agent_home(context).0,
        app_version: context.app_version.clone().unwrap_or_default(),
        db: Arc::clone(&context.db),
        services: context.services.clone(),
    }
}

fn agent_home(context: &Context) -> (PathBuf, bool) {
    crate::agent_groups::agent_home(&context.user_data, context.packaged)
}

/// The folder of the agents and of their shared files: `~/CodeBot`, or the own folder of a server on this computer.
pub(super) fn codebot_folder(context: &Context) -> PathBuf {
    match &context.local_server_child {
        Some(child) => child.agent_root.clone(),
        None => crate::agent_groups::codebot_root(&context.user_data, context.packaged),
    }
}

/// Up to version 0.81.35 a server on this computer kept the tables of its agents in the folder of the first server.
/// They come to its own folder, one time.
fn bring_tables(context: &Context) {
    let done = context.user_data.join("codebot-own-tables-v1");
    let Some(child) = context.local_server_child.as_ref().filter(|_| !done.exists()) else { return };
    let Ok(agents) = crate::app_config::load_agent_folders(&context.user_data.join("codebot.db")) else { return };
    let agents: Vec<String> = agents.into_keys().collect();
    let first = crate::agent_groups::codebot_root(&context.user_data, context.packaged);
    let copied = codebot_db::agent_tables::copy_tables(&first.join("Shared"), &child.agent_root.join("Shared"), &agents);
    match copied.map(|names| (names.len(), std::fs::write(&done, b""))) {
        Ok((count, _)) => tracing::info!(count, "The tables of this server are in its own folder."),
        Err(error) => tracing::warn!(%error, "The tables of this server were not copied to its own folder."),
    }
}

/// The provider settings of the start: `offProviders` and `installedCliProviders` (`providerUse`), the preferred
/// provider and model (`setupState`), and `developmentDefaults` (`appVariant === "dev"`).
fn hooks(context: &Context) -> HostHooks {
    let (off_providers, installed_cli_providers) = codebot_provider_admin::admin::read_provider_use(
        &context.user_data.join(codebot_provider_admin::admin::PROVIDER_USE_FILE),
    );
    let setup = crate::app_prefs::read_setup_state(context.preferences.folder()).unwrap_or(Value::Null);
    let text = |key: &str| setup.get(key).and_then(Value::as_str).map(str::to_string);
    HostHooks {
        providers: ProviderRuntimeOptions {
            off_providers,
            installed_cli_providers,
            preferred_provider: text("preferredProvider").unwrap_or_else(|| "codex".into()),
            preferred_model: text("preferredModel"),
            development_defaults: app_variant(context.packaged) == "dev",
            ..ProviderRuntimeOptions::default()
        },
        owner_member_id: Box::new(super::host::owner_member_id(context)),
        codebot_folder: context.local_server_child.as_ref().map(|child| child.agent_root.clone()),
        start_on_first_call: !agent_home(context).1,
        ..HostHooks::default()
    }
}

/// `readAppVariant(process.env.CODEBOT_APP_VARIANT, app.isPackaged)`.
fn app_variant(packaged: bool) -> String {
    match std::env::var("CODEBOT_APP_VARIANT").ok().as_deref() {
        Some(variant @ ("production" | "dev" | "preview")) => variant.to_owned(),
        _ if packaged => "production".to_owned(),
        _ => "dev".to_owned(),
    }
}

fn register(registry: &mut Registry, context: &Context) {
    codebot_agent_host::register_agent(registry, &host(context));
    route_other_servers(registry, context, GROUP.remote);
}

pub(super) fn route_other_servers(registry: &mut Registry, context: &Context, channels: &[&str]) {
    for channel in channels {
        let Some(local) = registry.handler(channel) else { continue };
        registry.register(channel, crate::prefs::agent_remote::wrapped(context.services.clone(), local));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn the_group_lists_the_agent_channels_of_the_host() {
        let answered: BTreeSet<&str> = codebot_agent_host::agent_methods().collect();
        let listed: BTreeSet<&str> = GROUP.requests.iter().copied().collect();
        let missing: Vec<_> = listed.difference(&answered).collect();
        assert!(missing.is_empty(), "listed without a handler in the host: {missing:?}");
        // A channel that a part of the host added since: listed here by RT-WIRE3 (`status/integration-health.md`).
        let unlisted: Vec<_> = answered.difference(&listed).collect();
        if !unlisted.is_empty() {
            eprintln!("agent channels of the host that the group does not list yet: {unlisted:?}");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_agents_know_the_owner_of_the_server() {
        let (context, _folder) = crate::channels::host::capability_guard::test_context();
        let agents = host(&context);
        let app = crate::channels::host::app_host(&context);
        assert_eq!(agents.owner_member_id(), None);

        app.service.store().lock().configure("Studio", "owner", "correct horse battery").expect("a server");
        let owner = app.service.store().lock().owner_member_id();
        assert!(owner.is_some());
        assert_eq!(agents.owner_member_id(), owner);
    }

    #[test]
    fn the_app_variant_is_the_one_of_electron() {
        if std::env::var_os("CODEBOT_APP_VARIANT").is_none() {
            assert_eq!(app_variant(false), "dev");
            assert_eq!(app_variant(true), "production");
        }
    }
}
