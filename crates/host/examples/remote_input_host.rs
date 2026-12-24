use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use codebot_host::ports::BoxFuture;
use codebot_host::remote_screen::{
    CapturedFrame, FrameSink, InputAbilities, PointerShape, PointerState, RemoteScreenGateway, ScreenPort, StreamGuard, VideoControl,
    VideoFrame, VideoOptions, VideoSink, VideoStream, handles_http, stream_session_id,
};
use codebot_team::auth::TeamRole;
use codebot_team::server::{Handler, HandlerFuture, HttpRequest, HttpResponse, listen_loopback};
use codebot_team::store::MemberSummary;
use serde_json::{Value, json};

const PICTURE_SIDE: u32 = 64;
const DISPLAY: (u32, u32) = (1280, 720);

#[derive(Default)]
struct Bits {
    bytes: Vec<u8>,
    filled: u8,
}

impl Bits {
    fn bit(&mut self, bit: bool) {
        if self.filled == 0 {
            self.bytes.push(0);
        }
        if bit && let Some(last) = self.bytes.last_mut() {
            *last |= 0x80 >> self.filled;
        }
        self.filled = (self.filled + 1) % 8;
    }

    fn bits(&mut self, value: u32, count: u8) {
        for index in (0..count).rev() {
            self.bit(value >> index & 1 == 1);
        }
    }

    fn unsigned(&mut self, value: u32) {
        let coded = value + 1;
        let length = 32 - coded.leading_zeros() as u8;
        self.bits(0, length - 1);
        self.bits(coded, length);
    }

    fn align(&mut self) {
        while self.filled != 0 {
            self.bit(false);
        }
    }

    fn end(mut self) -> Vec<u8> {
        self.bit(true);
        self.align();
        self.bytes
    }
}

