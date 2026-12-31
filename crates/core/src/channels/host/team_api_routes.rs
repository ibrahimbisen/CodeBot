//! The services of the Team API route groups of the Rust host (`codebot_host::api_routes`, owner SRV3): the
//! `TeamApiOptions` that `host-service.ts` passes to `TeamApiServer`, made from the app's Rust services. The host's
//! `app_host` installs them on its Team API ([`install`]); each port advertises its capabilities once installed.
//! A child module of `channels/host.rs` (`codebot_core::channels::host::team_api_routes`).
use std::sync::Arc;

use codebot_app_services::AppServices;
use codebot_connectors::error::ConnError;
use codebot_connectors::vault::inputs::{decode_save_input, decode_secret_request};
use codebot_connectors::vault::service::VaultService;
use codebot_host::api_routes::host_identity::TeamApiHostIdentity;
use codebot_host::api_routes::host_settings::{HostSetting, TeamApiHostSettings};
use codebot_host::api_routes::vault::TeamApiVault;
use codebot_host_admin::HostAdmin;
use codebot_host_admin::fail::Failure;
use codebot_host::api_routes::app_calls::{TeamAppCalls, TeamMemberPrefs};
use codebot_host::api_routes::{RouteServices, ServiceFailure};
use std::collections::HashSet;
use codebot_host::ports::BoxFuture;
use codebot_host::api_routes::push::{PushViewer, TeamLiveActivity, TeamPush};
use codebot_team::store::MemberSummary;
use codebot_agent_host::live_activity::{LiveActivityPorts, LiveActivityPush, LiveActivityShowsOf, LiveViewer};
use codebot_agent_host::push_notifications::{DESKTOP_USE_MS, GuestChat, GuestDoor, Later, PushNotifications, PushPorts, Sent, Viewer};
use codebot_agent_host::reply_notifications::content::Levels;
use serde_json::{Value, json};

use crate::channels::Context;

/// Installs the route services of the app on the host's Team API (`options.vault`, ...).
pub fn install(
    context: &Context,
    routes: &RouteServices,
    store: codebot_team::store::SharedTeamStore,
    service: Arc<codebot_host::service::HostService>,
) {
    routes.set_vault(Arc::new(VaultRoutes(Arc::clone(crate::channels::vault::connectors(context).vault()))));
    let voice_model = context.local_server_child.is_some();
    routes.set_host_settings(Arc::new(HostSettingsRoutes { admin: crate::channels::host_admin::host_admin(context), voice_model }));
    routes.set_host_identity(Arc::new(HostIdentityRoutes(context.services.clone())));
    // A local server child serves its own agents too; the phone routes need the app's agent host.
    let host = crate::channels::agent::host(context);
    let mut registry = codebot_bridge::server::Registry::new();
    codebot_agent_host::register_agent(&mut registry, &host);
    crate::channels::agent_memories::register_agent_data(&mut registry, context, crate::channels::agent_memories::GROUP.requests);
    crate::channels::agent_routines::register_routines(&mut registry, context, crate::channels::agent_routines::GROUP.requests);
    crate::channels::channel_memories::register(&mut registry, context);
    crate::channels::channel_routines::register(&mut registry, context);
    host.set_client_browser(routes.client_browser().clone());
    routes.set_chat_agents(Arc::new(AgentRoutes { host, registry }));
    let access = Arc::clone(crate::channels::host_admin::host_admin(context).access());
    let projects = Arc::clone(&crate::channels::projects::projects(context).0);
    let admin = crate::channels::host_admin::host_admin(context);
    let service_for_end = Arc::clone(&service);
    let sharing = codebot_host::api_routes::project_sharing::ProjectSharing::new(
        Arc::clone(admin.project_shares()),
        Arc::clone(admin.access()),
        Arc::clone(admin.audit()),
        store.clone(),
        Arc::new(SharingBackend { context: context.clone(), projects: Arc::clone(&projects), service }),
    );
    routes.set_project_sharing(Arc::clone(&sharing));
    let access_end = connect_access_end(&crate::channels::agent::host(context), &service_for_end, &sharing, admin.access());
    let access_changed = routes.access_notifier();
    admin.access().subscribe(Box::new(move |_, _| access_changed()));
    routes.set_agents(Arc::new(super::team_routes::AppAgents {
        services: context.services.clone(),
        access,
        admin: Some(admin),
        store: store.clone(),
        sharing: Some(Arc::clone(&sharing)),
        host: crate::channels::agent::host(context),
    }));
    routes.set_workflows(Arc::new(super::team_routes::AppWorkflows(crate::channels::workflows::shared(context))));
    {
        let observing = Arc::clone(&sharing);
        let events = routes.events().cloned();
        let relist = Arc::clone(&projects);
        let access_end_for_projects = Arc::clone(&access_end);
        let changed = routes.access_notifier();
        projects.set_observer(Arc::new(move |name, payload| {
            let sharing = Arc::clone(&observing);
            if name == "projects:changed" {
                // The index of the sharing rule follows the project list.
                let relist = Arc::clone(&relist);
                let sharing = Arc::clone(&sharing);
                let changed = Arc::clone(&changed);
                let ended = Arc::clone(&access_end_for_projects);
                let ticket = sharing.list_ticket();
                tokio::spawn(async move {
                    if let Ok(Value::Array(list)) = relist.answer_as("projects:list", &Value::Null, None, None).await {
                        follow_project_list_at(&sharing, ticket, &changed, &ended, &list);
                    }
                });
            }
            if let Some(events) = &events {
                codebot_host::api_routes::projects::send_project_event(events, name, &payload, Some(&sharing));
            }
        }));
        if let Some(events) = routes.events().cloned() {
            let sharing_events = Arc::clone(&sharing);
            sharing.subscribe(Box::new(move |change| {
                codebot_host::api_routes::projects::send_sharing_changed(&events, &sharing_events, change);
            }));
        }
    }
    let listing = Arc::clone(&projects);
    let startup = Arc::clone(&sharing);
    let startup_end = Arc::clone(&access_end);
    tokio::spawn(async move {
        let mut wait = LIST_RETRY_FIRST;
        let mut tries = 0u32;
        loop {
            let ticket = startup.list_ticket();
            match listing.answer_as("projects:list", &Value::Null, None, None).await {
                Ok(Value::Array(projects)) => {
                    if startup.set_projects_at(ticket, &projects) {
                        codebot_host::api_routes::projects::remember_owners(&projects);
                    }
                    startup.prune().await;
                    startup_end();
                    break;
                }
                Ok(_) => break,
                Err(_) => {
                    tries += 1;
                    if tries == 1 || tries % 10 == 0 {
                        tracing::warn!(tries, "the project list did not load; it is tried again");
                    }
                    tokio::time::sleep(wait).await;
                    wait = (wait * 2).min(LIST_RETRY_LAST);
                }
            }
        }
    });
    routes.set_app(Arc::new(AppCalls { context: context.clone(), projects }));
    routes.set_storage(crate::channels::storage::team_storage(context));
    routes.set_providers(Arc::new(Providers(crate::channels::provider_admin::provider_admin(context))));
    routes.set_provider_settings(Arc::new(ProviderSettings(context.clone())));
    routes.set_live_pages(Arc::new(LivePageRoutes(crate::channels::cloud_sync::app(context))));
    routes.set_velm(Arc::new(VelmRoutes(Arc::clone(&context.core.velm))));
    routes.set_voice_server(Arc::new(VoiceServerRoutes(crate::channels::voice::started(context))));
    let tools = crate::channels::remote_tools::remote_tools(context);
    tools.set_members(store.clone());
    audit_tools(context, &tools);
    let dev_servers = Arc::new(crate::channels::remote_tools::AppDevServers);
    tools.set_dev_servers(dev_servers.clone());
    routes.set_remote_tools(tools);
    routes.set_dev_servers(dev_servers);
    routes.set_machine_usage(crate::computer_usage::shared(context));
    routes.set_library_folders(crate::channels::storage::team_library_folders(context));
    routes.set_folders(Arc::new(Folders {
        agents: crate::channels::agent_folders::agent_folders(context),
        channels: crate::channels::channel_folders::channel_folders(context),
    }));
    routes.set_mcp_owners(Arc::new(McpOwners {
        owners: mcp_server_owners(context),
        access: crate::channels::mcp_servers::mcp_access_store(context),
        agent_access: Arc::clone(crate::channels::host_admin::host_admin(context).access()),
        store: store.clone(),
    }));
    routes.set_member_prefs(Arc::new(MemberPrefs {
        levels: crate::channels::servers::notification_levels(context),
        host: crate::channels::agent::host(context),
    }));
    routes.set_host_sign_ins(Arc::new(HostSignIns(context.services.clone())));
    routes.set_provider_accounts(Arc::new(HostProviderAccounts(context.services.clone(), crate::channels::agent::host(context))));
    routes.live_voice().set_app(Arc::new(LiveVoice(context.services.clone(), crate::channels::agent::host(context))));
    routes.set_agent_import(Arc::new(super::member_calls::MemberImport(crate::channels::agent_import::shared(context))));
    let transfer = crate::channels::instance_transfer::shared(context);
    routes.set_instance_transfer(Arc::new(super::member_calls::MemberTransfer(transfer)));
    routes.sign_in_relay().set_replay(Arc::new(RelayReplay));
    let relay = Arc::clone(routes.sign_in_relay());
    context.on_shutdown(RELAY_TEARDOWN_ORDER, "The sign-in relay", move || async move { relay.close() });
    routes.set_host_borrow(Arc::new(HostBorrowRoutes {
        borrow: crate::channels::host_borrow::service(context),
        machine: context.shared(|context| MachineLoad(codebot_os::machine::MachineSampler::new(context.user_data.clone()))),
    }));
    let agents = super::team_routes::AppAgents {
        services: context.services.clone(),
        access: Arc::clone(crate::channels::host_admin::host_admin(context).access()),
        admin: None,
        store: store.clone(),
        sharing: Some(Arc::clone(&sharing)),
        host: crate::channels::agent::host(context),
    };
    audit_chat_people(context, &crate::channels::agent::host(context), store.clone());
    if context.local_server_child.is_none() {
        codebot_agent_host::channels::invites::watch(&crate::channels::agent::host(context));
        codebot_agent_host::channels::guests::watch(&crate::channels::agent::host(context));
        codebot_agent_host::channels::visiting::watch(&crate::channels::agent::host(context));
        codebot_agent_host::channels::visiting_home::watch(&crate::channels::agent::host(context));
        routes.set_chat_invites();
    }
    let push = push_notifications(context);
    *push.ports.agents.write().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::new(agents));
    let _ = push.ports.session_use.set(Arc::clone(routes.session_use()));
    routes.set_push(Arc::new(PushRoutes(Arc::clone(&push.service))));
    routes.set_live_activity(Arc::new(LiveActivityRoutes(Arc::clone(&push.live))));
}

/// The end of access: every change of a share, of a member, of an access level or of the project list schedules a
/// sweep of the open work of the agent host (`codebot_agent_host::access_end`). Returns the hook for other changes.
pub fn connect_access_end(
    host: &Arc<codebot_agent_host::AgentHost>,
    service: &Arc<codebot_host::service::HostService>,
    sharing: &Arc<codebot_host::api_routes::project_sharing::ProjectSharing>,
    access: &Arc<codebot_host_admin::access::AgentAccessStore>,
) -> Arc<dyn Fn() + Send + Sync> {
    let ending = Arc::clone(host);
    let access_end: Arc<dyn Fn() + Send + Sync> = Arc::new(move || codebot_agent_host::access_end::schedule(&ending));
    service.on_access_end(Arc::clone(&access_end));
    let hook = Arc::clone(&access_end);
    sharing.subscribe(Box::new(move |_| hook()));
    let hook = Arc::clone(&access_end);
    access.subscribe(Box::new(move |_, _| hook()));
    access_end
}

/// The wait before the first new try of a project list that failed, and the longest wait.
const LIST_RETRY_FIRST: std::time::Duration = std::time::Duration::from_secs(1);
const LIST_RETRY_LAST: std::time::Duration = std::time::Duration::from_secs(60);

/// The project list changed: the index of the sharing rule follows it, the clients learn it, and the access end runs.
pub fn follow_project_list(
    sharing: &codebot_host::api_routes::project_sharing::ProjectSharing,
    changed: &Arc<dyn Fn() + Send + Sync>,
    ended: &Arc<dyn Fn() + Send + Sync>,
    list: &[Value],
) {
    follow_project_list_at(sharing, sharing.list_ticket(), changed, ended, list);
}

/// As `follow_project_list`, for a list that was read after `ticket` was taken. An older list changes nothing.
pub fn follow_project_list_at(
    sharing: &codebot_host::api_routes::project_sharing::ProjectSharing,
    ticket: u64,
    changed: &Arc<dyn Fn() + Send + Sync>,
    ended: &Arc<dyn Fn() + Send + Sync>,
    list: &[Value],
) {
    if sharing.set_projects_at(ticket, list) {
        changed();
        ended();
    }
}

/// The agent routes of the Team API over an agent host with its channels.
pub fn agent_routes(host: Arc<codebot_agent_host::AgentHost>, registry: codebot_bridge::server::Registry) -> Arc<dyn codebot_host::api_routes::agents::TeamAgentApi> {
    Arc::new(AgentRoutes { host, registry })
}

/// The agent list and the levels of the agents for the routes, over the app services and the share rule.
pub fn app_agents(
    services: AppServices,
    access: Arc<codebot_host_admin::access::AgentAccessStore>,
    store: codebot_team::store::SharedTeamStore,
    sharing: Arc<codebot_host::api_routes::project_sharing::ProjectSharing>,
    host: Arc<codebot_agent_host::AgentHost>,
) -> Arc<dyn codebot_host::api_routes::agent_view::TeamAgents> {
    Arc::new(super::team_routes::AppAgents { services, access, admin: None, store, sharing: Some(sharing), host })
}

/// The audit entries of the people of a group chat (`chat-person-added`, `chat-person-removed`): the agent host gives the
/// member ids, and the server audit log keeps the names that the team has now.
fn audit_chat_people(context: &Context, host: &Arc<codebot_agent_host::host::AgentHost>, store: codebot_team::store::SharedTeamStore) {
    let admin = crate::channels::host_admin::host_admin(context);
    let services = context.services.clone();
    host.services()
        .agent_events()
        .subscribe(move |name, args| {
            if name != codebot_agent_host::channels::apply::CHAT_AUDIT_EVENT {
                return;
            }
            let Some(entry) = args.get(0).cloned() else { return };
            let (admin, services, store) = (Arc::clone(&admin), services.clone(), store.clone());
            tokio::spawn(async move {
                let Some(server_id) = services.host().get_status().await.ok().and_then(|status| status["serverId"].as_str().map(str::to_string)) else {
                    return;
                };
                let guests = services.host().chat_guests(None, false).await;
                let named = |member: &Value| -> Value {
                    let id = member["id"].as_str().unwrap_or_default();
                    if let Some(guest) = guests.iter().find(|guest| guest["memberId"] == id) {
                        return json!({ "id": id, "name": guest["name"] });
                    }
                    let name = store.lock().member(id).map(|member| member.name.filter(|name| !name.trim().is_empty()).unwrap_or(member.username));
                    json!({ "id": id, "name": name.unwrap_or_else(|| id.to_string()) })
                };
                let changes = entry["changes"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|change| {
                        let mut change = change.clone();
                        change["member"] = named(&change["member"]);
                        (change, None)
                    })
                    .collect();
                let actor = named(&json!({ "id": entry["actor"]["id"] }));
                admin.audit().record(&server_id, &actor, changes);
            });
        })
        .keep();
}

fn audit_tools(context: &Context, tools: &codebot_host::remote_tools::RemoteTools) {
    let admin = crate::channels::host_admin::host_admin(context);
    let services = context.services.clone();
    let runtime = tokio::runtime::Handle::current();
    tools.set_recorder(Box::new(move |record| {
        let (admin, services) = (Arc::clone(&admin), services.clone());
        runtime.spawn(async move {
            let Some(server_id) = services.host().team_server_id().await else { return };
            let member = json!({ "id": record.member_id, "name": record.member_name });
            admin.audit().record(&server_id, &member, vec![(json!({ "kind": record.action.kind(), "member": member }), None)]);
        });
    }));
}

struct SharedPush {
    service: Arc<PushNotifications>,
    live: Arc<LiveActivityPush>,
    ports: Arc<AppPushPorts>,
}

