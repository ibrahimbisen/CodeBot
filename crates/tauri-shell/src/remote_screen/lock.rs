//! The lock screen of this Mac for the remote screen: the owner's setting and what keeps the display on for it.
//!
//! The lock screen belongs to the session of the user who is signed in, so the app itself captures it and types on it,
//! with the Screen Recording and Accessibility permissions that remote control needs anyway. There is no helper and no
//! stored password: the viewer types the password on the lock screen. The login window after a restart or a sign-out
//! belongs to another session, where this app does not run.
//!
//! Security rules: off until a person turns it on at this Mac; only the server's owner gets the picture and may type
//! (`codebot_host::remote_screen::secure`); everybody else gets a text and no input reaches the lock screen.

use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use codebot_host::error::HostError;
use codebot_host::ports::{BoxFuture, HostResult, LockedScreenAccess};
use codebot_host::remote_screen::CapturedFrame;
use objc2_foundation::NSString;
use serde_json::{Value, json};
use tokio::sync::watch;

use super::stream::Cf;

/// The file of the setting in the app's data folder.
pub const FILE: &str = "remote-locked-access.json";

/// "Allow access when this computer is locked". A missing or unreadable file is off.
pub struct Setting {
    file: PathBuf,
    on: AtomicBool,
}

impl Setting {
    pub fn load(file: PathBuf) -> Self {
        let on = std::fs::read(&file)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .and_then(|value| value.get("enabled").and_then(Value::as_bool))
            .unwrap_or(false);
        Self { file, on: AtomicBool::new(on) }
    }

    pub fn on(&self) -> bool {
        self.on.load(Ordering::SeqCst)
    }

    /// Off takes effect even when the file cannot be written; on only when it is kept.
    pub fn set(&self, on: bool) -> std::io::Result<()> {
        if !on {
            self.on.store(false, Ordering::SeqCst);
            return match std::fs::remove_file(&self.file) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
                _ => Ok(()),
            };
        }
        if let Some(folder) = self.file.parent() {
            std::fs::create_dir_all(folder)?;
        }
        std::fs::write(&self.file, json!({ "enabled": true }).to_string())?;
        self.on.store(true, Ordering::SeqCst);
        Ok(())
    }
}

/// The setting for the settings page of this Mac.
pub struct Access {
    pub setting: Arc<Setting>,
    /// Whether macOS allows what the part needs; asks for what is missing.
    pub permitted: Box<dyn Fn() -> bool + Send + Sync>,
}

impl Access {
    fn state(&self) -> Value {
        json!({ "state": if self.setting.on() { "on" } else { "off" }, "platform": "darwin" })
    }

    fn change(&self, enabled: bool) -> HostResult<Value> {
        if enabled && !(self.permitted)() {
            return Err(HostError::text("error.remote.lockedAccessPermissions"));
        }
        self.setting.set(enabled).map_err(|error| {
            tracing::warn!("remote screen: the lock screen setting was not saved: {error}");
            HostError::text("error.remote.lockedAccessChangeFailed")
        })?;
        tracing::info!("remote screen: access to the lock screen is {} now", if enabled { "on" } else { "off" });
        Ok(self.state())
    }
}

impl LockedScreenAccess for Access {
    fn active(&self) -> bool {
        self.setting.on()
    }

    fn status(&self) -> BoxFuture<'_, HostResult<Value>> {
        Box::pin(std::future::ready(Ok(self.state())))
    }

    fn set(&self, enabled: bool) -> BoxFuture<'_, HostResult<Value>> {
        Box::pin(std::future::ready(self.change(enabled)))
    }
}

/// What a viewer reads instead of the picture of the lock screen; `None` when the viewer gets the picture.
/// `screen` and `input`: macOS allows Screen Recording and Accessibility, which only a person at this Mac can change.
pub fn notice_key(owner: bool, on: bool, screen: bool, input: bool) -> Option<&'static str> {
    match (owner, on) {
        (false, _) => Some("status.remote.macLockScreenOwnerOnly"),
        (true, false) if !screen => Some("status.remote.macLockScreenNoScreenRecording"),
        (true, false) if !input => Some("status.remote.macLockScreenNoAccessibility"),
        (true, false) => Some("status.remote.macLockScreenOff"),
        (true, true) => None,
    }
}

