//! `HostService` of `src/main/host-service.ts`: the Team host of this computer, its status and the owner's actions on
//! it (configure, identity, key rotation, start, stop, members, invites, sessions, remote control policy, locked
//! screen access). The parts of the TS class that other streams own are ports (`crate::ports`); the account and its
//! host calls are the shared account of `codebot_app_services` (AUTH), read at each call.
//!
//! Errors are the TS failures: every `RemoteWorkflowError` reaches the renderer as its `cause` (`runCauseEffect`), so
//! a [`HostError`] here is that cause (an `AuthApiError` of the account, a `TeamStoreError`, a plain `Error` with an
//! app text, ...).
//!
//! Events: every status change publishes `changed` (`[HostStatus]`) on `AppServices::host_events()` and calls the
//! `on_status` listener (the app sends `host:event` with it), in the order of the TS `emit` calls.
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use codebot_app_services::{AppServices, ServiceError};
use codebot_servers::invite;
use codebot_team::auth::{TeamRole, can_administer_server};
use codebot_team::js::js_trim;
use codebot_team::store::{
    AvatarImage, CentralUser, MemberSummary, RemoteDirectoryMember, SharedTeamStore, TeamIdentity, iso_from_ms,
};
use futures_util::FutureExt;
use futures_util::future::{BoxFuture, Shared};
use serde_json::{Map, Value, json};

use crate::error::HostError;
use crate::ports::{
    BrowserControl, ControlHolder, LockedScreenAccess, MemberStores, RemoteScreen, TeamApi, WebRtcGateway,
};
use crate::preference::PreferenceStore;
use crate::remote_control::default_policy;
use crate::status::{HostPhase, HostStatus, StatusPatch, identity_logo_url, initial_host_status};
use crate::texts::text;

/// `SIGNED_OUT_CHANNEL_MEMBER_ID`: the person at a signed-out app.
const SIGNED_OUT_CHANNEL_MEMBER_ID: &str = "local";

/// How long a list of people waits for the account ([`HostService::refresh_members`]).
const MEMBERS_WAIT: Duration = Duration::from_secs(3);

pub type HostResult<T> = Result<T, HostError>;

/// The options of `HostServiceOptions` that are plain values.
#[derive(Debug, Clone, Default)]
pub struct HostOptions {
    /// `unattended` (false in the app).
    pub unattended: bool,
    /// `localDevelopmentHost` (`developmentRemoteRole === "host"`; false in the app).
    pub local_development_host: bool,
    /// `passwordOwner` (`localServerChild !== null`; false in the app).
    pub password_owner: bool,
    pub quiet: bool,
}

/// The ports of the host.
pub struct HostPorts {
    pub screen: Arc<dyn RemoteScreen>,
    pub api: Arc<dyn TeamApi>,
    pub webrtc: Option<Arc<dyn WebRtcGateway>>,
    pub browser: Arc<dyn BrowserControl>,
    pub locked: Option<Arc<dyn LockedScreenAccess>>,
    pub members: Arc<dyn MemberStores>,
}

/// Called with every new status (the app sends it as `host:event`).
pub type StatusListener = Arc<dyn Fn(&Value) + Send + Sync>;

pub struct HostConfig {
    pub store: SharedTeamStore,
    pub services: AppServices,
    pub policy: Option<PreferenceStore>,
    pub ports: HostPorts,
    pub options: HostOptions,
    pub on_status: Option<StatusListener>,
}

type StartFuture = Shared<BoxFuture<'static, HostResult<Value>>>;

struct State {
    status: HostStatus,
    runtime_generation: u64,
    web_rtc_online: bool,
    start_again_later: bool,
    unreached_signal_url: Option<String>,
    /// `#boundAccountId`: `None` is `undefined`, `Some(None)` is `null`.
    bound_account_id: Option<Option<String>>,
    /// `#startOperation`, with its number (a finished operation clears only itself).
    start_operation: Option<(u64, StartFuture)>,
    shutdown: Option<Shared<BoxFuture<'static, HostResult<()>>>>,
}

const REPUBLISH_DELAYS: [Duration; 5] = [
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(15),
    Duration::from_secs(30),
    Duration::from_secs(60),
];

pub struct HostService {
    store: SharedTeamStore,
    services: AppServices,
    policy: Option<PreferenceStore>,
    ports: HostPorts,
    options: HostOptions,
    on_status: Option<StatusListener>,
    state: Mutex<State>,
    host_key_lock: tokio::sync::Mutex<()>,
    member_writes: tokio::sync::Mutex<()>,
    synced_auth_epoch: Mutex<Option<f64>>,
    kept_guest: Mutex<Option<String>>,
    access_end: std::sync::OnceLock<Arc<dyn Fn() + Send + Sync>>,
    /// `#localPublish`: one publish or unpublish of the local server child at a time.
    local_publish: tokio::sync::Mutex<()>,
    republishing: AtomicBool,
    start_numbers: AtomicU64,
    operations: AtomicUsize,
    operations_done: tokio::sync::Notify,
    control_plane_url: tokio::sync::OnceCell<Option<String>>,
    /// The signed-in account as last read (`getSignedInUser()` is synchronous in TS): set by every read of the account
    /// and by `apply_signed_in_account`, for the synchronous checks of the channels and the tool router.
    signed_in: Mutex<Option<CentralUser>>,
    /// The host admin's Signal home choice (`hostSignalHome`), set by the app.
    signal_home: std::sync::OnceLock<crate::webrtc::SignalHomeChoice>,
}

/// An operation of `#provide`: counted until it ends, so `shutdown` waits for it.
struct Operation<'a>(&'a HostService);

impl Drop for Operation<'_> {
    fn drop(&mut self) {
        if self.0.operations.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.0.operations_done.notify_waiters();
        }
    }
}

/// A failure of the shared account (`CentralAuthOperationError.cause`): its text, its reference, and the code of an
/// `AuthApiError` (`http/<status>/<code>`), which `isOwnerChangedRefusal` and `isHostRemovedRefusal` read.
pub fn from_service(error: ServiceError) -> HostError {
    let mut failure = HostError::plain(error.message);
    if let Some(reference) = error.reference {
        let mut parts = reference.split('/');
        if parts.next() == Some("http") {
            failure.status = parts.next().and_then(|status| status.parse().ok());
            failure.code = parts.next().map(str::to_string);
        }
        failure.reference = Some(reference);
    }
    failure
}

/// `CentralAuthUser` of the account's JSON.
pub fn central_user(value: &Value) -> Option<CentralUser> {
    let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
    Some(CentralUser {
        id: text("id")?,
        email: text("email")?,
        name: text("name"),
        avatar_url: text("avatarUrl"),
        chat_color: value.get("chatColor").map(|color| color.as_str().map(str::to_string)),
    })
}

/// `RemoteMemberRecord` (`decodeRemoteMember`) as the store's directory member.
fn directory_member(value: &Value) -> Option<RemoteDirectoryMember> {
    let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
    Some(RemoteDirectoryMember {
        membership_id: text("membershipId")?,
        email: text("email")?,
        name: text("name"),
        avatar_url: text("avatarUrl"),
        chat_color: value.get("chatColor").map(|color| color.as_str().map(str::to_string)),
        role: role_of(value.get("role")?.as_str()?)?,
        active: value.get("status").and_then(Value::as_str) == Some("active"),
        created_at: value.get("createdAt").and_then(Value::as_f64)?,
        rejoined_at: value.get("rejoinedAt").and_then(Value::as_f64),
    })
}

fn role_of(role: &str) -> Option<TeamRole> {
    serde_json::from_value(Value::String(role.to_string())).ok()
}

fn role_text(role: TeamRole) -> String {
    serde_json::to_value(role).ok().and_then(|value| value.as_str().map(str::to_string)).unwrap_or_default()
}

/// `new Date(ms).toISOString()`.
pub fn iso_of(ms: f64) -> HostResult<String> {
    if !ms.is_finite() || ms.abs() > 8.64e15 {
        return Err(HostError { name: "RangeError".into(), ..HostError::plain("Invalid time value") });
    }
    Ok(iso_from_ms(ms.trunc() as i64))
}

/// `isAvatarColor(value)`.
fn is_avatar_color(value: Option<&str>) -> bool {
    value.is_some_and(codebot_team::store::is_avatar_color)
}

fn member_name(member: &MemberSummary) -> String {
    let trimmed = member.name.as_deref().map(js_trim).unwrap_or_default();
    if trimmed.is_empty() { member.username.clone() } else { trimmed.to_string() }
}

/// `serverAuditName(id, name)` (the name cut to 200 UTF-16 units).
pub(crate) fn audit_name(member: &MemberSummary) -> Value {
    let name = member_name(member);
    let mut cut = String::new();
    let mut units = 0;
    for character in name.chars() {
        if units + character.len_utf16() > 200 {
            break;
        }
        units += character.len_utf16();
        cut.push(character);
    }
    json!({ "id": member.id, "name": cut })
}

/// `memberAuditChanges(before, after)`: `[{ change, at? }]` (`at` as an ISO text).
pub fn member_audit_changes(before: &[MemberSummary], after: &[MemberSummary]) -> Vec<Value> {
    fn present(members: &[MemberSummary]) -> Vec<&MemberSummary> {
        let mut list: Vec<&MemberSummary> = Vec::new();
        for member in members.iter().filter(|member| !member.disabled) {
            match list.iter().position(|kept| kept.id == member.id) {
                Some(index) => list[index] = member,
                None => list.push(member),
            }
        }
        list
    }
    let known = |id: &str| before.iter().any(|member| member.id == id);
    let old = present(before);
    let next = present(after);
    let mut changes = Vec::new();
    for member in &next {
        if member.role == TeamRole::Owner {
            continue;
        }
        match old.iter().find(|previous| previous.id == member.id) {
            None => {
                let mut entry = Map::new();
                entry.insert(
                    "change".into(),
                    json!({ "kind": "member-joined", "member": audit_name(member), "role": role_text(member.role) }),
                );
                if !known(&member.id)
                    && let Some(at) = codebot_team::jsdate::parse(&member.created_at)
                {
                    entry.insert("at".into(), Value::String(iso_from_ms(at as i64)));
                }
                changes.push(Value::Object(entry));
            }
            Some(previous) if previous.role != TeamRole::Owner && previous.role != member.role => {
                changes.push(json!({ "change": {
                    "kind": "member-role",
                    "member": audit_name(member),
                    "from": role_text(previous.role),
                    "to": role_text(member.role),
                } }));
            }
            Some(_) => {}
        }
    }
    for member in &old {
        if member.role != TeamRole::Owner && !next.iter().any(|candidate| candidate.id == member.id) {
            changes.push(json!({ "change": { "kind": "member-removed", "member": audit_name(member) } }));
        }
    }
    changes
}

/// The actor of an audit (`MemberAuditActor`).
struct AuditActor {
    actor: Option<Value>,
    member_id: String,
}

impl HostService {
    pub fn new(config: HostConfig) -> Arc<Self> {
        let identity = config.store.lock().identity();
        let status = initial_host_status(identity.as_ref(), config.options.unattended);
        Arc::new(Self {
            store: config.store,
            services: config.services,
            policy: config.policy,
            ports: config.ports,
            options: config.options,
            on_status: config.on_status,
            state: Mutex::new(State {
                status,
                runtime_generation: 0,
                web_rtc_online: false,
                start_again_later: false,
                unreached_signal_url: None,
                bound_account_id: None,
                start_operation: None,
                shutdown: None,
            }),
            host_key_lock: tokio::sync::Mutex::new(()),
            member_writes: tokio::sync::Mutex::new(()),
            synced_auth_epoch: Mutex::new(None),
            kept_guest: Mutex::new(None),
            access_end: std::sync::OnceLock::new(),
            local_publish: tokio::sync::Mutex::new(()),
            republishing: AtomicBool::new(false),
            start_numbers: AtomicU64::new(0),
            operations: AtomicUsize::new(0),
            operations_done: tokio::sync::Notify::new(),
            control_plane_url: tokio::sync::OnceCell::new(),
            signed_in: Mutex::new(None),
            signal_home: std::sync::OnceLock::new(),
        })
    }

