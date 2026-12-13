//! Live views of a tab for Team API peers: the `startView`, `dispatchViewInput`, `copyViewSelection` and
//! `answerViewDialog` of the TS `BrowserHost` that `src/main/browser-view-gateway.ts` uses. The host's gateway
//! (`codebot_host::browser_view`) owns the sessions and the sockets; this module gives each view the frames, the
//! dialogs and the end of its tab, and sends its input to the page.
//!
//! A view shares the tab's screencast with the browser panel (the host runs one screencast per tab): the pane does not
//! stop a screencast that a remote view still reads ([`RemoteViews::watches`]), and a remote view does not stop one
//! that the pane shows.
use super::inputs::{VIEW_MAX_CLIPBOARD_TEXT, ViewInput, decode_view_input};
use super::pane::pane_input_value;
use super::text::{AppError, AppResult};
use super::{BrowserApp, lock};
use crate::host::PaneFrame;
use crate::screencast::Frame;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

/// The largest frame box of a remote view (the host's default screencast size).
const DEFAULT_BOX: (u32, u32) = (1_280, 800);
const MAX_BOX: (u32, u32) = (2_560, 1_600);

/// What a remote view gets.
#[derive(Clone)]
pub enum RemoteViewEvent {
    Frame(Arc<Frame>),
    /// A page dialog (`{ id, type, message }`), or `None` when it closed.
    Dialog(Option<Value>),
    /// The view ended (the tab closed or crashed, the browser stopped).
    Ended(String),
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
        let s = lock(&self.state);
        for watch in s.views.values().filter(|w| w.host_tab_id == f.tab_id) {
            let _ = watch.tx.send(RemoteViewEvent::Frame(f.frame.clone()));
        }
    }

    /// The host tab of a view and its app tab.
    fn target(&self, view_id: u64) -> Option<(String, String)> {
        lock(&self.state).views.get(&view_id).map(|w| (w.tab_id.clone(), w.host_tab_id.clone()))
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
    pub async fn start_remote_view(&self, tab_id: &str, frame_box: Option<(u32, u32)>) -> AppResult<RemoteView> {
        if lock(&self.state).tab(tab_id).is_none() {
            return Err(AppError::text("error.backend.browserTabNotFound", &[]));
        }
        self.wake(tab_id).await;
        let queue = lock(&self.state).tab(tab_id).map(|t| t.queue.clone());
        if let Some(queue) = queue {
            drop(queue.lock().await);
        }
        let host_id = lock(&self.state).tab(tab_id).and_then(|t| t.host_id.clone());
        let Some(host_id) = host_id else { return Err(AppError::new("This tab is not shown by the Rust browser.")) };
        let (tx, events) = mpsc::unbounded_channel();
        let id = {
            let mut s = lock(&self.remote.state);
            s.next += 1;
            let id = s.next;
            s.views.insert(id, Watch { tab_id: tab_id.to_string(), host_tab_id: host_id.clone(), tx });
            id
        };
        let (width, height) = frame_box.unwrap_or(DEFAULT_BOX);
        let params = json!({
            "tabId": host_id,
            "quality": 70,
            "maxWidth": width.clamp(100, MAX_BOX.0),
            "maxHeight": height.clamp(100, MAX_BOX.1),
        });
        match self.host_call("screencastStart", params).await {
            Ok(_) => {}
            Err(error) if already_running(&error) => {}
            Err(error) => {
                lock(&self.remote.state).views.remove(&id);
                return Err(error);
            }
        }
        Ok(RemoteView { id, events })
    }

    /// The view ended (its socket closed or the host revoked it): the screencast stops when nobody reads it.
    pub async fn stop_remote_view(&self, view_id: u64) {
        let Some(watch) = lock(&self.remote.state).views.remove(&view_id) else { return };
        if self.remote.watches(&watch.host_tab_id) || self.pane.running_host_tab().as_deref() == Some(watch.host_tab_id.as_str()) {
            return;
        }
        let _ = self.host_call("screencastStop", json!({"tabId": watch.host_tab_id})).await;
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
            self.note_use(&tab_id);
        }
        self.host_call("paneInput", json!({"tabId": host_tab_id, "input": value})).await.map(|_| ())
    }

    /// `copyViewSelection`: the selected text of the page, `None` when it is longer than `max`.
    pub async fn remote_view_copy(&self, view_id: u64, max: usize) -> AppResult<Option<String>> {
        let Some((_, host_tab_id)) = self.remote.target(view_id) else { return Ok(Some(String::new())) };
        let max = max.min(VIEW_MAX_CLIPBOARD_TEXT);
        let value = self.host_call("selectionText", json!({"tabId": host_tab_id, "max": max})).await?;
        Ok(value["text"].as_str().map(str::to_string))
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
