//! Live pages in the Tauri app, owner AUTH-B: the native views of `codebot_cloud_sync::live` (Electron
//! `src/main/live-pages/live-page-view.ts`, `live-page-preview-renderer.ts` and `src/preload/live-page.ts`).
//!
//! - A page is a child web view of the main window (`live-page-<host>`), in its own ephemeral data store, white,
//!   hidden until the renderer places it. Its init script (`bridge.js`, made from the preload by `make-bridge.ts`)
//!   installs the app storage shim or the doc bridge and sends the page messages, clicked links and gestures through
//!   the Tauri IPC (`ipc_invoke` with the `codebot-live-page:*` channels), which [`guard`] answers.
//! - The `codebot-live` scheme serves the pages ([`ViewEvents::respond`]) and the previews
//!   ([`PreviewPage::respond`]), each only to its own web view. The app seed is the first script of the served page
//!   (Electron sends it with `sendSync` from the preload); a doc's seed is its kind.
//! - A preview is a hidden 1024x640 window (`live-page-preview-<host>`), captured after it settles (macOS).
//!
//! Off unless `CODEBOT_TAURI_LIVE_PAGES=1` ([`enabled`]); [`guard`] is always on: a live page may only send its own
//! bridge messages and every other call from it is refused.
//!
//! Known gaps (see `69bec9a41:docs/rust-migration/status/auth-b.md`): WKWebView has no per-request filter, so
//! `allows_request` (the public-network rule) is not applied to network requests; the focus of a page is not known; a
//! renderer crash is not reported; the main window's zoom is 1;
//! Windows serves custom schemes as `http://codebot-live.localhost`, so the per-page hosts do not work there yet;
//! previews are drawn on macOS only.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Duration;

use codebot_core::channels::live_pages::api::drawing::{Picture, PreviewPage};
use codebot_core::channels::live_pages::api::previews::doctype_length;
use codebot_core::channels::live_pages::api::view::{
    self as live, NativeView, NativeViews, Navigation, PageKind, Rect, SchemeAnswer, ViewEvents, WindowEvent,
    WindowFacts, WindowListener,
};
use serde_json::Value;
use tauri::http::Response;
use tauri::ipc::{Invoke, InvokeBody};
use tauri::webview::{DownloadEvent, NewWindowResponse, PageLoadEvent, PermissionResponse};
use tauri::{AppHandle, LogicalPosition, LogicalSize, Manager, Webview, WebviewBuilder, WebviewUrl, WebviewWindow, Wry};

#[cfg(target_os = "macos")]
mod macos;
mod page_dialogs;
pub mod page_windows;

/// The labels of the page and preview web views. [`guard`] refuses their calls.
pub const LABEL_PREFIX: &str = "live-page-";
const PREVIEW_LABEL_PREFIX: &str = "live-page-preview-";
/// `LIVE_PAGE_SCHEME`.
pub const SCHEME: &str = "codebot-live";
const MAIN_LABEL: &str = crate::shell::MAIN_LABEL;
const BRIDGE: &str = include_str!("bridge.js");
const KIND_MARK: &str = "__CODEBOT_LIVE_KIND__";
const DIALOGS_MARK: &str = "__CODEBOT_LIVE_DIALOGS__";
const MESSAGE_CHANNEL: &str = "codebot-live-page:message";
const LINK_CHANNEL: &str = "codebot-live-page:link";
const INPUT_CHANNEL: &str = "codebot-live-page:input";
/// `SETTLE_SCRIPT`: 500 ms and two frames after the load.
const SETTLE: Duration = Duration::from_millis(600);
/// How long a preview may take to load (the service stops the whole drawing after 8 s).
const PREVIEW_LOAD_LIMIT: Duration = Duration::from_secs(7);
const PREVIEW_WIDTH: f64 = 1024.0;
const PREVIEW_HEIGHT: f64 = 640.0;

/// `CODEBOT_TAURI_LIVE_PAGES=1` turns the page views and previews on (off by default while they are checked).
pub fn enabled() -> bool {
    matches!(std::env::var("CODEBOT_TAURI_LIVE_PAGES").ok().as_deref().map(str::trim), Some("1" | "true" | "on"))
}

pub fn has_open_pages() -> bool {
    !registry().pages.is_empty()
}

/// A page or preview web view: untrusted content.
pub fn is_live_page(label: &str) -> bool {
    label.starts_with(LABEL_PREFIX)
}

struct Page {
    label: String,
    kind: PageKind,
    events: Arc<dyn ViewEvents>,
}

#[derive(Default)]
struct Registry {
    pages: HashMap<String, Arc<Page>>,
    previews: HashMap<String, (String, Arc<PreviewPage>)>,
}

