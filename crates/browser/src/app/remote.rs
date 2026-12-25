//! Live views of a tab for Team API peers: the `startView`, `dispatchViewInput`, `copyViewSelection` and
//! `answerViewDialog` of the TS `BrowserHost` that `src/main/browser-view-gateway.ts` uses. The host's gateway
//! (`codebot_host::browser_view`) owns the sessions and the sockets; this module gives each view the frames, the
//! dialogs and the end of its tab, and sends its input to the page.
//!
//! A view shares the tab's screencast with the browser panel (the host runs one screencast per tab): the pane does not
//! stop a screencast that a remote view still reads ([`RemoteViews::watches`]), and a remote view does not stop one
//! that the pane shows.
use super::inputs::{VIEW_MAX_CLIPBOARD_TEXT, ViewInput, decode_view_input};
use super::text::js_len;
use super::pane::pane_input_value;
use super::text::{AppError, AppResult};
use super::{BrowserApp, lock};
use crate::host::PaneFrame;
use crate::screencast::Frame;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;

/// `PAGE_COPY_SCRIPT` of `browser-cdp.ts`: resolves with the text of the person's next copy in the page.
const PAGE_COPY_SCRIPT: &str = r#"(() => {
  const key = Symbol.for("codebot.pageCopy");
  let state = globalThis[key];
  if (!state) {
    state = { waits: [] };
    Object.defineProperty(globalThis, key, { value: state });
    const active = () => navigator.userActivation?.isActive === true;
    const report = (text) => {
      if (typeof text !== "string" || text.length === 0 || text.length > 100000) return;
      const waits = state.waits;
      state.waits = [];
      for (const wake of waits) wake(text);
    };
    const proto = globalThis.Clipboard?.prototype;
    const writeText = proto?.writeText;
    if (writeText) proto.writeText = { writeText(text) { if (active()) report(String(text)); return writeText.apply(this, arguments); } }.writeText;
    const write = proto?.write;
    if (write) proto.write = { write(items) {
      if (active()) Promise.resolve().then(async () => {
        for (const item of items) if (item.types.includes("text/plain")) return report(await (await item.getType("text/plain")).text());
      }).catch(() => {});
      return write.apply(this, arguments);
    } }.write;
    addEventListener("copy", (event) => {
      if (!event.isTrusted || !active()) return;
      const selection = String(getSelection() ?? "");
      const data = event.clipboardData;
      let set = null;
      if (data) {
        const setData = data.setData;
        data.setData = function (type, value) {
          const kind = String(type).toLowerCase();
          if (kind === "text" || kind === "text/plain") set = String(value);
          return setData.apply(this, arguments);
        };
      }
      setTimeout(() => report(event.defaultPrevented ? set : selection));
    }, true);
  }
  return new Promise((resolve) => { state.waits.push(resolve); });
})()"#;

/// What is under a point of the page: its link, its image, a selection, an editable field.
const MENU_SCRIPT: &str = r#"(x, y) => {
  const element = document.elementFromPoint(x, y);
  const closest = (selector) => (element && element.closest ? element.closest(selector) : null);
  const link = closest("a[href]");
  const image = closest("img");
  const field = closest("textarea, input:not([type=checkbox]):not([type=radio]):not([type=button]):not([type=submit]):not([type=reset]):not([type=file]):not([type=image]):not([type=range]):not([type=color])");
  const editable = Boolean(field) || Boolean(element && element.isContentEditable);
  return { link: link ? String(link.href) : "", image: image ? String(image.currentSrc || image.src) : "", selection: String(getSelection() ?? "").trim().length > 0, editable };
}"#;

/// `BROWSER_VIEW_CONTEXT_MENU_URL_MAX_LENGTH`.
const MENU_URL_LIMIT: usize = 2_048;

