//! The relay ingress: `SignalIngress` (`src/main/signal-ingress.ts`). One websocket to the CodeBot signal service
//! carries the Slack, Discord and Telegram deliveries of the connections that hold it, the Telegram Bot API calls,
//! the Discord session for the Discord API proxy, and the webhook and GitHub deliveries of this host.
//!
//! The socket opens when the first connection (or the webhooks, or GitHub) holds the ingress and closes when the last
//! one lets go. A platform, the webhooks or GitHub starting to hold it make the socket open again with their route
//! ticket. Each open asks the account (the app) for a ticket per held route, then connects (through the proxy of
//! Chromium's settings when there is one; once directly after the proxy failed to connect), sends `hello`, and waits
//! 15 s for `ready`. A ready socket is pinged every 30 s and closed when no pong comes in 10 s. A closed socket opens
//! again after a delay that doubles from 2 s to 5 minutes, with jitter. A route ticket the account has not now
//! (Telegram; webhooks or GitHub while another route is held) leaves its route out, and the socket opens again on
//! that route's own backoff to ask for it again.
//!
//! The webhook and GitHub deliveries go to their handlers, whose status goes back to the relay; the signature checks
//! and the dedupe are the handlers' (the app's). GitHub also hears when its route was down while held, once it is
//! ready again (`offline(from, to)`).
use super::account::{RelayAccount, RouteTicket};
use super::protocol::{self, ServerMessage, TelegramAnswer};
use crate::backoff::random_fraction;
use crate::discord::api::DiscordApi;
use crate::ingress::{GuildListener, Ingress, Release, RoutesListener, StateListener};
use crate::telegram::gateway::TelegramGateway;
use crate::types::{AdapterError, IngressAnswer, IngressDelivery, IngressState, Platform};
use crate::ws::{self, Message};
use futures_util::future::BoxFuture;
use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::AbortHandle;
use tokio_tungstenite::tungstenite::Bytes;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_util::sync::CancellationToken;

pub const BACKOFF_START: Duration = Duration::from_secs(2);
pub const BACKOFF_LIMIT: Duration = Duration::from_secs(5 * 60);
pub const PING_INTERVAL: Duration = Duration::from_secs(30);
pub const PONG_TIMEOUT: Duration = Duration::from_secs(10);
pub const READY_TIMEOUT: Duration = Duration::from_secs(15);
pub const DISCORD_SESSION_WAIT: Duration = Duration::from_secs(15);
pub const DISCORD_CALL_TIMEOUT: Duration = Duration::from_secs(60);
pub const TELEGRAM_READY_TIMEOUT: Duration = Duration::from_secs(10);
pub const TELEGRAM_CALL_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a closing socket waits for the server's close frame before it lets go.
const CLOSE_WAIT: Duration = Duration::from_secs(5);
pub const DELIVERY_RETRY_START: Duration = Duration::from_secs(5);
pub const DELIVERY_RETRY_LIMIT: Duration = Duration::from_secs(60);
pub const DELIVERY_RETRY_TIME: Duration = Duration::from_secs(10 * 60);

/// The delays of the ingress. The default is the TypeScript's; tests use short ones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayTimings {
    pub backoff_start: Duration,
    pub backoff_limit: Duration,
    pub ping_interval: Duration,
    pub pong_timeout: Duration,
    pub ready_timeout: Duration,
    pub discord_session_wait: Duration,
    pub discord_call_timeout: Duration,
    pub telegram_ready_timeout: Duration,
    pub telegram_call_timeout: Duration,
    pub delivery_retry_start: Duration,
    pub delivery_retry_limit: Duration,
    pub delivery_retry_time: Duration,
}

impl Default for RelayTimings {
    fn default() -> Self {
        Self {
            backoff_start: BACKOFF_START,
            backoff_limit: BACKOFF_LIMIT,
            ping_interval: PING_INTERVAL,
            pong_timeout: PONG_TIMEOUT,
            ready_timeout: READY_TIMEOUT,
            discord_session_wait: DISCORD_SESSION_WAIT,
            discord_call_timeout: DISCORD_CALL_TIMEOUT,
            telegram_ready_timeout: TELEGRAM_READY_TIMEOUT,
            telegram_call_timeout: TELEGRAM_CALL_TIMEOUT,
            delivery_retry_start: DELIVERY_RETRY_START,
            delivery_retry_limit: DELIVERY_RETRY_LIMIT,
            delivery_retry_time: DELIVERY_RETRY_TIME,
        }
    }
}

/// Takes one delivery: the route id (Slack team, Discord guild or Telegram chat), the delivery, and whether the
/// relay kept it while this host was away (`queued`). The answer of a Slack delivery goes back to Slack.
///
/// The ingress calls a handler at once, in the order the frames came (as the TypeScript ingress did); only the
/// returned future is awaited apart. So a handler that starts its work in the call (the bridge sends the port call
/// then) keeps the relay's order.
pub type DeliveryHandler =
    Arc<dyn Fn(String, IngressDelivery, bool) -> BoxFuture<'static, IngressAnswer> + Send + Sync>;

/// A webhook delivery (`WebhookIngressDelivery`), as the relay sent it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebhookDelivery {
    pub route_id: String,
    pub delivery_id: String,
    pub timestamp: String,
    pub signature: String,
    pub body: Vec<u8>,
    /// `standard-webhooks` when the relay sent that format.
    pub format: Option<String>,
}

/// A GitHub delivery (`GitHubIngressDelivery`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubDelivery {
    pub event: String,
    pub delivery_id: String,
    pub body: Vec<u8>,
}

/// Takes the webhook deliveries (`handleWebhooks`): the answer is the status that goes back to the relay.
pub type WebhookHandler = Arc<dyn Fn(WebhookDelivery) -> BoxFuture<'static, u16> + Send + Sync>;

/// Takes the GitHub deliveries (`handleGitHub`): the answer is the status that goes back to the relay.
pub trait GithubHandler: Send + Sync {
    fn deliver(&self, delivery: GithubDelivery) -> BoxFuture<'static, u16>;
    /// The GitHub route was down while held, from `from` until it was ready again at `to` (ms since the epoch).
    fn offline(&self, from: u64, to: u64) -> BoxFuture<'static, ()>;
}

/// What changed, for [`RelayIngress::on_change`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum IngressChange {
    /// The state.
    State,
    /// The socket is ready: new capabilities, and new linked routes of Slack and Telegram (their listeners heard).
    Ready,
    /// The linked Discord guilds (their listeners heard).
    DiscordRoutes,
    /// The webhook route became ready (`webhook-ready`), or is not any more (its socket closed).
    WebhookReady,
    /// The GitHub route became ready (`github-ready`), or is not any more.
    GithubReady,
}

pub type ChangeListener = Arc<dyn Fn(IngressChange) + Send + Sync>;

/// The ingress as the app sees it: the state, whether Telegram calls work, and the linked routes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IngressSnapshot {
    pub state: IngressState,
    pub telegram: bool,
    pub slack_routes: Option<Vec<String>>,
    pub telegram_routes: Option<Vec<String>>,
    pub discord_routes: Option<Vec<String>>,
    /// `webhookReady()`.
    pub webhook_ready: bool,
    /// `githubReady()`.
    pub github_ready: bool,
}

