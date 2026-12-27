use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::{Value, json};

use tauri::{AppHandle, Manager};
use tauri::menu::MenuItemKind;

use crate::features::{app_menu, lifecycle};
use crate::{shell, test_render};

pub const EVENT_LIMIT: usize = 200;
pub const SAVE_DIR_ENV: &str = "CODEBOT_SHELL_TEST_SAVE_DIR";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Modifier {
    Meta,
    Shift,
    Alt,
    Control,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MousePhase {
    Move,
    Down,
    Drag,
    Up,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum InputEvent {
    Key {
        chars: String,
        code: u16,
        #[serde(default)]
        modifiers: Vec<Modifier>,
        #[serde(default)]
        queued: bool,
    },
    Mouse {
        phase: MousePhase,
        x: f64,
        y: f64,
        #[serde(default)]
        modifiers: Vec<Modifier>,
    },
}

pub fn check_events(events: &[InputEvent]) -> Result<(), String> {
    if events.is_empty() || events.len() > EVENT_LIMIT {
        return Err(format!("shell_test_input takes 1 to {EVENT_LIMIT} events."));
    }
    for event in events {
        match event {
            InputEvent::Key { chars, .. } if chars.is_empty() || chars.chars().count() > 4 => {
                return Err("A key event needs 1 to 4 characters.".into());
            }
            InputEvent::Mouse { x, y, .. } if !x.is_finite() || !y.is_finite() || *x < 0.0 || *y < 0.0 => {
                return Err("A mouse event needs a point inside the web view.".into());
            }
            _ => {}
        }
    }
    Ok(())
}

pub fn modifier_flags(modifiers: &[Modifier]) -> usize {
    modifiers.iter().fold(0, |flags, modifier| {
        flags
            | match modifier {
                Modifier::Shift => 1 << 17,
                Modifier::Control => 1 << 18,
                Modifier::Alt => 1 << 19,
                Modifier::Meta => 1 << 20,
            }
    })
}

pub fn view_point(x: f64, y: f64, height: f64, flipped: bool) -> (f64, f64) {
    if flipped { (x, y) } else { (x, height - y) }
}

pub fn save_answer(file_name: Option<&str>) -> Option<Option<PathBuf>> {
    if !shell::test_mode() {
        return None;
    }
    Some(save_answer_in(std::env::var_os(SAVE_DIR_ENV).map(PathBuf::from), file_name))
}

pub fn save_answer_in(dir: Option<PathBuf>, file_name: Option<&str>) -> Option<PathBuf> {
    let dir = dir.filter(|dir| dir.is_absolute() && dir.is_dir())?;
    let name = file_name?;
    let plain = Path::new(name).file_name().filter(|only| *only == OsStr::new(name))?;
    Some(dir.join(plain))
}

fn require_render_mode(command: &str) -> Result<(), String> {
    if test_render::render_mode() {
        return Ok(());
    }
    Err(format!("{command} needs {}=1 and {}=1.", shell::TEST_MODE_ENV, test_render::RENDER_ENV))
}

fn menu_item<R: tauri::Runtime>(items: Vec<MenuItemKind<R>>, id: &str) -> Option<MenuItemKind<R>> {
    items.into_iter().find_map(|item| {
        if item.id() == id {
            return Some(item);
        }
        match &item {
            MenuItemKind::Submenu(submenu) => menu_item(submenu.items().ok()?, id),
            _ => None,
        }
    })
}

#[tauri::command]
pub fn shell_test_menu(app: AppHandle, webview: tauri::Webview, id: String) -> Result<Value, String> {
    require_render_mode("shell_test_menu")?;
    if id == app_menu::QUIT_ID || id == app_menu::QUIT_COMPLETELY_ID {
        return click_later(app, id);
    }
    if id != app_menu::SETTINGS_ID {
        return Err(format!("shell_test_menu clicks only {}.", app_menu::SETTINGS_ID));
    }
    let menu = app.menu().ok_or("The app has no menu.")?;
    let Some(MenuItemKind::MenuItem(item)) = menu_item(menu.items().map_err(|e| e.to_string())?, &id) else {
        return Err(format!("The app menu has no item {id}."));
    };
    if !item.is_enabled().map_err(|e| e.to_string())? {
        return Err(format!("The menu item {id} is off."));
    }
    let window = app.get_webview_window(webview.label()).ok_or("The calling window is gone.")?;
    lifecycle::send_to_window(&window, app_menu::OPEN_SETTINGS, Value::Null);
    Ok(json!({ "item": item.text().map_err(|e| e.to_string())?, "window": window.label() }))
}

fn click_later(app: AppHandle, id: String) -> Result<Value, String> {
    let menu = app.menu().ok_or("The app has no menu.")?;
    if menu_item(menu.items().map_err(|e| e.to_string())?, &id).is_none() {
        return Err(format!("The app menu has no item {id}."));
    }
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(300));
        let handle = app.clone();
        let _ = app.run_on_main_thread(move || {
            let _ = app_menu::handle(&handle, &id, None);
        });
    });
    Ok(Value::Null)
}

