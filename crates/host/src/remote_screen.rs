//! The remote screen of the Mac host (`src/main/remote-screen-gateway.ts` and `team-api/route-remote-screen.ts`).
//!
//! Electron streams the screen with Sunshine and Moonlight. The Tauri app does not bundle that runtime, so this host
//! serves a basic remote screen of its own on the same routes and the same viewer contract, so the clients of the
//! support window work without a change:
//!
//! - `GET /v1/remote-screen/capabilities`, `POST /v1/remote-screen/sessions`, `PUT /v1/remote-screen/display` and
//!   `DELETE /v1/remote-screen/sessions/<id>`, with the remote control policy (who may control, ask on the host).
//! - The viewer page (`/sessions/<id>/viewer`, `authorize`, `viewer-state`), which the clients load (directly, or
//!   through their WebRTC viewer proxy). It draws the frames of the stream socket on a canvas and sends the pointer,
//!   the wheel, the keys and typed text.
//! - The stream socket (`/sessions/<id>/stream`, carried by the WebRTC desktop channel): JPEG frames with the
//!   `OBV1` header of `browser-view-v1.ts`, and JSON input; the viewer acknowledges each frame. The frames come from a
//!   stream of the display ([`ScreenPort::stream`], up to [`FRAME_RATE`] frames a second); without one, the host
//!   captures frame by frame.
//! - The clipboard both ways: a paste in the viewer sets the host's clipboard (in parts of [`CLIPBOARD_PART`]
//!   characters, so no message passes the socket limit) and presses Command-V; a copy on the host goes to the viewer.
//! - The setup check and the live test (`POST /v1/remote-screen/setup` and `/test`, `remote-desktop-setup`).
//!
//! The screen and the input come from the app ([`ScreenPort`]: the screen capture and the system input of macOS, with
//! its Screen Recording and Accessibility permissions). Without a port the host serves no remote screen and does not
//! advertise `remote-desktop`.
//!
//! The lock screen and the admin prompts go only to the owner (`remote_screen/secure.rs`), when the port can show them.
//!
//! Not served: audio and file transfer.
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use codebot_team::auth::{TeamRole, can_administer_server};
use codebot_team::server::{EventSocket, HttpRequest, HttpResponse, SocketMessage, SocketSender};
use codebot_team::store::MemberSummary;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;

use crate::ports::{
    BoxFuture, HostResult, LockedScreenAccess, REMOTE_DESKTOP_MAX_SESSIONS, RemoteScreen, ScreenCapabilities,
};
use crate::texts::text;

mod input;
mod secure;
mod video;
use input::checked_input;
pub use input::{InputAbilities, PointerShape, PointerState, play};
use video::StreamChoice;

/// The capability of the remote screen routes.
pub const CAPABILITY: &str = "remote-desktop";
/// The capability of the setup check and the live test.
pub const SETUP_CAPABILITY: &str = "remote-desktop-setup";
/// `GRANT_TTL_MS`.
const GRANT_TTL: Duration = Duration::from_secs(60);
/// How a session that nobody watches ends.
#[derive(Debug, Clone, Copy)]
struct Limits {
    /// From the creation to the first stream.
    open: Duration,
    /// From a lost stream to its return.
    reconnect: Duration,
    /// Without any message from the viewer. The host asks for one every `probe`, because a page that is not shown
    /// runs its own timers seldom.
    silence: Duration,
    probe: Duration,
}

const LIMITS: Limits = Limits { open: GRANT_TTL, reconnect: Duration::from_secs(15), silence: Duration::from_secs(20), probe: Duration::from_secs(5) };
const SWEEP_PAUSE: Duration = Duration::from_secs(1);
/// A longer gap between two sweeps means that this computer slept: no viewer of before is still there.
const SLEEP_GAP: Duration = Duration::from_secs(30);
/// `VIEWER_COOKIE`.
const VIEWER_COOKIE: &str = "codebotRemoteViewer";
const PREFIX: &str = "/v1/remote-screen/sessions/";
/// The widest frame the host sends (a frame must fit in one WebRTC message of 1 MiB).
const MAX_FRAME_WIDTH: u32 = 1_600;
const MAX_SIGNAL_BYTES: usize = 1024 * 1024;
/// Frames that wait for their acknowledgement before the host sends the next one.
const MAX_FRAMES_IN_FLIGHT: u32 = 3;
/// How long the host waits for acknowledgements before it sends a frame anyway.
const ACK_PATIENCE: Duration = Duration::from_secs(3);
/// The frames a second of a display stream.
pub const FRAME_RATE: u32 = 30;
/// The shortest time between two frames captured one by one (without a stream).
const FRAME_INTERVAL: Duration = Duration::from_millis(80);
/// How long a new stream may take for its first frame before the host captures one itself.
const FIRST_FRAME_PATIENCE: Duration = Duration::from_secs(3);
/// A stream that ends this many times in a row is given up for frame by frame capture.
const MAX_STREAM_RESTARTS: u32 = 3;
const MAX_INPUT_MESSAGE_BYTES: usize = 128 * 1024;
/// The characters of one clipboard message (both ways).
pub const CLIPBOARD_PART: usize = 16_000;
/// `MAX_CLIPBOARD_BYTES` of the TS gateway.
const MAX_CLIPBOARD_TEXT: usize = 1_048_576;
/// How often the host looks for a copy on this computer while a viewer is connected.
const CLIPBOARD_POLL: Duration = Duration::from_millis(700);
const MAX_TEXT_INPUT: usize = 2_000;
/// `INPUT_LIMITS.browserCoordinate`.
const COORDINATE_LIMIT: f64 = 100_000.0;

/// One JPEG frame of the screen.
pub struct CapturedFrame {
    pub width: u32,
    pub height: u32,
    pub jpeg: Vec<u8>,
}

pub use video::{VideoControl, VideoFrame, VideoOptions, VideoSink, VideoStream};

/// Where a display stream puts its newest frame; the stream ends when every receiver is gone or its guard is dropped.
pub type FrameSink = tokio::sync::watch::Sender<Option<Arc<CapturedFrame>>>;

/// A running display stream: dropping it stops the stream.
pub type StreamGuard = Box<dyn std::any::Any + Send>;

/// The screen and the input of this computer (the app's part).
pub trait ScreenPort: Send + Sync {
    /// The displays (`RemoteDesktopDisplay`: `{ id, label, width, height, primary }`).
    fn displays(&self) -> BoxFuture<'_, Vec<Value>>;
    /// The app may record the screen (macOS Screen Recording).
    fn screen_allowed(&self) -> bool;
    /// The app may send input (macOS Accessibility).
    fn input_allowed(&self) -> bool;
    /// Shows the system questions for the missing permissions (once per run).
    fn ask_permissions(&self);
    /// A person at another computer opens the screen: turns a display on that sleeps.
    fn wake_display(&self) {}
    /// The display does not sleep until the guard is dropped (a person at another computer watches it).
    fn keep_display_on(&self) -> StreamGuard {
        Box::new(())
    }
    /// A JPEG of the display, at most `max_width` pixels wide.
    fn capture(&self, display_id: String, max_width: u32) -> BoxFuture<'_, Result<CapturedFrame, String>>;
    /// Starts a stream of the display (JPEG frames at most `max_width` pixels wide, at most `fps` a second) into
    /// `sink`. `Err`: no stream now; the host then captures frame by frame.
    fn stream(&self, display_id: String, max_width: u32, fps: u32, sink: FrameSink) -> BoxFuture<'_, Result<StreamGuard, String>>;
    fn video(&self, display_id: String, options: VideoOptions, sink: VideoSink) -> BoxFuture<'_, Result<VideoStream, String>> {
        let _ = (display_id, options, sink);
        Box::pin(std::future::ready(Err("This computer has no video stream.".to_string())))
    }
    /// The change count of the clipboard (it changes with each copy).
    fn clipboard_count(&self) -> BoxFuture<'_, i64>;
    /// The login session of this computer shows the lock screen now. The host then stops the normal stream and input.
    /// The owner gets the lock screen through the `secure_*` methods when the port can show it (`secure_screen`), and
    /// types the password there; everybody else gets a text until the session unlocks. A platform that cannot tell
    /// answers false.
    fn screen_locked(&self) -> bool {
        false
    }
    fn locked_message(&self) -> Option<String> {
        None
    }
    fn locked_message_for(&self, owner: bool) -> Option<String> {
        let _ = owner;
        self.locked_message()
    }
    /// The owner could see the lock screen, but has not allowed it on this computer yet. The viewer then offers the
    /// owner a button that turns it on.
    fn secure_offer(&self) -> bool {
        false
    }
    /// What the owner reads when the lock screen gives no picture.
    fn secure_picture_missing(&self) -> Option<String> {
        None
    }
    fn lock_part_notice(&self) -> Option<String> {
        None
    }
    fn secure_screen(&self) -> bool {
        false
    }
    fn secure_frames(&self, display_id: Option<String>, sink: FrameSink) -> BoxFuture<'_, Result<StreamGuard, String>> {
        let _ = (display_id, sink);
        Box::pin(std::future::ready(Err("This computer cannot show its lock screen.".to_string())))
    }
    fn secure_input(&self, input: Value) -> BoxFuture<'_, Result<(), String>> {
        let _ = input;
        Box::pin(std::future::ready(Err("This computer takes no input on its lock screen.".to_string())))
    }
    fn secure_attention(&self) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(std::future::ready(Err("This computer cannot show the Ctrl+Alt+Del screen.".to_string())))
    }
    /// The text on the clipboard.
    fn clipboard_text(&self) -> BoxFuture<'_, Option<String>>;
    /// Puts the text on the clipboard: the new change count, `None` when it failed.
    fn set_clipboard(&self, text: String) -> BoxFuture<'_, Option<i64>>;
    /// The computer's name and the user's name, for the setup check.
    fn names(&self) -> (String, String);
    /// One input of the viewer (`pointer` with fractions of the display, `key`, `text`), checked already.
    fn input(&self, display_id: String, input: Value) -> BoxFuture<'_, Result<(), String>>;
    /// Lets go of every key and pointer button that a viewer holds down (its stream ended).
    fn release_input(&self) {}
    fn input_abilities(&self) -> InputAbilities {
        InputAbilities::default()
    }
    fn pointer(&self, display_id: String) -> BoxFuture<'_, Option<PointerState>> {
        let _ = display_id;
        Box::pin(std::future::ready(None))
    }
    /// `askOnHost`: the person at this computer allows the session of `who`.
    fn confirm(&self, who: String) -> BoxFuture<'_, bool>;
}

