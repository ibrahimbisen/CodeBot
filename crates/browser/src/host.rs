//! Line-JSON host: one request per line on stdin `{"id":1,"method":"launch","params":{}}`, one reply
//! per line on stdout `{"id":1,"ok":true,"result":..}` or `{"id":1,"ok":false,"error":{"code","message"}}`, plus events
//! `{"event":"browser","payload":{"kind":"tab.created",..}}`. Logs go to stderr. Method names are the same in the TS adapter.
use crate::{
    Res, cookie_import, download, err,
    input::Button,
    launch::LaunchOpts,
    profiles::{self, ProxyConnection, ProxyPlan, TabSession},
    recorder::{self, Recorder, StopReason},
    relay::{self, Relay},
    screencast::{Frame, Screencast, ScreencastOpts},
    snapshot,
    target::{ResolveOpts, Target},
    text::slice16,
    challenge::{self, TabChallenge},
    tablimits::{self, ControlSession, TabLimits, TabMeta},
    tab::{
        ActionOutcome, Browser, BrowserEvent, BrowserOpts, DialogPolicy, ImageFormat, Tab,
        WaitCondition, WaitUntil,
    },
};
use base64::Engine;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use std::sync::Mutex as StdMutex;
use tokio::sync::{Mutex, broadcast, mpsc};

/// The future of one host method, on the heap.
type ArmFuture<'a> = std::pin::Pin<Box<dyn std::future::Future<Output = Res<Value>> + Send + 'a>>;

/// One arm of [`Host::handle_inner`] as its own boxed future, made in this frame and not in the caller's. In a debug
/// build every arm of a large `match` keeps its own stack slots, so the inline arms gave `handle_inner` a 420 KB stack
/// frame and the Tauri shell overflowed its 2 MiB `tokio-rt-worker` stack at `browser:open` (QA-E2E `tauri-port-4`).
/// Test: `tests/app_stack.rs`.
#[inline(never)]
fn arm<'a, F, Fut>(make: F) -> ArmFuture<'a>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Res<Value>> + Send + 'a,
{
    Box::pin(make())
}

/// One running screencast of a tab, shared by the pane (events) and the recorder (frames).
struct Feed {
    tx: broadcast::Sender<Arc<Frame>>,
    cast: Screencast,
    pane: Arc<AtomicBool>,
}

pub struct Host {
    pub(crate) browser: Mutex<Option<Browser>>,
    pub(crate) tabs: Mutex<HashMap<String, Tab>>,
    feeds: Mutex<HashMap<String, Feed>>,
    recorder: Mutex<Option<Recorder>>,
    pub(crate) out: mpsc::Sender<Value>,
    forwarder: Mutex<Option<tokio::task::JoinHandle<()>>>,
    pub(crate) relay: Mutex<Option<Relay>>,
    /// Tab bookkeeping for the per-agent limits and the idle close (std mutex: never held across an await).
    pub(crate) limits: Arc<StdMutex<TabLimits>>,
    /// Running control sessions and running threads, pushed by the caller with `tabsControl`.
    control: Arc<StdMutex<Control>>,
    challenges: Mutex<HashMap<String, TabChallenge>>,
    pub(crate) sweeper: Mutex<Option<tokio::task::JoinHandle<()>>>,
    pub(crate) ext: crate::host_ext::Ext,
    /// The parameters of `launch`: the browser starts with them on demand (lazy launch, after an idle close or a crash).
    launch_params: Mutex<Option<Value>>,
    /// Held while the browser starts or stops, so two callers never start two browsers.
    starting: Mutex<()>,
    /// Watches the running browser's DevTools connection: a browser that ends on its own is cleaned up and reported.
    gone_watch: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Closes the browser after `browserIdleCloseMs` without tabs (`launch`); it starts again with the next tab.
    idle_watch: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Since when the browser has had no tab, downloads or tab openings (idle close).
    idle_since: StdMutex<Option<tokio::time::Instant>>,
    /// `openTab` calls running now (the idle close waits for them).
    opening: std::sync::atomic::AtomicUsize,
    /// Session cookies of a browser closed for being idle, set again in the next one (memory only, never logged).
    kept_session_cookies: StdMutex<Vec<Value>>,
    /// An import of the Electron browser's cookies is running (`cookie_import`).
    importing: Arc<AtomicBool>,
    /// Pane frames for an in-process caller ([`Host::pane_frames`]): the JPEG bytes, no base64 event.
    pane_frames: broadcast::Sender<PaneFrame>,
    /// Set by [`Host::pane_frames`]: pane frames go to `pane_frames` and not to `screencast.frame` events.
    raw_frames: Arc<AtomicBool>,
}

/// One frame of a tab's pane screencast for an in-process caller (`Host::pane_frames`).
#[derive(Clone)]
pub struct PaneFrame {
    pub tab_id: String,
    pub frame: Arc<Frame>,
}

const IDLE_TAB_REST_MS: u64 = 60_000;

#[derive(Default)]
struct Control {
    sessions: Vec<ControlSession>,
    running: std::collections::HashSet<String>,
}

/// The address of a `proxyConnection` launch option (the `profileProxy` of a profile, its password opened).
fn proxy_connection_address(c: &Value) -> Option<profiles::ProxyAddress> {
    let text = |name: &str| c[name].as_str().filter(|v| !v.is_empty()).map(String::from);
    let port = c["port"].as_u64().filter(|p| (1..=65_535).contains(p))? as u32;
    let host = text("host")?;
    Some(profiles::ProxyAddress { scheme: profiles::ProxyScheme::parse(c["scheme"].as_str()?)?, host, port, username: text("username"), password: text("password") })
}

/// The session of `launch` (`session: {kind: "profile", profileId} | {kind: "agent", key}`), if any.
fn session_of(p: &Value) -> Option<TabSession> {
    let kind = p["session"]["kind"].as_str()?;
    Some(if kind == "profile" { TabSession::Profile { profile_id: s(&p["session"], "profileId") } } else { TabSession::Agent { key: s(&p["session"], "key") } })
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Run `tick(now_ms)` every `every` until it returns false. `now_ms` is `start_ms` plus the time elapsed on the tokio clock,
/// so a paused test clock drives it.
pub async fn sweep_loop<F, Fut>(every: Duration, start_ms: u64, mut tick: F)
where
    F: FnMut(u64) -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let t0 = tokio::time::Instant::now();
    loop {
        tokio::time::sleep(every).await;
        let now = start_ms + t0.elapsed().as_millis() as u64;
        if !tick(now).await {
            break;
        }
    }
}

fn opt(p: &Value, k: &str) -> Option<String> {
    p[k].as_str().filter(|v| !v.is_empty()).map(String::from)
}

/// Event line: `{"event":"browser","payload":{"kind":"tab.created",...}}` (same shape as the remote host).
pub fn event(kind: &str, mut params: Value) -> Value {
    params["kind"] = json!(kind);
    json!({"event": "browser", "payload": params})
}

fn s(p: &Value, k: &str) -> String {
    p[k].as_str().unwrap_or("").to_string()
}
pub(crate) fn need<'a>(p: &'a Value, k: &str) -> Res<&'a str> {
    match p[k].as_str() {
        Some(v) if !v.is_empty() => Ok(v),
        _ => err(format!("missing parameter: {k}")),
    }
}

fn outcome(o: ActionOutcome) -> Value {
    match o {
        ActionOutcome::Done => json!({"ok": true}),
        ActionOutcome::DialogOpened(d) => {
            json!({"ok": true, "dialog": {"type": d.kind, "message": d.message, "defaultPrompt": d.default_prompt}})
        }
    }
}

fn detected_json(d: &challenge::Detected) -> Value {
    json!({"vendor": d.vendor, "kind": d.kind.as_str(), "signal": d.signal, "puzzle": d.puzzle,
           "checkbox": d.checkbox.map(|c| json!({"x": challenge::num(c.x), "y": challenge::num(c.y)}))})
}

/// The target of an action: `target` (TS `BrowserTarget` object or a ref string), else the flat `ref` or `x` + `y`.
fn target(p: &Value) -> Res<Target> {
    match Target::from_params(p, "target")? {
        Some(t) => Ok(t),
        None => err("missing parameter: target (ref, point, css, role or text)"),
    }
}

fn texts(list: &Value) -> Vec<String> {
    list.as_array().into_iter().flatten().filter_map(|text| text.as_str().map(String::from)).collect()
}

fn button(p: &Value) -> Button {
    match p["button"].as_str() {
        Some("right") => Button::Right,
        Some("middle") => Button::Middle,
        _ => Button::Left,
    }
}

impl Host {
    /// TS `pageStatus().focus`: the focused element of the page (frames in other processes show up as the frame element).
    async fn focus_of(&self, t: &Tab) -> Res<Value> {
        let f = snapshot::collect_focus(t.cdp(), Some(t.session())).await?;
        Ok(match f {
            Some(mut f) => {
                f["name"] = json!(t.scrub().text(f["name"].as_str().unwrap_or("")));
                f
            }
            None => Value::Null,
        })
    }

    pub fn new(out: mpsc::Sender<Value>) -> Arc<Host> {
        Arc::new(Host {
            browser: Mutex::new(None),
            tabs: Mutex::default(),
            feeds: Mutex::default(),
            recorder: Mutex::new(None),
            out,
            forwarder: Mutex::new(None),
            relay: Mutex::new(None),
            limits: Arc::default(),
            control: Arc::default(),
            challenges: Mutex::default(),
            sweeper: Mutex::new(None),
            ext: crate::host_ext::Ext::new(),
            launch_params: Mutex::new(None),
            starting: Mutex::new(()),
            gone_watch: Mutex::new(None),
            idle_watch: Mutex::new(None),
            idle_since: StdMutex::new(None),
            opening: std::sync::atomic::AtomicUsize::new(0),
            kept_session_cookies: StdMutex::new(Vec::new()),
            importing: Arc::default(),
            pane_frames: broadcast::channel(16).0,
            raw_frames: Arc::default(),
        })
    }

