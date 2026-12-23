use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::result::Result;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use base64::Engine;
use serde_json::{Value, json};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::*;
use windows::Win32::Foundation::{CloseHandle, E_POINTER, HWND, RECT};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, HWND_MESSAGE, MSG, MWMO_INPUTAVAILABLE,
    MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW, QS_ALLINPUT, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE,
};
use windows::core::{BOOL, HSTRING, Interface, PCWSTR, w};

/// No occlusion check and no background slowing (the page has no screen), and no sound.
const BROWSER_ARGUMENTS: &str = "--mute-audio --disable-background-timer-throttling --disable-renderer-backgrounding \
    --disable-backgrounding-occluded-windows --disable-features=CalculateNativeWinOcclusion,msWebOOUI,msPdfOOUI";
/// The largest device pixel ratio of the picture.
const MAX_SCALE: f64 = 2.0;

pub struct Request {
    /// The page, at most 2 MB (`NavigateToString`).
    pub document: String,
    /// The width of the page in CSS pixels.
    pub width: u32,
    /// The height that the page is laid out in first, and the limits of the height of the picture.
    pub initial_height: u32,
    pub min_height: u32,
    pub max_height: u32,
    /// The most device pixels of the picture.
    pub max_pixels: u32,
    /// The time for all of it.
    pub timeout: Duration,
    /// The user data folder of the preview's own browser process. Nothing of a page stays in it.
    pub data_dir: std::path::PathBuf,
    /// Runs before the page's own scripts.
    pub start_script: &'static str,
    /// Function bodies (`return await …`) with a string result: the page height and a wait of two frames run in a world
    /// of their own, the console lines in the page's world.
    pub height_script: &'static str,
    pub frame_script: &'static str,
    pub console_script: &'static str,
}

pub struct Drawing {
    pub png: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// The result of `height_script`.
    pub content_height: String,
    /// The result of `console_script`; empty when it failed.
    pub console: String,
}

#[derive(Debug)]
pub enum Failure {
    /// No web view: the WebView2 runtime is missing or does not start.
    Open(String),
    Load(String),
    Draw(String),
    Capture(String),
    Timeout,
}

/// Draws the page. It blocks until the picture is there or the time is over, on a thread of its own.
pub fn capture(request: Request) -> Result<Drawing, Failure> {
    std::thread::Builder::new()
        .name("page-preview".into())
        .spawn(move || run(&request))
        .map_err(|error| Failure::Open(error.to_string()))?
        .join()
        .unwrap_or_else(|_| Err(Failure::Open("The page preview thread stopped.".into())))
}

/// COM of this thread, until dropped.
struct Apartment;

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: pairs with the successful `CoInitializeEx` of this thread.
        unsafe { CoUninitialize() }
    }
}

/// The message-only window, the web view and its browser process; closed when dropped.
struct Page {
    window: HWND,
    controller: Option<ICoreWebView2Controller>,
    /// The browser process to end when the preview did not finish: a page in an endless loop must not stay.
    browser: u32,
    finished: bool,
}

impl Drop for Page {
    fn drop(&mut self) {
        // SAFETY: on the thread that made the controller and the window. The process id is that of this preview's own
        // browser process (its own user data folder).
        unsafe {
            if let Some(controller) = self.controller.take() {
                let _ = controller.Close();
            }
            let _ = DestroyWindow(self.window);
            if !self.finished
                && self.browser != 0
                && let Ok(process) = OpenProcess(PROCESS_TERMINATE, false, self.browser)
            {
                let _ = TerminateProcess(process, 1);
                let _ = CloseHandle(process);
            }
        }
    }
}

/// The deadline of the preview, and whether a process of the page stopped.
#[derive(Clone)]
struct Wait {
    end: Instant,
    broken: Rc<Cell<bool>>,
}

