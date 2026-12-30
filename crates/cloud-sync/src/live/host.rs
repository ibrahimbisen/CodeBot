use super::file::Storage;
use super::network::{RequestKind, names_public_host, reaches_public_network, request_kind};
use super::scope::within;
use super::types::{AppPage, DocPage, TryLive};
use super::view::{
    Navigation, NativeView, PageKind, Rect, SchemeAnswer, ViewEvents, ViewSlot, WindowEvent, WindowFacts,
};
use crate::dav::{Failure, Reason};
use crate::effects::EffectSlot;
use crate::js;
use crate::live_keys::{Account, LocalKeys};
use async_trait::async_trait;
use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;
use tokio::sync::Notify;

pub const LIVE_PAGE_SCHEME: &str = "codebot-live";
pub const MESSAGE_LIMIT: usize = 48_000_000;
pub const LINK_LIMIT: usize = 2048;
const MESSAGE_TYPES: [&str; 7] = ["storage", "local", "idle", "ready", "save", "error", "too-large"];
const APP_SCRIPT_TIMEOUT: Duration = Duration::from_secs(8);
const DOC_SCRIPT_TIMEOUT: Duration = Duration::from_secs(12);
const HIDDEN_TIMEOUT: Duration = Duration::from_secs(2);
const READY_TIMEOUT: Duration = Duration::from_secs(15);
const GESTURE_MS: i64 = 1_000;
const DOWNLOAD_GESTURE_MS: i64 = 5_000;
pub const MAX_DOWNLOAD_BYTES: u64 = 500_000_000;
const MAX_UI_STATE_CHARS: usize = 2_000_000;
const GESTURE_INPUTS: [&str; 5] = ["mouseDown", "mouseUp", "keyDown", "rawKeyDown", "gestureTap"];
const APP_POLICY: &str = "webrtc 'block'";
const DOC_POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src * data: blob:; connect-src 'none'; object-src 'none'; frame-src 'none'; base-uri 'none'; form-action 'none'";
const DOC_PAGE: DocFile = DocFile { name: "live-editor.html", content_type: "text/html; charset=utf-8" };

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DocFile {
    pub name: &'static str,
    pub content_type: &'static str,
}