/// Why there is no picture of the lock screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoPicture {
    /// The display did not wake.
    DisplayAsleep,
    /// macOS does not let the app record the lock screen.
    CaptureRefused,
    /// The capture started and gave nothing.
    Nothing,
}

impl NoPicture {
    pub fn text_key(self) -> &'static str {
        match self {
            Self::DisplayAsleep => "status.remote.macLockScreenAsleep",
            Self::CaptureRefused => "status.remote.macLockScreenRefused",
            Self::Nothing => "status.remote.macLockScreenNoPicture",
        }
    }

    pub fn log_text(self) -> &'static str {
        match self {
            Self::DisplayAsleep => "display asleep",
            Self::CaptureRefused => "capture refused",
            Self::Nothing => "no frame from the capture",
        }
    }
}

/// How long the picture may stay the same after a typed character before the viewer is told that macOS may not take
/// its keys. A character in the password field shows as a dot.
const KEY_PATIENCE: Duration = Duration::from_secs(4);

/// What the lock screen does with the picture and the keys: macOS can give a black picture or drop the keys without an
/// error, so both are read from the frames. The stream gives a frame only when the screen changed.
pub struct Watch {
    frames: watch::Receiver<Option<Arc<CapturedFrame>>>,
    /// When the first character without an answer was typed, and the frames as they were then.
    typed: Option<(Instant, watch::Receiver<Option<Arc<CapturedFrame>>>)>,
}

/// What is wrong with a lock screen that has a picture.
#[derive(Debug, PartialEq, Eq)]
pub enum Trouble {
    Black,
    NoKeys,
}

impl Watch {
    pub fn new(frames: watch::Receiver<Option<Arc<CapturedFrame>>>) -> Self {
        Self { frames, typed: None }
    }

    /// The viewer typed a character that shows on the screen.
    pub fn typed(&mut self, now: Instant) {
        if self.typed.is_none() {
            let mut since = self.frames.clone();
            since.mark_unchanged();
            self.typed = Some((now, since));
        }
    }

    pub fn trouble(&mut self, now: Instant, black: impl Fn(&[u8]) -> bool) -> Option<Trouble> {
        let latest = self.frames.borrow().clone();
        if latest.is_some_and(|frame| black(&frame.jpeg)) {
            return Some(Trouble::Black);
        }
        let (since, frames) = self.typed.as_ref()?;
        // A new frame, or a stream that ended: nothing to tell about that key.
        if frames.has_changed().unwrap_or(true) {
            self.typed = None;
            return None;
        }
        (now.duration_since(*since) >= KEY_PATIENCE).then_some(Trouble::NoKeys)
    }
}

/// Whether this input of a viewer puts a character on the screen.
pub fn shows_a_character(input: &Value) -> bool {
    let text = |name: &str| input.get(name).and_then(Value::as_str).unwrap_or_default();
    match text("type") {
        "text" => !text("text").is_empty(),
        // 8 is Shift; with another modifier a key is a shortcut.
        "key" => {
            text("action") == "down"
                && text("key").chars().count() == 1
                && input.get("modifiers").and_then(Value::as_u64).unwrap_or(0) & !8 == 0
        }
        _ => false,
    }
}

#[repr(C)]
struct Rect {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFDataCreate(allocator: *const c_void, bytes: *const u8, length: isize) -> *mut c_void;
}

#[link(name = "ImageIO", kind = "framework")]
unsafe extern "C" {
    fn CGImageSourceCreateWithData(data: *const c_void, options: *const c_void) -> *mut c_void;
    fn CGImageSourceCreateImageAtIndex(source: *mut c_void, index: usize, options: *const c_void) -> *mut c_void;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGDisplayIsAsleep(display: u32) -> u32;
    fn CGColorSpaceCreateDeviceRGB() -> *mut c_void;
    fn CGBitmapContextCreate(
        data: *mut c_void,
        width: usize,
        height: usize,
        bits_per_component: usize,
        bytes_per_row: usize,
        space: *mut c_void,
        info: u32,
    ) -> *mut c_void;
    fn CGContextDrawImage(context: *mut c_void, rect: Rect, image: *mut c_void);
}

