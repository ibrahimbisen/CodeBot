//! `/v1/events` of the Team API host (`#connectEvents` of `src/main/team-api-server.ts`): the WebSocket of a signed-in
//! client. What it carries in the Rust host:
//! - `team-presence` to every client (on connect, on close, and on each presence change), encoded for the client's
//!   capabilities as `#encodeProviderEvent` does;
//! - `team-direct-message` and `team-direct-typing` to the two members of a direct thread (`direct-messages`);
//! - `host-appearance` and `chat-colors-changed` (members only) when the client declares those capabilities;
//! - the client's events: `agent-event-scope` (capabilities, conversations), `team-direct-typing` and `team-typing`
//!   (each with the 5 s timeout), `runtime-snapshot-request`. There is no agent access store in this host, so every
//!   agent is open to typing (`agentLevel` is `"manage"` without `options.agentAccess`).
//!
//! Not served yet (no agent service in the host): the runtime snapshot, agent events, agent colors, host restart,
//! browser and machine alert events. A refused or invalid client event closes the socket with 1003, as in TS.
use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use codebot_team::capabilities::{TEAM_PROTOCOL_V1_WEBSOCKET, registry};
use codebot_team::client_events::{self, ClientEvent};
use codebot_team::event_adapter::{EventOptions, Version, encode_current_event, encode_v1_current_event};
use codebot_team::js::utf16_len;
use codebot_team::server::{EventSocket, SocketMessage, SocketSender};
use serde_json::{Value, json};

use super::{IDENTIFIER_LIMIT, Inner};
use crate::ports::ControlHolder;

/// `EVENT_PAYLOAD_LIMIT`.
const EVENT_PAYLOAD_LIMIT: usize = 256 * 1_024;
/// `TYPING_TIMEOUT_MS`.
const TYPING_TIMEOUT: Duration = Duration::from_millis(5_000);
/// `TEST_LEGACY_SNAPSHOT_PROTOCOL`.
const LEGACY_SNAPSHOT_PROTOCOL: &str = "codebot-events-snapshot";
const DIRECT_MESSAGES: &str = "direct-messages";
const RUNTIME_SNAPSHOTS: &str = "agent-runtime-snapshots";
const HOST_APPEARANCE_CAPABILITY: &str = "host-appearance-v1";
const CHAT_COLORS_CAPABILITY: &str = "chat-colors-v1";
/// `CHAT_COLOR_MEMBERS_LIMIT`.
const CHAT_COLOR_MEMBERS_LIMIT: usize = 100;
const INVALID_PAYLOAD: &str = "Invalid team event payload";
/// The heartbeat of `#start`: revoked tokens are closed, the others pinged.
pub(super) const HEARTBEAT: Duration = Duration::from_secs(15);
const ACCESS_REVOKED: &str = "Team access was revoked";

/// `EventClientState` (the parts the Rust host uses).
struct Client {
    id: u64,
    token: String,
    member_id: String,
    session_id: Option<String>,
    capabilities: HashSet<String>,
    include_conversations: bool,
    typing_agent_id: Option<String>,
    /// Bumped on each typing change: an older timer does nothing.
    typing_turn: u64,
    direct_typing_recipient: Option<String>,
    /// Bumped on each direct typing change: an older timer does nothing.
    direct_typing_turn: u64,
    chat_colors_sent: Option<String>,
    sender: SocketSender,
}

/// `#eventClients`.
#[derive(Default)]
pub(super) struct EventClients {
    clients: Mutex<Vec<Client>>,
    next_id: AtomicU64,
}

impl EventClients {
    fn lock(&self) -> MutexGuard<'_, Vec<Client>> {
        self.clients.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The members with an open event socket (`online` in the presence).
    pub(super) fn online_members(&self) -> HashSet<String> {
        self.lock().iter().map(|client| client.member_id.clone()).collect()
    }

    /// The typing agent of a member's clients (`memberConnections.find(c => c.typingAgentId)`).
    pub(super) fn typing_agent(&self, member_id: &str) -> Option<String> {
        self.lock().iter().filter(|client| client.member_id == member_id).find_map(|client| client.typing_agent_id.clone())
    }

