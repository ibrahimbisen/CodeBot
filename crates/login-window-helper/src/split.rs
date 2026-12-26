//! The helper is two processes. The one that launchd starts is root: it takes the picture and posts the pointer and
//! the keys, and it does not talk to the network. It starts the other one as `nobody`: that one holds the connection to
//! the account service and the viewers. They talk over the two pipes of the child, which no other process can open.
//!
//! The network process is the one an attacker reaches, so the root process trusts nothing it says: every message has a
//! size limit, every number of it is clamped, and it can ask for nothing but what is in [`ToRoot`].

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use codebot_host::ports::BoxFuture;
use codebot_host::remote_screen::{
    CapturedFrame, FrameSink, InputAbilities, ScreenPort, StreamGuard, VideoControl, VideoFrame, VideoOptions,
    VideoSink, VideoStream,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};

/// An input message of a viewer is at most 128 KiB.
const MAX_FROM_NET: usize = 256 * 1024;
const MAX_HEADER: usize = 1024 * 1024;
const MAX_BODY: usize = 16 * 1024 * 1024;
const MAX_STREAMS: usize = 4;
const MAX_HOLDS: usize = 16;
const QUEUE: usize = 8;
const ANSWER_PATIENCE: Duration = Duration::from_secs(15);

/// What the network process asks of the root process.
#[derive(Debug, Serialize, Deserialize)]
pub enum ToRoot {
    Displays { id: u64 },
    Capture { id: u64, display: String, width: u32 },
    Stream { id: u64, display: String, width: u32, fps: u32 },
    Video { id: u64, display: String, width: u32, fps: u32, kbps: u32, pointer: bool },
    Drop { stream: u64 },
    KeyFrame { stream: u64 },
    Bitrate { stream: u64, kbps: u32 },
    Hold { stream: u64, held: bool },
    Input { id: u64, display: String, input: Value },
    Release,
    Wake,
    /// The display stays on as long as at least one of these is open.
    Awake { on: bool },
    /// The state of the connection, for the status file.
    Link { link: String },
}

/// What the root process tells the network process.
#[derive(Debug, Serialize, Deserialize)]
pub enum ToNet {
    /// The first message; the body is the setup file.
    Start { folder: String, version: String, name: String, user: String, abilities: [bool; 6], screen: bool, input: bool },
    /// Whether to be connected (not while the CodeBot app runs).
    Connect { on: bool },
    Allowed { screen: bool, input: bool },
    Done { id: u64, error: Option<String>, value: Value },
    /// The body is the JPEG of a [`ToRoot::Capture`].
    Picture { id: u64, width: u32, height: u32 },
    /// The body is one JPEG of a stream.
    Frame { stream: u64, width: u32, height: u32 },
    /// The body is the description (`described` bytes) and then the data.
    Video { stream: u64, width: u32, height: u32, key: bool, described: Option<usize> },
    Ended { stream: u64 },
    Stop,
}

pub async fn write_message<T: Serialize>(
    writer: &mut (impl AsyncWrite + Unpin),
    header: &T,
    body: &[u8],
) -> std::io::Result<()> {
    let header = serde_json::to_vec(header)?;
    writer.write_u32(u32::try_from(header.len()).map_err(std::io::Error::other)?).await?;
    writer.write_u32(u32::try_from(body.len()).map_err(std::io::Error::other)?).await?;
    writer.write_all(&header).await?;
    writer.write_all(body).await?;
    writer.flush().await
}

/// `None`: the other process closed the pipe, or sent something that is not a message.
pub async fn read_message<T: for<'de> Deserialize<'de>>(
    reader: &mut (impl AsyncRead + Unpin),
    max_header: usize,
    max_body: usize,
) -> Option<(T, Vec<u8>)> {
    let header = reader.read_u32().await.ok()? as usize;
    let body = reader.read_u32().await.ok()? as usize;
    if header > max_header || body > max_body {
        return None;
    }
    let mut bytes = vec![0; header];
    reader.read_exact(&mut bytes).await.ok()?;
    let header = serde_json::from_slice(&bytes).ok()?;
    let mut bytes = vec![0; body];
    reader.read_exact(&mut bytes).await.ok()?;
    Some((header, bytes))
}

pub async fn read_from_root(reader: &mut (impl AsyncRead + Unpin)) -> Option<(ToNet, Vec<u8>)> {
    read_message(reader, MAX_HEADER, MAX_BODY).await
}

