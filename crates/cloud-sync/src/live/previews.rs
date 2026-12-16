//! A port of `src/main/live-pages/live-page-previews.ts` and `live-page-preview-page.ts`, with the rules of
//! `live-page-preview-renderer.ts` that do not need a web view (the page, its policy, the time limit). The drawing
//! itself is the native side's [`NativeViews::draw_preview`](super::view::NativeViews::draw_preview).
use super::drawing::{PreviewPage, thumbnail};
use super::excerpt::{LINE_LIMIT, Line, TEXT_LIMIT, live_doc_excerpt};
use super::file::{Contents, Storage, is_live_doc, is_live_html, parse_live_app};
use super::preview_cache::{PreviewCache, PreviewKey};
use super::scope::within;
use super::text::decode_live_text;
use super::types::LiveDav;
use super::view::ViewSlot;
use crate::dav::{Failure, List, Reason};
use crate::js;
use crate::service::{CloudSync, same};
use crate::store::Record;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

pub const PREVIEW_URL_PREFIX: &str = "data:image/jpeg;base64,";
pub const PREVIEW_URL_LIMIT: usize = 250_000;
/// The size of the page that the native side draws, and of the picture it returns (`live-page-preview-renderer.ts`).
pub const DRAW_WIDTH: u32 = 1024;
pub const DRAW_HEIGHT: u32 = 640;
pub const IMAGE_WIDTH: u32 = 720;
pub const IMAGE_HEIGHT: u32 = 450;
pub const JPEG_QUALITIES: [u8; 3] = [80, 60, 35];
/// The script the native side runs after the load, before the capture.
pub const SETTLE_SCRIPT: &str = "new Promise((resolve) => setTimeout(() =>\n  requestAnimationFrame(() => requestAnimationFrame(() => resolve(true))), 500))";
pub const MEMORY_LIMIT_KB: u64 = 400 * 1024;
const DRAW_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_PAGE_BYTES: usize = 8 * 1024 * 1024;
const MAX_REFUSED: usize = 500;
const OFFLINE_PAUSE_MS: i64 = 15_000;
const FAILED_PAUSE_MS: i64 = 10 * 60_000;

/// `LIVE_PAGE_PREVIEW_POLICY`: the `Content-Security-Policy` of the drawn page.
pub const PREVIEW_POLICY: &str = concat!(
    "sandbox allow-scripts; ",
    "default-src 'none'; ",
    "script-src 'unsafe-inline' 'unsafe-eval' data: blob:; ",
    "style-src 'unsafe-inline' data:; ",
    "img-src data: blob:; ",
    "font-src data:; ",
    "media-src data: blob:; ",
    "connect-src 'none'; ",
    "frame-src 'none'; ",
    "worker-src 'none'; ",
    "object-src 'none'; ",
    "base-uri 'none'; ",
    "form-action 'none'; ",
    "webrtc 'block'"
);

const MEMORY_STORAGE: &str = r#"(entries) => {
  const memory = (values) => new Proxy({
    getItem: (key) => values.get(String(key)) ?? null,
    setItem: (key, value) => void values.set(String(key), String(value)),
    removeItem: (key) => void values.delete(String(key)),
    clear: () => values.clear(),
    key: (index) => [...values.keys()][index] ?? null,
  }, {
    get: (target, name) =>
      name === "length" ? values.size : Object.hasOwn(target, name) ? target[name] : values.get(String(name)),
    set: (target, name, value) => { values.set(String(name), String(value)); return true; },
    deleteProperty: (target, name) => { values.delete(String(name)); return true; },
    has: (target, name) => Object.hasOwn(target, name) || values.has(String(name)),
    ownKeys: () => [...values.keys()],
    getOwnPropertyDescriptor: (target, name) => values.has(String(name))
      ? { value: values.get(String(name)), enumerable: true, configurable: true, writable: true }
      : undefined,
  });
  Object.defineProperty(window, "localStorage", { value: memory(new Map(entries)), enumerable: true });
  Object.defineProperty(window, "sessionStorage", { value: memory(new Map()), enumerable: true });
  document.currentScript?.remove();
}"#;

