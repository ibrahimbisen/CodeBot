#![allow(dead_code)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use codebot_team::framing::{AuthTranscript, authentication_transcript};
use codebot_team::store::{MemoryIo, SharedTeamStore, TeamStore, generate_key_pair, sign_message};
use codebot_team_webrtc::bridge::Bridge;
use codebot_team_webrtc::bridge::fake::{FakeHost, FakePoster};
use codebot_team_webrtc::error::RtcResult;
use codebot_team_webrtc::hooks::{HostHooks, VerifiedTicket};
use codebot_team_webrtc::host_peer::{HostPeer, HostPeerConfig};
use codebot_team_webrtc::messages::{Binding, IcePolicy, IncomingConnection, Role};
use codebot_team_webrtc::page::PageMessage;
use futures_util::future::BoxFuture;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{broadcast, mpsc};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};

pub const PEER: &str = "peer-1";
pub const HOST: &str = "host-1";
pub const SESSION: &str = "session-1";
pub const WAIT: Duration = Duration::from_secs(10);
pub const QUIET: Duration = Duration::from_millis(200);

pub struct Hooks {
    ticket: VerifiedTicket,
    checks: Arc<AtomicUsize>,
    pub checks_at_once: Arc<AtomicUsize>,
    pub members: Mutex<Vec<Option<String>>>,
    pub paths: Mutex<Vec<bool>>,
    pub closed: Mutex<Vec<String>>,
}

impl HostHooks for Hooks {
    fn has_verify_client_ticket(&self) -> bool {
        true
    }

    fn verify_client_ticket(&self, _ticket: String) -> BoxFuture<'static, RtcResult<VerifiedTicket>> {
        let (claims, checks, most) = (self.ticket.clone(), self.checks.clone(), self.checks_at_once.clone());
        Box::pin(async move {
            most.fetch_max(checks.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(10)).await;
            checks.fetch_sub(1, Ordering::SeqCst);
            Ok(claims)
        })
    }

    fn close_session(&self, session_id: String) -> BoxFuture<'static, RtcResult<()>> {
        self.closed.lock().unwrap().push(session_id);
        Box::pin(async { Ok(()) })
    }

    fn path_changed(&self, _session_id: &str, lost: bool) {
        self.paths.lock().unwrap().push(lost);
    }

    fn peer_member_changed(&self, _peer_id: &str, membership_id: Option<&str>) {
        self.members.lock().unwrap().push(membership_id.map(str::to_string));
    }
}

pub struct Host {
    pub peer: HostPeer,
    pub hooks: Arc<Hooks>,
    pub requests: Arc<Mutex<Vec<String>>>,
    pub events: broadcast::Sender<String>,
    pub commands: mpsc::UnboundedReceiver<PageMessage>,
    pub poster: FakePoster,
    connection: IncomingConnection,
    client_public: String,
    client_private: String,
    sign_ins: u32,
}

impl Host {
    pub async fn open(name: &str) -> Self {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let mut store = TeamStore::new(MemoryIo::new(), move || now.as_millis() as i64);
        store.initialize().unwrap();
        store.configure("Loopback Server", "Owner.One", "a long enough password").unwrap();
        let member = store.owner_member_id().unwrap();
        let (client_public, client_private) = generate_key_pair().unwrap();
        let expires = now.as_secs() as i64 + 3_600;
        let hooks = Arc::new(Hooks {
            ticket: VerifiedTicket {
                session_id: SESSION.into(),
                host_id: HOST.into(),
                user_id: "user-1".into(),
                membership_id: member.clone(),
                role: Role::Member,
                session_expires_at: expires as f64,
                client_public_key: client_public.clone(),
            },
            checks: Arc::default(),
            checks_at_once: Arc::default(),
            members: Mutex::default(),
            paths: Mutex::default(),
            closed: Mutex::default(),
        });
        let requests = Arc::default();
        let (events, _) = broadcast::channel(64);
        let port = team_api(Arc::clone(&requests), events.clone()).await;
        let (bridge, commands, poster) = open_bridge().await;
        let config = HostPeerConfig {
            bridge,
            store: SharedTeamStore::new(store),
            app_version: "9.9.9".into(),
            transfer_directory: test_data(name),
            hooks: hooks.clone(),
        };
        let connection = IncomingConnection {
            host_id: HOST.into(),
            connection_id: "connection-1".into(),
            session_id: SESSION.into(),
            user_id: "user-1".into(),
            membership_id: member,
            role: Role::Member,
            session_expires_at: expires,
        };
        let peer = HostPeer::new(Arc::new(config), PEER, HOST, port);
        Self { peer, hooks, requests, events, commands, poster, connection, client_public, client_private, sign_ins: 0 }
    }

