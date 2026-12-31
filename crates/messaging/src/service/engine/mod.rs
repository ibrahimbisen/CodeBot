//! The loop of `MessagingService` (messaging-service.ts) in Rust: the live connections (identify, transport, states,
//! rate limits, restarts), inbound messages routed to agents, the status posts of turns, approvals and Stop buttons,
//! the outbound posts of agents and the context sources of the threads.
//!
//! The connect and disconnect flows, the orchestrators and the overview stay in the TypeScript service, which hands
//! the connections that have a Rust driver to this loop (`src/main/rust-bridge/messaging-service.ts`). What the loop
//! needs of the agent threads, the agents and the credential file goes through [`ServicePorts`].
//!
//! Runtime (D7): every task is owned by the service's `JoinSet` and ends with it; timers watch the service's
//! cancel token (and the connection's, for its own timers). State lives behind a std `Mutex` that is never held
//! across an `await`.
mod activity;
mod outbound;
mod receive;

use receive::Intake;
pub use outbound::{HistoryScope, OutboundSend, PostOutcome};

use super::drivers::{DriverRegistry, RegisteredDriver};
use super::ports::{ConnectionHooks, LoopStore, PortError, ServicePorts};
use super::status_posts::{PostTarget, StatusPost, StatusPosts, StopButton, write_atomically};
use crate::direct::DirectErrorCode;
use crate::direct::vault::TokenVault;
use crate::store::{ConnectionChanges, ConnectionRecord};
use crate::types::{
    AdapterError, AdapterResult, AnswerFile, ConnectionIdentity, ConnectionState, ContextEntry,
    DriverOptions, HistoryFilter, InboundAction, InboundFile, InboundMessage, IngressAnswer,
    IngressDelivery, MessageBody, MessageTarget, MessagingAdapter, MessagingPlaces,
    MessagingTransport, Platform, RecentMessages, StatusReaction, TransportSink, UploadResult,
};
use async_trait::async_trait;
use futures_util::future::BoxFuture;
use serde::Serialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

pub(crate) const APPROVAL_TEXT_LIMIT: usize = 2_500;
pub(crate) const PROGRESS_TEXT_LIMIT: usize = 1_000;
const RECENT_MESSAGES: usize = 2_000;
pub(crate) const RESOLVED_APPROVALS: usize = 200;
const QUEUED_TRANSPORT_WAIT: Duration = Duration::from_secs(60);
const IDENTIFY_RETRY: Duration = Duration::from_secs(30);
const SETTLE_RETRY: Duration = Duration::from_secs(60);
pub(crate) const FINAL_POST_ATTEMPTS: u32 = 5;
pub(crate) const RECEIVE_NAME_DEADLINE: Duration = Duration::from_secs(5);
pub(crate) const RECEIVE_CONTEXT_DEADLINE: Duration = Duration::from_secs(5);
/// How long `stop` waits for running work before it aborts it.
const STOP_WAIT: Duration = Duration::from_secs(10);
/// `REPLY_CHARACTERS` of messaging-prompt.ts (the text a ping keeps).
pub(crate) const REPLY_CHARACTERS: usize = 4_000;

/// A loop operation failed. The service logs it (`A messaging action failed.`) and goes on.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ServiceError {
    #[error(transparent)]
    Adapter(#[from] AdapterError),
    #[error(transparent)]
    Port(#[from] PortError),
    #[error("{0}")]
    Failed(String),
}

impl ServiceError {
    /// What the log keeps of the error: its kind and code, never the text (it can hold user data).
    fn log_code(&self) -> String {
        match self {
            ServiceError::Adapter(AdapterError::Telegram { error_code, .. }) => {
                format!("telegram_{error_code}")
            }
            ServiceError::Adapter(AdapterError::Discord { code, .. })
            | ServiceError::Adapter(AdapterError::Slack { code, .. }) => code.clone(),
            ServiceError::Adapter(AdapterError::WhatsAppRefused { code }) => {
                format!("whatsapp_{code}")
            }
            ServiceError::Adapter(AdapterError::WhatsAppPartlySent(_)) => {
                "whatsapp_partly_sent".into()
            }
            ServiceError::Adapter(AdapterError::Connection(state)) => state_name(*state).into(),
            ServiceError::Adapter(AdapterError::Other(_)) => "adapter".into(),
            ServiceError::Port(_) => "port".into(),
            ServiceError::Failed(_) => "failed".into(),
        }
    }
}

pub(crate) fn warn(error: &ServiceError, message: &str) {
    tracing::warn!(code = %error.log_code(), "{message}");
}

pub(crate) fn warn_failed(error: &ServiceError) {
    warn(error, "A messaging action failed.");
}

pub type ServiceResult<T> = Result<T, ServiceError>;

/// The serde name of a state (`invalid_token`, ...).
pub fn state_name(state: ConnectionState) -> &'static str {
    match state {
        ConnectionState::Connecting => "connecting",
        ConnectionState::Connected => "connected",
        ConnectionState::Reconnecting => "reconnecting",
        ConnectionState::Paused => "paused",
        ConnectionState::InvalidToken => "invalid_token",
        ConnectionState::MissingScope => "missing_scope",
        ConnectionState::RateLimited => "rate_limited",
        ConnectionState::SecretStorageUnavailable => "secret_storage_unavailable",
        ConnectionState::Error => "error",
        ConnectionState::RelayUnavailable => "relay_unavailable",
        ConnectionState::Removed => "removed",
        ConnectionState::NotLinked => "not_linked",
    }
}

fn fatal(state: ConnectionState) -> bool {
    matches!(
        state,
        ConnectionState::InvalidToken | ConnectionState::Removed
    )
}

fn starting(state: ConnectionState) -> bool {
    matches!(
        state,
        ConnectionState::Connecting | ConnectionState::Reconnecting | ConnectionState::RateLimited
    )
}

/// `LIVE_STATES`.
pub fn is_live_state(state: ConnectionState) -> bool {
    starting(state) || state == ConnectionState::Connected
}

/// What the TypeScript service reads of a live connection (`#summary`, `reconnect`, `hasLiveConnection`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveSnapshot {
    pub state: ConnectionState,
    pub retry_at: Option<String>,
    pub identity: Option<ConnectionIdentity>,
}

