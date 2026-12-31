//! `startStdioMcpRelay` of `src/backend/mcp-stdio-relay.ts`: a local HTTP MCP server per stdio MCP server, for
//! agents that take only HTTP servers (OpenCode, Antigravity). Each MCP session of the agent gets its own copy of the
//! stdio server; the relay passes the JSON-RPC lines both ways and can call a tool of the server for the app
//! ([`StdioMcpRelay::call_tool`]).
//!
//! The HTTP side is a hand port of the server half of the MCP SDK 1.32.1 (`StreamableHTTPServerTransport`, through
//! `WebStandardStreamableHTTPServerTransport`), with the options the relay uses: a session id per transport, SSE
//! answers (no JSON answers), no event store (no resumption), no DNS rebinding check, 15 s SSE keep-alive comments,
//! a 4 MiB body limit and 100 messages per batch. Same status codes, error bodies and header checks:
//! 401 (bearer token), 404 (unknown session), 406 (`Accept`), 415 (`Content-Type`), 413, 400 (JSON, JSON-RPC,
//! batch size, second initialize, missing session header, protocol version), 409 (second GET stream), 405.
//!
//! Like the TS relay, an initialize that the agent gave up on (it closed the request before the answer) does not
//! stop the server it started: the next initialize with the same protocol version and capabilities adopts it
//! (`adoptStartingServer`), and `on_start_abandoned` is told.
//!
//! The launch is already a spawn target (`cliSpawnTarget` of the caller: `.cmd` launchers run through `cmd.exe` on
//! Windows). On Unix the server runs in its own process group, which is ended when the server exits
//! (`endProcessGroupOnExit`) or is stopped (`stopServer`: SIGTERM, SIGKILL to the group after the grace).
use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use base64::Engine;
use bytes::Bytes;
use hyper::body::{Body, Frame, Incoming, SizeHint};
use hyper::header::HeaderValue;
use hyper::{Method, Request, Response, StatusCode};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use crate::client::SUPPORTED_PROTOCOL_VERSIONS;
use crate::probe::bounded_error;
use crate::schema::{call_tool_result, check};
use crate::texts::{Param, text, text_with};

/// `STOP_GRACE_MS`.
pub const STOP_GRACE: Duration = Duration::from_millis(2_000);
/// `OUTPUT_DRAIN_MS`.
pub const OUTPUT_DRAIN: Duration = Duration::from_millis(1_000);
/// `DEFAULT_SSE_KEEP_ALIVE_MS`.
pub const SSE_KEEP_ALIVE: Duration = Duration::from_millis(15_000);
/// `MCP_TOOL_CALL_TIMEOUT_MS`.
pub const MCP_TOOL_CALL_TIMEOUT: Duration = Duration::from_millis(5 * 60_000);
/// `GROUP_KILL_GRACE_MS` of `provider-process-group.ts`.
pub const GROUP_KILL_GRACE: Duration = Duration::from_millis(2_000);
/// `DEFAULT_MAX_REQUEST_BODY_SIZE`.
const MAX_REQUEST_BODY: usize = 4 * 1024 * 1024;
/// `MAX_BATCH_SIZE`.
const MAX_BATCH: usize = 100;
/// `STDIO_DEFAULT_MAX_BUFFER_SIZE` of the SDK's `ReadBuffer`.
const MAX_OUTPUT_BUFFER: usize = 10 * 1024 * 1024;
/// `ErrorCode.InternalError`.
const INTERNAL_ERROR: i64 = -32603;
/// `_standaloneSseStreamId` (`_GET_stream`); request streams count from 1.
const STANDALONE: u64 = 0;

/// The waits of the relay; tests shorten them.
#[derive(Debug, Clone)]
pub struct RelayTimings {
    pub stop_grace: Duration,
    pub output_drain: Duration,
    pub keep_alive: Duration,
    pub tool_call_timeout: Duration,
    pub group_kill_grace: Duration,
}

impl Default for RelayTimings {
    fn default() -> Self {
        RelayTimings {
            stop_grace: STOP_GRACE,
            output_drain: OUTPUT_DRAIN,
            keep_alive: SSE_KEEP_ALIVE,
            tool_call_timeout: MCP_TOOL_CALL_TIMEOUT,
            group_kill_grace: GROUP_KILL_GRACE,
        }
    }
}

fn system_variables() -> Vec<(&'static str, std::ffi::OsString)> {
    let names: &[&str] = if cfg!(windows) {
        &["HOMEDRIVE", "HOMEPATH", "LOGONSERVER", "PATH", "SYSTEMDRIVE", "SYSTEMROOT", "TEMP", "USERDOMAIN", "USERNAME", "USERPROFILE", "WINDIR"]
    } else {
        &[]
    };
    names.iter().filter_map(|name| std::env::var_os(name).map(|value| (*name, value))).collect()
}

/// `StdioMcpLaunch`, with the command already a spawn target.
#[derive(Clone)]
pub struct StdioMcpLaunch {
    pub command: String,
    pub args: Vec<String>,
    /// `windowsVerbatimArguments` of the spawn target (a `cmd.exe /d /s /c "..."` launcher).
    pub windows_verbatim: bool,
    /// The whole environment of the server (it does not inherit the app's).
    pub env: Vec<(String, String)>,
    pub cwd: String,
    /// `onStartAbandoned`: the agent closed an initialize before the server answered it.
    pub on_start_abandoned: Option<Arc<dyn Fn() + Send + Sync>>,
}

/// `RelayedMcpToolOutcome`: the checked `CallToolResult`, or an error text for the app.
#[derive(Debug, Clone, PartialEq)]
pub enum RelayedToolOutcome {
    Result(Value),
    Error(String),
}

/// A running relay (`StdioMcpRelay`).
pub struct StdioMcpRelay {
    pub url: String,
    pub token: String,
    shared: Arc<Shared>,
    accept: Mutex<Option<JoinHandle<()>>>,
}

struct Shared {
    launch: StdioMcpLaunch,
    timings: RelayTimings,
    expected: String,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    closing: bool,
    next_id: u64,
    sessions: HashMap<String, u64>,
    transports: HashMap<u64, Transport>,
    running: Vec<u64>,
    servers: HashMap<u64, Server>,
    starting: Option<u64>,
    abandoned: HashSet<u64>,
    connections: Vec<JoinHandle<()>>,
}

