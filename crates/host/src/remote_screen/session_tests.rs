//! How a remote screen session ends, so that a dead one never keeps one of the four slots.
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use codebot_team::auth::TeamRole;
use codebot_team::server::{Handler, HandlerFuture, HttpRequest, HttpResponse, LoopbackServer, listen_loopback};
use codebot_team::store::MemberSummary;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use super::{CapturedFrame, FrameSink, RemoteScreenGateway, ScreenPort, StreamGuard};
use crate::ports::BoxFuture;

#[derive(Default, Clone)]
struct Screen {
    wakes: Arc<AtomicUsize>,
    kept_on: Arc<AtomicUsize>,
}

struct KeptOn(Arc<AtomicUsize>);

impl Drop for KeptOn {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl ScreenPort for Screen {
    fn wake_display(&self) {
        self.wakes.fetch_add(1, Ordering::SeqCst);
    }
    fn keep_display_on(&self) -> StreamGuard {
        self.kept_on.fetch_add(1, Ordering::SeqCst);
        Box::new(KeptOn(Arc::clone(&self.kept_on)))
    }
    fn displays(&self) -> BoxFuture<'_, Vec<Value>> {
        Box::pin(async { vec![json!({ "id": "1", "label": "Main", "width": 1280, "height": 720, "primary": true })] })
    }
    fn screen_allowed(&self) -> bool {
        true
    }
    fn input_allowed(&self) -> bool {
        true
    }
    fn ask_permissions(&self) {}
    fn capture(&self, _display_id: String, _max_width: u32) -> BoxFuture<'_, Result<CapturedFrame, String>> {
        Box::pin(async { Ok(CapturedFrame { width: 2, height: 2, jpeg: vec![0xFF, 0xD8, 1, 2] }) })
    }
    fn stream(&self, _display_id: String, _max_width: u32, _fps: u32, sink: FrameSink) -> BoxFuture<'_, Result<StreamGuard, String>> {
        Box::pin(async move { Ok(Box::new(sink) as StreamGuard) })
    }
    fn clipboard_count(&self) -> BoxFuture<'_, i64> {
        Box::pin(async { 0 })
    }
    fn clipboard_text(&self) -> BoxFuture<'_, Option<String>> {
        Box::pin(async { None })
    }
    fn set_clipboard(&self, _text: String) -> BoxFuture<'_, Option<i64>> {
        Box::pin(async { None })
    }
    fn names(&self) -> (String, String) {
        ("Mac".into(), "me".into())
    }
    fn input(&self, _display_id: String, _input: Value) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
    fn confirm(&self, _who: String) -> BoxFuture<'_, bool> {
        Box::pin(async { true })
    }
}

struct Upgrades(Arc<RemoteScreenGateway>);

impl Handler for Upgrades {
    fn handle(&self, request: HttpRequest) -> HandlerFuture {
        let response = match super::stream_session_id(&request.target) {
            Some(id) => self.0.upgrade(id, &request.headers),
            None => HttpResponse::empty(404),
        };
        Box::pin(async move { response })
    }
}

type Socket = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

struct Host {
    gateway: Arc<RemoteScreenGateway>,
    server: LoopbackServer,
    screen: Screen,
}

impl Host {
    async fn new() -> Self {
        Self::with(super::LIMITS).await
    }

    /// The clock of the host, moved on in steps that are too short to look like sleep.
    fn pass(&self, start: u64, seconds: u64) {
        let mut at = self.gateway.swept_ms.load(std::sync::atomic::Ordering::SeqCst).max(start);
        while at < start + seconds * 1_000 {
            at = (at + 10_000).min(start + seconds * 1_000);
            self.gateway.sweep(at);
        }
    }

    async fn with(limits: super::Limits) -> Self {
        let mut gateway = RemoteScreenGateway::new("darwin", None);
        Arc::get_mut(&mut gateway).expect("a new gateway").limits = limits;
        let screen = Screen::default();
        gateway.set_port(Arc::new(screen.clone()));
        let server = listen_loopback(Arc::new(Upgrades(Arc::clone(&gateway))), None).await.expect("a server");
        Self { gateway, server, screen }
    }

