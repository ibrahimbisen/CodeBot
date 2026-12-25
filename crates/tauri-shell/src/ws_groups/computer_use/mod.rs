//! The window part of the `computerUse` group (owner WS-B; `computer-use-handlers.ts` and
//! `ComputerUsePermissionHelpWindowController`): the permission help window, the application it shows, and the
//! System Settings panes. `computer-use:get-state` is the core's (`codebot_core::channels::computer_use`); these
//! requests need the calling window, so they are here.
//!
//! The help window is `createComputerUsePermissionHelpWindow` (`main-window.ts`): 340x322 at the top right of the
//! work area of the display under the pointer, hidden until its page has loaded, fixed size, always on top, not in
//! the task bar, with the inset traffic lights on macOS. A generation number drops a stale `show` (a `close` or a
//! newer `show` while the page loads), as the controller does.
//!
//! The highlight (`computer-use:highlight-placement` to its overlay windows) is `highlight.rs`.
//!
//! The test mode (`CODEBOT_SHELL_TEST`) opens no System Settings pane (`Links::open_external` logs it), reveals no
//! file, and keeps the help window hidden; each prints a `[shell-effect]` line instead.
mod app_bundle;
mod drag;
mod highlight;

use crate::shell;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use tokio::sync::oneshot;

pub const OPEN_PERMISSION_PANE: &str = "computer-use:open-permission-pane";
pub const CLOSE_PERMISSION_HELP: &str = "computer-use:close-permission-help";
pub const GET_PERMISSION_APP: &str = "computer-use:get-permission-app";
pub const START_PERMISSION_APP_DRAG: &str = "computer-use:start-permission-app-drag";
pub const REVEAL_PERMISSION_APP: &str = "computer-use:reveal-permission-app";

/// The label of the help window.
pub const HELP_LABEL: &str = "computer-use-permission-help";
/// `translate("window.computerUsePermissionTitle")` (English is the catalog's only language).
const HELP_TITLE: &str = "Turn on Computer Use";
const HELP_WIDTH: f64 = 340.0;
const HELP_HEIGHT: f64 = 322.0;
/// The gap to the right edge and the top of the work area.
const HELP_RIGHT: f64 = 16.0;
const HELP_TOP: f64 = 52.0;
/// `MAIN_WINDOW_DARK_BACKGROUND` and `LIGHT_WINDOW_BACKGROUND` (`windowBackgroundColor`; no theme palette yet).
const DARK_BACKGROUND: tauri::window::Color = tauri::window::Color(0x0b, 0x0d, 0x0e, 0xff);
const LIGHT_BACKGROUND: tauri::window::Color = tauri::window::Color(0xf5, 0xf5, 0xf6, 0xff);
/// How long `show` waits for the page (Electron awaits `loadURL`, which fails when the window goes).
const PAGE_LOAD_LIMIT: Duration = Duration::from_secs(30);

const TEXT_UNKNOWN_PERMISSION: &str = "Unknown macOS permission.";
const TEXT_SHOW_FAILED: &str = "The Computer Use permission steps could not be shown.";
/// `error.computerUse.noAppToShow`.
const TEXT_NO_APP_TO_SHOW: &str = "This build of CodeBot has no application to show.";
const TEXT_HELP_CLOSED: &str = "The permission help window closed before its page loaded.";

/// `MacPermissionId` and `MAC_PERMISSION_URLS`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Permission {
    ScreenRecording,
    Accessibility,
}

impl Permission {
    /// `parseMacPermission`.
    pub fn parse(value: &Value) -> Result<Self, String> {
        match value.as_str() {
            Some("screen-recording") => Ok(Self::ScreenRecording),
            Some("accessibility") => Ok(Self::Accessibility),
            _ => Err(TEXT_UNKNOWN_PERMISSION.to_owned()),
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::ScreenRecording => "screen-recording",
            Self::Accessibility => "accessibility",
        }
    }

    pub fn settings_url(self) -> &'static str {
        match self {
            Self::ScreenRecording => {
                "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?Privacy_ScreenCapture"
            }
            Self::Accessibility => {
                "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?Privacy_Accessibility"
            }
        }
    }
}

/// The controller's state (one per process, as the one help window).
#[derive(Default)]
struct Help {
    generation: u64,
    /// `#sunshineAppPath`: the application of the remote desktop setup, for the help window's own requests.
    sunshine: Option<PathBuf>,
    /// The waiter of the page that loads now.
    loaded: Option<oneshot::Sender<()>>,
}