static REGISTRY: LazyLock<Mutex<Registry>> = LazyLock::new(Mutex::default);

fn registry() -> std::sync::MutexGuard<'static, Registry> {
    REGISTRY.lock().unwrap_or_else(PoisonError::into_inner)
}

fn host_of(address: &str) -> Option<String> {
    let url = url::Url::parse(address).ok()?;
    (url.scheme() == SCHEME).then(|| url.host_str().map(str::to_owned)).flatten()
}

/// Registers the `codebot-live` scheme on the app's builder (one `main.rs` line, CORE3).
pub fn register(builder: tauri::Builder<Wry>) -> tauri::Builder<Wry> {
    if !enabled() {
        return builder;
    }
    builder.register_asynchronous_uri_scheme_protocol(SCHEME, |context, request, responder| {
        let label = context.webview_label().to_owned();
        let method = request.method().as_str().to_owned();
        let address = request.uri().to_string();
        tauri::async_runtime::spawn(async move {
            responder.respond(response(answer(&label, &method, &address).await));
        });
    })
}

/// Installs the views (one `main.rs` line after the core starts, CORE3).
pub fn start(app: &AppHandle) {
    if enabled() {
        live::install(Arc::new(TauriViews::new(app.clone(), MAIN_LABEL)));
    }
}

/// Wraps the app's invoke handler (`tauri::generate_handler!`, one `main.rs` change, CORE3): a live page reaches
/// nothing but its bridge, whatever command it names. A custom scheme counts as a local origin in Tauri, so without
/// this a page could call `ipc_invoke`.
pub fn guard<F>(handler: F) -> impl Fn(Invoke<Wry>) -> bool + Send + Sync + 'static
where
    F: Fn(Invoke<Wry>) -> bool + Send + Sync + 'static,
{
    move |invoke| {
        if is_live_page(invoke.message.webview_ref().label()) {
            bridge(invoke);
            true
        } else {
            handler(invoke)
        }
    }
}

/// One call of a page's bridge, as a page may make it.
#[derive(Debug, PartialEq)]
enum BridgeCall {
    /// `codebot-live-page:message` (Electron `ipcRenderer.send`).
    Message(Value),
    /// `codebot-live-page:link` (Electron `sendSync`; here a call that is not waited for: nothing reads its result).
    Link(Value),
    /// `codebot-live-page:input`.
    Input(String),
}

/// What a live page may call: `ipc_invoke` with `{channel, args: [value]}` on one of the three bridge channels.
/// Every other command (an app command, `plugin:*`, another channel) gives `None`. The seed has no call: it is in
/// the served page (`with_seed`).
fn parse_bridge_call(command: &str, body: Option<&Value>) -> Option<BridgeCall> {
    if command != "ipc_invoke" {
        return None;
    }
    let body = body?;
    let value = body.get("args").and_then(|args| args.get(0))?;
    match body.get("channel").and_then(Value::as_str)? {
        MESSAGE_CHANNEL => Some(BridgeCall::Message(value.clone())),
        LINK_CHANNEL => Some(BridgeCall::Link(value.clone())),
        INPUT_CHANNEL => value.as_str().map(|kind| BridgeCall::Input(kind.to_owned())),
        _ => None,
    }
}

fn dispatch(events: &dyn ViewEvents, frame: &str, call: &BridgeCall) {
    match call {
        BridgeCall::Message(value) => events.message(frame, value),
        BridgeCall::Link(address) => events.link(frame, address),
        BridgeCall::Input(kind) => events.input(kind),
    }
}

/// The call of a page's bridge.
fn bridge(invoke: Invoke<Wry>) {
    let refused = "This call is not allowed from a live page.";
    let webview = invoke.message.webview();
    let page = registry().pages.values().find(|page| page.label == webview.label()).cloned();
    let body = match invoke.message.payload() {
        InvokeBody::Json(body) => Some(body),
        _ => None,
    };
    let (Some(page), Some(call)) = (page, parse_bridge_call(invoke.message.command(), body)) else {
        return invoke.resolver.reject(refused);
    };
    let frame = webview.url().map(|url| url.to_string()).unwrap_or_default();
    if matches!(call, BridgeCall::Message(_)) {
        let events = Arc::clone(&page.events);
        tauri::async_runtime::spawn(async move { dispatch(events.as_ref(), &frame, &call) });
    } else {
        dispatch(page.events.as_ref(), &frame, &call);
    }
    invoke.resolver.resolve(Value::Null);
}

fn not_found() -> SchemeAnswer {
    SchemeAnswer { status: 404, headers: Vec::new(), body: Vec::new() }
}

