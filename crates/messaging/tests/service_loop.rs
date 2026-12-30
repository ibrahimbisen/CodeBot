//! The loop of the messaging service against the TypeScript one. `tests/fixtures/service-loop.json` was recorded from
//! the real `MessagingService` (`tools/record-service-loop.ts`): each scenario drove it through fakes of the store, the
//! agent threads, the agents, the credentials, the adapter and the transport, and logged what the service did. The
//! same scenarios run here through the same fakes, and the logs must be equal. The other tests cover what the
//! recording cannot (timers, the bridge).
use async_trait::async_trait;
use codebot_messaging::direct::DirectTokens;
use codebot_messaging::direct::vault::{MemoryVault, TokenVault};
use codebot_messaging::discord::api::DiscordEmbed;
use codebot_messaging::host::{HostEvent, MessagingHost, ServiceSettings};
use codebot_messaging::service::bridge::SERVICE_EVENT;
use codebot_messaging::service::drivers::DriverRegistry;
use codebot_messaging::service::engine::{
    HistoryScope, LiveUpdate, MessagingService, OutboundSend, ServiceOptions, state_name,
};
use codebot_messaging::service::ports::{
    AgentInfo, Mention, MentionResult, Origin, PortError, PortResult, ReceiveInput, ReceiveResult,
    ServicePorts, TeammateRequest,
};
use codebot_messaging::service::texts;
use codebot_messaging::store::{
    AllowedRole, AllowedSender, ConnectionChanges, ConnectionRecord, Link, LinkInput,
    MessagingStore, Ping, PingInput, SenderKind, StoreError,
};
use codebot_messaging::types::{
    AdapterError, AdapterResult, AnswerFile, ConnectionIdentity, ConnectionState, ContextEntry,
    Decision, DriverOptions, HistoryFilter, InboundFile, IngressAnswer, IngressDelivery,
    MessageBody, MessageTarget, MessagingAdapter, MessagingDriver, MessagingPlaces,
    MessagingTransport, Platform, RecentMessages, SlackDeliveryKind, StatusReaction, TransportSink,
    UploadResult,
};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use tokio::sync::mpsc;

const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/service-loop.json"
);

fn fixture() -> Value {
    serde_json::from_str(&std::fs::read_to_string(FIXTURE).expect("fixture")).expect("json")
}

fn from<T: serde::de::DeserializeOwned>(value: &Value) -> T {
    serde_json::from_value(value.clone()).unwrap_or_else(|error| panic!("{error}: {value}"))
}

// ---- the log -------------------------------------------------------------------------------------------------

/// What the fakes saw, normalized like the recorder does: tokens become `<token1>`, `<token2>`... in the order they
/// appear, and the paths under the downloads folder become `<staging>/...` without the message's own folder.
struct Log {
    root: String,
    entries: Mutex<Vec<Value>>,
    tokens: Mutex<Vec<String>>,
}

