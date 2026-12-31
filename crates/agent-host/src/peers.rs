use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::mailbox::peers::{PeerDelivery, is_address};
use crate::mailbox::{EnqueueInput, Io};
use crate::texts::{Param, text, text_with};
use codebot_app_services::{RemoteRequestInit, RemoteServers};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

pub const CAPABILITY: &str = "peer-agents-v1";
pub const DIRECTORY: &str = "agent:peer-directory";
pub const RECEIVE: &str = "agent:peer-receive";
pub const OUTBOX: &str = "agent:peer-outbox";
pub const ACKNOWLEDGE: &str = "agent:peer-ack";
pub const GET_SETTING: &str = "agent:get-peer-messages";
pub const SET_SETTING: &str = "agent:set-peer-messages";
pub const LIST_AGENTS: &str = "agent:list-peer-agents";
pub const METHODS: &[&str] = &[GET_SETTING, SET_SETTING, LIST_AGENTS];

pub const MAX_HOPS: u64 = 16;
pub const HOURLY_LIMIT: usize = 60;
const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 24 * HOUR_MS;
const EXPIRY_MS: i64 = 7 * DAY_MS;
const SEEN_MS: i64 = 8 * DAY_MS;
const DIRECTORY_FRESH_MS: i64 = 30_000;
// The first request of a connection also asks for the protocol of the other computer, and a relayed connection is slow.
const DIRECTORY_TIMEOUT_MS: u64 = 8_000;
const DELIVERY_TIMEOUT_MS: u64 = 60_000;
const TICK: Duration = Duration::from_secs(5);
const IDLE_PULL_MS: i64 = 60_000;
const RETRY_MS: i64 = 15_000;
const PART_LIMIT: usize = 128;
const NAME_LIMIT: usize = 120;
const STATE_FILE: &str = "codebot-peer-agents-v1.json";
const PEER_LIMIT: usize = 32;
const AGENT_LIMIT: usize = 200;

#[derive(Default)]
pub struct PeerState {
    file: Mutex<Option<Value>>,
    receiving: tokio::sync::Mutex<()>,
    ticking: tokio::sync::Mutex<()>,
    sending: Mutex<HashSet<String>>,
    pulled: Mutex<HashMap<String, i64>>,
    retry_after: Mutex<HashMap<String, i64>>,
    wake: tokio::sync::Notify,
}

impl PeerState {
    pub fn is_sending(&self, delivery_id: &str) -> bool {
        lock(&self.sending).contains(delivery_id)
    }

    pub fn wake(&self) {
        self.wake.notify_one();
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Peer {
    pub id: String,
    pub name: String,
    pub online: bool,
    pub capable: bool,
    /// `false` while the capabilities of the server are not read: then `capable` says nothing about its version.
    pub version_known: bool,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn str_of<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
}

fn iso(ms: i64) -> String {
    codebot_db::schema::iso_from_millis(ms)
}

fn part(value: &str) -> Option<&str> {
    let valid = !value.is_empty()
        && value.len() <= PART_LIMIT
        && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_');
    valid.then_some(value)
}

fn label(value: &str) -> String {
    value.chars().filter(|character| !character.is_control()).take(NAME_LIMIT).collect::<String>().trim().to_string()
}

pub fn split(address: &str) -> Option<(&str, &str)> {
    let (agent, host) = address.split_once('@')?;
    Some((part(agent)?, part(host)?))
}

pub fn newer_version_needed(server: &str) -> String {
    text_with("error.backend.peerNeedsNewerVersion", &[("server", Param::Text(server))])
}

fn state_path(host: &AgentHost) -> PathBuf {
    host.user_data().join(STATE_FILE)
}

fn with_file<T>(host: &AgentHost, work: impl FnOnce(&mut Value) -> T) -> T {
    let mut file = lock(&host.peers().file);
    let value = file.get_or_insert_with(|| {
        std::fs::read(state_path(host))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}))
    });
    work(value)
}

fn save(host: &AgentHost, change: impl FnOnce(&mut Map<String, Value>)) -> AgentResult<()> {
    with_file(host, |file| {
        let Some(fields) = file.as_object_mut() else { return Ok(()) };
        change(fields);
        let bytes = serde_json::to_vec(file).map_err(|error| AgentError::new(error.to_string()))?;
        let path = state_path(host);
        let temporary = path.with_extension("json.tmp");
        std::fs::write(&temporary, bytes)
            .and_then(|()| std::fs::rename(&temporary, &path))
            .map_err(|error| AgentError::new(error.to_string()))
    })
}

