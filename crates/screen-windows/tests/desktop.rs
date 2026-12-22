#![cfg(windows)]
#![allow(unsafe_code)]

use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use codebot_screen_windows::mouse::{Button, Rect};
use codebot_screen_windows::{
    Desktop, EncodedFrame, Input, VideoOptions, adapters, capture_jpeg, clipboard_count, clipboard_text, computer_name, cursor_now, desktop_state, h264, hardware_encoders,
    make_dpi_aware, monitors, pointer_shape, remote_session, second_capture_used, set_clipboard_text, software_encoder_present, start_jpeg, start_video,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{COLOR_WINDOW, HBRUSH};
use windows::Win32::Media::MediaFoundation::{
    CLSID_MSH264DecoderMFT, IMFMediaType, IMFSample, IMFTransform, MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE,
    MF_MT_SUBTYPE, MF_VERSION, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video, MFSTARTUP_LITE, MFStartup, MFT_MESSAGE_COMMAND_DRAIN,
    MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_DATA_BUFFER, MFVideoFormat_H264, MFVideoFormat_NV12,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL, VK_LBUTTON, VK_RBUTTON, VK_SHIFT};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetCursorPos, HWND_TOPMOST, IDC_CROSS, LoadCursorW, MSG, PM_REMOVE, PeekMessageW, RegisterClassW, SW_SHOW,
    SWP_SHOWWINDOW, SetForegroundWindow, SetWindowPos, ShowCursor, ShowWindow, TranslateMessage, WM_CHAR, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MOUSEHWHEEL,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_XBUTTONDOWN, WNDCLASSW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};
use windows::core::w;

fn primary() -> Option<codebot_screen_windows::Monitor> {
    make_dpi_aware();
    let found = monitors();
    found.iter().find(|monitor| monitor.primary).or(found.first()).cloned()
}

fn rect_of(monitor: &codebot_screen_windows::Monitor) -> Rect {
    monitor.rect
}

#[test]
fn a1_this_computer_is_described() {
    println!("REPORT computer={} remote_session={} desktop={:?}", computer_name().len(), remote_session(), desktop_state());
    for adapter in adapters() {
        println!("REPORT adapter name={:?} vendor={} software={}", adapter.name, adapter.vendor_name(), adapter.software);
    }
    for monitor in monitors() {
        println!("REPORT monitor id={} label={:?} rect={:?} primary={} card={:?}", monitor.id, monitor.label, monitor.rect, monitor.primary, monitor.adapter.name);
    }
    println!("REPORT hardware_encoders={:?} software_encoder={}", hardware_encoders(), software_encoder_present());
    assert_eq!(desktop_state(), Desktop::Normal, "the test needs an open desktop");
    assert!(!monitors().is_empty(), "the test needs a display");
}

#[test]
fn a2_one_picture_of_the_desktop_is_a_jpeg_of_its_size() {
    let monitor = primary().expect("a display");
    let frame = capture_jpeg(&monitor.id, 1_600).expect("a picture");
    println!("REPORT jpeg {}x{} bytes={}", frame.width, frame.height, frame.jpeg.len());
    assert_eq!(&frame.jpeg[..2], &[0xFF, 0xD8]);
    assert!(frame.width <= 1_600 && frame.width >= 2 && frame.height >= 2);
    assert!(frame.jpeg.len() > 1_000);
    let folder = std::env::var("REMOTE_HOST_TEST_OUTPUT").unwrap_or_default();
    if !folder.is_empty() {
        let _ = std::fs::create_dir_all(&folder);
        let _ = std::fs::write(std::path::Path::new(&folder).join("desktop.jpg"), &frame.jpeg);
    }
}