#[tauri::command]
pub fn shell_test_window(app: AppHandle, webview: tauri::Webview) -> Result<Value, String> {
    require_render_mode("shell_test_window")?;
    let window = app.get_webview_window(webview.label()).ok_or("The calling window is gone.")?;
    Ok(json!({
        "fullScreen": window.is_fullscreen().map_err(|e| e.to_string())?,
        "focused": window.is_focused().map_err(|e| e.to_string())?,
    }))
}

#[tauri::command]
pub async fn shell_test_processes(webview: tauri::Webview) -> Result<Value, String> {
    require_render_mode("shell_test_processes")?;
    processes(&webview).await
}

#[cfg(target_os = "macos")]
async fn processes(webview: &tauri::Webview) -> Result<Value, String> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    webview
        .with_webview(move |platform| {
            let _ = sender.send(macos::processes(platform.inner()));
        })
        .map_err(|e| e.to_string())?;
    match tokio::time::timeout(std::time::Duration::from_secs(10), receiver).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(_)) => Err("The web view gave no answer.".into()),
        Err(_) => Err("The web view took more than 10 s.".into()),
    }
}

#[cfg(not(target_os = "macos"))]
async fn processes(_webview: &tauri::Webview) -> Result<Value, String> {
    Err("shell_test_processes is not supported on this system yet.".into())
}

/// The clipboard of a test app: a pasteboard of its own, so that a test never reads or changes the person's one.
/// `set` puts a text on it first.
#[tauri::command]
pub async fn shell_test_clipboard(webview: tauri::Webview, set: Option<String>) -> Result<Value, String> {
    require_render_mode("shell_test_clipboard")?;
    #[cfg(target_os = "macos")]
    {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        webview
            .app_handle()
            .run_on_main_thread(move || {
                let _ = sender.send(test_pasteboard::text(set.as_deref()));
            })
            .map_err(|e| e.to_string())?;
        receiver.await.map_err(|e| e.to_string())?
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (webview, set);
        Err("shell_test_clipboard is not supported on this system yet.".into())
    }
}