static HELP: Mutex<Help> = Mutex::new(Help { generation: 0, sunshine: None, loaded: None });

fn help() -> MutexGuard<'static, Help> {
    HELP.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Starts the highlight controller (`highlight.rs`).
pub fn start(app: &AppHandle) {
    highlight::start(app);
}

/// Answers a request of this group for the web view `label`.
pub async fn call(app: &AppHandle, label: &str, channel: &str, first: &Value) -> Result<Value, String> {
    match channel {
        OPEN_PERMISSION_PANE => open_permission_pane(app, first).await,
        CLOSE_PERMISSION_HELP => {
            close(app);
            Ok(Value::Null)
        }
        GET_PERMISSION_APP => Ok(permission_app(app, label).await),
        START_PERMISSION_APP_DRAG => start_drag(app, label).await.map(|()| Value::Null),
        REVEAL_PERMISSION_APP => reveal(app, label).await.map(|()| Value::Null),
        _ => Err(format!("{}{channel}", crate::ipc_log::NOT_IMPLEMENTED)),
    }
}

/// `openPermissionPane`: the System Settings pane (a failure fails the request), then the help window (a failure
/// is only logged), then the state.
async fn open_permission_pane(app: &AppHandle, payload: &Value) -> Result<Value, String> {
    let permission = Permission::parse(payload)?;
    let links = app
        .try_state::<Arc<crate::links::Links>>()
        .map(|links| Arc::clone(&links))
        .ok_or_else(|| "The link opener is not ready.".to_owned())?;
    let url = permission.settings_url();
    tauri::async_runtime::spawn_blocking(move || links.open_external(url)).await.map_err(|e| e.to_string())??;
    if let Err(cause) = show(app, permission, None).await {
        tracing::warn!(target: "computer-use", cause = %cause, "{TEXT_SHOW_FAILED}");
    }
    state(app).await
}

/// `cuaDriver.state()`, through the core.
async fn state(app: &AppHandle) -> Result<Value, String> {
    let core =
        app.try_state::<Arc<crate::core::Core>>().map(|core| Arc::clone(&core)).ok_or("The core is not ready.")?;
    core.request("computer-use:get-state", Value::Null).await.map_err(crate::contract::rejection)
}

/// `show(permission, sunshineAppPath?)`: loads the page for `permission` in the help window (made when missing) and
/// shows it, unless a `close` or a newer `show` came meanwhile. The remote desktop setup passes the Sunshine app.
pub async fn show(app: &AppHandle, permission: Permission, sunshine: Option<PathBuf>) -> Result<(), String> {
    let (sender, receiver) = oneshot::channel();
    let generation = {
        let mut help = help();
        help.generation += 1;
        help.sunshine = sunshine.clone();
        help.loaded = Some(sender);
        help.generation
    };
    let page = help_page(permission, sunshine.is_some());
    match app.get_webview_window(HELP_LABEL) {
        Some(window) => {
            let url = window.url().map_err(|e| e.to_string())?.join(&page).map_err(|e| e.to_string())?;
            window.navigate(url).map_err(|e| e.to_string())?;
        }
        None => {
            create_window(app, &page)?;
        }
    }
    match tokio::time::timeout(PAGE_LOAD_LIMIT, receiver).await {
        Ok(Ok(())) => {}
        Ok(Err(_)) => return Err(TEXT_HELP_CLOSED.to_owned()),
        Err(_) => return Err(format!("The permission help page took more than {} s.", PAGE_LOAD_LIMIT.as_secs())),
    }
    if help().generation != generation {
        return Ok(());
    }
    let Some(window) = app.get_webview_window(HELP_LABEL) else { return Ok(()) };
    if shell::test_mode() {
        eprintln!("[shell-effect] {}", json!({ "effect": "show-window", "label": HELP_LABEL }));
        return Ok(());
    }
    window.show().map_err(|e| e.to_string())
}

/// `close()`: drops any `show` that loads, and closes the window.
pub fn close(app: &AppHandle) {
    forget();
    if let Some(window) = app.get_webview_window(HELP_LABEL) {
        let _ = window.close();
    }
}

/// The state part of `close`: a new generation, no Sunshine app, no waiting page.
fn forget() {
    let mut help = help();
    help.generation += 1;
    help.sunshine = None;
    help.loaded = None;
}

/// `loadComputerUsePermissionHelpRenderer`'s page, under the shell's render mode.
fn help_page(permission: Permission, sunshine: bool) -> String {
    let application = if sunshine { "&application=sunshine" } else { "" };
    format!(
        "index.html?mode={}&surface=computer-use-permission-help&permission={}{application}",
        shell::render_mode(),
        permission.id()
    )
}

