//! The desktop notifications of the agents (`notifyAgentEvent`, `notifyChannelReplies`, `notifyLeftover` and the
//! bookkeeping of `src/main/renderer-forwarders.ts`; `desktopAgentEventLevel` and the retained set of
//! `src/main/desktop-notifications.ts`; `agent-notifications.ts` and `channel-notifications.ts` of
//! `packages/team-client`), for the events of the local server and of the remote servers.
//!
//! Where things are: [`content`] (what each kind says, its request key, the levels), [`channel_replies`] (new replies
//! of the channel list), [`retained`] (the shown notifications: request keys, chats, channels, the limit of 50), and
//! this file: the pipeline that reads the lookups, checks the level twice (before and after them, as the app may come
//! forward in between), shows the notification and does the bookkeeping. The texts are the `notification.*` catalog
//! ([`crate::notification_text`]) in the app's language ([`Ports::language`]).
//!
//! When each kind fires (every condition of the TypeScript, in its order):
//! - `turn-completed` `completed`/`failed` (not a teammate's completed turn `origin: "agent"`, not `quiet`, not
//!   `continues`), the same in the `thread-turn-completed` of a routine (a plain one is ignored), `error` with code
//!   `delivery_start_failed` and an agent: level `all` for the agent. Body: the plain preview of the answer when
//!   previews are on, else `notification.finished` / `notification.failed`.
//! - `prompt`, `approval`, `browser-takeover-requested`: level `all` or `needs-me`; a request key
//!   `server:agent:kind:requestId` dedupes them (a new one of the key closes the older notification; `agent-input-resolved`,
//!   `browser-takeover-resolved` and a runtime snapshot that no longer lists the request withdraw it).
//! - `subagent-failed`: level `all`. `usage-limit-reached`: the server's level (`all` or `needs-me`), no agent check.
//!   `leftover-reminder`: the server's level is not `nothing`; no click.
//! - Always: desktop notifications on, the server not muted, its level not `nothing`, the app not focused. A hidden
//!   agent counts `needs-me` under a server level `all` (only for events that need nobody); the agent's own level
//!   wins; the agent has notifications on (`agent.notifications`).
//! - Channel replies: a `channels-changed` event reads the channel list (local store; a remote server that has
//!   `channel-attention-v1`) and notifies the new settled replies of agents, when the server's level is `all`.
//!
//! Payload: title = the agent's name (`{agent} in {channel}` for a channel's thread), after `{server}: `
//! when the app has more than one server (not for a usage limit, a leftover or a channel reply); the click opens
//! `{ serverId, agentId, threadId, channelId? }` (`notifications:opened-event`).
//!
//! Not here: the OS cannot close a notification or tell when it was clicked ([`Ports::close`] does what it can), so
//! the release of a clicked notification is not seen; the bookkeeping is bounded (50) as in TypeScript.
mod channel_replies;
pub mod content;
pub mod people_messages;
pub mod retained;

use crate::host::AgentHost;
use crate::notification_text::Translator;
use async_trait::async_trait;
use codebot_app_services::{AppServices, RemoteRequestInit};
use codebot_runtime::js_text::{is_js_space, js_trim, js_trim_end};
use content::{Channel, Content, Levels, Preview, agent_id as event_agent_id, needs_user, str_of};
use retained::{Retained, chat_key};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

/// `LOCAL_SERVER_ID`.
pub const LOCAL_SERVER_ID: &str = "local";
/// `ANSWER_LOOKUP_LIMIT`.
const ANSWER_LOOKUP_LIMIT: u32 = 20;
/// `PREVIEW_LIMIT`, `SUMMARY_LIMIT`, `REPLY_READ_LIMIT` of `agent-notifications.ts`.
const PREVIEW_LIMIT: usize = 200;
const SUMMARY_LIMIT: usize = 140;
const REPLY_READ_LIMIT: usize = 2_000;
/// `CHANNEL_READ_GAP_MS`.
const CHANNEL_READ_GAP_MS: u64 = 250;
/// `TEAM_CHANNEL_ATTENTION_CAPABILITY`, `AGENT_HIDDEN_WORK_CAPABILITY`, and the routes (`team-protocol`).
const CHANNEL_ATTENTION: &str = "channel-attention-v1";
const HIDDEN_WORK: &str = "agent-hidden-work";
const AGENTS_ROUTE: &str = "/v1/agents";
const CHANNELS_ROUTE: &str = "/v1/channels";
const HIDDEN_ROUTE: &str = "/v1/hidden-agents";
const GUEST_VIEW: &str = "chat-guest-view-v1";
const GROUP_CHAT: &str = "group-chat-v1";
const ME_ROUTE: &str = "/v1/me";
const DIRECT_THREADS_ROUTE: &str = "/v1/direct/threads";
const PEOPLE_ROUTE: &str = "/v1/team/people";

/// `notificationPreference.get()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Preference {
    pub desktop_notifications: bool,
    pub message_preview: bool,
}

/// One notification to show: its click sends `opened_payload()` to the renderer (when `opens`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    pub title: String,
    pub body: String,
    pub server_id: String,
    pub agent_id: String,
    pub thread_id: Option<String>,
    pub channel_id: Option<String>,
    pub direct_member_id: Option<String>,
    /// False for a leftover reminder: its notification has no click.
    pub opens: bool,
}

impl Reply {
    /// The `NotificationOpenedEvent` of the click.
    pub fn opened_payload(&self) -> Value {
        let mut payload = json!({ "serverId": self.server_id, "agentId": self.agent_id, "threadId": self.thread_id });
        if let Some(channel) = &self.channel_id {
            payload["channelId"] = json!(channel);
        }
        if let Some(member) = &self.direct_member_id {
            payload["directMemberId"] = json!(member);
        }
        payload
    }
}

type Future_<T> = Pin<Box<dyn Future<Output = T>>>;

/// What the app gives the pipeline: its preference, language, focus, and the way to show and close a notification.
#[derive(Clone)]
pub struct Ports {
    pub preference: Arc<dyn Fn() -> Future_<Preference> + Send + Sync>,
    /// The app language preference (`"system"` or a language): `LanguageService`.
    pub language: Arc<dyn Fn() -> String + Send + Sync>,
    /// `appFocused(window)`: a main or chat window has the focus.
    pub app_focused: Arc<dyn Fn() -> bool + Send + Sync>,
    /// Shows a notification and gives its number (for [`Ports::close`]).
    pub show: Arc<dyn Fn(Reply) -> u64 + Send + Sync>,
    /// `closeRetainedNotification`: takes a shown notification away.
    pub close: Arc<dyn Fn(u64) + Send + Sync>,
}

