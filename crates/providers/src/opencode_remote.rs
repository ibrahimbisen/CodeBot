//! The OpenCode server mode: an in-process ACP agent that runs the turns on an OpenCode server (`opencode serve`)
//! over its HTTP API, in place of the local `opencode acp` (`src/backend/opencode-remote-agent.ts`), with its HTTP
//! client and event stream reader (`OpenCodeRemoteHttp`, `readServerEvents` and `resolveOpenCodeServerCli` of
//! `src/backend/opencode-remote-server.ts`).
//!
//! The ACP client talks to [`start`] over an in-memory stream (`inProcessAgent`); the agent's request errors carry
//! the `errorName`s of [`crate::acp_opencode::OPENCODE_REMOTE_LOST`] and
//! [`crate::acp_opencode::OPENCODE_REMOTE_UNAUTHORIZED`] that `OPENCODE_REMOTE_ACP_FLAVOR.turnFailure` reads.
//!
//! Owner: AGENT-PROV.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use base64::Engine;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{Notify, mpsc, oneshot, watch};

use crate::acp_opencode::{OPENCODE_REMOTE_LOST, OPENCODE_REMOTE_UNAUTHORIZED};
use crate::rpc::{Incoming, RpcPeer};

const OPENCODE_REMOTE_OUTDATED: &str = "RemoteOutdated";

const REQUEST_TIMEOUT: Duration = Duration::from_millis(15_000);
const MAX_ERROR_TEXT: usize = 500;
const MODEL_CACHE: Duration = Duration::from_millis(30_000);
const MODEL_LIST_RETRIES: usize = 6;
const MODEL_LIST_RETRY: Duration = Duration::from_millis(500);
const STREAM_OPEN_TIMEOUT: Duration = Duration::from_millis(15_000);
const SILENCE_PROBE: Duration = Duration::from_millis(45_000);
const WATCH_INTERVAL: Duration = Duration::from_millis(10_000);
const PROBE_TIMEOUT: Duration = Duration::from_millis(10_000);
const CANCEL_SETTLE: Duration = Duration::from_millis(5_000);
/// A permission question waits for the user.
const PERMISSION_WAIT: Duration = Duration::from_secs(365 * 24 * 60 * 60);

/// `OpenCodeServerConnection`: the saved server, with the default username and the saved password.
#[derive(Clone, PartialEq, Eq)]
pub struct Connection {
    pub url: String,
    pub username: String,
    pub password: Option<String>,
    pub folder: Option<String>,
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Connection")
            .field("url", &self.url)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "[redacted]"))
            .field("folder", &self.folder)
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FailureKind {
    Unreachable,
    Unauthorized,
    NotFound,
    Refused,
}

/// `OpenCodeRemoteFailure`.
#[derive(Debug, Clone)]
struct Failure {
    kind: FailureKind,
    message: String,
    tag: Option<String>,
}

impl Failure {
    fn new(kind: FailureKind, message: String) -> Self {
        Self { kind, message, tag: None }
    }
}

/// An ACP `RequestError` of the agent.
#[derive(Debug, Clone)]
struct AgentError {
    code: i64,
    message: String,
    data: Option<Value>,
}

fn remote_error(name: &str, message: &str) -> AgentError {
    AgentError {
        code: -32603,
        message: format!("Internal error: {message}"),
        data: Some(json!({ "errorName": name, "message": message })),
    }
}

fn invalid_params(data: Value, message: &str) -> AgentError {
    AgentError { code: -32602, message: format!("Invalid params: {message}"), data: Some(data) }
}

fn closed_error() -> AgentError {
    remote_error(OPENCODE_REMOTE_LOST, "The OpenCode server connection was closed.")
}

