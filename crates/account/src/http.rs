//! The fetch of the account service (`accountServiceFetch` in `account-service-access.ts`: Electron `net.fetch` with
//! `credentials: "omit"` and `cache: "no-store"`), as a [`Transport`] so that tests can answer from a local server.
//!
//! A failure is what `net.fetch` throws after `accountServiceFetch` rewrote it: a `TypeError("fetch failed")` whose
//! cause has the Chromium net error name (`ERR_CONNECTION_REFUSED`, `ERR_CERT_AUTHORITY_INVALID`, ...), or the
//! `TimeoutError` of the request's `AbortSignal.timeout`. The timeout covers the request and the reading of the body,
//! as the signal does for `fetch` and `response.json()`.
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use url::Url;

/// Bodies larger than this are not read (no answer of the account service is near it; logos are at most 512 KiB).
const RESPONSE_LIMIT: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub method: &'static str,
    pub url: Url,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub timeout: Duration,
    /// `redirect: "error"`: a redirect fails the request.
    pub redirect_error: bool,
}

impl Request {
    pub fn new(method: &'static str, url: Url, timeout: Duration) -> Self {
        Self { method, url, headers: Vec::new(), body: None, timeout, redirect_error: false }
    }

    /// `Headers.set`: one value per name, names compared without case.
    pub fn set_header(&mut self, name: &str, value: &str) {
        self.headers.retain(|(existing, _)| !existing.eq_ignore_ascii_case(name));
        self.headers.push((name.to_owned(), value.to_owned()));
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(existing, _)| existing.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(existing, _)| existing.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
    }

    pub fn has_header(&self, name: &str) -> bool {
        self.header(name).is_some()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchError {
    /// `TypeError("fetch failed")`; the Chromium net error name of the cause when there is one.
    Network(Option<String>),
    /// The `TimeoutError` of `AbortSignal.timeout`.
    Timeout,
}

#[async_trait]
pub trait Transport: Send + Sync {
    async fn fetch(&self, request: Request) -> Result<Response, FetchError>;
}

/// The real network: ureq on a blocking thread, the system's trust store, the proxy from the environment.
pub struct HttpTransport {
    agent: Arc<ureq::Agent>,
}

impl Default for HttpTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl HttpTransport {
    pub fn new() -> Self {
        Self::trusting(ureq::tls::RootCerts::PlatformVerifier)
    }

    fn trusting(roots: ureq::tls::RootCerts) -> Self {
        let tls = ureq::tls::TlsConfig::builder().root_certs(roots).build();
        let config = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .tls_config(tls)
            .max_redirects(20)
            .user_agent("CodeBot")
            .build();
        Self { agent: Arc::new(ureq::Agent::new_with_config(config)) }
    }
}

#[async_trait]
impl Transport for HttpTransport {
    async fn fetch(&self, request: Request) -> Result<Response, FetchError> {
        let agent = Arc::clone(&self.agent);
        tokio::task::spawn_blocking(move || send_blocking(&agent, request))
            .await
            .unwrap_or(Err(FetchError::Network(None)))
    }
}

pub struct BundledRootsFirst {
    bundled: HttpTransport,
    system: HttpTransport,
}

impl Default for BundledRootsFirst {
    fn default() -> Self {
        Self { bundled: HttpTransport::trusting(ureq::tls::RootCerts::WebPki), system: HttpTransport::new() }
    }
}

#[async_trait]
impl Transport for BundledRootsFirst {
    async fn fetch(&self, request: Request) -> Result<Response, FetchError> {
        let answer = self.bundled.fetch(request.clone()).await;
        let Some(reason) = certificate_reason(&answer) else { return answer };
        tracing::info!("The bundled roots do not accept the certificate of the account service ({reason}), so the system checks it.");
        let checked = self.system.fetch(request).await;
        if certificate_reason(&checked).is_some() { answer } else { checked }
    }
}

fn certificate_reason(answer: &Result<Response, FetchError>) -> Option<&str> {
    match answer {
        Err(FetchError::Network(Some(reason))) if reason.starts_with("ERR_CERT_") => Some(reason),
        _ => None,
    }
}

fn send_blocking(agent: &ureq::Agent, request: Request) -> Result<Response, FetchError> {
    let Request { method, url, headers, body, timeout, redirect_error } = request;
    let url = url.as_str();
    let redirects = if redirect_error { 0 } else { 20 };
    let result = match method {
        "GET" | "DELETE" | "HEAD" => {
            let mut builder = match method {
                "GET" => agent.get(url),
                "HEAD" => agent.head(url),
                _ => agent.delete(url),
            };
            for (name, value) in &headers {
                builder = builder.header(name, value);
            }
            let builder = builder.config().timeout_global(Some(timeout)).max_redirects(redirects).build();
            match body {
                Some(bytes) => builder.force_send_body().send(&bytes[..]),
                None => builder.call(),
            }
        }
        _ => {
            let mut builder = match method {
                "POST" => agent.post(url),
                "PUT" => agent.put(url),
                _ => agent.patch(url),
            };
            for (name, value) in &headers {
                builder = builder.header(name, value);
            }
            let builder = builder.config().timeout_global(Some(timeout)).max_redirects(redirects).build();
            match body {
                Some(bytes) => builder.send(&bytes[..]),
                None => builder.send_empty(),
            }
        }
    };
    let mut response = result.map_err(fetch_error)?;
    let status = response.status().as_u16();
    if redirect_error && (300..400).contains(&status) && response.headers().contains_key("location") {
        return Err(FetchError::Network(None));
    }
    let headers = response
        .headers()
        .iter()
        .filter_map(|(name, value)| Some((name.as_str().to_owned(), value.to_str().ok()?.to_owned())))
        .collect();
    let body = if method == "HEAD" {
        Vec::new()
    } else {
        response.body_mut().with_config().limit(RESPONSE_LIMIT).read_to_vec().map_err(fetch_error)?
    };
    Ok(Response { status, headers, body })
}

/// The failure as `net.fetch` reports it: the Chromium net error of the same cause.
pub fn fetch_error(error: ureq::Error) -> FetchError {
    match error {
        ureq::Error::Timeout(_) => FetchError::Timeout,
        other => FetchError::Network(chromium_net_error(&other).map(str::to_owned)),
    }
}

fn chromium_net_error(error: &ureq::Error) -> Option<&'static str> {
    use std::io::ErrorKind;
    Some(match error {
        ureq::Error::HostNotFound => "ERR_NAME_NOT_RESOLVED",
        ureq::Error::TooManyRedirects => "ERR_TOO_MANY_REDIRECTS",
        ureq::Error::ConnectionFailed => "ERR_CONNECTION_FAILED",
        ureq::Error::Protocol(_) => "ERR_INVALID_HTTP_RESPONSE",
        ureq::Error::BodyExceedsLimit(_) => "ERR_FILE_TOO_BIG",
        ureq::Error::Rustls(tls) => return certificate_error(tls),
        ureq::Error::Tls(_) => "ERR_SSL_PROTOCOL_ERROR",
        ureq::Error::Io(io) if tls_error(io).is_some() => return tls_error(io).and_then(certificate_error),
        ureq::Error::Io(io) => match io.kind() {
            ErrorKind::ConnectionRefused => "ERR_CONNECTION_REFUSED",
            ErrorKind::ConnectionReset => "ERR_CONNECTION_RESET",
            ErrorKind::ConnectionAborted => "ERR_CONNECTION_ABORTED",
            ErrorKind::TimedOut => "ERR_CONNECTION_TIMED_OUT",
            ErrorKind::NotConnected | ErrorKind::BrokenPipe => "ERR_CONNECTION_CLOSED",
            ErrorKind::UnexpectedEof => "ERR_EMPTY_RESPONSE",
            ErrorKind::AddrNotAvailable | ErrorKind::HostUnreachable | ErrorKind::NetworkUnreachable => {
                "ERR_ADDRESS_UNREACHABLE"
            }
            ErrorKind::NetworkDown => "ERR_INTERNET_DISCONNECTED",
            _ if is_name_lookup_failure(io) => "ERR_NAME_NOT_RESOLVED",
            _ => "ERR_FAILED",
        },
        _ => return None,
    })
}

fn tls_error(error: &std::io::Error) -> Option<&rustls::Error> {
    error.get_ref()?.downcast_ref()
}

/// A TLS failure: the certificate errors as Chromium names them (`ERR_CERT_*`), else a protocol error.
fn certificate_error(error: &rustls::Error) -> Option<&'static str> {
    use rustls::CertificateError as Cert;
    Some(match error {
        rustls::Error::InvalidCertificate(cert) => match cert {
            Cert::NotValidForName | Cert::NotValidForNameContext { .. } => "ERR_CERT_COMMON_NAME_INVALID",
            Cert::Expired | Cert::ExpiredContext { .. } | Cert::NotValidYet | Cert::NotValidYetContext { .. } => {
                "ERR_CERT_DATE_INVALID"
            }
            Cert::Revoked => "ERR_CERT_REVOKED",
            Cert::UnknownIssuer | Cert::BadSignature | Cert::ApplicationVerificationFailure => {
                "ERR_CERT_AUTHORITY_INVALID"
            }
            _ => "ERR_CERT_INVALID",
        },
        _ => "ERR_SSL_PROTOCOL_ERROR",
    })
}