fn abilities_list(abilities: &InputAbilities) -> [bool; 6] {
    let InputAbilities { pointer, move_by, extra_buttons, wheel_steps, pinch, secure_attention } = *abilities;
    [pointer, move_by, extra_buttons, wheel_steps, pinch, secure_attention]
}

// ---- The root process -----------------------------------------------------------------------------------------------

/// Sends the messages of the root process to the network process, one after another.
pub fn writer(mut pipe: impl AsyncWrite + Unpin + Send + 'static) -> mpsc::Sender<(ToNet, Vec<u8>)> {
    let (sender, mut queue) = mpsc::channel::<(ToNet, Vec<u8>)>(QUEUE);
    tokio::spawn(async move {
        while let Some((header, body)) = queue.recv().await {
            if write_message(&mut pipe, &header, &body).await.is_err() {
                break;
            }
        }
    });
    sender
}

struct Running {
    task: tokio::task::JoinHandle<()>,
    control: Arc<Mutex<Option<Arc<dyn VideoControl>>>>,
}

impl Drop for Running {
    fn drop(&mut self) {
        // The task owns the stream's guard, so this ends the capture.
        self.task.abort();
    }
}

fn done(id: u64, result: Result<Value, String>) -> (ToNet, Vec<u8>) {
    let (value, error) = match result {
        Ok(value) => (value, None),
        Err(error) => (Value::Null, Some(error)),
    };
    (ToNet::Done { id, error, value }, Vec::new())
}

async fn frames(
    port: Arc<dyn ScreenPort>,
    to_net: mpsc::Sender<(ToNet, Vec<u8>)>,
    stream: u64,
    display: String,
    width: u32,
    fps: u32,
) {
    let (sink, mut frames) = tokio::sync::watch::channel(None);
    let guard = match port.stream(display, width, fps, sink).await {
        Ok(guard) => guard,
        Err(error) => {
            let _ = to_net.send(done(stream, Err(error))).await;
            return;
        }
    };
    let _ = to_net.send(done(stream, Ok(Value::Null))).await;
    while frames.changed().await.is_ok() {
        // A slow pipe gets the newest picture, not every picture.
        let Some(frame) = frames.borrow_and_update().clone() else { continue };
        let header = ToNet::Frame { stream, width: frame.width, height: frame.height };
        if to_net.send((header, frame.jpeg.clone())).await.is_err() {
            break;
        }
    }
    drop(guard);
    let _ = to_net.send((ToNet::Ended { stream }, Vec::new())).await;
}

async fn video(
    port: Arc<dyn ScreenPort>,
    to_net: mpsc::Sender<(ToNet, Vec<u8>)>,
    stream: u64,
    display: String,
    options: VideoOptions,
    control: Arc<Mutex<Option<Arc<dyn VideoControl>>>>,
) {
    let (sink, mut frames) = mpsc::unbounded_channel::<VideoFrame>();
    let started = match port.video(display, options, sink).await {
        Ok(started) => started,
        Err(error) => {
            let _ = to_net.send(done(stream, Err(error))).await;
            return;
        }
    };
    *control.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&started.control));
    let description = serde_json::json!(started.control.description());
    let _ = to_net.send(done(stream, Ok(description))).await;
    let mut lost = false;
    while let Some(frame) = frames.recv().await {
        // After a dropped frame the next ones are of no use until a key frame.
        if lost && !frame.key {
            continue;
        }
        let described = frame.description.as_ref().map(|description| description.len());
        let mut body = frame.description.as_deref().cloned().unwrap_or_default();
        body.extend_from_slice(&frame.data);
        let header =
            ToNet::Video { stream, width: frame.width, height: frame.height, key: frame.key, described };
        match to_net.try_send((header, body)) {
            Ok(()) => lost = false,
            Err(mpsc::error::TrySendError::Full(_)) => {
                lost = true;
                started.control.request_key_frame();
            }
            Err(mpsc::error::TrySendError::Closed(_)) => break,
        }
    }
    drop(started);
    let _ = to_net.send((ToNet::Ended { stream }, Vec::new())).await;
}

