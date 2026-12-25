//! The agents' browser of a joined server: the `remote` side of `src/main/ipc/browser-handlers.ts` (the requests of the
//! browser panel go to the open server) and `src/main/browser-view-client.ts` (the live view of one of its tabs).
//!
//! The view is a WebSocket of the host: over HTTP with the session token as its subprotocol, over `webrtc-v2` through
//! the viewer proxy of the remote desktop. The app shows one view at a time.
mod files;

use crate::decode::{decoder, nullable_string, record, required_boolean, required_string};
use crate::error::{Failure, Outcome};
use crate::events::open_socket;
use crate::manager::{RemoteServerManager, RequestInit, lock};
use crate::sign_in::{SIGN_IN, SIGN_IN_STORAGE, SignIn, is_signed_in_page};
use crate::texts::text;
use codebot_team::js::{is_safe_integer, utf16_len};
use codebot_team_webrtc::codec::browser_view_stream_session_id;
pub use files::DroppedFiles;
use futures_util::future::BoxFuture;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Map, Value, json};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, frame::coding::CloseCode};

/// `TEAM_BROWSER_VIEW_CAPABILITY`.
pub const VIEW: &str = "browser-view";
/// `TEAM_BROWSER_VIEW_CLIPBOARD_CAPABILITY`.
pub const VIEW_CLIPBOARD: &str = "browser-view-clipboard";
const VIEW_FRAME_POINT: &str = "browser-view-frame-point";
const VIEW_FRAME_SIZE: &str = "browser-view-frame-size";
const VIEW_PAGE_COPY: &str = "browser-view-page-copy-v1";
const VIEW_DIALOG: &str = "browser-view-dialog-v1";
/// `BROWSER_VIEW_FILES_CAPABILITY`: the host gives files of this computer to its pages.
const VIEW_FILES: &str = "browser-view-files-v1";
const NAVIGATION: &str = "browser-navigation";
const USER_CONTROL: &str = "browser-user-control";
const TEACH: &str = "browser-teach-v1";
const PAGE_STATE: &str = "browser-page-state";
const PERMISSIONS: &str = "browser-permissions";
const HTTP_SIGN_IN: &str = "browser-http-sign-in";

const TABS_ROUTE: &str = "/v1/browser/tabs";
const VIEW_SESSIONS_ROUTE: &str = "/v1/browser/view/sessions";

/// `BROWSER_VIEW_PAGE_COPY_AFTER_INPUT_MS`: a page may write the clipboard only so long after an input of the person.
const PAGE_COPY_AFTER_INPUT: Duration = Duration::from_secs(5);
/// How long the stream may take to open.
const CONNECT_LIMIT: Duration = Duration::from_secs(30);
/// How long the end of a stream may take.
const CLOSE_LIMIT: Duration = Duration::from_secs(2);
const MAX_FRAME_BYTES: usize = 2 * 1024 * 1024;
const FRAME_HEADER_BYTES: usize = 12;
const MAX_CLIPBOARD_TEXT: usize = 100_000;
const MAX_DIALOG_TEXT: usize = 2_000;
const MAX_LIST: usize = 1_000;
const MAX_TEACH_STEPS: usize = 200;
const MAX_TEACH_TEXT: usize = 120;
const MAX_ORIGIN: usize = 2_048;
const MAX_PREVIEW: usize = 2_000_000;

type Res<T = Value> = Result<T, String>;

/// A request that only changes something on the host: the channel, the route, and the capability that the route needs
/// with the text for a host without it.
type Change = (&'static str, &'static str, Option<(&'static str, &'static str)>);

const CHANGES: &[Change] = &[
    ("browser:activate", "/v1/browser/activate", None),
    ("browser:reload", "/v1/browser/reload", None),
    ("browser:close", "/v1/browser/close", None),
    ("browser:stop", "/v1/browser/stop", Some((PAGE_STATE, "error.backend.browserStopUnsupported"))),
    ("browser:take-control", "/v1/browser/user-control/take", Some((USER_CONTROL, "error.backend.browserUserControlUnsupported"))),
    ("browser:release-control", "/v1/browser/user-control/release", Some((USER_CONTROL, "error.backend.browserUserControlUnsupported"))),
    ("browser:teach-start", "/v1/browser/teach/start", Some((TEACH, "error.backend.browserTeachUnsupported"))),
    ("browser:answer-permission", "/v1/browser/permissions/answer", Some((PERMISSIONS, "error.backend.browserPermissionsUnsupported"))),
    ("browser:http-sign-in-answer", "/v1/browser/http-sign-in/answer", Some((HTTP_SIGN_IN, "error.backend.browserHttpSignInUnsupported"))),
];

/// One picture of a view.
#[derive(Debug, PartialEq, Eq)]
pub struct ViewFrame<'a> {
    pub sequence: u32,
    pub width: u16,
    pub height: u16,
    pub image: &'a [u8],
}

