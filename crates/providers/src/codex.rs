//! Client for `codex app-server` (JSON-RPC over stdio). Port of `CodexAppServerClient` in
//! `src/backend/app-server-client.ts`: request/notification/server-request flow, turn
//! tracking, interrupt stop-watch with abandoned turns, subagent stopping, tool-call
//! cancellation, crash explanation and restart, paged history reads, and the end of a turn that
//! went silent ([`stall`]).
//!
//! Not ported: the Linux sandbox probe process. The adapter of the app puts the `TurnContext` blocks
//! in front of a turn (`CodexRuntimeClient` of `codebot-agent-host`); history stripping uses
//! [`is_turn_context_block`].

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use regex::Regex;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::process::{ExitInfo, LAST_OUTPUT_WAIT, ProviderProcess, SpawnSpec, codex_environment, forward_then_exit, spawn_provider};
use crate::rpc::{Incoming, RpcError, RpcPeer};

pub mod stall;

pub const STOP_GRACE: Duration = Duration::from_secs(10);
pub const ABANDONED_BACKGROUND_HOLD: Duration = Duration::from_secs(10 * 60);
pub const HISTORY_PAGE_SIZE: u32 = 50;
const SUBAGENT_OWNER_TOOLS: [&str; 3] = ["spawnAgent", "resumeAgent", "sendInput"];
/// `error.provider.codexUnresponsive`.
const UNRESPONSIVE_TEXT: &str = "Codex stopped answering, so CodeBot ended its process.";
/// `error.agent.codexSandboxUnavailable`.
const SANDBOX_TEXT: &str = "Workspace only needs the Codex sandbox, which Codex cannot start on this computer, so the agent's commands fail. Choose Ask first or Full access in the agent settings.";

#[derive(Debug, Clone, thiserror::Error)]
pub enum ClientError {
    #[error(transparent)]
    Rpc(#[from] RpcError),
    #[error("{0}")]
    NotRunning(String),
    #[error("Codex is still stopping another turn in this session.")]
    SessionBusy,
    #[error("{0}")]
    History(String),
    #[error("{0} is in a turn that it started itself.")]
    TurnActive(String),
    #[error("{0} still finishes a stopped turn. Try again in a moment.")]
    AcpSessionBusy(String),
    /// `ProviderSettingsConflictError`: the agent changed the session while its settings were set.
    #[error("{0}")]
    SettingsConflict(String),
    /// `ProviderModelNotOfferedError`: the agent does not offer the model.
    #[error("{0}")]
    ModelNotOffered(String),
    /// `ProviderSignInError`: the saved sign-in or key does not work.
    #[error("{0}")]
    SignIn(String),
}

/// What the app layer sees. Same four streams as the TS `ClientEvents`.
#[derive(Debug, Clone)]
pub enum Event {
    Notification { method: String, params: Value },
    /// A server request. Answer with [`CodexClient::respond`] or [`CodexClient::respond_error`].
    Request { id: String, method: String, params: Value, cancel: Option<CancellationToken> },
    Diagnostic(String),
    /// The CLI ended without a stop call. `detail` is the crash record or last stderr line.
    Exit { message: String, detail: Option<String> },
}

impl Event {
    /// Wire-neutral JSON used by the trace tests and `provider-probe`. Server request ids
    /// are random, so they print as the placeholder `"<id>"`.
    pub fn to_trace(&self) -> Value {
        match self {
            Event::Notification { method, params } => json!({ "event": "notification", "method": method, "params": params }),
            Event::Request { method, params, cancel, .. } => json!({
                "event": "request", "id": "<id>", "method": method, "params": params,
                "aborted": cancel.as_ref().is_some_and(CancellationToken::is_cancelled),
            }),
            Event::Diagnostic(text) => json!({ "event": "diagnostic", "message": text }),
            Event::Exit { message, detail } => json!({ "event": "exit", "message": message, "detail": detail }),
        }
    }
}

#[derive(Debug, Clone)]
pub struct CodexConfig {
    pub executable: String,
    pub request_timeout: Duration,
    /// Added to the inherited environment.
    pub extra_env: Vec<(String, String)>,
    /// `-c key=value` overrides placed after `app-server`.
    pub config_overrides: Vec<String>,
    pub stop_grace: Duration,
    /// Arguments placed right after `app-server` (the TS `launchArguments`).
    pub launch_args: Vec<String>,
}

impl CodexConfig {
    pub fn new(executable: impl Into<String>) -> Self {
        CodexConfig {
            executable: executable.into(),
            request_timeout: Duration::from_secs(30),
            extra_env: Vec::new(),
            config_overrides: Vec::new(),
            stop_grace: STOP_GRACE,
            launch_args: Vec::new(),
        }
    }