/// What only the local host can read (`getHostService()`).
#[async_trait(?Send)]
pub trait Local {
    /// `channelForThread(threadId)`.
    fn channel_for_thread(&self, thread_id: &str) -> Option<Channel>;
    /// `listChannels()`.
    async fn list_channels(&self) -> Option<Vec<Value>>;
    /// The thread belongs to a chat of people that the person at this app is not in: no notice and no text.
    async fn hidden_chat(&self, _thread_id: &str) -> bool {
        false
    }
    async fn own_ids(&self) -> Vec<String> {
        Vec::new()
    }
    async fn latest_messages(&self, _agent_id: &str) -> Option<Vec<Value>> {
        None
    }
    /// The messages of a thread of the agent (`readAgentTask`): a routine that runs in its own thread answers there.
    async fn task_messages(&self, _agent_id: &str, _task_id: &str) -> Option<Vec<Value>> {
        None
    }
}

struct HostLocal(Arc<AgentHost>);

#[async_trait(?Send)]
impl Local for HostLocal {
    fn channel_for_thread(&self, thread_id: &str) -> Option<Channel> {
        let store = crate::channels::store::store(&self.0);
        let id = store.channel_for_thread(thread_id).ok().flatten()?;
        let name = store.channel(&id).ok()?.get("name")?.as_str()?.to_owned();
        Some(Channel { id, name })
    }

    async fn list_channels(&self) -> Option<Vec<Value>> {
        let ids = crate::identity::reader_ids(&self.0).await.ok()?;
        crate::channels::store::store(&self.0).list_for(&ids, true).ok()
    }

    async fn hidden_chat(&self, thread_id: &str) -> bool {
        crate::channels::people::hidden_from_local(&self.0, thread_id).await
    }

    async fn own_ids(&self) -> Vec<String> {
        crate::identity::reader_ids(&self.0).await.unwrap_or_default()
    }

    async fn latest_messages(&self, agent_id: &str) -> Option<Vec<Value>> {
        let reader = crate::identity::reader_ids(&self.0).await.ok()?.into_iter().next()?;
        let latest = json!({ "type": "latest" });
        let page = crate::reads::read_page_for(&self.0, agent_id, &reader, &latest, i64::from(ANSWER_LOOKUP_LIMIT), &json!({})).ok()?;
        page.get("messages")?.as_array().cloned()
    }

