use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use codebot_host::remote_screen::{VideoOptions, VideoSink, VideoStream};
use objc2_foundation::{NSDictionary, NSString};

use super::super::video;
use super::{Cf, CmTime, Context, Encoder, YUV_420_VIDEO_RANGE};

const SQUARE: usize = 96;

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
    fn CVPixelBufferGetBaseAddressOfPlane(buffer: *mut c_void, plane: usize) -> *mut c_void;
    fn CVPixelBufferGetBytesPerRowOfPlane(buffer: *mut c_void, plane: usize) -> usize;
}

#[link(name = "CoreMedia", kind = "framework")]
unsafe extern "C" {
    fn CMClockGetHostTimeClock() -> *mut c_void;
    fn CMClockGetTime(clock: *mut c_void) -> CmTime;
}

struct Guard(Arc<Context>);

impl Drop for Guard {
    fn drop(&mut self) {
        self.0.end();
    }
}

pub fn start(size: (u32, u32), options: &VideoOptions, sink: VideoSink) -> Result<VideoStream, String> {
    let context = Arc::new(Context {
        sink: Mutex::new(None),
        encoder: Mutex::new(Encoder { session: std::ptr::null_mut(), size: (0, 0), software: true }),
        video: Some(video::Video::new(options.fps, options.bitrate_kbps, sink)),
        stopped: AtomicBool::new(false),
        pointer: false,
    });
    if let Some(video) = &context.video {
        video.set_refcon(Arc::into_raw(Arc::clone(&context)).cast_mut().cast());
    }
    video::watch_still(Arc::downgrade(&context));
    let pump = Arc::clone(&context);
    let wait = Duration::from_micros(1_000_000 / u64::from(options.fps.max(1)));
    std::thread::spawn(move || {
        let size = (size.0 as usize, size.1 as usize);
        let mut step = 0usize;
        let mut next = Instant::now();
        while !pump.stopped.load(Ordering::SeqCst) {
            if let (Some(picture), Some(video)) = (picture(size, step), &pump.video) {
                video.frame(picture.0, unsafe { CMClockGetTime(CMClockGetHostTimeClock()) }, size);
            }
            step += 1;
            next += wait;
            std::thread::sleep(next.saturating_duration_since(Instant::now()));
        }
    });
    Ok(VideoStream { guard: Box::new(Guard(Arc::clone(&context))), control: Arc::new(video::Control(context)) })
}

fn picture(size: (usize, usize), step: usize) -> Option<Cf> {
    let surface = NSDictionary::<NSString, NSString>::new();
    let attributes = NSDictionary::from_slices(&[&*NSString::from_str("IOSurfaceProperties")], &[&*surface]);
    let mut buffer = std::ptr::null_mut();
    let status = unsafe {
        CVPixelBufferCreate(
            std::ptr::null(),
            size.0,
            size.1,
            YUV_420_VIDEO_RANGE,
            (&*attributes as *const NSDictionary<NSString, NSDictionary<NSString, NSString>>).cast(),
            &mut buffer,
        )
    };
    if status != 0 || buffer.is_null() {
        return None;
    }
    let left = (step * 8) % (size.0 - SQUARE);
    unsafe {
        super::CVPixelBufferLockBaseAddress(buffer, 0);
        let light = CVPixelBufferGetBaseAddressOfPlane(buffer, 0).cast::<u8>();
        let stride = CVPixelBufferGetBytesPerRowOfPlane(buffer, 0);
        std::ptr::write_bytes(light, 60, stride * size.1);
        for row in size.1 / 2..size.1 / 2 + SQUARE {
            std::ptr::write_bytes(light.add(row * stride + left), 220, SQUARE);
        }
        let colour = CVPixelBufferGetBaseAddressOfPlane(buffer, 1).cast::<u8>();
        std::ptr::write_bytes(colour, 128, CVPixelBufferGetBytesPerRowOfPlane(buffer, 1) * size.1 / 2);
        super::CVPixelBufferUnlockBaseAddress(buffer, 0);
    }
    Some(Cf(buffer))
}
