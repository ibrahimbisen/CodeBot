//! The live pane of the browser panel: the port of `RustHostedView` (`src/main/rust-bridge/browser-pane.ts`).
//!
//! host pane frames -> `BrowserLiveViewEvent` frames to the owner window (latest frame wins, at most 3 unacknowledged),
//! `BrowserViewInput` -> host `paneInput` (pointer fractions times the size of the frame the person saw), the panel size
//! -> host `viewport` with the display scale factor and a screencast box that matches. One host call at a time.
use super::inputs::{LiveViewDrop, MAX_DROPPED_FILES, VIEW_MAX_CLIPBOARD_TEXT, ViewInput};
use super::text::{AppError, AppResult, random_uuid};
use super::remote::RemoteViews;
use super::sessions::Hosts;
use crate::host::PaneFrame;
use crate::screencast::Frame;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

const MIN_CSS: f64 = 100.0;
const MAX_CSS: f64 = 4_000.0;
const MAX_FRAME_WIDTH: f64 = 2_560.0;
const MAX_FRAME_HEIGHT: f64 = 1_600.0;
const MAX_REMEMBERED_FRAMES: usize = 64;
const MAX_IN_FLIGHT: usize = 3;
const RESIZE_DELAY: Duration = Duration::from_millis(80);
const FRAME_WATCH: Duration = Duration::from_millis(400);
const UPLOAD_MARK: &str = "data-codebot-upload";

/// Panel size in CSS pixels of the window and the display scale factor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Geometry {
    pub width: f64,
    pub height: f64,
    pub scale: f64,
}

/// `DEFAULT_PANE_GEOMETRY`.
pub const DEFAULT_GEOMETRY: Geometry = Geometry { width: 1_280.0, height: 800.0, scale: 1.0 };

/// `clampGeometry`.
pub fn clamp_geometry(g: Geometry) -> Geometry {
    let bound = |v: f64| (if v.is_finite() { v } else { MIN_CSS }).round().clamp(MIN_CSS, MAX_CSS);
    let scale = if g.scale.is_finite() { g.scale.clamp(1.0, 3.0) } else { 1.0 };
    Geometry { width: bound(g.width), height: bound(g.height), scale }
}

/// `screencastBox`: the frame in device pixels, capped.
pub fn screencast_box(g: Geometry) -> (f64, f64) {
    (MAX_FRAME_WIDTH.min((g.width * g.scale).round()), MAX_FRAME_HEIGHT.min((g.height * g.scale).round()))
}

/// A number as JSON gives it to the host from JS: a whole number is an integer (the host reads sizes as integers).
fn js_json(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() <= 9_007_199_254_740_991.0 { json!(value as i64) } else { json!(value) }
}

/// The host's `viewport` for the panel's size.
fn viewport_params(host_tab_id: &str, g: Geometry) -> Value {
    json!({"tabId": host_tab_id, "width": js_json(g.width), "height": js_json(g.height), "scale": js_json(g.scale)})
}

/// The host's `screencastStart` for the frame box.
fn screencast_params(host_tab_id: &str, (width, height): (f64, f64)) -> Value {
    json!({"tabId": host_tab_id, "quality": 70, "maxWidth": js_json(width), "maxHeight": js_json(height)})
}

/// `uploadTargetProbe`: the element at a point that takes files, marked for the host's `uploadFiles`.
pub fn upload_target_probe(x: f64, y: f64, mark: &str, any_element: bool) -> String {
    let n = |v: f64| serde_json::to_string(&v).unwrap_or_else(|_| "0".into());
    format!(
        "(() => {{\n    const element = document.elementFromPoint({x}, {y});\n    if (!element) return null;\n    const control = element.closest('input[type=file]') || element.closest('label')?.control;\n    const input = control instanceof HTMLInputElement && control.type === 'file' && !control.disabled ? control : null;\n    const target = input || ({any} ? element : null);\n    if (!target) return null;\n    document.querySelectorAll('[{UPLOAD_MARK}]').forEach((old) => old.removeAttribute('{UPLOAD_MARK}'));\n    target.setAttribute('{UPLOAD_MARK}', {mark});\n    return {{ multiple: input ? input.multiple : true, accept: input ? input.accept : '', input: input !== null }};\n  }})()",
        x = js_number(x, &n),
        y = js_number(y, &n),
        any = any_element,
        mark = serde_json::to_string(mark).unwrap_or_default(),
    )
}