    pub fn app_server_args(&self) -> Vec<String> {
        let mut args = vec!["app-server".to_string()];
        args.extend(self.launch_args.iter().cloned());
        for item in &self.config_overrides {
            args.push("-c".into());
            args.push(item.clone());
        }
        args.push("--listen".into());
        args.push("stdio://".into());
        args
    }
}

struct Session {
    generation: u64,
    peer: RpcPeer,
    process: Option<Arc<ProviderProcess>>,
}

struct StopWatch {
    timer: JoinHandle<()>,
    requests: Vec<i64>,
}

struct ToolRequest {
    thread_id: String,
    turn_id: String,
    cancel: CancellationToken,
}

#[derive(Default)]
struct State {
    session: Option<Session>,
    generation: u64,
    stopping: bool,
    thread_work: usize,
    interrupted: HashSet<String>,
    open_turns: HashSet<String>,
    live_turns: HashSet<String>,
    last_ended: HashMap<String, String>,
    stop_watches: HashMap<String, StopWatch>,
    abandoned: HashMap<String, (String, Instant)>,
    subagent_parents: HashMap<String, String>,
    stopped_parents: HashSet<String>,
    tool_requests: HashMap<String, ToolRequest>,
    server_ids: HashMap<String, Value>,
    sandbox_warnings: HashMap<String, String>,
    probing: bool,
    turn_clocks: HashMap<String, stall::TurnClock>,
    host_requests: HashMap<String, stall::HostRequest>,
    stall_check: Option<JoinHandle<()>>,
}

struct Inner {
    config: CodexConfig,
    state: Mutex<State>,
    events: mpsc::UnboundedSender<Event>,
}

#[derive(Clone)]
pub struct CodexClient {
    inner: Arc<Inner>,
}

fn turn_key(thread_id: &str, turn_id: &str) -> String {
    json!([thread_id, turn_id]).to_string()
}

fn str_at<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn notification_turn_key(params: &Value) -> Option<String> {
    let thread = str_at(params, "threadId")?;
    let turn = str_at(params, "turnId").or_else(|| params.get("turn").and_then(|turn| str_at(turn, "id")))?;
    Some(turn_key(thread, turn))
}

fn windows_sandbox_failure(text: &str) -> bool {
    use std::sync::OnceLock;
    static RE: OnceLock<Regex> = OnceLock::new();
    static LINUX: OnceLock<Regex> = OnceLock::new();
    let windows = RE.get_or_init(|| {
        Regex::new(r"(?s)^(?:execution error|Failed to create unified exec process): .*\b(?:CryptUnprotectData failed|registered Core)\b").unwrap()
    });
    let linux = LINUX.get_or_init(|| {
        Regex::new(r"^\s*bwrap: (?:Failed to make / slave|setting up uid map|No permissions to creat(?:e a new|ing new) namespace|Creating new namespace failed|pivot_root\b|loopback: Failed RTM_NEW(?:ADDR|LINK))").unwrap()
    });
    windows.is_match(text) || text.lines().any(|line| linux.is_match(line))
}

/// `thread/start` and `thread/resume` params without the per-turn context fields.
pub fn wire_params(method: &str, params: &Value) -> Value {
    const CONTEXT_KEYS: [&str; 5] = ["memoryContext", "sectionTeammates", "savedLogins", "turnStyleReminder", "fileMapNote"];
    let stripped = || {
        let mut map: Map<String, Value> = params.as_object().cloned().unwrap_or_default();
        for key in CONTEXT_KEYS {
            map.remove(key);
        }
        map
    };
    match method {
        "thread/start" => Value::Object(stripped()),
        "thread/resume" | "thread/fork" => {
            let mut map = stripped();
            map.insert("excludeTurns".into(), Value::Bool(true));
            Value::Object(map)
        }
        _ => params.clone(),
    }
}

impl CodexClient {
    pub fn new(config: CodexConfig) -> (CodexClient, mpsc::UnboundedReceiver<Event>) {
        let (events, rx) = mpsc::unbounded_channel();
        (CodexClient { inner: Arc::new(Inner { config, state: Mutex::new(State::default()), events }) }, rx)
    }

    /// Process id of the running CLI, when it was started by [`CodexClient::start`].
    pub fn pid(&self) -> Option<u32> {
        self.inner.state.lock().unwrap().session.as_ref().and_then(|s| s.process.as_ref()).and_then(|p| p.pid)
    }

    pub fn running(&self) -> bool {
        let state = self.inner.state.lock().unwrap();
        state.session.as_ref().is_some_and(|session| !session.peer.is_closed())
    }