fn create_window(app: &AppHandle, page: &str) -> Result<WebviewWindow, String> {
    let builder = WebviewWindowBuilder::new(app, HELP_LABEL, WebviewUrl::App(page.into()))
        .title(HELP_TITLE)
        .inner_size(HELP_WIDTH, HELP_HEIGHT)
        .visible(false)
        .resizable(false)
        .minimizable(false)
        .maximizable(false)
        .skip_taskbar(true)
        .always_on_top(true)
        .background_color(DARK_BACKGROUND)
        .on_page_load(|_, payload| {
            if matches!(payload.event(), tauri::webview::PageLoadEvent::Finished)
                && let Some(loaded) = help().loaded.take()
            {
                let _ = loaded.send(());
            }
        });
    let builder = if shell::test_mode() { builder.focused(false) } else { builder };
    let builder = crate::test_render::builder_options(builder);
    let builder = crate::web_data::apply(app, builder);
    let builder = crate::features::app_window_builder(builder);
    #[cfg(target_os = "macos")]
    let builder = builder
        .title_bar_style(tauri::TitleBarStyle::Overlay)
        .hidden_title(true)
        .traffic_light_position(tauri::LogicalPosition::new(12.0, 13.0));
    let window = builder.build().map_err(|e| e.to_string())?;
    crate::test_render::order_in(&window);
    crate::features::navigation::guard(&window);
    if let Some((x, y)) = pointer_work_area(app).map(|(area, scale)| help_origin(area, scale)) {
        let _ = window.set_position(tauri::PhysicalPosition::new(x, y));
    }
    if let Ok(theme) = window.theme() {
        let _ = window.set_background_color(Some(background(theme)));
    }
    let themed = window.clone();
    window.on_window_event(move |event| match event {
        // `followAppearance`.
        tauri::WindowEvent::ThemeChanged(theme) => {
            let _ = themed.set_background_color(Some(background(*theme)));
        }
        // `loadURL` fails when the window goes: the waiting `show` ends.
        tauri::WindowEvent::Destroyed => {
            help().loaded = None;
        }
        _ => {}
    });
    Ok(window)
}

fn background(theme: tauri::Theme) -> tauri::window::Color {
    if theme == tauri::Theme::Light { LIGHT_BACKGROUND } else { DARK_BACKGROUND }
}

/// A rectangle in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Area {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// `screen.getDisplayNearestPoint(screen.getCursorScreenPoint()).workArea` in physical pixels, and its scale.
fn pointer_work_area(app: &AppHandle) -> Option<(Area, f64)> {
    let pointer = app.cursor_position().ok();
    let monitor = pointer
        .and_then(|point| app.monitor_from_point(point.x, point.y).ok().flatten())
        .or_else(|| app.primary_monitor().ok().flatten())?;
    let work = monitor.work_area();
    let area = Area { x: work.position.x, y: work.position.y, width: work.size.width, height: work.size.height };
    Some((area, monitor.scale_factor()))
}

/// `x: workArea.x + workArea.width - width - 16, y: workArea.y + 52`, with Electron's points as `scale` pixels.
pub fn help_origin(area: Area, scale: f64) -> (i32, i32) {
    let points = |value: f64| (value * scale).round() as i32;
    (area.x + area.width as i32 - points(HELP_WIDTH + HELP_RIGHT), area.y + points(HELP_TOP))
}

/// `#bundlePath(senderId)`: the Sunshine app for the help window's own requests while the setup shows it, else the
/// running app's bundle.
fn bundle_path_for(label: &str) -> Option<PathBuf> {
    let sunshine = if label == HELP_LABEL { help().sunshine.clone() } else { None };
    sunshine.or_else(|| {
        let executable = std::env::current_exe().ok()?;
        app_bundle::bundle_path(&executable, cfg!(target_os = "macos"))
    })
}

/// `permissionApp(senderId)`: `{ name, iconDataUrl }` of the application, `null` when there is none.
async fn permission_app(app: &AppHandle, label: &str) -> Value {
    let Some(path) = bundle_path_for(label) else { return Value::Null };
    let name = app_bundle::bundle_name(&path);
    let fallback = app.default_window_icon().map(|icon| app_bundle::Rgba {
        width: icon.width(),
        height: icon.height(),
        pixels: icon.rgba().to_vec(),
    });
    let icon = tauri::async_runtime::spawn_blocking(move || bundle_icon(&path, fallback)).await.ok().flatten();
    json!({ "name": name, "iconDataUrl": icon.map(|icon| app_bundle::data_url(&icon)) })
}

