//! `TeamWebRtcBridge` (`src/main/team-webrtc-bridge.ts`): the main side of the hidden page that owns the peer
//! connections. It opens the page ([`PageHost`]), waits for `bridge-ready` (10 s), posts commands with a `commandId`
//! and waits for `command-complete` / `command-error` (15 s, 75 s for `send` and `send-egress`), checks that the page
//! answers (a `ping` every 30 s; after 2 checks without an answer or any other message the page is stopped unless it
//! shares its process), turns the page's messages into events, and resets when the page is lost (known peers get
//! `disconnected`).
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use futures_util::FutureExt;
use futures_util::future::{BoxFuture, Shared};
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};
use tokio::task::AbortHandle;

use codebot_team::client::ice_diagnostics::{ice_server_error_detail, is_other_adapter_error, known_ice_candidate_route};

use crate::drops::{self, Drops};
use crate::error::{RtcError, RtcResult};
use crate::messages::{
    BridgeEvent, BridgeMessage, Channel, Command, ConnectInput, IceServer, IcePolicy, IncomingConnection,
    LinkPath, PathKind, decode_bridge_message,
};
use crate::page::{PageEvent, PageHost, PageInbox, PageMessage, PagePort, Payload};
use crate::texts;
use crate::web_path::WebPathOffer;

pub const COMMAND_TIMEOUT: Duration = Duration::from_millis(15_000);
pub const SEND_COMMAND_TIMEOUT: Duration = Duration::from_millis(75_000);
pub const LIVENESS_INTERVAL: Duration = Duration::from_millis(30_000);
pub const LIVENESS_MISSES: u32 = 2;
pub const LIVENESS_DEAF_CHECKS: u32 = 4;
pub const READY_TIMEOUT: Duration = Duration::from_millis(10_000);
/// How long the page has for each of two answers when it opens its Signal sockets again ([`Bridge::renew_signals`]).
pub const RENEW_TIMEOUT: Duration = Duration::from_millis(10_000);

const LOG: &str = "team-webrtc-bridge";

/// A bridge event listener (`bridge.on(name, listener)`). Listeners run in the order they were added, on the task that
/// reads the page, one event at a time (as an `EventEmitter`): a listener must not block.
pub type Listener = Arc<dyn Fn(&BridgeEvent) + Send + Sync>;

/// What `on` returns, for `off`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ListenerId(u64);

type ReadyFuture = Shared<BoxFuture<'static, RtcResult<()>>>;

struct OpenPage {
    generation: u64,
    port: Arc<dyn PagePort>,
}

#[derive(Default)]
struct State {
    /// `#port` (and `#window`): the open page.
    page: Option<OpenPage>,
    /// `#ready`: the start in progress or done.
    ready: Option<(u64, ReadyFuture)>,
    /// `#stopping`.
    stopping: Option<ReadyFuture>,
    pending: HashMap<String, oneshot::Sender<RtcResult<()>>>,
    ice_servers: HashMap<String, Vec<IceServer>>,
    /// `#peers` (a `Set`: insertion order).
    peers: Vec<String>,
    /// `#lostWindow`: the page that was lost, closed at the next start or reset.
    lost: Option<Arc<dyn PagePort>>,
    /// `#scope`: the start and the liveness check.
    scope: Vec<AbortHandle>,
    /// The `bridge-ready` wait of the page being opened.
    ready_signal: Option<(u64, oneshot::Sender<RtcResult<()>>)>,
    home: HashSet<String>,
    links: HashMap<String, LinkPath>,
}

struct Inner {
    host: Arc<dyn PageHost>,
    ice_transport_policy: IcePolicy,
    state: Mutex<State>,
    listeners: Mutex<Vec<(ListenerId, Listener)>>,
    next_id: AtomicU64,
    /// Counts the page's messages: the liveness check sees that a slow page still works.
    heard: AtomicU64,
    answers: AtomicU64,
    drops: Mutex<Drops>,
}

/// `TeamWebRtcBridge`. Cheap to clone; all clones are the same bridge.
#[derive(Clone)]
pub struct Bridge(Arc<Inner>);