fn push_notifications(context: &Context) -> Arc<SharedPush> {
    context.shared(|context| {
        let host = crate::channels::agent::host(context);
        let ports = Arc::new(AppPushPorts {
            services: context.services.clone(),
            levels: crate::channels::servers::notification_levels(context),
            agents: std::sync::RwLock::new(None),
            session_use: std::sync::OnceLock::new(),
            workflows: crate::channels::workflows::shared(context),
            pipeline: crate::channels::agent::reply_pipeline(context),
            host: Arc::clone(&host),
        });
        let service = PushNotifications::new(&host, tokio::runtime::Handle::current(), ports.clone(), &context.user_data);
        let live = LiveActivityPush::new(&host, tokio::runtime::Handle::current(), ports.clone(), &context.user_data);
        live.start();
        service.set_live_activities(Arc::new(LiveActivityShowsOf(Arc::downgrade(&live))));
        service.start();
        // `workflowNotices.on("notice", ...)`.
        let notices = Arc::downgrade(&service);
        ports
            .workflows
            .notices()
            .subscribe(move |name, args| {
                let Some(service) = notices.upgrade() else { return };
                if name != "notice" {
                    return;
                }
                for notice in args.as_array().into_iter().flatten() {
                    service.workflow_notice(notice);
                }
            })
            .keep();
        SharedPush { service, live, ports }
    })
}

struct AppPushPorts {
    services: AppServices,
    levels: Arc<codebot_servers::levels::AgentNotificationLevelStore>,
    agents: std::sync::RwLock<Option<Arc<super::team_routes::AppAgents>>>,
    session_use: std::sync::OnceLock<Arc<codebot_host::client_use::SessionUse>>,
    workflows: Arc<codebot_workflow_app::workflows::Workflows>,
    pipeline: Arc<crate::channels::agent::ReplyPipeline>,
    host: Arc<codebot_agent_host::host::AgentHost>,
}

impl AppPushPorts {
    fn agents(&self) -> Option<Arc<super::team_routes::AppAgents>> {
        self.agents.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    fn member(&self) -> impl Fn(&str) -> Option<codebot_team::store::MemberSummary> + '_ {
        move |member_id| self.agents().and_then(|agents| agents.store.lock().member(member_id))
    }
}

impl PushPorts for AppPushPorts {
    fn member_active(&self, member_id: &str) -> bool {
        self.member()(member_id).is_some_and(|member| !member.disabled)
    }

    fn member_name(&self, member_id: &str) -> Option<String> {
        let member = self.member()(member_id)?;
        member.name.filter(|name| !name.trim().is_empty()).or(Some(member.username))
    }

    /// `hiddenAgentIds(protocol, capabilities, memberId)`: the agents of a provider the peer does not know, and for a
    /// member who does not administer the server, the agents with access "none".
    fn hidden_agents(&self, member_id: &str, protocol: i64, agents: &[Value]) -> HashSet<String> {
        use codebot_host::api_routes::agent_view::{TeamAgents, is_peer_hidden_provider};
        let port = self.agents();
        let member = self.member()(member_id);
        let blocked = |agent_id: &str| match (&port, &member) {
            (Some(port), Some(member)) if !codebot_team::auth::can_administer_server(Some(member.role)) => {
                (port.has_access() && port.level(member_id, "member", agent_id) == "none") || port.scope(member_id, "member", agent_id).is_scoped()
            }
            (_, None) => true,
            _ => false,
        };
        agents
            .iter()
            .filter_map(|agent| {
                let id = agent.get("id")?.as_str()?;
                (is_peer_hidden_provider(agent.get("provider"), protocol) || blocked(id)).then(|| id.to_string())
            })
            .collect()
    }

    fn chat_open(&self, member_id: &str, agent_id: &str, thread_id: Option<&str>, agents: &[Value], sharing: bool) -> bool {
        use codebot_host::api_routes::agent_view::TeamAgents;
        use codebot_host::api_routes::scope_gate::{chat_in_agents, chat_open};
        let Some(port) = self.agents() else { return false };
        let Some(member) = self.member()(member_id) else { return false };
        if !sharing || codebot_team::auth::can_administer_server(Some(member.role)) || port.level(member_id, "member", agent_id) == "none" {
            return false;
        }
        let scope = port.scope(member_id, "member", agent_id);
        if !scope.is_scoped() {
            return false;
        }
        let dyn_port: Arc<dyn TeamAgents> = port.clone();
        let chat = thread_id.and_then(|thread| chat_in_agents(None, Some(&dyn_port), agents, agent_id, thread));
        chat_open(&scope, chat.as_ref())
    }

    fn member_levels(&self, member_id: &str) -> (Option<String>, Levels) {
        let owner = self.agents().and_then(|agents| agents.store.lock().owner_member_id());
        let mut key = member_id;
        if owner.as_deref() == Some(member_id)
            && self.levels.server_level(member_id).is_none()
            && self.levels.levels(member_id).is_empty()
        {
            key = codebot_servers::levels::OWNER_NOTIFICATION_KEY;
        }
        (self.levels.server_level(key), self.levels.levels(key).into_iter().collect())
    }

    fn last_use_elsewhere(&self, member_id: &str, session_id: &str) -> Option<u64> {
        self.session_use.get().and_then(|uses| uses.last_elsewhere(member_id, session_id))
    }

    /// `atHostComputer`: the owner uses this Mac (input in the last 30 seconds) and the app has the focus, or it shows
    /// a desktop notification of the event.
    fn at_host_computer<'a>(&'a self, member_id: &'a str, event: Option<&'a Value>) -> Later<'a, bool> {
        Box::pin(async move {
            let owner = self.agents().and_then(|agents| agents.store.lock().owner_member_id());
            if owner.as_deref() != Some(member_id) {
                return false;
            }
            let Some(pipeline) = self.pipeline.get().cloned() else { return false };
            let idle = tokio::task::spawn_blocking(codebot_os::idle::presence_seconds).await;
            match idle {
                Ok(Ok(seconds)) if seconds.saturating_mul(1_000) < DESKTOP_USE_MS => {}
                _ => return false,
            }
            if pipeline.app_focused() {
                return true;
            }
            let Some(event) = event.cloned() else { return false };
            let levels: Levels = self.levels.levels(codebot_servers::levels::OWNER_NOTIFICATION_KEY).into_iter().collect();
            let services = self.services.clone();
            self.host
                .run(move |_| async move { pipeline.desktop_shows(&services, &event, &levels).await })
                .await
                .unwrap_or(false)
        })
    }

    fn at_host_computer_for_people<'a>(&'a self, member_id: &'a str) -> Later<'a, bool> {
        Box::pin(async move {
            let owner = self.agents().and_then(|agents| agents.store.lock().owner_member_id());
            if owner.as_deref() != Some(member_id) {
                return false;
            }
            let Some(pipeline) = self.pipeline.get().cloned() else { return false };
            let idle = tokio::task::spawn_blocking(codebot_os::idle::presence_seconds).await;
            match idle {
                Ok(Ok(seconds)) if seconds.saturating_mul(1_000) < DESKTOP_USE_MS => {}
                _ => return false,
            }
            if pipeline.app_focused() {
                return true;
            }
            let services = self.services.clone();
            self.host.run(move |_| async move { pipeline.desktop_shows_people(&services).await }).await.unwrap_or(false)
        })
    }

    fn workflow_detail<'a>(&'a self, workflow_id: &'a str) -> Later<'a, Option<(Value, String)>> {
        Box::pin(async move {
            use codebot_host::api_routes::workflows::TeamWorkflows;
            let workflows = super::team_routes::AppWorkflows(Arc::clone(&self.workflows));
            let detail = workflows.call("workflows:get", json!({ "workflowId": workflow_id })).await.ok()?;
            if detail["needsNewerApp"] == Value::Bool(true) {
                return None;
            }
            let title = detail["summary"]["title"].as_str().unwrap_or_default().to_string();
            Some((detail["graph"].clone(), title))
        })
    }

    /// `#workflowAllows(viewer, graph, need)`.
    fn workflow_allows(&self, member_id: &str, protocol: i64, agents: &[Value], graph: &Value, need: &str) -> bool {
        use codebot_host::api_routes::agent_view::{TeamAgents, is_peer_hidden_provider, rank};
        let Some(member) = self.member()(member_id).filter(|member| !member.disabled) else { return false };
        let hidden = PushPorts::hidden_agents(self, member_id, protocol, agents);
        let known: HashSet<&str> = agents.iter().filter_map(|agent| agent.get("id")?.as_str()).collect();
        let admin = codebot_team::auth::can_administer_server(Some(member.role));
        let graph_agents = codebot_host::api_routes::workflows::graph_agent_ids(graph);
        let visible = graph_agents.iter().all(|id| !hidden.contains(id) && (admin || known.contains(id.as_str())))
            && graph["nodes"]
                .as_array()
                .into_iter()
                .flatten()
                .all(|node| !is_peer_hidden_provider(node["fields"].get("provider"), protocol));
        if !visible {
            return false;
        }
        if need == "view" {
            return true;
        }
        let Some(port) = self.agents() else { return true };
        let role = match member.role {
            codebot_team::auth::TeamRole::Owner => "owner",
            codebot_team::auth::TeamRole::Admin => "admin",
            _ => "member",
        };
        graph_agents.iter().all(|id| {
            let level = if port.has_access() { port.level(member_id, role, id) } else { "manage".to_string() };
            rank(&level) >= rank("chat")
        })
    }

    fn send(&self, request: Value) -> Sent<'_> {
        Box::pin(async move {
            let door = request.get("hostId").and_then(Value::as_str).map(str::to_string);
            let host_id = door.or_else(|| self.agents().and_then(|agents| agents.store.lock().identity()).map(|identity| identity.server_id));
            let Some(host_id) = host_id else {
                return Err(codebot_host::texts::text("error.auth.hostCredentialUnavailable"));
            };
            match self.services.account().send_push_notification(&host_id, request).await {
                Ok(outcome) if outcome == "gone" => Ok("gone"),
                Ok(outcome) if outcome == "unavailable" => Ok("unavailable"),
                Ok(_) => Ok("sent"),
                Err(error) => Err(error.to_string()),
            }
        })
    }
}

impl LiveActivityPorts for AppPushPorts {
    fn member_active(&self, member_id: &str) -> bool {
        PushPorts::member_active(self, member_id)
    }

    fn hidden_agents(&self, member_id: &str, protocol: i64, agents: &[Value]) -> HashSet<String> {
        PushPorts::hidden_agents(self, member_id, protocol, agents)
    }

    fn muted_chats(&self, member_id: &str) -> HashSet<String> {
        PushPorts::member_levels(self, member_id).1.into_iter().filter(|(_, level)| level == "nothing").map(|(id, _)| id).collect()
    }

    fn send(&self, push: Value) -> Sent<'_> {
        Box::pin(async move {
            let host_id = self.agents().and_then(|agents| agents.store.lock().identity()).map(|identity| identity.server_id);
            let Some(host_id) = host_id else {
                return Err(codebot_host::texts::text("error.auth.hostCredentialUnavailable"));
            };
            match self.services.account().send_live_activity_push(&host_id, push).await {
                Ok(outcome) if outcome == "gone" => Ok("gone"),
                Ok(outcome) if outcome == "unavailable" => Ok("unavailable"),
                Ok(_) => Ok("sent"),
                Err(error) => Err(error.to_string()),
            }
        })
    }
}

struct LiveActivityRoutes(Arc<LiveActivityPush>);

impl TeamLiveActivity for LiveActivityRoutes {
    fn register(&self, session_id: &str, viewer: PushViewer, body: &Value) -> Result<(), String> {
        let registration = codebot_agent_host::live_activity::read_registration(body)?;
        let viewer = LiveViewer {
            member_id: viewer.member_id,
            protocol: viewer.protocol,
            capabilities: viewer.capabilities.into_iter().collect(),
        };
        self.0.register(session_id, viewer, registration)
    }

    fn remove(&self, session_id: &str) {
        self.0.remove(session_id);
    }

    fn disconnected(&self, session_id: &str) {
        self.0.disconnected(session_id);
    }

    fn reconnected(&self, session_id: &str) {
        self.0.reconnected(session_id);
    }

    fn computer<'a>(&'a self, session_id: Option<&'a str>, viewer: PushViewer, body: &'a Value) -> codebot_host::ports::BoxFuture<'a, Value> {
        let viewer = LiveViewer {
            member_id: viewer.member_id,
            protocol: viewer.protocol,
            capabilities: viewer.capabilities.into_iter().collect(),
        };
        let text = |field: &str| body.get(field).and_then(Value::as_str).unwrap_or_default().to_string();
        let (server_id, name) = (text("serverId"), text("serverName"));
        Box::pin(async move { self.0.computer(session_id, viewer, &server_id, &name).await })
    }
}

struct PushRoutes(Arc<PushNotifications>);

pub fn guest_push(context: &Context) -> codebot_host::guest_chats::GuestPushFactory {
    let service = Arc::clone(&push_notifications(context).service);
    Arc::new(move |door: codebot_host::guest_chats::GuestDoorPush| {
        service.add_guest_door(&door.channel_id, GuestDoor { level: door.level, last_use: door.last_use });
        Arc::new(GuestPushRoutes { service: Arc::clone(&service), channel_id: door.channel_id, store: door.store }) as Arc<dyn TeamPush>
    })
}

struct GuestPushRoutes {
    service: Arc<PushNotifications>,
    channel_id: String,
    store: codebot_team::store::SharedTeamStore,
}

impl TeamPush for GuestPushRoutes {
    fn register(&self, session_id: &str, viewer: PushViewer, android: bool, value: &Value) -> bool {
        let Some(identity) = self.store.lock().identity() else { return false };
        if value.get("serverId").and_then(Value::as_str) != Some(identity.server_id.as_str()) {
            return false;
        }
        let guest = GuestChat { host_id: identity.server_id, channel_id: self.channel_id.clone() };
        let viewer = Viewer { member_id: viewer.member_id, protocol: viewer.protocol, capabilities: viewer.capabilities };
        self.service.register_guest(session_id, viewer, android, value, guest).is_ok()
    }

    fn remove(&self, session_id: &str) {
        self.service.remove(session_id);
    }

    fn set_thread_replies(&self, _session_id: &str, _replies: bool) {}

    fn disconnected(&self, session_id: &str) {
        self.service.disconnected(session_id);
    }

    fn reconnected(&self, session_id: &str) {
        self.service.reconnected(session_id);
    }

    fn computer_input(&self, session_id: &str, member_id: &str, idle_seconds: f64) -> bool {
        self.service.computer_input(session_id, member_id, idle_seconds)
    }

    fn leftover(&self, _member_id: &str, _event: &Value) {}
}

impl TeamPush for PushRoutes {
    fn register(&self, session_id: &str, viewer: PushViewer, android: bool, value: &Value) -> bool {
        let viewer = Viewer { member_id: viewer.member_id, protocol: viewer.protocol, capabilities: viewer.capabilities };
        self.0.register(session_id, viewer, android, value).is_ok()
    }

    fn remove(&self, session_id: &str) {
        self.0.remove(session_id);
    }

    fn set_thread_replies(&self, session_id: &str, replies: bool) {
        self.0.set_thread_replies(session_id, replies);
    }

    fn disconnected(&self, session_id: &str) {
        self.0.disconnected(session_id);
    }

    fn reconnected(&self, session_id: &str) {
        self.0.reconnected(session_id);
    }

    fn computer_input(&self, session_id: &str, member_id: &str, idle_seconds: f64) -> bool {
        self.0.computer_input(session_id, member_id, idle_seconds)
    }

    fn leftover(&self, member_id: &str, event: &Value) {
        self.0.leftover(member_id, event);
    }
}

/// The app's channels for the Team API routes (`codebot_host::api_routes::app_calls`): the channel handlers of the
/// app, called in this process for the local server; their events go to the app windows.
/// What project sharing reads of the app: the project chats, the agent lock, the approval setting, the screen policy.
struct SharingBackend {
    context: Context,
    projects: Arc<codebot_workflow_app::WorkflowApp>,
    service: Arc<codebot_host::service::HostService>,
}

impl codebot_host::api_routes::project_sharing::ProjectSharingBackend for SharingBackend {
    fn chat_refs<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<Vec<codebot_host::api_routes::project_sharing::ChatRef>, ServiceFailure>> {
        Box::pin(async move {
            let rows = self.projects.chat_refs(project_id).await.map_err(|failure| ServiceFailure::Failed(failure.message))?;
            Ok(rows.iter().filter_map(codebot_host::api_routes::project_sharing::ChatRef::of).collect())
        })
    }