/// A change of a live connection. `version` grows with every change, so a reader can drop an older one that
/// arrives late. `live` is `None` when the connection stopped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveUpdate {
    pub connection_id: String,
    pub version: u64,
    pub live: Option<LiveSnapshot>,
}

pub struct ServiceOptions {
    pub inbox: Option<PathBuf>,
    /// The messaging tables (in the app: the TypeScript side's, over the bridge).
    pub store: Arc<dyn LoopStore>,
    pub ports: Arc<dyn ServicePorts>,
    pub drivers: Arc<DriverRegistry>,
    /// The direct-mode tokens (a direct connection's credentials hold none).
    pub vault: Option<Arc<dyn TokenVault>>,
    /// Where the files of inbound messages wait until the agent's thread took them.
    pub downloads_root: PathBuf,
    /// The status posts file of this loop (`None`: memory only).
    pub status_path: Option<PathBuf>,
    /// The status posts file of the TypeScript service: its posts of the connections this loop runs are taken over.
    pub import_path: Option<PathBuf>,
    pub on_live: Box<dyn Fn(LiveUpdate) + Send + Sync>,
}

#[derive(Clone)]
enum Slot {
    Transport(Arc<dyn MessagingTransport>),
    /// Identify failed: a timer restarts the connection; `reconnect` restarts it now.
    Retry,
}

pub(crate) struct LiveState {
    pub(crate) record: ConnectionRecord,
    transport: Option<Slot>,
    pub(crate) identity: Option<ConnectionIdentity>,
    pub(crate) state: ConnectionState,
    reported: ConnectionState,
    retry_at: Option<String>,
}

/// `LiveConnection`.
pub(crate) struct Live {
    pub(crate) connection_id: String,
    pub(crate) platform: Platform,
    pub(crate) adapter: Arc<dyn MessagingAdapter>,
    pub(crate) hooks: Arc<dyn ConnectionHooks>,
    /// Ends the connection's own timers when it stops.
    cancel: CancellationToken,
    m: Mutex<LiveState>,
}

impl Live {
    pub(crate) fn lock(&self) -> MutexGuard<'_, LiveState> {
        self.m
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    pub(crate) fn record(&self) -> ConnectionRecord {
        self.lock().record.clone()
    }
    pub(crate) fn identity(&self) -> Option<ConnectionIdentity> {
        self.lock().identity.clone()
    }
    pub(crate) fn state(&self) -> ConnectionState {
        self.lock().state
    }
    fn snapshot(&self) -> LiveSnapshot {
        let m = self.lock();
        LiveSnapshot {
            state: m.state,
            retry_at: m.retry_at.clone(),
            identity: m.identity.clone(),
        }
    }
}

/// `PendingApproval`.
pub(crate) struct PendingApproval {
    pub(crate) request_id: Value,
    pub(crate) connection_id: String,
    pub(crate) target: MessageTarget,
    pub(crate) message_id: Option<String>,
    pub(crate) allowed_user_id: Option<String>,
    pub(crate) text: String,
    pub(crate) answered: bool,
    pub(crate) accept: String,
    pub(crate) decline: String,
    pub(crate) posting: bool,
    /// Only the owner can answer, in the app: the post has no buttons.
    pub(crate) owner_only: bool,
}

struct Chain {
    id: u64,
    done: Option<oneshot::Receiver<()>>,
}

pub(crate) struct State {
    started: bool,
    connections_started: bool,
    pub(crate) live: HashMap<String, Arc<Live>>,
    pub(crate) status: StatusPosts,
    pub(crate) targets: HashMap<String, MessageTarget>,
    pub(crate) approvals: Vec<(String, Arc<Mutex<PendingApproval>>)>,
    pub(crate) resolved: VecDeque<Value>,
    chains: HashMap<String, Chain>,
    recent: VecDeque<String>,
    recent_set: HashSet<String>,
    pub(crate) untaken: HashSet<String>,
    pub(crate) final_failures: HashMap<String, u32>,
    settle_timers: HashSet<String>,
    waiters: HashMap<String, Vec<oneshot::Sender<()>>>,
    deadlines: HashMap<String, tokio::time::Instant>,
}

impl State {
    pub(crate) fn approval(&self, token: &str) -> Option<Arc<Mutex<PendingApproval>>> {
        self.approvals
            .iter()
            .find(|(key, _)| key == token)
            .map(|(_, pending)| Arc::clone(pending))
    }
}

pub(crate) struct Inner {
    pub(crate) store: Arc<dyn LoopStore>,
    pub(crate) ports: Arc<dyn ServicePorts>,
    drivers: Arc<DriverRegistry>,
    vault: Option<Arc<dyn TokenVault>>,
    pub(crate) downloads_root: PathBuf,
    pub(crate) inbox: Option<PathBuf>,
    status_path: Option<PathBuf>,
    import_path: Option<PathBuf>,
    on_live: Box<dyn Fn(LiveUpdate) + Send + Sync>,
    state: Mutex<State>,
    tasks: Mutex<JoinSet<()>>,
    cancel: Mutex<CancellationToken>,
    save_lock: tokio::sync::Mutex<()>,
    ids: AtomicU64,
    versions: AtomicU64,
    /// Held while a live state is read and numbered, so the versions follow the order of the states.
    emit_lock: Mutex<()>,
    /// The work that runs now (dispatched operations, conversation chains); timers count once they fire.
    busy: AtomicUsize,
    idle: tokio::sync::Notify,
}

/// One running piece of work: counted while it lives.
pub(crate) struct Busy(Arc<Inner>);

impl Drop for Busy {
    fn drop(&mut self) {
        if self.0.busy.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.0.idle.notify_waiters();
        }
    }
}

/// The messaging service loop. Cheap to clone (one shared state).
#[derive(Clone)]
pub struct MessagingService(pub(crate) Arc<Inner>);

pub(crate) fn post_target(target: &MessageTarget) -> PostTarget {
    PostTarget {
        platform_channel_id: target.platform_channel_id.clone(),
        reply_thread_id: target.reply_thread_id.clone(),
    }
}

pub(crate) fn message_target(target: &PostTarget) -> MessageTarget {
    MessageTarget {
        platform_channel_id: target.platform_channel_id.clone(),
        reply_thread_id: target.reply_thread_id.clone(),
    }
}

