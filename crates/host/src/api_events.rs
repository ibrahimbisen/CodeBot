//! `/v1/events` of the Team API host (`#connectEvents` of `src/main/team-api-server.ts`): the WebSocket of a signed-in
//! client. What it carries in the Rust host:
//! - `team-presence` to every client (on connect, on close, and on each presence change), encoded for the client's
//!   capabilities as `#encodeProviderEvent` does;
//! - `team-direct-message` and `team-direct-typing` to the two members of a direct thread (`direct-messages`);
//! - `host-appearance` and `chat-colors-changed` (members only) when the client declares those capabilities;
//! - the client's events: `agent-event-scope` (capabilities, conversations), `team-direct-typing` and `team-typing`
//!   (each with the 5 s timeout; typing to an agent that the member cannot see is ignored), `runtime-snapshot-request`.
//!
//! Not served yet (no agent service in the host): the runtime snapshot, agent events, agent colors, host restart,
//! browser and machine alert events. A refused or invalid client event closes the socket with 1003, as in TS.
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use codebot_team::capabilities::{TEAM_PROTOCOL_V1_WEBSOCKET, registry};
use codebot_team::client_events::{self, ClientEvent};
use codebot_team::conversation_changes::{CONVERSATION_CHANGES_CAPABILITY, ListEvent, SentConversations};
use codebot_team::event_adapter::{
    EventOptions, Version, encode_current_event, encode_v1_current_event, is_current_event_type,
};
use codebot_team::events::optional_team_event;
use codebot_team::js::utf16_len;
use codebot_team::server::{EventSocket, SocketMessage, SocketSender};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

use super::{IDENTIFIER_LIMIT, Inner};
use crate::api_routes::agent_view::rank;
use crate::api_routes::chat_more::color_rows;
use crate::api_routes::live_voice;
use crate::api_routes::markers::snapshot_for;
use crate::api_routes::threads::{TASKS_CAPABILITY, tasks_wire};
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
const SHARING_CAPABILITY: &str = crate::api_routes::projects::SHARING_CAPABILITY;
const CHAT_COLORS_CAPABILITY: &str = "chat-colors-v1";
const AGENT_COLORS_CAPABILITY: &str = "agent-colors-v1";
const AGENT_TASK_UI_BLOCKS_CAPABILITY: &str = "agent-task-ui-blocks-v1";
const OPTIONAL_EVENT_LIMIT: usize = 1_024 * 1_024;
const CLIENT_EVENT_LIMIT: usize = 1_024 * 1_024;
const EVENTS_OF_ONE_MEMBER: &[&str] = &["sidebar-archive-changed", "sidebar-placements-changed"];
const EVENTS_OF_THE_HOST_ONLY: &[&str] = &["thread-turn-completed", "usage-limit-reached", "waits-changed"];
/// `CHAT_COLOR_MEMBERS_LIMIT`.
const CHAT_COLOR_MEMBERS_LIMIT: usize = 100;
const INVALID_PAYLOAD: &str = "Invalid team event payload";
/// The heartbeat of `#start`: revoked tokens are closed, the others pinged.
pub(super) const HEARTBEAT: Duration = Duration::from_secs(15);
const ACCESS_REVOKED: &str = "Team access was revoked";
/// A person whose link broke shows as offline after this time. The host sees a broken link after about 30 s, so a break
/// of about one minute does not show. The Signal service keeps the event socket of the person open for 10 minutes.
const AWAY_AFTER: Duration = Duration::from_secs(60);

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
    agent_colors_sent: Option<String>,
    sent_conversations: SentConversations,
    sender: SocketSender,
}

impl Client {
    fn with_conversation_changes(&mut self, payload: String, lists: &mut HashMap<String, Option<ListEvent>>) -> String {
        if !self.capabilities.contains(CONVERSATION_CHANGES_CAPABILITY) {
            return payload;
        }
        let list = lists
            .entry(payload.clone())
            .or_insert_with(|| serde_json::from_str(&payload).ok().and_then(ListEvent::of));
        let Some(list) = list else { return payload };
        let changes = codebot_team::js::stringify(&self.sent_conversations.changes(list));
        if changes.len() > CLIENT_EVENT_LIMIT && changes.len() > payload.len() {
            self.sent_conversations.clear();
            return payload;
        }
        changes
    }
}

/// The broken link of a session.
struct Break {
    number: u64,
    away: bool,
}

/// `#eventClients`.
#[derive(Default)]
pub(super) struct EventClients {
    clients: Mutex<Vec<Client>>,
    next_id: AtomicU64,
    /// The sessions with an open event socket whose link is broken.
    breaks: Mutex<HashMap<String, Break>>,
    away_after: OnceLock<Duration>,
    /// The channel events for the members who do not see every agent, in order ([`Inner::start_channel_events`]).
    channel_events: OnceLock<UnboundedSender<(Value, Option<String>)>>,
    /// The people of each group chat that an event named last (the chat may be gone when its last event comes).
    chat_people: Mutex<std::collections::HashMap<String, Vec<String>>>,
    roster: Mutex<Option<Vec<Value>>>,
}

impl EventClients {
    fn lock(&self) -> MutexGuard<'_, Vec<Client>> {
        self.clients.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The members with an open event socket.
    pub(super) fn online_members(&self) -> HashSet<String> {
        self.lock().iter().map(|client| client.member_id.clone()).collect()
    }

