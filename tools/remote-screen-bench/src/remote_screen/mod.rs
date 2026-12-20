//! A synthetic display for the app's H.264 encoder. `video` is the app's file, included without a change; this module
//! gives it picture frames at the frame rate of a display, as ScreenCaptureKit does in the app, and puts the time of
//! each frame into the encoded frame (an H.264 SEI message, which a decoder ignores), so a viewer can measure the
//! delay of each frame.
#![allow(unsafe_code)]

pub mod stream;
#[path = "../../../../crates/tauri-shell/src/remote_screen/video.rs"]
mod video;

use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use codebot_host::remote_screen::{VideoControl, VideoFrame, VideoSink, VideoStream};
use objc2_foundation::{NSDictionary, NSString};
use stream::{CmTime, Context};

const NV12_VIDEO_RANGE: u32 = 0x3432_3076;
const MARKER_AT: usize = 16;
const MARKER_SIDE: usize = 64;

#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C" {
    fn CVPixelBufferCreate(
        allocator: *const c_void,
        width: usize,
        height: usize,
        format: u32,
        attributes: *const c_void,
        out: *mut *mut c_void,
    ) -> i32;
    fn CVPixelBufferLockBaseAddress(buffer: *mut c_void, flags: u64) -> i32;
    fn CVPixelBufferUnlockBaseAddress(buffer: *mut c_void, flags: u64) -> i32;
    fn CVPixelBufferGetBaseAddressOfPlane(buffer: *mut c_void, plane: usize) -> *mut c_void;
    fn CVPixelBufferGetBytesPerRowOfPlane(buffer: *mut c_void, plane: usize) -> usize;
}

#[link(name = "CoreMedia", kind = "framework")]
unsafe extern "C" {
    fn CMClockGetHostTimeClock() -> *mut c_void;
    fn CMClockGetTime(clock: *mut c_void) -> CmTime;
}

pub fn wall_us() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_micros() as u64)
}

/// One picture of the synthetic display (an IOSurface pixel buffer, NV12 video range, as ScreenCaptureKit gives).
pub struct Frame(*mut c_void);

// SAFETY: the buffer is only locked and written by the pump thread, and read by the encoder.
unsafe impl Send for Frame {}
unsafe impl Sync for Frame {}

impl Frame {
    /// Reads a raw NV12 file (`width * height` luma bytes, then `width * height / 2` chroma bytes).
    pub fn load(path: &std::path::Path, width: usize, height: usize) -> Result<Self, String> {
        let bytes = std::fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
        if bytes.len() != width * height * 3 / 2 {
            return Err(format!("{}: the size is not {width}x{height} NV12", path.display()));
        }
        let surface: objc2::rc::Retained<NSDictionary<NSString, NSString>> = NSDictionary::new();
        let attributes = NSDictionary::from_slices(&[&*NSString::from_str("IOSurfaceProperties")], &[&*surface]);
        let mut buffer = std::ptr::null_mut();
        // SAFETY: a CoreVideo create call with an out pointer; the planes are written inside their sizes.
        unsafe {
            let status = CVPixelBufferCreate(
                std::ptr::null(),
                width,
                height,
                NV12_VIDEO_RANGE,
                (&*attributes as *const NSDictionary<NSString, NSDictionary<NSString, NSString>>).cast(),
                &mut buffer,
            );
            if status != 0 || buffer.is_null() {
                return Err(format!("CVPixelBufferCreate failed: {status}"));
            }
            CVPixelBufferLockBaseAddress(buffer, 0);
            for (plane, rows, offset) in [(0usize, height, 0usize), (1, height / 2, width * height)] {
                let base = CVPixelBufferGetBaseAddressOfPlane(buffer, plane).cast::<u8>();
                let stride = CVPixelBufferGetBytesPerRowOfPlane(buffer, plane);
                for row in 0..rows {
                    let source = &bytes[offset + row * width..offset + (row + 1) * width];
                    std::ptr::copy_nonoverlapping(source.as_ptr(), base.add(row * stride), width);
                }
            }
            CVPixelBufferUnlockBaseAddress(buffer, 0);
        }
        Ok(Self(buffer))
    }

