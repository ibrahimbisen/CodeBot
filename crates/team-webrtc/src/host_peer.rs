//! `TeamWebRtcHostPeer` (`src/main/team-webrtc-host-peer.ts`): one remote client of this host over WebRTC.
//!
//! - Sign-in on the `rpc` channel: `auth-init` (the client ticket, checked by the account service and against the
//!   Signal connection, and the client's signature over the transcript with both DTLS fingerprints), `auth-ready`
//!   (signed by the host key), `auth-complete`, `auth-confirmed`. Then a local remote session opens in the team
//!   store.
//! - `rpc` requests are `http.request` calls to the local Team API (`http://127.0.0.1:<port>`) with the remote
//!   session's bearer token, in the client's protocol (v4 to v10); answers of changes are kept for repeats.
//! - `events`: the local `/v1/events` socket, as numbered v2 event frames (a gap gives `event-reset`).
//! - `desktop`: remote screen and browser view stream sockets.
//! - `files`: upload bodies and file answers (`files.rs`).
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::DecodePaddingMode;
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig, URL_SAFE_NO_PAD};
use bytes::Bytes;
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt, BodyStream, Empty, Full, StreamBody};
use hyper::body::{Frame, Incoming};
use codebot_team::capabilities::{TEAM_PROTOCOL_V10, registry};
use codebot_team::client_events::{self, ClientEvent, Form};
use codebot_team::conversation_changes::{CONVERSATION_CHANGES_CAPABILITY, ListEvent, SentConversations};
use codebot_team::event_adapter::{self, EventOptions, Version};
use codebot_team::framing::{
    AuthFrame, AuthTranscript, EventFrame, MAX_JSON_FRAME_BYTES, RpcFrame, authentication_transcript, decode_auth_frame,
    decode_event_frame, decode_rpc_frame, encode_frame_value,
};
use codebot_team::side::{SideOptions, team_side_route_codec};
use codebot_team::store::{RemoteSessionInput, SharedTeamStore};
use codebot_team::support::{
    decode_support_v9, decode_support_v10, encode_capabilities_v10, expand_capabilities_v10, read_capability_lists_v10,
};
use codebot_team::v4_adapter::{RequestOptions, ResponseOptions, V4, V5, V6, V7, V8};
use codebot_team::webrtc_adapter::v9_webrtc_decode_request;
use futures_util::future::{BoxFuture, Shared};
use futures_util::{FutureExt, SinkExt, StreamExt, TryStreamExt};
use indexmap::{IndexMap, IndexSet};
use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::task::AbortHandle;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

use crate::bridge::{Bridge, ListenerId};
use crate::caps::*;
use crate::codec::{self, DesktopControl};
use crate::error::{ErrorKind, RtcError, RtcResult};
use crate::files::{FileTransfer, ReceivedFile};
use crate::hooks::{HostHooks, VerifiedTicket};
use crate::messages::{Binding, BridgeEvent, Channel, IncomingConnection, PathKind, Role};
use crate::page::Payload;
use crate::{js, texts};

type Preparation = Shared<BoxFuture<'static, RtcResult<()>>>;
type RequestBody = UnsyncBoxBody<Bytes, std::io::Error>;

const MAXIMUM_BUFFERED_EVENTS: usize = 2_000;
const MAXIMUM_BUFFERED_EVENT_CHARACTERS: usize = 32 * 1024 * 1024;
const MAXIMUM_KEPT_RESPONSES: usize = 1_000;
const MAXIMUM_KEPT_RESPONSE_CHARACTERS: usize = 4 * 1024 * 1024;
const MAXIMUM_DESKTOP_STREAMS: usize = 6;
const BROWSER_SECRET_RESPONSE_PATH: &str = "/v1/browser-secrets/respond";
const COMPATIBILITY_PATH: &str = "/v1/compatibility";
const EVENTS_PATH: &str = "/v1/events";
const LOG: &str = "team-webrtc-host-peer";

/// `TeamWebRtcHostPeerOptions`: what every peer of a gateway shares.
pub struct HostPeerConfig {
    pub bridge: Bridge,
    pub store: SharedTeamStore,
    pub app_version: String,
    pub transfer_directory: PathBuf,
    pub hooks: Arc<dyn HostHooks>,
}

/// `HttpRequestPayload`.
#[derive(Debug, Clone)]
struct HttpRequest {
    method: String,
    path: String,
    body: Value,
    body_transfer_id: Option<String>,
    content_type: Option<String>,
    capabilities: Option<Vec<String>>,
    absent: Option<Vec<String>>,
}

struct Completion {
    claims: VerifiedTicket,
    client_nonce: String,
    host_nonce: String,
}

struct EventsSocket {
    generation: u64,
    out: mpsc::UnboundedSender<Outgoing>,
    open: Arc<std::sync::atomic::AtomicBool>,
}

enum Outgoing {
    Text(String),
    Binary(Vec<u8>),
    Close(Option<(u16, String)>),
}

struct DesktopSocket {
    generation: u64,
    out: mpsc::UnboundedSender<Outgoing>,
    open: Arc<std::sync::atomic::AtomicBool>,
}

type ResponseFuture = Shared<BoxFuture<'static, RtcResult<String>>>;

#[derive(Default)]
struct State {
    peer_id: Option<String>,
    local_api_port: Option<u16>,
    local_session_token: Option<String>,
    local_session_id: Option<String>,
    session_membership_id: Option<String>,
    responses: IndexMap<String, String>,
    response_characters: usize,
    responses_in_flight: HashMap<String, (u64, ResponseFuture)>,
    events: HashMap<u64, String>,
    event_characters: usize,
    peer_capabilities: IndexSet<String>,
    events_socket: Option<EventsSocket>,
    events_reconnect_timer: Option<AbortHandle>,
    events_reconnect_attempts: u32,
    next_event_sequence: u64,
    events_sent_through: u64,
    event_reset_pending: bool,
    events_missed: bool,
    event_sender: Option<String>,
    sent_conversations: SentConversations,
    desktop_sockets: IndexMap<String, DesktopSocket>,
    session_expiration_timer: Option<AbortHandle>,
    /// `#sessionPreparation`: the session that `auth-complete` opens; RPC, events and desktop data wait for it.
    session_preparation: Option<Preparation>,
    pending_connection: Option<(u64, IncomingConnection)>,
    peer_binding: Option<(u64, Binding)>,
    early_sign_in: Option<AuthFrame>,
    session_binding: Option<Binding>,
    authentication_completion: Option<Completion>,
    disposing: bool,
    path: Option<(String, PathKind)>,
}

struct Inner {
    config: Arc<HostPeerConfig>,
    host_id: String,
    files: FileTransfer,
    state: Mutex<State>,
    listener: Mutex<Option<ListenerId>>,
    next_id: AtomicU64,
    operations: AtomicUsize,
    idle: Notify,
    disposal: Mutex<Option<Shared<BoxFuture<'static, ()>>>>,
    /// The ordered queue of the desktop and input messages of this peer: one worker handles them one after the other.
    desktop_queue: Mutex<Option<mpsc::UnboundedSender<Payload>>>,
}

/// `TeamWebRtcHostPeer`. Cheap to clone.
#[derive(Clone)]
pub struct HostPeer(Arc<Inner>);

/// Counts an operation for the disposal (`#operations`, `#closingSessions`).
struct Operation(Arc<Inner>);

impl Drop for Operation {
    fn drop(&mut self) {
        if self.0.operations.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.0.idle.notify_waiters();
        }
    }
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_millis() as i64)
}

fn frame(value: Value) -> String {
    encode_frame_value(&value).unwrap_or_default()
}

/// `GatewayError` as a `RemoteWorkflowError`.
fn gateway(status: u16, code: &str, message: impl Into<String>) -> RtcError {
    RtcError::gateway(status, code, message)
}

/// A request or an answer that the wire table of this host cannot code. It names the route, so that
/// the client shows a cause (and the log has one) instead of a bare `500 host_error`. A request that
/// this host does not know is a 400 (the client must not retry it); an answer it cannot code is a 502.
fn codec_failure(request: bool, method: &str, path: &str, reason: &str) -> RtcError {
    let route = path.split('?').next().unwrap_or(path);
    let (status, code, what) = if request {
        (400, "unsupported_route", "does not know the request")
    } else {
        (502, "host_answer_invalid", "could not code the answer to the request")
    };
    tracing::warn!(target: LOG, "The host {what} {method} {route}: {reason}");
    gateway(status, code, format!("This computer {what} {method} {route}. Update CodeBot on both computers."))
}

/// `webRtcPeerProtocol(capabilities)`.
fn web_rtc_peer_protocol(capabilities: &IndexSet<String>) -> Option<u32> {
    if capabilities.contains(TEAM_CAPABILITY_BASELINE_CAPABILITY) {
        return Some(TEAM_PROTOCOL_V10);
    }
    if capabilities.contains(TEAM_LONG_CAPABILITY_LISTS_CAPABILITY) {
        return Some(9);
    }
    if capabilities.contains(TEAM_OPEN_PROVIDERS_CAPABILITY) {
        return Some(8);
    }
    if capabilities.contains(TEAM_PI_MUSE_CAPABILITY) {
        return Some(7);
    }
    if capabilities.contains(TEAM_CURSOR_CLINE_CAPABILITY) {
        return Some(6);
    }
    if capabilities.contains(TEAM_LOCAL_PROVIDERS_CAPABILITY) {
        return Some(5);
    }
    capabilities.contains(OPENCODE_CAPABILITY).then_some(4)
}

/// `isHttpRequest(value)`.
fn http_request(value: &Value) -> Option<HttpRequest> {
    let record = value.as_object()?;
    let method = record.get("method")?.as_str()?;
    if !matches!(method, "GET" | "POST" | "PUT" | "PATCH" | "DELETE") {
        return None;
    }
    let path = record.get("path")?.as_str()?;
    if js::utf16_len(path) > 2_048 || !record.contains_key("body") {
        return None;
    }
    let strings = |items: &Vec<Value>| items.iter().map(|item| item.as_str().map(str::to_string)).collect::<Option<Vec<_>>>();
    let capabilities = match record.get("capabilities") {
        None => None,
        Some(Value::Array(items)) => {
            let has = |name: &str| items.iter().any(|item| item.as_str() == Some(name));
            let limit = capability_limit(if has(TEAM_CAPABILITY_BASELINE_CAPABILITY) {
                TEAM_PROTOCOL_V10
            } else if has(TEAM_LONG_CAPABILITY_LISTS_CAPABILITY) {
                9
            } else if has(TEAM_PI_MUSE_CAPABILITY) || has(TEAM_OPEN_PROVIDERS_CAPABILITY) {
                7
            } else {
                1
            });
            if items.len() > limit {
                return None;
            }
            Some(strings(items)?)
        }
        Some(_) => return None,
    };
    let absent = match record.get("absent") {
        None => None,
        Some(Value::Array(items)) if items.len() <= TEAM_PROTOCOL_V10_ABSENT_LIMIT => Some(strings(items)?),
        Some(_) => return None,
    };
    let optional_text = |key: &str| match record.get(key) {
        None => Some(None),
        Some(Value::String(text)) => Some(Some(text.clone())),
        Some(_) => None,
    };
    Some(HttpRequest {
        method: method.to_string(),
        path: path.to_string(),
        body: record.get("body").cloned().unwrap_or(Value::Null),
        body_transfer_id: optional_text("bodyTransferId")?,
        content_type: optional_text("contentType")?,
        capabilities,
        absent,
    })
}

/// `isReadRequest(request)`.
fn is_read_request(operation: &str, payload: &Value) -> bool {
    operation == "http.request" && http_request(payload).is_some_and(|request| request.method == "GET")
}