    /// The pane frames of every tab as JPEG bytes, for a caller in the same process (the Tauri app). From the first
    /// call on, pane frames are no longer sent as base64 `screencast.frame` events.
    pub fn pane_frames(&self) -> broadcast::Receiver<PaneFrame> {
        self.raw_frames.store(true, Ordering::Relaxed);
        self.pane_frames.subscribe()
    }

    /// The running browser (the host's own parts, and tests that look at its connection).
    pub async fn browser(&self) -> Res<Browser> {
        match self.running_browser().await {
            Some(b) => Ok(b),
            None => err("The browser is not launched."),
        }
    }

    /// The running browser, if any. The lock is free when this answers: `launch` takes it after `launch_params`.
    async fn running_browser(&self) -> Option<Browser> {
        self.browser.lock().await.clone()
    }

    /// The tab handle without waking, thawing or counting a use (internal bookkeeping).
    pub(crate) async fn tab_raw(&self, id: &str) -> Res<Tab> {
        if let Some(t) = self.tabs.lock().await.get(id) {
            return Ok(t.clone());
        }
        let t = self.browser().await?.attach(id).await?;
        self.tabs.lock().await.insert(id.into(), t.clone());
        Ok(t)
    }

    /// The tab for an operation: counts as a use (`lastUsedAt`), wakes a sleeping tab and thaws a frozen one.
    async fn tab(&self, p: &Value) -> Res<Tab> {
        let id = need(p, "tabId")?;
        let t = self.tab_raw(id).await?;
        self.resume(t.target_id(), Self::now_of(p)).await?;
        let _ = t.keep_visible(true).await;
        Ok(t)
    }

    /// Close one tab and drop everything the host keeps for it. A tab that is already gone is fine.
    async fn close_by_id(&self, id: &str) -> Res<()> {
        let t = self.tab_raw(id).await?;
        let id = t.target_id().to_string();
        self.forget_location(&id);
        self.ext.sleeping.lock().await.remove(&id);
        if let Some(r) = self.recorder.lock().await.clone() {
            r.discard(&id).await;
        }
        if let Some(f) = self.feeds.lock().await.remove(&id) {
            f.cast.stop().await;
        }
        self.tabs.lock().await.remove(&id);
        self.challenges.lock().await.remove(&id);
        let private_context = self.limits.lock().unwrap_or_else(|e| e.into_inner()).remove_with_context(&id);
        let closed = t.close().await;
        if let Some(context) = private_context {
            self.end_private_context(&context).await;
        }
        closed
    }

    async fn end_private_context(&self, context: &str) {
        if let Ok(browser) = self.browser().await
            && let Err(e) = browser.dispose_context(context).await
        {
            eprintln!("browser: unable to close a private context: {e}");
        }
    }

    /// Close tabs the limits chose; one that fails to close is logged and skipped (TS: `Effect.ignore`).
    async fn close_chosen(&self, ids: &[String]) {
        for id in ids {
            if let Err(e) = self.close_by_id(id).await {
                eprintln!("browser: unable to close a free tab: {e}");
            }
        }
    }

    fn sessions(&self) -> (Vec<ControlSession>, std::collections::HashSet<String>) {
        let c = self.control.lock().unwrap_or_else(|e| e.into_inner());
        (c.sessions.clone(), c.running.clone())
    }

    /// One idle sweep (`#closeIdleAgentTabs`): returns the closed family heads.
    async fn sweep_idle(&self, idle_ms: Option<u64>, now: u64) -> Vec<String> {
        let (sessions, _) = self.sessions();
        let mut chosen = vec![];
        let heads = self.limits.lock().unwrap_or_else(|e| e.into_inner()).close_idle(idle_ms, &sessions, now, &mut |id| chosen.push(id.to_string()));
        self.close_chosen(&chosen).await;
        heads
    }

    pub async fn rest_idle_tabs(&self, now: u64) -> Vec<String> {
        let watched: std::collections::HashSet<String> = self.feeds.lock().await.keys().cloned().collect();
        let last_use = |id: &str| self.limits.lock().unwrap_or_else(|e| e.into_inner()).get(id).filter(|t| !t.held).map(|t| t.last_used_at);
        let ids = self.limits.lock().unwrap_or_else(|e| e.into_inner()).ids();
        let mut rested = vec![];
        for id in ids.into_iter().filter(|id| !watched.contains(id)) {
            let Some(used) = last_use(&id).filter(|used| now.saturating_sub(*used) >= IDLE_TAB_REST_MS) else { continue };
            let Ok(t) = self.tab_raw(&id).await else { continue };
            if !t.kept_visible() || t.keep_visible(false).await.is_err() {
                continue;
            }
            if last_use(&id) == Some(used) {
                rested.push(id);
            } else {
                let _ = t.keep_visible(true).await;
            }
        }
        rested
    }

    async fn recorder(&self) -> Res<Recorder> {
        match self.recorder.lock().await.clone() {
            Some(r) => Ok(r),
            None => err("The browser is not launched."),
        }
    }

    /// Start the tab's screencast once; the pane and the recorder both read from it. `pane`: the pane wants frames from
    /// the first one on (set before the cast starts, so its first frame is not lost). A cast that runs already starts
    /// again for the pane: a page that does not change sends no other frame.
    async fn ensure_feed(&self, t: &Tab, p: &Value, pane_on: bool) -> Res<()> {
        let id = t.target_id().to_string();
        let running = self.feeds.lock().await.get(&id).map(|f| {
            f.pane.fetch_or(pane_on, Ordering::Relaxed);
            f.cast.recast()
        });
        if let Some(cast) = running {
            return if pane_on { cast.run().await } else { Ok(()) };
        }
        let (tx, _) = broadcast::channel(8);
        let pane = Arc::new(AtomicBool::new(pane_on));
        let (out, tid, tx2, pane2) = (self.out.clone(), id.clone(), tx.clone(), pane.clone());
        let (raw, raw_tx) = (self.raw_frames.clone(), self.pane_frames.clone());
        let o = ScreencastOpts {
            quality: p["quality"].as_u64().unwrap_or(60).clamp(1, 100) as u8,
            max_width: p["maxWidth"].as_u64().unwrap_or(1280) as u32,
            max_height: p["maxHeight"].as_u64().unwrap_or(800) as u32,
            ..Default::default()
        };
        let cast = Screencast::start(t, o, move |f| {
            let f = Arc::new(f);
            if pane2.load(Ordering::Relaxed) {
                if raw.load(Ordering::Relaxed) {
                    let _ = raw_tx.send(PaneFrame { tab_id: tid.clone(), frame: f.clone() });
                } else {
                    // Never block the CDP reader: a full queue drops the frame (newer ones follow).
                    let _ = out.try_send(event("screencast.frame", json!({"tabId": tid, "sequence": f.sequence, "width": f.width, "height": f.height,
                        "data": base64::engine::general_purpose::STANDARD.encode(&f.jpeg)})));
                }
            }
            let _ = tx2.send(f);
        })
        .await?;
        self.feeds.lock().await.insert(id, Feed { tx, cast, pane });
        Ok(())
    }

    /// Every reader of the tab's running cast gets a frame now, also when the page does not change.
    async fn refresh_feed(&self, id: &str) -> Res<()> {
        let running = self.feeds.lock().await.get(id).map(|f| f.cast.recast());
        match running {
            Some(cast) => cast.run().await,
            None => Ok(()),
        }
    }

    /// The pane (`recording == false`) or the recorder (`true`) no longer needs frames; stop the cast when neither does.
    async fn release_feed(&self, id: &str, recording: bool) {
        let idle = {
            let feeds = self.feeds.lock().await;
            let Some(f) = feeds.get(id) else { return };
            if !recording {
                f.pane.store(false, Ordering::Relaxed);
            }
            let rec_on = match self.recorder.lock().await.as_ref() {
                Some(r) => r.is_recording(id),
                None => false,
            };
            !f.pane.load(Ordering::Relaxed) && !rec_on
        };
        if idle && let Some(f) = self.feeds.lock().await.remove(id) {
            f.cast.stop().await;
        }
    }

    /// The folder of the downloaded browsers: `chromeRoot` of the call, else of `launch`, else the app data folder.
    async fn chrome_root(&self, p: &Value) -> PathBuf {
        let launch = self.launch_params.lock().await.clone().unwrap_or(Value::Null);
        match p["chromeRoot"].as_str().filter(|v| !v.is_empty()).or_else(|| launch["chromeRoot"].as_str().filter(|v| !v.is_empty())) {
            Some(r) => r.into(),
            None => download::default_root(std::env::consts::OS, &|name| std::env::var(name).ok()),
        }
    }

