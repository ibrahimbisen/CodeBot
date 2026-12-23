use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow, Window, WindowEvent};
use tokio::sync::{oneshot, watch};

use super::window_state::{self, Rect, Recorder, Size};
use crate::core::Core;
use crate::shell::{self, MAIN_LABEL, REMOTE_WINDOW_PREFIX};

pub const CLOSE_EVENT: &str = "codebot://remote-window-close";
pub const RETURN_EVENT: &str = "codebot://remote-window-return";
const DEFAULT_SIZE: Size = Size { width: 1100, height: 720 };
const MINIMUM_SIZE: Size = Size { width: 640, height: 400 };
const HEADER_HEIGHT: i32 = 38;
const FIT_SHARE: f64 = 0.8;
const PICTURE_LIMIT: f64 = 32_768.0;
const NAME_LIMIT: usize = 256;
const SERVER_ID_LIMIT: usize = 128;
const READY_TIMEOUT: Duration = Duration::from_secs(20);
const START_TIMEOUT: Duration = Duration::from_secs(20);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(8);
const DISCONNECT: &str = "remote-desktop:disconnect";

struct Entry {
    label: String,
    opening: Option<oneshot::Sender<()>>,
    start: watch::Sender<bool>,
    place: Arc<Recorder>,
    fit: bool,
    closing: bool,
    released: bool,
}

#[derive(Default)]
struct Windows(HashMap<String, Entry>);

impl Windows {
    fn server_of(&self, label: &str) -> Option<String> {
        self.0.iter().find(|(_, entry)| entry.label == label).map(|(server, _)| server.clone())
    }

    fn open_label(&self, server_id: &str) -> Option<String> {
        self.0.get(server_id).filter(|entry| !entry.closing).map(|entry| entry.label.clone())
    }

    fn of(&mut self, label: &str) -> Option<&mut Entry> {
        self.0.values_mut().find(|entry| entry.label == label)
    }

    fn start_close(&mut self, label: &str) -> bool {
        match self.of(label) {
            Some(entry) if !entry.closing => {
                entry.closing = true;
                true
            }
            _ => false,
        }
    }

    fn still_closing(&mut self, label: &str) -> bool {
        self.of(label).is_some_and(|entry| entry.closing)
    }

    fn remove(&mut self, label: &str) -> Option<(String, Entry)> {
        let server = self.server_of(label)?;
        self.0.remove(&server).map(|entry| (server, entry))
    }
}

static OPEN: std::sync::LazyLock<Mutex<Windows>> = std::sync::LazyLock::new(Mutex::default);

fn windows() -> MutexGuard<'static, Windows> {
    OPEN.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn label(server_id: &str) -> String {
    let clean: String =
        server_id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect();
    let mut hasher = DefaultHasher::new();
    server_id.hash(&mut hasher);
    format!("{REMOTE_WINDOW_PREFIX}{clean}-{:x}", hasher.finish())
}

fn valid_server(server_id: &str) -> Result<(), String> {
    if server_id.is_empty() || server_id.len() > SERVER_ID_LIMIT { Err("unknown computer".into()) } else { Ok(()) }
}

pub fn fitted_bounds(work_area: Rect, picture_width: f64, picture_height: f64) -> Option<Rect> {
    let sane = |value: f64| value.is_finite() && (1.0..=PICTURE_LIMIT).contains(&value);
    if !sane(picture_width) || !sane(picture_height) {
        return None;
    }
    let width = f64::from(work_area.width) * FIT_SHARE;
    let height = f64::from(work_area.height) * FIT_SHARE - f64::from(HEADER_HEIGHT);
    let scale = (width / picture_width).min(height / picture_height);
    let fit = |length: f64, minimum: i32, limit: i32| (window_state::js_round(length) as i32).max(minimum).min(limit);
    let width = fit(picture_width * scale, MINIMUM_SIZE.width, work_area.width);
    let height = fit(picture_height * scale + f64::from(HEADER_HEIGHT), MINIMUM_SIZE.height, work_area.height);
    Some(Rect::new(
        work_area.x + (work_area.width - width) / 2,
        work_area.y + (work_area.height - height) / 2,
        width,
        height,
    ))
}

