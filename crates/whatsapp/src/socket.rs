//! One connection to the WhatsApp chat server: the websocket, the Noise handshake, the encrypted frames,
//! queries by id and the keep-alive (`Socket/socket.ts` of Baileys, the transport part).
//!
//! Tasks (pattern D7): `connect` does the handshake and gives back a [`SocketDriver`]. Its `run(cancel)` is the
//! one future that runs the reader, the writer and the keep-alive loop; the caller owns it (no task is spawned
//! here). The loops stop on the socket's own cancellation token (`close`), and `cancel` closes the socket.
//! Nodes that answer a pending query go to the query; every other node goes, in order, to the node channel the
//! caller reads. That channel is unbounded on purpose: the caller's handler may wait for a query answer, and
//! the reader must never block behind it.
use crate::binary::jid::S_WHATSAPP_NET;
use crate::binary::{decode_node, encode_node, node_error, Node};
use crate::creds::Creds;
use crate::crypto::{generate_key_pair, random_bytes};
use crate::noise::{FrameDecoder, FrameEncoder, NoiseError, NoiseHandshake, NOISE_WA_HEADER, WA_CERT_PUBLIC_KEY};
use crate::payload::{login_payload, registration_payload, PayloadConfig};
use crate::proto;
use async_trait::async_trait;
use futures_util::stream::FuturesUnordered;
use futures_util::{Sink, SinkExt, Stream, StreamExt};
use prost::Message;
use std::collections::HashMap;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

/// `DisconnectReason` of Baileys.
pub mod reason {
    pub const CONNECTION_CLOSED: u16 = 428;
    pub const CONNECTION_LOST: u16 = 408;
    pub const CONNECTION_REPLACED: u16 = 440;
    pub const TIMED_OUT: u16 = 408;
    pub const LOGGED_OUT: u16 = 401;
    pub const BAD_SESSION: u16 = 500;
    pub const RESTART_REQUIRED: u16 = 515;
    pub const MULTIDEVICE_MISMATCH: u16 = 411;
    pub const FORBIDDEN: u16 = 403;
    pub const CLIENT_TOO_OLD: u16 = 405;
    pub const UNAVAILABLE_SERVICE: u16 = 503;
}

/// Why a connection ended (the Boom error of Baileys: a status code and a message).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloseReason {
    pub code: u16,
    pub message: String,
}