/// `RemoteScreenError`: an HTTP status, a `RemoteDesktopErrorCode` and a text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenError {
    pub status: u16,
    pub code: Option<&'static str>,
    pub message: String,
}

impl ScreenError {
    fn new(status: u16, code: &'static str, key: &str) -> Self {
        Self { status, code: Some(code), message: text(key) }
    }

    /// The host says no. The Team protocol has no code for it, and an answer with a code that it does not know is no
    /// answer at all, so the text alone tells the viewer why.
    fn refused(key: &str) -> Self {
        Self { status: 403, code: None, message: text(key) }
    }

    /// The JSON of the error answer (`{ error, code }`).
    pub fn body(&self) -> Value {
        match self.code {
            Some(code) => json!({ "error": self.message, "code": code }),
            None => json!({ "error": self.message }),
        }
    }
}

fn sha(value: &str) -> [u8; 32] {
    Sha256::digest(value.as_bytes()).into()
}

fn random_token() -> String {
    use base64::Engine;
    use ring::rand::SecureRandom;
    let mut bytes = [0u8; 32];
    if ring::rand::SystemRandom::new().fill(&mut bytes).is_err() {
        bytes[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
        bytes[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    }
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_millis() as u64)
}

fn iso(ms: u64) -> String {
    codebot_team::store::iso_from_ms(ms as i64)
}

/// `remoteControlAllowsRole(access, role)`.
fn allows_role(access: &str, role: TeamRole) -> bool {
    match access {
        "members" => true,
        "admins" => can_administer_server(Some(role)),
        _ => role == TeamRole::Owner,
    }
}

/// The id of a session path: `[A-Za-z0-9-]+`.
fn session_id_of(raw: &str) -> Option<&str> {
    (!raw.is_empty() && raw.len() <= 128 && raw.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')).then_some(raw)
}

/// `/v1/remote-screen/sessions/<id>/<route>`.
fn viewer_route(path: &str) -> Option<(&str, &str)> {
    let rest = path.strip_prefix(PREFIX)?;
    let (id, route) = rest.split_once('/')?;
    Some((session_id_of(id)?, route))
}

/// The stream path of a session (`/v1/remote-screen/sessions/<id>/stream`).
pub fn stream_session_id(path: &str) -> Option<&str> {
    viewer_route(path).filter(|(_, route)| *route == "stream").map(|(id, _)| id)
}

/// The viewer routes of `handlesHttp`: `viewer`, `authorize`, `viewer-state`, `moonlight/...`.
pub fn handles_http(path: &str) -> bool {
    viewer_route(path).is_some_and(|(_, route)| {
        matches!(route, "viewer" | "authorize" | "viewer-state") || route == "moonlight" || route.starts_with("moonlight/")
    })
}

fn cookie_of(headers: &[(String, String)]) -> Option<String> {
    let header = headers.iter().find(|(key, _)| key.eq_ignore_ascii_case("cookie"))?.1.as_str();
    header.split(';').find_map(|part| {
        let (name, value) = part.trim().split_once('=')?;
        (name == VIEWER_COOKIE).then(|| value.to_string())
    })
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
}

fn text_response(status: u16, body: &str) -> HttpResponse {
    HttpResponse {
        status,
        headers: vec![
            ("content-type".into(), "text/plain; charset=utf-8".into()),
            ("cache-control".into(), "no-store".into()),
            ("x-content-type-options".into(), "nosniff".into()),
        ],
        body: body.as_bytes().to_vec(),
        accept: None,
    }
}

fn no_content(extra: Vec<(String, String)>) -> HttpResponse {
    let mut headers = vec![("cache-control".to_string(), "no-store".to_string())];
    headers.extend(extra);
    HttpResponse { status: 204, headers, body: Vec::new(), accept: None }
}

/// `encodeBrowserViewFrame`: `OBV1`, the sequence (u32), the width and the height (u16), the JPEG.
fn encode_frame(sequence: u32, frame: &CapturedFrame) -> Option<Vec<u8>> {
    let width = u16::try_from(frame.width).ok().filter(|w| *w > 0)?;
    let height = u16::try_from(frame.height).ok().filter(|h| *h > 0)?;
    let mut bytes = Vec::with_capacity(12 + frame.jpeg.len());
    bytes.extend_from_slice(b"OBV1");
    bytes.extend_from_slice(&sequence.to_be_bytes());
    bytes.extend_from_slice(&width.to_be_bytes());
    bytes.extend_from_slice(&height.to_be_bytes());
    bytes.extend_from_slice(&frame.jpeg);
    Some(bytes)
}

enum Control {
    Close(u16, String),
}

struct Session {
    snapshot: Map<String, Value>,
    member_id: String,
    /// The name of the member, for the tray ("Ada controls this computer").
    member_name: String,
    /// None: the live test of this computer.
    role: Option<TeamRole>,
    team_session_id: String,
    grant_hash: [u8; 32],
    grant_used: bool,
    grant_expires_ms: u64,
    cookie_hash: Option<[u8; 32]>,
    live: Option<(u64, mpsc::UnboundedSender<Control>)>,
    /// When the session ends if no stream comes; none while a stream runs.
    ends_ms: Option<u64>,
    /// A stream ran and is gone, so the slot is free for who needs it.
    dropped: bool,
}

struct Person<'a> {
    id: &'a str,
    name: String,
    role: Option<TeamRole>,
}

/// The remote screen of the host (`RemoteScreenGateway`).
pub struct RemoteScreenGateway {
    platform: String,
    port: OnceLock<Arc<dyn ScreenPort>>,
    host: OnceLock<std::sync::Weak<crate::service::HostService>>,
    locked: Option<Arc<dyn LockedScreenAccess>>,
    sessions: Mutex<HashMap<String, Session>>,
    selected: Mutex<Option<String>>,
    connections: AtomicU64,
    limits: Limits,
    /// The wall clock of the last sweep, 0 while no sweeper runs.
    swept_ms: AtomicU64,
    sweeping: AtomicBool,
    test: Mutex<Option<LiveTest>>,
    /// The ids of the sessions that the app made for the live test of this computer (`#localTestServers`).
    local_tests: Mutex<HashSet<String>>,
    /// When the person at this computer last allowed each member, or the member's last session ended. A member who
    /// connects again soon after (the viewer reconnects after a drop) is not asked again.
    approvals: Recent,
    /// When the stream of each member last ran. A member who connects again soon after is not announced again.
    watched: Recent,
    /// When the person at this computer stopped the control of each member. The viewer connects again by itself, so a
    /// new session soon after is refused.
    stopped: Recent,
}

/// The members of the last `window`, each with the time of its last note (ms).
struct Recent {
    window: Duration,
    noted: Mutex<HashMap<String, u64>>,
}

impl Recent {
    fn new(window: Duration) -> Self {
        Self { window, noted: Mutex::default() }
    }

    fn entries(&self) -> std::sync::MutexGuard<'_, HashMap<String, u64>> {
        let now = now_ms();
        let mut entries = self.noted.lock().unwrap_or_else(PoisonError::into_inner);
        entries.retain(|_, at| now.saturating_sub(*at) <= self.window.as_millis() as u64);
        entries
    }

    fn has(&self, member_id: &str) -> bool {
        self.entries().contains_key(member_id)
    }

    fn note(&self, member_id: &str) {
        self.entries().insert(member_id.to_string(), now_ms());
    }
}

/// How long after an approval, or after the member's session ended, a new session needs no new question.
const APPROVAL_REUSE: Duration = Duration::from_secs(2 * 60);
/// How long a member whose control was stopped at this computer gets no new session.
const STOP_HOLD: Duration = Duration::from_secs(30);

/// `LOCAL_TEST_MEMBER_ID`: the owner of the test sessions of this computer.
const LOCAL_TEST_MEMBER_ID: &str = "local-setup";

/// The live test of one session: the code it shows and the input that reached this computer.
struct LiveTest {
    session_id: String,
    code: String,
    mouse: bool,
    keyboard: bool,
}

impl LiveTest {
    fn status(&self) -> Value {
        json!({ "active": true, "mouse": self.mouse, "keyboard": self.keyboard, "code": self.code })
    }
}

fn idle_test() -> Value {
    json!({ "active": false, "mouse": false, "keyboard": false, "code": "" })
}

/// A four digit code.
fn test_code() -> String {
    use ring::rand::SecureRandom;
    let mut bytes = [0u8; 4];
    if ring::rand::SystemRandom::new().fill(&mut bytes).is_err() {
        bytes.copy_from_slice(&uuid::Uuid::new_v4().as_bytes()[..4]);
    }
    format!("{:04}", u32::from_be_bytes(bytes) % 10_000)
}

impl RemoteScreenGateway {
    pub fn new(platform: &str, locked: Option<Arc<dyn LockedScreenAccess>>) -> Arc<Self> {
        Arc::new(Self {
            platform: platform.to_string(),
            port: OnceLock::new(),
            host: OnceLock::new(),
            locked,
            sessions: Mutex::default(),
            selected: Mutex::default(),
            connections: AtomicU64::new(0),
            limits: LIMITS,
            swept_ms: AtomicU64::new(0),
            sweeping: AtomicBool::new(false),
            test: Mutex::default(),
            local_tests: Mutex::default(),
            approvals: Recent::new(APPROVAL_REUSE),
            watched: Recent::new(APPROVAL_REUSE),
            stopped: Recent::new(STOP_HOLD),
        })
    }

    /// The app's screen and input: the remote screen is served from now on.
    pub fn set_port(&self, port: Arc<dyn ScreenPort>) {
        let _ = self.port.set(port);
    }

    pub fn install_locked_access(&self, access: Arc<dyn LockedScreenAccess>) {
        if let Some(locked) = &self.locked {
            locked.install(access);
        }
    }

    /// "Allow access when this computer is locked" as the owner reads it from another computer: the setting and the
    /// two permissions that it needs.
    pub async fn locked_access_value(&self) -> Result<Value, ScreenError> {
        let (Some(port), Some(locked)) = (self.port.get(), &self.locked) else { return Err(Self::unavailable()) };
        let status = locked.status().await.map_err(|_| Self::unavailable())?;
        Ok(json!({
            "state": status.get("state").cloned().unwrap_or_else(|| "unsupported".into()),
            "platform": self.platform,
            "screenRecording": port.screen_allowed(),
            "accessibility": port.input_allowed(),
        }))
    }

