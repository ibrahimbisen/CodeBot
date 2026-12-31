//! The agents' browser tools (`BrowserApp::handle_agent_tool`) and the secure sign-in on real pages in the pinned test
//! Chrome. Local pages only; never the person's browser or profile.
mod common;
use codebot_browser::app::agent::AgentToolCall;
use codebot_browser::app::forms::{CardSecret, CardVault};
use codebot_browser::app::{AppConfig, AppShell, BoxFuture, BrowserApp, ControlHolder, FilePick, ThreadChat, WindowMetrics, inputs};
use codebot_browser::screencast::Frame;
use common::{chrome, chrome_root, temp_dir};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::{TlsAcceptor, rustls};

#[derive(Default)]
struct TestShell {
    events: Mutex<Vec<Value>>,
}

impl AppShell for TestShell {
    fn display_state(&self, _state: Value) {}

    fn live_view(&self, _owner: &str, event: Value) {
        self.events.lock().unwrap().push(event);
    }

    fn live_frame(&self, _owner: &str, _tab_id: &str, _sequence: u64, _frame: Arc<Frame>) {}

    fn pick_files(&self, _owner: &str, _pick: FilePick) -> BoxFuture<Option<Vec<String>>> {
        Box::pin(async { None })
    }

    fn ask_browser_download(&self) -> BoxFuture<bool> {
        Box::pin(async { false })
    }

    fn agent_chat(&self, thread_id: &str) -> Option<ThreadChat> {
        let side_thread = match thread_id {
            "thread" => None,
            "side" => Some(("task-1".to_string(), "Read the \"news\"".to_string())),
            _ => return None,
        };
        Some(ThreadChat { agent_id: "agent".into(), side_thread })
    }

    fn view_window(&self, _target: inputs::ViewTarget) -> Option<WindowMetrics> {
        Some(WindowMetrics { zoom: 1.0, scale: 2.0 })
    }

    fn redact(&self, text: &str) -> String {
        text.to_string()
    }

    fn log(&self, what: &str, error: &str) {
        eprintln!("app log: {what}: {error}");
    }
}

const PAGES: [(&str, &str); 20] = [
    ("GET /files", "<title>Files</title><a id=save download=report.txt href=/report>Save</a>"),
    ("GET /report", "Numbers of the week"),
    (
        "GET /pay",
        "<title>Pay</title><form method=post action=/pay><input id=number name=number aria-label='Card number' maxlength=19>\
         <input id=code name=code aria-label='Security code' maxlength=4><input id=owner name=owner aria-label=Owner>\
         <select id=month name=month aria-label=Month><option value=''>Month<option value=3>March<option value=4>April</select>\
         <select id=year name=year aria-label=Year><option value=30>2030<option value=31>2031</select><button id=pay>Pay</button></form>\
         <script>number.oninput = () => { number.value = number.value.replace(/\\D/g, '').replace(/(.{4})(?=.)/g, '$1 ') }</script>",
    ),
    (
        "GET /checkout",
        "<title>Checkout</title><form><input id=holder autocomplete=cc-name aria-label='Name on card'>\
         <select id=month autocomplete=cc-exp-month aria-label=Month><option>April</select>\
         <input class=box maxlength=1 inputmode=numeric><input class=box maxlength=1 inputmode=numeric><input class=box maxlength=1 inputmode=numeric>\
         <input class=box maxlength=1 inputmode=numeric></form><p>Ada opened the shop in April</p>\
         <script>const boxes = [...document.querySelectorAll('.box')]; const joined = () => boxes.map((box) => box.value).join('')</script>",
    ),
    ("POST /pay", "<title>Paid</title><p>Thank you</p>"),
    (
        "GET /dialogs",
        "<title>Dialogs</title><button id=ask onclick=\"document.title = confirm('Delete it?') ? 'deleted' : 'kept'\">Ask</button>\
         <button id=twice onclick=\"document.title = confirm('First?') && confirm('Second?') ? 'both' : 'one'\">Twice</button>",
    ),
    ("GET /alert", "<title>Alert</title><p id=state>Start</p><script>setTimeout(() => { alert('Hello there'); state.textContent = 'Ready'; }, 50)</script>"),
    (
        "GET /form",
        "<title>Form</title><form><input id=name aria-label=Name><input id=city aria-label=City value=Old><textarea id=note aria-label=Note></textarea></form>\
         <button id=go onclick=\"document.title = [name1(), city.value, note.value].join('|')\">Go</button><script>const name1 = () => document.querySelector('#name').value</script>",
    ),
    ("GET /links", "<title>Links</title><a id=next href=/slow>Next</a>"),
    ("GET /slow", "<title>Next page</title><h1>The next page</h1>"),
    ("GET /errors", "<title>Errors</title><p>Text</p><button id=save onclick=\"console.error('Save failed')\">Save</button><script>console.error('Load failed')</script>"),
    ("GET /drawn", "<title>Drawn</title><body style=margin:0><canvas id=c width=600 height=400></canvas><script>c.getContext('2d').fillRect(0, 0, 300, 200)</script>"),
    ("GET /login", "<title>Sign in</title><form method=post action=/login><input id=user name=user><input id=password type=password name=password><button id=go>Go</button></form>"),
    ("POST /login", "<title>Inside</title><h1>Welcome back</h1>"),
    (
        "GET /login-app",
        "<title>Sign in</title><form id=form><input id=password type=password><button id=go>Go</button></form><p id=state></p>\
         <script>form.onsubmit = (event) => { event.preventDefault(); state.textContent = 'Inside'; }</script>",
    ),
    (
        "GET /login-echo",
        "<title>Sign in</title><form id=form><input id=password type=password><button id=go>Go</button></form><p id=state></p>\
         <script>form.onsubmit = (event) => { event.preventDefault(); state.textContent = 'You typed ' + password.value; }</script>",
    ),
    ("GET /login-address", "<title>Sign in</title><form method=get action=/login-address><input id=password type=password name=password><button id=go>Go</button></form>"),
    (
        "GET /login-steps",
        "<title>Sign in</title><form method=post action=/login><input id=user type=text name=user aria-label=User><input id=hidden type=password name=password style=display:none>\
         <button id=go>Go</button></form>",
    ),
    ("GET /crash", "<title>Crash</title><p>Alive</p>"),
    ("GET /loop", "<title>Loop</title><button id=loop onclick=\"while (true) {}\">Loop</button>"),
];

struct Site {
    scheme: &'static str,
    port: u16,
    seen: Arc<Mutex<Vec<String>>>,
}

