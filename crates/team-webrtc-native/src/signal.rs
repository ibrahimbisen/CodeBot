use std::sync::Arc;
use std::time::Duration;

use codebot_team_webrtc::messages::IceServer;
use futures_util::{SinkExt, StreamExt};
use rustls_platform_verifier::BuilderVerifierExt;
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

pub const PROTOCOL_VERSION: u64 = 1;
pub const ABNORMAL_CLOSE: u16 = 1006;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug)]
pub enum SocketEvent {
    Open,
    Text(String),
    Closed(u16),
}

pub enum SocketCommand {
    Send(String),
    Close,
}

pub struct Socket {
    commands: mpsc::UnboundedSender<SocketCommand>,
}

impl Socket {
    pub fn send(&self, text: String) -> bool {
        self.commands.send(SocketCommand::Send(text)).is_ok()
    }

    pub fn close(&self) {
        let _ = self.commands.send(SocketCommand::Close);
    }

    pub fn open(url: String, events: impl Fn(SocketEvent) + Send + 'static) -> Self {
        let (commands, receiver) = mpsc::unbounded_channel();
        tokio::spawn(run(url, receiver, events));
        Self { commands }
    }
}

trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

#[allow(deprecated)]
async fn connect(url: &str) -> Result<WebSocketStream<Box<dyn Stream>>, String> {
    let address = url::Url::parse(url).map_err(|_| "The Signal address is not valid.")?;
    let host = address.host_str().ok_or("The Signal address has no host.")?.trim_matches(['[', ']']).to_string();
    let port = address.port_or_known_default().ok_or("The Signal address has no port.")?;
    let tcp = TcpStream::connect((host.as_str(), port)).await.map_err(|error| error.to_string())?;
    let stream: Box<dyn Stream> = if address.scheme() == "wss" {
        let config = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .and_then(BuilderVerifierExt::with_platform_verifier)
            .map_err(|error| error.to_string())?
            .with_no_client_auth();
        let name = rustls::pki_types::ServerName::try_from(host).map_err(|error| error.to_string())?;
        let tls = tokio_rustls::TlsConnector::from(Arc::new(config))
            .connect(name, tcp)
            .await
            .map_err(|error| error.to_string())?;
        Box::new(tls)
    } else {
        Box::new(tcp)
    };
    let (socket, _) = tokio_tungstenite::client_async(url, stream).await.map_err(|error| error.to_string())?;
    Ok(socket)
}

async fn run(url: String, mut commands: mpsc::UnboundedReceiver<SocketCommand>, events: impl Fn(SocketEvent)) {
    let connected = tokio::select! {
        connected = tokio::time::timeout(CONNECT_TIMEOUT, connect(&url)) => connected,
        _ = async { while let Some(SocketCommand::Send(_)) = commands.recv().await {} } => return,
    };
    let mut socket = match connected {
        Ok(Ok(socket)) => socket,
        Ok(Err(error)) => {
            tracing::warn!(target: "team-webrtc-host", "The Signal connection did not open: {error}");
            return events(SocketEvent::Closed(ABNORMAL_CLOSE));
        }
        Err(_) => return events(SocketEvent::Closed(ABNORMAL_CLOSE)),
    };
    events(SocketEvent::Open);
    loop {
        tokio::select! {
            command = commands.recv() => match command {
                Some(SocketCommand::Send(text)) => {
                    if socket.send(Message::text(text)).await.is_err() {
                        break;
                    }
                }
                Some(SocketCommand::Close) | None => {
                    let frame = CloseFrame { code: CloseCode::Normal, reason: "Peer stopped".into() };
                    let _ = tokio::time::timeout(Duration::from_secs(5), socket.close(Some(frame))).await;
                    return;
                }
            },
            message = socket.next() => match message {
                Some(Ok(Message::Text(text))) => events(SocketEvent::Text(text.to_string())),
                Some(Ok(Message::Close(frame))) => {
                    let _ = socket.flush().await;
                    return events(SocketEvent::Closed(frame.map_or(1005, |frame| frame.code.into())));
                }
                Some(Ok(_)) => {}
                Some(Err(_)) | None => break,
            },
        }
    }
    events(SocketEvent::Closed(ABNORMAL_CLOSE));
}

