use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc};

use super::{FrameOut, MAX_SIGNAL_BYTES, MAX_STREAM_RESTARTS, RemoteScreenGateway, ScreenPort, StreamGuard};
use crate::texts::text;

pub const AUTO_FRAME_RATE: u32 = 60;
pub const AUTO_MAX_WIDTH: u32 = 2_560;
const LARGEST_WIDTH: u32 = 4_096;
const SMALLEST_WIDTH: u32 = 320;
const AUTO_START_KBPS: u32 = 16_000;
const AUTO_MAX_KBPS: u32 = 40_000;
const SMALLEST_KBPS: u32 = 1_500;
const LARGEST_KBPS: u32 = 150_000;
const FRAMES_IN_FLIGHT: u32 = 5;
/// The most frames that the round trip of a long path can hold (one second at 60 frames a second).
const ROUND_TRIP_FRAMES: u32 = 60;
/// The frames that can wait for their answer on a long path, more than the round trip holds.
const ROUND_TRIP_SPARE: u32 = 3;
const ROOM_PATIENCE: Duration = Duration::from_millis(120);
const BACKLOG: usize = 3;
const FIRST_FRAME_PATIENCE: Duration = Duration::from_secs(6);
const HEADER_BYTES: usize = 16;
const DELAY_MARGIN: Duration = Duration::from_millis(45);

const TRACK_PATIENCE: Duration = Duration::from_secs(1);
const TRACK_BACKLOG: usize = 30;
const TRACK_FRAMES: u32 = 18;
const TRACK_SMALLEST_KBPS: u32 = 600;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Lane {
    pub track_kbps: Option<u32>,
    pub full: bool,
}

impl Lane {
    pub fn from_message(value: &Value) -> Self {
        let track = value.get("lane").and_then(Value::as_str) == Some("track");
        let kbps = value.get("kbps").and_then(Value::as_u64).and_then(|kbps| u32::try_from(kbps).ok());
        let full = track && value.get("full").and_then(Value::as_bool) == Some(true);
        Self { track_kbps: kbps.filter(|kbps| track && *kbps > 0), full }
    }
}

pub struct VideoOptions {
    pub max_width: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub show_pointer: bool,
}

pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    pub key: bool,
    pub description: Option<Arc<Vec<u8>>>,
    pub data: Vec<u8>,
}

pub type VideoSink = mpsc::UnboundedSender<VideoFrame>;

pub trait VideoControl: Send + Sync {
    fn hold(&self, held: bool) -> bool {
        let _ = held;
        false
    }
    fn request_key_frame(&self);
    fn set_bitrate(&self, kbps: u32);
    fn description(&self) -> Option<String> {
        None
    }
}

pub struct VideoStream {
    pub guard: StreamGuard,
    pub control: Arc<dyn VideoControl>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct StreamChoice {
    pub video: bool,
    pub fps: u32,
    pub max_width: u32,
    pub bitrate_kbps: Option<u32>,
    pub pointer: bool,
}

impl StreamChoice {
    pub fn jpeg() -> Self {
        Self { video: false, fps: super::FRAME_RATE, max_width: super::MAX_FRAME_WIDTH, bitrate_kbps: None, pointer: false }
    }

    pub fn from_hello(value: &Value) -> Self {
        let video = value
            .get("video")
            .and_then(Value::as_array)
            .is_some_and(|codecs| codecs.iter().any(|codec| codec.as_str() == Some("h264")));
        if !video {
            return Self::jpeg();
        }
        let number = |name: &str| value.get(name).and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok());
        Self {
            video: true,
            fps: number("fps").map_or(AUTO_FRAME_RATE, |fps| fps.clamp(15, 60)),
            max_width: number("width").map_or(AUTO_MAX_WIDTH, |width| width.clamp(SMALLEST_WIDTH, LARGEST_WIDTH)),
            bitrate_kbps: number("bitrate").map(|kbps| kbps.clamp(SMALLEST_KBPS, LARGEST_KBPS)),
            pointer: false,
        }
    }
}