    /// The Signal home choice of the host admin: every ticket request names it (`preferredSignalHome`).
    pub fn set_signal_home_choice(&self, choice: crate::webrtc::SignalHomeChoice) {
        let _ = self.signal_home.set(choice);
    }

    /// `signalHome()`: the Signal home that the host connection uses; none while the host is not online.
    pub fn signal_home(&self) -> Option<String> {
        if !self.state().web_rtc_online {
            return None;
        }
        self.ports.webrtc.as_ref().and_then(|gateway| gateway.signal_home())
    }

    /// `followSignalHome()`: the host moves to the chosen Signal home in about a second, while it is online.
    pub fn follow_signal_home(&self) {
        if !self.state().web_rtc_online {
            return;
        }
        if let Some(gateway) = &self.ports.webrtc {
            gateway.schedule_signal_home_follow();
        }
    }

    pub fn store(&self) -> &SharedTeamStore {
        &self.store
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn operation(&self) -> Operation<'_> {
        self.operations.fetch_add(1, Ordering::SeqCst);
        Operation(self)
    }

    fn identity(&self) -> Option<TeamIdentity> {
        self.store.lock().identity()
    }

    pub(crate) fn password_owner(&self) -> bool {
        self.options.password_owner
    }

    fn configured(&self) -> bool {
        self.store.lock().configured()
    }

    fn is_active_host(&self, server_id: &str) -> bool {
        self.identity().is_some_and(|identity| identity.server_id == server_id)
    }

    fn assert_still_active_host(&self, server_id: &str) -> HostResult<()> {
        if self.is_active_host(server_id) { Ok(()) } else { Err(HostError::text("error.host.accountChangedDuringUpdate")) }
    }

    fn required_owner_member_id(&self) -> HostResult<String> {
        self.store.lock().owner_member_id().ok_or_else(|| HostError::text("error.host.ownerIdentityUnavailable"))
    }

    /// `#usesAccountDirectory()`.
    fn uses_account_directory(&self) -> bool {
        !self.options.local_development_host
    }

    /// `remoteControlPlaneUrl` (`centralAuth.resolveApiUrl("/")`, read once as Electron does at its start).
    async fn control_plane_url(&self) -> Option<String> {
        self.control_plane_url
            .get_or_init(|| async { self.services.account().resolve_api_url("/").await.ok() })
            .await
            .clone()
    }

    /// `#remoteInviteApiUrl()`.
    async fn remote_invite_api_url(&self) -> Option<String> {
        if !self.uses_account_directory() {
            return None;
        }
        self.control_plane_url().await.filter(|url| !url.is_empty())
    }

    /// `getSignedInUser()`.
    pub async fn signed_in_user(&self) -> HostResult<CentralUser> {
        let value = self.services.account().get_signed_in_user().await.map_err(from_service)?;
        let user = central_user(&value);
        self.remember_signed_in(user.clone());
        user.ok_or_else(|| HostError::auth(401, "unauthorized", text("error.auth.signInFirst")))
    }

    fn remember_signed_in(&self, user: Option<CentralUser>) {
        *self.signed_in.lock().unwrap_or_else(PoisonError::into_inner) = user;
    }

    /// The signed-in account as last read (the synchronous `getSignedInUser()`).
    fn known_signed_in(&self) -> Option<CentralUser> {
        self.signed_in.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// `#signedInAccountId()`.
    async fn signed_in_account_id(&self) -> Option<String> {
        self.signed_in_user().await.ok().map(|user| user.id)
    }

    // ------------------------------------------------------------------------------------------------- status

    /// `getStatus()`.
    pub fn get_status(&self) -> HostStatus {
        let mut status = self.state().status.clone();
        let capabilities = self.ports.screen.capabilities();
        status.remote_desktop_ready = capabilities.ready;
        status.remote_desktop_screen_recording_denied = self.ports.screen.screen_recording_denied();
        status.remote_desktop_needs_x11_session = self.ports.screen.needs_x11_session();
        status.remote_desktop_unattended = capabilities.unattended;
        status.remote_desktop_active_sessions = capabilities.active_sessions;
        status.remote_desktop_max_sessions = capabilities.max_sessions;
        status
    }

    fn status_value(&self) -> Value {
        self.get_status().to_value()
    }

    /// `this.emit("changed", this.getStatus())`.
    fn emit_changed(&self) {
        if self.options.quiet {
            return;
        }
        let status = self.status_value();
        // Electron's `forwardHostStatus` sends `host:event` before the `servers:event` that a listener of the hub sends.
        if let Some(listener) = &self.on_status {
            listener(&status);
        }
        self.services.host_events().publish("changed", &json!([status]));
    }

    /// `emit("remoteControlChanged", names)`: the members who control this computer now (the tray shows them), and the
    /// status with the number of sessions (the settings show it).
    pub(crate) fn publish_remote_control(&self, names: &[String]) {
        if self.options.quiet {
            return;
        }
        self.services.host_events().publish("remoteControlChanged", &json!([names]));
        self.emit_changed();
    }

    /// `emit("remoteControlStarted", name)`: the person at this computer gets a notification.
    pub(crate) fn publish_remote_control_started(&self, name: &str) {
        if !self.options.quiet {
            self.services.host_events().publish("remoteControlStarted", &json!([name]));
        }
    }

    /// `#setStatus(patch)`.
    fn set_status(&self, patch: StatusPatch) {
        self.state().status.apply(patch);
        self.emit_changed();
    }

    /// `onSignalRecoveryFailure(error, reason)` of the WebRTC gateway: the host is in error.
    pub fn signal_recovery_failed(&self, message: &str, reason: &str) {
        tracing::warn!("Host phase {:?} -> error: Signal {reason}.", self.state().status.phase);
        self.set_status(StatusPatch {
            phase: Some(HostPhase::Error),
            api_online: Some(false),
            message: Some(Some(message.to_string())),
            ..StatusPatch::default()
        });
    }

    pub fn publish_until_the_link_works(self: &Arc<Self>) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
        if self.republishing.swap(true, Ordering::SeqCst) {
            return;
        }
        let host = Arc::downgrade(self);
        runtime.spawn(async move {
            for attempt in 0_usize.. {
                let delay = REPUBLISH_DELAYS[attempt.min(REPUBLISH_DELAYS.len() - 1)];
                tokio::time::sleep(delay).await;
                let Some(host) = host.upgrade() else { return };
                if host.state().status.phase != HostPhase::Error {
                    break;
                }
                let linked = host.state().web_rtc_online;
                let outcome = if linked {
                    host.publish_local_server().await
                } else {
                    host.start(true).await.map(|_| ())
                };
                let phase = host.state().status.phase;
                match outcome {
                    Ok(()) if phase == HostPhase::Online => tracing::info!("The host connection works again."),
                    Ok(()) => {}
                    Err(error) => tracing::warn!(error = %error.message, "The host connection did not start again."),
                }
            }
            if let Some(host) = host.upgrade() {
                host.republishing.store(false, Ordering::SeqCst);
            }
        });
    }

    /// `onSignalLost(lost)` of the WebRTC gateway: the status text while the Signal connection is lost.
    pub fn signal_lost(&self, lost: bool) {
        if self.state().status.phase != HostPhase::Online {
            return;
        }
        let lost_message = text("status.host.signalLost");
        if lost {
            self.set_status(StatusPatch { message: Some(Some(lost_message)), ..StatusPatch::default() });
        } else if self.state().status.message.as_deref() == Some(lost_message.as_str()) {
            self.set_status(StatusPatch { message: Some(Some(text("status.host.ready"))), ..StatusPatch::default() });
        }
    }

    pub fn link_failed(&self, failed: bool) {
        let (phase, current) = {
            let state = self.state();
            (state.status.phase, state.status.message.clone())
        };
        let failed_message = text("status.host.linkFailed");
        let shown = current.as_deref() == Some(failed_message.as_str());
        if phase != HostPhase::Online || failed == shown {
            return;
        }
        let message = if failed { failed_message } else { text("status.host.ready") };
        self.set_status(StatusPatch { message: Some(Some(message)), ..StatusPatch::default() });
    }

    pub async fn sync_members_after_access_change(&self, auth_epoch: f64) {
        let Some(identity) = self.identity() else { return };
        if !self.uses_account_directory() {
            return;
        }
        let known = *self.synced_auth_epoch.lock().unwrap_or_else(PoisonError::into_inner);
        if known.is_some_and(|known| auth_epoch <= known) {
            return;
        }
        let _writes = self.member_writes.lock().await;
        let _end = AccessEndGuard(self);
        let result = async {
            let members = self.list_remote_members(&identity.server_id).await?;
            self.sync_remote_directory(&identity.server_id, &members, None).await
        }
        .await;
        match result {
            Ok(()) => {
                let mut known = self.synced_auth_epoch.lock().unwrap_or_else(PoisonError::into_inner);
                *known = Some(known.map_or(auth_epoch, |known| known.max(auth_epoch)));
            }
            Err(error) => tracing::warn!(error = %error.message, "The members were not read after an access change."),
        }
    }

    /// `#learnConnectedMember(membershipId, role)`: a member that connected over WebRTC and that the team file does
    /// not know yet (or knows with another role) is read from the account directory.
    pub async fn learn_connected_member(&self, membership_id: &str) {
        let Some(identity) = self.identity() else { return };
        if !self.uses_account_directory() {
            return;
        }
        if self.store.lock().member(membership_id).is_some_and(|member| !member.disabled) {
            return;
        }
        let _writes = self.member_writes.lock().await;
        let result = async {
            let members = self.list_remote_members(&identity.server_id).await?;
            self.sync_remote_directory(&identity.server_id, &members, None).await
        }
        .await;
        match result {
            Ok(()) => self.ports.api.refresh_presence(),
            Err(error) => tracing::warn!(error = %error.message, "A connected member could not be read."),
        }
    }

    fn reset_status(&self, identity: Option<&TeamIdentity>) {
        self.state().status = initial_host_status(identity, self.options.unattended);
        self.emit_changed();
    }

    // -------------------------------------------------------------------------------------- remote control

    /// `getRemoteControlPolicy()`.
    pub fn get_remote_control_policy(&self) -> HostResult<Value> {
        match &self.policy {
            Some(store) => store.get().map(Value::Object),
            None => Ok(Value::Object(default_policy())),
        }
    }

    /// `setRemoteControlPolicy(policy)`.
    pub async fn set_remote_control_policy(&self, policy: Map<String, Value>) -> HostResult<Value> {
        let _operation = self.operation();
        let Some(store) = &self.policy else { return Err(HostError::text("error.remote.controlUnavailable")) };
        let saved = store.set(policy)?;
        if let Some(access) = saved.get("access").and_then(Value::as_str) {
            self.ports.screen.access_changed(access);
        }
        Ok(Value::Object(saved))
    }

    /// `getLockedScreenAccess()`.
    pub async fn get_locked_screen_access(&self) -> HostResult<Value> {
        let Some(access) = &self.ports.locked else {
            return Ok(json!({ "state": "unsupported", "platform": self.ports.screen.capabilities().platform }));
        };
        let status = access.status().await?;
        self.emit_changed();
        Ok(status)
    }

