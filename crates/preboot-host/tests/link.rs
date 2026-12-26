//! The whole path without a real account service or screen: a client over real peer connections signs in to the host,
//! asks the Team API, opens the screen stream and types. Only the owner gets in.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use codebot_account::http::{FetchError, Request, Response, Transport};
use codebot_host::ports::BoxFuture;
use codebot_host::remote_screen::{CapturedFrame, FrameSink, ScreenPort, StreamGuard};
use codebot_preboot_host::{HostOptions, Link, PrebootHost, Provision};
use codebot_team::framing::{AuthFrame, AuthTranscript, authentication_transcript, decode_auth_frame, encode_frame_value};
use codebot_team::store::{SharedTeamStore, StoredTeamFile, TeamStore, generate_key_pair, sign_message};
use codebot_team_webrtc::bridge::Bridge;
use codebot_team_webrtc::codec::{DesktopControl, decode_desktop_binary, decode_desktop_control, encode_desktop_control};
use codebot_team_webrtc::messages::{BridgeEvent, Channel, ConnectInput, IcePolicy, PeerSide};
use codebot_team_webrtc::page::Payload;
use codebot_team_webrtc_native::NativePageHost;
use futures_util::{SinkExt, StreamExt};
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

const HOST_ID: &str = "host-1";
const MEMBER_ID: &str = "member-1";
const USER_ID: &str = "user-1";
const TOKEN: &str = "machine-token";

type Peers = Arc<Mutex<HashMap<&'static str, mpsc::UnboundedSender<Option<Value>>>>>;

/// A Signal service that gives the device that connects the role `role`.
async fn relay(role: &'static str) -> String {
    relay_with(role, json!([])).await
}

async fn relay_with(role: &'static str, ice_servers: Value) -> String {
    let peers = Peers::default();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://127.0.0.1:{}/v1/signal", listener.local_addr().unwrap().port());
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let peers = peers.clone();
            let ice_servers = ice_servers.clone();
            tokio::spawn(async move {
                let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
                let Some(Ok(Message::Text(hello))) = socket.next().await else { return };
                let hello: Value = serde_json::from_str(&hello).unwrap();
                let side = if hello["peer"] == "host" { "host" } else { "client" };
                let other = if side == "host" { "client" } else { "host" };
                let (sender, mut outgoing) = mpsc::unbounded_channel();
                peers.lock().unwrap().insert(side, sender.clone());
                let ice_servers = if side == "host" { ice_servers } else { json!([]) };
                let ready = |connection: Value| {
                    json!({ "type": "ready", "version": 1, "connectionId": connection, "resumeToken": "resume", "iceServers": ice_servers })
                };
                if side == "host" {
                    sender.send(Some(ready(Value::Null))).unwrap();
                } else {
                    let host = peers.lock().unwrap().get("host").cloned().unwrap();
                    host.send(Some(json!({
                        "type": "peer-ready", "version": 1, "connectionId": "connection-1", "sessionId": "session-1",
                        "userId": USER_ID, "membershipId": MEMBER_ID, "role": role,
                        "sessionExpiresAt": 4_000_000_000_i64, "resumed": false,
                    })))
                    .unwrap();
                    sender.send(Some(ready(json!("connection-1")))).unwrap();
                }
                loop {
                    tokio::select! {
                        message = outgoing.recv() => match message {
                            Some(Some(value)) => { if socket.send(Message::text(value.to_string())).await.is_err() { return } }
                            _ => return,
                        },
                        message = socket.next() => match message {
                            Some(Ok(Message::Text(text))) => {
                                let value: Value = serde_json::from_str(&text).unwrap();
                                if value["type"] == "turn-refresh" {
                                    sender.send(Some(ready(Value::Null))).unwrap();
                                } else if let Some(peer) = peers.lock().unwrap().get(other) {
                                    let _ = peer.send(Some(value));
                                }
                            }
                            Some(Ok(_)) => {}
                            _ => return,
                        },
                    }
                }
            });
        }
    });
    url
}

struct AccountService {
    signal_url: String,
    jwks: Value,
}

