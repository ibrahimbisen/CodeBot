//! The app menu: port of `configureApplicationMenu` (`src/main/main-window.ts`).
//!
//! macOS has the menu bar: the app menu (Stop all agents ⌘., Check for Updates…, Settings… ⌘,, Hide, Hide Others, Show
//! All, Quit ⌘Q with the quit guard), the Edit menu of Electron's `editMenu` role (with Paste and Match Style, Delete
//! and the Speech submenu), the View menu (Reload, Force Reload, Toggle Developer Tools, Actual Size ⌘0, Zoom In ⌘=,
//! Zoom Out ⌘-, Toggle Full Screen) and the Window menu of the `windowMenu` role (the window list of the system).
//! Windows and Linux hide the menu bar (Electron `setMenuBarVisibility(false)`), but its keys work: the menu is on each
//! main and chat window, hidden ([`attach`]).
//!
//! Item ids stay the ones of REV-VOBC's `app_menu.rs` for Settings (`app-settings`) and Quit (`app-quit`).
use serde_json::Value;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::{AppHandle, Emitter, Manager, Runtime, Webview, WebviewWindow, Window};

use super::{lifecycle, text};
use crate::shell;

pub const STOP_ALL_AGENTS_ID: &str = "app-stop-all-agents";
pub const CHECK_FOR_UPDATES_ID: &str = "app-check-for-updates";
pub const SETTINGS_ID: &str = "app-settings";
pub const QUIT_ID: &str = "app-quit";
pub const QUIT_COMPLETELY_ID: &str = "app-quit-completely";
pub const RELOAD_ID: &str = "view-reload";
pub const FORCE_RELOAD_ID: &str = "view-force-reload";
pub const TOGGLE_DEVTOOLS_ID: &str = "view-toggle-devtools";
pub const ACTUAL_SIZE_ID: &str = "view-actual-size";
pub const ZOOM_IN_ID: &str = "view-zoom-in";
pub const ZOOM_OUT_ID: &str = "view-zoom-out";
pub const FULLSCREEN_ID: &str = "view-toggle-fullscreen";
pub const MINIMIZE_ID: &str = "window-minimize";
pub const CLOSE_ID: &str = "window-close";
pub const CLOSE_TAB_ID: &str = "window-close-tab";

/// `IPC_ENDPOINTS.app.openSettings` and `openUpdateSettings`.
pub const OPEN_SETTINGS: &str = "app:open-settings";
pub const OPEN_UPDATE_SETTINGS: &str = "app:open-update-settings";

/// The accelerators of the template, in the Tauri (muda) notation, and the ones of Electron's roles.
pub mod keys {
    pub const STOP_ALL_AGENTS: &str = "CmdOrCtrl+.";
    pub const SETTINGS: &str = "CmdOrCtrl+,";
    pub const QUIT_MACOS: &str = "Cmd+Q";
    /// Electron's `quit` role off macOS (`CommandOrControl+Q` on Linux, none on Windows).
    pub const QUIT_LINUX: &str = "Ctrl+Q";
    pub const RELOAD: &str = "CmdOrCtrl+R";
    pub const FORCE_RELOAD: &str = "Shift+CmdOrCtrl+R";
    pub const TOGGLE_DEVTOOLS_MACOS: &str = "Alt+Cmd+I";
    pub const TOGGLE_DEVTOOLS: &str = "Ctrl+Shift+I";
    pub const ACTUAL_SIZE: &str = "CmdOrCtrl+0";
    pub const ZOOM_IN: &str = "CmdOrCtrl+=";
    pub const ZOOM_OUT: &str = "CmdOrCtrl+-";
    pub const FULLSCREEN: &str = "F11";
    pub const FULLSCREEN_MACOS: &str = "Ctrl+Cmd+F";
    pub const MINIMIZE: &str = "Ctrl+M";
    pub const CLOSE: &str = "Alt+F4";
    pub const CLOSE_MACOS: &str = "Shift+Cmd+W";
    pub const CLOSE_TAB_MACOS: &str = "Cmd+W";
}

