//! The live browser view of Team API peers: the port of `src/main/browser-view-gateway.ts` (`BrowserViewGateway`).
//!
//! `POST /v1/browser/view/sessions` makes a session for a member and a tab (at most [`MAX_SESSIONS`]); the peer opens
//! its stream socket (`/v1/browser/view/sessions/<id>/stream`) on the loopback server, directly with its token
//! (`codebot-token.<token>` protocol) or through the WebRTC gateway (`X-CodeBot-WebRTC-Session`, the team session of
//! the peer). The socket gets the tab's frames (`OBV1` binary frames of `browser-view-v1.ts`) and the JSON messages
//! (`copied`, `copyTooLarge`, `dialog`); it sends `BrowserViewInput` JSON.
//!
//! Frame flow as in TS: with `frameAck=1` at most [`MAX_FRAMES_IN_FLIGHT`] frames wait for their `ack`, the newest
//! frame waits (at most [`HELD_FRAME_DEADLINE`]); a socket with more than [`MAX_BUFFERED_FRAME_BYTES`] queued skips
//! frames. Pointer moves are merged while other input waits. A peer may ask (stream URL) for the cursor (`cursor=1`),
//! the context menu of a right click (`menu=1`), the text the person copies in the page (`pageCopy=1`, within
//! [`PAGE_COPY_AFTER_INPUT`] of the person's input), a page size (`viewport=<w>x<h>`) and a frame size
//! (`frame=<w>x<h>`). The socket takes messages up to [`MAX_INPUT_MESSAGE_BYTES`] (a paste of 100 000 characters),
//! more than the 256 KB of the event socket.
//!
//! With `files=1` the peer sends files of its computer: it posts each one to `/v1/browser/view/files` (`session`, `name`)
//! and gets a word for it. The words go over the socket, `{ type: "files", id, files }` for the file window that the page
//! opened (`fileChooser`; no words: the person chose none) or `{ type: "drop", x, y, sequence?, files }`.
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
use std::time::Duration;

use codebot_team::server::{EventSocket, HttpResponse, SocketMessage, SocketSender};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::api_routes::browser::{TeamBrowser, ViewEvent, ViewOptions};
use crate::api_routes::ServiceFailure;
use crate::api_server::LoopbackTeamApi;
use crate::ports::{BoxFuture, BrowserControl, ControlHolder, HostResult};
use crate::texts::text;

/// `MAX_SESSIONS`.
pub const MAX_SESSIONS: usize = 4;
/// A session whose peer never opened the stream (the link broke in between) gives its place back after this time.
const UNUSED_SESSION: Duration = Duration::from_secs(60);
const MAX_BUFFERED_FRAME_BYTES: usize = 4 * 1024 * 1024;
const MAX_FRAMES_IN_FLIGHT: usize = 4;
const HELD_FRAME_DEADLINE: Duration = Duration::from_millis(1_000);
const MAX_UNACKNOWLEDGED_FRAMES: usize = 120;
const MAX_ACK_MESSAGE_BYTES: usize = 128;
const MAX_DIALOG_ANSWER_BYTES: usize = 256;
/// `MAX_DROPPED_FILES` of the browser panel.
const MAX_FILES: usize = 1_000;
const MAX_FILE_WORD: usize = 64;
/// `BROWSER_VIEW_MAX_CLIPBOARD_TEXT`.
const MAX_CLIPBOARD_TEXT: usize = 100_000;
/// `MAX_INPUT_MESSAGE_BYTES`.
const MAX_INPUT_MESSAGE_BYTES: usize = 6 * MAX_CLIPBOARD_TEXT + 4 * 1024;
/// `REMOTE_DESKTOP_MAX_SIGNAL_BYTES`: a larger frame does not fit in one WebRTC message.
const MAX_SIGNAL_BYTES: usize = 1024 * 1024;
/// `FRAME_MAGIC` and the header size of `encodeBrowserViewFrame`.
const FRAME_MAGIC: [u8; 4] = [0x4f, 0x42, 0x56, 0x31];
const FRAME_HEADER_BYTES: usize = 12;
const STREAM_PREFIX: &str = "/v1/browser/view/sessions/";
/// `BROWSER_VIEW_PAGE_COPY_AFTER_INPUT_MS`.
const PAGE_COPY_AFTER_INPUT: Duration = Duration::from_millis(5_000);
/// `BROWSER_VIEW_CURSORS`.
const CURSORS: [&str; 22] = [
    "default", "pointer", "text", "vertical-text", "crosshair", "cell", "wait", "progress", "help", "move", "grab",
    "grabbing", "not-allowed", "zoom-in", "zoom-out", "ew-resize", "ns-resize", "nesw-resize", "nwse-resize", "col-resize",
    "row-resize", "none",
];

