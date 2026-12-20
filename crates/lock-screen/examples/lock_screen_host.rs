#[cfg(windows)]
fn main() -> std::process::ExitCode {
    check::main()
}

#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
mod check {
    use std::path::PathBuf;
    use std::process::ExitCode;
    use std::sync::{Arc, OnceLock};
    use std::time::{Duration, Instant};

    use codebot_host::ports::{BoxFuture, RemoteScreen};
    use codebot_host::remote_screen::{CapturedFrame, FrameSink, InputAbilities, RemoteScreenGateway, ScreenPort, StreamGuard, stream_session_id};
    use codebot_lock_screen::State;
    use codebot_lock_screen::host::{SecureScreen, Setup};
    use codebot_screen_windows::event::event_of;
    use codebot_screen_windows::{Desktop, Input, capture_jpeg, desktop_state, make_dpi_aware, monitors};
    use codebot_team::auth::TeamRole;
    use codebot_team::server::{Handler, HandlerFuture, HttpRequest, HttpResponse, listen_loopback};
    use codebot_team::store::MemberSummary;
    use futures_util::{SinkExt, StreamExt};
    use serde_json::{Value, json};
    use tokio_tungstenite::tungstenite::Message;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;

    struct Pc {
        setup: Setup,
        secure: Arc<SecureScreen>,
        input: Arc<Input>,
    }