    pub async fn announce(&self) {
        self.peer.incoming(self.connection.clone()).await;
    }

    pub fn connect(&self, name: &str) -> Binding {
        let binding =
            Binding { local_fingerprint: format!("host-{name}"), remote_fingerprint: format!("client-{name}") };
        self.post(json!({
            "type": "peer-connected",
            "peerId": PEER,
            "localFingerprint": binding.local_fingerprint,
            "remoteFingerprint": binding.remote_fingerprint,
        }));
        binding
    }

    pub fn post(&self, message: Value) {
        self.poster.post(message, None);
    }

    pub fn data(&self, channel: &str, data: impl ToString) {
        self.post(json!({ "type": "data", "peerId": PEER, "channel": channel, "data": data.to_string() }));
    }

    pub fn auth_init(&mut self, binding: &Binding) -> Value {
        self.sign_ins += 1;
        let nonce = format!("client-nonce-{:010}", self.sign_ins);
        let transcript = authentication_transcript(&AuthTranscript {
            host_id: HOST,
            session_id: SESSION,
            ticket: "ticket-1",
            client_public_key: &self.client_public,
            client_nonce: &nonce,
            host_nonce: None,
            client_fingerprint: &binding.remote_fingerprint,
            host_fingerprint: &binding.local_fingerprint,
        });
        let signature = sign_message(&self.client_private, &transcript).unwrap();
        json!({
            "version": 2,
            "type": "auth-init",
            "ticket": "ticket-1",
            "clientPublicKey": self.client_public,
            "clientNonce": nonce,
            "signature": signature,
        })
    }

    pub async fn sign_in(&mut self, name: &str) {
        let binding = self.connect(name);
        self.sign_in_on(&binding).await;
    }

    pub async fn sign_in_on(&mut self, binding: &Binding) {
        let init = self.auth_init(binding);
        self.data("rpc", init);
        let (_, ready) = self.next_send().await;
        self.data("rpc", auth_complete(&ready));
        let (_, confirmed) = self.next_send().await;
        assert_eq!(confirmed["type"], "auth-confirmed");
    }

    pub async fn next_command(&mut self) -> PageMessage {
        self.next_command_in(WAIT).await
    }

    pub async fn next_command_in(&mut self, wait: Duration) -> PageMessage {
        tokio::time::timeout(wait, self.commands.recv()).await.expect("no command came").unwrap()
    }

    pub async fn next_send(&mut self) -> (String, Value) {
        let command = self.next_command().await;
        assert_eq!(command.fields["type"], "send", "{:?}", command.fields);
        let data = command.fields["data"].as_str().unwrap();
        (command.fields["channel"].as_str().unwrap().to_string(), serde_json::from_str(data).unwrap())
    }

    pub async fn no_command(&mut self) {
        let command = tokio::time::timeout(QUIET, self.commands.recv()).await;
        assert!(command.is_err(), "{:?}", command.map(|command| command.map(|command| command.fields)));
    }

    pub fn member(&self) -> Option<String> {
        self.hooks.members.lock().unwrap().last().cloned().flatten()
    }

    pub fn session_member(&self) -> Option<String> {
        Some(self.connection.membership_id.clone())
    }
}

pub fn auth_complete(ready: &Value) -> Value {
    assert_eq!(ready["type"], "auth-ready");
    json!({ "version": 2, "type": "auth-complete", "clientNonce": ready["clientNonce"], "hostNonce": ready["hostNonce"] })
}

pub fn request(id: &str, path: &str) -> Value {
    json!({
        "version": 2,
        "type": "request",
        "requestId": id,
        "operation": "http.request",
        "payload": { "method": "GET", "path": path, "body": null, "capabilities": ["opencode"] },
    })
}

pub fn event_ack() -> Value {
    json!({ "version": 2, "type": "event-ack", "throughSequence": 0 })
}

