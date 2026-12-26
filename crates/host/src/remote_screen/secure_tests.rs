use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use codebot_team::auth::TeamRole;
use codebot_team::server::{Handler, HandlerFuture, HttpRequest, HttpResponse, listen_loopback};
use codebot_team::store::MemberSummary;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use crate::ports::{BoxFuture, HostResult, LockedScreenAccess};
use crate::remote_screen::{CapturedFrame, FrameSink, InputAbilities, RemoteScreenGateway, ScreenPort, StreamGuard};

const NORMAL: u8 = 1;
const SECURE: u8 = 2;

#[derive(Default)]
struct Pc {
    secure: AtomicBool,
    installed: AtomicBool,
    no_monitor: AtomicBool,
    /// The lock screen part ends each try without a picture.
    gone: AtomicBool,
    part_off: AtomicBool,
    /// A port with its own text for a lock screen without a picture (the Mac).
    own_text: AtomicBool,
    normal_input: Mutex<Vec<Value>>,
    secure_input: Mutex<Vec<Value>>,
    attention: AtomicBool,
    clipboard: AtomicBool,
    no_screen: AtomicBool,
    no_input: AtomicBool,
}

/// The setting of a computer whose owner can turn it on from another computer.
struct Switch(Arc<Pc>);

impl LockedScreenAccess for Switch {
    fn active(&self) -> bool {
        self.0.installed.load(Ordering::SeqCst)
    }
    fn status(&self) -> BoxFuture<'_, HostResult<Value>> {
        let state = if self.active() { "on" } else { "off" };
        Box::pin(std::future::ready(Ok(json!({ "state": state, "platform": "darwin" }))))
    }
    fn set(&self, enabled: bool) -> BoxFuture<'_, HostResult<Value>> {
        self.0.installed.store(enabled, Ordering::SeqCst);
        self.status()
    }
}

/// A Mac whose lock screen is locked and not allowed yet.
fn mac() -> (Arc<Pc>, Arc<RemoteScreenGateway>) {
    let pc = Arc::new(Pc::default());
    pc.secure.store(true, Ordering::SeqCst);
    let access: Arc<dyn LockedScreenAccess> = Arc::new(Switch(Arc::clone(&pc)));
    let gateway = RemoteScreenGateway::new("darwin", Some(access));
    gateway.set_port(Arc::new(PcPort(Arc::clone(&pc))));
    (pc, gateway)
}

struct PcPort(Arc<Pc>);

fn picture(mark: u8) -> Arc<CapturedFrame> {
    Arc::new(CapturedFrame { width: 2, height: 2, jpeg: vec![0xFF, 0xD8, mark] })
}