/// One `StreamableHTTPServerTransport` and the relay's `live` server of it.
#[derive(Default)]
struct Transport {
    session_id: Option<String>,
    initialized: bool,
    streams: HashMap<u64, SseStream>,
    request_streams: Vec<(String, u64)>,
    responses: HashMap<String, Value>,
    live: Option<u64>,
}

struct SseStream {
    sender: mpsc::UnboundedSender<Bytes>,
    keep_alive: Option<JoinHandle<()>>,
}

impl SseStream {
    fn cleanup(self) {
        if let Some(timer) = self.keep_alive {
            timer.abort();
        }
    }
}

struct Handshake {
    request: Value,
    reply: Value,
    client: String,
    answer: Option<Value>,
}

/// `ServerOutput`.
#[derive(Default)]
struct Output {
    transport: Option<u64>,
    pending: Vec<(String, Value)>,
    own: HashMap<String, oneshot::Sender<Option<Value>>>,
    handshake: Option<Handshake>,
}

impl Output {
    fn add_pending(&mut self, id: &Value) {
        let key = key_of(id);
        if !self.pending.iter().any(|(known, _)| *known == key) {
            self.pending.push((key, id.clone()));
        }
    }

    fn remove_pending(&mut self, id: &Value) {
        let key = key_of(id);
        self.pending.retain(|(known, _)| *known != key);
    }
}

/// `RunningServer`.
struct Server {
    stdin: Option<mpsc::UnboundedSender<Vec<u8>>>,
    writable: Arc<AtomicBool>,
    pid: Option<u32>,
    kill: Option<mpsc::UnboundedSender<()>>,
    exited: watch::Receiver<bool>,
    initialized: bool,
    output: Output,
}

impl Server {
    fn write(&self, message: &Value) {
        if let Some(stdin) = &self.stdin {
            let _ = stdin.send(serialize(message));
        }
    }

    fn stdin_writable(&self) -> bool {
        self.stdin.is_some() && self.writable.load(Ordering::SeqCst)
    }
}

type StopFuture = Pin<Box<dyn Future<Output = ()> + Send>>;

impl StdioMcpRelay {
    /// `startStdioMcpRelay`: listens on a free port of 127.0.0.1.
    pub async fn start(launch: StdioMcpLaunch, timings: RelayTimings) -> Result<StdioMcpRelay, String> {
        let token = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>());
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.map_err(|error| error.to_string())?;
        let port = listener.local_addr().map_err(|_| "The MCP server relay has no port.".to_string())?.port();
        let shared = Arc::new(Shared { launch, timings, expected: format!("Bearer {token}"), state: Mutex::new(State::default()) });
        let accept = {
            let shared = Arc::clone(&shared);
            tokio::spawn(async move {
                loop {
                    let Ok((stream, _)) = listener.accept().await else {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    };
                    let connection = {
                        let shared = Arc::clone(&shared);
                        tokio::spawn(async move {
                            let service = hyper::service::service_fn(move |request| {
                                let shared = Arc::clone(&shared);
                                async move { Ok::<_, Infallible>(handle(shared, request).await) }
                            });
                            let _ = hyper::server::conn::http1::Builder::new().serve_connection(Io(stream), service).await;
                        })
                    };
                    let mut state = shared.lock();
                    if state.closing {
                        connection.abort();
                        continue;
                    }
                    state.connections.retain(|known| !known.is_finished());
                    state.connections.push(connection);
                }
            })
        };
        Ok(StdioMcpRelay { url: format!("http://127.0.0.1:{port}/mcp"), token, shared, accept: Mutex::new(Some(accept)) })
    }

    /// `close`: stops taking requests, ends every session and stops every server.
    pub async fn close(&self) {
        if let Some(accept) = self.accept.lock().unwrap_or_else(PoisonError::into_inner).take() {
            accept.abort();
        }
        let stops = {
            let mut state = self.shared.lock();
            state.closing = true;
            for connection in state.connections.drain(..) {
                connection.abort();
            }
            let mut stops = Vec::new();
            let transports: Vec<u64> = state.transports.keys().copied().collect();
            for transport in transports {
                stops.extend(close_transport(&self.shared, &mut state, transport));
            }
            let servers: Vec<u64> = state.servers.keys().copied().collect();
            for server in servers {
                stops.extend(stop_server(&self.shared, &mut state, server));
            }
            stops
        };
        futures_util::future::join_all(stops).await;
    }

    /// `callTool`: a `tools/call` of the newest initialized server; `None` when there is none (or the relay closes).
    pub async fn call_tool(&self, name: &str, arguments: &Value) -> Option<RelayedToolOutcome> {
        let id = format!("codebot-{}", hex(&rand::random::<[u8; 12]>()));
        let key = key_of(&json!(id));
        let (sender, answer) = oneshot::channel();
        let target = {
            let mut state = self.shared.lock();
            if state.closing {
                return None;
            }
            let target = state.running.iter().rev().copied().find(|server| state.servers.get(server).is_some_and(|s| s.initialized && s.stdin_writable()))?;
            let server = state.servers.get_mut(&target)?;
            server.output.own.insert(key.clone(), sender);
            server.write(&json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": name, "arguments": arguments}}));
            target
        };
        let mut cancel = CancelCall { shared: Arc::clone(&self.shared), server: target, key, id: json!(id), armed: true };
        let outcome = match tokio::time::timeout(self.shared.timings.tool_call_timeout, answer).await {
            Ok(answer) => {
                cancel.armed = false;
                relayed_outcome(answer.unwrap_or(None))
            }
            Err(_) => {
                drop(cancel);
                let seconds = MCP_TOOL_CALL_TIMEOUT.as_secs_f64().max(self.shared.timings.tool_call_timeout.as_secs_f64().min(MCP_TOOL_CALL_TIMEOUT.as_secs_f64()));
                RelayedToolOutcome::Error(text_with("error.backend.mcpServerNoAnswer", &[("seconds", Param::Number(seconds))]))
            }
        };
        Some(outcome)
    }
}