    /// `setLockedScreenAccess({ enabled })`.
    pub async fn set_locked_screen_access(&self, enabled: bool) -> HostResult<Value> {
        let Some(access) = &self.ports.locked else {
            return Err(HostError::text("error.remote.lockedAccessUnsupported"));
        };
        if !enabled {
            self.ports.screen.close_all_sessions().await?;
        }
        let status = access.set(enabled).await?;
        self.emit_changed();
        Ok(status)
    }

    /// `setLockedScreenAccess({ enabled, beforeSignIn })`: the access before sign-in of this computer.
    pub async fn set_access_before_sign_in(&self, enabled: bool) -> HostResult<Value> {
        let Some(access) = &self.ports.locked else {
            return Err(HostError::text("error.remote.lockedAccessUnsupported"));
        };
        let status = access.set_before_sign_in(enabled).await?;
        self.emit_changed();
        Ok(status)
    }

    /// `stopRemoteControl()`.
    pub async fn stop_remote_control(&self) -> HostResult<Value> {
        let _operation = self.operation();
        self.ports.screen.stop_all().await?;
        Ok(self.status_value())
    }

    /// `recheckScreenRecording()`.
    pub async fn recheck_screen_recording(&self) -> HostResult<Value> {
        let _operation = self.operation();
        self.ports.screen.recheck_screen_recording().await?;
        Ok(self.status_value())
    }

    // ------------------------------------------------------------------------------------------------ account

    /// `unbindChangedAccount(user)`.
    pub fn unbind_changed_account(&self, user_id: Option<&str>) {
        {
            let mut state = self.state();
            match &state.bound_account_id {
                None => return,
                Some(bound) if bound.as_deref() == user_id => return,
                Some(_) => {}
            }
            if !self.store.lock().configured() {
                return;
            }
            state.runtime_generation += 1;
            self.store.lock().unbind_active_host();
            state.status = initial_host_status(None, self.options.unattended);
        }
        self.emit_changed();
    }

    pub fn account_applied(&self) -> bool {
        self.state().bound_account_id.is_some()
    }

    /// `applySignedInAccount(user)`.
    pub async fn apply_signed_in_account(self: &Arc<Self>, user: Option<CentralUser>) -> HostResult<()> {
        let _operation = self.operation();
        self.remember_signed_in(user.clone());
        let next = user.as_ref().map(|user| user.id.clone());
        let configured = self.configured();
        let bound = self.state().bound_account_id.clone();
        if bound.as_ref() == Some(&next) && (configured || next.is_none()) {
            if let Some(user) = &user
                && configured
            {
                let changed = self.store.lock().sync_account(user)?;
                if changed {
                    self.ports.api.refresh_presence();
                }
            }
            return Ok(());
        }
        let previous_server_id = self.state().status.server_id.clone();
        if bound.is_some() {
            self.state().runtime_generation += 1;
            self.attempt_teardown(self.stop_serving().await);
            let pending = self.state().start_operation.as_ref().map(|(_, operation)| operation.clone());
            if let Some(pending) = pending {
                self.attempt_teardown(pending.await.map(|_| ()));
            }
            self.attempt_teardown(self.stop_serving().await);
        }
        let mut activated = false;
        let outcome = async {
            if let Some(user) = &user
                && self.signed_in_account_id().await.as_deref() != Some(user.id.as_str())
            {
                return Ok(());
            }
            match &user {
                Some(user) => self.store.lock().activate_account(user)?,
                None => self.store.lock().deactivate()?,
            }
            activated = true;
            Ok(())
        }
        .await;
        self.state().bound_account_id = if activated { Some(next) } else { None };
        self.publish_active_host(previous_server_id.as_deref());
        outcome
    }

    fn attempt_teardown(&self, outcome: HostResult<()>) {
        if let Err(error) = outcome {
            tracing::error!(error = %error.message, "Unable to stop the host runtime while switching accounts");
        }
    }

    /// `#publishActiveHost(previousServerId)`.
    fn publish_active_host(&self, previous_server_id: Option<&str>) {
        let identity = self.identity();
        match &identity {
            Some(identity) if Some(identity.server_id.as_str()) == previous_server_id => {
                self.set_status(StatusPatch {
                    configured: Some(true),
                    server_name: Some(Some(identity.server_name.clone())),
                    logo_url: Some(identity_logo_url(identity)),
                    appearance: Some(identity.appearance.clone()),
                    enabled_on_launch: Some(identity.enabled_on_launch),
                    ..StatusPatch::default()
                });
            }
            _ => self.reset_status(identity.as_ref()),
        }
        if identity.is_some() {
            self.ports.api.refresh_presence();
            self.ports.api.refresh_identity();
            self.ports.api.refresh_appearance();
        }
    }

    /// The automatic publish after the account is applied (at the start and at each sign-in). "Publish this server" is
    /// on by default: a signed-in account gets this computer published at once, so that it shows in the server menu
    /// and on "My computers" of the other computers of the account. When this computer has no host of the signed-in
    /// account (a first sign-in, or a sign-in with another account than the one of the saved host), a new host is made
    /// for it. The host of an older account stays in the file for that account: the account service binds a server to
    /// its owner account, so it cannot simply move. When the owner turned the switch off by hand, nothing is done; this
    /// includes a host that a release before the automatic publish left with the switch off.
    /// Without an account (and for the local server child) only a host that was published before is started again.
    pub async fn publish_for_account(self: &Arc<Self>) -> HostResult<()> {
        let republish_only = async {
            let status = self.get_status();
            if status.configured && status.enabled_on_launch {
                self.start(true).await?;
            }
            Ok(())
        };
        if self.options.password_owner || self.options.local_development_host || self.options.unattended {
            return republish_only.await;
        }
        let Ok(user) = self.signed_in_user().await else { return republish_only.await };
        if self.state().bound_account_id != Some(Some(user.id.clone())) {
            return Ok(());
        }
        if !self.configured() {
            let name = self.new_host_name();
            tracing::info!("Publishing this computer for the signed-in account (new server)");
            self.configure(&name, None, true).await?;
            if !self.configured() {
                return Ok(());
            }
        } else {
            let mut store = self.store.lock();
            store.keep_earlier_publish_choice()?;
            if store.publish_turned_off() {
                return Ok(());
            }
        }
        self.start(true).await?;
        Ok(())
    }

    /// The name of a new host: the name of this computer, else the name of the host of an older account, else a
    /// fixed name. A name must have 6 to 32 characters and give a valid host name.
    fn new_host_name(&self) -> String {
        let valid = |name: String| {
            let name: String = js_trim(&name).chars().take(32).collect();
            let name = js_trim(&name).to_string();
            codebot_team::store::validate_server_name(&name).is_ok().then_some(name)
        };
        computer_name()
            .and_then(valid)
            .or_else(|| self.store.lock().other_account_host_name().and_then(valid))
            .unwrap_or_else(|| "My computer".to_string())
    }

    /// `getMobileConnectHost()`.
    pub fn get_mobile_connect_host(&self) -> Option<Value> {
        self.identity().map(|identity| json!({ "hostId": identity.server_id, "fingerprint": identity.fingerprint }))
    }

    // ------------------------------------------------------------------------------------ configure, identity

    /// `configure(input, background)`.
    pub async fn configure(
        self: &Arc<Self>,
        server_name: &str,
        logo: Option<Option<AvatarImage>>,
        background: bool,
    ) -> HostResult<Value> {
        let _operation = self.operation();
        let account = self.signed_in_user().await?;
        let identity =
            self.store.lock().configure_with_account(server_name, &account, logo.as_ref().and_then(Option::as_ref))?;
        if self.signed_in_account_id().await.as_deref() != Some(account.id.as_str()) {
            self.store.lock().unbind_active_host();
            self.reset_status(None);
            return Err(HostError::text("error.team.accountChangedDuringCreate"));
        }
        if !self.is_active_host(&identity.server_id) {
            return Ok(self.status_value());
        }
        self.set_status(StatusPatch {
            phase: Some(HostPhase::Idle),
            configured: Some(true),
            server_id: Some(Some(identity.server_id.clone())),
            server_name: Some(Some(identity.server_name.clone())),
            logo_url: Some(identity_logo_url(&identity)),
            appearance: Some(identity.appearance.clone()),
            enabled_on_launch: Some(false),
            message: Some(None),
            ..StatusPatch::default()
        });
        self.ports.api.refresh_presence();
        self.ports.api.refresh_identity();
        let owner_membership_id = self.required_owner_member_id()?;
        let attempt: HostResult<Option<Value>> = async {
            if !self.is_active_host(&identity.server_id) {
                return Ok(Some(self.status_value()));
            }
            self.register_remote_host(&owner_membership_id, background).await?;
            if let Some(logo) = &logo
                && self.is_active_host(&identity.server_id)
            {
                self.update_remote_host_logo(&identity.server_id, logo.clone(), identity.logo_version.clone()).await?;
            }
            if !self.is_active_host(&identity.server_id) {
                return Ok(Some(self.status_value()));
            }
            self.set_status(StatusPatch {
                api_url: Some(None),
                message: Some(Some(text("status.host.registered"))),
                ..StatusPatch::default()
            });
            Ok(None)
        }
        .await;
        match attempt {
            Err(error) if background => Err(error),
            Err(error) => {
                if self.is_active_host(&identity.server_id) {
                    self.set_status(StatusPatch {
                        phase: Some(HostPhase::Error),
                        message: Some(Some(error.message)),
                        ..StatusPatch::default()
                    });
                }
                Ok(self.status_value())
            }
            Ok(Some(status)) => Ok(status),
            Ok(None) => Ok(self.status_value()),
        }
    }

    async fn update_remote_host_logo(
        &self,
        server_id: &str,
        logo: Option<AvatarImage>,
        version: Option<String>,
    ) -> HostResult<()> {
        let image = logo.map(|logo| (logo.mime_type, logo.bytes));
        self.services.account().update_remote_host_logo(server_id, image, version).await.map_err(from_service)?;
        Ok(())
    }

    /// `updateIdentity(input)`: `server_name`, `logo` (`Some(None)` removes it), `appearance` (`Some(None)` removes
    /// it).
    pub async fn update_identity(
        self: &Arc<Self>,
        server_name: Option<String>,
        logo: Option<Option<AvatarImage>>,
        appearance: Option<Option<Value>>,
    ) -> HostResult<Value> {
        let _operation = self.operation();
        let password_owner = self.options.password_owner;
        if !password_owner {
            let user = self.signed_in_user().await?;
            self.store.lock().assert_owner_account(&user)?;
        }
        let appearance_changed = appearance.is_some();
        let identity = self.store.lock().update_identity_with_logo(
            server_name.as_deref(),
            logo.as_ref().map(Option::as_ref),
            appearance,
        )?;
        if !self.is_active_host(&identity.server_id) {
            return Ok(self.status_value());
        }
        self.set_status(StatusPatch {
            server_name: Some(Some(identity.server_name.clone())),
            logo_url: Some(identity_logo_url(&identity)),
            appearance: Some(identity.appearance.clone()),
            message: Some(Some(text("status.host.identityUpdated"))),
            ..StatusPatch::default()
        });
        self.ports.api.refresh_identity();
        if appearance_changed {
            self.ports.api.refresh_appearance();
        }
        if password_owner {
            return Ok(self.status_value());
        }
        let owner_membership_id = self.required_owner_member_id()?;
        self.register_remote_host(&owner_membership_id, false).await?;
        if let Some(logo) = logo
            && self.is_active_host(&identity.server_id)
        {
            self.update_remote_host_logo(&identity.server_id, logo, identity.logo_version.clone()).await?;
        }
        if appearance_changed && self.is_active_host(&identity.server_id) {
            let appearance = identity.appearance.clone().unwrap_or(Value::Null);
            self.services
                .account()
                .update_remote_host_appearance(&identity.server_id, appearance)
                .await
                .map_err(from_service)?;
        }
        Ok(self.status_value())
    }

