//! Node's global `fetch` (undici) as the MCP code uses it: no system proxy, up to 20 redirects (or none with
//! `redirect: "manual"`), `user-agent: node`, `accept: */*` and `accept-language: *` unless the call sets them, a
//! 10-second connect limit. A network failure is `TypeError: fetch failed` with the system error as its cause
//! (`connect ECONNREFUSED 127.0.0.1:9`, code `ECONNREFUSED`); an aborted call is an `AbortError`.
//!
//! TLS is rustls on the ring provider with the platform's certificate check, and the webpki roots when that check is
//! not available (as `codebot-provider-admin`).
use crate::{BoxFuture, Failure};
use bytes::Bytes;
use std::sync::{Arc, LazyLock};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// `redirect` of the request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Redirect {
    #[default]
    Follow,
    Manual,
}

/// One `fetch(url, init)` call.
#[derive(Debug, Clone, Default)]
pub struct FetchRequest {
    pub url: String,
    /// `GET` when empty.
    pub method: String,
    /// In the caller's order; a repeated name (any case) keeps the last value.
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub redirect: Redirect,
    /// The `AbortSignal`.
    pub signal: Option<CancellationToken>,
}

impl FetchRequest {
    pub fn get(url: &str) -> Self {
        Self { url: url.to_owned(), method: "GET".to_owned(), ..Self::default() }
    }

    /// `headers.get(name)` of the request (names in any case).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().rev().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
    }

    /// `headers.set(name, value)`: replaces every value of that name.
    pub fn set_header(&mut self, name: &str, value: &str) {
        self.headers.retain(|(key, _)| !key.eq_ignore_ascii_case(name));
        self.headers.push((name.to_owned(), value.to_owned()));
    }
}

/// A response once its headers came; the body is read later.
pub struct FetchResponse {
    pub status: u16,
    pub status_text: String,
    /// Lower-case names, in the server's order.
    pub headers: Vec<(String, String)>,
    /// `response.url`: the address after redirects.
    pub url: String,
    pub(crate) body: Option<Body>,
    pub(crate) signal: Option<CancellationToken>,
}

/// The unread body of a response.
pub(crate) enum Body {
    Network(reqwest::Response),
    Bytes(Bytes),
}

impl std::fmt::Debug for FetchResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FetchResponse")
            .field("status", &self.status)
            .field("url", &self.url)
            .field("headers", &self.headers)
            .finish_non_exhaustive()
    }
}

impl FetchResponse {
    /// A response made in memory (tests, and the replies of the proxies).
    pub fn from_parts(status: u16, headers: Vec<(String, String)>, body: Vec<u8>, url: &str) -> Self {
        Self {
            status,
            status_text: http_reason(status).to_owned(),
            headers: headers.into_iter().map(|(name, value)| (name.to_ascii_lowercase(), value)).collect(),
            url: url.to_owned(),
            body: Some(Body::Bytes(Bytes::from(body))),
            signal: None,
        }
    }

    /// `response.ok`.
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// `response.headers.get(name)`: the values of that name joined with `, `.
    pub fn header(&self, name: &str) -> Option<String> {
        let name = name.to_ascii_lowercase();
        let values: Vec<&str> =
            self.headers.iter().filter(|(key, _)| *key == name).map(|(_, value)| value.as_str()).collect();
        if values.is_empty() { None } else { Some(values.join(", ")) }
    }

    /// Whether the response has a body to read (`response.body !== null`): not for 204, 205, 304 and HEAD.
    pub fn has_body(&self) -> bool {
        self.body.is_some()
    }