/// The app windows that show a view (`owner` names the window).
pub trait ViewWindows: Send + Sync {
    /// An event of the view that is not a frame (`BrowserLiveViewEvent`).
    fn event(&self, owner: &str, event: Value);
    fn frame(&self, owner: &str, tab_id: &str, frame: ViewFrame<'_>);
    /// The page on the host copied this text.
    fn write_clipboard(&self, text: String);
    /// The size of the window in the pixels of its display.
    fn frame_size(&self, owner: &str) -> Option<(u32, u32)>;
    /// The tabs of the open server changed (`BrowserDisplayState`).
    fn display_state(&self, state: Value);
    /// The person chooses files of this computer in a window over `owner`; `None` when they choose none.
    fn pick_files(&self, owner: &str, multiple: bool) -> BoxFuture<'static, Option<Vec<String>>>;
}

struct View {
    server_id: String,
    session_id: String,
    tab_id: String,
    owner: String,
    names_frames: bool,
    clipboard: bool,
    files: bool,
    last_action: Mutex<Option<Instant>>,
    /// The action of the last file window of the page: each action opens one at most.
    chooser_action: Mutex<Option<Instant>>,
    input: mpsc::UnboundedSender<String>,
}

/// The browser of the open joined server.
pub struct JoinedBrowser {
    servers: RemoteServerManager,
    windows: Arc<dyn ViewWindows>,
    view: Mutex<Option<Arc<View>>>,
    /// The start and the stop of a view run one after the other.
    changes: tokio::sync::Mutex<()>,
    /// The newest start: its number and its window. A start that waits for the connection gives up for a newer one.
    wanted: Mutex<(u64, Option<String>)>,
}

impl JoinedBrowser {
    pub fn new(servers: RemoteServerManager, windows: Arc<dyn ViewWindows>) -> Arc<Self> {
        let (manager, shown) = (Arc::downgrade(&servers.0), Arc::clone(&windows));
        let on_agent_event = move |name: &str, args: &Value| {
            if name != "agent" || args[1]["type"] != "browser-changed" {
                return;
            }
            let open = manager.upgrade().map(|manager| RemoteServerManager(manager).active_server_id());
            if open.as_deref() == args[0].as_str() {
                shown.display_state(json!({ "tabs": args[1]["tabs"], "activeTabId": args[1]["activeTabId"] }));
            }
        };
        servers.hub().subscribe(on_agent_event).keep();
        Arc::new(Self { servers, windows, view: Mutex::new(None), changes: tokio::sync::Mutex::new(()), wanted: Mutex::default() })
    }

    pub fn supports(&self, server_id: &str, capability: &str) -> bool {
        self.servers.supports_capability(server_id, capability)
    }

    /// Connects when the link is down and reads what the server can do: a new link knows nothing about it yet.
    async fn know(&self, server_id: &str) -> Outcome<()> {
        let server = self.servers.find(server_id).ok_or_else(|| Failure::text("error.remote.serverNotFound"))?;
        self.servers.0.ensure_compatibility(&server, false).await.map(|_| ())
    }

    fn require(&self, server_id: &str, capability: &str, unsupported: &str) -> Outcome<()> {
        if self.supports(server_id, capability) { Ok(()) } else { Err(Failure::text(unsupported)) }
    }

    async fn post(&self, server_id: &str, path: &str, decode: fn(&Value) -> Res, body: Value) -> Outcome<Value> {
        self.servers.request(server_id, path, &decoder(decode), RequestInit::post(body)).await
    }

    async fn get(&self, server_id: &str, path: &str, decode: fn(&Value) -> Res) -> Outcome<Value> {
        self.servers.request(server_id, path, &decoder(decode), RequestInit::default()).await
    }

    /// A `browser:*` request for the server. `input` is the checked input of the channel as a JSON object.
    pub async fn call(&self, server_id: &str, channel: &str, input: Value) -> Outcome<Value> {
        self.know(server_id).await?;
        if let Some((_, route, needs)) = CHANGES.iter().find(|(name, ..)| *name == channel) {
            if let Some((capability, unsupported)) = needs {
                self.require(server_id, capability, unsupported)?;
            }
            return self.post(server_id, route, nothing, input).await;
        }
        match channel {
            "browser:open" => self.post(server_id, "/v1/browser/open", tab, input).await,
            "browser:navigate" if input.get("url").is_some() => {
                self.require(server_id, NAVIGATION, "error.backend.browserNavigateUnsupported")?;
                self.post(server_id, "/v1/browser/load", nothing, input).await
            }
            "browser:navigate" => self.post(server_id, "/v1/browser/navigate", nothing, input).await,
            "browser:teach-stop" => {
                self.require(server_id, TEACH, "error.backend.browserTeachUnsupported")?;
                self.post(server_id, "/v1/browser/teach/stop", teach_steps, input).await
            }
            "browser:list-tabs" => {
                let listed = self.get(server_id, TABS_ROUTE, tabs).await?;
                self.with_tab_state(server_id, listed).await
            }
            "browser:get-display-state" => self.display_state(server_id).await,
            "browser:get-control-state" => self.get(server_id, "/v1/browser/control", control_state).await,
            "browser:capture-preview" => self.post(server_id, "/v1/browser/preview", preview, input).await,
            _ => Err(Failure::plain(format!("The browser of a server has no request {channel}."))),
        }
    }

    /// `finishLocalSignIn`: what a sign-in on this computer brought goes to the tab, which loads its page again. Gives how
    /// much the tab took, and whether it is signed in: with `check`, whether it left the sign-in page of the site.
    pub async fn import_sign_in(&self, server_id: &str, tab_id: &str, sign_in: &SignIn, check: bool) -> Outcome<(u64, bool)> {
        self.know(server_id).await?;
        self.require(server_id, SIGN_IN, "error.backend.browserSignInUnsupported")?;
        let mut body = json!({ "tabId": tab_id, "cookies": sign_in.cookies });
        let mut route = "/v1/browser/sign-in";
        if self.supports(server_id, SIGN_IN_STORAGE) {
            body["storage"] = sign_in.storage.clone().unwrap_or_default();
            route = "/v1/browser/sign-in/storage";
        }
        let taken = self.post(server_id, route, sign_in_result, body).await?.as_u64().unwrap_or(0);
        if taken == 0 || !check || self.is_signed_in(server_id, tab_id, &sign_in.host).await? {
            return Ok((taken, taken > 0));
        }
        let page = sign_in.page.as_deref().filter(|page| is_signed_in_page(page, &sign_in.host));
        let (Some(page), true) = (page, self.supports(server_id, NAVIGATION)) else { return Ok((taken, false)) };
        self.post(server_id, "/v1/browser/load", nothing, json!({ "tabId": tab_id, "url": page })).await?;
        Ok((taken, self.is_signed_in(server_id, tab_id, &sign_in.host).await?))
    }