impl Drop for StdioMcpRelay {
    fn drop(&mut self) {
        if let Some(accept) = self.accept.lock().unwrap_or_else(PoisonError::into_inner).take() {
            accept.abort();
        }
    }
}

/// The abort of a `callTool` (cancelled or timed out): `notifications/cancelled` when the call is still open.
struct CancelCall {
    shared: Arc<Shared>,
    server: u64,
    key: String,
    id: Value,
    armed: bool,
}

impl Drop for CancelCall {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut state = self.shared.lock();
        if let Some(server) = state.servers.get_mut(&self.server)
            && server.output.own.remove(&self.key).is_some()
        {
            server.write(&json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": self.id}}));
        }
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl State {
    fn next(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }
}

// ----- the HTTP side (`handle` of the relay) -----

async fn handle(shared: Arc<Shared>, request: Request<Incoming>) -> Response<RelayBody> {
    let authorized = request.headers().get("authorization").map(HeaderValue::as_bytes).unwrap_or_default();
    if !same_bytes(authorized, shared.expected.as_bytes()) {
        return empty(StatusCode::UNAUTHORIZED);
    }
    let (parts, body) = request.into_parts();
    let session = header(&parts.headers, "mcp-session-id");
    let (transport, fresh) = {
        let mut state = shared.lock();
        match &session {
            Some(id) => match state.sessions.get(id) {
                Some(transport) => (*transport, false),
                None => {
                    drop(state);
                    let body = json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32001, "message": "Session not found"}});
                    return json_response(StatusCode::NOT_FOUND, &body, &[]);
                }
            },
            None => {
                let id = state.next();
                state.transports.insert(id, Transport::default());
                (id, true)
            }
        }
    };
    let mut response = transport_request(&shared, transport, &parts, body).await;
    if fresh {
        let mut state = shared.lock();
        let unnamed = state.transports.get(&transport).is_some_and(|t| t.session_id.is_none());
        if unnamed {
            let stops = close_transport(&shared, &mut state, transport);
            drop(state);
            spawn_all(stops);
        }
        if let Some(stream) = response.body_mut().stream.as_ref()
            && !stream.is_closed()
        {
            response.body_mut().guard = Some(AbandonGuard { shared: Arc::clone(&shared), transport });
        }
    }
    response
}

/// `handleRequest` of the SDK transport.
async fn transport_request(shared: &Arc<Shared>, transport: u64, parts: &hyper::http::request::Parts, body: Incoming) -> Response<RelayBody> {
    if !shared.lock().transports.contains_key(&transport) {
        return sdk_error(StatusCode::NOT_FOUND, -32001, "Session not found", &[]);
    }
    match parts.method {
        Method::POST => post(shared, transport, parts, body).await,
        Method::GET => get(shared, transport, parts),
        Method::DELETE => delete(shared, transport, parts),
        _ => sdk_error(StatusCode::METHOD_NOT_ALLOWED, -32000, "Method not allowed.", &[("allow", "GET, POST, DELETE")]),
    }
}

async fn post(shared: &Arc<Shared>, transport: u64, parts: &hyper::http::request::Parts, body: Incoming) -> Response<RelayBody> {
    let accept = header(&parts.headers, "accept").unwrap_or_default();
    if !accept.contains("application/json") || !accept.contains("text/event-stream") {
        return sdk_error(StatusCode::NOT_ACCEPTABLE, -32000, "Not Acceptable: Client must accept both application/json and text/event-stream", &[]);
    }
    if !is_json_content_type(header(&parts.headers, "content-type").as_deref()) {
        return sdk_error(StatusCode::UNSUPPORTED_MEDIA_TYPE, -32000, "Unsupported Media Type: Content-Type must be application/json", &[]);
    }
    let too_large = format!("Payload Too Large: Request body must not exceed {MAX_REQUEST_BODY} bytes");
    let declared = header(&parts.headers, "content-length").and_then(|length| length.trim().parse::<f64>().ok());
    if declared.is_some_and(|length| length > MAX_REQUEST_BODY as f64) {
        return sdk_error(StatusCode::PAYLOAD_TOO_LARGE, -32000, &too_large, &[]);
    }
    let Some(bytes) = read_body(body, MAX_REQUEST_BODY).await else {
        return sdk_error(StatusCode::PAYLOAD_TOO_LARGE, -32000, &too_large, &[]);
    };
    let Ok(raw) = serde_json::from_str::<Value>(&String::from_utf8_lossy(&bytes)) else {
        return sdk_error(StatusCode::BAD_REQUEST, -32700, "Parse error: Invalid JSON", &[]);
    };
    if raw.as_array().is_some_and(|batch| batch.len() > MAX_BATCH) {
        return sdk_error(StatusCode::BAD_REQUEST, -32600, &format!("Invalid Request: Batch must not exceed {MAX_BATCH} messages"), &[]);
    }
    let messages: Vec<Value> = match raw {
        Value::Array(batch) => batch,
        single => vec![single],
    };
    if !messages.iter().all(|message| kind_of(message).is_some()) {
        return sdk_error(StatusCode::BAD_REQUEST, -32700, "Parse error: Invalid JSON-RPC message", &[]);
    }
    let mut state = shared.lock();
    if !state.transports.contains_key(&transport) {
        return sdk_error(StatusCode::NOT_FOUND, -32001, "Session not found", &[]);
    }
    let initialization = messages.iter().any(is_initialize_request);
    if initialization {
        let known = &state.transports[&transport];
        if known.initialized && known.session_id.is_some() {
            return sdk_error(StatusCode::BAD_REQUEST, -32600, "Invalid Request: Server already initialized", &[]);
        }
        if messages.len() > 1 {
            return sdk_error(StatusCode::BAD_REQUEST, -32600, "Invalid Request: Only one initialization request is allowed", &[]);
        }
        let session = hex(&rand::random::<[u8; 16]>());
        if let Some(known) = state.transports.get_mut(&transport) {
            known.session_id = Some(session.clone());
            known.initialized = true;
        }
        state.sessions.insert(session, transport);
    } else if let Some(error) = validate_session(&state.transports[&transport], parts).or_else(|| validate_protocol_version(parts)) {
        return error;
    }
    if !messages.iter().any(|message| kind_of(message) == Some(Kind::Request)) {
        let mut stops = Vec::new();
        for message in messages {
            stops.extend(relay_message(shared, &mut state, transport, message));
        }
        drop(state);
        spawn_all(stops);
        return empty(StatusCode::ACCEPTED);
    }
    let stream = state.next();
    let (sender, receiver) = mpsc::unbounded_channel();
    let session = state.transports[&transport].session_id.clone();
    if let Some(known) = state.transports.get_mut(&transport) {
        known.streams.insert(stream, SseStream { sender, keep_alive: None });
        for message in &messages {
            if kind_of(message) == Some(Kind::Request) {
                let key = key_of(&message["id"]);
                known.request_streams.retain(|(id, _)| *id != key);
                known.request_streams.push((key, stream));
            }
        }
    }
    let mut stops = Vec::new();
    for message in messages {
        stops.extend(relay_message(shared, &mut state, transport, message));
    }
    arm_keep_alive(shared, &mut state, transport, stream);
    drop(state);
    spawn_all(stops);
    sse_response(receiver, session)
}

