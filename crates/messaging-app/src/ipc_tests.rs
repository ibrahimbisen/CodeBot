//! Replays tests/fixtures/messaging-ipc.json against the Rust channels of `ipc.rs`. tools/record-messaging-ipc.ts
//! recorded it from the Electron handlers of the 33 Slack, Discord, Telegram, direct-mode and host channels over the
//! TypeScript `MessagingService`, started as the app starts it. Each step keeps the answer (or the error's text and
//! reference), the calls it made in their order, and the state after it.
//!
//! The doubles here play the recorder's fakes: the store (the seeded connections and allowed roles; the memory store
//! keeps the SQL ordering of the roles), the history (it notes `forget`), the token file (a fake cipher; a file it
//! cannot decrypt for the `unreadable` scenario), the agents, the sidebar layout, the drivers of the three platforms
//! (their direct ones too), the relay ingress, the direct-mode port, the account (`requestAuthorized`; the unlink and
//! link calls of the registry's missing methods through [`Bindings::test`]), the Slack Web API of `auth.revoke` (a
//! local server) and the remote servers. Nothing reaches a real platform or service.
use async_trait::async_trait;
use codebot_app_services::{
    AgentService, AppServices, AuthRequest, CentralAuth, HostService, RemoteRequestInit, RemoteServers, ServiceError,
};
use codebot_messaging::direct::driver::DirectClientOptions;
use codebot_messaging::direct::vault::{MemoryVault, TokenVault};
use codebot_messaging::direct::{DirectError, DirectErrorCode, DirectOrigins, DirectProbe, DirectTokens};
use codebot_messaging::discord::api::{DiscordApi, DiscordApiRequest, DiscordUploadFile};
use codebot_messaging::history::{MemoryHistoryStore, MessagingHistoryStore, ThreadedEntry};
use codebot_messaging::host::MessagingHost;
use codebot_messaging::ingress::{GuildListener, Ingress, Release, RoutesListener, StateListener};
use codebot_messaging::store::{
    AllowedRole, AllowedSender, ConnectionChanges, ConnectionRecord, Link, LinkInput, MemoryMessagingStore,
    MessagingStore, Ping, PingInput, SenderKind, StoreError,
};
use codebot_messaging::telegram::gateway::{TelegramCallResult, TelegramGateway};
use codebot_messaging::types::{
    AdapterError, AdapterResult, AnswerFile, ConnectionIdentity, ConnectionState, ContextEntry, DriverOptions,
    HistoryFilter, InboundFile, IngressState, MessageBody, MessageTarget, MessagingAdapter, MessagingDriver,
    MessagingPlaces, MessagingTransport, Platform, RecentMessages, RoleSummary, StatusReaction, TransportSink,
    UploadResult,
};
use serde_json::{Map, Value, json};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::app::{MessagingApp, MessagingAppConfig};
use crate::bindings::test::FakeSidebar;
use crate::credentials::{CREDENTIAL_FILE, CredentialState};
use crate::direct::DirectPort;
use crate::error::AppError;

const FIXTURE: &str = include_str!("../tests/fixtures/messaging-ipc.json");

fn fixture() -> Value {
    serde_json::from_str(FIXTURE).expect("the fixture is JSON")
}

/// The calls of a scenario, in their order, from every double.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<Value>>>);

impl Log {
    fn push(&self, call: Value) {
        self.0.lock().unwrap().push(call);
    }
    fn len(&self) -> usize {
        self.0.lock().unwrap().len()
    }
    fn since(&self, start: usize) -> Vec<Value> {
        self.0.lock().unwrap()[start..].to_vec()
    }
}

fn strings(value: Option<&Value>) -> Vec<String> {
    value.and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect()
}

/// `failure(spec)` of the recorder (`{ message, reference?, code?, status? }`) as a registry error, with the reference
/// `errorReference` gives it: the explicit one, else `http/<status>[/<code>]`, else `code/<code>`.
fn service_failure(spec: &Value) -> ServiceError {
    let message = spec["message"].as_str().unwrap_or_default();
    let code = spec.get("code").and_then(Value::as_str);
    let reference = match (spec.get("reference").and_then(Value::as_str), spec.get("status").and_then(Value::as_u64)) {
        (Some(reference), _) => Some(reference.to_owned()),
        (None, Some(status)) => Some(code.map_or_else(|| format!("http/{status}"), |code| format!("http/{status}/{code}"))),
        (None, None) => code.map(|code| format!("code/{code}")),
    };
    match reference {
        Some(reference) => ServiceError::with_reference(message, reference),
        None => ServiceError::new(message),
    }
}

fn app_failure(spec: &Value) -> AppError {
    let error = service_failure(spec);
    AppError::with_reference(error.message, error.reference.as_deref())
}

// --- the store and the history ---------------------------------------------------------------------------------------

/// The messaging store: the connections as seeded (the recorder's ids), the roles and links in the memory store.
#[derive(Default)]
struct FixtureStore {
    connections: Mutex<Vec<ConnectionRecord>>,
    created: AtomicUsize,
    /// The connections whose roles were ever set (the recorder lists them, also when empty).
    role_ids: Mutex<BTreeSet<String>>,
    inner: MemoryMessagingStore,
}