#[async_trait]
impl Transport for AccountService {
    async fn fetch(&self, request: Request) -> Result<Response, FetchError> {
        // The host has no account session, so it must never send one.
        assert!(request.header("authorization").is_none());
        let answer = |status: u16, value: Value| {
            Ok(Response { status, headers: vec![("content-type".into(), "application/json".into())], body: value.to_string().into_bytes() })
        };
        match request.url.path() {
            "/.well-known/jwks.json" => answer(200, self.jwks.clone()),
            "/v2/remote/hosts/host-1/ticket" => {
                let body: Value = serde_json::from_slice(request.body.as_deref().unwrap_or_default()).unwrap();
                if body["machineToken"] != TOKEN {
                    return answer(403, json!({ "code": "invalid_host_credential", "message": "No." }));
                }
                answer(200, json!({ "ticket": "host-ticket", "expiresAt": 4_000_000_000_000_i64, "signalUrl": self.signal_url }))
            }
            _ => answer(404, json!({ "code": "not_found", "message": "No." })),
        }
    }
}

#[derive(Default)]
struct Screen {
    inputs: Mutex<Vec<Value>>,
    clipboard_writes: AtomicUsize,
}

/// The start of a JPEG of 64 by 32 pixels; the host passes the bytes on.
const JPEG: [u8; 17] = [0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, 0, 0, 0xFF, 0xC0, 0x00, 0x11, 8, 0x00, 0x20, 0x00, 0x40];

impl ScreenPort for Screen {
    fn displays(&self) -> BoxFuture<'_, Vec<Value>> {
        Box::pin(async { vec![json!({ "id": "1", "label": "Display 1", "width": 64, "height": 32, "primary": true })] })
    }
    fn screen_allowed(&self) -> bool {
        true
    }
    fn input_allowed(&self) -> bool {
        true
    }
    fn ask_permissions(&self) {}
    fn capture(&self, _display_id: String, _max_width: u32) -> BoxFuture<'_, Result<CapturedFrame, String>> {
        Box::pin(async { Ok(CapturedFrame { width: 64, height: 32, jpeg: JPEG.to_vec() }) })
    }
    fn stream(&self, _: String, _: u32, _: u32, _: FrameSink) -> BoxFuture<'_, Result<StreamGuard, String>> {
        Box::pin(async { Err("no stream".to_string()) })
    }
    fn clipboard_count(&self) -> BoxFuture<'_, i64> {
        Box::pin(async { 0 })
    }
    fn clipboard_text(&self) -> BoxFuture<'_, Option<String>> {
        Box::pin(async { None })
    }
    fn set_clipboard(&self, _text: String) -> BoxFuture<'_, Option<i64>> {
        self.clipboard_writes.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { None })
    }
    fn names(&self) -> (String, String) {
        ("Test Mac".into(), String::new())
    }
    fn input(&self, _display_id: String, input: Value) -> BoxFuture<'_, Result<(), String>> {
        self.inputs.lock().unwrap().push(input);
        Box::pin(async { Ok(()) })
    }
    fn confirm(&self, _who: String) -> BoxFuture<'_, bool> {
        Box::pin(async { false })
    }
}

struct Keys {
    host_public: String,
    client_public: String,
    client_private: String,
    signer: EcdsaKeyPair,
}

fn keys_and_provision(folder: &std::path::Path) -> (Keys, Provision, Value) {
    let (host_public, host_private) = generate_key_pair().unwrap();
    let (client_public, client_private) = generate_key_pair().unwrap();
    // The app's team file, with a second member, an invitation and a password: none of them may reach the provision.
    let file = folder.join("app-team.json");
    let app = json!({ "version": 2, "activeAccountId": USER_ID, "hosts": [{
        "version": 1, "serverId": HOST_ID, "serverName": "Test Mac", "publicKey": host_public, "privateKey": host_private,
        "members": [
            { "id": MEMBER_ID, "username": "owner", "role": "owner", "createdAt": "2026-01-01T00:00:00.000Z", "accountId": USER_ID, "passwordSalt": "salt", "passwordHash": "hash" },
            { "id": "member-2", "username": "guest", "role": "member", "createdAt": "2026-01-01T00:00:00.000Z", "accountId": "user-2" },
        ],
        "invites": [{ "id": "i", "tokenHash": "t", "role": "member", "expiresAt": "2099-01-01T00:00:00.000Z" }],
        "sessions": [],
    }] });
    std::fs::write(&file, app.to_string()).unwrap();
    let mut store = TeamStore::open(file);
    store.initialize().unwrap();
    let team: StoredTeamFile = SharedTeamStore::new(store).lock().owner_only_file().expect("an owner");
    let text = serde_json::to_string(&team).unwrap();
    for left_out in ["guest", "member-2", "tokenHash", "passwordHash", "\"hash\""] {
        assert!(!text.contains(left_out), "{left_out}");
    }
    let provision = Provision { version: 1, account_url: "https://account.test".into(), host_id: HOST_ID.into(), machine_token: TOKEN.into(), private_network: false, team };
    let random = SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &random).unwrap();
    let signer = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &random).unwrap();
    let point = signer.public_key().as_ref();
    let jwks = json!({ "keys": [{ "kty": "EC", "crv": "P-256", "kid": "one", "x": URL_SAFE_NO_PAD.encode(&point[1..33]), "y": URL_SAFE_NO_PAD.encode(&point[33..]) }] });
    (Keys { host_public, client_public, client_private, signer }, provision, jwks)
}