fn doc_file(path: &str) -> Option<DocFile> {
    match path {
        "/live-editor.js" => Some(DocFile { name: "live-editor.js", content_type: "text/javascript; charset=utf-8" }),
        "/live-editor.css" => Some(DocFile { name: "live-editor.css", content_type: "text/css; charset=utf-8" }),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bounds {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowLoss {
    Hidden,
    Gone,
}

pub fn is_array_index(key: &str) -> bool {
    !key.is_empty()
        && key.bytes().all(|byte| byte.is_ascii_digit())
        && (key == "0" || !key.starts_with('0'))
        && key.parse::<u64>().is_ok_and(|value| value < 4_294_967_295)
}

pub fn js_entries(map: &serde_json::Map<String, Value>) -> Vec<(&String, &Value)> {
    let mut indices: Vec<(&String, &Value)> = map.iter().filter(|(key, _)| is_array_index(key)).collect();
    indices.sort_by_key(|(key, _)| key.parse::<u64>().unwrap_or(0));
    indices.extend(map.iter().filter(|(key, _)| !is_array_index(key)));
    indices
}

pub fn storage_json(storage: &Storage) -> String {
    let mut indices: Vec<(&String, &String)> = storage.iter().filter(|(key, _)| is_array_index(key)).collect();
    indices.sort_by_key(|(key, _)| key.parse::<u64>().unwrap_or(0));
    indices.extend(storage.iter().filter(|(key, _)| !is_array_index(key)));
    let mut out = serde_json::Map::new();
    for (key, value) in indices {
        out.insert(key.clone(), Value::String(value.clone()));
    }
    Value::Object(out).to_string()
}

pub fn parse_storage(json: &Value) -> Option<Storage> {
    let text = json.as_str()?;
    if js::length(text) > MESSAGE_LIMIT {
        return None;
    }
    let Value::Object(map) = serde_json::from_str::<Value>(text).ok()? else { return None };
    let mut storage = Storage::new();
    for (key, item) in js_entries(&map) {
        storage.insert(key.clone(), item.as_str()?.to_owned());
    }
    Some(storage)
}

fn script_value(text: &str) -> String {
    format!("JSON.parse({})", Value::String(text.to_owned()))
}

fn valid_ui_state(value: &Value) -> Option<String> {
    let text = value.as_str()?;
    if js::length(text) >= MAX_UI_STATE_CHARS {
        return None;
    }
    matches!(serde_json::from_str::<Value>(text), Ok(Value::Object(_))).then(|| text.to_owned())
}

pub struct Message {
    pub kind: &'static str,
    pub text: String,
}

pub fn parse_message(value: &Value) -> Option<Message> {
    let object = value.as_object()?;
    let kind = object.get("type")?;
    let text = object.get("text")?;
    let kind = MESSAGE_TYPES.iter().find(|known| kind.as_str() == Some(**known))?;
    let text = text.as_str().filter(|text| js::length(text) <= MESSAGE_LIMIT)?;
    Some(Message { kind, text: text.to_owned() })
}

pub(crate) fn random_hex(bytes: usize) -> String {
    let mut out = String::new();
    while out.len() < bytes * 2 {
        out.push_str(&uuid::Uuid::new_v4().simple().to_string());
    }
    out.truncate(bytes * 2);
    out
}

pub fn placed_bounds(window: &WindowFacts, bounds: Option<Bounds>) -> Option<Rect> {
    let bounds = bounds?;
    let round = |value: f64| (value + 0.5).floor() as i64;
    let x = round(bounds.x * window.zoom).max(0);
    let y = round(bounds.y * window.zoom).max(0);
    let right = (window.content_width as i64).min(round((bounds.x + bounds.width) * window.zoom));
    let bottom = (window.content_height as i64).min(round((bounds.y + bounds.height) * window.zoom));
    (right > x && bottom > y).then_some(Rect { x, y, width: right - x, height: bottom - y })
}

struct PageLoad {
    number: u64,
    html: Option<String>,
    seed: Value,
    served: bool,
    seeded: bool,
}

pub trait PageContent: Send + Sync {
    fn message(&self, message: Message);
    fn reload_requested(&self);
    fn crashed(&self);
    fn file(&self, path: &str) -> Option<DocFile>;
    fn policy(&self) -> &'static str;
}

struct ViewState {
    load: Option<PageLoad>,
    link: Option<(String, i64)>,
    gesture_at: i64,
    gesture_used: bool,
    downloading: bool,
    closed: bool,
}

pub struct LivePageView {
    origin: String,
    editor: PathBuf,
    effects: EffectSlot,
    downloads: Option<PathBuf>,
    runtime: Option<tokio::runtime::Handle>,
    content: Arc<dyn PageContent>,
    native: Mutex<Option<Arc<dyn NativeView>>>,
    state: Mutex<ViewState>,
}

fn parsed(address: &str) -> Option<url::Url> {
    url::Url::parse(address).ok()
}

impl LivePageView {
    fn lock(&self) -> MutexGuard<'_, ViewState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn native(&self) -> Option<Arc<dyn NativeView>> {
        self.native.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    pub fn closed(&self) -> bool {
        self.lock().closed
    }

    pub fn load(&self, html: Option<String>, seed: Value) {
        let url = {
            let mut state = self.lock();
            if state.closed {
                return;
            }
            let number = state.load.as_ref().map_or(0, |load| load.number) + 1;
            state.load = Some(PageLoad { number, html, seed, served: false, seeded: false });
            format!("{}/{number}", self.origin)
        };
        if let Some(native) = self.native() {
            native.navigate(&url);
        }
    }

    pub async fn run(&self, code: &str, limit: Duration) -> Value {
        let number = {
            let state = self.lock();
            if state.closed {
                return Value::Null;
            }
            state.load.as_ref().map(|load| load.number)
        };
        let Some(native) = self.native() else { return Value::Null };
        if !self.shows_load(&native) {
            return Value::Null;
        }
        match within(limit, native.run(code)).await {
            Some(Ok(result)) if self.lock().load.as_ref().map(|load| load.number) == number => result,
            _ => Value::Null,
        }
    }

    async fn hidden(&self) -> bool {
        self.run("document.visibilityState === \"hidden\"", HIDDEN_TIMEOUT).await == Value::Bool(true)
    }

    pub fn close(&self) {
        {
            let mut state = self.lock();
            if state.closed {
                return;
            }
            state.closed = true;
            state.load = None;
        }
        if let Some(native) = self.native() {
            native.close();
        }
    }

    fn shows_load(&self, native: &Arc<dyn NativeView>) -> bool {
        let frame = native.frame_url();
        let state = self.lock();
        state.load.as_ref().is_some_and(|load| load.seeded) && self.is_current_address(&state, &frame)
    }

    fn is_current_address(&self, state: &ViewState, address: &str) -> bool {
        if state.load.is_none() {
            return false;
        }
        let Some(url) = parsed(address) else { return false };
        url.scheme() == LIVE_PAGE_SCHEME && format!("{LIVE_PAGE_SCHEME}://{}", url.host_str().unwrap_or("")) == self.origin
    }

    fn is_load_address(&self, state: &ViewState, address: &str) -> bool {
        let Some(load) = &state.load else { return false };
        self.is_current_address(state, address) && parsed(address).is_some_and(|url| url.path() == format!("/{}", load.number))
    }

    fn answer(&self, body: Vec<u8>, content_type: &str) -> SchemeAnswer {
        let headers = [
            ("Content-Type", content_type),
            ("Cache-Control", "no-store"),
            ("Content-Security-Policy", self.content.policy()),
            ("Referrer-Policy", "no-referrer"),
            ("X-Content-Type-Options", "nosniff"),
            ("X-Frame-Options", "DENY"),
        ];
        SchemeAnswer {
            status: 200,
            headers: headers.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())).collect(),
            body,
        }
    }

    fn take_gesture(&self, state: &mut ViewState) -> bool {
        if state.gesture_used || js::now_ms() - state.gesture_at > GESTURE_MS {
            return false;
        }
        state.gesture_used = true;
        true
    }

    fn open_external(&self, address: &str) {
        if js::length(address) > LINK_LIMIT {
            return;
        }
        let Some(url) = parsed(address) else { return };
        if !matches!(url.scheme(), "http" | "https" | "mailto") {
            return;
        }
        let effects = self.effects.get();
        let href = url.to_string();
        if let Some(runtime) = &self.runtime {
            runtime.spawn(async move {
                if effects.open_link(&href).await.is_err() {
                    tracing::warn!("A live page link did not open.");
                }
            });
        }
    }

    fn leave(&self, address: &str) {
        let current = self.native().map(|native| native.frame_url()).unwrap_or_default();
        let current = current.split('#').next().unwrap_or("").to_owned();
        if address.split('#').next() == Some(current.as_str()) {
            self.content.reload_requested();
            return;
        }
        let open = {
            let mut state = self.lock();
            let link = state.link.take();
            match link {
                Some((url, at)) if url == address && js::now_ms() - at <= GESTURE_MS => self.take_gesture(&mut state),
                _ => false,
            }
        };
        if open {
            self.open_external(address);
        }
    }

    fn is_page(&self, state: &ViewState, frame_url: &str) -> bool {
        !state.closed && self.is_current_address(state, frame_url)
    }
}

pub struct ViewHandler(Weak<LivePageView>);

fn sanitized_download_name(file_name: &str) -> String {
    let base = file_name.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    let replaced: String = base
        .chars()
        .flat_map(|character| {
            let keep = character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | ' ' | '-');
            let units = if keep { 1 } else { character.len_utf16() };
            std::iter::repeat_n(if keep { character } else { '_' }, units)
        })
        .collect();
    replaced.trim_start_matches('.').to_owned()
}

