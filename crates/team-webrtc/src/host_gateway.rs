//! `TeamWebRtcHostGateway` (`src/main/team-webrtc-host-gateway.ts`): the host's Signal connection and one
//! [`HostPeer`] per remote client.
//!
//! - `start` connects the host to its Signal service and waits 30 s for `signalReady`.
//! - A Signal socket that closes and does not come back in 20 s (doubled each time, at most 10 min) asks the account
//!   service for a new Signal home (`renewSignal`), when the ticket names a home. After 3 min the app is told
//!   (`onSignalLost`).
//! - `authentication_required` and `session_revoked` errors renew the ticket at once.
//! - Every 15 min the host checks whether its preferred home answers again and moves back.
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use base64::Engine;
use base64::engine::DecodePaddingMode;
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig};
use futures_util::FutureExt;
use futures_util::future::{BoxFuture, Shared};
use indexmap::IndexMap;
use serde_json::Value;
use tokio::sync::{Notify, oneshot};
use tokio::task::AbortHandle;

use crate::bridge::{Bridge, ListenerId};
use crate::error::{RtcError, RtcResult};
use crate::host_peer::{HostPeer, HostPeerConfig};
use crate::messages::{BridgeEvent, ConnectInput, IncomingConnection, PeerSide};
use crate::texts;
use crate::web_path::{self, WebPathOffer};

const LOG: &str = "team-webrtc-host";
const SIGNAL_MOVE_AFTER_MS: u64 = 20_000;
const SIGNAL_MOVE_LIMIT_MS: u64 = 10 * 60_000;
const SIGNAL_LOST_REPORT_AFTER_MS: u64 = 3 * 60_000;
const SIGNAL_HOME_RETURN_CHECK_MS: u64 = 15 * 60_000;
const SIGNAL_HOME_FOLLOW_DELAY_MS: u64 = 1_000;
const SIGNAL_READY_TIMEOUT: Duration = Duration::from_secs(30);
/// `SIGNAL_NO_READY_CLOSE_CODE` (`signal-protocol/messages.ts`).
pub const SIGNAL_NO_READY_CLOSE_CODE: &str = "no-ready";

/// The message of a start that `stop` ended (an interrupted fiber in TS).
const INTERRUPTED: &str = "The host Signal connection was stopped.";

/// `ticketSignalHome(ticket)`: the `signal` claim of the ticket, read without a check of the signature (as `atob`
/// and `JSON.parse` read it).
pub fn ticket_signal_home(ticket: &str) -> Option<String> {
    let payload = ticket.split('.').nth(1).filter(|payload| !payload.is_empty())?;
    let base64 = payload.replace('-', "+").replace('_', "/");
    let units = crate::js::utf16_len(&base64);
    let padded = format!("{base64}{}", "=".repeat((4 - units % 4) % 4));
    let bytes = atob(&padded)?;
    // `atob` gives one character per byte (Latin-1).
    let text: String = bytes.iter().map(|byte| char::from(*byte)).collect();
    let claims: Value = serde_json::from_str(&text).ok()?;
    claims.as_object()?.get("signal")?.as_str().map(str::to_string)
}

/// `ticketNamesSignalHome(ticket)`.
pub fn ticket_names_signal_home(ticket: &str) -> bool {
    ticket_signal_home(ticket).is_some()
}

/// The forgiving-base64 decode of `atob` (`None` where it throws).
fn atob(text: &str) -> Option<Vec<u8>> {
    let mut data: String = text.chars().filter(|c| !matches!(c, '\t' | '\n' | '\u{c}' | '\r' | ' ')).collect();
    if data.len() % 4 == 0 {
        if data.ends_with("==") {
            data.truncate(data.len() - 2);
        } else if data.ends_with('=') {
            data.truncate(data.len() - 1);
        }
    }
    if data.len() % 4 == 1 || !data.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/') {
        return None;
    }
    let engine = GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        GeneralPurposeConfig::new()
            .with_decode_padding_mode(DecodePaddingMode::RequireNone)
            .with_decode_allow_trailing_bits(true),
    );
    engine.decode(data.as_bytes()).ok()
}

/// `start(input)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartInput {
    pub host_id: String,
    pub signal_url: String,
    pub ticket: String,
    pub local_api_port: u16,
}

type SharedResult = Shared<BoxFuture<'static, RtcResult<()>>>;

