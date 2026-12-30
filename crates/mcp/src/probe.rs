//! `src/backend/mcp-probe.ts`: the test of an MCP server (connect, then count its tools page by page) and the call of
//! one of its tools, with the texts that the app shows for each failure.
//!
//! Each step has a time limit (30 seconds for a web server, 60 for a program; a sign-in adds 10 seconds to the first
//! try). When the limit ends, the running request is cancelled (the server gets `notifications/cancelled`) and the
//! connection is closed; a program that is still running gets SIGKILL.
//!
//! A web server that answers the classic handshake with 400 is tried once more with the client of the stateless
//! protocol `2026-07-28` ([`crate::modern`]); a 403 without a key looks up an authorization server
//! ([`crate::oauth_discovery`]) to tell whether the server offers a sign-in.
use crate::client::{CONNECTION_CLOSED, Client, RequestOptions, Transport};
use crate::fetch::{Fetch, FetchRequest, FetchResponse, SharedFetch};
use crate::http::{HttpAuth, HttpTransport};
use crate::js::{JsRecord, utf16_head, utf16_len};
use crate::modern::ModernClient;
use crate::oauth_discovery::names_authorization_server;
use crate::redaction::{redact_mcp_secrets, redact_mcp_values};
use crate::schema;
use crate::shapes::{
    EndpointAnswer, EndpointSource, McpEndpoint, McpToolRuntimes, Platform, ResolvedMcpServer, UsableMcpServer,
    clear_mcp_command_cache, mcp_launch_environment, usable_mcp_server,
};
use crate::stdio::{StdioParams, StdioTransport, default_environment};
use crate::texts::{Param, text, text_with};
use crate::{BoxFuture, Failure};
use codebot_runtime::tools::net::mcp::McpServerConfig;
use futures_util::FutureExt;
use regex::Regex;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

/// `MCP_PROBE_TIMEOUT_MS`.
pub const MCP_PROBE_TIMEOUT: Duration = Duration::from_millis(30_000);
/// `MCP_STDIO_PROBE_TIMEOUT_MS`.
pub const MCP_STDIO_PROBE_TIMEOUT: Duration = Duration::from_millis(60_000);
/// `MCP_TOOL_CALL_TIMEOUT_MS`.
pub const MCP_TOOL_CALL_TIMEOUT: Duration = Duration::from_millis(5 * 60_000);
/// `MCP_TOKEN_TIMEOUT_MS` (`mcp-oauth-provider.ts`).
pub const MCP_TOKEN_TIMEOUT: Duration = Duration::from_millis(10_000);
/// `MCP_PROBE_TOOL_NAMES`.
const MCP_PROBE_TOOL_NAMES: usize = 50;
/// `INPUT_LIMITS.mcpToolCount`.
pub const MCP_TOOL_COUNT: u64 = 10_000;
/// `INPUT_LIMITS.mcpErrorText`.
pub const MCP_ERROR_TEXT: usize = 2_000;
/// `MCP_STDERR_SHOWN`.
const MCP_STDERR_SHOWN: usize = 1_000;

/// `PROBE_CLIENT_INFO`.
const PROBE_CLIENT: (&str, &str) = ("codebot-probe", "1");

/// `probeTimeoutMs(config)`.
pub fn probe_timeout(config: &McpServerConfig) -> Duration {
    if config.transport == "stdio" { MCP_STDIO_PROBE_TIMEOUT } else { MCP_PROBE_TIMEOUT }
}

/// `McpProbeOutcome`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeOutcome {
    pub tool_count: u64,
    pub error: Option<String>,
    pub tools: Vec<String>,
    /// `sign_in` or `key`.
    pub needs: Option<&'static str>,
}

impl ProbeOutcome {
    pub fn to_json(&self) -> Value {
        json!({ "toolCount": self.tool_count, "error": self.error, "tools": self.tools, "needs": self.needs })
    }
}

/// `McpSignInPlace`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignInPlace {
    Here,
    Host,
}

impl SignInPlace {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "here" => Some(Self::Here),
            "host" => Some(Self::Host),
            _ => None,
        }
    }
}

/// `McpSignIn` of `mcp-oauth-provider.ts`: one sign-in that the probe may run.
pub trait McpSignIn: Send + Sync {
    /// `provider` (the transport's `authProvider`).
    fn provider(&self) -> Arc<dyn HttpAuth>;
    /// `signIn.watchRegistration(secureOAuthFetch({ resource, mcpTraffic: true }))`: the fetch of the MCP traffic.
    fn traffic_fetch(&self, resource: &str) -> SharedFetch;
    fn begin(&self) -> BoxFuture<'_, Result<bool, Failure>>;
    fn complete(&self) -> BoxFuture<'_, Result<(), Failure>>;
    fn abandon(&self);
    fn secrets(&self) -> Vec<String>;
    fn registration_failed(&self) -> bool;
    fn registration_unsupported(&self) -> bool;
    fn sign_in_server_missing(&self) -> bool;
    fn other_address(&self) -> Option<String>;
    fn registration_status(&self) -> Option<u16>;
    fn registration_redirect_refused(&self) -> bool;
    fn cancelled(&self) -> bool;
    fn exchange_failed(&self) -> bool;
}

/// `Pick<McpOAuthAuthority, "accessToken">`.
pub trait TokenSource: Send + Sync {
    fn access_token<'a>(&'a self, url: &'a str) -> BoxFuture<'a, Result<Option<String>, Failure>>;
}

/// `Pick<McpOAuthAuthority, "accessToken" | "signIn">`.
pub trait ProbeOAuth: TokenSource {
    fn sign_in(&self, url: &str) -> Option<Arc<dyn McpSignIn>>;
}