    /// The next chunk of the body; `None` at its end.
    pub async fn chunk(&mut self) -> Result<Option<Bytes>, Failure> {
        let signal = self.signal.clone();
        let Some(body) = self.body.as_mut() else { return Ok(None) };
        match body {
            Body::Bytes(bytes) => {
                if bytes.is_empty() {
                    self.body = None;
                    return Ok(None);
                }
                Ok(Some(std::mem::take(bytes)))
            }
            Body::Network(response) => {
                let read = response.chunk();
                let cancelled = async {
                    match &signal {
                        Some(token) => token.cancelled().await,
                        None => std::future::pending().await,
                    }
                };
                tokio::select! {
                    result = read => match result {
                        Ok(Some(chunk)) => Ok(Some(chunk)),
                        Ok(None) => {
                            self.body = None;
                            Ok(None)
                        }
                        Err(error) => {
                            self.body = None;
                            Err(Failure::type_error("terminated").with_cause(network_cause(&error, &self.url)))
                        }
                    },
                    () = cancelled => {
                        self.body = None;
                        Err(Failure::aborted())
                    }
                }
            }
        }
    }

    /// `response.arrayBuffer()`.
    pub async fn bytes(&mut self) -> Result<Vec<u8>, Failure> {
        let mut all = Vec::new();
        while let Some(chunk) = self.chunk().await? {
            all.extend_from_slice(&chunk);
        }
        Ok(all)
    }

    /// `response.text()`: UTF-8 with the byte order mark removed and bad bytes as U+FFFD.
    pub async fn text(&mut self) -> Result<String, Failure> {
        let bytes = self.bytes().await?;
        let text = String::from_utf8_lossy(&bytes).into_owned();
        Ok(text.strip_prefix('\u{feff}').map(str::to_owned).unwrap_or(text))
    }

    /// `response.json()`: the text, then `JSON.parse` (a `SyntaxError` when it is not JSON).
    pub async fn json(&mut self) -> Result<serde_json::Value, Failure> {
        let text = self.text().await?;
        serde_json::from_str(&text).map_err(|error| Failure::of("SyntaxError", "SyntaxError", json_syntax_text(&text, &error)))
    }

    /// `response.body?.cancel()`.
    pub fn cancel_body(&mut self) {
        self.body = None;
    }
}

/// The `SyntaxError` text of `JSON.parse` for a text that is not JSON (V8's wording for the usual cases).
pub fn json_syntax_text(text: &str, error: &serde_json::Error) -> String {
    if text.trim().is_empty() {
        return "Unexpected end of JSON input".to_owned();
    }
    let _ = error;
    let shown: String = text.chars().take(10).collect();
    let more = if text.chars().count() > 10 { "..." } else { "" };
    let first = text.trim_start().chars().next().unwrap_or(' ');
    format!("Unexpected token '{first}', \"{shown}{more}\" is not valid JSON")
}

/// The fetch that the MCP code calls (the global one, or a wrapper around it).
pub trait Fetch: Send + Sync {
    fn fetch(&self, request: FetchRequest) -> BoxFuture<'_, Result<FetchResponse, Failure>>;
}

/// A shared fetch.
pub type SharedFetch = Arc<dyn Fetch>;

/// Node's global `fetch`.
#[derive(Debug, Clone, Copy, Default)]
pub struct NodeFetch;

impl Fetch for NodeFetch {
    fn fetch(&self, request: FetchRequest) -> BoxFuture<'_, Result<FetchResponse, Failure>> {
        Box::pin(node_fetch(request, CLIENTS.clone()))
    }
}

/// Node's `fetch` in a process started with other proxy variables than this one ([`EnvProxy::from_env`] of `get`):
/// the replays of the proxy choice.
pub fn with_env(get: impl Fn(&str) -> Option<String>) -> SharedFetch {
    Arc::new(EnvFetch(Clients::new(EnvProxy::from_env(get))))
}

struct EnvFetch(Clients);

impl Fetch for EnvFetch {
    fn fetch(&self, request: FetchRequest) -> BoxFuture<'_, Result<FetchResponse, Failure>> {
        Box::pin(node_fetch(request, self.0.clone()))
    }
}

