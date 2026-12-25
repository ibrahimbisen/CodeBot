//! The test mode that renders (TAURI-COMPAT): `CODEBOT_SHELL_TEST=1` together with `CODEBOT_SHELL_TEST_RENDER=1`, both
//! off by default. In the plain test mode the windows are hidden, so WebKit stops `requestAnimationFrame` at once and
//! suspends the page about 8 s after load: Monaco, dockview and the other views that paint in an animation frame stay
//! blank, and the harness cannot drive the page after that. In this mode each app window (main and chat) is in the
//! window list, so WebKit counts it as visible, but nobody sees it and it takes nothing from the user:
//! - its web view is not throttled in the background (`BackgroundThrottlingPolicy::Disabled`, macOS 14 and later);
//! - it is built hidden, as in the plain test mode (built visible, tao would order it in at full opacity for a
//!   moment); then the NSWindow gets alpha 0 and `ignoresMouseEvents`, and `orderBack:` puts it in the window list
//!   behind the other windows: it never becomes key and the app is not activated;
//! - its WKWebView gets `_setWindowOcclusionDetectionEnabled: NO` when it has that method (WebKit SPI): else a window
//!   behind other windows counts as occluded and `requestAnimationFrame` stops again.
//!
//! Windows and Linux have no such window. There, `CODEBOT_SHELL_TEST_SHOW=1` shows the windows, for a test machine that
//! nobody uses.
//!
//! The command `shell_test_snapshot {name}` writes a PNG of the calling web view to `<SPIKE_REPORT_DIR>/<name>.png`
//! (WKWebView `takeSnapshotWithConfiguration:` after the screen updates) and answers `{file, width, height}` (pixels).
//! Windows and Linux answer that it is not supported yet.
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde_json::{Value, json};
use tauri::utils::config::BackgroundThrottlingPolicy;
use tauri::{AppHandle, WebviewWindow, WebviewWindowBuilder, Wry};

use crate::shell;

/// The switch of the rendering test mode. It counts only in the test mode ([`shell::TEST_MODE_ENV`]).
pub const RENDER_ENV: &str = "CODEBOT_SHELL_TEST_RENDER";
/// The longest snapshot name.
pub const NAME_LIMIT: usize = 120;

/// True in the rendering test mode (both switches on).
#[inline(always)]
pub fn render_mode() -> bool {
    static MODE: OnceLock<bool> = OnceLock::new();
    shell::TEST_BUILD && *MODE.get_or_init(|| render_mode_from(shell::test_mode(), std::env::var(RENDER_ENV).ok().as_deref()))
}

/// The rendering test mode for these values: the test mode is on and `value` is a true value of the app's switches.
pub fn render_mode_from(test_mode: bool, value: Option<&str>) -> bool {
    test_mode && shell::test_mode_from(value)
}

pub const HIDDEN_MAIN_ENV: &str = "CODEBOT_SHELL_TEST_HIDDEN_MAIN";
/// Shows the windows of the rendering test mode (Windows and Linux only).
#[cfg(not(target_os = "macos"))]
pub const SHOW_ENV: &str = "CODEBOT_SHELL_TEST_SHOW";

pub fn stays_hidden(label: &str) -> bool {
    label == shell::MAIN_LABEL
        && shell::test_mode()
        && shell::test_mode_from(std::env::var(HIDDEN_MAIN_ENV).ok().as_deref())
}