    fn read_chats<'a>(
        &'a self,
        channel: &'a str,
        payload: Value,
        readable: codebot_host::api_routes::project_sharing::Readable,
    ) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
        Box::pin(async move {
            self.projects
                .answer_readable(channel, &payload, readable)
                .await
                .map_err(|failure| ServiceFailure::Failed(failure.message))
        })
    }

    fn lock_enforced(&self, agent_id: &str, project: &Value) -> bool {
        let agent = json!({ "id": agent_id });
        codebot_workspace_app::agent_folders::lock_enforced(&agent, Some(project))
    }

    fn auto_approves(&self, agent_id: &str) -> bool {
        let Ok(store) = crate::channels::agent::host(&self.context).store() else { return false };
        let known: Vec<String> =
            store.list().iter().filter_map(|agent| agent.get("id").and_then(Value::as_str).map(str::to_owned)).collect();
        crate::prefs::Prefs::shared(&self.context).approval().auto_approves(agent_id, &known).unwrap_or(false)
    }

    fn remote_screen_all_members(&self) -> bool {
        self.service
            .get_remote_control_policy()
            .ok()
            .and_then(|policy| policy.get("access").and_then(Value::as_str).map(|access| access == "members"))
            .unwrap_or(false)
    }
}

pub struct AppCalls {
    context: Context,
    projects: Arc<codebot_workflow_app::WorkflowApp>,
}

fn exclusions_of(payload: &Value) -> Value {
    payload.get("exclusions").filter(|value| value.is_object()).cloned().unwrap_or_else(|| json!({}))
}

fn rpc_failure(error: codebot_bridge::protocol::RpcError) -> ServiceFailure {
    if error.code == codebot_bridge::protocol::code::INVALID_PARAMS {
        ServiceFailure::Input(error.message)
    } else {
        ServiceFailure::Failed(error.message)
    }
}

async fn call_local(context: &Context, channel: &str, payload: Value) -> Result<Value, ServiceFailure> {
    let Some(registry) = crate::agent_wiring::app_registry(context) else {
        return Err(ServiceFailure::Failed(format!("The app does not answer {channel} yet.")));
    };
    let (events, mut received) = codebot_bridge::server::EventSink::channel(64);
    let windows = context.clone();
    tokio::spawn(async move {
        while let Some(outgoing) = received.recv().await {
            if let codebot_bridge::protocol::Outgoing::Event { event, payload } = outgoing {
                windows.emit(&event, payload);
            }
        }
    });
    let mut params = json!({ "serverId": "local" });
    // The Claude compaction size takes `null` as a value (the default size), so its payload stays.
    if !payload.is_null() || channel == "host-admin:set-claude-compact-window" {
        params["payload"] = payload;
    }
    registry.call_in_process(channel, params, events).await.map_err(rpc_failure)
}

impl TeamAppCalls for AppCalls {
    fn call<'a>(&'a self, channel: &'a str, payload: Value) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
        Box::pin(call_local(&self.context, channel, payload))
    }

    fn has(&self, channel: &str) -> bool {
        // The sharing channels are Team API only: they have no renderer channel.
        matches!(channel, "projects:get-sharing" | "projects:set-sharing" | "projects:list-share-chats" | "projects:leave")
            || codebot_messaging_app::FOR_ANOTHER_COMPUTER.contains(&channel)
            || codebot_connectors::FOR_ANOTHER_COMPUTER.contains(&channel)
            // The explorer's channels have no group module (`routes_remote`).
            || crate::channels::renderer_may_call(channel) || codebot_workspace::handlers::SCOPED_EXPLORER.contains(&channel)
    }

    fn call_for<'a>(
        &'a self,
        member: &'a MemberSummary,
        channel: &'a str,
        payload: Value,
    ) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
        Box::pin(super::member_calls::call(&self.context, member, channel, payload))
    }

    fn has_for_member(&self, channel: &str) -> bool {
        super::member_calls::has(channel)
    }

    fn workspace_file<'a>(
        &'a self,
        agent_id: &'a str,
        path: &'a str,
        exact_path: bool,
    ) -> BoxFuture<'a, Result<std::path::PathBuf, ServiceFailure>> {
        Box::pin(async move {
            let agents = self.context.services.agents();
            let not_file = codebot_host::texts::text("error.backend.workspacePathNotFile");
            let file = agents.resolve_local_workspace_file(agent_id, path, exact_path).await.map_err(|error| {
                if error.message == not_file { ServiceFailure::Conflict(error.message) } else { ServiceFailure::Failed(error.message) }
            })?;
            let agents_folder = agents.shared_root().await.ok().and_then(|root| root.parent().map(std::path::Path::to_path_buf));
            // An agent in a project keeps its private folder: its skills and its older files.
            let private = crate::channels::agent::host(&self.context).store().ok().and_then(|store| store.get(agent_id));
            let private = private.and_then(|agent| agent.get("workspacePath").and_then(Value::as_str).map(str::to_owned));
            let (user_data, agent_id) = (self.context.user_data.clone(), agent_id.to_owned());
            tokio::task::spawn_blocking(move || {
                let mut folders =
                    crate::app_config::load_agent_folders(&user_data.join("codebot.db")).map_err(|error| error.to_string())?;
                let mut folders = folders.remove(&agent_id).unwrap_or_default();
                folders.extend(private);
                let path = file["path"].as_str().unwrap_or_default();
                super::workspace_file::readable_file(&folders, &user_data, agents_folder.as_deref(), path)
                    .map_err(|error| codebot_bridge::protocol::RpcError::from(error).message)
            })
            .await
            .map_err(|error| ServiceFailure::Failed(error.to_string()))?
            .map_err(ServiceFailure::Failed)
        })
    }

    fn shared_file<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<std::path::PathBuf, ServiceFailure>> {
        Box::pin(async move {
            let not_files = ["error.backend.sharedPathIsFolder", "error.backend.sharedPathNotFile"];
            let file = self.context.services.agents().resolve_shared_file(path, false, false).await.map_err(|error| {
                if not_files.iter().any(|key| error.message == codebot_host::texts::text(key)) {
                    ServiceFailure::Conflict(error.message)
                } else {
                    ServiceFailure::Failed(error.message)
                }
            })?;
            Ok(std::path::PathBuf::from(file["path"].as_str().unwrap_or_default()))
        })
    }

    fn member_projects_root(&self) -> BoxFuture<'_, Option<std::path::PathBuf>> {
        Box::pin(async move {
            let shared = self.context.services.agents().shared_root().await.ok()?;
            Some(shared.parent()?.join("Member projects"))
        })
    }

    fn project_call<'a>(
        &'a self,
        channel: &'a str,
        payload: Value,
        owner_id: Option<String>,
        sender: Option<Value>,
    ) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
        Box::pin(async move {
            self.projects
                .answer_as(channel, &payload, owner_id, sender)
                .await
                .map_err(|failure| ServiceFailure::Failed(failure.message))
        })
    }
}

/// `options.agentNotificationLevels` (`codebot-agent-notification-levels-v2.json`) and `options.sidebarPins`
/// (`codebot-sidebar-pins-v1.json`), by the member id of the request.
pub struct MemberPrefs {
    levels: Arc<codebot_servers::levels::AgentNotificationLevelStore>,
    host: Arc<codebot_agent_host::AgentHost>,
}

fn level_failure(failure: codebot_servers::error::Failure) -> ServiceFailure {
    ServiceFailure::Failed(failure.to_string())
}

impl TeamMemberPrefs for MemberPrefs {
    fn levels(&self, member_id: &str, hidden: &HashSet<String>) -> Value {
        let hidden: Vec<String> = hidden.iter().cloned().collect();
        self.levels.snapshot(member_id, &hidden)
    }

    fn set_level<'a>(
        &'a self,
        member_id: &'a str,
        agent_id: &'a str,
        level: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), ServiceFailure>> {
        Box::pin(async move { self.levels.set(member_id, agent_id, level).await.map(|_| ()).map_err(level_failure) })
    }

    fn set_server_level<'a>(
        &'a self,
        member_id: &'a str,
        level: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), ServiceFailure>> {
        Box::pin(async move { self.levels.set_server(member_id, level).await.map(|_| ()).map_err(level_failure) })
    }

    fn pins<'a>(&'a self, member_id: &'a str, hidden: &'a HashSet<String>) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
        Box::pin(async move {
            let key = member_id.to_string();
            let hidden = hidden.clone();
            let answer = self
                .host
                .run(move |host| async move {
                    codebot_agent_host::admin::with_pins(&host, |pins| Ok(pins.snapshot(&key, &hidden)))
                })
                .await;
            match answer {
                Ok(Ok(value)) => Ok(value),
                Ok(Err(error)) | Err(error) => Err(ServiceFailure::Failed(error.message)),
            }
        })
    }

    fn set_pins<'a>(
        &'a self,
        member_id: &'a str,
        items: Value,
        hidden: &'a HashSet<String>,
        seed: bool,
    ) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
        Box::pin(async move {
            use codebot_agent_host::admin::sidebar_pins::parse_set_sidebar_pins_input;
            let parsed = parse_set_sidebar_pins_input(&items).map_err(|error| ServiceFailure::Input(error.message))?;
            let visible: Vec<_> =
                parsed.into_iter().filter(|pin| !(pin.kind == "agent" && hidden.contains(&pin.id))).collect();
            let key = member_id.to_string();
            let hidden = hidden.clone();
            let answer = self
                .host
                .run(move |host| async move {
                    codebot_agent_host::admin::with_pins(&host, |pins| {
                        if seed {
                            pins.seed(&key, &visible, &hidden)?;
                        } else {
                            pins.set(&key, &visible, &hidden)?;
                        }
                        Ok(pins.snapshot(&key, &hidden))
                    })
                })
                .await;
            match answer {
                Ok(Ok(value)) => Ok(value),
                Ok(Err(error)) | Err(error) => Err(ServiceFailure::Failed(error.message)),
            }
        })
    }

    fn placements<'a>(&'a self, member_id: &'a str) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
        Box::pin(async move {
            let key = member_id.to_string();
            let answer = self
                .host
                .run(move |host| async move {
                    codebot_agent_host::admin::with_placements(&host, |places| Ok(places.snapshot(&key)))
                })
                .await;
            match answer {
                Ok(Ok(value)) => Ok(value),
                Ok(Err(error)) | Err(error) => Err(ServiceFailure::Failed(error.message)),
            }
        })
    }

    fn archive<'a>(&'a self, member_id: &'a str) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
        Box::pin(async move {
            let key = member_id.to_string();
            let answer = self
                .host
                .run(move |host| async move {
                    codebot_agent_host::admin::with_archive(&host, |archive| Ok(archive.snapshot(&key)))
                })
                .await;
            match answer {
                Ok(Ok(value)) => Ok(value),
                Ok(Err(error)) | Err(error) => Err(ServiceFailure::Failed(error.message)),
            }
        })
    }

    fn set_archive<'a>(&'a self, member_id: &'a str, body: Value) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
        Box::pin(async move {
            use codebot_agent_host::admin::sidebar_archive::{OWNER_KEY, parse_set_sidebar_archive_input};
            let changes = parse_set_sidebar_archive_input(&body).map_err(|error| ServiceFailure::Input(error.message))?;
            let key = member_id.to_string();
            let answer = self
                .host
                .run(move |host| async move {
                    let saved = codebot_agent_host::admin::with_archive(&host, |archive| {
                        archive.apply(&key, &changes)?;
                        Ok(archive.snapshot(&key))
                    })?;
                    // The owner's window on this computer shares the `owner` key with the owner's other devices.
                    if key == OWNER_KEY {
                        host.forward_agent_event(codebot_agent_host::admin::archive_event(&saved));
                    }
                    Ok(saved)
                })
                .await;
            match answer {
                Ok(Ok(value)) => Ok(value),
                Ok(Err(error)) | Err(error) => Err(ServiceFailure::Failed(error.message)),
            }
        })
    }

    fn set_placements<'a>(
        &'a self,
        member_id: &'a str,
        body: Value,
    ) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
        Box::pin(async move {
            use codebot_agent_host::admin::sidebar_placements::parse_set_sidebar_placements_input;
            let placements =
                parse_set_sidebar_placements_input(&body).map_err(|error| ServiceFailure::Input(error.message))?;
            let key = member_id.to_string();
            let answer = self
                .host
                .run(move |host| async move {
                    let saved = codebot_agent_host::admin::with_placements(&host, |places| {
                        places.set(&key, placements)?;
                        Ok(places.snapshot(&key))
                    })?;
                    // The owner's window on this computer shares the `owner` key with the owner's other devices.
                    if key == codebot_agent_host::admin::sidebar_placements::OWNER_KEY {
                        let mut event = serde_json::json!({ "type": "sidebar-placements-changed" });
                        if let (Some(event), Some(saved)) = (event.as_object_mut(), saved.as_object()) {
                            event.extend(saved.clone());
                        }
                        host.forward_agent_event(event);
                    }
                    Ok(saved)
                })
                .await;
            match answer {
                Ok(Ok(value)) => Ok(value),
                Ok(Err(error)) | Err(error) => Err(ServiceFailure::Failed(error.message)),
            }
        })
    }
}

/// `options.agents` for the chat routes: the app's agent channels, called in the process with the local scope.
pub struct AgentRoutes {
    host: Arc<codebot_agent_host::AgentHost>,
    registry: codebot_bridge::server::Registry,
}

impl AgentRoutes {
    /// The chat routes of a host (the tests build one over their own agent host).
    pub fn new(host: Arc<codebot_agent_host::AgentHost>, registry: codebot_bridge::server::Registry) -> Self {
        Self { host, registry }
    }
}

fn agent_failure(error: codebot_bridge::protocol::RpcError) -> ServiceFailure {
    if error.code == codebot_bridge::protocol::code::INVALID_PARAMS {
        ServiceFailure::Input(error.message)
    } else {
        ServiceFailure::Failed(error.message)
    }
}

/// A failure of the agent service for a route: a refused payload is 400, a rejected queue edit 409.
fn agent_error(error: codebot_agent_host::error::AgentError) -> ServiceFailure {
    if error.name.as_deref() == Some(codebot_agent_host::mailbox::channels::QUEUE_EDIT_REJECTED) {
        ServiceFailure::Conflict(error.message)
    } else if error.invalid_params {
        ServiceFailure::Input(error.message)
    } else {
        ServiceFailure::Failed(error.message)
    }
}

fn service_failure(error: codebot_app_services::ServiceError) -> ServiceFailure {
    ServiceFailure::Failed(error.message)
}