const SAMPLE: usize = 32;
/// No colour of a black picture is brighter (of 255).
const BLACK: u8 = 8;

/// Whether the picture is black all over. A picture that cannot be read is not called black.
pub fn is_black(picture: &[u8]) -> bool {
    let mut pixels = vec![0u8; SAMPLE * SAMPLE * 4];
    let Ok(length) = isize::try_from(picture.len()) else { return false };
    // SAFETY: every object is made here and released by `Cf`; `pixels` outlives the context and has the size that the
    // context is told.
    unsafe {
        let data = Cf(CFDataCreate(std::ptr::null(), picture.as_ptr(), length));
        if data.0.is_null() {
            return false;
        }
        let source = Cf(CGImageSourceCreateWithData(data.0, std::ptr::null()));
        if source.0.is_null() {
            return false;
        }
        let image = Cf(CGImageSourceCreateImageAtIndex(source.0, 0, std::ptr::null()));
        let space = Cf(CGColorSpaceCreateDeviceRGB());
        if image.0.is_null() || space.0.is_null() {
            return false;
        }
        // 1: the alpha is the last of the four bytes.
        let context = Cf(CGBitmapContextCreate(pixels.as_mut_ptr().cast(), SAMPLE, SAMPLE, 8, SAMPLE * 4, space.0, 1));
        if context.0.is_null() {
            return false;
        }
        let side = SAMPLE as f64;
        CGContextDrawImage(context.0, Rect { x: 0.0, y: 0.0, width: side, height: side }, image.0);
    }
    pixels.chunks_exact(4).all(|pixel| pixel[..3].iter().all(|colour| *colour <= BLACK))
}

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOPMAssertionDeclareUserActivity(name: *const c_void, user_type: u32, id: *mut u32) -> i32;
    fn IOPMAssertionCreateWithName(kind: *const c_void, level: u32, name: *const c_void, id: *mut u32) -> i32;
    fn IOPMAssertionRelease(id: u32) -> i32;
}

const NAME: &str = "CodeBot shows the lock screen to its owner";
const LOCAL_USER: u32 = 0;
const LEVEL_ON: u32 = 255;

fn cf(text: &NSString) -> *const c_void {
    // `NSString` is toll-free bridged to `CFString`.
    (text as *const NSString).cast()
}

/// Turns the display on, as a key press of a person does. The lock screen turns it off soon after the last input, and
/// macOS has no picture of a display that is off.
pub fn wake() {
    let name = NSString::from_str(NAME);
    let mut id = 0u32;
    // SAFETY: the name lives for the call and `id` is a valid place for the assertion's number.
    unsafe {
        if IOPMAssertionDeclareUserActivity(cf(&name), LOCAL_USER, &mut id) == 0 {
            IOPMAssertionRelease(id);
        }
    }
}

/// The display is off now.
pub fn display_asleep(display: u32) -> bool {
    // SAFETY: a plain question about a display number.
    unsafe { CGDisplayIsAsleep(display) != 0 }
}

/// Keeps the display on until it is dropped.
pub struct Awake(Option<u32>);

