//! The stateful `team:host.*` and `team:store.*` methods: one `TeamService` that owns the `TeamStore` and the
//! `TeamHost`. `codebot-core` creates one service and registers every name of `METHODS` with `TeamService::call`
//! (see `69bec9a41:docs/rust-migration/status/team-workflows-final.md` for the snippet). The pure codec methods stay in
//! `dispatch::call` (no state).
//!
//! `call` blocks (scrypt takes about 100 ms, the store writes a file), so the caller runs it in `spawn_blocking`.
//!
//! Nothing here opens a socket. TS stays the HTTP server and WebSocket host: for a request it calls `team:host.request`,
//! and when the answer is `unmatched` it goes on with its own routes (`host.rs` has the contract).

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};

use crate::auth::{RATE_LIMIT_CAPACITY, RateLimiter, TeamRole};
use crate::dispatch::CallError;
use crate::host::{HostConfig, HostRequest, Outcome, TeamHost};
use crate::store::{
    MemberSummary, MemoryIo, RemoteSessionInput, RemoteSessionSeed, SessionInfo, SharedTeamStore, StoreError, TeamStore,
    system_clock,
};

pub const METHODS: &[&str] = &[
    "team:host.open",
    "team:host.close",
    "team:host.config",
    "team:host.request",
    "team:host.handle",
    "team:store.state",
    "team:store.identity",
    "team:store.identityProof",
    "team:store.signRemoteAuthentication",
    "team:store.configure",
    "team:store.setEnabledOnLaunch",
    "team:store.updateIdentity",
    "team:store.ownerEmail",
    "team:store.ownerMemberId",
    "team:store.listMembers",
    "team:store.listStoredMembers",
    "team:store.getMember",
    "team:store.listInvites",
    "team:store.listSessions",
    "team:store.createInvite",
    "team:store.previewInvite",
    "team:store.acceptInvite",
    "team:store.login",
    "team:store.authenticate",
    "team:store.authenticateSession",
    "team:store.logout",
    "team:store.changePassword",
    "team:store.updateMember",
    "team:store.removeMember",
    "team:store.revokeSession",
    "team:store.revokeInvite",
    "team:store.openRemoteSession",
    "team:store.closeRemoteSession",
    "team:store.isStoredOwnerSession",
];

const NOT_OPEN: &str = "The team store is not open.";

struct Open {
    store: SharedTeamStore,
    host: Arc<TeamHost>,
}

/// The sign-in limiter lives in the service, so the stateless `team:host.handle` keeps its counts between requests.
pub struct TeamService {
    open: Mutex<Option<Open>>,
    config: Mutex<HostConfig>,
    limiter: Arc<Mutex<RateLimiter>>,
}

impl Default for TeamService {
    fn default() -> Self {
        Self {
            open: Mutex::new(None),
            config: Mutex::new(HostConfig::default()),
            limiter: Arc::new(Mutex::new(RateLimiter::new(RATE_LIMIT_CAPACITY))),
        }
    }
}

fn bad(message: impl Into<String>) -> CallError {
    CallError { code: -32602, message: message.into() }
}

fn failed(error: StoreError) -> CallError {
    CallError { code: 1, message: error.0 }
}

fn text<'a>(params: &'a Value, key: &str) -> Result<&'a str, CallError> {
    params.get(key).and_then(Value::as_str).ok_or_else(|| bad(format!("{key} must be text")))
}

fn optional_text<'a>(params: &'a Value, key: &str) -> Result<Option<&'a str>, CallError> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value)),
        Some(_) => Err(bad(format!("{key} must be text"))),
    }
}

fn flag(params: &Value, key: &str) -> Result<Option<bool>, CallError> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(_) => Err(bad(format!("{key} must be true or false"))),
    }
}

fn role(value: &str) -> Result<TeamRole, CallError> {
    match value {
        "owner" => Ok(TeamRole::Owner),
        "admin" => Ok(TeamRole::Admin),
        "member" => Ok(TeamRole::Member),
        other => Err(bad(format!("unknown role {other}"))),
    }
}

