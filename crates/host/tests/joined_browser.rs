#![allow(clippy::result_large_err)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use codebot_app_services::AppServices;
use codebot_host::api_routes::ServiceFailure;
use codebot_host::api_routes::browser::{ControlEnded, StartedView, TabAction, TabHolder, TeamBrowser, ViewEvent, ViewOptions};
use codebot_host::api_server::LoopbackTeamApi;
use codebot_host::browser_view::TeamBrowserControl;
use codebot_host::ports::{IdleRemoteScreen, TeamApi};
use codebot_servers::browser::{DroppedFiles, JoinedBrowser, ViewFrame, ViewWindows};
use codebot_servers::error::Outcome;
use codebot_servers::manager::{ManagerConfig, RemoteServerManager};
use codebot_servers::sign_in::SignIn;
use codebot_servers::store::TokenCipher;
use codebot_team::store::{SharedTeamStore, TeamStore};
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use tokio::sync::mpsc;

const PASSWORD: &str = "correct horse battery";
const WINDOW: &str = "main";
const NO_SITE: &str = "Unable to open http://a.invalid/: Error: Navigation failed: net::ERR_NAME_NOT_RESOLVED";

type Answer<'a, T> = BoxFuture<'a, Result<T, ServiceFailure>>;

struct Cipher;
impl TokenCipher for Cipher {
    fn encrypt(&self, value: &str) -> Outcome<Vec<u8>> {
        Ok(value.as_bytes().to_vec())
    }
    fn decrypt(&self, value: &[u8]) -> Outcome<String> {
        Ok(String::from_utf8_lossy(value).into_owned())
    }
}

/// The browser of the host with one tab. It writes down what the joined computer asks for.
#[derive(Default)]
struct Browser {
    asked: Mutex<Vec<String>>,
    held: Mutex<bool>,
    page: Mutex<Option<String>>,
    view: Mutex<Option<mpsc::UnboundedSender<ViewEvent>>>,
}

impl Browser {
    fn note(&self, asked: String) {
        self.asked.lock().unwrap().push(asked);
    }

    fn show(&self, event: ViewEvent) {
        self.view.lock().unwrap().as_ref().expect("an open view").send(event).ok().expect("the view reads");
    }

