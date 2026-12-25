//! "Sign in on this computer" for a tab of a joined server (`LocalSignInWindows`, src/main/local-sign-in-window.ts): the
//! page of the tab in a private window here. The person signs in, and the cookies and the local storage of the site go to
//! the tab. The system's web view does not tell of a new cookie, so a look every second finds the end of the sign-in.
//!
//! A closed window is hidden for [`KEEP_CLOSED`]: its sign-in can still go to the host, and the person can open it again.
use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use codebot_browser::app::text::{AppError, AppResult, normalize_browser_url};
use codebot_core::channels::servers::sign_in::{self, SignIn};
use serde_json::{Value, json};
use tauri::webview::{Cookie, NewWindowResponse, PermissionResponse};
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent, Wry};
use tokio::sync::{broadcast, oneshot};
use url::Url;

use super::joined::app_error;
use super::{Browser, lock};
use crate::shell;

/// The label of a sign-in window; a pop-up of its page has one more number.
const LABEL: &str = "browser-sign-in-";
const WIDTH: f64 = 520.0;
const HEIGHT: f64 = 760.0;
/// How often the window is looked at while the app waits for the sign-in.
const LOOK_INTERVAL: Duration = Duration::from_secs(1);
/// `STORAGE_READ_TIMEOUT_MS`, for each answer of the web view.
const READ_LIMIT: Duration = Duration::from_secs(2);
const KEEP_CLOSED: Duration = Duration::from_secs(10 * 60);

/// `PASSWORD_FIELD_SCRIPT`, `STORAGE_SCRIPT`: each script gives a text.
const PASSWORD_FIELD: &str =
    "String(Array.from(document.querySelectorAll('input[type=password]')).some((field) => field.getClientRects().length > 0))";
const STORAGE: &str = "JSON.stringify({ origin: location.origin, entries: Object.keys(localStorage).map((name) => ({ name, value: localStorage.getItem(name) ?? '' })) })";
const CLOSED: &str = "String(window.closed)";
const PAUSE: &str = "document.querySelectorAll('video, audio').forEach((media) => media.pause())";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    Closed,
    SignedIn,
    Failed,
}

/// What the looks at a window found.
#[derive(Default)]
struct Seen {
    /// The sign-in cookies when the sign-in page of the site showed; `None` before that.
    before: Option<HashSet<String>>,
    storage: Option<Value>,
    page: Option<Url>,
}

impl Seen {
    /// True when the site left its sign-in page and has a sign-in cookie that it did not have there (`#check`).
    fn signed_in(&mut self, sign_in_page: bool, cookies: HashSet<String>) -> bool {
        if sign_in_page {
            self.before.get_or_insert(cookies);
            return false;
        }
        match &mut self.before {
            Some(before) if !cookies.is_subset(before) => {
                *before = cookies;
                true
            }
            _ => false,
        }
    }
}

/// The cookies of the site that no script can read, each with its value: a sign-in sets one or changes one.
fn sign_in_cookies(cookies: &[Value], host: &str) -> HashSet<String> {
    let of_site = cookies.iter().filter(|cookie| {
        cookie["httpOnly"] == true && sign_in::cookie_fits_host(cookie["domain"].as_str().unwrap_or_default(), host)
    });
    of_site.map(|cookie| json!([cookie["name"], cookie["domain"], cookie["path"], cookie["value"]]).to_string()).collect()
}

/// `PendingSignIn`.
struct Pending {
    number: u64,
    server_id: String,
    tab_id: String,
    host: String,
    window: WebviewWindow,
    seen: Mutex<Seen>,
    closed: Mutex<Option<Instant>>,
    ends: broadcast::Sender<End>,
}

impl Pending {
    fn show(&self) {
        *lock(&self.closed) = None;
        if !shell::test_mode() {
            let _ = self.window.unminimize();
            let _ = self.window.show();
            let _ = self.window.set_focus();
        }
    }

    fn close(&self) {
        *lock(&self.closed) = Some(Instant::now());
        let _ = self.window.hide();
        let _ = self.window.eval(PAUSE);
        for window in self.pop_ups() {
            let _ = window.destroy();
        }
        let _ = self.ends.send(End::Closed);
    }

    fn pop_ups(&self) -> Vec<WebviewWindow> {
        let prefix = format!("{}-", self.window.label());
        let windows = self.window.app_handle().webview_windows();
        windows.into_iter().filter(|(label, _)| label.starts_with(&prefix)).map(|(_, window)| window).collect()
    }