impl CloseReason {
    pub fn new(code: u16, message: impl Into<String>) -> Self {
        CloseReason {
            code,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for CloseReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({})", self.message, self.code)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SocketError {
    #[error("connection closed: {0}")]
    Closed(CloseReason),
    #[error("timed out")]
    Timeout,
    /// An `<error>` child in a query answer (`assertNodeErrorFree`).
    #[error("server error {code:?}: {text}")]
    Server { code: Option<u16>, text: String },
    #[error("{0}")]
    Protocol(String),
}

pub type FrameSink = Pin<Box<dyn Sink<Vec<u8>, Error = io::Error> + Send>>;
pub type FrameStream = Pin<Box<dyn Stream<Item = io::Result<Vec<u8>>> + Send>>;

/// Opens the websocket (binary messages in and out). The app dials `wss://web.whatsapp.com/ws/chat`;
/// tests dial a local mock server.
#[async_trait]
pub trait Dialer: Send + Sync {
    async fn dial(&self) -> io::Result<(FrameSink, FrameStream)>;
}

#[derive(Debug, Clone)]
pub struct SocketConfig {
    pub payload: PayloadConfig,
    pub keep_alive: Duration,
    pub connect_timeout: Duration,
    pub query_timeout: Duration,
    /// The root key of the server certificate chain (WhatsApp's; a test key with a mock server).
    pub cert_root: [u8; 32],
}

impl SocketConfig {
    pub fn new(payload: PayloadConfig) -> Self {
        SocketConfig {
            payload,
            keep_alive: Duration::from_secs(25),
            connect_timeout: Duration::from_secs(60),
            query_timeout: Duration::from_secs(60),
            cert_root: WA_CERT_PUBLIC_KEY,
        }
    }
}

struct Outgoing {
    bytes: Vec<u8>,
    done: Option<oneshot::Sender<Result<(), SocketError>>>,
}

struct Inner {
    out: mpsc::Sender<Outgoing>,
    pending: Mutex<HashMap<String, oneshot::Sender<Node>>>,
    tag_prefix: String,
    epoch: AtomicU64,
    cancel: CancellationToken,
    reason: Mutex<Option<CloseReason>>,
    last_recv: Mutex<Instant>,
    query_timeout: Duration,
}

/// A handle on an open connection. Cheap to clone.
#[derive(Clone)]
pub struct Socket {
    inner: Arc<Inner>,
}

/// What `connect` gives: the socket, the nodes nobody waited for (in arrival order), and the driver that
/// must run for the socket to work.
pub struct Connected {
    pub socket: Socket,
    pub nodes: mpsc::UnboundedReceiver<Node>,
    pub driver: SocketDriver,
}

/// The reader, writer and keep-alive loops of one connection (pattern D7: the owner runs [`SocketDriver::run`]).
pub struct SocketDriver {
    socket: Socket,
    sink: FrameSink,
    stream: FrameStream,
    encoder: FrameEncoder,
    decoder: FrameDecoder,
    writer: crate::noise::TransportWriter,
    reader: crate::noise::TransportReader,
    out: mpsc::Receiver<Outgoing>,
    nodes: mpsc::UnboundedSender<Node>,
    keep_alive: Duration,
}

/// How long the loops may take to end (and the writer to close the websocket) after a cancel.
const DRAIN_GRACE: Duration = Duration::from_secs(2);

impl SocketDriver {
    /// Runs the connection until it closes. A cancel of `cancel` closes it (code 428), then the loops get a short
    /// time to end.
    pub async fn run(self, cancel: CancellationToken) {
        let SocketDriver { socket, sink, stream, encoder, decoder, writer, reader, out, nodes, keep_alive } = self;
        let loops = async {
            tokio::join!(
                write_loop(socket.clone(), sink, encoder, writer, out),
                read_loop(socket.clone(), stream, decoder, reader, nodes),
                keep_alive_loop(socket.clone(), keep_alive),
            )
        };
        tokio::pin!(loops);
        tokio::select! {
            _ = &mut loops => return,
            _ = cancel.cancelled() => {
                socket.close(CloseReason::new(reason::CONNECTION_CLOSED, "Connection Terminated"));
            }
        }
        let _ = tokio::time::timeout(DRAIN_GRACE, loops).await;
    }
}

/// `generateMdTagPrefix`.
fn tag_prefix() -> String {
    let bytes = random_bytes::<4>();
    format!(
        "{}.{}-",
        u16::from_be_bytes([bytes[0], bytes[1]]),
        u16::from_be_bytes([bytes[2], bytes[3]])
    )
}

fn noise_error(error: NoiseError) -> SocketError {
    SocketError::Closed(CloseReason::new(reason::BAD_SESSION, error.to_string()))
}

async fn next_frame(
    stream: &mut FrameStream,
    decoder: &mut FrameDecoder,
) -> Result<Vec<u8>, SocketError> {
    loop {
        if let Some(frame) = decoder.next_frame() {
            return Ok(frame);
        }
        match stream.next().await {
            Some(Ok(bytes)) => decoder.push(&bytes),
            Some(Err(error)) => {
                return Err(SocketError::Closed(CloseReason::new(
                    reason::CONNECTION_CLOSED,
                    error.to_string(),
                )));
            }
            None => {
                return Err(SocketError::Closed(CloseReason::new(
                    reason::CONNECTION_CLOSED,
                    "Connection Terminated",
                )));
            }
        }
    }
}

/// Opens a connection and does the handshake: login when the credentials have `me`, registration
/// (pairing) otherwise (`validateConnection`).
pub async fn connect(dialer: &dyn Dialer, creds: &Creds, config: &SocketConfig) -> Result<Connected, SocketError> {
    let work = async {
        let (mut sink, mut stream) = dialer.dial().await.map_err(|e| {
            SocketError::Closed(CloseReason::new(reason::CONNECTION_CLOSED, e.to_string()))
        })?;
        let ephemeral = generate_key_pair();
        let ephemeral_public = ephemeral.public;
        let mut noise = NoiseHandshake::new(ephemeral, &NOISE_WA_HEADER, config.cert_root);
        let mut encoder = FrameEncoder::new(creds.routing_info.as_deref());
        let mut decoder = FrameDecoder::default();
        let hello = proto::HandshakeMessage {
            client_hello: Some(proto::handshake_message::ClientHello {
                ephemeral: Some(ephemeral_public.to_vec()),
                ..Default::default()
            }),
            ..Default::default()
        };
        send_raw(&mut sink, encoder.encode(&hello.encode_to_vec())).await?;
        let answer = next_frame(&mut stream, &mut decoder).await?;
        let handshake = proto::HandshakeMessage::decode(answer.as_slice())
            .map_err(|e| SocketError::Protocol(format!("bad handshake: {e}")))?;
        let server_hello = handshake
            .server_hello
            .ok_or_else(|| SocketError::Protocol("no server hello".into()))?;
        let key_enc = noise
            .process_server_hello(&server_hello, &creds.noise_key)
            .map_err(noise_error)?;
        let payload = match &creds.me {
            Some(me) => login_payload(&me.id, &config.payload),
            None => registration_payload(creds, &config.payload),
        };
        let payload_enc = noise.encrypt(&payload.encode_to_vec()).map_err(noise_error)?;
        let finish = proto::HandshakeMessage {
            client_finish: Some(proto::handshake_message::ClientFinish {
                r#static: Some(key_enc),
                payload: Some(payload_enc),
                ..Default::default()
            }),
            ..Default::default()
        };
        send_raw(&mut sink, encoder.encode(&finish.encode_to_vec())).await?;
        let (writer, reader) = noise.finish();
        Ok::<_, SocketError>((sink, stream, encoder, decoder, writer, reader))
    };
    let (sink, stream, encoder, decoder, writer, reader) = tokio::time::timeout(config.connect_timeout, work)
        .await
        .map_err(|_| SocketError::Closed(CloseReason::new(reason::TIMED_OUT, "Timed Out")))??;

    let (out_tx, out_rx) = mpsc::channel::<Outgoing>(64);
    let (node_tx, node_rx) = mpsc::unbounded_channel();
    let inner = Arc::new(Inner {
        out: out_tx,
        pending: Mutex::new(HashMap::new()),
        tag_prefix: tag_prefix(),
        epoch: AtomicU64::new(1),
        cancel: CancellationToken::new(),
        reason: Mutex::new(None),
        last_recv: Mutex::new(Instant::now()),
        query_timeout: config.query_timeout,
    });
    let socket = Socket { inner };
    let driver = SocketDriver {
        socket: socket.clone(),
        sink,
        stream,
        encoder,
        decoder,
        writer,
        reader,
        out: out_rx,
        nodes: node_tx,
        keep_alive: config.keep_alive,
    };
    Ok(Connected {
        socket,
        nodes: node_rx,
        driver,
    })
}

async fn send_raw(sink: &mut FrameSink, bytes: Vec<u8>) -> Result<(), SocketError> {
    sink.send(bytes)
        .await
        .map_err(|e| SocketError::Closed(CloseReason::new(reason::CONNECTION_CLOSED, e.to_string())))
}

async fn write_loop(
    socket: Socket,
    mut sink: FrameSink,
    mut encoder: FrameEncoder,
    mut writer: crate::noise::TransportWriter,
    mut out: mpsc::Receiver<Outgoing>,
) {
    let cancel = socket.inner.cancel.clone();
    loop {
        let next = tokio::select! {
            _ = cancel.cancelled() => break,
            next = out.recv() => next,
        };
        let Some(Outgoing { bytes, done }) = next else { break };
        let result = match writer.encrypt(&bytes) {
            Ok(encrypted) => send_raw(&mut sink, encoder.encode(&encrypted)).await,
            Err(error) => Err(noise_error(error)),
        };
        let failed = result.as_ref().err().cloned();
        if let Some(done) = done {
            let _ = done.send(result);
        }
        if let Some(error) = failed {
            socket.close(match error {
                SocketError::Closed(reason) => reason,
                other => CloseReason::new(reason::CONNECTION_CLOSED, other.to_string()),
            });
            break;
        }
    }
    let _ = sink.close().await;
    // Everything still queued fails: the connection is gone.
    out.close();
    while let Ok(Outgoing { done, .. }) = out.try_recv() {
        if let Some(done) = done {
            let _ = done.send(Err(SocketError::Closed(socket.close_reason())));
        }
    }
}

async fn read_loop(
    socket: Socket,
    mut stream: FrameStream,
    mut decoder: FrameDecoder,
    mut reader: crate::noise::TransportReader,
    nodes: mpsc::UnboundedSender<Node>,
) {
    let cancel = socket.inner.cancel.clone();
    loop {
        let frame = tokio::select! {
            _ = cancel.cancelled() => break,
            frame = next_frame(&mut stream, &mut decoder) => frame,
        };
        let frame = match frame {
            Ok(frame) => frame,
            Err(SocketError::Closed(reason)) => {
                socket.close(reason);
                break;
            }
            Err(other) => {
                socket.close(CloseReason::new(reason::CONNECTION_CLOSED, other.to_string()));
                break;
            }
        };
        *socket.inner.last_recv.lock().unwrap_or_else(|p| p.into_inner()) = Instant::now();
        let plain = match reader.decrypt(&frame) {
            Ok(plain) => plain,
            Err(error) => {
                socket.close(CloseReason::new(reason::BAD_SESSION, error.to_string()));
                break;
            }
        };
        let node = match decode_node(&plain) {
            Ok(node) => node,
            Err(error) => {
                tracing::warn!("WhatsApp: a frame did not decode: {error}");
                continue;
            }
        };
        if node.tag == "xmlstreamend" {
            socket.close(CloseReason::new(reason::CONNECTION_CLOSED, "Connection Terminated by Server"));
            break;
        }
        let waiter = node
            .get_attr("id")
            .and_then(|id| socket.inner.pending.lock().unwrap_or_else(|p| p.into_inner()).remove(id));
        match waiter {
            Some(waiter) => {
                let _ = waiter.send(node);
            }
            None => {
                if nodes.send(node).is_err() {
                    break;
                }
            }
        }
    }
    // Pending queries end with the close reason.
    socket.inner.pending.lock().unwrap_or_else(|p| p.into_inner()).clear();
}

async fn keep_alive_loop(socket: Socket, interval: Duration) {
    let cancel = socket.inner.cancel.clone();
    let mut ticker = tokio::time::interval_at(Instant::now() + interval, interval);
    // The pings in flight, polled here (no task each): they end with an answer, a timeout or the close.
    let mut pings = FuturesUnordered::new();
    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = ticker.tick() => {}
            Some(result) = pings.next(), if !pings.is_empty() => {
                if let Err(error) = result {
                    tracing::debug!("WhatsApp: keep-alive failed: {error}");
                }
                continue;
            }
        }
        let last = *socket.inner.last_recv.lock().unwrap_or_else(|p| p.into_inner());
        if last.elapsed() > interval + Duration::from_secs(5) {
            socket.close(CloseReason::new(reason::CONNECTION_LOST, "Connection was lost"));
            break;
        }
        let ping = Node::new("iq")
            .attr("id", socket.message_tag())
            .attr("to", S_WHATSAPP_NET)
            .attr("type", "get")
            .attr("xmlns", "w:p")
            .children(vec![Node::new("ping")]);
        let socket = socket.clone();
        pings.push(async move { socket.query(ping).await });
    }
}