/// `browserViewClientViewport`: `<w>x<h>` within `BROWSER_VIEW_VIEWPORT_LIMITS`.
fn viewport_query(value: &str) -> Option<(u32, u32)> {
    let (width, height) = value.split_once('x')?;
    let digits = |text: &str| (3..=4).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_digit());
    if !digits(width) || !digits(height) {
        return None;
    }
    let (width, height): (u32, u32) = (width.parse().ok()?, height.parse().ok()?);
    ((320..=2_560).contains(&width) && (240..=2_560).contains(&height)).then_some((width, height))
}

/// `browserViewClientFrameSize`: `<w>x<h>`, each 1 to 9999.
fn frame_query(value: &str) -> Option<(u32, u32)> {
    let (width, height) = value.split_once('x')?;
    let number = |text: &str| -> Option<u32> {
        (!text.is_empty() && text.len() <= 4 && text.bytes().all(|b| b.is_ascii_digit()) && !text.starts_with('0'))
            .then(|| text.parse().ok())
            .flatten()
    };
    Some((number(width)?, number(height)?))
}

/// `browserViewStreamPath(sessionId)`.
pub fn stream_path(session_id: &str) -> String {
    format!("{STREAM_PREFIX}{session_id}/stream")
}

/// `browserViewStreamSessionId(path)`: `^/v1/browser/view/sessions/([A-Za-z0-9_-]{1,64})/stream$`.
pub fn stream_session_id(path: &str) -> Option<&str> {
    let id = path.strip_prefix(STREAM_PREFIX)?.strip_suffix("/stream")?;
    let valid = !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    valid.then_some(id)
}

/// `encodeBrowserViewFrame`.
fn encode_frame(sequence: u32, width: u32, height: u32, image: &[u8]) -> Option<Vec<u8>> {
    let width = u16::try_from(width).ok().filter(|w| *w > 0)?;
    let height = u16::try_from(height).ok().filter(|h| *h > 0)?;
    let mut bytes = Vec::with_capacity(FRAME_HEADER_BYTES + image.len());
    bytes.extend_from_slice(&FRAME_MAGIC);
    bytes.extend_from_slice(&sequence.to_be_bytes());
    bytes.extend_from_slice(&width.to_be_bytes());
    bytes.extend_from_slice(&height.to_be_bytes());
    bytes.extend_from_slice(image);
    Some(bytes)
}

/// The first 120 UTF-16 units of a close reason (`reason.slice(0, 120)`), within the 123 bytes of a close frame.
fn close_reason(reason: &str) -> String {
    let mut out = String::new();
    for ch in reason.chars() {
        if out.len() + ch.len_utf8() > 120 {
            break;
        }
        out.push(ch);
    }
    out
}

enum Control {
    /// The session ended (closed, revoked, the host stopped): the socket closes with this reason.
    Close(String),
}

struct Session {
    tab_id: String,
    member_id: String,
    team_session_id: String,
    created: Instant,
    /// The connection that serves the session now: its number and its control channel.
    live: Option<(u64, mpsc::UnboundedSender<Control>)>,
    /// The view of that connection.
    view_id: Option<u64>,
}

impl Session {
    fn serves(&self, connection: u64) -> bool {
        self.live.as_ref().is_some_and(|(live, _)| *live == connection)
    }
}

fn drop_unused(sessions: &mut HashMap<String, Session>, now: Instant) {
    sessions.retain(|_, session| session.live.is_some() || now.duration_since(session.created) < UNUSED_SESSION);
}

/// What the peer asked for in the stream URL.
#[derive(Clone, Copy, Default)]
struct Wants {
    acks: bool,
    dialog: bool,
    menu: bool,
    view: ViewOptions,
}

/// `BrowserViewGateway`.
pub struct BrowserViewGateway {
    port: Arc<dyn TeamBrowser>,
    sessions: Mutex<HashMap<String, Session>>,
    stopping: AtomicBool,
    connections: AtomicU64,
}

