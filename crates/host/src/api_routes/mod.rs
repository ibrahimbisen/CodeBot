//! The Team API route groups after `#routeTeamFront` that the Rust host serves (owner SRV3; the server is SRV2's
//! `api_server.rs`). Each group is a function of `team-api-server.ts` `#handle` (`routeVault`, `routeVaultImport`,
//! ...) over a service port the app installs ([`RouteServices`]); a group whose port is missing answers as the TS host
//! without that option (`vaultUnsupported`, ...) and its capabilities are not advertised
//! ([`RouteServices::served_capabilities`], the `#servedCapabilities` conditions).
//!
//! The ports take and give the JSON of the TS services (`VaultState`, ...): the app's adapters (core
//! `channels/team_api_routes.rs`) call the Rust services; the route checks, the wire shapes and the errors are here.
use std::collections::HashSet;
use std::sync::{Arc, OnceLock};

use codebot_team::error::HttpError;
use codebot_team::host::{HostRequest, TeamHost, header_lookup};
use codebot_team::server::HttpResponse;
use codebot_team::store::MemberSummary;
use codebot_team::support;
use serde_json::{Map, Value};

use crate::texts::{is_open_text, is_source_text, text};

pub mod admin_tools;
pub mod agent_access;
pub mod agent_import;
pub mod agent_settings;
pub mod agent_view;
pub mod agents;
pub mod app_calls;
pub mod browser;
pub mod channel_people;
pub mod channels;
pub mod chat_extras;
pub mod client_browser;
pub mod chat_more;
mod connections;
pub mod features;
pub mod files;
pub mod folders;
pub mod hidden_view;
pub mod host_borrow;
pub mod machine_usage;
pub mod markers;
pub mod host_identity;
pub mod host_more;
pub mod host_settings;
pub mod host_update;
pub mod instance_transfer;
pub mod live_pages;
pub mod live_voice;
pub mod velm;
pub mod voice_server;
pub mod host_sign_in;
pub mod member_prefs;
pub mod message_cut;
pub mod project_sharing;
pub mod projects;
pub mod peers;
pub mod provider_accounts;
pub mod provider_settings;
pub mod push;
pub mod providers;
pub mod remote_tools;
pub mod routines;
pub mod scope_gate;
pub mod sign_in_relay;
pub mod slash_commands;
pub mod threads;
pub mod vault;
pub mod workflows;

/// What a route answers: JSON through the codecs of `#json`, an empty answer, or raw bytes.
pub enum RouteAnswer {
    Json(u16, Value),
    Empty(u16),
    Raw(HttpResponse),
}

const UNKNOWN_AGENT: &str = "Unknown agent: ";

/// The answer for an error of a service: `status` with a text that each person may read. Any other text can tell something
/// about the host: it stays in the log, and only an owner or an admin of the host reads it, as the reason.
pub fn service_error(status: u16, message: String) -> HttpError {
    if message.starts_with(UNKNOWN_AGENT) {
        return HttpError::new(404, text("error.team.agentNotFound"));
    }
    if is_open_text(&message) {
        return HttpError::new(status, message);
    }
    tracing::error!(error = %message, "Team API request failed:");
    let reason = Some(codebot_runtime::redaction::redact_text(&message));
    HttpError { reason, ..HttpError::new(500, text("error.team.requestFailed")) }
}

/// A failed service call: `Input` is a refused input (`parse(...)`: 400 with its text); `Failed` is an error of the
/// service (400 when each person may read its text, as the catch of the route; else the catch of `#handle`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServiceFailure {
    Input(String),
    Failed(String),
    /// A refusal of the current state (`QueueEditRejectedError`, ...): 409 with its text.
    Conflict(String),
}

impl ServiceFailure {
    /// The catch of the route: a [`service_error`] with 400.
    pub fn into_http(self) -> HttpError {
        match self {
            Self::Input(message) => HttpError::new(400, message),
            Self::Conflict(message) => HttpError::new(409, message),
            Self::Failed(message) => service_error(400, message),
        }
    }
}

impl ServiceFailure {
    /// A refusal of the app with `status`: a text of the app, also with names or numbers in it, goes to the client. Any
    /// other error stays in the log.
    pub fn own_text(self, status: u16) -> HttpError {
        match self {
            Self::Failed(message) if is_source_text(&message) && !message.starts_with(UNKNOWN_AGENT) => HttpError::new(status, message),
            other => other.into_http(),
        }
    }

    /// The refusal of a route for owners and admins: each text, without its secrets.
    pub fn any_text(self, status: u16) -> HttpError {
        let (Self::Input(message) | Self::Failed(message) | Self::Conflict(message)) = self;
        HttpError::new(status, codebot_runtime::redaction::redact_text(&message))
    }

    /// An error no route catch handles (the catch of `#handle` only): a refused input is 400 with its text, any other error
    /// a [`service_error`] with 500.
    pub fn into_http_unhandled(self) -> HttpError {
        match self {
            Self::Input(message) => HttpError::new(400, message),
            Self::Conflict(message) => HttpError::new(409, message),
            Self::Failed(message) => service_error(500, message),
        }
    }
}

/// The request as the route functions read it (`TeamApiRequestContext`).
pub struct RouteRequest<'a> {
    front: &'a TeamHost,
    request: &'a HostRequest,
    pub method: &'a str,
    pub path: &'a str,
    pub query: &'a [(String, String)],
    pub member: &'a MemberSummary,
    pub protocol: i64,
    capabilities: HashSet<String>,
    /// The team session of the request (`context.sessionId`).
    session_id: Option<&'a str>,
    /// The session shares its Chrome (`context.fromChrome`).
    from_chrome: bool,
}

impl<'a> RouteRequest<'a> {
    pub fn new(
        front: &'a TeamHost,
        request: &'a HostRequest,
        path: &'a str,
        query: &'a [(String, String)],
        member: &'a MemberSummary,
    ) -> Self {
        let lookup = header_lookup(&request.headers);
        let protocol = support::request_protocol(&lookup);
        let capabilities = support::request_capabilities(&lookup).into_iter().collect();
        Self { front, request, method: request.method.as_str(), path, query, member, protocol, capabilities, session_id: None, from_chrome: false }
    }