    /// Spawns `codex app-server --listen stdio://`. Call again after a crash to restart.
    pub fn start(&self) -> Result<(), ClientError> {
        if self.running() {
            return Ok(());
        }
        let config = &self.inner.config;
        let spec = SpawnSpec {
            executable: config.executable.clone(),
            args: config.app_server_args(),
            env: codex_environment(codebot_bridge::process::environment(), &config.extra_env),
            cwd: None,
            prepared: None,
            label: "Codex App Server".into(),
            cause_line: None,
        };
        let spawned = spawn_provider(&spec)
            .map_err(|error| ClientError::NotRunning(format!("Codex App Server could not start: {error}")))?;
        let process = Arc::new(spawned.process);
        let (peer, incoming) = RpcPeer::new("Codex", spawned.stdout, spawned.stdin);
        let generation = self.begin_session(peer.clone(), Some(process.clone()));
        let reading = self.pump(generation, incoming);
        let events = self.inner.events.clone();
        let client = self.clone();
        forward_then_exit(
            process,
            spawned.diagnostics,
            move |message| {
                let _ = events.send(Event::Diagnostic(message));
            },
            move |info| {
                tokio::spawn(async move {
                    let _ = tokio::time::timeout(LAST_OUTPUT_WAIT, reading).await;
                    client.fail(generation, process_exit_error(&info));
                });
            },
        );
        Ok(())
    }

    /// Runs the client over an existing stream pair instead of a process (trace replay).
    pub fn attach<R, W>(&self, reader: R, writer: W)
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (peer, incoming) = RpcPeer::new("Codex", reader, writer);
        let generation = self.begin_session(peer, None);
        self.pump(generation, incoming);
    }

    fn begin_session(&self, peer: RpcPeer, process: Option<Arc<ProviderProcess>>) -> u64 {
        let mut state = self.inner.state.lock().unwrap();
        state.stopping = false;
        state.generation += 1;
        let generation = state.generation;
        state.session = Some(Session { generation, peer, process });
        state.server_ids.clear();
        generation
    }

    fn pump(&self, generation: u64, mut incoming: mpsc::UnboundedReceiver<Incoming>) -> JoinHandle<()> {
        let client = self.clone();
        tokio::spawn(async move {
            while let Some(message) = incoming.recv().await {
                match message {
                    Incoming::Notification { method, params } => client.handle_notification(generation, method, params),
                    Incoming::Request { id, method, params } => client.handle_server_request(generation, id, method, params),
                    Incoming::Closed(reason) => {
                        // A clean end of stream is explained by the process exit watcher.
                        let without_process = client.current_process(generation).is_none();
                        if reason != "closed" || without_process {
                            client.fail(generation, RpcError::Closed(if reason == "closed" { "Codex App Server closed its output.".into() } else { reason }));
                        }
                        break;
                    }
                }
            }
        })
    }

    fn current_process(&self, generation: u64) -> Option<Arc<ProviderProcess>> {
        let state = self.inner.state.lock().unwrap();
        state.session.as_ref().filter(|session| session.generation == generation).and_then(|session| session.process.clone())
    }

    fn peer(&self) -> Result<RpcPeer, ClientError> {
        let state = self.inner.state.lock().unwrap();
        match &state.session {
            Some(session) if !session.peer.is_closed() => Ok(session.peer.clone()),
            _ => Err(ClientError::NotRunning("Codex App Server is not running.".into())),
        }
    }

    /// Process end or protocol failure. Only the live generation may act.
    fn fail(&self, generation: u64, error: RpcError) {
        let (session, announce) = {
            let mut state = self.inner.state.lock().unwrap();
            if state.session.as_ref().map(|session| session.generation) != Some(generation) {
                return;
            }
            let session = state.session.take();
            Self::forget_everything(&mut state);
            (session, !state.stopping)
        };
        let Some(session) = session else { return };
        session.peer.abort(error.clone());
        if let Some(process) = session.process {
            tokio::spawn(async move {
                process.stop().await;
            });
        }
        if announce {
            let (message, detail) = match error {
                RpcError::ProcessExit { message, detail } => (message, detail),
                other => (other.to_string(), None),
            };
            let _ = self.inner.events.send(Event::Exit { message, detail });
        }
    }

    fn forget_everything(state: &mut State) {
        for (_, request) in state.tool_requests.drain() {
            request.cancel.cancel();
        }
        state.interrupted.clear();
        state.open_turns.clear();
        state.last_ended.clear();
        for (_, watch) in state.stop_watches.drain() {
            watch.timer.abort();
        }
        state.live_turns.clear();
        state.abandoned.clear();
        state.subagent_parents.clear();
        state.stopped_parents.clear();
        state.server_ids.clear();
        state.forget_clocks();
    }

    /// Ends the CLI and every process it started. No `Exit` event is sent.
    pub async fn stop(&self) {
        let session = {
            let mut state = self.inner.state.lock().unwrap();
            state.stopping = true;
            let session = state.session.take();
            Self::forget_everything(&mut state);
            session
        };
        let Some(session) = session else { return };
        session.peer.abort(RpcError::Closed("Codex App Server stopped.".into()));
        if let Some(process) = session.process {
            process.stop().await;
        }
    }

    // ----- requests -----

    pub async fn request(&self, method: &str, params: Value) -> Result<Value, ClientError> {
        self.request_with_timeout(method, params, self.inner.config.request_timeout).await
    }