/// Labels of Electron's menu roles (Electron's own English texts, not in the app catalog).
pub mod roles {
    pub const EDIT: &str = "Edit";
    pub const VIEW: &str = "View";
    pub const WINDOW: &str = "Window";
    pub const SPEECH: &str = "Speech";
    pub const RELOAD: &str = "Reload";
    pub const FORCE_RELOAD: &str = "Force Reload";
    pub const TOGGLE_DEVTOOLS: &str = "Toggle Developer Tools";
    pub const TOGGLE_FULLSCREEN: &str = "Toggle Full Screen";
    pub const HIDE_PREFIX: &str = "Hide";
    pub const HIDE_OTHERS: &str = "Hide Others";
    pub const SHOW_ALL: &str = "Show All";
    /// The `quit` role off macOS: "Exit" on Windows, "Quit" on Linux.
    pub const EXIT_WINDOWS: &str = "Exit";
    pub const QUIT_LINUX: &str = "Quit";
    pub const UNDO: &str = "Undo";
    pub const REDO: &str = "Redo";
    pub const CUT: &str = "Cut";
    pub const COPY: &str = "Copy";
    pub const PASTE: &str = "Paste";
    pub const PASTE_AND_MATCH_STYLE: &str = "Paste and Match Style";
    pub const DELETE: &str = "Delete";
    pub const SELECT_ALL: &str = "Select All";
    pub const START_SPEAKING: &str = "Start Speaking";
    pub const STOP_SPEAKING: &str = "Stop Speaking";
    pub const MINIMIZE: &str = "Minimize";
    pub const ZOOM: &str = "Zoom";
    pub const BRING_ALL_TO_FRONT: &str = "Bring All to Front";
    pub const CLOSE: &str = "Close Window";
    pub const CLOSE_TAB: &str = "Close Tab";
}

/// The interface size steps of the View menu (`InterfaceSizeStep`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SizeStep {
    Default,
    Larger,
    Smaller,
}

impl SizeStep {
    pub fn name(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Larger => "larger",
            Self::Smaller => "smaller",
        }
    }
}