/// `failureError(error)`.
fn failure_error(failure: &Failure) -> AgentError {
    match failure.kind {
        FailureKind::Unauthorized => remote_error(OPENCODE_REMOTE_UNAUTHORIZED, &failure.message),
        FailureKind::Unreachable => remote_error(OPENCODE_REMOTE_LOST, &failure.message),
        _ => remote_error(failure.tag.as_deref().unwrap_or("provider.unknown"), &failure.message),
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `encodeURIComponent`.
fn encode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn cut(text: &str, limit: usize) -> String {
    let units: Vec<u16> = text.encode_utf16().take(limit).collect();
    String::from_utf16_lossy(&units)
}

fn parse_json(text: &str) -> Option<Value> {
    if text.is_empty() {
        return None;
    }
    codebot_line_json::parse_value(text.as_bytes()).ok()
}

/// `unreachableText(url, cause)`.
fn unreachable_text(url: &str, error: &ureq::Error) -> String {
    let reason = match error {
        ureq::Error::Timeout(_) => "it did not answer in time",
        ureq::Error::HostNotFound => "ENOTFOUND",
        ureq::Error::Io(io) => match io.kind() {
            std::io::ErrorKind::ConnectionRefused => "ECONNREFUSED",
            std::io::ErrorKind::ConnectionReset => "ECONNRESET",
            std::io::ErrorKind::HostUnreachable => "EHOSTUNREACH",
            std::io::ErrorKind::NetworkUnreachable => "ENETUNREACH",
            std::io::ErrorKind::TimedOut => "it did not answer in time",
            _ => "the connection failed",
        },
        _ => "the connection failed",
    };
    format!("CodeBot could not reach the OpenCode server at {url} ({reason}).")
}

/// `OpenCodeRemoteHttp`.
#[derive(Clone)]
pub struct Http {
    url: String,
    authorization: Option<String>,
}

impl Http {
    pub fn new(connection: &Connection) -> Self {
        // `redactValues`: the password (and the header built from it) never shows in logs, errors or traces.
        if let Some(password) = connection.password.as_deref().filter(|password| !password.is_empty()) {
            codebot_runtime::redaction::register_secret_value(password, true);
        }
        let username = if connection.username.is_empty() { crate::opencode_server::DEFAULT_USERNAME } else { &connection.username };
        Self {
            url: connection.url.trim_end_matches('/').to_string(),
            authorization: connection.password.as_ref().map(|password| {
                let token = base64::engine::general_purpose::STANDARD.encode(format!("{username}:{password}"));
                codebot_runtime::redaction::register_secret_value(&token, false);
                format!("Basic {token}")
            }),
        }
    }

    fn agent(timeout: Option<Duration>) -> ureq::Agent {
        let config = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .tls_config(codebot_tls::for_ureq())
            .max_redirects(0)
            .timeout_global(timeout)
            .timeout_connect(Some(REQUEST_TIMEOUT))
            .user_agent("node")
            .build();
        ureq::Agent::new_with_config(config)
    }

    fn unauthorized(&self) -> Failure {
        Failure::new(FailureKind::Unauthorized, format!("The OpenCode server at {} refused the password.", self.url))
    }

    fn request_blocking(&self, method: &str, path: &str, body: Option<&Value>, timeout: Duration) -> Result<Value, Failure> {
        let agent = Self::agent(Some(timeout));
        let url = format!("{}{path}", self.url);
        let authorization = self.authorization.as_deref();
        let sent = match method {
            "POST" | "PATCH" => {
                let mut request = if method == "POST" { agent.post(&url) } else { agent.patch(&url) };
                if let Some(authorization) = authorization {
                    request = request.header("authorization", authorization);
                }
                match body {
                    Some(body) => request.header("content-type", "application/json").send(body.to_string()),
                    None => request.send_empty(),
                }
            }
            _ => {
                let mut request = if method == "DELETE" { agent.delete(&url) } else { agent.get(&url) };
                if let Some(authorization) = authorization {
                    request = request.header("authorization", authorization);
                }
                request.call()
            }
        };
        let mut response = sent.map_err(|error| Failure::new(FailureKind::Unreachable, unreachable_text(&self.url, &error)))?;
        let status = response.status().as_u16();
        if (300..400).contains(&status) {
            return Err(Failure::new(
                FailureKind::Unreachable,
                format!("CodeBot could not reach the OpenCode server at {} (the connection failed).", self.url),
            ));
        }
        let text = response.body_mut().with_config().limit(64 * 1024 * 1024).read_to_string().unwrap_or_default();
        if status == 401 || status == 403 {
            return Err(self.unauthorized());
        }
        let parsed = parse_json(&text);
        if !(200..300).contains(&status) {
            let tag = parsed.as_ref().and_then(|p| p.get("_tag")).and_then(Value::as_str).map(str::to_string);
            let message = match parsed.as_ref().and_then(|p| p.get("message")).and_then(Value::as_str) {
                Some(message) => message.to_string(),
                None => format!("HTTP {status} {}", cut(&text, MAX_ERROR_TEXT)).trim().to_string(),
            };
            let kind = if status == 404 { FailureKind::NotFound } else { FailureKind::Refused };
            return Err(Failure { kind, message: cut(&message, MAX_ERROR_TEXT), tag });
        }
        if !text.is_empty() && parsed.is_none() {
            return Err(Failure::new(FailureKind::NotFound, format!("The server at {} did not answer with JSON.", self.url)));
        }
        Ok(parsed.unwrap_or(Value::Null))
    }

    async fn request(&self, method: &'static str, path: String, body: Option<Value>, timeout: Duration) -> Result<Value, Failure> {
        let http = self.clone();
        let url = self.url.clone();
        tokio::task::spawn_blocking(move || http.request_blocking(method, &path, body.as_ref(), timeout))
            .await
            .unwrap_or_else(|_| Err(Failure::new(FailureKind::Unreachable, format!("CodeBot could not reach the OpenCode server at {url} (the connection failed)."))))
    }

    /// `openEvents` and `readServerEvents`: reads `/api/event` until it ends, `abort` is set or `out` is closed.
    fn read_events(&self, abort: &AtomicBool, activity: &Mutex<Instant>, out: &mpsc::UnboundedSender<StreamMessage>) -> Result<(), Failure> {
        let agent = Self::agent(None);
        let mut request = agent.get(&format!("{}/api/event", self.url)).header("accept", "text/event-stream");
        if let Some(authorization) = &self.authorization {
            request = request.header("authorization", authorization.as_str());
        }
        let response = request.call().map_err(|error| Failure::new(FailureKind::Unreachable, unreachable_text(&self.url, &error)))?;
        let status = response.status().as_u16();
        if status == 401 || status == 403 {
            return Err(self.unauthorized());
        }
        if !(200..300).contains(&status) {
            return Err(Failure::new(FailureKind::Refused, format!("The OpenCode event stream answered HTTP {status}.")));
        }
        let reader: Box<dyn Read + Send> = Box::new(response.into_body().into_reader());
        let mut reader = BufReader::new(reader);
        let mut data: Vec<String> = Vec::new();
        let mut line = Vec::new();
        loop {
            if abort.load(Ordering::SeqCst) || out.is_closed() {
                return Ok(());
            }
            line.clear();
            let read = reader
                .read_until(b'\n', &mut line)
                .map_err(|error| Failure::new(FailureKind::Unreachable, format!("CodeBot could not reach the OpenCode server at {} ({error}).", self.url)))?;
            if read == 0 {
                return Ok(());
            }
            *lock(activity) = Instant::now();
            if line.last() != Some(&b'\n') {
                // The last line of a stream that ended without a line end is not an event line.
                continue;
            }
            let text = String::from_utf8_lossy(&line);
            let text = text.trim_end_matches('\n').trim_end_matches('\r');
            if text.is_empty() {
                let event = if data.is_empty() { None } else { parse_json(&data.join("\n")) };
                data.clear();
                if let Some(event) = event
                    && let Some(kind) = event.get("type").and_then(Value::as_str)
                {
                    let fields = event.get("data").filter(|d| d.is_object()).cloned().unwrap_or_else(|| json!({}));
                    let _ = out.send(StreamMessage::Event(kind.to_string(), fields));
                }
                continue;
            }
            if let Some(rest) = text.strip_prefix("data:") {
                data.push(rest.strip_prefix(' ').unwrap_or(rest).to_string());
            }
        }
    }
}

/// `checkOpenCodeServer` and `openCodeServerCheckFailure` of `resolveOpenCodeServerCli`: the server's version, or the
/// key and values of the failure text.
pub fn resolve_server_version(connection: &Connection) -> Result<String, (&'static str, Vec<(&'static str, String)>)> {
    let input = crate::opencode_server::CheckInput {
        url: connection.url.clone(),
        username: connection.username.clone(),
        password: connection.password.clone(),
    };
    let check = crate::opencode_server::check(&input, &crate::opencode_server::FetchServer);
    let version = check.get("version").and_then(Value::as_str).map(str::to_string);
    let url = connection.url.clone();
    match check.get("status").and_then(Value::as_str).unwrap_or("") {
        "connected" => match version {
            Some(version) => Ok(version.strip_prefix('v').or_else(|| version.strip_prefix('V')).unwrap_or(&version).to_string()),
            None => Err(("error.provider.opencodeRemoteNoAddress", Vec::new())),
        },
        "unauthorized" => Err(("error.provider.opencodeRemoteUnauthorized", Vec::new())),
        "outdated" => Err((
            "error.provider.opencodeRemoteOutdated",
            vec![("version", version.unwrap_or_else(|| "?".into())), ("minimum", crate::opencode_server::MIN_VERSION.into())],
        )),
        "not-opencode" => Err(("error.provider.opencodeRemoteNotOpenCode", vec![("url", url)])),
        "unreachable" => Err(("error.provider.opencodeRemoteUnreachable", vec![("url", url)])),
        _ => Err(("error.provider.opencodeRemoteNoAddress", Vec::new())),
    }
}

enum StreamMessage {
    Event(String, Value),
    End(Result<(), Failure>),
}

#[derive(Debug, Clone, PartialEq)]
struct ModelChoice {
    provider_id: String,
    id: String,
    variant: Option<String>,
}

impl ModelChoice {
    fn json(&self) -> Value {
        let mut out = json!({ "providerID": self.provider_id, "id": self.id });
        if let Some(variant) = &self.variant {
            out["variant"] = json!(variant);
        }
        out
    }

    fn model_id(&self) -> String {
        format!("{}/{}", self.provider_id, self.id)
    }
}

#[derive(Debug, Clone)]
struct RemoteModel {
    id: String,
    model_id: String,
    provider_id: String,
    name: String,
    variants: Vec<String>,
    context: Option<f64>,
}

struct Models {
    at: Instant,
    list: Vec<RemoteModel>,
    default_id: Option<String>,
}

struct Turn {
    cancelled: AtomicBool,
    done: Mutex<Option<oneshot::Sender<Result<Value, AgentError>>>>,
}

impl Turn {
    fn settle(&self, stop_reason: &str) {
        if let Some(done) = lock(&self.done).take() {
            let _ = done.send(Ok(json!({ "stopReason": stop_reason })));
        }
    }

    fn fail(&self, error: AgentError) {
        if let Some(done) = lock(&self.done).take() {
            let _ = done.send(Err(error));
        }
    }

    fn cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

struct Session {
    created: bool,
    model: Option<ModelChoice>,
    turn: Option<Arc<Turn>>,
    tools: HashMap<String, String>,
}

struct Stream {
    serial: u64,
    abort: Arc<AtomicBool>,
    stop: Arc<Notify>,
    ready: watch::Receiver<Option<Result<(), AgentError>>>,
}

#[derive(Default)]
struct State {
    sessions: HashMap<String, Session>,
    children: HashMap<String, String>,
    models: Option<Models>,
    stream: Option<Stream>,
    stream_serial: u64,
    watching: bool,
    watch_serial: u64,
    closed: bool,
}

struct Agent {
    peer: RpcPeer,
    http: Http,
    folder: Option<String>,
    state: Mutex<State>,
    activity: Arc<Mutex<Instant>>,
}

/// `startOpenCodeRemoteAgent(stream, http, connection)`: serves ACP on `reader` and `writer` until the client closes
/// the stream; then the event stream stops and the running turns fail.
pub fn start<R, W>(reader: R, writer: W, connection: &Connection)
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (peer, mut incoming) = RpcPeer::jsonrpc2("OpenCode server", reader, writer);
    let agent = Arc::new(Agent {
        peer: peer.clone(),
        http: Http::new(connection),
        folder: connection.folder.clone().filter(|folder| !folder.is_empty()),
        state: Mutex::new(State::default()),
        activity: Arc::new(Mutex::new(Instant::now())),
    });
    tokio::spawn(async move {
        while let Some(message) = incoming.recv().await {
            match message {
                Incoming::Request { id, method, params } => {
                    let agent = Arc::clone(&agent);
                    let peer = peer.clone();
                    tokio::spawn(async move {
                        let _ = match agent.handle(&method, params).await {
                            Ok(result) => peer.respond(id, result),
                            Err(error) => peer.respond_error_data(id, error.code, &error.message, error.data),
                        };
                    });
                }
                Incoming::Notification { method, params } => {
                    if method == "session/cancel" {
                        let agent = Arc::clone(&agent);
                        tokio::spawn(async move { agent.cancel(&params).await });
                    }
                }
                Incoming::Closed(_) => break,
            }
        }
        agent.close();
    });
}

fn text_of(value: Option<&Value>) -> Option<&str> {
    value.and_then(Value::as_str).filter(|text| !text.is_empty())
}

fn alias(name: &str) -> String {
    let lower = name.to_lowercase();
    match lower.as_str() {
        "bash" => "shell".into(),
        "task" => "subagent".into(),
        "apply_patch" => "patch".into(),
        _ => lower,
    }
}

fn tool_kind(name: &str) -> &'static str {
    match alias(name).as_str() {
        "shell" => "execute",
        "webfetch" => "fetch",
        "edit" | "patch" | "write" => "edit",
        "grep" | "glob" => "search",
        "read" => "read",
        "subagent" => "think",
        _ => "other",
    }
}