fn self_signed() -> TlsAcceptor {
    let made = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_string()]).unwrap();
    let key = rustls::pki_types::PrivateKeyDer::try_from(made.key_pair.serialize_der()).unwrap();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider).with_safe_default_protocol_versions().unwrap();
    TlsAcceptor::from(Arc::new(config.with_no_client_auth().with_single_cert(vec![made.cert.der().clone()], key).unwrap()))
}

async fn answer(mut stream: impl AsyncRead + AsyncWrite + Unpin, log: Arc<Mutex<Vec<String>>>) {
    let mut request = Vec::new();
    let mut part = [0u8; 4096];
    loop {
        let read = stream.read(&mut part).await.unwrap_or(0);
        request.extend_from_slice(&part[..read]);
        let text = String::from_utf8_lossy(&request).to_string();
        let Some(end) = text.find("\r\n\r\n") else {
            if read == 0 {
                return;
            }
            continue;
        };
        let length = text.lines().find_map(|line| line.to_ascii_lowercase().strip_prefix("content-length:").map(|n| n.trim().parse().unwrap_or(0)));
        if read == 0 || request.len() >= end + 4 + length.unwrap_or(0) {
            break;
        }
    }
    let text = String::from_utf8_lossy(&request).to_string();
    let line = text.lines().next().unwrap_or_default().to_string();
    let mut words = line.split(' ');
    let (method, address) = (words.next().unwrap_or_default(), words.next().unwrap_or_default());
    log.lock().unwrap().push(format!("{method} {address} {}", text.split("\r\n\r\n").nth(1).unwrap_or_default()));
    let route = format!("{method} {}", address.split('?').next().unwrap_or_default());
    if route == "GET /slow" {
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let page = PAGES.iter().find(|page| page.0 == route).map(|page| page.1);
    let (status, body) = page.map_or(("404 Not Found", "Not found"), |body| ("200 OK", body));
    let head = format!("HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len() + 15);
    let _ = stream.write_all(format!("{head}<!doctype html>{body}").as_bytes()).await;
    let _ = stream.shutdown().await;
}

impl Site {
    async fn start(tls: Option<TlsAcceptor>) -> Site {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (log, scheme) = (seen.clone(), if tls.is_some() { "https" } else { "http" });
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (log, tls) = (log.clone(), tls.clone());
                tokio::spawn(async move {
                    match tls {
                        None => answer(stream, log).await,
                        Some(tls) => {
                            if let Ok(stream) = tls.accept(stream).await {
                                answer(stream, log).await;
                            }
                        }
                    }
                });
            }
        });
        Site { scheme, port, seen }
    }

    fn url(&self, path: &str) -> String {
        format!("{}://127.0.0.1:{}{path}", self.scheme, self.port)
    }

    fn requests(&self, start: &str) -> usize {
        self.seen.lock().unwrap().iter().filter(|line| line.starts_with(start)).count()
    }
}

#[derive(Default)]
struct Cards {
    approved: Mutex<bool>,
    asked: Mutex<Vec<(String, Vec<String>)>>,
}

impl CardVault for Cards {
    fn card(&self, id: &str) -> Option<CardSecret> {
        (id == "card").then(|| CardSecret {
            number: "4242 4242 4242 4242".into(),
            security_code: "987".into(),
            exp_month: 4,
            exp_year: 2031,
            name_on_card: "Ada Lovelace".into(),
        })
    }

    fn approved(&self, _id: &str, _page: &str, _frames: &[String]) -> bool {
        *self.approved.lock().unwrap()
    }

    fn approve(&self, _id: &str, page: &str, frames: &[String]) -> BoxFuture<Result<bool, String>> {
        self.asked.lock().unwrap().push((page.to_string(), frames.to_vec()));
        *self.approved.lock().unwrap() = true;
        Box::pin(async { Ok(true) })
    }
}

struct Agent {
    app: Arc<BrowserApp>,
    shell: Arc<TestShell>,
    cards: Arc<Cards>,
    site: Site,
    root: PathBuf,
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

impl Agent {
    async fn start(tag: &str) -> Option<Agent> {
        if chrome().is_none() {
            eprintln!("SKIP: no Chrome install found");
            return None;
        }
        let root = temp_dir(tag);
        let config = config(&root);
        Some(Agent::start_with(root, config, Site::start(None).await).await)
    }

    async fn start_with(root: PathBuf, config: AppConfig, site: Site) -> Agent {
        let shell = Arc::new(TestShell::default());
        let app = BrowserApp::start(config, shell.clone()).await;
        Agent { app, shell, cards: Arc::default(), site, root }
    }

    async fn call(&self, tool: &str, args: Value) -> (bool, Vec<Value>) {
        self.call_in("turn", tool, args).await
    }

    async fn call_in(&self, turn: &str, tool: &str, args: Value) -> (bool, Vec<Value>) {
        self.call_from("thread", turn, tool, args).await
    }

    async fn call_from(&self, thread: &str, turn: &str, tool: &str, args: Value) -> (bool, Vec<Value>) {
        let call = AgentToolCall {
            tool: tool.into(),
            args,
            thread_id: thread.into(),
            turn_id: turn.into(),
            owner_agent_id: Some("agent".into()),
            parse_step: Arc::new(|step| Ok(step.clone())),
            cards: Some(self.cards.clone()),
            site_memories: Some(Arc::new(|host| vec![json!({ "id": "memory", "site": host, "text": "Use the second button." })])),
        };
        let answer = self.app.handle_agent_tool(call).await;
        (answer["success"] == json!(true), answer["contentItems"].as_array().cloned().unwrap_or_default())
    }

    async fn ok(&self, tool: &str, args: Value) -> Value {
        let (success, items) = self.call(tool, args).await;
        assert!(success, "{tool}: {items:?}");
        parsed(&items)
    }

    async fn refused(&self, tool: &str, args: Value) -> String {
        let (success, items) = self.call(tool, args).await;
        assert!(!success, "{tool}: {items:?}");
        items[0]["text"].as_str().unwrap_or_default().to_string()
    }

    async fn open(&self, path: &str) -> (String, Value) {
        let page = self.ok("open", json!({ "url": self.site.url(path) })).await;
        (page["tabId"].as_str().unwrap_or_else(|| panic!("no tab: {page}")).to_string(), page)
    }

    async fn value(&self, tab: &str, expression: &str) -> Value {
        self.ok("evaluate", json!({ "tabId": tab, "expression": expression })).await
    }

    async fn end(self) {
        self.app.shutdown().await;
        let _ = std::fs::remove_dir_all(&self.root);
    }

