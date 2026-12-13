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
//!   `OBV1` header of `browser-view-v1.ts`, and JSON input; the viewer acknowledges each frame.
//!
//! The screen and the input come from the app ([`ScreenPort`]: the screen capture and the system input of macOS, with
//! its Screen Recording and Accessibility permissions). Without a port the host serves no remote screen and does not
//! advertise `remote-desktop`.
//!
//! Not served: the Sunshine setup check and test (`remote-desktop-setup`), audio, clipboard, file transfer and the
//! locked screen.
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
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

/// The capability of the remote screen routes.
pub const CAPABILITY: &str = "remote-desktop";
/// `GRANT_TTL_MS`.
const GRANT_TTL: Duration = Duration::from_secs(60);
/// `VIEWER_COOKIE`.
const VIEWER_COOKIE: &str = "codebotRemoteViewer";
const PREFIX: &str = "/v1/remote-screen/sessions/";
/// The widest frame the host sends (a frame must fit in one WebRTC message of 1 MiB).
const MAX_FRAME_WIDTH: u32 = 1_600;
const MAX_SIGNAL_BYTES: usize = 1024 * 1024;
/// Frames that wait for their acknowledgement before the host captures the next one.
const MAX_FRAMES_IN_FLIGHT: u32 = 2;
/// How long the host waits for acknowledgements before it sends a frame anyway.
const ACK_PATIENCE: Duration = Duration::from_secs(3);
/// The shortest time between two frames.
const FRAME_INTERVAL: Duration = Duration::from_millis(80);
const MAX_INPUT_MESSAGE_BYTES: usize = 16 * 1024;
const MAX_TEXT_INPUT: usize = 2_000;
/// `INPUT_LIMITS.browserCoordinate`.
const COORDINATE_LIMIT: f64 = 100_000.0;

/// One JPEG frame of the screen.
pub struct CapturedFrame {
    pub width: u32,
    pub height: u32,
    pub jpeg: Vec<u8>,
}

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
    /// A JPEG of the display, at most `max_width` pixels wide.
    fn capture(&self, display_id: String, max_width: u32) -> BoxFuture<'_, Result<CapturedFrame, String>>;
    /// One input of the viewer (`pointer` with fractions of the display, `key`, `text`), checked already.
    fn input(&self, display_id: String, input: Value) -> BoxFuture<'_, Result<(), String>>;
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

/// A viewer input that the host takes: `None` when it is not one (it is then ignored).
fn checked_input(value: &Value) -> Option<Value> {
    let record = value.as_object()?;
    let text_field = |name: &str, max: usize| {
        record.get(name).and_then(Value::as_str).filter(|text| text.chars().count() <= max).map(str::to_string)
    };
    let number = |name: &str| record.get(name).and_then(Value::as_f64).filter(|n| n.is_finite());
    let modifiers = number("modifiers").unwrap_or(0.0);
    if modifiers.fract() != 0.0 || !(0.0..=15.0).contains(&modifiers) {
        return None;
    }
    match record.get("type").and_then(Value::as_str)? {
        "pointer" => {
            let action = text_field("action", 8).filter(|a| matches!(a.as_str(), "move" | "down" | "up" | "wheel"))?;
            let x = number("x").filter(|n| (0.0..=1.0).contains(n))?;
            let y = number("y").filter(|n| (0.0..=1.0).contains(n))?;
            let button = text_field("button", 8).unwrap_or_else(|| "left".into());
            if !matches!(button.as_str(), "left" | "middle" | "right") {
                return None;
            }
            let delta = |name: &str| number(name).unwrap_or(0.0).clamp(-COORDINATE_LIMIT, COORDINATE_LIMIT);
            let clicks = number("clickCount").unwrap_or(1.0).clamp(1.0, 3.0).round();
            Some(json!({
                "type": "pointer", "action": action, "x": x, "y": y, "button": button, "clickCount": clicks as u64,
                "deltaX": delta("deltaX"), "deltaY": delta("deltaY"), "modifiers": modifiers as u64,
            }))
        }
        "key" => {
            let action = text_field("action", 8).filter(|a| matches!(a.as_str(), "down" | "up"))?;
            let key = text_field("key", 64)?;
            let code = text_field("code", 64).unwrap_or_default();
            Some(json!({ "type": "key", "action": action, "key": key, "code": code, "modifiers": modifiers as u64 }))
        }
        "text" => {
            let input = text_field("text", MAX_TEXT_INPUT).filter(|t| !t.is_empty())?;
            Some(json!({ "type": "text", "text": input }))
        }
        _ => None,
    }
}