pub(super) fn encode_video_frame(sequence: u32, frame: &VideoFrame) -> Option<Vec<u8>> {
    let width = u16::try_from(frame.width).ok().filter(|w| *w > 0)?;
    let height = u16::try_from(frame.height).ok().filter(|h| *h > 0)?;
    let description = frame.description.as_deref().filter(|_| frame.key).map_or(&[][..], Vec::as_slice);
    let description_length = u16::try_from(description.len()).ok()?;
    let mut bytes = Vec::with_capacity(HEADER_BYTES + description.len() + frame.data.len());
    bytes.extend_from_slice(b"OBH1");
    bytes.extend_from_slice(&sequence.to_be_bytes());
    bytes.extend_from_slice(&width.to_be_bytes());
    bytes.extend_from_slice(&height.to_be_bytes());
    bytes.push(u8::from(frame.key));
    bytes.push(0);
    bytes.extend_from_slice(&description_length.to_be_bytes());
    bytes.extend_from_slice(description);
    bytes.extend_from_slice(&frame.data);
    Some(bytes)
}

pub(super) struct RateControl {
    current: u32,
    max: u32,
    base: Option<Duration>,
    calm: u32,
}

impl RateControl {
    pub fn new(choice: &StreamChoice) -> Self {
        let max = choice.bitrate_kbps.unwrap_or(AUTO_MAX_KBPS);
        Self { current: choice.bitrate_kbps.unwrap_or(AUTO_START_KBPS).min(max), max, base: None, calm: 0 }
    }

    pub fn current(&self) -> u32 {
        self.current
    }

    pub fn follow(&mut self, kbps: u32) -> Option<u32> {
        let next = kbps.clamp(TRACK_SMALLEST_KBPS.min(self.max), self.max);
        self.calm = 0;
        (std::mem::replace(&mut self.current, next) != next).then_some(next)
    }

    pub fn tick(&mut self, delays: &[Duration], dropped: u32) -> Option<u32> {
        if delays.is_empty() && dropped == 0 {
            return None;
        }
        let average = (!delays.is_empty()).then(|| delays.iter().sum::<Duration>() / delays.len() as u32);
        if let Some(average) = average {
            self.base = Some(self.base.map_or(average, |base| if average < base { average } else { base + (average - base) / 32 }));
        }
        let slow = average.zip(self.base).is_some_and(|(average, base)| average > base + DELAY_MARGIN);
        let before = self.current;
        if dropped > 0 || slow {
            self.calm = 0;
            self.current = (self.current * 7 / 10).max(SMALLEST_KBPS.min(self.max));
        } else {
            self.calm += 1;
            if self.calm >= 3 && self.current < self.max {
                self.current = (self.current + self.current / 6).min(self.max);
            }
        }
        (self.current != before).then_some(self.current)
    }
}

impl FrameOut {
    pub(super) fn tell_stream(&self, codec: &str, choice: &StreamChoice, bitrate_kbps: Option<u32>) {
        let mut message = json!({ "type": "stream", "codec": codec, "fps": choice.fps });
        if let Some(kbps) = bitrate_kbps {
            message["bitrate"] = kbps.into();
        }
        if let Some(path) = &self.path {
            message["path"] = Value::String(path.clone());
        }
        self.sender.send_text(message.to_string());
    }

    fn tell_encoder(&self, control: &Arc<dyn VideoControl>, told: &mut Option<String>) {
        let name = control.description();
        if name != *told {
            self.sender.send_text(json!({ "type": "encoder", "name": name.clone().unwrap_or_default() }).to_string());
            *told = name;
        }
    }

    fn send_video(&mut self, frame: &VideoFrame) -> bool {
        let next = self.sequence.wrapping_add(1).max(1);
        let Some(bytes) = encode_video_frame(next, frame) else { return true };
        self.acks.sent(next);
        if !self.sender.send_binary(bytes) {
            return false;
        }
        self.mark_connected();
        self.sequence = next;
        true
    }
}

pub(super) enum VideoEnd {
    Closed,
    Unavailable,
}