/// The answer headers of the drawn page (`LivePagePreviewRenderer.#respond`).
pub fn preview_headers() -> Vec<(String, String)> {
    [
        ("Content-Type", "text/html; charset=utf-8"),
        ("Cache-Control", "no-store"),
        ("Content-Security-Policy", PREVIEW_POLICY),
        ("Referrer-Policy", "no-referrer"),
        ("X-Content-Type-Options", "nosniff"),
        ("X-DNS-Prefetch-Control", "off"),
        ("X-Frame-Options", "DENY"),
    ]
    .into_iter()
    .map(|(name, value)| (name.to_owned(), value.to_owned()))
    .collect()
}

/// `/^\s*<!doctype[^>]*>/iu`: the length in bytes of the doctype at the start, if there is one.
pub fn doctype_length(html: &str) -> usize {
    let start = html.len() - js::trim_start(html).len();
    let rest = &html[start..];
    let Some(head) = rest.get(..9) else { return 0 };
    if !head.eq_ignore_ascii_case("<!doctype") {
        return 0;
    }
    rest[9..].find('>').map_or(0, |end| start + 9 + end + 1)
}

/// `livePagePreviewHtml`: the page with a memory-only `localStorage` that holds the saved values.
pub fn preview_html(html: &str, storage: &Storage) -> String {
    let pairs: Vec<Value> = storage.iter().map(|(key, value)| json!([key, value])).collect();
    let entries = Value::from(pairs).to_string().replace('<', "\\u003c").replace('\u{2028}', "\\u2028").replace('\u{2029}', "\\u2029");
    let doctype = doctype_length(html);
    format!("{}<script>({MEMORY_STORAGE})({entries})</script>{}", &html[..doctype], &html[doctype..])
}