fn is_token(text: &str) -> bool {
    text.len() == 32
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl Log {
    fn new(root: &Path) -> Self {
        Self {
            root: root.to_string_lossy().to_string(),
            entries: Mutex::default(),
            tokens: Mutex::default(),
        }
    }

    fn note(&self, entry: Value) {
        let entry = self.normalize(entry);
        self.entries.lock().unwrap().push(entry);
    }

    fn entries(&self) -> Vec<Value> {
        self.entries.lock().unwrap().clone()
    }

    fn normalize(&self, value: Value) -> Value {
        match value {
            Value::String(text) => {
                if is_token(&text) {
                    let mut tokens = self.tokens.lock().unwrap();
                    let index = match tokens.iter().position(|known| *known == text) {
                        Some(index) => index,
                        None => {
                            tokens.push(text);
                            tokens.len() - 1
                        }
                    };
                    return Value::String(format!("<token{}>", index + 1));
                }
                if let Some(rest) = text.strip_prefix(&self.root) {
                    let rest = rest.replace('\\', "/");
                    let rest = match rest.strip_prefix('/') {
                        Some(inner) => inner
                            .find('/')
                            .map(|at| inner[at..].to_string())
                            .unwrap_or_default(),
                        None => rest,
                    };
                    return Value::String(format!("<staging>{rest}"));
                }
                Value::String(text)
            }
            Value::Array(items) => {
                Value::Array(items.into_iter().map(|item| self.normalize(item)).collect())
            }
            Value::Object(map) => Value::Object(
                map.into_iter()
                    .map(|(key, item)| (key, self.normalize(item)))
                    .collect(),
            ),
            other => other,
        }
    }

    fn resolve(&self, value: Value) -> Value {
        match value {
            Value::String(text) => {
                if let Some(number) = text
                    .strip_prefix("<token")
                    .and_then(|rest| rest.strip_suffix('>'))
                    .and_then(|number| number.parse::<usize>().ok())
                    && let Some(token) = self.tokens.lock().unwrap().get(number - 1)
                {
                    return Value::String(token.clone());
                }
                Value::String(text)
            }
            Value::Array(items) => {
                Value::Array(items.into_iter().map(|item| self.resolve(item)).collect())
            }
            Value::Object(map) => Value::Object(
                map.into_iter()
                    .map(|(key, item)| (key, self.resolve(item)))
                    .collect(),
            ),
            other => other,
        }
    }
}

fn error_of(spec: &Value) -> AdapterError {
    let text = |key: &str| spec[key].as_str().unwrap_or_default().to_string();
    match spec["kind"].as_str() {
        Some("slack") => AdapterError::Slack {
            method: spec["method"].as_str().unwrap_or("chat.postMessage").into(),
            code: text("code"),
        },
        Some("discord") => AdapterError::Discord {
            op: spec["op"].as_str().unwrap_or("createMessage").into(),
            code: text("code"),
            retry_after_ms: None,
        },
        Some("telegram") => AdapterError::Telegram {
            error_code: spec["errorCode"].as_i64().unwrap_or_default(),
            description: text("description"),
            retry_after: None,
        },
        Some("connection") => AdapterError::Connection(from(&spec["state"])),
        _ => AdapterError::other(text("message")),
    }
}

// ---- the store -----------------------------------------------------------------------------------------------

struct ScriptStore {
    log: Arc<Log>,
    records: Mutex<Vec<ConnectionRecord>>,
    links: Arc<Mutex<Vec<Link>>>,
    pings: Vec<(String, String, String, Ping)>,
    roles: Vec<AllowedRole>,
}

impl ScriptStore {
    fn unexpected(&self, what: &str) {
        self.log.note(json!(["unexpected", what]));
    }
}

fn changes_patch(changes: &ConnectionChanges) -> Value {
    let mut patch = serde_json::Map::new();
    if let Some(enabled) = changes.enabled {
        patch.insert("enabled".into(), json!(enabled));
    }
    if let Some(name) = &changes.workspace_name {
        patch.insert("workspaceName".into(), json!(name));
    }
    if let Some(id) = &changes.bot_user_id {
        patch.insert("botUserId".into(), json!(id));
    }
    if let Some(id) = &changes.app_id {
        patch.insert("appId".into(), json!(id));
    }
    if let Some(id) = &changes.orchestrator_agent_id {
        patch.insert("orchestratorAgentId".into(), json!(id));
    }
    if let Some(code) = &changes.last_error_code {
        patch.insert("lastErrorCode".into(), json!(code));
    }
    Value::Object(patch)
}

impl MessagingStore for ScriptStore {
    fn connections(&self) -> Vec<ConnectionRecord> {
        self.records.lock().unwrap().clone()
    }
    fn connection_for_workspace(
        &self,
        platform: Platform,
        workspace_id: &str,
    ) -> Option<ConnectionRecord> {
        self.connections()
            .into_iter()
            .find(|record| record.platform == platform && record.workspace_id == workspace_id)
    }
    fn connection(&self, connection_id: &str) -> Option<ConnectionRecord> {
        self.connections()
            .into_iter()
            .find(|record| record.connection_id == connection_id)
    }
    fn ensure_connection(
        &self,
        _: Platform,
        _: &str,
        _: &str,
    ) -> Result<ConnectionRecord, StoreError> {
        self.unexpected("ensureConnection");
        Err(StoreError::Failed("unexpected".into()))
    }
    fn update_connection(&self, connection_id: &str, changes: ConnectionChanges) {
        self.log.note(json!([
            "updateConnection",
            connection_id,
            changes_patch(&changes)
        ]));
        let mut records = self.records.lock().unwrap();
        if let Some(record) = records
            .iter_mut()
            .find(|record| record.connection_id == connection_id)
        {
            if let Some(enabled) = changes.enabled {
                record.enabled = enabled;
            }
            if let Some(name) = changes.workspace_name {
                record.workspace_name = name;
            }
            if let Some(id) = changes.bot_user_id {
                record.bot_user_id = id;
            }
            if let Some(id) = changes.app_id {
                record.app_id = id;
            }
            if let Some(id) = changes.orchestrator_agent_id {
                record.orchestrator_agent_id = id;
            }
            if let Some(code) = changes.last_error_code {
                record.last_error_code = code;
            }
        }
    }
    fn allowed_roles(&self, _: &str) -> Vec<AllowedRole> {
        self.roles.clone()
    }
    fn replace_allowed_roles(&self, _: &str, _: &[AllowedRole]) {
        self.unexpected("replaceAllowedRoles");
    }
    fn allowed_senders(&self, _: &str) -> Vec<AllowedSender> {
        Vec::new()
    }
    fn set_allowed_sender_read_only(&self, _: &str, _: &str, _: bool) -> bool {
        self.unexpected("setAllowedSenderReadOnly");
        false
    }
    fn add_allowed_sender(&self, _: &str, _: &str, _: SenderKind, _: &str) {
        self.unexpected("addAllowedSender");
    }
    fn remove_allowed_sender(&self, _: &str, _: &str) {
        self.unexpected("removeAllowedSender");
    }
    fn save_pings(&self, input: &PingInput) {
        self.log.note(json!(["savePings", {
            "connectionId": input.connection_id,
            "platformChannelId": input.platform_channel_id,
            "threadKey": input.thread_key,
            "userIds": input.user_ids,
            "agentId": input.agent_id,
            "text": input.text,
        }]));
    }
    fn pings(&self, connection_id: &str, platform_channel_id: &str, thread_key: &str) -> Vec<Ping> {
        self.pings
            .iter()
            .filter(|(c, ch, tk, _)| {
                c == connection_id && ch == platform_channel_id && tk == thread_key
            })
            .map(|(_, _, _, ping)| ping.clone())
            .collect()
    }
    fn link(&self, link_id: &str) -> Option<Link> {
        self.links
            .lock()
            .unwrap()
            .iter()
            .find(|link| link.link_id == link_id)
            .cloned()
    }
    fn link_by_key(
        &self,
        connection_id: &str,
        platform_channel_id: &str,
        thread_key: &str,
    ) -> Option<Link> {
        self.links
            .lock()
            .unwrap()
            .iter()
            .find(|link| {
                link.connection_id == connection_id
                    && link.platform_channel_id == platform_channel_id
                    && link.thread_key == thread_key
            })
            .cloned()
    }
    fn link_for_thread(&self, thread_id: &str) -> Option<Link> {
        self.links
            .lock()
            .unwrap()
            .iter()
            .find(|link| link.thread_id == thread_id)
            .cloned()
    }
    fn links(&self, agent_id: &str) -> Vec<Link> {
        self.links
            .lock()
            .unwrap()
            .iter()
            .filter(|link| link.agent_id == agent_id)
            .cloned()
            .collect()
    }
    fn execution_threads(&self) -> Vec<(String, String)> {
        Vec::new()
    }
    fn ensure_link(&self, _: &LinkInput) -> Result<Link, StoreError> {
        self.unexpected("ensureLink");
        Err(StoreError::Failed("unexpected".into()))
    }
    fn touch(&self, _: &str, _: Option<&str>) {
        self.unexpected("touch");
    }
    fn delete_for_agent(&self, _: &str) -> Result<Vec<String>, StoreError> {
        self.unexpected("deleteForAgent");
        Ok(Vec::new())
    }
    fn restore_orchestrator(&self, _: &str, _: &[String]) {
        self.unexpected("restoreOrchestrator");
    }
    fn thread_ids_for_agent(&self, _: &str) -> Vec<String> {
        Vec::new()
    }
}

// ---- the threads, agents and credentials ---------------------------------------------------------------------

struct ScriptPorts {
    log: Arc<Log>,
    links: Arc<Mutex<Vec<Link>>>,
    new_links: HashMap<String, Link>,
    receive: Mutex<VecDeque<Value>>,
    stop: Mutex<VecDeque<bool>>,
    mention: Mutex<VecDeque<MentionResult>>,
    received: Vec<String>,
    pending: Vec<String>,
    running_origin: HashMap<String, Origin>,
    teammate: HashMap<String, (String, Origin)>,
    awaits: Vec<String>,
    respond_fails: bool,
    agents: Vec<AgentInfo>,
    credentials: Mutex<HashMap<String, HashMap<String, String>>>,
    unlinked: Mutex<Vec<(Platform, String)>>,
}

impl ScriptPorts {
    fn link(&self, link_id: &str) -> Option<Link> {
        self.links
            .lock()
            .unwrap()
            .iter()
            .find(|link| link.link_id == link_id)
            .cloned()
    }
}

#[async_trait]
impl ServicePorts for ScriptPorts {
    async fn receive(&self, input: &ReceiveInput) -> PortResult<ReceiveResult> {
        self.log.note(json!(["receive", input]));
        let result = self
            .receive
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(json!({ "status": "duplicate" }));
        if let Some(error) = result["error"].as_str() {
            return Err(PortError(error.into()));
        }
        let Some(link_id) = result["linkId"].as_str() else {
            return Ok(ReceiveResult::Duplicate);
        };
        let link = match self.link(link_id) {
            Some(link) => link,
            None => {
                let link = self
                    .new_links
                    .get(link_id)
                    .cloned()
                    .expect("a new link of the scenario");
                self.links.lock().unwrap().push(link.clone());
                link
            }
        };
        Ok(if result["status"] == "busy" {
            ReceiveResult::Busy { link }
        } else {
            ReceiveResult::Queued {
                link,
                delivery_id: "d1".into(),
                waiting: result["waiting"].as_bool().unwrap_or(false),
            }
        })
    }
    async fn stop_link(&self, link_id: &str, author_id: &str) -> PortResult<bool> {
        self.log.note(json!(["stopLink", link_id, author_id]));
        Ok(self.stop.lock().unwrap().pop_front().unwrap_or(false))
    }
    async fn mention(&self, mention: &Mention) -> PortResult<MentionResult> {
        let (kind, mut input) = match mention {
            Mention::Discord(input) => ("discord", serde_json::to_value(input).unwrap()),
            Mention::Telegram(input) => ("telegram", serde_json::to_value(input).unwrap()),
            Mention::Slack(input) => ("slack", serde_json::to_value(input).unwrap()),
        };
        input.as_object_mut().unwrap().remove("receivedAt");
        self.log.note(json!(["mention", kind, input]));
        Ok(self
            .mention
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(MentionResult::None))
    }
    async fn received(&self, idempotency_key: &str) -> PortResult<bool> {
        Ok(self.received.iter().any(|key| key == idempotency_key))
    }
    async fn is_pending(&self, link_id: &str, platform_message_id: &str) -> PortResult<bool> {
        Ok(self
            .pending
            .contains(&format!("{link_id}:{platform_message_id}")))
    }
    async fn running_origin(&self, link_id: &str) -> PortResult<Option<Origin>> {
        Ok(self.running_origin.get(link_id).cloned())
    }
    async fn teammate_request(
        &self,
        agent_id: &str,
        turn_id: &str,
    ) -> PortResult<Option<TeammateRequest>> {
        Ok(self
            .teammate
            .get(&format!("{agent_id}:{turn_id}"))
            .map(|(link_id, origin)| TeammateRequest {
                link: self.link(link_id).expect("the link of a teammate request"),
                origin: origin.clone(),
            }))
    }
    async fn awaits_teammate(&self, link_id: &str) -> PortResult<bool> {
        Ok(self.awaits.iter().any(|id| id == link_id))
    }
    async fn agents(&self) -> PortResult<Vec<AgentInfo>> {
        Ok(self.agents.clone())
    }
    async fn respond_to_approval(&self, request_id: &Value, decision: Decision) -> PortResult<()> {
        self.log
            .note(json!(["respondToApproval", request_id, decision]));
        if self.respond_fails {
            return Err(PortError("gone".into()));
        }
        Ok(())
    }
    async fn credentials(
        &self,
        connection_id: &str,
    ) -> PortResult<Option<HashMap<String, String>>> {
        Ok(self.credentials.lock().unwrap().get(connection_id).cloned())
    }
    async fn set_credentials(
        &self,
        connection_id: &str,
        values: &HashMap<String, String>,
    ) -> PortResult<()> {
        self.log
            .note(json!(["setCredentials", connection_id, values]));
        self.credentials
            .lock()
            .unwrap()
            .insert(connection_id.into(), values.clone());
        Ok(())
    }
    async fn unlink(&self, platform: Platform, workspace_id: &str) -> PortResult<()> {
        // The recording has no relay links to end (no ingress), so this is checked apart from the log.
        self.unlinked
            .lock()
            .unwrap()
            .push((platform, workspace_id.into()));
        Ok(())
    }
    async fn note_undelivered(&self, link_id: &str, text: &str) -> PortResult<()> {
        self.log.note(json!(["noteUndelivered", link_id, text]));
        Ok(())
    }
    async fn redact_post_texts(&self, texts: &[String]) -> PortResult<Vec<String>> {
        Ok(texts.to_vec())
    }
    async fn redact_text(&self, text: &str) -> PortResult<String> {
        Ok(text.to_string())
    }
}

// ---- the adapter, transport and driver -----------------------------------------------------------------------

struct ScriptAdapter {
    platform: Platform,
    log: Arc<Log>,
    identity: ConnectionIdentity,
    identity_fail: Option<Value>,
    fail: Mutex<HashMap<String, VecDeque<Value>>>,
    next_id: AtomicU64,
    edit_ids: HashMap<String, String>,
    upload_skipped: Vec<String>,
    history: Vec<ContextEntry>,
    recent: RecentMessages,
    author_names: HashMap<String, String>,
    place_names: HashMap<String, String>,
    places: MessagingPlaces,
    can_remove: bool,
    identifies: AtomicU64,
}

impl ScriptAdapter {
    fn fail(&self, method: &str) -> AdapterResult<()> {
        let spec = self
            .fail
            .lock()
            .unwrap()
            .get_mut(method)
            .and_then(VecDeque::pop_front);
        match spec {
            Some(spec) if !spec.is_null() => Err(error_of(&spec)),
            _ => Ok(()),
        }
    }
    fn id(&self, prefix: &str) -> String {
        format!(
            "{prefix}{}",
            self.next_id.fetch_add(1, Ordering::Relaxed) + 1
        )
    }
}

#[async_trait]
impl MessagingAdapter for ScriptAdapter {
    fn platform(&self) -> Platform {
        self.platform
    }
    async fn identify(&self) -> AdapterResult<ConnectionIdentity> {
        self.identifies.fetch_add(1, Ordering::Relaxed);
        match &self.identity_fail {
            Some(spec) => Err(error_of(spec)),
            None => Ok(self.identity.clone()),
        }
    }
    async fn post(&self, target: &MessageTarget, body: &MessageBody) -> AdapterResult<String> {
        self.log.note(json!(["post", target, body]));
        self.fail("post")?;
        Ok(self.id("m"))
    }
    async fn edit(
        &self,
        target: &MessageTarget,
        message_id: &str,
        body: &MessageBody,
    ) -> AdapterResult<String> {
        self.log.note(json!(["edit", target, message_id, body]));
        self.fail("edit")?;
        Ok(self
            .edit_ids
            .get(message_id)
            .cloned()
            .unwrap_or_else(|| message_id.to_string()))
    }
    async fn remove(&self, target: &MessageTarget, message_id: &str) -> AdapterResult<()> {
        assert!(self.can_remove, "remove on an adapter that cannot remove");
        self.log.note(json!(["remove", target, message_id]));
        self.fail("remove")
    }
    fn can_remove(&self) -> bool {
        self.can_remove
    }
    async fn post_private(
        &self,
        target: &MessageTarget,
        user_id: &str,
        text: &str,
        reply_handle: Option<&str>,
    ) -> AdapterResult<()> {
        self.log
            .note(json!(["postPrivate", target, user_id, text, reply_handle]));
        self.fail("postPrivate")
    }
    async fn react(
        &self,
        target: &MessageTarget,
        message_id: &str,
        reaction: StatusReaction,
        on: bool,
    ) -> AdapterResult<()> {
        self.log
            .note(json!(["react", target, message_id, reaction, on]));
        self.fail("react")
    }
    async fn add_emoji(
        &self,
        target: &MessageTarget,
        message_id: &str,
        emoji: &str,
    ) -> AdapterResult<()> {
        self.log
            .note(json!(["addEmoji", target, message_id, emoji]));
        self.fail("addEmoji")
    }
    async fn post_answer(
        &self,
        target: &MessageTarget,
        markdown: &str,
        replace_message_id: Option<&str>,
    ) -> AdapterResult<String> {
        self.log
            .note(json!(["postAnswer", target, markdown, replace_message_id]));
        self.fail("postAnswer")?;
        Ok(match replace_message_id {
            Some(id) => id.to_string(),
            None => self.id("m"),
        })
    }
    async fn post_embeds(
        &self,
        target: &MessageTarget,
        markdown: &str,
        embeds: &[DiscordEmbed],
    ) -> AdapterResult<String> {
        assert_eq!(
            self.platform,
            Platform::Discord,
            "embeds on a platform without them"
        );
        self.log
            .note(json!(["postEmbeds", target, markdown, embeds]));
        self.fail("postEmbeds")?;
        Ok(self.id("m"))
    }
    async fn upload(
        &self,
        target: &MessageTarget,
        files: &[AnswerFile],
    ) -> AdapterResult<UploadResult> {
        self.log.note(json!(["upload", target, files]));
        self.fail("upload")?;
        Ok(UploadResult {
            skipped: self.upload_skipped.clone(),
            first_id: Some(self.id("f")),
        })
    }
    async fn history(
        &self,
        _: &str,
        _: &str,
        _: Option<&str>,
        _: &str,
    ) -> AdapterResult<Vec<ContextEntry>> {
        Ok(self.history.clone())
    }
    async fn recent(
        &self,
        _: &str,
        _: Option<&str>,
        _: usize,
        _: &HistoryFilter,
    ) -> AdapterResult<RecentMessages> {
        Ok(self.recent.clone())
    }
    async fn download(
        &self,
        file: &InboundFile,
        destination: &Path,
        max_bytes: u64,
    ) -> AdapterResult<()> {
        self.log.note(json!([
            "download",
            file.id,
            destination.to_string_lossy(),
            max_bytes
        ]));
        self.fail("download")
    }
    async fn author_name(&self, user_id: &str) -> AdapterResult<String> {
        Ok(self
            .author_names
            .get(user_id)
            .cloned()
            .unwrap_or_else(|| format!("Name {user_id}")))
    }
    async fn place_name(&self, platform_channel_id: &str) -> AdapterResult<String> {
        Ok(self
            .place_names
            .get(platform_channel_id)
            .cloned()
            .unwrap_or_else(|| format!("#{platform_channel_id}")))
    }
    async fn places(&self) -> AdapterResult<MessagingPlaces> {
        self.fail("places")?;
        Ok(self.places.clone())
    }
    fn mention(&self, user_id: &str) -> String {
        format!("<@{user_id}>")
    }
    async fn join_public_places(&self) -> AdapterResult<()> {
        self.log.note(json!(["joinPublicPlaces"]));
        Ok(())
    }
    async fn join_place(&self, platform_channel_id: &str) -> AdapterResult<()> {
        self.log.note(json!(["joinPlace", platform_channel_id]));
        Ok(())
    }
}

#[derive(Default)]
struct ScriptTransport {
    log: Option<Arc<Log>>,
    sink: Mutex<Option<Arc<dyn TransportSink>>>,
}

impl ScriptTransport {
    fn sink(&self) -> Arc<dyn TransportSink> {
        self.sink
            .lock()
            .unwrap()
            .clone()
            .expect("the transport started")
    }
    fn note(&self, entry: Value) {
        if let Some(log) = &self.log {
            log.note(entry);
        }
    }
}

#[async_trait]
impl MessagingTransport for ScriptTransport {
    fn start(&self, sink: Arc<dyn TransportSink>) {
        *self.sink.lock().unwrap() = Some(sink);
        self.note(json!(["transport.start"]));
    }
    fn reconnect(&self) {
        self.note(json!(["transport.reconnect"]));
    }
    async fn stop(&self) {
        self.note(json!(["transport.stop"]));
    }
}

type RateLimited = Arc<dyn Fn(String) + Send + Sync>;

struct ScriptDriver {
    platform: Platform,
    adapter: Arc<ScriptAdapter>,
    transport: Arc<ScriptTransport>,
    rate_limited: Arc<Mutex<Option<RateLimited>>>,
    /// The credentials each adapter was made with.
    credentials: Arc<Mutex<Vec<HashMap<String, String>>>>,
}

impl MessagingDriver for ScriptDriver {
    fn platform(&self) -> Platform {
        self.platform
    }
    fn required_credential(&self) -> &'static str {
        "botToken"
    }
    fn create_adapter(
        &self,
        credentials: &HashMap<String, String>,
        options: DriverOptions,
    ) -> Result<Arc<dyn MessagingAdapter>, AdapterError> {
        self.credentials.lock().unwrap().push(credentials.clone());
        *self.rate_limited.lock().unwrap() = Some(options.rate_limited);
        Ok(self.adapter.clone())
    }
    fn create_transport(
        &self,
        _: &HashMap<String, String>,
        _: &ConnectionIdentity,
    ) -> Result<Arc<dyn MessagingTransport>, AdapterError> {
        Ok(self.transport.clone())
    }
}