impl codebot_host::api_routes::agents::TeamAgentApi for AgentRoutes {
    fn call<'a>(&'a self, channel: &'a str, payload: Value) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
        Box::pin(async move {
            // The renderer's event sink stays the host's sink (`remember` keeps the sink of each call).
            let events = match self.host.event_sink() {
                Some(sink) => sink,
                None => codebot_bridge::server::EventSink::channel(1).0,
            };
            let mut params = json!({ "serverId": "local" });
            if !payload.is_null() {
                params["payload"] = payload;
            }
            self.registry.call_in_process(channel, params, events).await.map_err(agent_failure)
        })
    }

    fn call_as<'a>(
        &'a self,
        channel: &'a str,
        payload: Value,
        caller: &'a codebot_host::api_routes::agents::Caller,
    ) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
        Box::pin(async move {
            use codebot_agent_host::{attention, conversation, delivery, lifecycle, reads};
            let member_id = caller.id.clone();
            let sender = caller.sender.clone();
            let owner = caller.owner();
            let from_chrome = caller.from_chrome;
            let from_other_device = caller.other_device;
            let privileged = caller.privileged();
            fn input<T>(result: codebot_agent_host::error::AgentResult<T>) -> Result<T, ServiceFailure> {
                result.map_err(|error| ServiceFailure::Input(error.message))
            }
            let answer = match channel {
                "agent:send-message" => {
                    let mut payload = payload;
                    let timezone = payload
                        .as_object_mut()
                        .and_then(|fields| fields.remove("timezone"))
                        .and_then(|value| value.as_str().map(str::to_string));
                    let parsed = delivery::SendMessageInput { from_other_device, ..input(delivery::parse_send_message(&payload))? };
                    self.host
                        .run(move |host| async move {
                            codebot_agent_host::startup::ready(&host).await;
                            delivery::send_message(&host, parsed, sender, timezone, from_chrome).await
                        })
                        .await
                }
                "agent:read-conversation" => {
                    let agent_id = payload.as_str().unwrap_or_default().to_string();
                    self.host.run(move |host| async move { conversation::read_for(&host, &agent_id, &member_id) }).await
                }
                "agent:read-conversation-page" => {
                    let exclusions = payload.get("exclusions").cloned().unwrap_or_else(|| json!({}));
                    let page = input(reads::parse_read_conversation_page(&payload))?;
                    self.host
                        .run(move |host| async move {
                            reads::read_page_for(&host, &page.agent_id, &member_id, &page.anchor, page.limit, &exclusions)
                        })
                        .await
                }
                "agent:steer-queued-message" => {
                    let parsed = input(codebot_agent_host::queue_steer::parse_steer_queued_message(&payload))?;
                    let steered = self
                        .host
                        .run(move |host| async move { codebot_agent_host::queue_steer::steer(&host, &parsed, false).await })
                        .await;
                    return match steered {
                        Ok(Ok(())) => Ok(Value::Null),
                        Ok(Err(failure)) if failure.unsupported => Err(ServiceFailure::Conflict(failure.message)),
                        Ok(Err(failure)) => Err(ServiceFailure::Failed(failure.message)),
                        Err(error) => Err(agent_error(error)),
                    };
                }
                "agent:list-conversation-reads" => {
                    let exclusions = exclusions_of(&payload);
                    self.host.run(move |host| async move { reads::list_reads(&host, &member_id, &exclusions) }).await
                }
                "agent:mark-conversation-read" => {
                    let exclusions = exclusions_of(&payload);
                    let (agent_id, through) = input(reads::parse_mark_conversation_read(&payload))?;
                    self.host
                        .run(move |host| async move {
                            reads::mark_read(&host, &agent_id, &member_id, through.as_deref(), &exclusions)
                        })
                        .await
                }
                "agent:mark-conversation-unread" => {
                    let exclusions = exclusions_of(&payload);
                    let agent_id = payload["agentId"].as_str().unwrap_or_default().to_string();
                    let from = match payload.get("fromMessageId") {
                        Some(_) => Some(input(reads::parse_mark_conversation_unread(&payload))?.1),
                        None => None,
                    };
                    self.host
                        .run(move |host| async move {
                            reads::mark_unread(&host, &agent_id, &member_id, from.as_deref(), &exclusions)
                        })
                        .await
                }
                "agent:set-message-reaction" => {
                    let parsed = input(lifecycle::reaction::parse(&payload))?;
                    self.host
                        .run(move |host| async move {
                            codebot_agent_host::startup::ready(&host).await;
                            lifecycle::reaction::set_message_reaction(&host, &parsed, sender).await.map(|()| Value::Null)
                        })
                        .await
                }
                "agent:create" => {
                    let welcome = payload.get("welcome").and_then(Value::as_bool).unwrap_or(false);
                    let parsed = input(lifecycle::inputs::parse_create_agent(&payload["input"]))?;
                    self.host
                        .run(move |host| async move {
                            codebot_agent_host::startup::ready(&host).await;
                            let configure = (!privileged).then(|| lifecycle::create::for_member(Arc::clone(&host), member_id));
                            lifecycle::create::create_agent(&host, &parsed, configure, None, sender, welcome)
                                .await
                                .map(Value::Object)
                        })
                        .await
                }
                "agent:create-routine" | "agent:update-routine" | "agent:channel-routines:create" | "agent:channel-routines:update" => {
                    use crate::agent_groups::routine_inputs::{self, Owner};
                    use codebot_agent_host::{channel_routines, routine_crud};
                    let creates = channel.ends_with("create-routine") || channel.ends_with(":create");
                    let of_channel = channel.starts_with("agent:channel-routines:");
                    let owner = if of_channel { Owner::Channel } else { Owner::Agent };
                    let parsed = if creates { routine_inputs::create(&payload, owner) } else { routine_inputs::update(&payload, owner) };
                    let parsed = parsed.map_err(ServiceFailure::Input)?;
                    let askers = if privileged { Vec::new() } else { vec![member_id] };
                    self.host
                        .run(move |host| async move {
                            let options = routine_crud::options_for(&host, Value::Null, askers);
                            match (of_channel, creates) {
                                (true, true) => channel_routines::create(&host, &parsed, &options),
                                (true, false) => channel_routines::update(&host, &parsed, &options),
                                (false, true) => routine_crud::create(&host, &parsed, &options),
                                (false, false) => routine_crud::update(&host, &parsed, &options),
                            }
                        })
                        .await
                }
                "agent:duplicate" => {
                    let parsed = input(lifecycle::duplicate::parse(&payload))?;
                    let request = lifecycle::duplicate::Request { member_id: (!privileged).then_some(member_id), ..parsed };
                    self.host.run(move |host| async move { lifecycle::duplicate::duplicate_requested(&host, &request).await }).await
                }
                "agent:delete-conversation-message" => {
                    use codebot_agent_host::reads::message_deletion;
                    let parsed = input(message_deletion::parse(&payload))?;
                    let delete_any = payload["deleteAny"] == Value::Bool(true);
                    self.host
                        .run(move |host| async move {
                            let access = message_deletion::Access { member_id: Some(&member_id), delete_any };
                            message_deletion::delete_conversation_message(&host, &parsed, access)
                                .await
                                .map(|()| Value::Null)
                                .map_err(message_deletion::Failure::into_error)
                        })
                        .await
                }
                "agent:stop-subagents" => {
                    use codebot_agent_host::subagent_control;
                    let (agent_id, task_ids) = input(subagent_control::parse_stop_subagents(&payload))?;
                    self.host
                        .run(move |host| async move {
                            subagent_control::stop(&host, &agent_id, &task_ids).await.map(|()| Value::Null)
                        })
                        .await
                }
                "agent:read-chat-rewind" | "agent:rewind-chat" | "agent:undo-chat-rewind" => {
                    use codebot_agent_host::{reads::message_deletion::Access, rewind};
                    let delete_any = payload["rewindAny"] == Value::Bool(true);
                    match channel {
                        "agent:read-chat-rewind" => {
                            let parsed = input(rewind::parse_read(&payload))?;
                            self.host
                                .run(move |host| async move {
                                    rewind::read(&host, &parsed, Access { member_id: Some(&member_id), delete_any }).await
                                })
                                .await
                        }
                        "agent:rewind-chat" => {
                            let parsed = input(rewind::parse_rewind(&payload))?;
                            self.host
                                .run(move |host| async move {
                                    rewind::rewind(&host, &parsed, Access { member_id: Some(&member_id), delete_any }).await
                                })
                                .await
                        }
                        _ => {
                            let parsed = input(rewind::parse_undo(&payload))?;
                            self.host
                                .run(move |host| async move {
                                    let access = Access { member_id: Some(&member_id), delete_any };
                                    rewind::undo(&host, &parsed, access).await.map(|()| Value::Null)
                                })
                                .await
                        }
                    }
                }
                "agent:respond-to-prompt" => {
                    let parsed = input(attention::parse_prompt_response(&payload))?;
                    self.host
                        .run(move |host| async move {
                            attention::respond_to_prompt_as(&host, &parsed, sender, privileged).map(|()| Value::Null)
                        })
                        .await
                }
                "agent:respond-to-approval" => {
                    let parsed = input(attention::parse_approval_response(&payload))?;
                    self.host
                        .run(move |host| async move {
                            attention::respond_to_approval_as(&host, &parsed, owner).map(|()| Value::Null)
                        })
                        .await
                }
                "agent:respond-to-browser-takeover" => {
                    let parsed = input(attention::parse_browser_takeover_response(&payload))?;
                    self.host
                        .run(move |host| async move {
                            attention::respond_to_browser_takeover(&host, &parsed, true).map(|()| Value::Null)
                        })
                        .await
                }
                "agent:edit-queued-message" => {
                    self.host
                        .run(move |host| async move {
                            codebot_agent_host::mailbox::channels::edit_as(&host, &payload, sender.as_ref())
                        })
                        .await
                }
                "agent:update-queued-message" => {
                    self.host
                        .run(move |host| async move {
                            codebot_agent_host::mailbox::channels::update_as(&host, &payload, sender.as_ref())
                        })
                        .await
                }
                "agent:tasks:start" => {
                    use codebot_agent_host::threads::{inputs, service};
                    let parsed = service::StartTaskInput { from_other_device, ..input(inputs::start(&payload))? };
                    self.host
                        .run(move |host| async move {
                            service::start_task(&host, parsed, sender.unwrap_or(Value::Null), None, from_chrome).await
                        })
                        .await
                }
                "agent:tasks:reads" => {
                    let exclusions = exclusions_of(&payload);
                    let agent_id = payload.as_str().or_else(|| payload["agentId"].as_str()).unwrap_or_default().to_string();
                    self.host
                        .run(move |host| async move {
                            codebot_agent_host::threads::service::list_task_reads(&host, &agent_id, &member_id, &exclusions)
                        })
                        .await
                }
                "agent:tasks:mark-read" => {
                    use codebot_agent_host::threads::{inputs, service};
                    let exclusions = exclusions_of(&payload);
                    let (task, through) = input(inputs::mark_read(&payload))?;
                    self.host
                        .run(move |host| async move {
                            service::mark_task_read(&host, &task.agent_id, &task.task_id, &through, &member_id, &exclusions)
                        })
                        .await
                }
                "agent:checker:start" => {
                    use codebot_agent_host::checkers;
                    let parsed = input(checkers::parse_start(&payload))?;
                    self.host
                        .run(move |host| async move {
                            codebot_agent_host::startup::ready(&host).await;
                            checkers::start(&host, parsed, sender, codebot_workflows::timer::system_clock())
                        })
                        .await
                }
                "agent:checker:control" => {
                    use codebot_agent_host::checkers;
                    let parsed = input(checkers::parse_control(&payload))?;
                    self.host
                        .run(move |host| async move {
                            Ok(checkers::control(&host, &parsed, sender, codebot_workflows::timer::system_clock()))
                        })
                        .await
                }
                "agent:tasks:branch" => {
                    use codebot_agent_host::threads::{inputs, service};
                    let parsed = input(inputs::branch(&payload))?;
                    self.host
                        .run(move |host| async move { service::branch_task(&host, &parsed, &member_id).await })
                        .await
                }
                _ => return self.call(channel, payload).await,
            };
            match answer {
                Ok(Ok(value)) => Ok(value),
                Ok(Err(error)) | Err(error) => Err(agent_error(error)),
            }
        })
    }

    fn channels<'a>(
        &'a self,
        op: &'a str,
        payload: Value,
        caller: &'a codebot_host::api_routes::agents::Caller,
    ) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
        Box::pin(async move {
            use codebot_agent_host::channels::{apply, images, people, service, store};
            let member_id = caller.id.clone();
            let person = json!({ "id": caller.id, "name": caller.name.clone().unwrap_or_else(|| "Team member".to_string()) });
            let answer = match op {
                "list" => {
                    self.host
                        .run(move |host| async move { store::store(&host).list(&member_id, false).map(Value::Array) })
                        .await
                }
                "get" => {
                    let channel_id = payload.as_str().unwrap_or_default().to_string();
                    self.host
                        .run(move |host| async move {
                            let channels = store::store(&host);
                            if !channels.exists(&channel_id)? {
                                return Ok(Value::Null);
                            }
                            channels.channel(&channel_id)
                        })
                        .await
                }
                "read" => {
                    let read = codebot_agent_host::channels::renderer::parse_channel_read(&payload)
                        .map_err(|error| ServiceFailure::Input(error.message))?;
                    // A chat of people answers only its people, from the moment they joined.
                    self.host
                        .run(move |host| async move { service::page_as(&host, &read.channel_id, read.before_sequence, Some(&member_id)) })
                        .await
                }
                "made" => {
                    let channel_id = payload.as_str().unwrap_or_default().to_string();
                    self.host
                        .run(move |host| async move { store::store(&host).made_by(&channel_id, &member_id).map(Value::Bool) })
                        .await
                }
                "message-authors" => {
                    let channel_id = payload.as_str().unwrap_or_default().to_string();
                    self.host
                        .run(move |host| async move {
                            let channels = store::store(&host);
                            if !channels.exists(&channel_id)? {
                                return Ok(Value::Array(Vec::new()));
                            }
                            let messages = channels.messages(&channel_id, None, None)?;
                            Ok(Value::Array(
                                messages
                                    .iter()
                                    .map(|message| json!({ "id": message.get("id"), "author": message.get("author"), "sequence": message.get("sequence") }))
                                    .collect(),
                            ))
                        })
                        .await
                }
                "delete-message" => {
                    let channel_id = payload["channelId"].as_str().unwrap_or_default().to_string();
                    let message_id = payload["messageId"].as_str().unwrap_or_default().to_string();
                    let delete_any = payload["deleteAny"] == Value::Bool(true);
                    self.host
                        .run(move |host| async move {
                            codebot_agent_host::channels::commands::delete_message(&host, &channel_id, &message_id, Some(member_id), delete_any).await.map(|()| Value::Null)
                        })
                        .await
                }
                "extent" => {
                    let channel_id = payload["channelId"].as_str().unwrap_or_default().to_string();
                    let before = payload["before"].as_i64().unwrap_or_default();
                    self.host
                        .run(move |host| async move {
                            let channels = store::store(&host);
                            let since = codebot_agent_host::channels::people::require_reader(&channels.channel(&channel_id)?, &member_id)?;
                            channels.older_extent_since(&channel_id, before, since)
                        })
                        .await
                }
                "may-read-thread" => {
                    let thread_id = payload.as_str().unwrap_or_default().to_string();
                    self.host
                        .run(move |host| async move { people::may_read_thread(&host, &thread_id, &member_id).map(Value::Bool) })
                        .await
                }
                "may-read-turn" => {
                    let turn_id = payload.as_str().unwrap_or_default().to_string();
                    self.host
                        .run(move |host| async move {
                            let thread = host.step_details().thread_of_turn(&turn_id).map_err(codebot_agent_host::error::AgentError::new)?;
                            match thread {
                                Some(thread) => people::may_read_thread(&host, &thread, &member_id).map(Value::Bool),
                                None => Ok(Value::Bool(true)),
                            }
                        })
                        .await
                }
                "may-read-request" => {
                    self.host
                        .run(move |host| async move {
                            match codebot_agent_host::attention::thread_id_for_request(&host, &payload)? {
                                Some(thread) => people::may_read_thread(&host, &thread, &member_id).map(Value::Bool),
                                None => Ok(Value::Bool(true)),
                            }
                        })
                        .await
                }
                "hidden-files" => {
                    self.host.run(move |host| async move { people::hidden_files(&host, &member_id).map(|ids| json!(ids)) }).await
                }
                "set-people" => {
                    let channel_id = payload["channelId"].as_str().unwrap_or_default().to_string();
                    let revision = payload["revision"].as_i64().unwrap_or(0);
                    let list = payload["people"].clone();
                    let talk = payload.get("talk").filter(|talk| !talk.is_null()).cloned();
                    self.host
                        .run(move |host| async move {
                            codebot_agent_host::channels::people::set_people(&host, person, &channel_id, revision, list, talk).await
                        })
                        .await
                }
                "typing" => {
                    let channel_id = payload["channelId"].as_str().unwrap_or_default().to_string();
                    let typing = payload["typing"].as_bool().unwrap_or(false);
                    self.host
                        .run(move |host| async move {
                            codebot_agent_host::channels::people::set_typing(&host, &channel_id, &member_id, typing).map(|()| json!({}))
                        })
                        .await
                }
                "invites" => {
                    let (channel_id, action) = codebot_agent_host::channels::invites::parse(&payload).map_err(|error| ServiceFailure::Input(error.message))?;
                    Ok(codebot_agent_host::channels::invites::act(&self.host, person, &channel_id, action).await)
                }
                "guests" => {
                    let (channel_id, action) = codebot_agent_host::channels::guests::parse(&payload).map_err(|error| ServiceFailure::Input(error.message))?;
                    Ok(codebot_agent_host::channels::guests::act(&self.host, person, &channel_id, action).await)
                }
                "invitations" => {
                    let (channel_id, action) = codebot_agent_host::channels::invitations::parse(&payload).map_err(|error| ServiceFailure::Input(error.message))?;
                    Ok(codebot_agent_host::channels::invitations::act(&self.host, person, &channel_id, action).await)
                }
                "visiting" => {
                    let (channel_id, action) = codebot_agent_host::channels::visiting::parse(&payload).map_err(|error| ServiceFailure::Input(error.message))?;
                    Ok(codebot_agent_host::channels::visiting::act(&self.host, person, &channel_id, action).await)
                }
                "visiting-picture" => {
                    let agent_id = payload["agentId"].as_str().unwrap_or_default().to_string();
                    let channel_id = payload["channelId"].as_str().map(str::to_string);
                    let file = codebot_agent_host::channels::visiting::picture(&self.host, &person, &agent_id, channel_id.as_deref()).await;
                    Ok(Ok(file.unwrap_or(Value::Null)))
                }
                "server-guests" => Ok(codebot_agent_host::channels::guests::server_guests(&self.host, &[member_id]).await),
                "guest-ids" => {
                    let ids = codebot_agent_host::channels::guests::guest_ids(&self.host, payload.as_str().unwrap_or_default()).await;
                    Ok(Ok(json!(ids)))
                }
                "leave" => {
                    let channel_id = payload.as_str().unwrap_or_default().to_string();
                    self.host.run(move |host| async move { people::drop_person(&host, person, &channel_id, &member_id).await.map(|()| json!({})) }).await
                }
                "command" => {
                    let mut input = apply::parse_command(&payload).map_err(|error| ServiceFailure::Input(error.message))?;
                    if let Some(closed) = payload.get("closedAgentIds") {
                        input["closedAgentIds"] = closed.clone();
                    }
                    if payload.get("noAgents") == Some(&Value::Bool(true)) {
                        input["noAgents"] = json!(true);
                    }
                    self.host.run(move |host| async move { apply::command(&host, input, person).await }).await
                }
                "image" => {
                    let channel_id = payload.as_str().unwrap_or_default().to_string();
                    self.host
                        .run(move |host| async move {
                            let channels = store::store(&host);
                            if !channels.exists(&channel_id)? {
                                return Ok(Value::Null);
                            }
                            let channel = channels.channel(&channel_id)?;
                            let root = host.store()?.channel_images_root().to_path_buf();
                            Ok(images::resolve(&root, &channel).map_or(Value::Null, |file| {
                                json!({ "path": file.path.to_string_lossy(), "mimeType": file.mime_type, "version": file.version })
                            }))
                        })
                        .await
                }
                _ => return Err(ServiceFailure::Failed(format!("Unknown channel operation {op}."))),
            };
            match answer {
                Ok(Ok(value)) => Ok(value),
                Ok(Err(error)) | Err(error) => Err(ServiceFailure::Failed(error.message)),
            }
        })
    }

    fn agent_for_request(&self, request_id: Value) -> BoxFuture<'_, Option<String>> {
        Box::pin(async move {
            self.host
                .run(move |host| async move { codebot_agent_host::attention::agent_id_for_request(&host, &request_id) })
                .await
                .ok()
                .flatten()
        })
    }

    fn resolve_avatar(&self, agent_id: String) -> BoxFuture<'_, Option<Value>> {
        Box::pin(async move { codebot_agent_host::lifecycle::service::resolve_avatar(&self.host, &agent_id).await })
    }

    fn prepare_attachment(
        &self,
        name: String,
        mime_type: String,
        bytes: Vec<u8>,
    ) -> BoxFuture<'_, Result<Value, ServiceFailure>> {
        Box::pin(async move {
            use codebot_agent_host::mailbox::{files::AttachmentData, service::prepare_uploaded_attachment};
            let file = AttachmentData { name, mime_type, bytes };
            let mut drafts = prepare_uploaded_attachment(&self.host, file)
                .await
                .map_err(|error| service_failure(error.into()))?;
            if drafts.is_empty() {
                return Err(ServiceFailure::Failed("The attachment was not prepared.".into()));
            }
            Ok(drafts.remove(0))
        })
    }

    fn discard_attachment(&self, id: String) -> BoxFuture<'_, Result<(), ServiceFailure>> {
        Box::pin(async move {
            let agents: &dyn codebot_app_services::AgentService = self.host.as_ref();
            agents.discard_draft_attachment(&id).await.map_err(service_failure)
        })
    }

    fn resolve_attachment(&self, id: String) -> BoxFuture<'_, Result<Option<Value>, ServiceFailure>> {
        Box::pin(async move {
            let agents: &dyn codebot_app_services::AgentService = self.host.as_ref();
            agents.resolve_attachment(&id).await.map_err(service_failure)
        })
    }

    fn attachment_owners(
        &self,
        id: String,
    ) -> BoxFuture<'_, Result<codebot_host::api_routes::agents::AttachmentOwners, ServiceFailure>> {
        Box::pin(async move {
            let (agents, channels, chats) = self
                .host
                .run(move |host| async move {
                    let (agents, channels) = host.mailbox().with(|mailbox| mailbox.attachment_owners(&id));
                    let chats = host.mailbox().with(|mailbox| mailbox.attachment_chats(&id));
                    let mains: std::collections::HashMap<String, String> = host
                        .store()
                        .map(|store| {
                            store
                                .list()
                                .into_iter()
                                .filter_map(|agent| Some((agent.get("id")?.as_str()?.to_string(), agent.get("threadId")?.as_str()?.to_string())))
                                .collect()
                        })
                        .unwrap_or_default();
                    let mut named = Vec::new();
                    for chat in chats {
                        match (chat.task_id, chat.thread_id) {
                            (Some(task), _) => named.push((chat.agent_id, Some(task))),
                            (None, None) => named.push((chat.agent_id, None)),
                            (None, Some(thread)) => {
                                if mains.get(&chat.agent_id) == Some(&thread) {
                                    named.push((chat.agent_id, None));
                                } else if let Ok(Some(task)) = codebot_agent_host::threads::tasks::task_for_thread(&host, &thread) {
                                    named.push((chat.agent_id, Some(task)));
                                }
                            }
                        }
                    }
                    (agents, channels, named)
                })
                .await
                .map_err(|error| ServiceFailure::Failed(error.message))?;
            Ok(codebot_host::api_routes::agents::AttachmentOwners { agents, channels, chats })
        })
    }

    fn attachment_channel_messages(&self, id: String) -> BoxFuture<'_, Result<Vec<(String, String)>, ServiceFailure>> {
        Box::pin(async move {
            self.host
                .run(move |host| async move { host.mailbox().with(|mailbox| mailbox.attachment_channel_messages(&id)) })
                .await
                .map_err(|error| ServiceFailure::Failed(error.message))
        })
    }

    fn preview_image(&self, path: String, mime_type: String) -> BoxFuture<'_, Option<(Vec<u8>, String)>> {
        static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
        Box::pin(async move {
            let _slot = SLOTS.acquire().await.ok()?;
            let read = move || codebot_agent_host::attachment_previews::preview(std::path::Path::new(&path), &mime_type);
            tokio::task::spawn_blocking(read).await.ok()?
        })
    }

    fn accept_with_phone(
        &self,
        request_id: Value,
        owner: bool,
        phone: Value,
    ) -> BoxFuture<'_, Result<(), ServiceFailure>> {
        Box::pin(async move {
            codebot_agent_host::attention::accept_with_phone(&self.host, &request_id, owner, phone)
                .map_err(|error| ServiceFailure::Failed(error.message))
        })
    }
}