/// `linkTarget`.
pub(crate) fn link_target(link: &crate::store::Link) -> MessageTarget {
    MessageTarget {
        platform_channel_id: link.platform_channel_id.clone(),
        reply_thread_id: Some(link.thread_key.clone()),
    }
}

/// `token()`: 16 random bytes as hex.
pub(crate) fn token() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

impl MessagingService {
    pub fn new(options: ServiceOptions) -> Self {
        Self(Arc::new(Inner {
            store: options.store,
            ports: options.ports,
            drivers: options.drivers,
            vault: options.vault,
            downloads_root: options.downloads_root,
            inbox: options.inbox,
            status_path: options.status_path,
            import_path: options.import_path,
            on_live: options.on_live,
            state: Mutex::new(State {
                started: false,
                connections_started: false,
                live: HashMap::new(),
                status: StatusPosts::new(None),
                targets: HashMap::new(),
                approvals: Vec::new(),
                resolved: VecDeque::new(),
                chains: HashMap::new(),
                recent: VecDeque::new(),
                recent_set: HashSet::new(),
                untaken: HashSet::new(),
                final_failures: HashMap::new(),
                settle_timers: HashSet::new(),
                waiters: HashMap::new(),
                deadlines: HashMap::new(),
            }),
            tasks: Mutex::new(JoinSet::new()),
            cancel: Mutex::new(CancellationToken::new()),
            save_lock: tokio::sync::Mutex::new(()),
            ids: AtomicU64::new(1),
            versions: AtomicU64::new(1),
            emit_lock: Mutex::new(()),
            busy: AtomicUsize::new(0),
            idle: tokio::sync::Notify::new(),
        }))
    }

    pub(crate) fn busy(&self) -> Busy {
        self.0.busy.fetch_add(1, Ordering::AcqRel);
        Busy(Arc::clone(&self.0))
    }

    /// Waits until no work of the loop runs: every message, action, activity and state change that came in was
    /// handled, and the work it started too. Timers that wait (a retry, a rate limit) do not count until they fire.
    pub async fn idle(&self) {
        loop {
            let notified = self.0.idle.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.0.busy.load(Ordering::Acquire) == 0 {
                return;
            }
            notified.await;
        }
    }

    pub(crate) fn state(&self) -> MutexGuard<'_, State> {
        self.0
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn next_id(&self) -> u64 {
        self.0.ids.fetch_add(1, Ordering::Relaxed)
    }

