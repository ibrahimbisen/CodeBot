//! The front of the Team API host: `#handle` of `src/main/team-api-server.ts` up to the first route group, plus
//! `route-team.ts`. It answers the public routes (compatibility, identity, invitation preview, join, sign in), checks
//! the bearer token, and serves the member routes (me, presence, members, invitations, sessions, leave, sign out,
//! password). Every other request is `Unmatched`: the TypeScript host goes on with its own route groups.
//!
//! The handler is a pure function of the request, the `TeamStore` and the `HostConfig`; it never touches a socket.
//! `codebot-core` calls it through `team:host.request` and the TypeScript server draws the answer with its own `#json`
//! (which still applies the per peer views), so the response layering stays in one place.
//!
//! Things only the TS host knows travel with the request (`presence`) or come back as `Effect`s that TS applies after the
//! store change, in the order of the list: ending remote screen and browser sessions, refreshing presence.
//!
//! Body reading: a route that needs a body answers `NeedBody` while `request.body` is `None`; the caller reads the body
//! (limit 1 MiB) and calls again. A request that ends `Unmatched` therefore never had its body read, so the TS routes
//! after it can still read the stream.
//!
//! Left to TS on purpose: the account routes (`/v1/join/account`, `/v1/auth/account`: central tickets), the logo file
//! (`/v1/team/logo`), and the member, invitation and leave routes when TS has the control-plane callbacks
//! (`createInvite`, `updateMember`, `removeMember` in `HostConfig`).

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use serde_json::{Map, Value, json};

use crate::auth::{
    MSG_AUTHENTICATION_REQUIRED, MSG_REQUEST_TOO_LARGE, RATE_LIMIT_CAPACITY, RateLimiter, TeamRole, bearer_token,
    can_administer_server, rate_limit_source,
};
use crate::capabilities::{
    TEAM_APP_VERSION_HEADER, TEAM_PROTOCOL_V1, TEAM_PROTOCOL_V10, TEAM_PROTOCOL_VERSION_HEADER, registry,
};
use crate::error::HttpError;
use crate::store::{MemberSummary, SessionInfo, SharedTeamStore, StoreError, system_clock};
use crate::support::{self, HeaderValue};
use crate::webrtc_adapter::{HttpCodecOptions, team_http_codec};

/// `JSON_LIMIT`.
pub const JSON_LIMIT: usize = 1024 * 1024;
pub const IDENTIFIER_LIMIT: usize = 128;
pub const EMAIL_LIMIT: usize = 254;
const SEMANTIC_TAGS_CAPABILITY: &str = "installed-skills";
const AGENT_CREATE_MODEL_CAPABILITY: &str = "agent-create-model";

const MSG_ADMIN_REQUIRED: &str = "Administrator access is required.";
const MSG_JSON_REQUIRED: &str = "A valid JSON object is required.";
const MSG_CLIENT_UPDATE_REQUIRED: &str = "Update this CodeBot client before connecting to this host.";
const MSG_HOST_UPDATE_REQUIRED: &str = "Update CodeBot on the host before connecting.";
const MSG_LOGO_NOT_FOUND: &str = "Server logo not found.";
const MSG_UPDATE_REQUIRED: &str = "Update required.";
const MSG_OWNER_CANNOT_CHANGE: &str = "The owner account cannot be changed.";
const MSG_INVITE_SERVICE_UNAVAILABLE: &str = "Invitation service is unavailable.";

/// What the TS host decides from its options and passes in once (and again when it changes).
#[derive(Debug, Clone, Default)]
pub struct HostConfig {
    /// `options.appVersion`; without it the protocol header check is off.
    pub app_version: Option<String>,
    /// The capabilities this host serves after its own option checks (`#servedCapabilities` gates). `None` serves all.
    pub served_capabilities: Option<HashSet<String>>,
    /// `options.createInvite` is set: TS creates invitations (control plane), so Rust leaves `POST /v1/team/invites`.
    pub external_create_invite: bool,
    /// A host without the TS callback (a Rust only host) creates invitations itself, through the store.
    pub local_create_invite: bool,
    /// `options.updateMember` is set: TS changes members that are not the owner.
    pub external_update_member: bool,
    /// `options.removeMember` is set: TS removes members that are not the owner (also the leave route).
    pub external_remove_member: bool,
}