    fn listed(&self, tab: &str) -> Value {
        self.app.list_tabs().as_array().unwrap().iter().find(|listed| listed["id"] == tab).cloned().unwrap_or(Value::Null)
    }
}

fn parsed(items: &[Value]) -> Value {
    let text = items[0]["text"].as_str().unwrap_or_default();
    serde_json::from_str(text).unwrap_or_else(|_| json!(text))
}

fn css(selector: &str) -> Value {
    json!({ "kind": "css", "selector": selector })
}

fn reference(snapshot: &Value, name: &str) -> String {
    let lines = snapshot["elements"].as_array().unwrap_or_else(|| panic!("no elements: {snapshot}"));
    let line = lines.iter().filter_map(Value::as_str).find(|line| line.contains(&format!("\"{name}\"")));
    line.unwrap_or_else(|| panic!("no {name}: {snapshot}")).split(' ').next().unwrap().to_string()
}

fn image_size(item: &Value) -> (u32, u32) {
    use base64::Engine;
    let data = item["imageUrl"].as_str().and_then(|url| url.strip_prefix("data:image/png;base64,")).unwrap_or_else(|| panic!("no image: {item}"));
    let bytes = base64::engine::general_purpose::STANDARD.decode(data).unwrap();
    let side = |at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap());
    (side(16), side(20))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_page_dialog_goes_to_the_agent_that_opened_it() {
    let Some(agent) = Agent::start("agent-dialogs").await else { return };
    let (tab, _) = agent.open("/dialogs").await;
    let started = Instant::now();
    let asked = agent.ok("click", json!({ "tabId": tab, "target": css("#ask"), "snapshot": true })).await;
    assert!(started.elapsed() < Duration::from_secs(5), "the answer does not wait for the dialog: {:?}", started.elapsed());
    assert_eq!((asked["dialog"]["type"].as_str(), asked["dialog"]["message"].as_str()), (Some("confirm"), Some("Delete it?")), "{asked}");
    let id = asked["dialog"]["id"].clone();
    let listed = agent.ok("list_tabs", json!({})).await;
    assert_eq!(listed["tabs"][0]["dialog"]["id"], id, "{listed}");
    let blocked = agent.refused("evaluate", json!({ "tabId": tab, "expression": "1 + 1" })).await;
    assert!(blocked.contains("handle_dialog") && blocked.contains(id.as_str().unwrap()), "{blocked}");
    let answered = agent.ok("handle_dialog", json!({ "tabId": tab, "dialogId": id, "accept": true })).await;
    assert_eq!((answered["answered"].as_str(), answered["title"].as_str()), (Some("accepted"), Some("deleted")), "{answered}");
    assert_eq!(agent.value(&tab, "document.title").await, "deleted");
    let closed = agent.refused("handle_dialog", json!({ "tabId": tab, "dialogId": id, "accept": true })).await;
    assert!(closed.starts_with("This dialog is closed."), "{closed}");

    let first = agent.ok("evaluate", json!({ "tabId": tab, "expression": "confirm('From a script?')" })).await;
    assert_eq!(first["dialog"]["message"], "From a script?", "{first}");
    let dismissed = agent.ok("handle_dialog", json!({ "tabId": tab, "dialogId": first["dialog"]["id"], "accept": false })).await;
    assert_eq!(dismissed["answered"], "dismissed", "{dismissed}");

    let first = agent.ok("click", json!({ "tabId": tab, "target": css("#twice") })).await;
    let second = agent.ok("handle_dialog", json!({ "tabId": tab, "dialogId": first["dialog"]["id"], "accept": true })).await;
    assert_eq!((second["answered"].as_str(), second["dialog"]["message"].as_str()), (Some("accepted"), Some("Second?")), "{second}");
    agent.app.end_agent_control("thread", "turn");
    let (success, items) = agent.call_in("later", "handle_dialog", json!({ "tabId": tab, "dialogId": second["dialog"]["id"], "accept": true })).await;
    assert!(!success && items[0]["text"].as_str().unwrap().starts_with("Only a person"), "a dialog of an ended turn is for the person: {items:?}");
    agent.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_alert_of_the_page_does_not_stop_the_agent() {
    let Some(agent) = Agent::start("agent-alert").await else { return };
    let (tab, _) = agent.open("/alert").await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    let page = agent.ok("snapshot", json!({ "tabId": tab })).await;
    assert!(page["text"].as_str().unwrap().contains("Ready"), "{page}");
    let told = agent.ok("run_script", json!({ "tabId": tab, "script": "return await evaluate(() => 2 + 3)" })).await;
    assert_eq!((told["status"].as_str(), told["value"].as_i64()), (Some("completed"), Some(5)), "{told}");
    agent.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fields_are_filled_together_and_say_how_far_they_got() {
    let Some(agent) = Agent::start("agent-fields").await else { return };
    let (tab, page) = agent.open("/form").await;
    let field = |name: &str, text: &str| json!({ "ref": reference(&page, name), "text": text });
    let fields = json!([field("Name", "Ada Lovelace"), field("City", ""), field("Note", "Two\nlines")]);
    let filled = agent.ok("fill_fields", json!({ "tabId": tab, "revision": page["revision"], "fields": fields })).await;
    assert_eq!((filled["status"].as_str(), filled["inputCompleted"].as_bool()), (Some("completed"), Some(true)), "{filled}");
    assert_eq!(filled["confirmed"], json!([0, 1, 2]));
    assert!(filled["snapshot"]["elements"].is_array(), "{filled}");
    let clicked = agent.ok("act", json!({ "tabId": tab, "revision": filled["snapshot"]["revision"], "action": { "type": "click", "ref": reference(&filled["snapshot"], "Go") } })).await;
    assert_eq!(clicked["title"], "Ada Lovelace||Two\nlines".replace('\n', " "), "{clicked}");
    let stale = agent.refused("act", json!({ "tabId": tab, "revision": 1, "action": { "type": "key", "key": "Tab" } })).await;
    assert!(stale.starts_with("Stale browser references."), "{stale}");
    let (success, items) = agent.call("fill_fields", json!({ "tabId": tab, "revision": 1, "fields": [field("Name", "No")] })).await;
    let refused = parsed(&items);
    assert_eq!((success, refused["status"].as_str(), refused["reason"].as_str()), (false, Some("refused"), Some("stale_snapshot")), "{refused}");
    assert_eq!(agent.value(&tab, "document.querySelector('#name').value").await, "Ada Lovelace");
    agent.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_click_answers_with_the_page_that_it_opens() {
    let Some(agent) = Agent::start("agent-links").await else { return };
    let (tab, page) = agent.open("/links").await;
    assert_eq!(page["siteMemories"][0]["id"], "memory", "{page}");
    let next = agent.ok("click", json!({ "tabId": tab, "target": css("#next"), "snapshot": true })).await;
    assert_eq!(next["title"], "Next page", "{next}");
    assert!(next["text"].as_str().unwrap().contains("The next page"), "{next}");
    assert!(next.get("siteMemories").is_none(), "the memories of a site come once in a turn: {next}");
    let back = agent.ok("navigate", json!({ "tabId": tab, "direction": "back" })).await;
    assert_eq!(back["title"], "Links", "{back}");
    let status = agent.ok("click", json!({ "tabId": tab, "target": css("#next") })).await;
    assert_eq!(status["title"], "Next page", "{status}");
    agent.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sent_form_answers_with_the_next_page() {
    let Some(agent) = Agent::start("agent-send").await else { return };
    let (tab, _) = agent.open("/pay").await;
    for round in 0..8 {
        let clicked = agent.ok("click", json!({ "tabId": tab, "target": css("#pay"), "snapshot": true })).await;
        assert_eq!(clicked["title"], "Paid", "round {round}: {clicked}");
        agent.ok("navigate", json!({ "tabId": tab, "url": agent.site.url("/pay") })).await;
        let typed = agent.ok("type", json!({ "tabId": tab, "target": css("#owner"), "text": "Ada", "submit": true })).await;
        assert_eq!(typed["title"], "Paid", "round {round}: {typed}");
        agent.ok("navigate", json!({ "tabId": tab, "url": agent.site.url("/pay") })).await;
    }
    assert_eq!(agent.site.requests("POST /pay "), 16);
    agent.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_agent_hears_the_errors_of_the_page() {
    let Some(agent) = Agent::start("agent-errors").await else { return };
    let (tab, page) = agent.open("/errors").await;
    let page = if page.get("diagnostics").is_some() { page } else { agent.ok("snapshot", json!({ "tabId": tab })).await };
    assert_eq!(page["diagnostics"][0]["message"], "Load failed", "{page}");
    let saved = agent.ok("click", json!({ "tabId": tab, "target": css("#save") })).await;
    assert_eq!((saved["errors"].as_array().map(Vec::len), saved["errors"][0]["message"].as_str()), (Some(1), Some("Save failed")), "{saved}");
    assert_eq!(agent.listed(&tab)["diagnosticErrorCount"], 2);
    agent.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn devices_images_and_recordings() {
    let Some(agent) = Agent::start("agent-devices").await else { return };
    let (tab, _) = agent.open("/drawn").await;
    agent.app.set_visible(inputs::parse_visibility(&json!({ "visible": true, "bounds": { "x": 0, "y": 0, "width": 800, "height": 600 }, "target": "main" })).unwrap()).await;
    agent.app.start_live_view(&tab, "main").await.unwrap();
    let sized = async {
        while agent.value(&tab, "[innerWidth, devicePixelRatio]").await != json!([800, 2]) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(5), sized).await.expect("the page has the size of the panel");
    let (success, items) = agent.call("screenshot", json!({ "tabId": tab })).await;
    assert!(success, "{items:?}");
    assert_eq!(image_size(&items[0]), (800, 600), "the image has the CSS size of the page");
    let (_, items) = agent.call("snapshot", json!({ "tabId": tab })).await;
    assert_eq!((parsed(&items)["image"]["included"].as_bool(), items.len()), (Some(false), 1), "the image is current: {items:?}");
    agent.value(&tab, "c.getContext('2d').fillRect(0, 0, 500, 300)").await;
    let (_, items) = agent.call("snapshot", json!({ "tabId": tab })).await;
    assert_eq!((parsed(&items)["image"]["included"].as_bool(), items.len()), (Some(true), 2), "a drawn page comes with an image");
    assert_eq!(image_size(&items[1]), (800, 600));

    let phone = agent.ok("set_environment", json!({ "tabId": tab, "preset": "mobile", "colorScheme": "dark", "reducedMotion": true })).await;
    assert_eq!(phone["viewport"], json!({ "mode": "custom", "width": 390, "height": 844, "deviceScaleFactor": 3, "preset": "mobile" }), "{phone}");
    let seen = "[innerWidth, innerHeight, devicePixelRatio, matchMedia('(prefers-color-scheme: dark)').matches, matchMedia('(prefers-reduced-motion: reduce)').matches]";
    assert_eq!(agent.value(&tab, seen).await, json!([390, 844, 3, true, true]));
    let (_, items) = agent.call("screenshot", json!({ "tabId": tab })).await;
    assert_eq!(image_size(&items[0]), (390, 844));

    let started = agent.ok("recording_start", json!({ "tabId": tab })).await;
    assert_eq!(started["limits"]["durationMs"], 300_000, "{started}");
    for x in 0..10 {
        agent.value(&tab, &format!("c.getContext('2d').fillRect({x}0, 250, 40, 40)")).await;
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    assert_eq!(agent.listed(&tab)["recording"], true);
    let stopped = agent.ok("recording_stop", json!({ "tabId": tab })).await;
    let path = stopped["artifact"]["path"].as_str().unwrap_or_else(|| panic!("no file: {stopped}"));
    assert!(std::fs::metadata(path).unwrap().len() > 500, "{stopped}");
    let back = agent.ok("set_environment", json!({ "tabId": tab, "preset": "fill" })).await;
    assert_eq!(back["viewport"]["mode"], "fill", "{back}");
    assert_eq!(agent.value(&tab, "innerWidth").await, 800);
    agent.end().await;
}

impl Agent {
    async fn sign_in(&self, tab: &str, targets: Value, extra: Value, vault: bool) -> Result<&'static str, String> {
        let mut args = json!({ "tabId": tab, "method": "password", "targets": targets, "submission": "enter", "digits": 6 });
        for (key, value) in extra.as_object().unwrap() {
            args[key] = value.clone();
        }
        let prepared = self.app.prepare_agent_secret("thread", Some("agent"), &args).await.map_err(|error| error.message)?;
        self.app.submit_agent_secret(&prepared.handle, "correct horse", vault, None).await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sign_in_that_keeps_its_address_stays_signed_in() {
    let Some(agent) = Agent::start("agent-login").await else { return };
    let (tab, _) = agent.open("/login").await;
    assert_eq!(agent.sign_in(&tab, json!([css("#password")]), json!({}), true).await, Ok("submitted"));
    assert_eq!((agent.site.requests("GET /login "), agent.site.requests("POST /login ")), (1, 1), "the page is not loaded again");
    let page = agent.ok("snapshot", json!({ "tabId": tab })).await;
    assert_eq!((page["title"].as_str(), agent.listed(&tab)["canGoBack"].as_bool()), (Some("Inside"), Some(false)), "{page}");
    assert_eq!(agent.value(&tab, "document.title").await, "Inside", "the page of the secret is gone");
    agent.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_typed_password_is_hidden_until_the_next_page() {
    let Some(agent) = Agent::start("agent-secret").await else { return };
    let (tab, _) = agent.open("/login-app").await;
    assert_eq!(agent.sign_in(&tab, json!([css("#password")]), json!({ "submission": "click", "submitTarget": css("#go") }), true).await, Ok("submitted"));
    let page = agent.ok("snapshot", json!({ "tabId": tab })).await;
    assert!(page["text"].as_str().unwrap().contains("Inside"), "the page is not loaded again: {page}");
    let evaluated = agent.refused("evaluate", json!({ "tabId": tab, "expression": "1" })).await;
    assert!(evaluated.starts_with("Page evaluation is unavailable"), "{evaluated}");
    assert!(agent.refused("recording_start", json!({ "tabId": tab })).await.starts_with("Recording is unavailable"));
    assert!(agent.call("screenshot", json!({ "tabId": tab })).await.0, "the field is empty, so an image is fine");

    agent.ok("navigate", json!({ "tabId": tab, "url": agent.site.url("/login-echo") })).await;
    assert_eq!(agent.sign_in(&tab, json!([css("#password")]), json!({}), false).await, Ok("submitted"));
    let page = agent.ok("snapshot", json!({ "tabId": tab })).await;
    assert!(page["text"].as_str().unwrap().contains("You typed") && !page.to_string().contains("correct horse"), "{page}");
    let image = agent.refused("screenshot", json!({ "tabId": tab })).await;
    assert!(image.contains("can show a password"), "{image}");
    assert!(agent.app.capture_preview(&tab).await.is_err());
    agent.ok("navigate", json!({ "tabId": tab, "url": agent.site.url("/form") })).await;
    assert!(agent.call("screenshot", json!({ "tabId": tab })).await.0);
    agent.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_saved_password_never_leaves_in_an_address() {
    let Some(agent) = Agent::start("agent-leak").await else { return };
    let (tab, _) = agent.open("/login-address").await;
    let _ = agent.sign_in(&tab, json!([css("#password")]), json!({}), true).await;
    assert_eq!(agent.site.requests("GET /login-address?"), 0, "{:?}", agent.site.seen.lock().unwrap());
    let page = agent.ok("snapshot", json!({ "tabId": tab })).await;
    assert!(!page.to_string().contains("correct"), "{page}");
    agent.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_saved_password_goes_into_the_hidden_field_of_a_form_in_steps() {
    let Some(agent) = Agent::start("agent-steps").await else { return };
    let (tab, _) = agent.open("/login-steps").await;
    let args = json!({ "tabId": tab, "method": "password", "targets": [css("#user")], "submission": "click", "submitTarget": css("#go"), "digits": 6 });
    let prepared = agent.app.prepare_agent_secret("thread", Some("agent"), &args).await.map_err(|error| error.message).unwrap();
    assert!(prepared.vault_fillable && !prepared.agent_scripted_origin);
    assert_eq!(agent.app.submit_agent_secret(&prepared.handle, "correct horse", true, None).await, Ok("submitted"));
    assert_eq!(agent.site.requests("POST /login user=&password=correct+horse"), 1, "{:?}", agent.site.seen.lock().unwrap());

    agent.ok("navigate", json!({ "tabId": tab, "url": agent.site.url("/login") })).await;
    agent.value(&tab, "1").await;
    let args = json!({ "tabId": tab, "method": "password", "targets": [css("#password")], "submission": "enter", "digits": 6 });
    let prepared = agent.app.prepare_agent_secret("thread", Some("agent"), &args).await.map_err(|error| error.message).unwrap();
    assert!(prepared.agent_scripted_origin, "a script of the agent ran in this page");
    agent.end().await;
}

#[cfg(unix)]
fn kill_the_page(root: &Path) {
    let list = std::process::Command::new("ps").args(["-axo", "pid=,ppid=,command="]).output().unwrap();
    let list = String::from_utf8_lossy(&list.stdout).to_string();
    let rows: Vec<(u32, u32, &str)> = list
        .lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            Some((words.next()?.parse().ok()?, words.next()?.parse().ok()?, line))
        })
        .collect();
    let folder = root.display().to_string();
    let browser = rows.iter().find(|row| row.1 == std::process::id() && row.2.contains(&folder)).expect("the browser of this test").0;
    let pages: Vec<u32> = rows.iter().filter(|row| row.1 == browser && row.2.contains("--type=renderer")).map(|row| row.0).collect();
    assert!(!pages.is_empty(), "no page process");
    for pid in pages {
        std::process::Command::new("kill").args(["-KILL", &pid.to_string()]).status().unwrap();
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_crashed_page_loads_again_when_it_is_used() {
    let Some(agent) = Agent::start("agent-crash").await else { return };
    let (tab, _) = agent.open("/crash").await;
    kill_the_page(&agent.root);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let page = agent.ok("snapshot", json!({ "tabId": tab })).await;
    assert!(page["text"].as_str().unwrap().contains("Alive"), "{page}");
    assert!(page["diagnostics"].to_string().contains("The page crashed and CodeBot loaded it again."), "{page}");
    assert_eq!(agent.site.requests("GET /crash "), 2);

    let root = agent.root.clone();
    let crash = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(700));
        kill_the_page(&root);
    });
    let script = "await evaluate(() => 1); await evaluate(() => new Promise((done) => setTimeout(done, 5000))); return 'late'";
    let (success, items) = agent.call("run_script", json!({ "tabId": tab, "script": script })).await;
    crash.join().unwrap();
    let run = parsed(&items);
    assert_eq!((success, run["status"].as_str()), (false, Some("page_crashed")), "{run}");
    assert!(run["snapshot"]["text"].as_str().unwrap_or_default().contains("Alive"), "{run}");

    agent.app.take_control(&tab, ControlHolder::Local).await.unwrap();
    kill_the_page(&agent.root);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let seen = agent.site.requests("GET /crash ");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(agent.site.requests("GET /crash "), seen, "a page that the person controls is not loaded again by itself");
    agent.app.reload(&tab).await.unwrap();
    agent.app.release_control(&tab).await;
    assert_eq!(agent.value(&tab, "document.title").await, "Crash");
    assert!(agent.shell.events.lock().unwrap().is_empty());
    agent.end().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_saved_card_is_filled_after_the_owner_agreed_and_stays_hidden() {
    let Some(browser) = chrome() else {
        eprintln!("SKIP: no Chrome install found");
        return;
    };
    let root = temp_dir("agent-card");
    let program = root.join("browser");
    std::fs::write(&program, format!("#!/bin/sh\nexec '{}' --ignore-certificate-errors \"$@\"\n", browser.display())).unwrap();
    std::fs::set_permissions(&program, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let mut settings = config(&root);
    settings.env.insert("CODEBOT_CHROME_PATH".into(), program.display().to_string());
    let agent = Agent::start_with(root, settings, Site::start(Some(self_signed())).await).await;

    let (tab, _) = agent.open("/pay").await;
    let targets = json!({ "number": css("#number"), "securityCode": css("#code"), "nameOnCard": css("#owner"), "expMonth": css("#month"), "expYear": css("#year") });
    let unknown = agent.refused("fill_card", json!({ "tabId": tab, "cardId": "other", "targets": targets })).await;
    assert!(unknown.starts_with("No saved card has this id."), "{unknown}");
    let filled = agent.ok("fill_card", json!({ "tabId": tab, "cardId": "card", "targets": targets })).await;
    assert_eq!(filled["filled"], json!(["number", "securityCode", "expMonth", "expYear", "nameOnCard"]), "{filled}");
    assert!(filled.get("unconfirmed").is_none(), "{filled}");
    let page = agent.site.url("");
    assert_eq!(*agent.cards.asked.lock().unwrap(), vec![(page.clone(), vec![page])]);
    let shown = format!("{}{}", filled["snapshot"]["text"], filled["snapshot"]["elements"]);
    assert!(!shown.contains("4242 4242") && !shown.contains("987"), "{filled}");
    assert!(shown.contains("Ada Lovelace"), "{filled}");
    assert!(agent.refused("screenshot", json!({ "tabId": tab })).await.contains("shows a filled card"));
    assert!(agent.refused("evaluate", json!({ "tabId": tab, "expression": "number.value" })).await.starts_with("Page evaluation is unavailable"));
    let paid = agent.ok("click", json!({ "tabId": tab, "target": css("#pay"), "snapshot": true })).await;
    assert_eq!(paid["title"], "Paid", "{paid}");
    assert_eq!(agent.site.requests("POST /pay number=4242+4242+4242+4242&code=987&owner=Ada+Lovelace&month=4&year=31"), 1, "{:?}", agent.site.seen.lock().unwrap());
    assert!(agent.call("screenshot", json!({ "tabId": tab })).await.0);
    let deadline = Instant::now() + Duration::from_secs(5);
    while agent.listed(&tab)["canGoBack"] != json!(false) {
        assert!(Instant::now() < deadline, "{}", agent.listed(&tab));
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let _ = agent.call("navigate", json!({ "tabId": tab, "direction": "back" })).await;
    assert_eq!(agent.ok("snapshot", json!({ "tabId": tab })).await["title"], "Paid");

    agent.ok("navigate", json!({ "tabId": tab, "url": agent.site.url("/pay") })).await;
    agent.value(&tab, "1").await;
    let scripted = agent.refused("fill_card", json!({ "tabId": tab, "cardId": "card", "targets": targets })).await;
    assert!(scripted.starts_with("Card fill is unavailable while a script"), "{scripted}");
    agent.ok("navigate", json!({ "tabId": tab, "direction": "reload" })).await;
    let again = agent.ok("fill_card", json!({ "tabId": tab, "cardId": "card", "targets": { "number": css("#number") } })).await;
    assert_eq!((again["filled"].clone(), agent.cards.asked.lock().unwrap().len()), (json!(["number"]), 1), "{again}");
    agent.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_values_of_secret_fields_stay_hidden_and_other_fields_are_readable() {
    let Some(agent) = Agent::start("agent-secret-fields").await else { return };
    let (tab, _) = agent.open("/pay").await;
    for (field, text) in [("#number", "5555555555554444"), ("#code", "314"), ("#owner", "Grace")] {
        agent.ok("type", json!({ "tabId": tab, "target": css(field), "text": text })).await;
    }
    let page = agent.ok("snapshot", json!({ "tabId": tab })).await;
    let shown = format!("{}{}", page["text"], page["elements"]);
    assert!(!shown.contains("5555 5555") && !shown.contains("55555") && !shown.contains("314"), "{page}");
    assert!(shown.contains("Grace") && shown.contains("•••"), "{page}");
    let read = agent.value(&tab, "[number.value, code.value, owner.value].join('|')").await;
    assert_eq!(read, "•••|•••|Grace");
    assert!(!agent.call("click", json!({ "tabId": tab, "target": css("#code[value^='3']") })).await.0);
    assert!(!agent.call("recording_start", json!({ "tabId": tab })).await.0);
    assert!(agent.call("screenshot", json!({ "tabId": tab })).await.0);
    assert_eq!(agent.value(&tab, "number.style.webkitTextSecurity").await, "");

    agent.ok("navigate", json!({ "tabId": tab, "url": agent.site.url("/login") })).await;
    agent.ok("type", json!({ "tabId": tab, "target": css("#password"), "text": "sun-flower 9" })).await;
    agent.value(&tab, "void (password.type = 'text')").await;
    let page = agent.ok("snapshot", json!({ "tabId": tab })).await;
    assert!(!page.to_string().contains("sun-flower"), "{page}");
    agent.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_script_gets_no_secret_value_and_a_normal_text_stays_readable() {
    let Some(agent) = Agent::start("agent-script-values").await else { return };
    let (tab, _) = agent.open("/pay").await;
    agent.ok("type", json!({ "tabId": tab, "target": css("#code"), "text": "314" })).await;
    assert_eq!(agent.value(&tab, "(() => { const read = code.value; code.value = ''; return read; })()").await, "•••");

    agent.ok("navigate", json!({ "tabId": tab, "url": agent.site.url("/checkout") })).await;
    agent.ok("type", json!({ "tabId": tab, "target": css("#holder"), "text": "Ada" })).await;
    let page = agent.ok("snapshot", json!({ "tabId": tab })).await;
    assert!(page["text"].as_str().unwrap().contains("Ada opened the shop in April"), "{page}");
    agent.value(&tab, "void boxes.forEach((box, index) => { box.value = String(index + 5) })").await;
    assert_eq!(agent.value(&tab, "joined()").await, "•••");
    assert_eq!(agent.value(&tab, "boxes.map((box) => box.value)").await, json!(["•••", "•••", "•••", "•••"]));
    agent.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_page_log_stays_masked_on_the_next_page() {
    let Some(agent) = Agent::start("agent-log-values").await else { return };
    let (tab, _) = agent.open("/pay").await;
    agent.ok("type", json!({ "tabId": tab, "target": css("#code"), "text": "314" })).await;
    agent.value(&tab, "void console.error('Failed for ' + code.value)").await;
    let page = agent.ok("navigate", json!({ "tabId": tab, "url": agent.site.url("/form") })).await;
    let page = format!("{page}{}", agent.ok("snapshot", json!({ "tabId": tab })).await);
    assert!(page.contains("Failed for •••") && !page.contains("Failed for 314"), "{page}");
    agent.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_recording_of_a_page_that_showed_a_secret_value_is_deleted() {
    let Some(agent) = Agent::start("agent-recorded-values").await else { return };
    let (tab, _) = agent.open("/pay").await;
    agent.ok("recording_start", json!({ "tabId": tab })).await;
    agent.ok("type", json!({ "tabId": tab, "target": css("#code"), "text": "314" })).await;
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    let refused = agent.refused("recording_stop", json!({ "tabId": tab })).await;
    assert!(refused.contains("The recording was deleted"), "{refused}");

    agent.ok("navigate", json!({ "tabId": tab, "url": agent.site.url("/login") })).await;
    agent.ok("type", json!({ "tabId": tab, "target": css("#password"), "text": "sun-flower 9" })).await;
    assert!(!agent.call("recording_start", json!({ "tabId": tab })).await.0);
    agent.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_empty_text_clears_a_field() {
    let Some(agent) = Agent::start("agent-clear").await else { return };
    let (tab, _) = agent.open("/form").await;
    agent.ok("type", json!({ "tabId": tab, "target": css("#city"), "text": "", "mode": "replace" })).await;
    assert_eq!(agent.value(&tab, "city.value").await, "");
    agent.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_saved_password_is_not_filled_after_a_later_script() {
    let Some(agent) = Agent::start("agent-later-script").await else { return };
    let (tab, _) = agent.open("/login").await;
    let args = json!({ "tabId": tab, "method": "password", "targets": [css("#password")], "submission": "enter", "digits": 6 });
    let prepared = agent.app.prepare_agent_secret("thread", Some("agent"), &args).await.map_err(|error| error.message).unwrap();
    assert!(!prepared.agent_scripted_origin);
    agent.value(&tab, "1").await;
    assert!(agent.app.submit_agent_secret(&prepared.handle, "correct horse", true, None).await.is_err());
    assert_eq!(agent.value(&tab, "password.value").await, "");
    assert_eq!(agent.site.requests("POST /login"), 0);
    agent.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_card_never_goes_into_a_page_without_https() {
    let Some(agent) = Agent::start("agent-card-http").await else { return };
    let (tab, _) = agent.open("/pay").await;
    let refused = agent.refused("fill_card", json!({ "tabId": tab, "cardId": "card", "targets": { "number": css("#number") } })).await;
    assert_eq!(refused, "Card fill needs an HTTPS page. Use request_takeover.");
    assert!(agent.cards.asked.lock().unwrap().is_empty());
    agent.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_group_chat_uses_its_own_tabs_and_the_tabs_that_a_person_gives_it() {
    let Some(agent) = Agent::start("agent-chats").await else { return };
    let (tab, _) = agent.open("/links").await;
    let list = async |thread: &str| parsed(&agent.call_from(thread, "turn", "list_tabs", json!({})).await.1);
    let own = list("thread").await;
    assert_eq!((own["tabs"][0]["chat"].as_str(), own.get("note")), (Some("this chat"), None), "{own}");
    let side = list("side").await;
    assert_eq!((side["tabs"][0]["chat"].as_str(), side["tabs"][0]["otherChatWorking"].as_bool()), (Some("main chat"), Some(true)), "{side}");
    assert!(side["note"].as_str().unwrap().starts_with("A tab whose chat is not"), "{side}");

    let room = list("room").await;
    assert_eq!((&room["tabs"], room["activeTabId"].is_null(), room["otherChatTabs"].as_u64()), (&json!([]), true, Some(1)), "{room}");
    assert!(room["note"].as_str().unwrap().starts_with("1 more tab of this agent is open in its other chats"), "{room}");
    let (read, items) = agent.call_from("room", "turn", "snapshot", json!({ "tabId": tab })).await;
    assert!(!read && items[0]["text"].as_str().unwrap().starts_with("Unknown browser tab"), "{items:?}");
    assert!(!agent.app.agent_can_use_tab("room", Some("agent"), &tab) && agent.app.agent_can_use_tab("side", Some("agent"), &tab));
    let address = agent.site.url("/links");
    let opened = parsed(&agent.call_from("room", "turn", "open", json!({ "url": address })).await.1);
    assert_ne!(opened["tabId"], json!(tab), "the group chat got the tab of the main chat");
    let main = agent.ok("list_tabs", json!({})).await;
    assert_eq!((main["tabs"].as_array().map(Vec::len), main["otherChatTabs"].as_u64()), (Some(1), Some(1)), "{main}");

    assert_eq!(agent.app.tagged_tab(&tab, "other", Some("room")), None);
    assert_eq!(agent.app.tagged_tab(&tab, "agent", Some("room")), Some(("Links".into(), address)));
    let (read, items) = agent.call_from("room", "turn", "snapshot", json!({ "tabId": tab })).await;
    assert!(read, "{items:?}");
    assert_eq!(list("room").await["tabs"].as_array().map(Vec::len), Some(2));
    agent.app.unshare_agent_thread("room");
    assert!(!agent.call_from("room", "turn", "snapshot", json!({ "tabId": tab })).await.0);
    agent.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_takeover_knows_that_a_sign_in_came_from_another_computer() {
    let Some(agent) = Agent::start("agent-takeover").await else { return };
    let (tab, _) = agent.open("/links").await;
    let cookie = |value: &str| json!({ "name": "session", "value": value, "domain": "127.0.0.1", "path": "/", "secure": false, "httpOnly": true });
    let arrived = || agent.app.agent_takeover_sign_in_arrived(&tab);

    agent.app.begin_agent_takeover(&tab).unwrap();
    assert!(!arrived());
    let set = agent.app.import_sign_in(&tab, &[cookie("one")], None).await.unwrap();
    assert_eq!((set, arrived()), ((1, 0), true));
    agent.app.end_agent_takeover(&tab, true);
    assert!(!arrived());

    agent.app.import_sign_in(&tab, &[cookie("two")], None).await.unwrap();
    assert!(!arrived(), "a sign-in without a takeover counts");
    agent.app.begin_agent_takeover(&tab).unwrap();
    assert!(!arrived(), "a sign-in of before counts for the next takeover");
    agent.app.end_agent_takeover(&tab, false);
    agent.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_agent_hears_where_a_download_is() {
    let Some(agent) = Agent::start("agent-download").await else { return };
    let (tab, _) = agent.open("/files").await;
    let (clicked, mut items) = agent.call("click", json!({ "tabId": tab, "target": css("#save") })).await;
    assert!(clicked, "{items:?}");
    let started = Instant::now();
    let note = loop {
        let note = items.iter().filter_map(|item| item["text"].as_str()).find(|text| text.contains("Download complete"));
        if let Some(note) = note {
            break note.to_string();
        }
        assert!(started.elapsed() < Duration::from_secs(10), "no note: {items:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
        items = agent.call("list_tabs", json!({})).await.1;
    };
    let path = note.split("saved at ").nth(1).and_then(|text| text.split(" (").next()).unwrap_or_default();
    assert!(note.starts_with(&format!("Browser download in tab {tab}: ")) && path.ends_with("report.txt"), "{note}");
    assert!(std::fs::read_to_string(path).unwrap().contains("Numbers of the week"));
    let (_, items) = agent.call("list_tabs", json!({})).await;
    assert_eq!(items.len(), 1, "a note comes once: {items:?}");
    agent.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_page_that_does_not_answer_is_named_and_can_be_left() {
    let Some(agent) = Agent::start("agent-silent").await else { return };
    let (tab, _) = agent.open("/files").await;
    let silent = |text: &str| assert!(text.contains("does not answer because a script on it keeps running"), "{text}");
    let get_stuck = async || {
        agent.ok("navigate", json!({ "tabId": tab, "url": agent.site.url("/loop") })).await;
        let started = Instant::now();
        let clicked = agent.refused("click", json!({ "tabId": tab, "target": css("#loop"), "timeoutMs": 1_000 })).await;
        assert!(started.elapsed() < Duration::from_secs(6), "the click keeps its limit: {:?}", started.elapsed());
        assert!(clicked.starts_with("Browser click timed out after its input reached the page."), "{clicked}");
        silent(&clicked);
    };

    get_stuck().await;
    let started = Instant::now();
    let value = agent.refused("evaluate", json!({ "tabId": tab, "expression": "1 + 1", "timeoutMs": 1_000 })).await;
    let waited = agent.refused("wait_for", json!({ "tabId": tab, "text": "Nothing", "timeoutMs": 1_000 })).await;
    assert!(started.elapsed() < Duration::from_secs(12), "{:?}", started.elapsed());
    assert!(value.starts_with("Browser evaluate timed out.") && waited.starts_with("Browser wait condition timed out."), "{value} {waited}");
    silent(&value);
    silent(&waited);

    let started = Instant::now();
    let page = agent.ok("navigate", json!({ "tabId": tab, "direction": "reload" })).await;
    assert!(started.elapsed() < Duration::from_secs(8), "{:?}", started.elapsed());
    assert_eq!(page["title"], "Loop", "{page}");
    assert!(page["diagnostics"].as_array().is_none_or(|entries| entries.iter().all(|entry| !entry.to_string().contains("crashed"))), "no crash is told: {page}");
    assert_eq!(agent.value(&tab, "document.title").await, "Loop");

    get_stuck().await;
    let back = agent.ok("navigate", json!({ "tabId": tab, "direction": "back" })).await;
    assert_eq!(back["title"], "Files", "the history of the tab stays: {back}");

    get_stuck().await;
    let other = agent.ok("navigate", json!({ "tabId": tab, "url": agent.site.url("/links") })).await;
    assert_eq!(other["title"], "Links", "{other}");

    get_stuck().await;
    let started = Instant::now();
    let (reloaded, waiting) = tokio::join!(
        async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            agent.app.reload(&tab).await
        },
        agent.call("click", json!({ "tabId": tab, "target": css("#loop"), "timeoutMs": 20_000 })),
    );
    assert!(reloaded.is_ok() && started.elapsed() < Duration::from_secs(10), "the person's reload does not wait for the action of the agent: {reloaded:?} {:?}", started.elapsed());
    assert!(!waiting.0, "{waiting:?}");
    assert_eq!(agent.listed(&tab)["title"], "Loop");

    get_stuck().await;
    let (first, second) = tokio::join!(agent.app.reload(&tab), agent.app.reload(&tab));
    assert!(first.is_ok() && second.is_ok(), "{first:?} {second:?}");
    let page = agent.ok("snapshot", json!({ "tabId": tab })).await;
    assert_eq!(page["title"], "Loop", "{page}");
    assert!(!page.to_string().contains("crashed"), "the page after a double reload lives: {page}");
    agent.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_action_that_waited_leaves_the_tab_to_the_person_who_took_it() {
    let Some(agent) = Agent::start("agent-waited").await else { return };
    let (tab, _) = agent.open("/form").await;
    let (first, second, ()) = tokio::join!(
        agent.call("wait_for", json!({ "tabId": tab, "text": "Nothing", "timeoutMs": 2_000 })),
        async {
            tokio::time::sleep(Duration::from_millis(300)).await;
            agent.call("evaluate", json!({ "tabId": tab, "expression": "document.title = 'By the agent'" })).await
        },
        async {
            tokio::time::sleep(Duration::from_millis(800)).await;
            agent.app.take_control(&tab, ControlHolder::Local).await.unwrap();
        },
    );
    agent.app.release_control(&tab).await;
    assert_eq!(agent.value(&tab, "document.title").await, "Form", "{second:?}");
    assert!(!first.0 && !second.0, "{first:?} {second:?}");
    assert!(second.1[0]["text"].as_str().unwrap().starts_with("A person controls the browser tab"), "{second:?}");
    agent.end().await;
}

/// The list of the working agents and the sweep of their old marks read the same two lists. Both must end, also when they
/// run at the same moment.
#[test]
fn the_marks_of_the_agents_and_their_sweep_never_wait_for_each_other() {
    let root = temp_dir("agent-marks");
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let app = runtime.block_on(BrowserApp::start(config(&root), Arc::new(TestShell::default())));
    let (done, ended) = std::sync::mpsc::channel();
    for worker in 0..4 {
        let (app, done, handle) = (app.clone(), done.clone(), runtime.handle().clone());
        std::thread::spawn(move || {
            for _ in 0..20_000 {
                if worker % 2 == 0 {
                    app.control_state();
                } else {
                    handle.block_on(app.apply_agent_tab_limit());
                }
            }
            let _ = done.send(());
        });
    }
    let all_ended = (0..4).all(|_| ended.recv_timeout(Duration::from_secs(60)).is_ok());
    if all_ended {
        runtime.block_on(app.shutdown());
    }
    runtime.shutdown_background();
    let _ = std::fs::remove_dir_all(&root);
    assert!(all_ended, "the list and the sweep wait for each other");
}