    pub(crate) fn cancel_token(&self) -> CancellationToken {
        self.0
            .cancel
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub fn started(&self) -> bool {
        self.state().started
    }

    /// Runs `future` as a task of the service.
    pub(crate) fn spawn(&self, future: impl Future<Output = ()> + Send + 'static) {
        let mut tasks = self
            .0
            .tasks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while tasks.try_join_next().is_some() {}
        tasks.spawn(future);
    }

    /// `#dispatch`: runs the operation when the service runs, and logs its failure.
    pub(crate) fn dispatch(
        &self,
        operation: impl Future<Output = ServiceResult<()>> + Send + 'static,
    ) {
        if !self.started() {
            return;
        }
        let busy = self.busy();
        self.spawn(async move {
            if let Err(error) = operation.await {
                warn_failed(&error);
            }
            drop(busy);
        });
    }

    /// `#serial`: the operations of one conversation run one after the other, in the order they came.
    pub(crate) fn serial(
        &self,
        link_id: &str,
        task: impl Future<Output = ServiceResult<()>> + Send + 'static,
    ) {
        let (done, finished) = oneshot::channel::<()>();
        let id = self.next_id();
        let previous = self
            .state()
            .chains
            .insert(
                link_id.to_string(),
                Chain {
                    id,
                    done: Some(finished),
                },
            )
            .and_then(|chain| chain.done);
        let me = self.clone();
        let link_id = link_id.to_string();
        let busy = self.busy();
        self.spawn(async move {
            if let Some(previous) = previous {
                let _ = previous.await;
            }
            if let Err(error) = task.await {
                warn_failed(&error);
            }
            drop(done);
            {
                let mut state = me.state();
                if state
                    .chains
                    .get(&link_id)
                    .is_some_and(|chain| chain.id == id)
                {
                    state.chains.remove(&link_id);
                }
            }
            drop(busy);
        });
    }

    pub(crate) fn is_current(&self, live: &Arc<Live>) -> bool {
        self.state()
            .live
            .get(&live.connection_id)
            .is_some_and(|current| Arc::ptr_eq(current, live))
    }

    pub(crate) fn live(&self, connection_id: &str) -> Option<Arc<Live>> {
        self.state().live.get(connection_id).cloned()
    }

    /// The live state of a connection, for the TypeScript service.
    pub fn live_snapshot(&self, connection_id: &str) -> Option<LiveSnapshot> {
        self.live(connection_id).map(|live| live.snapshot())
    }

    /// The adapter of a live connection, for the app's own flows (`roles` of Discord access, the post of a linked
    /// Telegram chat).
    pub fn live_adapter(&self, connection_id: &str) -> Option<Arc<dyn MessagingAdapter>> {
        self.live(connection_id).map(|live| Arc::clone(&live.adapter))
    }

    fn emit_lock(&self) -> MutexGuard<'_, ()> {
        self.0
            .emit_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The live state of a connection now (`live: None` when it does not run), numbered after every update sent
    /// before it: a reader keeps it unless a newer update came first.
    pub fn live_update(&self, connection_id: &str) -> LiveUpdate {
        let _turn = self.emit_lock();
        self.numbered(connection_id)
    }

    fn numbered(&self, connection_id: &str) -> LiveUpdate {
        let live = self.live_snapshot(connection_id);
        LiveUpdate {
            connection_id: connection_id.to_string(),
            version: self.0.versions.fetch_add(1, Ordering::Relaxed),
            live,
        }
    }

    /// Sends the state the connection has now. It is read again here, under the lock, so an update that is numbered
    /// later never holds an older state (a stop that races a new start sends the new start's state).
    fn emit_live(&self, connection_id: &str) {
        let _turn = self.emit_lock();
        (self.0.on_live)(self.numbered(connection_id));
    }

    /// The live states as `(connectionId, snapshot, version)`, for a reader that starts late.
    pub fn snapshots(&self) -> Vec<LiveUpdate> {
        let _turn = self.emit_lock();
        let ids: Vec<String> = self.state().live.keys().cloned().collect();
        ids.iter()
            .map(|id| self.numbered(id))
            .filter(|update| update.live.is_some())
            .collect()
    }

    /// Writes the status posts file (one write at a time, each with the newest posts).
    pub(crate) async fn save(&self) {
        let Some(path) = self.0.status_path.clone() else {
            return;
        };
        let _turn = self.0.save_lock.lock().await;
        let text = self.state().status.file_text();
        let written =
            tokio::task::spawn_blocking(move || write_atomically(&path, text.as_bytes())).await;
        match written {
            Ok(Ok(())) => {}
            Ok(Err((operation, _))) => tracing::warn!(
                operation,
                "The status posts of messaging conversations could not be saved."
            ),
            Err(_) => {
                tracing::warn!("The status posts of messaging conversations could not be saved.")
            }
        }
    }

    /// `start` (the loop part): loads the status posts of these connections, from this loop's file and then from
    /// the TypeScript service's file (posts this loop's file does not have yet).
    pub async fn start(&self, connection_ids: &[String]) {
        if self.started() {
            return;
        }
        let ids: HashSet<String> = connection_ids.iter().cloned().collect();
        let own = self.0.status_path.clone();
        let import = self.0.import_path.clone();
        let loaded = tokio::task::spawn_blocking(move || {
            let read = |path: Option<PathBuf>| {
                let mut posts = StatusPosts::new(path);
                posts.load(&ids);
                posts
            };
            (read(own), import.map(|path| read(Some(path))))
        })
        .await;
        {
            let mut state = self.state();
            if let Ok((mut own, imported)) = loaded {
                if let Some(imported) = imported {
                    for (key, post) in imported.posts.iter() {
                        if own.posts.contains_key(key) {
                            continue;
                        }
                        own.posts.insert(key, post.clone());
                        if imported.restored.contains(key) && own.restored.insert(key.to_string()) {
                            own.restored_order.push(key.to_string());
                        }
                    }
                    for (token, stop) in imported.stops.iter() {
                        if !own.stops.contains_key(token) {
                            own.stops.insert(token, stop.clone());
                        }
                    }
                }
                state.status.posts = own.posts;
                state.status.stops = own.stops;
                state.status.restored = own.restored;
                state.status.restored_order = own.restored_order;
            }
            state.started = true;
            state.connections_started = false;
        }
        *self
            .0
            .cancel
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = CancellationToken::new();
        self.save().await;
    }

    /// The TypeScript service started every enabled connection: queued deliveries stop waiting for the ones that
    /// do not run.
    pub fn connections_started(&self) {
        let released: Vec<oneshot::Sender<()>> = {
            let mut state = self.state();
            state.connections_started = true;
            let not_live: Vec<String> = state
                .waiters
                .keys()
                .filter(|id| !state.live.contains_key(*id))
                .cloned()
                .collect();
            not_live
                .into_iter()
                .flat_map(|id| state.waiters.remove(&id).unwrap_or_default())
                .collect()
        };
        for ready in released {
            let _ = ready.send(());
        }
    }

    /// The relay ingress came online (a new socket): a queued delivery for a connection that starts waits its full
    /// time again (the TypeScript service clears `#transportDeadlines` when its ingress is online).
    pub fn ingress_online(&self) {
        self.state().deadlines.clear();
    }

    /// `stop`: stops every connection and the work of the loop.
    pub async fn stop(&self) {
        let (lives, waiters) = {
            let mut state = self.state();
            state.started = false;
            state.connections_started = false;
            state.settle_timers.clear();
            let waiters: Vec<oneshot::Sender<()>> =
                state.waiters.drain().flat_map(|(_, list)| list).collect();
            let lives: Vec<Arc<Live>> = state.live.drain().map(|(_, live)| live).collect();
            (lives, waiters)
        };
        for ready in waiters {
            let _ = ready.send(());
        }
        self.cancel_token().cancel();
        for live in lives {
            live.cancel.cancel();
            let slot = live.lock().transport.take();
            if let Some(Slot::Transport(transport)) = slot {
                transport.stop().await;
            }
            self.emit_live(&live.connection_id);
        }
        let mut tasks = std::mem::take(
            &mut *self
                .0
                .tasks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        let drained = tokio::time::timeout(STOP_WAIT, async {
            while tasks.join_next().await.is_some() {}
        })
        .await;
        if drained.is_err() {
            tracing::warn!("Messaging work did not end in time and was stopped.");
            tasks.shutdown().await;
        }
        let mut state = self.state();
        state.recent.clear();
        state.recent_set.clear();
    }

    /// `hasLiveConnection`.
    pub fn has_live_connection(&self) -> bool {
        let lives: Vec<Arc<Live>> = self.state().live.values().cloned().collect();
        lives.iter().any(|live| is_live_state(live.state()))
    }

    /// `resume` (the loop part): every transport connects again; a connection that failed to identify restarts.
    pub fn reconnect_all(&self) {
        let lives: Vec<Arc<Live>> = self.state().live.values().cloned().collect();
        for live in lives {
            let slot = live.lock().transport.clone();
            match slot {
                Some(Slot::Transport(transport)) => transport.reconnect(),
                Some(Slot::Retry) => {
                    let me = self.clone();
                    let id = live.connection_id.clone();
                    self.dispatch(async move { me.restart(&id).await });
                }
                None => {}
            }
        }
    }

    /// `#restart`. (Boxed: a start can schedule a restart, and the compiler needs the cycle cut to see `Send`.)
    pub fn restart<'a>(
        &'a self,
        connection_id: &'a str,
    ) -> std::pin::Pin<Box<dyn Future<Output = ServiceResult<()>> + Send + 'a>> {
        Box::pin(async move {
            self.stop_connection(connection_id).await;
            if let Some(record) = self.0.store.connection(connection_id).await?
                && record.enabled
            {
                self.start_connection(record).await?;
            }
            Ok(())
        })
    }

    /// `#stopConnection`.
    pub async fn stop_connection(&self, connection_id: &str) {
        let live = self.state().live.remove(connection_id);
        let Some(live) = live else { return };
        live.cancel.cancel();
        self.emit_live(connection_id);
        let slot = live.lock().transport.take();
        if let Some(Slot::Transport(transport)) = slot {
            transport.stop().await;
        }
    }