impl ViewEvents for ViewHandler {
    fn respond(&self, method: &str, url: &str) -> BoxFuture<'static, Option<SchemeAnswer>> {
        let view = self.0.upgrade();
        let method = method.to_owned();
        let url = url.to_owned();
        async move {
            let not_found = SchemeAnswer {
                status: 404,
                headers: vec![("Content-Type".into(), "text/plain;charset=UTF-8".into())],
                body: b"Not found".to_vec(),
            };
            let Some(view) = view else { return Some(not_found) };
            enum Next {
                Answer(SchemeAnswer),
                Reload,
                File(DocFile),
            }
            let next = {
                let mut state = view.lock();
                if state.closed || state.load.is_none() || method != "GET" || !view.is_current_address(&state, &url) {
                    Next::Answer(not_found)
                } else if view.is_load_address(&state, &url) {
                    let load = state.load.as_mut().expect("a load");
                    if load.served {
                        Next::Reload
                    } else {
                        load.served = true;
                        match load.html.clone() {
                            Some(html) => Next::Answer(view.answer(html.into_bytes(), DOC_PAGE.content_type)),
                            None => Next::File(DOC_PAGE),
                        }
                    }
                } else {
                    let path = parsed(&url).map(|url| url.path().to_owned()).unwrap_or_default();
                    match view.content.file(&path) {
                        Some(file) => Next::File(file),
                        None => Next::Answer(SchemeAnswer { status: 204, headers: Vec::new(), body: Vec::new() }),
                    }
                }
            };
            match next {
                Next::Answer(answer) => Some(answer),
                Next::Reload => {
                    view.content.reload_requested();
                    Some(SchemeAnswer { status: 204, headers: Vec::new(), body: Vec::new() })
                }
                Next::File(file) => {
                    let bytes = tokio::fs::read(view.editor.join(file.name)).await.ok()?;
                    Some(view.answer(bytes, file.content_type))
                }
            }
        }
        .boxed()
    }

    fn allows_request(&self, url: &str, main_frame: bool) -> BoxFuture<'static, bool> {
        let view = self.0.upgrade();
        let url = url.to_owned();
        async move {
            let Some(view) = view else { return false };
            {
                let state = view.lock();
                if state.closed {
                    return false;
                }
                if main_frame {
                    return view.is_current_address(&state, &url);
                }
                if view.is_current_address(&state, &url) {
                    let path = parsed(&url).map(|url| url.path().to_owned()).unwrap_or_default();
                    return view.content.file(&path).is_some();
                }
            }
            match request_kind(&url) {
                RequestKind::Network => reaches_public_network(&url).await,
                kind => kind == RequestKind::Inline,
            }
        }
        .boxed()
    }

    fn seed(&self, frame_url: &str) -> Value {
        let Some(view) = self.0.upgrade() else { return Value::Null };
        let mut state = view.lock();
        let ready = state.load.as_ref().is_some_and(|load| !load.seeded && load.served)
            && view.is_page(&state, frame_url)
            && view.is_load_address(&state, frame_url);
        if !ready {
            return Value::Null;
        }
        let load = state.load.as_mut().expect("a load");
        load.seeded = true;
        load.seed.clone()
    }

    fn link(&self, frame_url: &str, address: &Value) {
        let Some(view) = self.0.upgrade() else { return };
        let mut state = view.lock();
        let Some(address) = address.as_str() else { return };
        if !view.is_page(&state, frame_url) || js::length(address) > LINK_LIMIT {
            return;
        }
        state.link = Some((address.to_owned(), js::now_ms()));
    }

    fn message(&self, frame_url: &str, value: &Value) {
        let Some(view) = self.0.upgrade() else { return };
        {
            let state = view.lock();
            if !view.is_page(&state, frame_url) || !state.load.as_ref().is_some_and(|load| load.seeded) {
                return;
            }
        }
        if let Some(message) = parse_message(value) {
            view.content.message(message);
        }
    }

    fn input(&self, kind: &str) {
        let Some(view) = self.0.upgrade() else { return };
        if !GESTURE_INPUTS.contains(&kind) {
            return;
        }
        let mut state = view.lock();
        state.gesture_at = js::now_ms();
        state.gesture_used = false;
    }

    fn will_navigate(&self, url: &str, main_frame: bool, same_document: bool) -> Navigation {
        let Some(view) = self.0.upgrade() else { return Navigation::Deny };
        if same_document {
            return Navigation::Allow;
        }
        if !main_frame {
            let allowed = parsed(url).is_some_and(|parsed| match parsed.scheme() {
                "http" | "https" => names_public_host(url),
                scheme => matches!(scheme, "about" | "data" | "blob"),
            });
            return if allowed { Navigation::Allow } else { Navigation::Deny };
        }
        if view.is_load_address(&view.lock(), url) {
            return Navigation::Allow;
        }
        view.leave(url);
        Navigation::Deny
    }

    fn new_window(&self, url: &str) {
        let Some(view) = self.0.upgrade() else { return };
        let open = view.take_gesture(&mut view.lock());
        if open {
            view.open_external(url);
        }
    }

    fn gone(&self, clean_exit: bool) {
        let Some(view) = self.0.upgrade() else { return };
        if view.lock().closed || clean_exit {
            return;
        }
        tracing::warn!("A live page stopped.");
        view.content.crashed();
    }

    fn download(&self, url: &str, file_name: &str, total_bytes: u64) -> Option<PathBuf> {
        let view = self.0.upgrade()?;
        let mut state = view.lock();
        let recent = js::now_ms() - state.gesture_at <= DOWNLOAD_GESTURE_MS;
        if state.closed || state.downloading || !recent || total_bytes > MAX_DOWNLOAD_BYTES {
            return None;
        }
        if request_kind(url) == RequestKind::Other {
            return None;
        }
        let name = sanitized_download_name(file_name);
        state.downloading = true;
        let folder = view.downloads.clone().unwrap_or_else(std::env::temp_dir);
        Some(folder.join(if name.is_empty() { "download".to_owned() } else { name }))
    }

    fn download_done(&self) {
        if let Some(view) = self.0.upgrade() {
            view.lock().downloading = false;
        }
    }
}

