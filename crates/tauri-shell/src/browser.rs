//! The browser channels of the renderer (`browser` and `browserInput` of `src/main/ipc/browser-handlers.ts`), answered by
//! the agents' browser in this process (`codebot_browser::app`, the Rust host), or by the browser of the joined server
//! that is open (`joined`). A sign-in on this computer goes to a tab of that server (`local_sign_in`). The Picture in
//! Picture channels are the overlays' (`overlays/`).
//!
//! Also here: the detached browser window (`DetachedBrowserWindow`, src/main/detached-browser-window.ts) and the live
//! view events of each window. A window gets them on its own Tauri channel (command `browser_frames`, opened by the shim
//! in `web/src/electron-shim.ts`): `CBF1`, the header length (u32, little-endian), the header (JSON) and, for a frame,
//! the JPEG bytes. So the frames are bytes (the preload wants `image: Uint8Array`) and come in order with the other
//! events. A window without that channel gets the other events as app events.
use std::collections::HashSet;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use codebot_browser::app::inputs::{self, Bounds, ViewTarget};
use codebot_browser::app::text::{AppError, AppResult};
use codebot_browser::app::sessions::TabSessionOptions;
use codebot_browser::app::{AppConfig, AppShell, BoxFuture, BrowserApp, ControlHolder, FilePick, ThreadChat, WindowMetrics};
use codebot_browser::screencast::Frame;
use codebot_core::channels::servers::{VIEW, VIEW_CLIPBOARD};
use serde_json::{Value, json};
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent};

use crate::features::window_state::{self, Rect, Screen};
use crate::routes::text;
use crate::{effects, shell};

mod agents;
mod joined;
mod local_sign_in;
mod sessions;
mod team;

/// The request channels of the groups `browser` (without Picture in Picture) and `browserInput`.
pub const CHANNELS: &[&str] = &[
    "browser:open",
    "browser:activate",
    "browser:navigate",
    "browser:reload",
    "browser:stop",
    "browser:close",
    "browser:take-control",
    "browser:release-control",
    "browser:answer-permission",
    "browser:teach-start",
    "browser:teach-stop",
    "browser:list-tabs",
    "browser:get-display-state",
    "browser:get-control-state",
    "browser:capture-preview",
    "browser:set-visible",
    "browser:start-live-view",
    "browser:stop-live-view",
    "browser:window-open",
    "browser:window-close",
    "browser:window-focus",
    "browser:window-dock",
    "browser:window-model-publish",
    "browser:window-model-get",
    "browser:window-action",
    "browser:local-sign-in-open",
    "browser:local-sign-in-finish",
    "browser:http-sign-in-answer",
    "browser:send-live-view-input",
    "browser:drop-live-view-files",
];

const DISPLAY_STATE_EVENT: &str = "browser:display-state-event";
const LIVE_VIEW_EVENT: &str = "browser:live-view-event";
const WINDOW_MODEL_EVENT: &str = "browser:window-model-event";
const WINDOW_EVENT: &str = "browser:window-event";

/// The label of the detached browser window.
pub const WINDOW_LABEL: &str = "browser-window";
/// `language.translate("browser.panel.label")` (English is the catalog's only language).
const WINDOW_TITLE: &str = "Browser";
/// `DETACHED_BROWSER_MIN_WIDTH`, `DETACHED_BROWSER_MIN_HEIGHT` and the default size.
const MIN_WIDTH: f64 = 480.0;
const MIN_HEIGHT: f64 = 360.0;
const DEFAULT_WIDTH: f64 = 1_200.0;
const DEFAULT_HEIGHT: f64 = 820.0;
/// `DETACHED_BROWSER_DARK_BACKGROUND` and `LIGHT_WINDOW_BACKGROUND` (`windowBackgroundColor`).
const DARK_BACKGROUND: tauri::window::Color = tauri::window::Color(0x11, 0x14, 0x15, 0xff);
const LIGHT_BACKGROUND: tauri::window::Color = tauri::window::Color(0xf5, 0xf5, 0xf6, 0xff);
/// How long `browser:window-open` waits for the window's page (Electron awaits `loadURL`).
const PAGE_LOAD_LIMIT: Duration = Duration::from_secs(30);

const OWNER_MAIN: &str = "Rejected browser window IPC request outside the main renderer.";
const OWNER_WINDOW: &str = "Rejected browser window IPC request outside the browser window.";

/// The start of a live view message on a window's channel.
pub const MESSAGE_MAGIC: &[u8; 4] = b"CBF1";

pub fn handles(channel: &str) -> bool {
    CHANNELS.contains(&channel)
}

/// A live view message: the header, then the bytes of a frame (none for the other events).
pub fn live_view_message(header: &Value, image: &[u8]) -> Vec<u8> {
    let head = serde_json::to_vec(header).unwrap_or_default();
    let mut message = Vec::with_capacity(8 + head.len() + image.len());
    message.extend_from_slice(MESSAGE_MAGIC);
    message.extend_from_slice(&u32::try_from(head.len()).unwrap_or(u32::MAX).to_le_bytes());
    message.extend_from_slice(&head);
    message.extend_from_slice(image);
    message
}

/// The text of a failed call: an error with a reference as `Error[ref:<reference>]: <message>` (`contract::rejection`).
fn rejection(error: AppError) -> String {
    match error.reference {
        Some(reference) => format!("Error[ref:{reference}]: {}", error.message),
        None => error.message,
    }
}