pub fn file_open(id: &str, size: u64) -> Value {
    json!({
        "version": 2,
        "type": "file-open",
        "transferId": id,
        "name": "notes.txt",
        "size": size,
        "mimeType": "text/plain",
        "sha256": "0".repeat(64),
    })
}

pub fn unsigned_data() -> [(&'static str, Value); 5] {
    [
        ("rpc", request("request-unsigned", "/v1/unsigned")),
        ("events", event_ack()),
        ("files", file_open("6f1f2c1e-3b0a-4c39-9d0f-5a4c5b2f7a10", 5)),
        (
            "desktop",
            json!({ "version": 1, "type": "open", "streamId": "stream-1", "path": "/v1/remote-screen/stream" }),
        ),
        ("input", json!({ "version": 1, "type": "text", "streamId": "stream-1", "data": "{}" })),
    ]
}

pub async fn until(what: &str, ready: impl Fn() -> bool) {
    let end = tokio::time::Instant::now() + WAIT;
    while !ready() {
        assert!(tokio::time::Instant::now() < end, "{what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn test_data(name: &str) -> PathBuf {
    let root = std::env::var("OBC")
        .map_or_else(|_| PathBuf::from(env!("CARGO_TARGET_TMPDIR")), |obc| PathBuf::from(obc).join("data"));
    root.join("team-rtc").join(name)
}

pub async fn open_bridge() -> (Bridge, mpsc::UnboundedReceiver<PageMessage>, FakePoster) {
    let (host, mut pages) = FakeHost::new(true);
    let bridge = Bridge::new(host, IcePolicy::All);
    let starter = tokio::spawn({
        let bridge = bridge.clone();
        async move { bridge.start().await }
    });
    let mut page = pages.recv().await.unwrap();
    page.ready();
    starter.await.unwrap().unwrap();
    let poster = page.poster();
    let (commands, receiver) = mpsc::unbounded_channel();
    tokio::spawn(async move { while commands.send(page.complete_next().await).is_ok() {} });
    (bridge, receiver, poster)
}

async fn team_api(requests: Arc<Mutex<Vec<String>>>, events: broadcast::Sender<String>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(answer(stream, Arc::clone(&requests), events.clone()));
        }
    });
    port
}

async fn answer(mut stream: TcpStream, requests: Arc<Mutex<Vec<String>>>, events: broadcast::Sender<String>) {
    let mut head = vec![0u8; 8192];
    let read = stream.peek(&mut head).await.unwrap();
    if String::from_utf8_lossy(&head[..read]).starts_with("GET /v1/events ") {
        return stream_events(stream, events.subscribe()).await;
    }
    let mut buffer = Vec::new();
    while !buffer.windows(4).any(|window| window == b"\r\n\r\n") {
        let read = stream.read(&mut head).await.unwrap();
        if read == 0 {
            return;
        }
        buffer.extend_from_slice(&head[..read]);
    }
    let text = String::from_utf8_lossy(&buffer).to_string();
    let path = text.split(' ').nth(1).unwrap_or_default().to_string();
    requests.lock().unwrap().push(path.clone());
    let file = path.strip_prefix("/v1/file?size=").and_then(|size| size.parse::<usize>().ok());
    let (status, kind, body) = match file {
        Some(size) => {
            ("200 OK", "text/plain\r\nContent-Disposition: attachment; filename=\"notes.txt\"", vec![b'x'; size])
        }
        None => ("404 Not Found", "application/json", br#"{"error":"Nope","code":"not_found"}"#.to_vec()),
    };
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes()).await;
    let _ = stream.write_all(&body).await;
}

async fn stream_events(stream: TcpStream, mut events: broadcast::Receiver<String>) {
    let callback = |_: &Request, mut response: Response| {
        response.headers_mut().insert("sec-websocket-protocol", "codebot-team-v1".parse().unwrap());
        Ok(response)
    };
    let mut socket = tokio_tungstenite::accept_hdr_async(stream, callback).await.unwrap();
    let Some(Ok(Message::Text(_))) = socket.next().await else { return };
    let _ = socket.send(Message::text(r#"{"type":"vault-changed"}"#)).await;
    loop {
        tokio::select! {
            message = socket.next() => if !matches!(message, Some(Ok(_))) { return },
            event = events.recv() => match event {
                Ok(event) => {
                    let _ = socket.send(Message::text(event)).await;
                }
                Err(_) => return,
            },
        }
    }
}