    /// The program to start for the `launch` parameters `p` (see `download::choose_browser`) and its kind (`brave`,
    /// `chrome`, `edge`, `chromium`, `downloaded`, `explicit`). A download (`download:true`, only after the person agreed)
    /// is not done here; its error says so.
    fn browser_program(&self, p: &Value) -> Res<(PathBuf, &'static str)> {
        let root: PathBuf = match p["chromeRoot"].as_str().filter(|v| !v.is_empty()) {
            Some(r) => r.into(),
            None => download::default_root(std::env::consts::OS, &|name| std::env::var(name).ok()),
        };
        let explicit = p["chromePath"].as_str().filter(|v| !v.is_empty()).map(PathBuf::from);
        // `systemChrome:true`: installed browsers, in the order of `browserOrder` (default Brave, Chrome, Edge, Chromium).
        let order = download::parse_order(p["browserOrder"].as_str().unwrap_or(""));
        // `CODEBOT_BROWSER_SYSTEM=0` in the host's environment (tests, e2e) forbids installed browsers whatever the caller sends.
        let system_allowed = download::system_browsers_allowed(&|name| std::env::var(name).ok());
        let installed = if p["systemChrome"] == json!(true) && system_allowed { download::find_installed(&order) } else { None };
        let kind = installed.as_ref().map(|(k, _)| k.name());
        let can_download = download::shell_pin_for(std::env::consts::OS, std::env::consts::ARCH).is_ok();
        match download::choose_browser(explicit.as_deref(), installed.map(|(_, exe)| exe), download::find_downloaded(&root), p["download"] == json!(true), can_download) {
            // An installed browser comes before the downloaded one, so `kind` is set exactly when one was chosen.
            download::Choice::Use(exe) => Ok((exe, if explicit.is_some() { "explicit" } else { kind.unwrap_or("downloaded") })),
            download::Choice::Download => Ok((PathBuf::new(), "download")),
            download::Choice::ExplicitMissing(path) => err(format!("The browser program was not found: {}", path.display())),
            download::Choice::Missing => err(format!(
                "{}: install Brave, Google Chrome, Microsoft Edge or Chromium, or let the app download Chrome Headless Shell{}.",
                download::NO_BROWSER,
                if can_download { "" } else { " (no build for this computer)" }
            )),
        }
    }

    /// The profile folder of the `launch` parameters: an explicit folder, or a tab session (`{"kind":"agent","key"}` /
    /// `{"kind":"profile","profileId"}`) under `profilesRoot`. Never a profile of the person's own browsers.
    fn profile_of(&self, p: &Value) -> Res<PathBuf> {
        let profile = match session_of(p) {
            Some(sess) => profiles::profile_dir(&PathBuf::from(need(p, "profilesRoot")?), &sess).ok_or("The browser session id is not valid.")?,
            None => PathBuf::from(need(p, "profile")?),
        };
        if download::is_personal_profile(std::env::consts::OS, &profile, &|name| std::env::var(name).ok()) {
            return err("The agents' browser never uses a profile of your own browser: choose another profile folder.");
        }
        Ok(profile)
    }

    /// The browser, started now with the `launch` parameters when it is not running (after a lazy launch, an idle close
    /// or a crash). Two callers at once start one browser.
    pub(crate) async fn ensure_browser(self: &Arc<Self>) -> Res<Browser> {
        if let Some(b) = self.browser.lock().await.clone()
            && !b.is_gone()
        {
            return Ok(b);
        }
        let _starting = self.starting.lock().await;
        let current = self.browser.lock().await.clone();
        match current {
            Some(b) if !b.is_gone() => return Ok(b),
            // Ended a moment ago and not cleaned up yet (`browser_lost` waits for this lock).
            Some(_) => self.stop_browser_parts(Some("crashed")).await,
            None => {}
        }
        let Some(p) = self.launch_params.lock().await.clone() else {
            return err("The browser is not launched.");
        };
        self.start_browser(&p).await?;
        self.browser().await
    }

    /// Start the browser with the `launch` parameters `p` (the caller holds `starting`). A start that fails half way
    /// leaves nothing running (relay, browser, watchers).
    async fn start_browser(self: &Arc<Self>, p: &Value) -> Res<Value> {
        let started = self.start_browser_inner(p).await;
        if started.is_err() {
            self.stop_browser_parts(None).await;
        }
        started
    }