/// `bundleIcon(path)`: the bundle's `.icns` picture at 32x32, else the app icon at 32x32.
fn bundle_icon(path: &std::path::Path, fallback: Option<app_bundle::Rgba>) -> Option<app_bundle::Rgba> {
    let resources = path.join("Contents").join("Resources");
    let from_icns = app_bundle::icon_name(path, &app_bundle::resource_names(path))
        .and_then(|name| std::fs::read(resources.join(name)).ok())
        .and_then(|data| app_bundle::icns_icon(&data, &decode_png));
    from_icns.or_else(|| {
        let icon = fallback.filter(|icon| icon.width > 0 && icon.height > 0)?;
        Some(app_bundle::shrink(&icon, app_bundle::ICON_SIZE, app_bundle::ICON_SIZE))
    })
}

fn decode_png(bytes: &[u8]) -> Option<app_bundle::Rgba> {
    let image = tauri::image::Image::from_bytes(bytes).ok()?;
    Some(app_bundle::Rgba { width: image.width(), height: image.height(), pixels: image.rgba().to_vec() })
}

/// `startDrag(sender)`: the checks, the icon (read off the main thread), the generation check, then the drag.
async fn start_drag(app: &AppHandle, label: &str) -> Result<(), String> {
    let path = drag::plan(label, bundle_path_for(label))?;
    let started = help().generation;
    let fallback = app.default_window_icon().map(|icon| app_bundle::Rgba {
        width: icon.width(),
        height: icon.height(),
        pixels: icon.rgba().to_vec(),
    });
    let icon_path = path.clone();
    let icon = tauri::async_runtime::spawn_blocking(move || bundle_icon(&icon_path, fallback))
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| drag::TEXT_NO_APP_TO_DRAG.to_owned())?;
    let window = app.get_webview_window(label);
    drag::still_current(started, help().generation, window.is_some())?;
    let Some(window) = window else { return Err(drag::TEXT_HELP_WINDOW_CHANGED.to_owned()) };
    if shell::test_mode() {
        eprintln!("[shell-effect] {}", json!({ "effect": "start-drag" }));
        return Ok(());
    }
    drag::start(app, &window, &path, &icon)
}