/// `isCompatibilityRead(method, path, status)`.
fn is_compatibility_read(method: &str, path: &str, status: u16) -> bool {
    method == "GET" && path == COMPATIBILITY_PATH && status == 200
}

/// `encodeRpcResponse(response)`.
fn encode_rpc_response(response: &RpcFrame) -> String {
    encode_frame_value(&response.to_value()).unwrap_or_else(|_| {
        frame(json!({
            "version": 2,
            "type": "response",
            "requestId": match response {
                RpcFrame::Request { request_id, .. }
                | RpcFrame::Response { request_id, .. }
                | RpcFrame::ResponseError { request_id, .. } => request_id.clone(),
            },
            "error": {
                "code": "response_too_large",
                "message": texts::text("error.remote.responseTooLarge"),
                "retryable": false,
                "status": 413,
            },
        }))
    })
}

/// `authenticationFailureReason(failure)`.
fn authentication_failure_reason(error: &RtcError) -> String {
    if let ErrorKind::Auth { code, claim } = &error.kind {
        let upper = code.len() >= 3
            && code.as_bytes()[0].is_ascii_uppercase()
            && code.bytes().all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_');
        if upper {
            return match claim {
                Some(claim) => format!("{code} {claim}"),
                None => code.clone(),
            };
        }
    }
    error.message.clone()
}

/// `crypto.verify(null, transcript, clientPublicKey, signature)` for an Ed25519 key in SPKI PEM.
fn verify_signature(public_key_pem: &str, message: &str, signature: &str) -> RtcResult<bool> {
    const SPKI_PREFIX: [u8; 12] = [0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00];
    let body: String = public_key_pem
        .lines()
        .map(str::trim)
        .filter(|line| !line.starts_with("-----"))
        .collect();
    let der = base64::engine::general_purpose::STANDARD
        .decode(body.as_bytes())
        .map_err(|_| RtcError::plain("Failed to read the client public key."))?;
    if der.len() != 44 || der[..12] != SPKI_PREFIX {
        return Err(RtcError::plain("The client public key is not an Ed25519 key."));
    }
    let Some(signature) = node_base64url(signature) else { return Ok(false) };
    let key = ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, &der[12..]);
    Ok(key.verify(message.as_bytes(), &signature).is_ok())
}

/// `Buffer.from(text, "base64url")`: both alphabets, other characters skipped, the end at `=`, a lone last
/// character dropped.
fn node_base64url(text: &str) -> Option<Vec<u8>> {
    let mut cleaned: String = text
        .chars()
        .take_while(|character| *character != '=')
        .filter_map(|character| match character {
            '+' => Some('-'),
            '/' => Some('_'),
            'A'..='Z' | 'a'..='z' | '0'..='9' | '-' | '_' => Some(character),
            _ => None,
        })
        .collect();
    if cleaned.len() % 4 == 1 {
        cleaned.pop();
    }
    let lenient = GeneralPurpose::new(
        &base64::alphabet::URL_SAFE,
        GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent).with_decode_allow_trailing_bits(true),
    );
    lenient.decode(cleaned.as_bytes()).ok()
}

