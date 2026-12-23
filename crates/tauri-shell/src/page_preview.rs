//! The page preview of the agents' `html_preview` (Electron's `ChatVisualPreviewer` of
//! `src/main/chat-visual-preview.ts`), on macOS and Windows. The shell gives it to the agent host through
//! `ShellEffects::page_preview` ([`shared`]); Linux and the test mode have none, and the tool answers "This
//! CodeBot cannot draw a page."
//!
//! One page at a time, 20 s at most, as in Electron, in a web view that nobody sees. The order is Electron's: load the
//! page, wait two animation frames and 250 ms, read the page height, make the view that high (80 to 2000), wait two
//! frames, take the picture (at most 4194304 pixels), close the view.
//!
//! - macOS: a WKWebView of its own in a borderless window (alpha 0, no mouse, behind the other windows, out of screen
//!   sharing), so WebKit draws and runs animation frames.
//! - Windows: a WebView2 of its own in a message-only window (`codebot-page-preview-windows`).
//!
//! Trust boundary: the web view is not a Tauri web view. It has no Tauri script, no message handler and no bridge,
//! its own data store that is not kept, and no new windows or dialogs. A small script at the page's start keeps the
//! console lines and refuses the camera, the microphone, screen sharing and the location.
//! Known difference: on macOS the page can go to another address (Electron and Windows stop navigation); the snapshot
//! then shows that page, and nothing else changes.
use std::sync::Arc;
#[cfg(not(windows))]
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use codebot_app_services::native_tools::{PagePreview, PagePreviewImage};
use tauri::AppHandle;
#[cfg(not(windows))]
use tokio::sync::oneshot;

const PREVIEW_TIMEOUT: Duration = Duration::from_secs(20);
const TOO_SLOW: &str = "The page did not finish drawing in 20 seconds.";
const INITIAL_HEIGHT: f64 = 600.0;
const MIN_HEIGHT: f64 = 80.0;
const MAX_HEIGHT: f64 = 2000.0;
const MAX_CAPTURE_PIXELS: f64 = 4_194_304.0;
const CONSOLE_LINE_LIMIT: usize = 40;
const CONSOLE_LINE_LENGTH: usize = 500;
#[cfg(not(windows))]
const LOAD_POLL: Duration = Duration::from_millis(50);

/// Runs at the start of the page, in the page's world: keeps the console lines and refuses the devices.
const START_SCRIPT: &str = r#"(()=>{const lines=[];Object.defineProperty(window,"__codebotPreviewConsole",{value:lines});
const text=(value)=>{try{return typeof value==="string"?value:value instanceof Error?String(value):JSON.stringify(value);}catch{return String(value);}};
const keep=(level,values)=>{if(lines.length<200)lines.push([level,values.map(text).join(" ")]);};
for(const [name,level] of [["log","log"],["info","log"],["debug","log"],["warn","warn"],["error","error"]]){const original=console[name];console[name]=function(...values){keep(level,values);return original.apply(this,values);};}
addEventListener("error",(event)=>keep("error",["Uncaught "+(event.error?String(event.error):event.message)]));
addEventListener("unhandledrejection",(event)=>keep("error",["Uncaught (in promise) "+text(event.reason)]));
const refuse=()=>Promise.reject(new DOMException("Permission denied.","NotAllowedError"));
try{if(navigator.mediaDevices){navigator.mediaDevices.getUserMedia=refuse;navigator.mediaDevices.getDisplayMedia=refuse;}}catch{}
try{if(navigator.geolocation){const denied=(_s,fail)=>{if(fail)fail({code:1,message:"Permission denied."});return 0;};navigator.geolocation.getCurrentPosition=denied;navigator.geolocation.watchPosition=denied;}}catch{}
})();"#;
const SETTLED_HEIGHT_SCRIPT: &str = "return await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => setTimeout(() => resolve(String(Math.ceil(document.documentElement.getBoundingClientRect().height))), 250))));";
const NEXT_FRAME_SCRIPT: &str =
    "return await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve(\"true\"))));";
const CONSOLE_SCRIPT: &str = "const lines = window.__codebotPreviewConsole; return JSON.stringify(Array.isArray(lines) ? lines.slice(0, 40) : []);";