/// The parts that the browser service and the shell both use.
struct Shared {
    app: AppHandle,
    /// The live view channel of each webview (`browser_frames`).
    frames: Mutex<HashMap<String, Channel<InvokeResponseBody>>>,
    /// The window of the Picture in Picture target (`setPictureInPictureWindow`): the detached window or the overlays'.
    picture_in_picture: Mutex<Option<String>>,
    /// The Team API's `browser-changed` (the peers of this computer's server).
    team: std::sync::OnceLock<codebot_core::channels::host::BrowserChanged>,
    /// The browser of the open joined server.
    joined: std::sync::OnceLock<codebot_core::channels::servers::OpenServerBrowser>,
    open_tabs: Mutex<HashSet<String>>,
    /// The app data folder: the browsing memory setting and the steps file of the user are in it.
    user_data: PathBuf,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl Shared {
    fn send(&self, owner: &str, message: Vec<u8>) -> bool {
        let channel = lock(&self.frames).get(owner).cloned();
        let Some(channel) = channel else { return false };
        if channel.send(InvokeResponseBody::Raw(message)).is_err() {
            lock(&self.frames).remove(owner);
            return false;
        }
        true
    }
}

struct Side(Arc<Shared>);

fn tabs_event(state: &Value) -> Value {
    json!({ "type": "browser-changed", "tabs": state["tabs"], "activeTabId": state["activeTabId"] })
}

fn a_tab_closed(open: &mut HashSet<String>, tabs: &[Value]) -> bool {
    let now: HashSet<String> = tabs.iter().filter_map(|tab| tab["id"].as_str().map(str::to_string)).collect();
    let before = std::mem::replace(open, now);
    before.iter().any(|id| !open.contains(id))
}

/// `interfaceSize.zoomFactor` of the app windows; other windows keep zoom 1.
pub(crate) fn window_zoom(app: &AppHandle, label: &str) -> f64 {
    if !shell::zooms(label) {
        return 1.0;
    }
    app.try_state::<Arc<crate::core::Core>>()
        .and_then(|core| core.app_preferences())
        .and_then(|preferences| preferences.interface_size.get().ok())
        .and_then(|preference| shell::interface_zoom(&preference))
        .unwrap_or(1.0)
}

impl AppShell for Side {
    fn display_state(&self, mut state: Value) {
        if let Some(changed) = self.0.team.get() {
            changed(&state);
        }
        if let Some(state) = state.as_object_mut() {
            state.remove("privateTabIds");
        }
        let tabs = state["tabs"].as_array().cloned().unwrap_or_default();
        let services = self.0.app.try_state::<Arc<crate::core::Core>>().map(|core| core.app_services());
        if let Some(services) = services.filter(|_| a_tab_closed(&mut lock(&self.0.open_tabs), &tabs)) {
            tauri::async_runtime::spawn(async move { services.agents().browser_tabs_closed(tabs).await });
        }
        let event = json!({ "serverId": "local", "event": tabs_event(&state) });
        let _ = shell::emit_to_all_windows(&self.0.app, "agent:event", event);
        if self.0.joined.get().is_none_or(|joined| joined.server_now().is_none()) {
            let _ = shell::emit_to_all_windows(&self.0.app, DISPLAY_STATE_EVENT, state);
        }
    }

    fn control_state(&self, state: Value) {
        // The Team API peers get it from the display state callback; the local windows get it as an agent event.
        let event = json!({ "serverId": "local", "event": { "type": "browser-control-changed", "state": state } });
        let _ = shell::emit_to_all_windows(&self.0.app, "agent:event", event);
    }

    fn live_view(&self, owner: &str, event: Value) {
        if !self.0.send(owner, live_view_message(&event, &[])) {
            let _ = self.0.app.emit_to(owner, shell::IPC_EVENT, json!({"channel": LIVE_VIEW_EVENT, "value": event}));
        }
    }

    fn live_frame(&self, owner: &str, tab_id: &str, sequence: u64, frame: Arc<Frame>) {
        let header = json!({"type": "frame", "tabId": tab_id, "sequence": sequence, "width": frame.width, "height": frame.height});
        self.0.send(owner, live_view_message(&header, &frame.jpeg));
    }