impl BrowserViewGateway {
    pub fn new(port: Arc<dyn TeamBrowser>) -> Arc<Self> {
        Arc::new(Self { port, sessions: Mutex::default(), stopping: AtomicBool::new(false), connections: AtomicU64::new(0) })
    }

    pub fn port(&self) -> &Arc<dyn TeamBrowser> {
        &self.port
    }

    fn sessions(&self) -> std::sync::MutexGuard<'_, HashMap<String, Session>> {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `createSession({ memberId, teamSessionId, tabId })`: `{ id, tabId, streamPath }`.
    pub fn create_session(&self, member_id: &str, team_session_id: &str, tab_id: &str) -> Result<Value, ServiceFailure> {
        let mut sessions = self.sessions();
        drop_unused(&mut sessions, Instant::now());
        if sessions.len() >= MAX_SESSIONS {
            return Err(ServiceFailure::Failed(text("error.backend.browserViewLimit")));
        }
        self.stopping.store(false, Ordering::SeqCst);
        let id = uuid::Uuid::new_v4().simple().to_string();
        sessions.insert(
            id.clone(),
            Session {
                tab_id: tab_id.to_string(),
                member_id: member_id.to_string(),
                team_session_id: team_session_id.to_string(),
                created: Instant::now(),
                live: None,
                view_id: None,
            },
        );
        Ok(json!({ "id": id, "tabId": tab_id, "streamPath": stream_path(&id) }))
    }

    fn close(&self, session: Session, reason: &str) {
        if let Some((_, control)) = session.live {
            let _ = control.send(Control::Close(reason.to_string()));
        }
    }

    /// `closeMemberSession(id, memberId)`: false when the member has no such session.
    pub fn close_member_session(&self, id: &str, member_id: &str) -> bool {
        let removed = {
            let mut sessions = self.sessions();
            if sessions.get(id).is_none_or(|session| session.member_id != member_id) {
                return false;
            }
            sessions.remove(id)
        };
        if let Some(session) = removed {
            self.close(session, "The browser view was closed.");
        }
        true
    }

    /// Keeps a file for the page that the member sees: the word for it, `None` when the member has no such open view.
    pub async fn keep_file(&self, id: &str, member_id: &str, name: &str, bytes: &[u8]) -> Result<Option<String>, ServiceFailure> {
        let view_id = self.sessions().get(id).filter(|session| session.member_id == member_id).and_then(|session| session.view_id);
        let Some(view_id) = view_id else { return Ok(None) };
        self.port.view_keep_file(view_id, name.to_string(), bytes.to_vec()).await.map(Some)
    }

    fn close_where(&self, test: impl Fn(&Session) -> bool, reason: &str) {
        let removed: Vec<Session> = {
            let mut sessions = self.sessions();
            let ids: Vec<String> = sessions.iter().filter(|(_, s)| test(s)).map(|(id, _)| id.clone()).collect();
            ids.into_iter().filter_map(|id| sessions.remove(&id)).collect()
        };
        for session in removed {
            self.close(session, reason);
        }
    }

    /// `revokeTeamSession(teamSessionId)`.
    pub fn revoke_team_session(&self, team_session_id: &str) {
        self.close_where(|session| session.team_session_id == team_session_id, "Team access ended.");
    }

    /// `closeRefusedSessions(refused)`: the views of tabs whose agent the member no longer sees.
    pub fn close_refused(&self, refused: impl Fn(&str, &str) -> bool) {
        self.close_where(|session| refused(&session.member_id, &session.tab_id), "Access to the agent ended.");
    }

    /// `activeViewCount()`.
    pub fn active_view_count(&self) -> usize {
        self.sessions().values().filter(|session| session.live.is_some()).count()
    }

    /// `stop()`: every session ends.
    pub fn stop(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        self.close_where(|_| true, "The host stopped.");
    }