fn host_nonce() -> String {
    use ring::rand::SecureRandom;
    let mut bytes = [0u8; 32];
    let _ = ring::rand::SystemRandom::new().fill(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

fn has(capabilities: &IndexSet<String>, name: &str) -> bool {
    capabilities.contains(name)
}

fn event_options(capabilities: &IndexSet<String>) -> EventOptions {
    EventOptions {
        preserve_semantic_tags: has(capabilities, TEAM_SEMANTIC_TAGS_CAPABILITY),
        preserve_browser_secrets: has(capabilities, BROWSER_SECRET_HANDOFF_CAPABILITY),
        browser_sign_in: has(capabilities, BROWSER_SIGN_IN_CAPABILITY),
        browser_vault_skip: has(capabilities, BROWSER_VAULT_SKIP_CAPABILITY),
        context_usage: has(capabilities, TEAM_CONTEXT_USAGE_CAPABILITY),
        background_work: has(capabilities, AGENT_BACKGROUND_WORK_CAPABILITY),
        subagent_turns: has(capabilities, AGENT_SUBAGENT_TURNS_CAPABILITY),
        usage_tertiary: has(capabilities, TEAM_USAGE_TERTIARY_CAPABILITY),
        usage_groups: has(capabilities, TEAM_USAGE_GROUPS_CAPABILITY),
        usage_read_failed: has(capabilities, TEAM_USAGE_READ_FAILED_CAPABILITY),
        agent_pending_runtime: has(capabilities, AGENT_PENDING_RUNTIME_CAPABILITY),
        queue_hold: has(capabilities, QUEUE_HOLD_CAPABILITY),
        queue_hold_sign_in: has(capabilities, QUEUE_HOLD_SIGN_IN_CAPABILITY),
        error_link: has(capabilities, AGENT_ERROR_LINK_CAPABILITY),
        ui_blocks: has(capabilities, TEAM_UI_BLOCKS_CAPABILITY),
        subagents: has(capabilities, TEAM_SUBAGENTS_CAPABILITY),
        prompt_multi_select: has(capabilities, TEAM_PROMPT_MULTI_SELECT_CAPABILITY),
        video_generation: has(capabilities, TEAM_VIDEO_GENERATION_CAPABILITY),
        memory_changes: has(capabilities, TEAM_MEMORY_CHANGES_CAPABILITY),
    }
}

/// The v2 event frame of a local Team API event for this peer (the `message` listener of `#connectLocalEvents`).
fn encode_event(capabilities: &IndexSet<String>, sequence: u64, text: &str) -> Result<String, String> {
    let event: Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
    // The project events go to a peer that has `projects-v1` (the host chose the sockets), so the phone sees a project
    // change at once.
    let channel = match codebot_team::events::projects_event(&event).map_err(|error| error.to_string())? {
        Some(projects) => Some(projects),
        None => codebot_team::events::optional_team_event(&event, has(capabilities, AGENT_TASK_UI_BLOCKS_CAPABILITY))
            .map_err(|error| error.to_string())?,
    };
    let value = match channel {
        Some(channel) => {
            let frame = json!({ "version": 2, "type": "event", "sequence": sequence, "payload": channel });
            decode_event_frame(&frame).map_err(|error| error.to_string())?.to_value()
        }
        None => {
            let options = event_options(capabilities);
            let version = if has(capabilities, TEAM_OPEN_PROVIDERS_CAPABILITY) {
                Some(Version::V8)
            } else if has(capabilities, TEAM_PI_MUSE_CAPABILITY) {
                Some(Version::V7)
            } else if has(capabilities, TEAM_CURSOR_CLINE_CAPABILITY) {
                Some(Version::V6)
            } else if has(capabilities, TEAM_LOCAL_PROVIDERS_CAPABILITY) {
                Some(Version::V5)
            } else if has(capabilities, OPENCODE_CAPABILITY) {
                Some(Version::V4)
            } else {
                None
            };
            let sequence = Value::from(sequence);
            match version {
                Some(version) => event_adapter::create_event(version, &sequence, &event, &options),
                None => event_adapter::create_v2_event(&sequence, &event, options.preserve_semantic_tags),
            }
            .map_err(|error| error.to_string())?
        }
    };
    let mut frame = encode_frame_value(&value).map_err(|error| error.to_string())?;
    if has(capabilities, TEAM_UI_BLOCK_AUTO_ANSWER_CAPABILITY) {
        frame = codec::with_ui_block_auto_answers(frame, &event)?;
    }
    if has(capabilities, TEAM_UI_BLOCK_VAULT_CAPABILITY) {
        frame = codec::with_ui_block_vault_requests(frame, &event)?;
    }
    if has(capabilities, TEAM_UI_BLOCK_LOCATION_CAPABILITY) {
        frame = codec::with_ui_block_location_requests(frame, &event)?;
    }
    if has(capabilities, SKILL_LEARNING_CAPABILITY) {
        frame = codec::with_skill_suggestion_names(frame, &event)?;
    }
    if has(capabilities, TEAM_PROMPT_DETAIL_CAPABILITY) {
        frame = codec::with_prompt_question_details(frame, &event)?;
    }
    Ok(frame)
}

fn local_events_opened(state: &mut State) {
    if std::mem::take(&mut state.events_missed) {
        state.event_reset_pending = true;
        state.sent_conversations.clear();
    }
}

fn with_conversation_changes(state: &mut State, frame: String) -> String {
    let listed = frame.contains("\"messages\"") || frame.contains("\"agents-changed\"");
    if !listed || !has(&state.peer_capabilities, CONVERSATION_CHANGES_CAPABILITY) {
        return frame;
    }
    let Ok(mut event) = serde_json::from_str::<Value>(&frame) else { return frame };
    let Some(list) = ListEvent::of(event["payload"].take()) else { return frame };
    event["payload"] = state.sent_conversations.changes(&list);
    let changes = js::stringify(&event);
    if changes.len() > MAX_JSON_FRAME_BYTES && changes.len() > frame.len() {
        state.sent_conversations.clear();
        return frame;
    }
    changes
}

/// `withBlockExtensions(capabilities, source, encoded)`.
fn with_block_extensions(capabilities: &IndexSet<String>, source: &Value, mut encoded: Value) -> Value {
    if has(capabilities, TEAM_UI_BLOCK_AUTO_ANSWER_CAPABILITY) {
        codec::add_ui_block_auto_answers(&mut encoded, source);
    }
    if has(capabilities, TEAM_UI_BLOCK_VAULT_CAPABILITY) {
        codec::add_ui_block_vault_requests(&mut encoded, source);
    }
    if has(capabilities, TEAM_UI_BLOCK_LOCATION_CAPABILITY) {
        codec::add_ui_block_location_requests(&mut encoded, source);
    }
    if has(capabilities, SKILL_LEARNING_CAPABILITY) {
        codec::add_skill_suggestion_names(&mut encoded, source);
    }
    if has(capabilities, TEAM_PROMPT_DETAIL_CAPABILITY) {
        codec::add_prompt_question_details(&mut encoded, source);
    }
    encoded
}

/// The base of the local Team API (`http://127.0.0.1:<port>`).
fn local_origin(port: u16, scheme: &str) -> String {
    format!("{scheme}://127.0.0.1:{port}")
}

/// `new URL(path, base)` and its origin check: the URL when it stays on the base origin.
fn resolve(path: &str, base: &str) -> RtcResult<url::Url> {
    let base = url::Url::parse(base).map_err(|_| RtcError::plain("Invalid URL"))?;
    base.join(path).map_err(|_| RtcError::plain("Invalid URL"))
}

impl HostPeer {
    /// `new TeamWebRtcHostPeer(options, { peerId, hostId, localApiPort })`.
    pub fn new(config: Arc<HostPeerConfig>, peer_id: &str, host_id: &str, local_api_port: u16) -> Self {
        let directory = config.transfer_directory.join(peer_directory_name(peer_id));
        let accept: Arc<Mutex<Option<std::sync::Weak<Inner>>>> = Arc::new(Mutex::new(None));
        let accept_check = accept.clone();
        let hooks = config.hooks.clone();
        let files = FileTransfer::new(
            config.bridge.clone(),
            directory,
            None,
            Box::new(move |candidate: &str| {
                let weak = accept_check.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone();
                weak.and_then(|weak| weak.upgrade()).is_some_and(|inner| {
                    let state = inner.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    state.peer_id.as_deref() == Some(candidate) && state.local_session_token.is_some()
                })
            }),
            Some(Arc::new(move || hooks.activity())),
        );
        let peer = Self(Arc::new(Inner {
            config: config.clone(),
            host_id: host_id.to_string(),
            files,
            state: Mutex::new(State {
                peer_id: Some(peer_id.to_string()),
                local_api_port: Some(local_api_port),
                next_event_sequence: 1,
                ..State::default()
            }),
            listener: Mutex::new(None),
            next_id: AtomicU64::new(1),
            operations: AtomicUsize::new(0),
            idle: Notify::new(),
            disposal: Mutex::new(None),
            desktop_queue: Mutex::new(None),
        }));
        *accept.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Arc::downgrade(&peer.0));
        let weak = Arc::downgrade(&peer.0);
        let listener = config.bridge.on(Arc::new(move |event: &BridgeEvent| {
            let Some(inner) = weak.upgrade() else { return };
            let peer = HostPeer(inner);
            match event {
                BridgeEvent::Connected { peer_id, binding } => {
                    peer.on_connected(peer_id, binding.clone());
                    peer.continue_early_sign_in(peer_id);
                }
                BridgeEvent::Data { peer_id, channel, data } => peer.on_data(peer_id, *channel, data.clone()),
                BridgeEvent::Disconnected { peer_id } => peer.on_disconnected(peer_id),
                BridgeEvent::PathLost { peer_id } => peer.on_path(peer_id, true),
                BridgeEvent::PathRestored { peer_id } => peer.on_path(peer_id, false),
                BridgeEvent::Path { peer_id, path } => peer.state().path = Some((peer_id.clone(), *path)),
                _ => {}
            }
        }));
        *peer.0.listener.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(listener);
        peer
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn next_id(&self) -> u64 {
        self.0.next_id.fetch_add(1, Ordering::Relaxed)
    }

    fn hooks(&self) -> &Arc<dyn HostHooks> {
        &self.0.config.hooks
    }

    fn bridge(&self) -> &Bridge {
        &self.0.config.bridge
    }

    fn current_peer(&self) -> Option<String> {
        self.state().peer_id.clone()
    }

    fn operation(&self) -> Operation {
        self.0.operations.fetch_add(1, Ordering::SeqCst);
        Operation(self.0.clone())
    }

    /// `#dispatch(operation)`.
    fn dispatch(&self, operation: impl std::future::Future<Output = ()> + Send + 'static) {
        let owned = self.operation();
        tokio::spawn(async move {
            let _owned = owned;
            operation.await;
        });
    }

    /// Queues a desktop or input message. One worker handles the queue in order: a task for each message could let a
    /// key run before the text that came first.
    fn enqueue_desktop(&self, data: Payload) {
        let mut queue = self.0.desktop_queue.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if queue.is_none() {
            if self.state().disposing {
                return;
            }
            let (sender, mut receiver) = mpsc::unbounded_channel::<Payload>();
            let peer = self.clone();
            tokio::spawn(async move {
                while let Some(data) = receiver.recv().await {
                    let _owned = peer.operation();
                    if peer.handle_desktop_signal(data).await.is_err() {
                        peer.close_desktop_sockets();
                    }
                }
            });
            *queue = Some(sender);
        }
        if let Some(sender) = queue.as_ref() {
            let _ = sender.send(data);
        }
    }

    /// `hasActiveTransfers()`.
    pub fn has_active_transfers(&self) -> bool {
        self.0.files.has_active_transfers()
    }

    /// `revokeSession(sessionId)`.
    pub async fn revoke_session(&self, session_id: &str) {
        let matches = {
            let state = self.state();
            state.local_session_id.as_deref() == Some(session_id)
                || state.pending_connection.as_ref().is_some_and(|(_, pending)| pending.session_id == session_id)
        };
        if !matches {
            return;
        }
        let peer_id = self.current_peer();
        let _ = self.begin_disposal();
        if let Some(peer_id) = peer_id {
            let _ = self.bridge().disconnect_peer(&peer_id).await;
        }
    }

    /// `#setPeerAuthenticated(peerId, authenticated)`.
    fn set_peer_authenticated(&self, peer_id: &str, authenticated: bool) {
        self.0.files.set_peer_authenticated(peer_id, authenticated && self.hooks().accepts_files());
        let membership = if authenticated { self.state().session_membership_id.clone() } else { None };
        self.hooks().peer_member_changed(peer_id, membership.as_deref());
    }

    /// `dispose()`: stops listening, closes the local session (without ending it), stops the file transfer and waits
    /// for every operation.
    pub async fn dispose(&self) {
        self.begin_disposal().await;
    }

    /// `#beginDisposal()`: the disposal, started once.
    fn begin_disposal(&self) -> Shared<BoxFuture<'static, ()>> {
        let mut disposal = self.0.disposal.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(existing) = disposal.as_ref() {
            return existing.clone();
        }
        if let Some(listener) = self.0.listener.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take() {
            self.bridge().off(listener);
        }
        self.close_local_session(false);
        // The worker of the desktop queue ends when its last message is handled.
        self.0.desktop_queue.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take();
        {
            let mut state = self.state();
            state.responses.clear();
            state.response_characters = 0;
            state.peer_id = None;
            state.pending_connection = None;
            state.peer_binding = None;
            state.early_sign_in = None;
            state.disposing = true;
        }
        let peer = self.clone();
        let task = tokio::spawn(async move {
            peer.0.files.stop().await;
            loop {
                let idle = peer.0.idle.notified();
                tokio::pin!(idle);
                idle.as_mut().enable();
                if peer.0.operations.load(Ordering::SeqCst) == 0 {
                    break;
                }
                idle.await;
            }
        });
        let shared = async move {
            let _ = task.await;
        }
        .boxed()
        .shared();
        *disposal = Some(shared.clone());
        shared
    }

    /// `incoming(connection)`: the Signal service announced this peer's connection.
    pub async fn incoming(&self, connection: IncomingConnection) {
        let mut state = self.state();
        if state.peer_id.is_none() || connection.host_id != self.0.host_id {
            return;
        }
        let id = self.next_id();
        if Some(&connection.session_id) == state.local_session_id.as_ref() && state.local_session_token.is_some() {
            state.pending_connection = Some((id, connection));
            return;
        }
        drop(state);
        self.close_local_session(true);
        self.state().pending_connection = Some((id, connection));
    }

    /// `#onConnected(peerId, binding)`.
    fn on_connected(&self, peer_id: &str, binding: Option<Binding>) {
        let reused = {
            let mut state = self.state();
            if state.peer_id.as_deref() != Some(peer_id) {
                return;
            }
            let id = self.next_id();
            state.peer_binding = binding.clone().map(|binding| (id, binding));
            let same_session = state.pending_connection.as_ref().is_some_and(|(_, pending)| {
                Some(&pending.session_id) == state.local_session_id.as_ref()
            });
            if !same_session || state.local_session_token.is_none() {
                return;
            }
            let same_binding = matches!((&state.session_binding, &binding), (Some(kept), Some(binding)) if kept == binding);
            if same_binding {
                state.pending_connection = None;
            }
            same_binding
        };
        if reused {
            self.set_peer_authenticated(peer_id, true);
            return;
        }
        let peer = self.clone();
        self.dispatch(async move { peer.close_local_session(false) });
    }

    /// `#onData(peerId, channel, data)`.
    fn on_data(&self, peer_id: &str, channel: Channel, data: Payload) {
        if self.state().peer_id.as_deref() != Some(peer_id) {
            return;
        }
        let auth = match (&channel, &data) {
            (Channel::Rpc, Payload::Text(text)) => decode_auth_frame(text.as_str()).ok(),
            _ => None,
        };
        let peer = self.clone();
        let peer_id = peer_id.to_string();
        match auth {
            Some(frame @ AuthFrame::Init { .. }) => {
                {
                    let mut state = self.state();
                    if state.pending_connection.is_some() && state.peer_binding.is_none() {
                        state.early_sign_in = Some(frame);
                        tracing::debug!(target: LOG, "A sign-in message came before all channels were open. It waits for them.");
                        return;
                    }
                }
                self.start_authentication(&peer_id, frame);
                return;
            }
            Some(frame @ AuthFrame::Complete { .. }) => {
                self.dispatch(async move {
                    if let Err(error) = peer.complete_authentication(&peer_id, frame).await {
                        peer.reject_authentication(&peer_id, "auth-complete", &error).await;
                    }
                });
                return;
            }
            _ => {}
        }
        if self.state().local_session_token.is_none() {
            self.dispatch(async move { peer.fail_protocol(&peer_id).await });
            return;
        }
        if matches!(channel, Channel::Desktop | Channel::Input) {
            self.enqueue_desktop(data);
            return;
        }
        let Payload::Text(text) = data else {
            if matches!(channel, Channel::Rpc | Channel::Events) {
                self.dispatch(async move { peer.fail_protocol(&peer_id).await });
            }
            return;
        };
        match channel {
            Channel::Rpc => self.dispatch(async move {
                if peer.handle_rpc(&text).await.is_err() {
                    peer.fail_protocol(&peer_id).await;
                }
            }),
            Channel::Events => self.dispatch(async move {
                if peer.handle_event_control(&text).await.is_err() {
                    peer.fail_protocol(&peer_id).await;
                }
            }),
            _ => {}
        }
    }

    fn start_authentication(&self, peer_id: &str, frame: AuthFrame) {
        let (peer, peer_id) = (self.clone(), peer_id.to_string());
        self.dispatch(async move {
            if let Err(error) = peer.handle_authentication(&peer_id, frame).await {
                peer.reject_authentication(&peer_id, "auth-init", &error).await;
            }
        });
    }

    fn continue_early_sign_in(&self, peer_id: &str) {
        let frame = {
            let mut state = self.state();
            if state.peer_id.as_deref() != Some(peer_id) {
                return;
            }
            state.early_sign_in.take()
        };
        if let Some(frame) = frame {
            self.start_authentication(peer_id, frame);
        }
    }

    /// `#onDisconnected(peerId)`.
    fn on_disconnected(&self, peer_id: &str) {
        if self.state().peer_id.as_deref() != Some(peer_id) {
            return;
        }
        self.set_peer_authenticated(peer_id, false);
        {
            let mut state = self.state();
            state.session_preparation = None;
            state.pending_connection = None;
            state.peer_binding = None;
            state.early_sign_in = None;
            state.peer_capabilities.clear();
            state.authentication_completion = None;
        }
        let peer = self.clone();
        self.dispatch(async move { peer.close_local_session(false) });
    }

    /// `#onPathLost` / `#onPathRestored`.
    fn on_path(&self, peer_id: &str, lost: bool) {
        let session = {
            let state = self.state();
            if state.peer_id.as_deref() != Some(peer_id) {
                return;
            }
            state.local_session_id.clone()
        };
        if let Some(session_id) = session {
            self.hooks().path_changed(&session_id, lost);
        }
    }

    /// `if (this.#sessionPreparation) yield* Deferred.await(this.#sessionPreparation)`.
    async fn await_preparation(&self) -> RtcResult<()> {
        let preparation = self.state().session_preparation.clone();
        match preparation {
            Some(preparation) => preparation.await,
            None => Ok(()),
        }
    }

    /// `#handleAuthentication(peerId, frame)`.
    async fn handle_authentication(&self, peer_id: &str, frame_in: AuthFrame) -> RtcResult<()> {
        let AuthFrame::Init { ticket, client_public_key, client_nonce, signature } = frame_in else {
            return Ok(());
        };
        let (pending, binding) = {
            let state = self.state();
            let ready = state.pending_connection.is_some()
                && state.peer_binding.is_some()
                && self.hooks().has_verify_client_ticket()
                && state.authentication_completion.is_none()
                && state.session_preparation.is_none();
            if !ready {
                return Err(RtcError::plain("Remote authentication is not ready."));
            }
            (state.pending_connection.clone(), state.peer_binding.clone())
        };
        let (Some((pending_id, pending)), Some((binding_id, binding))) = (pending, binding) else {
            return Err(RtcError::plain("Remote authentication is not ready."));
        };
        let claims = self.hooks().verify_client_ticket(ticket.clone()).await?;
        {
            let state = self.state();
            let unchanged = state.peer_id.as_deref() == Some(peer_id)
                && state.pending_connection.as_ref().map(|(id, _)| *id) == Some(pending_id)
                && state.peer_binding.as_ref().map(|(id, _)| *id) == Some(binding_id);
            if !unchanged {
                return Err(RtcError::plain("Remote authentication was cancelled."));
            }
        }
        if claims.host_id != self.0.host_id
            || claims.session_id != pending.session_id
            || claims.user_id != pending.user_id
            || claims.membership_id != pending.membership_id
            || claims.role != pending.role
            || claims.client_public_key != client_public_key
            || claims.session_expires_at != pending.session_expires_at as f64
        {
            return Err(RtcError::plain("The client ticket does not match the Signal connection."));
        }
        let transcript = authentication_transcript(&AuthTranscript {
            host_id: &self.0.host_id,
            session_id: &claims.session_id,
            ticket: &ticket,
            client_public_key: &client_public_key,
            client_nonce: &client_nonce,
            host_nonce: None,
            client_fingerprint: &binding.remote_fingerprint,
            host_fingerprint: &binding.local_fingerprint,
        });
        if !verify_signature(&client_public_key, &transcript, &signature)? {
            return Err(RtcError::plain("The client proof of possession is invalid."));
        }
        let nonce = host_nonce();
        let response_transcript = authentication_transcript(&AuthTranscript {
            host_id: &self.0.host_id,
            session_id: &claims.session_id,
            ticket: &ticket,
            client_public_key: &client_public_key,
            client_nonce: &client_nonce,
            host_nonce: Some(&nonce),
            client_fingerprint: &binding.remote_fingerprint,
            host_fingerprint: &binding.local_fingerprint,
        });
        self.state().authentication_completion =
            Some(Completion { claims, client_nonce: client_nonce.clone(), host_nonce: nonce.clone() });
        let signature = self
            .0
            .config
            .store
            .lock()
            .sign_remote_authentication(&response_transcript)
            .map_err(|error| RtcError::plain(error.to_string()))?;
        let ready = AuthFrame::Ready { client_nonce, host_nonce: nonce, signature };
        self.bridge().send(peer_id, Channel::Rpc, Payload::Text(frame(ready.to_value()))).await
    }

    /// `#completeAuthentication(peerId, frame)`.
    async fn complete_authentication(&self, peer_id: &str, frame_in: AuthFrame) -> RtcResult<()> {
        let AuthFrame::Complete { client_nonce, host_nonce } = frame_in else { return Ok(()) };
        let (claims, done) = {
            let mut state = self.state();
            let valid = state.authentication_completion.as_ref().is_some_and(|completion| {
                completion.client_nonce == client_nonce && completion.host_nonce == host_nonce
            }) && state.session_preparation.is_none();
            if !valid {
                return Err(RtcError::plain("The authentication completion is invalid."));
            }
            let Some(completion) = state.authentication_completion.take() else {
                return Err(RtcError::plain("The authentication completion is invalid."));
            };
            let (done, preparation) = oneshot::channel::<RtcResult<()>>();
            let preparation = preparation
                .map(|result| result.unwrap_or_else(|_| Err(RtcError::plain("The remote session did not open."))))
                .boxed()
                .shared();
            state.session_preparation = Some(preparation);
            (completion.claims, done)
        };
        let opened = self.open_incoming_session(peer_id, &claims);
        let _ = done.send(opened.clone());
        // A failed preparation stays until the failure closes the session (TS leaves the failed deferred too).
        opened?;
        self.state().session_preparation = None;
        let binding = {
            let state = self.state();
            if state.local_session_token.is_none() {
                return Err(RtcError::plain("The remote session did not open."));
            }
            match &state.peer_binding {
                Some((_, binding)) => binding.clone(),
                None => return Err(RtcError::plain("The WebRTC fingerprint binding is unavailable.")),
            }
        };
        self.state().session_binding = Some(binding);
        self.set_peer_authenticated(peer_id, true);
        let confirmed = AuthFrame::Confirmed { client_nonce, host_nonce };
        self.bridge().send(peer_id, Channel::Rpc, Payload::Text(frame(confirmed.to_value()))).await?;
        self.state().pending_connection = None;
        Ok(())
    }

    /// `#openIncomingSession(peerId, connection)`.
    fn open_incoming_session(&self, peer_id: &str, claims: &VerifiedTicket) -> RtcResult<()> {
        let expires_at = {
            let mut state = self.state();
            if state.peer_id.as_deref() != Some(peer_id) {
                return Ok(());
            }
            if state.local_session_id.as_deref() == Some(&claims.session_id) && state.local_session_token.is_some() {
                return Ok(());
            }
            state.events.clear();
            state.event_characters = 0;
            state.responses.clear();
            state.response_characters = 0;
            state.next_event_sequence = 1;
            state.events_sent_through = 0;
            state.event_reset_pending = false;
            state.events_missed = false;
            state.sent_conversations.clear();
            (claims.session_expires_at * 1_000.0) as i64
        };
        if expires_at <= now_ms() {
            return Ok(());
        }
        let role = match claims.role {
            Role::Owner => codebot_team::auth::TeamRole::Owner,
            Role::Admin => codebot_team::auth::TeamRole::Admin,
            Role::Member => codebot_team::auth::TeamRole::Member,
        };
        let session = self
            .0
            .config
            .store
            .lock()
            .open_remote_session(RemoteSessionInput {
                session_id: claims.session_id.clone(),
                membership_id: claims.membership_id.clone(),
                user_id: claims.user_id.clone(),
                role,
                expires_at: Some(expires_at),
            })
            .map_err(|error| RtcError::plain(error.to_string()))?;
        {
            let mut state = self.state();
            state.local_session_token = Some(session.session_token);
            state.local_session_id = Some(claims.session_id.clone());
            state.session_membership_id = Some(claims.membership_id.clone());
        }
        self.schedule_session_expiration(expires_at);
        self.hooks().member_connected(&claims.membership_id, claims.role);
        Ok(())
    }

    /// `#scheduleSessionExpiration(expiresAt)`.
    fn schedule_session_expiration(&self, expires_at: i64) {
        let remaining = expires_at - now_ms();
        if remaining <= 0 {
            let peer = self.clone();
            self.dispatch(async move { peer.close_local_session(true) });
            return;
        }
        let weak = Arc::downgrade(&self.0);
        let timer = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(remaining as u64)).await;
            if let Some(inner) = weak.upgrade() {
                let peer = HostPeer(inner);
                peer.state().session_expiration_timer = None;
                peer.close_local_session(true);
            }
        });
        if let Some(old) = self.state().session_expiration_timer.replace(timer.abort_handle()) {
            old.abort();
        }
    }

    /// `#handleRpc(data)`.
    async fn handle_rpc(&self, data: &str) -> RtcResult<()> {
        self.await_preparation().await?;
        let Some(peer_id) = self.current_peer() else { return Ok(()) };
        let request = match decode_rpc_frame(data) {
            Ok(request @ RpcFrame::Request { .. }) => request,
            _ => return Err(RtcError::plain("The client sent an invalid RPC frame.")),
        };
        let RpcFrame::Request { request_id, operation, payload } = request else { return Ok(()) };
        let cached = self.state().responses.get(&request_id).cloned();
        if let Some(cached) = cached {
            return self.bridge().send(&peer_id, Channel::Rpc, Payload::Text(cached)).await;
        }
        let session_id = self.state().local_session_id.clone();
        let key = format!("{}\0{request_id}", session_id.as_deref().unwrap_or("null"));
        let response = {
            let mut state = self.state();
            match state.responses_in_flight.get(&key) {
                Some((_, response)) => response.clone(),
                None => {
                    let id = self.next_id();
                    let peer = self.clone();
                    let (request_id, operation, payload, session) =
                        (request_id.clone(), operation.clone(), payload.clone(), session_id.clone());
                    let owned = self.operation();
                    let task = tokio::spawn(async move {
                        let _owned = owned;
                        let read = is_read_request(&operation, &payload);
                        let response = peer.create_rpc_response(&request_id, &operation, &payload).await?;
                        let response = encode_rpc_response(&response);
                        if peer.state().local_session_id == session && !read {
                            peer.keep_response(&request_id, &response);
                        }
                        Ok(response)
                    });
                    let cleanup = self.clone();
                    let cleanup_key = key.clone();
                    let shared = async move {
                        let result = task.await.unwrap_or_else(|error| Err(RtcError::plain(error.to_string())));
                        let mut state = cleanup.state();
                        if state.responses_in_flight.get(&cleanup_key).is_some_and(|(known, _)| *known == id) {
                            state.responses_in_flight.remove(&cleanup_key);
                        }
                        result
                    }
                    .boxed()
                    .shared();
                    state.responses_in_flight.insert(key.clone(), (id, shared.clone()));
                    let runner = shared.clone();
                    tokio::spawn(async move {
                        let _ = runner.await;
                    });
                    shared
                }
            }
        };
        let response = response.await?;
        {
            let state = self.state();
            if state.peer_id.as_deref() != Some(&peer_id) || state.local_session_id != session_id {
                return Ok(());
            }
        }
        self.bridge().send(&peer_id, Channel::Rpc, Payload::Text(response)).await
    }

    /// `#keepResponse(requestId, response)`.
    fn keep_response(&self, request_id: &str, response: &str) {
        let mut state = self.state();
        if let Some(old) = state.responses.shift_remove(request_id) {
            state.response_characters -= js::utf16_len(&old);
        }
        state.responses.insert(request_id.to_string(), response.to_string());
        state.response_characters += js::utf16_len(response);
        loop {
            let Some((oldest, _)) = state.responses.first() else { return };
            if oldest == request_id
                || (state.responses.len() <= MAXIMUM_KEPT_RESPONSES
                    && state.response_characters <= MAXIMUM_KEPT_RESPONSE_CHARACTERS)
            {
                return;
            }
            if let Some((_, removed)) = state.responses.shift_remove_index(0) {
                state.response_characters -= js::utf16_len(&removed);
            }
        }
    }

    /// `#createRpcResponse(request)`: the response frame, or the error frame of a failed request.
    async fn create_rpc_response(&self, request_id: &str, operation: &str, payload: &Value) -> RtcResult<RpcFrame> {
        let result = async {
            let request = if operation == "http.request" { http_request(payload) } else { None };
            let Some(request) = request else {
                return Err(gateway(400, "unsupported_operation", "The Team API operation is not supported."));
            };
            let result = self.dispatch_http(request).await?;
            decode_rpc_frame(&json!({ "version": 2, "type": "response", "requestId": request_id, "result": result }))
                .map_err(|error| RtcError::plain(error.to_string()))
        }
        .await;
        let error = match result {
            Ok(frame) => return Ok(frame),
            Err(error) => error,
        };
        let (status, code) = match &error.kind {
            ErrorKind::Gateway { status, code } => (*status, code.clone()),
            ErrorKind::FileTooLarge => (413, "file_too_large".to_string()),
            _ => (500, "host_error".to_string()),
        };
        decode_rpc_frame(&json!({
            "version": 2,
            "type": "response",
            "requestId": request_id,
            "error": { "code": code, "message": error.message, "retryable": status >= 500, "status": status },
        }))
        .map_err(|error| RtcError::plain(error.to_string()))
    }

    /// `#dispatchHttpEffect(input)`.
    async fn dispatch_http(&self, input: HttpRequest) -> RtcResult<Value> {
        let (port, token, peer_id) = {
            let state = self.state();
            (state.local_api_port, state.local_session_token.clone(), state.peer_id.clone())
        };
        let (Some(port), Some(_)) = (port, token) else {
            return Err(gateway(401, "remote_session_missing", texts::text("error.remote.sessionNotReady")));
        };
        let origin = local_origin(port, "http");
        let url = resolve(&input.path, &origin)?;
        if url.origin().ascii_serialization() != origin || !url.path().starts_with("/v1/") {
            return Err(gateway(400, "invalid_operation_path", "The Team API path is invalid."));
        }
        let Some(peer_id) = peer_id else {
            return Err(gateway(503, "remote_disconnected", texts::text("error.remote.peerDisconnected")));
        };
        let baseline = input
            .capabilities
            .as_ref()
            .is_some_and(|capabilities| capabilities.iter().any(|name| name == TEAM_CAPABILITY_BASELINE_CAPABILITY));
        let lists = if baseline {
            let capabilities = Value::from(input.capabilities.clone().unwrap_or_default());
            let absent = Value::from(input.absent.clone().unwrap_or_default());
            match read_capability_lists_v10(&capabilities, &absent) {
                Some(lists) => Some(lists),
                None => return Err(gateway(400, "protocol_error", "Invalid Team API protocol headers.")),
            }
        } else {
            None
        };
        let peer_capabilities: IndexSet<String> = match &lists {
            Some(lists) => expand_capabilities_v10(lists).into_iter().collect(),
            None => input.capabilities.clone().unwrap_or_default().into_iter().collect(),
        };
        let Some(protocol) = web_rtc_peer_protocol(&peer_capabilities) else {
            return Err(gateway(426, "client_update_required", texts::text("error.team.clientUpdateRequired")));
        };
        let changed = {
            let mut state = self.state();
            let changed = peer_capabilities.len() != state.peer_capabilities.len()
                || peer_capabilities.iter().any(|name| !state.peer_capabilities.contains(name));
            state.peer_capabilities = peer_capabilities.clone();
            changed
        };
        if changed {
            self.send_agent_event_scope();
        }
        let context = Forward { url, peer_id: peer_id.clone(), peer_capabilities, protocol };
        match input.body_transfer_id.clone().filter(|transfer_id| !transfer_id.is_empty()) {
            Some(transfer_id) => {
                let peer = self.clone();
                self.0
                    .files
                    .use_received(&peer_id, &transfer_id, move |uploaded| async move {
                        peer.forward_http(&input, &context, Some(uploaded)).await
                    })
                    .await
            }
            None => self.forward_http(&input, &context, None).await,
        }
    }

    /// `#forwardHttpEffect(input, request, uploaded)`.
    async fn forward_http(&self, input: &HttpRequest, context: &Forward, uploaded: Option<ReceivedFile>) -> RtcResult<Value> {
        let capabilities = &context.peer_capabilities;
        let side_route = team_side_route_codec(&input.path);
        let preserve_semantic_tags = has(capabilities, TEAM_SEMANTIC_TAGS_CAPABILITY);
        let body: Option<RequestBody> = if input.method == "GET" {
            None
        } else if let Some(uploaded) = &uploaded {
            let file = tokio::fs::File::open(&uploaded.path).await.map_err(|error| RtcError::plain(error.to_string()))?;
            let frames = file_stream(file).map_ok(|chunk| Frame::data(Bytes::from(chunk)));
            Some(StreamBody::new(frames).boxed_unsync())
        } else if input.body.is_null() {
            None
        } else {
            let text = if let Some(side) = &side_route {
                let options = SideOptions {
                    channel_isolation: has(capabilities, CHANNEL_ISOLATION_CAPABILITY),
                    channel_picture: has(capabilities, CHANNEL_PICTURE_CAPABILITY),
                    channel_browser: has(capabilities, CHANNEL_BROWSER_CAPABILITY),
                    provider_many_accounts: has(capabilities, PROVIDER_MANY_ACCOUNTS_CAPABILITY),
                    group_chat: has(capabilities, GROUP_CHAT_CAPABILITY),
                    ..SideOptions::default()
                };
                let request = side
                    .request(&input.path, &input.body, &options)
                    .map_err(|error| codec_failure(true, &input.method, &input.path, &error.to_string()))?;
                js::stringify(&request)
            } else {
                let options = RequestOptions {
                    preserve_semantic_tags,
                    agent_create_model: has(capabilities, TEAM_AGENT_CREATE_MODEL_CAPABILITY),
                };
                let (method, path, body) = (input.method.as_str(), input.path.as_str(), &input.body);
                let decoded = match context.protocol {
                    9.. => v9_webrtc_decode_request(method, path, body, &options),
                    8 => V8.webrtc_decode_request(method, path, body, &options),
                    7 => V7.webrtc_decode_request(method, path, body, &options),
                    6 => V6.webrtc_decode_request(method, path, body, &options),
                    5 => V5.webrtc_decode_request(method, path, body, &options),
                    _ => V4.webrtc_decode_request(method, path, body, &options),
                }
                .map_err(|error| codec_failure(true, method, path, &error.to_string()))?;
                let current_keys_on_wire = (method == "POST" && path == BROWSER_SECRET_RESPONSE_PATH)
                    || codebot_team::routes::is_agent_profile_route(method, path);
                match &decoded {
                    Value::Object(object) if !current_keys_on_wire => js::stringify(&Value::Object(
                        codebot_team::v1_adapter::to_wire_agent_keys_object_for_path(path, object),
                    )),
                    _ => js::stringify(&decoded),
                }
            };
            Some(Full::new(Bytes::from(text)).map_err(|never| match never {}).boxed_unsync())
        };
        let current_capabilities: Vec<String> = self.state().peer_capabilities.iter().cloned().collect();
        let (forwarded, absent) = if context.protocol >= TEAM_PROTOCOL_V10 {
            let lists = encode_capabilities_v10(&current_capabilities);
            (lists.capabilities, lists.absent)
        } else {
            (current_capabilities, Vec::new())
        };
        let (token, session_id) = {
            let state = self.state();
            (state.local_session_token.clone().unwrap_or_default(), state.local_session_id.clone())
        };
        let content_type = uploaded
            .as_ref()
            .map(|file| file.mime_type.clone())
            .or_else(|| input.content_type.clone())
            .unwrap_or_else(|| "application/json".into());
        let mut headers = vec![
            ("Authorization", format!("Bearer {token}")),
            ("Content-Type", content_type),
            ("CodeBot-Protocol-Version", context.protocol.to_string()),
            ("CodeBot-App-Version", self.0.config.app_version.clone()),
            ("CodeBot-Capabilities", forwarded.join(",")),
        ];
        if !absent.is_empty() {
            headers.push(("CodeBot-Absent-Capabilities", absent.join(",")));
        }
        if let Some(session_id) = &session_id {
            headers.push(("X-CodeBot-WebRTC-Session", session_id.clone()));
        }
        if let Some(uploaded) = &uploaded {
            headers.push(("Content-Length", uploaded.size.to_string()));
        }
        let response = local_fetch(&context.url, &input.method, &headers, body).await?;
        let status = response.status().as_u16();
        let header = |name: &str| response.headers().get(name).and_then(|value| value.to_str().ok()).map(str::to_string);
        let content_type = header("content-type").unwrap_or_default();
        let disposition = header("content-disposition");
        let is_file = disposition.as_deref().is_some_and(|value| value.starts_with("attachment;"));
        let json_body = content_type.contains("json") && !is_file;
        let response_body = response.into_body();
        let (body, response_body): (Value, Option<Incoming>) = if status == 204 {
            (json!({}), Some(response_body))
        } else if json_body {
            let bytes = response_body.collect().await.map_err(|_| RtcError::plain("terminated"))?.to_bytes();
            (parse_json_body(&bytes)?, None)
        } else {
            (Value::Null, Some(response_body))
        };
        if !(200..300).contains(&status) {
            let record = body.as_object();
            let code = record.and_then(|record| record.get("code")).and_then(Value::as_str).unwrap_or("team_api_error");
            let message = record
                .and_then(|record| record.get("error"))
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| format!("The host returned {status}."));
            return Err(gateway(status, code, message));
        }
        if status != 204 && (is_file || !content_type.contains("json")) {
            let name = codec::content_disposition_file_name(disposition.as_deref(), "remote-file");
            let mime_type = if content_type.is_empty() { "application/octet-stream".to_string() } else { content_type };
            let Some(response_body) = response_body else { return Err(RtcError::plain("terminated")) };
            let stream = BodyStream::new(response_body).filter_map(|frame| async move {
                match frame {
                    Ok(frame) => frame.into_data().ok().map(|bytes| Ok(bytes.to_vec())),
                    Err(_) => Some(Err("terminated".to_string())),
                }
            });
            let (transfer_id, size) = self.0.files.send_stream(&context.peer_id, &name, &mime_type, stream.boxed()).await?;
            return Ok(json!({
                "status": status,
                "body": null,
                "file": { "transferId": transfer_id, "name": name, "mimeType": mime_type, "size": size },
            }));
        }
        let side = SideOptions {
            history_extent: has(capabilities, TEAM_HISTORY_EXTENT_CAPABILITY),
            channel_attention: has(capabilities, TEAM_CHANNEL_ATTENTION_CAPABILITY),
            agent_task_ui_blocks: has(capabilities, AGENT_TASK_UI_BLOCKS_CAPABILITY),
            channel_isolation: has(capabilities, CHANNEL_ISOLATION_CAPABILITY),
            channel_picture: has(capabilities, CHANNEL_PICTURE_CAPABILITY),
            channel_browser: has(capabilities, CHANNEL_BROWSER_CAPABILITY),
            channel_seen_subtasks: has(capabilities, CHANNEL_SEEN_SUBTASKS_CAPABILITY),
            channel_task_waits: has(capabilities, CHANNEL_TASK_WAITS_CAPABILITY),
            mcp_many_servers: has(capabilities, MCP_MANY_SERVERS_CAPABILITY),
            provider_many_accounts: has(capabilities, PROVIDER_MANY_ACCOUNTS_CAPABILITY),
            provider_account_usage_details: has(capabilities, PROVIDER_ACCOUNT_USAGE_DETAILS_CAPABILITY),
            routine_results_whatsapp: has(capabilities, ROUTINE_RESULTS_WHATSAPP_CAPABILITY),
            storage_workflow_files: has(capabilities, STORAGE_WORKFLOW_FILES_CAPABILITY),
            group_chat: has(capabilities, GROUP_CHAT_CAPABILITY),
        };
        let response_options = ResponseOptions {
            preserve_semantic_tags,
            history_extent: side.history_extent,
            ui_blocks: has(capabilities, TEAM_UI_BLOCKS_CAPABILITY),
            subagents: has(capabilities, TEAM_SUBAGENTS_CAPABILITY),
            prompt_multi_select: has(capabilities, TEAM_PROMPT_MULTI_SELECT_CAPABILITY),
            video_generation: has(capabilities, TEAM_VIDEO_GENERATION_CAPABILITY),
            usage_tertiary: has(capabilities, TEAM_USAGE_TERTIARY_CAPABILITY),
            usage_groups: has(capabilities, TEAM_USAGE_GROUPS_CAPABILITY),
            usage_read_failed: has(capabilities, TEAM_USAGE_READ_FAILED_CAPABILITY),
            agent_pending_runtime: has(capabilities, AGENT_PENDING_RUNTIME_CAPABILITY),
            memory_changes: has(capabilities, TEAM_MEMORY_CHANGES_CAPABILITY),
            queue_hold: has(capabilities, QUEUE_HOLD_CAPABILITY),
            queue_hold_sign_in: has(capabilities, QUEUE_HOLD_SIGN_IN_CAPABILITY),
        };
        let (method, path) = (input.method.as_str(), input.path.as_str());
        let encoded = if let Some(side_route) = &side_route {
            side_route.response(path, status, &body, &side)
        } else if context.protocol >= TEAM_PROTOCOL_V10 && is_compatibility_read(method, path, status) {
            decode_support_v10(&body).map(|support| support.to_value())
        } else if has(capabilities, TEAM_LONG_CAPABILITY_LISTS_CAPABILITY) && is_compatibility_read(method, path, status) {
            decode_support_v9(&body).map(|support| support.to_value())
        } else {
            match context.protocol {
                8.. => V8.webrtc_encode_response(method, path, status, &body, &response_options),
                7 => V7.webrtc_encode_response(method, path, status, &body, &response_options),
                6 => V6.webrtc_encode_response(method, path, status, &body, &response_options),
                5 => V5.webrtc_encode_response(method, path, status, &body, &response_options),
                _ => V4.webrtc_encode_response(method, path, status, &body, &response_options),
            }
        }
        .map_err(|error| codec_failure(false, method, path, &error.to_string()))?;
        Ok(json!({ "status": status, "body": with_block_extensions(capabilities, &body, encoded) }))
    }

    /// `#connectLocalEvents(token)`.
    fn connect_local_events(&self, token: String) {
        let generation = self.next_id();
        let (out, receiver) = mpsc::unbounded_channel();
        let open = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let port = {
            let mut state = self.state();
            let Some(port) = state.local_api_port else { return };
            if let Some(old) = state.events_socket.take() {
                let _ = old.out.send(Outgoing::Close(None));
                state.events_missed = true;
            }
            state.events_socket = Some(EventsSocket { generation, out, open: open.clone() });
            port
        };
        let peer = self.clone();
        tokio::spawn(async move { peer.run_events_socket(generation, port, token, receiver, open).await });
    }

    async fn run_events_socket(
        &self,
        generation: u64,
        port: u16,
        token: String,
        mut out: mpsc::UnboundedReceiver<Outgoing>,
        open: Arc<std::sync::atomic::AtomicBool>,
    ) {
        let url = format!("ws://127.0.0.1:{port}{EVENTS_PATH}");
        let connected = async {
            let mut request = url.into_client_request().map_err(|error| error.to_string())?;
            // `ws` joins the protocols with "," (no space).
            let protocols = format!("{},codebot-token.{token}", codebot_team::capabilities::TEAM_PROTOCOL_V1_WEBSOCKET);
            request
                .headers_mut()
                .insert("Sec-WebSocket-Protocol", protocols.parse().map_err(|_| "Invalid token.".to_string())?);
            tokio_tungstenite::connect_async(request).await.map_err(|error| error.to_string())
        };
        let socket = wait_connected(connected, &mut out).await;
        if let Some((mut socket, _)) = socket {
            let current = self.state().events_socket.as_ref().is_some_and(|socket| socket.generation == generation);
            if current {
                open.store(true, Ordering::SeqCst);
                {
                    let mut state = self.state();
                    state.events_reconnect_attempts = 0;
                    local_events_opened(&mut state);
                }
                self.send_agent_event_scope();
            }
            loop {
                tokio::select! {
                    message = socket.next() => match message {
                        Some(Ok(Message::Text(text))) => self.on_local_event(text.as_str()),
                        Some(Ok(Message::Binary(_) | Message::Ping(_) | Message::Pong(_) | Message::Frame(_))) => {}
                        Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                    },
                    command = out.recv() => match command {
                        Some(Outgoing::Text(text)) => {
                            let _ = socket.send(Message::text(text)).await;
                        }
                        Some(Outgoing::Binary(bytes)) => {
                            let _ = socket.send(Message::binary(bytes)).await;
                        }
                        Some(Outgoing::Close(_)) | None => {
                            let _ = socket.close(None).await;
                            break;
                        }
                    },
                }
            }
            open.store(false, Ordering::SeqCst);
        }
        let reconnect = {
            let mut state = self.state();
            if state.events_socket.as_ref().is_some_and(|socket| socket.generation == generation) {
                state.events_socket = None;
                state.events_missed = true;
                true
            } else {
                false
            }
        };
        if reconnect {
            self.schedule_local_events_reconnect();
        }
    }

    /// The `message` listener of the local events socket.
    fn on_local_event(&self, text: &str) {
        let send = {
            let mut state = self.state();
            if state.peer_id.is_none() {
                return;
            }
            let Ok(frame) = encode_event(&state.peer_capabilities, state.next_event_sequence, text) else { return };
            let sequence = state.next_event_sequence;
            state.next_event_sequence += 1;
            let characters = js::utf16_len(&frame);
            if state.events.len() >= MAXIMUM_BUFFERED_EVENTS
                || state.event_characters + characters > MAXIMUM_BUFFERED_EVENT_CHARACTERS
            {
                state.events.clear();
                state.event_characters = 0;
            }
            state.events.insert(sequence, frame);
            state.event_characters += characters;
            match state.local_session_id.clone() {
                Some(session_id) if state.event_sender.as_ref() != Some(&session_id) => {
                    state.event_sender = Some(session_id.clone());
                    Some(session_id)
                }
                _ => None,
            }
        };
        if let Some(session_id) = send {
            let peer = self.clone();
            self.dispatch(async move { peer.send_events(&session_id).await });
        }
    }

    /// `#sendAgentEventScope()`.
    fn send_agent_event_scope(&self) {
        let state = self.state();
        let Some(socket) = &state.events_socket else { return };
        if !socket.open.load(Ordering::SeqCst) {
            return;
        }
        let _ = socket.out.send(Outgoing::Text(agent_event_scope(&state.peer_capabilities)));
    }

    /// `#scheduleLocalEventsReconnect()`.
    fn schedule_local_events_reconnect(&self) {
        let delay = {
            let mut state = self.state();
            if state.events_reconnect_timer.is_some()
                || state.local_session_token.is_none()
                || state.local_session_id.is_none()
                || state.peer_id.is_none()
            {
                return;
            }
            let attempts = state.events_reconnect_attempts;
            state.events_reconnect_attempts += 1;
            10_000u64.min(250u64.saturating_mul(1u64 << attempts.min(20)))
        };
        let weak = Arc::downgrade(&self.0);
        let timer = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(delay)).await;
            let Some(inner) = weak.upgrade() else { return };
            let peer = HostPeer(inner);
            let token = {
                let mut state = peer.state();
                state.events_reconnect_timer = None;
                state.local_session_token.clone()
            };
            if let Some(token) = token {
                peer.connect_local_events(token);
            }
        });
        self.state().events_reconnect_timer = Some(timer.abort_handle());
    }

    /// `#handleEventControl(data)`.
    async fn handle_event_control(&self, data: &str) -> RtcResult<()> {
        self.await_preparation().await?;
        let frame = decode_event_frame(data).map_err(|error| RtcError::plain(error.to_string()))?;
        let token = {
            let state = self.state();
            if state.events_socket.is_none() { state.local_session_token.clone() } else { None }
        };
        if let Some(token) = token {
            self.connect_local_events(token);
        }
        match frame {
            EventFrame::Control(_) => {
                let control = frame.to_value().get("control").cloned().unwrap_or(Value::Null);
                let state = self.state();
                if let Some(socket) = &state.events_socket
                    && socket.open.load(Ordering::SeqCst)
                {
                    let _ = socket.out.send(Outgoing::Text(js::stringify(&control)));
                }
                Ok(())
            }
            EventFrame::Ack { .. } => Ok(()),
            _ => Err(RtcError::plain("The event frame is not client control data.")),
        }
    }

    /// `#sendEvents(sessionId)`.
    async fn send_events(&self, session_id: &str) {
        loop {
            let step = {
                let mut state = self.state();
                if state.local_session_id.as_deref() != Some(session_id) {
                    break;
                }
                let Some(peer_id) = state.peer_id.clone() else { break };
                let sequence = state.events_sent_through + 1;
                if sequence >= state.next_event_sequence {
                    break;
                }
                state.events_sent_through = sequence;
                let frame = state.events.remove(&sequence);
                if let Some(frame) = &frame {
                    state.event_characters -= js::utf16_len(frame);
                }
                let Some(frame) = frame else {
                    state.event_reset_pending = true;
                    continue;
                };
                let reset = if state.event_reset_pending {
                    if sequence + 1 < state.next_event_sequence {
                        continue;
                    }
                    true
                } else {
                    false
                };
                if reset {
                    state.event_reset_pending = false;
                    state.sent_conversations.clear();
                }
                let frame = with_conversation_changes(&mut state, frame);
                (peer_id, sequence, frame, reset)
            };
            let (peer_id, sequence, frame_text, reset) = step;
            if reset {
                let reset_frame = frame(json!({ "version": 2, "type": "event-reset", "nextSequence": sequence }));
                if self.bridge().send(&peer_id, Channel::Events, Payload::Text(reset_frame)).await.is_err() {
                    let mut state = self.state();
                    if state.local_session_id.as_deref() != Some(session_id) {
                        break;
                    }
                    state.event_reset_pending = true;
                    state.sent_conversations.clear();
                    continue;
                }
                if self.state().local_session_id.as_deref() != Some(session_id) {
                    break;
                }
            }
            let sent = self.bridge().send(&peer_id, Channel::Events, Payload::Text(frame_text)).await.is_ok();
            let mut state = self.state();
            if state.local_session_id.as_deref() != Some(session_id) {
                break;
            }
            if !sent {
                state.event_reset_pending = true;
                state.sent_conversations.clear();
            }
        }
        let mut state = self.state();
        if state.event_sender.as_deref() == Some(session_id) {
            state.event_sender = None;
        }
    }

    /// `#rejectAuthentication(peerId, step, cause)`.
    async fn reject_authentication(&self, peer_id: &str, step: &str, error: &RtcError) {
        if self.current_peer().as_deref() != Some(peer_id) {
            return;
        }
        tracing::warn!(
            target: LOG,
            "A remote client did not pass the {step} sign-in step ({}). The server closed the connection.",
            authentication_failure_reason(error)
        );
        self.fail_protocol(peer_id).await;
    }

    /// `#failProtocol(peerId)`.
    async fn fail_protocol(&self, peer_id: &str) {
        if self.current_peer().as_deref() != Some(peer_id) {
            return;
        }
        self.set_peer_authenticated(peer_id, false);
        self.close_local_session(true);
        let _ = self.bridge().disconnect_peer(peer_id).await;
    }

    /// `#handleDesktopSignal(data)`.
    async fn handle_desktop_signal(&self, data: Payload) -> RtcResult<()> {
        self.await_preparation().await?;
        let (peer_id, port) = {
            let state = self.state();
            match (&state.peer_id, state.local_api_port, &state.local_session_id) {
                (Some(peer_id), Some(port), Some(_)) => (peer_id.clone(), port),
                _ => return Ok(()),
            }
        };
        let text = match data {
            Payload::Binary(bytes) => {
                let (stream_id, bytes) = codec::decode_desktop_binary(&bytes).map_err(RtcError::plain)?;
                let state = self.state();
                if let Some(socket) = state.desktop_sockets.get(&stream_id)
                    && socket.open.load(Ordering::SeqCst)
                {
                    let _ = socket.out.send(Outgoing::Binary(bytes));
                }
                return Ok(());
            }
            Payload::Text(text) => text,
        };
        let control = codec::decode_desktop_control(&text).map_err(RtcError::plain)?;
        match control {
            DesktopControl::Open { stream_id, path } => self.open_desktop_socket(&peer_id, port, &stream_id, &path).await,
            DesktopControl::Text { stream_id, data } => {
                let state = self.state();
                if let Some(socket) = state.desktop_sockets.get(&stream_id)
                    && socket.open.load(Ordering::SeqCst)
                {
                    let _ = socket.out.send(Outgoing::Text(data));
                }
                Ok(())
            }
            DesktopControl::Close { stream_id, code, reason } => {
                let state = self.state();
                if let Some(socket) = state.desktop_sockets.get(&stream_id) {
                    let code = codec::sendable_close_code(code);
                    let _ = socket.out.send(Outgoing::Close(Some((code, reason.unwrap_or_default()))));
                }
                Ok(())
            }
            DesktopControl::Opened { .. } | DesktopControl::Error { .. } => Ok(()),
        }
    }

    /// `#openDesktopSocket(peerId, streamId, path)`.
    async fn open_desktop_socket(&self, peer_id: &str, port: u16, stream_id: &str, path: &str) -> RtcResult<()> {
        let origin = local_origin(port, "ws");
        let url = resolve(path, &origin)?;
        let allowed = url.origin().ascii_serialization() == origin
            && (codec::is_remote_screen_stream(url.path()) || codec::browser_view_stream_session_id(url.path()).is_some());
        if !allowed || self.state().desktop_sockets.len() >= MAXIMUM_DESKTOP_STREAMS {
            let message = if allowed {
                texts::text("error.remote.tooManyStreams")
            } else {
                "The remote desktop signal path is invalid.".to_string()
            };
            let error = codec::encode_desktop_control(&DesktopControl::Error { stream_id: stream_id.into(), message });
            let _ = self.bridge().send(peer_id, Channel::Desktop, Payload::Text(error)).await;
            return Ok(());
        }
        self.close_desktop_socket(stream_id);
        let session_id = self.state().local_session_id.clone().unwrap_or_default();
        let generation = self.next_id();
        let (out, receiver) = mpsc::unbounded_channel();
        let open = Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.state()
            .desktop_sockets
            .insert(stream_id.to_string(), DesktopSocket { generation, out, open: open.clone() });
        let peer = self.clone();
        let (peer_id, stream_id) = (peer_id.to_string(), stream_id.to_string());
        tokio::spawn(async move {
            peer.run_desktop_socket(peer_id, stream_id, generation, url, session_id, receiver, open).await;
        });
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_desktop_socket(
        &self,
        peer_id: String,
        stream_id: String,
        generation: u64,
        url: url::Url,
        session_id: String,
        mut out: mpsc::UnboundedReceiver<Outgoing>,
        open: Arc<std::sync::atomic::AtomicBool>,
    ) {
        let current = |peer: &HostPeer| {
            peer.state().desktop_sockets.get(&stream_id).is_some_and(|socket| socket.generation == generation)
        };
        let connected = async {
            let mut request = url.as_str().into_client_request().map_err(|error| error.to_string())?;
            request.headers_mut().insert(
                "X-CodeBot-WebRTC-Session",
                session_id.parse().map_err(|_| "Invalid session.".to_string())?,
            );
            let path = self.state().path.as_ref().filter(|(peer, _)| *peer == peer_id).map(|(_, path)| path.as_str());
            if let Some(path) = path.and_then(|path| path.parse().ok()) {
                request.headers_mut().insert("X-CodeBot-WebRTC-Path", path);
            }
            tokio_tungstenite::connect_async(request).await.map_err(|error| error.to_string())
        };
        let mut close_code: u16 = 1006;
        let mut close_reason = String::new();
        let socket = wait_connected(connected, &mut out).await;
        match socket {
            None => {
                self.send_recoverable(
                    &peer_id,
                    codec::encode_desktop_control(&DesktopControl::Error {
                        stream_id: stream_id.clone(),
                        message: texts::text("error.remote.streamSocketFailed"),
                    }),
                );
            }
            Some((mut socket, _)) => {
                open.store(true, Ordering::SeqCst);
                self.send_recoverable(
                    &peer_id,
                    codec::encode_desktop_control(&DesktopControl::Opened { stream_id: stream_id.clone() }),
                );
                loop {
                    tokio::select! {
                        message = socket.next() => match message {
                            Some(Ok(Message::Text(text))) => {
                                if current(self) {
                                    self.send_recoverable(&peer_id, codec::encode_desktop_control(&DesktopControl::Text {
                                        stream_id: stream_id.clone(),
                                        data: text.to_string(),
                                    }));
                                }
                            }
                            Some(Ok(Message::Binary(bytes))) => {
                                if current(self) && let Ok(frame) = codec::encode_desktop_binary(&stream_id, &bytes) {
                                    self.send_recoverable_binary(&peer_id, frame);
                                }
                            }
                            Some(Ok(Message::Close(frame))) => {
                                match frame {
                                    Some(frame) => {
                                        close_code = u16::from(frame.code);
                                        close_reason = frame.reason.to_string();
                                    }
                                    None => close_code = 1005,
                                }
                                // Finish the close handshake.
                                while let Some(Ok(_)) = socket.next().await {}
                                break;
                            }
                            Some(Ok(_)) => {}
                            Some(Err(error)) => {
                                if emits_error(&error) {
                                    self.send_recoverable(&peer_id, codec::encode_desktop_control(&DesktopControl::Error {
                                        stream_id: stream_id.clone(),
                                        message: texts::text("error.remote.streamSocketFailed"),
                                    }));
                                }
                                break;
                            }
                            None => break,
                        },
                        command = out.recv() => match command {
                            Some(Outgoing::Text(text)) => {
                                let _ = socket.send(Message::text(text)).await;
                            }
                            Some(Outgoing::Binary(bytes)) => {
                                let _ = socket.send(Message::binary(bytes)).await;
                            }
                            Some(Outgoing::Close(frame)) => {
                                let frame = frame.map(|(code, reason)| CloseFrame { code: CloseCode::from(code), reason: reason.into() });
                                let _ = socket.close(frame).await;
                            }
                            None => {
                                let _ = socket.close(None).await;
                                break;
                            }
                        },
                    }
                }
                open.store(false, Ordering::SeqCst);
            }
        }
        let report = {
            let mut state = self.state();
            if state.desktop_sockets.get(&stream_id).is_some_and(|socket| socket.generation == generation) {
                state.desktop_sockets.shift_remove(&stream_id);
                true
            } else {
                false
            }
        };
        if report {
            self.send_recoverable(
                &peer_id,
                codec::encode_desktop_control(&DesktopControl::Close {
                    stream_id,
                    code: Some(i64::from(close_code)),
                    reason: Some(close_reason),
                }),
            );
        }
    }

    /// `#sendRecoverable(peerId, "desktop", data)`: posted now, so the stream's messages keep their order.
    fn send_recoverable(&self, peer_id: &str, text: String) {
        self.send_recoverable_payload(peer_id, Payload::Text(text));
    }

    fn send_recoverable_binary(&self, peer_id: &str, bytes: Vec<u8>) {
        self.send_recoverable_payload(peer_id, Payload::Binary(bytes));
    }

    fn send_recoverable_payload(&self, peer_id: &str, data: Payload) {
        if self.current_peer().as_deref() != Some(peer_id) {
            return;
        }
        let wait = self.bridge().send_ordered(peer_id, Channel::Desktop, data);
        self.dispatch(async move {
            let _ = wait.await;
        });
    }

    /// `#closeLocalSession(endLogicalSession)`.
    fn close_local_session(&self, end_logical_session: bool) {
        let peer_id = self.current_peer();
        if let Some(peer_id) = &peer_id {
            self.set_peer_authenticated(peer_id, false);
        }
        let closing = {
            let mut state = self.state();
            if let Some(timer) = state.session_expiration_timer.take() {
                timer.abort();
            }
            state.desktop_sockets.drain(..).for_each(|(_, socket)| {
                let _ = socket.out.send(Outgoing::Close(Some((1000, "Remote desktop signal stopped".into()))));
            });
            if let Some(timer) = state.events_reconnect_timer.take() {
                timer.abort();
            }
            state.events_reconnect_attempts = 0;
            if let Some(socket) = state.events_socket.take() {
                let _ = socket.out.send(Outgoing::Close(None));
            }
            let closing = state.local_session_id.take();
            state.local_session_token = None;
            state.session_membership_id = None;
            state.session_binding = None;
            state.session_preparation = None;
            state.authentication_completion = None;
            closing
        };
        if let Some(session_id) = &closing {
            self.0.config.store.lock().close_remote_session(session_id);
        }
        if end_logical_session && let Some(session_id) = closing {
            let close = self.hooks().close_session(session_id);
            self.dispatch(async move {
                let _ = close.await;
            });
        }
    }

    /// `#closeDesktopSocket(streamId)`.
    fn close_desktop_socket(&self, stream_id: &str) {
        if let Some(socket) = self.state().desktop_sockets.shift_remove(stream_id) {
            let _ = socket.out.send(Outgoing::Close(Some((1000, "Remote desktop signal stopped".into()))));
        }
    }

    /// `#closeDesktopSockets()`.
    fn close_desktop_sockets(&self) {
        let streams: Vec<String> = self.state().desktop_sockets.keys().cloned().collect();
        for stream_id in streams {
            self.close_desktop_socket(&stream_id);
        }
    }
}