#[test]
fn a3_the_jpeg_stream_gives_pictures_while_the_pointer_moves() {
    let monitor = primary().expect("a display");
    let count = Arc::new(AtomicU32::new(0));
    let seen = Arc::clone(&count);
    let stream = start_jpeg(monitor.id.clone(), 1_280, 30, move |frame| {
        assert_eq!(&frame.jpeg[..2], &[0xFF, 0xD8]);
        seen.fetch_add(1, Ordering::SeqCst);
        true
    })
    .expect("a stream");
    let input = Input::new();
    let started = Instant::now();
    let mut step = 0;
    while started.elapsed() < Duration::from_secs(2) {
        step += 1;
        input.pointer_move(rect_of(&monitor), 0.2 + f64::from(step % 50) / 100.0, 0.3, 0);
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(stream);
    println!("REPORT jpeg_stream frames={}", count.load(Ordering::SeqCst));
    assert!(count.load(Ordering::SeqCst) >= 2);
}

#[test]
fn a4_the_second_capture_gives_pictures_without_desktop_duplication() {
    let monitor = primary().expect("a display");
    unsafe { std::env::set_var("CODEBOT_REMOTE_CAPTURE", "graphics") };
    let frame = capture_jpeg(&monitor.id, 1_600);
    let again = capture_jpeg(&monitor.id, 320);
    unsafe { std::env::remove_var("CODEBOT_REMOTE_CAPTURE") };
    let frame = frame.expect("a picture of the second capture");
    assert!(again.is_ok(), "the capture works again after its first thread ended");
    println!("REPORT second_capture jpeg {}x{} bytes={} used={}", frame.width, frame.height, frame.jpeg.len(), second_capture_used());
    assert!(second_capture_used());
    assert_eq!(&frame.jpeg[..2], &[0xFF, 0xD8]);
    assert!(frame.jpeg.len() > 1_000);
}

struct Decoder {
    transform: IMFTransform,
    size: (u32, u32),
    pictures: Vec<Vec<u8>>,
    number: i64,
}

impl Decoder {
    fn new(size: (u32, u32)) -> Self {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let _ = MFStartup(MF_VERSION, MFSTARTUP_LITE);
            let transform: IMFTransform = CoCreateInstance(&CLSID_MSH264DecoderMFT, None, CLSCTX_INPROC_SERVER).expect("the H.264 decoder of Windows");
            let input = MFCreateMediaType().expect("a type");
            input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).expect("major");
            input.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264).expect("subtype");
            input.SetUINT64(&MF_MT_FRAME_SIZE, (u64::from(size.0) << 32) | u64::from(size.1)).expect("size");
            transform.SetInputType(0, &input, 0).expect("the input type of the decoder");
            let decoder = Self { transform, size, pictures: Vec::new(), number: 0 };
            decoder.choose_output();
            let _ = decoder.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
            let _ = decoder.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
            decoder
        }
    }

    fn choose_output(&self) {
        for index in 0..32 {
            let Ok(kind): windows::core::Result<IMFMediaType> = (unsafe { self.transform.GetOutputAvailableType(0, index) }) else { break };
            if unsafe { kind.GetGUID(&MF_MT_SUBTYPE) }.is_ok_and(|subtype| subtype == MFVideoFormat_NV12) {
                unsafe { self.transform.SetOutputType(0, &kind, 0) }.expect("the output type of the decoder");
                return;
            }
        }
        panic!("the decoder has no NV12 output");
    }

    fn output_size(&self) -> (u32, u32) {
        let kind = unsafe { self.transform.GetOutputCurrentType(0) }.expect("an output type");
        let packed = unsafe { kind.GetUINT64(&MF_MT_FRAME_SIZE) }.expect("a size");
        ((packed >> 32) as u32, packed as u32)
    }

    fn drain(&mut self) {
        loop {
            let info = unsafe { self.transform.GetOutputStreamInfo(0) }.expect("stream info");
            let sample: IMFSample = unsafe { MFCreateSample() }.expect("a sample");
            unsafe { sample.AddBuffer(&MFCreateMemoryBuffer(info.cbSize.max(self.size.0 * self.size.1 * 2)).expect("a buffer")) }.expect("add");
            let mut buffers = [MFT_OUTPUT_DATA_BUFFER { dwStreamID: 0, pSample: ManuallyDrop::new(Some(sample)), dwStatus: 0, pEvents: ManuallyDrop::new(None) }];
            let mut status = 0u32;
            let result = unsafe { self.transform.ProcessOutput(0, &mut buffers, &mut status) };
            let sample = unsafe { ManuallyDrop::take(&mut buffers[0].pSample) };
            unsafe { ManuallyDrop::drop(&mut buffers[0].pEvents) };
            match result {
                Ok(()) => {
                    let buffer = unsafe { sample.expect("a picture").ConvertToContiguousBuffer() }.expect("a buffer");
                    let mut bytes = std::ptr::null_mut();
                    let mut length = 0u32;
                    unsafe { buffer.Lock(&mut bytes, None, Some(&mut length)) }.expect("lock");
                    self.pictures.push(unsafe { std::slice::from_raw_parts(bytes, length as usize) }.to_vec());
                    let _ = unsafe { buffer.Unlock() };
                }
                Err(error) if error.code() == MF_E_TRANSFORM_STREAM_CHANGE => self.choose_output(),
                Err(error) if error.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return,
                Err(error) => panic!("the decoder refused the stream: {error}"),
            }
        }
    }

    fn feed(&mut self, stream: &[u8]) {
        unsafe {
            let buffer = MFCreateMemoryBuffer(stream.len() as u32).expect("a buffer");
            let mut target = std::ptr::null_mut();
            buffer.Lock(&mut target, None, None).expect("lock");
            std::ptr::copy_nonoverlapping(stream.as_ptr(), target, stream.len());
            let _ = buffer.Unlock();
            buffer.SetCurrentLength(stream.len() as u32).expect("length");
            let sample = MFCreateSample().expect("a sample");
            sample.AddBuffer(&buffer).expect("add");
            let _ = sample.SetSampleTime(self.number * 333_333);
            let _ = sample.SetSampleDuration(333_333);
            self.number += 1;
            self.transform.ProcessInput(0, &sample, 0).expect("the decoder takes the picture");
        }
        self.drain();
    }

    fn finish(&mut self) {
        let _ = unsafe { self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0) };
        self.drain();
    }
}

