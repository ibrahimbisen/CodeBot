use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow, Window, WindowEvent};

#[cfg(target_os = "macos")]
use super::remote_fullscreen_bar as bar;
use super::remote_fullscreen_bar::BarItem;
use crate::{overlays, shell};

pub const STATE_EVENT: &str = "codebot://remote-fullscreen";
pub const TOGGLE_EVENT: &str = "codebot://remote-fullscreen-toggle";
pub const POINTER_EVENT: &str = "codebot://remote-fullscreen-pointer";
pub const ACTION_EVENT: &str = "codebot://remote-fullscreen-action";
const SETTLE: Duration = Duration::from_secs(3);
const POINTER_POLL: Duration = Duration::from_millis(60);
const POINTER_REACH: f64 = 200.0;

#[derive(Clone, Copy, Debug)]
pub struct Session {
    on: bool,
    was_fullscreen: bool,
    seen: bool,
    pending: Option<(bool, Instant)>,
}

impl Session {
    pub fn new(fullscreen: bool) -> Self {
        Self { on: false, was_fullscreen: false, seen: fullscreen, pending: None }
    }

    pub fn on(&self) -> bool {
        self.on
    }

    fn target(&self, fullscreen: bool) -> bool {
        self.pending.map_or(fullscreen, |(target, _)| target)
    }

    fn change(&mut self, target: bool, now: Instant) -> Option<bool> {
        self.pending = Some((target, now));
        self.seen = target;
        Some(target)
    }

    pub fn enter(&mut self, fullscreen: bool, now: Instant) -> Option<bool> {
        if self.on {
            return None;
        }
        self.on = true;
        self.was_fullscreen = self.target(fullscreen);
        if self.was_fullscreen { None } else { self.change(true, now) }
    }

    pub fn leave(&mut self, now: Instant) -> Option<bool> {
        if !self.on {
            return None;
        }
        self.on = false;
        if self.was_fullscreen { None } else { self.change(false, now) }
    }

    pub fn observe(&mut self, fullscreen: bool, now: Instant) -> Option<bool> {
        if let Some((target, since)) = self.pending {
            if fullscreen == target {
                self.pending = None;
                self.seen = fullscreen;
                return None;
            }
            if now.duration_since(since) < SETTLE {
                return None;
            }
            self.pending = None;
        }
        if fullscreen == self.seen {
            return None;
        }
        self.seen = fullscreen;
        if fullscreen == self.on {
            return None;
        }
        self.on = fullscreen;
        self.was_fullscreen = false;
        Some(fullscreen)
    }
}

static SESSIONS: Mutex<Option<HashMap<String, Session>>> = Mutex::new(None);
static WATCH: AtomicU64 = AtomicU64::new(0);
static WATCHED: Mutex<Option<HashMap<String, u64>>> = Mutex::new(None);

fn sessions() -> MutexGuard<'static, Option<HashMap<String, Session>>> {
    SESSIONS.lock().unwrap_or_else(|error| error.into_inner())
}

fn with_session<T>(label: &str, work: impl FnOnce(&mut Session) -> T) -> Option<T> {
    sessions().as_mut()?.get_mut(label).map(work)
}

fn watched() -> MutexGuard<'static, Option<HashMap<String, u64>>> {
    WATCHED.lock().unwrap_or_else(|error| error.into_inner())
}

fn start_watch(label: &str) -> u64 {
    let generation = WATCH.fetch_add(1, Ordering::SeqCst) + 1;
    watched().get_or_insert_default().insert(label.to_owned(), generation);
    generation
}

fn stop_watch(label: &str) {
    if let Some(watched) = watched().as_mut() {
        watched.remove(label);
    }
}

fn watches(label: &str, generation: u64) -> bool {
    watched().as_ref().and_then(|watched| watched.get(label)) == Some(&generation)
}

fn full_screen_windows() -> Vec<String> {
    let sessions = sessions();
    sessions.iter().flatten().filter(|(_, session)| session.on()).map(|(label, _)| label.clone()).collect()
}

pub fn active(label: &str) -> bool {
    with_session(label, |session| session.on()).unwrap_or(false)
}

pub fn request_toggle(app: &AppHandle, label: &str) -> bool {
    if with_session(label, |_| ()).is_none() {
        return false;
    }
    let _ = app.emit_to(label, TOGGLE_EVENT, Value::Null);
    true
}

fn set_window(app: &AppHandle, label: &str, fullscreen: Option<bool>) {
    if let (Some(fullscreen), Some(window)) = (fullscreen, app.get_window(label)) {
        let _ = window.set_fullscreen(fullscreen);
    }
}

fn announce(app: &AppHandle, label: &str, on: bool) {
    overlays::cloak(app, full_screen_windows());
    if on {
        watch_pointer(app.clone(), label.to_owned());
    } else {
        stop_watch(label);
        remove_bar(app, label);
    }
    let _ = app.emit_to(label, STATE_EVENT, json!({ "on": on }));
}

#[cfg(target_os = "macos")]
fn remove_bar(app: &AppHandle, label: &str) {
    let label = label.to_owned();
    let _ = app.run_on_main_thread(move || bar::remove(&label));
}

