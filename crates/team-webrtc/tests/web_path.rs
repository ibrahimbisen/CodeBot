mod support;

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use codebot_team::framing::{FileChunk, decode_file_chunk};
use codebot_team_webrtc::messages::{Binding, BridgeEvent};
use codebot_team_webrtc::page::Payload;
use codebot_team_webrtc::web_link::frames::Frame;
use codebot_team_webrtc::web_link::{FILE_BYTES_LIMIT, Link, LinkChannel, Output};
use codebot_team_webrtc::web_path::{self, WebPathOffer};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use support::{HOST, Host, PEER, SESSION, WAIT, auth_complete, event_ack, file_open, request, unsigned_data, until};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;

type Socket = WebSocketStream<TcpStream>;

const FILE_ID: &str = "6f1f2c1e-3b0a-4c39-9d0f-5a4c5b2f7a11";

struct Signal {
    address: String,
    joined: mpsc::UnboundedReceiver<Socket>,
}

impl Signal {
    async fn open() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = web_path::address(&format!("ws://{}/v1/signal?a=1", listener.local_addr().unwrap())).unwrap();
        let (sender, joined) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
                let Some(Ok(Message::Text(join))) = socket.next().await else { continue };
                let join: Value = serde_json::from_str(&join).unwrap();
                let expected = json!({ "type": "web-path-join", "version": 1, "pathId": "path-1", "token": "token-1" });
                assert_eq!(join, expected);
                socket.send(Message::text(r#"{"type":"web-path-joined","version":1}"#)).await.unwrap();
                let _ = sender.send(socket);
            }
        });
        Self { address, joined }
    }

    async fn line(&mut self, host: &Host) -> Socket {
        let offer = WebPathOffer {
            connection_id: "connection-1".into(),
            path_id: "path-1".into(),
            token: "token-1".into(),
            expires_in: Duration::from_secs(30),
        };
        host.peer.open_web_path(self.address.clone(), offer);
        tokio::time::timeout(WAIT, self.joined.recv()).await.expect("the host did not join").unwrap()
    }
}

struct Device {
    link: Link,
    socket: Option<Socket>,
    line: u64,
    binding: Option<Binding>,
    received: VecDeque<(LinkChannel, Payload)>,
    ended: bool,
}

impl Device {
    async fn open(host: &Host, signal: &mut Signal) -> Self {
        let link = Link::device(HOST, SESSION, Instant::now());
        let mut device = Self { link, socket: None, line: 0, binding: None, received: VecDeque::new(), ended: false };
        device.attach(host, signal).await;
        device
    }

    async fn signed_in(host: &mut Host, signal: &mut Signal) -> Self {
        let mut device = Self::open(host, signal).await;
        device.sign_in(host).await;
        device
    }

    async fn attach(&mut self, host: &Host, signal: &mut Signal) {
        self.socket = Some(signal.line(host).await);
        self.line += 1;
        self.link.attach_device(self.line, Instant::now());
        self.pump("the link did not open", |device| device.link.connected()).await;
    }

    async fn sign_in(&mut self, host: &mut Host) {
        let binding = self.binding.clone().unwrap();
        let init = host.auth_init(&binding);
        self.send(LinkChannel::Rpc, &init);
        let ready = self.next(LinkChannel::Rpc).await;
        self.send(LinkChannel::Rpc, &auth_complete(&ready));
        assert_eq!(self.next(LinkChannel::Rpc).await["type"], "auth-confirmed");
    }

    fn send(&mut self, channel: LinkChannel, data: &Value) {
        drop(self.link.send(channel, Payload::Text(data.to_string()), Instant::now()));
    }

    async fn request(&mut self, id: &str) {
        self.send(LinkChannel::Rpc, &request(id, "/v1/missing"));
        let response = self.next(LinkChannel::Rpc).await;
        assert_eq!((&response["requestId"], &response["error"]["code"]), (&json!(id), &json!("not_found")));
    }

    async fn next(&mut self, channel: LinkChannel) -> Value {
        match self.next_payload(channel).await {
            Payload::Text(text) => serde_json::from_str(&text).unwrap(),
            Payload::Binary(_) => panic!("the data is not text"),
        }
    }

    async fn next_payload(&mut self, channel: LinkChannel) -> Payload {
        self.pump("no data came", |device| device.received.iter().any(|(other, _)| *other == channel)).await;
        let index = self.received.iter().position(|(other, _)| *other == channel).unwrap();
        self.received.remove(index).unwrap().1
    }

    async fn closed(&mut self) {
        self.pump("the host did not close the link", |device| device.socket.is_none()).await;
    }

