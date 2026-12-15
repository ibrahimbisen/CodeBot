//! A double click on the custom title bar (`web/src/window-drag.ts`). macOS does what the user picked in System
//! Settings > Desktop & Dock > "Double-click a window's title bar to" (`AppleActionOnDoubleClick`: Fill/Zoom, Minimize
//! or Do Nothing), as the Electron app and native windows do. Other systems maximize or restore.
//! Only the windows that have the title bar permissions (`capabilities/default.json`) can call it.
//! Also the place of the window buttons on the top row (`window_button_inset`).

use tauri::Window;

/// The inset of the window buttons (red, yellow, green) for `traffic_light_position`, as Electron's
/// `WINDOW_BUTTON_INSET` (`src/main/window-buttons.ts`). With it macOS 15 and earlier put the middle of the buttons
/// at 20 points from the top: the middle of the top row (38 points of `--left-header-height` under 2 points of
/// padding), where the back and forward arrows and the page title are.
const WINDOW_BUTTON_INSET: (f64, f64) = (12.0, 13.0);
/// macOS 26 and later draw the window buttons in a taller frame: the same inset puts them 4 points higher (measured on
/// macOS 27), above the arrows and the title. This moves them back down.
const TALL_BUTTON_FRAME_SHIFT: f64 = 4.0;

/// The inset of the window buttons for this major macOS version.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn window_button_inset_for(macos_major: isize) -> (f64, f64) {
    let (x, y) = WINDOW_BUTTON_INSET;
    if macos_major >= 26 { (x, y + TALL_BUTTON_FRAME_SHIFT) } else { (x, y) }
}

/// The inset of the window buttons of the app windows on this Mac (`traffic_light_position`).
#[cfg(target_os = "macos")]
pub fn window_button_inset() -> tauri::LogicalPosition<f64> {
    let major = objc2_foundation::NSProcessInfo::processInfo().operatingSystemVersion().majorVersion;
    let (x, y) = window_button_inset_for(major);
    tauri::LogicalPosition::new(x, y)
}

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
    label == "main" || label == "browser-window" || label.starts_with("chat-")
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
    fn the_window_buttons_move_down_on_macos_26_and_later() {
        assert_eq!(window_button_inset_for(15), (12.0, 13.0));
        assert_eq!(window_button_inset_for(26), (12.0, 17.0));
        assert_eq!(window_button_inset_for(27), (12.0, 17.0));
    }

    #[test]
    fn only_title_bar_windows() {
        assert!(allowed("main"));
        assert!(allowed("chat-1"));
        assert!(!allowed("overlay-dictation"));
    }
}
