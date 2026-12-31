//! The socket of the Team API host: `createServer` + `listenLoopback` of `src/main/team-api-server.ts` and
//! `src/main/listen-loopback.ts`. It binds `127.0.0.1` (the preferred port first, else any free port), reads each
//! request with its body (up to [`BODY_LIMIT`] + 1 bytes, so a route that reads JSON can answer 413), and hands it to a
//! [`Handler`]. The routes live in the handler (`codebot_host::api_server`); this module never decides an answer.
//!
//! WebSocket upgrades are passed to the handler with `upgrade` set: it answers with a plain status (`401`, `404`,
//! `426`), as the TS `upgrade` listener writes `HTTP/1.1 <status>\r\nConnection: close` and destroys the socket, or
//! accepts the socket ([`HttpResponse::accept_socket`], `webSockets.handleUpgrade`): then the handler gets an
//! [`EventSocket`] (text frames in, text frames and a close out).
use std::future::Future;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderName, HeaderValue, Request, Response, StatusCode, header};
use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpListener;
use tokio::sync::{Notify, mpsc, oneshot};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, Role, WebSocketConfig};
use tokio::task::JoinHandle;

/// `JSON_LIMIT` of the TS routes: a request body is read up to this size.
pub const BODY_LIMIT: usize = 1024 * 1024;
/// `ATTACHMENT_LIMITS.fileBytes`: the body of an attachment upload (`POST /v1/attachments`, `readBinary`).
pub const ATTACHMENT_BODY_LIMIT: usize = 100 * 1024 * 1024;
const RECORDING_LIMIT: usize = 20 * 1024 * 1024;
/// The largest part of a file that comes in parts (`AGENT_IMPORT_V2_CHUNK_BYTES`, `INSTANCE_TRANSFER_CHUNK_BYTES`).
pub const PART_LIMIT: usize = 8 * 1024 * 1024;
/// `EVENT_PAYLOAD_LIMIT`: the largest frame a client may send on a socket.
pub const SOCKET_PAYLOAD_LIMIT: usize = 256 * 1024;
pub const TEXT_BACKLOG_LIMIT: usize = 32 * 1024 * 1024;
const TEXT_FRAME_COST: usize = 1024;
/// How long `stop` waits for the requests in flight before it drops their connections.
const STOP_GRACE: Duration = Duration::from_secs(5);

/// One request as `node:http` gives it to `#handle`.
#[derive(Debug, Clone, Default)]
pub struct HttpRequest {
    pub method: String,
    /// `request.url`: the path and the query.
    pub target: String,
    /// Header names in lower case; a repeated header is one entry with the values joined by `, ` (Node).
    pub headers: Vec<(String, String)>,
    /// The body; `None` when it is larger than [`BODY_LIMIT`] (`readBodyWithin` gives `null`).
    pub body: Option<Vec<u8>>,
    /// `request.socket.remoteAddress` (`127.0.0.1`, or `::ffff:127.0.0.1` in Node for a dual stack socket).
    pub remote_address: String,
    /// The request asks for a protocol upgrade (`server.on("upgrade")` in TS, not `#handle`).
    pub upgrade: bool,
}

impl HttpRequest {
    /// The first value of a header (`firstHeaderValue`), by lower case name.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
    }
}

/// One answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// The upgrade is accepted: the socket goes to this callback.
    pub accept: Option<SocketAccept>,
}

/// An accepted WebSocket upgrade: the protocol the server picks and what gets the open socket.
#[derive(Clone)]
pub struct SocketAccept {
    /// `client.protocol`: the first protocol the client offered (`ws` picks the first one).
    pub protocol: Option<String>,
    pub on_open: Arc<dyn Fn(EventSocket) + Send + Sync>,
    /// The largest message the client may send ([`SOCKET_PAYLOAD_LIMIT`] unless a route takes more).
    pub max_message: usize,
}

impl std::fmt::Debug for SocketAccept {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("SocketAccept").field("protocol", &self.protocol).finish_non_exhaustive()
    }
}

