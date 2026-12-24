//! The websocket to WhatsApp: `wss://web.whatsapp.com/ws/chat` with the web origin, TLS by rustls (ring
//! provider, the certificates of the system) as in `codebot-messaging`. `ws://` addresses work too (local mock servers).
use crate::socket::{Dialer, FrameSink, FrameStream};
use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use std::io;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::TlsConnector;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;

/// `DEFAULT_CONNECTION_CONFIG.waWebSocketUrl`. Baileys never adds the routing info to the URL (its check
/// compares `protocol` with `'wss'` while the URL protocol is `'wss:'`), so neither does this.
pub const WA_WEB_SOCKET_URL: &str = "wss://web.whatsapp.com/ws/chat";
/// `DEFAULT_ORIGIN`.
pub const DEFAULT_ORIGIN: &str = "https://web.whatsapp.com";

trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

/// Dials a websocket address and speaks binary messages.
pub struct WsDialer {
    pub address: String,
    pub origin: String,
}

impl WsDialer {
    pub fn whatsapp() -> Self {
        WsDialer {
            address: WA_WEB_SOCKET_URL.into(),
            origin: DEFAULT_ORIGIN.into(),
        }
    }

    pub fn local(address: impl Into<String>) -> Self {
        WsDialer {
            address: address.into(),
            origin: DEFAULT_ORIGIN.into(),
        }
    }
}

fn other(error: impl std::fmt::Display) -> io::Error {
    io::Error::other(error.to_string())
}

#[async_trait]
impl Dialer for WsDialer {
    async fn dial(&self) -> io::Result<(FrameSink, FrameStream)> {
        let url = url::Url::parse(&self.address).map_err(other)?;
        let secure = match url.scheme() {
            "wss" => true,
            "ws" => false,
            scheme => return Err(other(format!("unsupported scheme {scheme}"))),
        };
        let host = url.host_str().ok_or_else(|| other("no host"))?.to_string();
        let port = url.port().unwrap_or(if secure { 443 } else { 80 });
        let tcp = TcpStream::connect((host.as_str(), port)).await?;
        let _ = tcp.set_nodelay(true);
        let stream: Box<dyn Io> = if secure {
            let name = ServerName::try_from(host.clone()).map_err(other)?;
            Box::new(TlsConnector::from(codebot_tls::for_rustls()).connect(name, tcp).await?)
        } else {
            Box::new(tcp)
        };
        let mut request = self.address.as_str().into_client_request().map_err(other)?;
        request
            .headers_mut()
            .insert("Origin", HeaderValue::from_str(&self.origin).map_err(other)?);
        let (socket, _) = tokio_tungstenite::client_async(request, stream)
            .await
            .map_err(other)?;
        let (write, read) = socket.split();
        let sink = write
            .with(|bytes: Vec<u8>| async move { Ok::<_, tokio_tungstenite::tungstenite::Error>(Message::Binary(bytes.into())) })
            .sink_map_err(other);
        let stream = read.filter_map(|message| async move {
            match message {
                Ok(Message::Binary(bytes)) => Some(Ok(bytes.to_vec())),
                Ok(Message::Text(text)) => Some(Ok(text.as_bytes().to_vec())),
                Ok(Message::Close(_)) => Some(Err(io::Error::new(io::ErrorKind::ConnectionAborted, "closed"))),
                Ok(_) => None,
                Err(error) => Some(Err(other(error))),
            }
        });
        Ok((Box::pin(sink), Box::pin(stream)))
    }
}