/// The page preview of this app; `None` on Linux and in the shell's test mode.
pub fn shared(app: &AppHandle) -> Option<Arc<dyn PagePreview>> {
    if !cfg!(any(target_os = "macos", windows)) || crate::shell::test_mode() {
        return None;
    }
    Some(Arc::new(Previewer { app: app.clone() }))
}

struct Previewer {
    app: AppHandle,
}

/// Runs `work` on the main thread and gives its result. A panic or an Objective-C exception in `work` is an error,
/// not the end of the app.
#[cfg(not(windows))]
async fn on_main<T: Send + 'static>(app: &AppHandle, work: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    let (send, receive) = oneshot::channel();
    app.run_on_main_thread(move || {
        let _ = send.send(crate::native_guard::guarded("The page preview", || Ok(work())));
    })
    .map_err(|error| error.to_string())?;
    receive.await.map_err(|_| "The main thread did not answer.".to_string())?
}

/// Closes the page's window when the preview ends, also when it is cancelled or too slow.
#[cfg(not(windows))]
struct Close {
    app: AppHandle,
    id: u64,
}

#[cfg(not(windows))]
impl Drop for Close {
    fn drop(&mut self) {
        let id = self.id;
        let _ = self.app.run_on_main_thread(move || {
            let _ = crate::native_guard::guarded("Closing the page preview", || {
                mac::close(id);
                Ok(())
            });
        });
    }
}

/// `settledHeight(value)`.
fn settled_height(value: &str) -> f64 {
    match value.trim().parse::<f64>() {
        Ok(height) if height.is_finite() && height > 0.0 => height.ceil(),
        _ => MIN_HEIGHT,
    }
}

/// The console lines: `[level] text`, redacted, at most 500 characters of text.
fn console_lines(json: &str) -> Vec<String> {
    let lines: Vec<(String, String)> = serde_json::from_str(json).unwrap_or_default();
    lines
        .into_iter()
        .take(CONSOLE_LINE_LIMIT)
        .map(|(level, text)| {
            let level = if level == "warn" || level == "error" { level } else { "log".to_string() };
            let text: String = codebot_runtime::redaction::redact_text(&text).chars().take(CONSOLE_LINE_LENGTH).collect();
            format!("[{level}] {text}")
        })
        .collect()
}

/// The answer of the tool from the picture, the page height and the console lines.
fn image(png: &[u8], content_height: f64, console: Vec<String>) -> PagePreviewImage {
    use base64::Engine;
    PagePreviewImage {
        image_url: format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(png)),
        content_height: content_height.min(f64::from(u32::MAX)) as u32,
        console,
    }
}

#[cfg(not(windows))]
impl Previewer {
    async fn script(&self, id: u64, body: &'static str, page_world: bool) -> Result<String, String> {
        let (send, receive) = oneshot::channel();
        on_main(&self.app, move || mac::script(id, body, page_world, send)).await?;
        receive.await.map_err(|_| "The script ended without an answer.".to_string())?
    }

    async fn draw(&self, id: u64, document: String, width: f64) -> Result<PagePreviewImage, String> {
        let opened = on_main(&self.app, move || mac::open(id, width, INITIAL_HEIGHT, &document, START_SCRIPT)).await;
        if !matches!(opened, Ok(Ok(()))) {
            if let Ok(Err(error)) | Err(error) = opened {
                tracing::warn!(error = %error, "The page preview window did not open.");
            }
            return Err("CodeBot could not open a window to draw the page.".into());
        }
        loop {
            tokio::time::sleep(LOAD_POLL).await;
            match on_main(&self.app, move || mac::loading(id)).await {
                Ok(Some(false)) => break,
                Ok(Some(true)) => {}
                Ok(None) | Err(_) => return Err("The page did not load.".into()),
            }
        }
        let drawing = |error: String| {
            tracing::warn!(error = %error, "The page preview did not finish drawing.");
            "The page did not finish drawing.".to_string()
        };
        let content_height = settled_height(&self.script(id, SETTLED_HEIGHT_SCRIPT, false).await.map_err(drawing)?);
        let height = content_height.clamp(MIN_HEIGHT, MAX_HEIGHT);
        on_main(&self.app, move || mac::resize(id, width, height)).await.map_err(drawing)?;
        self.script(id, NEXT_FRAME_SCRIPT, false).await.map_err(drawing)?;
        let (send, receive) = oneshot::channel();
        on_main(&self.app, move || mac::snapshot(id, width, height, MAX_CAPTURE_PIXELS, send))
            .await
            .map_err(|_| "CodeBot could not capture the page.".to_string())?;
        let png = match receive.await {
            Ok(Ok(png)) => png,
            Ok(Err(error)) => {
                tracing::warn!(error = %error, "The page preview snapshot failed.");
                return Err("CodeBot could not capture the page.".into());
            }
            Err(_) => return Err("CodeBot could not capture the page.".into()),
        };
        if png.width == 0 || png.height == 0 || png.bytes.is_empty() {
            return Err("The page drew nothing.".into());
        }
        let console = match self.script(id, CONSOLE_SCRIPT, true).await {
            Ok(json) => console_lines(&json),
            Err(_) => Vec::new(),
        };
        Ok(image(&png.bytes, content_height, console))
    }
}

