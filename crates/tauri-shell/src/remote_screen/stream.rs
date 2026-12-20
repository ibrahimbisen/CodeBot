//! A ScreenCaptureKit stream of one display, as JPEG frames for the remote screen.
//!
//! The system scales the display to the asked size and gives a BGRA frame only when the screen changed (at most `fps` a
//! second). VideoToolbox encodes each frame to JPEG (the hardware encoder of the Mac); when it cannot, ImageIO does.
#![allow(unsafe_code)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use block2::RcBlock;
use codebot_host::remote_screen::{CapturedFrame, FrameSink, StreamGuard, VideoSink, VideoStream};
use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::encode::{Encode, Encoding};
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject, AnyProtocol, Bool, ClassBuilder, MessageReceiver, NSObject, Sel};
use objc2::{ClassType, msg_send, sel};
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString};

/// The JPEG quality (0 to 1).
const QUALITY: f32 = 0.6;
const START_TIMEOUT: Duration = Duration::from_secs(8);
/// `kCVPixelFormatType_32BGRA`.
const BGRA: u32 = 0x4247_5241;
const YUV_420_VIDEO_RANGE: u32 = 0x3432_3076;
/// `kCMVideoCodecType_JPEG`.
const JPEG_CODEC: u32 = 0x6A70_6567;
/// `SCStreamOutputTypeScreen`.
const SCREEN_OUTPUT: isize = 0;
/// `SCFrameStatusComplete`.
const FRAME_COMPLETE: isize = 0;

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct CmTime {
    pub value: i64,
    pub timescale: i32,
    pub flags: u32,
    pub epoch: i64,
}

// SAFETY: the layout and the encoding of `CMTime` (`{?=qiIq}`).
unsafe impl Encode for CmTime {
    const ENCODING: Encoding = Encoding::Struct("?", &[i64::ENCODING, i32::ENCODING, u32::ENCODING, i64::ENCODING]);
}

type EncodedCallback = extern "C" fn(*mut c_void, *mut c_void, i32, u32, *mut c_void);

#[link(name = "ScreenCaptureKit", kind = "framework")]
unsafe extern "C" {
    static SCStreamFrameInfoStatus: *const AnyObject;
}

#[link(name = "CoreMedia", kind = "framework")]
unsafe extern "C" {
    static kCMTimeInvalid: CmTime;
    fn CMSampleBufferGetImageBuffer(buffer: *mut c_void) -> *mut c_void;
    fn CMSampleBufferGetSampleAttachmentsArray(buffer: *mut c_void, create: u8) -> *const AnyObject;
    fn CMSampleBufferGetDataBuffer(buffer: *mut c_void) -> *mut c_void;
    fn CMSampleBufferGetPresentationTimeStamp(buffer: *mut c_void) -> CmTime;
    fn CMBlockBufferGetDataLength(buffer: *mut c_void) -> usize;
    fn CMBlockBufferCopyDataBytes(buffer: *mut c_void, offset: usize, length: usize, destination: *mut c_void) -> i32;
}

#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C" {
    fn CVPixelBufferGetWidth(buffer: *mut c_void) -> usize;
    fn CVPixelBufferGetHeight(buffer: *mut c_void) -> usize;
    fn CVPixelBufferGetBytesPerRow(buffer: *mut c_void) -> usize;
    fn CVPixelBufferGetBaseAddress(buffer: *mut c_void) -> *mut c_void;
    fn CVPixelBufferLockBaseAddress(buffer: *mut c_void, flags: u64) -> i32;
    fn CVPixelBufferUnlockBaseAddress(buffer: *mut c_void, flags: u64) -> i32;
}

#[link(name = "VideoToolbox", kind = "framework")]
unsafe extern "C" {
    static kVTCompressionPropertyKey_Quality: *const c_void;
    static kVTCompressionPropertyKey_RealTime: *const c_void;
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

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFBooleanTrue: *const c_void;
    fn CFRelease(object: *const c_void);
    fn CFDataCreateMutable(allocator: *const c_void, capacity: isize) -> *mut c_void;
    fn CFDataGetLength(data: *const c_void) -> isize;
    fn CFDataGetBytePtr(data: *const c_void) -> *const u8;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGColorSpaceCreateDeviceRGB() -> *mut c_void;
    fn CGDataProviderCreateWithData(
        info: *mut c_void,
        data: *const c_void,
        size: usize,
        release: Option<extern "C" fn(*mut c_void, *const c_void, usize)>,
    ) -> *mut c_void;
    fn CGImageCreate(
        width: usize,
        height: usize,
        bits_per_component: usize,
        bits_per_pixel: usize,
        bytes_per_row: usize,
        space: *mut c_void,
        info: u32,
        provider: *mut c_void,
        decode: *const f64,
        interpolate: bool,
        intent: i32,
    ) -> *mut c_void;
}