    fn destroy(&self) {
        let _ = self.ends.send(End::Closed);
        for window in self.pop_ups() {
            let _ = window.destroy();
        }
        let _ = self.window.destroy();
    }

    /// One look at the page (`#check`): how the wait for the sign-in ends, if it ends.
    async fn look(&self) -> Option<End> {
        for window in self.pop_ups() {
            if run(&window, CLOSED).await.as_deref() == Some("true") {
                let _ = window.destroy();
            }
        }
        let Ok(page) = self.window.url() else { return Some(End::Failed) };
        if !sign_in::is_sign_in_site(page.as_str(), &self.host) {
            return None;
        }
        if lock(&self.seen).page.as_ref() != Some(&page) {
            self.read_storage(&page).await;
        }
        let password_field = run(&self.window, PASSWORD_FIELD).await? == "true";
        let cookies = sign_in_cookies(&cookies(&self.window).await?, &self.host);
        if self.window.url().ok().as_ref() != Some(&page) {
            return None;
        }
        let sign_in_page = password_field || sign_in::is_sign_in_address(page.as_str());
        lock(&self.seen).signed_in(sign_in_page, cookies).then_some(End::SignedIn)
    }

    /// Keeps the local storage of the site while the window shows a page of that host.
    async fn read_storage(&self, page: &Url) {
        if page.host_str() != Some(self.host.as_str()) {
            return;
        }
        let read = run(&self.window, STORAGE).await.and_then(|text| serde_json::from_str(&text).ok());
        if let Some(storage) = read.and_then(|read: Value| sign_in::site_storage(&read, &self.host)) {
            let mut seen = lock(&self.seen);
            seen.storage = Some(storage);
            seen.page = Some(page.clone());
        }
    }

    /// `collect` and `collectStorage`.
    async fn collect(&self) -> AppResult<SignIn> {
        let unread = || AppError::text("error.backend.browserSignInReadFailed", &[]);
        let cookies = cookies(&self.window).await.ok_or_else(unread)?;
        let page = self.window.url().ok();
        if let Some(page) = &page {
            self.read_storage(page).await;
        }
        Ok(SignIn {
            host: self.host.clone(),
            cookies: sign_in::site_cookies(&cookies, &self.host),
            storage: lock(&self.seen).storage.clone(),
            page: page.map(String::from),
        })
    }
}

/// `LocalSignInWindows`: one sign-in at a time.
#[derive(Default)]
pub(super) struct SignInWindows {
    pending: Mutex<Option<Arc<Pending>>>,
    /// One start after the other. The lock of `pending` is not held while a window opens: its events come first.
    opening: tokio::sync::Mutex<()>,
    opened: AtomicU64,
}

impl SignInWindows {
    fn pending(&self) -> Option<Arc<Pending>> {
        lock(&self.pending).clone()
    }

    /// Ends the sign-in and forgets it; with `number` only that one.
    fn discard(&self, number: Option<u64>) {
        let ended = lock(&self.pending).take_if(|pending| number.is_none_or(|number| pending.number == number));
        if let Some(pending) = ended {
            pending.destroy();
        }
    }

    /// Shows the window for the tab, and waits until the site looks signed in (true) or the window is closed.
    async fn open(self: &Arc<Self>, app: &AppHandle, server_id: &str, tab_id: &str, address: &str) -> AppResult<bool> {
        let mut ends = self.window(app, server_id, tab_id, address).await?;
        match ends.recv().await {
            Ok(End::SignedIn) => Ok(true),
            Ok(End::Failed) => Err(AppError::text("error.backend.browserSignInLoadFailed", &[])),
            Ok(End::Closed) | Err(_) => Ok(false),
        }
    }