    /// `handleUpgrade`: the stream socket of a session, or 401.
    pub fn upgrade(
        self: &Arc<Self>,
        session_id: &str,
        query: &[(String, String)],
        headers: &[(String, String)],
        authenticate: impl Fn(&str) -> Option<String>,
    ) -> HttpResponse {
        let header = |name: &str| headers.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str());
        let protocols: Vec<String> =
            header("sec-websocket-protocol").unwrap_or_default().split(',').map(|value| value.trim().to_string()).collect();
        let (member_id, team_session_id) = {
            let sessions = self.sessions();
            match sessions.get(session_id) {
                Some(session) => (session.member_id.clone(), session.team_session_id.clone()),
                None => return HttpResponse::refused_upgrade(401),
            }
        };
        let remote = header("x-codebot-webrtc-session").is_some_and(|value| value == team_session_id);
        let authorized = remote || {
            let token = protocols.iter().find_map(|value| value.strip_prefix("codebot-token.")).unwrap_or_default();
            !token.is_empty() && token.len() <= 512 && authenticate(token).as_deref() == Some(member_id.as_str())
        };
        if self.stopping.load(Ordering::SeqCst) || !authorized {
            return HttpResponse::refused_upgrade(401);
        }
        let flag = |name: &str| query.iter().find(|(key, _)| key == name).is_some_and(|(_, value)| value == "1");
        let value = |name: &str| query.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str());
        let view = ViewOptions {
            frame_box: value("frame").and_then(frame_query),
            viewport: value("viewport").and_then(viewport_query),
            cursor: flag("cursor"),
            page_copy: flag("pageCopy"),
            files: flag("files"),
        };
        let wants = Wants { acks: flag("frameAck"), dialog: flag("dialog"), menu: flag("menu"), view };
        // `ws` picks the first protocol the client offered.
        let protocol = protocols.into_iter().find(|value| !value.is_empty());
        let gateway = Arc::clone(self);
        let session_id = session_id.to_string();
        HttpResponse::accept_socket_up_to(
            protocol,
            MAX_INPUT_MESSAGE_BYTES,
            Arc::new(move |socket| {
                let gateway = Arc::clone(&gateway);
                let session_id = session_id.clone();
                tokio::spawn(async move { gateway.connect(session_id, socket, wants).await });
            }),
        )
    }

    /// `#connect`: the socket replaces the session's old one and gets the tab's view.
    async fn connect(self: Arc<Self>, session_id: String, socket: EventSocket, wants: Wants) {
        let number = self.connections.fetch_add(1, Ordering::SeqCst) + 1;
        let (control_tx, control) = mpsc::unbounded_channel();
        let tab_id = {
            let mut sessions = self.sessions();
            let Some(session) = sessions.get_mut(&session_id) else {
                socket.sender.close(1000, "The browser view was closed.");
                return;
            };
            if let Some((_, old)) = session.live.replace((number, control_tx)) {
                let _ = old.send(Control::Close("The browser view moved to a new connection.".to_string()));
            }
            session.view_id = None;
            session.tab_id.clone()
        };
        let view = match self.port.start_view(tab_id, wants.view).await {
            Ok(view) => view,
            Err(error) => {
                let message = match error {
                    ServiceFailure::Input(message) | ServiceFailure::Failed(message) | ServiceFailure::Conflict(message) => message,
                };
                socket.sender.close(1011, &close_reason(&message));
                self.detach(&session_id, number);
                return;
            }
        };
        let (view_id, events) = view;
        if let Some(session) = self.sessions().get_mut(&session_id).filter(|session| session.serves(number)) {
            session.view_id = Some(view_id);
        }
        let ended = Connection::new(Arc::clone(&self.port), view_id, socket.sender.clone(), wants)
            .run(socket, events, control)
            .await;
        self.port.stop_view(view_id).await;
        if ended {
            self.detach(&session_id, number);
        }
    }

    /// `#detach`: the socket of the session closed; the session ends unless a newer connection serves it.
    fn detach(&self, session_id: &str, number: u64) {
        let mut sessions = self.sessions();
        if sessions.get(session_id).is_some_and(|session| session.serves(number)) {
            sessions.remove(session_id);
        }
    }
}

/// The [`BrowserControl`] of a host whose browser comes with the routes of its Team API.
#[derive(Default)]
pub struct TeamBrowserControl(OnceLock<Weak<LoopbackTeamApi>>);

impl TeamBrowserControl {
    pub fn attach(&self, api: &Arc<LoopbackTeamApi>) {
        let _ = self.0.set(Arc::downgrade(api));
    }

    fn gateway(&self) -> Option<Arc<BrowserViewGateway>> {
        self.0.get()?.upgrade()?.routes().browser_view().cloned()
    }
}

impl BrowserControl for TeamBrowserControl {
    fn release_user_control_held_by(&self, holder: ControlHolder) {
        let (Some(gateway), Ok(runtime)) = (self.gateway(), tokio::runtime::Handle::try_current()) else { return };
        runtime.spawn(async move { gateway.port.release_member_control(Box::new(move |_, current| current.is(&holder))).await });
    }