/// The app menu. On macOS it is the app's menu bar; elsewhere [`attach`] gives each main and chat window a copy.
pub fn build<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<Menu<R>> {
    let macos = cfg!(target_os = "macos");
    let separator = || PredefinedMenuItem::separator(app);
    let item = |id: &str, label: &str, key: Option<&str>| MenuItem::with_id(app, id, label, true, key);

    let stop_all = item(STOP_ALL_AGENTS_ID, text::STOP_ALL_AGENTS, Some(keys::STOP_ALL_AGENTS))?;
    let check = item(CHECK_FOR_UPDATES_ID, text::CHECK_FOR_UPDATES, None)?;
    let settings = item(SETTINGS_ID, text::PREFERENCES, Some(keys::SETTINGS))?;
    let name = crate::app_info::NAME;
    let (s1, s2, s3, s4) = (separator()?, separator()?, separator()?, separator()?);
    let app_menu = if macos {
        let hide_label = format!("{} {name}", roles::HIDE_PREFIX);
        let hide = PredefinedMenuItem::hide(app, Some(&hide_label))?;
        let hide_others = PredefinedMenuItem::hide_others(app, Some(roles::HIDE_OTHERS))?;
        let show_all = PredefinedMenuItem::show_all(app, Some(roles::SHOW_ALL))?;
        let quit = item(QUIT_ID, text::QUIT, Some(keys::QUIT_MACOS))?;
        let menu = Submenu::with_items(
            app,
            name,
            true,
            &[&stop_all, &s1, &check, &s2, &settings, &s3, &hide, &hide_others, &show_all, &s4, &quit],
        )?;
        if super::background_engine_on(app) {
            menu.append(&item(QUIT_COMPLETELY_ID, text::QUIT_COMPLETELY, None)?)?;
        }
        menu
    } else {
        // Off macOS the hide roles do nothing (`app.hide` is macOS only) and their `Command+H` keys do not exist.
        let (label, key) = if cfg!(windows) { (roles::EXIT_WINDOWS, None) } else { (roles::QUIT_LINUX, Some(keys::QUIT_LINUX)) };
        let quit = item(QUIT_ID, label, key)?;
        Submenu::with_items(app, name, true, &[&stop_all, &s1, &check, &s2, &settings, &s3, &quit])?
    };

    // The Edit role off macOS is the web view's own editing keys (the menu bar is hidden); muda's edit items would send
    // the window messages that WebView2 does not take, so only macOS has the Edit menu.
    let edit_menu = if macos {
        let speech = Submenu::with_items(
            app,
            roles::SPEECH,
            true,
            &[
                &PredefinedMenuItem::start_speaking(app, Some(roles::START_SPEAKING))?,
                &PredefinedMenuItem::stop_speaking(app, Some(roles::STOP_SPEAKING))?,
            ],
        )?;
        Some(Submenu::with_items(
            app,
            roles::EDIT,
            true,
            &[
                &PredefinedMenuItem::undo(app, Some(roles::UNDO))?,
                &PredefinedMenuItem::redo(app, Some(roles::REDO))?,
                &separator()?,
                &PredefinedMenuItem::cut(app, Some(roles::CUT))?,
                &PredefinedMenuItem::copy(app, Some(roles::COPY))?,
                &PredefinedMenuItem::paste(app, Some(roles::PASTE))?,
                &PredefinedMenuItem::paste_and_match_style(app, Some(roles::PASTE_AND_MATCH_STYLE))?,
                &PredefinedMenuItem::delete(app, Some(roles::DELETE))?,
                &PredefinedMenuItem::select_all(app, Some(roles::SELECT_ALL))?,
                &separator()?,
                &speech,
            ],
        )?)
    } else {
        None
    };

    let reload = item(RELOAD_ID, roles::RELOAD, Some(keys::RELOAD))?;
    let force_reload = item(FORCE_RELOAD_ID, roles::FORCE_RELOAD, Some(keys::FORCE_RELOAD))?;
    let devtools_key = if macos { keys::TOGGLE_DEVTOOLS_MACOS } else { keys::TOGGLE_DEVTOOLS };
    let devtools = item(TOGGLE_DEVTOOLS_ID, roles::TOGGLE_DEVTOOLS, Some(devtools_key))?;
    let actual = item(ACTUAL_SIZE_ID, text::ACTUAL_SIZE, Some(keys::ACTUAL_SIZE))?;
    let zoom_in = item(ZOOM_IN_ID, text::ZOOM_IN, Some(keys::ZOOM_IN))?;
    let zoom_out = item(ZOOM_OUT_ID, text::ZOOM_OUT, Some(keys::ZOOM_OUT))?;
    let view_separators = (separator()?, separator()?);
    let fullscreen_key = if macos { keys::FULLSCREEN_MACOS } else { keys::FULLSCREEN };
    let fullscreen = item(FULLSCREEN_ID, roles::TOGGLE_FULLSCREEN, Some(fullscreen_key))?;
    let view_menu = Submenu::with_items(
        app,
        roles::VIEW,
        true,
        &[&reload, &force_reload, &devtools, &view_separators.0, &actual, &zoom_in, &zoom_out, &view_separators.1, &fullscreen],
    )?;

    let close_key = if macos { keys::CLOSE_MACOS } else { keys::CLOSE };
    let close = item(CLOSE_ID, roles::CLOSE, Some(close_key))?;
    let close_tab = item(CLOSE_TAB_ID, roles::CLOSE_TAB, Some(keys::CLOSE_TAB_MACOS).filter(|_| macos))?;
    let window_menu = if macos {
        let menu = Submenu::with_items(
            app,
            roles::WINDOW,
            true,
            &[
                &PredefinedMenuItem::minimize(app, Some(roles::MINIMIZE))?,
                &PredefinedMenuItem::maximize(app, Some(roles::ZOOM))?,
                &close_tab,
                &close,
                &separator()?,
                &PredefinedMenuItem::bring_all_to_front(app, Some(roles::BRING_ALL_TO_FRONT))?,
            ],
        )?;
        #[cfg(target_os = "macos")]
        menu.set_as_windows_menu_for_nsapp()?;
        menu
    } else {
        let minimize = item(MINIMIZE_ID, roles::MINIMIZE, Some(keys::MINIMIZE))?;
        Submenu::with_items(app, roles::WINDOW, true, &[&minimize, &close])?
    };
    match &edit_menu {
        Some(edit_menu) => Menu::with_items(app, &[&app_menu, edit_menu, &view_menu, &window_menu]),
        None => Menu::with_items(app, &[&app_menu, &view_menu, &window_menu]),
    }
}

pub fn install_menu(app: &AppHandle) -> tauri::Result<()> {
    if cfg!(target_os = "macos") {
        app.set_menu(build(app)?)?;
    }
    Ok(())
}