/// The builder options of an app window in the rendering test mode: no background throttling.
pub fn builder_options(builder: WebviewWindowBuilder<'_, Wry, AppHandle>) -> WebviewWindowBuilder<'_, Wry, AppHandle> {
    if render_mode() { builder.background_throttling(BackgroundThrottlingPolicy::Disabled) } else { builder }
}

/// After `build`, in the rendering test mode: puts the window in the window list, invisible and click-through, and
/// stops WebKit's occlusion check (see the module doc). Does nothing in the other modes.
pub fn order_in(window: &WebviewWindow) {
    if !render_mode() || stays_hidden(window.label()) {
        return;
    }
    #[cfg(target_os = "macos")]
    if let Err(error) = window.with_webview(|webview| macos::order_in(webview.ns_window(), webview.inner())) {
        tracing::warn!(%error, "test render mode: the window was not put in the window list");
    }
    #[cfg(not(target_os = "macos"))]
    if shell::test_mode_from(std::env::var(SHOW_ENV).ok().as_deref())
        && let Err(error) = window.show()
    {
        tracing::warn!(%error, "test render mode: the window was not shown");
    }
}

pub fn answer_file_windows(window: &WebviewWindow) {
    if !shell::test_mode() {
        return;
    }
    #[cfg(target_os = "macos")]
    if let Err(error) = window.with_webview(|webview| macos::answer_file_windows(webview.inner())) {
        tracing::warn!(%error, "test mode: a file field of a page can open a real file window");
    }
    #[cfg(not(target_os = "macos"))]
    let _ = window;
}

/// A snapshot name: 1 to [`NAME_LIMIT`] characters of `A-Z`, `a-z`, `0-9`, `.`, `_` and `-` (no folder, no space).
pub fn check_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > NAME_LIMIT {
        return Err(format!("The snapshot name must have 1 to {NAME_LIMIT} characters."));
    }
    if !name.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-')) {
        return Err("The snapshot name may contain only A-Z, a-z, 0-9, '.', '_' and '-'.".into());
    }
    Ok(())
}

/// The file of the snapshot `name` in `dir`.
pub fn snapshot_file(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}.png"))
}

/// A PNG image and its size in pixels.
#[derive(Debug)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub struct Png {
    pub bytes: Vec<u8>,
    pub width: u64,
    pub height: u64,
}

/// The collection behavior of the window of the calling web view: `{ bits, stationary, ignoresCycle, managed }`. A
/// test reads it to prove that its windows stay out of Mission Control. Only in the test mode.
#[tauri::command]
pub async fn shell_test_window_behavior(webview: tauri::Webview) -> Result<Value, String> {
    if !shell::test_mode() {
        return Err(format!("shell_test_window_behavior needs {}=1.", shell::TEST_MODE_ENV));
    }
    #[cfg(target_os = "macos")]
    {
        let (done, read) = tokio::sync::oneshot::channel();
        webview
            .with_webview(move |webview| {
                let _ = done.send(crate::overlays::macos::collection_behavior(webview.ns_window()));
            })
            .map_err(|error| error.to_string())?;
        let bits = read.await.map_err(|error| error.to_string())?.ok_or("The window has no NSWindow.")?;
        // NSWindowCollectionBehavior: Managed 4, Transient 8, Stationary 16, IgnoresCycle 64.
        Ok(json!({ "bits": bits, "managed": bits & 4 != 0, "stationary": bits & 16 != 0, "ignoresCycle": bits & 64 != 0 }))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = webview;
        Err("shell_test_window_behavior is not supported on this system.".into())
    }
}

#[tauri::command]
pub async fn shell_test_collect(webview: tauri::Webview) -> Result<(), String> {
    if !shell::test_mode() {
        return Err(format!("shell_test_collect needs {}=1.", shell::TEST_MODE_ENV));
    }
    #[cfg(target_os = "macos")]
    {
        webview.with_webview(|webview| macos::collect_garbage(webview.inner())).map_err(|error| error.to_string())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = webview;
        Err("shell_test_collect is not supported on this system.".into())
    }
}

/// Writes a PNG of the calling web view to `<SPIKE_REPORT_DIR>/<name>.png` and answers `{file, width, height}`. Only in
/// the rendering test mode.
#[tauri::command]
pub async fn shell_test_snapshot(webview: tauri::Webview, name: String) -> Result<Value, String> {
    if !render_mode() {
        return Err(format!("shell_test_snapshot needs {}=1 and {RENDER_ENV}=1.", shell::TEST_MODE_ENV));
    }
    check_name(&name)?;
    let dir = std::env::var_os("SPIKE_REPORT_DIR")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| "SPIKE_REPORT_DIR is not set.".to_owned())?;
    let png = snapshot(&webview).await?;
    let file = snapshot_file(&dir, &name);
    let (width, height) = (png.width, png.height);
    let target = file.clone();
    tokio::task::spawn_blocking(move || write_file(&target, &png.bytes)).await.map_err(|e| e.to_string())??;
    Ok(json!({ "file": file.to_string_lossy(), "width": width, "height": height }))
}