fn unit(header: u8, payload: Vec<u8>) -> Vec<u8> {
    let mut bytes = vec![header];
    let mut zeros = 0;
    for byte in payload {
        if zeros >= 2 && byte <= 3 {
            bytes.push(3);
            zeros = 0;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        bytes.push(byte);
    }
    bytes
}

fn sequence_set() -> Vec<u8> {
    let mut bits = Bits::default();
    bits.bits(66, 8);
    bits.bits(0xC0, 8);
    bits.bits(30, 8);
    bits.unsigned(0);
    bits.unsigned(0);
    bits.unsigned(2);
    bits.unsigned(1);
    bits.bit(false);
    bits.unsigned(PICTURE_SIDE / 16 - 1);
    bits.unsigned(PICTURE_SIDE / 16 - 1);
    bits.bit(true);
    bits.bit(true);
    bits.bit(false);
    bits.bit(false);
    unit(0x67, bits.end())
}

fn picture_set() -> Vec<u8> {
    let mut bits = Bits::default();
    bits.unsigned(0);
    bits.unsigned(0);
    bits.bit(false);
    bits.bit(false);
    bits.unsigned(0);
    bits.unsigned(0);
    bits.unsigned(0);
    bits.bit(false);
    bits.bits(0, 2);
    bits.unsigned(0);
    bits.unsigned(0);
    bits.unsigned(0);
    bits.bit(true);
    bits.bit(false);
    bits.bit(false);
    unit(0x68, bits.end())
}

fn key_picture(number: u32, luma: u8) -> Vec<u8> {
    let mut bits = Bits::default();
    bits.unsigned(0);
    bits.unsigned(7);
    bits.unsigned(0);
    bits.bits(0, 4);
    bits.unsigned(number % 2);
    bits.bit(false);
    bits.bit(false);
    bits.unsigned(0);
    bits.unsigned(1);
    for _ in 0..(PICTURE_SIDE / 16) * (PICTURE_SIDE / 16) {
        bits.unsigned(25);
        bits.align();
        for _ in 0..256 {
            bits.bits(u32::from(luma), 8);
        }
        for _ in 0..128 {
            bits.bits(128, 8);
        }
    }
    let slice = unit(0x65, bits.end());
    let mut sample = (slice.len() as u32).to_be_bytes().to_vec();
    sample.extend(slice);
    sample
}

fn description() -> Vec<u8> {
    let (sequence, picture) = (sequence_set(), picture_set());
    let mut bytes = vec![1, sequence[1], sequence[2], sequence[3], 0xFF, 0xE1];
    bytes.extend((sequence.len() as u16).to_be_bytes());
    bytes.extend(sequence);
    bytes.push(1);
    bytes.extend((picture.len() as u16).to_be_bytes());
    bytes.extend(picture);
    bytes
}

struct Quiet;

impl VideoControl for Quiet {
    fn request_key_frame(&self) {}
    fn set_bitrate(&self, _kbps: u32) {}
}

struct FakeScreen {
    abilities: InputAbilities,
    inputs: Mutex<Vec<Value>>,
    released: AtomicU32,
    videos: Mutex<Vec<bool>>,
    pointer: Mutex<PointerState>,
}

fn arrow() -> PointerShape {
    let (width, height) = (12u32, 20u32);
    let mut rgba = Vec::with_capacity((width * height * 4) as usize);
    for row in 0..height {
        for column in 0..width {
            let inside = column * 2 <= row && row + column < 26;
            rgba.extend(if inside { [255, 255, 255, 255] } else { [0, 0, 0, 0] });
        }
    }
    PointerShape { width, height, hot_x: 0, hot_y: 0, display_width: DISPLAY.0, rgba, name: None }
}

impl ScreenPort for FakeScreen {
    fn displays(&self) -> BoxFuture<'_, Vec<Value>> {
        Box::pin(async { vec![json!({ "id": "1", "label": "Fake", "width": DISPLAY.0, "height": DISPLAY.1, "primary": true })] })
    }
    fn screen_allowed(&self) -> bool {
        true
    }
    fn input_allowed(&self) -> bool {
        true
    }
    fn ask_permissions(&self) {}
    fn capture(&self, _display_id: String, _max_width: u32) -> BoxFuture<'_, Result<CapturedFrame, String>> {
        Box::pin(async { Err("The fake screen has no JPEG capture.".to_string()) })
    }
    fn stream(&self, _display_id: String, _max_width: u32, _fps: u32, _sink: FrameSink) -> BoxFuture<'_, Result<StreamGuard, String>> {
        Box::pin(async { Err("The fake screen has no JPEG stream.".to_string()) })
    }
    fn video(&self, _display_id: String, options: VideoOptions, sink: VideoSink) -> BoxFuture<'_, Result<VideoStream, String>> {
        self.videos.lock().unwrap().push(options.show_pointer);
        let frames = sink.clone();
        tokio::spawn(async move {
            let description = Arc::new(description());
            let mut number = 0u32;
            loop {
                let luma = if number % 2 == 0 { 96 } else { 160 };
                let frame = VideoFrame { width: PICTURE_SIDE, height: PICTURE_SIDE, key: true, description: Some(Arc::clone(&description)), data: key_picture(number, luma) };
                if frames.send(frame).is_err() {
                    break;
                }
                number += 1;
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        });
        Box::pin(async move { Ok(VideoStream { guard: Box::new(sink), control: Arc::new(Quiet) }) })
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
        ("Fake".into(), "fake".into())
    }
    fn input(&self, _display_id: String, input: Value) -> BoxFuture<'_, Result<(), String>> {
        self.inputs.lock().unwrap().push(input);
        Box::pin(async { Ok(()) })
    }
    fn secure_attention(&self) -> BoxFuture<'_, Result<(), String>> {
        self.input(String::new(), json!({ "type": "key", "action": "secureAttention" }))
    }
    fn release_input(&self) {
        self.released.fetch_add(1, Ordering::SeqCst);
    }
    fn input_abilities(&self) -> InputAbilities {
        self.abilities
    }
    fn pointer(&self, _display_id: String) -> BoxFuture<'_, Option<PointerState>> {
        let state = self.pointer.lock().unwrap().clone();
        Box::pin(async move { Some(state) })
    }
    fn confirm(&self, _who: String) -> BoxFuture<'_, bool> {
        Box::pin(async { true })
    }
}

struct Server {
    gateway: Arc<RemoteScreenGateway>,
    screen: Arc<FakeScreen>,
    computers: Mutex<Vec<(String, String)>>,
}

fn json_response(value: &Value) -> HttpResponse {
    HttpResponse { status: 200, headers: vec![("content-type".into(), "application/json".into())], body: value.to_string().into_bytes(), accept: None }
}