/// Node 24's `fetch` in a process started with `NODE_USE_ENV_PROXY=1` (the e2e harness sets it for Electron): the
/// global dispatcher is undici's `EnvHttpProxyAgent` (undici 7.x): `http_proxy ?? HTTP_PROXY` for `http:`,
/// `https_proxy ?? HTTPS_PROXY` (else the `http:` choice) for `https:`, and `no_proxy ?? NO_PROXY` (entries split at
/// commas and white space, an optional `:port`, a leading `.` or `*.` dropped; a host matches itself and its
/// subdomains; `*` alone: never). Without the switch Node's `fetch` reads no proxy variable. One difference: undici
/// asks the proxy for a tunnel (`CONNECT`) also for an `http:` address, reqwest sends the request itself in absolute
/// form; both go through the proxy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvProxy {
    http: Option<String>,
    https: Option<String>,
    no_proxy_all: bool,
    no_proxy: Vec<(String, u64)>,
}

impl EnvProxy {
    /// The proxy choice of a process whose variables `get` reads; `None` without `NODE_USE_ENV_PROXY=1`.
    pub fn from_env(get: impl Fn(&str) -> Option<String>) -> Option<Self> {
        if get("NODE_USE_ENV_PROXY").as_deref() != Some("1") {
            return None;
        }
        let first = |lower: &str, upper: &str| get(lower).or_else(|| get(upper));
        let http = first("http_proxy", "HTTP_PROXY").filter(|value| !value.is_empty());
        let https = first("https_proxy", "HTTPS_PROXY").filter(|value| !value.is_empty()).or_else(|| http.clone());
        let value = first("no_proxy", "NO_PROXY").unwrap_or_default();
        let mut no_proxy = Vec::new();
        for entry in value.split(|c: char| c == ',' || c.is_whitespace()).filter(|entry| !entry.is_empty()) {
            let (host, port) = match entry.rsplit_once(':') {
                Some((host, port))
                    if !host.is_empty() && !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit()) =>
                {
                    (host, port.parse::<u64>().unwrap_or(u64::MAX))
                }
                _ => (entry, 0),
            };
            let host = host.strip_prefix("*.").or_else(|| host.strip_prefix('.')).unwrap_or(host);
            no_proxy.push((host.to_lowercase(), port));
        }
        Some(Self { http, https, no_proxy_all: value == "*", no_proxy })
    }

    /// The proxy of a request to `url` (`#getProxyAgentForUrl`), `None` for a direct request.
    pub fn proxy_for(&self, url: &url::Url) -> Option<String> {
        let host = url.host_str()?.to_lowercase();
        let port = u64::from(url.port_or_known_default().unwrap_or(0));
        if !self.no_proxy.is_empty() {
            if self.no_proxy_all {
                return None;
            }
            let skipped = self.no_proxy.iter().any(|(entry, entry_port)| {
                (*entry_port == 0 || *entry_port == port)
                    && (host == *entry || host.strip_suffix(entry.as_str()).is_some_and(|head| head.ends_with('.')))
            });
            if skipped {
                return None;
            }
        }
        if url.scheme() == "https" { self.https.clone() } else { self.http.clone() }
    }
}

/// The two clients of a process (redirects followed, and `redirect: "manual"`).
#[derive(Clone)]
struct Clients {
    following: reqwest::Client,
    manual: reqwest::Client,
}

impl Clients {
    fn new(proxy: Option<EnvProxy>) -> Self {
        Self {
            following: build(reqwest::redirect::Policy::limited(20), proxy.clone()),
            manual: build(reqwest::redirect::Policy::none(), proxy),
        }
    }
}

struct PublicResolver;

