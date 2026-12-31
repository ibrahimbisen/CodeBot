//! What `HostService` uses from other parts of the app (the options of `HostServiceOptions` in `host-service.ts`),
//! as traits, with the default each one has in the Tauri app until its owner gives a real one. The account and its
//! host calls (`getSignedInUser`, `registerRemoteHost`, invites, members, ...) are the shared account of
//! `codebot_app_services` (AUTH), read at each call.
//! - [`RemoteScreen`]: the remote screen gateway (`remote-screen-gateway.ts`; S10). Default: [`IdleRemoteScreen`], the
//!   gateway with no runtime that runs (no sessions).
//! - [`TeamApi`]: the Team API server of the host (`team-api-server.ts`; p4-team). Default: [`LocalTeamApi`] (presence
//!   from the store, no clients, no port).
//! - [`WebRtcGateway`]: the WebRTC host gateway (`team-webrtc-host-gateway.ts`; S10). Default: none (Electron's
//!   `error.host.webRtcNotConfigured` path).
//! - [`BrowserControl`]: `browser.releaseUserControlHeldBy` and the browser view gateway (browser owner). Default:
//!   nothing held.
//! - [`LockedScreenAccess`]: `RemoteDesktopLockedAccess` (`remote-desktop-locked-access.ts`). Default:
//!   [`NoRuntimeLockedAccess`] (no runtime paths: `unsupported`).
//! - [`MemberStores`]: the per member stores that forget a removed member and the server audit log (HOSTADMIN).
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};

use codebot_team::auth::TeamRole;
use codebot_team::store::MemberSummary;
use serde_json::{Map, Value, json};

use crate::error::HostError;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
pub type HostResult<T> = Result<T, HostError>;

fn ready<'a, T: Send + 'a>(value: T) -> BoxFuture<'a, T> {
    Box::pin(std::future::ready(value))
}

// ------------------------------------------------------------------------------------------------- remote screen

/// The parts of `RemoteDesktopCapabilities` that the host status reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenCapabilities {
    /// `darwin`, `win32` or `linux`.
    pub platform: String,
    pub ready: bool,
    pub unattended: bool,
    pub active_sessions: u32,
    pub max_sessions: u32,
}

pub trait RemoteScreen: Send + Sync {
    fn capabilities(&self) -> ScreenCapabilities;
    fn screen_recording_denied(&self) -> bool;
    fn needs_x11_session(&self) -> bool;
    fn close_all_sessions(&self) -> BoxFuture<'_, HostResult<()>>;
    /// The person at this computer ends every session. A viewer that connects again by itself is refused.
    fn stop_all(&self) -> BoxFuture<'_, HostResult<()>> {
        self.close_all_sessions()
    }
    fn revoke_member(&self, member_id: String) -> BoxFuture<'_, HostResult<()>>;
    fn revoke_team_session(&self, session_id: String) -> BoxFuture<'_, HostResult<()>>;
    fn recheck_screen_recording(&self) -> BoxFuture<'_, HostResult<()>>;
    /// Ends the sessions of the people that the new `access` of the remote control policy does not allow.
    fn access_changed(&self, _access: &str) {}
}

/// `REMOTE_DESKTOP_MAX_SESSIONS`.
pub const REMOTE_DESKTOP_MAX_SESSIONS: u32 = 4;

/// `normalizeRemoteDesktopPlatform(process.platform)`.
pub fn app_platform() -> &'static str {
    if cfg!(target_os = "macos") {
        "darwin"
    } else if cfg!(windows) {
        "win32"
    } else {
        "linux"
    }
}

/// `isX11Session(env)`: `DISPLAY` set, no `WAYLAND_DISPLAY`, and `XDG_SESSION_TYPE` is not `wayland`.
pub fn is_x11_session(variable: impl Fn(&str) -> Option<String>) -> bool {
    variable("DISPLAY").is_some_and(|value| !value.is_empty())
        && variable("WAYLAND_DISPLAY").is_none_or(|value| value.is_empty())
        && variable("XDG_SESSION_TYPE").as_deref() != Some("wayland")
}

/// `RemoteScreenGateway` without a running runtime: no sessions, `ready` when the runtime is installed (and the
/// Linux session is X11), `unattended` from the option or the locked screen access.
pub struct IdleRemoteScreen {
    platform: String,
    runtime_installed: bool,
    unattended: bool,
    linux_without_x11: bool,
    locked_access: Option<Arc<dyn LockedScreenAccess>>,
}

impl IdleRemoteScreen {
    pub fn new(
        platform: &str,
        runtime_installed: bool,
        unattended: bool,
        locked_access: Option<Arc<dyn LockedScreenAccess>>,
    ) -> Self {
        let linux_without_x11 = platform == "linux" && !is_x11_session(|name| std::env::var(name).ok());
        Self { platform: platform.to_string(), runtime_installed, unattended, linux_without_x11, locked_access }
    }
}