fn video_test(software_only: bool, name: &str) {
    let monitor = primary().expect("a display");
    let frames: Arc<Mutex<Vec<EncodedFrame>>> = Arc::default();
    let sink = Arc::clone(&frames);
    let options = VideoOptions { monitor_id: monitor.id.clone(), max_width: 1_280, fps: 30, bitrate_kbps: 4_000, draw_pointer: true, software_only };
    let stream = start_video(options, move |frame| {
        sink.lock().expect("frames").push(frame);
        true
    })
    .expect("a video stream");
    println!("REPORT {name} encoder={:?} hardware={}", stream.description(), stream.uses_hardware());
    let input = Input::new();
    let started = Instant::now();
    let mut step = 0;
    while started.elapsed() < Duration::from_millis(2_500) {
        step += 1;
        input.pointer_move(rect_of(&monitor), 0.2 + f64::from(step % 60) / 100.0, 0.2 + f64::from(step % 40) / 100.0, 0);
        std::thread::sleep(Duration::from_millis(15));
        if step == 60 {
            stream.set_bitrate(2_000);
        }
    }
    let before_still = frames.lock().expect("frames").len();
    std::thread::sleep(Duration::from_millis(700));
    let still = frames.lock().expect("frames").len();
    let mut move_for = |time: Duration| {
        let until = Instant::now() + time;
        while Instant::now() < until {
            step += 1;
            input.pointer_move(rect_of(&monitor), 0.2 + f64::from(step % 60) / 100.0, 0.2 + f64::from(step % 40) / 100.0, 0);
            std::thread::sleep(Duration::from_millis(15));
        }
    };
    stream.hold(true);
    std::thread::sleep(Duration::from_millis(50));
    let before_held = frames.lock().expect("frames").len();
    move_for(Duration::from_millis(600));
    let held_added = frames.lock().expect("frames").len() - before_held;
    stream.hold(false);
    move_for(Duration::from_millis(400));
    let released_added = frames.lock().expect("frames").len() - before_held - held_added;
    println!("REPORT {name} held_added={held_added} released_added={released_added}");
    assert!(held_added <= 1, "a held stream sends no new pictures");
    assert!(released_added >= 3, "pictures come again after the hold");
    stream.request_key_frame();
    std::thread::sleep(Duration::from_millis(700));
    let (pointer, shape) = stream.pointer();
    let kept = pointer_shape(&monitor.id);
    println!("REPORT {name} kept pointer shape={:?}", kept.as_ref().map(|(number, shape)| (*number, shape.width, shape.height, shape.hot_x, shape.hot_y)));
    let (_, kept) = kept.expect("the pointer shape of the display");
    let rgba = kept.rgba();
    assert_eq!(rgba.len(), (kept.width * kept.height * 4) as usize);
    assert!(rgba.chunks(4).any(|pixel| pixel[3] != 0), "the pointer shape has pixels that show");
    assert!(kept.width <= 256 && kept.height <= 256);
    drop(stream);
    let frames = std::mem::take(&mut *frames.lock().expect("frames"));
    let keys = frames.iter().filter(|frame| frame.key).count();
    let bytes: usize = frames.iter().map(|frame| frame.data.len()).sum();
    println!(
        "REPORT {name} frames={} keys={keys} bytes={bytes} moving={before_still} still_added={} pointer_visible={} shape={:?}",
        frames.len(),
        still - before_still,
        pointer.visible,
        shape.as_ref().map(|shape| (shape.width, shape.height))
    );
    assert!(frames.len() >= 10, "pictures come while the pointer moves");
    assert!(frames[0].key && frames[0].description.is_some(), "the first picture is a key picture with its description");
    assert!(still - before_still <= 8, "a still screen sends few pictures");
    assert!(frames.last().is_some_and(|frame| frame.key) || keys >= 2, "a key picture comes when it is asked for");
    let size = (frames[0].width, frames[0].height);
    assert!(size.0 <= 1_280 && size.0.is_multiple_of(2) && size.1.is_multiple_of(2));
    let description = frames[0].description.clone().expect("a description");
    assert_eq!(description[0], 1);
    let mut decoder = Decoder::new(size);
    for frame in &frames {
        let stream = if frame.key { h264::annex_b(&description, &frame.data) } else { h264::annex_b(&[], &frame.data) }.expect("a stream");
        decoder.feed(&stream);
    }
    decoder.finish();
    let decoded = decoder.output_size();
    println!("REPORT {name} decoded pictures={} size={decoded:?}", decoder.pictures.len());
    assert!(decoder.pictures.len() + 2 >= frames.len(), "each picture decodes");
    assert_eq!(decoded.0, size.0);
    assert!(decoded.1 >= size.1 && decoded.1 < size.1 + 16);
    let last = decoder.pictures.last().expect("a picture");
    let luma = &last[..(decoded.0 * size.1) as usize];
    let (low, high) = luma.iter().fold((255u8, 0u8), |(low, high), value| (low.min(*value), high.max(*value)));
    println!("REPORT {name} luma range {low}..{high}");
    assert!(high >= 16, "the decoded picture is a picture");
}

