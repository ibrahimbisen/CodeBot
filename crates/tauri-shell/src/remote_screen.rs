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

mod hands;
mod input;
mod jpeg;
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
use codebot_host::remote_screen::{
    CapturedFrame, FRAME_RATE, FrameSink, InputAbilities, PointerState, ScreenPort, StreamGuard, VideoOptions, VideoSink, VideoStream,
};
use codebot_host::texts::text_with;
use serde_json::{Value, json};
use tauri::{AppHandle, Manager};

use jpeg::jpeg_size;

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
            hands: hands::Hands::default(),
            shapes: pointer::Shapes::default(),
            known_displays: Mutex::default(),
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
    hands: hands::Hands,
    shapes: pointer::Shapes,
    known_displays: Mutex<Option<(Instant, Arc<Vec<Display>>)>>,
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
                let bounds = (display.bounds.x, display.bounds.y, display.bounds.width, display.bounds.height);
                self.hands.pointer(bounds, desk_of(&displays), &value, flags);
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
                let layout = self.layout().await;
                self.hands.key(down, key, code, modifiers, &layout);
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
        self.hands.release();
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