    fn pick_files(&self, owner: &str, pick: FilePick) -> BoxFuture<Option<Vec<String>>> {
        use tauri_plugin_dialog::DialogExt;
        if shell::test_mode() {
            let mut paths = effects::test_open_paths(std::env::var_os(effects::TEST_OPEN_PATHS_ENV));
            paths.retain(|path| Path::new(path).is_dir() == (pick == FilePick::Folder));
            if pick != FilePick::Files {
                paths.truncate(1);
            }
            return Box::pin(async move { (!paths.is_empty()).then_some(paths) });
        }
        let mut dialog = self.0.app.dialog().file();
        if let Some(window) = self.0.app.get_webview_window(owner) {
            dialog = dialog.set_parent(&window);
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        let paths = |files: Vec<tauri_plugin_dialog::FilePath>| -> Vec<String> {
            files.into_iter().filter_map(|file| file.into_path().ok()).map(|path| path.to_string_lossy().into_owned()).collect()
        };
        match pick {
            FilePick::Files => dialog.pick_files(move |files| drop(tx.send(files.map(paths)))),
            FilePick::File => dialog.pick_file(move |file| drop(tx.send(file.map(|file| paths(vec![file]))))),
            FilePick::Folder => dialog
                .set_title(text::CHOOSE_UPLOAD_FOLDER)
                .pick_folder(move |folder| drop(tx.send(folder.map(|folder| paths(vec![folder]))))),
        }
        Box::pin(async move { rx.await.ok().flatten() })
    }

    fn agent_chat(&self, thread_id: &str) -> Option<ThreadChat> {
        let services = self.0.app.try_state::<Arc<crate::core::Core>>()?.app_services();
        let chat = services.agents().agent_chat(thread_id)?;
        Some(ThreadChat { agent_id: chat.agent_id, side_thread: chat.side_thread })
    }

    fn running_agent_threads(&self) -> BoxFuture<Vec<String>> {
        let app = self.0.app.clone();
        Box::pin(async move {
            let services = app.try_state::<Arc<crate::core::Core>>().map(|core| core.app_services());
            match services {
                Some(services) => services.agents().running_thread_ids().await,
                None => Vec::new(),
            }
        })
    }

    fn ask_browser_download(&self) -> BoxFuture<bool> {
        if shell::test_mode() {
            return Box::pin(async { false });
        }
        let app = self.0.app.clone();
        Box::pin(async move {
            let question = json!({
                "type": "question",
                "buttons": ["Download", "Not now"],
                "defaultId": 0,
                "cancelId": 1,
                "title": "Browser for agents",
                "message": "No browser for the agents was found.",
                "detail": "Agents browse in their own browser, separate from yours. Install Brave, Google Chrome, Microsoft Edge or Chromium, or download Chrome Headless Shell now (about 100 MB, once).",
            });
            let Ok(request) = crate::dialogs::parse_message(&question) else { return false };
            matches!(crate::dialogs::message(&app, &request).await, Ok(0))
        })
    }

    fn view_window(&self, target: ViewTarget) -> Option<WindowMetrics> {
        let label = match target {
            ViewTarget::Main => shell::MAIN_LABEL.to_owned(),
            ViewTarget::PictureInPicture => lock(&self.0.picture_in_picture).clone()?,
        };
        let window = self.0.app.get_webview_window(&label)?;
        let scale = window.scale_factor().ok()?;
        Some(WindowMetrics { zoom: window_zoom(&self.0.app, &label), scale })
    }

    fn user_browsing_enabled(&self) -> bool {
        codebot_host_admin::browsing::enabled(&self.0.user_data)
    }

    /// `userBrowsing.record` of `application-services.ts`: only when the agent has memory on (`agentMemoryOn`).
    fn record_user_step(&self, agent_id: &str, step: Value) {
        let (shared, agent_id) = (Arc::clone(&self.0), agent_id.to_string());
        tauri::async_runtime::spawn(async move {
            let Some(core) = shared.app.try_state::<Arc<crate::core::Core>>() else { return };
            let agents = core.app_services().agents().list_agents().await.unwrap_or_default();
            let memory_on = agents
                .iter()
                .find(|agent| agent.get("id").and_then(Value::as_str) == Some(agent_id.as_str()))
                .is_none_or(|agent| agent.get("memory").and_then(Value::as_bool) != Some(false));
            if memory_on {
                let _ = tokio::task::spawn_blocking(move || {
                    codebot_host_admin::browsing::shared(&shared.user_data).record(&agent_id, &step);
                })
                .await;
            }
        });
    }

    fn redact(&self, text: &str) -> String {
        codebot_runtime::redaction::redact_text(text)
    }

    fn log(&self, what: &str, error: &str) {
        tracing::warn!(what, error, "Rust browser host call failed");
    }
}

/// The detached window as `DetachedBrowserWindow` keeps it.
#[derive(Default)]
struct Detached {
    /// The window that is open now (each open gets a new number); `None` after `close`, so its end sends nothing.
    open: Option<u64>,
    opened: u64,
    model: Option<Value>,
    /// The last normal bounds (`getNormalBounds` of a maximized window).
    bounds: Option<Rect>,
}

/// The browser of the app, kept by Tauri (`Arc<Browser>`).
pub struct Browser {
    shared: Arc<Shared>,
    config: AppConfig,
    service: tokio::sync::OnceCell<Arc<BrowserApp>>,
    detached: Mutex<Detached>,
    /// The windows whose end stops their live view or changes the panel.
    watched: Mutex<HashSet<String>>,
    sign_in: Arc<local_sign_in::SignInWindows>,
}

impl Browser {
    /// The service, started on first use (the start runs once; other callers wait for it).
    async fn service(&self) -> Arc<BrowserApp> {
        self.service
            .get_or_init(|| {
                let sessions = self
                    .shared
                    .app
                    .try_state::<Arc<crate::core::Core>>()
                    .and_then(|core| core.context().cloned())
                    .map(|context| Arc::new(sessions::ProfileOptions::new(&context)) as Arc<dyn TabSessionOptions>);
                BrowserApp::start_with(self.config.clone(), Arc::new(Side(self.shared.clone())), sessions)
            })
            .await
            .clone()
    }

    fn app(&self) -> &AppHandle {
        &self.shared.app
    }