pub(super) struct DiscordSession {
    pub(super) token: String,
    pub(super) url: String,
}

enum Outgoing {
    Text(String),
    Ping,
    Close(u16),
}

/// One socket. The ingress keeps the current one; frames of an old one are ignored.
pub(super) struct Socket {
    out: mpsc::UnboundedSender<Outgoing>,
    /// `readyState === OPEN`: connected and not closing.
    open: AtomicBool,
    /// The pongs that came. A ping's check looks for one after it (the TypeScript flag, reset at each ping, can be
    /// reset by the next ping before the check when the check is late).
    pongs: AtomicU64,
    stop: CancellationToken,
}

impl Socket {
    pub(super) fn send(&self, text: String) {
        let _ = self.out.send(Outgoing::Text(text));
    }
    pub(super) fn is_open(&self) -> bool {
        self.open.load(Ordering::Acquire)
    }
    /// `socket.close(code)`: a close frame, then the end.
    fn close(&self, code: u16) {
        self.open.store(false, Ordering::Release);
        let _ = self.out.send(Outgoing::Close(code));
    }
    /// `socket.terminate()`: the connection ends at once.
    fn terminate(&self) {
        self.open.store(false, Ordering::Release);
        self.stop.cancel();
    }
}

#[derive(Debug, Clone, Default)]
struct Linked {
    slack: Option<HashSet<String>>,
    telegram: Option<HashSet<String>>,
}

pub(super) struct Shared {
    disposing: bool,
    holders: HashMap<Platform, usize>,
    pub(super) state: IngressState,
    next_id: u64,
    state_listeners: HashMap<u64, StateListener>,
    route_listeners: HashMap<u64, (Platform, RoutesListener)>,
    discord_listeners: HashMap<u64, GuildListener>,
    change_listeners: HashMap<u64, ChangeListener>,
    session_waiters: HashMap<u64, oneshot::Sender<Option<Arc<DiscordSession>>>>,
    handler: Option<DeliveryHandler>,
    pub(super) socket: Option<Arc<Socket>>,
    retry: Option<(u64, AbortHandle)>,
    ping: Option<AbortHandle>,
    ready_deadline: Option<AbortHandle>,
    backoff: Duration,
    telegram_backoff: Duration,
    telegram_missing: bool,
    generation: u64,
    api_url: Option<String>,
    pub(super) signal_origin: Option<String>,
    pub(super) discord_session: Option<Arc<DiscordSession>>,
    pub(super) discord_guilds: Option<HashSet<String>>,
    pending_linked: Linked,
    linked: Linked,
    pub(super) capabilities: HashSet<String>,
    pub(super) telegram_calls: HashMap<String, oneshot::Sender<TelegramAnswer>>,
    queue_key: Option<String>,
    queued_routes: HashMap<String, (u64, watch::Receiver<bool>)>,
    queued_ids: HashSet<String>,
    direct_next: bool,
    webhook_holders: usize,
    webhook_handler: Option<WebhookHandler>,
    webhook_ready: bool,
    webhook_missing: bool,
    webhook_backoff: Duration,
    github_holders: usize,
    github_handler: Option<Arc<dyn GithubHandler>>,
    github_ready: bool,
    github_missing: bool,
    github_backoff: Duration,
    /// When the GitHub route went down while held (ms since the epoch), until it is ready again.
    github_lost_at: Option<u64>,
}

impl Shared {
    /// The holds of the messaging platforms.
    fn held(&self) -> usize {
        self.holders.values().sum()
    }
    fn unheld(&self) -> bool {
        self.held() == 0 && self.webhook_holders == 0 && self.github_holders == 0
    }
    /// `#loseGitHub`: a ready GitHub route that is still held goes down now.
    fn lose_github(&mut self) {
        if self.github_ready && self.github_holders > 0 {
            self.github_lost_at.get_or_insert_with(now_ms);
        }
        self.github_ready = false;
    }
    /// The socket is gone: the webhook route is not ready (`#webhookReady = false`), nor GitHub's (`#loseGitHub`).
    /// Returns the readiness that changed.
    fn lose_routes(&mut self) -> Vec<IngressChange> {
        let mut changed = Vec::new();
        if self.webhook_ready {
            changed.push(IngressChange::WebhookReady);
        }
        if self.github_ready {
            changed.push(IngressChange::GithubReady);
        }
        self.webhook_ready = false;
        self.lose_github();
        changed
    }
    pub(super) fn holds(&self, platform: Platform) -> bool {
        self.holders.get(&platform).copied().unwrap_or(0) > 0
    }
    fn id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }
    fn is_current(&self, socket: &Arc<Socket>) -> bool {
        self.socket
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, socket))
    }
    /// `#endTelegram`: the capabilities go, and the waiting calls end as `relay_unavailable`.
    fn end_telegram(&mut self) -> Vec<oneshot::Sender<TelegramAnswer>> {
        self.capabilities.clear();
        self.telegram_calls.drain().map(|(_, call)| call).collect()
    }
    fn changes(&self) -> Vec<ChangeListener> {
        self.change_listeners.values().cloned().collect()
    }
}

pub(super) fn relay_unavailable() -> TelegramAnswer {
    TelegramAnswer::Failed {
        error_code: 503,
        description: "relay_unavailable".into(),
        retry_after: None,
    }
}

pub(super) fn telegram_unavailable() -> AdapterError {
    AdapterError::Telegram {
        error_code: 503,
        description: "relay_unavailable".into(),
        retry_after: None,
    }
}

/// `Date.now()`.
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
}

/// What else than the messaging platforms holds the socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RouteHold {
    Webhooks,
    Github,
}

fn jittered(delay: Duration) -> Duration {
    delay.mul_f64(0.5 + random_fraction() / 2.0)
}

fn ids(route: Option<&RouteTicket>) -> Option<HashSet<String>> {
    route
        .and_then(|route| route.ids.as_ref())
        .map(|ids| ids.iter().cloned().collect())
}

fn sorted(set: Option<&HashSet<String>>) -> Option<Vec<String>> {
    set.map(|set| {
        let mut list: Vec<String> = set.iter().cloned().collect();
        list.sort();
        list
    })
}

pub(super) struct Inner {
    account: Arc<dyn RelayAccount>,
    pub(super) timings: RelayTimings,
    runtime: tokio::runtime::Handle,
    pub(super) http: crate::http::HttpClient,
    shared: Mutex<Shared>,
    /// Kept deliveries go to [`queued_worker`], which opens them one after another.
    queued_jobs: mpsc::UnboundedSender<QueuedJob>,
    queue_key: tokio::sync::OnceCell<Option<String>>,
    next_turn: AtomicU64,
}

/// A kept delivery as it came, for the worker that opens them in order.
struct QueuedJob {
    socket: Arc<Socket>,
    host_id: String,
    id: String,
    sealed: String,
}

