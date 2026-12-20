#![allow(unsafe_code)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use codebot_host::remote_screen::{VideoControl, VideoFrame, VideoSink};
use objc2::runtime::AnyObject;
use objc2::{msg_send, rc::Retained};
use objc2_foundation::{NSData, NSDictionary, NSNumber, NSString};

use super::stream::{Cf, CmTime, sample_bytes};

const H264_CODEC: u32 = 0x6176_6331;
const KEY_FRAME_SECONDS: i32 = 60;

#[repr(C)]
#[derive(Clone, Copy)]
struct Dimensions {
    width: i32,
    height: i32,
}

type EncodedCallback = extern "C" fn(*mut c_void, *mut c_void, i32, u32, *mut c_void);

#[link(name = "CoreMedia", kind = "framework")]
unsafe extern "C" {
    static kCMTimeInvalid: CmTime;
    fn CMSampleBufferGetFormatDescription(buffer: *mut c_void) -> *mut c_void;
    fn CMSampleBufferGetSampleAttachmentsArray(buffer: *mut c_void, create: u8) -> *const AnyObject;
    fn CMFormatDescriptionGetExtension(description: *mut c_void, key: *const c_void) -> *const AnyObject;
    fn CMVideoFormatDescriptionGetDimensions(description: *mut c_void) -> Dimensions;
    fn CMClockGetHostTimeClock() -> *mut c_void;
    fn CMClockGetTime(clock: *mut c_void) -> CmTime;
}

#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C" {
    fn CVPixelBufferRetain(buffer: *mut c_void) -> *mut c_void;
    fn CVPixelBufferRelease(buffer: *mut c_void);
}

#[link(name = "VideoToolbox", kind = "framework")]
unsafe extern "C" {
    fn VTCompressionSessionCreate(
        allocator: *const c_void,
        width: i32,
        height: i32,
        codec: u32,
        specification: *const c_void,
        source_attributes: *const c_void,
        data_allocator: *const c_void,
        callback: Option<EncodedCallback>,
        refcon: *mut c_void,
        session: *mut *mut c_void,
    ) -> i32;
    fn VTSessionSetProperty(session: *mut c_void, key: *const c_void, value: *const c_void) -> i32;
    fn VTCompressionSessionPrepareToEncodeFrames(session: *mut c_void) -> i32;
    fn VTCompressionSessionEncodeFrame(
        session: *mut c_void,
        image: *mut c_void,
        time: CmTime,
        duration: CmTime,
        properties: *const c_void,
        refcon: *mut c_void,
        flags: *mut u32,
    ) -> i32;
    fn VTCompressionSessionInvalidate(session: *mut c_void);
}

fn key(name: &str) -> Retained<NSString> {
    NSString::from_str(name)
}

fn object<T: objc2::Message>(value: &T) -> *const c_void {
    (value as *const T).cast()
}

struct Session {
    session: *mut c_void,
    size: (usize, usize),
    bitrate_kbps: u32,
    last: *mut c_void,
    last_time: Option<CmTime>,
}

impl Session {
    fn close(&mut self) {
        if !self.session.is_null() {
            unsafe {
                VTCompressionSessionInvalidate(self.session);
                drop(Cf(self.session));
            }
            self.session = std::ptr::null_mut();
        }
    }

    fn keep(&mut self, pixels: *mut c_void, time: CmTime) {
        unsafe {
            CVPixelBufferRetain(pixels);
            if !self.last.is_null() {
                CVPixelBufferRelease(self.last);
            }
        }
        self.last = pixels;
        self.last_time = Some(time);
    }

    fn forget(&mut self) {
        if !self.last.is_null() {
            unsafe { CVPixelBufferRelease(self.last) };
            self.last = std::ptr::null_mut();
        }
    }
}

unsafe impl Send for Session {}

#[path = "still.rs"]
mod still;
pub(super) use still::watch as watch_still;

pub(super) struct Video {
    still: still::Still,
    sink: Mutex<Option<VideoSink>>,
    session: Mutex<Session>,
    key_wanted: AtomicBool,
    held: AtomicBool,
    left_out: AtomicBool,
    bitrate_kbps: AtomicU32,
    fps: u32,
    refcon: Mutex<usize>,
}

impl Video {
    pub fn new(fps: u32, bitrate_kbps: u32, sink: VideoSink) -> Self {
        Self {
            still: still::Still::default(),
            sink: Mutex::new(Some(sink)),
            session: Mutex::new(Session {
                session: std::ptr::null_mut(),
                size: (0, 0),
                bitrate_kbps: 0,
                last: std::ptr::null_mut(),
                last_time: None,
            }),
            key_wanted: AtomicBool::new(true),
            held: AtomicBool::new(false),
            left_out: AtomicBool::new(false),
            bitrate_kbps: AtomicU32::new(bitrate_kbps),
            fps: fps.max(1),
            refcon: Mutex::new(0),
        }
    }