impl reqwest::dns::Resolve for PublicResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(async move {
            let host = name.as_str().to_owned();
            let refused = || -> Box<dyn std::error::Error + Send + Sync> { PRIVATE_ADDRESS.into() };
            if crate::net::is_local_name(&host) {
                return Err(refused());
            }
            let found: Vec<std::net::SocketAddr> = tokio::net::lookup_host((host.as_str(), 0)).await?.collect();
            if found.is_empty() || found.iter().any(|address| !crate::net::is_public_address(&address.ip().to_string())) {
                return Err(refused());
            }
            let addresses: reqwest::dns::Addrs = Box::new(found.into_iter());
            Ok(addresses)
        })
    }
}

const PRIVATE_ADDRESS: &str = "The address is not a public address.";

fn public_redirects() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 20 {
            return attempt.error("redirect count exceeded");
        }
        if !crate::net::names_public_host(attempt.url().as_str()) {
            return attempt.error(PRIVATE_ADDRESS);
        }
        attempt.follow()
    })
}

fn public_client(policy: reqwest::redirect::Policy) -> reqwest::Client {
    reqwest::Client::builder()
        .tls_backend_preconfigured(TLS.clone())
        .no_proxy()
        .dns_resolver(Arc::new(PublicResolver))
        .redirect(policy)
        .connect_timeout(CONNECT_TIMEOUT)
        .build()
        .expect("HTTP client")
}

static PUBLIC_CLIENTS: LazyLock<Clients> = LazyLock::new(|| Clients {
    following: public_client(public_redirects()),
    manual: public_client(reqwest::redirect::Policy::none()),
});

struct PublicFetch;

impl Fetch for PublicFetch {
    fn fetch(&self, request: FetchRequest) -> BoxFuture<'_, Result<FetchResponse, Failure>> {
        Box::pin(async move {
            if url::Url::parse(&request.url).is_ok() && !crate::net::names_public_host(&request.url) {
                let cause = Failure::error(crate::texts::text("error.team.mcpPrivateAddressNotForMembers"));
                return Err(Failure::type_error("fetch failed").with_cause(cause));
            }
            node_fetch(request, PUBLIC_CLIENTS.clone()).await
        })
    }
}

pub fn public_only() -> SharedFetch {
    Arc::new(PublicFetch)
}

/// The global fetch as a [`SharedFetch`].
pub fn global() -> SharedFetch {
    Arc::new(NodeFetch)
}

#[allow(deprecated)]
static TLS: LazyLock<rustls::ClientConfig> = LazyLock::new(|| {
    use rustls_platform_verifier::BuilderVerifierExt;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = || {
        rustls::ClientConfig::builder_with_provider(Arc::clone(&provider))
            .with_safe_default_protocol_versions()
            .expect("TLS versions")
    };
    match builder().with_platform_verifier() {
        Ok(config) => config.with_no_client_auth(),
        Err(_) => {
            let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
            builder().with_root_certificates(roots).with_no_client_auth()
        }
    }
});

/// The fetch standard's "bad ports" (undici's `badPorts`): a request to one fails with `fetch failed` (cause
/// `bad port`) before it connects. (A redirect to one is not checked here: reqwest follows redirects itself.)
const BAD_PORTS: [u16; 82] = [
    1, 7, 9, 11, 13, 15, 17, 19, 20, 21, 22, 23, 25, 37, 42, 43, 53, 69, 77, 79, 87, 95, 101, 102, 103, 104, 109, 110,
    111, 113, 115, 117, 119, 123, 135, 137, 139, 143, 161, 179, 389, 427, 465, 512, 513, 514, 515, 526, 530, 531, 532,
    540, 548, 554, 556, 563, 587, 601, 636, 989, 990, 993, 995, 1719, 1720, 1723, 2049, 3659, 4045, 4190, 5060, 5061,
    6000, 6566, 6665, 6666, 6667, 6668, 6669, 6679, 6697, 10080,
];

/// undici's `connectTimeout`.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

static CLIENTS: LazyLock<Clients> =
    LazyLock::new(|| Clients::new(EnvProxy::from_env(|name| std::env::var(name).ok())));