impl MessagingStore for FixtureStore {
    fn connections(&self) -> Vec<ConnectionRecord> {
        self.connections.lock().unwrap().clone()
    }
    fn connection_for_workspace(&self, platform: Platform, workspace_id: &str) -> Option<ConnectionRecord> {
        self.connections().into_iter().find(|record| record.platform == platform && record.workspace_id == workspace_id)
    }
    fn connection(&self, connection_id: &str) -> Option<ConnectionRecord> {
        self.connections().into_iter().find(|record| record.connection_id == connection_id)
    }
    fn ensure_connection(&self, platform: Platform, workspace_id: &str, name: &str) -> Result<ConnectionRecord, StoreError> {
        if let Some(record) = self.connection_for_workspace(platform, workspace_id) {
            return Ok(record);
        }
        let record = ConnectionRecord {
            connection_id: format!("messaging-new-{}", self.created.fetch_add(1, Ordering::SeqCst) + 1),
            platform,
            workspace_id: workspace_id.to_owned(),
            workspace_name: name.to_owned(),
            enabled: false,
            bot_user_id: None,
            app_id: None,
            orchestrator_agent_id: None,
            last_error_code: None,
        };
        self.connections.lock().unwrap().push(record.clone());
        Ok(record)
    }
    fn update_connection(&self, connection_id: &str, changes: ConnectionChanges) {
        let mut connections = self.connections.lock().unwrap();
        let Some(record) = connections.iter_mut().find(|record| record.connection_id == connection_id) else { return };
        if let Some(value) = changes.enabled {
            record.enabled = value;
        }
        if let Some(value) = changes.workspace_name {
            record.workspace_name = value;
        }
        if let Some(value) = changes.bot_user_id {
            record.bot_user_id = value;
        }
        if let Some(value) = changes.app_id {
            record.app_id = value;
        }
        if let Some(value) = changes.orchestrator_agent_id {
            record.orchestrator_agent_id = value;
        }
        if let Some(value) = changes.last_error_code {
            record.last_error_code = value;
        }
    }
    fn allowed_roles(&self, connection_id: &str) -> Vec<AllowedRole> {
        self.inner.allowed_roles(connection_id)
    }
    fn replace_allowed_roles(&self, connection_id: &str, roles: &[AllowedRole]) {
        self.role_ids.lock().unwrap().insert(connection_id.to_owned());
        self.inner.replace_allowed_roles(connection_id, roles);
    }
    fn allowed_senders(&self, connection_id: &str) -> Vec<AllowedSender> {
        self.inner.allowed_senders(connection_id)
    }
    fn set_allowed_sender_read_only(&self, connection_id: &str, sender_id: &str, read_only: bool) -> bool {
        self.inner.set_allowed_sender_read_only(connection_id, sender_id, read_only)
    }
    fn add_allowed_sender(&self, connection_id: &str, id: &str, kind: SenderKind, name: &str) {
        self.inner.add_allowed_sender(connection_id, id, kind, name);
    }
    fn remove_allowed_sender(&self, connection_id: &str, sender_id: &str) {
        self.inner.remove_allowed_sender(connection_id, sender_id);
    }
    fn save_pings(&self, input: &PingInput) {
        self.inner.save_pings(input);
    }
    fn pings(&self, connection_id: &str, platform_channel_id: &str, thread_key: &str) -> Vec<Ping> {
        self.inner.pings(connection_id, platform_channel_id, thread_key)
    }
    fn link(&self, link_id: &str) -> Option<Link> {
        self.inner.link(link_id)
    }
    fn link_by_key(&self, connection_id: &str, platform_channel_id: &str, thread_key: &str) -> Option<Link> {
        self.inner.link_by_key(connection_id, platform_channel_id, thread_key)
    }
    fn link_for_thread(&self, thread_id: &str) -> Option<Link> {
        self.inner.link_for_thread(thread_id)
    }
    fn links(&self, agent_id: &str) -> Vec<Link> {
        self.inner.links(agent_id)
    }
    fn execution_threads(&self) -> Vec<(String, String)> {
        self.inner.execution_threads()
    }
    fn ensure_link(&self, input: &LinkInput) -> Result<Link, StoreError> {
        self.inner.ensure_link(input)
    }
    fn touch(&self, link_id: &str, history_cursor: Option<&str>) {
        self.inner.touch(link_id, history_cursor);
    }
    fn delete_for_agent(&self, agent_id: &str) -> Result<Vec<String>, codebot_messaging::store::StoreError> {
        self.inner.delete_for_agent(agent_id)
    }
    fn restore_orchestrator(&self, agent_id: &str, connection_ids: &[String]) {
        self.inner.restore_orchestrator(agent_id, connection_ids);
    }
    fn thread_ids_for_agent(&self, agent_id: &str) -> Vec<String> {
        self.inner.thread_ids_for_agent(agent_id)
    }
}

/// The history: the memory store, and the connections it forgot.
#[derive(Default)]
struct HistorySpy {
    inner: MemoryHistoryStore,
    forgotten: Mutex<Vec<String>>,
}

impl MessagingHistoryStore for HistorySpy {
    fn save(&self, connection_id: &str, channel: &str, thread_key: &str, author_id: &str, entry: &ContextEntry, saved_at: &str) -> bool {
        self.inner.save(connection_id, channel, thread_key, author_id, entry, saved_at)
    }
    fn between(&self, connection_id: &str, channel: &str, thread_key: &str, after_id: Option<&str>, before_id: &str) -> Vec<ContextEntry> {
        self.inner.between(connection_id, channel, thread_key, after_id, before_id)
    }
    fn latest(&self, connection_id: &str, channel: &str, limit: usize) -> Vec<ThreadedEntry> {
        self.inner.latest(connection_id, channel, limit)
    }
    fn recent(&self, connection_id: &str, channel: &str, thread_key: Option<&str>, limit: usize, filter: &HistoryFilter) -> Vec<ContextEntry> {
        self.inner.recent(connection_id, channel, thread_key, limit, filter)
    }
    fn save_file_path(&self, connection_id: &str, channel: &str, message_id: &str, file_id: &str, path: &str, size: u64) -> bool {
        self.inner.save_file_path(connection_id, channel, message_id, file_id, path, size)
    }
    fn saved_file(&self, connection_id: &str, channel: &str, message_id: &str, file_id: &str) -> Option<String> {
        self.inner.saved_file(connection_id, channel, message_id, file_id)
    }
    fn prune(&self, saved_before: &str) -> Vec<String> {
        self.inner.prune(saved_before)
    }
    fn forget_message(&self, connection_id: &str, channel: &str, message_id: &str, author_id: &str) -> Vec<String> {
        self.inner.forget_message(connection_id, channel, message_id, author_id)
    }
    fn edit_message(&self, connection_id: &str, channel: &str, message_id: &str, author_id: &str, text: &str) {
        self.inner.edit_message(connection_id, channel, message_id, author_id, text);
    }
    fn trim_files(&self, connection_id: &str, max_bytes: u64) -> Vec<String> {
        self.inner.trim_files(connection_id, max_bytes)
    }
    fn forget(&self, connection_id: &str) -> Vec<String> {
        self.forgotten.lock().unwrap().push(connection_id.to_owned());
        self.inner.forget(connection_id)
    }
}