/// The page for a read-only viewer (the phone): `("app", html)` is a live app with its saved values in a memory-only
/// `localStorage`; `("doc", html)` is a live doc with its scripts blocked. `None` is a file that is not a page.
pub fn viewer_page(text: &str) -> Option<(&'static str, String)> {
    match parse_live_app(text) {
        Contents::App { html, storage } => Some(("app", preview_html(&html, &storage))),
        Contents::Page if is_live_html(text) => Some(("app", preview_html(text, &Storage::new()))),
        Contents::Page if is_live_doc(text) => {
            let policy = "<meta http-equiv=\"Content-Security-Policy\" content=\"script-src 'none'; connect-src 'none'\">";
            Some(("doc", format!("{policy}{text}")))
        }
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Preview {
    Image(String),
    Text(Vec<Line>),
    None,
    Unavailable(&'static str),
}

const PROBLEMS: [&str; 5] = ["offline", "signed-out", "missing", "too-large", "failed"];
const LINE_KINDS: [&str; 3] = ["heading", "text", "item"];

impl Preview {
    pub fn json(&self) -> Value {
        match self {
            Self::Image(url) => json!({ "kind": "image", "url": url }),
            Self::Text(lines) => json!({ "kind": "text", "lines": lines.iter().map(Line::json).collect::<Vec<_>>() }),
            Self::None => json!({ "kind": "none" }),
            Self::Unavailable(reason) => json!({ "kind": "unavailable", "reason": reason }),
        }
    }

    /// `parseLivePagePreview`.
    pub fn parse(value: &Value) -> Option<Self> {
        let record = value.as_object()?;
        match record.get("kind").and_then(Value::as_str) {
            Some("none") => Some(Self::None),
            Some("unavailable") => {
                let reason = record.get("reason").and_then(Value::as_str)?;
                PROBLEMS.iter().find(|known| **known == reason).map(|known| Self::Unavailable(known))
            }
            Some("image") => {
                let url = record.get("url").and_then(Value::as_str)?;
                (js::length(url) <= PREVIEW_URL_LIMIT && url.starts_with(PREVIEW_URL_PREFIX)).then(|| Self::Image(url.to_owned()))
            }
            Some("text") => {
                let lines = record.get("lines").and_then(Value::as_array)?;
                if lines.len() > LINE_LIMIT {
                    return None;
                }
                let mut out = Vec::with_capacity(lines.len());
                for line in lines {
                    let line = line.as_object()?;
                    let text = line.get("text").and_then(Value::as_str).filter(|text| js::length(text) <= TEXT_LIMIT)?;
                    let kind = line.get("kind").and_then(Value::as_str)?;
                    let kind = LINE_KINDS.iter().find(|known| **known == kind)?;
                    out.push(Line { kind, text: text.to_owned() });
                }
                Some(Self::Text(out))
            }
            _ => None,
        }
    }
}

const SIGNED_OUT: Preview = Preview::Unavailable("signed-out");

enum Problem {
    Dav(Failure),
    Draw(String),
}

impl Problem {
    fn reason(&self) -> String {
        match self {
            Self::Dav(failure) => format!("{:?}", failure.reason),
            Self::Draw(reason) => reason.clone(),
        }
    }

    fn preview_problem(&self) -> &'static str {
        match self {
            Self::Draw(_) => "failed",
            Self::Dav(failure) => match failure.reason {
                Reason::SignedOut | Reason::Unauthorized => "signed-out",
                Reason::Forbidden | Reason::NotFound => "missing",
                Reason::TooLarge => "too-large",
                Reason::Unreachable => "offline",
                Reason::Precondition | Reason::Unexpected => "failed",
            },
        }
    }
}

struct Request {
    key: PreviewKey,
    path: String,
    record: Arc<Record>,
    epoch: u64,
}

fn account_of(record: &Record) -> String {
    Value::from(vec![record.server_url.clone(), record.user_id.clone()]).to_string()
}

fn refused_key(key: &PreviewKey) -> String {
    Value::from(vec![key.account.clone(), key.file.clone(), key.version.clone()]).to_string()
}

pub struct PreviewInput {
    pub path: String,
    pub file_id: String,
    pub version: String,
    /// The user asked again: a failed page is drawn again now, not after its pause.
    pub retry: bool,
}

pub struct Previews {
    dav: Arc<dyn LiveDav>,
    views: ViewSlot,
    cache: Arc<PreviewCache>,
    cloud_sync: Arc<CloudSync>,
    lock: tokio::sync::Mutex<()>,
    refused: Mutex<HashMap<String, (Preview, f64)>>,
    offline_until: AtomicI64,
    disposed: AtomicBool,
    hooks: (u64, u64),
}

impl Previews {
    pub fn new(dav: Arc<dyn LiveDav>, views: ViewSlot, cache: PreviewCache, cloud_sync: Arc<CloudSync>) -> Arc<Self> {
        Arc::new_cyclic(|me: &Weak<Self>| {
            let watcher = me.clone();
            let sign_out = cloud_sync.on_before_sign_out(Arc::new(move || {
                let previews = watcher.clone();
                Box::pin(async move {
                    if let Some(previews) = previews.upgrade() {
                        previews.forget().await;
                    }
                })
            }));
            let watcher = me.clone();
            let changed = cloud_sync.on_changed(Arc::new(move |status: &Value| {
                if status.get("state").and_then(Value::as_str) == Some("signed-out")
                    && let Some(previews) = watcher.upgrade()
                {
                    previews.forget_later();
                }
            }));
            Self {
                dav,
                views,
                cache: Arc::new(cache),
                cloud_sync,
                lock: tokio::sync::Mutex::new(()),
                refused: Mutex::new(HashMap::new()),
                offline_until: AtomicI64::new(0),
                disposed: AtomicBool::new(false),
                hooks: (sign_out, changed),
            }
        })
    }

    /// The constructor's check, for when the Cloud Sync file has been read: signed out, the cache goes.
    pub fn loaded(&self) {
        if self.cloud_sync.record().is_none() {
            self.forget_later();
        }
    }

    fn forget_later(&self) {
        let cleared = self.forget_now();
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(cleared);
        }
    }

    pub async fn preview(&self, input: &PreviewInput) -> Preview {
        let Some(record) = self.cloud_sync.record() else { return SIGNED_OUT };
        if self.disposed.load(Ordering::SeqCst) {
            return SIGNED_OUT;
        }
        let file = if input.file_id.is_empty() { input.path.clone() } else { input.file_id.clone() };
        let key = PreviewKey { account: account_of(&record), file, version: input.version.clone() };
        let request = Request { key, path: input.path.clone(), record, epoch: self.cache.epoch() };
        if input.retry {
            self.forgive(&request.key);
        }
        let cached = self.cache.read(&request.key).await;
        if !self.is_current(&request) {
            return SIGNED_OUT;
        }
        if let Some(cached) = cached {
            return cached;
        }
        let _permit = self.lock.lock().await;
        self.create(&request).await
    }

    pub fn listed(&self, list: &List) {
        let record = self.cloud_sync.record();
        self.offline_until.store(0, Ordering::SeqCst);
        let Some(record) = record else { return };
        if !list.complete || self.disposed.load(Ordering::SeqCst) {
            return;
        }
        let files: Vec<String> =
            list.pages.iter().map(|page| if page.file_id.is_empty() { page.path.clone() } else { page.file_id.clone() }).collect();
        let cache = Arc::clone(&self.cache);
        let account = account_of(&record);
        let epoch = cache.epoch();
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move { cache.retain(&account, &files, epoch).await });
        }
    }

    pub fn dispose(&self) {
        self.disposed.store(true, Ordering::SeqCst);
        self.cloud_sync.off_before_sign_out(self.hooks.0);
        self.cloud_sync.off_changed(self.hooks.1);
        self.views.get().cancel_preview();
    }

    fn is_current(&self, request: &Request) -> bool {
        !self.disposed.load(Ordering::SeqCst)
            && same(self.cloud_sync.record().as_ref(), Some(&request.record))
            && self.cache.epoch() == request.epoch
    }

    async fn create(&self, request: &Request) -> Preview {
        match self.try_create(request).await {
            Ok(preview) => preview,
            Err(problem) => {
                if !self.is_current(request) {
                    return SIGNED_OUT;
                }
                self.note(request, &problem)
            }
        }
    }

    async fn try_create(&self, request: &Request) -> Result<Preview, Problem> {
        if !self.is_current(request) {
            return Ok(SIGNED_OUT);
        }
        if let Some(refused) = self.refusal(&request.key) {
            return Ok(refused);
        }
        if let Some(cached) = self.cache.read(&request.key).await {
            return Ok(cached);
        }
        if js::now_ms() < self.offline_until.load(Ordering::SeqCst) {
            return Ok(Preview::Unavailable("offline"));
        }
        let file = self.dav.get(&request.path, MAX_PAGE_BYTES).await.map_err(Problem::Dav)?;
        if !self.is_current(request) {
            return Ok(SIGNED_OUT);
        }
        let preview = self.draw(&decode_live_text(&file.bytes)).await.map_err(Problem::Draw)?;
        if !self.is_current(request) {
            return Ok(SIGNED_OUT);
        }
        if preview == Preview::None {
            self.refuse(&request.key, preview.clone(), f64::INFINITY);
        } else {
            self.cache.write(&request.key, &preview, request.epoch).await;
        }
        Ok(preview)
    }

    async fn draw(&self, text: &str) -> Result<Preview, String> {
        let contents = match parse_live_app(text) {
            Contents::Page if is_live_html(text) => Contents::App { html: text.to_owned(), storage: Storage::new() },
            contents => contents,
        };
        match contents {
            Contents::App { html, storage } => {
                let views = self.views.get();
                let page = Arc::new(PreviewPage::new(preview_html(&html, &storage)));
                let drawn = within(DRAW_TIMEOUT, views.draw_preview(Arc::clone(&page))).await;
                page.close();
                let Some(drawn) = drawn else {
                    views.cancel_preview();
                    return Err("The preview page took too long.".into());
                };
                let url = drawn?.and_then(|picture| thumbnail(&picture, &|small, quality| views.encode_jpeg(small, quality)));
                Ok(url.map_or(Preview::None, Preview::Image))
            }
            contents => {
                let lines =
                    if matches!(contents, Contents::Page) && is_live_doc(text) { live_doc_excerpt(text) } else { Vec::new() };
                Ok(if lines.is_empty() { Preview::None } else { Preview::Text(lines) })
            }
        }
    }

    fn note(&self, request: &Request, problem: &Problem) -> Preview {
        let reason = problem.preview_problem();
        let preview = Preview::Unavailable(reason);
        let now = js::now_ms();
        if reason == "offline" {
            self.offline_until.store(now + OFFLINE_PAUSE_MS, Ordering::SeqCst);
        }
        if reason == "failed" {
            self.refuse(&request.key, preview.clone(), (now + FAILED_PAUSE_MS) as f64);
        }
        if reason == "too-large" {
            self.refuse(&request.key, preview.clone(), f64::INFINITY);
        }
        tracing::info!(reason = problem.reason(), "A live page preview is not available.");
        preview
    }

    fn refusal(&self, key: &PreviewKey) -> Option<Preview> {
        let refused = self.refused.lock().unwrap_or_else(PoisonError::into_inner);
        let (preview, until) = refused.get(&refused_key(key))?;
        ((js::now_ms() as f64) < *until).then(|| preview.clone())
    }

    /// A retry: the pause of a failed or offline page ends. A page that has no preview or is too large stays refused.
    fn forgive(&self, key: &PreviewKey) {
        self.offline_until.store(0, Ordering::SeqCst);
        let mut refused = self.refused.lock().unwrap_or_else(PoisonError::into_inner);
        let name = refused_key(key);
        if matches!(refused.get(&name), Some((Preview::Unavailable("failed"), _))) {
            refused.remove(&name);
        }
    }

    fn refuse(&self, key: &PreviewKey, preview: Preview, until: f64) {
        let mut refused = self.refused.lock().unwrap_or_else(PoisonError::into_inner);
        if refused.len() >= MAX_REFUSED {
            refused.clear();
        }
        refused.insert(refused_key(key), (preview, until));
    }

    async fn forget(&self) {
        self.forget_now().await;
    }

    /// `#forget`: the refusals and the epoch change at the call; the returned future removes the cached files.
    fn forget_now(&self) -> futures_util::future::BoxFuture<'static, ()> {
        self.refused.lock().unwrap_or_else(PoisonError::into_inner).clear();
        self.cache.next_epoch();
        self.views.get().cancel_preview();
        let cache = Arc::clone(&self.cache);
        Box::pin(async move { cache.remove_all().await })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_viewer_page_is_an_app_with_its_values_or_a_doc_without_scripts() {
        let app = crate::live::file::encode_live_app("<!doctype html><p>hi</p>", &Storage::from([("k".to_owned(), "v".to_owned())]));
        let (kind, html) = viewer_page(&app).expect("an app");
        assert_eq!(kind, "app");
        assert!(html.starts_with("<!doctype html><script>") && html.contains("hi"));
        let (kind, html) = viewer_page("<html><body>plain</body></html>").expect("a plain html page is an app");
        assert_eq!((kind, html.contains("plain")), ("app", true));
        let doc = "<div id=\"cloudsync-live-state\"></div><p>words</p>";
        let (kind, html) = viewer_page(doc).expect("a doc");
        assert_eq!(kind, "doc");
        assert!(html.starts_with("<meta http-equiv=\"Content-Security-Policy\"") && html.contains("script-src 'none'"));
        assert!(viewer_page("").is_none());
    }

    #[test]
    fn the_preview_page_keeps_the_doctype_first_and_escapes_the_values() {
        let mut storage = Storage::new();
        storage.insert("a".into(), "</script>\u{2028}".into());
        let page = preview_html("  <!DOCTYPE html>\n<p>x</p>", &storage);
        assert!(page.starts_with("  <!DOCTYPE html><script>((entries) => {"));
        assert!(page.ends_with(r#"})([["a","\u003c/script>\u2028"]])</script>
<p>x</p>"#));
        let plain = preview_html("<p>x</p>", &Storage::new());
        assert!(plain.starts_with("<script>("));
        assert!(plain.ends_with("})([])</script><p>x</p>"));
        assert_eq!(doctype_length("<!doctypex"), 0);
        assert_eq!(doctype_length("\u{feff}<!doctype a>b"), "\u{feff}<!doctype a>".len());
    }

    #[test]
    fn preview_pages_match_the_typescript_ones() {
        type Case = (String, Vec<(String, String)>, String);
        let fixture: Vec<Case> =
            serde_json::from_str(include_str!("../../tests/fixtures/live-preview-pages.json")).unwrap();
        assert!(fixture.len() >= 6);
        for (html, values, expected) in fixture {
            let storage: Storage = values.into_iter().collect();
            assert_eq!(preview_html(&html, &storage), expected, "{html}");
        }
    }

    #[test]
    fn previews_are_read_like_parse_live_page_preview() {
        let image = json!({ "kind": "image", "url": format!("{PREVIEW_URL_PREFIX}AAAA"), "extra": 1 });
        assert_eq!(Preview::parse(&image), Some(Preview::Image(format!("{PREVIEW_URL_PREFIX}AAAA"))));
        assert_eq!(Preview::parse(&json!({ "kind": "image", "url": "data:image/png;base64,A" })), None);
        assert_eq!(Preview::parse(&json!({ "kind": "unavailable", "reason": "offline" })), Some(Preview::Unavailable("offline")));
        assert_eq!(Preview::parse(&json!({ "kind": "unavailable", "reason": "nope" })), None);
        assert_eq!(Preview::parse(&json!({ "kind": "none", "url": 1 })), Some(Preview::None));
        let text = json!({ "kind": "text", "lines": [{ "kind": "item", "text": "a" }] });
        assert_eq!(Preview::parse(&text), Some(Preview::Text(vec![Line { kind: "item", text: "a".into() }])));
        assert_eq!(Preview::parse(&json!({ "kind": "text", "lines": [{ "kind": "quote", "text": "a" }] })), None);
        let long = json!({ "kind": "text", "lines": [{ "kind": "text", "text": "x".repeat(TEXT_LIMIT + 1) }] });
        assert_eq!(Preview::parse(&long), None);
        assert_eq!(Preview::parse(&json!([])), None);
        for preview in [Preview::None, Preview::Unavailable("failed"), Preview::Image(format!("{PREVIEW_URL_PREFIX}A"))] {
            assert_eq!(Preview::parse(&preview.json()), Some(preview));
        }
    }

    mod service {
        use super::super::*;
        use crate::dav::{Head, LiveFile, LivePage};
        use crate::effects::EffectSlot;
        use crate::http::{Fetch, Request, Response};
        use crate::live::drawing::Picture;
        use crate::live::view::NativeViews;
        use crate::store::Store;
        use async_trait::async_trait;
        use codebot_services::FakeCipher;
        use std::sync::atomic::AtomicUsize;

        struct NoFetch;

        #[async_trait]
        impl Fetch for NoFetch {
            async fn fetch(&self, _request: Request) -> Result<Response, String> {
                Err("offline".into())
            }
        }

        #[derive(Default)]
        struct FakeDav {
            files: Mutex<HashMap<String, Result<String, Reason>>>,
            gets: AtomicUsize,
        }

        #[async_trait]
        impl LiveDav for FakeDav {
            async fn search(&self) -> Result<List, Failure> {
                Ok(List { pages: Vec::new(), complete: true })
            }

            async fn get(&self, path: &str, max_bytes: usize) -> Result<LiveFile, Failure> {
                assert_eq!(max_bytes, MAX_PAGE_BYTES);
                self.gets.fetch_add(1, Ordering::SeqCst);
                match self.files.lock().unwrap().get(path).cloned() {
                    Some(Ok(text)) => Ok(LiveFile { bytes: text.into_bytes(), etag: "e".into() }),
                    Some(Err(reason)) => Err(Failure { reason, message: "HTTP".into() }),
                    None => Err(Failure { reason: Reason::NotFound, message: "HTTP 404".into() }),
                }
            }

            async fn head(&self, _path: &str) -> Result<Head, Failure> {
                Err(Failure { reason: Reason::Unexpected, message: String::new() })
            }

            async fn put(&self, _path: &str, _text: &str, _if_match: Option<&str>) -> Result<String, Failure> {
                Err(Failure { reason: Reason::Unexpected, message: String::new() })
            }
        }

        #[derive(Default)]
        struct FakeViews {
            pages: Mutex<Vec<String>>,
            fail: AtomicBool,
            cancels: AtomicUsize,
        }

        #[async_trait]
        impl NativeViews for FakeViews {
            fn main_window(&self) -> Option<crate::live::view::WindowFacts> {
                None
            }

            fn create_view(
                &self,
                _origin: &str,
                _kind: crate::live::view::PageKind,
                _events: Arc<dyn crate::live::view::ViewEvents>,
            ) -> Option<Arc<dyn crate::live::view::NativeView>> {
                None
            }

            fn focus_main(&self) {}

            fn watch_main_window(&self, _listener: crate::live::view::WindowListener) {}

            async fn draw_preview(&self, page: Arc<PreviewPage>) -> Result<Option<Picture>, String> {
                let answer = page.respond("GET", page.url());
                self.pages.lock().unwrap().push(String::from_utf8(answer.body).unwrap());
                if self.fail.load(Ordering::SeqCst) {
                    return Err("The preview page was not drawn.".into());
                }
                let mut rgba = Vec::new();
                for x in 0..64u32 {
                    rgba.extend(if x < 32 { [0, 0, 0, 255] } else { [255, 255, 255, 255] });
                }
                Ok(Some(Picture { width: 64, height: 1, rgba }))
            }

            fn encode_jpeg(&self, picture: &Picture, quality: u8) -> Option<Vec<u8>> {
                assert_eq!((picture.width, picture.height, quality), (IMAGE_WIDTH, IMAGE_HEIGHT, 80));
                Some(vec![1, 2, 3])
            }

            fn cancel_preview(&self) {
                self.cancels.fetch_add(1, Ordering::SeqCst);
            }

            fn downloads_folder(&self) -> Option<std::path::PathBuf> {
                None
            }
        }

        struct Setup {
            _folder: tempfile::TempDir,
            dav: Arc<FakeDav>,
            views: Arc<FakeViews>,
            cloud_sync: Arc<CloudSync>,
            previews: Arc<Previews>,
        }

        async fn setup(signed_in: bool) -> Setup {
            let folder = tempfile::tempdir().unwrap();
            let cipher: crate::store::SharedCipher = Arc::new(FakeCipher { persist: true });
            let store = Store::new(folder.path().join("sync.json"), Arc::clone(&cipher));
            if signed_in {
                let record = Record {
                    server_url: "https://cloud.example".into(),
                    login_name: "me".into(),
                    user_id: "me".into(),
                    app_password: "app-password-123".into(),
                };
                store.write(record).await.unwrap();
            }
            let cloud_sync = CloudSync::new(Store::new(folder.path().join("sync.json"), Arc::clone(&cipher)), Arc::new(NoFetch), EffectSlot::default());
            cloud_sync.load().await;
            let dav = Arc::new(FakeDav::default());
            let views = Arc::new(FakeViews::default());
            let slot = ViewSlot::default();
            slot.install(Arc::clone(&views) as Arc<dyn NativeViews>);
            let cache = PreviewCache::new(folder.path().join("previews"), cipher);
            let previews = Previews::new(Arc::clone(&dav) as Arc<dyn LiveDav>, slot, cache, Arc::clone(&cloud_sync));
            Setup { _folder: folder, dav, views, cloud_sync, previews }
        }

        fn input(path: &str, version: &str) -> PreviewInput {
            PreviewInput { path: path.into(), file_id: String::new(), version: version.into(), retry: false }
        }

        fn retry(path: &str, version: &str) -> PreviewInput {
            PreviewInput { retry: true, ..input(path, version) }
        }

        const DOC: &str = "<div id=\"cloudsync-live-state\" hidden></div><h1>Plan</h1><p>Steps</p>";

        fn app_file() -> String {
            let mut storage = Storage::new();
            storage.insert("k".into(), "v".into());
            crate::live::file::encode_live_app("<p>app</p>", &storage)
        }

        #[tokio::test]
        async fn signed_out_there_is_no_preview() {
            let setup = setup(false).await;
            assert_eq!(setup.previews.preview(&input("/a.live", "1")).await, Preview::Unavailable("signed-out"));
            assert_eq!(setup.dav.gets.load(Ordering::SeqCst), 0);
        }

        #[tokio::test]
        async fn docs_give_text_and_apps_give_a_picture_once() {
            let setup = setup(true).await;
            assert!(crate::live::file::is_live_doc(DOC));
            setup.dav.files.lock().unwrap().insert("/app.live".into(), Ok(app_file()));
            setup.dav.files.lock().unwrap().insert("/doc.live".into(), Ok(DOC.into()));
            let doc = setup.previews.preview(&input("/doc.live", "1")).await;
            assert_eq!(
                doc,
                Preview::Text(vec![Line { kind: "heading", text: "Plan".into() }, Line { kind: "text", text: "Steps".into() }])
            );
            let drawn = setup.previews.preview(&input("/app.live", "1")).await;
            assert_eq!(drawn, Preview::Image(format!("{PREVIEW_URL_PREFIX}AQID")));
            let page = setup.views.pages.lock().unwrap()[0].clone();
            assert!(page.starts_with("<script>((entries) =>") && page.contains(r#"([["k","v"]])</script><p>app</p>"#), "{page}");
            let gets = setup.dav.gets.load(Ordering::SeqCst);
            assert_eq!(setup.previews.preview(&input("/app.live", "1")).await, drawn);
            assert_eq!(setup.dav.gets.load(Ordering::SeqCst), gets, "the second answer comes from the cache");
        }

        #[tokio::test]
        async fn failures_are_refused_for_a_while_and_offline_pauses() {
            let setup = setup(true).await;
            assert_eq!(setup.previews.preview(&input("/gone.live", "1")).await, Preview::Unavailable("missing"));
            setup.dav.files.lock().unwrap().insert("/slow.live".into(), Err(Reason::Unreachable));
            assert_eq!(setup.previews.preview(&input("/slow.live", "1")).await, Preview::Unavailable("offline"));
            let gets = setup.dav.gets.load(Ordering::SeqCst);
            assert_eq!(setup.previews.preview(&input("/other.live", "1")).await, Preview::Unavailable("offline"));
            assert_eq!(setup.dav.gets.load(Ordering::SeqCst), gets, "offline pauses the downloads");
            setup.previews.listed(&List { pages: Vec::<LivePage>::new(), complete: true });
            setup.dav.files.lock().unwrap().insert("/bad.live".into(), Err(Reason::Unexpected));
            assert_eq!(setup.previews.preview(&input("/bad.live", "1")).await, Preview::Unavailable("failed"));
            let gets = setup.dav.gets.load(Ordering::SeqCst);
            assert_eq!(setup.previews.preview(&input("/bad.live", "1")).await, Preview::Unavailable("failed"));
            assert_eq!(setup.dav.gets.load(Ordering::SeqCst), gets, "a failed page is refused for ten minutes");
            setup.dav.files.lock().unwrap().insert("/plain.live".into(), Ok("<p>no marker</p>".into()));
            assert_eq!(setup.previews.preview(&input("/plain.live", "1")).await, Preview::None);
            let gets = setup.dav.gets.load(Ordering::SeqCst);
            assert_eq!(setup.previews.preview(&input("/plain.live", "1")).await, Preview::None);
            assert_eq!(setup.dav.gets.load(Ordering::SeqCst), gets);
        }

        #[tokio::test]
        async fn a_drawing_that_fails_is_refused_and_sign_out_forgets() {
            let setup = setup(true).await;
            setup.dav.files.lock().unwrap().insert("/app.live".into(), Ok(app_file()));
            setup.views.fail.store(true, Ordering::SeqCst);
            assert_eq!(setup.previews.preview(&input("/app.live", "1")).await, Preview::Unavailable("failed"));
            setup.views.fail.store(false, Ordering::SeqCst);
            assert_eq!(setup.previews.preview(&input("/app.live", "1")).await, Preview::Unavailable("failed"));
            assert_eq!(setup.previews.preview(&retry("/app.live", "1")).await, Preview::Image(format!("{PREVIEW_URL_PREFIX}AQID")));
            setup.cloud_sync.disconnect().await.unwrap();
            assert!(setup.views.cancels.load(Ordering::SeqCst) >= 1);
            assert_eq!(setup.previews.preview(&input("/app.live", "1")).await, Preview::Unavailable("signed-out"));
        }
    }

    #[test]
    fn the_policy_is_the_electron_one() {
        assert!(PREVIEW_POLICY.starts_with("sandbox allow-scripts; default-src 'none'; "));
        assert!(PREVIEW_POLICY.ends_with("form-action 'none'; webrtc 'block'"));
        assert_eq!(PREVIEW_POLICY.split("; ").count(), 14);
    }
}