impl PartialEq for SocketAccept {
    fn eq(&self, other: &Self) -> bool {
        self.protocol == other.protocol && Arc::ptr_eq(&self.on_open, &other.on_open)
    }
}

impl Eq for SocketAccept {}

/// A frame from the client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SocketMessage {
    Text(String),
    /// A binary frame (`isBinary`).
    Binary,
}

enum Outgoing {
    Text(String),
    /// A binary frame and its size (counted in [`SocketSender::buffered`] until it is written).
    Binary(Vec<u8>),
    Ping,
    Close(u16, String),
}

#[derive(Default)]
struct TextBacklog {
    size: AtomicUsize,
    full: AtomicBool,
    filled: Notify,
}

impl TextBacklog {
    fn cost(text: &str) -> usize {
        text.len() + TEXT_FRAME_COST
    }

    fn add(&self, text: &str) -> bool {
        let cost = Self::cost(text);
        let before = self.size.fetch_add(cost, Ordering::SeqCst);
        if before > 0 && before + cost > TEXT_BACKLOG_LIMIT && !self.full.swap(true, Ordering::SeqCst) {
            tracing::warn!(waiting_bytes = before, "A client did not read its events. Its connection ends.");
            self.filled.notify_one();
        }
        !self.full.load(Ordering::SeqCst)
    }

    fn remove(&self, cost: usize) {
        self.size.fetch_sub(cost, Ordering::SeqCst);
    }
}

/// What the server writes to an open socket (cheap to clone; a send after the close is dropped).
#[derive(Clone)]
pub struct SocketSender(mpsc::UnboundedSender<Outgoing>, Arc<AtomicUsize>, Arc<TextBacklog>);

impl SocketSender {
    pub fn send_text(&self, text: String) -> bool {
        self.is_open() && self.2.add(&text) && self.0.send(Outgoing::Text(text)).is_ok()
    }

    /// `client.send(bytes, { binary: true })`. False when the socket is closed.
    pub fn send_binary(&self, bytes: Vec<u8>) -> bool {
        let size = bytes.len();
        self.1.fetch_add(size, Ordering::SeqCst);
        if self.0.send(Outgoing::Binary(bytes)).is_err() {
            self.1.fetch_sub(size, Ordering::SeqCst);
            return false;
        }
        true
    }

    /// `client.bufferedAmount` for binary frames: the bytes queued and not yet written.
    pub fn buffered(&self) -> usize {
        self.1.load(Ordering::SeqCst)
    }

    /// `client.ping()` (the heartbeat).
    pub fn ping(&self) {
        let _ = self.0.send(Outgoing::Ping);
    }

    /// `client.close(code, reason)`.
    pub fn close(&self, code: u16, reason: &str) {
        let _ = self.0.send(Outgoing::Close(code, reason.to_string()));
    }

    /// The socket is still open (`readyState === OPEN`, as far as the server knows).
    pub fn is_open(&self) -> bool {
        !self.0.is_closed() && !self.2.full.load(Ordering::SeqCst)
    }
}

/// An open WebSocket: the client's frames (the receiver ends when the socket closes) and the sender.
pub struct EventSocket {
    pub incoming: mpsc::UnboundedReceiver<SocketMessage>,
    pub sender: SocketSender,
}

impl HttpResponse {
    /// `response.writeHead(status); response.end()`.
    pub fn empty(status: u16) -> Self {
        Self { status, headers: Vec::new(), body: Vec::new(), accept: None }
    }

    /// The answer of a refused upgrade: `HTTP/1.1 <status>` with `Connection: close` and no body.
    pub fn refused_upgrade(status: u16) -> Self {
        Self { status, headers: vec![("connection".into(), "close".into())], body: Vec::new(), accept: None }
    }