fn tool_title(name: &str, input: &Value) -> String {
    let field = |key: &str| text_of(input.get(key)).map(str::to_string);
    if alias(name) == "shell" {
        return field("command").or_else(|| field("cmd")).unwrap_or_else(|| name.to_string());
    }
    ["description", "path", "filePath", "pattern", "url", "query"]
        .iter()
        .find_map(|key| field(key))
        .unwrap_or_else(|| name.to_string())
}

fn tool_content(content: Option<&Value>) -> Vec<Value> {
    let Some(parts) = content.and_then(Value::as_array) else { return Vec::new() };
    let image = regex::Regex::new(r"^data:(image/[^;,]+)(?:;[^,]*)*;base64,(.*)$").expect("image uri");
    parts
        .iter()
        .filter(|part| part.is_object())
        .filter_map(|part| {
            if part.get("type").and_then(Value::as_str) == Some("text")
                && let Some(text) = part.get("text").and_then(Value::as_str)
            {
                return Some(json!({ "type": "content", "content": { "type": "text", "text": text } }));
            }
            let uri = part.get("uri").and_then(Value::as_str)?;
            let captures = image.captures(uri)?;
            Some(json!({ "type": "content", "content": { "type": "image", "mimeType": &captures[1], "data": &captures[2] } }))
        })
        .collect()
}

