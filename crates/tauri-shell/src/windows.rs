//! The shell's part in the core channels that keep state for each window (Electron's `event.sender` and the
//! `WebContents` events of `src/main/ipc/explorer-handlers.ts` and `src/main/ipc/voice-handlers.ts`; review RP-003 and
//! W-9).
//!
//! - Who calls: `explorer:watch` and `explorer:unwatch` read the window from `subscriber` (`subscriber(event.sender)`),
//!   `voice:start-live` and `voice:stop-live` from `sender` (`watchLiveOwner(event.sender, ...)`). The shell writes the
//!   caller's web view label there and replaces a value that the page sent ([`stamp`]), so a page never acts for
//!   another window.
//!   `local-model-servers:watch` reads it from `subscriber` too (`${event.sender.id}:${watchId}` of
//!   `src/main/ipc/local-model-servers-handlers.ts`).
//! - To whom: `explorer:changed` goes to the watching window only (`notify(event.sender)`). The core names it in the
//!   `subscriber` field, which the shell removes before the page sees the change ([`addressed`]).
//!   `local-model-servers:statuses` comes as `{ subscriber, payload }`: that window gets the `payload` only.
//! - The end of a page: a window that starts to load another document (`did-start-navigation` of the main frame, not
//!   in the same document) or loses its web content process (`render-process-gone`) ends its watches
//!   (`workspace:explorer.release`) and its live voice sessions (`voice:live.release`). A window that closes
//!   (`destroyed`) ends them too, with `voice:live.destroyed`, which also fails a live start that it still waits for,
//!   and ends its local model server watches (`local-model-servers:watch.release`; a reload keeps them, as Electron's
//!   `sender.once("destroyed")`).
//! - The main window's focus: `mainWindowFocus` `[focused]` on `AppServices::shell_events()` for the account's profile
//!   refresh (`mainWindow.on("focus")` and `on("blur")` of `src/main/application-services.ts`, and once at the start
//!   when the main window has the focus). A value is sent only when it changes.
//! - The focus of the app: `appFocus` `[focused]` for the joined servers, true when any app window has the focus
//!   (`browser-window-focus` and `browser-window-blur` of `src/main/index.ts`).
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use codebot_app_services::{APP_FOCUS, MAIN_WINDOW_FOCUS};
use codebot_core::channels::{live_pages, local_model_servers};
use serde_json::{Value, json};
use tauri::webview::{PageLoadEvent, PageLoadPayload};
use tauri::{AppHandle, Manager, Webview, Window, WindowEvent};

use crate::core::Core;
use crate::shell;

/// The field of the window in the explorer's watch calls and `explorer:changed` (`crates/workspace`).
const SUBSCRIBER: &str = "subscriber";
const PAGE_CALLER: &str = "window";
const PAGE_EVENT: &str = "live-pages:changed";

/// For each core channel that keeps state for each window: the field of its params that names the calling window.
pub const CALLER_FIELDS: [(&str, &str); 9] = [
    ("live-pages:open", PAGE_CALLER),
    ("live-pages:close", PAGE_CALLER),
    ("live-pages:reload", PAGE_CALLER),
    ("live-pages:place", PAGE_CALLER),
    ("explorer:watch", SUBSCRIBER),
    ("explorer:unwatch", SUBSCRIBER),
    ("voice:start-live", codebot_voice::live::SENDER_FIELD),
    ("voice:stop-live", codebot_voice::live::SENDER_FIELD),
    ("local-model-servers:watch", local_model_servers::SUBSCRIBER),
];

/// The event of the core that goes to one window only, named in its `subscriber` field.
const WINDOW_EVENT: &str = "explorer:changed";

/// The statuses of a local model server watch: `{ subscriber, payload }`, the window gets `payload`
/// (`codebot_core::channels::local_model_servers`).
const LOCAL_MODEL_STATUSES: &str = "local-model-servers:statuses";

/// The core method that ends every watch of a window (`explorer.unwatchAll(id)`).
pub const EXPLORER_RELEASE: &str = "workspace:explorer.release";

/// The params of a renderer call with the caller's web view label in the field of [`CALLER_FIELDS`]. A value that the
/// page sent in that field is replaced. Other channels, and params that are no object (the core refuses them), stay as
/// they are.
pub fn stamp(channel: &str, label: &str, mut params: Value) -> Value {
    let field = CALLER_FIELDS.iter().find(|(name, _)| *name == channel).map(|(_, field)| *field);
    if field == Some(PAGE_CALLER) && params.is_null() {
        params = json!({});
    }
    if let (Some(field), Some(map)) = (field, params.as_object_mut()) {
        map.insert(field.to_owned(), Value::String(label.to_owned()));
    }
    params
}