    pub(super) fn is_empty(&self) -> bool {
        self.lock().is_empty()
    }

    /// `#hasDirectTyping(sender, recipient)`.
    fn has_direct_typing(&self, sender: &str, recipient: &str) -> bool {
        self.lock()
            .iter()
            .any(|client| client.member_id == sender && client.direct_typing_recipient.as_deref() == Some(recipient))
    }

    /// Sends the encoded event to each client (`encode` gives `None` to skip one).
    pub(super) fn send_each(&self, encode: impl Fn(&HashSet<String>, &str) -> Option<String>) {
        for client in self.lock().iter() {
            if client.sender.is_open()
                && let Some(payload) = encode(&client.capabilities, &client.member_id)
            {
                client.sender.send_text(payload);
            }
        }
    }

    /// `#sendClientBrowserCommand`: the payload to the sockets of one session of a member whose client has
    /// `capability`; says whether a socket got it.
    pub(super) fn send_to_session(&self, member_id: &str, session_id: &str, capability: &str, payload: &str) -> bool {
        let mut sent = false;
        for client in self.lock().iter() {
            if client.member_id == member_id
                && client.session_id.as_deref() == Some(session_id)
                && client.capabilities.contains(capability)
                && client.sender.is_open()
            {
                client.sender.send_text(payload.to_string());
                sent = true;
            }
        }
        sent
    }

    /// Closes every socket (`#stop`).
    pub(super) fn close_all(&self) {
        for client in self.lock().drain(..) {
            client.sender.close(1001, "Server stopped");
        }
    }
}

/// `sidebarFoldersEvent(...)`: the sidebar layout with the parents of its folders. The adapters of
/// `sidebar-layout-changed` drop the parents.
fn sidebar_folders_payload(event: &Value, capabilities: &HashSet<String>) -> Option<String> {
    let folders = event.get("type").and_then(Value::as_str) == Some("sidebar-layout-changed")
        && capabilities.contains(crate::api_routes::member_prefs::FOLDERS_CAPABILITY);
    if !folders {
        return None;
    }
    let event = json!({ "type": "sidebar-folders-changed", "layout": event.get("layout") });
    codebot_team::events::optional_team_event(&event, false).ok().flatten().map(|event| codebot_team::js::stringify(&event))
}

/// `eventProtocol(capabilities)`.
fn event_protocol(capabilities: &HashSet<String>) -> Option<Version> {
    let has = |name: &str| capabilities.contains(name);
    if has("open-providers-v1") {
        Some(Version::V8)
    } else if has("local-providers-v3") {
        Some(Version::V7)
    } else if has("local-providers-v2") {
        Some(Version::V6)
    } else if has("local-providers") {
        Some(Version::V5)
    } else if has("opencode") {
        Some(Version::V4)
    } else {
        None
    }
}

/// `#encodeProviderEvent(event, capabilities)` for the team events of this host (no agent view to apply).
pub(super) fn encode_for(event: &Value, capabilities: &HashSet<String>) -> Option<String> {
    let has = |name: &str| capabilities.contains(name);
    match event_protocol(capabilities) {
        None => encode_v1_current_event(event, false).ok().flatten(),
        Some(version) => {
            let options = EventOptions {
                preserve_semantic_tags: false,
                preserve_browser_secrets: has("browser-secret-handoff"),
                browser_sign_in: has("browser-sign-in"),
                browser_vault_skip: has("browser-vault-skip-v1"),
                ui_blocks: has("ui-blocks-v1"),
                subagents: has("subagents-v1"),
                prompt_multi_select: has("prompt-multi-select-v1"),
                video_generation: has("video-generation-v1"),
                context_usage: has("context-usage-v1"),
                background_work: has("agent-background-work-v1"),
                subagent_turns: has("agent-subagent-turns-v1"),
                usage_tertiary: has("usage-tertiary-v1"),
                usage_groups: has("usage-groups-v1"),
                usage_read_failed: has("usage-read-failed-v1"),
                agent_pending_runtime: has("agent-pending-runtime-v1"),
                memory_changes: has("memory-changes-v1"),
                queue_hold: has("queue-hold-v1"),
                queue_hold_sign_in: has("queue-hold-sign-in-v1"),
                error_link: has("agent-error-link-v1"),
            };
            encode_current_event(version, version.profile(), event, &options).ok().flatten()
        }
    }
}