    /// `webSockets.handleUpgrade`: `101 Switching Protocols`, then the socket goes to `on_open`.
    pub fn accept_socket(protocol: Option<String>, on_open: Arc<dyn Fn(EventSocket) + Send + Sync>) -> Self {
        Self::accept_socket_up_to(protocol, SOCKET_PAYLOAD_LIMIT, on_open)
    }

    /// [`Self::accept_socket`] for a socket whose client may send messages up to `max_message` bytes (the `ws` default
    /// of a TS socket server without `maxPayload`, such as the live browser view's).
    pub fn accept_socket_up_to(
        protocol: Option<String>,
        max_message: usize,
        on_open: Arc<dyn Fn(EventSocket) + Send + Sync>,
    ) -> Self {
        let accept = SocketAccept { protocol, on_open, max_message: max_message.max(1) };
        Self { status: 101, headers: Vec::new(), body: Vec::new(), accept: Some(accept) }
    }
}

pub type HandlerFuture = Pin<Box<dyn Future<Output = HttpResponse> + Send>>;

/// The routes of the host.
pub trait Handler: Send + Sync + 'static {
    fn handle(&self, request: HttpRequest) -> HandlerFuture;
}

/// A listening Team API socket.
pub struct LoopbackServer {
    port: u16,
    shutdown: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
}

impl LoopbackServer {
    /// `server.address().port`.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// `server.close()`: no new connections; the requests in flight end (at most [`STOP_GRACE`]), idle keep-alive
    /// connections are closed.
    pub async fn stop(mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        if let Some(mut task) = self.task.take()
            && tokio::time::timeout(STOP_GRACE, &mut task).await.is_err()
        {
            task.abort();
        }
    }
}

impl Drop for LoopbackServer {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
    }
}

/// `listenLoopback(server, noPort, preferredPort)`: the preferred port when it is free, else a free port.
pub async fn listen_loopback(handler: Arc<dyn Handler>, preferred_port: Option<u16>) -> io::Result<LoopbackServer> {
    let listener = match preferred_port {
        Some(port) => match TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await {
            Ok(listener) => listener,
            Err(_) => TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?,
        },
        None => TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?,
    };
    let port = listener.local_addr()?.port();
    let router = Router::new().fallback(serve).with_state(handler);
    let (shutdown, stopped) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        let service = router.into_make_service_with_connect_info::<SocketAddr>();
        let served = axum::serve(listener, service).with_graceful_shutdown(async move {
            let _ = stopped.await;
        });
        // A failed accept loop ends the server, as a Node server with no `error` listener closes.
        let _ = served.await;
    });
    Ok(LoopbackServer { port, shutdown: Some(shutdown), task: Some(task) })
}

/// The largest body that a `POST` route reads: a file (`ATTACHMENT_LIMITS.fileBytes`, `AGENT_IMPORT_UPLOAD_BYTES`,
/// `INSTANCE_TRANSFER_REMOTE_BYTES`, a file for a page of the browser), one part of a file, else JSON.
fn body_limit(path: &str) -> usize {
    match path {
        "/v1/attachments" | "/v1/agent-import/stage" | "/v1/instance-transfer/stage" | "/v1/browser/view/files" => ATTACHMENT_BODY_LIMIT,
        "/v1/voice-server/transcribe" => RECORDING_LIMIT,
        "/v1/agent-import/v2/chunk" | "/v1/instance-transfer-chunks/upload/chunk" => PART_LIMIT,
        _ => BODY_LIMIT,
    }
}