    pub async fn request_with_timeout(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, ClientError> {
        let thread_id = str_at(&params, "threadId").map(str::to_owned);
        if matches!(method, "turn/start" | "turn/steer")
            && let Some(thread_id) = &thread_id
            && self.abandoned_threads().contains(thread_id)
        {
            return Err(ClientError::SessionBusy);
        }
        let peer = self.peer()?;
        let counted = matches!(
            method,
            "thread/start" | "thread/resume" | "thread/fork" | "thread/compact/start" | "turn/start" | "turn/steer"
        );
        if counted {
            self.inner.state.lock().unwrap().thread_work += 1;
        }
        let result = self.send_and_wait(&peer, method, &params, timeout).await;
        if counted {
            self.inner.state.lock().unwrap().thread_work -= 1;
        }
        if let Ok(value) = &result {
            self.track_result(method, &params, value);
        }
        if matches!(&result, Err(ClientError::Rpc(RpcError::Timeout { .. }))) && timeout >= self.inner.config.request_timeout {
            self.check_answering(&peer);
        }
        result
    }

    fn send(&self, peer: &RpcPeer, method: &str, params: &Value) -> Result<(i64, oneshot::Receiver<Result<Value, RpcError>>), ClientError> {
        let (id, receiver) = peer.send_request(method, wire_params(method, params))?;
        if method == "turn/interrupt"
            && let (Some(thread), Some(turn)) = (str_at(params, "threadId"), str_at(params, "turnId"))
        {
            self.note_interrupt(thread, turn, id);
        }
        Ok((id, receiver))
    }

    async fn send_and_wait(&self, peer: &RpcPeer, method: &str, params: &Value, timeout: Duration) -> Result<Value, ClientError> {
        let (id, receiver) = self.send(peer, method, params)?;
        match tokio::time::timeout(timeout, receiver).await {
            Ok(Ok(result)) => result.map_err(ClientError::Rpc),
            Ok(Err(_)) => Err(ClientError::Rpc(RpcError::Closed("closed".into()))),
            Err(_) => {
                peer.resolve_pending(id, Value::Null); // drops the table entry; result ignored
                Err(ClientError::Rpc(RpcError::Timeout { provider: "Codex".into(), method: method.into() }))
            }
        }
    }

    pub fn notify(&self, method: &str, params: Value) -> Result<(), ClientError> {
        Ok(self.peer()?.notify(method, params)?)
    }

    /// Answers a server request by the id from [`Event::Request`]. Unknown ids are ignored.
    pub fn respond(&self, id: &str, result: Value) -> Result<(), ClientError> {
        match self.take_server_id(id) {
            Some(wire_id) => Ok(self.peer()?.respond(wire_id, result)?),
            None => Ok(()),
        }
    }

    pub fn respond_error(&self, id: &str, code: i64, message: &str) -> Result<(), ClientError> {
        match self.take_server_id(id) {
            Some(wire_id) => Ok(self.peer()?.respond_error(wire_id, code, message)?),
            None => Ok(()),
        }
    }

    fn take_server_id(&self, id: &str) -> Option<Value> {
        let mut state = self.inner.state.lock().unwrap();
        state.tool_requests.remove(id);
        state.host_answered(id);
        state.server_ids.remove(id)
    }

    // ----- typed helpers used by the probe and the app layer -----

    pub async fn initialize(&self, client_name: &str, version: &str) -> Result<Value, ClientError> {
        let result = self
            .request("initialize", json!({ "clientInfo": { "name": client_name, "title": client_name, "version": version } }))
            .await?;
        self.notify("initialized", json!({}))?;
        Ok(result)
    }

    pub async fn model_list(&self) -> Result<Vec<Value>, ClientError> {
        let mut models = Vec::new();
        let mut cursor: Option<String> = None;
        let mut seen = HashSet::new();
        loop {
            let mut params = json!({ "includeHidden": false });
            if let Some(cursor) = &cursor {
                params["cursor"] = json!(cursor);
            }
            let page = self.request("model/list", params).await?;
            if let Some(data) = page.get("data").and_then(Value::as_array) {
                models.extend(data.iter().cloned());
            }
            match page.get("nextCursor").and_then(Value::as_str) {
                Some(next) if seen.insert(next.to_owned()) => cursor = Some(next.to_owned()),
                _ => return Ok(models),
            }
        }
    }

    pub async fn account_read(&self) -> Result<Value, ClientError> {
        self.request("account/read", json!({ "refreshToken": false })).await
    }

    pub async fn login_start(&self, params: Value) -> Result<Value, ClientError> {
        self.request("account/login/start", params).await
    }

    pub async fn login_cancel(&self, login_id: &str) -> Result<Value, ClientError> {
        self.request("account/login/cancel", json!({ "loginId": login_id })).await
    }

    pub async fn release_thread(&self, thread_id: &str) -> Result<(), ClientError> {
        if self.running() {
            self.request("thread/unsubscribe", json!({ "threadId": thread_id })).await?;
        }
        Ok(())
    }

    pub async fn archive_thread(&self, thread_id: &str) -> Result<(), ClientError> {
        if self.running() {
            self.request("thread/archive", json!({ "threadId": thread_id })).await?;
        }
        Ok(())
    }

    pub async fn holds_background_work(&self, thread_id: &str) -> Result<bool, ClientError> {
        let result = self.request("thread/backgroundTerminals/list", json!({ "threadId": thread_id, "limit": 1 })).await?;
        Ok(result.get("data").and_then(Value::as_array).is_some_and(|data| !data.is_empty()))
    }

    /// True when the CLI only holds abandoned turns, so the app may replace it before the next turn.
    pub async fn replace_for_next_turn(&self, thread_ids: &[String]) -> bool {
        let (since, stopped) = {
            let state = self.inner.state.lock().unwrap();
            if !Self::holds_only_abandoned(&state) {
                return false;
            }
            let since = state.abandoned.values().map(|(_, at)| *at).min();
            let stopped: HashSet<String> = state.abandoned.values().map(|(thread, _)| thread.clone()).collect();
            (since, stopped)
        };
        if since.is_some_and(|at| at.elapsed() >= ABANDONED_BACKGROUND_HOLD) {
            return true;
        }
        for thread_id in thread_ids.iter().filter(|id| !stopped.contains(*id)) {
            if !matches!(self.holds_background_work(thread_id).await, Ok(false)) {
                return false;
            }
        }
        Self::holds_only_abandoned(&self.inner.state.lock().unwrap())
    }

    fn holds_only_abandoned(state: &State) -> bool {
        state.session.is_some()
            && !state.abandoned.is_empty()
            && state.live_turns.is_empty()
            && state.open_turns.is_empty()
            && state.thread_work == 0
    }

    fn abandoned_threads(&self) -> HashSet<String> {
        self.inner.state.lock().unwrap().abandoned.values().map(|(thread, _)| thread.clone()).collect()
    }

    /// Walks `thread/turns/list` and `thread/items/list` pages. `consume` returns false to stop.
    pub async fn read_history(
        &self,
        thread_id: &str,
        with_items: bool,
        is_turn_context_block: &(dyn Fn(&str) -> bool + Sync),
        consume: &mut (dyn FnMut(HistoryFragment) -> bool + Send),
    ) -> Result<(), ClientError> {
        let mut cursor: Option<String> = None;
        let mut seen_turn_cursors = HashSet::new();
        loop {
            let mut params = json!({ "threadId": thread_id, "limit": HISTORY_PAGE_SIZE, "sortDirection": "desc", "itemsView": "notLoaded" });
            if let Some(cursor) = &cursor {
                params["cursor"] = json!(cursor);
            }
            let page = self.request("thread/turns/list", params).await?;
            let turns = page.get("data").and_then(Value::as_array).ok_or_else(|| ClientError::History("Invalid Codex turn history page.".into()))?;
            for turn in turns {
                let turn_id = str_at(turn, "id").ok_or_else(|| ClientError::History("Invalid Codex history turn.".into()))?.to_owned();
                let status = str_at(turn, "status").map(str::to_owned);
                let started_at = turn.get("startedAt").and_then(Value::as_f64);
                if !with_items {
                    if !consume(HistoryFragment { turn_id, status, started_at, item_offset: None, items: vec![], complete: true }) {
                        return Ok(());
                    }
                    continue;
                }
                let mut item_cursor: Option<String> = None;
                let mut seen_item_cursors = HashSet::new();
                let mut offset = 0usize;
                loop {
                    let mut params = json!({ "threadId": thread_id, "turnId": turn_id, "limit": HISTORY_PAGE_SIZE, "sortDirection": "asc" });
                    if let Some(cursor) = &item_cursor {
                        params["cursor"] = json!(cursor);
                    }
                    let item_page = self.request("thread/items/list", params).await?;
                    let entries = item_page.get("data").and_then(Value::as_array).ok_or_else(|| ClientError::History("Invalid Codex item history page.".into()))?;
                    let mut items = Vec::new();
                    for entry in entries {
                        let (entry_turn, item) = (str_at(entry, "turnId"), entry.get("item"));
                        let (Some(entry_turn), Some(item)) = (entry_turn, item.filter(|item| str_at(item, "type").is_some())) else {
                            return Err(ClientError::History("Invalid Codex history item.".into()));
                        };
                        if entry_turn != turn_id {
                            return Err(ClientError::History("Codex returned an item for the wrong turn.".into()));
                        }
                        items.push(strip_context_blocks(item.clone(), is_turn_context_block));
                    }
                    let next = item_page.get("nextCursor").and_then(Value::as_str).map(str::to_owned);
                    let complete = next.is_none();
                    let count = items.len();
                    if !consume(HistoryFragment {
                        turn_id: turn_id.clone(), status: status.clone(), started_at, item_offset: Some(offset), items, complete,
                    }) {
                        return Ok(());
                    }
                    offset += count;
                    let Some(next) = next else { break };
                    if item_cursor.as_deref() == Some(&next) || !seen_item_cursors.insert(next.clone()) {
                        return Err(ClientError::History("Codex returned a repeated item history cursor.".into()));
                    }
                    item_cursor = Some(next);
                }
            }
            let Some(next) = page.get("nextCursor").and_then(Value::as_str) else { return Ok(()) };
            if cursor.as_deref() == Some(next) || !seen_turn_cursors.insert(next.to_owned()) {
                return Err(ClientError::History("Codex returned a repeated turn history cursor.".into()));
            }
            cursor = Some(next.to_owned());
        }
    }

    // ----- tracking -----

    fn track_result(&self, method: &str, params: &Value, result: &Value) {
        let Some(thread_id) = str_at(params, "threadId") else { return };
        if method == "turn/start" {
            let mut state = self.inner.state.lock().unwrap();
            let turn_id = result.get("turn").and_then(|turn| str_at(turn, "id"));
            if turn_id.is_some() && state.last_ended.get(thread_id).map(String::as_str) == turn_id {
                return;
            }
            state.open_turns.insert(thread_id.to_owned());
            if let Some(turn_id) = turn_id {
                state.live_turns.insert(turn_key(thread_id, turn_id));
            }
        }
    }

    fn note_interrupt(&self, thread_id: &str, turn_id: &str, request_id: i64) {
        let key = turn_key(thread_id, turn_id);
        let mut state = self.inner.state.lock().unwrap();
        state.interrupted.insert(key.clone());
        Self::cancel_tools(&mut state, Some((thread_id, turn_id)));
        match state.stop_watches.get_mut(&key) {
            Some(watch) => watch.requests.push(request_id),
            None => {
                let client = self.clone();
                let generation = state.generation;
                let (thread, turn) = (thread_id.to_owned(), turn_id.to_owned());
                let grace = self.inner.config.stop_grace;
                let timer = tokio::spawn(async move {
                    tokio::time::sleep(grace).await;
                    client.abandon_stopped_turn(generation, &thread, &turn, "interrupted");
                });
                state.stop_watches.insert(key, StopWatch { timer, requests: vec![request_id] });
            }
        }
        self.stop_subagents_of(&mut state, thread_id);
    }

    fn cancel_tools(state: &mut State, only: Option<(&str, &str)>) {
        if only.is_none() {
            state.interrupted.clear();
        }
        let ids: Vec<String> = state
            .tool_requests
            .iter()
            .filter(|(_, request)| only.is_none_or(|(thread, turn)| request.thread_id == thread && request.turn_id == turn))
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            if let Some(request) = state.tool_requests.remove(&id) {
                request.cancel.cancel();
            }
        }
    }