    fn breaks(&self) -> MutexGuard<'_, HashMap<String, Break>> {
        self.breaks.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The members whom a device with a link reaches (`online` in the presence).
    pub(super) fn present_members(&self) -> HashSet<String> {
        let away: HashSet<String> =
            self.breaks().iter().filter(|(_, link)| link.away).map(|(session, _)| session.clone()).collect();
        let present = |client: &&Client| client.session_id.as_ref().is_none_or(|session| !away.contains(session));
        self.lock().iter().filter(present).map(|client| client.member_id.clone()).collect()
    }

    pub(super) fn show_breaks_after(&self, time: Duration) {
        let _ = self.away_after.set(time);
    }

    /// The number of a new break; `None` when the session has no event socket, or its link is broken already.
    fn link_broke(&self, session_id: &str) -> Option<u64> {
        if !self.lock().iter().any(|client| client.session_id.as_deref() == Some(session_id)) {
            return None;
        }
        let mut breaks = self.breaks();
        if breaks.contains_key(session_id) {
            return None;
        }
        let number = self.next_id.fetch_add(1, Ordering::Relaxed);
        breaks.insert(session_id.to_string(), Break { number, away: false });
        Some(number)
    }

    /// Whether this break still lasts; then it shows from now on.
    fn show_break(&self, session_id: &str, number: u64) -> bool {
        match self.breaks().get_mut(session_id).filter(|link| link.number == number) {
            Some(link) => {
                link.away = true;
                true
            }
            None => false,
        }
    }

    /// The break of the session ends; says whether it showed.
    fn link_works(&self, session_id: &str) -> bool {
        self.breaks().remove(session_id).is_some_and(|link| link.away)
    }