impl Inner {
    /// `webSockets.handleUpgrade(...) => #connectEvents(client, token, memberId, ...)`.
    pub(super) fn connect_events(
        self: &Arc<Self>,
        socket: EventSocket,
        token: String,
        member_id: String,
        protocol: Option<String>,
    ) {
        let inner = Arc::clone(self);
        tokio::spawn(async move { inner.run_events(socket, token, member_id, protocol).await });
    }

    async fn run_events(self: Arc<Self>, socket: EventSocket, token: String, member_id: String, protocol: Option<String>) {
        let session_id = self.store.lock().authenticate_session(&token).map(|session| session.session_id);
        let EventSocket { mut incoming, sender } = socket;
        let supports_snapshots =
            matches!(protocol.as_deref(), Some(TEAM_PROTOCOL_V1_WEBSOCKET) | Some(LEGACY_SNAPSHOT_PROTOCOL));
        let accepts_declaration = protocol.as_deref() == Some(TEAM_PROTOCOL_V1_WEBSOCKET);
        let capabilities: HashSet<String> = if accepts_declaration {
            HashSet::new()
        } else {
            registry()
                .version_constant(1)
                .unwrap_or_default()
                .iter()
                .filter(|capability| {
                    !matches!(
                        capability.as_str(),
                        "routine-event-markers" | "routine-run-event-markers" | "hosted-site-event-markers"
                    ) && (supports_snapshots || capability.as_str() != RUNTIME_SNAPSHOTS)
                })
                .cloned()
                .collect()
        };
        let id = self.events.next_id.fetch_add(1, Ordering::Relaxed);
        self.events.lock().push(Client {
            id,
            token: token.clone(),
            member_id: member_id.clone(),
            session_id: session_id.clone(),
            capabilities,
            include_conversations: !supports_snapshots,
            typing_agent_id: None,
            typing_turn: 0,
            direct_typing_recipient: None,
            direct_typing_turn: 0,
            chat_colors_sent: None,
            sender: sender.clone(),
        });
        // `#sendRuntimeSnapshot`: a client that has `agent-runtime-snapshots` from the start gets one now.
        if let (Some(session_id), Some(push)) = (session_id.as_deref(), self.routes.push()) {
            push.reconnected(session_id);
        }
        if let (Some(session_id), Some(live)) = (session_id.as_deref(), self.routes.live_activity()) {
            live.reconnected(session_id);
        }
        self.send_runtime_snapshot(id);
        self.publish_presence();
        while let Some(message) = incoming.recv().await {
            let handled = match message {
                SocketMessage::Binary => {
                    sender.close(1003, "Text events are required");
                    continue;
                }
                SocketMessage::Text(text) => self.client_event(id, &member_id, &text, supports_snapshots, accepts_declaration),
            };
            if handled.is_err() {
                sender.close(1003, INVALID_PAYLOAD);
            }
        }
        // `client.once("close")`.
        let (removed, session_elsewhere) = {
            let mut clients = self.events.lock();
            let removed = clients.iter().position(|client| client.id == id).map(|index| clients.remove(index));
            let elsewhere = clients.iter().any(|client| client.session_id.is_some() && client.session_id == session_id);
            (removed, elsewhere)
        };
        if let Some(session_id) = session_id
            && !session_elsewhere
        {
            if let Some(live) = self.routes.live_activity() {
                live.disconnected(&session_id);
            }
            if let Some(push) = self.routes.push() {
                push.disconnected(&session_id);
            }
            self.routes.client_browser().session_ended(&session_id);
            self.browser.release_user_control_held_by(ControlHolder::Session(session_id));
        }
        if let Some(recipient) = removed.and_then(|client| client.direct_typing_recipient)
            && !self.events.has_direct_typing(&member_id, &recipient)
        {
            self.publish_direct_typing(&member_id, &recipient, false);
        }
        self.publish_presence();
    }