    pub fn set_refcon(&self, refcon: *mut c_void) {
        *self.refcon.lock().unwrap_or_else(PoisonError::into_inner) = refcon as usize;
    }

    pub fn end(&self) {
        self.sink.lock().unwrap_or_else(PoisonError::into_inner).take();
        let mut session = self.session.lock().unwrap_or_else(PoisonError::into_inner);
        session.close();
        session.forget();
    }

    fn deliver(&self, frame: VideoFrame) {
        let mut sink = self.sink.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(sender) = sink.as_ref()
            && sender.send(frame).is_err()
        {
            *sink = None;
        }
    }

    fn failed(&self) {
        self.sink.lock().unwrap_or_else(PoisonError::into_inner).take();
    }

    pub fn frame(&self, pixels: *mut c_void, time: CmTime, size: (usize, usize)) {
        let mut session = self.session.lock().unwrap_or_else(PoisonError::into_inner);
        if session.session.is_null() || session.size != size {
            session.close();
            let refcon = *self.refcon.lock().unwrap_or_else(PoisonError::into_inner) as *mut c_void;
            let bitrate = self.bitrate_kbps.load(Ordering::SeqCst);
            match new_session(size, self.fps, bitrate, refcon) {
                Some(created) => {
                    session.session = created;
                    session.size = size;
                    session.bitrate_kbps = bitrate;
                    self.key_wanted.store(true, Ordering::SeqCst);
                }
                None => {
                    drop(session);
                    self.failed();
                    return;
                }
            }
        }
        session.keep(pixels, time);
        self.still.moved();
        if self.held.load(Ordering::SeqCst) && !self.key_wanted.load(Ordering::SeqCst) {
            self.left_out.store(true, Ordering::SeqCst);
            return;
        }
        self.left_out.store(false, Ordering::SeqCst);
        self.encode(&mut session, pixels, time);
    }

    pub fn hold(&self, held: bool) {
        let mut session = self.session.lock().unwrap_or_else(PoisonError::into_inner);
        self.held.store(held, Ordering::SeqCst);
        if held || !self.left_out.swap(false, Ordering::SeqCst) || session.session.is_null() || session.last.is_null() {
            return;
        }
        let Some(time) = session.last_time else { return };
        let pixels = session.last;
        self.encode(&mut session, pixels, time);
    }