type Connected = Result<
    (
        tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
        tokio_tungstenite::tungstenite::handshake::client::Response,
    ),
    String,
>;

/// Waits for a socket to open. A close while it connects ends the wait (ws then reports an error); data waits for the
/// open state, so it is dropped here as ws does.
async fn wait_connected(
    connected: impl std::future::Future<Output = Connected>,
    out: &mut mpsc::UnboundedReceiver<Outgoing>,
) -> Option<(
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
    tokio_tungstenite::tungstenite::handshake::client::Response,
)> {
    tokio::pin!(connected);
    loop {
        tokio::select! {
            socket = &mut connected => return socket.ok(),
            command = out.recv() => match command {
                Some(Outgoing::Text(_) | Outgoing::Binary(_)) => {}
                Some(Outgoing::Close(_)) | None => return None,
            },
        }
    }
}

/// Whether ws emits `error` for a failure of an open socket: a bad frame does; a lost connection only closes (1006).
fn emits_error(error: &tokio_tungstenite::tungstenite::Error) -> bool {
    use tokio_tungstenite::tungstenite::Error;
    use tokio_tungstenite::tungstenite::error::ProtocolError;
    !matches!(
        error,
        Error::Io(_)
            | Error::ConnectionClosed
            | Error::AlreadyClosed
            | Error::Protocol(ProtocolError::ResetWithoutClosingHandshake)
    )
}

