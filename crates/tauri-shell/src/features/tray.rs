//! The tray (the menu bar icon on macOS): port of `src/main/background-tray.ts`.
//!
//! The icon is there only while the app keeps running in the background (the macOS menu bar switch), while the main
//! window was hidden by "Keep Running" with agents at work, or while members control this computer. Its menu: one
//! disabled line per member in control and "Stop all remote control" (while remote control is on), then "Open
//! CodeBot" and "Quit CodeBot". A click on the icon opens the main window; on macOS the click also shows the
//! menu (Electron's `Tray` with a context menu). Icons: macOS the template image of the menu bar
//! (`build/macos/tray/trayTemplate@2x.png`, 18 points), Windows the app icon at 16 points, Linux at 32.
use std::sync::Mutex;

use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager};

use super::text;

pub const TRAY_ID: &str = "main";
pub const OPEN_ID: &str = "tray-open";
pub const QUIT_ID: &str = "tray-quit";
pub const STOP_REMOTE_ID: &str = "tray-stop-remote-control";
const CONTROLLED_PREFIX: &str = "tray-controlled-";

#[cfg(target_os = "macos")]
const MENU_BAR_ICON: &[u8] = include_bytes!("../../../../build/macos/tray/trayTemplate@2x.png");

/// The state of `createBackgroundTray`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct State {
    pub keep_running_in_background: bool,
    pub hidden_while_working: bool,
    pub remote_control: Vec<String>,
    pub background_engine: bool,
}

impl State {
    /// `update`: the tray exists only for one of its three reasons.
    pub fn wanted(&self) -> bool {
        self.keep_running_in_background
            || self.hidden_while_working
            || self.background_engine
            || !self.remote_control.is_empty()
    }
}

/// One line of the tray menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Line {
    Item { id: String, label: String, enabled: bool },
    Separator,
}

/// `relabel`: the tooltip and the menu lines.
pub fn menu_model(remote_control: &[String], background_engine: bool) -> (&'static str, Vec<Line>) {
    let mut lines = Vec::new();
    let controlled = !remote_control.is_empty();
    if controlled {
        for (index, name) in remote_control.iter().enumerate() {
            lines.push(Line::Item { id: format!("{CONTROLLED_PREFIX}{index}"), label: text::remote_controlled_by(name), enabled: false });
        }
        lines.push(Line::Item { id: STOP_REMOTE_ID.into(), label: text::REMOTE_STOP_ALL.into(), enabled: true });
        lines.push(Line::Separator);
    }
    lines.push(Line::Item { id: OPEN_ID.into(), label: text::TRAY_OPEN.into(), enabled: true });
    lines.push(Line::Separator);
    let quit = if background_engine { text::QUIT_COMPLETELY } else { text::TRAY_QUIT };
    lines.push(Line::Item { id: QUIT_ID.into(), label: quit.into(), enabled: true });
    (if controlled { text::REMOTE_TRAY_TOOLTIP } else { text::TRAY_TOOLTIP }, lines)
}

/// The tray of the app.
#[derive(Default)]
pub struct Tray {
    state: Mutex<State>,
}

impl Tray {
    /// `sync(keepRunningInBackground)`.
    pub fn sync(&self, app: &AppHandle, keep_running_in_background: bool) {
        self.change(app, |state| state.keep_running_in_background = keep_running_in_background);
    }

    /// `setHiddenWhileWorking`.
    pub fn set_hidden_while_working(&self, app: &AppHandle, hidden: bool) {
        self.change(app, |state| state.hidden_while_working = hidden);
    }

    /// `setRemoteControl`: the names of the members who control this computer. The `remoteControlChanged` host event
    /// calls it ([`watch_remote_control`]).
    pub fn set_remote_control(&self, app: &AppHandle, names: Vec<String>) {
        self.change(app, |state| state.remote_control = names);
    }

    pub fn set_background_engine(&self, app: &AppHandle, on: bool) {
        self.change(app, |state| state.background_engine = on);
    }

    pub fn remote_controlled(&self) -> bool {
        !self.state.lock().unwrap_or_else(|e| e.into_inner()).remote_control.is_empty()
    }

    fn change(&self, app: &AppHandle, change: impl FnOnce(&mut State)) {
        let (before, after) = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let before = state.clone();
            change(&mut state);
            (before, state.clone())
        };
        if before == after {
            return;
        }
        let handle = app.clone();
        // Tray icons are made on the main thread.
        let _ = app.run_on_main_thread(move || update(&handle, &after));
    }
}