/// A kept delivery that opened, with the turn of its route.
struct OpenedQueued {
    message: ServerMessage,
    previous: Option<watch::Receiver<bool>>,
    turn: QueuedTurn,
}

/// Opens the kept deliveries one at a time, in the order they came (`#queuedOrder`, a semaphore of one), and
/// starts the rest of each in its own task.
async fn queued_worker(inner: Weak<Inner>, mut jobs: mpsc::UnboundedReceiver<QueuedJob>) {
    while let Some(job) = jobs.recv().await {
        let Some(me) = inner.upgrade() else { return };
        if me.lock().disposing {
            continue;
        }
        let opened = me.open_queued(&job).await;
        let task = Arc::clone(&me);
        me.spawn(task.finish_queued(job, opened));
    }
}

/// Removes a queued route's turn when it ends (also when its task is cancelled).
struct QueuedTurn {
    inner: Weak<Inner>,
    route: String,
    turn: u64,
    done: watch::Sender<bool>,
}

impl Drop for QueuedTurn {
    fn drop(&mut self) {
        let _ = self.done.send(true);
        if let Some(inner) = self.inner.upgrade() {
            let mut shared = inner.lock();
            if shared
                .queued_routes
                .get(&self.route)
                .is_some_and(|(turn, _)| *turn == self.turn)
            {
                shared.queued_routes.remove(&self.route);
            }
        }
    }
}

impl Inner {
    pub(super) fn lock(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn spawn<F>(&self, task: F) -> AbortHandle
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        self.runtime.spawn(task).abort_handle()
    }

    fn spawn_open(self: &Arc<Self>) {
        let Some(generation) = self.begin_open() else {
            return;
        };
        let me = Arc::clone(self);
        self.spawn(async move { me.open(generation).await });
    }

    /// The part of `#open` before its first wait, done when the open is asked for (as the TypeScript does), not
    /// when its task runs: a new generation, so an older open stops at its next check, and no pending retry. Taken
    /// later, an open asked for first could finish before one asked for after a close took its generation, and leave
    /// a socket that nothing closes.
    fn begin_open(&self) -> Option<u64> {
        let mut shared = self.lock();
        if shared.disposing || shared.unheld() {
            return None;
        }
        shared.generation += 1;
        if let Some((_, retry)) = shared.retry.take() {
            retry.abort();
        }
        Some(shared.generation)
    }

    fn set_state(&self, state: IngressState) {
        let (listeners, changes) = {
            let mut shared = self.lock();
            if shared.state == state {
                return;
            }
            shared.state = state;
            let listeners: Vec<StateListener> = shared.state_listeners.values().cloned().collect();
            (listeners, shared.changes())
        };
        for listener in listeners {
            listener(state);
        }
        for change in changes {
            change(IngressChange::State);
        }
    }

    pub(super) fn telegram_available(&self) -> bool {
        let shared = self.lock();
        shared.state == IngressState::Online
            && shared.capabilities.contains(protocol::TELEGRAM_CAPABILITY)
    }

    fn acquire(self: &Arc<Self>, platform: Platform) -> Release {
        let (first, new_platform) = {
            let mut shared = self.lock();
            let before = shared.holders.get(&platform).copied().unwrap_or(0);
            shared.holders.insert(platform, before + 1);
            let first =
                shared.held() == 1 && shared.webhook_holders == 0 && shared.github_holders == 0;
            (first, before == 0)
        };
        if first {
            self.spawn_open();
        } else if new_platform {
            self.reconnect();
        }
        let me = Arc::downgrade(self);
        Release::new(move || {
            let Some(me) = me.upgrade() else { return };
            let unheld = {
                let mut shared = me.lock();
                if let Some(count) = shared.holders.get_mut(&platform) {
                    *count = count.saturating_sub(1);
                }
                shared.unheld()
            };
            if unheld {
                me.close();
            }
        })
    }

    /// `acquireWebhooks` and `acquireGitHub`.
    fn acquire_route(self: &Arc<Self>, route: RouteHold) -> Release {
        let (first, new_route) = {
            let mut shared = self.lock();
            let count = match route {
                RouteHold::Webhooks => &mut shared.webhook_holders,
                RouteHold::Github => &mut shared.github_holders,
            };
            *count += 1;
            let new_route = *count == 1;
            let first = shared.held() == 0 && shared.webhook_holders + shared.github_holders == 1;
            (first, new_route)
        };
        if first {
            self.spawn_open();
        } else if new_route {
            self.reconnect();
        }
        let me = Arc::downgrade(self);
        Release::new(move || {
            let Some(me) = me.upgrade() else { return };
            let unheld = {
                let mut shared = me.lock();
                match route {
                    RouteHold::Webhooks => {
                        shared.webhook_holders = shared.webhook_holders.saturating_sub(1);
                    }
                    RouteHold::Github => {
                        shared.github_holders = shared.github_holders.saturating_sub(1);
                        if shared.github_holders == 0 {
                            shared.github_lost_at = None;
                        }
                    }
                }
                shared.unheld()
            };
            if unheld {
                me.close();
            }
        })
    }

    fn reconnect(self: &Arc<Self>) {
        if self.lock().unheld() {
            return;
        }
        self.close();
        self.spawn_open();
    }

    /// `#wait`: shows the state and opens again after the backoff.
    fn wait(self: &Arc<Self>, state: IngressState) {
        self.set_state(state);
        let mut shared = self.lock();
        if shared.unheld() || shared.retry.is_some() || shared.disposing {
            return;
        }
        let delay = jittered(shared.backoff);
        shared.backoff = (shared.backoff * 2).min(self.timings.backoff_limit);
        let id = shared.id();
        let me = Arc::clone(self);
        let handle = self.spawn(async move {
            tokio::time::sleep(delay).await;
            if !me.take_retry(id) {
                return;
            }
            if let Some(generation) = me.begin_open() {
                me.open(generation).await;
            }
        });
        shared.retry = Some((id, handle));
    }

    /// A retry fires: false when it was cancelled meanwhile.
    fn take_retry(&self, id: u64) -> bool {
        let mut shared = self.lock();
        if shared.retry.as_ref().map(|(retry, _)| *retry) != Some(id) {
            return false;
        }
        shared.retry = None;
        true
    }

    /// `#retryRoutes`: a route ticket was missing (webhooks first, then GitHub, then Telegram), so the socket opens
    /// again later, on that route's backoff, to get it.
    fn retry_routes(self: &Arc<Self>) {
        let mut shared = self.lock();
        if shared.retry.is_some() {
            return;
        }
        let limit = self.timings.backoff_limit;
        let backoff = if shared.webhook_missing {
            &mut shared.webhook_backoff
        } else if shared.github_missing {
            &mut shared.github_backoff
        } else {
            &mut shared.telegram_backoff
        };
        let delay = jittered(*backoff);
        *backoff = (*backoff * 2).min(limit);
        let id = shared.id();
        let me = Arc::clone(self);
        let handle = self.spawn(async move {
            tokio::time::sleep(delay).await;
            if me.take_retry(id) {
                me.reconnect();
            }
        });
        shared.retry = Some((id, handle));
    }