/// Serves the screen and the input to the network process until it closes the pipe or sends something wrong.
pub async fn serve_screen(
    port: Arc<dyn ScreenPort>,
    mut from_net: impl AsyncRead + Unpin,
    to_net: mpsc::Sender<(ToNet, Vec<u8>)>,
    link: impl Fn(String),
) {
    let mut streams: HashMap<u64, Running> = HashMap::new();
    let mut holds: Vec<StreamGuard> = Vec::new();
    while let Some((message, _)) = read_message::<ToRoot>(&mut from_net, MAX_FROM_NET, 0).await {
        match message {
            ToRoot::Displays { id } => {
                let displays = Value::Array(port.displays().await);
                let _ = to_net.send(done(id, Ok(displays))).await;
            }
            ToRoot::Capture { id, display, width } => {
                let (port, to_net) = (Arc::clone(&port), to_net.clone());
                // One at a time: the network process cannot make the root process hold many pictures.
                match port.capture(display, width.clamp(1, 8192)).await {
                    Ok(frame) => {
                        let header = ToNet::Picture { id, width: frame.width, height: frame.height };
                        let _ = to_net.send((header, frame.jpeg)).await;
                    }
                    Err(error) => {
                        let _ = to_net.send(done(id, Err(error))).await;
                    }
                }
            }
            ToRoot::Stream { id, display, width, fps } => {
                streams.retain(|_, running| !running.task.is_finished());
                if streams.len() >= MAX_STREAMS {
                    let _ = to_net.send(done(id, Err("Too many screen streams.".into()))).await;
                    continue;
                }
                let task = tokio::spawn(frames(
                    Arc::clone(&port),
                    to_net.clone(),
                    id,
                    display,
                    width.clamp(1, 8192),
                    fps.clamp(1, 60),
                ));
                streams.insert(id, Running { task, control: Arc::default() });
            }
            ToRoot::Video { id, display, width, fps, kbps, pointer } => {
                streams.retain(|_, running| !running.task.is_finished());
                if streams.len() >= MAX_STREAMS {
                    let _ = to_net.send(done(id, Err("Too many screen streams.".into()))).await;
                    continue;
                }
                let control: Arc<Mutex<Option<Arc<dyn VideoControl>>>> = Arc::default();
                let options = VideoOptions {
                    max_width: width.clamp(1, 8192),
                    fps: fps.clamp(1, 60),
                    bitrate_kbps: kbps.clamp(100, 100_000),
                    show_pointer: pointer,
                };
                let task = tokio::spawn(video(
                    Arc::clone(&port),
                    to_net.clone(),
                    id,
                    display,
                    options,
                    Arc::clone(&control),
                ));
                streams.insert(id, Running { task, control });
            }
            ToRoot::Drop { stream } => {
                streams.remove(&stream);
            }
            ToRoot::KeyFrame { stream } => with_control(&streams, stream, |control| control.request_key_frame()),
            ToRoot::Bitrate { stream, kbps } => {
                with_control(&streams, stream, |control| control.set_bitrate(kbps.clamp(100, 100_000)));
            }
            ToRoot::Hold { stream, held } => with_control(&streams, stream, |control| {
                control.hold(held);
            }),
            ToRoot::Input { id, display, input } => {
                let result = port.input(display, input).await.map(|()| Value::Null);
                let _ = to_net.send(done(id, result)).await;
            }
            ToRoot::Release => port.release_input(),
            ToRoot::Wake => port.wake_display(),
            ToRoot::Awake { on: true } if holds.len() < MAX_HOLDS => holds.push(port.keep_display_on()),
            ToRoot::Awake { on: true } => {}
            ToRoot::Awake { on: false } => {
                holds.pop();
            }
            ToRoot::Link { link: state } => link(state),
        }
    }
    port.release_input();
}

fn with_control(streams: &HashMap<u64, Running>, stream: u64, work: impl FnOnce(&dyn VideoControl)) {
    let control = streams
        .get(&stream)
        .and_then(|running| running.control.lock().unwrap_or_else(PoisonError::into_inner).clone());
    if let Some(control) = control {
        work(control.as_ref());
    }
}

// ---- The network process --------------------------------------------------------------------------------------------

enum Answer {
    Done(Result<Value, String>),
    Picture(CapturedFrame),
}

enum Sink {
    Frames(FrameSink),
    Video(VideoSink),
}

struct Link {
    out: mpsc::UnboundedSender<ToRoot>,
    next: AtomicU64,
    waiting: Mutex<HashMap<u64, oneshot::Sender<Answer>>>,
    sinks: Mutex<HashMap<u64, Sink>>,
    closed: AtomicBool,
}

impl Link {
    fn send(&self, message: ToRoot) {
        let _ = self.out.send(message);
    }