pub fn accepts_messages(host: &AgentHost) -> bool {
    with_file(host, |file| file.get("enabled") != Some(&Value::Bool(false)))
}

pub async fn own_host_id(host: &AgentHost) -> Option<String> {
    host.services().host().peer_account_host_id().await.filter(|id| part(id).is_some())
}

pub async fn peers(host: &AgentHost, own: &str) -> Vec<Peer> {
    let servers = host.services().servers();
    let mut found = Vec::new();
    for server in servers.list().await {
        let id = str_of(&server, "id");
        let same_account = str_of(&server, "kind") == "remote"
            && str_of(&server, "role") == "owner"
            && server.get("apiUrl") == Some(&Value::Null)
            && server.get("thisComputer") != Some(&Value::Bool(true))
            && server.get("hidden") != Some(&Value::Bool(true));
        if !same_account || id == own || part(id).is_none() || found.len() >= PEER_LIMIT {
            continue;
        }
        found.push(Peer {
            id: id.to_string(),
            name: label(str_of(&server, "name")),
            online: str_of(&server, "state") == "online",
            capable: servers.supports_capability(id, CAPABILITY).await,
            version_known: server.get("capabilitiesPending") != Some(&Value::Bool(true))
                && server.pointer("/compatibility/hostAppVersion") != Some(&Value::Null),
        });
    }
    found
}

async fn fetch(
    servers: &dyn RemoteServers,
    server: &str,
    path: &str,
    body: Option<Value>,
    timeout_ms: u64,
) -> Result<Value, String> {
    let init = RemoteRequestInit {
        method: body.as_ref().map(|_| "POST".to_string()),
        body,
        timeout_ms: Some(timeout_ms),
    };
    match tokio::time::timeout(Duration::from_millis(timeout_ms), servers.request(server, path, init)).await {
        Ok(Ok(value)) => Ok(value),
        failed => {
            let reason = match failed {
                Ok(Err(error)) => error.message,
                _ => "it did not answer in time".to_string(),
            };
            let route = path.split('?').next().unwrap_or(path);
            tracing::warn!(server, route, %reason, "A request to another of your servers failed.");
            Err(reason)
        }
    }
}

fn cached(host: &AgentHost, server: &str) -> Option<Value> {
    with_file(host, |file| file.get("directory").and_then(|directory| directory.get(server)).cloned())
}

fn listed_agents(value: &Value) -> Vec<Value> {
    value
        .get("agents")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|agent| part(str_of(agent, "id")).is_some())
        .take(AGENT_LIMIT)
        .map(|agent| {
            json!({
                "id": str_of(agent, "id"),
                "name": label(str_of(agent, "name")),
                "title": label(str_of(agent, "title")),
                "description": str_of(agent, "description").chars().take(300).collect::<String>(),
            })
        })
        .collect()
}

/// Reads the agents of `peer` when the kept list is old. `Some` is the reason why they could not be read.
async fn refresh_directory(host: &AgentHost, peer: &Peer) -> Option<String> {
    let fresh = cached(host, &peer.id)
        .and_then(|entry| entry.get("fetchedAt").and_then(Value::as_i64))
        .is_some_and(|at| now_ms() - at < DIRECTORY_FRESH_MS);
    if fresh || !peer.online || !peer.capable {
        return None;
    }
    let servers = host.services().servers();
    let answer = match fetch(servers.as_ref(), &peer.id, "/v1/peer/agents", None, DIRECTORY_TIMEOUT_MS).await {
        Ok(answer) => answer,
        Err(reason) => return Some(reason),
    };
    let entry = json!({
        "server": peer.name,
        "enabled": answer.get("enabled") != Some(&Value::Bool(false)),
        "agents": listed_agents(&answer),
        "fetchedAt": now_ms(),
    });
    let id = peer.id.clone();
    let saved = save(host, |file| {
        let directory = file.entry("directory").or_insert_with(|| json!({}));
        if let Some(directory) = directory.as_object_mut() {
            directory.insert(id, entry);
        }
    });
    if let Err(error) = saved {
        tracing::warn!(error = %error.message, "The agents of another server could not be kept.");
    }
    None
}