fn place_file(app: &AppHandle, label: &str) -> PathBuf {
    crate::user_data_dir(app).join(format!("codebot-{label}-v1.json"))
}

fn from_main(window: &Window) -> Result<(), String> {
    if window.label() == MAIN_LABEL { Ok(()) } else { Err("not allowed".into()) }
}

fn own_server(window: &Window) -> Result<String, String> {
    windows().server_of(window.label()).ok_or_else(|| "not allowed".into())
}

fn show(window: &WebviewWindow) {
    if shell::test_mode() {
        return;
    }
    let _ = window.unminimize();
    let _ = window.show();
    let _ = window.set_focus();
}

fn focus(app: &AppHandle, server_id: &str) -> bool {
    let Some(label) = windows().open_label(server_id) else { return false };
    let Some(window) = app.get_webview_window(&label) else { return false };
    show(&window);
    true
}

fn build(app: &AppHandle, server_id: &str, name: &str, label: &str) -> tauri::Result<oneshot::Receiver<()>> {
    let place = Recorder::new(place_file(app, label));
    let remembered = place.restore();
    let bounds = window_state::bounds_for(app, remembered, DEFAULT_SIZE, MINIMUM_SIZE);
    let (opening, opened) = oneshot::channel();
    let entry = Entry {
        label: label.to_owned(),
        opening: Some(opening),
        start: watch::channel(false).0,
        place,
        fit: remembered.is_none(),
        closing: false,
        released: false,
    };
    windows().0.insert(server_id.to_owned(), entry);
    let query = format!("&window=remote&server={}", url::form_urlencoded::byte_serialize(server_id.as_bytes()).collect::<String>());
    let built = shell::builder(app, label, &query)
        .title(name)
        .position(f64::from(bounds.x), f64::from(bounds.y))
        .inner_size(f64::from(bounds.width), f64::from(bounds.height))
        .min_inner_size(f64::from(MINIMUM_SIZE.width), f64::from(MINIMUM_SIZE.height))
        .build();
    let window = match built {
        Ok(window) => window,
        Err(error) => {
            windows().remove(label);
            return Err(error);
        }
    };
    crate::test_render::order_in(&window);
    super::chat_window_built(&window);
    window_state::place(&window, bounds);
    shell::apply_saved_interface_size(app, &window);
    let (handle, own) = (app.clone(), label.to_owned());
    window.on_window_event(move |event| on_event(&handle, &own, event));
    Ok(opened)
}

#[tauri::command]
pub async fn shell_remote_window_open(window: Window, server_id: String, name: String) -> Result<String, String> {
    from_main(&window)?;
    valid_server(&server_id)?;
    let app = window.app_handle().clone();
    if focus(&app, &server_id) {
        return Ok("focused".into());
    }
    let label = label(&server_id);
    if app.get_webview_window(&label).is_some() {
        return Err("The window of this computer is closing.".into());
    }
    let name: String = name.chars().take(NAME_LIMIT).collect();
    let opened = build(&app, &server_id, &name, &label).map_err(|error| error.to_string())?;
    tracing::info!(label = %label, "a remote window opened");
    match tokio::time::timeout(READY_TIMEOUT, opened).await {
        Ok(Ok(())) => {
            if let Some(window) = app.get_webview_window(&label) {
                show(&window);
            }
            Ok("ready".into())
        }
        _ => {
            destroy(&app, &label);
            Err("The window did not open.".into())
        }
    }
}

#[tauri::command]
pub fn shell_remote_window_start(window: Window, server_id: String) -> Result<(), String> {
    from_main(&window)?;
    if let Some(entry) = windows().0.get(&server_id) {
        entry.start.send_replace(true);
    }
    Ok(())
}

#[tauri::command]
pub fn shell_remote_window_focus(window: Window, server_id: String) -> Result<bool, String> {
    from_main(&window)?;
    Ok(focus(window.app_handle(), &server_id))
}

#[tauri::command]
pub async fn shell_remote_window_ready(window: Window) -> Result<(), String> {
    let mut start = {
        let mut open = windows();
        let entry = open.of(window.label()).ok_or("not allowed")?;
        if let Some(opening) = entry.opening.take() {
            let _ = opening.send(());
        }
        entry.start.subscribe()
    };
    let _ = tokio::time::timeout(START_TIMEOUT, start.wait_for(|started| *started)).await;
    Ok(())
}