struct AppView {
    view: Arc<LivePageView>,
    keys: Arc<LocalKeys>,
    account: Account,
    path: String,
}

const DUMP: &str =
    "(() => { const d = window.__cloudsyncDump ? window.__cloudsyncDump() : null; return d === null ? null : JSON.stringify(d); })()";

#[async_trait]
impl AppPage for AppView {
    fn load(&self, html: &str, storage: &Storage, restore: Option<&str>) {
        let local = self.keys.read(&self.account, &self.path);
        self.view.load(
            Some(html.to_owned()),
            json!({ "kind": "app", "storage": storage_json(storage), "local": storage_json(&local), "restore": restore }),
        );
    }

    async fn dump(&self) -> Option<Storage> {
        parse_storage(&self.view.run(DUMP, APP_SCRIPT_TIMEOUT).await)
    }

    async fn editing(&self) -> bool {
        self.view.run("!!(window.__cloudsyncEditing && window.__cloudsyncEditing())", APP_SCRIPT_TIMEOUT).await
            == Value::Bool(true)
    }

    async fn try_live(&self, next: &Storage, previous: &Storage) -> TryLive {
        let code = format!(
            "window.__cloudsyncTryLive ? window.__cloudsyncTryLive({}, {}) : \"reload\"",
            script_value(&storage_json(next)),
            script_value(&storage_json(previous))
        );
        match self.view.run(&code, APP_SCRIPT_TIMEOUT).await.as_str() {
            Some("live") => TryLive::Live,
            Some("changed") => TryLive::Changed,
            _ => TryLive::Reload,
        }
    }

    async fn ui_state(&self) -> Option<String> {
        let value = self
            .view
            .run("window.__cloudsyncUIState ? JSON.stringify(window.__cloudsyncUIState()) : null", APP_SCRIPT_TIMEOUT)
            .await;
        valid_ui_state(&value)
    }

    async fn hidden(&self) -> bool {
        self.view.hidden().await
    }
}

struct DocView {
    view: Arc<LivePageView>,
    ready: Arc<Ready>,
    opened: Mutex<bool>,
}

#[derive(Default)]
pub struct Ready {
    done: Mutex<bool>,
    notify: Notify,
}