    /// The owner turns the setting on or off from another computer. On only when both permissions are allowed here:
    /// only a person at this computer can allow them. The caller checks that the request is the owner's.
    pub async fn set_locked_access(&self, enabled: bool) -> Result<Value, ScreenError> {
        let (Some(port), Some(locked)) = (self.port.get(), &self.locked) else { return Err(Self::unavailable()) };
        let status = locked.status().await.map_err(|_| Self::unavailable())?;
        // macOS and Linux: Windows asks for an administrator at the PC to change its part.
        if !matches!(self.platform.as_str(), "darwin" | "linux") || status.get("state").and_then(Value::as_str) == Some("unsupported") {
            return Err(ScreenError::refused("error.remote.lockedAccessUnsupported"));
        }
        if enabled {
            if !port.screen_allowed() {
                return Err(ScreenError::refused("error.remote.lockedAccessNoScreenRecording"));
            }
            if !port.input_allowed() {
                return Err(ScreenError::refused("error.remote.lockedAccessNoAccessibility"));
            }
        }
        locked.set(enabled).await.map_err(|_| ScreenError::refused("error.remote.lockedAccessChangeFailed"))?;
        tracing::info!("remote screen: the owner turned access to the lock screen {} from another computer", if enabled { "on" } else { "off" });
        self.locked_access_value().await
    }

    /// The host service, whose remote control policy the gateway reads.
    pub fn attach(&self, host: &Arc<crate::service::HostService>) {
        let _ = self.host.set(Arc::downgrade(host));
    }

    /// The remote screen is served (`remote-desktop` is advertised).
    pub fn served(&self) -> bool {
        self.port.get().is_some()
    }