/// One request, as TS got it.
#[derive(Debug, Clone, Default)]
pub struct HostRequest {
    pub method: String,
    /// `request.url`: path and query.
    pub target: String,
    /// Header names in any case; repeated headers are joined with `, ` like Node does.
    pub headers: Vec<(String, String)>,
    /// `None` until the caller has read it.
    pub body: Option<Vec<u8>>,
    /// The body was larger than its route reads. `body` is then a text that the JSON routes refuse for its size, and no
    /// file.
    pub too_large: bool,
    /// `request.socket.remoteAddress`.
    pub remote_address: String,
    /// The `TeamPresenceSnapshot` of the TS host, needed by `GET /v1/team/presence` only.
    pub presence: Option<Value>,
    /// The member the TS host already authenticated (a stored session, not a remote one). With a session the request
    /// goes straight to the member routes: no protocol check, no public routes, no bearer lookup. The bearer token
    /// header is still read for `logout`.
    pub session: Option<crate::store::SessionInfo>,
    /// Without a session: stop after the public routes (`Unmatched` instead of 401), so TS does its own sign-in check.
    pub public_only: bool,
    /// `#rateLimitSource(request)` as the TS host computed it (it knows the WebRTC sessions, which live in its memory).
    /// Without it the source comes from the headers and the store here.
    pub rate_limit_source: Option<String>,
}

/// True when answering the request reads or writes the team data, so the caller has to pass it (`NeedState`).
/// `session` is set for a request TS authenticated; `pathname` is the URL path.
pub fn needs_state(method: &str, target: &str, with_session: bool) -> bool {
    let Some((pathname, _)) = split_target(target) else { return false };
    let path = pathname.as_str();
    if !with_session {
        return matches!(
            (method, path),
            ("GET", "/v1/identity") | ("POST", "/v1/invitations/preview" | "/v1/join" | "/v1/auth/login")
        );
    }
    let one = |prefix: &str| path.strip_prefix(prefix).is_some_and(|rest| !rest.is_empty() && !rest.contains('/'));
    match method {
        "GET" => matches!(
            path,
            "/v1/me"
                | "/v1/team/presence"
                | "/v1/events"
                | "/v1/host/remote-mac"
                | "/v1/host/remote-desktop-access"
                | "/v1/team/members"
                | "/v1/team/invites"
                | "/v1/team/sessions"
        ),
        "POST" => matches!(path, "/v1/team/leave" | "/v1/auth/logout" | "/v1/auth/password" | "/v1/team/invites"),
        "PATCH" => one("/v1/team/members/"),
        "DELETE" => one("/v1/team/members/") || one("/v1/team/invites/") || one("/v1/team/sessions/"),
        _ => false,
    }
}

/// Work for TS after the answer is ready (the store change is already saved).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    RefreshPresence,
    RevokeRemoteScreenMember {
        member_id: String,
    },
    RevokeRemoteScreenSession {
        session_id: String,
    },
    ReleaseBrowserControlMember {
        member_id: String,
    },
    ReleaseBrowserControlSession {
        session_id: String,
    },
    RevokeBrowserViewSession {
        session_id: String,
    },
    /// `options.onSessionRevoked`.
    SessionRevoked {
        session_id: String,
    },
    /// `store.closeRemoteSession(id)` in the TS store: a WebRTC session lives in TS memory, so a revoke that Rust
    /// answered must close it there too (TS `revokeSession` does).
    CloseRemoteSession {
        session_id: String,
    },
}

