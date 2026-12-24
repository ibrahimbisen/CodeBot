//! The computer that shares its screen hears who controls it, and it ends the control of a person who lost the right.
use std::sync::{Arc, Mutex};
use std::time::Duration;

use codebot_app_services::AppServices;
use codebot_host::app::open_team_store;
use codebot_host::ports::{BoxFuture, LocalTeamApi, NoBrowser, NoMemberStores};
use codebot_host::remote_screen::{CapturedFrame, FrameSink, RemoteScreenGateway, ScreenPort, StreamGuard, stream_session_id};
use codebot_host::rpc;
use codebot_host::service::{HostConfig, HostOptions, HostPorts, HostService, StatusListener};
use codebot_team::auth::TeamRole;
use codebot_team::server::{Handler, HandlerFuture, HttpRequest, HttpResponse, LoopbackServer, listen_loopback};
use codebot_team::store::MemberSummary;
use codebot_team::webrtc_adapter::{HttpCodecOptions, team_http_codec};
use futures_util::StreamExt;
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

#[derive(Default)]
struct Screen {
    asked: Mutex<Vec<String>>,
}

impl ScreenPort for Screen {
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
    fn confirm(&self, who: String) -> BoxFuture<'_, bool> {
        self.asked.lock().unwrap().push(who);
        Box::pin(async { false })
    }
}

struct Upgrades(Arc<RemoteScreenGateway>);

impl Handler for Upgrades {
    fn handle(&self, request: HttpRequest) -> HandlerFuture {
        let response = match stream_session_id(&request.target) {
            Some(id) => self.0.upgrade(id, &request.headers),
            None => HttpResponse::empty(404),
        };
        Box::pin(async move { response })
    }
}

type Socket = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

struct Host {
    _dir: tempfile::TempDir,
    gateway: Arc<RemoteScreenGateway>,
    screen: Arc<Screen>,
    service: Arc<HostService>,
    server: LoopbackServer,
    events: Arc<Mutex<Vec<(String, Value)>>>,
    active: Arc<Mutex<Value>>,
}

impl Host {
    async fn new() -> Self {
        let dir = tempfile::tempdir().expect("a folder");
        let services = AppServices::not_ready();
        let events = Arc::new(Mutex::new(Vec::new()));
        let heard = Arc::clone(&events);
        services
            .host_events()
            .subscribe(move |name, args| {
                if name.starts_with("remoteControl") {
                    heard.lock().unwrap().push((name.to_string(), args.get(0).cloned().unwrap_or(Value::Null)));
                }
            })
            .keep();
        let active = Arc::new(Mutex::new(Value::Null));
        let last = Arc::clone(&active);
        let on_status: StatusListener = Arc::new(move |status| *last.lock().unwrap() = status["remoteDesktopActiveSessions"].clone());
        let gateway = RemoteScreenGateway::new("darwin", None);
        let service = HostService::new(HostConfig {
            store: open_team_store(dir.path()),
            services,
            policy: Some(codebot_host::remote_control::policy_store(dir.path())),
            ports: HostPorts {
                screen: gateway.clone(),
                api: Arc::new(LocalTeamApi::default()),
                webrtc: None,
                browser: Arc::new(NoBrowser),
                locked: None,
                members: Arc::new(NoMemberStores),
            },
            options: HostOptions::default(),
            on_status: Some(on_status),
        });
        let screen = Arc::new(Screen::default());
        gateway.set_port(screen.clone());
        gateway.attach(&service);
        let server = listen_loopback(Arc::new(Upgrades(Arc::clone(&gateway))), None).await.expect("a server");
        Self { _dir: dir, gateway, screen, service, server, events, active }
    }

    async fn allow(&self, access: &str) {
        rpc::handle(&self.service, "host:set-remote-control-policy", &json!({ "access": access, "askOnHost": false })).await.expect("saved");
    }

    async fn watch(&self, device: &str) -> Socket {
        let member = person("Ada", TeamRole::Admin);
        let session = self.gateway.create_session(&member, device, Some("server".into()), "http://host").await.expect("a session");
        let id = session["id"].as_str().expect("an id");
        let mut request = format!("ws://127.0.0.1:{}/v1/remote-screen/sessions/{id}/stream", self.server.port()).into_client_request().expect("a request");
        request.headers_mut().insert("X-CodeBot-WebRTC-Session", device.parse().expect("a header"));
        let (socket, _) = tokio_tungstenite::connect_async(request).await.expect("the stream socket");
        self.settle(|| self.sessions() == json!(1)).await;
        socket
    }