    /// `#sendRuntimeSnapshot(client, connection)`: the runtime snapshot of the agents, to a client that has
    /// `agent-runtime-snapshots` (read in the background; nothing without the agent service).
    fn send_runtime_snapshot(self: &Arc<Self>, id: u64) {
        let wants = self
            .events
            .lock()
            .iter()
            .any(|client| client.id == id && client.capabilities.contains(RUNTIME_SNAPSHOTS));
        if !wants {
            return;
        }
        let inner = Arc::clone(self);
        tokio::spawn(async move {
            let Some(snapshot) = inner.routes.runtime_snapshot().await else { return };
            let event = json!({ "type": "runtime-snapshot", "snapshot": snapshot });
            let member = inner.events.lock().iter().find(|client| client.id == id).map(|client| client.member_id.clone());
            let Some(visible) = member.and_then(|member| inner.member_view(&event, &member)) else { return };
            for client in inner.events.lock().iter() {
                if client.id == id
                    && client.sender.is_open()
                    && let Some(payload) = encode_for(&visible, &client.capabilities)
                {
                    client.sender.send_text(payload);
                }
            }
        });
    }

    /// `#broadcastAgentEvent(event, memberId)`: an event of the agent service to the clients that take it.
    pub(super) fn broadcast_agent_event(&self, event: &Value, member_id: Option<&str>) {
        let kind = event.get("type").and_then(Value::as_str).unwrap_or_default();
        if kind == "crm-changed" {
            return;
        }
        // The archive and the places of one member go only to that member's devices, as a route event (not through the
        // adapters, which do not know them).
        let member_capability = match kind {
            "sidebar-archive-changed" => Some(crate::api_routes::member_prefs::ARCHIVE_CAPABILITY),
            "sidebar-placements-changed" => Some(crate::api_routes::member_prefs::PLACEMENTS_CAPABILITY),
            _ => None,
        };
        if let Some(capability) = member_capability {
            if let Some(member_id) = member_id {
                self.send_route_event(&crate::api_routes::app_calls::EventTarget::Member { member_id, capability }, event);
            }
            return;
        }
        let conversation =
            matches!(kind, "conversation" | "agent-task-conversation" | "agent-task-conversation-delta");
        let views: std::collections::HashMap<String, Option<Value>> = self
            .events
            .online_members()
            .into_iter()
            .map(|member| {
                let view = self.member_view(event, &member);
                (member, view)
            })
            .collect();
        for client in self.events.lock().iter() {
            if !client.sender.is_open() || member_id.is_some_and(|member| member != client.member_id) {
                continue;
            }
            let snapshots = client.capabilities.contains(RUNTIME_SNAPSHOTS);
            if conversation && !client.include_conversations {
                continue;
            }
            if kind == "queue-changed" && snapshots && !client.include_conversations {
                continue;
            }
            if kind == "runtime-snapshot" && !snapshots {
                continue;
            }
            let Some(Some(visible)) = views.get(&client.member_id) else { continue };
            let payload = sidebar_folders_payload(visible, &client.capabilities)
                .or_else(|| encode_for(visible, &client.capabilities));
            if let Some(payload) = payload {
                client.sender.send_text(payload);
            }
        }
    }

    /// `#peerView(event, capabilities, blocked)`: the event without the agents that the member cannot see; `None` when
    /// nothing of it stays.
    fn member_view(&self, event: &Value, member_id: &str) -> Option<Value> {
        let member = self.store.lock().member(member_id)?;
        let Some(blocked) = self.routes.blocked_for(&member) else { return Some(event.clone()) };
        let visible = crate::api_routes::hidden_view::hidden_agent_view(event, &blocked, 9);
        (!visible.is_null()).then_some(visible)
    }

