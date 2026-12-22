//! `CodexIdleSessions` (`src/backend/agent/codex-idle-sessions.ts`): the Codex sessions of agent threads that are
//! idle. A session that stays idle for [`RELEASE_AFTER`] is released; when a client has more than [`IDLE_LIMIT`] idle
//! sessions, the oldest are released at once.
//!
//! - `busy` and `idle` come from the client reader (`turn/started` and `turn/completed` of a Codex client).
//! - The release itself (`threads.releaseIdleSession`) belongs to the thread lifecycle: it sets [`ReleaseIdle`] with
//!   [`IdleSessions::set_release`]. Until it is set, a release ends as `gone` (the session is forgotten).
//! - All state changes run on the agent thread; the timers are tasks there.
//!
//! Owner: RT-WIRE3.
use crate::host::AgentHost;
use crate::ports::SharedClient;
use futures_util::future::{AbortHandle, Abortable};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::Duration;

/// `CODEX_SESSION_IDLE_RELEASE_MS`.
pub const RELEASE_AFTER: Duration = Duration::from_millis(5 * 60_000);
/// `CODEX_IDLE_SESSION_LIMIT`.
pub const IDLE_LIMIT: usize = 1;

/// `IdleSessionRelease`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdleRelease {
    Released,
    Held,
    Gone,
}

/// `release(externalThreadId, client)`.
pub type ReleaseIdle =
    Arc<dyn Fn(Arc<AgentHost>, String, SharedClient) -> Pin<Box<dyn Future<Output = IdleRelease>>> + Send + Sync>;

struct IdleSession {
    /// The object identity of the TypeScript session.
    id: u64,
    client: SharedClient,
    idle_since: i64,
    timer: Option<AbortHandle>,
    releasing: bool,
}

#[derive(Default)]
struct State {
    /// The sessions in the order of a JS `Map` (a key keeps its place when it is set again).
    sessions: Vec<(String, IdleSession)>,
    next_id: u64,
}

impl State {
    fn get(&self, thread: &str) -> Option<&IdleSession> {
        self.sessions.iter().find(|(key, _)| key == thread).map(|(_, session)| session)
    }

    fn get_mut(&mut self, thread: &str) -> Option<&mut IdleSession> {
        self.sessions.iter_mut().find(|(key, _)| key == thread).map(|(_, session)| session)
    }

    fn delete(&mut self, thread: &str) {
        self.sessions.retain(|(key, _)| key != thread);
    }

    fn is_current(&self, thread: &str, id: u64) -> bool {
        self.get(thread).is_some_and(|session| session.id == id)
    }
}

/// The idle Codex sessions of one host.
pub struct IdleSessions {
    state: Mutex<State>,
    release: OnceLock<ReleaseIdle>,
    release_after: Duration,
    idle_limit: usize,
}

impl Default for IdleSessions {
    fn default() -> Self {
        Self::new(RELEASE_AFTER, IDLE_LIMIT)
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
}

fn disarm(session: &mut IdleSession) {
    if let Some(timer) = session.timer.take() {
        timer.abort();
    }
}

impl IdleSessions {
    /// `options.codexIdleSessions`: the release delay and the idle limit.
    pub fn new(release_after: Duration, idle_limit: usize) -> Self {
        Self { state: Mutex::default(), release: OnceLock::new(), release_after, idle_limit }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sets the release of a session (the thread lifecycle's `releaseIdleSession`).
    pub fn set_release(&self, release: ReleaseIdle) {
        if self.release.set(release).is_err() {
            tracing::warn!("The release of idle Codex sessions was already set.");
        }
    }

    /// `tracks(threadId, client)`: the client has the thread loaded, the thread is an agent's, and it is no routine
    /// session.
    fn tracks(host: &Arc<AgentHost>, thread: &str, client: &SharedClient) -> bool {
        let client_id = host.ports().client_id(client);
        host.conversation()
            .with(host, |runtime| {
                runtime.registry.loaded_client_for(thread) == Some(client_id.as_str())
                    && runtime.registry.agent_for_thread(thread).is_some()
                    && !runtime.registry.is_routine_session(thread)
            })
            .unwrap_or(false)
    }

    /// `#session(externalThreadId, client)`: the session of the thread, a new one when its client changed.
    fn session<'a>(state: &'a mut State, thread: &str, client: &SharedClient) -> &'a mut IdleSession {
        let same = state.get(thread).is_some_and(|session| Arc::ptr_eq(&session.client, client));
        if !same {
            state.next_id += 1;
            let session =
                IdleSession { id: state.next_id, client: SharedClient::clone(client), idle_since: 0, timer: None, releasing: false };
            match state.sessions.iter_mut().find(|(key, _)| key == thread) {
                Some((_, current)) => {
                    disarm(current);
                    *current = session;
                }
                None => state.sessions.push((thread.to_string(), session)),
            }
        }
        state.get_mut(thread).expect("the session was just set")
    }

    /// `busy(externalThreadId, client)`: a turn started on the session.
    pub fn busy(&self, host: &Arc<AgentHost>, thread: &str, client: &SharedClient) {
        if !Self::tracks(host, thread, client) {
            return;
        }
        let mut state = self.state();
        let session = Self::session(&mut state, thread, client);
        session.idle_since = 0;
        disarm(session);
    }