fn repeated(mark: u8, sink: FrameSink) -> StreamGuard {
    let task = tokio::spawn(async move {
        while sink.send(Some(picture(mark))).is_ok() {
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    });
    struct Stop(tokio::task::JoinHandle<()>);
    impl Drop for Stop {
        fn drop(&mut self) {
            self.0.abort();
        }
    }
    Box::new(Stop(task))
}

impl ScreenPort for PcPort {
    fn displays(&self) -> BoxFuture<'_, Vec<Value>> {
        let found = if self.0.no_monitor.load(Ordering::SeqCst) { Vec::new() } else { vec![json!({ "id": "DISPLAY1", "label": "Display 1", "width": 2, "height": 2, "primary": true })] };
        Box::pin(std::future::ready(found))
    }
    fn screen_allowed(&self) -> bool {
        !self.0.no_screen.load(Ordering::SeqCst)
    }
    fn input_allowed(&self) -> bool {
        !self.0.no_input.load(Ordering::SeqCst)
    }
    fn secure_offer(&self) -> bool {
        !self.0.installed.load(Ordering::SeqCst)
    }
    fn ask_permissions(&self) {}
    fn screen_locked(&self) -> bool {
        self.0.secure.load(Ordering::SeqCst)
    }
    fn locked_message_for(&self, owner: bool) -> Option<String> {
        Some(if owner { "turn it on" } else { "only the owner" }.into())
    }
    fn lock_part_notice(&self) -> Option<String> {
        self.0.part_off.load(Ordering::SeqCst).then(|| "press Update".into())
    }
    fn secure_picture_missing(&self) -> Option<String> {
        self.0.own_text.load(Ordering::SeqCst).then(|| "the Mac gives none".into())
    }
    fn secure_screen(&self) -> bool {
        self.0.secure.load(Ordering::SeqCst) && self.0.installed.load(Ordering::SeqCst)
    }
    fn secure_frames(&self, _display_id: Option<String>, sink: FrameSink) -> BoxFuture<'_, Result<StreamGuard, String>> {
        let gone = self.0.gone.load(Ordering::SeqCst);
        Box::pin(async move { Ok(if gone { Box::new(()) as StreamGuard } else { repeated(SECURE, sink) }) })
    }
    fn secure_input(&self, input: Value) -> BoxFuture<'_, Result<(), String>> {
        self.0.secure_input.lock().unwrap().push(input);
        Box::pin(std::future::ready(Ok(())))
    }
    fn secure_attention(&self) -> BoxFuture<'_, Result<(), String>> {
        self.0.attention.store(true, Ordering::SeqCst);
        Box::pin(std::future::ready(Ok(())))
    }
    fn input_abilities(&self) -> InputAbilities {
        InputAbilities { secure_attention: true, ..InputAbilities::default() }
    }
    fn capture(&self, _display_id: String, _max_width: u32) -> BoxFuture<'_, Result<CapturedFrame, String>> {
        Box::pin(std::future::ready(Err("no".into())))
    }
    fn stream(&self, _display_id: String, _max_width: u32, _fps: u32, sink: FrameSink) -> BoxFuture<'_, Result<StreamGuard, String>> {
        Box::pin(async move { Ok(repeated(NORMAL, sink)) })
    }
    fn clipboard_count(&self) -> BoxFuture<'_, i64> {
        Box::pin(std::future::ready(0))
    }
    fn clipboard_text(&self) -> BoxFuture<'_, Option<String>> {
        Box::pin(std::future::ready(None))
    }
    fn set_clipboard(&self, _text: String) -> BoxFuture<'_, Option<i64>> {
        self.0.clipboard.store(true, Ordering::SeqCst);
        Box::pin(std::future::ready(Some(1)))
    }
    fn names(&self) -> (String, String) {
        ("PC".into(), "me".into())
    }
    fn input(&self, _display_id: String, input: Value) -> BoxFuture<'_, Result<(), String>> {
        self.0.normal_input.lock().unwrap().push(input);
        Box::pin(std::future::ready(Ok(())))
    }
    fn confirm(&self, _who: String) -> BoxFuture<'_, bool> {
        Box::pin(std::future::ready(true))
    }
}

struct Upgrades(Arc<RemoteScreenGateway>);

impl Handler for Upgrades {
    fn handle(&self, request: HttpRequest) -> HandlerFuture {
        let response = match super::super::stream_session_id(&request.target) {
            Some(id) => self.0.upgrade(id, &request.headers),
            None => HttpResponse::empty(404),
        };
        Box::pin(async move { response })
    }
}

type Socket = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

struct Viewer {
    socket: Socket,
    abilities: Option<Value>,
    _server: Box<dyn std::any::Any>,
}

enum Seen {
    Picture(u8),
    LockPart(Option<String>),
    Locked(bool, String),
}

impl Viewer {
    async fn connect(gateway: &Arc<RemoteScreenGateway>, member: Option<TeamRole>) -> Self {
        let session = match member {
            Some(role) => {
                let member = MemberSummary {
                    id: format!("{role:?}"),
                    username: "someone".into(),
                    email: None,
                    name: None,
                    avatar_url: None,
                    chat_color: None,
                    role,
                    created_at: "2026-01-02T03:04:05.000Z".into(),
                    disabled: false,
                };
                let who = super::super::Person { id: &member.id, name: "someone".into(), role: Some(member.role) };
                if role == TeamRole::Owner {
                    gateway.create_session(&member, "team-1", Some("server".into()), "http://host").await
                } else {
                    gateway.open_session(who, "team-1", "server".into(), "http://host", None).await
                }
            }
            None => gateway.create_local_test_session("team-1", "http://host").await,
        }
        .expect("a session");
        let id = session["id"].as_str().expect("an id").to_string();
        let server = listen_loopback(Arc::new(Upgrades(Arc::clone(gateway))), None).await.expect("a server");
        let mut request = format!("ws://127.0.0.1:{}/v1/remote-screen/sessions/{id}/stream", server.port()).into_client_request().expect("a request");
        request.headers_mut().insert("X-CodeBot-WebRTC-Session", "team-1".parse().expect("a header"));
        let (mut socket, _) = tokio_tungstenite::connect_async(request).await.expect("the stream socket");
        socket.send(Message::text(json!({ "type": "hello", "input": 2, "pointer": true }).to_string())).await.expect("hello");
        Self { socket, abilities: None, _server: Box::new(server) }
    }

