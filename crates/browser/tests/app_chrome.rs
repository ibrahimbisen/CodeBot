//! The browser of the Tauri app (`codebot_browser::app`, the renderer side of the TS `BrowserHost`) against the pinned
//! test Chrome: tabs, pages and their history, saved tabs, the preview, the live pane (frames, input, dialogs, popups) and
//! teach steps. Local pages only; never the person's browser or profile (`CODEBOT_BROWSER_SYSTEM=0`,
//! `CODEBOT_CHROME_ROOT`, no cookie import, no download).
mod common;
use base64::Engine;
use codebot_browser::app::agent::AgentToolCall;
use codebot_browser::app::inputs;
use codebot_browser::app::remote::{RemoteView, RemoteViewEvent, RemoteViewOptions};
use codebot_browser::app::text::source_text;
use codebot_browser::app::{AppConfig, AppShell, BoxFuture, BrowserApp, ControlHolder, FilePick, WindowMetrics};
use codebot_browser::screencast::Frame;
use common::*;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Default)]
struct Recorded {
    states: Vec<Value>,
    events: Vec<(String, Value)>,
    frames: Vec<(String, String, u64, u32, u32)>,
    picks: Vec<(String, FilePick)>,
    chosen: Option<Vec<String>>,
}

#[derive(Default)]
struct TestShell {
    recorded: Mutex<Recorded>,
}

impl TestShell {
    fn with<T>(&self, read: impl FnOnce(&Recorded) -> T) -> T {
        read(&self.recorded.lock().unwrap())
    }
}

impl AppShell for TestShell {
    fn display_state(&self, state: Value) {
        self.recorded.lock().unwrap().states.push(state);
    }

    fn live_view(&self, owner: &str, event: Value) {
        self.recorded.lock().unwrap().events.push((owner.to_string(), event));
    }

    fn live_frame(&self, owner: &str, tab_id: &str, sequence: u64, frame: Arc<Frame>) {
        self.recorded.lock().unwrap().frames.push((owner.to_string(), tab_id.to_string(), sequence, frame.width, frame.height));
    }

    fn pick_files(&self, owner: &str, pick: FilePick) -> BoxFuture<Option<Vec<String>>> {
        let mut recorded = self.recorded.lock().unwrap();
        recorded.picks.push((owner.to_string(), pick));
        let chosen = recorded.chosen.clone();
        Box::pin(async { chosen })
    }

    fn ask_browser_download(&self) -> BoxFuture<bool> {
        Box::pin(async { false })
    }

    fn view_window(&self, _target: inputs::ViewTarget) -> Option<WindowMetrics> {
        Some(WindowMetrics { zoom: 1.0, scale: 1.0 })
    }

    fn redact(&self, text: &str) -> String {
        text.to_string()
    }

    fn log(&self, what: &str, error: &str) {
        eprintln!("app log: {what}: {error}");
    }
}

fn config(root: &Path) -> AppConfig {
    let mut config = AppConfig::new(root.join("user-data"));
    config.env = [
        ("CODEBOT_BROWSER_SYSTEM", "0".to_string()),
        ("CODEBOT_CHROME_ROOT", chrome_root().display().to_string()),
        ("CODEBOT_BROWSER_COOKIE_IMPORT", "0".to_string()),
        ("CODEBOT_CHROME_DOWNLOAD", "0".to_string()),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_string(), value))
    .collect();
    config.downloads_root = Some(root.join("downloads"));
    config
}