/// `options.vault` (`VaultService`).
pub struct VaultRoutes(pub Arc<VaultService>);

fn failed(error: ConnError) -> ServiceFailure {
    ServiceFailure::Failed(error.message)
}

/// `parse(() => decode...(body))`: the text of the refusal.
fn input(error: ConnError) -> ServiceFailure {
    ServiceFailure::Input(error.message)
}

impl TeamApiVault for VaultRoutes {
    fn state(&self) -> Value {
        self.0.state()
    }

    fn reload(&self) -> BoxFuture<'_, Result<Value, ServiceFailure>> {
        Box::pin(async move { Ok(self.0.reload().await) })
    }

    fn save(&self, body: Value) -> BoxFuture<'_, Result<Value, ServiceFailure>> {
        Box::pin(async move {
            let save = decode_save_input(&body).map_err(input)?;
            self.0.save(save).await.map_err(failed)
        })
    }

    fn delete(&self, id: String) -> BoxFuture<'_, Result<Value, ServiceFailure>> {
        Box::pin(async move { self.0.delete(id).await.map_err(failed) })
    }

    fn reveal(&self, body: Value) -> Result<String, ServiceFailure> {
        let request = decode_secret_request(&body).map_err(input)?;
        self.0.reveal(&request).map_err(failed)
    }

    fn reset(&self) -> BoxFuture<'_, Result<Value, ServiceFailure>> {
        Box::pin(async move { self.0.reset().await.map_err(failed) })
    }

    fn codes(&self) -> BoxFuture<'_, Result<Value, ServiceFailure>> {
        Box::pin(async move { Ok(self.0.codes()) })
    }

    fn import_csv(&self, csv: String) -> BoxFuture<'_, Result<Value, ServiceFailure>> {
        Box::pin(async move { self.0.import_csv(csv).await.map_err(failed) })
    }
}

/// `admin.timezone`, `admin.personality`, `admin.turnLimits`, `admin.voiceModel`, `admin.signalHome`: the local
/// branches of the `host-admin:*` channels (the same stores and services, the same parsers).
pub struct HostSettingsRoutes {
    pub admin: Arc<HostAdmin>,
    /// `voiceModel` is passed only in server mode or by a local server child (`application-services.ts`).
    pub voice_model: bool,
}

impl HostSettingsRoutes {
    async fn local(&self, channel: &str, payload: Option<Value>) -> Result<Value, ServiceFailure> {
        let mut params = json!({ "serverId": codebot_host_admin::LOCAL_SERVER_ID });
        if let Some(payload) = payload {
            params["payload"] = payload;
        }
        self.admin.call(channel, &params).await.map_err(|failure: Failure| {
            if failure.invalid { ServiceFailure::Input(failure.message) } else { ServiceFailure::Failed(failure.message) }
        })
    }
}

impl TeamApiHostSettings for HostSettingsRoutes {
    fn has(&self, setting: HostSetting) -> bool {
        setting != HostSetting::VoiceModel || self.voice_model
    }

    fn get(&self, setting: HostSetting) -> BoxFuture<'_, Result<Value, ServiceFailure>> {
        let channel = match setting {
            HostSetting::Timezone => "host-admin:get-timezone",
            HostSetting::Personality => "host-admin:get-personality",
            HostSetting::TurnLimits => "host-admin:get-turn-limits",
            HostSetting::VoiceModel => "host-admin:get-voice-model",
            HostSetting::SignalHome => "host-admin:get-signal-home",
        };
        Box::pin(self.local(channel, None))
    }

    fn set(&self, setting: HostSetting, input: Option<Value>) -> BoxFuture<'_, Result<Value, ServiceFailure>> {
        let channel = match setting {
            HostSetting::Timezone => "host-admin:set-timezone",
            HostSetting::Personality => "host-admin:set-personality",
            HostSetting::TurnLimits => "host-admin:set-turn-limits",
            HostSetting::VoiceModel => "host-admin:change-voice-model",
            HostSetting::SignalHome => "host-admin:set-signal-home",
        };
        Box::pin(async move {
            match self.local(channel, input).await {
                // `SignalHomeUnknownError` is answered as a refused choice (400).
                Err(ServiceFailure::Failed(message)) if message == codebot_host_admin::texts::SIGNAL_HOME_UNKNOWN => {
                    Err(ServiceFailure::Input(message))
                }
                answer => answer,
            }
        })
    }
}


/// `admin.identity`: `updateIdentity` of the app's host (`parseHostIdentity` of the IPC inputs first).
pub struct HostIdentityRoutes(pub AppServices);

impl TeamApiHostIdentity for HostIdentityRoutes {
    fn update_identity(&self, input: Value) -> BoxFuture<'_, Result<(), ServiceFailure>> {
        Box::pin(async move {
            let parsed = codebot_host_admin::identity::parse_host_identity(Some(&input))
                .map_err(|failure| ServiceFailure::Input(failure.message))?;
            self.0.host().update_identity(parsed.to_host()).await.map_err(|error| ServiceFailure::Failed(error.message))?;
            Ok(())
        })
    }
}

/// The one MCP server owners store of the app (`<data>/codebot-mcp-server-owners-v1.json`).
pub fn mcp_server_owners(context: &Context) -> Arc<crate::agent_groups::mcp_owners::McpServerOwnersStore> {
    context.shared(|context| crate::agent_groups::mcp_owners::McpServerOwnersStore::new(&context.user_data))
}

/// `#mcpServerOwners()`: the owners, the MCP access and the agent access roles of the team.
struct McpOwners {
    owners: Arc<crate::agent_groups::mcp_owners::McpServerOwnersStore>,
    access: Arc<crate::agent_groups::mcp_access::McpAccessStore>,
    agent_access: Arc<codebot_host_admin::access::AgentAccessStore>,
    store: codebot_team::store::SharedTeamStore,
}

impl codebot_host::api_routes::admin_tools::TeamMcpOwners for McpOwners {
    fn public_address<'a>(&'a self, url: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            codebot_mcp::net::reaches_only_public_addresses(url, &codebot_mcp::net::system_address_lookup()).await
        })
    }

    fn level(&self, mcp_server_id: &str, member_id: &str) -> String {
        use crate::agent_groups::mcp_access::rank;
        if self.owners.added_by(mcp_server_id, member_id) {
            return "manage".to_string();
        }
        let access = self.access.get(mcp_server_id);
        let server_id = self.store.lock().identity().map(|identity| identity.server_id);
        let roles = match server_id.map(|id| self.agent_access.levels(&id)) {
            Some(codebot_host_admin::access::Levels::Open(state)) => state.roles,
            _ => Vec::new(),
        };
        let mut level = access.everyone.clone();
        for role in &roles {
            if level == "manage" {
                break;
            }
            if !role.member_ids.iter().any(|id| id == member_id) {
                continue;
            }
            if let Some((_, granted)) = access.roles.iter().find(|(id, _)| *id == role.id)
                && rank(granted) > rank(&level)
            {
                level = granted.clone();
            }
        }
        level
    }

    fn add<'a>(&'a self, mcp_server_id: &'a str, member_id: &'a str) -> BoxFuture<'a, Result<(), ServiceFailure>> {
        Box::pin(async move {
            let (owners, id, member) = (Arc::clone(&self.owners), mcp_server_id.to_string(), member_id.to_string());
            tokio::task::spawn_blocking(move || owners.add(&id, &member))
                .await
                .map_err(|error| ServiceFailure::Failed(error.to_string()))?
                .map_err(|failure| ServiceFailure::Failed(failure.to_string()))
        })
    }

    fn remove<'a>(&'a self, mcp_server_id: &'a str) -> BoxFuture<'a, Result<(), ServiceFailure>> {
        Box::pin(async move {
            let (owners, access, id) = (Arc::clone(&self.owners), Arc::clone(&self.access), mcp_server_id.to_string());
            tokio::task::spawn_blocking(move || {
                owners.remove(&id).map_err(|failure| failure.to_string())?;
                access.remove(&id).map_err(|failure| failure.to_string())
            })
            .await
            .map_err(|error| ServiceFailure::Failed(error.to_string()))?
            .map_err(ServiceFailure::Failed)
        })
    }

    fn sign_in_key(&self, url: &str) -> String {
        codebot_mcp::probe::mcp_oauth_account_key(url).unwrap_or_else(|| url.to_string())
    }
}

/// `admin.folders` and `admin.channelFolders`.
struct Folders {
    agents: Arc<codebot_workspace_app::agent_folders::AgentFolders>,
    channels: Arc<codebot_workspace_app::channel_folders::ChannelFolders>,
}

fn folder_input(error: codebot_app_services::ServiceError) -> ServiceFailure {
    ServiceFailure::Input(error.message)
}

fn folder_failure(error: codebot_app_services::ServiceError) -> ServiceFailure {
    ServiceFailure::Failed(error.message)
}