impl RemoteScreen for IdleRemoteScreen {
    fn capabilities(&self) -> ScreenCapabilities {
        ScreenCapabilities {
            platform: self.platform.clone(),
            ready: !self.linux_without_x11 && self.runtime_installed,
            unattended: self.unattended || self.locked_access.as_ref().is_some_and(|access| access.active()),
            active_sessions: 0,
            max_sessions: REMOTE_DESKTOP_MAX_SESSIONS,
        }
    }
    fn screen_recording_denied(&self) -> bool {
        false
    }
    fn needs_x11_session(&self) -> bool {
        self.linux_without_x11
    }
    fn close_all_sessions(&self) -> BoxFuture<'_, HostResult<()>> {
        ready(Ok(()))
    }
    fn revoke_member(&self, _member_id: String) -> BoxFuture<'_, HostResult<()>> {
        ready(Ok(()))
    }
    fn revoke_team_session(&self, _session_id: String) -> BoxFuture<'_, HostResult<()>> {
        ready(Ok(()))
    }
    fn recheck_screen_recording(&self) -> BoxFuture<'_, HostResult<()>> {
        // `if (this.#linuxWithoutX11 || !this.#options.runtimePaths) return this.#screenRecordingDenied;` The runtime
        // check of an installed runtime belongs to the gateway that runs it.
        ready(Ok(()))
    }
}

// ----------------------------------------------------------------------------------------------------- team api

pub trait TeamApi: Send + Sync {
    /// `api.start()`: the local port.
    fn start(&self) -> BoxFuture<'_, HostResult<Option<u16>>>;
    fn stop(&self) -> BoxFuture<'_, HostResult<()>>;
    /// `api.port`.
    fn port(&self) -> Option<u16>;
    /// `api.getPresence()` over the members of the store.
    fn presence(&self, server_id: Option<&str>, members: &[MemberSummary], now_iso: String) -> Value;
    /// `api.agentLevel(member, agentId)`: `"manage"` without the agent access store.
    fn agent_level(&self, member: &MemberSummary, agent_id: &str) -> String {
        let _ = (member, agent_id);
        "manage".to_string()
    }
    /// The project sharing of the server (the audience of the agent's tools), when the host has a share store.
    fn project_sharing(&self) -> Option<Arc<crate::api_routes::project_sharing::ProjectSharing>> {
        None
    }
    fn refresh_presence(&self) {}
    fn refresh_identity(&self) {}
    fn refresh_appearance(&self) {}
    fn agent_access_changed(&self) {}
    /// `pathChanged(sessionId, lost)`: the link to the person of the session broke, or it works again.
    fn session_path_changed(&self, _session_id: &str, _lost: bool) {}
    /// `closeSession(sessionId)`: the session ended for good.
    fn session_closed(&self, _session_id: &str) {}
    fn end_member_tools(&self, _member_id: &str) {}
    fn end_session_tools(&self, _session_id: &str) {}
    fn end_all_tools(&self) {}
    /// `api.setLocalTyping(agentId, typing)`; true when the presence changed.
    fn set_local_typing(&self, _agent_id: Option<String>, _typing: bool) -> bool {
        false
    }
    /// `api.listDirectThreads(memberId)`.
    fn list_direct_threads(&self, _member_id: &str) -> HostResult<Value> {
        Err(direct_messages_unavailable())
    }
    /// `api.readDirectConversation(memberId, otherMemberId)`.
    fn read_direct_conversation(&self, _member_id: &str, _other_member_id: &str) -> HostResult<Value> {
        Err(direct_messages_unavailable())
    }
    /// `api.readDirectConversationPage(memberId, otherMemberId, anchor, limit)`.
    fn read_direct_conversation_page(
        &self,
        _member_id: &str,
        _other_member_id: &str,
        _anchor: &Value,
        _limit: f64,
    ) -> HostResult<Value> {
        Err(direct_messages_unavailable())
    }
    /// `api.sendDirectMessage(senderMemberId, { memberId, text, clientMessageId })`.
    fn send_direct_message(&self, _sender_member_id: &str, _input: &Value) -> HostResult<Value> {
        Err(direct_messages_unavailable())
    }
    /// `api.markDirectRead(memberId, otherMemberId, throughSequence)`.
    fn mark_direct_read(&self, _member_id: &str, _other_member_id: &str, _through_sequence: f64) -> HostResult<Value> {
        Err(direct_messages_unavailable())
    }
    /// `api.setLocalDirectTyping(senderMemberId, recipientMemberId, typing)`.
    fn set_local_direct_typing(&self, _sender: &str, _recipient: &str, _typing: bool) -> HostResult<()> {
        Err(direct_messages_unavailable())
    }
}