    /// The CLI did not finish an interrupted turn in time: complete it locally and ignore
    /// whatever it sends for that turn afterwards.
    fn abandon_stopped_turn(&self, generation: u64, thread_id: &str, turn_id: &str, status: &str) {
        let key = turn_key(thread_id, turn_id);
        let (requests, peer) = {
            let mut state = self.inner.state.lock().unwrap();
            let watch = state.stop_watches.remove(&key);
            if let Some(watch) = &watch {
                watch.timer.abort();
            }
            let Some(session) = state.session.as_ref().filter(|session| session.generation == generation) else { return };
            let peer = session.peer.clone();
            if !state.live_turns.contains(&key) {
                return;
            }
            (watch.map(|watch| watch.requests).unwrap_or_default(), peer)
        };
        self.handle_notification(
            generation,
            "turn/completed".into(),
            // `codebotAbandoned` tells the app adapter to resend the turn context (the TS client
            // does); the adapter strips it before the app sees the event.
            json!({ "threadId": thread_id, "turn": { "id": turn_id, "status": status }, "codebotAbandoned": true }),
        );
        self.inner.state.lock().unwrap().abandoned.insert(key, (thread_id.to_owned(), Instant::now()));
        for id in requests {
            peer.resolve_pending(id, json!({}));
        }
    }