/// Makes each use of the general pasteboard in this process, also WebKit's, go to a pasteboard of this test app.
/// At the start of `main`, in the test mode only.
#[cfg(target_os = "macos")]
pub fn use_private_pasteboard() {
    test_pasteboard::install();
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod test_pasteboard {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
    use objc2::{msg_send, sel};
    use objc2_app_kit::{NSPasteboard, NSPasteboardNameGeneral, NSPasteboardTypeString};
    use objc2_foundation::NSString;
    use serde_json::{Value, json};

    type Named = unsafe extern "C-unwind" fn(&AnyClass, Sel, &NSString) -> *mut AnyObject;

    static NAMED: OnceLock<Named> = OnceLock::new();
    /// How often something asked for the general pasteboard: shows that a copy came here.
    static ASKS: AtomicUsize = AtomicUsize::new(0);

    fn name() -> Retained<NSString> {
        NSString::from_str(&format!("codebot-test-clipboard-{}", std::process::id()))
    }

    unsafe extern "C-unwind" fn named(class: &AnyClass, selector: Sel, wanted: &NSString) -> *mut AnyObject {
        let Some(original) = NAMED.get() else { return std::ptr::null_mut() };
        if wanted == unsafe { NSPasteboardNameGeneral } {
            ASKS.fetch_add(1, Ordering::Relaxed);
            return unsafe { original(class, selector, &name()) };
        }
        unsafe { original(class, selector, wanted) }
    }

    unsafe extern "C-unwind" fn general(class: &AnyClass, _: Sel) -> *mut AnyObject {
        let Some(original) = NAMED.get() else { return std::ptr::null_mut() };
        ASKS.fetch_add(1, Ordering::Relaxed);
        unsafe { original(class, sel!(pasteboardWithName:), &name()) }
    }

    pub(super) fn install() {
        let Some(class) = AnyClass::get(c"NSPasteboard") else { panic!("no NSPasteboard") };
        let (Some(by_name), Some(of_all)) =
            (class.class_method(sel!(pasteboardWithName:)), class.class_method(sel!(generalPasteboard)))
        else {
            panic!("the test clipboard cannot be made");
        };
        NAMED.get_or_init(|| unsafe { std::mem::transmute::<Imp, Named>(by_name.implementation()) });
        unsafe {
            by_name.set_implementation(std::mem::transmute::<Named, Imp>(named));
            of_all.set_implementation(std::mem::transmute::<unsafe extern "C-unwind" fn(&AnyClass, Sel) -> *mut AnyObject, Imp>(general));
        }
    }

    pub(super) fn text(set: Option<&str>) -> Result<Value, String> {
        let asked = ASKS.load(Ordering::Relaxed);
        // `generalPasteboard` can answer nothing: a sandbox that keeps a test away from the pasteboard service.
        let board: Option<Retained<NSPasteboard>> = unsafe { msg_send![objc2::class!(NSPasteboard), generalPasteboard] };
        let Some(board) = board else { return Ok(json!({ "text": "", "changes": 0, "asks": asked, "blocked": true })) };
        let used = board.name().to_string();
        if used != name().to_string() {
            return Err("The test clipboard is not in use.".into());
        }
        let kind = unsafe { NSPasteboardTypeString };
        if let Some(text) = set {
            board.clearContents();
            board.setString_forType(&NSString::from_str(text), kind);
        }
        let text = board.stringForType(kind).map(|text| text.to_string()).unwrap_or_default();
        Ok(json!({ "text": text, "changes": board.changeCount(), "asks": asked }))
    }
}

#[tauri::command]
pub async fn shell_test_input(webview: tauri::Webview, events: Vec<InputEvent>) -> Result<Value, String> {
    require_render_mode("shell_test_input")?;
    check_events(&events)?;
    let count = events.len();
    send(&webview, events).await?;
    Ok(json!({ "sent": count }))
}

#[cfg(target_os = "macos")]
async fn send(webview: &tauri::Webview, events: Vec<InputEvent>) -> Result<(), String> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    webview
        .with_webview(move |platform| {
            let _ = sender.send(macos::send(platform.ns_window(), platform.inner(), &events));
        })
        .map_err(|e| e.to_string())?;
    match tokio::time::timeout(std::time::Duration::from_secs(10), receiver).await {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => Err("The input ended without an answer.".into()),
        Err(_) => Err("The input took more than 10 s.".into()),
    }
}