    async fn open(&self, member: &str, device: &str) -> Result<String, super::ScreenError> {
        let member = MemberSummary {
            id: member.into(),
            username: member.into(),
            email: None,
            name: None,
            avatar_url: None,
            chat_color: None,
            role: TeamRole::Owner,
            created_at: "2026-01-02T03:04:05.000Z".into(),
            disabled: false,
        };
        let session = self.gateway.create_session(&member, device, Some("server".into()), "http://host").await?;
        Ok(session["id"].as_str().expect("an id").to_string())
    }

    async fn open_with(&self, member: &str, role: Option<TeamRole>) -> String {
        let who = super::Person { id: member, name: member.into(), role };
        let session = self.gateway.open_session(who, member, "server".into(), "http://host", None).await.expect("a slot");
        session["id"].as_str().expect("an id").to_string()
    }

    async fn watch(&self, id: &str, device: &str) -> Socket {
        let mut request = format!("ws://127.0.0.1:{}/v1/remote-screen/sessions/{id}/stream", self.server.port()).into_client_request().expect("a request");
        request.headers_mut().insert("X-CodeBot-WebRTC-Session", device.parse().expect("a header"));
        let (socket, _) = tokio_tungstenite::connect_async(request).await.expect("the stream socket");
        self.settle(|| self.gateway.sessions().get(id).is_some_and(|session| session.live.is_some())).await;
        socket
    }

