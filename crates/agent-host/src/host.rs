//! [`AgentHost`]: the state that the agent channels share, the part of `AgentService` that its handlers reach.
//!
//! One host per app process. The core makes it when it knows the app data folder (the Tauri app); it is idle until
//! the first agent call.
use crate::agent_thread::AgentThread;
use crate::error::{AgentError, AgentResult};
use crate::ports::AgentPorts;
use codebot_runtime::host_ports::{HostCall, NativeHost};
use codebot_app_services::AppServices;
use codebot_bridge::server::{Call, EventSink};
use codebot_db::endpoints::MainDb;
use codebot_db::store::CodeBotDb;
use serde_json::{Map, Value, json};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
use std::task::Poll;

/// The app event of the agent service (`IPC_ENDPOINTS.agent.scopedEvent`, payload `ScopedAgentEvent`).
pub const AGENT_EVENT: &str = "agent:event";
/// `LOCAL_SERVER_ID`: the server of this app.
pub const LOCAL_SERVER_ID: &str = "local";
/// The name of an agent event among `AgentServiceEvents` (`service.on("event", ...)`).
pub const SERVICE_EVENT: &str = "event";

/// What the host needs from its app.
pub struct AgentHostConfig {
    /// `app.getPath("userData")`.
    pub user_data: PathBuf,
    /// `os.homedir()`: the CodeBot folder (`~/CodeBot`) is under it.
    pub home: PathBuf,
    /// `app.getVersion()`: written into the database's migration records.
    pub app_version: String,
    /// The app database of the core (`db_endpoints::register_db`), shared with the runtime's data ports.
    pub db: Arc<MainDb>,
    /// The shared services of the app: the host reads the others (account, host, remote servers) at each call, and
    /// publishes its `AgentServiceEvents` on [`AppServices::agent_events`].
    pub services: AppServices,
}

/// A chat whose notifications the app closes (`NotificationChat`).
#[derive(Debug, Clone, PartialEq)]
pub enum NotificationChat {
    Agent(String),
    Channel(String),
}

/// `closeChatNotifications(serverId, chat)` of the notification feature (SHELL-FEAT).
pub type CloseChatNotifications = Box<dyn Fn(&str, &NotificationChat) + Send + Sync>;

/// The installed `closeChatNotifications` of the notification pipeline.
pub type ChatCloser = Arc<dyn Fn(&str, &NotificationChat) + Send + Sync>;

/// `teamStore.configured ? teamStore.getOwnerMemberId() : null`.
pub type OwnerMemberId = Box<dyn Fn() -> Option<String> + Send + Sync>;

/// Calls from the host into the app shell, and the settings that the service reads once at its start. The defaults
/// do nothing (tests, and a shell without the feature).
pub struct HostHooks {
    pub close_chat_notifications: CloseChatNotifications,
    /// The owner of the team, for the events of one member (default: no team).
    pub owner_member_id: OwnerMemberId,
    /// The provider settings at the start (`offProviders`, `installedCliProviders`, the preferred provider and model,
    /// the request timeouts) of the provider runtime.
    pub providers: crate::providers::runtime::ProviderRuntimeOptions,
    /// The folder of the agents and of their shared files when it is not `<home>/CodeBot`: a server on this computer has
    /// a folder of its own. The files of messages that it sent from `<home>/CodeBot` stay readable.
    pub codebot_folder: Option<PathBuf>,
    /// The app's host: the first renderer call of an agent channel starts the service ([`crate::startup::start`], the
    /// `agentInitialization.start()` of the app's launch). False in tests: nothing starts the providers by itself.
    pub start_on_first_call: bool,
}

impl Default for HostHooks {
    fn default() -> Self {
        Self {
            close_chat_notifications: Box::new(|_, _| {}),
            owner_member_id: Box::new(|| None),
            providers: crate::providers::runtime::ProviderRuntimeOptions::default(),
            codebot_folder: None,
            start_on_first_call: false,
        }
    }
}

/// Where the provider runtime sends its agent events and failures: the host's `#emit` and the service's `failure`
/// event.
struct HostProviderSink(Weak<AgentHost>);

impl crate::providers::ProviderSink for HostProviderSink {
    fn emit(&self, event: Value) {
        if let Some(host) = self.0.upgrade() {
            host.emit(event);
        }
    }

    fn failure(&self, record: Value) {
        if let Some(host) = self.0.upgrade() {
            host.config.services.agent_events().publish(FAILURE_EVENT, &json!([record]));
        }
    }
}

/// The spawner of the provider runtime: its jobs run on the agent thread, in order.
fn provider_spawner(host: Weak<AgentHost>) -> crate::providers::Spawner {
    Arc::new(move |job| host.upgrade().is_some_and(|host| host.spawn(move |_| job)))
}

/// `OWNER_LEFTOVER_KEY` (`src/main/leftover-limits/leftover-host.ts`).
pub const OWNER_LEFTOVER_KEY: &str = "owner";

/// A part's look at each agent event before it is sent (`#emit` of agent-service.ts).
pub type EventObserver = Arc<dyn Fn(&Arc<AgentHost>, &Value) + Send + Sync>;
/// A part that takes an agent event as its own (true: the event is not sent: `channels.event`, `messaging.event`,
/// `tasks.event`).
pub type EventInterceptor = Arc<dyn Fn(&Arc<AgentHost>, &Value) -> bool + Send + Sync>;

/// The stages of `#emit`, each in the order the parts registered (the host setup registers them in the TS order).
#[derive(Default, Clone)]
struct EmitStages {
    before: Vec<EventObserver>,
    intercept: Vec<EventInterceptor>,
    after: Vec<EventObserver>,
}