#[cfg(not(windows))]
#[async_trait]
impl PagePreview for Previewer {
    async fn capture(&self, document: &str, width: u32) -> Result<PagePreviewImage, String> {
        static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let _one = LOCK.lock().await;
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let _close = Close { app: self.app.clone(), id };
        match tokio::time::timeout(PREVIEW_TIMEOUT, self.draw(id, document.to_string(), f64::from(width))).await {
            Ok(result) => result,
            Err(_) => Err(TOO_SLOW.into()),
        }
    }
}

#[cfg(windows)]
#[async_trait]
impl PagePreview for Previewer {
    async fn capture(&self, document: &str, width: u32) -> Result<PagePreviewImage, String> {
        use codebot_page_preview_windows::{Failure, Request};
        use tauri::Manager;
        static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let one = LOCK.lock().await;
        let data_dir = self
            .app
            .path()
            .app_local_data_dir()
            .map_err(|error| format!("CodeBot could not open a window to draw the page. {error}"))?
            .join("page-preview");
        let request = Request {
            document: document.to_string(),
            width,
            initial_height: INITIAL_HEIGHT as u32,
            min_height: MIN_HEIGHT as u32,
            max_height: MAX_HEIGHT as u32,
            max_pixels: MAX_CAPTURE_PIXELS as u32,
            timeout: PREVIEW_TIMEOUT,
            data_dir,
            start_script: START_SCRIPT,
            height_script: SETTLED_HEIGHT_SCRIPT,
            frame_script: NEXT_FRAME_SCRIPT,
            console_script: CONSOLE_SCRIPT,
        };
        // The lock goes with the drawing: a cancelled call must not let the next one start while this one runs.
        let drawn = tauri::async_runtime::spawn_blocking(move || {
            let drawn = codebot_page_preview_windows::capture(request);
            drop(one);
            drawn
        })
        .await
        .map_err(|_| "CodeBot could not capture the page.".to_string())?;
        match drawn {
            Ok(drawing) if drawing.width == 0 || drawing.height == 0 => Err("The page drew nothing.".into()),
            Ok(drawing) => {
                let console = console_lines(&drawing.console);
                Ok(image(&drawing.png, settled_height(&drawing.content_height), console))
            }
            Err(failure) => {
                tracing::warn!(failure = ?failure, "The page preview failed.");
                Err(match failure {
                    Failure::Open(_) => "CodeBot could not open a window to draw the page.",
                    Failure::Load(_) => "The page did not load.",
                    Failure::Draw(_) => "The page did not finish drawing.",
                    Failure::Capture(_) => "CodeBot could not capture the page.",
                    Failure::Timeout => TOO_SLOW,
                }
                .into())
            }
        }
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod mac {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::sync::{Mutex, PoisonError};

    use block2::RcBlock;
    use objc2::msg_send;
    use objc2::rc::{Allocated, Retained};
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2_foundation::{NSNumber, NSPoint, NSRect, NSSize, NSString};
    use tokio::sync::oneshot;

    use crate::test_render::Png;

    /// `NSWindowStyleMaskBorderless`, `NSBackingStoreBuffered`, `NSWindowSharingNone`, `WKUserScriptInjectionTimeAtDocumentStart`.
    const BORDERLESS: usize = 0;
    const BUFFERED: usize = 2;
    const SHARING_NONE: usize = 0;
    const AT_DOCUMENT_START: isize = 0;

    /// The open pages, only on the main thread.
    struct Page {
        window: Retained<AnyObject>,
        view: Retained<AnyObject>,
    }

    thread_local! {
        static PAGES: RefCell<HashMap<u64, Page>> = RefCell::new(HashMap::new());
    }

    fn class(name: &std::ffi::CStr) -> Result<&'static AnyClass, String> {
        AnyClass::get(name).ok_or_else(|| format!("The class {} is missing.", name.to_string_lossy()))
    }

    fn view(id: u64) -> Option<Retained<AnyObject>> {
        PAGES.with(|pages| pages.borrow().get(&id).map(|page| page.view.clone()))
    }

    /// Makes the hidden window with its web view and starts to load `document`. On the main thread.
    pub fn open(id: u64, width: f64, height: f64, document: &str, start_script: &str) -> Result<(), String> {
        let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(width, height));
        // SAFETY: WebKit and AppKit on the main thread, with the documented selectors and argument types:
        // `+[WKWebViewConfiguration new]`, `+[WKWebsiteDataStore nonPersistentDataStore]`,
        // `-[WKWebViewConfiguration setWebsiteDataStore:]`, `-userContentController`,
        // `-[WKUserScript initWithSource:injectionTime:forMainFrameOnly:]`, `-[WKUserContentController addUserScript:]`,
        // `-[WKWebView initWithFrame:configuration:]`, `-[NSWindow initWithContentRect:styleMask:backing:defer:]` and
        // its setters, `-[WKWebView loadHTMLString:baseURL:]` with a nil base.
        unsafe {
            let configuration: Option<Retained<AnyObject>> = msg_send![class(c"WKWebViewConfiguration")?, new];
            let configuration = configuration.ok_or("The web view configuration could not be made.")?;
            let store: Option<Retained<AnyObject>> = msg_send![class(c"WKWebsiteDataStore")?, nonPersistentDataStore];
            let store = store.ok_or("The data store could not be made.")?;
            let _: () = msg_send![&*configuration, setWebsiteDataStore: &*store];
            let source = NSString::from_str(start_script);
            let allocated: Allocated<AnyObject> = msg_send![class(c"WKUserScript")?, alloc];
            let script: Option<Retained<AnyObject>> =
                msg_send![allocated, initWithSource: &*source, injectionTime: AT_DOCUMENT_START, forMainFrameOnly: true];
            let script = script.ok_or("The start script could not be made.")?;
            let controller: Option<Retained<AnyObject>> = msg_send![&*configuration, userContentController];
            let controller = controller.ok_or("The web view has no content controller.")?;
            let _: () = msg_send![&*controller, addUserScript: &*script];
            let allocated: Allocated<AnyObject> = msg_send![class(c"WKWebView")?, alloc];
            let view: Option<Retained<AnyObject>> = msg_send![allocated, initWithFrame: frame, configuration: &*configuration];
            let view = view.ok_or("The web view could not be made.")?;
            if view.class().responds_to(objc2::sel!(_setWindowOcclusionDetectionEnabled:)) {
                let _: () = msg_send![&*view, _setWindowOcclusionDetectionEnabled: false];
            }
            let allocated: Allocated<AnyObject> = msg_send![class(c"NSWindow")?, alloc];
            let window: Option<Retained<AnyObject>> = msg_send![
                allocated,
                initWithContentRect: frame,
                styleMask: BORDERLESS,
                backing: BUFFERED,
                defer: false
            ];
            let window = window.ok_or("The window could not be made.")?;
            let _: () = msg_send![&*window, setReleasedWhenClosed: false];
            let _: () = msg_send![&*window, setAlphaValue: 0.0_f64];
            let _: () = msg_send![&*window, setIgnoresMouseEvents: true];
            let _: () = msg_send![&*window, setExcludedFromWindowsMenu: true];
            let _: () = msg_send![&*window, setSharingType: SHARING_NONE];
            let _: () = msg_send![&*window, setContentView: &*view];
            let _: () = msg_send![&*window, orderBack: None::<&AnyObject>];
            let html = NSString::from_str(document);
            let _: Option<Retained<AnyObject>> = msg_send![&*view, loadHTMLString: &*html, baseURL: None::<&AnyObject>];
            PAGES.with(|pages| pages.borrow_mut().insert(id, Page { window, view }));
        }
        Ok(())
    }