    fn encode(&self, session: &mut Session, pixels: *mut c_void, time: CmTime) {
        let bitrate = self.bitrate_kbps.load(Ordering::SeqCst);
        if bitrate != session.bitrate_kbps {
            session.bitrate_kbps = bitrate;
            set_bitrate(session.session, bitrate);
        }
        let force = self.key_wanted.swap(false, Ordering::SeqCst);
        let forced = NSDictionary::from_slices(&[&*key("EncoderForceKeyframe")], &[&*NSNumber::new_bool(true)]);
        let properties = if force { object(&*forced) } else { std::ptr::null() };
        let status = unsafe {
            VTCompressionSessionEncodeFrame(
                session.session,
                pixels,
                time,
                kCMTimeInvalid,
                properties,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if status != 0 {
            session.close();
            if force {
                self.key_wanted.store(true, Ordering::SeqCst);
            }
        }
    }

    fn repeat_as_key(&self) {
        self.key_wanted.store(true, Ordering::SeqCst);
        let mut session = self.session.lock().unwrap_or_else(PoisonError::into_inner);
        if session.session.is_null() || session.last.is_null() {
            return;
        }
        let now = unsafe { CMClockGetTime(CMClockGetHostTimeClock()) };
        let time = match session.last_time {
            Some(last) if last.timescale == now.timescale && last.value >= now.value => {
                CmTime { value: last.value + 1, ..last }
            }
            _ => now,
        };
        session.last_time = Some(time);
        self.left_out.store(false, Ordering::SeqCst);
        let pixels = session.last;
        self.encode(&mut session, pixels, time);
    }
}

pub(super) struct Control(pub Arc<super::stream::Context>);

impl VideoControl for Control {
    fn hold(&self, held: bool) -> bool {
        match self.0.video.as_ref() {
            Some(video) => {
                video.hold(held);
                true
            }
            None => false,
        }
    }

    fn request_key_frame(&self) {
        if let Some(video) = self.0.video.as_ref() {
            video.repeat_as_key();
        }
    }

    fn set_bitrate(&self, kbps: u32) {
        if let Some(video) = self.0.video.as_ref() {
            video.bitrate_kbps.store(kbps.max(500), Ordering::SeqCst);
        }
    }
}

fn set_bitrate(session: *mut c_void, kbps: u32) {
    let bits = NSNumber::new_i64(i64::from(kbps) * 1_000);
    unsafe { VTSessionSetProperty(session, object(&*key("AverageBitRate")), object(&*bits)) };
}

fn new_session(size: (usize, usize), fps: u32, kbps: u32, refcon: *mut c_void) -> Option<*mut c_void> {
    let (Ok(width), Ok(height)) = (i32::try_from(size.0), i32::try_from(size.1)) else { return None };
    let low_latency = NSDictionary::from_slices(&[&*key("EnableLowLatencyRateControl")], &[&*NSNumber::new_bool(true)]);
    let create = |specification: *const c_void| {
        let mut session = std::ptr::null_mut();
        let status = unsafe {
            VTCompressionSessionCreate(
                std::ptr::null(),
                width,
                height,
                H264_CODEC,
                specification,
                std::ptr::null(),
                std::ptr::null(),
                Some(encoded),
                refcon,
                &mut session,
            )
        };
        (status == 0 && !session.is_null()).then_some(session)
    };
    let (session, low) = match create(object(&*low_latency)) {
        Some(session) => (session, true),
        None => (create(std::ptr::null())?, false),
    };
    let set = |name: &str, value: *const c_void| {
        unsafe { VTSessionSetProperty(session, object(&*key(name)), value) == 0 }
    };
    let yes = NSNumber::new_bool(true);
    let no = NSNumber::new_bool(false);
    set("RealTime", object(&*yes));
    set("AllowFrameReordering", object(&*no));
    let profile = if low { "H264_ConstrainedHigh_AutoLevel" } else { "H264_High_AutoLevel" };
    if !set("ProfileLevel", object(&*key(profile))) {
        set("ProfileLevel", object(&*key("H264_Main_AutoLevel")));
    }
    set("ExpectedFrameRate", object(&*NSNumber::new_u32(fps)));
    set("MaxKeyFrameInterval", object(&*NSNumber::new_i32(i32::try_from(fps).unwrap_or(60) * KEY_FRAME_SECONDS)));
    set("MaxKeyFrameIntervalDuration", object(&*NSNumber::new_i32(KEY_FRAME_SECONDS)));
    let bt709 = key("ITU_R_709_2");
    set("ColorPrimaries", object(&*bt709));
    set("TransferFunction", object(&*bt709));
    set("YCbCrMatrix", object(&*bt709));
    set_bitrate(session, kbps);
    unsafe { VTCompressionSessionPrepareToEncodeFrames(session) };
    Some(session)
}

fn is_key_frame(sample: *mut c_void) -> bool {
    unsafe {
        let attachments = CMSampleBufferGetSampleAttachmentsArray(sample, 0);
        if attachments.is_null() {
            return true;
        }
        let first: *mut AnyObject = msg_send![&*attachments, firstObject];
        if first.is_null() {
            return true;
        }
        let not_sync: *mut AnyObject = msg_send![&*first, objectForKey: &*key("NotSync")];
        if not_sync.is_null() {
            return true;
        }
        let value: bool = msg_send![&*not_sync, boolValue];
        !value
    }
}

fn avc_description(format: *mut c_void) -> Option<Vec<u8>> {
    unsafe {
        let atoms = CMFormatDescriptionGetExtension(format, object(&*key("SampleDescriptionExtensionAtoms")));
        if atoms.is_null() {
            return None;
        }
        let record: *mut AnyObject = msg_send![&*atoms, objectForKey: &*key("avcC")];
        if record.is_null() {
            return None;
        }
        let data = &*(record as *const NSData);
        Some(data.to_vec())
    }
}

extern "C" fn encoded(refcon: *mut c_void, _frame: *mut c_void, status: i32, _flags: u32, sample: *mut c_void) {
    if refcon.is_null() {
        return;
    }
    let context = unsafe { &*(refcon as *const super::stream::Context) };
    let Some(video) = context.video.as_ref() else { return };
    if context.stopped.load(Ordering::SeqCst) {
        return;
    }
    if status != 0 {
        video.key_wanted.store(true, Ordering::SeqCst);
        return;
    }
    // No frame and no error: the encoder left this picture out to keep the bitrate. No later frame refers to it, so
    // the stream needs no key frame. A key frame is large: when each left-out picture forced one, a low bitrate made
    // the encoder leave out more pictures, and the stream became key frames only.
    if sample.is_null() {
        return;
    }
    let format = unsafe { CMSampleBufferGetFormatDescription(sample) };
    if format.is_null() {
        return;
    }
    let dimensions = unsafe { CMVideoFormatDescriptionGetDimensions(format) };
    let key = is_key_frame(sample);
    let description = if key { avc_description(format).map(Arc::new) } else { None };
    if key && description.is_none() {
        return;
    }
    let Some(data) = sample_bytes(sample) else { return };
    let (Ok(width), Ok(height)) = (u32::try_from(dimensions.width), u32::try_from(dimensions.height)) else { return };
    video.deliver(VideoFrame { width, height, key, description, data });
}
