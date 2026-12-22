use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};

use serde_json::{Map, Value, json};
use tauri::{AppHandle, Manager, WebviewWindow, WindowEvent};

use crate::core::Core;
use crate::features::window_state::{self, Rect, Size};
use crate::shell::{self, PAGE_WINDOW_PREFIX};

const STATE_FILE: &str = "codebot-live-page-windows-v1.json";
const DEFAULT_SIZE: Size = Size { width: 900, height: 700 };
const MINIMUM_SIZE: Size = Size { width: 480, height: 360 };
const CASCADE: i32 = 24;
const REMEMBERED: usize = 200;
const PATH_LIMIT: usize = 4096;
const TITLE_LIMIT: usize = 256;

static OPEN: LazyLock<Mutex<Windows>> = LazyLock::new(Mutex::default);
static NUMBER: AtomicU64 = AtomicU64::new(0);

#[derive(Default)]
struct Windows {
    pages: Vec<(String, String)>,
    closing: HashSet<String>,
}

impl Windows {
    fn of(&self, path: &str) -> Option<&str> {
        self.pages
            .iter()
            .find(|(label, page)| page == path && !self.closing.contains(label))
            .map(|(label, _)| label.as_str())
    }

    fn add(&mut self, path: &str) -> String {
        let mut hasher = DefaultHasher::new();
        path.hash(&mut hasher);
        let number = NUMBER.fetch_add(1, Ordering::SeqCst);
        let label = format!("{PAGE_WINDOW_PREFIX}{:x}-{number}", hasher.finish());
        self.pages.push((label.clone(), path.to_owned()));
        label
    }

    fn close(&mut self, label: &str) -> bool {
        self.pages.iter().any(|(known, _)| known == label) && self.closing.insert(label.to_owned())
    }

    fn remove(&mut self, label: &str) {
        self.pages.retain(|(known, _)| known != label);
        self.closing.remove(label);
    }
}

fn windows() -> MutexGuard<'static, Windows> {
    OPEN.lock().unwrap_or_else(PoisonError::into_inner)
}

fn input(value: &Value) -> Result<(&str, String), String> {
    let text = |key: &str| value.get(key).and_then(Value::as_str).filter(|text| !text.trim().is_empty());
    let path = text("path").filter(|path| path.len() <= PATH_LIMIT).ok_or("Invalid live page window input.")?;
    let name = text("name").ok_or("Invalid live page window input.")?.chars().take(TITLE_LIMIT).collect();
    Ok((path, name))
}

