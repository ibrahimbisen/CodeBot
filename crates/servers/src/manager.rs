//! `remote-server-manager.ts`: the joined servers of this app, their connection states and every call to them.
//!
//! [`RemoteServerManager`] is cheap to clone. The state lives in [`Inner`]; the HTTP client of a host is in
//! [`crate::client`], the event socket of each host in [`crate::events`].
//!
//! A `webrtc-v2` server (a host of the account service) is reached through [`crate::webrtc`] (the hidden page of the
//! shell, as Electron's `TeamWebRtcClientTransport`); its directory, joins and transport events are in
//! [`crate::webrtc_manager`]. Without the page (tests, a local server child) such a server fails with
//! `error.remote.webRtcUnavailable`.
//!
//! Events go on the remote servers hub of `AppServices::server_events` with the TypeScript names and arguments:
//! `changed` ([servers]), `directoryInvalidated` ([]), `agent` ([serverId, event] or [serverId, event, true]),
//! `presence`, `directMessage`, `directTyping`, `machineAlert`, `liveVoice`, `projectEvent` ([serverId, event]).
use crate::decode;
use crate::error::{Failure, Outcome};
use crate::http::{self, Decoder};
use crate::invite::{self, InviteOptions};
use crate::js;
use crate::levels::{AgentNotificationLevelStore, OWNER_NOTIFICATION_KEY};
use crate::ports::{LocalChats, LocalServers, NoLocalChats, NoLocalServers};
use crate::status::Compatibility;
use crate::store::{self, Loaded, StoreFile, StoreState, StoredServer, TokenCipher};
use crate::urls;
use crate::{LOCAL_SERVER_ID, connections::Connections};
use codebot_app_services::{AppServices, Events};
use futures_util::future::{BoxFuture, Shared};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};

/// `AGENT_NOTIFICATION_LEVELS_CAPABILITY`.
pub const AGENT_NOTIFICATION_LEVELS_CAPABILITY: &str = "agent-notification-levels-v1";
/// `TEAM_MEMBER_LEAVE_CAPABILITY`.
pub const TEAM_MEMBER_LEAVE_CAPABILITY: &str = "member-leave-v1";
/// `FOCUS_USE_CAPABILITY`.
pub const FOCUS_USE_CAPABILITY: &str = "focus-use-v1";
/// `REMOTE_DESKTOP_SETUP_CAPABILITY`.
pub const REMOTE_DESKTOP_SETUP_CAPABILITY: &str = "remote-desktop-setup";
/// `FOCUS_USE_INTERVAL_MS`.
const GUEST_CHAT_CAPABILITY: &str = "chat-guest-view-v1";

fn people_from_account(account_directory: bool, guest_chat: bool) -> bool {
    account_directory && !guest_chat
}

/// The people that a group chat can take: the members who did not leave, with their name and picture only.
fn people_of(members: &[Value]) -> Value {
    let person = |member: &Value| {
        let text = |name: &str| member.get(name).and_then(Value::as_str);
        let name = text("name").filter(|name| !name.trim().is_empty()).or_else(|| text("username"))?;
        let mut person = json!({ "memberId": text("id")?, "name": name });
        if let Some(url) = text("avatarUrl") {
            person["avatarUrl"] = json!(url);
        }
        Some(person)
    };
    let here = members.iter().filter(|member| member.get("disabled").and_then(Value::as_bool) != Some(true));
    Value::Array(here.filter_map(person).collect())
}

#[cfg(test)]
mod people_source_tests {
    use super::people_from_account;

    #[test]
    fn an_invited_chat_takes_its_people_from_the_computer_of_the_chat() {
        assert!(!people_from_account(true, true));
        assert!(people_from_account(true, false));
        assert!(!people_from_account(false, false));
    }
}

const FOCUS_USE_INTERVAL_MS: f64 = 4.0 * 60_000.0;
/// `STOPPED_LOCAL_SERVER_URL`: the address of a server on this computer that does not run.
const STOPPED_LOCAL_SERVER_URL: &str = "http://127.0.0.1:0";
/// The longest `setTimeout` delay.
const TIMER_LIMIT_MS: f64 = 2_147_483_647.0;
const HOST_CLEAN_UP_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the manager needs from the app.
pub struct ManagerConfig {
    /// `<userData>/codebot-remote-servers-v1.json`.
    pub path: PathBuf,
    /// The app data folder (the local server's status before the host service is installed).
    pub user_data: Option<PathBuf>,
    /// `app.getVersion()`.
    pub app_version: Option<String>,
    pub cipher: Arc<dyn TokenCipher>,
    pub services: AppServices,
    /// `localNotificationLevels` (the owner's entry of the app's level store).
    pub local_levels: Option<Arc<AgentNotificationLevelStore>>,
    /// `allowLocalDevelopmentInvites` and `selfHostedApiOrigin`.
    pub invites: InviteOptions,
    pub local_servers: Arc<dyn LocalServers>,
    pub local_chats: Arc<dyn LocalChats>,
    /// `headlessHost` (server mode): no event connections.
    pub headless_host: bool,
    /// `remoteSessionReuse.keepBetweenRuns`: the sessions of the `webrtc-v2` servers are kept for the next run
    /// (`<userData>/codebot-remote-sessions-v1.bin`, with a data folder only).
    pub keep_sessions_between_runs: bool,
}

impl ManagerConfig {
    pub fn new(path: PathBuf, cipher: Arc<dyn TokenCipher>, services: AppServices) -> Self {
        Self {
            path,
            user_data: None,
            app_version: None,
            cipher,
            services,
            local_levels: None,
            invites: InviteOptions::default(),
            local_servers: Arc::new(NoLocalServers),
            local_chats: Arc::new(NoLocalChats),
            headless_host: false,
            keep_sessions_between_runs: true,
        }
    }
}

/// `RemoteRequestInit`.
#[derive(Debug, Clone, Default)]
pub struct RequestInit {
    pub method: Option<String>,
    pub body: Option<Value>,
    pub timeout_ms: Option<u64>,
}

impl RequestInit {
    pub fn post(body: Value) -> Self {
        Self { method: Some("POST".into()), body: Some(body), timeout_ms: None }
    }

    pub fn method(method: &str) -> Self {
        Self { method: Some(method.into()), body: None, timeout_ms: None }
    }
}

pub(crate) type SharedCompatibility = Shared<BoxFuture<'static, Outcome<Compatibility>>>;

const DIRECTORY_READ_EVERY: std::time::Duration = std::time::Duration::from_secs(15 * 60);
const DIRECTORY_READ_AFTER_FAILURE: std::time::Duration = std::time::Duration::from_secs(60);
const DIRECTORY_READS_AFTER_SIGNAL: std::time::Duration = std::time::Duration::from_secs(60);

#[derive(Default)]
struct DirectoryRefresh {
    running: bool,
    again: bool,
    next_read_at: Option<tokio::time::Instant>,
    signal_read_at: Option<tokio::time::Instant>,
}

pub(crate) struct Inner {
    pub(crate) config: ManagerConfig,
    pub(crate) store: Mutex<StoreState>,
    revision: AtomicU64,
    file: Arc<StoreFile>,
    list_problem: Mutex<Option<Value>>,
    pub(crate) connections: Mutex<Connections>,
    pub(crate) compatibility_requests: Mutex<HashMap<String, (u64, SharedCompatibility)>>,
    pub(crate) next_request: AtomicU64,
    synced_levels: Mutex<HashMap<String, Value>>,
    presence: Mutex<HashMap<String, Value>>,
    pub(crate) this_computer_servers: Mutex<HashSet<String>>,
    pub(crate) registered_this_computer_servers: Mutex<HashSet<String>>,
    pub(crate) unlisted_servers: Mutex<HashSet<String>>,
    /// The hosts whose session Signal ended, until they are connected (`reconnect_after_revocation`).
    pub(crate) revoked_checks: Mutex<HashMap<String, crate::webrtc_manager::RevokedChecks>>,
    pub(crate) breaks: Mutex<HashMap<String, crate::webrtc_manager::LinkBreak>>,
    this_computer_members_changed: Mutex<Option<MembersListener>>,
    selections: tokio::sync::Mutex<()>,
    mute_timer: Mutex<Option<tokio::task::JoinHandle<()>>>,
    focus: Mutex<FocusUse>,
    app_focused: AtomicBool,
    directory_refresh: Mutex<DirectoryRefresh>,
    /// The app's WebRTC bridge tells this manager when the account's server list changed (Electron:
    /// `teamWebRtcBridge.on("accountServersChanged", invalidateDirectory)`).
    account_servers_watched: AtomicBool,
    stopping: AtomicBool,
    stopped: AtomicBool,
    pub(crate) stream: Mutex<crate::events::StreamState>,
    pub(crate) refresh: Mutex<crate::refresh::RefreshState>,
    pub(crate) attention: Mutex<crate::attention::AttentionState>,
    /// The attachment caches and the stops of the running downloads.
    pub(crate) files: crate::files::FileState,
    /// `#pictures`: the saved agent and channel pictures (`<userData>/remote-pictures`).
    pub(crate) pictures: crate::pictures::PictureCache,
    /// The owned operations that run (`#operations`): `stop` waits for them.
    operations: AtomicUsize,
    operations_done: tokio::sync::Notify,
    pub(crate) hub: Arc<Events>,
    /// The client of the `webrtc-v2` servers (`TeamWebRtcClientTransport`).
    pub(crate) webrtc: crate::webrtc::Transport,
    pub(crate) viewer_proxy: crate::remote_desktop::viewer_proxy::ViewerProxy,
    pub(crate) webrtc_hosts: Mutex<crate::webrtc_manager::WebRtcHosts>,
    /// `connectTrace` (`<userData>/logs/trace.ndjson`).
    pub(crate) trace: crate::trace::ConnectTrace,
    /// The servers that wait for their hosted server to start (`#hostedStartAt`).
    pub(crate) hosted_starts: Mutex<HashSet<String>>,
    /// `#directorySync`: one directory read at a time.
    pub(crate) directory_permit: tokio::sync::Mutex<()>,
    this: Weak<Inner>,
}

/// An owned operation that runs (`#owned`): `stop` waits until it is dropped.
pub(crate) struct Operation(Arc<Inner>);

