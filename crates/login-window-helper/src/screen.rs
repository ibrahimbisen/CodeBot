//! The screen and the input of this Mac in the login window session. There is no clipboard and no question to a person:
//! nobody is signed in.
#![allow(unsafe_code)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use codebot_host::ports::BoxFuture;
use codebot_host::remote_screen::{
    CapturedFrame, FrameSink, InputAbilities, ScreenPort, StreamGuard, VideoOptions, VideoSink,
    VideoStream,
};
use dispatch2::DispatchQueue;
use serde_json::{Value, json};

use crate::hands::{Area, Hands};
use crate::{input, keyboard, lock, stream};

const LAYOUT_AGE: Duration = Duration::from_secs(10);
const FIRST_FRAME: Duration = Duration::from_secs(5);

#[repr(C)]
#[derive(Clone, Copy)]
struct CgRect {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    pub safe fn CGPreflightScreenCaptureAccess() -> bool;
    pub safe fn CGRequestScreenCaptureAccess() -> bool;
    fn CGGetActiveDisplayList(max: u32, displays: *mut u32, count: *mut u32) -> i32;
    safe fn CGDisplayBounds(display: u32) -> CgRect;
    safe fn CGMainDisplayID() -> u32;
    fn CGDisplayCopyDisplayMode(display: u32) -> *mut std::ffi::c_void;
    fn CGDisplayModeGetPixelWidth(mode: *mut std::ffi::c_void) -> usize;
    fn CGDisplayModeRelease(mode: *mut std::ffi::c_void);
}

struct Display {
    id: u32,
    area: Area,
    pixels: (u32, u32),
    primary: bool,
}

fn displays() -> Vec<Display> {
    let mut ids = [0u32; 16];
    let mut count = 0u32;
    // SAFETY: `ids` holds 16 display ids and `count` gets the number written.
    if unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) } != 0 {
        return Vec::new();
    }
    let main = CGMainDisplayID();
    ids[..(count as usize).min(ids.len())]
        .iter()
        .map(|&id| {
            let bounds = CGDisplayBounds(id);
            // SAFETY: the mode of an active display, released after its width is read (Create rule).
            let width = unsafe {
                let mode = CGDisplayCopyDisplayMode(id);
                if mode.is_null() {
                    0
                } else {
                    let width = CGDisplayModeGetPixelWidth(mode);
                    CGDisplayModeRelease(mode);
                    width
                }
            };
            let scale = if width > 0 && bounds.width > 0.0 {
                width as f64 / bounds.width
            } else {
                1.0
            };
            Display {
                id,
                area: (bounds.x, bounds.y, bounds.width, bounds.height),
                pixels: (
                    (bounds.width * scale).round() as u32,
                    (bounds.height * scale).round() as u32,
                ),
                primary: id == main,
            }
        })
        .collect()
}

fn display(id: &str) -> Result<Display, String> {
    displays()
        .into_iter()
        .find(|display| display.id.to_string() == id)
        .ok_or_else(|| "That display is not connected now.".into())
}

fn desk(displays: &[Display]) -> Area {
    let left = displays
        .iter()
        .map(|d| d.area.0)
        .fold(f64::INFINITY, f64::min);
    let top = displays
        .iter()
        .map(|d| d.area.1)
        .fold(f64::INFINITY, f64::min);
    let right = displays
        .iter()
        .map(|d| d.area.0 + d.area.2)
        .fold(f64::NEG_INFINITY, f64::max);
    let bottom = displays
        .iter()
        .map(|d| d.area.1 + d.area.3)
        .fold(f64::NEG_INFINITY, f64::max);
    if left.is_finite() && top.is_finite() {
        (left, top, right - left, bottom - top)
    } else {
        (0.0, 0.0, 1.0, 1.0)
    }
}

fn scaled(display: &Display, max_width: u32) -> Result<(u32, u32), String> {
    let (width, height) = display.pixels;
    if width == 0 || height == 0 {
        return Err("The display has no size.".into());
    }
    Ok(if width > max_width {
        (
            max_width,
            ((u64::from(height) * u64::from(max_width)) / u64::from(width)).max(2) as u32,
        )
    } else {
        (width, height)
    })
}

type Layout = Arc<HashMap<char, keyboard::LayoutKey>>;

#[derive(Default)]
pub struct LoginScreen {
    hands: Hands,
    layout: Mutex<Option<(std::time::Instant, Layout)>>,
}

