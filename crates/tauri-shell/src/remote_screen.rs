//! The screen and the input of this Mac for the remote screen of the Team API peers
//! (`codebot_host::remote_screen`). Electron streamed the screen with Sunshine; this app does not bundle that
//! runtime, so the host sends JPEG frames and this module makes them and plays the viewer's input:
//!
//! - Frames: the system's `screencapture -x -t jpg` of the display, made smaller and lighter with `sips`.
//! - Input: CoreGraphics events (`CGEventPost` at the HID tap): the pointer, the wheel, the keys and typed text.
//! - Permissions: Screen Recording (`CGPreflightScreenCaptureAccess`) for the frames and Accessibility
//!   (`AXIsProcessTrusted`) for the input. A new session without them shows the system questions once per run.
//! - `askOnHost`: a dialog asks the person at this Mac to allow the session.
#![allow(unsafe_code)]

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use codebot_host::ports::BoxFuture;
use codebot_host::remote_screen::{CapturedFrame, ScreenPort};
use serde_json::{Value, json};
use tauri::{AppHandle, Manager};

use crate::screen_capture::{Display, mac};

const CAPTURE_TIMEOUT: Duration = Duration::from_secs(10);
const CONFIRM_TIMEOUT: Duration = Duration::from_secs(60);
/// The JPEG quality of `sips` (0-100).
const JPEG_QUALITY: &str = "55";

/// Gives the Team API host the screen and the input of this Mac (not in the shell's test mode).
pub fn start(app: &AppHandle) {
    if crate::shell::test_mode() {
        return;
    }
    let Some(core) = app.try_state::<Arc<crate::core::Core>>() else { return };
    let Some(context) = core.context() else { return };
    let port = Arc::new(MacScreen { app: app.clone(), asked: AtomicBool::new(false), pressed: Mutex::default() });
    codebot_core::channels::host::install_team_screen(context, port);
}

struct MacScreen {
    app: AppHandle,
    /// The permission questions were shown in this run.
    asked: AtomicBool,
    /// The pointer buttons that are down now (for the drag events).
    pressed: Mutex<HashSet<u32>>,
}

impl MacScreen {
    async fn mac_displays(&self) -> Vec<Display> {
        let names = mac::display_names(&self.app).await;
        tauri::async_runtime::spawn_blocking(move || {
            crate::native_guard::guarded("The display list", || Ok(mac::displays(&names))).unwrap_or_default()
        })
        .await
        .unwrap_or_default()
    }

    async fn display(&self, id: &str) -> Result<Display, String> {
        self.mac_displays()
            .await
            .into_iter()
            .find(|display| display.id.to_string() == id)
            .ok_or_else(|| "That display is not connected now.".to_string())
    }
}

/// The pixel size of a display.
fn pixels(display: &Display) -> (u32, u32) {
    let scale = if display.scale_factor > 0.0 { display.scale_factor } else { 1.0 };
    ((display.bounds.width * scale).round() as u32, (display.bounds.height * scale).round() as u32)
}