    impl ScreenPort for Pc {
        fn displays(&self) -> BoxFuture<'_, Vec<Value>> {
            let found = monitors().iter().map(|one| json!({ "id": one.id, "label": one.label, "width": one.rect.width, "height": one.rect.height, "primary": one.primary })).collect();
            Box::pin(std::future::ready(found))
        }
        fn screen_allowed(&self) -> bool {
            true
        }
        fn input_allowed(&self) -> bool {
            true
        }
        fn ask_permissions(&self) {}
        fn screen_locked(&self) -> bool {
            desktop_state() != Desktop::Normal
        }
        fn secure_screen(&self) -> bool {
            self.setup.now() == State::On && self.screen_locked()
        }
        fn secure_frames(&self, display_id: Option<String>, sink: FrameSink) -> BoxFuture<'_, Result<StreamGuard, String>> {
            let secure = Arc::clone(&self.secure);
            Box::pin(async move { tokio::task::spawn_blocking(move || secure.frames(display_id.as_deref(), sink)).await.map_err(|error| error.to_string())? })
        }
        fn secure_input(&self, input: Value) -> BoxFuture<'_, Result<(), String>> {
            let secure = Arc::clone(&self.secure);
            Box::pin(async move { tokio::task::spawn_blocking(move || secure.input(&input)).await.map_err(|error| error.to_string())? })
        }
        fn secure_attention(&self) -> BoxFuture<'_, Result<(), String>> {
            let secure = Arc::clone(&self.secure);
            Box::pin(async move { tokio::task::spawn_blocking(move || secure.attention()).await.map_err(|error| error.to_string())? })
        }
        fn input_abilities(&self) -> InputAbilities {
            InputAbilities { secure_attention: self.setup.now() == State::On, ..InputAbilities::default() }
        }
        fn capture(&self, display_id: String, max_width: u32) -> BoxFuture<'_, Result<CapturedFrame, String>> {
            Box::pin(async move {
                let frame = tokio::task::spawn_blocking(move || capture_jpeg(&display_id, max_width)).await.map_err(|error| error.to_string())??;
                Ok(CapturedFrame { width: frame.width, height: frame.height, jpeg: frame.jpeg })
            })
        }
        fn stream(&self, _display_id: String, _max_width: u32, _fps: u32, _sink: FrameSink) -> BoxFuture<'_, Result<StreamGuard, String>> {
            Box::pin(std::future::ready(Err("frame by frame".into())))
        }
        fn clipboard_count(&self) -> BoxFuture<'_, i64> {
            Box::pin(std::future::ready(0))
        }
        fn clipboard_text(&self) -> BoxFuture<'_, Option<String>> {
            Box::pin(std::future::ready(None))
        }
        fn set_clipboard(&self, _text: String) -> BoxFuture<'_, Option<i64>> {
            Box::pin(std::future::ready(None))
        }
        fn names(&self) -> (String, String) {
            ("PC".into(), "me".into())
        }
        fn input(&self, display_id: String, value: Value) -> BoxFuture<'_, Result<(), String>> {
            if let (Some(one), Some(event)) = (monitors().into_iter().find(|one| one.id == display_id), event_of(&value)) {
                self.input.play(one.rect, &event);
            }
            Box::pin(std::future::ready(Ok(())))
        }
        fn release_input(&self) {
            self.input.release_all();
            self.secure.release();
        }
        fn confirm(&self, _who: String) -> BoxFuture<'_, bool> {
            Box::pin(std::future::ready(true))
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

    struct Viewer {
        socket: Socket,
        pictures: usize,
        last: Vec<u8>,
        closed: bool,
    }

    impl Viewer {
        async fn say(&mut self, value: Value) {
            let _ = self.socket.send(Message::text(value.to_string())).await;
        }

        async fn look(&mut self, time: Duration, mut enough: impl FnMut(&Self) -> bool) -> bool {
            let until = tokio::time::Instant::now() + time;
            while !enough(self) {
                match tokio::time::timeout_at(until.min(tokio::time::Instant::now() + Duration::from_millis(200)), self.socket.next()).await {
                    Ok(Some(Ok(Message::Binary(bytes)))) => {
                        let sequence = u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
                        self.say(json!({ "type": "ack", "sequence": sequence })).await;
                        self.pictures += 1;
                        self.last = bytes[12..].to_vec();
                    }
                    Ok(Some(Ok(Message::Text(text)))) => println!("REPORT told {text}"),
                    Ok(Some(Ok(Message::Close(_))) | Some(Err(_)) | None) => {
                        self.closed = true;
                        return enough(self);
                    }
                    Ok(Some(Ok(_))) => {}
                    Err(_) if tokio::time::Instant::now() >= until => return enough(self),
                    Err(_) => {}
                }
            }
            true
        }

        async fn pictures(&mut self, name: &str, folder: &std::path::Path) -> bool {
            let (before, start) = (self.pictures, Instant::now());
            let seen = self.look(Duration::from_secs(10), |viewer| viewer.pictures > before).await;
            println!("REPORT viewer {name}: first picture {seen} after {} ms", start.elapsed().as_millis());
            self.look(Duration::from_secs(2), |_| false).await;
            let _ = std::fs::write(folder.join(format!("viewer-{name}.jpg")), &self.last);
            seen
        }

        async fn press(&mut self, key: &str, code: &str) {
            for action in ["down", "up"] {
                self.say(json!({ "type": "key", "action": action, "key": key, "code": code, "modifiers": 0 })).await;
            }
        }
    }

    async fn run(folder: PathBuf) -> bool {
        let gateway = RemoteScreenGateway::new("win32", None);
        let stopping: Arc<OnceLock<Arc<RemoteScreenGateway>>> = Arc::default();
        let _ = stopping.set(Arc::clone(&gateway));
        let runtime = tokio::runtime::Handle::current();
        let setup = Setup::default();
        println!("REPORT the part is {:?}", setup.refresh());
        let stop = Arc::new(move || {
            println!("REPORT the sign was clicked");
            if let Some(gateway) = stopping.get().cloned() {
                runtime.spawn(async move {
                    let _ = gateway.close_all_sessions().await;
                });
            }
        });
        gateway.set_port(Arc::new(Pc { setup, secure: Arc::new(SecureScreen::new(stop)), input: Arc::new(Input::new()) }));
        let owner = MemberSummary {
            id: "owner".into(),
            username: "owner".into(),
            email: None,
            name: None,
            avatar_url: None,
            chat_color: None,
            role: TeamRole::Owner,
            created_at: "2026-01-02T03:04:05.000Z".into(),
            disabled: false,
        };
        let session = gateway.create_session(&owner, "team-1", Some("server".into()), "http://host").await.expect("a session");
        let id = session["id"].as_str().expect("an id").to_string();
        let server = listen_loopback(Arc::new(Upgrades(Arc::clone(&gateway))), None).await.expect("a server");
        let mut request = format!("ws://127.0.0.1:{}/v1/remote-screen/sessions/{id}/stream", server.port()).into_client_request().expect("a request");
        request.headers_mut().insert("X-CodeBot-WebRTC-Session", "team-1".parse().expect("a header"));
        let (socket, _) = tokio_tungstenite::connect_async(request).await.expect("the stream socket");
        let mut viewer = Viewer { socket, pictures: 0, last: Vec::new(), closed: false };
        viewer.say(json!({ "type": "hello", "input": 2, "pointer": true })).await;
        let mut good = viewer.pictures("normal", &folder).await;

        let _ = std::process::Command::new("rundll32.exe").args(["user32.dll,LockWorkStation"]).status();
        good &= viewer.look(Duration::from_secs(10), |_| desktop_state() == Desktop::Locked).await;
        good &= viewer.pictures("locked", &folder).await;
        viewer.say(json!({ "type": "key", "action": "secureAttention" })).await;
        good &= viewer.pictures("password-field", &folder).await;
        let password = std::env::var("PROBE_PASSWORD").unwrap_or_default();
        viewer.say(json!({ "type": "clipboard", "id": "v1", "part": 0, "last": true, "text": password })).await;
        viewer.look(Duration::from_secs(1), |_| false).await;
        viewer.press("Enter", "Enter").await;
        let unlocked = viewer.look(Duration::from_secs(20), |_| desktop_state() == Desktop::Normal).await;
        println!("REPORT viewer unlocked the PC: {unlocked}");
        good &= unlocked;
        good &= viewer.pictures("unlocked", &folder).await && !viewer.closed;

        viewer.say(json!({ "type": "key", "action": "secureAttention" })).await;
        good &= viewer.look(Duration::from_secs(10), |_| desktop_state() != Desktop::Normal).await;
        good &= viewer.pictures("ctrl-alt-del", &folder).await;
        for action in ["move", "down", "up"] {
            viewer.say(json!({ "type": "pointer", "action": action, "x": 0.5, "y": 0.01, "button": "left", "modifiers": 0 })).await;
        }
        let stopped = viewer.look(Duration::from_secs(10), |viewer| viewer.closed).await;
        println!("REPORT a click on the sign ended the session: {stopped}");
        good && stopped
    }

    pub fn main() -> ExitCode {
        make_dpi_aware();
        let folder = PathBuf::from(std::env::args().nth(1).unwrap_or_default());
        let good = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("a runtime").block_on(run(folder));
        println!("REPORT viewer test: {good}");
        if good { ExitCode::SUCCESS } else { ExitCode::from(1) }
    }
}
