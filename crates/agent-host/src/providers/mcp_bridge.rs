//! The CodeBot MCP bridge: `src/backend/local-mcp-bridge.ts` (`LocalMcpBridge`), with the parts of the MCP SDK it
//! uses (`Server` with the `tools` capability over a stateless `StreamableHTTPServerTransport`).
//!
//! An ACP agent gets the app's dynamic tools as MCP servers on `http://127.0.0.1:<port>/mcp`, one per tool namespace,
//! each with its own bearer token. A tool call goes to the session's [`ToolCaller`] (the facade client answers it like
//! any `item/tool/call`). Sessions in the same folder (`mcpServersPerDirectory`) share one route per namespace.
//!
//! Tested against the TS bridge: `tools/record-mcp-bridge.ts` -> `tests/fixtures/mcp-bridge.json` ->
//! `tests/mcp_bridge.rs`.
//!
//! Owner: AGENT-PROV.
use bytes::Bytes;
use futures_util::future::BoxFuture;
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full, Limited, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::{Request, Response, StatusCode};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// `PROVIDER_STOPPED_WAITING` (`protocol.ts`): the abort reason when the agent stopped waiting for a tool.
pub const PROVIDER_STOPPED_WAITING: &str = "provider-stopped-waiting";
const PROGRESS_INTERVAL: Duration = Duration::from_millis(20_000);
/// `LOCAL_MCP_UNEXTENDED_DETACH_MS`: a call without a progress token detaches after this.
pub const UNEXTENDED_DETACH_MS: u64 = 45_000;
const OPENCODE_SESSION_META: &str = "ai.opencode/sessionID";
const DROP_JUDGE_MARGIN_MS: i64 = 2_000;
const LISTED_TIMES_KEPT: usize = 16;
const KEEP_ALIVE: Duration = Duration::from_millis(95_000);
/// `DEFAULT_SSE_KEEP_ALIVE_MS` of the SDK transport.
const SSE_KEEP_ALIVE: Duration = Duration::from_millis(15_000);
const MAX_BODY_BYTES: usize = 1_000_000;
const MAX_BATCH_SIZE: usize = 100;
const LATEST_PROTOCOL_VERSION: &str = "2025-11-25";
const SUPPORTED_PROTOCOL_VERSIONS: [&str; 5] = [LATEST_PROTOCOL_VERSION, "2025-06-18", "2025-03-26", "2024-11-05", "2024-10-07"];
const CLOSED: &str = "The local CodeBot MCP bridge closed.";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| i64::try_from(since.as_millis()).unwrap_or(i64::MAX))
}

/// `randomBytes(32).toString("base64url")`.
pub(crate) fn new_token() -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut bytes = Vec::with_capacity(32);
    bytes.extend_from_slice(uuid::Uuid::new_v4().as_bytes());
    bytes.extend_from_slice(uuid::Uuid::new_v4().as_bytes());
    let mut text = String::with_capacity(43);
    for chunk in bytes.chunks(3) {
        let value = chunk.iter().enumerate().fold(0u32, |value, (index, byte)| value | (u32::from(*byte) << (16 - 8 * index)));
        for index in 0..=chunk.len() {
            text.push(char::from(ALPHABET[((value >> (18 - 6 * index)) & 63) as usize]));
        }
    }
    text
}

/// A tool namespace of `dynamicTools` (`DynamicToolNamespace`): its tools are `{ type, name, description?, inputSchema }`.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolNamespace {
    pub name: String,
    pub description: Option<String>,
    pub tools: Vec<Value>,
}

impl ToolNamespace {
    /// A `{ type: "namespace", name, description?, tools }` value; `None` when it is not one.
    pub fn from_value(value: &Value) -> Option<Self> {
        let name = value.get("name")?.as_str()?.to_string();
        let tools = value.get("tools")?.as_array()?.clone();
        let description = value.get("description").and_then(Value::as_str).map(str::to_string);
        Some(Self { name, description, tools })
    }

    fn tool(&self, name: &str) -> Option<&Value> {
        self.tools.iter().find(|tool| tool.get("name").and_then(Value::as_str) == Some(name))
    }
}

/// The call that the bridge gives the facade client (`{ threadId, turnId, callId, namespace, tool, arguments }`).
#[derive(Debug, Clone, PartialEq)]
pub struct BridgeCall {
    pub thread_id: String,
    pub turn_id: String,
    pub call_id: String,
    pub namespace: String,
    pub tool: String,
    pub arguments: Value,
}

