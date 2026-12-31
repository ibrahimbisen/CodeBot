//! `team-webrtc-client-transport.ts`: the client side of a `webrtc-v2` server. The peer connections run in the hidden
//! page of the shell (the same [`Bridge`] as the host gateway, `codebot_team_webrtc::app_bridge`). This module:
//!
//! - opens a logical session at the account service (`/v2/remote/sessions/`) and asks it for a short ticket with a
//!   new Ed25519 client key (`/v2/remote/sessions/<id>/ticket`); the ticket names the Signal URL;
//! - tells the page to connect as `client` (the page sends the offer, gets the TURN servers from Signal, `turns:` on
//!   5349 included, and opens the `rpc`, `events` and `files` channels);
//! - runs the end-to-end handshake on `rpc` (`auth-init`, `auth-ready` signed by the pinned host key, `auth-complete`,
//!   `auth-confirmed`);
//! - sends Team API requests as `http.request` frames and reads the responses, files through
//!   [`FileTransfer`] on the `files` channel;
//! - reads the event frames in sequence and acknowledges them;
//! - retries a failed connect with backoff (0.5 s doubling to 30 s) and reports every failure to the manager
//!   ([`TransportEvent`]).
//!
//! The sessions are kept between runs ([`SessionCache`]) and each connect writes its phases to the connect trace
//! ([`ConnectTrace`]). The `desktop` channel goes to the remote viewer proxy ([`DesktopSink`]). Not ported: the
//! development link delays.
use crate::error::{Failure, Outcome};
use crate::session_cache::{CachedSession, SessionCache};
use crate::status;
use crate::trace::{ConnectTrace, Phase};
use crate::texts::text;
use base64::Engine;
use codebot_app_services::AppServices;
use codebot_team::conversation_changes::{Received, ReceivedConversations};
use codebot_team::framing::{self, AuthFrame, AuthTranscript, EventFrame, RpcFrame};
use codebot_team_webrtc::bridge::{Bridge, ListenerId};
use codebot_team_webrtc::files::{FileTransfer, IncomingWatch, Progress};
use codebot_team_webrtc::messages::{Binding, BridgeEvent, Channel, ConnectInput, LinkPath, PeerSide};
use codebot_team_webrtc::page::Payload;
use futures_util::FutureExt;
use futures_util::future::{BoxFuture, Shared};
use ring::signature::KeyPair;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot, watch};

/// `TEAM_WEBRTC_REMOTE_REQUEST_TIMEOUT_MILLISECONDS`.
pub const REMOTE_REQUEST_TIMEOUT_MS: u64 = 10 * 60_000 + 30_000;
const CONNECT_RETRY_START_MS: f64 = 500.0;
const CONNECT_RETRY_LIMIT_MS: f64 = 30_000.0;
const CONNECT_LIMIT: Duration = Duration::from_millis(30_000);
const HOST_WAIT_LIMIT: Duration = Duration::from_millis(60_000);
const OFFLINE_HOST_WAIT_LIMIT: Duration = Duration::from_secs(10 * 60);
const TYPING_REFRESH_MS: f64 = 2_000.0;
const SIGNAL_HOLD_LIMIT_MS: f64 = 70_000.0;
const COMPATIBILITY_PATH: &str = "/v1/compatibility";
/// `TEAM_PROTOCOL_V9`: from here the host sends the wire extensions (skill names, prompt details).
const WIRE_EXTENSIONS_PROTOCOL: i64 = 9;
/// `TEAM_PROTOCOL_V10`.
const PROTOCOL_V10: i64 = 10;

/// What the transport tells the manager (`TeamWebRtcClientTransportEvents`).
#[derive(Debug, Clone)]
pub(crate) enum TransportEvent {
    Connected(String),
    Disconnected(String),
    Interrupted(String),
    Restored(String),
    PathChanged,
    ConnectFailed(String, Failure),
    HostWaiting(String),
    ServiceAnswered,
    Event(String, Value),
    Error(String, String, String),
}

pub(crate) type Sink = Arc<dyn Fn(TransportEvent) + Send + Sync>;

pub(crate) enum DesktopEvent<'a> {
    Data(&'a str, &'a Payload),
    Disconnected(&'a str),
}

pub(crate) type DesktopSink = Arc<dyn Fn(DesktopEvent<'_>) + Send + Sync>;

/// A response of `requestResponse`.
#[derive(Debug, Clone)]
pub(crate) struct Response {
    pub status: u16,
    pub body: Value,
    /// `(bytes, name, mimeType)` of a file answer.
    pub file: Option<(Vec<u8>, String, String)>,
}

/// The options of `requestResponse`.
#[derive(Clone, Default)]
pub(crate) struct RequestOptions {
    pub method: Option<String>,
    pub body: Option<Value>,
    pub binary: Option<Vec<u8>>,
    pub content_type: Option<String>,
    pub preserve_semantic_tags: Option<bool>,
    pub agent_create_model: Option<bool>,
    pub timeout_ms: Option<u64>,
    pub upload_progress: Option<Progress>,
    pub download_progress: Option<(u64, Progress)>,
}

struct DownloadWatch(Option<IncomingWatch>);

impl DownloadWatch {
    fn end(mut self, answered: Option<&str>) {
        if let Some(watch) = self.0.take() {
            watch.end(answered);
        }
    }
}

impl Drop for DownloadWatch {
    fn drop(&mut self) {
        let Some(watch) = self.0.take() else { return };
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move { watch.stop().await });
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `performance.now()`.
fn monotonic_ms() -> f64 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f64() * 1000.0
}

/// `new TeamWebRtcRequestError(status, code, message)`, as `rethrowAsRemoteRequestError` gives it to the client.
fn request_error(status: u16, code: &str, message: impl Into<String>) -> Failure {
    Failure::request(status, message, Some(code.to_string()))
}

/// `new TeamWebRtcConnectError(code, message)`: the message and reference of `transportFailure`.
fn connect_error(code: &str, message: &str) -> Failure {
    let (message, reference) = status::transport_failure(code, message);
    Failure::Referenced { message, reference }
}

fn cancelled() -> Failure {
    Failure::text("error.remote.connectionCancelled")
}

fn disconnected_error() -> Failure {
    request_error(503, "remote_disconnected", text("error.remote.hostDisconnected"))
}

/// `isEndedSessionError`: the account service answered 403 or 404.
fn is_ended_session(failure: &Failure) -> bool {
    matches!(failure, Failure::Referenced { reference: Some(reference), .. }
        if reference.starts_with("http/403/") || reference.starts_with("http/404/") || reference == "http/403" || reference == "http/404")
}

/// `isClosedChannelError`.
fn is_closed_channel(failure: &Failure) -> bool {
    matches!(failure, Failure::Plain(message) if *message == text("error.remote.channelNotOpen"))
}

fn random_base64url(size: usize) -> Outcome<String> {
    let mut bytes = vec![0_u8; size];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut bytes)
        .map_err(|_| Failure::plain("The system random source failed."))?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
}

/// `generateKeyPairSync("ed25519")`: the key pair and the public key as Node writes it (SPKI PEM, trimmed).
fn client_key() -> Outcome<(Arc<ring::signature::Ed25519KeyPair>, String)> {
    let rng = ring::rand::SystemRandom::new();
    let failed = |_| Failure::plain("The client key could not be made.");
    let pkcs8 = ring::signature::Ed25519KeyPair::generate_pkcs8(&rng).map_err(failed)?;
    let pair = ring::signature::Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).map_err(|_| Failure::plain("The client key could not be made."))?;
    let mut der = crate::client::ED25519_SPKI_PREFIX.to_vec();
    der.extend_from_slice(pair.public_key().as_ref());
    let pem = format!(
        "-----BEGIN PUBLIC KEY-----\n{}\n-----END PUBLIC KEY-----",
        base64::engine::general_purpose::STANDARD.encode(der)
    );
    Ok((Arc::new(pair), pem))
}

struct Auth {
    ticket: String,
    client_public_key: String,
    client_key: Arc<ring::signature::Ed25519KeyPair>,
    client_nonce: String,
    host_public_key: String,
    binding: Option<Binding>,
    started: bool,
    completed: bool,
    host_nonce: Option<String>,
}

fn host_offline_error() -> Failure {
    connect_error("host_unavailable", &text("error.remote.hostOffline"))
}

const SERVICE_REFERENCE: &str = "service/";

fn service_away_error(cause: Option<String>) -> Failure {
    let reference = cause
        .map(|cause| format!("{SERVICE_REFERENCE}{cause}"))
        .filter(|reference| crate::error::safe_reference(reference))
        .unwrap_or_else(|| format!("{SERVICE_REFERENCE}unreachable"));
    Failure::Referenced { message: text("error.remote.connectionServiceUnreachable"), reference: Some(reference) }
}

pub(crate) fn is_service_reference(reference: Option<&str>) -> bool {
    reference.is_some_and(|reference| reference.starts_with(SERVICE_REFERENCE))
}