/// The window that an event of the core is for, when it goes to one window only. The field that names it is removed
/// from the event: the page gets the event of Electron.
pub fn addressed(channel: &str, value: &mut Value) -> Option<String> {
    if channel == LOCAL_MODEL_STATUSES {
        let map = value.as_object_mut()?;
        let Some(Value::String(label)) = map.get(local_model_servers::SUBSCRIBER).cloned() else { return None };
        *value = map.remove("payload").unwrap_or(Value::Null);
        return Some(label);
    }
    if channel != WINDOW_EVENT && channel != PAGE_EVENT {
        return None;
    }
    match value.as_object_mut()?.remove(SUBSCRIBER)? {
        Value::String(label) => Some(label),
        _ => None,
    }
}

/// The core calls that end what a window holds. `closed`: the window closed (its local model server watches end
/// too); else it loads another document or lost its web content process.
pub fn release_calls(label: &str, closed: bool) -> Vec<(&'static str, Value)> {
    let voice = if closed { codebot_voice::rpc::LIVE_DESTROYED } else { codebot_voice::rpc::LIVE_RELEASE };
    let mut calls = vec![
        (EXPLORER_RELEASE, json!({ SUBSCRIBER: label })),
        (voice, json!({ "owner": label })),
        (live_pages::RELEASE, json!({ PAGE_CALLER: label, "closed": closed })),
    ];
    if closed {
        let field = local_model_servers::SUBSCRIBER;
        calls.push((local_model_servers::RELEASE, json!({ field: label })));
    }
    calls
}

/// Sends the calls of [`release_calls`] to the core, in order, without waiting. Nothing before the core starts.
fn release(app: &AppHandle, label: &str, closed: bool) {
    let Some(core) = app.try_state::<Arc<Core>>().map(|core| Arc::clone(&core)) else { return };
    let calls = release_calls(label, closed);
    tauri::async_runtime::spawn(async move {
        for (method, params) in calls {
            if let Err(error) = core.request(method, params).await {
                tracing::warn!(method, error = %error.message, "the core could not end what a window holds");
            }
        }
    });
}

/// The window events of every window (`Builder::on_window_event`).
pub fn on_window_event(window: &Window, event: &WindowEvent) {
    match event {
        WindowEvent::Destroyed => {
            release(window.app_handle(), window.label(), true);
            window_focus(window.app_handle(), window.label(), false);
        }
        WindowEvent::Focused(focused) => window_focus(window.app_handle(), window.label(), *focused),
        _ => {}
    }
}

/// The page loads of every web view (`Builder::on_page_load`): a new document ends what the old one held.
pub fn on_page_load(webview: &Webview, payload: &PageLoadPayload<'_>) {
    if payload.event() == PageLoadEvent::Started {
        release(webview.app_handle(), webview.label(), false);
    }
}

/// A web view whose web content process ended (`render-process-gone`).
pub fn renderer_gone(webview: &Webview) {
    release(webview.app_handle(), webview.label(), false);
}

/// The main window was opened at the start: its focus now, when it has the focus.
pub fn main_window_opened(app: &AppHandle) {
    let focused = app.get_webview_window(shell::MAIN_LABEL).and_then(|window| window.is_focused().ok());
    if focused == Some(true) {
        window_focus(app, shell::MAIN_LABEL, true);
    }
}

/// The app windows that have the focus: one, or none when another app has it.
static FOCUSED_WINDOWS: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
/// The last `appFocus` value that was sent.
static APP_FOCUSED: AtomicU8 = AtomicU8::new(NO_FOCUS_YET);

/// Whether the app has the focus after a window got or lost it.
fn app_focus_after(windows: &mut BTreeSet<String>, label: &str, focused: bool) -> bool {
    if focused {
        windows.insert(label.to_owned());
    } else {
        windows.remove(label);
    }
    !windows.is_empty()
}