fn client_ticket(keys: &Keys, role: &str) -> String {
    let encode = |value: Value| URL_SAFE_NO_PAD.encode(value.to_string());
    let header = encode(json!({ "alg": "ES256", "kid": "one" }));
    let claims = encode(json!({
        "aud": "codebot-remote", "exp": 4_000_000_000_i64, "sessionId": "session-1", "hostId": HOST_ID, "userId": USER_ID,
        "membershipId": MEMBER_ID, "role": role, "authEpoch": 1, "sessionExpiresAt": 4_000_000_000_i64,
        "clientPublicKey": keys.client_public,
    }));
    let input = format!("{header}.{claims}");
    let signature = keys.signer.sign(&SystemRandom::new(), input.as_bytes()).unwrap();
    format!("{input}.{}", URL_SAFE_NO_PAD.encode(signature.as_ref()))
}

struct Client {
    bridge: Bridge,
    events: mpsc::UnboundedReceiver<BridgeEvent>,
}

impl Client {
    async fn until<T>(&mut self, what: &str, mut pick: impl FnMut(BridgeEvent) -> Option<T>) -> T {
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if let Some(found) = pick(self.events.recv().await.expect("events")) {
                    return found;
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{what} did not come"))
    }

    async fn text(&mut self, on: Channel, what: &str) -> String {
        self.until(what, |event| match event {
            BridgeEvent::Data { channel, data: Payload::Text(text), .. } if channel == on => Some(text),
            _ => None,
        })
        .await
    }

    /// Connects and signs in with a ticket of `role`; true when the host opened the session.
    async fn sign_in(url: &str, keys: &Keys, role: &str) -> (Self, bool) {
        let bridge = Bridge::new(Arc::new(NativePageHost), IcePolicy::All);
        let (sender, events) = mpsc::unbounded_channel();
        bridge.on(Arc::new(move |event| {
            let _ = sender.send(event.clone());
        }));
        bridge
            .connect(ConnectInput { peer_id: "client".into(), signal_url: url.into(), token: "token".into(), peer: PeerSide::Client, private_network: None, wait_for_host: None })
            .await
            .unwrap();
        let mut client = Self { bridge, events };
        let binding = client
            .until("the connection", |event| match event {
                BridgeEvent::Connected { binding, .. } => binding,
                _ => None,
            })
            .await;
        let ticket = client_ticket(keys, role);
        let nonce = "A".repeat(32);
        let transcript = |host_nonce: Option<&str>| {
            authentication_transcript(&AuthTranscript {
                host_id: HOST_ID,
                session_id: "session-1",
                ticket: &ticket,
                client_public_key: &keys.client_public,
                client_nonce: &nonce,
                host_nonce,
                client_fingerprint: &binding.local_fingerprint,
                host_fingerprint: &binding.remote_fingerprint,
            })
        };
        let signature = sign_message(&keys.client_private, &transcript(None)).unwrap();
        let init = AuthFrame::Init { ticket: ticket.clone(), client_public_key: keys.client_public.clone(), client_nonce: nonce.clone(), signature };
        client.send(Channel::Rpc, encode_frame_value(&init.to_value()).unwrap()).await;
        let answer = client
            .until("the answer to the sign-in", |event| match event {
                BridgeEvent::Data { channel: Channel::Rpc, data: Payload::Text(text), .. } => Some(Some(text)),
                BridgeEvent::Disconnected { .. } => Some(None),
                _ => None,
            })
            .await;
        let Some(Ok(AuthFrame::Ready { client_nonce, host_nonce, signature })) = answer.map(|text| decode_auth_frame(text.as_str())) else {
            return (client, false);
        };
        // The host proves that it is this computer.
        let der = base64::engine::general_purpose::STANDARD
            .decode(keys.host_public.lines().filter(|line| !line.starts_with("-----")).collect::<String>())
            .unwrap();
        ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, &der[12..])
            .verify(transcript(Some(&host_nonce)).as_bytes(), &URL_SAFE_NO_PAD.decode(signature).unwrap())
            .expect("the host's signature");
        let complete = AuthFrame::Complete { client_nonce, host_nonce };
        client.send(Channel::Rpc, encode_frame_value(&complete.to_value()).unwrap()).await;
        let confirmed = client.text(Channel::Rpc, "the confirmation").await;
        assert!(matches!(decode_auth_frame(confirmed.as_str()), Ok(AuthFrame::Confirmed { .. })));
        (client, true)
    }