    async fn is_signed_in(&self, server_id: &str, tab_id: &str, host: &str) -> Outcome<bool> {
        let listed = self.get(server_id, TABS_ROUTE, tabs).await?;
        let shown = listed.as_array().into_iter().flatten().find(|tab| tab["id"] == tab_id);
        Ok(shown.and_then(|tab| tab["url"].as_str()).is_some_and(|url| is_signed_in_page(url, host)))
    }

    async fn display_state(&self, server_id: &str) -> Outcome<Value> {
        if !self.supports(server_id, NAVIGATION) {
            let listed = self.get(server_id, TABS_ROUTE, tabs).await?;
            let active = listed.get(0).and_then(|tab| tab.get("id")).cloned().unwrap_or(Value::Null);
            return Ok(json!({ "tabs": self.with_tab_state(server_id, listed).await?, "activeTabId": active }));
        }
        let mut display = self.get(server_id, "/v1/browser/display", display_state).await?;
        let listed = display.get_mut("tabs").map(Value::take).unwrap_or_else(|| json!([]));
        display["tabs"] = self.with_tab_state(server_id, listed).await?;
        Ok(display)
    }

    /// `withTabState(serverId, tabs)`: what the host tells about its tabs on routes of their own.
    async fn with_tab_state(&self, server_id: &str, listed: Value) -> Outcome<Value> {
        let state = |capability: &'static str, path: &'static str, decode: fn(&Value) -> Res| async move {
            if self.supports(server_id, capability) { self.post(server_id, path, decode, json!({})).await } else { Ok(json!({})) }
        };
        let states = futures_util::future::try_join_all([
            state(USER_CONTROL, "/v1/browser/user-control", held_tabs),
            state(PAGE_STATE, "/v1/browser/page-state", page_states),
            state(PERMISSIONS, "/v1/browser/permissions", permission_requests),
            state(HTTP_SIGN_IN, "/v1/browser/http-sign-in", http_sign_ins),
        ])
        .await?;
        let listed = listed.as_array().cloned().unwrap_or_default();
        Ok(listed.into_iter().map(|tab| with_fields(tab, &states)).collect())
    }

    /// Shows the tab live in the window `owner`; a view that is open ends first. A failure after the start comes as
    /// the event `stopped`.
    pub async fn start_view(self: &Arc<Self>, server_id: &str, tab_id: &str, owner: &str) -> Outcome<()> {
        let number = {
            let mut wanted = lock(&self.wanted);
            *wanted = (wanted.0 + 1, Some(owner.to_string()));
            wanted.0
        };
        self.know(server_id).await?;
        let _change = self.changes.lock().await;
        if lock(&self.wanted).0 != number {
            return Ok(());
        }
        self.require(server_id, VIEW, "error.backend.browserViewUnsupported")?;
        self.close_view();
        let session = match self.post(server_id, VIEW_SESSIONS_ROUTE, view_session, json!({ "tabId": tab_id })).await {
            Ok(session) => session,
            Err(failure) => {
                if matches!(failure, Failure::Request { status: 404, .. }) {
                    let (this, server_id) = (Arc::clone(self), server_id.to_string());
                    tokio::spawn(async move { this.show_tabs_again(&server_id).await });
                }
                return Err(failure);
            }
        };
        let session_id = session["id"].as_str().unwrap_or_default().to_string();
        let path = format!("{}{}", session["streamPath"].as_str().unwrap_or_default(), self.view_query(server_id, owner));
        let (url, protocols) = match self.stream_address(server_id, &path).await {
            Ok(address) => address,
            Err(failure) => {
                self.end_session(server_id, &session_id);
                return Err(failure);
            }
        };
        let (input, messages) = mpsc::unbounded_channel();
        let view = Arc::new(View {
            server_id: server_id.to_string(),
            session_id,
            tab_id: tab_id.to_string(),
            owner: owner.to_string(),
            names_frames: self.supports(server_id, VIEW_FRAME_POINT),
            clipboard: self.supports(server_id, VIEW_CLIPBOARD),
            files: self.supports(server_id, VIEW_FILES),
            last_action: Mutex::new(None),
            chooser_action: Mutex::new(None),
            input,
        });
        *lock(&self.view) = Some(Arc::clone(&view));
        let this = Arc::clone(self);
        tokio::spawn(async move { this.run_view(Arc::downgrade(&view), url, protocols, messages).await });
        Ok(())
    }

    /// The windows show a tab that the server does not have: its list of now goes to them.
    async fn show_tabs_again(&self, server_id: &str) {
        let Ok(mut display) = self.display_state(server_id).await else { return };
        display["type"] = "browser-changed".into();
        self.servers.0.forward_agent_event(server_id, display, false).await;
    }