    /// Program, profile, proxy, events, sweeps, identity, location (see `start_browser`).
    async fn start_browser_inner(self: &Arc<Self>, p: &Value) -> Res<Value> {
        let p = p.clone();
        let exe = match self.browser_program(&p)? {
            (_, "download") => {
                let root = self.chrome_root(&p).await;
                tokio::task::spawn_blocking(move || download::ensure_headless_shell(&root, &|_, _| {})).await??
            }
            (exe, _) => exe,
        };
        let profile = self.profile_of(&p)?;
        // Proxy: a ready `--proxy-server` value, a stored address text (`proxyAddress`), or a profile's proxy
        // (`proxyConnection`: `{scheme, host, port, username, password}`, the tab sessions of the app).
        let (mut proxy, mut proxy_sign_in) = (p["proxy"].as_str().map(String::from), None);
        let address = match (p["proxyAddress"].as_str(), p.get("proxyConnection").filter(|c| c.is_object())) {
            (Some(text), _) => Some(profiles::parse_proxy_address(text).ok_or("The proxy address is not valid.")?),
            (None, Some(c)) => Some(proxy_connection_address(c).ok_or("The proxy address is not valid.")?),
            (None, None) => None,
        };
        if let Some(address) = address {
            match profiles::proxy_plan(&ProxyConnection::Address { proxy_id: String::new(), address: address.clone() }) {
                ProxyPlan::Direct { rules, sign_in } => (proxy, proxy_sign_in) = (Some(rules), sign_in),
                ProxyPlan::NeedsRelay => {
                    let exit = relay::socks_exit(&address.host, address.port, address.username.as_deref().unwrap_or(""), address.password.as_deref().unwrap_or(""))?;
                    let r = Relay::open(Arc::new(exit)).await?;
                    (proxy, proxy_sign_in) = (Some(r.rules()), Some((r.username.to_string(), r.password.clone())));
                    *self.relay.lock().await = Some(r);
                }
            }
        }
        // Team computer exit: `proxyComputerMemberId` (see `computer.rs`; the team side answers `egress.open`).
        if let Some(member) = p["proxyComputerMemberId"].as_str().filter(|m| !m.is_empty()) {
            let (rules, sign_in) = self.open_computer_relay(member).await?;
            (proxy, proxy_sign_in) = (Some(rules), Some(sign_in));
        }
        let launch = LaunchOpts {
            proxy,
            proxy_loopback: p["proxyLoopback"] == json!(true),
            headless: p["headless"] != json!(false),
            window: (p["width"].as_u64().unwrap_or(1280) as u32, p["height"].as_u64().unwrap_or(800) as u32),
            // Tests only (a test build, with CODEBOT_BROWSER_TESTS in the environment): local pages over https with a
            // self-signed certificate.
            extra: if codebot_os::test_mode::BUILT_IN
                && p["testIgnoreCertificateErrors"] == json!(true)
                && std::env::var_os("CODEBOT_BROWSER_TESTS").is_some()
            {
                vec!["--ignore-certificate-errors".to_string()]
            } else {
                vec![]
            },
            // Never a DevTools port for the agents' browser: CDP runs over the pipe only (see `pipe.rs`).
            debug_port: false,
        };
        let policy = match p["dialogPolicy"].as_str() {
            Some("accept") => DialogPolicy::Accept,
            Some("dismiss") => DialogPolicy::Dismiss,
            _ => DialogPolicy::Manual,
        };
        let b = Browser::launch(BrowserOpts { exe, profile, launch, download_dir: p["downloadDir"].as_str().map(Into::into), dialog_policy: policy, proxy_sign_in }).await?;
        // The sign-in of sites (HTTP Basic, Digest) is answered by the app: `tab.httpSignIn` event, `httpSignInAnswer`.
        if p["siteSignIn"] == json!(true) {
            b.enable_site_sign_in();
        }
        let (mut rx, out, limits, host) = (b.events(), self.out.clone(), self.limits.clone(), Arc::downgrade(self));
        let fwd = tokio::spawn(async move {
            loop {
                // A forwarder that fell behind skips what it missed and goes on (it must never stop: the app would get
                // no tab, title, dialog or download event again).
                let e = match rx.recv().await {
                    Ok(e) => e,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(missed)) => {
                        eprintln!("browser: {missed} browser events were dropped (the app read them too slowly)");
                        continue;
                    }
                    Err(_) => break,
                };
                // Tab bookkeeping: a popup joins the family (and the owner) of the tab that opened it;
                // a tab that closes on its own (`window.close()`) is remembered with its reason.
                match &e {
                    BrowserEvent::TabCreated(t) => {
                        if let Some(opener) = t.opener_id.as_deref() {
                            let mut l = limits.lock().unwrap_or_else(|e| e.into_inner());
                            let known = l.get_mut(&t.target_id).is_some();
                            let parent = l.get_mut(opener).map(|m| m.clone());
                            if let (false, Some(parent)) = (known, parent) {
                                l.insert(TabMeta {
                                    id: t.target_id.clone(),
                                    popup_parent: Some(opener.to_string()),
                                    opener: Some(opener.to_string()),
                                    last_used_at: now_ms(),
                                    held: false,
                                    closing: false,
                                    sleeping: false,
                                    frozen: false,
                                    uploads: false,
                                    shared_context: false,
                                    requested_url: None,
                                    ..parent
                                });
                            }
                        }
                    }
                    BrowserEvent::TabClosed { target_id } | BrowserEvent::TabCrashed { target_id } => {
                        let private_context = {
                            let mut l = limits.lock().unwrap_or_else(|e| e.into_inner());
                            if matches!(e, BrowserEvent::TabClosed { .. }) {
                                l.note_page_closed(target_id);
                            }
                            l.remove_with_context(target_id)
                        };
                        if let (Some(context), Some(h)) = (private_context, host.upgrade()) {
                            tokio::spawn(async move { h.end_private_context(&context).await });
                        }
                    }
                    _ => {}
                }
                // A tab that closed on its own leaves the host's list too (else the idle close would wait for it forever).
                if let BrowserEvent::TabClosed { target_id } = &e
                    && let Some(h) = host.upgrade()
                {
                    h.tabs.lock().await.remove(target_id);
                }
                let ev = match e {
                    BrowserEvent::TabCreated(t) => ("tab.created", json!({"tabId": t.target_id, "url": t.url, "title": t.title, "openerId": t.opener_id})),
                    BrowserEvent::TabUpdated(t) => ("tab.updated", json!({"tabId": t.target_id, "url": t.url, "title": t.title})),
                    BrowserEvent::TabClosed { target_id } => ("tab.closed", json!({"tabId": target_id})),
                    BrowserEvent::TabCrashed { target_id } => ("tab.crashed", json!({"tabId": target_id})),
                    BrowserEvent::TabNavigated { target_id } => ("tab.navigated", json!({"tabId": target_id})),
                    BrowserEvent::DialogOpened { target_id, dialog } => ("dialog.opened", json!({"tabId": target_id, "type": dialog.kind, "message": dialog.message, "defaultPrompt": dialog.default_prompt})),
                    BrowserEvent::DialogClosed { target_id, accepted } => ("dialog.closed", json!({"tabId": target_id, "accepted": accepted})),
                    BrowserEvent::Download(d) => ("download", json!({"guid": d.guid, "frameId": d.frame_id, "url": d.url, "filename": d.suggested_filename, "state": d.state, "received": d.received, "total": d.total, "path": d.path})),
                    BrowserEvent::Cursor { target_id, cursor } => ("cursor", json!({"tabId": target_id, "cursor": cursor})),
                    BrowserEvent::SecretBlocked { target_id } => ("secret.blocked", json!({"tabId": target_id})),
                    BrowserEvent::HttpSignIn { target_id, challenge } => (
                        "tab.httpSignIn",
                        json!({"tabId": target_id, "url": challenge.url, "origin": challenge.origin, "scheme": challenge.scheme, "realm": challenge.realm, "refused": challenge.refused}),
                    ),
                    BrowserEvent::FileChooser { target_id, view, session, input, multiple, folder, accept } => (
                        "file.chooser",
                        json!({"tabId": target_id, "view": view, "session": session, "input": input, "multiple": multiple, "folder": folder, "accept": accept}),
                    ),
                    // The host reports the end of the browser itself (`stop_browser_parts`, with the reason).
                    BrowserEvent::Exited => continue,
                };
                if out.send(event(ev.0, ev.1)).await.is_err() {
                    break;
                }
            }
        });
        *self.forwarder.lock().await = Some(fwd);
        // Idle close of agent tabs (TS: a 60 s sweep, tabs unused for `idleCloseMs`) and idle sleep/freeze
        // (`sleep: {idleMs, awakeGraceMs, freezeMs}`); both off unless asked for.
        let sleep_on = p["sleep"].is_object();
        if sleep_on {
            self.handle_ext("tabsSleepConfig", p["sleep"].clone()).await;
        }
        let idle_close = p["idleCloseMs"].as_u64();
        let host = Arc::downgrade(self);
        let every = Duration::from_millis(p["sweepMs"].as_u64().unwrap_or(60_000).max(10));
        *self.sweeper.lock().await = Some(tokio::spawn(sweep_loop(every, now_ms(), move |now| {
            let host = host.clone();
            async move {
                let Some(h) = host.upgrade() else { return false };
                h.rest_idle_tabs(now).await;
                if idle_close.is_some() {
                    h.sweep_idle(idle_close, now).await;
                }
                if sleep_on {
                    h.sleep_sweep(now).await;
                }
                true
            }
        })));
        let v = b.version().await.unwrap_or_default();
        let recordings = p["recordingsDir"].as_str().map(PathBuf::from).or_else(|| p["downloadDir"].as_str().map(PathBuf::from)).unwrap_or_else(|| std::env::temp_dir().join("codebot-recordings"));
        let out2 = self.out.clone();
        *self.recorder.lock().await = Some(Recorder::new(recordings, recorder::Limits::default(), move |tab, on| {
            let _ = out2.try_send(event("recording.state", json!({"tabId": tab, "recording": on})));
        }));
        let b_pid = b.pid();
        *self.browser.lock().await = Some(b.clone());
        // A browser that ends on its own (crash, killed) is cleaned up and reported; the next tab starts a new one.
        let (host, watched) = (Arc::downgrade(self), b);
        *self.gone_watch.lock().await = Some(tokio::spawn(async move {
            watched.gone().await;
            if let Some(h) = host.upgrade() {
                // Its own task: `stop_browser` ends this watcher.
                tokio::spawn(async move { h.browser_lost(&watched).await });
            }
        }));
        // Identity (user agent, hints, languages), location shim and the event watcher (cookie banners, location).
        if p["identity"] != json!(false)
            && let Err(e) = self.setup_identity(&p).await
        {
            eprintln!("browser: identity not applied: {e}");
        }
        self.ext.consent.store(p["cookieBanners"] != json!(false), Ordering::Relaxed);
        self.setup_location().await?;
        self.start_watcher().await?;
        self.restore_cookies(&p).await;
        let product = v["product"].as_str().unwrap_or("").to_string();
        let _ = self.out.send(event("browser.started", json!({"pid": b_pid, "product": product}))).await;
        Ok(json!({"product": v["product"], "protocolVersion": v["protocolVersion"]}))
    }

    /// Every host call. Actions that take a target run with the TS operation deadline (`timeoutMs`, 10 s like
    /// `runTabAction`): refs are re-checked against the page and pre-dispatch checks time out with the TS texts.
    pub async fn handle(self: &Arc<Self>, method: &str, p: Value) -> Res<Value> {
        let checked = p["checkedTarget"] == json!(true);
        crate::target::with_checked_target(checked, self.handle_action(method, p)).await
    }

    async fn handle_action(self: &Arc<Self>, method: &str, p: Value) -> Res<Value> {
        const ACTIONS: [&str; 10] = ["click", "hover", "setChecked", "type", "press", "scroll", "select", "drag", "uploadFiles", "screenshot"];
        if ACTIONS.contains(&method) {
            let deadline = std::time::Instant::now() + Duration::from_millis(p["timeoutMs"].as_u64().unwrap_or(10_000));
            return crate::target::with_deadline(Some(deadline), self.handle_inner(method, p)).await;
        }
        self.handle_inner(method, p).await
    }

    async fn handle_inner(self: &Arc<Self>, method: &str, p: Value) -> Res<Value> {
        let wait = |p: &Value| {
            WaitUntil::parse(p["waitUntil"].as_str().unwrap_or("load")).unwrap_or(WaitUntil::Load)
        };
        let timeout = |p: &Value| {
            Duration::from_millis(
                p["timeoutMs"]
                    .as_u64()
                    .unwrap_or(30_000)
                    .clamp(100, 300_000),
            )
        };
        match method {
            "launch" => arm(move || async move { {
                let lazy = p["lazy"] == json!(true);
                let program = {
                    // Checked and set under one lock: two launches at once start one browser.
                    let mut params = self.launch_params.lock().await;
                    if params.is_some() || self.browser.lock().await.is_some() {
                        return err("The browser is already launched.");
                    }
                    // Checked now, so a missing program or a forbidden profile fails here and not at the first tab.
                    self.profile_of(&p)?;
                    let program = self.browser_program(&p);
                    if let Err(e) = &program
                        && !(lazy && e.to_string().starts_with(download::NO_BROWSER))
                    {
                        return Err(e.to_string().into());
                    }
                    *params = Some(p.clone());
                    program
                };
                self.start_idle_watch(&p).await;
                if lazy {
                    // `lazy`: the browser starts with the first tab (and again after an idle close or a crash).
                    let browser = program.ok().map(|(exe, kind)| json!({"program": exe.display().to_string(), "kind": kind}));
                    return Ok(json!({"product": null, "protocolVersion": null, "lazy": true, "browser": browser}));
                }
                let started = {
                    let _starting = self.starting.lock().await;
                    self.start_browser(&p).await
                };
                if started.is_err() {
                    self.forget_launch().await;
                }
                started
            } }).await,
            // The person agreed to download Chrome Headless Shell (TS asks; never without asking): fetch it into
            // `chromeRoot` (default: the app folder), with `browser.download` progress events. The next start finds it.
            "downloadBrowser" => arm(move || async move { {
                // One download at a time, and no browser start meanwhile (a start waits and then finds it).
                let _starting = self.starting.lock().await;
                let root = self.chrome_root(&p).await;
                let out = self.out.clone();
                let last = Arc::new(std::sync::atomic::AtomicU64::new(0));
                let exe = tokio::task::spawn_blocking(move || {
                    download::ensure_headless_shell(&root, &move |received, total| {
                        // About every 4 MiB, and the end.
                        if received - last.load(Ordering::Relaxed) >= 4 << 20 || Some(received) == total {
                            last.store(received, Ordering::Relaxed);
                            let _ = out.try_send(event("browser.download", json!({"received": received, "total": total})));
                        }
                    })
                })
                .await??;
                Ok(json!({"program": exe.display().to_string()}))
            } }).await,
            "tabs" => arm(move || async move { match self.running_browser().await {
                Some(b) => Ok(json!(b.tabs().iter().map(|t| json!({"tabId": t.target_id, "url": t.url, "title": t.title, "openerId": t.opener_id})).collect::<Vec<_>>())),
                // Launched, but not running now (lazy, idle close, crash): no tabs.
                None if self.launch_params.lock().await.is_some() => Ok(json!([])),
                None => err("The browser is not launched."),
            } }).await,
            "openTab" => arm(move || async move { {
                // Counted while it runs, so the idle close never closes the browser under a tab being opened.
                struct Opening<'a>(&'a std::sync::atomic::AtomicUsize);
                impl Drop for Opening<'_> {
                    fn drop(&mut self) {
                        self.0.fetch_sub(1, Ordering::SeqCst);
                    }
                }
                self.opening.fetch_add(1, Ordering::SeqCst);
                let _opening = Opening(&self.opening);
                // Agent tabs (an owner is named) stay inside the limits: the least recently used free tab makes room,
                // or the call fails with the TS message. Tabs of the user or a private session are not counted.
                let owner_thread = opt(&p, "ownerThreadId");
                let owner_agent = opt(&p, "ownerAgentId");
                let user_opened = p["userOpened"] == json!(true);
                let private_session = p["privateSession"] == json!(true);
                let agent_owned = !private_session && !user_opened && (owner_thread.is_some() || owner_agent.is_some());
                let tab_limit = p["tabLimit"].as_u64().map(|v| v as usize).unwrap_or(tablimits::DEFAULT_TAB_LIMIT);
                let agent_limit = p["agentTabLimit"].as_u64().map(|v| v as usize).unwrap_or(tablimits::DEFAULT_TAB_LIMIT);
                if agent_owned {
                    let (sessions, running) = self.sessions();
                    let mut chosen = vec![];
                    let room = self.limits.lock().unwrap_or_else(|e| e.into_inner()).make_room(
                        owner_thread.as_deref(),
                        owner_agent.as_deref(),
                        agent_limit,
                        &sessions,
                        p["nowMs"].as_u64().unwrap_or_else(now_ms),
                        &|t| running.contains(t),
                        &mut |id| chosen.push(id.to_string()),
                    );
                    self.close_chosen(&chosen).await;
                    room.map_err(|e| e.message())?;
                }
                if !self.limits.lock().unwrap_or_else(|e| e.into_inner()).has_tab_capacity(owner_thread.as_deref(), owner_agent.as_deref(), tab_limit) {
                    return err(tablimits::tab_limit_message(tab_limit));
                }
                // The tab is registered before the page loads, so the cookie banner watcher and the location questions
                // already know the owner when the first document is ready.
                let url = p["url"].as_str().unwrap_or("about:blank");
                let browser = self.ensure_browser().await?;
                let private_context = if private_session { Some(browser.create_private_context().await?) } else { None };
                let t = match browser.open_tab_in("about:blank", private_context.as_deref()).await {
                    Ok(t) => t,
                    Err(e) => {
                        if let Some(context) = &private_context {
                            let _ = browser.dispose_context(context).await;
                        }
                        return Err(e);
                    }
                };
                let id = t.target_id().to_string();
                self.tabs.lock().await.insert(id.clone(), t.clone());
                {
                    let mut l = self.limits.lock().unwrap_or_else(|e| e.into_inner());
                    let mut meta = l.get_mut(&id).map(|m| m.clone()).unwrap_or_default();
                    meta.id = id.clone();
                    meta.owner_thread = owner_thread;
                    meta.owner_agent = owner_agent;
                    meta.user_opened = user_opened;
                    meta.private_session = private_session;
                    meta.private_context = private_context;
                    meta.last_used_at = p["nowMs"].as_u64().unwrap_or_else(now_ms);
                    meta.requested_url = p["url"].as_str().filter(|u| !u.is_empty()).map(String::from);
                    l.insert(meta);
                }
                if url != "about:blank" && !url.is_empty() && let Err(e) = t.navigate(url, WaitUntil::Load, Duration::from_secs(30)).await {
                    let _ = self.close_by_id(&id).await;
                    return Err(e);
                }
                Ok(json!({"tabId": id}))
            } }).await,
            "closeTab" => arm(move || async move { {
                let id = need(&p, "tabId")?.to_string();
                self.close_by_id(&id).await?;
                Ok(json!({"ok": true}))
            } }).await,
            // Caller state the limits need: running control sessions `[{tabId|null, threadId}]` and running thread ids.
            "tabsControl" => arm(move || async move { {
                let mut c = self.control.lock().unwrap_or_else(|e| e.into_inner());
                c.sessions = p["sessions"].as_array().map(|a| a.iter().filter_map(|v| Some(ControlSession { tab_id: opt(v, "tabId"), thread_id: opt(v, "threadId")? })).collect()).unwrap_or_default();
                c.running = p["runningThreadIds"].as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default();
                Ok(json!({"ok": true}))
            } }).await,
            // `held`: shown to the user, busy, signing in, take-over sign-in or teach recording (never closed while true).
            "tabsHold" => arm(move || async move { {
                let mut l = self.limits.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(t) = l.get_mut(need(&p, "tabId")?) {
                    t.held = p["held"] == json!(true);
                }
                Ok(json!({"ok": true}))
            } }).await,
            "tabsTouch" => arm(move || async move { {
                self.limits.lock().unwrap_or_else(|e| e.into_inner()).touch(need(&p, "tabId")?, p["nowMs"].as_u64().unwrap_or_else(now_ms));
                Ok(json!({"ok": true}))
            } }).await,
            "tabsShare" => arm(move || async move { {
                let mut l = self.limits.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(t) = l.get_mut(need(&p, "tabId")?) {
                    t.shared_threads.insert(need(&p, "threadId")?.to_string());
                }
                Ok(json!({"ok": true}))
            } }).await,
            "tabsSweep" => arm(move || async move { {
                let idle = p["idleCloseMs"].as_u64().or(Some(tablimits::AGENT_TAB_IDLE_CLOSE_MS));
                let closed = self.sweep_idle(idle, p["nowMs"].as_u64().unwrap_or_else(now_ms)).await;
                Ok(json!({"closed": closed}))
            } }).await,
            "tabsApplyLimit" => arm(move || async move { {
                let (sessions, running) = self.sessions();
                let mut chosen = vec![];
                let closed = self.limits.lock().unwrap_or_else(|e| e.into_inner()).apply_limit(
                    p["agentTabLimit"].as_u64().map(|v| v as usize).unwrap_or(tablimits::DEFAULT_TAB_LIMIT),
                    &sessions,
                    p["nowMs"].as_u64().unwrap_or_else(now_ms),
                    &|t| running.contains(t),
                    &mut |id| chosen.push(id.to_string()),
                );
                self.close_chosen(&chosen).await;
                Ok(json!({"closed": closed}))
            } }).await,
            // Why a tab is gone (`#requireToolTab`): `{message}` or `{message:null}`.
            "tabsClosedNote" => arm(move || async move { {
                let id = need(&p, "tabId")?;
                let l = self.limits.lock().unwrap_or_else(|e| e.into_inner());
                Ok(json!({"message": l.closed_note(id).map(|n| tablimits::closed_tab_error(n.reason, id)), "ownerThreadId": l.closed_note(id).and_then(|n| n.owner_thread.clone()), "ownerAgentId": l.closed_note(id).and_then(|n| n.owner_agent.clone())}))
            } }).await,
            "tabsList" => arm(move || async move { {
                let l = self.limits.lock().unwrap_or_else(|e| e.into_inner());
                Ok(json!({"agentTabs": l.agent_tab_count(), "tabs": l.len()}))
            } }).await,
            // Challenge detection: the check on the page now, and (`wait:true`) the TS wait loop that polls non-interactive checks.
            "challenge" => arm(move || async move { {
                let t = self.tab(&p).await?;
                let id = t.target_id().to_string();
                // Frames in other processes (TS `[...#targetSessions.keys()]`): their frame id is the target id.
                let frames: Vec<String> = t.child_target_ids();
                let first = challenge::detect(&t, &frames).await;
                if p["wait"] != json!(true) {
                    return Ok(json!({"detected": first.as_ref().map(detected_json), "challenge": challenge::describe(first.as_ref(), None, 0, false, None, false)}));
                }
                let url = t.url().await.unwrap_or_default();
                let mut st = self.challenges.lock().await.remove(&id).unwrap_or_default();
                let stop = || false;
                let ctx = challenge::WaitCtx {
                    document: p["document"].as_u64().unwrap_or(0),
                    remaining: p["remainingMs"].as_u64().map(Duration::from_millis),
                    reserve: Duration::from_millis(p["reserveMs"].as_u64().unwrap_or(500)),
                    stop: &stop,
                    secret: p["secret"] == json!(true),
                    http_sign_in: p["httpSignIn"] == json!(true),
                    url: &url,
                };
                let (out, last) = challenge::wait_and_describe(&mut st, ctx, (first.clone(), first), || {
                    let (t, frames) = (t.clone(), frames.clone());
                    async move {
                        let d = challenge::detect(&t, &frames).await;
                        Ok((d.clone(), d))
                    }
                })
                .await;
                self.challenges.lock().await.insert(id, st);
                Ok(json!({"detected": last.as_ref().map(detected_json), "challenge": out}))
            } }).await,
            // The user took over a tab that shows a check: if it is still there afterwards, it is a block.
            "challengeTakeover" => arm(move || async move { {
                self.challenges.lock().await.entry(need(&p, "tabId")?.to_string()).or_default().note_takeover();
                Ok(json!({"ok": true}))
            } }).await,
            "activateTab" => arm(move || async move { {
                self.tab(&p).await?.activate().await?;
                Ok(json!({"ok": true}))
            } }).await,
            "navigate" => arm(move || async move { {
                {
                    let (id, url) = (need(&p, "tabId")?.to_string(), need(&p, "url")?.to_string());
                    let mut l = self.limits.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(m) = l.get_mut(&id) {
                        m.requested_url = Some(url);
                    }
                }
                let r = self.tab(&p).await?.navigate(need(&p, "url")?, wait(&p), timeout(&p)).await?;
                Ok(json!({"url": r.url, "sameDocument": r.same_document, "aborted": r.aborted, "elapsedMs": r.elapsed_ms as u64}))
            } }).await,
            "pageAnswers" => arm(move || async move { Ok(json!({"answers": self.tab_raw(need(&p, "tabId")?).await?.answers().await})) }).await,
            "leaveSilentPage" => arm(move || async move { Ok(json!({"left": self.tab_raw(need(&p, "tabId")?).await?.leave_silent().await})) }).await,
            "reload" => arm(move || async move { {
                self.tab(&p).await?.reload(wait(&p), timeout(&p)).await?;
                Ok(json!({"ok": true}))
            } }).await,
            "back" | "forward" => arm(move || async move { {
                let moved = self.tab(&p).await?.go_history(if method == "back" { -1 } else { 1 }, wait(&p), timeout(&p)).await?;
                Ok(json!({"moved": moved}))
            } }).await,
            "url" => arm(move || async move { {
                let t = self.tab(&p).await?;
                Ok(json!({"url": t.url().await?, "title": t.known_title().await?}))
            } }).await,
            "pageStatus" => arm(move || async move { {
                let t = self.tab(&p).await?;
                let (title, url) = (t.title().await?, t.url().await?);
                let _ = t.note_secrets().await;
                Ok(json!({"title": slice16(&t.scrub().text(&title), 500), "url": t.scrub().text(&url), "revision": t.last_revision()}))
            } }).await,
            "eval" => arm(move || async move { Ok(json!({"value": self.tab(&p).await?.eval(need(&p, "expression")?).await?})) }).await,
            // TS `evaluate`: options `awaitPromise`, `timeoutMs`, `undefinedAsNull`, `maxBytes`, `overflowNote`; TS failure texts.
            "evaluate" => arm(move || async move { {
                let options = crate::evaluate::EvalOptions::from_params(&p);
                let t = self.tab(&p).await?;
                if p["masked"] != json!(true) {
                    return Ok(json!({"value": t.evaluate(need(&p, "expression")?, &options).await?}));
                }
                t.read_all_secrets().await?;
                let known = t.scrub().clone();
                match t.evaluate(need(&p, "expression")?, &options).await {
                    Ok(mut value) => {
                        known.value(&mut value);
                        Ok(json!({"value": value}))
                    }
                    Err(e) => err(known.text(&e.to_string())),
                }
            } }).await,
            "snapshot" => arm(move || async move { {
                let t = self.tab(&p).await?;
                let include = p["includeText"] != json!(false);
                let sn = if p["settle"] == json!(true) {
                    t.snapshot_settled(include, timeout(&p)).await?
                } else {
                    t.snapshot(include).await?
                };
                // Card numbers, security codes and typed secrets never leave the host (TS: cardScrub).
                t.note_secrets().await?;
                let mut sn = t.scrub().snapshot(&sn)?;
                snapshot::bound_serialized(&mut sn)?;
                let mut out = sn.to_json();
                out["revision"] = json!(t.last_revision());
                // TS `pageStatus` next to the snapshot, so the caller needs no second call.
                let (url, title) = (t.url().await.unwrap_or_default(), t.title().await.unwrap_or_default());
                out["url"] = json!(t.scrub().text(&url));
                out["title"] = json!(slice16(&t.scrub().text(&title), 500));
                out["loading"] = json!(t.eval("document.readyState !== 'complete'").await.map(|v| v == json!(true)).unwrap_or(false));
                out["focus"] = self.focus_of(&t).await.unwrap_or(Value::Null);
                Ok(out)
            } }).await,
            "cardFilled" => arm(move || async move { {
                self.tab(&p).await?.scrub().add(need(&p, "number")?, p["securityCode"].as_str().unwrap_or(""));
                Ok(json!({"ok": true}))
            } }).await,
            "documentSecret" => arm(move || async move { {
                self.tab(&p).await?.scrub().add_document_secret(need(&p, "secret")?, p["shown"] == json!(true));
                Ok(json!({"ok": true}))
            } }).await,
            "endDocument" => arm(move || async move { {
                self.tab(&p).await?.scrub().end_document();
                Ok(json!({"ok": true}))
            } }).await,
            "secretGuardStart" => arm(move || async move { {
                let secrets: Vec<String> = p["secrets"].as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default();
                self.tab(&p).await?.guard_start(secrets).await?;
                Ok(json!({"ok": true}))
            } }).await,
            "secretGuardEnd" => arm(move || async move { Ok(json!({"leaked": self.tab(&p).await?.guard_end().await})) }).await,
            "automationCall" => arm(move || async move { {
                let args = p["args"].as_array().cloned().unwrap_or_default();
                Ok(json!({"value": self.tab(&p).await?.automation_call(need(&p, "function")?, args).await?}))
            } }).await,
            "viewportGet" => arm(move || async move { {
                Ok(match self.tab(&p).await?.viewport() {
                    Some((width, height, scale)) => json!({"width": width, "height": height, "scale": scale}),
                    None => json!({"width": null, "height": null, "scale": null}),
                })
            } }).await,
            "viewportClear" => arm(move || async move { {
                self.tab(&p).await?.clear_viewport().await?;
                Ok(json!({"ok": true}))
            } }).await,
            "cursorWatch" => arm(move || async move { {
                self.tab(&p).await?.set_cursor_watch(p["enabled"] != json!(false));
                Ok(json!({"ok": true}))
            } }).await,
            "httpSignInAnswer" => arm(move || async move { {
                self.tab(&p).await?.answer_http_sign_in(crate::signin::SiteAnswer {
                    origin: need(&p, "origin")?.to_string(),
                    realm: p["realm"].as_str().unwrap_or("").to_string(),
                    username: p["username"].as_str().unwrap_or("").to_string(),
                    password: p["password"].as_str().unwrap_or("").to_string(),
                });
                Ok(json!({"ok": true}))
            } }).await,
            "signInCookies" => arm(move || async move { {
                let cookies = p["cookies"].as_array().ok_or("cookies must be a list.")?;
                let set = self.tab(&p).await?.set_sign_in_cookies(cookies).await?;
                Ok(json!({"set": set}))
            } }).await,
            "historyClear" => arm(move || async move { {
                self.tab(&p).await?.history_clear().await?;
                Ok(json!({"ok": true}))
            } }).await,
            "cancelDownload" => arm(move || async move { {
                self.browser().await?.cancel_download(need(&p, "guid")?).await?;
                Ok(json!({"ok": true}))
            } }).await,
            "scrubText" => arm(move || async move { {
                let t = self.tab(&p).await?;
                if p["known"] != json!(true) {
                    t.note_secrets().await?;
                }
                Ok(json!({"text": t.scrub().text(p["text"].as_str().unwrap_or(""))}))
            } }).await,
            "scrubTexts" => arm(move || async move { {
                let mut texts = p["texts"].clone();
                let t = self.tab(&p).await?;
                if p["known"] != json!(true) {
                    t.read_all_secrets().await?;
                }
                t.scrub().value(&mut texts);
                Ok(json!({"texts": texts}))
            } }).await,
            "paneInput" => arm(move || async move { {
                let (tab, input) = (self.tab(&p).await?, crate::pane::PaneInput::parse(&p["input"])?);
                let (own_view, view) = (p["ownView"] == json!(true), p["view"].as_u64());
                if own_view || view.is_some() {
                    tab.expect_file_chooser(&input, view).await;
                }
                if own_view {
                    tab.watch_context_menu(&input).await;
                }
                tab.pane_input(&input).await?;
                Ok(json!({"ok": true, "menu": if own_view { tab.context_menu(&input).await } else { Value::Null }}))
            } }).await,
            "chooseFiles" => arm(move || async move { {
                self.tab(&p).await?.choose_files(need(&p, "session")?, need(&p, "input")?, &texts(&p["paths"])).await?;
                Ok(json!({"ok": true}))
            } }).await,
            "dropFiles" => arm(move || async move { {
                self.tab(&p).await?.drop_files(p["x"].as_f64().unwrap_or(0.0), p["y"].as_f64().unwrap_or(0.0), &texts(&p["paths"])).await?;
                Ok(json!({"ok": true}))
            } }).await,
            "clickTargetAt" => arm(move || async move { {
                let t = self.tab(&p).await?;
                let found = t.click_target_at(p["x"].as_f64().unwrap_or(0.0), p["y"].as_f64().unwrap_or(0.0), p["inPage"] != json!(false)).await;
                Ok(json!({"target": found.map(|(role, name)| if name.is_empty() { json!({"role": role}) } else { json!({"role": role, "name": name}) })}))
            } }).await,
            "selectionText" => arm(move || async move { Ok(json!({"text": self.tab(&p).await?.selection_text(p["max"].as_u64().unwrap_or(10_000) as usize).await?})) }).await,
            "drag" => arm(move || async move { {
                let (from, to) = (Target::from_params(&p, "from")?.ok_or("missing from")?, Target::from_params(&p, "to")?.ok_or("missing to")?);
                Ok(outcome(self.tab(&p).await?.drag_targets(&from, &to).await?))
            } }).await,
            "uploadFiles" => arm(move || async move { {
                self.tab(&p).await?.upload_target(&target(&p)?, &texts(&p["paths"])).await?;
                Ok(json!({"ok": true}))
            } }).await,
            "nodeCall" => arm(move || async move { {
                let args = p["args"].as_array().cloned().unwrap_or_default();
                let value = self
                    .tab(&p)
                    .await?
                    .node_call_with(
                        &target(&p)?,
                        need(&p, "function")?,
                        args,
                        crate::tab::NodeCallOptions {
                            focus: p["focus"] == json!(true),
                            insert_text: p["insertText"].as_str(),
                            frame_world: p["frameWorld"] == json!(true),
                            through: p["through"].as_str(),
                        },
                    )
                    .await?;
                Ok(json!({"value": value}))
            } }).await,
            "describeTargets" => arm(move || async move { {
                let refs: Vec<String> = p["refs"].as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default();
                let d = self.tab(&p).await?.describe_refs(&refs).await?;
                Ok(json!(d.iter().map(|x| x.as_ref().map(|c| json!({"tag": c.tag, "text": c.text, "item": c.item}))).collect::<Vec<_>>()))
            } }).await,
            "focus" => arm(move || async move { {
                let t = self.tab(&p).await?;
                Ok(json!({"focus": self.focus_of(&t).await?}))
            } }).await,
            "resolveTarget" => arm(move || async move { {
                let t = self.tab(&p).await?;
                let o = ResolveOpts { deadline: None, allow_non_actionable_role: p["allowNonActionableRole"] == json!(true), describe_ambiguity: p["describeAmbiguity"] != json!(false) };
                let r = t.resolve_target(&target(&p)?, &o).await?;
                let rev = t.last_revision();
                let r#ref = r.node.map(|n| format!("{rev}:{}:{n}", r.target_id.as_deref().unwrap_or("main"))).filter(|k| t.has_ref(k));
                Ok(json!({"backendNodeId": r.node, "targetId": r.target_id, "x": r.x, "y": r.y, "ref": r#ref}))
            } }).await,
            "waitFor" => arm(move || async move { {
                let t = self.tab(&p).await?;
                let c = WaitCondition {
                    target: Target::from_params(&p, "target")?,
                    text: p["text"].as_str().map(String::from),
                    url: p["url"].as_str().map(String::from),
                    state: p["state"].as_str().map(String::from),
                };
                t.wait_for(&c, Duration::from_millis(p["timeoutMs"].as_u64().unwrap_or(30_000))).await?;
                Ok(json!({"ok": true}))
            } }).await,
            "click" => arm(move || async move { {
                let t = self.tab(&p).await?;
                let (clicks, mods) = (p["clickCount"].as_u64().unwrap_or(1).clamp(1, 3) as u32, p["modifiers"].as_u64().unwrap_or(0) as u32);
                Ok(outcome(t.click_target(&target(&p)?, button(&p), clicks, mods).await?))
            } }).await,
            "hover" => arm(move || async move { Ok(outcome(self.tab(&p).await?.hover_target(&target(&p)?).await?)) }).await,
            "setChecked" => arm(move || async move { Ok(outcome(self.tab(&p).await?.set_checked_target(&target(&p)?, p["checked"] != json!(false)).await?)) }).await,
            "type" => arm(move || async move { {
                // `mode` ("replace" is the TS default) wins over the older `clear` flag.
                let replace = match p["mode"].as_str() {
                    Some(m) => m == "replace",
                    None => p["clear"] == json!(true),
                };
                let target = Target::from_params(&p, "target")?;
                let text = p["text"].as_str().ok_or("missing parameter: text")?;
                Ok(outcome(self.tab(&p).await?.type_with(target.as_ref(), text, replace, p["submit"] == json!(true)).await?))
            } }).await,
            "press" => arm(move || async move { Ok(outcome(self.tab(&p).await?.press_target(need(&p, "key")?, Target::from_params(&p, "target")?.as_ref()).await?)) }).await,
            "scroll" => arm(move || async move { {
                let t = self.tab(&p).await?;
                let (dx, dy) = (p["dx"].as_f64().unwrap_or(0.0), p["dy"].as_f64().unwrap_or(0.0));
                let deltas = !p["dx"].is_null() || !p["dy"].is_null();
                match Target::from_params(&p, "target")? {
                    Some(tg) if deltas || matches!(tg, Target::Point { .. }) => t.scroll_target(&tg, dx, dy).await?,
                    Some(tg) => t.scroll_target_into_view(&tg).await?,
                    None => t.scroll_by(dx, dy, None).await?,
                }
                Ok(json!({"ok": true}))
            } }).await,
            "select" => arm(move || async move { {
                let values: Vec<String> = p["values"].as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default();
                Ok(json!({"selected": self.tab(&p).await?.select_target(&target(&p)?, &values).await?}))
            } }).await,
            "findText" => arm(move || async move { {
                let t = self.tab(&p).await?;
                let tg = Target::Text { text: need(&p, "text")?.to_string(), exact: p["exact"] == json!(true), nth: None };
                let m = t.semantic_candidates(&tg, &ResolveOpts::default(), snapshot::MAX_TARGET_CANDIDATES).await?;
                Ok(json!(m.iter().map(|x| json!({"backendNodeId": x.node, "targetId": x.target_id, "role": x.role, "name": x.name})).collect::<Vec<_>>()))
            } }).await,
            "pageContains" => arm(move || async move { {
                let t = self.tab(&p).await?;
                Ok(json!({"matched": t.page_contains(need(&p, "text")?, std::time::Instant::now() + timeout(&p)).await?}))
            } }).await,
            "handleDialog" => arm(move || async move { {
                self.tab(&p).await?.handle_dialog(p["accept"] != json!(false), p["promptText"].as_str()).await?;
                Ok(json!({"ok": true}))
            } }).await,
            "inputEnd" => arm(move || async move { Ok(json!({"ended": self.tab(&p).await?.inputs_end(timeout(&p)).await})) }).await,
            "screenshot" => arm(move || async move { {
                let fmt = if p["format"] == "png" { ImageFormat::Png } else { ImageFormat::Jpeg(p["quality"].as_u64().unwrap_or(70).clamp(1, 100) as u8) };
                let t = self.tab(&p).await?;
                let bytes = match Target::from_params(&p, "target")? {
                    target if p["cover"] == json!(true) => t.covered_screenshot(target.as_ref()).await?,
                    target if p["fit"] == json!(true) => t.screenshot_fit(target.as_ref()).await?,
                    Some(tg) => t.screenshot_target(fmt, &tg).await?,
                    None => t.screenshot(fmt, p["fullPage"] == json!(true)).await?,
                };
                Ok(json!({"data": base64::engine::general_purpose::STANDARD.encode(bytes)}))
            } }).await,
            "viewport" => arm(move || async move { {
                self.tab(&p).await?.set_viewport(p["width"].as_u64().unwrap_or(1280) as u32, p["height"].as_u64().unwrap_or(800) as u32, p["scale"].as_f64().unwrap_or(1.0), false).await?;
                Ok(json!({"ok": true}))
            } }).await,
            "media" => arm(move || async move { {
                self.tab(&p).await?.set_media(p["colorScheme"].as_str(), p["reducedMotion"] == json!(true)).await?;
                Ok(json!({"ok": true}))
            } }).await,
            "screencastStart" => arm(move || async move { {
                let t = self.tab(&p).await?;
                let id = t.target_id().to_string();
                if self.feeds.lock().await.get(&id).is_some_and(|f| f.pane.load(Ordering::Relaxed)) {
                    return err("A screencast is already running for this tab.");
                }
                self.ensure_feed(&t, &p, true).await?;
                Ok(json!({"ok": true}))
            } }).await,
            "screencastStop" => arm(move || async move { {
                let id = s(&p, "tabId");
                self.release_feed(&id, false).await;
                Ok(json!({"ok": true}))
            } }).await,
            "screencastRefresh" => arm(move || async move { {
                self.refresh_feed(need(&p, "tabId")?).await?;
                Ok(json!({"ok": true}))
            } }).await,
            "recordingStart" => arm(move || async move { {
                let t = self.tab(&p).await?;
                let id = t.target_id().to_string();
                let rec = self.recorder().await?;
                if rec.is_recording(&id) {
                    return err("This browser tab already has a recording.");
                }
                t.read_all_secrets().await?;
                if t.scrub().page_filled() {
                    return err("Recording is not available while a password, a card or a code is in a field of the page.");
                }
                t.scrub().watch_shown();
                let frame_size = recorder::recording_frame_size(p["viewportMode"].as_str().unwrap_or("fill"), p["width"].as_f64().unwrap_or(0.0), p["height"].as_f64().unwrap_or(0.0), p["scale"].as_f64().unwrap_or(1.0));
                let shared = self.feeds.lock().await.contains_key(&id);
                self.ensure_feed(&t, &p, false).await?;
                let frames = self.feeds.lock().await.get(&id).map(|f| f.tx.subscribe()).ok_or("The tab has no frames.")?;
                let started = rec.start(&self.browser().await?, &id, frames, frame_size).await;
                if started.is_err() {
                    self.release_feed(&id, true).await;
                }
                started?;
                if shared {
                    self.refresh_feed(&id).await?;
                }
                Ok(json!({"ok": true}))
            } }).await,
            "recordingStop" => arm(move || async move { {
                let id = need(&p, "tabId")?.to_string();
                let reason = p["reason"].as_str().and_then(StopReason::parse).unwrap_or(StopReason::Requested);
                let tab = if p["discard"] == json!(true) { None } else { Some(self.tab(&p).await?) };
                if let Some(t) = tab.as_ref().filter(|t| t.is_alive()) {
                    t.read_all_secrets().await?;
                }
                let r = self.recorder().await?.stop(&id, reason).await;
                self.release_feed(&id, true).await;
                let artifact = r?;
                if tab.as_ref().is_some_and(|t| t.scrub().shown_since()) {
                    let _ = tokio::fs::remove_file(&artifact.path).await;
                    return err("The recording was deleted, because the page showed a password, a card number or a code.");
                }
                Ok(artifact.to_json())
            } }).await,
            "recordingActive" => arm(move || async move { Ok(json!({"recording": self.recorder().await?.is_recording(need(&p, "tabId")?)})) }).await,
            "downloads" => arm(move || async move { match self.running_browser().await {
                Some(b) => Ok(json!(b.downloads().iter().map(|d| json!({"guid": d.guid, "url": d.url, "filename": d.suggested_filename, "state": d.state, "path": d.path})).collect::<Vec<_>>())),
                // Launched, but not running now (lazy, idle close, crash): no downloads.
                None if self.launch_params.lock().await.is_some() => Ok(json!([])),
                None => err("The browser is not launched."),
            } }).await,
            "relayFailure" => arm(move || async move {
                let refused = self.browser.lock().await.as_ref().is_some_and(Browser::take_proxy_sign_in_refusal);
                let failure = self.relay.lock().await.as_ref().and_then(|r| r.exit_failure()).map(|f| match f {
                    relay::RelayExitFailure::Unreachable => "unreachable",
                    relay::RelayExitFailure::SignIn => "signIn",
                    relay::RelayExitFailure::Address => "address",
                });
                Ok(json!({"failure": failure.or(refused.then_some("signIn"))}))
            }).await,
            "close" => arm(move || async move { {
                self.forget_launch().await;
                self.stop_browser(Some("closed")).await;
                Ok(json!({"ok": true}))
            } }).await,
            other => arm(move || async move { match self.handle_ext(other, p).await {
                Some(r) => r,
                None => err(format!("unknown method: {other}")),
            } }).await,
        }
    }

    /// The browser `lost` ended without being asked to: clean up and tell the caller (`exited`, reason `crashed`).
    async fn browser_lost(&self, lost: &Browser) {
        let _starting = self.starting.lock().await;
        let current = self.browser.lock().await.clone();
        if current.is_some_and(|b| b.same(lost)) {
            eprintln!("browser: the browser ended on its own; the next tab starts it again");
            self.stop_browser_parts(Some("crashed")).await;
        }
    }

    /// Close the browser and everything that belongs to it (tabs, screencasts, recordings, relay, watchers), keep the
    /// `launch` parameters, and tell the caller (`exited` with `reason`) when one was running.
    pub(crate) async fn stop_browser(&self, reason: Option<&str>) {
        let _starting = self.starting.lock().await;
        self.stop_browser_parts(reason).await;
    }

    /// `stop_browser` for a caller that holds `starting`.
    async fn stop_browser_parts(&self, reason: Option<&str>) {
        if let Some(h) = self.gone_watch.lock().await.take() {
            h.abort();
        }
        if let Some(h) = self.sweeper.lock().await.take() {
            h.abort();
        }
        if let Some(h) = self.ext.watcher.lock().await.take() {
            h.abort();
        }
        if let Some(b) = self.ext.bridge.lock().await.take() {
            b.close();
        }
        lock_clear(&self.ext);
        if let Some(r) = self.recorder.lock().await.take() {
            r.destroy().await;
        }
        let feeds: Vec<_> = self.feeds.lock().await.drain().map(|x| x.1).collect();
        for f in feeds {
            f.cast.stop().await;
        }
        self.tabs.lock().await.clear();
        self.challenges.lock().await.clear();
        self.ext.sleeping.lock().await.clear();
        self.ext.consent_worlds.lock().unwrap_or_else(|e| e.into_inner()).clear();
        if let Some(r) = self.relay.lock().await.take() {
            r.close();
        }
        // The forwarder first: the browser's own end event is not forwarded (the `exited` below says why).
        if let Some(f) = self.forwarder.lock().await.take() {
            f.abort();
        }
        let b = self.browser.lock().await.take();
        let had = b.is_some();
        if let Some(b) = b {
            // Chrome drops session cookies when it closes: an idle close keeps them for the next browser.
            if reason == Some("idle") {
                match tokio::time::timeout(Duration::from_secs(5), cookie_import::session_cookies(&b)).await {
                    Ok(Ok(kept)) => *self.kept_session_cookies.lock().unwrap_or_else(|e| e.into_inner()) = kept,
                    Ok(Err(e)) => eprintln!("browser: session cookies not kept over the idle close: {e}"),
                    Err(_) => eprintln!("browser: session cookies not kept over the idle close: no answer"),
                }
            }
            b.close().await;
        }
        {
            let mut l = self.limits.lock().unwrap_or_else(|e| e.into_inner());
            for id in l.ids() {
                l.remove(&id);
            }
        }
        *self.idle_since.lock().unwrap_or_else(|e| e.into_inner()) = None;
        if let (true, Some(reason)) = (had, reason) {
            let _ = self.out.send(event("exited", json!({"reason": reason}))).await;
        }
    }

    /// Forget the `launch` parameters and stop the idle close (after `close`, or a launch that failed).
    async fn forget_launch(&self) {
        *self.launch_params.lock().await = None;
        self.kept_session_cookies.lock().unwrap_or_else(|e| e.into_inner()).clear();
        if let Some(h) = self.idle_watch.lock().await.take() {
            h.abort();
        }
    }

    /// Cookies for a browser that just started: the session cookies kept over an idle close, then (once per profile,
    /// with `importElectronCookies`) the Electron in-app browser's cookies. The import waits at most
    /// `COOKIE_IMPORT_WAIT` here (the key store may ask the person); after that it goes on alone and sets what is missing.
    async fn restore_cookies(self: &Arc<Self>, p: &Value) {
        const COOKIE_IMPORT_WAIT: Duration = Duration::from_secs(5);
        let Some(b) = self.browser.lock().await.clone() else { return };
        let kept = std::mem::take(&mut *self.kept_session_cookies.lock().unwrap_or_else(|e| e.into_inner()));
        if !kept.is_empty()
            && let Err(e) = cookie_import::set_missing(&b, kept).await
        {
            eprintln!("browser: session cookies not set again after the idle close: {e}");
        }
        let Some(user_data) = p["importElectronCookies"].as_str().filter(|d| !d.is_empty()).map(PathBuf::from) else { return };
        let Ok(profile) = self.profile_of(p) else { return };
        let partition = cookie_import::partition_for(session_of(p).as_ref().map(profiles::browser_tab_partition).as_deref()).to_owned();
        if cookie_import::done(&profile) || self.importing.swap(true, Ordering::SeqCst) {
            return;
        }
        let importing = self.importing.clone();
        let mut job = tokio::spawn(async move {
            let result = cookie_import::import(&b, user_data, partition.clone(), profile).await;
            importing.store(false, Ordering::SeqCst);
            // Counts only: never a cookie name or value.
            match result {
                Ok(c) if c.found > 0 => eprintln!(
                    "browser: cookies of the in-app browser ({partition}): {} set, {} already there, {} expired, {} refused, {} not opened",
                    c.set, c.kept, c.skipped, c.refused, c.not_opened
                ),
                Ok(_) => {}
                Err(e) => eprintln!("browser: cookies of the in-app browser ({partition}) not imported: {e}"),
            }
        });
        if tokio::time::timeout(COOKIE_IMPORT_WAIT, &mut job).await.is_err() {
            eprintln!("browser: the cookie import goes on in the background");
        }
    }

    /// `browserIdleCloseMs` of `launch`: the browser closes after that long without tabs, downloads or tab openings
    /// (it starts again with the next tab). Checked every quarter of that time (1 s to 30 s).
    async fn start_idle_watch(self: &Arc<Self>, p: &Value) {
        let Some(idle_ms) = p["browserIdleCloseMs"].as_u64().filter(|ms| *ms > 0) else { return };
        let idle = Duration::from_millis(idle_ms);
        let every = (idle / 4).clamp(Duration::from_secs(1), Duration::from_secs(30));
        let host = Arc::downgrade(self);
        let watch = tokio::spawn(async move {
            loop {
                tokio::time::sleep(every).await;
                let Some(h) = host.upgrade() else { break };
                h.idle_check(idle).await;
            }
        });
        if let Some(old) = self.idle_watch.lock().await.replace(watch) {
            old.abort();
        }
    }

    /// No tab (agent, person, popup) and no tab being opened.
    async fn free_of_tabs(&self) -> bool {
        let no_limits = self.limits.lock().unwrap_or_else(|e| e.into_inner()).is_empty();
        no_limits && self.tabs.lock().await.is_empty() && self.opening.load(Ordering::SeqCst) == 0
    }

    /// One idle check: close the browser when it has been free for `idle`.
    pub(crate) async fn idle_check(&self, idle: Duration) {
        let Some(b) = self.browser.lock().await.clone() else { return };
        let busy = !self.free_of_tabs().await || b.downloads().iter().any(|d| d.state == "inProgress");
        let now = tokio::time::Instant::now();
        let close = {
            let mut since = self.idle_since.lock().unwrap_or_else(|e| e.into_inner());
            match (*since, busy) {
                (_, true) => {
                    *since = None;
                    false
                }
                (None, false) => {
                    *since = Some(now);
                    false
                }
                (Some(at), false) => now.duration_since(at) >= idle,
            }
        };
        if close {
            let _starting = self.starting.lock().await;
            // Checked again under the lock: a tab may have opened meanwhile.
            if self.free_of_tabs().await {
                self.stop_browser_parts(Some("idle")).await;
            }
        }
    }

    /// Stop screencasts, the event forwarder, then the browser (process tree included); forget the launch.
    pub async fn shutdown(&self) {
        self.forget_launch().await;
        self.stop_browser(None).await;
    }
}

fn lock_clear(ext: &crate::host_ext::Ext) {
    ext.locations.lock().unwrap_or_else(|e| e.into_inner()).clear();
}