impl Awake {
    pub fn hold() -> Self {
        wake();
        let (kind, name) = (NSString::from_str("PreventUserIdleDisplaySleep"), NSString::from_str(NAME));
        let mut id = 0u32;
        // SAFETY: both strings live for the call and `id` is a valid place for the assertion's number.
        let made = unsafe { IOPMAssertionCreateWithName(cf(&kind), LEVEL_ON, cf(&name), &mut id) } == 0;
        Self(made.then_some(id))
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        if let Some(id) = self.0 {
            // SAFETY: the assertion that `hold` made, released once.
            unsafe { IOPMAssertionRelease(id) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn access(folder: &std::path::Path, permitted: bool) -> Access {
        Access { setting: Arc::new(Setting::load(folder.join(FILE))), permitted: Box::new(move || permitted) }
    }

    #[test]
    fn it_is_off_until_it_is_turned_on_and_stays_on() {
        let folder = tempfile::tempdir().expect("folder");
        let first = access(folder.path(), true);
        assert!(!first.active());
        assert_eq!(first.change(true).expect("on")["state"], "on");
        assert!(access(folder.path(), true).active());
        assert_eq!(first.change(false).expect("off")["state"], "off");
        assert!(!access(folder.path(), true).active());
        assert!(!folder.path().join(FILE).exists());
    }

    #[test]
    fn it_does_not_turn_on_without_the_permissions() {
        let folder = tempfile::tempdir().expect("folder");
        let part = access(folder.path(), false);
        assert!(part.change(true).is_err());
        assert!(!part.active());
    }

    #[test]
    fn a_damaged_file_is_off() {
        let folder = tempfile::tempdir().expect("folder");
        std::fs::write(folder.path().join(FILE), b"{\"enabled\":\"yes\"}").expect("write");
        assert!(!access(folder.path(), true).active());
    }

    #[test]
    fn only_the_owner_with_the_switch_on_gets_the_picture() {
        assert_eq!(notice_key(true, true, true, true), None);
        assert_eq!(notice_key(true, false, true, true), Some("status.remote.macLockScreenOff"));
        assert_eq!(notice_key(true, false, false, true), Some("status.remote.macLockScreenNoScreenRecording"));
        assert_eq!(notice_key(true, false, true, false), Some("status.remote.macLockScreenNoAccessibility"));
        assert_eq!(notice_key(false, true, true, true), Some("status.remote.macLockScreenOwnerOnly"));
        assert_eq!(notice_key(false, false, false, false), Some("status.remote.macLockScreenOwnerOnly"));
    }

    fn frame(mark: u8) -> Option<Arc<CapturedFrame>> {
        Some(Arc::new(CapturedFrame { width: 1, height: 1, jpeg: vec![mark] }))
    }

    #[test]
    fn keys_that_change_nothing_on_the_screen_are_told() {
        let (sink, frames) = watch::channel(frame(1));
        let mut watching = Watch::new(frames);
        let start = Instant::now();
        let never = |_: &[u8]| false;
        assert_eq!(watching.trouble(start, never), None);
        watching.typed(start);
        assert_eq!(watching.trouble(start + Duration::from_secs(1), never), None);
        watching.typed(start + Duration::from_secs(3));
        assert_eq!(watching.trouble(start + KEY_PATIENCE, never), Some(Trouble::NoKeys));
        sink.send(frame(2)).expect("a new picture");
        assert_eq!(watching.trouble(start + KEY_PATIENCE * 2, never), None);
        assert_eq!(watching.trouble(start + KEY_PATIENCE * 3, never), None);
        assert_eq!(watching.trouble(start, |picture| picture == [2]), Some(Trouble::Black));
    }

    #[test]
    fn only_characters_are_expected_to_show() {
        assert!(shows_a_character(&json!({ "type": "key", "action": "down", "key": "a" })));
        assert!(shows_a_character(&json!({ "type": "key", "action": "down", "key": "A", "modifiers": 8 })));
        assert!(shows_a_character(&json!({ "type": "text", "text": "a" })));
        assert!(!shows_a_character(&json!({ "type": "key", "action": "up", "key": "a" })));
        assert!(!shows_a_character(&json!({ "type": "key", "action": "down", "key": "Escape" })));
        assert!(!shows_a_character(&json!({ "type": "key", "action": "down", "key": "a", "modifiers": 4 })));
        assert!(!shows_a_character(&json!({ "type": "pointer", "action": "down" })));
    }

    fn picture(colour: u8) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, 4, 4);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.write_header().expect("a header").write_image_data(&[colour; 48]).expect("pixels");
        bytes
    }

    #[test]
    fn a_black_picture_is_known() {
        assert!(is_black(&picture(0)));
        assert!(!is_black(&picture(60)));
        assert!(!is_black(b"not a picture"));
    }
}