    fn revoke_view_session(&self, session_id: String) -> BoxFuture<'_, HostResult<()>> {
        if let Some(gateway) = self.gateway() {
            gateway.revoke_team_session(&session_id);
        }
        Box::pin(async { Ok(()) })
    }
}

/// A job of the input worker (one host call at a time, in order).
enum Job {
    Input { value: Value, frame: Option<(u32, u32)>, moving: bool },
    Copy,
    Dialog { id: String, accept: bool },
    /// The context menu of a right click at `fraction` of `frame`.
    Menu { fraction: (f64, f64), frame: (u32, u32) },
    /// The answer of the file window `id`.
    Files { id: String, files: Vec<String> },
    Drop { fraction: (f64, f64), frame: (u32, u32), files: Vec<String> },
}

/// The words of the sent files in a message of the peer.
fn sent_files(message: &Value) -> Option<Vec<String>> {
    let files = message.get("files")?.as_array().filter(|files| files.len() <= MAX_FILES)?;
    files.iter().map(|word| word.as_str().filter(|word| word.len() <= MAX_FILE_WORD).map(str::to_string)).collect()
}

/// The place of a drop as fractions of the picture.
fn drop_place(message: &Value) -> Option<(f64, f64)> {
    let part = |name: &str| message.get(name)?.as_f64().filter(|part| (0.0..=1.0).contains(part));
    Some((part("x")?, part("y")?))
}

/// One stream socket and the view it shows.
struct Connection {
    port: Arc<dyn TeamBrowser>,
    view_id: u64,
    sender: SocketSender,
    wants: Wants,
    sequence: u32,
    frame: (u32, u32),
    /// The size of each sent frame that was not acknowledged (`frameSizes`).
    sizes: BTreeMap<u32, (u32, u32)>,
    drawn: u32,
    held: Option<(u32, u32, Arc<dyn AsRef<[u8]> + Send + Sync>)>,
    held_until: Option<Instant>,
    dialog: Option<String>,
    jobs: Option<mpsc::UnboundedSender<Job>>,
    /// The person's last key or click (`lastActionAt`).
    last_action: Option<Instant>,
}

impl Connection {
    fn new(port: Arc<dyn TeamBrowser>, view_id: u64, sender: SocketSender, wants: Wants) -> Self {
        Self {
            port,
            view_id,
            sender,
            wants,
            sequence: 0,
            frame: (0, 0),
            sizes: BTreeMap::new(),
            drawn: 0,
            held: None,
            held_until: None,
            dialog: None,
            jobs: None,
            last_action: None,
        }
    }

    /// Serves the socket until it closes (true) or the session ends (false: the session was removed already).
    async fn run(
        mut self,
        mut socket: EventSocket,
        mut events: mpsc::UnboundedReceiver<ViewEvent>,
        mut control: mpsc::UnboundedReceiver<Control>,
    ) -> bool {
        let (jobs, queue) = mpsc::unbounded_channel();
        self.jobs = Some(jobs);
        let worker = tokio::spawn(input_worker(Arc::clone(&self.port), self.view_id, queue, self.sender.clone()));
        let closed_by_peer = loop {
            let deadline = self.held_until;
            tokio::select! {
                message = socket.incoming.recv() => match message {
                    Some(SocketMessage::Text(text)) => {
                        if !self.message(&text) {
                            break true;
                        }
                    }
                    Some(SocketMessage::Binary) => {}
                    None => break true,
                },
                event = events.recv() => match event {
                    Some(ViewEvent::Frame { width, height, image }) => {
                        if !self.on_frame(width, height, image) {
                            break true;
                        }
                    }
                    Some(ViewEvent::Dialog(dialog)) => self.on_dialog(dialog),
                    Some(ViewEvent::Cursor(cursor)) => {
                        if self.wants.view.cursor {
                            let known = CURSORS.iter().find(|name| **name == cursor).copied().unwrap_or("default");
                            self.send_json(&json!({ "type": "cursor", "cursor": known }));
                        }
                    }
                    Some(ViewEvent::PageCopied(text)) => {
                        let recent = self.last_action.is_some_and(|at| at.elapsed() <= PAGE_COPY_AFTER_INPUT);
                        if self.wants.view.page_copy && recent && !text.is_empty() && text.encode_utf16().count() <= MAX_CLIPBOARD_TEXT {
                            self.send_json(&json!({ "type": "pageCopied", "text": text }));
                        }
                    }
                    Some(ViewEvent::FileChooser { id, multiple, folder }) => {
                        if self.wants.view.files {
                            self.send_json(&json!({ "type": "fileChooser", "id": id, "multiple": multiple, "folder": folder }));
                        }
                    }
                    Some(ViewEvent::Ended(reason)) => {
                        self.sender.close(1000, &close_reason(&reason));
                        break true;
                    }
                    None => {
                        self.sender.close(1000, "The browser view was closed.");
                        break true;
                    }
                },
                command = control.recv() => match command {
                    Some(Control::Close(reason)) => {
                        self.sender.close(1000, &close_reason(&reason));
                        break false;
                    }
                    None => break false,
                },
                () = async {
                    match deadline {
                        Some(at) => tokio::time::sleep_until(at).await,
                        None => std::future::pending().await,
                    }
                } => {
                    self.held_until = None;
                    if !self.release_held(true) {
                        break true;
                    }
                }
            }
        };
        self.jobs = None;
        worker.abort();
        closed_by_peer
    }