    async fn next(&mut self) -> Seen {
        loop {
            match tokio::time::timeout(Duration::from_secs(5), self.socket.next()).await.expect("in time").expect("open").expect("a message") {
                Message::Binary(bytes) => {
                    let sequence = u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
                    self.say(json!({ "type": "ack", "sequence": sequence })).await;
                    return Seen::Picture(*bytes.last().expect("a byte"));
                }
                Message::Text(text) => {
                    let value: Value = serde_json::from_str(&text).expect("json");
                    match value["type"].as_str() {
                        Some("lockPart") => return Seen::LockPart(value["message"].as_str().map(str::to_string)),
                        Some("locked") => return Seen::Locked(value["locked"] == true, value["message"].as_str().unwrap_or_default().into()),
                        Some("input") => self.abilities = Some(value),
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }

    async fn say(&mut self, value: Value) {
        self.socket.send(Message::text(value.to_string())).await.expect("sent");
    }

    async fn picture_of(&mut self, mark: u8) -> bool {
        for _ in 0..40 {
            if matches!(self.next().await, Seen::Picture(found) if found == mark) {
                return true;
            }
        }
        false
    }
}

fn pc() -> (Arc<Pc>, Arc<RemoteScreenGateway>) {
    let pc = Arc::new(Pc::default());
    pc.installed.store(true, Ordering::SeqCst);
    let gateway = RemoteScreenGateway::new("win32", None);
    gateway.set_port(Arc::new(PcPort(Arc::clone(&pc))));
    (pc, gateway)
}

fn press() -> Value {
    json!({ "type": "key", "action": "down", "key": "a", "code": "KeyA", "modifiers": 0 })
}

async fn wait_for(reached: impl Fn() -> bool) -> bool {
    for _ in 0..60 {
        if reached() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

#[tokio::test(flavor = "multi_thread")]
async fn the_owner_sees_and_controls_the_lock_screen_on_the_same_connection() {
    let (pc, gateway) = pc();
    let mut viewer = Viewer::connect(&gateway, Some(TeamRole::Owner)).await;
    assert!(viewer.picture_of(NORMAL).await);
    viewer.say(press()).await;
    assert!(wait_for(|| pc.normal_input.lock().unwrap().len() == 1).await);

    pc.secure.store(true, Ordering::SeqCst);
    assert!(viewer.picture_of(SECURE).await);
    viewer.say(press()).await;
    assert!(wait_for(|| pc.secure_input.lock().unwrap().len() == 1).await);
    viewer.say(json!({ "type": "clipboard", "id": "v1", "part": 0, "last": true, "text": "secret" })).await;
    assert!(wait_for(|| pc.secure_input.lock().unwrap().contains(&json!({ "type": "text", "text": "secret" }))).await);
    assert!(!pc.clipboard.load(Ordering::SeqCst), "a paste on the lock screen does not go to the clipboard of the PC");

    pc.secure.store(false, Ordering::SeqCst);
    assert!(viewer.picture_of(NORMAL).await);
    viewer.say(press()).await;
    assert!(wait_for(|| pc.normal_input.lock().unwrap().len() == 2).await);
    assert_eq!(pc.secure_input.lock().unwrap().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn nobody_but_the_owner_gets_the_lock_screen() {
    for member in [Some(TeamRole::Admin), Some(TeamRole::Member), None] {
        let (pc, gateway) = pc();
        pc.secure.store(true, Ordering::SeqCst);
        let mut viewer = Viewer::connect(&gateway, member).await;
        match viewer.next().await {
            Seen::Locked(true, message) => assert_eq!(message, "only the owner"),
            _ => panic!("{member:?} got something else than the text"),
        }
        viewer.say(press()).await;
        viewer.say(json!({ "type": "key", "action": "secureAttention" })).await;
        assert!(tokio::time::timeout(Duration::from_millis(900), viewer.next()).await.is_err(), "{member:?} got a picture");
        assert!(pc.secure_input.lock().unwrap().is_empty(), "{member:?}");
        assert!(pc.normal_input.lock().unwrap().is_empty(), "{member:?}");
        assert!(!pc.attention.load(Ordering::SeqCst), "{member:?}");
        pc.secure.store(false, Ordering::SeqCst);
        assert!(viewer.picture_of(NORMAL).await);
        assert_eq!(viewer.abilities.expect("the abilities")["secureAttention"], false, "{member:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_owner_can_send_ctrl_alt_del() {
    let (pc, gateway) = pc();
    let mut viewer = Viewer::connect(&gateway, Some(TeamRole::Owner)).await;
    assert!(viewer.picture_of(NORMAL).await);
    assert_eq!(viewer.abilities.as_ref().expect("the abilities")["secureAttention"], true);
    viewer.say(json!({ "type": "key", "action": "secureAttention" })).await;
    assert!(wait_for(|| pc.attention.load(Ordering::SeqCst)).await);
    assert!(pc.normal_input.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn without_the_part_the_owner_gets_the_text_what_to_do() {
    let (pc, gateway) = pc();
    pc.installed.store(false, Ordering::SeqCst);
    pc.secure.store(true, Ordering::SeqCst);
    let mut viewer = Viewer::connect(&gateway, Some(TeamRole::Owner)).await;
    assert!(matches!(viewer.next().await, Seen::Locked(true, message) if message == "turn it on"));
    pc.installed.store(true, Ordering::SeqCst);
    assert!(matches!(viewer.next().await, Seen::Locked(false, _)), "the text goes away when the part works");
    assert!(viewer.picture_of(SECURE).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_owner_hears_that_the_part_is_off_before_a_prompt_shows() {
    let (pc, gateway) = pc();
    pc.part_off.store(true, Ordering::SeqCst);
    let mut viewer = Viewer::connect(&gateway, Some(TeamRole::Owner)).await;
    let mut told = None;
    for _ in 0..40 {
        if let Seen::LockPart(message) = viewer.next().await {
            told = Some(message);
            break;
        }
    }
    assert_eq!(told, Some(Some("press Update".to_string())));
    pc.part_off.store(false, Ordering::SeqCst);
    for _ in 0..200 {
        if matches!(viewer.next().await, Seen::LockPart(None)) {
            return;
        }
    }
    panic!("the notice stays");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_does_not_hear_about_the_part() {
    let (pc, gateway) = pc();
    pc.part_off.store(true, Ordering::SeqCst);
    let mut viewer = Viewer::connect(&gateway, Some(TeamRole::Member)).await;
    for _ in 0..20 {
        assert!(!matches!(viewer.next().await, Seen::LockPart(_)));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_lock_screen_needs_no_monitor() {
    let (pc, gateway) = pc();
    pc.no_monitor.store(true, Ordering::SeqCst);
    pc.secure.store(true, Ordering::SeqCst);
    let mut viewer = Viewer::connect(&gateway, Some(TeamRole::Owner)).await;
    assert!(viewer.picture_of(SECURE).await);
    viewer.say(press()).await;
    assert!(wait_for(|| pc.secure_input.lock().unwrap().len() == 1).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_stop_button_ends_the_pictures_of_the_lock_screen() {
    let (pc, gateway) = pc();
    pc.secure.store(true, Ordering::SeqCst);
    let mut viewer = Viewer::connect(&gateway, Some(TeamRole::Owner)).await;
    assert!(viewer.picture_of(SECURE).await);
    crate::ports::RemoteScreen::close_all_sessions(gateway.as_ref()).await.expect("closed");
    let closed = async {
        loop {
            match viewer.socket.next().await {
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return true,
                _ => {}
            }
        }
    };
    assert!(tokio::time::timeout(Duration::from_secs(5), closed).await.unwrap_or(false));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lock_screen_without_a_picture_gets_a_reason() {
    let (pc, gateway) = pc();
    pc.secure.store(true, Ordering::SeqCst);
    pc.gone.store(true, Ordering::SeqCst);
    let mut viewer = Viewer::connect(&gateway, Some(TeamRole::Owner)).await;
    let told = tokio::time::timeout(Duration::from_secs(15), viewer.next()).await.expect("a text in time");
    assert!(matches!(told, Seen::Locked(true, message) if message.contains("no picture of the lock screen")));
    pc.gone.store(false, Ordering::SeqCst);
    assert!(matches!(viewer.next().await, Seen::Locked(false, _)));
    assert!(viewer.picture_of(SECURE).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_computer_says_in_its_own_words_that_its_lock_screen_gives_no_picture() {
    let (pc, gateway) = pc();
    pc.secure.store(true, Ordering::SeqCst);
    pc.gone.store(true, Ordering::SeqCst);
    pc.own_text.store(true, Ordering::SeqCst);
    let mut viewer = Viewer::connect(&gateway, Some(TeamRole::Owner)).await;
    let told = tokio::time::timeout(Duration::from_secs(15), viewer.next()).await.expect("a text in time");
    assert!(matches!(told, Seen::Locked(true, message) if message == "the Mac gives none"));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_owner_allows_the_lock_screen_from_the_locked_page() {
    let (pc, gateway) = mac();
    let mut viewer = Viewer::connect(&gateway, Some(TeamRole::Owner)).await;
    assert!(matches!(viewer.next().await, Seen::Locked(true, message) if message == "turn it on"));
    viewer.say(json!({ "type": "allowLockedAccess" })).await;
    assert!(viewer.picture_of(SECURE).await);
    assert!(pc.installed.load(Ordering::SeqCst));
}

#[tokio::test(flavor = "multi_thread")]
async fn nobody_but_the_owner_allows_the_lock_screen() {
    for member in [Some(TeamRole::Admin), Some(TeamRole::Member), None] {
        let (pc, gateway) = mac();
        let mut viewer = Viewer::connect(&gateway, member).await;
        assert!(matches!(viewer.next().await, Seen::Locked(true, _)));
        viewer.say(json!({ "type": "allowLockedAccess" })).await;
        assert!(tokio::time::timeout(Duration::from_millis(600), viewer.next()).await.is_err(), "{member:?} got a picture");
        assert!(!pc.installed.load(Ordering::SeqCst), "{member:?}");
    }
}

#[tokio::test]
async fn it_is_not_allowed_from_afar_without_the_permissions() {
    let (pc, gateway) = mac();
    pc.no_input.store(true, Ordering::SeqCst);
    let refused = gateway.set_locked_access(true).await.expect_err("refused");
    assert!(refused.message.contains("Accessibility"), "{}", refused.message);
    pc.no_screen.store(true, Ordering::SeqCst);
    let refused = gateway.set_locked_access(true).await.expect_err("refused");
    assert!(refused.message.contains("Screen & System Audio Recording"), "{}", refused.message);
    assert!(!pc.installed.load(Ordering::SeqCst));
    let now = gateway.locked_access_value().await.expect("the state");
    assert_eq!(now, json!({ "state": "off", "platform": "darwin", "screenRecording": false, "accessibility": false }));
    pc.no_screen.store(false, Ordering::SeqCst);
    pc.no_input.store(false, Ordering::SeqCst);
    assert_eq!(gateway.set_locked_access(true).await.expect("on")["state"], "on");
    assert_eq!(gateway.set_locked_access(false).await.expect("off")["state"], "off");
}

#[tokio::test]
async fn a_windows_pc_does_not_change_its_part_from_afar() {
    let pc = Arc::new(Pc::default());
    let access: Arc<dyn LockedScreenAccess> = Arc::new(Switch(Arc::clone(&pc)));
    let gateway = RemoteScreenGateway::new("win32", Some(access));
    gateway.set_port(Arc::new(PcPort(Arc::clone(&pc))));
    assert!(gateway.set_locked_access(true).await.is_err());
    assert!(!pc.installed.load(Ordering::SeqCst));
}