impl Bridge {
    /// `new TeamWebRtcBridge({ iceTransportPolicy })` with the page host of this process.
    pub fn new(host: Arc<dyn PageHost>, ice_transport_policy: IcePolicy) -> Self {
        Self(Arc::new(Inner {
            host,
            ice_transport_policy,
            state: Mutex::new(State::default()),
            listeners: Mutex::new(Vec::new()),
            next_id: AtomicU64::new(1),
            heard: AtomicU64::new(0),
            answers: AtomicU64::new(0),
            drops: Mutex::default(),
        }))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn drops(&self) -> MutexGuard<'_, Drops> {
        self.0.drops.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn log_drop(&self, peer_id: &str, code: &str, stalled_ms: Option<f64>) {
        let line = self.drops().dropped(peer_id, code, stalled_ms, drops::now_ms());
        if let Some(line) = line {
            tracing::info!(target: LOG, peer = %peer_id, "WebRTC {line}");
        }
    }

    fn log_all_drops(&self, code: &str) {
        let lines = self.drops().all_dropped(code, drops::now_ms());
        for line in lines {
            tracing::info!(target: LOG, "WebRTC {line}");
        }
    }

    fn next(&self) -> u64 {
        self.0.next_id.fetch_add(1, Ordering::Relaxed)
    }

    /// `bridge.on(...)`.
    pub fn on(&self, listener: Listener) -> ListenerId {
        let id = ListenerId(self.next());
        self.0.listeners.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).push((id, listener));
        id
    }