    /// Ends the view of the window `owner`, or of any window without one. No event: a window asked for it.
    pub async fn stop_view(&self, owner: Option<&str>) {
        {
            let mut wanted = lock(&self.wanted);
            if owner.is_none_or(|owner| wanted.1.as_deref() == Some(owner)) {
                *wanted = (wanted.0 + 1, None);
            }
        }
        let _change = self.changes.lock().await;
        let asked = lock(&self.view).as_ref().is_some_and(|view| owner.is_none_or(|owner| view.owner == owner));
        if asked {
            self.close_view();
        }
    }

    /// Whether a view of a joined server is open.
    pub fn active(&self) -> bool {
        lock(&self.view).is_some()
    }

    /// An input of the person (a checked `BrowserViewInput`) for the open view.
    pub fn send_input(&self, input: &Value) {
        let Some(view) = lock(&self.view).clone() else { return };
        let Some(wire) = input_for_host(input, view.names_frames, view.clipboard) else { return };
        if is_user_action(input) {
            *lock(&view.last_action) = Some(Instant::now());
        }
        let _ = view.input.send(wire.to_string());
    }

    /// The last strong reference to a view is in `self.view`: without it the stream ends.
    fn close_view(&self) {
        let view = lock(&self.view).take();
        if let Some(view) = view {
            self.end_session(&view.server_id, &view.session_id);
        }
    }

    /// `closeBrowserViewSession(serverId, sessionId)`, without a wait for the host.
    fn end_session(&self, server_id: &str, session_id: &str) {
        let (servers, server_id) = (self.servers.clone(), server_id.to_string());
        let path = format!("{VIEW_SESSIONS_ROUTE}/{session_id}");
        tokio::spawn(async move {
            let _ = servers.request(&server_id, &path, &decoder(nothing), RequestInit::method("DELETE")).await;
        });
    }

    fn view_query(&self, server_id: &str, owner: &str) -> String {
        let mut query = Vec::new();
        let wanted = [(VIEW_FRAME_POINT, "frameAck"), (VIEW_PAGE_COPY, "pageCopy"), (VIEW_DIALOG, "dialog"), (VIEW_FILES, "files")];
        for (capability, name) in wanted {
            if self.supports(server_id, capability) {
                query.push(format!("{name}=1"));
            }
        }
        if let Some((width, height)) = self.windows.frame_size(owner).filter(|_| self.supports(server_id, VIEW_FRAME_SIZE)) {
            query.push(format!("frame={}x{}", width.clamp(1, 9_999), height.clamp(1, 9_999)));
        }
        if query.is_empty() { String::new() } else { format!("?{}", query.join("&")) }
    }

    async fn stream_address(&self, server_id: &str, path: &str) -> Outcome<(url::Url, Vec<String>)> {
        let inner = &self.servers.0;
        let server = self.servers.find(server_id).ok_or_else(|| Failure::text("error.remote.serverNotFound"))?;
        let failed = |_| Failure::text("error.backend.browserViewFailed");
        let (mut url, protocols) = if server.is_webrtc() {
            let address = inner.viewer_proxy.viewer_url(server_id, path).await?;
            (url::Url::parse(&address).map_err(failed)?, Vec::new())
        } else {
            let url = url::Url::parse(server.api_url()).and_then(|base| base.join(path)).map_err(failed)?;
            (url, vec![format!("codebot-token.{}", inner.token(&server)?)])
        };
        let scheme = if url.scheme() == "https" { "wss" } else { "ws" };
        let _ = url.set_scheme(scheme);
        Ok((url, protocols))
    }

    async fn run_view(
        self: Arc<Self>,
        view: std::sync::Weak<View>,
        url: url::Url,
        protocols: Vec<String>,
        messages: mpsc::UnboundedReceiver<String>,
    ) {
        let reason = self.stream(&view, &url, &protocols, messages).await;
        let Some(ended) = view.upgrade() else { return };
        {
            let mut open = lock(&self.view);
            if !open.as_ref().is_some_and(|open| Arc::ptr_eq(open, &ended)) {
                return;
            }
            *open = None;
        }
        self.windows.event(&ended.owner, json!({ "type": "stopped", "tabId": ended.tab_id, "reason": reason }));
        self.end_session(&ended.server_id, &ended.session_id);
    }

    /// Runs the stream until one side ends it; the answer is why the view stopped.
    async fn stream(
        self: &Arc<Self>,
        view: &std::sync::Weak<View>,
        url: &url::Url,
        protocols: &[String],
        mut messages: mpsc::UnboundedReceiver<String>,
    ) -> String {
        let failed = || text("error.backend.browserViewFailed");
        let opened = tokio::time::timeout(CONNECT_LIMIT, open_socket(url, protocols)).await;
        let Ok(Ok((mut socket, _))) = opened else { return failed() };
        while messages.try_recv().is_ok() {}
        let reason = loop {
            tokio::select! {
                message = messages.recv() => match message {
                    Some(message) => {
                        if socket.send(Message::Text(message.into())).await.is_err() {
                            return failed();
                        }
                    }
                    None => break String::new(),
                },
                received = socket.next() => {
                    let Some(view) = view.upgrade() else { break String::new() };
                    match received {
                        Some(Ok(Message::Binary(bytes))) => match decode_frame(&bytes) {
                            Some(frame) => self.windows.frame(&view.owner, &view.tab_id, frame),
                            None => break failed(),
                        },
                        Some(Ok(Message::Text(message))) => match decode_host_message(message.as_str()) {
                            Ok(Some(message)) => self.host_message(&view, message),
                            Ok(None) => {}
                            Err(()) => break failed(),
                        },
                        Some(Ok(Message::Close(frame))) => {
                            return match frame {
                                Some(frame) if !frame.reason.is_empty() => frame.reason.to_string(),
                                Some(frame) if frame.code == CloseCode::Normal => text("error.backend.browserViewEnded"),
                                _ => failed(),
                            };
                        }
                        Some(Ok(_)) => {}
                        Some(Err(_)) | None => return failed(),
                    }
                }
            }
        };
        let close = CloseFrame { code: CloseCode::Normal, reason: "The live view was closed".into() };
        let _ = tokio::time::timeout(CLOSE_LIMIT, socket.close(Some(close))).await;
        reason
    }

