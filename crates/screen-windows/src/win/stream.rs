use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::collections::HashMap;
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Media::{timeBeginPeriod, timeEndPeriod};

use super::duplication::{Duplication, Next, PointerState, Reopened};
pub use super::encoder::EncodedFrame;
use super::encoder::{Encoder, EncoderKind, FrameSink, Output, Picture, Settings, start_media};
use super::gpu::{Converter, Readback};
use crate::picture::{Nv12, jpeg, scaled_bgra, scaled_size};
use crate::pointer::{Pointer, Shape};

const START_PATIENCE: Duration = Duration::from_secs(15);
const LOST_PATIENCE: Duration = Duration::from_secs(3);
const HARDWARE_PATIENCE: Duration = Duration::from_secs(2);
const IDLE_WAIT_MS: u32 = 8;
const STOP_PATIENCE: Duration = Duration::from_secs(2);
const ONE_PICTURE_PATIENCE: Duration = Duration::from_secs(4);
const JPEG_QUALITY: u8 = 60;

pub struct VideoOptions {
    pub monitor_id: String,
    pub max_width: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub draw_pointer: bool,
    pub software_only: bool,
}

pub struct JpegFrame {
    pub width: u32,
    pub height: u32,
    pub jpeg: Vec<u8>,
}

struct Shared {
    stop: AtomicBool,
    ended: AtomicBool,
    key_wanted: AtomicBool,
    held: AtomicBool,
    kbps: AtomicU32,
    label: Mutex<String>,
    hardware: AtomicBool,
    pointer: Mutex<PointerState>,
}

impl Shared {
    fn new(kbps: u32, key_wanted: bool, label: &str) -> Arc<Self> {
        Arc::new(Self {
            stop: AtomicBool::new(false),
            ended: AtomicBool::new(false),
            key_wanted: AtomicBool::new(key_wanted),
            held: AtomicBool::new(false),
            kbps: AtomicU32::new(kbps),
            label: Mutex::new(label.into()),
            hardware: AtomicBool::new(false),
            pointer: Mutex::default(),
        })
    }
}

pub struct StreamHandle {
    shared: Arc<Shared>,
}

impl StreamHandle {
    pub fn request_key_frame(&self) {
        self.shared.key_wanted.store(true, Ordering::SeqCst);
    }

    pub fn set_bitrate(&self, kbps: u32) {
        self.shared.kbps.store(kbps, Ordering::SeqCst);
    }

    pub fn hold(&self, held: bool) {
        self.shared.held.store(held, Ordering::SeqCst);
    }

    pub fn description(&self) -> String {
        self.shared.label.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    pub fn uses_hardware(&self) -> bool {
        self.shared.hardware.load(Ordering::SeqCst)
    }

    pub fn ended(&self) -> bool {
        self.shared.ended.load(Ordering::SeqCst)
    }

    pub fn pointer(&self) -> (Pointer, Option<Arc<Shape>>) {
        let state = self.shared.pointer.lock().unwrap_or_else(PoisonError::into_inner);
        (Pointer { visible: state.visible, x: state.x, y: state.y, shape_number: state.shape_number }, state.shape.clone())
    }
}

impl Drop for StreamHandle {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        let until = Instant::now() + STOP_PATIENCE;
        while !self.shared.ended.load(Ordering::SeqCst) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

struct FineTimer;

impl FineTimer {
    fn start() -> Self {
        let _ = unsafe { timeBeginPeriod(1) };
        Self
    }
}

impl Drop for FineTimer {
    fn drop(&mut self) {
        let _ = unsafe { timeEndPeriod(1) };
    }
}

enum Path {
    Gpu(Box<Converter>),
    Cpu { readback: Readback, frame: Nv12, drawn: Option<(Arc<Shape>, i32, i32)> },
}

struct Pipeline {
    path: Path,
    encoder: Encoder,
    source: (u32, u32),
}

impl Pipeline {
    fn build(duplication: &Duplication, options: &VideoOptions, output: &Arc<Output>, kbps: u32, hardware: bool) -> Result<(Self, String), String> {
        let source = duplication.size;
        let target = scaled_size(source.0, source.1, options.max_width);
        let settings = Settings { size: target, fps: options.fps.max(1), kbps };
        let card = &duplication.monitor.adapter;
        output.resize(target);
        let reason = if !hardware {
            "the hardware encoder gave no picture".to_string()
        } else if options.software_only {
            "the software encoder is selected".to_string()
        } else if !duplication.video_support {
            format!("{} has no video functions", card.name)
        } else {
            let made = Converter::new(&duplication.device, &duplication.context, source, target, settings.fps)
                .and_then(|converter| Encoder::hardware(card, &duplication.device, settings, output).map(|encoder| (converter, encoder)));
            match made {
                Ok((converter, encoder)) => {
                    let label = format!("{} on {}", encoder.name, card.name);
                    return Ok((Self { path: Path::Gpu(Box::new(converter)), encoder, source }, label));
                }
                Err(reason) => reason,
            }
        };
        output.resize(target);
        let readback = Readback::new(&duplication.device, &duplication.context, source)?;
        let encoder = Encoder::software(settings, output)?;
        let label = format!("{} on the processor, screen from {} ({reason})", encoder.name, card.name);
        Ok((Self { path: Path::Cpu { readback, frame: Nv12::new(target.0, target.1), drawn: None }, encoder, source }, label))
    }