    async fn wait(&self, asked: &str) {
        for _ in 0..500 {
            if self.asked.lock().unwrap().iter().any(|seen| seen == asked) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("not asked: {asked}; {:?}", self.asked.lock().unwrap());
    }
}

fn tab(id: &str, url: &str) -> Value {
    json!({ "id": id, "title": "Example", "url": url, "loading": false, "ownerAgentId": "a1", "ownerThreadId": null })
}

impl TeamBrowser for Browser {
    fn list_tabs(&self) -> BoxFuture<'_, Value> {
        Box::pin(async {
            let page = self.page.lock().unwrap().clone();
            let mut shown = tab("t1", page.as_deref().unwrap_or("https://example.test/"));
            shown["userControl"] = json!(*self.held.lock().unwrap());
            shown["canGoBack"] = json!(true);
            shown["canGoForward"] = json!(false);
            json!([shown])
        })
    }
    fn display_state(&self) -> BoxFuture<'_, Value> {
        Box::pin(async { json!({ "tabs": self.list_tabs().await, "activeTabId": "t1" }) })
    }
    fn control_state(&self) -> BoxFuture<'_, Value> {
        Box::pin(async { json!({ "sessions": [] }) })
    }
    fn open(&self, url: String, _: Option<String>, _: Option<String>, focus: bool) -> Answer<'_, Value> {
        self.note(format!("open {url} {focus}"));
        Box::pin(async move { if url.contains(".invalid") { Err(ServiceFailure::Failed(NO_SITE.into())) } else { Ok(tab("t2", &url)) } })
    }
    fn tab_action(&self, tab: String, action: TabAction) -> Answer<'_, Value> {
        self.note(format!("{tab} {action:?}"));
        let preview = action == TabAction::Preview;
        if let TabAction::Load(url) = action {
            *self.page.lock().unwrap() = Some(url);
        }
        let shown = json!({ "dataUrl": "data:image/jpeg;base64,AQID", "width": 8, "height": 5 });
        Box::pin(async move { Ok(if preview { shown } else { Value::Null }) })
    }
    fn start_view(&self, tab: String, options: ViewOptions) -> Answer<'_, StartedView> {
        self.note(format!("view {tab} {:?} copy={} files={}", options.frame_box, options.page_copy, options.files));
        let (sender, events) = mpsc::unbounded_channel();
        *self.view.lock().unwrap() = Some(sender);
        Box::pin(async { Ok((1, events)) })
    }
    fn view_context_menu(&self, _: u64, _: (f64, f64), _: (u32, u32)) -> Answer<'_, Value> {
        Box::pin(async { Ok(Value::Null) })
    }
    fn take_user_control(&self, _: String, _: TabHolder) -> Answer<'_, ()> {
        *self.held.lock().unwrap() = true;
        Box::pin(async { Ok(()) })
    }
    fn release_user_control(&self, _: String) -> BoxFuture<'_, ()> {
        *self.held.lock().unwrap() = false;
        Box::pin(async {})
    }
    fn release_member_control(&self, _: ControlEnded) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
    fn start_teach(&self, _: String, _: TabHolder) -> Answer<'_, ()> {
        Box::pin(async { Ok(()) })
    }
    fn stop_teach(&self, _: String, _: TabHolder, _: bool) -> BoxFuture<'_, Value> {
        Box::pin(async { json!([{ "kind": "page", "host": "example.test", "path": "/" }]) })
    }
    fn stop_loading(&self, tab: String) -> Answer<'_, ()> {
        self.note(format!("{tab} stop"));
        Box::pin(async { Ok(()) })
    }
    fn answer_permission(&self, answer: Value) -> Answer<'_, ()> {
        self.note(format!("permission {} {}", answer["tabId"], answer["allow"]));
        Box::pin(async { Ok(()) })
    }
    fn answer_http_sign_in(&self, answer: Value) -> Answer<'_, ()> {
        self.note(format!("http sign-in {} {}", answer["tabId"], answer["username"]));
        Box::pin(async { Ok(()) })
    }
    fn import_sign_in(&self, tab: String, cookies: Vec<Value>, storage: Option<Value>) -> Answer<'_, (u64, u64)> {
        self.note(format!("{tab} sign-in {} {}", json!(cookies), storage.unwrap_or_default()));
        Box::pin(async move { Ok((cookies.len() as u64, 1)) })
    }
    fn set_visible(&self, _: Value) -> Answer<'_, ()> {
        Box::pin(async { Ok(()) })
    }
    fn stop_view(&self, _: u64) -> BoxFuture<'_, ()> {
        self.note("view stopped".into());
        Box::pin(async {})
    }
    fn check_view_input(&self, _: &Value) -> bool {
        true
    }
    fn view_input(&self, _: u64, input: Value, frame: Option<(u32, u32)>) -> Answer<'_, ()> {
        self.note(format!("input {} {frame:?}", input["type"].as_str().unwrap_or_default()));
        Box::pin(async { Ok(()) })
    }
    fn view_copy(&self, _: u64, _: usize) -> Answer<'_, Option<String>> {
        Box::pin(async { Ok(Some("selected".into())) })
    }
    fn view_dialog(&self, _: u64, id: String, accept: bool) -> Answer<'_, ()> {
        self.note(format!("dialog {id} {accept}"));
        Box::pin(async { Ok(()) })
    }
    fn view_keep_file(&self, view: u64, name: String, bytes: Vec<u8>) -> Answer<'_, String> {
        self.note(format!("file {view} {name} {:?}", String::from_utf8_lossy(&bytes)));
        Box::pin(async move {
            if name.starts_with("slow") {
                tokio::time::sleep(Duration::from_millis(1_500)).await;
            }
            if name.starts_with("refused") { Err(ServiceFailure::Failed("The disk is full.".into())) } else { Ok(format!("word of {name}")) }
        })
    }
    fn view_files(&self, _: u64, id: String, files: Vec<String>) -> Answer<'_, ()> {
        self.note(format!("files {id} {files:?}"));
        Box::pin(async { Ok(()) })
    }
    fn view_drop(&self, _: u64, at: (f64, f64), frame: (u32, u32), files: Vec<String>) -> Answer<'_, ()> {
        self.note(format!("drop {at:?} {frame:?} {files:?}"));
        Box::pin(async { Ok(()) })
    }
}

