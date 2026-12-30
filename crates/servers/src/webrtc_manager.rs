//! The `webrtc-v2` parts of `remote-server-manager.ts`: the account's host directory (`#syncWebRtcHostsOnce`), the
//! transport events (`connected`, `disconnected`, `connectFailed`, `event`, `error`), the joins and previews of an
//! invitation of the account service, the retry, the removal, the hidden flag and the typing signals of a WebRTC
//! server.
use crate::LOCAL_SERVER_ID;
use crate::directory::{self, Reconcile};
use crate::error::{Failure, Outcome};
use crate::manager::{Inner, RemoteServerManager, account_email, lock, required_summary};
use crate::store::StoredServer;
use crate::trace::Phase;
use crate::webrtc::TransportEvent;
use codebot_app_services::chat_invitations;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

const CHAT_SERVER_NAME_PREFIX: &str = "Chat: ";
const ACCEPTED_HOST_RETRIES: [std::time::Duration; 3] =
    [std::time::Duration::from_secs(2), std::time::Duration::from_secs(10), std::time::Duration::from_secs(30)];

/// The account's view of the hosts (`#accountHidden`, `#keyChangedAt`).
#[derive(Default)]
pub(crate) struct WebRtcHosts {
    pub(crate) account_hidden: HashMap<String, bool>,
    pub(crate) key_changed_at: HashMap<String, f64>,
    /// `#localMemberLimit`: the `memberLimit` of this computer's own host in the account's list.
    pub(crate) local_member_limit: Option<Value>,
}

/// `isLocalDevelopmentApi(value)`.
fn is_local_development_api(value: &str) -> bool {
    url::Url::parse(value)
        .is_ok_and(|url| url.scheme() == "http" && matches!(url.host_str(), Some("localhost" | "127.0.0.1")))
}

fn origin(value: &str) -> Option<String> {
    url::Url::parse(value).ok().map(|url| url.origin().ascii_serialization())
}

/// The waits before the host is asked again if its remote desktop is ready.
const REMOTE_DESKTOP_CHECKS: [Duration; 3] = [Duration::from_secs(20), Duration::from_secs(60), Duration::from_secs(120)];
const REMOTE_DESKTOP_CHECK_LAST: Duration = Duration::from_secs(300);

/// The waits before the checks of a server whose session was revoked, until it is connected.
const REVOKED_CHECKS: [Duration; 4] = [Duration::ZERO, Duration::from_secs(5), Duration::from_secs(30), Duration::from_secs(120)];
const REVOKED_CHECK_LAST: Duration = Duration::from_secs(600);

/// The checks of a server whose session was revoked since its last connection.
#[derive(Default)]
pub(crate) struct RevokedChecks {
    tries: usize,
    waits: bool,
}

const BREAK_SHOWN_AFTER: Duration = Duration::from_secs(5);
const BREAK_OFFLINE_AFTER: Duration = Duration::from_secs(60);

#[derive(Clone, Copy)]
pub(crate) struct LinkBreak {
    since: tokio::time::Instant,
    host_waits: bool,
    dropped: bool,
}

/// `optionalHostKeyHandovers(preview.keyHandovers)` and `followHostKeyHandovers`.
fn follows_handovers(host_id: &str, trusted_fingerprint: &str, advertised: &str, handovers: Option<&Value>) -> bool {
    let handovers = directory::optional_host_key_handovers(handovers);
    !handovers.is_empty()
        && codebot_team::client::host_key_handover::follow_host_key_handovers(
            host_id,
            trusted_fingerprint,
            advertised,
            &handovers,
            codebot_team::client::host_key_handover::verify_host_key_signature,
        )
}

impl Inner {
    /// The listener of the transport events (set at the manager's creation).
    pub(crate) fn on_transport_event(self: &Arc<Self>, event: TransportEvent) {
        match event {
            TransportEvent::Connected(server_id) => self.on_transport_connected(&server_id),
            TransportEvent::Disconnected(server_id) => self.on_transport_disconnected(&server_id),
            TransportEvent::Interrupted(server_id) => self.on_transport_interrupted(&server_id),
            TransportEvent::Restored(server_id) => self.on_transport_restored(&server_id),
            TransportEvent::PathChanged => self.emit_changed(),
            TransportEvent::ConnectFailed(server_id, failure) => {
                if !lock(&self.store).has(&server_id) {
                    return;
                }
                self.report_failed_connect(&server_id, &failure);
                self.schedule_reconnect(&server_id);
            }
            TransportEvent::HostWaiting(server_id) => {
                self.forget_reconnect_attempts(&server_id);
                if self.hides_break(&server_id) {
                    if let Some(link_break) = lock(&self.breaks).get_mut(&server_id) {
                        link_break.host_waits = true;
                    }
                    return;
                }
                self.show_host_waiting(&server_id);
            }
            TransportEvent::ServiceAnswered => self.reconnect_after_service_return(),
            TransportEvent::Event(server_id, event) => self.handle_webrtc_event(&server_id, event),
            TransportEvent::Error(server_id, code, message) => {
                let restarting = (code == "host_unavailable" || !self.webrtc.is_connected(&server_id))
                    && lock(&self.connections).host_restart_for(&server_id).is_some();
                if code == "host_unavailable" && !restarting {
                    self.mark_host_offline(&server_id);
                }
                let applied = lock(&self.connections).report_transport_error(&server_id, &code, &message);
                if applied.changed {
                    self.emit_changed();
                }
                if applied.suspended {
                    self.suspend_server(&server_id);
                } else {
                    self.schedule_reconnect(&server_id);
                }
                if code == "session_revoked" {
                    self.hub.publish("directoryInvalidated", &json!([]));
                    self.reconnect_after_revocation(&server_id);
                }
            }
        }
    }

    fn show_host_waiting(self: &Arc<Self>, server_id: &str) {
        let offline = crate::texts::text("error.remote.hostOffline");
        if lock(&self.connections).report_transport_error(server_id, "host_unavailable", &offline).changed {
            self.emit_changed();
        }
    }

    fn show_people_left(&self, server_id: &str) {
        self.mark_presence_offline(server_id);
        self.clear_live_attention(server_id);
    }

    fn hides_break(&self, server_id: &str) -> bool {
        lock(&self.breaks).get(server_id).is_some_and(|link_break| link_break.since.elapsed() < BREAK_SHOWN_AFTER)
            && lock(&self.connections).state_for(server_id) == Some("online")
    }