/// What `#dispatchHttpEffect` hands to `#forwardHttpEffect`.
struct Forward {
    url: url::Url,
    peer_id: String,
    peer_capabilities: IndexSet<String>,
    protocol: u32,
}

/// `response.json()`: UTF-8 without a byte order mark, then `JSON.parse`.
fn parse_json_body(bytes: &[u8]) -> RtcResult<Value> {
    let text = String::from_utf8_lossy(bytes);
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    serde_json::from_str(text).map_err(|error| RtcError::plain(format!("Unexpected JSON: {error}")))
}

/// `fetch(url, { method, headers, body })` to the local Team API: one HTTP/1.1 connection to the loopback address
/// (no proxy, as undici in the main process). A failed connection or request is `TypeError("fetch failed")`. The
/// headers that undici adds are the same (recorded in `tests/fixtures/host-peer.json`), except `accept-encoding:
/// gzip, deflate` (this client does not decode compressed answers; the Team API does not compress) and
/// `connection: keep-alive` (one connection per request).
async fn local_fetch(
    url: &url::Url,
    method: &str,
    headers: &[(&str, String)],
    body: Option<RequestBody>,
) -> RtcResult<hyper::Response<Incoming>> {
    let failed = || RtcError::plain("fetch failed");
    let invalid = |_| RtcError::plain("Headers.append: invalid header value");
    let host = url.host_str().ok_or_else(failed)?.to_string();
    let port = url.port_or_known_default().ok_or_else(failed)?;
    let target = &url[url::Position::BeforePath..url::Position::AfterQuery];
    let authority = match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.clone(),
    };
    let mut builder = hyper::Request::builder().method(method).uri(target).header(hyper::header::HOST, authority);
    for (name, value) in headers {
        builder = builder.header(*name, hyper::header::HeaderValue::from_str(value).map_err(invalid)?);
    }
    builder = builder
        .header(hyper::header::ACCEPT, "*/*")
        .header(hyper::header::ACCEPT_LANGUAGE, "*")
        .header("sec-fetch-mode", "cors")
        .header(hyper::header::USER_AGENT, "node");
    let body = body.unwrap_or_else(|| Empty::new().map_err(|never| match never {}).boxed_unsync());
    let request = builder.body(body).map_err(|_| failed())?;
    let stream = tokio::net::TcpStream::connect((host.as_str(), port)).await.map_err(|_| failed())?;
    let (mut sender, connection) =
        hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(stream)).await.map_err(|_| failed())?;
    tokio::spawn(async move {
        let _ = connection.await;
    });
    sender.send_request(request).await.map_err(|_| failed())
}

