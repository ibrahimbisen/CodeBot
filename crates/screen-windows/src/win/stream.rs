use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::thread::JoinHandle;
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
    key_wanted: AtomicBool,
    kbps: AtomicU32,
    label: Mutex<String>,
    hardware: AtomicBool,
    pointer: Mutex<PointerState>,
}

pub struct StreamHandle {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl StreamHandle {
    pub fn request_key_frame(&self) {
        self.shared.key_wanted.store(true, Ordering::SeqCst);
    }

    pub fn set_bitrate(&self, kbps: u32) {
        self.shared.kbps.store(kbps, Ordering::SeqCst);
    }

    pub fn description(&self) -> String {
        self.shared.label.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    pub fn uses_hardware(&self) -> bool {
        self.shared.hardware.load(Ordering::SeqCst)
    }

    pub fn pointer(&self) -> (Pointer, Option<Arc<Shape>>) {
        let state = self.shared.pointer.lock().unwrap_or_else(PoisonError::into_inner);
        (Pointer { visible: state.visible, x: state.x, y: state.y, shape_number: state.shape_number }, state.shape.clone())
    }
}

impl Drop for StreamHandle {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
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
    Cpu { readback: Readback, frame: Nv12 },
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
        Ok((Self { path: Path::Cpu { readback, frame: Nv12::new(target.0, target.1) }, encoder, source }, label))
    }

    fn take(&mut self, desktop: &ID3D11Texture2D, pointer: Option<&PointerState>) -> bool {
        let drawn = pointer.filter(|pointer| pointer.visible).and_then(|pointer| pointer.shape.as_ref().map(|shape| (shape, pointer.x, pointer.y)));
        match &mut self.path {
            Path::Gpu(converter) => {
                converter.take(desktop);
                if let Some((shape, x, y)) = drawn {
                    converter.draw_pointer(shape, x, y);
                }
                true
            }
            Path::Cpu { readback, .. } => {
                if !readback.take(desktop) {
                    return false;
                }
                if let Some((shape, x, y)) = drawn {
                    let pitch = readback.pitch();
                    shape.draw(&mut readback.bytes, pitch, self.source, x, y);
                }
                true
            }
        }
    }