    async fn window(
        self: &Arc<Self>,
        app: &AppHandle,
        server_id: &str,
        tab_id: &str,
        address: &str,
    ) -> AppResult<broadcast::Receiver<End>> {
        let unopened = || AppError::text("error.backend.browserSignInOpenFailed", &[]);
        let url = Url::parse(&normalize_browser_url(address)?).map_err(|_| unopened())?;
        let host = url.host_str().ok_or_else(unopened)?.to_owned();
        let _opening = self.opening.lock().await;
        if let Some(pending) = self.pending()
            && (&*pending.server_id, &*pending.tab_id, &pending.host) == (server_id, tab_id, &host)
        {
            let ends = pending.ends.subscribe();
            pending.show();
            return Ok(ends);
        }
        self.discard(None);
        let number = self.opened.fetch_add(1, Ordering::Relaxed);
        let window = private_window(app, &format!("{LABEL}{number}"), url)
            .title(&host)
            .inner_size(WIDTH, HEIGHT)
            .center()
            .build()
            .map_err(|_| unopened())?;
        crate::test_render::order_in(&window);
        let (ends, end) = broadcast::channel(4);
        let pending = Arc::new(Pending {
            number,
            server_id: server_id.to_owned(),
            tab_id: tab_id.to_owned(),
            host,
            window,
            seen: Mutex::default(),
            closed: Mutex::default(),
            ends,
        });
        let events = Arc::downgrade(&pending);
        pending.window.on_window_event(move |event| {
            if let WindowEvent::CloseRequested { api, .. } = event
                && let Some(pending) = events.upgrade()
            {
                api.prevent_close();
                pending.close();
            }
        });
        *lock(&self.pending) = Some(pending);
        tokio::spawn(watch(Arc::downgrade(self), number));
        Ok(end)
    }
}

/// Looks at a window while the app waits for it, and forgets it some time after it was closed.
async fn watch(windows: Weak<SignInWindows>, number: u64) {
    loop {
        tokio::time::sleep(LOOK_INTERVAL).await;
        let Some(windows) = windows.upgrade() else { return };
        let Some(pending) = windows.pending().filter(|pending| pending.number == number) else { return };
        if lock(&pending.closed).is_some_and(|since| since.elapsed() > KEEP_CLOSED) {
            return windows.discard(Some(number));
        }
        if pending.ends.receiver_count() == 0 {
            continue;
        }
        if let Some(end) = pending.look().await {
            let _ = pending.ends.send(end);
            if end == End::Failed {
                return windows.discard(Some(number));
            }
        }
    }
}

/// `isWebUrl`, and the addresses that the frames of a page use; never a page of the app itself (on Windows an HTTP host).
fn opens(url: &Url) -> bool {
    match url.scheme() {
        "http" | "https" => !matches!(url.host_str(), Some("tauri.localhost" | "ipc.localhost" | "asset.localhost")),
        scheme => matches!(scheme, "about" | "blob" | "data"),
    }
}

/// A window for pages of the web that keeps nothing and may do nothing on this computer, as its pop-ups (`#guard`).
fn private_window<'a>(app: &'a AppHandle, label: &str, url: Url) -> WebviewWindowBuilder<'a, Wry, AppHandle> {
    let (opener, base, pop_ups) = (app.clone(), label.to_owned(), AtomicU64::default());
    let builder = WebviewWindowBuilder::new(app, label, WebviewUrl::External(url))
        .incognito(true)
        .devtools(false)
        .on_navigation(opens)
        .on_new_window(move |url, features| {
            let label = format!("{base}-{}", pop_ups.fetch_add(1, Ordering::Relaxed));
            let Some(blank) = Url::parse("about:blank").ok().filter(|_| opens(&url)) else { return NewWindowResponse::Deny };
            match private_window(&opener, &label, blank).title(url.host_str().unwrap_or_default()).window_features(features).build() {
                Ok(window) => NewWindowResponse::Create { window },
                Err(_) => NewWindowResponse::Deny,
            }
        })
        .on_download(|_, _| false)
        .on_permission_request(|_, _| PermissionResponse::Deny)
        .on_document_title_changed(|window, title| {
            let _ = window.set_title(&title);
        });
    let builder = if shell::test_mode() { builder.visible(false).focused(false) } else { builder };
    #[cfg(target_os = "macos")]
    let builder = builder.user_agent(&macos::safari());
    crate::test_render::builder_options(builder)
}

/// The text that the script gives in the page; `None` when the page does not answer in time.
async fn run(window: &WebviewWindow, script: &'static str) -> Option<String> {
    let (done, answer) = oneshot::channel::<Option<String>>();
    #[cfg(target_os = "macos")]
    window.with_webview(move |view| macos::run(view.inner(), script, done)).ok()?;
    #[cfg(not(target_os = "macos"))]
    {
        let done = Mutex::new(Some(done));
        let answered = move |text: String| {
            if let Some(done) = lock(&done).take() {
                let _ = done.send(serde_json::from_str(&text).ok());
            }
        };
        window.eval_with_callback(script, answered).ok()?;
    }
    tokio::time::timeout(READ_LIMIT, answer).await.ok()?.ok()?
}