    fn start_break(self: &Arc<Self>, server_id: &str) {
        let since = tokio::time::Instant::now();
        {
            let mut breaks = lock(&self.breaks);
            if breaks.contains_key(server_id) {
                return;
            }
            breaks.insert(server_id.to_string(), LinkBreak { since, host_waits: false, dropped: false });
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
        let (weak, id) = (Arc::downgrade(self), server_id.to_string());
        runtime.spawn(async move {
            tokio::time::sleep_until(since + BREAK_SHOWN_AFTER).await;
            let Some(this) = weak.upgrade() else { return };
            this.show_break(&id, since);
            drop(this);
            tokio::time::sleep_until(since + BREAK_OFFLINE_AFTER).await;
            let Some(this) = weak.upgrade() else { return };
            this.end_break_offline(&id, since);
        });
    }

    fn current_break(&self, server_id: &str, since: tokio::time::Instant) -> Option<LinkBreak> {
        lock(&self.breaks).get(server_id).copied().filter(|link_break| link_break.since == since)
    }

    fn show_break(self: &Arc<Self>, server_id: &str, since: tokio::time::Instant) {
        let Some(link_break) = self.current_break(server_id, since) else { return };
        if link_break.dropped {
            self.show_people_left(server_id);
        }
        if link_break.host_waits {
            self.show_host_waiting(server_id);
            return;
        }
        {
            let mut connections = lock(&self.connections);
            if connections.state_for(server_id) == Some("online") {
                connections.set_state(server_id, "connecting");
            }
        }
        self.emit_changed();
    }

    fn end_break_offline(self: &Arc<Self>, server_id: &str, since: tokio::time::Instant) {
        if self.current_break(server_id, since).is_none() || self.webrtc.is_connected(server_id) {
            return;
        }
        lock(&self.breaks).remove(server_id);
        {
            let mut connections = lock(&self.connections);
            if connections.state_for(server_id) != Some("connecting") {
                return;
            }
            connections.set_state(server_id, "offline");
        }
        self.emit_changed();
    }

    fn on_transport_interrupted(self: &Arc<Self>, server_id: &str) {
        if lock(&self.connections).state_for(server_id) == Some("online") {
            self.mark_seen_online(server_id);
            self.start_break(server_id);
        }
    }

    fn on_transport_restored(self: &Arc<Self>, server_id: &str) {
        if lock(&self.breaks).remove(server_id).is_none() || self.is_reconnect_suspended(server_id) {
            return;
        }
        {
            let mut connections = lock(&self.connections);
            if connections.state_for(server_id) != Some("connecting") {
                return;
            }
            connections.set_state(server_id, "online");
        }
        self.emit_changed();
    }

    fn report_failed_connect(self: &Arc<Self>, server_id: &str, failure: &Failure) {
        let service_away = crate::webrtc::is_service_reference(failure.reference().as_deref());
        if service_away {
            self.mark_service_away();
        }
        if self.hides_break(server_id) {
            return;
        }
        let changed = {
            let mut connections = lock(&self.connections);
            if service_away {
                connections.report_service_away(server_id, failure).changed
            } else if connections.has_issue(server_id) && !connections.waits_for_service(server_id) {
                false
            } else {
                connections.report_connect_failure(server_id, failure);
                true
            }
        };
        if changed {
            self.emit_changed();
        }
    }

    /// Signal ends the session of each person of a host when the access of one person ends there: the account service
    /// raises the auth epoch of the host (a removed member, a new owner). A person who is still in the account list of
    /// the host has not lost the access, so the connection starts again without an action, as the web client does. When
    /// the account does not answer, or the session ends again before the connection is up, the next check comes later.
    fn reconnect_after_revocation(self: &Arc<Self>, server_id: &str) {
        let Some(first) = self.next_revoked_check(server_id) else { return };
        let (weak, id) = (Arc::downgrade(self), server_id.to_string());
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
        // Not `background`: a stop of the manager must not wait for these long waits.
        runtime.spawn(async move {
            let mut wait = first;
            loop {
                tokio::time::sleep(wait).await;
                let Some(this) = weak.upgrade() else { return };
                let Ok(_operation) = this.owned() else { return };
                let stopped = this.is_reconnect_suspended(&id);
                let listed = stopped && this.sync_webrtc_hosts().await.is_ok();
                if let Some(check) = lock(&this.revoked_checks).get_mut(&id) {
                    check.waits = false;
                }
                if stopped && !listed {
                    let Some(next) = this.next_revoked_check(&id) else { return };
                    wait = next;
                    continue;
                }
                let server = lock(&this.store).find(&id).filter(|server| listed && server.is_webrtc()).cloned();
                let Some(server) = server else {
                    lock(&this.revoked_checks).remove(&id);
                    return;
                };
                lock(&this.connections).clear_issue(&id);
                if let Err(failure) = this.retry_webrtc(&server, false).await
                    && lock(&this.connections).state_for(&id) == Some("connecting")
                {
                    this.report_error(&id, &failure, Some("error"));
                }
                return;
            }
        });
    }

    /// The wait before the next check of a server whose session was revoked; `None` while a check waits.
    fn next_revoked_check(&self, server_id: &str) -> Option<Duration> {
        let mut checks = lock(&self.revoked_checks);
        let check = checks.entry(server_id.to_string()).or_default();
        if std::mem::replace(&mut check.waits, true) {
            return None;
        }
        check.tries += 1;
        Some(REVOKED_CHECKS.get(check.tries - 1).copied().unwrap_or(REVOKED_CHECK_LAST))
    }

    fn on_transport_connected(self: &Arc<Self>, server_id: &str) {
        lock(&self.revoked_checks).remove(server_id);
        lock(&self.breaks).remove(server_id);
        self.transport_connected(server_id);
        self.clear_hosted_start(server_id);
        self.mark_seen_online(server_id);
        let server = lock(&self.store).find(server_id).cloned();
        let capability_read = {
            let mut connections = lock(&self.connections);
            connections.mark_connected(server_id);
            server.as_ref().map(|_| connections.start_capability_read(server_id))
        };
        self.emit_changed();
        let this = Arc::clone(self);
        let id = server_id.to_string();
        self.background(async move {
            if let (Some(server), Some(read)) = (&server, capability_read) {
                this.read_capabilities(server, read).await;
            }
            this.trace.mark(&id, Phase::Compatibility, "ok");
            this.attention_read(&id);
            this.attention_read(crate::LOCAL_SERVER_ID);
            let manager = RemoteServerManager(Arc::clone(&this));
            let levels = async {
                let _ = manager.notification_levels(&id).await;
            };
            let roster = async {
                let outcome = if this.refresh_agent_state(&id).await.is_ok() { "ok" } else { "error" };
                this.trace.mark(&id, Phase::FirstRequest, outcome);
            };
            let probe = async {
                if server.is_some() {
                    this.check_remote_desktop(&id).await;
                    this.watch_remote_desktop(&id);
                }
            };
            tokio::join!(levels, roster, probe);
        });
    }

    /// Asks the host if its remote desktop is ready, and keeps the answer. A host advertises `remote-desktop` only
    /// while its screen capture works, so a host without the capability is asked for its capabilities again.
    pub(crate) async fn check_remote_desktop(self: &Arc<Self>, server_id: &str) -> bool {
        let Some(server) = lock(&self.store).find(server_id).cloned() else { return false };
        let sequence = lock(&self.connections).status_for(server_id).connection_sequence;
        let known = lock(&self.connections)
            .compatibility_for(server_id)
            .is_some_and(|known| known.capabilities.iter().any(|name| name == crate::client::REMOTE_DESKTOP_CAPABILITY));
        let before = lock(&self.connections).compatibility_for(server_id).cloned();
        if !known {
            let _ = self.ensure_compatibility(&server, true).await;
        }
        let patch = self.probe_remote_desktop(&server).await.unwrap_or_else(|_| {
            let mut patch = Map::new();
            patch.insert("remoteDesktopAvailable".into(), json!(false));
            patch
        });
        let ready = patch.get("remoteDesktopAvailable") == Some(&json!(true));
        {
            let connections = lock(&self.connections);
            if connections.status_for(server_id).connection_sequence != sequence {
                return ready;
            }
        }
        let same = lock(&self.store).find(server_id).is_some_and(|now| patch.iter().all(|(key, value)| now.0.get(key) == Some(value)))
            && lock(&self.connections).compatibility_for(server_id).cloned() == before;
        if !same && self.update(server_id, &patch).await.is_ok() {
            self.emit_changed();
        }
        ready
    }

    /// While this connection is up and its remote desktop is not ready, the host is asked again, slower each time: a
    /// host can get ready minutes after it connected (its monitor, its permissions, the start of its capture).
    fn watch_remote_desktop(self: &Arc<Self>, server_id: &str) {
        let sequence = lock(&self.connections).status_for(server_id).connection_sequence;
        let (weak, id) = (Arc::downgrade(self), server_id.to_string());
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
        // Not `background`: a stop of the manager must not wait for these long waits.
        runtime.spawn(async move {
            for wait in REMOTE_DESKTOP_CHECKS.into_iter().chain(std::iter::repeat(REMOTE_DESKTOP_CHECK_LAST)) {
                tokio::time::sleep(wait).await;
                let Some(this) = weak.upgrade().filter(|this| this.owned().is_ok()) else { return };
                let status = lock(&this.connections).status_for(&id);
                let ready = lock(&this.store).find(&id).is_none_or(StoredServer::remote_desktop_available);
                if ready || status.connection_sequence != sequence || status.state != "online" || this.check_remote_desktop(&id).await {
                    return;
                }
            }
        });
    }

    /// `#readCapabilities(server, capabilityRead)`.
    async fn read_capabilities(self: &Arc<Self>, server: &StoredServer, capability_read: u64) {
        if let Err(failure) = self.ensure_compatibility(server, true).await {
            self.report_error(server.id(), &failure, None);
        }
        lock(&self.connections).end_capability_read(server.id(), capability_read);
        self.emit_changed();
    }

    fn on_transport_disconnected(self: &Arc<Self>, server_id: &str) {
        let known = lock(&self.breaks).get(server_id).copied();
        let was_online = known.is_some() || lock(&self.connections).status_for(server_id).state == "online";
        if was_online {
            self.mark_seen_online(server_id);
        }
        let suspended = self.is_reconnect_suspended(server_id);
        let restarting = lock(&self.connections).host_restart_for(server_id).is_some();
        let short = known.is_none_or(|link_break| link_break.since.elapsed() + BREAK_SHOWN_AFTER < BREAK_OFFLINE_AFTER);
        if was_online && short && !suspended && !restarting {
            self.start_break(server_id);
            if let Some(link_break) = lock(&self.breaks).get_mut(server_id) {
                link_break.dropped = true;
            }
            if known.is_some_and(|link_break| link_break.since.elapsed() >= BREAK_SHOWN_AFTER) {
                self.show_people_left(server_id);
                self.emit_changed();
            }
        } else {
            lock(&self.breaks).remove(server_id);
            if !suspended {
                lock(&self.connections).set_state(server_id, "offline");
            }
            self.show_people_left(server_id);
            self.emit_changed();
        }
        let first_drop = self.transport_disconnected(server_id);
        self.schedule_reconnect(server_id);
        if was_online && first_drop && known.is_none_or(|link_break| !link_break.dropped) {
            RemoteServerManager(Arc::clone(self)).request_directory_refresh();
        }
    }

    /// `#handleWebRtcEvent(serverId, event)`.
    fn handle_webrtc_event(self: &Arc<Self>, server_id: &str, event: Value) {
        let kind = event.get("type").and_then(Value::as_str).unwrap_or_default().to_string();
        match kind.as_str() {
            "team-identity" => self.apply_server_identity(
                server_id,
                event.get("serverName").cloned().unwrap_or(Value::Null),
                event.get("logoVersion").cloned().unwrap_or(Value::Null),
            ),
            "team-presence" => self.accept_presence(server_id, event.get("snapshot").cloned().unwrap_or(Value::Null)),
            "team-direct-message" => self.hub.publish("directMessage", &json!([server_id, event])),
            "team-direct-typing" => self.hub.publish("directTyping", &json!([server_id, event])),
            "host-restart" => self.apply_host_restart(server_id, &event),
            "host-appearance" => {
                self.apply_host_appearance(server_id, event.get("appearance").cloned().unwrap_or(Value::Null));
            }
            "machine-alert" => self.hub.publish("machineAlert", &json!([server_id, event])),
            "live-voice" => self.hub.publish("liveVoice", &json!([server_id, event])),
            "projects-changed" | "project-chats-changed" | "project-activity-changed" | "project-sharing-changed" => {
                self.forget_attachments_of_changed_share(server_id, &event);
                self.hub.publish("projectEvent", &json!([server_id, event]));
            }
            "client-browser-command" => {}
            _ => {
                let this = Arc::clone(self);
                let id = server_id.to_string();
                let forward = async move { this.forward_agent_event(&id, event, false).await };
                self.begin_in_order(forward, |rest| {
                    self.background(rest);
                });
            }
        }
    }

    /// `initialize()` of a manager with a transport: the pinned keys, then the account's directory in the
    /// background (the connects of servers without a key wait for it).
    pub(crate) fn start_webrtc_directory(self: &Arc<Self>) {
        if !self.webrtc.available() {
            return;
        }
        let pinned: Vec<(String, String)> = lock(&self.store)
            .servers
            .iter()
            .filter(|server| server.is_webrtc())
            .filter_map(|server| server.public_key().map(|key| (server.id().to_string(), key.to_string())))
            .collect();
        for (host_id, key) in pinned {
            self.webrtc.pin_host_key(&host_id, &key);
        }
        self.webrtc.begin_host_key_sync();
        let this = Arc::clone(self);
        let started = self.background(async move {
            let started_at = std::time::Instant::now();
            let read = if this.config.services.account().has_session().await {
                this.sync_webrtc_hosts().await
            } else {
                Err(Failure::text("error.auth.signInFirst"))
            };
            let outcome = if read.is_ok() { "ok" } else { "error" };
            this.trace.directory(started_at.elapsed().as_secs_f64() * 1000.0, outcome);
            if let Err(failure) = read
                && this.config.services.account().has_session().await
            {
                tracing::warn!(error = %failure, "the account's servers could not be read");
            }
            this.initialize_connection_states();
            if this.stream_enabled() {
                this.start_stream();
            }
            this.emit_changed();
            this.webrtc.end_host_key_sync();
        });
        if !started {
            self.webrtc.end_host_key_sync();
        }
    }

    /// `#getLocalHostId()`: the host id of this computer's own server.
    async fn local_host_id(&self) -> Option<String> {
        let folder = self.config.user_data.clone()?;
        tokio::task::spawn_blocking(move || crate::ports::team_identity(&folder).map(|identity| identity.server_id))
            .await
            .ok()
            .flatten()
    }

    fn drop_unlisted(&self, hosts: &mut Vec<Value>) {
        let unlisted = lock(&self.unlisted_servers).clone();
        hosts.retain(|host| {
            let text = |key: &str| host.get(key).and_then(Value::as_str).unwrap_or_default();
            let own_chat = text("role") == "owner"
                && host.get("hidden").and_then(Value::as_bool) == Some(true)
                && text("name").starts_with(CHAT_SERVER_NAME_PREFIX);
            !own_chat && !unlisted.contains(text("hostId"))
        });
    }

    /// `#syncWebRtcHosts()`: the account's host list becomes the `webrtc-v2` servers of the list.
    pub(crate) async fn sync_webrtc_hosts(self: &Arc<Self>) -> Outcome<()> {
        let read = self.read_webrtc_hosts().await;
        self.directory_was_read(read.is_ok());
        read
    }

    async fn read_webrtc_hosts(self: &Arc<Self>) -> Outcome<()> {
        let account = self.config.services.account();
        if !self.webrtc.available() {
            account.list_remote_hosts().await?;
            return Ok(());
        }
        let _permit = self.directory_permit.lock().await;
        let mut hosts = account.list_remote_hosts().await?;
        self.drop_unlisted(&mut hosts);
        let email = account_email(&self.config.services).await?;
        let local_host_id = self.local_host_id().await;
        lock(&self.webrtc_hosts).local_member_limit = local_host_id.as_deref().and_then(|local| {
            hosts
                .iter()
                .find(|host| host.get("hostId").and_then(Value::as_str) == Some(local))
                .and_then(|host| host.get("memberLimit"))
                .cloned()
        });
        let snapshot = lock(&self.store).clone();
        let preserved = snapshot.preserved_identities();
        let this_computer: HashSet<String> = lock(&self.this_computer_servers).clone();
        let followed = directory::followed_host_key_handovers(&hosts, &snapshot.servers, &preserved);
        let transport = self.webrtc.clone();
        let reconciled = directory::reconcile_webrtc_hosts(&Reconcile {
            hosts: &hosts,
            servers: &snapshot.servers,
            preserved_identities: &preserved,
            local_host_id: local_host_id.as_deref(),
            is_hidden_host: &|host_id| snapshot.is_hidden_host(host_id),
            username: &email,
            keep_other_transports: true,
            is_this_computer: &|server_id| this_computer.contains(server_id),
            is_connected: &|host_id| transport.is_connected(host_id),
            followed_handovers: &followed,
        });
        for (host_id, key) in &reconciled.pinned_keys {
            self.webrtc.pin_host_key(host_id, key);
        }
        let keys: HashMap<String, Option<String>> = reconciled
            .servers
            .iter()
            .map(|server| (server.id().to_string(), server.public_key().map(str::to_string)))
            .collect();
        let local = local_host_id.clone();
        let changes = directory::host_key_change_times(&hosts, &|host| {
            let host_id = host.get("hostId").and_then(Value::as_str).unwrap_or_default();
            if Some(host_id) == local.as_deref() {
                host.get("devicePublicKey").and_then(Value::as_str).map(str::to_string)
            } else {
                keys.get(host_id).cloned().flatten()
            }
        });
        let map_id = |host_id: &str| if Some(host_id) == local_host_id.as_deref() { LOCAL_SERVER_ID.to_string() } else { host_id.to_string() };
        {
            let mut known = lock(&self.webrtc_hosts);
            known.key_changed_at = changes.into_iter().map(|(host_id, at)| (map_id(&host_id), at)).collect();
            known.account_hidden = hosts
                .iter()
                .filter_map(|host| {
                    let host_id = host.get("hostId").and_then(Value::as_str)?;
                    Some((map_id(host_id), host.get("hidden").and_then(Value::as_bool) == Some(true)))
                })
                .collect();
        }
        {
            let mut state = lock(&self.store);
            state.servers = reconciled.servers;
            let active = state.active_server_id.clone();
            if active != LOCAL_SERVER_ID && !state.has(&active) {
                state.set_active(LOCAL_SERVER_ID);
            }
        }
        for server_id in &reconciled.removed_host_ids {
            let _ = self.webrtc.disconnect(server_id).await;
            self.clear_server_connection_state(server_id);
            self.forget_pictures(server_id);
        }
        for server_id in &reconciled.stale_transport_host_ids {
            self.clear_server_connection_state(server_id);
        }
        self.bump_revision();
        self.persist().await?;
        self.initialize_connection_states();
        Ok(())
    }

    /// Whether an invitation belongs to the account service (a `webrtc-v2` host), as Electron decides with a transport.
    pub(crate) async fn is_account_invite(&self, api_url: &str) -> bool {
        if !self.webrtc.available() || is_local_development_api(api_url) {
            return false;
        }
        let account = self.config.services.account().resolve_api_url("/").await.ok();
        let service = account.as_deref().and_then(origin).or_else(|| self.config.invites.self_hosted_api_origin.clone());
        service.is_some() && service == origin(api_url)
    }

    /// The account part of `previewInvite`.
    pub(crate) async fn preview_account_invite(&self, invite: &crate::invite::InvitePayload) -> Outcome<Value> {
        let preview = self.config.services.account().preview_remote_invite(&invite.token).await?;
        let field = |key: &str| preview.get(key).cloned().unwrap_or(Value::Null);
        if preview.get("hostId").and_then(Value::as_str) != Some(invite.server_id.as_str()) {
            return Err(Failure::text("error.remote.inviteHostMismatch"));
        }
        let public_key = preview.get("devicePublicKey").and_then(Value::as_str).filter(|key| !key.is_empty());
        if public_key.is_none_or(|key| crate::client::fingerprint(key) != invite.fingerprint) {
            return Err(Failure::text("error.remote.inviteIdentityMismatch"));
        }
        let hostname = url::Url::parse(&invite.api_url).ok().and_then(|url| url.host_str().map(str::to_string));
        let expires_at = preview.get("expiresAt").and_then(Value::as_f64).and_then(crate::js::iso_string);
        Ok(json!({
            "serverId": field("hostId"),
            "serverName": field("hostName"),
            "apiHostname": hostname.unwrap_or_default(),
            "role": field("role"),
            "expiresAt": expires_at,
            "emailBound": field("emailBound"),
            "permanent": field("permanent"),
        }))
    }

    /// The account part of `join`: accept the invitation, read the directory, connect.
    pub(crate) async fn join_account_invite(self: &Arc<Self>, invite: &crate::invite::InvitePayload) -> Outcome<Value> {
        let account = self.config.services.account();
        let preview = account.preview_remote_invite(&invite.token).await?;
        if lock(&self.unlisted_servers).contains(&invite.server_id) {
            return Err(Failure::text("error.chat.guestSelf"));
        }
        if preview.get("hostId").and_then(Value::as_str) != Some(invite.server_id.as_str()) {
            return Err(Failure::text("error.remote.inviteHostMismatch"));
        }
        let public_key = preview.get("devicePublicKey").and_then(Value::as_str).filter(|key| !key.is_empty());
        let host_fingerprint = public_key.map(crate::client::fingerprint).unwrap_or_default();
        let trusted = match public_key {
            None => false,
            Some(key) => {
                host_fingerprint == invite.fingerprint
                    || follows_handovers(&invite.server_id, &invite.fingerprint, key, preview.get("keyHandovers"))
            }
        };
        if !trusted {
            return Err(Failure::text("error.remote.inviteIdentityMismatch"));
        }
        let accepted_host = match account.accept_remote_invite(&invite.token).await {
            Ok(accepted) => accepted.get("hostId").and_then(Value::as_str).unwrap_or_default().to_string(),
            Err(error) if error.reference.as_deref().is_some_and(|reference| reference.ends_with("/owner_membership_protected")) => {
                invite.server_id.clone()
            }
            Err(error) => return Err(error.into()),
        };
        if let Some(server_id) = self.server_on_this_computer(&accepted_host).await {
            self.set_active_server_id(&server_id);
            self.persist().await?;
            self.emit_changed();
            return required_summary(self.list(), &server_id);
        }
        if accepted_host != invite.server_id {
            return Err(Failure::text("error.remote.inviteAcceptedOtherHost"));
        }
        self.add_accepted_host(&accepted_host, Some(&host_fingerprint)).await?;
        self.webrtc.connect(&accepted_host).await?;
        self.emit_changed();
        required_summary(self.list(), &accepted_host)
    }

    async fn server_on_this_computer(&self, host_id: &str) -> Option<String> {
        if Some(host_id) == self.local_host_id().await.as_deref() {
            Some(LOCAL_SERVER_ID.to_string())
        } else {
            lock(&self.this_computer_servers).contains(host_id).then(|| host_id.to_string())
        }
    }

    async fn add_accepted_host(self: &Arc<Self>, host_id: &str, expected: Option<&str>) -> Outcome<()> {
        let unhidden = {
            let mut state = lock(&self.store);
            let before = state.hidden_host_ids.len();
            state.hidden_host_ids.retain(|id| id != host_id);
            before != state.hidden_host_ids.len()
        };
        if unhidden {
            self.persist().await?;
        }
        self.sync_webrtc_hosts().await?;
        let synchronized = lock(&self.store).find(host_id).map(|server| server.fingerprint().to_string());
        if synchronized.is_none() || expected.is_some_and(|expected| synchronized.as_deref() != Some(expected)) {
            return Err(Failure::text("error.remote.inviteIdentityChanged"));
        }
        lock(&self.store).forget_unreadable(host_id);
        self.set_active_server_id(host_id);
        lock(&self.connections).set_state(host_id, "connecting");
        self.persist().await?;
        self.sync_scopes();
        Ok(())
    }

    async fn account_user_id(&self) -> Option<String> {
        let user = self.config.services.account().get_signed_in_user().await.ok()?;
        user.get("id").and_then(Value::as_str).map(str::to_string)
    }

    pub(crate) async fn accept_chat_invitation(self: &Arc<Self>, invite_id: &str, host_id: &str, user_id: &str) -> Outcome<String> {
        if !self.webrtc.available() {
            return Err(Failure::text("error.remote.webRtcUnavailable"));
        }
        if lock(&self.unlisted_servers).contains(host_id) || self.server_on_this_computer(host_id).await.is_some() {
            return Err(Failure::text("error.chat.guestSelf"));
        }
        let changed = || Failure::text("error.chat.inviteAccountChanged");
        if self.account_user_id().await.as_deref() != Some(user_id) {
            return Err(changed());
        }
        let account = self.config.services.account();
        let accepted = chat_invitations::accept(account.as_ref(), invite_id).await.map_err(|error| match chat_invitations::code(&error) {
            Some("owner_membership_protected" | "invite_self") => Failure::text("error.chat.guestSelf"),
            _ if chat_invitations::status(&error) == Some(404) => {
                codebot_app_services::ServiceError::with_reference(crate::texts::text("error.chat.inviteTakenBack"), chat_invitations::INVITE_INVALID).into()
            }
            _ => error.into(),
        })?;
        if accepted != host_id {
            return Err(Failure::text("error.remote.inviteAcceptedOtherHost"));
        }
        if self.account_user_id().await.as_deref() != Some(user_id) {
            return Err(changed());
        }
        match self.add_accepted_host(host_id, None).await {
            Ok(()) => self.connect_later(host_id),
            Err(failure) => {
                tracing::warn!(error = %failure, "An accepted chat is not in the list of servers yet. The app tries again.");
                self.add_later(host_id);
            }
        }
        self.emit_changed();
        Ok(accepted)
    }

    /// The invitations of the app to the whole server (`chat-invitations:server`). A server that is not reached through the
    /// account service, and an older account service, answer `supported: false`: the window then shows the link only.
    pub(crate) async fn server_invitations(&self, server_id: &str, input: &Value) -> Outcome<Value> {
        let unsupported = || json!({ "supported": false, "invitations": [] });
        let Some((host_id, fingerprint)) = self.invitation_host(server_id).await? else { return Ok(unsupported()) };
        let account = self.config.services.account();
        if !chat_invitations::supports_servers(account.as_ref()).await? {
            return Ok(unsupported());
        }
        let sent = match input.get("action").and_then(Value::as_str) {
            Some("invite") => Some(self.invite_to_server(&host_id, &fingerprint, input).await?),
            _ => None,
        };
        let Some(list) = chat_invitations::sent_server(account.as_ref(), &host_id).await? else { return Ok(unsupported()) };
        let mut answer = json!({ "supported": true, "invitations": list });
        if let (Some((invitation, url)), Some(object)) = (sent, answer.as_object_mut()) {
            object.insert("sent".into(), invitation);
            object.insert("inviteUrl".into(), json!(url));
        }
        Ok(answer)
    }

    async fn invitation_host(&self, server_id: &str) -> Outcome<Option<(String, String)>> {
        if server_id == LOCAL_SERVER_ID {
            let Some(folder) = self.config.user_data.clone().filter(|_| self.webrtc.available()) else { return Ok(None) };
            let identity = tokio::task::spawn_blocking(move || crate::ports::team_identity(&folder)).await.ok().flatten();
            return Ok(identity.map(|identity| (identity.server_id, identity.fingerprint)));
        }
        if !self.control_plane_for(server_id)? {
            return Ok(None);
        }
        let fingerprint = lock(&self.store).require(server_id)?.fingerprint().to_string();
        Ok(Some((server_id.to_string(), fingerprint)))
    }

    async fn invite_to_server(&self, server_id: &str, fingerprint: &str, input: &Value) -> Outcome<(Value, String)> {
        if fingerprint.is_empty() {
            return Err(Failure::text("error.remote.inviteNeedsConnection"));
        }
        let role = input.get("role").and_then(Value::as_str).filter(|role| ["member", "admin"].contains(role)).ok_or_else(|| Failure::text("error.remote.invalidData"))?;
        let mut body = json!({ "role": role });
        for key in ["userId", "email"] {
            if let Some(value) = input.get(key).and_then(Value::as_str) {
                body[key] = json!(value);
            }
        }
        let account = self.config.services.account();
        let made = chat_invitations::create_server(account.as_ref(), server_id, &body).await?;
        let control_plane_url = self.control_plane_url().await?;
        let payload = crate::invite::InvitePayload {
            api_url: control_plane_url.clone(),
            server_id: server_id.to_string(),
            fingerprint: fingerprint.to_string(),
            token: made.get("token").and_then(Value::as_str).unwrap_or_default().to_string(),
        };
        let options = crate::invite::InviteOptions {
            allow_local_development_api_url: self.config.invites.allow_local_development_api_url,
            self_hosted_api_origin: crate::invite::self_hosted_api_origin(Some(&control_plane_url)),
        };
        let url = crate::invite::create_invite_url(&payload, &options).map_err(Failure::plain)?;
        Ok((made.get("invitation").cloned().unwrap_or(Value::Null), url))
    }

    fn connect_later(self: &Arc<Self>, host_id: &str) {
        self.resume_reconnect(host_id);
        self.ensure_transport(host_id, false);
    }

    fn add_later(self: &Arc<Self>, host_id: &str) {
        let (this, id) = (Arc::downgrade(self), host_id.to_string());
        tokio::spawn(async move {
            for wait in ACCEPTED_HOST_RETRIES {
                tokio::time::sleep(wait).await;
                let Some(this) = this.upgrade() else { return };
                if RemoteServerManager(Arc::clone(&this)).sync_remote_hosts().await.is_ok() && lock(&this.store).has(&id) {
                    this.connect_later(&id);
                    return;
                }
            }
        });
    }

    /// The `webrtc-v2` branch of `refreshIdentity` and `login`: read the account list and the open connection. The
    /// stored address `webrtc://<host>` is not an HTTP address, so no request goes to it.
    pub(crate) async fn refresh_webrtc(self: &Arc<Self>, server: &StoredServer) -> Outcome<Value> {
        let server_id = server.id();
        self.sync_webrtc_hosts().await?;
        self.ensure_compatibility(server, true).await?;
        lock(&self.connections).clear_issue(server_id);
        self.emit_changed();
        required_summary(self.list(), server_id)
    }

    /// The `webrtc-v2` branch of `retryConnection`.
    pub(crate) async fn retry_webrtc(self: &Arc<Self>, server: &StoredServer, online: bool) -> Outcome<Value> {
        let server_id = server.id();
        self.resume_reconnect(server_id);
        if !self.webrtc.is_connected(server_id) {
            lock(&self.breaks).remove(server_id);
        }
        if !online || !self.webrtc.is_connected(server_id) {
            lock(&self.connections).set_state(server_id, "connecting");
            self.emit_changed();
        }
        self.webrtc.ask_waiting_host_again(server_id).await;
        self.webrtc.retry(server_id).await?;
        if !self.show_open_link(server) && online && self.webrtc.is_connected(server_id) {
            self.check_remote_desktop(server_id).await;
        }
        required_summary(self.list(), server_id)
    }

    pub(crate) fn show_open_link(self: &Arc<Self>, server: &StoredServer) -> bool {
        let server_id = server.id();
        if !self.webrtc.is_connected(server_id) || self.webrtc.is_repairing(server_id) || self.is_reconnect_suspended(server_id) {
            return false;
        }
        lock(&self.breaks).remove(server_id);
        let read = {
            let mut connections = lock(&self.connections);
            if connections.state_for(server_id) == Some("online") {
                return false;
            }
            let restart = connections.host_restart_for(server_id);
            let compatibility = connections.compatibility_for(server_id).cloned();
            connections.mark_connected(server_id);
            connections.set_host_restart(server_id, restart);
            if let Some(compatibility) = compatibility {
                connections.set_compatibility(server_id, compatibility);
            }
            connections.start_capability_read(server_id)
        };
        self.emit_changed();
        let this = Arc::clone(self);
        let target = server.clone();
        self.background(async move {
            this.read_capabilities(&target, read).await;
            this.check_remote_desktop(target.id()).await;
            this.watch_remote_desktop(target.id());
        });
        true
    }

    /// The `webrtc-v2` branch of `remove`: the owner removes the host from the account, a member leaves it.
    pub(crate) async fn remove_webrtc(&self, server: &StoredServer) -> Outcome<()> {
        let account = self.config.services.account();
        let hosts = account.list_remote_hosts().await?;
        let host = hosts.iter().find(|host| host.get("hostId").and_then(Value::as_str) == Some(server.id()));
        if let Some(host) = host {
            let role = host.get("role").and_then(Value::as_str).unwrap_or_default();
            if server.role() == "owner" {
                if role != "owner" {
                    return Err(Failure::text("error.remote.ownerOnlyRemove"));
                }
                account.remove_owned_remote_host(server.id()).await?;
            } else {
                if role == "owner" {
                    return Err(Failure::text("error.remote.ownerCannotLeave"));
                }
                let membership_id = host.get("membershipId").and_then(Value::as_str).unwrap_or_default();
                account.remove_remote_member(server.id(), membership_id).await?;
            }
        }
        let _ = self.webrtc.disconnect(server.id()).await;
        Ok(())
    }

    /// `setHidden(serverId, hidden)`.
    pub(crate) async fn set_hidden_webrtc(self: &Arc<Self>, server_id: &str, hidden: bool) -> Outcome<Vec<Value>> {
        if !self.webrtc.available() {
            return Err(Failure::text("error.remote.webRtcUnavailable"));
        }
        let host_id = if server_id == LOCAL_SERVER_ID { self.local_host_id().await } else { Some(server_id.to_string()) };
        let known = lock(&self.webrtc_hosts).account_hidden.contains_key(server_id);
        let Some(host_id) = host_id.filter(|_| known) else { return Err(Failure::text("error.remote.serverNotFound")) };
        self.config.services.account().set_remote_host_hidden(&host_id, hidden).await?;
        lock(&self.webrtc_hosts).account_hidden.insert(server_id.to_string(), hidden);
        self.emit_changed();
        self.hub.publish("directoryInvalidated", &json!([]));
        Ok(self.list())
    }

    /// `hidden` and `keyChangedAt` of the summaries.
    pub(crate) fn add_account_fields(&self, servers: &mut [Value]) {
        let known = lock(&self.webrtc_hosts);
        for server in servers {
            let Some(summary) = server.as_object_mut() else { continue };
            let id = summary.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
            if id == LOCAL_SERVER_ID
                && let Some(limit) = &known.local_member_limit
            {
                summary.insert("memberLimit".into(), limit.clone());
            }
            if let Some(at) = known.key_changed_at.get(&id) {
                summary.insert("keyChangedAt".into(), json!(at));
            }
            if let Some(hidden) = known.account_hidden.get(&id) {
                summary.insert("hidden".into(), json!(hidden));
            }
        }
    }

    /// The typing signal of a `webrtc-v2` server (`setTyping`, `setDirectTyping`).
    pub(crate) fn webrtc_typing(self: &Arc<Self>, server_id: &str, typing: Typing) -> bool {
        if !lock(&self.store).find(server_id).is_some_and(StoredServer::is_webrtc) {
            return false;
        }
        let transport = self.webrtc.clone();
        let id = server_id.to_string();
        self.background(async move {
            let _ = match typing {
                Typing::Agent(agent_id, typing) => transport.set_typing(&id, agent_id, typing).await,
                Typing::Direct(member_id, typing) => transport.set_direct_typing(&id, &member_id, typing).await,
            };
        });
        true
    }
}

/// `new Date(ms).toISOString()` of a record field (`null` when it is not a time).
fn iso_field(record: &Value, key: &str) -> Value {
    record.get(key).and_then(Value::as_f64).and_then(crate::js::iso_string).map_or(Value::Null, Value::String)
}

fn field(record: &Value, key: &str) -> Value {
    record.get(key).cloned().unwrap_or(Value::Null)
}

/// The team admin of `remote-team-directory.ts`: for a `webrtc-v2` server, and a server of this computer that is
/// registered at the account, the members, roles and invitations are the account service's (the control plane), not
/// the host's Team API.
impl Inner {
    /// `#controlPlaneFor(serverId)`: whether the account service holds the server's team.
    pub(crate) fn control_plane_for(&self, server_id: &str) -> Outcome<bool> {
        let server = lock(&self.store).require(server_id)?;
        Ok(self.webrtc.available()
            && (server.is_webrtc() || lock(&self.registered_this_computer_servers).contains(server.id())))
    }