impl ScreenPort for MacScreen {
    fn displays(&self) -> BoxFuture<'_, Vec<Value>> {
        Box::pin(async move {
            self.mac_displays()
                .await
                .iter()
                .enumerate()
                .map(|(index, display)| {
                    let (width, height) = pixels(display);
                    let label = if display.name.trim().is_empty() { format!("Display {}", index + 1) } else { display.name.clone() };
                    json!({ "id": display.id.to_string(), "label": label, "width": width, "height": height, "primary": display.primary })
                })
                .collect()
        })
    }

    fn screen_allowed(&self) -> bool {
        mac::screen_access_granted()
    }

    fn input_allowed(&self) -> bool {
        input::trusted()
    }

    fn ask_permissions(&self) {
        if self.asked.swap(true, Ordering::SeqCst) {
            return;
        }
        let screen = !mac::screen_access_granted();
        let _ = self.app.run_on_main_thread(move || {
            let _ = crate::native_guard::guarded("The remote screen permission requests", || {
                if screen {
                    mac::request_screen_access();
                }
                if !input::trusted() {
                    input::ask_trust();
                }
                Ok(())
            });
        });
    }

    fn capture(&self, display_id: String, max_width: u32) -> BoxFuture<'_, Result<CapturedFrame, String>> {
        Box::pin(async move {
            let display = self.display(&display_id).await?;
            let (width, height) = pixels(&display);
            // `sips -Z` limits the longer side; keep the width within `max_width`.
            let longest = if width > max_width && width > 0 {
                Some(((u64::from(width.max(height)) * u64::from(max_width)) / u64::from(width)).max(1) as u32)
            } else {
                None
            };
            let area = display.bounds.capture_arg();
            let jpeg = tauri::async_runtime::spawn_blocking(move || capture_jpeg(&area, longest))
                .await
                .map_err(|error| error.to_string())??;
            if jpeg.is_empty() {
                return Err("The screen capture gave no image.".into());
            }
            let (width, height) = jpeg_size(&jpeg).ok_or("The screen capture gave an image that is not valid.")?;
            Ok(CapturedFrame { width, height, jpeg })
        })
    }

    fn input(&self, display_id: String, value: Value) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            if !input::trusted() {
                return Err("The host has not allowed OpenBot Code to control this computer (Accessibility).".into());
            }
            let display = self.display(&display_id).await?;
            let modifiers = value.get("modifiers").and_then(Value::as_u64).unwrap_or(0);
            let flags = input::flags(modifiers);
            match value.get("type").and_then(Value::as_str) {
                Some("pointer") => {
                    let fraction = |name: &str| value.get(name).and_then(Value::as_f64).unwrap_or(0.0).clamp(0.0, 1.0);
                    let bounds = display.bounds;
                    let x = bounds.x + fraction("x") * (bounds.width - 1.0).max(0.0);
                    let y = bounds.y + fraction("y") * (bounds.height - 1.0).max(0.0);
                    let button = match value.get("button").and_then(Value::as_str) {
                        Some("right") => input::RIGHT,
                        Some("middle") => input::MIDDLE,
                        _ => input::LEFT,
                    };
                    let clicks = value.get("clickCount").and_then(Value::as_i64).unwrap_or(1);
                    let mut pressed = self.pressed.lock().unwrap_or_else(PoisonError::into_inner);
                    match value.get("action").and_then(Value::as_str) {
                        Some("down") => {
                            pressed.insert(button);
                            input::mouse(input::Mouse::Down, button, x, y, clicks, flags);
                        }
                        Some("up") => {
                            pressed.remove(&button);
                            input::mouse(input::Mouse::Up, button, x, y, clicks, flags);
                        }
                        Some("move") => match pressed.iter().next() {
                            Some(&held) => input::mouse(input::Mouse::Drag, held, x, y, 1, flags),
                            None => input::mouse(input::Mouse::Move, input::LEFT, x, y, 1, flags),
                        },
                        Some("wheel") => {
                            input::mouse(input::Mouse::Move, input::LEFT, x, y, 1, flags);
                            let delta = |name: &str| value.get(name).and_then(Value::as_f64).unwrap_or(0.0);
                            input::scroll(delta("deltaX"), delta("deltaY"), flags);
                        }
                        _ => {}
                    }
                    Ok(())
                }
                Some("key") => {
                    let down = value.get("action").and_then(Value::as_str) == Some("down");
                    let key = value.get("key").and_then(Value::as_str).unwrap_or_default();
                    let code = value.get("code").and_then(Value::as_str).unwrap_or_default();
                    // The modifier keys only change the flags of the other events.
                    if matches!(key, "Shift" | "Control" | "Alt" | "Meta" | "AltGraph" | "OS") {
                        return Ok(());
                    }
                    match input::key_code(code).or_else(|| input::key_code_of_key(key)) {
                        Some(keycode) => input::key(keycode, down, flags),
                        // A character without a key of its own (an accent, an emoji): typed on the press.
                        None if down && key.chars().count() == 1 => input::type_text(key),
                        None => {}
                    }
                    Ok(())
                }
                Some("text") => {
                    input::type_text(value.get("text").and_then(Value::as_str).unwrap_or_default());
                    Ok(())
                }
                _ => Ok(()),
            }
        })
    }

    fn confirm(&self, who: String) -> BoxFuture<'_, bool> {
        Box::pin(async move {
            let request = crate::dialogs::MessageRequest {
                kind: tauri_plugin_dialog::MessageDialogKind::Warning,
                title: Some("Remote control".into()),
                text: format!("{who} wants to see and control this computer. Allow it?"),
                buttons: vec!["Allow".into(), "Do not allow".into()],
                cancel_index: 1,
            };
            matches!(tokio::time::timeout(CONFIRM_TIMEOUT, crate::dialogs::message(&self.app, &request)).await, Ok(Ok(0)))
        })
    }
}