/// Every cookie of the private session; `None` when the web view does not tell them in time.
async fn cookies(window: &WebviewWindow) -> Option<Vec<Value>> {
    #[cfg(target_os = "macos")]
    {
        let (done, answer) = oneshot::channel();
        window.with_webview(move |view| macos::cookies(view.inner(), done)).ok()?;
        tokio::time::timeout(READ_LIMIT, answer).await.ok()?.ok()
    }
    #[cfg(not(target_os = "macos"))]
    {
        let window = window.clone();
        let read = tokio::task::spawn_blocking(move || window.cookies());
        let cookies = tokio::time::timeout(READ_LIMIT, read).await.ok()?.ok()?.ok()?;
        Some(cookies.iter().map(cookie).collect())
    }
}

/// `signInCookie` for Windows and Linux. Their web views do not tell whether a cookie is only for its host, so each is
/// for the whole domain, except where a browser refuses that.
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn cookie(cookie: &Cookie<'_>) -> Value {
    let bare = cookie.domain().unwrap_or_default();
    let host_only = cookie.name().starts_with("__Host-") || !bare.contains('.') || bare.parse::<std::net::IpAddr>().is_ok();
    let secure = cookie.secure() == Some(true);
    let same_site = match cookie.same_site().map(|same_site| same_site.to_string()).as_deref() {
        Some("Strict") => "strict",
        Some("Lax") => "lax",
        Some("None") if secure => "no_restriction",
        _ => "unspecified",
    };
    json!({
        "name": cookie.name(),
        "value": cookie.value(),
        "domain": if host_only { bare.to_owned() } else { format!(".{bare}") },
        "path": cookie.path().unwrap_or("/"),
        "secure": secure,
        "httpOnly": cookie.http_only() == Some(true),
        "sameSite": same_site,
        "expirationDate": cookie.expires_datetime().map(|end| end.unix_timestamp().max(0)),
    })
}

/// WebKit's own calls: a script in a world of its own that the page cannot change (`SCRIPT_WORLD`), and the cookies with
/// the dot of a domain cookie, which `WebviewWindow::cookies` loses.
#[cfg(target_os = "macos")]
mod macos {
    #![allow(unsafe_code)]

    use std::ffi::c_void;
    use std::sync::Mutex;

    use block2::RcBlock;
    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2_foundation::{NSArray, NSString};
    use serde_json::{Value, json};
    use tokio::sync::oneshot;

    use super::lock;

    /// `sessionBrowserUserAgent`: the name of the system's browser, because sites refuse a sign-in in a web view that
    /// names itself.
    pub(super) fn safari() -> String {
        let version = safari_version().unwrap_or_else(|| "18.5".into());
        format!("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/{version} Safari/605.1.15")
    }

    fn safari_version() -> Option<String> {
        let class = AnyClass::get(c"NSBundle")?;
        // SAFETY: `+[NSBundle bundleWithPath:]` and `-objectForInfoDictionaryKey:`; this key has a string.
        let version: Option<Retained<NSString>> = unsafe {
            let bundle: Option<Retained<AnyObject>> = msg_send![class, bundleWithPath: &*NSString::from_str("/Applications/Safari.app")];
            msg_send![&*bundle?, objectForInfoDictionaryKey: &*NSString::from_str("CFBundleShortVersionString")]
        };
        version.map(|version| version.to_string())
    }

    /// `executeJavaScriptInIsolatedWorld`. Runs on the main thread (`with_webview`), with the live WKWebView.
    pub(super) fn run(view: *mut c_void, script: &str, done: oneshot::Sender<Option<String>>) {
        let done = Mutex::new(Some(done));
        let answered = RcBlock::new(move |result: *mut AnyObject, _error: *mut AnyObject| {
            // SAFETY: the result of the script, or nil.
            let text = unsafe { result.as_ref() }.and_then(|result| result.downcast_ref::<NSString>());
            if let Some(done) = lock(&done).take() {
                let _ = done.send(text.map(|text| text.to_string()));
            }
        });
        // SAFETY: the view is alive during this call; WebKit copies the block. The world is there from macOS 11 on.
        unsafe {
            let (Some(view), Some(world)) = (view.cast::<AnyObject>().as_ref(), AnyClass::get(c"WKContentWorld")) else { return };
            let world: Retained<AnyObject> = msg_send![world, defaultClientWorld];
            let _: () = msg_send![
                view,
                evaluateJavaScript: &*NSString::from_str(script),
                inFrame: None::<&AnyObject>,
                inContentWorld: &*world,
                completionHandler: &*answered,
            ];
        }
    }

