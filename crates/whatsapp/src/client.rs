//! The WhatsApp client over one connection: pairing, login, prekeys, receiving and sending
//! (`Socket/socket.ts`, `messages-recv.ts`, `messages-send.ts`, `groups.ts`, `chats.ts` of Baileys: the
//! parts CodeBot uses).
//!
//! Incoming nodes are handled one at a time, in arrival order, by one loop (`run`). Baileys runs the
//! handlers of different node types side by side; here a message, a receipt and a notification wait for
//! each other. That keeps the Signal state changes in arrival order. Queries made by a handler do not block
//! the reader (see `socket.rs`).
//!
//! Tasks (pattern D7): [`Client::connect`] spawns nothing. It gives back a [`ClientDriver`] whose `run(cancel)`
//! joins the socket loops, the node handler and the pairing QR timer; the caller owns that one future.
use crate::binary::jid::{
    are_jids_same_user, is_hosted_lid_user, is_hosted_pn_user, is_jid_broadcast, is_jid_group,
    is_jid_meta_ai, is_jid_newsletter, is_jid_status_broadcast, is_lid_user, is_pn_user, jid_decode,
    jid_encode, jid_normalized_user, S_WHATSAPP_NET,
};
use crate::binary::{Content, Node};
use crate::creds::buffer_from_json;
use crate::crypto::{with_key_type, KeyPair};
use crate::message::{
    encode_wa_message, media_type, message_type, normalize_message_content, participant_hash,
    reporting_token_node, should_include_reporting_token, unpad_random_max16, MessageKey, WaMessage,
    MISSING_KEYS_ERROR_TEXT, NO_MESSAGE_FOUND_ERROR_TEXT, STUB_CIPHERTEXT,
};
use crate::pairing::{companion_finish, companion_hello_node, configure_successful_pairing, new_adv_secret, new_pairing_code, qr_data};
use crate::payload::encode_big_endian;
use crate::proto;
use crate::repository::{LidMapping, SignalRepository};
use crate::signal::session_builder::{PreKeyBundle, PreKeyPublic, SignedPreKeyPublic};
use crate::socket::{self, reason, CloseReason, Connected, Dialer, Socket, SocketConfig, SocketDriver, SocketError};
use crate::store::DeviceStore;
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use prost::Message as _;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, Notify};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

const MIN_PREKEY_COUNT: u32 = 5;
const INITIAL_PREKEY_COUNT: u32 = 812;
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_MSG_RETRY_COUNT: u32 = 5;
const RETRY_REQUEST_DELAY: Duration = Duration::from_millis(250);
const USER_DEVICES_TTL: Duration = Duration::from_secs(5 * 60);
const STATUS_EXPIRY_SECONDS: u64 = 24 * 60 * 60;
const TC_TOKEN_BUCKET_DURATION: i64 = 604_800;
const TC_TOKEN_NUM_BUCKETS: i64 = 4;
/// `NACK_REASONS`.
const NACK_PARSING_ERROR: u16 = 487;
const NACK_MISSING_MESSAGE_SECRET: u16 = 495;
const NACK_UNHANDLED_ERROR: u16 = 500;

/// What the client reports. The channel is bounded: a slow reader slows the node handler down.
#[derive(Debug, Clone)]
pub enum ClientEvent {
    /// A pairing QR text to draw (`connection.update` with `qr`).
    Qr(String),
    /// The phone linked this device; the server restarts the connection next (`isNewLogin`).
    Paired,
    /// Login finished (`connection: 'open'`).
    Open,
    /// The offline backlog has been delivered (`receivedPendingNotifications`).
    PendingNotificationsDone { count: u32 },
    Message(Box<WaMessage>),
    Receipt(Receipt),
    /// The server's ack of a sent message (`CB:ack,class:message`); `error` is set when it was refused.
    MessageAck { id: String, error: Option<String> },
    Closed(CloseReason),
}

/// A delivery or read receipt for messages this account sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Receipt {
    pub remote_jid: String,
    pub participant: Option<String>,
    pub ids: Vec<String>,
    pub kind: Option<String>,
    pub timestamp: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct ClientConfig {
    pub socket: SocketConfig,
    /// How long the first pairing code lives (60 s), the later ones live 20 s (`qrTimeout`).
    pub qr_timeout: Option<Duration>,
    /// Receipts are sent as `inactive` unless the presence is `available` (`sendActiveReceipts`).
    pub send_active_receipts: bool,
    /// Where media goes (`https`; the tests use a local `http` server).
    pub media: crate::media::MediaHttp,
}