pub async fn directory(host: &AgentHost) -> Vec<Value> {
    let Some(own) = own_host_id(host).await else { return Vec::new() };
    let peers = peers(host, &own).await;
    let failures = futures_util::future::join_all(peers.iter().map(|peer| refresh_directory(host, peer))).await;
    peers
        .iter()
        .zip(failures)
        .map(|(peer, failure)| {
            let kept = cached(host, &peer.id);
            let unread = failure.filter(|_| kept.is_none());
            let entry = kept.unwrap_or_else(|| json!({}));
            let accepts = entry.get("enabled") != Some(&Value::Bool(false));
            let none = entry.get("agents").and_then(Value::as_array).is_none_or(Vec::is_empty);
            let status = if !peer.online {
                "offline".to_string()
            } else if !peer.capable && !peer.version_known {
                "connecting, its version is not known yet. Ask again in a moment".to_string()
            } else if !peer.capable {
                newer_version_needed(&peer.name)
            } else if !accepts {
                "does not accept messages from your other servers".to_string()
            } else if let Some(reason) = unread {
                format!("connected, but its list of agents could not be read: {reason}")
            } else if none {
                "online, it has no agents".to_string()
            } else {
                "online".to_string()
            };
            let agents: Vec<Value> = entry
                .get("agents")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|_| accepts && (peer.capable || !peer.online))
                .map(|agent| {
                    let mut listed = agent.clone();
                    listed["id"] = json!(format!("{}@{}", str_of(agent, "id"), peer.id));
                    listed
                })
                .collect();
            json!({ "server": peer.name, "status": status, "agents": agents })
        })
        .collect()
}

pub fn known_address_name(host: &AgentHost, address: &str) -> Option<String> {
    let (agent, server) = split(address)?;
    let entry = cached(host, server)?;
    let listed = entry
        .get("agents")
        .and_then(Value::as_array)?
        .iter()
        .find(|candidate| str_of(candidate, "id") == agent)?;
    Some(format!("{} on the server {}", str_of(listed, "name"), str_of(&entry, "server")))
}

pub async fn mention_list(host: &AgentHost) -> Value {
    let mut agents = Vec::new();
    for server in directory(host).await {
        let online = str_of(&server, "status") == "online";
        for agent in server.get("agents").and_then(Value::as_array).into_iter().flatten() {
            let mut listed = agent.clone();
            listed["server"] = server["server"].clone();
            listed["online"] = json!(online);
            agents.push(listed);
        }
    }
    json!({ "agents": agents })
}

pub async fn recipients(host: &AgentHost, addresses: &[String]) -> Result<Vec<Value>, String> {
    let Some(own) = own_host_id(host).await else { return Err(text("error.backend.peerUnavailable")) };
    let peers = peers(host, &own).await;
    let mut found = Vec::new();
    for address in addresses {
        let unknown = || text_with("error.backend.agentIdUnknown", &[("id", Param::Text(address))]);
        let (agent, server) = split(address).ok_or_else(unknown)?;
        let peer = peers.iter().find(|peer| peer.id == server).ok_or_else(unknown)?;
        if peer.online && !peer.capable && peer.version_known {
            return Err(newer_version_needed(&peer.name));
        }
        refresh_directory(host, peer).await;
        let entry = cached(host, &peer.id).unwrap_or_else(|| json!({}));
        let listed = entry
            .get("agents")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .find(|candidate| str_of(candidate, "id") == agent)
            .map(|candidate| str_of(candidate, "name").to_string());
        let name = match listed {
            Some(name) => name,
            None => host
                .mailbox()
                .with(|mailbox| mailbox.peer_names(address))
                .map(|known| str_of(&known, "name").to_string())
                .ok_or_else(unknown)?,
        };
        found.push(json!({ "id": address, "name": name, "server": peer.name, "online": peer.online }));
    }
    Ok(found)
}

pub fn sent_count(host: &AgentHost, sender: &str) -> usize {
    let since = iso(now_ms() - HOUR_MS);
    host.mailbox().with(|mailbox| mailbox.peer_messages_since(sender, &since))
}

fn local_agent(host: &AgentHost, agent_id: &str) -> Option<Map<String, Value>> {
    crate::lifecycle::list_agents(host).ok()?.into_iter().find(|agent| str_of_map(agent, "id") == agent_id)
}

fn str_of_map<'a>(value: &'a Map<String, Value>, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn portable_text(host: &AgentHost, value: &str) -> String {
    let redacted = host.parts().redactor().redact_secrets(value);
    match std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")) {
        Ok(home) if home.len() > 3 => redacted.replace(&home, "~"),
        _ => redacted,
    }
}