/// Writes `bytes` to a part file beside `file`, then renames it over `file`, so a reader never sees half a file.
pub fn write_file(file: &Path, bytes: &[u8]) -> Result<(), String> {
    let part = file.with_extension("png.part");
    std::fs::write(&part, bytes).and_then(|()| std::fs::rename(&part, file)).map_err(|error| {
        let _ = std::fs::remove_file(&part);
        format!("The snapshot could not be written to {}: {error}", file.display())
    })
}

#[cfg(target_os = "macos")]
async fn snapshot(webview: &tauri::Webview) -> Result<Png, String> {
    /// How long a snapshot may take.
    const LIMIT: std::time::Duration = std::time::Duration::from_secs(15);
    let (sender, receiver) = tokio::sync::oneshot::channel();
    webview.with_webview(move |platform| macos::snapshot(platform.inner(), sender)).map_err(|e| e.to_string())?;
    match tokio::time::timeout(LIMIT, receiver).await {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => Err("The snapshot ended without an answer.".into()),
        Err(_) => Err(format!("The snapshot took more than {} s.", LIMIT.as_secs())),
    }
}

#[cfg(not(target_os = "macos"))]
async fn snapshot(_webview: &tauri::Webview) -> Result<Png, String> {
    Err("shell_test_snapshot is not supported on this system yet.".into())
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub(crate) mod macos {
    use std::ffi::c_void;
    use std::sync::{Mutex, PoisonError};

    use block2::{Block, RcBlock};
    use objc2::encode::{Encoding, RefEncode};
    use objc2::rc::{Allocated, Retained};
    use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
    use objc2::{ffi, msg_send, sel};
    use objc2_app_kit::NSWindow;
    use objc2_foundation::{NSArray, NSDictionary, NSRect, NSString, NSURL};
    use tokio::sync::oneshot;

    use super::Png;

    /// CoreGraphics' image, opaque. `CGImageRef` is `^{CGImage=}` in the method types of AppKit.
    #[repr(C)]
    pub(super) struct CGImage {
        _private: [u8; 0],
    }

    // SAFETY: the Objective-C type encoding of `CGImageRef`.
    unsafe impl RefEncode for CGImage {
        const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("CGImage", &[]));
    }

    pub(super) fn collect_garbage(web_view: *mut c_void) {
        let name = c"WKContextGarbageCollectJavaScriptObjects";
        // SAFETY: the function of the loaded WebKit takes one process pool; `web_view` is a live WKWebView (`with_webview`).
        unsafe {
            let function = libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr());
            if function.is_null() || web_view.is_null() {
                return;
            }
            let collect = std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*const AnyObject)>(function);
            let web_view = &*web_view.cast::<AnyObject>();
            let configuration: Retained<AnyObject> = msg_send![web_view, configuration];
            let pool: Retained<AnyObject> = msg_send![&configuration, processPool];
            collect(Retained::as_ptr(&pool));
        }
    }

    /// `NSBitmapImageFileTypePNG`.
    const PNG_FILE_TYPE: usize = 4;

    type FileAnswer = Block<dyn Fn(*mut NSArray<NSURL>)>;
    type ChooseFiles =
        unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject, *mut AnyObject, *mut FileAnswer);

    pub(super) fn answer_file_windows(web_view: *mut c_void) {
        let Some(view) = (unsafe { web_view.cast::<AnyObject>().as_ref() }) else { return };
        unsafe {
            let delegate: *mut AnyObject = msg_send![view, UIDelegate];
            let Some(class) = delegate.as_ref().map(AnyObject::class) else { return };
            ffi::class_replaceMethod(
                std::ptr::from_ref(class).cast_mut(),
                sel!(webView:runOpenPanelWithParameters:initiatedByFrame:completionHandler:),
                std::mem::transmute::<ChooseFiles, Imp>(choose_files),
                c"v@:@@@@?".as_ptr(),
            );
        }
    }

    unsafe extern "C-unwind" fn choose_files(
        _this: *mut AnyObject,
        _cmd: Sel,
        _view: *mut AnyObject,
        parameters: *mut AnyObject,
        _frame: *mut AnyObject,
        answer: *mut FileAnswer,
    ) {
        let Some(answer) = (unsafe { answer.as_ref() }) else { return };
        let several: bool = unsafe { msg_send![parameters, allowsMultipleSelection] };
        let paths = crate::effects::test_open_paths(std::env::var_os(crate::effects::TEST_OPEN_PATHS_ENV));
        let files: Vec<Retained<NSURL>> = paths
            .iter()
            .take(if several { usize::MAX } else { 1 })
            .map(|path| NSURL::fileURLWithPath(&NSString::from_str(path)))
            .collect();
        if files.is_empty() {
            return answer.call((std::ptr::null_mut(),));
        }
        let files = NSArray::from_retained_slice(&files);
        answer.call((Retained::as_ptr(&files).cast_mut(),));
    }

    /// See [`super::order_in`]. Runs on the main thread (`with_webview`).
    pub(super) fn order_in(ns_window: *mut c_void, web_view: *mut c_void) {
        // SAFETY: `with_webview` runs this on the main thread with the live NSWindow of the web view.
        if let Some(window) = unsafe { ns_window.cast::<NSWindow>().as_ref() } {
            window.setAlphaValue(0.0);
            window.setIgnoresMouseEvents(true);
            // A test window is in the window list, so Mission Control showed it as a see-through "CodeBot" window.
            crate::overlays::macos::keep_out_of_sight(window);
            window.orderBack(None);
        }
        // SAFETY: as above, the live WKWebView.
        let Some(view) = (unsafe { web_view.cast::<AnyObject>().as_ref() }) else { return };
        if view.class().responds_to(sel!(_setWindowOcclusionDetectionEnabled:)) {
            // SAFETY: WebKit's `- (void)_setWindowOcclusionDetectionEnabled:(BOOL)enabled` (`WKWebViewPrivate.h`).
            unsafe {
                let _: () = msg_send![view, _setWindowOcclusionDetectionEnabled: false];
            }
        }
    }

    /// Takes a snapshot of the WKWebView `web_view` after its next screen update and sends the PNG to `done`. Runs on
    /// the main thread (`with_webview`); WebKit calls the completion handler on the main thread too.
    pub(super) fn snapshot(web_view: *mut c_void, done: oneshot::Sender<Result<Png, String>>) {
        let done = Mutex::new(Some(done));
        let finish = move |result: Result<Png, String>| {
            if let Some(done) = done.lock().unwrap_or_else(PoisonError::into_inner).take() {
                let _ = done.send(result);
            }
        };
        // SAFETY: the live WKWebView of the calling web view, on the main thread.
        let Some(view) = (unsafe { web_view.cast::<AnyObject>().as_ref() }) else {
            return finish(Err("The web view is gone.".into()));
        };
        let Some(class) = AnyClass::get(c"WKSnapshotConfiguration") else {
            return finish(Err("WebKit has no WKSnapshotConfiguration.".into()));
        };
        // SAFETY: `+new` of an NSObject subclass, and its BOOL property `afterScreenUpdates` (macOS 10.15 and later).
        let configuration: Retained<AnyObject> = unsafe { msg_send![class, new] };
        unsafe {
            let _: () = msg_send![&*configuration, setAfterScreenUpdates: true];
        }
        let handler = RcBlock::new(move |image: *mut AnyObject, error: *mut AnyObject| {
            // SAFETY: WebKit gives an NSImage, or nil and an NSError.
            let result = match unsafe { image.as_ref() } {
                Some(image) => png(image),
                None => Err(describe(error)),
            };
            finish(result);
        });
        // SAFETY: `- (void)takeSnapshotWithConfiguration:(WKSnapshotConfiguration *)configuration
        // completionHandler:(void (^)(NSImage *, NSError *))handler`; WebKit copies the block.
        unsafe {
            let _: () = msg_send![view, takeSnapshotWithConfiguration: &*configuration, completionHandler: &*handler];
        }
    }

    /// The PNG bytes and pixel size of an NSImage: `CGImageForProposedRect:` -> `NSBitmapImageRep` -> PNG.
    pub(crate) fn png(image: &AnyObject) -> Result<Png, String> {
        // SAFETY: `- (CGImageRef)CGImageForProposedRect:(NSRect *)rect context:(NSGraphicsContext *)context
        // hints:(NSDictionary *)hints`; NULL and nil ask for the whole image. The image keeps the CGImage alive.
        let cg_image: *mut CGImage = unsafe {
            msg_send![image, CGImageForProposedRect: std::ptr::null_mut::<NSRect>(), context: None::<&AnyObject>, hints: None::<&AnyObject>]
        };
        if cg_image.is_null() {
            return Err("The snapshot has no bitmap.".into());
        }
        let class = AnyClass::get(c"NSBitmapImageRep").ok_or_else(|| "AppKit has no NSBitmapImageRep.".to_owned())?;
        // SAFETY: `+alloc`, then `- (instancetype)initWithCGImage:(CGImageRef)image`.
        let rep: Option<Retained<AnyObject>> = unsafe {
            let allocated: Allocated<AnyObject> = msg_send![class, alloc];
            msg_send![allocated, initWithCGImage: cg_image]
        };
        let rep = rep.ok_or_else(|| "The snapshot bitmap could not be read.".to_owned())?;
        let properties = NSDictionary::<NSString, AnyObject>::new();
        // SAFETY: `- (NSData *)representationUsingType:(NSBitmapImageFileType)type properties:(NSDictionary *)props`.
        let data: Option<Retained<AnyObject>> =
            unsafe { msg_send![&*rep, representationUsingType: PNG_FILE_TYPE, properties: &*properties] };
        let data = data.ok_or_else(|| "The snapshot could not be made a PNG.".to_owned())?;
        // SAFETY: NSData `length` and `getBytes:length:` into a buffer of that length; NSBitmapImageRep `pixelsWide`
        // and `pixelsHigh` (NSInteger).
        let (bytes, width, height) = unsafe {
            let length: usize = msg_send![&*data, length];
            let mut bytes = vec![0_u8; length];
            let _: () = msg_send![&*data, getBytes: bytes.as_mut_ptr().cast::<c_void>(), length: length];
            let width: isize = msg_send![&*rep, pixelsWide];
            let height: isize = msg_send![&*rep, pixelsHigh];
            (bytes, width, height)
        };
        Ok(Png { bytes, width: u64::try_from(width).unwrap_or(0), height: u64::try_from(height).unwrap_or(0) })
    }

    fn describe(error: *mut AnyObject) -> String {
        // SAFETY: an NSError or nil from WebKit; `localizedDescription` is an NSString.
        let text: Option<Retained<NSString>> = match unsafe { error.as_ref() } {
            Some(error) => unsafe { msg_send![error, localizedDescription] },
            None => None,
        };
        text.map_or_else(|| "The snapshot failed.".to_owned(), |text| format!("The snapshot failed: {text}"))
    }

    #[cfg(test)]
    mod tests {
        use block2::Block;
        use objc2::runtime::{Bool, Sel};

        use super::*;

        /// A 3 x 2 RGB PNG.
        const TINY_PNG: [u8; 73] = [
            0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00,
            0x00, 0x03, 0x00, 0x00, 0x00, 0x02, 0x08, 0x02, 0x00, 0x00, 0x00, 0x12, 0x16, 0xf1, 0x4d, 0x00, 0x00, 0x00,
            0x10, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0xcf, 0xc0, 0xc0, 0x00, 0xc1, 0x70, 0x16, 0x00, 0x3b,
            0xd8, 0x05, 0xfb, 0xde, 0x10, 0x37, 0x65, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60,
            0x82,
        ];

        /// The conversion of a snapshot image, through the same messages (debug builds check each message against the
        /// method's type encoding).
        #[test]
        fn an_image_becomes_a_png_of_its_pixel_size() {
            let data_class = AnyClass::get(c"NSData").unwrap();
            let image_class = AnyClass::get(c"NSImage").unwrap();
            // SAFETY: `+dataWithBytes:length:` copies the bytes; `+alloc` and `-initWithData:` of NSImage.
            let image: Retained<AnyObject> = unsafe {
                let data: Retained<AnyObject> =
                    msg_send![data_class, dataWithBytes: TINY_PNG.as_ptr().cast::<c_void>(), length: TINY_PNG.len()];
                let allocated: Allocated<AnyObject> = msg_send![image_class, alloc];
                let image: Option<Retained<AnyObject>> = msg_send![allocated, initWithData: &*data];
                image.unwrap()
            };
            let png = png(&image).unwrap();
            assert_eq!((png.width, png.height), (3, 2));
            assert_eq!(&png.bytes[..8], b"\x89PNG\r\n\x1a\n");
            assert_eq!(&png.bytes[12..16], b"IHDR");
            assert_eq!(u32::from_be_bytes(png.bytes[16..20].try_into().unwrap()), 3);
            assert_eq!(u32::from_be_bytes(png.bytes[20..24].try_into().unwrap()), 2);
        }

        fn class(name: &std::ffi::CStr) -> &'static AnyClass {
            AnyClass::get(name).unwrap_or_else(|| panic!("{name:?} is not loaded"))
        }

        /// The WebKit messages of this module have the types of the running WebKit (WebKit is linked through wry).
        #[test]
        fn the_webkit_messages_match_the_runtime_types() {
            let web_view = class(c"WKWebView");
            type Handler = Block<dyn Fn(*mut AnyObject, *mut AnyObject)>;
            web_view
                .verify_sel::<(&AnyObject, &Handler), ()>(Sel::register(
                    c"takeSnapshotWithConfiguration:completionHandler:",
                ))
                .unwrap();
            let occlusion = sel!(_setWindowOcclusionDetectionEnabled:);
            if web_view.responds_to(occlusion) {
                web_view.verify_sel::<(Bool,), ()>(occlusion).unwrap();
            }
            class(c"WKSnapshotConfiguration").verify_sel::<(Bool,), ()>(sel!(setAfterScreenUpdates:)).unwrap();
            class(c"NSImage")
                .verify_sel::<(*mut NSRect, Option<&AnyObject>, Option<&AnyObject>), *mut CGImage>(sel!(
                    CGImageForProposedRect:context:hints:
                ))
                .unwrap();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_render_mode_needs_both_switches() {
        assert!(!render_mode_from(false, Some("1")), "not without the test mode");
        assert!(!render_mode_from(true, None));
        for off in ["", "0", "false", "off"] {
            assert!(!render_mode_from(true, Some(off)), "{off:?}");
        }
        for on in ["1", "true", "on", "yes"] {
            assert!(render_mode_from(true, Some(on)), "{on:?}");
        }
    }

    #[test]
    fn snapshot_names_are_plain_file_names() {
        for good in ["home", "settings.tab-1", "A_b.C-9", &"x".repeat(NAME_LIMIT)] {
            assert_eq!(check_name(good), Ok(()), "{good}");
        }
        for bad in ["", "../x", "a/b", "a\\b", "a b", "näme", "x:y", &"x".repeat(NAME_LIMIT + 1)] {
            assert!(check_name(bad).is_err(), "{bad}");
        }
        assert_eq!(snapshot_file(Path::new("/reports"), "home"), PathBuf::from("/reports/home.png"));
    }

    #[test]
    fn a_snapshot_file_is_written_whole() {
        let dir = tempfile::tempdir().unwrap();
        let file = snapshot_file(dir.path(), "screen.1");
        std::fs::write(&file, b"old").unwrap();
        write_file(&file, b"\x89PNG new").unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"\x89PNG new");
        let names: Vec<_> = std::fs::read_dir(dir.path()).unwrap().map(|entry| entry.unwrap().file_name()).collect();
        assert_eq!(names, ["screen.1.png"], "no part file is left");
        let missing = dir.path().join("missing").join("x.png");
        assert!(write_file(&missing, b"x").unwrap_err().contains("could not be written"));
    }
}