    /// `controlPlaneUrl`: `resolveApiUrl("/")` of the account service.
    async fn control_plane_url(&self) -> Outcome<String> {
        Ok(self.config.services.account().resolve_api_url("/").await?)
    }

    /// `listMembers` through the account service: `TeamMemberSummary[]`.
    pub(crate) async fn control_plane_members(&self, server_id: &str) -> Outcome<Vec<Value>> {
        let members = self.config.services.account().list_remote_members(server_id).await?;
        Ok(members
            .iter()
            .map(|member| {
                json!({
                    "id": field(member, "membershipId"),
                    "username": field(member, "email"),
                    "email": field(member, "email"),
                    "name": field(member, "name"),
                    "avatarUrl": field(member, "avatarUrl"),
                    "role": field(member, "role"),
                    "createdAt": iso_field(member, "createdAt"),
                    "disabled": member.get("status").and_then(Value::as_str) != Some("active"),
                })
            })
            .collect())
    }

    /// `updateMember` through the account service: `disabled: true` removes the membership, a role change or
    /// `disabled: false` updates it (and reactivates it). The owner cannot be changed.
    pub(crate) async fn control_plane_update_member(&self, server_id: &str, input: &Value) -> Outcome<Value> {
        let member_id = input.get("memberId").and_then(Value::as_str).unwrap_or_default();
        let find = |members: Vec<Value>| members.into_iter().find(|member| member.get("id").and_then(Value::as_str) == Some(member_id));
        let current = find(self.control_plane_members(server_id).await?)
            .filter(|member| member.get("role").and_then(Value::as_str) != Some("owner"))
            .ok_or_else(|| Failure::text("error.host.memberNotFound"))?;
        let account = self.config.services.account();
        let disabled = input.get("disabled").and_then(Value::as_bool);
        if disabled == Some(true) {
            account.remove_remote_member(server_id, member_id).await?;
        } else {
            let role = input
                .get("role")
                .and_then(Value::as_str)
                .or_else(|| current.get("role").and_then(Value::as_str))
                .unwrap_or("member");
            account.update_remote_member(server_id, member_id, role, disabled == Some(false)).await?;
        }
        find(self.control_plane_members(server_id).await?).ok_or_else(|| Failure::text("error.host.memberNotFound"))
    }