fn config_of(params: &Value) -> Result<HostConfig, CallError> {
    let served = match params.get("servedCapabilities") {
        None | Some(Value::Null) => None,
        Some(Value::Array(items)) => Some(
            items
                .iter()
                .map(|item| {
                    item.as_str().map(str::to_string).ok_or_else(|| bad("servedCapabilities must be a list of text"))
                })
                .collect::<Result<_, _>>()?,
        ),
        Some(_) => return Err(bad("servedCapabilities must be a list of text")),
    };
    Ok(HostConfig {
        app_version: optional_text(params, "appVersion")?.filter(|text| !text.is_empty()).map(str::to_string),
        served_capabilities: served,
        external_create_invite: flag(params, "externalCreateInvite")?.unwrap_or(false),
        local_create_invite: flag(params, "localCreateInvite")?.unwrap_or(false),
        external_update_member: flag(params, "externalUpdateMember")?.unwrap_or(false),
        external_remove_member: flag(params, "externalRemoveMember")?.unwrap_or(false),
    })
}

/// `headers` is a list of `[name, value]` pairs or an object of name to text (Node's `request.headers`; a list value
/// is joined with `, `).
fn headers_of(value: Option<&Value>) -> Result<Vec<(String, String)>, CallError> {
    let invalid = || bad("headers must be pairs or an object of text");
    match value {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Object(map)) => map
            .iter()
            .map(|(name, value)| match value {
                Value::String(text) => Ok((name.clone(), text.clone())),
                Value::Array(items) => {
                    let parts: Option<Vec<&str>> = items.iter().map(Value::as_str).collect();
                    parts.map(|parts| (name.clone(), parts.join(", "))).ok_or_else(invalid)
                }
                _ => Err(invalid()),
            })
            .collect(),
        Some(Value::Array(pairs)) => pairs
            .iter()
            .map(|pair| match pair.as_array().map(Vec::as_slice) {
                Some([Value::String(name), Value::String(text)]) => Ok((name.clone(), text.clone())),
                _ => Err(invalid()),
            })
            .collect(),
        Some(_) => Err(invalid()),
    }
}

fn request_of(params: &Value) -> Result<HostRequest, CallError> {
    let body = if let Some(Value::String(text)) = params.get("bodyBase64") {
        Some(STANDARD.decode(text).map_err(|error| bad(error.to_string()))?)
    } else {
        optional_text(params, "body")?.map(|text| text.as_bytes().to_vec())
    };
    Ok(HostRequest {
        method: text(params, "method")?.to_string(),
        target: text(params, "target")?.to_string(),
        headers: headers_of(params.get("headers"))?,
        body,
        too_large: false,
        remote_address: optional_text(params, "remoteAddress")?.unwrap_or_default().to_string(),
        presence: params.get("presence").filter(|value| !value.is_null()).cloned(),
        session: None,
        public_only: false,
        rate_limit_source: optional_text(params, "rateLimitSource")?.map(str::to_string),
    })
}

/// `remoteSessions`: the live WebRTC sessions of the TS store (`remoteSessionSnapshot()`).
fn remote_sessions_of(value: Option<&Value>) -> Result<Vec<RemoteSessionSeed>, CallError> {
    match value {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(list) => {
            serde_json::from_value(list.clone()).map_err(|error| bad(format!("remoteSessions is invalid: {error}")))
        }
    }
}

/// The member TS authenticated: `{ member, sessionId, sessionExpiresAt }`.
fn session_of(value: Option<&Value>) -> Result<Option<SessionInfo>, CallError> {
    let Some(value) = value.filter(|value| !value.is_null()) else { return Ok(None) };
    let member: MemberSummary = serde_json::from_value(value.get("member").cloned().unwrap_or(Value::Null))
        .map_err(|error| bad(format!("session.member is invalid: {error}")))?;
    Ok(Some(SessionInfo {
        member,
        session_id: text(value, "sessionId")?.to_string(),
        session_expires_at: text(value, "sessionExpiresAt")?.to_string(),
    }))
}

fn nullable<T: serde::Serialize>(value: Option<T>) -> Value {
    value.map_or(Value::Null, |item| json!(item))
}

impl TeamService {
    pub fn new() -> Self {
        Self::default()
    }