    async fn answer(self: &Arc<Self>, sender: &str, channel: &str, payload: Option<&Value>) -> AppResult<Value> {
        let value = payload.unwrap_or(&Value::Null);
        if let Some(joined) = self.shared.joined.get()
            && let Some(answer) = self.joined_answer(joined, sender, channel, value).await
        {
            return answer;
        }
        let done = |_: ()| Value::Null;
        match channel {
            "browser:open" => {
                let input = inputs::parse_open(value)?;
                self.service().await.open(input).await
            }
            "browser:activate" => {
                let tab = inputs::tab_id(value)?;
                self.service().await.activate(&tab).await.map(done)
            }
            "browser:navigate" => {
                let input = inputs::parse_navigate(value)?;
                self.service().await.navigate(input).await.map(done)
            }
            "browser:reload" => {
                let tab = inputs::tab_id(value)?;
                self.service().await.reload(&tab).await.map(done)
            }
            "browser:stop" => {
                let tab = inputs::tab_id(value)?;
                self.service().await.stop(&tab).await.map(done)
            }
            "browser:close" => {
                let tab = inputs::tab_id(value)?;
                self.service().await.close(&tab).await.map(done)
            }
            "browser:take-control" => {
                let tab = inputs::tab_id(value)?;
                self.service().await.take_control(&tab, ControlHolder::Local).await.map(done)
            }
            "browser:release-control" => {
                let tab = inputs::tab_id(value)?;
                self.service().await.release_control(&tab).await;
                Ok(Value::Null)
            }
            "browser:answer-permission" => {
                let answer = inputs::decode_permission_answer(value)?;
                self.service().await.answer_permission(answer).await.map(done)
            }
            "browser:http-sign-in-answer" => {
                let answer = inputs::parse_http_sign_in_answer(value)?;
                self.service().await.answer_http_sign_in(answer).await.map(done)
            }
            "browser:teach-start" => {
                let tab = inputs::tab_id(value)?;
                self.service().await.start_teach(&tab, ControlHolder::Local).await.map(done)
            }
            "browser:teach-stop" => {
                let (tab, save) = inputs::parse_teach_stop(value)?;
                Ok(self.service().await.stop_teach(&tab, &ControlHolder::Local, save).await)
            }
            "browser:list-tabs" => Ok(self.service().await.list_tabs()),
            "browser:get-display-state" => Ok(self.service().await.display_state()),
            "browser:get-control-state" => Ok(self.service().await.control_state()),
            "browser:capture-preview" => {
                let tab = inputs::tab_id(value)?;
                self.service().await.capture_preview(&tab).await
            }
            "browser:set-visible" => {
                let input = inputs::parse_visibility(value)?;
                self.watch(sender);
                self.service().await.set_visible(input).await;
                Ok(Value::Null)
            }
            "browser:start-live-view" => {
                let tab = inputs::tab_id(value)?;
                self.watch(sender);
                self.service().await.start_live_view(&tab, sender).await.map(done)
            }
            "browser:stop-live-view" => {
                self.service().await.stop_live_view(sender).await;
                Ok(Value::Null)
            }
            "browser:send-live-view-input" => {
                let input = inputs::decode_view_input(value)?;
                self.service().await.send_live_view_input(input);
                Ok(Value::Null)
            }
            "browser:drop-live-view-files" => {
                let drop = inputs::decode_live_view_drop(value)?;
                self.service().await.drop_live_view_files(drop).await;
                Ok(Value::Null)
            }
            "browser:local-sign-in-open" => {
                let (tab, address) = inputs::parse_local_sign_in(value)?;
                self.open_local_sign_in(&tab, &address).await
            }
            "browser:local-sign-in-finish" => {
                let (send, check) = inputs::parse_local_sign_in_finish(value)?;
                self.finish_local_sign_in(send, check).await
            }
            "browser:window-open" => {
                let bounds = match payload.filter(|value| !value.is_null()) {
                    Some(value) => Some(inputs::parse_bounds(value)?),
                    None => None,
                };
                if crate::overlays::handles("browser:picture-in-picture-close") {
                    let _ = crate::overlays::call(self.app(), sender, "browser:picture-in-picture-close", &[]).await;
                }
                self.open_window(bounds).await
            }
            "browser:window-close" => {
                self.close_window();
                Ok(Value::Null)
            }
            "browser:window-focus" => {
                self.focus_window();
                Ok(Value::Null)
            }
            "browser:window-dock" => {
                if self.window_sender(sender) {
                    self.close_window();
                    self.window_event(json!({"type": "dock"}));
                }
                Ok(Value::Null)
            }
            "browser:window-model-publish" => {
                if sender != shell::MAIN_LABEL || self.app().get_webview_window(shell::MAIN_LABEL).is_none() {
                    return Err(AppError::new(OWNER_MAIN));
                }
                let model = inputs::parse_window_model(value)?;
                lock(&self.detached).model = Some(model.clone());
                if self.app().get_webview_window(WINDOW_LABEL).is_some() {
                    let _ = self.app().emit_to(WINDOW_LABEL, shell::IPC_EVENT, json!({"channel": WINDOW_MODEL_EVENT, "value": model}));
                }
                Ok(Value::Null)
            }
            "browser:window-model-get" => {
                if !self.window_sender(sender) {
                    return Ok(Value::Null);
                }
                Ok(lock(&self.detached).model.clone().unwrap_or(Value::Null))
            }
            "browser:window-action" => {
                if !self.window_sender(sender) {
                    return Err(AppError::new(OWNER_WINDOW));
                }
                let action = inputs::parse_window_action(value)?;
                self.window_event(json!({"type": "action", "action": action}));
                Ok(Value::Null)
            }
            other => Err(AppError::new(format!("{}{other}", crate::ipc_log::NOT_IMPLEMENTED))),
        }
    }