    /// Each member with an open event socket, once for each answer to "can the client handle a closed chat".
    pub(super) fn members_with_capability(&self) -> HashSet<(String, bool)> {
        self.lock()
            .iter()
            .map(|client| (client.member_id.clone(), client.capabilities.contains(SHARING_CAPABILITY)))
            .collect()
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

    /// A socket of one session of a member whose client has `capability` is open.
    pub(super) fn has_session(&self, member_id: &str, session_id: &str, capability: &str) -> bool {
        self.lock().iter().any(|client| {
            client.member_id == member_id
                && client.session_id.as_deref() == Some(session_id)
                && client.capabilities.contains(capability)
                && client.sender.is_open()
        })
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

fn optional_event_capability(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "agent-tasks-changed" | "agent-task-conversation" | "agent-task-conversation-delta" => TASKS_CAPABILITY,
        "agent-session-settings-changed" => "agent-session-settings-v1",
        "browser-profiles-changed" => "browser-profiles-events-v1",
        "channels-changed" | "channel-memories-changed" | "channel-routines-changed" => "channel-chats-v1",
        "channel-typing" | "channel-people-changed" => crate::api_routes::channel_people::CAPABILITY,
        "crm-changed" => "crm-v1",
        "hidden-agents-changed" => "agent-hidden-v1",
        "host-turn-limits-changed" => "host-turn-limits-events-v1",
        "leftover-reminder" => "leftover-limits-v1",
        "library-folders-changed" => "library-folders-events-v1",
        live_voice::EVENT => live_voice::CAPABILITY,
        "message-pins-changed" => "message-pins-v1",
        "routine-flows-changed" => "routine-flows-v1",
        "skills-changed" => "skills-events-v1",
        "usage-credits-changed" => "usage-credits-v1",
        "vault-changed" => "vault-v1",
        "workflows-changed" => "workflows-v1",
        "workflow-folders-changed" => "workflow-folders-v1",
        _ => return None,
    })
}

fn needs_view_of_all_agents(event: &Value) -> bool {
    is_channel_event(event)
        || event.get("type").and_then(Value::as_str) == Some("workflows-changed") && event.get("agentId").is_none()
}

/// The event names a channel but no agent: [`Inner::send_channel_event`] reads who sees the channel.
fn is_channel_event(event: &Value) -> bool {
    matches!(
        event.get("type").and_then(Value::as_str),
        Some(
            "channels-changed"
                | "channel-memories-changed"
                | "channel-routines-changed"
                | "channel-typing"
                | "channel-people-changed"
        )
    )
}

/// The usage without the limits of one account (`#eventFor`); `None` when no limit stays.
fn shared_usage(mut event: Value) -> Option<Value> {
    if event.get("type").and_then(Value::as_str) != Some("usage-changed") {
        return Some(event);
    }
    if let Some(limits) = event.pointer_mut("/usage/limits").and_then(Value::as_array_mut) {
        let before = limits.len();
        limits.retain(|limit| limit.get("accountId").is_none());
        if limits.is_empty() && before > 0 {
            return None;
        }
    }
    Some(event)
}

fn shared_status(mut event: Value, administers: bool) -> Value {
    if !administers
        && event.get("type").and_then(Value::as_str) == Some("status")
        && let Some(status) = event.get_mut("status")
    {
        crate::api_routes::agents::hide_account_emails(status);
    }
    event
}

fn encode_optional_event(event: &Value, capabilities: &HashSet<String>) -> Option<String> {
    let mut event = event.clone();
    let for_client = match event.get("type").and_then(Value::as_str) {
        Some("agent-tasks-changed") => Some(tasks_wire as fn(Value, &HashSet<String>) -> Value),
        Some("agent-task-conversation") => Some(snapshot_for as fn(Value, &HashSet<String>) -> Value),
        _ => None,
    };
    if let (Some(for_client), Some(snapshot)) = (for_client, event.get_mut("snapshot")) {
        *snapshot = for_client(std::mem::take(snapshot), capabilities);
    }
    let encoded = optional_team_event(&event, capabilities.contains(AGENT_TASK_UI_BLOCKS_CAPABILITY))
        .map(|event| event.map(|event| codebot_team::js::stringify(&event)));
    logged(encoded).filter(|payload| payload.len() <= OPTIONAL_EVENT_LIMIT)
}

fn logged(encoded: Result<Option<String>, codebot_team::error::ProtocolError>) -> Option<String> {
    encoded.unwrap_or_else(|error| {
        tracing::warn!(error = %error, "Team API event could not be encoded:");
        None
    })
}

fn has_no_codec(kind: &str) -> bool {
    optional_event_capability(kind).is_none() && !is_current_event_type(kind) && !EVENTS_OF_ONE_MEMBER.contains(&kind)
}

fn is_dropped_by_mistake(kind: &str) -> bool {
    has_no_codec(kind) && !EVENTS_OF_THE_HOST_ONLY.contains(&kind)
}

fn stays_on_the_host(kind: &str) -> bool {
    static WARNED: Mutex<Option<HashSet<String>>> = Mutex::new(None);
    if is_dropped_by_mistake(kind)
        && WARNED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_or_insert_default()
            .insert(kind.to_string())
    {
        tracing::warn!(event = kind, "Joined computers do not get this event: the Team API has no codec for it.");
    }
    has_no_codec(kind)
}

/// `#encodeProviderEvent(event, capabilities)` for the team events of this host (no agent view to apply).
pub(super) fn encode_for(event: &Value, capabilities: &HashSet<String>) -> Option<String> {
    let kind = event.get("type").and_then(Value::as_str).unwrap_or_default();
    if let Some(capability) = optional_event_capability(kind) {
        return capabilities.contains(capability).then(|| encode_optional_event(event, capabilities)).flatten();
    }
    let has = |name: &str| capabilities.contains(name);
    match event_protocol(capabilities) {
        None => logged(encode_v1_current_event(event, false)),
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
            logged(encode_current_event(version, version.profile(), event, &options))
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
        self.start_channel_events();
        self.start_access_refresh();
        let inner = Arc::clone(self);
        tokio::spawn(async move { inner.run_events(socket, token, member_id, protocol).await });
    }

    /// A change of a share, of a project or of the agents of a project: each member gets the agents and the browser tabs
    /// that they may see now and a new runtime snapshot. The filters read the shares at each event, so nothing is cached
    /// per connection; this is what tells a client who showed more before.
    fn start_access_refresh(self: &Arc<Self>) {
        let inner = Arc::downgrade(self);
        self.routes.on_access_change(Box::new(move || {
            let (Some(inner), Ok(runtime)) = (inner.upgrade(), tokio::runtime::Handle::try_current()) else { return };
            runtime.spawn(async move {
                inner.refresh_browser_access().await;
                inner.end_calls_without_access();
                if inner.events.is_empty() {
                    return;
                }
                if let Some(event) = inner.routes.access_event() {
                    let capability = crate::api_routes::agent_access::CAPABILITY;
                    let everyone = |_: &str, _: bool, _: &HashSet<String>| Some(event.clone());
                    let target = crate::api_routes::app_calls::EventTarget::Members { capability, event_for: &everyone };
                    inner.send_route_event(&target, &event);
                }
                let agents = inner.routes.learn_agents().await;
                inner.broadcast_agent_event(&json!({ "type": "agents-changed", "agents": agents }), None);
                let ids: Vec<u64> = inner.events.lock().iter().map(|client| client.id).collect();
                for id in ids {
                    inner.send_runtime_snapshot(id);
                }
            });
        }));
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
            agent_colors_sent: None,
            sent_conversations: SentConversations::default(),
            sender: sender.clone(),
        });
        if let Some(session_id) = session_id.as_deref() {
            self.events.link_works(session_id);
        }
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
            self.events.link_works(&session_id);
            if let Some(live) = self.routes.live_activity() {
                live.disconnected(&session_id);
            }
            if let Some(push) = self.routes.push() {
                push.disconnected(&session_id);
            }
            self.routes.client_browser().session_ended(&session_id);
            self.routes.live_voice().session_ended(&session_id);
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
            inner.routes.learn_agents().await;
            let Some(snapshot) = inner.routes.runtime_snapshot().await else { return };
            let event = json!({ "type": "runtime-snapshot", "snapshot": snapshot });
            let member = inner
                .events
                .lock()
                .iter()
                .find(|client| client.id == id)
                .map(|client| (client.member_id.clone(), client.capabilities.contains(SHARING_CAPABILITY)));
            let Some(visible) = member.and_then(|(member, capability)| inner.member_view(&event, &member, capability)) else { return };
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

    /// A voice call ends when its person may not write to the agent any more.
    fn end_calls_without_access(&self) {
        let members = self.store.lock().list_members().unwrap_or_default();
        self.routes.live_voice().access_changed(|member_id, agent_id| {
            let member = members.iter().find(|member| member.id == member_id && !member.disabled);
            member.is_none_or(|member| {
                rank(&self.routes.agent_level(member, agent_id)) < rank("chat")
                    || self.routes.event_member(member).is_some_and(|access| access.hidden(agent_id))
            })
        });
    }