/// `browserContextMenuItems` and `viewContextMenu`: the items of the menu, with the link and the image address.
pub(super) fn context_menu(found: &Value) -> Value {
    let address = |name: &str| found[name].as_str().filter(|url| !url.is_empty() && js_len(url) <= MENU_URL_LIMIT).map(str::to_string);
    let (link, image) = (address("link"), address("image"));
    let selection = found["selection"] == json!(true);
    let editable = found["editable"] == json!(true);
    let mut items = Vec::new();
    if link.is_some() {
        items.push("copy-link");
    }
    if image.is_some() {
        items.push("copy-image-address");
    }
    if selection || editable {
        if selection && editable {
            items.push("cut");
        }
        if selection {
            items.push("copy");
        }
        if editable {
            items.push("paste");
        }
        items.push("select-all");
    }
    let mut menu = json!({ "items": items });
    if let Some(link) = link {
        menu["link"] = json!(link);
    }
    if let Some(image) = image {
        menu["image"] = json!(image);
    }
    menu
}

/// The largest frame box of a remote view (the host's default screencast size).
const DEFAULT_BOX: (u32, u32) = (1_280, 800);
const MAX_BOX: (u32, u32) = (2_560, 1_600);

/// How long a view waits for its first frame, and how often the screencast starts again for it.
const FRAME_WAIT: Duration = Duration::from_secs(1);
const FRAME_TRIES: u32 = 3;

/// What a remote view gets.
#[derive(Clone)]
pub enum RemoteViewEvent {
    Frame(Arc<Frame>),
    /// A page dialog (`{ id, type, message }`), or `None` when it closed.
    Dialog(Option<Value>),
    /// The view ended (the tab closed or crashed, the browser stopped).
    Ended(String),
    /// The CSS cursor under the pointer of the view changed (only for a view that asked for it).
    Cursor(String),
    /// A press of the view opened the file window of the page (only for a view that takes files): the answer is
    /// [`BrowserApp::remote_view_files`] with this id.
    FileChooser { id: String, multiple: bool, folder: bool },
}

/// What a remote view asks for.
#[derive(Clone, Copy, Debug, Default)]
pub struct RemoteViewOptions {
    /// The largest frame the peer wants (the host's default box without it).
    pub frame_box: Option<(u32, u32)>,
    /// The page size the peer wants (a phone-sized viewport); the page gets its old size back when the view ends.
    pub viewport: Option<(u32, u32)>,
    /// The peer shows the page's cursor.
    pub cursor: bool,
    /// The peer can send files of its computer to the page.
    pub files: bool,
}

/// A started remote view: its id and its events.
pub struct RemoteView {
    pub id: u64,
    pub events: mpsc::UnboundedReceiver<RemoteViewEvent>,
}

struct Watch {
    tab_id: String,
    host_tab_id: String,
    tx: mpsc::UnboundedSender<RemoteViewEvent>,
    cursor: bool,
    files: bool,
    /// The file input of the page that waits for the files of this view.
    chooser: Option<Chooser>,
    /// The view got a frame.
    drawn: bool,
}

/// A file input of a page that waits for files, as the host names it.
struct Chooser {
    id: String,
    session: Value,
    input: Value,
}

/// The page sizes that remote views of one tab asked for (TS `ViewerViewports`): the newest one applies; the page
/// gets `base` back when the last one ends.
#[derive(Default)]
struct HeldViewports {
    held: Vec<(u64, u32, u32)>,
    base: Option<Value>,
}

#[derive(Default)]
struct Dialog {
    id: String,
    answered: bool,
}

#[derive(Default)]
struct State {
    next: u64,
    views: HashMap<u64, Watch>,
    /// The open dialog of each host tab, as the remote views see it.
    dialogs: HashMap<String, Dialog>,
    dialog_seq: u64,
    chooser_seq: u64,
    viewports: HashMap<String, HeldViewports>,
}

/// The remote views of the app's tabs.
#[derive(Default)]
pub struct RemoteViews {
    state: Mutex<State>,
}

impl RemoteViews {
    /// A remote view reads the screencast of this host tab.
    pub fn watches(&self, host_tab_id: &str) -> bool {
        lock(&self.state).views.values().any(|w| w.host_tab_id == host_tab_id)
    }