impl Ready {
    fn set(&self) {
        *self.done.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.notify.notify_waiters();
    }

    async fn wait(&self) {
        loop {
            let notified = self.notify.notified();
            if *self.done.lock().unwrap_or_else(PoisonError::into_inner) {
                return;
            }
            notified.await;
        }
    }
}

fn doc_failure(message: &str) -> Failure {
    Failure { reason: Reason::Unexpected, message: message.to_owned() }
}

impl DocView {
    async fn script(&self, code: &str) -> Value {
        self.view.run(&format!("(() => {{ try {{ {code} }} catch {{ return null; }} }})()"), DOC_SCRIPT_TIMEOUT).await
    }

    async fn checked(&self, code: &str) -> Value {
        self.script(&format!(
            "const bridge = webkit.messageHandlers.live; const send = bridge.postMessage; let ok = true; bridge.postMessage = (message) => {{ if (message && message.type === \"error\") ok = false; send(message); }}; try {{ {code} }} finally {{ bridge.postMessage = send; }} return ok;"
        ))
        .await
    }
}

fn quoted(value: impl serde::Serialize) -> String {
    serde_json::to_string(&value).unwrap_or_default()
}

#[async_trait]
impl DocPage for DocView {
    async fn load(&self, text: &str, editable: bool, title: &str) -> Result<(), Failure> {
        let first = {
            let mut opened = self.opened.lock().unwrap_or_else(PoisonError::into_inner);
            let first = !*opened;
            *opened = true;
            first
        };
        if first {
            self.view.load(None, json!({ "kind": "doc" }));
        }
        if within(READY_TIMEOUT, self.ready.wait()).await.is_none() {
            return Err(doc_failure("The document editor did not start."));
        }
        let result = self
            .checked(&format!("live.load({}, {}, {}); live.serialize();", quoted(text), quoted(editable), quoted(title)))
            .await;
        if result == Value::Bool(true) { Ok(()) } else { Err(doc_failure("The document editor did not load the document.")) }
    }

    async fn remote(&self, text: &str) -> Result<(), Failure> {
        let result = self.checked(&format!("live.remote({});", quoted(text))).await;
        if result == Value::Bool(true) { Ok(()) } else { Err(doc_failure("The document editor did not merge the change.")) }
    }

    async fn serialize(&self) -> Result<Option<String>, Failure> {
        let text = self.script("return live.serialize();").await;
        Ok(text.as_str().filter(|text| js::length(text) <= MESSAGE_LIMIT).map(str::to_owned))
    }

    async fn hidden(&self) -> bool {
        self.view.hidden().await
    }
}

pub trait AppEvents: Send + Sync {
    fn storage_changed(&self, storage: Storage);
    fn idle(&self);
    fn reload_requested(&self);
    fn crashed(&self);
    fn too_large(&self);
}

pub trait DocEvents: Send + Sync {
    fn saved(&self, text: String);
    fn crashed(&self);
    fn too_large(&self);
}

struct AppContent {
    events: Arc<dyn AppEvents>,
    keys: Arc<LocalKeys>,
    account: Account,
    path: String,
}

impl PageContent for AppContent {
    fn message(&self, message: Message) {
        match message.kind {
            "storage" => match parse_storage(&Value::String(message.text)) {
                Some(storage) => self.events.storage_changed(storage),
                None => self.events.too_large(),
            },
            "idle" => self.events.idle(),
            "too-large" => self.events.too_large(),
            "local" => {
                if let Some(values) = parse_storage(&Value::String(message.text)) {
                    self.keys.save(&self.account, &self.path, values);
                }
            }
            _ => {}
        }
    }

    fn reload_requested(&self) {
        self.events.reload_requested();
    }

    fn crashed(&self) {
        self.events.crashed();
    }

    fn file(&self, _path: &str) -> Option<DocFile> {
        None
    }

    fn policy(&self) -> &'static str {
        APP_POLICY
    }
}

struct DocContent {
    events: Arc<dyn DocEvents>,
    ready: Arc<Ready>,
}

impl PageContent for DocContent {
    fn message(&self, message: Message) {
        match message.kind {
            "ready" => self.ready.set(),
            "save" => self.events.saved(message.text),
            "too-large" => self.events.too_large(),
            "error" => tracing::warn!(length = js::length(&message.text), "The document editor reported an error."),
            _ => {}
        }
    }

    fn reload_requested(&self) {}

    fn crashed(&self) {
        self.events.crashed();
    }

    fn file(&self, path: &str) -> Option<DocFile> {
        doc_file(path)
    }

    fn policy(&self) -> &'static str {
        DOC_POLICY
    }
}

pub type CloseView = Arc<dyn Fn() + Send + Sync>;

pub struct Handle<P: ?Sized> {
    pub page: Arc<P>,
    pub close: CloseView,
}

pub trait PageHost: Send + Sync {
    fn open_app(&self, account: Account, path: &str, events: Arc<dyn AppEvents>) -> Option<Handle<dyn AppPage>>;
    fn open_doc(&self, events: Arc<dyn DocEvents>) -> Option<Handle<dyn DocPage>>;
    fn place(&self, bounds: Option<Bounds>);
    fn dispose(&self);
    fn on_window_unavailable(&self, listener: LossListener);
}