#[link(name = "ImageIO", kind = "framework")]
unsafe extern "C" {
    static kCGImageDestinationLossyCompressionQuality: *const c_void;
    fn CGImageDestinationCreateWithData(data: *mut c_void, kind: *const c_void, count: usize, options: *const c_void) -> *mut c_void;
    fn CGImageDestinationAddImage(destination: *mut c_void, image: *mut c_void, properties: *const c_void);
    fn CGImageDestinationFinalize(destination: *mut c_void) -> bool;
}

#[cfg(debug_assertions)]
#[path = "test_picture.rs"]
pub(super) mod test_picture;

/// A CoreFoundation object released on drop.
pub(super) struct Cf(pub *mut c_void);

impl Drop for Cf {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is an owned (+1) CoreFoundation object.
            unsafe { CFRelease(self.0) };
        }
    }
}

/// The VideoToolbox JPEG session of one frame size.
struct Encoder {
    session: *mut c_void,
    size: (usize, usize),
    /// VideoToolbox failed once: ImageIO encodes from now on.
    software: bool,
}

// SAFETY: a compression session may be used from any thread; the mutex of the context orders the calls.
unsafe impl Send for Encoder {}

impl Encoder {
    fn close(&mut self) {
        if !self.session.is_null() {
            // SAFETY: the session is owned and is not used after this.
            unsafe {
                VTCompressionSessionInvalidate(self.session);
                CFRelease(self.session);
            }
            self.session = std::ptr::null_mut();
        }
    }
}

/// What the stream's callbacks share.
pub(super) struct Context {
    sink: Mutex<Option<FrameSink>>,
    encoder: Mutex<Encoder>,
    pub video: Option<super::video::Video>,
    pub stopped: AtomicBool,
    pointer: bool,
}

impl Context {
    fn deliver(&self, frame: CapturedFrame) {
        let mut sink = self.sink.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(sender) = sink.as_ref()
            && sender.send(Some(Arc::new(frame))).is_err()
        {
            *sink = None;
        }
    }

    fn end(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        self.sink.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(video) = &self.video {
            video.end();
        }
    }
}

/// An Objective-C object kept by the stream guard.
struct Kept(#[allow(dead_code)] Retained<AnyObject>);

// SAFETY: the kept objects (the stream and its output) are only released, or sent thread-safe messages.
unsafe impl Send for Kept {}

/// The running stream: dropping it stops the capture and the encoder.
struct Guard {
    stream: Kept,
    _output: Kept,
    _queue: DispatchRetained<DispatchQueue>,
    context: Arc<Context>,
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.context.end();
        let done = RcBlock::new(|_error: *mut AnyObject| {});
        // SAFETY: `stopCaptureWithCompletionHandler:` of a started `SCStream`.
        let _: () = unsafe { msg_send![&*self.stream.0, stopCaptureWithCompletionHandler: &*done] };
        self.context.encoder.lock().unwrap_or_else(PoisonError::into_inner).close();
    }
}

/// The JPEG of a VideoToolbox frame.
extern "C" fn encoded(refcon: *mut c_void, _frame: *mut c_void, status: i32, _flags: u32, sample: *mut c_void) {
    if refcon.is_null() {
        return;
    }
    // SAFETY: `refcon` is the context of the stream, which is never freed (`start` leaks one count for the callbacks).
    let context = unsafe { &*(refcon as *const Context) };
    if context.stopped.load(Ordering::SeqCst) {
        return;
    }
    let jpeg = if status == 0 && !sample.is_null() { sample_bytes(sample) } else { None };
    match jpeg.and_then(|jpeg| super::jpeg_size(&jpeg).map(|(width, height)| CapturedFrame { width, height, jpeg })) {
        Some(frame) => context.deliver(frame),
        None => context.encoder.lock().unwrap_or_else(PoisonError::into_inner).software = true,
    }
}