    fn in_flight(&self) -> usize {
        self.sizes.range(self.drawn.saturating_add(1)..).count()
    }

    fn send_json(&self, value: &Value) {
        if self.sender.is_open() {
            self.sender.send_text(value.to_string());
        }
    }

    fn job(&self, job: Job) {
        if let Some(jobs) = &self.jobs {
            let _ = jobs.send(job);
        }
    }

    /// The frame goes out, waits, or is skipped. False: the session ended (the peer fell too far behind).
    fn on_frame(&mut self, width: u32, height: u32, image: Arc<dyn AsRef<[u8]> + Send + Sync>) -> bool {
        if FRAME_HEADER_BYTES + (*image).as_ref().len() > MAX_SIGNAL_BYTES {
            return true;
        }
        if self.wants.acks && self.in_flight() >= MAX_FRAMES_IN_FLIGHT {
            self.hold(width, height, image);
            return true;
        }
        self.held = None;
        self.held_until = None;
        match self.send_frame(width, height, &image) {
            Some(true) => true,
            Some(false) => {
                if self.wants.acks {
                    self.hold(width, height, image);
                }
                true
            }
            None => false,
        }
    }

    /// `#sendFrame`: `Some(false)` when the socket cannot take it now, `None` when the session must end.
    fn send_frame(&mut self, width: u32, height: u32, image: &Arc<dyn AsRef<[u8]> + Send + Sync>) -> Option<bool> {
        if !self.sender.is_open() || self.sender.buffered() > MAX_BUFFERED_FRAME_BYTES {
            return Some(false);
        }
        let sequence = self.sequence.wrapping_add(1).max(1);
        let Some(bytes) = encode_frame(sequence, width, height, (**image).as_ref()) else { return Some(true) };
        self.sequence = sequence;
        if !self.sender.send_binary(bytes) {
            return Some(false);
        }
        self.frame = (width, height);
        if self.wants.acks {
            self.sizes.insert(sequence, (width, height));
            if self.sizes.len() > MAX_UNACKNOWLEDGED_FRAMES {
                self.sender.close(1000, "The live view fell too far behind.");
                return None;
            }
        }
        Some(true)
    }

    fn hold(&mut self, width: u32, height: u32, image: Arc<dyn AsRef<[u8]> + Send + Sync>) {
        self.held = Some((width, height, image));
        if self.held_until.is_none() {
            self.held_until = Some(Instant::now() + HELD_FRAME_DEADLINE);
        }
    }

    /// `#releaseHeldFrame(overdue)`. False: the session ended.
    fn release_held(&mut self, overdue: bool) -> bool {
        if self.held.is_none() || (!overdue && self.in_flight() >= MAX_FRAMES_IN_FLIGHT) {
            return true;
        }
        let Some((width, height, image)) = self.held.take() else { return true };
        self.held_until = None;
        match self.send_frame(width, height, &image) {
            Some(true) => true,
            Some(false) => {
                self.hold(width, height, image);
                true
            }
            None => false,
        }
    }

    fn on_dialog(&mut self, dialog: Option<Value>) {
        self.dialog = dialog.as_ref().and_then(|d| d.get("id")).and_then(Value::as_str).map(str::to_string);
        if self.wants.dialog {
            self.send_json(&json!({ "type": "dialog", "dialog": dialog }));
        }
    }

