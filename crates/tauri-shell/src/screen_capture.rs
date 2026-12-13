//! The screen capture of the agents' `capture_screen` and `list_capture_sources` (Electron's `ScreenCapturer` of
//! `src/main/screen-capture.ts`), Mac only. The shell gives it to the agent host through
//! `ShellEffects::screen_capture` ([`shared`]); other systems and the test mode have none, and the tool answers
//! `error.agent.screenCaptureUnavailable`.
//!
//! - Displays: CoreGraphics (`CGGetActiveDisplayList`, `CGDisplayBounds`: desktop points with the origin at the top
//!   left of the main display, as Electron's `screen.getAllDisplays()`); the name is `NSScreen.localizedName`.
//! - Windows: `CGWindowListCopyWindowInfo` (on screen, layer 0); the id is Electron's `window:<number>:0`.
//! - Permission: `CGPreflightScreenCaptureAccess` (Electron's `getMediaAccessStatus("screen")`). The first capture
//!   without it asks once (`CGRequestScreenCaptureAccess`) and fails with `error.agent.screenCapturePermissionMissing`.
//! - Image: the system's `screencapture -x` (no sound) of the display rectangle, the region, or the window (`-l`,
//!   no shadow), as PNG. The agent host makes a large image smaller.
use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use codebot_app_services::native_tools::{ScreenCapture, ScreenCaptureImage};
use serde_json::{Value, json};
use tauri::AppHandle;

const MAX_LISTED_WINDOWS: usize = 100;
/// The longest wait for `screencapture` and for the display names of the main thread.
const CAPTURE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const NAMES_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// The screen capture of this app; `None` outside macOS and in the shell's test mode (it never reads the user's
/// screen).
pub fn shared(app: &AppHandle) -> Option<Arc<dyn ScreenCapture>> {
    if !cfg!(target_os = "macos") || crate::shell::test_mode() {
        return None;
    }
    static CAPTURER: OnceLock<Arc<Capturer>> = OnceLock::new();
    let capturer = CAPTURER.get_or_init(|| Arc::new(Capturer { app: app.clone(), asked: Default::default() }));
    Some(Arc::clone(capturer) as Arc<dyn ScreenCapture>)
}