/// `JSON.stringify(number)`: integers without a fraction.
fn js_number(v: f64, fallback: &dyn Fn(f64) -> String) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 { format!("{}", v as i64) } else { fallback(v) }
}

/// What the app does for the pane.
pub trait PaneHooks: Send + Sync + 'static {
    /// A `BrowserLiveViewEvent` other than a frame, for the window `owner`.
    fn emit(&self, owner: &str, event: Value);
    /// A frame for the window `owner`.
    fn frame(&self, owner: &str, tab_id: &str, sequence: u64, frame: Arc<Frame>);
    /// The person used the pane (a click or a key).
    fn user_input(&self, tab_id: &str);
    /// A pointer press in the page at these CSS pixels (teach recording), before the page gets it.
    fn pressed(&self, tab_id: &str, x: f64, y: f64) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>;
    /// A page dialog's text before it is shown (card numbers and secrets hidden, at most 2000 characters).
    fn dialog_text(&self, tab_id: &str, text: &str) -> std::pin::Pin<Box<dyn std::future::Future<Output = String> + Send>>;
    /// The app's file picker for a file input; `None`: cancelled.
    fn pick_files(&self, owner: &str, multiple: bool, accept: &str) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<Vec<String>>> + Send>>;
    fn error(&self, what: &str, error: &str);
}

#[derive(Debug, Clone)]
enum PaneInput {
    Pointer { action: String, x: f64, y: f64, button: String, click_count: u64, delta_x: f64, delta_y: f64, modifiers: u64 },
    Other(Value),
}

impl PaneInput {
    fn value(&self) -> Value {
        match self {
            PaneInput::Pointer { action, x, y, button, click_count, delta_x, delta_y, modifiers } => json!({
                "type": "pointer", "action": action, "x": x, "y": y, "button": button, "clickCount": click_count,
                "deltaX": delta_x, "deltaY": delta_y, "modifiers": modifiers,
            }),
            PaneInput::Other(v) => v.clone(),
        }
    }

    fn is_move(&self) -> bool {
        matches!(self, PaneInput::Pointer { action, .. } if action == "move")
    }
}

struct View {
    id: u64,
    tab_id: String,
    host_tab_id: String,
    owner: String,
    running: bool,
    started: Option<Geometry>,
    frames: BTreeMap<u64, (u32, u32)>,
    last_frame: Option<(u32, u32)>,
    in_flight: BTreeSet<u64>,
    pending: Option<Arc<Frame>>,
    raw_frames: u64,
    watch: u64,
    input_queue: VecDeque<PaneInput>,
    input_busy: bool,
    swallow_up: bool,
    dialog_id: Option<String>,
    dialog_answered: bool,
    dialog_seq: u64,
}

#[derive(Default)]
struct PaneState {
    view: Option<View>,
    shown: Option<(String, Geometry)>,
    next_view: u64,
    sequence: u64,
    timer: u64,
}

