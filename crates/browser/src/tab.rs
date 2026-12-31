//! Browser process, tab lifecycle, navigation waits, dialogs, downloads and the tab operations.
//!
//! One `Browser` owns: the child process, one CDP connection, one event pump task (all tab, dialog
//! and download bookkeeping) and a cancellation token. `close()` stops them in that order and kills
//! the process tree. `Tab` is a cheap handle over one attached target session.
use crate::{
    Res, actions,
    cdp::{Cdp, Event},
    err,
    input::{self, Button, Jitter, Point, Sess},
    launch::{self, LaunchOpts, Launched},
    scrub::PageSecrets,
    settle, signin,
    snapshot::{self, Capture, Snapshot, TargetRecord},
    typing,
    target::{ResolveOpts, Resolved, Target, assert_before, current_deadline},
};
use base64::Engine;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    sync::{broadcast, watch},
    task::{JoinHandle, JoinSet},
};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum DialogPolicy {
    /// Keep the dialog open until `handle_dialog` is called.
    #[default]
    Manual,
    Accept,
    Dismiss,
}

pub struct BrowserOpts {
    pub exe: PathBuf,
    pub profile: PathBuf,
    pub launch: LaunchOpts,
    /// Where downloads are saved; None leaves Chrome's default (downloads denied in headless profiles).
    pub download_dir: Option<PathBuf>,
    pub dialog_policy: DialogPolicy,
    /// Answer the proxy's sign-in (`Fetch.authRequired`, source Proxy) with this user and password.
    pub proxy_sign_in: Option<(String, String)>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TabInfo {
    pub target_id: String,
    pub url: String,
    pub title: String,
    pub opener_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DialogInfo {
    pub kind: String,
    pub message: String,
    pub default_prompt: String,
    pub url: String,
    pub has_browser_handler: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Download {
    pub guid: String,
    pub frame_id: String,
    pub url: String,
    pub suggested_filename: String,
    pub state: String,
    pub received: f64,
    pub total: f64,
    pub path: Option<PathBuf>,
}

#[derive(Clone, Debug)]
pub enum BrowserEvent {
    TabCreated(TabInfo),
    TabUpdated(TabInfo),
    TabClosed {
        target_id: String,
    },
    TabCrashed {
        target_id: String,
    },
    /// The main frame loaded a new document (not a change inside the same document).
    TabNavigated {
        target_id: String,
    },
    DialogOpened {
        target_id: String,
        dialog: DialogInfo,
    },
    DialogClosed {
        target_id: String,
        accepted: bool,
    },
    Download(Download),
    /// The cursor under the pointer of a watching viewer changed (CSS cursor name; `hand` is not used: `pointer` = the hand).
    Cursor {
        target_id: String,
        cursor: String,
    },
    /// The secret-submit guard refused a document request whose address carried a typed secret (the secret is not in the event).
    SecretBlocked {
        target_id: String,
    },
    /// The main document of the tab asked for a site sign-in (HTTP Basic or Digest) that nobody answered yet; it was cancelled
    /// and the site's own page is shown. Sent after that page's `TabNavigated`. Answer with `Tab::answer_http_sign_in`, then reload.
    HttpSignIn {
        target_id: String,
        challenge: signin::SiteChallenge,
    },
    FileChooser {
        target_id: String,
        /// The remote view whose input opened it; `None`: the app's own pane.
        view: Option<u64>,
        session: String,
        input: String,
        multiple: bool,
        folder: bool,
        accept: String,
    },
    Exited,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitUntil {
    Commit,
    DomContentLoaded,
    Load,
    NetworkIdle,
}

impl WaitUntil {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "commit" => Self::Commit,
            "domcontentloaded" => Self::DomContentLoaded,
            "load" => Self::Load,
            "networkidle" => Self::NetworkIdle,
            _ => return None,
        })
    }
}

/// An out-of-process iframe target attached through `Target.setAutoAttach`.
#[derive(Clone, Debug)]
pub(crate) struct Child {
    pub target_id: String,
    pub session: String,
    pub url: String,
}

pub(crate) struct TabState {
    target_id: String,
    session: String,
    alive: std::sync::atomic::AtomicBool,
    /// `leave_silent` ends the process of the page now, so its end is not a crash.
    ending: std::sync::atomic::AtomicBool,
    /// The process of the page ended through `leave_silent`; the next document starts a new one.
    ended: std::sync::atomic::AtomicBool,
    /// One `leave_silent` at a time: a second `Page.crash` would end the next page.
    leaving: tokio::sync::Mutex<()>,
    dialog: watch::Sender<Option<DialogInfo>>,
    inputs: watch::Sender<usize>,
    token: CancellationToken,
    targets: Mutex<HashMap<String, TargetRecord>>,
    revision: AtomicU64,
    /// Last pointer position and the session it was sent to (`None` = the page itself).
    pointer: Mutex<Option<(Point, Option<String>)>>,
    /// Frames in other processes attached to this tab (TS `#targetSessions`), in attach order.
    children: Mutex<Vec<Child>>,
    scrub: Mutex<crate::scrub::CardValueScrub>,
    /// Pointer button held by the pane (user view).
    view_button: Mutex<Option<Button>>,
    /// The last press of a person and the remote view that sent it (`None`: the app's own pane).
    pressed: Mutex<Option<(Instant, Option<u64>)>>,
    menu_world: Mutex<Option<crate::pane::World>>,
    chooser_sessions: Mutex<Vec<String>>,
    /// `performance.timeOrigin` of documents that already had their empty-page wait / busy timeout.
    empty_waited: Mutex<Option<f64>>,
    settle_timed_out: Mutex<Option<f64>>,
    /// Main-frame navigations seen (TS `#navigationGeneration`).
    nav: AtomicU64,
    /// Secrets whose appearance in the address of a document request must stop the request (`guard_start`).
    guard: Mutex<Option<NavigationGuard>>,
    /// The size last set with `set_viewport` (width, height, scale); `None` = the browser window's own size.
    viewport: Mutex<Option<(u32, u32, f64)>>,
    /// A remote viewer wants the cursor shape under the pointer (`cursor` events from pane pointer input).
    cursor_watch: std::sync::atomic::AtomicBool,
    kept_visible: std::sync::atomic::AtomicBool,
    last_cursor: Mutex<String>,
    /// What the person typed for a site's HTTP sign-in; used by the next challenge of that origin and realm, then gone.
    site_answer: Mutex<Option<signin::SiteAnswer>>,
    /// A cancelled site sign-in, reported when its page has loaded.
    site_challenge: Mutex<Option<signin::SiteChallenge>>,
    /// The tab itself already pauses document requests for a sign-in (`Inner::fetch_baseline`), so the secret guard needs
    /// `Fetch` only for the frames in other processes and must never turn the tab's own `Fetch` off.
    baseline_fetch: bool,
}

/// Ends the input when nobody waits for it any more, but not an input that waits for a dialog of the page.
struct InputTask {
    task: JoinHandle<Res<()>>,
    tab: Arc<TabState>,
}

impl Drop for InputTask {
    fn drop(&mut self) {
        if self.tab.dialog.borrow().is_none() {
            self.task.abort();
        }
    }
}

struct RunningInput(Arc<TabState>);

async fn until(end: Option<Instant>) {
    match end {
        Some(end) => tokio::time::sleep_until(end.into()).await,
        None => std::future::pending().await,
    }
}

impl RunningInput {
    fn start(tab: &Arc<TabState>) -> RunningInput {
        tab.inputs.send_modify(|count| *count += 1);
        RunningInput(tab.clone())
    }
}

impl Drop for RunningInput {
    fn drop(&mut self) {
        self.0.inputs.send_modify(|count| *count = count.saturating_sub(1));
    }
}

fn is_gone_document(message: &str) -> bool {
    snapshot::is_gone(message) || is_transient_page_swap(message) || message.contains("No frame for given id found")
}

/// Chrome errors that only mean "the page is between two documents": the caller asks again.
pub(crate) fn is_transient_page_swap(message: &str) -> bool {
    ["Not attached to an active page", "Cannot find context with specified id", "Execution context was destroyed", "Inspected target navigated or closed"]
        .iter()
        .any(|text| message.contains(text))
}

#[cfg(test)]
mod transient_tests {
    use super::is_transient_page_swap;

    #[test]
    fn only_page_swap_errors_are_transient() {
        assert!(is_transient_page_swap("Not attached to an active page"));
        assert!(is_transient_page_swap("cdp error -32000: Cannot find context with specified id"));
        assert!(!is_transient_page_swap("Browser wait condition timed out."));
        assert!(!is_transient_page_swap("Browser tab was closed."));
    }

    #[test]
    fn url_carries_secret_like_the_ts_check() {
        use super::url_carries_secret;
        let secret = "test-password-123";
        assert!(url_carries_secret("https://a.test/?pw=test-password-123", secret));
        // Encoded, with a plus for a space, and as a query value.
        assert!(url_carries_secret("https://a.test/?pw=test%2Dpassword%2D123", secret));
        assert!(url_carries_secret("https://a.test/?q=my+pass+word", "my pass word"));
        assert!(url_carries_secret("https://a.test/?q=x&pw=%74est-password-123&z", secret));
        assert!(!url_carries_secret("https://a.test/?pw=other", secret));
        assert!(!url_carries_secret("https://a.test/%zz", secret));
        assert!(!url_carries_secret("https://a.test/?pw=test-password-123", ""));
    }
}

/// Options of `Tab::node_call_with`.
#[derive(Default, Clone, Copy)]
pub struct NodeCallOptions<'a> {
    pub focus: bool,
    pub insert_text: Option<&'a str>,
    pub frame_world: bool,
    pub through: Option<&'a str>,
}

/// TS `will-frame-navigate` leak guard of a secure submit: documents whose address carries a typed secret are refused.
struct NavigationGuard {
    secrets: Vec<String>,
    leaked: bool,
    /// The sign-in handler already paused every request, so the guard must not turn `Fetch` off at the end.
    keep_fetch: bool,
}

/// TS `urlCarriesSecret`: the secret in the address itself, in its decoded form, or in a query value.
pub fn url_carries_secret(url: &str, secret: &str) -> bool {
    if secret.is_empty() {
        return false;
    }
    if url.contains(secret) {
        return true;
    }
    if percent_decode(&url.replace('+', " "), true).is_some_and(|decoded| decoded.contains(secret)) {
        return true;
    }
    let query = url.split_once('?').map(|(_, q)| q).unwrap_or("");
    let query = query.split('#').next().unwrap_or("");
    query.split('&').any(|pair| {
        let value = pair.split_once('=').map(|(_, v)| v).unwrap_or("");
        percent_decode(&value.replace('+', " "), false).is_some_and(|v| v.contains(secret))
    })
}

/// `decodeURIComponent` (strict: a bad sequence gives `None`) or the lenient form of `URLSearchParams` (bad sequences stay).
fn percent_decode(text: &str, strict: bool) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = bytes.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok());
            match hex {
                Some(b) => {
                    out.push(b);
                    i += 3;
                    continue;
                }
                None if strict => return None,
                None => {}
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    if strict {
        String::from_utf8(out).ok()
    } else {
        Some(String::from_utf8_lossy(&out).into_owned())
    }
}

impl Inner {
    /// `Fetch.enable` parameters every tab gets when a sign-in is answered through `Fetch` (a proxy's, or a site's); `None` =
    /// requests are not paused at all. A proxy needs every request (its challenge can come for any); a site's challenge
    /// only for a document. Every paused request is continued by the pump (or refused by the secret guard).
    fn fetch_baseline(&self) -> Option<Value> {
        if self.proxy_sign_in.is_some() {
            Some(json!({"handleAuthRequests": true, "patterns": [{"urlPattern": "*"}]}))
        } else if self.site_sign_in.load(Ordering::Relaxed) {
            Some(json!({"handleAuthRequests": true, "patterns": [{"urlPattern": "*", "resourceType": "Document", "requestStage": "Request"}]}))
        } else {
            None
        }
    }
}

struct Inner {
    pid: Option<u32>,
    cdp: Cdp,
    child: tokio::sync::Mutex<Option<Launched>>,
    token: CancellationToken,
    pump: Mutex<Option<JoinHandle<()>>>,
    tabs: Mutex<HashMap<String, TabInfo>>,
    by_session: Mutex<HashMap<String, Arc<TabState>>>,
    downloads: Mutex<HashMap<String, Download>>,
    events: broadcast::Sender<BrowserEvent>,
    revision: AtomicU64,
    policy: DialogPolicy,
    download_dir: Option<PathBuf>,
    /// Only with `LaunchOpts::debug_port` (developer tools).
    ws_url: Option<String>,
    proxy_sign_in: Option<(String, String)>,
    proxy_sign_in_refused: std::sync::atomic::AtomicBool,
    /// Sign-in answers per session and request id (a proxy that keeps refusing gets `PROXY_SIGN_IN_ANSWERS` tries).
    auth_answers: Mutex<HashMap<String, u32>>,
    /// Tabs attached from now on answer the sign-in of sites (`Fetch.authRequired`, see `signin`): off until `enable_site_sign_in`.
    site_sign_in: std::sync::atomic::AtomicBool,
    /// Commands sent to every tab right after it is attached (user agent override, location shim): `(method, params)`.
    attach_commands: Mutex<Vec<(String, Value)>>,
}

/// Chrome reports navigations (`Target.targetInfoChanged`, when the title is still the address) but sends no event when
/// a page's title is set. So the host reads the title when the page has loaded (`refresh_infos`), and an observer in an
/// isolated world of each tab's top frame (invisible to the page; not in frames) calls `TITLE_BINDING` with every later
/// change of `document.title`. Nothing runs while nothing changes. The world is the automation world of the snapshots
/// and actions, so a tab has one extra script context, not two.
const TITLE_WORLD: &str = crate::snapshot::WORLD;
const TITLE_BINDING: &str = "codebotTitleChanged";
const TITLE_SCRIPT: &str = r#"(() => {
  const send = globalThis.codebotTitleChanged;
  if (typeof send !== 'function' || globalThis.__codebotTitleWatch) return;
  globalThis.__codebotTitleWatch = true;
  const deep = { subtree: true, childList: true, characterData: true };
  const watched = new WeakSet();
  // Null: the first update sends the title as it is then, so a title set before the observer started is not missed
  // (an empty one makes the host read the address-title from the browser).
  let last = null;
  const observer = new MutationObserver(() => update());
  const watch = (node, options) => {
    if (node && !watched.has(node)) { watched.add(node); observer.observe(node, options); }
  };
  // The head, also one the page adds or replaces later; only the head, so changes in the body cost nothing.
  const update = () => {
    watch(document.documentElement, { childList: true });
    watch(document.head, deep);
    const now = document.title;
    if (now !== last) { last = now; send(now); }
  };
  // A title element the parser put outside the head (rare) is watched once the document is parsed.
  const parsed = () => {
    const title = document.querySelector('title');
    if (title && !(document.head && document.head.contains(title))) watch(title, deep);
    update();
  };
  observer.observe(document, { childList: true });
  update();
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', parsed, { once: true });
  else parsed();
})()"#;

