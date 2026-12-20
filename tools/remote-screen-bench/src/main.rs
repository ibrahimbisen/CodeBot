//! Runs the app's remote screen gateway and H.264 encoder on a synthetic display and prints one line of numbers each
//! second. A browser page (tools/remote-screen-bench/rig) opens the viewer page of the gateway and measures the rest.
//!
//! `remote-screen-bench --frames <folder> --size 2560x1440 --content model|scroll|still|cad --seconds 30`
mod remote_screen;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use codebot_host::ports::BoxFuture;
use codebot_host::remote_screen::{
    CapturedFrame, FrameSink, RemoteScreenGateway, ScreenPort, StreamGuard, VideoOptions, VideoSink, VideoStream,
    handles_http, stream_session_id,
};
use codebot_team::auth::TeamRole;
use codebot_team::server::{Handler, HandlerFuture, HttpRequest, HttpResponse, listen_loopback};
use codebot_team::store::MemberSummary;
use remote_screen::{Content, Frame, Shared, Source, wall_us};
use serde_json::{Value, json};

struct SyntheticScreen {
    source: Arc<Source>,
    shared: Arc<Shared>,
}

impl ScreenPort for SyntheticScreen {
    fn displays(&self) -> BoxFuture<'_, Vec<Value>> {
        let (width, height) = self.source.size;
        Box::pin(async move { vec![json!({ "id": "1", "label": "Bench", "width": width, "height": height, "primary": true })] })
    }
    fn screen_allowed(&self) -> bool {
        true
    }
    fn input_allowed(&self) -> bool {
        true
    }
    fn ask_permissions(&self) {}
    fn capture(&self, _display_id: String, _max_width: u32) -> BoxFuture<'_, Result<CapturedFrame, String>> {
        Box::pin(async { Err("The bench has no JPEG capture.".to_string()) })
    }
    fn stream(&self, _display_id: String, _max_width: u32, _fps: u32, _sink: FrameSink) -> BoxFuture<'_, Result<StreamGuard, String>> {
        Box::pin(async { Err("The bench has no JPEG stream.".to_string()) })
    }
    fn video(&self, _display_id: String, options: VideoOptions, sink: VideoSink) -> BoxFuture<'_, Result<VideoStream, String>> {
        let (width, _) = self.source.size;
        if (options.max_width as usize) < width {
            eprintln!("NOTE the viewer asked for at most {} pixels; the bench sends {width} (it does not scale)", options.max_width);
        }
        eprintln!("VIDEO fps={} bitrate_kbps={} max_width={}", options.fps, options.bitrate_kbps, options.max_width);
        let stream = remote_screen::start(Arc::clone(&self.source), Arc::clone(&self.shared), options.fps, options.bitrate_kbps, sink);
        Box::pin(async move { Ok(stream) })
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
        ("Bench".into(), "bench".into())
    }
    fn input(&self, _display_id: String, input: Value) -> BoxFuture<'_, Result<(), String>> {
        self.shared.inputs.fetch_add(1, Ordering::SeqCst);
        if input.get("type").and_then(Value::as_str) == Some("pointer") && input.get("action").and_then(Value::as_str) == Some("down") {
            self.shared.input_us.store(wall_us(), Ordering::SeqCst);
            self.shared.marker.fetch_add(1, Ordering::SeqCst);
        }
        Box::pin(async { Ok(()) })
    }
    fn confirm(&self, _who: String) -> BoxFuture<'_, bool> {
        Box::pin(async { true })
    }
}

struct Server {
    gateway: Arc<RemoteScreenGateway>,
    path: String,
}