/// The stored token as the address's `authorization` (`{ url, authorization, proxied: false }`).
struct TokenEndpoint<'a>(&'a dyn TokenSource);

impl EndpointSource for TokenEndpoint<'_> {
    fn endpoint<'a>(
        &'a self,
        config: &'a McpServerConfig,
        _agent_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<EndpointAnswer, Failure>> {
        Box::pin(async move {
            let authorization = self.0.access_token(&config.url).await?;
            Ok(EndpointAnswer::Endpoint(McpEndpoint { url: config.url.clone(), authorization, proxied: false }))
        })
    }
}

/// What the probe needs besides the server: the fetch of the web traffic, the folders and the PATH.
#[derive(Clone)]
pub struct ProbeEnv {
    pub fetch: SharedFetch,
    pub platform: Platform,
}

impl ProbeEnv {
    pub fn current() -> Self {
        Self { fetch: crate::fetch::global(), platform: Platform::current() }
    }
}

// ---------------------------------------------------------------- the failure classes of the probe

/// `new McpTimeout(timeoutMs)`.
fn timed_out(timeout: Duration) -> Failure {
    let ms = timeout.as_millis() as u64;
    Failure::of("McpTimeout", "Error", format!("Timed out after {ms}ms.")).with_detail(crate::Detail::Timeout(ms))
}

/// `new McpServerExit(output, cut)`.
fn server_exit(output: String, cut: bool) -> Failure {
    Failure::of("McpServerExit", "Error", "The MCP server stopped before it answered.")
        .with_detail(crate::Detail::Exit { output, cut })
}

/// `boundedError(text)`.
pub fn bounded_error(text: &str) -> String {
    if utf16_len(text) <= MCP_ERROR_TEXT {
        return text.to_owned();
    }
    format!("{}…", utf16_head(text, MCP_ERROR_TEXT - 1))
}

static CREDENTIAL_HEADER: LazyLock<Regex> = LazyLock::new(|| Regex::new("(?i)auth|key|token|secret").expect("regex"));

/// `hasCredentialHeader(config)`.
pub fn has_credential_header(config: &McpServerConfig) -> bool {
    config
        .headers
        .iter()
        .any(|pair| CREDENTIAL_HEADER.is_match(&pair.key) && !codebot_runtime::js_text::js_trim(&pair.value).is_empty())
}

/// `authorizationWithoutScheme(config)`.
fn authorization_without_scheme(config: &McpServerConfig) -> bool {
    config.headers.iter().any(|pair| {
        let value = codebot_runtime::js_text::js_trim(&pair.value);
        codebot_runtime::js_text::js_trim(&pair.key).to_lowercase() == "authorization"
            && !value.is_empty()
            && !value.chars().any(codebot_runtime::js_text::is_js_space)
    })
}

/// `mcpHandoffHeaders(server)`.
pub fn mcp_handoff_headers(server: &ResolvedMcpServer) -> JsRecord {
    let mut headers = JsRecord::new();
    if server.proxied {
        if let Some(authorization) = server.authorization.as_deref().filter(|token| !token.is_empty()) {
            headers.set("Authorization", &format!("Bearer {authorization}"));
        }
        return headers;
    }
    for pair in &server.config.headers {
        headers.set(&pair.key, &pair.value);
    }
    let named = headers.keys().any(|key| key.to_lowercase() == "authorization");
    if let Some(authorization) = server.authorization.as_deref().filter(|token| !token.is_empty())
        && !named
    {
        headers.set("Authorization", &format!("Bearer {authorization}"));
    }
    headers
}

/// `probeSecrets(server, signIn)`.
fn probe_secrets(server: &UsableMcpServer, sign_in: Option<&Arc<dyn McpSignIn>>) -> Vec<String> {
    let mut values = Vec::new();
    if let UsableMcpServer::Resolved(resolved) = server
        && let Some(authorization) = resolved.authorization.as_deref().filter(|token| !token.is_empty())
    {
        values.push(authorization.to_owned());
    }
    if let Some(sign_in) = sign_in {
        values.extend(sign_in.secrets());
    }
    values
}

// ---------------------------------------------------------------- challenges

/// `McpChallenge`: what a 401 or 403 answer said.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Challenge {
    status: u16,
    bearer: bool,
    resource_metadata: bool,
    key_only: bool,
    insufficient_scope: bool,
    /// `undefined` (none), `null` or a scope.
    scope: Option<Option<String>>,
    url: String,
}

static BEARER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?:^|,)\s*bearer\b").expect("regex"));
static INSUFFICIENT_SCOPE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)\berror\s*=\s*"?insufficient_scope\b"#).expect("regex"));
static SCOPE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)(?:^|[\s,])scope\s*=\s*(?:"([^"]{0,512})"|([^\s,"]{1,512})(?:[\s,]|$))"#).expect("regex")
});
static RESOURCE_METADATA: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\bresource_metadata\s*=").expect("regex"));

/// `insufficientScopeChallenge(challenge)` of `mcp-oauth-proxy.ts`: `None` when it is not one, else the scope.
pub fn insufficient_scope_challenge(challenge: &str) -> Option<Option<String>> {
    if !BEARER.is_match(challenge) || !INSUFFICIENT_SCOPE.is_match(challenge) {
        return None;
    }
    let scope = SCOPE.captures(challenge).and_then(|found| found.get(1).or_else(|| found.get(2)));
    let trimmed = scope.map(|found| codebot_runtime::js_text::js_trim(found.as_str()).to_owned());
    Some(trimmed.filter(|scope| !scope.is_empty()))
}

/// `challengeRecordingFetch(onChallenge)`: the global fetch that notes each 401 and 403.
struct ChallengeRecorder {
    fetch: SharedFetch,
    seen: Arc<Mutex<Option<Challenge>>>,
}

