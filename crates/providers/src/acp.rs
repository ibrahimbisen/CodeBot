//! Agent Client Protocol client over stdio JSON-RPC 2.0 (the role of
//! `@agentclientprotocol/sdk`'s `ClientSideConnection` in `src/backend/acp-connection.ts` and
//! `acp-client.ts`). Decision: this speaks the wire protocol directly through [`RpcPeer`]
//! instead of depending on the `agent-client-protocol` crate, so Codex and ACP share one
//! transport and one set of process-supervision tests. Per-CLI quirks (flavors) stay in the
//! app layer and arrive as `extra_env`, `args`, and params.

use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::codex::ClientError;
use crate::process::{LAST_OUTPUT_WAIT, ProviderProcess, SpawnSpec, SpawnTarget, codex_environment, forward_then_exit, run_command, spawn_provider};
use crate::rpc::{Incoming, RpcError, RpcPeer};

pub const PROTOCOL_VERSION: u32 = 1;

/// The answer to a request sent with [`AcpClient::send_request`].
pub type Reply = oneshot::Receiver<Result<Value, RpcError>>;

/// Wait for a [`Reply`] for at most `timeout`.
pub async fn await_reply(reply: Reply, label: &str, method: &str, timeout: Duration) -> Result<Value, ClientError> {
    match tokio::time::timeout(timeout, reply).await {
        Ok(Ok(result)) => Ok(result?),
        Ok(Err(_)) => Err(RpcError::Closed("closed".into()).into()),
        Err(_) => Err(RpcError::Timeout { provider: label.to_string(), method: method.into() }.into()),
    }
}

#[derive(Debug, Clone)]
pub struct AcpConfig {
    pub executable: String,
    pub args: Vec<String>,
    pub extra_env: Vec<(String, String)>,
    pub label: String,
    pub request_timeout: Duration,
    /// The executable and arguments are final (already confined or rewritten); `Some(windows verbatim arguments)`.
    pub prepared: Option<bool>,
}

#[derive(Debug, Clone)]
pub enum AcpEvent {
    /// `session/update` notification. `update` is the `update` object.
    Update { session_id: String, update: Value },
    /// Any agent request. `session/request_permission` is answered with [`AcpClient::answer_permission`].
    Request { id: Value, method: String, params: Value },
    Notification { method: String, params: Value },
    Diagnostic(String),
    Exit { message: String, detail: Option<String> },
}

impl AcpEvent {
    pub fn to_trace(&self) -> Value {
        match self {
            AcpEvent::Update { session_id, update } => json!({ "event": "update", "sessionId": session_id, "update": update }),
            AcpEvent::Request { method, params, .. } => json!({ "event": "request", "method": method, "params": params }),
            AcpEvent::Notification { method, params } => json!({ "event": "notification", "method": method, "params": params }),
            AcpEvent::Diagnostic(text) => json!({ "event": "diagnostic", "message": text }),
            AcpEvent::Exit { message, detail } => json!({ "event": "exit", "message": message, "detail": detail }),
        }
    }
}

pub const NOT_RUNNING: &str = "ACP client is not running.";

pub fn with_detail(message: &str, detail: Option<&str>) -> String {
    match detail.map(str::trim).filter(|detail| !detail.is_empty()) {
        Some(detail) => format!("{message} {detail}"),
        None => message.to_string(),
    }
}

struct Session {
    generation: u64,
    peer: RpcPeer,
    process: Option<Arc<ProviderProcess>>,
    /// Asks the pump to forward everything the peer already received (see [`AcpClient::barrier`]).
    barrier: mpsc::UnboundedSender<oneshot::Sender<()>>,
}

type Begun = (u64, mpsc::UnboundedReceiver<oneshot::Sender<()>>, Option<Session>);

#[derive(Default)]
struct State {
    session: Option<Session>,
    generation: u64,
    stopping: bool,
    ended: Option<String>,
}

struct Inner {
    config: AcpConfig,
    cause_line: Option<fn(&str) -> bool>,
    state: Mutex<State>,
    events: mpsc::UnboundedSender<AcpEvent>,
    last_output: Arc<Mutex<Instant>>,
}

/// The output of the agent, with the time of its last bytes (`#lastOutputAt`).
struct Heard<R> {
    reader: R,
    at: Arc<Mutex<Instant>>,
}

impl<R: AsyncRead + Unpin> AsyncRead for Heard<R> {
    fn poll_read(mut self: Pin<&mut Self>, context: &mut Context<'_>, buffer: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        let before = buffer.filled().len();
        let result = Pin::new(&mut self.reader).poll_read(context, buffer);
        if buffer.filled().len() > before {
            *self.at.lock().unwrap() = Instant::now();
        }
        result
    }
}