impl Effect {
    pub fn to_value(&self) -> Value {
        match self {
            Self::RefreshPresence => json!({ "kind": "refreshPresence" }),
            Self::RevokeRemoteScreenMember { member_id } => {
                json!({ "kind": "revokeRemoteScreenMember", "memberId": member_id })
            }
            Self::RevokeRemoteScreenSession { session_id } => {
                json!({ "kind": "revokeRemoteScreenSession", "sessionId": session_id })
            }
            Self::ReleaseBrowserControlMember { member_id } => {
                json!({ "kind": "releaseBrowserControlMember", "memberId": member_id })
            }
            Self::ReleaseBrowserControlSession { session_id } => {
                json!({ "kind": "releaseBrowserControlSession", "sessionId": session_id })
            }
            Self::RevokeBrowserViewSession { session_id } => {
                json!({ "kind": "revokeBrowserViewSession", "sessionId": session_id })
            }
            Self::SessionRevoked { session_id } => json!({ "kind": "sessionRevoked", "sessionId": session_id }),
            Self::CloseRemoteSession { session_id } => {
                json!({ "kind": "closeRemoteSession", "sessionId": session_id })
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// `#json(status, value)`.
    Json { status: u16, value: Value, effects: Vec<Effect> },
    /// `empty(status)`.
    Empty { status: u16, effects: Vec<Effect> },
    /// The route needs the body: read it and call again.
    NeedBody,
    /// The route needs the team data: pass it and call again (`needs_state`).
    NeedState,
    /// Not served here: TS goes on.
    Unmatched,
}

impl Outcome {
    pub fn to_value(&self) -> Value {
        let effects = |list: &[Effect]| Value::Array(list.iter().map(Effect::to_value).collect());
        match self {
            Self::Json { status, value, effects: list } => {
                json!({ "kind": "json", "status": status, "value": value, "effects": effects(list) })
            }
            Self::Empty { status, effects: list } => {
                json!({ "kind": "empty", "status": status, "effects": effects(list) })
            }
            Self::NeedBody => json!({ "kind": "needBody" }),
            Self::NeedState => json!({ "kind": "needState" }),
            Self::Unmatched => json!({ "kind": "unmatched" }),
        }
    }
}

fn json_out(status: u16, value: Value) -> Outcome {
    Outcome::Json { status, value, effects: Vec::new() }
}

fn error_out(error: &HttpError) -> Outcome {
    json_out(error.status, json!({ "error": error.message }))
}

fn bad_request(error: StoreError) -> HttpError {
    // `TeamStoreError` is an expected error: status 400 with its text.
    HttpError::new(400, error.0)
}

type Handled = Result<Outcome, HttpError>;

pub struct TeamHost {
    store: SharedTeamStore,
    config: Mutex<HostConfig>,
    limiter: Arc<Mutex<RateLimiter>>,
    clock: Box<dyn Fn() -> i64 + Send + Sync>,
}

impl TeamHost {
    pub fn new(store: SharedTeamStore, config: HostConfig) -> Self {
        Self::with_clock(store, config, system_clock)
    }

    pub fn with_clock(
        store: SharedTeamStore,
        config: HostConfig,
        clock: impl Fn() -> i64 + Send + Sync + 'static,
    ) -> Self {
        Self::with_limiter(store, config, Arc::new(Mutex::new(RateLimiter::new(RATE_LIMIT_CAPACITY))), clock)
    }

    /// A host that shares its sign-in rate limiter with others (the stateless service builds one host per request).
    pub fn with_limiter(
        store: SharedTeamStore,
        config: HostConfig,
        limiter: Arc<Mutex<RateLimiter>>,
        clock: impl Fn() -> i64 + Send + Sync + 'static,
    ) -> Self {
        Self { store, config: Mutex::new(config), limiter, clock: Box::new(clock) }
    }

    pub fn store(&self) -> &SharedTeamStore {
        &self.store
    }

    pub fn set_config(&self, config: HostConfig) {
        *self.config.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = config;
    }

    fn config(&self) -> HostConfig {
        self.config.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
    }

    /// `#protocolSupport(protocol)`.
    pub fn protocol_support(&self, protocol: Option<i64>) -> Value {
        let config = self.config();
        let reg = registry();
        let visible = reg.visible_to_protocol(&reg.current(), protocol.unwrap_or(i64::from(TEAM_PROTOCOL_V1)));
        let expanded = protocol.is_some_and(|p| p >= 7);
        let served: Vec<String> = visible
            .into_iter()
            .filter(|capability| config.served_capabilities.as_ref().is_none_or(|set| set.contains(capability)))
            .filter(|capability| expanded || !reg.legacy(std::slice::from_ref(capability)).is_empty())
            .collect();
        let mut support = json!({
            "appVersion": config.app_version.clone().unwrap_or_else(|| "0.0.0".to_string()),
            "protocol": { "minimum": TEAM_PROTOCOL_V1, "maximum": TEAM_PROTOCOL_V10 },
            "capabilities": served,
        });
        if protocol.is_some_and(|p| p >= i64::from(TEAM_PROTOCOL_V10)) {
            let lists = support::encode_capabilities_v10(&served);
            support["capabilities"] = json!(lists.capabilities);
            support["absent"] = json!(lists.absent);
        }
        support
    }

    /// `#protocolIssue`: a 426 or 400 answer for a peer with missing or bad protocol headers.
    fn protocol_issue(&self, request: &HostRequest) -> Option<(u16, Value)> {
        let config = self.config();
        config.app_version.as_ref()?;
        let header = |name: &str| first_header_value(&request.headers, name);
        let raw_protocol = header(TEAM_PROTOCOL_VERSION_HEADER).filter(|text| !text.is_empty());
        let client_app_version = header(TEAM_APP_VERSION_HEADER).filter(|text| !text.is_empty());
        let host = self.protocol_support(None);
        let (Some(raw_protocol), Some(client_app_version)) = (raw_protocol, client_app_version) else {
            return Some((
                426,
                json!({ "error": MSG_CLIENT_UPDATE_REQUIRED, "code": "client_update_required", "host": host }),
            ));
        };
        let protocol = crate::js::number_from_text(&raw_protocol).filter(|n| crate::js::is_safe_integer(*n));
        let invalid =
            || (400, json!({ "error": "Invalid Team API protocol headers.", "code": "protocol_error", "host": host }));
        let Some(protocol) = protocol.map(|n| n as i64) else { return Some(invalid()) };
        if !(1..=65_535).contains(&protocol) || crate::js::utf16_len(&client_app_version) > 64 {
            return Some(invalid());
        }
        let lookup = header_lookup(&request.headers);
        if protocol == i64::from(TEAM_PROTOCOL_V10) && support::request_capability_lists_v10(&lookup).is_none() {
            return Some(invalid());
        }
        if (i64::from(TEAM_PROTOCOL_V1)..=i64::from(TEAM_PROTOCOL_V10)).contains(&protocol) {
            return None;
        }
        let older = protocol < i64::from(TEAM_PROTOCOL_V1);
        Some((
            426,
            json!({
                "error": if older { MSG_CLIENT_UPDATE_REQUIRED } else { MSG_HOST_UPDATE_REQUIRED },
                "code": if older { "client_update_required" } else { "host_update_required" },
                "host": host,
                "client": { "appVersion": client_app_version, "protocol": protocol },
            }),
        ))
    }

    /// The whole front of `#handle`. Errors become the JSON answer of the TS catch block.
    pub fn handle(&self, request: &HostRequest) -> Outcome {
        match self.route(request) {
            Ok(outcome) => outcome,
            Err(error) => error_out(&error),
        }
    }

    fn route(&self, request: &HostRequest) -> Handled {
        let Some((pathname, query)) = split_target(&request.target) else {
            return Ok(Outcome::Unmatched);
        };
        let method = request.method.as_str();
        let lookup = header_lookup(&request.headers);
        let protocol = support::request_protocol(&lookup);
        if let Some(session) = &request.session {
            let token =
                bearer_token(first_header_value(&request.headers, "authorization").as_deref()).unwrap_or_default();
            return self.route_team(request, &pathname, &query, protocol, &token, session);
        }
        if method == "GET" && pathname == "/v1/compatibility" {
            return Ok(json_out(200, self.protocol_support(Some(protocol))));
        }
        if let Some((status, body)) = self.protocol_issue(request) {
            return Ok(json_out(status, body));
        }
        let store = &self.store;
        match (method, pathname.as_str()) {
            ("GET", "/v1/identity") => {
                let challenge = query.iter().find(|(key, _)| key == "challenge").map(|(_, value)| value.as_str());
                let guard = store.lock();
                let value = match challenge.filter(|text| !text.is_empty()) {
                    Some(challenge) => guard.identity_proof(challenge).map_or(Value::Null, |proof| json!(proof)),
                    None => guard.identity().map_or(Value::Null, |identity| json!(identity)),
                };
                return Ok(json_out(200, value));
            }
            ("POST", "/v1/invitations/preview") => {
                let Some(body) = self.read_json(request, &pathname, protocol)? else { return Ok(Outcome::NeedBody) };
                let token = string_field(&body, "inviteToken", false, IDENTIFIER_LIMIT)?;
                let preview = store.lock().preview_invite(&token).map_err(bad_request)?;
                return Ok(json_out(200, json!(preview)));
            }
            ("POST", "/v1/join") => {
                let Some(body) = self.read_json(request, &pathname, protocol)? else { return Ok(Outcome::NeedBody) };
                let username = string_field(&body, "username", false, 64)?;
                self.check_rate(request, &username)?;
                let token = string_field(&body, "inviteToken", false, IDENTIFIER_LIMIT)?;
                let password = string_field(&body, "password", false, 256)?;
                let joined = store.lock().accept_invite(&token, &username, &password).map_err(bad_request)?;
                return Ok(json_out(201, json!(joined)));
            }
            ("POST", "/v1/auth/login") => {
                let Some(body) = self.read_json(request, &pathname, protocol)? else { return Ok(Outcome::NeedBody) };
                let username = string_field(&body, "username", false, 64)?;
                self.check_rate(request, &username)?;
                let password = string_field(&body, "password", false, 256)?;
                let signed_in = store.lock().login(&username, &password).map_err(bad_request)?;
                return Ok(json_out(200, json!(signed_in)));
            }
            // Central account tickets belong to the control plane client in TS.
            ("POST", "/v1/join/account" | "/v1/auth/account") => return Ok(Outcome::Unmatched),
            _ => {}
        }
        if request.public_only {
            return Ok(Outcome::Unmatched);
        }
        // Everything below needs a signed-in member.
        let token = bearer_token(first_header_value(&request.headers, "authorization").as_deref());
        let session = token.as_deref().and_then(|token| store.lock().authenticate_session(token));
        let (Some(token), Some(session)) = (token, session) else {
            return Err(HttpError::new(401, MSG_AUTHENTICATION_REQUIRED));
        };
        self.route_team(request, &pathname, &query, protocol, &token, &session)
    }

    /// `routeTeam` of `route-team.ts`.
    fn route_team(
        &self,
        request: &HostRequest,
        pathname: &str,
        query: &[(String, String)],
        protocol: i64,
        token: &str,
        session: &SessionInfo,
    ) -> Handled {
        let method = request.method.as_str();
        let member = &session.member;
        let config = self.config();
        let store = &self.store;
        let member_json = || json!(member);
        let refresh = Effect::RefreshPresence;
        // `hostChanges`: a member that is not the owner (the control plane changes those when TS has the callback).
        let host_changes = |member_id: &str| {
            store
                .lock()
                .list_members()
                .is_ok_and(|members| members.iter().any(|m| m.id == member_id && m.role != TeamRole::Owner))
        };
        // `removeMember`: the effects of removing a member through the store.
        let remove = |member_id: &str| -> Result<Vec<Effect>, HttpError> {
            store.lock().remove_member(member_id).map_err(bad_request)?;
            Ok(vec![
                Effect::RevokeRemoteScreenMember { member_id: member_id.to_string() },
                Effect::ReleaseBrowserControlMember { member_id: member_id.to_string() },
                Effect::RefreshPresence,
            ])
        };

        if method == "POST" && pathname == "/v1/team/leave" {
            if config.external_remove_member && host_changes(&member.id) {
                return Ok(Outcome::Unmatched);
            }
            return Ok(Outcome::Empty { status: 204, effects: remove(&member.id)? });
        }
        if method == "POST" && pathname == "/v1/auth/logout" {
            store.lock().logout(token).map_err(bad_request)?;
            let id = session.session_id.clone();
            return Ok(Outcome::Empty {
                status: 204,
                effects: vec![
                    Effect::RevokeRemoteScreenSession { session_id: id.clone() },
                    Effect::ReleaseBrowserControlSession { session_id: id.clone() },
                    Effect::RevokeBrowserViewSession { session_id: id },
                    refresh,
                ],
            });
        }
        if method == "POST" && pathname == "/v1/auth/password" {
            let Some(body) = self.read_json(request, pathname, protocol)? else { return Ok(Outcome::NeedBody) };
            let current = string_field(&body, "currentPassword", false, 256)?;
            let next = string_field(&body, "newPassword", false, 256)?;
            store.lock().change_password(&member.id, &current, &next).map_err(bad_request)?;
            return Ok(Outcome::Empty {
                status: 204,
                effects: vec![
                    Effect::RevokeRemoteScreenMember { member_id: member.id.clone() },
                    Effect::ReleaseBrowserControlMember { member_id: member.id.clone() },
                    refresh,
                ],
            });
        }
        if method == "GET" && pathname == "/v1/me" {
            return Ok(json_out(200, member_json()));
        }
        if method == "GET" && pathname == "/v1/team/presence" {
            return match &request.presence {
                Some(snapshot) => Ok(json_out(200, snapshot.clone())),
                // Presence lives in the TS host: it has to send the snapshot with the request.
                None => Ok(Outcome::Unmatched),
            };
        }
        if method == "GET" && pathname == "/v1/team/logo" {
            let _ = (query, MSG_LOGO_NOT_FOUND);
            return Ok(Outcome::Unmatched);
        }
        if method == "GET" && pathname == "/v1/events" {
            return Ok(json_out(426, json!({ "error": "Use WebSocket for remote events." })));
        }
        if method == "GET" && (pathname == "/v1/host/remote-mac" || pathname == "/v1/host/remote-desktop-access") {
            return Ok(json_out(426, json!({ "error": MSG_UPDATE_REQUIRED, "code": "protocol_mismatch" })));
        }
        if method == "GET" && pathname == "/v1/team/members" {
            require_admin(member)?;
            let members = store.lock().list_members().map_err(bad_request)?;
            return Ok(json_out(200, json!(members)));
        }
        if let Some(raw) =
            pathname.strip_prefix("/v1/team/members/").filter(|rest| !rest.is_empty() && !rest.contains('/'))
        {
            if method == "PATCH" {
                require_admin(member)?;
                // The control plane changes members that are not the owner. TS reads the body itself then, so this
                // answer comes before the body is read (a stream can be read once).
                let delegated = config.external_update_member
                    && path_identifier(raw, "memberId").is_ok_and(|member_id| host_changes(&member_id));
                if delegated {
                    return Ok(Outcome::Unmatched);
                }
                let Some(body) = self.read_json(request, pathname, protocol)? else { return Ok(Outcome::NeedBody) };
                let role = match body.get("role") {
                    None => None,
                    Some(Value::String(text)) if text == "admin" => Some(TeamRole::Admin),
                    Some(Value::String(text)) if text == "member" => Some(TeamRole::Member),
                    Some(_) => return Err(HttpError::new(400, "Invalid role.")),
                };
                let disabled = match body.get("disabled") {
                    None => None,
                    Some(Value::Bool(flag)) => Some(*flag),
                    Some(_) => return Err(HttpError::new(400, "disabled must be a boolean.")),
                };
                let member_id = path_identifier(raw, "memberId")?;
                let updated = store.lock().update_member(&member_id, role, disabled).map_err(bad_request)?;
                let mut effects = Vec::new();
                if updated.disabled {
                    effects.push(Effect::RevokeRemoteScreenMember { member_id: updated.id.clone() });
                    effects.push(Effect::ReleaseBrowserControlMember { member_id: updated.id.clone() });
                }
                effects.push(refresh);
                return Ok(Outcome::Json { status: 200, value: json!(updated), effects });
            }
            if method == "DELETE" {
                require_admin(member)?;
                let member_id = path_identifier(raw, "memberId")?;
                if config.external_remove_member && host_changes(&member_id) {
                    return Ok(Outcome::Unmatched);
                }
                return Ok(Outcome::Empty { status: 204, effects: remove(&member_id)? });
            }
        }
        if method == "POST" && pathname == "/v1/team/invites" {
            require_admin(member)?;
            // TS creates the invitation through the control plane and reads the body itself.
            if config.external_create_invite {
                return Ok(Outcome::Unmatched);
            }
            let Some(body) = self.read_json(request, pathname, protocol)? else { return Ok(Outcome::NeedBody) };
            let role = string_field(&body, "role", false, IDENTIFIER_LIMIT)?;
            let role = match role.as_str() {
                "admin" => TeamRole::Admin,
                "member" => TeamRole::Member,
                _ => return Err(HttpError::new(400, "Invalid role.")),
            };
            let email = nullable_string(&body, "email", EMAIL_LIMIT)?;
            let permanent = match body.get("permanent") {
                None => false,
                Some(Value::Bool(flag)) => *flag,
                Some(_) => return Err(HttpError::new(400, "Invalid invitation.")),
            };
            // Without `options.createInvite` the TS host answers 503; a host with the local switch creates it in the store.
            if !config.local_create_invite {
                return Err(HttpError::new(503, MSG_INVITE_SERVICE_UNAVAILABLE));
            }
            let created = store.lock().create_invite(role, email.as_deref(), permanent).map_err(bad_request)?;
            return Ok(json_out(201, json!(created)));
        }
        if method == "GET" && pathname == "/v1/team/invites" {
            require_admin(member)?;
            let invites = store.lock().list_invites().map_err(bad_request)?;
            return Ok(json_out(200, json!(invites)));
        }
        if method == "DELETE"
            && let Some(raw) =
                pathname.strip_prefix("/v1/team/invites/").filter(|rest| !rest.is_empty() && !rest.contains('/'))
        {
            require_admin(member)?;
            let invite_id = path_identifier(raw, "inviteId")?;
            store.lock().revoke_invite(&invite_id).map_err(bad_request)?;
            return Ok(Outcome::Empty { status: 204, effects: Vec::new() });
        }
        if method == "GET" && pathname == "/v1/team/sessions" {
            require_admin(member)?;
            let sessions = store.lock().list_sessions().map_err(bad_request)?;
            return Ok(json_out(200, json!(sessions)));
        }
        if method == "DELETE"
            && let Some(raw) =
                pathname.strip_prefix("/v1/team/sessions/").filter(|rest| !rest.is_empty() && !rest.contains('/'))
        {
            require_admin(member)?;
            let revoked = path_identifier(raw, "sessionId")?;
            let mut guard = store.lock();
            let target = guard.list_sessions().map_err(bad_request)?.into_iter().find(|session| session.id == revoked);
            let target_member = target.as_ref().and_then(|session| {
                guard.list_members().ok()?.into_iter().find(|candidate| candidate.id == session.member_id)
            });
            if member.role != TeamRole::Owner
                && target_member.is_some_and(|candidate| candidate.role == TeamRole::Owner)
            {
                return Err(HttpError::new(400, MSG_OWNER_CANNOT_CHANGE));
            }
            guard.revoke_session(&revoked).map_err(bad_request)?;
            drop(guard);
            return Ok(Outcome::Empty {
                status: 204,
                effects: vec![
                    // First, so the token stops working before the slower effects run.
                    Effect::CloseRemoteSession { session_id: revoked.clone() },
                    Effect::SessionRevoked { session_id: revoked.clone() },
                    Effect::RevokeRemoteScreenSession { session_id: revoked.clone() },
                    Effect::ReleaseBrowserControlSession { session_id: revoked.clone() },
                    Effect::RevokeBrowserViewSession { session_id: revoked },
                    refresh,
                ],
            });
        }
        Ok(Outcome::Unmatched)
    }

    /// `#checkRate(request, username)`.
    /// `#checkRate(request, username)`: the sign-in rate limit of the request's source and the user name.
    pub fn check_rate(&self, request: &HostRequest, username: &str) -> Result<(), HttpError> {
        if let Some(source) = &request.rate_limit_source {
            return self.limiter.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).check(
                source,
                username,
                (self.clock)(),
            );
        }
        let webrtc = first_header_value(&request.headers, "x-codebot-webrtc-session");
        let token = bearer_token(first_header_value(&request.headers, "authorization").as_deref());
        let authenticated = token.as_deref().and_then(|token| self.store.lock().authenticate_session(token));
        let address = if request.remote_address.is_empty() { "local" } else { request.remote_address.as_str() };
        let source =
            rate_limit_source(address, webrtc.as_deref(), authenticated.as_ref().map(|info| info.session_id.as_str()));
        self.limiter.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).check(&source, username, (self.clock)())
    }

    /// `readJson`: the body through the side codec or the HTTP codec of the peer's protocol. `None` while the body is unread.
    /// `readJson(request)` for a route of the caller (the body must be set: `None` means unread).
    pub fn read_json(
        &self,
        request: &HostRequest,
        pathname: &str,
        protocol: i64,
    ) -> Result<Option<Map<String, Value>>, HttpError> {
        let Some(bytes) = &request.body else { return Ok(None) };
        if bytes.len() > JSON_LIMIT {
            return Err(HttpError::new(413, MSG_REQUEST_TOO_LARGE));
        }
        let invalid = || HttpError::new(400, MSG_JSON_REQUIRED);
        // `JSON.parse(body.toString("utf8"))`: bytes that are not UTF-8 read as U+FFFD, and a lone surrogate escape
        // (what `JSON.stringify` writes for text cut inside an emoji) parses, as U+FFFD (the nearest Rust string).
        let value: Value = codebot_line_json::parse_value(bytes).map_err(|_| invalid())?;
        let capabilities = support::request_capabilities(header_lookup(&request.headers));
        let has = |name: &str| capabilities.iter().any(|capability| capability == name);
        let decoded = if let Some(side) = crate::side::team_side_route_codec(&request.target) {
            let options = crate::side::SideOptions {
                channel_isolation: has("channel-isolation-v1"),
                channel_picture: has("channel-picture-v1"),
                channel_browser: has("channel-browser-v1"),
                provider_many_accounts: has("provider-many-accounts-v1"),
                group_chat: has("group-chat-v1"),
                ..Default::default()
            };
            side.request(&request.target, &value, &options).map_err(|_| invalid())?
        } else {
            let options = HttpCodecOptions {
                agent_create_model: has(AGENT_CREATE_MODEL_CAPABILITY),
                response: crate::v4_adapter::ResponseOptions {
                    preserve_semantic_tags: has(SEMANTIC_TAGS_CAPABILITY),
                    ..Default::default()
                },
            };
            team_http_codec(Some(protocol))
                .decode_request(&request.method, &request.target, &value, &options)
                .map_err(|_| invalid())?
        };
        let _ = pathname;
        match decoded {
            Value::Object(map) => Ok(Some(map)),
            _ => Err(invalid()),
        }
    }
}

pub fn require_admin(member: &MemberSummary) -> Result<(), HttpError> {
    if can_administer_server(Some(member.role)) { Ok(()) } else { Err(HttpError::new(403, MSG_ADMIN_REQUIRED)) }
}

/// `stringField(value, field, allowEmpty, maxLength)`.
pub fn string_field(
    body: &Map<String, Value>,
    field: &str,
    allow_empty: bool,
    max_length: usize,
) -> Result<String, HttpError> {
    let item = body.get(field).and_then(Value::as_str);
    let Some(item) = item.filter(|text| allow_empty || !crate::js::js_trim(text).is_empty()) else {
        return Err(HttpError::new(400, format!("{field} is required.")));
    };
    if crate::js::utf16_len(item) > max_length {
        return Err(HttpError::new(400, format!("{field} is too long.")));
    }
    Ok(item.to_string())
}

/// `nullableString`.
pub fn nullable_string(body: &Map<String, Value>, field: &str, max_length: usize) -> Result<Option<String>, HttpError> {
    match body.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) if text.is_empty() => Ok(None),
        Some(Value::String(text)) => {
            if crate::js::utf16_len(text) > max_length {
                return Err(HttpError::new(400, format!("{field} is too long.")));
            }
            Ok(Some(text.clone()))
        }
        Some(_) => Err(HttpError::new(400, format!("{field} must be a string."))),
    }
}