fn build(policy: reqwest::redirect::Policy, proxy: Option<EnvProxy>) -> reqwest::Client {
    let mut builder = reqwest::Client::builder().tls_backend_preconfigured(TLS.clone()).no_proxy();
    if let Some(proxy) = proxy {
        builder = builder.proxy(reqwest::Proxy::custom(move |url| proxy.proxy_for(url)));
    }
    builder.redirect(policy).connect_timeout(CONNECT_TIMEOUT).build().expect("HTTP client")
}

/// Whether a value may go in a header (`Headers` refuses the others with a `TypeError`).
fn header_value_ok(value: &str) -> bool {
    !value.bytes().any(|byte| byte == b'\r' || byte == b'\n' || byte == 0)
}

async fn node_fetch(request: FetchRequest, clients: Clients) -> Result<FetchResponse, Failure> {
    if request.signal.as_ref().is_some_and(CancellationToken::is_cancelled) {
        return Err(Failure::aborted());
    }
    let parsed = url::Url::parse(&request.url)
        .map_err(|_| Failure::type_error(format!("Failed to parse URL from {}", request.url)))?;
    // Building the request checks the headers first (`new Request`), before the scheme and port checks of the fetch.
    let mut checked: Vec<String> = Vec::new();
    for (name, value) in &request.headers {
        let lower = name.to_ascii_lowercase();
        if !header_value_ok(value) {
            return Err(Failure::type_error(format!("Headers.append: \"{value}\" is an invalid header value.")));
        }
        if reqwest::header::HeaderName::from_bytes(lower.as_bytes()).is_err() {
            return Err(Failure::type_error(format!("Headers.append: \"{name}\" is an invalid header name.")));
        }
        checked.push(lower);
    }
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(Failure::type_error("fetch failed").with_cause(Failure::error("unknown scheme")));
    }
    if parsed.port().is_some_and(|port| BAD_PORTS.contains(&port)) {
        return Err(Failure::type_error("fetch failed").with_cause(Failure::error("bad port")));
    }
    let client = match request.redirect {
        Redirect::Follow => clients.following,
        Redirect::Manual => clients.manual,
    };
    let method_name = if request.method.is_empty() { "GET".to_owned() } else { request.method.to_ascii_uppercase() };
    let method = reqwest::Method::from_bytes(method_name.as_bytes())
        .map_err(|_| Failure::type_error(format!("'{}' is not a valid HTTP method.", request.method)))?;
    let mut builder = client.request(method.clone(), parsed.as_str());
    let mut names: Vec<String> = Vec::new();
    for lower in &checked {
        names.retain(|known| known != lower);
        names.push(lower.clone());
    }
    for name in &names {
        if let Some(value) = request.header(name) {
            builder = builder.header(name.as_str(), value.trim());
        }
    }
    let defaults = [("accept", "*/*"), ("accept-language", "*"), ("sec-fetch-mode", "cors"), ("user-agent", "node")];
    for (name, value) in defaults {
        if !names.iter().any(|known| known == name) {
            builder = builder.header(name, value);
        }
    }
    if let Some(body) = &request.body {
        builder = builder.body(body.clone());
    }
    let send = builder.send();
    let cancelled = async {
        match &request.signal {
            Some(token) => token.cancelled().await,
            None => std::future::pending().await,
        }
    };
    let response = tokio::select! {
        result = send => result.map_err(|error| Failure::type_error("fetch failed").with_cause(network_cause(&error, &request.url)))?,
        () = cancelled => return Err(Failure::aborted()),
    };
    let status = response.status().as_u16();
    let status_text = response
        .extensions()
        .get::<hyper::ext::ReasonPhrase>()
        .map(|reason| String::from_utf8_lossy(reason.as_bytes()).into_owned())
        .unwrap_or_else(|| http_reason(status).to_owned());
    let headers: Vec<(String, String)> = response
        .headers()
        .iter()
        .map(|(name, value)| (name.as_str().to_owned(), String::from_utf8_lossy(value.as_bytes()).into_owned()))
        .collect();
    let url = response.url().to_string();
    let no_body = method == reqwest::Method::HEAD || matches!(status, 204 | 205 | 304);
    Ok(FetchResponse {
        status,
        status_text,
        headers,
        url,
        body: if no_body { None } else { Some(Body::Network(response)) },
        signal: request.signal,
    })
}

