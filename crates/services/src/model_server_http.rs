//! The HTTP reader of local model servers: `readServer` in `src/main/local-model-servers/server-read.ts`. One GET with
//! the saved headers, no redirects (a redirect could carry the API key to another host), no proxy, one timeout for the
//! whole read, and a body limit (first the declared `Content-Length`, then the bytes read).
use crate::model_servers::{Answer, ReadFailure, ReadRequest, ServerReader, request_headers};
use codebot_catalog::skills::js_trim;
use std::io::ErrorKind;
use std::time::{Duration, Instant};

/// undici's `badPorts` (the same list as `crates/mcp/src/fetch.rs`).
const BAD_PORTS: [u16; 82] = [
    1, 7, 9, 11, 13, 15, 17, 19, 20, 21, 22, 23, 25, 37, 42, 43, 53, 69, 77, 79, 87, 95, 101, 102, 103, 104, 109, 110,
    111, 113, 115, 117, 119, 123, 135, 137, 139, 143, 161, 179, 389, 427, 465, 512, 513, 514, 515, 526, 530, 531, 532,
    540, 548, 554, 556, 563, 587, 601, 636, 989, 990, 993, 995, 1719, 1720, 1723, 2049, 3659, 4045, 4190, 5060, 5061,
    6000, 6566, 6665, 6666, 6667, 6668, 6669, 6679, 6697, 10080,
];

/// A longer time-out could overflow the deadline clock; the app asks for seconds.
const LONGEST_READ_MS: u64 = 24 * 60 * 60 * 1000;

/// Reads model servers over HTTP and HTTPS. It keeps no state, so one value can serve many reads at the same time.
#[derive(Debug, Default, Clone, Copy)]
pub struct HttpServerReader;

impl ServerReader for HttpServerReader {
    fn read(&self, request: &ReadRequest) -> Result<Answer, ReadFailure> {
        // The fetch standard's bad ports fail before they connect (`fetch failed`, cause `bad port`), which the reader
        // takes for an unreachable server, not a refused one.
        if request.url.port().is_some_and(|port| BAD_PORTS.contains(&port)) {
            return Err(ReadFailure::Unreachable);
        }
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .max_redirects(0)
            .http_status_as_error(false)
            .tls_config(codebot_tls::for_ureq())
            .proxy(None)
            .timeout_global(Some(Duration::from_millis(request.timeout_ms.min(LONGEST_READ_MS))))
            .build()
            .into();
        let mut call = agent.get(request.url.as_str());
        for (name, value) in request_headers(request.url, request.credentials, request.accept) {
            call = call.header(name, value);
        }
        let started = Instant::now();
        let response = call.call().map_err(|error| connect_failure(&error))?;
        let status = response.status().as_u16();
        if (300..400).contains(&status) {
            return Err(ReadFailure::Redirect);
        }
        if status == 401 || status == 403 {
            return Err(ReadFailure::Unauthorized(status));
        }
        if !(200..300).contains(&status) {
            return Err(ReadFailure::Http(status));
        }
        let header = |name: &str| response.headers().get(name).and_then(|value| value.to_str().ok()).map(str::to_owned);
        let content_type = header("content-type");
        if declared_length(header("content-length").as_deref()).is_some_and(|declared| declared > request.body_limit as f64) {
            return Err(ReadFailure::TooLarge);
        }
        let body = response.into_body().into_with_config().limit(request.body_limit as u64).read_to_vec().map_err(|error| match error {
            ureq::Error::BodyExceedsLimit(_) => ReadFailure::TooLarge,
            ureq::Error::Timeout(_) => ReadFailure::Timeout,
            ureq::Error::Io(io) if io.kind() == ErrorKind::TimedOut => ReadFailure::Timeout,
            _ => ReadFailure::Unreachable,
        })?;
        Ok(Answer {
            body: String::from_utf8_lossy(&body).into_owned(),
            content_type,
            ms: crate::model_servers::js_round(started.elapsed().as_secs_f64() * 1000.0).max(0.0) as u64,
        })
    }
}