    async fn ask(&self, message: impl FnOnce(u64) -> ToRoot) -> Result<Answer, String> {
        const GONE: &str = "The screen part of the helper does not answer.";
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let (sender, answer) = oneshot::channel();
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner).insert(id, sender);
        if self.closed.load(Ordering::SeqCst) {
            return Err(GONE.into());
        }
        self.send(message(id));
        let answer = tokio::time::timeout(ANSWER_PATIENCE, answer).await;
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner).remove(&id);
        match answer {
            Ok(Ok(Answer::Done(Err(error)))) => Err(error),
            Ok(Ok(answer)) => Ok(answer),
            _ => Err(GONE.into()),
        }
    }

    fn answer(&self, id: u64, answer: Answer) {
        let waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner).remove(&id);
        if let Some(waiting) = waiting {
            let _ = waiting.send(answer);
        }
    }
}

/// Ends the stream in the root process when the host drops it.
struct Stop {
    link: Arc<Link>,
    stream: u64,
}

impl Drop for Stop {
    fn drop(&mut self) {
        self.link.sinks.lock().unwrap_or_else(PoisonError::into_inner).remove(&self.stream);
        self.link.send(ToRoot::Drop { stream: self.stream });
    }
}

struct Awake(Arc<Link>);

impl Drop for Awake {
    fn drop(&mut self) {
        self.0.send(ToRoot::Awake { on: false });
    }
}

struct RemoteControls {
    link: Arc<Link>,
    stream: u64,
    description: Option<String>,
}

impl VideoControl for RemoteControls {
    fn hold(&self, held: bool) -> bool {
        self.link.send(ToRoot::Hold { stream: self.stream, held });
        false
    }

    fn request_key_frame(&self) {
        self.link.send(ToRoot::KeyFrame { stream: self.stream });
    }

    fn set_bitrate(&self, kbps: u32) {
        self.link.send(ToRoot::Bitrate { stream: self.stream, kbps });
    }

    fn description(&self) -> Option<String> {
        self.description.clone()
    }
}

/// The screen of the root process, as the host in the network process sees it.
pub struct RemoteScreenPort {
    link: Arc<Link>,
    name: (String, String),
    abilities: InputAbilities,
    screen: AtomicBool,
    input: AtomicBool,
}

impl RemoteScreenPort {
    /// The port and the messages for the root process.
    pub fn new(
        name: (String, String),
        abilities: [bool; 6],
        screen: bool,
        input: bool,
    ) -> (Arc<Self>, mpsc::UnboundedReceiver<ToRoot>) {
        let (out, queue) = mpsc::unbounded_channel();
        let [pointer, move_by, extra_buttons, wheel_steps, pinch, secure_attention] = abilities;
        let port = Self {
            link: Arc::new(Link {
                out,
                next: AtomicU64::new(1),
                waiting: Mutex::default(),
                sinks: Mutex::default(),
                closed: AtomicBool::new(false),
            }),
            name,
            abilities: InputAbilities { pointer, move_by, extra_buttons, wheel_steps, pinch, secure_attention },
            screen: AtomicBool::new(screen),
            input: AtomicBool::new(input),
        };
        (Arc::new(port), queue)
    }

    pub fn report(&self, link: &str) {
        self.link.send(ToRoot::Link { link: link.to_string() });
    }

    /// Takes one message of the root process. `Connect` and `Stop` are the caller's.
    pub fn receive(&self, message: ToNet, mut body: Vec<u8>) {
        let sinks = || self.link.sinks.lock().unwrap_or_else(PoisonError::into_inner);
        match message {
            ToNet::Allowed { screen, input } => {
                self.screen.store(screen, Ordering::SeqCst);
                self.input.store(input, Ordering::SeqCst);
            }
            ToNet::Done { id, error, value } => {
                self.link.answer(id, Answer::Done(error.map_or(Ok(value), Err)));
            }
            ToNet::Picture { id, width, height } => {
                self.link.answer(id, Answer::Picture(CapturedFrame { width, height, jpeg: body }));
            }
            ToNet::Frame { stream, width, height } => {
                if let Some(Sink::Frames(sink)) = sinks().get(&stream) {
                    let _ = sink.send(Some(Arc::new(CapturedFrame { width, height, jpeg: body })));
                }
            }
            ToNet::Video { stream, width, height, key, described } => {
                if let Some(Sink::Video(sink)) = sinks().get(&stream)
                    && described.unwrap_or(0) <= body.len()
                {
                    let data = body.split_off(described.unwrap_or(0));
                    let description = described.map(|_| Arc::new(body));
                    let _ = sink.send(VideoFrame { width, height, key, description, data });
                }
            }
            ToNet::Ended { stream } => {
                sinks().remove(&stream);
            }
            ToNet::Start { .. } | ToNet::Connect { .. } | ToNet::Stop => {}
        }
    }