    /// `listInvites` through the account service: the invitations that are not revoked, `TeamInviteSummary[]`.
    pub(crate) async fn control_plane_invites(&self, server_id: &str) -> Outcome<Value> {
        let invites = self.config.services.account().list_remote_invites(server_id).await?;
        Ok(Value::Array(
            invites
                .iter()
                .filter(|invite| invite.get("revokedAt").is_none_or(Value::is_null))
                .map(|invite| {
                    json!({
                        "id": field(invite, "inviteId"),
                        "role": field(invite, "role"),
                        "expiresAt": iso_field(invite, "expiresAt"),
                        "usedAt": iso_field(invite, "usedAt"),
                        "email": field(invite, "email"),
                        "permanent": field(invite, "permanent"),
                        "useCount": field(invite, "useCount"),
                    })
                })
                .collect(),
        ))
    }

    /// `createInvite` through the account service: the invitation link names the account service; with an email,
    /// the account service sends it (a failed send revokes the invitation).
    pub(crate) async fn control_plane_create_invite(&self, server_id: &str, input: &Value) -> Outcome<Value> {
        let server = lock(&self.store).require(server_id)?;
        if server.fingerprint().is_empty() {
            return Err(Failure::text("error.remote.inviteNeedsConnection"));
        }
        let control_plane_url = self.control_plane_url().await?;
        let self_hosted = crate::invite::self_hosted_api_origin(Some(&control_plane_url));
        let email = input.get("email").and_then(Value::as_str).filter(|email| !email.is_empty());
        let delivers_email = self_hosted.is_none();
        let role = field(input, "role");
        let account = self.config.services.account();
        let invite = account.create_remote_invite(server_id, input.clone()).await?;
        let invite_id = invite.get("inviteId").and_then(Value::as_str).unwrap_or_default().to_string();
        let payload = crate::invite::InvitePayload {
            api_url: control_plane_url,
            server_id: server_id.to_string(),
            fingerprint: server.fingerprint().to_string(),
            token: invite.get("token").and_then(Value::as_str).unwrap_or_default().to_string(),
        };
        let options = crate::invite::InviteOptions {
            allow_local_development_api_url: self.config.invites.allow_local_development_api_url,
            self_hosted_api_origin: self_hosted,
        };
        let invite_url = crate::invite::create_invite_url(&payload, &options).map_err(Failure::plain)?;
        if let Some(email) = email.filter(|_| delivers_email) {
            let message = json!({ "email": email, "serverName": server.name(), "inviteUrl": invite_url, "role": role });
            if let Err(error) = account.send_team_invite_email(message).await {
                let _ = account.revoke_remote_invite(&invite_id).await;
                return Err(error.into());
            }
        }
        Ok(json!({
            "id": invite_id,
            "role": role,
            "expiresAt": iso_field(&invite, "expiresAt"),
            "usedAt": null,
            "email": email,
            "permanent": field(&invite, "permanent"),
            "useCount": field(&invite, "useCount"),
            "inviteUrl": invite_url,
        }))
    }
}

/// A typing signal.
pub(crate) enum Typing {
    Agent(Option<String>, bool),
    Direct(String, bool),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manager::ManagerConfig;
    use async_trait::async_trait;
    use codebot_app_services::{AppServices, CentralAuth, ServiceError};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    const HOST: &str = "436be359-9459-41b2-9fb2-5db276b6d239";
    const LOGO: &[u8] = b"\x89PNG\r\n\x1a\nlogo";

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
    struct Account {
        lists: AtomicUsize,
        logos: AtomicUsize,
        down: AtomicBool,
    }