impl codebot_host::api_routes::folders::TeamFolders for Folders {
    fn agent_folders<'a>(
        &'a self,
        op: codebot_host::api_routes::folders::FolderOp,
        body: Value,
    ) -> BoxFuture<'a, Result<Option<Value>, ServiceFailure>> {
        use codebot_host::api_routes::folders::FolderOp;
        use codebot_workspace_app::{agent_folders::FOLDER_NAME_TAKEN_CODE, inputs};
        Box::pin(async move {
            let folders = &self.agents;
            let answer = match op {
                FolderOp::Read => {
                    let agent_id = body["agentId"].as_str().unwrap_or_default().to_string();
                    folders.list(&agent_id).await
                }
                FolderOp::Add => {
                    let input = inputs::add_agent_folder(Some(&body)).map_err(folder_input)?;
                    folders.add(&input.agent_id, &input.path, input.replace.as_deref()).await
                }
                FolderOp::Remove | FolderOp::Exclude | FolderOp::Include => {
                    let input = inputs::agent_folder(Some(&body)).map_err(folder_input)?;
                    match op {
                        FolderOp::Remove => folders.remove(&input.agent_id, &input.path).await,
                        FolderOp::Exclude => folders.exclude(&input.agent_id, &input.path).await,
                        _ => folders.include(&input.agent_id, &input.path).await,
                    }
                }
                FolderOp::Browse => {
                    let input = inputs::browse_agent_folders(Some(&body)).map_err(folder_input)?;
                    return Ok(folders.browse(input.path.as_deref()).await);
                }
                FolderOp::Create => {
                    let input = inputs::create_host_folder(Some(&body)).map_err(folder_input)?;
                    return folders.create_folder(&input.path, &input.name).await.map(Some).map_err(|error| {
                        match error.reference.as_deref() {
                            Some(FOLDER_NAME_TAKEN_CODE) => ServiceFailure::Conflict(error.message),
                            Some(_) => ServiceFailure::Input(error.message),
                            None => ServiceFailure::Failed(error.message),
                        }
                    });
                }
            };
            answer.map(Some).map_err(folder_failure)
        })
    }

    fn channel_folders<'a>(
        &'a self,
        op: codebot_host::api_routes::folders::FolderOp,
        body: Value,
    ) -> BoxFuture<'a, Result<Option<Value>, ServiceFailure>> {
        use codebot_host::api_routes::folders::FolderOp;
        use codebot_workspace_app::inputs;
        Box::pin(async move {
            let folders = &self.channels;
            let answer = match op {
                FolderOp::Read => {
                    let channel_id = body["channelId"].as_str().unwrap_or_default().to_string();
                    folders.list(&channel_id).await
                }
                FolderOp::Add => {
                    let input = inputs::channel_folder(Some(&body)).map_err(folder_input)?;
                    folders.add(&input.channel_id, &input.path).await
                }
                FolderOp::Remove => {
                    let input = inputs::channel_folder(Some(&body)).map_err(folder_input)?;
                    folders.remove(&input.channel_id, &input.path).await
                }
                FolderOp::Browse | FolderOp::Create | FolderOp::Exclude | FolderOp::Include => {
                    let input = inputs::browse_channel_folders(Some(&body)).map_err(folder_input)?;
                    return Ok(self.agents.browse(input.path.as_deref()).await);
                }
            };
            answer.map(Some).map_err(folder_failure)
        })
    }

    fn has_channel<'a>(&'a self, channel_id: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(async move { self.channels.require_channel(channel_id).await.is_ok() })
    }
}

/// `admin.providers` of the host: the provider administration of the app.
struct Providers(Arc<codebot_provider_admin::admin::ProviderAdmin>);

static PROVIDER_LISTS: codebot_host::api_routes::providers::ProviderLists = codebot_host::api_routes::providers::ProviderLists {
    agent: &codebot_provider_admin::providers::AGENT_PROVIDERS,
    managed: &codebot_provider_admin::providers::MANAGED_RUNTIME_PROVIDERS,
    tool_runtimes: &codebot_provider_admin::providers::MANAGED_TOOL_RUNTIMES,
    key_only: &codebot_provider_admin::providers::KEY_ONLY_PROVIDERS,
    installers: &codebot_provider_admin::providers::INSTALLER_PROVIDERS,
};

/// A failure of the provider service: 409 with its redacted text (`redactText(error.message)`).
fn provider_conflict(failure: impl Into<codebot_provider_admin::failure::Failure>) -> ServiceFailure {
    ServiceFailure::Conflict(codebot_provider_admin::secrets::redact(&failure.into().message))
}

fn provider_input(failure: codebot_provider_admin::failure::Failure) -> ServiceFailure {
    ServiceFailure::Input(failure.message)
}

impl Providers {
    fn credential_change(
        &self,
        work: impl FnOnce() -> codebot_provider_admin::failure::Result<()> + Send + 'static,
    ) -> codebot_app_services::agents::CredentialChange {
        Box::pin(async move { codebot_provider_admin::archive::blocking(work).await.map_err(Into::into) })
    }
}

impl codebot_host::api_routes::providers::TeamProviders for Providers {
    fn lists(&self) -> &codebot_host::api_routes::providers::ProviderLists {
        &PROVIDER_LISTS
    }

    fn no_code_sign_in(&self, provider: &str) -> String {
        let name = codebot_provider_admin::providers::display_name(provider).to_string();
        codebot_provider_admin::texts::text_with("error.provider.noCodeSignIn", &[("provider", name)])
    }

    fn pasted_code(&self, code: &str) -> Result<String, String> {
        let code = codebot_provider_admin::handlers::normalize_pasted_code(code).map_err(|failure| failure.message)?;
        codebot_provider_admin::secrets::register(&code);
        Ok(code)
    }

    fn parse_api_key(&self, body: &serde_json::Map<String, Value>) -> Result<(String, String), String> {
        codebot_provider_admin::handlers::parse_api_key(&Value::Object(body.clone())).map_err(|failure| failure.message)
    }

    fn start_code_login<'a>(&'a self, provider: &'a str) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
        Box::pin(async move {
            self.0.ready().await;
            self.0.services().agents().start_provider_code_login(provider, false).await.map_err(provider_conflict)
        })
    }

    fn submit_code_login<'a>(&'a self, provider: &'a str, code: &'a str) -> BoxFuture<'a, Result<(), ServiceFailure>> {
        Box::pin(async move {
            self.0.ready().await;
            self.0.services().agents().submit_provider_code_login(provider, code).await.map(|_| ()).map_err(provider_conflict)
        })
    }

    fn cancel_code_login<'a>(&'a self, provider: &'a str) -> BoxFuture<'a, Result<(), ServiceFailure>> {
        Box::pin(async move {
            self.0.ready().await;
            self.0.services().agents().cancel_provider_code_login(provider).await.map(|_| ()).map_err(provider_conflict)
        })
    }

    fn api_key_status<'a>(&'a self, provider: &'a str) -> BoxFuture<'a, Result<String, ServiceFailure>> {
        Box::pin(async move {
            self.0.ready().await;
            if provider == "codex" {
                let status = self.0.services().agents().get_status().await.map_err(provider_conflict)?;
                let in_use = status
                    .get("providers")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .find(|candidate| candidate.get("id").and_then(Value::as_str) == Some("codex"))
                    .and_then(|codex| codex.get("apiKeyInUse"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                return Ok(if in_use { "saved" } else { "missing" }.to_string());
            }
            self.0.credentials().status(provider).map(|status| status.as_str().to_string()).map_err(provider_conflict)
        })
    }

    fn set_api_key<'a>(&'a self, provider: &'a str, key: &'a str) -> BoxFuture<'a, Result<(), ServiceFailure>> {
        Box::pin(async move {
            self.0.ready().await;
            let agents = self.0.services().agents();
            if provider == "codex" {
                codebot_provider_admin::secrets::register(key);
                return agents.sign_in_codex_with_api_key(key).await.map(|_| ()).map_err(provider_conflict);
            }
            let store = Arc::clone(self.0.credentials());
            let (target, secret) = (provider.to_string(), key.to_string());
            let save = self.credential_change(move || store.set(&target, &secret));
            let pi_pending = self.0.runtimes().start_key_provider_cli(provider).await.map_err(provider_conflict)?;
            if pi_pending {
                return save.await.map_err(provider_conflict);
            }
            agents.change_provider_credential(provider, save).await.map(|_| ()).map_err(provider_conflict)
        })
    }

    fn clear_api_key<'a>(&'a self, provider: &'a str) -> BoxFuture<'a, Result<(), ServiceFailure>> {
        Box::pin(async move {
            self.0.ready().await;
            let store = Arc::clone(self.0.credentials());
            let target = provider.to_string();
            let clear = self.credential_change(move || store.clear(&target));
            self.0.services().agents().clear_provider_credential(provider, clear).await.map(|_| ()).map_err(provider_conflict)
        })
    }

    fn runtimes<'a>(
        &'a self,
        action: codebot_host::api_routes::providers::RuntimeAction,
        provider: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
        use codebot_host::api_routes::providers::RuntimeAction;
        Box::pin(async move {
            self.0.ready().await;
            let runtimes = self.0.runtimes();
            let provider = provider.unwrap_or_default();
            match action {
                RuntimeAction::Status => Ok(runtimes.get_status()),
                RuntimeAction::Download => runtimes.download(provider).await.map_err(provider_conflict),
                RuntimeAction::Cancel => runtimes.cancel(provider).await.map_err(provider_conflict),
                RuntimeAction::Check => runtimes.check_for_updates().await.map_err(provider_conflict),
            }
        })
    }

    fn custom_list(&self) -> Value {
        self.0.custom_provider_changes().list()
    }

    fn custom_save(&self, body: Value) -> BoxFuture<'_, Result<Value, ServiceFailure>> {
        Box::pin(async move {
            let input = codebot_provider_admin::custom::parse_save(&body).map_err(provider_input)?;
            self.0.ready().await;
            self.0.custom_provider_changes().save(input).await.map_err(provider_conflict)
        })
    }

    fn custom_update(&self, body: Value, choice: bool) -> BoxFuture<'_, Result<Value, ServiceFailure>> {
        Box::pin(async move {
            let mut input = codebot_provider_admin::custom::parse_update(&body).map_err(provider_input)?;
            self.0.ready().await;
            let changes = self.0.custom_provider_changes();
            if !choice {
                return changes.peer_update(input).await.map_err(provider_conflict);
            }
            let Some(harness) = input.harness.take() else {
                return Err(ServiceFailure::Conflict("Unknown harness.".to_string()));
            };
            changes.peer_harness_update(input, harness).await.map_err(provider_conflict)
        })
    }

    fn custom_remove(&self, body: Value) -> BoxFuture<'_, Result<Value, ServiceFailure>> {
        Box::pin(async move {
            let id = codebot_provider_admin::custom::parse_delete(&body).map_err(provider_input)?;
            self.0.ready().await;
            self.0.custom_provider_changes().remove(id).await.map_err(provider_conflict)
        })
    }
}

struct ProviderSettings(Context);

fn provider_failed(error: codebot_app_services::ServiceError) -> ServiceFailure {
    ServiceFailure::Failed(error.message)
}

fn environment_variables(body: &Value) -> Value {
    let variables: Vec<Value> = body
        .get("variables")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let name = item.get("name")?.as_str()?;
            let sensitive = item.get("sensitive")?.as_bool()?;
            let value = item.get("value").and_then(Value::as_str).map_or(Value::Null, |text| json!(text));
            Some(json!({ "name": name, "value": value, "sensitive": sensitive }))
        })
        .collect();
    Value::Array(variables)
}

fn as_conflict(failure: ServiceFailure) -> ServiceFailure {
    match failure {
        ServiceFailure::Failed(message) => ServiceFailure::Conflict(codebot_provider_admin::secrets::redact(&message)),
        other => other,
    }
}

impl codebot_host::api_routes::provider_settings::TeamProviderSettings for ProviderSettings {
    fn run(
        &self,
        op: codebot_host::api_routes::provider_settings::ProviderOp,
        body: Value,
    ) -> BoxFuture<'_, Result<Value, ServiceFailure>> {
        use codebot_host::api_routes::provider_settings::ProviderOp;
        use codebot_provider_admin::handlers::{is_provider_account_id, parse_provider_id, parse_provider_use};
        Box::pin(async move {
            let context = &self.0;
            let agents = context.services.agents();
            let provider = |value: &Value| parse_provider_id(value).map_err(|failure| ServiceFailure::Failed(failure.message));
            let instance = || ServiceFailure::Input("Invalid provider instance.".to_string());
            let environment_provider = |value: &Value| {
                codebot_host_admin::providers::parse_environment_provider(value)
                    .map_err(|_| ServiceFailure::Input("A provider is required.".to_string()))
            };
            match op {
                ProviderOp::SignOut => agents.sign_out_provider(&provider(&body)?).await.map_err(provider_failed),
                ProviderOp::UsageResets => agents.provider_usage_resets(&provider(&body)?).await.map_err(provider_failed),
                ProviderOp::ResetUsage => {
                    let id = provider(body.get("provider").unwrap_or(&Value::Null))?;
                    let account = body.get("accountId").filter(|account| is_provider_account_id(account));
                    let Some(account) = account.and_then(Value::as_str) else {
                        return Err(ServiceFailure::Input("accountId is invalid.".to_string()));
                    };
                    agents.reset_provider_usage(&id, account).await.map_err(provider_failed)
                }
                ProviderOp::Status => agents.get_status().await.map_err(provider_failed),
                ProviderOp::SetOn => {
                    let input = parse_provider_use(&body).map_err(|failure| ServiceFailure::Input(failure.message))?;
                    let id = input["provider"].as_str().unwrap_or_default();
                    agents
                        .set_provider_on(id, input["on"] == json!(true))
                        .await
                        .map_err(|error| ServiceFailure::Conflict(codebot_provider_admin::secrets::redact(&error.message)))
                }
                ProviderOp::Environment => {
                    let id = environment_provider(body.get("provider").unwrap_or(&Value::Null))?;
                    call_local(context, "host-admin:get-provider-environment", json!(id)).await
                }
                ProviderOp::SetEnvironment => {
                    let id = environment_provider(body.get("provider").unwrap_or(&Value::Null))?;
                    let update = json!({ "provider": id, "variables": environment_variables(&body) });
                    call_local(context, "host-admin:set-provider-environment", update).await
                }
                ProviderOp::Instance => {
                    let (id, account) = codebot_host_admin::providers::parse_instance_ref(&body).map_err(|_| instance())?;
                    call_local(context, "host-admin:get-provider-instance", json!({ "provider": id, "accountId": account })).await
                }
                ProviderOp::SetInstance => {
                    codebot_host_admin::providers::parse_instance_update(&body).map_err(|_| instance())?;
                    call_local(context, "host-admin:set-provider-instance", body).await
                }
                ProviderOp::DetectionSettings => call_local(context, "provider-detection:get-settings", Value::Null).await,
                ProviderOp::SetDetectionSettings => {
                    crate::channels::provider_detection::parse_settings(&body).map_err(ServiceFailure::Input)?;
                    call_local(context, "provider-detection:set-settings", body).await.map_err(as_conflict)
                }
                ProviderOp::ScanModelServers => call_local(context, "provider-detection:scan-model-servers", Value::Null).await,
                ProviderOp::ScanAgents => call_local(context, "provider-detection:scan-agents", Value::Null).await,
                ProviderOp::DiscoverModels => {
                    crate::channels::provider_detection::scan::parse_discover(&body).map_err(ServiceFailure::Input)?;
                    call_local(context, "provider-detection:discover-models", body).await.map_err(as_conflict)
                }
                ProviderOp::DefaultProvider => {
                    // `defaultProvider.get`: the provider of the agent service, and the saved model when it is the
                    // saved provider's.
                    let folder = context.preferences.folder().to_path_buf();
                    let state = tokio::task::spawn_blocking(move || crate::app_prefs::read_setup_state(&folder))
                        .await
                        .map_err(|error| ServiceFailure::Failed(error.to_string()))?
                        .map_err(ServiceFailure::Failed)?;
                    let provider = crate::channels::agent::host(context).providers().preferred_provider();
                    let model = if state["preferredProvider"] == json!(provider) { state["preferredModel"].clone() } else { Value::Null };
                    Ok(json!({ "provider": provider, "model": model }))
                }
                ProviderOp::SetDefaultProvider => {
                    // `defaultProvider.set`: `writeSetupState`, `setPreferredProvider`, and the new setup state to the
                    // windows of the app.
                    let setup = json!({ "preferredProvider": body["provider"], "preferredModel": body["model"] });
                    let (id, model) = crate::channels::app::parse_setup(&setup).map_err(ServiceFailure::Input)?;
                    let folder = context.preferences.folder().to_path_buf();
                    let (written_id, written_model) = (id.clone(), model.clone());
                    let state = tokio::task::spawn_blocking(move || {
                        crate::channels::app::write_setup_state(&folder, &written_id, written_model.as_deref())
                    })
                    .await
                    .map_err(|error| ServiceFailure::Failed(error.to_string()))?
                    .map_err(ServiceFailure::Failed)?;
                    agents.set_preferred_provider(&id, model.as_deref()).await.map_err(provider_failed)?;
                    crate::channels::app::emit_setup_state(context, state.clone());
                    Ok(json!({ "provider": state["preferredProvider"], "model": state["preferredModel"] }))
                }
            }
        })
    }
}