impl Drop for Operation {
    fn drop(&mut self) {
        if self.0.operations.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.0.operations_done.notify_waiters();
        }
    }
}

type MembersListener = Box<dyn Fn(&str) + Send + Sync>;

/// `createFocusUsePing`.
#[derive(Default)]
struct FocusUse {
    target: Option<String>,
    timer: Option<tokio::task::JoinHandle<()>>,
    sent_at: HashMap<String, f64>,
}

/// The remote server manager. Cheap to clone.
#[derive(Clone)]
pub struct RemoteServerManager(pub(crate) Arc<Inner>);

impl RemoteServerManager {
    pub fn new(config: ManagerConfig) -> Self {
        let hub = Arc::clone(config.services.server_events());
        let file = StoreFile::new(config.path.clone());
        let connections = Connections::new(config.app_version.clone());
        let pictures = crate::pictures::PictureCache::new(
            config.path.parent().unwrap_or_else(|| std::path::Path::new("")).join(REMOTE_PICTURES_DIRECTORY),
        );
        let transfers = config.path.parent().unwrap_or_else(|| std::path::Path::new("")).join("remote-transfers");
        let trace = crate::trace::ConnectTrace::new(config.user_data.as_ref().map(|folder| folder.join("logs")));
        let sessions = config.user_data.as_ref().map(|folder| {
            crate::session_cache::SessionCache::new(
                folder.join(crate::session_cache::REMOTE_SESSIONS_FILE),
                Arc::clone(&config.cipher),
                config.keep_sessions_between_runs,
            )
        });
        let webrtc = crate::webrtc::Transport::new(config.services.clone(), transfers, trace.clone(), sessions);
        let viewer_proxy = crate::remote_desktop::viewer_proxy::ViewerProxy::for_transport(&webrtc);
        let manager = Self(Arc::new_cyclic(|this| Inner {
            config,
            store: Mutex::new(StoreState::default()),
            revision: AtomicU64::new(0),
            file,
            list_problem: Mutex::new(None),
            connections: Mutex::new(connections),
            compatibility_requests: Mutex::new(HashMap::new()),
            next_request: AtomicU64::new(0),
            synced_levels: Mutex::new(HashMap::new()),
            presence: Mutex::new(HashMap::new()),
            this_computer_servers: Mutex::new(HashSet::new()),
            registered_this_computer_servers: Mutex::new(HashSet::new()),
            unlisted_servers: Mutex::new(HashSet::new()),
            revoked_checks: Mutex::new(HashMap::new()),
            breaks: Mutex::new(HashMap::new()),
            this_computer_members_changed: Mutex::new(None),
            selections: tokio::sync::Mutex::new(()),
            mute_timer: Mutex::new(None),
            focus: Mutex::new(FocusUse::default()),
            app_focused: AtomicBool::new(true),
            directory_refresh: Mutex::new(DirectoryRefresh::default()),
            account_servers_watched: AtomicBool::new(false),
            stopping: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            stream: Mutex::new(crate::events::StreamState::default()),
            refresh: Mutex::new(crate::refresh::RefreshState::default()),
            attention: Mutex::new(crate::attention::AttentionState::default()),
            files: crate::files::FileState::default(),
            pictures,
            operations: AtomicUsize::new(0),
            operations_done: tokio::sync::Notify::new(),
            hub,
            webrtc,
            viewer_proxy,
            webrtc_hosts: Mutex::new(crate::webrtc_manager::WebRtcHosts::default()),
            trace,
            hosted_starts: Mutex::new(HashSet::new()),
            directory_permit: tokio::sync::Mutex::new(()),
            this: this.clone(),
        }));
        {
            let weak = Arc::downgrade(&manager.0);
            manager.0.webrtc.set_sink(Arc::new(move |event| {
                if let Some(inner) = weak.upgrade() {
                    inner.on_transport_event(event);
                }
            }));
        }
        {
            // `forgetSignedOutSessions`: a sign-out drops the sessions kept for the next run.
            let weak = Arc::downgrade(&manager.0);
            manager
                .0
                .config
                .services
                .account_events()
                .subscribe(move |name, args| {
                    let signed_out = args.get(0).and_then(|state| state.get("status")).and_then(Value::as_str) == Some("signed_out");
                    if name != "changed" || !signed_out {
                        return;
                    }
                    let Some(inner) = weak.upgrade() else { return };
                    let transport = inner.webrtc.clone();
                    if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                        runtime.spawn(async move { transport.forget_stored_sessions().await });
                    }
                })
                .keep();
        }
        if let Some(levels) = &manager.0.config.local_levels {
            let weak = Arc::downgrade(&manager.0);
            levels.subscribe(move |key| {
                if key != OWNER_NOTIFICATION_KEY {
                    return;
                }
                let Some(inner) = weak.upgrade() else { return };
                inner.publish_attention(LOCAL_SERVER_ID);
                inner.emit_changed();
                let mut event = Map::new();
                event.insert("type".into(), json!("agent-notification-levels-changed"));
                if let Value::Object(snapshot) = inner.cached_levels(LOCAL_SERVER_ID) {
                    event.extend(snapshot);
                }
                inner.hub.publish("agent", &json!([LOCAL_SERVER_ID, Value::Object(event)]));
            });
        }
        manager
    }

    /// `initialize()`: reads the server list. A damaged list is replaced by its good copy (`store::load`). A list that
    /// cannot be read is an error, and no later write replaces it.
    pub async fn initialize(&self) -> Outcome<()> {
        let inner = &self.0;
        let path = inner.file.path().to_path_buf();
        let loaded = tokio::task::spawn_blocking(move || store::load(&path))
            .await
            .map_err(|error| Failure::plain(error.to_string()))?;
        let problem = |kind: &str, file: Option<&std::path::Path>| {
            *lock(&inner.list_problem) = Some(json!({ "kind": kind, "file": file.map(|file| file.display().to_string()) }));
        };
        match loaded {
            Ok(Loaded::State(state)) => *lock(&inner.store) = state,
            Ok(Loaded::Missing) => {}
            Ok(Loaded::Damaged { kept, last_good }) => {
                tracing::warn!(restored = last_good.is_some(), kept = kept.is_some(), "the server list was damaged");
                problem(if last_good.is_some() { "restored" } else { "lost" }, kept.as_deref());
                *lock(&inner.store) = last_good.unwrap_or_default();
            }
            Err(unread) => {
                problem(if unread.newer { "newer" } else { "unreadable" }, Some(inner.file.path()));
                inner.file.block(unread.failure.clone());
                return Err(unread.failure);
            }
        }
        inner.schedule_mute_expiry();
        inner.initialize_connection_states();
        inner.start_webrtc_directory();
        // The app's WebRTC bridge is made in the shell's setup, which can end after this start.
        let manager = self.clone();
        inner.background(async move {
            for _ in 0..240 {
                if manager.watch_account_servers() || manager.0.stopping.load(Ordering::SeqCst) {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            }
        });
        Ok(())
    }

    pub fn list(&self) -> Vec<Value> {
        self.0.list()
    }

    /// What the user must know about the list of this start (`servers:list-problem`), `null` when it was read.
    pub fn list_problem(&self) -> Value {
        lock(&self.0.list_problem).clone().unwrap_or(Value::Null)
    }

    pub fn active_server_id(&self) -> String {
        lock(&self.0.store).active_server_id.clone()
    }

    pub fn supports_capability(&self, server_id: &str, capability: &str) -> bool {
        self.0.supports_capability(server_id, capability)
    }

    pub fn find(&self, server_id: &str) -> Option<StoredServer> {
        lock(&self.0.store).find(server_id).cloned()
    }

    pub fn hub(&self) -> &Arc<Events> {
        &self.0.hub
    }

    pub fn services(&self) -> &AppServices {
        &self.0.config.services
    }

    pub fn user_data(&self) -> Option<&std::path::Path> {
        self.0.config.user_data.as_deref()
    }

    pub fn local_servers(&self) -> &Arc<dyn LocalServers> {
        &self.0.config.local_servers
    }

    pub fn local_attention_event(&self, event: &Value) {
        self.0.local_attention_event(event);
    }

    /// `request(serverId, path, decoder, init)`.
    pub async fn request(&self, server_id: &str, path: &str, decoder: &Decoder, init: RequestInit) -> Outcome<Value> {
        let _operation = self.0.owned()?;
        let reads = init.body.is_none() && init.method.as_deref().is_none_or(|method| method == "GET");
        let answer = self.0.client_request(server_id, path, decoder, init).await?;
        Ok(self.0.remember_answer_colors(server_id, path, reads, answer))
    }

    /// `select(serverId)`.
    pub async fn select(&self, server_id: &str) -> Outcome<Vec<Value>> {
        let inner = &self.0;
        let _operation = inner.owned()?;
        let _permit = inner.selections.lock().await;
        if server_id != LOCAL_SERVER_ID && !lock(&inner.store).has(server_id) {
            return Err(Failure::text("error.remote.serverNotFound"));
        }
        let previous = lock(&inner.store).selection();
        let left = self.active_server_id();
        let revision = inner.set_active_server_id(server_id);
        inner.sync_scopes();
        if let Err(failure) = inner.persist().await {
            if inner.revision.load(Ordering::SeqCst) == revision {
                inner.restore_selection(previous);
                inner.sync_scopes();
            }
            return Err(failure);
        }
        inner.emit_changed();
        inner.resume_after_bad_data(server_id);
        self.start_event_connections().await;
        inner.retry_now(server_id);
        if left != server_id {
            inner.attention_read(&left);
        }
        Ok(inner.list())
    }

    /// `setMuted(serverId, muted, durationMs)`.
    pub async fn set_muted(&self, server_id: &str, muted: bool, duration_ms: Option<f64>) -> Outcome<Vec<Value>> {
        let inner = &self.0;
        let _operation = inner.owned()?;
        let until = duration_ms.map(|duration| js::now_ms() + duration);
        inner
            .write_notifications(server_id, |state| {
                let (muted_ids, notifications) = state.muted_change(server_id, muted, until);
                (muted_ids, notifications)
            })
            .await?;
        inner.schedule_mute_expiry();
        inner.emit_changed();
        Ok(inner.list())
    }

    /// `setHidden(serverId, hidden)`: hiding a server is an account call of the WebRTC transport.
    pub async fn set_hidden(&self, server_id: &str, hidden: bool) -> Outcome<Vec<Value>> {
        let _operation = self.0.owned()?;
        self.0.set_hidden_webrtc(server_id, hidden).await
    }

    pub async fn set_usage_handoff(&self, server_id: &str, on: bool) -> Outcome<Vec<Value>> {
        let inner = &self.0;
        let _operation = inner.owned()?;
        {
            let mut state = lock(&inner.store);
            if !state.has(server_id) {
                return Err(Failure::text("error.remote.serverNotFound"));
            }
            state.usage_handoff_off_ids.retain(|id| id != server_id);
            if !on {
                state.usage_handoff_off_ids.push(server_id.to_string());
            }
        }
        inner.persist().await?;
        inner.emit_changed();
        Ok(inner.list())
    }

    /// `setNotificationLevel(serverId, level)`.
    pub async fn set_notification_level(&self, server_id: &str, level: &str) -> Outcome<Vec<Value>> {
        let inner = &self.0;
        let _operation = inner.owned()?;
        inner
            .write_notifications(server_id, |state| (state.muted_server_ids.clone(), state.level_change(server_id, level)))
            .await?;
        if server_id == LOCAL_SERVER_ID {
            if let Some(levels) = &inner.config.local_levels {
                levels.set_server(OWNER_NOTIFICATION_KEY, Some(level)).await?;
            }
        } else if inner.supports_capability(server_id, AGENT_NOTIFICATION_LEVELS_CAPABILITY) {
            let snapshot = inner
                .client_request(
                    server_id,
                    "/v1/agent-notification-levels/server",
                    &decode::decoder(decode::notification_levels),
                    RequestInit::post(json!({ "level": level })),
                )
                .await?;
            lock(&inner.synced_levels).insert(server_id.to_string(), snapshot);
        }
        inner.emit_changed();
        Ok(inner.list())
    }

    /// `reorder(serverIds)`.
    pub async fn reorder(&self, server_ids: &[String]) -> Outcome<Vec<Value>> {
        let inner = &self.0;
        let _operation = inner.owned()?;
        let changed = {
            let mut state = lock(&inner.store);
            if server_ids.len() != state.servers.len() {
                return Err(Failure::plain("The server order is incomplete."));
            }
            let unique: HashSet<&String> = server_ids.iter().collect();
            if unique.len() != server_ids.len() {
                return Err(Failure::plain("The server order contains an unknown server."));
            }
            let mut reordered = Vec::with_capacity(server_ids.len());
            for server_id in server_ids {
                match state.find(server_id) {
                    Some(server) => reordered.push(server.clone()),
                    None => return Err(Failure::plain("The server order contains an unknown server.")),
                }
            }
            if server_ids.iter().zip(&state.servers).all(|(id, server)| server.id() == id) {
                false
            } else {
                state.servers = reordered;
                true
            }
        };
        if changed {
            inner.persist().await?;
            inner.emit_changed();
        }
        Ok(inner.list())
    }

    /// `previewInvite({ inviteUrl })`.
    pub async fn preview_invite(&self, invite_url: &str) -> Outcome<Value> {
        let inner = &self.0;
        let _operation = inner.owned()?;
        let invite = inner.parse_invite(invite_url)?;
        if inner.is_account_invite(&invite.api_url).await {
            return inner.preview_account_invite(&invite).await;
        }
        let identity = inner.verify_identity(&invite.api_url, &invite.server_id, &invite.fingerprint).await?;
        let preview = http::request_json(
            &invite.api_url,
            "/v1/invitations/preview",
            &decode::decoder(|value| decode::invite_preview(value).map(Value::Object)),
            &inner.request_protocol(&identity.compatibility, http::JsonRequest {
                method: Some("POST".into()),
                body: Some(json!({ "inviteToken": invite.token })),
                ..Default::default()
            }),
        )
        .await?;
        let mut out = Map::new();
        out.insert("serverId".into(), json!(invite.server_id));
        out.insert("serverName".into(), json!(identity.server_name));
        let hostname = url::Url::parse(&invite.api_url).ok().and_then(|url| url.host_str().map(str::to_string));
        out.insert("apiHostname".into(), json!(hostname.unwrap_or_default()));
        if let Value::Object(preview) = preview {
            for (key, value) in preview {
                js::set_key(&mut out, &key, value);
            }
        }
        Ok(Value::Object(out))
    }

    /// `syncRemoteHosts()`: the account's host list (`GET /v2/remote/hosts/`) becomes the `webrtc-v2` servers of the
    /// list (`reconcileWebRtcHosts`), then their connections start.
    pub async fn sync_remote_hosts(&self) -> Outcome<()> {
        let inner = &self.0;
        let _operation = inner.owned()?;
        let _ = self.watch_account_servers();
        inner.sync_webrtc_hosts().await?;
        if inner.stream_enabled() {
            inner.start_stream();
        }
        inner.emit_changed();
        Ok(())
    }

    /// `disconnectRemoteSessions()`: this device signed out or changed its account. Every connection of the old account
    /// ends, and what the app kept of the servers (sessions, pictures, attachments, presence) is dropped.
    pub async fn disconnect_remote_sessions(&self) {
        let inner = &self.0;
        let Ok(_operation) = inner.owned() else { return };
        lock(&inner.webrtc_hosts).account_hidden.clear();
        inner.pictures.clear().await;
        inner.webrtc.forget_stored_sessions().await;
        let ids: Vec<String> =
            lock(&inner.store).servers.iter().filter(|server| server.is_webrtc()).map(|server| server.id().to_string()).collect();
        for result in futures_util::future::join_all(ids.iter().map(|id| inner.webrtc.disconnect(id))).await {
            if let Err(failure) = result {
                tracing::warn!(error = %failure.message(), "The connection to a server did not close cleanly");
            }
        }
        for id in &ids {
            inner.clear_server_connection_state(id);
        }
        inner.initialize_connection_states();
        inner.emit_changed();
    }

    pub async fn accept_chat_invitation(&self, invite_id: &str, host_id: &str, user_id: &str) -> Outcome<String> {
        let _operation = self.0.owned()?;
        self.0.accept_chat_invitation(invite_id, host_id, user_id).await
    }

    /// The invitations of the app to the whole server, and a new one (`chat-invitations:server`).
    pub async fn server_invitations(&self, server_id: &str, input: &Value) -> Outcome<Value> {
        let _operation = self.0.owned()?;
        self.0.server_invitations(server_id, input).await
    }

    /// `join({ inviteUrl })`.
    pub async fn join(&self, invite_url: &str) -> Outcome<Value> {
        let inner = &self.0;
        let _operation = inner.owned()?;
        let invite = inner.parse_invite(invite_url)?;
        if inner.is_account_invite(&invite.api_url).await {
            return inner.join_account_invite(&invite).await;
        }
        let identity = inner.verify_identity(&invite.api_url, &invite.server_id, &invite.fingerprint).await?;
        let account = inner.config.services.account();
        let ticket = account.create_team_auth_ticket(&invite.server_id).await?;
        let (role, session_token) = http::request_json(
            &invite.api_url,
            "/v1/join/account",
            &decode::decoder(|value| decode::join_result(value).map(|(role, token)| json!([role, token]))),
            &inner.request_protocol(&identity.compatibility, http::JsonRequest {
                method: Some("POST".into()),
                body: Some(json!({ "inviteToken": invite.token, "accountTicket": ticket })),
                ..Default::default()
            }),
        )
        .await
        .map(join_parts)?;
        let username = account_email(&inner.config.services).await?;
        let sealed = inner.seal_token(&session_token)?;
        let mut stored = StoredServer::joined(
            &invite.server_id,
            &identity.server_name,
            &invite.api_url,
            &invite.fingerprint,
            &identity.public_key,
            &username,
            &sealed,
            identity.logo_version.as_deref(),
            &role,
        );
        {
            let mut connections = lock(&inner.connections);
            connections.set_compatibility(stored.id(), identity.compatibility.clone());
            connections.clear_issue(stored.id());
            connections.set_state(stored.id(), "online");
        }
        let probe = inner.probe_remote_desktop(&stored).await?;
        stored = stored.patched(&probe);
        let server_id = stored.id().to_string();
        {
            let mut state = lock(&inner.store);
            state.forget_unreadable(&server_id);
            state.servers.retain(|server| server.id() != server_id);
            state.servers.push(stored);
        }
        inner.set_active_server_id(&server_id);
        inner.persist().await?;
        inner.sync_scopes();
        inner.emit_changed();
        inner.restart(&server_id, true);
        required_summary(inner.list(), &server_id)
    }

    /// `login({ serverId })`.
    pub async fn login(&self, server_id: &str) -> Outcome<Value> {
        let inner = &self.0;
        let _operation = inner.owned()?;
        let server = lock(&inner.store).require(server_id)?;
        if server.is_webrtc() {
            // A WebRTC host has no address and no token of its own: the account is the sign-in.
            return inner.refresh_webrtc(&server).await;
        }
        lock(&inner.connections).set_state(server.id(), "connecting");
        inner.emit_changed();
        let attempt: Outcome<()> = async {
            let identity = inner.verify_identity(server.api_url(), server.id(), server.fingerprint()).await?;
            let account = inner.config.services.account();
            let ticket = account.create_team_auth_ticket(server.id()).await?;
            let (role, session_token) = http::request_json(
                server.api_url(),
                "/v1/auth/account",
                &decode::decoder(|value| decode::join_result(value).map(|(role, token)| json!([role, token]))),
                &inner.request_protocol(&identity.compatibility, http::JsonRequest {
                    method: Some("POST".into()),
                    body: Some(json!({ "accountTicket": ticket })),
                    ..Default::default()
                }),
            )
            .await
            .map(join_parts)?;
            {
                let mut connections = lock(&inner.connections);
                connections.set_compatibility(server.id(), identity.compatibility.clone());
                connections.clear_issue(server.id());
            }
            let username = account_email(&inner.config.services).await?;
            let sealed = inner.seal_token(&session_token)?;
            let mut patch = Map::new();
            patch.insert("username".into(), json!(username));
            patch.insert("role".into(), json!(role));
            patch.insert("encryptedToken".into(), json!(sealed));
            patch.insert("name".into(), json!(identity.server_name));
            patch.insert("logoVersion".into(), json!(identity.logo_version));
            let signed_in = inner.update(server.id(), &patch).await?;
            lock(&inner.connections).set_state(server.id(), "online");
            inner.restart(server.id(), true);
            if let Some(signed_in) = signed_in
                && let Ok(probe) = inner.probe_remote_desktop(&signed_in).await
            {
                let _ = inner.update(server.id(), &probe).await;
            }
            Ok(())
        }
        .await;
        if let Err(failure) = attempt {
            inner.report_error(server.id(), &failure, Some("error"));
            return Err(failure);
        }
        inner.emit_changed();
        required_summary(inner.list(), server.id())
    }

    /// `retryConnection(serverId)` after `localServers.startStopped(serverId)` (the handler).
    pub async fn retry_connection(&self, server_id: &str) -> Outcome<Value> {
        let inner = &self.0;
        let _operation = inner.owned()?;
        let server = lock(&inner.store).require(server_id)?;
        let (blocked_state, online) = {
            let connections = lock(&inner.connections);
            let blocked = if connections.has_issue(server_id) { connections.state_for(server_id).unwrap_or("error") } else { "error" };
            (blocked, connections.state_for(server_id) == Some("online") && !connections.has_issue(server_id))
        };
        let attempt: Outcome<Option<Value>> = async {
            if server.is_webrtc() {
                return inner.retry_webrtc(&server, online).await.map(Some);
            }
            if online {
                return required_summary(inner.list(), server_id).map(Some);
            }
            lock(&inner.connections).set_state(server_id, "connecting");
            inner.emit_changed();
            inner.ensure_compatibility(&server, true).await?;
            inner.restart(server_id, true);
            Ok(None)
        }
        .await;
        match attempt {
            Err(failure) => {
                let reported = server.is_webrtc() && lock(&inner.connections).state_for(server_id) != Some("connecting");
                inner.report_error(server_id, &failure, (!reported).then_some(blocked_state));
                if !inner.is_reconnect_suspended(server_id) {
                    inner.restart(server_id, false);
                }
                Err(failure)
            }
            Ok(Some(summary)) => Ok(summary),
            Ok(None) => required_summary(inner.list(), server_id),
        }
    }

    /// `remove(serverId)`.
    pub async fn remove(&self, server_id: &str) -> Outcome<()> {
        let inner = &self.0;
        let _operation = inner.owned()?;
        if server_id == LOCAL_SERVER_ID {
            return Err(Failure::text("error.remote.localServerRemove"));
        }
        let server = lock(&inner.store).find(server_id).cloned();
        if let Some(server) = server.as_ref().filter(|server| server.is_webrtc()) {
            inner.remove_webrtc(server).await?;
        }
        let negotiated = lock(&inner.connections).compatibility_for(server_id).and_then(|c| c.negotiated_protocol).is_some();
        if server.as_ref().is_some_and(|server| !server.is_webrtc()) && negotiated {
            let post = |path: &'static str| async move {
                inner.client_request(server_id, path, &http::decode_void(), RequestInit::method("POST")).await.is_ok()
            };
            // A server that cannot remove the member (its account is signed out) still ends the session.
            if !inner.supports_capability(server_id, TEAM_MEMBER_LEAVE_CAPABILITY) || !post("/v1/team/leave").await {
                post("/v1/auth/logout").await;
            }
        }
        inner.clear_server_connection_state(server_id);
        inner.forget_pictures(server_id);
        {
            let mut state = lock(&inner.store);
            state.forget_unreadable(server_id);
            state.servers.retain(|server| server.id() != server_id);
            state.browser_egress_server_ids.retain(|id| id != server_id);
        }
        if lock(&inner.store).active_server_id == server_id {
            inner.set_active_server_id(LOCAL_SERVER_ID);
        }
        inner.persist().await?;
        inner.emit_changed();
        Ok(())
    }

    /// `attachLocalServer(input)`: signs in to a server that runs on this computer (as its owner, with the password
    /// of the child process) and keeps it in the list. Input: `{ serverId, apiUrl, fingerprint, publicKey, username,
    /// password }`. Returns the `ServerSummary`.
    pub async fn attach_local_server(&self, input: &Value) -> Outcome<Value> {
        let inner = &self.0;
        let _operation = inner.owned()?;
        let field = |key: &str| input.get(key).and_then(Value::as_str).unwrap_or_default().to_string();
        let (server_id, api_url, fingerprint, public_key) =
            (field("serverId"), field("apiUrl"), field("fingerprint"), field("publicKey"));
        let (username, password) = (field("username"), field("password"));
        let identity = inner.verify_identity(&api_url, &server_id, &fingerprint).await?;
        if identity.public_key != public_key {
            return Err(Failure::text("error.remote.identityNotVerified"));
        }
        let (role, session_token) = http::request_json(
            &api_url,
            "/v1/auth/login",
            &decode::decoder(|value| decode::join_result(value).map(|(role, token)| json!([role, token]))),
            &inner.request_protocol(&identity.compatibility, http::JsonRequest {
                method: Some("POST".into()),
                body: Some(json!({ "username": username, "password": password })),
                ..Default::default()
            }),
        )
        .await
        .map(join_parts)?;
        let sealed = inner.seal_token(&session_token)?;
        let stored = StoredServer::joined(
            &server_id,
            &identity.server_name,
            &api_url,
            &fingerprint,
            &public_key,
            &username,
            &sealed,
            identity.logo_version.as_deref(),
            &role,
        );
        {
            let mut connections = lock(&inner.connections);
            connections.set_compatibility(&server_id, identity.compatibility.clone());
            connections.clear_issue(&server_id);
            connections.set_state(&server_id, "online");
        }
        inner.attach_local(stored).await?;
        inner.sync_scopes();
        inner.emit_changed();
        inner.restart(&server_id, true);
        required_summary(inner.list(), &server_id)
    }

    /// `detachLocalServer(serverId, forget)`: a server on this computer stopped. With `forget` it leaves the list;
    /// else it stays, offline, with no session and an address that does not answer.
    pub async fn detach_local_server(&self, server_id: &str, forget: bool) -> Outcome<()> {
        let inner = &self.0;
        let _operation = inner.owned()?;
        let Some(current) = lock(&inner.store).find(server_id).cloned() else { return Ok(()) };
        inner.clear_server_connection_state(server_id);
        if forget {
            inner.forget_pictures(server_id);
            {
                let mut state = lock(&inner.store);
                state.forget_unreadable(server_id);
                state.servers.retain(|server| server.id() != server_id);
                state.browser_egress_server_ids.retain(|id| id != server_id);
            }
            if lock(&inner.store).active_server_id == server_id {
                inner.set_active_server_id(LOCAL_SERVER_ID);
            }
            inner.persist().await?;
        } else {
            let mut patch = Map::new();
            patch.insert("apiUrl".into(), json!(STOPPED_LOCAL_SERVER_URL));
            patch.insert("encryptedToken".into(), json!(inner.seal_token("")?));
            inner.attach_local(current.patched(&patch)).await?;
            lock(&inner.connections).set_state(server_id, "offline");
            inner.suspend_reconnect(server_id);
        }
        inner.emit_changed();
        Ok(())
    }

    /// `getPresence(serverId = activeServerId)`.
    pub fn get_presence(&self, server_id: Option<&str>) -> Value {
        let server_id = server_id.map_or_else(|| self.active_server_id(), str::to_string);
        self.0.presence_snapshot(&server_id)
    }

    /// `getPresenceFor(serverId)`.
    pub async fn get_presence_for(&self, server_id: &str) -> Outcome<Value> {
        let inner = &self.0;
        let _operation = inner.owned()?;
        let fetched = inner
            .client_request(server_id, "/v1/team/presence", &decode::decoder(decode::presence_snapshot), RequestInit::default())
            .await;
        let snapshot = match fetched {
            Ok(snapshot) => {
                lock(&inner.presence).insert(server_id.to_string(), snapshot.clone());
                snapshot
            }
            Err(failure) => lock(&inner.presence).get(server_id).cloned().ok_or(failure)?,
        };
        Ok(inner.with_member_chat_colors(server_id, snapshot))
    }

    /// `refreshIdentity(serverId)`.
    pub async fn refresh_identity(&self, server_id: &str) -> Outcome<Value> {
        let inner = &self.0;
        let _operation = inner.owned()?;
        let server = lock(&inner.store).require(server_id)?;
        if server.is_webrtc() {
            return inner.refresh_webrtc(&server).await;
        }
        let identity = inner.verify_identity(server.api_url(), server.id(), server.fingerprint()).await?;
        {
            let mut connections = lock(&inner.connections);
            connections.set_compatibility(server.id(), identity.compatibility.clone());
            connections.clear_issue(server.id());
        }
        let mut patch = Map::new();
        patch.insert("name".into(), json!(identity.server_name));
        patch.insert("logoVersion".into(), json!(identity.logo_version));
        inner.update(server.id(), &patch).await?;
        inner.emit_changed();
        required_summary(inner.list(), server.id())
    }

    /// `applyAppearance(serverId, appearance)`.
    pub async fn apply_appearance(&self, server_id: &str, appearance: Value) -> Outcome<Value> {
        let inner = &self.0;
        let _operation = inner.owned()?;
        let mut patch = Map::new();
        patch.insert("appearance".into(), appearance);
        inner.update(server_id, &patch).await?;
        inner.emit_changed();
        required_summary(inner.list(), server_id)
    }

    /// `listMembers(serverId)`.
    pub async fn list_members(&self, server_id: &str) -> Outcome<Value> {
        let inner = &self.0;
        let _operation = inner.owned()?;
        let members = if inner.control_plane_for(server_id)? {
            inner.control_plane_members(server_id).await?
        } else {
            let members = inner
                .client_request(server_id, "/v1/team/members", &decode::decoder(decode::team_members), RequestInit::default())
                .await?;
            members.as_array().cloned().unwrap_or_default()
        };
        Ok(Value::Array(inner.with_member_colors(server_id, members)))
    }

    /// `listPeople(serverId)`: the members that a group chat can take (`POST /v1/team/people`: no email, and a plain
    /// member may read it). A hosted server whose computer may sleep answers from the account directory, and this
    /// computer from its own team.
    pub async fn list_people(&self, server_id: &str) -> Outcome<Value> {
        let inner = &self.0;
        if server_id == LOCAL_SERVER_ID {
            let host = inner.config.services.host();
            host.refresh_members().await;
            return Ok(people_of(&host.team_members().await));
        }
        let _operation = inner.owned()?;
        if people_from_account(inner.control_plane_for(server_id)?, inner.supports_capability(server_id, GUEST_CHAT_CAPABILITY)) {
            return Ok(people_of(&inner.control_plane_members(server_id).await?));
        }
        let init = RequestInit { method: Some("POST".into()), body: Some(json!({})), timeout_ms: None };
        let answer = inner
            .client_request(server_id, "/v1/team/people", &decode::decoder(decode::team_people), init)
            .await?;
        Ok(answer.get("people").cloned().unwrap_or_else(|| Value::Array(Vec::new())))
    }

    /// `updateMember(serverId, { memberId, role?, disabled? })`.
    pub async fn update_member(&self, server_id: &str, input: &Value) -> Outcome<Value> {
        let inner = &self.0;
        let _operation = inner.owned()?;
        let result = async {
            if inner.control_plane_for(server_id)? {
                return inner.control_plane_update_member(server_id, input).await;
            }
            let member_id = input.get("memberId").and_then(Value::as_str).unwrap_or_default();
            let mut body = Map::new();
            for field in ["role", "disabled"] {
                if let Some(value) = input.get(field) {
                    body.insert(field.into(), value.clone());
                }
            }
            let path = format!("/v1/team/members/{}", urls::encode_uri_component(member_id));
            let init = RequestInit { method: Some("PATCH".into()), body: Some(Value::Object(body)), timeout_ms: None };
            inner.client_request(server_id, &path, &decode::decoder(decode::team_member), init).await
        }
        .await;
        inner.members_changed(server_id);
        let member = result?;
        Ok(inner.with_member_colors(server_id, vec![member.clone()]).into_iter().next().unwrap_or(member))
    }

    /// `removeMember(serverId, memberId)`.
    pub async fn remove_member(&self, server_id: &str, member_id: &str) -> Outcome<()> {
        let inner = &self.0;
        let _operation = inner.owned()?;
        let result = async {
            if inner.control_plane_for(server_id)? {
                inner.config.services.account().remove_remote_member(server_id, member_id).await?;
                let members = decode::decoder(decode::team_members);
                let told = inner.client_request(server_id, "/v1/team/members", &members, RequestInit::default());
                let _ = tokio::time::timeout(HOST_CLEAN_UP_WAIT, told).await;
                return Ok(Value::Null);
            }
            let path = format!("/v1/team/members/{}", urls::encode_uri_component(member_id));
            inner.client_request(server_id, &path, &http::decode_void(), RequestInit::method("DELETE")).await
        }
        .await;
        inner.members_changed(server_id);
        result.map(|_| ())
    }

    /// `listInvites(serverId)`.
    pub async fn list_invites(&self, server_id: &str) -> Outcome<Value> {
        let inner = &self.0;
        let _operation = inner.owned()?;
        if inner.control_plane_for(server_id)? {
            return inner.control_plane_invites(server_id).await;
        }
        inner.client_request(server_id, "/v1/team/invites", &decode::decoder(decode::team_invites), RequestInit::default()).await
    }

    /// `revokeInvite(serverId, inviteId)`.
    pub async fn revoke_invite(&self, server_id: &str, invite_id: &str) -> Outcome<()> {
        let inner = &self.0;
        let _operation = inner.owned()?;
        if inner.control_plane_for(server_id)? {
            inner.config.services.account().revoke_remote_invite(invite_id).await?;
            return Ok(());
        }
        let path = format!("/v1/team/invites/{}", urls::encode_uri_component(invite_id));
        inner.client_request(server_id, &path, &http::decode_void(), RequestInit::method("DELETE")).await.map(|_| ())
    }

    /// `createInvite(serverId, { role, email?, permanent? })`: through the account service for a `webrtc-v2` server;
    /// a host reached over HTTP makes no permanent invite.
    pub async fn create_invite(&self, server_id: &str, input: Value) -> Outcome<Value> {
        let inner = &self.0;
        let _operation = inner.owned()?;
        if inner.control_plane_for(server_id)? {
            return inner.control_plane_create_invite(server_id, &input).await;
        }
        if input.get("permanent").is_some_and(|permanent| permanent.as_bool() == Some(true)) {
            return Err(Failure::text("error.remote.permanentInviteUnsupported"));
        }
        inner
            .client_request(server_id, "/v1/team/invites", &decode::decoder(decode::invite_summary), RequestInit::post(input))
            .await
    }

    /// `setTyping({ agentId, typing }, serverId = activeServerId)`.
    pub fn set_typing(&self, agent_id: Option<&str>, typing: bool) {
        let server_id = self.active_server_id();
        if self.0.webrtc_typing(&server_id, crate::webrtc_manager::Typing::Agent(agent_id.map(str::to_string), typing)) {
            return;
        }
        self.0.send_client_event(&server_id, &codebot_team::client_events::ClientEvent::TeamTyping {
            target: agent_id.map(str::to_string),
            typing,
        });
    }

    /// `setDirectTyping({ memberId, typing }, serverId = activeServerId)`.
    pub fn set_direct_typing(&self, member_id: &str, typing: bool) {
        let server_id = self.active_server_id();
        if self.0.webrtc_typing(&server_id, crate::webrtc_manager::Typing::Direct(member_id.to_string(), typing)) {
            return;
        }
        self.0.send_client_event(&server_id, &codebot_team::client_events::ClientEvent::TeamDirectTyping {
            recipient_member_id: member_id.to_string(),
            typing,
        });
    }

    /// `listDirectThreads(serverId = activeServerId)`.
    pub async fn list_direct_threads(&self) -> Outcome<Value> {
        let server_id = self.active_server_id();
        self.request(&server_id, "/v1/direct/threads", &decode::decoder(decode::direct_thread_summaries), RequestInit::default())
            .await
    }

    /// `readDirectConversation(memberId, serverId = activeServerId)`.
    pub async fn read_direct_conversation(&self, member_id: &str) -> Outcome<Value> {
        let server_id = self.active_server_id();
        let path = format!("/v1/direct/conversations/{}", urls::encode_uri_component(member_id));
        self.request(&server_id, &path, &decode::decoder(decode::direct_conversation_snapshot), RequestInit::default()).await
    }

    /// `readDirectConversationPage(memberId, anchor, limit, serverId = activeServerId)`.
    pub async fn read_direct_conversation_page(&self, member_id: &str, anchor: &Value, limit: i64) -> Outcome<Value> {
        let server_id = self.active_server_id();
        let path = format!(
            "/v1/direct/conversations/{}/page{}",
            urls::encode_uri_component(member_id),
            urls::page_query(anchor, limit)
        );
        self.request(&server_id, &path, &decode::decoder(decode::direct_conversation_page), RequestInit::default()).await
    }

    /// `sendDirectMessage(input, serverId = activeServerId)`.
    pub async fn send_direct_message(&self, input: Value) -> Outcome<Value> {
        let server_id = self.active_server_id();
        self.request(&server_id, "/v1/direct/messages", &decode::decoder(decode::direct_message), RequestInit::post(input)).await
    }

    /// `markDirectRead({ memberId, throughSequence }, serverId = activeServerId)`.
    pub async fn mark_direct_read(&self, member_id: &str, through_sequence: Value) -> Outcome<Value> {
        let server_id = self.active_server_id();
        let path = format!("/v1/direct/conversations/{}/read", urls::encode_uri_component(member_id));
        self.request(
            &server_id,
            &path,
            &decode::decoder(decode::direct_read_state),
            RequestInit::post(json!({ "throughSequence": through_sequence })),
        )
        .await
    }

    /// `refreshRuntimeSnapshots()`.
    pub async fn refresh_runtime_snapshots(&self) {
        if self.0.config.headless_host {
            return;
        }
        self.0.refresh_runtime_snapshots();
    }

    /// `setRegisteredThisComputerServers(serverIds)`.
    pub fn set_unlisted_servers(&self, server_ids: impl IntoIterator<Item = String>) {
        *lock(&self.0.unlisted_servers) = server_ids.into_iter().collect();
    }

    pub fn set_registered_this_computer_servers(&self, server_ids: impl IntoIterator<Item = String>) {
        *lock(&self.0.registered_this_computer_servers) = server_ids.into_iter().collect();
    }

    /// `setThisComputerMembersListener(listener)`.
    pub fn set_this_computer_members_listener(&self, listener: impl Fn(&str) + Send + Sync + 'static) {
        *lock(&self.0.this_computer_members_changed) = Some(Box::new(listener));
    }

    /// `notificationLevels(serverId)`.
    pub async fn notification_levels(&self, server_id: &str) -> Outcome<Value> {
        let inner = &self.0;
        if server_id == LOCAL_SERVER_ID || !inner.supports_capability(server_id, AGENT_NOTIFICATION_LEVELS_CAPABILITY) {
            return Ok(inner.cached_levels(server_id));
        }
        let _operation = inner.owned()?;
        let snapshot = inner
            .client_request(
                server_id,
                "/v1/agent-notification-levels",
                &decode::decoder(decode::notification_levels),
                RequestInit::post(json!({})),
            )
            .await?;
        inner.remember_levels(server_id, snapshot.clone());
        Ok(snapshot)
    }

    /// `setAgentNotificationLevel(serverId, { agentId, level })`: for this computer, the owner's entry of the local
    /// level store (its listener sends `agent-notification-levels-changed`); for a joined server, the host's answer,
    /// remembered.
    pub async fn set_agent_notification_level(&self, server_id: &str, agent_id: &str, level: Option<&str>) -> Outcome<Value> {
        let inner = &self.0;
        if server_id == LOCAL_SERVER_ID {
            let Some(local) = &inner.config.local_levels else {
                return Err(Failure::text("error.team.agentNotificationLevelsUnsupported"));
            };
            return local.set(OWNER_NOTIFICATION_KEY, agent_id, level).await;
        }
        if !inner.supports_capability(server_id, AGENT_NOTIFICATION_LEVELS_CAPABILITY) {
            return Err(Failure::text("error.team.agentNotificationLevelsUnsupported"));
        }
        let snapshot = self
            .request(
                server_id,
                "/v1/agent-notification-levels/set",
                &decode::decoder(decode::notification_levels),
                RequestInit::post(json!({ "agentId": agent_id, "level": level })),
            )
            .await?;
        inner.remember_levels(server_id, snapshot.clone());
        Ok(snapshot)
    }

    /// The owner mutes the agent or chat `agent_id` of this computer until `until` (ms since 1970). Only the local
    /// server keeps an end time: the route of a joined server has no field for it.
    pub async fn mute_agent_until(&self, server_id: &str, agent_id: &str, until: u64) -> Outcome<Value> {
        let local = self.0.config.local_levels.as_ref().filter(|_| server_id == LOCAL_SERVER_ID);
        let Some(local) = local else { return Err(Failure::text("error.team.agentNotificationLevelsUnsupported")) };
        local.set_until(OWNER_NOTIFICATION_KEY, agent_id, until).await
    }

    /// `checkRemoteDesktopSetup(serverId)`.
    pub async fn check_remote_desktop_setup(&self, server_id: &str) -> Outcome<Value> {
        if !self.supports_capability(server_id, REMOTE_DESKTOP_SETUP_CAPABILITY) {
            return Err(Failure::text("error.remote.desktopSetupHostUpdate"));
        }
        self.request(server_id, "/v1/remote-screen/setup", &decode::decoder(decode::remote_desktop_setup), RequestInit::post(json!({})))
            .await
    }

    /// `testRemoteDesktop({ serverId, sessionId, action })`.
    pub async fn test_remote_desktop(&self, server_id: &str, session_id: &str, action: &str) -> Outcome<Value> {
        if !self.supports_capability(server_id, REMOTE_DESKTOP_SETUP_CAPABILITY) {
            return Err(Failure::text("error.remote.desktopTestHostUpdate"));
        }
        self.request(
            server_id,
            "/v1/remote-screen/test",
            &decode::decoder(decode::remote_desktop_test),
            RequestInit::post(json!({ "sessionId": session_id, "action": action })),
        )
        .await
    }

    /// `setThisComputerServers(serverIds)`.
    pub fn set_this_computer_servers(&self, server_ids: impl IntoIterator<Item = String>) {
        *lock(&self.0.this_computer_servers) = server_ids.into_iter().collect();
        self.0.emit_changed();
    }

    /// `requestDirectoryRefresh()`: the event reaches the listeners, then the account's host list is read again.
    pub fn request_directory_refresh(&self) {
        self.0.hub.publish("directoryInvalidated", &json!([]));
        self.read_directory_again();
    }

    fn read_directory_again(&self) {
        {
            let mut refresh = lock(&self.0.directory_refresh);
            if std::mem::replace(&mut refresh.running, true) {
                refresh.again = true;
                return;
            }
        }
        let manager = self.clone();
        let started = self.0.background(async move {
            loop {
                let _ = manager.sync_remote_hosts().await;
                let mut refresh = lock(&manager.0.directory_refresh);
                if !std::mem::take(&mut refresh.again) {
                    refresh.running = false;
                    return;
                }
            }
        });
        if !started {
            lock(&self.0.directory_refresh).running = false;
        }
    }

    pub(crate) async fn read_old_directory_again(&self) {
        let due = lock(&self.0.directory_refresh).next_read_at.is_none_or(|at| at <= tokio::time::Instant::now());
        if due && self.0.app_focused.load(Ordering::SeqCst) && self.0.config.services.account().has_session().await {
            self.read_directory_again();
        }
    }

    /// `teamWebRtcBridge.on("accountServersChanged", () => remoteServers.invalidateDirectory())` of
    /// `application-services.ts`: Signal tells each signed-in socket of the account (`account-servers-changed`) when a
    /// server of the account is added, removed or changed, for example when another computer of the account publishes
    /// itself. The list of joined servers is then read again, so that computer shows on this one without a restart.
    /// The app's bridge exists only after the shell's setup, so the listener is added when it exists (after the start,
    /// or at the first directory sync). True when the listener is on.
    fn watch_account_servers(&self) -> bool {
        let inner = &self.0;
        if inner.account_servers_watched.load(Ordering::SeqCst) {
            return true;
        }
        let Some(bridge) = codebot_team_webrtc::app_bridge() else { return false };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return false };
        if inner.account_servers_watched.swap(true, Ordering::SeqCst) {
            return true;
        }
        let weak = Arc::downgrade(inner);
        bridge.on(Arc::new(move |event: &codebot_team_webrtc::messages::BridgeEvent| {
            use codebot_team_webrtc::messages::BridgeEvent;
            if matches!(event, BridgeEvent::SignalReady { .. } | BridgeEvent::HostWaiting { .. }) {
                runtime.spawn(read_directory_after_signal(weak.clone()));
                return;
            }
            if !matches!(event, BridgeEvent::AccountServersChanged { .. }) {
                return;
            }
            let Some(inner) = weak.upgrade() else { return };
            let manager = RemoteServerManager(inner);
            tracing::info!("The servers of the account changed: reading the server list again.");
            runtime.spawn(async move {
                manager.invalidate_directory().await;
                // A computer that just published itself registers before its host is online at Signal, so the first
                // connect can find it offline (and the next try of an offline host is minutes away). Try again soon.
                for delay in [10, 30, 90] {
                    tokio::time::sleep(std::time::Duration::from_secs(delay)).await;
                    if manager.0.stopping.load(Ordering::SeqCst) {
                        return;
                    }
                    manager.0.retry_all_offline_hosts();
                }
            });
        }));
        true
    }

    /// `invalidateDirectory()`.
    pub async fn invalidate_directory(&self) {
        self.0.retry_offline_hosts();
        self.request_directory_refresh();
    }

    /// Whether the main window has the focus, as the last `setAppFocused` said.
    pub fn app_focused(&self) -> bool {
        self.0.app_focused.load(Ordering::SeqCst)
    }

    /// `setAppFocused(focused)`.
    pub async fn set_app_focused(&self, focused: bool) {
        self.0.app_focused.store(focused, Ordering::SeqCst);
        self.0.sync_focus_use();
        self.0.set_stream_focused(focused);
    }

    /// `wake()`.
    pub async fn wake(&self) {
        self.0.wake();
    }

    /// `startEventConnections()`.
    pub async fn start_event_connections(&self) {
        if self.0.config.headless_host {
            return;
        }
        self.0.start_stream();
    }

    /// `setChatWindowServers(serverIds)`.
    pub fn set_chat_window_servers(&self, server_ids: HashSet<String>) {
        self.0.set_chat_window_servers(server_ids);
    }

    pub fn wants_conversations(&self, server_id: &str) -> bool {
        self.0.wants_conversations(server_id)
    }

    /// `stop()`.
    pub async fn stop(&self) {
        let inner = &self.0;
        if inner.stopping.swap(true, Ordering::SeqCst) {
            return;
        }
        {
            let mut focus = lock(&inner.focus);
            focus.target = None;
            if let Some(timer) = focus.timer.take() {
                timer.abort();
            }
        }
        if let Some(timer) = lock(&inner.mute_timer).take() {
            timer.abort();
        }
        inner.stop_stream();
        inner.viewer_proxy.stop();
        inner.webrtc.stop().await;
        inner.trace.flush().await;
        inner.clear_refresh();
        lock(&inner.compatibility_requests).clear();
        inner.files.clear();
        loop {
            let done = inner.operations_done.notified();
            if inner.operations.load(Ordering::SeqCst) == 0 {
                break;
            }
            done.await;
        }
        let _permit = inner.selections.lock().await;
        inner.stopped.store(true, Ordering::SeqCst);
    }

    /// `#emitChanged()`.
    pub fn emit_changed(&self) {
        self.0.emit_changed();
    }

    /// `remoteSessionCache.setEnabled(keepBetweenRuns)` (`app:set-remote-session-reuse`).
    pub async fn set_session_reuse(&self, keep_between_runs: bool) {
        self.0.webrtc.set_session_reuse(keep_between_runs).await;
    }

    /// `hostedServerStarting(serverId)`: the hosted server of a `webrtc-v2` entry starts. The Signal service holds the
    /// connects until the host is online (`setWaitForHost`), and the reconnects come every 5 s (`setHostStarting`),
    /// until the host connects or the server is removed.
    pub fn hosted_server_starting(&self, server_id: &str) {
        let inner = &self.0;
        if inner.stopping.load(Ordering::SeqCst)
            || !lock(&inner.store).has(server_id)
            || lock(&inner.connections).state_for(server_id) == Some("online")
        {
            return;
        }
        lock(&inner.hosted_starts).insert(server_id.to_string());
        inner.set_host_starting(server_id, true);
        inner.webrtc.set_wait_for_host(server_id, true);
    }
}