    fn sessions(&self) -> std::sync::MutexGuard<'_, HashMap<String, Session>> {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn policy(&self) -> (String, bool) {
        let policy = self
            .host
            .get()
            .and_then(std::sync::Weak::upgrade)
            .and_then(|host| host.get_remote_control_policy().ok())
            .unwrap_or_else(|| Value::Object(crate::remote_control::default_policy()));
        let access = policy.get("access").and_then(Value::as_str).unwrap_or("owner").to_string();
        let ask = policy.get("askOnHost").and_then(Value::as_bool).unwrap_or(false);
        (access, ask)
    }

    /// `requireControlRole(member)`.
    pub fn require_control_role(&self, member: &MemberSummary) -> Result<(), ScreenError> {
        let (access, _) = self.policy();
        if allows_role(&access, member.role) {
            return Ok(());
        }
        Err(ScreenError::refused("error.remote.controlNotAllowed"))
    }

    fn declined() -> ScreenError {
        ScreenError::refused("error.remote.controlDeclined")
    }

    fn unavailable() -> ScreenError {
        ScreenError::new(503, "host_unavailable", "error.remote.controlUnavailable")
    }

    async fn displays(&self) -> Vec<Value> {
        match self.port.get() {
            Some(port) => port.displays().await,
            None => Vec::new(),
        }
    }

    /// The selected display, else the primary one, else the first.
    async fn display_id(&self) -> Option<String> {
        let displays = self.displays().await;
        let id_of = |display: &Value| display.get("id").and_then(Value::as_str).map(str::to_string);
        let selected = self.selected.lock().unwrap_or_else(PoisonError::into_inner).clone();
        selected
            .filter(|id| displays.iter().any(|display| id_of(display).as_deref() == Some(id.as_str())))
            .or_else(|| displays.iter().find(|d| d.get("primary") == Some(&Value::Bool(true))).and_then(id_of))
            .or_else(|| displays.first().and_then(id_of))
    }

    fn active_sessions(&self) -> u32 {
        self.sessions().values().filter(|session| session.live.is_some()).count() as u32
    }

    /// `GET /v1/remote-screen/capabilities` (`RemoteDesktopCapabilities`).
    pub async fn capabilities_value(&self) -> Result<Value, ScreenError> {
        if !self.served() {
            return Err(Self::unavailable());
        }
        let displays = self.displays().await;
        let selected = self.display_id().await;
        let capabilities = self.capabilities();
        Ok(json!({
            "ready": capabilities.ready,
            "platform": capabilities.platform,
            "unattended": capabilities.unattended,
            "runtime": "sunshine-moonlight",
            "protocolVersion": 2,
            "displays": displays,
            "selectedDisplayId": selected,
            "activeSessions": capabilities.active_sessions,
            "maxSessions": capabilities.max_sessions,
        }))
    }

    /// `POST /v1/remote-screen/sessions` (`createSession`): the `RemoteDesktopSession` with its viewer grant.
    pub async fn create_session(
        self: &Arc<Self>,
        member: &MemberSummary,
        team_session_id: &str,
        server_id: Option<String>,
        public_base_url: &str,
    ) -> Result<Value, ScreenError> {
        self.require_control_role(member)?;
        let Some(server_id) = server_id else { return Err(Self::unavailable()) };
        let name = member.name.as_deref().map(str::trim).filter(|name| !name.is_empty()).unwrap_or(&member.username).to_string();
        let who = Person { id: &member.id, name, role: Some(member.role) };
        let (_, ask) = self.policy();
        let confirm = (ask && member.role != TeamRole::Owner)
            .then(|| member.name.clone().filter(|name| !name.is_empty()).unwrap_or_else(|| member.username.clone()));
        self.open_session(who, team_session_id, server_id, public_base_url, confirm).await
    }

    /// `createLocalTestSession()`: a session of this computer's own screen for the live test of the setup page. Its
    /// viewer is served from `public_base_url` (the loopback address of the Team API), and its cookie is `Secure;
    /// SameSite=None` because the page that shows it is another origin.
    pub async fn create_local_test_session(
        self: &Arc<Self>,
        team_session_id: &str,
        public_base_url: &str,
    ) -> Result<Value, ScreenError> {
        let who = Person { id: LOCAL_TEST_MEMBER_ID, name: LOCAL_TEST_MEMBER_ID.to_string(), role: None };
        let session = self.open_session(who, team_session_id, "local".to_string(), public_base_url, None).await?;
        if let Some(id) = session.get("id").and_then(Value::as_str) {
            self.local_tests.lock().unwrap_or_else(PoisonError::into_inner).insert(id.to_string());
        }
        Ok(session)
    }

    /// `testLocalSession(sessionId, action)`.
    pub async fn test_local_session(&self, session_id: &str, action: &str) -> Result<Value, ScreenError> {
        if !self.is_local_test(session_id) {
            return Err(ScreenError { status: 404, code: None, message: text("error.remote.localTestNotFound") });
        }
        self.test(session_id, LOCAL_TEST_MEMBER_ID, action).await
    }

    /// `closeLocalTestSession(sessionId)`: nothing for a session that is not a local test.
    pub fn close_local_test_session(&self, session_id: &str) {
        if self.is_local_test(session_id) {
            self.close_where(|id, _| id == session_id, "session_revoked");
        }
    }

    /// Whether any local test session is open.
    pub fn has_local_tests(&self) -> bool {
        !self.local_tests.lock().unwrap_or_else(PoisonError::into_inner).is_empty()
    }

    fn is_local_test(&self, session_id: &str) -> bool {
        self.local_tests.lock().unwrap_or_else(PoisonError::into_inner).contains(session_id)
    }

    /// `#createSession`: the checks that every session has (capacity, permissions, the question to the person at this
    /// computer when `confirm` names who asks), then the session.
    async fn open_session(
        self: &Arc<Self>,
        who: Person<'_>,
        team_session_id: &str,
        server_id: String,
        public_base_url: &str,
        confirm: Option<String>,
    ) -> Result<Value, ScreenError> {
        let Some(port) = self.port.get().cloned() else { return Err(Self::unavailable()) };
        if self.stopped.has(who.id) {
            return Err(Self::declined());
        }
        self.sweep(now_ms());
        // The same computer opens again: its old session is over.
        self.close_where(|_, session| session.member_id == who.id && session.team_session_id == team_session_id, "viewer replaced");
        self.make_room(who.id)?;
        if !port.screen_allowed() || !port.input_allowed() {
            port.ask_permissions();
        }
        if !port.screen_allowed() {
            return Err(ScreenError::new(503, "host_permissions_required", "error.remote.screenRecordingDenied"));
        }
        if let Some(name) = confirm
            && !self.approvals.has(who.id)
        {
            if !port.confirm(name).await {
                return Err(Self::declined());
            }
            self.approvals.note(who.id);
        }
        self.make_room(who.id)?;
        port.wake_display();
        let Person { id: member_id, name: member_name, role } = who;
        let id = uuid::Uuid::new_v4().to_string();
        let grant = random_token();
        let now = now_ms();
        let grant_expires_ms = now + GRANT_TTL.as_millis() as u64;
        let displays = self.displays().await;
        let selected = self.display_id().await;
        let snapshot = json!({
            "id": id,
            "serverId": server_id,
            "viewerUrl": format!("{public_base_url}{PREFIX}{id}/viewer"),
            "viewerGrant": grant,
            "displays": displays,
            "selectedDisplayId": selected,
            "phase": "connecting",
            "transport": "unknown",
            "errorCode": null,
            "message": null,
            "createdAt": iso(now),
            "grantExpiresAt": iso(grant_expires_ms),
        });
        let Value::Object(map) = snapshot.clone() else { return Err(Self::unavailable()) };
        let mut stored = map;
        stored.remove("viewerGrant");
        self.sessions().insert(
            id.clone(),
            Session {
                snapshot: stored,
                member_id: member_id.to_string(),
                member_name,
                role,
                team_session_id: team_session_id.to_string(),
                grant_hash: sha(&grant),
                grant_used: false,
                grant_expires_ms,
                cookie_hash: None,
                live: None,
                ends_ms: Some(now_ms() + self.limits.open.as_millis() as u64),
                dropped: false,
            },
        );
        self.start_sweeper();
        Ok(snapshot)
    }

    /// A free slot for `member_id`. A full host gives up the sessions whose stream is gone, and those of this member
    /// that have none yet. A session that another person watches, or is about to watch, stays.
    fn make_room(&self, member_id: &str) -> Result<(), ScreenError> {
        let full = || self.sessions().len() >= REMOTE_DESKTOP_MAX_SESSIONS as usize;
        if full() {
            self.close_where(|_, session| session.live.is_none() && (session.dropped || session.member_id == member_id), "session_expired");
        }
        if full() {
            return Err(ScreenError::new(429, "session_capacity_reached", "error.remote.sessionCapacity"));
        }
        Ok(())
    }

    /// Ends the sessions whose time is over, and every session after this computer slept.
    fn sweep(&self, now: u64) {
        let before = self.swept_ms.swap(now, Ordering::SeqCst);
        if before != 0 && now.saturating_sub(before) > SLEEP_GAP.as_millis() as u64 {
            self.close_where(|_, _| true, "session_expired");
            return;
        }
        self.close_where(|_, session| session.ends_ms.is_some_and(|end| now >= end), "session_expired");
    }

    /// Sweeps every [`SWEEP_PAUSE`] while there is a session.
    fn start_sweeper(self: &Arc<Self>) {
        if self.sweeping.swap(true, Ordering::SeqCst) {
            return;
        }
        self.swept_ms.store(now_ms(), Ordering::SeqCst);
        let gateway = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(SWEEP_PAUSE).await;
                let Some(gateway) = gateway.upgrade() else { return };
                gateway.sweep(now_ms());
                // Under the lock of the sessions, so that a new session cannot come between the look and the end.
                let sessions = gateway.sessions();
                if sessions.is_empty() {
                    gateway.swept_ms.store(0, Ordering::SeqCst);
                    gateway.sweeping.store(false, Ordering::SeqCst);
                    return;
                }
            }
        });
    }

    /// `POST /v1/remote-screen/setup` (`checkSetup`): the `RemoteDesktopSetupStatus` of this computer.
    pub async fn check_setup(&self) -> Result<Value, ScreenError> {
        let Some(port) = self.port.get().cloned() else {
            return Err(ScreenError::new(503, "host_unavailable", "error.remote.desktopSetupUnavailable"));
        };
        let state = |allowed: bool| if allowed { "allowed" } else { "blocked" };
        let displays = self.displays().await;
        let (host_name, username) = port.names();
        let screen = port.screen_allowed();
        let input = port.input_allowed();
        let clip = |text: String, max: usize| text.chars().take(max).collect::<String>();
        Ok(json!({
            "platform": self.platform,
            "hostName": clip(host_name, 255),
            "username": clip(username, 255),
            "checkedAt": iso(now_ms()),
            "screenRecording": state(screen),
            "accessibility": state(input),
            "service": "allowed",
            "displays": if displays.is_empty() { "unavailable" } else { "allowed" },
            "guiSession": "allowed",
            "restartRequired": false,
            "activeSessions": self.sessions().len(),
            "message": Value::Null,
        }))
    }

    /// `POST /v1/remote-screen/test` (`test(sessionId, memberId, action)`): the live test of a session. The test
    /// shows a code; the mouse and the keyboard are marked when the viewer's pointer press and key press reach this
    /// computer, which does nothing else with them ([`Self::keep_for_test`]).
    pub async fn test(&self, session_id: &str, member_id: &str, action: &str) -> Result<Value, ScreenError> {
        let owned = self.sessions().get(session_id).is_some_and(|session| session.member_id == member_id);
        if !owned {
            return Err(ScreenError::new(404, "session_expired", "error.remote.controlSessionNotFound"));
        }
        let Some(port) = self.port.get().cloned() else {
            return Err(ScreenError::new(503, "host_unavailable", "error.remote.testRuntimeUpdate"));
        };
        let has_displays = action != "start" || !self.displays().await.is_empty();
        let sessions = self.sessions().len();
        let mut test = self.test.lock().unwrap_or_else(PoisonError::into_inner);
        if action == "start" {
            if sessions != 1 || test.as_ref().is_some_and(|live| live.session_id != session_id) {
                return Err(ScreenError::new(409, "session_capacity_reached", "error.remote.testOtherSessions"));
            }
            if !port.screen_allowed() || !port.input_allowed() || !has_displays {
                *test = None;
                return Err(ScreenError::new(503, "host_permissions_required", "error.remote.testPermissions"));
            }
            let live = LiveTest { session_id: session_id.to_string(), code: test_code(), mouse: false, keyboard: false };
            let status = live.status();
            *test = Some(live);
            return Ok(status);
        }
        let Some(live) = test.as_ref().filter(|live| live.session_id == session_id) else { return Ok(idle_test()) };
        let status = live.status();
        if action == "stop" {
            *test = None;
            return Ok(json!({ "active": false, "mouse": status["mouse"], "keyboard": status["keyboard"], "code": "" }));
        }
        Ok(status)
    }

    /// The viewer's input reached this computer while its session has a live test: the test notes it, and this
    /// computer clicks and types nothing. False without a live test.
    fn keep_for_test(&self, session_id: &str, job: &Job) -> bool {
        let mut test = self.test.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(live) = test.as_mut().filter(|live| live.session_id == session_id) else { return false };
        let Job::Input(input) = job else {
            live.keyboard = true;
            return true;
        };
        let down = input.get("action").and_then(Value::as_str) == Some("down");
        match input.get("type").and_then(Value::as_str) {
            Some("pointer") if down => live.mouse = true,
            Some("key") if down => live.keyboard = true,
            Some("text") => live.keyboard = true,
            _ => {}
        }
        true
    }

    /// `PUT /v1/remote-screen/display` (`selectDisplay`).
    pub async fn select_display(&self, member: &MemberSummary, display_id: &str) -> Result<(), ScreenError> {
        self.require_control_role(member)?;
        if !self.served() {
            return Err(Self::unavailable());
        }
        let known = self.displays().await.iter().any(|d| d.get("id").and_then(Value::as_str) == Some(display_id));
        if !known {
            return Err(ScreenError { status: 400, code: None, message: "Unknown display.".to_string() });
        }
        *self.selected.lock().unwrap_or_else(PoisonError::into_inner) = Some(display_id.to_string());
        for session in self.sessions().values_mut() {
            session.snapshot.insert("selectedDisplayId".into(), Value::String(display_id.to_string()));
        }
        Ok(())
    }

    /// `DELETE /v1/remote-screen/sessions/<id>` (`closeMemberSession`): false when the member has no such session.
    pub fn close_member_session(&self, id: &str, member_id: &str) -> bool {
        let found = self.sessions().get(id).is_some_and(|session| session.member_id == member_id);
        if found {
            self.close_where(|session_id, _| session_id == id, "session_revoked");
            // The viewer closed its own session (a reconnect starts so): the window counts from now.
            self.approvals.note(member_id);
        }
        found
    }

    /// `remoteControlChanged`: the names of the members whose viewer is connected, in the order they connected (not
    /// the live test of this computer).
    fn publish_control(&self) {
        let mut live: Vec<(u64, String)> = self
            .sessions()
            .values()
            .filter(|session| session.role.is_some())
            .filter_map(|session| session.live.as_ref().map(|(number, _)| (*number, session.member_name.clone())))
            .collect();
        live.sort();
        let names: Vec<String> = live.into_iter().map(|(_, name)| name).collect();
        if let Some(host) = self.host.get().and_then(std::sync::Weak::upgrade) {
            host.publish_remote_control(&names);
        }
    }

    fn close_where(&self, test: impl Fn(&str, &Session) -> bool, reason: &str) {
        let removed: Vec<(String, Session)> = {
            let mut sessions = self.sessions();
            let ids: Vec<String> = sessions.iter().filter(|(id, s)| test(id, s)).map(|(id, _)| id.clone()).collect();
            ids.into_iter().filter_map(|id| sessions.remove(&id).map(|session| (id, session))).collect()
        };
        self.local_tests.lock().unwrap_or_else(PoisonError::into_inner).retain(|id| !removed.iter().any(|(gone, _)| gone == id));
        {
            let mut live = self.test.lock().unwrap_or_else(PoisonError::into_inner);
            if live.as_ref().is_some_and(|test| removed.iter().any(|(id, _)| *id == test.session_id)) {
                *live = None;
            }
        }
        if removed.is_empty() {
            return;
        }
        for (_, session) in removed {
            if let Some((_, control)) = session.live {
                let code = if reason == "viewer replaced" { 4409 } else { 4000 };
                let _ = control.send(Control::Close(code, reason.to_string()));
            }
        }
        self.publish_control();
    }

    /// `#viewerAuthorized`: the WebRTC session of the member, or the viewer cookie of the session.
    fn authorized(&self, session: &Session, headers: &[(String, String)]) -> bool {
        if header(headers, "x-codebot-webrtc-session").is_some_and(|value| value == session.team_session_id) {
            return true;
        }
        cookie_of(headers).is_some_and(|cookie| session.cookie_hash.is_some_and(|hash| hash == sha(&cookie)))
    }

    /// `handleHttp`: the viewer page, the grant, the viewer state.
    pub fn http(&self, request: &HttpRequest, path: &str) -> HttpResponse {
        let Some((id, route)) = viewer_route(path) else { return text_response(404, "Remote session not found.") };
        let mut sessions = self.sessions();
        let Some(session) = sessions.get_mut(id) else { return text_response(404, "Remote session not found.") };
        let body = || request.body.as_deref().and_then(|bytes| serde_json::from_slice::<Value>(bytes).ok());
        match (request.method.as_str(), route) {
            ("GET", "viewer") => viewer_page(id),
            ("POST", "authorize") => {
                let grant = body().and_then(|value| value.get("grant").and_then(Value::as_str).map(str::to_string)).unwrap_or_default();
                if session.grant_used || now_ms() >= session.grant_expires_ms || grant.is_empty() || grant.len() > 256 || sha(&grant) != session.grant_hash {
                    return text_response(401, "Remote viewer grant is invalid.");
                }
                let cookie = random_token();
                session.grant_used = true;
                session.cookie_hash = Some(sha(&cookie));
                let secure = header(&request.headers, "x-forwarded-proto") == Some("https") || self.is_local_test(id);
                let policy = if secure { "; Secure; SameSite=None" } else { "; SameSite=Strict" };
                no_content(vec![(
                    "set-cookie".into(),
                    format!("{VIEWER_COOKIE}={cookie}; HttpOnly{policy}; Path={PREFIX}{id}/; Max-Age=86400"),
                )])
            }
            ("POST", "viewer-state") => {
                if !self.authorized(session, &request.headers) {
                    return text_response(401, "Remote viewer is not authorized.");
                }
                let update = body();
                let state = update.as_ref().and_then(|v| v.get("state")).and_then(Value::as_str).unwrap_or_default();
                let same = update.as_ref().and_then(|v| v.get("sessionId")).and_then(Value::as_str) == Some(id);
                if !same || !matches!(state, "connecting" | "connected" | "error") {
                    return text_response(400, "Remote viewer state is invalid.");
                }
                session.snapshot.insert("phase".into(), Value::String(state.to_string()));
                let message = match state {
                    "connected" => text("status.remote.controlConnected"),
                    "error" => text("status.remote.controlFailed"),
                    _ => String::new(),
                };
                session.snapshot.insert("message".into(), if message.is_empty() { Value::Null } else { Value::String(message) });
                no_content(Vec::new())
            }
            _ => {
                if !self.authorized(session, &request.headers) {
                    return text_response(401, "Remote viewer is not authorized.");
                }
                text_response(404, "Remote route not found.")
            }
        }
    }

    /// `handleUpgrade` of the stream socket.
    pub fn upgrade(self: &Arc<Self>, session_id: &str, headers: &[(String, String)]) -> HttpResponse {
        let allowed = self.served() && self.sessions().get(session_id).is_some_and(|session| self.authorized(session, headers));
        if !allowed {
            return HttpResponse::refused_upgrade(401);
        }
        let path = header(headers, "x-codebot-webrtc-path").filter(|path| matches!(*path, "p2p" | "relay")).map(str::to_string);
        let protocol = header(headers, "sec-websocket-protocol")
            .and_then(|value| value.split(',').map(str::trim).find(|value| !value.is_empty()))
            .map(str::to_string);
        let gateway = Arc::clone(self);
        let id = session_id.to_string();
        HttpResponse::accept_socket(
            protocol,
            Arc::new(move |socket| {
                let gateway = Arc::clone(&gateway);
                let id = id.clone();
                let path = path.clone();
                tokio::spawn(async move { gateway.connect(id, socket, path).await });
            }),
        )
    }

    fn set_phase(&self, id: &str, phase: &str, message: Option<String>) {
        if let Some(session) = self.sessions().get_mut(id) {
            session.snapshot.insert("phase".into(), Value::String(phase.to_string()));
            session.snapshot.insert("message".into(), message.map_or(Value::Null, Value::String));
        }
    }

    /// The stream of one viewer: frames out while the viewer keeps up, input in, the clipboard both ways.
    async fn connect(self: Arc<Self>, id: String, socket: EventSocket, path: Option<String>) {
        let Some(port) = self.port.get().cloned() else { return };
        let number = self.connections.fetch_add(1, Ordering::SeqCst) + 1;
        let (control_tx, mut control) = mpsc::unbounded_channel();
        let (owner, member);
        {
            let mut sessions = self.sessions();
            let Some(session) = sessions.get_mut(&id) else {
                socket.sender.close(4000, "session_revoked");
                return;
            };
            session.ends_ms = None;
            session.dropped = false;
            if let Some((_, old)) = session.live.replace((number, control_tx)) {
                let _ = old.send(Control::Close(4409, "viewer replaced".into()));
            }
            owner = session.role == Some(TeamRole::Owner);
            member = session.role.map(|_| (session.member_id.clone(), session.member_name.clone()));
        }
        self.publish_control();
        if let Some((member_id, name)) = &member {
            if !self.watched.has(member_id)
                && let Some(host) = self.host.get().and_then(std::sync::Weak::upgrade)
            {
                host.publish_remote_control_started(name);
            }
            self.watched.note(member_id);
        }
        let sender = socket.sender.clone();
        let acks = Arc::new(Acks::default());
        let keys = Arc::new(tokio::sync::Notify::new());
        let (choose, choices) = tokio::sync::watch::channel(None::<StreamChoice>);
        let (lane_told, lane) = tokio::sync::watch::channel(video::Lane::default());
        let mut abilities = port.input_abilities();
        abilities.secure_attention &= owner;
        let (pointer_mode, pointer_modes) = tokio::sync::watch::channel(false);
        let mut pointers: Option<tokio::task::JoinHandle<()>> = None;
        let out = FrameOut { gateway: Arc::clone(&self), id: id.clone(), sender: sender.clone(), acks: Arc::clone(&acks), sequence: 0, path, pointer: pointer_mode, owner, lane };
        let frames = tokio::spawn(stream_loop(Arc::clone(&self), Arc::clone(&port), out, choices, Arc::clone(&keys)));
        let (jobs, queue) = mpsc::unbounded_channel();
        let inputs = tokio::spawn(input_worker(Arc::clone(&self), Arc::clone(&port), id.clone(), owner, queue));
        let clipboard = Arc::new(ClipboardSync::default());
        let copies = tokio::spawn(copy_watch(Arc::clone(&port), sender.clone(), Arc::clone(&clipboard)));
        let mut paste = PasteParts::default();
        let mut incoming = socket.incoming;
        let mut heard = tokio::time::Instant::now();
        let mut probe = tokio::time::interval_at(heard + self.limits.probe, self.limits.probe);
        probe.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let ended = loop {
            tokio::select! {
                _ = probe.tick() => {
                    if heard.elapsed() >= self.limits.silence {
                        sender.close(4000, "session_expired");
                        break Ended::Silent;
                    }
                    sender.send_text(json!({ "type": "alive" }).to_string());
                }
                message = incoming.recv() => match message {
                    Some(SocketMessage::Text(text)) => {
                        heard = tokio::time::Instant::now();
                        if text.len() > MAX_INPUT_MESSAGE_BYTES {
                            continue;
                        }
                        let Ok(value) = serde_json::from_str::<Value>(&text) else { continue };
                        match value.get("type").and_then(Value::as_str) {
                            Some("ack") => {
                                if let Some(sequence) = value.get("sequence").and_then(Value::as_u64).and_then(|s| u32::try_from(s).ok()) {
                                    acks.note(sequence);
                                }
                            }
                            Some("hello") => {
                                let (speaks, draws) = input::wanted(&value);
                                let mut choice = StreamChoice::from_hello(&value);
                                choice.pointer = draws && abilities.pointer;
                                let _ = choose.send(Some(choice));
                                if speaks && pointers.is_none() {
                                    pointers = Some(tokio::spawn(input::pointer_loop(Arc::clone(&self), Arc::clone(&port), abilities, sender.clone(), pointer_modes.clone())));
                                }
                            }
                            Some("video") if value.get("codec").and_then(Value::as_str) == Some("jpeg") => {
                                choose.send_modify(|choice| *choice = Some(StreamChoice::jpeg()));
                            }
                            Some("keyframe") => keys.notify_one(),
                            // The button of the locked page. Only the owner's own session can turn it on.
                            Some("allowLockedAccess") => {
                                if owner {
                                    if let Err(error) = self.set_locked_access(true).await {
                                        sender.send_text(json!({ "type": "lockedAccess", "message": error.message }).to_string());
                                    }
                                } else {
                                    tracing::warn!("remote screen: a viewer that is not the owner asked to allow the lock screen");
                                }
                            }
                            Some("lane") => {
                                lane_told.send_replace(video::Lane::from_message(&value));
                            }
                            Some("ping") => {
                                if let Some(sent) = value.get("t").and_then(Value::as_f64).filter(|t| t.is_finite()) {
                                    sender.send_text(json!({ "type": "pong", "t": sent }).to_string());
                                }
                            }
                            Some("clipboard") => {
                                if let Some(text) = paste.add(&value) {
                                    let _ = jobs.send(Job::Paste(text, Arc::clone(&clipboard)));
                                }
                            }
                            _ => {
                                if let Some(input) = checked_input(&value, &abilities) {
                                    let _ = jobs.send(Job::Input(input));
                                }
                            }
                        }
                    }
                    Some(SocketMessage::Binary) => heard = tokio::time::Instant::now(),
                    None => break Ended::Closed,
                },
                command = control.recv() => match command {
                    Some(Control::Close(code, reason)) => {
                        sender.close(code, &reason);
                        break Ended::Told;
                    }
                    None => break Ended::Told,
                },
            }
        };
        frames.abort();
        inputs.abort();
        copies.abort();
        if let Some(pointers) = pointers {
            pointers.abort();
        }
        // A key or button that is still down when the viewer goes would stay down on this computer.
        port.release_input();
        if let Some((member_id, _)) = &member {
            self.watched.note(member_id);
        }
        let ours = |session: &Session| session.live.as_ref().is_some_and(|(live, _)| *live == number);
        match ended {
            Ended::Told => {}
            Ended::Silent => self.close_where(|session_id, session| session_id == id && ours(session), "session_expired"),
            Ended::Closed => {
                let mut sessions = self.sessions();
                if let Some(session) = sessions.get_mut(&id)
                    && ours(session)
                {
                    session.live = None;
                    session.ends_ms = Some(now_ms() + self.limits.reconnect.as_millis() as u64);
                    session.dropped = true;
                    session.snapshot.insert("phase".into(), Value::String("disconnecting".into()));
                }
                drop(sessions);
                self.publish_control();
            }
        }
    }
}