pub struct PeerReady {
    pub connection_id: String,
    pub session_id: String,
    pub user_id: String,
    pub membership_id: String,
    pub role: String,
    pub session_expires_at: i64,
    pub resumed: bool,
}

pub enum ServerMessage {
    AccountProfileChanged,
    AccountServersChanged,
    Ready { connection_id: Option<String>, resume_token: String, ice_servers: Vec<IceServer> },
    HostWaiting { resume_token: String },
    PeerReady(PeerReady),
    Error { code: String, message: String },
    Description { offer: bool, connection_id: String, channel: String, sdp: String },
    Candidate { connection_id: String, channel: String, candidate: String, sdp_mid: Option<String>, line: Option<u16> },
    IceRestart { connection_id: String, channel: String },
    Disconnect { connection_id: String },
    Ignored,
}

pub fn error_code(text: &str) -> Option<String> {
    match decode(text) {
        Ok(ServerMessage::Error { code, .. }) => Some(code),
        _ => None,
    }
}

pub fn decode(text: &str) -> Result<ServerMessage, ()> {
    let value: Value = serde_json::from_str(text).map_err(|_| ())?;
    if value.get("version").and_then(Value::as_u64) != Some(PROTOCOL_VERSION) {
        return Err(());
    }
    let identifier = |key: &str| value.get(key).and_then(Value::as_str).filter(|text| !text.is_empty()).map(str::to_string).ok_or(());
    let optional = |key: &str| match value.get(key) {
        Some(Value::Null) => Ok(None),
        _ => identifier(key).map(Some),
    };
    let channel = || identifier("channel").and_then(|channel| {
        if channel == "team" || channel == "remote-desktop" { Ok(channel) } else { Err(()) }
    });
    Ok(match value.get("type").and_then(Value::as_str).ok_or(())? {
        "account-profile-changed" => ServerMessage::AccountProfileChanged,
        "account-servers-changed" => ServerMessage::AccountServersChanged,
        "ready" => ServerMessage::Ready {
            connection_id: optional("connectionId")?,
            resume_token: identifier("resumeToken")?,
            ice_servers: value
                .get("iceServers")
                .and_then(Value::as_array)
                .ok_or(())?
                .iter()
                .map(|server| IceServer::decode(server).ok_or(()))
                .collect::<Result<_, _>>()?,
        },
        "host-waiting" => ServerMessage::HostWaiting { resume_token: identifier("resumeToken")? },
        "peer-ready" => {
            let role = identifier("role")?;
            if !["owner", "admin", "member"].contains(&role.as_str()) {
                return Err(());
            }
            ServerMessage::PeerReady(PeerReady {
                connection_id: identifier("connectionId")?,
                session_id: identifier("sessionId")?,
                user_id: identifier("userId")?,
                membership_id: identifier("membershipId")?,
                role,
                session_expires_at: value.get("sessionExpiresAt").and_then(Value::as_i64).filter(|at| *at > 0).ok_or(())?,
                resumed: value.get("resumed").and_then(Value::as_bool).ok_or(())?,
            })
        }
        "error" => ServerMessage::Error {
            code: identifier("code")?,
            message: value.get("message").and_then(Value::as_str).ok_or(())?.to_string(),
        },
        kind @ ("offer" | "answer") => ServerMessage::Description {
            offer: kind == "offer",
            connection_id: identifier("connectionId")?,
            channel: channel()?,
            sdp: identifier("sdp")?,
        },
        "ice-candidate" => ServerMessage::Candidate {
            connection_id: identifier("connectionId")?,
            channel: channel()?,
            candidate: identifier("candidate")?,
            sdp_mid: optional("sdpMid")?,
            line: match value.get("sdpMLineIndex") {
                Some(Value::Null) => None,
                line => Some(line.and_then(Value::as_u64).and_then(|line| u16::try_from(line).ok()).ok_or(())?),
            },
        },
        "ice-restart" => ServerMessage::IceRestart { connection_id: identifier("connectionId")?, channel: channel()? },
        "disconnect" => ServerMessage::Disconnect { connection_id: identifier("connectionId")? },
        _ => ServerMessage::Ignored,
    })
}