fn get(shared: &Arc<Shared>, transport: u64, parts: &hyper::http::request::Parts) -> Response<RelayBody> {
    if !header(&parts.headers, "accept").unwrap_or_default().contains("text/event-stream") {
        return sdk_error(StatusCode::NOT_ACCEPTABLE, -32000, "Not Acceptable: Client must accept text/event-stream", &[]);
    }
    let mut state = shared.lock();
    let Some(known) = state.transports.get_mut(&transport) else {
        return sdk_error(StatusCode::NOT_FOUND, -32001, "Session not found", &[]);
    };
    if let Some(error) = validate_session(known, parts).or_else(|| validate_protocol_version(parts)) {
        return error;
    }
    if known.streams.contains_key(&STANDALONE) {
        return sdk_error(StatusCode::CONFLICT, -32000, "Conflict: Only one SSE stream is allowed per session", &[]);
    }
    let (sender, receiver) = mpsc::unbounded_channel();
    known.streams.insert(STANDALONE, SseStream { sender, keep_alive: None });
    let session = known.session_id.clone();
    arm_keep_alive(shared, &mut state, transport, STANDALONE);
    sse_response(receiver, session)
}

fn delete(shared: &Arc<Shared>, transport: u64, parts: &hyper::http::request::Parts) -> Response<RelayBody> {
    let mut state = shared.lock();
    let Some(known) = state.transports.get(&transport) else {
        return sdk_error(StatusCode::NOT_FOUND, -32001, "Session not found", &[]);
    };
    if let Some(error) = validate_session(known, parts).or_else(|| validate_protocol_version(parts)) {
        return error;
    }
    let stops = close_transport(shared, &mut state, transport);
    drop(state);
    spawn_all(stops);
    empty(StatusCode::OK)
}

fn validate_session(transport: &Transport, parts: &hyper::http::request::Parts) -> Option<Response<RelayBody>> {
    if !transport.initialized {
        return Some(sdk_error(StatusCode::BAD_REQUEST, -32000, "Bad Request: Server not initialized", &[]));
    }
    let Some(session) = header(&parts.headers, "mcp-session-id").filter(|id| !id.is_empty()) else {
        return Some(sdk_error(StatusCode::BAD_REQUEST, -32000, "Bad Request: Mcp-Session-Id header is required", &[]));
    };
    (transport.session_id.as_deref() != Some(session.as_str())).then(|| sdk_error(StatusCode::NOT_FOUND, -32001, "Session not found", &[]))
}

fn validate_protocol_version(parts: &hyper::http::request::Parts) -> Option<Response<RelayBody>> {
    let version = header(&parts.headers, "mcp-protocol-version")?;
    if SUPPORTED_PROTOCOL_VERSIONS.contains(&version.as_str()) {
        return None;
    }
    let message = format!("Bad Request: Unsupported protocol version: {version} (supported versions: {})", SUPPORTED_PROTOCOL_VERSIONS.join(", "));
    Some(sdk_error(StatusCode::BAD_REQUEST, -32000, &message, &[]))
}

/// `startKeepAlive`: an SSE comment every `keep_alive` while the stream is open.
fn arm_keep_alive(shared: &Arc<Shared>, state: &mut State, transport: u64, stream: u64) {
    let every = shared.timings.keep_alive;
    let Some(known) = state.transports.get_mut(&transport).and_then(|t| t.streams.get_mut(&stream)) else { return };
    if every.is_zero() {
        return;
    }
    let sender = known.sender.downgrade();
    known.keep_alive = Some(tokio::spawn(async move {
        let mut ticks = tokio::time::interval_at(tokio::time::Instant::now() + every, every);
        loop {
            ticks.tick().await;
            let Some(sender) = sender.upgrade() else { return };
            if sender.send(Bytes::from_static(b": keepalive\n\n")).is_err() {
                return;
            }
        }
    }));
}

/// `send` of the SDK transport (no related request id: answers go to their request's stream, the rest to the GET
/// stream). `Err` where the SDK throws (the relay ignores it).
fn send(state: &mut State, transport: u64, message: &Value) -> Result<(), ()> {
    let known = state.transports.get_mut(&transport).ok_or(())?;
    let kind = kind_of(message);
    let response = matches!(kind, Some(Kind::Result | Kind::Error));
    let Some(id) = message.get("id").filter(|_| response) else {
        if response {
            return Err(());
        }
        if let Some(stream) = known.streams.get(&STANDALONE) {
            let _ = stream.sender.send(sse_event(message));
        }
        return Ok(());
    };
    let key = key_of(id);
    let stream_id = known.request_streams.iter().find(|(known, _)| *known == key).map(|(_, stream)| *stream).ok_or(())?;
    if let Some(stream) = known.streams.get(&stream_id) {
        let _ = stream.sender.send(sse_event(message));
    }
    known.responses.insert(key, message.clone());
    let related: Vec<String> = known.request_streams.iter().filter(|(_, stream)| *stream == stream_id).map(|(id, _)| id.clone()).collect();
    if !related.iter().all(|id| known.responses.contains_key(id)) {
        return Ok(());
    }
    for id in &related {
        known.responses.remove(id);
    }
    known.request_streams.retain(|(_, stream)| *stream != stream_id);
    match known.streams.remove(&stream_id) {
        Some(stream) => {
            stream.cleanup();
            Ok(())
        }
        None => Err(()),
    }
}