    /// A pane frame of the host: to every view of its tab.
    pub(crate) fn frame(&self, f: &PaneFrame) {
        let mut s = lock(&self.state);
        for watch in s.views.values_mut().filter(|w| w.host_tab_id == f.tab_id) {
            watch.drawn = true;
            let _ = watch.tx.send(RemoteViewEvent::Frame(f.frame.clone()));
        }
    }

    /// The view is open and got no frame yet.
    fn waits_for_frame(&self, view_id: u64) -> bool {
        lock(&self.state).views.get(&view_id).is_some_and(|watch| !watch.drawn)
    }

    /// `cursor` of the host: to the views of the tab that asked for the cursor.
    pub(crate) fn cursor(&self, host_tab_id: &str, cursor: &str) {
        for watch in lock(&self.state).views.values().filter(|w| w.host_tab_id == host_tab_id && w.cursor) {
            let _ = watch.tx.send(RemoteViewEvent::Cursor(cursor.to_string()));
        }
    }

    fn wants_cursor(&self, host_tab_id: &str) -> bool {
        lock(&self.state).views.values().any(|w| w.host_tab_id == host_tab_id && w.cursor)
    }

    /// The host tab of a view and its app tab.
    fn target(&self, view_id: u64) -> Option<(String, String)> {
        lock(&self.state).views.get(&view_id).map(|w| (w.tab_id.clone(), w.host_tab_id.clone()))
    }

    fn takes_files(&self, view_id: u64) -> bool {
        lock(&self.state).views.get(&view_id).is_some_and(|watch| watch.files)
    }

    /// `file.chooser` of the host: the view asks its person. The answer is the input that gets no files now: the one that
    /// waited before, or this one when the view is gone.
    fn chooser_opened(&self, view_id: u64, payload: &Value) -> Option<Chooser> {
        let mut s = lock(&self.state);
        s.chooser_seq += 1;
        let id = format!("f{}", s.chooser_seq);
        let chooser = Chooser { id: id.clone(), session: payload["session"].clone(), input: payload["input"].clone() };
        let Some(watch) = s.views.get_mut(&view_id) else { return Some(chooser) };
        let (multiple, folder) = (payload["multiple"] == json!(true), payload["folder"] == json!(true));
        let _ = watch.tx.send(RemoteViewEvent::FileChooser { id, multiple, folder });
        watch.chooser.replace(chooser)
    }

    fn take_chooser(&self, view_id: u64, id: &str) -> Option<Chooser> {
        lock(&self.state).views.get_mut(&view_id)?.chooser.take_if(|chooser| chooser.id == id)
    }

    fn send_tab(&self, host_tab_id: &str, event: &RemoteViewEvent) {
        for watch in lock(&self.state).views.values().filter(|w| w.host_tab_id == host_tab_id) {
            let _ = watch.tx.send(event.clone());
        }
    }

    /// `dialog.opened` of the host: a new dialog id for the remote views of the tab, `None` without one.
    pub(crate) fn dialog_opened(&self, host_tab_id: &str) -> Option<String> {
        let mut s = lock(&self.state);
        if !s.views.values().any(|w| w.host_tab_id == host_tab_id) {
            return None;
        }
        s.dialog_seq += 1;
        let id = format!("r{}", s.dialog_seq);
        s.dialogs.insert(host_tab_id.to_string(), Dialog { id: id.clone(), answered: false });
        Some(id)
    }

    pub(crate) fn dialog_shown(&self, host_tab_id: &str, dialog: Value) {
        self.send_tab(host_tab_id, &RemoteViewEvent::Dialog(Some(dialog)));
    }

    /// `dialog.closed` of the host.
    pub(crate) fn dialog_closed(&self, host_tab_id: &str) {
        if lock(&self.state).dialogs.remove(host_tab_id).is_some() {
            self.send_tab(host_tab_id, &RemoteViewEvent::Dialog(None));
        }
    }