impl ClientConfig {
    pub fn new(socket: SocketConfig) -> Self {
        ClientConfig {
            socket,
            qr_timeout: None,
            send_active_receipts: false,
            media: crate::media::MediaHttp::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupParticipant {
    pub id: String,
    pub phone_number: Option<String>,
    pub lid: Option<String>,
    pub admin: Option<String>,
}

/// `GroupMetadata` (the fields CodeBot reads).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupMetadata {
    pub id: String,
    pub subject: String,
    /// `lid` or `pn`.
    pub addressing_mode: String,
    pub owner: Option<String>,
    pub creation: Option<u64>,
    pub size: usize,
    pub description: Option<String>,
    pub announce: bool,
    pub restrict: bool,
    pub ephemeral_duration: Option<u32>,
    pub participants: Vec<GroupParticipant>,
}

/// A device a message goes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceJid {
    pub user: String,
    pub device: u32,
    pub jid: String,
}

/// What `relay_message` needs besides the message.
#[derive(Debug, Clone, Default)]
pub struct RelayOptions {
    pub message_id: Option<String>,
    /// A retry resend to one device (`participant: { jid, count }`).
    pub participant: Option<(String, u32)>,
    pub additional_attributes: BTreeMap<String, String>,
    pub additional_nodes: Vec<Node>,
    pub use_user_devices_cache: bool,
    pub group: Option<GroupMetadata>,
}

#[derive(Default)]
struct State {
    /// The refs of the pairing codes still to show, and the one on screen.
    qr_refs: Vec<String>,
    qr_current: Option<String>,
    qr_cancel: Option<CancellationToken>,
    server_time_offset_ms: i64,
    devices: HashMap<String, (Vec<DeviceJid>, Instant)>,
    privacy_token_on_1to1: bool,
    lid_trusted_token_issue_to_lid: bool,
    /// Outgoing retries per `id:participant` (`msgRetryCache`).
    resend_counts: HashMap<String, u32>,
    /// Incoming retry requests sent per `id:participant`.
    retry_requests: HashMap<String, u32>,
    pre_key_upload_running: bool,
    in_flight_pre_key_low: HashSet<String>,
    media_conn: Option<(crate::media::MediaConn, Instant)>,
    media_retries: HashMap<String, tokio::sync::oneshot::Sender<crate::media::MediaRetry>>,
}

pub struct Client {
    socket: Socket,
    store: Arc<DeviceStore>,
    repo: Arc<SignalRepository>,
    config: ClientConfig,
    events: mpsc::Sender<ClientEvent>,
    state: Mutex<State>,
    handling_since: Mutex<Option<Instant>>,
    send_active_receipts: std::sync::atomic::AtomicBool,
    /// Wakes the QR timer when a `pair-device` brought new refs.
    qr_wake: Notify,
    token_requests: mpsc::UnboundedSender<TokenRequest>,
}

struct TokenRequest {
    destination: String,
    storage: String,
}

/// The loops of one client connection (pattern D7): the owner runs [`ClientDriver::run`] until it ends, which is
/// after the socket closed and the last event (`Closed`) was sent.
pub struct ClientDriver {
    client: Arc<Client>,
    nodes: mpsc::UnboundedReceiver<Node>,
    token_requests: mpsc::UnboundedReceiver<TokenRequest>,
    socket: SocketDriver,
}

impl ClientDriver {
    /// Runs the socket, the node handler and the QR timer. A cancel of `cancel` closes the connection (428); the
    /// node handler then ends and reports `Closed`.
    pub async fn run(self, cancel: CancellationToken) {
        let ClientDriver { client, nodes, token_requests, socket } = self;
        let (work, queued) = mpsc::unbounded_channel();
        tokio::join!(
            socket.run(cancel),
            client.sort_nodes(nodes, work),
            Arc::clone(&client).run(queued),
            client.issue_privacy_tokens(token_requests),
            client.qr_timer()
        );
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error(transparent)]
    Socket(#[from] SocketError),
    #[error(transparent)]
    Repo(#[from] crate::repository::RepoError),
    #[error(transparent)]
    Store(#[from] crate::store::StoreError),
    #[error("{0}")]
    Other(String),
}

impl ClientError {
    pub fn other(text: impl Into<String>) -> Self {
        ClientError::Other(text.into())
    }
}

pub type ClientResult<T> = Result<T, ClientError>;

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn unix_seconds() -> u64 {
    (now_ms() / 1000) as u64
}

/// `buildAckStanza` (CodeBot patch: no `from` until the device is linked).
pub fn ack_stanza(node: &Node, error_code: Option<u16>, me_id: Option<&str>) -> Node {
    let mut ack = Node::new("ack")
        .attr("id", node.get_attr("id").unwrap_or_default())
        .attr("to", node.get_attr("from").unwrap_or_default())
        .attr("class", node.tag.clone());
    if let Some(code) = error_code {
        ack = ack.attr("error", code.to_string());
    }
    if let Some(participant) = node.get_attr("participant") {
        ack = ack.attr("participant", participant);
    }
    if let Some(recipient) = node.get_attr("recipient") {
        ack = ack.attr("recipient", recipient);
    }
    if let Some(kind) = node.get_attr("type") {
        ack = ack.attr("type", kind);
    }
    if node.tag == "message"
        && let Some(me) = me_id {
            ack = ack.attr("from", me);
        }
    ack
}

/// `xmppSignedPreKey`.
fn signed_pre_key_node(key: &crate::crypto::SignedKeyPair) -> Node {
    Node::new("skey").children(vec![
        Node::new("id").bytes(encode_big_endian(key.key_id, 3)),
        Node::new("value").bytes(key.key_pair.public.to_vec()),
        Node::new("signature").bytes(key.signature.clone()),
    ])
}

/// `xmppPreKey`.
fn pre_key_node(pair: &KeyPair, id: u32) -> Node {
    Node::new("key").children(vec![
        Node::new("id").bytes(encode_big_endian(id, 3)),
        Node::new("value").bytes(pair.public.to_vec()),
    ])
}

/// `extractGroupMetadata`.
pub fn extract_group_metadata(result: &Node) -> ClientResult<GroupMetadata> {
    let Some(group) = result.child("group") else {
        if let Some(error) = result.child("error") {
            return Err(ClientError::other(
                error.get_attr("text").unwrap_or("group metadata query failed").to_string(),
            ));
        }
        return Err(ClientError::other("Invalid group metadata response: missing <group> node"));
    };
    let raw_id = group
        .get_attr("id")
        .ok_or_else(|| ClientError::other("Invalid group metadata response: missing group id"))?;
    let id = if raw_id.contains('@') {
        raw_id.to_string()
    } else {
        jid_encode(raw_id, "g.us", None, None)
    };
    let participants: Vec<GroupParticipant> = group
        .children_by_tag("participant")
        .map(|p| {
            let jid = p.get_attr("jid").unwrap_or_default().to_string();
            let phone = p.get_attr("phone_number").map(str::to_string);
            let lid = p.get_attr("lid").map(str::to_string);
            GroupParticipant {
                phone_number: phone.filter(|ph| is_lid_user(&jid) && is_pn_user(ph)),
                lid: lid.filter(|l| is_pn_user(&jid) && is_lid_user(l)),
                admin: p.get_attr("type").map(str::to_string),
                id: jid,
            }
        })
        .collect();
    Ok(GroupMetadata {
        id,
        subject: group.get_attr("subject").unwrap_or_default().to_string(),
        addressing_mode: if group.get_attr("addressing_mode") == Some("lid") {
            "lid".into()
        } else {
            "pn".into()
        },
        owner: group.get_attr("creator").map(jid_normalized_user),
        creation: group.get_attr("creation").and_then(|c| c.parse().ok()),
        size: group
            .get_attr("size")
            .and_then(|s| s.parse().ok())
            .unwrap_or(participants.len()),
        description: group.child("description").and_then(|d| d.child_string("body")),
        announce: group.child("announcement").is_some(),
        restrict: group.child("locked").is_some(),
        ephemeral_duration: group
            .child("ephemeral")
            .and_then(|e| e.get_attr("expiration"))
            .and_then(|e| e.parse().ok()),
        participants,
    })
}

/// `extractAddressingContext`.
fn addressing_context(stanza: &Node) -> (String, Option<String>, Option<String>) {
    let sender = stanza.get_attr("participant").or(stanza.get_attr("from")).unwrap_or_default();
    let mode = stanza
        .get_attr("addressing_mode")
        .map(str::to_string)
        .unwrap_or_else(|| if sender.ends_with("lid") { "lid".into() } else { "pn".into() });
    let attr = |name: &str| stanza.get_attr(name).map(str::to_string);
    if mode == "lid" {
        let alt = attr("participant_pn").or(attr("sender_pn")).or(attr("peer_recipient_pn"));
        (mode, alt, attr("recipient_pn"))
    } else {
        let alt = attr("participant_lid").or(attr("sender_lid")).or(attr("peer_recipient_lid"));
        (mode, alt, attr("recipient_lid"))
    }
}

/// `decodeMessageNode`: the key, the author and the sender of a message stanza.
pub fn decode_message_node(stanza: &Node, me_id: &str, me_lid: &str) -> ClientResult<(WaMessage, String, String)> {
    let id = stanza
        .get_attr("id")
        .ok_or_else(|| ClientError::other("Invalid message stanza: missing id attribute"))?;
    let from = stanza
        .get_attr("from")
        .ok_or_else(|| ClientError::other("Invalid message stanza: missing from attribute"))?;
    let participant = stanza.get_attr("participant").map(str::to_string);
    let recipient = stanza.get_attr("recipient");
    let (mode, sender_alt, _) = addressing_context(stanza);
    let is_me = |jid: &str| are_jids_same_user(jid, me_id);
    let is_me_lid = |jid: &str| are_jids_same_user(jid, me_lid);
    let chat_kind;
    let chat_id;
    let author;
    let from_me;
    if is_pn_user(from) || is_lid_user(from) || is_hosted_lid_user(from) || is_hosted_pn_user(from) {
        if let Some(recipient) = recipient.filter(|r| !is_jid_meta_ai(r)) {
            if !is_me(from) && !is_me_lid(from) {
                return Err(ClientError::other("receipient present, but msg not from me"));
            }
            from_me = true;
            chat_id = recipient.to_string();
        } else {
            from_me = is_me(from) || is_me_lid(from);
            chat_id = from.to_string();
        }
        chat_kind = "chat";
        author = from.to_string();
    } else if is_jid_group(from) {
        let p = participant
            .clone()
            .ok_or_else(|| ClientError::other("No participant in group message"))?;
        from_me = is_me(&p) || is_me_lid(&p);
        chat_kind = "group";
        author = p;
        chat_id = from.to_string();
    } else if is_jid_broadcast(from) {
        let p = participant
            .clone()
            .ok_or_else(|| ClientError::other("No participant in group message"))?;
        from_me = is_me(&p);
        chat_kind = "broadcast";
        chat_id = from.to_string();
        author = p;
    } else if is_jid_newsletter(from) {
        chat_kind = "newsletter";
        chat_id = from.to_string();
        author = from.to_string();
        from_me = is_me(from) || is_me_lid(from);
    } else {
        return Err(ClientError::other("Unknown message type"));
    }
    let group = is_jid_group(&chat_id);
    let message = WaMessage {
        key: MessageKey {
            remote_jid_alt: if group { None } else { sender_alt.clone() },
            participant_alt: if group { sender_alt } else { None },
            remote_jid: chat_id.clone(),
            from_me,
            id: id.to_string(),
            participant,
            addressing_mode: Some(mode),
        },
        timestamp: stanza.get_attr("t").and_then(|t| t.parse().ok()).unwrap_or(0),
        push_name: stanza.get_attr("notify").map(str::to_string),
        category: stanza.get_attr("category").map(str::to_string),
        offline: stanza.get_attr("offline").is_some(),
        ..Default::default()
    };
    let sender = if chat_kind == "chat" { author.clone() } else { chat_id };
    Ok((message, author, sender))
}

/// `extractE2ESessionFromRetryReceipt`.
fn bundle_from_retry_receipt(receipt: &Node) -> Option<PreKeyBundle> {
    let keys = receipt.child("keys")?;
    if keys.child_bytes("type")? != [5u8] {
        return None;
    }
    let identity = keys.child_bytes("identity").filter(|i| i.len() == 32)?;
    let skey = keys.child("skey")?;
    let registration_id = receipt.child_uint("registration", 4)? as u32;
    let signed_pub = skey.child_bytes("value").filter(|v| v.len() == 32)?;
    let signature = skey.child_bytes("signature")?;
    let signed_id = skey.child_uint("id", 3)? as u32;
    let pre_key = match keys.child("key") {
        Some(key) => {
            let public = key.child_bytes("value").filter(|v| v.len() == 32)?;
            let id = key.child_uint("id", 3)? as u32;
            Some(PreKeyPublic {
                key_id: id,
                public_key: with_key_type(public).ok()?.to_vec(),
            })
        }
        None => None,
    };
    Some(PreKeyBundle {
        registration_id,
        identity_key: with_key_type(identity).ok()?.to_vec(),
        signed_pre_key: SignedPreKeyPublic {
            key_id: signed_id,
            public_key: with_key_type(signed_pub).ok()?.to_vec(),
            signature: signature.to_vec(),
        },
        pre_key,
    })
}

/// `isTcTokenExpired`.
fn tc_token_expired(timestamp: Option<i64>) -> bool {
    let Some(ts) = timestamp else { return true };
    let now = now_ms() / 1000;
    let cutoff = (now / TC_TOKEN_BUCKET_DURATION - (TC_TOKEN_NUM_BUCKETS - 1)) * TC_TOKEN_BUCKET_DURATION;
    ts < cutoff
}

/// `shouldSendNewTcToken`.
fn should_send_new_tc_token(sender_timestamp: Option<i64>) -> bool {
    match sender_timestamp {
        None => true,
        Some(ts) => (now_ms() / 1000) / TC_TOKEN_BUCKET_DURATION > ts / TC_TOKEN_BUCKET_DURATION,
    }
}

fn json_number(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

impl Client {
    /// Connects and starts the node handler. Events arrive on the returned channel; the last one is
    /// `Closed`.
    pub async fn connect(
        dialer: &dyn Dialer,
        store: Arc<DeviceStore>,
        repo: Arc<SignalRepository>,
        config: ClientConfig,
    ) -> Result<(Arc<Client>, mpsc::Receiver<ClientEvent>, ClientDriver), SocketError> {
        let creds = store.creds();
        let Connected { socket, nodes, driver } = socket::connect(dialer, &creds, &config.socket).await?;
        let (events, receiver) = mpsc::channel(256);
        let (token_requests, queued_tokens) = mpsc::unbounded_channel();
        let client = Arc::new(Client {
            send_active_receipts: std::sync::atomic::AtomicBool::new(config.send_active_receipts),
            socket,
            store,
            repo,
            config,
            events,
            state: Mutex::new(State {
                privacy_token_on_1to1: true,
                ..Default::default()
            }),
            handling_since: Mutex::new(None),
            qr_wake: Notify::new(),
            token_requests,
        });
        let driver = ClientDriver {
            client: Arc::clone(&client),
            nodes,
            token_requests: queued_tokens,
            socket: driver,
        };
        Ok((client, receiver, driver))
    }

    pub fn socket(&self) -> &Socket {
        &self.socket
    }

    pub fn store(&self) -> &Arc<DeviceStore> {
        &self.store
    }

    pub fn repository(&self) -> &Arc<SignalRepository> {
        &self.repo
    }

    /// Since when the node handler has been busy with one node (the stall check of the session).
    pub fn handling_since(&self) -> Option<Instant> {
        *self.handling_since.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn close(&self, why: CloseReason) {
        self.socket.close(why);
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn me_id(&self) -> Option<String> {
        self.store.creds().me.map(|m| m.id)
    }

    fn me_lid(&self) -> Option<String> {
        self.store.creds().me.and_then(|m| m.lid)
    }

    async fn emit(&self, event: ClientEvent) {
        let _ = self.events.send(event).await;
    }

    async fn sort_nodes(&self, mut nodes: mpsc::UnboundedReceiver<Node>, work: mpsc::UnboundedSender<Node>) {
        loop {
            let node = tokio::select! {
                biased;
                node = nodes.recv() => node,
                _ = self.socket.closed() => None,
            };
            let Some(node) = node else { return };
            if node.tag != "ack" {
                if work.send(node).is_err() {
                    return;
                }
            } else if node.get_attr("class") == Some("message") {
                self.emit(ClientEvent::MessageAck {
                    id: node.get_attr("id").unwrap_or_default().to_string(),
                    error: node.get_attr("error").map(str::to_string),
                })
                .await;
            }
        }
    }

    async fn run(self: Arc<Self>, mut nodes: mpsc::UnboundedReceiver<Node>) {
        loop {
            let node = tokio::select! {
                node = nodes.recv() => node,
                _ = self.socket.closed() => None,
            };
            let Some(node) = node else { break };
            *self.handling_since.lock().unwrap_or_else(|p| p.into_inner()) = Some(Instant::now());
            self.handle(node).await;
            *self.handling_since.lock().unwrap_or_else(|p| p.into_inner()) = None;
        }
        let reason = self.socket.closed().await;
        if let Some(cancel) = self.state().qr_cancel.take() {
            cancel.cancel();
        }
        self.emit(ClientEvent::Closed(reason)).await;
    }

    async fn handle(self: &Arc<Self>, node: Node) {
        let first_child = node.all_children().first().map(|c| c.tag.clone()).unwrap_or_default();
        let result = match node.tag.as_str() {
            "iq" => match (node.get_attr("type"), first_child.as_str()) {
                (Some("set"), "pair-device") => self.on_pair_device(&node).await,
                (_, "pair-success") => self.on_pair_success(&node).await,
                (Some("get"), "ping") if node.get_attr("xmlns") == Some("urn:xmpp:ping") => {
                    let pong = Node::new("iq")
                        .attr("to", node.get_attr("from").unwrap_or(S_WHATSAPP_NET))
                        .attr("id", node.get_attr("id").unwrap_or_default())
                        .attr("type", "result");
                    self.socket.send_node(&pong).await.map_err(Into::into)
                }
                _ => Ok(()),
            },
            "success" => self.on_success(&node).await,
            "stream:error" => {
                self.socket.close(socket::stream_error_reason(&node));
                Ok(())
            }
            "failure" => {
                let code = node.get_attr("reason").and_then(|r| r.parse().ok()).unwrap_or(500);
                self.socket.close(CloseReason::new(code, "Connection Failure"));
                Ok(())
            }
            "ib" => self.on_ib(&node, &first_child).await,
            "message" => self.on_message(&node).await,
            "receipt" => self.on_receipt(&node).await,
            "notification" => self.on_notification(&node).await,
            "call" => self.send_ack(&node, None).await,
            _ => Ok(()),
        };
        if let Err(error) = result {
            tracing::warn!("WhatsApp: handling a {} node failed: {error}", node.tag);
        }
    }

    async fn send_ack(&self, node: &Node, error: Option<u16>) -> ClientResult<()> {
        let me = self.me_id();
        self.socket.send_node(&ack_stanza(node, error, me.as_deref())).await?;
        Ok(())
    }

    // ---- pairing ----

    async fn on_pair_device(self: &Arc<Self>, stanza: &Node) -> ClientResult<()> {
        let reply = Node::new("iq")
            .attr("to", S_WHATSAPP_NET)
            .attr("type", "result")
            .attr("id", stanza.get_attr("id").unwrap_or_default());
        self.socket.send_node(&reply).await?;
        let refs: Vec<String> = stanza
            .child("pair-device")
            .map(|p| {
                p.children_by_tag("ref")
                    .filter_map(|r| r.content_string())
                    .collect()
            })
            .unwrap_or_default();
        let cancel = CancellationToken::new();
        {
            let mut state = self.state();
            if let Some(old) = state.qr_cancel.replace(cancel) {
                old.cancel();
            }
            state.qr_refs = refs;
        }
        // The QR timer (`qr_timer`, run by the driver) shows the refs one after the other.
        self.qr_wake.notify_one();
        Ok(())
    }

    /// The pairing QR timer: after each `pair-device`, shows its refs one after the other (60 s for the first,
    /// 20 s for each next one) and closes the connection with 408 when they ran out (`genPairQR` of Baileys).
    /// A newer `pair-device` or `pair-success` cancels the running round. Ends when the socket closes.
    async fn qr_timer(&self) {
        let first = self.config.qr_timeout.unwrap_or(Duration::from_secs(60));
        let later = self.config.qr_timeout.unwrap_or(Duration::from_secs(20));
        loop {
            tokio::select! {
                _ = self.socket.closed() => return,
                _ = self.qr_wake.notified() => {}
            }
            let Some(cancel) = self.state().qr_cancel.clone() else { continue };
            let mut wait = first;
            loop {
                if self.socket.is_closed() || cancel.is_cancelled() {
                    break;
                }
                let next = {
                    let mut state = self.state();
                    if state.qr_refs.is_empty() {
                        None
                    } else {
                        Some(state.qr_refs.remove(0))
                    }
                };
                let Some(reference) = next else {
                    self.socket
                        .close(CloseReason::new(reason::TIMED_OUT, "QR refs attempts ended"));
                    break;
                };
                self.state().qr_current = Some(reference);
                self.render_qr().await;
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    _ = self.socket.closed() => return,
                    _ = tokio::time::sleep(wait) => {}
                }
                wait = later;
            }
        }
    }

    /// Draws the code on screen again (CodeBot patch: the adv secret is read for each code).
    async fn render_qr(&self) {
        let Some(reference) = self.state().qr_current.clone() else { return };
        let creds = self.store.creds();
        let qr = qr_data(
            &reference,
            &creds.noise_key.public,
            &creds.signed_identity_key.public,
            &creds.adv_secret_key,
            &self.config.socket.payload.browser,
        );
        self.emit(ClientEvent::Qr(qr)).await;
    }

    async fn on_pair_success(&self, stanza: &Node) -> ClientResult<()> {
        self.update_server_time_offset(stanza);
        let creds = self.store.creds();
        let (reply, update) = match configure_successful_pairing(stanza, &creds) {
            Ok(done) => done,
            Err(error) => {
                self.socket.close(CloseReason::new(reason::BAD_SESSION, error.to_string()));
                return Ok(());
            }
        };
        self.store.update_creds(|c| {
            c.account = Some(update.account.clone());
            c.me = Some(update.me.clone());
            c.signal_identities.push(update.signal_identity.clone());
            c.platform = update.platform.clone();
        })?;
        if let Some(cancel) = self.state().qr_cancel.take() {
            cancel.cancel();
        }
        self.emit(ClientEvent::Paired).await;
        self.socket.send_node(&reply).await?;
        self.send_unified_session().await;
        Ok(())
    }

    /// `requestPairingCode`: asks the phone of `phone_number` (digits) to show a code prompt.
    pub async fn request_pairing_code(&self, phone_number: &str) -> ClientResult<String> {
        let code = new_pairing_code();
        let jid = jid_encode(phone_number, S_WHATSAPP_NET, None, None);
        self.store.update_creds(|c| {
            c.pairing_code = Some(code.clone());
            c.me = Some(crate::creds::Me {
                id: jid.clone(),
                name: Some("~".into()),
                ..Default::default()
            });
        })?;
        let creds = self.store.creds();
        let node = companion_hello_node(
            &self.socket.message_tag(),
            &jid,
            &code,
            &creds,
            &self.config.socket.payload.browser,
        );
        self.socket.send_node(&node).await?;
        Ok(code)
    }

    // ---- login ----

    fn update_server_time_offset(&self, node: &Node) {
        if let Some(t) = node.get_attr("t").and_then(|t| t.parse::<i64>().ok()).filter(|t| *t > 0) {
            self.state().server_time_offset_ms = t * 1000 - now_ms();
        }
    }

    async fn on_success(&self, node: &Node) -> ClientResult<()> {
        self.update_server_time_offset(node);
        self.upload_pre_keys_if_required().await;
        let passive = Node::new("iq")
            .attr("to", S_WHATSAPP_NET)
            .attr("xmlns", "passive")
            .attr("type", "set")
            .children(vec![Node::new("active")]);
        if let Err(error) = self.socket.query(passive).await {
            tracing::warn!("WhatsApp: the passive iq failed: {error}");
        } else if let Err(error) = self.digest_key_bundle().await {
            tracing::warn!("WhatsApp: the key bundle digest failed: {error}");
        }
        let lid = node.get_attr("lid").map(str::to_string);
        self.store.update_creds(|c| {
            if let Some(me) = c.me.as_mut() {
                me.lid = lid.clone();
            }
        })?;
        if let Some(cancel) = self.state().qr_cancel.take() {
            cancel.cancel();
        }
        self.emit(ClientEvent::Open).await;
        self.send_unified_session().await;
        if let (Some(lid), Some(pn)) = (lid, self.me_id()) {
            let result = (|| -> ClientResult<()> {
                self.repo.store_lid_pn_mappings(&[LidMapping {
                    lid: lid.clone(),
                    pn: pn.clone(),
                }])?;
                if let Some(decoded) = jid_decode(&pn) {
                    self.store.set_keys(vec![(
                        "device-list".into(),
                        decoded.user.clone(),
                        Some(Value::Array(vec![Value::String(decoded.device_or_zero().to_string())])),
                    )])?;
                }
                self.repo.migrate_session(&pn, &lid)?;
                Ok(())
            })();
            if let Err(error) = result {
                tracing::warn!("WhatsApp: the own LID session was not made: {error}");
            }
        }
        // `executeInitQueries` (the props, for the privacy token switch) and the presence.
        if let Err(error) = self.fetch_props().await {
            tracing::debug!("WhatsApp: fetching props failed: {error}");
        }
        let available = self.send_active_receipts.load(std::sync::atomic::Ordering::Relaxed);
        if let Err(error) = self.send_presence(if available { "available" } else { "unavailable" }).await {
            tracing::debug!("WhatsApp: the presence update failed: {error}");
        }
        Ok(())
    }

    async fn fetch_props(&self) -> ClientResult<()> {
        let hash = self.store.creds().extra.get("lastPropHash").and_then(|v| v.as_str().map(str::to_string));
        let mut props = Node::new("props").attr("protocol", "1");
        if let Some(hash) = hash {
            props = props.attr("hash", hash);
        }
        let result = self
            .socket
            .query(
                Node::new("iq")
                    .attr("to", S_WHATSAPP_NET)
                    .attr("xmlns", "abt")
                    .attr("type", "get")
                    .children(vec![props]),
            )
            .await?;
        let Some(props) = result.child("props") else { return Ok(()) };
        if let Some(hash) = props.get_attr("hash") {
            let hash = hash.to_string();
            self.store.update_creds(|c| {
                c.extra.insert("lastPropHash".into(), Value::String(hash));
            })?;
        }
        let mut values = HashMap::new();
        for prop in props.children_by_tag("prop") {
            if let (Some(name), Some(value)) = (prop.get_attr("name").or(prop.get_attr("config_code")), prop.get_attr("value").or(prop.get_attr("config_value"))) {
                values.insert(name.to_string(), value.to_string());
            }
        }
        let flag = |a: &str, b: &str| values.get(a).or(values.get(b)).map(|v| v == "true" || v == "1");
        let mut state = self.state();
        if let Some(on) = flag("10518", "privacy_token_sending_on_all_1_on_1_messages") {
            state.privacy_token_on_1to1 = on;
        }
        if let Some(on) = flag("14303", "lid_trusted_token_issue_to_lid") {
            state.lid_trusted_token_issue_to_lid = on;
        }
        Ok(())
    }

    /// `sendPresenceUpdate` for `available` and `unavailable` (skipped without a push name, as in Baileys).
    pub async fn send_presence(&self, kind: &str) -> ClientResult<()> {
        let Some(name) = self.store.creds().me.and_then(|m| m.name) else {
            return Ok(());
        };
        self.send_active_receipts
            .store(kind == "available", std::sync::atomic::Ordering::Relaxed);
        if kind == "available" {
            self.send_unified_session().await;
        }
        let node = Node::new("presence")
            .attr("name", name.replace('@', ""))
            .attr("type", kind);
        self.socket.send_node(&node).await?;
        Ok(())
    }

    /// `sendPresenceUpdate` for a chat state (`composing`, `recording`, `paused`).
    pub async fn send_chat_state(&self, kind: &str, to: &str) -> ClientResult<()> {
        let creds = self.store.creds();
        let me = creds.me.ok_or_else(|| ClientError::other("not linked"))?;
        let from = if jid_decode(to).is_some_and(|d| d.server == "lid") {
            me.lid.unwrap_or_default()
        } else {
            me.id
        };
        let child = if kind == "recording" {
            Node::new("composing").attr("media", "audio")
        } else {
            Node::new(kind)
        };
        let node = Node::new("chatstate").attr("from", from).attr("to", to).children(vec![child]);
        self.socket.send_node(&node).await?;
        Ok(())
    }

    /// `sendUnifiedSession`.
    async fn send_unified_session(&self) {
        const DAY: i64 = 24 * 60 * 60 * 1000;
        let offset = self.state().server_time_offset_ms;
        let id = (now_ms() + offset + 3 * DAY).rem_euclid(7 * DAY);
        let node = Node::new("ib").children(vec![Node::new("unified_session").attr("id", id.to_string())]);
        if let Err(error) = self.socket.send_node(&node).await {
            tracing::debug!("WhatsApp: unified_session failed: {error}");
        }
    }

    async fn on_ib(&self, node: &Node, first_child: &str) -> ClientResult<()> {
        match first_child {
            "downgrade_webclient" => {
                self.socket.close(CloseReason::new(
                    reason::MULTIDEVICE_MISMATCH,
                    "Multi-device beta not joined",
                ));
            }
            "offline_preview" => {
                let batch = Node::new("ib").children(vec![Node::new("offline_batch").attr("count", "100")]);
                self.socket.send_node(&batch).await?;
            }
            "edge_routing" => {
                let routing = node
                    .child("edge_routing")
                    .and_then(|e| e.child("routing_info"))
                    .and_then(|r| match &r.content {
                        Content::Bytes(bytes) => Some(bytes.clone()),
                        Content::Text(text) => Some(text.as_bytes().to_vec()),
                        _ => None,
                    });
                if let Some(routing) = routing {
                    self.store.update_creds(|c| c.routing_info = Some(routing))?;
                }
            }
            "offline" => {
                let count = node
                    .child("offline")
                    .and_then(|o| o.get_attr("count"))
                    .and_then(|c| c.parse().ok())
                    .unwrap_or(0);
                self.emit(ClientEvent::PendingNotificationsDone { count }).await;
            }
            "dirty" => {
                let dirty = node.child("dirty").expect("first child");
                if dirty.get_attr("type") == Some("account_sync") {
                    if let Some(timestamp) = dirty.get_attr("timestamp") {
                        let last = self.store.creds().extra.get("lastAccountSyncTimestamp").cloned();
                        if let Some(last) = last.filter(|v| !v.is_null()) {
                            let from = match &last {
                                Value::String(s) => s.clone(),
                                other => other.to_string(),
                            };
                            self.clean_dirty_bits("account_sync", Some(&from)).await?;
                        }
                        let value: Value = timestamp.parse::<i64>().map(Value::from).unwrap_or(Value::Null);
                        self.store.update_creds(|c| {
                            c.extra.insert("lastAccountSyncTimestamp".into(), value);
                        })?;
                    }
                } else if dirty.get_attr("type") == Some("groups") {
                    self.clean_dirty_bits("groups", None).await?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    async fn clean_dirty_bits(&self, kind: &str, from: Option<&str>) -> ClientResult<()> {
        let mut clean = Node::new("clean").attr("type", kind);
        if let Some(from) = from {
            clean = clean.attr("timestamp", from);
        }
        let node = Node::new("iq")
            .attr("to", S_WHATSAPP_NET)
            .attr("type", "set")
            .attr("xmlns", "urn:xmpp:whatsapp:dirty")
            .attr("id", self.socket.message_tag())
            .children(vec![clean]);
        self.socket.send_node(&node).await?;
        Ok(())
    }

    // ---- prekeys ----

    async fn digest_key_bundle(&self) -> ClientResult<()> {
        let result = self
            .socket
            .query(
                Node::new("iq")
                    .attr("to", S_WHATSAPP_NET)
                    .attr("type", "get")
                    .attr("xmlns", "encrypt")
                    .children(vec![Node::new("digest")]),
            )
            .await?;
        if result.child("digest").is_none() {
            self.upload_pre_keys(MIN_PREKEY_COUNT).await?;
            return Err(ClientError::other("encrypt/get digest returned no digest node"));
        }
        Ok(())
    }

    async fn available_pre_keys_on_server(&self) -> ClientResult<u32> {
        let result = self
            .socket
            .query(
                Node::new("iq")
                    .attr("id", self.socket.message_tag())
                    .attr("xmlns", "encrypt")
                    .attr("type", "get")
                    .attr("to", S_WHATSAPP_NET)
                    .children(vec![Node::new("count")]),
            )
            .await?;
        result
            .child("count")
            .and_then(|c| c.get_attr("value"))
            .and_then(|v| v.parse().ok())
            .ok_or_else(|| ClientError::other("no prekey count"))
    }

    /// `uploadPreKeys` (three retries with backoff, 30 s in all).
    pub async fn upload_pre_keys(&self, count: u32) -> ClientResult<()> {
        {
            let mut state = self.state();
            if state.pre_key_upload_running {
                return Ok(());
            }
            state.pre_key_upload_running = true;
        }
        let work = async {
            let mut retry = 0u32;
            loop {
                let keys = self.repo.next_pre_keys(count)?;
                let creds = self.store.creds();
                let node = Node::new("iq")
                    .attr("xmlns", "encrypt")
                    .attr("type", "set")
                    .attr("to", S_WHATSAPP_NET)
                    .children(vec![
                        Node::new("registration").bytes(encode_big_endian(creds.registration_id, 4)),
                        Node::new("type").bytes(vec![5u8]),
                        Node::new("identity").bytes(creds.signed_identity_key.public.to_vec()),
                        Node::new("list").children(keys.iter().map(|(id, pair)| pre_key_node(pair, *id)).collect()),
                        signed_pre_key_node(&creds.signed_pre_key),
                    ]);
                match self.socket.query(node).await {
                    Ok(_) => return Ok(()),
                    Err(error) if retry < 3 => {
                        tracing::warn!("WhatsApp: uploading prekeys failed: {error}");
                        tokio::time::sleep(Duration::from_millis((1000u64 << retry).min(10_000))).await;
                        retry += 1;
                    }
                    Err(error) => return Err(ClientError::from(error)),
                }
            }
        };
        let result = tokio::time::timeout(UPLOAD_TIMEOUT, work)
            .await
            .unwrap_or_else(|_| Err(ClientError::other("Pre-key upload timeout")));
        self.state().pre_key_upload_running = false;
        result
    }

    async fn upload_pre_keys_if_required(&self) {
        let result = async {
            let on_server = self.available_pre_keys_on_server().await?;
            let count = if on_server == 0 { INITIAL_PREKEY_COUNT } else { MIN_PREKEY_COUNT };
            let (exists, current) = self.repo.current_pre_key_exists()?;
            if on_server <= count || (!exists && current > 0) {
                self.upload_pre_keys(count).await?;
            }
            Ok::<_, ClientError>(())
        }
        .await;
        if let Err(error) = result {
            tracing::warn!("WhatsApp: checking prekeys failed: {error}");
        }
    }

    // ---- receiving ----

    async fn on_message(self: &Arc<Self>, node: &Node) -> ClientResult<()> {
        if node.child("enc").and_then(|e| e.get_attr("type")) == Some("msmsg") {
            return self.send_ack(node, Some(NACK_MISSING_MESSAGE_SECRET)).await;
        }
        let mut acked = false;
        let result = self.handle_message(node, &mut acked).await;
        if result.is_err() && !acked {
            let _ = self.send_ack(node, Some(NACK_UNHANDLED_ERROR)).await;
        }
        result
    }

    /// The JID whose session decrypts a message from `sender` (`getDecryptionJid`).
    fn decryption_jid(&self, sender: &str) -> ClientResult<String> {
        if is_lid_user(sender) || is_hosted_lid_user(sender) {
            return Ok(sender.to_string());
        }
        Ok(self.repo.lid_for_pn(sender)?.unwrap_or_else(|| sender.to_string()))
    }

    async fn handle_message(self: &Arc<Self>, node: &Node, acked: &mut bool) -> ClientResult<()> {
        let creds = self.store.creds();
        let me_id = creds.me.as_ref().map(|m| m.id.clone()).unwrap_or_default();
        let me_lid = creds.me.as_ref().and_then(|m| m.lid.clone()).unwrap_or_default();
        let (mut msg, author, sender) = decode_message_node(node, &me_id, &me_lid)?;
        // New LID mappings from the envelope.
        if let Some(alt) = msg.key.participant_alt.clone().or(msg.key.remote_jid_alt.clone()) {
            let primary = msg.key.participant.clone().unwrap_or_else(|| msg.key.remote_jid.clone());
            if jid_decode(&alt).is_some_and(|d| d.server == "lid") {
                if self.repo.pn_for_lid(&alt)?.is_none() {
                    self.repo.store_lid_pn_mappings(&[LidMapping { lid: alt.clone(), pn: primary.clone() }])?;
                    self.repo.migrate_session(&primary, &alt)?;
                }
            } else {
                self.repo.store_lid_pn_mappings(&[LidMapping { lid: primary.clone(), pn: alt.clone() }])?;
                self.repo.migrate_session(&alt, &primary)?;
            }
        }
        self.decrypt_into(node, &mut msg, &author, &sender)?;

        let unreadable = msg.is_ciphertext_stub() && msg.category.as_deref() != Some("peer");
        if !unreadable {
            *acked = true;
            self.emit(ClientEvent::Message(Box::new(msg.clone()))).await;
        }
        if unreadable {
            let reason = msg.stub_parameters.first().cloned().unwrap_or_default();
            if reason == MISSING_KEYS_ERROR_TEXT {
                *acked = true;
                return self.send_ack(node, Some(NACK_PARSING_ERROR)).await;
            }
            if reason == NO_MESSAGE_FOUND_ERROR_TEXT {
                // Placeholder resend requests to the phone are not made (see the status file).
                *acked = true;
                self.send_ack(node, None).await?;
            } else {
                if is_jid_status_broadcast(&msg.key.remote_jid)
                    && unix_seconds().saturating_sub(msg.timestamp) > STATUS_EXPIRY_SECONDS
                {
                    *acked = true;
                    return self.send_ack(node, None).await;
                }
                if !self.socket.is_closed() {
                    let force_keys = node.child("enc").is_none();
                    if let Err(error) = self.send_retry_request(node, force_keys).await {
                        tracing::warn!("WhatsApp: the retry request failed: {error}");
                    }
                    tokio::time::sleep(RETRY_REQUEST_DELAY).await;
                }
                *acked = true;
                self.send_ack(node, Some(NACK_UNHANDLED_ERROR)).await?;
            }
        } else if !is_jid_newsletter(&msg.key.remote_jid) {
            let mut kind: Option<&str> = None;
            let mut participant = msg.key.participant.clone();
            if msg.category.as_deref() == Some("peer") {
                kind = Some("peer_msg");
            } else if msg.key.from_me {
                kind = Some("sender");
                if is_lid_user(&msg.key.remote_jid) || msg.key.remote_jid_alt.as_deref().is_some_and(is_lid_user) {
                    participant = Some(author.clone());
                }
            } else if !self.send_active_receipts.load(std::sync::atomic::Ordering::Relaxed) {
                kind = Some("inactive");
            }
            self.send_receipt(&msg.key.remote_jid, participant.as_deref(), &[msg.key.id.clone()], kind)
                .await?;
            let history = msg
                .message
                .as_ref()
                .and_then(|m| m.protocol_message.as_ref())
                .and_then(|p| p.history_sync_notification.as_ref())
                .is_some();
            if history {
                let jid = jid_normalized_user(&msg.key.remote_jid);
                self.send_receipt(&jid, None, &[msg.key.id.clone()], Some("hist_sync")).await?;
            }
        } else {
            self.send_ack(node, None).await?;
        }
        if unreadable {
            self.emit(ClientEvent::Message(Box::new(msg))).await;
        }
        Ok(())
    }

    /// The `decrypt()` of `decryptMessageNode`.
    fn decrypt_into(&self, stanza: &Node, msg: &mut WaMessage, author: &str, sender: &str) -> ClientResult<()> {
        let mut decryptables = 0;
        let mut view_once = false;
        for child in stanza.all_children() {
            if child.tag == "verified_name"
                && let Some(bytes) = child.content_bytes()
                    && let Ok(cert) = proto::VerifiedNameCertificate::decode(bytes)
                        && let Ok(details) = proto::verified_name_certificate::Details::decode(
                            cert.details.as_deref().unwrap_or_default(),
                        ) {
                            msg.verified_biz_name = details.verified_name;
                        }
            if child.tag == "unavailable" && child.get_attr("type") == Some("view_once") {
                view_once = true;
            }
            if child.tag != "enc" && child.tag != "plaintext" {
                continue;
            }
            let Content::Bytes(content) = &child.content else { continue };
            decryptables += 1;
            let decryption_jid = self.decryption_jid(author)?;
            if child.tag != "plaintext" {
                // `storeMappingFromEnvelope`.
                let (_, sender_alt, _) = addressing_context(stanza);
                if let Some(alt) = sender_alt
                    && is_lid_user(&alt) && is_pn_user(author) && decryption_jid == author
                        && let Err(error) = self
                            .repo
                            .store_lid_pn_mappings(&[LidMapping { lid: alt.clone(), pn: author.to_string() }])
                            .and_then(|_| self.repo.migrate_session(author, &alt).map(|_| ()))
                        {
                            tracing::warn!("WhatsApp: storing a LID mapping failed: {error}");
                        }
            }
            let kind = if child.tag == "plaintext" {
                "plaintext"
            } else {
                child.get_attr("type").unwrap_or_default()
            };
            let decrypted: Result<proto::Message, String> = (|| {
                let buffer = match kind {
                    "skmsg" => self
                        .repo
                        .decrypt_group_message(sender, author, content)
                        .map_err(|e| e.to_string())?,
                    "pkmsg" | "msg" => self
                        .repo
                        .decrypt_message(&decryption_jid, kind, content)
                        .map_err(|e| e.to_string())?,
                    "plaintext" => content.clone(),
                    other => return Err(format!("Unknown e2e type: {other}")),
                };
                let bytes = if kind == "plaintext" {
                    buffer.as_slice()
                } else {
                    unpad_random_max16(&buffer)?
                };
                let message = proto::Message::decode(bytes).map_err(|e| e.to_string())?;
                Ok(match message.device_sent_message.as_ref().and_then(|d| d.message.as_deref()) {
                    Some(inner) => inner.clone(),
                    None => message,
                })
            })();
            match decrypted {
                Ok(message) => {
                    if let Some(skdm) = &message.sender_key_distribution_message
                        && let Err(error) = self.repo.process_sender_key_distribution(
                            skdm.group_id.as_deref(),
                            skdm.axolotl_sender_key_distribution_message.as_deref(),
                            author,
                        ) {
                            tracing::warn!("WhatsApp: a sender key distribution failed: {error}");
                        }
                    match msg.message.as_mut() {
                        // `Object.assign`: a later part fills in what the first left out.
                        Some(existing) => {
                            let _ = existing.merge(message.encode_to_vec().as_slice());
                        }
                        None => msg.message = Some(message),
                    }
                }
                Err(error) => {
                    tracing::warn!("WhatsApp: a message did not decrypt ({kind}): {error}");
                    msg.stub_type = Some(STUB_CIPHERTEXT);
                    msg.stub_parameters = vec![error];
                }
            }
        }
        if decryptables == 0 && !view_once {
            msg.stub_type = Some(STUB_CIPHERTEXT);
            msg.stub_parameters = vec![NO_MESSAGE_FOUND_ERROR_TEXT.into()];
        }
        Ok(())
    }

    /// `sendRetryRequest`: asks the sender to encrypt again; from the second try on with a fresh prekey.
    async fn send_retry_request(&self, node: &Node, force_keys: bool) -> ClientResult<()> {
        let creds = self.store.creds();
        let me_id = creds.me.as_ref().map(|m| m.id.clone()).unwrap_or_default();
        let me_lid = creds.me.as_ref().and_then(|m| m.lid.clone()).unwrap_or_default();
        let (msg, _, _) = decode_message_node(node, &me_id, &me_lid)?;
        let key = format!("{}:{}", msg.key.id, msg.key.participant.clone().unwrap_or_default());
        let count = {
            let mut state = self.state();
            let count = state.retry_requests.entry(key.clone()).or_insert(0);
            if *count >= MAX_MSG_RETRY_COUNT {
                state.retry_requests.remove(&key);
                return Ok(());
            }
            *count += 1;
            *count
        };
        let mut receipt = Node::new("receipt")
            .attr("id", msg.key.id.clone())
            .attr("type", "retry")
            .attr("to", node.get_attr("from").unwrap_or_default());
        if let Some(recipient) = node.get_attr("recipient") {
            receipt = receipt.attr("recipient", recipient);
        }
        if let Some(participant) = node.get_attr("participant") {
            receipt = receipt.attr("participant", participant);
        }
        let mut content = vec![
            Node::new("retry")
                .attr("count", count.to_string())
                .attr("id", node.get_attr("id").unwrap_or_default())
                .attr("t", node.get_attr("t").unwrap_or_default())
                .attr("v", "1")
                .attr("error", "0"),
            Node::new("registration").bytes(encode_big_endian(creds.registration_id, 4)),
        ];
        if count > 1 || force_keys {
            let keys = self.repo.next_pre_keys(1)?;
            if let Some((id, pair)) = keys.first() {
                let identity = creds
                    .account
                    .as_ref()
                    .map(|a| crate::pairing::encode_signed_device_identity(&a.to_proto(), true))
                    .unwrap_or_default();
                content.push(Node::new("keys").children(vec![
                    Node::new("type").bytes(vec![5u8]),
                    Node::new("identity").bytes(creds.signed_identity_key.public.to_vec()),
                    pre_key_node(pair, *id),
                    signed_pre_key_node(&creds.signed_pre_key),
                    Node::new("device-identity").bytes(identity),
                ]));
            }
        }
        receipt = receipt.children(content);
        self.socket.send_node(&receipt).await?;
        Ok(())
    }

    /// `sendReceipt`.
    pub async fn send_receipt(
        &self,
        jid: &str,
        participant: Option<&str>,
        ids: &[String],
        kind: Option<&str>,
    ) -> ClientResult<()> {
        let Some(first) = ids.first() else {
            return Err(ClientError::other("missing ids in receipt"));
        };
        let mut node = Node::new("receipt").attr("id", first.clone());
        if matches!(kind, Some("read") | Some("read-self")) {
            node = node.attr("t", unix_seconds().to_string());
        }
        if kind == Some("sender") && (is_pn_user(jid) || is_lid_user(jid)) {
            node = node.attr("recipient", jid).attr("to", participant.unwrap_or_default());
        } else {
            node = node.attr("to", jid);
            if let Some(participant) = participant {
                node = node.attr("participant", participant);
            }
        }
        if let Some(kind) = kind {
            node = node.attr("type", kind);
        }
        if ids.len() > 1 {
            node = node.children(vec![Node::new("list").children(
                ids[1..].iter().map(|id| Node::new("item").attr("id", id.clone())).collect(),
            )]);
        }
        self.socket.send_node(&node).await?;
        Ok(())
    }

    /// Read receipts for messages of one chat (`readMessages`; CodeBot sends `read`).
    pub async fn read_messages(&self, jid: &str, participant: Option<&str>, ids: &[String]) -> ClientResult<()> {
        self.send_receipt(jid, participant, ids, Some("read")).await
    }

    async fn on_receipt(&self, node: &Node) -> ClientResult<()> {
        let result = self.handle_receipt(node).await;
        let ack = self.send_ack(node, None).await;
        result.and(ack)
    }

    async fn handle_receipt(&self, node: &Node) -> ClientResult<()> {
        let creds = self.store.creds();
        let from = node.get_attr("from").unwrap_or_default().to_string();
        let is_lid = from.contains("lid");
        let me = creds.me.as_ref();
        let own = if is_lid { me.and_then(|m| m.lid.clone()) } else { me.map(|m| m.id.clone()) };
        let participant = node.get_attr("participant").map(str::to_string);
        let is_node_from_me = own
            .as_deref()
            .is_some_and(|own| are_jids_same_user(participant.as_deref().unwrap_or(&from), own));
        let recipient = node.get_attr("recipient").map(str::to_string);
        let remote_jid = if !is_node_from_me || is_jid_group(&from) {
            from.clone()
        } else {
            recipient.clone().unwrap_or_default()
        };
        let kind = node.get_attr("type").map(str::to_string);
        let from_me = recipient.is_none()
            || (matches!(kind.as_deref(), Some("retry") | Some("sender")) && is_node_from_me);
        let mut ids = vec![node.get_attr("id").unwrap_or_default().to_string()];
        if let Some(list) = node.all_children().first() {
            ids.extend(list.children_by_tag("item").filter_map(|i| i.get_attr("id").map(str::to_string)));
        }
        // `getStatusFromReceiptType`: only the types that have a status are reported.
        // Every status there is (server ack and later) passes the `status >= SERVER_ACK` check.
        let reported = matches!(kind.as_deref(), None | Some("sender") | Some("played") | Some("read") | Some("read-self"));
        if reported {
            self.emit(ClientEvent::Receipt(Receipt {
                remote_jid: remote_jid.clone(),
                participant: participant.clone(),
                ids: ids.clone(),
                kind: kind.clone(),
                timestamp: node.get_attr("t").and_then(|t| t.parse().ok()),
            }))
            .await;
        }
        if kind.as_deref() == Some("retry") {
            let key_participant = participant.clone().unwrap_or_else(|| from.clone());
            let id = ids[0].clone();
            let counter = format!("{id}:{key_participant}");
            let allowed = self.state().resend_counts.get(&counter).copied().unwrap_or(0) < MAX_MSG_RETRY_COUNT;
            if allowed && from_me
                && let Some(retry) = node.child("retry").cloned()
                    && let Err(error) = self.send_messages_again(&remote_jid, &key_participant, &ids, &retry, node).await {
                        tracing::warn!("WhatsApp: resending a message failed: {error}");
                    }
        }
        Ok(())
    }

    /// `sendMessagesAgain`: answers a retry receipt for messages this account sent.
    async fn send_messages_again(
        &self,
        remote_jid: &str,
        participant: &str,
        ids: &[String],
        retry: &Node,
        receipt: &Node,
    ) -> ClientResult<()> {
        let retry_count: u32 = retry.get_attr("count").and_then(|c| c.parse().ok()).unwrap_or(1);
        let send_to_all = jid_decode(participant).map(|d| d.device_or_zero()).unwrap_or(0) == 0;
        let address = self.repo.jid_to_signal_address(participant)?;
        let mut injected = false;
        if let Some(bundle) = bundle_from_retry_receipt(receipt) {
            match self.repo.inject_e2e_session(participant, &bundle) {
                Ok(()) => injected = true,
                Err(error) => tracing::warn!("WhatsApp: the retry bundle was not usable: {error}"),
            }
        }
        if !injected {
            if let Some(received) = receipt.child_uint("registration", 4) {
                let stored = self
                    .repo
                    .store()
                    .get_key("session", &self.repo.session_address(participant)?)?
                    .and_then(|v| buffer_from_json(&v))
                    .and_then(|b| crate::signal::session_record::SessionRecord::deserialize(&b).ok())
                    .and_then(|r| r.states.first().map(|s| s.remote_registration_id));
                if let Some(stored) = stored.filter(|s| *s != 0 && *s as u64 != received) {
                    let _ = stored;
                    self.store.set_keys(vec![("session".into(), address.clone(), None)])?;
                }
            }
            self.assert_sessions(&[participant.to_string()], true).await?;
        }
        if is_jid_group(remote_jid) {
            self.store.set_keys(vec![("sender-key-memory".into(), remote_jid.to_string(), None)])?;
        }
        for id in ids {
            let Some(bytes) = self.store.get_outbound(id)? else { continue };
            let Ok(message) = proto::Message::decode(bytes.as_slice()) else { continue };
            let counter = format!("{id}:{participant}");
            {
                let mut state = self.state();
                let count = state.resend_counts.entry(counter).or_insert(0);
                if *count >= MAX_MSG_RETRY_COUNT {
                    continue;
                }
                *count += 1;
            }
            let options = RelayOptions {
                message_id: Some(id.clone()),
                participant: (!send_to_all).then(|| (participant.to_string(), retry_count)),
                use_user_devices_cache: !send_to_all,
                ..Default::default()
            };
            self.relay_message(remote_jid, &message, options).await?;
        }
        Ok(())
    }

    async fn on_notification(self: &Arc<Self>, node: &Node) -> ClientResult<()> {
        let result = self.handle_notification(node).await;
        let ack = self.send_ack(node, None).await;
        result.and(ack)
    }

    async fn handle_notification(self: &Arc<Self>, node: &Node) -> ClientResult<()> {
        match node.get_attr("type") {
            Some("encrypt") => {
                if node.get_attr("from") == Some(S_WHATSAPP_NET) {
                    let stanza_id = node.get_attr("id").map(str::to_string);
                    if let Some(id) = &stanza_id
                        && self.state().in_flight_pre_key_low.contains(id) {
                            return Ok(());
                        }
                    let count: u32 = node
                        .child("count")
                        .and_then(|c| c.get_attr("value"))
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(u32::MAX);
                    if count < MIN_PREKEY_COUNT {
                        if let Some(id) = &stanza_id {
                            self.state().in_flight_pre_key_low.insert(id.clone());
                        }
                        let result = self.upload_pre_keys(MIN_PREKEY_COUNT).await;
                        if let Some(id) = &stanza_id {
                            self.state().in_flight_pre_key_low.remove(id);
                        }
                        result?;
                    }
                } else if node.child("identity").is_some() {
                    // `handleIdentityChange`: the contact's identity changed; a new session is made on
                    // the next send.
                    let from = node.get_attr("from").unwrap_or_default().to_string();
                    let me = self.me_id().unwrap_or_default();
                    let me_lid = self.me_lid().unwrap_or_default();
                    if !are_jids_same_user(&from, &me) && !are_jids_same_user(&from, &me_lid)
                        && self.repo.validate_session(&from)?.exists {
                            self.assert_sessions(&[from], true).await?;
                        }
                }
            }
            Some("devices") => {
                // The device list of a user changed: forget the cached list.
                if let Some(from) = node.get_attr("from")
                    && let Some(user) = jid_decode(from).map(|d| d.user) {
                        self.state().devices.remove(&user);
                    }
            }
            Some("link_code_companion_reg") => {
                let creds = self.store.creds();
                let (request, adv_secret) = companion_finish(node, &creds, &self.socket.message_tag())
                    .map_err(|e| ClientError::other(e.to_string()))?;
                self.store.update_creds(|c| c.adv_secret_key = adv_secret)?;
                self.socket.query(request).await?;
                self.store.update_creds(|c| c.registered = true)?;
            }
            Some("companion_reg_refresh") => {
                // CodeBot patch: a new adv secret, and the same code drawn again.
                if self.me_id().is_none()
                    && (node.child("companion_reg_refresh").is_some() || node.child("pair-device-rotate-qr").is_some())
                {
                    let secret = new_adv_secret();
                    self.store.update_creds(|c| c.adv_secret_key = secret)?;
                    self.render_qr().await;
                }
            }
            Some("mediaretry") => {
                let retry = crate::media::decode_media_retry(node);
                if let Some(waiter) = self.state().media_retries.remove(&retry.id) {
                    let _ = waiter.send(retry);
                }
            }
            Some("privacy_token") => {
                let from = jid_normalized_user(node.get_attr("from").unwrap_or_default());
                let sender_lid = node
                    .get_attr("sender_lid")
                    .map(jid_normalized_user)
                    .filter(|l| is_lid_user(l));
                let storage = match sender_lid {
                    Some(lid) => lid,
                    None => self.tc_token_jid(&from)?,
                };
                self.store_tc_tokens(node, &storage)?;
            }
            _ => {}
        }
        Ok(())
    }

    // ---- privacy tokens ----

    fn tc_token_jid(&self, jid: &str) -> ClientResult<String> {
        if is_lid_user(jid) {
            return Ok(jid.to_string());
        }
        Ok(self.repo.lid_for_pn(jid)?.unwrap_or_else(|| jid.to_string()))
    }

    /// `storeTcTokensFromIqResult`.
    fn store_tc_tokens(&self, result: &Node, fallback_jid: &str) -> ClientResult<()> {
        let Some(tokens) = result.child("tokens") else { return Ok(()) };
        for token in tokens.children_by_tag("token") {
            if token.get_attr("type") != Some("trusted_contact") {
                continue;
            }
            let Content::Bytes(bytes) = &token.content else { continue };
            let raw = jid_normalized_user(if fallback_jid.is_empty() {
                token.get_attr("jid").unwrap_or_default()
            } else {
                fallback_jid
            });
            let user = raw.split('@').next().unwrap_or_default();
            let regular = !user.is_empty()
                && user != "0"
                && !is_jid_meta_ai(&raw)
                && (is_pn_user(&raw) || is_lid_user(&raw) || is_hosted_pn_user(&raw) || is_hosted_lid_user(&raw));
            if !regular {
                continue;
            }
            let storage = self.tc_token_jid(&raw)?;
            let existing = self.store.get_key("tctoken", &storage)?;
            let existing_ts = json_number(existing.as_ref().and_then(|e| e.get("timestamp"))).unwrap_or(0);
            let incoming_ts: i64 = token.get_attr("t").and_then(|t| t.parse().ok()).unwrap_or(0);
            if incoming_ts == 0 || (existing_ts > 0 && existing_ts > incoming_ts) {
                continue;
            }
            let mut entry = existing
                .and_then(|e| e.as_object().cloned())
                .unwrap_or_default();
            entry.insert("token".into(), crate::creds::buffer_json(bytes));
            entry.insert("timestamp".into(), Value::String(token.get_attr("t").unwrap_or_default().into()));
            self.store.set_keys(vec![("tctoken".into(), storage, Some(Value::Object(entry)))])?;
        }
        Ok(())
    }

    // ---- queries ----

    /// `executeUSyncQuery` for the device list (and LID) of users.
    async fn usync_devices(&self, jids: &[String]) -> ClientResult<Node> {
        let users = jids
            .iter()
            .map(|jid| Node::new("user").attr("jid", jid.clone()).children(vec![]))
            .collect();
        let iq = Node::new("iq")
            .attr("to", S_WHATSAPP_NET)
            .attr("type", "get")
            .attr("xmlns", "usync")
            .children(vec![Node::new("usync")
                .attr("context", "message")
                .attr("mode", "query")
                .attr("sid", self.socket.message_tag())
                .attr("last", "true")
                .attr("index", "0")
                .children(vec![
                    Node::new("query").children(vec![Node::new("devices").attr("version", "2"), Node::new("lid")]),
                    Node::new("list").children(users),
                ])]);
        Ok(self.socket.query(iq).await?)
    }

    /// `onWhatsApp`: which phone numbers have an account. Returns the JIDs that exist.
    pub async fn on_whatsapp(&self, numbers: &[String]) -> ClientResult<Vec<String>> {
        let users: Vec<Node> = numbers
            .iter()
            .filter(|n| !is_lid_user(n))
            .map(|n| {
                let number = n.replace('+', "");
                let number = number.split('@').next().unwrap_or_default().split(':').next().unwrap_or_default();
                Node::new("user").children(vec![Node::new("contact").text(format!("+{number}"))])
            })
            .collect();
        if users.is_empty() {
            return Ok(Vec::new());
        }
        let iq = Node::new("iq")
            .attr("to", S_WHATSAPP_NET)
            .attr("type", "get")
            .attr("xmlns", "usync")
            .children(vec![Node::new("usync")
                .attr("context", "interactive")
                .attr("mode", "query")
                .attr("sid", self.socket.message_tag())
                .attr("last", "true")
                .attr("index", "0")
                .children(vec![
                    Node::new("query").children(vec![Node::new("contact")]),
                    Node::new("list").children(users),
                ])]);
        let result = self.socket.query(iq).await?;
        if result.get_attr("type") != Some("result") {
            return Ok(Vec::new());
        }
        let mut found = Vec::new();
        if let Some(list) = result.child("usync").and_then(|u| u.child("list")) {
            for user in list.children_by_tag("user") {
                let Some(jid) = user.get_attr("jid") else { continue };
                if let Some(contact) = user.child("contact") {
                    if let Some((code, text)) = crate::binary::node_error(contact) {
                        return Err(ClientError::other(format!("usync contact error {code:?}: {text}")));
                    }
                    if contact.get_attr("type") == Some("in") {
                        found.push(jid.to_string());
                    }
                }
            }
        }
        Ok(found)
    }

    /// `pnFromLIDUSync` and `getLIDForPN` with the server fallback: the LID of a phone-number JID.
    pub async fn lid_for_pn(&self, pn: &str) -> ClientResult<Option<String>> {
        if let Some(found) = self.repo.lid_for_pn(pn)? {
            return Ok(Some(found));
        }
        if !is_pn_user(pn) && !is_hosted_pn_user(pn) {
            return Ok(None);
        }
        let decoded = jid_decode(pn).ok_or_else(|| ClientError::other("bad jid"))?;
        let normalized = format!("{}@s.whatsapp.net", decoded.user);
        let iq = Node::new("iq")
            .attr("to", S_WHATSAPP_NET)
            .attr("type", "get")
            .attr("xmlns", "usync")
            .children(vec![Node::new("usync")
                .attr("context", "background")
                .attr("mode", "query")
                .attr("sid", self.socket.message_tag())
                .attr("last", "true")
                .attr("index", "0")
                .children(vec![
                    Node::new("query").children(vec![Node::new("lid")]),
                    Node::new("list").children(vec![Node::new("user").attr("jid", normalized).children(vec![])]),
                ])]);
        let result = self.socket.query(iq).await?;
        let mut pairs = Vec::new();
        if let Some(list) = result.child("usync").and_then(|u| u.child("list")) {
            for user in list.children_by_tag("user") {
                if let (Some(jid), Some(lid)) = (user.get_attr("jid"), user.child("lid").and_then(|l| l.get_attr("val"))) {
                    pairs.push(LidMapping { lid: lid.to_string(), pn: jid.to_string() });
                }
            }
        }
        if pairs.is_empty() {
            return Ok(None);
        }
        self.repo.store_lid_pn_mappings(&pairs)?;
        Ok(self.repo.lid_for_pn(pn)?)
    }

    /// `groupMetadata`.
    pub async fn group_metadata(&self, jid: &str) -> ClientResult<GroupMetadata> {
        let iq = Node::new("iq")
            .attr("type", "get")
            .attr("xmlns", "w:g2")
            .attr("to", jid)
            .children(vec![Node::new("query").attr("request", "interactive")]);
        let result = match self.socket.query(iq).await {
            Ok(result) => result,
            Err(SocketError::Server { text, .. }) => return Err(ClientError::other(text)),
            Err(other) => return Err(other.into()),
        };
        extract_group_metadata(&result)
    }

    /// `groupFetchAllParticipating`.
    pub async fn groups(&self) -> ClientResult<Vec<GroupMetadata>> {
        let iq = Node::new("iq")
            .attr("to", "@g.us")
            .attr("xmlns", "w:g2")
            .attr("type", "get")
            .children(vec![Node::new("participating")
                .children(vec![Node::new("participants"), Node::new("description")])]);
        let result = self.socket.query(iq).await?;
        let mut out = Vec::new();
        if let Some(groups) = result.child("groups") {
            for group in groups.children_by_tag("group") {
                let wrapper = Node::new("result").children(vec![group.clone()]);
                out.push(extract_group_metadata(&wrapper)?);
            }
        }
        Ok(out)
    }

    /// `logout`: unlinks this device and ends the connection.
    pub async fn logout(&self) -> ClientResult<()> {
        if let Some(jid) = self.me_id() {
            let node = Node::new("iq")
                .attr("to", S_WHATSAPP_NET)
                .attr("type", "set")
                .attr("id", self.socket.message_tag())
                .attr("xmlns", "md")
                .children(vec![Node::new("remove-companion-device")
                    .attr("jid", jid)
                    .attr("reason", "user_initiated")]);
            self.socket.send_node(&node).await?;
        }
        self.socket.close(CloseReason::new(reason::LOGGED_OUT, "Intentional Logout"));
        Ok(())
    }

    // ---- sending ----

    /// `getUSyncDevices`.
    pub async fn usync_device_jids(&self, jids: &[String], use_cache: bool, ignore_zero: bool) -> ClientResult<Vec<DeviceJid>> {
        let mut results = Vec::new();
        let mut to_fetch = Vec::new();
        let mut users = Vec::new();
        for jid in jids {
            let Some(decoded) = jid_decode(jid) else { continue };
            if let Some(Some(device)) = decoded.device {
                results.push(DeviceJid {
                    user: decoded.user,
                    device,
                    jid: jid.clone(),
                });
                continue;
            }
            users.push((jid_normalized_user(jid), decoded.user));
        }
        for (jid, user) in users {
            let cached = if use_cache {
                let state = self.state();
                state
                    .devices
                    .get(&user)
                    .filter(|(_, at)| at.elapsed() < USER_DEVICES_TTL)
                    .map(|(list, _)| list.clone())
            } else {
                None
            };
            match cached {
                Some(list) => results.extend(list),
                None => to_fetch.push(jid),
            }
        }
        if to_fetch.is_empty() {
            return Ok(results);
        }
        let result = self.usync_devices(&to_fetch).await?;
        let creds = self.store.creds();
        let me_id = creds.me.as_ref().map(|m| m.id.clone()).unwrap_or_default();
        let me = jid_decode(&me_id);
        let me_user = me.as_ref().map(|m| m.user.clone()).unwrap_or_default();
        let me_device = me.as_ref().map(|m| m.device_or_zero()).unwrap_or(0);
        let mut lid_pairs = Vec::new();
        let mut device_map: BTreeMap<String, Vec<DeviceJid>> = BTreeMap::new();
        let mut order: Vec<String> = Vec::new();
        if result.get_attr("type") == Some("result")
            && let Some(list) = result.child("usync").and_then(|u| u.child("list")) {
                for user_node in list.children_by_tag("user") {
                    let Some(id) = user_node.get_attr("jid") else { continue };
                    if let Some(lid) = user_node.child("lid").and_then(|l| l.get_attr("val")) {
                        lid_pairs.push(LidMapping { lid: lid.to_string(), pn: id.to_string() });
                    }
                    let Some(devices) = user_node.child("devices") else { continue };
                    if let Some((code, text)) = crate::binary::node_error(devices) {
                        return Err(ClientError::other(format!("usync devices error {code:?}: {text}")));
                    }
                    let Some(decoded) = jid_decode(id) else { continue };
                    let Some(device_list) = devices.child("device-list") else { continue };
                    // `extractDeviceJids`: the domain is kept across the devices of a user once a hosted
                    // device switched it, as in the TypeScript.
                    let mut domain = decoded.domain_type;
                    for device in device_list.children_by_tag("device") {
                        let device_id: u32 = device.get_attr("id").and_then(|d| d.parse().ok()).unwrap_or(0);
                        let key_index = device.get_attr("key-index").and_then(|k| k.parse::<u32>().ok()).unwrap_or(0);
                        let hosted = device.get_attr("is_hosted") == Some("true");
                        // `myLid !== user` compares a full JID with a user, so only the phone number counts.
                        let own = me_user == decoded.user && me_device == device_id;
                        if (!ignore_zero || device_id != 0) && !own && (device_id == 0 || key_index != 0) {
                            if hosted {
                                domain = Some(if domain == Some(crate::binary::jid::DOMAIN_LID) {
                                    crate::binary::jid::DOMAIN_HOSTED_LID
                                } else {
                                    crate::binary::jid::DOMAIN_HOSTED
                                });
                            }
                            let server = match domain {
                                Some(crate::binary::jid::DOMAIN_LID) => "lid",
                                Some(crate::binary::jid::DOMAIN_HOSTED) => "hosted",
                                Some(crate::binary::jid::DOMAIN_HOSTED_LID) => "hosted.lid",
                                _ => decoded.server.as_str(),
                            };
                            if !device_map.contains_key(&decoded.user) {
                                order.push(decoded.user.clone());
                            }
                            device_map.entry(decoded.user.clone()).or_default().push(DeviceJid {
                                user: decoded.user.clone(),
                                device: device_id,
                                jid: jid_encode(&decoded.user, server, Some(device_id), None),
                            });
                        }
                    }
                }
            }
        if !lid_pairs.is_empty() {
            self.repo.store_lid_pn_mappings(&lid_pairs)?;
            let lids: Vec<String> = lid_pairs.iter().map(|p| p.lid.clone()).collect();
            if let Err(error) = Box::pin(self.assert_sessions(&lids, true)).await {
                tracing::warn!("WhatsApp: refreshing sessions for new LIDs failed: {error}");
            }
        }
        let mut writes = Vec::new();
        for user in &order {
            let devices = &device_map[user];
            results.extend(devices.iter().cloned());
            writes.push((
                "device-list".to_string(),
                user.clone(),
                Some(Value::Array(devices.iter().map(|d| Value::String(d.device.to_string())).collect())),
            ));
            self.state().devices.insert(user.clone(), (devices.clone(), Instant::now()));
        }
        if !writes.is_empty()
            && let Err(error) = self.store.set_keys(writes) {
                tracing::warn!("WhatsApp: storing device lists failed: {error}");
            }
        Ok(results)
    }

    /// `assertSessions`: fetches prekey bundles for the JIDs that have no open session.
    pub async fn assert_sessions(&self, jids: &[String], force: bool) -> ClientResult<bool> {
        let mut unique: Vec<String> = Vec::new();
        for jid in jids {
            if !unique.contains(jid) {
                unique.push(jid.clone());
            }
        }
        let mut need = Vec::new();
        for jid in unique {
            if !force && self.repo.validate_session(&jid)?.exists {
                continue;
            }
            need.push(jid);
        }
        if need.is_empty() {
            return Ok(false);
        }
        let mut wire: Vec<String> = need
            .iter()
            .filter(|j| is_lid_user(j) || is_hosted_lid_user(j))
            .cloned()
            .collect();
        for jid in need.iter().filter(|j| is_pn_user(j) || is_hosted_pn_user(j)) {
            match self.lid_for_pn(jid).await {
                Ok(Some(lid)) => wire.push(lid),
                Ok(None) => {}
                Err(error) => tracing::debug!("WhatsApp: no LID for a session fetch: {error}"),
            }
        }
        if wire.is_empty() {
            return Ok(false);
        }
        let users = wire
            .iter()
            .map(|jid| {
                let mut user = Node::new("user").attr("jid", jid.clone());
                if force {
                    user = user.attr("reason", "identity");
                }
                user
            })
            .collect();
        let result = self
            .socket
            .query(
                Node::new("iq")
                    .attr("xmlns", "encrypt")
                    .attr("type", "get")
                    .attr("to", S_WHATSAPP_NET)
                    .children(vec![Node::new("key").children(users)]),
            )
            .await?;
        self.inject_sessions(&result)?;
        Ok(true)
    }

    /// `parseAndInjectE2ESessions`.
    fn inject_sessions(&self, result: &Node) -> ClientResult<()> {
        let Some(list) = result.child("list") else { return Ok(()) };
        let users: Vec<&Node> = list.children_by_tag("user").collect();
        for user in &users {
            if let Some((code, text)) = crate::binary::node_error(user) {
                return Err(ClientError::other(format!("key fetch error {code:?}: {text}")));
            }
        }
        for user in users {
            let jid = user.get_attr("jid").unwrap_or_default();
            let skey = user.child("skey").ok_or_else(|| ClientError::other("no skey"))?;
            let identity = user.child_bytes("identity").ok_or_else(|| ClientError::other("no identity"))?;
            let key_of = |node: &Node| -> ClientResult<(u32, Vec<u8>)> {
                let id = node.child_uint("id", 3).unwrap_or(0) as u32;
                let value = node.child_bytes("value").ok_or_else(|| ClientError::other("no key value"))?;
                Ok((id, with_key_type(value).map_err(|e| ClientError::other(e.to_string()))?.to_vec()))
            };
            let (signed_id, signed_public) = key_of(skey)?;
            let pre_key = match user.child("key") {
                Some(key) => {
                    let (id, public) = key_of(key)?;
                    Some(PreKeyPublic { key_id: id, public_key: public })
                }
                None => None,
            };
            let bundle = PreKeyBundle {
                registration_id: user.child_uint("registration", 4).unwrap_or(0) as u32,
                identity_key: with_key_type(identity).map_err(|e| ClientError::other(e.to_string()))?.to_vec(),
                signed_pre_key: SignedPreKeyPublic {
                    key_id: signed_id,
                    public_key: signed_public,
                    signature: skey.child_bytes("signature").unwrap_or_default().to_vec(),
                },
                pre_key,
            };
            self.repo.inject_e2e_session(jid, &bundle)?;
        }
        Ok(())
    }

    /// `createParticipantNodes`.
    fn participant_nodes(
        &self,
        recipients: &[String],
        message: &proto::Message,
        extra: &BTreeMap<String, String>,
        dsm: Option<&proto::Message>,
    ) -> ClientResult<(Vec<Node>, bool)> {
        if recipients.is_empty() {
            return Ok((Vec::new(), false));
        }
        let creds = self.store.creds();
        let me_id = creds.me.as_ref().map(|m| m.id.clone()).unwrap_or_default();
        let me_lid = creds.me.as_ref().and_then(|m| m.lid.clone());
        let own_pn_user = jid_decode(&me_id).map(|d| d.user);
        let own_lid_user = me_lid.as_deref().and_then(jid_decode).map(|d| d.user);
        let mut include_identity = false;
        let mut nodes = Vec::new();
        for jid in recipients {
            let mut to_encrypt = message;
            if let Some(dsm) = dsm {
                let target = jid_decode(jid).map(|d| d.user);
                let own_user = target.is_some() && (target == own_pn_user || (own_lid_user.is_some() && target == own_lid_user));
                let exact = *jid == me_id || me_lid.as_deref() == Some(jid.as_str());
                if own_user && !exact {
                    to_encrypt = dsm;
                }
            }
            let bytes = encode_wa_message(to_encrypt);
            match self.repo.encrypt_message(jid, &bytes) {
                Ok(encrypted) => {
                    if encrypted.kind == crate::signal::session_cipher::EncryptedType::PkMsg {
                        include_identity = true;
                    }
                    let mut enc = Node::new("enc").attr("v", "2").attr("type", encrypted.kind.as_str());
                    for (k, v) in extra {
                        enc = enc.attr(k.clone(), v.clone());
                    }
                    nodes.push(Node::new("to").attr("jid", jid.clone()).children(vec![enc.bytes(encrypted.ciphertext)]));
                }
                Err(error) => tracing::warn!("WhatsApp: encrypting for a device failed: {error}"),
            }
        }
        if nodes.is_empty() {
            return Err(ClientError::other("All encryptions failed"));
        }
        Ok((nodes, include_identity))
    }

    /// `relayMessage`: encrypts a message for every device of the chat and sends it. Returns the id.
    pub async fn relay_message(&self, jid: &str, message: &proto::Message, mut options: RelayOptions) -> ClientResult<String> {
        let creds = self.store.creds();
        let me_id = creds.me.as_ref().map(|m| m.id.clone()).ok_or_else(|| ClientError::other("not linked"))?;
        let me_lid = creds.me.as_ref().and_then(|m| m.lid.clone());
        let retry_resend = options.participant.is_some();
        let mut include_identity = retry_resend;
        let decoded = jid_decode(jid).ok_or_else(|| ClientError::other("bad jid"))?;
        let is_group = decoded.server == "g.us";
        let is_status = jid == "status@broadcast";
        let is_lid = decoded.server == "lid";
        if decoded.server == "newsletter" || is_status {
            return Err(ClientError::other("newsletters and status posts are not supported"));
        }
        let msg_id = options
            .message_id
            .clone()
            .unwrap_or_else(|| crate::message::generate_message_id(Some(&me_id), unix_seconds()));
        let destination = jid.to_string();
        let mut participants: Vec<Node> = Vec::new();
        let mut content: Vec<Node> = Vec::new();
        let mut devices: Vec<DeviceJid> = Vec::new();
        let mut extra: BTreeMap<String, String> = BTreeMap::new();
        let mut attrs = std::mem::take(&mut options.additional_attributes);
        let me_msg = proto::Message {
            device_sent_message: Some(Box::new(proto::message::DeviceSentMessage {
                destination_jid: Some(destination.clone()),
                message: Some(Box::new(message.clone())),
                ..Default::default()
            })),
            message_context_info: message.message_context_info.clone(),
            ..Default::default()
        };
        if let Some((participant, _)) = &options.participant {
            if !is_group {
                attrs.insert("device_fanout".into(), "false".into());
            }
            let p = jid_decode(participant).ok_or_else(|| ClientError::other("bad participant"))?;
            devices.push(DeviceJid { user: p.user.clone(), device: p.device_or_zero(), jid: participant.clone() });
        }
        let media = media_type(message);
        if !media.is_empty() {
            extra.insert("mediatype".into(), media.into());
        }
        let normalized = normalize_message_content(message);
        if normalized.pin_in_chat_message.is_some() || normalized.reaction_message.is_some() {
            extra.insert("decrypt-fail".into(), "hide".into());
        }
        let mut reporting_message: Option<proto::Message> = None;
        if is_group && !retry_resend {
            let group = match options.group.take() {
                Some(group) => group,
                None => self.group_metadata(jid).await?,
            };
            let mut sender_key_map: serde_json::Map<String, Value> = self
                .store
                .get_key("sender-key-memory", jid)?
                .and_then(|v| v.as_object().cloned())
                .unwrap_or_default();
            if let Some(ttl) = group.ephemeral_duration.filter(|t| *t > 0) {
                attrs.insert("expiration".into(), ttl.to_string());
            }
            let participant_jids: Vec<String> = group.participants.iter().map(|p| p.id.clone()).collect();
            devices.extend(self.usync_device_jids(&participant_jids, options.use_user_devices_cache, false).await?);
            attrs.insert("addressing_mode".into(), group.addressing_mode.clone());
            let bytes = encode_wa_message(message);
            reporting_message = Some(message.clone());
            let sender_identity = if group.addressing_mode == "lid" {
                me_lid.clone().unwrap_or_else(|| me_id.clone())
            } else {
                me_id.clone()
            };
            let encrypted = self.repo.encrypt_group_message(&destination, &bytes, &sender_identity)?;
            let mut recipients = Vec::new();
            for device in &devices {
                let has_key = sender_key_map.contains_key(&device.jid);
                if !has_key && !is_hosted_lid_user(&device.jid) && !is_hosted_pn_user(&device.jid) && device.device != 99 {
                    recipients.push(device.jid.clone());
                    sender_key_map.insert(device.jid.clone(), Value::Bool(true));
                }
            }
            if !recipients.is_empty() {
                let skd = proto::Message {
                    sender_key_distribution_message: Some(proto::message::SenderKeyDistributionMessage {
                        group_id: Some(destination.clone()),
                        axolotl_sender_key_distribution_message: Some(encrypted.sender_key_distribution_message.clone()),
                    }),
                    ..Default::default()
                };
                self.assert_sessions(&recipients, false).await?;
                let (nodes, identity) = self.participant_nodes(&recipients, &skd, &extra, None)?;
                include_identity |= identity;
                participants.extend(nodes);
            }
            let mut enc = Node::new("enc").attr("v", "2").attr("type", "skmsg");
            for (k, v) in &extra {
                enc = enc.attr(k.clone(), v.clone());
            }
            content.push(enc.bytes(encrypted.ciphertext));
            self.store.set_keys(vec![(
                "sender-key-memory".into(),
                jid.to_string(),
                Some(Value::Object(sender_key_map)),
            )])?;
        } else if !is_group {
            let own_id = if is_lid { me_lid.clone().unwrap_or_else(|| me_id.clone()) } else { me_id.clone() };
            let _own_user = jid_decode(&own_id).map(|d| d.user);
            if options.participant.is_none() {
                reporting_message = Some(message.clone());
            }
            if !retry_resend {
                let sender_identity = if is_lid {
                    let user = me_lid.as_deref().and_then(jid_decode).map(|d| d.user).unwrap_or_default();
                    jid_encode(&user, "lid", None, None)
                } else {
                    let user = jid_decode(&me_id).map(|d| d.user).unwrap_or_default();
                    jid_encode(&user, S_WHATSAPP_NET, None, None)
                };
                devices.extend(self.usync_device_jids(&[sender_identity, jid.to_string()], true, false).await?);
            }
            let me_pn_user = jid_decode(&me_id).map(|d| d.user).unwrap_or_default();
            let me_lid_user = me_lid.as_deref().and_then(jid_decode).map(|d| d.user);
            let mut me_recipients = Vec::new();
            let mut other_recipients = Vec::new();
            for device in &devices {
                if device.jid == me_id || me_lid.as_deref() == Some(device.jid.as_str()) {
                    continue;
                }
                if device.user == me_pn_user || me_lid_user.as_deref() == Some(device.user.as_str()) {
                    me_recipients.push(device.jid.clone());
                } else {
                    other_recipients.push(device.jid.clone());
                }
            }
            let mut all: Vec<String> = me_recipients.clone();
            all.extend(other_recipients.iter().cloned());
            self.assert_sessions(&all, false).await?;
            if !retry_resend {
                let (me_nodes, s1) = if me_recipients.is_empty() {
                    (Vec::new(), false)
                } else {
                    self.participant_nodes(&me_recipients, &me_msg, &extra, None)?
                };
                let (other_nodes, s2) = if other_recipients.is_empty() {
                    (Vec::new(), false)
                } else {
                    self.participant_nodes(&other_recipients, message, &extra, Some(&me_msg))?
                };
                participants.extend(me_nodes);
                participants.extend(other_nodes);
                if !all.is_empty() {
                    extra.insert("phash".into(), participant_hash(&all));
                }
                include_identity |= s1 || s2;
            }
        }
        if let Some((participant, count)) = &options.participant {
            let is_participant_lid = is_lid_user(participant);
            let own = if is_participant_lid { me_lid.clone().unwrap_or_default() } else { me_id.clone() };
            let is_me = are_jids_same_user(participant, &own);
            let mut to_send = message.clone();
            if is_group {
                let identity = if me_lid.as_deref().is_some_and(|l| self.repo.has_sender_key(&destination, l).unwrap_or(false)) {
                    me_lid.clone()
                } else if self.repo.has_sender_key(&destination, &me_id)? {
                    Some(me_id.clone())
                } else {
                    None
                };
                if let Some(identity) = identity
                    && let Ok(skdm) = self.repo.sender_key_distribution_message(&destination, &identity) {
                        to_send.sender_key_distribution_message = Some(proto::message::SenderKeyDistributionMessage {
                            group_id: Some(destination.clone()),
                            axolotl_sender_key_distribution_message: Some(skdm),
                        });
                    }
            }
            let encoded = if is_me {
                encode_wa_message(&proto::Message {
                    device_sent_message: Some(Box::new(proto::message::DeviceSentMessage {
                        destination_jid: Some(destination.clone()),
                        message: Some(Box::new(to_send)),
                        ..Default::default()
                    })),
                    ..Default::default()
                })
            } else {
                encode_wa_message(&to_send)
            };
            let encrypted = self.repo.encrypt_message(participant, &encoded)?;
            content.push(
                Node::new("enc")
                    .attr("v", "2")
                    .attr("type", encrypted.kind.as_str())
                    .attr("count", count.to_string())
                    .bytes(encrypted.ciphertext),
            );
        }
        if !participants.is_empty() {
            content.push(Node::new("participants").children(participants));
        }
        let mut stanza = Node::new("message")
            .attr("id", msg_id.clone())
            .attr("to", destination.clone())
            .attr("type", message_type(message));
        for (k, v) in &attrs {
            stanza = stanza.attr(k.clone(), v.clone());
        }
        if let Some((participant, _)) = &options.participant {
            if is_jid_group(&destination) {
                stanza = stanza.attr("to", destination.clone()).attr("participant", participant.clone());
            } else if are_jids_same_user(participant, &me_id) {
                stanza = stanza.attr("to", participant.clone()).attr("recipient", destination.clone());
            } else {
                stanza = stanza.attr("to", participant.clone());
            }
        } else {
            stanza = stanza.attr("to", destination.clone());
        }
        if include_identity
            && let Some(account) = &creds.account {
                content.push(
                    Node::new("device-identity")
                        .bytes(crate::pairing::encode_signed_device_identity(&account.to_proto(), true)),
                );
            }
        if let Some(reporting) = reporting_message.filter(|_| !retry_resend)
            && reporting
                .message_context_info
                .as_ref()
                .and_then(|c| c.message_secret.as_ref())
                .is_some()
                && should_include_reporting_token(&reporting)
            {
                let key = MessageKey {
                    remote_jid: destination.clone(),
                    from_me: true,
                    id: msg_id.clone(),
                    ..Default::default()
                };
                if let Some(node) = reporting_token_node(&encode_wa_message(&reporting), &reporting, &key) {
                    content.push(node);
                }
            }
        let is_peer = attrs.get("category").map(String::as_str) == Some("peer");
        let one_to_one = !is_group && !retry_resend && !is_peer;
        let mut tc_storage = None;
        let mut tc_entry: Option<serde_json::Map<String, Value>> = None;
        if one_to_one {
            let storage = self.tc_token_jid(&destination)?;
            let entry = self.store.get_key("tctoken", &storage)?.and_then(|v| v.as_object().cloned());
            let token = entry.as_ref().and_then(|e| e.get("token")).and_then(buffer_from_json).filter(|t| !t.is_empty());
            let timestamp = json_number(entry.as_ref().and_then(|e| e.get("timestamp")));
            let usable = match &token {
                Some(_) if tc_token_expired(timestamp) => {
                    let cleared = entry
                        .as_ref()
                        .and_then(|e| e.get("senderTimestamp").cloned())
                        .map(|ts| {
                            let mut map = serde_json::Map::new();
                            map.insert("token".into(), crate::creds::buffer_json(&[]));
                            map.insert("senderTimestamp".into(), ts);
                            Value::Object(map)
                        });
                    let _ = self.store.set_keys(vec![("tctoken".into(), storage.clone(), cleared)]);
                    None
                }
                other => other.clone(),
            };
            if let Some(token) = usable.filter(|_| self.state().privacy_token_on_1to1) {
                content.push(Node::new("tctoken").bytes(token));
            }
            tc_storage = Some(storage);
            tc_entry = entry;
        }
        content.extend(std::mem::take(&mut options.additional_nodes));
        stanza = stanza.children(content);
        // The `phash` and media type go on the enc nodes and the stanza only through `extra`; Baileys puts
        // `phash` into `extraAttrs` after the participant nodes were made, so it ends on none of them.
        self.socket.send_node(&stanza).await?;
        if let Some(storage) = tc_storage {
            let is_protocol = normalized.protocol_message.is_some();
            let bot = destination == "0@s.whatsapp.net" || is_jid_meta_ai(&destination);
            let sender_ts = json_number(tc_entry.as_ref().and_then(|e| e.get("senderTimestamp")));
            if !is_protocol && !bot && should_send_new_tc_token(sender_ts) {
                let _ = self.token_requests.send(TokenRequest { destination, storage });
            }
        }
        Ok(msg_id)
    }

    async fn issue_privacy_tokens(&self, mut requests: mpsc::UnboundedReceiver<TokenRequest>) {
        loop {
            let request = tokio::select! {
                request = requests.recv() => request,
                _ = self.socket.closed() => None,
            };
            let Some(TokenRequest { destination, storage }) = request else { return };
            let issued = match self.store.get_key("tctoken", &storage) {
                Ok(entry) => json_number(entry.as_ref().and_then(|e| e.get("senderTimestamp"))),
                Err(_) => None,
            };
            if !should_send_new_tc_token(issued) {
                continue;
            }
            if let Err(error) = self.issue_privacy_token(&destination, &storage).await {
                tracing::debug!("WhatsApp: issuing a privacy token failed: {error}");
            }
        }
    }

    /// `issuePrivacyTokens` for one contact after a 1:1 send, and the stored sender timestamp.
    async fn issue_privacy_token(&self, destination: &str, storage: &str) -> ClientResult<()> {
        let issue_to_lid = self.state().lid_trusted_token_issue_to_lid;
        let issue_jid = if issue_to_lid {
            if is_lid_user(destination) {
                destination.to_string()
            } else {
                self.repo.lid_for_pn(destination)?.unwrap_or_else(|| destination.to_string())
            }
        } else if is_lid_user(destination) {
            self.repo.pn_for_lid(destination)?.unwrap_or_else(|| destination.to_string())
        } else {
            destination.to_string()
        };
        let t = unix_seconds();
        let result = self
            .socket
            .query(
                Node::new("iq")
                    .attr("to", S_WHATSAPP_NET)
                    .attr("type", "set")
                    .attr("xmlns", "privacy")
                    .children(vec![Node::new("tokens").children(vec![Node::new("token")
                        .attr("jid", jid_normalized_user(&issue_jid))
                        .attr("t", t.to_string())
                        .attr("type", "trusted_contact")])]),
            )
            .await?;
        self.store_tc_tokens(&result, storage)?;
        let mut entry = self
            .store
            .get_key("tctoken", storage)?
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_else(|| {
                let mut map = serde_json::Map::new();
                map.insert("token".into(), crate::creds::buffer_json(&[]));
                map
            });
        entry.insert("senderTimestamp".into(), Value::from(t));
        self.store.set_keys(vec![("tctoken".into(), storage.to_string(), Some(Value::Object(entry)))])?;
        Ok(())
    }

    // ---- media ----

    /// `refreshMediaConn`: the upload hosts and their token, kept for their time to live.
    pub async fn media_conn(&self, force: bool) -> ClientResult<crate::media::MediaConn> {
        if !force
            && let Some((conn, at)) = self.state().media_conn.clone()
                && at.elapsed() < Duration::from_secs(conn.ttl_seconds) {
                    return Ok(conn);
                }
        let result = self.socket.query(crate::media::media_conn_query()).await?;
        let conn = crate::media::parse_media_conn(&result).map_err(|e| ClientError::other(e.to_string()))?;
        self.state().media_conn = Some((conn.clone(), Instant::now()));
        Ok(conn)
    }

    /// Encrypts and uploads a file (`prepareWAMessageMedia` without thumbnails).
    pub async fn upload_media(
        &self,
        plain: Vec<u8>,
        kind: crate::media::MediaType,
    ) -> ClientResult<(crate::media::EncryptedMedia, crate::media::Uploaded)> {
        let conn = self.media_conn(false).await?;
        let http = self.config.media.clone();
        let done = tokio::task::spawn_blocking(move || {
            let media = crate::media::encrypt_media(&plain, kind)?;
            let uploaded = http.upload(&conn, kind, &media)?;
            Ok::<_, crate::media::MediaError>((media, uploaded))
        })
        .await
        .map_err(|e| ClientError::other(e.to_string()))?;
        match done {
            Ok(done) => Ok(done),
            Err(error) => {
                // Baileys fetches a new token after a failed upload.
                self.state().media_conn = None;
                Err(ClientError::other(error.to_string()))
            }
        }
    }

    /// Downloads the media of a message; old media is asked from the phone again once
    /// (`downloadMediaMessage` with `reuploadRequest`).
    pub async fn download_media(&self, message: &WaMessage, max_bytes: u64) -> ClientResult<Vec<u8>> {
        let content = message.message.as_ref().ok_or_else(|| ClientError::other("file_unavailable"))?;
        let media = crate::media::downloadable(content).ok_or_else(|| ClientError::other("file_unavailable"))?;
        let keys = crate::media::media_keys(&media.media_key, media.kind).map_err(|e| ClientError::other(e.to_string()))?;
        let url = crate::media::download_url(media.direct_path.as_deref(), media.url.as_deref())
            .ok_or_else(|| ClientError::other("file_unavailable"))?;
        let http = self.config.media.clone();
        let first = {
            let (http, keys, url) = (http.clone(), keys.clone(), url.clone());
            tokio::task::spawn_blocking(move || http.download(&url, &keys, max_bytes))
                .await
                .map_err(|e| ClientError::other(e.to_string()))?
        };
        match first {
            Ok(bytes) => Ok(bytes),
            Err(error) if error.is_gone() => {
                let direct_path = self.reupload_media(&message.key, &media.media_key).await?;
                let url = crate::media::download_url(Some(&direct_path), media.url.as_deref())
                    .ok_or_else(|| ClientError::other("file_unavailable"))?;
                tokio::task::spawn_blocking(move || http.download(&url, &keys, max_bytes))
                    .await
                    .map_err(|e| ClientError::other(e.to_string()))?
                    .map_err(|e| ClientError::other(e.to_string()))
            }
            Err(error) => Err(ClientError::other(error.to_string())),
        }
    }

    /// `updateMediaMessage`: asks the phone to upload old media again; returns the new direct path.
    pub async fn reupload_media(&self, key: &MessageKey, media_key: &[u8]) -> ClientResult<String> {
        let me = self.me_id().ok_or_else(|| ClientError::other("not linked"))?;
        let request =
            crate::media::media_retry_request(key, media_key, &me).map_err(|e| ClientError::other(e.to_string()))?;
        let (sender, receiver) = tokio::sync::oneshot::channel();
        self.state().media_retries.insert(key.id.clone(), sender);
        if let Err(error) = self.socket.send_node(&request).await {
            self.state().media_retries.remove(&key.id);
            return Err(error.into());
        }
        let answer = tokio::time::timeout(self.config.socket.query_timeout, receiver).await;
        self.state().media_retries.remove(&key.id);
        let retry = answer
            .map_err(|_| ClientError::other("the phone did not answer the media request"))?
            .map_err(|_| ClientError::other("closed"))?;
        let (ciphertext, iv) = retry.result.map_err(ClientError::Other)?;
        crate::media::decrypt_media_retry(&ciphertext, &iv, media_key, &key.id).map_err(|e| ClientError::other(e.to_string()))
    }

    /// The JID of this account (`sock.user.id`).
    pub fn user_id(&self) -> Option<String> {
        self.me_id()
    }

    /// The base64 of bytes (for logs and tests).
    pub fn b64(bytes: &[u8]) -> String {
        B64.encode(bytes)
    }
}
