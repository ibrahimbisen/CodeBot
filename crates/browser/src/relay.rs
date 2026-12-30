//! Port of src/backend/browser-profiles/browser-proxy-relay.ts: a loopback HTTP proxy that Chrome
//! uses (with a random password) and that forwards each request through an `Exit`: SOCKS5 with a
//! user name and password (Chrome cannot sign in to SOCKS) or, later, a team computer.
use crate::{Res, err};
use futures_util::future::BoxFuture;
use std::{
    net::IpAddr,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::Semaphore,
    time::timeout,
};
use tokio_util::sync::CancellationToken;

pub const RELAY_USERNAME: &str = "codebot";
const HEAD_MAX_BYTES: usize = 64 * 1024;
const HEAD_TIMEOUT: Duration = Duration::from_secs(30);
const SOCKS_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_CONNECTIONS: usize = 256;
const HOP_HEADERS: [&str; 4] = [
    "proxy-authorization",
    "proxy-connection",
    "connection",
    "keep-alive",
];
const BAD_GATEWAY: &str =
    "HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
const BAD_REQUEST: &str =
    "HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
const SIGN_IN_REQUIRED: &str = "HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"CodeBot\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
const LOCAL_ADDRESS: &str = "The computer that this profile uses opens only public sites. It does not open addresses on a local network, so the page did not open.";

fn address_refused_response() -> String {
    format!(
        "HTTP/1.1 502 Bad Gateway\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{LOCAL_ADDRESS}",
        LOCAL_ADDRESS.len()
    )
}

pub trait Stream: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Stream for T {}

pub struct ExitConn {
    pub stream: Box<dyn Stream>,
    /// Bytes the exit already read beyond its own handshake.
    pub early: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ExitError {
    SignIn,
    /// The exit refuses local-network addresses.
    Address,
    Other(String),
}

/// What the browser shows for a proxy that failed (`BrowserProxyFailure` plus the address refusal).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RelayExitFailure {
    Unreachable,
    SignIn,
    Address,
}

pub trait Exit: Send + Sync + 'static {
    fn connect<'a>(
        &'a self,
        host: &'a str,
        port: u16,
    ) -> BoxFuture<'a, Result<ExitConn, ExitError>>;
}

pub struct SocksExit {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
}

fn socks_address(host: &str) -> Option<Vec<u8>> {
    let bare = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    match bare.parse::<IpAddr>() {
        Ok(IpAddr::V4(a)) => Some([&[1u8][..], &a.octets()].concat()),
        Ok(IpAddr::V6(a)) => Some([&[4u8][..], &a.octets()].concat()),
        Err(_) => {
            let n = host.as_bytes();
            (!n.is_empty() && n.len() <= 255).then(|| [&[3u8, n.len() as u8][..], n].concat())
        }
    }
}

async fn socks_handshake(
    s: &mut TcpStream,
    up: &SocksExit,
    host: &str,
    port: u16,
) -> Result<(), ExitError> {
    let io = |e: std::io::Error| ExitError::Other(e.to_string());
    let (user, pass) = (up.username.as_bytes(), up.password.as_bytes());
    let addr = socks_address(host).filter(|_| user.len() <= 255 && pass.len() <= 255);
    let Some(addr) = addr else {
        return Err(ExitError::Other("The SOCKS5 request is too long".into()));
    };
    s.write_all(&[5, 1, 2]).await.map_err(io)?;
    let mut r = [0u8; 2];
    s.read_exact(&mut r).await.map_err(io)?;
    if r[0] != 5 {
        return Err(ExitError::Other(
            "The SOCKS5 proxy refused the request".into(),
        ));
    }
    if r[1] != 2 {
        return Err(ExitError::SignIn);
    }
    let mut auth = vec![1, user.len() as u8];
    auth.extend_from_slice(user);
    auth.push(pass.len() as u8);
    auth.extend_from_slice(pass);
    s.write_all(&auth).await.map_err(io)?;
    s.read_exact(&mut r).await.map_err(io)?;
    if r[1] != 0 {
        return Err(ExitError::SignIn);
    }
    let mut req = vec![5, 1, 0];
    req.extend_from_slice(&addr);
    req.extend_from_slice(&port.to_be_bytes());
    s.write_all(&req).await.map_err(io)?;
    let mut head = [0u8; 5];
    s.read_exact(&mut head).await.map_err(io)?;
    if head[0] != 5 || head[1] != 0 {
        return Err(ExitError::Other(
            "The SOCKS5 proxy refused the request".into(),
        ));
    }
    let rest = match head[3] {
        1 => 4 + 2 - 1,
        4 => 16 + 2 - 1,
        3 => head[4] as usize + 2,
        _ => {
            return Err(ExitError::Other(
                "The SOCKS5 proxy refused the request".into(),
            ));
        }
    };
    let mut tail = vec![0u8; rest];
    s.read_exact(&mut tail).await.map_err(io)?;
    Ok(())
}