impl Fetch for ChallengeRecorder {
    fn fetch(&self, request: FetchRequest) -> BoxFuture<'_, Result<FetchResponse, Failure>> {
        Box::pin(async move {
            let input = request.url.clone();
            let response = self.fetch.fetch(request).await?;
            if response.status == 401 || response.status == 403 {
                let header = response.header("www-authenticate").unwrap_or_default();
                let bearer = BEARER.is_match(&header);
                let scope = if response.status == 403 { insufficient_scope_challenge(&header) } else { None };
                let insufficient_scope = scope.is_some();
                let challenge = Challenge {
                    status: response.status,
                    bearer: (response.status == 401 && bearer) || insufficient_scope,
                    insufficient_scope,
                    scope,
                    resource_metadata: RESOURCE_METADATA.is_match(&header),
                    key_only: false,
                    url: if response.url.is_empty() { input } else { response.url.clone() },
                };
                *self.seen.lock().unwrap_or_else(PoisonError::into_inner) = Some(challenge);
            }
            Ok(response)
        })
    }
}

// ---------------------------------------------------------------- connections

/// The transport of one try: its kind decides the close (a program also gets SIGKILL).
enum Connection {
    Http(HttpTransport),
    Stdio(Arc<StdioTransport>),
}

impl Connection {
    fn transport(&self) -> Arc<dyn Transport> {
        match self {
            Connection::Http(transport) => Arc::new(transport.clone()),
            Connection::Stdio(transport) => Arc::clone(transport) as Arc<dyn Transport>,
        }
    }
}

/// `createTransport(server, signIn, onChallenge)`.
fn create_transport(
    server: &ResolvedMcpServer,
    sign_in: Option<&Arc<dyn McpSignIn>>,
    seen: &Arc<Mutex<Option<Challenge>>>,
    env: &ProbeEnv,
) -> Connection {
    let config = &server.config;
    if config.transport == "http" {
        let (headers, fetch, auth): (JsRecord, SharedFetch, Option<Arc<dyn HttpAuth>>) = match sign_in {
            Some(sign_in) => {
                let mut headers = JsRecord::new();
                for pair in &config.headers {
                    headers.set(&pair.key, &pair.value);
                }
                (headers, sign_in.traffic_fetch(&config.url), Some(sign_in.provider()))
            }
            None => (
                mcp_handoff_headers(server),
                Arc::new(ChallengeRecorder { fetch: Arc::clone(&env.fetch), seen: Arc::clone(seen) }),
                None,
            ),
        };
        return Connection::Http(HttpTransport::new(&config.url, headers, fetch, auth));
    }
    let mut environment = default_environment();
    for (key, value) in mcp_launch_environment(server).entries() {
        environment.set(key, value);
    }
    let command = if server.command.is_empty() { config.command.clone() } else { server.command.clone() };
    Connection::Stdio(Arc::new(StdioTransport::new(StdioParams {
        command,
        args: server.args.clone(),
        cwd: (!server.working_directory.is_empty()).then(|| server.working_directory.clone()),
        env: environment,
    })))
}

/// `closeQuietlyEffect(client, transport)`.
async fn close_quietly(client: &Client, connection: &Connection) {
    client.close().await;
    connection.transport().close().await;
    if let Connection::Stdio(transport) = connection
        && let Some(pid) = transport.pid()
    {
        kill_now(pid);
    }
}

/// `process.kill(pid, "SIGKILL")` (failures ignored).
fn kill_now(pid: u32) {
    #[cfg(unix)]
    {
        let Ok(pid) = i32::try_from(pid) else { return };
        let _ = nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), nix::sys::signal::Signal::SIGKILL);
    }
    #[cfg(windows)]
    crate::stdio::end_tree(pid);
}

/// The tools a server lists (`ListedTools`).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Listed {
    count: u64,
    names: Vec<String>,
}

/// `countToolsEffect(client)`.
async fn count_tools(client: &Client, signal: &CancellationToken) -> Result<Listed, Failure> {
    let mut pages = Pages::default();
    loop {
        let params = pages.cursor.as_ref().map(|cursor| json!({ "cursor": cursor }));
        let options = RequestOptions { timeout: None, signal: Some(signal.clone()) };
        let page = client.request("tools/list", params, &schema::listed_tools_page(), options).await?;
        if let Some(listed) = pages.add(&page) {
            return Ok(listed);
        }
    }
}

/// The pages of `countToolsEffect`: the first [`MCP_PROBE_TOOL_NAMES`] names, the count up to [`MCP_TOOL_COUNT`],
/// and the end at a page without `nextCursor` or with a cursor seen before.
#[derive(Default)]
struct Pages {
    seen: HashSet<String>,
    names: Vec<String>,
    count: u64,
    cursor: Option<String>,
}

impl Pages {
    /// Adds a page; the tools when it was the last one.
    fn add(&mut self, page: &Value) -> Option<Listed> {
        let tools = page.get("tools").and_then(Value::as_array).cloned().unwrap_or_default();
        for tool in &tools {
            if self.names.len() < MCP_PROBE_TOOL_NAMES {
                self.names.push(utf16_head(tool.get("name").and_then(Value::as_str).unwrap_or_default(), 128));
            }
        }
        self.count += tools.len() as u64;
        if self.count >= MCP_TOOL_COUNT {
            return Some(Listed { count: MCP_TOOL_COUNT, names: std::mem::take(&mut self.names) });
        }
        self.cursor = page.get("nextCursor").and_then(Value::as_str).map(str::to_owned);
        match &self.cursor {
            Some(next) if self.seen.insert(next.clone()) => None,
            _ => Some(Listed { count: self.count, names: std::mem::take(&mut self.names) }),
        }
    }
}

