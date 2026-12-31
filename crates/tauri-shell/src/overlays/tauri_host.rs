//! [`Host`] over Tauri windows: the window options of `createDynamicIslandWindow`, `createAgentDockWindow` and the
//! Picture in Picture `BrowserWindow` (src/main/main-window.ts, browser-picture-in-picture.ts), with the native parts
//! in `macos.rs`, `windows_os.rs` and `linux.rs`. Every call runs on the main thread (see [`super::Overlays::run`]).
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tauri::webview::{NewWindowResponse, PageLoadEvent};
use tauri::window::Color;
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent};
#[cfg(not(target_os = "macos"))]
use tauri::{PhysicalPosition, PhysicalSize};

use super::geometry::{Display, Point, Rect, WindowKind, js_round};
use super::host::{Host, MAIN_LABEL, OpenSpec, Platform, Surface, Timer};
use super::pointer::{Forward, PointerGate, Seen};
use super::{Event, pip, run_event};
#[cfg(not(target_os = "macos"))]
use super::screens;

const HAPTIC_THROTTLE: Duration = Duration::from_millis(300);
const HAPTIC_SECOND_TAP: Duration = Duration::from_millis(40);
pub const TOPMOST_CHECK_MS: u64 = 2000;
/// `error.backend.windowUnavailable`.
pub const TEXT_WINDOW_UNAVAILABLE: &str = "The CodeBot window is unavailable.";
/// `menu.hideDynamicIsland`.
pub const TEXT_HIDE_ISLAND: &str = "Hide Dynamic Island";

/// What the shell keeps about its overlay windows between calls.
#[derive(Default)]
pub struct HostData {
    zoom: HashMap<String, f64>,
    loaded: HashSet<String>,
    followed: HashSet<String>,
    surfaces: HashMap<String, Surface>,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    last_haptic: Option<Instant>,
    gate: PointerGate,
    gate_polling: bool,
    /// The windows that let the pointer through (`setIgnoreMouseEvents(true)`).
    through: HashSet<String>,
    topmost_checking: bool,
    cloak: Vec<Rect>,
    cloaked: HashSet<String>,
}

impl HostData {
    pub fn page_started(&mut self, label: &str) {
        self.loaded.remove(label);
    }

    pub fn page_loaded(&mut self, label: &str) {
        self.loaded.insert(label.to_owned());
    }

    pub fn forget(&mut self, label: &str) {
        self.loaded.remove(label);
        self.zoom.remove(label);
        self.surfaces.remove(label);
        self.followed.remove(label);
        self.through.remove(label);
        self.cloaked.remove(label);
        self.gate.forget(label);
    }
}

pub struct TauriHost<'a> {
    pub app: &'a AppHandle,
    pub data: &'a RefCell<HostData>,
    #[cfg_attr(windows, allow(dead_code))]
    pub kind: Option<WindowKind>,
}

/// `CODEBOT_OVERLAYS_SHOW_IN_TEST=1`: the overlay windows show in the shell's test mode (for the screenshot run).
fn shown_in_test() -> bool {
    std::env::var("CODEBOT_OVERLAYS_SHOW_IN_TEST").is_ok_and(|value| crate::shell::test_mode_from(Some(&value)))
}

fn may_show() -> bool {
    !crate::shell::test_mode() || shown_in_test()
}

/// `isTrustedRendererUrl`: the windows navigate only within the app's own pages.
pub fn trusted_url(url: &tauri::Url) -> bool {
    match url.scheme() {
        "tauri" => true,
        "http" | "https" => {
            url.host_str() == Some("tauri.localhost")
                || (cfg!(debug_assertions) && matches!(url.host_str(), Some("localhost" | "127.0.0.1")))
        }
        "about" => url.as_str() == "about:blank",
        _ => false,
    }
}