impl BridgeCall {
    pub fn to_value(&self) -> Value {
        json!({
            "threadId": self.thread_id,
            "turnId": self.turn_id,
            "callId": self.call_id,
            "namespace": self.namespace,
            "tool": self.tool,
            "arguments": self.arguments,
        })
    }
}

/// The `AbortSignal` of a tool call: `abandon()` (the bridge closed the call) or `stop_waiting()` (the agent
/// cancelled it or went away: the reason is [`PROVIDER_STOPPED_WAITING`]).
#[derive(Clone, Default)]
pub struct CallSignal {
    token: CancellationToken,
    stopped_waiting: Arc<AtomicBool>,
}

impl CallSignal {
    pub fn abandon(&self) {
        self.token.cancel();
    }

    pub fn stop_waiting(&self) {
        if !self.token.is_cancelled() {
            self.stopped_waiting.store(true, Ordering::SeqCst);
        }
        self.token.cancel();
    }

    pub fn is_aborted(&self) -> bool {
        self.token.is_cancelled()
    }

    /// The abort reason is [`PROVIDER_STOPPED_WAITING`].
    pub fn provider_stopped_waiting(&self) -> bool {
        self.stopped_waiting.load(Ordering::SeqCst)
    }

    pub async fn aborted(&self) {
        self.token.cancelled().await;
    }
}

/// `route.call(params, signal, detachAfterMs, subagent)`: the `DynamicToolResult` (`{ contentItems, success }`) or the
/// failure text.
pub type ToolCaller = Arc<dyn Fn(BridgeCall, CallSignal, Option<u64>, bool) -> BoxFuture<'static, Result<Value, String>> + Send + Sync>;

/// `activeTurnId()` of a session.
pub type ActiveTurn = Arc<dyn Fn() -> Option<String> + Send + Sync>;

struct Member {
    id: u64,
    thread_id: Mutex<String>,
    active_turn_id: ActiveTurn,
    namespaces: HashMap<String, ToolNamespace>,
}

impl Member {
    fn thread_id(&self) -> String {
        lock(&self.thread_id).clone()
    }
}

struct Route {
    namespace: ToolNamespace,
    members: Vec<Arc<Member>>,
    share_key: Option<String>,
    call: ToolCaller,
    running: HashMap<String, CallSignal>,
    reached: bool,
    tokens: Vec<String>,
    sent_by: u64,
    listed_at: Option<i64>,
    listed_times: Vec<i64>,
    dropped: bool,
}

impl Route {
    /// `listedTools(route)`: the tools of the newest member first, each name once.
    fn listed_tools(&self) -> Vec<Value> {
        let mut tools: Vec<Value> = Vec::new();
        for member in self.members.iter().rev() {
            for tool in member.namespaces.get(&self.namespace.name).map(|namespace| namespace.tools.as_slice()).unwrap_or_default() {
                let name = tool.get("name");
                if !tools.iter().any(|known| known.get("name") == name) {
                    tools.push(tool.clone());
                }
            }
        }
        if tools.is_empty() { self.namespace.tools.clone() } else { tools }
    }
}

#[derive(Default)]
struct State {
    port: Option<u16>,
    shutdown: Option<CancellationToken>,
    routes: HashMap<u64, Route>,
    tokens: HashMap<String, u64>,
    shared: HashMap<String, String>,
    closes: u64,
    closing: bool,
    next_id: u64,
}

impl State {
    fn next_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// `#renewToken(route, member)`.
    fn renew_token(&mut self, route_id: u64, member: u64) {
        let token = new_token();
        let Some(route) = self.routes.get_mut(&route_id) else { return };
        route.tokens.push(token.clone());
        route.sent_by = member;
        route.listed_at = None;
        route.listed_times.clear();
        route.dropped = false;
        if let Some(key) = route.share_key.clone() {
            self.shared.insert(key, token.clone());
        }
        self.tokens.insert(token, route_id);
    }

    /// `#authorize(request)`: the route of the bearer token (compared in constant time).
    fn authorize(&self, header: Option<&str>) -> Option<(u64, String)> {
        let candidate = header?.strip_prefix("Bearer ")?.as_bytes();
        let mut found = None;
        for (token, route) in &self.tokens {
            let token_bytes = token.as_bytes();
            if token_bytes.len() == candidate.len() && token_bytes.iter().zip(candidate).fold(0u8, |diff, (a, b)| diff | (a ^ b)) == 0 {
                found = Some((*route, token.clone()));
            }
        }
        found
    }
}