    fn take(&mut self, desktop: &ID3D11Texture2D, pointer: Option<&PointerState>) {
        let shown = pointer.filter(|pointer| pointer.visible).and_then(|pointer| pointer.shape.as_ref().map(|shape| (shape, pointer.x, pointer.y)));
        match &mut self.path {
            Path::Gpu(converter) => {
                converter.take(desktop);
                if let Some((shape, x, y)) = shown {
                    converter.draw_pointer(shape, x, y);
                }
            }
            Path::Cpu { readback, drawn, .. } => {
                readback.copy(desktop);
                *drawn = shown.map(|(shape, x, y)| (Arc::clone(shape), x, y));
            }
        }
    }

    fn encode(&mut self, key: bool, kbps: u32) -> Result<(), String> {
        match &mut self.path {
            Path::Gpu(converter) => {
                let picture = converter.convert()?;
                self.encoder.encode(Picture::Texture(&picture), key, kbps)
            }
            Path::Cpu { readback, frame, drawn } => {
                if !readback.read() {
                    return Err("The picture of the screen is not complete.".into());
                }
                let pitch = readback.pitch();
                if let Some((shape, x, y)) = drawn {
                    shape.draw(&mut readback.bytes, pitch, self.source, *x, *y);
                }
                if !frame.fill(&readback.bytes, pitch, self.source) {
                    return Err("The picture of the screen is not complete.".into());
                }
                self.encoder.encode(Picture::Nv12(&frame.bytes), key, kbps)
            }
        }
    }
}

type JpegSink = Box<dyn FnMut(JpegFrame) -> bool + Send>;

enum Wanted {
    Video { options: VideoOptions, sink: FrameSink },
    Jpeg { max_width: u32, fps: u32, sink: JpegSink },
}

struct Request {
    shared: Arc<Shared>,
    wanted: Wanted,
    ready: mpsc::Sender<Result<(), String>>,
}

enum Work {
    Video { options: VideoOptions, output: Arc<Output>, pipeline: Box<Pipeline>, hardware: bool, first_input: Option<Instant>, broken: bool },
    Jpeg { max_width: u32, sink: JpegSink, readback: Readback },
}

struct Client {
    shared: Arc<Shared>,
    work: Work,
    frame_time: Duration,
    next_slot: Instant,
    dirty: bool,
    have_picture: bool,
}

impl Drop for Client {
    fn drop(&mut self) {
        self.shared.ended.store(true, Ordering::SeqCst);
    }
}

fn publish(shared: &Shared, pipeline: &Pipeline, label: String) {
    shared.hardware.store(pipeline.encoder.kind == EncoderKind::Hardware, Ordering::SeqCst);
    *shared.label.lock().unwrap_or_else(PoisonError::into_inner) = label;
}

impl Client {
    fn build(shared: Arc<Shared>, wanted: Wanted, duplication: &Duplication) -> Result<Self, String> {
        let (work, fps) = match wanted {
            Wanted::Video { options, sink } => {
                if !start_media() {
                    return Err("Media Foundation is not installed on this Windows. Install the Media Feature Pack (Windows N) or the Media Foundation feature (Windows Server).".into());
                }
                let output = Output::new(sink);
                let (pipeline, label) = Pipeline::build(duplication, &options, &output, shared.kbps.load(Ordering::SeqCst), true)?;
                publish(&shared, &pipeline, label);
                let fps = options.fps;
                (Work::Video { options, output, pipeline: Box::new(pipeline), hardware: true, first_input: None, broken: false }, fps)
            }
            Wanted::Jpeg { max_width, fps, sink } => (Work::Jpeg { max_width, sink, readback: Readback::new(&duplication.device, &duplication.context, duplication.size)? }, fps),
        };
        Ok(Self { shared, work, frame_time: Duration::from_secs_f64(1.0 / f64::from(fps.max(1))), next_slot: Instant::now(), dirty: false, have_picture: false })
    }