impl TauriHost<'_> {
    /// The quit ([`super::shutdown`]): the native state that keeps windows alive goes.
    pub fn release_native(&self) {
        #[cfg(target_os = "macos")]
        super::macos::release_all();
    }

    fn window(&self, label: &str) -> Option<WebviewWindow> {
        self.app.get_webview_window(label)
    }

    pub fn cloak(&self, windows: &[String]) {
        let displays = self.displays();
        let covered = windows
            .iter()
            .filter_map(|label| self.bounds(label))
            .filter_map(|bounds| displays.iter().find(|display| covers(display.bounds, bounds)))
            .map(|display| display.bounds)
            .collect();
        self.data.borrow_mut().cloak = covered;
        let labels: Vec<String> = self.data.borrow().surfaces.keys().cloned().collect();
        for label in labels {
            self.apply_cloak(&label);
        }
    }

    fn under_cloak(&self, label: &str) -> bool {
        if self.surface(label).is_none() {
            return false;
        }
        let Some(bounds) = self.bounds(label) else { return false };
        self.data.borrow().cloak.iter().any(|cloak| covers(*cloak, bounds))
    }

    fn apply_cloak(&self, label: &str) {
        let cloaked = self.data.borrow().cloaked.contains(label);
        let under = self.under_cloak(label);
        if under && !cloaked && self.window(label).is_some_and(|window| window.is_visible().unwrap_or(false)) {
            self.data.borrow_mut().cloaked.insert(label.to_owned());
            if let Some(window) = self.window(label) {
                let _ = window.hide();
            }
        } else if !under && cloaked {
            self.data.borrow_mut().cloaked.remove(label);
            self.show_inactive(label);
        }
    }

    fn surface(&self, label: &str) -> Option<Surface> {
        self.data.borrow().surfaces.get(label).copied()
    }

    /// The device-pixel rectangle of a logical one, on its display (Windows and Linux).
    #[cfg(not(target_os = "macos"))]
    fn physical(&self, rect: Rect, display: Option<&Display>) -> Rect {
        let displays;
        let display = match display {
            Some(display) => Some(display.clone()),
            None => {
                displays = self.displays();
                screens::display_for(&displays, &rect)
            }
        };
        display.map_or(rect, |display| display.to_physical(rect))
    }

    fn seen(&self, label: &str) -> Option<Seen> {
        let window = self.window(label)?;
        // macOS: the key window that takes the pointer gets WebKit's own mouse events.
        let native_input = self.platform() == Platform::Mac
            && !self.data.borrow().through.contains(label)
            && window.is_focused().unwrap_or(false);
        Some(Seen { bounds: self.bounds(label)?, visible: window.is_visible().unwrap_or(false), native_input })
    }

    /// The forwarded pointer of the gate: the page gets synthetic pointer events (`web/src/overlays/pointer-forward.ts`),
    /// in page coordinates (the window point over the page zoom; the dock page is zoomed).
    fn apply_forwards(&self, forwards: Vec<Forward>) {
        for forward in forwards {
            match forward {
                Forward::Move { label, x, y } => {
                    let (x, y) = page_point(x, y, self.zoom(&label));
                    self.eval(&label, &format!("window.__codebotOverlayPointer?.({x}, {y}, true)"));
                }
                Forward::Leave { label } => self.eval(&label, "window.__codebotOverlayPointer?.(-1, -1, false)"),
            }
        }
    }

    fn schedule_gate(&self, delay: u64) {
        let mut data = self.data.borrow_mut();
        if data.gate_polling {
            return;
        }
        data.gate_polling = true;
        drop(data);
        self.schedule(delay, Timer::PointerPoll);
    }

    /// One poll of the Windows pointer gate.
    pub fn poll_gate(&self) {
        self.data.borrow_mut().gate_polling = false;
        let cursor = self.cursor();
        let seen = |label: &str| self.seen(label);
        // The gate leaves the cell while it polls: `seen` reads the cell too (a held `borrow_mut` panicked at start).
        let mut gate = std::mem::take(&mut self.data.borrow_mut().gate);
        let (forwards, next) = gate.poll(cursor, &seen);
        self.data.borrow_mut().gate = gate;
        self.apply_forwards(forwards);
        if let Some(delay) = next {
            self.schedule_gate(delay);
        }
    }

    /// One check of the Windows topmost keeper; it runs while an overlay window is shown.
    pub fn keep_topmost(&self) {
        self.data.borrow_mut().topmost_checking = false;
        let labels: Vec<String> = self.data.borrow().surfaces.keys().cloned().collect();
        let mut active = false;
        for label in labels {
            let Some(window) = self.window(&label) else { continue };
            if !window.is_visible().unwrap_or(false) {
                continue;
            }
            active = true;
            #[cfg(windows)]
            if let Some(hwnd) = native_hwnd(&window) {
                super::windows_os::keep_topmost(hwnd);
            }
        }
        if active {
            self.schedule_topmost();
        }
    }

    fn schedule_topmost(&self) {
        if self.platform() != Platform::Windows {
            return;
        }
        let mut data = self.data.borrow_mut();
        if data.topmost_checking {
            return;
        }
        data.topmost_checking = true;
        drop(data);
        self.schedule(TOPMOST_CHECK_MS, Timer::Topmost);
    }

    /// The native state of the overlay windows, for the test report.
    pub fn report(&self) -> Value {
        let labels: Vec<String> = self.data.borrow().surfaces.keys().cloned().collect();
        let mut windows = serde_json::Map::new();
        for label in labels {
            let Some(window) = self.window(&label) else { continue };
            #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
            let mut entry = json!({
                "bounds": self.bounds(&label).map(Rect::to_json),
                "visible": window.is_visible().unwrap_or(false),
                "focused": window.is_focused().unwrap_or(false),
                "loaded": self.data.borrow().loaded.contains(&label),
                "zoom": self.zoom(&label),
            });
            #[cfg(target_os = "macos")]
            if let Ok(ns_window) = window.ns_window() {
                entry["native"] = super::macos::report(ns_window);
            }
            windows.insert(label, entry);
        }
        json!({ "windows": windows, "displays": self.displays().iter().map(display_json).collect::<Vec<_>>() })
    }

    fn configure_native(&self, window: &WebviewWindow, spec: &OpenSpec) {
        let pip = spec.surface == Surface::PictureInPicture;
        #[cfg(target_os = "macos")]
        if let Ok(ns_window) = window.ns_window() {
            let options = super::macos::WindowOptions {
                panel: !pip && self.kind == Some(WindowKind::Panel),
                level: if spec.surface == Surface::Island { super::macos::Level::Status } else { super::macos::Level::Floating },
                full_screen: !pip,
                hidden_in_mission_control: !pip,
                keep_through_app_hide: spec.surface == Surface::Dock,
                shadow: pip,
            };
            if let Err(error) = super::macos::configure(ns_window, options) {
                tracing::warn!(%error, label = spec.label, "overlay window options");
            }
        }
        #[cfg(windows)]
        if !pip && let Some(hwnd) = native_hwnd(window) {
            super::windows_os::make_tool_window(hwnd);
        }
        #[cfg(target_os = "linux")]
        if !pip
            && self.kind == Some(WindowKind::X11)
            && let Ok(gtk_window) = window.gtk_window()
        {
            super::linux::configure_overlay(&gtk_window, spec.surface == Surface::Dock);
        }
        let _ = (window, pip);
    }

    fn watch(&self, window: &WebviewWindow, label: &str) {
        let app = self.app.clone();
        let label = label.to_owned();
        window.on_window_event(move |event| {
            let event = match event {
                WindowEvent::Moved(_) => Event::Moved(label.clone()),
                WindowEvent::Resized(_) => Event::Resized(label.clone()),
                WindowEvent::Focused(false) => Event::Blurred(label.clone()),
                WindowEvent::Destroyed => Event::Closed(label.clone()),
                _ => return,
            };
            run_event(&app, event);
        });
        let app = self.app.clone();
        window.on_menu_event(move |_, event| {
            if event.id().as_ref() == super::MENU_HIDE_ISLAND {
                run_event(&app, Event::HideIsland);
            }
        });
    }
}