const TITLE_READS: usize = 8;
const PAGE_START_WAIT: Duration = Duration::from_secs(1);
const PAGE_ANSWER_WAIT: Duration = Duration::from_secs(2);
const PAGE_ANSWER_RETRY: Duration = Duration::from_millis(100);
const SILENT_PAGE_END: Duration = Duration::from_secs(5);
/// How long an input may go on after the deadline of its action.
const INPUT_GRACE: Duration = Duration::from_millis(250);
/// TS `runTabAction`: the end of the text of an action whose input was sent, but not taken in time.
pub const INPUT_LATE: &str = "timed out after its input reached the page.";

/// Chrome keeps at most this many characters of a title (`content::kMaxTitleChars`).
const MAX_TITLE_CHARS: usize = 4 * 1024;

/// Most documents (page + frame processes) one snapshot reads, like TS `MAX_SNAPSHOT_FRAMES`.
const MAX_SNAPSHOT_FRAMES: usize = 12;
const MAX_COVERED_FRAMES: usize = 64;
const SECRET_READ_LIMIT: Duration = Duration::from_secs(3);
const SECRET_READ_RETRY: Duration = Duration::from_millis(50);

/// Cursor shape under a point (a page cannot be asked for the browser's cursor, so the CSS `cursor` of the element there
/// is read; `auto` follows the browser rule for text and editable fields).
const CURSOR_SCRIPT: &str = r#"function(x, y) {
  let el = document.elementFromPoint(x, y);
  for (let depth = 0; el && depth < 8; depth++) {
    let inner = null;
    if (el.shadowRoot) inner = el.shadowRoot.elementFromPoint(x, y);
    else if (el.localName === 'iframe' || el.localName === 'frame') {
      try {
        const box = el.getBoundingClientRect();
        const doc = el.contentDocument;
        if (doc) { x -= box.left; y -= box.top; inner = doc.elementFromPoint(x, y); }
      } catch {}
    }
    if (!inner || inner === el) break;
    el = inner;
  }
  if (!el) return 'default';
  const style = getComputedStyle(el);
  const names = String(style.cursor || 'auto').split(',').map((part) => part.trim()).filter((part) => !part.startsWith('url('));
  const name = names.at(-1) || 'auto';
  if (name !== 'auto') return name;
  const editable = el.isContentEditable || el.localName === 'textarea' || (el.localName === 'input' && !['button', 'submit', 'reset', 'checkbox', 'radio', 'range', 'color', 'file', 'image'].includes(el.type));
  if (editable) return 'text';
  const text = [...el.childNodes].some((node) => node.nodeType === Node.TEXT_NODE && node.data.trim() !== '');
  return text && style.userSelect !== 'none' ? 'text' : 'default';
}"#;

const CLICK_SCRIPT: &str = include_str!("click_script.js");
const ELEMENT_SCRIPT: &str = include_str!("element_script.js");
const LIST_SCRIPT: &str = include_str!("list_script.js");
const MENU_SCRIPT: &str = include_str!("menu_script.js");
const PAGE_WAIT: Duration = Duration::from_millis(500);
const CHOOSER_AFTER_PRESS: Duration = Duration::from_secs(5);

/// TS `stepText`: whitespace collapsed, at most 80 characters (UTF-16 units) with an ellipsis.
fn step_text(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if crate::text::utf16_len(&line) > 80 { format!("{}\u{2026}", crate::text::slice16(&line, 79)) } else { line }
}

const DOM_QUIET_SCRIPT: &str = include_str!("dom_quiet.js");

/// URL fragment that marks a tab as internal (see `open_hidden_tab`).
pub const HIDDEN_TAB_MARK: &str = "#codebot-internal";

/// Same cap as `PROXY_SIGN_IN_ANSWERS` in browser-host.ts.
const PROXY_SIGN_IN_ANSWERS: u32 = 8;

impl Drop for Inner {
    fn drop(&mut self) {
        self.token.cancel();
        if let Some(h) = self.pump.lock().unwrap().take() {
            h.abort();
        }
    }
}

#[derive(Clone)]
pub struct Browser {
    inner: Arc<Inner>,
}

fn tab_info(v: &Value) -> TabInfo {
    TabInfo {
        target_id: v["targetId"].as_str().unwrap_or("").into(),
        url: v["url"].as_str().unwrap_or("").into(),
        title: v["title"].as_str().unwrap_or("").into(),
        opener_id: v["openerId"]
            .as_str()
            .filter(|x| !x.is_empty())
            .map(Into::into),
    }
}

impl Browser {
    pub async fn launch(o: BrowserOpts) -> Res<Browser> {
        let l = launch::launch(&o.exe, &o.profile, &o.launch).await?;
        let cdp = l.cdp.clone();
        let ws_url = l.ws_url.clone();
        let pid = l.child.id();
        let (events, _) = broadcast::channel(1024);
        let inner = Arc::new(Inner {
            pid,
            cdp: cdp.clone(),
            child: tokio::sync::Mutex::new(Some(l)),
            token: CancellationToken::new(),
            pump: Mutex::new(None),
            tabs: Mutex::default(),
            by_session: Mutex::default(),
            downloads: Mutex::default(),
            events,
            revision: AtomicU64::new(0),
            policy: o.dialog_policy,
            download_dir: o.download_dir.clone(),
            ws_url: ws_url.clone(),
            proxy_sign_in: o.proxy_sign_in.clone(),
            proxy_sign_in_refused: std::sync::atomic::AtomicBool::new(false),
            auth_answers: Mutex::default(),
            site_sign_in: false.into(),
            attach_commands: Mutex::default(),
        });
        let rx = cdp.subscribe();
        let b = Browser { inner };
        let pump = tokio::spawn(pump(Arc::downgrade(&b.inner), rx, b.inner.token.clone()));
        *b.inner.pump.lock().unwrap() = Some(pump);
        cdp.send("Target.setDiscoverTargets", json!({"discover": true}), None)
            .await?;
        if let Some(dir) = &o.download_dir {
            std::fs::create_dir_all(dir)?;
            cdp.send(
                "Browser.setDownloadBehavior",
                json!({"behavior": "allow", "downloadPath": dir, "eventsEnabled": true}),
                None,
            )
            .await?;
        }
        Ok(b)
    }

    /// Run `method(params)` on every tab attached from now on (and `attach` waits for it). Failures are ignored: a page
    /// type that refuses a command must still be usable.
    pub fn add_attach_command(&self, method: &str, params: Value) {
        self.inner.attach_commands.lock().unwrap().push((method.to_string(), params));
    }

    /// From now on tabs answer the HTTP sign-in (Basic, Digest) of sites: a challenge of the main document is cancelled and
    /// reported (`BrowserEvent::HttpSignIn`) unless `Tab::answer_http_sign_in` stored an answer for it. Costs one round trip
    /// to this process for each document request, so it is off until asked for.
    pub fn enable_site_sign_in(&self) {
        self.inner.site_sign_in.store(true, Ordering::Relaxed);
    }

    pub fn take_proxy_sign_in_refusal(&self) -> bool {
        self.inner.proxy_sign_in_refused.swap(false, Ordering::Relaxed)
    }

    /// The target id of an attached tab session.
    pub fn target_of_session(&self, session: &str) -> Option<String> {
        self.inner.by_session.lock().unwrap().get(session).map(|s| s.target_id.clone())
    }

    /// Browser-level DevTools WebSocket URL for a second client (the TS reference tools): only when the browser was
    /// launched with `LaunchOpts::debug_port`; the app's browser has no port.
    pub fn cdp_ws_url(&self) -> Option<String> {
        self.inner.ws_url.clone()
    }

    /// Both handles are the same browser (not two launches).
    pub fn same(&self, other: &Browser) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    /// The process id of the browser (the leader of its process group on Unix).
    pub fn pid(&self) -> Option<u32> {
        self.inner.pid
    }

    /// Resolves when the DevTools connection is gone: the browser ended (closed, crashed or killed).
    pub async fn gone(&self) {
        self.inner.cdp.wait_closed().await;
    }

    /// True once the DevTools connection is gone.
    pub fn is_gone(&self) -> bool {
        self.inner.cdp.is_closed()
    }

    pub fn events(&self) -> broadcast::Receiver<BrowserEvent> {
        self.inner.events.subscribe()
    }

    pub fn cdp(&self) -> &Cdp {
        &self.inner.cdp
    }

    pub async fn version(&self) -> Res<Value> {
        self.inner
            .cdp
            .send("Browser.getVersion", json!({}), None)
            .await
    }

    /// Page targets the browser knows about (including popups and tabs not attached yet).
    pub fn tabs(&self) -> Vec<TabInfo> {
        let mut v: Vec<_> = self.inner.tabs.lock().unwrap().values().cloned().collect();
        v.sort_by(|a, b| a.target_id.cmp(&b.target_id));
        v
    }

    /// Stop a running download (the file is dropped by Chrome). The `canceled` event follows.
    pub async fn cancel_download(&self, guid: &str) -> Res<()> {
        self.inner.cdp.send("Browser.cancelDownload", json!({"guid": guid}), None).await?;
        Ok(())
    }

    pub fn downloads(&self) -> Vec<Download> {
        self.inner
            .downloads
            .lock()
            .unwrap()
            .values()
            .cloned()
            .collect()
    }

    pub async fn wait_download(&self, timeout: Duration) -> Res<Download> {
        let mut rx = self.events();
        if let Some(d) = self
            .downloads()
            .into_iter()
            .find(|d| d.state == "completed")
        {
            return Ok(d);
        }
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            match tokio::time::timeout_at(deadline, rx.recv()).await {
                Ok(Ok(BrowserEvent::Download(d)))
                    if d.state == "completed" || d.state == "canceled" =>
                {
                    return Ok(d);
                }
                Ok(Ok(_)) | Ok(Err(broadcast::error::RecvError::Lagged(_))) => {}
                Ok(Err(_)) => return err("browser closed"),
                Err(_) => return err("download timeout"),
            }
        }
    }

    /// A tab for the app's own use (the recorder's encoder page): not listed, no tab events.
    pub async fn open_hidden_tab(&self) -> Res<Tab> {
        let t = self
            .inner
            .cdp
            .send(
                "Target.createTarget",
                json!({"url": format!("about:blank{HIDDEN_TAB_MARK}"), "newWindow": true, "background": true}),
                None,
            )
            .await?;
        self.attach(t["targetId"].as_str().unwrap_or("")).await
    }

    /// A new private browser context (`Target.createBrowserContext`): no cookies or storage of other tabs, nothing kept.
    pub async fn create_private_context(&self) -> Res<String> {
        let c = self.inner.cdp.send("Target.createBrowserContext", json!({"disposeOnDetach": false}), None).await?;
        match c["browserContextId"].as_str() {
            Some(id) if !id.is_empty() => Ok(id.to_string()),
            _ => err("The browser did not make a private context."),
        }
    }

    /// Close a private browser context and its pages, and delete its data.
    pub async fn dispose_context(&self, context_id: &str) -> Res<()> {
        self.inner.cdp.send("Target.disposeBrowserContext", json!({"browserContextId": context_id}), None).await?;
        Ok(())
    }

    /// Open a new tab and wait for the page to load (about:blank returns at once).
    pub async fn open_tab(&self, url: &str) -> Res<Tab> {
        self.open_tab_in(url, None).await
    }

    /// `open_tab` in a browser context (`create_private_context`); `None` is the default context.
    pub async fn open_tab_in(&self, url: &str, context_id: Option<&str>) -> Res<Tab> {
        let mut params = json!({"url": "about:blank", "newWindow": true});
        if let Some(context_id) = context_id {
            params["browserContextId"] = json!(context_id);
        }
        let t = self
            .inner
            .cdp
            .send(
                "Target.createTarget",
                params,
                None,
            )
            .await?;
        let id = t["targetId"].as_str().unwrap_or("").to_string();
        let tab = self.attach(&id).await?;
        if url != "about:blank" && !url.is_empty() {
            tab.navigate(url, WaitUntil::Load, Duration::from_secs(30))
                .await?;
        }
        Ok(tab)
    }

    /// Attach to an existing page target (for tabs opened by the page, or after a restart).
    pub async fn attach(&self, target_id: &str) -> Res<Tab> {
        if let Some(st) = self
            .inner
            .by_session
            .lock()
            .unwrap()
            .values()
            .find(|s| s.target_id == target_id)
            .cloned()
        {
            return Ok(Tab {
                b: self.clone(),
                st,
            });
        }
        let a = self
            .inner
            .cdp
            .send(
                "Target.attachToTarget",
                json!({"targetId": target_id, "flatten": true}),
                None,
            )
            .await?;
        let session = a["sessionId"].as_str().unwrap_or("").to_string();
        let (dialog, _) = watch::channel(None);
        let st = Arc::new(TabState {
            target_id: target_id.into(),
            session: session.clone(),
            alive: true.into(),
            ending: false.into(),
            ended: false.into(),
            leaving: Default::default(),
            dialog,
            inputs: watch::channel(0).0,
            token: self.inner.token.child_token(),
            targets: Mutex::default(),
            revision: AtomicU64::new(0),
            pointer: Mutex::new(None),
            children: Mutex::default(),
            scrub: Mutex::default(),
            view_button: Mutex::new(None),
            pressed: Mutex::new(None),
            menu_world: Mutex::new(None),
            chooser_sessions: Mutex::default(),
            empty_waited: Mutex::new(None),
            settle_timed_out: Mutex::new(None),
            nav: AtomicU64::new(0),
            guard: Mutex::new(None),
            viewport: Mutex::new(None),
            cursor_watch: false.into(),
            kept_visible: false.into(),
            last_cursor: Mutex::new(String::new()),
            site_answer: Mutex::new(None),
            site_challenge: Mutex::new(None),
            baseline_fetch: self.inner.fetch_baseline().is_some(),
        });
        self.inner
            .by_session
            .lock()
            .unwrap()
            .insert(session.clone(), st.clone());
        let c = &self.inner.cdp;
        let s = Some(session.as_str());
        c.send("Page.enable", json!({}), s).await?;
        // Before `Runtime.enable` (which reports the page's context, see `watch_title`): only the title world gets it.
        // Not fatal: without it the title is still read at each load.
        let _ = c.send("Runtime.addBinding", json!({"name": TITLE_BINDING, "executionContextName": TITLE_WORLD}), s).await;
        c.send("Runtime.enable", json!({}), s).await?;
        c.send(
            "Page.setLifecycleEventsEnabled",
            json!({"enabled": true}),
            s,
        )
        .await?;
        // Frames in other processes (cross-origin iframes) attach as flattened child sessions.
        if let Err(e) = c
            .send(
                "Target.setAutoAttach",
                json!({"autoAttach": true, "waitForDebuggerOnStart": false, "flatten": true,
                       "filter": [{"type": "iframe", "exclude": false}]}),
                s,
            )
            .await
        {
            eprintln!("browser: frames in other processes are not available: {e}");
        }
        let extra = self.inner.attach_commands.lock().unwrap().clone();
        for (method, params) in extra {
            if let Err(e) = c.send(&method, params, s).await {
                eprintln!("browser: {method} failed on a new tab: {e}");
            }
        }
        if let Some(params) = self.inner.fetch_baseline() {
            c.send("Fetch.enable", params, s).await?;
        }
        let tab = Tab {
            b: self.clone(),
            st,
        };
        if let Err(e) = tab.keep_visible(true).await {
            eprintln!("browser: a new tab is not kept visible: {e}");
        }
        Ok(tab)
    }

    /// Stop everything in order: pump, browser (polite), process tree.
    pub async fn close(&self) {
        let i = &self.inner;
        i.token.cancel();
        let h = i.pump.lock().unwrap().take();
        if let Some(h) = h {
            h.abort();
        }
        let _ = i
            .cdp
            .send_timeout("Browser.close", json!({}), None, Duration::from_secs(3))
            .await;
        let mut guard = i.child.lock().await;
        if let Some(mut l) = guard.take() {
            if tokio::time::timeout(Duration::from_secs(5), l.child.wait())
                .await
                .is_err()
            {
                launch::kill_launched(&mut l).await;
            } else {
                // children of an exited parent: make sure none stay behind
                launch::kill_launched(&mut l).await;
            }
        }
        i.cdp.close();
        let _ = i.events.send(BrowserEvent::Exited);
    }
}