    /// Watches a window that shows the panel or a live view: its end stops its live view; a new display scale sizes the
    /// panel again.
    fn watch(self: &Arc<Self>, label: &str) {
        if !lock(&self.watched).insert(label.to_owned()) {
            return;
        }
        let Some(window) = self.app().get_webview_window(label) else {
            lock(&self.watched).remove(label);
            return;
        };
        let (browser, label) = (Arc::downgrade(self), label.to_owned());
        window.on_window_event(move |event| {
            let Some(browser) = browser.upgrade() else { return };
            match event {
                WindowEvent::Destroyed => {
                    lock(&browser.watched).remove(&label);
                    lock(&browser.shared.frames).remove(&label);
                    let (browser, owner) = (browser.clone(), label.clone());
                    tauri::async_runtime::spawn(async move {
                        if let Some(joined) = browser.shared.joined.get() {
                            joined.browser().stop_view(Some(&owner)).await;
                        }
                        browser.service().await.stop_live_view(&owner).await;
                    });
                }
                WindowEvent::ScaleFactorChanged { .. } => {
                    if let Some(service) = browser.service.get() {
                        service.view_changed();
                    }
                }
                _ => {}
            }
        });
    }

    fn window_sender(&self, sender: &str) -> bool {
        sender == WINDOW_LABEL && lock(&self.detached).open.is_some() && self.app().get_webview_window(WINDOW_LABEL).is_some()
    }

    /// `browser:window-event` to the main window.
    fn window_event(&self, event: Value) {
        let _ = shell::emit_to_main_window(self.app(), WINDOW_EVENT, event);
    }

    /// `setPictureInPictureWindow`.
    fn picture_in_picture(&self, label: Option<String>) {
        let present = label.is_some();
        *lock(&self.shared.picture_in_picture) = label;
        if let Some(service) = self.service.get() {
            service.picture_in_picture_window(present);
        }
    }

    /// `DetachedBrowserWindow.open`: the open window's bounds, else a new window at the saved bounds (on a display),
    /// else on another display than the main window's, else centred on the main window's display.
    async fn open_window(self: &Arc<Self>, saved: Option<Bounds>) -> AppResult<Value> {
        let app = self.app().clone();
        if let Some(window) = app.get_webview_window(WINDOW_LABEL) {
            return Ok(self.normal_bounds(&window).map_or(Value::Null, rect_json));
        }
        let screens: Vec<Screen> = app.available_monitors().unwrap_or_default().iter().map(Screen::from_monitor).collect();
        let areas: Vec<Bounds> = screens.iter().map(|screen| rect_bounds(screen.work_area)).collect();
        let main = app
            .get_webview_window(shell::MAIN_LABEL)
            .and_then(|window| frame_bounds(&window))
            .map_or(Bounds { x: 0.0, y: 0.0, width: DEFAULT_WIDTH, height: DEFAULT_HEIGHT }, rect_bounds);
        let bounds = detached_window_bounds(saved, main, &areas);
        let (loaded, page) = tokio::sync::oneshot::channel::<()>();
        let loaded = Mutex::new(Some(loaded));
        let caption = crate::title_bar::caption_query();
        let url = WebviewUrl::App(format!("index.html?mode={}&window=browser{caption}", shell::render_mode()).into());
        let builder = crate::title_bar::frame_builder(WebviewWindowBuilder::new(&app, WINDOW_LABEL, url))
            .title(WINDOW_TITLE)
            .position(bounds.x, bounds.y)
            .inner_size(bounds.width, bounds.height)
            .min_inner_size(MIN_WIDTH, MIN_HEIGHT)
            .visible(false)
            .background_color(DARK_BACKGROUND)
            .on_document_title_changed(|window, title| {
                let _ = window.set_title(&title);
            })
            .on_page_load(move |_, payload| {
                if matches!(payload.event(), tauri::webview::PageLoadEvent::Finished)
                    && let Some(loaded) = lock(&loaded).take()
                {
                    let _ = loaded.send(());
                }
            });
        let builder = if shell::test_mode() { builder.focused(false) } else { builder };
        let builder = crate::test_render::builder_options(builder);
        let builder = crate::web_data::apply(&app, builder);
        let builder = crate::features::app_window_builder(builder);
        let window = builder.build().map_err(|error| AppError::new(error.to_string()))?;
        crate::test_render::order_in(&window);
        crate::features::navigation::guard(&window);
        crate::title_bar::watch(&window);
        let rect = Rect::new(bounds.x as i32, bounds.y as i32, bounds.width as i32, bounds.height as i32);
        place_frame(&window, rect);
        follow_appearance(&window);
        let number = {
            let mut detached = lock(&self.detached);
            detached.opened += 1;
            detached.open = Some(detached.opened);
            detached.bounds = Some(rect);
            detached.opened
        };
        self.picture_in_picture(Some(WINDOW_LABEL.to_owned()));
        let browser = Arc::downgrade(self);
        let events = window.clone();
        window.on_window_event(move |event| {
            let Some(browser) = browser.upgrade() else { return };
            match event {
                WindowEvent::Moved(_) | WindowEvent::Resized(_) => {
                    if lock(&browser.detached).open != Some(number) {
                        return;
                    }
                    if let Some(bounds) = browser.normal_bounds(&events) {
                        browser.window_event(json!({"type": "bounds-changed", "bounds": rect_json(bounds)}));
                    }
                }
                WindowEvent::Destroyed => {
                    {
                        let mut detached = lock(&browser.detached);
                        if detached.open != Some(number) {
                            return;
                        }
                        detached.open = None;
                    }
                    browser.picture_in_picture(None);
                    browser.window_event(json!({"type": "hide"}));
                }
                WindowEvent::ThemeChanged(theme) => {
                    let _ = events.set_background_color(Some(background(*theme)));
                }
                _ => {}
            }
        });
        let _ = tokio::time::timeout(PAGE_LOAD_LIMIT, page).await;
        let Some(window) = app.get_webview_window(WINDOW_LABEL).filter(|_| lock(&self.detached).open == Some(number)) else {
            return Ok(rect_json(rect));
        };
        if !shell::test_mode() {
            let _ = window.show();
        }
        Ok(self.normal_bounds(&window).map_or_else(|| rect_json(rect), rect_json))
    }