#[tauri::command]
pub fn shell_remote_window_fit(window: Window, width: f64, height: f64) -> Result<(), String> {
    let wanted = windows().of(window.label()).map(|entry| std::mem::take(&mut entry.fit)).ok_or("not allowed")?;
    if !wanted || window.is_fullscreen().unwrap_or(false) {
        return Ok(());
    }
    let Some(monitor) = window.current_monitor().ok().flatten() else { return Ok(()) };
    let area = monitor.work_area();
    let scale = monitor.scale_factor();
    let length = |value: f64| window_state::js_round(value / scale) as i32;
    let work_area = Rect::new(
        length(f64::from(area.position.x)),
        length(f64::from(area.position.y)),
        length(f64::from(area.size.width)),
        length(f64::from(area.size.height)),
    );
    if let Some(bounds) = fitted_bounds(work_area, width, height) {
        let _ = window.set_size(tauri::LogicalSize::new(bounds.width, bounds.height));
        let _ = window.set_position(tauri::LogicalPosition::new(bounds.x, bounds.y));
    }
    Ok(())
}

#[tauri::command]
pub fn shell_remote_window_return(window: Window) -> Result<(), String> {
    let server_id = own_server(&window)?;
    let app = window.app_handle();
    if let Some(entry) = windows().of(window.label()) {
        entry.released = true;
        entry.closing = true;
    }
    if let Some(main) = app.get_webview_window(MAIN_LABEL) {
        super::lifecycle::show_main_window(app, &main);
        let _ = app.emit_to(MAIN_LABEL, RETURN_EVENT, json!({ "serverId": server_id }));
    }
    destroy(app, window.label());
    Ok(())
}

#[tauri::command]
pub fn shell_remote_window_close(window: Window) -> Result<(), String> {
    own_server(&window)?;
    if let Some(entry) = windows().of(window.label()) {
        entry.released = true;
        entry.closing = true;
    }
    destroy(window.app_handle(), window.label());
    Ok(())
}

fn destroy(app: &AppHandle, label: &str) {
    if let Some(window) = app.get_webview_window(label) {
        remember(label, &window);
        let _ = window.destroy();
    }
}

fn remember(label: &str, window: &WebviewWindow) {
    let place = windows().of(label).map(|entry| Arc::clone(&entry.place));
    if let Some(place) = place {
        place.flush(window_state::window_bounds(window));
    }
}

pub fn save_all(app: &AppHandle) {
    let labels: Vec<String> = windows().0.values().map(|entry| entry.label.clone()).collect();
    for label in labels {
        if let Some(window) = app.get_webview_window(&label) {
            remember(&label, &window);
        }
    }
}

pub fn close_all(app: &AppHandle) {
    let labels: Vec<String> = windows().0.values().map(|entry| entry.label.clone()).collect();
    for label in labels {
        if let Some(window) = app.get_window(&label) {
            let _ = window.close();
        }
    }
}

fn disconnect_server(app: &AppHandle, server_id: String) {
    let Some(core) = app.try_state::<Arc<Core>>().map(|core| Arc::clone(&core)) else { return };
    tauri::async_runtime::spawn(async move {
        let Ok(list) = core.request("remote-desktop:list", Value::Null).await else { return };
        for session in list.as_array().into_iter().flatten() {
            if session.get("serverId").and_then(Value::as_str) != Some(server_id.as_str()) {
                continue;
            }
            let id = session.get("id").cloned().unwrap_or_default();
            if let Err(error) = core.request(DISCONNECT, id).await {
                tracing::warn!(error = %error.message, "a remote window did not end its session");
            }
        }
    });
}