    /// The request with its team session (`context.sessionId`).
    pub fn with_session(mut self, session_id: Option<&'a str>) -> Self {
        self.session_id = session_id;
        self
    }

    /// The members of this server (the people that a group chat can take).
    pub fn members(&self) -> Vec<MemberSummary> {
        self.front.store().lock().list_members().unwrap_or_default()
    }

    /// `context.fromChrome`: the session of the request shares its Chrome.
    pub fn with_chrome(mut self, from_chrome: bool) -> Self {
        self.from_chrome = from_chrome;
        self
    }

    /// `context.fromChrome`.
    pub fn from_chrome(&self) -> bool {
        self.from_chrome
    }

    /// `context.sessionId`.
    pub fn session_id(&self) -> Option<&str> {
        self.session_id
    }

    /// `capabilities.has(name)`: what the peer said it supports.
    pub fn has(&self, capability: &str) -> bool {
        self.capabilities.contains(capability)
    }

    pub fn capabilities(&self) -> &HashSet<String> {
        &self.capabilities
    }

    /// A request header (any case).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.request.headers.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
    }

    /// The raw body (an upload); `None` when it was larger than the server reads.
    pub fn raw_body(&self) -> Option<&[u8]> {
        self.request.body.as_deref().filter(|_| !self.request.too_large)
    }

    /// `readJson(request)`.
    pub fn body(&self) -> Result<Map<String, Value>, HttpError> {
        self.front
            .read_json(self.request, self.path, self.protocol)?
            .ok_or_else(|| HttpError::new(500, text("error.team.requestFailed")))
    }
}

/// The services of the route groups (the `TeamApiOptions` of `team-api-server.ts` this crate serves), installed once
/// by the app.
#[derive(Default)]
pub struct RouteServices {
    vault: OnceLock<Arc<dyn vault::TeamApiVault>>,
    host_settings: OnceLock<Arc<dyn host_settings::TeamApiHostSettings>>,
    host_identity: OnceLock<Arc<dyn host_identity::TeamApiHostIdentity>>,
    /// The app's updater (`options.admin.update`, `release`, `restart`).
    host_update: OnceLock<Arc<dyn host_update::TeamHostUpdate>>,
    agents: OnceLock<Arc<dyn agent_view::TeamAgents>>,
    workflows: OnceLock<Arc<dyn workflows::TeamWorkflows>>,
    chat_agents: OnceLock<Arc<dyn agents::TeamAgentApi>>,
    chat_invites: OnceLock<()>,
    chat_guests: OnceLock<()>,
    chat_invitations: OnceLock<()>,
    app: OnceLock<Arc<dyn app_calls::TeamAppCalls>>,
    member_prefs: OnceLock<Arc<dyn app_calls::TeamMemberPrefs>>,
    events: OnceLock<app_calls::TeamEvents>,
    mcp_owners: OnceLock<Arc<dyn admin_tools::TeamMcpOwners>>,
    storage: OnceLock<Arc<dyn admin_tools::TeamStorage>>,
    browser: OnceLock<Arc<crate::browser_view::BrowserViewGateway>>,
    folders: OnceLock<Arc<dyn folders::TeamFolders>>,
    providers: OnceLock<Arc<dyn providers::TeamProviders>>,
    provider_settings: OnceLock<Arc<dyn provider_settings::TeamProviderSettings>>,
    push: OnceLock<Arc<dyn push::TeamPush>>,
    session_use: Arc<crate::client_use::SessionUse>,
    /// The shared Chrome tabs of the members (`options.clientBrowser`).
    client_browser: Arc<client_browser::ClientBrowserHub>,
    live_voice: Arc<live_voice::LiveVoiceCalls>,
    agent_import: OnceLock<Arc<dyn agent_import::TeamAgentImport>>,
    instance_transfer: OnceLock<Arc<dyn instance_transfer::TeamInstanceTransfer>>,
    live_activity: OnceLock<Arc<dyn push::TeamLiveActivity>>,
    library: OnceLock<Arc<dyn folders::TeamLibraryFolders>>,
    live_pages: OnceLock<Arc<dyn live_pages::TeamLivePages>>,
    velm: OnceLock<Arc<dyn velm::TeamVelm>>,
    voice_server: OnceLock<Arc<dyn voice_server::TeamVoiceServer>>,
    remote_tools: OnceLock<Arc<crate::remote_tools::RemoteTools>>,
    dev_servers: OnceLock<Arc<dyn remote_tools::TeamDevServers>>,
    machine_usage: OnceLock<Arc<dyn machine_usage::TeamMachineUsage>>,
    screen: OnceLock<Arc<crate::remote_screen::RemoteScreenGateway>>,
    mcp_sign_ins: Arc<host_sign_in::HostSignInPages>,
    host_sign_ins: OnceLock<Arc<dyn host_sign_in::TeamHostSignIns>>,
    provider_sign_in_pages: Arc<host_sign_in::HostSignInPages>,
    provider_accounts: OnceLock<Arc<dyn provider_accounts::TeamProviderAccounts>>,
    provider_account_pages: Arc<host_sign_in::HostSignInPages>,
    host_borrow: OnceLock<Arc<dyn host_borrow::TeamHostBorrow>>,
    sign_in_relay: Arc<sign_in_relay::SignInRelayHost>,
    /// The agents made for each `operationId` of `POST /v1/agents` (`agent-create-operation-v1`).
    create_operations: agents::CreateOperations,
    project_sharing: OnceLock<Arc<project_sharing::ProjectSharing>>,
    /// What the scope gate learned of the chats of the agents.
    scope: scope_gate::ScopeState,
    /// Told when a change of the shares or of the projects changes who may read what ([`RouteServices::on_access_change`]).
    access_hook: Arc<OnceLock<Box<dyn Fn() + Send + Sync>>>,
}

impl RouteServices {
    /// `options.vault`.
    pub fn set_vault(&self, vault: Arc<dyn vault::TeamApiVault>) {
        let _ = self.vault.set(vault);
    }