pub struct Pane {
    me: Weak<Pane>,
    hosts: Arc<Hosts>,
    /// The Team API peers' views, which share the tab's screencast.
    remote: Arc<RemoteViews>,
    hooks: Arc<dyn PaneHooks>,
    state: Mutex<PaneState>,
    chain: tokio::sync::Mutex<()>,
    /// The runtime of the app: `show` and `send_input` can come from a thread without a Tokio runtime.
    rt: tokio::runtime::Handle,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The host's pane input (JSON) of a view input; `frame` = the size of the frame the person saw.
pub(crate) fn pane_input_value(input: &ViewInput, frame: Option<(u32, u32)>) -> Option<Value> {
    pane_input_for(input, frame).map(|input| input.value())
}

/// `paneInputFor`: a view input to the host's pane input; `frame` = the size of the frame the person saw.
fn pane_input_for(input: &ViewInput, frame: Option<(u32, u32)>) -> Option<PaneInput> {
    Some(match input {
        ViewInput::Pointer { action, x, y, button, click_count, delta_x, delta_y, modifiers, .. } => {
            let (w, h) = frame?;
            PaneInput::Pointer {
                action: action.clone(),
                x: x * w as f64,
                y: y * h as f64,
                button: button.clone(),
                click_count: *click_count,
                delta_x: *delta_x,
                delta_y: *delta_y,
                modifiers: *modifiers,
            }
        }
        ViewInput::Key { action, key, code, text, modifiers } => {
            PaneInput::Other(json!({"type": "key", "action": action, "key": key, "code": code, "text": text, "modifiers": modifiers}))
        }
        ViewInput::Paste { text } => PaneInput::Other(json!({"type": "paste", "text": text})),
        ViewInput::Cut { text } => PaneInput::Other(json!({"type": "cut", "text": text})),
        ViewInput::Ime { text, selection_start, selection_end, commit } => {
            let mut v = json!({"type": "ime", "text": text});
            if let Some(s) = selection_start {
                v["selectionStart"] = json!(s);
            }
            if let Some(e) = selection_end {
                v["selectionEnd"] = json!(e);
            }
            if let Some(c) = commit {
                v["commit"] = json!(c);
            }
            PaneInput::Other(v)
        }
        _ => return None,
    })
}

fn user_action(input: &ViewInput) -> bool {
    match input {
        ViewInput::Key { .. } | ViewInput::Ime { .. } => true,
        ViewInput::Pointer { action, .. } => action == "down" || action == "up",
        _ => false,
    }
}

fn same_geometry(a: Option<Geometry>, b: Option<Geometry>) -> bool {
    matches!((a, b), (Some(a), Some(b)) if a == b)
}

impl Pane {
    pub(crate) fn new(hosts: Arc<Hosts>, remote: Arc<RemoteViews>, hooks: Arc<dyn PaneHooks>, rt: tokio::runtime::Handle) -> Arc<Pane> {
        Arc::new_cyclic(|me| Pane { me: me.clone(), hosts, remote, hooks, state: Mutex::default(), chain: tokio::sync::Mutex::new(()), rt })
    }

    /// A host call. The tab's screencast is shared with the remote views: the pane does not stop one that a view reads,
    /// and starts its own (its box) over a view's.
    async fn call(&self, method: &str, params: Value) -> AppResult<Value> {
        let shared = matches!(method, "screencastStart" | "screencastStop")
            && params["tabId"].as_str().is_some_and(|tab| self.remote.watches(tab));
        if shared && method == "screencastStop" {
            return Ok(json!({"ok": true}));
        }
        if shared {
            let _ = self.hosts.handle("screencastStop", json!({"tabId": params["tabId"]})).await;
        }
        self.hosts.handle(method, params).await.map_err(AppError::from)
    }

    /// The host tab whose screencast the pane runs now.
    pub(crate) fn running_host_tab(&self) -> Option<String> {
        lock(&self.state).view.as_ref().filter(|v| v.running).map(|v| v.host_tab_id.clone())
    }

    /// The pane is wanted by a window (it may not run yet).
    pub fn active(&self) -> bool {
        lock(&self.state).view.is_some()
    }

    pub fn active_tab_id(&self) -> Option<String> {
        lock(&self.state).view.as_ref().map(|v| v.tab_id.clone())
    }

    pub fn owner(&self) -> Option<String> {
        lock(&self.state).view.as_ref().map(|v| v.owner.clone())
    }