    /// The `message` listener: one client event. `Err` closes the socket (the `catch` of TS).
    fn client_event(
        self: &Arc<Self>,
        id: u64,
        member_id: &str,
        text: &str,
        supports_snapshots: bool,
        accepts_declaration: bool,
    ) -> Result<(), ()> {
        if utf16_len(text) > EVENT_PAYLOAD_LIMIT {
            return Err(());
        }
        let value: Value = serde_json::from_str(text).map_err(|_| ())?;
        let event = client_events::decode_current(&value).map_err(|_| ())?;
        let capabilities = |inner: &Self| {
            inner.events.lock().iter().find(|client| client.id == id).map(|client| client.capabilities.clone())
        };
        match event {
            ClientEvent::RuntimeSnapshotRequest
                if capabilities(self).is_some_and(|set| set.contains(RUNTIME_SNAPSHOTS)) =>
            {
                self.send_runtime_snapshot(id);
                Ok(())
            }
            ClientEvent::AgentEventScope { include_conversations, capabilities: declared } if supports_snapshots => {
                if accepts_declaration {
                    let declared = declared.ok_or(())?;
                    let current: HashSet<String> =
                        declared.into_iter().filter(|name| registry().is_current(name)).collect();
                    let (appearance_was_sent, colors_were_sent, snapshots_were_on) = {
                        let mut clients = self.events.lock();
                        let client = clients.iter_mut().find(|client| client.id == id).ok_or(())?;
                        let before = (
                            client.capabilities.contains(HOST_APPEARANCE_CAPABILITY),
                            client.capabilities.contains(CHAT_COLORS_CAPABILITY),
                            client.capabilities.contains(RUNTIME_SNAPSHOTS),
                        );
                        client.capabilities = current;
                        before
                    };
                    if !snapshots_were_on {
                        self.send_runtime_snapshot(id);
                    }
                    if !colors_were_sent {
                        self.send_chat_colors(id, true);
                    }
                    if !appearance_was_sent {
                        self.send_host_appearance(id);
                    }
                    self.replay_host_restart(id);
                }
                let mut clients = self.events.lock();
                if let Some(client) = clients.iter_mut().find(|client| client.id == id) {
                    client.include_conversations = include_conversations;
                }
                Ok(())
            }
            ClientEvent::TeamDirectTyping { recipient_member_id, typing } => {
                if !capabilities(self).is_some_and(|set| set.contains(DIRECT_MESSAGES)) {
                    return Err(());
                }
                if utf16_len(&recipient_member_id) > IDENTIFIER_LIMIT {
                    return Err(());
                }
                self.require_direct_recipient(member_id, &recipient_member_id).map_err(|_| ())?;
                self.set_client_direct_typing(id, member_id, typing.then_some(recipient_member_id));
                Ok(())
            }
            ClientEvent::TeamTyping { target, typing } => {
                if typing && target.as_deref().is_none_or(|agent| agent.is_empty() || utf16_len(agent) > IDENTIFIER_LIMIT) {
                    return Err(());
                }
                // `agentLevel(member, agentId) !== "none"`: always open without `options.agentAccess`.
                self.set_client_typing(id, if typing { target } else { None });
                Ok(())
            }
            _ => Err(()),
        }
    }

    /// `#setClientTyping(connection, agentId)`.
    fn set_client_typing(self: &Arc<Self>, id: u64, agent_id: Option<String>) {
        let (changed, turn) = {
            let mut clients = self.events.lock();
            let Some(client) = clients.iter_mut().find(|client| client.id == id) else { return };
            if let Some(session_id) = &client.session_id {
                self.routes.session_use().record(session_id, &client.member_id);
            }
            let changed = client.typing_agent_id != agent_id;
            client.typing_agent_id = agent_id.clone();
            client.typing_turn += 1;
            (changed, client.typing_turn)
        };
        if agent_id.is_some() {
            let inner = Arc::clone(self);
            tokio::spawn(async move {
                tokio::time::sleep(TYPING_TIMEOUT).await;
                let expired = {
                    let mut clients = inner.events.lock();
                    match clients.iter_mut().find(|client| client.id == id) {
                        Some(client) if client.typing_turn == turn => client.typing_agent_id.take().is_some(),
                        _ => false,
                    }
                };
                if expired {
                    inner.publish_presence();
                }
            });
        }
        if changed {
            self.publish_presence();
        }
    }