/// Read the address and title of `target` from the browser (`Target.getTargetInfo`) and report a change (`TabUpdated`).
/// A read that a navigation or a newer title overtook is made again.
async fn refresh_infos(inner: std::sync::Weak<Inner>, target: String) {
    for _ in 0..TITLE_READS {
        let Some(i) = inner.upgrade() else { return };
        let Some(before) = i.tabs.lock().unwrap().get(&target).cloned() else { return };
        let cdp = i.cdp.clone();
        drop(i);
        let Ok(read) = cdp.send("Target.getTargetInfo", json!({"targetId": target}), None).await else { return };
        let info = tab_info(&read["targetInfo"]);
        let Some(i) = inner.upgrade() else { return };
        let changed = {
            let mut tabs = i.tabs.lock().unwrap();
            let Some(known) = tabs.get_mut(&target) else { return };
            if (&known.url, &known.title) != (&before.url, &before.title) {
                continue;
            }
            if (&known.url, &known.title) == (&info.url, &info.title) {
                return;
            }
            known.url = info.url;
            known.title = info.title;
            known.clone()
        };
        let _ = i.events.send(BrowserEvent::TabUpdated(changed));
        return;
    }
}

/// The page of `target` set its title to `title` (`TITLE_BINDING`). An empty title shows as Chrome shows it (the
/// address), which only the browser knows: read it there.
fn title_from_page(inner: &Arc<Inner>, target: String, title: &str) -> Option<String> {
    if title.is_empty() {
        return Some(target);
    }
    let title: String = title.chars().take(MAX_TITLE_CHARS).collect();
    let changed = {
        let mut tabs = inner.tabs.lock().unwrap();
        let known = tabs.get_mut(&target)?;
        if known.title == title {
            return None;
        }
        known.title = title;
        known.clone()
    };
    let _ = inner.events.send(BrowserEvent::TabUpdated(changed));
    None
}

async fn requested_page_starts(sess: &Sess, frame: &str, mut events: broadcast::Receiver<Event>) {
    let _ = sess.call("Runtime.evaluate", json!({"expression": "0"})).await;
    let mut requested = false;
    while requested || !events.is_empty() {
        let event = match events.recv().await {
            Ok(event) => event,
            Err(broadcast::error::RecvError::Lagged(_)) => continue,
            Err(_) => return,
        };
        match event.method.as_str() {
            _ if event.params["frameId"] != frame => {}
            "Page.frameRequestedNavigation" => requested = event.params["disposition"] == "currentTab",
            "Page.frameStartedNavigating" | "Page.frameStartedLoading" | "Page.frameClearedScheduledNavigation" => requested = false,
            _ => {}
        }
    }
}

/// Start the title observer in a new isolated world of the top frame `frame` (`TITLE_SCRIPT`).
async fn watch_title(cdp: Cdp, session: String, frame: String) {
    let s = Some(session.as_str());
    let Ok(world) = cdp.send("Page.createIsolatedWorld", json!({"frameId": frame, "worldName": TITLE_WORLD, "grantUniveralAccess": false}), s).await else {
        return;
    };
    let Some(context) = world["executionContextId"].as_i64() else { return };
    let _ = cdp.send("Runtime.evaluate", json!({"expression": TITLE_SCRIPT, "contextId": context, "returnByValue": true}), s).await;
}

async fn report_file_chooser(cdp: Cdp, events: broadcast::Sender<BrowserEvent>, (target_id, view): (String, Option<u64>), session: String, node: Value) {
    let s = Some(session.as_str());
    let Ok(found) = cdp.send("DOM.resolveNode", json!({"backendNodeId": node}), s).await else { return };
    let Some(input) = found["object"]["objectId"].as_str().map(String::from) else { return };
    let read = "function() { return { multiple: this.multiple, folder: this.webkitdirectory === true, accept: this.accept }; }";
    let about = cdp.send("Runtime.callFunctionOn", json!({"objectId": input, "functionDeclaration": read, "returnByValue": true}), s).await.unwrap_or_default();
    let about = &about["result"]["value"];
    let (multiple, folder, accept) = (about["multiple"] == json!(true), about["folder"] == json!(true), about["accept"].as_str().unwrap_or("").to_string());
    let _ = events.send(BrowserEvent::FileChooser { target_id, view, session, input, multiple, folder, accept });
}

async fn pump(
    inner: std::sync::Weak<Inner>,
    mut rx: broadcast::Receiver<Event>,
    token: CancellationToken,
) {
    let mut jobs: JoinSet<()> = JoinSet::new();
    loop {
        let ev = tokio::select! {
            _ = token.cancelled() => break,
            e = rx.recv() => match e {
                Ok(e) => e,
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            },
        };
        while jobs.try_join_next().is_some() {}
        let Some(inner) = inner.upgrade() else { break };
        let p = &ev.params;
        match ev.method.as_str() {
            "Target.targetCreated" | "Target.targetInfoChanged"
                if p["targetInfo"]["type"] == "page"
                    && !p["targetInfo"]["url"]
                        .as_str()
                        .unwrap_or("")
                        .contains(HIDDEN_TAB_MARK) =>
            {
                let info = tab_info(&p["targetInfo"]);
                let known = inner.tabs.lock().unwrap().insert(info.target_id.clone(), info.clone());
                if known.as_ref().is_some_and(|known| known.url == info.url && known.title != info.title) {
                    jobs.spawn(refresh_infos(Arc::downgrade(&inner), info.target_id.clone()));
                }
                let _ = inner.events.send(if known.is_none() {
                    BrowserEvent::TabCreated(info)
                } else {
                    BrowserEvent::TabUpdated(info)
                });
            }
            "Target.targetDestroyed" => {
                let id = p["targetId"].as_str().unwrap_or("").to_string();
                if inner.tabs.lock().unwrap().remove(&id).is_some() {
                    let sts: Vec<_> = inner
                        .by_session
                        .lock()
                        .unwrap()
                        .values()
                        .filter(|s| s.target_id == id)
                        .cloned()
                        .collect();
                    for st in sts {
                        st.alive.store(false, Ordering::Relaxed);
                        st.token.cancel();
                        inner.by_session.lock().unwrap().remove(&st.session);
                    }
                    let _ = inner.events.send(BrowserEvent::TabClosed { target_id: id });
                }
            }
            // The page's title is known once its `<title>` is parsed (and again after an in-page navigation): read it
            // from the browser, which sends no event for a title.
            "Page.domContentEventFired" | "Page.loadEventFired" | "Page.navigatedWithinDocument" => {
                let target = ev.session_id.as_deref().and_then(|s| inner.by_session.lock().unwrap().get(s).map(|t| t.target_id.clone()));
                if let Some(target) = target {
                    jobs.spawn(refresh_infos(Arc::downgrade(&inner), target));
                }
            }
            // A new document in a tab's top frame (its page context): start the title observer there.
            "Runtime.executionContextCreated"
                if p["context"]["auxData"]["isDefault"] == json!(true) && p["context"]["name"] != TITLE_WORLD =>
            {
                let session = ev.session_id.clone().unwrap_or_default();
                let target = inner.by_session.lock().unwrap().get(&session).map(|t| t.target_id.clone());
                // The top frame of a page target has the target's id.
                if let (Some(target), Some(frame)) = (target, p["context"]["auxData"]["frameId"].as_str())
                    && frame == target
                {
                    jobs.spawn(watch_title(inner.cdp.clone(), session, frame.to_string()));
                }
            }
            "Runtime.bindingCalled" if p["name"] == TITLE_BINDING => {
                let target = ev.session_id.as_deref().and_then(|s| inner.by_session.lock().unwrap().get(s).map(|t| t.target_id.clone()));
                if let Some(target) = target
                    && let Some(read) = title_from_page(&inner, target, p["payload"].as_str().unwrap_or(""))
                {
                    jobs.spawn(refresh_infos(Arc::downgrade(&inner), read));
                }
            }
            "Target.targetInfoChanged" if p["targetInfo"]["type"] == "iframe" => {
                // The frame's address is only known after its first navigation (it attaches with an empty one).
                let id = p["targetInfo"]["targetId"].as_str().unwrap_or("");
                let url = p["targetInfo"]["url"].as_str().unwrap_or("");
                for t in inner.by_session.lock().unwrap().values() {
                    for c in t.children.lock().unwrap().iter_mut().filter(|c| c.target_id == id) {
                        c.url = url.into();
                    }
                }
            }
            "Target.attachedToTarget" if p["targetInfo"]["type"] == "iframe" => {
                let session = p["sessionId"].as_str().unwrap_or("");
                let target_id = p["targetInfo"]["targetId"].as_str().unwrap_or("");
                if let (Some(parent), false, false) =
                    (ev.session_id.as_deref(), session.is_empty(), target_id.is_empty())
                {
                    let tabs: Vec<_> = inner.by_session.lock().unwrap().values().cloned().collect();
                    let owner = tabs.into_iter().find(|t| {
                        t.session == parent || t.children.lock().unwrap().iter().any(|c| c.session == parent)
                    });
                    if let Some(t) = owner {
                        let mut ch = t.children.lock().unwrap();
                        ch.retain(|c| c.target_id != target_id);
                        ch.push(Child {
                            target_id: target_id.into(),
                            session: session.into(),
                            url: p["targetInfo"]["url"].as_str().unwrap_or("").into(),
                        });
                    }
                }
            }
            "Target.detachedFromTarget" => {
                let sid = p["sessionId"].as_str().unwrap_or("");
                for t in inner.by_session.lock().unwrap().values() {
                    t.children.lock().unwrap().retain(|c| c.session != sid);
                }
                if let Some(st) = inner.by_session.lock().unwrap().remove(sid) {
                    st.alive.store(false, Ordering::Relaxed);
                    st.token.cancel();
                }
            }
            "Inspector.targetCrashed" => {
                if let Some(st) = ev
                    .session_id
                    .as_deref()
                    .and_then(|s| inner.by_session.lock().unwrap().get(s).cloned())
                {
                    if st.ending.swap(false, Ordering::Relaxed) {
                        st.ended.store(true, Ordering::Relaxed);
                    } else {
                        st.alive.store(false, Ordering::Relaxed);
                        let _ = inner.events.send(BrowserEvent::TabCrashed {
                            target_id: st.target_id.clone(),
                        });
                    }
                    inner.cdp.end_calls(&st.session, "Target crashed");
                }
            }
            "Page.javascriptDialogOpening" => {
                if let Some(st) = ev
                    .session_id
                    .as_deref()
                    .and_then(|s| inner.by_session.lock().unwrap().get(s).cloned())
                {
                    let d = DialogInfo {
                        kind: p["type"].as_str().unwrap_or("alert").into(),
                        message: p["message"].as_str().unwrap_or("").into(),
                        default_prompt: p["defaultPrompt"].as_str().unwrap_or("").into(),
                        url: p["url"].as_str().unwrap_or("").into(),
                        has_browser_handler: p["hasBrowserHandler"] == json!(true),
                    };
                    st.dialog.send_replace(Some(d.clone()));
                    let _ = inner.events.send(BrowserEvent::DialogOpened {
                        target_id: st.target_id.clone(),
                        dialog: d,
                    });
                    if inner.policy != DialogPolicy::Manual {
                        let (cdp, accept, sess) = (
                            inner.cdp.clone(),
                            inner.policy == DialogPolicy::Accept,
                            st.session.clone(),
                        );
                        jobs.spawn(async move {
                            let _ = cdp
                                .send(
                                    "Page.handleJavaScriptDialog",
                                    json!({"accept": accept}),
                                    Some(&sess),
                                )
                                .await;
                        });
                    }
                }
            }
            "Page.frameNavigated" if p["frame"]["parentId"].is_null() => {
                if let Some(st) = ev
                    .session_id
                    .as_deref()
                    .and_then(|s| inner.by_session.lock().unwrap().get(s).cloned())
                {
                    st.nav.fetch_add(1, Ordering::Relaxed);
                    st.ended.store(false, Ordering::Relaxed);
                    let _ = inner.events.send(BrowserEvent::TabNavigated {
                        target_id: st.target_id.clone(),
                    });
                    // A new document ends the sign-in attempts of the old one (Electron's `did-navigate`): an answer that nobody
                    // asked for is dropped, and the counts of this session start again. Then the cancelled sign-in whose page
                    // this is, if any, is reported (after `TabNavigated`, so the app does not clear it again).
                    st.site_answer.lock().unwrap().take();
                    let prefix = format!("{}:", st.session);
                    inner.auth_answers.lock().unwrap().retain(|key, _| !key.starts_with(&prefix));
                    let challenge = st.site_challenge.lock().unwrap().take();
                    if let Some(challenge) = challenge {
                        let _ = inner.events.send(BrowserEvent::HttpSignIn {
                            target_id: st.target_id.clone(),
                            challenge,
                        });
                    }
                }
            }
            "Page.fileChooserOpened" => {
                let session = ev.session_id.clone().unwrap_or_default();
                let tabs: Vec<_> = inner.by_session.lock().unwrap().values().cloned().collect();
                let owner = tabs.into_iter().find(|t| t.session == session || t.children.lock().unwrap().iter().any(|c| c.session == session));
                if let Some(t) = owner
                    && p["backendNodeId"].is_number()
                    && let Some((at, view)) = t.pressed.lock().unwrap().take()
                    && at.elapsed() < CHOOSER_AFTER_PRESS
                {
                    let place = (t.target_id.clone(), view);
                    jobs.spawn(report_file_chooser(inner.cdp.clone(), inner.events.clone(), place, session, p["backendNodeId"].clone()));
                }
            }
            "Page.javascriptDialogClosed" => {
                if let Some(st) = ev
                    .session_id
                    .as_deref()
                    .and_then(|s| inner.by_session.lock().unwrap().get(s).cloned())
                {
                    st.dialog.send_replace(None);
                    let _ = inner.events.send(BrowserEvent::DialogClosed {
                        target_id: st.target_id.clone(),
                        accepted: p["result"] == json!(true),
                    });
                }
            }
            "Fetch.requestPaused" => {
                if let Some(sess) = ev.session_id.clone() {
                    let (cdp, id) = (
                        inner.cdp.clone(),
                        p["requestId"].as_str().unwrap_or("").to_string(),
                    );
                    let url = p["request"]["url"].as_str().unwrap_or("");
                    let document = p["resourceType"] == json!("Document");
                    let blocked = document && {
                        let tabs: Vec<_> = inner.by_session.lock().unwrap().values().cloned().collect();
                        tabs.into_iter()
                            .find(|t| t.session == sess || t.children.lock().unwrap().iter().any(|c| c.session == sess))
                            .is_some_and(|t| {
                                let mut g = t.guard.lock().unwrap();
                                match g.as_mut() {
                                    Some(g) if g.secrets.iter().any(|s| url_carries_secret(url, s)) => {
                                        g.leaked = true;
                                        let _ = inner.events.send(BrowserEvent::SecretBlocked { target_id: t.target_id.clone() });
                                        true
                                    }
                                    _ => false,
                                }
                            })
                    };
                    jobs.spawn(async move {
                        let _ = if blocked {
                            cdp.send("Fetch.failRequest", json!({"requestId": id, "errorReason": "Aborted"}), Some(&sess)).await
                        } else {
                            cdp.send("Fetch.continueRequest", json!({"requestId": id}), Some(&sess)).await
                        };
                    });
                }
            }
            "Fetch.authRequired" => {
                // Every challenge of a session with `handleAuthRequests` must be answered, or its request waits for ever.
                let Some(sess) = ev.session_id.clone() else { continue };
                let id = p["requestId"].as_str().unwrap_or("").to_string();
                let from_proxy = p["authChallenge"]["source"] == json!("Proxy");
                let answers = {
                    let mut m = inner.auth_answers.lock().unwrap();
                    if m.len() > 1000 {
                        m.clear();
                    }
                    let n = m.entry(format!("{sess}:{id}")).or_insert(0);
                    *n += 1;
                    *n
                };
                let owner = inner.by_session.lock().unwrap().get(&sess).cloned();
                let response = match (&inner.proxy_sign_in, owner) {
                    (Some((user, pass)), _) if from_proxy && answers <= PROXY_SIGN_IN_ANSWERS => {
                        json!({"response": "ProvideCredentials", "username": user, "password": pass})
                    }
                    (Some(_), _) if from_proxy => {
                        inner.proxy_sign_in_refused.store(true, Ordering::Relaxed);
                        json!({"response": "CancelAuth"})
                    }
                    (_, Some(tab)) if !from_proxy
                        && inner.site_sign_in.load(Ordering::Relaxed)
                        && signin::is_main_document_challenge(p, &tab.target_id) =>
                    {
                        // The answer is used up by the first challenge after it was given, matching or not (TS `#siteSignIn`).
                        let answer = tab.site_answer.lock().unwrap().take();
                        let url = p["request"]["url"].as_str().unwrap_or("");
                        let (response, seen) = signin::decide(answer, url, &p["authChallenge"], answers);
                        if let Some(seen) = seen {
                            *tab.site_challenge.lock().unwrap() = Some(seen);
                        }
                        response
                    }
                    _ => json!({"response": "Default"}),
                };
                let cdp = inner.cdp.clone();
                jobs.spawn(async move {
                    let _ = cdp
                        .send(
                            "Fetch.continueWithAuth",
                            json!({"requestId": id, "authChallengeResponse": response}),
                            Some(&sess),
                        )
                        .await;
                });
            }
            "Browser.downloadWillBegin" => {
                let guid = p["guid"].as_str().unwrap_or("").to_string();
                let d = Download {
                    guid: guid.clone(),
                    frame_id: p["frameId"].as_str().unwrap_or("").into(),
                    url: p["url"].as_str().unwrap_or("").into(),
                    suggested_filename: p["suggestedFilename"].as_str().unwrap_or("").into(),
                    state: "inProgress".into(),
                    received: 0.0,
                    total: 0.0,
                    path: None,
                };
                inner.downloads.lock().unwrap().insert(guid, d.clone());
                let _ = inner.events.send(BrowserEvent::Download(d));
            }
            "Browser.downloadProgress" => {
                let guid = p["guid"].as_str().unwrap_or("").to_string();
                let upd = {
                    let mut map = inner.downloads.lock().unwrap();
                    map.get_mut(&guid).map(|d| {
                        d.state = p["state"].as_str().unwrap_or("inProgress").into();
                        d.received = p["receivedBytes"].as_f64().unwrap_or(0.0);
                        d.total = p["totalBytes"].as_f64().unwrap_or(0.0);
                        if d.state == "completed" {
                            d.path = match p["filePath"].as_str().filter(|path| !path.is_empty()) {
                                Some(path) => Some(PathBuf::from(path)),
                                None => inner.download_dir.as_ref().map(|dir| dir.join(&d.suggested_filename)),
                            };
                        }
                        d.clone()
                    })
                };
                if let Some(d) = upd {
                    let _ = inner.events.send(BrowserEvent::Download(d));
                }
            }
            _ => {}
        }
    }
    while jobs.join_next().await.is_some() {}
}