    async fn send(&self, channel: Channel, text: String) {
        self.bridge.send("client", channel, Payload::Text(text)).await.unwrap();
    }

    async fn request(&mut self, id: &str, method: &str, path: &str) -> Value {
        let body = if method == "GET" { Value::Null } else { json!({}) };
        let frame = json!({ "version": 2, "type": "request", "requestId": id, "operation": "http.request",
            "payload": { "method": method, "path": path, "body": body, "capabilities": ["capability-baseline-v1"], "absent": [] } });
        self.send(Channel::Rpc, encode_frame_value(&frame).unwrap()).await;
        loop {
            let answer: Value = serde_json::from_str(&self.text(Channel::Rpc, path).await).unwrap();
            if answer["requestId"] == id {
                return answer;
            }
        }
    }
}

async fn host(folder: &std::path::Path, url: &str, provision: Provision, jwks: Value, screen: Arc<Screen>) -> (PrebootHost, Arc<Mutex<Vec<Link>>>) {
    let links: Arc<Mutex<Vec<Link>>> = Arc::default();
    let seen = Arc::clone(&links);
    let host = PrebootHost::open(HostOptions {
        provision,
        folder: folder.to_path_buf(),
        app_version: "0.81.42".into(),
        screen,
        page: Arc::new(NativePageHost),
        transport: Some(Arc::new(AccountService { signal_url: url.to_string(), jwks })),
        report: Arc::new(move |link| seen.lock().unwrap().push(link)),
    })
    .await
    .expect("the host");
    (host, links)
}