pub struct AgentHost {
    config: AgentHostConfig,
    hooks: HostHooks,
    /// The notification pipeline's `closeChatNotifications`, set by [`crate::reply_notifications::install`].
    chat_closer: std::sync::RwLock<Option<ChatCloser>>,
    /// The renderer connection (the event sink of the newest renderer call).
    events: Arc<Mutex<Option<EventSink>>>,
    /// `agent:event` payloads in the order they were emitted; one task on the agent thread sends them.
    outbox: tokio::sync::mpsc::UnboundedSender<Value>,
    /// The stages of `#emit`.
    stages: std::sync::RwLock<EmitStages>,
    /// The answers to the engines' port calls (each part registers its own).
    ports: Arc<AgentPorts>,
    /// Where the state of the service changes ([`crate::agent_thread`]).
    thread: AgentThread,
    /// The live conversation snapshots (RT-WIRE3, [`crate::conversation`]).
    conversation: crate::conversation::Conversation,
    restart: crate::restart_resume::State,
    /// The prompts, approvals and browser takeovers (AGENT-ATTN, [`crate::attention`]).
    attention: crate::attention::Attention,
    /// The task threads (AGENT-TASKS, [`crate::threads`]).
    threads: crate::threads::Threads,
    /// The channels (AGENT-TASKS, [`crate::channels`]).
    channels: crate::channels::Channels,
    messaging_threads: crate::messaging_threads::MessagingThreads,
    local_scripts: crate::local_scripts::LocalScripts,
    /// The redaction registry and the MCP probe and sign-in state (AGENT-ATTN, [`crate::service_parts`]).
    parts: crate::service_parts::Parts,
    /// The agent store (AGENT-STORE, [`crate::store`]): made here, started at its first use ([`AgentHost::store`]).
    store: Arc<crate::store::AgentStore>,
    /// The duplication and removal state of the agent lifecycle (AGENT-STORE, [`crate::lifecycle`]).
    lifecycle: crate::lifecycle::Lifecycle,
    /// The runtime engines (RT-WIRE3, [`crate::engines`]): made at their first use.
    engines: crate::engines::HostEngines,
    /// `#stopping`: the service is stopping (`stop()` started).
    stopping: std::sync::atomic::AtomicBool,
    /// `#mcp.redact` (`redactMcpValues` with the MCP gateway's secret values): the MCP part sets it.
    mcp_redactor: std::sync::OnceLock<McpRedactor>,
    mcp_server_owners: OnceLock<Arc<dyn McpServerOwners>>,
    member_rules: OnceLock<Arc<dyn crate::member_rules::MemberRules>>,
    /// The person's own Chrome (`options.clientBrowser`), set when the Team API host serves it.
    client_browser: OnceLock<Arc<dyn codebot_runtime::tools::net::browser::client::ClientBrowser>>,
    /// The turn route (RT-WIRE3, [`crate::turns`]).
    turns: crate::turns::TurnRoute,
    /// The drain, boot and thread routes (AGENT-ENGINES, [`crate::engine_routes`]).
    engine_routes: crate::engine_routes::EngineRoutes,
    /// The provider runtime (AGENT-PROV, [`crate::providers`]): the provider CLIs, their status and their clients.
    providers: Arc<crate::providers::runtime::ProviderRuntime>,
    /// The readers of the provider clients (RT-WIRE3, [`crate::client_reader`]).
    client_readers: crate::client_reader::ClientReaders,
    /// The slash commands of the agents (RT-WIRE3, [`crate::slash_commands`]).
    slash_commands: crate::slash_commands::SlashCommands,
    /// The idle Codex sessions (RT-WIRE3, [`crate::idle_sessions`]).
    idle_sessions: crate::idle_sessions::IdleSessions,
    /// The file history of the provider threads (RT-WIRE3, [`crate::file_history`]).
    file_history: crate::file_history::FileHistory,
    /// The changes of the instructions files during turns (RT-WIRE3, [`crate::instructions`]).
    instructions: crate::instructions::InstructionsChanges,
    /// The usage-limit gate (RT-WIRE3, [`crate::usage_limits`]).
    usage_limits: crate::usage_limits::UsageLimits,
    /// The context compaction (RT-WIRE3, [`crate::compaction`]).
    compaction: crate::compaction::Compaction,
    /// The streamed text buffer (RT-WIRE3, [`crate::deltas`]).
    deltas: crate::deltas::Deltas,
    /// The agent memories of the turns (REV-BD, [`crate::memories`]).
    memories: crate::memories::Memories,
    /// The image and video generation of the turns (RT-WIRE3, [`crate::images`]).
    images: crate::images::Images,
    /// `#drain.scheduleDrain(agentId)`, set by the drain route (AGENT-ENGINES).
    schedule_drain: OnceLock<ScheduleDrain>,
    /// The core's routine timer (`armRoutines`, `holdRoutines`, `releaseRoutines`), given when the core starts it.
    routine_timer: std::sync::RwLock<Option<Arc<dyn codebot_app_services::RoutineTimerControl>>>,
    /// The host itself, for code that has only `&self` (the `AgentService` methods).
    me: Weak<AgentHost>,
    /// The server requests of the providers and the agent tools (AGENT-TOOLS, [`crate::tools`]).
    tools: crate::tools::Tools,
    /// The mailbox: messages, deliveries, queues and attachment files (AGENT-MAILBOX, [`crate::mailbox`]).
    mailbox: crate::mailbox::Mailbox,
    /// The start of the service (`AgentInitializationGate`, RT-WIRE3: [`crate::startup`]).
    initialization: tokio::sync::Mutex<bool>,
    /// The state of the sends (RT-WIRE3, [`crate::delivery`]).
    delivery: crate::delivery::Delivery,
    goals: crate::goals::Goals,
    plan_mode: crate::plan_mode::PlanMode,
    turn_origins: crate::turn_origins::TurnOrigins,
    checkers: crate::checkers::Checkers,
    routine_flows: crate::routine_flows::RoutineFlows,
    /// The first renderer call asked for the start ([`HostHooks::start_on_first_call`]).
    start_requested: std::sync::atomic::AtomicBool,
    /// The chain of `CustomEndpoints` (`#endpoints.runExclusive`): a custom endpoint change and the switch that turns
    /// a provider off run one at a time.
    endpoints: crate::custom_endpoints::CustomEndpoints,
    step_details: crate::step_details::StepDetails,
    peers: crate::peers::PeerState,
}

/// `#mcp.redact`: a text with the MCP gateway's secret values hidden.
/// `#drain.scheduleDrain(agentId)` ([`AgentHost::set_schedule_drain`]).
pub type ScheduleDrain = Arc<dyn Fn(&Arc<AgentHost>, &str) + Send + Sync>;