fn join_parts(value: Value) -> (String, String) {
    let text = |index: usize| value.get(index).and_then(Value::as_str).unwrap_or_default().to_string();
    (text(0), text(1))
}

/// `getSignedInUser().email.trim().toLowerCase()`.
pub(crate) async fn account_email(services: &AppServices) -> Outcome<String> {
    let user = services.account().get_signed_in_user().await?;
    let email = user.get("email").and_then(Value::as_str).unwrap_or_default();
    Ok(codebot_team::js::js_trim(email).to_lowercase())
}

/// `REMOTE_PICTURES_DIRECTORY`.
const REMOTE_PICTURES_DIRECTORY: &str = "remote-pictures";

/// `sameAppearance(left, right)`.
fn same_appearance(left: Option<&Value>, right: &Value) -> bool {
    let left = left.filter(|value| !value.is_null());
    match (left, right.is_null()) {
        (None, right_null) => right_null,
        (Some(_), true) => false,
        (Some(left), false) => left.get("shape") == right.get("shape") && left.get("color") == right.get("color"),
    }
}

/// `requiredServerSummary(servers, serverId)`.
pub(crate) fn required_summary(servers: Vec<Value>, server_id: &str) -> Outcome<Value> {
    servers
        .into_iter()
        .find(|server| server.get("id").and_then(Value::as_str) == Some(server_id))
        .ok_or_else(|| Failure::text("error.remote.serverNotLoaded"))
}