/// `close` of the SDK transport, then the relay's `onclose`. Returns the stops to run.
fn close_transport(shared: &Arc<Shared>, state: &mut State, transport: u64) -> Vec<StopFuture> {
    let Some(known) = state.transports.remove(&transport) else { return Vec::new() };
    for (_, stream) in known.streams {
        stream.cleanup();
    }
    if let Some(session) = &known.session_id {
        state.sessions.remove(session);
    }
    let Some(live) = known.live else { return Vec::new() };
    if state.servers.get(&live).and_then(|server| server.output.transport) != Some(transport) {
        return Vec::new();
    }
    if state.abandoned.contains(&transport) && keep_starting(state, live) {
        return Vec::new();
    }
    stop_server(shared, state, live).into_iter().collect()
}

// ----- the relay (`open`'s `onmessage`, `adoptStartingServer`, `keepStarting`) -----

fn relay_message(shared: &Arc<Shared>, state: &mut State, transport: u64, message: Value) -> Vec<StopFuture> {
    let request = kind_of(&message) == Some(Kind::Request);
    let initialize = request && message["method"] == "initialize";
    let mut stops = Vec::new();
    let mut live = state.transports.get(&transport).and_then(|known| known.live);
    if live.is_none() && initialize {
        let (adopted, stopped) = adopt_starting_server(shared, state, transport, &message);
        stops.extend(stopped);
        if let Some(adopted) = adopted {
            if let Some(known) = state.transports.get_mut(&transport) {
                known.live = Some(adopted);
            }
            return stops;
        }
    }
    let live = match live.take() {
        Some(live) => live,
        None => {
            let started = launch_server(shared, state, transport);
            if let Some(known) = state.transports.get_mut(&transport) {
                known.live = Some(started);
            }
            started
        }
    };
    let Some(server) = state.servers.get_mut(&live) else { return stops };
    if request {
        server.output.add_pending(&message["id"]);
    }
    if initialize && server.output.handshake.is_none() {
        server.output.handshake = Some(Handshake {
            request: message["id"].clone(),
            reply: message["id"].clone(),
            client: handshake_client(&message),
            answer: None,
        });
    }
    if kind_of(&message) == Some(Kind::Notification) && message["method"] == "notifications/initialized" {
        server.initialized = true;
    }
    server.write(&message);
    stops
}

fn adopt_starting_server(shared: &Arc<Shared>, state: &mut State, transport: u64, request: &Value) -> (Option<u64>, Vec<StopFuture>) {
    let Some(entry) = state.starting else { return (None, Vec::new()) };
    let matches = state
        .servers
        .get(&entry)
        .and_then(|server| server.output.handshake.as_ref())
        .is_some_and(|handshake| handshake.client == handshake_client(request));
    if !matches {
        return (None, Vec::new());
    }
    state.starting = None;
    let failed = state.servers[&entry].output.handshake.as_ref().and_then(|h| h.answer.as_ref()).is_some_and(|answer| kind_of(answer) == Some(Kind::Error));
    if failed {
        return (None, stop_server(shared, state, entry).into_iter().collect());
    }
    let answer = {
        let server = state.servers.get_mut(&entry).expect("checked above");
        server.output.transport = Some(transport);
        let handshake = server.output.handshake.as_mut().expect("checked above");
        handshake.reply = request["id"].clone();
        let answer = handshake.answer.clone();
        if answer.is_none() {
            server.output.add_pending(&request["id"]);
        }
        answer
    };
    if let Some(mut answer) = answer {
        answer["id"] = request["id"].clone();
        let _ = send(state, transport, &answer);
    }
    (Some(entry), Vec::new())
}

fn keep_starting(state: &mut State, entry: u64) -> bool {
    if state.starting.is_some() || !state.running.contains(&entry) {
        return false;
    }
    let Some(server) = state.servers.get_mut(&entry) else { return false };
    if server.output.handshake.is_none() {
        return false;
    }
    server.output.transport = None;
    server.output.pending.clear();
    state.starting = Some(entry);
    true
}

/// `handshakeClient`: `JSON.stringify([protocolVersion, capabilities])` of an initialize.
fn handshake_client(request: &Value) -> String {
    let params = request.get("params");
    let field = |name: &str| params.and_then(|params| params.get(name)).cloned().unwrap_or(Value::Null);
    json!([field("protocolVersion"), field("capabilities")]).to_string()
}

// ----- the stdio server (`launchServer`, `startServer`, `stopServer`) -----