/// The reason phrase of a status code (Node's `STATUS_CODES` for the usual ones).
pub fn http_reason(status: u16) -> &'static str {
    reqwest::StatusCode::from_u16(status).ok().and_then(|code| code.canonical_reason()).unwrap_or("")
}

/// The system error under `fetch failed`, as undici gives it.
fn network_cause(error: &reqwest::Error, url: &str) -> Failure {
    let parsed = url::Url::parse(url).ok();
    let host = parsed.as_ref().and_then(|url| url.host_str().map(str::to_owned)).unwrap_or_default();
    let bare_host = host.trim_start_matches('[').trim_end_matches(']').to_owned();
    let port = parsed.as_ref().and_then(url::Url::port_or_known_default).unwrap_or_default();
    let text = format!("{error:?}");
    let io_code = io_error_code(error);
    if error.is_timeout() || text.contains("ConnectTimeout") || (error.is_connect() && text.contains("timed out")) {
        return Failure {
            code: Some(crate::Code::Text("UND_ERR_CONNECT_TIMEOUT".to_owned())),
            ..Failure::of(
                "ConnectTimeoutError",
                "ConnectTimeoutError",
                format!("Connect Timeout Error (attempted address: {bare_host}:{port}, timeout: 10000ms)"),
            )
        };
    }
    if error.is_connect() && (text.contains("dns error") || text.contains("failed to lookup")) {
        return Failure::system("ENOTFOUND", format!("getaddrinfo ENOTFOUND {bare_host}"));
    }
    if let Some(code) = io_code.as_deref() {
        let syscall = if error.is_connect() { "connect" } else { "read" };
        let message = if syscall == "connect" {
            format!("{syscall} {code} {bare_host}:{port}")
        } else {
            format!("{syscall} {code}")
        };
        return Failure::system(code, message);
    }
    if text.contains("certificate") || text.contains("Certificate") || text.contains("InvalidCertificate") {
        let code = if text.contains("Expired") {
            "CERT_HAS_EXPIRED"
        } else if text.contains("NotValidForName") {
            "ERR_TLS_CERT_ALTNAME_INVALID"
        } else if text.contains("UnknownIssuer") && text.contains("self") {
            "DEPTH_ZERO_SELF_SIGNED_CERT"
        } else {
            "UNABLE_TO_VERIFY_LEAF_SIGNATURE"
        };
        let message = match code {
            "CERT_HAS_EXPIRED" => "certificate has expired".to_owned(),
            "ERR_TLS_CERT_ALTNAME_INVALID" => format!("Hostname/IP does not match certificate's altnames: Host: {bare_host}."),
            "DEPTH_ZERO_SELF_SIGNED_CERT" => "self-signed certificate".to_owned(),
            _ => "unable to verify the first certificate".to_owned(),
        };
        return Failure::system(code, message);
    }
    if text.contains("Parse") || text.contains("parse") || text.contains("invalid HTTP") {
        return Failure {
            code: Some(crate::Code::Text("HPE_INVALID_CONSTANT".to_owned())),
            ..Failure::of("HTTPParserError", "HTTPParserError", "Expected HTTP/")
        };
    }
    if error.is_redirect() {
        return Failure::error("redirect count exceeded");
    }
    Failure {
        code: Some(crate::Code::Text("UND_ERR_SOCKET".to_owned())),
        ..Failure::of("SocketError", "SocketError", "other side closed")
    }
}