#[derive(Clone)]
pub struct AcpClient {
    inner: Arc<Inner>,
}

impl AcpClient {
    pub fn new(config: AcpConfig) -> (AcpClient, mpsc::UnboundedReceiver<AcpEvent>) {
        Self::with_cause_line(config, None)
    }

    /// `new AcpConnection({ causeLine })`: the first stderr line that `cause_line` accepts is the exit detail when the
    /// agent wrote no crash line.
    pub fn with_cause_line(
        config: AcpConfig,
        cause_line: Option<fn(&str) -> bool>,
    ) -> (AcpClient, mpsc::UnboundedReceiver<AcpEvent>) {
        let (events, rx) = mpsc::unbounded_channel();
        let last_output = Arc::new(Mutex::new(Instant::now()));
        (AcpClient { inner: Arc::new(Inner { config, cause_line, state: Mutex::new(State::default()), events, last_output }) }, rx)
    }

    /// `lastOutputAt`: when the agent last wrote anything.
    pub fn last_output(&self) -> Instant {
        *self.inner.last_output.lock().unwrap()
    }

    fn heard<R>(&self, reader: R) -> Heard<R> {
        Heard { reader, at: Arc::clone(&self.inner.last_output) }
    }

    pub fn pid(&self) -> Option<u32> {
        self.inner.state.lock().unwrap().session.as_ref().and_then(|session| session.process.as_ref()).and_then(|process| process.pid)
    }

    pub fn running(&self) -> bool {
        self.inner.state.lock().unwrap().session.as_ref().is_some_and(|session| !session.peer.is_closed())
    }

    pub fn start(&self) -> Result<(), ClientError> {
        if self.running() {
            return Ok(());
        }
        self.launch(false).map(|_| ())
    }

    /// A new process in place of the running one, whose end is not announced. The caller starts the protocol again.
    pub async fn restart(&self) -> Result<(), ClientError> {
        if let Some(old) = self.launch(true)? {
            old.peer.abort(RpcError::Closed("ACP process stopped.".into()));
            if let Some(process) = old.process {
                process.stop().await;
            }
        }
        Ok(())
    }

    /// Starts a process. The answer is the session before it.
    fn launch(&self, again: bool) -> Result<Option<Session>, ClientError> {
        let config = &self.inner.config;
        let spec = SpawnSpec {
            executable: config.executable.clone(),
            args: config.args.clone(),
            env: codex_environment(codebot_bridge::process::environment(), &config.extra_env),
            cwd: None,
            prepared: config.prepared,
            label: config.label.clone(),
            cause_line: self.inner.cause_line,
        };
        let spawned = spawn_provider(&spec)
            .map_err(|error| ClientError::NotRunning(format!("{} could not start: {error}", config.label)))?;
        let process = Arc::new(spawned.process);
        let (peer, incoming) = RpcPeer::jsonrpc2(&config.label, self.heard(spawned.stdout), spawned.stdin);
        let Some((generation, barrier, old)) = self.begin(peer.clone(), Some(process.clone()), again) else {
            peer.abort(RpcError::Closed("ACP process stopped.".into()));
            tokio::spawn(async move { process.stop().await });
            return Err(self.not_running());
        };
        let reading = self.pump(generation, incoming, barrier);
        let events = self.inner.events.clone();
        let client = self.clone();
        forward_then_exit(
            process,
            spawned.diagnostics,
            move |message| {
                let _ = events.send(AcpEvent::Diagnostic(message));
            },
            move |info| {
                let ended = with_detail(&info.message, info.detail.as_deref());
                let detail = if info.signal.is_some() || info.code == Some(0) { None } else { info.detail.clone() };
                tokio::spawn(async move {
                    let _ = tokio::time::timeout(LAST_OUTPUT_WAIT, reading).await;
                    client.fail(generation, RpcError::ProcessExit { message: info.message, detail }, ended);
                });
            },
        );
        Ok(old)
    }