    fn close(self: &Arc<Self>) {
        let (calls, socket, waiters, routes) = {
            let mut shared = self.lock();
            shared.generation += 1;
            if let Some((_, retry)) = shared.retry.take() {
                retry.abort();
            }
            if let Some(ping) = shared.ping.take() {
                ping.abort();
            }
            if let Some(deadline) = shared.ready_deadline.take() {
                deadline.abort();
            }
            let calls = shared.end_telegram();
            let socket = shared.socket.take();
            shared.discord_session = None;
            shared.discord_guilds = None;
            shared.linked = Linked::default();
            let routes = shared.lose_routes();
            let waiters: Vec<_> = if shared.unheld() {
                shared.session_waiters.drain().map(|(_, w)| w).collect()
            } else {
                Vec::new()
            };
            shared.backoff = self.timings.backoff_start;
            (calls, socket, waiters, routes)
        };
        for call in calls {
            let _ = call.send(relay_unavailable());
        }
        for waiter in waiters {
            let _ = waiter.send(None);
        }
        if let Some(socket) = socket {
            socket.close(1000);
        }
        self.tell(&routes);
        self.set_state(IngressState::Unavailable);
    }

    /// Tells the change listeners what changed.
    fn tell(&self, changed: &[IngressChange]) {
        if changed.is_empty() {
            return;
        }
        let listeners = self.lock().changes();
        for change in changed {
            for listener in &listeners {
                listener(*change);
            }
        }
    }

    fn dispose(self: &Arc<Self>) {
        {
            let mut shared = self.lock();
            shared.disposing = true;
            shared.holders.clear();
        }
        self.close();
        let mut shared = self.lock();
        shared.state_listeners.clear();
        shared.route_listeners.clear();
        shared.discord_listeners.clear();
        shared.change_listeners.clear();
        shared.handler = None;
        shared.webhook_handler = None;
        shared.webhook_holders = 0;
        shared.github_handler = None;
        shared.github_holders = 0;
    }

    async fn proxy_for(&self, signal_url: &str) -> Option<String> {
        let address = match signal_url.strip_prefix("ws") {
            Some(rest) => format!("http{rest}"),
            None => signal_url.to_string(),
        };
        protocol::proxy_url_from_rules(&self.account.resolve_proxy(&address).await)
    }

    /// `#open` after [`Self::begin_open`]. Every step after a wait checks that no newer open or close came
    /// meanwhile.
    async fn open(self: Arc<Self>, generation: u64) {
        let current = |me: &Self| me.lock().generation == generation;
        if !current(&self) {
            return;
        }
        let host = self.account.host().await;
        if !current(&self) {
            return;
        }
        let host = match host {
            Ok(host) => host,
            Err(error) => {
                tracing::warn!(error, "The account of this host could not be read.");
                return self.wait(IngressState::Unavailable);
            }
        };
        if !host.signed_in {
            return self.wait(IngressState::SignedOut);
        }
        let Some(host_id) = host.host_id.filter(|id| !id.is_empty()) else {
            return self.wait(IngressState::NoHost);
        };
        self.set_state(IngressState::Connecting);
        let (slack, discord, telegram, webhooks, github) = {
            let shared = self.lock();
            (
                shared.holds(Platform::Slack),
                shared.holds(Platform::Discord),
                shared.holds(Platform::Telegram),
                shared.webhook_holders > 0,
                shared.github_holders > 0,
            )
        };
        // The webhook and GitHub tickets may be missing while another route holds the socket: it opens without them
        // and again later for them. Alone, a missing one is a failed open.
        let webhooks_tolerant = slack || discord || telegram || github;
        let github_tolerant = slack || discord || telegram || webhooks;
        let account = &self.account;
        let (bootstrap, slack_route, discord_route, webhook_route, telegram_route, github_route) = tokio::join!(
            account.ticket(&host_id),
            async {
                if slack {
                    Some(account.slack_route(&host_id).await)
                } else {
                    None
                }
            },
            async {
                if discord {
                    Some(account.discord_route(&host_id).await)
                } else {
                    None
                }
            },
            async {
                if !webhooks {
                    return Ok(None);
                }
                match account.webhook_route(&host_id).await {
                    Ok(ticket) => Ok(Some(ticket)),
                    Err(_) if webhooks_tolerant => {
                        tracing::warn!(
                            "The webhook route ticket is not available. The socket opens again later for webhooks."
                        );
                        Ok(None)
                    }
                    Err(error) => Err(error),
                }
            },
            async {
                if telegram {
                    account.telegram_route(&host_id).await
                } else {
                    None
                }
            },
            async {
                if !github {
                    return Ok(None);
                }
                match account.github_route(&host_id).await {
                    Ok(ticket) => Ok(Some(ticket)),
                    Err(_) if github_tolerant => {
                        tracing::warn!(
                            "The GitHub route ticket is not available. The socket opens again later for GitHub."
                        );
                        Ok(None)
                    }
                    Err(error) => Err(error),
                }
            },
        );
        let issued = (|| -> Result<_, String> {
            Ok((
                bootstrap?,
                slack_route.transpose()?,
                discord_route.transpose()?,
                webhook_route?,
                github_route?,
            ))
        })();
        let (bootstrap, slack_route, discord_route, webhook_route, github_route) = match issued {
            Ok(issued) => issued,
            Err(error) => {
                if current(&self) {
                    tracing::warn!(error, "Signal tickets are not available now.");
                    self.wait(IngressState::Unavailable);
                }
                return;
            }
        };
        let direct_next = self.lock().direct_next;
        let proxy = if direct_next {
            None
        } else {
            self.proxy_for(&bootstrap.signal_url).await
        };
        let queue_key = self
            .queue_key
            .get_or_init(|| self.account.queue_key())
            .await
            .clone();
        let routes = protocol::HelloRoutes {
            slack: slack_route.as_ref().map(|route| route.ticket.clone()),
            discord: discord_route.clone(),
            webhook: webhook_route.clone(),
            telegram: telegram_route.as_ref().map(|route| route.ticket.clone()),
            github: github_route.clone(),
        };
        let hello = protocol::hello(&bootstrap.ticket, &routes, queue_key.as_deref());
        let (out, outgoing) = mpsc::unbounded_channel();
        let socket = Arc::new(Socket {
            out,
            open: AtomicBool::new(false),
            pongs: AtomicU64::new(0),
            stop: CancellationToken::new(),
        });
        {
            let mut shared = self.lock();
            shared.queue_key = queue_key;
            if shared.generation != generation || shared.unheld() {
                return;
            }
            shared.webhook_missing = webhooks && webhook_route.is_none();
            shared.github_missing = github && github_route.is_none();
            shared.telegram_missing = telegram && telegram_route.is_none();
            if telegram && telegram_route.is_some() {
                shared.telegram_backoff = self.timings.backoff_start;
            }
            shared.pending_linked = Linked {
                slack: ids(slack_route.as_ref()),
                telegram: ids(telegram_route.as_ref()),
            };
            shared.socket = Some(Arc::clone(&socket));
            if let Some(deadline) = shared.ready_deadline.take() {
                deadline.abort();
            }
            let me = Arc::downgrade(&self);
            let watched = Arc::clone(&socket);
            let me_timings = self.timings.clone();
            shared.ready_deadline = Some(self.spawn(async move {
                tokio::time::sleep(me_timings.ready_timeout).await;
                let Some(me) = me.upgrade() else { return };
                let current = {
                    let mut shared = me.lock();
                    shared.ready_deadline = None;
                    shared.is_current(&watched)
                };
                if current {
                    watched.terminate();
                }
            }));
            shared.api_url = protocol::discord_api_url(&bootstrap.signal_url);
            shared.signal_origin = protocol::signal_http_origin(&bootstrap.signal_url);
        }
        let me = Arc::clone(&self);
        self.spawn(async move {
            me.run_socket(
                socket,
                outgoing,
                bootstrap.signal_url,
                proxy,
                hello,
                host_id,
            )
            .await;
        });
    }