    fn handle_server_request(&self, generation: u64, wire_id: Value, method: String, params: Value) {
        let key = notification_turn_key(&params);
        let (id, cancel) = {
            let mut state = self.inner.state.lock().unwrap();
            if state.session.as_ref().map(|session| session.generation) != Some(generation) {
                return;
            }
            if key.as_ref().is_some_and(|key| state.abandoned.contains_key(key)) {
                let peer = state.session.as_ref().map(|session| session.peer.clone());
                drop(state);
                if let Some(peer) = peer {
                    let _ = peer.respond_error(wire_id, -32_000, "CodeBot stopped this turn.");
                }
                return;
            }
            let id = uuid::Uuid::new_v4().to_string();
            state.server_ids.insert(id.clone(), wire_id);
            state.host_asked(&id, &params);
            let mut cancel = None;
            if method == "item/tool/call"
                && let (Some(thread), Some(turn)) = (str_at(&params, "threadId"), str_at(&params, "turnId"))
            {
                let token = CancellationToken::new();
                if state.interrupted.contains(&turn_key(thread, turn)) {
                    token.cancel();
                } else {
                    state.tool_requests.insert(
                        id.clone(),
                        ToolRequest { thread_id: thread.to_owned(), turn_id: turn.to_owned(), cancel: token.clone() },
                    );
                }
                cancel = Some(token);
            }
            (id, cancel)
        };
        let _ = self.inner.events.send(Event::Request { id, method, params, cancel });
    }