pub type LossListener = Arc<dyn Fn(WindowLoss) + Send + Sync>;

struct HostState {
    current: Option<Arc<LivePageView>>,
    bounds: Option<Bounds>,
    disposed: bool,
    attached: bool,
    listener: Option<LossListener>,
    watching: bool,
}

pub struct LivePageHost {
    me: Weak<LivePageHost>,
    views: ViewSlot,
    editor: PathBuf,
    keys: Arc<LocalKeys>,
    effects: EffectSlot,
    state: Mutex<HostState>,
}

impl LivePageHost {
    pub fn new(views: ViewSlot, editor: PathBuf, keys: Arc<LocalKeys>, effects: EffectSlot) -> Arc<Self> {
        Arc::new_cyclic(|me| Self {
            me: me.clone(),
            views,
            editor,
            keys,
            effects,
            state: Mutex::new(HostState {
                current: None,
                bounds: None,
                disposed: false,
                attached: false,
                listener: None,
                watching: false,
            }),
        })
    }

    fn lock(&self) -> MutexGuard<'_, HostState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn set_bounds(&self, bounds: Option<Bounds>) {
        self.lock().bounds = bounds;
        self.sync();
    }

    fn open<P: ?Sized>(
        &self,
        kind: PageKind,
        content: Arc<dyn PageContent>,
        page: impl FnOnce(Arc<LivePageView>) -> Arc<P>,
    ) -> Option<Handle<P>> {
        let views = self.views.get();
        if self.lock().disposed || views.main_window().is_none() {
            return None;
        }
        let current = self.lock().current.clone();
        if let Some(current) = current {
            self.drop_view(&current);
        }
        self.follow();
        let view = Arc::new(LivePageView {
            origin: format!("{LIVE_PAGE_SCHEME}://{}", random_hex(24)),
            editor: self.editor.clone(),
            effects: self.effects.clone(),
            downloads: views.downloads_folder(),
            runtime: tokio::runtime::Handle::try_current().ok(),
            content,
            native: Mutex::new(None),
            state: Mutex::new(ViewState {
                load: None,
                link: None,
                gesture_at: 0,
                gesture_used: true,
                downloading: false,
                closed: false,
            }),
        });
        let handler: Arc<dyn ViewEvents> = Arc::new(ViewHandler(Arc::downgrade(&view)));
        let native = views.create_view(&view.origin, kind, handler)?;
        *view.native.lock().unwrap_or_else(PoisonError::into_inner) = Some(native);
        {
            let mut state = self.lock();
            state.current = Some(Arc::clone(&view));
            state.attached = true;
        }
        self.sync();
        let host = self.me.clone();
        let dropped = Arc::downgrade(&view);
        let close: CloseView = Arc::new(move || {
            if let (Some(host), Some(view)) = (host.upgrade(), dropped.upgrade()) {
                host.drop_view(&view);
            }
        });
        Some(Handle { page: page(Arc::clone(&view)), close })
    }

    fn drop_view(&self, view: &Arc<LivePageView>) {
        if view.closed() {
            return;
        }
        let attached = {
            let mut state = self.lock();
            let attached = state.attached;
            if state.current.as_ref().is_some_and(|current| Arc::ptr_eq(current, view)) {
                state.current = None;
                state.attached = false;
            }
            attached
        };
        let views = self.views.get();
        if attached
            && views.main_window().is_some()
            && let Some(native) = view.native()
            && native.is_focused()
        {
            views.focus_main();
        }
        view.close();
    }

    fn follow(&self) {
        {
            let mut state = self.lock();
            if state.watching {
                return;
            }
            state.watching = true;
        }
        let host = self.me.clone();
        self.views.watch(Arc::new(move |event| {
            if let Some(host) = host.upgrade() {
                host.window_event(event);
            }
        }));
    }

    fn window_event(&self, event: WindowEvent) {
        let (attached, listener) = {
            let state = self.lock();
            (state.attached, state.listener.clone())
        };
        match event {
            WindowEvent::Navigated | WindowEvent::RendererGone | WindowEvent::Closed => {
                if !attached {
                    return;
                }
                self.set_bounds(None);
                if let Some(listener) = listener {
                    listener(WindowLoss::Gone);
                }
            }
            WindowEvent::Closing => {
                if attached && let Some(listener) = listener {
                    listener(WindowLoss::Hidden);
                }
            }
            WindowEvent::Hidden => {
                self.sync();
                if attached && let Some(listener) = listener {
                    listener(WindowLoss::Hidden);
                }
            }
            WindowEvent::Shown | WindowEvent::Resized => self.sync(),
        }
    }

    fn sync(&self) {
        let (current, attached, bounds) = {
            let state = self.lock();
            (state.current.clone(), state.attached, state.bounds)
        };
        let Some(view) = current else { return };
        let Some(native) = view.native() else { return };
        if view.closed() {
            return;
        }
        let views = self.views.get();
        let window = if attached { views.main_window() } else { None };
        let placed = window.filter(|window| window.visible).and_then(|window| placed_bounds(&window, bounds));
        match placed {
            None => {
                if window.is_some() && native.is_focused() {
                    views.focus_main();
                }
                native.set_bounds(None);
            }
            Some(rect) => native.set_bounds(Some(rect)),
        }
    }
}

