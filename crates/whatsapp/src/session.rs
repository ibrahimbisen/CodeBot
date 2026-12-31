//! One linked WhatsApp account kept connected (port of `src/backend/messaging/whatsapp/whatsapp-session.ts`):
//! reconnects with backoff, the close decisions, the silence and stall watchdog, the send queue per chat
//! with the server ack, echoes of own posts, the LID address of contacts and the cached web version.
//!
//! Tasks (pattern D7): the session spawns nothing. Its owner runs [`WhatsAppSession::run`] (one future, with a
//! cancellation token) for as long as the session lives. `start`, `reconnect` and a closed connection only ask
//! that loop for a new connection attempt; the attempt runs the client's driver and the watchdog inside it.
use crate::binary::jid::{is_lid_user, is_pn_user, jid_normalized_user};
use crate::client::{Client, ClientConfig, ClientDriver, ClientError, ClientEvent, GroupMetadata, Receipt, RelayOptions};
use crate::compose::{self, Quoted};
use crate::message::{generate_message_id, WaMessage};
use crate::payload::{Browser, PayloadConfig, WaVersion, DEFAULT_VERSION};
use crate::proto;
use crate::repository::SignalRepository;
use crate::socket::{reason, CloseReason, Dialer, SocketConfig, SocketError};
use crate::store::DeviceStore;
use futures_util::future::BoxFuture;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, Notify};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

const VERSION_META: &str = "wa-version";
const UNREAD_LIMIT: usize = 200;
const CHAT_MEMORY_LIMIT: usize = 1_000;
const ECHO_LIMIT: usize = 5_000;
const BACKOFF_START_MS: f64 = 2_000.0;
const BACKOFF_MAX_MS: f64 = 30_000.0;
const BACKOFF_FACTOR: f64 = 1.8;
const BACKOFF_JITTER: f64 = 0.25;
const FAILING_AFTER_ATTEMPTS: u32 = 12;
const STALL_LIMIT: usize = 3;
const SEND_ATTEMPTS: u32 = 3;

/// The timings (the tests make them short).
#[derive(Debug, Clone)]
pub struct Timings {
    pub keep_alive: Duration,
    pub connect_timeout: Duration,
    pub query_timeout: Duration,
    pub stable: Duration,
    pub watchdog_silence: Duration,
    pub watchdog_interval: Duration,
    pub stall: Duration,
    pub stall_window: Duration,
    pub send_deadline: Duration,
    pub ack_wait: Duration,
    pub lid_wait: Duration,
    pub no_lid_ttl: Duration,
    pub chat_pacing: Duration,
    pub echo_ttl: Duration,
    pub group_cache: Duration,
    /// Multiplies the backoff (1.0 in the app).
    pub backoff_scale: f64,
}