/// `update` and `relabel`: no icon in the test mode (it would show on the user's screen).
fn update(app: &AppHandle, state: &State) {
    if !state.wanted() || crate::shell::test_mode() {
        let _ = app.remove_tray_by_id(TRAY_ID);
        return;
    }
    let (tooltip, lines) = menu_model(&state.remote_control, state.background_engine);
    let menu = match build_menu(app, &lines) {
        Ok(menu) => menu,
        Err(error) => {
            tracing::warn!(%error, "the tray menu could not be made");
            return;
        }
    };
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        let _ = tray.set_menu(Some(menu));
        let _ = tray.set_tooltip(Some(tooltip));
        return;
    }
    if let Err(error) = create(app, menu, tooltip) {
        tracing::warn!(%error, "the tray icon could not be made");
    }
}

/// `host.on("remoteControlChanged", ...)` and `host.on("remoteControlStarted", ...)`: the tray follows the members who
/// control this computer, and a notification tells when one starts.
pub fn watch_remote_control(app: &AppHandle) {
    let Some(core) = app.try_state::<std::sync::Arc<crate::core::Core>>() else { return };
    let handle = app.clone();
    core.app_services()
        .host_events()
        .subscribe(move |name, args| {
            if name == "remoteControlStarted" {
                super::remote_control::announce(args.get(0).and_then(|name| name.as_str()).unwrap_or_default());
                return;
            }
            if name != "remoteControlChanged" {
                return;
            }
            let names: Vec<String> = args
                .get(0)
                .and_then(|names| names.as_array())
                .map(|names| names.iter().filter_map(|name| name.as_str().map(str::to_string)).collect())
                .unwrap_or_default();
            if let Some(started) = handle.try_state::<super::Started>() {
                started.tray.set_remote_control(&handle, names);
            }
        })
        .keep();
}

#[cfg(not(target_os = "macos"))]
pub fn icon_changed(app: &AppHandle) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(tray) = handle.tray_by_id(TRAY_ID)
            && let Ok(icon) = app_icon(&handle)
        {
            let _ = tray.set_icon(Some(icon));
        }
    });
}

fn build_menu(app: &AppHandle, lines: &[Line]) -> tauri::Result<Menu<tauri::Wry>> {
    let menu = Menu::new(app)?;
    for line in lines {
        match line {
            Line::Item { id, label, enabled } => menu.append(&MenuItem::with_id(app, id, label, *enabled, None::<&str>)?)?,
            Line::Separator => menu.append(&PredefinedMenuItem::separator(app)?)?,
        }
    }
    Ok(menu)
}

fn create(app: &AppHandle, menu: Menu<tauri::Wry>, tooltip: &str) -> tauri::Result<()> {
    let builder = TrayIconBuilder::with_id(TRAY_ID)
        .tooltip(tooltip)
        .menu(&menu)
        .show_menu_on_left_click(cfg!(target_os = "macos"))
        .on_menu_event(|app, event| match event.id.as_ref() {
            OPEN_ID => super::lifecycle::reopen_main_window(app),
            QUIT_ID if super::background_engine_on(app) => super::lifecycle::quit_completely(app),
            QUIT_ID => super::lifecycle::quit(app, "tray"),
            STOP_REMOTE_ID => super::stop_remote_control(app),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            // Electron emits `click` on the press on macOS (then shows the menu) and on the release elsewhere.
            let state = if cfg!(target_os = "macos") { MouseButtonState::Down } else { MouseButtonState::Up };
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state, .. } = event
                && button_state == state
            {
                super::lifecycle::reopen_main_window(tray.app_handle());
            }
        });
    #[cfg(not(target_os = "macos"))]
    let builder = builder.icon(app_icon(app)?);
    #[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
    let tray = builder.build(app)?;
    #[cfg(target_os = "macos")]
    {
        let image = tauri::image::Image::from_bytes(MENU_BAR_ICON)?;
        let icon = tray_icon::Icon::from_rgba_with_scale(image.rgba().to_vec(), image.width(), image.height(), 2.0)?;
        tray.with_inner_tray_icon(move |inner| inner.set_icon_templated(Some(icon)))?
            .map_err(|error| tauri::Error::InvalidIcon(std::io::Error::other(error.to_string())))?;
    }
    Ok(())
}

/// `trayIcon`: the app icon of this variant, in the chosen logo color, at 16 points on Windows (at the scale of the
/// primary display) and 32 on Linux.
#[cfg(not(target_os = "macos"))]
fn app_icon(app: &AppHandle) -> tauri::Result<tauri::image::Image<'static>> {
    let source = match super::app_variant().as_str() {
        "dev" => &include_bytes!("../../../../build/icon-dev.png")[..],
        "preview" => &include_bytes!("../../../../build/icon-preview.png")[..],
        _ => &include_bytes!("../../../../build/icon-production.png")[..],
    };
    let image = match super::app_icon::chosen() {
        Some(image) => image,
        None => tauri::image::Image::from_bytes(source)?,
    };
    let size = if cfg!(windows) {
        let scale = app.primary_monitor().ok().flatten().map_or(1.0, |monitor| monitor.scale_factor());
        (16.0 * scale).round().max(16.0) as u32
    } else {
        32
    };
    let rgba = downscale(image.rgba(), image.width(), image.height(), size);
    Ok(tauri::image::Image::new_owned(rgba, size, size))
}