/// `service.signInProviderOnHost` and `service.signInMcpServer` for the sign-ins that a peer starts on this host
/// (`provider-host-sign-in-v1`, `mcp-sign-in-v1`). The sign-in page opens in a private tab of the host.
struct HostSignIns(AppServices);

/// The page opener of the routes as the opener of the agent service.
fn host_page_opener(open: codebot_host::api_routes::host_sign_in::OpenPage) -> codebot_app_services::OpenExternal {
    Arc::new(move |url: String| {
        let open = Arc::clone(&open);
        Box::pin(async move { open(url).await.map_err(codebot_app_services::ServiceError::new) })
    })
}

impl codebot_host::api_routes::host_sign_in::TeamHostSignIns for HostSignIns {
    fn is_provider(&self, provider: &str) -> bool {
        codebot_provider_admin::handlers::parse_provider_id(&json!(provider)).is_ok()
    }

    fn ended_text(&self, provider: &str) -> String {
        codebot_agent_host::providers::runtime::with_provider("error.provider.hostSignInEnded", provider)
    }

    fn provider_sign_in(
        &self,
        provider: &str,
        open: codebot_host::api_routes::host_sign_in::OpenPage,
    ) -> BoxFuture<'static, Result<(), String>> {
        let services = self.0.clone();
        let provider = provider.to_owned();
        Box::pin(async move {
            services
                .agents()
                .sign_in_provider_on_host(&provider, host_page_opener(open))
                .await
                .map_err(|error| codebot_provider_admin::secrets::redact(&error.message))
        })
    }

    fn cancel_provider_sign_in(&self, provider: &str) -> BoxFuture<'static, Result<(), ServiceFailure>> {
        let services = self.0.clone();
        let provider = provider.to_owned();
        Box::pin(async move {
            services.agents().cancel_provider_sign_in(&provider).await.map(|_| ()).map_err(|error| {
                ServiceFailure::Conflict(codebot_provider_admin::secrets::redact(&error.message))
            })
        })
    }

    fn mcp_sign_in(
        &self,
        input: Value,
        open: codebot_host::api_routes::host_sign_in::OpenPage,
        deep_link: Option<String>,
    ) -> BoxFuture<'static, Result<Value, ServiceFailure>> {
        let services = self.0.clone();
        Box::pin(async move {
            let input = crate::agent_groups::mcp_inputs::server(&input).map_err(ServiceFailure::Input)?;
            services
                .agents()
                .sign_in_mcp_server_on_host(input, host_page_opener(open), deep_link)
                .await
                .map_err(|error| ServiceFailure::Failed(codebot_provider_admin::secrets::redact(&error.message)))
        })
    }

    fn cancel_mcp_sign_in(&self, url: &str) -> BoxFuture<'static, ()> {
        let services = self.0.clone();
        let input = json!({ "url": url });
        Box::pin(async move {
            if services.agents().cancel_mcp_sign_in(input).await.is_err() {
                tracing::warn!("A relayed MCP sign-in did not stop.");
            }
        })
    }

    fn mcp_grant(&self, state: &str, code: &str) -> BoxFuture<'static, bool> {
        codebot_provider_admin::secrets::register(code);
        let services = self.0.clone();
        let input = json!({ "state": state, "code": code });
        Box::pin(async move { services.agents().receive_mcp_authorization_code(input).await.unwrap_or(false) })
    }

    fn mcp_refusal(&self, state: &str) -> BoxFuture<'static, bool> {
        let services = self.0.clone();
        let input = json!({ "state": state });
        Box::pin(async move { services.agents().refuse_mcp_authorization(input).await.unwrap_or(false) })
    }
}

struct HostProviderAccounts(AppServices, Arc<codebot_agent_host::host::AgentHost>);

fn account_failure(error: codebot_app_services::ServiceError) -> ServiceFailure {
    ServiceFailure::Conflict(codebot_provider_admin::secrets::redact(&error.message))
}

impl codebot_host::api_routes::provider_accounts::TeamProviderAccounts for HostProviderAccounts {
    fn is_provider(&self, provider: &str) -> bool {
        codebot_provider_admin::handlers::parse_provider_id(&json!(provider)).is_ok()
    }

    fn ended_text(&self, provider: &str) -> String {
        codebot_agent_host::providers::runtime::with_provider("error.provider.hostSignInEnded", provider)
    }

    fn status(&self) -> BoxFuture<'static, Result<Value, ServiceFailure>> {
        let services = self.0.clone();
        Box::pin(async move { services.agents().get_status().await.map_err(account_failure) })
    }

    fn agents(&self) -> BoxFuture<'static, Result<Vec<Value>, ServiceFailure>> {
        let services = self.0.clone();
        Box::pin(async move { services.agents().list_agents().await.map_err(account_failure) })
    }

    fn usage(&self) -> BoxFuture<'static, Result<Value, ServiceFailure>> {
        let services = self.0.clone();
        Box::pin(async move { services.agents().provider_account_usage().await.map_err(account_failure) })
    }

    fn usage_details(&self) -> BoxFuture<'static, Result<Value, ServiceFailure>> {
        let host = Arc::clone(&self.1);
        Box::pin(async move {
            let usage = codebot_agent_host::providers::service::provider_account_usage_details(&host).await;
            usage.map_err(|error| ServiceFailure::Conflict(codebot_provider_admin::secrets::redact(&error.to_string())))
        })
    }

    fn sign_in(
        &self,
        provider: &str,
        account_id: Option<&str>,
        open: codebot_host::api_routes::host_sign_in::OpenPage,
    ) -> BoxFuture<'static, Result<(), String>> {
        let services = self.0.clone();
        let (provider, account_id) = (provider.to_owned(), account_id.map(str::to_owned));
        Box::pin(async move {
            services
                .agents()
                .sign_in_provider_account_on_host(&provider, account_id.as_deref(), host_page_opener(open))
                .await
                .map_err(|error| codebot_provider_admin::secrets::redact(&error.message))
        })
    }

    fn cancel_sign_in(&self, provider: &str) -> BoxFuture<'static, Result<(), ServiceFailure>> {
        let services = self.0.clone();
        let provider = provider.to_owned();
        Box::pin(async move { services.agents().cancel_provider_account_host_sign_in(&provider).await.map_err(account_failure) })
    }

    fn rename(&self, provider: &str, account_id: &str, label: Option<&str>) -> BoxFuture<'static, Result<(), ServiceFailure>> {
        let services = self.0.clone();
        let (provider, account_id, label) = (provider.to_owned(), account_id.to_owned(), label.map(str::to_owned));
        Box::pin(async move {
            services.agents().rename_provider_account(&provider, &account_id, label.as_deref()).await.map(drop).map_err(account_failure)
        })
    }

    fn remove(&self, provider: &str, account_id: &str) -> BoxFuture<'static, Result<(), ServiceFailure>> {
        let services = self.0.clone();
        let (provider, account_id) = (provider.to_owned(), account_id.to_owned());
        Box::pin(async move {
            if provider == "claude" && account_id == codebot_agent_host::providers::failover::CLAUDE_API_KEY_ACCOUNT_ID {
                return Err(ServiceFailure::Conflict(codebot_agent_host::providers::runtime::with_provider(
                    "error.provider.accountUsesKey",
                    &provider,
                )));
            }
            services.agents().remove_provider_account(&provider, &account_id).await.map(drop).map_err(account_failure)
        })
    }

    fn set_agent_account(&self, agent_id: &str, account_id: Option<&str>) -> BoxFuture<'static, Result<(), ServiceFailure>> {
        let services = self.0.clone();
        let input = json!({ "agentId": agent_id, "providerAccountId": account_id });
        Box::pin(async move { services.agents().update_agent(input, None, false).await.map(drop).map_err(account_failure) })
    }

    fn set_pool(
        &self,
        provider: &str,
        enabled: bool,
        left_out: Vec<String>,
        order: Option<Vec<String>>,
    ) -> BoxFuture<'static, Result<(), ServiceFailure>> {
        let services = self.0.clone();
        let provider = provider.to_owned();
        Box::pin(async move {
            services.agents().set_provider_account_pool(&provider, enabled, left_out, order).await.map(drop).map_err(account_failure)
        })
    }

    fn use_account(&self, provider: &str, account_id: &str, accept_cost: bool) -> BoxFuture<'static, Result<(), ServiceFailure>> {
        let services = self.0.clone();
        let (provider, account_id) = (provider.to_owned(), account_id.to_owned());
        Box::pin(async move {
            services.agents().use_provider_account(&provider, &account_id, accept_cost).await.map(drop).map_err(account_failure)
        })
    }

    fn start_code(&self, provider: &str, account_id: Option<&str>) -> BoxFuture<'static, Result<Value, ServiceFailure>> {
        let services = self.0.clone();
        let (provider, account_id) = (provider.to_owned(), account_id.map(str::to_owned));
        Box::pin(async move {
            services.agents().start_provider_account_code_login(&provider, account_id.as_deref()).await.map_err(account_failure)
        })
    }

    fn submit_code(&self, provider: &str, account_id: &str, code: &str) -> BoxFuture<'static, Result<(), ServiceFailure>> {
        let services = self.0.clone();
        let (provider, account_id, code) = (provider.to_owned(), account_id.to_owned(), code.to_owned());
        if !code.is_empty() {
            codebot_provider_admin::secrets::register(&code);
        }
        Box::pin(async move {
            services.agents().submit_provider_account_code_login(&provider, &account_id, &code).await.map_err(account_failure)
        })
    }

    fn code_status(&self, provider: &str, account_id: &str) -> BoxFuture<'static, Result<Value, ServiceFailure>> {
        let services = self.0.clone();
        let (provider, account_id) = (provider.to_owned(), account_id.to_owned());
        Box::pin(async move {
            services.agents().provider_account_code_login_status(&provider, &account_id).await.map_err(account_failure)
        })
    }

    fn cancel_code(&self, provider: &str, account_id: &str) -> BoxFuture<'static, Result<(), ServiceFailure>> {
        let services = self.0.clone();
        let (provider, account_id) = (provider.to_owned(), account_id.to_owned());
        Box::pin(async move {
            services.agents().cancel_provider_account_sign_in(&provider, &account_id).await.map(drop).map_err(account_failure)
        })
    }

    fn connect_key(&self, provider: &str, account_id: Option<&str>, key: &str) -> BoxFuture<'static, Result<(), ServiceFailure>> {
        codebot_provider_admin::secrets::register(key);
        let services = self.0.clone();
        let (provider, account_id, key) = (provider.to_owned(), account_id.map(str::to_owned), key.to_owned());
        Box::pin(async move {
            services.agents().connect_provider_account_key(&provider, account_id.as_deref(), &key).await.map(drop).map_err(account_failure)
        })
    }

    fn live_voice_ready(&self) -> bool {
        codebot_agent_host::live_voice::service(&self.1).is_some_and(|service| service.ready())
    }

    fn set_live_voice_account(&self, account_id: Option<&str>) -> BoxFuture<'static, Result<(), ServiceFailure>> {
        let services = self.0.clone();
        let account_id = account_id.map(str::to_owned);
        Box::pin(async move { services.agents().set_live_voice_account(account_id.as_deref()).await.map(drop).map_err(account_failure) })
    }
}

/// The voice calls of the agent service, for the members of this server.
struct LiveVoice(AppServices, Arc<codebot_agent_host::host::AgentHost>);

impl codebot_host::api_routes::live_voice::TeamLiveVoice for LiveVoice {
    fn ready(&self) -> bool {
        codebot_agent_host::live_voice::service(&self.1).is_some_and(|service| service.ready())
    }

    fn start(&self, input: Value, voice: Option<String>, owner: Value) -> BoxFuture<'static, Result<Value, String>> {
        let services = self.0.clone();
        Box::pin(async move {
            services.agents().start_live_voice(input, voice.as_deref(), owner).await.map_err(|error| error.message)
        })
    }

    fn stop(&self, call: String, member_id: String) -> BoxFuture<'static, ()> {
        let services = self.0.clone();
        Box::pin(async move {
            if let Err(error) = services.agents().stop_live_voice(&call, Some(&member_id)).await {
                tracing::warn!(error = %error.message, "A voice call from another computer could not be stopped");
            }
        })
    }
}

/// `TEARDOWN_ORDER.signInRelay` (before the sharing rule of this computer).
const RELAY_TEARDOWN_ORDER: f64 = 26.5;

/// `replaySignInCallback` and `loopbackCallback` of the sign-in relay host.
struct RelayReplay;

impl codebot_host::api_routes::sign_in_relay::RelayReplay for RelayReplay {
    fn loopback_callback(&self, page_url: &str) -> Option<(u16, String, Option<String>)> {
        codebot_provider_admin::relay_replay::loopback_callback(page_url)
    }

    fn replay(&self, query: String, page_url: String) -> BoxFuture<'static, bool> {
        Box::pin(async move { codebot_provider_admin::relay_replay::replay_sign_in_callback(&query, &page_url).await })
    }
}

/// The machine sampler of the machine load route (its own CPU deltas, as `options.machine`).
struct MachineLoad(codebot_os::machine::MachineSampler);

/// `options.hostBorrow` and `options.machine`: the sharing rule of this computer (`HostBorrowService`).
struct HostBorrowRoutes {
    borrow: Arc<codebot_servers::host_borrow::HostBorrowService>,
    machine: Arc<MachineLoad>,
}

/// The catch of `run(...)`: 409 with the redacted text of the error.
fn borrow_failure(failure: codebot_servers::error::Failure) -> ServiceFailure {
    ServiceFailure::Conflict(codebot_provider_admin::secrets::redact(&failure.message()))
}

fn borrow_member(member: &codebot_host::api_routes::host_borrow::BorrowMember<'_>) -> codebot_servers::host_borrow::Member {
    codebot_servers::host_borrow::Member::new(member.id, member.role)
}

impl codebot_host::api_routes::host_borrow::TeamHostBorrow for HostBorrowRoutes {
    fn status(
        &self,
        member: &codebot_host::api_routes::host_borrow::BorrowMember<'_>,
    ) -> BoxFuture<'static, Result<Value, ServiceFailure>> {
        let (borrow, member) = (Arc::clone(&self.borrow), borrow_member(member));
        Box::pin(async move { borrow.status(&member).await.map_err(borrow_failure) })
    }

    fn set_pool(
        &self,
        member: &codebot_host::api_routes::host_borrow::BorrowMember<'_>,
        body: Value,
    ) -> BoxFuture<'static, Result<Value, ServiceFailure>> {
        let (borrow, member) = (Arc::clone(&self.borrow), borrow_member(member));
        Box::pin(async move {
            let input = codebot_servers::host_borrow::contract::parse_pool_input(&body).map_err(ServiceFailure::Input)?;
            if codebot_provider_admin::handlers::parse_provider_id(&json!(input.provider)).is_err() {
                return Err(ServiceFailure::Input("Unknown provider.".to_owned()));
            }
            borrow.set_pool(&member, &input).await.map_err(borrow_failure)
        })
    }

    fn begin_sign_in(&self, member_id: &str, provider: &str) {
        self.borrow.begin_sign_in(member_id, provider);
    }

    fn end_sign_in(&self, member_id: &str) {
        self.borrow.end_sign_in(member_id);
    }

    fn remove_account(
        &self,
        member: &codebot_host::api_routes::host_borrow::BorrowMember<'_>,
        body: Value,
    ) -> BoxFuture<'static, Result<Value, ServiceFailure>> {
        let (borrow, member) = (Arc::clone(&self.borrow), borrow_member(member));
        Box::pin(async move {
            let input = codebot_servers::host_borrow::contract::parse_account_input(&body).map_err(ServiceFailure::Input)?;
            if codebot_provider_admin::handlers::parse_provider_id(&json!(input.provider)).is_err() {
                return Err(ServiceFailure::Input("Unknown provider.".to_owned()));
            }
            borrow.remove_account(&member, &input.provider, &input.account_id).await.map_err(borrow_failure)
        })
    }

    fn overview(&self) -> BoxFuture<'static, Result<Value, ServiceFailure>> {
        let borrow = Arc::clone(&self.borrow);
        Box::pin(async move { borrow.overview().await.map_err(borrow_failure) })
    }

    fn set_settings(&self, body: Value) -> BoxFuture<'static, Result<Value, ServiceFailure>> {
        let borrow = Arc::clone(&self.borrow);
        Box::pin(async move {
            let settings = codebot_servers::host_borrow::contract::decode_settings(&body).map_err(ServiceFailure::Input)?;
            borrow.set_settings(settings).await.map_err(borrow_failure)
        })
    }

    fn stop_all(&self) -> BoxFuture<'static, Result<Value, ServiceFailure>> {
        let borrow = Arc::clone(&self.borrow);
        Box::pin(async move { borrow.stop_all().await.map_err(borrow_failure) })
    }

    fn is_borrowable_for(&self, member_id: &str) -> BoxFuture<'static, bool> {
        let (borrow, member_id) = (Arc::clone(&self.borrow), member_id.to_owned());
        Box::pin(async move { borrow.is_borrowable_for(&member_id).await })
    }

    fn machine_load(&self) -> BoxFuture<'static, Value> {
        let machine = Arc::clone(&self.machine);
        Box::pin(async move {
            let metrics = machine.0.read().await;
            serde_json::to_value(codebot_os::machine::load_reading(&metrics)).unwrap_or(Value::Null)
        })
    }
}