/// `decodeURIComponent`: `None` for a malformed escape or bytes that are not UTF-8.
pub fn decode_uri_component(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = bytes.get(index + 1..index + 3)?;
            let high = (hex[0] as char).to_digit(16)?;
            let low = (hex[1] as char).to_digit(16)?;
            out.push((high * 16 + low) as u8);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// `pathIdentifier`.
pub fn path_identifier(raw: &str, field: &str) -> Result<String, HttpError> {
    let invalid = || HttpError::new(400, format!("{field} is invalid."));
    let decoded = decode_uri_component(raw).ok_or_else(invalid)?;
    if decoded.is_empty() || crate::js::utf16_len(&decoded) > IDENTIFIER_LIMIT {
        return Err(invalid());
    }
    Ok(decoded)
}

/// `firstHeaderValue`: the first of the comma separated values, trimmed.
pub fn first_header_value(headers: &[(String, String)], name: &str) -> Option<String> {
    let value = headers.iter().find(|(key, _)| key.eq_ignore_ascii_case(name))?.1.as_str();
    value.split(',').next().map(|first| crate::js::js_trim(first).to_string())
}

pub fn header_lookup(headers: &[(String, String)]) -> impl Fn(&str) -> Option<HeaderValue> + '_ {
    move |name| {
        let values: Vec<&str> =
            headers.iter().filter(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str()).collect();
        if values.is_empty() { None } else { Some(HeaderValue::One(values.join(", "))) }
    }
}

/// `new URL(target, "http://127.0.0.1")`: the path name (still percent encoded) and the decoded query pairs.
pub fn split_target(target: &str) -> Option<(String, Vec<(String, String)>)> {
    let base = url::Url::parse("http://127.0.0.1").ok()?;
    let url = base.join(if target.is_empty() { "/" } else { target }).ok()?;
    let query = url.query_pairs().map(|(key, value)| (key.into_owned(), value.into_owned())).collect();
    Some((url.path().to_string(), query))
}