/// The answer of a `codebot-live` request from the web view `label`.
async fn answer(label: &str, method: &str, address: &str) -> SchemeAnswer {
    let Some(host) = host_of(address) else { return not_found() };
    let (page, preview) = {
        let registry = registry();
        (registry.pages.get(&host).cloned(), registry.previews.get(&host).cloned())
    };
    if let Some((owner, preview)) = preview {
        return if owner == label { preview.respond(method, address) } else { not_found() };
    }
    let Some(page) = page.filter(|page| page.label == label) else { return not_found() };
    let Some(mut answer) = page.events.respond(method, address).await else { return not_found() };
    if answer.status == 200 {
        // The seed is given once, to the first answer of a load (`LivePageView.seed`); a doc's seed is its kind.
        let seed = page.events.seed(address);
        if page.kind == PageKind::App
            && seed.get("kind").and_then(Value::as_str) == Some("app")
            && let Some(body) = with_seed(&answer.body, &seed)
        {
            answer.body = body;
        }
    }
    answer
}

fn response(answer: SchemeAnswer) -> Response<Vec<u8>> {
    let mut builder = Response::builder().status(answer.status);
    for (name, value) in &answer.headers {
        builder = builder.header(name, value);
    }
    builder.body(answer.body).unwrap_or_else(|_| Response::new(Vec::new()))
}