    fn views_of(&self, host_tab_id: &str) -> Vec<(u64, mpsc::UnboundedSender<RemoteViewEvent>)> {
        lock(&self.state).views.iter().filter(|(_, watch)| watch.host_tab_id == host_tab_id).map(|(id, watch)| (*id, watch.tx.clone())).collect()
    }

    /// `tab.closed` / `tab.crashed` of the host: the views of the tab end.
    pub(crate) fn tab_gone(&self, host_tab_id: &str, crashed: bool) {
        let reason = if crashed { "The page crashed." } else { "The tab was closed." };
        let mut s = lock(&self.state);
        s.dialogs.remove(host_tab_id);
        s.views.retain(|_, w| {
            if w.host_tab_id != host_tab_id {
                return true;
            }
            let _ = w.tx.send(RemoteViewEvent::Ended(reason.to_string()));
            false
        });
    }

    /// The browser stopped: every view ends.
    pub(crate) fn end_all(&self, reason: &str) {
        let mut s = lock(&self.state);
        s.dialogs.clear();
        for (_, w) in s.views.drain() {
            let _ = w.tx.send(RemoteViewEvent::Ended(reason.to_string()));
        }
    }
}

/// A screencast that runs already (the pane's, or another view's) is shared.
fn already_running(error: &AppError) -> bool {
    error.message.contains("already running")
}

impl BrowserApp {
    /// `startView(tabId, ...)` for a Team API peer: the tab's frames, dialogs and end go to the view's events.
    /// `frame_box`: the largest frame the peer wants (the host's default box without it).
    pub async fn start_remote_view(&self, tab_id: &str, options: RemoteViewOptions) -> AppResult<RemoteView> {
        if lock(&self.state).tab(tab_id).is_none() {
            return Err(AppError::text("error.backend.browserTabNotFound", &[]));
        }
        self.wake(tab_id).await;
        let Some(host_id) = self.page_of(tab_id).await else { return Err(AppError::text("error.backend.browserViewFailed", &[])) };
        self.require_no_shown_secret(tab_id, "Browser view").map_err(|_| AppError::text("error.backend.browserViewHidden", &[]))?;
        let (tx, events) = mpsc::unbounded_channel();
        let id = {
            let mut s = lock(&self.remote.state);
            s.next += 1;
            let id = s.next;
            let (tab_id, host_tab_id, cursor, files) = (tab_id.to_string(), host_id.clone(), options.cursor, options.files);
            let watch = Watch { tab_id, host_tab_id, tx, cursor, files, chooser: None, drawn: false };
            s.views.insert(id, watch);
            id
        };
        if let Some((kind, message)) = self.open_dialog_text(tab_id) {
            self.remote_dialog_opened(&host_id, &kind, &message).await;
        }
        if options.cursor {
            let _ = self.host_call("cursorWatch", json!({"tabId": host_id, "enabled": true})).await;
        }
        if let Some((width, height)) = options.viewport
            && let Err(error) = self.push_viewport(&host_id, id, width, height).await
        {
            self.stop_remote_view(id).await;
            return Err(error);
        }
        let (width, height) = options.frame_box.unwrap_or(DEFAULT_BOX);
        let params = json!({
            "tabId": host_id,
            "quality": 70,
            "maxWidth": width.clamp(100, MAX_BOX.0),
            "maxHeight": height.clamp(100, MAX_BOX.1),
        });
        match self.host_call("screencastStart", params).await {
            Ok(_) => {}
            Err(error) if already_running(&error) => {
                let _ = self.host_call("screencastRefresh", json!({"tabId": host_id})).await;
            }
            Err(error) => {
                self.stop_remote_view(id).await;
                return Err(error);
            }
        }
        self.watch_first_frame(id, host_id);
        Ok(RemoteView { id, events })
    }