    async fn credentials_of(
        &self,
        record: &ConnectionRecord,
    ) -> ServiceResult<Option<(RegisteredDriver, HashMap<String, String>, bool)>> {
        let values = self.0.ports.credentials(&record.connection_id).await?;
        let direct = values
            .as_ref()
            .is_some_and(|v| v.get("mode").map(String::as_str) == Some("direct"));
        let Some(registered) = self.0.drivers.driver(record.platform, direct) else {
            return Ok(None);
        };
        let required = if direct {
            "mode"
        } else {
            registered.driver.required_credential()
        };
        let Some(values) = values else {
            return Ok(None);
        };
        if values.get(required).is_none_or(String::is_empty) {
            return Ok(None);
        }
        Ok(Some((registered, values, direct)))
    }

    /// Adds the direct-mode tokens from the vault. A missing or unreadable token is the connection's state.
    async fn with_tokens(
        &self,
        connection_id: &str,
        mut values: HashMap<String, String>,
    ) -> Result<HashMap<String, String>, AdapterError> {
        let Some(vault) = &self.0.vault else {
            return Err(AdapterError::Connection(
                ConnectionState::SecretStorageUnavailable,
            ));
        };
        values.remove("botToken");
        values.remove("appToken");
        match vault.get(connection_id).await {
            Ok(Some(tokens)) => {
                values.insert("connectionId".into(), connection_id.to_string());
                values.insert("botToken".into(), tokens.bot_token);
                if let Some(app) = tokens.app_token {
                    values.insert("appToken".into(), app);
                }
                Ok(values)
            }
            Ok(None) => Err(AdapterError::Connection(
                ConnectionState::SecretStorageUnavailable,
            )),
            Err(error) => Err(match error.code {
                DirectErrorCode::InvalidToken => {
                    AdapterError::Connection(ConnectionState::InvalidToken)
                }
                DirectErrorCode::SecretStorageUnavailable => {
                    AdapterError::Connection(ConnectionState::SecretStorageUnavailable)
                }
                _ => AdapterError::other(error.message),
            }),
        }
    }

    /// `#startConnection`: makes the adapter, identifies, starts the transport. A connection without a driver,
    /// without its credential, or removed from its place does not start.
    pub async fn start_connection(&self, record: ConnectionRecord) -> ServiceResult<()> {
        let Some((registered, values, direct)) = self.credentials_of(&record).await? else {
            return Ok(());
        };
        if record.last_error_code.as_deref() == Some("removed") {
            return Ok(());
        }
        let connection_id = record.connection_id.clone();
        let credentials = if direct {
            self.with_tokens(&connection_id, values).await
        } else {
            Ok(values)
        };
        let cell: Arc<OnceLock<Weak<Live>>> = Arc::new(OnceLock::new());
        let rate_limited = {
            let service = Arc::downgrade(&self.0);
            let cell = Arc::clone(&cell);
            Arc::new(move |retry_at: String| {
                let (Some(inner), Some(live)) =
                    (service.upgrade(), cell.get().and_then(Weak::upgrade))
                else {
                    return;
                };
                MessagingService(inner).rate_limited(&live, retry_at);
            })
        };
        // `isCurrent: () => this.#live.get(record.connectionId) === live`: false until the live entry is in the map.
        let is_current = {
            let service = Arc::downgrade(&self.0);
            let cell = Arc::clone(&cell);
            Arc::new(move || {
                let (Some(inner), Some(live)) =
                    (service.upgrade(), cell.get().and_then(Weak::upgrade))
                else {
                    return false;
                };
                MessagingService(inner).is_current(&live)
            })
        };
        let adapter: Arc<dyn MessagingAdapter> = match &credentials {
            Ok(credentials) => registered
                .driver
                .create_adapter(
                    credentials,
                    DriverOptions {
                        connection_id: connection_id.clone(),
                        rate_limited,
                        is_current,
                    },
                )
                .unwrap_or_else(|error| Arc::new(FailedAdapter::new(record.platform, error))),
            Err(error) => Arc::new(FailedAdapter::new(record.platform, error.clone())),
        };
        let live = Arc::new(Live {
            connection_id: connection_id.clone(),
            platform: record.platform,
            adapter,
            hooks: Arc::clone(&registered.hooks),
            cancel: self.cancel_token().child_token(),
            m: Mutex::new(LiveState {
                record: record.clone(),
                transport: None,
                identity: None,
                state: ConnectionState::Connecting,
                reported: ConnectionState::Connecting,
                retry_at: None,
            }),
        });
        let _ = cell.set(Arc::downgrade(&live));
        let replaced = self
            .state()
            .live
            .insert(connection_id.clone(), Arc::clone(&live));
        if let Some(replaced) = replaced {
            replaced.cancel.cancel();
        }
        self.emit_live(&connection_id);
        let identity = match live.adapter.identify().await {
            Ok(identity) => identity,
            Err(error) => {
                if !self.is_current(&live) {
                    return Ok(());
                }
                if let AdapterError::Connection(state) = error {
                    return self.set_state(&live, state).await;
                }
                live.lock().transport = Some(Slot::Retry);
                let me = self.clone();
                let watched = Arc::clone(&live);
                let cancel = live.cancel.clone();
                self.spawn(async move {
                    tokio::select! {
                        _ = cancel.cancelled() => {}
                        _ = tokio::time::sleep(IDENTIFY_RETRY) => {
                            if me.is_current(&watched) {
                                let again = me.clone();
                                let id = watched.connection_id.clone();
                                me.dispatch(async move { again.restart(&id).await });
                            }
                        }
                    }
                });
                return self.set_state(&live, ConnectionState::Reconnecting).await;
            }
        };
        live.lock().identity = Some(identity.clone());
        if !self.is_current(&live) {
            return Ok(());
        }
        self.0
            .store
            .update_connection(
                &connection_id,
                &ConnectionChanges {
                    workspace_name: Some(identity.workspace_name.clone()),
                    bot_user_id: Some(Some(identity.bot_user_id.clone())),
                    app_id: Some(Some(identity.app_id.clone())),
                    ..ConnectionChanges::default()
                },
            )
            .await?;
        let refreshed = self
            .0
            .store
            .connection(&connection_id)
            .await?
            .unwrap_or(record);
        live.lock().record = refreshed;
        self.emit_live(&connection_id);
        let Ok(credentials) = credentials else {
            return Ok(());
        };
        let transport = registered
            .driver
            .create_transport(&credentials, &identity)?;
        live.lock().transport = Some(Slot::Transport(Arc::clone(&transport)));
        transport.start(Arc::new(LoopSink {
            service: Arc::downgrade(&self.0),
            live: Arc::downgrade(&live),
        }));
        let ready = {
            let mut state = self.state();
            state.deadlines.remove(&connection_id);
            state.waiters.remove(&connection_id).unwrap_or_default()
        };
        for waiter in ready {
            let _ = waiter.send(());
        }
        self.take_waiting(&live).await;
        let adapter = Arc::clone(&live.adapter);
        let busy = self.busy();
        self.spawn(async move {
            if let Err(error) = adapter.join_public_places().await {
                warn_failed(&ServiceError::Adapter(error));
            }
            drop(busy);
        });
        Ok(())
    }

