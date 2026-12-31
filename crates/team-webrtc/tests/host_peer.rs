//! The host peer on loopback: a fake bridge page, a fake local Team API (HTTP and the `/v1/events` WebSocket) on
//! 127.0.0.1, and a team store in memory. No network leaves the machine.
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use codebot_team::framing::{AuthTranscript, authentication_transcript};
use codebot_team::store::{MemoryIo, SharedTeamStore, TeamStore, generate_key_pair, sign_message};
use codebot_team_webrtc::bridge::Bridge;
use codebot_team_webrtc::bridge::fake::{FakeHost, FakePoster};
use codebot_team_webrtc::error::RtcResult;
use codebot_team_webrtc::hooks::{HostHooks, VerifiedTicket};
use codebot_team_webrtc::host_peer::{HostPeer, HostPeerConfig};
use codebot_team_webrtc::messages::{IcePolicy, IncomingConnection, Role};
use codebot_team_webrtc::page::PageMessage;
use futures_util::future::BoxFuture;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};

const NOW_MS: i64 = 1_900_000_000_000;

struct Hooks {
    ticket: VerifiedTicket,
    members: Mutex<Vec<(String, Option<String>)>>,
}

impl HostHooks for Hooks {
    fn has_verify_client_ticket(&self) -> bool {
        true
    }

    fn verify_client_ticket(&self, ticket: String) -> BoxFuture<'static, RtcResult<VerifiedTicket>> {
        let claims = self.ticket.clone();
        Box::pin(async move {
            assert_eq!(ticket, "ticket-1");
            Ok(claims)
        })
    }

    fn peer_member_changed(&self, peer_id: &str, membership_id: Option<&str>) {
        self.members.lock().unwrap().push((peer_id.to_string(), membership_id.map(str::to_string)));
    }
}

/// One HTTP request the fake Team API saw: the request head.
type Seen = Arc<Mutex<Vec<String>>>;

/// The fake local Team API: `GET /v1/events` is a WebSocket that answers the scope with one event; every other
/// request gets 404 with a JSON error.
async fn fake_team_api(seen: Seen, scope: mpsc::UnboundedSender<String>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else { return };
            let seen = seen.clone();
            let scope = scope.clone();
            tokio::spawn(async move {
                let mut head = vec![0u8; 8192];
                let read = stream.peek(&mut head).await.unwrap();
                let text = String::from_utf8_lossy(&head[..read]).to_string();
                if text.starts_with("GET /v1/events ") {
                    let callback = |request: &Request, mut response: Response| {
                        let protocols = request.headers().get("sec-websocket-protocol").unwrap().to_str().unwrap();
                        assert!(protocols.starts_with("codebot-team-v1,codebot-token."), "{protocols}");
                        response.headers_mut().insert("sec-websocket-protocol", "codebot-team-v1".parse().unwrap());
                        Ok(response)
                    };
                    let mut socket = tokio_tungstenite::accept_hdr_async(stream, callback).await.unwrap();
                    if let Some(Ok(Message::Text(text))) = socket.next().await {
                        let _ = scope.send(text.to_string());
                        socket.send(Message::text(r#"{"type":"vault-changed"}"#)).await.unwrap();
                    }
                    while let Some(Ok(message)) = socket.next().await {
                        if message.to_text().is_ok_and(|text| text.contains("runtime-snapshot-request")) {
                            return;
                        }
                    }
                    return;
                }
                // Read the head (the test requests have no body).
                let mut buffer = Vec::new();
                let mut chunk = [0u8; 4096];
                while !buffer.windows(4).any(|window| window == b"\r\n\r\n") {
                    let read = stream.read(&mut chunk).await.unwrap();
                    if read == 0 {
                        return;
                    }
                    buffer.extend_from_slice(&chunk[..read]);
                }
                seen.lock().unwrap().push(String::from_utf8_lossy(&buffer).to_string());
                let body = r#"{"error":"Nope","code":"not_found"}"#;
                let response = format!(
                    "HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(response.as_bytes()).await.unwrap();
            });
        }
    });
    port
}