/// `screencapture -x -t jpg -R <area>`, then `sips` (smaller when `longest` is set, and a lower JPEG quality), in a
/// new private folder.
fn capture_jpeg(area: &str, longest: Option<u32>) -> Result<Vec<u8>, String> {
    let folder = std::env::temp_dir().join(format!("codebot-remote-screen-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&folder).map_err(|error| error.to_string())?;
    let result = (|| {
        let shot = folder.join("screen.jpg");
        run(std::process::Command::new("/usr/sbin/screencapture").args(["-x", "-t", "jpg", "-R", area]).arg(&shot))?;
        let small = folder.join("small.jpg");
        let mut sips = std::process::Command::new("/usr/bin/sips");
        if let Some(longest) = longest {
            sips.args(["-Z", &longest.to_string()]);
        }
        sips.args(["-s", "format", "jpeg", "-s", "formatOptions", JPEG_QUALITY]).arg(&shot).arg("--out").arg(&small);
        match run(&mut sips) {
            Ok(()) => Ok(std::fs::read(&small).unwrap_or_default()),
            // Without `sips` the full image is sent (the host drops a frame that is too large).
            Err(_) => Ok(std::fs::read(&shot).unwrap_or_default()),
        }
    })();
    let _ = std::fs::remove_dir_all(&folder);
    result
}

/// Runs a command without input and output; stopped when it does not end in time.
fn run(command: &mut std::process::Command) -> Result<(), String> {
    let mut child = command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|error| error.to_string())?;
    let started = std::time::Instant::now();
    loop {
        match child.try_wait().map_err(|error| error.to_string())? {
            Some(status) if status.success() => return Ok(()),
            Some(status) => return Err(format!("The command ended with {status}.")),
            None if started.elapsed() > CAPTURE_TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("The command did not end in time.".into());
            }
            None => std::thread::sleep(Duration::from_millis(10)),
        }
    }
}

/// The width and the height of a JPEG (its start of frame segment).
fn jpeg_size(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.get(..2)? != [0xFF, 0xD8] {
        return None;
    }
    let mut at = 2;
    while at + 4 <= bytes.len() {
        if bytes[at] != 0xFF {
            return None;
        }
        let marker = bytes[at + 1];
        if marker == 0xFF {
            at += 1;
            continue;
        }
        let length = usize::from(u16::from_be_bytes([bytes[at + 2], bytes[at + 3]]));
        if (0xC0..=0xCF).contains(&marker) && !matches!(marker, 0xC4 | 0xC8 | 0xCC) {
            let segment = bytes.get(at + 4..at + 9)?;
            let height = u32::from(u16::from_be_bytes([segment[1], segment[2]]));
            let width = u32::from(u16::from_be_bytes([segment[3], segment[4]]));
            return (width > 0 && height > 0).then_some((width, height));
        }
        at += 2 + length;
    }
    None
}

/// The CoreGraphics input events and the Accessibility check.
mod input {
    use std::ffi::c_void;

    use objc2_foundation::{NSDictionary, NSNumber, NSString};

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CgPoint {
        x: f64,
        y: f64,
    }

    pub const LEFT: u32 = 0;
    pub const RIGHT: u32 = 1;
    pub const MIDDLE: u32 = 2;