    async fn task_messages(&self, agent_id: &str, task_id: &str) -> Option<Vec<Value>> {
        let task = crate::threads::service::read_task(&self.0, agent_id, task_id).ok()?;
        task.get("messages")?.as_array().cloned()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The kinds of event the pipeline looks at (the rest is dropped before any work).
fn relevant(event: &Value) -> bool {
    matches!(
        str_of(event, "type"),
        Some(
            "prompt"
                | "approval"
                | "browser-takeover-requested"
                | "browser-takeover-resolved"
                | "agent-input-resolved"
                | "turn-completed"
                | "thread-turn-completed"
                | "error"
                | "subagent-failed"
                | "usage-limit-reached"
                | "leftover-reminder"
                | "channels-changed"
        )
    )
}

/// Watches the host's events of the local server and the events of the remote servers (after the listeners, as
/// `forwardAgentEvent`'s `notifyAgentEvent`).
pub fn install(host: &Arc<AgentHost>, ports: Ports) -> Arc<Pipeline> {
    let pipeline = Pipeline::new(ports);
    let closing = Arc::clone(&pipeline);
    host.set_chat_closer(Arc::new(move |server_id, chat| match chat {
        crate::host::NotificationChat::Agent(id) => closing.close_chat(server_id, Some(id), None),
        crate::host::NotificationChat::Channel(id) => closing.close_chat(server_id, None, Some(id)),
    }));
    let local = Arc::clone(&pipeline);
    host.observe_events_after(move |host, event| {
        if !relevant(event) {
            return;
        }
        let (event, pipeline) = (event.clone(), Arc::clone(&local));
        host.spawn(move |host| async move {
            let services = host.services().clone();
            pipeline.dispatch(&services, Some(&HostLocal(host)), LOCAL_SERVER_ID, &event).await;
        });
    });
    // The remote servers: `remoteServers.on("agent", ...)` and `on("receivedRuntimeSnapshot", ...)`.
    let (remote, weak): (_, Weak<AgentHost>) = (Arc::clone(&pipeline), Arc::downgrade(host));
    host.services()
        .server_events()
        .subscribe(move |name, args| {
            let Some(host) = weak.upgrade() else { return };
            let server_id = args.get(0).and_then(Value::as_str).unwrap_or_default().to_owned();
            if server_id == LOCAL_SERVER_ID {
                return;
            }
            match name {
                "agent" => {
                    let Some(event) = args.get(1).filter(|event| relevant(event)).cloned() else { return };
                    let pipeline = Arc::clone(&remote);
                    host.spawn(move |host| async move {
                        let services = host.services().clone();
                        pipeline.dispatch(&services, None, &server_id, &event).await;
                    });
                }
                "receivedRuntimeSnapshot" => {
                    if let Some(snapshot) = args.get(1) {
                        remote.withdraw_settled(&server_id, snapshot);
                    }
                }
                "directMessage" => {
                    let Some(event) = args.get(1).cloned() else { return };
                    let pipeline = Arc::clone(&remote);
                    host.spawn(move |host| async move {
                        let services = host.services().clone();
                        pipeline.direct_message(&services, &server_id, &event).await;
                    });
                }
                _ => {}
            }
        })
        .keep();
    let (direct, weak): (_, Weak<AgentHost>) = (Arc::clone(&pipeline), Arc::downgrade(host));
    host.services()
        .host_events()
        .subscribe(move |name, args| {
            if name != "directMessage" {
                return;
            }
            let (Some(host), Some(event)) = (weak.upgrade(), args.get(0).cloned()) else { return };
            let pipeline = Arc::clone(&direct);
            host.spawn(move |host| async move {
                let services = host.services().clone();
                pipeline.direct_message(&services, LOCAL_SERVER_ID, &event).await;
            });
        })
        .keep();
    pipeline
}

/// The pipeline: the ports and the bookkeeping of what is shown.
pub struct Pipeline {
    ports: Ports,
    state: Mutex<Retained>,
    /// `remoteAgents`: the last agent list of each remote server.
    remote_agents: Mutex<HashMap<String, Vec<Value>>>,
    /// `channelLists`, `channelReads`.
    channel_lists: Mutex<HashMap<String, Vec<Value>>>,
    channel_reads: Mutex<HashMap<String, bool>>,
    own_members: Mutex<HashMap<String, Vec<String>>>,
    held: Mutex<HashMap<String, Instant>>,
    shown_at: Mutex<HashMap<String, Instant>>,
    direct_seen: Mutex<people_messages::Seen>,
    direct_waiting: Mutex<HashMap<String, u64>>,
    focus_wait: Duration,
    burst_window: Duration,
}

impl Pipeline {
    pub fn new(ports: Ports) -> Arc<Self> {
        Self::with_waits(
            ports,
            Duration::from_millis(people_messages::FOCUSED_READ_WAIT_MS),
            Duration::from_millis(people_messages::BURST_WINDOW_MS),
        )
    }

    pub fn with_waits(ports: Ports, focus_wait: Duration, burst_window: Duration) -> Arc<Self> {
        Arc::new(Self {
            ports,
            state: Mutex::default(),
            remote_agents: Mutex::default(),
            channel_lists: Mutex::default(),
            channel_reads: Mutex::default(),
            own_members: Mutex::default(),
            held: Mutex::default(),
            shown_at: Mutex::default(),
            direct_seen: Mutex::default(),
            direct_waiting: Mutex::default(),
            focus_wait,
            burst_window,
        })
    }

    fn translator(&self) -> Translator {
        Translator::for_language(&(self.ports.language)(), "en")
    }

    fn close_all(&self, ids: impl IntoIterator<Item = u64>) {
        for id in ids {
            (self.ports.close)(id);
        }
    }

    /// `closeChatNotifications(serverId, chat)`: the app has come forward to a chat: its notifications go.
    pub fn close_chat(&self, server_id: &str, agent_id: Option<&str>, channel_id: Option<&str>) {
        let focused = (self.ports.app_focused)();
        let ids = lock(&self.state).close_chat(&chat_key(server_id, agent_id, channel_id), focused);
        self.close_all(ids);
    }

    /// `withdrawSettledNotifications(serverId, snapshot)`.
    pub fn withdraw_settled(&self, server_id: &str, snapshot: &Value) {
        let ids = lock(&self.state).withdraw_settled(server_id, snapshot);
        self.close_all(ids);
    }

    /// `appFocused(window)`: a main or chat window of the app has the focus.
    pub fn app_focused(&self) -> bool {
        (self.ports.app_focused)()
    }

    /// `desktopShowsAgentEvent(event, localServer, desktopNotifications, ownerLevels)`: this app shows a desktop
    /// notification for the event of the local server (the focus is not checked).
    pub async fn desktop_shows(&self, services: &AppServices, event: &Value, levels: &Levels) -> bool {
        let enabled = (self.ports.preference)().await.desktop_notifications;
        let Some(server) = self.server(services, LOCAL_SERVER_ID).await else { return false };
        content::event_level(event, &server, enabled, Some(levels), None).is_some()
    }

    pub async fn desktop_shows_people(&self, services: &AppServices) -> bool {
        self.reply_level(services, LOCAL_SERVER_ID).await.is_some_and(|level| level != "nothing")
    }

    /// An event of a server: its notification, the channel list it changed.
    pub async fn dispatch(&self, services: &AppServices, local: Option<&dyn Local>, server_id: &str, event: &Value) {
        self.handle(services, local, server_id, event).await;
        if str_of(event, "type") == Some("channels-changed") {
            self.refresh_channels(services, local, server_id).await;
        }
    }

    async fn server(&self, services: &AppServices, server_id: &str) -> Option<Value> {
        services.servers().list().await.into_iter().find(|server| str_of(server, "id") == Some(server_id))
    }

    async fn server_name(&self, services: &AppServices, server_id: &str) -> Option<String> {
        let servers = services.servers().list().await;
        let others = servers
            .iter()
            .filter(|server| str_of(server, "id") != Some(server_id))
            .any(|server| server.get("hidden").and_then(Value::as_bool) != Some(true));
        let server = servers.iter().find(|server| str_of(server, "id") == Some(server_id))?;
        others.then(|| str_of(server, "name").map(str::trim).filter(|name| !name.is_empty()).map(str::to_owned)).flatten()
    }

    /// `notifyLevel(agentLevels, hiddenAgentIds)`: the focus, the preference and the server, read now.
    async fn level(
        &self,
        services: &AppServices,
        server_id: &str,
        event: &Value,
        levels: Option<&Levels>,
        hidden: Option<&HashSet<String>>,
    ) -> Option<&'static str> {
        if (self.ports.app_focused)() {
            return None;
        }
        let enabled = (self.ports.preference)().await.desktop_notifications;
        let server = self.server(services, server_id).await?;
        content::event_level(event, &server, enabled, levels, hidden)
    }

    /// `notifyAgentEvent(serverId, received)`.
    pub async fn handle(&self, services: &AppServices, local: Option<&dyn Local>, server_id: &str, received: &Value) {
        let kind = str_of(received, "type");
        if kind == Some("leftover-reminder") {
            return self.leftover(services, server_id, received).await;
        }
        if matches!(kind, Some("agent-input-resolved" | "browser-takeover-resolved"))
            && let Some(key) = content::request_key(server_id, received)
        {
            let id = lock(&self.state).withdraw_request(&key);
            self.close_all(id);
        }
        let (event, routine_task) = if kind == Some("thread-turn-completed") {
            if received.get("routine").and_then(Value::as_bool) != Some(true) {
                return;
            }
            let Some(turn) = received.get("turn") else { return };
            (turn, str_of(received, "taskId"))
        } else {
            (received, None)
        };
        // `teammateTurnCompleted(received)`: only a bare event can be one.
        if kind == Some("turn-completed") && str_of(received, "status") == Some("completed") && str_of(received, "origin") == Some("agent") {
            return;
        }
        let event_kind = str_of(event, "type");
        if !content::can_notify(event) && !matches!(event_kind, Some("usage-limit-reached" | "subagent-failed")) {
            return;
        }
        if server_id == LOCAL_SERVER_ID
            && let (Some(local), Some(thread)) = (local, content::request_thread(event))
            && local.hidden_chat(thread).await
        {
            return;
        }
        let usage = event_kind == Some("usage-limit-reached");
        let most_open: Option<Levels> =
            (!usage).then(|| event_agent_id(event)).flatten().map(|agent| Levels::from([(agent.to_owned(), "all".to_owned())]));
        if self.level(services, server_id, event, most_open.as_ref(), None).await.is_none() {
            return;
        }
        match content::request_key(server_id, event) {
            None => self.show_agent(services, local, server_id, event, None, routine_task).await,
            Some(key) => {
                lock(&self.state).begin_request(&key);
                self.show_agent(services, local, server_id, event, Some(&key), None).await;
                lock(&self.state).finish_request(&key);
            }
        }
    }

    async fn show_agent(
        &self,
        services: &AppServices,
        local: Option<&dyn Local>,
        server_id: &str,
        event: &Value,
        request_key: Option<&str>,
        routine_task: Option<&str>,
    ) {
        let t = self.translator();
        let preview = (self.ports.preference)().await.message_preview;
        let usage = str_of(event, "type") == Some("usage-limit-reached");
        let finished = str_of(event, "type") == Some("turn-completed") && str_of(event, "status") == Some("completed");
        let answer = match (preview && finished, str_of(event, "agentId")) {
            (true, Some(agent)) => {
                let turn = str_of(event, "turnId").unwrap_or_default();
                let messages = match (local.filter(|_| server_id == LOCAL_SERVER_ID), routine_task) {
                    (Some(local), Some(task)) => local.task_messages(agent, task).await,
                    (Some(local), None) => local.latest_messages(agent).await,
                    (None, _) => None,
                };
                match messages {
                    Some(messages) => answer_of(&messages, turn),
                    None => turn_answer(services, server_id, agent, turn).await,
                }
            }
            _ => None,
        };
        let agents = self.agents(services, server_id).await;
        let channel = self.event_channel(services, local, server_id, event).await;
        let levels = self.agent_levels(services, server_id).await;
        let open = self.level(services, server_id, event, Some(&levels), None).await;
        let level = if open == Some("all") && !usage && !needs_user(event) {
            let hidden = self.hidden_agents(services, server_id).await;
            self.level(services, server_id, event, Some(&levels), Some(&hidden)).await
        } else {
            open
        };
        let preview_now = preview && (self.ports.preference)().await.message_preview;
        let shown: Option<Content> = level.and_then(|level| {
            if usage {
                content::for_usage_limit(event, &agents, &t, &now(), level)
            } else {
                let preview = preview_now.then_some(Preview { reply: answer });
                content::for_agent_event(event, &agents, &t, level, preview.as_ref(), channel.as_ref())
            }
        });
        let Some(shown) = shown else { return };
        let title = if !usage {
            match self.server_name(services, server_id).await {
                Some(name) => t.t("notification.onServer", &[("server", name.into()), ("title", (&shown.title).into())]),
                None => shown.title.clone(),
            }
        } else {
            shown.title.clone()
        };
        if request_key.is_some_and(|key| !lock(&self.state).has_request(key)) {
            return;
        }
        let reply = Reply {
            title,
            body: shown.body.clone(),
            server_id: server_id.to_owned(),
            agent_id: shown.agent_id.clone(),
            thread_id: shown.thread_id.clone(),
            channel_id: shown.channel_id.clone(),
            direct_member_id: None,
            opens: true,
        };
        let id = (self.ports.show)(reply);
        let own_thread =
            agents.iter().find(|agent| str_of(agent, "id") == Some(shown.agent_id.as_str())).and_then(|agent| str_of(agent, "threadId"));
        let mut state = lock(&self.state);
        let previous = match request_key {
            Some(key) => state.attach_request(key, id),
            None => {
                state.retain(id);
                None
            }
        };
        if shown.channel_id.is_some() {
            state.track_chat(&chat_key(server_id, None, shown.channel_id.as_deref()), id);
        } else if routine_task.is_none() && own_thread.is_none_or(|own| Some(own) == shown.thread_id.as_deref()) {
            state.track_chat(&chat_key(server_id, Some(&shown.agent_id), None), id);
        }
        drop(state);
        self.close_all(previous);
    }

    /// `notifyLeftover(serverId, event)`: no click, no bookkeeping but the retained set.
    async fn leftover(&self, services: &AppServices, server_id: &str, event: &Value) {
        let enabled = (self.ports.preference)().await.desktop_notifications;
        let Some(server) = self.server(services, server_id).await else { return };
        let level = str_of(&server, "notificationLevel").unwrap_or("nothing");
        if !enabled || server.get("notificationsMuted").and_then(Value::as_bool) == Some(true) || level == "nothing" {
            return;
        }
        let (title, body) = content::for_leftover(event, &self.translator(), &now());
        let id = (self.ports.show)(Reply {
            title,
            body,
            server_id: server_id.to_owned(),
            agent_id: String::new(),
            thread_id: None,
            channel_id: None,
            direct_member_id: None,
            opens: false,
        });
        lock(&self.state).retain(id);
    }

    /// `notificationAgents(serverId)`.
    async fn agents(&self, services: &AppServices, server_id: &str) -> Vec<Value> {
        if server_id == LOCAL_SERVER_ID {
            return services.agents().list_agents().await.unwrap_or_default();
        }
        match services.servers().request(server_id, AGENTS_ROUTE, RemoteRequestInit::default()).await {
            Ok(list) => {
                let agents = list_of(&list, "agents");
                lock(&self.remote_agents).insert(server_id.to_owned(), agents.clone());
                agents
            }
            Err(_) => lock(&self.remote_agents).get(server_id).cloned().unwrap_or_default(),
        }
    }

    /// `agentNotificationLevels(serverId)`.
    async fn agent_levels(&self, services: &AppServices, server_id: &str) -> Levels {
        let snapshot = services.servers().notification_levels(server_id).await.unwrap_or(Value::Null);
        snapshot
            .get("agents")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|row| Some((row.get("agentId")?.as_str()?.to_owned(), row.get("level")?.as_str()?.to_owned())))
            .collect()
    }