    pub async fn peer_account_host_id(&self) -> Option<String> {
        if self.options.password_owner {
            return None;
        }
        let user = self.signed_in_user().await.ok()?;
        self.store.lock().assert_owner_account(&user).ok()?;
        self.identity().map(|identity| identity.server_id)
    }

    /// `rotateIdentityKey()`.
    pub async fn rotate_identity_key(self: &Arc<Self>) -> HostResult<Value> {
        let _operation = self.operation();
        self.rotate_key().await?;
        Ok(self.status_value())
    }

    /// `#rotateKey()`: the new public key.
    async fn rotate_key(&self) -> HostResult<String> {
        let user = self.signed_in_user().await?;
        self.store.lock().assert_owner_account(&user)?;
        let (handover, result) = {
            let _lock = self.host_key_lock.lock().await;
            let handover = self.store.lock().begin_key_rotation()?;
            let result = self.resolve_pending_key_rotation().await?;
            (handover, result)
        };
        let public_key = handover.get("publicKey").and_then(Value::as_str).unwrap_or_default().to_string();
        let host_id = handover.get("hostId").and_then(Value::as_str).unwrap_or_default().to_string();
        if result != "accepted" || self.identity().map(|identity| identity.public_key) != Some(public_key.clone()) {
            return Err(HostError::text("error.host.keyRotationRefused"));
        }
        if self.is_active_host(&host_id) {
            self.set_status(StatusPatch {
                message: Some(Some(text("status.host.keyRotated"))),
                ..StatusPatch::default()
            });
            self.ports.api.refresh_identity();
        }
        self.services.servers().request_directory_refresh().await;
        Ok(public_key)
    }