    /// The root process is gone: every question that waits ends.
    pub fn close(&self) {
        self.link.closed.store(true, Ordering::SeqCst);
        self.link.waiting.lock().unwrap_or_else(PoisonError::into_inner).clear();
        self.link.sinks.lock().unwrap_or_else(PoisonError::into_inner).clear();
    }

    /// Opens a stream of either kind: the sink is in place before the first frame can come.
    async fn open(
        &self,
        sink: Sink,
        message: impl FnOnce(u64) -> ToRoot,
    ) -> Result<(Stop, Value), String> {
        let mut stream = 0;
        let link = Arc::clone(&self.link);
        let answer = self
            .link
            .ask(|id| {
                stream = id;
                link.sinks.lock().unwrap_or_else(PoisonError::into_inner).insert(id, sink);
                message(id)
            })
            .await;
        // Also when it failed: dropping this removes the sink.
        let stop = Stop { link: Arc::clone(&self.link), stream };
        match answer? {
            Answer::Done(Ok(value)) => Ok((stop, value)),
            _ => Err("The screen gave no stream.".into()),
        }
    }
}

impl ScreenPort for RemoteScreenPort {
    fn displays(&self) -> BoxFuture<'_, Vec<Value>> {
        Box::pin(async {
            match self.link.ask(|id| ToRoot::Displays { id }).await {
                Ok(Answer::Done(Ok(Value::Array(displays)))) => displays,
                _ => Vec::new(),
            }
        })
    }

    fn screen_allowed(&self) -> bool {
        self.screen.load(Ordering::SeqCst)
    }

    fn input_allowed(&self) -> bool {
        self.input.load(Ordering::SeqCst)
    }

    fn ask_permissions(&self) {}

    fn wake_display(&self) {
        self.link.send(ToRoot::Wake);
    }

    fn keep_display_on(&self) -> StreamGuard {
        self.link.send(ToRoot::Awake { on: true });
        Box::new(Awake(Arc::clone(&self.link)))
    }

    fn capture(&self, display: String, width: u32) -> BoxFuture<'_, Result<CapturedFrame, String>> {
        Box::pin(async move {
            match self.link.ask(|id| ToRoot::Capture { id, display, width }).await? {
                Answer::Picture(frame) => Ok(frame),
                Answer::Done(_) => Err("The screen gave no picture.".into()),
            }
        })
    }

    fn stream(
        &self,
        display: String,
        width: u32,
        fps: u32,
        sink: FrameSink,
    ) -> BoxFuture<'_, Result<StreamGuard, String>> {
        Box::pin(async move {
            let (stop, _) =
                self.open(Sink::Frames(sink), |id| ToRoot::Stream { id, display, width, fps }).await?;
            Ok(Box::new(stop) as StreamGuard)
        })
    }

    fn video(
        &self,
        display: String,
        options: VideoOptions,
        sink: VideoSink,
    ) -> BoxFuture<'_, Result<VideoStream, String>> {
        Box::pin(async move {
            let VideoOptions { max_width, fps, bitrate_kbps, show_pointer } = options;
            let (stop, description) = self
                .open(Sink::Video(sink), |id| ToRoot::Video {
                    id,
                    display,
                    width: max_width,
                    fps,
                    kbps: bitrate_kbps,
                    pointer: show_pointer,
                })
                .await?;
            let control = RemoteControls {
                link: Arc::clone(&self.link),
                stream: stop.stream,
                description: description.as_str().map(str::to_string),
            };
            Ok(VideoStream { guard: Box::new(stop), control: Arc::new(control) })
        })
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
        self.name.clone()
    }

    fn input(&self, display: String, input: Value) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move { self.link.ask(|id| ToRoot::Input { id, display, input }).await.map(|_| ()) })
    }

    fn release_input(&self) {
        self.link.send(ToRoot::Release);
    }

    fn input_abilities(&self) -> InputAbilities {
        self.abilities
    }

    fn confirm(&self, _who: String) -> BoxFuture<'_, bool> {
        Box::pin(async { false })
    }
}

/// The message that starts the network process.
pub fn start_message(folder: String, version: String, port: &dyn ScreenPort) -> ToNet {
    let (name, user) = port.names();
    ToNet::Start {
        folder,
        version,
        name,
        user,
        abilities: abilities_list(&port.input_abilities()),
        screen: port.screen_allowed(),
        input: port.input_allowed(),
    }
}

#[cfg(test)]
#[path = "split_tests.rs"]
mod tests;