/// `remoteServerSummaries(...)`.
fn summaries(
    state: &StoreState,
    connections: &Connections,
    this_computer: &HashSet<String>,
) -> Vec<Value> {
    let mut out = vec![json!({
        "id": LOCAL_SERVER_ID,
        "notificationsMuted": false,
        "notificationsMutedUntil": null,
        "notificationLevel": "all",
        "name": "Local",
        "kind": "local",
        "state": "online",
        "apiUrl": null,
        "remoteDesktopAvailable": false,
        "logoUrl": null,
        "role": null,
        "active": state.active_server_id == LOCAL_SERVER_ID,
        "compatibility": null,
        "issue": null,
    })];
    for server in &state.servers {
        let status = connections.status_for(server.id());
        let mut summary = Map::new();
        summary.insert("id".into(), json!(server.id()));
        summary.insert("notificationsMuted".into(), json!(false));
        summary.insert("notificationsMutedUntil".into(), Value::Null);
        summary.insert("notificationLevel".into(), json!("all"));
        summary.insert("name".into(), json!(server.name()));
        summary.insert("kind".into(), json!("remote"));
        summary.insert("state".into(), json!(status.state));
        summary.insert("apiUrl".into(), if server.is_webrtc() { Value::Null } else { json!(server.api_url()) });
        summary.insert("remoteDesktopAvailable".into(), json!(server.remote_desktop_available()));
        if let Some(platform) = server.host_platform() {
            summary.insert("platform".into(), json!(platform));
        }
        let logo = server.logo_version().flatten().filter(|version| !version.is_empty());
        summary.insert(
            "logoUrl".into(),
            logo.map_or(Value::Null, |version| json!(urls::remote_server_logo_url(server.id(), version))),
        );
        if let Some(appearance) = server.appearance() {
            summary.insert("appearance".into(), appearance.clone());
        }
        summary.insert("role".into(), json!(server.role()));
        summary.insert("active".into(), json!(state.active_server_id == server.id()));
        if let Some(limit) = server.member_limit() {
            summary.insert("memberLimit".into(), limit.clone());
        }
        if this_computer.contains(server.id()) {
            summary.insert("thisComputer".into(), json!(true));
        } else if server.role() == "owner" {
            summary.insert("usageHandoff".into(), json!(state.usage_handoff_on(server.id())));
        }
        summary.insert("compatibility".into(), status.compatibility.to_value());
        summary.insert("issue".into(), status.issue.as_ref().map_or(Value::Null, |issue| issue.to_value()));
        summary.insert("connectionSequence".into(), json!(status.connection_sequence));
        if status.capabilities_pending {
            summary.insert("capabilitiesPending".into(), json!(true));
        }
        summary.insert("hostRestart".into(), status.host_restart.as_ref().map_or(Value::Null, |restart| restart.to_value()));
        out.push(Value::Object(summary));
    }
    out
}