pub(super) fn sample_bytes(sample: *mut c_void) -> Option<Vec<u8>> {
    // SAFETY: `sample` is the encoded sample buffer of the callback; the block buffer belongs to it.
    unsafe {
        let block = CMSampleBufferGetDataBuffer(sample);
        if block.is_null() {
            return None;
        }
        let length = CMBlockBufferGetDataLength(block);
        let mut bytes = vec![0u8; length];
        (CMBlockBufferCopyDataBytes(block, 0, length, bytes.as_mut_ptr().cast()) == 0 && length > 0).then_some(bytes)
    }
}

/// The JPEG of a BGRA pixel buffer with ImageIO.
fn image_io_jpeg(pixels: *mut c_void) -> Option<CapturedFrame> {
    // SAFETY: `pixels` is the locked BGRA buffer of a complete frame; every created object is released by `Cf`.
    unsafe {
        if CVPixelBufferLockBaseAddress(pixels, 1) != 0 {
            return None;
        }
        let width = CVPixelBufferGetWidth(pixels);
        let height = CVPixelBufferGetHeight(pixels);
        let row = CVPixelBufferGetBytesPerRow(pixels);
        let base = CVPixelBufferGetBaseAddress(pixels);
        let result = (|| {
            if base.is_null() || width == 0 || height == 0 {
                return None;
            }
            let space = Cf(CGColorSpaceCreateDeviceRGB());
            let provider = Cf(CGDataProviderCreateWithData(std::ptr::null_mut(), base, row * height, None));
            let info = 6 | 0x2000;
            let image = Cf(CGImageCreate(width, height, 8, 32, row, space.0, info, provider.0, std::ptr::null(), false, 0));
            if image.0.is_null() {
                return None;
            }
            let data = Cf(CFDataCreateMutable(std::ptr::null(), 0));
            let kind = NSString::from_str("public.jpeg");
            let destination =
                Cf(CGImageDestinationCreateWithData(data.0, (&*kind as *const NSString).cast(), 1, std::ptr::null()));
            if destination.0.is_null() {
                return None;
            }
            let key = &*(kCGImageDestinationLossyCompressionQuality as *const NSString);
            let quality = NSNumber::new_f32(QUALITY);
            let properties = NSDictionary::from_slices(&[key], &[&*quality]);
            CGImageDestinationAddImage(destination.0, image.0, (&*properties as *const NSDictionary<NSString, NSNumber>).cast());
            if !CGImageDestinationFinalize(destination.0) {
                return None;
            }
            let length = usize::try_from(CFDataGetLength(data.0)).ok()?;
            let jpeg = std::slice::from_raw_parts(CFDataGetBytePtr(data.0), length).to_vec();
            let (width, height) = super::jpeg_size(&jpeg)?;
            Some(CapturedFrame { width, height, jpeg })
        })();
        CVPixelBufferUnlockBaseAddress(pixels, 1);
        result
    }
}

/// A new VideoToolbox JPEG session for frames of `size`.
fn new_session(size: (usize, usize), refcon: *mut c_void) -> Option<*mut c_void> {
    let (Ok(width), Ok(height)) = (i32::try_from(size.0), i32::try_from(size.1)) else { return None };
    let mut session = std::ptr::null_mut();
    // SAFETY: a VideoToolbox create call with an out pointer; `refcon` lives as long as the stream's context.
    let status = unsafe {
        VTCompressionSessionCreate(
            std::ptr::null(),
            width,
            height,
            JPEG_CODEC,
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            Some(encoded),
            refcon,
            &mut session,
        )
    };
    if status != 0 || session.is_null() {
        return None;
    }
    let quality = NSNumber::new_f32(QUALITY);
    // SAFETY: properties of the new session; the values are CoreFoundation objects that live for the calls.
    unsafe {
        VTSessionSetProperty(session, kVTCompressionPropertyKey_Quality, (&*quality as *const NSNumber).cast());
        VTSessionSetProperty(session, kVTCompressionPropertyKey_RealTime, kCFBooleanTrue);
    }
    Some(session)
}