/// Installs the menu: the menu bar on macOS. The menu events go to [`handle`].
pub fn install(app: &AppHandle) -> tauri::Result<()> {
    #[cfg(target_os = "macos")]
    objc2_foundation::NSUserDefaults::standardUserDefaults()
        .setBool_forKey(false, objc2_foundation::ns_string!("NSFullScreenMenuItemEverywhere"));
    install_menu(app)?;
    app.on_menu_event(|app, event| {
        let _ = handle(app, event.id().as_ref(), None);
    });
    Ok(())
}

/// Windows and Linux: the menu on a main or chat window, hidden (its keys work).
pub fn attach(window: &WebviewWindow) {
    if cfg!(target_os = "macos") {
        return;
    }
    match build(window.app_handle()) {
        Ok(menu) => {
            let _ = window.set_menu(menu);
            let _ = window.hide_menu();
        }
        Err(error) => tracing::warn!(%error, "the window menu could not be made"),
    }
}

fn focused_window(app: &AppHandle) -> Option<Window> {
    app.windows().into_values().find(|window| window.is_focused().unwrap_or(false))
}

fn page_of(app: &AppHandle, window: &Window) -> Option<Webview> {
    app.get_webview(window.label())
}

fn send_to_page(app: &AppHandle, label: &str, channel: &str) {
    let _ = app.emit_to(label, shell::IPC_EVENT, serde_json::json!({ "channel": channel, "value": Value::Null }));
}

fn app_window_of(app: &AppHandle, focused: Option<&Window>) -> Option<String> {
    if let Some(window) = focused.filter(|window| {
        shell::is_app_window(window.label()) && !window.label().starts_with(shell::REMOTE_WINDOW_PREFIX)
    }) {
        return Some(window.label().to_owned());
    }
    match app.get_webview_window(shell::MAIN_LABEL) {
        Some(main) => lifecycle::show_main_window(app, &main),
        None => match app.get_window(shell::MAIN_LABEL) {
            Some(main) if !shell::test_mode() => {
                let _ = main.show();
                let _ = main.set_focus();
            }
            Some(_) => {}
            None => return None,
        },
    }
    Some(shell::MAIN_LABEL.to_owned())
}

/// A click on (or the key of) a menu item. True when the id is one of this menu. `focused` names the window of the
/// click (Electron's `item.click(event, window)`); `None`: the focused window of the app (the menu bar's case).
pub fn handle(app: &AppHandle, id: &str, focused: Option<&str>) -> bool {
    let focused = focused.and_then(|label| app.get_window(label)).or_else(|| focused_window(app));
    match id {
        STOP_ALL_AGENTS_ID => super::interrupt_all_agents(app),
        CHECK_FOR_UPDATES_ID => {
            if let Some(label) = app_window_of(app, focused.as_ref()) {
                send_to_page(app, &label, OPEN_UPDATE_SETTINGS);
            }
            super::check_for_updates(app);
        }
        SETTINGS_ID => {
            if let Some(label) = app_window_of(app, focused.as_ref()) {
                send_to_page(app, &label, OPEN_SETTINGS);
            }
        }
        QUIT_COMPLETELY_ID => lifecycle::quit_completely(app),
        QUIT_ID => {
            if super::background_engine_on(app) {
                super::background::hide_all(app);
            } else if !cfg!(target_os = "macos") {
                lifecycle::quit(app, "quit");
            } else if !super::keys::quit_key_pressed() {
                lifecycle::quit(app, "menu");
            } else if !super::quit_guarded(app) || super::keys::second_menu_press() {
                lifecycle::quit(app, "shortcut");
            } else if !super::keys::show_menu_hint(app) {
                lifecycle::confirm_quit_from_shortcut(app);
            }
        }
        RELOAD_ID | FORCE_RELOAD_ID | TOGGLE_DEVTOOLS_ID => {
            if let Some(page) = focused.and_then(|window| page_of(app, &window)) {
                page_role(&page, id);
            }
        }
        FULLSCREEN_ID => {
            if let Some(window) = focused {
                if !super::remote_fullscreen::request_toggle(app, window.label()) {
                    let fullscreen = window.is_fullscreen().unwrap_or(false);
                    let _ = window.set_fullscreen(!fullscreen);
                }
            }
        }
        ACTUAL_SIZE_ID => super::interface_size_step(app, SizeStep::Default),
        ZOOM_IN_ID => super::interface_size_step(app, SizeStep::Larger),
        ZOOM_OUT_ID => super::interface_size_step(app, SizeStep::Smaller),
        MINIMIZE_ID => {
            if let Some(window) = focused {
                let _ = window.minimize();
            }
        }
        CLOSE_ID => {
            if let Some(window) = focused {
                let _ = window.close();
            }
        }
        CLOSE_TAB_ID => {
            if let Some(window) = focused {
                close_tab(app, window.label(), None);
            }
        }
        _ => return false,
    }
    true
}