    fn handle_notification(&self, generation: u64, method: String, params: Value) {
        let key = notification_turn_key(&params);
        {
            let mut state = self.inner.state.lock().unwrap();
            if state.session.as_ref().map(|session| session.generation) != Some(generation) {
                return;
            }
            if let Some(key) = &key
                && state.abandoned.contains_key(key)
            {
                if method == "turn/completed" {
                    state.abandoned.remove(key);
                }
                return;
            }
            if let Some(key) = &key {
                if method == "turn/started" {
                    state.live_turns.insert(key.clone());
                }
                if method == "turn/completed" {
                    state.live_turns.remove(key);
                    if let Some(watch) = state.stop_watches.remove(key) {
                        watch.timer.abort();
                    }
                }
            }
            self.observe_turn_clock(&mut state, &method, &params);
            self.observe_subagents(&mut state, &method, &params);
            if method == "turn/completed"
                && let (Some(thread), Some(turn)) = (str_at(&params, "threadId"), params.get("turn").and_then(|turn| str_at(turn, "id")))
            {
                Self::cancel_tools(&mut state, Some((thread, turn)));
                state.interrupted.remove(&turn_key(thread, turn));
                state.open_turns.remove(thread);
                state.last_ended.insert(thread.to_owned(), turn.to_owned());
            }
        }
        let warning = self.sandbox_warning(&method, &params);
        let _ = self.inner.events.send(Event::Notification { method, params });
        if let Some(warning) = warning {
            let _ = self.inner.events.send(warning);
        }
    }

    fn sandbox_warning(&self, method: &str, params: &Value) -> Option<Event> {
        let thread_id = str_at(params, "threadId")?;
        let mut state = self.inner.state.lock().unwrap();
        if method == "turn/completed" {
            let completed = params.get("turn").and_then(|turn| str_at(turn, "id"));
            if completed.is_some() && completed == state.sandbox_warnings.get(thread_id).map(String::as_str) {
                state.sandbox_warnings.remove(thread_id);
            }
            return None;
        }
        let item = params.get("item")?;
        let turn_id = str_at(params, "turnId")?;
        if method != "item/completed"
            || str_at(item, "type") != Some("commandExecution")
            || str_at(item, "status") != Some("failed")
            || !str_at(item, "aggregatedOutput").is_some_and(windows_sandbox_failure)
            || state.sandbox_warnings.get(thread_id).map(String::as_str) == Some(turn_id)
        {
            return None;
        }
        state.sandbox_warnings.insert(thread_id.to_owned(), turn_id.to_owned());
        Some(Event::Notification {
            method: "warning".into(),
            params: json!({
                "threadId": thread_id, "turnId": turn_id,
                "message": SANDBOX_TEXT,
            }),
        })
    }

    // ----- subagents -----

    fn observe_subagents(&self, state: &mut State, method: &str, params: &Value) {
        let Some(thread_id) = str_at(params, "threadId") else { return };
        if method == "turn/started" {
            let Some(turn_id) = params.get("turn").and_then(|turn| str_at(turn, "id")) else { return };
            let parent_stopped = state.subagent_parents.get(thread_id).is_some_and(|parent| state.stopped_parents.contains(parent));
            if parent_stopped {
                self.stop_subagent_turn(state, thread_id, turn_id);
            } else if !state.interrupted.contains(&turn_key(thread_id, turn_id)) {
                state.stopped_parents.remove(thread_id);
            }
            return;
        }
        if method != "item/started" && method != "item/completed" {
            return;
        }
        let Some(item) = params.get("item") else { return };
        let children: Vec<String> = match str_at(item, "type") {
            Some("collabAgentToolCall") if str_at(item, "tool").is_some_and(|tool| SUBAGENT_OWNER_TOOLS.contains(&tool)) => item
                .get("receiverThreadIds")
                .and_then(Value::as_array)
                .map(|ids| ids.iter().filter_map(Value::as_str).map(str::to_owned).collect())
                .unwrap_or_default(),
            Some("subAgentActivity") => str_at(item, "agentThreadId").map(|id| vec![id.to_owned()]).unwrap_or_default(),
            _ => vec![],
        };
        for child in children {
            if state.subagent_parents.get(&child).map(String::as_str) == Some(thread_id) || Self::is_subagent_of(state, thread_id, &child) {
                continue;
            }
            state.subagent_parents.insert(child.clone(), thread_id.to_owned());
            if state.stopped_parents.contains(thread_id) {
                self.stop_subagent(state, &child);
            }
        }
    }