    async fn run_socket(
        self: Arc<Self>,
        socket: Arc<Socket>,
        mut outgoing: mpsc::UnboundedReceiver<Outgoing>,
        url: String,
        proxy: Option<String>,
        hello: String,
        host_id: String,
    ) {
        let proxied = proxy.is_some();
        let connected = tokio::select! {
            _ = socket.stop.cancelled() => None,
            result = ws::connect_via(&url, proxy.as_deref()) => match result {
                Ok(stream) => Some(stream),
                Err(error) => {
                    tracing::warn!(error = %error, "The Signal socket did not connect.");
                    None
                }
            },
        };
        let Some(stream) = connected else {
            return self.closed(&socket, false, proxied);
        };
        let (mut sink, mut incoming) = stream.split();
        socket.open.store(true, Ordering::Release);
        let mut closing: Option<tokio::time::Instant> = None;
        if sink.send(Message::text(hello)).await.is_ok() {
            loop {
                let deadline = closing;
                let close_deadline = async move {
                    match deadline {
                        Some(deadline) => tokio::time::sleep_until(deadline).await,
                        None => std::future::pending().await,
                    }
                };
                tokio::select! {
                    _ = socket.stop.cancelled() => break,
                    () = close_deadline => break,
                    frame = outgoing.recv(), if closing.is_none() => {
                        let sent = match frame {
                            Some(Outgoing::Text(text)) => sink.send(Message::text(text)).await,
                            Some(Outgoing::Ping) => sink.send(Message::Ping(Bytes::new())).await,
                            Some(Outgoing::Close(code)) => {
                                closing = Some(tokio::time::Instant::now() + CLOSE_WAIT);
                                sink.send(Message::Close(Some(CloseFrame { code: code.into(), reason: "".into() }))).await
                            }
                            None => break,
                        };
                        if sent.is_err() {
                            break;
                        }
                    }
                    message = incoming.next() => match message {
                        Some(Ok(Message::Text(text))) => self.receive(&socket, &host_id, text.as_str()),
                        Some(Ok(Message::Pong(_))) => {
                            socket.pongs.fetch_add(1, Ordering::AcqRel);
                        }
                        Some(Ok(Message::Close(_))) => {
                            // As `ws`: the server's close frame is answered before the connection ends.
                            if closing.is_none() {
                                let _ = tokio::time::timeout(CLOSE_WAIT, sink.flush()).await;
                            }
                            break;
                        }
                        Some(Err(_)) | None => break,
                        Some(Ok(_)) => {}
                    },
                }
            }
        }
        socket.open.store(false, Ordering::Release);
        self.closed(&socket, true, proxied);
    }

    /// The socket ended (the `close` event).
    fn closed(self: &Arc<Self>, socket: &Arc<Socket>, opened: bool, proxied: bool) {
        let (calls, held, routes) = {
            let mut shared = self.lock();
            if !shared.is_current(socket) {
                return;
            }
            shared.socket = None;
            shared.direct_next = proxied && !opened;
            shared.discord_session = None;
            shared.discord_guilds = None;
            shared.linked = Linked::default();
            let calls = shared.end_telegram();
            if let Some(ping) = shared.ping.take() {
                ping.abort();
            }
            if let Some(deadline) = shared.ready_deadline.take() {
                deadline.abort();
            }
            let routes = shared.lose_routes();
            (calls, !shared.unheld(), routes)
        };
        for call in calls {
            let _ = call.send(relay_unavailable());
        }
        self.tell(&routes);
        if held {
            self.wait(IngressState::Unavailable);
        }
    }

    /// `#receive`. Frames are handled in the order they come, at once; only the waits (a handler, the opening of a
    /// kept delivery) go on in their own tasks, as the TypeScript fibers did after their first wait.
    fn receive(self: &Arc<Self>, socket: &Arc<Socket>, host_id: &str, text: &str) {
        if self.lock().disposing {
            return;
        }
        let decoded = serde_json::from_str::<serde_json::Value>(text)
            .map_err(|_| protocol::Invalid)
            .and_then(|value| protocol::decode_server_message(&value));
        let message = match decoded {
            Err(_) => {
                if self.lock().is_current(socket) {
                    socket.close(1002);
                }
                return;
            }
            Ok(None) => return,
            Ok(Some(message)) => message,
        };
        if let ServerMessage::QueuedDelivery { id, sealed } = message {
            if !self.lock().queued_ids.insert(id.clone()) {
                return;
            }
            let _ = self.queued_jobs.send(QueuedJob {
                socket: Arc::clone(socket),
                host_id: host_id.to_string(),
                id,
                sealed,
            });
            return;
        }
        if !self.lock().is_current(socket) {
            return;
        }
        let again = matches!(
            message,
            ServerMessage::DiscordDelivery { .. } | ServerMessage::TelegramDelivery { .. }
        )
        .then(|| message.clone());
        let Some(work) = self.dispatch(socket, message, false) else {
            return;
        };
        let me = Arc::clone(self);
        let socket = Arc::clone(socket);
        self.spawn(async move {
            let status = work.await;
            if let Some(message) = again {
                me.deliver_again(&socket, message, false, status).await;
            }
        });
    }

    async fn deliver_again(
        self: &Arc<Self>,
        socket: &Arc<Socket>,
        message: ServerMessage,
        queued: bool,
        mut status: u16,
    ) -> bool {
        let until = tokio::time::Instant::now() + self.timings.delivery_retry_time;
        let mut wait = self.timings.delivery_retry_start;
        while status >= 500 {
            if tokio::time::Instant::now() + wait > until {
                tracing::warn!("A chat delivery was not taken in time.");
                return false;
            }
            tokio::time::sleep(wait).await;
            if self.lock().disposing {
                return false;
            }
            wait = (wait * 2).min(self.timings.delivery_retry_limit);
            status = match self.dispatch(socket, message.clone(), queued) {
                Some(work) => work.await,
                None => return true,
            };
        }
        true
    }