    /// The `rateLimited` callback of an adapter: the connection waits until `retry_at`.
    fn rate_limited(&self, live: &Arc<Live>, retry_at: String) {
        live.lock().retry_at = Some(retry_at.clone());
        let me = self.clone();
        let target = Arc::clone(live);
        self.dispatch(async move { me.set_state(&target, ConnectionState::RateLimited).await });
        let wait = crate::js::parse_iso_ms(&retry_at)
            .map(|at| (at - crate::js::now_ms()).max(0) as u64)
            .unwrap_or(0);
        let me = self.clone();
        let watched = Arc::clone(live);
        let cancel = live.cancel.clone();
        self.spawn(async move {
            tokio::select! {
                _ = cancel.cancelled() => {}
                _ = tokio::time::sleep(Duration::from_millis(wait)) => {
                    if !me.is_current(&watched) {
                        return;
                    }
                    let back = {
                        let mut m = watched.lock();
                        if m.retry_at.as_deref() != Some(retry_at.as_str()) {
                            return;
                        }
                        m.retry_at = None;
                        (m.state == ConnectionState::RateLimited).then_some(m.reported)
                    };
                    me.emit_live(&watched.connection_id);
                    if let Some(reported) = back {
                        let again = me.clone();
                        me.dispatch(async move { again.set_state(&watched, reported).await });
                    }
                }
            }
        });
    }

    /// `#setState`.
    pub(crate) async fn set_state(
        &self,
        live: &Arc<Live>,
        state: ConnectionState,
    ) -> ServiceResult<()> {
        let was_connected = {
            let mut m = live.lock();
            let was = m.state == ConnectionState::Connected;
            m.state = state;
            was
        };
        self.emit_live(&live.connection_id);
        if state == ConnectionState::Connected && !was_connected && self.is_current(live) {
            let me = self.clone();
            let target = Arc::clone(live);
            self.dispatch(async move { me.settle_status_posts(&target).await });
        }
        if fatal(state) {
            let record = live.record();
            self.0
                .store
                .update_connection(
                    &record.connection_id,
                    &ConnectionChanges {
                        last_error_code: Some(Some(state_name(state).into())),
                        ..ConnectionChanges::default()
                    },
                )
                .await?;
            tracing::warn!(
                platform = record.platform.as_str(),
                state = state_name(state),
                "A messaging connection stopped."
            );
            let direct = self
                .0
                .ports
                .credentials(&record.connection_id)
                .await
                .ok()
                .flatten()
                .is_some_and(|v| v.get("mode").map(String::as_str) == Some("direct"));
            if record.platform != Platform::Whatsapp
                && !direct
                && let Err(error) = self
                    .0
                    .ports
                    .unlink(record.platform, &record.workspace_id)
                    .await
            {
                warn_failed(&ServiceError::Port(error));
            }
            if state == ConnectionState::Removed && self.is_current(live) {
                self.stop_connection(&record.connection_id).await;
            }
        }
        Ok(())
    }

    /// `#renamed`.
    async fn renamed(&self, live: &Arc<Live>, workspace_name: String) -> ServiceResult<()> {
        let name = crate::js::prefix_utf16(&workspace_name, 256);
        self.0
            .store
            .update_connection(
                &live.connection_id,
                &ConnectionChanges {
                    workspace_name: Some(name.clone()),
                    ..ConnectionChanges::default()
                },
            )
            .await?;
        if let Some(mut values) = self.0.ports.credentials(&live.connection_id).await?
            && values.contains_key("chatTitle")
        {
            values.insert("chatTitle".into(), name);
            self.0
                .ports
                .set_credentials(&live.connection_id, &values)
                .await?;
        }
        Ok(())
    }