    /// A view without a frame after a while gets the screencast started again (as the pane does): a page that does not
    /// change sends only the first frame, and that one can be lost.
    fn watch_first_frame(&self, view_id: u64, host_tab_id: String) {
        let me = self.me.clone();
        self.rt.spawn(async move {
            for _ in 0..FRAME_TRIES {
                tokio::time::sleep(FRAME_WAIT).await;
                let Some(app) = me.upgrade().filter(|app| app.remote.waits_for_frame(view_id)) else { return };
                let _ = app.host_call("screencastRefresh", json!({"tabId": host_tab_id})).await;
            }
        });
    }

    /// The page of the tab gets the view's size (the first view keeps the size the page had).
    async fn push_viewport(&self, host_tab_id: &str, view_id: u64, width: u32, height: u32) -> AppResult<()> {
        let first = lock(&self.remote.state).viewports.get(host_tab_id).is_none_or(|held| held.held.is_empty());
        let base = if first { Some(self.host_call("viewportGet", json!({"tabId": host_tab_id})).await.unwrap_or(Value::Null)) } else { None };
        {
            let mut s = lock(&self.remote.state);
            let held = s.viewports.entry(host_tab_id.to_string()).or_default();
            if let Some(base) = base {
                held.base = Some(base);
            }
            held.held.push((view_id, width, height));
        }
        self.host_call("viewport", json!({"tabId": host_tab_id, "width": width, "height": height, "scale": 1})).await.map(|_| ())
    }

    /// The view's size ends: the newest other view's size applies, else the page's old size.
    async fn release_viewport(&self, host_tab_id: &str, view_id: u64) {
        let next = {
            let mut s = lock(&self.remote.state);
            let Some(held) = s.viewports.get_mut(host_tab_id) else { return };
            let before = held.held.len();
            held.held.retain(|(id, _, _)| *id != view_id);
            if held.held.len() == before {
                return;
            }
            match held.held.last() {
                Some((_, width, height)) => Ok((*width, *height)),
                None => {
                    let base = held.base.take();
                    s.viewports.remove(host_tab_id);
                    Err(base)
                }
            }
        };
        let _ = match next {
            Ok((width, height)) => {
                self.host_call("viewport", json!({"tabId": host_tab_id, "width": width, "height": height, "scale": 1})).await
            }
            Err(Some(base)) if base["width"].is_u64() && base["height"].is_u64() => {
                let scale = base["scale"].as_f64().unwrap_or(1.0);
                self.host_call("viewport", json!({"tabId": host_tab_id, "width": base["width"], "height": base["height"], "scale": scale}))
                    .await
            }
            Err(_) => self.host_call("viewportClear", json!({"tabId": host_tab_id})).await,
        };
    }

    /// The view ended (its socket closed or the host revoked it): the screencast stops when nobody reads it.
    pub async fn stop_remote_view(&self, view_id: u64) {
        let Some(mut watch) = lock(&self.remote.state).views.remove(&view_id) else { return };
        if let Some(chooser) = watch.chooser.take() {
            self.answer_chooser(&watch.host_tab_id, chooser, &[]);
        }
        self.release_viewport(&watch.host_tab_id, view_id).await;
        if watch.cursor && !self.remote.wants_cursor(&watch.host_tab_id) {
            let _ = self.host_call("cursorWatch", json!({"tabId": watch.host_tab_id, "enabled": false})).await;
        }
        if self.remote.watches(&watch.host_tab_id) || self.pane.running_host_tab().as_deref() == Some(watch.host_tab_id.as_str()) {
            return;
        }
        let _ = self.host_call("screencastStop", json!({"tabId": watch.host_tab_id})).await;
    }

    pub(super) fn end_remote_views(&self, host_tab_id: &str, reason: &str) {
        for (id, events) in self.remote.views_of(host_tab_id) {
            let _ = events.send(RemoteViewEvent::Ended(reason.to_string()));
            let me = self.me.clone();
            self.rt.spawn(async move {
                if let Some(app) = me.upgrade() {
                    app.stop_remote_view(id).await;
                }
            });
        }
    }