/// The bridge with its page open, the page's commands (answered), and a poster for page messages.
async fn open_bridge() -> (Bridge, mpsc::UnboundedReceiver<PageMessage>, FakePoster) {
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
    tokio::spawn(async move {
        loop {
            let command = page.complete_next().await;
            if commands.send(command).is_err() {
                return;
            }
        }
    });
    (bridge, receiver, poster)
}

/// The next `send` command's channel and data.
async fn next_send(commands: &mut mpsc::UnboundedReceiver<PageMessage>) -> (String, Value) {
    loop {
        let command = tokio::time::timeout(Duration::from_secs(10), commands.recv()).await.unwrap().unwrap();
        if command.fields.get("type").and_then(Value::as_str) != Some("send") {
            continue;
        }
        let channel = command.fields["channel"].as_str().unwrap().to_string();
        let data = command.fields["data"].as_str().unwrap();
        return (channel, serde_json::from_str(data).unwrap());
    }
}

fn data(poster: &FakePoster, channel: &str, frame: Value) {
    poster.post(json!({ "type": "data", "peerId": "peer-1", "channel": channel, "data": frame.to_string() }), None);
}

/// The test's data folder: `$OBC/data/team-rtc/<name>` on the dev machine, else cargo's test folder.
fn test_data(name: &str) -> std::path::PathBuf {
    let root = std::env::var("OBC")
        .map_or_else(|_| std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")), |obc| std::path::PathBuf::from(obc).join("data"));
    root.join("team-rtc").join(name)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn signs_in_forwards_requests_and_streams_events() {
    let clock = Arc::new(AtomicI64::new(NOW_MS));
    let now = clock.clone();
    let mut store = TeamStore::new(MemoryIo::new(), move || now.load(Ordering::SeqCst));
    store.initialize().unwrap();
    store.configure("Loopback Server", "Owner.One", "a long enough password").unwrap();
    let owner = store.owner_member_id().unwrap();
    let store = SharedTeamStore::new(store);

    let (client_public, client_private) = generate_key_pair().unwrap();
    let expires = (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() + 3_600) as i64;
    let hooks = Arc::new(Hooks {
        ticket: VerifiedTicket {
            session_id: "session-1".into(),
            host_id: "host-1".into(),
            user_id: "user-1".into(),
            membership_id: owner.clone(),
            role: Role::Member,
            session_expires_at: expires as f64,
            client_public_key: client_public.clone(),
        },
        members: Mutex::new(Vec::new()),
    });

    let seen: Seen = Arc::default();
    let (scope_sender, mut scope) = mpsc::unbounded_channel();
    let port = fake_team_api(seen.clone(), scope_sender).await;
    let (bridge, mut commands, poster) = open_bridge().await;
    let config = Arc::new(HostPeerConfig {
        bridge: bridge.clone(),
        store: store.clone(),
        app_version: "9.9.9".into(),
        transfer_directory: test_data("host-peer-sign-in"),
        hooks: hooks.clone(),
    });
    let peer = HostPeer::new(config, "peer-1", "host-1", port);

    // The Signal service announces the client, then the data channel opens with its fingerprints.
    peer.incoming(IncomingConnection {
        host_id: "host-1".into(),
        connection_id: "connection-1".into(),
        session_id: "session-1".into(),
        user_id: "user-1".into(),
        membership_id: owner.clone(),
        role: Role::Member,
        session_expires_at: expires,
    })
    .await;
    poster.post(
        json!({ "type": "peer-connected", "peerId": "peer-1", "localFingerprint": "host-fp", "remoteFingerprint": "client-fp" }),
        None,
    );

    // A request before the sign-in ends the connection; here the sign-in comes first.
    let transcript = authentication_transcript(&AuthTranscript {
        host_id: "host-1",
        session_id: "session-1",
        ticket: "ticket-1",
        client_public_key: &client_public,
        client_nonce: "client-nonce-0000000001",
        host_nonce: None,
        client_fingerprint: "client-fp",
        host_fingerprint: "host-fp",
    });
    let signature = sign_message(&client_private, &transcript).unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    data(
        &poster,
        "rpc",
        json!({ "version": 2, "type": "auth-init", "ticket": "ticket-1", "clientPublicKey": client_public, "clientNonce": "client-nonce-0000000001", "signature": signature }),
    );
    let (channel, ready) = next_send(&mut commands).await;
    assert_eq!(channel, "rpc");
    assert_eq!(ready["type"], "auth-ready");
    assert_eq!(ready["clientNonce"], "client-nonce-0000000001");
    let host_nonce = ready["hostNonce"].as_str().unwrap().to_string();
    assert_eq!(host_nonce.len(), 43, "32 random bytes in base64url");

    data(&poster, "rpc", json!({ "version": 2, "type": "auth-complete", "clientNonce": "client-nonce-0000000001", "hostNonce": host_nonce }));
    let (_, confirmed) = next_send(&mut commands).await;
    assert_eq!(confirmed, json!({ "version": 2, "type": "auth-confirmed", "clientNonce": "client-nonce-0000000001", "hostNonce": host_nonce }));
    assert_eq!(hooks.members.lock().unwrap().last().cloned(), Some(("peer-1".to_string(), Some(owner.clone()))));

    // A request goes to the local Team API with the remote session's token; its 404 is an RPC error frame.
    data(
        &poster,
        "rpc",
        json!({ "version": 2, "type": "request", "requestId": "request-1", "operation": "http.request",
                "payload": { "method": "GET", "path": "/v1/missing?x=1", "body": null, "capabilities": ["opencode"] } }),
    );
    let (channel, response) = next_send(&mut commands).await;
    assert_eq!(channel, "rpc");
    assert_eq!(
        response,
        json!({ "version": 2, "type": "response", "requestId": "request-1",
                "error": { "code": "not_found", "message": "Nope", "retryable": false, "status": 404 } })
    );
    let head = seen.lock().unwrap()[0].clone();
    assert!(head.starts_with("GET /v1/missing?x=1 HTTP/1.1\r\n"), "{head}");
    let lower = head.to_ascii_lowercase();
    assert!(lower.contains("authorization: bearer "), "{head}");
    assert!(lower.contains("codebot-protocol-version: 4\r\n"), "{head}");
    assert!(lower.contains("codebot-app-version: 9.9.9\r\n"), "{head}");
    assert!(lower.contains("codebot-capabilities: opencode\r\n"), "{head}");
    assert!(lower.contains("x-codebot-webrtc-session: session-1\r\n"), "{head}");
    assert!(lower.contains(&format!("host: 127.0.0.1:{port}\r\n")), "{head}");

    // The first event control frame opens the local events socket; its events come as numbered frames.
    data(&poster, "events", json!({ "version": 2, "type": "event-ack", "throughSequence": 0 }));
    let scope_text = tokio::time::timeout(Duration::from_secs(10), scope.recv()).await.unwrap().unwrap();
    let scope_value: Value = serde_json::from_str(&scope_text).unwrap();
    assert_eq!(scope_value["type"], "agent-event-scope");
    assert_eq!(scope_value["includeConversations"], true);
    let (channel, event) = next_send(&mut commands).await;
    assert_eq!(channel, "events");
    assert_eq!(event, json!({ "version": 2, "type": "event", "sequence": 1, "payload": { "type": "vault-changed" } }));

    data(&poster, "events", json!({ "version": 2, "type": "event-control", "control": { "type": "runtime-snapshot-request" } }));
    let (channel, reset) = next_send(&mut commands).await;
    assert_eq!(channel, "events");
    assert_eq!(reset, json!({ "version": 2, "type": "event-reset", "nextSequence": 2 }), "the local socket ended and came back");
    let (_, event) = next_send(&mut commands).await;
    assert_eq!(event, json!({ "version": 2, "type": "event", "sequence": 2, "payload": { "type": "vault-changed" } }));

    // A lost data channel ends the authentication of the peer.
    poster.post(json!({ "type": "peer-disconnected", "peerId": "peer-1" }), None);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(hooks.members.lock().unwrap().last().cloned(), Some(("peer-1".to_string(), None)));
    peer.dispose().await;
    clock.store(NOW_MS + 1, Ordering::SeqCst);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sign_in_that_comes_before_all_channels_are_open_waits_for_them() {
    let (client_public, client_private) = generate_key_pair().unwrap();
    let expires = (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() + 3_600) as i64;
    let mut store = TeamStore::new(MemoryIo::new(), || NOW_MS);
    store.initialize().unwrap();
    store.configure("Loopback Server", "Owner.One", "a long enough password").unwrap();
    let owner = store.owner_member_id().unwrap();
    let hooks = Arc::new(Hooks {
        ticket: VerifiedTicket {
            session_id: "session-1".into(),
            host_id: "host-1".into(),
            user_id: "user-1".into(),
            membership_id: owner.clone(),
            role: Role::Member,
            session_expires_at: expires as f64,
            client_public_key: client_public.clone(),
        },
        members: Mutex::new(Vec::new()),
    });
    let (bridge, mut commands, poster) = open_bridge().await;
    let config = Arc::new(HostPeerConfig {
        bridge,
        store: SharedTeamStore::new(store),
        app_version: "9.9.9".into(),
        transfer_directory: test_data("host-peer-early-sign-in"),
        hooks,
    });
    let peer = HostPeer::new(config, "peer-1", "host-1", 9);

    for (attempt, host_fingerprint) in [(1, "host-fp-1"), (2, "host-fp-2")] {
        peer.incoming(IncomingConnection {
            host_id: "host-1".into(),
            connection_id: format!("connection-{attempt}"),
            session_id: "session-1".into(),
            user_id: "user-1".into(),
            membership_id: owner.clone(),
            role: Role::Member,
            session_expires_at: expires,
        })
        .await;
        let nonce = format!("client-nonce-000000000{attempt}");
        let transcript = authentication_transcript(&AuthTranscript {
            host_id: "host-1",
            session_id: "session-1",
            ticket: "ticket-1",
            client_public_key: &client_public,
            client_nonce: &nonce,
            host_nonce: None,
            client_fingerprint: "client-fp",
            host_fingerprint,
        });
        let signature = sign_message(&client_private, &transcript).unwrap();
        data(
            &poster,
            "rpc",
            json!({ "version": 2, "type": "auth-init", "ticket": "ticket-1", "clientPublicKey": client_public, "clientNonce": nonce, "signature": signature }),
        );
        let early = tokio::time::timeout(Duration::from_millis(200), commands.recv()).await;
        assert!(early.is_err(), "attempt {attempt}: {:?}", early.map(|command| command.map(|command| command.fields)));
        poster.post(
            json!({ "type": "peer-connected", "peerId": "peer-1", "localFingerprint": host_fingerprint, "remoteFingerprint": "client-fp" }),
            None,
        );
        let (channel, ready) = next_send(&mut commands).await;
        assert_eq!((channel.as_str(), &ready["type"], &ready["clientNonce"]), ("rpc", &json!("auth-ready"), &json!(nonce)));
        poster.post(json!({ "type": "peer-disconnected", "peerId": "peer-1" }), None);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    peer.dispose().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_before_the_sign_in_ends_the_connection() {
    let store = SharedTeamStore::new(TeamStore::new(MemoryIo::new(), || NOW_MS));
    let hooks = Arc::new(Hooks {
        ticket: VerifiedTicket {
            session_id: String::new(),
            host_id: String::new(),
            user_id: String::new(),
            membership_id: String::new(),
            role: Role::Member,
            session_expires_at: 0.0,
            client_public_key: String::new(),
        },
        members: Mutex::new(Vec::new()),
    });
    let (bridge, mut commands, poster) = open_bridge().await;
    let config = Arc::new(HostPeerConfig {
        bridge,
        store,
        app_version: "9.9.9".into(),
        transfer_directory: test_data("host-peer-early-request"),
        hooks,
    });
    let peer = HostPeer::new(config, "peer-1", "host-1", 9);
    data(&poster, "rpc", json!({ "version": 2, "type": "request", "requestId": "r", "operation": "http.request", "payload": {} }));
    let command = tokio::time::timeout(Duration::from_secs(10), commands.recv()).await.unwrap().unwrap();
    assert_eq!(command.fields["type"], "disconnect-peer");
    assert_eq!(command.fields["peerId"], "peer-1");
    peer.dispose().await;
}