    /// `bridge.off(...)`.
    pub fn off(&self, id: ListenerId) {
        self.0.listeners.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).retain(|(other, _)| *other != id);
    }

    /// `this.emit(...)`: the listeners at the time of the emit, in order.
    fn emit(&self, event: BridgeEvent) {
        let listeners: Vec<Listener> = self
            .0
            .listeners
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .map(|(_, listener)| listener.clone())
            .collect();
        for listener in listeners {
            listener(&event);
        }
    }

    /// Whether the page is open (`this.#port !== null`).
    pub fn is_open(&self) -> bool {
        self.state().page.is_some()
    }

    /// `start()`: opens the page once; concurrent calls wait for the same start.
    pub async fn start(&self) -> RtcResult<()> {
        let stopping = self.state().stopping.clone();
        if let Some(stopping) = stopping {
            stopping.await?;
        }
        let ready = {
            let mut state = self.state();
            match &state.ready {
                Some((_, ready)) => ready.clone(),
                None => {
                    let generation = self.next();
                    let bridge = self.clone();
                    let task = tokio::spawn(async move { bridge.load(generation).await });
                    state.scope.push(task.abort_handle());
                    let observer = self.clone();
                    let ready = async move {
                        let result = match task.await {
                            Ok(result) => result,
                            Err(_) => Err(RtcError::text("error.remote.bridgeStopped")),
                        };
                        if result.is_err() {
                            let current = observer.state().ready.as_ref().is_some_and(|(id, _)| *id == generation);
                            if current {
                                observer.reset(&texts::text("error.remote.bridgeStartFailed"));
                                observer.state().ready = None;
                            }
                        }
                        result
                    }
                    .boxed()
                    .shared();
                    state.ready = Some((generation, ready.clone()));
                    // The start's observer runs when this caller goes away too (a fiber observer).
                    let runner = ready.clone();
                    tokio::spawn(async move {
                        let _ = runner.await;
                    });
                    ready
                }
            }
        };
        ready.await
    }

    /// `connect(input)`.
    pub async fn connect(&self, input: ConnectInput) -> RtcResult<()> {
        self.start().await?;
        {
            let mut state = self.state();
            if !state.peers.contains(&input.peer_id) {
                state.peers.push(input.peer_id.clone());
            }
        }
        let lan_address = lan_address();
        self.command(Command::Connect { input, ice_transport_policy: self.0.ice_transport_policy, lan_address }).await
    }

    pub fn home_network(&self, peer_id: &str) -> bool {
        self.state().home.contains(peer_id)
    }

    pub fn link_path(&self, peer_id: &str) -> Option<LinkPath> {
        self.state().links.get(peer_id).copied()
    }

    /// `setPrivateNetwork(peerId, privateNetwork)`: only while the page is open.
    pub async fn set_private_network(&self, peer_id: &str, private_network: bool) -> RtcResult<()> {
        if !self.is_open() {
            return Ok(());
        }
        self.command(Command::SetPrivateNetwork { peer_id: peer_id.into(), private_network }).await
    }

    /// `prepareSignal(peerId, signalUrl)`.
    pub async fn prepare_signal(&self, peer_id: &str, signal_url: &str) -> RtcResult<()> {
        self.start().await?;
        self.command(Command::PrepareSignal { peer_id: peer_id.into(), signal_url: signal_url.into() }).await
    }

    /// `disconnect(peerId)`.
    pub async fn disconnect(&self, peer_id: &str) -> RtcResult<()> {
        let open = {
            let mut state = self.state();
            state.peers.retain(|peer| peer != peer_id);
            state.home.remove(peer_id);
            state.links.remove(peer_id);
            state.page.is_some()
        };
        if !open {
            return Ok(());
        }
        self.log_drop(peer_id, "this-side", None);
        self.command(Command::Disconnect { peer_id: peer_id.into() }).await
    }

    /// `disconnectPeer(peerId)`.
    pub async fn disconnect_peer(&self, peer_id: &str) -> RtcResult<()> {
        if !self.is_open() {
            return Ok(());
        }
        self.command(Command::DisconnectPeer { peer_id: peer_id.into() }).await
    }

    pub async fn release_peer(&self, peer_id: &str, path_id: &str) -> RtcResult<()> {
        if !self.is_open() {
            return Ok(());
        }
        self.command(Command::ReleasePeer { peer_id: peer_id.into(), path_id: path_id.into() }).await
    }

    pub async fn close_connection(&self, peer_id: &str, connection: &str) -> RtcResult<()> {
        if !self.is_open() {
            return Ok(());
        }
        self.command(Command::CloseConnection { peer_id: peer_id.into(), connection: connection.into() }).await
    }

    /// `send(peerId, channel, data)`.
    pub async fn send(&self, peer_id: &str, channel: Channel, data: Payload) -> RtcResult<()> {
        self.start().await?;
        self.command(Command::Send { peer_id: peer_id.into(), connection: None, channel, data }).await
    }

    pub async fn send_on(&self, peer_id: &str, connection: String, channel: Channel, data: Payload) -> RtcResult<()> {
        self.start().await?;
        self.command(Command::Send { peer_id: peer_id.into(), connection: Some(connection), channel, data }).await
    }

    /// `openEgress(peerId)`.
    pub async fn open_egress(&self, peer_id: &str) -> RtcResult<()> {
        self.command(Command::OpenEgress { peer_id: peer_id.into() }).await
    }

    /// `closeEgress(peerId)`: only while the page is open.
    pub async fn close_egress(&self, peer_id: &str) -> RtcResult<()> {
        if !self.is_open() {
            return Ok(());
        }
        self.command(Command::CloseEgress { peer_id: peer_id.into() }).await
    }

    /// `sendEgress(peerId, data)`.
    pub async fn send_egress(&self, peer_id: &str, data: Payload) -> RtcResult<()> {
        self.command(Command::SendEgress { peer_id: peer_id.into(), data }).await
    }

    /// `restartIce(peerId)`.
    pub async fn restart_ice(&self, peer_id: &str) -> RtcResult<()> {
        self.command(Command::RestartIce { peer_id: peer_id.into() }).await
    }

    /// Opens the Signal sockets again after a sleep or in a new network. A page that says nothing then is stopped soon,
    /// not only after the checks of [`Self::watch`]: until its new start this computer is offline for the others. After
    /// a sleep the old messages of a silent page still come in, so only what it says to the second command counts.
    pub async fn renew_signals(&self) -> RtcResult<()> {
        let Some(generation) = self.state().page.as_ref().map(|page| page.generation) else { return Ok(()) };
        if let Ok(answer) = tokio::time::timeout(RENEW_TIMEOUT, self.command(Command::RenewSignals)).await {
            return answer;
        }
        let heard = self.0.heard.load(Ordering::Relaxed);
        if let Ok(answer) = tokio::time::timeout(RENEW_TIMEOUT, self.command(Command::Ping)).await {
            return answer;
        }
        let silent = self.0.heard.load(Ordering::Relaxed) == heard;
        if silent && self.port(generation).is_some_and(|port| port.force_stop()) {
            tracing::warn!(
                target: LOG,
                "The Team WebRTC bridge says nothing after a sleep. It stops, and the next connection starts it again."
            );
        }
        let command = Command::RenewSignals.kind();
        Err(RtcError::plain(texts::text_with("error.remote.bridgeCommandTimeout", &[("command", command)])))
    }

    /// `getIceServers(peerId)`.
    pub fn ice_servers(&self, peer_id: &str) -> Vec<IceServer> {
        self.state().ice_servers.get(peer_id).cloned().unwrap_or_default()
    }

    /// `stop()`: closes every peer (`close`), stops the start and the liveness check, and resets. Concurrent calls
    /// wait for the same stop; the stop itself is not cancelled when the caller goes away.
    pub async fn stop(&self) -> RtcResult<()> {
        let stopping = {
            let mut state = self.state();
            match &state.stopping {
                Some(stopping) => stopping.clone(),
                None => {
                    let bridge = self.clone();
                    let task = tokio::spawn(async move {
                        if bridge.is_open() {
                            let _ = bridge.command(Command::Close).await;
                        }
                        let scope = {
                            let mut state = bridge.state();
                            state.ready = None;
                            std::mem::take(&mut state.scope)
                        };
                        for task in scope {
                            task.abort();
                        }
                        bridge.log_all_drops("this-side");
                        bridge.reset(&texts::text("error.remote.bridgeStopped"));
                    });
                    let clear = self.clone();
                    let stopping = async move {
                        let result = task.await.map_err(|_| RtcError::text("error.remote.bridgeStopped"));
                        clear.state().stopping = None;
                        result
                    }
                    .boxed()
                    .shared();
                    state.stopping = Some(stopping.clone());
                    stopping
                }
            }
        };
        // The stop goes on when this caller goes away: the shared future runs on its own task.
        let runner = stopping.clone();
        tokio::spawn(async move {
            let _ = runner.await;
        });
        stopping.await
    }

    /// `#reset(message)`.
    fn reset(&self, message: &str) {
        let (page, lost, pending) = {
            let mut state = self.state();
            state.ice_servers.clear();
            state.peers.clear();
            state.ready_signal = None;
            (state.page.take(), state.lost.take(), std::mem::take(&mut state.pending))
        };
        if let Some(page) = page {
            page.port.close();
        }
        if let Some(lost) = lost {
            lost.close();
        }
        for (_, pending) in pending {
            let _ = pending.send(Err(RtcError::plain(message)));
        }
    }

    /// `#start()`: opens the page, reads its messages, waits for `bridge-ready`, then starts the liveness check.
    async fn load(&self, generation: u64) -> RtcResult<()> {
        let (inbox, mut events) = PageInbox::channel();
        let (ready_sender, ready_receiver) = oneshot::channel();
        self.state().ready_signal = Some((generation, ready_sender));
        let port = self.0.host.open(inbox).await.map_err(RtcError::plain)?;
        let lost = {
            let mut state = self.state();
            if state.ready.as_ref().is_none_or(|(id, _)| *id != generation) {
                // Stopped while the page opened.
                drop(state);
                port.close();
                return Err(RtcError::text("error.remote.bridgeStopped"));
            }
            state.page = Some(OpenPage { generation, port: port.clone() });
            state.lost.take()
        };
        if let Some(lost) = lost {
            lost.close();
        }
        let reader = self.clone();
        tokio::spawn(async move {
            while let Some(event) = events.recv().await {
                match event {
                    PageEvent::Message(message) => reader.receive(generation, &message),
                    PageEvent::Lost(reason) => reader.lost(generation, &reason),
                }
                if !reader.current(generation) {
                    return;
                }
            }
            reader.lost(generation, "port closed");
        });
        match tokio::time::timeout(READY_TIMEOUT, ready_receiver).await {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(error))) => return Err(error),
            Ok(Err(_)) => return Err(RtcError::text("error.remote.bridgeStopped")),
            Err(_) => return Err(RtcError::text("error.remote.bridgeDidNotStart")),
        }
        let watcher = self.clone();
        let task = tokio::spawn(async move { watcher.watch(generation).await });
        self.state().scope.push(task.abort_handle());
        Ok(())
    }

    fn current(&self, generation: u64) -> bool {
        self.port(generation).is_some()
    }

    fn port(&self, generation: u64) -> Option<Arc<dyn PagePort>> {
        self.state().page.as_ref().filter(|page| page.generation == generation).map(|page| page.port.clone())
    }

    /// The port's `message` listener: `bridgeMessageSchema.parse`, `#handleMessage`, then `bridge-ready`.
    fn receive(&self, generation: u64, message: &PageMessage) {
        if !self.current(generation) {
            return;
        }
        self.0.heard.fetch_add(1, Ordering::Relaxed);
        let decoded = match decode_bridge_message(message) {
            Ok(decoded) => decoded,
            Err(field) => {
                tracing::warn!(target: LOG, "The Team WebRTC bridge dropped a page message with a bad {field} field.");
                return;
            }
        };
        self.handle_message(&decoded);
        if decoded.kind.as_deref() == Some("bridge-ready") {
            let signal = self.state().ready_signal.take();
            match signal {
                Some((id, signal)) if id == generation => {
                    let _ = signal.send(Ok(()));
                }
                Some(other) => self.state().ready_signal = Some(other),
                None => {}
            }
        }
    }

    /// `lost(reason)`: the page closed its port or its process went away.
    fn lost(&self, generation: u64, reason: &str) {
        let (peers, signal, stopping, page) = {
            let mut state = self.state();
            if state.page.as_ref().is_none_or(|page| page.generation != generation) {
                return;
            }
            tracing::warn!(
                target: LOG,
                "The Team WebRTC bridge stopped ({reason}). The next connection starts it again."
            );
            let peers = state.peers.clone();
            state.ready = None;
            let page = state.page.take();
            let signal = state.ready_signal.take();
            (peers, signal, state.stopping.is_some(), page)
        };
        // `#reset` without the page (`#window = null`), then the lost page is kept and closed at the next start.
        self.reset(&texts::text("error.remote.bridgeStopped"));
        self.state().lost = page.map(|page| page.port);
        if let Some((_, signal)) = signal {
            let _ = signal.send(Err(RtcError::text("error.remote.bridgeStopped")));
        }
        self.log_all_drops("page-lost");
        if !stopping {
            for peer_id in peers {
                self.emit(BridgeEvent::Disconnected { peer_id });
            }
        }
    }

    /// `#watch(window, port)`. A page on a busy computer can answer after the command timeout. To stop it cuts every
    /// connection, so a late answer or any other message since the last check counts as an answer (not in TS).
    async fn watch(&self, generation: u64) {
        let mut silent = 0;
        let mut deaf = 0;
        let mut heard = self.0.heard.load(Ordering::Relaxed);
        let mut answers = self.0.answers.load(Ordering::Relaxed);
        while self.current(generation) {
            tokio::time::sleep(LIVENESS_INTERVAL).await;
            if !self.current(generation) {
                return;
            }
            let _ = self.command(Command::Ping).await;
            if !self.current(generation) {
                return;
            }
            let count = self.0.heard.load(Ordering::Relaxed);
            silent = if std::mem::replace(&mut heard, count) == count { silent + 1 } else { 0 };
            let count = self.0.answers.load(Ordering::Relaxed);
            deaf = if std::mem::replace(&mut answers, count) == count { deaf + 1 } else { 0 };
            if silent < LIVENESS_MISSES && deaf < LIVENESS_DEAF_CHECKS {
                continue;
            }
            let Some(port) = self.port(generation) else { return };
            if port.force_stop() {
                tracing::warn!(
                    target: LOG,
                    "The Team WebRTC bridge did not answer {deaf} checks. It stops, and the next connection starts it again."
                );
                return;
            }
            if silent == LIVENESS_MISSES {
                tracing::warn!(
                    target: LOG,
                    "The Team WebRTC bridge does not answer. It shares its process with another window, so it stays."
                );
            }
        }
    }

    /// `#command(command)`.
    async fn command(&self, command: Command) -> RtcResult<()> {
        self.post(command)?.await
    }

    /// The first part of `#command`: posts the command now (in call order) and gives the wait for its answer. The
    /// pending entry goes away when the wait ends or is dropped.
    fn post(&self, command: Command) -> RtcResult<BoxFuture<'static, RtcResult<()>>> {
        let command_id = uuid::Uuid::new_v4().to_string();
        let (sender, receiver) = oneshot::channel();
        let port = {
            let mut state = self.state();
            let Some(page) = &state.page else {
                return Err(RtcError::text("error.remote.bridgeNotReady"));
            };
            let port = page.port.clone();
            state.pending.insert(command_id.clone(), sender);
            port
        };
        let guard = PendingGuard { bridge: self.clone(), command_id: command_id.clone() };
        if let Err(error) = port.post(command.to_message(&command_id)) {
            drop(guard);
            return Err(RtcError::plain(error));
        }
        let limit = match command {
            Command::Send { .. } | Command::SendEgress { .. } => SEND_COMMAND_TIMEOUT,
            _ => COMMAND_TIMEOUT,
        };
        let kind = command.kind();
        Ok(async move {
            let result = match tokio::time::timeout(limit, receiver).await {
                Ok(Ok(result)) => result,
                Ok(Err(_)) => Err(RtcError::text("error.remote.bridgeStopped")),
                Err(_) => {
                    Err(RtcError::plain(texts::text_with("error.remote.bridgeCommandTimeout", &[("command", kind)])))
                }
            };
            drop(guard);
            result
        }
        .boxed())
    }

    /// `send(peerId, channel, data)` that posts at once when the page is open, so sends that are started one after
    /// another reach the page in that order (TS posts in the first step of the command). Without an open page it is
    /// `send` (which starts the page).
    pub fn send_ordered(&self, peer_id: &str, channel: Channel, data: Payload) -> BoxFuture<'static, RtcResult<()>> {
        self.send_in_order(Command::Send { peer_id: peer_id.into(), connection: None, channel, data })
    }

    pub fn send_ordered_on(
        &self,
        peer_id: &str,
        connection: String,
        channel: Channel,
        data: Payload,
    ) -> BoxFuture<'static, RtcResult<()>> {
        self.send_in_order(Command::Send { peer_id: peer_id.into(), connection: Some(connection), channel, data })
    }

    fn send_in_order(&self, command: Command) -> BoxFuture<'static, RtcResult<()>> {
        let started = {
            let state = self.state();
            state.page.is_some() && matches!(state.ready.as_ref().and_then(|(_, ready)| ready.peek()), Some(Ok(())))
        };
        if started {
            return match self.post(command) {
                Ok(wait) => wait,
                Err(error) => async move { Err(error) }.boxed(),
            };
        }
        let bridge = self.clone();
        async move {
            bridge.start().await?;
            bridge.command(command).await
        }
        .boxed()
    }

    /// `#handleMessage(message)`.
    fn handle_message(&self, message: &BridgeMessage) {
        let kind = message.kind.as_deref();
        if matches!(kind, Some("command-complete" | "command-error"))
            && let Some(command_id) = message.command_id.as_deref().filter(|id| !id.is_empty())
        {
            self.0.answers.fetch_add(1, Ordering::Relaxed);
            let Some(pending) = self.state().pending.remove(command_id) else { return };
            let result = if kind == Some("command-complete") {
                Ok(())
            } else {
                Err(RtcError::plain(
                    message.message.clone().unwrap_or_else(|| texts::text("error.remote.bridgeCommandFailed")),
                ))
            };
            let _ = pending.send(result);
            return;
        }
        let Some(peer_id) = message.peer_id.clone().filter(|peer| !peer.is_empty()) else { return };
        let filled = |value: &Option<String>| value.clone().filter(|text| !text.is_empty());
        let event = match kind {
            Some("incoming-peer") => {
                let (Some(host_id), Some(connection_id), Some(session_id), Some(user_id), Some(membership_id)) = (
                    filled(&message.host_id),
                    filled(&message.connection_id),
                    filled(&message.session_id),
                    filled(&message.user_id),
                    filled(&message.membership_id),
                ) else {
                    return;
                };
                let (Some(role), Some(session_expires_at)) = (message.role, message.session_expires_at) else {
                    return;
                };
                self.drops().incoming(&peer_id, &session_id);
                BridgeEvent::Incoming {
                    peer_id,
                    connection: IncomingConnection {
                        host_id,
                        connection_id,
                        session_id,
                        user_id,
                        membership_id,
                        role,
                        session_expires_at,
                    },
                }
            }
            Some("account-profile-changed") => BridgeEvent::AccountProfileChanged { peer_id },
            Some("account-servers-changed") => BridgeEvent::AccountServersChanged { peer_id },
            Some("signal-ready") => BridgeEvent::SignalReady { peer_id },
            Some("signal-open") => BridgeEvent::SignalOpen { peer_id },
            Some("host-waiting") => BridgeEvent::HostWaiting { peer_id },
            Some("peer-answered") => BridgeEvent::Answered { peer_id },
            Some("path-blocked") => BridgeEvent::PathBlocked { peer_id },
            Some("signal-held") => match message.retry_in_ms {
                Some(retry_in_ms) => BridgeEvent::SignalHeld { peer_id, retry_in_ms },
                None => return,
            },
            Some("signal-closed") => match filled(&message.code) {
                Some(code) => BridgeEvent::SignalClosed { peer_id, code, terminal: message.terminal == Some(true) },
                None => return,
            },
            Some("peer-connected") => match (&message.local_fingerprint, &message.remote_fingerprint) {
                (Some(local), Some(remote)) => {
                    let line = self.drops().connected(&peer_id, drops::now_ms());
                    if let Some(line) = line {
                        tracing::info!(target: LOG, peer = %peer_id, "WebRTC {line}");
                    }
                    BridgeEvent::Connected {
                        peer_id,
                        binding: Some(crate::messages::Binding {
                            local_fingerprint: local.clone(),
                            remote_fingerprint: remote.clone(),
                        }),
                    }
                }
                _ => return,
            },
            Some("peer-disconnected") => {
                self.log_drop(&peer_id, message.reason.as_deref().unwrap_or_default(), message.stalled_ms);
                BridgeEvent::Disconnected { peer_id }
            }
            Some("peer-heard") => BridgeEvent::Heard { peer_id },
            Some("peer-input-lane") => {
                self.drops().has_input_lane(&peer_id);
                return;
            }
            Some("peer-path-lost") => {
                self.drops().path_lost(&peer_id, drops::now_ms());
                BridgeEvent::PathLost { peer_id }
            }
            Some("peer-path-restored") => {
                self.drops().path_restored(&peer_id);
                BridgeEvent::PathRestored { peer_id }
            }
            Some("peer-connection-closed") => {
                {
                    let mut state = self.state();
                    state.home.remove(&peer_id);
                    state.links.remove(&peer_id);
                }
                self.log_drop(&peer_id, message.reason.as_deref().unwrap_or("connection-closed"), message.stalled_ms);
                BridgeEvent::ConnectionClosed { peer_id }
            }
            Some("web-path-offer") => {
                let (Some(connection_id), Some(path_id), Some(token), Some(expires_in_ms)) = (
                    filled(&message.connection_id),
                    filled(&message.path_id),
                    filled(&message.token),
                    message.expires_in_ms,
                ) else {
                    return;
                };
                let expires_in = Duration::from_millis(expires_in_ms as u64);
                BridgeEvent::WebPathOffer { peer_id, offer: WebPathOffer { connection_id, path_id, token, expires_in } }
            }
            Some("ice-path") => match message.path {
                Some(path) => {
                    let home = message.home == Some(true);
                    if home {
                        self.state().home.insert(peer_id.clone());
                    } else {
                        self.state().home.remove(&peer_id);
                    }
                    let link = LinkPath::of(path, message.tailscale == Some(true));
                    self.state().links.insert(peer_id.clone(), link);
                    let route = known_ice_candidate_route(message.route.as_deref());
                    let line = self.drops().path(&peer_id, path == PathKind::Relay, route);
                    tracing::info!(
                        target: LOG,
                        peer = %peer_id,
                        "WebRTC {line}: {route}{}.{}{}",
                        if home { ", home network" } else { "" },
                        drops::interrupted(message.interrupted_ms),
                        drops::stalled(message.stalled_ms)
                    );
                    BridgeEvent::Path { peer_id, path }
                }
                None => return,
            },
            Some("ice-candidate-error") => {
                if let Some(error_code) = message.error_code {
                    let side = message.side.map_or("unknown", |side| side.as_str());
                    let error = message.error_text.as_deref().unwrap_or_default();
                    let detail = ice_server_error_detail(
                        message.url.as_deref().unwrap_or_default(),
                        error_code as f64,
                        error,
                    );
                    if is_other_adapter_error(error) {
                        tracing::debug!(target: LOG, "WebRTC {side} connection does not use {detail}");
                    } else {
                        tracing::warn!(target: LOG, "WebRTC {side} connection cannot use {detail}");
                    }
                }
                return;
            }
            Some("ice-servers") => match &message.ice_servers {
                Some(servers) => {
                    self.state().ice_servers.insert(peer_id.clone(), servers.clone());
                    BridgeEvent::IceServers { peer_id, servers: servers.clone() }
                }
                None => return,
            },
            Some("data") => match (message.channel, &message.data) {
                (Some(channel), Some(data)) => BridgeEvent::Data { peer_id, channel, data: data.clone() },
                _ => return,
            },
            Some("egress-open") => BridgeEvent::EgressOpen { peer_id },
            Some("egress-closed") => BridgeEvent::EgressClosed { peer_id },
            Some("egress-data") => match &message.data {
                Some(data) => BridgeEvent::EgressData { peer_id, data: data.clone() },
                None => return,
            },
            Some("peer-error") => BridgeEvent::Error {
                peer_id,
                code: message.code.clone().unwrap_or_else(|| "webrtc_error".into()),
                message: message.message.clone().unwrap_or_else(|| texts::text("error.remote.webRtcFailed")),
                terminal: message.terminal == Some(true),
            },
            _ => return,
        };
        self.emit(event);
    }
}