/// `promptInput(prompt)`: the text and the pictures of ACP prompt blocks.
fn prompt_input(prompt: &[Value]) -> Value {
    let mut texts: Vec<String> = Vec::new();
    let mut files: Vec<Value> = Vec::new();
    for block in prompt {
        let field = |key: &str| block.get(key).and_then(Value::as_str).unwrap_or_default().to_string();
        match block.get("type").and_then(Value::as_str) {
            Some("text") => texts.push(field("text")),
            Some("image") => {
                let name = format!("image-{}", files.len() + 1);
                files.push(json!({ "uri": format!("data:{};base64,{}", field("mimeType"), field("data")), "name": name }));
            }
            Some("resource_link") => texts.push(format!("[{}]({})", field("name"), field("uri"))),
            Some("resource") => {
                if let Some(resource) = block.get("resource")
                    && let Some(text) = resource.get("text").and_then(Value::as_str)
                {
                    let uri = resource.get("uri").and_then(Value::as_str).unwrap_or_default();
                    texts.push(format!("<file uri=\"{uri}\">\n{text}\n</file>"));
                }
            }
            _ => {}
        }
    }
    let mut body = json!({ "text": texts.join("\n\n") });
    if !files.is_empty() {
        body["files"] = Value::Array(files);
    }
    body
}

fn total_tokens(tokens: Option<&Value>) -> f64 {
    let Some(tokens) = tokens.filter(|t| t.is_object()) else { return 0.0 };
    let count = |value: Option<&Value>| value.and_then(Value::as_f64).filter(|n| n.is_finite()).unwrap_or(0.0);
    let cache = tokens.get("cache").filter(|c| c.is_object());
    count(tokens.get("input"))
        + count(tokens.get("output"))
        + count(tokens.get("reasoning"))
        + count(cache.and_then(|c| c.get("read")))
        + count(cache.and_then(|c| c.get("write")))
}

fn number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9e15 { json!(value as i64) } else { json!(value) }
}

impl Agent {
    async fn handle(self: &Arc<Self>, method: &str, params: Value) -> Result<Value, AgentError> {
        let session_id = params.get("sessionId").and_then(Value::as_str).unwrap_or_default().to_string();
        match method {
            "initialize" => self.initialize().await,
            "authenticate" => Ok(json!({})),
            "session/new" => self.new_session().await,
            "session/load" | "session/resume" => self.restore(&session_id).await,
            "session/list" => Ok(json!({ "sessions": [] })),
            "session/close" => {
                let mut state = lock(&self.state);
                if state.sessions.get(&session_id).is_none_or(|session| session.turn.is_none()) {
                    state.sessions.remove(&session_id);
                }
                Ok(json!({}))
            }
            "session/delete" => self.delete_session(&session_id).await,
            "session/prompt" => self.prompt(&session_id, &params).await,
            "session/set_model" => self.set_model(&session_id, &params).await,
            "_session/steering" | "session/steering" => self.steer(&session_id, &params).await,
            _ => Err(AgentError { code: -32601, message: "Method not found".into(), data: Some(json!({ "method": method })) }),
        }
    }

    async fn initialize(&self) -> Result<Value, AgentError> {
        let info = self.http.request("GET", "/api/info".into(), None, REQUEST_TIMEOUT).await.map_err(|failure| {
            if matches!(failure.kind, FailureKind::NotFound | FailureKind::Refused) {
                remote_error(OPENCODE_REMOTE_OUTDATED, &failure.message)
            } else {
                failure_error(&failure)
            }
        })?;
        let version = info.get("version").and_then(Value::as_str).unwrap_or("unknown");
        Ok(json!({
            "protocolVersion": 1,
            "agentCapabilities": {
                "loadSession": true,
                "promptCapabilities": { "image": true, "embeddedContext": true },
                "sessionCapabilities": { "close": {}, "delete": {}, "list": {} },
            },
            "authMethods": [],
            "agentInfo": { "name": "opencode", "version": version },
            "_meta": { "steering": { "supported": true } },
        }))
    }

    async fn new_session(&self) -> Result<Value, AgentError> {
        let mut setup = self.model_setup(None).await?;
        let session_id = format!("ses_codebot{}", uuid::Uuid::new_v4().simple());
        let current = setup["models"]["currentModelId"].as_str().map(str::to_string);
        let model = self.choice(current.as_deref(), None);
        lock(&self.state).sessions.insert(
            session_id.clone(),
            Session { created: false, model, turn: None, tools: HashMap::new() },
        );
        setup["sessionId"] = json!(session_id);
        Ok(setup)
    }

    async fn delete_session(&self, session_id: &str) -> Result<Value, AgentError> {
        let removed = lock(&self.state).sessions.remove(session_id);
        if !removed.is_some_and(|session| session.created) {
            return Ok(json!({}));
        }
        match self.http.request("DELETE", format!("/api/session/{}", encode(session_id)), None, REQUEST_TIMEOUT).await {
            Ok(_) => Ok(json!({})),
            Err(failure) if failure.kind == FailureKind::NotFound => Ok(json!({})),
            Err(failure) => Err(failure_error(&failure)),
        }
    }

    fn require(&self, session_id: &str) -> Result<(), AgentError> {
        if lock(&self.state).sessions.contains_key(session_id) {
            Ok(())
        } else {
            Err(invalid_params(json!({ "sessionId": session_id }), &format!("session not found: {session_id}")))
        }
    }

    async fn prompt(self: &Arc<Self>, session_id: &str, params: &Value) -> Result<Value, AgentError> {
        self.require(session_id)?;
        if lock(&self.state).sessions.get(session_id).is_some_and(|session| session.turn.is_some()) {
            return Err(AgentError { code: -32603, message: "Internal error: the session already runs a turn.".into(), data: None });
        }
        self.open_stream().await?;
        self.create(session_id).await?;
        let (done, finished) = oneshot::channel();
        let turn = Arc::new(Turn { cancelled: AtomicBool::new(false), done: Mutex::new(Some(done)) });
        {
            let mut state = lock(&self.state);
            let Some(session) = state.sessions.get_mut(session_id) else {
                return Err(invalid_params(json!({ "sessionId": session_id }), &format!("session not found: {session_id}")));
            };
            session.turn = Some(Arc::clone(&turn));
        }
        self.start_watch();
        let blocks = params.get("prompt").and_then(Value::as_array).cloned().unwrap_or_default();
        let body = prompt_input(&blocks);
        let sent = self.http.request("POST", format!("/api/session/{}/prompt", encode(session_id)), Some(body), REQUEST_TIMEOUT).await;
        let result = match sent {
            Err(failure) => Err(failure_error(&failure)),
            Ok(_) => finished.await.unwrap_or_else(|_| Err(closed_error())),
        };
        let mut state = lock(&self.state);
        if let Some(session) = state.sessions.get_mut(session_id)
            && session.turn.as_ref().is_some_and(|current| Arc::ptr_eq(current, &turn))
        {
            session.turn = None;
        }
        result
    }