/// The errno name of the I/O error under a request error (`ECONNREFUSED`, `ECONNRESET`, `EHOSTUNREACH`, ...).
fn io_error_code(error: &reqwest::Error) -> Option<String> {
    let mut source: Option<&(dyn std::error::Error + 'static)> = std::error::Error::source(error);
    while let Some(current) = source {
        if let Some(io) = current.downcast_ref::<std::io::Error>() {
            if let Some(code) = io.raw_os_error() {
                return Some(errno_name(code));
            }
            return match io.kind() {
                std::io::ErrorKind::ConnectionRefused => Some("ECONNREFUSED".to_owned()),
                std::io::ErrorKind::ConnectionReset => Some("ECONNRESET".to_owned()),
                std::io::ErrorKind::TimedOut => Some("ETIMEDOUT".to_owned()),
                std::io::ErrorKind::HostUnreachable => Some("EHOSTUNREACH".to_owned()),
                std::io::ErrorKind::NetworkUnreachable => Some("ENETUNREACH".to_owned()),
                std::io::ErrorKind::PermissionDenied => Some("EACCES".to_owned()),
                _ => None,
            };
        }
        source = current.source();
    }
    None
}

#[cfg(unix)]
fn errno_name(code: i32) -> String {
    format!("{:?}", nix::errno::Errno::from_raw(code))
}

#[cfg(not(unix))]
fn errno_name(code: i32) -> String {
    let name = match code {
        10013 => "EACCES",
        10048 => "EADDRINUSE",
        10049 => "EADDRNOTAVAIL",
        10050 => "ENETDOWN",
        10051 => "ENETUNREACH",
        10052 => "ENETRESET",
        10053 => "ECONNABORTED",
        10054 => "ECONNRESET",
        10060 => "ETIMEDOUT",
        10061 => "ECONNREFUSED",
        10064 => "EHOSTDOWN",
        10065 => "EHOSTUNREACH",
        11001 => "ENOTFOUND",
        _ => return format!("E{code}"),
    };
    name.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_public_fetch_does_not_connect_to_this_computer_or_follow_a_redirect_to_it() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = Arc::clone(&hits);
        tokio::spawn(async move {
            while listener.accept().await.is_ok() {
                counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        });
        for host in ["127.0.0.1", "localhost", "[::1]", "[::ffff:127.0.0.1]"] {
            let failure = public_only().fetch(FetchRequest::get(&format!("http://{host}:{port}/mcp"))).await;
            assert!(failure.is_err(), "{host}");
        }
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 0);
        use reqwest::dns::Resolve;
        let name = |host: &str| host.parse::<reqwest::dns::Name>().unwrap();
        assert!(PublicResolver.resolve(name("localhost")).await.is_err());
        assert!(PublicResolver.resolve(name("printer.local")).await.is_err());
        let target = url::Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap();
        assert!(!crate::net::names_public_host(target.as_str()));
    }

    #[tokio::test]
    async fn refused_connections_fail_like_node() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("port");
        let port = listener.local_addr().expect("address").port();
        drop(listener);
        let failure = NodeFetch.fetch(FetchRequest::get(&format!("http://127.0.0.1:{port}/mcp"))).await.expect_err("refused");
        assert_eq!(failure.class, "TypeError");
        assert_eq!(failure.message, "fetch failed");
        let cause = failure.cause.expect("cause");
        assert_eq!(cause.text_code(), Some("ECONNREFUSED"));
        assert_eq!(cause.message, format!("connect ECONNREFUSED 127.0.0.1:{port}"));
    }

    #[test]
    fn json_errors_read_like_v8() {
        let error = serde_json::from_str::<serde_json::Value>("<html>").expect_err("not JSON");
        assert_eq!(json_syntax_text("<html>", &error), "Unexpected token '<', \"<html>\" is not valid JSON");
        assert_eq!(json_syntax_text("", &error), "Unexpected end of JSON input");
    }
}