    pub fn attach<R, W>(&self, reader: R, writer: W)
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (peer, incoming) = RpcPeer::jsonrpc2(&self.inner.config.label, self.heard(reader), writer);
        if let Some((generation, barrier, _)) = self.begin(peer, None, false) {
            self.pump(generation, incoming, barrier);
        }
    }

    /// The new session, with the one before it. `again`: only while the client runs.
    fn begin(&self, peer: RpcPeer, process: Option<Arc<ProviderProcess>>, again: bool) -> Option<Begun> {
        let mut state = self.inner.state.lock().unwrap();
        if again && (state.stopping || state.session.is_none()) {
            return None;
        }
        state.stopping = false;
        state.ended = None;
        state.generation += 1;
        let generation = state.generation;
        let (barrier_tx, barrier_rx) = mpsc::unbounded_channel();
        let old = state.session.replace(Session { generation, peer, process, barrier: barrier_tx });
        Some((generation, barrier_rx, old))
    }

    /// Resolves once every message the agent sent before now has been put on the event channel.
    /// A prompt answer can overtake the `session/update`s before it (the answer resolves in the
    /// reader, the updates travel through the pump); call this after a request returns, before
    /// treating its updates as complete.
    pub async fn barrier(&self) {
        let sender = self.inner.state.lock().unwrap().session.as_ref().map(|s| s.barrier.clone());
        let Some(sender) = sender else { return };
        let (ack, done) = oneshot::channel();
        if sender.send(ack).is_ok() {
            let _ = done.await;
        }
    }

    fn pump(
        &self,
        generation: u64,
        mut incoming: mpsc::UnboundedReceiver<Incoming>,
        mut barrier: mpsc::UnboundedReceiver<oneshot::Sender<()>>,
    ) -> JoinHandle<()> {
        let client = self.clone();
        tokio::spawn(async move {
            loop {
                let message = tokio::select! {
                    biased;
                    Some(ack) = barrier.recv() => {
                        // Everything already received is in `incoming`: forward it, then answer.
                        while let Ok(message) = incoming.try_recv() {
                            if !client.forward(generation, message) {
                                break;
                            }
                        }
                        let _ = ack.send(());
                        continue;
                    }
                    message = incoming.recv() => message,
                };
                let Some(message) = message else { break };
                if !client.forward(generation, message) {
                    break;
                }
            }
        })
    }

    /// Turns one incoming message into an event; false when the pump must stop.
    fn forward(&self, generation: u64, message: Incoming) -> bool {
        let event = match message {
            Incoming::Notification { method, params } if method == "session/update" => AcpEvent::Update {
                session_id: params.get("sessionId").and_then(Value::as_str).unwrap_or_default().to_owned(),
                update: params.get("update").cloned().unwrap_or(Value::Null),
            },
            Incoming::Notification { method, params } => AcpEvent::Notification { method, params },
            Incoming::Request { id, method, params } => AcpEvent::Request { id, method, params },
            Incoming::Closed(reason) => {
                if reason != "closed" || self.process_of(generation).is_none() {
                    self.fail(generation, RpcError::Closed(reason.clone()), reason);
                }
                return false;
            }
        };
        if !self.is_current(generation) {
            return false;
        }
        let _ = self.inner.events.send(event);
        true
    }

    fn is_current(&self, generation: u64) -> bool {
        self.inner.state.lock().unwrap().session.as_ref().map(|session| session.generation) == Some(generation)
    }

    fn process_of(&self, generation: u64) -> Option<Arc<ProviderProcess>> {
        let state = self.inner.state.lock().unwrap();
        state.session.as_ref().filter(|session| session.generation == generation).and_then(|session| session.process.clone())
    }

    fn fail(&self, generation: u64, error: RpcError, ended: String) {
        let (session, announce) = {
            let mut state = self.inner.state.lock().unwrap();
            if state.session.as_ref().map(|session| session.generation) != Some(generation) {
                return;
            }
            state.ended = Some(ended);
            (state.session.take(), !state.stopping)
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
            let _ = self.inner.events.send(AcpEvent::Exit { message, detail });
        }
    }

    pub async fn stop(&self) {
        let session = {
            let mut state = self.inner.state.lock().unwrap();
            state.stopping = true;
            state.session.take()
        };
        let Some(session) = session else { return };
        session.peer.abort(RpcError::Closed("ACP process stopped.".into()));
        if let Some(process) = session.process {
            process.stop().await;
        }
    }

    /// The process runs (`running` of the TS client).
    pub fn is_running(&self) -> bool {
        self.peer().is_ok()
    }

    pub fn require_running(&self) -> Result<(), ClientError> {
        self.peer().map(drop)
    }

    fn peer(&self) -> Result<RpcPeer, ClientError> {
        let running = self.inner.state.lock().unwrap().session.as_ref().filter(|session| !session.peer.is_closed()).map(|session| session.peer.clone());
        running.ok_or_else(|| self.not_running())
    }

    fn not_running(&self) -> ClientError {
        let state = self.inner.state.lock().unwrap();
        let closing = || state.session.as_ref().and_then(|session| session.peer.closed_reason()).map(|reason| reason.to_string());
        let ended = state.ended.clone().or_else(closing);
        ClientError::NotRunning(with_detail(NOT_RUNNING, ended.as_deref()))
    }

    pub async fn request(&self, method: &str, params: Value) -> Result<Value, ClientError> {
        self.request_with_timeout(method, params, self.inner.config.request_timeout).await
    }

    pub async fn request_with_timeout(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, ClientError> {
        Ok(self.peer()?.request(method, params, timeout).await?)
    }

    /// Writes a request now and returns its reply channel (the line is on the wire when this returns,
    /// so the order of calls is the order on the wire). Await it with [`await_reply`].
    pub fn send_request(&self, method: &str, params: Value) -> Result<Reply, ClientError> {
        Ok(self.peer()?.send_request(method, params)?.1)
    }

    pub fn notify(&self, method: &str, params: Value) -> Result<(), ClientError> {
        Ok(self.peer()?.notify(method, params)?)
    }

    pub fn respond(&self, id: Value, result: Value) -> Result<(), ClientError> {
        Ok(self.peer()?.respond(id, result)?)
    }

    pub fn respond_error(&self, id: Value, code: i64, message: &str) -> Result<(), ClientError> {
        Ok(self.peer()?.respond_error(id, code, message)?)
    }

    // ----- ACP methods -----

    pub async fn initialize(&self, client_name: &str, version: &str) -> Result<Value, ClientError> {
        self.initialize_as(client_name, client_name, version).await
    }

    /// Same capabilities as the TS client (`acp-connection.ts`): no fs, no terminal, form
    /// elicitation, boolean config options.
    pub async fn initialize_as(&self, name: &str, title: &str, version: &str) -> Result<Value, ClientError> {
        self.initialize_with_meta(name, title, version, None, self.inner.config.request_timeout).await
    }

    /// [`Self::initialize_as`] with `clientCapabilities._meta` (OpenCode `childSessionUpdates`:
    /// `{"opencode/child-session-updates": true}`), within `limit`.
    pub async fn initialize_with_meta(&self, name: &str, title: &str, version: &str, meta: Option<Value>, limit: Duration) -> Result<Value, ClientError> {
        let mut capabilities = json!({
            "fs": { "readTextFile": false, "writeTextFile": false },
            "terminal": false,
            "elicitation": { "form": {} },
            "session": { "configOptions": { "boolean": {} } },
        });
        if let Some(meta) = meta {
            capabilities["_meta"] = meta;
        }
        self.request_with_timeout(
            "initialize",
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "clientCapabilities": capabilities,
                "clientInfo": { "name": name, "title": title, "version": version },
            }),
            limit,
        )
        .await
    }

    pub async fn authenticate(&self, method_id: &str) -> Result<Value, ClientError> {
        self.request("authenticate", json!({ "methodId": method_id })).await
    }

    pub async fn new_session(&self, cwd: &str, mcp_servers: Value) -> Result<String, ClientError> {
        let result = self.request("session/new", json!({ "cwd": cwd, "mcpServers": mcp_servers })).await?;
        result
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| ClientError::History("ACP session/new returned no sessionId.".into()))
    }

    /// Resume a stored session. The agent replays history as `session/update` events first.
    pub async fn load_session(&self, session_id: &str, cwd: &str, mcp_servers: Value) -> Result<Value, ClientError> {
        self.request("session/load", json!({ "sessionId": session_id, "cwd": cwd, "mcpServers": mcp_servers })).await
    }

    /// Resolves with the stop reason when the turn ends (`end_turn`, `cancelled`, ...).
    pub async fn prompt(&self, session_id: &str, text: &str, timeout: Duration) -> Result<String, ClientError> {
        let result = self
            .request_with_timeout(
                "session/prompt",
                json!({ "sessionId": session_id, "prompt": [{ "type": "text", "text": text }] }),
                timeout,
            )
            .await?;
        Ok(result.get("stopReason").and_then(Value::as_str).unwrap_or("end_turn").to_owned())
    }

    pub async fn run(&self, target: &SpawnTarget, timeout: Duration) -> Result<(), String> {
        let env = codex_environment(codebot_bridge::process::environment(), &self.inner.config.extra_env);
        run_command(target, &env, timeout).await
    }

    pub fn cancel(&self, session_id: &str) -> Result<(), ClientError> {
        self.notify("session/cancel", json!({ "sessionId": session_id }))
    }

    pub async fn set_config_option(&self, session_id: &str, config_id: &str, value: &str) -> Result<Value, ClientError> {
        self.request("session/set_config_option", json!({ "sessionId": session_id, "configId": config_id, "value": value })).await
    }

    pub async fn set_model(&self, session_id: &str, model_id: &str) -> Result<Value, ClientError> {
        self.request("session/set_model", json!({ "sessionId": session_id, "modelId": model_id })).await
    }

    /// Answers `session/request_permission`. `option_id: None` answers "cancelled".
    pub fn answer_permission(&self, id: Value, option_id: Option<&str>) -> Result<(), ClientError> {
        let outcome = match option_id {
            Some(option) => json!({ "outcome": "selected", "optionId": option }),
            None => json!({ "outcome": "cancelled" }),
        };
        self.respond(id, json!({ "outcome": outcome }))
    }
}