#[cfg(not(target_os = "macos"))]
fn remove_bar(_app: &AppHandle, _label: &str) {}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn native_window(window: &WebviewWindow) -> Option<&objc2_app_kit::NSWindow> {
    unsafe { window.ns_window().ok()?.cast::<objc2_app_kit::NSWindow>().as_ref() }
}

#[cfg(target_os = "macos")]
fn show_bar(app: &AppHandle, label: &str, items: &[BarItem]) {
    if !active(label) {
        return;
    }
    let Some(window) = app.get_webview_window(label) else {
        return;
    };
    let Some(ns_window) = native_window(&window) else {
        return;
    };
    let (handle, target) = (app.clone(), label.to_owned());
    let press = Box::new(move |id: &str| {
        let Some(window) = handle.get_webview_window(&target) else {
            return;
        };
        let Some(ns_window) = native_window(&window) else {
            return;
        };
        ns_window.makeKeyWindow();
        let inset = bar::covered(ns_window);
        let height = ns_window.frame().size.height;
        let _ = handle.emit_to(target.as_str(), ACTION_EVENT, json!({ "id": id, "inset": inset, "height": height }));
    });
    bar::show(label, ns_window, items, press);
}

#[tauri::command]
pub fn shell_remote_fullscreen_bar(window: Window, items: Vec<BarItem>) -> Result<(), String> {
    allowed(&window)?;
    #[cfg(target_os = "macos")]
    {
        let (app, label) = (window.app_handle().clone(), window.label().to_owned());
        let handle = app.clone();
        app.run_on_main_thread(move || show_bar(&handle, &label, &items)).map_err(|error| error.to_string())?;
    }
    #[cfg(not(target_os = "macos"))]
    drop(items);
    Ok(())
}

fn leave(app: &AppHandle, label: &str) {
    if let Some(Some(change)) = with_session(label, |session| session.on().then(|| session.leave(Instant::now()))) {
        set_window(app, label, change);
        announce(app, label, false);
    }
}

fn end(app: &AppHandle, label: &str) {
    let Some(mut session) = sessions().as_mut().and_then(|sessions| sessions.remove(label)) else {
        return;
    };
    if session.on() {
        set_window(app, label, session.leave(Instant::now()));
        announce(app, label, false);
    }
}

pub fn reset(app: &AppHandle, label: &str) {
    end(app, label);
}

pub fn on_window_event(window: &Window, event: &WindowEvent) {
    let label = window.label();
    match event {
        WindowEvent::Resized(_) => {
            let fullscreen = window.is_fullscreen().unwrap_or(false);
            if let Some(Some(on)) = with_session(label, |session| session.observe(fullscreen, Instant::now())) {
                announce(window.app_handle(), label, on);
            }
        }
        WindowEvent::CloseRequested { .. } => leave(window.app_handle(), label),
        WindowEvent::Destroyed => end(window.app_handle(), label),
        _ => {}
    }
}

fn allowed(window: &Window) -> Result<(), String> {
    if shell::is_app_window(window.label()) { Ok(()) } else { Err("not allowed".into()) }
}

#[tauri::command]
pub fn shell_remote_fullscreen_session(window: Window, open: bool) -> Result<(), String> {
    allowed(&window)?;
    let label = window.label();
    if open {
        let fullscreen = window.is_fullscreen().unwrap_or(false);
        sessions().get_or_insert_default().entry(label.to_owned()).or_insert_with(|| Session::new(fullscreen));
    } else {
        end(window.app_handle(), label);
    }
    Ok(())
}