/// One frame of the stream: encoded with VideoToolbox (the frame comes back in [`encoded`]), else with ImageIO.
fn on_frame(context: &Context, refcon: *mut c_void, sample: *mut c_void) {
    if context.stopped.load(Ordering::SeqCst) || !frame_complete(sample) {
        return;
    }
    // SAFETY: the image buffer belongs to the sample buffer of the callback.
    let pixels = unsafe { CMSampleBufferGetImageBuffer(sample) };
    if pixels.is_null() {
        return;
    }
    // SAFETY: `pixels` is a pixel buffer.
    let size = unsafe { (CVPixelBufferGetWidth(pixels), CVPixelBufferGetHeight(pixels)) };
    if let Some(video) = &context.video {
        let time = unsafe { CMSampleBufferGetPresentationTimeStamp(sample) };
        video.frame(pixels, time, size);
        return;
    }
    {
        let mut encoder = context.encoder.lock().unwrap_or_else(PoisonError::into_inner);
        if !encoder.software {
            if encoder.size != size || encoder.session.is_null() {
                encoder.close();
                match new_session(size, refcon) {
                    Some(session) => {
                        encoder.session = session;
                        encoder.size = size;
                    }
                    None => encoder.software = true,
                }
            }
            if !encoder.software {
                // SAFETY: the session and the pixel buffer are valid; the time is the sample's.
                let status = unsafe {
                    let time = CMSampleBufferGetPresentationTimeStamp(sample);
                    VTCompressionSessionEncodeFrame(
                        encoder.session,
                        pixels,
                        time,
                        kCMTimeInvalid,
                        std::ptr::null(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                    )
                };
                if status == 0 {
                    return;
                }
                encoder.software = true;
                encoder.close();
            }
        }
    }
    if let Some(frame) = image_io_jpeg(pixels) {
        context.deliver(frame);
    }
}

/// The frame has new pixels (`SCStreamFrameInfoStatus` is complete).
fn frame_complete(sample: *mut c_void) -> bool {
    // SAFETY: the attachments array belongs to the sample buffer; its first element is a dictionary.
    unsafe {
        let attachments = CMSampleBufferGetSampleAttachmentsArray(sample, 0);
        if attachments.is_null() {
            return false;
        }
        let first: *mut AnyObject = msg_send![&*attachments, firstObject];
        if first.is_null() {
            return false;
        }
        let status: *mut AnyObject = msg_send![&*first, objectForKey: &*SCStreamFrameInfoStatus];
        if status.is_null() {
            return false;
        }
        let value: isize = msg_send![&*status, integerValue];
        value == FRAME_COMPLETE
    }
}

fn context_of(this: &AnyObject) -> Option<(&Context, *mut c_void)> {
    let ivar = this.class().instance_variable(c"codebotContext")?;
    // SAFETY: the ivar holds the context pointer that `start` set (a leaked `Arc`, never freed).
    let pointer = unsafe { *ivar.load::<*const c_void>(this) };
    // SAFETY: as above.
    (!pointer.is_null()).then(|| (unsafe { &*(pointer as *const Context) }, pointer.cast_mut()))
}

unsafe extern "C-unwind" fn did_output(this: &AnyObject, _cmd: Sel, _stream: *mut AnyObject, sample: *mut c_void, kind: isize) {
    if kind != SCREEN_OUTPUT || sample.is_null() {
        return;
    }
    if let Some((context, refcon)) = context_of(this) {
        on_frame(context, refcon, sample);
    }
}

unsafe extern "C-unwind" fn did_stop(this: &AnyObject, _cmd: Sel, _stream: *mut AnyObject, _error: *mut AnyObject) {
    if let Some((context, _)) = context_of(this) {
        context.end();
    }
}

/// The class of the stream's output and delegate (`SCStreamOutput`, `SCStreamDelegate`).
fn output_class() -> Option<&'static AnyClass> {
    static CLASS: OnceLock<Option<&'static AnyClass>> = OnceLock::new();
    *CLASS.get_or_init(|| {
        let mut builder = ClassBuilder::new(c"CodebotRemoteScreenOutput", NSObject::class())?;
        builder.add_ivar::<*const c_void>(c"codebotContext");
        // SAFETY: the signatures are those of `stream:didOutputSampleBuffer:ofType:` and `stream:didStopWithError:`.
        unsafe {
            builder.add_method(
                sel!(stream:didOutputSampleBuffer:ofType:),
                did_output as unsafe extern "C-unwind" fn(_, _, _, _, _),
            );
            builder.add_method(
                sel!(stream:didStopWithError:),
                did_stop as unsafe extern "C-unwind" fn(_, _, _, _),
            );
        }
        for name in [c"SCStreamOutput", c"SCStreamDelegate"] {
            if let Some(protocol) = AnyProtocol::get(name) {
                builder.add_protocol(protocol);
            }
        }
        Some(builder.register())
    })
}