impl LoginScreen {
    /// The characters of the keyboard layout; macOS reads it on the main thread only.
    async fn layout(&self) -> Layout {
        if let Some((read, keys)) = self
            .layout
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            && read.elapsed() < LAYOUT_AGE
        {
            return Arc::clone(keys);
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        DispatchQueue::main().exec_async(move || {
            let _ = tx.send(
                crate::native_guard::guarded("The keyboard layout", || Ok(keyboard::current()))
                    .unwrap_or_default(),
            );
        });
        let keys = Arc::new(
            tokio::time::timeout(Duration::from_secs(2), rx)
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or_default(),
        );
        *self.layout.lock().unwrap_or_else(PoisonError::into_inner) =
            Some((std::time::Instant::now(), Arc::clone(&keys)));
        keys
    }

    async fn play(&self, display_id: String, value: Value) -> Result<(), String> {
        if !input::trusted() {
            return Err(
                "This Mac has not allowed the login window helper to type (Accessibility).".into(),
            );
        }
        let text = |name: &str| value.get(name).and_then(Value::as_str).unwrap_or_default();
        let modifiers = value.get("modifiers").and_then(Value::as_u64).unwrap_or(0);
        lock::wake();
        match text("type") {
            "pointer" => {
                let all = displays();
                let display = all
                    .iter()
                    .find(|d| d.id.to_string() == display_id)
                    .ok_or("That display is not connected now.")?;
                self.hands
                    .pointer(display.area, desk(&all), &value, input::flags(modifiers));
            }
            "key" => {
                let layout = self.layout().await;
                self.hands.key(
                    text("action") == "down",
                    text("key"),
                    text("code"),
                    modifiers,
                    &layout,
                );
            }
            // Text (a phone keyboard) goes in key by key: the password field takes keys.
            "text" => {
                let layout = self.layout().await;
                for character in text("text").chars() {
                    match layout.get(&character) {
                        Some(place) => {
                            let flags = if place.shift { input::flags(8) } else { 0 };
                            input::key(place.code, true, flags);
                            input::key(place.code, false, flags);
                        }
                        None => input::type_text(character.encode_utf8(&mut [0; 4])),
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}

fn host_name() -> String {
    let mut buffer = [0u8; 256];
    // SAFETY: `gethostname` writes at most `buffer.len()` bytes.
    if unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) } != 0 {
        return String::new();
    }
    let end = buffer
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(buffer.len());
    let name = String::from_utf8_lossy(&buffer[..end]).to_string();
    name.strip_suffix(".local")
        .map(str::to_string)
        .unwrap_or(name)
}

impl ScreenPort for LoginScreen {
    fn displays(&self) -> BoxFuture<'_, Vec<Value>> {
        Box::pin(async {
            displays()
                .iter()
                .enumerate()
                .map(|(index, d)| {
                    json!({ "id": d.id.to_string(), "label": format!("Display {}", index + 1), "width": d.pixels.0, "height": d.pixels.1, "primary": d.primary })
                })
                .collect()
        })
    }

    fn screen_allowed(&self) -> bool {
        CGPreflightScreenCaptureAccess()
    }

    fn input_allowed(&self) -> bool {
        input::trusted()
    }

    fn ask_permissions(&self) {}

    fn wake_display(&self) {
        lock::wake();
    }

    fn keep_display_on(&self) -> StreamGuard {
        Box::new(lock::Awake::hold())
    }

    fn capture(
        &self,
        display_id: String,
        max_width: u32,
    ) -> BoxFuture<'_, Result<CapturedFrame, String>> {
        Box::pin(async move {
            let (sink, mut frames) = tokio::sync::watch::channel(None);
            let _stream = self.stream(display_id, max_width, 5, sink).await?;
            let frame = tokio::time::timeout(FIRST_FRAME, frames.wait_for(Option::is_some))
                .await
                .map_err(|_| "The screen gave no picture.".to_string())?
                .map_err(|_| "The screen stream ended.".to_string())?
                .clone()
                .ok_or("The screen gave no picture.")?;
            Ok(CapturedFrame {
                width: frame.width,
                height: frame.height,
                jpeg: frame.jpeg.clone(),
            })
        })
    }

    fn stream(
        &self,
        display_id: String,
        max_width: u32,
        fps: u32,
        sink: FrameSink,
    ) -> BoxFuture<'_, Result<StreamGuard, String>> {
        Box::pin(async move {
            let display = display(&display_id)?;
            stream::start(display.id, scaled(&display, max_width)?, fps, sink).await
        })
    }

    fn video(
        &self,
        display_id: String,
        options: VideoOptions,
        sink: VideoSink,
    ) -> BoxFuture<'_, Result<VideoStream, String>> {
        Box::pin(async move {
            let display = display(&display_id)?;
            let size = scaled(&display, options.max_width)?;
            stream::start_video(
                display.id,
                size,
                options.fps,
                options.bitrate_kbps,
                options.show_pointer,
                sink,
            )
            .await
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
        (host_name(), String::new())
    }

    fn input(&self, display_id: String, value: Value) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(self.play(display_id, value))
    }

    fn release_input(&self) {
        self.hands.release();
    }

    fn input_abilities(&self) -> InputAbilities {
        InputAbilities {
            pointer: false,
            move_by: true,
            extra_buttons: true,
            wheel_steps: true,
            pinch: true,
            secure_attention: false,
        }
    }

    fn confirm(&self, _who: String) -> BoxFuture<'_, bool> {
        Box::pin(async { false })
    }
}