/// `#requireChat()` without a chat store: `new Error("Direct messages are unavailable.")`.
pub fn direct_messages_unavailable() -> HostError {
    HostError::plain("Direct messages are unavailable.")
}

/// The Team API server state of a host whose server is not reachable from other computers: no clients, and the
/// owner is online while the server runs.
#[derive(Default)]
pub struct LocalTeamApi {
    state: Mutex<LocalApiState>,
}

#[derive(Default)]
struct LocalApiState {
    running: bool,
    typing_agent_id: Option<String>,
}

impl LocalTeamApi {
    fn lock(&self) -> std::sync::MutexGuard<'_, LocalApiState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl TeamApi for LocalTeamApi {
    fn start(&self) -> BoxFuture<'_, HostResult<Option<u16>>> {
        self.lock().running = true;
        ready(Ok(None))
    }
    fn stop(&self) -> BoxFuture<'_, HostResult<()>> {
        let mut state = self.lock();
        state.running = false;
        state.typing_agent_id = None;
        ready(Ok(()))
    }
    fn port(&self) -> Option<u16> {
        None
    }
    fn presence(&self, server_id: Option<&str>, members: &[MemberSummary], now_iso: String) -> Value {
        let state = self.lock();
        presence_snapshot(server_id, members, state.running, state.typing_agent_id.clone(), now_iso)
    }
    fn set_local_typing(&self, agent_id: Option<String>, typing: bool) -> bool {
        let mut state = self.lock();
        let next = if typing && state.running { agent_id } else { None };
        if next == state.typing_agent_id {
            return false;
        }
        state.typing_agent_id = next;
        true
    }
}

/// `TeamApiServer.getPresence()` with no event clients: `{ serverId, members: [{ ...member, online, typingAgentId }],
/// updatedAt }`; without an identity `{ serverId: null, members: [], updatedAt }`.
pub fn presence_snapshot(
    server_id: Option<&str>,
    members: &[MemberSummary],
    server_running: bool,
    owner_typing: Option<String>,
    now_iso: String,
) -> Value {
    let mut snapshot = Map::new();
    let Some(server_id) = server_id else {
        snapshot.insert("serverId".into(), Value::Null);
        snapshot.insert("members".into(), Value::Array(Vec::new()));
        snapshot.insert("updatedAt".into(), Value::String(now_iso));
        return Value::Object(snapshot);
    };
    let owner = members.iter().find(|member| member.role == TeamRole::Owner).map(|member| member.id.clone());
    let list = members
        .iter()
        .map(|member| {
            let is_owner = owner.as_deref() == Some(member.id.as_str());
            let mut entry = member_value(member);
            entry.insert("online".into(), Value::Bool(is_owner && server_running));
            let typing = if is_owner { owner_typing.clone() } else { None };
            entry.insert("typingAgentId".into(), typing.map_or(Value::Null, Value::String));
            Value::Object(entry)
        })
        .collect();
    snapshot.insert("serverId".into(), Value::String(server_id.to_string()));
    snapshot.insert("members".into(), Value::Array(list));
    snapshot.insert("updatedAt".into(), Value::String(now_iso));
    Value::Object(snapshot)
}

/// `TeamMemberSummary` as `publicMember` makes it (key order of TypeScript).
pub fn member_value(member: &MemberSummary) -> Map<String, Value> {
    match serde_json::to_value(member) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

// ------------------------------------------------------------------------------------------------------- webrtc

/// `TeamWebRtcHostGateway`.
pub trait WebRtcGateway: Send + Sync {
    fn prepare(&self) -> BoxFuture<'_, HostResult<()>>;
    fn start(&self, host_id: String, signal_url: String, ticket: String, local_api_port: Option<u16>)
    -> BoxFuture<'_, HostResult<()>>;
    fn stop(&self) -> BoxFuture<'_, HostResult<()>>;
    fn revoke_session(&self, session_id: String) -> BoxFuture<'_, HostResult<()>>;
    /// `applyNetworkRoute()`: the bridge gets the route of the preference (`privateNetwork`).
    fn apply_network_route(&self) -> BoxFuture<'_, HostResult<()>> {
        ready(Ok(()))
    }
    /// `hasActiveTransfers()`: a file transfer of a member runs.
    fn has_active_transfers(&self) -> bool {
        false
    }
    /// `signalHome()`: the Signal home that the host connection uses.
    fn signal_home(&self) -> Option<String> {
        None
    }
    /// `scheduleSignalHomeFollow()`: the host moves to the Signal home of the account in about a second.
    fn schedule_signal_home_follow(&self) {}
}

// ------------------------------------------------------------------------------------------------------ browser