    fn host_message(self: &Arc<Self>, view: &Arc<View>, message: HostMessage) {
        match message {
            HostMessage::PageCopied(copied) => {
                let recent = lock(&view.last_action).is_some_and(|at| at.elapsed() <= PAGE_COPY_AFTER_INPUT);
                if recent {
                    self.windows.write_clipboard(copied);
                }
            }
            HostMessage::Event(mut event) => {
                event.insert("tabId".into(), json!(view.tab_id));
                self.windows.event(&view.owner, Value::Object(event));
            }
            HostMessage::FileChooser { id, multiple, folder } => self.choose_files(view, id, multiple, folder),
        }
    }
}

/// `isBrowserViewUserAction(input)`.
fn is_user_action(input: &Value) -> bool {
    match input["type"].as_str() {
        Some("key" | "ime") => true,
        Some("pointer") => matches!(input["action"].as_str(), Some("down" | "up")),
        _ => false,
    }
}

/// `browserViewInputForHost(input, namesFrames, clipboard)`: the input as this host takes it, or `None` when it cannot.
/// No host takes a composition, so its final text goes as a paste.
fn input_for_host(input: &Value, names_frames: bool, clipboard: bool) -> Option<Value> {
    match input["type"].as_str()? {
        "ack" => names_frames.then(|| input.clone()),
        "paste" | "copy" | "cut" => clipboard.then(|| input.clone()),
        "ime" => {
            let written = input["text"].as_str().filter(|written| !written.is_empty())?;
            (clipboard && input["commit"] == true).then(|| json!({ "type": "paste", "text": written }))
        }
        "pointer" if !names_frames => {
            let mut released = input.clone();
            released.as_object_mut()?.shift_remove("sequence");
            Some(released)
        }
        _ => Some(input.clone()),
    }
}

/// `decodeBrowserViewFrame(data)`: `OBV1`, the sequence (u32), the width and the height (u16, big endian), the JPEG.
fn decode_frame(data: &[u8]) -> Option<ViewFrame<'_>> {
    if data.len() <= FRAME_HEADER_BYTES || data.len() > FRAME_HEADER_BYTES + MAX_FRAME_BYTES || !data.starts_with(b"OBV1") {
        return None;
    }
    let frame = ViewFrame {
        sequence: u32::from_be_bytes([data[4], data[5], data[6], data[7]]),
        width: u16::from_be_bytes([data[8], data[9]]),
        height: u16::from_be_bytes([data[10], data[11]]),
        image: &data[FRAME_HEADER_BYTES..],
    };
    (frame.sequence > 0 && frame.width > 0 && frame.height > 0).then_some(frame)
}

#[derive(Debug, PartialEq)]
enum HostMessage {
    /// A `BrowserLiveViewEvent` without its tab.
    Event(Map<String, Value>),
    PageCopied(String),
    /// The page opened its file window (`id`), for one file, several or a folder.
    FileChooser { id: String, multiple: bool, folder: bool },
}

/// `decodeBrowserViewHostMessage(value)`: `None` for a message that this app does not know.
fn decode_host_message(message: &str) -> Result<Option<HostMessage>, ()> {
    let value: Value = serde_json::from_str(message).map_err(|_| ())?;
    let kind = value.get("type").and_then(Value::as_str).ok_or(())?;
    let bounded = |value: &Value, field: &str, limit: usize| {
        value.get(field).and_then(Value::as_str).filter(|found| utf16_len(found) <= limit).map(str::to_string).ok_or(())
    };
    let event = |event: Value| Ok(event.as_object().cloned().map(HostMessage::Event));
    match kind {
        "copied" => event(json!({ "type": kind, "text": bounded(&value, "text", MAX_CLIPBOARD_TEXT)? })),
        "copyTooLarge" => event(json!({ "type": kind })),
        "pageCopied" => {
            let copied = bounded(&value, "text", MAX_CLIPBOARD_TEXT)?;
            if copied.is_empty() { Err(()) } else { Ok(Some(HostMessage::PageCopied(copied))) }
        }
        "dialog" => {
            let dialog = value.get("dialog").ok_or(())?;
            if dialog.is_null() {
                return event(json!({ "type": kind, "dialog": null }));
            }
            let id = dialog.get("id").filter(|id| is_identifier(id)).ok_or(())?;
            let shown = dialog.get("type").filter(|shown| matches!(shown.as_str(), Some("alert" | "confirm"))).ok_or(())?;
            let message = bounded(dialog, "message", MAX_DIALOG_TEXT)?;
            event(json!({ "type": kind, "dialog": { "id": id, "type": shown, "message": message } }))
        }
        "fileChooser" => {
            let id = value.get("id").filter(|id| is_identifier(id)).and_then(Value::as_str).ok_or(())?.to_string();
            let chosen = |field: &str| value.get(field).and_then(Value::as_bool).ok_or(());
            Ok(Some(HostMessage::FileChooser { id, multiple: chosen("multiple")?, folder: chosen("folder")? }))
        }
        _ => Ok(None),
    }
}