    pub async fn start(&self, tab_id: &str, host_tab_id: &str, owner: &str, dialog: Option<(String, String)>) -> AppResult<()> {
        self.stop(None).await;
        {
            let mut s = lock(&self.state);
            s.next_view += 1;
            let id = s.next_view;
            s.view = Some(View {
                id,
                tab_id: tab_id.into(),
                host_tab_id: host_tab_id.into(),
                owner: owner.into(),
                running: false,
                started: None,
                frames: BTreeMap::new(),
                last_frame: None,
                in_flight: BTreeSet::new(),
                pending: None,
                raw_frames: 0,
                watch: 0,
                input_queue: VecDeque::new(),
                input_busy: false,
                swallow_up: false,
                dialog_id: None,
                dialog_answered: false,
                dialog_seq: 0,
            });
        }
        if let Some((kind, message)) = dialog {
            self.dialog_opened(host_tab_id, &kind, &message).await;
        }
        self.sync(false).await
    }

    /// Stops the pane (of `owner` when given).
    pub async fn stop(&self, owner: Option<&str>) {
        let view = {
            let mut s = lock(&self.state);
            if s.view.as_ref().is_none_or(|v| owner.is_some_and(|o| o != v.owner)) {
                return;
            }
            s.timer += 1;
            s.view.take()
        };
        let Some(view) = view else { return };
        let _chain = self.chain.lock().await;
        if view.running {
            let _ = self.call("screencastStop", json!({"tabId": view.host_tab_id})).await;
        }
    }

    /// The hosted tab shown in the panel (or none) and the panel size. A size change waits 80 ms.
    pub fn show(&self, shown: Option<(String, Geometry)>, protected_reason: Option<String>) {
        let next = shown;
        let stopped = {
            let mut s = lock(&self.state);
            let previous = s.shown.take();
            s.shown = next.clone();
            let protected = match (&s.view, &next, &protected_reason) {
                (Some(v), Some((id, _)), Some(_)) => v.tab_id == *id,
                _ => false,
            };
            if protected {
                let view = s.view.take();
                Some((view, previous))
            } else {
                let resized = matches!((&previous, &next), (Some(a), Some(b)) if a.0 == b.0);
                s.timer += 1;
                let timer = s.timer;
                let running = s.view.as_ref().is_some_and(|v| v.running);
                drop(s);
                let me = self.me.clone();
                self.rt.spawn(async move {
                    if resized && running {
                        tokio::time::sleep(RESIZE_DELAY).await;
                    }
                    let Some(pane) = me.upgrade() else { return };
                    if resized && running && lock(&pane.state).timer != timer {
                        return;
                    }
                    let _ = pane.sync(true).await;
                });
                None
            }
        };
        if let Some((Some(view), _)) = stopped {
            self.hooks.emit(&view.owner, json!({"type": "stopped", "tabId": view.tab_id, "reason": protected_reason.unwrap_or_default()}));
            let me = self.me.clone();
            self.rt.spawn(async move {
                let Some(pane) = me.upgrade() else { return };
                let _chain = pane.chain.lock().await;
                if view.running {
                    let _ = pane.call("screencastStop", json!({"tabId": view.host_tab_id})).await;
                }
            });
        }
    }

    /// A pane frame of the host.
    pub fn frame(&self, f: &PaneFrame) {
        let send = {
            let mut s = lock(&self.state);
            let Some(view) = s.view.as_mut() else { return };
            if view.host_tab_id != f.tab_id || !view.running {
                return;
            }
            view.raw_frames += 1;
            view.last_frame = Some((f.frame.width, f.frame.height));
            if view.in_flight.len() >= MAX_IN_FLIGHT {
                view.pending = Some(f.frame.clone());
                return;
            }
            Self::prepare(&mut s, f.frame.clone())
        };
        if let Some((owner, tab, sequence, frame)) = send {
            self.hooks.frame(&owner, &tab, sequence, frame);
        }
    }

    fn prepare(s: &mut PaneState, frame: Arc<Frame>) -> Option<(String, String, u64, Arc<Frame>)> {
        s.sequence += 1;
        let sequence = s.sequence;
        let view = s.view.as_mut()?;
        view.in_flight.insert(sequence);
        view.frames.insert(sequence, (frame.width, frame.height));
        if view.frames.len() > MAX_REMEMBERED_FRAMES
            && let Some(oldest) = view.frames.keys().next().copied()
        {
            view.frames.remove(&oldest);
        }
        Some((view.owner.clone(), view.tab_id.clone(), sequence, frame))
    }