/// `sourceText(key)` of the texts that the capture gives (`packages/i18n/src/messages/en/source.ts`).
fn source_text(key: &str) -> String {
    match key {
        "error.agent.screenCaptureDisplayMissing" => "That display is not connected now. Call list_capture_sources to get the current display ids.",
        "error.agent.screenCaptureFailed" => "The screen capture failed. Try again.",
        "error.agent.screenCaptureListPermission" => "OpenBot Code does not have the Screen Recording permission yet, so it cannot list the windows. To capture a display, call capture_screen with target screen. The user approves the capture first, and then macOS can ask the user for the permission.",
        "error.agent.screenCapturePermissionMissing" => "OpenBot Code does not have the Screen Recording permission. Ask the user to open System Settings > Privacy & Security > Screen & System Audio Recording, turn on OpenBot Code, then quit and open OpenBot Code again.",
        "error.agent.screenCaptureRegionOutside" => "The region is not inside one display. Use desktop points inside the bounds of one display from list_capture_sources.",
        "error.agent.screenCaptureWindowMissing" => "That window is not open now. Call list_capture_sources to get the current window ids.",
        _ => key,
    }
    .to_string()
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Rect {
    fn contains(&self, inner: &Rect) -> bool {
        inner.x >= self.x
            && inner.y >= self.y
            && inner.x + inner.width <= self.x + self.width
            && inner.y + inner.height <= self.y + self.height
    }

    fn json(&self) -> Value {
        json!({ "x": number(self.x), "y": number(self.y), "width": number(self.width), "height": number(self.height) })
    }

    /// The `-R` value of `screencapture`: whole points that hold the rectangle.
    pub(crate) fn capture_arg(&self) -> String {
        let x = self.x.floor();
        let y = self.y.floor();
        let width = ((self.x + self.width).ceil() - x).max(1.0);
        let height = ((self.y + self.height).ceil() - y).max(1.0);
        format!("{x},{y},{width},{height}")
    }
}

/// A number as JSON gives it: whole numbers without a fraction.
fn number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9.0e15 { json!(value as i64) } else { json!(value) }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Display {
    pub id: u32,
    pub name: String,
    pub bounds: Rect,
    pub scale_factor: f64,
    pub primary: bool,
}

impl Display {
    fn json(&self) -> Value {
        json!({
            "id": self.id.to_string(),
            "name": self.name,
            "bounds": self.bounds.json(),
            "scaleFactor": number(self.scale_factor),
            "primary": self.primary,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Window {
    pub number: u32,
    pub name: String,
}

impl Window {
    fn id(&self) -> String {
        format!("window:{}:0", self.number)
    }
}

struct Capturer {
    app: AppHandle,
    /// `#askedForPermission`.
    asked: std::sync::atomic::AtomicBool,
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(work).await.map_err(|error| error.to_string())
}

fn capture_failed(operation: &str, cause: &str) -> String {
    tracing::warn!(operation, cause, "A screen capture failed.");
    source_text("error.agent.screenCaptureFailed")
}

impl Capturer {
    fn asked(&self) -> bool {
        self.asked.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// `#requirePermission(ask)`.
    fn require_permission(&self, ask: bool) -> Result<(), String> {
        if mac::screen_access_granted() {
            return Ok(());
        }
        if !ask && !self.asked() {
            return Err(source_text("error.agent.screenCaptureListPermission"));
        }
        if !self.asked.swap(true, std::sync::atomic::Ordering::SeqCst) {
            let _ = self.app.run_on_main_thread(|| {
                let _ = crate::native_guard::guarded("The Screen Recording request", || {
                    mac::request_screen_access();
                    Ok(())
                });
            });
        }
        Err(source_text("error.agent.screenCapturePermissionMissing"))
    }

    async fn displays(&self) -> Vec<Display> {
        let names = mac::display_names(&self.app).await;
        blocking(move || crate::native_guard::guarded("The display list", || Ok(mac::displays(&names))))
            .await
            .and_then(|found| found)
            .unwrap_or_default()
    }

    async fn windows(&self) -> Result<Vec<Window>, String> {
        blocking(|| crate::native_guard::guarded("The window list", mac::windows))
            .await
            .and_then(|found| found)
            .map_err(|cause| capture_failed("sources", &cause))
    }

    async fn screencapture(&self, args: Vec<String>, name: String) -> Result<ScreenCaptureImage, String> {
        let png = blocking(move || run_screencapture(&args)).await.and_then(|found| found);
        match png {
            Ok(png) if !png.is_empty() => Ok(ScreenCaptureImage { png, source_name: name }),
            // An empty image on macOS: the permission is missing (`#nonEmpty`).
            Ok(_) => Err(source_text("error.agent.screenCapturePermissionMissing")),
            Err(cause) => Err(capture_failed("capture", &cause)),
        }
    }
}

/// `screencapture -x -t png <args> <file>` in a new private folder: the bytes of the file (empty when it made none).
/// A `screencapture` that does not end in 30 s is stopped.
fn run_screencapture(args: &[String]) -> Result<Vec<u8>, String> {
    let folder = std::env::temp_dir().join(format!("codebot-capture-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&folder).map_err(|error| error.to_string())?;
    let read = capture_into(&folder, args);
    let _ = std::fs::remove_dir_all(&folder);
    read
}

fn capture_into(folder: &std::path::Path, args: &[String]) -> Result<Vec<u8>, String> {
    let file = folder.join("capture.png");
    let errors = folder.join("stderr.txt");
    let mut child = std::process::Command::new("/usr/sbin/screencapture")
        .arg("-x")
        .args(["-t", "png"])
        .args(args)
        .arg(&file)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::fs::File::create(&errors).map_err(|error| error.to_string())?)
        .spawn()
        .map_err(|error| error.to_string())?;
    let started = std::time::Instant::now();
    let status = loop {
        match child.try_wait().map_err(|error| error.to_string())? {
            Some(status) => break status,
            None if started.elapsed() > CAPTURE_TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("screencapture did not end in 30 s.".into());
            }
            None => std::thread::sleep(std::time::Duration::from_millis(50)),
        }
    };
    if !status.success() {
        let text = std::fs::read_to_string(&errors).unwrap_or_default();
        return Err(format!("screencapture ended with {status}: {}", text.trim()));
    }
    Ok(std::fs::read(&file).unwrap_or_default())
}

fn rect_of(value: &Value) -> Option<Rect> {
    Some(Rect {
        x: value.get("x")?.as_f64()?,
        y: value.get("y")?.as_f64()?,
        width: value.get("width")?.as_f64()?,
        height: value.get("height")?.as_f64()?,
    })
}

#[async_trait]
impl ScreenCapture for Capturer {
    async fn list_sources(&self) -> Result<Value, String> {
        self.require_permission(false)?;
        let displays: Vec<Value> = self.displays().await.iter().map(Display::json).collect();
        let windows: Vec<Value> = self
            .windows()
            .await?
            .iter()
            .take(MAX_LISTED_WINDOWS)
            .map(|window| json!({ "id": window.id(), "name": window.name }))
            .collect();
        Ok(json!({ "displays": displays, "windows": windows }))
    }

    async fn list_displays(&self) -> Vec<Value> {
        self.displays().await.iter().map(Display::json).collect()
    }

    async fn prompts_for_permission(&self) -> bool {
        !self.asked() && !mac::screen_access_granted()
    }

    async fn capture(&self, request: &Value) -> Result<ScreenCaptureImage, String> {
        self.require_permission(true)?;
        let target = request.get("target").and_then(Value::as_str).unwrap_or_default();
        if target == "window" {
            let wanted = request.get("windowId").and_then(Value::as_str).unwrap_or_default();
            let windows = self.windows().await?;
            let Some(window) = windows.into_iter().find(|window| window.id() == wanted) else {
                return Err(source_text("error.agent.screenCaptureWindowMissing"));
            };
            return self.screencapture(vec!["-o".into(), "-l".into(), window.number.to_string()], window.name).await;
        }
        let displays = self.displays().await;
        let region = request.get("region").and_then(rect_of);
        let display = match (target, &region) {
            ("region", Some(region)) => displays.iter().find(|display| display.bounds.contains(region)),
            _ => match request.get("displayId").and_then(Value::as_str) {
                Some(id) => displays.iter().find(|display| display.id.to_string() == id),
                None => displays.iter().find(|display| display.primary),
            },
        };
        let Some(display) = display else {
            return Err(source_text(if target == "region" {
                "error.agent.screenCaptureRegionOutside"
            } else {
                "error.agent.screenCaptureDisplayMissing"
            }));
        };
        let area = if target == "region" { region.unwrap_or(display.bounds) } else { display.bounds };
        self.screencapture(vec!["-R".into(), area.capture_arg()], display.name.clone()).await
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub(crate) mod mac {
    use super::{Display, Rect, Window};
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString};
    use std::collections::HashMap;
    use std::ffi::c_void;
    use tauri::AppHandle;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CgPoint {
        x: f64,
        y: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CgSize {
        width: f64,
        height: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CgRect {
        origin: CgPoint,
        size: CgSize,
    }

    const ON_SCREEN_ONLY: u32 = 1 << 0;
    const EXCLUDE_DESKTOP_ELEMENTS: u32 = 1 << 4;

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGPreflightScreenCaptureAccess() -> bool;
        fn CGRequestScreenCaptureAccess() -> bool;
        fn CGGetActiveDisplayList(max: u32, displays: *mut u32, count: *mut u32) -> i32;
        fn CGDisplayBounds(display: u32) -> CgRect;
        fn CGMainDisplayID() -> u32;
        fn CGDisplayCopyDisplayMode(display: u32) -> *mut c_void;
        fn CGDisplayModeGetPixelWidth(mode: *mut c_void) -> usize;
        fn CGDisplayModeRelease(mode: *mut c_void);
        fn CGWindowListCopyWindowInfo(option: u32, relative_to: u32) -> *mut c_void;
    }

    pub fn screen_access_granted() -> bool {
        // SAFETY: a plain CoreGraphics call without arguments.
        unsafe { CGPreflightScreenCaptureAccess() }
    }

    /// Asks the user once for Screen Recording (the system prompt); on the main thread.
    pub fn request_screen_access() {
        // SAFETY: a plain CoreGraphics call without arguments.
        let _ = unsafe { CGRequestScreenCaptureAccess() };
    }

    /// `NSScreen.localizedName` of each display number (`NSScreenNumber`), read on the main thread.
    pub async fn display_names(app: &AppHandle) -> HashMap<u32, String> {
        let (send, receive) = tokio::sync::oneshot::channel();
        let read = move || {
            let mut names = HashMap::new();
            // A panic or an exception of AppKit leaves the names empty; it does not end the app.
            let _ = crate::native_guard::guarded("The display names", || {
                read_names(&mut names);
                Ok(())
            });
            let _ = send.send(names);
        };
        if app.run_on_main_thread(read).is_err() {
            return HashMap::new();
        }
        // The main thread can be busy: the displays then have no name.
        tokio::time::timeout(super::NAMES_TIMEOUT, receive).await.ok().and_then(Result::ok).unwrap_or_default()
    }

    /// `NSScreen.localizedName` of each display number; on the main thread (nothing without the marker).
    fn read_names(names: &mut HashMap<u32, String>) {
        let Some(mtm) = objc2::MainThreadMarker::new() else { return };
        let key = NSString::from_str("NSScreenNumber");
        for screen in objc2_app_kit::NSScreen::screens(mtm).iter() {
            let number = screen
                .deviceDescription()
                .objectForKey(&key)
                .and_then(|value| value.downcast_ref::<NSNumber>().map(NSNumber::unsignedIntValue));
            if let Some(number) = number {
                names.insert(number, screen.localizedName().to_string());
            }
        }
    }

    pub fn displays(names: &HashMap<u32, String>) -> Vec<Display> {
        let mut ids = [0u32; 32];
        let mut count = 0u32;
        // SAFETY: `ids` holds 32 display ids and `count` gets the number written.
        if unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) } != 0 {
            return Vec::new();
        }
        // SAFETY: a plain CoreGraphics call without arguments.
        let main = unsafe { CGMainDisplayID() };
        ids[..(count as usize).min(ids.len())]
            .iter()
            .map(|&id| {
                // SAFETY: `id` is an active display id.
                let bounds = unsafe { CGDisplayBounds(id) };
                // SAFETY: the mode is released after its pixel width is read (Create rule).
                let pixels = unsafe {
                    let mode = CGDisplayCopyDisplayMode(id);
                    if mode.is_null() {
                        0
                    } else {
                        let width = CGDisplayModeGetPixelWidth(mode);
                        CGDisplayModeRelease(mode);
                        width
                    }
                };
                let scale_factor =
                    if pixels > 0 && bounds.size.width > 0.0 { pixels as f64 / bounds.size.width } else { 1.0 };
                Display {
                    id,
                    name: names.get(&id).cloned().unwrap_or_default(),
                    bounds: Rect { x: bounds.origin.x, y: bounds.origin.y, width: bounds.size.width, height: bounds.size.height },
                    scale_factor,
                    primary: id == main,
                }
            })
            .collect()
    }

    fn text(dictionary: &NSDictionary<NSString, AnyObject>, key: &str) -> Option<String> {
        let value = dictionary.objectForKey(&NSString::from_str(key))?;
        value.downcast_ref::<NSString>().map(NSString::to_string)
    }

    fn integer(dictionary: &NSDictionary<NSString, AnyObject>, key: &str) -> Option<i64> {
        let value = dictionary.objectForKey(&NSString::from_str(key))?;
        value.downcast_ref::<NSNumber>().map(NSNumber::longLongValue)
    }

    /// The windows on the screen, front first (layer 0: the apps' normal windows), with a name.
    pub fn windows() -> Result<Vec<Window>, String> {
        // SAFETY: a CoreGraphics call; the array it gives is owned here (Create rule) and is an `NSArray` of
        // `NSDictionary` (toll-free bridged).
        let array: Retained<NSArray<NSDictionary<NSString, AnyObject>>> = unsafe {
            let raw = CGWindowListCopyWindowInfo(ON_SCREEN_ONLY | EXCLUDE_DESKTOP_ELEMENTS, 0);
            Retained::from_raw(raw.cast()).ok_or("The window list is not available.")?
        };
        let own = i64::from(std::process::id());
        Ok(array
            .iter()
            .filter(|window| integer(window, "kCGWindowLayer") == Some(0))
            .filter(|window| integer(window, "kCGWindowOwnerPID") != Some(own))
            .filter_map(|window| {
                let number = u32::try_from(integer(&window, "kCGWindowNumber")?).ok()?;
                let title = text(&window, "kCGWindowName").unwrap_or_default();
                let owner = text(&window, "kCGWindowOwnerName").unwrap_or_default();
                let name = match (title.trim().is_empty(), owner.trim().is_empty()) {
                    (false, _) => title,
                    (true, false) => owner,
                    (true, true) => return None,
                };
                Some(Window { number, name })
            })
            .collect())
    }
}

#[cfg(not(target_os = "macos"))]
pub(crate) mod mac {
    use super::{Display, Window};
    use std::collections::HashMap;
    use tauri::AppHandle;

    pub fn screen_access_granted() -> bool {
        false
    }

    pub fn request_screen_access() {}

    pub async fn display_names(_app: &AppHandle) -> HashMap<u32, String> {
        HashMap::new()
    }

    pub fn displays(_names: &HashMap<u32, String>) -> Vec<Display> {
        Vec::new()
    }

    pub fn windows() -> Result<Vec<Window>, String> {
        Err("No screen capture on this system.".into())
    }
}

#[cfg(test)]
mod tests {
    use super::Rect;

    #[test]
    fn a_region_becomes_whole_points_that_hold_it() {
        let region = Rect { x: 10.5, y: -20.0, width: 100.2, height: 50.0 };
        assert_eq!(region.capture_arg(), "10,-20,101,50");
        let display = Rect { x: 0.0, y: 0.0, width: 1440.0, height: 900.0 };
        assert!(display.contains(&Rect { x: 0.0, y: 0.0, width: 1440.0, height: 900.0 }));
        assert!(!display.contains(&Rect { x: 1400.0, y: 0.0, width: 100.0, height: 10.0 }));
    }
}