// ---- one scenario --------------------------------------------------------------------------------------------

struct Harness {
    log: Arc<Log>,
    adapter: Arc<ScriptAdapter>,
    service: MessagingService,
    store: Arc<ScriptStore>,
    ports: Arc<ScriptPorts>,
    transport: Arc<ScriptTransport>,
    rate_limited: Arc<Mutex<Option<RateLimited>>>,
    adapter_credentials: Arc<Mutex<Vec<HashMap<String, String>>>>,
    /// Over the host: the service runs in a `MessagingHost`, the steps are its `messaging:service.*` calls and the
    /// ports answer over the bridge, like the app's TypeScript side.
    host: Option<HostSide>,
    _root: tempfile::TempDir,
}

struct HostSide {
    host: Arc<MessagingHost>,
    responder: tokio::task::JoinHandle<()>,
    lives: Arc<Mutex<Vec<Value>>>,
}

impl Drop for HostSide {
    fn drop(&mut self) {
        self.responder.abort();
    }
}

/// What the TypeScript side of the bridge does with a port call: the threads, agents, credentials and the store
/// answer it.
async fn answer(
    ports: &ScriptPorts,
    store: &ScriptStore,
    port: &str,
    args: &Value,
) -> Result<Value, String> {
    let text = |key: &str| args[key].as_str().unwrap_or_default().to_string();
    let failed = |error: PortError| error.0;
    Ok(match port {
        "connection" => json!(MessagingStore::connection(store, &text("connectionId"))),
        "updateConnection" => {
            let patch = &args["patch"];
            let nullable = |key: &str| patch.get(key).map(|value| value.as_str().map(String::from));
            let changes = ConnectionChanges {
                enabled: patch.get("enabled").and_then(Value::as_bool),
                workspace_name: patch
                    .get("workspaceName")
                    .and_then(Value::as_str)
                    .map(String::from),
                bot_user_id: nullable("botUserId"),
                app_id: nullable("appId"),
                orchestrator_agent_id: nullable("orchestratorAgentId"),
                last_error_code: nullable("lastErrorCode"),
            };
            MessagingStore::update_connection(store, &text("connectionId"), changes);
            Value::Null
        }
        "allowedRoles" => json!(MessagingStore::allowed_roles(store, &text("connectionId"))),
        "linkByKey" => json!(MessagingStore::link_by_key(
            store,
            &text("connectionId"),
            &text("platformChannelId"),
            &text("threadKey")
        )),
        "linkForThread" => json!(MessagingStore::link_for_thread(store, &text("threadId"))),
        "pings" => json!(MessagingStore::pings(
            store,
            &text("connectionId"),
            &text("platformChannelId"),
            &text("threadKey")
        )),
        "savePings" => {
            let input = &args["input"];
            let field = |key: &str| input[key].as_str().unwrap_or_default().to_string();
            MessagingStore::save_pings(
                store,
                &PingInput {
                    connection_id: field("connectionId"),
                    platform_channel_id: field("platformChannelId"),
                    thread_key: field("threadKey"),
                    user_ids: from(&input["userIds"]),
                    agent_id: field("agentId"),
                    text: field("text"),
                },
            );
            Value::Null
        }
        "receive" => json!(ports.receive(&from(&args["input"])).await.map_err(failed)?),
        "stopLink" => json!(
            ports
                .stop_link(&text("linkId"), &text("authorId"))
                .await
                .map_err(failed)?
        ),
        "mention" => json!(
            ports
                .mention(&from(&args["mention"]))
                .await
                .map_err(failed)?
        ),
        "received" => json!(ports.received(&text("key")).await.map_err(failed)?),
        "isPending" => json!(
            ports
                .is_pending(&text("linkId"), &text("platformMessageId"))
                .await
                .map_err(failed)?
        ),
        "runningOrigin" => json!(
            ports
                .running_origin(&text("linkId"))
                .await
                .map_err(failed)?
        ),
        "teammateRequest" => {
            json!(
                ports
                    .teammate_request(&text("agentId"), &text("turnId"))
                    .await
                    .map_err(failed)?
            )
        }
        "awaitsTeammate" => json!(
            ports
                .awaits_teammate(&text("linkId"))
                .await
                .map_err(failed)?
        ),
        "agents" => json!(ports.agents().await.map_err(failed)?),
        "respondToApproval" => {
            ports
                .respond_to_approval(&args["requestId"], from(&args["decision"]))
                .await
                .map_err(failed)?;
            Value::Null
        }
        "credentials" => json!(
            ports
                .credentials(&text("connectionId"))
                .await
                .map_err(failed)?
        ),
        "setCredentials" => {
            ports
                .set_credentials(&text("connectionId"), &from(&args["values"]))
                .await
                .map_err(failed)?;
            Value::Null
        }
        "unlink" => {
            ports
                .unlink(from(&args["platform"]), &text("workspaceId"))
                .await
                .map_err(failed)?;
            Value::Null
        }
        "noteUndelivered" => {
            ports
                .note_undelivered(&text("linkId"), &text("text"))
                .await
                .map_err(failed)?;
            Value::Null
        }
        "redactPostTexts" => json!(
            ports
                .redact_post_texts(&from::<Vec<String>>(&args["texts"]))
                .await
                .map_err(failed)?
        ),
        "redactText" => json!(ports.redact_text(&text("text")).await.map_err(failed)?),
        other => return Err(format!("unknown port {other}")),
    })
}