    /// `#resolvePendingKeyRotation()`: `accepted`, `refused` or `none`.
    async fn resolve_pending_key_rotation(&self) -> HostResult<&'static str> {
        let Some(handover) = self.store.lock().pending_key_handover() else { return Ok("none") };
        let host_id = handover.get("hostId").and_then(Value::as_str).unwrap_or_default().to_string();
        let public_key = handover.get("publicKey").and_then(Value::as_str).unwrap_or_default().to_string();
        let result =
            self.services.account().hand_over_remote_host_key(&host_id, handover).await.map_err(from_service)?;
        if result == "accepted" {
            self.store.lock().complete_key_rotation(&public_key)?;
            Ok("accepted")
        } else {
            self.store.lock().discard_key_rotation(&public_key)?;
            Ok("refused")
        }
    }

    /// `#registerRemoteHost(register, ownerMembershipId, automatic)` (under the host key lock).
    async fn register_remote_host(&self, owner_membership_id: &str, automatic: bool) -> HostResult<()> {
        let _lock = self.host_key_lock.lock().await;
        self.resolve_pending_key_rotation().await?;
        let Some(identity) = self.identity() else { return Ok(()) };
        let mut input = Map::new();
        input.insert("hostId".into(), Value::String(identity.server_id));
        input.insert("name".into(), Value::String(identity.server_name));
        input.insert("ownerMembershipId".into(), Value::String(owner_membership_id.to_string()));
        input.insert("devicePublicKey".into(), Value::String(identity.public_key));
        if automatic {
            input.insert("automatic".into(), Value::Bool(true));
        }
        self.services.account().register_remote_host(Value::Object(input)).await.map_err(from_service)?;
        Ok(())
    }

    /// Gets this computer a new credential at the account service, which then refuses the old one. For the switch of
    /// access before sign-in, which puts a copy of it outside the app: a copy that somebody kept is then of no use.
    /// Without a connection the old one is forgotten here, and the next registration (at the next start at the
    /// latest) replaces it at the service.
    pub async fn renew_host_credential(&self) -> HostResult<()> {
        let Some(host_id) = self.peer_account_host_id().await else { return Ok(()) };
        let owner = self.required_owner_member_id()?;
        self.services.account().forget_host_credential(&host_id).await;
        self.register_remote_host(&owner, true).await
    }

    /// `register()`.
    pub async fn register(self: &Arc<Self>) -> HostResult<()> {
        let bound = self.state().bound_account_id.clone();
        if bound != Some(self.signed_in_account_id().await) {
            return Ok(());
        }
        if !self.configured() {
            self.configure("CodeBot", None, true).await?;
            return Ok(());
        }
        let user = self.signed_in_user().await?;
        self.store.lock().assert_owner_account(&user)?;
        let owner = self.required_owner_member_id()?;
        self.register_remote_host(&owner, true).await
    }

    /// `refreshRegistration()`.
    pub async fn refresh_registration(&self) -> HostResult<()> {
        let user = self.signed_in_user().await?;
        self.store.lock().assert_owner_account(&user)?;
        let public_key = self.identity().map(|identity| identity.public_key);
        let owner = self.required_owner_member_id()?;
        self.register_remote_host(&owner, false).await?;
        if let Some(identity) = self.identity()
            && Some(&identity.public_key) != public_key.as_ref()
            && self.is_active_host(&identity.server_id)
        {
            self.ports.api.refresh_identity();
        }
        Ok(())
    }

    // ------------------------------------------------------------------------------------------- start, stop

    /// `start(automatic)`.
    pub async fn start(self: &Arc<Self>, automatic: bool) -> HostResult<Value> {
        let pending = self.state().start_operation.as_ref().map(|(_, operation)| operation.clone());
        if let Some(pending) = pending {
            let joined = pending.await?;
            let removed = joined.get("message").and_then(Value::as_str) == Some(text("status.host.removed").as_str());
            if automatic || !removed {
                return Ok(joined);
            }
            let again = self.state().start_operation.as_ref().map(|(_, operation)| operation.clone());
            if let Some(again) = again {
                return again.await;
            }
        }
        let number = self.start_numbers.fetch_add(1, Ordering::SeqCst);
        let this = Arc::clone(self);
        let operation: StartFuture = async move {
            let outcome = {
                let _operation = this.operation();
                this.start_runtime_operation(automatic).await
            };
            let mut state = this.state();
            if state.start_operation.as_ref().is_some_and(|(current, _)| *current == number) {
                state.start_operation = None;
            }
            drop(state);
            if outcome.is_ok() {
                this.ports.members.people_changed();
            }
            outcome
        }
        .boxed()
        .shared();
        self.state().start_operation = Some((number, operation.clone()));
        // `Effect.forkIn(..., runtime.scope)`: the start goes on when the caller stops waiting.
        tokio::spawn(operation.clone());
        let outcome = operation.await;
        if std::mem::take(&mut self.state().start_again_later) {
            self.publish_until_the_link_works();
        }
        outcome
    }

    /// `#cancelSupersededStartEffect(generation)`.
    async fn cancel_superseded_start(&self, generation: u64) -> HostResult<bool> {
        if generation == self.state().runtime_generation {
            return Ok(false);
        }
        self.stop_runtime().await?;
        Ok(true)
    }

    /// `#startRuntimeOperation(automatic)`.
    async fn start_runtime_operation(&self, automatic: bool) -> HostResult<Value> {
        if !self.configured() {
            return Err(HostError::text("error.host.nameBeforePublish"));
        }
        {
            let state = self.state();
            let phase = state.status.phase;
            if (phase == HostPhase::Online && state.web_rtc_online)
                || phase == HostPhase::Starting
                || phase == HostPhase::Stopping
            {
                drop(state);
                return Ok(self.status_value());
            }
        }
        let generation = {
            let mut state = self.state();
            state.runtime_generation += 1;
            state.runtime_generation
        };
        let user = self.signed_in_user().await?;
        self.store.lock().assert_owner_account(&user)?;
        if self.store.lock().sync_account(&user)? {
            self.ports.api.refresh_presence();
        }
        self.set_status(StatusPatch {
            phase: Some(HostPhase::Starting),
            message: Some(Some(text("status.host.starting"))),
            ..StatusPatch::default()
        });
        let attempt = self.start_attempt(generation, automatic).await;
        let error = match attempt {
            Ok(Some(status)) => return Ok(status),
            Ok(None) => return Ok(self.status_value()),
            Err(error) => error,
        };
        if generation != self.state().runtime_generation {
            self.stop_runtime().await?;
            return Ok(self.status_value());
        }
        self.stop_runtime().await?;
        // `isOwnerChangedRefusal(error) && #adoptTransferredOwnership(null)`: the app has no transferred owner session
        // (`requestTransferredOwnerSession` is a server mode option), so the adoption is false.
        if automatic && error.code.as_deref() == Some("host_removed") {
            if generation != self.state().runtime_generation {
                return Ok(self.status_value());
            }
            if let Some(server_id) = self.identity().map(|identity| identity.server_id) {
                self.store.lock().set_enabled_on_launch(&server_id, false)?;
                // The account removed this server: do not publish it again by itself.
                self.store.lock().set_publish_turned_off(&server_id, true)?;
            }
            if generation != self.state().runtime_generation {
                return Ok(self.status_value());
            }
            self.set_status(StatusPatch {
                phase: Some(HostPhase::Idle),
                enabled_on_launch: Some(false),
                api_online: Some(false),
                api_url: Some(None),
                message: Some(Some(text("status.host.removed"))),
                ..StatusPatch::default()
            });
            return Ok(self.status_value());
        }
        self.state().start_again_later = error.status.is_none_or(|status| status >= 500 || status == 408 || status == 429);
        self.set_status(StatusPatch {
            phase: Some(HostPhase::Error),
            api_online: Some(false),
            api_url: Some(None),
            message: Some(Some(error.message)),
            ..StatusPatch::default()
        });
        Ok(self.status_value())
    }

    /// The `attempt1` block of `#startRuntimeOperation`: `Some(status)` when it returned early.
    async fn start_attempt(&self, generation: u64, automatic: bool) -> HostResult<Option<Value>> {
        let api_port = self.ports.api.start().await?;
        if self.cancel_superseded_start(generation).await? {
            return Ok(Some(self.status_value()));
        }
        let Some(identity) = self.identity() else { return Err(HostError::text("error.host.nameBeforePublish")) };
        let Some(gateway) = self.ports.webrtc.clone() else {
            return Err(HostError::text("error.host.webRtcNotConfigured"));
        };
        let prepare = Arc::clone(&gateway);
        tokio::spawn(async move {
            let _ = prepare.prepare().await;
        });
        let owner = self.required_owner_member_id()?;
        self.register_remote_host(&owner, automatic).await?;
        if self.cancel_superseded_start(generation).await? {
            return Ok(Some(self.status_value()));
        }
        let server_id = identity.server_id.clone();
        let sync_members = async {
            if !self.uses_account_directory() {
                return Ok(());
            }
            let _writes = self.member_writes.lock().await;
            let members = self.list_remote_members(&server_id).await?;
            self.sync_remote_directory(&server_id, &members, None).await
        };
        let failed_signal_url = self.state().unreached_signal_url.clone();
        let home = Some(crate::webrtc::with_preferred_home(
            self.signal_home.get(),
            match &failed_signal_url {
                Some(url) => json!({ "failedSignalUrl": url }),
                None => json!({}),
            },
        ));
        let account = self.services.account();
        let ticket = async { account.issue_remote_host_ticket(&server_id, home).await.map_err(from_service) };
        let ((), bootstrap) = futures_util::try_join!(sync_members, ticket)?;
        if self.cancel_superseded_start(generation).await? {
            return Ok(Some(self.status_value()));
        }
        let signal_url = bootstrap.get("signalUrl").and_then(Value::as_str).unwrap_or_default().to_string();
        let ticket = bootstrap.get("ticket").and_then(Value::as_str).unwrap_or_default().to_string();
        if let Err(error) = gateway.start(server_id.clone(), signal_url.clone(), ticket, api_port).await {
            self.state().unreached_signal_url = Some(signal_url);
            return Err(error);
        }
        {
            let mut state = self.state();
            state.unreached_signal_url = None;
            state.web_rtc_online = true;
        }
        if self.cancel_superseded_start(generation).await? {
            return Ok(Some(self.status_value()));
        }
        self.set_status(StatusPatch {
            api_url: Some(Some(signal_url)),
            api_online: Some(true),
            message: Some(Some(text("status.host.ready"))),
            ..StatusPatch::default()
        });
        if self.cancel_superseded_start(generation).await? {
            return Ok(Some(self.status_value()));
        }
        self.store.lock().set_enabled_on_launch(&server_id, true)?;
        if self.cancel_superseded_start(generation).await? {
            return Ok(Some(self.status_value()));
        }
        self.set_status(StatusPatch {
            phase: Some(HostPhase::Online),
            enabled_on_launch: Some(true),
            ..StatusPatch::default()
        });
        Ok(None)
    }

    /// `startLoopbackOnly()` (the local server child): the Team API on this computer only. The Team API of the Rust
    /// app has no listener yet (`LocalTeamApi`), so the address is `null` until it gives a port.
    pub async fn start_loopback_only(&self) -> HostResult<Value> {
        let _operation = self.operation();
        if !self.configured() {
            return Err(HostError::plain("Name this CodeBot before starting local development."));
        }
        if self.state().status.phase == HostPhase::Online {
            return Ok(self.status_value());
        }
        let api_port = self.ports.api.start().await?;
        self.set_status(StatusPatch {
            phase: Some(HostPhase::Online),
            api_url: Some(api_port.map(|port| format!("http://localhost:{port}"))),
            api_online: Some(true),
            message: Some(Some("Local development host is ready.".into())),
            ..StatusPatch::default()
        });
        Ok(self.status_value())
    }

    /// `publishLocalServer()`: the WebRTC host of the local server child, after the desktop app published it.
    pub async fn publish_local_server(&self) -> HostResult<()> {
        let _publish = self.local_publish.lock().await;
        let (Some(gateway), Some(identity), Some(api_port)) =
            (self.ports.webrtc.clone(), self.identity(), self.ports.api.port())
        else {
            return Err(HostError::text("error.host.webRtcNotConfigured"));
        };
        let online = self.state().web_rtc_online;
        if online {
            if self.state().status.phase != HostPhase::Error {
                return Ok(());
            }
            self.state().web_rtc_online = false;
            gateway.stop().await?;
        }
        let home = crate::webrtc::with_preferred_home(
            self.signal_home.get(),
            match self.state().unreached_signal_url.clone() {
                Some(url) => json!({ "failedSignalUrl": url }),
                None => json!({}),
            },
        );
        let bootstrap = self
            .services
            .account()
            .issue_remote_host_ticket(&identity.server_id, Some(home))
            .await
            .map_err(from_service)?;
        let signal_url = bootstrap.get("signalUrl").and_then(Value::as_str).unwrap_or_default().to_string();
        let ticket = bootstrap.get("ticket").and_then(Value::as_str).unwrap_or_default().to_string();
        if let Err(error) = gateway.start(identity.server_id, signal_url.clone(), ticket, Some(api_port)).await {
            self.state().unreached_signal_url = Some(signal_url);
            return Err(error);
        }
        let failed = {
            let mut state = self.state();
            state.unreached_signal_url = None;
            state.web_rtc_online = true;
            state.status.phase == HostPhase::Error
        };
        if failed {
            self.set_status(StatusPatch {
                phase: Some(HostPhase::Online),
                api_online: Some(true),
                message: Some(None),
                ..StatusPatch::default()
            });
        }
        Ok(())
    }

    /// `unpublishLocalServer()`.
    pub async fn unpublish_local_server(&self) -> HostResult<()> {
        let _publish = self.local_publish.lock().await;
        {
            let mut state = self.state();
            if !state.web_rtc_online {
                return Ok(());
            }
            state.web_rtc_online = false;
        }
        self.ports.api.end_all_tools();
        let stopped = match &self.ports.webrtc {
            Some(gateway) => gateway.stop().await,
            None => Ok(()),
        };
        self.ports.api.end_all_tools();
        stopped
    }

    async fn stop_serving(&self) -> HostResult<()> {
        self.ports.api.end_all_tools();
        let stopped = self.stop_runtime().await;
        self.ports.api.end_all_tools();
        stopped
    }

    /// `#stopRuntime()`: the WebRTC gateway, then the Team API.
    async fn stop_runtime(&self) -> HostResult<()> {
        self.state().web_rtc_online = false;
        let gateway = match &self.ports.webrtc {
            Some(gateway) => gateway.stop().await,
            None => Ok(()),
        };
        let api = self.ports.api.stop().await;
        gateway.and(api)
    }

    /// `stop(persistPreference)`.
    pub async fn stop(self: &Arc<Self>, persist_preference: bool) -> HostResult<Value> {
        let _operation = self.operation();
        if self.state().status.phase == HostPhase::Unconfigured {
            return Ok(self.status_value());
        }
        let server_id = self.identity().map(|identity| identity.server_id);
        self.state().runtime_generation += 1;
        if persist_preference {
            let user = self.signed_in_user().await?;
            self.store.lock().assert_owner_account(&user)?;
        }
        self.set_status(StatusPatch {
            phase: Some(HostPhase::Stopping),
            message: Some(Some(text("status.host.stopping"))),
            ..StatusPatch::default()
        });
        self.stop_serving().await?;
        let pending = self.state().start_operation.as_ref().map(|(_, operation)| operation.clone());
        if let Some(pending) = pending {
            pending.await?;
        }
        self.stop_serving().await?;
        if self.identity().map(|identity| identity.server_id) != server_id {
            return Ok(self.status_value());
        }
        if persist_preference && let Some(server_id) = &server_id {
            self.store.lock().set_enabled_on_launch(server_id, false)?;
            // The owner turned "Publish this server" off: the automatic publish at sign-in respects it.
            self.store.lock().set_publish_turned_off(server_id, true)?;
        }
        let enabled = if persist_preference { false } else { self.state().status.enabled_on_launch };
        self.set_status(StatusPatch {
            phase: Some(HostPhase::Idle),
            enabled_on_launch: Some(enabled),
            api_url: Some(None),
            api_online: Some(false),
            message: Some(Some(text("status.host.private"))),
            ..StatusPatch::default()
        });
        Ok(self.status_value())
    }

    /// `shutdown()`: `stop(false)`, then the wait for the running operations. Later calls wait for the first.
    pub async fn shutdown(self: &Arc<Self>) -> HostResult<()> {
        let existing = self.state().shutdown.clone();
        if let Some(existing) = existing {
            return existing.await;
        }
        let this = Arc::clone(self);
        let shutdown = async move {
            let stopped = this.stop(false).await.map(|_| ());
            loop {
                let done = this.operations_done.notified();
                if this.operations.load(Ordering::SeqCst) == 0 {
                    break;
                }
                done.await;
            }
            stopped
        }
        .boxed()
        .shared();
        self.state().shutdown = Some(shutdown.clone());
        shutdown.await
    }

    // ------------------------------------------------------------------------------------------------ members

    async fn list_remote_members(&self, host_id: &str) -> HostResult<Vec<RemoteDirectoryMember>> {
        // `listRemoteMembers: localServerChild ? () => localServerMembers.list() : centralAuth.listRemoteMembers`.
        let parent = if self.options.password_owner { self.services.parent() } else { None };
        let members = match parent {
            Some(parent) => parent.list_members().await.map_err(from_service)?,
            None => self.services.account().list_remote_members(host_id).await.map_err(from_service)?,
        };
        members
            .iter()
            .map(|member| directory_member(member).ok_or_else(|| HostError::plain("Invalid remote member.")))
            .collect()
    }

    /// The remote members as `TeamMemberSummary` (`listMembers`; `chatColor` only when it is a known color).
    fn remote_member_value(member: &RemoteDirectoryMember, with_color: bool) -> HostResult<Value> {
        let mut entry = Map::new();
        entry.insert("id".into(), json!(member.membership_id));
        entry.insert("username".into(), json!(member.email));
        entry.insert("email".into(), json!(member.email));
        entry.insert("name".into(), json!(member.name));
        entry.insert("avatarUrl".into(), json!(member.avatar_url));
        if with_color && let Some(Some(color)) = &member.chat_color && is_avatar_color(Some(color)) {
            entry.insert("chatColor".into(), json!(color));
        }
        entry.insert("role".into(), json!(role_text(member.role)));
        entry.insert("createdAt".into(), json!(iso_of(member.created_at)?));
        entry.insert("disabled".into(), json!(!member.active));
        Ok(Value::Object(entry))
    }

    fn stored_members(&self) -> Vec<MemberSummary> {
        self.store.lock().list_stored_members()
    }

    fn local_members(&self) -> HostResult<Value> {
        let members = self.store.lock().list_members()?;
        Ok(serde_json::to_value(members).unwrap_or(Value::Null))
    }

    /// `listMembers()`.
    pub async fn list_members(&self) -> HostResult<Value> {
        let _writes = self.member_writes.lock().await;
        let _operation = self.operation();
        let host_id = self.identity().map(|identity| identity.server_id);
        if let Some(host_id) = host_id.filter(|_| self.uses_account_directory()) {
            let members = self.list_remote_members(&host_id).await?;
            if !self.is_active_host(&host_id) {
                return self.local_members();
            }
            self.sync_remote_directory(&host_id, &members, None).await?;
            if !self.is_active_host(&host_id) {
                return self.local_members();
            }
            return members.iter().map(|member| Self::remote_member_value(member, true)).collect::<HostResult<_>>().map(Value::Array);
        }
        self.local_members()
    }

    /// Reads the members from the account for a list of people. A slow account does not hold the list: the reading then
    /// goes on by itself, and the next list has its result.
    pub async fn refresh_members(self: &Arc<Self>) {
        let host = Arc::clone(self);
        let reading = tokio::spawn(async move {
            if let Err(error) = host.list_members().await {
                tracing::warn!(error = %error.message, "The members were not read from the account.");
            }
        });
        let _ = tokio::time::timeout(MEMBERS_WAIT, reading).await;
    }

    /// `#auditMembers(hostId, before, by)`.
    fn audit_members(&self, host_id: &str, before: &[MemberSummary], by: Option<&AuditActor>) {
        let changes = member_audit_changes(before, &self.stored_members());
        let is_theirs = |change: &Value| {
            change.pointer("/change/member/id").and_then(Value::as_str).is_some()
                && change.pointer("/change/member/id").and_then(Value::as_str) == by.map(|by| by.member_id.as_str())
        };
        let (theirs, others): (Vec<Value>, Vec<Value>) = changes.into_iter().partition(is_theirs);
        for (actor, list) in [(None, others), (by.and_then(|by| by.actor.clone()), theirs)] {
            if list.is_empty() {
                continue;
            }
            if let Err(error) = self.ports.members.record_audit(host_id, actor, list) {
                tracing::warn!(error = %error.message, "The server audit log did not save.");
            }
        }
    }

    /// `#syncRemoteDirectory(hostId, members, by)`.
    async fn sync_remote_directory(
        &self,
        host_id: &str,
        members: &[RemoteDirectoryMember],
        by: Option<&AuditActor>,
    ) -> HostResult<()> {
        let before = self.stored_members();
        let synced = self.store.lock().sync_remote_directory(host_id, members, self.options.password_owner)?;
        let closed = synced.closed;
        self.audit_members(host_id, &before, by);
        for session_id in &closed {
            self.close_local_session(session_id).await?;
        }
        if !members.is_empty() {
            for member_id in &synced.without_access {
                self.forget_member(Some(host_id), member_id);
            }
            let kept = self.kept_guest.lock().unwrap_or_else(PoisonError::into_inner).clone();
            for member_id in synced.newly_removed.iter().filter(|id| kept.as_deref() != Some(id.as_str())) {
                let email = before.iter().find(|member| member.id == *member_id).and_then(|member| member.email.clone());
                if let Some(email) = email {
                    self.ports.members.end_guest_access(email).await;
                }
            }
        }
        if !closed.is_empty() || before != self.stored_members() {
            self.ports.api.refresh_presence();
        }
        self.ports.members.people_changed();
        Ok(())
    }

    /// `applyAccountDirectory(members)`.
    pub async fn apply_account_directory(&self, members: &[Value]) -> HostResult<()> {
        let _writes = self.member_writes.lock().await;
        let _end = AccessEndGuard(self);
        let Some(host_id) = self.identity().map(|identity| identity.server_id) else { return Ok(()) };
        let members = members
            .iter()
            .map(|member| directory_member(member).ok_or_else(|| HostError::plain("Invalid remote member.")))
            .collect::<HostResult<Vec<_>>>()?;
        self.sync_remote_directory(&host_id, &members, None).await?;
        self.ports.api.refresh_presence();
        Ok(())
    }

    /// `#ownerActor()`.
    fn owner_actor(&self) -> Option<Value> {
        self.stored_members().iter().find(|member| member.role == TeamRole::Owner).map(audit_name)
    }

    /// The hook that starts the access end (stop the work and clear the queue of a person who lost access). The first
    /// hook stays.
    pub fn on_access_end(&self, hook: Arc<dyn Fn() + Send + Sync>) {
        let _ = self.access_end.set(hook);
    }

    fn access_ended(&self) {
        if let Some(hook) = self.access_end.get() {
            hook();
        }
    }

    /// `updateMember(input, requestedBy)`.
    pub async fn update_member(
        &self,
        member_id: &str,
        role: Option<TeamRole>,
        disabled: Option<bool>,
        requested_by: Option<Value>,
    ) -> HostResult<Value> {
        let _writes = self.member_writes.lock().await;
        let _end = AccessEndGuard(self);
        let _operation = self.operation();
        let actor = requested_by.or_else(|| self.owner_actor());
        let by = AuditActor { actor, member_id: member_id.to_string() };
        let host_id = self.identity().map(|identity| identity.server_id);
        if let Some(host_id) = host_id.clone().filter(|_| self.uses_account_directory()) {
            let current = self.list_remote_members(&host_id).await?.into_iter().find(|m| m.membership_id == member_id);
            let Some(current) = current.filter(|member| member.role != TeamRole::Owner) else {
                return Err(HostError::text("error.host.memberNotFound"));
            };
            self.assert_still_active_host(&host_id)?;
            let next_role = role.unwrap_or(current.role);
            let account = self.services.account();
            if disabled == Some(true) {
                account.remove_remote_member(&host_id, member_id).await.map_err(from_service)?;
            } else {
                account
                    .update_remote_member(&host_id, member_id, &role_text(next_role), disabled == Some(false))
                    .await
                    .map_err(from_service)?;
            }
            self.assert_still_active_host(&host_id)?;
            let members = self.list_remote_members(&host_id).await?;
            let Some(updated) = members.iter().find(|member| member.membership_id == member_id).cloned() else {
                return Err(HostError::text("error.host.memberNotFound"));
            };
            self.sync_remote_directory(&host_id, &members, Some(&by)).await?;
            self.assert_still_active_host(&host_id)?;
            if updated.role != current.role || updated.active != current.active {
                self.revoke_member_sessions(member_id).await?;
            }
            return Self::remote_member_value(&updated, false);
        }
        let before = self.stored_members();
        let connected = self.store.lock().remote_sessions_of(member_id);
        let member = self.store.lock().update_member(member_id, role, disabled)?;
        if let Some(host_id) = &host_id {
            self.audit_members(host_id, &before, Some(&by));
        }
        let role_changed = before.iter().any(|known| known.id == member.id && known.role != member.role);
        if member.disabled || role_changed {
            self.ports.api.end_member_tools(&member.id);
            self.disconnect_sessions(&connected).await;
            self.ports.screen.revoke_member(member.id.clone()).await?;
        }
        if member.disabled {
            self.ports.browser.release_user_control_held_by(ControlHolder::Member(member.id.clone()));
        }
        if role.is_some() {
            self.ports.api.agent_access_changed();
        }
        self.ports.members.people_changed();
        self.ports.api.refresh_presence();
        Ok(serde_json::to_value(member).unwrap_or(Value::Null))
    }

    /// `removeMember(memberId, requestedBy)`.
    pub async fn remove_member(&self, member_id: &str, requested_by: Option<Value>) -> HostResult<()> {
        self.remove_member_with(member_id, requested_by, false).await
    }

    pub async fn remove_member_with(&self, member_id: &str, requested_by: Option<Value>, keep_guest_chats: bool) -> HostResult<()> {
        let _writes = self.member_writes.lock().await;
        let _end = AccessEndGuard(self);
        let _operation = self.operation();
        let actor = requested_by.or_else(|| self.owner_actor());
        let by = AuditActor { actor, member_id: member_id.to_string() };
        let host_id = self.identity().map(|identity| identity.server_id);
        let email = self.stored_members().into_iter().find(|member| member.id == member_id).and_then(|member| member.email);
        if let Some(host_id) = host_id.clone().filter(|_| self.uses_account_directory()) {
            self.services.account().remove_remote_member(&host_id, member_id).await.map_err(from_service)?;
            let members = self.list_remote_members(&host_id).await?;
            *self.kept_guest.lock().unwrap_or_else(PoisonError::into_inner) = Some(member_id.to_string());
            let synced = self.sync_remote_directory(&host_id, &members, Some(&by)).await;
            *self.kept_guest.lock().unwrap_or_else(PoisonError::into_inner) = None;
            synced?;
            self.revoke_member_sessions(member_id).await?;
            self.forget_member(Some(&host_id), member_id);
            if let Some(email) = email.filter(|_| !keep_guest_chats) {
                self.ports.members.end_guest_access(email).await;
            }
            return Ok(());
        }
        let before = self.stored_members();
        let connected = self.store.lock().remote_sessions_of(member_id);
        self.store.lock().remove_member(member_id)?;
        self.ports.api.end_member_tools(member_id);
        self.disconnect_sessions(&connected).await;
        if let Some(host_id) = &host_id {
            self.audit_members(host_id, &before, Some(&by));
        }
        self.forget_member(host_id.as_deref(), member_id);
        if let Some(email) = email.filter(|_| !keep_guest_chats) {
            self.ports.members.end_guest_access(email).await;
        }
        self.ports.members.people_changed();
        self.ports.screen.revoke_member(member_id.to_string()).await?;
        self.ports.browser.release_user_control_held_by(ControlHolder::Member(member_id.to_string()));
        self.ports.api.refresh_presence();
        Ok(())
    }

    /// `#forgetMemberRoles`, `#forgetNotificationLevels`, `#forgetSidebarPins` (failures are logged).
    fn forget_member(&self, host_id: Option<&str>, member_id: &str) {
        let stores = &self.ports.members;
        if let Some(host_id) = host_id
            && let Err(error) = stores.forget_member_roles(host_id, member_id)
        {
            tracing::warn!(error = %error.message, "The removed member's roles did not save.");
        }
        let owner = self.store.lock().owner_member_id();
        if owner.as_deref() == Some(member_id) {
            return;
        }
        if let Err(error) = stores.forget_notification_levels(member_id) {
            tracing::warn!(error = %error.message, "The removed member's notification levels did not save.");
        }
        if let Err(error) = stores.forget_sidebar_pins(member_id) {
            tracing::warn!(error = %error.message, "The removed member's pinned chats did not save.");
        }
    }

    /// `#revokeMemberSessions(memberId)`.
    pub(crate) async fn end_member_sessions(&self, member_id: &str) -> HostResult<()> {
        self.revoke_member_sessions(member_id).await
    }

    async fn revoke_member_sessions(&self, member_id: &str) -> HostResult<()> {
        self.ports.api.end_member_tools(member_id);
        let sessions = self.store.lock().list_sessions()?;
        for session in sessions.iter().filter(|session| session.member_id == member_id) {
            self.close_local_session(&session.id).await?;
            self.store.lock().revoke_session(&session.id)?;
        }
        self.ports.screen.revoke_member(member_id.to_string()).await?;
        self.ports.browser.release_user_control_held_by(ControlHolder::Member(member_id.to_string()));
        self.ports.api.refresh_presence();
        Ok(())
    }

    async fn disconnect_sessions(&self, session_ids: &[String]) {
        for session_id in session_ids {
            if let Err(error) = self.close_local_session(session_id).await {
                tracing::warn!(error = %error.message, "A connection of a member did not close.");
            }
        }
    }

    /// `#closeLocalSession(sessionId)`.
    async fn close_local_session(&self, session_id: &str) -> HostResult<()> {
        if let Some(gateway) = &self.ports.webrtc {
            gateway.revoke_session(session_id.to_string()).await?;
        }
        self.end_session_work(session_id).await
    }

    /// The remote desktop, the live views and the browser tab that a session holds end with it.
    async fn end_session_work(&self, session_id: &str) -> HostResult<()> {
        self.ports.api.end_session_tools(session_id);
        self.ports.screen.revoke_team_session(session_id.to_string()).await?;
        self.ports.browser.revoke_view_session(session_id.to_string()).await?;
        self.ports.browser.release_user_control_held_by(ControlHolder::Session(session_id.to_string()));
        Ok(())
    }

    /// `pathChanged(sessionId, lost)` of the gateway.
    pub fn session_path_changed(&self, session_id: &str, lost: bool) {
        self.ports.api.session_path_changed(session_id, lost);
    }

    /// `closeSession(sessionId)` of the gateway: the session ended for good.
    pub async fn session_closed(&self, session_id: &str) -> HostResult<()> {
        self.ports.api.session_closed(session_id);
        self.end_session_work(session_id).await
    }

    // ------------------------------------------------------------------------------------- sessions, invites

    /// `listSessions()`.
    pub fn list_sessions(&self) -> HostResult<Value> {
        let sessions = self.store.lock().list_sessions()?;
        Ok(serde_json::to_value(sessions).unwrap_or(Value::Null))
    }

    /// `#revokeWebRtcSession(sessionId)` (`onSessionRevoked` of the Team API): the account's end of the session and the
    /// gateway's, together.
    pub async fn revoke_web_rtc_session(&self, session_id: &str) -> HostResult<()> {
        let account = self.services.account();
        let end = async { account.end_remote_session(session_id).await.map_err(from_service) };
        let gateway = async {
            match &self.ports.webrtc {
                Some(gateway) => gateway.revoke_session(session_id.to_string()).await,
                None => Ok(()),
            }
        };
        let (ended, revoked) = futures_util::join!(end, gateway);
        ended?;
        revoked
    }

    /// `revokeSession(sessionId)`.
    pub async fn revoke_session(&self, session_id: &str) -> HostResult<()> {
        let _operation = self.operation();
        // `#revokeWebRtcSession`: the account's end of the session and the gateway's, together.
        let account = self.services.account();
        let end = async { account.end_remote_session(session_id).await.map_err(from_service) };
        let gateway = async {
            match &self.ports.webrtc {
                Some(gateway) => gateway.revoke_session(session_id.to_string()).await,
                None => Ok(()),
            }
        };
        let (ended, revoked) = futures_util::join!(end, gateway);
        ended?;
        revoked?;
        self.store.lock().revoke_session(session_id)?;
        self.end_session_work(session_id).await?;
        self.ports.api.refresh_presence();
        Ok(())
    }

    fn local_invites(&self) -> HostResult<Value> {
        let invites = self.store.lock().list_invites()?;
        Ok(serde_json::to_value(invites).unwrap_or(Value::Null))
    }

    /// `listInvites()`.
    pub async fn list_invites(&self) -> HostResult<Value> {
        let _operation = self.operation();
        let host_id = self.identity().map(|identity| identity.server_id);
        if let Some(host_id) = host_id
            && self.remote_invite_api_url().await.is_some()
        {
            let invites = self.services.account().list_remote_invites(&host_id).await.map_err(from_service)?;
            if !self.is_active_host(&host_id) {
                return self.local_invites();
            }
            let mut list = Vec::new();
            for invite in invites.iter().filter(|invite| invite.get("revokedAt").is_none_or(Value::is_null)) {
                let used_at = match invite.get("usedAt").and_then(Value::as_f64) {
                    Some(used) => Value::String(iso_of(used)?),
                    None => Value::Null,
                };
                let mut entry = Map::new();
                entry.insert("id".into(), invite.get("inviteId").cloned().unwrap_or(Value::Null));
                entry.insert("role".into(), invite.get("role").cloned().unwrap_or(Value::Null));
                entry.insert("email".into(), invite.get("email").cloned().unwrap_or(Value::Null));
                let expires = invite.get("expiresAt").and_then(Value::as_f64).unwrap_or(f64::NAN);
                entry.insert("expiresAt".into(), Value::String(iso_of(expires)?));
                entry.insert("usedAt".into(), used_at);
                entry.insert("permanent".into(), invite.get("permanent").cloned().unwrap_or(Value::Bool(false)));
                entry.insert("useCount".into(), invite.get("useCount").cloned().unwrap_or(json!(0)));
                list.push(Value::Object(entry));
            }
            return Ok(Value::Array(list));
        }
        self.local_invites()
    }

    /// `revokeInvite(inviteId)`.
    pub async fn revoke_invite(&self, invite_id: &str) -> HostResult<()> {
        if self.remote_invite_api_url().await.is_some() {
            return self.services.account().revoke_remote_invite(invite_id).await.map_err(from_service);
        }
        self.store.lock().revoke_invite(invite_id)?;
        Ok(())
    }

    /// `createInvite({ role, email?, permanent? })`.
    pub async fn create_invite(
        &self,
        role: TeamRole,
        email: Option<String>,
        permanent: Option<bool>,
    ) -> HostResult<Value> {
        let _operation = self.operation();
        let Some(identity) = self.identity() else { return Err(HostError::text("error.host.nameBeforePublish")) };
        let role_name = role_text(role);
        if let Some(api_url) = self.remote_invite_api_url().await {
            let self_hosted = invite::self_hosted_api_origin(Some(&api_url));
            let delivers_email = self_hosted.is_none() && api_url.starts_with("https://");
            let mut input = Map::new();
            input.insert("role".into(), Value::String(role_name.clone()));
            if let Some(email) = &email {
                input.insert("email".into(), Value::String(email.clone()));
            }
            if let Some(permanent) = permanent {
                input.insert("permanent".into(), Value::Bool(permanent));
            }
            let account = self.services.account();
            let invite = account.create_remote_invite(&identity.server_id, Value::Object(input)).await.map_err(from_service)?;
            let made = async {
                self.assert_still_active_host(&identity.server_id)?;
                let token = invite.get("token").and_then(Value::as_str).unwrap_or_default();
                let payload = invite::InvitePayload {
                    api_url: api_url.clone(),
                    server_id: identity.server_id.clone(),
                    fingerprint: identity.fingerprint.clone(),
                    token: token.to_string(),
                };
                let options = invite::InviteOptions {
                    allow_local_development_api_url: cfg!(debug_assertions),
                    self_hosted_api_origin: self_hosted,
                };
                let invite_url = invite::create_invite_url(&payload, &options).map_err(HostError::plain)?;
                let expires = invite.get("expiresAt").and_then(Value::as_f64).unwrap_or(f64::NAN);
                let mut result = Map::new();
                result.insert("id".into(), invite.get("inviteId").cloned().unwrap_or(Value::Null));
                result.insert("role".into(), Value::String(role_name.clone()));
                result.insert("expiresAt".into(), Value::String(iso_of(expires)?));
                result.insert("usedAt".into(), Value::Null);
                result.insert("inviteUrl".into(), Value::String(invite_url.clone()));
                result.insert("email".into(), email.clone().map_or(Value::Null, Value::String));
                result.insert("permanent".into(), invite.get("permanent").cloned().unwrap_or(Value::Bool(false)));
                result.insert("useCount".into(), invite.get("useCount").cloned().unwrap_or(json!(0)));
                if let Some(email) = email.as_ref().filter(|_| delivers_email) {
                    account
                        .send_team_invite_email(json!({
                            "email": email,
                            "serverName": identity.server_name,
                            "inviteUrl": invite_url,
                            "role": role_name,
                        }))
                        .await
                        .map_err(from_service)?;
                }
                self.assert_still_active_host(&identity.server_id)?;
                Ok(Value::Object(result))
            }
            .await;
            if made.is_err() && self.is_active_host(&identity.server_id) {
                let invite_id = invite.get("inviteId").and_then(Value::as_str).unwrap_or_default();
                if let Err(error) = account.revoke_remote_invite(invite_id).await {
                    tracing::warn!(error = %error.message, "An unfinished invitation was not revoked.");
                }
            }
            return made;
        }
        let Some(port) = self.ports.api.port() else { return Err(HostError::text("error.host.publishBeforeInvite")) };
        let local_api_url = format!("http://localhost:{port}");
        let invite = self.store.lock().create_invite(role, email.as_deref(), permanent.unwrap_or(false))?;
        let payload = invite::InvitePayload {
            api_url: local_api_url,
            server_id: identity.server_id.clone(),
            fingerprint: identity.fingerprint.clone(),
            token: invite.token.clone(),
        };
        let options = invite::InviteOptions {
            allow_local_development_api_url: self.options.local_development_host,
            ..Default::default()
        };
        let invite_url = invite::create_invite_url(&payload, &options).map_err(HostError::plain)?;
        let mut result = Map::new();
        result.insert("id".into(), Value::String(invite.id.clone()));
        result.insert("role".into(), Value::String(role_name.clone()));
        result.insert("expiresAt".into(), Value::String(invite.expires_at.clone()));
        result.insert("usedAt".into(), Value::Null);
        result.insert("inviteUrl".into(), Value::String(invite_url.clone()));
        result.insert("email".into(), invite.email.clone().map_or(Value::Null, Value::String));
        result.insert("permanent".into(), Value::Bool(invite.permanent));
        result.insert("useCount".into(), json!(invite.use_count));
        if let Some(email) = &invite.email {
            let sent = self
                .services
                .account()
                .send_team_invite_email(json!({
                    "email": email,
                    "serverName": identity.server_name,
                    "inviteUrl": invite_url,
                    "role": role_name,
                }))
                .await
                .map_err(from_service);
            if let Err(error) = sent {
                self.store.lock().revoke_invite(&invite.id)?;
                return Err(error);
            }
        }
        Ok(Value::Object(result))
    }

    pub async fn create_chat_invite(&self, chat_key: &str, chat_name: &str, person: &Value) -> HostResult<Value> {
        let _operation = self.operation();
        let Some(identity) = self.identity() else { return Err(HostError::text("error.host.nameBeforePublish")) };
        let Some(api_url) = self.remote_invite_api_url().await else { return Err(HostError::text("error.host.publishBeforeInvite")) };
        let mut input = json!({
            "chatKey": chat_key,
            "chatName": codebot_app_services::chat_invitations::chat_name(chat_name),
            "fingerprint": identity.fingerprint,
        });
        for key in ["userId", "email"] {
            if let Some(value) = person.get(key).filter(|value| value.is_string()) {
                input[key] = value.clone();
            }
        }
        let account = self.services.account();
        let made = codebot_app_services::chat_invitations::create(account.as_ref(), &identity.server_id, &input).await.map_err(from_service)?;
        let answer = || -> HostResult<Value> {
            self.assert_still_active_host(&identity.server_id)?;
            let field = |key: &str| made.get(key).and_then(Value::as_str).filter(|text| !text.is_empty()).ok_or_else(|| HostError::plain("Invalid chat invitation."));
            let payload = invite::InvitePayload {
                api_url: api_url.clone(),
                server_id: identity.server_id.clone(),
                fingerprint: identity.fingerprint.clone(),
                token: field("token")?.to_string(),
            };
            let options = invite::InviteOptions {
                allow_local_development_api_url: cfg!(debug_assertions),
                self_hosted_api_origin: invite::self_hosted_api_origin(Some(&api_url)),
            };
            Ok(json!({
                "id": field("inviteId")?,
                "email": field("email")?,
                "expiresAt": iso_of(made.get("expiresAt").and_then(Value::as_f64).unwrap_or(f64::NAN))?,
                "inviteUrl": invite::create_web_invite_url(&payload, &options).map_err(HostError::plain)?,
                "invitation": made.get("invitation").cloned().unwrap_or(Value::Null),
            }))
        };
        let answer = answer();
        if answer.is_err()
            && let Some(invite_id) = made.get("inviteId").and_then(Value::as_str)
            && let Err(error) = account.revoke_remote_invite(invite_id).await
        {
            tracing::warn!(error = %error.message, "An unfinished chat invitation was not revoked.");
        }
        answer
    }

    // ------------------------------------------------------------------------------------------- presence

    /// `getPresence()`.
    pub fn get_presence(&self) -> Value {
        let store = self.store.lock();
        let identity = store.identity();
        let members = if store.configured() { store.list_members().unwrap_or_default() } else { Vec::new() };
        drop(store);
        let now = iso_from_ms(codebot_team::store::system_clock());
        self.ports.api.presence(identity.as_ref().map(|identity| identity.server_id.as_str()), &members, now)
    }

    /// `setTyping({ agentId, typing })`.
    pub fn set_typing(&self, agent_id: Option<String>, typing: bool) {
        if self.ports.api.set_local_typing(agent_id, typing) {
            self.ports.api.refresh_presence();
        }
    }

    // ------------------------------------------------------------------------------------- direct messages

    /// `#currentMemberId()`.
    async fn current_member_id(&self) -> HostResult<String> {
        self.find_current_member_id().await.ok_or_else(|| HostError::text("error.host.teamAccessUnavailable"))
    }

    /// `listDirectThreads()`: none without a team or a current member.
    pub async fn list_direct_threads(&self) -> HostResult<Value> {
        if !self.configured() {
            return Ok(json!([]));
        }
        match self.find_current_member_id().await {
            Some(member_id) => self.ports.api.list_direct_threads(&member_id),
            None => Ok(json!([])),
        }
    }

    /// `readDirectConversation(memberId)`.
    pub async fn read_direct_conversation(&self, member_id: &str) -> HostResult<Value> {
        let current = self.current_member_id().await?;
        self.ports.api.read_direct_conversation(&current, member_id)
    }

    /// `readDirectConversationPage(memberId, anchor, limit)`.
    pub async fn read_direct_conversation_page(&self, member_id: &str, anchor: &Value, limit: f64) -> HostResult<Value> {
        let current = self.current_member_id().await?;
        self.ports.api.read_direct_conversation_page(&current, member_id, anchor, limit)
    }

    /// `sendDirectMessage(input)`.
    pub async fn send_direct_message(&self, input: &Value) -> HostResult<Value> {
        let current = self.current_member_id().await?;
        self.ports.api.send_direct_message(&current, input)
    }

    /// `markDirectRead({ memberId, throughSequence })`.
    pub async fn mark_direct_read(&self, member_id: &str, through_sequence: f64) -> HostResult<Value> {
        let current = self.current_member_id().await?;
        self.ports.api.mark_direct_read(&current, member_id, through_sequence)
    }

    /// `setDirectTyping({ memberId, typing })`.
    pub async fn set_direct_typing(&self, member_id: &str, typing: bool) -> HostResult<()> {
        let current = self.current_member_id().await?;
        self.ports.api.set_local_direct_typing(&current, member_id, typing)
    }

    /// `#findCurrentMemberId()`.
    async fn find_current_member_id(&self) -> Option<String> {
        let user = self.signed_in_user().await.ok()?;
        self.member_id_of(&user)
    }

    /// The enabled member of the team whose email or username is the account's email.
    fn member_id_of(&self, user: &CentralUser) -> Option<String> {
        let email = js_trim(&user.email).to_lowercase();
        let members = self.store.lock().list_members().ok()?;
        let member = members.into_iter().find(|candidate| {
            candidate.email.as_deref().map(|value| js_trim(value).to_lowercase()) == Some(email.clone())
                || js_trim(&candidate.username).to_lowercase() == email
        })?;
        (!member.disabled).then_some(member.id)
    }

    /// `channelPersonIsRemote(personId)`: the signed-out `local`, the member of the signed-in account and the password
    /// owner are at this app; else a person is remote unless it is `local-user:<account id>` (remote without an
    /// account).
    pub fn channel_person_is_remote(&self, person_id: &str) -> bool {
        let user = self.known_signed_in();
        let current = user.as_ref().and_then(|user| self.member_id_of(user));
        if person_id == SIGNED_OUT_CHANNEL_MEMBER_ID || current.as_deref() == Some(person_id) {
            return false;
        }
        if self.options.password_owner && self.store.lock().owner_member_id().as_deref() == Some(person_id) {
            return false;
        }
        match user {
            Some(user) => person_id != format!("local-user:{}", user.id),
            None => true,
        }
    }

    /// `channelPersonAgentLevel(personId, agentId)`: `manage` at this app; else the member's level, `none` if the
    /// member is unknown or disabled.
    pub fn channel_person_agent_level(&self, person_id: &str, agent_id: &str) -> String {
        if !self.channel_person_is_remote(person_id) {
            return "manage".to_owned();
        }
        let member = self.store.lock().member(person_id);
        match member {
            Some(member) if !member.disabled => self.ports.api.agent_level(&member, agent_id),
            _ => "none".to_owned(),
        }
    }

    /// `readersOf(agentId, chat)` of the audience of the agent's tools.
    pub fn sharing_readers_of(&self, agent_id: &str, chat: codebot_app_services::host::SharedChat<'_>) -> Vec<String> {
        match self.ports.api.project_sharing() {
            Some(sharing) => sharing.readers_of(agent_id, &shared_chat(chat)),
            None => Vec::new(),
        }
    }

    /// `canRead(memberId, agentId, chat)`.
    pub fn sharing_can_read(&self, member_id: &str, agent_id: &str, chat: codebot_app_services::host::SharedChat<'_>) -> bool {
        match self.ports.api.project_sharing() {
            Some(sharing) => sharing.can_read_chat(member_id, agent_id, &shared_chat(chat)),
            None => true,
        }
    }

    /// Whether the member may still write in the chat. A person who is not an enabled member of a configured server may
    /// not. An owner or an admin may.
    pub fn sharing_can_write(&self, member_id: &str, agent_id: &str, chat: codebot_app_services::host::SharedChat<'_>) -> bool {
        if !self.configured() || member_id == SIGNED_OUT_CHANNEL_MEMBER_ID || member_id.starts_with("local-user:") {
            return true;
        }
        let Some(member) = self.store.lock().member(member_id) else { return false };
        if member.disabled {
            return false;
        }
        if can_administer_server(Some(member.role)) {
            return true;
        }
        matches!(self.ports.api.agent_level(&member, agent_id).as_str(), "chat" | "manage")
            && self.sharing_can_read(member_id, agent_id, chat)
    }

    /// True when no share store is set, or when the share store knows the project list of the app.
    pub fn sharing_ready(&self) -> bool {
        self.ports.api.project_sharing().is_none_or(|sharing| sharing.has_index())
    }

    /// `limitedMembers(agentId)`.
    pub fn sharing_limited_members(&self, agent_id: &str) -> Vec<String> {
        match self.ports.api.project_sharing() {
            Some(sharing) => sharing.limited_members(agent_id),
            None => Vec::new(),
        }
    }

    pub fn sharing_limited_person(&self, person_id: &str, agent_id: &str) -> bool {
        self.configured()
            && self.channel_person_is_remote(person_id)
            && self.ports.api.project_sharing().is_some_and(|sharing| sharing.limited_person(person_id, agent_id))
    }

    /// `addStarted(agentId, memberIds, taskId)`.
    pub fn sharing_add_started(&self, agent_id: &str, member_ids: &[String], task_id: &str) {
        if let Some(sharing) = self.ports.api.project_sharing() {
            sharing.add_started_chat(agent_id, member_ids, task_id);
        }
    }

    /// `personCanAdminister(personId)`: a person at this app, or an enabled owner or admin of the team.
    pub fn person_can_administer(&self, person_id: &str) -> bool {
        if !self.channel_person_is_remote(person_id) {
            return true;
        }
        let member = self.store.lock().member(person_id);
        member.is_some_and(|member| !member.disabled && can_administer_server(Some(member.role)))
    }

    /// `agentVisibleToMembers(agentId)`: an enabled member (not an owner or admin) has more than `none` of the agent.
    pub fn agent_visible_to_members(&self, agent_id: &str) -> bool {
        if !self.configured() {
            return false;
        }
        let members = self.store.lock().list_members().unwrap_or_default();
        members.iter().any(|member| {
            member.role == TeamRole::Member && !member.disabled && self.ports.api.agent_level(member, agent_id) != "none"
        })
    }

    /// `conversationSender()`: `{ id, name }` of the person at this app (`conversationMessageSender(readerId, name)`).
    pub async fn conversation_sender(&self) -> Option<Value> {
        let user = self.signed_in_user().await.ok()?;
        let reader = match self.find_current_member_id().await {
            Some(member_id) => member_id,
            None => format!("local-user:{}", user.id),
        };
        let name = user.name.as_deref().map(js_trim).filter(|name| !name.is_empty()).map(str::to_string);
        Some(json!({ "id": reader, "name": name.unwrap_or(user.email) }))
    }

    /// `channelActor()`: `{ id, name }` of the person at this app as a channel member: the team member of the account,
    /// else `local-user:<accountId>`; `{ id: "local", name: "You" }` when nobody is signed in.
    pub async fn channel_actor(&self) -> Value {
        let Ok(user) = self.signed_in_user().await else {
            return json!({ "id": SIGNED_OUT_CHANNEL_MEMBER_ID, "name": "You" });
        };
        let reader = self.member_id_of(&user).unwrap_or_else(|| format!("local-user:{}", user.id));
        json!({ "id": reader, "name": user.name.unwrap_or_else(|| "You".to_string()) })
    }

    /// `applyNetworkRoute()`: the WebRTC gateway, when there is one, uses the route of the preference.
    pub async fn apply_network_route(&self) -> HostResult<()> {
        match &self.ports.webrtc {
            Some(gateway) => gateway.apply_network_route().await,
            None => Ok(()),
        }
    }

    /// `hasActiveTransfers()` of the WebRTC gateway: a member's file transfer runs.
    pub fn has_active_transfers(&self) -> bool {
        self.ports.webrtc.as_ref().is_some_and(|gateway| gateway.has_active_transfers())
    }

    /// `memberAgentLevel(memberId, agentId)`: `"none"` for a person who is not a member of the team.
    pub fn member_agent_level(&self, member_id: &str, agent_id: &str) -> String {
        let member = self.store.lock().member(member_id);
        match member {
            Some(member) => self.ports.api.agent_level(&member, agent_id),
            None => "none".to_owned(),
        }
    }

    /// `getStatus().apiOnline`.
    pub fn api_online(&self) -> bool {
        self.state().status.api_online
    }

    /// `teamStore.configured ? teamStore.listMembers() : []`.
    pub fn team_members(&self) -> Vec<Value> {
        let store = self.store.lock();
        if !store.configured() {
            return Vec::new();
        }
        store.list_members().unwrap_or_default().iter().filter_map(|member| serde_json::to_value(member).ok()).collect()
    }
}