impl Socket {
    /// `generateMessageTag`.
    pub fn message_tag(&self) -> String {
        format!(
            "{}{}",
            self.inner.tag_prefix,
            self.inner.epoch.fetch_add(1, Ordering::Relaxed)
        )
    }

    pub fn is_closed(&self) -> bool {
        self.inner.cancel.is_cancelled()
    }

    /// The reason the connection closed (or a generic one while it is open).
    pub fn close_reason(&self) -> CloseReason {
        self.inner
            .reason
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
            .unwrap_or_else(|| CloseReason::new(reason::CONNECTION_CLOSED, "Connection Closed"))
    }

    /// Ends the connection. The first reason given is the one kept (`end` of Baileys).
    pub fn close(&self, why: CloseReason) {
        {
            let mut slot = self.inner.reason.lock().unwrap_or_else(|p| p.into_inner());
            if slot.is_some() {
                return;
            }
            *slot = Some(why);
        }
        self.inner.cancel.cancel();
    }

    /// Resolves when the connection has closed, with the reason.
    pub async fn closed(&self) -> CloseReason {
        self.inner.cancel.cancelled().await;
        self.close_reason()
    }

    /// When a frame last arrived.
    pub fn last_received(&self) -> Instant {
        *self.inner.last_recv.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// `sendNode`: resolves once the frame is written.
    pub async fn send_node(&self, node: &Node) -> Result<(), SocketError> {
        if self.is_closed() {
            return Err(SocketError::Closed(self.close_reason()));
        }
        let bytes = encode_node(node).map_err(|e| SocketError::Protocol(e.to_string()))?;
        let (done_tx, done_rx) = oneshot::channel();
        self.inner
            .out
            .send(Outgoing {
                bytes,
                done: Some(done_tx),
            })
            .await
            .map_err(|_| SocketError::Closed(self.close_reason()))?;
        done_rx
            .await
            .map_err(|_| SocketError::Closed(self.close_reason()))?
    }

    /// `query` with the default timeout.
    pub async fn query(&self, node: Node) -> Result<Node, SocketError> {
        self.query_with_timeout(node, self.inner.query_timeout).await
    }

    /// `query`: sends the node (an id is added when it has none) and waits for the node with the same id.
    /// An answer with an `<error>` child is an error (`assertNodeErrorFree`).
    pub async fn query_with_timeout(&self, mut node: Node, timeout: Duration) -> Result<Node, SocketError> {
        let id = match node.get_attr("id") {
            Some(id) => id.to_string(),
            None => {
                let id = self.message_tag();
                node.attrs.insert("id".into(), id.clone());
                id
            }
        };
        let (tx, rx) = oneshot::channel();
        self.inner
            .pending
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(id.clone(), tx);
        let forget = |inner: &Inner| {
            inner.pending.lock().unwrap_or_else(|p| p.into_inner()).remove(&id);
        };
        if let Err(error) = self.send_node(&node).await {
            forget(&self.inner);
            return Err(error);
        }
        let cancel = self.inner.cancel.clone();
        let answer = tokio::select! {
            answer = tokio::time::timeout(timeout, rx) => answer,
            _ = cancel.cancelled() => {
                forget(&self.inner);
                return Err(SocketError::Closed(self.close_reason()));
            }
        };
        match answer {
            Ok(Ok(node)) => {
                if let Some((code, text)) = node_error(&node) {
                    return Err(SocketError::Server { code, text });
                }
                Ok(node)
            }
            Ok(Err(_)) => Err(SocketError::Closed(self.close_reason())),
            Err(_) => {
                forget(&self.inner);
                Err(SocketError::Timeout)
            }
        }
    }
}

/// `getErrorCodeFromStreamError`.
pub fn stream_error_reason(node: &Node) -> CloseReason {
    let reason_node = node.all_children().first();
    let mut reason_text = reason_node.map(|n| n.tag.clone()).unwrap_or_else(|| "unknown".into());
    let code = node
        .get_attr("code")
        .and_then(|c| c.parse::<u16>().ok())
        .or_else(|| (reason_text == "conflict").then_some(reason::CONNECTION_REPLACED))
        .unwrap_or(reason::BAD_SESSION);
    if code == reason::RESTART_REQUIRED {
        reason_text = "restart required".into();
    }
    CloseReason::new(code, format!("Stream Errored ({reason_text})"))
}