/// `LocalMcpBridge`.
#[derive(Clone, Default)]
pub struct McpBridge {
    state: Arc<Mutex<State>>,
    listening: Arc<tokio::sync::Mutex<()>>,
}

impl McpBridge {
    pub fn new() -> Self {
        Self::default()
    }

    /// `createSession(threadId, namespaces, activeTurnId, call, directory)`.
    pub async fn create_session(
        &self,
        thread_id: &str,
        namespaces: Vec<ToolNamespace>,
        active_turn_id: ActiveTurn,
        call: ToolCaller,
        directory: Option<&str>,
    ) -> Result<BridgeSession, String> {
        let closes = {
            let state = lock(&self.state);
            if state.closing {
                return Err(CLOSED.into());
            }
            state.closes
        };
        let port = self.listen().await?;
        let mut state = lock(&self.state);
        if closes != state.closes {
            return Err(CLOSED.into());
        }
        let member_id = state.next_id();
        let member = Arc::new(Member {
            id: member_id,
            thread_id: Mutex::new(thread_id.to_string()),
            active_turn_id,
            namespaces: namespaces.iter().map(|namespace| (namespace.name.clone(), namespace.clone())).collect(),
        });
        let mut routes = Vec::new();
        for namespace in namespaces {
            let share_key = directory.map(|directory| json!([directory, namespace.name]).to_string());
            let shared = share_key.as_ref().and_then(|key| state.shared.get(key)).and_then(|token| state.tokens.get(token)).copied();
            if let Some(route_id) = shared {
                let dropped = state.routes.get_mut(&route_id).is_some_and(|route| {
                    route.namespace = namespace.clone();
                    route.members.push(Arc::clone(&member));
                    route.dropped
                });
                if dropped {
                    state.renew_token(route_id, member_id);
                }
                routes.push(route_id);
                continue;
            }
            let token = new_token();
            let route_id = state.next_id();
            state.routes.insert(
                route_id,
                Route {
                    namespace,
                    members: vec![Arc::clone(&member)],
                    share_key: share_key.clone(),
                    call: Arc::clone(&call),
                    running: HashMap::new(),
                    reached: false,
                    tokens: vec![token.clone()],
                    sent_by: member_id,
                    listed_at: None,
                    listed_times: Vec::new(),
                    dropped: false,
                },
            );
            state.tokens.insert(token.clone(), route_id);
            if let Some(key) = share_key {
                state.shared.insert(key, token);
            }
            routes.push(route_id);
        }
        drop(state);
        let session = BridgeSession { state: Arc::clone(&self.state), member, routes, port, current: Arc::default() };
        let servers = session.compute_servers();
        *lock(&session.current) = servers;
        Ok(session)
    }

    /// `close()`: every route ends and the server stops listening (a later session listens again).
    pub async fn close(&self) {
        let shutdown = {
            let mut state = lock(&self.state);
            state.closes += 1;
            state.closing = true;
            state.routes.clear();
            state.tokens.clear();
            state.shared.clear();
            state.port = None;
            state.shutdown.take()
        };
        let _listening = self.listening.lock().await;
        if let Some(shutdown) = shutdown {
            shutdown.cancel();
        }
        lock(&self.state).closing = false;
    }

    /// `#listen()`: binds `127.0.0.1:0` once.
    async fn listen(&self) -> Result<u16, String> {
        let _listening = self.listening.lock().await;
        if let Some(port) = lock(&self.state).port {
            return Ok(port);
        }
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.map_err(|error| error.to_string())?;
        let port = listener.local_addr().map_err(|_| "Unable to bind the local CodeBot MCP bridge.".to_string())?.port();
        let shutdown = CancellationToken::new();
        {
            let mut state = lock(&self.state);
            state.port = Some(port);
            state.shutdown = Some(shutdown.clone());
        }
        let state = Arc::downgrade(&self.state);
        tokio::spawn(accept(listener, state, shutdown));
        Ok(port)
    }
}

