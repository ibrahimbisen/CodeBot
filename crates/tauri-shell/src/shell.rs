//! Shell-side OS pieces that the `codebot-os` crate leaves to the windowing shell: windows (main, chat) and the app
//! events. The tray, the links (`codebot://`), the second launch and the main window's place and close are in
//! `features` (SHELL-FEAT).
//! Sizes and options mirror `src/main/main-window.ts` (main 1200x820 min 960x640; chat 560x760 min 380x480; macOS
//! hidden title bar with the traffic lights inset 12,13 from `window-buttons.ts`).
use std::collections::{HashMap, VecDeque};
use std::fmt::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use serde_json::{Value, json};
use tauri::ipc::{Channel, InvokeResponseBody, Response};
use tauri::webview::PageLoadEvent;
use tauri::{AppHandle, Emitter, EventTarget, Manager, Runtime, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

pub const MAIN_LABEL: &str = "main";
/// The start of every chat window's label ([`chat_label`]).
pub const CHAT_PREFIX: &str = "chat-";
pub const REMOTE_WINDOW_PREFIX: &str = "remote-window-";
pub const REMOTE_DESKTOP_EVENT: &str = "remote-desktop:event";
pub const PAGE_WINDOW_PREFIX: &str = codebot_core::channels::live_pages::api::surfaces::PAGE_WINDOW_PREFIX;
/// The Tauri event that carries the app's IPC events (`{channel, value}`; `ipcRenderer.on` in `web/src/electron-shim.ts`).
pub const IPC_EVENT: &str = "codebot://ipc";

/// The switch of the shell's test mode.
pub const TEST_MODE_ENV: &str = "CODEBOT_SHELL_TEST";

/// Test mode of the end-to-end harness (`CODEBOT_SHELL_TEST=1`, off by default). The shell can then run on a Mac that
/// is in use and not take the focus: every window is made hidden and unfocused, [`present`] does not show or focus a
/// window, no tray icon is made, on macOS the app has no Dock icon and its start does not take the focus from the
/// active app (`main.rs`: `ActivationPolicy::Accessory` and `activate_ignoring_other_apps(false)`, both given to the
/// event loop before it runs), and the `SPIKE_EVAL_FILE` script runs when the main page has finished loading, again
/// after every later load (not after a fixed 8 s). The script must wait for the app state that it needs itself. With
/// `CODEBOT_SHELL_TEST_RENDER=1` too, the windows render while nobody sees them, and the harness can take snapshots
/// (`test_render`).
pub fn test_mode() -> bool {
    static MODE: OnceLock<bool> = OnceLock::new();
    *MODE.get_or_init(|| test_mode_from(std::env::var(TEST_MODE_ENV).ok().as_deref()))
}

pub const BLANK_PAGE: &str = "about:blank";

/// The switch that lets a development build (`tauri dev`, not packaged) use the system key store: `1` only.
pub const DEV_SYSTEM_KEYCHAIN_ENV: &str = "CODEBOT_DEV_SYSTEM_KEYCHAIN";

/// Whether the process takes the test keys in place of the system key store (the Keychain item "OpenBot Code Safe
/// Storage" of the installed app): in the test mode, and in a development build unless `CODEBOT_DEV_SYSTEM_KEYCHAIN=1`.
/// So a test or development run never shows a Keychain prompt and never reads or makes a real item. A packaged app
/// outside the test mode always uses the system key store.
pub fn uses_test_keys() -> bool {
    static KEYS: OnceLock<bool> = OnceLock::new();
    *KEYS.get_or_init(|| {
        uses_test_keys_from(
            test_mode(),
            crate::features::packaged(),
            std::env::var(DEV_SYSTEM_KEYCHAIN_ENV).ok().as_deref(),
        )
    })
}

/// [`uses_test_keys`] for given values.
pub fn uses_test_keys_from(test_mode: bool, packaged: bool, dev_system_keychain: Option<&str>) -> bool {
    test_mode || (!packaged && dev_system_keychain != Some("1"))
}

/// The values that turn the test mode on: the true values of the app's other switches (`1`, `true`, `on`, `yes`).
pub fn test_mode_from(value: Option<&str>) -> bool {
    value.is_some_and(|value| ["1", "true", "on", "yes"].contains(&value.trim().to_ascii_lowercase().as_str()))
}

/// The `SPIKE_EVAL_FILE` script of the test mode: given out at every finished load of an app page (not `about:`),
/// so that the harness's page driver starts again in a page that was reloaded (the old page's driver is gone; the
/// step server takes the newest poller). Only the test mode gives a script ([`eval_script`]).
pub struct EvalOnLoad(Mutex<Option<PathBuf>>);

impl EvalOnLoad {
    pub fn new(path: Option<PathBuf>) -> Self {
        Self(Mutex::new(path))
    }

    /// The script to run now, if any.
    pub fn take_for(&self, event: PageLoadEvent, url: &tauri::Url) -> Option<PathBuf> {
        self.script_for(matches!(event, PageLoadEvent::Finished), url)
    }

    fn script_for(&self, finished: bool, url: &tauri::Url) -> Option<PathBuf> {
        if !finished || url.scheme() == "about" {
            return None;
        }
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// The page script of the harness: `SPIKE_EVAL_FILE`, and only in the test mode (`test`). Never in a normal run.
pub fn eval_script(test: bool, file: Option<std::ffi::OsString>) -> Option<PathBuf> {
    file.filter(|_| test).map(PathBuf::from)
}

/// Runs the script file in `window` (test hook for measurements, screenshots and the end-to-end harness).
pub fn run_eval_file(window: &WebviewWindow, path: &std::path::Path) {
    match std::fs::read_to_string(path) {
        Ok(code) => {
            if let Err(error) = window.eval(&code) {
                tracing::warn!(%error, "SPIKE_EVAL_FILE did not run");
            }
        }
        Err(error) => tracing::warn!(%error, ?path, "SPIKE_EVAL_FILE cannot be read"),
    }
}

/// The renderer entry mode (`SPIKE_MODE`): chat windows load the same mode as the main window.
pub fn render_mode() -> String {
    std::env::var("SPIKE_MODE").unwrap_or_else(|_| "mock".into())
}

pub(crate) fn builder<'a>(app: &'a AppHandle, label: &str, query: &str) -> WebviewWindowBuilder<'a, tauri::Wry, AppHandle> {
    let caption = crate::title_bar::caption_query();
    let url = WebviewUrl::App(format!("index.html?mode={}{query}{caption}", render_mode()).into());
    let builder = crate::title_bar::frame_builder(WebviewWindowBuilder::new(app, label, url));
    // Test mode: never shown and never focused. The rendering test mode (`test_render`) also turns off the background
    // throttling, and puts the window in the window list after `build`, invisible.
    let builder = if test_mode() { builder.visible(false).focused(false) } else { builder };
    let builder =
        if crate::test_render::stays_hidden(label) { builder } else { crate::test_render::builder_options(builder) };
    // Test mode: the web data store of the data folder (`web_data`).
    let builder = crate::web_data::apply(app, builder);
    // The key input and the context menu of the app windows (`features::app_input`).
    let builder = crate::features::app_window_builder(builder);
    let builder = if cfg!(target_os = "linux") && crate::app_info::draws_on_cpu() {
        builder.initialization_script(crate::app_info::DRAWS_ON_CPU_SCRIPT)
    } else {
        builder
    };
    #[cfg(target_os = "macos")]
    let builder = builder
        .title_bar_style(tauri::TitleBarStyle::Overlay)
        .hidden_title(true)
        .traffic_light_position(tauri::LogicalPosition::new(12.0, 13.0));
    builder
}

pub fn open_main_window(app: &AppHandle) -> tauri::Result<WebviewWindow> {
    if let Some(window) = app.get_webview_window(MAIN_LABEL) {
        present(&window);
        return Ok(window);
    }
    // Its place and size: the saved bounds back on their display, else 1200x820 on the pointer's display (`features`).
    let builder = crate::features::main_window_builder(app, builder(app, MAIN_LABEL, "").title("CodeBot"));
    // Test mode: the `SPIKE_EVAL_FILE` script runs when the main page has finished loading.
    let script = eval_script(test_mode(), std::env::var_os("SPIKE_EVAL_FILE"));
    let builder = match script {
        Some(path) => {
            let pending = EvalOnLoad::new(Some(path));
            builder.on_page_load(move |window, payload| {
                if let Some(path) = pending.take_for(payload.event(), payload.url()) {
                    run_eval_file(&window, &path);
                }
            })
        }
        None => builder,
    };
    // The renderer data of the Electron app, once after the first-run migration (`migration`, off unless
    // CODEBOT_TAURI_MIGRATE=1).
    let builder = match crate::migration::renderer_seed(&crate::user_data_dir(app)) {
        Some(script) => builder.initialization_script(script),
        None => builder,
    };
    let window = builder.build()?;
    crate::test_render::order_in(&window);
    crate::test_render::answer_file_windows(&window);
    crate::features::main_window_built(&window);
    apply_saved_interface_size(app, &window);
    Ok(window)
}

/// True once the app has started (`start` in `main.rs`; the first-run migration runs before it).
pub fn started(app: &AppHandle) -> bool {
    app.try_state::<std::sync::Arc<crate::core::Core>>().is_some()
}

/// Shows and focuses a window, except in the test mode.
fn present(window: &WebviewWindow) {
    if test_mode() {
        return;
    }
    let _ = window.unminimize();
    let _ = window.show();
    let _ = window.set_focus();
}

/// Same key rule as `chatWindowKey` in main-window.ts: one window per server and agent. Returns the window label.
pub fn chat_label(server_id: &str, agent_id: &str) -> String {
    let clean =
        |s: &str| s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect::<String>();
    format!("{CHAT_PREFIX}{}-{}", clean(server_id), clean(agent_id))
}

fn encode(value: &str) -> String {
    value
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

pub fn open_chat_window(app: &AppHandle, server_id: &str, agent_id: &str) -> tauri::Result<()> {
    let label = chat_label(server_id, agent_id);
    if let Some(window) = app.get_webview_window(&label) {
        present(&window);
        return Ok(());
    }
    let query = format!("&window=chat&server={}&agent={}", encode(server_id), encode(agent_id));
    let window = builder(app, &label, &query)
        .title("CodeBot")
        .inner_size(560.0, 760.0)
        .min_inner_size(crate::title_bar::chat_min_width(), 480.0)
        .build()?;
    crate::test_render::order_in(&window);
    crate::test_render::answer_file_windows(&window);
    crate::features::chat_window_built(&window);
    apply_saved_interface_size(app, &window);
    announce_chat_windows(app);
    let handle = app.clone();
    window.on_window_event(move |event| {
        if matches!(event, tauri::WindowEvent::Destroyed) {
            announce_chat_windows(&handle);
        }
    });
    Ok(())
}

/// `[{serverId, agentId}]` of the open chat windows (read back from their URLs).
pub fn chat_window_targets(app: &AppHandle) -> Vec<Value> {
    app.webview_windows()
        .into_iter()
        .filter(|(label, _)| label.starts_with(CHAT_PREFIX))
        .filter_map(|(_, window)| {
            let url = window.url().ok()?;
            let get = |key: &str| url.query_pairs().find(|(k, _)| k == key).map(|(_, v)| v.into_owned());
            Some(json!({ "serverId": get("server")?, "agentId": get("agent")? }))
        })
        .collect()
}

/// Tells the main window which chat windows exist (event `app:chat-windows`, like `announceChatWindows`, which sends it
/// to the main window only).
pub fn announce_chat_windows(app: &AppHandle) {
    let targets = chat_window_targets(app);
    if let Some(core) = app.try_state::<std::sync::Arc<crate::core::Core>>() {
        core.publish_shell_event(codebot_app_services::CHAT_WINDOWS, &json!([targets]));
    }
    let _ = emit_to_main_window(app, "app:chat-windows", json!(targets));
}

pub fn is_app_window(label: &str) -> bool {
    label == MAIN_LABEL || label.starts_with(CHAT_PREFIX) || label.starts_with(REMOTE_WINDOW_PREFIX)
}

pub fn zooms(label: &str) -> bool {
    is_app_window(label) || label.starts_with(PAGE_WINDOW_PREFIX)
}

/// The zoom of an interface size (`interfaceSize.zoomFactor`: the percent of an `app:interface-size-preference` value
/// over 100), or `None` for another value.
pub fn interface_zoom(preference: &Value) -> Option<f64> {
    preference.get("percent").and_then(Value::as_f64).filter(|percent| *percent > 0.0).map(|percent| percent / 100.0)
}

/// `applyInterfaceSize`: the main and chat windows show the app at the zoom of the interface size (Electron's
/// narrower zoom of the main window on tiling Linux desktops, `desktopLayoutZoomFactor`, is not ported).
pub fn apply_interface_size(app: &AppHandle, preference: &Value) {
    let Some(zoom) = interface_zoom(preference) else { return };
    for (label, window) in app.webview_windows() {
        if zooms(&label)
            && let Err(error) = window.set_zoom(zoom)
        {
            tracing::warn!(%error, label, "the interface size was not applied");
        }
    }
}

/// The zoom of the saved interface size for a new app window (Electron sets it when the window loads its page).
pub(crate) fn apply_saved_interface_size(app: &AppHandle, window: &WebviewWindow) {
    let Some(preferences) =
        app.try_state::<std::sync::Arc<crate::core::Core>>().and_then(|core| core.app_preferences())
    else {
        return;
    };
    match preferences.interface_size.get() {
        Ok(preference) => {
            if let Some(zoom) = interface_zoom(&preference).filter(|zoom| *zoom != 1.0)
                && let Err(error) = window.set_zoom(zoom)
            {
                tracing::warn!(%error, "the interface size was not applied");
            }
        }
        Err(error) => tracing::warn!(%error, "the interface size cannot be read"),
    }
}

const EVENT_READ_BYTES: usize = 4 * 1024 * 1024;
const KEPT_EVENTS: usize = 12;

struct AppEvent {
    channel: String,
    value: Value,
    repeated: Option<String>,
}

impl AppEvent {
    fn new(channel: &str, value: Value) -> Self {
        Self { channel: channel.to_owned(), repeated: crate::event_changes::repeated_event(channel, &value), value }
    }

    fn payload(&self) -> Value {
        json!({ "channel": self.channel, "value": self.value })
    }
}

struct PageEvents {
    signal: Channel<InvokeResponseBody>,
    signalled: bool,
    waiting: VecDeque<(u64, Arc<str>)>,
    kept: VecDeque<Arc<AppEvent>>,
}

impl PageEvents {
    fn new(signal: Channel<InvokeResponseBody>) -> Self {
        Self { signal, signalled: false, waiting: VecDeque::new(), kept: VecDeque::new() }
    }

    fn text(&mut self, event: &Arc<AppEvent>, key: &str) -> Arc<str> {
        let last = self.kept.iter().position(|kept| kept.repeated.as_deref() == Some(key));
        let last = last.and_then(|index| self.kept.remove(index));
        self.kept.push_back(Arc::clone(event));
        let dropped = if self.kept.len() > KEPT_EVENTS { self.kept.pop_front() } else { None };
        let dropped = dropped.and_then(|event| event.repeated.clone());
        let message = match last {
            Some(last) => {
                let change = crate::event_changes::changes(&last.value, &event.value);
                json!({ "channel": event.channel, "keep": key, "change": change })
            }
            None => json!({ "channel": event.channel, "keep": key, "value": event.value, "drop": dropped }),
        };
        Arc::from(message.to_string())
    }
}

#[derive(Default)]
struct EventPages {
    sequence: u64,
    pages: HashMap<String, PageEvents>,
}

#[derive(Default)]
pub struct EventChannels(Mutex<EventPages>);

impl EventChannels {
    fn lock(&self) -> MutexGuard<'_, EventPages> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn any(&self, takes: &impl Fn(&str) -> bool, open: &[String]) -> bool {
        let mut state = self.lock();
        let closed: Vec<_> = state.pages.extract_if(|label, _| !open.contains(label)).collect();
        let any = state.pages.keys().any(|label| takes(label));
        drop(state);
        drop(closed);
        any
    }

    fn push(&self, takes: &impl Fn(&str) -> bool, event: &Arc<AppEvent>) -> Vec<String> {
        let whole = event.repeated.is_none().then(|| Arc::<str>::from(event.payload().to_string()));
        let mut state = self.lock();
        state.sequence += 1;
        let sequence = state.sequence;
        let mut sent = Vec::new();
        let mut signals = Vec::new();
        for (label, page) in state.pages.iter_mut().filter(|(label, _)| takes(label)) {
            let text = match (&whole, &event.repeated) {
                (Some(text), _) => Arc::clone(text),
                (None, Some(key)) => page.text(event, key),
                (None, None) => continue,
            };
            page.waiting.push_back((sequence, text));
            if !std::mem::replace(&mut page.signalled, true) {
                signals.push((label.clone(), page.signal.clone()));
            }
            sent.push(label.clone());
        }
        drop(state);
        for (label, signal) in signals {
            if signal.send(InvokeResponseBody::Json("null".into())).is_err() {
                let gone = self.lock().pages.remove(&label);
                drop(gone);
                sent.retain(|done| *done != label);
            }
        }
        sent
    }

    fn read(&self, label: &str, after: u64, whole: bool) -> String {
        let mut state = self.lock();
        let Some(page) = state.pages.get_mut(label) else { return "[]".into() };
        if whole {
            page.kept.clear();
        }
        while page.waiting.front().is_some_and(|(sequence, _)| *sequence <= after) {
            page.waiting.pop_front();
        }
        page.signalled = !page.waiting.is_empty();
        let mut size = 0;
        let events: Vec<_> = page
            .waiting
            .iter()
            .take_while(|(_, text)| {
                let fits = size == 0 || size + text.len() <= EVENT_READ_BYTES;
                size += text.len();
                fits
            })
            .cloned()
            .collect();
        drop(state);
        let mut answer = String::with_capacity(size.min(EVENT_READ_BYTES) + 64);
        answer.push('[');
        for (index, (sequence, text)) in events.iter().enumerate() {
            let comma = if index == 0 { "" } else { "," };
            let _ = write!(answer, "{comma}{{\"sequence\":{sequence},\"event\":{text}}}");
        }
        answer.push(']');
        answer
    }
}

#[tauri::command]
pub fn app_events(
    channels: tauri::State<'_, EventChannels>,
    webview: tauri::Webview,
    channel: Channel<InvokeResponseBody>,
) {
    let page = PageEvents::new(channel);
    let previous = channels.lock().pages.insert(webview.label().to_owned(), page);
    drop(previous);
}

#[tauri::command(async)]
pub fn app_events_read(
    channels: tauri::State<'_, EventChannels>,
    webview: tauri::Webview,
    after: u64,
    whole: Option<bool>,
) -> Response {
    Response::new(channels.read(webview.label(), after, whole.unwrap_or(false)))
}

fn target_label(target: &EventTarget) -> Option<&str> {
    match target {
        EventTarget::AnyLabel { label }
        | EventTarget::Window { label }
        | EventTarget::Webview { label }
        | EventTarget::WebviewWindow { label } => Some(label),
        _ => None,
    }
}

fn send_event<R: Runtime>(
    app: &(impl Emitter<R> + Manager<R>),
    channel: &str,
    value: Value,
    takes: impl Fn(&str) -> bool,
) -> tauri::Result<()> {
    let event = Arc::new(AppEvent::new(channel, value));
    let open: Vec<String> = app.webviews().into_keys().collect();
    let mut sent = Vec::new();
    if let Some(channels) = app.try_state::<EventChannels>()
        && channels.any(&takes, &open)
    {
        sent = channels.push(&takes, &event);
    }
    let waits = |label: &str| takes(label) && !sent.iter().any(|done| done == label);
    if !open.iter().any(|label| waits(label)) {
        return Ok(());
    }
    app.emit_filter(IPC_EVENT, event.payload(), |target| target_label(target).is_some_and(waits))
}

/// Sends the app event `channel` to the main window and the chat windows ([`is_app_window`]).
pub fn emit_to_app_windows<R: Runtime>(
    app: &(impl Emitter<R> + Manager<R>),
    channel: &str,
    value: Value,
) -> tauri::Result<()> {
    send_event(app, channel, value, is_app_window)
}

/// The preference events that `src/main/index.ts` sends to every window (`BrowserWindow.getAllWindows()`), the
/// overlay windows too: the island, the dock and Picture in Picture follow the language, the logo color and the
/// appearance. A test reads the list from `index.ts`.
pub const ALL_WINDOW_EVENTS: [&str; 6] = [
    "app:approval-automation",
    "app:agent-memory-limit",
    "app:language-preference",
    "app:logo-color-preference",
    "app:appearance-preference",
    "app:interface-size-preference",
];

/// Sends the app event `channel` to every window.
pub fn emit_to_all_windows<R: Runtime>(
    app: &(impl Emitter<R> + Manager<R>),
    channel: &str,
    value: Value,
) -> tauri::Result<()> {
    send_event(app, channel, value, |_| true)
}

/// `setWindowAppearance` (`src/main/window-appearance.ts`): the system look of the app's windows (`nativeTheme.
/// themeSource`) follows the appearance only with the window glass on (the scheme of the shown palette, else the
/// appearance); else it follows the system. `None` for a value that is not an appearance preference.
pub fn native_theme(preference: &Value) -> Option<Option<tauri::Theme>> {
    let appearance = preference.get("appearance")?.as_str()?;
    if preference.get("transparentWindow") != Some(&Value::Bool(true)) {
        return Some(None);
    }
    let shown = preference.get("palette").and_then(Value::as_str);
    let scheme = preference
        .get("palettes")
        .and_then(Value::as_array)
        .and_then(|palettes| {
            palettes.iter().find(|palette| shown.is_some() && palette.get("id").and_then(Value::as_str) == shown)
        })
        .and_then(|palette| palette.get("scheme"))
        .and_then(Value::as_str)
        .unwrap_or(appearance);
    Some(match scheme {
        "light" => Some(tauri::Theme::Light),
        "dark" => Some(tauri::Theme::Dark),
        _ => None,
    })
}

/// Applies [`native_theme`] to the app.
pub fn apply_appearance(app: &AppHandle, preference: &Value) {
    if let Some(theme) = native_theme(preference) {
        app.set_theme(theme);
    }
}

/// Sends the app event `channel` to the main window only.
pub fn emit_to_main_window<R: Runtime>(
    app: &(impl Emitter<R> + Manager<R>),
    channel: &str,
    value: Value,
) -> tauri::Result<()> {
    send_event(app, channel, value, |label| label == MAIN_LABEL)
}

pub fn emit_to_remote_desktop_windows<R: Runtime>(
    app: &(impl Emitter<R> + Manager<R>),
    channel: &str,
    value: Value,
) -> tauri::Result<()> {
    send_event(app, channel, value, |label| label == MAIN_LABEL || label.starts_with(REMOTE_WINDOW_PREFIX))
}

/// Sends an app event to one window (`sendToRenderer(window, ...)` of Electron).
pub fn emit_to_window<R: Runtime>(
    app: &(impl Emitter<R> + Manager<R>),
    label: &str,
    channel: &str,
    value: Value,
) -> tauri::Result<()> {
    send_event(app, channel, value, |window| window == label)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_preference_events_go_to_every_window_as_in_electron() {
        let index = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../src/main/index.ts")).unwrap();
        let endpoints = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../packages/contracts/src/ipc-endpoints.ts"
        ))
        .unwrap();
        let mut all_windows = Vec::new();
        for (line_number, line) in index.lines().enumerate() {
            let Some(name) = line.split("IPC_ENDPOINTS.app.").nth(1).and_then(|rest| rest.split(',').next()) else {
                continue;
            };
            let previous = index.lines().nth(line_number - 1).unwrap();
            if !(line.contains("sendToRenderer(window,") && previous.contains("BrowserWindow.getAllWindows()")) {
                continue;
            }
            let declaration =
                endpoints.lines().find(|entry| entry.trim_start().starts_with(&format!("{name}: event<"))).unwrap();
            let channel = declaration.rsplit("(\"").next().unwrap().split('"').next().unwrap();
            all_windows.push(channel.to_owned());
        }
        all_windows.sort();
        let mut ours = ALL_WINDOW_EVENTS.map(str::to_owned).to_vec();
        ours.sort();
        assert_eq!(all_windows, ours);
    }

    #[test]
    fn the_native_theme_follows_the_appearance_only_with_the_glass() {
        let palettes = json!([
            { "id": "night", "scheme": "dark" },
            { "id": "day", "scheme": "light" },
        ]);
        let preference = |appearance: &str, glass: bool, palette: Value| json!({ "appearance": appearance, "transparentWindow": glass, "palette": palette, "palettes": palettes });
        assert_eq!(native_theme(&preference("dark", false, json!("night"))), Some(None));
        assert_eq!(native_theme(&preference("dark", true, Value::Null)), Some(Some(tauri::Theme::Dark)));
        assert_eq!(native_theme(&preference("light", true, Value::Null)), Some(Some(tauri::Theme::Light)));
        assert_eq!(native_theme(&preference("system", true, Value::Null)), Some(None));
        assert_eq!(native_theme(&preference("dark", true, json!("day"))), Some(Some(tauri::Theme::Light)));
        assert_eq!(native_theme(&preference("system", true, json!("night"))), Some(Some(tauri::Theme::Dark)));
        assert_eq!(native_theme(&preference("light", true, json!("gone"))), Some(Some(tauri::Theme::Light)));
        assert_eq!(native_theme(&json!({ "percent": 100 })), None);
        let source =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../src/main/window-appearance.ts"))
                .unwrap();
        assert!(
            source.contains("const appearance = selectedThemePalette(preference)?.scheme ?? preference.appearance;")
        );
        assert!(source.contains("nativeTheme.themeSource = preference.transparentWindow ? appearance : \"system\";"));
    }

    #[test]
    fn the_zoom_of_an_interface_size_is_its_percent_over_100() {
        assert_eq!(interface_zoom(&json!({ "percent": 125 })), Some(1.25));
        assert_eq!(interface_zoom(&json!({ "percent": 67 })), Some(0.67));
        assert_eq!(interface_zoom(&json!({ "percent": 0 })), None);
        assert_eq!(interface_zoom(&json!({ "size": 100 })), None);
        let source =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../src/main/interface-size-service.ts"))
                .unwrap();
        assert!(source.contains("return this.#preference.percent / 100;"));
    }

    #[test]
    fn the_test_mode_is_off_unless_switched_on() {
        assert!(!test_mode_from(None));
        for off in ["", "0", "false", "no", "off", "2"] {
            assert!(!test_mode_from(Some(off)), "{off:?}");
        }
        for on in ["1", "true", "TRUE", " yes ", "on"] {
            assert!(test_mode_from(Some(on)), "{on:?}");
        }
    }

    #[test]
    fn the_test_script_runs_on_each_finished_load_of_the_app_page() {
        let page = tauri::Url::parse("tauri://localhost/index.html?mode=mock").unwrap();
        let blank = tauri::Url::parse("about:blank").unwrap();
        let script = PathBuf::from("/tmp/eval.js");
        let hook = EvalOnLoad::new(Some(script.clone()));
        assert_eq!(hook.take_for(PageLoadEvent::Started, &page), None);
        assert_eq!(hook.take_for(PageLoadEvent::Finished, &blank), None);
        assert_eq!(hook.take_for(PageLoadEvent::Finished, &page), Some(script.clone()));
        assert_eq!(hook.take_for(PageLoadEvent::Started, &page), None);
        assert_eq!(hook.take_for(PageLoadEvent::Finished, &page), Some(script), "a reload runs it again");
        assert_eq!(EvalOnLoad::new(None).take_for(PageLoadEvent::Finished, &page), None);
    }

    /// App events go to the main and chat windows only, as Electron's `appWindows()`. Tauri checks the target of each
    /// listener, and the shim listens with its own webview label (`{ target: label }`, `EventTarget::AnyLabel`), so
    /// that target must pass for the main and chat windows and fail for the island, dock and Picture in Picture.
    #[test]
    fn app_events_reach_the_main_and_chat_windows_only() {
        let chat = chat_label("local", "agent 1");
        assert_eq!(chat, "chat-local-agent_1");
        for label in [MAIN_LABEL, chat.as_str()] {
            assert!(is_app_window(label), "{label}");
            for target in [
                EventTarget::AnyLabel { label: label.into() },
                EventTarget::Window { label: label.into() },
                EventTarget::Webview { label: label.into() },
                EventTarget::WebviewWindow { label: label.into() },
            ] {
                assert!(target_label(&target).is_some_and(is_app_window), "{target:?}");
            }
        }
        for label in ["island-1-0", "dock-1-0", "pip-1", "mainframe", "chat", ""] {
            assert!(!is_app_window(label), "{label}");
            assert!(!target_label(&EventTarget::AnyLabel { label: label.into() }).is_some_and(is_app_window), "{label}");
            assert!(!target_label(&EventTarget::WebviewWindow { label: label.into() }).is_some_and(is_app_window), "{label}");
        }
        assert!(target_label(&EventTarget::App).is_none());
    }
}