fn service_failure(failure: Failure) -> Failure {
    let away = match &failure {
        Failure::Timeout | Failure::Type(_) => true,
        Failure::Referenced { reference: Some(reference), .. } => reference.starts_with("http/5") || reference == "error/TimeoutError",
        Failure::Referenced { message, reference: None } | Failure::Plain(message) => message == "fetch failed",
        _ => false,
    };
    if away { service_away_error(failure.reference()) } else { failure }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ask {
    Request,
    Now,
    UntilOnline,
}

/// What the connect wait of an attempt hears.
enum Wait {
    Connected,
    Failed(Failure),
    SignalReady,
    SignalHeld(f64),
    HostWaiting,
    SignalLost,
    HostAnswered,
    PathBlocked,
}

#[derive(Clone, Copy, Default)]
struct ConnectProgress {
    auth_started: bool,
    signal_ready: bool,
    host_answered: bool,
    path_blocked: bool,
}

fn connect_timeout_stage(progress: ConnectProgress) -> (&'static str, &'static str) {
    match progress {
        ConnectProgress { auth_started: true, .. } => ("auth", "error.remote.serverAnswerTimeout"),
        ConnectProgress { signal_ready: false, .. } => ("signal", "error.remote.connectionServiceUnreachable"),
        ConnectProgress { host_answered: false, .. } => ("host", "error.remote.serverAnswerTimeout"),
        ConnectProgress { path_blocked: false, .. } => ("path", "error.remote.serverAnswerTimeout"),
        ConnectProgress { .. } => ("ice", "error.remote.iceFailed"),
    }
}

type SharedConnect = Shared<BoxFuture<'static, Outcome<()>>>;
type SharedProbe = Shared<BoxFuture<'static, ()>>;

async fn connected_or_offline(connecting: SharedConnect, mut host_waiting: watch::Receiver<bool>, ask: Ask) -> Outcome<()> {
    if ask == Ask::UntilOnline {
        return connecting.await;
    }
    let offline = async {
        if host_waiting.wait_for(|waiting| *waiting).await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    tokio::select! {
        biased;
        result = connecting => result,
        () = offline => Err(host_offline_error()),
    }
}

const LINK_CHECK_EVERY: Duration = Duration::from_secs(1);
const LINK_STALL: Duration = Duration::from_secs(6);
const LINK_QUIET_AFTER: Duration = Duration::from_secs(5);
const LINK_ANSWER_WITHIN: Duration = Duration::from_secs(25);
const LINK_ANSWER_AFTER_REPAIR: Duration = Duration::from_secs(40);
const LINK_REPAIR_LIMIT: Duration = Duration::from_secs(100);
const LIVE_CHECK_TIMEOUT: Duration = Duration::from_secs(10);
const WAKE_CHECK_TIMEOUT: Duration = Duration::from_secs(30);
const LINK_ANSWER_WITHIN_A_TRANSFER: Duration = Duration::from_secs(60);

struct Active {
    attempt: u64,
    session_id: String,
    expires_at: f64,
    principal_id: String,
    connected: bool,
    connecting: Option<SharedConnect>,
    cancelled: bool,
    released: bool,
    waiter: Option<mpsc::UnboundedSender<Wait>>,
    host_waiting: watch::Sender<bool>,
    expiration: Option<tokio::task::JoinHandle<()>>,
    /// The protocol probe of this connection and when it started. A probe that ended without a protocol (the host
    /// did not answer `/v1/compatibility` in time, as while it starts) is made again after
    /// [`PROTOCOL_PROBE_RETRY`].
    protocol_probe: Option<(SharedProbe, Instant)>,
    auth: Option<Auth>,
}

/// How long after its start a failed protocol probe stands before the next request asks the host again. Without a protocol, a
/// request carries only the bootstrap capabilities, so the host refuses every newer route (for example
/// `machine-load-v1`) until the protocol is known.
const PROTOCOL_PROBE_RETRY: Duration = Duration::from_secs(20);

/// The body of a request as it goes over WebRTC: encoded by the wire table of its route.
pub fn wire_body(
    method: &str,
    path: &str,
    body: Option<&Value>,
    options: &codebot_team::v4_adapter::RequestOptions,
) -> Result<Value, Failure> {
    // A GET without a body sends none: the wire tables of the side routes accept only an object.
    if method == "GET" && body.is_none() && codebot_team::side::team_side_route_codec(path).is_some() {
        return Ok(Value::Null);
    }
    let value = body.cloned().unwrap_or(Value::Null);
    match codebot_team::side::team_side_route_codec(path) {
        Some(side) => side.request(path, &value, &crate::http::request_side_options()).map_err(|error| Failure::plain(error.0)),
        None => codebot_team::webrtc_adapter::v9_webrtc_encode_request(method, path, &value, options)
            .map_err(|error| Failure::plain(error.0)),
    }
}

impl Active {
    fn tell(&self, wait: Wait) {
        if let Some(waiter) = &self.waiter {
            let _ = waiter.send(wait);
        }
    }
}

struct Retained {
    session_id: String,
    expires_at: f64,
    principal_id: String,
}

struct Retry {
    failure: Failure,
    failures: u32,
    retry_at: Instant,
}

struct Pending {
    host_id: String,
    sender: oneshot::Sender<Outcome<Value>>,
}

#[derive(Default)]
struct State {
    active: HashMap<String, Active>,
    retained: HashMap<String, Retained>,
    retries: HashMap<String, Retry>,
    closes: HashMap<String, u64>,
    host_protocols: HashMap<String, i64>,
    pending: HashMap<String, Pending>,
    last_answer_at: HashMap<String, f64>,
    heard_at: HashMap<String, tokio::time::Instant>,
    repairs: HashMap<String, tokio::time::Instant>,
    repaired_at: HashMap<String, tokio::time::Instant>,
    last_event_sequence: HashMap<String, u64>,
    received_conversations: HashMap<String, ReceivedConversations>,
    ack_scheduled: HashSet<String>,
    last_typing: HashMap<String, (Option<String>, bool, f64)>,
    typing_in_flight: HashMap<String, (u64, Option<String>, bool)>,
    host_public_keys: HashMap<String, String>,
    host_key_sync: Option<(watch::Sender<bool>, watch::Receiver<bool>)>,
    signal_url: Option<String>,
    wait_for_host: HashSet<String>,
    stopping: bool,
    next: u64,
}

impl State {
    fn forget_events(&mut self, host_id: &str) {
        self.last_event_sequence.remove(host_id);
        self.received_conversations.remove(host_id);
        self.ack_scheduled.remove(host_id);
    }

    fn next(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    fn is_current(&self, host_id: &str, attempt: u64) -> bool {
        self.active.get(host_id).is_some_and(|active| active.attempt == attempt && !active.cancelled)
    }

    fn hear(&mut self, host_id: &str) {
        self.heard_at.insert(host_id.to_string(), tokio::time::Instant::now());
        self.last_answer_at.insert(host_id.to_string(), monotonic_ms());
    }

    fn link_is_silent(&self, host_id: &str, attempt: u64, since: tokio::time::Instant, ask: Ask) -> bool {
        self.active.get(host_id).is_some_and(|active| active.connected && active.attempt == attempt)
            && self.heard_at.get(host_id).is_none_or(|heard| *heard <= since)
            && (ask == Ask::Now || !self.repairs.contains_key(host_id))
    }

    /// Every pending request of the host ends with `failure`.
    fn reject_pending(&mut self, host_id: &str, failure: &Failure) {
        let ids: Vec<String> =
            self.pending.iter().filter(|(_, pending)| pending.host_id == host_id).map(|(id, _)| id.clone()).collect();
        for id in ids {
            if let Some(pending) = self.pending.remove(&id) {
                let _ = pending.sender.send(Err(failure.clone()));
            }
        }
    }
}

struct Wired {
    bridge: Bridge,
    listener: ListenerId,
    files: FileTransfer,
}

struct TInner {
    services: AppServices,
    transfer_directory: PathBuf,
    /// `connectTrace`.
    trace: ConnectTrace,
    /// `sessionCache`.
    sessions: Option<SessionCache>,
    state: Mutex<State>,
    wired: Mutex<Option<Wired>>,
    sink: Mutex<Option<Sink>>,
    desktop_sink: Mutex<Option<DesktopSink>>,
    this: Weak<TInner>,
}

/// `TeamWebRtcClientTransport`. Cheap to clone.
#[derive(Clone)]
pub(crate) struct Transport(Arc<TInner>);

impl Transport {
    pub(crate) fn new(
        services: AppServices,
        transfer_directory: PathBuf,
        trace: ConnectTrace,
        sessions: Option<SessionCache>,
    ) -> Self {
        codebot_team_webrtc::files::remove_left_files(&transfer_directory);
        Self(Arc::new_cyclic(|this| TInner {
            services,
            transfer_directory,
            trace,
            sessions,
            state: Mutex::new(State::default()),
            wired: Mutex::new(None),
            sink: Mutex::new(None),
            desktop_sink: Mutex::new(None),
            this: this.clone(),
        }))
    }

    /// The manager's listener of the transport events.
    pub(crate) fn set_sink(&self, sink: Sink) {
        *lock(&self.0.sink) = Some(sink);
    }

    pub(crate) fn set_desktop_sink(&self, sink: DesktopSink) {
        *lock(&self.0.desktop_sink) = Some(sink);
    }

    pub(crate) async fn send_desktop(&self, host_id: &str, data: Payload) -> Outcome<()> {
        self.0.ensure_connected(host_id, Ask::Request).await?;
        let bridge = self.0.bridge()?;
        bridge.send(host_id, Channel::Desktop, data).await.map_err(|error| Failure::plain(error.message))
    }

    pub(crate) fn post_desktop(&self, host_id: &str, data: Payload) -> Result<BoxFuture<'static, Outcome<()>>, Payload> {
        self.post_on(host_id, Channel::Desktop, data)
    }

    /// Like [`Self::post_desktop`] on the input lane (the page uses the desktop lane when the host has no input lane).
    pub(crate) fn post_input(&self, host_id: &str, data: Payload) -> Result<BoxFuture<'static, Outcome<()>>, Payload> {
        self.post_on(host_id, Channel::Input, data)
    }

    fn post_on(&self, host_id: &str, channel: Channel, data: Payload) -> Result<BoxFuture<'static, Outcome<()>>, Payload> {
        let connected = self.0.state().active.get(host_id).is_some_and(|active| active.connected);
        let bridge = lock(&self.0.wired).as_ref().map(|wired| wired.bridge.clone());
        match bridge.filter(|_| connected) {
            Some(bridge) => Ok(bridge
                .send_ordered(host_id, channel, data)
                .map(|sent| sent.map_err(|error| Failure::plain(error.message)))
                .boxed()),
            None => Err(data),
        }
    }

    pub(crate) fn home_network(&self, host_id: &str) -> bool {
        lock(&self.0.wired).as_ref().is_some_and(|wired| wired.bridge.home_network(host_id))
    }

    pub(crate) fn link_path(&self, host_id: &str) -> Option<LinkPath> {
        lock(&self.0.wired).as_ref().and_then(|wired| wired.bridge.link_path(host_id))
    }

    /// Whether this process has the hidden page (the shell set the app bridge).
    pub(crate) fn available(&self) -> bool {
        lock(&self.0.wired).is_some() || codebot_team_webrtc::app_bridge().is_some()
    }

    /// `setWaitForHost(hostId, wait)`: the Signal service holds the connect until the host comes online.
    pub(crate) fn set_wait_for_host(&self, host_id: &str, wait: bool) {
        let mut state = lock(&self.0.state);
        if wait {
            state.wait_for_host.insert(host_id.to_string());
        } else {
            state.wait_for_host.remove(host_id);
        }
    }

    pub(crate) fn pin_host_key(&self, host_id: &str, public_key: &str) {
        lock(&self.0.state).host_public_keys.insert(host_id.to_string(), public_key.to_string());
    }

    pub(crate) fn begin_host_key_sync(&self) {
        let mut state = lock(&self.0.state);
        if state.host_key_sync.is_none() {
            state.host_key_sync = Some(watch::channel(false));
        }
    }

    pub(crate) fn end_host_key_sync(&self) {
        if let Some((sender, _)) = lock(&self.0.state).host_key_sync.take() {
            let _ = sender.send(true);
        }
    }

    pub(crate) fn is_connected(&self, host_id: &str) -> bool {
        lock(&self.0.state).active.get(host_id).is_some_and(|active| active.connected)
    }

    pub(crate) fn is_repairing(&self, host_id: &str) -> bool {
        lock(&self.0.state).repairs.contains_key(host_id)
    }

    pub(crate) fn has_active_transfers(&self) -> bool {
        lock(&self.0.wired).as_ref().is_some_and(|wired| wired.files.has_active_transfers())
    }

    /// `connect(hostId)`.
    pub(crate) async fn connect(&self, host_id: &str) -> Outcome<()> {
        self.0.ensure_connected(host_id, Ask::Now).await
    }

    pub(crate) async fn connect_when_online(&self, host_id: &str) -> Outcome<()> {
        self.0.ensure_connected(host_id, Ask::UntilOnline).await
    }

    pub(crate) async fn ask_waiting_host_again(&self, host_id: &str) {
        let waits = self.0.state().active.get(host_id).is_some_and(|active| *active.host_waiting.borrow());
        if waits {
            let _ = self.0.close(host_id, false).await;
        }
    }

    pub(crate) async fn renew_signals(&self) {
        let bridge = lock(&self.0.wired).as_ref().map(|wired| wired.bridge.clone()).or_else(codebot_team_webrtc::app_bridge);
        if let Some(bridge) = bridge
            && let Err(error) = bridge.renew_signals().await
        {
            tracing::debug!(%error, "the Signal sockets were not renewed");
        }
    }

    /// `retry(hostId)`: a connected host is checked with `/v1/compatibility`; a timeout drops it.
    pub(crate) async fn retry(&self, host_id: &str) -> Outcome<()> {
        self.check(host_id, Ask::Now).await
    }

    pub(crate) async fn retry_when_online(&self, host_id: &str) -> Outcome<()> {
        self.check(host_id, Ask::UntilOnline).await
    }

    async fn check(&self, host_id: &str, ask: Ask) -> Outcome<()> {
        let checked = lock(&self.0.state).active.get(host_id).filter(|active| active.connected).map(|active| active.attempt);
        if let Some(attempt) = checked {
            let started = tokio::time::Instant::now();
            let limit = if ask == Ask::Now { LIVE_CHECK_TIMEOUT } else { WAKE_CHECK_TIMEOUT };
            let options = RequestOptions { timeout_ms: Some(limit.as_millis() as u64), ..RequestOptions::default() };
            let answer = self.0.clone().request_response(host_id.to_string(), COMPATIBILITY_PATH.into(), options);
            let timed_out = match tokio::time::timeout(limit, answer).await {
                Ok(Ok(_)) => return Ok(()),
                Ok(Err(Failure::Request { code: Some(code), .. })) => code == "remote_timeout",
                Ok(Err(_)) => false,
                Err(_) => true,
            };
            if timed_out && self.0.state().link_is_silent(host_id, attempt, started, ask) {
                self.0.end_link(host_id).await;
            }
        }
        self.0.ensure_connected(host_id, ask).await
    }

    /// `request(hostId, path, init)`: the body (`null` for a 204).
    pub(crate) async fn request(&self, host_id: &str, path: &str, options: RequestOptions) -> Outcome<Value> {
        let response = self.0.clone().request_response(host_id.to_string(), path.to_string(), options).await?;
        Ok(if response.status == 204 { Value::Null } else { response.body })
    }

    /// `requestResponse(hostId, path, init)`.
    pub(crate) async fn request_response(&self, host_id: &str, path: &str, options: RequestOptions) -> Outcome<Response> {
        self.0.clone().request_response(host_id.to_string(), path.to_string(), options).await
    }

    /// `disconnect(hostId)`: the peer is closed and the session ended.
    pub(crate) async fn disconnect(&self, host_id: &str) -> Outcome<()> {
        self.0.close(host_id, true).await
    }

    /// `requestRuntimeSnapshot(hostId)`.
    pub(crate) async fn request_runtime_snapshot(&self, host_id: &str) -> Outcome<()> {
        self.0.send_event_control(host_id, json!({ "type": "runtime-snapshot-request" })).await
    }

    /// `setTyping(hostId, agentId, typing)`: a repeat within 2 s is not sent again.
    pub(crate) async fn set_typing(&self, host_id: &str, agent_id: Option<String>, typing: bool) -> Outcome<()> {
        let token = {
            let mut state = lock(&self.0.state);
            let now = crate::js::now_ms();
            let duplicate = match state.typing_in_flight.get(host_id) {
                Some((_, pending_agent, pending_typing)) => *pending_agent == agent_id && *pending_typing == typing,
                None => state.last_typing.get(host_id).is_some_and(|(previous_agent, previous_typing, sent_at)| {
                    *previous_agent == agent_id && *previous_typing == typing && (!typing || now - sent_at < TYPING_REFRESH_MS)
                }),
            };
            if duplicate {
                return Ok(());
            }
            let token = state.next();
            state.typing_in_flight.insert(host_id.to_string(), (token, agent_id.clone(), typing));
            token
        };
        let control = json!({ "type": "team-typing", "botId": agent_id, "typing": typing });
        let result = self.0.send_event_control(host_id, control).await;
        let mut state = lock(&self.0.state);
        if state.typing_in_flight.get(host_id).is_some_and(|(current, _, _)| *current == token) {
            state.typing_in_flight.remove(host_id);
            if result.is_ok() {
                state.last_typing.insert(host_id.to_string(), (agent_id, typing, crate::js::now_ms()));
            } else {
                state.last_typing.remove(host_id);
            }
        }
        result
    }

    /// `setDirectTyping(hostId, recipientMemberId, typing)`.
    pub(crate) async fn set_direct_typing(&self, host_id: &str, recipient_member_id: &str, typing: bool) -> Outcome<()> {
        let control = json!({ "type": "team-direct-typing", "recipientMemberId": recipient_member_id, "typing": typing });
        self.0.send_event_control(host_id, control).await
    }

    /// `remoteSessionCache.setEnabled(enabled)`.
    pub(crate) async fn set_session_reuse(&self, enabled: bool) {
        if let Some(sessions) = &self.0.sessions {
            sessions.set_enabled(enabled).await;
        }
    }

    /// `forgetStoredSessions()`: the kept sessions of the last runs are dropped (sign-out).
    pub(crate) async fn forget_stored_sessions(&self) {
        if let Some(sessions) = &self.0.sessions {
            sessions.clear().await;
        }
    }

    /// `stop()`: every host is closed; its session ends unless it is kept for the next run.
    pub(crate) async fn stop(&self) {
        let hosts: Vec<String> = {
            let mut state = lock(&self.0.state);
            state.stopping = true;
            state.active.keys().chain(state.retained.keys()).cloned().collect::<HashSet<_>>().into_iter().collect()
        };
        for host in hosts {
            let keep = self.0.kept_for_next_run(&host);
            let _ = self.0.close(&host, !keep).await;
        }
        self.end_host_key_sync();
        let wired = lock(&self.0.wired).take();
        if let Some(wired) = wired {
            wired.bridge.off(wired.listener);
            wired.files.stop().await;
        }
    }
}

impl TInner {
    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    fn emit_desktop(&self, event: DesktopEvent<'_>) {
        let sink = lock(&self.desktop_sink).clone();
        if let Some(sink) = sink {
            sink(event);
        }
    }

    fn emit(&self, event: TransportEvent) {
        let sink = lock(&self.sink).clone();
        if let Some(sink) = sink {
            sink(event);
        }
    }

