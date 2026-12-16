//! `src/backend/mcp-oauth-proxy.ts` and `src/main/mcp-oauth-proxy-store.ts`: the MCP sign-in proxy.
//!
//! An agent never gets the OAuth token of a signed-in web MCP server. It gets a local address
//! (`http://127.0.0.1:<port>/mcp/<route>[/<agent key>]`) and a bearer that is an HMAC of that path with the proxy's
//! secret. The proxy checks the bearer, adds the stored token (refreshed when the server refuses it), and relays the
//! request and the streamed answer. A refused sign-in becomes a JSON-RPC error that tells the agent what the user
//! must do. The port and the secret are kept in `codebot-mcp-oauth-proxy-v1.json` (encrypted with the app's secret
//! cipher, the format of the Electron app), so the agents keep their address across restarts.
//!
//! The tokens, the secret and the bearers are never logged; each goes to the process redaction list.
use crate::fetch::{FetchRequest, FetchResponse, Redirect, SharedFetch};
use crate::oauth::{CipherSource, register_secret_value};
use crate::texts::text;
use crate::{BoxFuture, Code, Failure};
use base64::Engine as _;
use bytes::Bytes;
use hyper::body::{Body, Frame, Incoming, SizeHint};
use hyper::header::HeaderValue;
use hyper::{Method, Request, Response, StatusCode};
use serde_json::{Value, json};
use sha2::Digest as _;
use std::collections::HashMap;
use std::convert::Infallible;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// `MCP_OAUTH_PROXY_FILE` of `application-services.ts`.
pub const MCP_OAUTH_PROXY_FILE: &str = "codebot-mcp-oauth-proxy-v1.json";
const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;
const POST_HEADER_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const OTHER_HEADER_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_REDIRECTS: usize = 3;
const SIGN_IN_NEEDED_CODE: i64 = -32001;
const MAX_INITIALIZE_BYTES: usize = 64 * 1024;
const MAX_AGENT_NAME_LENGTH: usize = 80;

const FORWARDED_REQUEST_HEADERS: &[&str] =
    &["accept", "content-type", "mcp-session-id", "mcp-protocol-version", "mcp-method", "mcp-name", "last-event-id"];
const FORWARDED_REQUEST_HEADER_PREFIX: &str = "mcp-param-";
const FORWARDED_RESPONSE_HEADERS: &[&str] = &["content-type", "cache-control", "mcp-session-id", "mcp-protocol-version"];

/// `McpOAuthProxySettings`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxySettings {
    pub port: Option<u16>,
    pub secret: String,
}

/// `McpOAuthProxySettingsStore`.
pub trait ProxySettingsStore: Send + Sync {
    fn read(&self) -> Option<ProxySettings>;
    fn write(&self, settings: &ProxySettings) -> Result<(), String>;
}

/// `McpOAuthProxyTarget`: the server's address, its saved headers and the stored token.
pub struct ProxyTarget {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub token: String,
}

/// What the proxy asks the gateway (`McpOAuthProxyOptions`).
pub trait ProxyBackend: Send + Sync {
    /// `target(route)`: `None` when no signed-in server has the route (or its sign-in ended).
    fn target<'a>(&'a self, route: &'a str) -> BoxFuture<'a, Result<Option<ProxyTarget>, Failure>>;
    /// `refresh(url, rejected)`.
    fn refresh<'a>(&'a self, url: &'a str, rejected: &'a str) -> BoxFuture<'a, Result<Option<String>, Failure>>;
    /// `scopeRefused(url, rejected, scope)`.
    fn scope_refused(&self, url: &str, rejected: &str, scope: Option<&str>) -> Result<(), Failure>;
    /// `signInEnded(url)`.
    fn sign_in_ended(&self, url: &str) -> bool;
    /// `client.version`: `None` leaves the `clientInfo` of the agent as it is.
    fn client_version(&self) -> Option<String>;
    /// `client.agentName(agentKey)`.
    fn agent_name(&self, agent_key: &str) -> Option<String>;
}

/// The settings file: `{ version: 1, value: base64(encrypt(JSON({ port, secret }))) }`.
pub struct ProxySettingsFile {
    path: PathBuf,
    cipher: CipherSource,
    settings: Mutex<Option<Option<ProxySettings>>>,
}

impl ProxySettingsFile {
    pub fn new(path: PathBuf, cipher: CipherSource) -> Self {
        Self { path, cipher, settings: Mutex::new(None) }
    }