/// One request. Its work goes on to the end when the client does not wait for the answer, as in Node.
async fn serve(
    State(handler): State<Arc<dyn Handler>>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    mut request: Request<Body>,
) -> Response<Body> {
    let on_upgrade = request.extensions_mut().remove::<hyper::upgrade::OnUpgrade>();
    let (parts, body) = request.into_parts();
    let socket_key = parts.headers.get(header::SEC_WEBSOCKET_KEY).map(|key| derive_accept_key(key.as_bytes()));
    let mut headers: Vec<(String, String)> = Vec::new();
    for (name, value) in &parts.headers {
        // Node reads header bytes as Latin-1.
        let text: String = value.as_bytes().iter().map(|byte| char::from(*byte)).collect();
        let key = name.as_str().to_string();
        match headers.iter_mut().find(|(existing, _)| *existing == key) {
            Some((_, joined)) => {
                joined.push_str(", ");
                joined.push_str(&text);
            }
            None => headers.push((key, text)),
        }
    }
    let upgrade = parts.headers.contains_key(header::UPGRADE);
    let limit = if parts.method == hyper::Method::POST { body_limit(parts.uri.path()) } else { BODY_LIMIT };
    let body = if upgrade { Some(Vec::new()) } else { to_bytes(body, limit).await.ok().map(|bytes| bytes.to_vec()) };
    let target = parts.uri.path_and_query().map_or_else(|| parts.uri.path().to_string(), |value| value.to_string());
    let request = HttpRequest {
        method: parts.method.as_str().to_string(),
        target,
        headers,
        body,
        remote_address: address.ip().to_string(),
        upgrade,
    };
    let failed = HttpResponse { status: 500, headers: Vec::new(), body: Vec::new(), accept: None };
    let answer = tokio::spawn(handler.handle(request)).await.unwrap_or(failed);
    if let Some(accept) = answer.accept {
        return match (on_upgrade, socket_key) {
            (Some(on_upgrade), Some(accept_key)) => open_socket(on_upgrade, accept_key, accept),
            // Not a WebSocket handshake (no key, or a connection hyper cannot upgrade).
            _ => {
                let mut response = Response::new(Body::empty());
                *response.status_mut() = StatusCode::BAD_REQUEST;
                response
            }
        };
    }
    let mut response = Response::new(Body::from(answer.body));
    *response.status_mut() = StatusCode::from_u16(answer.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    for (name, value) in answer.headers {
        if let (Ok(name), Ok(value)) = (HeaderName::try_from(name), HeaderValue::try_from(value)) {
            response.headers_mut().append(name, value);
        }
    }
    response
}

/// `101 Switching Protocols`, then the frames of the socket in a task of their own.
fn open_socket(on_upgrade: hyper::upgrade::OnUpgrade, accept_key: String, accept: SocketAccept) -> Response<Body> {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
    let headers = response.headers_mut();
    headers.insert(header::CONNECTION, HeaderValue::from_static("Upgrade"));
    headers.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
    if let Ok(value) = HeaderValue::try_from(accept_key) {
        headers.insert(header::SEC_WEBSOCKET_ACCEPT, value);
    }
    if let Some(protocol) = accept.protocol.as_deref().and_then(|protocol| HeaderValue::try_from(protocol).ok()) {
        headers.insert(header::SEC_WEBSOCKET_PROTOCOL, protocol);
    }
    tokio::spawn(async move {
        let Ok(upgraded) = on_upgrade.await else { return };
        // `maxPayload: EVENT_PAYLOAD_LIMIT` of the TS socket server, or the larger limit of the route.
        let limit = accept.max_message;
        let config = WebSocketConfig::default().max_message_size(Some(limit)).max_frame_size(Some(limit));
        let socket =
            WebSocketStream::from_raw_socket(hyper_util::rt::TokioIo::new(upgraded), Role::Server, Some(config)).await;
        pump(socket, accept.on_open).await;
    });
    response
}

/// Moves frames between the socket and the handler until either side closes.
async fn pump<S>(socket: WebSocketStream<S>, on_open: Arc<dyn Fn(EventSocket) + Send + Sync>)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let (incoming_tx, incoming) = mpsc::unbounded_channel();
    let (outgoing_tx, mut outgoing) = mpsc::unbounded_channel();
    let queued = Arc::new(AtomicUsize::new(0));
    let backlog = Arc::new(TextBacklog::default());
    let sender = SocketSender(outgoing_tx, Arc::clone(&queued), Arc::clone(&backlog));
    on_open(EventSocket { incoming, sender });
    let (mut sink, mut stream) = socket.split();
    loop {
        tokio::select! {
            () = backlog.filled.notified() => break,
            frame = stream.next() => match frame {
                Some(Ok(Message::Text(text))) => {
                    let _ = incoming_tx.send(SocketMessage::Text(text.as_str().to_string()));
                }
                Some(Ok(Message::Binary(_))) => {
                    let _ = incoming_tx.send(SocketMessage::Binary);
                }
                Some(Ok(Message::Close(_))) => {
                    // Sends the close reply tungstenite queued (`ws` echoes the client's code).
                    let _ = sink.close().await;
                    break;
                }
                Some(Err(_)) | None => break,
                // Pings are answered by the protocol layer.
                Some(Ok(_)) => {}
            },
            command = outgoing.recv() => match command {
                Some(Outgoing::Text(text)) => {
                    let cost = TextBacklog::cost(&text);
                    let sent = tokio::select! {
                        sent = sink.send(Message::text(text)) => sent.is_ok(),
                        () = backlog.filled.notified() => false,
                    };
                    if !sent {
                        break;
                    }
                    backlog.remove(cost);
                }
                Some(Outgoing::Binary(bytes)) => {
                    let size = bytes.len();
                    let sent = sink.send(Message::binary(bytes)).await;
                    queued.fetch_sub(size, Ordering::SeqCst);
                    if sent.is_err() {
                        break;
                    }
                }
                Some(Outgoing::Ping) => {
                    if sink.send(Message::Ping(Vec::new().into())).await.is_err() {
                        break;
                    }
                }
                Some(Outgoing::Close(code, reason)) => {
                    let frame = CloseFrame { code: CloseCode::from(code), reason: reason.into() };
                    let _ = sink.send(Message::Close(Some(frame))).await;
                    // Wait for the client's close frame (or the end of the stream), as `ws` does.
                    let _ = tokio::time::timeout(Duration::from_secs(5), async {
                        while let Some(Ok(frame)) = stream.next().await {
                            if matches!(frame, Message::Close(_)) {
                                break;
                            }
                        }
                    })
                    .await;
                    break;
                }
                // The handler dropped its sender: close normally.
                None => {
                    let _ = sink.send(Message::Close(None)).await;
                    break;
                }
            },
        }
    }
    // Dropping `incoming_tx` ends the handler's receiver: the socket is closed.
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn open_pair() -> (WebSocketStream<tokio::io::DuplexStream>, EventSocket) {
        let (client, server) = tokio::io::duplex(64 * 1024);
        let server = WebSocketStream::from_raw_socket(server, Role::Server, None).await;
        let client = WebSocketStream::from_raw_socket(client, Role::Client, None).await;
        let (opened, socket) = mpsc::unbounded_channel();
        let on_open = Arc::new(move |socket: EventSocket| {
            let _ = opened.send(socket);
        });
        tokio::spawn(pump(server, on_open));
        let mut socket = socket;
        (client, socket.recv().await.unwrap())
    }

    #[tokio::test]
    async fn a_client_that_does_not_read_is_disconnected_before_the_memory_grows() {
        let (client, mut socket) = open_pair().await;
        let text = "x".repeat(1024 * 1024);
        let sent = (0..100).take_while(|_| socket.sender.send_text(text.clone())).count();
        assert_eq!(sent, 31);
        assert!(!socket.sender.is_open());
        let ended = tokio::time::timeout(Duration::from_secs(5), socket.incoming.recv()).await;
        assert_eq!(ended.unwrap(), None);
        drop(client);
    }

    #[tokio::test]
    async fn a_client_that_reads_gets_every_message() {
        let (mut client, socket) = open_pair().await;
        let text = "x".repeat(1024 * 1024);
        for _ in 0..80 {
            assert!(socket.sender.send_text(text.clone()));
            let message = client.next().await.unwrap().unwrap();
            assert_eq!(message.into_text().unwrap().len(), text.len());
        }
        assert!(socket.sender.is_open());
    }
}