/// Signal tells a change of the account's servers only to the sockets that are open at that moment. A socket that opened
/// can have missed one, so the list is read again: at once, and then one time in a minute for all sockets.
async fn read_directory_after_signal(inner: std::sync::Weak<Inner>) {
    let now = tokio::time::Instant::now();
    let read_at = {
        let Some(inner) = inner.upgrade() else { return };
        let mut refresh = lock(&inner.directory_refresh);
        if refresh.signal_read_at.is_some_and(|planned| planned > now) {
            return;
        }
        let read_at = refresh.signal_read_at.map_or(now, |last| now.max(last + DIRECTORY_READS_AFTER_SIGNAL));
        refresh.signal_read_at = Some(read_at);
        read_at
    };
    tokio::time::sleep_until(read_at).await;
    if let Some(inner) = inner.upgrade() {
        RemoteServerManager(inner).read_directory_again();
    }
}

impl Inner {
    /// `#owned`: a stopped manager refuses every operation; `stop` waits for the operations that run.
    pub(crate) fn owned(&self) -> Outcome<Operation> {
        let this = self.self_arc().filter(|_| !self.stopped.load(Ordering::SeqCst));
        let Some(this) = this else { return Err(Failure::text("error.remote.connectionCancelled")) };
        this.operations.fetch_add(1, Ordering::SeqCst);
        Ok(Operation(this))
    }