    async fn cancel(&self, params: &Value) {
        let session_id = params.get("sessionId").and_then(Value::as_str).unwrap_or_default().to_string();
        let turn = lock(&self.state).sessions.get(&session_id).and_then(|session| session.turn.clone());
        let Some(turn) = turn else { return };
        turn.cancelled.store(true, Ordering::SeqCst);
        // A stopped turn closes the event stream right away when no other turn still runs on it; the running
        // turns then end as cancelled.
        let idle = {
            let mut state = lock(&self.state);
            let idle = state.sessions.values().filter_map(|session| session.turn.as_ref()).all(|other| other.cancelled());
            if idle && let Some(stream) = state.stream.take() {
                stream.abort.store(true, Ordering::SeqCst);
                stream.stop.notify_one();
            }
            idle
        };
        if idle {
            turn.settle("cancelled");
        }
        if let Err(failure) =
            self.http.request("POST", format!("/api/session/{}/interrupt", encode(&session_id)), None, REQUEST_TIMEOUT).await
        {
            tracing::warn!(kind = ?failure.kind, "The OpenCode server did not take the stop of a turn: {}", redact(&failure.message));
        }
        tokio::spawn(async move {
            tokio::time::sleep(CANCEL_SETTLE).await;
            turn.settle("cancelled");
        });
    }

    async fn set_model(&self, session_id: &str, params: &Value) -> Result<Value, AgentError> {
        self.require(session_id)?;
        let model_id = params.get("modelId").and_then(Value::as_str).unwrap_or_default().to_string();
        let effort = params.get("_meta").and_then(|meta| meta.get("reasoningEffort")).and_then(Value::as_str);
        let Some(choice) = self.choice(Some(&model_id), effort) else {
            return Err(invalid_params(json!({ "modelId": model_id }), &format!("unknown model: {model_id}")));
        };
        let created = {
            let mut state = lock(&self.state);
            let Some(session) = state.sessions.get_mut(session_id) else { return Ok(json!({})) };
            session.model = Some(choice.clone());
            session.created
        };
        if created {
            self.http
                .request("POST", format!("/api/session/{}/model", encode(session_id)), Some(json!({ "model": choice.json() })), REQUEST_TIMEOUT)
                .await
                .map_err(|failure| failure_error(&failure))?;
        }
        Ok(json!({}))
    }

    async fn steer(&self, session_id: &str, params: &Value) -> Result<Value, AgentError> {
        self.require(session_id)?;
        if lock(&self.state).sessions.get(session_id).is_none_or(|session| session.turn.is_none()) {
            return Ok(json!({ "outcome": "promptRequired", "reason": "noRunningTurn" }));
        }
        let blocks = params.get("prompt").and_then(Value::as_array).cloned().unwrap_or_default();
        let mut body = prompt_input(&blocks);
        body["delivery"] = json!("steer");
        self.http
            .request("POST", format!("/api/session/{}/prompt", encode(session_id)), Some(body), REQUEST_TIMEOUT)
            .await
            .map_err(|failure| failure_error(&failure))?;
        Ok(json!({ "outcome": "injected" }))
    }

    /// `close()`: the client closed the connection.
    fn close(&self) {
        let turns: Vec<Arc<Turn>> = {
            let mut state = lock(&self.state);
            state.closed = true;
            if let Some(stream) = state.stream.take() {
                stream.abort.store(true, Ordering::SeqCst);
                stream.stop.notify_one();
            }
            state.watching = false;
            state.sessions.values().filter_map(|session| session.turn.clone()).collect()
        };
        for turn in turns {
            turn.fail(closed_error());
        }
    }

    async fn restore(&self, session_id: &str) -> Result<Value, AgentError> {
        let known = {
            let state = lock(&self.state);
            state.sessions.get(session_id).map(|session| (session.created, session.model.clone()))
        };
        if let Some((false, model)) = &known {
            return self.model_setup(model.clone()).await;
        }
        let info = match self.http.request("GET", format!("/api/session/{}", encode(session_id)), None, REQUEST_TIMEOUT).await {
            Ok(info) => info,
            Err(failure) if failure.kind == FailureKind::NotFound => {
                lock(&self.state).sessions.remove(session_id);
                return Err(invalid_params(json!({ "sessionId": session_id }), &format!("session not found: {session_id}")));
            }
            Err(failure) => return Err(failure_error(&failure)),
        };
        let model = info.get("data").filter(|d| d.is_object()).and_then(|data| data.get("model")).filter(|m| m.is_object());
        let read = model.and_then(|model| {
            let provider_id = model.get("providerID")?.as_str()?.to_string();
            let id = model.get("id")?.as_str()?.to_string();
            let variant = model.get("variant").and_then(Value::as_str).filter(|v| *v != "default").map(str::to_string);
            Some(ModelChoice { provider_id, id, variant })
        });
        let choice = {
            let mut state = lock(&self.state);
            let previous = state.sessions.remove(session_id);
            let choice = read.or_else(|| previous.as_ref().and_then(|session| session.model.clone()));
            let (turn, tools) = previous.map(|session| (session.turn, session.tools)).unwrap_or_default();
            state.sessions.insert(
                session_id.to_string(),
                Session { created: true, model: choice.clone(), turn, tools },
            );
            choice
        };
        self.model_setup(choice).await
    }

    async fn create(&self, session_id: &str) -> Result<(), AgentError> {
        let model = {
            let state = lock(&self.state);
            match state.sessions.get(session_id) {
                Some(session) if session.created => return Ok(()),
                Some(session) => session.model.clone(),
                None => return Err(invalid_params(json!({ "sessionId": session_id }), &format!("session not found: {session_id}"))),
            }
        };
        let mut body = json!({ "id": session_id });
        if let Some(model) = &model {
            body["model"] = model.json();
        }
        if let Some(folder) = &self.folder {
            body["location"] = json!({ "directory": folder });
        }
        body["permissions"] = json!([
            { "action": "shell", "resource": "*", "effect": "ask" },
            { "action": "edit", "resource": "*", "effect": "ask" },
            { "action": "question", "resource": "*", "effect": "deny" },
        ]);
        self.http.request("POST", "/api/session".into(), Some(body), REQUEST_TIMEOUT).await.map_err(|failure| failure_error(&failure))?;
        if let Some(session) = lock(&self.state).sessions.get_mut(session_id) {
            session.created = true;
        }
        Ok(())
    }