    async fn pump(&mut self, what: &str, ready: impl Fn(&Self) -> bool) {
        tokio::time::timeout(WAIT, self.run(ready)).await.unwrap_or_else(|_| panic!("{what}"));
    }

    async fn run(&mut self, ready: impl Fn(&Self) -> bool) {
        loop {
            self.deliver().await;
            if ready(self) {
                return;
            }
            let deadline = self.link.next_deadline().unwrap_or_else(|| Instant::now() + WAIT);
            let message = match &mut self.socket {
                Some(socket) => tokio::select! {
                    message = socket.next() => Some(message),
                    () = tokio::time::sleep_until(deadline.into()) => None,
                },
                None => {
                    tokio::time::sleep_until(deadline.into()).await;
                    None
                }
            };
            match message {
                None => self.link.tick(Instant::now()),
                Some(Some(Ok(Message::Binary(message)))) => self.link.receive(self.line, &message, Instant::now()),
                Some(Some(Ok(Message::Ping(_) | Message::Pong(_)))) => {}
                Some(_) => {
                    self.socket = None;
                    self.link.line_closed(self.line);
                }
            }
        }
    }

    async fn deliver(&mut self) {
        while let Some(output) = self.link.next_output() {
            match output {
                Output::Send { line, message } if line == self.line => {
                    if let Some(socket) = &mut self.socket {
                        let _ = socket.send(Message::Binary(message)).await;
                    }
                }
                Output::Open { binding } => {
                    self.binding = Some(Binding { local_fingerprint: binding.clone(), remote_fingerprint: binding });
                }
                Output::Data { channel, payload } => self.received.push_back((channel, payload)),
                Output::Ended => self.ended = true,
                Output::Close { line } if line == self.line => self.socket = None,
                _ => {}
            }
        }
    }
}

async fn open(name: &str) -> (Host, Signal) {
    let host = Host::open(name).await;
    host.announce().await;
    (host, Signal::open().await)
}

