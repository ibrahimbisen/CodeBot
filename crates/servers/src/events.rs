//! `remote-server-event-stream.ts`: the event socket of each joined host (`GET /v1/events` as a WebSocket), the
//! connection state it gives, and the reconnects with backoff.
//!
//! The socket speaks `codebot-team-v1` with the session token as a second subprotocol (`codebot-token.<token>`), as
//! Node's WebSocket sends them. A failure before the socket opened asks `/v1/me` whether the host refused the
//! credentials (401 or 403: sign in again) or is out of reach. A `webrtc-v2` server has no socket: `ensure` connects
//! its WebRTC transport, whose events come through [`crate::webrtc_manager`].
use crate::error::{Failure, ProtocolCode, reference_from};
use crate::manager::{Inner, RemoteServerManager, lock};
use crate::store::StoredServer;
use crate::texts::text;
use crate::{decode, http, js};
use codebot_team::capabilities::TEAM_PROTOCOL_V1_WEBSOCKET;
use codebot_team::client_events::{ClientEvent, Form};
use codebot_team::conversation_changes::{self, ReceivedConversations};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_util::sync::CancellationToken;

const RECONNECT_BASE_MS: f64 = 1_000.0;
const RECONNECT_MAX_MS: f64 = 30_000.0;
/// The longest wait for a host that was online in the last 10 minutes: it is probably busy or restarts, so the
/// connection must be back soon after it answers again (not in TS, where the wait grows to 60 s).
const RECENT_HOST_RECONNECT_MAX_MS: f64 = 15_000.0;
const RECONNECT_JITTER: f64 = 0.2;
const SERVICE_AWAY_FIRST_RETRY_MS: f64 = 10_000.0;
const SERVICE_AWAY_RETRY_MS: f64 = 30_000.0;
const SERVICE_RETURN_SPREAD_MS: f64 = 1_000.0;
const RETRY_LOST_PAUSE_MS: f64 = 5_000.0;
const LINK_CHECK: Duration = Duration::from_secs(5);
const LINK_CHECK_LATE: Duration = Duration::from_secs(15);
const HOST_OFFLINE_RETRY_MS: f64 = 30_000.0;
const HOST_OFFLINE_UNFOCUSED_RETRY_MS: f64 = 60_000.0;
const SUSPENDED_RETRY: Duration = Duration::from_secs(5 * 60);
const HOST_RECENTLY_ONLINE_MS: f64 = 10.0 * 60_000.0;
const HOSTED_SERVER_START_RETRY_MS: f64 = 5_000.0;
const HEALTHY_MS: f64 = 30_000.0;
const PAYLOAD_LIMIT: usize = 1024 * 1024;
const INITIAL_BUFFER_LIMIT: usize = 1_000;
const EVENT_PROTOCOL: &str = "codebot-events";
const EVENT_SNAPSHOT_PROTOCOL: &str = "codebot-events-v2";
/// The capability of the runtime snapshots (`agent-runtime-snapshots`).
const RUNTIME_SNAPSHOTS_CAPABILITY: &str = "agent-runtime-snapshots";
/// How long a closing socket waits for the host's close frame before it is dropped.
const CLOSE_WAIT: Duration = Duration::from_secs(5);

/// The longest wait before the next try.
fn reconnect_limit(recently_online: bool) -> f64 {
    if recently_online { RECENT_HOST_RECONNECT_MAX_MS } else { RECONNECT_MAX_MS }
}