/// Who holds the user control of a browser tab (`releaseUserControlHeldBy`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlHolder {
    Member(String),
    Session(String),
}

pub trait BrowserControl: Send + Sync {
    /// `options.browser.releaseUserControlHeldBy(holder)`.
    fn release_user_control_held_by(&self, holder: ControlHolder);
    /// `BrowserViewGateway.revokeTeamSession(sessionId)`.
    fn revoke_view_session(&self, _session_id: String) -> BoxFuture<'_, HostResult<()>> {
        ready(Ok(()))
    }
}

/// No browser host in this process: nothing is held.
#[derive(Debug, Default)]
pub struct NoBrowser;

impl BrowserControl for NoBrowser {
    fn release_user_control_held_by(&self, _holder: ControlHolder) {}
}

// -------------------------------------------------------------------------------------------- locked screen

pub trait LockedScreenAccess: Send + Sync {
    /// `active()`: the state is `on`.
    fn active(&self) -> bool;
    /// `status()`: `{ state, platform }`.
    fn status(&self) -> BoxFuture<'_, HostResult<Value>>;
    /// `set(enabled)`.
    fn set(&self, enabled: bool) -> BoxFuture<'_, HostResult<Value>>;
    /// Turns access before sign-in on (or renews it) or off; answers the status. A platform that has it also answers
    /// `beforeSignIn` in [`status`](Self::status).
    fn set_before_sign_in(&self, _enabled: bool) -> BoxFuture<'_, HostResult<Value>> {
        ready(Err(HostError::text("error.remote.lockedAccessUnsupported")))
    }
    fn install(&self, access: Arc<dyn LockedScreenAccess>) {
        let _ = access;
    }
}

pub struct AppLockedAccess {
    none: NoRuntimeLockedAccess,
    installed: std::sync::OnceLock<Arc<dyn LockedScreenAccess>>,
}

impl AppLockedAccess {
    pub fn new(platform: &str) -> Self {
        Self { none: NoRuntimeLockedAccess { platform: platform.to_string() }, installed: std::sync::OnceLock::new() }
    }

    fn now(&self) -> &dyn LockedScreenAccess {
        self.installed.get().map_or(&self.none, |access| access.as_ref())
    }
}

impl LockedScreenAccess for AppLockedAccess {
    fn active(&self) -> bool {
        self.now().active()
    }
    fn status(&self) -> BoxFuture<'_, HostResult<Value>> {
        self.now().status()
    }
    fn set(&self, enabled: bool) -> BoxFuture<'_, HostResult<Value>> {
        self.now().set(enabled)
    }
    fn set_before_sign_in(&self, enabled: bool) -> BoxFuture<'_, HostResult<Value>> {
        self.now().set_before_sign_in(enabled)
    }
    fn install(&self, access: Arc<dyn LockedScreenAccess>) {
        let _ = self.installed.set(access);
    }
}

/// `RemoteDesktopLockedAccess` without runtime paths (`#supported()` is false): the state is `unsupported` and a change
/// fails with `error.remote.lockedAccessUnsupported`.
pub struct NoRuntimeLockedAccess {
    pub platform: String,
}

impl LockedScreenAccess for NoRuntimeLockedAccess {
    fn active(&self) -> bool {
        false
    }
    fn status(&self) -> BoxFuture<'_, HostResult<Value>> {
        ready(Ok(json!({ "state": "unsupported", "platform": self.platform })))
    }
    fn set(&self, _enabled: bool) -> BoxFuture<'_, HostResult<Value>> {
        ready(Err(HostError::text("error.remote.lockedAccessUnsupported")))
    }
}

// ------------------------------------------------------------------------------------------------ member stores

/// The stores that keep data per member and forget a removed member, plus the server audit log.
pub trait MemberStores: Send + Sync {
    /// `agentAccess.removeMember(hostId, memberId)`.
    fn forget_member_roles(&self, _host_id: &str, _member_id: &str) -> HostResult<()> {
        Ok(())
    }
    /// `agentNotificationLevels.removeMember(memberId)`.
    fn forget_notification_levels(&self, _member_id: &str) -> HostResult<()> {
        Ok(())
    }
    /// `sidebarPins.removeMember(memberId)`.
    fn forget_sidebar_pins(&self, _member_id: &str) -> HostResult<()> {
        Ok(())
    }
    fn people_changed(&self) {}
    fn end_guest_access(&self, _email: String) -> BoxFuture<'_, ()> {
        ready(())
    }
    /// `serverAudit.record(hostId, actor, changes)`.
    fn record_audit(&self, _host_id: &str, _actor: Option<Value>, _changes: Vec<Value>) -> HostResult<()> {
        Ok(())
    }
}

/// No per member stores in this process.
#[derive(Debug, Default)]
pub struct NoMemberStores;

impl MemberStores for NoMemberStores {}