    /// `admin.timezone`, `admin.personality`, `admin.turnLimits`, `admin.voiceModel`, `admin.signalHome`.
    pub fn set_host_update(&self, update: Arc<dyn host_update::TeamHostUpdate>) {
        let _ = self.host_update.set(update);
    }

    pub fn set_host_settings(&self, settings: Arc<dyn host_settings::TeamApiHostSettings>) {
        let _ = self.host_settings.set(settings);
    }

    /// `admin.updateIdentity`.
    pub fn set_host_identity(&self, identity: Arc<dyn host_identity::TeamApiHostIdentity>) {
        let _ = self.host_identity.set(identity);
    }

    /// `options.agents.listAgents` and `options.agentAccess` (SRV2): the agent view of the agent route groups.
    pub fn set_agents(&self, agents: Arc<dyn agent_view::TeamAgents>) {
        let _ = self.agents.set(agents);
    }

    /// `options.workflows` and `options.workflowFolders` (SRV2).
    pub fn set_workflows(&self, workflows: Arc<dyn workflows::TeamWorkflows>) {
        let _ = self.workflows.set(workflows);
    }

    /// `options.agents`: the chat routes of the agents (conversation, messages, answers, attachments).
    pub fn set_chat_agents(&self, agents: Arc<dyn agents::TeamAgentApi>) {
        let _ = self.chat_agents.set(agents);
    }

    pub fn chat_agents(&self) -> Option<&Arc<dyn agents::TeamAgentApi>> {
        self.chat_agents.get()
    }

    pub fn set_chat_invitations(&self) {
        let _ = self.chat_invitations.set(());
    }

    pub fn set_chat_guests(&self) {
        let _ = self.chat_guests.set(());
    }

    pub fn set_chat_invites(&self) {
        let _ = self.chat_invites.set(());
    }

    /// The app's channels for the route groups without a port of their own (projects, explorer, ...).
    pub fn set_app(&self, app: Arc<dyn app_calls::TeamAppCalls>) {
        let _ = self.app.set(app);
    }

    /// The share store and the level rule of project sharing. Without it the project routes serve the project owner and
    /// the admins only, and `project-sharing-v1` is not advertised.
    pub fn set_project_sharing(&self, sharing: Arc<project_sharing::ProjectSharing>) {
        let hook = Arc::clone(&self.access_hook);
        sharing.subscribe(Box::new(move |_| {
            if let Some(hook) = hook.get() {
                hook();
            }
        }));
        let _ = self.project_sharing.set(sharing);
    }

    /// The event sockets ask this to send each member the agents and the runtime state that they may see now. The
    /// first hook stays.
    pub fn on_access_change(&self, hook: Box<dyn Fn() + Send + Sync>) {
        let _ = self.access_hook.set(hook);
    }

    /// A handle that does what [`RouteServices::access_changed`] does, for a callback that outlives this borrow.
    pub fn access_notifier(&self) -> Arc<dyn Fn() + Send + Sync> {
        let hook = Arc::clone(&self.access_hook);
        Arc::new(move || {
            if let Some(hook) = hook.get() {
                hook();
            }
        })
    }

    /// Tells the event sockets that who may read what has changed (a share, a project, an agent that moved).
    pub fn access_changed(&self) {
        if let Some(hook) = self.access_hook.get() {
            hook();
        }
    }

    pub fn project_sharing(&self) -> Option<&Arc<project_sharing::ProjectSharing>> {
        self.project_sharing.get()
    }

    /// `options.agentNotificationLevels` and `options.sidebarPins`.
    pub fn set_member_prefs(&self, prefs: Arc<dyn app_calls::TeamMemberPrefs>) {
        let _ = self.member_prefs.set(prefs);
    }

    /// `options.mcpServerOwners` with `options.mcpAccess`.
    pub fn set_mcp_owners(&self, owners: Arc<dyn admin_tools::TeamMcpOwners>) {
        let _ = self.mcp_owners.set(owners);
    }

    /// `options.storage.usage` with a file filter.
    pub fn set_storage(&self, storage: Arc<dyn admin_tools::TeamStorage>) {
        let _ = self.storage.set(storage);
    }

    /// `options.providerHostSignIns` and the page opener of `options.mcpHostSignIns`: the sign-ins that a peer starts
    /// on the host, with their page in a private tab.
    pub fn set_host_sign_ins(&self, sign_ins: Arc<dyn host_sign_in::TeamHostSignIns>) {
        self.sign_in_relay.set_host_sign_ins(
            Arc::clone(&sign_ins),
            Arc::clone(&self.provider_sign_in_pages),
            Arc::clone(&self.mcp_sign_ins),
        );
        let _ = self.host_sign_ins.set(sign_ins);
    }

    pub fn set_provider_accounts(&self, accounts: Arc<dyn provider_accounts::TeamProviderAccounts>) {
        self.sign_in_relay.set_pages(Arc::clone(&self.provider_account_pages));
        let _ = self.provider_accounts.set(accounts);
    }

    /// `options.hostBorrow` and `options.machine` of the sharing rule routes (`host-borrow-v1`, `machine-load-v1`).
    pub fn set_host_borrow(&self, borrow: Arc<dyn host_borrow::TeamHostBorrow>) {
        let _ = self.host_borrow.set(borrow);
    }

    /// The sign-in relay of the provider accounts (`options.signInRelay`); it serves once the app gives its replay.
    pub fn sign_in_relay(&self) -> &Arc<sign_in_relay::SignInRelayHost> {
        &self.sign_in_relay
    }