fn wire(host: &AgentHost, delivery: &PeerDelivery) -> Option<Value> {
    let message = &delivery.message;
    let sender = message.get("sender").map(|sender| str_of(sender, "agentId")).unwrap_or_default();
    let name = str_of_map(&local_agent(host, sender)?, "name").to_string();
    let (recipient, _) = split(&delivery.recipient)?;
    Some(json!({
        "id": str_of(message, "id"),
        "senderAgentId": sender,
        "senderName": name,
        "recipientAgentId": recipient,
        "text": portable_text(host, str_of(message, "text")),
        "replyToMessageId": message.get("replyToMessageId").cloned().unwrap_or(Value::Null),
        "expectsReply": message.get("expectsReply") != Some(&Value::Bool(false)),
        "hop": message.get("peerHop").and_then(Value::as_u64).unwrap_or(1),
    }))
}

fn attachments_of(message: &Value) -> Vec<Value> {
    message.get("attachments").and_then(Value::as_array).cloned().unwrap_or_default()
}

async fn changed(host: &Arc<AgentHost>, address: &str) {
    crate::mailbox::sync::emit_queue(host, address);
}

async fn finish(host: &Arc<AgentHost>, delivery: &PeerDelivery, failure: Option<&str>) {
    let ended = host.mailbox().with(|mailbox| mailbox.finish_peer_delivery(&delivery.delivery_id, failure));
    if let Err(error) = ended {
        tracing::warn!(error = %error.message, "A message to another server could not be closed.");
        return;
    }
    changed(host, &delivery.recipient).await;
    if let Some(failure) = failure {
        report_failure(host, delivery, failure).await;
    }
}