async fn accept(listener: tokio::net::TcpListener, state: std::sync::Weak<Mutex<State>>, shutdown: CancellationToken) {
    loop {
        let stream = tokio::select! {
            () = shutdown.cancelled() => return,
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => stream,
                Err(error) => {
                    tracing::debug!(error = %error, "The MCP bridge could not accept a connection.");
                    continue;
                }
            },
        };
        let state = state.clone();
        let shutdown = shutdown.clone();
        tokio::spawn(async move {
            let service = hyper::service::service_fn(move |request| {
                let state = state.clone();
                async move { Ok::<_, Infallible>(handle(state, request).await) }
            });
            let connection = hyper::server::conn::http1::Builder::new()
                .timer(hyper_util::rt::TokioTimer::new())
                .header_read_timeout(KEEP_ALIVE)
                .serve_connection(hyper_util::rt::TokioIo::new(stream), service);
            tokio::pin!(connection);
            tokio::select! {
                result = connection.as_mut() => {
                    if let Err(error) = result {
                        tracing::debug!(error = %error, "An MCP bridge connection ended.");
                    }
                }
                () = shutdown.cancelled() => {
                    connection.as_mut().graceful_shutdown();
                    let _ = connection.await;
                }
            }
        });
    }
}

/// One session (`LocalMcpSession`).
pub struct BridgeSession {
    state: Arc<Mutex<State>>,
    member: Arc<Member>,
    routes: Vec<u64>,
    port: u16,
    current: Arc<Mutex<Vec<Value>>>,
}

impl BridgeSession {
    fn compute_servers(&self) -> Vec<Value> {
        let state = lock(&self.state);
        self.routes
            .iter()
            .filter_map(|route_id| state.routes.get(route_id))
            .map(|route| {
                json!({
                    "type": "http",
                    "name": route.namespace.name,
                    "url": format!("http://127.0.0.1:{}/mcp", self.port),
                    "headers": [{ "name": "Authorization", "value": format!("Bearer {}", route.tokens.last().cloned().unwrap_or_default()) }],
                })
            })
            .collect()
    }

    /// `servers`: `[{ type: "http", name, url, headers: [{ name: "Authorization", value }] }]`.
    pub fn servers(&self) -> Vec<Value> {
        lock(&self.current).clone()
    }

    /// `setThreadId(threadId)`.
    pub fn set_thread_id(&self, thread_id: &str) {
        *lock(&self.member.thread_id) = thread_id.to_string();
    }

    /// `reached()`: every route got an authorized request.
    pub fn reached(&self) -> bool {
        let state = lock(&self.state);
        self.routes.iter().all(|route_id| state.routes.get(route_id).is_some_and(|route| route.reached))
    }

    /// `dropped(sentAt, limitMs)`.
    pub fn dropped(&self, sent_at: i64, limit_ms: i64) -> bool {
        let now = now_ms();
        let mut state = lock(&self.state);
        let mut dropped = false;
        for route_id in &self.routes {
            let Some(route) = state.routes.get_mut(route_id) else { continue };
            if route.sent_by != self.member.id || route.dropped {
                continue;
            }
            route.dropped = match route.listed_at {
                None => now - sent_at >= limit_ms - DROP_JUDGE_MARGIN_MS,
                Some(listed_at) => listed_at - sent_at >= limit_ms,
            };
            dropped |= route.dropped;
        }
        dropped
    }

    /// `listedWithin(from, limitMs)`.
    pub fn listed_within(&self, from: i64, limit_ms: i64) -> bool {
        let state = lock(&self.state);
        self.routes.iter().filter_map(|route_id| state.routes.get(route_id)).any(|route| {
            route.listed_times.iter().any(|at| *at >= from && at - from <= limit_ms)
        })
    }

    /// `renew()`: a dropped route gets a new token; the servers with the newest tokens.
    pub fn renew(&self) -> Vec<Value> {
        {
            let mut state = lock(&self.state);
            for route_id in &self.routes {
                if state.routes.get(route_id).is_some_and(|route| route.dropped) {
                    state.renew_token(*route_id, self.member.id);
                }
            }
        }
        let servers = self.compute_servers();
        *lock(&self.current) = servers.clone();
        servers
    }

    /// `close()`: the member leaves its routes; a route without members ends.
    pub fn close(&self) {
        let mut state = lock(&self.state);
        for route_id in &self.routes {
            let Some(route) = state.routes.get_mut(route_id) else { continue };
            route.members.retain(|member| member.id != self.member.id);
            if !route.members.is_empty() {
                continue;
            }
            let tokens = route.tokens.clone();
            let share_key = route.share_key.clone();
            state.routes.remove(route_id);
            for token in &tokens {
                state.tokens.remove(token);
            }
            if let Some(key) = share_key
                && state.shared.get(&key).is_some_and(|token| tokens.contains(token))
            {
                state.shared.remove(&key);
            }
        }
    }
}