    /// `session.cookies.get({})`. Runs on the main thread (`with_webview`), with the live WKWebView.
    pub(super) fn cookies(view: *mut c_void, done: oneshot::Sender<Vec<Value>>) {
        let done = Mutex::new(Some(done));
        let answered = RcBlock::new(move |cookies: *mut NSArray<AnyObject>| {
            // SAFETY: an array of NSHTTPCookie.
            let cookies = unsafe { cookies.as_ref() }.map(|cookies| cookies.iter().map(|one| cookie(&one)).collect());
            if let Some(done) = lock(&done).take() {
                let _ = done.send(cookies.unwrap_or_default());
            }
        });
        // SAFETY: the view is alive during this call; WebKit copies the block.
        unsafe {
            let Some(view) = view.cast::<AnyObject>().as_ref() else { return };
            let configuration: Retained<AnyObject> = msg_send![view, configuration];
            let session: Retained<AnyObject> = msg_send![&*configuration, websiteDataStore];
            let store: Retained<AnyObject> = msg_send![&*session, httpCookieStore];
            let _: () = msg_send![&*store, getAllCookies: &*answered];
        }
    }

    /// `signInCookie` of an NSHTTPCookie.
    pub(super) fn cookie(cookie: &AnyObject) -> Value {
        let text = |text: Option<Retained<NSString>>| text.map(|text| text.to_string()).unwrap_or_default();
        // SAFETY: the properties of NSHTTPCookie; `expiresDate` is an NSDate or nil.
        unsafe {
            let same_site = text(msg_send![cookie, sameSitePolicy]).to_lowercase();
            let (secure, http_only): (bool, bool) = (msg_send![cookie, isSecure], msg_send![cookie, isHTTPOnly]);
            let end: Option<Retained<AnyObject>> = msg_send![cookie, expiresDate];
            let end = end.map(|end| -> f64 { msg_send![&*end, timeIntervalSince1970] });
            json!({
                "name": text(msg_send![cookie, name]),
                "value": text(msg_send![cookie, value]),
                "domain": text(msg_send![cookie, domain]),
                "path": text(msg_send![cookie, path]),
                "secure": secure,
                "httpOnly": http_only,
                "sameSite": if matches!(&*same_site, "lax" | "strict") { &same_site } else { "unspecified" },
                "expirationDate": end.map(|end| end.max(0.0) as u64),
            })
        }
    }
}

impl Browser {
    /// `openLocalSignIn`: for a tab of the open joined server only.
    pub(super) async fn open_local_sign_in(&self, tab_id: &str, address: &str) -> AppResult<Value> {
        let unsupported = || AppError::text("error.backend.browserSignInUnsupported", &[]);
        let joined = self.shared.joined.get().ok_or_else(unsupported)?;
        let server = joined.server().await.ok_or_else(unsupported)?;
        if !joined.browser().supports(&server, sign_in::SIGN_IN) {
            return Err(unsupported());
        }
        let signed_in = self.sign_in.open(self.app(), &server, tab_id, address).await?;
        Ok(json!({ "signedIn": signed_in }))
    }