fn launch_server(shared: &Arc<Shared>, state: &mut State, transport: u64) -> u64 {
    let id = state.next();
    let launch = &shared.launch;
    let mut command = tokio::process::Command::new(&launch.command);
    #[cfg(windows)]
    {
        if launch.windows_verbatim {
            for argument in &launch.args {
                command.raw_arg(argument);
            }
        } else {
            command.args(&launch.args);
        }
        command.creation_flags(0x0800_0000);
    }
    #[cfg(not(windows))]
    {
        let _ = launch.windows_verbatim;
        command.args(&launch.args);
        command.process_group(0);
    }
    command
        .env_clear()
        .envs(system_variables())
        .envs(launch.env.iter().map(|(name, value)| (name.as_str(), value.as_str())))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    if !launch.cwd.is_empty() {
        command.current_dir(&launch.cwd);
    }
    let (exited_tx, exited) = watch::channel(false);
    let writable = Arc::new(AtomicBool::new(false));
    let mut server = Server {
        stdin: None,
        writable: Arc::clone(&writable),
        pid: None,
        kill: None,
        exited,
        initialized: false,
        output: Output { transport: Some(transport), ..Output::default() },
    };
    match command.spawn() {
        Ok(mut child) => {
            server.pid = child.id();
            let (stdin_tx, mut stdin_rx) = mpsc::unbounded_channel::<Vec<u8>>();
            server.stdin = Some(stdin_tx);
            if let Some(mut stdin) = child.stdin.take() {
                writable.store(true, Ordering::SeqCst);
                let writable = Arc::clone(&writable);
                tokio::spawn(async move {
                    while let Some(line) = stdin_rx.recv().await {
                        if stdin.write_all(&line).await.is_err() || stdin.flush().await.is_err() {
                            break;
                        }
                    }
                    writable.store(false, Ordering::SeqCst);
                });
            }
            let (kill_tx, kill_rx) = mpsc::unbounded_channel();
            server.kill = Some(kill_tx);
            let (eof_tx, eof) = watch::channel(false);
            if let Some(stdout) = child.stdout.take() {
                tokio::spawn(read_output(Arc::clone(shared), id, stdout, eof_tx));
            } else {
                let _ = eof_tx.send(true);
            }
            tokio::spawn(wait_server(Arc::clone(shared), id, child, kill_rx, exited_tx, eof));
        }
        Err(_) => {
            // Node emits the spawn `error` later: the server is forgotten and its calls end then.
            let _ = exited_tx.send(true);
            let shared = Arc::clone(shared);
            tokio::spawn(async move {
                tokio::task::yield_now().await;
                let stops = {
                    let mut state = shared.lock();
                    forget(&mut state, id);
                    end(&shared, &mut state, id)
                };
                spawn_all(stops);
            });
        }
    }
    state.servers.insert(id, server);
    state.running.push(id);
    id
}

/// The `data` of the server's stdout: one JSON-RPC message per line (the SDK's `ReadBuffer`).
async fn read_output(shared: Arc<Shared>, id: u64, mut stdout: tokio::process::ChildStdout, eof: watch::Sender<bool>) {
    let mut buffer: Vec<u8> = Vec::new();
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let read = match stdout.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(read) => read,
        };
        if buffer.len() + read > MAX_OUTPUT_BUFFER {
            let stops = {
                let mut state = shared.lock();
                end(&shared, &mut state, id)
            };
            spawn_all(stops);
            continue;
        }
        buffer.extend_from_slice(&chunk[..read]);
        while let Some(at) = buffer.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = buffer.drain(..=at).collect();
            let text = String::from_utf8_lossy(&line[..line.len() - 1]).into_owned();
            let text = text.strip_suffix('\r').unwrap_or(&text);
            let Ok(message) = serde_json::from_str::<Value>(text) else { continue };
            if kind_of(&message).is_none() {
                continue;
            }
            let stops = {
                let mut state = shared.lock();
                server_message(&shared, &mut state, id, message)
            };
            spawn_all(stops);
        }
    }
    let _ = eof.send(true);
}

/// One message of the server: an answer to the app's own call, the handshake answer, or a message for the agent.
fn server_message(shared: &Arc<Shared>, state: &mut State, id: u64, message: Value) -> Vec<StopFuture> {
    let Some(server) = state.servers.get_mut(&id) else { return Vec::new() };
    let response = matches!(kind_of(&message), Some(Kind::Result | Kind::Error));
    if response && let Some(answer_id) = message.get("id").cloned() {
        if let Some(own) = server.output.own.remove(&key_of(&answer_id)) {
            let _ = own.send(Some(message));
            return Vec::new();
        }
        server.output.remove_pending(&answer_id);
        let handshake = server.output.handshake.as_mut().filter(|h| h.answer.is_none() && h.request == answer_id);
        if let Some(handshake) = handshake {
            handshake.answer = Some(message.clone());
            let reply = handshake.reply.clone();
            server.output.remove_pending(&reply);
            let transport = server.output.transport;
            if let Some(transport) = transport {
                let mut answer = message;
                answer["id"] = reply;
                let _ = send(state, transport, &answer);
            }
            return Vec::new();
        }
    }
    let _ = shared;
    if let Some(transport) = server.output.transport {
        let _ = send(state, transport, &message);
    }
    Vec::new()
}

/// Waits for the server's exit (or kills it on request), then `forget`, `endProcessGroupOnExit` and the output
/// drain before `end`.
async fn wait_server(
    shared: Arc<Shared>,
    id: u64,
    mut child: tokio::process::Child,
    mut kill: mpsc::UnboundedReceiver<()>,
    exited: watch::Sender<bool>,
    mut eof: watch::Receiver<bool>,
) {
    let pid = child.id();
    loop {
        tokio::select! {
            _ = child.wait() => break,
            request = kill.recv() => {
                if request.is_some() {
                    let _ = child.start_kill();
                } else {
                    let _ = child.wait().await;
                    break;
                }
            }
        }
    }
    let _ = exited.send(true);
    {
        let mut state = shared.lock();
        forget(&mut state, id);
    }
    end_process_group(pid, shared.timings.group_kill_grace);
    let drain = shared.timings.output_drain;
    let _ = tokio::time::timeout(drain, eof.wait_for(|ended| *ended)).await;
    let stops = {
        let mut state = shared.lock();
        end(&shared, &mut state, id)
    };
    spawn_all(stops);
}

/// `forget`: the server no longer runs.
fn forget(state: &mut State, id: u64) {
    if state.starting == Some(id) {
        state.starting = None;
    }
    state.running.retain(|known| *known != id);
    if let Some(server) = state.servers.get_mut(&id) {
        server.stdin = None;
    }
}

/// `end`: the app's own calls get no answer; the agent's open requests get an error, then its session closes.
fn end(shared: &Arc<Shared>, state: &mut State, id: u64) -> Vec<StopFuture> {
    let Some(server) = state.servers.get_mut(&id) else { return Vec::new() };
    for (_, own) in server.output.own.drain() {
        let _ = own.send(None);
    }
    let pending = std::mem::take(&mut server.output.pending);
    let Some(transport) = server.output.transport else { return Vec::new() };
    let message = text("error.backend.mcpServerStoppedDuringCall");
    for (_, request) in pending {
        let _ = send(state, transport, &json!({"jsonrpc": "2.0", "id": request, "error": {"code": INTERNAL_ERROR, "message": message}}));
    }
    close_transport(shared, state, transport)
}

