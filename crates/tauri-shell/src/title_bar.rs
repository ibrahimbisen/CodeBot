//! A double click on the custom title bar (`web/src/window-drag.ts`). macOS does what the user picked in System
//! Settings > Desktop & Dock > "Double-click a window's title bar to" (`AppleActionOnDoubleClick`: Fill/Zoom, Minimize
//! or Do Nothing), as the Electron app and native windows do. Other systems maximize or restore.
//! Only the windows that have the title bar permissions (`capabilities/default.json`) can call it.

use tauri::Window;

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
    fn only_title_bar_windows() {
        assert!(allowed("main"));
        assert!(allowed("chat-1"));
        assert!(!allowed("overlay-dictation"));
    }
}