/// The window of the joined computer.
#[derive(Default)]
struct Window {
    shown: Mutex<Vec<String>>,
    /// The files that the person chooses.
    chosen: Mutex<Option<Vec<String>>>,
}

impl Window {
    fn note(&self, shown: String) {
        self.shown.lock().unwrap().push(shown);
    }

    async fn wait(&self, shown: &str) {
        for _ in 0..500 {
            if self.shown.lock().unwrap().iter().any(|seen| seen == shown) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("not shown: {shown}; {:?}", self.shown.lock().unwrap());
    }

    fn has(&self, start: &str) -> bool {
        self.shown.lock().unwrap().iter().any(|seen| seen.starts_with(start))
    }
}

impl ViewWindows for Window {
    fn event(&self, owner: &str, event: Value) {
        self.note(format!("{owner} {event}"));
    }
    fn frame(&self, owner: &str, tab_id: &str, frame: ViewFrame<'_>) {
        self.note(format!("{owner} {tab_id} frame {} {}x{} {:?}", frame.sequence, frame.width, frame.height, frame.image));
    }
    fn write_clipboard(&self, text: String) {
        self.note(format!("clipboard {text}"));
    }
    fn frame_size(&self, _: &str) -> Option<(u32, u32)> {
        Some((1600, 1000))
    }
    fn display_state(&self, state: Value) {
        self.note(format!("tabs {} active {}", state["tabs"][0]["id"], state["activeTabId"]));
    }
    fn pick_files(&self, owner: &str, multiple: bool) -> BoxFuture<'static, Option<Vec<String>>> {
        self.note(format!("choose {owner} {multiple}"));
        let chosen = self.chosen.lock().unwrap().clone();
        Box::pin(async move { chosen })
    }
}

struct Setup {
    folders: [tempfile::TempDir; 2],
    _api: LoopbackTeamApi,
    host: Arc<Browser>,
    window: Arc<Window>,
    browser: Arc<JoinedBrowser>,
    server: String,
}

fn joined(folder: &std::path::Path) -> (RemoteServerManager, Arc<Window>, Arc<JoinedBrowser>) {
    let mut config = ManagerConfig::new(folder.join("servers.json"), Arc::new(Cipher), AppServices::default());
    config.app_version = Some("1.2.3".into());
    let manager = RemoteServerManager::new(config);
    let window = Arc::new(Window::default());
    let browser = JoinedBrowser::new(manager.clone(), Arc::clone(&window) as Arc<dyn ViewWindows>);
    (manager, window, browser)
}

async fn setup() -> Setup {
    let folders = [tempfile::tempdir().expect("a folder"), tempfile::tempdir().expect("a folder")];
    let mut store = TeamStore::open(folders[0].path().join("codebot-team-server-v2.json"));
    store.initialize().expect("initialize");
    store.configure("Test Server", "owner", PASSWORD).expect("configure");
    let screen = Arc::new(IdleRemoteScreen::new("darwin", false, false, None));
    let control = Arc::new(TeamBrowserControl::default());
    let api = LoopbackTeamApi::new(SharedTeamStore::new(store), screen, control, None, None);
    let host = Arc::new(Browser::default());
    let port = Arc::clone(&host);
    api.install_routes(|routes| routes.set_browser(port));
    let port = api.start().await.expect("start").expect("a port");

    let (manager, window, browser) = joined(folders[1].path());
    let identity = api.store().lock().identity().expect("an identity");
    manager.start_event_connections().await;
    let details = json!({
        "serverId": identity.server_id, "apiUrl": format!("http://127.0.0.1:{port}"), "fingerprint": identity.fingerprint,
        "publicKey": identity.public_key, "username": "owner", "password": PASSWORD,
    });
    manager.attach_local_server(&details).await.expect("the computer joins");
    manager.select(&identity.server_id).await.expect("the server opens");
    Setup { folders, _api: api, host, window, browser, server: identity.server_id }
}