pub fn close_tab(app: &AppHandle, label: &str, source: Option<&str>) {
    let Some(window) = app.get_window(label) else { return };
    let Some(page) = page_of(app, &window) else {
        let _ = window.close();
        return;
    };
    let source = serde_json::to_string(&source).unwrap_or_else(|_| "null".into());
    let script = format!("window.__codebotCloseTab ? window.__codebotCloseTab({source} ?? undefined) : false");
    let closing = window.clone();
    let asked = page.eval_with_callback(script, move |handled| {
        if handled != "true" {
            let _ = closing.close();
        }
    });
    if asked.is_err() {
        let _ = window.close();
    }
}

fn page_role(page: &Webview, id: &str) {
    match id {
        RELOAD_ID => {
            let _ = page.reload();
        }
        FORCE_RELOAD_ID => force_reload(page),
        TOGGLE_DEVTOOLS_ID => {
            if page.is_devtools_open() {
                page.close_devtools();
            } else {
                page.open_devtools();
            }
        }
        _ => {}
    }
}

/// `webContents.reloadIgnoringCache()`: WebKit's `reloadFromOrigin` on macOS, a plain reload elsewhere.
fn force_reload(window: &Webview) {
    #[cfg(target_os = "macos")]
    {
        let result = window.with_webview(|webview| {
            #[allow(unsafe_code)]
            unsafe {
                let view = webview.inner().cast::<objc2::runtime::AnyObject>();
                if !view.is_null() {
                    let _: Option<objc2::rc::Retained<objc2::runtime::AnyObject>> = objc2::msg_send![&*view, reloadFromOrigin];
                }
            }
        });
        if result.is_ok() {
            return;
        }
    }
    let _ = window.reload();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn electron() -> String {
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../src/main/main-window.ts")).unwrap()
    }

    #[test]
    fn the_template_keys_and_channels_are_the_electron_ones() {
        let source = electron();
        for (electron_key, key) in [
            ("CommandOrControl+.", keys::STOP_ALL_AGENTS),
            ("CommandOrControl+,", keys::SETTINGS),
            ("Command+Q", keys::QUIT_MACOS),
            ("CommandOrControl+0", keys::ACTUAL_SIZE),
            ("CommandOrControl+=", keys::ZOOM_IN),
            ("CommandOrControl+-", keys::ZOOM_OUT),
            ("Alt+F4", keys::CLOSE),
        ] {
            assert!(source.contains(&format!("accelerator: \"{electron_key}\"")), "{electron_key}");
            let expected = electron_key.replace("CommandOrControl", "CmdOrCtrl").replace("Command", "Cmd");
            assert_eq!(key, expected);
        }
        assert!(source.contains("sendToRenderer(candidate, IPC_ENDPOINTS.app.openSettings)"));
        assert!(source.contains("sendToRenderer(target, IPC_ENDPOINTS.app.openUpdateSettings)"));
        for role in ["{ role: \"hide\" }", "{ role: \"hideOthers\" }", "{ role: \"unhide\" }", "{ role: \"editMenu\" }", "{ role: \"reload\" }", "{ role: \"forceReload\" }", "{ role: \"toggleDevTools\" }", "{ role: \"togglefullscreen\" }", "{ role: \"windowMenu\" }"] {
            assert!(source.contains(role), "{role}");
        }
        assert!(source.contains("zoomFocusedContents(interfaceSize, \"default\")"));
        assert!(source.contains("zoomFocusedContents(interfaceSize, \"larger\")"));
        assert!(source.contains("zoomFocusedContents(interfaceSize, \"smaller\")"));
        let contracts = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../packages/contracts/src/ipc-endpoints.ts")).unwrap();
        let events = codebot_core::domain_endpoints::contract_event_channels(&contracts);
        assert!(events.contains(OPEN_SETTINGS) && events.contains(OPEN_UPDATE_SETTINGS));
    }

    #[test]
    fn the_ids_stay_the_ones_of_rev_vobc() {
        assert_eq!(SETTINGS_ID, "app-settings");
        assert_eq!(QUIT_ID, "app-quit");
        assert_eq!(SizeStep::Larger.name(), "larger");
    }
}