/// Removes a command's pending entry when the command ends or its caller goes away (`acquireUseRelease`).
struct PendingGuard {
    bridge: Bridge,
    command_id: String,
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        self.bridge.state().pending.remove(&self.command_id);
    }
}

/// A page message as the recorder writes it, for the parity tests: the fields and the binary `data` as bytes.
pub fn message_value(message: &PageMessage) -> Value {
    let mut fields = message.fields.clone();
    if let Some(binary) = &message.binary {
        fields.insert("data".into(), serde_json::json!({ "bytes": binary }));
    }
    Value::Object(fields)
}

/// The page side of a test: a [`PageHost`] whose page the test drives.
pub mod fake {
    use super::*;

    /// What the test sees of the page.
    pub struct FakePage {
        /// The bridge's commands, in order.
        pub commands: mpsc::UnboundedReceiver<PageMessage>,
        /// The page's messages to the bridge.
        pub inbox: PageInbox,
        pub closed: Arc<std::sync::atomic::AtomicBool>,
    }

    struct Port {
        commands: mpsc::UnboundedSender<PageMessage>,
        closed: Arc<std::sync::atomic::AtomicBool>,
        inbox: PageInbox,
        stoppable: bool,
    }

    impl PagePort for Port {
        fn post(&self, message: PageMessage) -> Result<(), String> {
            self.commands.send(message).map_err(|_| "The page is closed.".to_string())
        }