/// Why the stream of a viewer ended.
enum Ended {
    /// The socket closed.
    Closed,
    /// The viewer gave no sign of life.
    Silent,
    /// The host ended it.
    Told,
}

#[derive(Default)]
struct Acks {
    acked: AtomicU32,
    changed: tokio::sync::Notify,
    sent: Mutex<std::collections::VecDeque<(u32, tokio::time::Instant)>>,
    delays: Mutex<Vec<Duration>>,
    /// The shortest time from a sent frame to its answer: the round trip of the path when nothing waits. It only
    /// goes down: a number that followed the delays up would let more frames wait when the network is full.
    quickest: Mutex<Option<Duration>>,
    /// When the first answer came.
    first: std::sync::OnceLock<tokio::time::Instant>,
}

const TIMED_FRAMES: usize = 240;
/// How long after the first answer the round trip is not used. The first frames are a large key frame and the
/// frames that wait behind it: on a slow link their answers come late, and they would show a long path.
const ROUND_TRIP_TRUST: Duration = Duration::from_secs(3);

impl Acks {
    fn note(&self, sequence: u32) {
        self.acked.fetch_max(sequence, Ordering::SeqCst);
        {
            let mut sent = self.sent.lock().unwrap_or_else(PoisonError::into_inner);
            let mut newest = None;
            while sent.front().is_some_and(|(number, _)| *number <= sequence) {
                newest = sent.pop_front();
            }
            if let Some((number, at)) = newest.filter(|(number, _)| *number == sequence) {
                let _ = number;
                let delay = at.elapsed();
                self.first.get_or_init(tokio::time::Instant::now);
                let mut delays = self.delays.lock().unwrap_or_else(PoisonError::into_inner);
                if delays.len() < TIMED_FRAMES {
                    delays.push(delay);
                }
                let mut quickest = self.quickest.lock().unwrap_or_else(PoisonError::into_inner);
                if quickest.is_none_or(|known| delay < known) {
                    *quickest = Some(delay);
                }
            }
        }
        self.changed.notify_waiters();
    }

    fn sent(&self, sequence: u32) {
        let mut sent = self.sent.lock().unwrap_or_else(PoisonError::into_inner);
        if sent.len() >= TIMED_FRAMES {
            sent.pop_front();
        }
        sent.push_back((sequence, tokio::time::Instant::now()));
    }

    fn forgive(&self, sequence: u32) {
        self.acked.fetch_max(sequence, Ordering::SeqCst);
        self.sent.lock().unwrap_or_else(PoisonError::into_inner).clear();
        self.changed.notify_waiters();
    }