enum Control {
    Close(u16, String),
}

struct Session {
    snapshot: Map<String, Value>,
    member_id: String,
    team_session_id: String,
    grant_hash: [u8; 32],
    grant_used: bool,
    grant_expires_ms: u64,
    cookie_hash: Option<[u8; 32]>,
    live: Option<(u64, mpsc::UnboundedSender<Control>)>,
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
        })
    }

    /// The app's screen and input: the remote screen is served from now on.
    pub fn set_port(&self, port: Arc<dyn ScreenPort>) {
        let _ = self.port.set(port);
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
        Err(ScreenError { status: 403, code: None, message: text("error.remote.controlNotAllowed") })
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
        let (Some(port), Some(server_id)) = (self.port.get().cloned(), server_id) else { return Err(Self::unavailable()) };
        if self.sessions().len() >= REMOTE_DESKTOP_MAX_SESSIONS as usize {
            return Err(ScreenError::new(429, "session_capacity_reached", "error.remote.sessionCapacity"));
        }
        if !port.screen_allowed() || !port.input_allowed() {
            port.ask_permissions();
        }
        if !port.screen_allowed() {
            return Err(ScreenError::new(503, "host_permissions_required", "error.remote.screenRecordingDenied"));
        }
        let (_, ask) = self.policy();
        if ask && member.role != TeamRole::Owner {
            let who = member.name.clone().filter(|name| !name.is_empty()).unwrap_or_else(|| member.username.clone());
            if !port.confirm(who).await {
                return Err(ScreenError { status: 403, code: None, message: text("error.remote.controlDeclined") });
            }
        }
        if self.sessions().len() >= REMOTE_DESKTOP_MAX_SESSIONS as usize {
            return Err(ScreenError::new(429, "session_capacity_reached", "error.remote.sessionCapacity"));
        }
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
                member_id: member.id.clone(),
                team_session_id: team_session_id.to_string(),
                grant_hash: sha(&grant),
                grant_used: false,
                grant_expires_ms,
                cookie_hash: None,
                live: None,
            },
        );
        // A grant that is not used in time ends its session.
        let gateway = Arc::downgrade(self);
        let expiring = id.clone();
        tokio::spawn(async move {
            tokio::time::sleep(GRANT_TTL).await;
            let Some(gateway) = gateway.upgrade() else { return };
            let unused = gateway.sessions().get(&expiring).is_some_and(|session| !session.grant_used);
            if unused {
                gateway.close_where(|id, _| id == expiring, "session_expired");
            }
        });
        Ok(snapshot)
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
        }
        found
    }

    fn close_where(&self, test: impl Fn(&str, &Session) -> bool, reason: &str) {
        let removed: Vec<Session> = {
            let mut sessions = self.sessions();
            let ids: Vec<String> = sessions.iter().filter(|(id, s)| test(id, s)).map(|(id, _)| id.clone()).collect();
            ids.into_iter().filter_map(|id| sessions.remove(&id)).collect()
        };
        for session in removed {
            if let Some((_, control)) = session.live {
                let _ = control.send(Control::Close(4000, reason.to_string()));
            }
        }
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
                let secure = header(&request.headers, "x-forwarded-proto") == Some("https");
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
                tokio::spawn(async move { gateway.connect(id, socket).await });
            }),
        )
    }

    fn set_phase(&self, id: &str, phase: &str, message: Option<String>) {
        if let Some(session) = self.sessions().get_mut(id) {
            session.snapshot.insert("phase".into(), Value::String(phase.to_string()));
            session.snapshot.insert("message".into(), message.map_or(Value::Null, Value::String));
        }
    }

    /// The stream of one viewer: frames out while the viewer keeps up, input in.
    async fn connect(self: Arc<Self>, id: String, socket: EventSocket) {
        let Some(port) = self.port.get().cloned() else { return };
        let number = self.connections.fetch_add(1, Ordering::SeqCst) + 1;
        let (control_tx, mut control) = mpsc::unbounded_channel();
        {
            let mut sessions = self.sessions();
            let Some(session) = sessions.get_mut(&id) else {
                socket.sender.close(4000, "session_revoked");
                return;
            };
            if let Some((_, old)) = session.live.replace((number, control_tx)) {
                let _ = old.send(Control::Close(4409, "viewer replaced".into()));
            }
        }
        let sender = socket.sender.clone();
        let acked = Arc::new(AtomicU32::new(0));
        let frames = tokio::spawn(capture_loop(Arc::clone(&self), Arc::clone(&port), id.clone(), sender.clone(), Arc::clone(&acked)));
        let (jobs, queue) = mpsc::unbounded_channel();
        let inputs = tokio::spawn(input_worker(Arc::clone(&self), Arc::clone(&port), queue));
        let mut incoming = socket.incoming;
        let peer_closed = loop {
            tokio::select! {
                message = incoming.recv() => match message {
                    Some(SocketMessage::Text(text)) => {
                        if text.len() > MAX_INPUT_MESSAGE_BYTES {
                            continue;
                        }
                        let Ok(value) = serde_json::from_str::<Value>(&text) else { continue };
                        if value.get("type").and_then(Value::as_str) == Some("ack") {
                            if let Some(sequence) = value.get("sequence").and_then(Value::as_u64).and_then(|s| u32::try_from(s).ok()) {
                                acked.fetch_max(sequence, Ordering::SeqCst);
                            }
                            continue;
                        }
                        if let Some(input) = checked_input(&value) {
                            let _ = jobs.send(input);
                        }
                    }
                    Some(SocketMessage::Binary) => {}
                    None => break true,
                },
                command = control.recv() => match command {
                    Some(Control::Close(code, reason)) => {
                        sender.close(code, &reason);
                        break false;
                    }
                    None => break false,
                },
            }
        };
        frames.abort();
        inputs.abort();
        if peer_closed {
            let mut sessions = self.sessions();
            if let Some(session) = sessions.get_mut(&id)
                && session.live.as_ref().is_some_and(|(live, _)| *live == number)
            {
                session.live = None;
                session.snapshot.insert("phase".into(), Value::String("disconnecting".into()));
            }
        }
    }
}