/// A task the gateway can interrupt and wait for (a fiber in TS).
#[derive(Clone)]
struct Task {
    id: u64,
    abort: AbortHandle,
    done: SharedResult,
}

/// A set of running tasks that can be waited for (`Fiber.awaitAll` over a set).
#[derive(Default)]
struct Tasks {
    count: AtomicUsize,
    idle: Notify,
}

impl Tasks {
    fn enter(self: &Arc<Self>) -> TaskGuard {
        self.count.fetch_add(1, Ordering::SeqCst);
        TaskGuard(self.clone())
    }

    async fn wait(&self) {
        loop {
            let idle = self.idle.notified();
            tokio::pin!(idle);
            idle.as_mut().enable();
            if self.count.load(Ordering::SeqCst) == 0 {
                return;
            }
            idle.await;
        }
    }
}

struct TaskGuard(Arc<Tasks>);

impl Drop for TaskGuard {
    fn drop(&mut self) {
        if self.0.count.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.0.idle.notify_waiters();
        }
    }
}

#[derive(Default)]
struct State {
    host_id: Option<String>,
    last_signal_end: Option<String>,
    local_api_port: Option<u16>,
    signal_url: Option<String>,
    signal_home: Option<String>,
    home_return_timer: Option<AbortHandle>,
    home_follow_timer: Option<AbortHandle>,
    move_timer: Option<AbortHandle>,
    lost_timer: Option<AbortHandle>,
    signal_lost_reported: bool,
    signal_ended: bool,
    signal_refused: bool,
    signal_homed: bool,
    signal_moves: u32,
    renewal_refused: bool,
    connecting: Option<Task>,
    signal_recovery: Option<Task>,
    stopping: Option<SharedResult>,
    disposal: Option<SharedResult>,
    peers: IndexMap<String, HostPeer>,
}

struct Inner {
    config: Arc<HostPeerConfig>,
    state: Mutex<State>,
    listener: Mutex<Option<ListenerId>>,
    operations: Arc<Tasks>,
    pending_connections: Arc<Tasks>,
    retiring: Arc<Tasks>,
    next_id: AtomicU64,
    serving: crate::Serving,
}

/// `TeamWebRtcHostGateway`. Cheap to clone.
#[derive(Clone)]
pub struct HostGateway(Arc<Inner>);