    fn take_delays(&self) -> Vec<Duration> {
        std::mem::take(&mut *self.delays.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// The round trip of the path, when the answers of [`ROUND_TRIP_TRUST`] showed it.
    fn round_trip(&self) -> Option<Duration> {
        self.first.get().filter(|first| first.elapsed() >= ROUND_TRIP_TRUST)?;
        *self.quickest.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits until fewer than [`MAX_FRAMES_IN_FLIGHT`] frames after `sent` wait (at most [`ACK_PATIENCE`]).
    async fn room(&self, sent: u32) {
        self.room_within(sent, MAX_FRAMES_IN_FLIGHT, ACK_PATIENCE).await;
    }

    async fn room_within(&self, sent: u32, window: u32, patience: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + patience;
        loop {
            let waiting = self.changed.notified();
            if sent.saturating_sub(self.acked.load(Ordering::SeqCst)) < window {
                return true;
            }
            if tokio::time::timeout_at(deadline, waiting).await.is_err() {
                return false;
            }
        }
    }
}

/// The frames sent to one viewer.
struct FrameOut {
    gateway: Arc<RemoteScreenGateway>,
    id: String,
    sender: SocketSender,
    acks: Arc<Acks>,
    sequence: u32,
    path: Option<String>,
    pointer: tokio::sync::watch::Sender<bool>,
    owner: bool,
    lane: tokio::sync::watch::Receiver<video::Lane>,
}

impl FrameOut {
    /// Sends a frame when the viewer has room for it. False: the socket closed.
    async fn send(&mut self, frame: &CapturedFrame) -> bool {
        if frame.jpeg.len() + 12 > MAX_SIGNAL_BYTES {
            return self.sender.is_open();
        }
        self.acks.room(self.sequence).await;
        let next = self.sequence.wrapping_add(1).max(1);
        let Some(bytes) = encode_frame(next, frame) else { return true };
        self.acks.sent(next);
        if !self.sender.send_binary(bytes) {
            return false;
        }
        self.mark_connected();
        self.sequence = next;
        true
    }

    fn mark_connected(&self) {
        if self.sequence == 0 {
            self.gateway.set_phase(&self.id, "connected", Some(text("status.remote.controlConnected")));
        }
    }

    fn fail(&self, message: String) {
        self.gateway.set_phase(&self.id, "error", Some(message.clone()));
        let reason: String = message.chars().take(100).collect();
        self.sender.close(1011, &reason);
    }
}

const HELLO_PATIENCE: Duration = Duration::from_secs(2);

async fn stream_loop(
    gateway: Arc<RemoteScreenGateway>,
    port: Arc<dyn ScreenPort>,
    mut out: FrameOut,
    mut choices: tokio::sync::watch::Receiver<Option<StreamChoice>>,
    keys: Arc<tokio::sync::Notify>,
) {
    let _ = tokio::time::timeout(HELLO_PATIENCE, choices.wait_for(Option::is_some)).await;
    let mut video_failed = false;
    let mut notice = secure::LockedNotice::default();
    if out.owner {
        tokio::spawn(secure::tell_lock_part(Arc::clone(&port), out.sender.clone()));
    }
    while out.sender.is_open() {
        if port.screen_locked() {
            if !secure::locked_loop(&gateway, &port, &mut out, &mut notice).await {
                return;
            }
            continue;
        }
        notice.clear(&out);
        let _display = port.keep_display_on();
        let mut choice = choices.borrow_and_update().clone().unwrap_or_else(StreamChoice::jpeg);
        if video_failed {
            choice = StreamChoice::jpeg();
        }
        out.pointer.send_replace(choice.video && choice.pointer);
        let run = async {
            if choice.video {
                return video::video_loop(&gateway, &port, &mut out, &choice, &keys).await;
            }
            out.tell_stream("jpeg", &choice, None);
            capture_loop(&gateway, &port, &mut out).await;
            video::VideoEnd::Closed
        };
        tokio::select! {
            end = run => match end {
                // A locked screen also ends a start without a frame; the video is fine then.
                video::VideoEnd::Unavailable => video_failed = video_failed || !port.screen_locked(),
                video::VideoEnd::Closed => return,
            },
            () = locked_screen(&port) => {}
            changed = choices.changed() => {
                if changed.is_err() {
                    return;
                }
            }
        }
    }
}

const LOCK_POLL: Duration = Duration::from_millis(500);

/// Ends when the screen of the computer is locked.
async fn locked_screen(port: &Arc<dyn ScreenPort>) {
    while !port.screen_locked() {
        tokio::time::sleep(LOCK_POLL).await;
    }
}

/// The frames of the selected display: from a display stream while the app gives one, else captured one by one.
async fn capture_loop(gateway: &Arc<RemoteScreenGateway>, port: &Arc<dyn ScreenPort>, out: &mut FrameOut) {
    let mut restarts = 0u32;
    while out.sender.is_open() && restarts < MAX_STREAM_RESTARTS {
        let Some(display) = gateway.display_id().await else {
            out.sender.close(1011, &text("error.remote.controlUnavailable"));
            return;
        };
        let (sink, mut frames) = tokio::sync::watch::channel(None);
        let Ok(guard) = port.stream(display.clone(), MAX_FRAME_WIDTH, FRAME_RATE, sink).await else { break };
        let mut first = tokio::time::Instant::now() + FIRST_FRAME_PATIENCE;
        let mut got = false;
        let mut check = tokio::time::interval(Duration::from_secs(1));
        let ended = loop {
            tokio::select! {
                changed = frames.changed() => {
                    if changed.is_err() {
                        break true;
                    }
                    let frame = frames.borrow_and_update().clone();
                    if let Some(frame) = frame {
                        got = true;
                        restarts = 0;
                        if !out.send(&frame).await {
                            return;
                        }
                    }
                }
                _ = check.tick() => {
                    if !out.sender.is_open() {
                        return;
                    }
                    if !port.screen_allowed() {
                        out.fail(text("error.remote.screenRecordingDenied"));
                        return;
                    }
                    if gateway.display_id().await.as_deref() != Some(display.as_str()) {
                        break false;
                    }
                    if !got && tokio::time::Instant::now() >= first {
                        first = tokio::time::Instant::now() + FIRST_FRAME_PATIENCE;
                        if let Ok(frame) = port.capture(display.clone(), MAX_FRAME_WIDTH).await
                            && !out.send(&frame).await
                        {
                            return;
                        }
                    }
                }
            }
        };
        drop(guard);
        if ended {
            restarts += 1;
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }
    poll_loop(gateway, port, out).await;
}

/// Captures the display frame by frame while the viewer acknowledges the frames.
async fn poll_loop(gateway: &Arc<RemoteScreenGateway>, port: &Arc<dyn ScreenPort>, out: &mut FrameOut) {
    let mut failures = 0u32;
    while out.sender.is_open() {
        let started = tokio::time::Instant::now();
        let Some(display) = gateway.display_id().await else {
            out.sender.close(1011, &text("error.remote.controlUnavailable"));
            return;
        };
        match port.capture(display, MAX_FRAME_WIDTH).await {
            Ok(frame) => {
                failures = 0;
                if !out.send(&frame).await {
                    return;
                }
            }
            Err(error) => {
                failures += 1;
                if !port.screen_allowed() || failures >= 5 {
                    out.fail(if port.screen_allowed() { error } else { text("error.remote.screenRecordingDenied") });
                    return;
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
        let spent = started.elapsed();
        if spent < FRAME_INTERVAL {
            tokio::time::sleep(FRAME_INTERVAL - spent).await;
        }
    }
}

/// The parts of a paste from the viewer: `{ type: "clipboard", id, part, last, text }`.
#[derive(Default)]
struct PasteParts {
    id: String,
    next: u64,
    text: String,
    refused: bool,
}

impl PasteParts {
    /// Adds a part: the whole text after its last part.
    fn add(&mut self, value: &Value) -> Option<String> {
        let id = value.get("id").and_then(Value::as_str).filter(|id| !id.is_empty() && id.len() <= 64)?;
        let part = value.get("part").and_then(Value::as_u64)?;
        let piece = value.get("text").and_then(Value::as_str)?;
        let last = value.get("last").and_then(Value::as_bool).unwrap_or(true);
        if part == 0 {
            *self = Self { id: id.to_string(), next: 0, text: String::new(), refused: false };
        }
        if id != self.id || part != self.next || piece.chars().count() > CLIPBOARD_PART {
            self.refused = true;
        }
        self.next = part + 1;
        if !self.refused {
            self.text.push_str(piece);
            if self.text.len() > MAX_CLIPBOARD_TEXT {
                self.refused = true;
                self.text = String::new();
            }
        }
        if !last {
            return None;
        }
        let whole = std::mem::take(&mut self.text);
        let refused = std::mem::replace(&mut self.refused, true);
        (!refused && !whole.is_empty()).then_some(whole)
    }
}

/// The clipboard count after the host's own paste (that copy does not go back to the viewer).
#[derive(Default)]
struct ClipboardSync {
    own: std::sync::atomic::AtomicI64,
}

/// Sends each new copy on this computer to the viewer, in parts of [`CLIPBOARD_PART`] characters.
async fn copy_watch(port: Arc<dyn ScreenPort>, sender: SocketSender, sync: Arc<ClipboardSync>) {
    let mut seen = port.clipboard_count().await;
    sync.own.store(seen, Ordering::SeqCst);
    let mut number = 0u64;
    while sender.is_open() {
        tokio::time::sleep(CLIPBOARD_POLL).await;
        let count = port.clipboard_count().await;
        if count == seen {
            continue;
        }
        seen = count;
        if count == sync.own.load(Ordering::SeqCst) {
            continue;
        }
        let Some(text) = port.clipboard_text().await.filter(|text| !text.is_empty() && text.len() <= MAX_CLIPBOARD_TEXT) else {
            continue;
        };
        number += 1;
        let chars: Vec<char> = text.chars().collect();
        let parts: Vec<&[char]> = chars.chunks(CLIPBOARD_PART).collect();
        for (index, part) in parts.iter().enumerate() {
            let message = json!({
                "type": "clipboard",
                "id": format!("h{number}"),
                "part": index,
                "last": index + 1 == parts.len(),
                "text": part.iter().collect::<String>(),
            });
            if !sender.is_open() {
                return;
            }
            sender.send_text(message.to_string());
        }
    }
}

/// A job of the input worker.
enum Job {
    Input(Value),
    /// A paste of the viewer: the text goes on the clipboard, then Command-V.
    Paste(String, Arc<ClipboardSync>),
}

/// The paste key: Command-V (modifier 4 is Meta).
fn paste_keys() -> [Value; 2] {
    let key = |action: &str| json!({ "type": "key", "action": action, "key": "v", "code": "KeyV", "modifiers": 4 });
    [key("down"), key("up")]
}

/// The input of one viewer, one at a time; a pointer move waits while other input is queued (only the last is sent).
async fn input_worker(gateway: Arc<RemoteScreenGateway>, port: Arc<dyn ScreenPort>, id: String, owner: bool, mut queue: mpsc::UnboundedReceiver<Job>) {
    while let Some(first) = queue.recv().await {
        let mut batch = vec![first];
        while let Ok(next) = queue.try_recv() {
            batch.push(next);
        }
        let player = secure::Player { port: &port, owner, display: gateway.display_id().await };
        let mut held_move: Option<Value> = None;
        for job in batch {
            if gateway.keep_for_test(&id, &job) {
                continue;
            }
            let input = match job {
                Job::Input(input) => input,
                Job::Paste(text, sync) => {
                    if let Some(moving) = held_move.take() {
                        let _ = player.play(moving).await;
                    }
                    // Nothing that a viewer pastes while the screen is locked goes to the clipboard: it can be the
                    // password.
                    if port.secure_screen() || port.screen_locked() {
                        let typed: String = text.chars().take(MAX_TEXT_INPUT).collect();
                        let _ = player.play(json!({ "type": "text", "text": typed })).await;
                        continue;
                    }
                    match port.set_clipboard(text.clone()).await {
                        Some(count) => {
                            sync.own.store(count, Ordering::SeqCst);
                            for key in paste_keys() {
                                let _ = player.play(key).await;
                            }
                        }
                        None => {
                            let typed: String = text.chars().take(MAX_TEXT_INPUT).collect();
                            let _ = player.play(json!({ "type": "text", "text": typed })).await;
                        }
                    }
                    continue;
                }
            };
            if input::is_move(&input) {
                if let Some(earlier) = input::join_move(&mut held_move, input) {
                    let _ = player.play(earlier).await;
                }
                continue;
            }
            if let Some(moving) = held_move.take() {
                let _ = player.play(moving).await;
            }
            let _ = player.play(input).await;
        }
        if let Some(moving) = held_move {
            let _ = player.play(moving).await;
        }
    }
}

impl RemoteScreen for RemoteScreenGateway {
    fn capabilities(&self) -> ScreenCapabilities {
        ScreenCapabilities {
            platform: self.platform.clone(),
            ready: self.served(),
            unattended: self.locked.as_ref().is_some_and(|access| access.active()),
            active_sessions: self.active_sessions(),
            max_sessions: REMOTE_DESKTOP_MAX_SESSIONS,
        }
    }
    fn screen_recording_denied(&self) -> bool {
        self.port.get().is_some_and(|port| !port.screen_allowed())
    }
    fn needs_x11_session(&self) -> bool {
        false
    }
    fn close_all_sessions(&self) -> BoxFuture<'_, HostResult<()>> {
        self.approvals.entries().clear();
        self.close_where(|_, _| true, "session_revoked");
        Box::pin(std::future::ready(Ok(())))
    }
    fn stop_all(&self) -> BoxFuture<'_, HostResult<()>> {
        let now: Vec<String> = self.sessions().values().filter(|session| session.role.is_some()).map(|session| session.member_id.clone()).collect();
        let recent: Vec<String> = self.watched.entries().keys().cloned().collect();
        for member_id in now.iter().chain(&recent) {
            self.stopped.note(member_id);
        }
        self.close_all_sessions()
    }
    fn revoke_member(&self, member_id: String) -> BoxFuture<'_, HostResult<()>> {
        self.approvals.entries().remove(&member_id);
        self.close_where(|_, session| session.member_id == member_id, "session_revoked");
        Box::pin(std::future::ready(Ok(())))
    }
    fn revoke_team_session(&self, session_id: String) -> BoxFuture<'_, HostResult<()>> {
        let members: Vec<String> = self
            .sessions()
            .values()
            .filter(|session| session.team_session_id == session_id)
            .map(|session| session.member_id.clone())
            .collect();
        {
            let mut approvals = self.approvals.entries();
            for member in &members {
                approvals.remove(member);
            }
        }
        self.close_where(|_, session| session.team_session_id == session_id, "session_revoked");
        Box::pin(std::future::ready(Ok(())))
    }
    fn recheck_screen_recording(&self) -> BoxFuture<'_, HostResult<()>> {
        Box::pin(std::future::ready(Ok(())))
    }
    fn access_changed(&self, access: &str) {
        self.close_where(|_, session| session.role.is_some_and(|role| !allows_role(access, role)), "session_revoked");
    }
}

/// The viewer page of a session. The paths keep the `/v1/remote-screen` prefix written out, so a client's viewer proxy
/// can put its own prefix in front (`rewriteNamespace`). The page posts its state as the Moonlight viewer did
/// (`viewer-state` to the parent window and to the host).
fn viewer_page(id: &str) -> HttpResponse {
    let session_path = format!("{PREFIX}{id}");
    let html = VIEWER_HTML
        .replace("__VIEWER_INPUT__", include_str!("remote_screen/viewer_input.js"))
        .replace("__SESSION_PATH__", &serde_json::to_string(&session_path).unwrap_or_default())
        .replace("__SESSION_ID__", &serde_json::to_string(id).unwrap_or_default())
        .replace("__CLIPBOARD_PART__", &CLIPBOARD_PART.to_string());
    HttpResponse {
        status: 200,
        headers: vec![
            ("content-type".into(), "text/html; charset=utf-8".into()),
            (
                "content-security-policy".into(),
                "default-src 'none'; script-src 'unsafe-inline'; connect-src 'self' ws: wss:; style-src 'unsafe-inline'; img-src 'self' blob: data:".into(),
            ),
            ("cache-control".into(), "no-store".into()),
            ("x-content-type-options".into(), "nosniff".into()),
        ],
        body: html.into_bytes(),
        accept: None,
    }
}

const VIEWER_HTML: &str = r#"<!doctype html>
<html><head><meta charset="utf-8"><title>CodeBot Remote Screen</title>
<meta name="viewport" content="width=device-width,initial-scale=1,maximum-scale=1,user-scalable=no">
<meta name="color-scheme" content="dark">
<style>
html,body{margin:0;width:100%;height:100%;overflow:hidden;background:#090b0c;color:#fff;font:14px system-ui}
.video-stream{position:absolute;left:50%;top:50%;width:100vw;height:100vh;object-fit:contain;transform:translate(-50%,-50%);touch-action:none;outline:none;cursor:default}
#status{position:absolute;inset:0;display:grid;place-items:center;pointer-events:none}
#allow{position:absolute;left:50%;bottom:24px;transform:translateX(-50%);font:inherit;padding:8px 14px}
</style></head>
<body><canvas class="video-stream" tabindex="0"></canvas><div id="status">Connecting…</div><button id="allow" type="button" hidden>Allow access when locked</button>
<script type="module">
const SESSION = __SESSION_PATH__;
const ID = __SESSION_ID__;
const canvas = document.querySelector("canvas");
const status = document.getElementById("status");
const context = canvas.getContext("2d", { alpha: false, desynchronized: true });
const show = (text) => { status.textContent = text || ""; };
const allow = document.getElementById("allow");
const report = (state, message) => {
  const update = { source: "codebot-moonlight", type: "viewer-state", sessionId: ID, state };
  if (message) update.message = String(message).slice(0, 900);
  try { parent.postMessage(update, "*"); } catch {}
  fetch(SESSION + "/viewer-state", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(update) }).catch(() => undefined);
};
const grant = location.hash.slice(1);
history.replaceState(null, "", location.pathname + location.search);
if (grant) {
  const answer = await fetch(SESSION + "/authorize", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ grant }) }).catch(() => null);
  if (!answer || !answer.ok) { show("Remote access expired"); report("error"); throw new Error("grant rejected"); }
}
let socket = null;
let connected = false;
const STREAM_SETTINGS = (() => {
  try { const value = JSON.parse(localStorage.getItem("mlSettings") || "{}"); return value && typeof value === "object" ? value : {}; } catch { return {}; }
})();
const videoReady = (async () => {
  if (typeof VideoDecoder !== "function" || typeof EncodedVideoChunk !== "function") return false;
  try { const support = await VideoDecoder.isConfigSupported({ codec: "avc1.640028", optimizeForLatency: true }); return Boolean(support && support.supported); } catch { return false; }
})();
const stats = { codec: "", path: "", bitrate: 0, painted: 0, bytes: 0, rtt: null, width: 0, height: 0 };
const send = (value) => { if (socket && socket.readyState === WebSocket.OPEN) socket.send(JSON.stringify(value)); };
const point = (event) => {
  const rect = canvas.getBoundingClientRect();
  if (!canvas.width || !canvas.height || rect.width <= 0 || rect.height <= 0) return null;
  const scale = Math.min(rect.width / canvas.width, rect.height / canvas.height);
  const width = canvas.width * scale;
  const height = canvas.height * scale;
  const left = rect.left + (rect.width - width) / 2;
  const top = rect.top + (rect.height - height) / 2;
  const clamp = (value) => Math.min(1, Math.max(0, value));
  return { x: clamp((event.clientX - left) / width), y: clamp((event.clientY - top) / height) };
};
const MAC_CLIENT = /Mac|iPhone|iPad/.test(navigator.platform);
const PART = __CLIPBOARD_PART__;
const isPaste = (event) =>
  (MAC_CLIENT ? event.metaKey && !event.ctrlKey : event.ctrlKey && !event.metaKey) && !event.altKey &&
  (/^[a-z]$/i.test(event.key) ? event.key.toLowerCase() === "v" : event.code === "KeyV");