    /// `dialog.opened` of the host.
    pub async fn dialog_opened(&self, host_tab_id: &str, kind: &str, message: &str) {
        let (owner, tab_id, id) = {
            let mut s = lock(&self.state);
            let Some(view) = s.view.as_mut().filter(|v| v.host_tab_id == host_tab_id) else { return };
            view.dialog_seq += 1;
            view.dialog_answered = false;
            let id = format!("{}-{}", view.host_tab_id, view.dialog_seq);
            view.dialog_id = Some(id.clone());
            (view.owner.clone(), view.tab_id.clone(), id)
        };
        let text = self.hooks.dialog_text(&tab_id, message).await;
        let kind = if kind == "alert" { "alert" } else { "confirm" };
        self.hooks.emit(&owner, json!({"type": "dialog", "tabId": tab_id, "dialog": {"id": id, "type": kind, "message": text}}));
    }

    /// `dialog.closed` of the host.
    pub fn dialog_closed(&self, host_tab_id: &str) {
        let target = {
            let mut s = lock(&self.state);
            let Some(view) = s.view.as_mut().filter(|v| v.host_tab_id == host_tab_id && v.dialog_id.is_some()) else { return };
            view.dialog_id = None;
            (view.owner.clone(), view.tab_id.clone())
        };
        self.hooks.emit(&target.0, json!({"type": "dialog", "tabId": target.1, "dialog": null}));
    }

    /// `tab.closed` / `tab.crashed` of the host.
    pub fn tab_gone(&self, host_tab_id: &str, crashed: bool) {
        let view = {
            let mut s = lock(&self.state);
            if s.view.as_ref().is_none_or(|v| v.host_tab_id != host_tab_id) {
                return;
            }
            s.view.take()
        };
        if let Some(view) = view {
            let reason = if crashed { "The page crashed." } else { "The tab was closed." };
            self.hooks.emit(&view.owner, json!({"type": "stopped", "tabId": view.tab_id, "reason": reason}));
        }
    }

    pub fn send_input(&self, input: ViewInput) {
        let mut s = lock(&self.state);
        let Some(view) = s.view.as_mut() else { return };
        if let ViewInput::Ack { sequence } = input {
            view.in_flight.retain(|sent| *sent > sequence);
            view.frames.retain(|known, _| *known >= sequence);
            if view.in_flight.len() < MAX_IN_FLIGHT
                && let Some(pending) = view.pending.take()
                && let Some((owner, tab, sequence, frame)) = Self::prepare(&mut s, pending)
            {
                drop(s);
                self.hooks.frame(&owner, &tab, sequence, frame);
            }
            return;
        }
        if !view.running {
            return;
        }
        let (host_tab_id, owner, tab_id) = (view.host_tab_id.clone(), view.owner.clone(), view.tab_id.clone());
        match &input {
            ViewInput::Copy => {
                drop(s);
                let me = self.me.clone();
                self.rt.spawn(async move {
                    let Some(pane) = me.upgrade() else { return };
                    match pane.call("selectionText", json!({"tabId": host_tab_id, "max": VIEW_MAX_CLIPBOARD_TEXT})).await {
                        Ok(v) => {
                            let event = match v["text"].as_str() {
                                None => json!({"type": "copyTooLarge", "tabId": tab_id}),
                                Some(text) => json!({"type": "copied", "tabId": tab_id, "text": text}),
                            };
                            pane.hooks.emit(&owner, event);
                        }
                        Err(e) => pane.hooks.error("selectionText", &e.message),
                    }
                });
                return;
            }
            ViewInput::Dialog { id, accept } => {
                if view.dialog_id.as_deref() != Some(id.as_str()) || view.dialog_answered {
                    return;
                }
                view.dialog_answered = true;
                let accept = *accept;
                drop(s);
                let me = self.me.clone();
                self.rt.spawn(async move {
                    let Some(pane) = me.upgrade() else { return };
                    if let Err(e) = pane.call("handleDialog", json!({"tabId": host_tab_id, "accept": accept})).await {
                        pane.hooks.error("handleDialog", &e.message);
                    }
                });
                return;
            }
            _ => {}
        }
        let named = match &input {
            ViewInput::Pointer { sequence: Some(seq), .. } => view.frames.get(seq).copied(),
            _ => None,
        };
        let Some(pane) = pane_input_for(&input, named.or(view.last_frame)) else { return };
        if user_action(&input) {
            drop(s);
            self.hooks.user_input(&tab_id);
            s = lock(&self.state);
        }
        let Some(view) = s.view.as_mut().filter(|v| v.tab_id == tab_id) else { return };
        if pane.is_move() && view.input_queue.back().is_some_and(PaneInput::is_move) {
            view.input_queue.pop_back();
        }
        view.input_queue.push_back(pane);
        if view.input_busy {
            return;
        }
        view.input_busy = true;
        let id = view.id;
        drop(s);
        let me = self.me.clone();
        self.rt.spawn(async move {
            if let Some(pane) = me.upgrade() {
                pane.run_inputs(id).await;
            }
        });
    }