    fn load(&self) -> Option<ProxySettings> {
        let content = match std::fs::read(&self.path) {
            Ok(content) => content,
            Err(error) => {
                if error.kind() != std::io::ErrorKind::NotFound {
                    tracing::warn!(target: "mcp-oauth-proxy", kind = ?error.kind(), "CodeBot could not read the MCP sign-in proxy file. A new port is used.");
                }
                return None;
            }
        };
        let cipher = (self.cipher)()?;
        let stored: Value = serde_json::from_slice(&content).ok()?;
        if stored["version"] != json!(1) {
            return None;
        }
        let sealed = base64::engine::general_purpose::STANDARD.decode(stored["value"].as_str()?).ok()?;
        let plain = match cipher.decrypt(&sealed) {
            Ok(plain) => plain,
            Err(_) => {
                tracing::warn!(target: "mcp-oauth-proxy", "CodeBot could not read the MCP sign-in proxy file. A new port is used.");
                return None;
            }
        };
        let value: Value = serde_json::from_str(&plain).ok()?;
        let secret = value["secret"].as_str().filter(|secret| secret.len() >= 32)?.to_owned();
        let port = match &value["port"] {
            Value::Null => None,
            port => Some(u16::try_from(port.as_u64()?).ok().filter(|port| *port > 0)?),
        };
        register_secret_value(&secret);
        Some(ProxySettings { port, secret })
    }
}

impl ProxySettingsStore for ProxySettingsFile {
    fn read(&self) -> Option<ProxySettings> {
        let mut settings = self.settings.lock().unwrap_or_else(PoisonError::into_inner);
        if settings.is_none() {
            *settings = Some(self.load());
        }
        settings.clone().flatten()
    }

    fn write(&self, settings: &ProxySettings) -> Result<(), String> {
        let cipher = (self.cipher)().ok_or_else(|| "The secret storage of this computer is not ready.".to_owned())?;
        let plain = json!({ "port": settings.port, "secret": settings.secret }).to_string();
        let sealed = cipher.encrypt(&plain)?;
        let content =
            format!("{}\n", json!({ "version": 1, "value": base64::engine::general_purpose::STANDARD.encode(sealed) }));
        crate::oauth::write_private_file(&self.path, content.as_bytes())
            .map_err(|error| format!("The MCP sign-in proxy file could not be saved ({:?}).", error.kind()))?;
        *self.settings.lock().unwrap_or_else(PoisonError::into_inner) = Some(Some(settings.clone()));
        Ok(())
    }
}

/// `McpOAuthProxyRoute`: the address and the bearer that an agent gets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyRoute {
    pub url: String,
    pub bearer: String,
}

struct Running {
    port: u16,
    secret: String,
    stop: CancellationToken,
}

#[derive(Default)]
struct ProxyState {
    running: Option<Arc<Running>>,
    /// Per path: an `initialize` that got no good answer, and whether the gateway reported it.
    failed_starts: HashMap<String, bool>,
    attempts: HashMap<String, u32>,
}

struct ProxyInner {
    backend: Arc<dyn ProxyBackend>,
    settings: Option<Arc<dyn ProxySettingsStore>>,
    fetch: SharedFetch,
    state: Mutex<ProxyState>,
    starting: Mutex<()>,
}

/// `McpOAuthProxy`.
#[derive(Clone)]
pub struct McpOAuthProxy {
    inner: Arc<ProxyInner>,
}