fn is_identifier(value: &Value) -> bool {
    value.as_str().is_some_and(|id| !id.is_empty() && utf16_len(id) <= 128)
}

fn identifier(value: &Value, field: &str) -> Res {
    value.get(field).filter(|id| is_identifier(id)).cloned().ok_or_else(|| format!("Invalid {field}."))
}

fn nothing(_: &Value) -> Res {
    Ok(Value::Null)
}

/// `decodeBrowserSignInStorageResult(value)` and `decodeBrowserSignInResult(value)`: the cookies and entries together.
fn sign_in_result(value: &Value) -> Res {
    let taken = |field: &str| value.get(field).and_then(Value::as_u64);
    let cookies = taken("cookies").ok_or("Invalid browser sign-in result.")?;
    Ok(json!(cookies + taken("storage").unwrap_or(0)))
}

/// `isBrowserTabValue(value)`.
fn tab(value: &Value) -> Res {
    let tab = record(value, "remote browser tab")?;
    for field in ["id", "title", "url"] {
        required_string(tab, field)?;
    }
    required_boolean(tab, "loading")?;
    nullable_string(tab, "ownerThreadId")?;
    nullable_string(tab, "ownerAgentId")?;
    Ok(value.clone())
}

fn tabs(value: &Value) -> Res {
    value.as_array().ok_or("Invalid remote browser tabs.")?.iter().map(tab).collect()
}

fn display_state(value: &Value) -> Res {
    let state = record(value, "remote browser display state")?;
    let active = nullable_string(state, "activeTabId")?;
    Ok(json!({ "tabs": tabs(state.get("tabs").unwrap_or(&Value::Null))?, "activeTabId": active }))
}

fn control_state(value: &Value) -> Res {
    if value.get("sessions").is_some_and(Value::is_array) { Ok(value.clone()) } else { Err("Invalid remote browser control state.".into()) }
}

fn preview(value: &Value) -> Res {
    let within = |field: &str, limit: f64| {
        value.get(field).and_then(Value::as_f64).is_some_and(|size| is_safe_integer(size) && size > 0.0 && size <= limit)
    };
    let image = value.get("dataUrl").and_then(Value::as_str).filter(|image| image.len() <= MAX_PREVIEW);
    let data = image.and_then(|image| image.strip_prefix("data:image/jpeg;base64,")).unwrap_or_default();
    let body = data.trim_end_matches('=');
    let valid = !body.is_empty()
        && data.len() - body.len() <= 2
        && body.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/'));
    if valid && within("width", 960.0) && within("height", 600.0) { Ok(value.clone()) } else { Err("Invalid remote browser preview.".into()) }
}

fn list<'a>(value: &'a Value, field: &str) -> Res<&'a Vec<Value>> {
    value.get(field).and_then(Value::as_array).filter(|items| items.len() <= MAX_LIST).ok_or_else(|| format!("Invalid {field}."))
}

/// The fields of the tabs that one route tells, by tab: `{ tabId: { field: value } }`.
fn by_tab(items: &[Value], fields: impl Fn(&Value) -> Res) -> Res {
    let mut tabs = Map::new();
    for item in items {
        let id = identifier(item, "tabId")?;
        tabs.insert(id.as_str().unwrap_or_default().to_string(), fields(item)?);
    }
    Ok(Value::Object(tabs))
}

/// `decodeBrowserUserControlSnapshot`.
fn held_tabs(value: &Value) -> Res {
    let mut tabs = Map::new();
    for id in list(value, "tabIds")? {
        let id = id.as_str().filter(|_| is_identifier(id)).ok_or("Invalid browser user control list.")?;
        tabs.insert(id.to_string(), json!({ "userControl": true }));
    }
    Ok(Value::Object(tabs))
}

/// `decodeBrowserPageStateSnapshot`.
fn page_states(value: &Value) -> Res {
    by_tab(list(value, "tabs")?, |state| {
        let state = record(state, "browser page state")?;
        Ok(json!({ "canGoBack": required_boolean(state, "canGoBack")?, "canGoForward": required_boolean(state, "canGoForward")? }))
    })
}

fn origin(value: &Value) -> Res<String> {
    let origin = value.get("origin").and_then(Value::as_str).filter(|origin| utf16_len(origin) <= MAX_ORIGIN);
    origin.map(str::to_string).ok_or_else(|| "Invalid origin.".into())
}

/// `decodeBrowserPermissionsSnapshot`.
fn permission_requests(value: &Value) -> Res {
    by_tab(list(value, "requests")?, |request| {
        if request["permission"] != "geolocation" {
            return Err("Invalid browser permission list.".into());
        }
        let shown = json!({ "id": identifier(request, "id")?, "origin": origin(request)?, "permission": "geolocation" });
        Ok(json!({ "permissionRequest": shown }))
    })
}

/// `decodeBrowserHttpSignInSnapshot`: the origin is the site that gets the password, so it is a whole HTTPS origin.
fn http_sign_ins(value: &Value) -> Res {
    by_tab(list(value, "tabs")?, |prompt| {
        let origin = origin(prompt)?;
        let site = url::Url::parse(&origin).ok().filter(|url| url.scheme() == "https" && url.origin().ascii_serialization() == origin);
        site.ok_or("Invalid browser HTTP sign-in prompt.")?;
        let refused = required_boolean(record(prompt, "browser HTTP sign-in prompt")?, "refused")?;
        let mut shown = json!({ "origin": origin });
        if refused {
            shown["refused"] = json!(true);
        }
        Ok(json!({ "httpSignIn": shown }))
    })
}