    /// Draws the marker square: white when `on`, else black. A pointer press of the viewer changes it.
    fn mark(&self, on: bool) {
        // SAFETY: the square is inside the luma plane (the smallest test picture is 1920x1080).
        unsafe {
            CVPixelBufferLockBaseAddress(self.0, 0);
            let base = CVPixelBufferGetBaseAddressOfPlane(self.0, 0).cast::<u8>();
            let stride = CVPixelBufferGetBytesPerRowOfPlane(self.0, 0);
            for row in MARKER_AT..MARKER_AT + MARKER_SIDE {
                std::ptr::write_bytes(base.add(row * stride + MARKER_AT), if on { 235 } else { 16 }, MARKER_SIDE);
            }
            CVPixelBufferUnlockBaseAddress(self.0, 0);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Content {
    /// A turning 3D model: each frame is new.
    Model,
    /// A text page that scrolls: each frame is new.
    Scroll,
    /// A still picture with a text cursor that blinks twice a second.
    Still,
    /// 3 seconds still, then 3 seconds of the turning model, again and again.
    Cad,
}

pub struct Source {
    pub frames: Vec<Frame>,
    pub size: (usize, usize),
    pub content: Content,
}

struct Submit {
    pts: i64,
    us: u64,
    marker: u64,
    input_us: u64,
}

/// What the display, the encoder and the statistics share.
#[derive(Default)]
pub struct Shared {
    /// How many pointer presses came from the viewer. The marker square is white while the number is odd.
    pub marker: AtomicU64,
    /// When the last pointer press came (wall clock, microseconds).
    pub input_us: AtomicU64,
    pub inputs: AtomicU64,
    pub submitted: AtomicU64,
    pub encoded: AtomicU64,
    pub bytes: AtomicU64,
    pub key_frames: AtomicU64,
    pub key_requests: AtomicU64,
    pub holds: AtomicU64,
    pub held_us: AtomicU64,
    held_since_us: AtomicU64,
    pub bitrate_kbps: AtomicU32,
    /// Pictures that the encoder took and gave no frame for.
    pub resyncs: AtomicU64,
    repeat_us: AtomicU64,
    last: Mutex<(u64, u64)>,
    pub streams: AtomicU64,
    pub encode_us: Mutex<Vec<u32>>,
    pub frame_bytes: Mutex<Vec<u32>>,
    fifo: Mutex<VecDeque<Submit>>,
}

fn host_time() -> CmTime {
    // SAFETY: plain CoreMedia calls.
    unsafe { CMClockGetTime(CMClockGetHostTimeClock()) }
}

struct Guard {
    stop: Arc<AtomicBool>,
    context: Arc<Context>,
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.context.stopped.store(true, Ordering::SeqCst);
        if let Some(video) = &self.context.video {
            video.end();
        }
    }
}

struct Control {
    inner: video::Control,
    shared: Arc<Shared>,
}

impl VideoControl for Control {
    fn hold(&self, held: bool) -> bool {
        if std::env::var_os("BENCH_NO_HOLD").is_some() {
            return false;
        }
        let now = wall_us();
        let since = self.shared.held_since_us.swap(if held { now } else { 0 }, Ordering::SeqCst);
        if held && since == 0 {
            self.shared.holds.fetch_add(1, Ordering::SeqCst);
        }
        if since != 0 {
            self.shared.held_us.fetch_add(now.saturating_sub(since), Ordering::SeqCst);
        }
        self.inner.hold(held)
    }

    fn request_key_frame(&self) {
        self.shared.key_requests.fetch_add(1, Ordering::SeqCst);
        // The app encodes the last picture again as a key frame: one more encoded frame without a new picture.
        self.shared.repeat_us.store(wall_us(), Ordering::SeqCst);
        self.inner.request_key_frame();
    }

    fn set_bitrate(&self, kbps: u32) {
        self.shared.bitrate_kbps.store(kbps, Ordering::SeqCst);
        self.inner.set_bitrate(kbps);
    }
}

/// The SEI message (user data, unregistered) with the times of a frame, as one length-prefixed NAL unit.
fn sei(text: &str) -> Vec<u8> {
    let payload = 16 + text.len().min(200);
    let mut unit = Vec::with_capacity(8 + payload);
    unit.extend_from_slice(&((3 + payload + 1) as u32).to_be_bytes());
    unit.extend_from_slice(&[0x06, 0x05, payload as u8]);
    unit.extend_from_slice(b"CodeBotBenchSEI1");
    unit.extend_from_slice(&text.as_bytes()[..text.len().min(200)]);
    unit.push(0x80);
    unit
}

/// Starts the synthetic display and the app's encoder: the encoded frames go to `sink`.
pub fn start(source: Arc<Source>, shared: Arc<Shared>, fps: u32, bitrate_kbps: u32, sink: VideoSink) -> VideoStream {
    let (encoded_tx, mut encoded) = tokio::sync::mpsc::unbounded_channel::<VideoFrame>();
    let context = Arc::new(Context {
        video: Some(video::Video::new(fps, bitrate_kbps, encoded_tx)),
        stopped: AtomicBool::new(false),
    });
    // The app leaks one count for the encoder's callback, too.
    let refcon: *const Context = Arc::into_raw(Arc::clone(&context));
    if let Some(video) = &context.video {
        video.set_refcon(refcon.cast_mut().cast());
    }
    shared.bitrate_kbps.store(bitrate_kbps, Ordering::SeqCst);
    if std::env::var("BENCH_STILL_REFRESH").as_deref() != Ok("0") {
        video::watch_still(Arc::downgrade(&context));
    }
    shared.streams.fetch_add(1, Ordering::SeqCst);
    shared.fifo.lock().unwrap_or_else(PoisonError::into_inner).clear();
    let stop = Arc::new(AtomicBool::new(false));

    let forward = Arc::clone(&shared);
    tokio::spawn(async move {
        while let Some(mut frame) = encoded.recv().await {
            let now = wall_us();
            if frame.data.len() < 8 {
                continue;
            }
            let pts = i64::from_be_bytes(frame.data[..8].try_into().unwrap_or([0; 8]));
            frame.data.drain(..8);
            let entry = {
                let mut fifo = forward.fifo.lock().unwrap_or_else(PoisonError::into_inner);
                while fifo.front().is_some_and(|front| front.pts < pts) {
                    fifo.pop_front();
                    forward.resyncs.fetch_add(1, Ordering::SeqCst);
                }
                if fifo.front().is_some_and(|front| front.pts == pts) { fifo.pop_front() } else { None }
            };
            let (submit, marker, input_us) = match entry {
                Some(entry) => {
                    *forward.last.lock().unwrap_or_else(PoisonError::into_inner) = (entry.marker, entry.input_us);
                    (entry.us, entry.marker, entry.input_us)
                }
                // A repeat of the last picture as a key frame.
                None => {
                    let last = *forward.last.lock().unwrap_or_else(PoisonError::into_inner);
                    (forward.repeat_us.load(Ordering::SeqCst).min(now), last.0, last.1)
                }
            };
            forward.encoded.fetch_add(1, Ordering::SeqCst);
            forward.bytes.fetch_add(frame.data.len() as u64, Ordering::SeqCst);
            if frame.key {
                forward.key_frames.fetch_add(1, Ordering::SeqCst);
            }
            forward.encode_us.lock().unwrap_or_else(PoisonError::into_inner).push(now.saturating_sub(submit) as u32);
            forward.frame_bytes.lock().unwrap_or_else(PoisonError::into_inner).push(frame.data.len() as u32);
            let bitrate = forward.bitrate_kbps.load(Ordering::SeqCst);
            let mut data = sei(&format!("s={submit};e={now};m={marker};i={input_us};b={bitrate};"));
            data.extend_from_slice(&frame.data);
            frame.data = data;
            if sink.send(frame).is_err() {
                break;
            }
        }
    });

    let pump_context = Arc::clone(&context);
    let pump_shared = Arc::clone(&shared);
    let pump_stop = Arc::clone(&stop);
    std::thread::spawn(move || pump(&source, &pump_shared, &pump_context, &pump_stop, fps));

    let control = Arc::new(Control { inner: video::Control(Arc::clone(&context)), shared });
    VideoStream { guard: Box::new(Guard { stop, context }), control }
}

/// The display: a new picture at each tick of the frame rate, when the picture changed.
fn pump(source: &Source, shared: &Shared, context: &Context, stop: &AtomicBool, fps: u32) {
    let interval = Duration::from_nanos(1_000_000_000 / u64::from(fps.max(1)));
    let started = Instant::now();
    let mut next = started;
    let mut index = 0usize;
    let mut last_marker = u64::MAX;
    let mut blink = false;
    let mut last_blink = started;
    let count = source.frames.len();
    while !stop.load(Ordering::SeqCst) {
        next += interval;
        let now = Instant::now();
        if next > now {
            let wait = next - now;
            if wait > Duration::from_micros(300) {
                std::thread::sleep(wait - Duration::from_micros(200));
            }
            while Instant::now() < next {
                std::hint::spin_loop();
            }
        } else if now - next > interval * 5 {
            next = now;
        }
        let marker = shared.marker.load(Ordering::SeqCst);
        let moving = match source.content {
            Content::Model | Content::Scroll => true,
            Content::Still => false,
            Content::Cad => started.elapsed().as_secs() % 6 >= 3,
        };
        let frame = if moving {
            index = (index + 1) % count;
            &source.frames[index]
        } else {
            let blinked = source.content == Content::Still && count > 1 && last_blink.elapsed() >= Duration::from_millis(500);
            if blinked {
                blink = !blink;
                last_blink = Instant::now();
            }
            if marker == last_marker && !blinked {
                continue;
            }
            if source.content == Content::Still { &source.frames[usize::from(blink) % count] } else { &source.frames[index] }
        };
        last_marker = marker;
        frame.mark(marker % 2 == 1);
        let input_us = shared.input_us.load(Ordering::SeqCst);
        let time = host_time();
        shared.fifo.lock().unwrap_or_else(PoisonError::into_inner).push_back(Submit { pts: time.value, us: wall_us(), marker, input_us });
        shared.submitted.fetch_add(1, Ordering::SeqCst);
        if let Some(video) = &context.video {
            video.frame(frame.0, time, source.size);
        }
    }
}