// ----- HTTP -----

type Body = BoxBody<Bytes, Infallible>;

fn full(status: StatusCode, content_type: Option<&str>, body: String) -> Response<Body> {
    let mut response = Response::builder().status(status);
    if let Some(content_type) = content_type {
        response = response.header("content-type", content_type);
    }
    response.body(Full::new(Bytes::from(body)).boxed()).unwrap_or_else(|_| Response::new(Full::new(Bytes::new()).boxed()))
}

/// `createJsonErrorResponse(status, code, message)` of the SDK transport.
fn transport_error(status: StatusCode, code: i64, message: &str) -> Response<Body> {
    let body = json!({ "jsonrpc": "2.0", "error": { "code": code, "message": message }, "id": null });
    full(status, Some("application/json"), body.to_string())
}

fn bridge_error() -> Response<Body> {
    let body = json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32603, "message": "Internal MCP bridge error." } });
    full(StatusCode::INTERNAL_SERVER_ERROR, Some("application/json"), body.to_string())
}

fn header<'a>(request: &'a Request<Incoming>, name: &str) -> Option<&'a str> {
    request.headers().get(name).and_then(|value| value.to_str().ok())
}

/// `JSONRPCMessageSchema`: a request, a notification, a result or an error.
fn is_json_rpc(message: &Value) -> bool {
    let Some(record) = message.as_object() else { return false };
    if record.get("jsonrpc") != Some(&json!("2.0")) {
        return false;
    }
    let id_ok = |id: Option<&Value>| id.is_some_and(|id| id.is_string() || id.is_i64() || id.is_u64());
    let params_ok = record.get("params").is_none_or(Value::is_object);
    match record.get("method") {
        Some(method) => method.is_string() && params_ok && (record.get("id").is_none() || id_ok(record.get("id"))),
        None => {
            id_ok(record.get("id"))
                && (record.get("result").is_some_and(Value::is_object)
                    || record.get("error").is_some_and(|error| error.get("code").is_some_and(Value::is_i64) && error.get("message").is_some_and(Value::is_string)))
        }
    }
}

fn is_request(message: &Value) -> bool {
    message.get("method").is_some() && message.get("id").is_some()
}

/// `isJsonContentType(header)`.
fn is_json_content_type(header: Option<&str>) -> bool {
    let Some(header) = header else { return false };
    if header == "application/json" {
        return true;
    }
    let essence = header.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
    essence == "application/json" && !header[header.find(';').unwrap_or(header.len())..].contains(',')
}