    /// `dispatchViewInput`: a `BrowserViewInput` (pointer, key, paste, cut, ime) of the view; a pointer's fractions are
    /// of `frame`, the size of the frame the peer saw.
    pub async fn remote_view_input(&self, view_id: u64, input: &Value, frame: Option<(u32, u32)>) -> AppResult<()> {
        let Some((tab_id, host_tab_id)) = self.remote.target(view_id) else { return Ok(()) };
        let input = decode_view_input(input)?;
        let user_action = match &input {
            ViewInput::Key { .. } | ViewInput::Ime { .. } => true,
            ViewInput::Pointer { action, .. } => action == "down" || action == "up",
            _ => false,
        };
        let Some(value) = pane_input_value(&input, frame) else { return Ok(()) };
        if user_action {
            self.note_person_input(&tab_id);
        }
        let mut request = json!({"tabId": host_tab_id, "input": value});
        if self.remote.takes_files(view_id) {
            request["view"] = json!(view_id);
        }
        self.host_call("paneInput", request).await.map(|_| ())
    }

    pub(super) fn remote_file_chooser(&self, host_tab_id: &str, view_id: u64, payload: &Value) {
        if let Some(chooser) = self.remote.chooser_opened(view_id, payload) {
            self.answer_chooser(host_tab_id, chooser, &[]);
        }
    }

    /// The input gets the files; without files the page hears that the person chose none.
    fn answer_chooser(&self, host_tab_id: &str, chooser: Chooser, paths: &[String]) {
        let answer = json!({"tabId": host_tab_id, "session": chooser.session, "input": chooser.input, "paths": paths});
        self.give_files("chooseFiles", answer);
    }

    /// Nobody waits for this call: a page that shows a dialog for its new files answers only after the dialog.
    fn give_files(&self, method: &'static str, params: Value) {
        let me = self.me.clone();
        self.rt.spawn(async move {
            let Some(app) = me.upgrade() else { return };
            if let Err(error) = app.host_call(method, params).await {
                app.shell.log(method, &error.message);
            }
        });
    }

    /// Keeps a file that the person of the view sent for the page. The answer is the word for it in
    /// [`Self::remote_view_files`] and [`Self::remote_view_drop`].
    pub async fn remote_view_keep_file(&self, view_id: u64, name: String, bytes: Vec<u8>) -> AppResult<String> {
        let ended = || AppError::new("The view ended.");
        let (tab_id, _) = self.remote.target(view_id).filter(|_| self.remote.takes_files(view_id)).ok_or_else(ended)?;
        let (files, kept_for) = (self.sent_files.clone(), tab_id.clone());
        let kept = self.rt.spawn_blocking(move || files.keep(&kept_for, &name, &bytes)).await;
        if lock(&self.state).tab(&tab_id).is_none() {
            self.sent_files.forget(&tab_id);
            return Err(ended());
        }
        kept.map_err(|error| AppError::new(error.to_string()))?.map_err(|error| AppError::new(error.to_string()))
    }

    /// The person of the view answered the file window `chooser_id`; without files they chose none.
    pub fn remote_view_files(&self, view_id: u64, chooser_id: &str, files: &[String]) {
        let Some((tab_id, host_tab_id)) = self.remote.target(view_id) else { return };
        let Some(chooser) = self.remote.take_chooser(view_id, chooser_id) else { return };
        self.note_person_input(&tab_id);
        self.answer_chooser(&host_tab_id, chooser, &self.sent_files.paths(&tab_id, files).unwrap_or_default());
    }

    /// The person of the view dropped files at `fraction` of the frame that they saw: the page gets a real drag of them.
    pub fn remote_view_drop(&self, view_id: u64, fraction: (f64, f64), frame: (u32, u32), files: &[String]) {
        let Some((tab_id, host_tab_id)) = self.remote.target(view_id) else { return };
        let Some(paths) = self.sent_files.paths(&tab_id, files).filter(|paths| !paths.is_empty()) else { return };
        self.note_person_input(&tab_id);
        let (x, y) = (fraction.0 * f64::from(frame.0), fraction.1 * f64::from(frame.1));
        self.give_files("dropFiles", json!({"tabId": host_tab_id, "x": x, "y": y, "paths": paths}));
    }