// --- the services of other owners ------------------------------------------------------------------------------------

/// The agents: their ids; a new profile is `agent-new-<n>`, noted with its memories.
struct FakeAgents {
    ids: Mutex<BTreeSet<String>>,
    created: AtomicUsize,
    log: Log,
}

#[async_trait]
impl AgentService for FakeAgents {
    async fn list_agents(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(self.ids.lock().unwrap().iter().map(|id| json!({ "id": id, "name": id })).collect())
    }
    async fn create_agent_profile(&self, input: Value) -> Result<Value, ServiceError> {
        self.log.push(json!({ "call": "profile", "input": input }));
        let id = format!("agent-new-{}", self.created.fetch_add(1, Ordering::SeqCst) + 1);
        self.ids.lock().unwrap().insert(id.clone());
        Ok(json!({ "id": id, "name": input["name"] }))
    }
    async fn create_memory(&self, input: Value) -> Result<Value, ServiceError> {
        self.log.push(json!({ "call": "memory", "agentId": input["agentId"], "text": input["text"] }));
        Ok(json!({ "id": "memory" }))
    }
    async fn delete_agent(&self, agent_id: &str) -> Result<(), ServiceError> {
        self.ids.lock().unwrap().remove(agent_id);
        Ok(())
    }
}

/// The account: `requestAuthorized` answers by path (`{ $fail }` fails).
struct FakeAccount {
    answers: Map<String, Value>,
    log: Log,
}

#[async_trait]
impl CentralAuth for FakeAccount {
    async fn request_authorized(
        &self,
        path: &str,
        init: AuthRequest,
        _timeout_ms: Option<u64>,
    ) -> Result<Value, ServiceError> {
        let body: Value = init.body.as_deref().map_or(Value::Null, |body| serde_json::from_str(body).unwrap());
        self.log.push(json!({ "call": "authorize", "path": path, "body": body }));
        let answer = self.answers.get(path).cloned().unwrap_or(Value::Null);
        if let Some(fail) = answer.get("$fail") {
            return Err(service_failure(fail));
        }
        Ok(answer)
    }
}

/// The host: its team server id (`readHostId()`).
struct FakeHost(Option<String>);

#[async_trait]
impl HostService for FakeHost {
    async fn team_server_id(&self) -> Option<String> {
        self.0.clone()
    }
}

/// The remote servers: the capabilities and the answers by route (`{ $fail: { status, message, code } }` fails as a
/// `RemoteRequestError`, whose reference is `http/<status>[/<code>]`).
struct FakeServers {
    capabilities: BTreeSet<String>,
    answers: Map<String, Value>,
    log: Log,
}

#[async_trait]
impl RemoteServers for FakeServers {
    async fn supports_capability(&self, _server_id: &str, capability: &str) -> bool {
        self.capabilities.contains(capability)
    }
    async fn request(&self, server_id: &str, path: &str, init: RemoteRequestInit) -> Result<Value, ServiceError> {
        self.log.push(json!({
            "call": "remote",
            "serverId": server_id,
            "path": path,
            "method": init.method.as_deref().unwrap_or("GET"),
            "body": init.body.unwrap_or(Value::Null),
        }));
        let answer = self.answers.get(path).cloned().unwrap_or(Value::Null);
        if let Some(fail) = answer.get("$fail") {
            let status = fail["status"].as_u64().unwrap_or_default();
            let reference = match fail.get("code").and_then(Value::as_str) {
                Some(code) => format!("http/{status}/{code}"),
                None => format!("http/{status}"),
            };
            return Err(ServiceError::with_reference(fail["message"].as_str().unwrap_or_default(), reference));
        }
        Ok(answer)
    }
}

// --- the relay ingress, the direct port and the drivers ---------------------------------------------------------------

struct FakeTelegram {
    available: bool,
    fails: bool,
    log: Log,
}

#[async_trait]
impl TelegramGateway for FakeTelegram {
    fn available(&self) -> bool {
        self.available
    }
    async fn call(&self, bot_id: &str, method: &str, params: Value) -> AdapterResult<TelegramCallResult> {
        self.log.push(json!({ "call": "telegram", "botId": bot_id, "method": method, "params": params }));
        if self.fails {
            return Err(AdapterError::other("The relay is offline."));
        }
        Ok(TelegramCallResult::default())
    }
    async fn download(&self, _file_token: &str, _destination: &Path, _max_bytes: u64) -> AdapterResult<()> {
        Err(AdapterError::other("unused: download"))
    }
    async fn upload(&self, _upload_token: &str, _path: &Path) -> AdapterResult<i64> {
        Err(AdapterError::other("unused: upload"))
    }
}

struct NoDiscord;

#[async_trait]
impl DiscordApi for NoDiscord {
    async fn call(&self, _request: DiscordApiRequest, _file: Option<DiscordUploadFile>) -> AdapterResult<Value> {
        Err(AdapterError::other("unused: discord"))
    }
}

