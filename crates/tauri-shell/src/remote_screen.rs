//! The screen and the input of this Mac for the remote screen of the Team API peers
//! (`codebot_host::remote_screen`). Electron streamed the screen with Sunshine; this app does not bundle that
//! runtime, so the host sends JPEG frames and this module makes them and plays the viewer's input:
//!
//! - Frames: a ScreenCaptureKit stream of the display with hardware JPEG encoding ([`stream`]); one frame at a time
//!   from the system's `screencapture -x -t jpg` and `sips` when the stream cannot run.
//! - Input: CoreGraphics events (`CGEventPost` at the HID tap): the pointer, the wheel, the keys and typed text. A
//!   character key types the viewer's character on any layout: the key of this Mac's layout that makes it
//!   ([`keyboard`]), else the character itself. A shortcut (Command or Control) uses the key of its letter here.
//! - Clipboard: the general pasteboard (text).
//! - Permissions: Screen Recording (`CGPreflightScreenCaptureAccess`) for the frames and Accessibility
//!   (`AXIsProcessTrusted`) for the input. A new session without them shows the system questions once per run.
//! - The lock screen ([`lock`]): only for the server's owner, after a person turned it on at this Mac.
//! - `askOnHost`: a dialog asks the person at this Mac to allow the session.
#![allow(unsafe_code)]

mod keyboard;
mod lock;
mod pointer;
mod stream;
#[cfg(any(debug_assertions, feature = "test-mode"))]
mod test_screen;
mod video;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use codebot_host::ports::BoxFuture;
use codebot_host::remote_screen::play::{Button, Buttons, Carry, Pinch, Track};
use codebot_host::remote_screen::{
    CapturedFrame, FRAME_RATE, FrameSink, InputAbilities, PointerState, ScreenPort, StreamGuard, VideoOptions, VideoSink, VideoStream,
};
use codebot_host::texts::text_with;
use serde_json::{Value, json};
use tauri::{AppHandle, Manager};

use crate::screen_capture::{Display, mac};

const CAPTURE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the host keeps the layout of its keyboard before it reads it again.
const LAYOUT_AGE: Duration = Duration::from_secs(10);
const DISPLAYS_AGE: Duration = Duration::from_secs(1);
/// The widest picture of the lock screen, and how long a display that was off may take to come back.
const LOCK_WIDTH: u32 = 1_920;
const WAKE_PATIENCE: Duration = Duration::from_secs(5);
/// The JPEG quality of `sips` (0-100).
const JPEG_QUALITY: &str = "55";

/// Gives the Team API host the screen and the input of this Mac (not in the shell's test mode).
pub fn start(app: &AppHandle) {
    if crate::shell::test_mode() {
        #[cfg(any(debug_assertions, feature = "test-mode"))]
        test_screen::start(app);
        return;
    }
    let locked = Arc::new(lock::Setting::load(crate::user_data_dir(app).join(lock::FILE)));
    let asking = app.clone();
    let access = lock::Access {
        setting: Arc::clone(&locked),
        permitted: Box::new(move || {
            let allowed = mac::screen_access_granted() && input::trusted();
            if !allowed {
                ask_missing(&asking);
            }
            allowed
        }),
    };
    if let Some(context) = app.try_state::<Arc<crate::core::Core>>().as_ref().and_then(|core| core.context()) {
        codebot_core::channels::host::install_locked_access(context, Arc::new(access));
    }
    install(app, Arc::new(MacScreen::new(app, locked)));
}