fn encode(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

fn stored(file: &Path) -> Map<String, Value> {
    std::fs::read_to_string(file)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default()
}

fn stored_bounds(file: &Path, path: &str) -> Option<Rect> {
    window_state::parse_bounds(&stored(file).get(path)?.to_string())
}

fn store_bounds(file: &Path, path: &str, bounds: Rect) {
    let mut all = stored(file);
    if all.len() >= REMEMBERED && !all.contains_key(path) {
        all.clear();
    }
    let value = json!({ "version": 1, "x": bounds.x, "y": bounds.y, "width": bounds.width, "height": bounds.height });
    all.insert(path.to_owned(), value);
    if let Err(error) = crate::prefs::write_json_atomically(file, &Value::Object(all)) {
        tracing::warn!(%error, "the place of a live page window was not saved");
    }
}

fn state_file(app: &AppHandle) -> PathBuf {
    crate::user_data_dir(app).join(STATE_FILE)
}

fn save(app: &AppHandle, label: &str) {
    let path = windows().pages.iter().find(|(known, _)| known == label).map(|(_, path)| path.clone());
    if let (Some(path), Some(window)) = (path, app.get_webview_window(label))
        && let Some(bounds) = place_of(&window)
    {
        store_bounds(&state_file(app), &path, bounds);
    }
}

fn place_of(window: &WebviewWindow) -> Option<Rect> {
    let bounds = window_state::window_bounds(window)?;
    if !cfg!(target_os = "macos") {
        return Some(bounds);
    }
    let (outer, inner) = (window.outer_size().ok()?, window.inner_size().ok()?);
    Some(without_title_bar(bounds, outer.height.saturating_sub(inner.height), window.scale_factor().ok()?))
}

fn without_title_bar(bounds: Rect, title_bar: u32, scale: f64) -> Rect {
    let title_bar = window_state::js_round(f64::from(title_bar) / scale) as i32;
    Rect { height: bounds.height - title_bar, ..bounds }
}

pub fn save_all(app: &AppHandle) {
    let labels: Vec<String> = windows().pages.iter().map(|(label, _)| label.clone()).collect();
    for label in labels {
        save(app, &label);
    }
}

pub fn open(app: &AppHandle, value: &Value) -> Result<Value, String> {
    let (path, name) = input(value)?;
    if !super::enabled() {
        return Err("Live pages are not available.".into());
    }
    let existing = windows().of(path).map(str::to_owned);
    if let Some(window) = existing.and_then(|label| app.get_webview_window(&label)) {
        if !shell::test_mode() {
            let _ = window.unminimize();
            let _ = window.show();
            let _ = window.set_focus();
        }
        return Ok(Value::Null);
    }
    build(app, path, &name).map(|()| Value::Null).map_err(|error| error.to_string())
}

fn build(app: &AppHandle, path: &str, name: &str) -> tauri::Result<()> {
    let (label, others) = {
        let mut open = windows();
        let others = i32::try_from(open.pages.len() % 8).unwrap_or(0);
        (open.add(path), others)
    };
    let remembered = stored_bounds(&state_file(app), path);
    let mut bounds = window_state::bounds_for(app, remembered, DEFAULT_SIZE, MINIMUM_SIZE);
    if remembered.is_none() {
        bounds.x += others * CASCADE;
        bounds.y += others * CASCADE;
    }
    let query = format!("&window=live-page&path={}&name={}", encode(path), encode(name));
    let builder = shell::builder(app, &label, &query)
        .title(name)
        .position(f64::from(bounds.x), f64::from(bounds.y))
        .inner_size(f64::from(bounds.width), f64::from(bounds.height))
        .min_inner_size(f64::from(MINIMUM_SIZE.width), f64::from(MINIMUM_SIZE.height))
        .decorations(true);
    #[cfg(target_os = "macos")]
    let builder = builder.title_bar_style(tauri::TitleBarStyle::Transparent).hidden_title(false);
    let window = match builder.build() {
        Ok(window) => window,
        Err(error) => {
            windows().remove(&label);
            return Err(error);
        }
    };
    crate::test_render::order_in(&window);
    crate::features::chat_window_built(&window);
    window_state::place(&window, bounds);
    shell::apply_saved_interface_size(app, &window);
    let handle = app.clone();
    window.on_window_event(move |event| on_event(&handle, &label, event));
    Ok(())
}

fn on_event(app: &AppHandle, label: &str, event: &WindowEvent) {
    match event {
        WindowEvent::CloseRequested { api, .. } => {
            save(app, label);
            let Some(core) = app.try_state::<Arc<Core>>().map(|core| Arc::clone(&core)) else { return };
            api.prevent_close();
            if !windows().close(label) {
                return;
            }
            if let Some(window) = app.get_window(label) {
                let _ = window.hide();
            }
            let (app, label) = (app.clone(), label.to_owned());
            tauri::async_runtime::spawn(async move {
                let release = json!({ "window": label, "closed": true });
                if let Err(error) = core.request(codebot_core::channels::live_pages::RELEASE, release).await {
                    tracing::warn!(error = %error.message, "a live page window did not close its page");
                }
                if let Some(window) = app.get_window(&label) {
                    let _ = window.destroy();
                }
            });
        }
        WindowEvent::Destroyed => windows().remove(label),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_has_one_window_until_it_closes() {
        let mut open = Windows::default();
        let first = open.add("/Live pages/Plan.live");
        assert!(first.starts_with(PAGE_WINDOW_PREFIX) && !super::super::is_live_page(&first));
        assert_eq!(open.of("/Live pages/Plan.live"), Some(first.as_str()));
        assert_eq!(open.of("/Live pages/Other.live"), None);
        assert!(open.close(&first), "the first close request starts the close");
        assert!(!open.close(&first), "a second one waits for it");
        assert_eq!(open.of("/Live pages/Plan.live"), None, "a window that closes is not brought back");
        let second = open.add("/Live pages/Plan.live");
        assert_ne!(first, second);
        open.remove(&first);
        assert_eq!(open.of("/Live pages/Plan.live"), Some(second.as_str()));
        assert!(!open.close("main"), "other windows are not page windows");
    }

    #[test]
    fn the_window_input_needs_a_path_and_a_name() {
        let good = json!({ "path": "/a.live", "name": "a".repeat(400) });
        assert_eq!(input(&good).map(|(path, name)| (path.to_owned(), name.len())), Ok(("/a.live".into(), TITLE_LIMIT)));
        for bad in [json!(null), json!({ "path": "/a" }), json!({ "path": " ", "name": "a" })] {
            assert!(input(&bad).is_err(), "{bad}");
        }
        assert_eq!(encode("/a b&x=1#é"), "%2Fa+b%26x%3D1%23%C3%A9");
    }

    #[test]
    fn a_saved_height_does_not_count_the_title_bar() {
        assert_eq!(without_title_bar(Rect::new(10, 20, 900, 732), 64, 2.0), Rect::new(10, 20, 900, 700));
        assert_eq!(without_title_bar(Rect::new(10, 20, 900, 700), 0, 1.0), Rect::new(10, 20, 900, 700));
    }

    #[test]
    fn a_place_is_kept_for_each_page_and_returns_from_a_missing_monitor() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(STATE_FILE);
        assert_eq!(stored_bounds(&file, "/a"), None);
        store_bounds(&file, "/a", Rect::new(3000, 100, 900, 700));
        store_bounds(&file, "/b", Rect::new(10, 30, 600, 500));
        assert_eq!(stored_bounds(&file, "/a"), Some(Rect::new(3000, 100, 900, 700)));
        assert_eq!(stored_bounds(&file, "/b"), Some(Rect::new(10, 30, 600, 500)));
        let laptop = Rect::new(0, 25, 1440, 875);
        let back = window_state::resolve_bounds(stored_bounds(&file, "/a"), &[laptop], laptop, DEFAULT_SIZE, MINIMUM_SIZE);
        assert_eq!(back, Rect::new(270, 113, 900, 700), "the monitor is gone: centred on the screen that is left");
    }
}