    fn rebuild(&mut self, duplication: &Duplication, with_hardware: bool) -> bool {
        self.have_picture = false;
        self.dirty = false;
        match &mut self.work {
            Work::Video { options, output, pipeline, hardware, first_input, broken } => {
                *hardware = *hardware && with_hardware;
                *broken = false;
                *first_input = None;
                match Pipeline::build(duplication, options, output, self.shared.kbps.load(Ordering::SeqCst), *hardware) {
                    Ok((built, label)) => {
                        **pipeline = built;
                        publish(&self.shared, pipeline, label);
                        self.shared.key_wanted.store(true, Ordering::SeqCst);
                        true
                    }
                    Err(_) => false,
                }
            }
            Work::Jpeg { readback, .. } => match Readback::new(&duplication.device, &duplication.context, duplication.size) {
                Ok(made) => {
                    *readback = made;
                    true
                }
                Err(_) => false,
            },
        }
    }

    fn wanted(&self) -> bool {
        if self.shared.stop.load(Ordering::SeqCst) {
            return false;
        }
        match &self.work {
            Work::Video { output, .. } => output.is_open(),
            Work::Jpeg { .. } => true,
        }
    }

    fn hardware_failed(&self) -> bool {
        match &self.work {
            Work::Video { output, pipeline, first_input, broken, .. } => {
                let stalled = first_input.is_some_and(|at| at.elapsed() > HARDWARE_PATIENCE) && output.frames() == 0;
                pipeline.encoder.kind == EncoderKind::Hardware && (pipeline.encoder.failed() || stalled || *broken)
            }
            Work::Jpeg { .. } => false,
        }
    }

    fn take(&mut self, duplication: &Duplication, texture: &ID3D11Texture2D, picture_changed: bool, pointer_changed: bool) {
        if pointer_changed {
            *self.shared.pointer.lock().unwrap_or_else(PoisonError::into_inner) = duplication.pointer.clone();
        }
        match &mut self.work {
            Work::Video { options, pipeline, .. } => {
                if picture_changed || !self.have_picture || (pointer_changed && options.draw_pointer) {
                    pipeline.take(texture, options.draw_pointer.then_some(&duplication.pointer));
                    self.have_picture = true;
                    self.dirty = true;
                }
            }
            Work::Jpeg { readback, .. } => {
                if picture_changed || pointer_changed || !self.have_picture {
                    readback.copy(texture);
                    self.have_picture = true;
                    self.dirty = true;
                }
            }
        }
    }

    fn wait(&self, now: Instant) -> u32 {
        if self.dirty { (self.next_slot.saturating_duration_since(now).as_millis() as u32).clamp(1, IDLE_WAIT_MS) } else { IDLE_WAIT_MS }
    }