/// The TypeScript side of the bridge: answers every port call with `messaging:service.reply`, keeps the live changes.
async fn respond(
    mut events: mpsc::Receiver<HostEvent>,
    ports: Arc<ScriptPorts>,
    store: Arc<ScriptStore>,
    host: Weak<MessagingHost>,
    lives: Arc<Mutex<Vec<Value>>>,
) {
    while let Some(event) = events.recv().await {
        assert_eq!(event.name, SERVICE_EVENT);
        let payload = event.payload;
        match payload["type"].as_str() {
            Some("live") => lives.lock().unwrap().push(payload),
            Some("call") => {
                let mut reply = json!({ "callId": payload["callId"] });
                match answer(
                    &ports,
                    &store,
                    payload["port"].as_str().unwrap(),
                    &payload["args"],
                )
                .await
                {
                    Ok(value) => reply["value"] = value,
                    Err(error) => reply["error"] = json!(error),
                }
                let Some(host) = host.upgrade() else { return };
                let taken = host
                    .call("messaging:service.reply", reply)
                    .await
                    .expect("the reply");
                assert_eq!(taken, json!(true), "a call waited for the reply");
            }
            _ => panic!("a service event of an unknown type: {payload}"),
        }
    }
}

fn list<T: serde::de::DeserializeOwned>(value: &Value) -> Vec<T> {
    if value.is_null() {
        Vec::new()
    } else {
        from(value)
    }
}

fn strings(value: &Value) -> Vec<String> {
    list(value)
}

fn names(value: &Value) -> HashMap<String, String> {
    if value.is_null() {
        HashMap::new()
    } else {
        from(value)
    }
}

impl Harness {
    /// The fakes of a scenario. `direct: true` runs the connection with a direct driver and a vault that has its
    /// token (`vaultEmpty: true`: none).
    async fn new(scenario: &Value) -> Self {
        Self::build(scenario, false).await
    }

    /// The same, with the service in a `MessagingHost` and the ports over the bridge.
    async fn over_host(scenario: &Value) -> Self {
        Self::build(scenario, true).await
    }