pub type McpRedactor = Box<dyn Fn(&str) -> String + Send + Sync>;

pub trait McpServerOwners: Send + Sync {
    fn added_by(&self, mcp_server_id: &str, person_id: &str) -> bool;
    fn add(&self, mcp_server_id: &str, person_id: &str) -> Result<(), String>;
    fn remove(&self, mcp_server_id: &str) -> Result<(), String>;
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl AgentHost {
    pub fn new(config: AgentHostConfig) -> Arc<Self> {
        Self::with_hooks(config, HostHooks::default())
    }

    pub fn with_hooks(config: AgentHostConfig, mut hooks: HostHooks) -> Arc<Self> {
        let events: Arc<Mutex<Option<EventSink>>> = Arc::default();
        let (outbox, sent) = tokio::sync::mpsc::unbounded_channel();
        let thread = AgentThread::start();
        let sink = Arc::clone(&events);
        thread.spawn(move || send_agent_events(sent, sink));
        let home_folder = config.home.join("CodeBot");
        let own_folder = hooks.codebot_folder.clone().filter(|folder| *folder != home_folder);
        let earlier_files = own_folder.is_some().then(|| home_folder.join("Shared"));
        let store = Arc::new(crate::store::AgentStore::new(crate::store::StoreConfig {
            user_data: config.user_data.clone(),
            codebot_root: own_folder.unwrap_or(home_folder),
            app_version: config.app_version.clone(),
            db: Arc::clone(&config.db),
        }));
        let mailbox = crate::mailbox::Mailbox::with_files(
            &config.user_data,
            crate::mailbox::AttachmentFiles::new(&config.user_data, store.shared_root()).with_earlier(earlier_files.as_deref()),
            crate::store::StoreDb::new(Arc::clone(&config.db), &config.user_data, &config.app_version),
        );
        let step_details = crate::step_details::StepDetails::new(&config.user_data);
        let provider_options = std::mem::take(&mut hooks.providers);
        let host = Arc::new_cyclic(|me: &Weak<AgentHost>| Self {
            me: me.clone(),
            providers: crate::providers::runtime::ProviderRuntime::new(
                provider_options,
                Arc::new(HostProviderSink(me.clone())),
                provider_spawner(me.clone()),
            ),
            config,
            hooks,
            chat_closer: std::sync::RwLock::new(None),
            events,
            outbox,
            stages: std::sync::RwLock::default(),
            ports: AgentPorts::new(),
            thread,
            conversation: crate::conversation::Conversation::default(),
            restart: Default::default(),
            attention: crate::attention::Attention::default(),
            threads: Default::default(),
            channels: Default::default(),
            messaging_threads: Default::default(),
            local_scripts: Default::default(),
            parts: crate::service_parts::Parts::default(),
            store,
            lifecycle: crate::lifecycle::Lifecycle::default(),
            engines: crate::engines::HostEngines::new(),
            stopping: std::sync::atomic::AtomicBool::new(false),
            mcp_redactor: std::sync::OnceLock::new(),
            mcp_server_owners: OnceLock::new(),
            member_rules: OnceLock::new(),
            client_browser: OnceLock::new(),
            turns: crate::turns::TurnRoute::default(),
            engine_routes: crate::engine_routes::EngineRoutes::default(),
            client_readers: crate::client_reader::ClientReaders::default(),
            slash_commands: crate::slash_commands::SlashCommands::default(),
            idle_sessions: crate::idle_sessions::IdleSessions::default(),
            file_history: crate::file_history::FileHistory::default(),
            instructions: crate::instructions::InstructionsChanges::default(),
            usage_limits: crate::usage_limits::UsageLimits::default(),
            compaction: crate::compaction::Compaction::default(),
            deltas: crate::deltas::Deltas::default(),
            memories: crate::memories::Memories::default(),
            images: crate::images::Images::default(),
            schedule_drain: OnceLock::new(),
            routine_timer: std::sync::RwLock::new(None),
            tools: crate::tools::Tools::default(),
            mailbox,
            initialization: tokio::sync::Mutex::new(false),
            delivery: crate::delivery::Delivery::default(),
            goals: crate::goals::Goals::default(),
            plan_mode: crate::plan_mode::PlanMode::default(),
            turn_origins: crate::turn_origins::TurnOrigins::default(),
            checkers: crate::checkers::Checkers::default(),
            routine_flows: crate::routine_flows::RoutineFlows::default(),
            start_requested: std::sync::atomic::AtomicBool::new(false),
            endpoints: crate::custom_endpoints::CustomEndpoints::default(),
            step_details,
            peers: crate::peers::PeerState::default(),
        });
        host.providers.attach_host(&host);
        host.providers.set_accounts_folder(&host.config.user_data);
        crate::install_parts(&host);
        host
    }

    /// The runtime engines of the host, made at the first call (see [`crate::engines`]).
    pub fn engines(self: &Arc<Self>) -> AgentResult<Arc<codebot_runtime::host_ports::engines::Engines>> {
        self.engines.get(self)
    }

    /// One engine request (`runtime:turns.handleNotification`, ...): it runs on the engines' runtime, and its port
    /// calls come back to the agent thread.
    pub async fn engine_call(
        self: &Arc<Self>,
        method: &str,
        params: Value,
    ) -> Result<Value, codebot_runtime::host_ports::engines::EngineError> {
        self.engines.call(self, method, params).await
    }

    /// A drain request that has its engine now; the future that this gives ends with the request (the drain queue,
    /// [`crate::engines::HostEngines::start_drain`]).
    pub(crate) async fn start_drain(
        self: &Arc<Self>,
        method: &'static str,
        params: Value,
    ) -> Result<
        impl Future<Output = Result<Value, codebot_runtime::host_ports::engines::EngineError>> + Send + use<>,
        codebot_runtime::host_ports::engines::EngineError,
    > {
        self.engines.start_drain(self, method, params).await
    }

    /// `#stopping`.
    pub fn is_stopping(&self) -> bool {
        self.stopping.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Sets `#stopping` (at the start and the end of `stop()`).
    pub fn set_stopping(&self, stopping: bool) {
        self.stopping.store(stopping, std::sync::atomic::Ordering::SeqCst);
    }

    /// Sets `#mcp.redact` (once, at the host setup, by the MCP part).
    pub fn set_mcp_redactor(&self, redact: McpRedactor) {
        if self.mcp_redactor.set(redact).is_err() {
            tracing::warn!("The MCP redaction was already set.");
        }
    }

    pub fn set_mcp_server_owners(&self, owners: Arc<dyn McpServerOwners>) {
        if self.mcp_server_owners.set(owners).is_err() {
            tracing::warn!("The MCP server owners were already set.");
        }
    }

    /// Sets the hub of the person's own Chrome (once, when the Team API host is set up).
    pub fn set_client_browser(&self, hub: Arc<dyn codebot_runtime::tools::net::browser::client::ClientBrowser>) {
        if self.client_browser.set(hub).is_err() {
            tracing::warn!("The client browser was already set.");
        }
    }

    pub fn client_browser(&self) -> Option<Arc<dyn codebot_runtime::tools::net::browser::client::ClientBrowser>> {
        self.client_browser.get().cloned()
    }

    pub fn set_member_rules(&self, rules: Arc<dyn crate::member_rules::MemberRules>) {
        if self.member_rules.set(rules).is_err() {
            tracing::warn!("The member rules were already set.");
        }
    }

    pub fn member_rules(&self) -> Option<Arc<dyn crate::member_rules::MemberRules>> {
        self.member_rules.get().cloned()
    }

    pub fn mcp_server_owners(&self) -> Option<Arc<dyn McpServerOwners>> {
        self.mcp_server_owners.get().cloned()
    }

    /// `#mcp.redact(text)`: the text without the MCP gateway's secret values. Before the MCP part sets it, the
    /// gateway has no secret values, so the text stays as it is.
    pub fn redact_mcp(&self, text: &str) -> String {
        match self.mcp_redactor.get() {
            Some(redact) => redact(text),
            None => text.to_string(),
        }
    }

    /// `#emitError(code, error, agentId, context, link)`: reports the failure (the service event `failure`, the log)
    /// and sends the `error` event with the redacted message.
    pub fn emit_error(
        self: &Arc<Self>,
        code: &str,
        error: &ReportedError,
        agent_id: Option<&str>,
        context: Option<&Map<String, Value>>,
        link: Option<&str>,
    ) {
        let message = self.report_failure(code, error, agent_id, context);
        let mut event = Map::new();
        event.insert("type".into(), json!("error"));
        if let Some(agent_id) = agent_id {
            event.insert("agentId".into(), json!(agent_id));
        }
        event.insert("code".into(), json!(code));
        event.insert("message".into(), json!(message));
        for key in ["provider", "model"] {
            if let Some(value) = context.and_then(|context| context.get(key)).filter(|value| truthy(value)) {
                event.insert(key.into(), value.clone());
            }
        }
        if let Some(link) = link.filter(|link| !link.is_empty()) {
            event.insert("link".into(), json!(link));
        }
        self.emit(Value::Object(event));
    }

    /// `#reportFailure(code, error, agentId, context)`: the service event `failure` (`{...context, code, agentId,
    /// causeCode}`), a warning in the log, and the redacted message.
    pub fn report_failure(
        &self,
        code: &str,
        error: &ReportedError,
        agent_id: Option<&str>,
        context: Option<&Map<String, Value>>,
    ) -> String {
        let cause_code = match context.and_then(|context| context.get("causeCode")).filter(|value| !value.is_null()) {
            Some(cause) => cause.clone(),
            None => json!(codebot_runtime::turn_lifecycle::causes::classify_failure(error.record.as_ref(), &error.message)),
        };
        let mut failure = context.cloned().unwrap_or_default();
        failure.insert("code".into(), json!(code));
        if let Some(agent_id) = agent_id {
            failure.insert("agentId".into(), json!(agent_id));
        }
        failure.insert("causeCode".into(), cause_code.clone());
        self.config.services.agent_events().publish(FAILURE_EVENT, &json!([Value::Object(failure)]));
        let message = self.redact_mcp(&error.message);
        let field = |key: &str| context.and_then(|context| context.get(key)).cloned().unwrap_or(Value::Null);
        tracing::warn!(
            code,
            agent_id = agent_id.unwrap_or_default(),
            provider = %field("provider"),
            model = %field("model"),
            turn_id = %field("turnId"),
            cause_code = %cause_code,
            message = %message.chars().take(DIAGNOSTIC_TEXT_LIMIT).collect::<String>(),
            "An agent error was reported."
        );
        message
    }

    /// The prompts, approvals and browser takeovers (AGENT-ATTN).
    pub fn attention(&self) -> &crate::attention::Attention {
        &self.attention
    }

    /// The task threads (AGENT-TASKS).
    pub fn threads(&self) -> &crate::threads::Threads {
        &self.threads
    }

    /// The channels (AGENT-TASKS).
    pub fn channels(&self) -> &crate::channels::Channels {
        &self.channels
    }

    pub fn messaging_threads(&self) -> &crate::messaging_threads::MessagingThreads {
        &self.messaging_threads
    }

    pub fn local_scripts(&self) -> &crate::local_scripts::LocalScripts {
        &self.local_scripts
    }

    /// The agent store, started: `initialize` runs at the first call (call it on the agent thread) and its outcome
    /// stays, as at the TypeScript app's start.
    pub fn store(&self) -> AgentResult<Arc<crate::store::AgentStore>> {
        self.store.ready()?;
        Ok(Arc::clone(&self.store))
    }

    /// The agent store before its start, for the parts that connect to it at the host setup ([`crate::install_parts`]).
    pub(crate) fn unstarted_store(&self) -> &Arc<crate::store::AgentStore> {
        &self.store
    }

    /// The duplication and removal state of the agent lifecycle (AGENT-STORE).
    pub fn lifecycle(&self) -> &crate::lifecycle::Lifecycle {
        &self.lifecycle
    }

    pub(crate) fn restart(&self) -> &crate::restart_resume::State {
        &self.restart
    }

    /// The state of AGENT-ATTN's AgentService parts.
    pub fn parts(&self) -> &crate::service_parts::Parts {
        &self.parts
    }

    /// Runs `work` on the agent thread ([`crate::agent_thread`]): every channel handler that reads or changes the state
    /// of the service. The future may wait; other jobs run meanwhile, as other handlers do in Electron.
    pub async fn run<T, F, Fut>(self: &Arc<Self>, work: F) -> AgentResult<T>
    where
        T: Send + 'static,
        F: FnOnce(Arc<AgentHost>) -> Fut + Send + 'static,
        Fut: Future<Output = T> + 'static,
    {
        let host = Arc::clone(self);
        self.thread.run(move || work(host)).await
    }

    /// Runs synchronous `work` on the agent thread from a thread that may block, and waits (at once on the agent thread).
    pub fn run_blocking<T, F>(self: &Arc<Self>, work: F) -> AgentResult<T>
    where
        T: Send + 'static,
        F: FnOnce(Arc<AgentHost>) -> T + Send + 'static,
    {
        let host = Arc::clone(self);
        self.thread.run_blocking(move || work(host))
    }

    /// Runs `work`, a future, on the agent thread from a thread that may block, and waits for its result (an engine's port
    /// call whose answer waits). Fails on the agent thread.
    pub fn run_wait<T, F, Fut>(self: &Arc<Self>, work: F) -> AgentResult<T>
    where
        T: Send + 'static,
        F: FnOnce(Arc<AgentHost>) -> Fut + Send + 'static,
        Fut: Future<Output = T> + 'static,
    {
        let host = Arc::clone(self);
        self.thread.run_wait(move || work(host))
    }

    /// Sends `work` to the agent thread without waiting.
    pub fn spawn<F, Fut>(self: &Arc<Self>, work: F) -> bool
    where
        F: FnOnce(Arc<AgentHost>) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + 'static,
    {
        let host = Arc::clone(self);
        self.thread.spawn(move || work(host))
    }

    /// The tokio runtime of the agent thread ([`crate::agent_thread::AgentThread::runtime`]).
    pub fn agent_runtime(&self) -> Option<&tokio::runtime::Handle> {
        self.thread.runtime()
    }

    /// True on the agent thread.
    pub fn on_agent_thread(&self) -> bool {
        self.thread.is_current()
    }

    /// The engines' side of the ports ([`NativeHost`] for `HostLink::attach_native`): each call is answered on the
    /// agent thread by [`AgentPorts`].
    pub fn native_host(self: &Arc<Self>) -> Arc<dyn NativeHost> {
        Arc::new(HostPorts(Arc::downgrade(self)))
    }

    /// The mailbox (`MailboxStore`): run a change with [`crate::mailbox::Mailbox::with`] on the agent thread.
    pub fn mailbox(&self) -> &crate::mailbox::Mailbox {
        &self.mailbox
    }

    /// The start of the service ([`crate::startup::start`]): held while it runs, true once it succeeded.
    pub(crate) fn initialization(&self) -> &tokio::sync::Mutex<bool> {
        &self.initialization
    }

    /// The state of the sends (`#pendingUserSends`, `#stoppedTurns`, `#failedStops`, `#fromChrome`).
    pub fn delivery(&self) -> &crate::delivery::Delivery {
        &self.delivery
    }

    /// The live conversation snapshots (`ConversationRuntime`).
    pub fn conversation(&self) -> &crate::conversation::Conversation {
        &self.conversation
    }

    /// The native port host of the engines: a part registers its answers with [`AgentPorts::answer`].
    pub fn ports(&self) -> &Arc<AgentPorts> {
        &self.ports
    }

    pub fn checkers(&self) -> &crate::checkers::Checkers {
        &self.checkers
    }

    pub fn routine_flows(&self) -> &crate::routine_flows::RoutineFlows {
        &self.routine_flows
    }

    pub fn goals(&self) -> &crate::goals::Goals {
        &self.goals
    }

    pub fn turn_origins(&self) -> &crate::turn_origins::TurnOrigins {
        &self.turn_origins
    }

    pub fn plan_mode(&self) -> &crate::plan_mode::PlanMode {
        &self.plan_mode
    }

    /// The app data folder (`app.getPath("userData")`).
    pub fn user_data(&self) -> &Path {
        &self.config.user_data
    }

    /// The user's home folder (`os.homedir()`).
    pub fn home(&self) -> &Path {
        &self.config.home
    }

    pub fn app_version(&self) -> &str {
        &self.config.app_version
    }

    /// The shared app database handle.
    pub fn main_db(&self) -> &Arc<MainDb> {
        &self.config.db
    }

    /// The provider runtime ([`crate::providers`]).
    pub fn providers(&self) -> &Arc<crate::providers::runtime::ProviderRuntime> {
        &self.providers
    }

    /// The readers of the provider clients ([`crate::client_reader`]).
    pub fn client_readers(&self) -> &crate::client_reader::ClientReaders {
        &self.client_readers
    }

    /// The slash commands of the agents ([`crate::slash_commands`]).
    pub fn slash_commands(&self) -> &crate::slash_commands::SlashCommands {
        &self.slash_commands
    }

    /// The tool router's state ([`crate::tools`]).
    pub fn tools(&self) -> &crate::tools::Tools {
        &self.tools
    }

    /// The routine timer of the core, when it runs.
    pub fn routine_timer(&self) -> Option<Arc<dyn codebot_app_services::RoutineTimerControl>> {
        self.routine_timer.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    /// Keeps the routine timer of the core ([`codebot_app_services::AgentService::set_routine_timer`]).
    pub fn set_routine_timer(&self, timer: Arc<dyn codebot_app_services::RoutineTimerControl>) {
        *self.routine_timer.write().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(timer);
    }

    /// The host as an `Arc` (`None` while it is dropped), for code that has only `&self`.
    pub fn arc(&self) -> Option<Arc<AgentHost>> {
        self.me.upgrade()
    }

    /// The image and video generation of the turns ([`crate::images`]).
    pub fn images(&self) -> &crate::images::Images {
        &self.images
    }

    /// The agent memories of the turns ([`crate::memories`]).
    pub fn memories(&self) -> &crate::memories::Memories {
        &self.memories
    }

    /// The streamed text buffer ([`crate::deltas`]).
    pub fn deltas(&self) -> &crate::deltas::Deltas {
        &self.deltas
    }

    /// The context compaction ([`crate::compaction`]).
    pub fn compaction(&self) -> &crate::compaction::Compaction {
        &self.compaction
    }

    /// The usage-limit gate ([`crate::usage_limits`]).
    pub fn usage_limits(&self) -> &crate::usage_limits::UsageLimits {
        &self.usage_limits
    }

    /// Sets `#drain.scheduleDrain` (the drain route, once).
    pub fn set_schedule_drain(&self, hook: ScheduleDrain) {
        if self.schedule_drain.set(hook).is_err() {
            tracing::warn!("The drain hook of the host was already set.");
        }
    }

    /// `#drain.scheduleDrain(agentId)`: the drain scheduler looks at the agent's queue soon. Before the drain route
    /// is set, nothing drains (no engine runs).
    pub fn schedule_drain(self: &Arc<Self>, agent_id: &str) {
        if crate::mailbox::peers::is_address(agent_id) {
            self.peers.wake();
            return;
        }
        match self.schedule_drain.get() {
            Some(schedule) => schedule(self, agent_id),
            None => tracing::debug!(agent_id, "A drain was asked for before the drain route was set."),
        }
    }

    /// The changes of the instructions files during turns ([`crate::instructions`]).
    pub fn instructions(&self) -> &crate::instructions::InstructionsChanges {
        &self.instructions
    }

    /// The file history of the provider threads ([`crate::file_history`]).
    pub fn step_details(&self) -> &crate::step_details::StepDetails {
        &self.step_details
    }

    pub fn peers(&self) -> &crate::peers::PeerState {
        &self.peers
    }

    pub fn file_history(&self) -> &crate::file_history::FileHistory {
        &self.file_history
    }

    /// The idle Codex sessions ([`crate::idle_sessions`]).
    pub fn idle_sessions(&self) -> &crate::idle_sessions::IdleSessions {
        &self.idle_sessions
    }

    /// The turn route: every provider event of a turn and every turn operation ([`crate::turns`]).
    pub fn turns(&self) -> &crate::turns::TurnRoute {
        &self.turns
    }

    /// The drain, boot and thread routes (AGENT-ENGINES).
    pub fn engine_routes(&self) -> &crate::engine_routes::EngineRoutes {
        &self.engine_routes
    }

    /// The shared services of the app.
    pub fn services(&self) -> &AppServices {
        &self.config.services
    }

    /// Runs `work` on the open app database. The first call opens it (`db:init` with this app's folder and version),
    /// as `CodeBotDatabase.initialize` does at the agent store's start. Blocking: call it from a blocking thread.
    pub fn with_db<T>(&self, work: impl FnOnce(&CodeBotDb) -> T) -> AgentResult<T> {
        let init = json!({
            "userData": self.config.user_data.display().to_string(),
            "appVersion": self.config.app_version,
        });
        self.config.db.call("db:init", &init).map_err(|error| AgentError::new(error.message))?;
        self.config.db.with_db(work).ok_or_else(|| AgentError::new("The database is not open."))
    }

    /// The event sink of the renderer (the last call's), for a call made inside the process (the Team API), so that
    /// call keeps the renderer's sink.
    pub fn event_sink(&self) -> Option<EventSink> {
        lock(&self.events).clone()
    }

    /// `#endpoints.runExclusive(...)`: holds the chain of the custom endpoints until the guard drops.
    pub(crate) async fn endpoints_exclusive(&self) -> tokio::sync::OwnedMutexGuard<()> {
        self.endpoints.exclusive().await
    }

    /// `#endpoints`: the custom endpoints ([`crate::custom_endpoints`]).
    pub fn endpoints(&self) -> &crate::custom_endpoints::CustomEndpoints {
        &self.endpoints
    }

    /// Keeps the event sink of a renderer call: the host sends its events there (the core has one client).
    pub fn remember(&self, call: &Call) {
        *lock(&self.events) = Some(call.events.clone());
        self.start_once();
    }

    /// Starts the service once, in the background, when the app's host does (`start_on_first_call`): the core calls it
    /// at the app's launch (`index.ts`: `agentInitialization.start()` once the services are built), the first renderer
    /// call too. Without the hook (tests) it does nothing.
    pub fn start_once(&self) {
        if self.hooks.start_on_first_call
            && !self.start_requested.swap(true, std::sync::atomic::Ordering::SeqCst)
            && let Some(host) = self.me.upgrade()
        {
            host.spawn(|host| async move {
                if let Err(error) = crate::startup::start(&host).await {
                    tracing::error!(error = %error.message, "Unable to initialize the local agent backend.");
                }
            });
        }
    }

    /// Adds a stage that sees each event before it is sent (live voice). The usage pools and the steer after a turn
    /// start see it before all stages.
    pub fn observe_events_before(&self, observer: impl Fn(&Arc<AgentHost>, &Value) + Send + Sync + 'static) {
        self.change_stages(|stages| stages.before.push(Arc::new(observer)));
    }

    /// Adds a stage that may take an event as its own (`channels.event`, `messaging.event`, `tasks.event`).
    pub fn intercept_events(&self, interceptor: impl Fn(&Arc<AgentHost>, &Value) -> bool + Send + Sync + 'static) {
        self.change_stages(|stages| stages.intercept.push(Arc::new(interceptor)));
    }

    /// Adds a stage that sees each sent event after the listeners (`#providerStatusChanged` and the slash commands of
    /// a `status` event).
    pub fn observe_events_after(&self, observer: impl Fn(&Arc<AgentHost>, &Value) + Send + Sync + 'static) {
        self.change_stages(|stages| stages.after.push(Arc::new(observer)));
    }

    fn change_stages(&self, change: impl FnOnce(&mut EmitStages)) {
        change(&mut self.stages.write().unwrap_or_else(PoisonError::into_inner));
    }

    /// `#emit(event, memberId)` of `AgentService`, synchronous as in TypeScript: the stages before, then a part may
    /// take the event; else `this.emit("event", event, memberId)`: the listeners of the service (args
    /// `[event, memberId?]` on [`AppServices::agent_events`]) and `agent:event` to the renderer with the payload
    /// `{ serverId: "local", event }` (`ScopedAgentEvent`; not a leftover reminder of another member:
    /// `leftoverEventForLocal`); then the stages after. The renderer gets the events in the order of the calls.
    /// False when the event was not sent to a renderer (taken by a part, or no renderer is connected: Electron then
    /// sends to no window and keeps nothing).
    pub fn emit_event(self: &Arc<Self>, event: Value, member_id: Option<&str>) -> bool {
        // A copy of the lists, so a stage may emit again.
        let stages = self.stages.read().unwrap_or_else(PoisonError::into_inner).clone();
        crate::delivery::observe(self, &event);
        crate::providers::failover::observe(self, &event);
        for observer in &stages.before {
            observer(self, &event);
        }
        if stages.intercept.iter().any(|intercept| intercept(self, &event)) {
            return false;
        }
        // The thread of a chat of people belongs to its people: the Team API sends the event only to them (and takes the
        // list out), and this computer's window gets it only when its person may be in the chat.
        let chat_people = crate::channels::people::event_people(self, &event);
        let shared = match &chat_people {
            Some(people) => {
                let mut shared = event.clone();
                shared["onlyToMembers"] = json!(people);
                shared
            }
            None => event.clone(),
        };
        let args = match member_id {
            Some(member) => json!([shared, member]),
            None => json!([shared]),
        };
        self.config.services.agent_events().publish(SERVICE_EVENT, &args);
        let sent = self.leftover_event_for_local(&event, member_id)
            && chat_people.as_ref().is_none_or(|people| crate::channels::people::local_may_see(self, people))
            && lock(&self.events).is_some()
            && self.outbox.send(json!({ "serverId": LOCAL_SERVER_ID, "event": event })).is_ok();
        for observer in &stages.after {
            observer(self, &event);
        }
        sent
    }

    /// The owner's member id in the team (none when there is no team).
    pub fn owner_member_id(&self) -> Option<String> {
        (self.hooks.owner_member_id)()
    }

    /// `leftoverEventForLocal(event, memberId, ownerMemberId)`.
    fn leftover_event_for_local(&self, event: &Value, member_id: Option<&str>) -> bool {
        event.get("type").and_then(Value::as_str) != Some("leftover-reminder")
            || member_id.is_none_or(|member| {
                member == OWNER_LEFTOVER_KEY || Some(member) == (self.hooks.owner_member_id)().as_deref()
            })
    }

    /// `forwardAgentEvent("local", event)` of the main process: the event goes to the window only (the sidebar layout
    /// and pin events), with no stages and no service listeners. `false` when there is no window link.
    pub fn forward_agent_event(&self, event: Value) -> bool {
        lock(&self.events).is_some() && self.outbox.send(json!({ "serverId": LOCAL_SERVER_ID, "event": event })).is_ok()
    }

    /// [`AgentHost::emit_event`] with no member.
    pub fn emit(self: &Arc<Self>, event: Value) -> bool {
        self.emit_event(event, None)
    }

    /// [`AgentHost::emit`] for async callers.
    pub async fn emit_agent_event(self: &Arc<Self>, event: Value) -> bool {
        self.emit(event)
    }

    /// `closeChatNotifications(serverId, chat)`.
    pub fn close_chat_notifications(&self, server_id: &str, chat: &NotificationChat) {
        (self.hooks.close_chat_notifications)(server_id, chat);
        let closer = self.chat_closer.read().unwrap_or_else(|poisoned| poisoned.into_inner()).clone();
        if let Some(closer) = closer {
            closer(server_id, chat);
        }
    }

    /// Where `closeChatNotifications` goes besides the shell hook: the notification pipeline.
    pub fn set_chat_closer(&self, closer: ChatCloser) {
        *self.chat_closer.write().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(closer);
    }
}

/// [`NativeHost`] of a host: the port calls and events of the engines, answered on the agent thread.
/// The service event of a reported failure (`this.emit("failure", ...)`).
pub const FAILURE_EVENT: &str = "failure";

/// The service event of a message that came to an agent (from a person or another agent) or to a channel (from a
/// person). The workflows with a Message trigger start on it.
pub const MESSAGE_EVENT: &str = "message-received";

/// Origins of recent messages that an agent sent while it worked for a workflow run: message id -> `{ workflowId, runId }`.
/// A later message that the receiver sends in answer keeps the origin, so a loop through agents is still found.
static MESSAGE_ORIGINS: std::sync::Mutex<Vec<(String, Value)>> = std::sync::Mutex::new(Vec::new());
const MESSAGE_ORIGIN_LIMIT: usize = 1_000;

/// Remembers the origin of a message.
pub fn remember_message_origin(message_id: &str, origin: &Value) {
    let mut known = MESSAGE_ORIGINS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if known.len() >= MESSAGE_ORIGIN_LIMIT {
        known.remove(0);
    }
    known.push((message_id.to_owned(), origin.clone()));
}

/// The origin of a message, if a workflow run made it.
pub fn message_origin(message_id: &str) -> Option<Value> {
    let known = MESSAGE_ORIGINS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    known.iter().rev().find(|(id, _)| id == message_id).map(|(_, origin)| origin.clone())
}

/// The origin of the work of an agent turn, from the deliveries of the turn: the run of a workflow that handed the
/// work over, or the origin of a message that came from such a run.
pub fn turn_origin(deliveries: &[Value]) -> Option<Value> {
    deliveries.iter().find_map(|context| {
        let delivery = context.get("delivery")?;
        let sender = delivery.get("sender")?;
        if sender.get("kind").and_then(Value::as_str) == Some("routine") {
            let (workflow, run) = (sender.get("routineId")?.as_str()?, sender.get("runId")?.as_str()?);
            return Some(json!({ "workflowId": workflow, "runId": run }));
        }
        message_origin(delivery.get("messageId")?.as_str()?)
    })
}

impl AgentHost {
    /// Tells the listeners that a message came: to `agent_ids`, or to the channel `channel_id`. `origin` is
    /// `{ workflowId, runId }` when a workflow run made the message (a person's message has none).
    pub fn message_received(&self, agent_ids: &[String], channel_id: Option<&str>, message_id: &str, text: &str, origin: Option<&Value>) {
        let event = json!({
            "agentIds": agent_ids, "channelId": channel_id, "messageId": message_id, "text": text,
            "origin": origin.cloned().unwrap_or(Value::Null),
        });
        self.config.services.agent_events().publish(MESSAGE_EVENT, &json!([event]));
    }
}

/// `DIAGNOSTIC_TEXT_LIMIT` of `shortenDiagnostic`.
const DIAGNOSTIC_TEXT_LIMIT: usize = 2_000;

/// A JavaScript truthy value (for the optional fields that TypeScript copies with `context?.x ? ... : {}`).
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(on) => *on,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0 && !number.is_nan()),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// The `error` of `#emitError` and `#reportFailure`: the text TypeScript reports (`error.message` of an `Error`, else
/// `String(error)`), and the value that `classifyFailure` reads (`None` for a thrown text).
#[derive(Debug, Clone, PartialEq)]
pub struct ReportedError {
    pub message: String,
    pub record: Option<Value>,
}

impl ReportedError {
    /// An `Error` with `message` (and the `code` of a Node error, such as `ENOENT`).
    pub fn error(message: impl Into<String>, code: Option<&str>) -> Self {
        let message = message.into();
        let mut record = Map::new();
        record.insert("message".into(), json!(message));
        if let Some(code) = code {
            record.insert("code".into(), json!(code));
        }
        Self { message, record: Some(Value::Object(record)) }
    }

    /// A thrown text.
    pub fn text(message: impl Into<String>) -> Self {
        Self { message: message.into(), record: None }
    }
}

impl From<&AgentError> for ReportedError {
    fn from(error: &AgentError) -> Self {
        Self::error(error.message.clone(), None)
    }
}

struct HostPorts(Weak<AgentHost>);

impl HostPorts {
    /// Answers `call` on the agent thread. The receiver gets `None` when the answer waits (the first poll shows it), then
    /// the answer; it gets nothing when the agent thread has ended. `None`: there is no host.
    fn answers(&self, call: &HostCall, forked: bool) -> Option<std::sync::mpsc::Receiver<Option<Result<Value, String>>>> {
        let (tell, told) = std::sync::mpsc::channel();
        let call = call.clone();
        self.0.upgrade()?.spawn(move |host| async move {
            let ports = host.ports();
            let mut answer: Pin<Box<dyn Future<Output = Result<Value, String>> + '_>> =
                if forked { Box::pin(ports.handle_forked(&call)) } else { Box::pin(ports.handle_async(&call)) };
            let answer = match std::future::poll_fn(|cx| Poll::Ready(answer.as_mut().poll(cx))).await {
                Poll::Ready(answer) => answer,
                Poll::Pending => {
                    let _ = tell.send(None);
                    answer.await
                }
            };
            crate::ports::log_missing_port(&call, &answer);
            if forked && let Err(error) = &answer {
                tracing::warn!(name = %call.name, error, "A call that the engines do not wait for failed.");
            }
            let _ = tell.send(Some(answer));
        });
        Some(told)
    }
}

impl NativeHost for HostPorts {
    fn call(&self, call: &HostCall) -> Result<Value, String> {
        let host = self.0.upgrade().ok_or_else(|| AgentError::text("error.app.notReady").message)?;
        if host.on_agent_thread() {
            return NativeHost::call(host.ports().as_ref(), call);
        }
        let call = call.clone();
        host.run_wait(move |host| async move {
            let answer = host.ports().handle_async(&call).await;
            crate::ports::log_missing_port(&call, &answer);
            answer
        })
        .map_err(|error| error.message)?
    }

    fn call_waiting(&self, call: &HostCall, on_wait: &mut dyn FnMut()) -> Result<Value, String> {
        if self.0.upgrade().is_some_and(|host| host.on_agent_thread()) {
            return self.call(call);
        }
        let answers = self.answers(call, false);
        while let Some(told) = answers.as_ref().and_then(|answers| answers.recv().ok()) {
            match told {
                None => on_wait(),
                Some(answer) => return answer,
            }
        }
        Err(AgentError::text("error.app.notReady").message)
    }

    fn call_forked(&self, call: &HostCall) {
        if self.0.upgrade().is_some_and(|host| host.on_agent_thread()) {
            let _ = self.call(call);
        } else if let Some(answers) = self.answers(call, true) {
            let _ = answers.recv();
        }
    }

    fn request_ended(&self, scope: &'static str, ctx: &str) {
        if let Some(host) = self.0.upgrade() {
            host.ports().request_ended(scope, ctx);
        }
    }

    fn notify(&self, event: &'static str, payload: &Value) -> bool {
        let Some(host) = self.0.upgrade() else { return false };
        let payload = payload.clone();
        host.run_blocking(move |host| host.ports().notify(event, &payload)).unwrap_or(false)
    }
}

/// The task that sends `agent:event` to the renderer, one event after the other.
async fn send_agent_events(mut sent: tokio::sync::mpsc::UnboundedReceiver<Value>, sink: Arc<Mutex<Option<EventSink>>>) {
    while let Some(payload) = sent.recv().await {
        let target = lock(&sink).clone();
        if let Some(target) = target {
            target.emit(AGENT_EVENT, payload).await;
        }
    }
}

#[cfg(test)]
mod origin_tests {
    use super::*;

    #[test]
    fn the_origin_of_a_turn_is_the_workflow_run_or_a_message_that_a_run_made() {
        let routine = json!({ "delivery": { "messageId": "m1", "sender": { "kind": "routine", "routineId": "w", "runId": "r" } } });
        assert_eq!(turn_origin(&[routine]), Some(json!({ "workflowId": "w", "runId": "r" })));
        let person = json!({ "delivery": { "messageId": "m-person", "sender": { "kind": "user" } } });
        assert_eq!(turn_origin(&[person]), None);
        remember_message_origin("m-agent", &json!({ "workflowId": "w2", "runId": "r2" }));
        let agent = json!({ "delivery": { "messageId": "m-agent", "sender": { "kind": "agent", "agentId": "a" } } });
        assert_eq!(turn_origin(&[agent]), Some(json!({ "workflowId": "w2", "runId": "r2" })));
    }
}