/// An RGBA image made smaller by area averaging (alpha weighted, so the transparent edge does not darken).
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub fn downscale(rgba: &[u8], width: u32, height: u32, size: u32) -> Vec<u8> {
    let (width, height, size) = (width as usize, height as usize, size.max(1) as usize);
    let mut out = vec![0u8; size * size * 4];
    for ty in 0..size {
        let (y0, y1) = (ty * height / size, ((ty + 1) * height / size).max(ty * height / size + 1).min(height));
        for tx in 0..size {
            let (x0, x1) = (tx * width / size, ((tx + 1) * width / size).max(tx * width / size + 1).min(width));
            let mut sums = [0u64; 4];
            for y in y0..y1 {
                for x in x0..x1 {
                    let pixel = &rgba[(y * width + x) * 4..(y * width + x) * 4 + 4];
                    let alpha = u64::from(pixel[3]);
                    for channel in 0..3 {
                        sums[channel] += u64::from(pixel[channel]) * alpha;
                    }
                    sums[3] += alpha;
                }
            }
            let count = ((y1 - y0) * (x1 - x0)) as u64;
            let target = &mut out[(ty * size + tx) * 4..(ty * size + tx) * 4 + 4];
            for channel in 0..3 {
                if let Some(value) = (sums[channel] + sums[3] / 2).checked_div(sums[3]) {
                    target[channel] = value as u8;
                }
            }
            target[3] = ((sums[3] + count / 2) / count) as u8;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tray_is_there_for_one_of_its_reasons() {
        assert!(!State::default().wanted());
        assert!(State { keep_running_in_background: true, ..State::default() }.wanted());
        assert!(State { hidden_while_working: true, ..State::default() }.wanted());
        assert!(State { remote_control: vec!["Ada".into()], ..State::default() }.wanted());
    }

    #[test]
    fn the_menu_follows_remote_control() {
        let (tooltip, lines) = menu_model(&[], false);
        assert_eq!(tooltip, "CodeBot");
        assert_eq!(
            lines,
            vec![
                Line::Item { id: OPEN_ID.into(), label: "Open CodeBot".into(), enabled: true },
                Line::Separator,
                Line::Item { id: QUIT_ID.into(), label: "Quit CodeBot".into(), enabled: true },
            ]
        );
        let (tooltip, lines) = menu_model(&["Ada".into(), "Linus".into()], false);
        assert_eq!(tooltip, "CodeBot: remote control is on");
        assert_eq!(lines[0], Line::Item { id: "tray-controlled-0".into(), label: "Ada controls this computer".into(), enabled: false });
        assert_eq!(lines[1], Line::Item { id: "tray-controlled-1".into(), label: "Linus controls this computer".into(), enabled: false });
        assert_eq!(lines[2], Line::Item { id: STOP_REMOTE_ID.into(), label: "Stop all remote control".into(), enabled: true });
        assert_eq!(lines[3], Line::Separator);
        assert_eq!(lines.len(), 7);
    }

    #[test]
    fn icons_become_smaller_by_their_average() {
        let mut rgba = Vec::new();
        for pixel in [[255, 0, 0, 255], [0, 0, 255, 255], [0, 255, 0, 0], [255, 255, 255, 255]] {
            rgba.extend_from_slice(&pixel);
        }
        let small = downscale(&rgba, 2, 2, 1);
        assert_eq!(small, vec![170, 85, 170, 191], "the transparent pixel adds no colour");
        let same = downscale(&rgba, 2, 2, 2);
        assert_eq!(same[..8], rgba[..8]);
        assert_eq!(same[8..12], [0, 0, 0, 0], "a transparent pixel has no colour");
        assert_eq!(same[12..], rgba[12..]);
    }

    #[test]
    fn the_electron_rules_are_the_ported_ones() {
        let source = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../src/main/background-tray.ts")).unwrap();
        assert!(source.contains("if (!keepRunningInBackground && !hiddenWhileWorking && remoteControl.length === 0) {"));
        assert!(source.contains("const size = process.platform === \"win32\" ? 16 : 32;"));
        assert!(source.contains("tray.on(\"click\", options.open);"));
    }
}
