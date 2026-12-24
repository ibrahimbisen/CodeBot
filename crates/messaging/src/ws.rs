//! Websocket client connections: `ws://` (local mock servers, tests) and `wss://` (TLS by hand with rustls on
//! the ring provider and the certificates of the system, so no native TLS library is needed).
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_tungstenite::WebSocketStream;

pub use tokio_tungstenite::tungstenite::Message;

pub trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

pub type WsStream = WebSocketStream<Box<dyn Io>>;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, thiserror::Error)]
pub enum WsConnectError {
    #[error("bad websocket address: {0}")]
    Address(String),
    #[error("could not connect: {0}")]
    Connect(String),
    #[error("websocket handshake failed: {0}")]
    Handshake(String),
    #[error("timed out while connecting")]
    Timeout,
}

/// Opens a websocket. Redirects are not followed.
pub async fn connect(address: &str) -> Result<WsStream, WsConnectError> {
    connect_via(address, None).await
}

/// Opens a websocket, through an HTTP proxy when `proxy` is one (`http://host:port`, or `https://host:port` for a
/// proxy spoken to over TLS): the proxy opens a tunnel (`CONNECT host:port`) and the websocket, with its own TLS for
/// `wss`, runs inside it. This is what `HttpsProxyAgent` does for the relay socket of the TypeScript app.
pub async fn connect_via(address: &str, proxy: Option<&str>) -> Result<WsStream, WsConnectError> {
    tokio::time::timeout(CONNECT_TIMEOUT, open(address, proxy))
        .await
        .map_err(|_| WsConnectError::Timeout)?
}

async fn tls(host: &str, stream: Box<dyn Io>) -> Result<Box<dyn Io>, WsConnectError> {
    let name = ServerName::try_from(host.to_string())
        .map_err(|e| WsConnectError::Address(e.to_string()))?;
    let tls = TlsConnector::from(codebot_tls::for_rustls())
        .connect(name, stream)
        .await
        .map_err(|e| WsConnectError::Connect(e.to_string()))?;
    Ok(Box::new(tls))
}

async fn tcp(host: &str, port: u16) -> Result<Box<dyn Io>, WsConnectError> {
    let tcp = TcpStream::connect((host, port))
        .await
        .map_err(|e| WsConnectError::Connect(e.to_string()))?;
    let _ = tcp.set_nodelay(true);
    Ok(Box::new(tcp))
}

/// The longest proxy answer head read before the tunnel is given up.
const PROXY_HEAD_LIMIT: usize = 16 * 1024;

/// Asks the proxy for a tunnel to `host:port`; the stream is the tunnel when it answers 2xx.
async fn tunnel(proxy: &str, host: &str, port: u16) -> Result<Box<dyn Io>, WsConnectError> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let url = url::Url::parse(proxy).map_err(|e| WsConnectError::Address(e.to_string()))?;
    let secure = match url.scheme() {
        "https" => true,
        "http" => false,
        other => return Err(WsConnectError::Address(format!("proxy scheme {other}"))),
    };
    let proxy_host = url
        .host_str()
        .ok_or_else(|| WsConnectError::Address("no proxy host".into()))?
        .to_string();
    let proxy_port = url.port().unwrap_or(if secure { 443 } else { 80 });
    let mut stream = tcp(&proxy_host, proxy_port).await?;
    if secure {
        stream = tls(&proxy_host, stream).await?;
    }
    let target = format!("{host}:{port}");
    let request = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n");
    stream
        .write_all(request.as_bytes())
        .await
        .map_err(|e| WsConnectError::Connect(e.to_string()))?;
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() >= PROXY_HEAD_LIMIT {
            return Err(WsConnectError::Connect(
                "the proxy answer is too long".into(),
            ));
        }
        let read = stream
            .read(&mut byte)
            .await
            .map_err(|e| WsConnectError::Connect(e.to_string()))?;
        if read == 0 {
            return Err(WsConnectError::Connect(
                "the proxy closed the connection".into(),
            ));
        }
        head.push(byte[0]);
    }
    let status_line = String::from_utf8_lossy(&head);
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok());
    match status {
        Some(code) if (200..300).contains(&code) => Ok(stream),
        Some(code) => Err(WsConnectError::Connect(format!(
            "the proxy refused the tunnel ({code})"
        ))),
        None => Err(WsConnectError::Connect("the proxy gave no status".into())),
    }
}

async fn open(address: &str, proxy: Option<&str>) -> Result<WsStream, WsConnectError> {
    let url = url::Url::parse(address).map_err(|e| WsConnectError::Address(e.to_string()))?;
    let secure = match url.scheme() {
        "wss" => true,
        "ws" => false,
        other => return Err(WsConnectError::Address(format!("scheme {other}"))),
    };
    let host = url
        .host_str()
        .ok_or_else(|| WsConnectError::Address("no host".into()))?
        .to_string();
    let port = url.port().unwrap_or(if secure { 443 } else { 80 });
    let mut stream = match proxy {
        Some(proxy) => tunnel(proxy, &host, port).await?,
        None => tcp(&host, port).await?,
    };
    if secure {
        stream = tls(&host, stream).await?;
    }
    let (socket, _) = tokio_tungstenite::client_async(address, stream)
        .await
        .map_err(|e| WsConnectError::Handshake(e.to_string()))?;
    Ok(socket)
}