async fn signed_in(name: &str) -> (Host, Signal, Device) {
    let (mut host, mut signal) = open(name).await;
    let device = Device::signed_in(&mut host, &mut signal).await;
    (host, signal, device)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_link_signs_in_and_carries_requests_and_events() {
    let (mut host, _signal, mut device) = signed_in("web-path-sign-in").await;
    device.request("request-1").await;
    device.send(LinkChannel::Events, &event_ack());
    let event = device.next(LinkChannel::Events).await;
    assert_eq!((&event["sequence"], &event["payload"]["type"]), (&json!(1), &json!("vault-changed")));
    assert_eq!(host.member(), None);
    host.no_command().await;
    host.peer.dispose().await;
    device.closed().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_link_without_a_sign_in_carries_no_data() {
    for channel in LinkChannel::ALL {
        let (mut host, mut signal) = open(&format!("web-path-unsigned-{channel:?}")).await;
        let mut device = Device::open(&host, &mut signal).await;
        device.send(channel, &unsigned_data()[channel as usize].1);
        device.closed().await;
        assert!(host.requests.lock().unwrap().is_empty(), "{channel:?}");
        let command = host.next_command().await;
        assert_eq!((&command.fields["type"], &command.fields["pathId"]), (&json!("release-peer"), &json!("path-1")));
        host.peer.dispose().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unsigned_webrtc_connection_is_refused_and_the_link_continues() {
    for (channel, data) in unsigned_data() {
        let (mut host, _signal, mut device) = signed_in(&format!("web-path-beside-{channel}")).await;
        host.connect("webrtc");
        host.data(channel, &data);
        assert_eq!(host.next_command().await.fields["type"], "close-connection", "{channel}");
        host.no_command().await;
        assert!(host.requests.lock().unwrap().is_empty(), "{channel}");
        device.request("request-after").await;
        assert!(host.hooks.closed.lock().unwrap().is_empty(), "{channel}");
        host.peer.dispose().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_proof_of_a_link_does_not_count_for_webrtc() {
    let (mut host, _signal, mut device) = signed_in("web-path-other-proof").await;
    let init = host.auth_init(&device.binding.clone().unwrap());
    host.connect("webrtc");
    host.data("rpc", init);
    assert_eq!(host.next_command().await.fields["type"], "close-connection");
    device.request("request-after").await;
    host.peer.dispose().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cut_link_resumes_with_the_same_session() {
    let (host, mut signal, mut device) = signed_in("web-path-resume").await;
    device.request("request-before").await;
    device.send(LinkChannel::Events, &event_ack());
    device.next(LinkChannel::Events).await;
    device.socket = None;
    device.link.line_closed(device.line);
    until("the host did not see the cut", || *host.hooks.paths.lock().unwrap() == [true]).await;
    host.events.send(r#"{"type":"vault-changed"}"#.into()).unwrap();
    device.attach(&host, &mut signal).await;
    assert_eq!(device.next(LinkChannel::Events).await["sequence"], 2);
    device.request("request-after").await;
    until("the host did not see the return", || *host.hooks.paths.lock().unwrap() == [true, false]).await;
    host.peer.dispose().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_link_that_the_host_does_not_know_is_refused() {
    let (host, mut signal) = open("web-path-unknown").await;
    let link_id = [7; 16];
    let mut socket = signal.line(&host).await;
    socket.send(Message::binary(Frame::Resume { link_id, received_through: 3 }.encode())).await.unwrap();
    let answer = tokio::time::timeout(WAIT, socket.next()).await.unwrap().unwrap().unwrap();
    assert_eq!(answer.into_data(), Frame::UnknownLink { link_id }.encode());
    host.peer.dispose().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_link_replaces_the_old_one_only_after_its_sign_in() {
    let (mut host, mut signal, mut first) = signed_in("web-path-second-link").await;
    let mut second = Device::open(&host, &mut signal).await;
    first.request("request-first").await;
    second.sign_in(&mut host).await;
    first.closed().await;
    second.request("request-second").await;
    host.peer.dispose().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_link_takes_over_from_a_lost_webrtc_connection() {
    let (mut host, mut signal) = open("web-path-take-over").await;
    host.sign_in("webrtc").await;
    let mut device = Device::signed_in(&mut host, &mut signal).await;
    assert_eq!(host.next_command().await.fields["type"], "close-connection");
    host.post(json!({ "type": "peer-connection-closed", "peerId": PEER, "reason": "this-side" }));
    host.no_command().await;
    device.request("request-after").await;
    assert_eq!(host.member(), None);
    host.peer.dispose().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_return_to_webrtc_keeps_the_session_and_the_event_numbers() {
    let (mut host, _signal, mut device) = signed_in("web-path-return").await;
    device.request("request-before").await;
    device.send(LinkChannel::Events, &event_ack());
    assert_eq!(device.next(LinkChannel::Events).await["sequence"], 1);
    host.sign_in("webrtc").await;
    let mut confirmed = device.link.finish(Instant::now());
    device.pump("the host did not end the link", |device| device.ended).await;
    let ended = tokio::time::timeout(WAIT, async {
        tokio::select! {
            ended = &mut confirmed => ended,
            () = device.run(|_| false) => unreachable!(),
        }
    });
    assert_eq!(ended.await.expect("the host did not confirm the end"), Ok(Ok(())));
    until("the session did not move", || host.member() == host.session_member()).await;
    host.events.send(r#"{"type":"vault-changed"}"#.into()).unwrap();
    let (channel, event) = host.next_send().await;
    assert_eq!((channel.as_str(), &event["sequence"]), ("events", &json!(2)));
    host.data("rpc", request("request-after", "/v1/missing"));
    assert_eq!(host.next_send().await.1["requestId"], "request-after");
    device.socket = None;
    let command = host.next_command().await;
    assert_eq!((&command.fields["type"], &command.fields["pathId"]), (&json!("release-peer"), &json!("path-1")));
    assert!(host.hooks.closed.lock().unwrap().is_empty());
    host.peer.dispose().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn data_that_waits_for_a_move_never_goes_to_an_unsigned_connection() {
    let (mut host, _signal, mut device) = signed_in("web-path-waiting-data").await;
    device.send(LinkChannel::Events, &event_ack());
    device.next(LinkChannel::Events).await;
    host.sign_in("webrtc").await;
    host.events.send(r#"{"type":"vault-changed"}"#.into()).unwrap();
    host.no_command().await;
    host.post(json!({ "type": "peer-connection-closed", "peerId": PEER, "reason": "identity-changed" }));
    host.connect("other");
    host.no_command().await;
    host.peer.end_web_path();
    assert_eq!(host.next_command().await.fields["type"], "release-peer");
    host.no_command().await;
    host.peer.dispose().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn webrtc_continues_when_the_link_ends_during_the_move() {
    for ends_early in [true, false] {
        let (mut host, _signal, mut device) = signed_in(&format!("web-path-lost-move-{ends_early}")).await;
        device.send(LinkChannel::Events, &event_ack());
        device.next(LinkChannel::Events).await;
        host.sign_in("webrtc").await;
        if ends_early {
            host.peer.end_web_path();
        }
        let mut commands = vec![host.next_command_in(3 * WAIT).await, host.next_command().await];
        commands.sort_by_key(|command| command.fields["type"] == "send");
        assert_eq!(commands[0].fields["type"], "release-peer");
        let reset: Value = serde_json::from_str(commands[1].fields["data"].as_str().unwrap()).unwrap();
        assert_eq!((&reset["type"], &reset["nextSequence"]), (&json!("event-reset"), &json!(2)));
        assert_eq!(commands[1].fields["connection"], "client-webrtc");
        host.data("rpc", request("request-after", "/v1/missing"));
        assert_eq!(host.next_send().await.1["requestId"], "request-after");
        host.events.send(r#"{"type":"vault-changed"}"#.into()).unwrap();
        assert_eq!(host.next_send().await.1["sequence"], 2);
        assert_eq!(host.member(), host.session_member());
        assert!(host.hooks.closed.lock().unwrap().is_empty());
        host.peer.dispose().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_directly_after_the_sign_in_is_taken() {
    let (mut host, mut signal) = open("web-path-first-file").await;
    let mut device = Device::open(&host, &mut signal).await;
    device.sign_in(&mut host).await;
    device.send(LinkChannel::Files, &file_open(FILE_ID, 5));
    let ack = device.next(LinkChannel::Files).await;
    assert_eq!((&ack["type"], &ack["transferId"]), (&json!("file-ack"), &json!(FILE_ID)));
    host.peer.dispose().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_revoked_session_and_the_private_network_route_end_the_link() {
    let (host, _signal, mut device) = signed_in("web-path-revoked").await;
    host.peer.revoke_session(SESSION).await;
    device.closed().await;

    let (mut host, _signal, mut device) = signed_in("web-path-private").await;
    host.peer.end_web_path();
    device.closed().await;
    assert_eq!(host.next_command().await.fields["type"], "release-peer");
    host.peer.dispose().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_link_carries_small_files_and_refuses_large_ones() {
    let (host, _signal, mut device) = signed_in("web-path-files").await;
    device.send(LinkChannel::Rpc, &request("request-small", "/v1/file?size=5"));
    let open = device.next(LinkChannel::Files).await;
    assert_eq!((&open["type"], &open["size"]), (&json!("file-open"), &json!(5)));
    let ack = |through: u64| json!({ "version": 2, "type": "file-ack", "transferId": open["transferId"], "receivedThrough": through });
    device.send(LinkChannel::Files, &ack(0));
    let Payload::Binary(chunk) = device.next_payload(LinkChannel::Files).await else { panic!("a file chunk") };
    let FileChunk { bytes, .. } = decode_file_chunk(&chunk).unwrap();
    assert_eq!(bytes, b"xxxxx");
    device.send(LinkChannel::Files, &ack(5));
    assert_eq!(device.next(LinkChannel::Files).await["type"], "file-complete");
    assert_eq!(device.next(LinkChannel::Rpc).await["requestId"], "request-small");

    let size = FILE_BYTES_LIMIT + 1;
    device.send(LinkChannel::Rpc, &request("request-large", &format!("/v1/file?size={size}")));
    let refused = device.next(LinkChannel::Rpc).await;
    assert_eq!((&refused["error"]["status"], &refused["error"]["code"]), (&json!(413), &json!("file_too_large")));
    device.send(LinkChannel::Files, &file_open(FILE_ID, size));
    let refused = device.next(LinkChannel::Files).await;
    assert_eq!((&refused["type"], &refused["transferId"]), (&json!("file-cancel"), &json!(FILE_ID)));
    host.peer.dispose().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_page_gives_the_offer_to_the_host() {
    let (bridge, _commands, poster) = support::open_bridge().await;
    let (sender, mut events) = mpsc::unbounded_channel();
    bridge.on(Arc::new(move |event: &BridgeEvent| {
        let _ = sender.send(event.clone());
    }));
    let offer = json!({
        "type": "web-path-offer",
        "peerId": PEER,
        "connectionId": "connection-1",
        "pathId": "path-1",
        "token": "token-1",
        "expiresInMs": 30_000,
    });
    poster.post(offer, None);
    let event = tokio::time::timeout(WAIT, events.recv()).await.unwrap().unwrap();
    assert!(!format!("{event:?}").contains("token-1"));
    let BridgeEvent::WebPathOffer { peer_id, offer } = event else { panic!("an offer") };
    assert_eq!(
        (peer_id.as_str(), offer.connection_id.as_str(), offer.path_id.as_str()),
        (PEER, "connection-1", "path-1")
    );
    assert_eq!((offer.token.as_str(), offer.expires_in), ("token-1", Duration::from_secs(30)));
}