impl HostGateway {
    /// `new TeamWebRtcHostGateway(options)`.
    pub fn new(config: HostPeerConfig) -> Self {
        let gateway = Self(Arc::new(Inner {
            config: Arc::new(config),
            state: Mutex::new(State::default()),
            listener: Mutex::new(None),
            operations: Arc::default(),
            pending_connections: Arc::default(),
            retiring: Arc::default(),
            next_id: AtomicU64::new(1),
            serving: crate::Serving::default(),
        }));
        let weak = Arc::downgrade(&gateway.0);
        let listener = gateway.bridge().on(Arc::new(move |event: &BridgeEvent| {
            let Some(inner) = weak.upgrade() else { return };
            let gateway = HostGateway(inner);
            match event {
                BridgeEvent::Incoming { peer_id, connection } => gateway.on_incoming(peer_id, connection.clone()),
                BridgeEvent::Disconnected { peer_id } => gateway.on_disconnected(peer_id),
                BridgeEvent::Error { peer_id, code, terminal, .. } => gateway.on_error(peer_id, code, *terminal),
                BridgeEvent::SignalClosed { peer_id, code, terminal } => gateway.on_signal_closed(peer_id, code, *terminal),
                BridgeEvent::SignalReady { peer_id } => gateway.on_signal_ready(peer_id),
                BridgeEvent::Connected { peer_id, .. } => gateway.on_device_connected(peer_id),
                BridgeEvent::WebPathOffer { peer_id, offer } => gateway.on_web_path_offer(peer_id, offer.clone()),
                _ => {}
            }
        }));
        *gateway.0.listener.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(listener);
        gateway
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn bridge(&self) -> &Bridge {
        &self.0.config.bridge
    }

    fn hooks(&self) -> &Arc<dyn crate::hooks::HostHooks> {
        &self.0.config.hooks
    }

    fn weak(&self) -> Weak<Inner> {
        Arc::downgrade(&self.0)
    }

    fn next_id(&self) -> u64 {
        self.0.next_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Runs `operation` as one of `#operations` (`runFork` and the set).
    fn operation(&self, operation: impl std::future::Future<Output = ()> + Send + 'static) {
        let guard = self.0.operations.enter();
        tokio::spawn(async move {
            let _guard = guard;
            operation.await;
        });
    }

    /// Starts `work` as a task that `stop` can interrupt, in the slot that `clear` names (the slot is set before the
    /// task can end, and the task empties it when it ends).
    fn task(
        &self,
        work: BoxFuture<'static, RtcResult<()>>,
        clear: fn(&mut State) -> &mut Option<Task>,
    ) -> Task {
        let id = self.next_id();
        let weak = self.weak();
        let mut state = self.state();
        let handle = tokio::spawn(async move {
            struct Clear(Weak<Inner>, u64, fn(&mut State) -> &mut Option<Task>);
            impl Drop for Clear {
                fn drop(&mut self) {
                    if let Some(inner) = self.0.upgrade() {
                        let mut state = inner.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                        let slot = (self.2)(&mut state);
                        if slot.as_ref().is_some_and(|task| task.id == self.1) {
                            *slot = None;
                        }
                    }
                }
            }
            let _clear = Clear(weak, id, clear);
            work.await
        });
        let abort = handle.abort_handle();
        let done = async move { handle.await.unwrap_or_else(|_| Err(RtcError::plain(INTERRUPTED))) }.boxed().shared();
        let task = Task { id, abort, done };
        *clear(&mut state) = Some(task.clone());
        task
    }

    /// `start({ hostId, signalUrl, ticket, localApiPort })`: connects the host to its Signal service.
    pub async fn start(&self, input: StartInput) -> RtcResult<()> {
        {
            let mut state = self.state();
            state.host_id = Some(input.host_id.clone());
            state.signal_lost_reported = false;
            state.last_signal_end = None;
            state.signal_refused = false;
            state.signal_url = Some(input.signal_url.clone());
            state.signal_ended = false;
            state.signal_homed = ticket_names_signal_home(&input.ticket);
            state.signal_home = ticket_signal_home(&input.ticket);
            state.signal_moves = 0;
            state.renewal_refused = false;
            state.local_api_port = Some(input.local_api_port);
        }
        // Until the stop, the host must stay reachable, also while the display sleeps.
        self.0.serving.set(true);
        self.start_signal_home_return_check();
        let gateway = self.clone();
        let work = async move { gateway.signal_connect(&input.host_id, &input.signal_url, &input.ticket).await }.boxed();
        let task = self.task(work, |state| &mut state.connecting);
        // A start that its caller drops stops the gateway (`onInterrupt`).
        struct Interrupted(Option<HostGateway>);
        impl Drop for Interrupted {
            fn drop(&mut self) {
                if let Some(gateway) = self.0.take() {
                    tokio::spawn(async move {
                        let _ = gateway.stop().await;
                    });
                }
            }
        }
        let mut interrupted = Interrupted(Some(self.clone()));
        let result = task.done.await;
        interrupted.0 = None;
        match result {
            Ok(()) => Ok(()),
            Err(error) => {
                self.stop().await?;
                Err(error)
            }
        }
    }

    /// `prepare()`: opens the bridge page before a start.
    pub async fn prepare(&self) -> RtcResult<()> {
        self.bridge().start().await
    }

    /// `stop()`: ends the Signal connection and every peer. Calls during a stop wait for it.
    pub async fn stop(&self) -> RtcResult<()> {
        let shared = {
            let mut state = self.state();
            match &state.stopping {
                Some(stopping) => stopping.clone(),
                None => {
                    let gateway = self.clone();
                    let (sender, receiver) = oneshot::channel();
                    let shared = async move { receiver.await.unwrap_or_else(|_| Err(RtcError::plain(INTERRUPTED))) }
                        .boxed()
                        .shared();
                    state.stopping = Some(shared.clone());
                    // Uninterruptible: the stop runs on its own task.
                    tokio::spawn(async move {
                        let result = gateway.run_stop().await;
                        gateway.state().stopping = None;
                        let _ = sender.send(result);
                    });
                    shared
                }
            }
        };
        shared.await
    }

    async fn run_stop(&self) -> RtcResult<()> {
        let (host_id, connecting, recovery) = {
            let mut state = self.state();
            let host_id = state.host_id.take();
            state.signal_lost_reported = false;
            state.local_api_port = None;
            state.signal_url = None;
            state.signal_home = None;
            state.signal_moves = 0;
            state.renewal_refused = false;
            for timer in [
                state.home_return_timer.take(),
                state.home_follow_timer.take(),
                state.move_timer.take(),
                state.lost_timer.take(),
            ]
            .into_iter()
            .flatten()
            {
                timer.abort();
            }
            (host_id, state.connecting.clone(), state.signal_recovery.clone())
        };
        if host_id.is_some() {
            self.0.serving.set(false);
        }
        for task in [connecting, recovery].into_iter().flatten() {
            task.abort.abort();
            let _ = task.done.await;
        }
        self.clear_peers().await;
        self.0.pending_connections.wait().await;
        if let Some(host_id) = host_id {
            self.bridge().disconnect(&host_id).await?;
        }
        Ok(())
    }

    /// `signalHome()`: the Signal home that the ticket names while the host runs.
    pub fn signal_home(&self) -> Option<String> {
        let state = self.state();
        state.host_id.as_ref().and(state.signal_home.clone())
    }

    /// `#followSignalHome()`.
    async fn follow_signal_home(&self) {
        let (host_id, signal_url_before) = {
            let state = self.state();
            let Some(host_id) = state.host_id.clone() else { return };
            if state.renewal_refused || !self.hooks().has_renew_signal() {
                return;
            }
            if state.connecting.is_some() || state.signal_recovery.is_some() {
                drop(state);
                self.schedule_signal_home_follow();
                return;
            }
            (host_id, state.signal_url.clone())
        };
        let gateway = self.clone();
        let work = async move {
            let Err(error) = gateway.recover_signal(&host_id, None, true).await else { return Ok(()) };
            if gateway.state().host_id.as_deref() != Some(&host_id) {
                return Ok(());
            }
            let refused = gateway.note_renewal_refused(&error);
            let (ended, url) = {
                let state = gateway.state();
                (state.signal_ended, state.signal_url.clone())
            };
            if ended {
                let reason = format!("home change {}", if refused { "refused" } else { "failed" });
                gateway.hooks().on_signal_recovery_failure(&error.message, &reason);
                return Ok(());
            }
            if url == signal_url_before {
                tracing::warn!(target: LOG, "Host Signal home change failed; the host keeps its Signal.");
                return Ok(());
            }
            tracing::warn!(target: LOG, "Host Signal home change failed; the host asks for another home.");
            gateway.schedule_signal_move();
            gateway.schedule_signal_lost_report();
            Ok(())
        }
        .boxed();
        let task = self.task(work, |state| &mut state.signal_recovery);
        let _ = task.done.await;
    }

    /// `scheduleSignalHomeFollow()`: follows a new Signal home of the account in 1 s.
    pub fn schedule_signal_home_follow(&self) {
        let mut state = self.state();
        if let Some(timer) = state.home_follow_timer.take() {
            timer.abort();
        }
        if state.host_id.is_none() {
            return;
        }
        let weak = self.weak();
        let timer = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(SIGNAL_HOME_FOLLOW_DELAY_MS)).await;
            let Some(inner) = weak.upgrade() else { return };
            let gateway = HostGateway(inner);
            gateway.state().home_follow_timer = None;
            let follower = gateway.clone();
            gateway.operation(async move { follower.follow_signal_home().await });
        });
        state.home_follow_timer = Some(timer.abort_handle());
    }

    /// `#startSignalHomeReturnCheck()`.
    fn start_signal_home_return_check(&self) {
        let mut state = self.state();
        if let Some(timer) = state.home_return_timer.take() {
            timer.abort();
        }
        if !self.hooks().has_preferred_signal_home() {
            return;
        }
        let weak = self.weak();
        let timer = tokio::spawn(async move {
            let period = Duration::from_millis(SIGNAL_HOME_RETURN_CHECK_MS);
            let mut interval = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
            loop {
                interval.tick().await;
                let Some(inner) = weak.upgrade() else { return };
                HostGateway(inner).check_signal_home_return();
            }
        });
        state.home_return_timer = Some(timer.abort_handle());
    }

    /// `#checkSignalHomeReturn()`.
    fn check_signal_home_return(&self) {
        let Some(preferred) = self.hooks().preferred_signal_home() else { return };
        {
            let state = self.state();
            if state.signal_home.as_ref() == Some(&preferred) || state.signal_ended || !state.signal_homed {
                return;
            }
        }
        let answers = self.hooks().signal_home_answers(preferred);
        let gateway = self.clone();
        self.operation(async move {
            if answers.await {
                gateway.follow_signal_home().await;
            }
        });
    }

    /// `applyNetworkRoute()`: tells the bridge whether the host uses only private network routes.
    pub async fn apply_network_route(&self) -> RtcResult<()> {
        let host_id = self.state().host_id.clone();
        let private_network = self.hooks().private_network();
        if private_network {
            let peers: Vec<HostPeer> = self.state().peers.values().cloned().collect();
            peers.iter().for_each(HostPeer::end_web_path);
        }
        match host_id {
            Some(host_id) => self.bridge().set_private_network(&host_id, private_network).await,
            None => Ok(()),
        }
    }

    /// `revokeSession(sessionId)`: ends the peer of this session.
    pub async fn revoke_session(&self, session_id: &str) {
        let peers: Vec<HostPeer> = self.state().peers.values().cloned().collect();
        futures_util::future::join_all(peers.iter().map(|peer| peer.revoke_session(session_id))).await;
    }

    /// `hasActiveTransfers()`.
    pub fn has_active_transfers(&self) -> bool {
        self.state().peers.values().any(HostPeer::has_active_transfers)
    }

    /// `dispose()`: stops and stops listening to the bridge.
    pub async fn dispose(&self) -> RtcResult<()> {
        let shared = {
            let mut state = self.state();
            match &state.disposal {
                Some(disposal) => disposal.clone(),
                None => {
                    let gateway = self.clone();
                    let (sender, receiver) = oneshot::channel();
                    let shared = async move { receiver.await.unwrap_or_else(|_| Err(RtcError::plain(INTERRUPTED))) }
                        .boxed()
                        .shared();
                    state.disposal = Some(shared.clone());
                    tokio::spawn(async move {
                        let result = gateway.stop().await;
                        if let Some(listener) =
                            gateway.0.listener.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take()
                        {
                            gateway.bridge().off(listener);
                        }
                        gateway.0.operations.wait().await;
                        gateway.0.pending_connections.wait().await;
                        let _ = sender.send(result);
                    });
                    shared
                }
            }
        };
        shared.await
    }

    /// `#retire(peer)`.
    fn retire(&self, peer: HostPeer) {
        let guard = self.0.retiring.enter();
        tokio::spawn(async move {
            let _guard = guard;
            peer.dispose().await;
        });
    }

    /// `#clearPeers()`.
    async fn clear_peers(&self) {
        let peers: Vec<HostPeer> = self.state().peers.drain(..).map(|(_, peer)| peer).collect();
        futures_util::future::join_all(peers.iter().map(HostPeer::dispose)).await;
        self.0.retiring.wait().await;
    }

    /// `#onIncoming(peerId, connection)`.
    fn on_incoming(&self, peer_id: &str, connection: IncomingConnection) {
        let peer = {
            let mut state = self.state();
            let Some(port) = state.local_api_port else { return };
            if state.host_id.as_ref() != Some(&connection.host_id) || state.host_id.as_deref() == Some(peer_id) {
                return;
            }
            match state.peers.get(peer_id) {
                Some(peer) => peer.clone(),
                None => {
                    let peer = HostPeer::new(self.0.config.clone(), peer_id, &connection.host_id, port);
                    state.peers.insert(peer_id.to_string(), peer.clone());
                    peer
                }
            }
        };
        self.operation(async move { peer.incoming(connection).await });
    }

    /// `#onDisconnected(peerId)`.
    fn on_device_connected(&self, peer_id: &str) {
        if self.state().peers.contains_key(peer_id) {
            self.hooks().link_failed(false);
        }
    }

    fn on_web_path_offer(&self, peer_id: &str, offer: WebPathOffer) {
        let (peer, address) = {
            let state = self.state();
            (state.peers.get(peer_id).cloned(), state.signal_url.as_deref().and_then(web_path::address))
        };
        match (peer, address) {
            (Some(peer), Some(address)) if !self.hooks().private_network() => peer.open_web_path(address, offer),
            _ => {
                let (bridge, peer_id) = (self.bridge().clone(), peer_id.to_string());
                tokio::spawn(async move {
                    let _ = bridge.release_peer(&peer_id, &offer.path_id).await;
                });
            }
        }
    }

    fn on_disconnected(&self, peer_id: &str) {
        let mut state = self.state();
        if state.host_id.as_deref() == Some(peer_id) {
            state.signal_ended = true;
            for timer in [state.move_timer.take(), state.lost_timer.take()].into_iter().flatten() {
                timer.abort();
            }
            let report = state.connecting.is_none() && state.signal_recovery.is_none();
            let reason = state.last_signal_end.clone().unwrap_or_else(|| "peer closed".into());
            let refused = state.signal_refused;
            drop(state);
            let gateway = self.clone();
            self.operation(async move { gateway.clear_peers().await });
            if report {
                self.hooks().on_signal_recovery_failure(&texts::text("error.remote.signalRecoveryFailed"), &reason);
                if !refused {
                    self.hooks().on_link_lost();
                }
            }
        } else if let Some(peer) = state.peers.shift_remove(peer_id) {
            drop(state);
            self.retire(peer);
        }
    }

    /// `#onSignalClosed(peerId, code, terminal)`.
    fn on_signal_closed(&self, peer_id: &str, code: &str, terminal: bool) {
        {
            let mut state = self.state();
            if state.host_id.as_deref() != Some(peer_id) {
                return;
            }
            state.last_signal_end = Some(format!("close {code}"));
            state.signal_refused = terminal;
        }
        if terminal {
            tracing::warn!(target: LOG, "Host Signal socket closed with code {code}; it does not connect again.");
            // Nothing is reachable now: the computer may sleep when idle (the next ready sets it again).
            self.0.serving.set(false);
            self.cancel_signal_move();
            self.cancel_signal_lost_report();
        } else {
            if code == SIGNAL_NO_READY_CLOSE_CODE {
                tracing::warn!(target: LOG, "Host Signal socket did not answer in time; it connects again.");
            } else {
                tracing::info!(target: LOG, "Host Signal socket closed with code {code}; it connects again.");
            }
            self.schedule_signal_move();
            self.schedule_signal_lost_report();
        }
    }

    /// `#onSignalReady(peerId)`.
    fn on_signal_ready(&self, peer_id: &str) {
        let report = {
            let mut state = self.state();
            if state.host_id.as_deref() != Some(peer_id) {
                return;
            }
            state.signal_moves = 0;
            for timer in [state.move_timer.take(), state.lost_timer.take()].into_iter().flatten() {
                timer.abort();
            }
            std::mem::take(&mut state.signal_lost_reported)
        };
        self.0.serving.set(true);
        if report {
            tracing::info!(target: LOG, "Host Signal socket is ready again.");
            self.hooks().on_signal_lost(false);
        }
    }

    /// `#scheduleSignalLostReport()`.
    fn schedule_signal_lost_report(&self) {
        let mut state = self.state();
        if state.lost_timer.is_some() || state.host_id.is_none() {
            return;
        }
        let weak = self.weak();
        let timer = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(SIGNAL_LOST_REPORT_AFTER_MS)).await;
            if let Some(inner) = weak.upgrade() {
                HostGateway(inner).report_signal_lost();
            }
        });
        state.lost_timer = Some(timer.abort_handle());
    }

    fn cancel_signal_lost_report(&self) {
        if let Some(timer) = self.state().lost_timer.take() {
            timer.abort();
        }
    }

    /// `#reportSignalLost()`.
    fn report_signal_lost(&self) {
        let last = {
            let mut state = self.state();
            state.lost_timer = None;
            if state.host_id.is_none() {
                return;
            }
            if state.connecting.is_some() || state.signal_recovery.is_some() {
                drop(state);
                self.schedule_signal_lost_report();
                return;
            }
            if state.signal_lost_reported {
                return;
            }
            state.signal_lost_reported = true;
            state.last_signal_end.clone().unwrap_or_else(|| "a close".into())
        };
        tracing::warn!(
            target: LOG,
            "Host Signal socket not ready {} minutes after {last}.",
            SIGNAL_LOST_REPORT_AFTER_MS / 60_000
        );
        self.hooks().on_signal_lost(true);
    }

    /// `#scheduleSignalMove()`.
    fn schedule_signal_move(&self) {
        let mut state = self.state();
        if state.move_timer.is_some()
            || state.host_id.is_none()
            || !state.signal_homed
            || state.renewal_refused
            || !self.hooks().has_renew_signal()
        {
            return;
        }
        let delay = signal_move_delay(state.signal_moves);
        let weak = self.weak();
        let timer = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(delay)).await;
            if let Some(inner) = weak.upgrade() {
                HostGateway(inner).move_signal();
            }
        });
        state.move_timer = Some(timer.abort_handle());
    }

    fn cancel_signal_move(&self) {
        if let Some(timer) = self.state().move_timer.take() {
            timer.abort();
        }
    }

    /// `#moveSignal()`.
    fn move_signal(&self) {
        let (host_id, failed, last) = {
            let mut state = self.state();
            state.move_timer = None;
            let Some(host_id) = state.host_id.clone() else { return };
            if state.connecting.is_some() || state.signal_recovery.is_some() {
                drop(state);
                self.schedule_signal_move();
                return;
            }
            state.signal_moves += 1;
            (host_id, state.signal_url.clone(), state.last_signal_end.clone())
        };
        tracing::warn!(
            target: LOG,
            "Host Signal socket is not ready after {}; it asks for a new home.",
            last.as_deref().unwrap_or("a close")
        );
        let gateway = self.clone();
        let work = async move {
            let Err(error) = gateway.recover_signal(&host_id, failed, false).await else { return Ok(()) };
            if gateway.state().host_id.as_deref() != Some(&host_id) {
                return Ok(());
            }
            let refused = gateway.note_renewal_refused(&error);
            let (ended, last, moves) = {
                let state = gateway.state();
                (state.signal_ended, state.last_signal_end.clone(), state.signal_moves)
            };
            if ended {
                let reason = format!(
                    "move {} after {}",
                    if refused { "refused" } else { "failed" },
                    last.as_deref().unwrap_or("a Signal close")
                );
                gateway.hooks().on_signal_recovery_failure(&error.message, &reason);
                return Ok(());
            }
            if refused {
                return Ok(());
            }
            tracing::warn!(
                target: LOG,
                "Host Signal move failed; the host tries again in {} s.",
                (signal_move_delay(moves) as f64 / 1000.0).round()
            );
            gateway.schedule_signal_move();
            Ok(())
        }
        .boxed();
        self.task(work, |state| &mut state.signal_recovery);
    }

    /// `#onError(peerId, code, message, terminal)`.
    fn on_error(&self, peer_id: &str, code: &str, terminal: bool) {
        if code == "webrtc_error" && self.state().host_id.as_deref() == Some(peer_id) {
            self.hooks().link_failed(true);
        }
        let recover = {
            let mut state = self.state();
            let host = state.host_id.as_deref() == Some(peer_id);
            if host && (terminal || code != "permission_denied") {
                state.last_signal_end = Some(format!("error {code}"));
                let next = if terminal { "the socket does not connect again" } else { "the socket stays" };
                tracing::warn!(target: LOG, "Host Signal error {code}; {next}.");
            }
            host && self.hooks().has_renew_signal()
                && state.signal_recovery.is_none()
                && !state.renewal_refused
                && matches!(code, "authentication_required" | "session_revoked")
        };
        if !recover {
            return;
        }
        let gateway = self.clone();
        let host_id = peer_id.to_string();
        let work = async move {
            let Err(error) = gateway.recover_signal(&host_id, None, false).await else { return Ok(()) };
            if gateway.state().host_id.as_deref() != Some(&host_id) {
                return Ok(());
            }
            gateway.note_renewal_refused(&error);
            let last = gateway.state().last_signal_end.clone();
            let reason = format!("recovery failed after {}", last.as_deref().unwrap_or("a Signal error"));
            gateway.hooks().on_signal_recovery_failure(&error.message, &reason);
            Ok(())
        }
        .boxed();
        self.task(work, |state| &mut state.signal_recovery);
    }

    /// `#noteRenewalRefused(cause)`.
    fn note_renewal_refused(&self, error: &RtcError) -> bool {
        if !self.hooks().renewal_refused(error) {
            return false;
        }
        let first = {
            let mut state = self.state();
            !std::mem::replace(&mut state.renewal_refused, true)
        };
        if first {
            tracing::warn!(target: LOG, "The account service refused the host Signal ticket; the host does not ask again.");
        }
        self.cancel_signal_move();
        true
    }

    /// `#recoverSignal(hostId, failedSignalUrl, onlyToMove)`.
    async fn recover_signal(&self, host_id: &str, failed_signal_url: Option<String>, only_to_move: bool) -> RtcResult<()> {
        if !self.hooks().has_renew_signal() {
            return Ok(());
        }
        let bootstrap = self.hooks().renew_signal(host_id.to_string(), failed_signal_url.clone()).await?;
        {
            let state = self.state();
            if state.host_id.as_deref() != Some(host_id) {
                return Ok(());
            }
            if failed_signal_url.as_ref() == Some(&bootstrap.signal_url) && !state.signal_ended {
                return Ok(());
            }
            if only_to_move && state.signal_url.as_ref() == Some(&bootstrap.signal_url) && !state.signal_ended {
                return Ok(());
            }
        }
        self.clear_peers().await;
        let _ = self.bridge().disconnect(host_id).await;
        {
            let mut state = self.state();
            if state.host_id.as_deref() != Some(host_id) {
                return Ok(());
            }
            state.signal_url = Some(bootstrap.signal_url.clone());
            state.signal_ended = false;
            state.signal_homed = ticket_names_signal_home(&bootstrap.ticket);
            state.signal_home = ticket_signal_home(&bootstrap.ticket);
        }
        self.signal_connect(host_id, &bootstrap.signal_url, &bootstrap.ticket).await?;
        if self.state().host_id.as_deref() != Some(host_id) {
            let _ = self.bridge().disconnect(host_id).await;
        }
        Ok(())
    }

    /// `HostSignal.connect(peerId, signalUrl, token)`: starts the page, connects and waits up to 30 s for
    /// `signalReady` (an `error` of the peer ends the wait).
    async fn signal_connect(&self, peer_id: &str, signal_url: &str, token: &str) -> RtcResult<()> {
        let (sender, ready) = oneshot::channel::<RtcResult<()>>();
        let sender = Arc::new(Mutex::new(Some(sender)));
        let done = {
            let sender = sender.clone();
            move |result: RtcResult<()>| {
                if let Some(sender) = sender.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take() {
                    let _ = sender.send(result);
                }
            }
        };
        let listener_done = done.clone();
        let id = peer_id.to_string();
        let listener = self.bridge().on(Arc::new(move |event: &BridgeEvent| match event {
            BridgeEvent::SignalReady { peer_id } if *peer_id == id => listener_done(Ok(())),
            BridgeEvent::Error { peer_id, message, .. } if *peer_id == id => listener_done(Err(RtcError::plain(message.clone()))),
            _ => {}
        }));
        struct Off(Bridge, Option<ListenerId>);
        impl Drop for Off {
            fn drop(&mut self) {
                if let Some(listener) = self.1.take() {
                    self.0.off(listener);
                }
            }
        }
        let _off = Off(self.bridge().clone(), Some(listener));
        let guard = self.0.pending_connections.enter();
        let bridge = self.bridge().clone();
        let hooks = self.hooks().clone();
        let input = (peer_id.to_string(), signal_url.to_string(), token.to_string());
        tokio::spawn(async move {
            let _guard = guard;
            let result = async {
                bridge.start().await?;
                let (peer_id, signal_url, token) = input;
                bridge
                    .connect(ConnectInput {
                        peer_id,
                        signal_url,
                        token,
                        peer: PeerSide::Host,
                        private_network: Some(hooks.private_network()),
                        wait_for_host: None,
                    })
                    .await
            }
            .await;
            if let Err(error) = result {
                done(Err(error));
            }
        });
        match tokio::time::timeout(SIGNAL_READY_TIMEOUT, ready).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(RtcError::text("error.remote.bridgeStopped")),
            Err(_) => Err(RtcError::text("error.remote.signalTimeout")),
        }
    }
}