/// The relay ingress: its state, its Telegram route, the Telegram holds and the reconnects.
struct FakeIngress {
    state: IngressState,
    telegram: Arc<FakeTelegram>,
    holds: Arc<AtomicUsize>,
    reconnects: AtomicUsize,
}

impl Ingress for FakeIngress {
    fn acquire(&self, platform: Platform) -> Release {
        if platform != Platform::Telegram {
            return Release::none();
        }
        self.holds.fetch_add(1, Ordering::SeqCst);
        let holds = Arc::clone(&self.holds);
        Release::new(move || {
            holds.fetch_sub(1, Ordering::SeqCst);
        })
    }
    fn state(&self) -> IngressState {
        self.state
    }
    fn on_state(&self, _listener: StateListener) -> Release {
        Release::none()
    }
    fn on_linked_routes(&self, _platform: Platform, _listener: RoutesListener) -> Release {
        Release::none()
    }
    fn on_discord_routes(&self, _listener: GuildListener) -> Release {
        Release::none()
    }
    fn telegram(&self) -> Arc<dyn TelegramGateway> {
        Arc::clone(&self.telegram) as Arc<dyn TelegramGateway>
    }
    fn discord(&self) -> Arc<dyn DiscordApi> {
        Arc::new(NoDiscord)
    }
    fn reconnect(&self) {
        self.reconnects.fetch_add(1, Ordering::SeqCst);
    }
}

/// The direct-mode port: the probes by platform (`{ $fail: { code, message } }` fails), and a save or forget that
/// fails.
struct FakeDirect {
    setup: Value,
    log: Log,
    vault: Arc<MemoryVault>,
}

fn tokens_json(tokens: &DirectTokens) -> Value {
    let mut value = json!({ "botToken": tokens.bot_token });
    if let Some(app_token) = &tokens.app_token {
        value["appToken"] = json!(app_token);
    }
    value
}

fn direct_failure(spec: &Value) -> DirectError {
    let code: DirectErrorCode = serde_json::from_value(spec["code"].clone()).expect("a direct error code");
    DirectError::new(code, spec["message"].as_str().unwrap_or_default())
}

#[async_trait]
impl DirectPort for FakeDirect {
    async fn probe(&self, platform: Platform, tokens: &DirectTokens, place: Option<&str>) -> Result<DirectProbe, DirectError> {
        self.log.push(json!({
            "call": "direct.probe",
            "platform": platform.as_str(),
            "tokens": tokens_json(tokens),
            "place": place,
        }));
        let Some(answer) = self.setup.get("probe").and_then(|probes| probes.get(platform.as_str())) else {
            return Err(DirectError::new(DirectErrorCode::PlatformError, "No probe."));
        };
        if let Some(fail) = answer.get("$fail") {
            return Err(direct_failure(fail));
        }
        let mut probe = answer.clone();
        probe["platform"] = json!(platform.as_str());
        Ok(serde_json::from_value(probe).expect("a probe"))
    }
    async fn save(&self, connection_id: &str, platform: Platform, tokens: &DirectTokens) -> Result<(), DirectError> {
        self.log.push(json!({
            "call": "direct.save",
            "connectionId": connection_id,
            "platform": platform.as_str(),
            "tokens": tokens_json(tokens),
        }));
        match self.setup.get("saveFails") {
            Some(fail) => Err(direct_failure(fail)),
            None => self.vault.set(connection_id, tokens).await,
        }
    }
    async fn forget(&self, connection_id: &str) -> Result<bool, DirectError> {
        self.log.push(json!({ "call": "direct.forget", "connectionId": connection_id }));
        match self.setup.get("forgetFails") {
            Some(fail) => Err(direct_failure(fail)),
            None => {
                self.vault.delete(connection_id).await?;
                Ok(true)
            }
        }
    }
}

/// The drivers of the recorder: an adapter follows `setup.adapters` of its connection; a transport, that of the
/// connection of its identity's workspace.
struct FakeDriver {
    platform: Platform,
    required: &'static str,
    specs: Value,
    store: Arc<FixtureStore>,
}

fn spec_of(specs: &Value, connection_id: &str) -> Value {
    specs.get(connection_id).cloned().unwrap_or_else(|| json!({}))
}

impl MessagingDriver for FakeDriver {
    fn platform(&self) -> Platform {
        self.platform
    }
    fn required_credential(&self) -> &'static str {
        self.required
    }
    fn create_adapter(
        &self,
        _credentials: &HashMap<String, String>,
        options: DriverOptions,
    ) -> Result<Arc<dyn MessagingAdapter>, AdapterError> {
        let record = self.store.connection(&options.connection_id);
        Ok(Arc::new(FakeAdapter { platform: self.platform, spec: spec_of(&self.specs, &options.connection_id), record }))
    }
    fn create_transport(
        &self,
        _credentials: &HashMap<String, String>,
        identity: &ConnectionIdentity,
    ) -> Result<Arc<dyn MessagingTransport>, AdapterError> {
        let state = self
            .store
            .connection_for_workspace(self.platform, &identity.workspace_id)
            .and_then(|record| spec_of(&self.specs, &record.connection_id).get("transport").cloned())
            .map_or(ConnectionState::Connected, |state| serde_json::from_value(state).expect("a connection state"));
        Ok(Arc::new(FakeTransport(state)))
    }
}

struct FakeTransport(ConnectionState);

#[async_trait]
impl MessagingTransport for FakeTransport {
    fn start(&self, sink: Arc<dyn TransportSink>) {
        sink.state(self.0, None);
    }
    async fn stop(&self) {}
}

struct FakeAdapter {
    platform: Platform,
    spec: Value,
    record: Option<ConnectionRecord>,
}

fn unused<T>() -> AdapterResult<T> {
    Err(AdapterError::other("unused"))
}