    async fn settle(&self, done: impl Fn() -> bool) {
        for _ in 0..200 {
            if done() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the host did not get there in time");
    }

    async fn vanish(&self, id: &str, socket: Socket) {
        drop(socket);
        self.settle(|| self.gateway.sessions().get(id).is_none_or(|session| session.live.is_none())).await;
    }

    fn has(&self, id: &str) -> bool {
        self.gateway.sessions().contains_key(id)
    }
}

async fn closed_reason(socket: &mut Socket) -> String {
    loop {
        let message = tokio::time::timeout(Duration::from_secs(5), socket.next()).await.expect("a close in time");
        match message {
            Some(Ok(tokio_tungstenite::tungstenite::Message::Close(Some(frame)))) => return frame.reason.to_string(),
            Some(Ok(_)) => {}
            _ => return String::new(),
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn dropped_viewers_never_use_up_the_slots() {
    let host = Host::new().await;
    for round in 0..8 {
        let device = format!("device-{round}");
        let id = host.open("owner", &device).await.expect("a free slot");
        let socket = host.watch(&id, &device).await;
        host.vanish(&id, socket).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_computer_that_opens_again_replaces_its_own_session() {
    let host = Host::new().await;
    let mut before: Option<(String, Socket)> = None;
    for _ in 0..8 {
        let id = host.open("owner", "laptop").await.expect("a free slot");
        if let Some((old, mut socket)) = before.take() {
            assert!(!host.has(&old));
            assert_eq!(closed_reason(&mut socket).await, "viewer replaced");
        }
        let socket = host.watch(&id, "laptop").await;
        before = Some((id, socket));
    }
    for _ in 0..8 {
        host.open("owner", "phone").await.expect("an open that fails in the viewer");
    }
    assert_eq!(host.gateway.sessions().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_live_sessions_of_others_are_kept_when_the_host_is_full() {
    let host = Host::new().await;
    let mut live = Vec::new();
    for member in ["a", "b", "c", "d"] {
        let id = host.open(member, member).await.expect("a slot");
        live.push((host.watch(&id, member).await, id));
    }
    let refused = host.open("e", "e").await.expect_err("the host is full");
    assert_eq!((refused.status, refused.code), (429, Some("session_capacity_reached")));
    assert!(live.iter().all(|(_, id)| host.has(id)));
    let (socket, id) = live.pop().expect("one");
    host.vanish(&id, socket).await;
    host.open("e", "e").await.expect("the slot of the dropped viewer");
}

const SHORT: super::Limits = super::Limits {
    open: Duration::from_secs(60),
    reconnect: Duration::from_secs(15),
    silence: Duration::from_millis(600),
    probe: Duration::from_millis(100),
};

#[tokio::test(flavor = "multi_thread")]
async fn a_viewer_that_goes_silent_loses_its_slot_and_one_that_answers_keeps_it() {
    let host = Host::with(SHORT).await;
    let silent = host.open("owner", "asleep").await.expect("a slot");
    let mut gone = host.watch(&silent, "asleep").await;
    let answering = host.open("owner", "awake").await.expect("a slot");
    let mut socket = host.watch(&answering, "awake").await;
    let answers = tokio::spawn(async move {
        while let Some(Ok(message)) = socket.next().await {
            if message.to_text().is_ok_and(|text| text == r#"{"type":"alive"}"#) {
                socket.send(message).await.expect("an answer");
            }
        }
    });
    host.settle(|| !host.has(&silent)).await;
    tokio::time::sleep(SHORT.silence).await;
    assert!(host.has(&answering));
    assert_eq!(closed_reason(&mut gone).await, "session_expired");
    answers.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_without_a_stream_ends_in_time() {
    let host = Host::new().await;
    let unopened = host.open("owner", "a").await.expect("a slot");
    let dropped = host.open("owner", "b").await.expect("a slot");
    let socket = host.watch(&dropped, "b").await;
    host.vanish(&dropped, socket).await;
    let watched = host.open("owner", "c").await.expect("a slot");
    let _socket = host.watch(&watched, "c").await;
    let start = super::now_ms();
    host.pass(start, 10);
    assert!(host.has(&unopened) && host.has(&dropped));
    host.pass(start, 16);
    assert!(host.has(&unopened) && !host.has(&dropped));
    host.pass(start, 61);
    assert!(!host.has(&unopened) && host.has(&watched));
}

#[tokio::test(flavor = "multi_thread")]
async fn every_session_ends_when_the_computer_slept() {
    let host = Host::new().await;
    let id = host.open("owner", "laptop").await.expect("a slot");
    let mut socket = host.watch(&id, "laptop").await;
    host.gateway.sweep(super::now_ms() + 300_000);
    assert!(!host.has(&id));
    assert_eq!(closed_reason(&mut socket).await, "session_expired");
    let after = host.open("owner", "laptop").await.expect("a new session after the sleep");
    assert!(host.has(&after));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_person_who_loses_the_right_to_control_is_disconnected() {
    let host = Host::new().await;
    let owner = host.open_with("owner", Some(TeamRole::Owner)).await;
    let admin = host.open_with("admin", Some(TeamRole::Admin)).await;
    let member = host.open_with("member", Some(TeamRole::Member)).await;
    let test = host.open_with("setup", None).await;
    let mut watched = host.watch(&member, "member").await;
    let screen: &dyn crate::ports::RemoteScreen = host.gateway.as_ref();
    screen.access_changed("members");
    assert!([&owner, &admin, &member, &test].into_iter().all(|id| host.has(id)));
    screen.access_changed("admins");
    assert_eq!(closed_reason(&mut watched).await, "session_revoked");
    assert!(host.has(&owner) && host.has(&admin) && !host.has(&member));
    screen.access_changed("owner");
    assert!(host.has(&owner) && !host.has(&admin) && host.has(&test));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sleeping_display_is_turned_on_and_stays_on_while_somebody_watches() {
    let host = Host::new().await;
    let id = host.open("owner", "laptop").await.expect("a slot");
    let count = |of: &Arc<AtomicUsize>| of.load(Ordering::SeqCst);
    assert_eq!((count(&host.screen.wakes), count(&host.screen.kept_on)), (1, 0));
    let mut socket = host.watch(&id, "laptop").await;
    socket.send(r#"{"type":"hello"}"#.into()).await.expect("a hello");
    host.settle(|| count(&host.screen.kept_on) == 1).await;
    host.vanish(&id, socket).await;
    host.settle(|| count(&host.screen.kept_on) == 0).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_viewer_that_the_host_stopped_does_not_come_back_by_itself() {
    let host = Host::new().await;
    let id = host.open("owner", "laptop").await.expect("a slot");
    let mut socket = host.watch(&id, "laptop").await;
    let screen: &dyn crate::ports::RemoteScreen = host.gateway.as_ref();
    screen.stop_all().await.expect("stopped");
    assert_eq!(closed_reason(&mut socket).await, "session_revoked");
    let refused = host.open("owner", "laptop").await.expect_err("the viewer asks again by itself");
    assert_eq!((refused.status, refused.code), (403, None));
    host.open("another", "phone").await.expect("a person who did not control the computer");
    let earlier = super::now_ms() - super::STOP_HOLD.as_millis() as u64 - 1;
    host.gateway.stopped.noted.lock().expect("the notes").insert("owner".into(), earlier);
    host.open("owner", "laptop").await.expect("a new try later");
}