impl McpOAuthProxy {
    pub fn new(backend: Arc<dyn ProxyBackend>, settings: Option<Arc<dyn ProxySettingsStore>>, fetch: SharedFetch) -> Self {
        Self {
            inner: Arc::new(ProxyInner {
                backend,
                settings,
                fetch,
                state: Mutex::default(),
                starting: Mutex::new(()),
            }),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, ProxyState> {
        self.inner.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `route(route, agentKey)`: starts the proxy on first use.
    pub fn route(&self, route: &str, agent_key: Option<&str>) -> Result<ProxyRoute, Failure> {
        let running = self.start()?;
        let path = match agent_key {
            Some(agent_key) => format!("{route}/{agent_key}"),
            None => route.to_owned(),
        };
        let bearer = route_bearer(&running.secret, &path);
        register_secret_value(&bearer);
        let mut state = self.state();
        let mut attempt = state.attempts.get(&path).copied().unwrap_or(0);
        if state.failed_starts.remove(&path).is_some() {
            attempt += 1;
            state.attempts.insert(path.clone(), attempt);
        }
        let query = if attempt > 0 { format!("?attempt={attempt}") } else { String::new() };
        Ok(ProxyRoute { url: format!("http://127.0.0.1:{}/mcp/{path}{query}", running.port), bearer })
    }

    /// `failedStart(route)`: an `initialize` through the route failed and was not reported yet.
    pub fn failed_start(&self, route: &str) -> bool {
        self.state().failed_starts.iter().any(|(path, reported)| !reported && on_route(path, route))
    }

    /// `reportedFailedStart(route)`.
    pub fn reported_failed_start(&self, route: &str) {
        for (path, reported) in &mut self.state().failed_starts {
            if on_route(path, route) {
                *reported = true;
            }
        }
    }

    /// `identity()`: changes when the port or the secret changes (the agents then get new addresses).
    pub fn identity(&self) -> Result<String, Failure> {
        let running = self.start()?;
        Ok(hex(&sha2::Sha256::digest(format!("{}\u{0}{}", running.port, running.secret).as_bytes())))
    }

    /// `close()`.
    pub fn close(&self) {
        let mut state = self.state();
        if let Some(running) = state.running.take() {
            running.stop.cancel();
        }
        state.failed_starts.clear();
        state.attempts.clear();
    }

    fn start(&self) -> Result<Arc<Running>, Failure> {
        let _starting = self.inner.starting.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(running) = self.state().running.clone() {
            return Ok(running);
        }
        let runtime = tokio::runtime::Handle::try_current()
            .map_err(|_| Failure::error("The MCP sign-in proxy has no runtime."))?;
        let saved = self.inner.settings.as_ref().and_then(|settings| settings.read());
        let listener = match saved.as_ref().and_then(|saved| saved.port) {
            Some(port) => std::net::TcpListener::bind(("127.0.0.1", port))
                .or_else(|_| std::net::TcpListener::bind(("127.0.0.1", 0))),
            None => std::net::TcpListener::bind(("127.0.0.1", 0)),
        }
        .map_err(|error| Failure::error(format!("The MCP sign-in proxy could not listen ({:?}).", error.kind())))?;
        let port = listener
            .local_addr()
            .map_err(|_| Failure::error("The MCP sign-in proxy has no loopback port."))?
            .port();
        listener.set_nonblocking(true).map_err(|error| Failure::error(format!("{:?}", error.kind())))?;
        let listener = {
            let _entered = runtime.enter();
            tokio::net::TcpListener::from_std(listener).map_err(|error| Failure::error(format!("{:?}", error.kind())))?
        };
        let secret = match &saved {
            Some(saved) if saved.port.is_none() || saved.port == Some(port) => saved.secret.clone(),
            _ => base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>()),
        };
        register_secret_value(&secret);
        let running = Arc::new(Running { port, secret: secret.clone(), stop: CancellationToken::new() });
        let changed = saved.as_ref().is_none_or(|saved| saved.port != Some(port) || saved.secret != secret);
        if let (Some(settings), true) = (&self.inner.settings, changed)
            && let Err(error) = settings.write(&ProxySettings { port: Some(port), secret })
        {
            tracing::warn!(target: "mcp-oauth-proxy", error = %error, "The MCP sign-in proxy port could not be saved.");
        }
        let inner = Arc::clone(&self.inner);
        let serving = Arc::clone(&running);
        runtime.spawn(async move {
            loop {
                let accepted = tokio::select! {
                    () = serving.stop.cancelled() => return,
                    accepted = listener.accept() => accepted,
                };
                let Ok((stream, _)) = accepted else { continue };
                let inner = Arc::clone(&inner);
                let running = Arc::clone(&serving);
                tokio::spawn(async move {
                    let service = hyper::service::service_fn(move |request| {
                        let inner = Arc::clone(&inner);
                        let running = Arc::clone(&running);
                        async move { Ok::<_, Infallible>(handle(inner, running, request).await) }
                    });
                    let _ = hyper::server::conn::http1::Builder::new().serve_connection(Io(stream), service).await;
                });
            }
        });
        self.state().running = Some(Arc::clone(&running));
        Ok(running)
    }
}

fn on_route(path: &str, route: &str) -> bool {
    path == route || path.starts_with(&format!("{route}/"))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// HMAC-SHA256 (RFC 2104).
fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    const BLOCK: usize = 64;
    let mut block = [0u8; BLOCK];
    if key.len() > BLOCK {
        block[..32].copy_from_slice(&sha2::Sha256::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let mut inner = sha2::Sha256::new();
    inner.update(block.map(|byte| byte ^ 0x36));
    inner.update(message);
    let inner = inner.finalize();
    let mut outer = sha2::Sha256::new();
    outer.update(block.map(|byte| byte ^ 0x5c));
    outer.update(inner);
    outer.finalize().into()
}

/// `routeBearer(secret, route)`.
fn route_bearer(secret: &str, route: &str) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(hmac_sha256(secret.as_bytes(), route.as_bytes()))
}

/// `mcpOAuthProxyRoute(mcpServerId, url)`.
pub fn mcp_oauth_proxy_route(mcp_server_id: &str, url: &str) -> String {
    hex(&sha2::Sha256::digest(format!("{mcp_server_id}\u{0}{url}").as_bytes()))[..32].to_owned()
}

/// `mcpOAuthProxyAgentKey(agentId)`.
pub fn mcp_oauth_proxy_agent_key(agent_id: &str) -> String {
    hex(&sha2::Sha256::digest(format!("agent\u{0}{agent_id}").as_bytes()))[..32].to_owned()
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    left.len() == right.len() && left.iter().zip(right).fold(0u8, |diff, (a, b)| diff | (a ^ b)) == 0
}

fn is_route_part(part: &str) -> bool {
    part.len() == 32 && part.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// The route and the agent key of `/mcp/<route>[/<agent key>]`.
fn parse_path(path: &str) -> Option<(String, Option<String>)> {
    let rest = path.strip_prefix("/mcp/")?;
    let mut parts = rest.split('/');
    let route = parts.next().filter(|part| is_route_part(part))?;
    let agent = match parts.next() {
        None => None,
        Some(part) if is_route_part(part) => Some(part.to_owned()),
        Some(_) => return None,
    };
    if parts.next().is_some() {
        return None;
    }
    Some((route.to_owned(), agent))
}

fn header(request: &Request<Incoming>, name: &str) -> Option<String> {
    request.headers().get(name).and_then(|value| value.to_str().ok()).map(str::to_owned)
}

async fn handle(inner: Arc<ProxyInner>, running: Arc<Running>, request: Request<Incoming>) -> Response<ProxyBody> {
    let host = header(&request, "host");
    let allowed = host.as_deref().is_some_and(|host| {
        host == format!("127.0.0.1:{}", running.port) || host == format!("localhost:{}", running.port)
    });
    if !allowed {
        return refuse(StatusCode::FORBIDDEN);
    }
    let Some((route, agent_key)) = parse_path(request.uri().path()) else { return refuse(StatusCode::FORBIDDEN) };
    let path = match &agent_key {
        Some(agent_key) => format!("{route}/{agent_key}"),
        None => route.clone(),
    };
    let bearer = route_bearer(&running.secret, &path);
    let authorized = header(&request, "authorization")
        .and_then(|value| value.strip_prefix("Bearer ").map(str::to_owned))
        .is_some_and(|candidate| constant_time_eq(candidate.as_bytes(), bearer.as_bytes()));
    if !authorized {
        return refuse(StatusCode::FORBIDDEN);
    }
    let method = request.method().clone();
    if method != Method::POST && method != Method::GET && method != Method::DELETE {
        let mut response = empty(StatusCode::METHOD_NOT_ALLOWED);
        response.headers_mut().insert("allow", HeaderValue::from_static("POST, GET, DELETE"));
        return response;
    }
    let headers: Vec<(String, String)> = request
        .headers()
        .iter()
        .filter_map(|(name, value)| value.to_str().ok().map(|value| (name.as_str().to_owned(), value.to_owned())))
        .collect();
    let body = if method == Method::POST {
        match read_body(request.into_body()).await {
            Some(body) => Some(body),
            None => return refuse(StatusCode::PAYLOAD_TOO_LARGE),
        }
    } else {
        None
    };
    let content_type = headers.iter().find(|(name, _)| name == "content-type").map(|(_, value)| value.clone());
    let initialize = body.as_deref().is_some_and(|body| initialize_request(body, content_type.as_deref()).is_some());
    let mut answered = false;
    let relayed =
        relay(&inner, &headers, method.as_str(), body, &route, agent_key.as_deref(), &mut answered).await;
    if initialize {
        let mut state = inner.state.lock().unwrap_or_else(PoisonError::into_inner);
        if answered {
            state.failed_starts.remove(&path);
        } else {
            state.failed_starts.insert(path, false);
        }
    }
    match relayed {
        Ok(response) => response,
        Err(failure) => {
            tracing::warn!(
                target: "mcp-oauth-proxy",
                cause = %codebot_runtime::redaction::redact_text(&failure.message),
                "An MCP request through the sign-in proxy failed."
            );
            json_response(
                StatusCode::BAD_GATEWAY,
                &json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32603, "message": text("error.backend.mcpServerUnreachable") } }),
            )
        }
    }
}

async fn read_body(mut body: Incoming) -> Option<Vec<u8>> {
    let mut all = Vec::new();
    loop {
        let frame = std::future::poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await;
        match frame {
            None => return Some(all),
            Some(Err(_)) => return Some(all),
            Some(Ok(frame)) => {
                if let Ok(data) = frame.into_data() {
                    all.extend_from_slice(&data);
                    if all.len() > MAX_BODY_BYTES {
                        return None;
                    }
                }
            }
        }
    }
}

/// What the server answered when it refused the token (`UpstreamRefusal`).
struct Refusal {
    challenge_error: Option<String>,
    renewed: bool,
}

enum Upstream {
    Answer(FetchResponse),
    Refused(Refusal),
}

#[allow(clippy::too_many_arguments)]
async fn relay(
    inner: &ProxyInner,
    headers: &[(String, String)],
    method: &str,
    body: Option<Vec<u8>>,
    route: &str,
    agent_key: Option<&str>,
    answered: &mut bool,
) -> Result<Response<ProxyBody>, Failure> {
    let Some(target) = inner.backend.target(route).await? else {
        return Ok(refuse_requests(method, body.as_deref(), &text("error.backend.mcpOAuthSignInNeeded")));
    };
    register_secret_value(&target.token);
    let content_type = headers.iter().find(|(name, _)| name == "content-type").map(|(_, value)| value.as_str());
    let body = match (body, inner.backend.client_version()) {
        (Some(body), Some(version)) => {
            Some(with_client_info(&body, content_type, &version, agent_key.and_then(|key| inner.backend.agent_name(key))))
        }
        (body, _) => body,
    };
    let signal = CancellationToken::new();
    let (upstream, token) = forward(inner, &target, headers, method, body.as_deref(), &signal).await?;
    let mut upstream = match upstream {
        Upstream::Answer(answer) => answer,
        Upstream::Refused(refusal) => {
            let ended = inner.backend.sign_in_ended(&target.url);
            tracing::warn!(
                target: "mcp-oauth-proxy",
                challenge_error = ?refusal.challenge_error,
                renewed = refusal.renewed,
                sign_in_active = !ended,
                "The MCP server refused a request with the sign-in of this computer."
            );
            let key = if ended {
                "error.backend.mcpOAuthSignInNeeded"
            } else if refusal.renewed {
                "error.backend.mcpOAuthRequestRefused"
            } else {
                "error.backend.mcpOAuthRenewalFailed"
            };
            return Ok(refuse_requests(method, body.as_deref(), &text(key)));
        }
    };
    if upstream.status == 403
        && let Some(scope) = insufficient_scope_challenge(&upstream.header("www-authenticate").unwrap_or_default())
    {
        upstream.cancel_body();
        inner.backend.scope_refused(&target.url, &token, scope.as_deref())?;
        tracing::warn!(target: "mcp-oauth-proxy", "The MCP server asked for more access than the sign-in of this computer gives.");
        return Ok(refuse_requests(method, body.as_deref(), &text("error.backend.mcpOAuthScopeNeeded")));
    }
    if upstream.status == 400
        && method == "POST"
        && let Some(methods) = notification_methods(body.as_deref())
    {
        upstream.cancel_body();
        tracing::warn!(target: "mcp-oauth-proxy", methods = ?methods, "The MCP server refused a notification. The sign-in proxy accepted it.");
        return Ok(empty(StatusCode::ACCEPTED));
    }
    *answered = upstream.ok();
    let status = StatusCode::from_u16(upstream.status).unwrap_or(StatusCode::BAD_GATEWAY);
    let forwarded: Vec<(&str, String)> =
        FORWARDED_RESPONSE_HEADERS.iter().filter_map(|name| upstream.header(name).map(|value| (*name, value))).collect();
    let body = if upstream.has_body() {
        let (sender, receiver) = mpsc::channel::<Bytes>(8);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = sender.closed() => {
                        signal.cancel();
                        return;
                    }
                    chunk = upstream.chunk() => match chunk {
                        Ok(Some(chunk)) => {
                            if sender.send(chunk).await.is_err() {
                                signal.cancel();
                                return;
                            }
                        }
                        Ok(None) | Err(_) => return,
                    }
                }
            }
        });
        ProxyBody::stream(receiver)
    } else {
        ProxyBody::full(Bytes::new())
    };
    let mut response = Response::new(body);
    *response.status_mut() = status;
    for (name, value) in forwarded {
        if let Ok(value) = HeaderValue::from_str(&value) {
            response.headers_mut().insert(name, value);
        }
    }
    Ok(response)
}