    /// One `paneInput` call at a time per pane (the host runs every request in its own task).
    async fn run_inputs(&self, id: u64) {
        loop {
            let (next, host_tab_id, owner, tab_id) = {
                let mut s = lock(&self.state);
                let Some(view) = s.view.as_mut().filter(|v| v.id == id) else { return };
                match view.input_queue.pop_front() {
                    Some(next) => (next, view.host_tab_id.clone(), view.owner.clone(), view.tab_id.clone()),
                    None => {
                        view.input_busy = false;
                        return;
                    }
                }
            };
            if let PaneInput::Pointer { action, button, x, y, .. } = &next {
                if action == "down" && button == "left" {
                    match self.file_input_click(&host_tab_id, &owner, *x, *y).await {
                        Ok(true) => {
                            if let Some(v) = lock(&self.state).view.as_mut().filter(|v| v.id == id) {
                                v.swallow_up = true;
                            }
                            continue;
                        }
                        Ok(false) => {}
                        Err(e) => self.hooks.error("fileInput", &e.message),
                    }
                } else if action == "up" {
                    let swallowed = lock(&self.state).view.as_mut().filter(|v| v.id == id).is_some_and(|v| std::mem::take(&mut v.swallow_up));
                    if swallowed {
                        continue;
                    }
                }
                if action == "down" {
                    self.hooks.pressed(&tab_id, *x, *y).await;
                }
            }
            if let Err(e) = self.call("paneInput", json!({"tabId": host_tab_id, "input": next.value()})).await {
                self.hooks.error("paneInput", &e.message);
            }
        }
    }

    /// The page asked for files at this point: the app's picker answers, and the files go to the input.
    async fn file_input_click(&self, host_tab_id: &str, owner: &str, x: f64, y: f64) -> AppResult<bool> {
        let mark = random_uuid();
        let probe = self.call("evaluate", json!({"tabId": host_tab_id, "expression": upload_target_probe(x, y, &mark, false)})).await?;
        let value = &probe["value"];
        let (Some(multiple), Some(accept), true) = (value["multiple"].as_bool(), value["accept"].as_str(), value["input"].is_boolean()) else {
            return Ok(false);
        };
        let paths = self.hooks.pick_files(owner, multiple, accept).await;
        if let Some(paths) = paths.filter(|p| !p.is_empty()) {
            self.upload_marked(host_tab_id, &mark, &paths).await?;
        }
        Ok(true)
    }