async fn until(ms: u64, mut check: impl FnMut() -> bool) -> bool {
    let end = tokio::time::Instant::now() + Duration::from_millis(ms);
    while tokio::time::Instant::now() < end {
        if check() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    check()
}

async fn until_tab(app: &BrowserApp, ms: u64, id: &str, check: impl Fn(&Value) -> bool) -> Value {
    let end = tokio::time::Instant::now() + Duration::from_millis(ms);
    loop {
        let found = app.list_tabs().as_array().unwrap().iter().find(|t| t["id"] == id).cloned().unwrap_or(Value::Null);
        if check(&found) || tokio::time::Instant::now() >= end {
            return found;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tabs_pages_history_preview_and_saved_tabs() {
    if chrome().is_none() {
        eprintln!("SKIP: no Chrome install found");
        return;
    }
    let (port, _server) = serve().await;
    let root = temp_dir("app-tabs");
    let shell = Arc::new(TestShell::default());
    let app = BrowserApp::start(config(&root), shell.clone()).await;
    let first = format!("http://127.0.0.1:{port}/01-form.html");

    // An address without a scheme gets https; this server speaks http, so the load fails and the tab stays.
    let failed = app
        .open(inputs::parse_open(&json!({"url": format!("127.0.0.1:{port}/01-form.html"), "ownerThreadId": "thread-1"})).unwrap())
        .await
        .unwrap_err();
    let https = format!("https://127.0.0.1:{port}/01-form.html");
    assert!(failed.message.starts_with(&format!("Unable to open {https}: Error: ")), "{}", failed.message);
    let kept = app.list_tabs();
    assert_eq!(kept.as_array().unwrap().len(), 1, "{kept}");
    app.close(kept[0]["id"].as_str().unwrap()).await.unwrap();

    let tab = app.open(inputs::parse_open(&json!({"url": first, "ownerThreadId": "thread-1", "focus": true})).unwrap()).await.unwrap();
    assert_eq!(tab["title"], "01-form");
    assert_eq!(tab["url"], first.as_str());
    assert_eq!(tab["loading"], false);
    assert_eq!(tab["ownerThreadId"], "thread-1");
    assert!(tab.get("hosted").is_none(), "open answers the tab without the list's fields: {tab}");
    let id = tab["id"].as_str().unwrap().to_string();
    let state = app.display_state();
    assert_eq!(state["activeTabId"], id.as_str());
    let listed = state["tabs"].as_array().unwrap().iter().find(|t| t["id"] == id.as_str()).cloned().unwrap();
    assert_eq!((listed["hosted"].clone(), listed["userOpened"].clone()), (json!(true), json!(true)));
    assert!(shell.with(|r| r.states.iter().any(|s| s["activeTabId"] == id.as_str())), "display state events reach the windows");

    let second = format!("http://127.0.0.1:{port}/02-links.html");
    app.navigate(inputs::parse_navigate(&json!({"tabId": id, "url": second})).unwrap()).await.unwrap();
    let moved = until_tab(&app, 5_000, &id, |t| t["url"] == second.as_str() && t["title"] == "02-links" && t["loading"] == false).await;
    assert_eq!((moved["title"].clone(), moved["canGoBack"].clone(), moved["canGoForward"].clone()), (json!("02-links"), json!(true), json!(false)), "{moved}");
    app.navigate(inputs::parse_navigate(&json!({"tabId": id, "direction": "back"})).unwrap()).await.unwrap();
    let back = until_tab(&app, 5_000, &id, |t| t["url"] == first.as_str() && t["canGoForward"] == true).await;
    assert_eq!((back["canGoBack"].clone(), back["canGoForward"].clone()), (json!(false), json!(true)), "{back}");
    app.reload(&id).await.unwrap();
    app.stop(&id).await.unwrap();

    let preview = app.capture_preview(&id).await.unwrap();
    assert_eq!((preview["width"].clone(), preview["height"].clone()), (json!(960), json!(600)));
    let data = preview["dataUrl"].as_str().unwrap();
    let bytes = base64::engine::general_purpose::STANDARD.decode(data.strip_prefix("data:image/jpeg;base64,").unwrap()).unwrap();
    assert_eq!(jpeg_size(&bytes), Some((960, 600)));

    let empty = inputs::parse_open(&json!({"url": " ", "ownerThreadId": "thread-1"})).unwrap_err();
    assert_eq!(empty.message, "url is required.");
    let script = app.open(inputs::parse_open(&json!({"url": "javascript:alert(1)", "ownerThreadId": "thread-1"})).unwrap()).await.unwrap_err();
    assert_eq!(script.message, source_text("error.backend.browserUrlProtocol", &[]));
    assert_eq!(app.activate("nope").await.unwrap_err().message, "Unknown browser tab: nope");
    assert_eq!(app.capture_preview("nope").await.unwrap_err().message, "Unknown browser tab: nope");

    let other = app.open(inputs::parse_open(&json!({"url": second, "ownerThreadId": "thread-1"})).unwrap()).await.unwrap();
    let other_id = other["id"].as_str().unwrap().to_string();
    assert_eq!(app.display_state()["activeTabId"], other_id.as_str());
    app.close(&other_id).await.unwrap();
    assert_eq!(app.display_state()["activeTabId"], id.as_str(), "the tab before becomes active");
    app.close("nope").await.unwrap();
    assert_eq!(app.list_tabs().as_array().unwrap().len(), 1);
    let typeless = app.open(inputs::parse_open(&json!({"url": "http://exa mple.com", "ownerThreadId": "thread-1"})).unwrap()).await.unwrap_err();
    assert_eq!((typeless.message.as_str(), typeless.reference.as_deref()), ("TypeError: Invalid URL", None));
    app.shutdown().await;

    let saved = std::fs::read_to_string(root.join("user-data").join("codebot-browser-state-v1.json")).unwrap();
    assert!(saved.contains(&first), "{saved}");
    let shell = Arc::new(TestShell::default());
    let again = BrowserApp::start(config(&root), shell.clone()).await;
    let restored = again.list_tabs();
    let restored = restored.as_array().unwrap();
    assert_eq!(restored.len(), 1, "{restored:?}");
    assert_eq!((restored[0]["id"].clone(), restored[0]["sleeping"].clone(), restored[0]["title"].clone()), (json!(id), json!(true), json!("127.0.0.1")));
    again.activate(&id).await.unwrap();
    // The wake loads the page, then clears the history: wait for the end state (the title shows earlier).
    let awake = until_tab(&again, 10_000, &id, |t| t["title"] == "01-form" && t.get("sleeping").is_none() && t["loading"] == false && t["canGoBack"] == false).await;
    assert_eq!((awake["url"].clone(), awake["canGoBack"].clone()), (json!(first), json!(false)), "{awake}");
    again.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// The newest frame's sequence, after acknowledging every frame so far.
async fn frame(app: &BrowserApp, shell: &TestShell, tab: &str) -> u64 {
    let newest = || shell.with(|r| r.frames.iter().rev().find(|f| f.1 == tab).map(|f| (f.2, f.3, f.4)));
    let sized = until(10_000, || newest().is_some_and(|(_, width, height)| (width, height) == (800, 600))).await;
    assert!(sized, "a frame of the panel's size, not {:?}", newest());
    let (sequence, _, _) = newest().unwrap();
    app.send_live_view_input(inputs::decode_view_input(&json!({"type": "ack", "sequence": sequence})).unwrap());
    sequence
}

async fn click(app: &BrowserApp, shell: &TestShell, tab: &str, x: f64, y: f64) {
    let sequence = frame(app, shell, tab).await;
    for action in ["down", "up"] {
        let input = json!({"type": "pointer", "action": action, "x": x / 800.0, "y": y / 600.0, "button": "left", "clickCount": 1, "sequence": sequence});
        app.send_live_view_input(inputs::decode_view_input(&input).unwrap());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_pane_input_dialogs_popups_and_teach_steps() {
    if chrome().is_none() {
        eprintln!("SKIP: no Chrome install found");
        return;
    }
    let (port, _server) = serve().await;
    let root = temp_dir("app-pane");
    let shell = Arc::new(TestShell::default());
    let app = BrowserApp::start(config(&root), shell.clone()).await;
    let page = format!("http://127.0.0.1:{port}/app-page.html");
    let tab = app.open(inputs::parse_open(&json!({"url": page, "ownerThreadId": "thread-1", "ownerAgentId": "agent-1"})).unwrap()).await.unwrap();
    let id = tab["id"].as_str().unwrap().to_string();
    app.set_visible(inputs::parse_visibility(&json!({"visible": true, "bounds": {"x": 10, "y": 20, "width": 800, "height": 600}, "target": "main"})).unwrap()).await;
    app.start_live_view(&id, "main").await.unwrap();
    assert!(until(5_000, || app.list_tabs()[0]["shown"] == true).await, "the panel shows the tab");
    assert!(shell.with(|r| r.frames.iter().all(|f| f.0 == "main")));

    app.start_teach(&id, ControlHolder::Local).await.unwrap();
    assert_eq!(app.list_tabs()[0]["userControl"], true);
    click(&app, &shell, &id, 100.0, 450.0).await;
    let next = format!("http://127.0.0.1:{port}/02-links.html");
    let moved = until_tab(&app, 10_000, &id, |t| t["url"] == next.as_str() && t["title"] == "02-links").await;
    assert_eq!(moved["url"], next.as_str(), "the click on the link loads the next page: {moved}");
    tokio::time::sleep(Duration::from_millis(300)).await;
    let steps = app.stop_teach(&id, &ControlHolder::Local, true).await;
    let steps = steps.as_array().unwrap();
    assert_eq!(steps.first(), Some(&json!({"kind": "page", "host": "127.0.0.1", "path": "/app-page.html", "title": "App page"})), "{steps:?}");
    assert!(steps.contains(&json!({"kind": "click", "host": "127.0.0.1", "path": "/app-page.html", "role": "link", "name": "Next page"})), "{steps:?}");
    assert!(steps.iter().any(|s| s["kind"] == "page" && s["path"] == "/02-links.html"), "{steps:?}");
    assert!(app.list_tabs()[0].get("userControl").is_none(), "the end of teaching ends the person's control");
    assert_eq!(app.stop_teach(&id, &ControlHolder::Local, true).await, json!([]));

    app.navigate(inputs::parse_navigate(&json!({"tabId": id, "url": page})).unwrap()).await.unwrap();
    click(&app, &shell, &id, 100.0, 250.0).await;
    let opened = until(10_000, || shell.with(|r| r.events.iter().any(|(_, e)| e["type"] == "dialog" && !e["dialog"].is_null()))).await;
    assert!(opened, "the page's alert reaches the pane");
    let dialog = shell.with(|r| r.events.iter().find(|(_, e)| e["type"] == "dialog" && !e["dialog"].is_null()).unwrap().1.clone());
    assert_eq!((dialog["tabId"].clone(), dialog["dialog"]["type"].clone(), dialog["dialog"]["message"].clone()), (json!(id), json!("alert"), json!("Hello from the page")));
    let answer = json!({"type": "dialog", "id": dialog["dialog"]["id"], "accept": true});
    app.send_live_view_input(inputs::decode_view_input(&answer).unwrap());
    assert!(until(5_000, || shell.with(|r| r.events.iter().any(|(_, e)| e["type"] == "dialog" && e["dialog"].is_null()))).await, "the answered dialog closes");

    click(&app, &shell, &id, 100.0, 50.0).await;
    assert!(until(10_000, || app.list_tabs().as_array().unwrap().len() == 2).await, "the page's popup becomes a tab");
    let state = app.display_state();
    let popup = state["tabs"].as_array().unwrap().iter().find(|t| t["id"] != id.as_str()).cloned().unwrap();
    assert_eq!((popup["openerTabId"].clone(), popup["ownerAgentId"].clone(), state["activeTabId"].clone()), (json!(id), json!("agent-1"), popup["id"].clone()));
    let popup_id = popup["id"].as_str().unwrap().to_string();
    let loaded = until_tab(&app, 10_000, &popup_id, |t| t["title"] == "01-form").await;
    assert_eq!(loaded["url"], format!("http://127.0.0.1:{port}/01-form.html").as_str());
    app.close(&id).await.unwrap();
    assert!(app.list_tabs().as_array().unwrap().is_empty(), "closing the opener closes its popup");
    assert!(until(5_000, || shell.with(|r| r.events.iter().any(|(_, e)| e["type"] == "stopped"))).await, "the pane of the closed tab stops");

    app.stop_live_view("main").await;
    app.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn control_questions_and_refusals() {
    if chrome().is_none() {
        eprintln!("SKIP: no Chrome install found");
        return;
    }
    let (port, _server) = serve().await;
    let root = temp_dir("app-control");
    let shell = Arc::new(TestShell::default());
    let app = BrowserApp::start(config(&root), shell.clone()).await;
    let tab = app.open(inputs::parse_open(&json!({"url": format!("http://127.0.0.1:{port}/01-form.html"), "ownerThreadId": "t"})).unwrap()).await.unwrap();
    let id = tab["id"].as_str().unwrap().to_string();

    let teach = app.start_teach(&id, ControlHolder::Local).await.unwrap_err();
    assert_eq!(teach.message, source_text("error.backend.browserTeachUnavailable", &[]));
    assert_eq!(app.start_teach("nope", ControlHolder::Local).await.unwrap_err().message, source_text("error.backend.browserTabNotFound", &[]));
    assert_eq!(app.take_control("nope", ControlHolder::Local).await.unwrap_err().message, source_text("error.backend.browserTabNotFound", &[]));
    app.take_control(&id, ControlHolder::Local).await.unwrap();
    app.take_control(&id, ControlHolder::Local).await.unwrap();
    assert_eq!(app.list_tabs()[0]["userControl"], true);
    app.release_control(&id).await;
    assert!(app.list_tabs()[0].get("userControl").is_none());

    let member = |member: &str, session: &str| ControlHolder::Member { member_id: member.into(), session_id: session.into() };
    let session_ended = |ended: &'static str| move |_: &str, holder: &ControlHolder| matches!(holder, ControlHolder::Member { session_id, .. } if session_id == ended);
    app.take_control(&id, member("ann", "phone")).await.unwrap();
    app.release_control_where(session_ended("laptop")).await;
    assert_eq!(app.list_tabs()[0]["userControl"], true, "another session of a person ends: the control stays");
    app.take_control(&id, ControlHolder::Local).await.unwrap();
    app.release_control_where(|_, holder| *holder == ControlHolder::Local).await;
    assert_eq!(app.list_tabs()[0]["userControl"], true, "the control stays with the person who took it first");
    let waiting = app.clone();
    let tab = id.clone();
    let agent = tokio::spawn(async move { waiting.await_agent_control_release(&tab).await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!agent.is_finished(), "the agent waits for the person");
    app.release_control_where(session_ended("phone")).await;
    assert!(app.list_tabs()[0].get("userControl").is_none(), "the person is gone: the control is free");
    tokio::time::timeout(Duration::from_secs(5), agent).await.expect("the agent goes on").unwrap();

    let owned = app.open(inputs::parse_open(&json!({"url": format!("http://127.0.0.1:{port}/02-links.html"), "ownerThreadId": "u", "ownerAgentId": "agent-1"})).unwrap()).await.unwrap();
    let owned = owned["id"].as_str().unwrap().to_string();
    app.start_teach(&owned, member("ann", "phone")).await.unwrap();
    let busy = app.start_teach(&owned, ControlHolder::Local).await.unwrap_err();
    assert_eq!(busy.message, source_text("error.backend.browserTeachBusy", &[]));
    assert_eq!(app.stop_teach(&owned, &ControlHolder::Local, true).await, json!([]), "another person cannot take the steps");
    assert_eq!(app.stop_teach(&owned, &member("ann", "phone"), true).await.as_array().map(Vec::len), Some(1));
    app.close(&owned).await.unwrap();

    let cancel = app.answer_http_sign_in(inputs::parse_http_sign_in_answer(&json!({"tabId": id, "cancel": true})).unwrap()).await.unwrap_err();
    assert_eq!(cancel.message, source_text("error.backend.browserHttpSignInInactive", &[]));
    let told = shell.with(|r| r.states.len());
    let gone = app.start_live_view("nope", "main").await.unwrap_err();
    assert_eq!(gone.message, source_text("error.backend.browserTabNotFound", &[]));
    assert!(shell.with(|r| r.states.len()) > told, "the windows get the tabs of now");
    assert_eq!(app.control_state(), json!({"sessions": []}));
    app.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_reaches_the_page_while_its_dialog_hides_the_panel() {
    if chrome().is_none() {
        eprintln!("SKIP: no Chrome install found");
        return;
    }
    let (port, _server) = serve().await;
    let root = temp_dir("app-dialog-input");
    let shell = Arc::new(TestShell::default());
    let app = BrowserApp::start(config(&root), shell.clone()).await;
    let page = format!("http://127.0.0.1:{port}/app-page.html");
    let tab = app.open(inputs::parse_open(&json!({"url": page, "ownerThreadId": "thread-1"})).unwrap()).await.unwrap();
    let id = tab["id"].as_str().unwrap().to_string();
    let panel = |visible: bool| {
        let mut value = json!({"visible": visible, "target": "main"});
        if visible {
            value["bounds"] = json!({"x": 10, "y": 20, "width": 800, "height": 600});
        }
        inputs::parse_visibility(&value).unwrap()
    };
    app.set_visible(panel(true)).await;
    app.start_live_view(&id, "main").await.unwrap();
    let dialogs = || shell.with(|r| r.events.iter().filter(|(_, e)| e["type"] == "dialog").map(|(_, e)| e["dialog"].clone()).collect::<Vec<_>>());
    for round in 1..=2 {
        click(&app, &shell, &id, 100.0, 250.0).await;
        assert!(until(10_000, || dialogs().len() == round * 2 - 1).await, "the alert of round {round} reaches the pane");
        app.set_visible(panel(false)).await;
        assert!(until(5_000, || app.list_tabs()[0].get("shown").is_none()).await);
        tokio::time::sleep(Duration::from_millis(300)).await;
        let answer = json!({"type": "dialog", "id": dialogs().last().unwrap()["id"], "accept": true});
        app.send_live_view_input(inputs::decode_view_input(&answer).unwrap());
        assert!(until(5_000, || dialogs().len() == round * 2 && dialogs().last().unwrap().is_null()).await, "the answered dialog of round {round} closes");
        let seen = shell.with(|r| r.frames.len());
        app.set_visible(panel(true)).await;
        assert!(until(5_000, || shell.with(|r| r.frames.len()) > seen).await, "the panel shows the page again");
    }
    app.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

async fn picture(view: &mut RemoteView) -> bool {
    matches!(tokio::time::timeout(Duration::from_millis(900), view.events.recv()).await, Ok(Some(RemoteViewEvent::Frame(_))))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn each_viewer_of_a_page_that_does_not_change_gets_its_picture() {
    if chrome().is_none() {
        eprintln!("SKIP: no Chrome install found");
        return;
    }
    let (port, _server) = serve().await;
    let root = temp_dir("app-still-page");
    let shell = Arc::new(TestShell::default());
    let app = BrowserApp::start(config(&root), shell.clone()).await;
    let id = agent_page(&app, &format!("http://127.0.0.1:{port}/01-form.html")).await;
    let panel = json!({"visible": true, "bounds": {"x": 10, "y": 20, "width": 800, "height": 600}, "target": "main"});
    app.set_visible(inputs::parse_visibility(&panel).unwrap()).await;
    app.start_live_view(&id, "main").await.unwrap();
    assert!(until(10_000, || shell.with(|r| !r.frames.is_empty())).await, "the panel of this computer shows the page");
    tokio::time::sleep(Duration::from_millis(1_500)).await;

    let view = |id: String| {
        let app = app.clone();
        async move { app.start_remote_view(&id, RemoteViewOptions::default()).await.unwrap() }
    };
    let mut laptop = view(id.clone()).await;
    assert!(picture(&mut laptop).await, "a person on another computer sees the page that the panel shows too");
    app.stop_live_view("main").await;
    let mut phone = view(id.clone()).await;
    assert!(picture(&mut phone).await, "a second person sees it too");
    app.stop_remote_view(laptop.id).await;
    app.stop_remote_view(phone.id).await;

    let (recorded, answer) = tool(&app, "turn-1", "recording_start", json!({"tabId": id})).await;
    assert!(recorded, "{answer}");
    let mut watcher = view(id.clone()).await;
    assert!(picture(&mut watcher).await, "a person sees the page while an agent records it");
    app.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

async fn tool(app: &Arc<BrowserApp>, turn: &str, name: &str, args: Value) -> (bool, Value) {
    let call = AgentToolCall {
        tool: name.into(),
        args,
        thread_id: "thread-1".into(),
        turn_id: turn.into(),
        owner_agent_id: Some("agent-1".into()),
        parse_step: Arc::new(|step| Ok(step.clone())),
        cards: None,
        site_memories: None,
    };
    let answer = app.handle_agent_tool(call).await;
    let text = answer["contentItems"][0]["text"].as_str().unwrap_or_default();
    (answer["success"] == json!(true), serde_json::from_str(text).unwrap_or_else(|_| json!(text)))
}

async fn agent_page(app: &Arc<BrowserApp>, url: &str) -> String {
    let (opened, page) = tool(app, "turn-1", "open", json!({"url": url})).await;
    assert!(opened, "{page}");
    page["tabId"].as_str().unwrap().to_string()
}

fn css(selector: &str) -> Value {
    json!({"kind": "css", "selector": selector})
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_agent_gets_the_dialog_of_its_action_and_answers_it() {
    if chrome().is_none() {
        eprintln!("SKIP: no Chrome install found");
        return;
    }
    let (port, _server) = serve().await;
    let root = temp_dir("app-agent-dialogs");
    let shell = Arc::new(TestShell::default());
    let app = BrowserApp::start(config(&root), shell.clone()).await;
    let id = agent_page(&app, &format!("http://127.0.0.1:{port}/app-dialogs.html")).await;
    let read = |selector: &str| json!({"tabId": id, "expression": format!("document.querySelector('{selector}').textContent")});

    let (done, opened) = tokio::time::timeout(Duration::from_secs(5), tool(&app, "turn-1", "click", json!({"tabId": id, "target": css("#one")}))).await.expect("the click answers at once");
    assert!(done, "{opened}");
    assert_eq!((opened["dialog"]["type"].clone(), opened["dialog"]["message"].clone()), (json!("confirm"), json!("Delete the file?")));
    let dialog = opened["dialog"]["id"].as_str().expect("the agent can answer its own dialog").to_string();
    let (_, blocked) = tool(&app, "turn-1", "snapshot", json!({"tabId": id})).await;
    assert_eq!(blocked, json!(format!("A confirm dialog is open in this tab: \"Delete the file?\". Answer it first with handle_dialog, dialogId {dialog}.")));
    let (_, other) = tool(&app, "turn-2", "snapshot", json!({"tabId": id})).await;
    assert_eq!(other, json!("A dialog is open in this tab, and only a person can answer it. Ask the user to answer it, then try again."));
    let (_, refused) = tool(&app, "turn-2", "handle_dialog", json!({"tabId": id, "dialogId": dialog, "accept": true})).await;
    assert_eq!(refused, json!("Only a person can answer this dialog in the tab. Ask the user to answer it."));
    let (done, status) = tool(&app, "turn-1", "handle_dialog", json!({"tabId": id, "dialogId": dialog, "accept": false})).await;
    assert!(done && status["answered"] == "dismissed" && status["title"] == "Dialogs", "{status}");
    assert_eq!(tool(&app, "turn-1", "evaluate", read("#one")).await, (true, json!("one false")));
    let (_, closed) = tool(&app, "turn-1", "handle_dialog", json!({"tabId": id, "dialogId": dialog, "accept": true})).await;
    assert_eq!(closed, json!("This dialog is closed. A person answered it, or the page closed it. Read the tab again."));

    let (_, first) = tool(&app, "turn-1", "click", json!({"tabId": id, "target": css("#two")})).await;
    let (_, second) = tool(&app, "turn-1", "handle_dialog", json!({"tabId": id, "dialogId": first["dialog"]["id"], "accept": true})).await;
    assert_eq!((second["answered"].clone(), second["dialog"]["message"].clone()), (json!("accepted"), json!("Second true")), "{second}");
    let (done, _) = tool(&app, "turn-1", "handle_dialog", json!({"tabId": id, "dialogId": second["dialog"]["id"], "accept": true})).await;
    assert!(done);
    assert_eq!(tool(&app, "turn-1", "evaluate", read("#two")).await, (true, json!("two done")));

    let script = "await click({ kind: 'css', selector: '#name' }); return 'after';";
    let (done, run) = tool(&app, "turn-1", "run_script", json!({"tabId": id, "script": script})).await;
    assert!(!done && run["status"] == "dialog" && run["dialog"]["message"] == "Your name?", "{run}");
    let (done, _) = tool(&app, "turn-1", "handle_dialog", json!({"tabId": id, "dialogId": run["dialog"]["id"], "accept": true})).await;
    assert!(done);
    assert_eq!(tool(&app, "turn-1", "evaluate", read("#name")).await, (true, json!("name Ann")));

    let (done, _) = tool(&app, "turn-1", "click", json!({"tabId": id, "target": css("#later")})).await;
    assert!(done);
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    assert_eq!(tool(&app, "turn-1", "evaluate", read("#later")).await, (true, json!("later done")), "nobody waits for a late message box");

    let (_, left) = tool(&app, "turn-1", "click", json!({"tabId": id, "target": css("#one")})).await;
    app.end_agent_control("thread-1", "turn-1");
    let (_, person) = tool(&app, "turn-1", "handle_dialog", json!({"tabId": id, "dialogId": left["dialog"]["id"], "accept": true})).await;
    assert_eq!(person, json!("Only a person can answer this dialog in the tab. Ask the user to answer it."));
    app.set_visible(inputs::parse_visibility(&json!({"visible": true, "bounds": {"x": 10, "y": 20, "width": 800, "height": 600}, "target": "main"})).unwrap()).await;
    let started = tokio::spawn({
        let (app, id) = (app.clone(), id.clone());
        async move { app.start_live_view(&id, "main").await }
    });
    let shown = || shell.with(|r| r.events.iter().rev().find(|(_, e)| e["type"] == "dialog").map(|(_, e)| e["dialog"].clone()));
    assert!(until(5_000, || shown().is_some_and(|d| d["message"] == "Delete the file?")).await, "a person who opens the tab sees the open dialog");
    let answer = json!({"type": "dialog", "id": shown().unwrap()["id"], "accept": true});
    app.send_live_view_input(inputs::decode_view_input(&answer).unwrap());
    assert!(until(5_000, || shown() == Some(Value::Null)).await, "the answered dialog closes");
    started.await.unwrap().unwrap();
    assert_eq!(tool(&app, "turn-3", "evaluate", read("#one")).await, (true, json!("one true")));

    app.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

async fn endless_page() -> (u16, tokio::task::JoinHandle<()>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else { break };
            tokio::spawn(async move {
                let _ = socket.read(&mut vec![0u8; 4096]).await;
                let part = format!("<!doctype html><title>Endless</title><h1>First part</h1>{}", " ".repeat(4_000));
                let head = "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: 90000\r\n\r\n";
                let _ = socket.write_all(format!("{head}{part}").as_bytes()).await;
                tokio::time::sleep(Duration::from_secs(60)).await;
            });
        }
    });
    (port, server)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_page_shows_while_it_loads() {
    if chrome().is_none() {
        eprintln!("SKIP: no Chrome install found");
        return;
    }
    let (port, _server) = serve().await;
    let (endless, _endless) = endless_page().await;
    let root = temp_dir("app-loading");
    let shell = Arc::new(TestShell::default());
    let app = BrowserApp::start(config(&root), shell.clone()).await;
    app.set_visible(inputs::parse_visibility(&json!({"visible": true, "bounds": {"x": 10, "y": 20, "width": 800, "height": 600}, "target": "main"})).unwrap()).await;
    let load = |url: String| {
        let app = app.clone();
        tokio::spawn(async move { app.open(inputs::parse_open(&json!({"url": url, "ownerThreadId": "thread-1"})).unwrap()).await })
    };

    let slow = load(format!("http://127.0.0.1:{endless}/"));
    assert!(until(10_000, || app.list_tabs()[0]["title"] == "Endless").await);
    let id = app.list_tabs()[0]["id"].as_str().unwrap().to_string();
    tokio::time::timeout(Duration::from_secs(5), app.start_live_view(&id, "main")).await.expect("the view does not wait for the end of the load").unwrap();
    frame(&app, &shell, &id).await;
    assert!(!slow.is_finished());
    app.close(&id).await.unwrap();
    slow.abort();

    let greets = load(format!("http://127.0.0.1:{port}/app-greets.html"));
    assert!(until(10_000, || app.list_tabs()[0]["url"].as_str().is_some_and(|url| url.ends_with("/app-greets.html"))).await, "{}", app.list_tabs());
    let id = app.list_tabs()[0]["id"].as_str().unwrap().to_string();
    let shown = || shell.with(|r| r.events.iter().rev().find(|(_, e)| e["type"] == "dialog" && e["tabId"] == id.as_str()).map(|(_, e)| e["dialog"].clone()));
    let view = tokio::spawn({
        let (app, id) = (app.clone(), id.clone());
        async move { app.start_live_view(&id, "main").await }
    });
    assert!(until(5_000, || shown().is_some_and(|d| d["message"] == "Go on?")).await, "the question of the page shows at once");
    let answer = json!({"type": "dialog", "id": shown().unwrap()["id"], "accept": true});
    app.send_live_view_input(inputs::decode_view_input(&answer).unwrap());
    let opened = tokio::time::timeout(Duration::from_secs(5), greets).await.expect("the load ends after the answer").unwrap().unwrap();
    assert_eq!(opened["title"], "Went on");
    view.await.unwrap().unwrap();

    app.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_page_that_asks_for_a_folder_gets_a_folder_window() {
    if chrome().is_none() {
        eprintln!("SKIP: no Chrome install found");
        return;
    }
    let (port, _server) = serve().await;
    let root = temp_dir("app-folder");
    let photos = root.join("photos");
    std::fs::create_dir_all(photos.join("old")).unwrap();
    std::fs::write(photos.join("new.txt"), "first").unwrap();
    std::fs::write(photos.join("old/one.txt"), "second").unwrap();
    let shell = Arc::new(TestShell::default());
    shell.recorded.lock().unwrap().chosen = Some(vec![photos.display().to_string()]);
    let app = BrowserApp::start(config(&root), shell.clone()).await;
    let tab = app.open(inputs::parse_open(&json!({"url": format!("http://127.0.0.1:{port}/31-folder.html"), "ownerThreadId": "thread-1"})).unwrap()).await.unwrap();
    let id = tab["id"].as_str().unwrap().to_string();
    app.set_visible(inputs::parse_visibility(&json!({"visible": true, "bounds": {"x": 10, "y": 20, "width": 800, "height": 600}, "target": "main"})).unwrap()).await;
    app.start_live_view(&id, "main").await.unwrap();

    click(&app, &shell, &id, 60.0, 25.0).await;
    let filled = until_tab(&app, 10_000, &id, |t| t["title"] != "31-folder").await;
    assert_eq!(filled["title"], "photos/new.txt:5 photos/old/one.txt:6", "the page gets the files of the folder with their places");
    assert_eq!(shell.with(|r| r.picks.clone()), [("main".to_string(), FilePick::Folder)]);

    app.stop_live_view("main").await;
    app.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

async fn remote_press(app: &BrowserApp, view: u64, x: f64, y: f64) {
    for action in ["down", "up"] {
        let input = json!({"type": "pointer", "action": action, "x": x / 800.0, "y": y / 600.0, "button": "left", "clickCount": 1});
        app.remote_view_input(view, &input, Some((800, 600))).await.unwrap();
    }
}

/// The next event of the view that `wanted` finds; the pictures are left out.
async fn remote_event<T>(view: &mut RemoteView, wanted: impl Fn(RemoteViewEvent) -> Option<T>) -> Option<T> {
    let next = async {
        while let Some(event) = view.events.recv().await {
            if let Some(found) = wanted(event) {
                return Some(found);
            }
        }
        None
    };
    tokio::time::timeout(Duration::from_secs(5), next).await.ok().flatten()
}

async fn file_window(view: &mut RemoteView) -> Option<String> {
    remote_event(view, |event| match event {
        RemoteViewEvent::FileChooser { id, multiple: true, folder: false } => Some(id),
        _ => None,
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_page_gets_the_files_of_a_person_on_another_computer() {
    if chrome().is_none() {
        eprintln!("SKIP: no Chrome install found");
        return;
    }
    let (port, _server) = serve().await;
    let root = temp_dir("app-sent-files");
    let app = BrowserApp::start(config(&root), Arc::new(TestShell::default())).await;
    let id = agent_page(&app, &format!("http://127.0.0.1:{port}/32-files.html")).await;
    let title = async |wanted: &str| {
        let tab = until_tab(&app, 10_000, &id, |t| t["title"] == wanted).await;
        assert_eq!(tab["title"], wanted);
    };
    let options = RemoteViewOptions { viewport: Some((800, 600)), files: true, ..Default::default() };
    let mut laptop = app.start_remote_view(&id, options).await.unwrap();
    let send = async |view: u64, name: &str, text: &str| app.remote_view_keep_file(view, name.into(), text.into()).await;

    remote_press(&app, laptop.id, 60.0, 25.0).await;
    let first = file_window(&mut laptop).await.expect("the person hears that the page asks for files");
    let one = send(laptop.id, "one.txt", "first").await.unwrap();
    let two = send(laptop.id, "../two words.txt", "second").await.unwrap();
    app.remote_view_files(laptop.id, &first, &[one.clone(), two]);
    title("chosen one.txt=first two words.txt=second").await;
    app.remote_view_drop(laptop.id, (260.0 / 800.0, 25.0 / 600.0), (800, 600), &[one.clone()]);
    title("dropped one.txt=first").await;

    remote_press(&app, laptop.id, 60.0, 25.0).await;
    let second = file_window(&mut laptop).await.unwrap();
    app.remote_view_files(laptop.id, &first, &[one.clone()]);
    app.remote_view_files(laptop.id, &second, &["/etc/hosts".into()]);
    title("none").await;

    remote_press(&app, laptop.id, 60.0, 25.0).await;
    let third = file_window(&mut laptop).await.unwrap();
    let ask = send(laptop.id, "ask.txt", "third").await.unwrap();
    app.remote_view_files(laptop.id, &third, &[ask]);
    let question = remote_event(&mut laptop, |event| if let RemoteViewEvent::Dialog(Some(dialog)) = event { Some(dialog) } else { None }).await;
    let question = question.expect("the question that the page asks for the file");
    app.remote_view_dialog(laptop.id, question["id"].as_str().unwrap(), true).await.unwrap();
    title("chosen ask.txt=third").await;

    remote_press(&app, laptop.id, 60.0, 25.0).await;
    file_window(&mut laptop).await.unwrap();
    app.stop_remote_view(laptop.id).await;
    title("none").await;
    assert!(send(laptop.id, "late.txt", "late").await.is_err(), "the view ended");

    let options = RemoteViewOptions { viewport: Some((800, 600)), ..Default::default() };
    let mut old = app.start_remote_view(&id, options).await.unwrap();
    assert!(send(old.id, "one.txt", "first").await.is_err(), "a view that did not ask for files sends none");
    remote_press(&app, old.id, 60.0, 25.0).await;
    assert!(file_window(&mut old).await.is_none(), "an older app does not hear about it");

    let kept = || std::fs::read_dir(root.join("user-data/browser-sent-files")).map_or(0, |files| files.count());
    assert_eq!(kept(), 3);
    app.close(&id).await.unwrap();
    assert_eq!(kept(), 0, "the files go with their tab");
    app.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

async fn icon_site() -> u16 {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut request = vec![0u8; 4096];
            let read = stream.read(&mut request).await.unwrap_or(0);
            let request = String::from_utf8_lossy(&request[..read]).to_string();
            let path = request.split_whitespace().nth(1).unwrap_or("/").to_string();
            let picture = |side: u32, color: [u8; 4]| {
                let mut png = std::io::Cursor::new(Vec::new());
                image::RgbaImage::from_pixel(side, side, image::Rgba(color)).write_to(&mut png, image::ImageFormat::Png).unwrap();
                png.into_inner()
            };
            let (status, body) = match path.as_str() {
                "/linked" => ("200 OK", b"<title>Linked</title><link rel='icon' sizes='16x16' href='/small.png'><link rel='shortcut icon' sizes='192x192' href='/large.png'>".to_vec()),
                "/plain" => ("200 OK", b"<title>Plain</title>".to_vec()),
                "/empty" => ("200 OK", b"<title>Empty</title><link rel='icon' href='data:,'>".to_vec()),
                "/small.png" => ("200 OK", picture(16, [10, 10, 200, 255])),
                "/large.png" => ("200 OK", picture(192, [200, 10, 10, 255])),
                "/favicon.ico" => ("200 OK", picture(32, [10, 200, 10, 255])),
                _ => ("404 Not Found", b"not found".to_vec()),
            };
            let kind = if body.starts_with(b"<") { "text/html" } else { "image/png" };
            let head = format!("HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
            let _ = stream.write_all(head.as_bytes()).await;
            let _ = stream.write_all(&body).await;
        }
    });
    port
}

fn icon_picture(tab: &Value) -> Option<(u32, [u8; 4])> {
    let data = tab["icon"].as_str()?.strip_prefix("data:image/png;base64,")?;
    let png = base64::engine::general_purpose::STANDARD.decode(data).ok()?;
    let picture = image::load_from_memory(&png).ok()?.to_rgba8();
    Some((picture.width(), picture.get_pixel(5, 5).0))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_tab_has_the_icon_of_its_site() {
    if chrome().is_none() {
        eprintln!("SKIP: no Chrome install found");
        return;
    }
    let port = icon_site().await;
    let root = temp_dir("app-icons");
    let app = BrowserApp::start(config(&root), Arc::new(TestShell::default())).await;
    let address = |path: &str| format!("http://127.0.0.1:{port}/{path}");
    let opened = app.open(inputs::parse_open(&json!({"url": address("linked"), "ownerThreadId": "thread-1"})).unwrap()).await.unwrap();
    assert!(opened.get("icon").is_none(), "an agent gets no picture data: {opened}");
    let id = opened["id"].as_str().unwrap().to_string();
    let linked = until_tab(&app, 10_000, &id, |tab| tab.get("icon").is_some()).await;
    assert_eq!(icon_picture(&linked), Some((48, [200, 10, 10, 255])), "the icon that fits best, made small: {linked}");

    let plain = address("plain");
    app.navigate(inputs::parse_navigate(&json!({"tabId": id, "url": plain})).unwrap()).await.unwrap();
    let shown = until_tab(&app, 10_000, &id, |tab| tab["title"] == "Plain" && icon_picture(tab).is_some_and(|(side, _)| side == 32)).await;
    assert_eq!(icon_picture(&shown), Some((32, [10, 200, 10, 255])), "a page that names no icon: {shown}");

    app.navigate(inputs::parse_navigate(&json!({"tabId": id, "url": address("empty")})).unwrap()).await.unwrap();
    let none = until_tab(&app, 10_000, &id, |tab| tab["title"] == "Empty" && tab.get("icon").is_none()).await;
    assert!(none.get("icon").is_none(), "a page that wants no icon: {none}");

    let (other, _server) = serve().await;
    app.navigate(inputs::parse_navigate(&json!({"tabId": id, "url": address("linked")})).unwrap()).await.unwrap();
    assert!(until_tab(&app, 10_000, &id, |tab| tab.get("icon").is_some()).await.get("icon").is_some());
    app.navigate(inputs::parse_navigate(&json!({"tabId": id, "url": format!("http://127.0.0.1:{other}/01-form.html")})).unwrap()).await.unwrap();
    let moved = until_tab(&app, 10_000, &id, |tab| tab["title"] == "01-form").await;
    assert!(moved.get("icon").is_none(), "another site does not keep the icon of the site before: {moved}");
    app.shutdown().await;
}