/// The island context menu (`showContextMenu`): one item that turns the island off. It runs outside the job queue,
/// because a menu waits on the main thread until it closes.
pub fn island_context_menu(app: &AppHandle, label: &str) -> Result<(), String> {
    use tauri::menu::{Menu, MenuItem};
    let window = app.get_webview_window(label).ok_or("The Dynamic Island window is gone.")?;
    let item = MenuItem::with_id(app, super::MENU_HIDE_ISLAND, TEXT_HIDE_ISLAND, true, None::<&str>)
        .map_err(|error| error.to_string())?;
    let menu = Menu::with_items(app, &[&item]).map_err(|error| error.to_string())?;
    window.popup_menu(&menu).map_err(|error| error.to_string())
}

/// A window point in page coordinates: divided by the page zoom (`setZoomFactor`).
pub fn page_point(x: f64, y: f64, zoom: f64) -> (f64, f64) {
    if zoom.is_finite() && zoom > 0.0 { (x / zoom, y / zoom) } else { (x, y) }
}

/// Whether the gate forwards the pointer to a window (`pointer.rs`): on Windows while it lets the pointer through, on
/// macOS always (WebKit sends no mouse moves to the page of a panel that is not key), on Linux never (X11 input shapes).
pub fn forwarded(platform: Platform, through: bool) -> bool {
    match platform {
        Platform::Windows => through,
        Platform::Mac => true,
        Platform::Linux => false,
    }
}