/// Runs `work` with a time limit, as `Effect.timeoutOrElse` with `probeIo`: when the limit ends the signal is
/// aborted (the running request sends its cancellation) and the step fails with `McpTimeout`.
async fn within<T>(
    timeout: Duration,
    signal: &CancellationToken,
    work: impl std::future::Future<Output = Result<T, Failure>>,
) -> Result<T, Failure> {
    let work = std::pin::pin!(work);
    let mut work = work;
    match tokio::time::timeout(timeout, &mut work).await {
        Ok(result) => result,
        Err(_) => {
            signal.cancel();
            let _ = (&mut work).now_or_never();
            Err(timed_out(timeout))
        }
    }
}

/// `connectAndCountEffect(server, timeoutMs, signIn, onChallenge)`.
async fn connect_and_count(
    server: &ResolvedMcpServer,
    timeout: Duration,
    sign_in: Option<&Arc<dyn McpSignIn>>,
    seen: &Arc<Mutex<Option<Challenge>>>,
    env: &ProbeEnv,
) -> Result<Listed, Failure> {
    let client = Client::new(PROBE_CLIENT.0, PROBE_CLIENT.1);
    let connection = create_transport(server, sign_in, seen, env);
    let signal = CancellationToken::new();
    let counted = within(timeout, &signal, async {
        client.connect(connection.transport(), Some(signal.clone())).await?;
        count_tools(&client, &signal).await
    })
    .await;
    let counted = match counted {
        Err(failure) => Err(explain_closed(failure, &connection).await),
        ok => ok,
    };
    close_quietly(&client, &connection).await;
    counted
}

/// `connectAndCountModernEffect(server, timeoutMs)`: the modern client pinned to `2026-07-28` ([`crate::modern`]).
async fn connect_and_count_modern(
    server: &ResolvedMcpServer,
    timeout: Duration,
    env: &ProbeEnv,
) -> Result<Listed, Failure> {
    let signal = CancellationToken::new();
    let headers = mcp_handoff_headers(server);
    let mut client = ModernClient::new(
        &server.config.url,
        headers,
        Arc::clone(&env.fetch),
        signal.clone(),
        PROBE_CLIENT.0,
        PROBE_CLIENT.1,
    );
    within(timeout, &signal, async {
        client.connect().await?;
        let mut pages = Pages::default();
        loop {
            let page = client.list_tools(pages.cursor.as_deref()).await?;
            if let Some(listed) = pages.add(&page) {
                return Ok(listed);
            }
        }
    })
    .await
}

/// `isConnectionClosed(error)`.
fn is_connection_closed(failure: &Failure) -> bool {
    failure.is("McpError") && failure.number_code() == Some(CONNECTION_CLOSED as f64)
}

/// `explainClosedEffect(failure, transport)`: a program that closed the connection shows its error output.
async fn explain_closed(failure: Failure, connection: &Connection) -> Failure {
    let Connection::Stdio(transport) = connection else {
        return failure;
    };
    if !is_connection_closed(&failure) {
        return failure;
    }
    let (output, cut) = transport.output().await;
    if output.is_empty() {
        return failure;
    }
    server_exit(output, cut)
}

// ---------------------------------------------------------------- the probe

/// `inspectMcpServer(config, timeoutMs, tools, oauth, signInPlace)`.
pub async fn inspect_mcp_server(
    config: &McpServerConfig,
    timeout: Option<Duration>,
    tools: &McpToolRuntimes,
    oauth: Option<&dyn ProbeOAuth>,
    sign_in_place: Option<SignInPlace>,
    env: &ProbeEnv,
) -> Result<ProbeOutcome, Failure> {
    let timeout = timeout.unwrap_or_else(|| probe_timeout(config));
    clear_mcp_command_cache();
    let sign_in = if config.transport == "http" { oauth.and_then(|oauth| oauth.sign_in(&config.url)) } else { None };
    let endpoint = oauth.map(|oauth| TokenEndpoint(oauth as &dyn TokenSource));
    let outcome = async {
        let server = usable_mcp_server(
            config,
            tools,
            endpoint.as_ref().map(|source| source as &dyn EndpointSource),
            None,
            &env.platform,
        )
        .await?;
        Ok(probe_server(&server, timeout, sign_in.as_ref(), sign_in_place, env).await)
    }
    .await;
    if let Some(sign_in) = &sign_in {
        sign_in.abandon();
    }
    outcome
}