/// `#handle(request, response)`.
async fn handle(state: std::sync::Weak<Mutex<State>>, request: Request<Incoming>) -> Response<Body> {
    let Some(state) = state.upgrade() else { return full(StatusCode::UNAUTHORIZED, Some("application/json"), json!({ "error": "unauthorized" }).to_string()) };
    let authorized = lock(&state).authorize(header(&request, "authorization"));
    let Some((route_id, token)) = authorized else {
        return full(StatusCode::UNAUTHORIZED, Some("application/json"), json!({ "error": "unauthorized" }).to_string());
    };
    if let Some(route) = lock(&state).routes.get_mut(&route_id) {
        route.reached = true;
    }
    if request.method() != hyper::Method::POST {
        return Response::builder()
            .status(StatusCode::METHOD_NOT_ALLOWED)
            .header("allow", "POST")
            .body(Full::new(Bytes::new()).boxed())
            .unwrap_or_else(|_| Response::new(Full::new(Bytes::new()).boxed()));
    }
    let accept = header(&request, "accept").map(str::to_string);
    let content_type = header(&request, "content-type").map(str::to_string);
    let protocol_version = header(&request, "mcp-protocol-version").map(str::to_string);
    // `readJsonBody(request)`: at most 1 MB, nothing for an empty body; a bad body is the bridge's own 500.
    let Ok(collected) = Limited::new(request.into_body(), MAX_BODY_BYTES).collect().await else { return bridge_error() };
    let bytes = collected.to_bytes();
    let body = if bytes.is_empty() {
        None
    } else {
        let Ok(value) = serde_json::from_slice::<Value>(&bytes) else { return bridge_error() };
        let valid = match &value {
            Value::Array(items) => items.iter().all(is_json_rpc),
            other => is_json_rpc(other),
        };
        if !valid {
            return bridge_error();
        }
        Some(value)
    };
    let messages: Vec<Value> = match &body {
        Some(Value::Array(items)) => items.clone(),
        Some(message) => vec![message.clone()],
        None => Vec::new(),
    };
    for message in &messages {
        if message.get("method").and_then(Value::as_str) == Some("notifications/cancelled")
            && let Some(request_id) = message.get("params").and_then(|params| params.get("requestId"))
            && let Some(signal) = lock(&state).routes.get(&route_id).and_then(|route| route.running.get(&request_id.to_string()))
        {
            signal.stop_waiting();
        }
    }
    // `transport.handleRequest(request, response, body)`.
    if !accept.as_deref().is_some_and(|accept| accept.contains("application/json") && accept.contains("text/event-stream")) {
        return transport_error(StatusCode::NOT_ACCEPTABLE, -32000, "Not Acceptable: Client must accept both application/json and text/event-stream");
    }
    if !is_json_content_type(content_type.as_deref()) {
        return transport_error(StatusCode::UNSUPPORTED_MEDIA_TYPE, -32000, "Unsupported Media Type: Content-Type must be application/json");
    }
    let Some(body) = body else { return transport_error(StatusCode::BAD_REQUEST, -32700, "Parse error: Invalid JSON") };
    if body.as_array().is_some_and(|items| items.len() > MAX_BATCH_SIZE) {
        return transport_error(StatusCode::BAD_REQUEST, -32600, &format!("Invalid Request: Batch must not exceed {MAX_BATCH_SIZE} messages"));
    }
    let initializing = messages.iter().any(|message| is_request(message) && message.get("method") == Some(&json!("initialize")));
    if initializing && messages.len() > 1 {
        return transport_error(StatusCode::BAD_REQUEST, -32600, "Invalid Request: Only one initialization request is allowed");
    }
    if !initializing && let Some(version) = protocol_version.as_deref() && !SUPPORTED_PROTOCOL_VERSIONS.contains(&version) {
        let message = format!(
            "Bad Request: Unsupported protocol version: {version} (supported versions: {})",
            SUPPORTED_PROTOCOL_VERSIONS.join(", ")
        );
        return transport_error(StatusCode::BAD_REQUEST, -32000, &message);
    }
    let requests: Vec<Value> = messages.into_iter().filter(is_request).collect();
    if requests.is_empty() {
        return Response::builder()
            .status(StatusCode::ACCEPTED)
            .body(Full::new(Bytes::new()).boxed())
            .unwrap_or_else(|_| Response::new(Full::new(Bytes::new()).boxed()));
    }
    stream_answers(state, route_id, token, requests)
}

