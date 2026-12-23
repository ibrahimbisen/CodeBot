//! A double click on the custom title bar (`web/src/window-drag.ts`). macOS does what the user picked in System
//! Settings > Desktop & Dock > "Double-click a window's title bar to" (`AppleActionOnDoubleClick`: Fill/Zoom, Minimize
//! or Do Nothing), as the Electron app and native windows do. Other systems maximize or restore.
//! Only the windows that have the title bar permissions (`capabilities/default.json`) can call it.

use serde_json::{Value, json};
use tauri::{Emitter, Runtime, WebviewWindow, WebviewWindowBuilder, Window, WindowEvent};

pub const FRAME_EVENT: &str = "codebot://window-frame";
#[cfg(windows)]
pub const MAXIMIZE_POINTER_EVENT: &str = "codebot://window-maximize-pointer";
pub const CAPTION_QUERY: &str = "&caption=windows";

/// What a double click on the title bar does.
#[derive(Debug, PartialEq, Eq)]
enum Action {
    Zoom,
    Minimize,
    Nothing,
}

/// The action for the value of `AppleActionOnDoubleClick` (absent: the old `AppleMiniaturizeOnDoubleClick` flag).
fn action(value: Option<&str>, miniaturize: bool) -> Action {
    match value.map(str::trim) {
        Some("Minimize") => Action::Minimize,
        Some("None") | Some("Do Nothing") => Action::Nothing,
        Some(_) => Action::Zoom,
        None if miniaturize => Action::Minimize,
        None => Action::Zoom,
    }
}

#[cfg(target_os = "macos")]
fn system_action() -> Action {
    use objc2_foundation::{NSUserDefaults, ns_string};
    let defaults = NSUserDefaults::standardUserDefaults();
    let value = defaults
        .stringForKey(ns_string!("AppleActionOnDoubleClick"))
        .map(|value| value.to_string());
    action(
        value.as_deref(),
        defaults.boolForKey(ns_string!("AppleMiniaturizeOnDoubleClick")),
    )
}

#[cfg(not(target_os = "macos"))]
fn system_action() -> Action {
    Action::Zoom
}

fn allowed(label: &str) -> bool {
    label == "main" || label == "browser-window" || label.starts_with("chat-") || label.starts_with("remote-window-")
}

#[tauri::command]
pub fn shell_title_double_click(window: Window) -> Result<(), String> {
    if !allowed(window.label()) {
        return Err("not allowed".into());
    }
    let result = match system_action() {
        Action::Nothing => Ok(()),
        Action::Minimize => window.minimize(),
        Action::Zoom => {
            if window.is_maximized().unwrap_or(false) {
                window.unmaximize()
            } else {
                window.maximize()
            }
        }
    };
    result.map_err(|error| error.to_string())
}

pub fn own_caption() -> bool {
    cfg!(windows)
}

pub fn chat_min_width() -> f64 {
    if own_caption() { 500.0 } else { 380.0 }
}

pub fn caption_query() -> &'static str {
    if own_caption() { CAPTION_QUERY } else { "" }
}

pub fn frame_builder<'a, R: Runtime, M: tauri::Manager<R>>(builder: WebviewWindowBuilder<'a, R, M>) -> WebviewWindowBuilder<'a, R, M> {
    if own_caption() { builder.decorations(false).shadow(true) } else { builder }
}

fn frame(window: &Window) -> Value {
    json!({
        "maximized": window.is_maximized().unwrap_or(false),
        "fullscreen": window.is_fullscreen().unwrap_or(false),
        "focused": window.is_focused().unwrap_or(true),
    })
}

pub fn watch(window: &WebviewWindow) {
    if !own_caption() {
        return;
    }
    let watched = window.as_ref().window();
    window.on_window_event(move |event| {
        let focused = match event {
            WindowEvent::Focused(focused) => Some(*focused),
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => None,
            _ => return,
        };
        let mut value = frame(&watched);
        if let Some(focused) = focused {
            value["focused"] = Value::Bool(focused);
        }
        let _ = watched.emit_to(watched.label(), FRAME_EVENT, value);
    });
}

#[cfg(windows)]
pub fn start(app: &tauri::AppHandle) {
    use tauri::Manager;
    let app = app.clone();
    crate::caption_overlay::listen(move |parent, pointer| {
        let window = app.webview_windows().into_values().find(|window| window.hwnd().is_ok_and(|hwnd| hwnd.0 as isize == parent));
        if let Some(window) = window {
            let _ = window.emit_to(window.label(), MAXIMIZE_POINTER_EVENT, json!({ "hover": pointer.hover, "pressed": pointer.pressed }));
        }
    });
}

#[cfg(not(windows))]
pub fn start(_app: &tauri::AppHandle) {}

#[tauri::command]
pub fn shell_window_frame(window: Window) -> Result<Value, String> {
    if !allowed(window.label()) {
        return Err("not allowed".into());
    }
    Ok(frame(&window))
}

#[tauri::command]
pub fn shell_window_control(window: Window, action: String) -> Result<(), String> {
    if !allowed(window.label()) {
        return Err("not allowed".into());
    }
    let result = match action.as_str() {
        "minimize" => window.minimize(),
        "maximize" => {
            if window.is_maximized().unwrap_or(false) {
                window.unmaximize()
            } else {
                window.maximize()
            }
        }
        "close" => window.close(),
        _ => return Err("unknown action".into()),
    };
    result.map_err(|error| error.to_string())
}

#[tauri::command]
pub fn shell_window_menu(window: Window) -> Result<(), String> {
    if !allowed(window.label()) {
        return Err("not allowed".into());
    }
    #[cfg(windows)]
    {
        let handle = window.hwnd().map_err(|error| error.to_string())?.0 as isize;
        window.run_on_main_thread(move || crate::caption_overlay::system_menu(handle)).map_err(|error| error.to_string())?;
    }
    Ok(())
}

#[tauri::command]
pub fn shell_window_maximize_place(window: Window, x: i32, y: i32, width: i32, height: i32) -> Result<(), String> {
    if !allowed(window.label()) {
        return Err("not allowed".into());
    }
    #[cfg(windows)]
    {
        let handle = window.hwnd().map_err(|error| error.to_string())?.0 as isize;
        let place = crate::caption_overlay::Place { x, y, width, height };
        window
            .run_on_main_thread(move || crate::caption_overlay::place(handle, Some(place)))
            .map_err(|error| error.to_string())?;
    }
    #[cfg(not(windows))]
    let _ = (x, y, width, height);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_system_setting() {
        assert_eq!(action(Some("Maximize"), false), Action::Zoom);
        assert_eq!(action(Some("Fill"), false), Action::Zoom);
        assert_eq!(action(Some("Minimize"), false), Action::Minimize);
        assert_eq!(action(Some("None"), true), Action::Nothing);
        assert_eq!(action(None, true), Action::Minimize);
        assert_eq!(action(None, false), Action::Zoom);
    }

    #[test]
    fn only_title_bar_windows() {
        assert!(allowed("main"));
        assert!(allowed("chat-1"));
        assert!(!allowed("overlay-dictation"));
    }
}