/// `probeMcpServerEffect(server, timeoutMs, signIn, signInPlace)`.
async fn probe_server(
    server: &UsableMcpServer,
    timeout: Duration,
    sign_in: Option<&Arc<dyn McpSignIn>>,
    sign_in_place: Option<SignInPlace>,
    env: &ProbeEnv,
) -> ProbeOutcome {
    let config = server.config();
    let resolved = match server {
        UsableMcpServer::Unusable { error, .. } => {
            return ProbeOutcome { tool_count: 0, error: Some(bounded_error(error)), tools: Vec::new(), needs: None };
        }
        UsableMcpServer::Resolved(resolved) => resolved,
    };
    let seen: Arc<Mutex<Option<Challenge>>> = Arc::default();
    let challenge = |seen: &Arc<Mutex<Option<Challenge>>>| seen.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let failure = |error: &Failure, signed_in: bool| {
        let seen_now = challenge(&seen);
        let account_refused = refuses_signed_in_account(error, resolved, sign_in, seen_now.as_ref(), signed_in);
        let described =
            describe_probe_failure(error, config, sign_in, seen_now.as_ref(), sign_in_place, account_refused);
        ProbeOutcome {
            tool_count: 0,
            error: Some(bounded_error(&redact_mcp_values(
                &described,
                &probe_secrets(server, sign_in),
                codebot_runtime::redaction::redact_text,
            ))),
            tools: Vec::new(),
            needs: if sign_in.is_some() || account_refused { None } else { probe_need(config, seen_now.as_ref()) },
        }
    };
    let found =
        |listed: Listed| ProbeOutcome { tool_count: listed.count, error: None, tools: listed.names, needs: None };
    let after_sign_in = |active: &Arc<dyn McpSignIn>| {
        let active = Arc::clone(active);
        let seen = Arc::clone(&seen);
        async move {
            match active.complete().await {
                Ok(()) => connect_and_count(resolved, timeout, Some(&active), &seen, env).await,
                Err(failure) => Err(failure),
            }
        }
    };
    let started = Instant::now();
    let first_timeout = if sign_in.is_some() { timeout + MCP_TOKEN_TIMEOUT } else { timeout };
    let first = connect_and_count(resolved, first_timeout, sign_in, &seen, env).await;
    let first_failure = match first {
        Ok(listed) => {
            let Some(sign_in) = sign_in else {
                return found(listed);
            };
            return match sign_in.begin().await {
                Err(error) => failure(&error, false),
                Ok(true) => match after_sign_in(sign_in).await {
                    Ok(listed) => found(listed),
                    Err(error) => failure(&error, true),
                },
                Ok(false) => found(listed),
            };
        }
        Err(error) => error,
    };
    let unexplained = challenge(&seen);
    if sign_in.is_none()
        && sign_in_place.is_some()
        && let Some(unexplained) = unexplained
        && !has_credential_header(config)
    {
        let lookup = timeout.saturating_sub(started.elapsed());
        let mut updated = unexplained.clone();
        if unexplained.status == 401 && !unexplained.bearer {
            updated.bearer = advertises_oauth(&config.url, lookup, &origin_metadata(), env).await == Some(true);
        } else if unexplained.status == 401 && !unexplained.resource_metadata {
            updated.key_only =
                advertises_oauth(&config.url, lookup, &sign_in_metadata(&config.url), env).await == Some(false);
        } else if unexplained.status == 403 && resolved.authorization.as_deref().is_none_or(str::is_empty) {
            updated.bearer = offers_sign_in(&config.url, lookup, env).await;
        }
        *seen.lock().unwrap_or_else(PoisonError::into_inner) = Some(updated);
    }
    let remaining = timeout.saturating_sub(started.elapsed());
    if sign_in.is_none()
        && config.transport == "http"
        && http_status(&first_failure) == Some(400)
        && remaining.as_millis() > 0
        && let Ok(listed) = connect_and_count_modern(resolved, remaining, env).await
    {
        return found(listed);
    }
    let Some(sign_in) = sign_in else {
        return failure(&first_failure, false);
    };
    if first_failure.is("UnauthorizedError") {
        return match after_sign_in(sign_in).await {
            Ok(listed) => found(listed),
            Err(error) => failure(&error, true),
        };
    }
    if http_status(&first_failure) != Some(403) || has_credential_header(config) {
        return failure(&first_failure, false);
    }
    match sign_in.begin().await {
        Err(error) => failure(&error, false),
        Ok(true) => match after_sign_in(sign_in).await {
            Ok(listed) => found(listed),
            Err(error) => failure(&error, true),
        },
        Ok(false) => failure(&first_failure, false),
    }
}

/// `offersSignIn(url, remainingMs)`: whether the server names an authorization server in time.
async fn offers_sign_in(url: &str, remaining: Duration, env: &ProbeEnv) -> bool {
    if remaining.is_zero() {
        return false;
    }
    let resource = normalize_resource(url).unwrap_or_else(|| url.to_owned());
    matches!(tokio::time::timeout(remaining, names_authorization_server(&resource, &env.fetch)).await, Ok(Ok(Some(_))))
}

/// `ORIGIN_METADATA`.
fn origin_metadata() -> Vec<String> {
    vec!["/.well-known/oauth-protected-resource".to_owned(), "/.well-known/oauth-authorization-server".to_owned()]
}

/// `signInMetadata(url)`.
fn sign_in_metadata(url: &str) -> Vec<String> {
    let path = url::Url::parse(url).map(|parsed| parsed.path().trim_end_matches('/').to_owned()).unwrap_or_default();
    let mut paths = Vec::new();
    if !path.is_empty() {
        paths.push(format!("/.well-known/oauth-protected-resource{path}"));
    }
    paths.extend(origin_metadata());
    paths.push("/.well-known/openid-configuration".to_owned());
    paths
}

/// `advertisesOAuth(url, remainingMs, paths)`: `Some(true)` when a path answers JSON, `Some(false)` when every path
/// is missing (404, 410, 401), else `None`.
async fn advertises_oauth(url: &str, remaining: Duration, paths: &[String], env: &ProbeEnv) -> Option<bool> {
    if remaining.is_zero() {
        return None;
    }
    let origin = url::Url::parse(url).ok().map(|parsed| crate::net::origin(&parsed))?;
    let signal = CancellationToken::new();
    let lookups = paths.iter().map(|path| {
        let mut request = FetchRequest::get(&format!("{origin}{path}"));
        request.headers.push(("accept".to_owned(), "application/json".to_owned()));
        request.signal = Some(signal.clone());
        let fetch = Arc::clone(&env.fetch);
        async move {
            match fetch.fetch(request).await {
                Ok(mut response) => {
                    response.cancel_body();
                    if response.ok() {
                        Some(response.header("content-type").unwrap_or_default().contains("json"))
                    } else if matches!(response.status, 404 | 410 | 401) {
                        Some(false)
                    } else {
                        None
                    }
                }
                Err(_) => None,
            }
        }
    });
    let found = match tokio::time::timeout(remaining, futures_util::future::join_all(lookups)).await {
        Ok(found) => found,
        Err(_) => {
            signal.cancel();
            vec![None]
        }
    };
    if found.contains(&Some(true)) {
        return Some(true);
    }
    if found.contains(&None) { None } else { Some(false) }
}