    fn relay_ports(&self) -> sign_in_relay::RelayRoutePorts<'_> {
        sign_in_relay::RelayRoutePorts {
            accounts: self.provider_accounts.get(),
            app: self.app.get(),
            owners: self.mcp_owners.get(),
        }
    }

    /// The browser of the host for the sign-in pages.
    fn sign_in_browser(&self) -> Option<&Arc<dyn browser::TeamBrowser>> {
        self.browser.get().map(|gateway| gateway.port())
    }

    /// `options.browser` and `options.browserView`: the browser routes and the live view sessions.
    pub fn set_browser(&self, browser: Arc<dyn browser::TeamBrowser>) {
        self.sign_in_relay.set_browser(Arc::clone(&browser));
        let _ = self.browser.set(crate::browser_view::BrowserViewGateway::new(browser));
    }

    /// The live view gateway (`options.browserView`), when the app has a browser.
    pub fn browser_view(&self) -> Option<&Arc<crate::browser_view::BrowserViewGateway>> {
        self.browser.get()
    }

    pub fn set_push(&self, push: Arc<dyn push::TeamPush>) {
        let _ = self.push.set(push);
    }

    pub fn push(&self) -> Option<&Arc<dyn push::TeamPush>> {
        self.push.get()
    }

    /// `options.liveActivityPush`.
    pub fn set_live_activity(&self, live: Arc<dyn push::TeamLiveActivity>) {
        let _ = self.live_activity.set(live);
    }

    pub fn live_activity(&self) -> Option<&Arc<dyn push::TeamLiveActivity>> {
        self.live_activity.get()
    }

    /// `#sessionUse`: when each session last used the Team API.
    pub fn session_use(&self) -> &Arc<crate::client_use::SessionUse> {
        &self.session_use
    }

    /// `options.clientBrowser`: the hub of the person's own Chrome (the browser tools of the agents use it too).
    pub fn client_browser(&self) -> &Arc<client_browser::ClientBrowserHub> {
        &self.client_browser
    }

    /// `options.liveVoice`: the voice calls with the agents of this computer.
    pub fn live_voice(&self) -> &Arc<live_voice::LiveVoiceCalls> {
        &self.live_voice
    }

    /// `options.agentImport`: the agents that a member brings from another app.
    pub fn set_agent_import(&self, import: Arc<dyn agent_import::TeamAgentImport>) {
        let _ = self.agent_import.set(import);
    }

    /// `options.instanceTransfer`: the agents and settings that go to another computer or come from it.
    pub fn set_instance_transfer(&self, transfer: Arc<dyn instance_transfer::TeamInstanceTransfer>) {
        let _ = self.instance_transfer.set(transfer);
    }

    /// `admin.providers`.
    pub fn set_providers(&self, providers: Arc<dyn providers::TeamProviders>) {
        let _ = self.providers.set(providers);
    }

    pub fn set_provider_settings(&self, settings: Arc<dyn provider_settings::TeamProviderSettings>) {
        let _ = self.provider_settings.set(settings);
    }

    /// `admin.folders` and `admin.channelFolders`.
    pub fn set_folders(&self, folders: Arc<dyn folders::TeamFolders>) {
        let _ = self.folders.set(folders);
    }

    /// The Live Pages of the host's Cloud Sync account, for the phone (`live-pages-v1`).
    pub fn set_live_pages(&self, pages: Arc<dyn live_pages::TeamLivePages>) {
        let _ = self.live_pages.set(pages);
    }

    /// The Velm of the host, read-only, for the phone (`velm-v1`).
    pub fn set_velm(&self, velm: Arc<dyn velm::TeamVelm>) {
        let _ = self.velm.set(velm);
    }

    pub fn set_machine_usage(&self, usage: Arc<dyn machine_usage::TeamMachineUsage>) {
        let _ = self.machine_usage.set(usage);
    }

    pub fn set_voice_server(&self, voice: Arc<dyn voice_server::TeamVoiceServer>) {
        let _ = self.voice_server.set(voice);
    }

    pub fn set_remote_tools(&self, tools: Arc<crate::remote_tools::RemoteTools>) {
        let _ = self.remote_tools.set(tools);
    }

    pub fn set_dev_servers(&self, servers: Arc<dyn remote_tools::TeamDevServers>) {
        let _ = self.dev_servers.set(servers);
    }

    pub fn remote_tools(&self) -> Option<&Arc<crate::remote_tools::RemoteTools>> {
        self.remote_tools.get()
    }

    /// `options.libraryFolders`.
    pub fn set_library_folders(&self, library: Arc<dyn folders::TeamLibraryFolders>) {
        let _ = self.library.set(library);
    }

    /// `options.remoteScreen`: the remote screen gateway of the host (it serves only when the app gives it its port).
    pub fn set_remote_screen(&self, screen: Arc<crate::remote_screen::RemoteScreenGateway>) {
        let _ = self.screen.set(screen);
    }

    /// The remote screen gateway of the host.
    pub fn remote_screen(&self) -> Option<&Arc<crate::remote_screen::RemoteScreenGateway>> {
        self.screen.get()
    }

    /// Where the route groups send their events (the server's event sockets).
    pub fn set_events(&self, events: app_calls::TeamEvents) {
        let _ = self.events.set(events);
    }

    /// The server's event sockets, for the events of the app's services (`projects.subscribe(...)`, ...).
    pub fn events(&self) -> Option<&app_calls::TeamEvents> {
        self.events.get()
    }

    /// `context.claimAgents(agentIds)`: the member gets `manage` on the new agents.
    pub fn claim_agents(&self, member_id: &str, agent_ids: &[String]) {
        if let Some(port) = self.agents.get() {
            port.claim(member_id, agent_ids);
        }
    }

    pub fn require_claim(&self) -> Result<(), HttpError> {
        if self.agents.get().is_none_or(|port| port.can_claim()) {
            return Ok(());
        }
        Err(HttpError::new(503, text("error.team.agentAccessUnreadable")))
    }

    /// `agents.getRuntimeSnapshot()` for the event sockets (none without the agent service).
    pub async fn runtime_snapshot(&self) -> Option<Value> {
        let agents = self.chat_agents.get()?;
        agents.call("agent:get-runtime-snapshot", Value::Null).await.ok()
    }

    /// The stored channel, read as `member`; `None` when the host does not have it.
    pub async fn channel(&self, channel_id: &str, member: &MemberSummary) -> Option<Value> {
        let caller = agents::Caller::of(member);
        let channel = self.chat_agents.get()?.channels("get", Value::from(channel_id), &caller).await.ok()?;
        (!channel.is_null()).then_some(channel)
    }

    /// The capabilities of `#servedCapabilities` whose option is installed and whose routes answer here.
    pub fn served_capabilities(&self) -> HashSet<String> {
        let mut served = HashSet::new();
        if self.vault.get().is_some() {
            served.extend(vault::CAPABILITIES.iter().map(|name| (*name).to_string()));
        }
        if let Some(settings) = self.host_settings.get() {
            served.extend(host_settings::capabilities(settings.as_ref()).into_iter().map(str::to_string));
        }
        if self.host_identity.get().is_some() {
            served.insert(host_identity::CAPABILITY.to_string());
            served.insert(host_identity::APPEARANCE_CAPABILITY.to_string());
        }
        if let Some(update) = self.host_update.get() {
            served.extend(host_update::capabilities(update.as_ref()).into_iter().map(str::to_string));
        }
        if self.chat_agents.get().is_some() {
            served.insert(files::ATTACHMENT_PREVIEW_CAPABILITY.to_string());
            served.extend(agents::CAPABILITIES.iter().map(|name| (*name).to_string()));
            served.insert(peers::CAPABILITY.to_string());
            served.extend(channels::CAPABILITIES.iter().map(|name| (*name).to_string()));
            served.extend(channel_people::CAPABILITIES.iter().map(|name| (*name).to_string()));
            if self.chat_invites.get().is_some() {
                served.insert(channel_people::INVITES_CAPABILITY.to_string());
                served.insert(channel_people::VISITING_CAPABILITY.to_string());
            }
            if self.chat_invitations.get().is_some() {
                served.insert(channel_people::INVITATIONS_CAPABILITY.to_string());
            }
            if self.chat_guests.get().is_some() {
                served.insert(channel_people::GUESTS_CAPABILITY.to_string());
            }
            served.insert(member_prefs::FOLDERS_CAPABILITY.to_string());
            served.extend(threads::CAPABILITIES.iter().map(|name| (*name).to_string()));
            served.extend(agents::QUEUE_CAPABILITIES.iter().map(|name| (*name).to_string()));
            served.extend(chat_extras::AGENT_CAPABILITIES.iter().map(|name| (*name).to_string()));
        }
        if let Some(app) = self.app.get() {
            if app.has("projects:list") {
                served.extend(projects::CAPABILITIES.iter().filter(|name| **name != projects::EXPLORER_CAPABILITY).map(|name| (*name).to_string()));
                if self.project_sharing.get().is_some() && app.has("projects:get-sharing") {
                    served.insert(projects::SHARING_CAPABILITY.to_string());
                }
            }
            if app.has("agent:admin:list-skills") {
                served.insert(admin_tools::SKILLS_CAPABILITY.to_string());
                if app.has(admin_tools::READ_GITHUB_SKILLS) {
                    served.insert(admin_tools::GITHUB_SKILLS_CAPABILITY.to_string());
                }
            }
            if app.has("servers:mcp:list") {
                served.insert(admin_tools::MCP_CAPABILITY.to_string());
                served.insert(admin_tools::MCP_MANY_CAPABILITY.to_string());
                if self.mcp_owners.get().is_some() {
                    served.insert(admin_tools::MCP_MEMBER_ACCESS_CAPABILITY.to_string());
                }
                if app.has("servers:mcp:get-access") {
                    served.insert(admin_tools::MCP_ACCESS_CAPABILITY.to_string());
                }
                if app.has("servers:mcp:sign-in") {
                    served.insert(admin_tools::MCP_SIGN_IN_CAPABILITY.to_string());
                    served.insert(admin_tools::MCP_ACCOUNTS_CAPABILITY.to_string());
                }
                if app.has("servers:mcp:sign-in-app") {
                    served.insert(admin_tools::MCP_SIGN_IN_APP_CAPABILITY.to_string());
                }
            }
            if app.has("storage:get-usage") {
                served.insert(admin_tools::STORAGE_CAPABILITY.to_string());
                served.insert(admin_tools::STORAGE_DISK_CAPABILITY.to_string());
                served.insert(admin_tools::STORAGE_USER_FILES_CAPABILITY.to_string());
                if self.storage.get().is_some() && self.chat_agents.get().is_some() {
                    served.insert(admin_tools::STORAGE_CHANNEL_CAPABILITY.to_string());
                }
            }
            if app.has("explorer:roots") {
                served.insert(projects::EXPLORER_CAPABILITY.to_string());
            }
            if slash_commands::served(app.as_ref()) {
                served.insert(slash_commands::CAPABILITY.to_string());
            }
            served.extend(agent_settings::served(app.as_ref()).into_iter().map(str::to_string));
            served.extend(chat_extras::app_capabilities(app.as_ref()).into_iter().map(str::to_string));
            if app.has(files::LIST_WORKSPACE_DIRECTORY) {
                served.insert(files::WORKSPACE_DIRECTORY_CAPABILITY.to_string());
            }
            served.extend(routines::served(app.as_ref()).into_iter().map(str::to_string));
            served.extend(features::served(app.as_ref()).into_iter().map(str::to_string));
        }
        if self.providers.get().is_some() {
            served.extend(providers::CAPABILITIES.iter().map(|name| (*name).to_string()));
        }
        if self.provider_settings.get().is_some() {
            served.extend(provider_settings::CAPABILITIES.iter().map(|name| (*name).to_string()));
        }
        if self.host_sign_ins.get().is_some() && self.browser.get().is_some() {
            served.insert(host_sign_in::PROVIDER_HOST_SIGN_IN_CAPABILITY.to_string());
        }
        // A person signs in with the browser of this computer or, without one here, with the browser of their computer.
        let signs_in = self.browser.get().is_some() || self.sign_in_relay.served();
        if let Some(accounts) = self.provider_accounts.get().filter(|_| signs_in) {
            served.extend(provider_accounts::CAPABILITIES.iter().map(|name| (*name).to_string()));
            if accounts.live_voice_ready() {
                served.insert(provider_accounts::LIVE_VOICE_ACCOUNT_CAPABILITY.to_string());
            }
        }
        if self.provider_accounts.get().is_some() && self.sign_in_relay.served() {
            served.insert(sign_in_relay::PROVIDER_ACCOUNT_RELAY_V2_CAPABILITY.to_string());
            served.insert(sign_in_relay::PROVIDER_ACCOUNT_RELAY_CAPABILITY.to_string());
        }
        if self.relay_ports().serves_all(&self.sign_in_relay) {
            served.insert(sign_in_relay::SIGN_IN_RELAY_CAPABILITY.to_string());
            served.insert(sign_in_relay::SIGN_IN_RELAY_DEEP_LINK_CAPABILITY.to_string());
        }
        if self.host_borrow.get().is_some() {
            served.insert(host_borrow::HOST_BORROW_CAPABILITY.to_string());
            served.insert(host_borrow::MACHINE_LOAD_CAPABILITY.to_string());
        }
        if self.push.get().is_some() {
            served.extend(push::CAPABILITIES.iter().map(|name| (*name).to_string()));
            if self.workflows.get().is_some() {
                served.insert(push::PUSH_NOTIFICATION_WORKFLOWS_CAPABILITY.to_string());
            }
        }
        if self.live_activity.get().is_some() {
            served.insert(push::LIVE_ACTIVITY_CAPABILITY.to_string());
        }
        if self.folders.get().is_some() {
            served.insert(folders::AGENT_FOLDERS_CAPABILITY.to_string());
            served.insert(folders::AGENT_FOLDER_CREATE_CAPABILITY.to_string());
            served.insert(folders::CHANNEL_FOLDERS_CAPABILITY.to_string());
        }
        if self.library.get().is_some() {
            served.insert(folders::LIBRARY_FOLDERS_CAPABILITY.to_string());
        }
        if self.client_browser.is_wired() {
            served.insert(client_browser::CAPABILITY.to_string());
        }
        if self.live_voice.served() {
            served.insert(live_voice::CAPABILITY.to_string());
        }
        if self.agent_import.get().is_some() {
            served.extend(agent_import::CAPABILITIES.iter().map(|name| (*name).to_string()));
        }
        if self.instance_transfer.get().is_some() {
            served.extend(instance_transfer::CAPABILITIES.iter().map(|name| (*name).to_string()));
        }
        if self.live_pages.get().is_some() {
            served.insert(live_pages::CAPABILITY.to_string());
        }
        if self.velm.get().is_some() {
            served.insert(velm::CAPABILITY.to_string());
        }
        if self.voice_server.get().is_some() {
            served.insert(voice_server::CAPABILITY.to_string());
        }
        if self.remote_tools.get().is_some() {
            served.insert(remote_tools::TERMINALS_CAPABILITY.to_string());
            if self.dev_servers.get().is_some() {
                served.insert(remote_tools::DEV_SERVERS_CAPABILITY.to_string());
            }
        }
        if self.machine_usage.get().is_some() {
            served.insert(machine_usage::CAPABILITY.to_string());
        }
        if self.member_prefs.get().is_some() {
            served.insert(member_prefs::LEVELS_CAPABILITY.to_string());
            served.insert(member_prefs::PINS_CAPABILITY.to_string());
            served.insert(member_prefs::PLACEMENTS_CAPABILITY.to_string());
            served.insert(member_prefs::ARCHIVE_CAPABILITY.to_string());
        }
        if let Some(workflows) = self.workflows.get() {
            served.extend(workflows::capabilities(workflows.as_ref()).into_iter().map(str::to_string));
            if served.contains(features::ROUTINE_RESULTS_CAPABILITY) {
                served.insert(workflows::CHATS.to_string());
            }
        }
        if self.browser.get().is_some() {
            served.extend(browser::CAPABILITIES.iter().map(|name| (*name).to_string()));
        }
        served.extend(chat_more::capabilities(self).into_iter().map(str::to_string));
        served.extend(host_more::capabilities(self).into_iter().map(str::to_string));
        if self.agents.get().is_some_and(|agents| agents.keeps_roles()) {
            served.insert(agent_access::CAPABILITY.to_string());
        }
        if self.screen.get().is_some_and(|screen| screen.served()) {
            served.insert(crate::remote_screen::CAPABILITY.to_string());
            served.insert(crate::remote_screen::SETUP_CAPABILITY.to_string());
        }
        served
    }

    /// The groups in the order of `#handle`; `None` when no group has the route (`"unmatched"`).
    pub async fn route(
        &self,
        front: &TeamHost,
        request: &HostRequest,
        path: &str,
        query: &[(String, String)],
        member: &MemberSummary,
        session_id: Option<&str>,
    ) -> Result<Option<RouteAnswer>, HttpError> {
        let from_chrome = session_id.is_some_and(|session| self.client_browser.shares(session));
        let request = RouteRequest::new(front, request, path, query, member).with_session(session_id).with_chrome(from_chrome);
        if let Some(answer) = host_borrow::route_machine_load(&request, self.host_borrow.get()).await? {
            return Ok(Some(answer));
        }
        if let Some(sharing) = self.project_sharing()
            && !sharing.has_index()
            && !codebot_team::auth::can_administer_server(Some(member.role))
        {
            sharing.wait_for_index(sharing.index_wait()).await;
        }
        let view = agent_view::AgentView::new(&request, self.agents.get()).await;
        self.scope.observe_agents(&view.agents);
        require_visible_target(&request, &view)?;
        let gated = scope_gate::check(&request, &view, self).await?;
        let answer = self.route_groups(&request, &view).await?;
        Ok(answer.map(|answer| match answer {
            RouteAnswer::Json(status, value) if status < 400 => {
                let value = gated.answer(value, &request, &view, self);
                if view.hidden.is_empty() {
                    return RouteAnswer::Json(status, value);
                }
                let hidden = |id: &str| view.hidden.contains(id);
                RouteAnswer::Json(status, hidden_view::hidden_agent_view(&value, &hidden, request.protocol))
            }
            other => other,
        }))
    }

    /// The groups in the order of `#handle`, for one request and its agent view.
    async fn route_groups(
        &self,
        request: &RouteRequest<'_>,
        view: &agent_view::AgentView,
    ) -> Result<Option<RouteAnswer>, HttpError> {
        let path = request.path;
        if let Some(answer) = vault::route_vault(request, self.vault.get()).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) = vault::route_vault_import(request, self.vault.get()).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) = host_identity::route_host_identity(request, self.host_identity.get()).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) = host_settings::route_host_settings(request, self.host_settings.get()).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) = host_update::route_host_update(request, self.host_update.get()).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) = host_more::route_host_more(request, self).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) = agent_access::route_agent_access(request, self.agents.get(), view).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) = client_browser::route_client_browser(request, &self.client_browser).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) = live_voice::route_live_voice(request, &self.live_voice, view).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) = browser::route_browser(request, self.browser.get(), view).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) =
            chat_extras::route_chat_extras(request, self.chat_agents.get(), self.app.get(), view).await?
        {
            return Ok(Some(answer));
        }
        if let Some(answer) = chat_more::route_chat_more(request, self, view).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) = peers::route_peers(request, self.chat_agents.get(), view).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) = channel_people::route_channel_people(request, self.chat_agents.get(), view).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) = channels::route_channels(request, self.chat_agents.get(), view).await? {
            return Ok(Some(answer));
        }
        let prefs = self.member_prefs.get();
        let events = self.events.get();
        let app = self.app.get();
        if let Some(answer) = admin_tools::route_mcp(request, app, self.mcp_owners.get()).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) = admin_tools::route_mcp_access(request, app, self.mcp_owners.get()).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) = admin_tools::route_mcp_sign_in_app(request, app, self.mcp_owners.get()).await? {
            return Ok(Some(answer));
        }
        let mcp_pages = admin_tools::McpSignInPages {
            pages: &self.mcp_sign_ins,
            sign_ins: self.host_sign_ins.get(),
            browser: self.sign_in_browser(),
        };
        if let Some(answer) = admin_tools::route_mcp_sign_in(request, app, self.mcp_owners.get(), mcp_pages).await? {
            return Ok(Some(answer));
        }
        let provider_sign_ins = self.host_sign_ins.get();
        let pages = &self.provider_sign_in_pages;
        if let Some(answer) =
            host_sign_in::route_provider_host_sign_in(request, provider_sign_ins, self.sign_in_browser(), pages).await?
        {
            return Ok(Some(answer));
        }
        let accounts = self.provider_accounts.get();
        let account_pages = &self.provider_account_pages;
        if let Some(answer) =
            provider_accounts::route_provider_accounts(request, accounts, self.sign_in_browser(), account_pages).await?
        {
            return Ok(Some(answer));
        }
        let relay = &self.sign_in_relay;
        if let Some(answer) =
            sign_in_relay::route_sign_in_relay(request, relay, self.relay_ports()).await?
        {
            return Ok(Some(answer));
        }
        let borrow = self.host_borrow.get();
        let sign_in = host_borrow::BorrowSignIn { relay: Some(relay).filter(|relay| relay.served()), accounts };
        if let Some(answer) = host_borrow::route_host_borrow(request, borrow, sign_in).await? {
            return Ok(Some(answer));
        }
        let storage_views = admin_tools::StorageViews {
            storage: self.storage.get(),
            agents: self.chat_agents.get(),
            workflows: self.workflows.get(),
        };
        if let Some(answer) = admin_tools::route_storage(request, app, view, storage_views).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) = providers::route_providers(request, self.providers.get()).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) = provider_settings::route_provider_settings(request, self.provider_settings.get()).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) = push::route_push(request, self.push.get()).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) = push::route_live_activity(request, self.live_activity.get()).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) = folders::route_agent_folders(request, self.folders.get(), view).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) = folders::route_channel_folders(request, self.folders.get()).await? {
            return Ok(Some(answer));
        }
        let shown_workflows = async || admin_tools::visible_workflow_ids(self.workflows.get(), request, view).await;
        if let Some(answer) = folders::route_library_folders(request, self.library.get(), view, shown_workflows).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) = live_pages::route_live_pages(request, self.live_pages.get()).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) = velm::route_velm(request, self.velm.get()).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) = voice_server::route_voice_server(request, self.voice_server.get()).await? {
            return Ok(Some(answer));
        }
        let tools = self.remote_tools.get();
        if let Some(answer) = remote_tools::route_terminals(request, tools).await? {
            return Ok(Some(answer));
        }
        let host_browser = self.browser.get().map(|gateway| gateway.port());
        if let Some(answer) = remote_tools::route_dev_servers(request, tools, self.dev_servers.get(), host_browser, view).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) = machine_usage::route_machine_usage(request, self.machine_usage.get(), view).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) = slash_commands::route_slash_commands(request, app, view).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) = agent_settings::route_agent_settings(request, app, view).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) = admin_tools::route_github_skills(request, app).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) = admin_tools::route_skills(request, app, view).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) = files::route_workspace_directory(request, app, view).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) = files::route_workspace_file(request, app, view).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) = files::route_shared_file(request, app).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) = files::route_attachment_preview(request, self.chat_agents.get()).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) = routines::route_routines(request, app, self.chat_agents.get(), view).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) = features::route_features(request, app).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) = agent_import::route_agent_import(request, self.agent_import.get(), self).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) = instance_transfer::route_instance_transfer(request, self.instance_transfer.get()).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) = member_prefs::route_sidebar_folders(request, self.chat_agents.get(), view).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) = member_prefs::route_notification_levels(request, prefs, view, events, self.chat_agents.get()).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) = member_prefs::route_sidebar_pins(request, prefs, view, events).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) = member_prefs::route_sidebar_placements(request, prefs, events).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) = member_prefs::route_sidebar_archive(request, prefs, events).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) = threads::route_threads(request, self.chat_agents.get(), view).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) = agents::route_agents(request, self.chat_agents.get(), view, self).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) = projects::route_projects(request, self.app.get(), self).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) = projects::route_explorer(request, self.app.get(), self).await? {
            return Ok(Some(answer));
        }
        if path.starts_with("/v1/workflow") {
            let workflows = self.workflows.get();
            if let Some(answer) = workflows::route_workflows(request, workflows, view).await? {
                return Ok(Some(answer));
            }
            if let Some(answer) = workflows::route_workflow_folders(request, workflows, view).await? {
                return Ok(Some(answer));
            }
        }
        Ok(None)
    }

    /// What the event filter needs to judge an event for `member`; `None` when the member sees every agent. Other than
    /// `#blockedAgentIds` it also says yes for the id of a message or a member, so ask it only about the id of an agent.
    pub fn event_member(&self, member: &MemberSummary) -> Option<EventMember<'_>> {
        let port = self.agents.get()?;
        if codebot_team::auth::can_administer_server(Some(member.role)) {
            return None;
        }
        let role = match member.role {
            codebot_team::auth::TeamRole::Owner => "owner",
            codebot_team::auth::TeamRole::Admin => "admin",
            _ => "member",
        };
        if !port.has_access() && !port.limited(&member.id, role) {
            return None;
        }
        Some(EventMember { port, member_id: member.id.clone(), role, scope: &self.scope })
    }

    /// The ids that are not an agent of `member`, as a test for the event filter; `None` when the member sees every
    /// agent. An agent of which the member reads only some chats counts as hidden here: only an event with a row in the
    /// scope rules shows it, through [`scope_gate::member_event`].
    pub fn blocked_for(&self, member: &MemberSummary) -> Option<impl Fn(&str) -> bool + '_> {
        let access = self.event_member(member)?;
        Some(move |agent_id: &str| access.hidden(agent_id))
    }

    /// The ids that the member's own lists must not hold (`#blockedAgentIds` as it was before project sharing): an agent
    /// of which the member reads some chats stays in the member's sidebar.
    pub fn blocked_for_prefs(&self, member: &MemberSummary) -> Option<impl Fn(&str) -> bool + '_> {
        let access = self.event_member(member)?;
        Some(move |agent_id: &str| access.level_none(agent_id))
    }

    pub fn tab_owner_refused_for(&self, member: &MemberSummary) -> Option<impl Fn(&str) -> bool + '_> {
        let port = self.agents.get()?;
        if !port.has_access() || codebot_team::auth::can_administer_server(Some(member.role)) {
            return None;
        }
        let member_id = member.id.clone();
        Some(move |agent_id: &str| {
            agent_id.is_empty()
                || port.level(&member_id, "member", agent_id) == "none"
                || port.scope(&member_id, "member", agent_id).is_scoped()
                || !port.made(&member_id, agent_id)
        })
    }

    /// The agents of the host, once, so that the scope gate knows the main thread of each (events are filtered at once).
    pub async fn learn_agents(&self) -> Vec<Value> {
        let Some(port) = self.agents.get() else { return Vec::new() };
        let agents = port.list_agents().await;
        self.scope.observe_agents(&agents);
        agents
    }
}