async fn report_failure(host: &Arc<AgentHost>, delivery: &PeerDelivery, failure: &str) {
    let message = &delivery.message;
    let sender = message.get("sender").map(|sender| str_of(sender, "agentId")).unwrap_or_default();
    if is_address(sender) || local_agent(host, sender).is_none() {
        return;
    }
    let peer = message
        .get("peers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|peer| str_of(peer, "id") == delivery.recipient);
    let server = peer.map(|peer| str_of(peer, "server")).unwrap_or_default();
    let note = format!("CodeBot note, not written by this teammate: your message to the server {server} was not delivered. {failure}");
    let task = message
        .get("senderTaskId")
        .and_then(Value::as_str)
        .filter(|task| host.mailbox().task_open(task))
        .map(str::to_string);
    let input = EnqueueInput {
        sender: json!({ "kind": "agent", "agentId": delivery.recipient }),
        recipient_agent_ids: vec![sender.to_string()],
        text: note,
        reply_to_message_id: Some(str_of(message, "id").to_string()),
        expects_reply: Some(false),
        audience_ids: Some(Vec::new()),
        requester_ids: Some(host.mailbox().with(|mailbox| mailbox.requester_ids(str_of(message, "id")))),
        peers: peer.map(|peer| json!([peer])),
        task_id: task,
        idempotency_key: Some(format!("peer-failed:{}", delivery.delivery_id)),
        ..EnqueueInput::default()
    };
    deliver_local(host, sender, input).await;
}

async fn deliver_local(host: &Arc<AgentHost>, recipient: &str, input: EnqueueInput) -> bool {
    let receipt = match host.mailbox().enqueue(input, Io::Spawn).await {
        Ok(receipt) => receipt,
        Err(error) => {
            tracing::warn!(error = %error.message, "A message of another server could not be queued.");
            return false;
        }
    };
    let delivery = receipt
        .get("deliveries")
        .and_then(Value::as_array)
        .and_then(|deliveries| deliveries.first())
        .map(|delivery| str_of(delivery, "id").to_string());
    if let Some(delivery) = delivery {
        let env = crate::tools::host_env::HostEnv::without_client(host);
        if let Err(error) = env.steer_message(recipient, &delivery).await {
            tracing::warn!(error = %error.message(), "A message of another server waits in the queue.");
        }
    }
    crate::mailbox::sync::emit_queue(host, recipient);
    host.schedule_drain(recipient);
    true
}

fn refused(reason: &str) -> Value {
    json!({ "status": "refused", "reason": reason })
}

fn accepted() -> Value {
    json!({ "status": "accepted" })
}

fn refusal_text(reason: &str) -> String {
    match reason {
        "off" => "That server does not accept messages from your other servers.",
        "unknownServer" => "That server does not know this server as one of your own servers.",
        "unknownAgent" => "No agent has that id on that server.",
        "hopLimit" => "The messages between your servers went back and forth too often.",
        "expired" => "The server was not reachable for 7 days.",
        "files" => "A file could not be sent.",
        _ => "The server refused the message.",
    }
    .to_string()
}

struct Incoming {
    id: String,
    sender: String,
    sender_name: String,
    recipient: String,
    text: String,
    reply_to: Option<String>,
    expects_reply: bool,
    hop: u64,
}

impl Incoming {
    fn parse(message: &Value) -> Option<Self> {
        let id = part(str_of(message, "id")).filter(|id| id.len() <= 64)?;
        let reply_to = match message.get("replyToMessageId") {
            None | Some(Value::Null) => None,
            Some(Value::String(reply)) => Some(part(reply)?.to_string()),
            Some(_) => return None,
        };
        Some(Self {
            id: id.to_string(),
            sender: part(str_of(message, "senderAgentId")).filter(|id| id.len() <= 64)?.to_string(),
            sender_name: label(str_of(message, "senderName")),
            recipient: part(str_of(message, "recipientAgentId"))?.to_string(),
            text: message.get("text").and_then(Value::as_str)?.to_string(),
            reply_to,
            expects_reply: message.get("expectsReply") != Some(&Value::Bool(false)),
            hop: message.get("hop").and_then(Value::as_u64)?.max(1),
        })
    }
}

#[derive(Default)]
struct IncomingFiles {
    draft_ids: Option<Vec<String>>,
    source_paths: Option<Vec<String>>,
}

async fn accept(host: &Arc<AgentHost>, peer: &Peer, message: &Value, files: IncomingFiles) -> Value {
    let Some(incoming) = Incoming::parse(message) else { return refused("invalid") };
    let address = format!("{}@{}", incoming.sender, peer.id);
    if address.len() > PART_LIMIT {
        return refused("invalid");
    }
    let _receiving = host.peers().receiving.lock().await;
    let key = format!("peer:{}:{}", peer.id, incoming.id);
    if with_file(host, |file| file.get("seen").and_then(|seen| seen.get(&key)).is_some()) {
        return accepted();
    }
    if let Some(known) = host.mailbox().with(|mailbox| mailbox.known_message(&incoming.id)) {
        let same = known.get("sender").map(|sender| str_of(sender, "agentId")) == Some(address.as_str());
        return if same { accepted() } else { refused("invalid") };
    }
    let answered = incoming.reply_to.as_ref().and_then(|reply| {
        host.mailbox().with(|mailbox| mailbox.known_message(reply)).filter(|message| {
            message.get("sender").map(|sender| str_of(sender, "agentId")) == Some(incoming.recipient.as_str())
                && message
                    .get("peers")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .any(|known| str_of(known, "id") == address)
        })
    });
    if !accepts_messages(host) && answered.is_none() {
        return refused("off");
    }
    if local_agent(host, &incoming.recipient).is_none() {
        return refused("unknownAgent");
    }
    if incoming.hop > MAX_HOPS {
        return refused("hopLimit");
    }
    if sent_count(host, &address) >= HOURLY_LIMIT {
        return refused("rateLimit");
    }
    let task = incoming.reply_to.as_ref().filter(|_| answered.is_some()).and_then(|reply| {
        let recipients = [incoming.recipient.clone()];
        host.mailbox()
            .with(|mailbox| mailbox.answer_task_id(&address, reply, &recipients))
            .filter(|task| host.mailbox().task_open(task))
    });
    let with_files = files.draft_ids.is_some() || files.source_paths.is_some();
    let length = codebot_runtime::js_text::utf16_len(&incoming.text);
    let final_failure = with_files || incoming.text.trim().is_empty() || length > crate::mailbox::store::MESSAGE_TEXT_LIMIT;
    let requester_ids = incoming
        .reply_to
        .as_ref()
        .filter(|_| answered.is_some())
        .map(|request| host.mailbox().with(|mailbox| mailbox.requester_ids(request)));
    let input = EnqueueInput {
        requester_ids,
        sender: json!({ "kind": "agent", "agentId": address }),
        recipient_agent_ids: vec![incoming.recipient.clone()],
        text: incoming.text.clone(),
        reply_to_message_id: answered.as_ref().and(incoming.reply_to.clone()),
        expects_reply: (!incoming.expects_reply).then_some(false),
        audience_ids: Some(Vec::new()),
        peers: Some(json!([{ "id": address, "name": incoming.sender_name, "server": peer.name }])),
        peer_hop: Some(incoming.hop),
        task_id: task,
        message_id: Some(incoming.id.clone()),
        idempotency_key: Some(key.clone()),
        draft_ids: files.draft_ids,
        source_paths: files.source_paths,
        ..EnqueueInput::default()
    };
    if !deliver_local(host, &incoming.recipient, input).await {
        return refused(if final_failure { "invalid" } else { "rateLimit" });
    }
    let kept = save(host, |file| {
        let seen = file.entry("seen").or_insert_with(|| json!({}));
        if let Some(seen) = seen.as_object_mut() {
            let oldest = now_ms() - SEEN_MS;
            seen.retain(|_, at| at.as_i64().is_some_and(|at| at >= oldest));
            seen.insert(key, json!(now_ms()));
        }
    });
    if let Err(error) = kept {
        tracing::warn!(error = %error.message, "A received message of another server could not be noted.");
    }
    accepted()
}

async fn calling_peer(host: &Arc<AgentHost>, input: &Value) -> Option<Peer> {
    let own = own_host_id(host).await?;
    let origin = str_of(input, "hostId");
    peers(host, &own).await.into_iter().find(|peer| peer.id == origin)
}

pub async fn receive(host: &Arc<AgentHost>, input: &Value) -> Value {
    let Some(peer) = calling_peer(host, input).await else { return refused("unknownServer") };
    let Some(message) = input.get("message") else { return refused("invalid") };
    let draft_ids = message
        .get("attachmentDraftIds")
        .and_then(Value::as_array)
        .map(|ids| ids.iter().filter_map(Value::as_str).map(str::to_string).collect::<Vec<_>>())
        .filter(|ids| !ids.is_empty());
    accept(host, &peer, message, IncomingFiles { draft_ids, source_paths: None }).await
}

pub async fn own_directory(host: &Arc<AgentHost>) -> Value {
    let enabled = own_host_id(host).await.is_some() && accepts_messages(host);
    let agents = if enabled { crate::lifecycle::list_agents(host).unwrap_or_default() } else { Vec::new() };
    let agents: Vec<Value> = agents
        .into_iter()
        .map(|agent| {
            json!({
                "id": str_of_map(&agent, "id"),
                "name": str_of_map(&agent, "name"),
                "title": str_of_map(&agent, "title"),
                "description": str_of_map(&agent, "description").chars().take(300).collect::<String>(),
            })
        })
        .collect();
    json!({ "enabled": enabled, "agents": agents })
}

pub async fn outbox(host: &Arc<AgentHost>, input: &Value) -> Value {
    let Some(peer) = calling_peer(host, input).await else { return json!({ "messages": [] }) };
    let mut messages = Vec::new();
    for delivery in host.mailbox().with(|mailbox| mailbox.peer_deliveries()) {
        if split(&delivery.recipient).is_none_or(|(_, server)| server != peer.id) {
            continue;
        }
        let Some(mut message) = wire(host, &delivery) else { continue };
        let files: Vec<Value> = attachments_of(&delivery.message)
            .iter()
            .map(|file| json!({ "id": str_of(file, "id"), "name": str_of(file, "name") }))
            .collect();
        message["attachments"] = Value::Array(files);
        messages.push(message);
        if messages.len() >= PEER_LIMIT {
            break;
        }
    }
    json!({ "messages": messages })
}

pub async fn acknowledge(host: &Arc<AgentHost>, input: &Value) -> Value {
    let Some(peer) = calling_peer(host, input).await else { return json!({}) };
    let results = input.get("results").and_then(Value::as_array).cloned().unwrap_or_default();
    for delivery in host.mailbox().with(|mailbox| mailbox.peer_deliveries()) {
        if split(&delivery.recipient).is_none_or(|(_, server)| server != peer.id) {
            continue;
        }
        let Some(result) = results.iter().find(|result| str_of(result, "id") == str_of(&delivery.message, "id")) else {
            continue;
        };
        match str_of(result, "status") {
            "accepted" => finish(host, &delivery, None).await,
            "refused" if str_of(result, "reason") != "rateLimit" => {
                finish(host, &delivery, Some(&refusal_text(str_of(result, "reason")))).await;
            }
            _ => {}
        }
    }
    json!({})
}

async fn upload(servers: &dyn RemoteServers, server: &str, file: &Value) -> Option<String> {
    let path = str_of(file, "path").to_string();
    let bytes = tokio::task::spawn_blocking(move || std::fs::read(path)).await.ok()?.ok()?;
    let mime = match str_of(file, "mimeType") {
        "" => "application/octet-stream",
        mime => mime,
    };
    let summary = servers.upload_attachment(str_of(file, "name"), mime, bytes, server, None).await.ok()?;
    summary.get("id").and_then(Value::as_str).map(str::to_string)
}

async fn push(host: &Arc<AgentHost>, own: &str, peer: &Peer, delivery: &PeerDelivery) {
    let Some(mut message) = wire(host, delivery) else {
        finish(host, delivery, Some(&refusal_text("invalid"))).await;
        return;
    };
    let servers = host.services().servers();
    let mut drafts = Vec::new();
    for file in attachments_of(&delivery.message) {
        let Some(draft) = upload(servers.as_ref(), &peer.id, &file).await else { return };
        drafts.push(Value::String(draft));
    }
    message["attachmentDraftIds"] = Value::Array(drafts);
    let body = json!({ "hostId": own, "message": message });
    let Ok(answer) = fetch(servers.as_ref(), &peer.id, "/v1/peer/messages", Some(body), DELIVERY_TIMEOUT_MS).await
    else {
        return;
    };
    match str_of(&answer, "status") {
        "accepted" => finish(host, delivery, None).await,
        "refused" if str_of(&answer, "reason") != "rateLimit" => {
            finish(host, delivery, Some(&refusal_text(str_of(&answer, "reason")))).await;
        }
        _ => {}
    }
}

async fn download(host: &AgentHost, server: &str, message_id: &str, files: &[Value]) -> Option<(PathBuf, Vec<String>)> {
    use base64::Engine;
    let servers = host.services().servers();
    let root = host.user_data().join("peer-incoming").join(message_id);
    let mut paths = Vec::new();
    for (index, file) in files.iter().take(crate::mailbox::files::MAX_ATTACHMENTS).enumerate() {
        let answer = servers.download_attachment(str_of(file, "id"), server, Value::Null).await.ok()?;
        let bytes = base64::engine::general_purpose::STANDARD.decode(str_of(&answer, "bytes")).ok()?;
        if bytes.len() as u64 > crate::mailbox::files::MAX_FILE_BYTES {
            return None;
        }
        let folder = root.join(index.to_string());
        let path = folder.join(crate::mailbox::names::sanitize_name(str_of(file, "name")));
        std::fs::create_dir_all(&folder).ok()?;
        std::fs::write(&path, bytes).ok()?;
        paths.push(path.display().to_string());
    }
    Some((root, paths))
}

async fn pull(host: &Arc<AgentHost>, own: &str, peer: &Peer) {
    let servers = host.services().servers();
    let path = format!("/v1/peer/outbox?hostId={own}");
    let Ok(answer) = fetch(servers.as_ref(), &peer.id, &path, None, DELIVERY_TIMEOUT_MS).await else { return };
    let messages = answer.get("messages").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut results = Vec::new();
    for message in messages.iter().take(PEER_LIMIT) {
        let Some(id) = part(str_of(message, "id")) else { continue };
        let files = attachments_of(message);
        let fetched = if files.is_empty() { None } else { download(host, &peer.id, id, &files).await };
        if !files.is_empty() && fetched.is_none() {
            continue;
        }
        let source_paths = fetched.as_ref().map(|(_, paths)| paths.clone());
        let mut result = accept(host, peer, message, IncomingFiles { draft_ids: None, source_paths }).await;
        if let Some((root, _)) = fetched {
            let _ = std::fs::remove_dir_all(root);
        }
        result["id"] = json!(id);
        results.push(result);
    }
    if !results.is_empty() {
        let body = json!({ "hostId": own, "results": results });
        // A lost answer is sent again with the next pull; `fetch` logs the reason.
        let _ = fetch(servers.as_ref(), &peer.id, "/v1/peer/ack", Some(body), DELIVERY_TIMEOUT_MS).await;
    }
}

pub async fn tick(host: &Arc<AgentHost>) {
    let _ticking = host.peers().ticking.lock().await;
    let Some(own) = own_host_id(host).await else { return };
    let peers = peers(host, &own).await;
    let pending = host.mailbox().with(|mailbox| mailbox.peer_deliveries());
    let expired = iso(now_ms() - EXPIRY_MS);
    for delivery in pending {
        if delivery.created_at < expired {
            finish(host, &delivery, Some(&refusal_text("expired"))).await;
            continue;
        }
        let Some((_, server)) = split(&delivery.recipient) else { continue };
        let Some(peer) = peers.iter().find(|peer| peer.id == server && peer.online && peer.capable) else { continue };
        let waiting = lock(&host.peers().retry_after).get(&delivery.delivery_id).is_some_and(|after| now_ms() < *after);
        if waiting {
            continue;
        }
        let id = delivery.delivery_id.clone();
        lock(&host.peers().sending).insert(id.clone());
        let still_queued = host
            .mailbox()
            .with(|mailbox| mailbox.peer_deliveries())
            .iter()
            .any(|current| current.delivery_id == id);
        if still_queued {
            lock(&host.peers().retry_after).insert(id.clone(), now_ms() + RETRY_MS);
            push(host, &own, peer, &delivery).await;
        }
        lock(&host.peers().sending).remove(&id);
    }
    let since = iso(now_ms() - DAY_MS);
    let awaited = host.mailbox().with(|mailbox| mailbox.awaited_peer_hosts(&since));
    for peer in peers.iter().filter(|peer| peer.online && peer.capable) {
        let due = awaited.contains(&peer.id)
            || lock(&host.peers().pulled).get(&peer.id).is_none_or(|at| now_ms() - at >= IDLE_PULL_MS);
        if due {
            lock(&host.peers().pulled).insert(peer.id.clone(), now_ms());
            pull(host, &own, peer).await;
        }
    }
}

async fn run(host: Weak<AgentHost>) {
    loop {
        let Some(host) = host.upgrade() else { return };
        if !host.is_stopping() {
            tick(&host).await;
        }
        let waker = Arc::clone(&host);
        drop(host);
        let _ = tokio::time::timeout(TICK, waker.peers().wake.notified()).await;
    }
}

pub fn start(host: &Arc<AgentHost>) {
    let weak = Arc::downgrade(host);
    host.spawn(move |_| run(weak));
}

async fn agents_of_other_servers(host: &Arc<AgentHost>, server_id: &str) -> AgentResult<Value> {
    if server_id == codebot_app_services::servers::LOCAL_SERVER_ID {
        return Ok(mention_list(host).await);
    }
    let servers = host.services().servers();
    if !servers.supports_capability(server_id, CAPABILITY).await {
        return Ok(json!({ "agents": [] }));
    }
    servers
        .request(server_id, "/v1/admin/host/peer-agents", RemoteRequestInit::post(json!({})))
        .await
        .map_err(crate::admin::service_failure)
}

async fn setting(host: &Arc<AgentHost>, server_id: &str, enabled: Option<bool>) -> AgentResult<Value> {
    if server_id == codebot_app_services::servers::LOCAL_SERVER_ID {
        if let Some(enabled) = enabled {
            save(host, |file| {
                file.insert("enabled".into(), json!(enabled));
            })?;
        }
        let available = own_host_id(host).await.is_some();
        return Ok(json!({ "enabled": accepts_messages(host), "available": available }));
    }
    let servers = host.services().servers();
    if !servers.supports_capability(server_id, CAPABILITY).await {
        return Err(AgentError::text("error.team.peerMessagesUnsupported"));
    }
    let (path, body) = match enabled {
        None => ("/v1/admin/host/peer-messages", json!({})),
        Some(enabled) => ("/v1/admin/host/peer-messages/update", json!({ "enabled": enabled })),
    };
    let answer = servers
        .request(server_id, path, RemoteRequestInit::post(body))
        .await
        .map_err(crate::admin::service_failure)?;
    Ok(json!({ "enabled": answer.get("enabled") != Some(&Value::Bool(false)), "available": true }))
}

pub fn register(registry: &mut codebot_bridge::server::Registry, host: &Arc<AgentHost>) {
    for method in [DIRECTORY, RECEIVE, OUTBOX, ACKNOWLEDGE, GET_SETTING, SET_SETTING, LIST_AGENTS] {
        let host = Arc::clone(host);
        registry.register(method, move |call| {
            let host = Arc::clone(&host);
            async move {
                host.remember(&call);
                let payload = crate::request::scoped_payload(&call.params)?;
                let server_id = str_of(&call.params, "serverId").to_string();
                let value = host
                    .run(move |host| async move {
                        match method {
                            DIRECTORY => Ok(own_directory(&host).await),
                            RECEIVE => Ok(receive(&host, &payload).await),
                            OUTBOX => Ok(outbox(&host, &payload).await),
                            ACKNOWLEDGE => Ok(acknowledge(&host, &payload).await),
                            GET_SETTING => setting(&host, &server_id, None).await,
                            LIST_AGENTS => agents_of_other_servers(&host, &server_id).await,
                            _ => {
                                let enabled = payload
                                    .get("enabled")
                                    .and_then(Value::as_bool)
                                    .ok_or_else(|| AgentError::invalid("enabled must be a boolean.".to_string()))?;
                                setting(&host, &server_id, Some(enabled)).await
                            }
                        }
                    })
                    .await??;
                Ok(value)
            }
        });
    }
}