    /// Whether the page still loads; `None` when it is gone.
    pub fn loading(id: u64) -> Option<bool> {
        let view = view(id)?;
        // SAFETY: `-[WKWebView isLoading]` (BOOL) on the main thread.
        Some(unsafe { msg_send![&*view, isLoading] })
    }

    /// Makes the window `width` by `height` points.
    pub fn resize(id: u64, width: f64, height: f64) {
        PAGES.with(|pages| {
            if let Some(page) = pages.borrow().get(&id) {
                // SAFETY: `-[NSWindow setContentSize:]` on the main thread; the content view follows.
                unsafe {
                    let _: () = msg_send![&*page.window, setContentSize: NSSize::new(width, height)];
                }
            }
        });
    }

    /// Runs `body` as an async function (`callAsyncJavaScript`), in the page's world or in WebKit's client world, and
    /// sends its string result.
    pub fn script(id: u64, body: &'static str, page_world: bool, done: oneshot::Sender<Result<String, String>>) {
        let done = Mutex::new(Some(done));
        let finish = move |result: Result<String, String>| {
            if let Some(done) = done.lock().unwrap_or_else(PoisonError::into_inner).take() {
                let _ = done.send(result);
            }
        };
        let Some(view) = view(id) else { return finish(Err("The page is gone.".into())) };
        let world_class = match class(c"WKContentWorld") {
            Ok(world) => world,
            Err(error) => return finish(Err(error)),
        };
        let finish = std::rc::Rc::new(finish);
        let answer = std::rc::Rc::clone(&finish);
        let handler = RcBlock::new(move |result: *mut AnyObject, error: *mut AnyObject| {
            // A panic must not go back into WebKit: it is the script's error.
            let read = crate::native_guard::guarded("The page script answer", || {
                // SAFETY: WebKit gives the result object (here an NSString) or nil, and an NSError or nil.
                let text = unsafe { result.as_ref() }.and_then(|result| result.downcast_ref::<NSString>().map(NSString::to_string));
                Ok(match (text, unsafe { error.as_ref() }) {
                    (Some(text), None) => Ok(text),
                    (_, Some(error)) => {
                        // SAFETY: `-[NSError localizedDescription]`.
                        let described: Option<Retained<NSString>> = unsafe { msg_send![error, localizedDescription] };
                        Err(described.map_or_else(|| "The script failed.".to_string(), |text| text.to_string()))
                    }
                    (None, None) => Err("The script gave no text.".into()),
                })
            });
            answer(read.and_then(|result| result));
        });
        let source = NSString::from_str(body);
        // SAFETY: `+[WKContentWorld pageWorld]`, `+defaultClientWorld`, and `-[WKWebView
        // callAsyncJavaScript:arguments:inFrame:inContentWorld:completionHandler:]` (macOS 11) on the main thread, with
        // nil arguments and the main frame; WebKit copies the block.
        unsafe {
            let world: Option<Retained<AnyObject>> =
                if page_world { msg_send![world_class, pageWorld] } else { msg_send![world_class, defaultClientWorld] };
            let Some(world) = world else { return finish(Err("The script world is missing.".into())) };
            let _: () = msg_send![
                &*view,
                callAsyncJavaScript: &*source,
                arguments: None::<&AnyObject>,
                inFrame: None::<&AnyObject>,
                inContentWorld: &*world,
                completionHandler: &*handler
            ];
        }
    }