/// The SSE answer of a POST with requests: one `message` event per answer (and the progress of the calls), closed
/// when every request has its answer.
fn stream_answers(state: Arc<Mutex<State>>, route_id: u64, token: String, requests: Vec<Value>) -> Response<Body> {
    let (sender, receiver) = mpsc::unbounded_channel::<Bytes>();
    let pending = Arc::new(std::sync::atomic::AtomicUsize::new(requests.len()));
    let done = CancellationToken::new();
    let event = |message: &Value| Bytes::from(format!("event: message\ndata: {message}\n\n"));
    for request in requests {
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        let method = request.get("method").and_then(Value::as_str).unwrap_or_default().to_string();
        let params = request.get("params").cloned().unwrap_or(Value::Null);
        if method == "tools/call" {
            let (state, sender, pending, done) = (Arc::clone(&state), sender.clone(), Arc::clone(&pending), done.clone());
            tokio::spawn(async move {
                let answer = match call_tool(&state, route_id, &id, &params, &sender).await {
                    Ok(result) => json!({ "result": result, "jsonrpc": "2.0", "id": id }),
                    Err(message) => json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32603, "message": message } }),
                };
                let _ = sender.send(Bytes::from(format!("event: message\ndata: {answer}\n\n")));
                if pending.fetch_sub(1, Ordering::SeqCst) == 1 {
                    done.cancel();
                }
            });
            continue;
        }
        let answer = match answer_request(&state, route_id, &token, &method, &params) {
            Ok(result) => json!({ "result": result, "jsonrpc": "2.0", "id": id }),
            Err((code, message)) => json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }),
        };
        let _ = sender.send(event(&answer));
        if pending.fetch_sub(1, Ordering::SeqCst) == 1 {
            done.cancel();
        }
    }
    let keep_alive = sender.clone();
    let keep_alive_done = done.clone();
    tokio::spawn(async move {
        let mut ticks = tokio::time::interval_at(tokio::time::Instant::now() + SSE_KEEP_ALIVE, SSE_KEEP_ALIVE);
        loop {
            tokio::select! {
                () = keep_alive_done.cancelled() => return,
                _ = ticks.tick() => if keep_alive.send(Bytes::from_static(b": keepalive\n\n")).is_err() { return },
            }
        }
    });
    drop(sender);
    let stream = futures_util::stream::unfold((receiver, done, false), |(mut receiver, done, finished)| async move {
        if finished {
            return None;
        }
        tokio::select! {
            biased;
            next = receiver.recv() => next.map(|bytes| (Ok::<_, Infallible>(Frame::data(bytes)), (receiver, done, false))),
            () = done.cancelled() => {
                // Every answer is in: send what is left, then end.
                let mut rest = Vec::new();
                while let Ok(bytes) = receiver.try_recv() {
                    rest.extend_from_slice(&bytes);
                }
                if rest.is_empty() {
                    return None;
                }
                Some((Ok(Frame::data(Bytes::from(rest))), (receiver, done, true)))
            }
        }
    });
    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "text/event-stream")
        .header("cache-control", "no-cache, no-transform")
        .header("connection", "keep-alive")
        .header("x-accel-buffering", "no")
        .body(BodyExt::boxed(StreamBody::new(stream)))
        .unwrap_or_else(|_| Response::new(Full::new(Bytes::new()).boxed()))
}

/// The `Server`'s answer to a request other than `tools/call`.
fn answer_request(state: &Mutex<State>, route_id: u64, token: &str, method: &str, params: &Value) -> Result<Value, (i64, String)> {
    let mut state = lock(state);
    let Some(route) = state.routes.get_mut(&route_id) else { return Err((-32603, CLOSED.into())) };
    match method {
        "initialize" => {
            let requested = params.get("protocolVersion").and_then(Value::as_str).unwrap_or_default();
            let version = if SUPPORTED_PROTOCOL_VERSIONS.contains(&requested) { requested } else { LATEST_PROTOCOL_VERSION };
            let mut result = Map::new();
            result.insert("protocolVersion".into(), json!(version));
            result.insert("capabilities".into(), json!({ "tools": {} }));
            result.insert("serverInfo".into(), json!({ "name": route.namespace.name, "version": "0.1.0" }));
            if let Some(description) = &route.namespace.description {
                result.insert("instructions".into(), json!(description));
            }
            Ok(Value::Object(result))
        }
        "ping" => Ok(json!({})),
        "tools/list" => {
            if route.tokens.last().map(String::as_str) == Some(token) {
                let now = now_ms();
                route.listed_at.get_or_insert(now);
                route.listed_times.push(now);
                let excess = route.listed_times.len().saturating_sub(LISTED_TIMES_KEPT);
                route.listed_times.drain(..excess);
            }
            let tools: Vec<Value> = route
                .listed_tools()
                .iter()
                .map(|tool| {
                    let mut listed = Map::new();
                    listed.insert("name".into(), tool.get("name").cloned().unwrap_or(Value::Null));
                    if let Some(description) = tool.get("description").filter(|description| !description.is_null()) {
                        listed.insert("description".into(), description.clone());
                    }
                    listed.insert("inputSchema".into(), tool.get("inputSchema").cloned().unwrap_or(Value::Null));
                    Value::Object(listed)
                })
                .collect();
            Ok(json!({ "tools": tools }))
        }
        _ => Err((-32601, "Method not found".into())),
    }
}