__VIEWER_INPUT__
let pasteNumber = 0;
const sendClipboard = (text) => {
  const value = String(text);
  if (!value) return;
  pasteNumber += 1;
  const id = "v" + pasteNumber;
  const count = Math.max(1, Math.ceil(value.length / PART));
  for (let part = 0; part < count; part += 1)
    send({ type: "clipboard", id, part, last: part === count - 1, text: value.slice(part * PART, (part + 1) * PART) });
};
document.addEventListener("paste", (event) => {
  const text = event.clipboardData?.getData("text/plain");
  event.preventDefault();
  if (text) sendClipboard(text);
}, true);
let copied = null;
let copyParts = [];
let copyId = "";
const flushCopy = () => {
  if (copied === null) return;
  const text = copied;
  const refused = () => { try { parent.postMessage({ source: "codebot-moonlight", type: "viewer-copied", sessionId: ID, text }, "*"); } catch {} };
  if (!navigator.clipboard?.writeText) { refused(); return; }
  navigator.clipboard.writeText(text).then(() => { if (copied === text) copied = null; }, refused);
};
addEventListener("message", (event) => {
  const data = event.data;
  if (event.source !== parent || !data || data.source !== "codebot-remote-desktop") return;
  if (data.type === "allow-locked-access") send({ type: "allowLockedAccess" });
  else if (data.type === "copy-written" && data.text === copied) copied = null;
});
// The button of a page without a parent app: the second press confirms.
allow.addEventListener("click", () => {
  if (allow.dataset.sure) { send({ type: "allowLockedAccess" }); allow.hidden = true; return; }
  allow.dataset.sure = "1";
  allow.textContent = "Press again: only you, the owner, then see and type on the lock screen";
});
canvas.addEventListener("pointerdown", () => flushCopy(), true);
const receiveCopy = (message) => {
  if (typeof message.text !== "string" || typeof message.id !== "string") return;
  if (message.part === 0) { copyId = message.id; copyParts = []; }
  if (message.id !== copyId || message.part !== copyParts.length) return;
  copyParts.push(message.text);
  if (!message.last) return;
  copied = copyParts.join("");
  copyParts = [];
  flushCopy();
};
const input = { sendText(text) { if (text) sendClipboard(text); }, onTouchCancel() {}, getLocalCursorState() { return null; } };
window.app = window.app || { stream: { getInput: () => input }, getStreamRect: () => canvas.getBoundingClientRect() };
const painted = (image, width, height) => {
  if (canvas.width !== width || canvas.height !== height) { canvas.width = width; canvas.height = height; }
  context.drawImage(image, 0, 0, width, height);
  stats.painted += 1;
  stats.width = width;
  stats.height = height;
  if (!connected) { connected = true; show(""); report("connected"); }
};
const draw = async (data) => {
  const bytes = new Uint8Array(data);
  if (bytes.length <= 12 || bytes[0] !== 0x4f || bytes[1] !== 0x42 || bytes[2] !== 0x56 || bytes[3] !== 0x31) return;
  const view = new DataView(data, 0, 12);
  const sequence = view.getUint32(4);
  const width = view.getUint16(8);
  const height = view.getUint16(10);
  try {
    const image = await createImageBitmap(new Blob([bytes.subarray(12)], { type: "image/jpeg" }));
    painted(image, width, height);
    image.close?.();
  } catch {}
  send({ type: "ack", sequence });
};
let decoder = null;
let decoderId = "";
let needKey = true;
let keyAskedAt = 0;
let decodeErrors = 0;
let videoBroken = false;
let lastVideo = 0;
const hex = (bytes) => Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
const closeDecoder = () => {
  if (decoder && decoder.state !== "closed") { try { decoder.close(); } catch {} }
  decoder = null;
  decoderId = "";
};
const askKey = () => {
  needKey = true;
  const now = performance.now();
  if (now - keyAskedAt < 300) return;
  keyAskedAt = now;
  send({ type: "keyframe" });
};
const giveUpVideo = () => {
  closeDecoder();
  videoBroken = true;
  send({ type: "video", codec: "jpeg" });
};
const openDecoder = (description) => {
  closeDecoder();
  decoder = new VideoDecoder({
    output: (frame) => {
      const sequence = frame.timestamp;
      try { painted(frame, frame.displayWidth, frame.displayHeight); } catch {}
      frame.close();
      decodeErrors = 0;
      send({ type: "ack", sequence });
    },
    error: () => {
      closeDecoder();
      decodeErrors += 1;
      if (decodeErrors >= 3) giveUpVideo(); else askKey();
    },
  });
  decoder.configure({ codec: "avc1." + hex(description.subarray(1, 4)), description, optimizeForLatency: true });
  decoderId = hex(description);
};
const decodeVideo = (data) => {
  if (data.byteLength < 16) return;
  const view = new DataView(data);
  const sequence = view.getUint32(4);
  const key = (view.getUint8(12) & 1) === 1;
  const length = view.getUint16(14);
  if (16 + length > data.byteLength) return;
  if (videoBroken) { send({ type: "ack", sequence }); return; }
  const gap = lastVideo !== 0 && sequence !== lastVideo + 1;
  lastVideo = sequence;
  if (gap && !key) needKey = true;
  try {
    if (key && length > 0) {
      const description = new Uint8Array(data, 16, length).slice();
      if (!decoder || hex(description) !== decoderId) openDecoder(description);
    }
    if (!decoder || (needKey && !key)) {
      send({ type: "ack", sequence });
      askKey();
      return;
    }
    needKey = false;
    decoder.decode(new EncodedVideoChunk({ type: key ? "key" : "delta", timestamp: sequence, data: new Uint8Array(data, 16 + length) }));
  } catch {
    send({ type: "ack", sequence });
    decodeErrors += 1;
    if (decodeErrors >= 3) giveUpVideo(); else { closeDecoder(); askKey(); }
  }
};
const receiveFrame = (data) => {
  stats.bytes += data.byteLength;
  const bytes = new Uint8Array(data, 0, Math.min(4, data.byteLength));
  if (bytes.length === 4 && bytes[0] === 0x4f && bytes[1] === 0x42 && bytes[2] === 0x48 && bytes[3] === 0x31) decodeVideo(data);
  else void draw(data);
};
const hello = async () => {
  const message = Object.assign({ type: "hello", video: (await videoReady) && !videoBroken ? ["h264"] : [] }, viewerInput.hello());
  const fps = Math.round(Number(STREAM_SETTINGS.fps));
  if (fps > 0) message.fps = fps;
  const bitrate = Math.round(Number(STREAM_SETTINGS.bitrate));
  if (bitrate > 0) message.bitrate = bitrate;
  const size = STREAM_SETTINGS.videoSize === "custom" ? STREAM_SETTINGS.videoSizeCustom : null;
  const width = Math.round(Number(size && size.width));
  if (width > 0) message.width = width;
  send(message);
};
const receiveText = (message) => {
  if (viewerInput.receive(message)) return;
  if (message.type === "clipboard") receiveCopy(message);
  else if (message.type === "alive") send({ type: "alive" });
  else if (message.type === "pong" && typeof message.t === "number") stats.rtt = Math.max(0, performance.now() - message.t);
  else if (message.type === "lockPart") {
    const text = typeof message.message === "string" ? message.message.slice(0, 300) : undefined;
    try { parent.postMessage({ source: "codebot-moonlight", type: "viewer-lock-part", sessionId: ID, message: text }, "*"); } catch {}
  }
  else if (message.type === "locked") {
    const locked = message.locked === true;
    // In the app the parent page shows the notice with the saved name; the page shows its own text only alone.
    show(locked && window.parent === window && typeof message.message === "string" ? message.message : "");
    if (!locked) connected = false;
    const offer = locked && message.allow === true;
    allow.hidden = !(offer && window.parent === window);
    try { parent.postMessage({ source: "codebot-moonlight", type: "viewer-locked", sessionId: ID, locked, detail: locked && typeof message.detail === "string" ? message.detail.slice(0, 300) : undefined, allow: offer }, "*"); } catch {}
  }
  else if (message.type === "lockedAccess") {
    const text = typeof message.message === "string" ? message.message.slice(0, 300) : undefined;
    try { parent.postMessage({ source: "codebot-moonlight", type: "viewer-locked", sessionId: ID, locked: true, detail: text, allow: false }, "*"); } catch {}
  }
  else if (message.type === "encoder") stats.encoder = typeof message.name === "string" ? message.name.slice(0, 200) : "";
  else if (message.type === "stream") {
    if (message.codec !== "h264") stats.encoder = "";
    stats.codec = message.codec === "h264" ? "H.264" : "JPEG";
    stats.path = message.path === "p2p" || message.path === "relay" ? message.path : "";
    stats.bitrate = typeof message.bitrate === "number" ? message.bitrate : 0;
  }
};
setInterval(() => {
  send({ type: "ping", t: performance.now() });
  if (!connected) return;
  const update = { source: "codebot-moonlight", type: "viewer-stats", sessionId: ID, codec: stats.codec, fps: stats.painted, kbps: Math.round((stats.bytes * 8) / 1000), width: stats.width, height: stats.height, path: stats.path };
  if (stats.rtt !== null) update.rttMs = Math.round(stats.rtt);
  if (stats.encoder) update.encoder = stats.encoder;
  stats.painted = 0;
  stats.bytes = 0;
  try { parent.postMessage(update, "*"); } catch {}
}, 1000);
const open = () => {
  const url = new URL(SESSION + "/stream", location.href);
  url.protocol = url.protocol === "https:" ? "wss:" : "ws:";
  socket = new WebSocket(url);
  socket.binaryType = "arraybuffer";
  socket.onopen = () => { void hello(); };
  socket.onmessage = (event) => {
    if (event.data instanceof ArrayBuffer) { receiveFrame(event.data); return; }
    try { const message = JSON.parse(event.data); if (message && typeof message === "object") receiveText(message); } catch {}
  };
  socket.onclose = (event) => {
    viewerInput.closed();
    connected = false;
    // 4000 and 4409: the host ended the session. Its code is not a text for a person.
    const ended = event.code === 4000 || event.code === 4409;
    show(ended || !event.reason ? "Disconnected" : event.reason);
    // A replaced viewer must not connect again: it would replace the viewer that took its place.
    if (event.reason !== "viewer replaced") report("error", ended ? undefined : event.reason || undefined);
  };
};
report("connecting");
open();
</script></body></html>
"#;

#[cfg(test)]
#[path = "remote_screen/session_tests.rs"]
mod session_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_viewer_routes_are_the_ones_of_the_moonlight_viewer() {
        assert!(handles_http("/v1/remote-screen/sessions/ab-1/viewer"));
        assert!(handles_http("/v1/remote-screen/sessions/ab-1/moonlight/stream.html"));
        assert!(!handles_http("/v1/remote-screen/sessions/ab_1/viewer"));
        assert_eq!(stream_session_id("/v1/remote-screen/sessions/ab-1/stream"), Some("ab-1"));
    }

    #[test]
    fn only_known_input_is_taken() {
        let abilities = InputAbilities::default();
        assert!(checked_input(&json!({"type": "pointer", "action": "down", "x": 0.5, "y": 1, "button": "left"}), &abilities).is_some());
        assert!(checked_input(&json!({"type": "pointer", "action": "down", "x": 2, "y": 1}), &abilities).is_none());
        assert!(checked_input(&json!({"type": "key", "action": "down", "key": "a", "code": "KeyA"}), &abilities).is_some());
        assert!(checked_input(&json!({"type": "eval"}), &abilities).is_none());
    }
}