    /// The part of `#receive` under `#queuedOrder`: opens a kept delivery with the queue key and puts it behind the
    /// earlier ones of its route. The worker runs these one at a time, in the order the deliveries came.
    async fn open_queued(self: &Arc<Self>, job: &QueuedJob) -> Option<OpenedQueued> {
        let has_key = self.lock().queue_key.is_some();
        let opened = if has_key {
            self.account.open_queued(&job.host_id, &job.sealed).await
        } else {
            None
        };
        let message = opened
            .and_then(|value| protocol::decode_server_message(&value).ok().flatten())
            .filter(|message| message.queued_route().is_some())?;
        let route = message.queued_route().unwrap_or_default();
        let (done, wait) = watch::channel(false);
        let turn = self.next_turn.fetch_add(1, Ordering::Relaxed);
        let previous = self
            .lock()
            .queued_routes
            .insert(route.clone(), (turn, wait))
            .map(|(_, previous)| previous);
        Some(OpenedQueued {
            message,
            previous,
            turn: QueuedTurn {
                inner: Arc::downgrade(self),
                route,
                turn,
                done,
            },
        })
    }

    /// The rest of a kept delivery: after the earlier ones of its route it goes to the handler, then the relay may
    /// forget it (the acknowledgement goes on the current socket).
    async fn finish_queued(self: Arc<Self>, job: QueuedJob, opened: Option<OpenedQueued>) {
        match opened {
            Some(OpenedQueued {
                message,
                previous,
                turn,
            }) => {
                if let Some(mut previous) = previous {
                    let _ = previous.wait_for(|finished| *finished).await;
                }
                let taken = match self.dispatch(&job.socket, message.clone(), true) {
                    Some(work) => {
                        let status = work.await;
                        self.deliver_again(&job.socket, message, true, status).await
                    }
                    None => true,
                };
                if taken {
                    self.ack(&job.id);
                }
                drop(turn);
            }
            None => {
                tracing::warn!("A kept delivery from Signal could not be opened, and is dropped.");
                self.ack(&job.id);
            }
        }
        self.lock().queued_ids.remove(&job.id);
    }

    fn ack(&self, id: &str) {
        let shared = self.lock();
        let Some(current) = shared.socket.as_ref() else {
            return;
        };
        if current.is_open()
            && shared
                .capabilities
                .contains(protocol::INGRESS_QUEUE_CAPABILITY)
        {
            current.send(protocol::queued_ack(id));
        }
    }

    fn handler(&self) -> Option<DeliveryHandler> {
        self.lock().handler.clone()
    }