#[tokio::test(flavor = "multi_thread")]
async fn the_owner_sees_the_screen_and_types_and_reaches_nothing_else() {
    let folder = tempfile::tempdir().unwrap();
    let (keys, provision, jwks) = keys_and_provision(folder.path());
    let url = relay("owner").await;
    let screen = Arc::new(Screen::default());
    let (host, links) = host(folder.path(), &url, provision, jwks, Arc::clone(&screen)).await;
    host.connect().await.expect("connect");
    assert_eq!(links.lock().unwrap().last(), Some(&Link::Connected));

    let (mut client, signed_in) = Client::sign_in(&url, &keys, "owner").await;
    assert!(signed_in);

    let compatibility = client.request("r1", "GET", "/v1/compatibility").await;
    assert_eq!(compatibility["result"]["status"], 200, "{compatibility}");
    for (id, method, path) in [("r2", "GET", "/v1/agents"), ("r3", "GET", "/v1/team/members"), ("r4", "POST", "/v1/remote-screen/locked-access")] {
        let answer = client.request(id, method, path).await;
        let status = answer["result"]["status"].as_u64().or_else(|| answer["error"]["status"].as_u64());
        assert!(status != Some(200) && status != Some(201), "{path}: {answer}");
    }

    let created = client.request("r5", "POST", "/v1/remote-screen/sessions").await;
    assert_eq!(created["result"]["status"], 201, "{created}");
    let id = created["result"]["body"]["id"].as_str().expect("a session").to_string();

    let open = DesktopControl::Open { stream_id: "stream-1".into(), path: format!("/v1/remote-screen/sessions/{id}/stream") };
    client.send(Channel::Desktop, encode_desktop_control(&open)).await;
    let opened = client.text(Channel::Desktop, "the open stream").await;
    assert!(matches!(decode_desktop_control(&opened), Ok(DesktopControl::Opened { .. })), "{opened}");
    let say = |value: Value| encode_desktop_control(&DesktopControl::Text { stream_id: "stream-1".into(), data: value.to_string() });
    client.send(Channel::Desktop, say(json!({ "type": "hello" }))).await;
    let picture = client
        .until("a picture", |event| match event {
            BridgeEvent::Data { channel: Channel::Desktop, data: Payload::Binary(bytes), .. } => decode_desktop_binary(&bytes).ok(),
            _ => None,
        })
        .await;
    assert!(picture.1.windows(JPEG.len()).any(|window| window == JPEG), "{} bytes", picture.1.len());

    client.send(Channel::Desktop, say(json!({ "type": "key", "action": "down", "key": "a", "code": "KeyA", "modifiers": 0 }))).await;
    tokio::time::timeout(Duration::from_secs(10), async {
        while screen.inputs.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the key reaches the screen");
    assert_eq!(screen.inputs.lock().unwrap()[0]["code"], "KeyA");
    assert_eq!(screen.clipboard_writes.load(Ordering::SeqCst), 0);

    // A person at the computer stops the control: the same person gets no new session for a short time.
    host.stop_control().await;
    let refused = client.request("r6", "POST", "/v1/remote-screen/sessions").await;
    assert_ne!(refused["result"]["status"], 201, "{refused}");

    client.bridge.stop().await.unwrap();
    host.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_and_an_admin_get_no_session() {
    for role in ["member", "admin"] {
        let folder = tempfile::tempdir().unwrap();
        let (keys, provision, jwks) = keys_and_provision(folder.path());
        let url = relay(role).await;
        let (host, _) = host(folder.path(), &url, provision, jwks, Arc::new(Screen::default())).await;
        host.connect().await.expect("connect");
        let (client, signed_in) = Client::sign_in(&url, &keys, role).await;
        assert!(!signed_in, "{role}");
        client.bridge.stop().await.unwrap();
        host.close().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn with_the_choice_private_network_the_host_asks_no_server_for_a_way() {
    for private_network in [false, true] {
        let folder = tempfile::tempdir().unwrap();
        let (keys, mut provision, jwks) = keys_and_provision(folder.path());
        provision.private_network = private_network;
        let server = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let address = format!("stun:127.0.0.1:{}", server.local_addr().unwrap().port());
        let url = relay_with("owner", json!([{ "urls": [address] }])).await;
        let (host, _) = host(folder.path(), &url, provision, jwks, Arc::new(Screen::default())).await;
        host.connect().await.expect("connect");
        let (client, signed_in) = Client::sign_in(&url, &keys, "owner").await;
        assert!(signed_in, "private network: {private_network}");
        let asked = tokio::time::timeout(Duration::from_secs(2), server.recv_from(&mut [0u8; 64])).await.is_ok();
        assert_eq!(asked, !private_network, "private network: {private_network}");
        client.bridge.stop().await.unwrap();
        host.close().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_credential_that_the_account_service_refuses_is_reported() {
    let folder = tempfile::tempdir().unwrap();
    let (_, mut provision, jwks) = keys_and_provision(folder.path());
    provision.machine_token = "old".into();
    let (host, links) = host(folder.path(), "ws://127.0.0.1:9/v1/signal", provision, jwks, Arc::new(Screen::default())).await;
    assert!(host.connect().await.is_err());
    assert_eq!(links.lock().unwrap().as_slice(), [Link::Refused]);
    assert!(host.refused());
    host.close().await;
}

#[test]
fn a_setup_file_with_more_than_the_owner_is_not_accepted() {
    let folder = tempfile::tempdir().unwrap();
    let (_, provision, _) = keys_and_provision(folder.path());
    assert!(Provision::parse(&serde_json::to_vec(&provision).unwrap()).is_ok());
    let changed = |change: &dyn Fn(&mut Value)| {
        let mut value = serde_json::to_value(&provision).unwrap();
        change(&mut value);
        Provision::parse(&serde_json::to_vec(&value).unwrap())
    };
    assert!(changed(&|v| v["accountUrl"] = json!("http://account.test")).is_err());
    assert!(changed(&|v| v["hostId"] = json!("other")).is_err());
    assert!(changed(&|v| v["machineToken"] = json!("")).is_err());
    assert!(changed(&|v| v["sessionToken"] = json!("x")).is_err());
    assert!(changed(&|v| v["team"]["hosts"][0]["members"][0]["role"] = json!("admin")).is_err());
    assert!(changed(&|v| {
        let owner = v["team"]["hosts"][0]["members"][0].clone();
        v["team"]["hosts"][0]["members"].as_array_mut().unwrap().push(owner);
    })
    .is_err());
    assert!(!format!("{provision:?}").contains(TOKEN));
}