fn with_fields(mut tab: Value, states: &[Value]) -> Value {
    let id = tab["id"].as_str().unwrap_or_default().to_string();
    if let Some(tab) = tab.as_object_mut() {
        for fields in states.iter().filter_map(|state| state.get(&id)?.as_object()) {
            tab.extend(fields.clone());
        }
    }
    tab
}

/// `decodeBrowserTeachSteps`.
fn teach_steps(value: &Value) -> Res {
    let invalid = || "Invalid browser teach steps.".to_string();
    let steps = value.get("steps").and_then(Value::as_array).filter(|steps| steps.len() <= MAX_TEACH_STEPS).ok_or_else(invalid)?;
    steps
        .iter()
        .map(|step| {
            let kind = step.get("kind").filter(|kind| matches!(kind.as_str(), Some("page" | "click"))).ok_or_else(invalid)?;
            let mut out = Map::from_iter([("kind".to_string(), kind.clone())]);
            for (field, required) in [("host", true), ("path", true), ("title", false), ("role", false), ("name", false)] {
                match step.get(field) {
                    None if !required => {}
                    Some(Value::String(shown)) if utf16_len(shown) <= MAX_TEACH_TEXT => {
                        out.insert(field.into(), json!(shown));
                    }
                    _ => return Err(invalid()),
                }
            }
            Ok(Value::Object(out))
        })
        .collect()
}