    /// `#settleStatusPosts`: when a connection comes back, the posts of turns that ended while it was away are
    /// made, and the approvals that were not posted are posted.
    pub(crate) async fn settle_status_posts(&self, live: &Arc<Live>) -> ServiceResult<()> {
        let connection_id = live.connection_id.clone();
        let posts: Vec<(String, StatusPost)> = self
            .state()
            .status
            .posts
            .iter()
            .filter(|(_, post)| post.connection_id == connection_id)
            .map(|(key, post)| (key.to_string(), post.clone()))
            .collect();
        for (key, stored) in posts {
            let link_id = key[..key.find(':').unwrap_or(key.len())].to_string();
            let mut post = stored;
            if post.r#final.is_none() {
                if !self.state().status.restored.contains(&key) {
                    continue;
                }
                let message_id = &key[(link_id.len() + 1).min(key.len())..];
                if self.0.ports.is_pending(&link_id, message_id).await? {
                    continue;
                }
                let quiet = live.hooks.without_status_post(&connection_id)
                    || live
                        .hooks
                        .quiet_end(&connection_id, &post.target.platform_channel_id);
                post.r#final = Some(super::outcome::PendingFinal {
                    answer: false,
                    text: if quiet {
                        String::new()
                    } else {
                        super::texts::STOPPED.into()
                    },
                    reaction: Some(super::outcome::FinalReaction::Stopped),
                    replaces_answer: None,
                });
                let mut state = self.state();
                state.status.restored.remove(&key);
                state.status.posts.insert(key.clone(), post.clone());
            }
            // `#dispatch(#serial(...))`: the chain takes its place now, in the order of the posts.
            if self.started() {
                let me = self.clone();
                let target = Arc::clone(live);
                let queued_key = key.clone();
                self.serial(&link_id, async move {
                    me.deliver_final(&target, &queued_key, post).await
                });
            }
        }
        let unposted: Vec<Arc<Mutex<PendingApproval>>> = {
            let state = self.state();
            let mut seen: Vec<Arc<Mutex<PendingApproval>>> = Vec::new();
            for (_, pending) in &state.approvals {
                if seen.iter().any(|known| Arc::ptr_eq(known, pending)) {
                    continue;
                }
                let p = pending
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if p.connection_id == connection_id
                    && p.message_id.is_none()
                    && !p.answered
                    && !p.posting
                {
                    drop(p);
                    seen.push(Arc::clone(pending));
                }
            }
            seen
        };
        for pending in unposted {
            let me = self.clone();
            let target = Arc::clone(live);
            self.dispatch(async move { me.post_approval(&target, &pending).await });
        }
        Ok(())
    }

    /// `#settleLater`: tries the final posts again in a minute (while the connection is not connected, again).
    pub(crate) fn settle_later(&self, connection_id: &str) {
        {
            let mut state = self.state();
            if !state.started || !state.settle_timers.insert(connection_id.to_string()) {
                return;
            }
        }
        let me = self.clone();
        let cancel = self.cancel_token();
        let connection_id = connection_id.to_string();
        self.spawn(async move {
            tokio::select! {
                _ = cancel.cancelled() => {}
                _ = tokio::time::sleep(SETTLE_RETRY) => {
                    let live = {
                        let mut state = me.state();
                        state.settle_timers.remove(&connection_id);
                        state.live.get(&connection_id).cloned()
                    };
                    match live {
                        Some(live) if live.state() == ConnectionState::Connected => {
                            let again = me.clone();
                            me.dispatch(async move { again.settle_status_posts(&live).await });
                        }
                        Some(_) => me.settle_later(&connection_id),
                        None => {}
                    }
                }
            }
        });
    }

    /// `#react`: a status reaction; WhatsApp numbers can turn them off. Failures are ignored.
    pub(crate) async fn react(
        &self,
        live: &Arc<Live>,
        target: &MessageTarget,
        message_id: &str,
        reaction: StatusReaction,
        on: bool,
    ) {
        if on && !live.hooks.status_reactions(&live.connection_id) {
            return;
        }
        let _ = live.adapter.react(target, message_id, reaction, on).await;
    }

    /// `deliver` (relay deliveries): the connection's transport takes it, after a wait while it starts.
    pub async fn deliver(
        &self,
        connection_id: &str,
        delivery: IngressDelivery,
        queued: bool,
    ) -> IngressAnswer {
        let record = match self.0.store.connection(connection_id).await {
            Ok(Some(record)) => record,
            Ok(None) => return IngressAnswer::status(404),
            Err(error) => {
                warn_failed(&ServiceError::Port(error));
                return IngressAnswer::status(503);
            }
        };
        if !record.enabled {
            return IngressAnswer::OK;
        }
        match self.transport_for(&record, queued).await {
            Some(transport) => transport.deliver(delivery).await,
            None => IngressAnswer::status(503),
        }
    }

    /// The first step of `#deliverTelegram`: the connection's transport takes the delivery when there is one (a
    /// queued delivery waits for it while the connection starts, as [`MessagingService::deliver`]). `None` when no
    /// transport took it (the caller then checks whether the bot left the chat).
    pub async fn deliver_to_transport(
        &self,
        record: &ConnectionRecord,
        delivery: IngressDelivery,
        queued: bool,
    ) -> Option<IngressAnswer> {
        let transport = self.transport_for(record, queued).await?;
        Some(transport.deliver(delivery).await)
    }

    /// `#transportFor`: the running transport, or (for a queued delivery while the connection starts) the one it
    /// gets within a minute.
    async fn transport_for(
        &self,
        record: &ConnectionRecord,
        queued: bool,
    ) -> Option<Arc<dyn MessagingTransport>> {
        let current = |me: &Self| -> Option<Arc<dyn MessagingTransport>> {
            if !record.enabled {
                return None;
            }
            let live = me.live(&record.connection_id)?;
            match live.lock().transport.clone() {
                Some(Slot::Transport(transport)) => Some(transport),
                _ => None,
            }
        };
        let now = current(self);
        let starting_now = {
            let state = self.state();
            match state.live.get(&record.connection_id) {
                Some(live) => starting(live.state()),
                None => !state.connections_started,
            }
        };
        if now.is_some() || !queued || !record.enabled || !starting_now {
            return now;
        }
        let (ready, wait) = oneshot::channel::<()>();
        let deadline = {
            let mut state = self.state();
            let deadline = *state
                .deadlines
                .entry(record.connection_id.clone())
                .or_insert_with(|| tokio::time::Instant::now() + QUEUED_TRANSPORT_WAIT);
            state
                .waiters
                .entry(record.connection_id.clone())
                .or_default()
                .push(ready);
            deadline
        };
        let _ = tokio::time::timeout_at(deadline, wait).await;
        current(self)
    }

    /// One adapter operation on a live connection, for the TypeScript service's own flows (`roles`, `post`).
    pub async fn adapter_call(
        &self,
        connection_id: &str,
        op: &str,
        args: &Value,
    ) -> Result<Value, crate::dispatch::MessagingError> {
        let Some(live) = self.live(connection_id) else {
            return Err(crate::dispatch::MessagingError {
                code: crate::host::UNKNOWN_HANDLE,
                message: "This connection does not run now.".into(),
                data: None,
            });
        };
        crate::host::adapter_call(live.adapter.as_ref(), op, args).await
    }

    /// `recordPings` of messaging-threads.ts: the Slack users an answer named, so their reply reaches the agent.
    /// `threads.recordPings`: a failure is logged, never the caller's.
    pub(crate) async fn record_pings(&self, input: crate::store::PingInput) {
        let recorded = async {
            let store = &self.0.store;
            if store
                .link_by_key(
                    &input.connection_id,
                    &input.platform_channel_id,
                    &input.thread_key,
                )
                .await?
                .is_some()
                && store
                    .pings(
                        &input.connection_id,
                        &input.platform_channel_id,
                        &input.thread_key,
                    )
                    .await?
                    .is_empty()
            {
                return Ok(());
            }
            store
                .save_pings(&crate::store::PingInput {
                    text: crate::js::prefix_utf16(&input.text, REPLY_CHARACTERS),
                    ..input
                })
                .await
        }
        .await;
        if let Err(error) = recorded {
            warn(&ServiceError::Port(error), "A ping was not recorded.");
        }
    }

    /// Adds a message's dedup key; false when it was seen (the newest 2,000 are kept).
    pub(crate) fn first_sight(&self, key: String) -> bool {
        let mut state = self.state();
        if state.recent_set.contains(&key) {
            return false;
        }
        state.recent_set.insert(key.clone());
        state.recent.push_back(key);
        if state.recent.len() > RECENT_MESSAGES
            && let Some(oldest) = state.recent.pop_front()
        {
            state.recent_set.remove(&oldest);
        }
        true
    }

    pub(crate) fn forget_sight(&self, key: &str) {
        let mut state = self.state();
        if state.recent_set.remove(key) {
            state.recent.retain(|known| known != key);
        }
    }

    pub(crate) fn status_post(&self, key: &str) -> Option<StatusPost> {
        self.state().status.posts.get(key).cloned()
    }

    pub(crate) fn set_status_post(&self, key: &str, post: StatusPost) {
        let mut state = self.state();
        state.status.restored.remove(key);
        state.status.posts.insert(key.to_string(), post);
    }

    pub(crate) fn add_stop(&self, token: &str, stop: StopButton) {
        self.state().status.stops.insert(token.to_string(), stop);
    }
}