impl Wait {
    /// Runs the thread's messages (WebView2 answers through them) until `receive` has a value.
    fn get<T>(&self, receive: &mpsc::Receiver<T>) -> Result<T, Failure> {
        loop {
            // SAFETY: the message loop of this thread.
            unsafe {
                let mut message = MSG::default();
                while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                    if Instant::now() >= self.end {
                        break;
                    }
                }
            }
            match receive.try_recv() {
                Ok(value) => return Ok(value),
                Err(mpsc::TryRecvError::Disconnected) => {
                    return Err(Failure::Draw("WebView2 gave no answer.".into()));
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
            if self.broken.get() {
                return Err(Failure::Draw("The page's process stopped.".into()));
            }
            let left = self.end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Failure::Timeout);
            }
            let milliseconds = u32::try_from(left.as_millis()).unwrap_or(u32::MAX).clamp(1, 50);
            // SAFETY: waits for a message of this thread, at most `milliseconds`.
            unsafe { MsgWaitForMultipleObjectsEx(None, milliseconds, QS_ALLINPUT, MWMO_INPUTAVAILABLE) };
        }
    }

    /// One DevTools protocol call and its JSON answer.
    fn protocol(&self, view: &ICoreWebView2, method: &str, parameters: &Value) -> Result<Value, Failure> {
        let (send, receive) = mpsc::channel();
        let handler = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |result, json| {
            let _ = send.send(result.map(|()| json).map_err(|error| error.to_string()));
            Ok(())
        }));
        let failed = |error: String| Failure::Draw(format!("{method}: {error}"));
        // SAFETY: on the web view's thread; the strings live for the call.
        unsafe {
            view.CallDevToolsProtocolMethod(&HSTRING::from(method), &HSTRING::from(parameters.to_string()), &handler)
        }
        .map_err(|error| failed(error.to_string()))?;
        let json = self.get(&receive)?.map_err(failed)?;
        serde_json::from_str(&json).map_err(|error| failed(error.to_string()))
    }

    /// Runs `body` as an async function, in `context` or in the page's world, and gives its string.
    fn script(&self, view: &ICoreWebView2, body: &str, context: Option<i64>) -> Result<String, Failure> {
        let mut parameters = json!({
            "expression": format!("(async()=>{{{body}}})()"),
            "awaitPromise": true,
            "returnByValue": true,
        });
        if let Some(context) = context {
            parameters["contextId"] = context.into();
        }
        let answer = self.protocol(view, "Runtime.evaluate", &parameters)?;
        match answer["result"]["value"].as_str() {
            Some(text) if answer.get("exceptionDetails").is_none() => Ok(text.to_string()),
            _ => Err(Failure::Draw("The script gave no text.".into())),
        }
    }
}

fn run(request: &Request) -> Result<Drawing, Failure> {
    // SAFETY: the first COM call of this new thread.
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.ok().map_err(open_error)?;
    let _apartment = Apartment;
    let wait = Wait { end: Instant::now() + request.timeout, broken: Rc::new(Cell::new(false)) };
    // SAFETY: a window of the system class STATIC under HWND_MESSAGE: it is never shown.
    let window = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("STATIC"),
            PCWSTR::null(),
            WINDOW_STYLE::default(),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            None,
            None,
        )
    }
    .map_err(open_error)?;
    let mut page = Page { window, controller: None, browser: 0, finished: false };
    // The browser process of the preview before this one can still be closing: then try once more.
    let controller = match open(&wait, window, &request.data_dir) {
        Err(Failure::Open(_)) => {
            std::thread::sleep(Duration::from_millis(500));
            open(&wait, window, &request.data_dir)?
        }
        opened => opened?,
    };
    page.controller = Some(controller.clone());
    let drawing = draw(&wait, request, &controller, &mut page.browser)?;
    page.finished = true;
    Ok(drawing)
}

fn open_error(error: impl std::fmt::Display) -> Failure {
    Failure::Open(error.to_string())
}

fn open(wait: &Wait, window: HWND, data_dir: &Path) -> Result<ICoreWebView2Controller, Failure> {
    let options = CoreWebView2EnvironmentOptions::default();
    // SAFETY: the options are not shared yet.
    unsafe { options.set_additional_browser_arguments(BROWSER_ARGUMENTS.to_string()) };
    let options: ICoreWebView2EnvironmentOptions = options.into();
    let (send, receive) = mpsc::channel();
    let handler = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |result, environment| {
        let _ = send.send(result.and_then(|()| environment.ok_or_else(|| E_POINTER.into())));
        Ok(())
    }));
    // SAFETY: the documented creation call; the strings and the options live for it.
    unsafe {
        CreateCoreWebView2EnvironmentWithOptions(
            PCWSTR::null(),
            &HSTRING::from(data_dir.as_os_str()),
            &options,
            &handler,
        )
    }
    .map_err(open_error)?;
    let environment = wait.get(&receive)?.map_err(open_error)?;
    let environment: ICoreWebView2Environment10 = environment.cast().map_err(open_error)?;
    let (send, receive) = mpsc::channel();
    let handler = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(move |result, controller| {
        let _ = send.send(result.and_then(|()| controller.ok_or_else(|| E_POINTER.into())));
        Ok(())
    }));
    // SAFETY: the environment and the window belong to this thread.
    unsafe {
        let private = environment.CreateCoreWebView2ControllerOptions().map_err(open_error)?;
        private.SetIsInPrivateModeEnabled(true).map_err(open_error)?;
        environment.CreateCoreWebView2ControllerWithOptions(window, &private, &handler).map_err(open_error)?;
    }
    wait.get(&receive)?.map_err(open_error)
}