    fn refuse(&self) -> bool {
        self.sender.close(1008, "Invalid browser view input.");
        false
    }

    /// Sent files for the page (`files` and `drop`). False: the session ended.
    fn on_files(&self, message: &Value) -> bool {
        let Some(files) = sent_files(message) else { return self.refuse() };
        if message["type"] == "files" {
            let Some(id) = message["id"].as_str().filter(|id| id.len() <= MAX_FILE_WORD) else { return self.refuse() };
            self.job(Job::Files { id: id.to_string(), files });
            return true;
        }
        let Some(fraction) = drop_place(message) else { return self.refuse() };
        let named = message["sequence"].as_u64().and_then(|sequence| self.sizes.get(&u32::try_from(sequence).ok()?).copied());
        let frame = named.unwrap_or(self.frame);
        if frame.0 > 0 && frame.1 > 0 && self.dialog.is_none() {
            self.job(Job::Drop { fraction, frame, files });
        }
        true
    }

    /// A text message of the peer. False: the session ended.
    fn message(&mut self, text: &str) -> bool {
        let size = text.len();
        if size > MAX_INPUT_MESSAGE_BYTES {
            return true;
        }
        let parsed: Option<Value> = serde_json::from_str(text).ok();
        let kind = parsed.as_ref().and_then(|v| v.get("type")).and_then(Value::as_str).map(str::to_string);
        // `#answerDialog`.
        if self.dialog.is_some() && size <= MAX_DIALOG_ANSWER_BYTES && kind.as_deref() == Some("dialog") {
            if let Some(value) = parsed.as_ref().filter(|value| self.port.check_view_input(value)) {
                let id = value.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
                let accept = value.get("accept").and_then(Value::as_bool).unwrap_or(false);
                if self.dialog.as_deref() == Some(id.as_str()) {
                    self.job(Job::Dialog { id, accept });
                }
                return true;
            }
        }
        // `#noteDrawnFrame`.
        let acked = parsed.as_ref().filter(|_| kind.as_deref() == Some("ack")).and_then(|v| v.get("sequence")).and_then(Value::as_u64);
        if self.wants.acks
            && size <= MAX_ACK_MESSAGE_BYTES
            && let Some(sequence) = acked.and_then(|s| u32::try_from(s).ok())
            && self.sizes.contains_key(&sequence)
        {
            self.drawn = self.drawn.max(sequence);
            if !self.release_held(false) {
                return false;
            }
        }
        if self.wants.view.files && matches!(kind.as_deref(), Some("files" | "drop")) {
            return parsed.is_some_and(|message| self.on_files(&message));
        }
        // `#handleInput`.
        let Some(value) = parsed.filter(|value| self.port.check_view_input(value)) else { return self.refuse() };
        match kind.as_deref() {
            Some("ack") => {
                if let Some(sequence) = acked.and_then(|s| u32::try_from(s).ok())
                    && self.sizes.contains_key(&sequence)
                {
                    self.sizes = self.sizes.split_off(&sequence);
                }
                return true;
            }
            Some("dialog") => return true,
            _ => {}
        }
        if self.dialog.is_some() {
            if kind.as_deref() == Some("copy") {
                self.send_json(&json!({ "type": "copied", "text": "" }));
            }
            return true;
        }
        let action = value.get("action").and_then(Value::as_str);
        let user_action = matches!(kind.as_deref(), Some("key" | "ime"))
            || (kind.as_deref() == Some("pointer") && matches!(action, Some("down" | "up")));
        if user_action {
            self.last_action = Some(Instant::now());
        }
        if kind.as_deref() == Some("copy") {
            self.job(Job::Copy);
            return true;
        }
        if kind.as_deref() == Some("pointer") {
            let mut frame = self.frame;
            if frame.0 == 0 || frame.1 == 0 {
                return true;
            }
            if let Some(sequence) = value.get("sequence").and_then(Value::as_u64) {
                let Some(named) = u32::try_from(sequence).ok().and_then(|s| self.sizes.get(&s).copied()) else { return true };
                frame = named;
                let sequence = sequence as u32;
                self.sizes = self.sizes.split_off(&sequence);
            }
            let moving = value.get("action").and_then(Value::as_str) == Some("move");
            let menu = self.wants.menu
                && action == Some("down")
                && value.get("button").and_then(Value::as_str) == Some("right");
            let fraction = (
                value.get("x").and_then(Value::as_f64).unwrap_or(0.0),
                value.get("y").and_then(Value::as_f64).unwrap_or(0.0),
            );
            self.job(Job::Input { value, frame: Some(frame), moving });
            if menu {
                self.job(Job::Menu { fraction, frame });
            }
            return true;
        }
        self.job(Job::Input { value, frame: None, moving: false });
        true
    }
}