#[async_trait]
impl MessagingAdapter for FakeAdapter {
    fn platform(&self) -> Platform {
        self.platform
    }
    async fn identify(&self) -> AdapterResult<ConnectionIdentity> {
        let identify = self.spec.get("identify").cloned().unwrap_or_else(|| json!({}));
        if let Some(state) = identify.get("state") {
            return Err(AdapterError::Connection(serde_json::from_value(state.clone()).expect("a connection state")));
        }
        if let Some(error) = identify.get("error").and_then(Value::as_str) {
            return Err(AdapterError::other(error));
        }
        if let Some(identity) = identify.get("ok") {
            return Ok(serde_json::from_value(identity.clone()).expect("an identity"));
        }
        let record = self.record.clone();
        Ok(ConnectionIdentity {
            workspace_id: record.as_ref().map(|record| record.workspace_id.clone()).unwrap_or_default(),
            workspace_name: record.map(|record| record.workspace_name).unwrap_or_default(),
            bot_user_id: "bot".into(),
            app_id: "app".into(),
            missing_scopes: Vec::new(),
        })
    }
    async fn post(&self, _target: &MessageTarget, _body: &MessageBody) -> AdapterResult<String> {
        unused()
    }
    async fn edit(&self, _target: &MessageTarget, _message_id: &str, _body: &MessageBody) -> AdapterResult<String> {
        unused()
    }
    async fn post_private(&self, _: &MessageTarget, _: &str, _: &str, _: Option<&str>) -> AdapterResult<()> {
        unused()
    }
    async fn react(&self, _: &MessageTarget, _: &str, _: StatusReaction, _: bool) -> AdapterResult<()> {
        unused()
    }
    async fn post_answer(&self, _: &MessageTarget, _: &str, _: Option<&str>) -> AdapterResult<String> {
        unused()
    }
    async fn upload(&self, _: &MessageTarget, _: &[AnswerFile]) -> AdapterResult<UploadResult> {
        unused()
    }
    async fn history(&self, _: &str, _: &str, _: Option<&str>, _: &str) -> AdapterResult<Vec<ContextEntry>> {
        unused()
    }
    async fn recent(&self, _: &str, _: Option<&str>, _: usize, _: &HistoryFilter) -> AdapterResult<RecentMessages> {
        unused()
    }
    async fn download(&self, _: &InboundFile, _: &Path, _: u64) -> AdapterResult<()> {
        unused()
    }
    async fn author_name(&self, _: &str) -> AdapterResult<String> {
        unused()
    }
    async fn place_name(&self, _: &str) -> AdapterResult<String> {
        unused()
    }
    async fn places(&self) -> AdapterResult<MessagingPlaces> {
        unused()
    }
    async fn roles(&self) -> AdapterResult<Vec<RoleSummary>> {
        match self.spec.get("roles") {
            Some(Value::Array(list)) => Ok(serde_json::from_value(Value::Array(list.clone())).expect("roles")),
            Some(fail) => Err(AdapterError::Discord {
                op: "roles".into(),
                code: fail["fail"].as_str().unwrap_or_default().to_owned(),
                retry_after_ms: None,
            }),
            None => Ok(Vec::new()),
        }
    }
    fn mention(&self, user_id: &str) -> String {
        user_id.to_owned()
    }
}

// --- the Slack Web API ------------------------------------------------------------------------------------------------

/// A local server for `auth.revoke`: it notes each request and answers the scenario's body (or `{ $status }`).
async fn slack_server(answer: Value, log: Log) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("a local port");
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let answer = answer.clone();
            let log = log.clone();
            tokio::spawn(async move {
                let mut buffer = Vec::new();
                let mut chunk = [0_u8; 4096];
                // The head, then the body of its Content-Length.
                let (head, length) = loop {
                    let Ok(read) = socket.read(&mut chunk).await else { return };
                    if read == 0 {
                        return;
                    }
                    buffer.extend_from_slice(&chunk[..read]);
                    if let Some(end) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buffer[..end]).into_owned();
                        let length = head
                            .lines()
                            .find_map(|line| {
                                let (name, value) = line.split_once(':')?;
                                name.eq_ignore_ascii_case("content-length").then(|| value.trim().parse::<usize>().ok())?
                            })
                            .unwrap_or(0);
                        break (head, end + 4 + length);
                    }
                };
                while buffer.len() < length {
                    let Ok(read) = socket.read(&mut chunk).await else { return };
                    if read == 0 {
                        break;
                    }
                    buffer.extend_from_slice(&chunk[..read]);
                }
                let mut lines = head.lines();
                let request_line = lines.next().unwrap_or_default().to_owned();
                let mut parts = request_line.split(' ');
                let method = parts.next().unwrap_or_default().to_owned();
                let path = parts.next().unwrap_or_default().split('?').next().unwrap_or_default().to_owned();
                let authorization = lines.find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("authorization").then(|| value.trim().to_owned())
                });
                log.push(json!({ "call": "slack", "method": method, "path": path, "authorization": authorization }));
                let (status, body) = match answer.get("$status").and_then(Value::as_u64) {
                    Some(status) => (status, "unavailable".to_owned()),
                    None => (200, answer.to_string()),
                };
                let content_type = if status == 200 { "application/json" } else { "text/plain" };
                let response = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    format!("http://{address}")
}

// --- the environment --------------------------------------------------------------------------------------------------

struct Env {
    app: Arc<MessagingApp>,
    store: Arc<FixtureStore>,
    history: Arc<HistorySpy>,
    agents: Arc<FakeAgents>,
    sidebar: Option<Arc<FakeSidebar>>,
    ingress: Arc<FakeIngress>,
    /// The connections of the scenario's token file that the cipher cannot open.
    unreadable: Vec<String>,
    log: Log,
    _folder: tempfile::TempDir,
}