#[derive(Clone, Debug, PartialEq)]
pub struct NavigateResult {
    pub url: String,
    pub same_document: bool,
    /// The navigation turned into a download (net::ERR_ABORTED), not a page.
    pub aborted: bool,
    pub elapsed_ms: u128,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ActionOutcome {
    Done,
    /// A JavaScript dialog opened while the action ran; the action finishes after `handle_dialog`.
    DialogOpened(DialogInfo),
}

/// What `Tab::wait_for` checks (TS `waitFor` condition).
#[derive(Clone, Debug, Default)]
pub struct WaitCondition {
    pub target: Option<Target>,
    pub text: Option<String>,
    pub url: Option<String>,
    /// `load`, `domcontentloaded` or `dom-quiet`.
    pub state: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ImageFormat {
    Png,
    Jpeg(u8),
}

#[derive(Clone)]
pub struct Tab {
    b: Browser,
    st: Arc<TabState>,
}

impl Tab {
    pub fn target_id(&self) -> &str {
        &self.st.target_id
    }
    pub fn session(&self) -> &str {
        &self.st.session
    }
    pub fn is_alive(&self) -> bool {
        self.st.alive.load(Ordering::Relaxed)
    }
    pub fn cdp(&self) -> &Cdp {
        &self.b.inner.cdp
    }
    pub fn sess(&self) -> Sess {
        Sess {
            cdp: self.b.inner.cdp.clone(),
            session: Some(self.st.session.clone()),
        }
    }
    pub fn info(&self) -> Option<TabInfo> {
        self.b
            .inner
            .tabs
            .lock()
            .unwrap()
            .get(&self.st.target_id)
            .cloned()
    }
    pub fn pending_dialog(&self) -> Option<DialogInfo> {
        self.st.dialog.borrow().clone()
    }

    fn live(&self) -> Res<()> {
        if self.is_alive() {
            Ok(())
        } else {
            err("The tab is closed or crashed.")
        }
    }

    /// TS `pageAnswers`: false when a script keeps the page busy, so that it takes no command and no navigation.
    pub async fn answers(&self) -> bool {
        let end = Instant::now() + PAGE_ANSWER_WAIT;
        while self.is_alive() && !self.st.ended.load(Ordering::Relaxed) && self.pending_dialog().is_none() {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            if self.cdp().send_timeout("Runtime.evaluate", json!({"expression": "0"}), Some(self.session()), left).await.is_ok() {
                return true;
            }
            tokio::time::sleep(PAGE_ANSWER_RETRY.min(left)).await;
        }
        true
    }

    /// TS `#leaveSilentPage`: ends the process of a page that does not answer; the next load starts a new one.
    pub async fn leave_silent(&self) -> bool {
        let _one = self.st.leaving.lock().await;
        if self.answers().await {
            return false;
        }
        self.st.ending.store(true, Ordering::Relaxed);
        let _ = self.cdp().send_timeout("Page.crash", json!({}), Some(self.session()), SILENT_PAGE_END).await;
        self.st.ending.store(false, Ordering::Relaxed);
        true
    }

    async fn call(&self, m: &str, p: Value) -> Res<Value> {
        self.live()?;
        self.b.inner.cdp.send(m, p, Some(&self.st.session)).await
    }

    pub async fn eval(&self, expression: &str) -> Res<Value> {
        let r = self
            .call(
                "Runtime.evaluate",
                json!({"expression": expression, "returnByValue": true, "awaitPromise": true}),
            )
            .await?;
        if let Some(e) = r.get("exceptionDetails") {
            return err(format!(
                "eval: {}",
                e["exception"]["description"]
                    .as_str()
                    .or(e["text"].as_str())
                    .unwrap_or("error")
            ));
        }
        Ok(r["result"]["value"].clone())
    }

    /// `eval` with the options and failure texts of the TS `BrowserCdpEngine.evaluate` (see `evaluate.rs`).
    pub async fn evaluate(&self, expression: &str, o: &crate::evaluate::EvalOptions) -> Res<Value> {
        let r = self.call("Runtime.evaluate", o.cdp_params(expression)).await?;
        crate::evaluate::check_result(&r, o)
    }

    pub async fn url(&self) -> Res<String> {
        let h = self.call("Page.getNavigationHistory", json!({})).await?;
        let i = h["currentIndex"].as_u64().unwrap_or(0) as usize;
        Ok(h["entries"][i]["url"].as_str().unwrap_or("").to_string())
    }

    pub async fn title(&self) -> Res<String> {
        Ok(self
            .eval("document.title")
            .await?
            .as_str()
            .unwrap_or("")
            .to_string())
    }

    /// The title, also of a page that does not answer: then the one that the browser saw last.
    pub async fn known_title(&self) -> Res<String> {
        match tokio::time::timeout(PAGE_ANSWER_WAIT, self.title()).await {
            Ok(title) => title,
            Err(_) => Ok(self.info().map(|info| info.title).unwrap_or_default()),
        }
    }

    /// Navigate and wait. Same-document navigations (fragment, pushState) return at once.
    pub async fn navigate(
        &self,
        url: &str,
        wait: WaitUntil,
        timeout: Duration,
    ) -> Res<NavigateResult> {
        self.live()?;
        let rx = self.b.inner.cdp.subscribe();
        let t0 = Instant::now();
        let r = self.call("Page.navigate", json!({"url": url})).await?;
        if let Some(e) = r["errorText"].as_str() {
            if e == "net::ERR_ABORTED" {
                return Ok(NavigateResult {
                    url: url.into(),
                    same_document: false,
                    aborted: true,
                    elapsed_ms: t0.elapsed().as_millis(),
                });
            }
            return err(format!("Navigation failed: {e}"));
        }
        let Some(loader) = r["loaderId"].as_str().map(str::to_string) else {
            return Ok(NavigateResult {
                url: url.into(),
                same_document: true,
                aborted: false,
                elapsed_ms: t0.elapsed().as_millis(),
            });
        };
        self.wait_lifecycle(rx, Some(loader), wait, timeout).await?;
        Ok(NavigateResult {
            url: url.into(),
            same_document: false,
            aborted: false,
            elapsed_ms: t0.elapsed().as_millis(),
        })
    }

    async fn wait_lifecycle(
        &self,
        rx: broadcast::Receiver<Event>,
        loader: Option<String>,
        wait: WaitUntil,
        timeout: Duration,
    ) -> Res<()> {
        let want = match wait {
            WaitUntil::Commit => return Ok(()),
            WaitUntil::DomContentLoaded => "DOMContentLoaded",
            WaitUntil::Load => "load",
            WaitUntil::NetworkIdle => "networkIdle",
        };
        let mut seen_load = false;
        Cdp::wait_event(rx, Some(&self.st.session), timeout, |e| {
            if e.method == "Page.lifecycleEvent"
                && loader.as_deref().is_none_or(|l| e.params["loaderId"] == l)
            {
                let name = e.params["name"].as_str().unwrap_or("");
                if name == "load" {
                    seen_load = true;
                }
                return name == want || (want == "DOMContentLoaded" && seen_load);
            }
            false
        })
        .await
        .map(|_| ())
        .map_err(|e| {
            if e.to_string() == "wait timeout" {
                "Navigation timed out waiting for the page to load.".into()
            } else {
                e
            }
        })
    }