/// JSON for a classic script: `<`, U+2028 and U+2029 escaped.
fn script_json(value: &Value) -> String {
    serde_json::to_string(value)
        .unwrap_or_else(|_| "null".into())
        .replace('<', "\\u003c")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

/// The page with its seed script first (after the doctype, which must stay first): it calls the bridge's
/// `__codebotLivePageSeed(storage, local, restore)`, which installs the storage shim and removes the script.
fn with_seed(body: &[u8], seed: &Value) -> Option<Vec<u8>> {
    let html = std::str::from_utf8(body).ok()?;
    let text = |key: &str| seed.get(key).cloned().unwrap_or(Value::Null);
    let script = format!(
        "<script>window.__codebotLivePageSeed&&window.__codebotLivePageSeed({},{},{})</script>",
        script_json(&text("storage")),
        script_json(&text("local")),
        script_json(&text("restore")),
    );
    let at = doctype_length(html);
    Some(format!("{}{script}{}", &html[..at], &html[at..]).into_bytes())
}

fn download_part(place: &Path) -> Option<PathBuf> {
    let folder = std::env::temp_dir().join(format!("codebot-live-download-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&folder).ok()?;
    Some(folder.join(place.file_name()?))
}

fn move_file(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::rename(from, to).or_else(|_| std::fs::copy(from, to).map(drop))
}

const DOWNLOAD_NOT_SAVED: &str =
    "CodeBot could not save the file there. Choose a folder that you can write to and that has free space.";
const CHOOSE_ANOTHER_PLACE: &str = "Choose another place";
const CANCEL: &str = "Cancel";

async fn place_download<Chosen, Again>(
    part: &Path,
    mut choose: impl FnMut() -> Chosen,
    mut report: impl FnMut() -> Again,
) where
    Chosen: Future<Output = Result<Option<String>, String>>,
    Again: Future<Output = bool>,
{
    loop {
        let error = match choose().await {
            Ok(Some(target)) => match move_file(part, Path::new(&target)) {
                Ok(()) => return,
                Err(error) => error,
            },
            Ok(None) => return,
            Err(error) => {
                tracing::warn!(%error, "a download of a live page was not saved");
                return;
            }
        };
        tracing::warn!(%error, "a download of a live page was not saved in the chosen place");
        if !report().await {
            return;
        }
    }
}

async fn keep_download(app: AppHandle, part: PathBuf, place: PathBuf, success: bool) {
    if success {
        let options = serde_json::json!({ "defaultPath": place });
        let choose = || crate::effects::choose_save_file(&app, &options);
        let report = || async {
            let request = crate::dialogs::MessageRequest {
                kind: tauri_plugin_dialog::MessageDialogKind::Error,
                title: None,
                text: DOWNLOAD_NOT_SAVED.to_owned(),
                buttons: vec![CHOOSE_ANOTHER_PLACE.to_owned(), CANCEL.to_owned()],
                cancel_index: 1,
            };
            matches!(crate::effects::show_message(&app, None, &request).await, Ok(0))
        };
        place_download(&part, choose, report).await;
    } else {
        tracing::warn!("a download of a live page stopped");
    }
    if let Some(folder) = part.parent() {
        let _ = std::fs::remove_dir_all(folder);
    }
}

struct TauriViews {
    app: AppHandle,
    label: String,
    preview: Mutex<Option<WebviewWindow>>,
}

impl TauriViews {
    fn new(app: AppHandle, label: &str) -> Self {
        Self { app, label: label.to_owned(), preview: Mutex::new(None) }
    }

    /// The main window as a `Window`: `get_webview_window` answers `None` once the window has a second web view (a live
    /// page), which left the page hidden for good.
    fn main(&self) -> Option<tauri::Window> {
        self.app.get_window(&self.label)
    }
}

#[async_trait::async_trait]
impl NativeViews for TauriViews {
    fn main_window(&self) -> Option<WindowFacts> {
        let window = self.main()?;
        let scale = window.scale_factor().ok()?;
        let size = window.inner_size().ok()?.to_logical::<f64>(scale);
        // The rendering test mode keeps the main window hidden but in the window list; there a page counts as placeable.
        let shown = window.is_visible().unwrap_or(false) || crate::test_render::render_mode();
        let visible = shown && !window.is_minimized().unwrap_or(false);
        let zoom = crate::browser::window_zoom(&self.app, &self.label);
        Some(WindowFacts { zoom, content_width: size.width, content_height: size.height, visible })
    }

    fn create_view(&self, origin: &str, kind: PageKind, events: Arc<dyn ViewEvents>) -> Option<Arc<dyn NativeView>> {
        let window = self.main()?;
        let host = host_of(origin)?;
        let label = format!("{LABEL_PREFIX}{host}");
        let started = Arc::new(AtomicBool::new(false));
        let script = BRIDGE
            .replace(KIND_MARK, if kind == PageKind::App { "app" } else { "doc" })
            .replace(DIALOGS_MARK, if cfg!(target_os = "macos") { "on" } else { "off" });
        let (navigation, opening, downloading) = (Arc::clone(&events), Arc::clone(&events), Arc::clone(&events));
        let loading = Arc::clone(&started);
        let download = Mutex::new(None::<(PathBuf, PathBuf)>);
        let builder = WebviewBuilder::new(&label, WebviewUrl::External(url::Url::parse("about:blank").ok()?))
            .initialization_script(script)
            .incognito(true)
            .devtools(false)
            .focused(false)
            .disable_drag_drop_handler()
            .on_navigation(move |url| {
                if !loading.load(Ordering::SeqCst) {
                    return url.as_str() == "about:blank";
                }
                let main_frame = !crate::features::navigation::in_sub_frame();
                navigation.will_navigate(url.as_str(), main_frame, false) == Navigation::Allow
            })
            .on_new_window(move |url, _features| {
                opening.new_window(url.as_str());
                NewWindowResponse::Deny
            })
            .on_download(move |webview, event| match event {
                DownloadEvent::Requested { url, destination } => {
                    let name = destination.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
                    let Some(place) = downloading.download(url.as_str(), &name, 0) else { return false };
                    let Some(part) = download_part(&place) else {
                        downloading.download_done();
                        return false;
                    };
                    destination.clone_from(&part);
                    *download.lock().unwrap_or_else(PoisonError::into_inner) = Some((part, place));
                    true
                }
                DownloadEvent::Finished { success, .. } => {
                    downloading.download_done();
                    let finished = download.lock().unwrap_or_else(PoisonError::into_inner).take();
                    if let Some((part, place)) = finished {
                        tauri::async_runtime::spawn(keep_download(webview.app_handle().clone(), part, place, success));
                    }
                    true
                }
                _ => false,
            })
            .on_permission_request(|_webview, _kind| PermissionResponse::Deny);
        let page = Arc::new(Page { label: label.clone(), kind, events });
        let previous = registry().pages.insert(host.clone(), page);
        let Ok(webview) = window.add_child(builder, LogicalPosition::new(0.0, 0.0), LogicalSize::new(1.0, 1.0)) else {
            // The label is in use, so an older page of this host still lives: keep its entry.
            let mut registry = registry();
            match previous {
                Some(old) => registry.pages.insert(host.clone(), old),
                None => registry.pages.remove(&host),
            };
            return None;
        };
        let _ = webview.hide();
        #[cfg(target_os = "macos")]
        page_dialogs::allow(&webview);
        Some(Arc::new(TauriView { host, webview, started, visible: AtomicBool::new(false) }))
    }

    fn focus_main(&self) {
        if let Some(window) = self.main() {
            let _ = window.set_focus();
        }
    }

    fn watch_main_window(&self, listener: WindowListener) {
        let Some(window) = self.main() else { return };
        window.on_window_event(move |event| {
            let event = match event {
                tauri::WindowEvent::Resized(_) | tauri::WindowEvent::ScaleFactorChanged { .. } => WindowEvent::Resized,
                tauri::WindowEvent::CloseRequested { .. } => WindowEvent::Closing,
                tauri::WindowEvent::Destroyed => WindowEvent::Closed,
                _ => return,
            };
            listener(event);
        });
    }

    async fn draw_preview(&self, page: Arc<PreviewPage>) -> Result<Option<Picture>, String> {
        if !cfg!(target_os = "macos") {
            return Err("Previews are not drawn on this system yet.".into());
        }
        let host = host_of(page.url()).ok_or_else(|| "The preview address is not valid.".to_owned())?;
        let label = format!("{PREVIEW_LABEL_PREFIX}{host}");
        let address = url::Url::parse(page.url()).map_err(|error| error.to_string())?;
        registry().previews.insert(host.clone(), (label.clone(), Arc::clone(&page)));
        let drawn = self.draw(&label, address, Arc::clone(&page)).await;
        registry().previews.remove(&host);
        self.cancel_preview();
        drawn
    }

    fn encode_jpeg(&self, picture: &Picture, quality: u8) -> Option<Vec<u8>> {
        #[cfg(target_os = "macos")]
        return macos::jpeg(picture, quality);
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (picture, quality);
            None
        }
    }

    fn cancel_preview(&self) {
        let window = self.preview.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(window) = window {
            let _ = window.destroy();
        }
    }

    fn downloads_folder(&self) -> Option<PathBuf> {
        self.app.path().download_dir().ok()
    }

    fn for_window(&self, label: &str) -> Option<Arc<dyn NativeViews>> {
        Some(Arc::new(Self::new(self.app.clone(), label)))
    }

    fn close_window(&self, label: &str) {
        if label.starts_with(crate::shell::PAGE_WINDOW_PREFIX)
            && let Some(window) = self.app.get_window(label)
        {
            let _ = window.destroy();
        }
    }
}

impl TauriViews {
    async fn draw(&self, label: &str, address: url::Url, page: Arc<PreviewPage>) -> Result<Option<Picture>, String> {
        let (loaded, load) = tokio::sync::oneshot::channel::<()>();
        let loaded = Mutex::new(Some(loaded));
        let started = Arc::new(AtomicBool::new(false));
        let starting = Arc::clone(&started);
        let window = tauri::WebviewWindowBuilder::new(&self.app, label, WebviewUrl::External(address))
            .visible(false)
            .focused(false)
            .skip_taskbar(true)
            .decorations(false)
            .inner_size(PREVIEW_WIDTH, PREVIEW_HEIGHT)
            .incognito(true)
            .devtools(false)
            // The native side asks for the first load too: the page's own address, once, must pass, or nothing loads.
            .on_navigation(move |url| preview_navigation_allowed(&page, url.as_str()))
            .on_new_window(|_url, _features| NewWindowResponse::Deny)
            .on_download(|_webview, _event| false)
            .on_permission_request(|_webview, _kind| PermissionResponse::Deny)
            .on_page_load(move |_webview, payload| {
                if payload.event() == PageLoadEvent::Started {
                    starting.store(true, Ordering::SeqCst);
                }
                if payload.event() == PageLoadEvent::Finished
                    && let Some(loaded) = loaded.lock().unwrap_or_else(PoisonError::into_inner).take()
                {
                    let _ = loaded.send(());
                }
            })
            .build()
            .map_err(|_| "The preview window did not open.".to_owned())?;
        *self.preview.lock().unwrap_or_else(PoisonError::into_inner) = Some(window.clone());
        match tokio::time::timeout(PREVIEW_LOAD_LIMIT, load).await {
            Ok(Ok(())) => {}
            // A page with slow images or feeds (a news page) may not finish in time; WKWebView reports `Finished`
            // only after every subresource. Draw what it shows once it has started, as the open page does.
            Err(_) if started.load(Ordering::SeqCst) => {}
            _ => return Err("The preview page did not load.".into()),
        }
        tokio::time::sleep(SETTLE).await;
        capture(&window).await
    }
}

/// A preview web view may load its own address while that is not yet answered; every other main frame navigation is
/// refused (`PreviewPage::allows_navigation`).
fn preview_navigation_allowed(page: &PreviewPage, url: &str) -> bool {
    page.allows_request(url, true) || PreviewPage::allows_navigation(url, true)
}

#[cfg(target_os = "macos")]
async fn capture(window: &WebviewWindow) -> Result<Option<Picture>, String> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    window
        .with_webview(move |platform| macos::capture(platform.ns_window(), platform.inner(), sender))
        .map_err(|error| error.to_string())?;
    receiver.await.map_err(|_| "The preview capture ended without an answer.".to_owned())?
}

#[cfg(not(target_os = "macos"))]
async fn capture(_window: &WebviewWindow) -> Result<Option<Picture>, String> {
    Err("Previews are not drawn on this system yet.".into())
}

struct TauriView {
    host: String,
    webview: Webview,
    started: Arc<AtomicBool>,
    visible: AtomicBool,
}

#[async_trait::async_trait]
impl NativeView for TauriView {
    fn navigate(&self, address: &str) {
        self.started.store(true, Ordering::SeqCst);
        if let Ok(url) = url::Url::parse(address) {
            let _ = self.webview.navigate(url);
        }
    }

    async fn run(&self, code: &str) -> Result<Value, String> {
        let (sender, receiver) = tokio::sync::oneshot::channel::<String>();
        let sender = Mutex::new(Some(sender));
        self.webview
            .eval_with_callback(code, move |result| {
                if let Some(sender) = sender.lock().unwrap_or_else(PoisonError::into_inner).take() {
                    let _ = sender.send(result);
                }
            })
            .map_err(|error| error.to_string())?;
        let text = receiver.await.map_err(|_| "The page script ended without an answer.".to_owned())?;
        Ok(serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    fn frame_url(&self) -> String {
        self.webview.url().map(|url| url.to_string()).unwrap_or_default()
    }

    fn set_bounds(&self, bounds: Option<Rect>) {
        match bounds {
            Some(rect) => {
                #[allow(clippy::cast_precision_loss)]
                let (x, y, width, height) = (rect.x as f64, rect.y as f64, rect.width as f64, rect.height as f64);
                let moved = self.webview.set_position(LogicalPosition::new(x, y));
                let sized = self.webview.set_size(LogicalSize::new(width, height));
                let shown = self.webview.show();
                tracing::debug!(?moved, ?sized, ?shown, "live page placed");
                self.visible.store(true, Ordering::SeqCst);
            }
            None => {
                let _ = self.webview.hide();
                self.visible.store(false, Ordering::SeqCst);
            }
        }
    }

    fn is_visible(&self) -> bool {
        self.visible.load(Ordering::SeqCst)
    }

    fn is_focused(&self) -> bool {
        false
    }

    fn close(&self) {
        registry().pages.remove(&self.host);
        #[cfg(target_os = "macos")]
        page_dialogs::forget(self.webview.label());
        let _ = self.webview.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tauri_crate_is_the_patched_copy() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let lock = std::fs::read_to_string(root.join("Cargo.lock")).unwrap();
        let entry = lock.split("[[package]]").find(|entry| entry.contains("name = \"tauri\"\n")).unwrap();
        assert!(!entry.contains("source ="), "tauri comes from crates.io, not from vendor/:{entry}");
        let source = std::fs::read_to_string(root.join("vendor/tauri/src/window/mod.rs")).unwrap();
        assert!(source.contains(".any(|w| w.label() == self.label() && w.window_ref().label() == self.label())"));
    }

    #[test]
    fn the_wry_crate_is_the_patched_copy() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let lock = std::fs::read_to_string(root.join("Cargo.lock")).unwrap();
        let entry = lock.split("[[package]]").find(|entry| entry.contains("name = \"wry\"\n")).unwrap();
        assert!(!entry.contains("source ="), "wry comes from crates.io, not from vendor/:{entry}");
        let source = |name: &str| std::fs::read_to_string(root.join("vendor/wry/src/wkwebview/class").join(name)).unwrap();
        assert!(source("wry_web_view_delegate.rs").contains("if !url_utf8.is_null()\n            && !js_utf8.is_null()\n"));
        assert!(source("wry_web_view_ui_delegate.rs").contains("&& let Some(current_window) = webview.window()\n"));
    }

    #[test]
    fn live_page_labels_are_recognized() {
        assert!(is_live_page("live-page-0123abcd"));
        assert!(is_live_page("live-page-preview-0123abcd"));
        assert!(!is_live_page("main"));
        assert!(!is_live_page("chat-1"));
        assert_eq!(host_of("codebot-live://abc123/1").as_deref(), Some("abc123"));
        assert_eq!(host_of("https://abc123/1"), None);
    }

    #[test]
    fn a_preview_loads_its_own_address_once_and_nothing_else() {
        let page = PreviewPage::new("<p>x</p>".into());
        let own = url::Url::parse(page.url()).unwrap();
        assert!(preview_navigation_allowed(&page, own.as_str()), "the first load of the page must pass");
        assert!(!preview_navigation_allowed(&page, "https://example.com/"));
        assert!(!preview_navigation_allowed(&page, "codebot-live://other/"));
        let _ = page.respond("GET", page.url());
        assert!(!preview_navigation_allowed(&page, own.as_str()), "a reload after the answer is refused");
    }

    #[test]
    fn the_seed_script_comes_first_after_the_doctype() {
        let seed = serde_json::json!({"kind": "app", "storage": "{\"a\":\"</script>\"}", "local": "{}", "restore": null});
        let page = with_seed(b"<!doctype html><p>x</p>", &seed).unwrap();
        let page = String::from_utf8(page).unwrap();
        assert_eq!(
            page,
            "<!doctype html><script>window.__codebotLivePageSeed&&window.__codebotLivePageSeed(\
             \"{\\\"a\\\":\\\"\\u003c/script>\\\"}\",\"{}\",null)</script><p>x</p>"
        );
        let page = String::from_utf8(with_seed(b"<p>\xe2\x80\xa8</p>", &seed).unwrap()).unwrap();
        assert!(page.starts_with("<script>") && page.ends_with("<p>\u{2028}</p>"));
        assert_eq!(script_json(&Value::String("\u{2028}<".into())), "\"\\u2028\\u003c\"");
        assert!(with_seed(b"\xff", &seed).is_none());
    }

    #[test]
    fn the_bridge_is_made_from_the_preload() {
        let preload = include_str!("../../../../src/preload/live-page.ts");
        for name in ["installAppShim", "boundPageDialogs", "installDocBridge", "linkAddress"] {
            assert!(preload.contains(&format!("function {name}(")), "{name}");
            assert!(BRIDGE.contains(&format!("function {name}(")), "{name}");
        }
        assert!(BRIDGE.contains(KIND_MARK) && BRIDGE.contains(DIALOGS_MARK));
        assert!(BRIDGE.contains(page_dialogs::ALERT) && BRIDGE.contains(page_dialogs::CONFIRM));
        for channel in [MESSAGE_CHANNEL, LINK_CHANNEL, INPUT_CHANNEL] {
            assert!(BRIDGE.contains(channel), "{channel}");
        }
        assert!(BRIDGE.contains("__codebotLivePageSeed"));
    }

    use serde_json::json;
    use std::future::Future;
    use std::pin::Pin;

    type Fut<T> = Pin<Box<dyn Future<Output = T> + Send>>;

    /// Records what a page sent, answers a fixed page and seed.
    #[derive(Default)]
    struct Fake {
        seen: Mutex<Vec<String>>,
    }

    impl ViewEvents for Fake {
        fn respond(&self, _: &str, _: &str) -> Fut<Option<SchemeAnswer>> {
            Box::pin(async {
                Some(SchemeAnswer { status: 200, headers: Vec::new(), body: b"<!doctype html><p>hi</p>".to_vec() })
            })
        }
        fn allows_request(&self, _: &str, _: bool) -> Fut<bool> {
            Box::pin(async { true })
        }
        fn seed(&self, _: &str) -> Value {
            json!({"kind": "app", "storage": "{\"k\":\"v\"}", "local": "{}", "restore": null})
        }
        fn link(&self, frame: &str, address: &Value) {
            self.seen.lock().unwrap().push(format!("link {frame} {address}"));
        }
        fn message(&self, frame: &str, value: &Value) {
            self.seen.lock().unwrap().push(format!("message {frame} {value}"));
        }
        fn input(&self, kind: &str) {
            self.seen.lock().unwrap().push(format!("input {kind}"));
        }
        fn will_navigate(&self, _: &str, _: bool, _: bool) -> Navigation {
            Navigation::Allow
        }
        fn new_window(&self, _: &str) {}
        fn gone(&self, _: bool) {}
        fn download(&self, _: &str, _: &str, _: u64) -> Option<std::path::PathBuf> {
            None
        }
        fn download_done(&self) {}
    }

    fn call(channel: &str, value: Value) -> Value {
        json!({"channel": channel, "args": [value]})
    }

    #[test]
    fn a_download_waits_in_its_own_folder_until_it_has_a_place() {
        let folder = tempfile::tempdir().unwrap();
        let place = folder.path().join("report.csv");
        let part = download_part(&place).unwrap();
        assert_eq!(part.file_name(), place.file_name());
        std::fs::write(&part, "a").unwrap();
        move_file(&part, &place).unwrap();
        assert_eq!(std::fs::read_to_string(&place).unwrap(), "a");
        std::fs::remove_dir(part.parent().unwrap()).unwrap();
    }

    #[tokio::test]
    async fn a_download_that_does_not_fit_in_its_place_can_go_to_another_one() {
        let folder = tempfile::tempdir().unwrap();
        let place = folder.path().join("report.csv");
        let part = download_part(&place).unwrap();
        std::fs::write(&part, "a").unwrap();
        let missing = folder.path().join("missing").join("report.csv");
        let mut places = vec![place.clone(), missing];
        let mut reports = 0;
        place_download(
            &part,
            || std::future::ready(Ok(places.pop().map(|place| place.to_string_lossy().into_owned()))),
            || {
                reports += 1;
                std::future::ready(part.exists())
            },
        )
        .await;
        assert_eq!(reports, 1);
        assert_eq!(std::fs::read_to_string(&place).unwrap(), "a");
        std::fs::remove_dir(part.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_live_page_is_refused_every_command_but_its_bridge() {
        // An app command, a plugin command (the event stream) and a bridge channel under another command.
        for command in ["ipc_invoke", "plugin:event|listen", "plugin:window|close", "settings_get", "ipc_send"] {
            for channel in ["settings:get", "chat:send", "live-pages:list", "vault:read", "codebot-live-page:seed", ""] {
                let body = call(channel, json!("x"));
                assert_eq!(parse_bridge_call(command, Some(&body)), None, "{command} {channel}");
            }
        }
        assert_eq!(parse_bridge_call("ipc_invoke", None), None);
        assert_eq!(parse_bridge_call("ipc_invoke", Some(&json!({"channel": MESSAGE_CHANNEL}))), None, "no args");
        assert_eq!(parse_bridge_call("ipc_invoke", Some(&call(INPUT_CHANNEL, json!(3)))), None, "input is a string");
        assert!(is_live_page("live-page-0123abcd") && !is_live_page("main"), "the guard keys on the label");
    }

    #[test]
    fn the_page_message_reaches_the_view_events() {
        let message = json!({"type": "save", "text": "{}"});
        let call = parse_bridge_call("ipc_invoke", Some(&call(MESSAGE_CHANNEL, message.clone()))).unwrap();
        assert_eq!(call, BridgeCall::Message(message.clone()));
        let events = Fake::default();
        dispatch(&events, "codebot-live://abc/1", &call);
        assert_eq!(*events.seen.lock().unwrap(), vec![format!("message codebot-live://abc/1 {message}")]);
    }

    #[test]
    fn a_clicked_link_goes_through_invoke_and_the_input_kind_too() {
        let events = Fake::default();
        for (channel, value) in [(LINK_CHANNEL, json!("https://example.com/")), (INPUT_CHANNEL, json!("keyboard"))] {
            let parsed = parse_bridge_call("ipc_invoke", Some(&call(channel, value))).unwrap();
            dispatch(&events, "f", &parsed);
        }
        assert_eq!(*events.seen.lock().unwrap(), vec!["link f \"https://example.com/\"", "input keyboard"]);
    }

    #[test]
    fn the_seed_is_in_the_served_page_for_its_own_view_only() {
        let events: Arc<dyn ViewEvents> = Arc::new(Fake::default());
        let page = Arc::new(Page { label: "live-page-t1".into(), kind: PageKind::App, events });
        registry().pages.insert("seedhost".into(), page);
        let address = "codebot-live://seedhost/1";
        let got = tauri::async_runtime::block_on(answer("live-page-t1", "GET", address));
        let text = String::from_utf8(got.body).unwrap();
        assert!(text.contains(r#"("{\"k\":\"v\"}","#), "{text}");
        assert!(text.contains("\"{\\\"k\\\":\\\"v\\\"}\""), "{text}");
        let other = tauri::async_runtime::block_on(answer("live-page-t2", "GET", address));
        assert_eq!(other.status, 404, "another view gets nothing");
        registry().pages.remove("seedhost");
    }

    #[test]
    fn the_window_capability_is_not_granted_to_live_page_views() {
        let text = include_str!("../../capabilities/default.json");
        let capability: Value = serde_json::from_str(text).unwrap();
        assert!(capability.get("windows").is_none(), "granting by window reaches every child web view");
        let webviews: Vec<&str> =
            capability["webviews"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
        assert!(webviews.contains(&MAIN_LABEL));
        for pattern in webviews {
            // A label pattern matches live pages if it is `*` or a prefix of their label.
            let prefix = pattern.trim_end_matches('*');
            let matches = pattern == "*" || (pattern.ends_with('*') && LABEL_PREFIX.starts_with(prefix));
            assert!(!matches && pattern != LABEL_PREFIX, "{pattern} would match live pages");
        }
    }
}