impl PageHost for LivePageHost {
    fn open_app(&self, account: Account, path: &str, events: Arc<dyn AppEvents>) -> Option<Handle<dyn AppPage>> {
        let content = Arc::new(AppContent {
            events,
            keys: Arc::clone(&self.keys),
            account: account.clone(),
            path: path.to_owned(),
        });
        let keys = Arc::clone(&self.keys);
        let path = path.to_owned();
        self.open(PageKind::App, content, move |view| {
            Arc::new(AppView { view, keys, account, path }) as Arc<dyn AppPage>
        })
    }

    fn open_doc(&self, events: Arc<dyn DocEvents>) -> Option<Handle<dyn DocPage>> {
        let ready = Arc::new(Ready::default());
        let content = Arc::new(DocContent { events, ready: Arc::clone(&ready) });
        self.open(PageKind::Doc, content, move |view| {
            Arc::new(DocView { view, ready, opened: Mutex::new(false) }) as Arc<dyn DocPage>
        })
    }

    fn on_window_unavailable(&self, listener: LossListener) {
        self.lock().listener = Some(listener);
    }

    fn place(&self, bounds: Option<Bounds>) {
        self.set_bounds(bounds);
    }

    fn dispose(&self) {
        let current = {
            let mut state = self.lock();
            state.disposed = true;
            state.bounds = None;
            state.current.clone()
        };
        if let Some(view) = current {
            self.drop_view(&view);
        }
    }

}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_are_scaled_rounded_and_clipped() {
        let window = WindowFacts { zoom: 1.5, content_width: 800.0, content_height: 600.0, visible: true };
        let placed = placed_bounds(&window, Some(Bounds { x: 10.0, y: -4.0, width: 1000.0, height: 100.0 }));
        assert_eq!(placed, Some(Rect { x: 15, y: 0, width: 785, height: 144 }));
        assert_eq!(placed_bounds(&window, Some(Bounds { x: 900.0, y: 0.0, width: 10.0, height: 10.0 })), None);
        assert_eq!(placed_bounds(&window, None), None);
    }

    #[test]
    fn storage_json_puts_index_keys_first_as_javascript_objects_do() {
        let storage: Storage = [("b", "1"), ("10", "x"), ("a", "2"), ("2", "y"), ("01", "z")]
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect();
        assert_eq!(storage_json(&storage), r#"{"2":"y","10":"x","b":"1","a":"2","01":"z"}"#);
        let parsed = parse_storage(&Value::String(r#"{"b":"1","3":"x","a":"2"}"#.into())).unwrap();
        assert_eq!(parsed.keys().cloned().collect::<Vec<_>>(), ["3", "b", "a"]);
        assert!(parse_storage(&Value::String(r#"{"a":1}"#.into())).is_none());
        assert!(parse_storage(&Value::String("[]".into())).is_none());
    }

    #[test]
    fn download_names_are_cleaned() {
        assert_eq!(sanitized_download_name("../..report (1).pdf"), "..report _1_.pdf".trim_start_matches('.'));
        assert_eq!(sanitized_download_name("ä.txt"), "_.txt");
        assert_eq!(sanitized_download_name("...."), "");
    }

    #[test]
    fn messages_are_checked() {
        assert!(parse_message(&json!({ "type": "storage", "text": "{}" })).is_some());
        assert!(parse_message(&json!({ "type": "other", "text": "" })).is_none());
        assert!(parse_message(&json!({ "type": "idle" })).is_none());
    }

    struct Links(tokio::sync::mpsc::UnboundedSender<String>);

    #[async_trait]
    impl crate::effects::Effects for Links {
        async fn open_link(&self, url: &str) -> Result<(), String> {
            self.0.send(url.to_owned()).map_err(|error| error.to_string())
        }
    }

    #[derive(Default)]
    struct FakeNative(Mutex<String>);

    #[async_trait]
    impl NativeView for FakeNative {
        fn navigate(&self, url: &str) {
            *self.0.lock().unwrap() = url.to_owned();
        }

        async fn run(&self, _code: &str) -> Result<Value, String> {
            Ok(Value::Null)
        }

        fn frame_url(&self) -> String {
            self.0.lock().unwrap().clone()
        }

        fn set_bounds(&self, _bounds: Option<Rect>) {}

        fn is_visible(&self) -> bool {
            true
        }

        fn is_focused(&self) -> bool {
            false
        }

        fn close(&self) {}
    }

    type ShownPage = (Arc<FakeNative>, Arc<dyn ViewEvents>);

    #[derive(Default)]
    struct FakeViews(Mutex<Option<ShownPage>>);

    #[async_trait]
    impl crate::live::view::NativeViews for FakeViews {
        fn main_window(&self) -> Option<WindowFacts> {
            Some(WindowFacts { zoom: 1.0, content_width: 800.0, content_height: 600.0, visible: true })
        }

        fn create_view(&self, _origin: &str, _kind: PageKind, events: Arc<dyn ViewEvents>) -> Option<Arc<dyn NativeView>> {
            let native = Arc::new(FakeNative::default());
            *self.0.lock().unwrap() = Some((Arc::clone(&native), events));
            Some(native)
        }

        fn focus_main(&self) {}

        fn watch_main_window(&self, _listener: crate::live::view::WindowListener) {}

        async fn draw_preview(
            &self,
            _page: Arc<crate::live::drawing::PreviewPage>,
        ) -> Result<Option<crate::live::drawing::Picture>, String> {
            Ok(None)
        }

        fn encode_jpeg(&self, _picture: &crate::live::drawing::Picture, _quality: u8) -> Option<Vec<u8>> {
            None
        }

        fn cancel_preview(&self) {}

        fn downloads_folder(&self) -> Option<PathBuf> {
            Some(PathBuf::from("/downloads"))
        }
    }

    struct NoContent;

    impl PageContent for NoContent {
        fn message(&self, _message: Message) {}

        fn reload_requested(&self) {}

        fn crashed(&self) {}

        fn file(&self, _path: &str) -> Option<DocFile> {
            None
        }

        fn policy(&self) -> &'static str {
            APP_POLICY
        }
    }

    struct OpenPage {
        _host: Arc<LivePageHost>,
        _view: Arc<LivePageView>,
        frame: String,
        events: Arc<dyn ViewEvents>,
        links: tokio::sync::mpsc::UnboundedReceiver<String>,
    }

    fn open_page() -> OpenPage {
        let views = Arc::new(FakeViews::default());
        let slot = ViewSlot::default();
        slot.install(Arc::clone(&views) as Arc<dyn crate::live::view::NativeViews>);
        let (sender, links) = tokio::sync::mpsc::unbounded_channel();
        let effects = EffectSlot::default();
        effects.set(Arc::new(Links(sender)));
        let host = LivePageHost::new(slot, PathBuf::new(), LocalKeys::new(PathBuf::from("/none/keys.json")), effects);
        let handle = host.open(PageKind::App, Arc::new(NoContent), |view| view).unwrap();
        handle.page.load(Some("<p>Page</p>".into()), json!({ "kind": "app" }));
        let (native, events) = views.0.lock().unwrap().clone().unwrap();
        OpenPage { _host: host, _view: handle.page, frame: native.frame_url(), events, links }
    }

    fn outside_the_runtime<T: Send>(work: impl FnOnce() -> T + Send) -> T {
        std::thread::scope(|scope| scope.spawn(work).join().unwrap())
    }

    #[tokio::test]
    async fn a_clicked_link_opens_from_the_window_thread() {
        let mut page = open_page();
        let (events, frame) = (Arc::clone(&page.events), page.frame.clone());
        outside_the_runtime(|| {
            assert_eq!(events.will_navigate("https://example.com/no-click", true, false), Navigation::Deny);
            events.input("mouseUp");
            events.link(&frame, &json!("https://example.com/a"));
            assert_eq!(events.will_navigate("https://example.com/a", true, false), Navigation::Deny);
            assert_eq!(events.will_navigate("https://example.com/a", true, false), Navigation::Deny);
            events.input("mouseUp");
            events.new_window("mailto:somebody@example.com");
            events.new_window("https://example.com/second-window-of-one-click");
        });
        let first = tokio::time::timeout(Duration::from_secs(5), page.links.recv()).await.unwrap();
        let second = tokio::time::timeout(Duration::from_secs(5), page.links.recv()).await.unwrap();
        assert_eq!([first, second].map(Option::unwrap), ["https://example.com/a", "mailto:somebody@example.com"]);
        tokio::task::yield_now().await;
        assert!(page.links.try_recv().is_err());
    }

    #[tokio::test]
    async fn a_frame_of_a_page_loads_public_sites_only() {
        let page = open_page();
        for allowed in ["https://example.com/", "about:srcdoc", "about:blank", "data:text/html,a", "blob:codebot-live://x/1"] {
            assert_eq!(page.events.will_navigate(allowed, false, false), Navigation::Allow, "{allowed}");
        }
        for refused in ["http://127.0.0.1:8080/", "http://localhost/", "http://printer.local/", "http://[::1]/", "file:///etc/hosts"] {
            assert_eq!(page.events.will_navigate(refused, false, false), Navigation::Deny, "{refused}");
        }
    }

    #[tokio::test]
    async fn a_download_needs_a_click_and_keeps_its_name() {
        let page = open_page();
        assert_eq!(page.events.download("data:text/plain,a", "report.csv", 0), None);
        page.events.input("mouseUp");
        assert_eq!(page.events.download("data:text/plain,a", "report.csv", 0), Some(PathBuf::from("/downloads/report.csv")));
        assert_eq!(page.events.download("data:text/plain,a", "second.csv", 0), None, "one download at a time");
        page.events.download_done();
        assert_eq!(page.events.download("data:text/plain,a", "", 0), Some(PathBuf::from("/downloads/download")));
    }
}