    fn sessions(&self) -> Value {
        self.active.lock().unwrap().clone()
    }

    fn heard(&self, name: &str) -> Vec<Value> {
        self.events.lock().unwrap().iter().filter(|(event, _)| event == name).map(|(_, value)| value.clone()).collect()
    }

    async fn settle(&self, done: impl Fn() -> bool) {
        for _ in 0..300 {
            if done() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the host did not get there in time: {:?} {}", self.events.lock().unwrap(), self.sessions());
    }
}

fn person(name: &str, role: TeamRole) -> MemberSummary {
    MemberSummary {
        id: name.into(),
        username: format!("{}@example.test", name.to_lowercase()),
        email: None,
        name: Some(name.into()),
        avatar_url: None,
        chat_color: None,
        role,
        created_at: "2026-01-02T03:04:05.000Z".into(),
        disabled: false,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_question_at_the_computer_is_for_other_people_only() {
    let host = Host::new().await;
    let policy = json!({ "access": "admins", "askOnHost": true });
    rpc::handle(&host.service, "host:set-remote-control-policy", &policy).await.expect("saved");
    let gateway = &host.gateway;
    let open = |member: MemberSummary| async move { gateway.create_session(&member, "laptop", Some("server".into()), "http://host").await.is_ok() };
    assert!(!open(person("Ada", TeamRole::Admin)).await, "nobody at the computer allowed it");
    assert!(open(person("Owen", TeamRole::Owner)).await);
    assert_eq!(*host.screen.asked.lock().unwrap(), ["Ada"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_computer_hears_who_controls_it_and_shows_the_number_of_sessions() {
    let host = Host::new().await;
    host.allow("admins").await;
    let socket = host.watch("laptop").await;
    host.settle(|| host.heard("remoteControlStarted") == [json!("Ada")]).await;
    assert_eq!(host.heard("remoteControlChanged"), [json!(["Ada"])]);
    drop(socket);
    host.settle(|| host.sessions() == json!(0)).await;
    assert_eq!(host.heard("remoteControlChanged").last(), Some(&json!([])));
    let _again = host.watch("laptop").await;
    host.settle(|| host.heard("remoteControlChanged").last() == Some(&json!(["Ada"]))).await;
    assert_eq!(host.heard("remoteControlStarted"), [json!("Ada")], "a viewer that connects again soon is not announced again");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_person_who_may_no_longer_control_the_computer_is_disconnected() {
    let host = Host::new().await;
    host.allow("admins").await;
    let mut socket = host.watch("laptop").await;
    host.allow("members").await;
    assert_eq!(host.sessions(), json!(1));
    host.allow("owner").await;
    let reason = loop {
        match tokio::time::timeout(Duration::from_secs(5), socket.next()).await.expect("a close in time") {
            Some(Ok(Message::Close(Some(frame)))) => break frame.reason.to_string(),
            Some(Ok(_)) => {}
            other => panic!("the stream ended without a reason: {other:?}"),
        }
    };
    assert_eq!(reason, "session_revoked");
    host.settle(|| host.sessions() == json!(0)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_remote_control_is_an_answer_that_each_client_can_read() {
    let host = Host::new().await;
    let policy = json!({ "access": "admins", "askOnHost": true });
    rpc::handle(&host.service, "host:set-remote-control-policy", &policy).await.expect("saved");
    let role = host.gateway.require_control_role(&person("Mia", TeamRole::Member)).expect_err("a member may not");
    let admin = person("Ada", TeamRole::Admin);
    let declined = host.gateway.create_session(&admin, "laptop", Some("server".into()), "http://host").await.expect_err("nobody allowed it");
    for error in [role, declined] {
        for protocol in [1, 3, 4, 8, 10] {
            let codec = team_http_codec(Some(protocol));
            let sent = codec.encode_response("POST", "/v1/remote-screen/sessions", error.status, &error.body(), &HttpCodecOptions::default());
            let read: Value = serde_json::from_str(&sent.expect("the protocol knows this answer")).expect("JSON");
            assert_eq!((error.status, &read["error"]), (403, &json!(error.message)));
        }
    }
}