impl Exit for SocksExit {
    fn connect<'a>(
        &'a self,
        host: &'a str,
        port: u16,
    ) -> BoxFuture<'a, Result<ExitConn, ExitError>> {
        Box::pin(async move {
            let upstream = self.host.trim_start_matches('[').trim_end_matches(']');
            let work = async {
                let mut s = TcpStream::connect((upstream, self.port))
                    .await
                    .map_err(|e| ExitError::Other(e.to_string()))?;
                let _ = s.set_nodelay(true);
                socks_handshake(&mut s, self, host, port).await?;
                Ok::<_, ExitError>(s)
            };
            match timeout(SOCKS_TIMEOUT, work).await {
                Err(_) => Err(ExitError::Other("The SOCKS5 proxy did not answer".into())),
                Ok(r) => r.map(|s| ExitConn {
                    stream: Box::new(s),
                    early: vec![],
                }),
            }
        })
    }
}

struct Request {
    host: String,
    port: u16,
    head: Vec<u8>,
    tunnel: bool,
}

enum Parsed {
    Ok(Request),
    SignIn,
    Bad,
}

fn parse_authority(text: &str, default_port: Option<u16>) -> Option<(String, u16)> {
    let (host, port_text) = if let Some(rest) = text.strip_prefix('[') {
        let end = rest.find(']')?;
        let inner = &rest[..end];
        if inner.is_empty()
            || !inner
                .bytes()
                .all(|b| b.is_ascii_hexdigit() || b == b':' || b == b'.')
        {
            return None;
        }
        let after = &rest[end + 1..];
        (
            inner.to_string(),
            after
                .strip_prefix(':')
                .map(String::from)
                .or_else(|| after.is_empty().then(String::new)),
        )
    } else {
        match text.split_once(':') {
            Some((h, p)) => (h.to_string(), Some(p.to_string())),
            None => (text.to_string(), Some(String::new())),
        }
    };
    let port_text = port_text?;
    if host.is_empty()
        || host.len() > 255
        || host
            .chars()
            .any(|c| c.is_whitespace() || c == '/' || c == '[' || c == ']')
    {
        return None;
    }
    let port = if port_text.is_empty() {
        default_port?
    } else {
        if port_text.len() > 5 || !port_text.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let p: u32 = port_text.parse().ok()?;
        if !(1..=65_535).contains(&p) {
            return None;
        }
        p as u16
    };
    Some((host, port))
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

fn parse_request(head: &str, expected: &str) -> Parsed {
    let mut lines = head.split("\r\n");
    let first: Vec<&str> = lines.next().unwrap_or("").split(' ').collect();
    let [method, target, version] = first[..] else {
        return Parsed::Bad;
    };
    if version != "HTTP/1.0" && version != "HTTP/1.1" {
        return Parsed::Bad;
    }
    let mut headers: Vec<&str> = vec![];
    let mut authorized = false;
    for line in lines {
        let Some(colon) = line.find(':').filter(|&c| c > 0) else {
            return Parsed::Bad;
        };
        let name = line[..colon].trim().to_ascii_lowercase();
        if name == "proxy-authorization" {
            authorized = constant_time_eq(line[colon + 1..].trim().as_bytes(), expected.as_bytes());
        }
        if !HOP_HEADERS.contains(&name.as_str()) {
            headers.push(line);
        }
    }
    if !authorized {
        return Parsed::SignIn;
    }
    if method == "CONNECT" {
        return match parse_authority(target, None) {
            Some((host, port)) => Parsed::Ok(Request {
                host,
                port,
                head: vec![],
                tunnel: true,
            }),
            None => Parsed::Bad,
        };
    }
    let Ok(url) = url::Url::parse(target) else {
        return Parsed::Bad;
    };
    if url.scheme() != "http" {
        return Parsed::Bad;
    }
    let Some(host) = url.host_str() else {
        return Parsed::Bad;
    };
    let host = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_string();
    let port = url.port().unwrap_or(80);
    let path = format!(
        "{}{}",
        url.path(),
        url.query().map_or(String::new(), |q| format!("?{q}"))
    );
    let mut out = vec![format!("{method} {path} {version}")];
    out.extend(headers.iter().map(|h| h.to_string()));
    out.extend(["Connection: close".into(), String::new(), String::new()]);
    Parsed::Ok(Request {
        host,
        port,
        head: out.join("\r\n").into_bytes(),
        tunnel: false,
    })
}

pub struct Relay {
    pub host: &'static str,
    pub port: u16,
    pub username: &'static str,
    pub password: String,
    failure: Arc<Mutex<Option<RelayExitFailure>>>,
    token: CancellationToken,
}

impl Relay {
    /// `http://127.0.0.1:<port>` for `--proxy-server`.
    pub fn rules(&self) -> String {
        format!("http://{}:{}", self.host, self.port)
    }

    pub fn exit_failure(&self) -> Option<RelayExitFailure> {
        *self.failure.lock().unwrap()
    }

    pub async fn open(exit: Arc<dyn Exit>) -> Res<Relay> {
        use rand::RngCore;
        let mut raw = [0u8; 24];
        rand::rng().fill_bytes(&mut raw);
        let password: String = raw.iter().map(|b| format!("{b:02x}")).collect();
        let expected = format!(
            "Basic {}",
            base64_std(format!("{RELAY_USERNAME}:{password}").as_bytes())
        );
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let port = listener.local_addr()?.port();
        let token = CancellationToken::new();
        let failure = Arc::new(Mutex::new(None));
        let (t, f) = (token.clone(), failure.clone());
        let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
        tokio::spawn(async move {
            loop {
                let (client, _) = tokio::select! {
                    _ = t.cancelled() => break,
                    a = listener.accept() => match a {
                        Ok(a) => a,
                        Err(_) => {
                            tokio::time::sleep(Duration::from_millis(100)).await;
                            continue;
                        }
                    },
                };
                let Ok(permit) = slots.clone().try_acquire_owned() else {
                    continue;
                };
                let (exit, expected, f, t) =
                    (exit.clone(), expected.clone(), f.clone(), t.child_token());
                tokio::spawn(async move {
                    let _permit = permit;
                    tokio::select! {
                        _ = t.cancelled() => {}
                        _ = serve_client(client, exit, &expected, f, t.clone()) => {}
                    }
                });
            }
        });
        Ok(Relay {
            host: "127.0.0.1",
            port,
            username: RELAY_USERNAME,
            password,
            failure,
            token,
        })
    }

    /// Stop listening and drop every open connection.
    pub fn close(&self) {
        self.token.cancel();
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.token.cancel();
    }
}

fn base64_std(b: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(b)
}

async fn serve_client(
    mut client: TcpStream,
    exit: Arc<dyn Exit>,
    expected: &str,
    failure: Arc<Mutex<Option<RelayExitFailure>>>,
    token: CancellationToken,
) {
    let _ = client.set_nodelay(true);
    let mut head = Vec::new();
    let read_head = async {
        let mut buf = [0u8; 4096];
        loop {
            if let Some(end) = head.windows(4).position(|w| w == b"\r\n\r\n") {
                return Some(end);
            }
            if head.len() > HEAD_MAX_BYTES {
                return None;
            }
            match client.read(&mut buf).await {
                Ok(0) | Err(_) => return None,
                Ok(n) => head.extend_from_slice(&buf[..n]),
            }
        }
    };
    let end = match timeout(HEAD_TIMEOUT, read_head).await {
        Ok(Some(end)) => end,
        Ok(None) => {
            let _ = client.write_all(BAD_REQUEST.as_bytes()).await;
            return;
        }
        Err(_) => return,
    };
    let early = head[end + 4..].to_vec();
    let text = String::from_utf8_lossy(&head[..end]).replace('\u{fffd}', "?");
    let req = match parse_request(&text, expected) {
        Parsed::Bad => return fail(&mut client, BAD_REQUEST).await,
        Parsed::SignIn => return fail(&mut client, SIGN_IN_REQUIRED).await,
        Parsed::Ok(r) => r,
    };
    let conn = tokio::select! {
        _ = token.cancelled() => return,
        c = exit.connect(&req.host, req.port) => c,
    };
    match conn {
        Err(e) => {
            *failure.lock().unwrap() = Some(match e {
                ExitError::SignIn => RelayExitFailure::SignIn,
                ExitError::Address => RelayExitFailure::Address,
                ExitError::Other(_) => RelayExitFailure::Unreachable,
            });
            if e == ExitError::Address && !req.tunnel {
                fail(&mut client, &address_refused_response()).await
            } else {
                fail(&mut client, BAD_GATEWAY).await
            }
        }
        Ok(ExitConn {
            mut stream,
            early: from_site,
        }) => {
            *failure.lock().unwrap() = None;
            let ok = async {
                if req.tunnel {
                    client
                        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                        .await?;
                } else {
                    stream.write_all(&req.head).await?;
                }
                if !from_site.is_empty() {
                    client.write_all(&from_site).await?;
                }
                if !early.is_empty() {
                    stream.write_all(&early).await?;
                }
                tokio::io::copy_bidirectional(&mut client, &mut stream)
                    .await
                    .map(|_| ())
            };
            tokio::select! { _ = token.cancelled() => {} _ = ok => {} }
        }
    }
}

async fn fail(client: &mut TcpStream, response: &str) {
    let _ = client.write_all(response.as_bytes()).await;
    let _ = client.shutdown().await;
}

/// Convenience for hosts: build a SOCKS exit from stored proxy fields.
pub fn socks_exit(host: &str, port: u32, username: &str, password: &str) -> Res<SocksExit> {
    let Ok(port) = u16::try_from(port) else {
        return err("The proxy port is out of range.");
    };
    Ok(SocksExit {
        host: host.into(),
        port,
        username: username.into(),
        password: password.into(),
    })
}