/// The transport sink of a live connection.
struct LoopSink {
    service: Weak<Inner>,
    live: Weak<Live>,
}

impl LoopSink {
    fn parts(&self) -> Option<(MessagingService, Arc<Live>)> {
        Some((
            MessagingService(self.service.upgrade()?),
            self.live.upgrade()?,
        ))
    }
}

impl TransportSink for LoopSink {
    fn state(&self, state: ConnectionState, retry_at: Option<String>) {
        let Some((service, live)) = self.parts() else {
            return;
        };
        if state == ConnectionState::RateLimited
            && let Some(retry_at) = retry_at
        {
            service.rate_limited(&live, retry_at);
            return;
        }
        {
            let mut m = live.lock();
            m.reported = state;
            if state == ConnectionState::Connected {
                m.retry_at = None;
            }
        }
        let me = service.clone();
        service.dispatch(async move { me.set_state(&live, state).await });
    }

    fn message(&self, message: InboundMessage) {
        let Some((service, live)) = self.parts() else {
            return;
        };
        let me = service.clone();
        service.dispatch(async move {
            me.take_in(&live, &message, Intake::default()).await;
            Ok(())
        });
    }

    fn take(&self, message: InboundMessage) -> BoxFuture<'static, bool> {
        let Some((service, live)) = self.parts() else {
            return Box::pin(std::future::ready(false));
        };
        let (answer, taken) = oneshot::channel();
        let me = service.clone();
        service.dispatch(async move {
            me.take_in(&live, &message, Intake::answering(answer)).await;
            Ok(())
        });
        Box::pin(async move { taken.await.unwrap_or(false) })
    }

    fn action(&self, action: InboundAction) {
        let Some((service, live)) = self.parts() else {
            return;
        };
        let me = service.clone();
        service.dispatch(async move { me.action(&live, action).await });
    }

    fn renamed(&self, workspace_name: &str) {
        let Some((service, live)) = self.parts() else {
            return;
        };
        let me = service.clone();
        let name = workspace_name.to_string();
        service.dispatch(async move { me.renamed(&live, name).await });
    }

    fn place_created(&self, platform_channel_id: &str) {
        let Some((service, live)) = self.parts() else {
            return;
        };
        let place = platform_channel_id.to_string();
        service.dispatch(async move {
            live.adapter.join_place(&place).await?;
            Ok(())
        });
    }
}

/// The adapter of a connection that could not get one (no token in the vault, or the driver refused the
/// credentials): every call fails with the reason, so `identify` sets the state or retries like a failed identify.
struct FailedAdapter {
    platform: Platform,
    error: AdapterError,
}

impl FailedAdapter {
    fn new(platform: Platform, error: AdapterError) -> Self {
        Self { platform, error }
    }
    fn fail<T>(&self) -> AdapterResult<T> {
        Err(self.error.clone())
    }
}

#[async_trait]
impl MessagingAdapter for FailedAdapter {
    fn platform(&self) -> Platform {
        self.platform
    }
    async fn identify(&self) -> AdapterResult<ConnectionIdentity> {
        self.fail()
    }
    async fn post(&self, _: &MessageTarget, _: &MessageBody) -> AdapterResult<String> {
        self.fail()
    }
    async fn edit(&self, _: &MessageTarget, _: &str, _: &MessageBody) -> AdapterResult<String> {
        self.fail()
    }
    async fn post_private(
        &self,
        _: &MessageTarget,
        _: &str,
        _: &str,
        _: Option<&str>,
    ) -> AdapterResult<()> {
        self.fail()
    }
    async fn react(
        &self,
        _: &MessageTarget,
        _: &str,
        _: StatusReaction,
        _: bool,
    ) -> AdapterResult<()> {
        self.fail()
    }
    async fn post_answer(
        &self,
        _: &MessageTarget,
        _: &str,
        _: Option<&str>,
    ) -> AdapterResult<String> {
        self.fail()
    }
    async fn upload(&self, _: &MessageTarget, _: &[AnswerFile]) -> AdapterResult<UploadResult> {
        self.fail()
    }
    async fn history(
        &self,
        _: &str,
        _: &str,
        _: Option<&str>,
        _: &str,
    ) -> AdapterResult<Vec<ContextEntry>> {
        self.fail()
    }
    async fn recent(
        &self,
        _: &str,
        _: Option<&str>,
        _: usize,
        _: &HistoryFilter,
    ) -> AdapterResult<RecentMessages> {
        self.fail()
    }
    async fn download(&self, _: &InboundFile, _: &Path, _: u64) -> AdapterResult<()> {
        self.fail()
    }
    async fn author_name(&self, _: &str) -> AdapterResult<String> {
        self.fail()
    }
    async fn place_name(&self, _: &str) -> AdapterResult<String> {
        self.fail()
    }
    async fn places(&self) -> AdapterResult<MessagingPlaces> {
        self.fail()
    }
    fn mention(&self, user_id: &str) -> String {
        user_id.to_string()
    }
}