    /// `finishLocalSignIn`: sends the sign-in to the tab, or forgets it.
    pub(super) async fn finish_local_sign_in(&self, send: bool, check: bool) -> AppResult<Value> {
        let (Some(joined), Some(pending), true) = (self.shared.joined.get(), self.sign_in.pending(), send) else {
            self.sign_in.discard(None);
            return Ok(Value::Null);
        };
        let brought = pending.collect().await?;
        if brought.is_empty() {
            return Ok(json!({ "cookies": 0, "signedIn": false }));
        }
        let sent = joined.browser().import_sign_in(&pending.server_id, &pending.tab_id, &brought, check).await;
        let (cookies, signed_in) = sent.map_err(app_error)?;
        if signed_in {
            self.sign_in.discard(Some(pending.number));
        }
        Ok(json!({ "cookies": cookies, "signedIn": signed_in }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(names: &[&str]) -> HashSet<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn a_site_is_signed_in_when_it_leaves_its_sign_in_page_with_a_new_cookie() {
        let mut seen = Seen::default();
        assert!(!seen.signed_in(false, set(&["sid=1"])), "no sign-in page was there yet");
        assert!(!seen.signed_in(true, set(&["sid=1"])));
        assert!(!seen.signed_in(true, set(&["sid=1", "sid=2"])), "the page after the password asks for a code");
        assert!(seen.signed_in(false, set(&["sid=2"])));
        assert!(!seen.signed_in(false, set(&["sid=2"])), "the host refused these cookies; only new ones count");
        assert!(seen.signed_in(false, set(&["sid=3"])));
        let mut left = Seen::default();
        assert!(!left.signed_in(true, set(&["sid=1"])) && !left.signed_in(false, set(&["sid=1"])) && !left.signed_in(false, set(&[])));
    }

    #[test]
    fn only_a_hidden_cookie_of_the_site_tells_of_a_sign_in() {
        let cookie = |name: &str, domain: &str, http_only: bool| {
            json!({ "name": name, "domain": domain, "path": "/", "value": "1", "httpOnly": http_only })
        };
        let cookies = [cookie("sid", ".a.test", true), cookie("theme", ".a.test", false), cookie("ad", ".b.test", true)];
        assert_eq!(sign_in_cookies(&cookies, "www.a.test"), set(&[r#"["sid",".a.test","/","1"]"#]));
    }

    /// macOS keeps plain `http://` pages out of the web views of an app without this key.
    #[test]
    fn the_window_of_a_mac_opens_a_site_without_a_secure_connection() {
        let key = include_str!("../../Info.plist").split_once("<key>NSAllowsArbitraryLoadsInWebContent</key>");
        assert!(key.is_some_and(|(_, value)| value.trim_start().starts_with("<true/>")));
    }

    #[test]
    fn a_page_opens_web_addresses_only() {
        for url in ["https://a.test/", "http://127.0.0.1:8080/login", "about:blank", "about:srcdoc", "blob:https://a.test/1", "data:text/html,a"] {
            assert!(opens(&Url::parse(url).unwrap()), "{url}");
        }
        for url in ["tauri://localhost/", "http://tauri.localhost/", "http://ipc.localhost/x", "file:///etc/hosts", "mailto:a@b.test", "codebot://join"] {
            assert!(!opens(&Url::parse(url).unwrap()), "{url}");
        }
    }

    #[test]
    fn a_cookie_of_windows_and_linux_has_the_form_of_the_host() {
        let read = |text: &'static str| cookie(&Cookie::parse(text).unwrap());
        assert_eq!(
            read("sid=1; Domain=.a.test; Path=/x; Secure; HttpOnly; SameSite=None"),
            json!({
                "name": "sid", "value": "1", "domain": ".a.test", "path": "/x", "secure": true, "httpOnly": true,
                "sameSite": "no_restriction", "expirationDate": null,
            })
        );
        for (text, domain) in [("__Host-a=1; Domain=a.test", "a.test"), ("a=1; Domain=localhost", "localhost"), ("a=1; Domain=127.0.0.1", "127.0.0.1")] {
            assert_eq!(read(text)["domain"], domain);
        }
        assert_eq!(read("a=1; Domain=a.test; SameSite=None")["sameSite"], "unspecified", "a browser refuses it without Secure");
        assert_eq!(read("a=1; Domain=a.test; Expires=Fri, 01 Jan 2100 00:00:00 GMT")["expirationDate"], 4_102_444_800_u64);
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[allow(unsafe_code)]
    fn a_cookie_of_the_mac_keeps_whether_it_is_only_for_its_host() {
        use objc2::msg_send;
        use objc2::rc::Retained;
        use objc2::runtime::{AnyClass, AnyObject};
        use objc2_foundation::{NSArray, NSDictionary, NSString, NSURL};

        let read = |header: &str| {
            let headers = NSDictionary::from_slices(&[&*NSString::from_str("Set-Cookie")], &[&*NSString::from_str(header)]);
            let url = NSURL::URLWithString(&NSString::from_str("https://www.a.test/")).unwrap();
            let class = AnyClass::get(c"NSHTTPCookie").unwrap();
            let cookies: Retained<NSArray<AnyObject>> =
                unsafe { msg_send![class, cookiesWithResponseHeaderFields: &*headers, forURL: &*url] };
            macos::cookie(&cookies.objectAtIndex(0))
        };
        assert_eq!(
            read("sid=1; Domain=a.test; Path=/; Secure; HttpOnly; SameSite=Lax"),
            json!({
                "name": "sid", "value": "1", "domain": ".a.test", "path": "/", "secure": true, "httpOnly": true,
                "sameSite": "lax", "expirationDate": null,
            })
        );
        assert_eq!(read("sid=1; Path=/")["domain"], "www.a.test");
        assert!(read("sid=1; Max-Age=3600")["expirationDate"].as_u64().is_some_and(|end| end > 1_700_000_000));
        assert!(macos::safari().ends_with(" Safari/605.1.15"));
    }
}