#[test]
fn b1_software_video_gives_pictures_that_decode() {
    video_test(true, "software");
}

#[test]
fn b2_the_default_video_path_gives_pictures_that_decode() {
    video_test(false, "default");
}

#[test]
fn b3_two_viewers_get_pictures_at_the_same_time() {
    let monitor = primary().expect("a display");
    let open = |max_width: u32| {
        let frames: Arc<Mutex<Vec<EncodedFrame>>> = Arc::default();
        let sink = Arc::clone(&frames);
        let options = VideoOptions { monitor_id: monitor.id.clone(), max_width, fps: 30, bitrate_kbps: 3_000, draw_pointer: true, software_only: false };
        let stream = start_video(options, move |frame| {
            sink.lock().expect("frames").push(frame);
            true
        })
        .expect("a video stream");
        (stream, frames)
    };
    let (first, first_frames) = open(1_280);
    let (second, second_frames) = open(640);
    let input = Input::new();
    for step in 0..120 {
        input.pointer_move(rect_of(&monitor), 0.3 + f64::from(step % 50) / 100.0, 0.3 + f64::from(step % 30) / 100.0, 0);
        std::thread::sleep(Duration::from_millis(15));
    }
    let picture = capture_jpeg(&monitor.id, 640).expect("one picture while two viewers look");
    assert_eq!(picture.width, 640);
    drop(first);
    assert!(!second.ended(), "the second viewer goes on when the first viewer leaves");
    let before = second_frames.lock().expect("frames").len();
    for step in 0..40 {
        input.pointer_move(rect_of(&monitor), 0.4 + f64::from(step % 20) / 100.0, 0.4, 0);
        std::thread::sleep(Duration::from_millis(15));
    }
    assert!(second_frames.lock().expect("frames").len() > before, "the second viewer gets pictures after the first viewer left");
    drop(second);
    let (first, second) = (first_frames.lock().expect("frames").len(), second_frames.lock().expect("frames").len());
    println!("REPORT two viewers frames={first} and {second}");
    assert!(first >= 10 && second >= 10, "each viewer gets pictures");
    assert!(first_frames.lock().expect("frames")[0].key && second_frames.lock().expect("frames")[0].key);
}