fn on_event(app: &AppHandle, label: &str, event: &WindowEvent) {
    match event {
        WindowEvent::Moved(_) | WindowEvent::Resized(_) => {
            let place = windows().of(label).map(|entry| Arc::clone(&entry.place));
            if let (Some(place), Some(window)) = (place, app.get_webview_window(label))
                && let Some(bounds) = window_state::window_bounds(&window)
            {
                place.remember(bounds);
            }
        }
        WindowEvent::CloseRequested { api, .. } => {
            api.prevent_close();
            let Some(window) = app.get_webview_window(label) else { return };
            remember(label, &window);
            let loading = windows().of(label).is_some_and(|entry| entry.opening.is_some());
            if loading {
                let _ = window.destroy();
                return;
            }
            if !windows().start_close(label) {
                return;
            }
            if window.is_fullscreen().unwrap_or(false) {
                let _ = window.set_fullscreen(false);
            } else {
                let _ = window.hide();
            }
            let _ = app.emit_to(label, CLOSE_EVENT, Value::Null);
            let (app, label) = (app.clone(), label.to_owned());
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(CLOSE_TIMEOUT).await;
                if windows().still_closing(&label) {
                    destroy(&app, &label);
                }
            });
        }
        WindowEvent::Destroyed => {
            let removed = windows().remove(label);
            if let Some((server_id, entry)) = removed
                && !entry.released
            {
                disconnect_server(app, server_id);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(label: &str) -> Entry {
        Entry {
            label: label.to_owned(),
            opening: None,
            start: watch::channel(false).0,
            place: Recorder::new(PathBuf::from("unused.json")),
            fit: false,
            closing: false,
            released: false,
        }
    }

    #[test]
    fn the_late_close_of_an_old_window_leaves_the_new_window_of_that_computer() {
        let mut open = Windows::default();
        let label = label("server:one");
        open.0.insert("server:one".into(), entry(&label));
        assert!(open.start_close(&label));
        assert!(open.still_closing(&label));
        open.remove(&label);
        open.0.insert("server:one".into(), entry(&label));
        assert!(!open.still_closing(&label));
    }

    #[test]
    fn a_computer_has_one_window_until_it_closes() {
        let mut open = Windows::default();
        let first = label("server:one");
        open.0.insert("server:one".into(), entry(&first));
        assert_eq!(open.open_label("server:one").as_deref(), Some(first.as_str()));
        assert_eq!(open.open_label("server:two"), None);
        assert!(open.start_close(&first), "the first close request starts the close");
        assert!(!open.start_close(&first), "a second one waits for it");
        assert_eq!(open.open_label("server:one"), None, "a window that closes is not brought back");
        assert_eq!(open.server_of(&first).as_deref(), Some("server:one"));
        assert!(open.remove(&first).is_some());
        assert_eq!(open.server_of(&first), None);
        assert!(!open.start_close(MAIN_LABEL), "other windows are not remote windows");
    }

    #[test]
    fn each_computer_has_its_own_label_that_the_shell_trusts_as_an_app_window() {
        let (one, two) = (label("team:a"), label("team_a"));
        assert_ne!(one, two);
        assert!(one.starts_with(REMOTE_WINDOW_PREFIX) && shell::is_app_window(&one));
        assert!(one.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'), "{one}");
        assert!(valid_server("").is_err() && valid_server(&"a".repeat(SERVER_ID_LIMIT + 1)).is_err());
    }

    #[test]
    fn the_first_size_has_the_shape_of_the_remote_screen() {
        let work = Rect::new(0, 25, 1600, 1000);
        let wide = fitted_bounds(work, 2560.0, 1080.0).unwrap();
        assert_eq!(wide, Rect::new(160, 236, 1280, 578));
        let tall = fitted_bounds(work, 1080.0, 1920.0).unwrap();
        assert_eq!((tall.width, tall.height), (640, 800), "the minimum width holds for a narrow screen");
        let second = fitted_bounds(Rect::new(-1920, 0, 1920, 1080), 1920.0, 1080.0).unwrap();
        assert!(second.x >= -1920 && second.x + second.width <= 0, "it stays on its own monitor: {second:?}");
        assert_eq!(fitted_bounds(work, 0.0, 1080.0), None);
        assert_eq!(fitted_bounds(work, f64::NAN, 1080.0), None);
    }

    #[test]
    fn a_saved_place_on_a_missing_monitor_comes_back_on_screen() {
        let laptop = Rect::new(0, 25, 1440, 875);
        let back = window_state::resolve_bounds(
            Some(Rect::new(3000, 100, 900, 700)),
            &[laptop],
            laptop,
            DEFAULT_SIZE,
            MINIMUM_SIZE,
        );
        assert_eq!(back, Rect::new(270, 113, 900, 700));
    }
}