    fn is_subagent_of(state: &State, thread_id: &str, ancestor: &str) -> bool {
        let mut current = Some(thread_id);
        let mut hops = 0;
        while let Some(id) = current {
            if id == ancestor {
                return true;
            }
            hops += 1;
            if hops > 64 {
                return false;
            }
            current = state.subagent_parents.get(id).map(String::as_str);
        }
        false
    }

    fn stop_subagents_of(&self, state: &mut State, thread_id: &str) {
        state.stopped_parents.insert(thread_id.to_owned());
        let children: Vec<String> =
            state.subagent_parents.iter().filter(|(_, parent)| parent.as_str() == thread_id).map(|(child, _)| child.clone()).collect();
        for child in children {
            self.stop_subagent(state, &child);
        }
    }

    fn stop_subagent(&self, state: &mut State, thread_id: &str) {
        let turns: Vec<String> = state
            .live_turns
            .iter()
            .filter_map(|key| serde_json::from_str::<Vec<String>>(key).ok())
            .filter(|pair| pair.len() == 2 && pair[0] == thread_id)
            .map(|pair| pair[1].clone())
            .collect();
        for turn in turns {
            self.stop_subagent_turn(state, thread_id, &turn);
        }
        self.stop_subagents_of(state, thread_id);
    }

    fn stop_subagent_turn(&self, state: &mut State, thread_id: &str, turn_id: &str) {
        if state.interrupted.contains(&turn_key(thread_id, turn_id)) {
            return;
        }
        let client = self.clone();
        let (thread, turn) = (thread_id.to_owned(), turn_id.to_owned());
        tokio::spawn(async move {
            let _ = client.request("turn/interrupt", json!({ "threadId": thread, "turnId": turn })).await;
        });
    }

    /// After a timeout at the default length, ask the CLI something cheap. No answer means it
    /// is hung, so the process is replaced.
    fn check_answering(&self, peer: &RpcPeer) {
        let generation = {
            let mut state = self.inner.state.lock().unwrap();
            let Some(session) = state.session.as_ref() else { return };
            let (closed, generation) = (session.peer.is_closed(), session.generation);
            if state.probing || closed {
                return;
            }
            state.probing = true;
            generation
        };
        let (client, peer) = (self.clone(), peer.clone());
        tokio::spawn(async move {
            let probe = peer.request("config/read", json!({ "includeLayers": false }), client.inner.config.request_timeout).await;
            client.inner.state.lock().unwrap().probing = false;
            if matches!(probe, Err(RpcError::Timeout { .. })) {
                client.fail(generation, RpcError::Closed(UNRESPONSIVE_TEXT.into()));
            }
        });
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct HistoryFragment {
    pub turn_id: String,
    pub status: Option<String>,
    pub started_at: Option<f64>,
    pub item_offset: Option<usize>,
    pub items: Vec<Value>,
    pub complete: bool,
}

/// Port of `isTurnContextBlock`: text that starts with one of the blocks CodeBot injects before a turn.
pub fn is_turn_context_block(text: &str) -> bool {
    const STARTS: [&str; 9] = [
        "<codebot_saved_memories>",
        "<codebot_saved_memories_update>",
        "<codebot_section_teammates>",
        "<codebot_agent_instructions>",
        "<codebot_saved_logins>",
        "<codebot_turn_style>",
        "<codebot_steer>",
        "<codebot_background_wake>",
        "<codebot_session_reload>",
    ];
    STARTS.iter().any(|start| text.strip_prefix(start).is_some_and(|rest| rest.starts_with('\n')))
}

/// Removes injected turn-context blocks from a user message, keeping the last part.
fn strip_context_blocks(mut item: Value, is_block: &dyn Fn(&str) -> bool) -> Value {
    if str_at(&item, "type") == Some("userMessage")
        && let Some(content) = item.get_mut("content").and_then(Value::as_array_mut)
    {
        let last = content.len().saturating_sub(1);
        let mut index = 0;
        content.retain(|part| {
            let keep = index == last
                || !(str_at(part, "type") == Some("text") && str_at(part, "text").is_some_and(is_block));
            index += 1;
            keep
        });
    }
    item
}

fn process_exit_error(info: &ExitInfo) -> RpcError {
    // Exit with code 0 or a signal carries no crash detail (the TS client reports them plainly).
    let detail = if info.signal.is_some() || info.code == Some(0) { None } else { info.detail.clone() };
    RpcError::ProcessExit { message: info.message.clone(), detail }
}
