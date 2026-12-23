//! Linux glue of the island, dock and Picture in Picture windows. Electron shows them only on X11 (`aboveAppsWindowKind`
//! is `"x11"` there, none on Wayland): dock-type windows (`type: "dock"`, `"splash"` on Hyprland) kept above the others
//! and on every workspace, that take input only inside the page's shape (`setShape`, an X11 input shape), and that
//! take the keyboard with `_NET_ACTIVE_WINDOW` (src/main/linux-x11-activation.ts). On Wayland the windows above apps
//! need XWayland: the settings write a marker file and the next start runs on XWayland (`GDK_BACKEND=x11`), as
//! Electron restarts with `--ozone-platform=x11` (src/main/linux-wayland-output.ts).
#![allow(unsafe_code)]

use std::path::Path;
use std::sync::OnceLock;

use gtk::glib::object::Cast;
use gtk::prelude::{GtkWindowExt, WidgetExt};
// x11-dl names the libXfixes table `Xlib` too.
use x11_dl::xfixes::Xlib as XFixes;
use x11_dl::xlib::{self, Xlib};

use super::geometry::Rect;

const SHAPE_INPUT: i32 = 2;
const REMAP_DELAY: std::time::Duration = std::time::Duration::from_millis(300);
const EWMH_SOURCE_PAGER_OR_TOOL: i64 = 2;
const XWAYLAND_FILES: [(&str, &str); 2] = [("agent-dock", "agent-dock-xwayland"), ("dynamic-island", "dynamic-island-xwayland")];

static X11_SESSION: OnceLock<bool> = OnceLock::new();

/// `usesX11Windows`: GTK runs on X11 (also XWayland). GDK answers on the main thread once GTK has started (the shell's
/// `setup` asks there first); before that, or on another thread (an IPC call), GTK's own backend choice is read from
/// the environment ([`x11_backend_from_env`]).
pub fn x11_session() -> bool {
    if let Some(x11) = X11_SESSION.get() {
        return *x11;
    }
    if !gtk::is_initialized_main_thread() {
        return x11_backend_from_env(&|name| std::env::var(name).ok());
    }
    let x11 = gtk::gdk::Display::default().is_some_and(|display| display.downcast::<gdkx11::X11Display>().is_ok());
    *X11_SESSION.get_or_init(|| x11)
}

/// GTK's backend choice: the first backend of `GDK_BACKEND`, else Wayland when the session has a Wayland display,
/// else X11 when it has an X display.
pub fn x11_backend_from_env(variable: &dyn Fn(&str) -> Option<String>) -> bool {
    let set = |name: &str| variable(name).is_some_and(|value| !value.trim().is_empty());
    match variable("GDK_BACKEND").as_deref().map(|value| value.split(',').next().unwrap_or("").trim().to_ascii_lowercase()) {
        Some(backend) if backend == "x11" => true,
        Some(backend) if !backend.is_empty() && backend != "*" => false,
        _ => !set("WAYLAND_DISPLAY") && set("DISPLAY"),
    }
}

/// `x11CompositorRunning`: a compositing manager owns `_NET_WM_CM_S<screen>`. Asked once; yes when X11 cannot be
/// asked (as Electron).
pub fn x11_compositor_running() -> bool {
    static RUNNING: OnceLock<bool> = OnceLock::new();
    *RUNNING.get_or_init(ask_x11_for_compositor)
}

fn ask_x11_for_compositor() -> bool {
    let Ok(xlib) = Xlib::open() else {
        tracing::warn!("Unable to load Xlib for the dock windows.");
        return true;
    };
    // SAFETY: an own connection to the default X display, closed before the return.
    unsafe {
        let display = (xlib.XOpenDisplay)(std::ptr::null());
        if display.is_null() {
            return true;
        }
        let screen = (xlib.XDefaultScreen)(display);
        let owner = match std::ffi::CString::new(format!("_NET_WM_CM_S{screen}")) {
            Ok(name) => {
                let selection = (xlib.XInternAtom)(display, name.as_ptr(), 0);
                (xlib.XGetSelectionOwner)(display, selection) != 0
            }
            Err(_) => true,
        };
        (xlib.XCloseDisplay)(display);
        owner
    }
}

fn x11_parts(window: &gtk::ApplicationWindow) -> Option<(*mut xlib::Display, xlib::Window)> {
    let gdk_window = window.window()?;
    let x11_window = gdk_window.downcast::<gdkx11::X11Window>().ok()?;
    let display = window.display().downcast::<gdkx11::X11Display>().ok()?;
    // SAFETY: the X display of a live GDK X11 display.
    let xdisplay = unsafe { display.xdisplay() }.cast::<xlib::Display>();
    Some((xdisplay, x11_window.xid()))
}

/// The options of `createDynamicIslandWindow` / `createAgentDockWindow` on X11: a dock window (a splash window on
/// Hyprland, which tiles dock windows), above the others, without a taskbar or pager entry.
pub fn configure_overlay(window: &gtk::ApplicationWindow, dock: bool) {
    let hint = if dock && std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some() {
        gtk::gdk::WindowTypeHint::Splashscreen
    } else {
        gtk::gdk::WindowTypeHint::Dock
    };
    window.set_type_hint(hint);
    window.set_keep_above(true);
    window.set_skip_taskbar_hint(true);
    window.set_skip_pager_hint(true);
    map_again_as_overlay(window);
}

fn map_again_as_overlay(window: &gtk::ApplicationWindow) {
    if window.is_mapped() {
        map_again(window);
        return;
    }
    let done = std::cell::Cell::new(false);
    window.connect_map(move |window| {
        if !done.replace(true) {
            let window = window.clone();
            gtk::glib::timeout_add_local_once(REMAP_DELAY, move || {
                if window.is_visible() {
                    map_again(&window);
                }
            });
        }
    });
}