    /// Takes a snapshot after the next screen update, at most `max_pixels` device pixels, and sends the PNG.
    pub fn snapshot(id: u64, width: f64, height: f64, max_pixels: f64, done: oneshot::Sender<Result<Png, String>>) {
        let done = Mutex::new(Some(done));
        let finish = move |result: Result<Png, String>| {
            if let Some(done) = done.lock().unwrap_or_else(PoisonError::into_inner).take() {
                let _ = done.send(result);
            }
        };
        let Some((window, view)) = PAGES.with(|pages| pages.borrow().get(&id).map(|page| (page.window.clone(), page.view.clone())))
        else {
            return finish(Err("The page is gone.".into()));
        };
        let configuration_class = match class(c"WKSnapshotConfiguration") {
            Ok(found) => found,
            Err(error) => return finish(Err(error)),
        };
        let finish = std::rc::Rc::new(finish);
        let answer = std::rc::Rc::clone(&finish);
        let handler = RcBlock::new(move |image: *mut AnyObject, error: *mut AnyObject| {
            // A panic or an exception must not go back into WebKit: it is a failed snapshot.
            let result = crate::native_guard::guarded("The page snapshot", || {
                // SAFETY: WebKit gives an NSImage, or nil and an NSError.
                match unsafe { image.as_ref() } {
                    Some(image) => crate::test_render::macos::png(image),
                    None if error.is_null() => Err("The snapshot has no image.".into()),
                    None => Err("The snapshot failed.".into()),
                }
            });
            answer(result);
        });
        // SAFETY: `-[NSWindow backingScaleFactor]`, `+[WKSnapshotConfiguration new]`, its `afterScreenUpdates` and
        // `snapshotWidth` (an NSNumber of points) setters, and `-[WKWebView takeSnapshotWithConfiguration:
        // completionHandler:]` on the main thread; WebKit copies the block.
        unsafe {
            let scale: f64 = msg_send![&*window, backingScaleFactor];
            let configuration: Option<Retained<AnyObject>> = msg_send![configuration_class, new];
            let Some(configuration) = configuration else {
                return finish(Err("The snapshot configuration could not be made.".into()));
            };
            let _: () = msg_send![&*configuration, setAfterScreenUpdates: true];
            let area = width * height * scale * scale;
            if area > max_pixels {
                let points = NSNumber::new_f64((width * (max_pixels / area).sqrt()).floor().max(1.0));
                let _: () = msg_send![&*configuration, setSnapshotWidth: &*points];
            }
            let _: () = msg_send![&*view, takeSnapshotWithConfiguration: &*configuration, completionHandler: &*handler];
        }
    }