/// The wait before try number `attempt`, without the jitter: 1 s, 2 s, 4 s, ... to the limit.
fn reconnect_wait(attempt: u32, recently_online: bool) -> f64 {
    reconnect_limit(recently_online).min(RECONNECT_BASE_MS * 2_f64.powi(attempt.saturating_sub(1).min(64) as i32))
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct LinkCheck {
    at_ms: f64,
    address: Option<std::net::IpAddr>,
}

impl LinkCheck {
    fn now() -> Self {
        Self { at_ms: js::now_ms(), address: route_address() }
    }

    fn needs_reconnect(self, before: Self) -> bool {
        let late = self.at_ms - before.at_ms > (LINK_CHECK + LINK_CHECK_LATE).as_secs_f64() * 1_000.0;
        self.address.is_some() && (late || self.address != before.address)
    }
}

pub fn route_address() -> Option<std::net::IpAddr> {
    let socket = std::net::UdpSocket::bind(("0.0.0.0", 0)).ok()?;
    socket.connect(("1.1.1.1", 53)).ok()?;
    socket.local_addr().ok().map(|address| address.ip())
}

/// What the writer of a socket sends.
enum Outgoing {
    Text(String),
    Close(&'static str),
}

struct Controller {
    id: u64,
    cancel: CancellationToken,
}

/// An open socket (`readyState === OPEN` until [`Socket::close`]).
#[derive(Clone)]
struct Socket {
    id: u64,
    protocol: String,
    sender: mpsc::UnboundedSender<Outgoing>,
    open: Arc<std::sync::atomic::AtomicBool>,
}

impl Socket {
    fn is_open(&self) -> bool {
        self.open.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// `socket.send(text)`: a closing socket drops the text, as a WebSocket does.
    fn send(&self, text: String) {
        if self.is_open() {
            let _ = self.sender.send(Outgoing::Text(text));
        }
    }

    fn close(&self, reason: &'static str) {
        if self.open.swap(false, std::sync::atomic::Ordering::SeqCst) {
            let _ = self.sender.send(Outgoing::Close(reason));
        }
    }
}

/// The state of `RemoteEventStream`.
pub(crate) struct StreamState {
    enabled: bool,
    app_focused: bool,
    chat_window_servers: HashSet<String>,
    controllers: HashMap<String, Controller>,
    sockets: HashMap<String, Socket>,
    reconnect_timers: HashMap<String, tokio::task::JoinHandle<()>>,
    reconnect_attempts: HashMap<String, u32>,
    authentication_paused: HashSet<String>,
    offline_hosts: Vec<(String, f64)>,
    seen_online_at: HashMap<String, f64>,
    starting_hosts: HashSet<String>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
    next_id: u64,
    transport_connected_at: HashMap<String, f64>,
    transport_drops: HashMap<String, u32>,
    transport_attempts: HashSet<String>,
    service_away: bool,
    retried_lost_at: f64,
    watches_link: bool,
}

impl Default for StreamState {
    fn default() -> Self {
        Self {
            enabled: false,
            app_focused: true,
            chat_window_servers: HashSet::new(),
            controllers: HashMap::new(),
            sockets: HashMap::new(),
            reconnect_timers: HashMap::new(),
            reconnect_attempts: HashMap::new(),
            authentication_paused: HashSet::new(),
            offline_hosts: Vec::new(),
            seen_online_at: HashMap::new(),
            starting_hosts: HashSet::new(),
            tasks: Vec::new(),
            next_id: 0,
            transport_connected_at: HashMap::new(),
            transport_drops: HashMap::new(),
            transport_attempts: HashSet::new(),
            service_away: false,
            retried_lost_at: 0.0,
            watches_link: false,
        }
    }
}

impl StreamState {
    fn abort_controller(&mut self, server_id: &str) {
        if let Some(controller) = self.controllers.remove(server_id) {
            controller.cancel.cancel();
        }
    }

    fn cancel_timer(&mut self, server_id: &str) {
        if let Some(timer) = self.reconnect_timers.remove(server_id) {
            timer.abort();
        }
    }

    /// `#cancelPendingReconnect(serverId)`.
    fn cancel_pending_reconnect(&mut self, server_id: &str) {
        self.cancel_timer(server_id);
        self.offline_hosts.retain(|(id, _)| id != server_id);
        self.starting_hosts.remove(server_id);
    }

    /// `clearReconnectBackoff(serverId)`.
    fn clear_reconnect_backoff(&mut self, server_id: &str) {
        self.cancel_pending_reconnect(server_id);
        self.reconnect_attempts.remove(server_id);
        self.transport_drops.remove(server_id);
    }

    /// `resumeReconnect(serverId)`.
    fn resume_reconnect(&mut self, server_id: &str) {
        self.authentication_paused.remove(server_id);
        self.clear_reconnect_backoff(server_id);
    }
}

fn random_unit() -> f64 {
    let mut bytes = [0_u8; 8];
    if ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut bytes).is_err() {
        return 0.5;
    }
    (u64::from_le_bytes(bytes) >> 11) as f64 / (1_u64 << 53) as f64
}

pub(crate) trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

/// The TLS settings of the sockets: the certificates of the system, as for the requests (`http.rs`).
fn tls_connector() -> tokio_rustls::TlsConnector {
    tokio_rustls::TlsConnector::from(codebot_tls::for_rustls())
}

pub(crate) type Stream = tokio_tungstenite::WebSocketStream<Box<dyn Io>>;

/// Opens the socket: TCP (and TLS for `wss:`), then the WebSocket handshake with the subprotocols. The answer's
/// protocol is the second value.
pub(crate) async fn open_socket(url: &url::Url, protocols: &[String]) -> Result<(Stream, String), String> {
    let host = url.host_str().ok_or("no host")?.trim_start_matches('[').trim_end_matches(']').to_string();
    let secure = url.scheme() == "wss";
    let port = url.port_or_known_default().unwrap_or(if secure { 443 } else { 80 });
    let tcp = codebot_tls::tcp::connect(&host, port).await.map_err(|error| error.to_string())?;
    let _ = tcp.set_nodelay(true);
    let io: Box<dyn Io> = if secure {
        let name = tokio_rustls::rustls::pki_types::ServerName::try_from(host.clone()).map_err(|error| error.to_string())?;
        Box::new(tls_connector().connect(name, tcp).await.map_err(|error| error.to_string())?)
    } else {
        Box::new(tcp)
    };
    let mut request = url.as_str().into_client_request().map_err(|error| error.to_string())?;
    if !protocols.is_empty() {
        let header = protocols.join(", ");
        request
            .headers_mut()
            .insert("Sec-WebSocket-Protocol", header.parse().map_err(|_| "invalid protocol".to_string())?);
    }
    let config = tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default();
    let (stream, response) = tokio_tungstenite::client_async_with_config(request, io, Some(config))
        .await
        .map_err(|error| error.to_string())?;
    let protocol = response
        .headers()
        .get("Sec-WebSocket-Protocol")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    Ok((stream, protocol))
}

/// `projectsWireEvent(value)`: a projects event of the host, as the renderer gets it from a local server.
pub(crate) fn projects_wire_event(value: &Value) -> Option<Value> {
    let record = value.as_object()?;
    let identifier = |value: Option<&Value>| value.and_then(Value::as_str).is_some_and(|id| !id.is_empty() && id.len() <= 128);
    match record.get("type").and_then(Value::as_str)? {
        "projects-changed" => {
            let project_id = record.get("projectId")?;
            if !(project_id.is_null() || identifier(Some(project_id))) || !record.get("projects")?.is_array() {
                return None;
            }
            Some(json!({ "type": "projects-changed", "projectId": project_id, "projects": record.get("projects") }))
        }
        "project-chats-changed" => {
            if !identifier(record.get("projectId"))
                || !record.get("chats")?.is_array()
                || !record.get("removedTaskIds")?.as_array()?.iter().all(|id| identifier(Some(id)))
            {
                return None;
            }
            Some(json!({
                "type": "project-chats-changed",
                "projectId": record.get("projectId"),
                "chats": record.get("chats"),
                "removedTaskIds": record.get("removedTaskIds"),
            }))
        }
        "project-activity-changed" => {
            record.get("activity")?.as_array()?;
            Some(json!({ "type": "project-activity-changed", "activity": record.get("activity") }))
        }
        "project-sharing-changed" => {
            if !identifier(record.get("projectId")) {
                return None;
            }
            Some(json!({ "type": "project-sharing-changed", "projectId": record.get("projectId") }))
        }
        _ => None,
    }
}

/// What a message of the socket is.
enum Received {
    Ignore,
    Lost,
    Protocol(&'static str, &'static str),
    Event(Value, Value),
    Project(Value),
}

fn read_message(text: &str, conversations: &mut ReceivedConversations) -> Received {
    if text.len() > PAYLOAD_LIMIT {
        return Received::Protocol("error.remote.eventTooLarge", "Event payload is too large");
    }
    let invalid = Received::Protocol("error.remote.invalidJson", "Invalid event payload");
    let Some(value) = js::parse(text) else { return invalid };
    let value = match conversations.read(&value) {
        conversation_changes::Received::Other => value,
        conversation_changes::Received::Event(event) => event,
        conversation_changes::Received::Lost => return Received::Lost,
    };
    if let Some(project) = projects_wire_event(&value) {
        return Received::Project(project);
    }
    let decoded = match codebot_team::events::optional_team_event(&value, true) {
        Err(_) => return invalid,
        Ok(Some(optional)) => codebot_team::events::optional_team_event_to_current(&optional),
        Ok(None) => match codebot_team::event_adapter::decode_current_event(codebot_team::event_adapter::Version::V8, &value) {
            Err(_) => return invalid,
            Ok(codebot_team::v1_http::events::EventDecode::Unknown(_)) => return Received::Ignore,
            Ok(codebot_team::v1_http::events::EventDecode::Invalid(_)) => {
                return Received::Protocol("error.remote.invalidKnownEvent", "Invalid known event payload");
            }
            Ok(codebot_team::v1_http::events::EventDecode::Known(event)) => event,
        },
    };
    Received::Event(decoded, value)
}

impl Inner {
    /// A change of the shares of a project (`project-sharing-changed`): the cached files of this server are
    /// forgotten, so that a file of a chat that is no longer shared is not served from the cache.
    pub(crate) fn forget_attachments_of_changed_share(&self, server_id: &str, event: &Value) {
        if event.get("type").and_then(Value::as_str) == Some("project-sharing-changed") {
            self.files.forget(server_id);
        }
    }


    fn stream(&self) -> std::sync::MutexGuard<'_, StreamState> {
        lock(&self.stream)
    }

    pub(crate) fn stream_enabled(&self) -> bool {
        self.stream().enabled
    }

    pub(crate) fn spawn_task(self: &Arc<Self>, task: impl std::future::Future<Output = ()> + Send + 'static) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
        let handle = runtime.spawn(task);
        let mut stream = self.stream();
        stream.tasks.retain(|task| !task.is_finished());
        stream.tasks.push(handle);
    }

    /// `start()`.
    pub(crate) fn start_stream(self: &Arc<Self>) {
        self.stream().enabled = true;
        let ids: Vec<String> = lock(&self.store).servers.iter().map(|server| server.id().to_string()).collect();
        for id in ids {
            self.ensure(&id);
        }
        self.watch_link();
    }

    fn watch_link(self: &Arc<Self>) {
        if std::mem::replace(&mut self.stream().watches_link, true) {
            return;
        }
        let weak = Arc::downgrade(self);
        self.spawn_task(async move {
            let mut before = LinkCheck::now();
            loop {
                tokio::time::sleep(LINK_CHECK).await;
                let Some(this) = weak.upgrade() else { return };
                let now = LinkCheck::now();
                let manager = RemoteServerManager(Arc::clone(&this));
                if now.needs_reconnect(before) {
                    tracing::info!("The network changed or this computer slept: the connections to other computers are checked.");
                    this.webrtc.renew_signals().await;
                    this.wake();
                    manager.request_directory_refresh();
                } else {
                    manager.read_old_directory_again().await;
                }
                before = LinkCheck { address: now.address.or(before.address), ..now };
            }
        });
    }

    /// `stop()`.
    pub(crate) fn stop_stream(&self) {
        self.forget_usage_limit_waits();
        let mut stream = self.stream();
        stream.enabled = false;
        for (_, controller) in stream.controllers.drain() {
            controller.cancel.cancel();
        }
        for (_, timer) in stream.reconnect_timers.drain() {
            timer.abort();
        }
        stream.reconnect_attempts.clear();
        stream.offline_hosts.clear();
        stream.seen_online_at.clear();
        stream.authentication_paused.clear();
        stream.transport_connected_at.clear();
        stream.transport_drops.clear();
        stream.transport_attempts.clear();
        stream.service_away = false;
        stream.watches_link = false;
        for task in stream.tasks.drain(..) {
            task.abort();
        }
    }

    /// `send(serverId, event)`: a client event on an open socket.
    pub(crate) fn send_client_event(&self, server_id: &str, event: &ClientEvent) {
        if let Some(socket) = self.stream().sockets.get(server_id) {
            socket.send(codebot_team::client_events::to_json(event, Form::Wire));
        }
    }

    /// `refreshRuntimeSnapshots()`: a snapshot request on each open socket (or the agent state read again), a socket for
    /// each server without one.
    pub(crate) fn refresh_runtime_snapshots(self: &Arc<Self>) {
        let servers: Vec<(String, bool)> =
            lock(&self.store).servers.iter().map(|server| (server.id().to_string(), server.is_webrtc())).collect();
        for (server_id, webrtc) in servers {
            if webrtc {
                let transport = self.webrtc.clone();
                self.spawn_task(async move {
                    let _ = transport.request_runtime_snapshot(&server_id).await;
                });
                continue;
            }
            let socket = self.stream().sockets.get(&server_id).filter(|socket| socket.is_open()).cloned();
            let Some(socket) = socket else {
                self.ensure(&server_id);
                continue;
            };
            if self.supports_runtime_snapshots(&server_id, &socket.protocol) {
                socket.send(codebot_team::client_events::to_json(&ClientEvent::RuntimeSnapshotRequest, Form::Wire));
            } else {
                let this = Arc::clone(self);
                self.spawn_task(async move {
                    let _ = this.refresh_agent_state(&server_id).await;
                });
            }
        }
    }

    /// `syncScopes()`.
    pub(crate) fn sync_scopes(&self) {
        let sockets: Vec<(String, Socket)> =
            self.stream().sockets.iter().map(|(id, socket)| (id.clone(), socket.clone())).collect();
        for (server_id, socket) in sockets {
            self.send_event_scope(&server_id, &socket);
        }
    }

    /// `setChatWindowServers(serverIds)`.
    pub(crate) fn set_chat_window_servers(&self, server_ids: HashSet<String>) {
        self.stream().chat_window_servers = server_ids;
        self.sync_scopes();
    }

    /// `setAppFocused(focused)` of the stream.
    pub(crate) fn set_stream_focused(self: &Arc<Self>, focused: bool) {
        self.stream().app_focused = focused;
        if focused {
            self.retry_lost_servers();
        }
    }

    fn retry_lost_servers(self: &Arc<Self>) {
        let ids: Vec<String> = lock(&self.store).servers.iter().map(|server| server.id().to_string()).collect();
        {
            let mut stream = self.stream();
            let now = js::now_ms();
            if now - stream.retried_lost_at < RETRY_LOST_PAUSE_MS {
                return;
            }
            stream.retried_lost_at = now;
            for id in &ids {
                stream.cancel_timer(id);
                stream.offline_hosts.retain(|(offline, _)| offline != id);
            }
        }
        for id in ids {
            self.ensure(&id);
        }
    }

    pub(crate) fn mark_service_away(&self) {
        self.stream().service_away = true;
    }

    pub(crate) fn forget_reconnect_attempts(&self, server_id: &str) {
        self.stream().reconnect_attempts.remove(server_id);
    }

    pub(crate) fn reconnect_after_service_return(self: &Arc<Self>) {
        let mut stream = self.stream();
        if !std::mem::take(&mut stream.service_away) {
            return;
        }
        self.forget_directory_read();
        let waiting: Vec<String> = stream.reconnect_timers.keys().cloned().collect();
        for id in waiting {
            stream.clear_reconnect_backoff(&id);
            self.start_reconnect_timer(&mut stream, &id, random_unit() * SERVICE_RETURN_SPREAD_MS);
        }
    }

    fn is_first_lost_server(&self, server_id: &str) -> bool {
        let ids: Vec<String> =
            lock(&self.store).servers.iter().filter(|server| server.is_webrtc()).map(|server| server.id().to_string()).collect();
        let stream = self.stream();
        ids.iter().find(|id| !self.webrtc.is_connected(id) && !stream.authentication_paused.contains(*id)).is_some_and(|id| id == server_id)
    }

    /// `wake()`.
    pub(crate) fn wake(self: &Arc<Self>) {
        if !self.stream_enabled() {
            return;
        }
        let servers: Vec<(String, bool)> =
            lock(&self.store).servers.iter().map(|server| (server.id().to_string(), server.is_webrtc())).collect();
        self.attention_read(crate::LOCAL_SERVER_ID);
        for (server_id, webrtc) in servers {
            if self.stream().authentication_paused.contains(&server_id) {
                continue;
            }
            self.attention_read(&server_id);
            self.stream().clear_reconnect_backoff(&server_id);
            if webrtc {
                self.ensure_transport(&server_id, true);
            } else {
                self.restart(&server_id, false);
            }
        }
    }

    /// `retryNow(serverId)`.
    pub(crate) fn retry_now(self: &Arc<Self>, server_id: &str) {
        {
            let mut stream = self.stream();
            if !stream.reconnect_timers.contains_key(server_id) || stream.authentication_paused.contains(server_id) {
                return;
            }
            stream.cancel_timer(server_id);
            stream.offline_hosts.retain(|(id, _)| id != server_id);
        }
        self.ensure(server_id);
    }

    pub(crate) fn resume_after_bad_data(&self, server_id: &str) {
        let webrtc = lock(&self.store).find(server_id).is_some_and(StoredServer::is_webrtc);
        let bad_data = lock(&self.connections).issue_for(server_id).is_some_and(|issue| issue.code == "protocol_error");
        if !webrtc || !bad_data {
            return;
        }
        self.resume_reconnect(server_id);
        lock(&self.connections).set_state(server_id, "connecting");
        self.emit_changed();
    }

    /// `retryOfflineHosts()`.
    pub(crate) fn retry_offline_hosts(self: &Arc<Self>) {
        self.retry_offline_hosts_older_than(RECONNECT_MAX_MS);
    }

    /// Every host marked offline is tried again now, however recent its mark: the account said that its servers
    /// changed, so a host that was offline a moment ago (a computer that is still publishing itself) can be online.
    pub(crate) fn retry_all_offline_hosts(self: &Arc<Self>) {
        self.retry_offline_hosts_older_than(0.0);
    }

    fn retry_offline_hosts_older_than(self: &Arc<Self>, age_ms: f64) {
        let now = js::now_ms();
        let due: Vec<String> = {
            let mut stream = self.stream();
            let due: Vec<String> = stream
                .offline_hosts
                .iter()
                .filter(|(_, marked)| now - marked >= age_ms)
                .map(|(id, _)| id.clone())
                .collect();
            for id in &due {
                stream.offline_hosts.retain(|(offline, _)| offline != id);
                stream.cancel_timer(id);
            }
            due
        };
        for id in due {
            self.ensure(&id);
        }
    }

    /// `isReconnectSuspended(serverId)`.
    pub(crate) fn is_reconnect_suspended(&self, server_id: &str) -> bool {
        self.stream().authentication_paused.contains(server_id)
    }

    /// `suspendReconnect(serverId)`.
    pub(crate) fn suspend_reconnect(&self, server_id: &str) {
        let mut stream = self.stream();
        stream.authentication_paused.insert(server_id.to_string());
        stream.abort_controller(server_id);
        stream.sockets.remove(server_id);
    }

    /// `forget(serverId)`.
    pub(crate) fn forget_stream(&self, server_id: &str) {
        let mut stream = self.stream();
        stream.abort_controller(server_id);
        stream.cancel_timer(server_id);
        stream.reconnect_attempts.remove(server_id);
        stream.offline_hosts.retain(|(id, _)| id != server_id);
        stream.seen_online_at.remove(server_id);
        stream.starting_hosts.remove(server_id);
        stream.authentication_paused.remove(server_id);
        stream.sockets.remove(server_id);
        stream.transport_connected_at.remove(server_id);
        stream.transport_drops.remove(server_id);
    }

    /// `setHostStarting(serverId, starting)`: a hosted server that starts is tried again every 5 s.
    pub(crate) fn set_host_starting(self: &Arc<Self>, server_id: &str, starting: bool) {
        {
            let mut stream = self.stream();
            if !starting {
                stream.starting_hosts.remove(server_id);
                return;
            }
            stream.starting_hosts.insert(server_id.to_string());
            stream.offline_hosts.retain(|(id, _)| id != server_id);
            stream.cancel_timer(server_id);
        }
        self.schedule_reconnect(server_id);
    }

    pub(crate) fn retry_suspended_later(self: &Arc<Self>, server_id: &str) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
        let (weak, id) = (Arc::downgrade(self), server_id.to_string());
        runtime.spawn(async move {
            tokio::time::sleep(SUSPENDED_RETRY).await;
            let Some(this) = weak.upgrade() else { return };
            if this.is_reconnect_suspended(&id) && lock(&this.store).has(&id) {
                this.resume_reconnect(&id);
                this.ensure(&id);
            }
        });
    }

    /// `resumeReconnect(serverId)`.
    pub(crate) fn resume_reconnect(&self, server_id: &str) {
        self.stream().resume_reconnect(server_id);
    }

    /// `transportConnected(serverId)`.
    pub(crate) fn transport_connected(&self, server_id: &str) {
        let mut stream = self.stream();
        stream.cancel_pending_reconnect(server_id);
        match stream.transport_drops.get(server_id).copied() {
            Some(drops) if drops > 0 => {
                stream.reconnect_attempts.insert(server_id.to_string(), drops);
            }
            _ => {
                stream.reconnect_attempts.remove(server_id);
            }
        }
        stream.transport_connected_at.insert(server_id.to_string(), js::now_ms());
    }

    /// `transportDisconnected(serverId)`: whether this drop is the first of a series.
    pub(crate) fn transport_disconnected(&self, server_id: &str) -> bool {
        let mut stream = self.stream();
        let Some(connected_at) = stream.transport_connected_at.remove(server_id) else {
            return !stream.transport_drops.contains_key(server_id);
        };
        if js::now_ms() - connected_at >= HEALTHY_MS {
            stream.transport_drops.remove(server_id);
            stream.reconnect_attempts.remove(server_id);
            return true;
        }
        let drops = stream.transport_drops.get(server_id).copied().unwrap_or(0) + 1;
        stream.transport_drops.insert(server_id.to_string(), drops);
        drops == 1
    }

    /// `markSeenOnline(serverId)`.
    pub(crate) fn mark_seen_online(&self, server_id: &str) {
        self.stream().seen_online_at.insert(server_id.to_string(), js::now_ms());
    }

    /// `markHostOffline(serverId)`.
    pub(crate) fn mark_host_offline(self: &Arc<Self>, server_id: &str) {
        let rescheduled = {
            let mut stream = self.stream();
            stream.offline_hosts.retain(|(id, _)| id != server_id);
            stream.offline_hosts.push((server_id.to_string(), js::now_ms()));
            match stream.reconnect_timers.remove(server_id) {
                Some(timer) => {
                    timer.abort();
                    true
                }
                None => false,
            }
        };
        if rescheduled {
            self.schedule_reconnect(server_id);
        }
    }

    /// The `webrtc-v2` branch of `ensure(serverId, checkLiveConnection)`: one connect (or live check) at a time; a
    /// failure schedules a reconnect.
    pub(crate) fn ensure_transport(self: &Arc<Self>, server_id: &str, check_live: bool) {
        {
            let mut stream = self.stream();
            if !stream.enabled
                || stream.reconnect_timers.contains_key(server_id)
                || stream.authentication_paused.contains(server_id)
                || !stream.transport_attempts.insert(server_id.to_string())
            {
                return;
            }
        }
        let this = Arc::clone(self);
        let id = server_id.to_string();
        self.spawn_task(async move {
            let open = this.webrtc.is_connected(&id);
            let result = if check_live { this.webrtc.retry_when_online(&id).await } else { this.webrtc.connect_when_online(&id).await };
            this.stream().transport_attempts.remove(&id);
            if result.is_err() {
                this.schedule_reconnect(&id);
            } else if open && let Some(server) = lock(&this.store).find(&id).cloned() {
                this.show_open_link(&server);
            }
        });
    }

    /// `restart(serverId, resetBackoff)`.
    pub(crate) fn restart(self: &Arc<Self>, server_id: &str, reset_backoff: bool) {
        {
            let mut stream = self.stream();
            stream.abort_controller(server_id);
            stream.cancel_timer(server_id);
            if reset_backoff {
                stream.resume_reconnect(server_id);
            }
        }
        self.ensure(server_id);
    }

    /// `ensure(serverId)`: a socket for the server unless one runs, a reconnect waits or the reconnects are paused.
    pub(crate) fn ensure(self: &Arc<Self>, server_id: &str) {
        let Some(server) = lock(&self.store).find(server_id).cloned() else { return };
        if server.is_webrtc() {
            self.ensure_transport(server_id, false);
            return;
        }
        let controller = {
            let mut stream = self.stream();
            if !stream.enabled
                || stream.controllers.contains_key(server_id)
                || stream.reconnect_timers.contains_key(server_id)
                || stream.authentication_paused.contains(server_id)
            {
                return;
            }
            stream.next_id += 1;
            let controller = Controller { id: stream.next_id, cancel: CancellationToken::new() };
            let handle = (controller.id, controller.cancel.clone());
            stream.controllers.insert(server_id.to_string(), controller);
            handle
        };
        let this = Arc::clone(self);
        self.spawn_task(async move { this.connect_events(server, controller.0, controller.1).await });
    }

    /// `scheduleReconnect(serverId)`.
    pub(crate) fn schedule_reconnect(self: &Arc<Self>, server_id: &str) {
        if !lock(&self.store).has(server_id) {
            return;
        }
        let first_lost = self.is_first_lost_server(server_id);
        let mut stream = self.stream();
        if !stream.enabled || stream.reconnect_timers.contains_key(server_id) || stream.authentication_paused.contains(server_id) {
            return;
        }
        let attempt = stream.reconnect_attempts.get(server_id).copied().unwrap_or(0) + 1;
        stream.reconnect_attempts.insert(server_id.to_string(), attempt);
        let now = js::now_ms();
        let recently_online = stream.seen_online_at.get(server_id).is_some_and(|seen| now - seen < HOST_RECENTLY_ONLINE_MS);
        let service_limit = stream.service_away.then_some(if first_lost { SERVICE_AWAY_FIRST_RETRY_MS } else { SERVICE_AWAY_RETRY_MS });
        let host_offline = service_limit.is_none() && stream.offline_hosts.iter().any(|(id, _)| id == server_id) && !recently_online;
        let offline_delay = if stream.app_focused { HOST_OFFLINE_RETRY_MS } else { HOST_OFFLINE_UNFOCUSED_RETRY_MS };
        let maximum = if host_offline { offline_delay } else { service_limit.unwrap_or_else(|| reconnect_limit(recently_online)) };
        let exponential = if host_offline { offline_delay } else { maximum.min(reconnect_wait(attempt, false)) };
        let jitter = exponential * RECONNECT_JITTER * (random_unit() * 2.0 - 1.0);
        let delay = if stream.starting_hosts.contains(server_id) {
            HOSTED_SERVER_START_RETRY_MS
        } else {
            maximum.min(RECONNECT_BASE_MS.max((exponential + jitter).round()))
        };
        self.start_reconnect_timer(&mut stream, server_id, delay);
    }

    fn start_reconnect_timer(self: &Arc<Self>, stream: &mut StreamState, server_id: &str, delay: f64) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
        let weak = Arc::downgrade(self);
        let target = server_id.to_string();
        let timer = runtime.spawn(async move {
            tokio::time::sleep(Duration::from_millis(delay as u64)).await;
            let Some(this) = weak.upgrade() else { return };
            {
                let mut stream = this.stream();
                stream.reconnect_timers.remove(&target);
                stream.offline_hosts.retain(|(id, _)| *id != target);
            }
            this.ensure(&target);
        });
        stream.reconnect_timers.insert(server_id.to_string(), timer);
    }

    /// `#supportsRuntimeSnapshots(serverId, socket)`.
    fn supports_runtime_snapshots(&self, server_id: &str, protocol: &str) -> bool {
        if self.config.app_version.as_deref().is_some_and(|version| !version.is_empty()) {
            self.supports_capability(server_id, RUNTIME_SNAPSHOTS_CAPABILITY)
        } else {
            protocol == EVENT_SNAPSHOT_PROTOCOL
        }
    }

    /// `#advertises(serverId, capability)`.
    fn advertises(&self, server_id: &str, capability: &str) -> bool {
        if self.config.app_version.as_deref().is_none_or(str::is_empty) {
            return false;
        }
        let protocol = lock(&self.connections).compatibility_for(server_id).and_then(|compatibility| compatibility.negotiated_protocol);
        codebot_team::capabilities::registry().for_protocol(protocol).iter().any(|name| name == capability)
    }

    /// The main window or a chat window shows this server: its host sends the messages as they come.
    pub(crate) fn wants_conversations(&self, server_id: &str) -> bool {
        lock(&self.store).active_server_id == server_id || self.stream().chat_window_servers.contains(server_id)
    }

    /// `#sendEventScope(serverId, socket)`.
    fn send_event_scope(&self, server_id: &str, socket: &Socket) {
        let app_version = self.config.app_version.as_deref().is_some_and(|version| !version.is_empty());
        let applies = if app_version {
            socket.protocol == TEAM_PROTOCOL_V1_WEBSOCKET
        } else {
            self.supports_runtime_snapshots(server_id, &socket.protocol)
        };
        if !applies {
            return;
        }
        let include_conversations = self.wants_conversations(server_id);
        let capabilities = app_version.then(|| {
            let protocol =
                lock(&self.connections).compatibility_for(server_id).and_then(|compatibility| compatibility.negotiated_protocol);
            codebot_team::capabilities::registry().for_protocol(protocol)
        });
        socket.send(codebot_team::client_events::to_json(
            &ClientEvent::AgentEventScope { include_conversations, capabilities },
            Form::Wire,
        ));
    }

    /// `#eventCredentialsRefusalEffect(server)`: the host's refusal of `/v1/me`, as `(status, code)`.
    async fn credentials_refusal(self: &Arc<Self>, server: &crate::store::StoredServer) -> Option<(u16, Option<String>)> {
        let attempt: Result<(), Failure> = async {
            let compatibility = self.ensure_compatibility(server, false).await?;
            let options = self.request_protocol(&compatibility, http::JsonRequest {
                token: Some(self.token(server)?),
                ..Default::default()
            });
            let decoder = decode::decoder(|value| {
                if value.is_object() { Ok(value.clone()) } else { Err("Invalid team member.".into()) }
            });
            http::request_json(server.api_url(), "/v1/me", &decoder, &options).await.map(|_| ())
        }
        .await;
        match attempt {
            Err(Failure::Request { status, code, .. }) => Some((status, code)),
            _ => None,
        }
    }

    /// `#connectEvents(serverId)`.
    async fn connect_events(self: Arc<Self>, server: crate::store::StoredServer, controller: u64, cancel: CancellationToken) {
        let server_id = server.id().to_string();
        let mut opened_at = 0.0;
        let mut opened = false;
        let mut authentication_failed = false;
        let mut protocol_failed = false;
        let mut closed_code: Option<u16> = None;
        let attempt: Result<(), Failure> = async {
            let compatibility = self.ensure_compatibility(&server, true).await?;
            if cancel.is_cancelled() || !self.stream_enabled() || !lock(&self.store).has(&server_id) {
                return Ok(());
            }
            let app_version = self.config.app_version.as_deref().is_some_and(|version| !version.is_empty());
            let token = self.token(&server)?;
            let mut url = url::Url::parse(server.api_url())
                .and_then(|base| base.join("/v1/events"))
                .map_err(|error| Failure::Syntax(error.to_string()))?;
            let scheme = if url.scheme() == "https" { "wss" } else { "ws" };
            let _ = url.set_scheme(scheme);
            let protocols: Vec<String> = if app_version {
                vec![TEAM_PROTOCOL_V1_WEBSOCKET.to_string(), format!("codebot-token.{token}")]
            } else {
                vec![EVENT_SNAPSHOT_PROTOCOL.to_string(), EVENT_PROTOCOL.to_string(), format!("codebot-token.{token}")]
            };
            let opening = tokio::select! {
                () = cancel.cancelled() => return Ok(()),
                result = open_socket(&url, &protocols) => result,
            };
            let (stream, protocol) = match opening {
                Ok(opened) => opened,
                Err(_) => {
                    closed_code = Some(1006);
                    return Err(Failure::text("error.remote.eventsUnavailable"));
                }
            };
            let (mut writer, mut reader) = stream.split();
            let (sender, mut outgoing) = mpsc::unbounded_channel::<Outgoing>();
            let socket_id = controller;
            let socket = Socket {
                id: socket_id,
                protocol: protocol.clone(),
                sender,
                open: Arc::new(std::sync::atomic::AtomicBool::new(true)),
            };
            let writer_task = tokio::spawn(async move {
                while let Some(message) = outgoing.recv().await {
                    match message {
                        Outgoing::Text(text) => {
                            if writer.send(Message::text(text)).await.is_err() {
                                break;
                            }
                        }
                        Outgoing::Close(reason) => {
                            let frame = CloseFrame { code: CloseCode::Normal, reason: reason.into() };
                            let _ = writer.send(Message::Close(Some(frame))).await;
                            break;
                        }
                    }
                }
            });
            // `open`.
            opened = true;
            opened_at = js::now_ms();
            self.stream().sockets.insert(server_id.clone(), socket.clone());
            self.send_event_scope(&server_id, &socket);
            {
                let mut connections = lock(&self.connections);
                connections.mark_connected(&server_id);
                connections.set_compatibility(&server_id, compatibility);
            }
            self.stream().authentication_paused.remove(&server_id);
            self.clear_live_attention(&server_id);
            self.emit_changed();
            self.attention_read(&server_id);
            self.attention_read(crate::LOCAL_SERVER_ID);
            let ready = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let buffered: Arc<std::sync::Mutex<Vec<Value>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
            if self.supports_runtime_snapshots(&server_id, &protocol) {
                ready.store(true, std::sync::atomic::Ordering::SeqCst);
            } else {
                let this = Arc::clone(&self);
                let ready = Arc::clone(&ready);
                let buffered = Arc::clone(&buffered);
                let socket = socket.clone();
                let target = server_id.clone();
                self.spawn_task(async move {
                    match this.refresh_agent_state(&target).await {
                        Ok(()) => {
                            if this.stream().sockets.get(&target).is_none_or(|current| current.id != socket.id) {
                                return;
                            }
                            ready.store(true, std::sync::atomic::Ordering::SeqCst);
                            let events: Vec<Value> = std::mem::take(&mut *lock(&buffered));
                            for event in events {
                                this.forward_agent_event(&target, event, true).await;
                            }
                        }
                        Err(_) => socket.close("Initial agent state is unavailable"),
                    }
                });
            }
            let mut closing = false;
            let mut close_deadline: Option<tokio::time::Instant> = None;
            let mut conversations = ReceivedConversations::default();
            let error = loop {
                let next = tokio::select! {
                    () = cancel.cancelled(), if !closing => {
                        socket.close("Client stopped");
                        closing = true;
                        close_deadline = Some(tokio::time::Instant::now() + CLOSE_WAIT);
                        continue;
                    }
                    () = async {
                        match close_deadline {
                            Some(deadline) => tokio::time::sleep_until(deadline).await,
                            None => std::future::pending().await,
                        }
                    } => break None,
                    next = reader.next() => next,
                };
                match next {
                    None => break Some(()),
                    Some(Err(_)) => break Some(()),
                    Some(Ok(Message::Close(frame))) => {
                        closed_code = Some(frame.map_or(1005, |frame| u16::from(frame.code)));
                        break None;
                    }
                    Some(Ok(Message::Binary(_))) => {
                        protocol_failed = true;
                        self.report_error(&server_id, &Failure::protocol(ProtocolCode::ProtocolError, text("error.remote.binaryEvent")), None);
                        socket.close("Text event payloads are required");
                    }
                    Some(Ok(Message::Text(message))) => {
                        if closing {
                            continue;
                        }
                        match read_message(message.as_str(), &mut conversations) {
                            Received::Ignore => {}
                            Received::Lost => {
                                socket.close("A conversation state is missing");
                                closing = true;
                                close_deadline = Some(tokio::time::Instant::now() + CLOSE_WAIT);
                            }
                            Received::Protocol(key, reason) => {
                                protocol_failed = true;
                                self.report_error(&server_id, &Failure::protocol(ProtocolCode::ProtocolError, text(key)), None);
                                socket.close(reason);
                                closing = true;
                                close_deadline = Some(tokio::time::Instant::now() + CLOSE_WAIT);
                            }
                            Received::Project(event) => {
                                self.forget_attachments_of_changed_share(&server_id, &event);
                                self.hub.publish("projectEvent", &json!([server_id, event]));
                            }
                            Received::Event(mut event, wire) => {
                                if self.advertises(&server_id, http::SKILL_LEARNING_CAPABILITY) {
                                    http::add_skill_suggestion_names(&mut event, &wire);
                                }
                                if self.advertises(&server_id, http::PROMPT_DETAIL_CAPABILITY) {
                                    http::add_prompt_question_details(&mut event, &wire);
                                }
                                if !self.dispatch_event(&server_id, event, &ready, &buffered) {
                                    socket.close("Initial agent event buffer is full");
                                    closing = true;
                                    close_deadline = Some(tokio::time::Instant::now() + CLOSE_WAIT);
                                }
                            }
                        }
                    }
                    Some(Ok(_)) => {}
                }
            };
            socket.open.store(false, std::sync::atomic::Ordering::SeqCst);
            drop(socket);
            writer_task.abort();
            {
                let mut stream = self.stream();
                if stream.sockets.get(&server_id).is_some_and(|current| current.id == socket_id) {
                    stream.sockets.remove(&server_id);
                }
            }
            if error.is_some() {
                // An abnormal closure: Node's WebSocket fires `error`, then `close` with 1006.
                closed_code = Some(1006);
                return Err(Failure::text("error.remote.eventsUnavailable"));
            }
            if !cancel.is_cancelled() && !protocol_failed {
                lock(&self.connections).set_state(&server_id, "offline");
                self.mark_presence_offline(&server_id);
                self.emit_changed();
            }
            Ok(())
        }
        .await;
        if let Err(failure) = attempt
            && !cancel.is_cancelled()
        {
            if matches!(failure, Failure::Protocol { .. }) {
                protocol_failed = true;
                self.report_error(&server_id, &failure, None);
            } else {
                let refused = if opened { None } else { self.credentials_refusal(&server).await };
                authentication_failed = refused.as_ref().is_some_and(|(status, _)| *status == 401 || *status == 403);
                let refused_reference = refused.as_ref().and_then(|(status, code)| {
                    let status = status.to_string();
                    match code.as_deref() {
                        Some(code) => reference_from(&["http", &status, code]),
                        None => reference_from(&["http", &status]),
                    }
                });
                if authentication_failed {
                    let failure = Failure::Request {
                        status: 401,
                        message: text("error.remote.signInAgain"),
                        code: None,
                        reference: refused_reference,
                    };
                    self.report_error(&server_id, &failure, None);
                } else {
                    let reference = refused_reference.or_else(|| closed_code.map(|code| format!("ws/close/{code}")));
                    let applied = lock(&self.connections).report_unreachable(&server_id, reference.as_deref());
                    if applied.suspended {
                        self.suspend_server(&server_id);
                    }
                    self.mark_presence_offline(&server_id);
                    self.emit_changed();
                }
            }
        }
        {
            let mut stream = self.stream();
            if stream.controllers.get(&server_id).is_some_and(|current| current.id == controller) {
                stream.controllers.remove(&server_id);
            }
            if opened_at > 0.0 && js::now_ms() - opened_at >= HEALTHY_MS {
                stream.reconnect_attempts.remove(&server_id);
            }
        }
        if !cancel.is_cancelled() && !authentication_failed && !protocol_failed {
            self.schedule_reconnect(&server_id);
        }
    }

    /// The `message` branches after the decode. False when the initial agent event buffer is full.
    fn dispatch_event(
        self: &Arc<Self>,
        server_id: &str,
        event: Value,
        ready: &Arc<std::sync::atomic::AtomicBool>,
        buffered: &Arc<std::sync::Mutex<Vec<Value>>>,
    ) -> bool {
        let kind = event.get("type").and_then(Value::as_str).unwrap_or_default().to_string();
        match kind.as_str() {
            "team-identity" => self.apply_server_identity(
                server_id,
                event.get("serverName").cloned().unwrap_or(Value::Null),
                event.get("logoVersion").cloned().unwrap_or(Value::Null),
            ),
            "team-presence" => self.accept_presence(server_id, event.get("snapshot").cloned().unwrap_or(Value::Null)),
            "team-direct-message" => self.hub.publish("directMessage", &json!([server_id, event])),
            "team-direct-typing" => self.hub.publish("directTyping", &json!([server_id, event])),
            "host-restart" => self.apply_host_restart(server_id, &event),
            "host-appearance" => self.apply_host_appearance(server_id, event.get("appearance").cloned().unwrap_or(Value::Null)),
            "machine-alert" => self.hub.publish("machineAlert", &json!([server_id, event])),
            "live-voice" => self.hub.publish("liveVoice", &json!([server_id, event])),
            "client-browser-command" => {}
            _ => {
                if !ready.load(std::sync::atomic::Ordering::SeqCst) {
                    let mut queue = lock(buffered);
                    if queue.len() >= INITIAL_BUFFER_LIMIT {
                        return false;
                    }
                    queue.push(event);
                } else {
                    let this = Arc::clone(self);
                    let target = server_id.to_string();
                    let forward = async move { this.forward_agent_event(&target, event, false).await };
                    self.begin_in_order(forward, |rest| self.spawn_task(rest));
                }
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_are_read_as_the_typescript_stream_reads_them() {
        let read_message = |text: &str| read_message(text, &mut ReceivedConversations::default());
        assert!(matches!(read_message("{"), Received::Protocol("error.remote.invalidJson", _)));
        assert!(matches!(read_message(&"x".repeat(PAYLOAD_LIMIT + 1)), Received::Protocol("error.remote.eventTooLarge", _)));
        assert!(matches!(read_message(r#"{"type":"no-such-event"}"#), Received::Ignore));
        assert!(matches!(
            read_message(r#"{"type":"project-activity-changed","activity":[]}"#),
            Received::Project(event) if event == json!({"type": "project-activity-changed", "activity": []})
        ));
    }

    #[test]
    fn the_events_of_a_group_chat_reach_the_window_as_agent_events() {
        let read_message = |text: &str| read_message(text, &mut ReceivedConversations::default());
        let typing = r#"{"type":"channel-typing","channelId":"c1","memberId":"m2","typing":true}"#;
        let people = r#"{"type":"channel-people-changed","channelId":"c1"}"#;
        let changed = r#"{"type":"channels-changed","channelId":"c1","revision":4}"#;
        for (text, kind) in [(typing, "channel-typing"), (people, "channel-people-changed"), (changed, "channels-changed")] {
            match read_message(text) {
                Received::Event(event, _) => {
                    assert_eq!(event["type"], kind);
                    assert_eq!(event["channelId"], "c1");
                    assert!(codebot_team::agent_events::is_agent_event(&event), "the window decodes {kind}: {event}");
                }
                _ => panic!("{kind} must be an event"),
            }
        }
        // A broken typing event is a protocol error, as for any known event.
        assert!(matches!(read_message(r#"{"type":"channel-typing","channelId":"c1"}"#), Received::Protocol(..)));
    }

    #[test]
    fn a_host_that_was_just_online_is_tried_often() {
        let waits = |recent| (1..=8).map(|attempt| reconnect_wait(attempt, recent)).collect::<Vec<_>>();
        assert_eq!(waits(true), [1e3, 2e3, 4e3, 8e3, 15e3, 15e3, 15e3, 15e3]);
        assert_eq!(waits(false), [1e3, 2e3, 4e3, 8e3, 16e3, 30e3, 30e3, 30e3]);
    }

    #[test]
    fn a_changed_network_or_a_sleep_starts_a_reconnect() {
        let home = Some(std::net::IpAddr::from([192, 168, 1, 5]));
        let phone = Some(std::net::IpAddr::from([172, 20, 10, 2]));
        let at = |at_ms, address| LinkCheck { at_ms, address };
        assert!(!at(5_000.0, home).needs_reconnect(at(0.0, home)));
        assert!(at(5_000.0, phone).needs_reconnect(at(0.0, home)));
        assert!(at(5_000.0, home).needs_reconnect(at(0.0, None)));
        assert!(at(60_000.0, home).needs_reconnect(at(0.0, home)));
        assert!(!at(60_000.0, None).needs_reconnect(at(0.0, home)));
    }

    async fn tries_after_an_offline_answer(focused: bool, wait: u64) -> u32 {
        const HOST: &str = "436be359-9459-41b2-9fb2-5db276b6d239";
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("servers.json");
        let server = json!({
            "id": HOST, "name": "Studio", "apiUrl": format!("webrtc://{HOST}"), "fingerprint": "", "username": "max@example.com",
            "encryptedToken": "", "remoteDesktopAvailable": false, "logoVersion": null, "role": "member", "transport": "webrtc-v2",
        });
        std::fs::write(&path, serde_json::to_vec(&json!({ "version": 1, "activeServerId": "local", "servers": [server] })).unwrap()).unwrap();
        let config = crate::manager::ManagerConfig::new(path, Arc::new(PlainCipher), codebot_app_services::AppServices::default());
        let manager = RemoteServerManager::new(config);
        manager.initialize().await.unwrap();
        {
            let mut stream = manager.0.stream();
            stream.enabled = true;
            stream.app_focused = focused;
        }
        manager.0.mark_host_offline(HOST);
        manager.0.schedule_reconnect(HOST);
        tokio::time::sleep(Duration::from_secs(wait)).await;
        manager.0.stream().reconnect_attempts.get(HOST).copied().unwrap_or(0)
    }

    struct PlainCipher;
    use crate::error::Outcome;
    impl crate::store::TokenCipher for PlainCipher {
        fn encrypt(&self, value: &str) -> Outcome<Vec<u8>> {
            Ok(value.as_bytes().to_vec())
        }
        fn decrypt(&self, value: &[u8]) -> Outcome<String> {
            Ok(String::from_utf8_lossy(value).into_owned())
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_computer_that_the_service_calls_offline_is_tried_again_within_a_minute() {
        assert!(tries_after_an_offline_answer(true, 37).await > 1);
        assert!(tries_after_an_offline_answer(false, 73).await > 1);
    }

    #[test]
    fn the_jitter_is_a_unit_value() {
        for _ in 0..100 {
            let value = random_unit();
            assert!((0.0..1.0).contains(&value));
        }
    }
}