/// `normalize` of the recorder: the nonce and the key of an install are random.
fn normalize(value: &Value) -> Value {
    match value {
        Value::Object(record) => Value::Object(
            record
                .iter()
                .map(|(key, entry)| {
                    let entry = match key.as_str() {
                        "hostNonce" => json!("<nonce>"),
                        "hostPublicKey" => json!("<key>"),
                        _ => normalize(entry),
                    };
                    (key.clone(), entry)
                })
                .collect(),
        ),
        Value::Array(list) => Value::Array(list.iter().map(normalize).collect()),
        other => other.clone(),
    }
}

async fn environment(setup: &Value) -> Env {
    let folder = tempfile::tempdir().expect("a temporary folder");
    let user_data: PathBuf = folder.path().to_path_buf();
    let log = Log::default();

    let store = Arc::new(FixtureStore::default());
    for record in setup.get("connections").and_then(Value::as_array).into_iter().flatten() {
        let mut full = json!({
            "botUserId": null, "appId": null, "orchestratorAgentId": null, "lastErrorCode": null, "enabled": true,
        });
        for (key, value) in record.as_object().unwrap() {
            full[key] = value.clone();
        }
        store.connections.lock().unwrap().push(serde_json::from_value(full).expect("a connection record"));
    }
    for (connection_id, roles) in setup.get("roles").and_then(Value::as_object).into_iter().flatten() {
        let roles: Vec<AllowedRole> = serde_json::from_value(roles.clone()).unwrap();
        store.replace_allowed_roles(connection_id, &roles);
    }
    let history = Arc::new(HistorySpy::default());

    let agents = Arc::new(FakeAgents {
        ids: Mutex::new(strings(setup.get("agents")).into_iter().collect()),
        created: AtomicUsize::new(0),
        log: log.clone(),
    });
    let services = AppServices::default();
    services.install_agents(Arc::clone(&agents) as Arc<dyn AgentService>);
    services.install_account(Arc::new(FakeAccount {
        answers: setup.get("account").and_then(Value::as_object).cloned().unwrap_or_default(),
        log: log.clone(),
    }));
    let host_id = match setup.get("hostId") {
        Some(Value::Null) => None,
        Some(Value::String(id)) => Some(id.clone()),
        _ => Some("host-1".to_owned()),
    };
    services.install_host(Arc::new(FakeHost(host_id)));
    let remote = setup.get("remote");
    services.install_servers(Arc::new(FakeServers {
        capabilities: strings(remote.and_then(|remote| remote.get("capabilities"))).into_iter().collect(),
        answers: remote.and_then(|remote| remote.get("answers")).and_then(Value::as_object).cloned().unwrap_or_default(),
        log: log.clone(),
    }));

    // The token file: decrypted values, or a file of `unreadable` connections the cipher cannot open.
    let unreadable = strings(setup.get("unreadable"));
    if !unreadable.is_empty() {
        let connections: Map<String, Value> =
            unreadable.iter().map(|id| (id.clone(), json!("bm90LWVuY3J5cHRlZA=="))).collect();
        std::fs::write(user_data.join(CREDENTIAL_FILE), json!({ "version": 1, "connections": connections }).to_string())
            .unwrap();
    }

    let slack_origin = slack_server(setup.get("slack").cloned().unwrap_or_else(|| json!({ "ok": true, "revoked": true })), log.clone()).await;
    let (events, mut host_events) = tokio::sync::mpsc::channel(64);
    tokio::spawn(async move { while host_events.recv().await.is_some() {} });
    let origins = DirectOrigins {
        slack_api: slack_origin,
        discord_api: "http://127.0.0.1:9".into(),
        discord_gateway: "ws://127.0.0.1:9".into(),
        telegram_api: "http://127.0.0.1:9".into(),
    };
    // The key store of direct mode: the tokens of the seeded direct connections (the recorder's direct drivers take
    // the credential values without a key store), and what the direct port saves.
    let vault = Arc::new(MemoryVault::default());
    if let Some(credentials) = setup.get("credentials").and_then(Value::as_object) {
        for (connection_id, values) in credentials {
            if values.get("mode").and_then(Value::as_str) == Some("direct") {
                let tokens = DirectTokens { bot_token: format!("token-{connection_id}"), app_token: None };
                vault.set(connection_id, &tokens).await.unwrap();
            }
        }
    }
    let host = Arc::new(MessagingHost::with_settings(
        events,
        Arc::clone(&vault) as Arc<dyn TokenVault>,
        None,
        origins,
        DirectClientOptions::default(),
    ));
    let config = MessagingAppConfig {
        user_data,
        services,
        db: Arc::new(codebot_db::endpoints::MainDb::new(None)),
        host: Arc::clone(&host),
        whatsapp: None,
        cipher: Arc::new(codebot_services::FakeCipher { persist: true }),
    };
    let app = MessagingApp::with_stores(
        config,
        Arc::clone(&store) as Arc<dyn MessagingStore>,
        Arc::clone(&history) as Arc<dyn MessagingHistoryStore>,
    );

    // The drivers: the recorder's, for relay and direct connections; no WhatsApp driver.
    let specs = setup.get("adapters").cloned().unwrap_or_else(|| json!({}));
    for (platform, required) in [(Platform::Slack, "botToken"), (Platform::Discord, "guildId"), (Platform::Telegram, "botId")] {
        let driver = || -> Arc<dyn MessagingDriver> {
            Arc::new(FakeDriver { platform, required, specs: specs.clone(), store: Arc::clone(&store) })
        };
        host.drivers().register(driver(), None);
        host.drivers().register_direct(driver());
    }
    host.drivers().unregister(Platform::Whatsapp);

    // The relay ingress and the direct port.
    let ingress_setup = setup.get("ingress").cloned().unwrap_or_else(|| json!({}));
    let ingress = Arc::new(FakeIngress {
        state: serde_json::from_value(ingress_setup.get("state").cloned().unwrap_or_else(|| json!("online"))).unwrap(),
        telegram: Arc::new(FakeTelegram {
            available: ingress_setup.get("telegram").and_then(Value::as_bool).unwrap_or(false),
            fails: ingress_setup.get("callFails").and_then(Value::as_bool).unwrap_or(false),
            log: log.clone(),
        }),
        holds: Arc::new(AtomicUsize::new(0)),
        reconnects: AtomicUsize::new(0),
    });
    app.set_ingress(Arc::clone(&ingress) as Arc<dyn Ingress>);
    app.set_direct(Arc::new(FakeDirect {
        setup: setup.get("direct").cloned().unwrap_or_else(|| json!({})),
        log: log.clone(),
        vault,
    }));

    // The calls of the account that the registry has no method for yet, the agent checks and the sidebar.
    let test = &app.bindings().test;
    let busy: BTreeSet<String> = strings(setup.get("busy")).into_iter().collect();
    *test.deletes.lock().unwrap() = Some(Arc::new(move |agent: &str| {
        if busy.contains(agent) { Err(AppError::new("The agent is working.")) } else { Ok(()) }
    }));
    *test.chat_ids.lock().unwrap() = Some(strings(setup.get("chatIds")).into_iter().collect());
    let unlink_fails = setup.get("unlinkFails").cloned().unwrap_or_else(|| json!({}));
    let unlinks = log.clone();
    *test.unlinks.lock().unwrap() = Some(Arc::new(move |what: &str, host_id: &str, id: &str| {
        unlinks.push(json!({ "call": "unlink", "what": what, "hostId": host_id, "id": id }));
        match unlink_fails.get(what) {
            Some(fail) => Err(app_failure(fail)),
            None => Ok(()),
        }
    }));
    let link = setup.get("telegramLink").cloned().unwrap_or_else(|| json!({ "botUsername": "CodeBotRelayBot", "code": "LINK1234" }));
    let links = log.clone();
    *test.telegram_links.lock().unwrap() = Some(Arc::new(move |host_id: &str| {
        links.push(json!({ "call": "telegramLink", "hostId": host_id }));
        match link.get("$fail") {
            Some(fail) => Err(app_failure(fail)),
            None => Ok(link.clone()),
        }
    }));
    let opens = log.clone();
    *test.opens.lock().unwrap() = Some(Arc::new(move |url: &str| {
        opens.push(json!({ "call": "open", "url": url }));
        Ok(())
    }));
    let notes = log.clone();
    *test.notes.lock().unwrap() = Some(Arc::new(move |note: Value| notes.push(note)));
    let sidebar = match setup.get("sidebar") {
        Some(Value::Bool(false)) => None,
        layout => {
            let sidebar = Arc::new(FakeSidebar::default());
            *sidebar.layout.lock().unwrap() =
                layout.cloned().unwrap_or_else(|| json!({ "sections": [], "agentAssignments": {} }));
            if setup.get("sidebarFails") == Some(&Value::Bool(true)) {
                *sidebar.fails.lock().unwrap() = Some(AppError::new("The sidebar could not be saved."));
            }
            Some(sidebar)
        }
    };
    *test.sidebar.lock().unwrap() = sidebar.clone();

    // The seeded token values (after the file of an `unreadable` scenario, which a set would replace).
    if unreadable.is_empty() {
        for (connection_id, values) in setup.get("credentials").and_then(Value::as_object).into_iter().flatten() {
            let values: HashMap<String, String> = serde_json::from_value(values.clone()).unwrap();
            app.credentials().set(connection_id, values.into_iter().collect()).await.expect("the credentials are saved");
        }
    } else {
        assert!(app.credentials().load().is_some(), "the token file of the scenario is unreadable");
    }

    Env { app, store, history, agents, sidebar, ingress, unreadable, log, _folder: folder }
}