    /// `kCGHIDEventTap`.
    const HID_TAP: u32 = 0;
    /// `kCGMouseEventClickState`.
    const CLICK_STATE: u32 = 1;
    /// `kCGScrollEventUnitPixel`.
    const PIXEL_UNITS: u32 = 0;

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGEventCreateMouseEvent(source: *const c_void, kind: u32, position: CgPoint, button: u32) -> *mut c_void;
        fn CGEventCreateKeyboardEvent(source: *const c_void, keycode: u16, down: bool) -> *mut c_void;
        fn CGEventCreateScrollWheelEvent2(
            source: *const c_void,
            units: u32,
            count: u32,
            wheel1: i32,
            wheel2: i32,
            wheel3: i32,
        ) -> *mut c_void;
        fn CGEventKeyboardSetUnicodeString(event: *mut c_void, length: usize, text: *const u16);
        fn CGEventSetFlags(event: *mut c_void, flags: u64);
        fn CGEventSetIntegerValueField(event: *mut c_void, field: u32, value: i64);
        fn CGEventPost(tap: u32, event: *mut c_void);
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(object: *const c_void);
    }

    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn AXIsProcessTrusted() -> bool;
        fn AXIsProcessTrustedWithOptions(options: *const c_void) -> bool;
    }

    /// The app may send input (Accessibility).
    pub fn trusted() -> bool {
        // SAFETY: a plain call without arguments.
        unsafe { AXIsProcessTrusted() }
    }

    /// Shows the system question for Accessibility (`kAXTrustedCheckOptionPrompt`).
    pub fn ask_trust() {
        let key = NSString::from_str("AXTrustedCheckOptionPrompt");
        let yes = NSNumber::new_bool(true);
        let options = NSDictionary::from_slices(&[&*key], &[&*yes]);
        // SAFETY: the dictionary lives for the call (`NSDictionary` is toll-free bridged to `CFDictionary`).
        let _ = unsafe { AXIsProcessTrustedWithOptions((&*options as *const NSDictionary<NSString, NSNumber>).cast()) };
    }

    /// The event flags of the viewer's modifiers (Alt 1, Control 2, Meta 4, Shift 8).
    pub fn flags(modifiers: u64) -> u64 {
        let mut flags = 0;
        if modifiers & 1 != 0 {
            flags |= 0x0008_0000;
        }
        if modifiers & 2 != 0 {
            flags |= 0x0004_0000;
        }
        if modifiers & 4 != 0 {
            flags |= 0x0010_0000;
        }
        if modifiers & 8 != 0 {
            flags |= 0x0002_0000;
        }
        flags
    }

    /// Posts an event and releases it.
    fn post(event: *mut c_void, flags: Option<u64>) {
        if event.is_null() {
            return;
        }
        // SAFETY: `event` is a new event of a CoreGraphics create call; it is released once after the post.
        unsafe {
            if let Some(flags) = flags {
                CGEventSetFlags(event, flags);
            }
            CGEventPost(HID_TAP, event);
            CFRelease(event);
        }
    }

    pub enum Mouse {
        Move,
        Down,
        Up,
        Drag,
    }

    pub fn mouse(action: Mouse, button: u32, x: f64, y: f64, clicks: i64, flags: u64) {
        let kind = match (action, button) {
            (Mouse::Move, _) => 5,
            (Mouse::Down, LEFT) => 1,
            (Mouse::Up, LEFT) => 2,
            (Mouse::Drag, LEFT) => 6,
            (Mouse::Down, RIGHT) => 3,
            (Mouse::Up, RIGHT) => 4,
            (Mouse::Drag, RIGHT) => 7,
            (Mouse::Down, _) => 25,
            (Mouse::Up, _) => 26,
            (Mouse::Drag, _) => 27,
        };
        // SAFETY: a CoreGraphics create call without a source; `post` releases the event.
        let event = unsafe { CGEventCreateMouseEvent(std::ptr::null(), kind, CgPoint { x, y }, button) };
        if !event.is_null() && matches!(kind, 1 | 2 | 3 | 4 | 25 | 26) {
            // SAFETY: `event` is the new mouse event.
            unsafe { CGEventSetIntegerValueField(event, CLICK_STATE, clicks.clamp(1, 3)) };
        }
        post(event, Some(flags));
    }

    pub fn scroll(delta_x: f64, delta_y: f64, flags: u64) {
        let wheel = |delta: f64| (-delta).round().clamp(-10_000.0, 10_000.0) as i32;
        // SAFETY: a CoreGraphics create call (two wheels); `post` releases the event.
        let event =
            unsafe { CGEventCreateScrollWheelEvent2(std::ptr::null(), PIXEL_UNITS, 2, wheel(delta_y), wheel(delta_x), 0) };
        post(event, Some(flags));
    }

    pub fn key(keycode: u16, down: bool, flags: u64) {
        // SAFETY: a CoreGraphics create call; `post` releases the event.
        let event = unsafe { CGEventCreateKeyboardEvent(std::ptr::null(), keycode, down) };
        post(event, Some(flags));
    }

    /// Types the text as Unicode key events (a few characters an event).
    pub fn type_text(text: &str) {
        let units: Vec<u16> = text.encode_utf16().collect();
        for chunk in units.chunks(16) {
            for down in [true, false] {
                // SAFETY: a CoreGraphics create call; the text is set from a live slice; `post` releases the event.
                let event = unsafe { CGEventCreateKeyboardEvent(std::ptr::null(), 0, down) };
                if event.is_null() {
                    continue;
                }
                // SAFETY: `event` is the new keyboard event and `chunk` holds `chunk.len()` UTF-16 units.
                unsafe { CGEventKeyboardSetUnicodeString(event, chunk.len(), chunk.as_ptr()) };
                post(event, Some(0));
            }
        }
    }

    /// The Mac key code of a `KeyboardEvent.code` (US layout positions).
    pub fn key_code(code: &str) -> Option<u16> {
        if let Some(letter) = code.strip_prefix("Key").filter(|rest| rest.len() == 1) {
            const LETTERS: [u16; 26] =
                [0, 11, 8, 2, 14, 3, 5, 4, 34, 38, 40, 37, 46, 45, 31, 35, 12, 15, 1, 17, 32, 9, 13, 7, 16, 6];
            let index = letter.as_bytes()[0].checked_sub(b'A')?;
            return LETTERS.get(usize::from(index)).copied();
        }
        if let Some(digit) = code.strip_prefix("Digit").filter(|rest| rest.len() == 1) {
            const DIGITS: [u16; 10] = [29, 18, 19, 20, 21, 23, 22, 26, 28, 25];
            let index = digit.as_bytes()[0].checked_sub(b'0')?;
            return DIGITS.get(usize::from(index)).copied();
        }
        Some(match code {
            "Enter" => 36,
            "NumpadEnter" => 76,
            "Tab" => 48,
            "Space" => 49,
            "Backspace" => 51,
            "Escape" => 53,
            "Delete" => 117,
            "Minus" => 27,
            "Equal" => 24,
            "BracketLeft" => 33,
            "BracketRight" => 30,
            "Backslash" => 42,
            "Semicolon" => 41,
            "Quote" => 39,
            "Backquote" => 50,
            "Comma" => 43,
            "Period" => 47,
            "Slash" => 44,
            "IntlBackslash" => 10,
            "CapsLock" => 57,
            "ArrowLeft" => 123,
            "ArrowRight" => 124,
            "ArrowDown" => 125,
            "ArrowUp" => 126,
            "Home" => 115,
            "End" => 119,
            "PageUp" => 116,
            "PageDown" => 121,
            "F1" => 122,
            "F2" => 120,
            "F3" => 99,
            "F4" => 118,
            "F5" => 96,
            "F6" => 97,
            "F7" => 98,
            "F8" => 100,
            "F9" => 101,
            "F10" => 109,
            "F11" => 103,
            "F12" => 111,
            _ => return None,
        })
    }

    /// The Mac key code of a `KeyboardEvent.key`, for the input without a `code`.
    pub fn key_code_of_key(key: &str) -> Option<u16> {
        let mut chars = key.chars();
        if let (Some(single), None) = (chars.next(), chars.next()) {
            if single.is_ascii_alphabetic() {
                return key_code(&format!("Key{}", single.to_ascii_uppercase()));
            }
            if single.is_ascii_digit() {
                return key_code(&format!("Digit{single}"));
            }
            return if single == ' ' { Some(49) } else { None };
        }
        key_code(key)
    }
}

#[cfg(test)]
mod tests {
    use super::{input, jpeg_size};

    #[test]
    fn the_size_comes_from_the_start_of_frame() {
        let jpeg = [0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, 0, 0, 0xFF, 0xC0, 0x00, 0x11, 8, 0x03, 0x20, 0x06, 0x40];
        assert_eq!(jpeg_size(&jpeg), Some((1600, 800)));
        assert_eq!(jpeg_size(b"not a jpeg"), None);
    }

    #[test]
    fn keys_map_to_mac_key_codes() {
        assert_eq!(input::key_code("KeyA"), Some(0));
        assert_eq!(input::key_code("Digit0"), Some(29));
        assert_eq!(input::key_code_of_key("c"), Some(8));
        assert_eq!(input::key_code_of_key("Enter"), Some(36));
        assert_eq!(input::key_code_of_key("é"), None);
    }
}