/// `#forward(target, ...)`: one request with the stored token; a 401 refreshes the token and tries once more.
async fn forward(
    inner: &ProxyInner,
    target: &ProxyTarget,
    headers: &[(String, String)],
    method: &str,
    body: Option<&[u8]>,
    signal: &CancellationToken,
) -> Result<(Upstream, String), Failure> {
    let mut first = send(inner, target, &target.token, headers, method, body, signal).await?;
    if first.status != 401 {
        return Ok((Upstream::Answer(first), target.token.clone()));
    }
    first.cancel_body();
    let challenge = challenge_error(&first);
    let Some(renewed) = inner.backend.refresh(&target.url, &target.token).await? else {
        return Ok((Upstream::Refused(Refusal { challenge_error: challenge, renewed: false }), target.token.clone()));
    };
    register_secret_value(&renewed);
    let mut second = send(inner, target, &renewed, headers, method, body, signal).await?;
    if second.status != 401 {
        return Ok((Upstream::Answer(second), renewed));
    }
    second.cancel_body();
    Ok((Upstream::Refused(Refusal { challenge_error: challenge_error(&second), renewed: true }), renewed))
}

/// `send(...)`: the request to the server, following 307 and 308 redirects on its own origin (at most 3).
async fn send(
    inner: &ProxyInner,
    target: &ProxyTarget,
    token: &str,
    headers: &[(String, String)],
    method: &str,
    body: Option<&[u8]>,
    signal: &CancellationToken,
) -> Result<FetchResponse, Failure> {
    let mut url = url::Url::parse(&target.url).map_err(|_| Failure::type_error("Invalid URL"))?;
    url.set_fragment(None);
    let origin = url.origin();
    let request_headers = upstream_headers(target, token, headers);
    let timeout = if method == "POST" { POST_HEADER_TIMEOUT } else { OTHER_HEADER_TIMEOUT };
    let mut hop = 0;
    loop {
        let request = FetchRequest {
            url: url.to_string(),
            method: method.to_owned(),
            headers: request_headers.clone(),
            body: body.map(<[u8]>::to_vec),
            redirect: Redirect::Manual,
            signal: Some(signal.clone()),
        };
        let mut answer = upstream_fetch(inner, request, signal, timeout).await?;
        if answer.status < 300 || answer.status >= 400 {
            return Ok(answer);
        }
        answer.cancel_body();
        let next = answer
            .header("location")
            .filter(|_| matches!(answer.status, 307 | 308))
            .and_then(|location| url.join(&location).ok());
        match next {
            Some(next) if next.origin() == origin && hop < MAX_REDIRECTS => {
                url = next;
                hop += 1;
            }
            _ => return Err(Failure::error("The MCP server redirected to another address.")),
        }
    }
}