/// How many frames can wait for their answer. A path whose round trip holds fewer than [`FRAMES_IN_FLIGHT`] frames
/// at this frame rate keeps that fixed number: more frames on the way make the delay longer when the network is
/// full. A longer path gets the frames that its round trip holds and [`ROUND_TRIP_SPARE`] more. With the fixed
/// number only, a path of 100 ms held more frames than the limit at 60 frames a second: the host dropped frames,
/// asked for key frames and lowered the bitrate without a slow network.
pub(super) fn flight_window(round_trip: Option<Duration>, fps: u32) -> u32 {
    let held = round_trip.map_or(0, |time| (time.as_secs_f64() * f64::from(fps)).ceil() as u32);
    if held < FRAMES_IN_FLIGHT { FRAMES_IN_FLIGHT } else { held.min(ROUND_TRIP_FRAMES) + ROUND_TRIP_SPARE }
}

pub(super) fn track_window(round_trip: Option<Duration>, fps: u32) -> u32 {
    let held = round_trip.map_or(0, |time| (time.as_secs_f64() * f64::from(fps)).ceil() as u32);
    held.min(ROUND_TRIP_FRAMES) + TRACK_FRAMES
}

pub(super) async fn video_loop(
    gateway: &Arc<RemoteScreenGateway>,
    port: &Arc<dyn ScreenPort>,
    out: &mut FrameOut,
    choice: &StreamChoice,
    keys: &Notify,
) -> VideoEnd {
    let mut rate = RateControl::new(choice);
    let mut restarts = 0u32;
    let mut lanes = out.lane.clone();
    while out.sender.is_open() {
        if restarts >= MAX_STREAM_RESTARTS {
            return VideoEnd::Unavailable;
        }
        let Some(display) = gateway.display_id().await else {
            out.sender.close(1011, &text("error.remote.controlUnavailable"));
            return VideoEnd::Closed;
        };
        let (sink, mut frames) = mpsc::unbounded_channel();
        if let Some(kbps) = lanes.borrow_and_update().track_kbps {
            rate.follow(kbps);
        }
        let options = VideoOptions { max_width: choice.max_width, fps: choice.fps, bitrate_kbps: rate.current(), show_pointer: !choice.pointer };
        let Ok(stream) = port.video(display.clone(), options, sink).await else { return VideoEnd::Unavailable };
        out.tell_stream("h264", choice, Some(rate.current()));
        let control = Arc::clone(&stream.control);
        let mut encoder = None;
        out.tell_encoder(&control, &mut encoder);
        control.hold(out.lane.borrow().full);
        let mut need_key = true;
        let mut dropped = 0u32;
        let mut got = false;
        let mut told_late = false;
        let first_deadline = tokio::time::Instant::now() + FIRST_FRAME_PATIENCE;
        let mut check = tokio::time::interval(Duration::from_secs(1));
        let ended = loop {
            tokio::select! {
                frame = frames.recv() => {
                    let Some(frame) = frame else { break true };
                    got = true;
                    restarts = 0;
                    let track = out.lane.borrow().track_kbps.is_some();
                    if frames.len() >= if track { TRACK_BACKLOG } else { BACKLOG } {
                        while frames.try_recv().is_ok() {}
                        dropped += 1;
                        need_key = true;
                        control.request_key_frame();
                        continue;
                    }
                    if need_key && !frame.key {
                        continue;
                    }
                    let size = HEADER_BYTES + frame.description.as_ref().map_or(0, |d| d.len()) + frame.data.len();
                    if size > MAX_SIGNAL_BYTES {
                        dropped += 1;
                        need_key = true;
                        if !track && let Some(kbps) = rate.tick(&[], 1) {
                            control.set_bitrate(kbps);
                        }
                        control.request_key_frame();
                        continue;
                    }
                    let (window, patience) = if track {
                        (track_window(out.acks.round_trip(), choice.fps), TRACK_PATIENCE)
                    } else {
                        (flight_window(out.acks.round_trip(), choice.fps), ROOM_PATIENCE)
                    };
                    if !out.acks.room_within(out.sequence, window, patience).await {
                        if track {
                            out.acks.forgive(out.sequence);
                        }
                        dropped += 1;
                        need_key = true;
                        control.request_key_frame();
                        continue;
                    }
                    need_key = false;
                    if !out.send_video(&frame) {
                        return VideoEnd::Closed;
                    }
                }
                Ok(()) = lanes.changed() => {
                    let Lane { track_kbps: kbps, full } = *lanes.borrow_and_update();
                    control.hold(full);
                    if let Some(kbps) = kbps.and_then(|kbps| rate.follow(kbps)) {
                        control.set_bitrate(kbps);
                        told_late = true;
                    }
                    if kbps.is_none() {
                        out.acks.forgive(out.sequence);
                    }
                }
                () = keys.notified() => {
                    if let Some(kbps) = out.lane.borrow().track_kbps.and_then(|kbps| rate.follow(kbps)) {
                        control.set_bitrate(kbps);
                        told_late = true;
                    }
                    need_key = true;
                    control.request_key_frame();
                }
                _ = check.tick() => {
                    if !out.sender.is_open() {
                        return VideoEnd::Closed;
                    }
                    if !port.screen_allowed() {
                        out.fail(text("error.remote.screenRecordingDenied"));
                        return VideoEnd::Closed;
                    }
                    if gateway.display_id().await.as_deref() != Some(display.as_str()) {
                        break false;
                    }
                    if !got && tokio::time::Instant::now() >= first_deadline {
                        return VideoEnd::Unavailable;
                    }
                    out.tell_encoder(&control, &mut encoder);
                    let delays = out.acks.take_delays();
                    if out.lane.borrow().track_kbps.is_some() {
                        dropped = 0;
                        if std::mem::take(&mut told_late) {
                            out.tell_stream("h264", choice, Some(rate.current()));
                        }
                    } else if let Some(kbps) = rate.tick(&delays, std::mem::take(&mut dropped)) {
                        control.set_bitrate(kbps);
                        out.tell_stream("h264", choice, Some(kbps));
                    }
                }
            }
        };
        drop(control);
        drop(stream);
        if ended {
            restarts += 1;
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }
    VideoEnd::Closed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::BoxFuture;
    use crate::remote_screen::{CapturedFrame, FrameSink};
    use codebot_team::auth::TeamRole;
    use codebot_team::server::{Handler, HandlerFuture, HttpRequest, HttpResponse, listen_loopback};
    use codebot_team::store::MemberSummary;
    use futures_util::{SinkExt, StreamExt};
    use std::sync::atomic::{AtomicU32, Ordering};
    use tokio_tungstenite::tungstenite::Message;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;

    struct FakeControl {
        keys: Arc<AtomicU32>,
        sink: std::sync::Mutex<Option<VideoSink>>,
        told: Arc<std::sync::Mutex<Vec<String>>>,
    }

    impl VideoControl for FakeControl {
        fn request_key_frame(&self) {
            self.keys.fetch_add(1, Ordering::SeqCst);
            if let Some(sink) = self.sink.lock().unwrap().as_ref() {
                let _ = sink.send(VideoFrame { width: 1280, height: 720, key: true, description: Some(Arc::new(vec![1, 100, 0, 31])), data: vec![7; 40] });
            }
        }
        fn set_bitrate(&self, kbps: u32) {
            self.told.lock().unwrap().push(format!("bitrate {kbps}"));
        }
        fn hold(&self, held: bool) -> bool {
            self.told.lock().unwrap().push(format!("hold {held}"));
            true
        }
    }

    struct FakePort {
        keys: Arc<AtomicU32>,
        videos: Arc<AtomicU32>,
        locked: Arc<std::sync::atomic::AtomicBool>,
        /// The display gives a new frame 30 times a second, as a real one does.
        steady: bool,
        told: Arc<std::sync::Mutex<Vec<String>>>,
    }

    impl ScreenPort for FakePort {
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
        fn screen_locked(&self) -> bool {
            self.locked.load(Ordering::SeqCst)
        }
        fn capture(&self, _display_id: String, _max_width: u32) -> BoxFuture<'_, Result<CapturedFrame, String>> {
            Box::pin(async { Ok(CapturedFrame { width: 2, height: 2, jpeg: vec![0xFF, 0xD8, 1, 2] }) })
        }
        fn stream(&self, _display_id: String, _max_width: u32, _fps: u32, sink: FrameSink) -> BoxFuture<'_, Result<StreamGuard, String>> {
            let _ = sink.send(Some(Arc::new(CapturedFrame { width: 2, height: 2, jpeg: vec![0xFF, 0xD8, 3, 4] })));
            Box::pin(async move { Ok(Box::new(sink) as StreamGuard) })
        }
        fn video(&self, _display_id: String, options: VideoOptions, sink: VideoSink) -> BoxFuture<'_, Result<VideoStream, String>> {
            assert_eq!((options.fps, options.max_width), (30, 1920));
            self.videos.fetch_add(1, Ordering::SeqCst);
            let _ = sink.send(VideoFrame { width: 1280, height: 720, key: false, description: None, data: vec![1; 10] });
            let _ = sink.send(VideoFrame { width: 1280, height: 720, key: true, description: Some(Arc::new(vec![1, 100, 0, 31])), data: vec![2; 50] });
            let _ = sink.send(VideoFrame { width: 1280, height: 720, key: false, description: None, data: vec![3; 10] });
            if self.steady {
                let frames = sink.clone();
                tokio::spawn(async move {
                    let delta = || VideoFrame { width: 1280, height: 720, key: false, description: None, data: vec![4; 10] };
                    loop {
                        tokio::time::sleep(Duration::from_millis(33)).await;
                        if frames.send(delta()).is_err() {
                            break;
                        }
                    }
                });
            }
            let control = Arc::new(FakeControl { keys: Arc::clone(&self.keys), sink: std::sync::Mutex::new(Some(sink.clone())), told: Arc::clone(&self.told) });
            Box::pin(async move { Ok(VideoStream { guard: Box::new(sink), control }) })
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
            let response = match super::super::stream_session_id(&request.target) {
                Some(id) => self.0.upgrade(id, &request.headers),
                None => HttpResponse::empty(404),
            };
            Box::pin(async move { response })
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_viewer_gets_h264_with_the_path_and_falls_back_to_jpeg() {
        let gateway = RemoteScreenGateway::new("darwin", None);
        let keys = Arc::new(AtomicU32::new(0));
        gateway.set_port(Arc::new(FakePort { keys: Arc::clone(&keys), videos: Arc::new(AtomicU32::new(0)), locked: Arc::default(), steady: false, told: Arc::default() }));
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
        let session = gateway.create_session(&member, "team-1", Some("server".into()), "http://host").await.expect("a session");
        let id = session["id"].as_str().expect("an id").to_string();
        let server = listen_loopback(Arc::new(Upgrades(Arc::clone(&gateway))), None).await.expect("a server");
        let mut request = format!("ws://127.0.0.1:{}/v1/remote-screen/sessions/{id}/stream", server.port()).into_client_request().expect("a request");
        request.headers_mut().insert("X-CodeBot-WebRTC-Session", "team-1".parse().expect("a header"));
        request.headers_mut().insert("X-CodeBot-WebRTC-Path", "p2p".parse().expect("a header"));
        let (mut socket, _) = tokio_tungstenite::connect_async(request).await.expect("the stream socket");
        let hello = json!({ "type": "hello", "video": ["h264"], "fps": 30, "width": 1920 }).to_string();
        socket.send(Message::text(hello)).await.expect("hello");
        let mut next = async || tokio::time::timeout(Duration::from_secs(5), socket.next()).await.expect("a message in time").expect("open").expect("a message");
        let stream: Value = serde_json::from_str(next().await.to_text().expect("text")).expect("json");
        assert_eq!((stream["type"].as_str(), stream["codec"].as_str(), stream["path"].as_str()), (Some("stream"), Some("h264"), Some("p2p")));
        let first = next().await.into_data();
        assert_eq!((&first[..4], first[12], u16::from_be_bytes([first[14], first[15]])), (&b"OBH1"[..], 1, 4), "the delta before the key frame is not sent");
        let second = next().await.into_data();
        assert_eq!((&second[..4], second[12], second.len()), (&b"OBH1"[..], 0, HEADER_BYTES + 10));
        drop(next);
        socket.send(Message::text(json!({ "type": "ping", "t": 12.5 }).to_string())).await.expect("ping");
        socket.send(Message::text(json!({ "type": "keyframe" }).to_string())).await.expect("keyframe");
        let mut saw_pong = false;
        let mut saw_key = false;
        while !(saw_pong && saw_key) {
            match tokio::time::timeout(Duration::from_secs(5), socket.next()).await.expect("in time").expect("open").expect("a message") {
                Message::Text(text) => saw_pong |= serde_json::from_str::<Value>(&text).expect("json") == json!({ "type": "pong", "t": 12.5 }),
                Message::Binary(bytes) => saw_key |= &bytes[..4] == b"OBH1" && bytes[12] == 1,
                _ => {}
            }
        }
        assert!(keys.load(Ordering::SeqCst) >= 1);
        socket.send(Message::text(json!({ "type": "video", "codec": "jpeg" }).to_string())).await.expect("fallback");
        let mut jpeg = false;
        while !jpeg {
            if let Message::Binary(bytes) = tokio::time::timeout(Duration::from_secs(5), socket.next()).await.expect("in time").expect("open").expect("a message") {
                jpeg = &bytes[..4] == b"OBV1";
            }
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_locked_screen_is_told_to_the_viewer_and_the_stream_goes_on_after_the_unlock() {
        let gateway = RemoteScreenGateway::new("darwin", None);
        let locked = Arc::new(std::sync::atomic::AtomicBool::new(true));
        gateway.set_port(Arc::new(FakePort { keys: Arc::default(), videos: Arc::default(), locked: Arc::clone(&locked), steady: false, told: Arc::default() }));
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
        let session = gateway.create_session(&member, "team-1", Some("server".into()), "http://host").await.expect("a session");
        let id = session["id"].as_str().expect("an id").to_string();
        let server = listen_loopback(Arc::new(Upgrades(Arc::clone(&gateway))), None).await.expect("a server");
        let mut request = format!("ws://127.0.0.1:{}/v1/remote-screen/sessions/{id}/stream", server.port()).into_client_request().expect("a request");
        request.headers_mut().insert("X-CodeBot-WebRTC-Session", "team-1".parse().expect("a header"));
        let (mut socket, _) = tokio_tungstenite::connect_async(request).await.expect("the stream socket");
        socket.send(Message::text(json!({ "type": "hello", "video": ["h264"], "fps": 30, "width": 1920 }).to_string())).await.expect("hello");
        let mut next = async || tokio::time::timeout(Duration::from_secs(5), socket.next()).await.expect("a message in time").expect("open").expect("a message");
        let told: Value = serde_json::from_str(next().await.to_text().expect("text")).expect("json");
        assert_eq!(told, json!({ "type": "locked", "locked": true, "message": "The screen on Mac is locked", "allow": false }));
        locked.store(false, Ordering::SeqCst);
        let open: Value = serde_json::from_str(next().await.to_text().expect("text")).expect("json");
        assert_eq!(open, json!({ "type": "locked", "locked": false }));
        let stream: Value = serde_json::from_str(next().await.to_text().expect("text")).expect("json");
        assert_eq!(stream["type"].as_str(), Some("stream"));
        assert_eq!(&next().await.into_data()[..4], b"OBH1");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_long_path_gets_each_frame_without_a_key_frame_request() {
        let gateway = RemoteScreenGateway::new("darwin", None);
        let keys = Arc::new(AtomicU32::new(0));
        gateway.set_port(Arc::new(FakePort { keys: Arc::clone(&keys), videos: Arc::default(), locked: Arc::default(), steady: true, told: Arc::default() }));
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
        let session = gateway.create_session(&member, "team-1", Some("server".into()), "http://host").await.expect("a session");
        let id = session["id"].as_str().expect("an id").to_string();
        let server = listen_loopback(Arc::new(Upgrades(Arc::clone(&gateway))), None).await.expect("a server");
        let mut request = format!("ws://127.0.0.1:{}/v1/remote-screen/sessions/{id}/stream", server.port()).into_client_request().expect("a request");
        request.headers_mut().insert("X-CodeBot-WebRTC-Session", "team-1".parse().expect("a header"));
        let (socket, _) = tokio_tungstenite::connect_async(request).await.expect("the stream socket");
        let (mut write, mut read) = socket.split();
        write.send(Message::text(json!({ "type": "hello", "video": ["h264"], "fps": 30, "width": 1920 }).to_string())).await.expect("hello");
        // The answer to each frame comes 200 ms later, as on a path with that round trip: 6 frames are on the way
        // at 30 frames a second, which is more than FRAMES_IN_FLIGHT.
        let (late, mut answers) = mpsc::unbounded_channel::<(tokio::time::Instant, u32)>();
        tokio::spawn(async move {
            while let Some((at, sequence)) = answers.recv().await {
                tokio::time::sleep_until(at).await;
                if write.send(Message::text(json!({ "type": "ack", "sequence": sequence }).to_string())).await.is_err() {
                    break;
                }
            }
        });
        // The host uses the round trip some seconds after the first answer. Then it asks for no more key frames.
        let started = tokio::time::Instant::now();
        let mut last = 0u32;
        let mut settled = None;
        let mut frames = 0u32;
        while frames < 90 {
            let message = tokio::time::timeout(Duration::from_secs(5), read.next()).await.expect("a frame in time").expect("open").expect("a message");
            let Message::Binary(bytes) = message else { continue };
            assert_eq!(&bytes[..4], b"OBH1");
            let sequence = u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
            assert_eq!(sequence, last + 1, "the frames have numbers without a gap");
            last = sequence;
            let _ = late.send((tokio::time::Instant::now() + Duration::from_millis(200), sequence));
            if settled.is_none() && started.elapsed() >= Duration::from_secs(4) {
                settled = Some(keys.load(Ordering::SeqCst));
            }
            if settled.is_some() {
                frames += 1;
            }
        }
        assert_eq!(Some(keys.load(Ordering::SeqCst)), settled, "the host asked for no key frame on the long path");
        assert_eq!(flight_window(None, 60), FRAMES_IN_FLIGHT);
        assert_eq!(flight_window(Some(Duration::from_millis(60)), 60), FRAMES_IN_FLIGHT, "a short path keeps the fixed number");
        assert_eq!(flight_window(Some(Duration::from_millis(100)), 60), 6 + ROUND_TRIP_SPARE);
        assert_eq!(flight_window(Some(Duration::from_secs(30)), 60), ROUND_TRIP_FRAMES + ROUND_TRIP_SPARE);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_media_track_sets_the_bitrate_and_lost_frames_do_not_stop_the_stream() {
        let gateway = RemoteScreenGateway::new("darwin", None);
        let told = Arc::new(std::sync::Mutex::new(Vec::new()));
        gateway.set_port(Arc::new(FakePort { keys: Arc::default(), videos: Arc::default(), locked: Arc::default(), steady: true, told: Arc::clone(&told) }));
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
        let session = gateway.create_session(&member, "team-1", Some("server".into()), "http://host").await.expect("a session");
        let id = session["id"].as_str().expect("an id").to_string();
        let server = listen_loopback(Arc::new(Upgrades(Arc::clone(&gateway))), None).await.expect("a server");
        let mut request = format!("ws://127.0.0.1:{}/v1/remote-screen/sessions/{id}/stream", server.port()).into_client_request().expect("a request");
        request.headers_mut().insert("X-CodeBot-WebRTC-Session", "team-1".parse().expect("a header"));
        let (mut socket, _) = tokio_tungstenite::connect_async(request).await.expect("the stream socket");
        socket.send(Message::text(json!({ "type": "hello", "video": ["h264"], "fps": 30, "width": 1920 }).to_string())).await.expect("hello");
        let frames = async |socket: &mut tokio_tungstenite::WebSocketStream<_>, patience: Duration| {
            let end = tokio::time::Instant::now() + patience;
            let mut count = 0u32;
            while let Ok(message) = tokio::time::timeout_at(end, socket.next()).await {
                count += u32::from(message.expect("open").expect("a message").is_binary());
            }
            count
        };
        frames(&mut socket, Duration::from_millis(100)).await;
        socket.send(Message::text(json!({ "type": "lane", "lane": "track", "kbps": 5_000, "full": true }).to_string())).await.expect("track");
        let unanswered = frames(&mut socket, Duration::from_millis(900)).await;
        assert!((FRAMES_IN_FLIGHT + 1..=TRACK_FRAMES).contains(&unanswered), "{unanswered} frames went out without an answer");
        {
            let told = told.lock().unwrap();
            assert!(told.contains(&"bitrate 5000".to_string()) && told.contains(&"hold true".to_string()), "{told:?}");
        }
        socket.send(Message::text(json!({ "type": "lane", "lane": "reliable" }).to_string())).await.expect("reliable");
        assert!(frames(&mut socket, Duration::from_secs(3)).await >= 1, "the stream goes on when the frames on the track are lost");
        let last_hold = told.lock().unwrap().iter().rev().find(|told| told.starts_with("hold")).cloned();
        assert_eq!(last_hold.as_deref(), Some("hold false"));
    }

    #[test]
    fn the_lane_message_is_bounded() {
        assert_eq!(Lane::from_message(&json!({ "lane": "track", "kbps": 9_000, "full": true })), Lane { track_kbps: Some(9_000), full: true });
        for other in [json!({ "lane": "reliable", "kbps": 9_000, "full": true }), json!({ "kbps": 1 }), json!({ "lane": "track", "kbps": -4 })] {
            assert_eq!(Lane::from_message(&other), Lane::default());
        }
        let mut rate = RateControl::new(&StreamChoice::from_hello(&json!({ "video": ["h264"], "bitrate": 3_000 })));
        assert_eq!((rate.follow(90_000), rate.follow(1)), (None, Some(TRACK_SMALLEST_KBPS)), "the chosen bitrate stays the limit");
        let mut auto = RateControl::new(&StreamChoice::from_hello(&json!({ "video": ["h264"] })));
        assert_eq!(auto.follow(90_000), Some(AUTO_MAX_KBPS));
    }

    #[test]
    fn the_hello_picks_the_stream() {
        assert_eq!(StreamChoice::from_hello(&json!({ "type": "hello" })), StreamChoice::jpeg());
        let auto = StreamChoice::from_hello(&json!({ "type": "hello", "video": ["h264"] }));
        assert_eq!((auto.video, auto.fps, auto.max_width, auto.bitrate_kbps), (true, 60, AUTO_MAX_WIDTH, None));
        let chosen = StreamChoice::from_hello(&json!({ "video": ["h264"], "fps": 500, "width": 1280, "bitrate": 3000 }));
        assert_eq!((chosen.fps, chosen.max_width, chosen.bitrate_kbps), (60, 1280, Some(3000)));
    }

    #[test]
    fn a_key_frame_carries_its_description() {
        let frame = VideoFrame { width: 1920, height: 1080, key: true, description: Some(Arc::new(vec![1, 2, 3])), data: vec![9, 9] };
        let bytes = encode_video_frame(7, &frame).expect("a frame");
        assert_eq!(&bytes[..4], b"OBH1");
        assert_eq!(u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]), 7);
        assert_eq!((bytes[12], u16::from_be_bytes([bytes[14], bytes[15]])), (1, 3));
        assert_eq!(&bytes[16..], &[1, 2, 3, 9, 9]);
        let delta = VideoFrame { key: false, ..frame };
        assert_eq!(encode_video_frame(8, &delta).expect("a frame").len(), HEADER_BYTES + 2);
    }

    #[test]
    fn the_bitrate_falls_on_a_slow_link_and_rises_on_a_calm_one() {
        let mut rate = RateControl::new(&StreamChoice::from_hello(&json!({ "video": ["h264"] })));
        let fast = [Duration::from_millis(10); 30];
        assert_eq!(rate.tick(&fast, 0), None);
        assert_eq!(rate.tick(&[Duration::from_millis(120); 30], 0), Some(AUTO_START_KBPS * 7 / 10));
        let mut last = rate.current();
        for _ in 0..30 {
            if let Some(kbps) = rate.tick(&fast, 0) {
                last = kbps;
            }
        }
        assert_eq!(last, AUTO_MAX_KBPS);
        assert!(rate.tick(&[], 2).is_some_and(|kbps| kbps < AUTO_MAX_KBPS));
    }
}