    fn send(&mut self, duplication: &Duplication) -> bool {
        if !self.have_picture || Instant::now() < self.next_slot {
            return true;
        }
        match &mut self.work {
            Work::Video { output, pipeline, first_input, broken, .. } => {
                if !pipeline.encoder.ready() {
                    return true;
                }
                let missing = output.take_key_missing();
                let key_wanted = self.shared.key_wanted.load(Ordering::SeqCst);
                if !missing && !key_wanted && (!self.dirty || self.shared.held.load(Ordering::SeqCst)) {
                    return true;
                }
                let key = self.shared.key_wanted.swap(false, Ordering::SeqCst) || missing;
                match pipeline.encode(key, self.shared.kbps.load(Ordering::SeqCst)) {
                    Ok(()) => {
                        first_input.get_or_insert_with(Instant::now);
                        self.dirty = false;
                        self.next_slot = next_slot(self.next_slot, Instant::now(), self.frame_time);
                        true
                    }
                    Err(_) if pipeline.encoder.kind == EncoderKind::Hardware => {
                        *broken = true;
                        true
                    }
                    Err(_) => false,
                }
            }
            Work::Jpeg { max_width, sink, readback } => {
                if !self.dirty {
                    return true;
                }
                self.dirty = false;
                self.next_slot = Instant::now() + self.frame_time;
                if !readback.read() {
                    return true;
                }
                match jpeg_of(duplication, readback, *max_width, true) {
                    Some(frame) => sink(frame),
                    None => true,
                }
            }
        }
    }
}

fn next_slot(slot: Instant, now: Instant, frame_time: Duration) -> Instant {
    (slot + frame_time).clamp(now + frame_time / 2, now + frame_time - frame_time / 8)
}

fn jpeg_of(duplication: &Duplication, readback: &mut Readback, max_width: u32, draw_pointer: bool) -> Option<JpegFrame> {
    let source = duplication.size;
    let pitch = readback.pitch();
    if draw_pointer && duplication.pointer.visible && let Some(shape) = &duplication.pointer.shape {
        shape.draw(&mut readback.bytes, pitch, source, duplication.pointer.x, duplication.pointer.y);
    }
    let target = scaled_size(source.0, source.1, max_width);
    let scaled = scaled_bgra(&readback.bytes, pitch, source, target)?;
    Some(JpegFrame { width: target.0, height: target.1, jpeg: jpeg(&scaled, target.0, target.1, JPEG_QUALITY)? })
}

type KeptShape = (u64, Arc<Shape>);

static SHAPES: Mutex<Option<HashMap<String, KeptShape>>> = Mutex::new(None);

fn keep_shape(monitor_id: &str, pointer: &PointerState) {
    let Some(shape) = &pointer.shape else { return };
    let mut shapes = SHAPES.lock().unwrap_or_else(PoisonError::into_inner);
    let shapes = shapes.get_or_insert_with(HashMap::new);
    if shapes.get(monitor_id).is_none_or(|(number, _)| *number != pointer.shape_number) {
        shapes.insert(monitor_id.to_string(), (pointer.shape_number, Arc::clone(shape)));
    }
}

fn forget_shape(monitor_id: &str) {
    if let Some(shapes) = SHAPES.lock().unwrap_or_else(PoisonError::into_inner).as_mut() {
        shapes.remove(monitor_id);
    }
}

pub fn pointer_shape(monitor_id: &str) -> Option<KeptShape> {
    SHAPES.lock().unwrap_or_else(PoisonError::into_inner).as_ref()?.get(monitor_id).cloned()
}

static SOURCES: Mutex<Option<HashMap<String, mpsc::Sender<Request>>>> = Mutex::new(None);

fn leave(monitor_id: &str, requests: &mpsc::Receiver<Request>) -> Option<Request> {
    let mut sources = SOURCES.lock().unwrap_or_else(PoisonError::into_inner);
    match requests.try_recv() {
        Ok(request) => Some(request),
        Err(_) => {
            if let Some(sources) = sources.as_mut() {
                sources.remove(monitor_id);
            }
            None
        }
    }
}

fn refuse(monitor_id: &str, requests: &mpsc::Receiver<Request>, error: &str, first: Request) {
    let mut next = Some(first);
    while let Some(request) = next {
        let _ = request.ready.send(Err(error.to_string()));
        next = leave(monitor_id, requests);
    }
}

fn source_thread(monitor_id: String, requests: mpsc::Receiver<Request>) {
    let _timer = FineTimer::start();
    let mut waiting = leave(&monitor_id, &requests);
    'source: while let Some(first) = waiting.take() {
        let mut duplication = match Duplication::open(&monitor_id) {
            Ok(duplication) => duplication,
            Err(error) => {
                refuse(&monitor_id, &requests, &error, first);
                return;
            }
        };
        let mut clients: Vec<Client> = Vec::new();
        let mut joining = vec![first];
        let mut lost = None;
        loop {
            joining.extend(requests.try_iter());
            if !joining.is_empty() {
                if !clients.is_empty() {
                    match duplication.reopen() {
                        Ok(Reopened::Changed) => clients.retain_mut(|client| client.rebuild(&duplication, true)),
                        Ok(_) => {}
                        Err(_) => {
                            lost.get_or_insert_with(Instant::now);
                        }
                    }
                }
                for request in joining.drain(..) {
                    match Client::build(Arc::clone(&request.shared), request.wanted, &duplication) {
                        Ok(client) => {
                            let _ = request.ready.send(Ok(()));
                            clients.push(client);
                        }
                        Err(error) => {
                            let _ = request.ready.send(Err(error));
                        }
                    }
                }
            }
            clients.retain(Client::wanted);
            clients.retain_mut(|client| !client.hardware_failed() || client.rebuild(&duplication, false));
            if clients.is_empty() {
                drop(duplication);
                forget_shape(&monitor_id);
                waiting = leave(&monitor_id, &requests);
                continue 'source;
            }
            let now = Instant::now();
            let wait = clients.iter().map(|client| client.wait(now)).min().unwrap_or(IDLE_WAIT_MS);
            match duplication.next(wait) {
                Next::Lost => match reopen(&mut duplication, &mut lost) {
                    None => clients.clear(),
                    Some(Reopened::NotYet | Reopened::Same) => {}
                    Some(Reopened::Changed) => clients.retain_mut(|client| client.rebuild(&duplication, true)),
                },
                Next::Picture { texture, picture_changed, pointer_changed } => {
                    if pointer_changed {
                        keep_shape(&monitor_id, &duplication.pointer);
                    }
                    for client in &mut clients {
                        client.take(&duplication, &texture, picture_changed, pointer_changed);
                    }
                    drop(texture);
                    duplication.release();
                }
                Next::Nothing => {}
            }
            clients.retain_mut(|client| client.send(&duplication));
        }
    }
}

fn reopen(duplication: &mut Duplication, since: &mut Option<Instant>) -> Option<Reopened> {
    let started = *since.get_or_insert_with(Instant::now);
    if started.elapsed() > LOST_PATIENCE {
        return None;
    }
    std::thread::sleep(Duration::from_millis(40));
    match duplication.reopen() {
        Ok(reopened) => {
            *since = None;
            Some(reopened)
        }
        Err(_) => Some(Reopened::NotYet),
    }
}

fn start(monitor_id: &str, shared: Arc<Shared>, wanted: Wanted) -> Result<StreamHandle, String> {
    let (ready, started) = mpsc::channel();
    let mut request = Some(Request { shared: Arc::clone(&shared), wanted, ready });
    {
        let mut sources = SOURCES.lock().unwrap_or_else(PoisonError::into_inner);
        let sources = sources.get_or_insert_with(HashMap::new);
        if let Some(source) = sources.get(monitor_id)
            && let Some(sent) = request.take()
            && let Err(refused) = source.send(sent)
        {
            request = Some(refused.0);
        }
        if let Some(sent) = request.take() {
            let (source, requests) = mpsc::channel();
            let _ = source.send(sent);
            let id = monitor_id.to_string();
            std::thread::Builder::new().name("remote-screen-capture".into()).spawn(move || source_thread(id, requests)).map_err(|error| error.to_string())?;
            sources.insert(monitor_id.to_string(), source);
        }
    }
    match started.recv_timeout(START_PATIENCE) {
        Ok(Ok(())) => Ok(StreamHandle { shared }),
        Ok(Err(error)) => Err(error),
        Err(_) => {
            shared.stop.store(true, Ordering::SeqCst);
            Err("The screen capture did not start in time.".into())
        }
    }
}

pub fn start_video(options: VideoOptions, sink: impl FnMut(EncodedFrame) -> bool + Send + 'static) -> Result<StreamHandle, String> {
    let shared = Shared::new(options.bitrate_kbps, true, "");
    let monitor_id = options.monitor_id.clone();
    start(&monitor_id, shared, Wanted::Video { options, sink: Box::new(sink) })
}

pub fn start_jpeg(monitor_id: String, max_width: u32, fps: u32, sink: impl FnMut(JpegFrame) -> bool + Send + 'static) -> Result<StreamHandle, String> {
    start(&monitor_id, Shared::new(0, false, "JPEG pictures"), Wanted::Jpeg { max_width, fps, sink: Box::new(sink) })
}

pub fn capture_jpeg(monitor_id: &str, max_width: u32) -> Result<JpegFrame, String> {
    let (found, picture) = mpsc::channel();
    let stream = start_jpeg(monitor_id.to_string(), max_width, 30, move |frame| {
        let _ = found.send(frame);
        false
    })?;
    let frame = picture.recv_timeout(ONE_PICTURE_PATIENCE).map_err(|_| "The screen capture gave no image.".to_string());
    drop(stream);
    frame
}