    /// Stops the page and closes its window.
    pub fn close(id: u64) {
        let Some(page) = PAGES.with(|pages| pages.borrow_mut().remove(&id)) else { return };
        // SAFETY: `-[WKWebView stopLoading]`, `-[NSWindow orderOut:]` and `-close` on the main thread; the window is
        // not released when closed, so the `Retained` handles stay valid until they drop here.
        unsafe {
            let _: () = msg_send![&*page.view, stopLoading];
            let _: () = msg_send![&*page.window, orderOut: None::<&AnyObject>];
            let _: () = msg_send![&*page.window, close];
        }
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod mac {
    use crate::test_render::Png;
    use tokio::sync::oneshot;

    pub fn open(_id: u64, _width: f64, _height: f64, _document: &str, _start_script: &str) -> Result<(), String> {
        Err("No page preview on this system.".into())
    }

    pub fn loading(_id: u64) -> Option<bool> {
        None
    }

    pub fn resize(_id: u64, _width: f64, _height: f64) {}

    pub fn script(_id: u64, _body: &'static str, _page_world: bool, done: oneshot::Sender<Result<String, String>>) {
        let _ = done.send(Err("No page preview on this system.".into()));
    }

    pub fn snapshot(_id: u64, _width: f64, _height: f64, _max_pixels: f64, done: oneshot::Sender<Result<Png, String>>) {
        let _ = done.send(Err("No page preview on this system.".into()));
    }

    pub fn close(_id: u64) {}
}

#[cfg(test)]
mod tests {
    use super::{console_lines, settled_height};

    #[test]
    fn a_bad_height_is_the_smallest_one() {
        assert_eq!(settled_height("412.2"), 413.0);
        assert_eq!(settled_height("0"), 80.0);
        assert_eq!(settled_height("NaN"), 80.0);
    }

    #[test]
    fn console_lines_have_their_level() {
        assert_eq!(console_lines(r#"[["warn","a"],["debug","b"]]"#), vec!["[warn] a".to_string(), "[log] b".to_string()]);
    }
}