    /// `#dispatch`: what a frame changes happens now; the wait for a handler (and the Slack answer after it) is the
    /// returned work.
    fn dispatch(
        self: &Arc<Self>,
        socket: &Arc<Socket>,
        message: ServerMessage,
        queued: bool,
    ) -> Option<BoxFuture<'static, u16>> {
        match message {
            ServerMessage::Ready { capabilities } => {
                self.ready(socket, capabilities);
                None
            }
            ServerMessage::WebhookReady => {
                {
                    let mut shared = self.lock();
                    shared.webhook_ready = true;
                    shared.webhook_backoff = self.timings.backoff_start;
                }
                self.tell(&[IngressChange::WebhookReady]);
                None
            }
            ServerMessage::GithubReady => {
                let (lost_at, handler) = {
                    let mut shared = self.lock();
                    shared.github_ready = true;
                    shared.github_backoff = self.timings.backoff_start;
                    (shared.github_lost_at.take(), shared.github_handler.clone())
                };
                self.tell(&[IngressChange::GithubReady]);
                match (lost_at, handler) {
                    (Some(from), Some(handler)) => {
                        let work = handler.offline(from, now_ms());
                        Some(Box::pin(async move {
                            work.await;
                            200
                        }))
                    }
                    _ => None,
                }
            }
            ServerMessage::WebhookDelivery {
                request_id,
                route_id,
                delivery_id,
                timestamp,
                signature,
                body,
                format,
            } => {
                let handler = self.lock().webhook_handler.clone();
                let answer = handler.map(|handler| {
                    handler(WebhookDelivery {
                        route_id,
                        delivery_id,
                        timestamp,
                        signature,
                        body,
                        format,
                    })
                });
                let socket = Arc::clone(socket);
                Some(Box::pin(async move {
                    let status = match answer {
                        Some(answer) => answer.await,
                        None => 503,
                    };
                    if socket.is_open() {
                        socket.send(protocol::route_result("webhook", &request_id, status));
                    }
                    status
                }))
            }
            ServerMessage::GithubDelivery {
                request_id,
                event,
                delivery_id,
                body,
            } => {
                let handler = self.lock().github_handler.clone();
                let answer = handler.map(|handler| {
                    handler.deliver(GithubDelivery {
                        event,
                        delivery_id,
                        body,
                    })
                });
                let socket = Arc::clone(socket);
                Some(Box::pin(async move {
                    let status = match answer {
                        Some(answer) => answer.await,
                        None => 503,
                    };
                    if socket.is_open() {
                        socket.send(protocol::route_result("github", &request_id, status));
                    }
                    status
                }))
            }
            ServerMessage::Error { code } => {
                tracing::warn!(code, "Signal refused the ingress socket.");
                None
            }
            ServerMessage::DiscordSession { token, guilds } => {
                let (session, waiters) = {
                    let mut shared = self.lock();
                    let url = shared.api_url.clone()?;
                    let session = Arc::new(DiscordSession { token, url });
                    shared.discord_session = Some(Arc::clone(&session));
                    let waiters: Vec<_> = shared.session_waiters.drain().map(|(_, w)| w).collect();
                    (session, waiters)
                };
                for waiter in waiters {
                    let _ = waiter.send(Some(Arc::clone(&session)));
                }
                self.set_discord_guilds(guilds.into_iter().collect());
                None
            }
            ServerMessage::DiscordDelivery { guild_id, delivery } => {
                let Some(handler) = self.handler() else {
                    return Some(Box::pin(std::future::ready(503)));
                };
                let work = handler(guild_id, IngressDelivery::Discord(*delivery), queued);
                Some(Box::pin(async move { work.await.status }))
            }
            ServerMessage::TelegramCallResult { request_id, answer } => {
                let call = self.lock().telegram_calls.remove(&request_id);
                if let Some(call) = call {
                    let _ = call.send(answer);
                }
                None
            }
            ServerMessage::TelegramDelivery {
                bot_id,
                chat_id,
                body,
                linked,
            } => {
                if linked && let Some(chats) = self.lock().linked.telegram.as_mut() {
                    chats.insert(chat_id.clone());
                }
                let Some(handler) = self.handler() else {
                    return Some(Box::pin(std::future::ready(503)));
                };
                let delivery = IngressDelivery::Telegram {
                    bot_id,
                    body,
                    linked,
                };
                let work = handler(chat_id, delivery, queued);
                Some(Box::pin(async move { work.await.status }))
            }
            ServerMessage::SlackDelivery {
                request_id,
                team_id,
                kind,
                retry_num,
                body,
            } => {
                let answer = self.handler().map(|handler| {
                    let delivery = IngressDelivery::Slack {
                        kind,
                        retry_num,
                        body,
                    };
                    handler(team_id, delivery, queued)
                });
                let socket = Arc::clone(socket);
                Some(Box::pin(async move {
                    let answer = match answer {
                        Some(answer) => answer.await,
                        None => IngressAnswer::status(503),
                    };
                    if queued || !socket.is_open() {
                        return answer.status;
                    }
                    socket.send(protocol::slack_result(
                        &request_id,
                        answer.status,
                        answer.content_type.as_deref(),
                        answer.body.as_deref(),
                    ));
                    answer.status
                }))
            }
            ServerMessage::QueuedDelivery { .. } | ServerMessage::Other => None,
        }
    }

    fn ready(self: &Arc<Self>, socket: &Arc<Socket>, capabilities: Vec<String>) {
        let (routes, missing, changes) = {
            let mut shared = self.lock();
            if let Some(deadline) = shared.ready_deadline.take() {
                deadline.abort();
            }
            shared.capabilities = capabilities.into_iter().collect();
            shared.backoff = self.timings.backoff_start;
            if let Some(ping) = shared.ping.take() {
                ping.abort();
            }
            shared.ping = Some(self.start_ping(socket));
            shared.linked = shared.pending_linked.clone();
            let routes: Vec<(RoutesListener, Option<HashSet<String>>)> = shared
                .route_listeners
                .values()
                .map(|(platform, listener)| {
                    let ids = match platform {
                        Platform::Slack => shared.linked.slack.clone(),
                        Platform::Telegram => shared.linked.telegram.clone(),
                        _ => None,
                    };
                    (Arc::clone(listener), ids)
                })
                .collect();
            let missing =
                shared.webhook_missing || shared.github_missing || shared.telegram_missing;
            (routes, missing, shared.changes())
        };
        for (listener, ids) in routes {
            listener(ids.as_ref());
        }
        for change in &changes {
            change(IngressChange::Ready);
        }
        self.set_state(IngressState::Online);
        if missing {
            self.retry_routes();
        }
    }

    fn start_ping(self: &Arc<Self>, socket: &Arc<Socket>) -> AbortHandle {
        let me = Arc::downgrade(self);
        let socket = Arc::clone(socket);
        let (interval, pong_timeout) = (self.timings.ping_interval, self.timings.pong_timeout);
        self.spawn(async move {
            let start = tokio::time::Instant::now() + interval;
            let mut ticks = tokio::time::interval_at(start, interval);
            ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                ticks.tick().await;
                let Some(me) = me.upgrade() else { return };
                if !me.lock().is_current(&socket) {
                    continue;
                }
                let seen = socket.pongs.load(Ordering::Acquire);
                let _ = socket.out.send(Outgoing::Ping);
                let watched = Arc::clone(&socket);
                me.spawn(async move {
                    tokio::time::sleep(pong_timeout).await;
                    if watched.pongs.load(Ordering::Acquire) == seen {
                        watched.terminate();
                    }
                });
            }
        })
    }

    pub(super) fn set_discord_guilds(&self, guilds: HashSet<String>) {
        let (listeners, changes) = {
            let mut shared = self.lock();
            shared.discord_guilds = Some(guilds.clone());
            let listeners: Vec<GuildListener> =
                shared.discord_listeners.values().cloned().collect();
            (listeners, shared.changes())
        };
        for listener in listeners {
            listener(&guilds);
        }
        for change in changes {
            change(IngressChange::DiscordRoutes);
        }
    }

    /// `#awaitSession`: the Discord session, or the next one while a Discord connection holds the ingress.
    pub(super) async fn await_session(self: &Arc<Self>) -> Option<Arc<DiscordSession>> {
        struct Waiting<'a>(&'a Inner, u64);
        impl Drop for Waiting<'_> {
            fn drop(&mut self) {
                self.0.lock().session_waiters.remove(&self.1);
            }
        }
        let (id, wait) = {
            let mut shared = self.lock();
            let current = shared.discord_session.clone();
            if current.is_some() || shared.disposing || !shared.holds(Platform::Discord) {
                return current;
            }
            let (tx, rx) = oneshot::channel();
            let id = shared.id();
            shared.session_waiters.insert(id, tx);
            (id, rx)
        };
        let _waiting = Waiting(self, id);
        wait.await.ok().flatten()
    }

    /// `#telegramReady`: Telegram calls work now, or within 10 s while the socket connects.
    pub(super) async fn telegram_ready(self: &Arc<Self>) -> Result<(), AdapterError> {
        if self.telegram_available() {
            return Ok(());
        }
        if self.lock().state == IngressState::Online {
            return Err(telegram_unavailable());
        }
        let changed = Arc::new(tokio::sync::Notify::new());
        let notify = Arc::clone(&changed);
        let mut listening = self.add_state_listener(Arc::new(move |_| notify.notify_one()));
        let available = async {
            loop {
                if self.telegram_available() {
                    return;
                }
                changed.notified().await;
            }
        };
        let ready = tokio::time::timeout(self.timings.telegram_ready_timeout, available).await;
        listening.cancel();
        ready.map_err(|_| telegram_unavailable())
    }

    fn add_state_listener(self: &Arc<Self>, listener: StateListener) -> Release {
        let id = {
            let mut shared = self.lock();
            let id = shared.id();
            shared.state_listeners.insert(id, listener);
            id
        };
        let me = Arc::downgrade(self);
        Release::new(move || {
            if let Some(me) = me.upgrade() {
                me.lock().state_listeners.remove(&id);
            }
        })
    }
}

/// The relay ingress. Make it inside a tokio runtime: its timers and sockets run there.
#[derive(Clone)]
pub struct RelayIngress {
    inner: Arc<Inner>,
}

/// A [`RelayIngress`] that does not keep it alive, for a listener the ingress itself keeps.
#[derive(Clone)]
pub struct WeakRelayIngress(Weak<Inner>);

impl WeakRelayIngress {
    pub fn upgrade(&self) -> Option<RelayIngress> {
        self.0.upgrade().map(|inner| RelayIngress { inner })
    }
}

impl RelayIngress {
    pub fn new(account: Arc<dyn RelayAccount>) -> Self {
        Self::with_timings(account, RelayTimings::default())
    }