    fn encode(&mut self, key: bool, kbps: u32) -> Result<(), String> {
        match &mut self.path {
            Path::Gpu(converter) => {
                let picture = converter.convert()?;
                self.encoder.encode(Picture::Texture(&picture), key, kbps)
            }
            Path::Cpu { readback, frame } => {
                if !frame.fill(&readback.bytes, readback.pitch(), self.source) {
                    return Err("The picture of the screen is not complete.".into());
                }
                self.encoder.encode(Picture::Nv12(&frame.bytes), key, kbps)
            }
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

fn video_thread(options: VideoOptions, shared: Arc<Shared>, sink: FrameSink, ready: mpsc::Sender<Result<(), String>>) {
    if !start_media() {
        let _ = ready.send(Err("Media Foundation is not installed on this Windows. Install the Media Feature Pack (Windows N) or the Media Foundation feature (Windows Server).".into()));
        return;
    }
    let _timer = FineTimer::start();
    let output = Output::new(sink);
    let started = Duplication::open(&options.monitor_id).and_then(|duplication| {
        let built = Pipeline::build(&duplication, &options, &output, shared.kbps.load(Ordering::SeqCst), true)?;
        Ok((duplication, built))
    });
    let (mut duplication, (mut pipeline, label)) = match started {
        Ok(started) => started,
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    let publish = |pipeline: &Pipeline, label: String| {
        shared.hardware.store(pipeline.encoder.kind == EncoderKind::Hardware, Ordering::SeqCst);
        *shared.label.lock().unwrap_or_else(PoisonError::into_inner) = label;
    };
    publish(&pipeline, label);
    let _ = ready.send(Ok(()));
    let frame_time = Duration::from_secs_f64(1.0 / f64::from(options.fps.max(1)));
    let mut next_slot = Instant::now();
    let mut dirty = false;
    let mut have_picture = false;
    let mut hardware = true;
    let mut lost = None;
    let mut first_input: Option<Instant> = None;
    let mut broken = false;
    while !shared.stop.load(Ordering::SeqCst) && output.is_open() {
        let stalled = first_input.is_some_and(|at| at.elapsed() > HARDWARE_PATIENCE) && output.frames() == 0;
        if pipeline.encoder.kind == EncoderKind::Hardware && (pipeline.encoder.failed() || stalled || broken) {
            hardware = false;
            broken = false;
            match Pipeline::build(&duplication, &options, &output, shared.kbps.load(Ordering::SeqCst), false) {
                Ok((built, label)) => {
                    pipeline = built;
                    publish(&pipeline, label);
                    have_picture = false;
                    first_input = None;
                    shared.key_wanted.store(true, Ordering::SeqCst);
                }
                Err(_) => break,
            }
        }
        let now = Instant::now();
        let wait = if dirty { (next_slot.saturating_duration_since(now).as_millis() as u32).clamp(1, IDLE_WAIT_MS) } else { IDLE_WAIT_MS };
        match duplication.next(wait) {
            Next::Lost => match reopen(&mut duplication, &mut lost) {
                None => break,
                Some(Reopened::NotYet | Reopened::Same) => {}
                Some(Reopened::Changed) => match Pipeline::build(&duplication, &options, &output, shared.kbps.load(Ordering::SeqCst), hardware) {
                    Ok((built, label)) => {
                        pipeline = built;
                        publish(&pipeline, label);
                        have_picture = false;
                        first_input = None;
                        shared.key_wanted.store(true, Ordering::SeqCst);
                    }
                    Err(_) => break,
                },
            },
            Next::Picture { texture, picture_changed, pointer_changed } => {
                if pointer_changed {
                    *shared.pointer.lock().unwrap_or_else(PoisonError::into_inner) = duplication.pointer.clone();
                }
                if picture_changed || !have_picture || (pointer_changed && options.draw_pointer) {
                    let pointer = options.draw_pointer.then_some(&duplication.pointer);
                    if pipeline.take(&texture, pointer) {
                        have_picture = true;
                        dirty = true;
                    }
                }
                drop(texture);
                duplication.release();
            }
            Next::Nothing => {}
        }
        if !have_picture || !pipeline.encoder.ready() || Instant::now() < next_slot {
            continue;
        }
        let missing = output.take_key_missing();
        if !dirty && !missing && !shared.key_wanted.load(Ordering::SeqCst) {
            continue;
        }
        let key = shared.key_wanted.swap(false, Ordering::SeqCst) || missing;
        match pipeline.encode(key, shared.kbps.load(Ordering::SeqCst)) {
            Ok(()) => {
                first_input.get_or_insert_with(Instant::now);
                dirty = false;
                next_slot = Instant::now() + frame_time;
            }
            Err(_) if pipeline.encoder.kind == EncoderKind::Hardware => broken = true,
            Err(_) => break,
        }
    }
}

pub fn start_video(options: VideoOptions, sink: impl FnMut(EncodedFrame) -> bool + Send + 'static) -> Result<StreamHandle, String> {
    let shared = Arc::new(Shared {
        stop: AtomicBool::new(false),
        key_wanted: AtomicBool::new(true),
        kbps: AtomicU32::new(options.bitrate_kbps),
        label: Mutex::default(),
        hardware: AtomicBool::new(false),
        pointer: Mutex::default(),
    });
    let (ready, started) = mpsc::channel();
    let for_thread = Arc::clone(&shared);
    let thread = std::thread::Builder::new()
        .name("remote-screen-video".into())
        .spawn(move || video_thread(options, for_thread, Box::new(sink), ready))
        .map_err(|error| error.to_string())?;
    let handle = StreamHandle { shared, thread: Some(thread) };
    match started.recv_timeout(START_PATIENCE) {
        Ok(Ok(())) => Ok(handle),
        Ok(Err(error)) => Err(error),
        Err(_) => Err("The screen capture did not start in time.".into()),
    }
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

pub fn capture_jpeg(monitor_id: &str, max_width: u32) -> Result<JpegFrame, String> {
    let mut duplication = Duplication::open(monitor_id)?;
    let mut readback = Readback::new(&duplication.device, &duplication.context, duplication.size)?;
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        match duplication.next(200) {
            Next::Picture { texture, .. } => {
                let read = readback.take(&texture);
                drop(texture);
                duplication.release();
                if read {
                    return jpeg_of(&duplication, &mut readback, max_width, true).ok_or_else(|| "The screen capture gave an image that is not valid.".to_string());
                }
            }
            Next::Nothing => {}
            Next::Lost => return Err("The screen capture stopped.".into()),
        }
    }
    Err("The screen capture gave no image.".into())
}

fn jpeg_thread(monitor_id: String, max_width: u32, fps: u32, shared: Arc<Shared>, mut sink: Box<dyn FnMut(JpegFrame) -> bool + Send>, ready: mpsc::Sender<Result<(), String>>) {
    let _timer = FineTimer::start();
    let started = Duplication::open(&monitor_id).and_then(|duplication| {
        let readback = Readback::new(&duplication.device, &duplication.context, duplication.size)?;
        Ok((duplication, readback))
    });
    let (mut duplication, mut readback) = match started {
        Ok(started) => started,
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    let _ = ready.send(Ok(()));
    let frame_time = Duration::from_secs_f64(1.0 / f64::from(fps.max(1)));
    let mut next_slot = Instant::now();
    let mut lost = None;
    let mut have_picture = false;
    while !shared.stop.load(Ordering::SeqCst) {
        let wait = (next_slot.saturating_duration_since(Instant::now()).as_millis() as u32).clamp(1, 50);
        match duplication.next(wait) {
            Next::Lost => match reopen(&mut duplication, &mut lost) {
                None => break,
                Some(Reopened::NotYet | Reopened::Same) => {}
                Some(Reopened::Changed) => match Readback::new(&duplication.device, &duplication.context, duplication.size) {
                    Ok(made) => {
                        readback = made;
                        have_picture = false;
                    }
                    Err(_) => break,
                },
            },
            Next::Picture { texture, picture_changed, pointer_changed } => {
                let wanted = (picture_changed || pointer_changed || !have_picture) && Instant::now() >= next_slot;
                let read = wanted && readback.take(&texture);
                drop(texture);
                duplication.release();
                if read {
                    have_picture = true;
                    next_slot = Instant::now() + frame_time;
                    if let Some(frame) = jpeg_of(&duplication, &mut readback, max_width, true)
                        && !sink(frame)
                    {
                        break;
                    }
                }
            }
            Next::Nothing => {}
        }
    }
}

pub fn start_jpeg(monitor_id: String, max_width: u32, fps: u32, sink: impl FnMut(JpegFrame) -> bool + Send + 'static) -> Result<StreamHandle, String> {
    let shared = Arc::new(Shared {
        stop: AtomicBool::new(false),
        key_wanted: AtomicBool::new(false),
        kbps: AtomicU32::new(0),
        label: Mutex::new("JPEG pictures".into()),
        hardware: AtomicBool::new(false),
        pointer: Mutex::default(),
    });
    let (ready, started) = mpsc::channel();
    let for_thread = Arc::clone(&shared);
    let thread = std::thread::Builder::new()
        .name("remote-screen-jpeg".into())
        .spawn(move || jpeg_thread(monitor_id, max_width, fps, for_thread, Box::new(sink), ready))
        .map_err(|error| error.to_string())?;
    let handle = StreamHandle { shared, thread: Some(thread) };
    match started.recv_timeout(START_PATIENCE) {
        Ok(Ok(())) => Ok(handle),
        Ok(Err(error)) => Err(error),
        Err(_) => Err("The screen capture did not start in time.".into()),
    }
}