fn map_again(window: &gtk::ApplicationWindow) {
    let (x, y) = window.position();
    window.hide();
    window.show();
    window.move_(x, y);
}

/// `setFocusable`.
pub fn set_accept_focus(window: &gtk::ApplicationWindow, focusable: bool) {
    window.set_accept_focus(focusable);
    window.set_focus_on_map(focusable);
}

/// `setVisibleOnAllWorkspaces(true)` of `#show` on X11.
pub fn show_on_all_workspaces(window: &gtk::ApplicationWindow) {
    window.stick();
}

/// `moveTop`.
pub fn raise(window: &gtk::ApplicationWindow) {
    if let Some(gdk_window) = window.window() {
        gdk_window.raise();
    }
}

/// `setShape` on X11: the window takes input only inside the rectangles (device pixels of the window).
pub fn set_input_shape(window: &gtk::ApplicationWindow, rects: &[Rect]) {
    let Some((display, xid)) = x11_parts(window) else { return };
    let Ok(xfixes) = XFixes::open() else {
        tracing::warn!("XFixes is missing; the window keeps its whole input area.");
        return;
    };
    let mut parts: Vec<xlib::XRectangle> = rects
        .iter()
        .map(|rect| xlib::XRectangle {
            x: rect.x.clamp(i16::MIN.into(), i16::MAX.into()) as i16,
            y: rect.y.clamp(i16::MIN.into(), i16::MAX.into()) as i16,
            width: rect.width.clamp(0, u16::MAX.into()) as u16,
            height: rect.height.clamp(0, u16::MAX.into()) as u16,
        })
        .collect();
    // SAFETY: a region of the given rectangles is made on the window's display, set as the input shape and freed.
    unsafe {
        let region = (xfixes.XFixesCreateRegion)(display, parts.as_mut_ptr(), parts.len() as i32);
        (xfixes.XFixesSetWindowShapeRegion)(display, xid, SHAPE_INPUT, 0, 0, region);
        (xfixes.XFixesDestroyRegion)(display, region);
    }
}

/// `forceActivateX11Window`: asks the window manager to activate the window as a pager or tool would.
pub fn force_activate(window: &gtk::ApplicationWindow) {
    let Some((display, xid)) = x11_parts(window) else { return };
    let Ok(xlib) = Xlib::open() else { return };
    // SAFETY: a `_NET_ACTIVE_WINDOW` client message to the root window of the window's display.
    unsafe {
        let atom = (xlib.XInternAtom)(display, c"_NET_ACTIVE_WINDOW".as_ptr(), 0);
        let root = (xlib.XDefaultRootWindow)(display);
        let mut event: xlib::XEvent = std::mem::zeroed();
        event.client_message = xlib::XClientMessageEvent {
            type_: xlib::ClientMessage,
            serial: 0,
            send_event: 1,
            display,
            window: xid,
            message_type: atom,
            format: 32,
            data: xlib::ClientMessageData::from([EWMH_SOURCE_PAGER_OR_TOOL, 0, 0, 0, 0]),
        };
        (xlib.XSendEvent)(display, root, 0, xlib::SubstructureNotifyMask | xlib::SubstructureRedirectMask, &mut event);
        (xlib.XFlush)(display);
    }
}

fn xwayland_file(user_data: &Path, feature: &str) -> Option<std::path::PathBuf> {
    XWAYLAND_FILES.iter().find(|(name, _)| *name == feature).map(|(_, file)| user_data.join(file))
}

fn on_wayland() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some_and(|value| !value.is_empty())
        || std::env::var("XDG_SESSION_TYPE").is_ok_and(|value| value == "wayland")
}

/// `onXWayland`: X11 windows in a Wayland session.
pub fn on_xwayland() -> bool {
    x11_session() && on_wayland()
}

/// `setAboveAppsXWayland`: off removes the marker file of the feature. On writes it and answers true when the app
/// must start again on XWayland (`aboveAppsScreenSupport() === "restart"`); else it only keeps the marker while the app
/// already runs on XWayland ([`keep_xwayland`]).
pub fn set_xwayland(user_data: &Path, feature: &str, enabled: bool, support: Option<&str>) -> Result<bool, String> {
    let Some(file) = xwayland_file(user_data, feature) else { return Ok(false) };
    if !enabled {
        return match std::fs::remove_file(&file) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.to_string()),
            _ => Ok(false),
        };
    }
    if support != Some("restart") {
        return keep_xwayland(user_data, feature).map(|()| false);
    }
    std::fs::write(&file, b"").map_err(|error| error.to_string())?;
    Ok(true)
}

/// `keepAboveAppsXWayland`: keeps the marker while the app already runs on XWayland.
pub fn keep_xwayland(user_data: &Path, feature: &str) -> Result<(), String> {
    if !on_xwayland() {
        return Ok(());
    }
    let Some(file) = xwayland_file(user_data, feature) else { return Ok(()) };
    std::fs::write(&file, b"").map_err(|error| error.to_string())
}

/// `restartOnXWaylandForAboveApps`, before GTK starts: with a marker file on a Wayland session that has XWayland,
/// GTK uses X11.
pub fn prefer_x11_for_overlays(user_data: &Path) {
    if std::env::var_os("GDK_BACKEND").is_some() || !on_wayland() || std::env::var_os("DISPLAY").is_none() {
        return;
    }
    if XWAYLAND_FILES.iter().any(|(_, file)| user_data.join(file).exists()) {
        // SAFETY: called at the start of `main`, before any other thread runs.
        unsafe { std::env::set_var("GDK_BACKEND", "x11") };
    }
}