struct VoiceServerRoutes(Arc<crate::channels::voice::StartedVoice>);

fn voice_failure(error: codebot_voice::error::VoiceError) -> ServiceFailure {
    ServiceFailure::Failed(error.message)
}

fn no_shared_voice() -> ServiceFailure {
    ServiceFailure::Conflict(codebot_host::texts::text("error.voice.server.computerNotSetUp"))
}

impl codebot_host::api_routes::voice_server::TeamVoiceServer for VoiceServerRoutes {
    fn status(&self) -> Value {
        match self.0.get() {
            Some(voice) => voice.server.shared_routes().to_json(),
            None => json!({ "dictation": false, "speech": false, "transcriptionModel": null, "speechModel": null, "voice": null }),
        }
    }

    fn transcribe(&self, wav: Vec<u8>, language: String) -> BoxFuture<'_, Result<Value, ServiceFailure>> {
        Box::pin(async move {
            let voice = self.0.get().filter(|voice| voice.server.shared_routes().dictation).ok_or_else(no_shared_voice)?;
            let wav = codebot_voice::inputs::checked_wav(wav)
                .map_err(|_| ServiceFailure::Input(codebot_host::texts::text("error.voice.host.invalidRecording")))?;
            let language = Some(json!(language))
                .filter(|language| codebot_voice::contract::is_voice_language(Some(language)))
                .and_then(|language| language.as_str().map(str::to_owned))
                .unwrap_or_else(|| codebot_voice::contract::AUTOMATIC_VOICE_LANGUAGE.to_owned());
            voice.server.transcribe(wav, &language).await.map_err(voice_failure)
        })
    }

    fn speak(&self, text: String) -> BoxFuture<'_, Result<Vec<u8>, ServiceFailure>> {
        Box::pin(async move {
            let voice = self.0.get().filter(|voice| voice.server.shared_routes().speech).ok_or_else(no_shared_voice)?;
            let (pcm, sample_rate) = voice.server.speak_pcm(&text).await.map_err(voice_failure)?;
            Ok(codebot_voice::contract::encode_wav(&pcm, sample_rate))
        })
    }
}

/// The Live Pages of the host's Cloud Sync account, for the phone (`live-pages-v1`).
struct LivePageRoutes(Arc<codebot_cloud_sync::App>);

fn live_failure(error: impl std::fmt::Display) -> ServiceFailure {
    ServiceFailure::Failed(error.to_string())
}

impl codebot_host::api_routes::live_pages::TeamLivePages for LivePageRoutes {
    fn list(&self) -> BoxFuture<'_, Result<Value, ServiceFailure>> {
        Box::pin(async move {
            self.0.ready().await;
            let found = self.0.live_pages.list().await.map_err(|error| live_failure(error.message))?;
            Ok(found.json())
        })
    }

    fn folders(&self) -> BoxFuture<'_, Result<Value, ServiceFailure>> {
        Box::pin(async move {
            self.0.ready().await;
            let file = self.0.dav.read_folders().await.map_err(|error| live_failure(error.message))?;
            Ok(match file {
                Some(file) => json!({ "text": String::from_utf8_lossy(&file.bytes), "etag": file.etag }),
                None => json!({ "text": null, "etag": null }),
            })
        })
    }

    fn preview<'a>(&'a self, input: Value) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
        Box::pin(async move {
            let input = codebot_cloud_sync::inputs::live_page_preview_input(&input).map_err(ServiceFailure::Input)?;
            self.0.ready().await;
            Ok(self.0.previews.preview(&input).await.json())
        })
    }

    fn page<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
        Box::pin(async move {
            self.0.ready().await;
            let file = self.0.dav.get(path, 8 * 1024 * 1024).await.map_err(|error| live_failure(error.message))?;
            let text = codebot_cloud_sync::live::text::decode_live_text(&file.bytes);
            match codebot_cloud_sync::live::previews::viewer_page(&text) {
                Some((kind, html)) => Ok(json!({ "kind": kind, "html": html })),
                None => Err(ServiceFailure::Input("This page cannot be shown.".to_string())),
            }
        })
    }
}

/// Velm of the host, read-only, for the phone (`velm-v1`): the state, the boards and a picture of one board. Nothing
/// here changes a board, and no answer holds the token, the port or a path.
struct VelmRoutes(Arc<codebot_velm_host::VelmHost>);

/// The largest picture of a board that goes to the phone (as base64 in one answer).
const VELM_PICTURE_LIMIT: usize = 6 * 1024 * 1024;
/// The scales to try, in order, until the picture is small enough.
const VELM_SCALES: [f64; 4] = [1.0, 0.5, 0.25, 0.125];

fn velm_state(snapshot: &codebot_velm_host::Snapshot) -> Value {
    let status = codebot_velm_host::host::status_json(snapshot);
    let state = status.get("state").cloned().unwrap_or(json!("stopped"));
    let message = match state.as_str() {
        Some("disabled") => status.get("message").cloned().unwrap_or(Value::Null),
        _ => Value::Null,
    };
    json!({ "state": state, "message": message })
}

impl VelmRoutes {
    /// The address and the key of the running velmd. It never starts velmd: the phone polls these routes, and a
    /// read must not restart a Velm the user stopped. `None`: velmd is not ready.
    fn endpoint(&self) -> Option<codebot_velm_tools::Endpoint> {
        let connection = self.0.connection()?;
        Some(codebot_velm_tools::Endpoint::new(connection.url(), Some(connection.token.clone())))
    }
}

fn velm_text(value: &Value, key: &str) -> Option<Value> {
    value.get(key).filter(|v| v.is_string()).cloned()
}

fn velm_board(row: &Value) -> Option<Value> {
    let id = row.get("id")?.as_str()?;
    Some(json!({
        "id": id,
        "title": row.get("title").and_then(Value::as_str).unwrap_or(id),
        "items": row.get("items").and_then(Value::as_u64).unwrap_or(0),
        "modified": row.get("modified").and_then(Value::as_u64).unwrap_or(0),
        "starred": row.get("starred").and_then(Value::as_bool).unwrap_or(false),
        "trashed": row.get("trashed").and_then(Value::as_bool).unwrap_or(false),
        "space": velm_text(row, "space").unwrap_or(Value::Null),
    }))
}

impl codebot_host::api_routes::velm::TeamVelm for VelmRoutes {
    fn status(&self) -> BoxFuture<'_, Result<Value, ServiceFailure>> {
        Box::pin(async move { Ok(velm_state(&self.0.snapshot())) })
    }

    fn boards(&self) -> BoxFuture<'_, Result<Value, ServiceFailure>> {
        Box::pin(async move {
            let mut answer = velm_state(&self.0.snapshot());
            let fields = answer.as_object_mut().expect("an object");
            fields.insert("boards".into(), json!([]));
            fields.insert("spaces".into(), json!([]));
            // Anything but "running" (off, stopped, starting, failed) is the answer; nothing here starts Velm.
            let Some(endpoint) = self.endpoint() else {
                fields.insert("state".into(), json!(velm_state_not_running(&self.0)));
                return Ok(answer);
            };
            let read = tokio::task::spawn_blocking(move || {
                let velmd = codebot_velm_tools::velmd::Velmd::new(&endpoint);
                match velmd.library() {
                    Ok(library) => Ok(library),
                    // An older velmd has no library route: the plain list has the same rows without the filing.
                    Err(error) if error.status() == Some(404) => velmd.boards().map(|rows| {
                        json!({ "boards": rows.iter().map(|row| json!({
                            "id": row.id, "title": row.title, "items": row.items, "modified": row.modified,
                        })).collect::<Vec<_>>(), "spaces": [] })
                    }),
                    Err(error) => Err(error),
                }
            })
            .await
            .map_err(|error| ServiceFailure::Failed(error.to_string()))?
            .map_err(|error| ServiceFailure::Failed(error.into_failure().message))?;
            let boards: Vec<Value> = read
                .get("boards")
                .and_then(Value::as_array)
                .map(|rows| rows.iter().filter_map(velm_board).filter(|b| b["trashed"] != json!(true)).take(2000).collect())
                .unwrap_or_default();
            let spaces: Vec<Value> = read
                .get("spaces")
                .and_then(Value::as_array)
                .map(|rows| rows.iter().filter(|row| row.is_string()).take(500).cloned().collect())
                .unwrap_or_default();
            fields.insert("state".into(), json!("running"));
            fields.insert("boards".into(), Value::Array(boards));
            fields.insert("spaces".into(), Value::Array(spaces));
            Ok(answer)
        })
    }

    fn board<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
        Box::pin(async move {
            let Some(endpoint) = self.endpoint() else {
                return Err(ServiceFailure::Input("Velm is not running on this computer.".to_string()));
            };
            let id = id.to_owned();
            let picture = tokio::task::spawn_blocking(move || {
                let velmd = codebot_velm_tools::velmd::Velmd::new(&endpoint);
                for scale in VELM_SCALES {
                    match velmd.export(&id, "png", None, Some(scale)) {
                        Ok((bytes, _)) if bytes.len() <= VELM_PICTURE_LIMIT => return Ok(Some(bytes)),
                        Ok(_) => continue,
                        // 409: nothing to draw (an empty board).
                        Err(error) if error.status() == Some(409) => return Ok(None),
                        Err(error) => return Err(error),
                    }
                }
                Err(codebot_velm_tools::velmd::CallError::Refused(codebot_velm_tools::velmd::Refused {
                    status: 413,
                    reason: "this board is too large to show".to_string(),
                }))
            })
            .await
            .map_err(|error| ServiceFailure::Failed(error.to_string()))?
            .map_err(|error| match error.status() {
                Some(404) => ServiceFailure::Input("This board does not exist.".to_string()),
                Some(413) => ServiceFailure::Input("This board is too large to show on the phone.".to_string()),
                _ => ServiceFailure::Failed(error.into_failure().message),
            })?;
            Ok(match picture {
                Some(bytes) => {
                    use base64::Engine as _;
                    json!({ "kind": "image", "mime": "image/png", "base64": base64::engine::general_purpose::STANDARD.encode(bytes) })
                }
                None => json!({ "kind": "empty" }),
            })
        })
    }
}

/// The state to report when there is no ready velmd: what the supervisor says now, never "running".
fn velm_state_not_running(host: &codebot_velm_host::VelmHost) -> String {
    let state = velm_state(&host.snapshot());
    match state.get("state").and_then(Value::as_str) {
        Some("running") | None => "stopped".to_string(),
        Some(other) => other.to_string(),
    }
}

#[cfg(test)]
mod upload_tests {
    use super::*;
    use codebot_agent_host::AgentHost;
    use codebot_agent_host::host::AgentHostConfig;
    use codebot_agent_host::mailbox::Io;
    use codebot_host::api_server::LoopbackTeamApi;
    use codebot_host::ports::{IdleRemoteScreen, NoBrowser, TeamApi};
    use codebot_team::store::{SharedTeamStore, TeamStore};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    const SIZE: u32 = 8 << 20;
    const ROUNDS: usize = 2;

    async fn open(port: u16, target: &str, headers: &str, length: usize) -> TcpStream {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let head = format!(
            "POST {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nCodeBot-Protocol-Version: 9\r\nCodeBot-App-Version: 1.2.3\r\nContent-Length: {length}\r\n{headers}\r\n"
        );
        stream.write_all(head.as_bytes()).await.unwrap();
        stream
    }

    async fn answer(mut stream: TcpStream) -> Value {
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.unwrap();
        let text = String::from_utf8_lossy(&raw).into_owned();
        serde_json::from_str(text.split_once("\r\n\r\n").expect("a head").1).unwrap_or_else(|_| panic!("{text}"))
    }

    async fn post(port: u16, target: &str, headers: &str, body: &[u8]) -> Value {
        let mut stream = open(port, target, headers, body.len()).await;
        stream.write_all(body).await.unwrap();
        answer(stream).await
    }

    async fn post_file(port: u16, target: &str, headers: &str, path: &std::path::Path) -> Value {
        let mut stream = open(port, target, headers, SIZE as usize).await;
        let mut file = tokio::fs::File::open(path).await.unwrap();
        tokio::io::copy(&mut file, &mut stream).await.unwrap();
        answer(stream).await
    }

    async fn live_messages() -> Arc<Mutex<(Instant, Duration)>> {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let longest = Arc::new(Mutex::new((Instant::now(), Duration::ZERO)));
        let seen = longest.clone();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buffer = [0u8; 64];
            while stream.read(&mut buffer).await.is_ok_and(|read| read > 0) {
                let mut seen = seen.lock().unwrap();
                seen.1 = seen.1.max(seen.0.elapsed());
                seen.0 = Instant::now();
            }
        });
        tokio::spawn(async move {
            let mut stream = TcpStream::connect(address).await.unwrap();
            while stream.write_all(b"event").await.is_ok() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        });
        longest
    }

    #[tokio::test]
    async fn live_messages_go_on_while_the_host_takes_a_large_file() {
        let folder = tempfile::tempdir().unwrap();
        let host = AgentHost::new(AgentHostConfig {
            user_data: folder.path().join("user-data"),
            home: folder.path().join("home"),
            app_version: "0.0.0".into(),
            db: Arc::new(codebot_db::endpoints::MainDb::new(None)),
            services: codebot_app_services::AppServices::not_ready(),
        });
        host.run(|host| async move { host.mailbox().initialize(Io::Spawn).await }).await.unwrap().unwrap();
        let mut store = TeamStore::open(folder.path().join("codebot-team-server-v2.json"));
        store.initialize().unwrap();
        store.configure("Test Server", "owner", "correct horse battery").unwrap();
        let api = LoopbackTeamApi::new(
            SharedTeamStore::new(store),
            Arc::new(IdleRemoteScreen::new("darwin", false, false, None)),
            Arc::new(NoBrowser),
            Some("1.2.3".into()),
            None,
        );
        let registry = codebot_bridge::server::Registry::new();
        api.install_routes(|routes| routes.set_chat_agents(Arc::new(AgentRoutes { host: host.clone(), registry })));
        let port = api.start().await.unwrap().unwrap();
        let login = json!({ "username": "owner", "password": "correct horse battery" }).to_string();
        let session = post(port, "/v1/auth/login", "Content-Type: application/json\r\n", login.as_bytes()).await;
        let headers = format!("Authorization: Bearer {}\r\n", session["sessionToken"].as_str().expect("a session"));
        let bytes: Vec<u8> = (0..SIZE).map(|at| (at.wrapping_mul(2_654_435_761) >> 24) as u8).collect();

        let file = folder.path().join("large.zip");
        std::fs::write(&file, &bytes).unwrap();
        let longest = live_messages().await;
        let target = "/v1/attachments?name=large.zip&mime=application%2Fzip";
        let mut pauses = Vec::new();
        for _ in 0..ROUNDS {
            tokio::time::sleep(Duration::from_millis(300)).await;
            longest.lock().unwrap().1 = Duration::ZERO;
            let started = Instant::now();
            let draft = post_file(port, target, &headers, &file).await;
            let took = started.elapsed();
            tokio::time::sleep(Duration::from_millis(200)).await;
            let pause = longest.lock().unwrap().1;
            println!("a round of {took:?}, longest pause of live messages {pause:?}");
            assert_eq!((draft["name"].as_str(), draft["size"].as_u64()), (Some("large.zip"), Some(bytes.len() as u64)), "{draft}");
            pauses.push(pause);
        }
        assert!(pauses.iter().all(|pause| *pause < Duration::from_secs(1)), "live messages stopped: {pauses:?}");
    }
}