/// Turns off what a page must not reach.
///
/// # Safety
///
/// On the web view's thread.
unsafe fn restrict(view: &ICoreWebView2, wait: &Wait) -> windows::core::Result<()> {
    unsafe {
        let settings = view.Settings()?;
        settings.SetIsWebMessageEnabled(false)?;
        settings.SetAreHostObjectsAllowed(false)?;
        settings.SetAreDefaultScriptDialogsEnabled(false)?;
        settings.SetAreDevToolsEnabled(false)?;
        settings.SetAreDefaultContextMenusEnabled(false)?;
        view.cast::<ICoreWebView2_8>()?.SetIsMuted(true)?;
        let mut token = 0;
        view.add_NewWindowRequested(
            &NewWindowRequestedEventHandler::create(Box::new(|_, args| {
                args.map_or(Ok(()), |args| args.SetHandled(true))
            })),
            &mut token,
        )?;
        view.add_PermissionRequested(
            &PermissionRequestedEventHandler::create(Box::new(|_, args| {
                args.map_or(Ok(()), |args| args.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY))
            })),
            &mut token,
        )?;
        view.cast::<ICoreWebView2_4>()?.add_DownloadStarting(
            &DownloadStartingEventHandler::create(Box::new(|_, args| {
                args.map_or(Ok(()), |args| {
                    args.SetCancel(true)?;
                    args.SetHandled(true)
                })
            })),
            &mut token,
        )?;
        view.cast::<ICoreWebView2_5>()?.add_ClientCertificateRequested(
            &ClientCertificateRequestedEventHandler::create(Box::new(|_, args| {
                args.map_or(Ok(()), |args| {
                    args.SetCancel(true)?;
                    args.SetHandled(true)
                })
            })),
            &mut token,
        )?;
        view.cast::<ICoreWebView2_10>()?.add_BasicAuthenticationRequested(
            &BasicAuthenticationRequestedEventHandler::create(Box::new(|_, args| {
                args.map_or(Ok(()), |args| args.SetCancel(true))
            })),
            &mut token,
        )?;
        view.cast::<ICoreWebView2_18>()?.add_LaunchingExternalUriScheme(
            &LaunchingExternalUriSchemeEventHandler::create(Box::new(|_, args| {
                args.map_or(Ok(()), |args| args.SetCancel(true))
            })),
            &mut token,
        )?;
        let broken = wait.broken.clone();
        view.add_ProcessFailed(
            &ProcessFailedEventHandler::create(Box::new(move |_, args| {
                let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
                if let Some(args) = args {
                    args.ProcessFailedKind(&mut kind)?;
                }
                if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED
                    || kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED
                {
                    broken.set(true);
                }
                Ok(())
            })),
            &mut token,
        )?;
    }
    Ok(())
}