    /// `userHiddenAgentIds(serverId)`.
    async fn hidden_agents(&self, services: &AppServices, server_id: &str) -> HashSet<String> {
        let snapshot = if server_id == LOCAL_SERVER_ID {
            services.agents().list_hidden_agents().await.unwrap_or(Value::Null)
        } else if services.servers().supports_capability(server_id, HIDDEN_WORK).await {
            services.servers().request(server_id, HIDDEN_ROUTE, RemoteRequestInit::post(json!({}))).await.unwrap_or(Value::Null)
        } else {
            Value::Null
        };
        snapshot
            .get("agents")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|row| row.get("agentId")?.as_str().map(str::to_owned))
            .collect()
    }

    /// `eventChannel(serverId, event)`.
    async fn event_channel(&self, services: &AppServices, local: Option<&dyn Local>, server_id: &str, event: &Value) -> Option<Channel> {
        let thread = content::request_thread(event)?;
        if server_id == LOCAL_SERVER_ID {
            return local?.channel_for_thread(thread);
        }
        let cached = lock(&self.channel_lists).get(server_id).and_then(|list| channel_replies::channel_for_thread(list, thread));
        if cached.is_some() {
            return cached;
        }
        let channels = self.read_channels(services, local, server_id).await?;
        channel_replies::channel_for_thread(&channels, thread)
    }

    /// `readChannels(serverId)`.
    async fn read_channels(&self, services: &AppServices, local: Option<&dyn Local>, server_id: &str) -> Option<Vec<Value>> {
        if server_id == LOCAL_SERVER_ID {
            return local?.list_channels().await;
        }
        if !services.servers().supports_capability(server_id, CHANNEL_ATTENTION).await
            && !services.servers().supports_capability(server_id, GUEST_VIEW).await
            && !services.servers().supports_capability(server_id, GROUP_CHAT).await
        {
            return None;
        }
        let list = services.servers().request(server_id, CHANNELS_ROUTE, RemoteRequestInit::default()).await.ok()?;
        Some(list_of(&list, "channels"))
    }

    /// `replyLevel(serverId)`: the server's level when desktop notifications are on and it is not muted.
    async fn reply_level(&self, services: &AppServices, server_id: &str) -> Option<String> {
        let enabled = (self.ports.preference)().await.desktop_notifications;
        let server = self.server(services, server_id).await?;
        if !enabled || server.get("notificationsMuted").and_then(Value::as_bool) == Some(true) {
            return None;
        }
        Some(str_of(&server, "notificationLevel").unwrap_or("nothing").to_owned())
    }

    /// `refreshChannels(serverId)`: reads the list again, one read at a time, 250 ms apart.
    pub async fn refresh_channels(&self, services: &AppServices, local: Option<&dyn Local>, server_id: &str) {
        if matches!(self.reply_level(services, server_id).await.as_deref(), None | Some("nothing")) {
            lock(&self.channel_lists).remove(server_id);
            return;
        }
        {
            let mut reads = lock(&self.channel_reads);
            if let Some(again) = reads.get_mut(server_id) {
                *again = true;
                return;
            }
            reads.insert(server_id.to_owned(), false);
        }
        loop {
            lock(&self.channel_reads).insert(server_id.to_owned(), false);
            let started = std::time::Instant::now();
            let hold = match self.read_channels(services, local, server_id).await {
                Some(next) => self.notify_channel_changes(services, local, server_id, next).await,
                None => None,
            };
            if let Some(hold) = hold {
                tokio::time::sleep(hold).await;
                lock(&self.channel_reads).insert(server_id.to_owned(), true);
            }
            let again = lock(&self.channel_reads).get(server_id).copied().unwrap_or(false);
            let gap = std::time::Duration::from_millis(CHANNEL_READ_GAP_MS).saturating_sub(started.elapsed());
            if again && !gap.is_zero() {
                tokio::time::sleep(gap).await;
            }
            if !lock(&self.channel_reads).get(server_id).copied().unwrap_or(false) {
                break;
            }
        }
        lock(&self.channel_reads).remove(server_id);
    }

    async fn notify_channel_changes(
        &self,
        services: &AppServices,
        local: Option<&dyn Local>,
        server_id: &str,
        next: Vec<Value>,
    ) -> Option<Duration> {
        let previous = lock(&self.channel_lists).insert(server_id.to_owned(), next.clone())?;
        self.notify_channel_replies(services, server_id, &previous, &next).await;
        self.notify_people_messages(services, local, server_id, &previous, &next).await
    }

    /// `notifyChannelReplies(serverId, next)`.
    async fn notify_channel_replies(&self, services: &AppServices, server_id: &str, previous: &[Value], next: &[Value]) {
        let level = || async {
            if (self.ports.app_focused)() { None } else { self.reply_level(services, server_id).await }
        };
        if level().await.as_deref() != Some("all") || channel_replies::new_replies(Some(previous), next).is_empty() {
            return;
        }
        let agents = self.agents(services, server_id).await;
        let levels = self.agent_levels(services, server_id).await;
        let Some(current) = level().await else { return };
        let preview = (self.ports.preference)().await.message_preview;
        let redact = |text: &str| codebot_runtime::redaction::redact_text(text);
        let replies = channel_replies::notifications(
            Some(previous),
            next,
            &agents,
            &self.translator(),
            &current,
            &levels,
            preview.then_some(&redact as &dyn Fn(&str) -> String),
        );
        for reply in replies {
            let id = (self.ports.show)(Reply {
                title: reply.title,
                body: reply.body,
                server_id: server_id.to_owned(),
                agent_id: reply.agent_id,
                thread_id: None,
                channel_id: Some(reply.channel_id.clone()),
                direct_member_id: None,
                opens: true,
            });
            let mut state = lock(&self.state);
            let previous = state.replace_channel(&format!("{server_id}\n{}", reply.channel_id), id);
            state.track_chat(&chat_key(server_id, None, Some(&reply.channel_id)), id);
            drop(state);
            self.close_all(previous);
        }
    }

    async fn own_ids(&self, services: &AppServices, local: Option<&dyn Local>, server_id: &str) -> Option<Vec<String>> {
        if server_id == LOCAL_SERVER_ID {
            let ids = local?.own_ids().await;
            return (!ids.is_empty()).then_some(ids);
        }
        if let Some(known) = lock(&self.own_members).get(server_id).cloned() {
            return Some(known);
        }
        let me = services.servers().request(server_id, ME_ROUTE, RemoteRequestInit::default()).await.ok()?;
        let id = str_of(&me, "id").or_else(|| me.get("member").and_then(|member| str_of(member, "id")))?.to_owned();
        lock(&self.own_members).insert(server_id.to_owned(), vec![id.clone()]);
        Some(vec![id])
    }

    fn wait_for(&self, key: &str) -> Option<Duration> {
        let now = Instant::now();
        let first_seen = *lock(&self.held).entry(key.to_owned()).or_insert(now);
        let mut ready = if (self.ports.app_focused)() { first_seen + self.focus_wait } else { first_seen };
        if let Some(shown) = lock(&self.shown_at).get(key) {
            ready = ready.max(*shown + self.burst_window);
        }
        if ready > now {
            return Some(ready - now);
        }
        lock(&self.held).remove(key);
        None
    }

    fn keep_earlier(&self, server_id: &str, channel_id: &str, previous: &[Value]) {
        let Some(earlier) = previous.iter().find(|channel| str_of(channel, "id") == Some(channel_id)) else { return };
        let mut lists = lock(&self.channel_lists);
        let Some(list) = lists.get_mut(server_id) else { return };
        if let Some(slot) = list.iter_mut().find(|channel| str_of(channel, "id") == Some(channel_id)) {
            *slot = earlier.clone();
        }
    }

    async fn notify_people_messages(
        &self,
        services: &AppServices,
        local: Option<&dyn Local>,
        server_id: &str,
        previous: &[Value],
        next: &[Value],
    ) -> Option<Duration> {
        let own = self.own_ids(services, local, server_id).await;
        let messages = people_messages::new_messages(Some(previous), next, own.as_deref());
        {
            let prefix = format!("{server_id}\nchannel:");
            let new: HashSet<String> = messages.iter().map(|message| chat_key(server_id, None, Some(&message.channel_id))).collect();
            lock(&self.held).retain(|key, _| !key.starts_with(&prefix) || new.contains(key));
        }
        if messages.is_empty() {
            return None;
        }
        let level = self.reply_level(services, server_id).await;
        let levels = self.agent_levels(services, server_id).await;
        let preview = (self.ports.preference)().await.message_preview;
        let t = self.translator();
        let redact = |text: &str| codebot_runtime::redaction::redact_text(text);
        let mut hold: Option<Duration> = None;
        for message in messages {
            let key = chat_key(server_id, None, Some(&message.channel_id));
            if !people_messages::chat_notifies(level.as_deref(), &levels, &message.channel_id, message.mentioned) {
                lock(&self.held).remove(&key);
                continue;
            }
            if let Some(wait) = self.wait_for(&key) {
                self.keep_earlier(server_id, &message.channel_id, previous);
                hold = Some(hold.map_or(wait, |earlier| earlier.min(wait)));
                continue;
            }
            let id = (self.ports.show)(Reply {
                title: people_messages::chat_title(&t, &redact(&message.sender), &redact(&message.channel_name)),
                body: people_messages::body(&t, &message.text, message.count, preview.then_some(&redact as &dyn Fn(&str) -> String)),
                server_id: server_id.to_owned(),
                agent_id: message.channel_id.clone(),
                thread_id: None,
                channel_id: Some(message.channel_id.clone()),
                direct_member_id: None,
                opens: true,
            });
            lock(&self.shown_at).insert(key.clone(), Instant::now());
            let mut state = lock(&self.state);
            let earlier = state.replace_channel(&format!("{server_id}\n{}", message.channel_id), id);
            state.track_chat(&key, id);
            drop(state);
            self.close_all(earlier);
        }
        hold
    }

    async fn direct_threads(&self, services: &AppServices, server_id: &str) -> Vec<Value> {
        let threads = if server_id == LOCAL_SERVER_ID {
            services.host().list_direct_threads().await.ok()
        } else {
            services.servers().request(server_id, DIRECT_THREADS_ROUTE, RemoteRequestInit::default()).await.ok()
        };
        threads.map(|threads| list_of(&threads, "threads")).unwrap_or_default()
    }

    async fn person_name(&self, services: &AppServices, server_id: &str, member_id: &str) -> String {
        let name_of = |person: &Value| {
            str_of(person, "name").map(str::trim).filter(|name| !name.is_empty()).or_else(|| str_of(person, "username")).map(str::to_owned)
        };
        if server_id == LOCAL_SERVER_ID {
            let members = services.host().team_members().await;
            return members.iter().find(|member| str_of(member, "id") == Some(member_id)).and_then(name_of).unwrap_or_default();
        }
        let people = services.servers().request(server_id, PEOPLE_ROUTE, RemoteRequestInit::post(json!({}))).await.unwrap_or(Value::Null);
        list_of(&people, "people")
            .iter()
            .find(|person| str_of(person, "memberId").or_else(|| str_of(person, "id")) == Some(member_id))
            .and_then(name_of)
            .unwrap_or_default()
    }

    pub async fn direct_message(&self, services: &AppServices, server_id: &str, event: &Value) {
        let Some(message) = event.get("message") else { return };
        let (Some(id), Some(sender), Some(thread_id)) =
            (str_of(message, "id"), str_of(message, "senderMemberId"), str_of(message, "threadId"))
        else {
            return;
        };
        if !lock(&self.direct_seen).first_time(&format!("{server_id}\n{id}")) {
            return;
        }
        if people_messages::old_message(str_of(message, "createdAt"), jiff::Timestamp::now().as_millisecond()) {
            return;
        }
        let chat = format!("direct:{sender}");
        let key = chat_key(server_id, Some(&chat), None);
        {
            let mut waiting = lock(&self.direct_waiting);
            if let Some(count) = waiting.get_mut(&key) {
                *count += 1;
                return;
            }
            waiting.insert(key.clone(), 1);
        }
        while let Some(wait) = self.wait_for(&key) {
            tokio::time::sleep(wait).await;
        }
        let count = lock(&self.direct_waiting).remove(&key).unwrap_or(1);
        let level = self.reply_level(services, server_id).await;
        let levels = self.agent_levels(services, server_id).await;
        if !people_messages::chat_notifies(level.as_deref(), &levels, sender, false) {
            return;
        }
        let threads = self.direct_threads(services, server_id).await;
        let Some(thread) = threads.iter().find(|thread| str_of(thread, "threadId") == Some(thread_id)) else { return };
        let unread = thread.get("unreadCount").and_then(Value::as_f64).unwrap_or(0.0);
        if str_of(thread, "otherMemberId") != Some(sender) || unread <= 0.0 {
            return;
        }
        let newest = thread.get("lastMessage").filter(|last| str_of(last, "senderMemberId") == Some(sender)).unwrap_or(message);
        let t = self.translator();
        let preview = (self.ports.preference)().await.message_preview;
        let redact = |text: &str| codebot_runtime::redaction::redact_text(text);
        let name = redact(&self.person_name(services, server_id, sender).await);
        let title = people_messages::direct_title(&t, name.trim());
        let title = match self.server_name(services, server_id).await {
            Some(server) => t.t("notification.onServer", &[("server", server.into()), ("title", title.into())]),
            None => title,
        };
        let body = people_messages::body(
            &t,
            str_of(newest, "text").unwrap_or_default(),
            count.min(unread as u64).max(1),
            preview.then_some(&redact as &dyn Fn(&str) -> String),
        );
        let id = (self.ports.show)(Reply {
            title,
            body,
            server_id: server_id.to_owned(),
            agent_id: sender.to_owned(),
            thread_id: None,
            channel_id: None,
            direct_member_id: Some(sender.to_owned()),
            opens: true,
        });
        lock(&self.shown_at).insert(key.clone(), Instant::now());
        let mut state = lock(&self.state);
        state.retain(id);
        state.track_chat(&key, id);
    }
}