/// Runs the access end hook when a member change ends, whatever the way out of the change.
struct AccessEndGuard<'a>(&'a HostService);

impl Drop for AccessEndGuard<'_> {
    fn drop(&mut self) {
        self.0.access_ended();
    }
}

fn shared_chat(chat: codebot_app_services::host::SharedChat<'_>) -> codebot_host_admin::project_shares::Chat<'_> {
    match chat {
        codebot_app_services::host::SharedChat::Main => codebot_host_admin::project_shares::Chat::Main,
        codebot_app_services::host::SharedChat::Task(id) => codebot_host_admin::project_shares::Chat::Task(id),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member(id: &str, role: TeamRole, disabled: bool) -> MemberSummary {
        MemberSummary {
            id: id.into(),
            username: format!("{id}@example.com"),
            email: Some(format!("{id}@example.com")),
            name: Some(format!(" {id} name ")),
            avatar_url: None,
            chat_color: None,
            role,
            created_at: "2026-01-02T03:04:05.000Z".into(),
            disabled,
        }
    }

    #[test]
    fn the_audit_changes_are_those_of_typescript() {
        let before = vec![member("o", TeamRole::Owner, false), member("a", TeamRole::Member, false), member("b", TeamRole::Admin, false)];
        let after = vec![
            member("o", TeamRole::Owner, false),
            member("a", TeamRole::Admin, false),
            member("b", TeamRole::Admin, true),
            member("c", TeamRole::Member, false),
        ];
        let changes = member_audit_changes(&before, &after);
        assert_eq!(
            Value::Array(changes),
            json!([
                { "change": { "kind": "member-role", "member": { "id": "a", "name": "a name" }, "from": "member", "to": "admin" } },
                { "change": { "kind": "member-joined", "member": { "id": "c", "name": "c name" }, "role": "member" }, "at": "2026-01-02T03:04:05.000Z" },
                { "change": { "kind": "member-removed", "member": { "id": "b", "name": "b name" } } },
            ])
        );
    }

    #[test]
    fn an_account_error_keeps_its_reference_and_code() {
        let error = from_service(ServiceError::with_reference("Gone.", "http/409/host_removed"));
        assert_eq!((error.status, error.code.as_deref(), error.reference().as_deref()), (Some(409), Some("host_removed"), Some("http/409/host_removed")));
        assert_eq!(iso_of(1.9).unwrap(), "1970-01-01T00:00:00.001Z");
        assert!(iso_of(f64::NAN).is_err());
    }
}

/// The name of this computer as the user sees it (macOS: the Computer Name of the Sharing settings).
fn computer_name() -> Option<String> {
    let run = |program: &str, args: &[&str]| {
        // No console flag: Windows reads a variable instead.
        let output = std::process::Command::new(program).args(args).output().ok()?;
        if !output.status.success() {
            return None;
        }
        let name = String::from_utf8_lossy(&output.stdout).trim().to_string();
        (!name.is_empty()).then_some(name)
    };
    if cfg!(target_os = "macos") {
        return run("/usr/sbin/scutil", &["--get", "ComputerName"]);
    }
    if cfg!(windows) {
        return std::env::var("COMPUTERNAME").ok().filter(|name| !name.is_empty());
    }
    run("hostname", &[]).map(|name| name.split('.').next().unwrap_or_default().to_string())
}