/// The window handle in the `windows` version of `windows_os.rs` (Tauri's may be another version).
#[cfg(windows)]
fn native_hwnd(window: &WebviewWindow) -> Option<windows::Win32::Foundation::HWND> {
    window.hwnd().ok().map(|hwnd| windows::Win32::Foundation::HWND(hwnd.0))
}

/// `windowBackgroundColor(PICTURE_IN_PICTURE_DARK_BACKGROUND)`: dark or light by the system appearance.
fn pip_background(theme: tauri::Theme) -> Color {
    let (red, green, blue) = if theme == tauri::Theme::Light { pip::LIGHT_BACKGROUND } else { pip::DARK_BACKGROUND };
    Color(red, green, blue, 255)
}

/// `followAppearance`: the Picture in Picture background follows the system appearance.
fn follow_appearance(app: &AppHandle, window: &WebviewWindow, label: &str) {
    if let Ok(theme) = window.theme() {
        let _ = window.set_background_color(Some(pip_background(theme)));
    }
    let app = app.clone();
    let label = label.to_owned();
    window.on_window_event(move |event| {
        if let WindowEvent::ThemeChanged(theme) = event
            && let Some(window) = app.get_webview_window(&label)
        {
            let _ = window.set_background_color(Some(pip_background(*theme)));
        }
    });
}

fn covers(display: Rect, window: Rect) -> bool {
    let (x, y) = (window.x + window.width / 2, window.y + window.height / 2);
    x >= display.x && x < display.x + display.width && y >= display.y && y < display.y + display.height
}

fn display_json(display: &Display) -> Value {
    json!({
        "id": display.id,
        "label": display.label,
        "bounds": display.bounds.to_json(),
        "workArea": display.work_area.to_json(),
        "scaleFactor": display.scale_factor,
        "internal": display.internal,
        "primary": display.primary,
    })
}