/// `stopServer`: closes stdin, SIGTERM, then SIGKILL to the group after the grace. `None` when it already ended.
fn stop_server(shared: &Arc<Shared>, state: &mut State, id: u64) -> Option<StopFuture> {
    let server = state.servers.get_mut(&id)?;
    let mut exited = server.exited.clone();
    if *exited.borrow() {
        return None;
    }
    server.stdin = None;
    let pid = server.pid;
    let kill = server.kill.clone();
    terminate(pid, kill.as_ref());
    let grace = shared.timings.stop_grace;
    Some(Box::pin(async move {
        if tokio::time::timeout(grace, exited.wait_for(|ended| *ended)).await.is_err() {
            force_kill(pid, kill.as_ref());
            let _ = exited.wait_for(|ended| *ended).await;
        }
    }))
}

#[cfg(unix)]
fn terminate(pid: Option<u32>, _kill: Option<&mpsc::UnboundedSender<()>>) {
    if let Some(pid) = pid.and_then(|pid| i32::try_from(pid).ok()) {
        let _ = nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), nix::sys::signal::Signal::SIGTERM);
    }
}

#[cfg(not(unix))]
fn terminate(_pid: Option<u32>, kill: Option<&mpsc::UnboundedSender<()>>) {
    if let Some(kill) = kill {
        let _ = kill.send(());
    }
}

#[cfg(unix)]
fn force_kill(pid: Option<u32>, _kill: Option<&mpsc::UnboundedSender<()>>) {
    if let Some(pid) = pid.and_then(|pid| i32::try_from(pid).ok()) {
        let _ = nix::sys::signal::kill(nix::unistd::Pid::from_raw(-pid), nix::sys::signal::Signal::SIGKILL);
    }
}

#[cfg(not(unix))]
fn force_kill(_pid: Option<u32>, kill: Option<&mpsc::UnboundedSender<()>>) {
    if let Some(kill) = kill {
        let _ = kill.send(());
    }
}

/// `endProcessGroupOnExit`: the group of an ended server gets SIGTERM, then SIGKILL after the grace.
#[cfg(unix)]
fn end_process_group(pid: Option<u32>, grace: Duration) {
    use nix::sys::signal::{Signal, kill};
    let Some(group) = pid.and_then(|pid| i32::try_from(pid).ok()).map(|pid| nix::unistd::Pid::from_raw(-pid)) else { return };
    if kill(group, Signal::SIGTERM).is_err() {
        return;
    }
    tokio::spawn(async move {
        tokio::time::sleep(grace).await;
        let _ = kill(group, Signal::SIGKILL);
    });
}

#[cfg(not(unix))]
fn end_process_group(_pid: Option<u32>, _grace: Duration) {}

fn spawn_all(stops: Vec<StopFuture>) {
    for stop in stops {
        tokio::spawn(stop);
    }
}

// ----- the app's own call -----

/// `relayedOutcome`.
fn relayed_outcome(answer: Option<Value>) -> RelayedToolOutcome {
    let Some(answer) = answer else { return RelayedToolOutcome::Error(text("error.backend.mcpServerStoppedDuringCall")) };
    if kind_of(&answer) != Some(Kind::Result) {
        let message = answer.pointer("/error/message").and_then(Value::as_str).unwrap_or_default();
        return RelayedToolOutcome::Error(bounded_error(message));
    }
    match check(&call_tool_result(), &answer["result"]) {
        Ok(result) => RelayedToolOutcome::Result(result),
        Err(failure) => RelayedToolOutcome::Error(bounded_error(&failure.message)),
    }
}

// ----- JSON-RPC shapes (`JSONRPCMessageSchema`: strict objects) -----

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Request,
    Notification,
    Result,
    Error,
}

fn kind_of(message: &Value) -> Option<Kind> {
    let object = message.as_object()?;
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return None;
    }
    let only = |keys: &[&str]| object.keys().all(|key| keys.contains(&key.as_str()));
    let id_ok = |id: Option<&Value>| match id {
        Some(Value::String(_)) => true,
        Some(Value::Number(number)) => number.as_i64().is_some() || number.as_f64().is_some_and(|n| n.fract() == 0.0),
        _ => false,
    };
    let params_ok = object.get("params").is_none_or(Value::is_object);
    let method = object.get("method").is_some_and(Value::is_string);
    if method && params_ok && id_ok(object.get("id")) && only(&["jsonrpc", "id", "method", "params"]) {
        return Some(Kind::Request);
    }
    if method && params_ok && !object.contains_key("id") && only(&["jsonrpc", "method", "params"]) {
        return Some(Kind::Notification);
    }
    if id_ok(object.get("id")) && object.get("result").is_some_and(Value::is_object) && only(&["jsonrpc", "id", "result"]) {
        return Some(Kind::Result);
    }
    let error_ok = object.get("error").and_then(Value::as_object).is_some_and(|error| {
        error.get("code").and_then(Value::as_f64).is_some_and(|code| code.fract() == 0.0) && error.get("message").is_some_and(Value::is_string)
    });
    (error_ok && object.get("id").is_none_or(|id| id_ok(Some(id))) && only(&["jsonrpc", "id", "error"])).then_some(Kind::Error)
}

/// `isInitializeRequest`.
fn is_initialize_request(message: &Value) -> bool {
    let Some(params) = message.get("params").filter(|_| message["method"] == "initialize") else { return false };
    let client_info = params.get("clientInfo");
    params.get("protocolVersion").is_some_and(Value::is_string)
        && params.get("capabilities").is_some_and(Value::is_object)
        && client_info.and_then(|info| info.get("name")).is_some_and(Value::is_string)
        && client_info.and_then(|info| info.get("version")).is_some_and(Value::is_string)
}

/// A request id as a map key: `1` and `"1"` differ, as in a JS `Map`.
fn key_of(id: &Value) -> String {
    id.to_string()
}

/// `serializeMessage`.
fn serialize(message: &Value) -> Vec<u8> {
    let mut line = message.to_string().into_bytes();
    line.push(b'\n');
    line
}