/// Captures the display and sends each frame while the viewer acknowledges them.
async fn capture_loop(gateway: Arc<RemoteScreenGateway>, port: Arc<dyn ScreenPort>, id: String, sender: SocketSender, acked: Arc<AtomicU32>) {
    let mut sequence: u32 = 0;
    let mut waiting_since: Option<tokio::time::Instant> = None;
    let mut failures = 0u32;
    while sender.is_open() {
        let behind = sequence.saturating_sub(acked.load(Ordering::SeqCst));
        if behind >= MAX_FRAMES_IN_FLIGHT {
            let since = *waiting_since.get_or_insert_with(tokio::time::Instant::now);
            if since.elapsed() < ACK_PATIENCE {
                tokio::time::sleep(Duration::from_millis(20)).await;
                continue;
            }
        }
        waiting_since = None;
        let started = tokio::time::Instant::now();
        let Some(display) = gateway.display_id().await else {
            sender.close(1011, &text("error.remote.controlUnavailable"));
            return;
        };
        match port.capture(display, MAX_FRAME_WIDTH).await {
            Ok(frame) if frame.jpeg.len() + 12 <= MAX_SIGNAL_BYTES => {
                failures = 0;
                let next = sequence.wrapping_add(1).max(1);
                let Some(bytes) = encode_frame(next, &frame) else { continue };
                if !sender.send_binary(bytes) {
                    return;
                }
                if sequence == 0 {
                    gateway.set_phase(&id, "connected", Some(text("status.remote.controlConnected")));
                }
                sequence = next;
            }
            Ok(_) => tokio::time::sleep(Duration::from_millis(200)).await,
            Err(error) => {
                failures += 1;
                if !port.screen_allowed() || failures >= 5 {
                    let message = if port.screen_allowed() { error } else { text("error.remote.screenRecordingDenied") };
                    gateway.set_phase(&id, "error", Some(message.clone()));
                    let reason: String = message.chars().take(100).collect();
                    sender.close(1011, &reason);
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

/// The input of one viewer, one at a time; a pointer move waits while other input is queued (only the last is sent).
async fn input_worker(gateway: Arc<RemoteScreenGateway>, port: Arc<dyn ScreenPort>, mut queue: mpsc::UnboundedReceiver<Value>) {
    while let Some(first) = queue.recv().await {
        let mut batch = vec![first];
        while let Ok(next) = queue.try_recv() {
            batch.push(next);
        }
        let Some(display) = gateway.display_id().await else { continue };
        let mut held_move: Option<Value> = None;
        for input in batch {
            if input.get("action").and_then(Value::as_str) == Some("move") && input.get("type").and_then(Value::as_str) == Some("pointer") {
                held_move = Some(input);
                continue;
            }
            if let Some(moving) = held_move.take() {
                let _ = port.input(display.clone(), moving).await;
            }
            let _ = port.input(display.clone(), input).await;
        }
        if let Some(moving) = held_move {
            let _ = port.input(display, moving).await;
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
        self.close_where(|_, _| true, "session_revoked");
        Box::pin(std::future::ready(Ok(())))
    }
    fn revoke_member(&self, member_id: String) -> BoxFuture<'_, HostResult<()>> {
        self.close_where(|_, session| session.member_id == member_id, "session_revoked");
        Box::pin(std::future::ready(Ok(())))
    }
    fn revoke_team_session(&self, session_id: String) -> BoxFuture<'_, HostResult<()>> {
        self.close_where(|_, session| session.team_session_id == session_id, "session_revoked");
        Box::pin(std::future::ready(Ok(())))
    }
    fn recheck_screen_recording(&self) -> BoxFuture<'_, HostResult<()>> {
        Box::pin(std::future::ready(Ok(())))
    }
}

/// The viewer page of a session. The paths keep the `/v1/remote-screen` prefix written out, so a client's viewer proxy
/// can put its own prefix in front (`rewriteNamespace`). The page posts its state as the Moonlight viewer did
/// (`viewer-state` to the parent window and to the host).
fn viewer_page(id: &str) -> HttpResponse {
    let session_path = format!("{PREFIX}{id}");
    let html = VIEWER_HTML
        .replace("__SESSION_PATH__", &serde_json::to_string(&session_path).unwrap_or_default())
        .replace("__SESSION_ID__", &serde_json::to_string(id).unwrap_or_default());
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
</style></head>
<body><canvas class="video-stream" tabindex="0"></canvas><div id="status">Connecting…</div>
<script type="module">
const SESSION = __SESSION_PATH__;
const ID = __SESSION_ID__;
const canvas = document.querySelector("canvas");
const status = document.getElementById("status");
const context = canvas.getContext("2d");
const show = (text) => { status.textContent = text || ""; };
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
const send = (value) => { if (socket && socket.readyState === WebSocket.OPEN) socket.send(JSON.stringify(value)); };
const modifiers = (event) => (event.altKey ? 1 : 0) | (event.ctrlKey ? 2 : 0) | (event.metaKey ? 4 : 0) | (event.shiftKey ? 8 : 0);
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
const BUTTONS = ["left", "middle", "right"];
let moveFrame = 0;
let lastMove = null;
const pointer = (action, event, extra) => {
  const at = point(event);
  if (!at) return;
  send(Object.assign({ type: "pointer", action, x: at.x, y: at.y, button: BUTTONS[event.button] || "left", clickCount: Math.max(1, event.detail || 1), deltaX: 0, deltaY: 0, modifiers: modifiers(event) }, extra || {}));
};
canvas.addEventListener("pointerdown", (event) => { if (!event.isPrimary) return; canvas.focus(); canvas.setPointerCapture?.(event.pointerId); event.preventDefault(); pointer("down", event); });
canvas.addEventListener("pointerup", (event) => { if (!event.isPrimary) return; event.preventDefault(); pointer("up", event); });
canvas.addEventListener("pointermove", (event) => {
  if (!event.isPrimary) return;
  lastMove = event;
  if (moveFrame) return;
  moveFrame = requestAnimationFrame(() => { moveFrame = 0; if (lastMove) pointer("move", lastMove); });
});
canvas.addEventListener("wheel", (event) => { event.preventDefault(); const unit = event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? 400 : 1; pointer("wheel", event, { deltaX: event.deltaX * unit, deltaY: event.deltaY * unit }); }, { passive: false });
canvas.addEventListener("contextmenu", (event) => event.preventDefault());
const key = (action) => (event) => {
  if (event.isComposing) return;
  event.preventDefault();
  send({ type: "key", action, key: event.key, code: event.code || "", modifiers: modifiers(event) });
};
document.addEventListener("keydown", key("down"));
document.addEventListener("keyup", key("up"));
document.addEventListener("paste", (event) => { const text = event.clipboardData?.getData("text/plain"); if (text) { event.preventDefault(); send({ type: "text", text: text.slice(0, 2000) }); } });
const input = { sendText(text) { if (text) send({ type: "text", text: String(text).slice(0, 2000) }); }, onTouchCancel() {}, getLocalCursorState() { return null; } };
window.app = window.app || { stream: { getInput: () => input }, getStreamRect: () => canvas.getBoundingClientRect() };
const draw = async (data) => {
  const bytes = new Uint8Array(data);
  if (bytes.length <= 12 || bytes[0] !== 0x4f || bytes[1] !== 0x42 || bytes[2] !== 0x56 || bytes[3] !== 0x31) return;
  const view = new DataView(data, 0, 12);
  const sequence = view.getUint32(4);
  const width = view.getUint16(8);
  const height = view.getUint16(10);
  try {
    const image = await createImageBitmap(new Blob([bytes.subarray(12)], { type: "image/jpeg" }));
    if (canvas.width !== width || canvas.height !== height) { canvas.width = width; canvas.height = height; }
    context.drawImage(image, 0, 0, width, height);
    image.close?.();
  } catch {}
  send({ type: "ack", sequence });
  if (!connected) { connected = true; show(""); report("connected"); }
};
const open = () => {
  const url = new URL(SESSION + "/stream", location.href);
  url.protocol = url.protocol === "https:" ? "wss:" : "ws:";
  socket = new WebSocket(url);
  socket.binaryType = "arraybuffer";
  socket.onmessage = (event) => { if (event.data instanceof ArrayBuffer) void draw(event.data); };
  socket.onclose = (event) => {
    connected = false;
    show(event.reason && event.reason !== "viewer replaced" ? event.reason : "Disconnected");
    report("error", event.reason || undefined);
  };
};
report("connecting");
open();
</script></body></html>
"#;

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
        assert!(checked_input(&json!({"type": "pointer", "action": "down", "x": 0.5, "y": 1, "button": "left"})).is_some());
        assert!(checked_input(&json!({"type": "pointer", "action": "down", "x": 2, "y": 1})).is_none());
        assert!(checked_input(&json!({"type": "key", "action": "down", "key": "a", "code": "KeyA"})).is_some());
        assert!(checked_input(&json!({"type": "eval"})).is_none());
    }
}