    async fn list_models(&self) -> Result<(Vec<RemoteModel>, Option<String>), AgentError> {
        if let Some(models) = lock(&self.state).models.as_ref().filter(|models| models.at.elapsed() < MODEL_CACHE) {
            return Ok((models.list.clone(), models.default_id.clone()));
        }
        let mut list: Vec<RemoteModel> = Vec::new();
        for attempt in 0..MODEL_LIST_RETRIES {
            if !list.is_empty() {
                break;
            }
            if attempt > 0 {
                tokio::time::sleep(MODEL_LIST_RETRY).await;
            }
            let response = self.http.request("GET", "/api/model".into(), None, REQUEST_TIMEOUT).await.map_err(|failure| failure_error(&failure))?;
            list = response
                .get("data")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|entry| {
                    let id = entry.get("id")?.as_str()?;
                    let provider_id = entry.get("providerID")?.as_str()?;
                    if entry.get("enabled") == Some(&Value::Bool(false)) {
                        return None;
                    }
                    if entry.get("type").and_then(Value::as_str).is_some_and(|kind| kind != "chat") {
                        return None;
                    }
                    Some(RemoteModel {
                        id: format!("{provider_id}/{id}"),
                        model_id: id.to_string(),
                        provider_id: provider_id.to_string(),
                        name: text_of(entry.get("name")).unwrap_or(id).to_string(),
                        variants: entry
                            .get("variants")
                            .and_then(Value::as_array)
                            .map(|variants| variants.iter().filter_map(|v| v.get("id").and_then(Value::as_str).map(str::to_string)).collect())
                            .unwrap_or_default(),
                        context: entry.get("limit").and_then(|limit| limit.get("context")).and_then(Value::as_f64),
                    })
                })
                .collect();
        }
        let fallback = self.http.request("GET", "/api/model/default".into(), None, REQUEST_TIMEOUT).await.ok();
        let data = fallback.as_ref().and_then(|f| f.get("data")).filter(|d| d.is_object());
        let default_id = data
            .and_then(|data| Some(format!("{}/{}", data.get("providerID")?.as_str()?, data.get("id")?.as_str()?)))
            .or_else(|| list.first().map(|model| model.id.clone()));
        lock(&self.state).models = Some(Models { at: Instant::now(), list: list.clone(), default_id: default_id.clone() });
        Ok((list, default_id))
    }

    async fn model_setup(&self, current: Option<ModelChoice>) -> Result<Value, AgentError> {
        let (list, default_id) = self.list_models().await?;
        let available: Vec<Value> = list
            .iter()
            .map(|model| {
                let meta = if model.variants.is_empty() {
                    json!({ "supportsReasoningEffort": false })
                } else {
                    json!({ "reasoningEfforts": model.variants.iter().map(|value| json!({ "value": value })).collect::<Vec<_>>() })
                };
                json!({ "modelId": model.id, "name": model.name, "_meta": meta })
            })
            .collect();
        let current = current.map(|choice| choice.model_id()).or(default_id);
        Ok(json!({ "models": { "availableModels": available, "currentModelId": current } }))
    }

    fn choice(&self, model_id: Option<&str>, effort: Option<&str>) -> Option<ModelChoice> {
        let model_id = model_id.filter(|id| !id.is_empty())?;
        let (provider_id, id) = model_id.split_once('/').filter(|(provider, _)| !provider.is_empty())?;
        let variant = effort.filter(|e| !e.is_empty()).and_then(|effort| {
            let state = lock(&self.state);
            let model = state.models.as_ref()?.list.iter().find(|candidate| candidate.id == model_id)?.clone();
            model.variants.iter().find(|candidate| candidate.to_lowercase() == effort.to_lowercase()).cloned()
        });
        Some(ModelChoice { provider_id: provider_id.to_string(), id: id.to_string(), variant })
    }

    /// `#openStream()`: the server's event stream, opened once for all sessions.
    async fn open_stream(self: &Arc<Self>) -> Result<(), AgentError> {
        let mut ready = {
            let mut state = lock(&self.state);
            match &state.stream {
                Some(stream) => stream.ready.clone(),
                None => {
                    if state.closed {
                        return Err(closed_error());
                    }
                    state.stream_serial += 1;
                    let (sender, ready) = watch::channel(None);
                    let stream = Stream {
                        serial: state.stream_serial,
                        abort: Arc::new(AtomicBool::new(false)),
                        stop: Arc::new(Notify::new()),
                        ready: ready.clone(),
                    };
                    let (serial, abort, stop) = (stream.serial, Arc::clone(&stream.abort), Arc::clone(&stream.stop));
                    state.stream = Some(stream);
                    tokio::spawn(Arc::clone(self).run_stream(serial, abort, stop, sender));
                    ready
                }
            }
        };
        loop {
            if let Some(result) = ready.borrow().clone() {
                return result;
            }
            if ready.changed().await.is_err() {
                return Err(closed_error());
            }
        }
    }

    async fn run_stream(
        self: Arc<Self>,
        serial: u64,
        abort: Arc<AtomicBool>,
        stop: Arc<Notify>,
        ready: watch::Sender<Option<Result<(), AgentError>>>,
    ) {
        let (sender, mut messages) = mpsc::unbounded_channel();
        let (http, activity, reading) = (self.http.clone(), Arc::clone(&self.activity), Arc::clone(&abort));
        std::thread::spawn(move || {
            let end = http.read_events(&reading, &activity, &sender);
            let _ = sender.send(StreamMessage::End(end));
        });
        let url = self.http.url.clone();
        let opening = tokio::time::sleep(STREAM_OPEN_TIMEOUT);
        tokio::pin!(opening);
        let mut opened = false;
        let reason: Option<AgentError> = loop {
            tokio::select! {
                () = &mut opening, if !opened => {
                    break Some(remote_error(OPENCODE_REMOTE_LOST, &format!("The OpenCode server at {url} sent no events in time.")));
                }
                () = stop.notified() => {
                    break if lock(&self.state).closed { None } else { Some(closed_error()) };
                }
                message = messages.recv() => match message {
                    Some(StreamMessage::Event(kind, data)) => {
                        if kind == "server.connected" {
                            opened = true;
                            ready.send_replace(Some(Ok(())));
                            continue;
                        }
                        self.handle_event(&kind, &data).await;
                    }
                    Some(StreamMessage::End(Err(failure))) => {
                        break if abort.load(Ordering::SeqCst) && lock(&self.state).closed { None } else { Some(failure_error(&failure)) };
                    }
                    Some(StreamMessage::End(Ok(()))) | None => {
                        break if abort.load(Ordering::SeqCst) && lock(&self.state).closed {
                            None
                        } else {
                            Some(remote_error(OPENCODE_REMOTE_LOST, &format!("The OpenCode server at {url} closed the connection.")))
                        };
                    }
                },
            }
        };
        abort.store(true, Ordering::SeqCst);
        {
            let mut state = lock(&self.state);
            if state.stream.as_ref().is_some_and(|stream| stream.serial == serial) {
                state.stream = None;
            }
        }
        let refused = reason.clone().unwrap_or_else(closed_error);
        if ready.borrow().is_none() {
            ready.send_replace(Some(Err(refused)));
        }
        if let Some(reason) = reason {
            self.fail_turns(reason);
        }
    }

    /// `#failTurns(reason)`.
    fn fail_turns(&self, reason: AgentError) {
        let turns: Vec<Arc<Turn>> = {
            let mut state = lock(&self.state);
            state.watching = false;
            state.sessions.values().filter_map(|session| session.turn.clone()).collect()
        };
        for turn in turns {
            if turn.cancelled() {
                turn.settle("cancelled");
            } else {
                turn.fail(reason.clone());
            }
        }
    }

    fn start_watch(self: &Arc<Self>) {
        let serial = {
            let mut state = lock(&self.state);
            if state.watching {
                return;
            }
            state.watching = true;
            state.watch_serial += 1;
            state.watch_serial
        };
        let agent = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(WATCH_INTERVAL).await;
                {
                    let state = lock(&agent.state);
                    if !state.watching || state.watch_serial != serial {
                        return;
                    }
                }
                agent.probe().await;
            }
        });
    }

    /// `#probe()`: a turn whose server stays silent checks that the server still answers.
    async fn probe(&self) {
        {
            let mut state = lock(&self.state);
            if !state.sessions.values().any(|session| session.turn.is_some()) {
                state.watching = false;
                return;
            }
        }
        if lock(&self.activity).elapsed() < SILENCE_PROBE {
            return;
        }
        match self.http.request("GET", "/api/info".into(), None, PROBE_TIMEOUT).await {
            Ok(_) => *lock(&self.activity) = Instant::now(),
            Err(failure) => {
                if let Some(stream) = lock(&self.state).stream.take() {
                    stream.abort.store(true, Ordering::SeqCst);
                    stream.stop.notify_one();
                }
                self.fail_turns(failure_error(&failure));
            }
        }
    }

    fn update(&self, session_id: &str, update: Value) {
        let _ = self.peer.notify("session/update", json!({ "sessionId": session_id, "update": update }));
    }

    /// `#handle(event)`: one event of the server's stream.
    async fn handle_event(self: &Arc<Self>, kind: &str, data: &Value) {
        let string = |key: &str| data.get(key).and_then(Value::as_str).map(str::to_string);
        if kind == "session.created" {
            if let (Some(parent), Some(child)) = (string("parentID"), string("sessionID")) {
                let mut state = lock(&self.state);
                if state.sessions.contains_key(&parent) || state.children.contains_key(&parent) {
                    let owner = state.children.get(&parent).cloned().unwrap_or(parent);
                    state.children.insert(child, owner);
                }
            }
            return;
        }
        if kind == "permission.asked" {
            let agent = Arc::clone(self);
            let data = data.clone();
            tokio::spawn(async move { agent.ask_permission(&data).await });
            return;
        }
        let Some(id) = string("sessionID").filter(|id| lock(&self.state).sessions.contains_key(id)) else { return };
        let delta = || text_of(data.get("delta")).map(str::to_string);
        let any_text = |key: &str| match data.get(key) {
            Some(Value::String(text)) => text.clone(),
            Some(Value::Null) | None => String::new(),
            Some(other) => other.to_string(),
        };
        let call_id = || match data.get("id") {
            Some(Value::String(text)) => text.clone(),
            Some(Value::Null) | None => String::new(),
            Some(other) => other.to_string(),
        };
        match kind {
            "session.text.delta" => {
                if let Some(delta) = delta() {
                    let message = any_text("assistantMessageID");
                    self.update(&id, json!({ "sessionUpdate": "agent_message_chunk", "messageId": message, "content": { "type": "text", "text": delta } }));
                }
            }
            "session.reasoning.delta" => {
                if let Some(delta) = delta() {
                    let ordinal = match data.get("ordinal") {
                        Some(Value::Null) | None => "0".to_string(),
                        Some(Value::String(text)) => text.clone(),
                        Some(other) => other.to_string(),
                    };
                    let message = format!("{}:{ordinal}", any_text("assistantMessageID"));
                    self.update(&id, json!({ "sessionUpdate": "agent_thought_chunk", "messageId": message, "content": { "type": "text", "text": delta } }));
                }
            }
            "session.tool.input.started" => {
                let call = call_id();
                let name = string("name").unwrap_or_else(|| "tool".into());
                if let Some(session) = lock(&self.state).sessions.get_mut(&id) {
                    session.tools.insert(call.clone(), name.clone());
                }
                self.update(
                    &id,
                    json!({ "sessionUpdate": "tool_call", "toolCallId": call, "title": name, "kind": tool_kind(&name), "status": "pending", "rawInput": {} }),
                );
            }
            "session.tool.called" => {
                let call = call_id();
                let name = lock(&self.state).sessions.get(&id).and_then(|s| s.tools.get(&call).cloned()).unwrap_or_else(|| "tool".into());
                let input = data.get("input").filter(|i| i.is_object()).cloned().unwrap_or_else(|| json!({}));
                self.update(
                    &id,
                    json!({
                        "sessionUpdate": "tool_call_update", "toolCallId": call, "status": "in_progress",
                        "kind": tool_kind(&name), "title": tool_title(&name, &input), "rawInput": input,
                    }),
                );
            }
            "session.tool.success" => {
                let call = call_id();
                if let Some(session) = lock(&self.state).sessions.get_mut(&id) {
                    session.tools.remove(&call);
                }
                let raw = match data.get("metadata").filter(|m| m.is_object()) {
                    Some(metadata) => json!({ "metadata": metadata }),
                    None => json!({}),
                };
                self.update(
                    &id,
                    json!({ "sessionUpdate": "tool_call_update", "toolCallId": call, "status": "completed", "content": tool_content(data.get("content")), "rawOutput": raw }),
                );
            }
            "session.tool.failed" => {
                let call = call_id();
                if let Some(session) = lock(&self.state).sessions.get_mut(&id) {
                    session.tools.remove(&call);
                }
                let error = data.get("error").and_then(|e| e.get("message")).and_then(Value::as_str).unwrap_or_default().to_string();
                let mut content = tool_content(data.get("content"));
                content.push(json!({ "type": "content", "content": { "type": "text", "text": error } }));
                let mut raw = Map::new();
                if let Some(metadata) = data.get("metadata").filter(|m| m.is_object()) {
                    raw.insert("metadata".into(), metadata.clone());
                }
                raw.insert("error".into(), json!(error));
                self.update(
                    &id,
                    json!({ "sessionUpdate": "tool_call_update", "toolCallId": call, "status": "failed", "content": content, "rawOutput": raw }),
                );
            }
            "session.step.ended" => {
                let context = {
                    let state = lock(&self.state);
                    let model = state.sessions.get(&id).and_then(|session| session.model.clone());
                    model.and_then(|model| {
                        state
                            .models
                            .as_ref()?
                            .list
                            .iter()
                            .find(|candidate| candidate.provider_id == model.provider_id && candidate.model_id == model.id)?
                            .context
                    })
                };
                let used = total_tokens(data.get("tokens"));
                if let Some(size) = context.filter(|size| *size != 0.0)
                    && used > 0.0
                {
                    let mut update = json!({ "sessionUpdate": "usage_update", "used": number(used), "size": number(size) });
                    if let Some(cost) = data.get("cost").filter(|c| c.is_number()) {
                        update["cost"] = json!({ "amount": cost, "currency": "USD" });
                    }
                    self.update(&id, update);
                }
            }
            "session.retry.scheduled" => {
                let next = data.get("at").and_then(Value::as_f64).and_then(iso_time);
                self.update(
                    &id,
                    json!({
                        "sessionUpdate": "session_info_update",
                        "_meta": { "opencode/retry": { "attempt": data.get("attempt"), "nextRetryAt": next, "error": data.get("error") } },
                    }),
                );
            }
            "session.execution.succeeded" => {
                if let Some(turn) = self.turn_of(&id) {
                    turn.settle(if turn.cancelled() { "cancelled" } else { "end_turn" });
                }
            }
            "session.execution.interrupted" => {
                if let Some(turn) = self.turn_of(&id) {
                    turn.settle("cancelled");
                }
            }
            "session.execution.failed" => {
                let Some(turn) = self.turn_of(&id) else { return };
                if turn.cancelled() {
                    turn.settle("cancelled");
                    return;
                }
                let error = data.get("error").filter(|e| e.is_object());
                let kind = error.and_then(|e| e.get("type")).and_then(Value::as_str).unwrap_or("provider.unknown").to_string();
                let message = error.and_then(|e| e.get("message")).and_then(Value::as_str).unwrap_or(&kind).to_string();
                turn.fail(if kind == "provider.auth" {
                    AgentError {
                        code: -32000,
                        message: format!("Authentication required: {message}"),
                        data: Some(json!({ "errorName": kind, "message": message })),
                    }
                } else {
                    remote_error(&kind, &message)
                });
            }
            _ => {}
        }
    }

    fn turn_of(&self, session_id: &str) -> Option<Arc<Turn>> {
        lock(&self.state).sessions.get(session_id).and_then(|session| session.turn.clone())
    }

    /// `#askPermission(data)`: the server asks before a shell command or an edit.
    async fn ask_permission(&self, data: &Value) {
        let Some(asked) = data.get("sessionID").and_then(Value::as_str).map(str::to_string) else { return };
        let Some(request_id) = data.get("id").and_then(Value::as_str).map(str::to_string) else { return };
        let (owner, name_of_call) = {
            let state = lock(&self.state);
            let owner = if state.sessions.contains_key(&asked) { Some(asked.clone()) } else { state.children.get(&asked).cloned() };
            let Some(owner) = owner else { return };
            let source = data.get("source").filter(|s| s.is_object());
            let call = source.and_then(|s| s.get("id")).and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| request_id.clone());
            let name = state.sessions.get(&owner).and_then(|session| session.tools.get(&call).cloned());
            (owner, (call, name))
        };
        let (call_id, name) = name_of_call;
        let action = data.get("action").and_then(Value::as_str).unwrap_or("tool").to_string();
        let resources: Vec<String> = data
            .get("resources")
            .and_then(Value::as_array)
            .map(|list| list.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default();
        let name = name.unwrap_or_else(|| action.clone());
        let saves = data.get("save").and_then(Value::as_array).is_some_and(|list| !list.is_empty());
        let title = if resources.is_empty() { action.clone() } else { format!("{action}: {}", resources.join(", ")) };
        let mut options = vec![json!({ "optionId": "once", "kind": "allow_once", "name": "Allow once" })];
        if saves {
            options.push(json!({ "optionId": "always", "kind": "allow_always", "name": "Always allow" }));
        }
        options.push(json!({ "optionId": "reject", "kind": "reject_once", "name": "Reject" }));
        let request = json!({
            "sessionId": owner,
            "toolCall": {
                "toolCallId": call_id, "title": title, "kind": tool_kind(&name), "status": "pending",
                "rawInput": { "action": action, "resources": resources },
            },
            "options": options,
        });
        let answer = self.peer.request("session/request_permission", request, PERMISSION_WAIT).await.ok();
        let outcome = answer.as_ref().and_then(|a| a.get("outcome"));
        let decision = match (outcome.and_then(|o| o.get("outcome")).and_then(Value::as_str), outcome.and_then(|o| o.get("optionId")).and_then(Value::as_str)) {
            (Some("selected"), Some(option @ ("once" | "always"))) => option.to_string(),
            _ => "reject".to_string(),
        };
        if let Err(failure) = self
            .http
            .request(
                "POST",
                format!("/api/session/{}/permission/{}/reply", encode(&asked), encode(&request_id)),
                Some(json!({ "decision": decision })),
                REQUEST_TIMEOUT,
            )
            .await
        {
            tracing::warn!(kind = ?failure.kind, "The OpenCode server did not take a permission reply: {}", redact(&failure.message));
        }
    }
}

/// A server message for the log, with the registered secrets (the server password) taken out.
fn redact(text: &str) -> String {
    codebot_runtime::redaction::redact_text(text)
}

/// `new Date(ms).toISOString()`.
fn iso_time(ms: f64) -> Option<String> {
    if !ms.is_finite() {
        return None;
    }
    let ms = ms as i64;
    let (secs, millis) = (ms.div_euclid(1000), ms.rem_euclid(1000));
    let days = secs.div_euclid(86_400);
    let rest = secs.rem_euclid(86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    Some(format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{millis:03}Z", rest / 3600, rest % 3600 / 60, rest % 60))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_time_matches_javascript() {
        assert_eq!(iso_time(0.0).as_deref(), Some("1970-01-01T00:00:00.000Z"));
        assert_eq!(iso_time(1_765_584_000_123.0).as_deref(), Some("2025-12-13T00:00:00.123Z"));
    }

    #[test]
    fn encode_matches_encode_uri_component() {
        assert_eq!(encode("ses_a b/ü"), "ses_a%20b%2F%C3%BC");
    }
}