/// The level and the scope of one member on the agents, for the event filter.
pub struct EventMember<'a> {
    port: &'a Arc<dyn agent_view::TeamAgents>,
    member_id: String,
    role: &'static str,
    scope: &'a scope_gate::ScopeState,
}

impl EventMember<'_> {
    /// The level is `none` (an unknown agent too, when the store is open).
    pub fn level_none(&self, agent_id: &str) -> bool {
        self.port.has_access() && self.port.level(&self.member_id, self.role, agent_id) == "none"
    }

    pub fn scope(&self, agent_id: &str) -> codebot_host_admin::project_shares::Scope {
        self.port.scope(&self.member_id, self.role, agent_id)
    }

    /// Hidden for an event that has no row: level `none`, or only some chats readable.
    pub fn hidden(&self, agent_id: &str) -> bool {
        self.level_none(agent_id) || self.scope(agent_id).is_scoped()
    }

    /// Judges an event for this member (`capability`: the client can handle a closed chat).
    pub fn event(&self, event: &Value, capability: bool) -> Option<Value> {
        let level_none = |id: &str| self.level_none(id);
        let scope_of = |id: &str| self.scope(id);
        let access = scope_gate::EventAccess {
            level_none: &level_none,
            scope_of: &scope_of,
            capability,
            limited: self.port.limited(&self.member_id, self.role),
            state: self.scope,
            port: Some(self.port),
        };
        scope_gate::member_event(event, &access)
    }
}