    /// `#setClientDirectTyping(connection, recipientMemberId)`.
    fn set_client_direct_typing(self: &Arc<Self>, id: u64, member_id: &str, recipient: Option<String>) {
        let already_active = recipient.as_deref().is_some_and(|wanted| self.events.has_direct_typing(member_id, wanted));
        let (previous, turn) = {
            let mut clients = self.events.lock();
            let Some(client) = clients.iter_mut().find(|client| client.id == id) else { return };
            if let Some(session_id) = &client.session_id {
                self.routes.session_use().record(session_id, &client.member_id);
            }
            let previous = std::mem::replace(&mut client.direct_typing_recipient, recipient.clone());
            client.direct_typing_turn += 1;
            (previous, client.direct_typing_turn)
        };
        let changed = previous != recipient;
        if changed
            && let Some(previous) = &previous
            && !self.events.has_direct_typing(member_id, previous)
        {
            self.publish_direct_typing(member_id, previous, false);
        }
        if recipient.is_some() {
            let inner = Arc::clone(self);
            let member_id = member_id.to_string();
            tokio::spawn(async move {
                tokio::time::sleep(TYPING_TIMEOUT).await;
                let expired = {
                    let mut clients = inner.events.lock();
                    match clients.iter_mut().find(|client| client.id == id) {
                        Some(client) if client.direct_typing_turn == turn => client.direct_typing_recipient.take(),
                        _ => None,
                    }
                };
                if let Some(expired) = expired
                    && !inner.events.has_direct_typing(&member_id, &expired)
                {
                    inner.publish_direct_typing(&member_id, &expired, false);
                }
            });
        }
        if changed
            && let Some(recipient) = &recipient
            && !already_active
        {
            self.publish_direct_typing(member_id, recipient, true);
        }
    }

    /// Closes the sockets whose token no longer signs in (`refreshPresence`, the heartbeat); with `ping`, pings
    /// the others.
    pub(super) fn close_revoked(&self, ping: bool) {
        let tokens: Vec<(u64, String)> =
            self.events.lock().iter().map(|client| (client.id, client.token.clone())).collect();
        let revoked: Vec<u64> = {
            let store = self.store.lock();
            tokens.into_iter().filter(|(_, token)| store.authenticate(token).is_none()).map(|(id, _)| id).collect()
        };
        for client in self.events.lock().iter() {
            if revoked.contains(&client.id) {
                client.sender.close(1008, ACCESS_REVOKED);
            } else if ping && client.sender.is_open() {
                client.sender.ping();
            }
        }
    }

    /// `refreshPresence()`.
    pub(super) fn refresh_presence(&self) {
        self.close_revoked(false);
        self.publish_presence();
    }

    /// `refreshIdentity()`: `team-identity` to every client.
    pub(super) fn refresh_identity(&self) {
        let Some(identity) = self.store.lock().identity() else { return };
        let event = json!({
            "type": "team-identity",
            "serverId": identity.server_id,
            "serverName": identity.server_name,
            "logoVersion": identity.logo_version,
        });
        self.events.send_each(|capabilities, _| encode_for(&event, capabilities));
    }

    /// `refreshAppearance()`.
    pub(super) fn refresh_appearance(&self) {
        let ids: Vec<u64> = self.events.lock().iter().map(|client| client.id).collect();
        for id in ids {
            self.send_host_appearance(id);
        }
    }

    /// `#sendToMembers(memberIds, event)`: the v1 text to the clients of those members with `direct-messages`.
    pub(super) fn send_to_members(&self, member_ids: &[&str], event: &Value) {
        let Some(payload) = encode_v1_current_event(event, false).ok().flatten() else { return };
        self.events.send_each(|capabilities, member_id| {
            (capabilities.contains(DIRECT_MESSAGES) && member_ids.contains(&member_id)).then(|| payload.clone())
        });
    }