fn is_name_lookup_failure(error: &std::io::Error) -> bool {
    let text = error.to_string().to_ascii_lowercase();
    text.contains("failed to lookup address") || text.contains("nodename nor servname") || text.contains("name or service not known")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Error as IoError, ErrorKind};

    #[test]
    fn failures_have_the_chromium_names() {
        let io = |kind: ErrorKind| fetch_error(ureq::Error::Io(IoError::new(kind, "x")));
        assert_eq!(io(ErrorKind::ConnectionRefused), FetchError::Network(Some("ERR_CONNECTION_REFUSED".into())));
        assert_eq!(io(ErrorKind::ConnectionReset), FetchError::Network(Some("ERR_CONNECTION_RESET".into())));
        assert_eq!(fetch_error(ureq::Error::HostNotFound), FetchError::Network(Some("ERR_NAME_NOT_RESOLVED".into())));
        assert_eq!(fetch_error(ureq::Error::Timeout(ureq::Timeout::Global)), FetchError::Timeout);
        let tls = |cert| fetch_error(ureq::Error::Rustls(rustls::Error::InvalidCertificate(cert)));
        assert_eq!(
            tls(rustls::CertificateError::UnknownIssuer),
            FetchError::Network(Some("ERR_CERT_AUTHORITY_INVALID".into()))
        );
        assert_eq!(
            tls(rustls::CertificateError::NotValidForName),
            FetchError::Network(Some("ERR_CERT_COMMON_NAME_INVALID".into()))
        );
        assert_eq!(fetch_error(ureq::Error::BadUri("x".into())), FetchError::Network(None));
    }

    #[test]
    fn headers_are_set_once_without_case() {
        let mut request = Request::new("GET", Url::parse("https://a.example/").unwrap(), Duration::from_secs(1));
        request.set_header("authorization", "Bearer a");
        request.set_header("Authorization", "Bearer b");
        assert_eq!(request.headers, vec![("Authorization".to_owned(), "Bearer b".to_owned())]);
        assert_eq!(request.header("AUTHORIZATION"), Some("Bearer b"));
    }
}