static CLICK_X: AtomicI32 = AtomicI32::new(-1);
static CLICK_Y: AtomicI32 = AtomicI32::new(-1);
static LEFT_DOWN: AtomicU32 = AtomicU32::new(0);
static LEFT_UP: AtomicU32 = AtomicU32::new(0);
static MIDDLE_DOWN: AtomicU32 = AtomicU32::new(0);
static RIGHT_DOWN: AtomicU32 = AtomicU32::new(0);
static BACK_DOWN: AtomicU32 = AtomicU32::new(0);
static FORWARD_DOWN: AtomicU32 = AtomicU32::new(0);
static MOVES: AtomicU32 = AtomicU32::new(0);
static DRAG_MOVES: AtomicU32 = AtomicU32::new(0);
static WHEEL: AtomicI32 = AtomicI32::new(0);
static SIDE_WHEEL: AtomicI32 = AtomicI32::new(0);
static KEYS_DOWN: AtomicU32 = AtomicU32::new(0);
static CONTROL_SEEN: AtomicBool = AtomicBool::new(false);
static TYPED: Mutex<Vec<u16>> = Mutex::new(Vec::new());

unsafe extern "system" fn window_proc(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let x = i32::from((lparam.0 & 0xFFFF) as i16);
    let y = i32::from(((lparam.0 >> 16) & 0xFFFF) as i16);
    match message {
        WM_LBUTTONDOWN => {
            CLICK_X.store(x, Ordering::SeqCst);
            CLICK_Y.store(y, Ordering::SeqCst);
            LEFT_DOWN.fetch_add(1, Ordering::SeqCst);
        }
        WM_LBUTTONUP => {
            LEFT_UP.fetch_add(1, Ordering::SeqCst);
        }
        WM_MBUTTONDOWN => {
            MIDDLE_DOWN.fetch_add(1, Ordering::SeqCst);
        }
        WM_RBUTTONDOWN => {
            RIGHT_DOWN.fetch_add(1, Ordering::SeqCst);
        }
        WM_XBUTTONDOWN => {
            if (wparam.0 >> 16) & 0xFFFF == 1 {
                BACK_DOWN.fetch_add(1, Ordering::SeqCst);
            } else {
                FORWARD_DOWN.fetch_add(1, Ordering::SeqCst);
            }
        }
        WM_MOUSEMOVE => {
            MOVES.fetch_add(1, Ordering::SeqCst);
            if wparam.0 & 0x11 != 0 {
                DRAG_MOVES.fetch_add(1, Ordering::SeqCst);
            }
        }
        WM_MOUSEWHEEL => {
            WHEEL.fetch_add(i32::from((wparam.0 >> 16) as u16 as i16), Ordering::SeqCst);
        }
        WM_MOUSEHWHEEL => {
            SIDE_WHEEL.fetch_add(i32::from((wparam.0 >> 16) as u16 as i16), Ordering::SeqCst);
        }
        WM_KEYDOWN => {
            KEYS_DOWN.fetch_add(1, Ordering::SeqCst);
            if wparam.0 == usize::from(VK_CONTROL.0) {
                CONTROL_SEEN.store(true, Ordering::SeqCst);
            }
        }
        WM_CHAR => TYPED.lock().expect("typed").push(wparam.0 as u16),
        _ => {}
    }
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

fn pump(time: Duration) {
    let until = Instant::now() + time;
    let mut message = MSG::default();
    while Instant::now() < until {
        while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
            unsafe {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn typed() -> String {
    String::from_utf16_lossy(&std::mem::take(&mut *TYPED.lock().expect("typed")))
}

#[test]
fn c1_mouse_and_keys_reach_a_window() {
    let monitor = primary().expect("a display");
    let display = rect_of(&monitor);
    let (left, top, width, height) = (120, 90, 480, 320);
    let window = unsafe {
        let module = GetModuleHandleW(None).expect("a module");
        let class = WNDCLASSW { lpfnWndProc: Some(window_proc), hInstance: module.into(), lpszClassName: w!("CodeBotRemoteHostTest"), hCursor: LoadCursorW(None, IDC_CROSS).expect("the cross pointer"), hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as usize as *mut _), ..Default::default() };
        assert_ne!(RegisterClassW(&class), 0);
        let window = CreateWindowExW(WS_EX_TOPMOST, w!("CodeBotRemoteHostTest"), w!("Remote host test"), WS_POPUP | WS_VISIBLE, left, top, width, height, None, None, Some(module.into()), None)
            .expect("a window");
        let _ = ShowWindow(window, SW_SHOW);
        let _ = SetWindowPos(window, Some(HWND_TOPMOST), left, top, width, height, SWP_SHOWWINDOW);
        let _ = SetForegroundWindow(window);
        window
    };
    pump(Duration::from_millis(300));
    let mut client = windows::Win32::Foundation::RECT::default();
    unsafe { GetClientRect(window, &mut client) }.expect("a client area");
    let fraction = |x: i32, y: i32| (f64::from(left + x - display.x) / f64::from(display.width - 1), f64::from(top + y - display.y) / f64::from(display.height - 1));
    let input = Input::new();

    let (x, y) = fraction(200, 150);
    assert!(input.pointer_move(display, x, y, 0));
    pump(Duration::from_millis(100));
    let mut at = windows::Win32::Foundation::POINT::default();
    unsafe { GetCursorPos(&mut at) }.expect("the pointer");
    println!("REPORT input pointer at {},{} wanted {},{}", at.x, at.y, left + 200, top + 150);
    assert!((at.x - (left + 200)).abs() <= 1 && (at.y - (top + 150)).abs() <= 1, "the pointer goes to the pixel");

    assert!(input.button(display, x, y, Button::Left, true, 0));
    pump(Duration::from_millis(100));
    assert!(unsafe { GetAsyncKeyState(i32::from(VK_LBUTTON.0)) } < 0, "the left button is down");
    for step in 1..=10 {
        let (x, y) = fraction(200 + step * 8, 150 + step * 4);
        input.pointer_move(display, x, y, 0);
        pump(Duration::from_millis(15));
    }
    let (x, y) = fraction(280, 190);
    assert!(input.button(display, x, y, Button::Left, false, 0));
    pump(Duration::from_millis(100));
    println!(
        "REPORT input left_down={} left_up={} click=({},{}) moves={} drag_moves={}",
        LEFT_DOWN.load(Ordering::SeqCst),
        LEFT_UP.load(Ordering::SeqCst),
        CLICK_X.load(Ordering::SeqCst),
        CLICK_Y.load(Ordering::SeqCst),
        MOVES.load(Ordering::SeqCst),
        DRAG_MOVES.load(Ordering::SeqCst)
    );
    assert_eq!((LEFT_DOWN.load(Ordering::SeqCst), LEFT_UP.load(Ordering::SeqCst)), (1, 1));
    assert!((CLICK_X.load(Ordering::SeqCst) - 200).abs() <= 1 && (CLICK_Y.load(Ordering::SeqCst) - 150).abs() <= 1);
    assert!(DRAG_MOVES.load(Ordering::SeqCst) >= 5, "a drag moves with the middle or left button down");

    input.button(display, x, y, Button::Middle, true, 0);
    input.button(display, x, y, Button::Middle, false, 0);
    input.button(display, x, y, Button::Right, true, 0);
    input.button(display, x, y, Button::Right, false, 0);
    pump(Duration::from_millis(100));
    assert_eq!((MIDDLE_DOWN.load(Ordering::SeqCst), RIGHT_DOWN.load(Ordering::SeqCst)), (1, 1));

    input.button(display, x, y, Button::Left, true, 0);
    input.button(display, x, y, Button::Right, true, 0);
    pump(Duration::from_millis(100));
    let held = |key: u16| unsafe { GetAsyncKeyState(i32::from(key)) } < 0;
    println!("REPORT input two buttons left={} right={}", held(VK_LBUTTON.0), held(VK_RBUTTON.0));
    assert!(held(VK_LBUTTON.0) && held(VK_RBUTTON.0), "two buttons are down at the same time");
    input.button(display, x, y, Button::Right, false, 0);
    pump(Duration::from_millis(50));
    assert!(held(VK_LBUTTON.0) && !held(VK_RBUTTON.0), "one button stays down when the other goes up");
    input.button(display, x, y, Button::Left, false, 0);
    input.button(display, x, y, Button::Back, true, 0);
    input.button(display, x, y, Button::Back, false, 0);
    input.button(display, x, y, Button::Forward, true, 0);
    input.button(display, x, y, Button::Forward, false, 0);
    pump(Duration::from_millis(100));
    println!("REPORT input side buttons back={} forward={}", BACK_DOWN.load(Ordering::SeqCst), FORWARD_DOWN.load(Ordering::SeqCst));
    assert_eq!((BACK_DOWN.load(Ordering::SeqCst), FORWARD_DOWN.load(Ordering::SeqCst)), (1, 1));

    let mut before = windows::Win32::Foundation::POINT::default();
    unsafe { GetCursorPos(&mut before) }.expect("the pointer");
    for _ in 0..10 {
        input.pointer_move_by(6, 4, 0);
        pump(Duration::from_millis(10));
    }
    let mut after = windows::Win32::Foundation::POINT::default();
    unsafe { GetCursorPos(&mut after) }.expect("the pointer");
    println!("REPORT input relative moved by {},{} for 60,40", after.x - before.x, after.y - before.y);
    assert!(after.x - before.x >= 30 && after.y - before.y >= 20, "a relative move moves the pointer from where it is");
    input.pointer_move_by(-(after.x - before.x), -(after.y - before.y), 0);
    input.pointer_move(display, x, y, 0);
    pump(Duration::from_millis(50));

    let cursor = cursor_now().expect("the pointer of Windows");
    println!("REPORT pointer showing={} at {},{} name={:?}", cursor.showing, cursor.x, cursor.y, cursor.name);
    assert!(cursor.showing);
    assert_eq!(cursor.name, Some("crosshair"), "the window shows the cross pointer of Windows");
    assert!((cursor.x - (left + 280)).abs() <= 1 && (cursor.y - (top + 190)).abs() <= 1);
    let _ = unsafe { ShowCursor(false) };
    input.pointer_move_by(1, 0, 0);
    pump(Duration::from_millis(100));
    let hidden = cursor_now().expect("the pointer of Windows");
    println!("REPORT pointer hidden by the program: showing={}", hidden.showing);
    let _ = unsafe { ShowCursor(true) };
    input.pointer_move(display, x, y, 0);
    pump(Duration::from_millis(100));
    let mouse_present = unsafe { windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics(windows::Win32::UI::WindowsAndMessaging::SM_MOUSEPRESENT) } != 0;
    println!("REPORT mouse present={mouse_present}");
    if mouse_present {
        assert!(!hidden.showing, "a pointer that the program hides is not showing");
    } else {
        assert!(hidden.showing && hidden.name == Some("default"), "with no mouse the viewer shows the default arrow");
    }
    assert!(cursor_now().is_some_and(|cursor| cursor.showing));

    WHEEL.store(0, Ordering::SeqCst);
    input.wheel_with_steps(display, x, y, (0.0, 100.0), (0, 2), 0);
    input.wheel_with_steps(display, x, y, (0.0, -100.0), (0, -1), 0);
    input.wheel_with_steps(display, x, y, (100.0, 0.0), (1, 0), 0);
    pump(Duration::from_millis(150));
    println!("REPORT input wheel steps={} side={}", WHEEL.load(Ordering::SeqCst), SIDE_WHEEL.load(Ordering::SeqCst));
    assert_eq!((WHEEL.load(Ordering::SeqCst), SIDE_WHEEL.load(Ordering::SeqCst)), (-120, 120), "wheel notches are whole steps of 120");
    WHEEL.store(0, Ordering::SeqCst);
    SIDE_WHEEL.store(0, Ordering::SeqCst);

    input.wheel(display, x, y, 0.0, -40.0, 0);
    input.wheel(display, x, y, 0.0, -4.0, 0);
    input.wheel(display, x, y, 20.0, 0.0, 0);
    pump(Duration::from_millis(150));
    println!("REPORT input wheel={} side_wheel={}", WHEEL.load(Ordering::SeqCst), SIDE_WHEEL.load(Ordering::SeqCst));
    assert_eq!(WHEEL.load(Ordering::SeqCst), 132);
    assert_eq!(SIDE_WHEEL.load(Ordering::SeqCst), 60);

    let _ = unsafe { SetForegroundWindow(window) };
    pump(Duration::from_millis(100));
    input.key(true, "a", "KeyA", 0);
    input.key(false, "a", "KeyA", 0);
    input.key(true, "Shift", "ShiftLeft", 8);
    input.key(true, "B", "KeyB", 8);
    input.key(false, "B", "KeyB", 8);
    pump(Duration::from_millis(150));
    assert!(unsafe { GetAsyncKeyState(i32::from(VK_SHIFT.0)) } < 0, "Shift is a real key that is down");
    input.key(false, "Shift", "ShiftLeft", 0);
    input.key(true, "1", "Digit1", 0);
    input.key(false, "1", "Digit1", 0);
    input.text("é😀");
    pump(Duration::from_millis(200));
    let text = typed();
    println!("REPORT input typed={text:?} keys_down={}", KEYS_DOWN.load(Ordering::SeqCst));
    assert_eq!(text, "aB1é😀");

    input.key(true, "Meta", "MetaLeft", 4);
    input.key(true, "Shift", "ShiftRight", 12);
    input.button(display, x, y, Button::Left, true, 12);
    pump(Duration::from_millis(100));
    assert!(CONTROL_SEEN.load(Ordering::SeqCst), "the left Command key of a Mac is Control");
    assert!(unsafe { GetAsyncKeyState(i32::from(VK_CONTROL.0)) } < 0);
    input.release_all();
    pump(Duration::from_millis(150));
    let down = |key: u16| unsafe { GetAsyncKeyState(i32::from(key)) } < 0;
    println!("REPORT input after release control={} shift={} left={}", down(VK_CONTROL.0), down(VK_SHIFT.0), down(VK_LBUTTON.0));
    assert!(!down(VK_CONTROL.0) && !down(VK_SHIFT.0) && !down(VK_LBUTTON.0), "no key or button stays down after a drop");
    let _ = unsafe { DestroyWindow(window) };
}

#[test]
fn c2_the_clipboard_text_goes_both_ways() {
    let before = clipboard_count();
    let text = "CodeBot remote host test\r\nline 2 é😀";
    let count = set_clipboard_text(text).expect("the clipboard takes the text");
    assert!(count != before);
    assert_eq!(clipboard_text().as_deref(), Some(text));
    assert_eq!(clipboard_count(), count);
}