fn now() -> jiff::civil::DateTime {
    jiff::tz::TimeZone::system().to_datetime(jiff::Timestamp::now())
}

/// A list the remote server answered: the array, or the array of `key`.
fn list_of(value: &Value, key: &str) -> Vec<Value> {
    value.as_array().or_else(|| value.get(key).and_then(Value::as_array)).cloned().unwrap_or_default()
}

/// `redact(reply).slice(0, REPLY_READ_LIMIT)`.
fn redact_slice(reply: &str) -> String {
    slice_units(&codebot_runtime::redaction::redact_text(reply), REPLY_READ_LIMIT)
}

/// `turnAnswer` / `routineTurnAnswer`: the newest answer of the turn, unless it is the "no update" marker.
async fn turn_answer(services: &AppServices, server_id: &str, agent_id: &str, turn_id: &str) -> Option<String> {
    let page = services
        .servers()
        .read_agent_conversation_page(agent_id, json!({ "type": "latest" }), ANSWER_LOOKUP_LIMIT, server_id)
        .await
        .ok()?;
    let messages = page.get("messages")?.as_array()?;
    let answer = latest_turn_answer(messages, turn_id)?;
    (!codebot_runtime::quiet_runs::is_no_update_answer(&answer)).then_some(answer)
}

fn answer_of(messages: &[Value], turn_id: &str) -> Option<String> {
    let answer = latest_turn_answer(messages, turn_id)?;
    (!codebot_runtime::quiet_runs::is_no_update_answer(&answer)).then_some(answer)
}