    fn spawn(&self, task: impl std::future::Future<Output = ()> + Send + 'static) {
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(task);
        }
    }

    /// The bridge of the app, with this transport's listener and file transfer on it (made at the first use).
    fn bridge(&self) -> Outcome<Bridge> {
        let mut wired = lock(&self.wired);
        if let Some(wired) = wired.as_ref() {
            return Ok(wired.bridge.clone());
        }
        if self.state().stopping {
            return Err(cancelled());
        }
        let bridge = codebot_team_webrtc::app_bridge().ok_or_else(|| Failure::text("error.remote.webRtcUnavailable"))?;
        if tokio::runtime::Handle::try_current().is_err() {
            return Err(Failure::text("error.remote.webRtcUnavailable"));
        }
        let weak = self.this.clone();
        let listener = bridge.on(Arc::new(move |event: &BridgeEvent| {
            if let Some(inner) = weak.upgrade() {
                inner.on_bridge_event(event);
            }
        }));
        let weak = self.this.clone();
        let files = FileTransfer::new(
            bridge.clone(),
            self.transfer_directory.clone(),
            None,
            Box::new(move |peer_id: &str| {
                weak.upgrade().is_some_and(|inner| inner.state().active.get(peer_id).is_some_and(|active| active.connected))
            }),
            None,
        );
        *wired = Some(Wired { bridge: bridge.clone(), listener, files });
        Ok(bridge)
    }

    fn files(&self) -> Option<FileTransfer> {
        lock(&self.wired).as_ref().map(|wired| wired.files.clone())
    }

    fn set_peer_authenticated(&self, host_id: &str, authenticated: bool) {
        if let Some(files) = self.files() {
            files.set_peer_authenticated(host_id, authenticated);
        }
    }

    /// `getPrincipalId()`: the id of the signed-in account.
    async fn principal_id(&self) -> Outcome<String> {
        let user = self.services.account().get_signed_in_user().await?;
        Ok(["id", "userId", "email"]
            .iter()
            .find_map(|key| user.get(*key).and_then(Value::as_str))
            .unwrap_or_default()
            .to_string())
    }

    // ---- connect -------------------------------------------------------------------------------------------------

    /// `#ensureConnected(hostId, retryNow)`.
    fn ensure_connected(self: &Arc<Self>, host_id: &str, ask: Ask) -> BoxFuture<'static, Outcome<()>> {
        let this = Arc::clone(self);
        let host_id = host_id.to_string();
        async move {
            if let Some(sessions) = &this.sessions {
                sessions.load().await;
            }
            let principal_id = this.principal_id().await?;
            loop {
                enum Next {
                    Done,
                    Wait(SharedConnect, watch::Receiver<bool>),
                    Fail(Failure),
                    Close,
                    Start(SharedConnect, watch::Receiver<bool>),
                }
                let next = {
                    let mut state = this.state();
                    let now = crate::js::now_ms();
                    let mut stored = false;
                    let current = state
                        .active
                        .get(&host_id)
                        .map(|active| (active.session_id.clone(), active.expires_at, active.principal_id.clone(), active.connected, active.connecting.clone().map(|connecting| (connecting, active.host_waiting.subscribe()))))
                        .or_else(|| {
                            state.retained.get(&host_id).map(|retained| {
                                (retained.session_id.clone(), retained.expires_at, retained.principal_id.clone(), false, None)
                            })
                        })
                        .or_else(|| {
                            let kept = this.sessions.as_ref()?.get(&principal_id, &host_id)?;
                            stored = kept.expires_at > now + 30_000.0;
                            stored.then(|| (kept.session_id, kept.expires_at, principal_id.clone(), false, None))
                        });
                    match current {
                        Some((_, expires_at, _, _, _)) if expires_at != 0.0 && expires_at <= now + 30_000.0 => Next::Close,
                        Some((_, _, principal, _, _)) if principal != principal_id => Next::Close,
                        Some((_, _, _, true, _)) => Next::Done,
                        Some((_, _, _, _, Some((connecting, host_waiting)))) => Next::Wait(connecting, host_waiting),
                        _ => {
                            let retry = state.retries.get(&host_id);
                            if let Some(retry) = retry.filter(|retry| ask == Ask::Request && Instant::now() < retry.retry_at) {
                                Next::Fail(retry.failure.clone())
                            } else if state.stopping {
                                Next::Fail(cancelled())
                            } else {
                                let (session_id, expires_at) = current.map(|(session, expires, ..)| (session, expires)).unwrap_or_default();
                                let attempt = state.next();
                                state.retained.remove(&host_id);
                                state.host_protocols.remove(&host_id);
                                let closes = state.closes.get(&host_id).copied().unwrap_or(0);
                                let trace_id = this.trace.begin(&host_id);
                                let existing = (!session_id.is_empty()).then(|| session_id.clone());
                                let attempt_future = Arc::clone(&this)
                                    .attempt(host_id.clone(), attempt, existing, stored, closes, trace_id)
                                    .boxed()
                                    .shared();
                                let host_waiting = watch::Sender::new(false);
                                let waits = host_waiting.subscribe();
                                state.active.insert(host_id.clone(), Active {
                                    attempt,
                                    session_id,
                                    expires_at,
                                    principal_id: principal_id.clone(),
                                    connected: false,
                                    connecting: Some(attempt_future.clone()),
                                    cancelled: false,
                                    released: false,
                                    waiter: None,
                                    host_waiting,
                                    expiration: None,
                                    protocol_probe: None,
                                    auth: None,
                                });
                                Next::Start(attempt_future, waits)
                            }
                        }
                    }
                };
                match next {
                    Next::Done => return Ok(()),
                    Next::Start(future, waits) => {
                        let running = future.clone();
                        this.spawn(async move {
                            let _ = running.await;
                        });
                        return connected_or_offline(future, waits, ask).await;
                    }
                    Next::Wait(future, waits) => return connected_or_offline(future, waits, ask).await,
                    Next::Fail(failure) => return Err(failure),
                    Next::Close => {
                        this.close(&host_id, true).await?;
                    }
                }
            }
        }
        .boxed()
    }

    /// The connect of one attempt with the retry bookkeeping of `#ensureConnected`.
    async fn attempt(
        self: Arc<Self>,
        host_id: String,
        attempt: u64,
        existing: Option<String>,
        stored: bool,
        closes: u64,
        trace_id: u64,
    ) -> Outcome<()> {
        let result = Arc::clone(&self).connect(host_id.clone(), attempt, existing, stored).await;
        if let Err(failure) = &result {
            let (report, cancelled) = {
                let mut state = self.state();
                let current = state.active.get(&host_id).map(|active| (active.attempt, active.cancelled));
                let ours_cancelled = matches!(current, Some((current, true)) if current == attempt);
                let newer = matches!(current, Some((current, _)) if current != attempt);
                let closed = state.closes.get(&host_id).copied().unwrap_or(0) != closes;
                let report = !ours_cancelled && !newer && !closed;
                if report {
                    let failures = state.retries.get(&host_id).map_or(0, |retry| retry.failures) + 1;
                    let delay = CONNECT_RETRY_LIMIT_MS.min(CONNECT_RETRY_START_MS * 2_f64.powi(failures.saturating_sub(1).min(30) as i32));
                    // Once for each new reason, not for each try. Without the computer's name or an address.
                    let reference = failure.reference();
                    if state.retries.get(&host_id).is_none_or(|last| last.failure.reference() != reference) {
                        let reference = reference.as_deref().unwrap_or("none");
                        tracing::info!(server_id = %host_id, reference, "A connection to another computer did not start.");
                    }
                    state.retries.insert(host_id.clone(), Retry {
                        failure: failure.clone(),
                        failures,
                        retry_at: Instant::now() + Duration::from_millis(delay as u64),
                    });
                }
                if state.active.get(&host_id).is_some_and(|active| active.attempt == attempt) {
                    state.active.remove(&host_id);
                }
                (report, ours_cancelled || closed)
            };
            self.trace.fail(&host_id, trace_id, if cancelled { "cancelled" } else { "error" }, failure.reference().as_deref());
            if report {
                self.emit(TransportEvent::ConnectFailed(host_id, failure.clone()));
            }
        }
        result
    }

    /// `#assertCurrentEffect(hostId, active, sessionId)`.
    async fn assert_current(&self, host_id: &str, attempt: u64, session_id: &str) -> Outcome<()> {
        let (current, released) = {
            let state = self.state();
            let active = state.active.get(host_id).filter(|active| active.attempt == attempt);
            (state.is_current(host_id, attempt), active.is_some_and(|active| active.released))
        };
        if current {
            return Ok(());
        }
        if let Ok(bridge) = self.bridge() {
            let _ = bridge.disconnect(host_id).await;
        }
        if !released && !session_id.is_empty() {
            let _ = self.services.account().end_remote_session(session_id).await;
        }
        Err(cancelled())
    }

    /// `#retainSession(hostId, active, sessionId)`.
    fn retain_session(&self, host_id: &str, attempt: u64, session_id: &str) -> bool {
        let mut state = self.state();
        if !state.is_current(host_id, attempt) {
            return false;
        }
        let Some(active) = state.active.get(host_id) else { return false };
        let retained = Retained { session_id: session_id.to_string(), expires_at: active.expires_at, principal_id: active.principal_id.clone() };
        state.retained.insert(host_id.to_string(), retained);
        true
    }

    fn is_released(&self, host_id: &str, attempt: u64) -> bool {
        self.state().active.get(host_id).is_some_and(|active| active.attempt == attempt && active.released)
    }

    async fn start_session(&self, host_id: &str, attempt: u64) -> Outcome<String> {
        let session = self.services.account().start_remote_session(host_id).await?;
        let session_id = session.get("sessionId").and_then(Value::as_str).unwrap_or_default().to_string();
        if session_id.is_empty() {
            return Err(Failure::plain("Invalid sessionId."));
        }
        let expires_at = session.get("expiresAt").and_then(Value::as_f64).unwrap_or(0.0);
        if let Some(active) = self.state().active.get_mut(host_id).filter(|active| active.attempt == attempt) {
            active.session_id = session_id.clone();
            active.expires_at = expires_at;
        }
        Ok(session_id)
    }

    async fn issue_ticket(&self, session_id: &str, client_public_key: &str) -> Outcome<(String, String)> {
        let ticket = self.services.account().issue_remote_session_ticket(session_id, client_public_key).await?;
        let text_of = |key: &str| ticket.get(key).and_then(Value::as_str).map(str::to_string);
        match (text_of("ticket"), text_of("signalUrl")) {
            (Some(ticket), Some(signal_url)) => Ok((ticket, signal_url)),
            _ => Err(Failure::plain("Invalid remote connection bootstrap.")),
        }
    }

    /// `#connect(hostId, active, existingSessionId)`.
    async fn connect(self: Arc<Self>, host_id: String, attempt: u64, existing: Option<String>, stored: bool) -> Outcome<()> {
        let mut host_public_key = self.state().host_public_keys.get(&host_id).cloned();
        let sync = self.state().host_key_sync.as_ref().map(|(_, receiver)| receiver.clone());
        if host_public_key.is_none()
            && let Some(mut sync) = sync
        {
            let _ = sync.wait_for(|done| *done).await;
            if !self.state().is_current(&host_id, attempt) {
                return Err(cancelled());
            }
            host_public_key = self.state().host_public_keys.get(&host_id).cloned();
        }
        let Some(host_public_key) = host_public_key else {
            return Err(connect_error("host_key_missing", &text("error.remote.hostKeyMissing")));
        };
        let bridge = self.bridge()?;
        {
            let bridge = bridge.clone();
            let trace = self.trace.clone();
            let peer = host_id.clone();
            self.spawn(async move {
                if bridge.start().await.is_ok() {
                    trace.mark(&peer, Phase::Bridge, "ok");
                }
            });
        }
        let principal_id = self.state().active.get(&host_id).filter(|active| active.attempt == attempt).map(|active| active.principal_id.clone());
        let prepared_signal = principal_id
            .as_deref()
            .and_then(|principal| self.sessions.as_ref()?.signal_url(principal))
            .or_else(|| self.state().signal_url.clone());
        let preparing = prepared_signal.map(|signal_url| {
            let bridge = bridge.clone();
            let peer = host_id.clone();
            tokio::spawn(async move {
                let _ = bridge.prepare_signal(&peer, &signal_url).await;
            })
        });
        let (client_key, client_public_key) = client_key()?;
        let mut session_id = existing.clone();
        let bootstrap: Outcome<(String, String)> = async {
            let current = match &session_id {
                Some(session) => session.clone(),
                None => {
                    let session = self.start_session(&host_id, attempt).await?;
                    session_id = Some(session.clone());
                    self.assert_current(&host_id, attempt, &session).await?;
                    self.trace.mark(&host_id, Phase::Session, "ok");
                    session
                }
            };
            if existing.is_some() {
                self.trace.mark(&host_id, Phase::Session, if stored { "stored" } else { "reused" });
            }
            match self.issue_ticket(&current, &client_public_key).await {
                Ok(ticket) => {
                    self.assert_current(&host_id, attempt, &current).await?;
                    self.trace.mark(&host_id, Phase::Ticket, "ok");
                    Ok(ticket)
                }
                Err(failure) => {
                    if existing.is_none() || !is_ended_session(&failure) {
                        return Err(failure);
                    }
                    let _ = self.services.account().end_remote_session(&current).await;
                    let session = self.start_session(&host_id, attempt).await?;
                    session_id = Some(session.clone());
                    self.assert_current(&host_id, attempt, &session).await?;
                    let ticket = self.issue_ticket(&session, &client_public_key).await?;
                    self.assert_current(&host_id, attempt, &session).await?;
                    Ok(ticket)
                }
            }
        }
        .await;
        let (ticket, signal_url) = match bootstrap {
            Ok(bootstrap) => bootstrap,
            Err(failure) => {
                if let Some(preparing) = preparing {
                    preparing.abort();
                    if self.state().active.get(&host_id).is_some_and(|active| active.attempt == attempt) {
                        let _ = bridge.disconnect(&host_id).await;
                    }
                }
                if let Some(failed) = session_id.filter(|session| !session.is_empty())
                    && !self.is_released(&host_id, attempt)
                    && !self.retain_session(&host_id, attempt, &failed)
                {
                    let _ = self.services.account().end_remote_session(&failed).await;
                }
                return Err(service_failure(failure));
            }
        };
        let kept = {
            let state = self.state();
            state
                .active
                .get(&host_id)
                .filter(|active| active.attempt == attempt && !active.cancelled)
                .map(|active| (active.principal_id.clone(), CachedSession { session_id: active.session_id.clone(), expires_at: active.expires_at }))
        };
        if let (Some(sessions), Some((principal, session))) = (&self.sessions, kept) {
            sessions.set(&principal, &host_id, session, &signal_url).await;
        }
        let (waiter, mut waits) = mpsc::unbounded_channel::<Wait>();
        let (connected_session_id, host_starts) = {
            let mut state = self.state();
            state.forget_events(&host_id);
            state.signal_url = Some(signal_url.clone());
            let host_starts = state.wait_for_host.contains(&host_id);
            let client_nonce = random_base64url(32)?;
            let Some(active) = state.active.get_mut(&host_id).filter(|active| active.attempt == attempt) else {
                return Err(cancelled());
            };
            active.waiter = Some(waiter);
            active.auth = Some(Auth {
                ticket: ticket.clone(),
                client_public_key: client_public_key.clone(),
                client_key,
                client_nonce,
                host_public_key,
                binding: None,
                started: false,
                completed: false,
                host_nonce: None,
            });
            (active.session_id.clone(), host_starts)
        };
        let joined: Outcome<()> = async {
            bridge
                .connect(ConnectInput {
                    peer_id: host_id.clone(),
                    signal_url: signal_url.clone(),
                    token: ticket.clone(),
                    peer: PeerSide::Client,
                    private_network: None,
                    wait_for_host: Some(true),
                })
                .await
                .map_err(|_| connect_error("bridge_failed", &text("error.remote.connectionNotStarted")))?;
            self.assert_current(&host_id, attempt, &connected_session_id).await?;
            self.wait_connected(&host_id, attempt, &mut waits, host_starts).await?;
            self.schedule_expiration(&host_id, attempt);
            Ok(())
        }
        .await;
        if let Some(active) = self.state().active.get_mut(&host_id).filter(|active| active.attempt == attempt) {
            active.waiter = None;
        }
        if let Err(failure) = joined {
            let retained = self.retain_session(&host_id, attempt, &connected_session_id);
            let released = self.is_released(&host_id, attempt);
            let newer = {
                let mut state = self.state();
                if state.active.get(&host_id).is_some_and(|active| active.attempt == attempt) {
                    state.active.remove(&host_id);
                }
                state.active.contains_key(&host_id)
            };
            if !newer {
                let _ = bridge.disconnect(&host_id).await;
            }
            if !retained && !released {
                let _ = self.services.account().end_remote_session(&connected_session_id).await;
            }
            return Err(failure);
        }
        Ok(())
    }

    /// The wait for `connected` with the stage timeouts of `#connect`.
    async fn wait_connected(
        &self,
        host_id: &str,
        attempt: u64,
        waits: &mut mpsc::UnboundedReceiver<Wait>,
        host_starts: bool,
    ) -> Outcome<()> {
        let mut deadline = tokio::time::Instant::now() + CONNECT_LIMIT;
        let mut progress = ConnectProgress::default();
        let mut host_waited = false;
        loop {
            tokio::select! {
                message = waits.recv() => match message {
                    None => return Err(cancelled()),
                    Some(Wait::Connected) => return Ok(()),
                    Some(Wait::Failed(failure)) => return Err(failure),
                    Some(Wait::HostAnswered) => progress.host_answered = true,
                    Some(Wait::PathBlocked) => progress.path_blocked = true,
                    Some(Wait::HostWaiting) => {
                        if !host_waited {
                            host_waited = true;
                            let limit = if host_starts { HOST_WAIT_LIMIT } else { OFFLINE_HOST_WAIT_LIMIT };
                            deadline = tokio::time::Instant::now() + limit;
                            if !host_starts {
                                self.set_host_waiting(host_id, attempt, true);
                                self.emit(TransportEvent::HostWaiting(host_id.to_string()));
                            }
                        }
                    }
                    Some(Wait::SignalLost) => {
                        if host_waited && !host_starts {
                            return Err(service_away_error(None));
                        }
                    }
                    Some(Wait::SignalHeld(retry_in_ms)) => {
                        host_waited = false;
                        let held = Duration::from_millis(retry_in_ms.clamp(0.0, SIGNAL_HOLD_LIMIT_MS) as u64);
                        deadline = tokio::time::Instant::now() + held + CONNECT_LIMIT;
                    }
                    Some(Wait::SignalReady) => {
                        progress.signal_ready = true;
                        if host_waited {
                            host_waited = false;
                            self.set_host_waiting(host_id, attempt, false);
                            deadline = tokio::time::Instant::now() + CONNECT_LIMIT;
                        }
                    }
                },
                () = tokio::time::sleep_until(deadline) => {
                    if host_waited && !host_starts {
                        return Err(host_offline_error());
                    }
                    if host_waited {
                        let message = text("error.remote.hostOffline");
                        self.emit_error(host_id, "host_unavailable", &message);
                        return Err(connect_error("host_unavailable", &message));
                    }
                    progress.auth_started = self
                        .state()
                        .active
                        .get(host_id)
                        .filter(|active| active.attempt == attempt)
                        .and_then(|active| active.auth.as_ref())
                        .is_some_and(|auth| auth.started);
                    let (stage, key) = connect_timeout_stage(progress);
                    let failure = connect_error(&format!("connect_timeout_{stage}"), &text(key));
                    return Err(if progress.signal_ready { failure } else { service_away_error(failure.reference()) });
                }
            }
        }
    }

    fn set_host_waiting(&self, host_id: &str, attempt: u64, waiting: bool) {
        if let Some(active) = self.state().active.get(host_id).filter(|active| active.attempt == attempt) {
            active.host_waiting.send_replace(waiting);
        }
    }

    /// `#scheduleExpiration(hostId, active)`: the session is closed 30 s before it expires.
    fn schedule_expiration(self: &Arc<Self>, host_id: &str, attempt: u64) {
        let weak = Arc::downgrade(self);
        let mut state = self.state();
        let Some(active) = state.active.get_mut(host_id).filter(|active| active.attempt == attempt) else { return };
        if let Some(previous) = active.expiration.take() {
            previous.abort();
        }
        if active.expires_at == 0.0 {
            return;
        }
        let remaining = (active.expires_at - crate::js::now_ms() - 30_000.0).max(0.0);
        let host = host_id.to_string();
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
        active.expiration = Some(runtime.spawn(async move {
            tokio::time::sleep(Duration::from_millis(remaining as u64)).await;
            let Some(inner) = weak.upgrade() else { return };
            if !inner.state().active.get(&host).is_some_and(|active| active.attempt == attempt) {
                return;
            }
            let _ = inner.close(&host, true).await;
        }));
    }

    /// `#close(hostId, "end" | "keep")`.
    async fn close(&self, host_id: &str, end: bool) -> Outcome<()> {
        let mut forgotten = false;
        let session_id = {
            let mut state = self.state();
            if end && let Some(sessions) = &self.sessions {
                forgotten = sessions.forget(host_id);
            }
            let active = state.active.remove(host_id);
            let retained = state.retained.remove(host_id);
            let session_id = active
                .as_ref()
                .map(|active| active.session_id.clone())
                .filter(|session| !session.is_empty())
                .or_else(|| retained.map(|retained| retained.session_id));
            if let Some(mut active) = active {
                active.cancelled = true;
                if !end {
                    active.released = true;
                }
                active.tell(Wait::Failed(cancelled()));
                if let Some(expiration) = active.expiration.take() {
                    expiration.abort();
                }
            }
            state.reject_pending(host_id, &disconnected_error());
            state.retries.remove(host_id);
            *state.closes.entry(host_id.to_string()).or_insert(0) += 1;
            state.host_protocols.remove(host_id);
            state.last_answer_at.remove(host_id);
            state.repairs.remove(host_id);
            state.repaired_at.remove(host_id);
            state.forget_events(host_id);
            session_id
        };
        self.set_peer_authenticated(host_id, false);
        let bridge = lock(&self.wired).as_ref().map(|wired| wired.bridge.clone());
        let disconnected = match bridge {
            Some(bridge) => bridge.disconnect(host_id).await.map_err(|error| Failure::plain(error.message)),
            None => Ok(()),
        };
        if end {
            match &self.sessions {
                Some(sessions) if forgotten => sessions.save().await,
                Some(sessions) => sessions.delete(host_id).await,
                None => {}
            }
            if let Some(session_id) = session_id.filter(|session| !session.is_empty()) {
                let _ = self.services.account().end_remote_session(&session_id).await;
            }
        }
        disconnected
    }

    /// `#keptForNextRun(hostId)`: the session of the host is the one in the session cache.
    fn kept_for_next_run(&self, host_id: &str) -> bool {
        let Some(sessions) = self.sessions.as_ref().filter(|sessions| sessions.can_persist()) else { return false };
        let current = {
            let state = self.state();
            state
                .active
                .get(host_id)
                .map(|active| (active.principal_id.clone(), active.session_id.clone()))
                .or_else(|| state.retained.get(host_id).map(|retained| (retained.principal_id.clone(), retained.session_id.clone())))
        };
        let Some((principal, session_id)) = current.filter(|(_, session)| !session.is_empty()) else { return false };
        sessions.get(&principal, host_id).is_some_and(|kept| kept.session_id == session_id)
    }

    // ---- bridge events -------------------------------------------------------------------------------------------

    fn on_bridge_event(self: &Arc<Self>, event: &BridgeEvent) {
        match event {
            BridgeEvent::SignalOpen { peer_id } => self.mark_active(peer_id, Phase::SignalSocket),
            BridgeEvent::SignalReady { peer_id } => {
                self.mark_active(peer_id, Phase::Signal);
                self.tell(peer_id, Wait::SignalReady);
                self.emit(TransportEvent::ServiceAnswered);
            }
            BridgeEvent::SignalClosed { peer_id, .. } => self.tell(peer_id, Wait::SignalLost),
            BridgeEvent::SignalHeld { peer_id, retry_in_ms } => self.tell(peer_id, Wait::SignalHeld(*retry_in_ms)),
            BridgeEvent::HostWaiting { peer_id } => {
                self.tell(peer_id, Wait::HostWaiting);
                self.emit(TransportEvent::ServiceAnswered);
            }
            BridgeEvent::Answered { peer_id } => self.tell(peer_id, Wait::HostAnswered),
            BridgeEvent::PathBlocked { peer_id } => self.tell(peer_id, Wait::PathBlocked),
            BridgeEvent::Connected { peer_id, binding } => {
                self.mark_active(peer_id, Phase::Channels);
                self.begin_authentication(peer_id, binding.clone());
            }
            BridgeEvent::Disconnected { peer_id } => self.on_disconnected(peer_id),
            BridgeEvent::PathLost { peer_id } => self.on_path_lost(peer_id),
            BridgeEvent::PathRestored { peer_id } => self.on_path_restored(peer_id),
            BridgeEvent::Path { peer_id, .. } => {
                let known = self.state().active.contains_key(peer_id);
                if known {
                    self.emit(TransportEvent::PathChanged);
                }
            }
            BridgeEvent::Heard { peer_id } => {
                let mut state = self.state();
                if state.active.contains_key(peer_id) {
                    state.hear(peer_id);
                }
            }
            BridgeEvent::Data { peer_id, channel, data } => self.on_data(peer_id, *channel, data),
            BridgeEvent::Error { peer_id, code, message, terminal } => {
                let signing_in = {
                    let state = self.state();
                    let Some(active) = state.active.get(peer_id) else { return };
                    if active.connected && !terminal {
                        tracing::info!(server_id = peer_id, code, "The connection service reported a problem. The direct connection stays.");
                        return;
                    }
                    !active.connected && active.auth.as_ref().is_some_and(|auth| auth.started)
                };
                if code == "data_channel_error" && signing_in {
                    self.emit_error(peer_id, "sign_in_closed", &text("error.remote.signInConnectionClosed"));
                } else {
                    self.emit_error(peer_id, code, message);
                }
            }
            _ => {}
        }
    }

    /// A trace mark of a host with an active connect.
    fn mark_active(&self, host_id: &str, phase: Phase) {
        if self.state().active.contains_key(host_id) {
            self.trace.mark(host_id, phase, "ok");
        }
    }

    fn tell(&self, host_id: &str, wait: Wait) {
        if let Some(active) = self.state().active.get(host_id) {
            active.tell(wait);
        }
    }

    /// `this.emit("error", hostId, code, message)`: the manager hears it, and a connect wait of the host fails.
    fn emit_error(&self, host_id: &str, code: &str, message: &str) {
        self.tell(host_id, Wait::Failed(connect_error(code, message)));
        self.emit(TransportEvent::Error(host_id.to_string(), code.to_string(), message.to_string()));
    }

    fn send_frame(self: &Arc<Self>, host_id: &str, channel: Channel, frame: String, on_failure: Option<&'static str>) {
        let Ok(bridge) = self.bridge() else { return };
        let this = Arc::clone(self);
        let host = host_id.to_string();
        self.spawn(async move {
            if bridge.send(&host, channel, Payload::Text(frame)).await.is_err()
                && let Some(message) = on_failure
            {
                this.fail_protocol(&host, message);
            }
        });
    }

    /// `#beginAuthenticationEffect(hostId, binding)`.
    fn begin_authentication(self: &Arc<Self>, host_id: &str, binding: Option<Binding>) {
        let frame = {
            let mut state = self.state();
            let Some(active) = state.active.get_mut(host_id) else { return };
            if active.cancelled {
                drop(state);
                if let Ok(bridge) = self.bridge() {
                    let host = host_id.to_string();
                    self.spawn(async move {
                        let _ = bridge.disconnect(&host).await;
                    });
                }
                return;
            }
            let session_id = active.session_id.clone();
            let Some(binding) = binding else {
                drop(state);
                self.fail_protocol(host_id, "The WebRTC channel binding is unavailable.");
                return;
            };
            let Some(auth) = active.auth.as_mut().filter(|auth| !auth.started) else { return };
            auth.started = true;
            auth.binding = Some(binding.clone());
            let transcript = framing::authentication_transcript(&AuthTranscript {
                host_id,
                session_id: &session_id,
                ticket: &auth.ticket,
                client_public_key: &auth.client_public_key,
                client_nonce: &auth.client_nonce,
                host_nonce: None,
                client_fingerprint: &binding.local_fingerprint,
                host_fingerprint: &binding.remote_fingerprint,
            });
            let signature = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(auth.client_key.sign(transcript.as_bytes()).as_ref());
            AuthFrame::Init {
                ticket: auth.ticket.clone(),
                client_public_key: auth.client_public_key.clone(),
                client_nonce: auth.client_nonce.clone(),
                signature,
            }
            .to_value()
        };
        match framing::encode_frame_value(&frame) {
            Ok(frame) => self.send_frame(host_id, Channel::Rpc, frame, Some("The client authentication handshake failed.")),
            Err(_) => self.fail_protocol(host_id, "The client authentication handshake failed."),
        }
    }

    /// `#finishConnected(hostId, active)`.
    fn finish_connected(self: &Arc<Self>, host_id: &str) {
        let (attempt, through) = {
            let mut state = self.state();
            state.retries.remove(host_id);
            let Some(active) = state.active.get_mut(host_id) else { return };
            active.connected = true;
            active.connecting = None;
            (active.attempt, state.last_event_sequence.get(host_id).copied().unwrap_or(0))
        };
        self.set_peer_authenticated(host_id, true);
        self.trace.mark(host_id, Phase::Auth, "ok");
        if let Ok(frame) = framing::encode_frame_value(&EventFrame::Ack { through_sequence: through }.to_value()) {
            self.send_frame(host_id, Channel::Events, frame, None);
        }
        self.watch_link(host_id, attempt);
        self.emit(TransportEvent::Connected(host_id.to_string()));
        self.tell(host_id, Wait::Connected);
    }

    /// A connection whose path works and whose host answers nothing shows as online for ever, so a quiet host is asked,
    /// and a host that then sends nothing at all is disconnected.
    fn watch_link(self: &Arc<Self>, host_id: &str, attempt: u64) {
        let weak = Arc::downgrade(self);
        let host = host_id.to_string();
        self.state().heard_at.insert(host.clone(), tokio::time::Instant::now());
        self.spawn(async move {
            let mut asked_at: Option<tokio::time::Instant> = None;
            let mut ticked_at = tokio::time::Instant::now();
            loop {
                tokio::time::sleep(LINK_CHECK_EVERY).await;
                let Some(inner) = weak.upgrade() else { return };
                let stalled = ticked_at.elapsed() > LINK_STALL;
                ticked_at = tokio::time::Instant::now();
                let (heard_at, repair, repaired_at) = {
                    let state = inner.state();
                    if !state.active.get(&host).is_some_and(|active| active.connected && active.attempt == attempt) {
                        return;
                    }
                    (
                        state.heard_at.get(&host).copied(),
                        state.repairs.get(&host).copied(),
                        state.repaired_at.get(&host).copied(),
                    )
                };
                let Some(heard_at) = heard_at else { return };
                if let Some(lost_at) = repair {
                    asked_at = None;
                    if lost_at.elapsed() < LINK_REPAIR_LIMIT {
                        continue;
                    }
                    tracing::warn!(server_id = %host, "The path to another computer did not come back. Its connection ends.");
                    inner.end_link(&host).await;
                    return;
                }
                if stalled || asked_at.is_some_and(|asked| heard_at > asked) {
                    asked_at = None;
                }
                match asked_at {
                    None if heard_at.elapsed() >= LINK_QUIET_AFTER => {
                        asked_at = Some(tokio::time::Instant::now());
                        let (probe, host) = (Arc::clone(&inner), host.clone());
                        inner.spawn(async move {
                            let _ = probe.request_response(host, COMPATIBILITY_PATH.into(), RequestOptions::default()).await;
                        });
                    }
                    Some(asked) => {
                        let transfers = lock(&inner.wired).as_ref().is_some_and(|wired| wired.files.has_active_transfers());
                        let limit = if transfers {
                            LINK_ANSWER_WITHIN_A_TRANSFER
                        } else if repaired_at.is_some_and(|repaired| asked.duration_since(repaired) < LINK_ANSWER_AFTER_REPAIR) {
                            LINK_ANSWER_AFTER_REPAIR
                        } else {
                            LINK_ANSWER_WITHIN
                        };
                        if asked.elapsed() < limit {
                            continue;
                        }
                        tracing::warn!(server_id = %host, "Another computer does not answer. Its connection ends.");
                        inner.end_link(&host).await;
                        return;
                    }
                    None => {}
                }
            }
        });
    }

    async fn end_link(&self, host_id: &str) {
        self.on_disconnected(host_id);
        if let Ok(bridge) = self.bridge() {
            let _ = bridge.disconnect(host_id).await;
        }
    }

    fn on_path_lost(&self, host_id: &str) {
        {
            let mut state = self.state();
            if !state.active.get(host_id).is_some_and(|active| active.connected) {
                return;
            }
            state.repairs.insert(host_id.to_string(), tokio::time::Instant::now());
        }
        self.emit(TransportEvent::Interrupted(host_id.to_string()));
    }

    fn on_path_restored(&self, host_id: &str) {
        {
            let mut state = self.state();
            if state.repairs.remove(host_id).is_none() {
                return;
            }
            state.repaired_at.insert(host_id.to_string(), tokio::time::Instant::now());
            state.hear(host_id);
        }
        self.emit(TransportEvent::Restored(host_id.to_string()));
    }

    /// `#onDisconnected(hostId)`.
    fn on_disconnected(&self, host_id: &str) {
        {
            let mut state = self.state();
            let Some(active) = state.active.get_mut(host_id) else { return };
            if !active.connected && active.auth.as_ref().is_some_and(|auth| auth.started) {
                active.tell(Wait::Failed(connect_error("host_disconnected", &text("error.remote.hostDisconnected"))));
            }
            active.connected = false;
            state.repairs.remove(host_id);
            state.repaired_at.remove(host_id);
            state.forget_events(host_id);
            state.last_typing.remove(host_id);
            state.typing_in_flight.remove(host_id);
            state.reject_pending(host_id, &disconnected_error());
        }
        self.set_peer_authenticated(host_id, false);
        self.emit_desktop(DesktopEvent::Disconnected(host_id));
        self.emit(TransportEvent::Disconnected(host_id.to_string()));
    }

    /// `#onData(hostId, channel, data)`.
    fn on_data(self: &Arc<Self>, host_id: &str, channel: Channel, data: &Payload) {
        let connected = {
            let mut state = self.state();
            let Some(connected) = state.active.get(host_id).map(|active| active.connected) else { return };
            state.heard_at.insert(host_id.to_string(), tokio::time::Instant::now());
            connected
        };
        let auth_frame = match (channel, data) {
            (Channel::Rpc, Payload::Text(text)) => framing::decode_auth_frame(text.as_str()).ok(),
            _ => None,
        };
        let auth_reply = matches!(auth_frame, Some(AuthFrame::Ready { .. } | AuthFrame::Confirmed { .. }));
        if !connected && !auth_reply {
            self.fail_protocol(host_id, "The host sent data before end-to-end authentication.");
            return;
        }
        if channel == Channel::Desktop {
            self.emit_desktop(DesktopEvent::Data(host_id, data));
            return;
        }
        if channel == Channel::Files {
            return;
        }
        let Payload::Text(text) = data else {
            let message = format!("The host returned binary data on the {} channel.", channel.as_str());
            self.fail_protocol(host_id, &message);
            return;
        };
        match auth_frame {
            Some(AuthFrame::Ready { client_nonce, host_nonce, signature }) => {
                self.handle_authentication(host_id, &client_nonce, &host_nonce, &signature);
            }
            Some(AuthFrame::Confirmed { client_nonce, host_nonce }) => {
                self.handle_confirmation(host_id, &client_nonce, &host_nonce);
            }
            _ if channel == Channel::Rpc => self.handle_rpc(host_id, text),
            _ => self.handle_event(host_id, text),
        }
    }

    /// `#handleAuthentication(hostId, frame)`.
    fn handle_authentication(self: &Arc<Self>, host_id: &str, client_nonce: &str, host_nonce: &str, signature: &str) {
        let verified = (|| {
            let mut state = self.state();
            let active = state.active.get_mut(host_id)?;
            let session_id = active.session_id.clone();
            if active.connected {
                return None;
            }
            let auth = active.auth.as_mut().filter(|auth| !auth.completed)?;
            let binding = auth.binding.clone()?;
            if auth.client_nonce != client_nonce {
                return None;
            }
            let transcript = framing::authentication_transcript(&AuthTranscript {
                host_id,
                session_id: &session_id,
                ticket: &auth.ticket,
                client_public_key: &auth.client_public_key,
                client_nonce: &auth.client_nonce,
                host_nonce: Some(host_nonce),
                client_fingerprint: &binding.local_fingerprint,
                host_fingerprint: &binding.remote_fingerprint,
            });
            let signature = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(signature.trim_end_matches('=')).ok()?;
            if !crate::client::verify_ed25519(transcript.as_bytes(), &auth.host_public_key, &signature) {
                return None;
            }
            auth.completed = true;
            auth.host_nonce = Some(host_nonce.to_string());
            Some(AuthFrame::Complete { client_nonce: client_nonce.to_string(), host_nonce: host_nonce.to_string() }.to_value())
        })();
        match verified.and_then(|frame| framing::encode_frame_value(&frame).ok()) {
            Some(frame) => self.send_frame(host_id, Channel::Rpc, frame, Some("The host failed end-to-end authentication.")),
            None => self.fail_protocol(host_id, "The host failed end-to-end authentication."),
        }
    }

    /// `#handleAuthenticationConfirmation(hostId, frame)`.
    fn handle_confirmation(self: &Arc<Self>, host_id: &str, client_nonce: &str, host_nonce: &str) {
        let valid = self.state().active.get(host_id).is_some_and(|active| {
            !active.connected
                && active.auth.as_ref().is_some_and(|auth| {
                    auth.completed && auth.client_nonce == client_nonce && auth.host_nonce.as_deref() == Some(host_nonce)
                })
        });
        if valid {
            self.finish_connected(host_id);
        } else {
            self.fail_protocol(host_id, "The host returned an invalid authentication confirmation.");
        }
    }

    /// `#handleRpc(hostId, data)`.
    fn handle_rpc(self: &Arc<Self>, host_id: &str, data: &str) {
        let frame = match framing::decode_rpc_frame(data) {
            Ok(frame) => frame,
            Err(_) => return self.fail_protocol(host_id, "The host returned an invalid RPC frame."),
        };
        let mut state = self.state();
        let (request_id, outcome) = match frame {
            RpcFrame::Request { .. } => {
                drop(state);
                return self.fail_protocol(host_id, "The host returned a client RPC frame on the RPC channel.");
            }
            RpcFrame::Response { request_id, result } => (request_id, Ok(result)),
            RpcFrame::ResponseError { request_id, error } => {
                let status = error.get("status").and_then(Value::as_u64).map_or(500, |status| status as u16);
                let code = error.get("code").and_then(Value::as_str).unwrap_or_default();
                let message = error.get("message").and_then(Value::as_str).unwrap_or_default();
                (request_id, Err(request_error(status, code, message)))
            }
        };
        state.last_answer_at.insert(host_id.to_string(), monotonic_ms());
        if state.pending.get(&request_id).is_some_and(|pending| pending.host_id == host_id)
            && let Some(pending) = state.pending.remove(&request_id)
        {
            let _ = pending.sender.send(outcome);
        }
    }

    /// `#handleEvent(hostId, data)`.
    fn handle_event(self: &Arc<Self>, host_id: &str, data: &str) {
        let Ok(frame) = framing::decode_event_frame(data) else {
            return self.fail_protocol(host_id, "The host returned an invalid event frame.");
        };
        match frame {
            EventFrame::Reset { next_sequence } => {
                {
                    let mut state = self.state();
                    state.last_event_sequence.insert(host_id.to_string(), next_sequence.saturating_sub(1));
                    state.received_conversations.remove(host_id);
                }
                self.schedule_ack(host_id);
                let control = json!({ "version": 2, "type": "event-control", "control": { "type": "runtime-snapshot-request" } });
                if let Ok(frame) = framing::encode_frame_value(&control) {
                    self.send_frame(host_id, Channel::Events, frame, None);
                }
            }
            EventFrame::Event { sequence, payload } => {
                let last = self.state().last_event_sequence.get(host_id).copied().unwrap_or(0);
                if sequence <= last {
                    self.schedule_ack(host_id);
                    return;
                }
                if sequence != last + 1 {
                    return self.connect_again(host_id, &text("error.remote.eventGap"));
                }
                let conversation = self.state().received_conversations.entry(host_id.to_string()).or_default().read(&payload);
                let payload = match conversation {
                    Received::Other => payload,
                    Received::Event(event) => event,
                    Received::Lost => return self.connect_again(host_id, &text("error.remote.eventGap")),
                };
                let decoded = match codebot_team::events::optional_team_event(&payload, true) {
                    Ok(Some(optional)) => Some(codebot_team::events::optional_team_event_to_current(&optional)),
                    Ok(None) | Err(_) => {
                        use codebot_team::v1_http::events::EventDecode;
                        match codebot_team::event_adapter::decode_current_event(codebot_team::event_adapter::Version::V8, &payload) {
                            Ok(EventDecode::Known(event)) => Some(event),
                            Ok(EventDecode::Invalid(_)) | Err(_) if payload.get("type").is_some_and(Value::is_string) => {
                                let kind = payload.get("type").and_then(Value::as_str).unwrap_or_default();
                                let kind: String = kind.chars().take(64).collect();
                                tracing::warn!(server_id = host_id, kind, "An event of another computer is not valid. It is left out.");
                                None
                            }
                            _ => crate::events::projects_wire_event(&payload),
                        }
                    }
                };
                if let Some(mut event) = decoded {
                    if self.sends_wire_extensions(host_id) {
                        crate::http::add_skill_suggestion_names(&mut event, &payload);
                        crate::http::add_prompt_question_details(&mut event, &payload);
                    }
                    self.emit(TransportEvent::Event(host_id.to_string(), event));
                }
                self.state().last_event_sequence.insert(host_id.to_string(), sequence);
                self.schedule_ack(host_id);
            }
            EventFrame::Ack { .. } | EventFrame::Control(_) => {
                self.fail_protocol(host_id, "The host returned a client event frame on the event channel.");
            }
        }
    }

    /// `#scheduleEventAck(hostId)`: one ack 16 ms after the first event of a burst.
    fn schedule_ack(self: &Arc<Self>, host_id: &str) {
        if !self.state().ack_scheduled.insert(host_id.to_string()) {
            return;
        }
        let weak = Arc::downgrade(self);
        let host = host_id.to_string();
        self.spawn(async move {
            tokio::time::sleep(Duration::from_millis(16)).await;
            let Some(this) = weak.upgrade() else { return };
            let through = {
                let mut state = this.state();
                state.ack_scheduled.remove(&host);
                if !state.active.get(&host).is_some_and(|active| active.connected) {
                    return;
                }
                state.last_event_sequence.get(&host).copied().unwrap_or(0)
            };
            if let Ok(frame) = framing::encode_frame_value(&EventFrame::Ack { through_sequence: through }.to_value()) {
                this.send_frame(&host, Channel::Events, frame, None);
            }
        });
    }

    fn sends_wire_extensions(&self, host_id: &str) -> bool {
        self.state().host_protocols.get(host_id).copied().unwrap_or(0) >= WIRE_EXTENSIONS_PROTOCOL
    }

    /// `#failProtocol(hostId, message)`: pending requests fail, the manager hears `protocol_error`, the host is closed.
    fn fail_protocol(self: &Arc<Self>, host_id: &str, message: &str) {
        self.set_peer_authenticated(host_id, false);
        self.state().reject_pending(host_id, &request_error(502, "protocol_error", message));
        self.emit_error(host_id, "protocol_error", message);
        let this = Arc::clone(self);
        let host = host_id.to_string();
        self.spawn(async move {
            let _ = this.close(&host, true).await;
        });
    }

    fn connect_again(self: &Arc<Self>, host_id: &str, message: &str) {
        self.set_peer_authenticated(host_id, false);
        self.state().reject_pending(host_id, &disconnected_error());
        self.emit_error(host_id, "connection_reset", message);
        let this = Arc::clone(self);
        let host = host_id.to_string();
        self.spawn(async move {
            let _ = this.close(&host, false).await;
        });
    }

    // ---- requests ------------------------------------------------------------------------------------------------

    async fn send_event_control(self: &Arc<Self>, host_id: &str, control: Value) -> Outcome<()> {
        self.ensure_connected(host_id, Ask::Request).await?;
        let frame = framing::encode_frame_value(&json!({ "version": 2, "type": "event-control", "control": control }))
            .map_err(|error| Failure::plain(error.0))?;
        self.bridge()?
            .send(host_id, Channel::Events, Payload::Text(frame))
            .await
            .map_err(|error| Failure::plain(error.message))
    }

    /// `#learnHostProtocol(hostId, requestTimeoutMs)`: a `/v1/compatibility` read per connection, made again (at most
    /// every [`PROTOCOL_PROBE_RETRY`]) while it gave no protocol.
    async fn learn_host_protocol(self: &Arc<Self>, host_id: &str, request_timeout_ms: Option<f64>) {
        let probe = {
            let mut state = self.state();
            if state.host_protocols.contains_key(host_id) {
                return;
            }
            let Some(active) = state.active.get_mut(host_id) else { return };
            match &active.protocol_probe {
                // Still running: wait for it.
                Some((probe, _)) if probe.peek().is_none() => probe.clone(),
                // Ended without a protocol shortly ago: do not ask again for every request.
                Some((_, started)) if started.elapsed() < PROTOCOL_PROBE_RETRY => return,
                _ => {
                    let read = codebot_team::client::remote_recovery::remote_workspace_read_timeout("GET", COMPATIBILITY_PATH);
                    let timeout = match (request_timeout_ms, read) {
                        (Some(request), Some(read)) => Some(request.min(read)),
                        (_, read) => read,
                    };
                    let this = Arc::clone(self);
                    let host = host_id.to_string();
                    let probe = async move {
                        let options = RequestOptions { timeout_ms: timeout.map(|ms| ms as u64), ..RequestOptions::default() };
                        let _ = this.request_response(host, COMPATIBILITY_PATH.into(), options).await;
                    }
                    .boxed()
                    .shared();
                    active.protocol_probe = Some((probe.clone(), Instant::now()));
                    probe
                }
            }
        };
        probe.await;
    }

    /// `requestResponse(hostId, path, init)`.
    fn request_response(self: Arc<Self>, host_id: String, path: String, options: RequestOptions) -> BoxFuture<'static, Outcome<Response>> {
        async move {
            self.ensure_connected(&host_id, Ask::Request).await?;
            let method = options.method.clone().unwrap_or_else(|| "GET".into()).to_ascii_uppercase();
            let timeout_ms = options
                .timeout_ms
                .map(|ms| ms as f64)
                .or_else(|| codebot_team::client::remote_recovery::remote_workspace_read_timeout(&method, &path));
            let started = monotonic_ms();
            if path != COMPATIBILITY_PATH {
                self.learn_host_protocol(&host_id, timeout_ms).await;
            }
            let remaining = timeout_ms.map(|timeout| timeout - (monotonic_ms() - started));
            if remaining.is_some_and(|remaining| remaining <= 0.0) {
                return Err(request_error(504, "remote_timeout", text("error.remote.requestTimeout")));
            }
            let side = codebot_team::side::team_side_route_codec(&path);
            let known = self.state().host_protocols.get(&host_id).copied();
            let capability_protocol = if path != COMPATIBILITY_PATH || known.is_some_and(|known| known >= PROTOCOL_V10) { known } else { None };
            let encoded_body = if options.binary.is_some() {
                Value::Null
            } else {
                let request_options = codebot_team::v4_adapter::RequestOptions {
                    preserve_semantic_tags: options.preserve_semantic_tags.unwrap_or(false),
                    agent_create_model: options.agent_create_model.unwrap_or(false),
                };
                wire_body(&method, &path, options.body.as_ref(), &request_options)?
            };
            let capabilities = codebot_team::capabilities::registry().for_protocol(capability_protocol);
            let (listed, absent) = codebot_team::support::capability_lists(capability_protocol, &capabilities);
            let mut payload = Map::new();
            payload.insert("method".into(), json!(method));
            payload.insert("path".into(), json!(path));
            payload.insert("body".into(), encoded_body);
            payload.insert("capabilities".into(), json!(listed));
            if let Some(absent) = absent {
                payload.insert("absent".into(), json!(absent));
            }
            let binary = options.binary.is_some();
            if let Some(bytes) = options.binary.clone() {
                let files = self.files().ok_or_else(|| Failure::text("error.remote.webRtcUnavailable"))?;
                let mime = options.content_type.clone().unwrap_or_else(|| "application/octet-stream".into());
                let progress = options.upload_progress.clone();
                let transfer_id =
                    files.send(&host_id, "upload", &mime, bytes, progress).await.map_err(|error| Failure::plain(error.message))?;
                payload.insert("bodyTransferId".into(), json!(transfer_id));
            }
            if let Some(content_type) = &options.content_type {
                payload.insert("contentType".into(), json!(content_type));
            }
            let request_id = uuid::Uuid::new_v4().to_string();
            let frame = RpcFrame::Request { request_id: request_id.clone(), operation: "http.request".into(), payload: Value::Object(payload) };
            let frame = framing::encode_frame_value(&frame.to_value()).map_err(|error| Failure::plain(error.0))?;
            let refused_by = self.state().active.get(&host_id).filter(|active| active.connected).map(|active| active.attempt);
            let watch = DownloadWatch(
                options
                    .download_progress
                    .as_ref()
                    .zip(self.files())
                    .map(|((size, progress), files)| files.watch_incoming(&host_id, *size, Arc::clone(progress))),
            );
            let answer = match self.exchange(&host_id, &request_id, &frame, remaining).await {
                Err(failure) if !binary && is_closed_channel(&failure) => {
                    let same = refused_by.is_some_and(|attempt| {
                        self.state().active.get(&host_id).is_some_and(|active| active.connected && active.attempt == attempt)
                    });
                    if same {
                        self.on_disconnected(&host_id);
                    }
                    match self.ensure_connected(&host_id, Ask::Request).await {
                        Ok(()) => self.exchange(&host_id, &request_id, &frame, timeout_ms).await,
                        Err(failure) => Err(failure),
                    }
                }
                other => other,
            };
            let file_id = |envelope: &Value| {
                envelope.get("file").and_then(|file| file.get("transferId")).and_then(Value::as_str).map(str::to_string)
            };
            let transfer_id = answer.as_ref().ok().and_then(file_id);
            watch.end(transfer_id.as_deref());
            let envelope = answer?;
            let invalid = || request_error(502, "protocol_error", "The host returned an invalid response.");
            let record = envelope.as_object().ok_or_else(invalid)?;
            let status = record.get("status").and_then(Value::as_f64).ok_or_else(invalid)? as u16;
            if !record.contains_key("body") {
                return Err(invalid());
            }
            let transfer_id = transfer_id.as_deref();
            let file = match transfer_id {
                Some(transfer_id) => {
                    let files = self.files().ok_or_else(|| Failure::text("error.remote.webRtcUnavailable"))?;
                    Some(files.consume(&host_id, transfer_id).await.map_err(|error| Failure::plain(error.message))?)
                }
                None => None,
            };
            let raw_body = record.get("body").cloned().unwrap_or(Value::Null);
            let mut body = if file.is_some() {
                Value::Null
            } else {
                let decoded = match &side {
                    Some(side) => side.response(&path, status, &raw_body, &crate::http::side_options()),
                    None => codebot_team::webrtc_adapter::v10_webrtc_decode_response(&method, &path, status, &raw_body),
                };
                decoded.map_err(|_| request_error(502, "protocol_error", "The host returned an invalid response body."))?
            };
            if self.sends_wire_extensions(&host_id) {
                crate::http::add_skill_suggestion_names(&mut body, &raw_body);
                crate::http::add_prompt_question_details(&mut body, &raw_body);
            }
            if method == "GET" && path == COMPATIBILITY_PATH && status == 200 {
                let support = codebot_team::support::decode_support_expanded(&body)
                    .map_err(|_| request_error(502, "protocol_error", "The host returned an invalid response body."))?;
                let maximum = i64::from(support.protocol.maximum).min(crate::status::LOCAL_PROTOCOL.1);
                self.state().host_protocols.insert(host_id.clone(), maximum);
            }
            Ok(Response { status, body, file })
        }
        .boxed()
    }

    /// `#exchange(hostId, requestId, frame, profile, timeoutMs)`.
    async fn exchange(self: &Arc<Self>, host_id: &str, request_id: &str, frame: &str, timeout_ms: Option<f64>) -> Outcome<Value> {
        let timeout = timeout_ms.unwrap_or(REMOTE_REQUEST_TIMEOUT_MS as f64);
        let (sender, mut receiver) = oneshot::channel();
        self.state().pending.insert(request_id.to_string(), Pending { host_id: host_id.to_string(), sender });
        struct Forget<'a>(&'a TInner, &'a str);
        impl Drop for Forget<'_> {
            fn drop(&mut self) {
                self.0.state().pending.remove(self.1);
            }
        }
        let _forget = Forget(self, request_id);
        let bridge = self.bridge()?;
        {
            let this = Arc::clone(self);
            let host = host_id.to_string();
            let id = request_id.to_string();
            let frame = frame.to_string();
            self.spawn(async move {
                if let Err(error) = bridge.send(&host, Channel::Rpc, Payload::Text(frame)).await {
                    let pending = this.state().pending.remove(&id);
                    if let Some(pending) = pending {
                        let message = if error.message.is_empty() { text("error.remote.requestFailed") } else { error.message };
                        let _ = pending.sender.send(Err(Failure::plain(message)));
                    }
                }
            });
        }
        let deadline = codebot_team::client::remote_recovery::RequestDeadline::start(monotonic_ms(), timeout);
        let mut wait = deadline.first_check_after();
        loop {
            tokio::select! {
                answer = &mut receiver => {
                    return match answer {
                        Ok(outcome) => outcome,
                        Err(_) => Err(disconnected_error()),
                    };
                }
                () = tokio::time::sleep(Duration::from_millis(wait.max(0.0) as u64)) => {
                    let now = monotonic_ms();
                    let last = {
                        let state = self.state();
                        if state.repairs.contains_key(host_id) { now } else { state.last_answer_at.get(host_id).copied().unwrap_or(0.0) }
                    };
                    match deadline.check(now, last) {
                        codebot_team::client::remote_recovery::DeadlineCheck::Expire => {
                            return Err(request_error(504, "remote_timeout", text("error.remote.requestTimeout")));
                        }
                        codebot_team::client::remote_recovery::DeadlineCheck::Rearm(next) => wait = next,
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manager::{ManagerConfig, RemoteServerManager};

    struct Cipher;
    impl crate::store::TokenCipher for Cipher {
        fn encrypt(&self, value: &str) -> Outcome<Vec<u8>> {
            Ok(value.as_bytes().to_vec())
        }
        fn decrypt(&self, value: &[u8]) -> Outcome<String> {
            Ok(String::from_utf8_lossy(value).into_owned())
        }
    }

    #[tokio::test]
    async fn a_changed_share_forgets_the_cached_files_of_its_server_over_both_transports() {
        let folder = tempfile::tempdir().unwrap();
        let config = ManagerConfig::new(folder.path().join("servers.json"), Arc::new(Cipher), AppServices::default());
        let manager = RemoteServerManager::new(config);
        let files = &manager.0.files;
        for (server, file) in [("host-1", "a"), ("host-2", "b")] {
            files.keep_for_test(server, file).await;
        }
        assert_eq!(files.kept_for_test().len(), 2);
        manager.0.forget_attachments_of_changed_share("host-1", &json!({ "type": "project-activity-changed", "activity": [] }));
        assert_eq!(files.kept_for_test().len(), 2);
        manager.0.forget_attachments_of_changed_share("host-1", &json!({ "type": "project-sharing-changed", "projectId": "p1" }));
        assert_eq!(files.kept_for_test(), vec![crate::attachments::key("host-2", "b")]);
        let payload = codebot_team::events::projects_event(&json!({ "type": "project-sharing-changed", "projectId": "p1" }))
            .unwrap()
            .unwrap();
        let frame = json!({ "version": 2, "type": "event", "sequence": 1, "payload": payload });
        manager.0.webrtc.0.handle_event("host-2", &frame.to_string());
        assert!(files.kept_for_test().is_empty());
    }

    #[tokio::test]
    async fn a_project_changed_on_the_host_reaches_a_connected_client() {
        let folder = tempfile::tempdir().unwrap();
        let config = ManagerConfig::new(folder.path().join("servers.json"), Arc::new(Cipher), AppServices::default());
        let manager = RemoteServerManager::new(config);
        let seen: Arc<Mutex<Vec<Value>>> = Arc::default();
        let events = Arc::clone(&seen);
        manager
            .hub()
            .subscribe(move |name, args| {
                if name == "projectEvent" {
                    lock(&events).push(args.clone());
                }
            })
            .keep();
        let changed = |agents: Value| {
            let project = json!({ "id": "project-1", "name": "Xpm City", "agentIds": agents });
            json!({ "type": "projects-changed", "projectId": "project-1", "projects": [project] })
        };
        let sent = [
            changed(json!([])),
            changed(json!(["agent-1"])),
            json!({ "type": "project-chats-changed", "projectId": "project-1", "chats": [], "removedTaskIds": [] }),
            json!({ "type": "project-activity-changed", "activity": [] }),
            json!({ "type": "project-sharing-changed", "projectId": "project-1" }),
        ];
        for (index, event) in sent.iter().enumerate() {
            let payload = codebot_team::events::projects_event(event).unwrap().unwrap();
            let frame = json!({ "version": 2, "type": "event", "sequence": index + 1, "payload": payload });
            manager.0.webrtc.0.handle_event("host-1", &frame.to_string());
        }
        let expected: Vec<Value> = sent.iter().map(|event| json!(["host-1", event])).collect();
        assert_eq!(*lock(&seen), expected);
    }

    #[tokio::test]
    async fn the_window_gets_whole_conversations_from_the_changes_of_a_host() {
        use codebot_team::conversation_changes::{ListEvent, SentConversations};
        let folder = tempfile::tempdir().unwrap();
        let config = ManagerConfig::new(folder.path().join("servers.json"), Arc::new(Cipher), AppServices::default());
        let manager = RemoteServerManager::new(config);
        let transport = &manager.0.webrtc.0;
        let at = "2026-12-30T10:00:00.000Z";
        let conversation = |revision: usize| {
            let message = |id: usize| {
                json!({ "id": format!("m{id}"), "turnId": "t1", "author": "assistant", "text": format!("Answer {id}"),
                    "createdAt": at, "status": "completed" })
            };
            json!({ "type": "conversation", "snapshot": { "agentId": "a1", "threadId": "th1", "activeTurnId": null,
                "revision": revision, "messages": (0..revision).map(message).collect::<Vec<_>>() } })
        };
        let texts_of = |event: &Value| -> Vec<String> {
            let messages = event["snapshot"]["messages"].as_array().cloned().unwrap_or_default();
            messages.iter().filter_map(|message| message["text"].as_str().map(str::to_string)).collect()
        };
        let seen: Arc<Mutex<Vec<Vec<String>>>> = Arc::default();
        let events = Arc::clone(&seen);
        manager
            .hub()
            .subscribe(move |name, args| {
                if name == "agent" && args[1]["type"] == "conversation" {
                    lock(&events).push(texts_of(&args[1]));
                }
            })
            .keep();
        let mut sent = SentConversations::default();
        let mut frames = Vec::new();
        for revision in 1..6 {
            let payload = sent.changes(&ListEvent::of(conversation(revision)).unwrap());
            frames.push(json!({ "version": 2, "type": "event", "sequence": revision, "payload": payload }).to_string());
        }
        for frame in &frames[..3] {
            transport.handle_event("host-1", frame);
        }
        for _ in 0..100 {
            if lock(&seen).len() >= 3 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let expected: Vec<Vec<String>> = (1..4).map(|revision| texts_of(&conversation(revision))).collect();
        assert_eq!(*lock(&seen), expected);
        assert_eq!(transport.state().last_event_sequence.get("host-1"), Some(&3));

        let skipped = frames[4].replace("\"sequence\":5", "\"sequence\":4");
        transport.handle_event("host-1", &skipped);
        assert_eq!(transport.state().last_event_sequence.get("host-1"), Some(&3), "a state with an unknown base is not taken");
        for _ in 0..100 {
            if transport.state().last_event_sequence.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(transport.state().last_event_sequence.get("host-1"), None);
        assert!(!transport.state().received_conversations.contains_key("host-1"));

        transport.handle_event("host-1", &frames[0]);
        for _ in 0..100 {
            if lock(&seen).len() >= 4 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(lock(&seen).last(), Some(&texts_of(&conversation(1))), "the first event of the new connection is taken");
        assert_eq!(transport.state().last_event_sequence.get("host-1"), Some(&1));
    }

    #[tokio::test]
    async fn a_repaired_path_goes_on_with_the_same_event_numbers() {
        use codebot_team::conversation_changes::{ListEvent, SentConversations};
        let (manager, _folder) = linked_manager().await;
        let transport = &manager.0.webrtc.0;
        let mut sent = SentConversations::default();
        let mut frame = |sequence: usize| {
            let messages: Vec<Value> = (0..sequence)
                .map(|id| {
                    json!({ "id": format!("m{id}"), "turnId": "t1", "author": "assistant", "text": "Answer",
                        "createdAt": "2026-12-30T10:00:00.000Z", "status": "completed" })
                })
                .collect();
            let event = json!({ "type": "conversation", "snapshot": { "agentId": "a1", "threadId": "th1", "activeTurnId": null,
                "revision": sequence, "messages": messages } });
            let payload = sent.changes(&ListEvent::of(event).unwrap());
            json!({ "version": 2, "type": "event", "sequence": sequence, "payload": payload }).to_string()
        };
        let (first, second) = (frame(1), frame(2));
        let last = || transport.state().last_event_sequence.get("host-1").copied();
        transport.handle_event("host-1", &first);
        page_says(&manager, path_lost());
        page_says(&manager, path_restored());
        transport.handle_event("host-1", &first);
        assert_eq!(last(), Some(1), "a repeated event is not taken again");
        transport.handle_event("host-1", &second);
        assert_eq!(last(), Some(2), "the change after the repair fits");
        assert!(is_linked(&manager));
    }

    #[tokio::test]
    async fn a_bad_event_is_left_out_and_the_next_one_arrives() {
        let folder = tempfile::tempdir().unwrap();
        let config = ManagerConfig::new(folder.path().join("servers.json"), Arc::new(Cipher), AppServices::default());
        let manager = RemoteServerManager::new(config);
        let transport = &manager.0.webrtc.0;
        let bad = json!({ "version": 2, "type": "event", "sequence": 1, "payload": { "type": "team-presence", "snapshot": 7 } });
        transport.handle_event("host-1", &bad.to_string());
        assert_eq!(transport.state().last_event_sequence.get("host-1"), Some(&1));
        let failed = lock(&manager.0.connections).status_for("host-1");
        assert!(failed.issue.is_none(), "{:?}", failed.issue);
    }

    #[tokio::test]
    async fn a_gap_in_the_events_connects_again_instead_of_stopping() {
        let folder = tempfile::tempdir().unwrap();
        let config = ManagerConfig::new(folder.path().join("servers.json"), Arc::new(Cipher), AppServices::default());
        let manager = RemoteServerManager::new(config);
        let frame = json!({ "version": 2, "type": "event", "sequence": 5, "payload": { "type": "team-presence", "snapshot": 7 } });
        manager.0.webrtc.0.handle_event("host-1", &frame.to_string());
        let status = lock(&manager.0.connections).status_for("host-1");
        assert_eq!(status.issue.unwrap().code, "network_unavailable");
        assert!(!manager.0.is_reconnect_suspended("host-1"));
    }

    #[test]
    fn the_client_key_is_a_pem_that_verifies_its_signatures() {
        let (pair, pem) = client_key().unwrap();
        assert!(pem.starts_with("-----BEGIN PUBLIC KEY-----\nMCowBQYDK2VwAyEA"));
        let signature = pair.sign(b"transcript");
        assert!(crate::client::verify_ed25519(b"transcript", &pem, signature.as_ref()));
    }

    #[test]
    fn only_a_blocked_path_blames_a_firewall() {
        let answered = ConnectProgress { signal_ready: true, host_answered: true, ..ConnectProgress::default() };
        let blocked = ConnectProgress { path_blocked: true, ..answered };
        assert_eq!(connect_timeout_stage(blocked), ("ice", "error.remote.iceFailed"));
        assert_eq!(connect_timeout_stage(answered), ("path", "error.remote.serverAnswerTimeout"));
        let silent = ConnectProgress { host_answered: false, ..blocked };
        assert_eq!(connect_timeout_stage(silent), ("host", "error.remote.serverAnswerTimeout"));
        assert_eq!(connect_timeout_stage(ConnectProgress::default()).0, "signal");
        assert_eq!(connect_timeout_stage(ConnectProgress { auth_started: true, ..blocked }).0, "auth");
        let message = text("error.remote.serverAnswerTimeout");
        assert!(codebot_team::client::remote_recovery::is_safe_connection_error(&message), "the app shows this text");
    }

    async fn linked_manager() -> (RemoteServerManager, tempfile::TempDir) {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("servers.json");
        let server = json!({
            "id": "host-1", "name": "Studio", "apiUrl": "webrtc://host-1", "fingerprint": "", "username": "max@example.com",
            "encryptedToken": "", "remoteDesktopAvailable": false, "logoVersion": null, "role": "member", "transport": "webrtc-v2",
        });
        std::fs::write(&path, serde_json::to_vec(&json!({ "version": 1, "activeServerId": "local", "servers": [server] })).unwrap()).unwrap();
        let mut config = ManagerConfig::new(path, Arc::new(Cipher), AppServices::default());
        config.user_data = Some(folder.path().to_path_buf());
        config.keep_sessions_between_runs = true;
        let manager = RemoteServerManager::new(config);
        manager.initialize().await.unwrap();
        manager.0.webrtc.0.state().active.insert("host-1".into(), Active {
            attempt: 1,
            session_id: "session-1".into(),
            expires_at: 0.0,
            principal_id: "me".into(),
            connected: true,
            connecting: None,
            cancelled: false,
            released: false,
            waiter: None,
            host_waiting: watch::Sender::new(false),
            expiration: None,
            protocol_probe: None,
            auth: None,
        });
        lock(&manager.0.connections).mark_connected("host-1");
        (manager, folder)
    }

    async fn state_of_host(manager: &RemoteServerManager, after: Duration) -> &'static str {
        tokio::time::sleep(after).await;
        lock(&manager.0.connections).status_for("host-1").state
    }

    fn is_linked(manager: &RemoteServerManager) -> bool {
        manager.0.webrtc.is_connected("host-1")
    }

    fn page_says(manager: &RemoteServerManager, event: BridgeEvent) {
        manager.0.webrtc.0.on_bridge_event(&event);
    }

    fn path_lost() -> BridgeEvent {
        BridgeEvent::PathLost { peer_id: "host-1".into() }
    }

    fn path_restored() -> BridgeEvent {
        BridgeEvent::PathRestored { peer_id: "host-1".into() }
    }

    fn sequence(manager: &RemoteServerManager) -> u64 {
        lock(&manager.0.connections).status_for("host-1").connection_sequence
    }

    #[tokio::test(start_paused = true)]
    async fn a_host_that_answers_nothing_loses_its_link_after_30_seconds() {
        let (manager, _folder) = linked_manager().await;
        manager.0.webrtc.0.watch_link("host-1", 1);
        assert_eq!(state_of_host(&manager, Duration::from_secs(28)).await, "online");
        assert!(is_linked(&manager));
        tokio::time::sleep(Duration::from_secs(4)).await;
        assert!(!is_linked(&manager));
    }

    #[tokio::test(start_paused = true)]
    async fn a_short_break_does_not_show_and_a_longer_one_shows_as_reconnecting() {
        for (seconds, during) in [(3, "online"), (10, "connecting"), (20, "connecting"), (40, "connecting")] {
            let (manager, _folder) = linked_manager().await;
            manager.0.webrtc.0.watch_link("host-1", 1);
            let before = sequence(&manager);
            page_says(&manager, path_lost());
            assert_eq!(state_of_host(&manager, Duration::from_secs(seconds)).await, during, "{seconds} s");
            assert!(is_linked(&manager), "{seconds} s");
            page_says(&manager, path_restored());
            assert_eq!(state_of_host(&manager, Duration::from_secs(20)).await, "online", "{seconds} s");
            assert_eq!(sequence(&manager), before, "the window does not load everything again");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_survives_a_break_of_40_seconds() {
        let (manager, folder) = linked_manager().await;
        let _files = linked_files(&manager, folder.path()).await;
        let transport = Arc::clone(&manager.0.webrtc.0);
        transport.watch_link("host-1", 1);
        let options = RequestOptions { method: Some("GET".into()), ..RequestOptions::default() };
        let request = tokio::spawn(transport.request_response("host-1".into(), "/v1/agents".into(), options));
        tokio::time::sleep(Duration::from_secs(1)).await;
        page_says(&manager, path_lost());
        tokio::time::sleep(Duration::from_secs(40)).await;
        page_says(&manager, path_restored());
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(!request.is_finished(), "the request still waits for its answer on the same link");
        request.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn a_host_that_is_off_shows_as_reconnecting_and_after_60_seconds_as_offline() {
        let (manager, _folder) = linked_manager().await;
        manager.0.webrtc.0.watch_link("host-1", 1);
        page_says(&manager, path_lost());
        assert_eq!(state_of_host(&manager, Duration::from_secs(4)).await, "online");
        assert_eq!(state_of_host(&manager, Duration::from_secs(2)).await, "connecting");
        assert_eq!(state_of_host(&manager, Duration::from_secs(53)).await, "connecting");
        page_says(&manager, BridgeEvent::Disconnected { peer_id: "host-1".into() });
        assert_eq!(state_of_host(&manager, Duration::from_secs(2)).await, "offline");
    }

    #[tokio::test(start_paused = true)]
    async fn a_repair_that_never_ends_does_not_keep_a_dead_link() {
        let (manager, _folder) = linked_manager().await;
        manager.0.webrtc.0.watch_link("host-1", 1);
        page_says(&manager, path_lost());
        tokio::time::sleep(Duration::from_secs(98)).await;
        assert!(is_linked(&manager));
        tokio::time::sleep(Duration::from_secs(4)).await;
        assert!(!is_linked(&manager));
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_large_answer_keeps_the_link() {
        let (manager, _folder) = linked_manager().await;
        manager.0.webrtc.0.watch_link("host-1", 1);
        for _ in 0..12 {
            tokio::time::sleep(Duration::from_secs(20)).await;
            page_says(&manager, BridgeEvent::Heard { peer_id: "host-1".into() });
        }
        assert!(is_linked(&manager));
        tokio::time::sleep(Duration::from_secs(33)).await;
        assert!(!is_linked(&manager), "a host that stops in the middle of its answer is found");
    }

    #[tokio::test(start_paused = true)]
    async fn a_flapping_path_keeps_the_link_and_does_not_show() {
        let (manager, _folder) = linked_manager().await;
        manager.0.webrtc.0.watch_link("host-1", 1);
        for _ in 0..30 {
            page_says(&manager, path_lost());
            assert_eq!(state_of_host(&manager, Duration::from_secs(4)).await, "online");
            page_says(&manager, path_restored());
            assert_eq!(state_of_host(&manager, Duration::from_secs(4)).await, "online");
        }
        assert!(is_linked(&manager));
    }

    #[tokio::test(start_paused = true)]
    async fn a_live_check_after_a_wake_gives_a_link_30_seconds() {
        let (manager, folder) = linked_manager().await;
        let _files = linked_files(&manager, folder.path()).await;
        let transport = manager.0.webrtc.clone();
        let check = tokio::spawn(async move { transport.retry_when_online("host-1").await });
        tokio::time::sleep(Duration::from_secs(29)).await;
        assert!(is_linked(&manager));
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(!is_linked(&manager));
        check.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn a_live_check_after_a_wake_does_not_end_a_link_that_is_repaired() {
        let (manager, folder) = linked_manager().await;
        let _files = linked_files(&manager, folder.path()).await;
        let transport = manager.0.webrtc.clone();
        let check = tokio::spawn(async move { transport.retry_when_online("host-1").await });
        tokio::time::sleep(Duration::from_secs(1)).await;
        page_says(&manager, path_lost());
        tokio::time::sleep(Duration::from_secs(35)).await;
        assert!(is_linked(&manager));
        page_says(&manager, path_restored());
        assert_eq!(state_of_host(&manager, Duration::from_secs(1)).await, "online");
        check.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn a_retry_by_the_person_gives_up_on_a_dead_link_after_10_seconds() {
        let (manager, folder) = linked_manager().await;
        let _files = linked_files(&manager, folder.path()).await;
        let transport = manager.0.webrtc.clone();
        let check = tokio::spawn(async move { transport.retry("host-1").await });
        tokio::time::sleep(Duration::from_secs(9)).await;
        assert!(is_linked(&manager));
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(!is_linked(&manager));
        check.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn a_host_that_sends_data_stays_online() {
        let (manager, _folder) = linked_manager().await;
        let transport = Arc::clone(&manager.0.webrtc.0);
        transport.watch_link("host-1", 1);
        for _ in 0..24 {
            tokio::time::sleep(Duration::from_secs(5)).await;
            transport.on_data("host-1", Channel::Desktop, &Payload::Text("{}".into()));
        }
        assert!(transport.state().active.get("host-1").is_some_and(|active| active.connected));
    }

    fn host_unavailable(terminal: bool) -> BridgeEvent {
        BridgeEvent::Error { peer_id: "host-1".into(), code: "host_unavailable".into(), message: "Offline.".into(), terminal }
    }

    #[tokio::test]
    async fn a_connected_computer_stays_online_when_the_service_does_not_find_it() {
        let (manager, _folder) = linked_manager().await;
        manager.0.webrtc.0.on_bridge_event(&host_unavailable(false));
        let status = lock(&manager.0.connections).status_for("host-1");
        assert_eq!(status.state, "online");
        assert!(status.issue.is_none(), "{:?}", status.issue);
    }

    #[tokio::test]
    async fn an_open_link_makes_an_offline_computer_online_again() {
        let (manager, _folder) = linked_manager().await;
        let server = lock(&manager.0.store).find("host-1").cloned().unwrap();
        lock(&manager.0.connections).report_transport_error("host-1", "host_unavailable", "Offline.");
        assert_eq!(lock(&manager.0.connections).status_for("host-1").state, "offline");
        assert!(manager.0.show_open_link(&server));
        let status = lock(&manager.0.connections).status_for("host-1");
        assert_eq!(status.state, "online");
        assert!(status.issue.is_none(), "{:?}", status.issue);
        manager.0.webrtc.0.state().active.clear();
        lock(&manager.0.connections).report_transport_error("host-1", "host_unavailable", "Offline.");
        assert!(!manager.0.show_open_link(&server));
    }

    #[tokio::test]
    async fn a_request_does_not_wait_for_a_computer_that_is_offline() {
        let waiting = watch::Sender::new(true);
        let never: SharedConnect = std::future::pending::<Outcome<()>>().boxed().shared();
        let failure = connected_or_offline(never.clone(), waiting.subscribe(), Ask::Request).await.unwrap_err();
        assert_eq!(failure.reference().as_deref(), Some("signal/host_unavailable"));
        let background = connected_or_offline(never, waiting.subscribe(), Ask::UntilOnline);
        assert!(tokio::time::timeout(Duration::from_millis(50), background).await.is_err());
    }

    struct SignedIn;

    #[async_trait::async_trait]
    impl codebot_app_services::CentralAuth for SignedIn {
        async fn get_signed_in_user(&self) -> Result<Value, codebot_app_services::ServiceError> {
            Ok(json!({ "id": "me", "email": "max@example.com" }))
        }
    }

    struct Files {
        sent: mpsc::UnboundedReceiver<Payload>,
        host: codebot_team_webrtc::bridge::fake::FakePoster,
    }

    impl Files {
        async fn next(&mut self) -> Payload {
            tokio::time::timeout(Duration::from_secs(5), self.sent.recv()).await.expect("a frame in time").expect("a frame")
        }

        async fn next_frame(&mut self) -> Value {
            serde_json::from_str(self.next().await.as_text().expect("a text frame")).unwrap()
        }

        fn post(&self, frame: Value) {
            let fields = json!({ "type": "data", "peerId": "host-1", "channel": "files", "data": frame.to_string() });
            self.host.post(fields, None);
        }

        fn post_chunk(&self, transfer_id: &str, offset: u64, bytes: Vec<u8>) {
            let chunk = framing::FileChunk { transfer_id: transfer_id.into(), offset, bytes };
            let data = framing::encode_file_chunk(&chunk, None).unwrap();
            self.host.post(json!({ "type": "data", "peerId": "host-1", "channel": "files" }), Some(data));
        }
    }

    async fn linked_files(manager: &RemoteServerManager, folder: &std::path::Path) -> Files {
        use codebot_team_webrtc::messages::IcePolicy;
        manager.0.config.services.install_account(Arc::new(SignedIn));
        let (host, mut pages) = codebot_team_webrtc::bridge::fake::FakeHost::new(true);
        let bridge = Bridge::new(host, IcePolicy::All);
        let transport = &manager.0.webrtc.0;
        let events = Arc::clone(transport);
        let listener = bridge.on(Arc::new(move |event: &BridgeEvent| events.on_bridge_event(event)));
        let files = FileTransfer::new(bridge.clone(), folder.join("files"), None, Box::new(|_: &str| true), None);
        files.set_peer_authenticated("host-1", true);
        *lock(&transport.wired) = Some(Wired { bridge: bridge.clone(), listener, files });
        transport.state().host_protocols.insert("host-1".into(), PROTOCOL_V10);
        let starting = tokio::spawn(async move { bridge.start().await });
        let mut page = pages.recv().await.unwrap();
        page.ready();
        starting.await.unwrap().unwrap();
        let host = page.poster();
        let (sender, sent) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            loop {
                let command = page.complete_next().await;
                if command.fields.get("channel") == Some(&json!("files")) {
                    let text = command.fields.get("data").and_then(Value::as_str).map(Payload::from);
                    let _ = sender.send(text.unwrap_or_else(|| Payload::Binary(command.binary.unwrap_or_default())));
                }
            }
        });
        Files { sent, host }
    }

    fn progress_events(manager: &RemoteServerManager, wanted: &'static str) -> mpsc::UnboundedReceiver<Value> {
        let (sender, seen) = mpsc::unbounded_channel();
        manager
            .hub()
            .subscribe(move |name, args| {
                if name == wanted {
                    let _ = sender.send(args[0].clone());
                }
            })
            .keep();
        seen
    }

    #[tokio::test]
    async fn a_download_reports_its_progress_and_a_stop_ends_it_on_the_host() {
        const SIZE: u64 = 200_000;
        let (manager, folder) = linked_manager().await;
        let mut files = linked_files(&manager, folder.path()).await;
        let mut seen = progress_events(&manager, "attachmentDownload");
        let client = manager.clone();
        let download =
            tokio::spawn(async move { client.download_attachment("att-1", "host-1", false, Some(SIZE), false).await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        let transfer_id = "11111111-2222-4333-8444-555555555555";
        files.post(json!({ "version": 2, "type": "file-open", "transferId": transfer_id, "name": "plan.zip", "size": SIZE,
            "mimeType": "application/zip", "sha256": "0".repeat(64) }));
        assert_eq!(files.next_frame().await["type"], "file-ack");
        tokio::time::sleep(Duration::from_millis(120)).await;
        files.post_chunk(transfer_id, 0, vec![7; 50_000]);
        for received in [0, 50_000] {
            let event = json!({ "serverId": "host-1", "attachmentId": "att-1", "received": received, "total": SIZE });
            assert_eq!(tokio::time::timeout(Duration::from_secs(5), seen.recv()).await.unwrap(), Some(event));
        }
        manager.stop_attachment_download("att-1", "host-1");
        assert!(download.await.unwrap().is_err());
        let cancel = files.next_frame().await;
        assert_eq!((&cancel["type"], &cancel["transferId"]), (&json!("file-cancel"), &json!(transfer_id)));
    }

    #[tokio::test]
    async fn an_upload_reports_its_progress() {
        const SIZE: u64 = 200_000;
        let (manager, folder) = linked_manager().await;
        let mut files = linked_files(&manager, folder.path()).await;
        let mut seen = progress_events(&manager, "attachmentImportProgress");
        let client = manager.clone();
        let upload = tokio::spawn(async move {
            client.upload_attachment("plan.zip", "application/zip", vec![7; SIZE as usize], "host-1", Some("import-1")).await
        });
        let open = files.next_frame().await;
        assert_eq!((&open["type"], &open["size"]), (&json!("file-open"), &json!(SIZE)));
        for (index, received) in [0, 61_440].into_iter().enumerate() {
            tokio::time::sleep(Duration::from_millis(120 * index as u64)).await;
            files.post(json!({ "version": 2, "type": "file-ack", "transferId": open["transferId"], "receivedThrough": received }));
            let event = json!({ "serverId": "host-1", "requestId": "import-1", "sent": received, "total": SIZE });
            assert_eq!(tokio::time::timeout(Duration::from_secs(5), seen.recv()).await.unwrap(), Some(event));
        }
        upload.abort();
    }

    #[derive(Default)]
    struct Sessions(Mutex<Vec<String>>);

    #[async_trait::async_trait]
    impl codebot_app_services::CentralAuth for Sessions {
        async fn get_signed_in_user(&self) -> Result<Value, codebot_app_services::ServiceError> {
            Ok(json!({ "id": "me", "email": "max@example.com" }))
        }
        async fn start_remote_session(&self, _: &str) -> Result<Value, codebot_app_services::ServiceError> {
            Ok(json!({ "sessionId": "session-2", "expiresAt": crate::js::now_ms() + 3_600_000.0 }))
        }
        async fn issue_remote_session_ticket(&self, session_id: &str, _: &str) -> Result<Value, codebot_app_services::ServiceError> {
            lock(&self.0).push(session_id.into());
            Ok(json!({ "ticket": "ticket", "signalUrl": "wss://signal.test/v1/signal" }))
        }
        async fn end_remote_session(&self, _: &str) -> Result<(), codebot_app_services::ServiceError> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_new_connection_does_not_use_the_session_that_ends() {
        let (manager, folder) = linked_manager().await;
        let account = Arc::new(Sessions::default());
        manager.0.config.services.install_account(account.clone());
        let (host, mut pages) = codebot_team_webrtc::bridge::fake::FakeHost::new(true);
        let bridge = Bridge::new(host, codebot_team_webrtc::messages::IcePolicy::All);
        let transport = Arc::clone(&manager.0.webrtc.0);
        let files = FileTransfer::new(bridge.clone(), folder.path().join("files"), None, Box::new(|_: &str| true), None);
        let listener = bridge.on(Arc::new(|_: &BridgeEvent| {}));
        *lock(&transport.wired) = Some(Wired { bridge: bridge.clone(), listener, files });
        let starting = tokio::spawn(async move { bridge.start().await });
        let mut page = pages.recv().await.unwrap();
        page.ready();
        starting.await.unwrap().unwrap();
        let ends_at = crate::js::now_ms() + 3_600_000.0;
        let cache = transport.sessions.as_ref().unwrap();
        cache.set("me", "host-1", CachedSession { session_id: "session-1".into(), expires_at: ends_at }, "wss://signal.test/v1/signal").await;
        transport.state().host_public_keys.insert("host-1".into(), "key".into());
        let ended = Arc::clone(&transport);
        let ending = tokio::spawn(async move { ended.close("host-1", true).await });
        let slow = page.commands.recv().await.unwrap();
        assert_eq!(slow.fields.get("type"), Some(&json!("disconnect")), "the page has not answered yet");
        let next = tokio::spawn(transport.ensure_connected("host-1", Ask::Now));
        for _ in 0..200 {
            if !lock(&account.0).is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(*lock(&account.0), ["session-2"], "the account ends session-1");
        next.abort();
        ending.abort();
    }

    #[test]
    fn only_a_silent_service_is_reported_as_away() {
        let down = Failure::Referenced { message: "x".into(), reference: Some("http/530".into()) };
        assert!(is_service_reference(service_failure(down).reference().as_deref()));
        assert!(is_service_reference(service_failure(Failure::plain("fetch failed")).reference().as_deref()));
        let refused = Failure::Referenced { message: "x".into(), reference: Some("http/403/forbidden".into()) };
        assert_eq!(service_failure(refused).reference().as_deref(), Some("http/403/forbidden"));
        assert!(!is_service_reference(host_offline_error().reference().as_deref()));
    }

    #[test]
    fn ended_sessions_are_403_or_404() {
        let ended = Failure::Referenced { message: "x".into(), reference: Some("http/404/not_found".into()) };
        assert!(is_ended_session(&ended));
        let other = Failure::Referenced { message: "x".into(), reference: Some("http/500/internal".into()) };
        assert!(!is_ended_session(&other));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_thread_of_the_host_reaches_a_connected_client_in_order() {
        struct PlainCipher;
        impl crate::store::TokenCipher for PlainCipher {
            fn encrypt(&self, value: &str) -> Outcome<Vec<u8>> {
                Ok(value.as_bytes().to_vec())
            }
            fn decrypt(&self, value: &[u8]) -> Outcome<String> {
                Ok(String::from_utf8_lossy(value).into_owned())
            }
        }
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("servers.json");
        let config = crate::manager::ManagerConfig::new(path, Arc::new(PlainCipher), AppServices::default());
        let manager = crate::manager::RemoteServerManager::new(config);
        let seen: Arc<Mutex<Vec<Value>>> = Arc::default();
        let events = Arc::clone(&seen);
        manager
            .hub()
            .subscribe(move |name, args| {
                if name == "agent" {
                    lock(&events).push(args[1].clone());
                }
            })
            .keep();
        let at = "2026-12-16T23:47:55.010Z";
        let task = |state: &str| {
            json!({ "type": "agent-tasks-changed", "snapshot": { "agentId": "a1", "limit": 2, "tasks": [{
                "id": "t1", "agentId": "a1", "threadId": "th1", "origin": "user", "title": "Do", "state": state,
                "outcome": null, "hold": null, "activeTurnId": null, "progress": null, "error": null,
                "queuedMessages": [], "createdAt": at, "updatedAt": at, "closedAt": null,
            }] } })
        };
        let message = |id: &str, author: &str, text: &str| {
            json!({ "id": id, "turnId": "u1", "author": author, "text": text, "createdAt": at, "status": "completed" })
        };
        let mut card = message("m2", "assistant", "");
        card["itemType"] = json!("subagents");
        card["subagents"] = json!([{ "id": "s1", "title": "Look", "agentType": null, "prompt": null,
            "status": "running", "startedAt": at, "endedAt": null, "steps": [], "error": null }]);
        let talk = json!({ "type": "agent-task-conversation", "taskId": "t1", "snapshot": { "agentId": "a1",
            "threadId": "th1", "activeTurnId": "u1", "revision": 1,
            "messages": [message("m1", "user", "From another computer"), card, message("m3", "assistant", "Answer")] } });
        let mut sent = vec![task("running"), talk];
        sent.extend((2..302).map(|revision| {
            json!({ "type": "agent-task-conversation-delta", "taskId": "t1", "agentId": "a1", "threadId": "th1",
                "turnId": "u1", "messageId": "m4", "delta": "x", "createdAt": at, "revision": revision })
        }));
        sent.push(task("idle"));
        for (index, event) in sent.iter().enumerate() {
            let payload = codebot_team::events::optional_team_event(event, true).unwrap().unwrap();
            let frame = json!({ "version": 2, "type": "event", "sequence": index + 1, "payload": payload });
            manager.0.webrtc.0.handle_event("host-1", &frame.to_string());
        }
        for _ in 0..100 {
            if lock(&seen).len() >= sent.len() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(*lock(&seen), sent);
    }
}