/// The check of `#handle` before the routes: an agent of the path (`/v1/agents/<id>`) or of the query (`agentId`,
/// `botId`) that the member cannot see answers 404.
fn require_visible_target(request: &RouteRequest<'_>, view: &agent_view::AgentView) -> Result<(), HttpError> {
    let path_agent = request
        .path
        .strip_prefix("/v1/agents/")
        .and_then(|rest| rest.split('/').next())
        .filter(|raw| !raw.is_empty())
        .map(|raw| codebot_team::host::path_identifier(raw, "agentId"))
        .transpose()?;
    let query_agents = request
        .query
        .iter()
        .filter(|(key, _)| key == "agentId" || key == "botId")
        .map(|(_, value)| value.clone());
    if path_agent.into_iter().chain(query_agents).any(|id| view.hidden.contains(&id)) {
        return Err(HttpError::new(404, text("error.team.agentNotFound")));
    }
    Ok(())
}

/// `text.slice(0, limit)` in UTF-16 units (a surrogate pair cut in half is dropped, where JS keeps the lone half).
pub fn js_slice(text: &str, limit: usize) -> String {
    let mut units = 0;
    let mut end = 0;
    for (index, ch) in text.char_indices() {
        units += ch.len_utf16();
        if units > limit {
            break;
        }
        end = index + ch.len_utf8();
    }
    text[..end].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failure_says_only_what_the_person_may_read() {
        let failed = |message: &str| ServiceFailure::Failed(message.into()).into_http_unhandled();
        let limit = "Keep at most 50 draft attachments.";
        assert_eq!(failed(limit), HttpError::new(500, limit));
        assert_eq!(failed("Unknown agent: agent-1"), HttpError::new(404, "Agent not found."));
        let hidden = failed("EACCES: permission denied, open '/w/file'");
        assert_eq!((hidden.status, hidden.message.as_str()), (500, "Request failed."));
        assert_eq!(hidden.reason.as_deref(), Some("EACCES: permission denied, open '/w/file'"));
    }
}