    #[async_trait]
    impl CentralAuth for Account {
        async fn list_remote_hosts(&self) -> Result<Vec<Value>, ServiceError> {
            self.lists.fetch_add(1, Ordering::SeqCst);
            if self.down.load(Ordering::SeqCst) {
                return Err(ServiceError::new("fetch failed"));
            }
            Ok(vec![json!({ "hostId": HOST, "name": "Studio", "role": "member", "membershipId": "m-1", "hidden": false })])
        }

        async fn download_remote_host_logo(&self, host_id: &str, version: &str) -> Result<(Vec<u8>, String), ServiceError> {
            assert_eq!((host_id, version), (HOST, "v2"));
            if self.logos.fetch_add(1, Ordering::SeqCst) == 0 {
                return Err(ServiceError::new("Not found."));
            }
            Ok((LOGO.to_vec(), "image/png".into()))
        }
    }

    async fn joined(account: &Arc<Account>) -> (RemoteServerManager, tempfile::TempDir) {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("servers.json");
        let server = json!({
            "id": HOST, "name": "Studio", "apiUrl": format!("webrtc://{HOST}"), "fingerprint": "", "username": "max@example.com",
            "encryptedToken": "", "remoteDesktopAvailable": false, "logoVersion": null, "role": "member", "transport": "webrtc-v2",
        });
        std::fs::write(&path, serde_json::to_vec(&json!({ "version": 1, "activeServerId": "local", "servers": [server] })).unwrap()).unwrap();
        let services = AppServices::default();
        services.install_account(account.clone());
        let manager = RemoteServerManager::new(ManagerConfig::new(path, Arc::new(Cipher), services));
        manager.initialize().await.unwrap();
        (manager, folder)
    }