#[cfg(test)]
mod eval_tests {
    use super::*;

    #[test]
    fn only_a_packaged_app_outside_the_test_mode_uses_the_system_key_store() {
        assert!(!uses_test_keys_from(false, true, None));
        assert!(!uses_test_keys_from(false, true, Some("0")));
        assert!(uses_test_keys_from(true, true, None));
        assert!(uses_test_keys_from(true, false, Some("1")));
        assert!(uses_test_keys_from(false, false, None));
        assert!(uses_test_keys_from(false, false, Some("true")));
        assert!(!uses_test_keys_from(false, false, Some("1")));
    }

    #[test]
    fn the_page_script_is_off_without_the_test_mode() {
        let file = Some(std::ffi::OsString::from("/tmp/steps.js"));
        assert_eq!(eval_script(false, file.clone()), None);
        assert_eq!(eval_script(true, file), Some(PathBuf::from("/tmp/steps.js")));
        assert_eq!(eval_script(true, None), None);
        assert!(!test_mode_from(None));
        assert!(!test_mode_from(Some("0")));
    }

    #[test]
    fn the_page_script_runs_at_every_finished_app_load() {
        let pending = EvalOnLoad::new(Some(PathBuf::from("steps.js")));
        let app: tauri::Url = "tauri://localhost/index.html?mode=app".parse().unwrap();
        let blank: tauri::Url = "about:blank".parse().unwrap();
        assert_eq!(pending.script_for(false, &app), None);
        assert_eq!(pending.script_for(true, &blank), None);
        assert_eq!(pending.script_for(true, &app), Some(PathBuf::from("steps.js")));
        assert_eq!(pending.script_for(true, &app), Some(PathBuf::from("steps.js")));
        assert_eq!(EvalOnLoad::new(None).script_for(true, &app), None);
    }
}