fn upstream_headers(target: &ProxyTarget, token: &str, headers: &[(String, String)]) -> Vec<(String, String)> {
    let mut request = FetchRequest::default();
    for (key, value) in &target.headers {
        if !key.trim().eq_ignore_ascii_case("authorization") {
            request.set_header(key.trim(), value);
        }
    }
    for (name, value) in headers {
        if FORWARDED_REQUEST_HEADERS.contains(&name.as_str()) || name.starts_with(FORWARDED_REQUEST_HEADER_PREFIX) {
            request.set_header(name, value);
        }
    }
    request.set_header("authorization", &format!("Bearer {token}"));
    request.headers
}

/// `upstreamFetch(...)`: a connection that could not be opened is tried once more.
async fn upstream_fetch(
    inner: &ProxyInner,
    request: FetchRequest,
    signal: &CancellationToken,
    timeout: Duration,
) -> Result<FetchResponse, Failure> {
    let run = async {
        match inner.fetch.fetch(request.clone()).await {
            Ok(answer) => Ok(answer),
            Err(failure) if !signal.is_cancelled() && not_connected(&failure) => {
                tracing::info!(target: "mcp-oauth-proxy", "A connection to the MCP server could not be opened. It is tried once more.");
                inner.fetch.fetch(request).await
            }
            Err(failure) => Err(failure),
        }
    };
    match tokio::time::timeout(timeout, run).await {
        Ok(result) => result,
        Err(_) => {
            signal.cancel();
            Err(Failure::error("The MCP server did not answer in time."))
        }
    }
}