    /// `#background(#owned(operation))`: the operation runs in the background; its failure is dropped.
    pub(crate) fn background(&self, operation: impl std::future::Future<Output = ()> + Send + 'static) -> bool {
        let Ok(guard) = self.owned() else { return false };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return false };
        runtime.spawn(async move {
            operation.await;
            drop(guard);
        });
        true
    }

    pub(crate) fn directory_was_read(&self, read: bool) {
        let wait = if read { DIRECTORY_READ_EVERY } else { DIRECTORY_READ_AFTER_FAILURE };
        lock(&self.directory_refresh).next_read_at = Some(tokio::time::Instant::now() + wait);
    }

    pub(crate) fn forget_directory_read(&self) {
        lock(&self.directory_refresh).next_read_at = None;
    }

    pub(crate) fn begin_in_order(
        &self,
        operation: impl std::future::Future<Output = ()> + Send + 'static,
        finish: impl FnOnce(std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>),
    ) {
        let Ok(_guard) = self.owned() else { return };
        let mut operation: std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> = Box::pin(operation);
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        if operation.as_mut().poll(&mut context).is_pending() {
            finish(operation);
        }
    }

    pub(crate) fn list(&self) -> Vec<Value> {
        let now = js::now_ms();
        let mut servers = {
            let state = lock(&self.store);
            let connections = lock(&self.connections);
            let this_computer = lock(&self.this_computer_servers);
            summaries(&state, &connections, &this_computer)
        };
        self.add_account_fields(&mut servers);
        for server in &mut servers {
            let online = server.get("state").and_then(Value::as_str) == Some("online");
            let path = server.get("id").and_then(Value::as_str).and_then(|id| self.webrtc.link_path(id));
            if online && let (Some(path), Some(entry)) = (path, server.as_object_mut()) {
                entry.insert("connectionPath".into(), json!(path.as_str()));
            }
            let summary = server.get("id").and_then(Value::as_str).and_then(|id| self.attention_of(id));
            if online && let (Some(summary), Value::Object(entry)) = (summary, server) {
                entry.insert("attention".into(), summary);
            }
        }
        let state = lock(&self.store);
        for server in &mut servers {
            let id = server.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
            let mute = state.mute_state(&id, now);
            let level = self
                .cached_levels(&id)
                .get("server")
                .and_then(Value::as_str)
                .map_or_else(|| state.notification_level(&id), str::to_string);
            if let Value::Object(summary) = server {
                summary.insert("notificationsMuted".into(), json!(mute.muted));
                summary.insert(
                    "notificationsMutedUntil".into(),
                    mute.muted_until.map_or(Value::Null, |until| serde_json::Number::from_f64(until).map_or(Value::Null, Value::Number)),
                );
                summary.insert("notificationLevel".into(), json!(level));
            }
        }
        servers
    }

    pub(crate) fn supports_capability(&self, server_id: &str, capability: &str) -> bool {
        lock(&self.connections)
            .compatibility_for(server_id)
            .is_some_and(|compatibility| compatibility.capabilities.iter().any(|name| name == capability))
    }

    /// `cachedNotificationLevels(serverId)`.
    pub(crate) fn cached_levels(&self, server_id: &str) -> Value {
        if server_id == LOCAL_SERVER_ID {
            return self
                .config
                .local_levels
                .as_ref()
                .map_or_else(crate::levels::empty_snapshot, |levels| levels.snapshot(OWNER_NOTIFICATION_KEY, &[]));
        }
        lock(&self.synced_levels).get(server_id).cloned().unwrap_or_else(crate::levels::empty_snapshot)
    }

    /// `#rememberLevels(serverId, snapshot)`.
    pub(crate) fn remember_levels(&self, server_id: &str, snapshot: Value) {
        let before = lock(&self.synced_levels).get(server_id).and_then(|levels| levels.get("server").cloned()).unwrap_or(Value::Null);
        let after = snapshot.get("server").cloned().unwrap_or(Value::Null);
        lock(&self.synced_levels).insert(server_id.to_string(), snapshot);
        if before != after {
            self.emit_changed();
        }
    }

    /// `#emitChanged()`.
    pub(crate) fn emit_changed(&self) {
        self.sync_focus_use();
        self.hub.publish("changed", &json!([self.list()]));
    }

    /// A change of the list that is not a selection (`replaceServers`).
    pub(crate) fn bump_revision(&self) {
        self.revision.fetch_add(1, Ordering::SeqCst);
    }

    pub(crate) fn set_active_server_id(&self, server_id: &str) -> u64 {
        lock(&self.store).set_active(server_id);
        self.revision.fetch_add(1, Ordering::SeqCst) + 1
    }

    fn restore_selection(&self, selection: store::Selection) {
        let mut state = lock(&self.store);
        state.active_server_id = selection.active_server_id;
        state.unreadable_active_server_id = selection.unreadable_active_server_id;
        self.revision.fetch_add(1, Ordering::SeqCst);
    }

    /// `persist()`: the state at the call, with the notification and sharing lists at the write.
    pub(crate) async fn persist(&self) -> Outcome<()> {
        let snapshot = lock(&self.store).clone();
        let _permit = self.file.permit().await;
        let mut written = snapshot;
        {
            let state = lock(&self.store);
            written.muted_server_ids = state.muted_server_ids.clone();
            written.server_notifications = state.server_notifications.clone();
            written.browser_egress_server_ids = state.browser_egress_server_ids.clone();
            written.usage_handoff_off_ids = state.usage_handoff_off_ids.clone();
        }
        self.file.write(store::file_text(&written)).await
    }

    /// `store.attachLocal(server)`: puts the server in place of the entry with its id, or at the end.
    pub(crate) async fn attach_local(&self, server: StoredServer) -> Outcome<()> {
        {
            let mut state = lock(&self.store);
            state.forget_unreadable(server.id());
            match state.servers.iter().position(|candidate| candidate.id() == server.id()) {
                Some(index) => state.servers[index] = server,
                None => state.servers.push(server),
            }
        }
        self.persist().await
    }

    /// `#writeNotificationsEffect(serverId, change)`.
    async fn write_notifications(
        &self,
        server_id: &str,
        change: impl FnOnce(&StoreState) -> (Vec<String>, Vec<(String, store::Notifications)>),
    ) -> Outcome<()> {
        let _permit = self.file.permit().await;
        let next = {
            let state = lock(&self.store);
            if server_id != LOCAL_SERVER_ID && !state.has(server_id) {
                return Err(Failure::text("error.remote.serverNotFound"));
            }
            let (muted, notifications) = change(&state);
            let mut next = state.clone();
            next.muted_server_ids = muted;
            next.server_notifications = notifications;
            next
        };
        self.file.write(store::file_text(&next)).await?;
        let mut state = lock(&self.store);
        state.muted_server_ids = next.muted_server_ids;
        state.server_notifications = next.server_notifications;
        Ok(())
    }

    /// `update(serverId, patch)`: the server after the change, `None` when the server is not in the list.
    pub(crate) async fn update(&self, server_id: &str, patch: &Map<String, Value>) -> Outcome<Option<StoredServer>> {
        let updated = {
            let mut state = lock(&self.store);
            let Some(index) = state.servers.iter().position(|server| server.id() == server_id) else { return Ok(None) };
            let updated = state.servers[index].patched(patch);
            state.servers[index] = updated.clone();
            updated
        };
        self.persist().await?;
        Ok(Some(updated))
    }

    fn schedule_mute_expiry(self: &Arc<Self>) {
        let mut timer = lock(&self.mute_timer);
        if let Some(previous) = timer.take() {
            previous.abort();
        }
        let Some(expiry) = lock(&self.store).next_mute_expiry(js::now_ms()) else { return };
        let delay = ((expiry - js::now_ms()).max(0.0) + 1.0).min(TIMER_LIMIT_MS);
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
        let weak = Arc::downgrade(self);
        *timer = Some(runtime.spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(delay as u64)).await;
            if let Some(inner) = weak.upgrade() {
                inner.schedule_mute_expiry();
                inner.emit_changed();
            }
        }));
    }

    pub(crate) fn initialize_connection_states(&self) {
        let ids: Vec<(String, bool)> = lock(&self.store).servers.iter().map(|server| (server.id().to_string(), server.is_webrtc())).collect();
        let mut connections = lock(&self.connections);
        for (id, webrtc) in ids {
            if connections.state_for(&id).is_some() {
                continue;
            }
            connections.set_state(&id, "offline");
            if webrtc {
                connections.start_checking_compatibility(&id);
            }
        }
    }

    fn parse_invite(&self, invite_url: &str) -> Outcome<invite::InvitePayload> {
        let invite = invite::parse_pasted_invite(invite_url, &self.config.invites).map_err(Failure::plain)?;
        if let Some(service) = &self.config.invites.self_hosted_api_origin
            && url::Url::parse(&invite.api_url).map(|url| url.origin().ascii_serialization()).ok().as_deref()
                != Some(service.as_str())
        {
            return Err(Failure::text("error.remote.inviteOtherService"));
        }
        Ok(invite)
    }

    /// `#clearServerConnectionState(serverId)`.
    pub(crate) fn clear_server_connection_state(&self, server_id: &str) {
        self.clear_hosted_start(server_id);
        self.forget_stream(server_id);
        self.forget_refresh(server_id);
        lock(&self.connections).forget(server_id);
        lock(&self.compatibility_requests).remove(server_id);
        lock(&self.presence).remove(server_id);
        self.files.forget(server_id);
        self.forget_attention(server_id);
    }

    /// `#clearHostedStart(serverId)`: the connects of the server no longer wait for its host.
    pub(crate) fn clear_hosted_start(&self, server_id: &str) {
        if lock(&self.hosted_starts).remove(server_id) {
            self.webrtc.set_wait_for_host(server_id, false);
        }
    }

    /// `#forgetPictures(serverId)`: the saved pictures of the server in every account folder of
    /// `<userData>/remote-pictures`; downloads of the server that run now are not saved.
    pub(crate) fn forget_pictures(&self, server_id: &str) {
        let Some(inner) = self.this.upgrade() else { return };
        inner.pictures.forget_downloads(server_id);
        let server_id = server_id.to_string();
        self.background(async move { inner.pictures.remove_server(&server_id).await });
    }

    /// `#withMemberChatColors(serverId, snapshot)`.
    pub(crate) fn with_member_chat_colors(&self, server_id: &str, mut snapshot: Value) -> Value {
        if let Some(members) = snapshot.get_mut("members").and_then(Value::as_array_mut) {
            let colored = self.with_member_colors(server_id, std::mem::take(members));
            *members = colored;
        }
        snapshot
    }

    /// `getPresence(serverId)`: the kept snapshot (or an empty one) with the member chat colors.
    pub(crate) fn presence_snapshot(&self, server_id: &str) -> Value {
        let snapshot = lock(&self.presence).get(server_id).cloned().unwrap_or_else(|| {
            json!({ "serverId": server_id, "members": [], "updatedAt": js::iso_string(js::now_ms()) })
        });
        self.with_member_chat_colors(server_id, snapshot)
    }

    /// `#applyServerIdentity(serverId, identity)`.
    pub(crate) fn apply_server_identity(&self, server_id: &str, server_name: Value, logo_version: Value) {
        let Some(this) = self.self_arc() else { return };
        let server_id = server_id.to_string();
        self.background(async move {
            let mut patch = Map::new();
            patch.insert("name".into(), server_name);
            patch.insert("logoVersion".into(), logo_version);
            if this.update(&server_id, &patch).await.is_ok() {
                this.emit_changed();
            }
        });
    }

    /// `#applyHostAppearance(serverId, { appearance })`.
    pub(crate) fn apply_host_appearance(&self, server_id: &str, appearance: Value) {
        let current = lock(&self.store).find(server_id).and_then(|server| server.appearance().cloned());
        if same_appearance(current.as_ref(), &appearance) {
            return;
        }
        let Some(this) = self.self_arc() else { return };
        let server_id = server_id.to_string();
        self.background(async move {
            let mut patch = Map::new();
            patch.insert("appearance".into(), appearance);
            if this.update(&server_id, &patch).await.is_ok() {
                this.emit_changed();
            }
        });
    }

    /// `#applyHostRestart(serverId, { state, version })`.
    pub(crate) fn apply_host_restart(&self, server_id: &str, event: &Value) {
        let state = event.get("state").and_then(Value::as_str).unwrap_or_default();
        let restart = (state != "none").then(|| crate::connections::HostRestart {
            state: state.to_string(),
            version: event.get("version").and_then(Value::as_str).map(str::to_string),
        });
        let changed = lock(&self.connections).set_host_restart(server_id, restart);
        if changed {
            self.emit_changed();
        }
    }

    /// `#membersChanged(serverId)`.
    fn members_changed(&self, server_id: &str) {
        if !lock(&self.this_computer_servers).contains(server_id) {
            return;
        }
        if let Some(listener) = lock(&self.this_computer_members_changed).as_ref() {
            listener(server_id);
        }
    }

    /// `#presence.accept(serverId, snapshot)`.
    pub(crate) fn accept_presence(&self, server_id: &str, snapshot: Value) {
        lock(&self.presence).insert(server_id.to_string(), snapshot.clone());
        let colored = self.with_member_chat_colors(server_id, snapshot);
        self.hub.publish("presence", &json!([server_id, colored]));
    }

    pub(crate) fn has_presence(&self, server_id: &str) -> bool {
        lock(&self.presence).contains_key(server_id)
    }

    /// `#presence.markOffline(serverId)`.
    pub(crate) fn mark_presence_offline(&self, server_id: &str) {
        let Some(mut current) = lock(&self.presence).get(server_id).cloned() else { return };
        if let Some(members) = current.get_mut("members").and_then(Value::as_array_mut) {
            for member in members {
                if let Value::Object(record) = member {
                    record.insert("online".into(), json!(false));
                    record.insert("typingAgentId".into(), Value::Null);
                }
            }
        }
        if let Value::Object(record) = &mut current {
            record.insert("updatedAt".into(), json!(js::iso_string(js::now_ms())));
        }
        self.accept_presence(server_id, current);
    }

    /// `#syncFocusUse()`.
    fn sync_focus_use(&self) {
        let server_id = lock(&self.store).active_server_id.clone();
        let focused = !self.stopping.load(Ordering::SeqCst)
            && self.app_focused.load(Ordering::SeqCst)
            && lock(&self.connections).state_for(&server_id) == Some("online")
            && self.supports_capability(&server_id, FOCUS_USE_CAPABILITY);
        self.set_focus_target(focused.then_some(server_id));
    }

    fn set_focus_target(&self, target: Option<String>) {
        let mut focus = lock(&self.focus);
        if focus.target == target {
            return;
        }
        focus.target = target;
        drop(focus);
        self.schedule_focus_use();
    }

    fn schedule_focus_use(&self) {
        let mut focus = lock(&self.focus);
        if let Some(timer) = focus.timer.take() {
            timer.abort();
        }
        let Some(server_id) = focus.target.clone() else { return };
        let delay = focus.sent_at.get(&server_id).map_or(0.0, |last| (last + FOCUS_USE_INTERVAL_MS - js::now_ms()).max(0.0));
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
        let Some(this) = self.self_arc() else { return };
        focus.timer = Some(runtime.spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(delay as u64)).await;
            {
                let mut focus = lock(&this.focus);
                focus.timer = None;
                focus.sent_at.insert(server_id.clone(), js::now_ms());
            }
            let ping = Arc::clone(&this);
            let target = server_id.clone();
            tokio::spawn(async move {
                if ping.owned().is_ok() {
                    let _ = ping.client_request(&target, "/v1/client/focus", &http::accept_empty(), RequestInit::post(json!({}))).await;
                }
            });
            this.schedule_focus_use();
        }));
    }

    /// The `Arc` of this manager (timers keep it while they wait).
    pub(crate) fn self_arc(&self) -> Option<Arc<Self>> {
        self.this.upgrade()
    }
}