// ---------------------------------------------------------------- the texts

/// `describeProbeFailure(...)`.
fn describe_probe_failure(
    error: &Failure,
    config: &McpServerConfig,
    sign_in: Option<&Arc<dyn McpSignIn>>,
    challenge: Option<&Challenge>,
    place: Option<SignInPlace>,
    account_refused: bool,
) -> String {
    if sign_in.is_some_and(|sign_in| sign_in.cancelled()) {
        return text("error.backend.mcpSignInCancelled");
    }
    if let Some(other) = sign_in.and_then(|sign_in| sign_in.other_address()).filter(|other| !other.is_empty()) {
        return text_with("error.backend.mcpSignInOtherAddress", &[("url", Param::Text(&other))]);
    }
    if sign_in.is_some_and(|sign_in| sign_in.sign_in_server_missing()) {
        return text("error.backend.mcpServerBearerKey");
    }
    if let Some(sign_in) = sign_in
        && is_registration_refusal(error, sign_in)
    {
        return if sign_in.registration_unsupported() {
            text("error.backend.mcpSignInAppNeeded")
        } else {
            text("error.backend.mcpRegistrationRefused")
        };
    }
    if account_refused {
        return text("error.backend.mcpSignInAccountRefused");
    }
    let status = http_status(error);
    if sign_in.is_some() && status == Some(401) {
        return text("error.backend.mcpSignInNotAccepted");
    }
    if sign_in.is_some_and(|sign_in| sign_in.exchange_failed()) && error.is("InvalidGrantError") {
        return text("error.backend.mcpSignInGrantRefused");
    }
    if sign_in.is_some_and(|sign_in| sign_in.exchange_failed())
        && status.is_some_and(|status| (400..500).contains(&status))
    {
        return text("error.backend.mcpSignInNotAccepted");
    }
    if let Some(challenge) = challenge
        && challenge.status == 401
        && challenge.bearer
        && (challenge.key_only || authorization_without_scheme(config))
    {
        return text("error.backend.mcpServerBearerKey");
    }
    if let Some(challenge) = challenge
        && challenge.bearer
        && !has_credential_header(config)
        && let Some(described) = describe_sign_in_challenge(&config.url, &challenge.url, place)
    {
        return described;
    }
    describe_mcp_error(error, config)
}

/// `refusesSignedInAccount(...)`.
fn refuses_signed_in_account(
    error: &Failure,
    server: &ResolvedMcpServer,
    sign_in: Option<&Arc<dyn McpSignIn>>,
    challenge: Option<&Challenge>,
    signed_in: bool,
) -> bool {
    if http_status(error) != Some(403)
        || sign_in.is_some_and(|sign_in| sign_in.exchange_failed())
        || challenge.is_some_and(|challenge| challenge.insufficient_scope)
    {
        return false;
    }
    signed_in
        || (server.authorization.as_deref().is_some_and(|token| !token.is_empty())
            && !has_credential_header(&server.config))
}

/// `describeSignInChallenge(url, finalUrl, place)`.
fn describe_sign_in_challenge(url: &str, final_url: &str, place: Option<SignInPlace>) -> Option<String> {
    let place = place?;
    if normalize_resource(url).is_none() {
        return Some(text_with(
            "error.backend.mcpSignInNeedsHttps",
            &[("url", Param::Text(&https_address(final_url, url)))],
        ));
    }
    Some(match place {
        SignInPlace::Host => text("error.backend.mcpSignInOnHost"),
        SignInPlace::Here => text("error.backend.mcpSignInRequired"),
    })
}

/// `httpsAddress(finalUrl, url)`.
fn https_address(final_url: &str, url: &str) -> String {
    let target = url::Url::parse(final_url)
        .ok()
        .filter(|_| final_url.starts_with("https:"))
        .or_else(|| url::Url::parse(url).ok());
    let Some(mut target) = target else {
        return url.to_owned();
    };
    if target.scheme() != "https" {
        // `target.protocol = "https:"`: WHATWG lets a special scheme change to another special scheme.
        let _ = target.set_scheme("https");
    }
    target.set_query(None);
    target.set_fragment(None);
    target.to_string()
}

/// `normalizeResource(url)` of `mcp-oauth-provider.ts`: an https address (or http on this machine) without its
/// fragment.
pub fn normalize_resource(url: &str) -> Option<String> {
    let mut parsed = url::Url::parse(codebot_runtime::js_text::js_trim(url)).ok()?;
    let loopback = parsed.scheme() == "http" && crate::net::is_loopback(&crate::net::hostname(&parsed));
    if parsed.scheme() != "https" && !loopback {
        return None;
    }
    parsed.set_fragment(None);
    Some(parsed.to_string())
}

/// `mcpOAuthAccountKey(url)`.
pub fn mcp_oauth_account_key(url: &str) -> Option<String> {
    let resource = normalize_resource(url)?;
    Some(match crate::net::mcp_account_fragment(url) {
        Some(fragment) if !fragment.is_empty() => format!("{resource}{fragment}"),
        _ => resource,
    })
}

/// `probeNeed(config, challenge)`.
fn probe_need(config: &McpServerConfig, challenge: Option<&Challenge>) -> Option<&'static str> {
    let challenge = challenge?;
    if !matches!(challenge.status, 401 | 403) {
        return None;
    }
    if !challenge.bearer || challenge.key_only || has_credential_header(config) {
        return Some("key");
    }
    normalize_resource(&config.url).map(|_| "sign_in")
}