/// `notConnected(error)`: a connect failure, a connect timeout or a temporary name lookup failure.
fn not_connected(failure: &Failure) -> bool {
    let mut current = Some(failure);
    let mut depth = 0;
    while let Some(error) = current
        && depth < 4
    {
        let code = match &error.code {
            Some(Code::Text(code)) => code.as_str(),
            _ => "",
        };
        if code == "UND_ERR_CONNECT_TIMEOUT" || code == "EAI_AGAIN" || error.message.starts_with("connect ") {
            return true;
        }
        current = error.cause.as_deref();
        depth += 1;
    }
    false
}

fn challenge_error(answer: &FetchResponse) -> Option<String> {
    static ERROR: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r#"\berror="?([\w.-]{1,64})"#).expect("the error pattern"));
    let challenge = answer.header("www-authenticate")?;
    ERROR.captures(&challenge).map(|found| found[1].to_owned())
}

/// `insufficientScopeChallenge(challenge)`: `None` when the challenge is not `insufficient_scope`; else the scope
/// that it names, if any.
pub fn insufficient_scope_challenge(challenge: &str) -> Option<Option<String>> {
    static BEARER: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"(?i)(?:^|,)\s*bearer\b").expect("the bearer pattern"));
    static INSUFFICIENT: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"(?i)\berror\s*=\s*"?insufficient_scope\b"#).expect("the scope error pattern")
    });
    static SCOPE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"(?i)(?:^|[\s,])scope\s*=\s*(?:"([^"]{0,512})"|([^\s,"]{1,512})(?:[\s,]|$))"#)
            .expect("the scope pattern")
    });
    if !BEARER.is_match(challenge) || !INSUFFICIENT.is_match(challenge) {
        return None;
    }
    let scope = SCOPE
        .captures(challenge)
        .and_then(|found| found.get(1).or_else(|| found.get(2)).map(|value| value.as_str().trim().to_owned()))
        .filter(|scope| !scope.is_empty());
    Some(scope)
}

/// `initializeRequest(body, request)`: the parsed `initialize` request, if the body is one.
fn initialize_request(body: &[u8], content_type: Option<&str>) -> Option<serde_json::Map<String, Value>> {
    if body.len() > MAX_INITIALIZE_BYTES
        || !content_type.is_some_and(|value| value.to_ascii_lowercase().contains("json"))
        || !body.windows(12).any(|window| window == b"\"initialize\"")
    {
        return None;
    }
    let Ok(Value::Object(parsed)) = serde_json::from_slice::<Value>(body) else { return None };
    (parsed.get("method").and_then(Value::as_str) == Some("initialize")).then_some(parsed)
}

/// `withClientInfo(body, ...)`: the `initialize` request names CodeBot and the agent.
fn with_client_info(body: &[u8], content_type: Option<&str>, version: &str, agent_name: Option<String>) -> Vec<u8> {
    let Some(mut parsed) = initialize_request(body, content_type) else { return body.to_vec() };
    let Some(Value::Object(params)) = parsed.get("params").cloned() else { return body.to_vec() };
    let name = agent_name.map(|name| clean_agent_name(&name)).filter(|name| !name.is_empty());
    let mut params = params;
    params.insert(
        "clientInfo".to_owned(),
        json!({
            "name": "codebot",
            "title": name.map_or_else(|| "CodeBot".to_owned(), |name| format!("{name} (CodeBot)")),
            "version": version,
            "websiteUrl": "https://github.com/ibrahimbisen/CodeBot",
        }),
    );
    parsed.insert("params".to_owned(), Value::Object(params));
    Value::Object(parsed).to_string().into_bytes()
}

fn clean_agent_name(name: &str) -> String {
    let mut cleaned = String::new();
    let mut gap = false;
    for character in name.chars() {
        let control = character.is_control()
            || matches!(character, '\u{2028}' | '\u{2029}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}');
        if control {
            gap = true;
            continue;
        }
        if gap {
            cleaned.push(' ');
            gap = false;
        }
        cleaned.push(character);
    }
    let trimmed: String = cleaned.trim().chars().collect();
    let cut: Vec<u16> = trimmed.encode_utf16().take(MAX_AGENT_NAME_LENGTH).collect();
    String::from_utf16_lossy(&cut).trim().to_owned()
}

/// `notificationMethods(body)`: the methods when the body is only notifications (not `notifications/initialized`).
fn notification_methods(body: Option<&[u8]>) -> Option<Vec<String>> {
    let parsed: Value = serde_json::from_slice(body.filter(|body| !body.is_empty())?).ok()?;
    let messages = match parsed {
        Value::Array(items) => items,
        other => vec![other],
    };
    let mut methods = Vec::new();
    for item in &messages {
        let method = item.get("method").and_then(Value::as_str)?;
        if item.get("id").is_some() || method == "notifications/initialized" {
            return None;
        }
        methods.push(method.to_owned());
    }
    (!methods.is_empty()).then_some(methods)
}

/// `refuseRequests(response, method, body, message)`: a JSON-RPC error for each request of the body.
fn refuse_requests(method: &str, body: Option<&[u8]>, message: &str) -> Response<ProxyBody> {
    if method != "POST" {
        let mut response = empty(StatusCode::METHOD_NOT_ALLOWED);
        response.headers_mut().insert("allow", HeaderValue::from_static("POST"));
        return response;
    }
    let parsed: Value = body.and_then(|body| serde_json::from_slice(body).ok()).unwrap_or(Value::Null);
    let batch = parsed.is_array();
    let messages = match parsed {
        Value::Array(items) => items,
        other => vec![other],
    };
    let errors: Vec<Value> = messages
        .iter()
        .filter(|item| {
            item.get("method").is_some_and(Value::is_string)
                && item.get("id").is_some_and(|id| id.is_string() || id.is_number() || id.is_null())
        })
        .map(|item| json!({ "jsonrpc": "2.0", "id": item["id"], "error": { "code": SIGN_IN_NEEDED_CODE, "message": message } }))
        .collect();
    if errors.is_empty() {
        return empty(StatusCode::ACCEPTED);
    }
    let answer = if batch { Value::Array(errors) } else { errors.into_iter().next().unwrap_or(Value::Null) };
    json_response(StatusCode::OK, &answer)
}

fn refuse(status: StatusCode) -> Response<ProxyBody> {
    let error = if status == StatusCode::PAYLOAD_TOO_LARGE { "request_too_large" } else { "forbidden" };
    json_response(status, &json!({ "error": error }))
}

fn empty(status: StatusCode) -> Response<ProxyBody> {
    let mut response = Response::new(ProxyBody::full(Bytes::new()));
    *response.status_mut() = status;
    response
}

fn json_response(status: StatusCode, body: &Value) -> Response<ProxyBody> {
    let mut response = Response::new(ProxyBody::full(Bytes::from(body.to_string())));
    *response.status_mut() = status;
    response.headers_mut().insert(hyper::header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    response
}

/// The answer body: all at once, or the server's stream.
pub struct ProxyBody {
    full: Option<Bytes>,
    stream: Option<mpsc::Receiver<Bytes>>,
}

impl ProxyBody {
    fn full(bytes: Bytes) -> Self {
        ProxyBody { full: Some(bytes), stream: None }
    }

    fn stream(receiver: mpsc::Receiver<Bytes>) -> Self {
        ProxyBody { full: None, stream: Some(receiver) }
    }
}

impl Body for ProxyBody {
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

/// tokio IO for hyper (without hyper-util).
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bearers_routes_and_challenges() {
        // RFC 4231 test case 2.
        assert_eq!(
            hex(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        assert_eq!(mcp_oauth_proxy_route("id", "https://a.example/mcp").len(), 32);
        let route = "0123456789abcdef0123456789abcdef";
        assert_eq!(parse_path(&format!("/mcp/{route}")), Some((route.to_owned(), None)));
        assert_eq!(parse_path(&format!("/mcp/{route}/{route}")), Some((route.to_owned(), Some(route.to_owned()))));
        assert_eq!(parse_path("/mcp/xyz"), None);
        assert_eq!(
            insufficient_scope_challenge(r#"Bearer error="insufficient_scope", scope="read write""#),
            Some(Some("read write".to_owned()))
        );
        assert_eq!(insufficient_scope_challenge(r#"Bearer error="invalid_token""#), None);
        assert_eq!(notification_methods(Some(br#"{"jsonrpc":"2.0","method":"notifications/cancelled"}"#)), Some(vec!["notifications/cancelled".to_owned()]));
        assert_eq!(notification_methods(Some(br#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#)), None);
    }
}