    /// `getNormalBounds`: the frame of the window, or the last one while it is maximized, full screen or minimized.
    fn normal_bounds(&self, window: &WebviewWindow) -> Option<Rect> {
        let mut detached = lock(&self.detached);
        if let Some(bounds) = window_state::window_bounds(window) {
            detached.bounds = Some(bounds);
        }
        detached.bounds
    }

    /// `DetachedBrowserWindow.close`: the window goes without the `hide` event.
    fn close_window(&self) {
        let Some(window) = self.app().get_webview_window(WINDOW_LABEL) else { return };
        if lock(&self.detached).open.take().is_none() {
            return;
        }
        self.picture_in_picture(None);
        let _ = window.destroy();
    }

    /// `DetachedBrowserWindow.focus` (the test mode never takes the focus).
    fn focus_window(&self) {
        let Some(window) = self.app().get_webview_window(WINDOW_LABEL) else { return };
        if shell::test_mode() {
            return;
        }
        if window.is_minimized().unwrap_or(false) {
            let _ = window.unminimize();
        }
        let _ = window.show();
        let _ = window.set_focus();
    }

    /// The main page left its document or its renderer ended (`#mainPageGone`): the window closes and the model goes.
    fn main_page_gone(&self) {
        self.close_window();
        lock(&self.detached).model = None;
    }
}

fn background(theme: tauri::Theme) -> tauri::window::Color {
    if theme == tauri::Theme::Light { LIGHT_BACKGROUND } else { DARK_BACKGROUND }
}

/// `followAppearance`: the background follows the app's look.
fn follow_appearance(window: &WebviewWindow) {
    if let Ok(theme) = window.theme() {
        let _ = window.set_background_color(Some(background(theme)));
    }
}

fn rect_bounds(rect: Rect) -> Bounds {
    Bounds { x: f64::from(rect.x), y: f64::from(rect.y), width: f64::from(rect.width), height: f64::from(rect.height) }
}

fn rect_json(rect: Rect) -> Value {
    json!({"x": rect.x, "y": rect.y, "width": rect.width, "height": rect.height})
}

/// `getBounds`: the frame of a window in logical points, maximized or not.
fn frame_bounds(window: &WebviewWindow) -> Option<Rect> {
    let position = window.outer_position().ok()?;
    let size = window.outer_size().ok()?;
    let screen = window.current_monitor().ok().flatten().map(|monitor| Screen::from_monitor(&monitor))?;
    let (x, y) = screen.to_logical(f64::from(position.x), f64::from(position.y));
    let length = |value: u32| window_state::js_round(f64::from(value) / screen.scale) as i32;
    Some(Rect::new(window_state::js_round(x) as i32, window_state::js_round(y) as i32, length(size.width), length(size.height)))
}

/// The window's frame (not only its page) at `bounds`, and its minimum frame size, as Electron sizes a window.
fn place_frame(window: &WebviewWindow, bounds: Rect) {
    if !cfg!(target_os = "macos") {
        window_state::place(window, bounds);
    }
    let (Ok(outer), Ok(inner), Ok(scale)) = (window.outer_size(), window.inner_size(), window.scale_factor()) else { return };
    let frame_width = f64::from(outer.width.saturating_sub(inner.width)) / scale;
    let frame_height = f64::from(outer.height.saturating_sub(inner.height)) / scale;
    let _ = window.set_min_size(Some(tauri::LogicalSize::new((MIN_WIDTH - frame_width).max(1.0), (MIN_HEIGHT - frame_height).max(1.0))));
    if cfg!(target_os = "macos") && (frame_width > 0.0 || frame_height > 0.0) {
        let width = (f64::from(bounds.width) - frame_width).max(1.0);
        let height = (f64::from(bounds.height) - frame_height).max(1.0);
        let _ = window.set_size(tauri::LogicalSize::new(width, height));
    }
}

fn intersects(left: &Bounds, right: &Bounds) -> bool {
    left.x < right.x + right.width && left.x + left.width > right.x && left.y < right.y + right.height && left.y + left.height > right.y
}

fn contains_center(area: &Bounds, bounds: &Bounds) -> bool {
    let (x, y) = (bounds.x + bounds.width / 2.0, bounds.y + bounds.height / 2.0);
    x >= area.x && x <= area.x + area.width && y >= area.y && y <= area.y + area.height
}

fn js_round(value: f64) -> f64 {
    window_state::js_round(value)
}

/// `detachedBrowserWindowBounds` (src/main/detached-browser-window-bounds.ts).
pub fn detached_window_bounds(saved: Option<Bounds>, main: Bounds, areas: &[Bounds]) -> Bounds {
    if let Some(saved) = saved
        && let Some(area) = areas.iter().find(|area| intersects(&saved, area))
    {
        let width = area.width.min(MIN_WIDTH.max(saved.width));
        let height = area.height.min(MIN_HEIGHT.max(saved.height));
        return Bounds {
            x: js_round((area.x + area.width - width).min(area.x.max(saved.x))),
            y: js_round((area.y + area.height - height).min(area.y.max(saved.y))),
            width: js_round(width),
            height: js_round(height),
        };
    }
    let main_index = areas.iter().position(|area| contains_center(area, &main)).or(if areas.is_empty() { None } else { Some(0) });
    let main_area = main_index.map_or(main, |index| areas[index]);
    if let Some(other) = areas.iter().enumerate().find(|(index, _)| Some(*index) != main_index).map(|(_, area)| *area) {
        return other;
    }
    let width = main_area.width.min(DEFAULT_WIDTH);
    let height = main_area.height.min(DEFAULT_HEIGHT);
    Bounds {
        x: js_round(main_area.x + (main_area.width - width) / 2.0),
        y: js_round(main_area.y + (main_area.height - height) / 2.0),
        width,
        height,
    }
}

/// Starts the browser service of the app (the browser itself starts with the first tab).
pub fn start(app: &AppHandle, user_data: PathBuf) {
    let downloads = codebot_core::agent_groups::codebot_root(&user_data, crate::features::packaged()).join("Downloads");
    let mut config = AppConfig::new(user_data);
    config.downloads_root = Some(downloads);
    let browser = Arc::new(Browser {
        shared: Arc::new(Shared {
            app: app.clone(),
            frames: Mutex::default(),
            picture_in_picture: Mutex::default(),
            team: std::sync::OnceLock::new(),
            joined: std::sync::OnceLock::new(),
            open_tabs: Mutex::default(),
            user_data: config.user_data.clone(),
        }),
        config,
        service: tokio::sync::OnceCell::new(),
        detached: Mutex::default(),
        watched: Mutex::default(),
        sign_in: Arc::default(),
    });
    app.manage(browser.clone());
    // `options.browser` and `options.browserView` of the Team API: the server's peers see and use this browser.
    if let Some(core) = app.try_state::<Arc<crate::core::Core>>()
        && let Some(context) = core.context()
    {
        let changed = codebot_core::channels::host::install_team_browser(context, Arc::new(team::TeamPort(browser.clone())));
        let _ = browser.shared.team.set(changed);
        let windows = Arc::new(joined::Windows(browser.shared.clone()));
        let _ = browser.shared.joined.set(codebot_core::channels::servers::OpenServerBrowser::new(context, windows));
        sessions::install(context, &browser);
    }
    // The agents' browser tools (`codebot_browser`): the agent host reads the browser from the app services.
    if let Some(core) = app.try_state::<Arc<crate::core::Core>>() {
        core.app_services().install_browser(Arc::new(agents::AgentPort(browser.clone())));
    }
    tauri::async_runtime::spawn(async move {
        browser.service().await;
    });
}

/// How many agent browser calls run now (0 when the browser has not started: nothing runs).
pub(crate) fn running_agent_calls(app: &AppHandle) -> usize {
    let service = browser(app).and_then(|browser| browser.service.get().cloned());
    service.and_then(|service| service.control_state()["sessions"].as_array().map(Vec::len)).unwrap_or(0)
}

/// The live view that the small window of the browser needs: `Some(clipboard)` for a joined server that has one.
pub(crate) async fn picture_in_picture_live_view(app: &AppHandle) -> Option<bool> {
    let browser = browser(app)?;
    let joined = browser.shared.joined.get()?;
    let server = joined.server().await?;
    joined.browser().supports(&server, VIEW).then(|| joined.browser().supports(&server, VIEW_CLIPBOARD))
}

fn browser(app: &AppHandle) -> Option<Arc<Browser>> {
    app.try_state::<Arc<Browser>>().map(|state| state.inner().clone())
}

/// A request of the renderer (`sender`: the webview label). Each request runs as its own task, so the browser's calls
/// start on a fresh worker stack and not on top of the frames of `ipc_invoke` (a debug build overflowed the 2 MiB
/// `tokio-rt-worker` stack at `browser:open`, QA-E2E `tauri-port-4`; see `crates/browser/tests/app_stack.rs`).
pub async fn call(app: &AppHandle, sender: &str, channel: &str, args: &[Value]) -> Result<Value, String> {
    let Some(browser) = browser(app) else {
        return Err(format!("{}{channel}", crate::ipc_log::NOT_IMPLEMENTED));
    };
    let (sender, channel, payload) = (sender.to_owned(), channel.to_owned(), args.first().cloned());
    let task = tauri::async_runtime::spawn(async move { browser.answer(&sender, &channel, payload.as_ref()).await });
    match task.await {
        Ok(answer) => answer.map_err(rejection),
        Err(error) => Err(error.to_string()),
    }
}

/// `services.browser.visible`: the browser panel is shown (false before the service started). For WS's hidden reload
/// (`ws_groups`, the `browser` blocker of `index.ts` 634); unused until that lands.
#[allow(dead_code)]
pub fn visible(app: &AppHandle) -> bool {
    browser(app).and_then(|browser| browser.service.get().cloned()).is_some_and(|service| service.visible())
}

/// The window `label` of the overlays is the Picture in Picture target now, or none is (`setPictureInPictureWindow`).
pub fn set_picture_in_picture_window(app: &AppHandle, label: Option<&str>) {
    if let Some(browser) = browser(app) {
        if label.is_some() {
            browser.close_window();
        }
        browser.picture_in_picture(label.map(str::to_owned));
    }
}

/// A page load of a webview: a new document of the main page ends the detached window (`did-start-navigation`).
pub fn on_page_load(webview: &tauri::Webview, payload: &tauri::webview::PageLoadPayload<'_>) {
    if webview.label() == shell::MAIN_LABEL
        && matches!(payload.event(), tauri::webview::PageLoadEvent::Started)
        && let Some(browser) = browser(webview.app_handle())
    {
        browser.main_page_gone();
    }
}

/// The web content process of a webview ended (`render-process-gone` of the main page).
pub fn renderer_gone(webview: &tauri::Webview) {
    if webview.label() == shell::MAIN_LABEL
        && let Some(browser) = browser(webview.app_handle())
    {
        browser.main_page_gone();
        release_local_control(webview.app_handle());
    }
}

/// `releaseUserControlHeldBy({ kind: "local" })`: the person at this computer closed the window, so the agents get back
/// the tabs that the person controlled.
pub fn release_local_control(app: &AppHandle) {
    let Some(service) = browser(app).and_then(|browser| browser.service.get().cloned()) else { return };
    tauri::async_runtime::spawn(async move {
        service.release_control_where(|_, holder| *holder == ControlHolder::Local).await;
    });
}

/// The quit: the live view stops, the tabs are saved and the browser ends (at most 5 s).
pub fn shutdown(app: &AppHandle) {
    let Some(service) = browser(app).and_then(|browser| browser.service.get().cloned()) else { return };
    tauri::async_runtime::block_on(async move {
        let _ = tokio::time::timeout(Duration::from_secs(5), service.shutdown()).await;
    });
}

/// The live view channel of the calling webview (the shim opens it once per page).
#[tauri::command]
pub fn browser_frames(app: AppHandle, webview: tauri::Webview, channel: Channel<InvokeResponseBody>) -> Result<(), String> {
    let browser = browser(&app).ok_or("The browser is not ready.")?;
    lock(&browser.shared.frames).insert(webview.label().to_owned(), channel);
    browser.watch(webview.label());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(x: f64, y: f64, width: f64, height: f64) -> Bounds {
        Bounds { x, y, width, height }
    }

    #[test]
    fn saved_bounds_stay_on_their_display() {
        let areas = [b(0.0, 25.0, 1440.0, 875.0), b(1440.0, 0.0, 1920.0, 1080.0)];
        let main = b(100.0, 100.0, 1200.0, 800.0);
        assert_eq!(detached_window_bounds(Some(b(1500.4, 10.6, 800.0, 600.0)), main, &areas), b(1500.0, 11.0, 800.0, 600.0));
        assert_eq!(detached_window_bounds(Some(b(1300.0, 800.0, 300.0, 200.0)), main, &areas), b(960.0, 540.0, 480.0, 360.0));
        assert_eq!(detached_window_bounds(Some(b(5000.0, 5000.0, 800.0, 600.0)), main, &areas), b(1440.0, 0.0, 1920.0, 1080.0));
    }

    #[test]
    fn one_display_centres_the_default_size() {
        let areas = [b(0.0, 25.0, 1440.0, 875.0)];
        assert_eq!(detached_window_bounds(None, b(0.0, 0.0, 800.0, 600.0), &areas), b(120.0, 53.0, 1200.0, 820.0));
        assert_eq!(detached_window_bounds(None, b(0.0, 0.0, 800.0, 600.0), &[]), b(0.0, 0.0, 800.0, 600.0));
    }

    #[test]
    fn messages_carry_the_header_and_the_image() {
        let message = live_view_message(&json!({"type": "frame", "tabId": "t"}), &[1, 2, 3]);
        assert_eq!(&message[..4], b"CBF1");
        let length = u32::from_le_bytes([message[4], message[5], message[6], message[7]]) as usize;
        let header: Value = serde_json::from_slice(&message[8..8 + length]).unwrap();
        assert_eq!(header, json!({"type": "frame", "tabId": "t"}));
        assert_eq!(&message[8 + length..], &[1, 2, 3]);
    }

    #[test]
    fn the_windows_get_the_tabs_as_an_agent_event_of_the_contract() {
        let state = json!({ "tabs": [{ "id": "a", "url": "https://example.com/" }], "activeTabId": "a", "visible": true });
        assert_eq!(
            tabs_event(&state),
            json!({ "type": "browser-changed", "tabs": [{ "id": "a", "url": "https://example.com/" }], "activeTabId": "a" })
        );
        assert_eq!(tabs_event(&json!({ "tabs": [], "activeTabId": null })), json!({ "type": "browser-changed", "tabs": [], "activeTabId": null }));
    }

    #[test]
    fn a_closed_tab_is_noticed_once() {
        let mut open = HashSet::new();
        let tabs = |ids: &[&str]| ids.iter().map(|id| json!({ "id": id })).collect::<Vec<_>>();
        assert!(!a_tab_closed(&mut open, &tabs(&["a", "b"])));
        assert!(!a_tab_closed(&mut open, &tabs(&["b", "a", "c"])));
        assert!(a_tab_closed(&mut open, &tabs(&["a", "c"])));
        assert!(!a_tab_closed(&mut open, &tabs(&["a", "c"])));
    }

    #[test]
    fn every_channel_is_one_of_the_contract() {
        for channel in CHANNELS.iter().copied() {
            assert!(crate::contract::endpoint(channel).is_some(), "{channel}");
        }
        assert!(!handles("browser:picture-in-picture-open"));
    }
}