fn class(name: &std::ffi::CStr) -> Result<&'static AnyClass, String> {
    AnyClass::get(name).ok_or_else(|| "ScreenCaptureKit is not available.".to_string())
}

/// The text of an `NSError`.
fn error_text(error: *mut AnyObject) -> String {
    if error.is_null() {
        return "The screen stream did not start.".into();
    }
    // SAFETY: `error` is an `NSError`.
    let text: Option<Retained<NSString>> = unsafe { msg_send![&*error, localizedDescription] };
    text.map_or_else(|| "The screen stream did not start.".into(), |text| text.to_string())
}

/// Builds and starts the stream of `display` in the completion of the shareable content.
fn build(
    content: *mut AnyObject,
    display: u32,
    size: (u32, u32),
    fps: u32,
    context: &Arc<Context>,
    started: tokio::sync::oneshot::Sender<Result<(), String>>,
) -> Result<Guard, String> {
    if content.is_null() {
        return Err("The screen content is not available (Screen Recording).".into());
    }
    // SAFETY: the messages below are those of the ScreenCaptureKit API, on objects of the classes they belong to.
    unsafe {
        let displays: Option<Retained<NSArray<AnyObject>>> = msg_send![&*content, displays];
        let found = displays.and_then(|displays| {
            displays.to_vec().into_iter().find(|candidate| {
                let id: u32 = msg_send![&**candidate, displayID];
                id == display
            })
        });
        let found = found.ok_or("That display is not connected now.")?;
        let none: Retained<NSArray<AnyObject>> = NSArray::new();
        let filter: Allocated<AnyObject> = msg_send![class(c"SCContentFilter")?, alloc];
        let filter: Option<Retained<AnyObject>> = msg_send![filter, initWithDisplay: &*found, excludingWindows: &*none];
        let filter = filter.ok_or("The screen filter was not made.")?;
        let config: Option<Retained<AnyObject>> = msg_send![class(c"SCStreamConfiguration")?, new];
        let config = config.ok_or("The screen stream settings were not made.")?;
        let _: () = msg_send![&*config, setWidth: size.0 as usize];
        let _: () = msg_send![&*config, setHeight: size.1 as usize];
        let interval = CmTime { value: 1, timescale: i32::try_from(fps.max(1)).unwrap_or(30), flags: 1, epoch: 0 };
        let _: () = msg_send![&*config, setMinimumFrameInterval: interval];
        let format = if context.video.is_some() { YUV_420_VIDEO_RANGE } else { BGRA };
        let _: () = msg_send![&*config, setPixelFormat: format];
        let _: () = msg_send![&*config, setShowsCursor: context.pointer];
        let _: () = msg_send![&*config, setQueueDepth: 5isize];
        let output_class = output_class().ok_or("The screen stream output was not made.")?;
        let output: Option<Retained<AnyObject>> = msg_send![output_class, new];
        let output = output.ok_or("The screen stream output was not made.")?;
        if let Some(ivar) = output_class.instance_variable(c"codebotContext") {
            let pointer: *const c_void = Arc::into_raw(Arc::clone(context)).cast();
            *ivar.load_ptr::<*const c_void>(&output) = pointer;
            if let Some(video) = &context.video {
                video.set_refcon(pointer.cast_mut());
            }
        }
        let stream: Allocated<AnyObject> = msg_send![class(c"SCStream")?, alloc];
        let stream: Option<Retained<AnyObject>> =
            msg_send![stream, initWithFilter: &*filter, configuration: &*config, delegate: &*output];
        let stream = stream.ok_or("The screen stream was not made.")?;
        let queue = DispatchQueue::new("codebot.remote-screen", None);
        let queue_object = DispatchRetained::as_ptr(&queue).as_ptr().cast::<AnyObject>();
        let mut error: *mut AnyObject = std::ptr::null_mut();
        let selector = Sel::register(c"addStreamOutput:type:sampleHandlerQueue:error:");
        let added: Bool = (&*stream).send_message(selector, (&*output, SCREEN_OUTPUT, queue_object, &mut error as *mut *mut AnyObject));
        if !added.as_bool() {
            return Err(error_text(error));
        }
        let started = Mutex::new(Some(started));
        let done = RcBlock::new(move |error: *mut AnyObject| {
            let answer = if error.is_null() { Ok(()) } else { Err(error_text(error)) };
            if let Some(started) = started.lock().unwrap_or_else(PoisonError::into_inner).take() {
                let _ = started.send(answer);
            }
        });
        let _: () = msg_send![&*stream, startCaptureWithCompletionHandler: &*done];
        Ok(Guard { stream: Kept(stream), _output: Kept(output), _queue: queue, context: Arc::clone(context) })
    }
}