/// `createHash("sha256").update(peerId).digest("hex")`: the folder of a peer's transfers.
fn peer_directory_name(peer_id: &str) -> String {
    ring::digest::digest(&ring::digest::SHA256, peer_id.as_bytes())
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// A file as a stream of chunks for a request body (`openAsBlob`).
fn file_stream(
    file: tokio::fs::File,
) -> impl futures_util::Stream<Item = Result<Vec<u8>, std::io::Error>> + Send + 'static {
    futures_util::stream::unfold(file, |mut file| async move {
        use tokio::io::AsyncReadExt;
        let mut buffer = vec![0u8; 64 * 1024];
        match file.read(&mut buffer).await {
            Ok(0) => None,
            Ok(read) => {
                buffer.truncate(read);
                Some((Ok(buffer), file))
            }
            Err(error) => Some((Err(error), file)),
        }
    })
}

fn agent_event_scope(peer_capabilities: &IndexSet<String>) -> String {
    let capabilities = registry()
        .current()
        .into_iter()
        .filter(|name| name != CONVERSATION_CHANGES_CAPABILITY && peer_capabilities.contains(name))
        .collect();
    client_events::to_json(&ClientEvent::AgentEventScope { include_conversations: true, capabilities: Some(capabilities) }, Form::Wire)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocols_follow_capabilities() {
        let set = |names: &[&str]| names.iter().map(|name| name.to_string()).collect::<IndexSet<_>>();
        assert_eq!(web_rtc_peer_protocol(&set(&["opencode"])), Some(4));
        assert_eq!(web_rtc_peer_protocol(&set(&["local-providers"])), Some(5));
        assert_eq!(web_rtc_peer_protocol(&set(&["open-providers-v1", "opencode"])), Some(8));
        assert_eq!(web_rtc_peer_protocol(&set(&["capability-baseline-v1"])), Some(10));
        assert_eq!(web_rtc_peer_protocol(&set(&[])), None);
    }

    #[test]
    fn the_project_events_reach_a_peer_as_event_frames() {
        let capabilities = ["projects-v1", "project-sharing-v1"].iter().map(|name| name.to_string()).collect::<IndexSet<_>>();
        let project = json!({ "id": "p1", "name": "Shared", "agentIds": [] });
        let events = [
            json!({ "type": "project-sharing-changed", "projectId": "p1" }),
            json!({ "type": "projects-changed", "projectId": "p1", "projects": [project] }),
            json!({ "type": "projects-changed", "projectId": "p1", "projects": [] }),
        ];
        for (index, event) in events.iter().enumerate() {
            let frame = encode_event(&capabilities, index as u64 + 1, &event.to_string()).expect("the event is encoded");
            let frame: Value = serde_json::from_str(&frame).expect("JSON");
            assert_eq!(frame["type"], "event");
            assert_eq!(frame["payload"]["type"], event["type"], "{frame}");
            assert_eq!(frame["payload"]["projectId"], "p1");
        }
    }

    fn conversation_frame(capabilities: &IndexSet<String>, sequence: u64, count: usize) -> String {
        let message = |id: usize| {
            json!({ "id": format!("m{id}"), "turnId": "t1", "author": "assistant", "text": format!("Answer {id}"),
                "createdAt": "2026-12-30T10:00:00.000Z", "status": "completed" })
        };
        let event = json!({ "type": "conversation", "snapshot": { "agentId": "a1", "threadId": "th1", "activeTurnId": null,
            "revision": sequence, "messages": (0..count).map(message).collect::<Vec<_>>() } });
        encode_event(capabilities, sequence, &event.to_string()).expect("the event is encoded")
    }

    #[test]
    fn a_peer_with_the_capability_gets_only_the_new_messages() {
        use codebot_team::conversation_changes::{Received, ReceivedConversations};
        let names = [CONVERSATION_CHANGES_CAPABILITY, TEAM_OPEN_PROVIDERS_CAPABILITY];
        let mut state = State { peer_capabilities: names.map(str::to_string).into_iter().collect(), ..State::default() };
        let mut received = ReceivedConversations::default();
        for (sequence, count) in [(1, 50), (2, 51)] {
            let whole = conversation_frame(&state.peer_capabilities, sequence, count);
            let sent = with_conversation_changes(&mut state, whole.clone());
            let (whole, frame): (Value, Value) = (serde_json::from_str(&whole).unwrap(), serde_json::from_str(&sent).unwrap());
            assert!(decode_event_frame(&frame).is_ok());
            assert_eq!(frame["sequence"], sequence);
            assert_eq!(received.read(&frame["payload"]), Received::Event(whole["payload"].clone()));
            if count == 51 {
                assert_eq!(frame["payload"]["messages"][0], json!([0, 50]));
                assert_eq!(frame["payload"]["messages"].as_array().map(Vec::len), Some(2));
            }
        }
    }

    #[test]
    fn a_peer_without_the_capability_gets_whole_conversations() {
        let mut state = State { peer_capabilities: [TEAM_OPEN_PROVIDERS_CAPABILITY.to_string()].into_iter().collect(), ..State::default() };
        for sequence in 1..3 {
            let whole = conversation_frame(&state.peer_capabilities, sequence, 5);
            assert_eq!(with_conversation_changes(&mut state, whole.clone()), whole);
        }
    }

    #[test]
    fn a_list_near_the_frame_limit_is_sent_whole() {
        let names = [CONVERSATION_CHANGES_CAPABILITY.to_string()];
        let mut state = State { peer_capabilities: names.into_iter().collect(), ..State::default() };
        let frame = |size: usize| {
            let agents = json!([{ "id": "a1", "name": "x".repeat(size) }]);
            json!({ "version": 2, "type": "event", "sequence": 1, "payload": { "type": "agents-changed", "agents": agents } }).to_string()
        };
        let room = MAX_JSON_FRAME_BYTES - frame(0).len();
        let whole = frame(room);
        assert_eq!(whole.len(), MAX_JSON_FRAME_BYTES);
        assert_eq!(with_conversation_changes(&mut state, whole.clone()), whole);
        assert_eq!(with_conversation_changes(&mut state, whole.clone()), whole, "no state is known after a whole list");
        let smaller = with_conversation_changes(&mut state, frame(room - 1_024));
        assert!(smaller.contains("conversation-changes") && smaller.len() <= MAX_JSON_FRAME_BYTES);
    }

    #[test]
    fn the_first_event_after_a_break_of_the_local_socket_is_a_reset() {
        let names = [CONVERSATION_CHANGES_CAPABILITY, TEAM_OPEN_PROVIDERS_CAPABILITY];
        let mut state = State { peer_capabilities: names.map(str::to_string).into_iter().collect(), ..State::default() };
        let whole = conversation_frame(&state.peer_capabilities, 1, 3);
        with_conversation_changes(&mut state, whole.clone());
        local_events_opened(&mut state);
        assert!(!state.event_reset_pending, "the first connection has no gap");
        state.events_missed = true;
        local_events_opened(&mut state);
        assert!(state.event_reset_pending && !state.events_missed);
        let next: Value = serde_json::from_str(&with_conversation_changes(&mut state, whole)).unwrap();
        assert_eq!(next["payload"]["base"], Value::Null);
    }

    #[test]
    fn the_local_event_socket_gives_whole_conversations() {
        let names = [CONVERSATION_CHANGES_CAPABILITY, TEAM_OPEN_PROVIDERS_CAPABILITY];
        let scope: Value = serde_json::from_str(&agent_event_scope(&names.map(str::to_string).into_iter().collect())).unwrap();
        assert_eq!(scope["capabilities"], json!([TEAM_OPEN_PROVIDERS_CAPABILITY]));
        assert_eq!(scope["includeConversations"], true);
    }

    #[test]
    fn codec_failures_name_the_route_and_are_not_500() {
        let request = codec_failure(true, "GET", "/v1/new-thing?token=secret", "Invalid Team protocol v1 HTTP request.");
        let ErrorKind::Gateway { status, code } = &request.kind else { panic!("a gateway error") };
        assert_eq!((*status, code.as_str()), (400, "unsupported_route"));
        assert!(request.message.contains("GET /v1/new-thing"));
        assert!(!request.message.contains("secret"));
        let answer = codec_failure(false, "GET", "/v1/agents", "Invalid Team protocol v1 HTTP response.");
        let ErrorKind::Gateway { status, code } = &answer.kind else { panic!("a gateway error") };
        assert_eq!((*status, code.as_str()), (502, "host_answer_invalid"));
    }

    #[test]
    fn http_payloads_are_checked() {
        assert!(http_request(&json!({ "method": "GET", "path": "/v1/x", "body": null })).is_some());
        assert!(http_request(&json!({ "method": "GET", "path": "/v1/x" })).is_none(), "body is required");
        assert!(http_request(&json!({ "method": "HEAD", "path": "/v1/x", "body": null })).is_none());
        let long = "x".repeat(2_049);
        assert!(http_request(&json!({ "method": "GET", "path": long, "body": null })).is_none());
        let many: Vec<String> = (0..65).map(|index| format!("c{index}")).collect();
        assert!(http_request(&json!({ "method": "GET", "path": "/v1/x", "body": null, "capabilities": many })).is_none());
        assert!(http_request(&json!({ "method": "GET", "path": "/v1/x", "body": null, "contentType": 1 })).is_none());
    }

    #[test]
    fn auth_failure_reasons() {
        let error = RtcError { message: "expired".into(), kind: ErrorKind::Auth { code: "ERR_JWT_EXPIRED".into(), claim: Some("exp".into()) } };
        assert_eq!(authentication_failure_reason(&error), "ERR_JWT_EXPIRED exp");
        assert_eq!(authentication_failure_reason(&RtcError::plain("no")), "no");
    }

    #[test]
    fn ed25519_signatures_verify() {
        let (public_key, private_key) = codebot_team::store::generate_key_pair().unwrap();
        let signature = codebot_team::store::sign_message(&private_key, "hello").unwrap();
        assert!(verify_signature(&public_key, "hello", &signature).unwrap());
        assert!(!verify_signature(&public_key, "other", &signature).unwrap());
    }
}