#[cfg(not(target_os = "macos"))]
async fn send(_webview: &tauri::Webview, _events: Vec<InputEvent>) -> Result<(), String> {
    Err("shell_test_input is not supported on this system yet.".into())
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod macos {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicIsize, Ordering};

    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, MessageReceiver, Sel};
    use objc2::{msg_send, sel};
    use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSEventType, NSResponder, NSView, NSWindow};
    use objc2_foundation::{NSPoint, NSProcessInfo, NSString};

    use super::{InputEvent, Modifier, MousePhase, modifier_flags, view_point};

    static EVENT_NUMBER: AtomicIsize = AtomicIsize::new(1);

    pub(super) fn send(ns_window: *mut c_void, web_view: *mut c_void, events: &[InputEvent]) -> Result<(), String> {
        let window = unsafe { ns_window.cast::<NSWindow>().as_ref() }.ok_or("The window is gone.")?;
        let view = unsafe { web_view.cast::<NSView>().as_ref() }.ok_or("The web view is gone.")?;
        let responder: &NSResponder = view;
        let first = window.firstResponder();
        if first.as_deref().is_none_or(|current| !std::ptr::eq(current, responder)) {
            window.makeFirstResponder(Some(responder));
        }
        for event in events {
            match event {
                InputEvent::Key { chars, code, modifiers, queued: true } => queue_key(window, chars, *code, modifiers)?,
                InputEvent::Key { chars, code, modifiers, queued: false } => key(window, view, chars, *code, modifiers)?,
                InputEvent::Mouse { phase, x, y, modifiers } => mouse(window, view, *phase, *x, *y, modifiers)?,
            }
        }
        Ok(())
    }

    fn pid_of(object: Option<&AnyObject>, selector: Sel) -> Option<i32> {
        let object = object?;
        let responds: bool = unsafe { msg_send![object, respondsToSelector: selector] };
        if !responds {
            return None;
        }
        let pid: i32 = unsafe { object.send_message(selector, ()) };
        (pid > 0).then_some(pid)
    }

    pub(super) fn processes(web_view: *mut c_void) -> serde_json::Value {
        let view = unsafe { web_view.cast::<AnyObject>().as_ref() };
        let configuration: Option<Retained<AnyObject>> = view.and_then(|view| unsafe { msg_send![view, configuration] });
        let pool: Option<Retained<AnyObject>> =
            configuration.as_deref().and_then(|configuration| unsafe { msg_send![configuration, processPool] });
        let store: Option<Retained<AnyObject>> =
            configuration.as_deref().and_then(|configuration| unsafe { msg_send![configuration, websiteDataStore] });
        let networking = pid_of(store.as_deref(), sel!(_networkProcessIdentifier))
            .or_else(|| pid_of(pool.as_deref(), sel!(_networkProcessIdentifier)));
        let gpu = pid_of(view, sel!(_gpuProcessIdentifier)).or_else(|| pid_of(pool.as_deref(), sel!(_gpuProcessIdentifier)));
        serde_json::json!({
            "webContent": pid_of(view, sel!(_webProcessIdentifier)),
            "gpu": gpu,
            "networking": networking,
        })
    }

    fn flags(modifiers: &[Modifier]) -> NSEventModifierFlags {
        NSEventModifierFlags(modifier_flags(modifiers))
    }

    fn now() -> f64 {
        NSProcessInfo::processInfo().systemUptime()
    }

    pub(super) fn key_event(
        kind: NSEventType,
        window_number: isize,
        chars: &str,
        code: u16,
        modifiers: &[Modifier],
    ) -> Option<Retained<NSEvent>> {
        let text = NSString::from_str(chars);
        let plain = NSString::from_str(&if modifiers.contains(&Modifier::Shift) { chars.to_owned() } else { chars.to_lowercase() });
        NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
            kind,
            NSPoint::new(0.0, 0.0),
            flags(modifiers),
            now(),
            window_number,
            None,
            &text,
            &plain,
            false,
            code,
        )
    }

    fn key(window: &NSWindow, view: &NSView, chars: &str, code: u16, modifiers: &[Modifier]) -> Result<(), String> {
        let number = window.windowNumber();
        let down = key_event(NSEventType::KeyDown, number, chars, code, modifiers).ok_or("No key event.")?;
        let up = key_event(NSEventType::KeyUp, number, chars, code, modifiers).ok_or("No key event.")?;
        // As AppKit routes a ⌘ key: the views (a wry child web view answers NO), then the main menu, then keyDown.
        let taken = modifiers.contains(&Modifier::Meta)
            && (view.performKeyEquivalent(&down)
                || objc2::MainThreadMarker::new().is_some_and(|mtm| {
                    objc2_app_kit::NSApplication::sharedApplication(mtm)
                        .mainMenu()
                        .is_some_and(|menu| menu.performKeyEquivalent(&down))
                }));
        if !taken {
            view.keyDown(&down);
        }
        view.keyUp(&up);
        Ok(())
    }

    fn queue_key(window: &NSWindow, chars: &str, code: u16, modifiers: &[Modifier]) -> Result<(), String> {
        let number = window.windowNumber();
        let mtm = objc2::MainThreadMarker::new().ok_or("The input is not on the main thread.")?;
        let app = objc2_app_kit::NSApplication::sharedApplication(mtm);
        for kind in [NSEventType::KeyDown, NSEventType::KeyUp] {
            let event = key_event(kind, number, chars, code, modifiers).ok_or("No key event.")?;
            app.postEvent_atStart(&event, false);
        }
        Ok(())
    }

    pub(super) fn mouse_event(
        kind: NSEventType,
        location: NSPoint,
        window_number: isize,
        modifiers: &[Modifier],
    ) -> Option<Retained<NSEvent>> {
        let pressed = kind == NSEventType::LeftMouseDown || kind == NSEventType::LeftMouseDragged;
        NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
            kind,
            location,
            flags(modifiers),
            now(),
            window_number,
            None,
            EVENT_NUMBER.fetch_add(1, Ordering::Relaxed),
            if kind == NSEventType::MouseMoved { 0 } else { 1 },
            if pressed { 1.0 } else { 0.0 },
        )
    }

    fn mouse(
        window: &NSWindow,
        view: &NSView,
        phase: MousePhase,
        x: f64,
        y: f64,
        modifiers: &[Modifier],
    ) -> Result<(), String> {
        let (vx, vy) = view_point(x, y, view.bounds().size.height, view.isFlipped());
        let location = view.convertPoint_toView(NSPoint::new(vx, vy), None);
        let kind = match phase {
            MousePhase::Move => NSEventType::MouseMoved,
            MousePhase::Down => NSEventType::LeftMouseDown,
            MousePhase::Drag => NSEventType::LeftMouseDragged,
            MousePhase::Up => NSEventType::LeftMouseUp,
        };
        let event = mouse_event(kind, location, window.windowNumber(), modifiers).ok_or("No mouse event.")?;
        match phase {
            MousePhase::Move => view.mouseMoved(&event),
            MousePhase::Down => view.mouseDown(&event),
            MousePhase::Drag => view.mouseDragged(&event),
            MousePhase::Up => view.mouseUp(&event),
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_process_number_is_read_only_where_the_object_answers_it() {
            let info = NSProcessInfo::processInfo();
            let object: &AnyObject = &info;
            assert_eq!(pid_of(Some(object), sel!(processIdentifier)), Some(std::process::id() as i32));
            assert_eq!(pid_of(Some(object), sel!(_webProcessIdentifier)), None);
            assert_eq!(pid_of(None, sel!(processIdentifier)), None);
            assert_eq!(processes(std::ptr::null_mut()), serde_json::json!({ "webContent": null, "gpu": null, "networking": null }));
        }

        #[test]
        fn key_events_carry_the_characters_code_and_modifiers() {
            let down = key_event(NSEventType::KeyDown, 7, "P", 35, &[Modifier::Meta, Modifier::Shift]).unwrap();
            assert_eq!(down.r#type(), NSEventType::KeyDown);
            assert_eq!(down.keyCode(), 35);
            assert_eq!(down.characters().unwrap().to_string(), "P");
            assert_eq!(down.charactersIgnoringModifiers().unwrap().to_string(), "P");
            let flags = down.modifierFlags();
            assert!(flags.contains(NSEventModifierFlags::Command) && flags.contains(NSEventModifierFlags::Shift));
            assert!(!flags.contains(NSEventModifierFlags::Option));
            let plain = key_event(NSEventType::KeyUp, 7, "K", 40, &[Modifier::Meta]).unwrap();
            assert_eq!(plain.r#type(), NSEventType::KeyUp);
            assert_eq!(plain.charactersIgnoringModifiers().unwrap().to_string(), "k");
        }

        #[test]
        fn mouse_events_press_only_while_the_button_is_down() {
            let at = NSPoint::new(10.0, 20.0);
            let down = mouse_event(NSEventType::LeftMouseDown, at, 7, &[]).unwrap();
            assert_eq!(down.r#type(), NSEventType::LeftMouseDown);
            assert_eq!(down.clickCount(), 1);
            assert!((down.pressure() - 1.0).abs() < f32::EPSILON);
            assert_eq!((down.locationInWindow().x, down.locationInWindow().y), (10.0, 20.0));
            let up = mouse_event(NSEventType::LeftMouseUp, at, 7, &[]).unwrap();
            assert!(up.pressure().abs() < f32::EPSILON);
            let moved = mouse_event(NSEventType::MouseMoved, at, 7, &[]).unwrap();
            assert_eq!(moved.clickCount(), 0);
            assert!(down.eventNumber() < up.eventNumber());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn events(value: Value) -> Result<Vec<InputEvent>, serde_json::Error> {
        serde_json::from_value(value)
    }

    #[test]
    fn events_read_from_the_page() {
        let parsed = events(json!([
            { "kind": "key", "chars": "k", "code": 40, "modifiers": ["meta"] },
            { "kind": "key", "chars": "\u{1b}", "code": 53 },
            { "kind": "mouse", "phase": "down", "x": 10.5, "y": 20 },
            { "kind": "mouse", "phase": "drag", "x": 30, "y": 40, "modifiers": ["shift"] },
        ]))
        .unwrap();
        assert_eq!(
            parsed[0],
            InputEvent::Key { chars: "k".into(), code: 40, modifiers: vec![Modifier::Meta], queued: false }
        );
        assert_eq!(parsed[1], InputEvent::Key { chars: "\u{1b}".into(), code: 53, modifiers: vec![], queued: false });
        assert_eq!(
            parsed[3],
            InputEvent::Mouse { phase: MousePhase::Drag, x: 30.0, y: 40.0, modifiers: vec![Modifier::Shift] }
        );
        assert!(check_events(&parsed).is_ok());
        assert!(events(json!([{ "kind": "key", "chars": "k", "code": 40, "extra": 1 }])).is_err());
        assert!(events(json!([{ "kind": "wheel" }])).is_err());
        assert!(events(json!([{ "kind": "key", "chars": "k", "code": 40, "modifiers": ["hyper"] }])).is_err());
    }

    #[test]
    fn bad_event_lists_are_refused() {
        assert!(check_events(&[]).is_err());
        let key = InputEvent::Key { chars: "a".into(), code: 0, modifiers: vec![], queued: false };
        assert!(check_events(&vec![key.clone(); EVENT_LIMIT]).is_ok());
        assert!(check_events(&vec![key; EVENT_LIMIT + 1]).is_err());
        assert!(check_events(&[InputEvent::Key { chars: String::new(), code: 0, modifiers: vec![], queued: false }]).is_err());
        assert!(check_events(&[InputEvent::Key { chars: "abcde".into(), code: 0, modifiers: vec![], queued: false }]).is_err());
        for (x, y) in [(-1.0, 0.0), (0.0, f64::NAN), (f64::INFINITY, 1.0)] {
            let mouse = InputEvent::Mouse { phase: MousePhase::Down, x, y, modifiers: vec![] };
            assert!(check_events(&[mouse]).is_err(), "{x} {y}");
        }
    }

    #[test]
    fn modifiers_are_the_appkit_flags() {
        assert_eq!(modifier_flags(&[]), 0);
        assert_eq!(modifier_flags(&[Modifier::Meta]), 1 << 20);
        assert_eq!(modifier_flags(&[Modifier::Meta, Modifier::Shift]), (1 << 20) | (1 << 17));
        assert_eq!(modifier_flags(&[Modifier::Alt, Modifier::Control]), (1 << 19) | (1 << 18));
    }

    #[test]
    fn the_test_save_goes_only_into_the_harness_folder() {
        let dir = std::env::temp_dir().join(format!("codebot-test-save-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(save_answer_in(Some(dir.clone()), Some("Board.png")), Some(dir.join("Board.png")));
        assert_eq!(save_answer_in(Some(dir.clone()), Some("板 ✓.svg")), Some(dir.join("板 ✓.svg")));
        for name in ["../Board.png", "a/Board.png", "/tmp/Board.png", "..", ".", ""] {
            assert_eq!(save_answer_in(Some(dir.clone()), Some(name)), None, "{name}");
        }
        assert_eq!(save_answer_in(Some(dir.clone()), None), None);
        assert_eq!(save_answer_in(None, Some("Board.png")), None);
        assert_eq!(save_answer_in(Some(PathBuf::from("relative")), Some("Board.png")), None);
        assert_eq!(save_answer_in(Some(dir.join("missing")), Some("Board.png")), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn page_points_become_view_points() {
        assert_eq!(view_point(10.0, 20.0, 800.0, false), (10.0, 780.0));
        assert_eq!(view_point(10.0, 20.0, 800.0, true), (10.0, 20.0));
    }
}