/// The input of one view, one host call at a time; a pointer move waits while other input is queued and only the last
/// one is sent (`heldMove`).
async fn input_worker(port: Arc<dyn TeamBrowser>, view_id: u64, mut queue: mpsc::UnboundedReceiver<Job>, sender: SocketSender) {
    while let Some(first) = queue.recv().await {
        let mut batch = vec![first];
        while let Ok(next) = queue.try_recv() {
            batch.push(next);
        }
        let mut held_move: Option<(Value, Option<(u32, u32)>)> = None;
        for job in batch {
            match job {
                Job::Input { value, frame, moving: true } => held_move = Some((value, frame)),
                other => {
                    if let Some((value, frame)) = held_move.take() {
                        let _ = port.view_input(view_id, value, frame).await;
                    }
                    run_job(&port, view_id, other, &sender).await;
                }
            }
        }
        if let Some((value, frame)) = held_move {
            let _ = port.view_input(view_id, value, frame).await;
        }
    }
}

async fn run_job(port: &Arc<dyn TeamBrowser>, view_id: u64, job: Job, sender: &SocketSender) {
    match job {
        Job::Input { value, frame, .. } => {
            let _ = port.view_input(view_id, value, frame).await;
        }
        Job::Copy => {
            let copied = port.view_copy(view_id, MAX_CLIPBOARD_TEXT).await.unwrap_or_else(|_| Some(String::new()));
            let message = match copied {
                Some(text) => json!({ "type": "copied", "text": text }),
                None => json!({ "type": "copyTooLarge" }),
            };
            if sender.is_open() {
                sender.send_text(message.to_string());
            }
        }
        Job::Dialog { id, accept } => {
            let _ = port.view_dialog(view_id, id, accept).await;
        }
        Job::Menu { fraction, frame } => {
            if let Ok(Value::Object(mut menu)) = port.view_context_menu(view_id, fraction, frame).await
                && sender.is_open()
            {
                menu.insert("type".into(), Value::String("context-menu".into()));
                sender.send_text(Value::Object(menu).to_string());
            }
        }
        Job::Files { id, files } => {
            let _ = port.view_files(view_id, id, files).await;
        }
        Job::Drop { fraction, frame, files } => {
            let _ = port.view_drop(view_id, fraction, frame, files).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stream_path_gives_its_session() {
        assert_eq!(stream_session_id(&stream_path("ab_1")), Some("ab_1"));
        assert_eq!(stream_session_id("/v1/browser/view/sessions//stream"), None);
        assert_eq!(stream_session_id("/v1/browser/view/sessions/a.b/stream"), None);
    }

    #[test]
    fn a_view_that_never_connected_gives_its_place_back() {
        let session = |live| Session {
            tab_id: "tab".into(),
            member_id: "member".into(),
            team_session_id: "session".into(),
            created: Instant::now(),
            live,
            view_id: None,
        };
        let (control, _events) = mpsc::unbounded_channel();
        let mut sessions = HashMap::from([("open".to_string(), session(Some((1, control)))), ("lost".to_string(), session(None))]);
        drop_unused(&mut sessions, Instant::now());
        assert_eq!(sessions.len(), 2, "the peer still has time to connect");
        drop_unused(&mut sessions, Instant::now() + UNUSED_SESSION);
        assert_eq!(sessions.keys().collect::<Vec<_>>(), ["open"]);
    }

    #[test]
    fn a_frame_has_the_header_of_browser_view_v1() {
        let bytes = encode_frame(7, 640, 480, &[1, 2, 3]).unwrap_or_default();
        assert_eq!(&bytes[..4], b"OBV1");
        assert_eq!(&bytes[4..8], &7u32.to_be_bytes());
        assert_eq!(&bytes[8..10], &640u16.to_be_bytes());
        assert_eq!(&bytes[10..12], &480u16.to_be_bytes());
        assert_eq!(&bytes[12..], &[1, 2, 3]);
        assert!(encode_frame(1, 0, 10, &[1]).is_none());
    }
}