impl Default for Timings {
    fn default() -> Self {
        Timings {
            keep_alive: Duration::from_secs(25),
            connect_timeout: Duration::from_secs(60),
            query_timeout: Duration::from_secs(60),
            stable: Duration::from_secs(60),
            watchdog_silence: Duration::from_secs(90),
            watchdog_interval: Duration::from_secs(15),
            stall: Duration::from_secs(5 * 60),
            stall_window: Duration::from_secs(60 * 60),
            send_deadline: Duration::from_secs(5 * 60),
            ack_wait: Duration::from_secs(10),
            lid_wait: Duration::from_secs(5),
            no_lid_ttl: Duration::from_secs(10 * 60),
            chat_pacing: Duration::from_secs(1),
            echo_ttl: Duration::from_secs(20 * 60),
            group_cache: Duration::from_secs(5 * 60),
            backoff_scale: 1.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    Connecting,
    Open,
    Reconnecting,
    Failing,
    LoggedOut,
    Replaced,
    Unreachable,
    Stopped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseDecision {
    Fatal,
    Replaced,
    Restart,
    Timeout,
    Unreachable,
    Retry,
}

/// `closeDecision`.
pub fn close_decision(code: Option<u16>, pairing: bool, restarted_once: bool, code_shown: bool) -> CloseDecision {
    match code {
        Some(reason::LOGGED_OUT) | Some(reason::FORBIDDEN) | Some(reason::MULTIDEVICE_MISMATCH) => {
            return CloseDecision::Fatal
        }
        Some(reason::CONNECTION_REPLACED) => return CloseDecision::Replaced,
        Some(reason::RESTART_REQUIRED) => return CloseDecision::Restart,
        _ => {}
    }
    if pairing && !code_shown {
        return CloseDecision::Unreachable;
    }
    if pairing && code == Some(reason::TIMED_OUT) {
        return if restarted_once { CloseDecision::Timeout } else { CloseDecision::Restart };
    }
    CloseDecision::Retry
}

/// `backoffDelay`: 2 s × 1.8^attempt, at most 30 s, ±25 %.
pub fn backoff_delay(attempt: u32, random: f64) -> Duration {
    let base = (BACKOFF_START_MS * BACKOFF_FACTOR.powi(attempt as i32)).min(BACKOFF_MAX_MS);
    Duration::from_millis((base * (1.0 - BACKOFF_JITTER + 2.0 * BACKOFF_JITTER * random)).round() as u64)
}

/// What a session reports.
#[derive(Debug, Clone)]
pub enum SessionEvent {
    State(SessionState),
    Qr(String),
    /// New messages (`messages.upsert`); `append` is Baileys' `type: 'append'` (the offline backlog).
    Messages { messages: Vec<WaMessage>, append: bool },
    Receipt(Receipt),
}

/// Why a send failed (the TypeScript error texts, which the adapter maps).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SendError {
    #[error("not_connected")]
    NotConnected,
    #[error("place_read_only")]
    ReadOnly,
    #[error("not_confirmed")]
    NotConfirmed,
    /// The server refused the post (`WhatsAppRefusedError`).
    #[error("refused: {0}")]
    Refused(String),
    #[error("{0}")]
    Other(String),
}

pub type VersionFetcher = Arc<dyn Fn() -> BoxFuture<'static, Option<WaVersion>> + Send + Sync>;

pub struct SessionOptions {
    pub store: Arc<DeviceStore>,
    pub dialer: Arc<dyn Dialer + Send + Sync>,
    pub pairing: bool,
    pub fetch_version: Option<VersionFetcher>,
    pub read_only: Arc<dyn Fn(&str) -> bool + Send + Sync>,
    pub timings: Timings,
    /// The noise certificate root (`WA_CERT_PUBLIC_KEY`; the tests use their own).
    pub cert_root: [u8; 32],
    pub media: crate::media::MediaHttp,
}

/// A send to make (`AnyMessageContent` already turned into a message by `compose`; a file is uploaded by the send
/// itself, on the connection it is sent on, as `sendMessage` does with `{ image: { url } }`).
#[derive(Debug, Clone, Default)]
pub struct Outgoing {
    pub message: proto::Message,
    pub quoted: Option<Quoted>,
    pub message_id: Option<String>,
    /// A file to upload; `message` is then ignored.
    pub media: Option<OutgoingMedia>,
}

impl Outgoing {
    pub fn new(message: proto::Message) -> Self {
        Outgoing { message, ..Default::default() }
    }
}

/// A file to send (`{ image: { url }, mimetype, width, height }` or `{ document: { url }, fileName, mimetype }`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutgoingMedia {
    pub path: std::path::PathBuf,
    pub kind: OutgoingMediaKind,
    pub mimetype: String,
    pub caption: Option<String>,
    pub mentions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutgoingMediaKind {
    Image { size: Option<(u32, u32)> },
    Document { file_name: String },
}

#[derive(Debug, Clone)]
pub struct Sent {
    pub id: String,
    pub message: proto::Message,
}

type AckResult = Result<Option<String>, &'static str>;

struct Inner {
    started: bool,
    state: SessionState,
    pairing: bool,
    browser_name: String,
    client: Option<Arc<Client>>,
    /// Increased for every connection: events of an old one are ignored.
    generation: u64,
    connect_cancel: Option<CancellationToken>,
    /// The connection attempt `run` makes next: its generation, the wait before it, and its cancel token.
    connect_request: Option<(u64, Duration, CancellationToken)>,
    attempt: u32,
    restarted_once: bool,
    code_shown: bool,
    opened_at: Option<Instant>,
    opened_at_ms: i64,
    history_sent: bool,
    history_sent_at_open: bool,
    stalls: Vec<Instant>,
    version: Option<WaVersion>,
    listeners: Vec<mpsc::UnboundedSender<SessionEvent>>,
    /// Listeners of the state and QR events only (`onState` and `onQr`): they do not take the unread messages.
    status_listeners: Vec<mpsc::UnboundedSender<SessionEvent>>,
    unread: VecDeque<SessionEvent>,
    acks: HashMap<String, oneshot::Sender<AckResult>>,
    echoes: HashMap<String, Instant>,
    echo_order: VecDeque<String>,
    last_send: HashMap<String, Instant>,
    post_chats: Memory<String>,
    no_lid: Memory<Instant>,
    groups: HashMap<String, (GroupMetadata, Instant)>,
    chat_queues: HashMap<String, Arc<tokio::sync::Mutex<()>>>,
}

struct ConnectionEvents {
    session: Arc<WhatsAppSession>,
    events: mpsc::Receiver<ClientEvent>,
}

impl Drop for ConnectionEvents {
    fn drop(&mut self) {
        self.events.close();
        while let Ok(event) = self.events.try_recv() {
            self.session.on_late_event(event);
        }
    }
}

/// A map that forgets its oldest entries past `CHAT_MEMORY_LIMIT` (`remember`).
struct Memory<V> {
    map: HashMap<String, V>,
    order: VecDeque<String>,
}

impl<V> Default for Memory<V> {
    fn default() -> Self {
        Memory {
            map: HashMap::new(),
            order: VecDeque::new(),
        }
    }
}

impl<V> Memory<V> {
    fn put(&mut self, key: String, value: V) {
        self.order.retain(|k| *k != key);
        self.order.push_back(key.clone());
        self.map.insert(key, value);
        if self.order.len() > CHAT_MEMORY_LIMIT
            && let Some(oldest) = self.order.pop_front() {
                self.map.remove(&oldest);
            }
    }

    fn get(&self, key: &str) -> Option<&V> {
        self.map.get(key)
    }
}

pub struct WhatsAppSession {
    store: Arc<DeviceStore>,
    dialer: Arc<dyn Dialer + Send + Sync>,
    fetch_version: Option<VersionFetcher>,
    read_only: Arc<dyn Fn(&str) -> bool + Send + Sync>,
    timings: Timings,
    cert_root: [u8; 32],
    media: crate::media::MediaHttp,
    inner: Mutex<Inner>,
    opened: Notify,
    /// Wakes `run` when `connect_request` was set.
    wake: Notify,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn parse_version(text: Option<String>) -> Option<WaVersion> {
    let parts: Vec<u32> = serde_json::from_str(&text?).ok()?;
    (parts.len() == 3).then(|| [parts[0], parts[1], parts[2]])
}

/// `fetchLatestWaWebVersion`: the client revision in `https://web.whatsapp.com/sw.js` (5 s).
pub fn web_version_fetcher() -> VersionFetcher {
    Arc::new(|| {
        Box::pin(async {
            tokio::task::spawn_blocking(|| {
                let agent: ureq::Agent = ureq::Agent::config_builder()
                    .tls_config(codebot_tls::for_ureq())
                    .timeout_global(Some(Duration::from_secs(5)))
                    .build()
                    .into();
                let mut response = agent
                    .get("https://web.whatsapp.com/sw.js")
                    .header("sec-fetch-site", "none")
                    .header(
                        "user-agent",
                        "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
                    )
                    .call()
                    .ok()?;
                let text = response.body_mut().read_to_string().ok()?;
                client_revision(&text).map(|revision| [2, 3000, revision])
            })
            .await
            .ok()
            .flatten()
        })
    })
}

/// The `client_revision` number of `sw.js` (`/\\?"client_revision\\?":\s*(\d+)/`).
pub fn client_revision(text: &str) -> Option<u32> {
    let at = text.find("client_revision")?;
    let rest = &text[at + "client_revision".len()..];
    let rest = rest.strip_prefix("\\\"").or_else(|| rest.strip_prefix('"'))?;
    let rest = rest.strip_prefix(':')?.trim_start();
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

fn move_key(key: &mut proto::MessageKey, jid: &str, address: &str) {
    if key.remote_jid.as_deref() == Some(jid) {
        key.remote_jid = Some(address.to_string());
    }
}

impl WhatsAppSession {
    pub fn new(options: SessionOptions) -> Arc<Self> {
        Arc::new(WhatsAppSession {
            store: options.store,
            dialer: options.dialer,
            fetch_version: options.fetch_version,
            read_only: options.read_only,
            timings: options.timings,
            cert_root: options.cert_root,
            media: options.media,
            inner: Mutex::new(Inner {
                started: false,
                state: SessionState::Stopped,
                pairing: options.pairing,
                browser_name: "CodeBot".into(),
                client: None,
                generation: 0,
                connect_cancel: None,
                connect_request: None,
                attempt: 0,
                restarted_once: false,
                code_shown: false,
                opened_at: None,
                opened_at_ms: 0,
                history_sent: false,
                history_sent_at_open: false,
                stalls: Vec::new(),
                version: None,
                listeners: Vec::new(),
                status_listeners: Vec::new(),
                unread: VecDeque::new(),
                acks: HashMap::new(),
                echoes: HashMap::new(),
                echo_order: VecDeque::new(),
                last_send: HashMap::new(),
                post_chats: Memory::default(),
                no_lid: Memory::default(),
                groups: HashMap::new(),
                chat_queues: HashMap::new(),
            }),
            opened: Notify::new(),
            wake: Notify::new(),
        })
    }

    /// The session's loop (pattern D7): makes the connection attempts that `start`, `reconnect` and closed
    /// connections ask for, one at a time, until `cancel`. Then the session is stopped. The owner runs this
    /// once, for the life of the session.
    pub async fn run(self: Arc<Self>, cancel: CancellationToken) {
        loop {
            let (generation, delay, attempt) = tokio::select! {
                _ = cancel.cancelled() => break,
                request = self.next_request() => request,
            };
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = attempt.cancelled() => {}
                _ = Arc::clone(&self).connect(generation, delay) => {}
            }
        }
        self.stop();
    }

    async fn next_request(&self) -> (u64, Duration, CancellationToken) {
        loop {
            if let Some(request) = self.lock().connect_request.take() {
                return request;
            }
            // `notify_one` keeps a permit when nobody waits, so a request set before this line is not missed.
            self.wake.notified().await;
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn state(&self) -> SessionState {
        self.lock().state
    }

    pub fn store(&self) -> &Arc<DeviceStore> {
        &self.store
    }

    /// When the connection opened (ms since 1970; 0 before) and whether history had been sent by then
    /// (`upsertWindow`).
    pub fn upsert_window(&self) -> (i64, bool) {
        let inner = self.lock();
        (inner.opened_at_ms, inner.history_sent_at_open)
    }

    /// The client while the connection is open.
    pub fn client(&self) -> Option<Arc<Client>> {
        let inner = self.lock();
        (inner.state == SessionState::Open).then(|| inner.client.clone()).flatten()
    }

    /// Events from now on; messages that came before the first listener are delivered first.
    pub fn subscribe(&self) -> mpsc::UnboundedReceiver<SessionEvent> {
        let (sender, receiver) = mpsc::unbounded_channel();
        let mut inner = self.lock();
        for event in inner.unread.drain(..) {
            let _ = sender.send(event);
        }
        inner.listeners.push(sender);
        receiver
    }

    /// The state and QR events from now on (`onState` and `onQr`). Unlike [`WhatsAppSession::subscribe`], this
    /// listener does not take the messages that came before the first message listener.
    pub fn subscribe_status(&self) -> mpsc::UnboundedReceiver<SessionEvent> {
        let (sender, receiver) = mpsc::unbounded_channel();
        self.lock().status_listeners.push(sender);
        receiver
    }

    fn emit(inner: &mut Inner, event: SessionEvent) {
        if matches!(event, SessionEvent::State(_) | SessionEvent::Qr(_)) {
            inner.status_listeners.retain(|l| !l.is_closed());
            for listener in &inner.status_listeners {
                let _ = listener.send(event.clone());
            }
        }
        inner.listeners.retain(|l| !l.is_closed());
        if inner.listeners.is_empty() {
            if matches!(event, SessionEvent::Messages { .. }) && inner.unread.len() < UNREAD_LIMIT {
                inner.unread.push_back(event);
            }
            return;
        }
        for listener in &inner.listeners {
            let _ = listener.send(event.clone());
        }
    }

    fn set_state(inner: &mut Inner, state: SessionState) {
        if inner.state == state {
            return;
        }
        inner.state = state;
        Self::emit(inner, SessionEvent::State(state));
    }

    pub fn finish_pairing(&self) {
        self.lock().pairing = false;
    }

    /// `start`: `code_link` links with a phone number code (the browser is then `Chrome`).
    pub fn start(self: &Arc<Self>, code_link: bool) {
        {
            let mut inner = self.lock();
            if inner.started {
                return;
            }
            inner.started = true;
            inner.history_sent = self.store.linked();
            inner.browser_name = if code_link { "Chrome".into() } else { "CodeBot".into() };
            inner.attempt = 0;
            inner.stalls.clear();
            Self::set_state(&mut inner, SessionState::Connecting);
        }
        self.spawn_connect(Duration::ZERO);
    }

    pub fn reconnect(self: &Arc<Self>) {
        {
            let mut inner = self.lock();
            if !inner.started || matches!(inner.state, SessionState::LoggedOut | SessionState::Replaced) {
                return;
            }
            if inner.state == SessionState::Failing {
                inner.stalls.clear();
            }
            inner.attempt = 0;
            Self::drop_client(&mut inner);
            Self::set_state(&mut inner, SessionState::Reconnecting);
        }
        self.spawn_connect(Duration::ZERO);
    }

    pub fn stop(&self) {
        let mut inner = self.lock();
        inner.started = false;
        Self::drop_client(&mut inner);
        Self::set_state(&mut inner, SessionState::Stopped);
        drop(inner);
        self.opened.notify_waiters();
    }

    pub async fn request_pairing_code(&self, phone_number: &str) -> Result<String, SendError> {
        let client = self.lock().client.clone().ok_or(SendError::NotConnected)?;
        client
            .request_pairing_code(phone_number)
            .await
            .map_err(|e| SendError::Other(e.to_string()))
    }

    pub async fn logout(&self) {
        let client = self.client();
        self.lock().started = false;
        if let Some(client) = client {
            let _ = client.logout().await;
        }
        let mut inner = self.lock();
        Self::drop_client(&mut inner);
        Self::set_state(&mut inner, SessionState::Stopped);
    }

    pub fn is_own_post(&self, message_id: &str) -> bool {
        let echo = {
            let inner = self.lock();
            inner
                .echoes
                .get(message_id)
                .is_some_and(|at| at.elapsed() < self.timings.echo_ttl)
        };
        echo || self.store.has_outbound(message_id).unwrap_or(false)
    }

    pub async fn group_metadata(&self, jid: &str) -> Result<GroupMetadata, SendError> {
        if let Some((metadata, at)) = self.lock().groups.get(jid)
            && at.elapsed() < self.timings.group_cache {
                return Ok(metadata.clone());
            }
        let client = self.client().ok_or(SendError::NotConnected)?;
        let metadata = client
            .group_metadata(jid)
            .await
            .map_err(|e| SendError::Other(e.to_string()))?;
        self.lock().groups.insert(jid.to_string(), (metadata.clone(), Instant::now()));
        Ok(metadata)
    }

    fn cached_group(&self, jid: &str) -> Option<GroupMetadata> {
        let inner = self.lock();
        inner
            .groups
            .get(jid)
            .filter(|(_, at)| at.elapsed() < self.timings.group_cache)
            .map(|(m, _)| m.clone())
    }

    /// `registered`: which of these numbers have WhatsApp (`None` when the server gave no answer).
    pub async fn registered(&self, numbers: &[String]) -> Result<Option<Vec<String>>, SendError> {
        let client = self.client().ok_or(SendError::NotConnected)?;
        let found = client
            .on_whatsapp(numbers)
            .await
            .map_err(|e| SendError::Other(e.to_string()))?;
        Ok(Some(found.iter().map(|j| jid_normalized_user(j)).collect()))
    }

    /// `downloadWhatsAppMedia`: the plain bytes of a media message. Over HTTP only when the connection is not open;
    /// media the server no longer has is asked from the phone again once, which needs the connection
    /// (`not_connected` without one). Fails with `file_too_large` past `max_bytes`.
    pub async fn download_media(&self, message: &WaMessage, max_bytes: u64) -> Result<Vec<u8>, String> {
        if let Some(client) = self.client() {
            return client.download_media(message, max_bytes).await.map_err(|error| {
                let text = error.to_string();
                if text == crate::media::MediaError::TooLarge.to_string() { "file_too_large".to_string() } else { text }
            });
        }
        let content = message.message.as_ref().ok_or("file_unavailable")?;
        let media = crate::media::downloadable(content).ok_or("file_unavailable")?;
        let keys = crate::media::media_keys(&media.media_key, media.kind).map_err(|e| e.to_string())?;
        let url = crate::media::download_url(media.direct_path.as_deref(), media.url.as_deref()).ok_or("file_unavailable")?;
        let http = self.media.clone();
        let result = tokio::task::spawn_blocking(move || http.download(&url, &keys, max_bytes))
            .await
            .map_err(|e| e.to_string())?;
        match result {
            Ok(bytes) => Ok(bytes),
            Err(crate::media::MediaError::TooLarge) => Err("file_too_large".into()),
            Err(error) if error.is_gone() => Err("not_connected".into()),
            Err(error) => Err(error.to_string()),
        }
    }

    pub async fn groups(&self) -> Result<Vec<GroupMetadata>, SendError> {
        let client = self.client().ok_or(SendError::NotConnected)?;
        let all = client.groups().await.map_err(|e| SendError::Other(e.to_string()))?;
        let mut inner = self.lock();
        for metadata in &all {
            inner.groups.insert(metadata.id.clone(), (metadata.clone(), Instant::now()));
        }
        Ok(all)
    }

    async fn wa_version(&self) -> WaVersion {
        if let Some(version) = self.lock().version {
            return version;
        }
        let cached = parse_version(self.store.get_meta(VERSION_META).ok().flatten());
        let fetched = match &self.fetch_version {
            Some(fetch) => fetch().await,
            None => None,
        };
        if let Some(fetched) = fetched {
            let text = serde_json::to_string(&fetched.to_vec()).unwrap_or_default();
            let _ = self.store.set_meta(VERSION_META, &text);
            self.lock().version = Some(fetched);
        }
        fetched.or(cached).unwrap_or(DEFAULT_VERSION)
    }

    /// Asks `run` for a new connection attempt after `delay`; a running attempt is cancelled.
    fn spawn_connect(&self, delay: Duration) {
        let cancel = CancellationToken::new();
        {
            let mut inner = self.lock();
            if let Some(old) = inner.connect_cancel.replace(cancel.clone()) {
                old.cancel();
            }
            inner.generation += 1;
            let generation = inner.generation;
            inner.connect_request = Some((generation, delay, cancel));
        }
        self.wake.notify_one();
    }

    async fn connect(self: Arc<Self>, generation: u64, delay: Duration) {
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        if !self.lock().started {
            return;
        }
        let version = self.wa_version().await;
        let (browser, current) = {
            let inner = self.lock();
            (Browser::mac_os(&inner.browser_name), inner.started && inner.client.is_none() && inner.generation == generation)
        };
        if !current {
            return;
        }
        let mut socket = SocketConfig::new(PayloadConfig {
            version,
            browser,
            sync_full_history: false,
            country_code: "US".into(),
            push_name: None,
        });
        socket.keep_alive = self.timings.keep_alive;
        socket.connect_timeout = self.timings.connect_timeout;
        socket.query_timeout = self.timings.query_timeout;
        socket.cert_root = self.cert_root;
        let mut config = ClientConfig::new(socket);
        config.media = self.media.clone();
        let repo = Arc::new(SignalRepository::new(Arc::clone(&self.store)));
        let connected = Client::connect(self.dialer.as_ref(), Arc::clone(&self.store), repo, config).await;
        let (client, events, driver) = match connected {
            Ok(connected) => connected,
            Err(error) => {
                let code = match &error {
                    SocketError::Closed(why) => Some(why.code),
                    SocketError::Timeout => Some(reason::TIMED_OUT),
                    _ => None,
                };
                tracing::warn!("WhatsApp: connecting failed: {error}");
                self.on_close(generation, CloseReason::new(code.unwrap_or(0), error.to_string()), code);
                return;
            }
        };
        {
            let mut inner = self.lock();
            if inner.generation != generation || !inner.started {
                client.close(CloseReason::new(reason::CONNECTION_CLOSED, "Connection Terminated"));
                return;
            }
            inner.client = Some(Arc::clone(&client));
        }
        self.drive(generation, client, events, driver).await;
    }

    /// Runs one open connection: the client's driver, its events and the watchdog, until it closes or a newer
    /// attempt replaces it. When this future is dropped, the driver is dropped with it (the socket closes).
    async fn drive(
        self: &Arc<Self>,
        generation: u64,
        client: Arc<Client>,
        events: mpsc::Receiver<ClientEvent>,
        driver: ClientDriver,
    ) {
        let mut events = ConnectionEvents { session: Arc::clone(self), events };
        let stop_driver = CancellationToken::new();
        let driver = driver.run(stop_driver.clone());
        tokio::pin!(driver);
        let mut driver_done = false;
        let interval = self.timings.watchdog_interval;
        let mut watchdog = tokio::time::interval_at(Instant::now() + interval, interval);
        let mut opened = false;
        loop {
            let event = tokio::select! {
                _ = &mut driver, if !driver_done => {
                    driver_done = true;
                    continue;
                }
                _ = watchdog.tick(), if opened => {
                    if self.watch(generation, &client) {
                        continue;
                    }
                    break;
                }
                event = events.events.recv() => event,
            };
            let Some(event) = event else { break };
            if self.lock().generation != generation {
                self.on_late_event(event);
                client.close(CloseReason::new(reason::CONNECTION_CLOSED, "Connection Terminated"));
                break;
            }
            match event {
                ClientEvent::Qr(qr) => {
                    let mut inner = self.lock();
                    inner.code_shown = true;
                    Self::emit(&mut inner, SessionEvent::Qr(qr));
                }
                ClientEvent::Paired => {}
                ClientEvent::Open => {
                    self.on_open(generation);
                    if !opened {
                        opened = true;
                        watchdog.reset();
                    }
                }
                ClientEvent::PendingNotificationsDone { .. } => {}
                ClientEvent::Message(message) => self.on_message(*message),
                ClientEvent::Receipt(receipt) => Self::emit(&mut self.lock(), SessionEvent::Receipt(receipt)),
                ClientEvent::MessageAck { id, error } => {
                    if let Some(waiter) = self.lock().acks.remove(&id) {
                        let _ = waiter.send(Ok(error));
                    }
                }
                ClientEvent::Closed(why) => {
                    let code = Some(why.code);
                    self.on_close(generation, why, code);
                    break;
                }
            }
        }
        stop_driver.cancel();
        if !driver_done {
            let _ = tokio::time::timeout(Duration::from_secs(2), driver).await;
        }
    }

    fn on_message(&self, message: WaMessage) {
        let mut inner = self.lock();
        if inner.pairing && !self.store.linked() {
            return;
        }
        let append = message.offline;
        Self::emit(&mut inner, SessionEvent::Messages { messages: vec![message], append });
    }

    fn on_late_event(&self, event: ClientEvent) {
        if let ClientEvent::Message(message) = event {
            self.on_message(*message);
        }
    }

    fn on_open(self: &Arc<Self>, generation: u64) {
        {
            let mut inner = self.lock();
            if inner.generation != generation {
                return;
            }
            inner.opened_at = Some(Instant::now());
            inner.opened_at_ms = now_ms();
            inner.history_sent_at_open = inner.history_sent;
            if self.store.linked() {
                inner.history_sent = true;
            }
            Self::set_state(&mut inner, SessionState::Open);
        }
        self.opened.notify_waiters();
    }

    fn on_close(self: &Arc<Self>, generation: u64, why: CloseReason, code: Option<u16>) {
        let delay = {
            let mut inner = self.lock();
            if inner.generation != generation {
                return;
            }
            if code == Some(reason::CLIENT_TOO_OLD) {
                inner.version = None;
            }
            let decision = close_decision(code, inner.pairing && !self.store.linked(), inner.restarted_once, inner.code_shown);
            if inner.opened_at.is_some_and(|at| at.elapsed() >= self.timings.stable) {
                inner.attempt = 0;
            }
            Self::drop_client(&mut inner);
            tracing::warn!(
                "A WhatsApp socket closed (code {:?}, {decision:?}): {}",
                code,
                why.message.chars().filter(|c| !c.is_ascii_digit()).take(200).collect::<String>()
            );
            if !inner.started {
                return;
            }
            match decision {
                CloseDecision::Fatal => {
                    inner.started = false;
                    Self::set_state(&mut inner, SessionState::LoggedOut);
                    return;
                }
                CloseDecision::Replaced => {
                    inner.started = false;
                    Self::set_state(&mut inner, SessionState::Replaced);
                    return;
                }
                CloseDecision::Timeout | CloseDecision::Unreachable => {
                    inner.started = false;
                    let state = if decision == CloseDecision::Timeout {
                        SessionState::Stopped
                    } else {
                        SessionState::Unreachable
                    };
                    Self::set_state(&mut inner, state);
                    return;
                }
                CloseDecision::Restart => {
                    inner.restarted_once = true;
                    Self::set_state(&mut inner, SessionState::Reconnecting);
                    Duration::ZERO
                }
                CloseDecision::Retry => {
                    let delay = backoff_delay(inner.attempt, rand::random::<f64>()).mul_f64(self.timings.backoff_scale);
                    inner.attempt += 1;
                    let state = if inner.attempt >= FAILING_AFTER_ATTEMPTS {
                        SessionState::Failing
                    } else {
                        SessionState::Reconnecting
                    };
                    Self::set_state(&mut inner, state);
                    delay
                }
            }
        };
        self.spawn_connect(delay);
    }

    /// One watchdog check of an open connection (every `watchdog_interval`): reconnects after
    /// `watchdog_silence` without a frame, and counts a node handler that is stuck for `stall` (once history
    /// was sent). False when the connection was given up (this attempt ends).
    fn watch(self: &Arc<Self>, generation: u64, client: &Arc<Client>) -> bool {
        let history_sent_at_open = {
            let inner = self.lock();
            if inner.generation != generation {
                return false;
            }
            if inner.state != SessionState::Open {
                return true;
            }
            inner.history_sent_at_open
        };
        if client.socket().last_received().elapsed() >= self.timings.watchdog_silence {
            tracing::warn!("A WhatsApp socket went silent; reconnecting.");
            self.reconnect();
            return false;
        }
        if history_sent_at_open
            && client.handling_since().is_some_and(|since| since.elapsed() >= self.timings.stall)
        {
            self.stalled();
            return false;
        }
        true
    }

    fn stalled(self: &Arc<Self>) {
        let stop = {
            let mut inner = self.lock();
            let window = self.timings.stall_window;
            inner.stalls.retain(|at| at.elapsed() < window);
            inner.stalls.push(Instant::now());
            inner.stalls.len() >= STALL_LIMIT
        };
        tracing::warn!(
            "A WhatsApp socket stopped delivering messages (message_stalled, {}).",
            if stop { "stop" } else { "reconnect" }
        );
        if !stop {
            self.reconnect();
            return;
        }
        let mut inner = self.lock();
        Self::drop_client(&mut inner);
        Self::set_state(&mut inner, SessionState::Failing);
    }

    fn drop_client(inner: &mut Inner) {
        if let Some(cancel) = inner.connect_cancel.take() {
            cancel.cancel();
        }
        // Events of the old connection are ignored from here on.
        inner.generation += 1;
        for (_, waiter) in inner.acks.drain() {
            let _ = waiter.send(Err("closed"));
        }
        if let Some(client) = inner.client.take() {
            client.close(CloseReason::new(reason::CONNECTION_CLOSED, "Connection Terminated"));
        }
    }

    /// `send`: one at a time per chat, waits for the server ack, tries again on a new connection.
    pub async fn send(self: &Arc<Self>, jid: &str, outgoing: Outgoing) -> Result<Sent, SendError> {
        let queue = {
            let mut inner = self.lock();
            Arc::clone(inner.chat_queues.entry(jid.to_string()).or_default())
        };
        let result = {
            let _turn = queue.lock().await;
            self.send_now(jid, outgoing).await
        };
        let mut inner = self.lock();
        if inner.chat_queues.get(jid).is_some_and(|q| Arc::strong_count(q) == 2 && Arc::ptr_eq(q, &queue)) {
            inner.chat_queues.remove(jid);
        }
        result
    }

    async fn open_client(&self, deadline: Instant) -> Result<Arc<Client>, SendError> {
        loop {
            let notified = self.opened.notified();
            if let Some(client) = self.client() {
                return Ok(client);
            }
            if !self.lock().started || Instant::now() >= deadline {
                return Err(SendError::NotConnected);
            }
            let _ = tokio::time::timeout_at(deadline, notified).await;
        }
    }

    async fn send_now(self: &Arc<Self>, jid: &str, outgoing: Outgoing) -> Result<Sent, SendError> {
        let mut message_id = outgoing.message_id.clone();
        let deadline = Instant::now() + self.timings.send_deadline;
        let mut attempt = 1;
        loop {
            let unsure = move |error: SendError| if attempt > 1 { SendError::NotConfirmed } else { error };
            let client = self.open_client(deadline).await.map_err(unsure)?;
            let post_chat = compose::edited_or_deleted_id(&outgoing.message)
                .and_then(|id| self.lock().post_chats.get(&id).cloned());
            let address = match post_chat {
                Some(address) => address,
                None => self.address(&client, jid).await,
            };
            let gap = {
                let inner = self.lock();
                let pacing = self.timings.chat_pacing.mul_f64(1.0 + rand::random::<f64>() / 2.0);
                inner
                    .last_send
                    .get(jid)
                    .map(|at| pacing.saturating_sub(at.elapsed()))
                    .unwrap_or(Duration::ZERO)
            };
            if !gap.is_zero() {
                tokio::time::sleep(gap).await;
            }
            if (self.read_only)(jid) {
                return Err(SendError::ReadOnly);
            }
            let me = client.user_id().unwrap_or_default();
            let id = message_id
                .get_or_insert_with(|| generate_message_id(Some(&me), (now_ms() / 1000) as u64))
                .clone();
            self.remember_echo(&id);
            let mut message = match &outgoing.media {
                None => outgoing.message.clone(),
                Some(media) => match media_message(&client, media).await {
                    Ok(message) => message,
                    Err(error) => {
                        return Err(unsure(SendError::Other(error)));
                    }
                },
            };
            let mut quoted = outgoing.quoted.clone();
            if address != jid {
                if let Some(key) = compose::target_key_mut(&mut message) {
                    move_key(key, jid, &address);
                }
                if let Some(q) = quoted.as_mut()
                    && q.key.remote_jid == jid {
                        q.key.remote_jid = address.clone();
                    }
            }
            let message = compose::finish(message, &address, quoted.as_ref(), &me);
            let (sender, receiver) = oneshot::channel();
            self.lock().acks.insert(id.clone(), sender);
            let options = RelayOptions {
                message_id: Some(id.clone()),
                use_user_devices_cache: true,
                group: if crate::binary::jid::is_jid_group(&address) {
                    self.cached_group(&address)
                } else {
                    None
                },
                additional_attributes: edit_attributes(&message),
                ..Default::default()
            };
            let relayed = client.relay_message(&address, &message, options).await;
            self.lock().last_send.insert(jid.to_string(), Instant::now());
            // A failed relay is not tried again (as `socket.sendMessage` throwing in the TypeScript); only a
            // connection that closes before the ack is.
            if let Err(error) = relayed {
                self.lock().acks.remove(&id);
                return Err(unsure(match error {
                    ClientError::Socket(SocketError::Closed(_)) => SendError::NotConnected,
                    other => SendError::Other(other.to_string()),
                }));
            }
            let result = match tokio::time::timeout(self.timings.ack_wait, receiver).await {
                Ok(Ok(result)) => result,
                Ok(Err(_)) => Err("closed"),
                Err(_) => Err("timeout"),
            };
            let only_waiter = {
                let mut inner = self.lock();
                inner.acks.remove(&id);
                inner.acks.is_empty()
            };
            match result {
                Err(why) => {
                    let same = self.lock().client.as_ref().is_some_and(|c| Arc::ptr_eq(c, &client));
                    if why == "timeout" && same && only_waiter {
                        tracing::warn!("A WhatsApp socket stopped delivering messages (post_unconfirmed, reconnect).");
                        self.reconnect();
                    }
                    if attempt >= SEND_ATTEMPTS || !self.lock().started {
                        return Err(SendError::NotConfirmed);
                    }
                    attempt += 1;
                    continue;
                }
                Ok(Some(error)) => {
                    return Err(if attempt > 1 {
                        SendError::NotConfirmed
                    } else {
                        SendError::Refused(error)
                    });
                }
                Ok(None) => {}
            }
            let _ = self.store.put_outbound(&id, &prost::Message::encode_to_vec(&message));
            if is_pn_user(jid) {
                self.lock().post_chats.put(id.clone(), address.clone());
            }
            return Ok(Sent { id, message });
        }
    }

    /// The LID of a contact's phone number, if known within `lid_wait` (`#address`).
    async fn address(&self, client: &Arc<Client>, jid: &str) -> String {
        let own = client.user_id().map(|me| jid_normalized_user(&me));
        if !is_pn_user(jid) || own.as_deref() == Some(jid) {
            return jid.to_string();
        }
        if self
            .lock()
            .no_lid
            .get(jid)
            .is_some_and(|at| at.elapsed() < self.timings.no_lid_ttl)
        {
            return jid.to_string();
        }
        match tokio::time::timeout(self.timings.lid_wait, client.lid_for_pn(jid)).await {
            Ok(Ok(Some(lid))) if is_lid_user(&lid) => jid_normalized_user(&lid),
            Ok(Ok(_)) => {
                self.lock().no_lid.put(jid.to_string(), Instant::now());
                jid.to_string()
            }
            _ => {
                tracing::warn!("WhatsApp: no LID for a contact in time; the post goes to the phone number.");
                jid.to_string()
            }
        }
    }

    fn remember_echo(&self, id: &str) {
        let mut inner = self.lock();
        inner.echoes.insert(id.to_string(), Instant::now());
        inner.echo_order.push_back(id.to_string());
        while inner.echoes.len() > ECHO_LIMIT {
            let Some(oldest) = inner.echo_order.pop_front() else { break };
            inner.echoes.remove(&oldest);
        }
    }
}

/// `getMessageType`-dependent stanza attributes: `edit` for edits (1), deletes (7) and pins (2)
/// (`relayMessage`: `getEditAttribute`). An admin deleting someone else's group message would be 8;
/// CodeBot only deletes its own posts.
fn edit_attributes(message: &proto::Message) -> std::collections::BTreeMap<String, String> {
    let mut attrs = std::collections::BTreeMap::new();
    if let Some(protocol) = &message.protocol_message {
        match protocol.r#type {
            Some(t) if t == proto::message::protocol_message::Type::MessageEdit as i32 => {
                attrs.insert("edit".into(), "1".into());
            }
            Some(t) if t == proto::message::protocol_message::Type::Revoke as i32 => {
                attrs.insert("edit".into(), "7".into());
            }
            _ => {}
        }
    } else if message.pin_in_chat_message.is_some() {
        attrs.insert("edit".into(), "2".into());
    }
    attrs
}

/// `prepareWAMessageMedia` for the files CodeBot sends: reads the file, encrypts and uploads it on this connection.
async fn media_message(client: &Arc<Client>, media: &OutgoingMedia) -> Result<proto::Message, String> {
    let path = media.path.clone();
    let plain = tokio::task::spawn_blocking(move || std::fs::read(path))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    let kind = match media.kind {
        OutgoingMediaKind::Image { .. } => crate::media::MediaType::Image,
        OutgoingMediaKind::Document { .. } => crate::media::MediaType::Document,
    };
    let (encrypted, uploaded) = client.upload_media(plain, kind).await.map_err(|e| e.to_string())?;
    let now_seconds = now_ms() / 1000;
    let message = match &media.kind {
        OutgoingMediaKind::Image { size } => proto::Message {
            image_message: Some(Box::new(crate::media::image_message(
                &encrypted,
                &uploaded,
                &media.mimetype,
                *size,
                media.caption.clone(),
                now_seconds,
            ))),
            ..Default::default()
        },
        OutgoingMediaKind::Document { file_name } => proto::Message {
            document_message: Some(Box::new(crate::media::document_message(
                &encrypted,
                &uploaded,
                &media.mimetype,
                file_name,
                media.caption.clone(),
                now_seconds,
            ))),
            ..Default::default()
        },
    };
    Ok(compose::with_caption_mentions(message, &media.mentions))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_decisions() {
        assert_eq!(close_decision(Some(401), false, false, false), CloseDecision::Fatal);
        assert_eq!(close_decision(Some(403), true, true, true), CloseDecision::Fatal);
        assert_eq!(close_decision(Some(411), false, false, false), CloseDecision::Fatal);
        assert_eq!(close_decision(Some(440), false, false, false), CloseDecision::Replaced);
        assert_eq!(close_decision(Some(515), true, false, false), CloseDecision::Restart);
        assert_eq!(close_decision(Some(428), true, false, false), CloseDecision::Unreachable);
        assert_eq!(close_decision(Some(408), true, false, true), CloseDecision::Restart);
        assert_eq!(close_decision(Some(408), true, true, true), CloseDecision::Timeout);
        assert_eq!(close_decision(Some(408), false, true, true), CloseDecision::Retry);
        assert_eq!(close_decision(None, false, false, false), CloseDecision::Retry);
    }

    #[test]
    fn backoff() {
        assert_eq!(backoff_delay(0, 0.5), Duration::from_millis(2000));
        assert_eq!(backoff_delay(1, 0.5), Duration::from_millis(3600));
        assert_eq!(backoff_delay(0, 0.0), Duration::from_millis(1500));
        assert_eq!(backoff_delay(0, 1.0), Duration::from_millis(2500));
        assert_eq!(backoff_delay(20, 0.5), Duration::from_millis(30_000));
    }

    #[test]
    fn version_text() {
        assert_eq!(client_revision(r#"x \"client_revision\": 1012345678, y"#), Some(1_012_345_678));
        assert_eq!(client_revision(r#"{"client_revision":42}"#), Some(42));
        assert_eq!(client_revision("nothing"), None);
        assert_eq!(parse_version(Some("[2,3000,5]".into())), Some([2, 3000, 5]));
        assert_eq!(parse_version(Some("[2,3000]".into())), None);
    }
}