        fn close(&self) {
            self.closed.store(true, Ordering::SeqCst);
        }

        fn force_stop(&self) -> bool {
            if self.stoppable {
                self.inbox.lost("crashed");
            }
            self.stoppable
        }
    }

    /// A page host that gives every opened page to the test.
    pub struct FakeHost {
        pages: mpsc::UnboundedSender<FakePage>,
        /// `false`: the page shares its process, so `force_stop` keeps it.
        pub stoppable: bool,
    }

    impl FakeHost {
        pub fn new(stoppable: bool) -> (Arc<Self>, mpsc::UnboundedReceiver<FakePage>) {
            let (pages, receiver) = mpsc::unbounded_channel();
            (Arc::new(Self { pages, stoppable }), receiver)
        }
    }

    impl PageHost for FakeHost {
        fn open(&self, inbox: PageInbox) -> crate::page::BoxFuture<'_, Result<Arc<dyn PagePort>, String>> {
            Box::pin(async move {
                let (commands, receiver) = mpsc::unbounded_channel();
                let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
                let port = Port { commands, closed: closed.clone(), inbox: inbox.clone(), stoppable: self.stoppable };
                let _ = self.pages.send(FakePage { commands: receiver, inbox, closed });
                Ok(Arc::new(port) as Arc<dyn PagePort>)
            })
        }
    }

    /// Posts page messages of a [`FakePage`].
    #[derive(Clone)]
    pub struct FakePoster(PageInbox);

    impl FakePoster {
        /// Posts a page message built from JSON (and binary `data`).
        pub fn post(&self, fields: Value, binary: Option<Vec<u8>>) {
            let fields = match fields {
                Value::Object(map) => map,
                _ => serde_json::Map::new(),
            };
            self.0.message(PageMessage { fields, binary });
        }
    }

    impl FakePage {
        /// Posts a page message built from JSON (and binary `data`).
        pub fn post(&self, fields: Value, binary: Option<Vec<u8>>) {
            let fields = match fields {
                Value::Object(map) => map,
                _ => serde_json::Map::new(),
            };
            self.inbox.message(PageMessage { fields, binary });
        }

        /// A handle that posts page messages while another task waits for commands.
        pub fn poster(&self) -> FakePoster {
            FakePoster(self.inbox.clone())
        }

        /// `bridge-ready`.
        pub fn ready(&self) {
            self.post(serde_json::json!({ "type": "bridge-ready" }), None);
        }

        /// Answers the next command with `command-complete` and returns it.
        pub async fn complete_next(&mut self) -> PageMessage {
            let command = self.commands.recv().await.expect("a command");
            let command_id = command.fields.get("commandId").cloned().unwrap_or(Value::Null);
            self.post(serde_json::json!({ "type": "command-complete", "commandId": command_id }), None);
            command
        }
    }
}

fn lan_address() -> Option<String> {
    let socket = std::net::UdpSocket::bind(("0.0.0.0", 0)).ok()?;
    socket.connect(("1.1.1.1", 53)).ok()?;
    match socket.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(address) if address.is_private() => Some(address.to_string()),
        _ => None,
    }
}