/// `isRegistrationRefusal(error, signIn)`.
fn is_registration_refusal(error: &Failure, sign_in: &Arc<dyn McpSignIn>) -> bool {
    if sign_in.registration_unsupported() {
        return true;
    }
    let status = sign_in.registration_status();
    if matches!(status, Some(401 | 403)) {
        return true;
    }
    if sign_in.registration_redirect_refused() {
        return true;
    }
    if !sign_in.registration_failed() && status.is_none() {
        return false;
    }
    if ["AccessDeniedError", "UnauthorizedClientError", "InvalidClientError", "InvalidClientMetadataError"]
        .iter()
        .any(|class| error.is(class))
    {
        return true;
    }
    matches!(http_status(error), Some(401 | 403))
}

static STATUS_IN_TEXT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b(4\d\d|5\d\d)\b").expect("regex"));

/// `httpStatus(error)`: `error.code` from 100 to 599, or the first 4xx or 5xx number in the text.
pub fn http_status(error: &Failure) -> Option<u16> {
    if let Some(code) = error.number_code()
        && (100.0..600.0).contains(&code)
    {
        return Some(code as u16);
    }
    STATUS_IN_TEXT.captures(&error.message).and_then(|found| found.get(1)).and_then(|found| found.as_str().parse().ok())
}

/// `httpStatusMessage(status)`.
fn http_status_message(status: u16) -> String {
    match status {
        401 | 403 => text_with("error.backend.mcpServerHttpCredentials", &[("status", Param::from(status))]),
        404 | 410 => text_with("error.backend.mcpServerHttpUrl", &[("status", Param::from(status))]),
        _ => format!("The server answered {status}."),
    }
}

/// `serverOutput(error, config)`.
fn server_output(output: &str, cut: bool, config: &McpServerConfig) -> String {
    let redacted = redact_mcp_secrets(output, config);
    let output = codebot_runtime::js_text::js_trim(&redacted);
    if !cut && utf16_len(output) <= MCP_STDERR_SHOWN {
        return output.to_owned();
    }
    let units: Vec<u16> = output.encode_utf16().collect();
    let mut tail = &units[units.len().saturating_sub(MCP_STDERR_SHOWN)..];
    if tail.first().is_some_and(|unit| (0xDC00..=0xDFFF).contains(unit)) {
        tail = &tail[1..];
    }
    format!("…{}", String::from_utf16_lossy(tail))
}

/// `describeMcpError(error, config)`.
pub fn describe_mcp_error(error: &Failure, config: &McpServerConfig) -> String {
    let described = describe_mcp_error_text(error, config);
    let Some(bridge) = mcp_remote_bridge_url(config) else {
        return described;
    };
    if !(error.is("McpTimeout") || error.is("McpServerExit") || is_connection_closed(error)) {
        return described;
    }
    text_with("error.backend.mcpRemoteBridge", &[("reason", Param::Text(&described)), ("url", Param::Text(&bridge))])
}

fn describe_mcp_error_text(error: &Failure, config: &McpServerConfig) -> String {
    if let crate::Detail::Timeout(ms) = *error.detail
        && error.is("McpTimeout")
    {
        return text_with(
            "error.backend.mcpServerNoAnswer",
            &[("seconds", Param::Number((ms as f64 / 1000.0).round()))],
        );
    }
    if error.is("UnauthorizedError") {
        return text("error.backend.mcpSignInNotAccepted");
    }
    if let crate::Detail::Exit { output, cut } = &*error.detail
        && error.is("McpServerExit")
    {
        if is_package_download_failure(output) {
            return text("error.backend.mcpServerDownloadFailed");
        }
        return text_with(
            "error.backend.mcpServerExitedWithOutput",
            &[("detail", Param::Text(&server_output(output, *cut, config)))],
        );
    }
    if config.transport == "stdio" && is_connection_closed(error) {
        return text("error.backend.mcpServerExited");
    }
    if config.transport == "http"
        && let Some(described) = describe_connection_failure(error, &config.url)
    {
        return described;
    }
    if let Some(status) = http_status(error) {
        return http_status_message(status);
    }
    if config.transport == "http" && is_network_failure(error) {
        return text("error.backend.mcpServerUnreachable");
    }
    if error.message.contains("ENOENT") {
        return text_with("error.backend.mcpCommandNotFound", &[("command", Param::Text(&config.command))]);
    }
    redact_mcp_secrets(&error.message, config)
}

static MCP_REMOTE_WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^mcp-remote(@\S*)?$").expect("regex"));

/// `mcpRemoteBridgeUrl(config)`.
fn mcp_remote_bridge_url(config: &McpServerConfig) -> Option<String> {
    if config.transport != "stdio" {
        return None;
    }
    let mut words = vec![crate::js::basename(&config.command)];
    words.extend(config.args.iter().cloned());
    let bridge = words.iter().position(|word| MCP_REMOTE_WORD.is_match(codebot_runtime::js_text::js_trim(word)))?;
    for word in &words[bridge + 1..] {
        let Ok(url) = url::Url::parse(codebot_runtime::js_text::js_trim(word)) else {
            continue;
        };
        if url.scheme() == "http" || url.scheme() == "https" {
            return Some(format!("{}{}", crate::net::origin(&url), url.path()));
        }
    }
    None
}

static BUN_DOWNLOAD_FAILURE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"error: \w+ downloading (?:package manifest|tarball) ").expect("regex"));
static NPM_DOWNLOAD_FAILURE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"npm (?:ERR!|error) (?:code|errno) (?:ECONNRESET|ECONNREFUSED|ETIMEDOUT|ENOTFOUND|EAI_AGAIN|ENETUNREACH|EHOSTUNREACH)\b")
        .expect("regex")
});