impl Server {
    fn set_pointer(&self, request: &HttpRequest) -> HttpResponse {
        let Some(given) = request.body.as_deref().and_then(|bytes| serde_json::from_slice::<Value>(bytes).ok()) else { return HttpResponse::empty(400) };
        let mut pointer = self.screen.pointer.lock().unwrap();
        if let Some(x) = given.get("x").and_then(Value::as_f64) {
            pointer.x = x;
        }
        if let Some(y) = given.get("y").and_then(Value::as_f64) {
            pointer.y = y;
        }
        if let Some(visible) = given.get("visible").and_then(Value::as_bool) {
            pointer.visible = visible;
        }
        if let Some(name) = given.get("shape").and_then(Value::as_str) {
            pointer.shape_number += 1;
            pointer.shape = Some(Arc::new(if name == "arrow" { arrow() } else { PointerShape { name: Some(name.to_string()), rgba: Vec::new(), ..arrow() } }));
        }
        json_response(&json!({ "shape": pointer.shape_number }))
    }
}

impl Handler for Server {
    fn handle(&self, request: HttpRequest) -> HandlerFuture {
        let path = request.target.split('?').next().unwrap_or_default().to_string();
        let response = if request.upgrade {
            match stream_session_id(&path) {
                Some(id) => {
                    let mut headers = request.headers.clone();
                    if let Some((_, computer)) = self.computers.lock().unwrap().iter().find(|(session, _)| session == id) {
                        headers.push(("x-codebot-webrtc-session".into(), computer.clone()));
                    }
                    self.gateway.upgrade(id, &headers)
                }
                None => HttpResponse::refused_upgrade(404),
            }
        } else if path == "/inputs" {
            json_response(&json!({
                "inputs": *self.screen.inputs.lock().unwrap(),
                "released": self.screen.released.load(Ordering::SeqCst),
                "videos": *self.screen.videos.lock().unwrap(),
            }))
        } else if path == "/reset" {
            self.screen.inputs.lock().unwrap().clear();
            json_response(&json!({}))
        } else if path == "/pointer" {
            self.set_pointer(&request)
        } else if handles_http(&path) {
            self.gateway.http(&request, &path)
        } else {
            HttpResponse::empty(404)
        };
        Box::pin(async move { response })
    }
}

fn argument(name: &str) -> Option<String> {
    let mut arguments = std::env::args().skip(1);
    while let Some(argument) = arguments.next() {
        if argument == name {
            return arguments.next();
        }
    }
    None
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> Result<(), String> {
    let able = argument("--abilities").as_deref() != Some("none");
    let platform = argument("--platform").unwrap_or_else(|| "win32".into());
    let sessions: usize = argument("--sessions").and_then(|value| value.parse().ok()).unwrap_or(1);
    let seconds: u64 = argument("--seconds").and_then(|value| value.parse().ok()).unwrap_or(120);
    let abilities = InputAbilities {
        pointer: able,
        move_by: able,
        extra_buttons: able,
        wheel_steps: able,
        pinch: able && platform == "darwin",
        secure_attention: able && argument("--secure-attention").is_some(),
    };
    let screen = Arc::new(FakeScreen {
        abilities,
        inputs: Mutex::default(),
        released: AtomicU32::new(0),
        videos: Mutex::default(),
        pointer: Mutex::new(PointerState { visible: true, x: 0.5, y: 0.5, shape_number: 1, shape: Some(Arc::new(arrow())) }),
    });
    let gateway = RemoteScreenGateway::new(&platform, None);
    gateway.set_port(Arc::clone(&screen) as Arc<dyn ScreenPort>);
    let host = Arc::new(Server { gateway: Arc::clone(&gateway), screen, computers: Mutex::default() });
    let server = listen_loopback(Arc::clone(&host) as Arc<dyn Handler>, None).await.map_err(|error| error.to_string())?;
    let port = server.port();
    let member = MemberSummary {
        id: "m1".into(),
        username: "owner".into(),
        email: None,
        name: None,
        avatar_url: None,
        chat_color: None,
        role: TeamRole::Owner,
        created_at: "2026-01-02T03:04:05.000Z".into(),
        disabled: false,
    };
    let mut ready = Vec::new();
    for number in 1..=sessions {
        let computer = format!("team-{number}");
        let session = gateway
            .create_session(&member, &computer, Some("server".into()), &format!("http://127.0.0.1:{port}"))
            .await
            .map_err(|error| error.message)?;
        let id = session["id"].as_str().unwrap_or_default().to_string();
        host.computers.lock().unwrap().push((id, computer));
        ready.push(json!({ "viewer": session["viewerUrl"], "grant": session["viewerGrant"], "id": session["id"] }));
    }
    println!("READY {}", json!({ "port": port, "sessions": ready }));
    tokio::time::sleep(Duration::from_secs(seconds)).await;
    Ok(())
}