/// Shows the system questions for the missing permissions.
fn ask_missing(app: &AppHandle) {
    let screen = !mac::screen_access_granted();
    let _ = app.run_on_main_thread(move || {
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

fn install(app: &AppHandle, port: Arc<dyn ScreenPort>) {
    let Some(core) = app.try_state::<Arc<crate::core::Core>>() else { return };
    let Some(context) = core.context() else { return };
    codebot_core::channels::host::install_team_screen(context, port);
}

impl MacScreen {
    fn new(app: &AppHandle, locked: Arc<lock::Setting>) -> Self {
        Self {
            app: app.clone(),
            locked,
            lock_display: Mutex::default(),
            lock_watch: Mutex::default(),
            lock_failure: Mutex::default(),
            asked: AtomicBool::new(false),
            buttons: Mutex::default(),
            track: Mutex::default(),
            wheel: Mutex::default(),
            pinch: Mutex::default(),
            shapes: pointer::Shapes::default(),
            known_displays: Mutex::default(),
            keys: Mutex::default(),
            layout: Mutex::default(),
        }
    }
}

struct MacScreen {
    app: AppHandle,
    /// Whether the owner may see and control the lock screen.
    locked: Arc<lock::Setting>,
    /// The display whose lock screen the owner sees.
    lock_display: Mutex<Option<u32>>,
    /// The frames of that lock screen, to see a black picture and keys that do nothing.
    lock_watch: Mutex<Option<lock::Watch>>,
    /// Why the last try gave no picture of the lock screen.
    lock_failure: Mutex<Option<lock::NoPicture>>,
    /// The permission questions were shown in this run.
    asked: AtomicBool,
    buttons: Mutex<Buttons>,
    track: Mutex<Track>,
    wheel: Mutex<Carry>,
    pinch: Mutex<Pinch>,
    shapes: pointer::Shapes,
    known_displays: Mutex<Option<(Instant, Arc<Vec<Display>>)>>,
    /// The Mac key and flags of each viewer key that is down (`code`), for its release.
    keys: Mutex<HashMap<String, (u16, u64)>>,
    /// The characters of this Mac's keyboard layout and when they were read.
    layout: Mutex<Option<(Instant, Arc<HashMap<char, keyboard::LayoutKey>>)>>,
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

    /// The characters of the keyboard layout (read on the main thread, kept for [`LAYOUT_AGE`]).
    async fn layout(&self) -> Arc<HashMap<char, keyboard::LayoutKey>> {
        if let Some((read, keys)) = self.layout.lock().unwrap_or_else(PoisonError::into_inner).as_ref()
            && read.elapsed() < LAYOUT_AGE
        {
            return Arc::clone(keys);
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        let _ = self.app.run_on_main_thread(move || {
            let keys = crate::native_guard::guarded("The keyboard layout", || Ok(keyboard::current())).unwrap_or_default();
            let _ = tx.send(keys);
        });
        let keys = Arc::new(tokio::time::timeout(Duration::from_secs(2), rx).await.ok().and_then(Result::ok).unwrap_or_default());
        *self.layout.lock().unwrap_or_else(PoisonError::into_inner) = Some((Instant::now(), Arc::clone(&keys)));
        keys
    }

    /// A key of the viewer: a character as this Mac's layout types it, a shortcut by its letter, other keys by place.
    async fn key(&self, down: bool, key: &str, code: &str, modifiers: u64) {
        let flags = input::flags(modifiers);
        if !down && let Some((keycode, held)) = self.keys.lock().unwrap_or_else(PoisonError::into_inner).remove(code) {
            input::key(keycode, false, held);
            return;
        }
        let mut chars = key.chars();
        let single = match (chars.next(), chars.next()) {
            (Some(character), None) if !character.is_control() => Some(character),
            _ => None,
        };
        let command = modifiers & 6 != 0;
        let alt_graph = modifiers & 3 == 3;
        let press = |keycode: u16, flags: u64| {
            if down {
                self.keys.lock().unwrap_or_else(PoisonError::into_inner).insert(code.to_string(), (keycode, flags));
            }
            input::key(keycode, down, flags);
        };
        match single {
            Some(' ') => press(49, flags),
            Some(character) if !command || alt_graph => {
                let found = self.layout().await.get(&character).copied();
                match found {
                    Some(place) => press(place.code, if place.shift { input::flags(8) } else { 0 }),
                    None if down => input::type_text(key),
                    None => {}
                }
            }
            Some(character) => {
                let lower = character.to_lowercase().next().unwrap_or(character);
                let found = self.layout().await.get(&lower).map(|place| place.code);
                if let Some(keycode) = found.or_else(|| input::key_code(code)).or_else(|| input::key_code_of_key(key)) {
                    press(keycode, flags);
                }
            }
            None => {
                if let Some(keycode) = input::key_code(code).or_else(|| input::key_code_of_key(key)) {
                    press(keycode, flags);
                }
            }
        }
    }

    /// A text of the lock screen with the name of this computer.
    fn lock_text(&self, key: &str) -> String {
        text_with(key, &[("name", host_name().as_str().into())])
    }

    /// Keeps and logs why there is no picture of the lock screen (each reason once, without private data).
    fn no_picture(&self, why: lock::NoPicture) -> String {
        let mut last = self.lock_failure.lock().unwrap_or_else(PoisonError::into_inner);
        if *last != Some(why) {
            tracing::warn!("remote screen: no picture of the lock screen: {}", why.log_text());
            *last = Some(why);
        }
        self.lock_text(why.text_key())
    }

    /// One input of the viewer on the display.
    async fn play(&self, display_id: String, value: Value) -> Result<(), String> {
        if !input::trusted() {
            return Err("The host has not allowed CodeBot to control this computer (Accessibility).".into());
        }
        let displays = self.recent_displays().await;
        let display = displays.iter().find(|display| display.id.to_string() == display_id).ok_or("That display is not connected now.")?;
        let modifiers = value.get("modifiers").and_then(Value::as_u64).unwrap_or(0);
        let flags = input::flags(modifiers);
        match value.get("type").and_then(Value::as_str) {
            Some("pointer") => {
                self.pointer_input(display, desk_of(&displays), &value, flags);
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
                self.key(down, key, code, modifiers).await;
                Ok(())
            }
            Some("text") => {
                input::type_text(value.get("text").and_then(Value::as_str).unwrap_or_default());
                Ok(())
            }
            _ => Ok(()),
        }
    }

    async fn display(&self, id: &str) -> Result<Display, String> {
        self.mac_displays()
            .await
            .into_iter()
            .find(|display| display.id.to_string() == id)
            .ok_or_else(|| "That display is not connected now.".to_string())
    }

    async fn recent_displays(&self) -> Arc<Vec<Display>> {
        if let Some((read, displays)) = self.known_displays.lock().unwrap_or_else(PoisonError::into_inner).as_ref()
            && read.elapsed() < DISPLAYS_AGE
        {
            return Arc::clone(displays);
        }
        let displays = Arc::new(self.mac_displays().await);
        *self.known_displays.lock().unwrap_or_else(PoisonError::into_inner) = Some((Instant::now(), Arc::clone(&displays)));
        displays
    }

    async fn recent_display(&self, id: &str) -> Result<Display, String> {
        self.recent_displays()
            .await
            .iter()
            .find(|display| display.id.to_string() == id)
            .cloned()
            .ok_or_else(|| "That display is not connected now.".to_string())
    }

    fn pointer_input(&self, display: &Display, desk: (f64, f64, f64, f64), value: &Value, flags: u64) {
        let number = |name: &str| value.get(name).and_then(Value::as_f64).unwrap_or(0.0);
        let action = value.get("action").and_then(Value::as_str).unwrap_or_default();
        let mut buttons = self.buttons.lock().unwrap_or_else(PoisonError::into_inner);
        let mut track = self.track.lock().unwrap_or_else(PoisonError::into_inner);
        let glide = |held: Option<Button>, x: f64, y: f64, delta: (i32, i32)| match held {
            Some(held) => input::mouse(input::Mouse::Drag, held, x, y, 1, flags, delta),
            None => input::mouse(input::Mouse::Move, Button::Left, x, y, 1, flags, delta),
        };
        if action == "moveBy" {
            let ((x, y), delta) = track.move_by(number("deltaX"), number("deltaY"), desk);
            glide(buttons.drag(), x, y, delta);
            return;
        }
        let bounds = display.bounds;
        let x = bounds.x + number("x").clamp(0.0, 1.0) * (bounds.width - 1.0).max(0.0);
        let y = bounds.y + number("y").clamp(0.0, 1.0) * (bounds.height - 1.0).max(0.0);
        let button = value.get("button").and_then(Value::as_str).and_then(Button::of).unwrap_or(Button::Left);
        let clicks = value.get("clickCount").and_then(Value::as_i64).unwrap_or(1);
        let delta = track.move_to(x, y);
        match action {
            "down" => {
                buttons.press(button);
                input::mouse(input::Mouse::Down, button, x, y, clicks, flags, (0, 0));
            }
            "up" => {
                buttons.release(button);
                input::mouse(input::Mouse::Up, button, x, y, clicks, flags, (0, 0));
            }
            "move" => glide(buttons.drag(), x, y, delta),
            "wheel" => {
                glide(buttons.drag(), x, y, delta);
                let steps = (number("stepX") as i32, number("stepY") as i32);
                if steps != (0, 0) {
                    self.wheel.lock().unwrap_or_else(PoisonError::into_inner).clear();
                    input::scroll(input::LINES, steps.0, steps.1, flags);
                } else {
                    let (pixels_x, pixels_y) = self.wheel.lock().unwrap_or_else(PoisonError::into_inner).take(number("deltaX"), number("deltaY"));
                    if (pixels_x, pixels_y) != (0, 0) {
                        input::scroll(input::PIXELS, pixels_x, pixels_y, flags);
                    }
                }
            }
            "pinch" => {
                let phase = value.get("phase").and_then(Value::as_str).unwrap_or_default();
                let scale = value.get("scale").and_then(Value::as_f64).unwrap_or(1.0);
                for step in self.pinch.lock().unwrap_or_else(PoisonError::into_inner).step(phase, scale) {
                    input::magnify(step, x, y);
                }
            }
            _ => {}
        }
    }
}

fn desk_of(displays: &[Display]) -> (f64, f64, f64, f64) {
    let left = displays.iter().map(|display| display.bounds.x).fold(f64::INFINITY, f64::min);
    let top = displays.iter().map(|display| display.bounds.y).fold(f64::INFINITY, f64::min);
    let right = displays.iter().map(|display| display.bounds.x + display.bounds.width).fold(f64::NEG_INFINITY, f64::max);
    let bottom = displays.iter().map(|display| display.bounds.y + display.bounds.height).fold(f64::NEG_INFINITY, f64::max);
    if left.is_finite() && top.is_finite() { (left, top, right - left, bottom - top) } else { (0.0, 0.0, 1.0, 1.0) }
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

    fn screen_locked(&self) -> bool {
        session::screen_locked()
    }

    fn ask_permissions(&self) {
        if self.asked.swap(true, Ordering::SeqCst) {
            return;
        }
        ask_missing(&self.app);
    }

    fn locked_message_for(&self, owner: bool) -> Option<String> {
        lock::notice_key(owner, self.locked.on(), mac::screen_access_granted(), input::trusted()).map(|key| self.lock_text(key))
    }

    fn secure_offer(&self) -> bool {
        !self.locked.on() && mac::screen_access_granted() && input::trusted()
    }

    fn secure_screen(&self) -> bool {
        self.locked.on() && session::screen_locked()
    }

    /// The display wakes and the capture starts, but no frame came.
    fn secure_picture_missing(&self) -> Option<String> {
        let kept = *self.lock_failure.lock().unwrap_or_else(PoisonError::into_inner);
        let display = *self.lock_display.lock().unwrap_or_else(PoisonError::into_inner);
        let why = match kept {
            Some(why) if why != lock::NoPicture::Nothing => why,
            _ if display.is_some_and(lock::display_asleep) => lock::NoPicture::DisplayAsleep,
            _ => lock::NoPicture::Nothing,
        };
        Some(self.no_picture(why))
    }

    /// The owner reads this over the picture of the lock screen: what macOS does not do there.
    fn lock_part_notice(&self) -> Option<String> {
        let mut watch = self.lock_watch.lock().unwrap_or_else(PoisonError::into_inner);
        if !self.secure_screen() {
            *watch = None;
            return None;
        }
        if !input::trusted() {
            return Some(self.lock_text("status.remote.macLockScreenNoAccessibility"));
        }
        let trouble = watch.as_mut()?.trouble(Instant::now(), lock::is_black)?;
        let (key, log) = match trouble {
            lock::Trouble::Black => ("status.remote.macLockScreenBlack", "the picture is black"),
            lock::Trouble::NoKeys => ("status.remote.macLockScreenNoKeys", "input dropped: the screen did not change after a key"),
        };
        let asleep = self.lock_display.lock().unwrap_or_else(PoisonError::into_inner).is_some_and(lock::display_asleep);
        tracing::warn!("remote screen: the lock screen: {log} (display asleep: {asleep})");
        Some(self.lock_text(key))
    }

    fn secure_frames(&self, display_id: Option<String>, sink: FrameSink) -> BoxFuture<'_, Result<StreamGuard, String>> {
        Box::pin(async move {
            *self.lock_watch.lock().unwrap_or_else(PoisonError::into_inner) = None;
            if !self.secure_screen() {
                return Err("The screen is not locked now.".into());
            }
            if !mac::screen_access_granted() {
                return Err(self.no_picture(lock::NoPicture::CaptureRefused));
            }
            let awake = lock::Awake::hold();
            // A display that was off takes a moment to come back.
            let deadline = tokio::time::Instant::now() + WAKE_PATIENCE;
            let display = loop {
                let displays = self.mac_displays().await;
                let wanted = display_id.as_deref();
                let found = displays
                    .iter()
                    .find(|display| wanted == Some(display.id.to_string().as_str()))
                    .or_else(|| displays.iter().find(|display| display.primary))
                    .cloned();
                if let Some(display) = found.as_ref().filter(|display| !lock::display_asleep(display.id)) {
                    break display.clone();
                }
                if tokio::time::Instant::now() >= deadline {
                    // A display that reports sleep can still give frames: then the capture is tried.
                    match found {
                        Some(display) => break display,
                        None => return Err(self.no_picture(lock::NoPicture::DisplayAsleep)),
                    }
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            };
            *self.lock_display.lock().unwrap_or_else(PoisonError::into_inner) = Some(display.id);
            let frames = sink.subscribe();
            let stream = self.stream(display.id.to_string(), LOCK_WIDTH, FRAME_RATE, sink).await.map_err(|error| {
                tracing::warn!("remote screen: the stream of the lock screen did not start: {error}");
                self.no_picture(lock::NoPicture::CaptureRefused)
            })?;
            *self.lock_failure.lock().unwrap_or_else(PoisonError::into_inner) = None;
            *self.lock_watch.lock().unwrap_or_else(PoisonError::into_inner) = Some(lock::Watch::new(frames));
            Ok(Box::new((stream, awake)) as StreamGuard)
        })
    }

    fn secure_input(&self, value: Value) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            if !self.secure_screen() {
                return Err("The lock screen does not take this input now.".into());
            }
            let display = *self.lock_display.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(display) = display else { return Err("The lock screen is not shown yet.".into()) };
            if !input::trusted() {
                return Err("Accessibility is not allowed.".into());
            }
            lock::wake();
            if lock::shows_a_character(&value)
                && let Some(watch) = self.lock_watch.lock().unwrap_or_else(PoisonError::into_inner).as_mut()
            {
                watch.typed(Instant::now());
            }
            // Text (a phone keyboard, a paste) goes in key by key: the password field takes keys, and nothing goes
            // to the clipboard.
            if value.get("type").and_then(Value::as_str) == Some("text") {
                let text = value.get("text").and_then(Value::as_str).unwrap_or_default();
                let layout = self.layout().await;
                for character in text.chars() {
                    match layout.get(&character) {
                        Some(place) => {
                            let flags = if place.shift { input::flags(8) } else { 0 };
                            input::key(place.code, true, flags);
                            input::key(place.code, false, flags);
                        }
                        None => input::type_text(character.encode_utf8(&mut [0; 4])),
                    }
                }
                return Ok(());
            }
            self.play(display.to_string(), value).await
        })
    }

    fn wake_display(&self) {
        crate::features::power::wake_display();
    }

    fn keep_display_on(&self) -> StreamGuard {
        Box::new(crate::features::power::DisplayOn::start())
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

    fn stream(&self, display_id: String, max_width: u32, fps: u32, sink: FrameSink) -> BoxFuture<'_, Result<StreamGuard, String>> {
        Box::pin(async move {
            let display = self.display(&display_id).await?;
            let (width, height) = pixels(&display);
            if width == 0 || height == 0 {
                return Err("The display has no size.".into());
            }
            let scaled = if width > max_width {
                (max_width, ((u64::from(height) * u64::from(max_width)) / u64::from(width)).max(2) as u32)
            } else {
                (width, height)
            };
            stream::start(display.id, scaled, fps, sink).await
        })
    }

    fn video(&self, display_id: String, options: VideoOptions, sink: VideoSink) -> BoxFuture<'_, Result<VideoStream, String>> {
        Box::pin(async move {
            let display = self.display(&display_id).await?;
            let (width, height) = pixels(&display);
            if width == 0 || height == 0 {
                return Err("The display has no size.".into());
            }
            let scaled = if width > options.max_width {
                (options.max_width, ((u64::from(height) * u64::from(options.max_width)) / u64::from(width)).max(2) as u32)
            } else {
                (width, height)
            };
            stream::start_video(display.id, scaled, options.fps, options.bitrate_kbps, options.show_pointer, sink).await
        })
    }

    fn clipboard_count(&self) -> BoxFuture<'_, i64> {
        Box::pin(async move { tauri::async_runtime::spawn_blocking(pasteboard::count).await.unwrap_or(0) })
    }

    fn clipboard_text(&self) -> BoxFuture<'_, Option<String>> {
        Box::pin(async move { tauri::async_runtime::spawn_blocking(pasteboard::text).await.ok().flatten() })
    }

    fn set_clipboard(&self, text: String) -> BoxFuture<'_, Option<i64>> {
        Box::pin(async move {
            tauri::async_runtime::spawn_blocking(move || {
                crate::features::clipboard::write_text(&text).ok()?;
                Some(pasteboard::count())
            })
            .await
            .ok()
            .flatten()
        })
    }

    fn names(&self) -> (String, String) {
        (host_name(), std::env::var("USER").unwrap_or_default())
    }

    fn input(&self, display_id: String, value: Value) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            // Only the owner's way (`secure_input`) reaches the lock screen. A release still goes through, so that no
            // key or button stays down when the screen locks under a viewer.
            if session::screen_locked() && value.get("action").and_then(Value::as_str) != Some("up") {
                return Err("The screen of this computer is locked.".into());
            }
            self.play(display_id, value).await
        })
    }

    fn release_input(&self) {
        let (x, y) = self.track.lock().unwrap_or_else(PoisonError::into_inner).at().unwrap_or((0.0, 0.0));
        if let Some(end) = self.pinch.lock().unwrap_or_else(PoisonError::into_inner).end() {
            input::magnify(end, x, y);
        }
        self.wheel.lock().unwrap_or_else(PoisonError::into_inner).clear();
        let buttons = self.buttons.lock().unwrap_or_else(PoisonError::into_inner).release_all();
        for button in buttons {
            input::mouse(input::Mouse::Up, button, x, y, 1, 0, (0, 0));
        }
        let keys: Vec<(u16, u64)> = self.keys.lock().unwrap_or_else(PoisonError::into_inner).drain().map(|(_, held)| held).collect();
        for (keycode, flags) in keys {
            input::key(keycode, false, flags);
        }
    }

    fn input_abilities(&self) -> InputAbilities {
        let pointer = self.shapes.readable(|scale| crate::native_guard::guarded("The pointer shape", || Ok(pointer::read(scale))).ok().flatten());
        InputAbilities { pointer, move_by: true, extra_buttons: true, wheel_steps: true, pinch: true, secure_attention: false }
    }

    fn pointer(&self, display_id: String) -> BoxFuture<'_, Option<PointerState>> {
        Box::pin(async move {
            let display = self.recent_display(&display_id).await.ok()?;
            let (x, y) = pointer::location()?;
            let bounds = display.bounds;
            let scale = if display.scale_factor > 0.0 { display.scale_factor } else { 1.0 };
            let (shape_number, shape) = self.shapes.current(pixels(&display).0, scale, |scale| {
                crate::native_guard::guarded("The pointer shape", || Ok(pointer::read(scale))).ok().flatten()
            });
            Some(PointerState {
                visible: true,
                x: (x - bounds.x) / (bounds.width - 1.0).max(1.0),
                y: (y - bounds.y) / (bounds.height - 1.0).max(1.0),
                shape_number,
                shape,
            })
        })
    }

    fn confirm(&self, who: String) -> BoxFuture<'_, bool> {
        Box::pin(async move { crate::features::remote_control::ask(&self.app, &who).await })
    }
}