#[tauri::command]
pub fn shell_remote_fullscreen_set(window: Window, on: bool) -> Result<(), String> {
    allowed(&window)?;
    let (app, label) = (window.app_handle(), window.label());
    let fullscreen = window.is_fullscreen().unwrap_or(false);
    let change = with_session(label, |session| {
        if session.on() == on {
            return None;
        }
        let now = Instant::now();
        Some(if on { session.enter(fullscreen, now) } else { session.leave(now) })
    })
    .flatten();
    if let Some(target) = change {
        if on {
            announce(app, label, true);
            set_window(app, label, target);
        } else {
            set_window(app, label, target);
            announce(app, label, false);
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pointer {
    pub y: Option<f64>,
    pub height: f64,
    pub covered: f64,
}

impl Pointer {
    pub fn near_top(x: f64, y: f64, width: f64, height: f64) -> Self {
        let near = x >= 0.0 && x <= width && y <= POINTER_REACH;
        Self { y: near.then(|| y.max(0.0).round()), height: height.round(), covered: 0.0 }
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn sample_pointer(window: &WebviewWindow) -> Option<Pointer> {
    use objc2::runtime::AnyObject;
    use objc2_foundation::{NSPoint, NSRect};

    let ns_window = window.ns_window().ok()?;
    let ns_window = unsafe { ns_window.cast::<AnyObject>().as_ref() }?;
    let events = objc2::runtime::AnyClass::get(c"NSEvent")?;
    let mouse: NSPoint = unsafe { objc2::msg_send![events, mouseLocation] };
    let frame: NSRect = unsafe { objc2::msg_send![ns_window, frame] };
    let screen: *mut AnyObject = unsafe { objc2::msg_send![ns_window, screen] };
    let screen: NSRect = unsafe { objc2::msg_send![screen.as_ref()?, frame] };
    let on_screen = mouse.x >= screen.origin.x
        && mouse.x <= screen.origin.x + screen.size.width
        && mouse.y >= screen.origin.y
        && mouse.y <= screen.origin.y + screen.size.height;
    let y = if on_screen { frame.origin.y + frame.size.height - mouse.y } else { f64::INFINITY };
    let pointer = Pointer::near_top(mouse.x - frame.origin.x, y, frame.size.width, frame.size.height);
    let covered = native_window(window).map_or(0.0, |ns_window| bar::sync(window.label(), ns_window));
    Some(Pointer { covered, ..pointer })
}

#[cfg(not(target_os = "macos"))]
fn sample_pointer(window: &WebviewWindow) -> Option<Pointer> {
    let cursor = window.cursor_position().ok()?;
    let origin = window.inner_position().ok()?;
    let size = window.inner_size().ok()?;
    let y = cursor.y - f64::from(origin.y);
    let y = if y < 0.0 { f64::INFINITY } else { y };
    Some(Pointer::near_top(cursor.x - f64::from(origin.x), y, f64::from(size.width), f64::from(size.height)))
}

fn watch_pointer(app: AppHandle, label: String) {
    let generation = start_watch(&label);
    let last = std::sync::Arc::new(Mutex::new(None::<Pointer>));
    std::thread::spawn(move || {
        while watches(&label, generation) {
            std::thread::sleep(POINTER_POLL);
            let (handle, label, last) = (app.clone(), label.clone(), last.clone());
            let sent = app.run_on_main_thread(move || {
                if !active(&label) {
                    return;
                }
                let Some(pointer) = handle.get_webview_window(&label).and_then(|window| sample_pointer(&window)) else {
                    return;
                };
                let mut last = last.lock().unwrap_or_else(|error| error.into_inner());
                if *last != Some(pointer) {
                    *last = Some(pointer);
                    let _ = handle.emit_to(
                        label.as_str(),
                        POINTER_EVENT,
                        json!({ "y": pointer.y, "height": pointer.height, "covered": pointer.covered }),
                    );
                }
            });
            if sent.is_err() {
                break;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_normal_window_becomes_fullscreen_and_comes_back() {
        let now = Instant::now();
        let mut session = Session::new(false);
        assert_eq!(session.enter(false, now), Some(true));
        assert_eq!(session.observe(true, now), None);
        assert_eq!(session.enter(true, now), None);
        assert_eq!(session.leave(now), Some(false));
        assert_eq!(session.observe(true, now), None, "the exit animation still reports fullscreen");
        assert!(!session.on());
        assert_eq!(session.observe(false, now), None);
    }

    #[test]
    fn a_window_that_was_fullscreen_stays_fullscreen() {
        let now = Instant::now();
        let mut session = Session::new(true);
        assert_eq!(session.enter(true, now), None);
        assert!(session.on());
        assert_eq!(session.leave(now), None);
        assert!(!session.on());
    }

    #[test]
    fn a_change_by_the_system_switches_the_mode() {
        let now = Instant::now();
        let mut session = Session::new(false);
        assert_eq!(session.observe(true, now), Some(true));
        assert_eq!(session.leave(now), Some(false));
        assert_eq!(session.observe(false, now), None);
        assert_eq!(session.observe(true, now), Some(true));
        assert_eq!(session.observe(false, now), Some(false));
    }

    #[test]
    fn a_second_change_during_the_animation_keeps_the_first_window_state() {
        let now = Instant::now();
        let mut session = Session::new(false);
        session.enter(false, now);
        session.leave(now);
        assert_eq!(session.enter(true, now), Some(true), "the window is on its way out, so it is not fullscreen");
        assert_eq!(session.leave(now), Some(false));
    }

    #[test]
    fn each_full_screen_window_keeps_its_own_pointer_watch() {
        let one = start_watch("watch-one");
        let two = start_watch("watch-two");
        assert!(watches("watch-one", one) && watches("watch-two", two));
        stop_watch("watch-two");
        assert!(watches("watch-one", one), "the other window keeps its watch");
        assert!(!watches("watch-two", two));
        let again = start_watch("watch-one");
        assert!(!watches("watch-one", one) && watches("watch-one", again));
        stop_watch("watch-one");
    }

    #[test]
    fn only_a_pointer_near_the_top_of_the_window_is_reported() {
        assert_eq!(Pointer::near_top(10.0, 0.4, 100.0, 900.0).y, Some(0.0));
        assert_eq!(Pointer::near_top(10.0, -30.0, 100.0, 900.0).y, Some(0.0));
        assert_eq!(Pointer::near_top(10.0, 500.0, 100.0, 900.0).y, None);
        assert_eq!(Pointer::near_top(120.0, 0.0, 100.0, 900.0).y, None);
    }
}