/// Asks for the shareable content; its completion builds and starts the stream.
fn request_content(
    display: u32,
    size: (u32, u32),
    fps: u32,
    context: &Arc<Context>,
    built: tokio::sync::oneshot::Sender<Result<Guard, String>>,
    started: tokio::sync::oneshot::Sender<Result<(), String>>,
) -> Result<(), String> {
    let pending = Mutex::new(Some((built, started)));
    let shared = Arc::clone(context);
    let completion = RcBlock::new(move |content: *mut AnyObject, error: *mut AnyObject| {
        let Some((built, started)) = pending.lock().unwrap_or_else(PoisonError::into_inner).take() else { return };
        let answer = if content.is_null() {
            Err(error_text(error))
        } else {
            crate::native_guard::guarded("The remote screen stream", || build(content, display, size, fps, &shared, started))
        };
        let _ = built.send(answer);
    });
    let content_class = class(c"SCShareableContent")?;
    // SAFETY: `getShareableContentExcludingDesktopWindows:onScreenWindowsOnly:completionHandler:` of the class.
    let _: () = unsafe {
        msg_send![content_class, getShareableContentExcludingDesktopWindows: false, onScreenWindowsOnly: true, completionHandler: &*completion]
    };
    Ok(())
}

/// Starts the stream of `display` at `size` pixels (at most `fps` frames a second) into `sink`.
pub async fn start(display: u32, size: (u32, u32), fps: u32, sink: FrameSink) -> Result<StreamGuard, String> {
    let context = Arc::new(Context {
        sink: Mutex::new(Some(sink)),
        encoder: Mutex::new(Encoder { session: std::ptr::null_mut(), size: (0, 0), software: false }),
        video: None,
        stopped: AtomicBool::new(false),
        pointer: true,
    });
    Ok(Box::new(launch(display, size, fps, &context).await?))
}

pub async fn start_video(
    display: u32,
    size: (u32, u32),
    fps: u32,
    bitrate_kbps: u32,
    show_pointer: bool,
    sink: VideoSink,
) -> Result<VideoStream, String> {
    let context = Arc::new(Context {
        sink: Mutex::new(None),
        encoder: Mutex::new(Encoder { session: std::ptr::null_mut(), size: (0, 0), software: true }),
        video: Some(super::video::Video::new(fps, bitrate_kbps, sink)),
        stopped: AtomicBool::new(false),
        pointer: show_pointer,
    });
    let guard = launch(display, size, fps, &context).await?;
    super::video::watch_still(Arc::downgrade(&context));
    Ok(VideoStream { guard: Box::new(guard), control: Arc::new(super::video::Control(context)) })
}

async fn launch(display: u32, size: (u32, u32), fps: u32, context: &Arc<Context>) -> Result<Guard, String> {
    let size = ((size.0.max(2) / 2) * 2, (size.1.max(2) / 2) * 2);
    let context = Arc::clone(context);
    let (built_tx, built) = tokio::sync::oneshot::channel::<Result<Guard, String>>();
    let (started_tx, started) = tokio::sync::oneshot::channel::<Result<(), String>>();
    request_content(display, size, fps, &context, built_tx, started_tx)?;
    let guard = match tokio::time::timeout(START_TIMEOUT, built).await {
        Ok(Ok(answer)) => answer?,
        _ => return Err("The screen stream did not start in time.".into()),
    };
    match tokio::time::timeout(START_TIMEOUT, started).await {
        Ok(Ok(Ok(()))) => Ok(guard),
        Ok(Ok(Err(error))) => Err(error),
        _ => Err("The screen stream did not start in time.".into()),
    }
}