/// `reveal(senderId)`: shows the application in Finder.
async fn reveal(app: &AppHandle, label: &str) -> Result<(), String> {
    let path = bundle_path_for(label).ok_or(TEXT_NO_APP_TO_SHOW)?;
    if shell::test_mode() {
        eprintln!("[shell-effect] {}", json!({ "effect": "show-item-in-folder" }));
        return Ok(());
    }
    use tauri_plugin_opener::OpenerExt;
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || app.opener().reveal_item_in_dir(path).map_err(|e| e.to_string()))
        .await
        .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permissions_parse_as_parse_mac_permission() {
        assert_eq!(Permission::parse(&json!("screen-recording")), Ok(Permission::ScreenRecording));
        assert_eq!(Permission::parse(&json!("accessibility")), Ok(Permission::Accessibility));
        for bad in [json!("camera"), json!(null), json!(1), json!(["accessibility"]), json!("Accessibility")] {
            assert_eq!(Permission::parse(&bad), Err("Unknown macOS permission.".to_owned()));
        }
    }

    #[test]
    fn settings_urls_match_mac_permission_urls() {
        let source = include_str!("../../../../../src/main/mac-permission-urls.ts");
        for permission in [Permission::ScreenRecording, Permission::Accessibility] {
            assert!(source.contains(&format!("\"{}\"", permission.settings_url())), "{permission:?}");
        }
    }

    #[test]
    fn texts_match_the_catalog() {
        let catalog = include_str!("../../../../../packages/i18n/src/messages/en/error/computerUse.ts");
        assert!(catalog.contains(&format!("\"error.computerUse.noAppToShow\": \"{TEXT_NO_APP_TO_SHOW}\"")));
        let window = include_str!("../../../../../packages/i18n/src/messages/en/window.ts");
        assert!(window.contains(&format!("\"window.computerUsePermissionTitle\": \"{HELP_TITLE}\"")));
        let handlers = include_str!("../../../../../src/main/ipc/computer-use-handlers.ts");
        assert!(handlers.contains(TEXT_SHOW_FAILED));
        let inputs = include_str!("../../../../../src/main/ipc/app-inputs.ts");
        assert!(inputs.contains(TEXT_UNKNOWN_PERMISSION));
    }

    #[test]
    fn help_page_carries_the_surface_and_permission() {
        let page = help_page(Permission::Accessibility, false);
        assert!(page.starts_with("index.html?mode="));
        assert!(page.ends_with("&surface=computer-use-permission-help&permission=accessibility"));
        let setup = help_page(Permission::ScreenRecording, true);
        assert!(setup.ends_with("&permission=screen-recording&application=sunshine"));
    }

    #[test]
    fn the_app_page_knows_the_small_windows_and_they_may_hear_events() {
        let page = include_str!("../../../web/src/overlays/surface.ts");
        let surfaces = page.split("OVERLAY_SURFACES = [").nth(1).and_then(|rest| rest.split(']').next()).unwrap();
        for query in [
            help_page(Permission::Accessibility, false),
            highlight::page(),
            crate::overlays::pip::PictureInPicture::query(None),
        ] {
            let surface = query.split("&surface=").nth(1).and_then(|rest| rest.split('&').next()).unwrap();
            assert!(surfaces.contains(&format!("\"{surface}\"")), "{surface}");
        }
        let capability: Value = serde_json::from_str(include_str!("../../../capabilities/overlays.json")).unwrap();
        let windows: Vec<&str> = capability["windows"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
        assert!(windows.contains(&HELP_LABEL));
        assert!(windows.contains(&format!("{}*", highlight::LABEL_PREFIX).as_str()));
    }

    #[test]
    fn help_origin_is_the_top_right_of_the_work_area() {
        // A 1512x957 point work area under a 25-point menu bar, at 1x and 2x.
        let one = Area { x: 0, y: 25, width: 1512, height: 957 };
        assert_eq!(help_origin(one, 1.0), (1512 - 340 - 16, 25 + 52));
        let two = Area { x: 0, y: 50, width: 3024, height: 1914 };
        assert_eq!(help_origin(two, 2.0), (3024 - 712, 50 + 104));
        // A second display to the left, above the main one's origin.
        let left = Area { x: -2560, y: -400, width: 2560, height: 1415 };
        assert_eq!(help_origin(left, 1.0), (-356, -348));
        // A 1.25 scale rounds as the window's points do.
        let windows = Area { x: 1920, y: 0, width: 2400, height: 1350 };
        assert_eq!(help_origin(windows, 1.25), (1920 + 2400 - 445, 65));
    }

    /// The tests that use the one controller state.
    static SERIAL: Mutex<()> = Mutex::new(());

    #[test]
    fn close_drops_a_loading_show_and_the_sunshine_app() {
        let _serial = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
        let (sender, mut receiver) = oneshot::channel();
        {
            let mut help = help();
            help.loaded = Some(sender);
            help.sunshine = Some(PathBuf::from("/Applications/Sunshine.app"));
        }
        let before = help().generation;
        forget(); // `close` without an app window
        assert!(help().generation > before, "a show that loads now is dropped");
        assert!(receiver.try_recv().is_err(), "the waiting show ends");
        assert_eq!(bundle_path_for(HELP_LABEL), bundle_path_for("main"), "no Sunshine app after close");
    }

    #[test]
    fn the_sunshine_app_is_only_for_the_help_window() {
        let _serial = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
        help().sunshine = Some(PathBuf::from("/Applications/Sunshine.app"));
        assert_eq!(bundle_path_for(HELP_LABEL), Some(PathBuf::from("/Applications/Sunshine.app")));
        // A development test binary is in no bundle: other windows get none (the "no application" errors).
        assert_eq!(bundle_path_for("main"), None);
        help().sunshine = None;
    }

    #[test]
    fn bundle_icon_falls_back_to_the_app_icon() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("Test.app");
        std::fs::create_dir_all(bundle.join("Contents/Resources")).unwrap();
        let app_icon = app_bundle::Rgba { width: 64, height: 64, pixels: [5, 6, 7, 255].repeat(64 * 64) };
        let icon = bundle_icon(&bundle, Some(app_icon.clone())).unwrap();
        assert_eq!((icon.width, icon.height, &icon.pixels[..4]), (32, 32, &[5u8, 6, 7, 255][..]));
        std::fs::write(bundle.join("Contents/Resources/test.icns"), b"broken").unwrap();
        assert!(bundle_icon(&bundle, Some(app_icon)).is_some(), "an unreadable icns uses the app icon");
        assert_eq!(bundle_icon(&bundle, None), None);
    }
}