/// `#signalMoveDelay()`.
fn signal_move_delay(moves: u32) -> u64 {
    SIGNAL_MOVE_AFTER_MS.saturating_mul(1u64 << moves.min(20)).min(SIGNAL_MOVE_LIMIT_MS)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ticket(claims: &str) -> String {
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims);
        format!("e30.{payload}.c2ln")
    }

    #[test]
    fn signal_home_comes_from_the_ticket() {
        assert_eq!(ticket_signal_home(&ticket(r#"{"signal":"eu-1"}"#)).as_deref(), Some("eu-1"));
        assert_eq!(ticket_signal_home(&ticket(r#"{"signal":1}"#)), None);
        assert_eq!(ticket_signal_home(&ticket(r#"[1]"#)), None);
        assert_eq!(ticket_signal_home("e30"), None);
        assert_eq!(ticket_signal_home("e30..x"), None);
        assert_eq!(ticket_signal_home("e30.!!!.x"), None);
        assert!(ticket_names_signal_home(&ticket(r#"{"signal":""}"#)));
    }

    #[test]
    fn signal_moves_back_off() {
        assert_eq!(signal_move_delay(0), 20_000);
        assert_eq!(signal_move_delay(1), 40_000);
        assert_eq!(signal_move_delay(5), 600_000);
        assert_eq!(signal_move_delay(40), 600_000);
    }
}