    /// Files dropped on the pane go through the host's `uploadFiles` to the input at that point.
    pub async fn drop_files(&self, drop: LiveViewDrop) {
        let target = {
            let s = lock(&self.state);
            let Some(view) = s.view.as_ref().filter(|v| v.running) else { return };
            let named = drop.sequence.and_then(|seq| view.frames.get(&seq).copied());
            let Some((w, h)) = named.or(view.last_frame) else { return };
            (view.host_tab_id.clone(), view.tab_id.clone(), w, h)
        };
        let (host_tab_id, tab_id, w, h) = target;
        self.hooks.user_input(&tab_id);
        let mark = random_uuid();
        let probe = upload_target_probe(drop.x * w as f64, drop.y * h as f64, &mark, true);
        let result = async {
            let value = self.call("evaluate", json!({"tabId": host_tab_id, "expression": probe})).await?;
            let v = &value["value"];
            if v["multiple"].is_boolean() && v["accept"].is_string() && v["input"].is_boolean() {
                self.upload_marked(&host_tab_id, &mark, &drop.paths).await?;
            }
            Ok::<(), AppError>(())
        }
        .await;
        if let Err(e) = result {
            self.hooks.error("dropFiles", &e.message);
        }
    }

    async fn upload_marked(&self, host_tab_id: &str, mark: &str, paths: &[String]) -> AppResult<()> {
        let paths: Vec<&String> = paths.iter().take(MAX_DROPPED_FILES).collect();
        let sent = self.call("uploadFiles", json!({"tabId": host_tab_id, "target": {"kind": "css", "selector": format!("[{UPLOAD_MARK}=\"{mark}\"]")}, "paths": paths})).await;
        let clear = format!("document.querySelectorAll('[{UPLOAD_MARK}]').forEach((e) => e.removeAttribute('{UPLOAD_MARK}'))");
        let _ = self.call("evaluate", json!({"tabId": host_tab_id, "expression": clear})).await;
        sent.map(|_| ())
    }

    fn watch_frames(&self, id: u64, attempt: u32) {
        if attempt >= 3 {
            return;
        }
        let seen = {
            let mut s = lock(&self.state);
            let Some(view) = s.view.as_mut().filter(|v| v.id == id) else { return };
            view.watch += 1;
            (view.raw_frames, view.watch)
        };
        let me = self.me.clone();
        self.rt.spawn(async move {
            tokio::time::sleep(FRAME_WATCH).await;
            let Some(pane) = me.upgrade() else { return };
            let quiet = |pane: &Pane| {
                let s = lock(&pane.state);
                let wanted = s.shown.as_ref().map(|(_, g)| (g.width.round() as u32, g.height.round() as u32));
                s.view
                    .as_ref()
                    .filter(|v| v.id == id && v.running && v.watch == seen.1 && (v.raw_frames == seen.0 || v.last_frame != wanted))
                    .map(|v| (v.host_tab_id.clone(), v.tab_id.clone()))
            };
            if quiet(&pane).is_none() {
                return;
            }
            let _chain = pane.chain.lock().await;
            let Some((host_tab_id, tab_id)) = quiet(&pane) else { return };
            let shown = lock(&pane.state).shown.clone().filter(|(t, _)| *t == tab_id).map(|(_, g)| g);
            let Some(shown) = shown else { return };
            let (w, h) = screencast_box(shown);
            let restarted = async {
                pane.call("screencastStop", json!({"tabId": host_tab_id})).await?;
                pane.call("viewport", viewport_params(&host_tab_id, shown)).await?;
                pane.call("screencastStart", screencast_params(&host_tab_id, (w, h))).await
            }
            .await;
            match restarted {
                Ok(_) => pane.watch_frames(id, attempt + 1),
                Err(e) => pane.hooks.error("pane", &e.message),
            }
        });
    }