/// `latestTurnAnswer(messages, turnId)?.text`.
pub(crate) fn latest_turn_answer(messages: &[Value], turn_id: &str) -> Option<String> {
    messages.iter().rev().find_map(|message| {
        let field = |name: &str| message.get(name).and_then(Value::as_str);
        let text = field("text").unwrap_or_default();
        let answer = field("turnId") == Some(turn_id)
            && field("author") == Some("assistant")
            && !matches!(field("itemType"), Some("commentary" | "question_prompt" | "plan" | "subagents" | "routine_quiet_answer"))
            && !js_trim(text).is_empty();
        answer.then(|| text.to_owned())
    })
}

// ---------------------------------------------------------------------------------------------------------------
// `plainPreview(text)`: `previewText(markdownPreviewText(messageSummary(text, 140)))`.
// ---------------------------------------------------------------------------------------------------------------

/// `plainPreview`.
pub fn plain_preview(text: &str) -> Option<String> {
    preview_text(&crate::channels::markdown::preview_text_safe(&message_summary(text, SUMMARY_LIMIT)))
}

/// `previewText(text)`: whitespace runs become one space, at most 200 characters.
fn preview_text(text: &str) -> Option<String> {
    let mut collapsed = String::with_capacity(text.len());
    let mut in_space = false;
    for c in text.chars() {
        if is_js_space(c) {
            if !in_space {
                collapsed.push(' ');
            }
            in_space = true;
        } else {
            collapsed.push(c);
            in_space = false;
        }
    }
    let trimmed = js_trim(&collapsed);
    let characters: Vec<char> = trimmed.chars().collect();
    if characters.is_empty() {
        return None;
    }
    if characters.len() <= PREVIEW_LIMIT {
        return Some(characters.into_iter().collect());
    }
    let cut: String = characters[..PREVIEW_LIMIT - 1].iter().collect();
    Some(format!("{}…", js_trim_end(&cut)))
}