impl Host for TauriHost<'_> {
    fn platform(&self) -> Platform {
        Platform::current()
    }

    fn displays(&self) -> Vec<Display> {
        #[cfg(target_os = "macos")]
        {
            super::macos::displays()
        }
        #[cfg(not(target_os = "macos"))]
        {
            let monitors: Vec<screens::Monitor> = self
                .app
                .available_monitors()
                .unwrap_or_default()
                .iter()
                .map(|monitor| {
                    let work = monitor.work_area();
                    screens::Monitor {
                        name: monitor.name().cloned().unwrap_or_default(),
                        position: (monitor.position().x, monitor.position().y),
                        size: (monitor.size().width, monitor.size().height),
                        work_position: (work.position.x, work.position.y),
                        work_size: (work.size.width, work.size.height),
                        scale_factor: monitor.scale_factor(),
                    }
                })
                .collect();
            let primary = self.app.primary_monitor().ok().flatten().and_then(|monitor| monitor.name().cloned());
            #[cfg(windows)]
            let internal_names = super::windows_os::internal_display_names();
            let internal = |monitor: &screens::Monitor| {
                #[cfg(windows)]
                {
                    internal_names.contains(&monitor.name)
                }
                #[cfg(not(windows))]
                {
                    screens::linux_internal_name(&monitor.name)
                }
            };
            screens::from_monitors(&monitors, primary.as_deref(), &internal)
        }
    }

    fn cursor(&self) -> Point {
        #[cfg(target_os = "macos")]
        {
            super::macos::cursor()
        }
        #[cfg(not(target_os = "macos"))]
        {
            let Ok(position) = self.app.cursor_position() else { return Point::default() };
            screens::physical_to_logical(&self.displays(), position.x, position.y)
        }
    }

    fn open(&self, spec: &OpenSpec) -> Result<(), String> {
        let url = WebviewUrl::App(format!("index.html?mode={}{}", crate::shell::render_mode(), spec.query).into());
        let pip = spec.surface == Surface::PictureInPicture;
        let loads = self.app.clone();
        let label = spec.label.clone();
        // Test mode: the web data store of the data folder, as for the main window (`web_data`).
        let mut builder = crate::web_data::apply(self.app, WebviewWindowBuilder::new(self.app, &spec.label, url))
            .title(if pip { pip::TITLE } else { "CodeBot" })
            .decorations(false)
            .resizable(pip)
            .maximizable(false)
            .minimizable(pip)
            .skip_taskbar(true)
            .always_on_top(true)
            .visible(false)
            .focused(false)
            .accept_first_mouse(true)
            .zoom_hotkeys_enabled(false)
            .inner_size(f64::from(spec.bounds.width), f64::from(spec.bounds.height))
            .position(f64::from(spec.bounds.x), f64::from(spec.bounds.y))
            .on_navigation(trusted_url)
            .on_new_window(|_, _| NewWindowResponse::Deny)
            .on_page_load(move |_, payload| {
                let event = match payload.event() {
                    PageLoadEvent::Started => Event::PageStarted(label.clone()),
                    PageLoadEvent::Finished => Event::PageLoaded(label.clone()),
                };
                run_event(&loads, event);
            });
        builder = if pip {
            builder
                .shadow(true)
                .min_inner_size(super::geometry::PIP_MIN_WIDTH, super::geometry::PIP_MIN_HEIGHT)
                .background_color(pip_background(tauri::Theme::Dark))
        } else {
            builder.transparent(true).shadow(false).background_color(Color(0, 0, 0, 0))
        };
        if !pip || cfg!(target_os = "macos") {
            builder = builder.visible_on_all_workspaces(true);
        }
        builder = crate::app_info::tell_page_about_cpu_drawing(builder);
        // Rendering test mode only (`test_render`): no background throttling, as for the app windows.
        builder = crate::test_render::builder_options(builder);
        let window = builder.build().map_err(|error| error.to_string())?;
        #[cfg(target_os = "macos")]
        if crate::test_render::render_mode() {
            // The page keeps painting while the screen is locked or the window is covered, so that the screenshot
            // run can take snapshots of it.
            let _ = window.with_webview(|webview| super::macos::keep_painting(webview.inner()));
            if !shown_in_test() {
                crate::test_render::order_in(&window);
            }
        }
        {
            let mut data = self.data.borrow_mut();
            data.surfaces.insert(spec.label.clone(), spec.surface);
            data.zoom.insert(spec.label.clone(), 1.0);
        }
        self.configure_native(&window, spec);
        self.set_bounds(&spec.label, spec.bounds, spec.display.as_ref());
        self.watch(&window, &spec.label);
        if pip {
            follow_appearance(self.app, &window, &spec.label);
        }
        Ok(())
    }

    fn set_picture_in_picture_target(&self, label: Option<&str>) {
        // The overlay jobs run on the main thread, outside the async runtime; the browser starts tasks of its own
        // (its live view pane), so the call runs inside the runtime's context, at once and in order.
        let runtime = tauri::async_runtime::handle();
        let _context = runtime.inner().enter();
        crate::browser::set_picture_in_picture_window(self.app, label);
    }

    fn close(&self, label: &str) {
        if let Some(window) = self.window(label) {
            #[cfg(target_os = "macos")]
            if let Ok(ns_window) = window.ns_window() {
                super::macos::forget(ns_window);
            }
            let _ = window.destroy();
        }
        self.data.borrow_mut().forget(label);
    }

    fn exists(&self, label: &str) -> bool {
        self.window(label).is_some()
    }

    fn bounds(&self, label: &str) -> Option<Rect> {
        let window = self.window(label)?;
        #[cfg(target_os = "macos")]
        {
            super::macos::frame(window.ns_window().ok()?)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let position = window.outer_position().ok()?;
            let size = window.outer_size().ok()?;
            Some(screens::physical_rect_to_logical(&self.displays(), position.x, position.y, size.width, size.height))
        }
    }

    fn set_bounds(&self, label: &str, bounds: Rect, display: Option<&Display>) {
        let Some(window) = self.window(label) else { return };
        #[cfg(target_os = "macos")]
        {
            let _ = display;
            if let Ok(ns_window) = window.ns_window() {
                super::macos::set_frame(ns_window, bounds);
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let device = self.physical(bounds, display);
            let _ = window.set_position(PhysicalPosition::new(device.x, device.y));
            let _ = window.set_size(PhysicalSize::new(device.width.max(1) as u32, device.height.max(1) as u32));
        }
        self.apply_cloak(label);
    }

    fn show_inactive(&self, label: &str) {
        if !may_show() {
            if label.starts_with(super::dock::LABEL_PREFIX)
                && let Some(window) = self.window(label)
            {
                crate::test_render::order_in(&window);
            }
            return;
        }
        let Some(window) = self.window(label) else { return };
        if self.under_cloak(label) {
            self.data.borrow_mut().cloaked.insert(label.to_owned());
            return;
        }
        #[cfg(target_os = "macos")]
        if let Ok(ns_window) = window.ns_window() {
            super::macos::order_front(ns_window);
        }
        #[cfg(windows)]
        if let Some(hwnd) = native_hwnd(&window) {
            super::windows_os::show_inactive(hwnd);
        }
        #[cfg(target_os = "linux")]
        {
            let _ = window.show();
            if self.kind == Some(WindowKind::X11)
                && let Ok(gtk_window) = window.gtk_window()
            {
                super::linux::show_on_all_workspaces(&gtk_window);
            }
        }
        self.schedule_topmost();
        if self.data.borrow().gate.active(&|label| self.seen(label)) {
            self.schedule_gate(super::pointer::CURSOR_POLL_MS);
        }
    }

    fn move_top(&self, label: &str) {
        if !may_show() || self.data.borrow().cloaked.contains(label) {
            return;
        }
        let Some(window) = self.window(label) else { return };
        #[cfg(target_os = "macos")]
        if let Ok(ns_window) = window.ns_window() {
            super::macos::order_front(ns_window);
        }
        #[cfg(windows)]
        if let Some(hwnd) = native_hwnd(&window) {
            super::windows_os::move_top(hwnd);
        }
        #[cfg(target_os = "linux")]
        if let Ok(gtk_window) = window.gtk_window() {
            super::linux::raise(&gtk_window);
        }
    }

    fn hide(&self, label: &str) {
        self.data.borrow_mut().cloaked.remove(label);
        if let Some(window) = self.window(label) {
            let _ = window.hide();
        }
    }

    fn is_visible(&self, label: &str) -> bool {
        self.data.borrow().cloaked.contains(label) || self.window(label).is_some_and(|window| window.is_visible().unwrap_or(false))
    }

    fn is_minimized(&self, label: &str) -> bool {
        self.window(label).is_some_and(|window| window.is_minimized().unwrap_or(false))
    }

    fn set_pointer_through(&self, label: &str, through: bool) {
        let Some(window) = self.window(label) else { return };
        let _ = window.set_ignore_cursor_events(through || !may_show());
        {
            let mut data = self.data.borrow_mut();
            if through {
                data.through.insert(label.to_owned());
            } else {
                data.through.remove(label);
            }
        }
        let platform = self.platform();
        if platform != Platform::Linux {
            let forward = forwarded(platform, through);
            let cursor = self.cursor();
            let seen = self.seen(label);
            let forwards = self.data.borrow_mut().gate.set_ignoring(label, forward, cursor, seen);
            self.apply_forwards(forwards);
            if forward {
                self.schedule_gate(super::pointer::CURSOR_POLL_MS);
            }
        }
    }

    fn set_focusable(&self, label: &str, focusable: bool) {
        let Some(window) = self.window(label) else { return };
        #[cfg(target_os = "macos")]
        if let Ok(ns_window) = window.ns_window() {
            super::macos::set_key_allowed(ns_window, focusable);
        }
        #[cfg(windows)]
        if let Some(hwnd) = native_hwnd(&window) {
            super::windows_os::set_activatable(hwnd, focusable);
        }
        #[cfg(target_os = "linux")]
        if let Ok(gtk_window) = window.gtk_window() {
            super::linux::set_accept_focus(&gtk_window, focusable);
        }
        let _ = (window, focusable);
    }

    fn focus(&self, label: &str, kind: Option<WindowKind>) {
        if crate::shell::test_mode() {
            return;
        }
        let Some(window) = self.window(label) else { return };
        let overlay = self.surface(label).is_some();
        #[cfg(target_os = "macos")]
        if overlay && let Ok(ns_window) = window.ns_window() {
            super::macos::make_key(ns_window);
            return;
        }
        let _ = window.set_focus();
        #[cfg(target_os = "linux")]
        if kind == Some(WindowKind::X11)
            && let Ok(gtk_window) = window.gtk_window()
        {
            super::linux::force_activate(&gtk_window);
        }
        let _ = (overlay, kind);
    }

    fn is_focused(&self, label: &str) -> bool {
        self.window(label).is_some_and(|window| window.is_focused().unwrap_or(false))
    }

    fn focused_window(&self) -> Option<String> {
        self.app
            .webview_windows()
            .into_iter()
            .find(|(_, window)| window.is_focused().unwrap_or(false))
            .map(|(label, _)| label)
    }

    fn set_shape(&self, label: &str, rects: &[Rect], scale_factor: f64) {
        let Some(window) = self.window(label) else { return };
        let device: Vec<Rect> = rects
            .iter()
            .map(|rect| {
                let scale = |value: i32| js_round(f64::from(value) * scale_factor) as i32;
                Rect::new(scale(rect.x), scale(rect.y), scale(rect.width), scale(rect.height))
            })
            .collect();
        #[cfg(windows)]
        if let Some(hwnd) = native_hwnd(&window) {
            super::windows_os::set_shape(hwnd, &device);
        }
        #[cfg(target_os = "linux")]
        if let Ok(gtk_window) = window.gtk_window() {
            super::linux::set_input_shape(&gtk_window, &device);
        }
        let _ = (window, device);
    }

    fn zoom(&self, label: &str) -> f64 {
        self.data.borrow().zoom.get(label).copied().unwrap_or(1.0)
    }

    fn set_zoom(&self, label: &str, zoom: f64) {
        if let Some(window) = self.window(label) {
            let _ = window.set_zoom(zoom);
            self.data.borrow_mut().zoom.insert(label.to_owned(), zoom);
        }
    }

    fn send(&self, label: &str, channel: &str, value: Value) -> bool {
        if self.window(label).is_none() {
            return false;
        }
        if self.surface(label).is_some() && !self.data.borrow().loaded.contains(label) {
            return false;
        }
        crate::shell::emit_to_window(self.app, label, channel, value).is_ok()
    }

    fn eval(&self, label: &str, script: &str) {
        if let Some(window) = self.window(label) {
            let _ = window.eval(script);
        }
    }

    fn main_window(&self) -> Option<String> {
        self.window(MAIN_LABEL).map(|_| MAIN_LABEL.to_owned())
    }

    fn main_bounds(&self) -> Option<Rect> {
        self.bounds(MAIN_LABEL)
    }

    fn ensure_main_window(&self) -> Result<String, String> {
        if self.window(MAIN_LABEL).is_some() {
            return Ok(MAIN_LABEL.to_owned());
        }
        crate::shell::open_main_window(self.app)
            .map(|_| MAIN_LABEL.to_owned())
            .map_err(|_| TEXT_WINDOW_UNAVAILABLE.to_owned())
    }

    fn present_main_window(&self, label: &str) {
        if crate::shell::test_mode() {
            return;
        }
        if let Some(window) = self.window(label) {
            let _ = window.unminimize();
            let _ = window.show();
            let _ = window.set_focus();
        }
    }

    fn follow_main_window(&self, label: &str) {
        if !self.data.borrow_mut().followed.insert(label.to_owned()) {
            return;
        }
        let Some(window) = self.window(label) else { return };
        let app = self.app.clone();
        let followed = label.to_owned();
        window.on_window_event(move |event| match event {
            WindowEvent::Moved(_) | WindowEvent::Resized(_) => run_event(&app, Event::MainMoved),
            WindowEvent::Destroyed => run_event(&app, Event::MainClosed(followed.clone())),
            _ => {}
        });
    }

    fn haptic(&self) {
        #[cfg(target_os = "macos")]
        {
            let now = Instant::now();
            let mut data = self.data.borrow_mut();
            if data.last_haptic.is_some_and(|last| now.duration_since(last) < HAPTIC_THROTTLE) {
                return;
            }
            data.last_haptic = Some(now);
            drop(data);
            super::macos::haptic_tap();
            let app = self.app.clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(HAPTIC_SECOND_TAP).await;
                let _ = app.run_on_main_thread(super::macos::haptic_tap);
            });
        }
        let _ = (HAPTIC_THROTTLE, HAPTIC_SECOND_TAP);
    }

    fn schedule(&self, delay_ms: u64, timer: Timer) {
        let app = self.app.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            run_event(&app, Event::Timer(timer));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_forwards_the_pointer_also_to_a_window_that_takes_it() {
        assert!(forwarded(Platform::Mac, true));
        assert!(forwarded(Platform::Mac, false), "a panel that is not key gets no mouse moves from WebKit");
        assert!(forwarded(Platform::Windows, true));
        assert!(!forwarded(Platform::Windows, false));
        assert!(!forwarded(Platform::Linux, true));
    }

    #[test]
    fn the_forwarded_point_is_in_page_coordinates() {
        assert_eq!(page_point(140.0, 70.0, 1.4), (100.0, 50.0));
        assert_eq!(page_point(140.0, 70.0, 1.0), (140.0, 70.0));
        assert_eq!(page_point(140.0, 70.0, 0.0), (140.0, 70.0));
    }
}