impl Env {
    /// The recorder's snapshot.
    fn snapshot(&self) -> Value {
        let connections = self.store.connections();
        let roles: Map<String, Value> = self
            .store
            .role_ids
            .lock()
            .unwrap()
            .iter()
            .map(|id| (id.clone(), serde_json::to_value(self.store.allowed_roles(id)).unwrap()))
            .collect();
        let credentials = self.app.credentials();
        let mut keys = credentials.keys();
        keys.sort();
        let values: Map<String, Value> =
            keys.iter().map(|id| (id.clone(), json!(credentials.get(id).unwrap_or_default()))).collect();
        let candidates: BTreeSet<String> = connections
            .iter()
            .map(|record| record.connection_id.clone())
            .chain(self.unreadable.iter().cloned())
            .collect();
        let unreadable: Vec<String> =
            candidates.into_iter().filter(|id| credentials.status(id) == CredentialState::Unreadable).collect();
        let (layout, actions) = match &self.sidebar {
            Some(sidebar) => (sidebar.snapshot(), json!(sidebar.actions.lock().unwrap().clone())),
            None => (Value::Null, json!([])),
        };
        normalize(&json!({
            "connections": connections,
            "roles": roles,
            "credentials": values,
            "unreadable": unreadable,
            "forgotten": self.history.forgotten.lock().unwrap().clone(),
            "agents": self.agents.ids.lock().unwrap().iter().cloned().collect::<Vec<_>>(),
            "sidebar": layout,
            "sidebarActions": actions,
            "holds": self.ingress.holds.load(Ordering::SeqCst),
            "reconnects": self.ingress.reconnects.load(Ordering::SeqCst),
        }))
    }
}

/// The answer of a channel as the recorder keeps it.
async fn call(app: &Arc<MessagingApp>, channel: &str, payload: &Value) -> Value {
    normalize(&match crate::ipc::dispatch(Arc::clone(app), channel, payload.clone()).await {
        Ok(value) => json!({ "ok": value }),
        Err(error) => json!({ "error": { "message": error.message, "reference": error.reference } }),
    })
}