impl Setup {
    async fn call(&self, channel: &str, input: Value) -> Value {
        self.browser.call(&self.server, channel, input).await.unwrap_or_else(|failure| panic!("{channel}: {failure}"))
    }

    async fn view(&self) {
        self.host.asked.lock().unwrap().clear();
        self.browser.start_view(&self.server, "t1", WINDOW).await.expect("the view starts");
        self.host.wait("view t1 Some((1600, 1000)) copy=true files=true").await;
    }

    fn frame(&self) {
        self.host.show(ViewEvent::Frame { width: 800, height: 500, image: Arc::new(vec![1_u8, 2, 3]) });
    }

    /// A file of the joined computer.
    fn file(&self, name: &str, content: &str) -> String {
        let path = self.folders[1].path().join(name);
        std::fs::write(&path, content).expect("write the file");
        path.to_string_lossy().into_owned()
    }

    fn press(&self) {
        self.browser.send_input(&json!({ "type": "pointer", "action": "up", "x": 0.5, "y": 0.5, "button": "left", "sequence": 1 }));
    }

    /// The page opens its file window.
    fn chooser(&self, id: &str, multiple: bool, folder: bool) {
        self.host.show(ViewEvent::FileChooser { id: id.into(), multiple, folder });
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_browser_panel_of_a_joined_computer_uses_the_browser_of_the_host() {
    let setup = setup().await;
    let listed = setup.call("browser:list-tabs", Value::Null).await;
    assert_eq!((&listed[0]["id"], &listed[0]["canGoBack"], listed[0].get("userControl")), (&json!("t1"), &json!(true), None));
    setup.call("browser:take-control", json!({ "tabId": "t1" })).await;
    let display = setup.call("browser:get-display-state", Value::Null).await;
    assert_eq!((&display["activeTabId"], &display["tabs"][0]["userControl"]), (&json!("t1"), &json!(true)));
    setup.call("browser:release-control", json!({ "tabId": "t1" })).await;
    let opened = setup.call("browser:open", json!({ "url": "https://new.test/", "focus": true })).await;
    assert_eq!(opened["id"], "t2");
    setup.call("browser:navigate", json!({ "tabId": "t1", "url": "https://next.test/" })).await;
    setup.call("browser:navigate", json!({ "tabId": "t1", "direction": "back" })).await;
    for channel in ["browser:activate", "browser:reload", "browser:stop", "browser:close"] {
        setup.call(channel, json!({ "tabId": "t1" })).await;
    }
    setup.call("browser:answer-permission", json!({ "tabId": "t1", "requestId": "p1", "allow": false })).await;
    setup.call("browser:http-sign-in-answer", json!({ "tabId": "t1", "username": "ada", "password": "x" })).await;
    for asked in [
        "open https://new.test/ true",
        "t1 Load(\"https://next.test/\")",
        "t1 Back",
        "t1 Activate",
        "t1 Reload",
        "t1 stop",
        "t1 Close",
        r#"permission "t1" false"#,
        r#"http sign-in "t1" "ada""#,
    ] {
        setup.host.wait(asked).await;
    }
    assert_eq!(setup.call("browser:capture-preview", json!({ "tabId": "t1" })).await["width"], 8);
    assert_eq!(setup.call("browser:get-control-state", Value::Null).await, json!({ "sessions": [] }));
    setup.call("browser:teach-start", json!({ "tabId": "t1" })).await;
    let steps = setup.call("browser:teach-stop", json!({ "tabId": "t1", "save": true })).await;
    assert_eq!(steps, json!([{ "kind": "page", "host": "example.test", "path": "/" }]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_joined_computer_says_why_a_page_does_not_open() {
    let setup = setup().await;
    let asked = json!({ "url": "http://a.invalid/", "focus": true });
    let failure = setup.browser.call(&setup.server, "browser:open", asked).await.unwrap_err().to_string();
    assert!(failure.contains(NO_SITE), "{failure}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sign_in_on_this_computer_goes_to_the_tab_of_the_host() {
    let setup = setup().await;
    let send = async |sign_in: &SignIn, check: bool| setup.browser.import_sign_in(&setup.server, "t1", sign_in, check).await.unwrap();
    let show = |page: &str| *setup.host.page.lock().unwrap() = Some(page.to_string());
    let cookie = json!({
        "name": "sid", "value": "1", "domain": ".example.test", "path": "/", "secure": true, "httpOnly": true, "sameSite": "lax",
        "expirationDate": null,
    });
    let storage = json!({ "origin": "https://example.test", "entries": [{ "name": "token", "value": "x" }] });
    let sign_in = SignIn {
        host: "example.test".into(),
        cookies: vec![cookie.clone()],
        storage: Some(storage.clone()),
        page: Some("https://example.test/home".into()),
    };
    show("https://example.test/login");
    assert_eq!(send(&sign_in, false).await, (2, true));
    setup.host.wait(&format!("t1 sign-in {} {storage}", json!([cookie]))).await;
    assert_eq!(send(&sign_in, true).await, (2, true), "the tab opens the page that the site showed here");
    setup.host.wait("t1 Load(\"https://example.test/home\")").await;
    show("https://example.test/login");
    let refused = SignIn { page: Some("https://example.test/login?again=1".into()), ..sign_in };
    assert_eq!(send(&refused, true).await, (2, false), "the site still asks for the sign-in");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_live_view_shows_the_tab_of_the_host_and_takes_the_input() {
    let setup = setup().await;
    setup.view().await;
    setup.frame();
    setup.window.wait("main t1 frame 1 800x500 [1, 2, 3]").await;
    setup.browser.send_input(&json!({ "type": "ack", "sequence": 1 }));
    setup.browser.send_input(&json!({ "type": "pointer", "action": "down", "x": 0.5, "y": 0.5, "button": "left", "sequence": 1 }));
    setup.browser.send_input(&json!({ "type": "ime", "text": "é", "commit": true }));
    setup.browser.send_input(&json!({ "type": "copy" }));
    setup.host.wait("input pointer Some((800, 500))").await;
    setup.host.wait("input paste None").await;
    setup.window.wait(r#"main {"type":"copied","text":"selected","tabId":"t1"}"#).await;
    setup.host.show(ViewEvent::PageCopied("from the page".into()));
    setup.window.wait("clipboard from the page").await;
    setup.host.show(ViewEvent::Dialog(Some(json!({ "id": "d1", "type": "confirm", "message": "Leave?" }))));
    setup.window.wait(r#"main {"type":"dialog","dialog":{"id":"d1","type":"confirm","message":"Leave?"},"tabId":"t1"}"#).await;
    setup.browser.send_input(&json!({ "type": "dialog", "id": "d1", "accept": true }));
    setup.host.wait("dialog d1 true").await;

    setup.browser.stop_view(Some("another-window")).await;
    assert!(setup.browser.active());
    setup.browser.stop_view(Some(WINDOW)).await;
    assert!(!setup.browser.active());
    setup.host.wait("view stopped").await;
    assert!(!setup.window.has(r#"main {"type":"stopped""#), "the window asked for the end");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_live_view_that_the_host_ends_says_why() {
    let setup = setup().await;
    setup.view().await;
    setup.host.show(ViewEvent::Ended("The tab was closed.".into()));
    setup.window.wait(r#"main {"type":"stopped","tabId":"t1","reason":"The tab was closed."}"#).await;
    assert!(!setup.browser.active());
    setup.view().await;
    setup.frame();
    setup.window.wait("main t1 frame 1 800x500 [1, 2, 3]").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_live_view_after_a_start_of_the_app_waits_for_the_link() {
    let setup = setup().await;
    let (manager, window, browser) = joined(setup.folders[1].path());
    manager.initialize().await.expect("the list of servers");
    assert!(!browser.supports(&setup.server, "browser-view"), "nothing is known before the first request");
    browser.start_view(&setup.server, "t1", WINDOW).await.expect("the view starts");
    setup.host.wait("view t1 Some((1600, 1000)) copy=true files=true").await;
    setup.frame();
    window.wait("main t1 frame 1 800x500 [1, 2, 3]").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_view_of_a_tab_that_is_gone_brings_the_tabs_of_now() {
    let setup = setup().await;
    let failure = setup.browser.start_view(&setup.server, "t9", WINDOW).await.expect_err("the host has no such tab");
    assert_eq!(failure.message(), "Browser tab not found.");
    setup.window.wait(r#"tabs "t1" active "t1""#).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_page_of_the_host_gets_files_of_the_joined_computer() {
    let setup = setup().await;
    let (one, empty) = (setup.file("one é.txt", "first"), setup.file("empty.txt", ""));
    let choose = |files: &[&String]| *setup.window.chosen.lock().unwrap() = Some(files.iter().map(|file| file.to_string()).collect());
    setup.view().await;
    setup.frame();
    setup.window.wait("main t1 frame 1 800x500 [1, 2, 3]").await;

    setup.chooser("c0", true, false);
    setup.host.wait("files c0 []").await;
    assert!(!setup.window.has("choose"), "nobody pressed a button of the page");

    choose(&[&one, &empty]);
    setup.press();
    setup.chooser("c1", true, false);
    setup.window.wait("choose main true").await;
    setup.host.wait("file 1 one é.txt \"first\"").await;
    setup.host.wait("file 1 empty.txt \"\"").await;
    setup.host.wait(r#"files c1 ["word of one é.txt", "word of empty.txt"]"#).await;
    setup.chooser("c2", false, false);
    setup.host.wait("files c2 []").await;
    assert!(!setup.window.has("choose main false"), "one press opens one file window");

    *setup.window.chosen.lock().unwrap() = None;
    setup.press();
    setup.chooser("c3", false, false);
    setup.window.wait("choose main false").await;
    setup.host.wait("files c3 []").await;

    let drop_one = |x: f64| setup.browser.drop_files(DroppedFiles { paths: vec![one.clone()], x, y: 0.25, sequence: Some(1) });
    drop_one(0.5).expect("the host takes files");
    setup.host.wait(r#"drop (0.5, 0.25) (800, 500) ["word of one é.txt"]"#).await;
    assert!(!setup.window.has(r#"main {"type":"files""#), "nothing to say about files that are there at once");
    setup.browser.stop_view(None).await;
    drop_one(0.75).expect("no page is open");
    setup.host.wait("view stopped").await;
    assert!(!setup.host.asked.lock().unwrap().iter().any(|asked| asked.starts_with("drop (0.75")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_person_hears_what_becomes_of_the_files() {
    let setup = setup().await;
    let choose = |file: String| *setup.window.chosen.lock().unwrap() = Some(vec![file]);
    setup.view().await;
    setup.press();
    setup.chooser("c1", false, true);
    setup.window.wait(r#"main {"type":"files","tabId":"t1","state":"failed","message":"A folder cannot go to a page on another computer. Attach its files to a message and ask the agent to put them on the page."}"#).await;
    setup.host.wait("files c1 []").await;
    assert!(!setup.window.has("choose"), "a folder cannot go");

    choose(setup.folders[1].path().join("gone.txt").to_string_lossy().into_owned());
    setup.press();
    setup.chooser("c2", false, false);
    setup.window.wait(r#"main {"type":"files","tabId":"t1","state":"failed","message":"gone.txt is empty or CodeBot cannot read it. Save the file again, then attach it again."}"#).await;
    setup.host.wait("files c2 []").await;

    choose(setup.file("refused.txt", "x"));
    setup.press();
    setup.chooser("c3", false, false);
    setup.host.wait("files c3 []").await;
    assert!(setup.window.has(r#"main {"type":"files","tabId":"t1","state":"failed","message":"The disk is full."#));
    assert!(!setup.window.has(r#"main {"type":"files","tabId":"t1","state":"sending""#));

    choose(setup.file("slow.txt", "x"));
    setup.press();
    setup.chooser("c4", false, false);
    setup.window.wait(r#"main {"type":"files","tabId":"t1","state":"sending"}"#).await;
    setup.window.wait(r#"main {"type":"files","tabId":"t1","state":"sent"}"#).await;
    setup.host.wait(r#"files c4 ["word of slow.txt"]"#).await;
}