fn is_package_download_failure(output: &str) -> bool {
    BUN_DOWNLOAD_FAILURE.is_match(output) || NPM_DOWNLOAD_FAILURE.is_match(output)
}

const NETWORK_ERROR_CODES: [&str; 6] =
    ["ECONNREFUSED", "ECONNRESET", "ENOTFOUND", "EAI_AGAIN", "ETIMEDOUT", "EHOSTUNREACH"];

/// `isNetworkFailure(error)`.
fn is_network_failure(error: &Failure) -> bool {
    error.chain().iter().any(|current| {
        current.text_code().is_some_and(|code| NETWORK_ERROR_CODES.contains(&code))
            || (current.is("TypeError") && current.message == "fetch failed")
    })
}

/// `describeConnectionFailure(error, url)`.
fn describe_connection_failure(error: &Failure, url: &str) -> Option<String> {
    for current in error.chain() {
        let code = current.text_code();
        if code == Some("ECONNREFUSED")
            && let Ok(address) = url::Url::parse(url)
            && crate::net::is_loopback(&crate::net::hostname(&address))
        {
            return Some(text_with(
                "error.backend.mcpLocalServerOff",
                &[("address", Param::Text(&crate::net::origin(&address)))],
            ));
        }
        if matches!(code, Some("EACCES" | "EPERM")) {
            return Some(text("error.backend.mcpServerBlocked"));
        }
        if is_protocol_mismatch(current, code) {
            return Some(text("error.backend.mcpServerIncompatible"));
        }
    }
    None
}

/// `isProtocolMismatch(error, code)`.
fn is_protocol_mismatch(error: &Failure, code: Option<&str>) -> bool {
    if error.is("StreamableHTTPError") {
        return matches!(error.number_code(), Some(-1.0 | 405.0));
    }
    error.name == "HTTPParserError" || code.is_some_and(|code| code.starts_with("HPE_"))
}

// ---------------------------------------------------------------- tool calls

/// The answer of `callMcpServerTool`: `{ result }`, or `{ error, refusedScope? }`.
#[derive(Debug, Clone, PartialEq)]
pub enum CallOutcome {
    Result(Value),
    /// The text, and the scope of an `insufficient_scope` refusal (`Some(None)`: refused without a scope).
    Error {
        error: String,
        refused_scope: Option<Option<String>>,
    },
}

/// `callMcpServerTool(config, name, args, tools, oauth)`.
pub async fn call_mcp_server_tool(
    config: &McpServerConfig,
    name: &str,
    arguments: &Value,
    tools: &McpToolRuntimes,
    oauth: Option<&dyn TokenSource>,
    env: &ProbeEnv,
) -> Result<CallOutcome, Failure> {
    let endpoint = oauth.map(TokenEndpoint);
    let server = usable_mcp_server(
        config,
        tools,
        endpoint.as_ref().map(|source| source as &dyn EndpointSource),
        None,
        &env.platform,
    )
    .await?;
    let resolved = match &server {
        UsableMcpServer::Unusable { error, .. } => {
            return Ok(CallOutcome::Error { error: bounded_error(error), refused_scope: None });
        }
        UsableMcpServer::Resolved(resolved) => resolved,
    };
    let timeout = probe_timeout(config);
    let seen: Arc<Mutex<Option<Challenge>>> = Arc::default();
    let client = Client::new("codebot", "1");
    let connection = create_transport(resolved, None, &seen, env);
    let signal = CancellationToken::new();
    let called = async {
        within(timeout, &signal, client.connect(connection.transport(), Some(signal.clone()))).await?;
        let call_signal = CancellationToken::new();
        let options = RequestOptions { timeout: Some(MCP_TOOL_CALL_TIMEOUT), signal: Some(call_signal) };
        client.call_tool(name, arguments, options).await
    }
    .await;
    close_quietly(&client, &connection).await;
    match called {
        Ok(result) => Ok(CallOutcome::Result(result)),
        Err(failure) => {
            let described = describe_mcp_error(&failure, config);
            let error = bounded_error(&redact_mcp_values(
                &described,
                &probe_secrets(&server, None),
                codebot_runtime::redaction::redact_text,
            ));
            let scope = seen
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_ref()
                .and_then(|challenge| challenge.scope.clone());
            Ok(CallOutcome::Error { error, refused_scope: scope })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_challenges() {
        assert_eq!(
            insufficient_scope_challenge(r#"Bearer error="insufficient_scope", scope="a b""#),
            Some(Some("a b".into()))
        );
        assert_eq!(insufficient_scope_challenge("Bearer error=insufficient_scope scope=x"), Some(Some("x".into())));
        assert_eq!(insufficient_scope_challenge(r#"Bearer error="insufficient_scope""#), Some(None));
        assert_eq!(insufficient_scope_challenge(r#"Basic error="insufficient_scope""#), None);
    }

    #[test]
    fn statuses_and_bounds() {
        assert_eq!(http_status(&Failure::streamable_http(404, "Not Found")), Some(404));
        assert_eq!(http_status(&Failure::error("Error POSTing to endpoint (HTTP 503): x")), Some(503));
        assert_eq!(http_status(&Failure::error("no status")), None);
        assert_eq!(bounded_error(&"a".repeat(2001)).encode_utf16().count(), 2000);
        assert_eq!(normalize_resource(" https://a.example/x#f").as_deref(), Some("https://a.example/x"));
        assert_eq!(normalize_resource("http://a.example/x"), None);
        assert_eq!(normalize_resource("http://localhost:3000/mcp").as_deref(), Some("http://localhost:3000/mcp"));
    }
}