/// The calls and the state of a step settle (the flows a step leaves running: a transport's state report); the
/// recorder waited 20 ms. Polls until they equal the recorded ones, for at most two seconds.
async fn settled(env: &Env, start: usize, calls: &Value, state: &Value) -> (Value, Value) {
    // The recorder's `settle()` after each step (20 ms): work the flows left running (a transport's state report)
    // ends before the next step, also when the calls and the state matched already.
    tokio::time::sleep(Duration::from_millis(20)).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let now = (normalize(&Value::Array(env.log.since(start))), env.snapshot());
        if (&now.0 == calls && &now.1 == state) || tokio::time::Instant::now() >= deadline {
            return now;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Replays one scenario; the differences, each named by its step.
async fn replay(scenario: &Value) -> Vec<String> {
    let name = scenario["name"].as_str().unwrap();
    let env = environment(&scenario["setup"]).await;
    let mut problems = Vec::new();
    let mut expected_state = Value::Null;
    for (index, step) in scenario["steps"].as_array().unwrap().iter().enumerate() {
        let start = env.log.len();
        let label = format!("{name} #{index} {}", step.get("channel").and_then(Value::as_str).unwrap_or("start"));
        if step.get("start").is_some() {
            env.app.start().await;
        } else {
            let result = call(&env.app, step["channel"].as_str().unwrap(), &step["payload"]).await;
            if result != step["result"] {
                problems.push(format!("{label}: answer\n  ts:   {}\n  rust: {result}", step["result"]));
            }
        }
        if let Some(state) = step.get("state") {
            expected_state = state.clone();
        }
        let (calls, state) = settled(&env, start, &step["calls"], &expected_state).await;
        if calls != step["calls"] {
            problems.push(format!("{label}: calls\n  ts:   {}\n  rust: {calls}", step["calls"]));
        }
        if state != expected_state {
            problems.push(format!("{label}: state\n  ts:   {expected_state}\n  rust: {state}"));
        }
    }
    env.app.stop().await;
    problems
}

#[test]
fn the_channels_are_the_recorded_ones() {
    let recorded = strings(fixture().get("channels"));
    let mut methods: Vec<String> = crate::ipc::METHODS.iter().map(|name| (*name).to_owned()).collect();
    methods.sort();
    let mut recorded_sorted = recorded.clone();
    recorded_sorted.sort();
    assert_eq!(methods, recorded_sorted);
}

#[tokio::test]
async fn every_channel_is_registered() {
    let env = environment(&json!({})).await;
    let mut registry = codebot_bridge::server::Registry::new();
    crate::register(&mut registry, &env.app);
    let registered: BTreeSet<String> = registry.methods().into_iter().collect();
    for method in crate::renderer_methods() {
        assert!(registered.contains(method), "{method} is not registered");
    }
    for method in std::iter::once(crate::COMPLETE_INSTALL).chain(crate::FOR_ANOTHER_COMPUTER) {
        assert!(registered.contains(method) && !crate::renderer_methods().contains(&method), "{method}");
    }
    assert_eq!(registered.len(), 69);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_page_for_a_person_on_another_computer_does_not_open_here() {
    let fixture = fixture();
    let scenarios = fixture["scenarios"].as_array().unwrap();
    let setup = |name: &str| scenarios.iter().find(|scenario| scenario["name"] == name).unwrap()["setup"].clone();
    let scoped = |payload: Value| json!({ "serverId": "local", "payload": payload });
    let env = environment(&setup("connect")).await;
    for (platform, url) in [
        ("slack", "https://slack.com/oauth/v2/authorize?client_id=1"),
        ("discord", "https://discord.com/oauth2/authorize?client_id=2"),
    ] {
        let place = scoped(json!({ "platform": platform, "place": null }));
        let page = call(&env.app, crate::ipc::CONNECT_PAGE, &place).await;
        assert!(page["ok"]["url"] == url && page["ok"]["nonce"].is_string(), "{page}");
        let grant = scoped(json!({ "platform": platform, "nonce": "another", "grant": "sealed" }));
        assert_eq!(call(&env.app, crate::ipc::COMPLETE_PAGE, &grant).await, json!({ "ok": { "accepted": false } }));
    }
    let known = scoped(json!({ "platform": "slack", "workspaceId": "T0002" }));
    let none = json!({ "ok": { "url": null, "nonce": null } });
    assert_eq!(call(&env.app, crate::ipc::RECONNECT_PAGE, &known).await, none);
    let calls = env.log.since(0);
    assert!(calls.iter().any(|call| call["call"] == "authorize"), "{calls:?}");
    assert!(!calls.iter().any(|call| call["call"] == "open"), "{calls:?}");
    env.app.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_channels_answer_as_recorded() {
    let fixture = fixture();
    let mut problems = Vec::new();
    for scenario in fixture["scenarios"].as_array().unwrap() {
        problems.extend(replay(scenario).await);
    }
    assert!(problems.is_empty(), "{} differences:\n{}", problems.len(), problems.join("\n"));
}

#[test]
fn a_probe_keeps_at_most_ten_thousand_places() {
    use codebot_messaging::direct::DirectPlace;
    let place = |index: usize| DirectPlace { id: format!("p{index}"), name: format!("Place {index}"), kind: "text".into() };
    let probe = DirectProbe {
        platform: Platform::Discord,
        bot_user_id: "B".into(),
        bot_name: "bot".into(),
        app_id: "A".into(),
        places: (0..10_005).map(place).collect(),
        place: None,
        missing_scopes: Vec::new(),
        webhook_set: false,
    };
    let view = crate::ipc::direct_probe_view(&probe);
    assert_eq!(view["places"].as_array().unwrap().len(), 10_000);
    assert_eq!(view["places"][9_999]["id"], "p9999");
    assert_eq!(view["place"], Value::Null);
}