    /// Brings the host in line: screencast on when wanted and shown, off otherwise; viewport and box follow the panel.
    async fn sync(&self, quiet: bool) -> AppResult<()> {
        let _chain = self.chain.lock().await;
        let (id, host_tab_id, running, started, shown) = {
            let s = lock(&self.state);
            let Some(view) = s.view.as_ref() else { return Ok(()) };
            let shown = s.shown.as_ref().filter(|(t, _)| *t == view.tab_id).map(|(_, g)| *g);
            (view.id, view.host_tab_id.clone(), view.running, view.started, shown)
        };
        let outcome: AppResult<()> = async {
            let Some(shown) = shown else {
                if let Some(v) = lock(&self.state).view.as_mut().filter(|v| v.id == id) {
                    v.watch += 1;
                    v.running = false;
                }
                if running {
                    self.call("screencastStop", json!({"tabId": host_tab_id})).await?;
                }
                return Ok(());
            };
            if running && same_geometry(started, Some(shown)) {
                return Ok(());
            }
            let (bw, bh) = screencast_box(shown);
            let old = if running { started.map(screencast_box) } else { None };
            if old == Some((bw, bh)) {
                self.call("viewport", viewport_params(&host_tab_id, shown)).await?;
                if let Some(v) = lock(&self.state).view.as_mut().filter(|v| v.id == id) {
                    v.started = Some(shown);
                }
                self.watch_frames(id, 0);
                return Ok(());
            }
            if running {
                if let Some(v) = lock(&self.state).view.as_mut().filter(|v| v.id == id) {
                    v.running = false;
                }
                self.call("screencastStop", json!({"tabId": host_tab_id})).await?;
            }
            {
                let mut s = lock(&self.state);
                let Some(v) = s.view.as_mut().filter(|v| v.id == id) else { return Ok(()) };
                v.in_flight.clear();
                v.pending = None;
                v.running = true;
                v.started = Some(shown);
            }
            self.call("viewport", viewport_params(&host_tab_id, shown)).await?;
            self.call("screencastStart", screencast_params(&host_tab_id, (bw, bh))).await?;
            self.watch_frames(id, 0);
            Ok(())
        }
        .await;
        let Err(error) = outcome else { return Ok(()) };
        let owner_tab = {
            let mut s = lock(&self.state);
            let found = s.view.as_ref().filter(|v| v.id == id).map(|v| (v.owner.clone(), v.tab_id.clone()));
            if found.is_some() {
                s.view = None;
            }
            found
        };
        self.hooks.error("pane", &error.message);
        if !quiet {
            return Err(error);
        }
        if let Some((owner, tab_id)) = owner_tab {
            self.hooks.emit(&owner, json!({"type": "stopped", "tabId": tab_id, "reason": error.message}));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn geometry_follows_the_typescript_rules() {
        assert_eq!(clamp_geometry(Geometry { width: 50.4, height: 5_000.0, scale: 0.5 }), Geometry { width: 100.0, height: 4_000.0, scale: 1.0 });
        assert_eq!(clamp_geometry(Geometry { width: f64::NAN, height: 800.6, scale: f64::INFINITY }), Geometry { width: 100.0, height: 801.0, scale: 1.0 });
        assert_eq!(screencast_box(Geometry { width: 1_600.0, height: 1_000.0, scale: 2.0 }), (2_560.0, 1_600.0));
        assert_eq!(screencast_box(Geometry { width: 800.0, height: 600.0, scale: 1.5 }), (1_200.0, 900.0));
    }

    #[test]
    fn pointer_inputs_use_the_frame_the_person_saw() {
        let input = ViewInput::Pointer { action: "down".into(), x: 0.5, y: 0.25, sequence: None, button: "left".into(), click_count: 1, delta_x: 0.0, delta_y: 0.0, modifiers: 2 };
        let pane = pane_input_for(&input, Some((1_000, 800))).unwrap();
        assert_eq!(pane.value(), json!({"type": "pointer", "action": "down", "x": 500.0, "y": 200.0, "button": "left", "clickCount": 1, "deltaX": 0.0, "deltaY": 0.0, "modifiers": 2}));
        assert!(pane_input_for(&input, None).is_none());
        assert!(pane_input_for(&ViewInput::Copy, Some((1, 1))).is_none());
    }

    #[test]
    fn the_probe_is_the_typescript_script() {
        let script = upload_target_probe(10.0, 20.5, "m", true);
        assert!(script.contains("document.elementFromPoint(10, 20.5)"));
        assert!(script.contains("const target = input || (true ? element : null);"));
        assert!(script.contains("target.setAttribute('data-codebot-upload', \"m\");"));
    }
}