fn sse_event(message: &Value) -> Bytes {
    Bytes::from(format!("event: message\ndata: {message}\n\n"))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// `header.length === expected.length && timingSafeEqual(header, expected)`.
fn same_bytes(given: &[u8], expected: &[u8]) -> bool {
    given.len() == expected.len() && given.iter().zip(expected).fold(0u8, |diff, (a, b)| diff | (a ^ b)) == 0
}

/// `Headers.get`: the values of a header joined with `, `.
fn header(headers: &hyper::HeaderMap, name: &str) -> Option<String> {
    let values: Vec<String> = headers.get_all(name).iter().map(|value| String::from_utf8_lossy(value.as_bytes()).into_owned()).collect();
    (!values.is_empty()).then(|| values.join(", "))
}

/// `isJsonContentType`: the media type of `Content-Type` is `application/json`.
fn is_json_content_type(value: Option<&str>) -> bool {
    value.is_some_and(|value| value == "application/json" || value.split(';').next().unwrap_or_default().trim().eq_ignore_ascii_case("application/json"))
}

async fn read_body(mut body: Incoming, limit: usize) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    while let Some(frame) = futures_util::future::poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await {
        let Ok(frame) = frame else { break };
        if let Ok(data) = frame.into_data() {
            if bytes.len() + data.len() > limit {
                return None;
            }
            bytes.extend_from_slice(&data);
        }
    }
    Some(bytes)
}

// ----- responses -----

fn empty(status: StatusCode) -> Response<RelayBody> {
    let mut response = Response::new(RelayBody::full(Bytes::new()));
    *response.status_mut() = status;
    response
}

fn json_response(status: StatusCode, body: &Value, extra: &[(&str, &str)]) -> Response<RelayBody> {
    let mut response = Response::new(RelayBody::full(Bytes::from(body.to_string())));
    *response.status_mut() = status;
    let headers = response.headers_mut();
    for (name, value) in extra {
        if let Ok(value) = HeaderValue::from_str(value)
            && let Ok(name) = hyper::header::HeaderName::from_bytes(name.as_bytes())
        {
            headers.insert(name, value);
        }
    }
    headers.insert(hyper::header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    response
}

/// `createJsonErrorResponse`.
fn sdk_error(status: StatusCode, code: i64, message: &str, extra: &[(&str, &str)]) -> Response<RelayBody> {
    let mut error = Map::new();
    error.insert("code".into(), json!(code));
    error.insert("message".into(), json!(message));
    json_response(status, &json!({"jsonrpc": "2.0", "error": error, "id": null}), extra)
}

fn sse_response(receiver: mpsc::UnboundedReceiver<Bytes>, session: Option<String>) -> Response<RelayBody> {
    let mut response = Response::new(RelayBody::stream(receiver));
    let headers = response.headers_mut();
    headers.insert(hyper::header::CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
    headers.insert(hyper::header::CACHE_CONTROL, HeaderValue::from_static("no-cache, no-transform"));
    headers.insert(hyper::header::CONNECTION, HeaderValue::from_static("keep-alive"));
    headers.insert("x-accel-buffering", HeaderValue::from_static("no"));
    if let Some(session) = session.and_then(|session| HeaderValue::from_str(&session).ok()) {
        headers.insert("mcp-session-id", session);
    }
    response
}

/// The `close` of the first response of a transport before it finished (the relay's `response.once("close")`):
/// the agent gave up on its initialize.
struct AbandonGuard {
    shared: Arc<Shared>,
    transport: u64,
}

/// A response body: a whole body, or an SSE stream that ends when its sender goes.
pub struct RelayBody {
    full: Option<Bytes>,
    stream: Option<mpsc::UnboundedReceiver<Bytes>>,
    guard: Option<AbandonGuard>,
}

impl RelayBody {
    fn full(bytes: Bytes) -> Self {
        RelayBody { full: Some(bytes), stream: None, guard: None }
    }

    fn stream(receiver: mpsc::UnboundedReceiver<Bytes>) -> Self {
        RelayBody { full: None, stream: Some(receiver), guard: None }
    }
}

impl Body for RelayBody {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        let this = &mut *self;
        if let Some(bytes) = this.full.take()
            && !bytes.is_empty()
        {
            return Poll::Ready(Some(Ok(Frame::data(bytes))));
        }
        let Some(stream) = this.stream.as_mut() else { return Poll::Ready(None) };
        match stream.poll_recv(cx) {
            Poll::Ready(Some(bytes)) => Poll::Ready(Some(Ok(Frame::data(bytes)))),
            Poll::Ready(None) => {
                this.stream = None;
                this.guard = None;
                Poll::Ready(None)
            }
            Poll::Pending => Poll::Pending,
        }
    }

    fn is_end_stream(&self) -> bool {
        self.stream.is_none() && self.full.as_ref().is_none_or(Bytes::is_empty)
    }

    fn size_hint(&self) -> SizeHint {
        match (&self.stream, &self.full) {
            (None, full) => SizeHint::with_exact(full.as_ref().map_or(0, |bytes| bytes.len() as u64)),
            _ => SizeHint::default(),
        }
    }
}

impl Drop for RelayBody {
    fn drop(&mut self) {
        let Some(guard) = self.guard.take() else { return };
        let stops = {
            let mut state = guard.shared.lock();
            if state.closing {
                return;
            }
            if let Some(abandoned) = &guard.shared.launch.on_start_abandoned {
                abandoned();
            }
            state.abandoned.insert(guard.transport);
            close_transport(&guard.shared, &mut state, guard.transport)
        };
        spawn_all(stops);
    }
}

// ----- tokio IO for hyper (without hyper-util) -----

struct Io(TcpStream);

impl hyper::rt::Read for Io {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, mut buf: hyper::rt::ReadBufCursor<'_>) -> Poll<std::io::Result<()>> {
        let mut chunk = [0u8; 16 * 1024];
        let room = buf.remaining().min(chunk.len());
        let mut read = tokio::io::ReadBuf::new(&mut chunk[..room]);
        match Pin::new(&mut self.0).poll_read(cx, &mut read) {
            Poll::Ready(Ok(())) => {
                buf.put_slice(read.filled());
                Poll::Ready(Ok(()))
            }
            Poll::Ready(Err(error)) => Poll::Ready(Err(error)),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl hyper::rt::Write for Io {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}