    fn revoke(manager: &RemoteServerManager) {
        let event = TransportEvent::Error(HOST.into(), "session_revoked".into(), "Remote access was revoked.".into());
        manager.0.on_transport_event(event);
    }

    async fn settle(account: &Account) {
        for _ in 0..200 {
            if account.lists.load(Ordering::SeqCst) > 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    }

    /// The owner removed another member: Signal ended the session of this member too. The account still lists the
    /// host, so the client starts the connection again and does not wait for "Try again".
    #[tokio::test(flavor = "multi_thread")]
    async fn a_revoked_session_of_a_person_who_stays_a_member_connects_again() {
        let account = Arc::new(Account::default());
        let (manager, _folder) = joined(&account).await;
        revoke(&manager);
        assert!(manager.0.is_reconnect_suspended(HOST), "the revocation stops the automatic reconnect first");
        settle(&account).await;
        assert_eq!(account.lists.load(Ordering::SeqCst), 1, "the account says if the access is still there");
        assert!(!manager.0.is_reconnect_suspended(HOST), "the connection starts again");
        let issue = lock(&manager.0.connections).status_for(HOST).issue;
        assert!(issue.is_none_or(|issue| issue.code != "authentication_required"), "the access did not end");
    }

    /// The owner removed two members one after the other: the session of the new connection ended too.
    #[tokio::test(start_paused = true)]
    async fn a_session_that_is_revoked_again_before_the_connection_is_up_is_checked_again() {
        let account = Arc::new(Account::default());
        let (manager, _folder) = joined(&account).await;
        for (before, wait) in [(0, 0), (1, 5), (2, 30)] {
            revoke(&manager);
            assert!(manager.0.is_reconnect_suspended(HOST));
            tokio::time::sleep(Duration::from_secs(wait / 2)).await;
            assert_eq!(account.lists.load(Ordering::SeqCst), before);
            tokio::time::sleep(Duration::from_secs(wait - wait / 2) + Duration::from_millis(500)).await;
            assert_eq!(account.lists.load(Ordering::SeqCst), before + 1);
            assert!(!manager.0.is_reconnect_suspended(HOST));
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_connections_end_with_the_sign_in_of_the_account() {
        let account = Arc::new(Account::default());
        let (manager, _folder) = joined(&account).await;
        let inner = &manager.0;
        let support = crate::error::HostSupport { app_version: "0.80.353".into(), minimum: 1, maximum: 10, capabilities: vec![] };
        lock(&inner.connections).mark_connected(HOST);
        lock(&inner.connections).set_compatibility(HOST, crate::status::webrtc(Some("0.80.353"), &support));
        inner.accept_presence(HOST, json!({ "serverId": HOST, "members": [{ "id": "m-1", "online": true }], "updatedAt": "" }));
        let state = || manager.list().iter().find(|item| item["id"] == HOST).map(|item| item["state"].clone());
        assert_eq!(state(), Some(json!("online")));
        manager.disconnect_remote_sessions().await;
        assert_eq!(state(), Some(json!("offline")));
        assert!(!inner.has_presence(HOST), "nobody is shown online on a computer of the old account");
        let host_version = lock(&inner.connections).compatibility_for(HOST).and_then(|known| known.host_app_version.clone());
        assert_eq!(host_version, None, "the next connection asks the computer again what it can do");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_lost_connection_reads_the_list_of_computers_again() {
        let account = Arc::new(Account::default());
        let (manager, _folder) = joined(&account).await;
        lock(&manager.0.connections).mark_connected(HOST);
        for _ in 0..2 {
            manager.0.on_transport_event(TransportEvent::Disconnected(HOST.into()));
            settle(&account).await;
            assert_eq!(account.lists.load(Ordering::SeqCst), 1);
        }
    }

    fn shown(manager: &RemoteServerManager) -> &'static str {
        lock(&manager.0.connections).status_for(HOST).state
    }

    #[tokio::test(start_paused = true)]
    async fn a_new_connection_within_5_seconds_does_not_show_a_break() {
        let account = Arc::new(Account::default());
        let (manager, _folder) = joined(&account).await;
        lock(&manager.0.connections).mark_connected(HOST);
        manager.0.on_transport_event(TransportEvent::Disconnected(HOST.into()));
        manager.0.on_transport_event(TransportEvent::ConnectFailed(HOST.into(), Failure::plain("fetch failed")));
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert_eq!(shown(&manager), "online");
        manager.0.on_transport_event(TransportEvent::Connected(HOST.into()));
        assert_eq!(shown(&manager), "online");
        assert!(lock(&manager.0.breaks).is_empty(), "the break ended before it showed");
    }

    #[tokio::test(start_paused = true)]
    async fn a_lost_connection_shows_as_reconnecting_and_then_as_offline() {
        let account = Arc::new(Account::default());
        let (manager, _folder) = joined(&account).await;
        lock(&manager.0.connections).mark_connected(HOST);
        manager.0.on_transport_event(TransportEvent::Disconnected(HOST.into()));
        tokio::time::sleep(Duration::from_secs(4)).await;
        assert_eq!(shown(&manager), "online");
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(shown(&manager), "connecting");
        tokio::time::sleep(Duration::from_secs(55)).await;
        assert_eq!(shown(&manager), "offline");
    }

    #[tokio::test(start_paused = true)]
    async fn a_computer_that_left_signal_shows_as_offline_after_5_seconds() {
        let account = Arc::new(Account::default());
        let (manager, _folder) = joined(&account).await;
        lock(&manager.0.connections).mark_connected(HOST);
        manager.0.on_transport_event(TransportEvent::Disconnected(HOST.into()));
        manager.0.on_transport_event(TransportEvent::HostWaiting(HOST.into()));
        tokio::time::sleep(Duration::from_secs(4)).await;
        assert_eq!(shown(&manager), "online");
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(shown(&manager), "offline");
    }

    #[tokio::test(start_paused = true)]
    async fn the_picture_of_a_computer_comes_from_the_account_also_just_after_a_change() {
        let account = Arc::new(Account::default());
        let (manager, _folder) = joined(&account).await;
        let patch = json!({ "logoVersion": "v2" });
        manager.0.update(HOST, patch.as_object().unwrap()).await.unwrap();
        let logo = manager.download_server_logo(HOST, "v2").await.unwrap();
        assert_eq!((logo.bytes.as_slice(), logo.mime_type.as_str()), (LOGO, "image/png"));
        assert_eq!(account.logos.load(Ordering::SeqCst), 2);
    }

    /// Without the word of the account, the client does not connect again; it asks the account later.
    #[tokio::test(start_paused = true)]
    async fn a_revoked_session_waits_until_the_account_answers() {
        let account = Arc::new(Account::default());
        account.down.store(true, Ordering::SeqCst);
        let (manager, _folder) = joined(&account).await;
        revoke(&manager);
        tokio::time::sleep(Duration::from_secs(4)).await;
        assert!(manager.0.is_reconnect_suspended(HOST));
        let issue = lock(&manager.0.connections).status_for(HOST).issue.expect("the issue stays");
        assert_eq!(issue.code, "authentication_required");
        account.down.store(false, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(!manager.0.is_reconnect_suspended(HOST));
    }

    #[tokio::test(start_paused = true)]
    async fn a_computer_that_needs_an_update_is_tried_again_later() {
        let account = Arc::new(Account::default());
        let (manager, _folder) = joined(&account).await;
        let needs_update = Failure::Request {
            status: 426,
            code: Some("host_update_required".into()),
            message: "Update it.".into(),
            reference: None,
        };
        lock(&manager.0.connections).report_error(HOST, &needs_update, Some("error"));
        manager.0.suspend_server(HOST);
        tokio::time::sleep(Duration::from_secs(299)).await;
        assert!(manager.0.is_reconnect_suspended(HOST));
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(!manager.0.is_reconnect_suspended(HOST));
    }

    /// A host that advertises `remote-desktop` and is ready only after `ready` is set, as a computer whose screen
    /// capture starts late.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_computer_that_gets_ready_later_is_found_when_it_is_asked_again() {
        let ready = Arc::new(AtomicBool::new(false));
        let (compatibility, capabilities) = (ready.clone(), ready.clone());
        let routes = axum::Router::new()
            .route("/v1/compatibility", axum::routing::get(move || async move {
                let names = if compatibility.load(Ordering::SeqCst) { vec!["remote-desktop"] } else { Vec::new() };
                axum::Json(json!({ "appVersion": "0.81.8", "protocol": { "minimum": 1, "maximum": 7 }, "capabilities": names }))
            }))
            .route("/v1/remote-screen/capabilities", axum::routing::get(move || async move {
                assert!(capabilities.load(Ordering::SeqCst), "a host without the capability is not asked for its screen");
                axum::Json(json!({ "ready": true, "platform": "win32", "unattended": false, "runtime": "sunshine-moonlight",
                    "protocolVersion": 2, "displays": [], "selectedDisplayId": null, "activeSessions": 0, "maxSessions": 4 }))
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let serving = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });

        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("servers.json");
        let server = json!({
            "id": HOST, "name": "Studio", "apiUrl": url, "fingerprint": "f", "username": "max@example.com",
            "encryptedToken": "dG9rZW4=", "remoteDesktopAvailable": false, "logoVersion": null, "role": "owner",
        });
        std::fs::write(&path, serde_json::to_vec(&json!({ "version": 1, "activeServerId": "local", "servers": [server] })).unwrap()).unwrap();
        let mut config = ManagerConfig::new(path, Arc::new(Cipher), AppServices::default());
        config.app_version = Some("0.81.8".into());
        let manager = RemoteServerManager::new(config);
        manager.initialize().await.unwrap();
        lock(&manager.0.connections).mark_connected(HOST);
        let available = || manager.list().iter().find(|item| item["id"] == HOST).unwrap()["remoteDesktopAvailable"].clone();

        assert!(!manager.0.check_remote_desktop(HOST).await);
        assert_eq!(available(), json!(false));
        ready.store(true, Ordering::SeqCst);
        assert!(manager.0.check_remote_desktop(HOST).await);
        assert_eq!(available(), json!(true));
        assert_eq!(lock(&manager.0.store).find(HOST).unwrap().host_platform(), Some("win32"));
        serving.abort();
    }
}