/// The `tools/call` handler of the bridge.
async fn call_tool(
    state: &Arc<Mutex<State>>,
    route_id: u64,
    request_id: &Value,
    params: &Value,
    sender: &mpsc::UnboundedSender<Bytes>,
) -> Result<Value, String> {
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return Err("Invalid tools/call request: the tool name is missing.".into());
    };
    let meta = params.get("_meta");
    let caller = meta.and_then(|meta| meta.get(OPENCODE_SESSION_META));
    let caller_thread = caller.and_then(Value::as_str);
    let (member, tool, namespace, call, signal) = {
        let mut state = lock(state);
        let Some(route) = state.routes.get_mut(&route_id) else { return Err(CLOSED.into()) };
        let namespace = route.namespace.name.clone();
        let in_turn: Vec<Arc<Member>> = route.members.iter().filter(|member| (member.active_turn_id)().is_some()).cloned().collect();
        let named = route.members.iter().find(|member| caller_thread.is_some_and(|caller| member.thread_id() == caller)).cloned();
        if in_turn.len() > 1 && named.is_none() {
            return Err(format!("The {namespace} call did not name its session."));
        }
        let Some(member) = named.or_else(|| in_turn.first().cloned()).or_else(|| route.members.last().cloned()) else {
            return Err(format!("The {namespace} session closed."));
        };
        let Some(tool) = member.namespaces.get(&namespace).and_then(|own| own.tool(name)).cloned() else {
            return Err(format!("Unknown {namespace} tool: {name}"));
        };
        let signal = CallSignal::default();
        route.running.insert(request_id.to_string(), signal.clone());
        (member, tool, namespace, Arc::clone(&route.call), signal)
    };
    let progress_token = meta.and_then(|meta| meta.get("progressToken")).cloned();
    let thread_id = member.thread_id();
    let bridge_call = BridgeCall {
        thread_id: thread_id.clone(),
        turn_id: (member.active_turn_id)().unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
        call_id: uuid::Uuid::new_v4().to_string(),
        namespace,
        tool: tool.get("name").and_then(Value::as_str).unwrap_or(name).to_string(),
        arguments: params.get("arguments").cloned().unwrap_or_else(|| json!({})),
    };
    let subagent = caller_thread.is_some_and(|caller| caller != thread_id);
    let detach = progress_token.is_none().then_some(UNEXTENDED_DETACH_MS);
    let running = call(bridge_call, signal.clone(), detach, subagent);
    tokio::pin!(running);
    let mut progress = 0u64;
    let mut ticks = tokio::time::interval_at(tokio::time::Instant::now() + PROGRESS_INTERVAL, PROGRESS_INTERVAL);
    let result = loop {
        tokio::select! {
            result = &mut running => break result,
            () = sender.closed() => signal.stop_waiting(),
            _ = ticks.tick(), if progress_token.is_some() => {
                progress += 1;
                let notification = json!({
                    "method": "notifications/progress",
                    "params": { "progressToken": progress_token, "progress": progress },
                    "jsonrpc": "2.0",
                });
                let _ = sender.send(Bytes::from(format!("event: message\ndata: {notification}\n\n")));
            }
        }
    };
    {
        let mut state = lock(state);
        if let Some(route) = state.routes.get_mut(&route_id)
            && route.running.get(&request_id.to_string()).is_some_and(|running| Arc::ptr_eq(&running.stopped_waiting, &signal.stopped_waiting))
        {
            route.running.remove(&request_id.to_string());
        }
    }
    let result = result?;
    let mut content = Vec::new();
    for item in result.get("contentItems").and_then(Value::as_array).cloned().unwrap_or_default() {
        match item.get("type").and_then(Value::as_str) {
            Some("inputText") => content.push(json!({ "type": "text", "text": item.get("text").cloned().unwrap_or(json!("")) })),
            Some("inputImage") => {
                let url = item.get("imageUrl").and_then(Value::as_str).unwrap_or_default();
                if let Some((mime_type, data)) = url
                    .strip_prefix("data:")
                    .and_then(|rest| rest.split_once(";base64,"))
                    .filter(|(mime_type, data)| !mime_type.is_empty() && !mime_type.contains(';') && !data.is_empty())
                {
                    content.push(json!({ "type": "image", "mimeType": mime_type, "data": data }));
                }
            }
            _ => {}
        }
    }
    Ok(json!({ "isError": result.get("success") != Some(&json!(true)), "content": content }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_43_url_safe_characters() {
        let token = new_token();
        assert_eq!(token.len(), 43);
        assert!(token.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
        assert_ne!(token, new_token());
    }

    #[test]
    fn json_content_types() {
        assert!(is_json_content_type(Some("application/json")));
        assert!(is_json_content_type(Some("Application/JSON; charset=utf-8")));
        assert!(!is_json_content_type(Some("text/plain")));
        assert!(!is_json_content_type(None));
    }
}