    /// Open a store that is already built (tests, and hosts that keep the file somewhere else).
    pub fn open_store(&self, store: TeamStore, config: HostConfig) {
        let store = SharedTeamStore::new(store);
        let host = Arc::new(TeamHost::new(store.clone(), config));
        *self.lock() = Some(Open { store, host });
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Open>> {
        self.open.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn opened(&self) -> Result<(SharedTeamStore, Arc<TeamHost>), CallError> {
        let guard = self.lock();
        let open = guard.as_ref().ok_or_else(|| CallError { code: 1, message: NOT_OPEN.into() })?;
        Ok((open.store.clone(), Arc::clone(&open.host)))
    }

    pub fn call(&self, method: &str, params: &Value) -> Result<Value, CallError> {
        match method {
            "team:host.open" => {
                let path = PathBuf::from(text(params, "path")?);
                let mut store = TeamStore::new(crate::store::DiskIo::new(path), system_clock);
                if flag(params, "readOnly")?.unwrap_or(false) {
                    store.load_read_only();
                } else {
                    store.initialize().map_err(failed)?;
                }
                let config = config_of(params)?;
                self.open_store(store, config);
                let (store, _) = self.opened()?;
                let guard = store.lock();
                Ok(json!({ "configured": guard.configured(), "identity": nullable(guard.identity()) }))
            }
            "team:host.close" => {
                *self.lock() = None;
                Ok(Value::Null)
            }
            "team:host.config" => {
                let config = config_of(params)?;
                if let Ok((_, host)) = self.opened() {
                    host.set_config(config.clone());
                }
                *self.config.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = config;
                Ok(Value::Null)
            }
            "team:host.handle" => self.handle_stateless(params),
            "team:host.request" => {
                let (_, host) = self.opened()?;
                Ok(host.handle(&request_of(params)?).to_value())
            }
            _ if method.starts_with("team:store.") => self.store_call(method, params),
            other => Err(CallError { code: -32601, message: format!("no such method: {other}") }),
        }
    }

    /// `team:host.handle`: one request against team data the caller passes in as the text of the store file, so the
    /// caller (the TS host) stays the only owner of the file. `remoteSessions` (the WebRTC sessions TS keeps in memory)
    /// and `rateLimitSource` (`#rateLimitSource` of the TS host) come with it, so the lists, the revoke and the sign-in
    /// limit see what TS sees. The answer is `{ outcome, state }`: `state` is the new
    /// file text when the request changed it (the caller saves it), else `null`. `outcome.kind` can be `needState`
    /// (pass `state` and call again) or `needBody` (pass `body` and call again).
    fn handle_stateless(&self, params: &Value) -> Result<Value, CallError> {
        let mut request = request_of(params)?;
        request.session = session_of(params.get("session"))?;
        request.public_only = request.session.is_none();
        let state = optional_text(params, "state")?;
        let remote_sessions = remote_sessions_of(params.get("remoteSessions"))?;
        if state.is_none() && crate::host::needs_state(&request.method, &request.target, request.session.is_some()) {
            return Ok(json!({ "outcome": Outcome::NeedState.to_value(), "state": Value::Null }));
        }
        let io = state.map_or_else(MemoryIo::new, MemoryIo::with_text);
        let mut store = TeamStore::new(io.clone(), system_clock);
        store.initialize().map_err(failed)?;
        for seed in remote_sessions {
            store.seed_remote_session(seed);
        }
        let before = io.text();
        let config = self.config.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone();
        let host = TeamHost::with_limiter(SharedTeamStore::new(store), config, Arc::clone(&self.limiter), system_clock);
        let outcome = host.handle(&request);
        let after = io.text();
        let changed = if after == before { Value::Null } else { after.map_or(Value::Null, Value::String) };
        Ok(json!({ "outcome": outcome.to_value(), "state": changed }))
    }

    fn store_call(&self, method: &str, params: &Value) -> Result<Value, CallError> {
        let (store, _) = self.opened()?;
        let mut store = store.lock();
        let value = match method {
            "team:store.state" => json!({ "configured": store.configured(), "identity": nullable(store.identity()) }),
            "team:store.identity" => nullable(store.identity()),
            "team:store.identityProof" => nullable(store.identity_proof(text(params, "challenge")?)),
            "team:store.signRemoteAuthentication" => {
                json!(store.sign_remote_authentication(text(params, "transcript")?).map_err(failed)?)
            }
            "team:store.configure" => json!(
                store
                    .configure(text(params, "serverName")?, text(params, "username")?, text(params, "password")?)
                    .map_err(failed)?
            ),
            "team:store.setEnabledOnLaunch" => {
                let enabled = flag(params, "enabled")?.ok_or_else(|| bad("enabled must be true or false"))?;
                store.set_enabled_on_launch(text(params, "serverId")?, enabled).map_err(failed)?;
                Value::Null
            }
            "team:store.updateIdentity" => {
                let appearance = match params.get("appearance") {
                    None => None,
                    Some(Value::Null) => Some(None),
                    Some(value) => Some(Some(value.clone())),
                };
                json!(store.update_identity(optional_text(params, "serverName")?, appearance).map_err(failed)?)
            }
            "team:store.ownerEmail" => nullable(store.owner_email()),
            "team:store.ownerMemberId" => nullable(store.owner_member_id()),
            "team:store.listMembers" => json!(store.list_members().map_err(failed)?),
            "team:store.listStoredMembers" => json!(store.list_stored_members()),
            "team:store.getMember" => nullable(store.member(text(params, "memberId")?)),
            "team:store.listInvites" => json!(store.list_invites().map_err(failed)?),
            "team:store.listSessions" => json!(store.list_sessions().map_err(failed)?),
            "team:store.createInvite" => {
                let invite_role = role(text(params, "role")?)?;
                let permanent = flag(params, "permanent")?.unwrap_or(false);
                json!(store.create_invite(invite_role, optional_text(params, "email")?, permanent).map_err(failed)?)
            }
            "team:store.previewInvite" => json!(store.preview_invite(text(params, "token")?).map_err(failed)?),
            "team:store.acceptInvite" => json!(
                store
                    .accept_invite(text(params, "token")?, text(params, "username")?, text(params, "password")?)
                    .map_err(failed)?
            ),
            "team:store.login" => {
                json!(store.login(text(params, "username")?, text(params, "password")?).map_err(failed)?)
            }
            "team:store.authenticate" => nullable(store.authenticate(text(params, "token")?)),
            "team:store.authenticateSession" => match store.authenticate_session(text(params, "token")?) {
                Some(info) => {
                    json!({ "member": info.member, "sessionId": info.session_id, "sessionExpiresAt": info.session_expires_at })
                }
                None => Value::Null,
            },
            "team:store.logout" => {
                store.logout(text(params, "token")?).map_err(failed)?;
                Value::Null
            }
            "team:store.changePassword" => {
                store
                    .change_password(
                        text(params, "memberId")?,
                        text(params, "currentPassword")?,
                        text(params, "nextPassword")?,
                    )
                    .map_err(failed)?;
                Value::Null
            }
            "team:store.updateMember" => {
                let new_role = optional_text(params, "role")?.map(role).transpose()?;
                json!(
                    store
                        .update_member(text(params, "memberId")?, new_role, flag(params, "disabled")?)
                        .map_err(failed)?
                )
            }
            "team:store.removeMember" => {
                store.remove_member(text(params, "memberId")?).map_err(failed)?;
                Value::Null
            }
            "team:store.revokeSession" => {
                store.revoke_session(text(params, "sessionId")?).map_err(failed)?;
                Value::Null
            }
            "team:store.revokeInvite" => {
                store.revoke_invite(text(params, "inviteId")?).map_err(failed)?;
                Value::Null
            }
            "team:store.openRemoteSession" => {
                let expires_at = match params.get("expiresAt") {
                    None | Some(Value::Null) => None,
                    Some(value) => {
                        Some(value.as_i64().ok_or_else(|| bad("expiresAt must be a whole number of milliseconds"))?)
                    }
                };
                json!(
                    store
                        .open_remote_session(RemoteSessionInput {
                            session_id: text(params, "sessionId")?.to_string(),
                            membership_id: text(params, "membershipId")?.to_string(),
                            user_id: text(params, "userId")?.to_string(),
                            role: role(text(params, "role")?)?,
                            expires_at,
                        })
                        .map_err(failed)?
                )
            }
            "team:store.closeRemoteSession" => {
                store.close_remote_session(text(params, "sessionId")?);
                Value::Null
            }
            "team:store.isStoredOwnerSession" => json!(store.is_stored_owner_session(text(params, "sessionId")?)),
            other => return Err(CallError { code: -32601, message: format!("no such method: {other}") }),
        };
        Ok(value)
    }
}