    /// Other delays (tests).
    pub fn with_timings(account: Arc<dyn RelayAccount>, timings: RelayTimings) -> Self {
        let (queued_jobs, jobs) = mpsc::unbounded_channel();
        let ingress = Self {
            inner: Arc::new(Inner {
                account,
                timings: timings.clone(),
                runtime: tokio::runtime::Handle::current(),
                http: crate::http::HttpClient::new(),
                shared: Mutex::new(Shared {
                    disposing: false,
                    holders: HashMap::new(),
                    state: IngressState::Unavailable,
                    next_id: 0,
                    state_listeners: HashMap::new(),
                    route_listeners: HashMap::new(),
                    discord_listeners: HashMap::new(),
                    change_listeners: HashMap::new(),
                    session_waiters: HashMap::new(),
                    handler: None,
                    socket: None,
                    retry: None,
                    ping: None,
                    ready_deadline: None,
                    backoff: timings.backoff_start,
                    telegram_backoff: timings.backoff_start,
                    telegram_missing: false,
                    generation: 0,
                    api_url: None,
                    signal_origin: None,
                    discord_session: None,
                    discord_guilds: None,
                    pending_linked: Linked::default(),
                    linked: Linked::default(),
                    capabilities: HashSet::new(),
                    telegram_calls: HashMap::new(),
                    queue_key: None,
                    queued_routes: HashMap::new(),
                    queued_ids: HashSet::new(),
                    direct_next: false,
                    webhook_holders: 0,
                    webhook_handler: None,
                    webhook_ready: false,
                    webhook_missing: false,
                    webhook_backoff: timings.backoff_start,
                    github_holders: 0,
                    github_handler: None,
                    github_ready: false,
                    github_missing: false,
                    github_backoff: timings.backoff_start,
                    github_lost_at: None,
                }),
                queued_jobs,
                queue_key: tokio::sync::OnceCell::new(),
                next_turn: AtomicU64::new(1),
            }),
        };
        ingress
            .inner
            .spawn(queued_worker(Arc::downgrade(&ingress.inner), jobs));
        ingress
    }

    /// Where the deliveries go (`handle`). `None`: Slack deliveries are answered 503, the others dropped.
    pub fn handle(&self, handler: Option<DeliveryHandler>) {
        self.inner.lock().handler = handler;
    }

    /// Holds the socket for this host's webhook routes (`acquireWebhooks`): it opens (again) with their ticket.
    pub fn acquire_webhooks(&self) -> Release {
        self.inner.acquire_route(RouteHold::Webhooks)
    }

    /// Holds the socket for the GitHub repositories this host follows (`acquireGitHub`).
    pub fn acquire_github(&self) -> Release {
        self.inner.acquire_route(RouteHold::Github)
    }

    /// GitHub has been without its route since `at` (ms since the epoch) for the GitHub holds taken here: a socket
    /// before this ingress lost it (the core restarted, or the app's own socket closed before it handed its holds
    /// over). As for a route this socket lost, the time without GitHub events goes to the handler once the route is
    /// ready (at once if it is ready now); an earlier time without it kept here stays. No GitHub hold: nothing.
    pub fn github_lost_since(&self, at: u64) {
        let ready_handler = {
            let mut shared = self.inner.lock();
            if shared.github_holders == 0 {
                return;
            }
            if shared.github_ready {
                shared.github_handler.clone()
            } else {
                let from = shared.github_lost_at.map_or(at, |known| known.min(at));
                shared.github_lost_at = Some(from);
                None
            }
        };
        if let Some(handler) = ready_handler {
            self.inner.spawn(handler.offline(at, now_ms()));
        }
    }

    /// Where the webhook deliveries go (`handleWebhooks`). `None`: they are answered 503.
    pub fn handle_webhooks(&self, handler: Option<WebhookHandler>) {
        self.inner.lock().webhook_handler = handler;
    }

    /// Where the GitHub deliveries and the times without them go (`handleGitHub`). `None`: deliveries are answered
    /// 503.
    pub fn handle_github(&self, handler: Option<Arc<dyn GithubHandler>>) {
        self.inner.lock().github_handler = handler;
    }

    /// The relay takes this host's webhook deliveries now (`webhookReady`).
    pub fn webhook_ready(&self) -> bool {
        self.inner.lock().webhook_ready
    }

    /// The relay takes this host's GitHub deliveries now (`githubReady`).
    pub fn github_ready(&self) -> bool {
        self.inner.lock().github_ready
    }

    /// The relay keeps deliveries for this host while it is away (`queueReady`).
    pub fn queue_ready(&self) -> bool {
        let shared = self.inner.lock();
        shared.queue_key.is_some()
            && shared
                .capabilities
                .contains(protocol::INGRESS_QUEUE_CAPABILITY)
    }

    /// Calls `listener` after the state, the capabilities or the linked routes changed.
    pub fn on_change(&self, listener: ChangeListener) -> Release {
        let id = {
            let mut shared = self.inner.lock();
            let id = shared.id();
            shared.change_listeners.insert(id, listener);
            id
        };
        let me = Arc::downgrade(&self.inner);
        Release::new(move || {
            if let Some(me) = me.upgrade() {
                me.lock().change_listeners.remove(&id);
            }
        })
    }

    pub fn snapshot(&self) -> IngressSnapshot {
        let shared = self.inner.lock();
        IngressSnapshot {
            state: shared.state,
            telegram: shared.state == IngressState::Online
                && shared.capabilities.contains(protocol::TELEGRAM_CAPABILITY),
            slack_routes: sorted(shared.linked.slack.as_ref()),
            telegram_routes: sorted(shared.linked.telegram.as_ref()),
            discord_routes: sorted(shared.discord_guilds.as_ref()),
            webhook_ready: shared.webhook_ready,
            github_ready: shared.github_ready,
        }
    }

    /// Closes the socket for good; holds and listeners are dropped.
    pub fn dispose(&self) {
        self.inner.dispose();
    }

    pub fn downgrade(&self) -> WeakRelayIngress {
        WeakRelayIngress(Arc::downgrade(&self.inner))
    }
}

impl Ingress for RelayIngress {
    fn acquire(&self, platform: Platform) -> Release {
        self.inner.acquire(platform)
    }

    fn state(&self) -> IngressState {
        self.inner.lock().state
    }

    fn on_state(&self, listener: StateListener) -> Release {
        self.inner.add_state_listener(listener)
    }

    fn on_linked_routes(&self, platform: Platform, listener: RoutesListener) -> Release {
        let (id, current) = {
            let mut shared = self.inner.lock();
            let id = shared.id();
            shared
                .route_listeners
                .insert(id, (platform, Arc::clone(&listener)));
            let current = match platform {
                Platform::Slack => shared.linked.slack.clone(),
                Platform::Telegram => shared.linked.telegram.clone(),
                _ => None,
            };
            (id, current)
        };
        if let Some(ids) = current {
            listener(Some(&ids));
        }
        let me = Arc::downgrade(&self.inner);
        Release::new(move || {
            if let Some(me) = me.upgrade() {
                me.lock().route_listeners.remove(&id);
            }
        })
    }

    fn on_discord_routes(&self, listener: GuildListener) -> Release {
        let id = {
            let mut shared = self.inner.lock();
            let id = shared.id();
            shared.discord_listeners.insert(id, listener);
            id
        };
        let me = Arc::downgrade(&self.inner);
        Release::new(move || {
            if let Some(me) = me.upgrade() {
                me.lock().discord_listeners.remove(&id);
            }
        })
    }

    fn telegram(&self) -> Arc<dyn TelegramGateway> {
        Arc::new(super::gateways::RelayTelegram::new(Arc::clone(&self.inner)))
    }

    fn discord(&self) -> Arc<dyn DiscordApi> {
        Arc::new(super::gateways::RelayDiscord::new(Arc::clone(&self.inner)))
    }

    fn reconnect(&self) {
        self.inner.reconnect();
    }
}