    async fn build(scenario: &Value, over_host: bool) -> Self {
        let root = tempfile::tempdir().expect("downloads root");
        let log = Arc::new(Log::new(root.path()));
        let platform: Platform = from(&scenario["platform"]);
        let mut record = scenario["connection"].clone();
        record["platform"] = scenario["platform"].clone();
        let record: ConnectionRecord = from(&record);
        let connection_id = record.connection_id.clone();
        let links = Arc::new(Mutex::new(list::<Link>(&scenario["links"])));
        let pings = scenario["pings"]
            .as_array()
            .map(|pings| {
                pings
                    .iter()
                    .map(|ping| {
                        let text = |key: &str| ping[key].as_str().unwrap_or_default().to_string();
                        (
                            text("connectionId"),
                            text("platformChannelId"),
                            text("threadKey"),
                            from::<Ping>(ping),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        let store = Arc::new(ScriptStore {
            log: log.clone(),
            records: Mutex::new(vec![record]),
            links: links.clone(),
            pings,
            roles: list(&scenario["allowedRoles"]),
        });
        let threads = &scenario["threads"];
        let mut credentials = HashMap::new();
        if !scenario["credentials"].is_null() {
            credentials.insert(connection_id, from(&scenario["credentials"]));
        }
        let ports = Arc::new(ScriptPorts {
            log: log.clone(),
            links,
            new_links: if scenario["newLinks"].is_null() {
                HashMap::new()
            } else {
                from(&scenario["newLinks"])
            },
            receive: Mutex::new(list::<Value>(&threads["receive"]).into()),
            stop: Mutex::new(list::<bool>(&threads["stop"]).into()),
            mention: Mutex::new(list::<MentionResult>(&threads["mention"]).into()),
            received: strings(&threads["received"]),
            pending: strings(&threads["pending"]),
            running_origin: if threads["runningOrigin"].is_null() {
                HashMap::new()
            } else {
                from(&threads["runningOrigin"])
            },
            teammate: threads["teammateRequest"]
                .as_object()
                .map(|requests| {
                    requests
                        .iter()
                        .map(|(key, request)| {
                            let link_id = request["linkId"].as_str().unwrap().to_string();
                            (key.clone(), (link_id, from::<Origin>(&request["origin"])))
                        })
                        .collect()
                })
                .unwrap_or_default(),
            awaits: strings(&threads["awaitsTeammate"]),
            respond_fails: threads["respondFails"].as_bool().unwrap_or(false),
            agents: list(&scenario["agents"]),
            credentials: Mutex::new(credentials),
            unlinked: Mutex::default(),
        });
        let script = &scenario["adapter"];
        let fail = script["fail"]
            .as_object()
            .map(|fail| {
                fail.iter()
                    .map(|(method, specs)| (method.clone(), list::<Value>(specs).into()))
                    .collect()
            })
            .unwrap_or_default();
        let adapter = Arc::new(ScriptAdapter {
            platform,
            log: log.clone(),
            identity: from(&scenario["identity"]),
            identity_fail: (!scenario["identityFail"].is_null())
                .then(|| scenario["identityFail"].clone()),
            fail: Mutex::new(fail),
            next_id: AtomicU64::new(0),
            edit_ids: names(&script["editIds"]),
            upload_skipped: strings(&script["uploadSkipped"]),
            history: list(&script["history"]),
            recent: if script["recent"].is_null() {
                RecentMessages::default()
            } else {
                from(&script["recent"])
            },
            author_names: names(&script["authorNames"]),
            place_names: names(&script["placeNames"]),
            places: if script["places"].is_null() {
                MessagingPlaces::default()
            } else {
                from(&script["places"])
            },
            can_remove: script["canRemove"].as_bool().unwrap_or(false),
            identifies: AtomicU64::new(0),
        });
        let transport = Arc::new(ScriptTransport {
            log: Some(log.clone()),
            sink: Mutex::default(),
        });
        let rate_limited = Arc::new(Mutex::new(None));
        let adapter_credentials = Arc::new(Mutex::new(Vec::new()));
        let drivers = Arc::new(DriverRegistry::new());
        let driver = Arc::new(ScriptDriver {
            platform,
            adapter: adapter.clone(),
            transport: transport.clone(),
            rate_limited: rate_limited.clone(),
            credentials: adapter_credentials.clone(),
        });
        if over_host {
            let (events, received) = mpsc::channel(1024);
            let host = Arc::new(MessagingHost::new(
                events,
                Arc::new(MemoryVault::default()),
                None,
            ));
            host.register_driver(driver, None);
            let settings = ServiceSettings {
                downloads_root: root.path().to_path_buf(),
                status_path: None,
                import_path: None,
                relay: false,
            };
            // No store: the loop asks the app's (this test's) store over the bridge.
            let service = host.open_service(None, settings).await;
            let lives = Arc::new(Mutex::new(Vec::new()));
            let responder = tokio::spawn(respond(
                received,
                ports.clone(),
                store.clone(),
                Arc::downgrade(&host),
                lives.clone(),
            ));
            return Self {
                log,
                adapter,
                service,
                store,
                ports,
                transport,
                rate_limited,
                adapter_credentials,
                host: Some(HostSide {
                    host,
                    responder,
                    lives,
                }),
                _root: root,
            };
        }
        let direct = scenario["direct"].as_bool().unwrap_or(false);
        let vault: Option<Arc<dyn TokenVault>> = if direct {
            drivers.register_direct(driver);
            let vault = MemoryVault::default();
            if !scenario["vaultEmpty"].as_bool().unwrap_or(false) {
                let tokens = DirectTokens {
                    bot_token: "xoxb-direct".into(),
                    app_token: Some("xapp-direct".into()),
                };
                vault.set("c1", &tokens).await.expect("a token");
            }
            Some(Arc::new(vault))
        } else {
            drivers.register(driver, None);
            None
        };
        let service = MessagingService::new(ServiceOptions {
            store: store.clone(),
            ports: ports.clone(),
            drivers,
            vault,
            downloads_root: root.path().to_path_buf(),
            inbox: None,
            status_path: None,
            import_path: None,
            on_live: Box::new(|_| {}),
        });
        Self {
            log,
            adapter,
            service,
            store,
            ports,
            transport,
            rate_limited,
            adapter_credentials,
            host: None,
            _root: root,
        }
    }

    /// A `messaging:service.*` call of the host; its error becomes `{thrown}`.
    async fn call(&self, method: &str, params: Value) -> Value {
        let host = &self.host.as_ref().expect("over the host").host;
        match host.call(method, params).await {
            Ok(value) => value,
            Err(error) => json!({ "thrown": error.message }),
        }
    }

    /// A step that the TypeScript service sends to the host (`None`: the step is not one of those).
    async fn host_step(&self, step: &Value) -> Option<Option<Value>> {
        self.host.as_ref()?;
        let link = |step: &Value| serde_json::to_value(self.link(step)).unwrap();
        Some(match step["do"].as_str().unwrap() {
            "start" => {
                let ids: Vec<String> = self.store.connections().into_iter().map(|r| r.connection_id).collect();
                self.call("messaging:service.start", json!({ "connectionIds": ids })).await;
                for record in self.store.connections().into_iter().filter(|record| record.enabled) {
                    let id = record.connection_id.clone();
                    let live = self.call("messaging:service.startConnection", json!({ "record": record })).await;
                    if live.get("thrown").is_some() {
                        self.log.note(json!(["startFailed", live]));
                    } else {
                        // The answer is a numbered live update, like the `live` events.
                        assert_eq!(live["connectionId"], json!(id));
                        assert!(live["version"].is_u64(), "{live}");
                        assert!(live.get("live").is_some(), "{live}");
                    }
                }
                self.call("messaging:service.connectionsStarted", json!({})).await;
                None
            }
            "activity" => {
                let mut activity = step["activity"].clone();
                let link = link(&activity);
                let fields = activity.as_object_mut().unwrap();
                fields.remove("linkId");
                fields.insert("link".into(), link);
                self.call("messaging:service.activity", json!({ "activity": activity })).await;
                None
            }
            "approval" => {
                let thread = step["approval"]["threadId"].clone();
                self.call(
                    "messaging:service.approval",
                    json!({ "approval": step["approval"], "executionThreadId": thread }),
                )
                .await;
                None
            }
            "resolved" => {
                self.call("messaging:service.approvalResolved", json!({ "requestId": step["requestId"] }))
                    .await;
                None
            }
            "post" => Some(
                self.call(
                    "messaging:service.post",
                    json!({
                        "connectionId": "c1",
                        "target": step["target"],
                        "markdown": step["markdown"],
                        "files": if step["files"].is_null() { json!([]) } else { step["files"].clone() },
                        "embeds": if step["embeds"].is_null() { json!([]) } else { step["embeds"].clone() },
                    }),
                )
                .await,
            ),
            "send" => Some(
                self.call(
                    "messaging:service.send",
                    json!({ "platform": step["platform"], "connectionId": "c1", "send": step["send"] }),
                )
                .await,
            ),
            "places" => Some(self.call("messaging:service.places", json!({ "connectionId": "c1" })).await),
            "history" => Some(
                self.call(
                    "messaging:service.history",
                    json!({
                        "connectionId": "c1",
                        "placeId": step["placeId"],
                        "limit": step["limit"],
                        "filter": if step["filter"].is_null() { json!({}) } else { step["filter"].clone() },
                    }),
                )
                .await,
            ),
            "context" => Some(
                self.call(
                    "messaging:service.promptContext",
                    json!({ "link": link(step), "origin": step["origin"] }),
                )
                .await,
            ),
            "recent" => Some(
                self.call(
                    "messaging:service.recentMessages",
                    json!({
                        "link": link(step),
                        "scope": step["scope"],
                        "limit": step["limit"],
                        "filter": if step["filter"].is_null() { json!({}) } else { step["filter"].clone() },
                    }),
                )
                .await,
            ),
            "stop" => {
                self.call("messaging:service.stop", json!({})).await;
                None
            }
            _ => return None,
        })
    }

    /// `overview().connections[0].state` of the TypeScript service.
    fn overview_state(&self) -> Value {
        let Some(record) = self.store.connection("c1") else {
            return Value::Null;
        };
        if !record.enabled {
            return json!("paused");
        }
        if let Some(live) = self.service.live_snapshot("c1") {
            return json!(state_name(live.state));
        }
        match record.last_error_code {
            Some(code) if serde_json::from_value::<ConnectionState>(json!(code)).is_ok() => {
                json!(code)
            }
            _ => json!("connecting"),
        }
    }

    fn link(&self, step: &Value) -> Link {
        self.store
            .link(step["linkId"].as_str().unwrap())
            .expect("the step's link")
    }

    fn filter(step: &Value) -> HistoryFilter {
        if step["filter"].is_null() {
            HistoryFilter::default()
        } else {
            from(&step["filter"])
        }
    }

    async fn step(&self, step: Value) {
        let step = self.log.resolve(step);
        let result = |value: Value| self.log.note(json!(["result", value]));
        if let Some(answer) = self.host_step(&step).await {
            if let Some(value) = answer {
                result(value);
            }
            self.service.idle().await;
            self.log.note(json!(["state", self.overview_state()]));
            return;
        }
        match step["do"].as_str().unwrap() {
            "start" => {
                let ids: Vec<String> = self
                    .store
                    .connections()
                    .into_iter()
                    .map(|r| r.connection_id)
                    .collect();
                self.service.start(&ids).await;
                for record in self.store.connections() {
                    if record.enabled
                        && let Err(error) = self.service.start_connection(record).await
                    {
                        self.log.note(json!(["startFailed", error.to_string()]));
                    }
                }
                self.service.connections_started();
            }
            "state" => self.transport.sink().state(from(&step["state"]), None),
            "message" => self.transport.sink().message(from(&step["message"])),
            "action" => self.transport.sink().action(from(&step["action"])),
            "renamed" => self
                .transport
                .sink()
                .renamed(step["name"].as_str().unwrap()),
            "placeCreated" => self
                .transport
                .sink()
                .place_created(step["id"].as_str().unwrap()),
            "rateLimited" => {
                let callback = self
                    .rate_limited
                    .lock()
                    .unwrap()
                    .clone()
                    .expect("an adapter");
                let at =
                    codebot_messaging::js::now_ms() + step["inSeconds"].as_i64().unwrap() * 1000;
                callback(codebot_messaging::js::iso_from_ms(at));
            }
            "activity" => {
                let mut activity = step["activity"].clone();
                let link = self.link(&activity);
                let fields = activity.as_object_mut().unwrap();
                fields.remove("linkId");
                fields.insert("link".into(), serde_json::to_value(link).unwrap());
                self.service.activity(from(&activity));
            }
            "approval" => {
                let thread = step["approval"]["threadId"].as_str().unwrap().to_string();
                self.service.approval(from(&step["approval"]), thread);
            }
            "resolved" => self.service.approval_resolved(step["requestId"].clone()),
            "post" => {
                let files: Vec<AnswerFile> = list(&step["files"]);
                let embeds: Vec<DiscordEmbed> = list(&step["embeds"]);
                let target: MessageTarget = from(&step["target"]);
                let markdown = step["markdown"].as_str().unwrap();
                match self
                    .service
                    .post("c1", &target, markdown, &files, embeds)
                    .await
                {
                    Ok(outcome) => result(serde_json::to_value(outcome).unwrap()),
                    Err(error) => result(json!({ "thrown": error.to_string() })),
                }
            }
            "send" => {
                let send: OutboundSend = from(&step["send"]);
                match self.service.send(from(&step["platform"]), "c1", send).await {
                    Ok(value) => result(value),
                    Err(error) => result(json!({ "thrown": error.to_string() })),
                }
            }
            "places" => result(self.service.places("c1").await),
            "history" => {
                let place = step["placeId"].as_str().unwrap();
                let limit = step["limit"].as_u64().unwrap() as usize;
                result(
                    self.service
                        .history("c1", place, limit, &Self::filter(&step))
                        .await,
                );
            }
            "context" => {
                let origin: Origin = from(&step["origin"]);
                match self
                    .service
                    .prompt_context(&self.link(&step), &origin)
                    .await
                {
                    Ok(value) => result(value),
                    Err(error) => result(json!({ "thrown": error.to_string() })),
                }
            }
            "recent" => {
                let scope: HistoryScope = from(&step["scope"]);
                let limit = step["limit"].as_u64().unwrap() as usize;
                match self
                    .service
                    .recent_messages(&self.link(&step), scope, limit, &Self::filter(&step))
                    .await
                {
                    Ok(value) => result(value),
                    Err(error) => result(json!({ "thrown": error.to_string() })),
                }
            }
            "stop" => self.service.stop().await,
            other => panic!("unknown step {other}"),
        }
        self.service.idle().await;
        self.log.note(json!(["state", self.overview_state()]));
    }
}

/// The first place two logs differ, for the failure message.
fn difference(name: &str, rust: &[Value], ts: &[Value]) -> Option<String> {
    let at = rust
        .iter()
        .zip(ts)
        .position(|(a, b)| a != b)
        .or_else(|| (rust.len() != ts.len()).then(|| rust.len().min(ts.len())))?;
    let show = |log: &[Value]| {
        log.iter()
            .enumerate()
            .skip(at.saturating_sub(2))
            .take(5)
            .map(|(index, entry)| format!("    {index}: {entry}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    Some(format!(
        "{name}\n  at entry {at}\n  rust:\n{}\n  typescript:\n{}",
        show(rust),
        show(ts)
    ))
}

async fn replay(over_host: bool) {
    let fixture = fixture();
    let scenarios = fixture["scenarios"].as_array().expect("scenarios");
    assert!(scenarios.len() >= 20, "the recording has its scenarios");
    let mut failures = Vec::new();
    for recorded in scenarios {
        let scenario = &recorded["scenario"];
        let name = scenario["name"].as_str().unwrap();
        let harness = Harness::build(scenario, over_host).await;
        for step in scenario["steps"].as_array().unwrap() {
            harness.step(step.clone()).await;
        }
        harness.service.stop().await;
        if let Some(side) = &harness.host {
            // The responder takes the stop's change on its next turn.
            for _ in 0..100 {
                if side
                    .lives
                    .lock()
                    .unwrap()
                    .last()
                    .is_some_and(|last| last["live"].is_null())
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
            let lives = side.lives.lock().unwrap().clone();
            let versions: Vec<u64> = lives
                .iter()
                .map(|live| live["version"].as_u64().unwrap())
                .collect();
            if lives.is_empty() || versions.windows(2).any(|pair| pair[0] >= pair[1]) {
                failures.push(format!("{name}\n  live changes out of order: {versions:?}"));
            }
            if lives.last().is_some_and(|last| !last["live"].is_null()) {
                failures.push(format!(
                    "{name}\n  the last live change is not the stop: {:?}",
                    lives.last()
                ));
            }
        }
        let expected: Vec<Value> = from(&recorded["log"]);
        if let Some(difference) = difference(name, &harness.log.entries(), &expected) {
            failures.push(difference);
        }
        let unlinked = harness.ports.unlinked.lock().unwrap().clone();
        let fatal = expected.iter().any(|entry| {
            entry[0] == "updateConnection"
                && matches!(
                    entry[2]["lastErrorCode"].as_str(),
                    Some("invalid_token" | "removed")
                )
        });
        if fatal != !unlinked.is_empty() {
            failures.push(format!(
                "{name}\n  the relay link was ended {unlinked:?}, fatal state {fatal}"
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} scenarios differ:\n{}",
        failures.len(),
        scenarios.len(),
        failures.join("\n")
    );
}

#[tokio::test]
async fn replays_the_recorded_typescript_service() {
    replay(false).await;
}

#[tokio::test]
async fn replays_the_recorded_typescript_service_over_the_host_bridge() {
    replay(true).await;
}

#[test]
fn texts_match_the_typescript_source() {
    let fixture = fixture();
    let recorded: HashMap<String, String> = fixture["texts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            (
                entry["key"].as_str().unwrap().to_string(),
                entry["text"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    let catalogue = texts::catalogue();
    assert_eq!(catalogue.len(), recorded.len(), "the same keys");
    for (key, text) in catalogue {
        assert_eq!(Some(&text), recorded.get(key), "{key}");
    }
}

// ---- what the recording cannot show: timers --------------------------------------------------------------------

/// A Slack connection with a link L1, made from a scenario of the recording's shape.
fn timer_scenario(extra: Value) -> Value {
    let mut scenario = json!({
        "platform": "slack",
        "connection": {
            "connectionId": "c1", "workspaceId": "W1", "workspaceName": "Acme", "enabled": true,
            "botUserId": null, "appId": null, "orchestratorAgentId": "a1", "lastErrorCode": null
        },
        "credentials": { "botToken": "secret" },
        "identity": { "workspaceId": "W1", "workspaceName": "Acme", "botUserId": "B1", "appId": "A1", "missingScopes": [] },
        "agents": [{ "id": "a1", "name": "Orchestrator" }],
        "links": [{
            "linkId": "L1", "connectionId": "c1", "agentId": "a1", "platformChannelId": "C1", "threadKey": "T1",
            "isDirect": false, "threadId": "th-L1", "title": "#C1 · hello", "historyCursor": null,
            "updatedAt": "2026-01-01T00:00:00.000Z"
        }],
        "adapter": {},
        "threads": {}
    });
    for (key, value) in extra.as_object().unwrap() {
        scenario[key] = value.clone();
    }
    scenario
}

fn kinds(log: &[Value]) -> Vec<String> {
    log.iter()
        .filter(|entry| entry[0] != "state")
        .map(|entry| entry[0].as_str().unwrap().to_string())
        .collect()
}

/// Lets the paused clock pass `duration`, then waits for the work it started.
async fn pass(harness: &Harness, duration: Duration) {
    tokio::time::sleep(duration).await;
    harness.service.idle().await;
}

#[tokio::test(start_paused = true)]
async fn a_failed_identify_starts_again_after_thirty_seconds() {
    let harness = Harness::new(&timer_scenario(
        json!({ "identityFail": { "kind": "other", "message": "offline" } }),
    ))
    .await;
    harness.step(json!({ "do": "start" })).await;
    let identifies = || harness.adapter.identifies.load(Ordering::Relaxed);
    assert_eq!(harness.overview_state(), json!("reconnecting"));
    assert_eq!(identifies(), 1);
    pass(&harness, Duration::from_secs(29)).await;
    assert_eq!(identifies(), 1, "no restart before thirty seconds");
    // The second try fails the same way and waits again: the connection stays live and reconnecting.
    pass(&harness, Duration::from_secs(2)).await;
    assert_eq!(identifies(), 2);
    assert_eq!(harness.overview_state(), json!("reconnecting"));
    pass(&harness, Duration::from_secs(30)).await;
    assert_eq!(identifies(), 3);
    assert!(
        kinds(&harness.log.entries()).is_empty(),
        "no transport: {:?}",
        harness.log.entries()
    );
    harness.service.stop().await;
    pass(&harness, Duration::from_secs(60)).await;
    assert_eq!(identifies(), 3, "a stopped service does not try again");
}

#[tokio::test(start_paused = true)]
async fn reconnect_all_restarts_a_connection_that_waits_to_identify() {
    let harness = Harness::new(&timer_scenario(
        json!({ "identityFail": { "kind": "other", "message": "offline" } }),
    ))
    .await;
    harness.step(json!({ "do": "start" })).await;
    harness.service.reconnect_all();
    harness.service.idle().await;
    assert_eq!(
        harness.adapter.identifies.load(Ordering::Relaxed),
        2,
        "restarted at once"
    );
    assert_eq!(harness.overview_state(), json!("reconnecting"));
    assert!(harness.service.has_live_connection());
    harness.service.stop().await;
    assert!(!harness.service.has_live_connection());
}

#[tokio::test(start_paused = true)]
async fn a_queued_delivery_waits_its_minute_once_and_again_after_the_ingress_came_online() {
    let harness = Harness::new(&timer_scenario(
        json!({ "identityFail": { "kind": "other", "message": "offline" } }),
    ))
    .await;
    harness.step(json!({ "do": "start" })).await;
    // The connection waits to identify again: it starts, and has no transport yet.
    assert_eq!(harness.overview_state(), json!("reconnecting"));
    let delivery = || IngressDelivery::Slack {
        kind: SlackDeliveryKind::Events,
        retry_num: None,
        body: b"{}".to_vec(),
    };
    let service = &harness.service;
    let deliver = move |queued: bool| async move {
        let started = tokio::time::Instant::now();
        let answer = service.deliver("c1", delivery(), queued).await;
        (answer, started.elapsed())
    };
    let minute =
        |waited: Duration| waited >= Duration::from_secs(60) && waited < Duration::from_secs(61);
    let unavailable = IngressAnswer::status(503);
    // A delivery that is not queued does not wait.
    assert_eq!(deliver(false).await, (unavailable.clone(), Duration::ZERO));
    // A queued one waits a minute for the transport, which does not come.
    let (answer, waited) = deliver(true).await;
    assert_eq!(answer, unavailable);
    assert!(minute(waited), "{waited:?}");
    // The connection's minute is over: the next queued delivery does not wait.
    assert_eq!(deliver(true).await, (unavailable.clone(), Duration::ZERO));
    // The ingress came online (a new socket, `#transportDeadlines.clear()`): a queued delivery waits its minute again.
    harness.service.ingress_online();
    let (answer, waited) = deliver(true).await;
    assert_eq!(answer, unavailable);
    assert!(minute(waited), "{waited:?}");
    harness.service.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_rate_limit_ends_at_its_time_and_the_reported_state_comes_back() {
    let harness = Harness::new(&timer_scenario(json!({}))).await;
    harness.step(json!({ "do": "start" })).await;
    harness
        .step(json!({ "do": "state", "state": "connected" }))
        .await;
    harness
        .step(json!({ "do": "rateLimited", "inSeconds": 90 }))
        .await;
    assert_eq!(harness.overview_state(), json!("rate_limited"));
    let live = harness.service.live_snapshot("c1").unwrap();
    assert!(live.retry_at.is_some(), "the time it ends is known");
    // The clock of the retry time is the wall clock; the timer is tokio's, so let both pass.
    pass(&harness, Duration::from_secs(91)).await;
    assert_eq!(harness.overview_state(), json!("connected"));
    assert_eq!(harness.service.live_snapshot("c1").unwrap().retry_at, None);
    harness.service.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_failed_answer_becomes_the_failure_text_and_is_tried_five_times() {
    let harness = Harness::new(&timer_scenario(json!({
        "adapter": { "fail": {
            "postAnswer": [{ "kind": "other", "message": "reset" }],
            "edit": [
                { "kind": "other", "message": "reset" },
                { "kind": "other", "message": "reset" },
                { "kind": "other", "message": "reset" }
            ]
        } }
    })))
    .await;
    harness.step(json!({ "do": "start" })).await;
    harness
        .step(json!({ "do": "state", "state": "connected" }))
        .await;
    let origin = json!({ "linkId": "L1", "authorId": "U1", "authorName": "Name U1", "platformMessageId": "p1" });
    harness
        .step(json!({ "do": "activity", "activity": {
            "type": "started", "linkId": "L1", "turnId": "t1", "origin": origin, "followUp": false, "teammateRequest": false
        }}))
        .await;
    harness
        .step(json!({ "do": "activity", "activity": {
            "type": "finished", "linkId": "L1", "turnId": "t1", "status": "completed", "origin": origin,
            "followUp": false, "teammateRequest": false, "answer": "The answer", "files": [], "reason": null
        }}))
        .await;
    let count = |kind: &str| {
        harness
            .log
            .entries()
            .iter()
            .filter(|entry| entry[0] == kind)
            .count()
    };
    let failure_texts = || {
        harness
            .log
            .entries()
            .iter()
            .filter(|entry| {
                matches!(entry[0].as_str(), Some("edit" | "post"))
                    && entry[entry.as_array().unwrap().len() - 1]["text"] == texts::FAILED
            })
            .map(|entry| entry[0].as_str().unwrap().to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(count("postAnswer"), 1, "the answer failed once");
    assert!(failure_texts().is_empty());
    pass(&harness, Duration::from_secs(59)).await;
    assert!(failure_texts().is_empty(), "nothing before a minute");
    // The answer is not posted again: the failure text replaces it on the status post.
    pass(&harness, Duration::from_secs(2)).await;
    assert_eq!(failure_texts(), ["edit"]);
    pass(&harness, Duration::from_secs(60)).await;
    pass(&harness, Duration::from_secs(60)).await;
    assert_eq!(failure_texts(), ["edit", "edit", "edit"]);
    // The fifth and last try does not count on the status post: it posts anew.
    pass(&harness, Duration::from_secs(60)).await;
    assert_eq!(failure_texts(), ["edit", "edit", "edit", "post"]);
    pass(&harness, Duration::from_secs(600)).await;
    assert_eq!(failure_texts().len(), 4, "posted: nothing is tried again");
    assert_eq!(count("postAnswer"), 1);
    harness.service.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_final_post_waits_while_the_connection_is_away() {
    let harness = Harness::new(&timer_scenario(json!({
        "adapter": { "fail": { "edit": [{ "kind": "other", "message": "reset" }] } }
    })))
    .await;
    harness.step(json!({ "do": "start" })).await;
    harness
        .step(json!({ "do": "state", "state": "connected" }))
        .await;
    let origin = json!({ "linkId": "L1", "authorId": "U1", "authorName": "Name U1", "platformMessageId": "p1" });
    harness
        .step(json!({ "do": "activity", "activity": {
            "type": "started", "linkId": "L1", "turnId": "t1", "origin": origin, "followUp": false, "teammateRequest": false
        }}))
        .await;
    harness
        .step(json!({ "do": "activity", "activity": {
            "type": "finished", "linkId": "L1", "turnId": "t1", "status": "failed", "origin": origin,
            "followUp": false, "teammateRequest": false, "answer": null, "files": [], "reason": null
        }}))
        .await;
    let edits = || {
        harness
            .log
            .entries()
            .iter()
            .filter(|entry| entry[0] == "edit")
            .count()
    };
    assert_eq!(edits(), 1, "the failure text failed once");
    harness
        .step(json!({ "do": "state", "state": "reconnecting" }))
        .await;
    pass(&harness, Duration::from_secs(61)).await;
    pass(&harness, Duration::from_secs(61)).await;
    assert_eq!(edits(), 1, "no try while the connection is away");
    // Back: the post is made at once.
    harness
        .step(json!({ "do": "state", "state": "connected" }))
        .await;
    assert_eq!(edits(), 2);
    harness.service.stop().await;
}

#[tokio::test(start_paused = true)]
async fn an_invalid_token_from_the_transport_ends_the_relay_link_and_keeps_the_connection() {
    let harness = Harness::new(&timer_scenario(json!({}))).await;
    harness.step(json!({ "do": "start" })).await;
    harness
        .step(json!({ "do": "state", "state": "invalid_token" }))
        .await;
    assert_eq!(harness.overview_state(), json!("invalid_token"));
    assert_eq!(
        harness
            .store
            .connection("c1")
            .unwrap()
            .last_error_code
            .as_deref(),
        Some("invalid_token")
    );
    assert_eq!(
        harness.ports.unlinked.lock().unwrap().clone(),
        vec![(Platform::Slack, "W1".to_string())]
    );
    harness.service.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_direct_connection_gets_its_tokens_from_the_vault() {
    let harness = Harness::new(&timer_scenario(
        json!({ "direct": true, "credentials": { "mode": "direct" } }),
    ))
    .await;
    harness.step(json!({ "do": "start" })).await;
    harness
        .step(json!({ "do": "state", "state": "connected" }))
        .await;
    assert_eq!(harness.overview_state(), json!("connected"));
    let credentials = harness.adapter_credentials.lock().unwrap().clone();
    assert_eq!(
        credentials,
        vec![HashMap::from([
            ("mode".to_string(), "direct".to_string()),
            ("connectionId".to_string(), "c1".to_string()),
            ("botToken".to_string(), "xoxb-direct".to_string()),
            ("appToken".to_string(), "xapp-direct".to_string()),
        ])]
    );
    harness.service.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_direct_connection_keeps_its_relay_links_when_its_token_is_refused() {
    let harness = Harness::new(&timer_scenario(json!({
        "direct": true,
        "credentials": { "mode": "direct" },
        "identityFail": { "kind": "connection", "state": "invalid_token" }
    })))
    .await;
    harness.step(json!({ "do": "start" })).await;
    assert_eq!(harness.overview_state(), json!("invalid_token"));
    assert_eq!(
        harness
            .store
            .connection("c1")
            .unwrap()
            .last_error_code
            .as_deref(),
        Some("invalid_token")
    );
    assert!(
        harness.ports.unlinked.lock().unwrap().is_empty(),
        "a direct connection has no relay link to end"
    );
    harness.service.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_direct_connection_without_its_token_waits_for_the_secret_store() {
    let harness = Harness::new(&timer_scenario(json!({
        "direct": true,
        "vaultEmpty": true,
        "credentials": { "mode": "direct" }
    })))
    .await;
    harness.step(json!({ "do": "start" })).await;
    assert_eq!(
        harness.overview_state(),
        json!("secret_storage_unavailable")
    );
    assert!(
        harness.adapter_credentials.lock().unwrap().is_empty(),
        "no adapter without a token"
    );
    assert!(
        kinds(&harness.log.entries()).is_empty(),
        "no transport: {:?}",
        harness.log.entries()
    );
    harness.service.stop().await;
}

#[tokio::test(start_paused = true)]
async fn live_changes_reach_the_reader_in_order() {
    let scenario = timer_scenario(json!({}));
    let harness = Harness::new(&scenario).await;
    // A second service on the same fakes, with a reader of its live changes.
    let updates: Arc<Mutex<Vec<LiveUpdate>>> = Arc::default();
    let seen = updates.clone();
    let drivers = Arc::new(DriverRegistry::new());
    let transport = Arc::new(ScriptTransport::default());
    drivers.register(
        Arc::new(ScriptDriver {
            platform: Platform::Slack,
            adapter: Arc::new(ScriptAdapter {
                platform: Platform::Slack,
                log: harness.log.clone(),
                identity: from(&scenario["identity"]),
                identity_fail: None,
                fail: Mutex::default(),
                next_id: AtomicU64::new(0),
                edit_ids: HashMap::new(),
                upload_skipped: Vec::new(),
                history: Vec::new(),
                recent: RecentMessages::default(),
                author_names: HashMap::new(),
                place_names: HashMap::new(),
                places: MessagingPlaces::default(),
                can_remove: false,
                identifies: AtomicU64::new(0),
            }),
            transport: transport.clone(),
            rate_limited: Arc::default(),
            credentials: Arc::default(),
        }),
        None,
    );
    let service = MessagingService::new(ServiceOptions {
        store: harness.store.clone(),
        ports: harness.ports.clone(),
        drivers,
        vault: None,
        downloads_root: std::env::temp_dir(),
        inbox: None,
        status_path: None,
        import_path: None,
        on_live: Box::new(move |update| seen.lock().unwrap().push(update)),
    });
    service.start(&["c1".to_string()]).await;
    service
        .start_connection(harness.store.connection("c1").unwrap())
        .await
        .unwrap();
    transport.sink().state(ConnectionState::Connected, None);
    service.idle().await;
    // A late reader and a lifecycle answer get the state now, numbered after every update sent before.
    let sent = updates.lock().unwrap().last().unwrap().version;
    let snapshots = service.snapshots();
    assert_eq!(snapshots.len(), 1);
    assert_eq!(
        snapshots[0].live.as_ref().unwrap().state,
        ConnectionState::Connected
    );
    assert!(snapshots[0].version > sent);
    let now = service.live_update("c1");
    assert_eq!(now.live.as_ref().unwrap().state, ConnectionState::Connected);
    assert!(now.version > snapshots[0].version);
    service.stop_connection("c1").await;
    let stopped = service.live_update("c1");
    assert_eq!(stopped.live, None);
    assert!(stopped.version > updates.lock().unwrap().last().unwrap().version);
    let updates = updates.lock().unwrap().clone();
    let states: Vec<Option<ConnectionState>> = updates
        .iter()
        .map(|update| update.live.as_ref().map(|live| live.state))
        .collect();
    assert_eq!(
        states,
        vec![
            Some(ConnectionState::Connecting),
            Some(ConnectionState::Connecting),
            Some(ConnectionState::Connected),
            None
        ]
    );
    assert!(
        updates[1].live.as_ref().unwrap().identity.is_some(),
        "the identity arrives with the second change"
    );
    assert!(
        updates
            .windows(2)
            .all(|pair| pair[0].version < pair[1].version),
        "versions grow"
    );
    service.stop().await;
    harness.service.stop().await;
}

type IsCurrent = Arc<dyn Fn() -> bool + Send + Sync>;

/// The script driver that also keeps each adapter's `is_current` (`DriverOptions`).
struct CurrentDriver {
    inner: ScriptDriver,
    current: Arc<Mutex<Vec<IsCurrent>>>,
}

impl MessagingDriver for CurrentDriver {
    fn platform(&self) -> Platform {
        self.inner.platform()
    }
    fn required_credential(&self) -> &'static str {
        self.inner.required_credential()
    }
    fn create_adapter(
        &self,
        credentials: &HashMap<String, String>,
        options: DriverOptions,
    ) -> Result<Arc<dyn MessagingAdapter>, AdapterError> {
        self.current
            .lock()
            .unwrap()
            .push(Arc::clone(&options.is_current));
        self.inner.create_adapter(credentials, options)
    }
    fn create_transport(
        &self,
        credentials: &HashMap<String, String>,
        identity: &ConnectionIdentity,
    ) -> Result<Arc<dyn MessagingTransport>, AdapterError> {
        self.inner.create_transport(credentials, identity)
    }
}

#[tokio::test(start_paused = true)]
async fn an_adapter_is_current_while_the_service_runs_its_connection_with_it() {
    let scenario = timer_scenario(json!({}));
    let harness = Harness::new(&scenario).await;
    let current: Arc<Mutex<Vec<IsCurrent>>> = Arc::default();
    let drivers = Arc::new(DriverRegistry::new());
    drivers.register(
        Arc::new(CurrentDriver {
            inner: ScriptDriver {
                platform: Platform::Slack,
                adapter: harness.adapter.clone(),
                transport: Arc::new(ScriptTransport::default()),
                rate_limited: Arc::default(),
                credentials: Arc::default(),
            },
            current: current.clone(),
        }),
        None,
    );
    let service = MessagingService::new(ServiceOptions {
        store: harness.store.clone(),
        ports: harness.ports.clone(),
        drivers,
        vault: None,
        downloads_root: std::env::temp_dir(),
        inbox: None,
        status_path: None,
        import_path: None,
        on_live: Box::new(|_| {}),
    });
    service.start(&["c1".to_string()]).await;
    let record = harness.store.connection("c1").unwrap();
    service.start_connection(record.clone()).await.unwrap();
    let first = current.lock().unwrap()[0].clone();
    assert!(first(), "the running connection's adapter");
    // A new start of the connection makes a new adapter: the old one is not current any more (`isCurrent: () =>
    // this.#live.get(id) === live`).
    service.start_connection(record).await.unwrap();
    let second = current.lock().unwrap()[1].clone();
    assert!(!first());
    assert!(second());
    // Stopped: no adapter of it is current, also after the service stopped.
    service.stop_connection("c1").await;
    assert!(!second());
    service.stop().await;
    drop(service);
    assert!(!first() && !second());
    harness.service.stop().await;
}

// ---- the bridge ---------------------------------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn a_port_error_on_the_app_side_is_tried_again() {
    let harness = Harness::over_host(&timer_scenario(json!({
        "threads": { "receive": [
            { "error": "The agent's thread is gone." },
            { "status": "queued", "linkId": "L1", "waiting": false },
            { "status": "queued", "linkId": "L1", "waiting": false }
        ] }
    })))
    .await;
    harness.step(json!({ "do": "start" })).await;
    harness
        .step(json!({ "do": "state", "state": "connected" }))
        .await;
    let message = |n: u32| {
        json!({ "do": "message", "message": {
            "dedupKey": format!("d{n}"), "platformChannelId": "C1", "threadKey": "T1",
            "target": { "platformChannelId": "C1", "replyThreadId": "T1" }, "platformMessageId": format!("p{n}"),
            "isDirect": false, "requiresLink": false, "authorId": "U1", "text": format!("hello {n}"),
            "mentionedUserIds": [], "files": []
        }})
    };
    harness.step(message(1)).await;
    harness.step(message(2)).await;
    let log = harness.log.entries();
    assert_eq!(
        log.iter().filter(|entry| entry[0] == "receive").count(),
        3,
        "{log:?}"
    );
    let reactions: Vec<&Value> = log.iter().filter(|entry| entry[0] == "react").collect();
    assert_eq!(
        reactions.len(),
        2,
        "both messages got their reaction: {log:?}"
    );
    assert_eq!(reactions[0][2], json!("p1"));
    assert_eq!(reactions[1][2], json!("p2"));
    // A reply nobody waits for is refused.
    assert_eq!(
        harness
            .call(
                "messaging:service.reply",
                json!({ "callId": 9999, "value": null })
            )
            .await,
        json!(false)
    );
    harness.call("messaging:service.stop", json!({})).await;
}

fn chat_message(n: u32) -> Value {
    json!({ "do": "message", "message": {
        "dedupKey": format!("d{n}"), "platformChannelId": "C1", "threadKey": "T1",
        "target": { "platformChannelId": "C1", "replyThreadId": "T1" }, "platformMessageId": format!("p{n}"),
        "isDirect": false, "requiresLink": false, "authorId": "U1", "text": format!("hello {n}"),
        "mentionedUserIds": [], "files": []
    }})
}

#[tokio::test(start_paused = true)]
async fn a_message_that_the_agent_never_takes_is_answered_once_and_can_come_again() {
    let failure = json!({ "error": "The agent service is not ready." });
    let mut results = vec![failure; 10];
    results.push(json!({ "status": "queued", "linkId": "L1", "waiting": false }));
    let harness = Harness::new(&timer_scenario(json!({ "threads": { "receive": results } }))).await;
    harness.step(json!({ "do": "start" })).await;
    harness.step(chat_message(1)).await;
    harness.step(chat_message(2)).await;
    let log = harness.log.entries();
    let of = |kind: &str| log.iter().filter(|entry| entry[0] == kind).count();
    assert_eq!(of("receive"), 10, "{log:?}");
    assert_eq!(of("react"), 2, "{log:?}");
    assert_eq!(of("post"), 1, "{log:?}");
    assert!(
        log.iter()
            .any(|entry| entry[0] == "post" && entry.to_string().contains(texts::NOT_TAKEN)),
        "{log:?}"
    );
    harness.step(chat_message(1)).await;
    let log = harness.log.entries();
    assert_eq!(
        log.iter().filter(|entry| entry[0] == "receive").count(),
        11,
        "{log:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_message_that_was_not_handed_over_before_a_restart_is_handed_over_after_it() {
    let inbox = tempfile::tempdir().unwrap();
    let harness = Harness::new(&timer_scenario(json!({ "threads": { "receive": [
        { "error": "The agent service is not ready." },
        { "status": "queued", "linkId": "L1", "waiting": false }
    ] } })))
    .await;
    let service = || {
        let drivers = Arc::new(DriverRegistry::new());
        drivers.register(
            Arc::new(ScriptDriver {
                platform: Platform::Slack,
                adapter: harness.adapter.clone(),
                transport: harness.transport.clone(),
                rate_limited: harness.rate_limited.clone(),
                credentials: harness.adapter_credentials.clone(),
            }),
            None,
        );
        MessagingService::new(ServiceOptions {
            store: harness.store.clone(),
            ports: harness.ports.clone(),
            drivers,
            vault: None,
            downloads_root: inbox.path().join("downloads"),
            inbox: Some(inbox.path().join("inbox")),
            status_path: None,
            import_path: None,
            on_live: Box::new(|_| {}),
        })
    };
    let files = || {
        std::fs::read_dir(inbox.path().join("inbox"))
            .map(|files| files.count())
            .unwrap_or_default()
    };
    let received = || {
        harness
            .log
            .entries()
            .iter()
            .filter(|entry| entry[0] == "receive")
            .count()
    };
    let record = harness.store.connection("c1").unwrap();
    let first = service();
    first.start(&["c1".to_string()]).await;
    first.start_connection(record.clone()).await.unwrap();
    let taken = harness
        .transport
        .sink()
        .take(from(&chat_message(1)["message"]))
        .await;
    assert!(taken, "the message is kept, so the platform may forget it");
    while received() == 0 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    first.stop().await;
    assert_eq!((received(), files()), (1, 1));

    let second = service();
    second.start(&["c1".to_string()]).await;
    second.start_connection(record).await.unwrap();
    second.idle().await;
    assert_eq!((received(), files()), (2, 0));
    second.stop().await;
}

#[tokio::test]
async fn the_service_methods_need_an_open_service() {
    let (events, _received) = mpsc::channel(8);
    let host = MessagingHost::new(events, Arc::new(MemoryVault::default()), None);
    let error = host
        .call("messaging:service.start", json!({ "connectionIds": [] }))
        .await
        .unwrap_err();
    assert_eq!(error.message, "The messaging service is not open.");
    let error = host
        .call("messaging:service.nothing", json!({}))
        .await
        .unwrap_err();
    assert_eq!(error.message, "The messaging service is not open.");
    for method in codebot_messaging::host::METHODS
        .iter()
        .filter(|name| name.starts_with("messaging:service."))
    {
        assert!(!method.ends_with('.'), "{method}");
    }
}

#[tokio::test]
async fn the_host_lists_the_drivers_of_the_loop() {
    let (events, _received) = mpsc::channel(8);
    let host = MessagingHost::new(events, Arc::new(MemoryVault::default()), None);
    let (normal, direct) = host.drivers().platforms();
    assert!(
        normal.is_empty(),
        "no relay or WhatsApp driver yet: {normal:?}"
    );
    let mut direct = direct;
    direct.sort_by_key(|platform| platform.as_str());
    assert_eq!(
        direct,
        vec![Platform::Discord, Platform::Slack, Platform::Telegram]
    );
    // A driver registered later (the WhatsApp driver of codebot-whatsapp) runs that platform's normal connections.
    let harness = Harness::new(&timer_scenario(json!({}))).await;
    host.register_driver(
        Arc::new(ScriptDriver {
            platform: Platform::Whatsapp,
            adapter: harness.adapter.clone(),
            transport: Arc::new(ScriptTransport::default()),
            rate_limited: Arc::default(),
            credentials: Arc::default(),
        }),
        None,
    );
    let (normal, _) = host.drivers().platforms();
    assert_eq!(normal, vec![Platform::Whatsapp]);
    assert!(host.drivers().driver(Platform::Whatsapp, false).is_some());
    assert!(host.drivers().driver(Platform::Whatsapp, true).is_none());
    harness.service.stop().await;
}

#[tokio::test(start_paused = true)]
async fn bridge_calls_wait_for_their_answer_and_end_on_close() {
    use codebot_messaging::service::bridge::BridgePorts;
    let (events, mut received) = mpsc::channel(8);
    let ports = Arc::new(BridgePorts::new(events));
    // An answer of the wrong shape is an error of that call.
    let asking = {
        let ports = ports.clone();
        tokio::spawn(async move { ports.agents().await })
    };
    let call = received.recv().await.unwrap();
    assert_eq!(call.name, SERVICE_EVENT);
    assert_eq!(call.payload["type"], "call");
    assert_eq!(call.payload["port"], "agents");
    assert_eq!(call.payload["args"], json!({}));
    let id = call.payload["callId"].as_u64().unwrap();
    assert!(ports.reply(id, Ok(json!({ "not": "a list" }))));
    let error = asking.await.unwrap().unwrap_err();
    assert!(
        error
            .0
            .starts_with("The app answered agents with a wrong value"),
        "{error}"
    );
    // The app's error comes back as the call's error.
    let asking = {
        let ports = ports.clone();
        tokio::spawn(async move { ports.redact_text("secret").await })
    };
    let call = received.recv().await.unwrap();
    assert_eq!(call.payload["args"], json!({ "text": "secret" }));
    assert!(ports.reply(
        call.payload["callId"].as_u64().unwrap(),
        Err("The logger is gone.".into())
    ));
    assert_eq!(asking.await.unwrap().unwrap_err().0, "The logger is gone.");
    // No answer: the call ends after five minutes.
    let asking = {
        let ports = ports.clone();
        tokio::spawn(async move { ports.received("messaging:c1:d1").await })
    };
    let call = received.recv().await.unwrap();
    tokio::time::sleep(Duration::from_secs(301)).await;
    assert_eq!(
        asking.await.unwrap().unwrap_err().0,
        "The app did not answer received in time."
    );
    assert!(
        !ports.reply(call.payload["callId"].as_u64().unwrap(), Ok(json!(true))),
        "too late"
    );
    // Close: the waiting call ends at once, and later ones do not wait.
    let asking = {
        let ports = ports.clone();
        tokio::spawn(async move { ports.agents().await })
    };
    let _call = received.recv().await.unwrap();
    ports.close();
    assert_eq!(
        asking.await.unwrap().unwrap_err().0,
        "The messaging service stopped."
    );
    assert_eq!(
        ports.agents().await.unwrap_err().0,
        "The messaging service stopped."
    );
    assert!(
        received.try_recv().is_err(),
        "a closed bridge sends no call"
    );
}

#[tokio::test]
async fn live_changes_cross_the_bridge_as_events() {
    use codebot_messaging::service::bridge::BridgePorts;
    use codebot_messaging::service::engine::LiveSnapshot;
    let (events, mut received) = mpsc::channel(8);
    let ports = BridgePorts::new(events);
    ports.live(LiveUpdate {
        connection_id: "c1".into(),
        version: 7,
        live: Some(LiveSnapshot {
            state: ConnectionState::RateLimited,
            retry_at: Some("2026-01-01T00:00:00.000Z".into()),
            identity: None,
        }),
    });
    ports.live(LiveUpdate {
        connection_id: "c1".into(),
        version: 8,
        live: None,
    });
    let first = received.recv().await.unwrap();
    assert_eq!(first.name, SERVICE_EVENT);
    assert_eq!(
        first.payload,
        json!({
            "type": "live", "connectionId": "c1", "version": 7,
            "live": { "state": "rate_limited", "retryAt": "2026-01-01T00:00:00.000Z", "identity": null }
        })
    );
    assert_eq!(
        received.recv().await.unwrap().payload,
        json!({ "type": "live", "connectionId": "c1", "version": 8, "live": null })
    );
}