fn window_focus(app: &AppHandle, label: &str, focused: bool) {
    if label == shell::MAIN_LABEL {
        main_window_focus(app, focused);
    }
    if !shell::is_app_window(label) {
        return;
    }
    let app_focus = app_focus_after(&mut FOCUSED_WINDOWS.lock().unwrap_or_else(PoisonError::into_inner), label, focused);
    if let Some(core) = app.try_state::<Arc<Core>>()
        && focus_changed(&APP_FOCUSED, app_focus)
    {
        core.publish_shell_event(APP_FOCUS, &json!([app_focus]));
    }
}

/// The last `mainWindowFocus` value that was sent ([`NO_FOCUS_YET`], [`FOCUSED`] or [`NOT_FOCUSED`]).
static MAIN_FOCUS: AtomicU8 = AtomicU8::new(NO_FOCUS_YET);
const NO_FOCUS_YET: u8 = 0;
const FOCUSED: u8 = 1;
const NOT_FOCUSED: u8 = 2;

/// Keeps `focused` as the last value and says whether it differs from the value before.
fn focus_changed(last: &AtomicU8, focused: bool) -> bool {
    let value = if focused { FOCUSED } else { NOT_FOCUSED };
    last.swap(value, Ordering::SeqCst) != value
}

fn main_window_focus(app: &AppHandle, focused: bool) {
    let Some(core) = app.try_state::<Arc<Core>>() else { return };
    if focus_changed(&MAIN_FOCUS, focused) {
        core.publish_shell_event(MAIN_WINDOW_FOCUS, &json!([focused]));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shell_names_the_calling_window_and_the_page_cannot() {
        let watch = json!({ "serverId": "local", "payload": { "scope": { "agentId": "a" } }, "subscriber": "chat-x" });
        assert_eq!(
            stamp("explorer:watch", "main", watch),
            json!({ "serverId": "local", "payload": { "scope": { "agentId": "a" } }, "subscriber": "main" })
        );
        assert_eq!(stamp("explorer:unwatch", "chat-1", json!({}))["subscriber"], "chat-1");
        assert_eq!(stamp("voice:start-live", "main", json!({ "sender": "island" }))["sender"], "main");
        assert_eq!(
            stamp("voice:stop-live", "chat-1", json!({ "sessionId": "s" })),
            json!({ "sessionId": "s", "sender": "chat-1" })
        );
        assert_eq!(stamp("live-pages:close", "main", Value::Null), json!({ "window": "main" }));
        assert_eq!(
            stamp("live-pages:open", "page-window-1", json!({ "path": "/a", "window": "main" })),
            json!({ "path": "/a", "window": "page-window-1" })
        );
        let mut page = json!({ "path": "/a", "surface": "panel", "subscriber": "main" });
        assert_eq!(addressed("live-pages:changed", &mut page).as_deref(), Some("main"));
        assert_eq!(page, json!({ "path": "/a", "surface": "panel" }));
        // Other channels keep the page's fields; params that are no object stay as they are.
        assert_eq!(stamp("explorer:list", "main", json!({ "subscriber": "x" })), json!({ "subscriber": "x" }));
        assert_eq!(stamp("voice:speak", "main", json!({ "sender": "x" })), json!({ "sender": "x" }));
        assert_eq!(stamp("explorer:watch", "main", Value::Null), Value::Null);
    }

    #[test]
    fn a_change_goes_to_the_watching_window_without_its_name() {
        let mut change =
            json!({ "serverId": "local", "scope": { "agentId": "a" }, "path": "/p", "subscriber": "chat-1" });
        assert_eq!(addressed("explorer:changed", &mut change).as_deref(), Some("chat-1"));
        assert_eq!(change, json!({ "serverId": "local", "scope": { "agentId": "a" }, "path": "/p" }));
        // Without a window name: no single window. Other events are never addressed.
        let mut unnamed = json!({ "path": "/p" });
        assert_eq!(addressed("explorer:changed", &mut unnamed), None);
        let mut other = json!({ "subscriber": "main" });
        assert_eq!(addressed("voice:live-event", &mut other), None);
        assert_eq!(other, json!({ "subscriber": "main" }));
        // The statuses of a local model server watch: the window gets the payload only.
        let mut statuses = json!({ "subscriber": "chat-2", "payload": [{ "id": "ollama", "state": "online" }] });
        assert_eq!(addressed(LOCAL_MODEL_STATUSES, &mut statuses).as_deref(), Some("chat-2"));
        assert_eq!(statuses, json!([{ "id": "ollama", "state": "online" }]));
        assert!(local_model_servers::GROUP.events.contains(&LOCAL_MODEL_STATUSES));
        assert_eq!(stamp("local-model-servers:watch", "chat-2", json!({ "watchId": "w" }))["subscriber"], "chat-2");
    }

    #[test]
    fn a_window_that_closes_or_loads_a_new_page_ends_its_watches_and_live_sessions() {
        assert_eq!(
            release_calls("chat-1", true),
            [
                ("workspace:explorer.release", json!({ "subscriber": "chat-1" })),
                ("voice:live.destroyed", json!({ "owner": "chat-1" })),
                ("live-pages:window.release", json!({ "window": "chat-1", "closed": true })),
                ("local-model-servers:watch.release", json!({ "subscriber": "chat-1" })),
            ]
        );
        // A new page keeps its local model server watches (Electron ends them when the window is destroyed only).
        assert_eq!(
            release_calls("main", false),
            [
                ("workspace:explorer.release", json!({ "subscriber": "main" })),
                ("voice:live.release", json!({ "owner": "main" })),
                ("live-pages:window.release", json!({ "window": "main", "closed": false })),
            ]
        );
    }

    #[test]
    fn the_core_reads_the_window_fields_and_answers_the_release_calls() {
        // As the test mode of the app: the groups' ciphers never open the system key store.
        codebot_core::channels::use_test_keys(None);
        let data = tempfile::tempdir().unwrap();
        let core = Core::start(
            codebot_core::ServicesConfig::with_shared_folders(vec![]).with_user_data(data.path().to_path_buf()),
            Arc::new(|_, _| {}),
        );
        for closed in [false, true] {
            for (method, params) in release_calls("chat-1", closed) {
                let answer = tauri::async_runtime::block_on(core.request(method, params));
                assert_eq!(answer.map_err(|error| error.message), Ok(Value::Null), "{method}");
            }
        }
        // The channels of `CALLER_FIELDS` are the core's, and the core reads these fields.
        for (channel, _) in CALLER_FIELDS {
            assert!(core.has_method(channel), "{channel}");
        }
        let read = |path: &str| {
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../").to_owned() + path).unwrap()
        };
        assert!(read("workspace/src/handlers.rs").contains("match params.get(\"subscriber\") {"));
        assert!(
            read("workspace/src/handlers.rs").contains("map.insert(\"subscriber\".into(), json!(note.subscriber));")
        );
        assert!(read("voice/src/live.rs").contains("js::string(input.get(SENDER_FIELD))"));
    }

    #[test]
    fn a_group_of_the_core_can_start_a_task_when_the_window_gets_the_focus() {
        codebot_core::channels::use_test_keys(None);
        let data = tempfile::tempdir().unwrap();
        let core = Core::start(
            codebot_core::ServicesConfig::with_shared_folders(vec![]).with_user_data(data.path().to_path_buf()),
            Arc::new(|_, _| {}),
        );
        let (heard, listener) = std::sync::mpsc::channel();
        let subscribed = core.app_services().shell_events().subscribe(move |name, args| {
            let (heard, event) = (heard.clone(), (name.to_owned(), args.clone()));
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.spawn(async move { heard.send(event) });
            }
        });
        core.publish_shell_event(MAIN_WINDOW_FOCUS, &json!([true]));
        let event = listener.recv_timeout(std::time::Duration::from_secs(5));
        assert_eq!(event, Ok((MAIN_WINDOW_FOCUS.to_owned(), json!([true]))));
        drop(subscribed);
    }

    #[test]
    fn the_app_has_the_focus_when_one_of_its_windows_has_it() {
        let mut windows = BTreeSet::new();
        assert!(app_focus_after(&mut windows, "main", true));
        assert!(app_focus_after(&mut windows, "chat-a", true), "the new window can come before the old one is left");
        assert!(app_focus_after(&mut windows, "main", false));
        assert!(!app_focus_after(&mut windows, "chat-a", false));
        assert!(!app_focus_after(&mut windows, "chat-a", false), "a closed window has no focus");
    }

    #[test]
    fn the_focus_is_sent_only_when_it_changes() {
        let last = AtomicU8::new(NO_FOCUS_YET);
        assert!(focus_changed(&last, true));
        assert!(!focus_changed(&last, true), "the start check and the first focus event send it once");
        assert!(focus_changed(&last, false));
        assert!(!focus_changed(&last, false));
        assert!(focus_changed(&last, true));
        assert_eq!(MAIN_WINDOW_FOCUS, "mainWindowFocus");
    }
}