    /// `copyViewSelection`: the selected text of the page, `None` when it is longer than `max`.
    pub async fn remote_view_copy(&self, view_id: u64, max: usize) -> AppResult<Option<String>> {
        let Some((_, host_tab_id)) = self.remote.target(view_id) else { return Ok(Some(String::new())) };
        let max = max.min(VIEW_MAX_CLIPBOARD_TEXT);
        let value = self.host_call("selectionText", json!({"tabId": host_tab_id, "max": max})).await?;
        Ok(value["text"].as_str().map(str::to_string))
    }

    /// The view runs still.
    pub fn remote_view_open(&self, view_id: u64) -> bool {
        self.remote.target(view_id).is_some()
    }

    /// Waits (at most 20 s) for the person's next copy in the page of the view (`onPageCopy`): its text, `None` when no
    /// copy came.
    pub async fn remote_view_page_copy(&self, view_id: u64) -> AppResult<Option<String>> {
        let Some((_, host_tab_id)) = self.remote.target(view_id) else { return Err(AppError::new("The view ended.")) };
        let expression = format!("Promise.race([{PAGE_COPY_SCRIPT}, new Promise((resolve) => setTimeout(() => resolve(null), 20000))])");
        let value = self
            .host_call("evaluate", json!({"tabId": host_tab_id, "expression": expression, "awaitPromise": true, "timeoutMs": 25_000}))
            .await?;
        Ok(value["value"].as_str().filter(|text| !text.is_empty() && text.chars().count() <= VIEW_MAX_CLIPBOARD_TEXT).map(str::to_string))
    }

    /// The context menu of a right click at `fraction` of the frame the peer saw (`BrowserViewContextMenu`).
    pub async fn remote_view_context_menu(&self, view_id: u64, fraction: (f64, f64), frame: (u32, u32)) -> AppResult<Value> {
        let Some((_, host_tab_id)) = self.remote.target(view_id) else { return Err(AppError::new("The view ended.")) };
        let (x, y) = (fraction.0 * f64::from(frame.0), fraction.1 * f64::from(frame.1));
        let expression = format!("({MENU_SCRIPT})({x}, {y})");
        let value = self.host_call("evaluate", json!({"tabId": host_tab_id, "expression": expression, "timeoutMs": 3_000})).await?;
        Ok(context_menu(&value["value"]))
    }

    /// `answerViewDialog`: the answer of the open dialog `dialog_id`, once.
    pub async fn remote_view_dialog(&self, view_id: u64, dialog_id: &str, accept: bool) -> AppResult<()> {
        let Some((_, host_tab_id)) = self.remote.target(view_id) else { return Ok(()) };
        {
            let mut s = lock(&self.remote.state);
            let Some(dialog) = s.dialogs.get_mut(&host_tab_id).filter(|d| d.id == dialog_id && !d.answered) else {
                return Ok(());
            };
            dialog.answered = true;
        }
        self.host_call("handleDialog", json!({"tabId": host_tab_id, "accept": accept})).await.map(|_| ())
    }

    /// `dialog.opened` of the host for the remote views (the text hidden as the panel's).
    pub(super) async fn remote_dialog_opened(&self, host_tab_id: &str, kind: &str, message: &str) {
        let Some(id) = self.remote.dialog_opened(host_tab_id) else { return };
        let tab_id = lock(&self.state).by_host(host_tab_id).map(|t| t.id.clone()).unwrap_or_default();
        let text = self.dialog_text(&tab_id, message).await;
        let kind = if kind == "alert" { "alert" } else { "confirm" };
        self.remote.dialog_shown(host_tab_id, json!({"id": id, "type": kind, "message": text}));
    }
}