    /// `idle(externalThreadId, client)`: a turn of the session ended.
    pub fn idle(&self, host: &Arc<AgentHost>, thread: &str, client: &SharedClient) {
        if !Self::tracks(host, thread, client) {
            return;
        }
        {
            let mut state = self.state();
            let session = Self::session(&mut state, thread, client);
            session.idle_since = now_ms();
            let id = session.id;
            self.arm(host, &mut state, thread, id);
        }
        self.release_over(host, client, self.idle_limit);
    }

    /// `releaseIdle()`: every idle session is released.
    pub fn release_idle(&self, host: &Arc<AgentHost>) {
        let clients: Vec<SharedClient> = {
            let state = self.state();
            let mut clients: Vec<SharedClient> = Vec::new();
            for (_, session) in &state.sessions {
                if !clients.iter().any(|known| Arc::ptr_eq(known, &session.client)) {
                    clients.push(SharedClient::clone(&session.client));
                }
            }
            clients
        };
        for client in clients {
            self.release_over(host, &client, 0);
        }
    }

    /// `clientStopped(client)`: the sessions of the client are forgotten.
    pub fn client_stopped(&self, client: &SharedClient) {
        let mut state = self.state();
        for (_, session) in state.sessions.iter_mut().filter(|(_, session)| Arc::ptr_eq(&session.client, client)) {
            disarm(session);
        }
        state.sessions.retain(|(_, session)| !Arc::ptr_eq(&session.client, client));
    }

    /// `dispose()`.
    pub fn dispose(&self) {
        let mut state = self.state();
        for (_, session) in &mut state.sessions {
            disarm(session);
        }
        state.sessions.clear();
    }

    /// `#arm(externalThreadId, session)`: the release after the delay.
    fn arm(&self, host: &Arc<AgentHost>, state: &mut State, thread: &str, id: u64) {
        let Some(session) = state.get_mut(thread) else { return };
        disarm(session);
        let (timer, registration) = AbortHandle::new_pair();
        session.timer = Some(timer);
        let (thread, delay, weak) = (thread.to_string(), self.release_after, Arc::downgrade(host));
        host.spawn(move |host| {
            drop(host);
            async move {
                if Abortable::new(tokio::time::sleep(delay), registration).await.is_err() {
                    return;
                }
                let Some(host) = weak.upgrade() else { return };
                let sessions = host.idle_sessions();
                if let Some(session) = sessions.state().get_mut(&thread).filter(|session| session.id == id) {
                    session.timer = None;
                }
                sessions.release(&host, &thread, id);
            }
        });
    }

    /// `#releaseOver(client, limit)`: the oldest idle sessions of the client over `limit` are released.
    fn release_over(&self, host: &Arc<AgentHost>, client: &SharedClient, limit: usize) {
        let idle: Vec<(String, u64)> = {
            let state = self.state();
            let mut idle: Vec<(&String, &IdleSession)> = state
                .sessions
                .iter()
                .filter(|(_, session)| Arc::ptr_eq(&session.client, client) && session.idle_since > 0 && !session.releasing)
                .map(|(thread, session)| (thread, session))
                .collect();
            idle.sort_by_key(|(_, session)| session.idle_since);
            let count = idle.len().saturating_sub(limit);
            idle.into_iter().take(count).map(|(thread, session)| (thread.clone(), session.id)).collect()
        };
        for (thread, id) in idle {
            self.release(host, &thread, id);
        }
    }

    /// `#release(externalThreadId, session)`.
    fn release(&self, host: &Arc<AgentHost>, thread: &str, id: u64) {
        let client = {
            let mut state = self.state();
            let Some(session) = state.get_mut(thread).filter(|session| session.id == id) else { return };
            if session.idle_since == 0 || session.releasing {
                return;
            }
            disarm(session);
            session.releasing = true;
            SharedClient::clone(&session.client)
        };
        let release = self.release.get().cloned();
        let thread = thread.to_string();
        let weak: Weak<AgentHost> = Arc::downgrade(host);
        host.spawn(move |host| async move {
            let result = if keeps_programs_running(&host, &thread, &client).await {
                IdleRelease::Held
            } else {
                match release {
                    Some(release) => release(Arc::clone(&host), thread.clone(), client).await,
                    None => IdleRelease::Gone,
                }
            };
            drop(host);
            let Some(host) = weak.upgrade() else { return };
            let sessions = host.idle_sessions();
            let mut state = sessions.state();
            if let Some(session) = state.get_mut(&thread).filter(|session| session.id == id) {
                session.releasing = false;
            }
            if !state.is_current(&thread, id) || state.get(&thread).is_some_and(|session| session.idle_since == 0) {
                return;
            }
            if result == IdleRelease::Held {
                sessions.arm(&host, &mut state, &thread, id);
            } else {
                state.delete(&thread);
            }
        });
    }
}

/// Whether the agent of the thread keeps a server running ([`crate::held_sessions`]): then its session stays loaded
/// and the idle timer starts again.
async fn keeps_programs_running(host: &Arc<AgentHost>, thread: &str, client: &SharedClient) -> bool {
    let agent = host
        .conversation()
        .with(host, |runtime| runtime.registry.agent_for_thread(thread).map(str::to_string))
        .ok()
        .flatten();
    if agent.as_deref().is_some_and(crate::held_sessions::agent_runs_dev_server) {
        return true;
    }
    let leaders = client.lock().unwrap_or_else(PoisonError::into_inner).thread_process_ids(thread);
    crate::held_sessions::group_listens(&leaders).await
}