impl Handler for Server {
    fn handle(&self, request: HttpRequest) -> HandlerFuture {
        let path = request.target.split('?').next().unwrap_or_default().to_string();
        let response = if request.upgrade {
            match stream_session_id(&path) {
                Some(id) => {
                    // As the app's WebRTC host peer does for the stream socket of a viewer.
                    let mut headers = request.headers.clone();
                    headers.push(("x-codebot-webrtc-session".into(), "team-1".into()));
                    headers.push(("x-codebot-webrtc-path".into(), self.path.clone()));
                    self.gateway.upgrade(id, &headers)
                }
                None => HttpResponse::refused_upgrade(404),
            }
        } else if path == "/bridge" {
            HttpResponse {
                status: 200,
                headers: vec![("content-type".into(), "text/html; charset=utf-8".into())],
                body: b"<!doctype html><title>bridge</title>".to_vec(),
                accept: None,
            }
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

fn percentile(sorted: &[u32], share: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let index = ((sorted.len() - 1) as f64 * share).round() as usize;
    f64::from(sorted[index]) / 1000.0
}

fn cpu_ms() -> u64 {
    // SAFETY: `getrusage` fills the struct.
    unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        libc::getrusage(libc::RUSAGE_SELF, &mut usage);
        let ms = |time: libc::timeval| time.tv_sec as u64 * 1000 + time.tv_usec as u64 / 1000;
        ms(usage.ru_utime) + ms(usage.ru_stime)
    }
}

#[tokio::main(flavor = "multi_thread", worker_threads = 4)]
async fn main() -> Result<(), String> {
    let frames = std::path::PathBuf::from(argument("--frames").ok_or("--frames <folder> is necessary")?);
    let size = argument("--size").unwrap_or_else(|| "1920x1080".into());
    let (width, height) = size.split_once('x').and_then(|(w, h)| Some((w.parse::<usize>().ok()?, h.parse::<usize>().ok()?))).ok_or("--size WxH")?;
    let content = match argument("--content").as_deref().unwrap_or("model") {
        "model" => Content::Model,
        "scroll" => Content::Scroll,
        "still" => Content::Still,
        "cad" => Content::Cad,
        other => return Err(format!("unknown content {other}")),
    };
    let seconds: u64 = argument("--seconds").and_then(|value| value.parse().ok()).unwrap_or(30);
    let sessions: usize = argument("--sessions").and_then(|value| value.parse().ok()).unwrap_or(1);
    let path = argument("--path").unwrap_or_else(|| "p2p".into());
    let name = match content {
        Content::Model | Content::Cad => "model",
        Content::Scroll => "scroll",
        Content::Still => "still",
    };
    let mut pictures = Vec::new();
    loop {
        let file = frames.join(format!("{name}_{width}x{height}_{:03}.nv12", pictures.len()));
        if !file.exists() {
            break;
        }
        pictures.push(Frame::load(&file, width, height)?);
    }
    if pictures.is_empty() {
        return Err(format!("no pictures {name}_{width}x{height}_NNN.nv12 in {}", frames.display()));
    }
    eprintln!("LOADED {} pictures of {width}x{height} ({name})", pictures.len());
    let source = Arc::new(Source { frames: pictures, size: (width, height), content });
    let shared = Arc::new(Shared::default());
    let gateway = RemoteScreenGateway::new("darwin", None);
    gateway.set_port(Arc::new(SyntheticScreen { source, shared: Arc::clone(&shared) }));
    let server = listen_loopback(Arc::new(Server { gateway: Arc::clone(&gateway), path }), None).await.map_err(|error| error.to_string())?;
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
    for _ in 0..sessions {
        let session = gateway
            .create_session(&member, "team-1", Some("server".into()), &format!("http://127.0.0.1:{port}"))
            .await
            .map_err(|error| error.message)?;
        ready.push(json!({ "viewer": session["viewerUrl"], "grant": session["viewerGrant"], "id": session["id"] }));
    }
    println!("READY {}", json!({ "port": port, "sessions": ready, "pid": std::process::id() }));

    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.tick().await;
    let mut before = (0u64, 0u64, 0u64, 0u64, 0u64, cpu_ms());
    for second in 1..=seconds {
        tick.tick().await;
        let now = (
            shared.submitted.load(Ordering::SeqCst),
            shared.encoded.load(Ordering::SeqCst),
            shared.bytes.load(Ordering::SeqCst),
            shared.key_frames.load(Ordering::SeqCst),
            shared.key_requests.load(Ordering::SeqCst),
            cpu_ms(),
        );
        let mut encode: Vec<u32> = std::mem::take(&mut *shared.encode_us.lock().unwrap());
        encode.sort_unstable();
        let mut sizes: Vec<u32> = std::mem::take(&mut *shared.frame_bytes.lock().unwrap());
        sizes.sort_unstable();
        println!(
            "STAT {}",
            json!({
                "second": second,
                "submitted": now.0 - before.0,
                "encoded": now.1 - before.1,
                "kbps": (now.2 - before.2) * 8 / 1000,
                "keyFrames": now.3 - before.3,
                "keyRequests": now.4 - before.4,
                "cpuMs": now.5 - before.5,
                "targetKbps": shared.bitrate_kbps.load(Ordering::SeqCst),
                "encodeMs": { "p50": percentile(&encode, 0.5), "p95": percentile(&encode, 0.95), "max": percentile(&encode, 1.0) },
                "frameBytes": { "p50": sizes.get(sizes.len() / 2).copied().unwrap_or(0), "max": sizes.last().copied().unwrap_or(0) },
                "inputs": shared.inputs.load(Ordering::SeqCst),
                "encoderDrops": shared.resyncs.load(Ordering::SeqCst),
                "holds": shared.holds.load(Ordering::SeqCst),
                "heldMs": shared.held_us.load(Ordering::SeqCst) / 1000,
                "streams": shared.streams.load(Ordering::SeqCst),
            })
        );
        before = now;
    }
    Ok(())
}