/// `Number(response.headers.get("content-length"))` when it is a finite number (a missing header counts as 0).
pub(crate) fn declared_length(header: Option<&str>) -> Option<f64> {
    let text = js_trim(header.unwrap_or_default());
    if text.is_empty() {
        return Some(0.0);
    }
    // Decimal text only: Rust would also read "inf" and "NaN", which JavaScript reads as NaN.
    if !text.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'-' | b'+')) {
        return None;
    }
    text.parse::<f64>().ok().filter(|value| value.is_finite())
}

/// `connectFailure(error)`: what kind of failure stopped the request before an answer came.
fn connect_failure(error: &ureq::Error) -> ReadFailure {
    match error {
        ureq::Error::Timeout(_) => ReadFailure::Timeout,
        ureq::Error::HostNotFound => ReadFailure::NotFound,
        ureq::Error::Io(io) => match io.kind() {
            ErrorKind::ConnectionRefused => ReadFailure::Refused,
            ErrorKind::TimedOut => ReadFailure::Timeout,
            _ if is_name_lookup_failure(io) => ReadFailure::NotFound,
            _ => ReadFailure::Unreachable,
        },
        _ => ReadFailure::Unreachable,
    }
}

/// The name lookup failed (Node gives ENOTFOUND or EAI_AGAIN). The standard library reports `getaddrinfo` errors with
/// this text on unix, and with the WSA lookup codes on Windows.
fn is_name_lookup_failure(error: &std::io::Error) -> bool {
    const WSAHOST_NOT_FOUND: i32 = 11001;
    const WSATRY_AGAIN: i32 = 11002;
    const WSANO_DATA: i32 = 11004;
    error.to_string().starts_with("failed to lookup address information")
        || (cfg!(windows) && matches!(error.raw_os_error(), Some(WSAHOST_NOT_FOUND | WSATRY_AGAIN | WSANO_DATA)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bad_port_is_unreachable_not_refused() {
        let url = url::Url::parse("http://127.0.0.1:9/models").unwrap();
        let request = ReadRequest { url: &url, credentials: None, timeout_ms: 1000, body_limit: 1024, accept: "application/json" };
        assert_eq!(HttpServerReader.read(&request).unwrap_err(), ReadFailure::Unreachable);
    }

    #[test]
    fn declared_lengths_read_like_number() {
        assert_eq!(declared_length(None), Some(0.0));
        assert_eq!(declared_length(Some(" 12 ")), Some(12.0));
        assert_eq!(declared_length(Some("1e3")), Some(1000.0));
        assert_eq!(declared_length(Some("12, 12")), None);
        assert_eq!(declared_length(Some("abc")), None);
        assert_eq!(declared_length(Some("inf")), None);
    }

    #[test]
    fn connect_failures_are_sorted_like_the_node_codes() {
        let io = |kind: ErrorKind, text: &str| ureq::Error::Io(std::io::Error::new(kind, text.to_owned()));
        assert_eq!(connect_failure(&io(ErrorKind::ConnectionRefused, "refused")), ReadFailure::Refused);
        assert_eq!(connect_failure(&io(ErrorKind::TimedOut, "timed out")), ReadFailure::Timeout);
        assert_eq!(connect_failure(&ureq::Error::Timeout(ureq::Timeout::Connect)), ReadFailure::Timeout);
        assert_eq!(connect_failure(&ureq::Error::HostNotFound), ReadFailure::NotFound);
        let lookup = io(ErrorKind::Other, "failed to lookup address information: nodename nor servname provided, or not known");
        assert_eq!(connect_failure(&lookup), ReadFailure::NotFound);
        assert_eq!(connect_failure(&io(ErrorKind::ConnectionReset, "reset")), ReadFailure::Unreachable);
        assert_eq!(connect_failure(&ureq::Error::BadUri("x".to_owned())), ReadFailure::Unreachable);
    }
}