    /// `announceHostRestart(state, version)`: kept for the clients that declare the capabilities later; sent now to
    /// each client with `host-update-v1` or `host-member-update-v1` (`#sendHostRestart`).
    pub(super) fn announce_host_restart(&self, state: &str, version: Option<&str>) {
        use crate::api_routes::host_update::{MEMBER_UPDATE_CAPABILITY, UPDATE_CAPABILITY, host_restart_event};
        let event = host_restart_event(state, version);
        {
            let mut last = self.host_restart.lock().unwrap_or_else(PoisonError::into_inner);
            if last.as_ref() == Some(&event) {
                return;
            }
            *last = Some(event.clone());
        }
        let payload = codebot_team::js::stringify(&event);
        self.events.send_each(|capabilities, _| {
            (capabilities.contains(UPDATE_CAPABILITY) || capabilities.contains(MEMBER_UPDATE_CAPABILITY))
                .then(|| payload.clone())
        });
    }

    /// The last `host-restart` event that is not `none`, to a client that declared the update capabilities.
    fn replay_host_restart(&self, id: u64) {
        use crate::api_routes::host_update::{MEMBER_UPDATE_CAPABILITY, UPDATE_CAPABILITY};
        let Some(event) = self.host_restart.lock().unwrap_or_else(PoisonError::into_inner).clone() else { return };
        if event.get("state").and_then(Value::as_str) == Some("none") {
            return;
        }
        let clients = self.events.lock();
        let Some(client) = clients.iter().find(|client| client.id == id) else { return };
        if (client.capabilities.contains(UPDATE_CAPABILITY) || client.capabilities.contains(MEMBER_UPDATE_CAPABILITY))
            && client.sender.is_open()
        {
            client.sender.send_text(codebot_team::js::stringify(&event));
        }
    }

    /// `#sendHostAppearance(client, connection)`.
    fn send_host_appearance(&self, id: u64) {
        let Some(identity) = self.store.lock().identity() else { return };
        let clients = self.events.lock();
        let Some(client) = clients.iter().find(|client| client.id == id) else { return };
        if !client.capabilities.contains(HOST_APPEARANCE_CAPABILITY) || !client.sender.is_open() {
            return;
        }
        let event = json!({
            "type": "host-appearance",
            "serverId": identity.server_id,
            "appearance": identity.appearance.clone().unwrap_or(Value::Null),
        });
        client.sender.send_text(event.to_string());
    }

    /// `#chatColors()`: the members' colors (no agent colors: this host has no agents).
    fn chat_colors(&self) -> Value {
        let store = self.store.lock();
        let members = if store.identity().is_some() { store.list_members().unwrap_or_default() } else { Vec::new() };
        drop(store);
        let members: Vec<Value> = members
            .iter()
            .filter_map(|member| {
                member.chat_color.as_ref().map(|color| json!({ "memberId": member.id, "color": color }))
            })
            .take(CHAT_COLOR_MEMBERS_LIMIT)
            .collect();
        json!({ "type": "chat-colors-changed", "agents": [], "members": members })
    }

    /// `#sendChatColors(client, connection, colors, force)`.
    fn send_chat_colors(&self, id: u64, force: bool) {
        let payload = self.chat_colors().to_string();
        let mut clients = self.events.lock();
        let Some(client) = clients.iter_mut().find(|client| client.id == id) else { return };
        if !client.capabilities.contains(CHAT_COLORS_CAPABILITY) || !client.sender.is_open() {
            return;
        }
        if !force && client.chat_colors_sent.as_deref() == Some(payload.as_str()) {
            return;
        }
        client.chat_colors_sent = Some(payload.clone());
        client.sender.send_text(payload);
    }

    /// `#broadcastChatColors()`.
    pub(super) fn broadcast_chat_colors(&self) {
        if self.events.is_empty() {
            return;
        }
        let ids: Vec<u64> = self.events.lock().iter().map(|client| client.id).collect();
        for id in ids {
            self.send_chat_colors(id, false);
        }
    }
}