    /// For reload and history moves: wait for the navigation to commit (a restored page from the
    /// back/forward cache sends no lifecycle events), then poll `document.readyState`.
    async fn wait_ready(
        &self,
        rx: broadcast::Receiver<Event>,
        wait: WaitUntil,
        timeout: Duration,
    ) -> Res<()> {
        let deadline = tokio::time::Instant::now() + timeout;
        Cdp::wait_event(rx, Some(&self.st.session), timeout, |e| {
            matches!(
                e.method.as_str(),
                "Page.frameNavigated" | "Page.navigatedWithinDocument"
            ) && e.params["frame"]["parentId"].is_null()
        })
        .await
        .map_err(|_| "Navigation timed out waiting for the page to commit.")?;
        let want = if wait == WaitUntil::DomContentLoaded {
            ["interactive", "complete"]
        } else {
            ["complete", "complete"]
        };
        if wait == WaitUntil::Commit {
            return Ok(());
        }
        loop {
            if let Ok(v) = self.eval("document.readyState").await
                && want.contains(&v.as_str().unwrap_or(""))
            {
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                return err("Navigation timed out waiting for the page to load.");
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    pub async fn reload(&self, wait: WaitUntil, timeout: Duration) -> Res<()> {
        let rx = self.b.inner.cdp.subscribe();
        self.call("Page.reload", json!({})).await?;
        self.wait_ready(rx, wait, timeout).await
    }

    /// Go back (-1) or forward (+1) in history. Returns false when there is no such entry.
    pub async fn go_history(&self, delta: i32, wait: WaitUntil, timeout: Duration) -> Res<bool> {
        let h = self.call("Page.getNavigationHistory", json!({})).await?;
        let idx = h["currentIndex"].as_i64().unwrap_or(0) + delta as i64;
        let Some(entry) = h["entries"]
            .as_array()
            .and_then(|a| usize::try_from(idx).ok().and_then(|i| a.get(i)))
        else {
            return Ok(false);
        };
        let rx = self.b.inner.cdp.subscribe();
        self.call(
            "Page.navigateToHistoryEntry",
            json!({"entryId": entry["id"]}),
        )
        .await?;
        self.wait_ready(rx, wait, timeout).await?;
        Ok(true)
    }

    pub async fn activate(&self) -> Res<()> {
        self.b
            .inner
            .cdp
            .send(
                "Target.activateTarget",
                json!({"targetId": self.st.target_id}),
                None,
            )
            .await?;
        Ok(())
    }

    pub async fn close(&self) -> Res<()> {
        let r = self
            .b
            .inner
            .cdp
            .send(
                "Target.closeTarget",
                json!({"targetId": self.st.target_id}),
                None,
            )
            .await;
        self.st.alive.store(false, Ordering::Relaxed);
        self.st.token.cancel();
        r.map(|_| ())
    }

    pub async fn set_viewport(&self, width: u32, height: u32, scale: f64, mobile: bool) -> Res<()> {
        self.call(
            "Emulation.setDeviceMetricsOverride",
            json!({"width": width, "height": height, "deviceScaleFactor": scale, "mobile": mobile}),
        )
        .await?;
        *self.st.viewport.lock().unwrap() = Some((width, height, scale));
        Ok(())
    }

    /// The size last set with `set_viewport`, or `None` when the page has the window's own size.
    pub fn viewport(&self) -> Option<(u32, u32, f64)> {
        *self.st.viewport.lock().unwrap()
    }

    /// Back to the window's own size (a remote viewer that sized the page has left).
    pub async fn clear_viewport(&self) -> Res<()> {
        self.call("Emulation.clearDeviceMetricsOverride", json!({})).await?;
        *self.st.viewport.lock().unwrap() = None;
        Ok(())
    }

    pub async fn set_media(&self, color_scheme: Option<&str>, reduced_motion: bool) -> Res<()> {
        let mut features = vec![];
        if let Some(scheme) = color_scheme.filter(|scheme| matches!(*scheme, "light" | "dark")) {
            features.push(json!({"name": "prefers-color-scheme", "value": scheme}));
        }
        if reduced_motion {
            features.push(json!({"name": "prefers-reduced-motion", "value": "reduce"}));
        }
        self.call("Emulation.setEmulatedMedia", json!({"features": features})).await.map(|_| ())
    }

    pub async fn keep_visible(&self, on: bool) -> Res<()> {
        if self.st.kept_visible.swap(on, Ordering::Relaxed) == on {
            return Ok(());
        }
        let set = self.call("Emulation.setFocusEmulationEnabled", json!({"enabled": on})).await;
        if set.is_err() {
            self.st.kept_visible.store(!on, Ordering::Relaxed);
        }
        set.map(|_| ())
    }

    pub fn kept_visible(&self) -> bool {
        self.st.kept_visible.load(Ordering::Relaxed)
    }

    /// Watch (or stop watching) the cursor shape under the pointer of pane input.
    pub fn set_cursor_watch(&self, on: bool) {
        self.st.cursor_watch.store(on, Ordering::Relaxed);
        if !on {
            self.st.last_cursor.lock().unwrap().clear();
        }
    }

    /// CSS cursor under the point `(x, y)` of the page (open shadow roots and same-origin frames followed).
    async fn cursor_at(&self, x: f64, y: f64) -> Res<String> {
        let script = format!("({CURSOR_SCRIPT})({x}, {y})");
        Ok(self.eval(&script).await?.as_str().unwrap_or("default").to_string())
    }

    // ----- snapshot -----

    pub async fn snapshot(&self, include_text: bool) -> Res<Snapshot> {
        self.live()?;
        let revision = self.b.inner.revision.fetch_add(1, Ordering::Relaxed) + 1;
        let url = self.url().await.ok();
        // The page, then its attached frame processes (TS `#snapshotTargets`, at most 12 documents).
        tokio::task::yield_now().await;
        let caps = self.captures(MAX_SNAPSHOT_FRAMES, url);
        let snap = snapshot::collect(&self.b.inner.cdp, &caps, revision, include_text).await?;
        *self.st.targets.lock().unwrap() = snap.targets.clone();
        self.st.revision.store(revision, Ordering::Relaxed);
        Ok(snap)
    }

    /// The page and its attached frame processes, at most `limit` documents (TS `#snapshotTargets(limit)`).
    pub(crate) fn captures(&self, limit: usize, url: Option<String>) -> Vec<Capture> {
        let mut caps = vec![Capture {
            session: Some(self.st.session.clone()),
            target_id: None,
            url,
            child: false,
        }];
        caps.extend(
            self.st
                .children
                .lock()
                .unwrap()
                .iter()
                .take(limit.saturating_sub(1))
                .map(|c| Capture {
                    session: Some(c.session.clone()),
                    target_id: Some(c.target_id.clone()),
                    url: Some(c.url.clone()),
                    child: true,
                }),
        );
        caps
    }

    /// Target ids of the attached frame processes, in attach order.
    pub fn child_target_ids(&self) -> Vec<String> {
        self.st.children.lock().unwrap().iter().map(|c| c.target_id.clone()).collect()
    }

    pub(crate) fn nav_generation(&self) -> u64 {
        self.st.nav.load(Ordering::Relaxed)
    }

    /// Revision of the last snapshot (0 = none) and whether `key` (`<revision>:<target|main>:<id>`) is one of its refs.
    pub(crate) fn last_revision(&self) -> u64 {
        self.st.revision.load(Ordering::Relaxed)
    }

    pub(crate) fn has_ref(&self, key: &str) -> bool {
        self.st.targets.lock().unwrap().contains_key(key)
    }

    pub(crate) fn record(&self, r: &str) -> Res<TargetRecord> {
        let rev: u64 = r
            .split(':')
            .next()
            .and_then(|x| x.parse().ok())
            .unwrap_or(0);
        if rev != self.st.revision.load(Ordering::Relaxed) {
            return err("Stale browser reference. Take a fresh snapshot before acting.");
        }
        match self.st.targets.lock().unwrap().get(r) {
            Some(t) => Ok(t.clone()),
            None => err("Element reference is no longer available. Take a fresh snapshot."),
        }
    }

    /// The record of a ref and the session its element lives in: the page, or the attached frame
    /// process (TS `#resolveTargetEffect`: a frame that detached makes the ref unavailable).
    pub(crate) fn resolve(&self, r: &str) -> Res<(TargetRecord, Sess)> {
        let rec = self.record(r)?;
        let session = match &rec.target_id {
            None => self.st.session.clone(),
            Some(t) => match self.st.children.lock().unwrap().iter().find(|c| &c.target_id == t) {
                Some(c) => c.session.clone(),
                None => return err("Element reference is no longer available. Take a fresh snapshot."),
            },
        };
        Ok((
            rec,
            Sess {
                cdp: self.b.inner.cdp.clone(),
                session: Some(session),
            },
        ))
    }

    fn pointer_in(&self, session: Option<&str>) -> Option<Point> {
        self.st
            .pointer
            .lock()
            .unwrap()
            .as_ref()
            .filter(|(_, s)| s.as_deref() == session)
            .map(|(p, _)| *p)
    }

    // ----- actions -----

    /// Run an input sequence in an owned task. If a dialog opens first (the page blocks the input
    /// ack until the dialog is handled), return `DialogOpened`; the sequence finishes afterwards.
    async fn run_input<F>(&self, fut: F) -> Res<ActionOutcome>
    where
        F: std::future::Future<Output = Res<()>> + Send + 'static,
    {
        self.live()?;
        self.st.pressed.lock().unwrap().take();
        let mut dialog_rx = self.st.dialog.subscribe();
        let token = self.st.token.clone();
        let running = RunningInput::start(&self.st);
        let (sess, frame, events) = (self.sess(), self.st.target_id.clone(), self.cdp().subscribe());
        let input = async move {
            fut.await?;
            let _ = tokio::time::timeout(PAGE_START_WAIT, requested_page_starts(&sess, &frame, events)).await;
            Res::Ok(())
        };
        let task = tokio::spawn(async move {
            let _running = running;
            tokio::select! { _ = token.cancelled() => Ok(()), r = input => r }
        });
        let mut running = InputTask { task, tab: self.st.clone() };
        let end = current_deadline().map(|deadline| deadline + INPUT_GRACE);
        loop {
            if let Some(d) = dialog_rx.borrow_and_update().clone() {
                return Ok(ActionOutcome::DialogOpened(d));
            }
            tokio::select! {
                r = &mut running.task => return match r { Ok(Ok(())) => Ok(ActionOutcome::Done), Ok(Err(e)) => Err(e), Err(e) => err(format!("input task failed: {e}")) },
                c = dialog_rx.changed() => { if c.is_err() { return err("tab closed"); } }
                () = until(end) => return err(INPUT_LATE),
            }
        }
    }

    pub async fn inputs_end(&self, timeout: Duration) -> bool {
        let mut inputs = self.st.inputs.subscribe();
        tokio::time::timeout(timeout, inputs.wait_for(|count| *count == 0)).await.is_ok()
    }

    pub async fn click_at(
        &self,
        x: f64,
        y: f64,
        button: Button,
        clicks: u32,
        modifiers: u32,
    ) -> Res<ActionOutcome> {
        let s = self.sess();
        let from = self.pointer_in(s.session.as_deref());
        *self.st.pointer.lock().unwrap() = Some((Point { x, y }, s.session.clone()));
        let dl = current_deadline();
        self.run_input(async move {
            assert_before(dl)?;
            input::mouse_click(
                &s,
                Point { x, y },
                button,
                clicks,
                modifiers,
                from,
                &mut Jitter::seeded(),
            )
            .await
        })
        .await
    }

    /// Click an element like TS `click`: hit-tested point, press guard, up to three attempts when the
    /// page moves the target while the pointer comes near.
    pub async fn click_node(
        &self,
        backend_node_id: i64,
        button: Button,
        clicks: u32,
        modifiers: u32,
    ) -> Res<ActionOutcome> {
        self.click_node_in(self.sess(), backend_node_id, button, clicks, modifiers)
            .await
    }

    async fn click_node_in(
        &self,
        s: Sess,
        backend_node_id: i64,
        button: Button,
        clicks: u32,
        modifiers: u32,
    ) -> Res<ActionOutcome> {
        let st = self.st.clone();
        let dl = current_deadline();
        self.run_input(async move {
            let ctx = actions::node_frame_context(&s, backend_node_id).await;
            for attempt in 1.. {
                assert_before(dl)?;
                let at = actions::element_point(&s, backend_node_id, true, true).await?;
                assert_before(dl)?;
                let from = {
                    let mut p = st.pointer.lock().unwrap();
                    let from = p.as_ref().filter(|(_, ps)| *ps == s.session).map(|(pt, _)| *pt);
                    *p = Some((at, s.session.clone()));
                    from
                };
                let mut rng = Jitter::seeded();
                let press = input::mouse_click(&s, at, button, clicks, modifiers, from, &mut rng);
                let missed = actions::guarded_press(&s, backend_node_id, ctx, press).await?;
                let Some(missed) = missed else { return Ok(()) };
                if attempt >= actions::CLICK_PRESS_ATTEMPTS {
                    return err(actions::click_moved_message(&missed));
                }
            }
            Ok(())
        })
        .await
    }

    pub async fn click_ref(&self, r: &str) -> Res<ActionOutcome> {
        self.click_ref_with(r, Button::Left, 1, 0).await
    }

    pub async fn click_ref_with(
        &self,
        r: &str,
        button: Button,
        clicks: u32,
        modifiers: u32,
    ) -> Res<ActionOutcome> {
        self.click_target(&Target::Ref(r.to_string()), button, clicks, modifiers).await
    }

    /// Session of an element resolved from a target: the page, or the frame process that owns it.
    fn sess_of(&self, r: &Resolved) -> Sess {
        Sess {
            cdp: self.b.inner.cdp.clone(),
            session: Some(r.frame.clone().unwrap_or_else(|| self.st.session.clone())),
        }
    }

    /// An element (not a point): the error texts of TS `#resolveElementEffect`.
    async fn resolve_element(&self, t: &Target) -> Res<(i64, Sess)> {
        let r = self.resolve_target(t, &ResolveOpts::default()).await?;
        match r.node {
            Some(n) => Ok((n, self.sess_of(&r))),
            None => err("This operation requires an element target, not coordinates."),
        }
    }

    /// TS `click` on any target: an element is hit-tested and guarded, a point is clicked as it is.
    pub async fn click_target(
        &self,
        t: &Target,
        button: Button,
        clicks: u32,
        modifiers: u32,
    ) -> Res<ActionOutcome> {
        let r = self.resolve_target(t, &ResolveOpts::default()).await?;
        match r.node {
            Some(n) => self.click_node_in(self.sess_of(&r), n, button, clicks, modifiers).await,
            None => self.click_at(r.x, r.y, button, clicks, modifiers).await,
        }
    }

    pub async fn hover_ref(&self, r: &str) -> Res<ActionOutcome> {
        self.hover_target(&Target::Ref(r.to_string())).await
    }

    /// TS `hover`: scroll the element in, hit-test it and move the pointer there (trusted input); a point is moved to.
    pub async fn hover_target(&self, t: &Target) -> Res<ActionOutcome> {
        let r = self.resolve_target(t, &ResolveOpts::default()).await?;
        let (s, node, point) = (self.sess_of(&r), r.node, Point { x: r.x, y: r.y });
        let st = self.st.clone();
        let dl = current_deadline();
        assert_before(dl)?;
        self.run_input(async move {
            let at = match node {
                Some(n) => actions::element_point(&s, n, true, true).await?,
                None => point,
            };
            assert_before(dl)?;
            let from = {
                let mut p = st.pointer.lock().unwrap();
                let from = p.as_ref().filter(|(_, ps)| *ps == s.session).map(|(pt, _)| *pt);
                *p = Some((at, s.session.clone()));
                from
            };
            input::pointer_move(&s, from, at, 0, &mut Jitter::seeded()).await
        })
        .await
    }

    /// TS `setChecked`: checkbox and radio inputs only, clicked once when the state differs.
    pub async fn set_checked(&self, r: &str, checked: bool) -> Res<ActionOutcome> {
        self.set_checked_target(&Target::Ref(r.to_string()), checked).await
    }

    pub async fn set_checked_target(&self, t: &Target, checked: bool) -> Res<ActionOutcome> {
        let (id, s) = self.resolve_element(t).await?;
        let dl = current_deadline();
        self.run_input(async move {
            let state = actions::call_on_node(
                &s,
                id,
                "function() {\n          if (this.localName !== 'input' || (this.type !== 'checkbox' && this.type !== 'radio')) {\n            throw new Error('Target is not checkable.');\n          }\n          return {\n            checked: Boolean(this.checked),\n            radio: this.localName === 'input' && this.type === 'radio',\n          };\n        }",
                vec![],
                None,
            )
            .await?;
            let (Some(now), Some(radio)) = (state["checked"].as_bool(), state["radio"].as_bool()) else {
                return err("Target returned an invalid checked state.");
            };
            if radio && now && !checked {
                return err("A selected radio button cannot be cleared directly. Select another radio option instead.");
            }
            if now != checked {
                assert_before(dl)?;
                let at = actions::element_point(&s, id, true, true).await?;
                for t in ["mousePressed", "mouseReleased"] {
                    s.call(
                        "Input.dispatchMouseEvent",
                        json!({"type": t, "x": at.x, "y": at.y, "button": "left", "clickCount": 1}),
                    )
                    .await?;
                }
            }
            let updated = actions::call_on_node(&s, id, "function() { return Boolean(this.checked); }", vec![], None).await?;
            if updated != json!(checked) {
                return err("Target did not reach the requested checked state.");
            }
            Ok(())
        })
        .await
    }

    pub async fn type_text(&self, r: Option<&str>, text: &str, clear: bool) -> Res<ActionOutcome> {
        self.type_target(r.map(|r| Target::Ref(r.to_string())).as_ref(), text, clear).await
    }

    /// Focus the element (when given) and type (`clear` = TS mode "replace", no Enter).
    pub async fn type_target(&self, t: Option<&Target>, text: &str, clear: bool) -> Res<ActionOutcome> {
        self.type_with(t, text, clear, false).await
    }

    /// TS `type`: with a target the focus chain of the element is checked before every step (`typing.rs`);
    /// without one every character is a key event. `submit` sends Enter at the end.
    pub async fn type_with(&self, t: Option<&Target>, text: &str, replace: bool, submit: bool) -> Res<ActionOutcome> {
        let deadline = current_deadline();
        let text = text.to_string();
        let Some(t) = t else {
            let _ = self.note_secrets().await;
            let s = self.sess();
            return self.run_input(async move { typing::type_focused(&s, &text, submit, deadline).await }).await;
        };
        let r = self.resolve_target(t, &ResolveOpts::default()).await?;
        let Some(node) = r.node else {
            return err("Typing requires an element target.");
        };
        let s = self.sess_of(&r);
        let mut sessions = vec![self.st.session.clone()];
        sessions.extend(self.st.children.lock().unwrap().iter().map(|c| c.session.clone()));
        let chain = typing::focus_chain(self.cdp(), node, s.session.as_deref().unwrap_or_default(), &sessions).await?;
        self.run_input(async move { typing::type_element(&s, node, chain, &text, replace, submit, deadline).await })
            .await
    }

    pub async fn press(&self, spec: &str) -> Res<ActionOutcome> {
        self.press_target(spec, None).await
    }

    /// TS `press`: with a target the element is focused first and the key goes to its frame.
    pub async fn press_target(&self, spec: &str, t: Option<&Target>) -> Res<ActionOutcome> {
        let mut s = self.sess();
        if let Some(t) = t {
            if matches!(t, Target::Point { .. }) {
                return err("Press requires an element target, not coordinates.");
            }
            let r = self.resolve_target(t, &ResolveOpts::default()).await?;
            s = self.sess_of(&r);
            if let Some(n) = r.node {
                assert_before(current_deadline())?;
                input::focus_node(&s, n).await?;
            }
        } else {
            let _ = self.note_secrets().await;
        }
        let spec = spec.to_string();
        let dl = current_deadline();
        self.run_input(async move {
            assert_before(dl)?;
            input::press(&s, &spec).await
        })
            .await
    }

    /// TS `scroll` without a target (or with a point): wheel at (1, 1) of the page, deltas clamped to +-100000.
    pub async fn scroll_by(&self, dx: f64, dy: f64, at: Option<Point>) -> Res<()> {
        let p = at.unwrap_or(Point { x: 1.0, y: 1.0 });
        assert_before(current_deadline())?;
        input::wheel(&self.sess(), p, dx.clamp(-100_000.0, 100_000.0), dy.clamp(-100_000.0, 100_000.0), 0).await
    }

    /// TS `scroll` with a target: an element scrolls itself (`scrollBy`), a point gets a wheel event there.
    pub async fn scroll_target(&self, t: &Target, dx: f64, dy: f64) -> Res<()> {
        let r = self.resolve_target(t, &ResolveOpts::default()).await?;
        assert_before(current_deadline())?;
        match r.node {
            None => input::wheel(&self.sess_of(&r), Point { x: r.x, y: r.y }, dx, dy, 0).await,
            Some(n) => {
                actions::call_on_node(
                    &self.sess_of(&r),
                    n,
                    "function(x, y) { this.scrollBy({ left: x, top: y, behavior: 'instant' }); }",
                    vec![json!(dx), json!(dy)],
                    None,
                )
                .await?;
                Ok(())
            }
        }
    }

    pub async fn scroll_into_view(&self, r: &str) -> Res<()> {
        self.scroll_target_into_view(&Target::Ref(r.to_string())).await
    }

    pub async fn scroll_target_into_view(&self, t: &Target) -> Res<()> {
        let (n, s) = self.resolve_element(t).await?;
        s.call("DOM.scrollIntoViewIfNeeded", json!({"backendNodeId": n})).await?;
        Ok(())
    }

    pub async fn select(&self, r: &str, values: &[String]) -> Res<Vec<String>> {
        self.select_target(&Target::Ref(r.to_string()), values).await
    }

    pub async fn select_target(&self, t: &Target, values: &[String]) -> Res<Vec<String>> {
        let (n, s) = self.resolve_element(t).await?;
        assert_before(current_deadline())?;
        input::select_options(&s, n, values).await
    }

    pub async fn handle_dialog(&self, accept: bool, prompt_text: Option<&str>) -> Res<()> {
        let proposed = self.pending_dialog().filter(|d| accept && d.kind == "prompt").map(|d| d.default_prompt);
        let mut p = json!({"accept": accept});
        if let Some(t) = prompt_text.map(str::to_owned).or(proposed) {
            p["promptText"] = json!(t);
        }
        self.call("Page.handleJavaScriptDialog", p).await?;
        Ok(())
    }

    pub async fn screenshot(&self, format: ImageFormat, full_page: bool) -> Res<Vec<u8>> {
        let mut p = match format {
            ImageFormat::Png => json!({"format": "png"}),
            ImageFormat::Jpeg(q) => json!({"format": "jpeg", "quality": q}),
        };
        if full_page {
            p["captureBeyondViewport"] = json!(true);
            let m = self.call("Page.getLayoutMetrics", json!({})).await?;
            let c = &m["cssContentSize"];
            p["clip"] =
                json!({"x": 0, "y": 0, "width": c["width"], "height": c["height"], "scale": 1});
        }
        let r = self.call("Page.captureScreenshot", p).await?;
        Ok(base64::engine::general_purpose::STANDARD.decode(r["data"].as_str().unwrap_or(""))?)
    }

    async fn secret_contexts(&self) -> Res<Vec<(Option<String>, i64)>> {
        let mut found = vec![];
        for cap in self.captures(MAX_COVERED_FRAMES, None) {
            match snapshot::secret_contexts(self.cdp(), cap.session.as_deref()).await {
                Ok(contexts) => found.extend(contexts.into_iter().map(|ctx| (cap.session.clone(), ctx))),
                Err(e) if cap.child && is_gone_document(&e.to_string()) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(found)
    }

    pub async fn note_secrets(&self) -> Res<()> {
        self.live()?;
        if self.pending_dialog().is_some() {
            return Ok(());
        }
        let settled = async {
            loop {
                match self.read_secrets().await {
                    Err(e) if is_transient_page_swap(&e.to_string()) => tokio::time::sleep(SECRET_READ_RETRY).await,
                    read => return read,
                }
            }
        };
        let Ok(read) = tokio::time::timeout(SECRET_READ_LIMIT, settled).await else {
            return err("The secret fields of the page could not be read in time.");
        };
        let read = read?;
        self.scrub().note_page_values(&read);
        Ok(())
    }

    pub async fn read_all_secrets(&self) -> Res<()> {
        if self.pending_dialog().is_some() {
            return err("A dialog is open in this tab. Answer it first.");
        }
        self.note_secrets().await
    }

    async fn read_secrets(&self) -> Res<PageSecrets> {
        let mut read = PageSecrets::default();
        for (index, (session, ctx)) in self.secret_contexts().await?.into_iter().enumerate() {
            match snapshot::secret_values(self.cdp(), session.as_deref(), ctx).await {
                Ok(found) => read.merge(found),
                Err(e) if index == 0 => return Err(e),
                Err(_) => {}
            }
        }
        Ok(read)
    }

    async fn call_secrets(&self, call: &str, args: Value) -> Res<()> {
        for (index, (session, ctx)) in self.secret_contexts().await?.into_iter().enumerate() {
            let params = json!({
                "executionContextId": ctx,
                "functionDeclaration": format!("function(values) {{ globalThis.__codebotSecrets?.{call}(values); }}"),
                "arguments": [{ "value": args }],
                "returnByValue": true,
            });
            match self.cdp().send("Runtime.callFunctionOn", params, session.as_deref()).await {
                Ok(done) if done.get("exceptionDetails").is_none() => {}
                Ok(_) => return err("The secret fields of the page could not be covered."),
                Err(e) if index > 0 && is_gone_document(&e.to_string()) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    pub async fn covered_screenshot(&self, target: Option<&Target>) -> Res<Vec<u8>> {
        self.note_secrets().await?;
        let values = json!(self.scrub().known_values());
        let shot = match self.call_secrets("cover", values).await {
            Ok(()) => self.screenshot_fit(target).await,
            Err(e) => Err(e),
        };
        let _ = self.call_secrets("uncover", Value::Null).await;
        shot
    }

    /// TS `#elementClipEffect`: the element's border box plus 8 px, clipped to the viewport, in viewport (view)
    /// coordinates `(x, y, width, height)` after the element was scrolled into view. This is the rectangle TS gives
    /// Electron's `capturePage`.
    pub async fn element_clip(&self, t: &Target) -> Res<(f64, f64, f64, f64)> {
        let r = self.resolve_target(t, &ResolveOpts::default()).await?;
        if r.frame.is_some() {
            return err("This element is in a frame that the image cannot clip. Call screenshot without a target.");
        }
        let Some(n) = r.node else {
            return err("This operation requires an element target, not coordinates.");
        };
        self.call("DOM.scrollIntoViewIfNeeded", json!({"backendNodeId": n})).await?;
        let bx = self.call("DOM.getBoxModel", json!({"backendNodeId": n})).await?;
        let corners: Vec<f64> = bx["model"]["border"].as_array().map(|a| a.iter().filter_map(Value::as_f64).take(8).collect()).unwrap_or_default();
        let m = self.call("Page.getLayoutMetrics", json!({})).await?;
        let (cw, ch) = (m["cssLayoutViewport"]["clientWidth"].as_f64().unwrap_or(0.0), m["cssLayoutViewport"]["clientHeight"].as_f64().unwrap_or(0.0));
        let xs: Vec<f64> = corners.iter().step_by(2).copied().collect();
        let ys: Vec<f64> = corners.iter().skip(1).step_by(2).copied().collect();
        let fold = |v: &[f64], f: fn(f64, f64) -> f64, init: f64| v.iter().copied().fold(init, f);
        let margin = 8.0;
        let left = (fold(&xs, f64::min, f64::INFINITY) - margin).max(0.0);
        let top = (fold(&ys, f64::min, f64::INFINITY) - margin).max(0.0);
        let right = cw.min(fold(&xs, f64::max, f64::NEG_INFINITY) + margin);
        let bottom = ch.min(fold(&ys, f64::max, f64::NEG_INFINITY) + margin);
        if corners.len() < 8 || right - left < 1.0 || bottom - top < 1.0 {
            return err("Element has no visible bounds.");
        }
        Ok((left.floor(), top.floor(), (right - left).ceil(), (bottom - top).ceil()))
    }

    /// TS `screenshot` of an element: the image of `element_clip`. `Page.captureScreenshot` clips in page
    /// coordinates, Electron's `capturePage` in view coordinates, so the scroll offset is added here.
    pub async fn screenshot_target(&self, format: ImageFormat, t: &Target) -> Res<Vec<u8>> {
        let (x, y, w, h) = self.element_clip(t).await?;
        let m = self.call("Page.getLayoutMetrics", json!({})).await?;
        let (px, py) = (m["cssLayoutViewport"]["pageX"].as_f64().unwrap_or(0.0), m["cssLayoutViewport"]["pageY"].as_f64().unwrap_or(0.0));
        let mut p = match format {
            ImageFormat::Png => json!({"format": "png"}),
            ImageFormat::Jpeg(q) => json!({"format": "jpeg", "quality": q}),
        };
        p["clip"] = json!({"x": x + px, "y": y + py, "width": w, "height": h, "scale": 1});
        let r = self.call("Page.captureScreenshot", p).await?;
        Ok(base64::engine::general_purpose::STANDARD.decode(r["data"].as_str().unwrap_or(""))?)
    }

    pub async fn screenshot_fit(&self, target: Option<&Target>) -> Res<Vec<u8>> {
        let clip = match target {
            Some(target) => Some(self.element_clip(target).await?),
            None => None,
        };
        let shot = self.screenshot(ImageFormat::Png, false).await?;
        let page_width = match self.viewport() {
            Some((width, _, _)) => f64::from(width),
            None => self.call("Page.getLayoutMetrics", json!({})).await?["cssLayoutViewport"]["clientWidth"].as_f64().unwrap_or(0.0),
        };
        tokio::task::spawn_blocking(move || crate::shots::fit(shot, page_width, clip)).await?
    }

    /// TS `pageContainsText`: the page and every attached frame process (at most 12 documents), in order.
    pub async fn page_contains(&self, text: &str, deadline: Instant) -> Res<bool> {
        for cap in self.captures(MAX_SNAPSHOT_FRAMES, None) {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return err("Browser wait condition timed out.");
            }
            let found = snapshot::page_contains_text(self.cdp(), cap.session.as_deref(), text, left.as_millis().max(1) as u64, cap.child).await?;
            if Instant::now() >= deadline && !found {
                return err("Browser wait condition timed out.");
            }
            if found {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// TS `waitFor`: every given condition must hold (text anywhere in the page or frames, address, element target,
    /// `load` / `domcontentloaded` state); `dom-quiet` also waits for 250 ms without mutations in every document.
    pub async fn wait_for(&self, c: &WaitCondition, timeout: Duration) -> Res<()> {
        let _ = self.note_secrets().await;
        {
            let scrub = self.scrub();
            if c.text.as_deref().is_some_and(|t| scrub.reveals(t)) || c.url.as_deref().is_some_and(|u| scrub.reveals(u)) {
                return err("A wait cannot name a filled card value.");
            }
            if scrub.document_secret_shown() && (c.text.as_deref().is_some_and(|t| !t.is_empty()) || c.url.as_deref().is_some_and(|u| !u.is_empty())) {
                return err("A wait cannot check page text or the address while the page can show a password or code that CodeBot typed. Use snapshots until it navigates.");
            }
        }
        let deadline = Instant::now() + timeout.clamp(Duration::from_millis(1), Duration::from_secs(30));
        let timed_out = || -> Res<()> { err("Browser wait condition timed out.") };
        loop {
            // While the page swaps documents (a navigation that changes the process) Chrome answers "Not attached to an
            // active page" or says the context is gone: that is "not yet", not a failure of the wait.
            let matches = match self.wait_matches(c, deadline).await {
                Err(e) if is_transient_page_swap(&e.to_string()) => false,
                other => other?,
            };
            if matches {
                if c.state.as_deref() != Some("dom-quiet") {
                    return Ok(());
                }
                match self.dom_quiet(deadline.saturating_duration_since(Instant::now())).await {
                    Ok(()) => {}
                    Err(e) if e.to_string() == "DOM did not become quiet." => return timed_out(),
                    Err(e) => return Err(e),
                }
                let again = match self.wait_matches(c, deadline).await {
                    Err(e) if is_transient_page_swap(&e.to_string()) => false,
                    other => other?,
                };
                if again {
                    return Ok(());
                }
            }
            if Instant::now() >= deadline {
                return timed_out();
            }
            tokio::time::sleep(Duration::from_millis(100).min(deadline.saturating_duration_since(Instant::now()))).await;
        }
    }

    async fn wait_matches(&self, c: &WaitCondition, deadline: Instant) -> Res<bool> {
        let mut matched = true;
        if let Some(u) = c.url.as_deref().filter(|u| !u.is_empty()) {
            matched &= self.url().await?.contains(u);
        }
        if let Some(t) = c.text.as_deref().filter(|t| !t.is_empty()) {
            matched &= self.page_contains(t, deadline).await?;
        }
        if let Some(t) = &c.target {
            let t = match t.clone() {
                Target::Css { selector, nth } => Target::Css { selector, nth: Some(nth.unwrap_or(0)) },
                Target::Role { role, name, exact, nth } => Target::Role { role, name, exact, nth: Some(nth.unwrap_or(0)) },
                Target::Text { text, exact, nth } => Target::Text { text, exact, nth: Some(nth.unwrap_or(0)) },
                other => other,
            };
            let o = ResolveOpts { deadline: Some(deadline), allow_non_actionable_role: true, describe_ambiguity: false };
            if self.resolve_target(&t, &o).await.is_err() {
                matched = false;
            }
        }
        match c.state.as_deref() {
            Some("load") => matched &= self.eval("document.readyState === 'complete'").await? == json!(true),
            Some("domcontentloaded") => matched &= self.eval("document.readyState !== 'loading'").await? == json!(true),
            _ => {}
        }
        Ok(matched)
    }

    /// TS `waitForDomQuietAcrossTargets`.
    async fn dom_quiet(&self, timeout: Duration) -> Res<()> {
        if timeout.is_zero() {
            return err("DOM did not become quiet.");
        }
        let ms = timeout.as_millis().max(1) as u64;
        let expr = DOM_QUIET_SCRIPT.replace("__QUIET__", "250").replace("__SCANNED__", &snapshot::MAX_SCANNED_NODES.to_string()).replace("__DEADLINE__", &ms.to_string());
        let reads = self.captures(MAX_SNAPSHOT_FRAMES, None).into_iter().map(|cap| {
            let expr = expr.clone();
            async move {
                let run = async {
                    let ctx = snapshot::automation_context(self.cdp(), cap.session.as_deref()).await?;
                    self.cdp()
                        .send("Runtime.evaluate", json!({"expression": expr, "contextId": ctx, "awaitPromise": true, "returnByValue": true}), cap.session.as_deref())
                        .await
                };
                match tokio::time::timeout(timeout, run).await {
                    Err(_) => false,
                    Ok(Ok(v)) => v["result"]["value"] == json!(true),
                    Ok(Err(e)) if cap.child && snapshot::is_gone(&e.to_string()) => true,
                    Ok(Err(_)) => false,
                }
            }
        });
        if futures_util::future::join_all(reads).await.iter().all(|ok| *ok) {
            Ok(())
        } else {
            err("DOM did not become quiet.")
        }
    }

    /// Snapshot like TS `BrowserTab.snapshot`: when the page shows busy markers (or is a young empty
    /// document) wait for it to settle, then read again. `budget` is the time left for the whole call.
    pub async fn snapshot_settled(&self, include_text: bool, budget: Duration) -> Res<Snapshot> {
        let deadline = Instant::now() + budget;
        let s = self.sess();
        let (first, probe) = tokio::join!(self.snapshot(include_text), settle::probe_settle(&s));
        let mut snap = first?;
        let Some(probe) = probe else { return Ok(snap) };
        let busy_wait =
            probe.busy && *self.st.settle_timed_out.lock().unwrap() != Some(probe.document);
        let empty_wait = !probe.busy
            && (snap.elements.is_empty() || snap.fallback)
            && probe.empty_wait_ms > 0
            && *self.st.empty_waited.lock().unwrap() != Some(probe.document);
        let left = deadline
            .saturating_duration_since(Instant::now())
            .as_millis()
            .saturating_sub(u128::from(settle::SETTLE_RESERVE_MS)) as u64;
        let wait = if busy_wait {
            settle::SETTLE_BUSY_WAIT_MS
        } else {
            probe.empty_wait_ms
        }
        .min(left);
        if (busy_wait || empty_wait) && wait > 0 {
            if empty_wait {
                *self.st.empty_waited.lock().unwrap() = Some(probe.document);
            }
            let settled = settle::wait_for_settle(&s, empty_wait, wait).await;
            if !settled && busy_wait {
                *self.st.settle_timed_out.lock().unwrap() = Some(probe.document);
            }
            snap = self.snapshot(include_text).await?;
        }
        Ok(snap)
    }

    /// Start the leak guard of a secure submit (TS `will-frame-navigate` handler): a document request whose address carries one
    /// of `secrets` (as is, decoded, or as a query value) is aborted (the page stays, no error page) until `guard_end`.
    pub async fn guard_start(&self, secrets: Vec<String>) -> Res<()> {
        self.live()?;
        let keep_fetch = self.st.baseline_fetch;
        *self.st.guard.lock().unwrap() = Some(NavigationGuard { secrets, leaked: false, keep_fetch });
        for session in self.guard_sessions(keep_fetch) {
            self.cdp()
                .send(
                    "Fetch.enable",
                    json!({"patterns": [{"resourceType": "Document", "requestStage": "Request"}]}),
                    Some(&session),
                )
                .await?;
        }
        Ok(())
    }

    /// Stop the leak guard; true when it refused a request.
    pub async fn guard_end(&self) -> bool {
        let ended = self.st.guard.lock().unwrap().take();
        let Some(guard) = ended else { return false };
        for session in self.guard_sessions(guard.keep_fetch) {
            let _ = self.cdp().send("Fetch.disable", json!({}), Some(&session)).await;
        }
        guard.leaked
    }

    /// The sessions the guard turns `Fetch` on for: the page and its frames in other processes, or (the page already pauses
    /// its documents) only the frames.
    fn guard_sessions(&self, frames_only: bool) -> Vec<String> {
        let mut sessions = if frames_only { vec![] } else { vec![self.st.session.clone()] };
        sessions.extend(self.st.children.lock().unwrap().iter().map(|c| c.session.clone()));
        sessions
    }

    /// Run `declaration(...args)` in the page's automation world (no element); the value comes back by value.
    pub async fn automation_call(&self, declaration: &str, args: Vec<Value>) -> Res<Value> {
        self.live()?;
        let sess = self.sess();
        let ctx = snapshot::automation_context(&sess.cdp, sess.session.as_deref()).await?;
        let r = sess
            .call(
                "Runtime.callFunctionOn",
                json!({"executionContextId": ctx, "functionDeclaration": declaration,
                       "arguments": args.iter().map(|v| json!({"value": v})).collect::<Vec<_>>(),
                       "awaitPromise": true, "returnByValue": true}),
            )
            .await?;
        if let Some(ex) = r.get("exceptionDetails") {
            let d = ex["exception"]["description"].as_str().unwrap_or("");
            return Err(if d.is_empty() { ex["text"].as_str().unwrap_or("Script failed.").to_string() } else { d.to_string() }.into());
        }
        Ok(r["result"]["value"].clone())
    }

    /// Forget the back/forward entries of this tab (TS `navigationHistory.clear()`).
    pub async fn history_clear(&self) -> Res<()> {
        self.live()?;
        self.cdp().send("Page.resetNavigationHistory", json!({}), Some(&self.st.session)).await?;
        Ok(())
    }

    /// Store what the person typed for the HTTP sign-in (Basic, Digest) of `origin` and `realm`, as reported by
    /// `BrowserEvent::HttpSignIn`. The next challenge of the main document uses it (once, match or not); reload the tab after.
    pub fn answer_http_sign_in(&self, answer: signin::SiteAnswer) {
        *self.st.site_answer.lock().unwrap() = Some(answer);
    }

    /// Add the cookies of a sign-in (shape of TS `BrowserSignInCookie`) to the cookie store of this tab's browser context; the
    /// number that Chrome accepted comes back (a cookie it refuses, e.g. `SameSite=None` without `Secure`, is not counted).
    pub async fn set_sign_in_cookies(&self, cookies: &[Value]) -> Res<usize> {
        self.live()?;
        let mut set = 0;
        for cookie in cookies {
            let Some(params) = signin::cookie_params(cookie) else { continue };
            let reply = self.cdp().send("Network.setCookie", params, Some(&self.st.session)).await;
            if matches!(reply, Ok(v) if v["success"] == json!(true)) {
                set += 1;
            }
        }
        Ok(set)
    }

    /// The card/secret scrub of this tab (shared with the host, which applies it to snapshots and titles).
    pub fn scrub(&self) -> std::sync::MutexGuard<'_, crate::scrub::CardValueScrub> {
        self.st.scrub.lock().unwrap()
    }

    /// One pointer, key, paste, cut or IME input from the pane (user view). Runs in order with the
    /// caller; it does not wait for dialogs like agent actions do.
    pub async fn pane_input(&self, input: &crate::pane::PaneInput) -> Res<()> {
        use crate::pane::{PaneInput, PointerAction};
        self.live()?;
        let held = *self.st.view_button.lock().unwrap();
        if let PaneInput::Pointer {
            action,
            x,
            y,
            button,
            ..
        } = input
        {
            *self.st.pointer.lock().unwrap() = Some((Point { x: *x, y: *y }, Some(self.st.session.clone())));
            match action {
                PointerAction::Down => *self.st.view_button.lock().unwrap() = Some(*button),
                PointerAction::Up => *self.st.view_button.lock().unwrap() = None,
                _ => {}
            }
        }
        let world = match input {
            crate::pane::PaneInput::Paste { .. } | crate::pane::PaneInput::Cut { .. } => Some(self.focused_world().await?),
            _ => None,
        };
        self.show_list_in_page(input).await;
        crate::pane::dispatch(&self.sess(), input, held, world.as_ref()).await?;
        if self.st.cursor_watch.load(Ordering::Relaxed)
            && let PaneInput::Pointer { x, y, .. } = input
            && let Ok(cursor) = self.cursor_at(*x, *y).await
        {
            let changed = {
                let mut last = self.st.last_cursor.lock().unwrap();
                let changed = *last != cursor;
                if changed {
                    last.clone_from(&cursor);
                }
                changed
            };
            if changed {
                let _ = self.b.inner.events.send(BrowserEvent::Cursor { target_id: self.st.target_id.clone(), cursor });
            }
        }
        Ok(())
    }

    fn child_session(&self, frame_id: &str) -> Option<String> {
        self.st.children.lock().unwrap().iter().find(|c| c.target_id == frame_id).map(|c| c.session.clone())
    }

    /// TS `#focusedWorld`: follow the focus through frames, also into frames of other processes.
    pub async fn focused_world(&self) -> Res<crate::pane::World> {
        let mut sess = self.sess();
        let mut ctx = snapshot::automation_context(self.cdp(), sess.session.as_deref()).await?;
        for _ in 0..crate::pane::MAX_FOCUSED_FRAME_DEPTH {
            let probe = sess
                .call("Runtime.evaluate", json!({"expression": crate::pane::focused_frame_script(), "contextId": ctx, "returnByValue": false}))
                .await?;
            let oid = probe["result"]["objectId"].as_str().unwrap_or("").to_string();
            if oid.is_empty() {
                break;
            }
            let described = sess.call("DOM.describeNode", json!({"objectId": oid})).await;
            let _ = sess.call("Runtime.releaseObject", json!({"objectId": oid})).await;
            let frame_id = described?["node"]["frameId"].as_str().unwrap_or("").to_string();
            if frame_id.is_empty() {
                break;
            }
            match self.child_session(&frame_id) {
                Some(cs) => {
                    sess = Sess { cdp: self.b.inner.cdp.clone(), session: Some(cs) };
                    ctx = snapshot::automation_context(self.cdp(), sess.session.as_deref()).await?;
                }
                None => ctx = snapshot::frame_automation_context(self.cdp(), &frame_id, sess.session.as_deref()).await?,
            }
        }
        Ok(crate::pane::World { sess, ctx })
    }

    /// TS `clickTargetAt`: role and name of the control under a user click (`in_page`) or under the pointer
    /// (`!in_page`), looked up through frames; `None` for passwords, nothing hit, or after 1 s.
    pub async fn click_target_at(&self, x: f64, y: f64, in_page: bool) -> Option<(String, String)> {
        let at = in_page.then_some((x, y));
        let read = self.read_through_frames(at, (!in_page).then_some((x, y)), |point| {
            CLICK_SCRIPT.replace("__POINT__", point).replace("__HOVER__", if in_page { "false" } else { "true" })
        });
        let (_, found) = tokio::time::timeout(Duration::from_secs(1), read).await.ok()?.ok()?;
        let role = step_text(found["role"].as_str()?);
        (!role.is_empty()).then(|| (role, step_text(found["name"].as_str().unwrap_or(""))))
    }

    async fn read_through_frames(&self, start: Option<(f64, f64)>, screen: Option<(f64, f64)>, script: impl Fn(&str) -> String) -> Res<(crate::pane::World, Value)> {
        let mut sess = self.sess();
        let mut ctx = snapshot::automation_context(self.cdp(), sess.session.as_deref()).await?;
        let mut point = start;
        for _ in 0..=8 {
            let at = point.map_or("null".to_string(), |(x, y)| json!({"x": x, "y": y}).to_string());
            let read = sess.call("Runtime.evaluate", json!({"expression": script(&at), "contextId": ctx, "returnByValue": true})).await?;
            let v = &read["result"]["value"];
            let (Some(left), Some(top)) = (v["frameLeft"].as_f64(), v["frameTop"].as_f64()) else {
                return Ok((crate::pane::World { sess, ctx }, v.clone()));
            };
            let owner = sess
                .call("Runtime.evaluate", json!({"expression": "(() => { const frame = globalThis.__codebotClickFrame; globalThis.__codebotClickFrame = null; return frame; })()", "contextId": ctx, "returnByValue": false}))
                .await?;
            let oid = owner["result"]["objectId"].as_str().unwrap_or("").to_string();
            if oid.is_empty() {
                return err("The frame at this point is not available.");
            }
            let described = sess.call("DOM.describeNode", json!({"objectId": oid})).await;
            let _ = sess.call("Runtime.releaseObject", json!({"objectId": oid})).await;
            let frame_id = described?["node"]["frameId"].as_str().unwrap_or("").to_string();
            if frame_id.is_empty() {
                return err("The frame at this point is not available.");
            }
            let inner = point.map(|(x, y)| (x - left, y - top));
            match self.child_session(&frame_id) {
                None => {
                    ctx = snapshot::frame_automation_context(self.cdp(), &frame_id, sess.session.as_deref()).await?;
                    point = inner;
                }
                Some(cs) => {
                    sess = Sess { cdp: self.b.inner.cdp.clone(), session: Some(cs) };
                    ctx = snapshot::automation_context(self.cdp(), sess.session.as_deref()).await?;
                    point = screen.or(inner);
                }
            }
        }
        err("The frames at this point are too deep.")
    }

    async fn show_list_in_page(&self, input: &crate::pane::PaneInput) {
        use crate::pane::{KeyAction, PaneInput, PointerAction};
        let point = match input {
            PaneInput::Pointer { action: PointerAction::Down, button: Button::Left, x, y, .. } => Some((*x, *y)),
            PaneInput::Key { action: KeyAction::Down, key, .. } if matches!(key.as_str(), " " | "ArrowDown" | "ArrowUp") => None,
            _ => return,
        };
        self.run_at(point, LIST_SCRIPT).await;
    }

    async fn run_at(&self, point: Option<(f64, f64)>, script: &str) -> Option<crate::pane::World> {
        let run = self.read_through_frames(point, None, |at| ELEMENT_SCRIPT.replace("__POINT__", at).replace("__SCRIPT__", script.trim()));
        Some(tokio::time::timeout(PAGE_WAIT, run).await.ok()?.ok()?.0)
    }

    pub async fn watch_context_menu(&self, input: &crate::pane::PaneInput) {
        use crate::pane::{PaneInput, PointerAction};
        if let PaneInput::Pointer { action: PointerAction::Down, button: Button::Right, x, y, .. } = input {
            let world = self.run_at(Some((*x, *y)), MENU_SCRIPT).await;
            *self.st.menu_world.lock().unwrap() = world;
        }
    }

    pub async fn context_menu(&self, input: &crate::pane::PaneInput) -> Value {
        use crate::pane::{PaneInput, PointerAction};
        let PaneInput::Pointer { action: action @ (PointerAction::Down | PointerAction::Up), button: Button::Right, .. } = input else { return Value::Null };
        let Some(world) = self.st.menu_world.lock().unwrap().take() else { return Value::Null };
        let take = "(() => { const menu = globalThis.__codebotMenu ?? null; globalThis.__codebotMenu = null; return menu; })()";
        let read = world.sess.call("Runtime.evaluate", json!({"expression": take, "contextId": world.ctx, "returnByValue": true}));
        let menu = match tokio::time::timeout(PAGE_WAIT, read).await {
            Ok(Ok(read)) => read["result"]["value"].clone(),
            _ => Value::Null,
        };
        if menu.is_null() && *action == PointerAction::Down {
            *self.st.menu_world.lock().unwrap() = Some(world);
        }
        menu
    }

    /// Selected text of the focused field (None when longer than `max` or a password).
    pub async fn selection_text(&self, max: usize) -> Res<Option<String>> {
        self.live()?;
        let world = self.focused_world().await?;
        crate::pane::selection_text(&world, max).await
    }

    pub async fn drag(&self, from_ref: &str, to_ref: &str) -> Res<ActionOutcome> {
        self.drag_targets(&Target::Ref(from_ref.to_string()), &Target::Ref(to_ref.to_string())).await
    }

    /// TS `drag`: both ends resolve first (an ambiguous end fails before any input), then both must be in one frame.
    pub async fn drag_targets(&self, from: &Target, to: &Target) -> Res<ActionOutcome> {
        let opts = ResolveOpts::default();
        let a = self.resolve_target(from, &opts).await?;
        assert_before(opts.deadline)?;
        let b = self.resolve_target(to, &opts).await?;
        assert_before(opts.deadline)?;
        if a.frame != b.frame {
            return err("Cross-frame drag is not supported.");
        }
        if opts.deadline.is_some() {
            // TS reads both ends twice (the second time without scrolling): refs are re-checked each time.
            let a2 = self.resolve_target(from, &opts).await?;
            assert_before(opts.deadline)?;
            let b2 = self.resolve_target(to, &opts).await?;
            assert_before(opts.deadline)?;
            let _ = (a2, b2);
        }
        let s = self.sess_of(&a);
        self.run_input(async move {
            match (a.node, b.node) {
                (Some(x), Some(y)) => actions::drag(&s, x, y, None).await,
                _ => {
                    let end = |r: &Resolved| {
                        let (s, node, p) = (s.clone(), r.node, Point { x: r.x, y: r.y });
                        async move {
                            match node {
                                Some(n) => actions::element_point(&s, n, true, true).await,
                                None => Ok(p),
                            }
                        }
                    };
                    let (f, t) = (end(&a).await?, end(&b).await?);
                    actions::drag_points(&s, f, t, None).await
                }
            }
        })
        .await
    }

    pub async fn upload_files(&self, r: &str, paths: &[String]) -> Res<()> {
        self.upload_target(&Target::Ref(r.to_string()), paths).await
    }

    /// Runs `declaration` with the element of `t` as `this` (app side card fill of a hosted page): the element gets the
    /// focus first when `focus` is set, and `insert_text` is typed into it afterwards (`Input.insertText`, so the text goes
    /// to the focused field in its own frame process). The function runs in the automation world; its value is returned.
    pub async fn node_call(
        &self,
        t: &Target,
        declaration: &str,
        args: Vec<Value>,
        focus: bool,
        insert_text: Option<&str>,
    ) -> Res<Value> {
        self.node_call_with(t, declaration, args, NodeCallOptions { focus, insert_text, ..Default::default() }).await
    }

    /// `node_call` with the extra options of the secure fill: `frame_world` runs in the world of the frame that owns the
    /// element (TS `#nodeFrameContextId`), `through` first runs a function on the element that returns another element
    /// (the hidden password of a form) and `declaration` then runs on that one.
    pub async fn node_call_with(
        &self,
        t: &Target,
        declaration: &str,
        args: Vec<Value>,
        o: NodeCallOptions<'_>,
    ) -> Res<Value> {
        self.live()?;
        let (n, s) = self.resolve_element(t).await?;
        if o.focus {
            s.call("DOM.focus", json!({"backendNodeId": n})).await?;
        }
        let ctx = if o.frame_world {
            match actions::node_frame_context(&s, n).await {
                Some(c) => Some(c),
                None => return err("Element is not in a frame of this page."),
            }
        } else {
            None
        };
        let value = match o.through {
            None => actions::call_on_node(&s, n, declaration, args, ctx).await?,
            Some(through) => actions::call_through_node(&s, n, through, declaration, args, ctx).await?,
        };
        if let Some(text) = o.insert_text {
            s.call("Input.insertText", json!({"text": text})).await?;
        }
        Ok(value)
    }

    pub async fn upload_target(&self, t: &Target, paths: &[String]) -> Res<()> {
        self.live()?;
        let (n, s) = self.resolve_element(t).await?;
        self.st.pressed.lock().unwrap().take();
        let sent = actions::upload_files(&s, n, paths).await;
        self.st.chooser_sessions.lock().unwrap().retain(|on| Some(on) != s.session.as_ref());
        sent
    }

    /// A file window that a press or a key of a person opens goes to `view`, the remote view that sent it (`None`: the
    /// app's own pane).
    pub async fn expect_file_chooser(&self, input: &crate::pane::PaneInput, view: Option<u64>) {
        use crate::pane::{KeyAction, PaneInput, PointerAction};
        if !matches!(input, PaneInput::Pointer { action: PointerAction::Down, .. } | PaneInput::Key { action: KeyAction::Down, .. }) {
            return;
        }
        *self.st.pressed.lock().unwrap() = Some((Instant::now(), view));
        let mut sessions = vec![self.st.session.clone()];
        sessions.extend(self.st.children.lock().unwrap().iter().map(|c| c.session.clone()));
        sessions.retain(|session| !self.st.chooser_sessions.lock().unwrap().contains(session));
        let intercept = async {
            for session in sessions {
                let s = Some(session.as_str());
                self.cdp().send("Page.enable", json!({}), s).await?;
                self.cdp().send("Page.setInterceptFileChooserDialog", json!({"enabled": true}), s).await?;
                self.st.chooser_sessions.lock().unwrap().push(session);
            }
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
        };
        let _ = tokio::time::timeout(PAGE_WAIT, intercept).await;
    }

    pub async fn choose_files(&self, session: &str, input: &str, paths: &[String]) -> Res<()> {
        self.live()?;
        let sess = Sess { cdp: self.b.inner.cdp.clone(), session: Some(session.to_string()) };
        let body = if paths.is_empty() {
            "function() { this.dispatchEvent(new Event('cancel', { bubbles: true })); }"
        } else {
            "function() { this.files = new DataTransfer().files; }"
        };
        let mut sent = sess.call("Runtime.callFunctionOn", json!({"objectId": input, "functionDeclaration": body})).await;
        if !paths.is_empty() {
            sent = sess.call("DOM.setFileInputFiles", json!({"objectId": input, "files": paths})).await;
        }
        let _ = sess.call("Runtime.releaseObject", json!({"objectId": input})).await;
        sent.map(|_| ())
    }

    pub async fn drop_files(&self, x: f64, y: f64, paths: &[String]) -> Res<()> {
        self.live()?;
        let (s, data) = (self.sess(), json!({"items": [], "files": paths, "dragOperationsMask": 19}));
        for (kind, wait) in [("dragEnter", 0), ("dragOver", 100), ("dragOver", 50), ("drop", 0)] {
            s.call("Input.dispatchDragEvent", json!({"type": kind, "x": x, "y": y, "data": data})).await?;
            tokio::time::sleep(Duration::from_millis(wait)).await;
        }
        Ok(())
    }

    /// Ambiguity text (own text and list-item text) for refs of the last snapshot.
    pub async fn describe_refs(
        &self,
        refs: &[String],
    ) -> Res<Vec<Option<snapshot::TargetCandidateText>>> {
        // One batch per session (the page, then each frame process); answers keep the order of `refs`.
        type Group = (Option<String>, Vec<(usize, i64)>);
        let mut groups: Vec<Group> = vec![];
        for (i, r) in refs.iter().enumerate() {
            let (rec, s) = self.resolve(r)?;
            match groups.iter_mut().find(|g| g.0 == s.session) {
                Some(g) => g.1.push((i, rec.backend_node_id)),
                None => groups.push((s.session, vec![(i, rec.backend_node_id)])),
            }
        }
        let mut out: Vec<Option<snapshot::TargetCandidateText>> = vec![None; refs.len()];
        for (session, items) in groups {
            let ids: Vec<i64> = items.iter().map(|x| x.1).collect();
            let found = snapshot::describe_target_candidates(self.cdp(), session.as_deref(), &ids).await?;
            for ((i, _), d) in items.iter().zip(found) {
                out[*i] = d;
            }
        }
        Ok(out)
    }

    pub(crate) fn token(&self) -> CancellationToken {
        self.st.token.clone()
    }
}