/// `decodeBrowserViewSessionResponse`.
fn view_session(value: &Value) -> Res {
    let id = identifier(value, "id")?;
    let path = value.get("streamPath").and_then(Value::as_str).filter(|path| path.len() <= MAX_ORIGIN);
    let path = path.filter(|path| browser_view_stream_session_id(path) == id.as_str().map(str::to_string));
    Ok(json!({ "id": id, "streamPath": path.ok_or("Invalid browser view response.")? }))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Cipher;
    impl crate::store::TokenCipher for Cipher {
        fn encrypt(&self, value: &str) -> Outcome<Vec<u8>> {
            Ok(value.as_bytes().to_vec())
        }
        fn decrypt(&self, value: &[u8]) -> Outcome<String> {
            Ok(String::from_utf8_lossy(value).into_owned())
        }
    }

    #[derive(Default)]
    struct Shown(Mutex<Vec<Value>>);
    impl ViewWindows for Shown {
        fn event(&self, _: &str, _: Value) {}
        fn frame(&self, _: &str, _: &str, _: ViewFrame<'_>) {}
        fn write_clipboard(&self, _: String) {}
        fn frame_size(&self, _: &str) -> Option<(u32, u32)> {
            None
        }
        fn display_state(&self, state: Value) {
            lock(&self.0).push(state);
        }
        fn pick_files(&self, _: &str, _: bool) -> BoxFuture<'static, Option<Vec<String>>> {
            Box::pin(async { None })
        }
    }

    #[tokio::test]
    async fn only_the_open_server_shows_its_tabs() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("servers.json");
        let server = |id: &str| {
            json!({ "id": id, "name": id, "apiUrl": format!("webrtc://{id}"), "fingerprint": "", "username": "max@example.com",
                "encryptedToken": "", "remoteDesktopAvailable": false, "logoVersion": null, "role": "member", "transport": "webrtc-v2" })
        };
        let saved = json!({ "version": 1, "activeServerId": "host-1", "servers": [server("host-1"), server("host-2")] });
        std::fs::write(&path, saved.to_string()).unwrap();
        let config = crate::manager::ManagerConfig::new(path, Arc::new(Cipher), codebot_app_services::AppServices::default());
        let manager = RemoteServerManager::new(config);
        manager.initialize().await.unwrap();
        let shown = Arc::new(Shown::default());
        let _browser = JoinedBrowser::new(manager.clone(), Arc::clone(&shown) as Arc<dyn ViewWindows>);
        let changed = json!({ "type": "browser-changed", "tabs": [{ "id": "t1" }], "activeTabId": "t1" });
        manager.hub().publish("agent", &json!(["host-2", changed]));
        manager.hub().publish("agent", &json!(["host-1", { "type": "bots-changed" }]));
        manager.hub().publish("agent", &json!(["host-1", changed]));
        assert_eq!(*lock(&shown.0), [json!({ "tabs": [{ "id": "t1" }], "activeTabId": "t1" })]);
    }

    #[test]
    fn a_frame_has_its_header_and_its_picture() {
        let mut bytes = b"OBV1".to_vec();
        bytes.extend([0, 0, 1, 2, 5, 0, 3, 32]);
        assert_eq!(decode_frame(&bytes), None, "no picture");
        bytes.extend([9, 8]);
        assert_eq!(decode_frame(&bytes), Some(ViewFrame { sequence: 258, width: 1280, height: 800, image: &[9, 8] }));
        assert_eq!(decode_frame(&[b"OBV2".as_slice(), &bytes[4..]].concat()), None);
        assert_eq!(decode_frame(&vec![0; FRAME_HEADER_BYTES + MAX_FRAME_BYTES + 1]), None);
    }

    #[test]
    fn host_messages_are_checked_and_unknown_ones_are_left_out() {
        let decoded = |value: Value| decode_host_message(&value.to_string());
        let event = |value: Value| Ok(Some(HostMessage::Event(value.as_object().unwrap().clone())));
        assert_eq!(decoded(json!({ "type": "copied", "text": "a", "extra": 1 })), event(json!({ "type": "copied", "text": "a" })));
        assert_eq!(decoded(json!({ "type": "pageCopied", "text": "b" })), Ok(Some(HostMessage::PageCopied("b".into()))));
        assert_eq!(decoded(json!({ "type": "dialog", "dialog": null })), event(json!({ "type": "dialog", "dialog": null })));
        let dialog = json!({ "type": "dialog", "dialog": { "id": "d1", "type": "confirm", "message": "Leave?" } });
        assert_eq!(decoded(dialog.clone()), event(dialog));
        assert_eq!(decoded(json!({ "type": "cursor", "cursor": "text" })), Ok(None));
        let chooser = json!({ "type": "fileChooser", "id": "c1", "multiple": true, "folder": false });
        assert_eq!(decoded(chooser), Ok(Some(HostMessage::FileChooser { id: "c1".into(), multiple: true, folder: false })));
        assert_eq!(decoded(json!({ "type": "fileChooser", "id": "", "multiple": true, "folder": false })), Err(()));
        assert_eq!(decoded(json!({ "type": "fileChooser", "id": "c1" })), Err(()));
        assert_eq!(decoded(json!({ "type": "dialog", "dialog": { "id": "", "type": "alert", "message": "" } })), Err(()));
        assert_eq!(decoded(json!({ "type": "copied", "text": "x".repeat(MAX_CLIPBOARD_TEXT + 1) })), Err(()));
        assert_eq!(decode_host_message("{"), Err(()));
    }

    #[test]
    fn an_input_goes_as_the_host_takes_it() {
        let pointer = json!({ "type": "pointer", "action": "down", "x": 0.5, "y": 0.5, "sequence": 7 });
        assert_eq!(input_for_host(&pointer, true, true), Some(pointer.clone()));
        assert_eq!(input_for_host(&pointer, false, true), Some(json!({ "type": "pointer", "action": "down", "x": 0.5, "y": 0.5 })));
        assert_eq!(input_for_host(&json!({ "type": "ack", "sequence": 7 }), false, true), None);
        assert_eq!(input_for_host(&json!({ "type": "copy" }), true, false), None);
        let composed = |commit: bool| json!({ "type": "ime", "text": "é", "commit": commit });
        assert_eq!(input_for_host(&composed(true), true, true), Some(json!({ "type": "paste", "text": "é" })));
        assert_eq!(input_for_host(&composed(false), true, true), None);
        assert_eq!(input_for_host(&composed(true), true, false), None);
    }

    #[test]
    fn answers_of_a_host_are_checked() {
        let shown = json!({ "id": "t1", "title": "T", "url": "https://example.test/", "loading": false, "ownerThreadId": null, "ownerAgentId": "a1" });
        assert_eq!(tabs(&json!([shown])), Ok(json!([shown])));
        assert!(tabs(&json!([{ "id": "t1" }])).is_err());
        assert!(display_state(&json!({ "tabs": [], "activeTabId": 1 })).is_err());
        assert!(preview(&json!({ "dataUrl": "data:image/jpeg;base64,AAA=", "width": 960, "height": 600 })).is_ok());
        assert!(preview(&json!({ "dataUrl": "data:text/html;base64,AAA=", "width": 960, "height": 600 })).is_err());
        assert!(preview(&json!({ "dataUrl": "data:image/jpeg;base64,AAA=", "width": 961, "height": 600 })).is_err());
        assert!(http_sign_ins(&json!({ "tabs": [{ "tabId": "t1", "origin": "https://a.test/path", "refused": false }] })).is_err());
        let session = |path: &str| view_session(&json!({ "id": "v1", "tabId": "t1", "streamPath": path }));
        assert!(session("/v1/browser/view/sessions/v1/stream").is_ok());
        assert!(session("/v1/browser/view/sessions/v2/stream").is_err());
        assert!(session("https://other.test/v1/browser/view/sessions/v1/stream").is_err());
        let steps = json!({ "steps": [{ "kind": "click", "host": "a.test", "path": "/", "name": "Save", "extra": 1 }] });
        assert_eq!(teach_steps(&steps), Ok(json!([{ "kind": "click", "host": "a.test", "path": "/", "name": "Save" }])));
        assert!(teach_steps(&json!({ "steps": [{ "kind": "type", "host": "a.test", "path": "/" }] })).is_err());
    }

    #[test]
    fn the_state_of_the_tabs_comes_from_its_routes() {
        let states = [
            held_tabs(&json!({ "tabIds": ["t1"] })).unwrap(),
            page_states(&json!({ "tabs": [{ "tabId": "t1", "canGoBack": true, "canGoForward": false }] })).unwrap(),
            permission_requests(&json!({ "requests": [{ "tabId": "t2", "id": "r1", "origin": "https://a.test", "permission": "geolocation" }] })).unwrap(),
            http_sign_ins(&json!({ "tabs": [{ "tabId": "t2", "origin": "https://a.test", "refused": true }] })).unwrap(),
        ];
        assert_eq!(
            with_fields(json!({ "id": "t1" }), &states),
            json!({ "id": "t1", "userControl": true, "canGoBack": true, "canGoForward": false })
        );
        assert_eq!(
            with_fields(json!({ "id": "t2" }), &states),
            json!({
                "id": "t2",
                "permissionRequest": { "id": "r1", "origin": "https://a.test", "permission": "geolocation" },
                "httpSignIn": { "origin": "https://a.test", "refused": true },
            })
        );
        assert_eq!(with_fields(json!({ "id": "t3" }), &states), json!({ "id": "t3" }));
    }
}