/// The computer's name (without `.local`).
fn host_name() -> String {
    let mut buffer = [0u8; 256];
    // SAFETY: `gethostname` writes at most `buffer.len()` bytes.
    let status = unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) };
    if status != 0 {
        return String::new();
    }
    let end = buffer.iter().position(|byte| *byte == 0).unwrap_or(buffer.len());
    let name = String::from_utf8_lossy(&buffer[..end]).to_string();
    name.strip_suffix(".local").map(str::to_string).unwrap_or(name)
}

/// The general pasteboard: its change count and its text.
mod pasteboard {
    use objc2_app_kit::{NSPasteboard, NSPasteboardTypeString};

    pub fn count() -> i64 {
        NSPasteboard::generalPasteboard().changeCount() as i64
    }

    pub fn text() -> Option<String> {
        // SAFETY: `NSPasteboardTypeString` is a constant of AppKit.
        let kind = unsafe { NSPasteboardTypeString };
        NSPasteboard::generalPasteboard().stringForType(kind).map(|text| text.to_string())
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
pub(super) fn jpeg_size(bytes: &[u8]) -> Option<(u32, u32)> {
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

/// The state of the login session. A Windows build needs its own `screen_locked` (the session is locked or
/// disconnected); the host only calls [`ScreenPort::screen_locked`].
mod session {
    use std::ffi::c_void;

    use objc2_foundation::NSString;

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGSessionCopyCurrentDictionary() -> *const c_void;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFDictionaryGetValue(dictionary: *const c_void, key: *const c_void) -> *const c_void;
        fn CFBooleanGetValue(boolean: *const c_void) -> bool;
        fn CFRelease(object: *const c_void);
    }

    /// The login session shows the lock screen (`CGSSessionScreenIsLocked`; the key is only there while locked).
    pub fn screen_locked() -> bool {
        // SAFETY: the dictionary is ours (a Copy function) and we release it; the key `NSString` is toll-free
        // bridged to `CFString` and lives for the call; the value is a `CFBoolean` that the dictionary owns.
        unsafe {
            let dictionary = CGSessionCopyCurrentDictionary();
            if dictionary.is_null() {
                return false;
            }
            let key = NSString::from_str("CGSSessionScreenIsLocked");
            let value = CFDictionaryGetValue(dictionary, (&*key as *const NSString).cast());
            let locked = !value.is_null() && CFBooleanGetValue(value);
            CFRelease(dictionary);
            locked
        }
    }
}

/// The CoreGraphics input events and the Accessibility check.
mod input {
    use std::ffi::c_void;

    use codebot_host::remote_screen::play::{Button, Magnify};
    use objc2_foundation::{NSDictionary, NSNumber, NSString};

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CgPoint {
        x: f64,
        y: f64,
    }

    pub const PIXELS: u32 = 0;
    pub const LINES: u32 = 1;
    const DELTA_X: u32 = 4;
    const DELTA_Y: u32 = 5;
    const GESTURE_EVENT: u32 = 29;
    const GESTURE_KIND: u32 = 110;
    const GESTURE_MAGNIFY: i64 = 8;
    const GESTURE_AMOUNT: u32 = 113;
    const GESTURE_PHASE: u32 = 132;

    /// `kCGHIDEventTap`.
    const HID_TAP: u32 = 0;
    /// `kCGMouseEventClickState`.
    const CLICK_STATE: u32 = 1;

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
        fn CGEventSetDoubleValueField(event: *mut c_void, field: u32, value: f64);
        fn CGEventCreate(source: *const c_void) -> *mut c_void;
        fn CGEventSetType(event: *mut c_void, kind: u32);
        fn CGEventSetLocation(event: *mut c_void, position: CgPoint);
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

    pub fn mouse_kind(action: &Mouse, button: Button) -> u32 {
        match (action, button) {
            (Mouse::Move, _) => 5,
            (Mouse::Down, Button::Left) => 1,
            (Mouse::Up, Button::Left) => 2,
            (Mouse::Drag, Button::Left) => 6,
            (Mouse::Down, Button::Right) => 3,
            (Mouse::Up, Button::Right) => 4,
            (Mouse::Drag, Button::Right) => 7,
            (Mouse::Down, _) => 25,
            (Mouse::Up, _) => 26,
            (Mouse::Drag, _) => 27,
        }
    }

    pub fn mouse(action: Mouse, button: Button, x: f64, y: f64, clicks: i64, flags: u64, delta: (i32, i32)) {
        let kind = mouse_kind(&action, button);
        // SAFETY: a CoreGraphics create call without a source; `post` releases the event.
        let event = unsafe { CGEventCreateMouseEvent(std::ptr::null(), kind, CgPoint { x, y }, button.number()) };
        if !event.is_null() && matches!(kind, 1 | 2 | 3 | 4 | 25 | 26) {
            // SAFETY: `event` is the new mouse event.
            unsafe { CGEventSetIntegerValueField(event, CLICK_STATE, clicks.clamp(1, 3)) };
        }
        if !event.is_null() && delta != (0, 0) {
            // SAFETY: `event` is the new mouse event.
            unsafe {
                CGEventSetIntegerValueField(event, DELTA_X, i64::from(delta.0));
                CGEventSetIntegerValueField(event, DELTA_Y, i64::from(delta.1));
            }
        }
        post(event, Some(flags));
    }

    pub fn scroll(units: u32, delta_x: i32, delta_y: i32, flags: u64) {
        let wheel = |delta: i32| (-delta).clamp(-10_000, 10_000);
        // SAFETY: a CoreGraphics create call (two wheels); `post` releases the event.
        let event = unsafe { CGEventCreateScrollWheelEvent2(std::ptr::null(), units, 2, wheel(delta_y), wheel(delta_x), 0) };
        post(event, Some(flags));
    }

    pub fn magnify(step: Magnify, x: f64, y: f64) {
        let (phase, amount) = match step {
            Magnify::Begin => (1, 0.0),
            Magnify::Change(amount) => (2, amount),
            Magnify::End => (4, 0.0),
        };
        // SAFETY: a new event without a source gets the fields of a magnify gesture; `post` releases it.
        let event = unsafe { CGEventCreate(std::ptr::null()) };
        if event.is_null() {
            return;
        }
        // SAFETY: `event` is the new event.
        unsafe {
            CGEventSetType(event, GESTURE_EVENT);
            CGEventSetLocation(event, CgPoint { x, y });
            CGEventSetIntegerValueField(event, GESTURE_KIND, GESTURE_MAGNIFY);
            CGEventSetIntegerValueField(event, GESTURE_PHASE, phase);
            CGEventSetDoubleValueField(event, GESTURE_AMOUNT, amount);
        }
        post(event, None);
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
    use codebot_host::remote_screen::play::Button;

    #[test]
    fn each_button_has_its_own_event_kind_and_a_drag_of_two_buttons_has_one() {
        assert_eq!(input::mouse_kind(&input::Mouse::Down, Button::Middle), 25);
        assert_eq!(input::mouse_kind(&input::Mouse::Drag, Button::Back), 27);
        assert_eq!(input::mouse_kind(&input::Mouse::Up, Button::Right), 4);
        assert_eq!(input::mouse_kind(&input::Mouse::Drag, Button::Left), 6);
        assert_eq!((Button::Back.number(), Button::Forward.number()), (3, 4));
    }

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