/// `text.slice(0, units)` in UTF-16 units (a split surrogate pair is dropped).
fn slice_units(text: &str, units: usize) -> String {
    let mut used = 0;
    let mut out = String::new();
    for c in text.chars() {
        used += c.len_utf16();
        if used > units {
            break;
        }
        out.push(c);
    }
    out
}

mod summary {
    //! `messageSummary(text, limit)` of `packages/team-client/src/message-summary.ts` (and `hideRedactionMarks`).
    use fancy_regex::Regex;
    use std::sync::LazyLock;

    fn re(source: &str) -> Regex {
        Regex::new(source).unwrap_or_else(|error| panic!("the regex {source:?}: {error}"))
    }

    pub const HIDDEN: &str = "•••";
    // JS `\w` with the `u` flag is ASCII only.
    const NOT_TOOL_BEFORE: &str = r"(?<![A-Za-z0-9_./:@-])";
    const NOT_TOOL_AFTER: &str = r"(?![A-Za-z0-9_/@-])";
    pub static REDACTION_MARK: LazyLock<Regex> = LazyLock::new(|| re(r"\[redacted(?:-[a-z]+)?\]"));
    pub static HEADER_LINE: LazyLock<Regex> = LazyLock::new(|| {
        re(r"^\s*(?:(?:[A-Z][A-Za-z0-9]*-)+[A-Z][A-Za-z0-9]*:(?:\s|$)|[A-Z][A-Za-z]*:\s*(?:<[^<>\s]*(?:@|•••)[^<>\s]*>[\s,]*)+$)")
    });
    pub static INLINE_HEADER: LazyLock<Regex> =
        LazyLock::new(|| re(r"(?<![A-Za-z0-9_])(?:[A-Z][A-Za-z0-9]*-)+[A-Z][A-Za-z0-9]*:\s*<[^<>\n]*>"));
    pub static DOTTED_TOOL: LazyLock<Regex> =
        LazyLock::new(|| re(&format!(r"{NOT_TOOL_BEFORE}(?:[a-z][a-z0-9]*\.)+([a-z0-9]+(?:_[a-z0-9]+)+){NOT_TOOL_AFTER}")));
    pub static MCP_TOOL: LazyLock<Regex> = LazyLock::new(|| {
        re(&format!(r"{NOT_TOOL_BEFORE}mcp__[a-z0-9_-]*__([a-z0-9-]+(?:_[a-z0-9-]+)*){NOT_TOOL_AFTER}"))
    });
    pub static TOOL_ONLY: LazyLock<Regex> = LazyLock::new(|| {
        re(
            r"^(?:(?:[a-z][a-z0-9]*\.)+([a-z0-9]+(?:_[a-z0-9]+)+)|mcp__[a-z0-9_-]*__([a-z0-9-]+(?:_[a-z0-9-]+)*))$"
        )
    });
    pub static FENCE: LazyLock<Regex> = LazyLock::new(|| re(r"^\s{0,3}(`{3,}(?!.*`)|~{3,})"));
    pub static HEADING: LazyLock<Regex> = LazyLock::new(|| re(r"^\s{0,3}#{1,6}(?:\s+(.*?))?(?:\s+#+)?\s*$"));
    pub static RULE: LazyLock<Regex> = LazyLock::new(|| re(r"^\s{0,3}(?:[-*_]\s*){3,}$"));
    pub static SETEXT_UNDERLINE: LazyLock<Regex> = LazyLock::new(|| re(r"^\s{0,3}(?:=+|-+)\s*$"));
    pub static LIST_ITEM: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*(?:[-*+]|\d{1,9}[.)])\s+"));
    pub static CODE_SPAN: LazyLock<Regex> = LazyLock::new(|| re(r"`([^`\n]+)`"));
    pub static SENTENCE_END: LazyLock<Regex> = LazyLock::new(|| re(r#"[.!?…]+["'”’)\]]*(?=\s)|[。！？]+"#));
    pub static ABBREVIATION: LazyLock<Regex> =
        LazyLock::new(|| re(r"(?i)(?:^|[\s(])(?:e\.g|i\.e|vs|cf|approx|Mr|Mrs|Ms|Dr|St|No)\.$"));
    pub static CJK_STOP: LazyLock<Regex> = LazyLock::new(|| re(r"[。！？]$"));
    // `cleanAgentMessageText`: the internal citation marks of the Codex provider.
    pub static COMPLETE_CITATION: LazyLock<Regex> =
        LazyLock::new(|| re("\u{e200}cite(?:\u{e202}[^\u{e201}]*)?\u{e201}"));
    pub static STREAMING_CITATION: LazyLock<Regex> =
        LazyLock::new(|| re("\u{e200}(?:c(?:i(?:t(?:e(?:\u{e202}[^\u{e201}]*)?)?)?)?)?$"));

    struct Part {
        text: String,
        item: bool,
        block_start: bool,
    }

    fn matches(regex: &Regex, text: &str) -> bool {
        regex.is_match(text).unwrap_or(false)
    }

    /// `cleanAgentMessageText`: the Codex file citations (`:codex-file-citation{...}`) are not rewritten into links
    /// here; a message that has one keeps it (the preview then shows the mark, as the markdown text would).
    pub(super) fn clean(text: &str) -> String {
        if !text.contains('\u{e200}') {
            return text.to_owned();
        }
        let once = COMPLETE_CITATION.replace_all(text, "").into_owned();
        STREAMING_CITATION.replace_all(&once, "").into_owned()
    }

    pub fn hide_redaction_marks(text: &str) -> String {
        REDACTION_MARK.replace_all(text, HIDDEN).into_owned()
    }

    fn tool_words(code: &str) -> Option<String> {
        let found = TOOL_ONLY.captures(code).ok().flatten()?;
        let name = found.get(1).or_else(|| found.get(2))?.as_str();
        (!name.is_empty()).then(|| name.replace('_', " "))
    }

    fn readable(text: &str) -> String {
        let text = INLINE_HEADER.replace_all(text, "").replace(&format!("<{HIDDEN}>"), HIDDEN);
        let text = CODE_SPAN
            .replace_all(&text, |found: &fancy_regex::Captures<'_>| {
                tool_words(found[1].trim()).unwrap_or_else(|| found[0].to_owned())
            })
            .into_owned();
        let text = DOTTED_TOOL.replace_all(&text, |found: &fancy_regex::Captures<'_>| found[1].replace('_', " "));
        MCP_TOOL.replace_all(&text, |found: &fancy_regex::Captures<'_>| found[1].replace('_', " ")).into_owned()
    }

    fn message_parts(text: &str) -> Vec<Part> {
        let mut parts: Vec<Part> = Vec::new();
        let mut headings: Vec<String> = Vec::new();
        let mut code: Vec<String> = Vec::new();
        let mut fence: Option<String> = None;
        let mut paragraph: Vec<String> = Vec::new();
        let mut block_start = true;
        let end_paragraph = |parts: &mut Vec<Part>, paragraph: &mut Vec<String>, block_start: &mut bool| {
            if !paragraph.is_empty() {
                parts.push(Part { text: paragraph.join(" "), item: false, block_start: *block_start });
                *block_start = false;
            }
            paragraph.clear();
        };
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        for line in normalized.split('\n') {
            if let Some(open) = &fence {
                if line.trim().starts_with(open.as_str()) {
                    fence = None;
                } else if !line.trim().is_empty() {
                    code.push(line.trim().to_owned());
                }
                continue;
            }
            if let Some(opening) = FENCE.captures(line).ok().flatten().and_then(|found| found.get(1)) {
                end_paragraph(&mut parts, &mut paragraph, &mut block_start);
                block_start = true;
                fence = Some(opening.as_str().to_owned());
                continue;
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                end_paragraph(&mut parts, &mut paragraph, &mut block_start);
                block_start = true;
                continue;
            }
            if matches(&SETEXT_UNDERLINE, line) && paragraph.len() == 1 {
                headings.push(paragraph[0].clone());
                paragraph.clear();
                end_paragraph(&mut parts, &mut paragraph, &mut block_start);
                block_start = true;
                continue;
            }
            let heading = HEADING.captures(line).ok().flatten();
            if heading.is_some() || matches(&RULE, line) || trimmed.starts_with('|') {
                if let Some(title) = heading.as_ref().and_then(|found| found.get(1)).filter(|title| !title.as_str().is_empty()) {
                    headings.push(title.as_str().to_owned());
                }
                end_paragraph(&mut parts, &mut paragraph, &mut block_start);
                block_start = true;
                continue;
            }
            if matches(&HEADER_LINE, line) {
                continue;
            }
            if matches(&LIST_ITEM, line) {
                end_paragraph(&mut parts, &mut paragraph, &mut block_start);
                parts.push(Part { text: trimmed.to_owned(), item: true, block_start });
                block_start = false;
                continue;
            }
            if paragraph.is_empty()
                && !block_start
                && line.starts_with(char::is_whitespace)
                && let Some(last) = parts.last_mut().filter(|last| last.item)
            {
                last.text = format!("{} {}", last.text, trimmed);
                continue;
            }
            paragraph.push(trimmed.to_owned());
        }
        end_paragraph(&mut parts, &mut paragraph, &mut block_start);
        if !parts.is_empty() {
            return parts;
        }
        if !headings.is_empty() {
            return vec![Part { text: headings.join(". "), item: false, block_start: true }];
        }
        match code.first() {
            Some(first) => vec![Part { text: format!("`{}`", first.replace('`', "")), item: false, block_start: true }],
            None => Vec::new(),
        }
    }

    fn sentences(text: &str) -> Vec<String> {
        let mut result = Vec::new();
        let mut start = 0;
        for found in SENTENCE_END.find_iter(text).flatten() {
            let end = found.end();
            if text[..end].matches('`').count() % 2 == 1 {
                continue;
            }
            let first = text[found.start()..].chars().next().map_or(0, char::len_utf8);
            if matches(&ABBREVIATION, &text[start..found.start() + first]) {
                continue;
            }
            let sentence = text[start..end].trim();
            if !sentence.is_empty() {
                result.push(sentence.to_owned());
            }
            start = end;
        }
        let rest = text[start..].trim();
        if !rest.is_empty() {
            result.push(rest.to_owned());
        }
        result
    }

    /// `messageSummary(text, limit)`.
    pub fn message_summary(text: &str, limit: usize) -> String {
        let source = hide_redaction_marks(&super::slice_units(&clean(text), 2_000));
        let half = limit as f64 / 2.0;
        let mut summary = String::new();
        let mut length = 0usize;
        for (index, part) in message_parts(&source).iter().enumerate() {
            if index > 0 && part.block_start && length as f64 >= half {
                break;
            }
            let text = readable(&part.text);
            let pieces = if part.item { vec![text] } else { sentences(&text) };
            for (piece_index, piece) in pieces.iter().enumerate() {
                let size = piece.chars().count();
                if length as f64 >= half && (length + 1 + size) as f64 > limit as f64 {
                    return summary;
                }
                let separator = if length == 0 {
                    ""
                } else if piece_index > 0 {
                    if matches(&CJK_STOP, &summary) { "" } else { " " }
                } else if part.item {
                    "\n"
                } else if part.block_start {
                    "\n\n"
                } else {
                    " "
                };
                summary.push_str(separator);
                summary.push_str(piece);
                length += size + separator.len();
                if length > limit {
                    return summary;
                }
            }
        }
        summary
    }
}

use summary::message_summary;
pub(crate) use summary::{hide_redaction_marks, message_summary as summary_of};

/// `cleanAgentMessageText(text)`: the internal citation marks go (the Codex file citations stay, see `summary`).
pub(crate) fn clean_agent_message_text(text: &str) -> String {
    summary::clean(text)
}

#[cfg(test)]
mod tests;