    /// `#sendLiveVoice(memberId, event)`: the text and the end of a voice call, to the person who started it.
    pub(super) fn send_live_voice(&self, event: &Value, member_id: Option<&str>) {
        self.routes.live_voice().observe(event);
        let Some(member_id) = member_id else { return };
        let event = live_voice::wire_event(event);
        self.events.send_each(|capabilities, member| (member == member_id).then(|| encode_for(&event, capabilities)).flatten());
    }

    /// `#broadcastAgentEvent(event, memberId)`: an event of the agent service to the clients that take it.
    pub(super) fn broadcast_agent_event(&self, event: &Value, member_id: Option<&str>) {
        let kind = event.get("type").and_then(Value::as_str).unwrap_or_default();
        if let Some(guests) = &self.guests {
            let here = event.get("channelId").and_then(Value::as_str) == Some(guests.channel_id());
            if here
                && crate::guest_door::guest_event_kind(kind)
                && let Some(sender) = self.events.channel_events.get()
            {
                let _ = sender.send((event.clone(), None));
            }
            return;
        }
        if stays_on_the_host(kind) {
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
        // A channel event goes through the one queue, for every member: a chat of people tells its events only to its
        // people (and the agent view of the member is applied there).
        if is_channel_event(event)
            && let Some(sender) = self.events.channel_events.get()
        {
            let _ = sender.send((event.clone(), member_id.map(str::to_string)));
            return;
        }
        // An event of the thread of a chat of people names its people (`onlyToMembers`): nobody else gets it.
        let only_to: Option<Vec<String>> = event
            .get("onlyToMembers")
            .and_then(Value::as_array)
            .map(|list| list.iter().filter_map(Value::as_str).map(str::to_string).collect());
        let stripped;
        let event = if only_to.is_some() {
            let mut copy = event.clone();
            if let Some(fields) = copy.as_object_mut() {
                fields.remove("onlyToMembers");
            }
            stripped = copy;
            &stripped
        } else {
            event
        };
        let conversation =
            matches!(kind, "conversation" | "agent-task-conversation" | "agent-task-conversation-delta");
        self.routes.scope_state().observe_event(event);
        let mut views: std::collections::HashMap<(String, bool), Option<Value>> = std::collections::HashMap::new();
        for (member, capability) in self.events.members_with_capability() {
            let view = self.member_view(event, &member, capability);
            views.insert((member, capability), view);
        }
        self.routes.scope_state().forget_request(event);
        let roster = event.get("agents").and_then(Value::as_array).filter(|_| kind == "agents-changed");
        if let Some(roster) = roster {
            *self.events.roster.lock().unwrap_or_else(PoisonError::into_inner) = Some(roster.clone());
            let members = self.member_chat_colors();
            let mut clients = self.events.lock();
            let ids: Vec<(u64, (String, bool))> = clients
                .iter()
                .filter(|client| member_id.is_none_or(|member| member == client.member_id))
                .map(|client| (client.id, (client.member_id.clone(), client.capabilities.contains(SHARING_CAPABILITY))))
                .collect();
            for (id, key) in ids {
                let Some(Some(visible)) = views.get(&key) else { continue };
                let agents = visible["agents"].as_array().map(Vec::as_slice).unwrap_or_default();
                send_colors(&mut clients, id, Some(agents), &members);
            }
        }
        let mut lists = HashMap::new();
        for client in self.events.lock().iter_mut() {
            if !client.sender.is_open() || member_id.is_some_and(|member| member != client.member_id) {
                continue;
            }
            if only_to.as_ref().is_some_and(|people| !people.contains(&client.member_id)) {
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
            let key = (client.member_id.clone(), client.capabilities.contains(SHARING_CAPABILITY));
            let Some(Some(visible)) = views.get(&key) else { continue };
            let payload = sidebar_folders_payload(visible, &client.capabilities)
                .or_else(|| encode_for(visible, &client.capabilities));
            if let Some(payload) = payload {
                let listed = conversation || kind == "agents-changed";
                let payload = if listed { client.with_conversation_changes(payload, &mut lists) } else { payload };
                client.sender.send_text(payload);
            }
        }
    }

    /// `#peerView(event, capabilities, blocked)`: the event without the agents that the member cannot see; `None` when
    /// nothing of it stays.
    fn member_view(&self, event: &Value, member_id: &str, capability: bool) -> Option<Value> {
        let member = self.store.lock().member(member_id)?;
        let administers = codebot_team::auth::can_administer_server(Some(member.role));
        if event.get("type").and_then(Value::as_str) == Some("crm-changed") && !administers {
            return None;
        }
        let Some(access) = self.routes.event_member(&member) else { return Some(shared_status(event.clone(), administers)) };
        if needs_view_of_all_agents(event) {
            return None;
        }
        access.event(event, capability).and_then(shared_usage).map(|event| shared_status(event, administers))
    }

    /// Starts the one task that sends the channel events to the members who do not see every agent.
    fn start_channel_events(self: &Arc<Self>) {
        self.events.channel_events.get_or_init(|| {
            let (sender, mut events) = unbounded_channel::<(Value, Option<String>)>();
            let inner = Arc::downgrade(self);
            tokio::spawn(async move {
                while let Some((event, member_id)) = events.recv().await {
                    let Some(inner) = inner.upgrade() else { return };
                    inner.send_channel_event(&event, member_id.as_deref()).await;
                }
            });
            sender
        });
    }

    /// Sends the channel event to the members who see the channel (`seesChannel`). A chat of people (plan 020) is told only
    /// to its people; a person who was just removed hears `channel-people-changed` too (`alsoTo`), and the typing person
    /// does not hear their own typing. A channel that the host does not have goes to the members of its last known
    /// people, or, when it never was a chat of people, to the members who sat in front of it before.
    async fn send_channel_event(&self, event: &Value, member_id: Option<&str>) {
        if let Some(guests) = &self.guests {
            let online: Vec<_> = {
                let ids = self.events.online_members();
                let store = self.store.lock();
                ids.iter().filter_map(|id| store.member(id)).collect()
            };
            let Some((event, to)) = guests.event_for(event, &online).await else { return };
            self.events.send_each(|capabilities, member| {
                (to.contains(member) && capabilities.contains(crate::guest_door::VIEW_CAPABILITY)).then(|| encode_for(&event, capabilities)).flatten()
            });
            if event["type"] == "channel-people-changed" {
                self.publish_presence();
            }
            return;
        }
        let members: Vec<_> = {
            let online = self.events.online_members();
            let store = self.store.lock();
            online.iter().filter(|id| member_id.is_none_or(|wanted| wanted == *id)).filter_map(|id| store.member(id)).collect()
        };
        let (Some(first), Some(channel_id)) = (members.first(), event.get("channelId").and_then(Value::as_str)) else {
            return;
        };
        let channel = self.routes.channel(channel_id, first).await;
        let people: Vec<String> = match &channel {
            Some(channel) => {
                let people = crate::api_routes::channel_people::person_ids(channel);
                self.events.chat_people.lock().unwrap_or_else(PoisonError::into_inner).insert(channel_id.to_string(), people.clone());
                people
            }
            None => self.events.chat_people.lock().unwrap_or_else(PoisonError::into_inner).get(channel_id).cloned().unwrap_or_default(),
        };
        let also_to: Vec<&str> = event.get("alsoTo").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect();
        let typist = (event.get("type").and_then(Value::as_str) == Some("channel-typing")).then(|| event.get("memberId").and_then(Value::as_str)).flatten();
        let seeing: HashSet<&str> = members
            .iter()
            .filter(|member| {
                let in_chat = people.is_empty() || people.iter().any(|id| *id == member.id) || also_to.contains(&member.id.as_str());
                let sees = match (&channel, self.routes.blocked_for(member)) {
                    (_, None) => true,
                    (Some(channel), Some(blocked)) => crate::api_routes::channels::sees_channel_by(channel, &blocked),
                    (None, Some(_)) => false,
                };
                in_chat && sees && typist != Some(member.id.as_str())
            })
            .map(|member| member.id.as_str())
            .collect();
        let mut event = event.clone();
        if let Some(fields) = event.as_object_mut() {
            fields.remove("alsoTo");
        }
        self.events.send_each(|capabilities, member| {
            seeing.contains(member).then(|| encode_for(&event, capabilities)).flatten()
        });
    }

    /// The member's level on the agent is not `none`.
    pub(super) fn member_sees_agent(&self, member_id: &str, agent_id: &str) -> bool {
        // Free the store lock first: `agent_level` locks the same store (`has_access`), and a second lock on this thread
        // never returns, which stopped the whole app.
        let member = self.store.lock().member(member_id);
        member.is_some_and(|member| {
            self.routes.agent_level(&member, agent_id) != "none"
                && self.routes.event_member(&member).is_none_or(|access| {
                    let scope = access.scope(agent_id);
                    !scope.is_scoped() || scope.can_read(&codebot_host_admin::project_shares::Chat::Main)
                })
        })
    }

    /// Only some chats of the agent are readable for the member.
    fn agent_is_scoped(&self, member_id: &str, agent_id: &str) -> bool {
        let member = self.store.lock().member(member_id);
        member.is_some_and(|member| self.routes.event_member(&member).is_some_and(|access| access.scope(agent_id).is_scoped()))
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
        if self.guests.is_some() && !matches!(event, ClientEvent::AgentEventScope { .. }) {
            return Ok(());
        }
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
                    let mut current: HashSet<String> =
                        declared.into_iter().filter(|name| registry().is_current(name)).collect();
                    if self.guests.is_some() {
                        current = crate::guest_door::event_capabilities(current);
                    }
                    let (appearance_was_sent, colors_were_sent, snapshots_were_on) = {
                        let mut clients = self.events.lock();
                        let client = clients.iter_mut().find(|client| client.id == id).ok_or(())?;
                        let before = (
                            client.capabilities.contains(HOST_APPEARANCE_CAPABILITY),
                            client.capabilities.contains(CHAT_COLORS_CAPABILITY) && client.capabilities.contains(AGENT_COLORS_CAPABILITY),
                            client.capabilities.contains(RUNTIME_SNAPSHOTS),
                        );
                        client.capabilities = current;
                        before
                    };
                    if !snapshots_were_on {
                        self.send_runtime_snapshot(id);
                    }
                    if !colors_were_sent {
                        self.send_current_colors(id);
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
                let sharing = capabilities(self).is_some_and(|set| set.contains(SHARING_CAPABILITY));
                let target = target.filter(|agent_id| typing && (sharing || !self.agent_is_scoped(member_id, agent_id)) && self.member_sees_agent(member_id, agent_id));
                self.set_client_typing(id, target);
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

    /// The link of a session broke or works again: the person shows as offline when the break lasts [`AWAY_AFTER`], and
    /// as online at once when the link works.
    pub(super) fn link_changed(self: &Arc<Self>, session_id: &str, lost: bool) {
        if !lost {
            if self.events.link_works(session_id) {
                self.publish_presence();
            }
            return;
        }
        let (Some(number), Ok(runtime)) = (self.events.link_broke(session_id), tokio::runtime::Handle::try_current()) else { return };
        let (inner, session_id) = (Arc::downgrade(self), session_id.to_string());
        let wait = self.events.away_after.get().copied().unwrap_or(AWAY_AFTER);
        runtime.spawn(async move {
            tokio::time::sleep(wait).await;
            if let Some(inner) = inner.upgrade()
                && inner.events.show_break(&session_id, number)
            {
                inner.publish_presence();
            }
        });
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

    fn member_chat_colors(&self) -> Vec<Value> {
        let store = self.store.lock();
        let members = if store.identity().is_some() { store.list_members().unwrap_or_default() } else { Vec::new() };
        drop(store);
        members
            .iter()
            .filter_map(|member| {
                member.chat_color.as_ref().map(|color| json!({ "memberId": member.id, "color": color }))
            })
            .take(CHAT_COLOR_MEMBERS_LIMIT)
            .collect()
    }

    fn send_current_colors(self: &Arc<Self>, id: u64) {
        if self.guests.is_some() {
            self.send_known_colors(id);
            return;
        }
        self.send_known_colors(id);
        let inner = Arc::clone(self);
        tokio::spawn(async move {
            let agents = inner.routes.learn_agents().await;
            *inner.events.roster.lock().unwrap_or_else(PoisonError::into_inner) = Some(agents);
            inner.send_known_colors(id);
        });
    }

    fn send_known_colors(&self, id: u64) {
        let roster = self.events.roster.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let member = self
            .events
            .lock()
            .iter()
            .find(|client| client.id == id)
            .map(|client| (client.member_id.clone(), client.capabilities.contains(SHARING_CAPABILITY)));
        let Some((member, capability)) = member else { return };
        let visible = roster.and_then(|roster| self.member_view(&json!({ "type": "agents-changed", "agents": roster }), &member, capability));
        let agents = visible.as_ref().and_then(|event| event["agents"].as_array()).map(Vec::as_slice);
        send_colors(&mut self.events.lock(), id, agents, &self.member_chat_colors());
    }

    /// `#broadcastChatColors()`.
    pub(super) fn broadcast_chat_colors(&self) {
        if self.events.is_empty() {
            return;
        }
        let ids: Vec<u64> = self.events.lock().iter().map(|client| client.id).collect();
        for id in ids {
            self.send_known_colors(id);
        }
    }
}

fn send_colors(clients: &mut [Client], id: u64, agents: Option<&[Value]>, members: &[Value]) {
    let Some(client) = clients.iter_mut().find(|client| client.id == id) else { return };
    let sender = &client.sender;
    if !sender.is_open() {
        return;
    }
    let send = |sent: &mut Option<String>, payload: Value| {
        let payload = payload.to_string();
        if sent.as_deref() != Some(payload.as_str()) {
            sent.replace(payload.clone());
            sender.send_text(payload);
        }
    };
    if let Some(agents) = agents
        && client.capabilities.contains(AGENT_COLORS_CAPABILITY)
    {
        let rows = color_rows(agents, "avatarColor", |_| true);
        send(&mut client.agent_colors_sent, json!({ "type": "agent-colors-changed", "agents": rows }));
    }
    if client.capabilities.contains(CHAT_COLORS_CAPABILITY) {
        let rows = color_rows(agents.unwrap_or_default(), "chatColor", |_| true);
        send(&mut client.chat_colors_sent, json!({ "type": "chat-colors-changed", "agents": rows, "members": members }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_member_gets_no_usage_of_one_account() {
        let usage = |limits: Value| json!({ "type": "usage-changed", "usage": { "limits": limits } });
        let (shared, own) = (json!({ "id": "codex" }), json!({ "id": "codex", "accountId": "acc" }));
        assert_eq!(shared_usage(usage(json!([shared, own]))), Some(usage(json!([shared]))));
        assert_eq!(shared_usage(usage(json!([own]))), None);
        assert_eq!(shared_usage(usage(json!([]))), Some(usage(json!([]))));
    }

    #[test]
    fn a_member_gets_the_provider_status_without_the_account_emails() {
        let status = |email: Value| json!({ "type": "status", "status": { "phase": "ready", "auth": { "kind": "claude", "email": email },
            "providers": [{ "id": "claude", "state": "available", "email": email }] } });
        let own = status(json!("owner-ai@example.test"));
        assert_eq!(shared_status(own.clone(), true), own);
        assert_eq!(shared_status(own, false), status(Value::Null));
        let other = json!({ "type": "usage-changed", "usage": { "email": "kept@example.test" } });
        assert_eq!(shared_status(other.clone(), false), other);
    }

    const AT: &str = "2026-12-16T23:47:55.010Z";

    fn capabilities(names: &[&str]) -> HashSet<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    fn tasks_changed(state: &str, hold: Value) -> Value {
        json!({ "type": "agent-tasks-changed", "snapshot": { "agentId": "a1", "limit": 2, "tasks": [{
            "id": "t1", "agentId": "a1", "threadId": "th1", "origin": "user", "title": "Do", "state": state,
            "outcome": null, "hold": hold, "activeTurnId": null, "progress": null, "error": null,
            "queuedMessages": [], "queue": [], "awaitedReplies": [],
            "createdAt": AT, "updatedAt": AT, "closedAt": null, "branch": null, "routineId": null,
        }] } })
    }

    fn sent(event: &Value, names: &[&str]) -> Option<Value> {
        encode_for(event, &capabilities(names)).map(|text| serde_json::from_str(&text).expect("JSON"))
    }

    #[test]
    fn the_shared_example_of_changed_lists_is_what_the_host_sends() {
        use codebot_team::event_adapter::decode_current_event;
        use codebot_team::v1_http::events::EventDecode;
        let example = include_str!("../../team/tests/fixtures/conversation-changes.json");
        let example: Vec<Value> = serde_json::from_str(example).unwrap();
        let mut sent = SentConversations::default();
        let mut kinds = HashSet::new();
        for step in &example {
            let wire = &step["event"];
            let event = match decode_current_event(Version::V8, wire).unwrap() {
                EventDecode::Known(event) => event,
                _ => wire.clone(),
            };
            let text = encode_for(&event, &capabilities(&["open-providers-v1", TASKS_CAPABILITY])).expect("an event");
            assert_eq!(text, codebot_team::js::stringify(wire));
            let list = ListEvent::of(serde_json::from_str(&text).unwrap()).expect("an event with a list");
            assert_eq!(sent.changes(&list), step["changes"]);
            kinds.insert(event["type"].as_str().unwrap_or_default().to_string());
        }
        assert_eq!(kinds, capabilities(&["conversation", "agent-task-conversation", "agents-changed"]));
    }

    #[test]
    fn a_joined_computer_that_reads_the_vault_hears_its_changes() {
        let changed = json!({ "type": "vault-changed" });
        assert_eq!(sent(&changed, &["vault-v1"]), Some(changed.clone()));
        assert_eq!(sent(&changed, &[]), None);
    }

    #[test]
    fn a_joined_client_gets_the_state_of_a_thread() {
        let running = sent(&tasks_changed("running", Value::Null), &["open-providers-v1", TASKS_CAPABILITY]).expect("an event");
        assert_eq!(running["type"], json!("agent-tasks-changed"));
        assert_eq!(running["snapshot"]["tasks"][0]["state"], json!("running"));
        assert_eq!(running["snapshot"]["tasks"][0]["queuedMessages"], json!([]));
        let held = sent(&tasks_changed("queued", json!("sign-in")), &["open-providers-v1", TASKS_CAPABILITY]).expect("an event");
        assert_eq!(held["snapshot"]["tasks"][0]["hold"], json!("agent-busy"));
    }

    #[test]
    fn a_joined_client_gets_the_messages_of_a_thread() {
        let names = ["open-providers-v1", TASKS_CAPABILITY];
        let conversation = json!({ "type": "agent-task-conversation", "taskId": "t1", "snapshot": {
            "agentId": "a1", "threadId": "th1", "activeTurnId": "u1", "revision": 2, "messages": [
                { "id": "m1", "turnId": "u1", "author": "user", "text": "Hello", "createdAt": AT, "status": "completed" },
                { "id": "m2", "turnId": "u1", "author": "assistant", "text": "", "createdAt": AT, "status": "completed",
                  "itemType": "setting-link:x" },
            ],
        } });
        let event = sent(&conversation, &names).expect("an event");
        assert_eq!(event["taskId"], json!("t1"));
        assert_eq!(event["snapshot"]["messages"].as_array().map(Vec::len), Some(1));
        let delta = json!({ "type": "agent-task-conversation-delta", "taskId": "t1", "agentId": "a1", "threadId": "th1",
            "turnId": "u1", "messageId": "m3", "delta": "Hi", "createdAt": AT, "revision": 3 });
        assert_eq!(sent(&delta, &names), Some(delta));
    }

    #[test]
    fn a_client_without_threads_gets_no_thread_event() {
        assert_eq!(sent(&tasks_changed("running", Value::Null), &["open-providers-v1"]), None);
    }

    #[test]
    fn a_subagent_card_goes_only_to_a_client_that_shows_it() {
        let talk = json!({ "type": "agent-task-conversation", "taskId": "t1", "snapshot": { "agentId": "a1",
            "threadId": "th1", "activeTurnId": null, "revision": 1, "messages": [{ "id": "m1", "turnId": "u1",
            "author": "assistant", "text": "", "createdAt": AT, "status": "completed", "itemType": "subagents",
            "subagents": [{ "id": "s1", "title": "Look", "agentType": null, "prompt": null, "status": "running",
                "startedAt": AT, "endedAt": null, "steps": [], "error": null, "model": "claude-sonnet-5-6", "effort": "max" }] }] } });
        let card = |names: &[&str]| sent(&talk, names).expect("an event")["snapshot"]["messages"][0]["subagents"].clone();
        assert_eq!(card(&[TASKS_CAPABILITY, "subagents-v1"])[0]["title"], json!("Look"));
        assert_eq!(card(&[TASKS_CAPABILITY, "subagents-v1"])[0]["model"], json!("claude-sonnet-5-6"));
        assert_eq!(card(&[TASKS_CAPABILITY, "subagents-v1"])[0]["effort"], json!("max"));
        assert_eq!(card(&[TASKS_CAPABILITY]), Value::Null);
    }

    #[test]
    fn an_optional_event_goes_only_to_a_client_that_has_its_capability() {
        let agent = |kind: &str| json!({ "type": kind, "agentId": "a1" });
        let channel = |kind: &str| json!({ "type": kind, "channelId": "c1" });
        let plain = |kind: &str| json!({ "type": kind });
        let events = [
            agent("agent-session-settings-changed"),
            agent("message-pins-changed"),
            agent("routine-flows-changed"),
            agent("skills-changed"),
            channel("channel-memories-changed"),
            channel("channel-routines-changed"),
            json!({ "type": "channels-changed", "channelId": "c1", "revision": 3 }),
            json!({ "type": "hidden-agents-changed", "agents": [{ "agentId": "a1", "hiddenAt": AT }] }),
            json!({ "type": "leftover-reminder", "kind": "job-ask", "provider": "claude", "leftPercent": 50,
                "resetsAt": null, "job": "Nightly" }),
            json!({ "type": "workflows-changed", "workflowId": "w1" }),
            plain("browser-profiles-changed"),
            plain("crm-changed"),
            plain("host-turn-limits-changed"),
            plain("library-folders-changed"),
            plain("usage-credits-changed"),
            plain("workflow-folders-changed"),
        ];
        for event in events {
            let kind = event["type"].as_str().expect("a type");
            let capability = optional_event_capability(kind).expect(kind);
            assert!(registry().is_current(capability), "{capability}");
            assert_eq!(sent(&event, &["open-providers-v1", capability]), Some(event.clone()), "{kind}");
            assert_eq!(sent(&event, &["open-providers-v1"]), None, "{kind}");
        }
    }

    #[test]
    fn a_thread_that_is_too_large_for_a_client_is_not_sent() {
        let delta = |size: usize| json!({ "type": "agent-task-conversation", "taskId": "t1", "snapshot": {
            "agentId": "a1", "threadId": "th1", "activeTurnId": null, "revision": 1, "messages": [{ "id": "m1",
            "author": "assistant", "text": "x".repeat(size), "createdAt": AT, "status": "completed" }] } });
        assert!(sent(&delta(1_000), &[TASKS_CAPABILITY]).is_some());
        assert!(sent(&delta(OPTIONAL_EVENT_LIMIT), &[TASKS_CAPABILITY]).is_none());
    }

    fn sources(folder: &std::path::Path, found: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.ends_with("live_voice") {
                continue;
            } else if path.is_dir() {
                sources(&path, found);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                found.push(path);
            }
        }
    }

    #[test]
    fn every_event_that_the_app_emits_is_known_to_the_team_api() {
        let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("the crates");
        let mut files = Vec::new();
        for name in ["agent-host", "app-catalog", "app-services", "workflow-app"] {
            sources(&crates.join(name).join("src"), &mut files);
        }
        let mut kinds = HashSet::new();
        for file in files {
            let text = std::fs::read_to_string(&file).expect("a source file");
            for call in ["emit(json!({", "agent_event(json!({", "emit_event(json!({"] {
                for (at, _) in text.match_indices(call) {
                    let rest = text[at + call.len()..].trim_start();
                    let kind = rest.strip_prefix("\"type\": \"").and_then(|rest| rest.split('"').next());
                    if let Some(kind) = kind.filter(|_| !text[..at].ends_with("forward_")) {
                        kinds.insert(kind.to_string());
                    }
                }
            }
        }
        assert!(kinds.len() > 15, "{kinds:?}");
        let dropped: Vec<&String> = kinds.iter().filter(|kind| is_dropped_by_mistake(kind)).collect();
        assert!(dropped.is_empty(), "joined computers never get these events: {dropped:?}");
    }

    #[test]
    fn every_event_type_of_the_scope_rules_is_encoded_or_stays_on_the_host_by_design() {
        let file: Value = serde_json::from_str(include_str!("../../team/data/project-sharing-scope.json")).expect("JSON");
        let mut kinds: Vec<String> = file["events"].as_array().expect("rows").iter().filter_map(|row| row["type"].as_str().map(str::to_string)).collect();
        kinds.extend(file["noAgentEvents"].as_array().expect("a list").iter().filter_map(|kind| kind.as_str().map(str::to_string)));
        assert!(kinds.len() >= 45, "{kinds:?}");
        let mut dropped: Vec<&str> = kinds.iter().map(String::as_str).filter(|kind| is_dropped_by_mistake(kind)).collect();
        dropped.sort_unstable();
        let by_design = [
            "agent-access-changed",
            "agent-colors-changed",
            "agent-notification-levels-changed",
            "chat-colors-changed",
            "codebot-credits-changed",
            "sidebar-pins-changed",
            "subagent-failed",
        ];
        assert_eq!(dropped, by_design, "an event type of the scope rules that the encoder drops, and that no route sends by itself");
    }
}