fn draw(
    wait: &Wait,
    request: &Request,
    controller: &ICoreWebView2Controller,
    browser: &mut u32,
) -> Result<Drawing, Failure> {
    let bounds = |height: u32| RECT {
        left: 0,
        top: 0,
        right: i32::try_from(request.width).unwrap_or(i32::MAX),
        bottom: i32::try_from(height).unwrap_or(i32::MAX),
    };
    let metrics = |height: u32, scale: f64| json!({ "width": request.width, "height": height, "deviceScaleFactor": scale, "mobile": false });
    // SAFETY: the live controller of this thread.
    let view = unsafe {
        if let Ok(controller) = controller.cast::<ICoreWebView2Controller3>() {
            controller.SetShouldDetectMonitorScaleChanges(false).map_err(open_error)?;
            controller.SetRasterizationScale(1.0).map_err(open_error)?;
        }
        controller.SetBounds(bounds(request.initial_height)).map_err(open_error)?;
        controller.SetIsVisible(true).map_err(open_error)?;
        let view = controller.CoreWebView2().map_err(open_error)?;
        view.BrowserProcessId(browser).map_err(open_error)?;
        restrict(&view, wait).map_err(open_error)?;
        view
    };
    wait.protocol(&view, "Emulation.setDeviceMetricsOverride", &metrics(request.initial_height, 1.0))?;
    // A scroll bar must not be in the picture or take width from the page.
    wait.protocol(&view, "Emulation.setScrollbarsHidden", &json!({ "hidden": true }))?;

    let (send, receive) = mpsc::channel();
    let handler = AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(move |result, _| {
        let _ = send.send(result);
        Ok(())
    }));
    // SAFETY: the script string lives for the call.
    unsafe { view.AddScriptToExecuteOnDocumentCreated(&HSTRING::from(request.start_script), &handler) }
        .map_err(open_error)?;
    wait.get(&receive)?.map_err(open_error)?;

    // Only the first navigation (the page itself) runs: the page cannot go to another address.
    let first = Rc::new(RefCell::new(None::<u64>));
    let (send, receive) = mpsc::channel();
    let load_error = |error: windows::core::Error| Failure::Load(error.to_string());
    // SAFETY: event handlers and the navigation on the web view's thread.
    unsafe {
        let mut token = 0;
        let started = first.clone();
        view.add_NavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                let mut id = 0;
                args.NavigationId(&mut id)?;
                let mut started = started.borrow_mut();
                match *started {
                    None => *started = Some(id),
                    Some(first) if first == id => {}
                    Some(_) => args.SetCancel(true)?,
                }
                Ok(())
            })),
            &mut token,
        )
        .map_err(load_error)?;
        let started = first.clone();
        view.add_NavigationCompleted(
            &NavigationCompletedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                let mut id = 0;
                args.NavigationId(&mut id)?;
                if *started.borrow() == Some(id) {
                    let mut success = BOOL::default();
                    args.IsSuccess(&mut success)?;
                    let _ = send.send(success.as_bool());
                }
                Ok(())
            })),
            &mut token,
        )
        .map_err(load_error)?;
        view.NavigateToString(&HSTRING::from(request.document.as_str())).map_err(load_error)?;
    }
    if !wait.get(&receive)? {
        return Err(Failure::Load("The navigation failed.".into()));
    }

    let tree = wait.protocol(&view, "Page.getFrameTree", &json!({}))?;
    let world = wait.protocol(
        &view,
        "Page.createIsolatedWorld",
        &json!({ "frameId": tree["frameTree"]["frame"]["id"], "worldName": "preview" }),
    )?;
    let world = world["executionContextId"].as_i64().ok_or_else(|| Failure::Draw("No script world.".into()))?;
    let content_height = wait.script(&view, request.height_script, Some(world))?;
    let height = match content_height.trim().parse::<f64>() {
        Ok(height) if height.is_finite() => height.ceil(),
        _ => 0.0,
    };
    // A float to integer cast saturates.
    let height = (height as u32).clamp(request.min_height, request.max_height);
    // As sharp as the Mac's screen, inside the pixel limit (a little under it, so that rounding stays inside).
    let area = f64::from(request.width) * f64::from(height);
    let scale = ((f64::from(request.max_pixels) / area).sqrt() * 0.998).min(MAX_SCALE);
    // SAFETY: the live controller of this thread.
    unsafe { controller.SetBounds(bounds(height)) }.map_err(|error| Failure::Draw(error.to_string()))?;
    wait.protocol(&view, "Emulation.setDeviceMetricsOverride", &metrics(height, scale))?;
    wait.script(&view, request.frame_script, Some(world))?;

    let capture_error = |error: String| Failure::Capture(error);
    let picture = match wait.protocol(&view, "Page.captureScreenshot", &json!({ "format": "png" })) {
        Err(Failure::Draw(error)) => return Err(capture_error(error)),
        picture => picture?,
    };
    let png = picture["data"]
        .as_str()
        .and_then(|data| base64::engine::general_purpose::STANDARD.decode(data).ok())
        .ok_or_else(|| capture_error("The picture has no data.".into()))?;
    // The size is in the PNG's first block (IHDR).
    let size = |at: usize| png.get(at..at + 4).and_then(|bytes| bytes.try_into().ok()).map_or(0, u32::from_be_bytes);
    let (width, height) = (size(16), size(20));
    let console = wait.script(&view, request.console_script, None).unwrap_or_default();
    Ok(Drawing { png, width, height, content_height, console })
}
