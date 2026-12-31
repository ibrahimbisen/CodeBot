//! `remote-server-event-refresh.ts`: the agent events of a joined host. Some events are only a sign that something
//! changed (`conversation-invalidated`, `queue-invalidated`, a turn when the host keeps agent waits): the manager reads
//! the new state from the host and sends that. Other events are kept (the roster, the colors, the browser state, the
//! status with its model sources, the runtime snapshot with its usage limits) so that a later event can be sent whole.
//!
//! Every event goes on the remote servers hub as `agent` (`[serverId, event]`, or `[serverId, event, true]` for an
//! event that waited for the first agent state).
//!
//! The answers of the host are used as the team codec decodes them (the HTTP codec checks the wire shapes); the extra
//! checks of the TypeScript payload decoders (`decodeAgentSummaries`, `decodeQueueSnapshot`, ...) are not repeated.
use crate::error::Outcome;
use crate::http;
use crate::manager::{Inner, RequestInit, lock};
use crate::urls;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

const FALLBACK_CONVERSATION_LIMIT: i64 = 1;
/// The agents whose conversation and queue `refresh_agent_state` reads at the same time.
const AGENT_STATE_READS_AT_ONCE: usize = 4;
const INVALIDATED_CONVERSATION_LIMIT: i64 = 50;
/// `CONVERSATION_SNAPSHOT_MESSAGE_LIMIT`: a window takes a snapshot with fewer messages as the whole chat, unless it has
/// `hasOlder`.
const CONVERSATION_MESSAGE_LIMIT: usize = 100;
/// A host leaves the oldest messages out of a snapshot above 4 MiB, and the wire event does not say so. A snapshot with
/// fewer messages than the limit and more text than this can have older ones.
const LARGE_CONVERSATION_BYTES: usize = 2 * 1024 * 1024;
/// `AGENT_USAGE_LIMIT_CAPABILITY`.
const AGENT_USAGE_LIMIT_CAPABILITY: &str = "agent-usage-limit-v1";
/// `PROVIDER_MODEL_SOURCE_CAPABILITY`.
const PROVIDER_MODEL_SOURCE_CAPABILITY: &str = "provider-model-source-v1";
/// `AGENT_WAITS_CAPABILITY`.
const AGENT_WAITS_CAPABILITY: &str = "agent-waits-v1";
const USAGE_LIMIT_READ_DELAY: Duration = Duration::from_secs(30);
const TOKEN_COUNT_FIELDS: [&str; 2] = ["contextStates", "threadContextStates"];
const COLOR_READS: [(&str, &str); 2] = [("agent-colors-v1", "/v1/agent-colors"), ("chat-colors-v1", "/v1/chat-colors")];

/// A pending conversation read (`ConversationRefresh`).
struct ConversationRefresh {
    revision: AtomicU64,
    sequence: AtomicU64,
}

/// The kept state of the agent events (`RemoteEventRefresh`).
#[derive(Default)]
pub(crate) struct RefreshState {
    conversations: HashMap<String, Arc<ConversationRefresh>>,
    queues: HashMap<String, Arc<AtomicBool>>,
    wait_reads: HashMap<String, Arc<AtomicBool>>,
    generations: HashMap<String, u64>,
    browser_holds: HashMap<String, HashSet<String>>,
    browser_page_states: HashMap<String, HashMap<String, (Value, Value)>>,
    browser_permissions: HashMap<String, HashMap<String, Value>>,
    browser_http_sign_ins: HashMap<String, HashMap<String, Value>>,
    browser_states: HashMap<String, (Value, Value)>,
    agent_colors: HashMap<String, Vec<(String, Value)>>,
    color_event_hosts: HashSet<String>,
    color_reads: HashMap<String, Arc<AtomicBool>>,
    agent_rosters: HashMap<String, Vec<Value>>,
    agent_chat_colors: HashMap<String, Vec<(String, Value)>>,
    member_chat_colors: HashMap<String, Vec<(String, Value)>>,
    runtime_snapshots: HashMap<String, Value>,
    usage_limits: HashMap<String, Value>,
    usage_limit_reads: HashMap<String, Arc<AtomicBool>>,
    usage_limit_waits: HashSet<String>,
    statuses: HashMap<String, Value>,
    model_sources: HashMap<String, Value>,
    model_source_reads: HashMap<String, Arc<AtomicBool>>,
}

fn key(server_id: &str, agent_id: &str) -> String {
    format!("{server_id}\0{agent_id}")
}

/// The page of a chat as the snapshot of a `conversation` event.
fn snapshot_of(page: &Value) -> Value {
    let mut snapshot = page.as_object().cloned().unwrap_or_default();
    for field in ["pageInfo", "references", "readState"] {
        snapshot.shift_remove(field);
    }
    if page.pointer("/pageInfo/hasOlder").is_some_and(truthy) {
        snapshot.insert("hasOlder".into(), json!(true));
    }
    Value::Object(snapshot)
}

/// Says in a `conversation` event of a host that the chat can have older messages ([`LARGE_CONVERSATION_BYTES`]).
fn mark_large_conversation(event: &mut Value) {
    let Some(snapshot) = event.get_mut("snapshot") else { return };
    let short = snapshot.get("messages").and_then(Value::as_array).is_some_and(|messages| messages.len() < CONVERSATION_MESSAGE_LIMIT);
    if short && stringify(snapshot).len() > LARGE_CONVERSATION_BYTES {
        snapshot["hasOlder"] = json!(true);
    }
}

fn only_token_counts_changed(previous: &Value, next: &Value) -> bool {
    let (Some(previous), Some(next)) = (previous.as_object(), next.as_object()) else { return false };
    let differs = |field: &str| previous.get(field) != next.get(field);
    TOKEN_COUNT_FIELDS.iter().any(|field| differs(field))
        && previous.keys().chain(next.keys()).all(|field| TOKEN_COUNT_FIELDS.contains(&field.as_str()) || !differs(field))
}

fn color_of<'a>(colors: &'a [(String, Value)], id: &str) -> Option<&'a Value> {
    colors.iter().find(|(known, _)| known == id).map(|(_, color)| color).filter(|color| !color.is_null())
}

/// `sameColors(previous, next)`.
fn same_colors(previous: Option<&Vec<(String, Value)>>, next: &[(String, Value)]) -> bool {
    previous.is_some_and(|previous| {
        previous.len() == next.len() && next.iter().all(|(id, color)| previous.iter().any(|(known, value)| known == id && value == color))
    })
}

/// `new Map(list.map((entry) => [entry[id], entry.color]))`: a later entry of the same id wins.
fn color_map(list: Option<&Value>, id: &str) -> Vec<(String, Value)> {
    let mut out: Vec<(String, Value)> = Vec::new();
    for entry in list.and_then(Value::as_array).into_iter().flatten() {
        let Some(entry_id) = entry.get(id).and_then(Value::as_str) else { continue };
        let color = entry.get("color").cloned().unwrap_or(Value::Null);
        match out.iter_mut().find(|(known, _)| known == entry_id) {
            Some(slot) => slot.1 = color,
            None => out.push((entry_id.to_string(), color)),
        }
    }
    out
}

/// `withAgentColor(agent, color)`.
fn with_agent_color(agent: &Value, color: Option<&Value>) -> Value {
    let mut record = agent.as_object().cloned().unwrap_or_default();
    record.shift_remove("avatarColor");
    if let Some(color) = color {
        record.insert("avatarColor".into(), color.clone());
    }
    Value::Object(record)
}

/// `withChatColor(item, color)`.
pub(crate) fn with_chat_color(item: &Value, color: Option<&Value>) -> Value {
    let mut record = item.as_object().cloned().unwrap_or_default();
    match color {
        Some(color) => crate::js::set_key(&mut record, "chatColor", color.clone()),
        None => {
            record.shift_remove("chatColor");
        }
    }
    Value::Object(record)
}

/// `withModelSources(status, sources)`.
fn with_model_sources(status: &Value, sources: &Value) -> Value {
    let sources = sources.as_array().map(Vec::as_slice).unwrap_or_default();
    let Some(providers) = status.get("providers").and_then(Value::as_array) else { return status.clone() };
    if sources.is_empty() {
        return status.clone();
    }
    let source_of = |provider: &str| {
        sources
            .iter()
            .rev()
            .find(|entry| entry.get("provider").and_then(Value::as_str) == Some(provider))
            .and_then(|entry| entry.get("source"))
            .filter(|source| !source.is_null())
            .cloned()
    };
    let rows: Vec<Value> = providers
        .iter()
        .map(|row| match row.get("id").and_then(Value::as_str).and_then(source_of) {
            Some(source) => {
                let mut record = row.as_object().cloned().unwrap_or_default();
                crate::js::set_key(&mut record, "modelSource", source);
                Value::Object(record)
            }
            None => row.clone(),
        })
        .collect();
    let mut record = status.as_object().cloned().unwrap_or_default();
    record.insert("providers".into(), Value::Array(rows));
    Value::Object(record)
}

/// `JSON.stringify(value)` for the change checks.
fn stringify(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

/// JavaScript truthiness.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0 && !number.is_nan()),
        Value::String(text) => !text.is_empty(),
        _ => true,
    }
}

fn text_of(value: &Value, field: &str) -> String {
    value.get(field).and_then(Value::as_str).unwrap_or_default().to_string()
}

impl Inner {
    fn refresh(&self) -> std::sync::MutexGuard<'_, RefreshState> {
        lock(&self.refresh)
    }

    /// `#advance(serverId)`.
    fn advance(&self, server_id: &str) -> u64 {
        let mut state = self.refresh();
        let generation = state.generations.get(server_id).copied().unwrap_or(0) + 1;
        state.generations.insert(server_id.to_string(), generation);
        generation
    }

    /// The manager's `emit` of the refresh: a levels event updates the kept levels, then `agent` is sent.
    pub(crate) fn emit_agent(&self, server_id: &str, event: Value, buffered_live: bool) {
        if event.get("type").and_then(Value::as_str) == Some("agent-notification-levels-changed") {
            let snapshot = json!({
                "server": event.get("server").cloned().unwrap_or(Value::Null),
                "agents": event.get("agents").cloned().unwrap_or(Value::Null),
            });
            self.remember_levels(server_id, snapshot);
            self.publish_attention(server_id);
        }
        if buffered_live {
            self.hub.publish("agent", &json!([server_id, event, true]));
        } else {
            self.hub.publish("agent", &json!([server_id, event]));
        }
    }

    /// `withAgentColors(serverId, agents)`.
    pub(crate) fn with_agent_colors(&self, server_id: &str, agents: &[Value]) -> Vec<Value> {
        let state = self.refresh();
        let colors = state.agent_colors.get(server_id);
        let chat = state.agent_chat_colors.get(server_id);
        if colors.is_none() && chat.is_none() {
            return agents.to_vec();
        }
        agents
            .iter()
            .map(|agent| {
                let id = text_of(agent, "id");
                let colored = match colors {
                    Some(colors) => with_agent_color(agent, color_of(colors, &id)),
                    None => agent.clone(),
                };
                match chat {
                    Some(chat) => with_chat_color(&colored, color_of(chat, &id)),
                    None => colored,
                }
            })
            .collect()
    }

    /// `withMemberChatColors(serverId, members)`.
    pub(crate) fn with_member_colors(&self, server_id: &str, members: Vec<Value>) -> Vec<Value> {
        let state = self.refresh();
        let Some(colors) = state.member_chat_colors.get(server_id) else { return members };
        members.iter().map(|member| with_chat_color(member, color_of(colors, &text_of(member, "id")))).collect()
    }

    /// `rememberChatColors(serverId, colors)`.
    pub(crate) fn remember_chat_colors(&self, server_id: &str, colors: &Value) {
        self.remember_colors_of_chats(server_id, Some(color_map(colors.get("agents"), "agentId")), colors);
    }

    fn remember_colors_of_chats(&self, server_id: &str, agents: Option<Vec<(String, Value)>>, colors: &Value) {
        let members = color_map(colors.get("members"), "memberId");
        let (agents_changed, members_changed, roster) = {
            let mut state = self.refresh();
            let agents_changed = agents.as_ref().is_some_and(|agents| !same_colors(state.agent_chat_colors.get(server_id), agents));
            let members_changed = !same_colors(state.member_chat_colors.get(server_id), &members);
            if let Some(agents) = agents {
                state.agent_chat_colors.insert(server_id.to_string(), agents);
            }
            state.member_chat_colors.insert(server_id.to_string(), members);
            (agents_changed, members_changed, state.agent_rosters.get(server_id).cloned())
        };
        if agents_changed && let Some(roster) = roster {
            let agents = self.with_agent_colors(server_id, &roster);
            self.emit_agent(server_id, json!({ "type": "agents-changed", "agents": agents }), false);
        }
        if members_changed && self.has_presence(server_id) {
            let snapshot = self.presence_snapshot(server_id);
            self.hub.publish("presence", &json!([server_id, snapshot]));
        }
    }

    /// `rememberAgentColors(serverId, colors)`.
    pub(crate) fn remember_agent_colors(&self, server_id: &str, colors: &Value) {
        let next = color_map(colors.get("agents"), "agentId");
        let roster = {
            let mut state = self.refresh();
            let same = same_colors(state.agent_colors.get(server_id), &next);
            state.agent_colors.insert(server_id.to_string(), next);
            if same {
                return;
            }
            state.agent_rosters.get(server_id).cloned()
        };
        if let Some(roster) = roster {
            let agents = self.with_agent_colors(server_id, &roster);
            self.emit_agent(server_id, json!({ "type": "agents-changed", "agents": agents }), false);
        }
    }

    pub(crate) fn remember_answer_colors(&self, server_id: &str, path: &str, reads_agents: bool, mut answer: Value) -> Value {
        match path {
            "/v1/agent-colors" | "/v1/agent-colors/set" => self.remember_agent_colors(server_id, &answer),
            "/v1/chat-colors" | "/v1/chat-colors/set" => self.remember_chat_colors(server_id, &answer),
            "/v1/agents" if reads_agents => {
                if let Some(agents) = answer.as_array() {
                    answer = Value::Array(self.with_agent_colors(server_id, agents));
                }
            }
            _ => {}
        }
        answer
    }

    async fn read_colors(self: &Arc<Self>, server_id: &str) {
        let read = {
            let mut state = self.refresh();
            if state.color_event_hosts.contains(server_id) {
                return;
            }
            if let Some(pending) = state.color_reads.get(server_id) {
                pending.store(true, Ordering::SeqCst);
                return;
            }
            let read = Arc::new(AtomicBool::new(false));
            state.color_reads.insert(server_id.to_string(), Arc::clone(&read));
            read
        };
        loop {
            read.store(false, Ordering::SeqCst);
            for (capability, path) in COLOR_READS {
                if !self.supports_capability(server_id, capability) {
                    continue;
                }
                let answer = self.client_request(server_id, path, &http::keep(), RequestInit::post(json!({}))).await;
                if let Ok(colors) = answer
                    && self.has_server(server_id)
                {
                    self.remember_answer_colors(server_id, path, false, colors);
                }
            }
            if !read.load(Ordering::SeqCst) {
                break;
            }
        }
        let mut state = self.refresh();
        if state.color_reads.get(server_id).is_some_and(|current| Arc::ptr_eq(current, &read)) {
            state.color_reads.remove(server_id);
        }
    }

    /// `#emitRoster(serverId, agents, bufferedLive)`.
    fn emit_roster(&self, server_id: &str, agents: Vec<Value>, buffered_live: bool) {
        let before = self.refresh().agent_rosters.insert(server_id.to_string(), agents.clone());
        if let Some(before) = before {
            let now: std::collections::HashSet<String> = agents.iter().map(|agent| text_of(agent, "id")).collect();
            if before.iter().any(|agent| !now.contains(&text_of(agent, "id"))) {
                // An agent left the list (its share ended): its cached files must not be served again.
                self.files.forget(server_id);
            }
        }
        let colored = self.with_agent_colors(server_id, &agents);
        self.emit_agent(server_id, json!({ "type": "agents-changed", "agents": colored }), buffered_live);
    }

    /// `#emitRuntimeSnapshot(serverId, bufferedLive)`.
    fn emit_runtime_snapshot(&self, server_id: &str, buffered_live: bool) {
        let (snapshot, limits) = {
            let state = self.refresh();
            let Some(snapshot) = state.runtime_snapshots.get(server_id).cloned() else { return };
            (snapshot, state.usage_limits.get(server_id).cloned())
        };
        let snapshot = match limits {
            Some(Value::Object(limits)) => {
                let mut record = snapshot.as_object().cloned().unwrap_or_default();
                for (field, value) in limits {
                    crate::js::set_key(&mut record, &field, value);
                }
                Value::Object(record)
            }
            _ => snapshot,
        };
        let mut event = json!({ "type": "runtime-snapshot", "snapshot": snapshot });
        urls::add_remote_preview_urls(&mut event, server_id);
        self.emit_agent(server_id, event, buffered_live);
    }

    /// `#emitStatus(serverId, bufferedLive)`.
    fn emit_status(&self, server_id: &str, buffered_live: bool) {
        let (status, sources) = {
            let state = self.refresh();
            let Some(status) = state.statuses.get(server_id).cloned() else { return };
            (status, state.model_sources.get(server_id).cloned().unwrap_or_else(|| json!([])))
        };
        self.emit_agent(server_id, json!({ "type": "status", "status": with_model_sources(&status, &sources) }), buffered_live);
    }

    /// `#withBrowserHolds(serverId, state)`.
    fn with_browser_holds(&self, server_id: &str, tabs: &Value, active_tab_id: &Value) -> Value {
        let state = self.refresh();
        let held = state.browser_holds.get(server_id);
        let page_states = state.browser_page_states.get(server_id);
        let permissions = state.browser_permissions.get(server_id);
        let sign_ins = state.browser_http_sign_ins.get(server_id);
        let tabs: Vec<Value> = tabs
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default()
            .iter()
            .map(|tab| {
                let id = text_of(tab, "id");
                let mut record = tab.as_object().cloned().unwrap_or_default();
                for field in ["userControl", "canGoBack", "canGoForward", "permissionRequest", "httpSignIn"] {
                    record.shift_remove(field);
                }
                if held.is_some_and(|held| held.contains(&id)) {
                    record.insert("userControl".into(), json!(true));
                }
                if let Some((back, forward)) = page_states.and_then(|states| states.get(&id)) {
                    record.insert("canGoBack".into(), back.clone());
                    record.insert("canGoForward".into(), forward.clone());
                }
                if let Some(request) = permissions.and_then(|requests| requests.get(&id)) {
                    record.insert("permissionRequest".into(), request.clone());
                }
                if let Some(sign_in) = sign_ins.and_then(|sign_ins| sign_ins.get(&id)) {
                    record.insert("httpSignIn".into(), sign_in.clone());
                }
                Value::Object(record)
            })
            .collect();
        json!({ "type": "browser-changed", "tabs": tabs, "activeTabId": active_tab_id })
    }

    fn has_server(&self, server_id: &str) -> bool {
        lock(&self.store).has(server_id)
    }

    /// `forward(serverId, event, bufferedLive)`.
    pub(crate) async fn forward_agent_event(self: &Arc<Self>, server_id: &str, event: Value, buffered_live: bool) {
        self.advance(server_id);
        self.attention_event(server_id, &event);
        let kind = text_of(&event, "type");
        if kind == "runtime-snapshot" {
            self.hub.publish("receivedRuntimeSnapshot", &json!([server_id, event.get("snapshot").cloned().unwrap_or(Value::Null)]));
        }
        match kind.as_str() {
            "conversation-invalidated" => {
                let revision = event.get("revision").and_then(Value::as_f64).unwrap_or(0.0);
                self.refresh_conversation_page(server_id, &text_of(&event, "agentId"), revision as u64).await;
            }
            "queue-invalidated" => self.refresh_queue(server_id, &text_of(&event, "agentId")).await,
            "agent-colors-changed" => {
                self.refresh().color_event_hosts.insert(server_id.to_string());
                self.remember_agent_colors(server_id, &event);
            }
            "chat-colors-changed" => {
                let names_no_agent = event.get("agents").and_then(Value::as_array).is_none_or(Vec::is_empty);
                if names_no_agent && !self.refresh().color_event_hosts.contains(server_id) {
                    self.remember_colors_of_chats(server_id, None, &event);
                    self.read_colors(server_id).await;
                } else {
                    self.remember_chat_colors(server_id, &event);
                }
            }
            "agents-changed" => {
                let mut agents = event.get("agents").cloned().unwrap_or_else(|| json!([]));
                urls::add_remote_preview_urls(&mut agents, server_id);
                let colors_known = self.refresh().agent_colors.contains_key(server_id);
                if !colors_known {
                    self.read_colors(server_id).await;
                }
                self.emit_roster(server_id, agents.as_array().cloned().unwrap_or_default(), buffered_live);
                if colors_known {
                    self.read_colors(server_id).await;
                }
            }
            "browser-user-control-changed" | "browser-page-state-changed" | "browser-permissions-changed" | "browser-http-sign-in-changed" => {
                {
                    let mut state = self.refresh();
                    let list = |field: &str| event.get(field).and_then(Value::as_array).cloned().unwrap_or_default();
                    match kind.as_str() {
                        "browser-user-control-changed" => {
                            let ids = list("tabIds").iter().filter_map(Value::as_str).map(str::to_string).collect();
                            state.browser_holds.insert(server_id.to_string(), ids);
                        }
                        "browser-page-state-changed" => {
                            let tabs = list("tabs")
                                .iter()
                                .map(|tab| {
                                    let back = tab.get("canGoBack").cloned().unwrap_or(Value::Null);
                                    let forward = tab.get("canGoForward").cloned().unwrap_or(Value::Null);
                                    (text_of(tab, "tabId"), (back, forward))
                                })
                                .collect();
                            state.browser_page_states.insert(server_id.to_string(), tabs);
                        }
                        "browser-permissions-changed" => {
                            let requests = list("requests")
                                .iter()
                                .map(|request| {
                                    let mut record = request.as_object().cloned().unwrap_or_default();
                                    record.shift_remove("tabId");
                                    (text_of(request, "tabId"), Value::Object(record))
                                })
                                .collect();
                            state.browser_permissions.insert(server_id.to_string(), requests);
                        }
                        _ => {
                            let tabs = list("tabs")
                                .iter()
                                .map(|tab| {
                                    let mut sign_in = Map::new();
                                    sign_in.insert("origin".into(), tab.get("origin").cloned().unwrap_or(Value::Null));
                                    if tab.get("refused").is_some_and(truthy) {
                                        sign_in.insert("refused".into(), json!(true));
                                    }
                                    (text_of(tab, "tabId"), Value::Object(sign_in))
                                })
                                .collect();
                            state.browser_http_sign_ins.insert(server_id.to_string(), tabs);
                        }
                    }
                }
                self.emit_agent(server_id, event.clone(), false);
                let kept = self.refresh().browser_states.get(server_id).cloned();
                if let Some((tabs, active)) = kept {
                    let mut state = self.with_browser_holds(server_id, &tabs, &active);
                    urls::add_remote_preview_urls(&mut state, server_id);
                    self.emit_agent(server_id, state, false);
                }
            }
            "status" if self.supports_capability(server_id, PROVIDER_MODEL_SOURCE_CAPABILITY) => {
                self.refresh().statuses.insert(server_id.to_string(), event.get("status").cloned().unwrap_or(Value::Null));
                self.emit_status(server_id, buffered_live);
                self.refresh_model_sources(server_id).await;
            }
            "runtime-snapshot" if self.supports_capability(server_id, AGENT_USAGE_LIMIT_CAPABILITY) => {
                let snapshot = event.get("snapshot").cloned().unwrap_or(Value::Null);
                let previous = self.refresh().runtime_snapshots.insert(server_id.to_string(), snapshot.clone());
                self.emit_runtime_snapshot(server_id, buffered_live);
                if previous.is_some_and(|previous| only_token_counts_changed(&previous, &snapshot)) {
                    self.refresh_usage_limits_later(server_id);
                } else {
                    self.refresh_usage_limits(server_id).await;
                }
            }
            _ => {
                let mut remote = if kind == "browser-changed" {
                    let tabs = event.get("tabs").cloned().unwrap_or_else(|| json!([]));
                    let active = event.get("activeTabId").cloned().unwrap_or(Value::Null);
                    self.refresh().browser_states.insert(server_id.to_string(), (tabs.clone(), active.clone()));
                    self.with_browser_holds(server_id, &tabs, &active)
                } else {
                    event.clone()
                };
                if kind == "conversation" {
                    mark_large_conversation(&mut remote);
                }
                urls::add_remote_preview_urls(&mut remote, server_id);
                self.emit_agent(server_id, remote, buffered_live);
            }
        }
        if (kind == "turn-started" || kind == "turn-completed") && self.supports_capability(server_id, AGENT_WAITS_CAPABILITY) {
            self.refresh_waits(server_id, &text_of(&event, "agentId")).await;
        }
    }

    /// `#conversationPageEffect(serverId, agentId, limit)`.
    async fn conversation_page(self: &Arc<Self>, server_id: &str, agent_id: &str, limit: i64) -> Outcome<Value> {
        let path = format!(
            "/v1/agents/{}/conversation-page{}",
            urls::encode_uri_component(agent_id),
            urls::page_query(&json!({ "type": "latest" }), limit)
        );
        self.client_request(server_id, &path, &http::keep(), RequestInit::default()).await
    }

    /// `refreshAgentState(serverId)`: the roster, then the latest message and the queue of each agent.
    pub(crate) async fn refresh_agent_state(self: &Arc<Self>, server_id: &str) -> Outcome<()> {
        let generation = self.advance(server_id);
        let agents = self.client_request(server_id, "/v1/agents", &http::keep(), RequestInit::default()).await?;
        self.read_colors(server_id).await;
        if self.refresh().generations.get(server_id) != Some(&generation) {
            return Ok(());
        }
        let agents = agents.as_array().cloned().unwrap_or_default();
        self.emit_roster(server_id, agents.clone(), false);
        let keep = http::keep();
        let ids: Vec<String> = agents.iter().map(|agent| text_of(agent, "id")).collect();
        let reads: Vec<_> = ids.into_iter().map(|agent_id| {
            let keep = &keep;
            async move {
                let queue_path = format!("/v1/agents/{}/queue", urls::encode_uri_component(&agent_id));
                let (page, queue) = futures_util::join!(
                    self.conversation_page(server_id, &agent_id, FALLBACK_CONVERSATION_LIMIT),
                    self.client_request(server_id, &queue_path, keep, RequestInit::default())
                );
                let (Ok(page), Ok(queue)) = (page, queue) else { return };
                if self.refresh().generations.get(server_id) != Some(&generation) {
                    return;
                }
                self.emit_agent(server_id, json!({ "type": "conversation", "snapshot": snapshot_of(&page) }), false);
                self.emit_agent(server_id, json!({ "type": "queue-changed", "snapshot": queue }), false);
            }
        }).collect();
        // A few agents at a time: a host with many agents answers on one agent thread, so all reads at once queue the
        // first workspace reads of the window (`GET /v1/agents`, status, models) behind them until they time out.
        use futures_util::StreamExt;
        futures_util::stream::iter(reads).buffer_unordered(AGENT_STATE_READS_AT_ONCE).collect::<Vec<()>>().await;
        Ok(())
    }

    /// `#refreshModelSources(serverId)`.
    async fn refresh_model_sources(self: &Arc<Self>, server_id: &str) {
        let read = {
            let mut state = self.refresh();
            if let Some(pending) = state.model_source_reads.get(server_id) {
                pending.store(true, Ordering::SeqCst);
                return;
            }
            let read = Arc::new(AtomicBool::new(false));
            state.model_source_reads.insert(server_id.to_string(), Arc::clone(&read));
            read
        };
        loop {
            read.store(false, Ordering::SeqCst);
            let result = self
                .client_request(server_id, "/v1/providers/model-sources", &http::keep(), RequestInit::post(json!({})))
                .await;
            match result {
                Err(_) => {
                    if read.load(Ordering::SeqCst) {
                        continue;
                    }
                    break;
                }
                Ok(sources) => {
                    if !self.has_server(server_id) {
                        break;
                    }
                    let previous = self.refresh().model_sources.insert(server_id.to_string(), sources.clone());
                    if stringify(&previous.unwrap_or_else(|| json!([]))) != stringify(&sources) {
                        self.emit_status(server_id, false);
                    }
                }
            }
            if !read.load(Ordering::SeqCst) {
                break;
            }
        }
        let mut state = self.refresh();
        if state.model_source_reads.get(server_id).is_some_and(|current| Arc::ptr_eq(current, &read)) {
            state.model_source_reads.remove(server_id);
        }
    }

    pub(crate) fn forget_usage_limit_waits(&self) {
        self.refresh().usage_limit_waits.clear();
    }

    fn refresh_usage_limits_later(self: &Arc<Self>, server_id: &str) {
        if !self.refresh().usage_limit_waits.insert(server_id.to_string()) {
            return;
        }
        let weak = Arc::downgrade(self);
        let server_id = server_id.to_string();
        self.spawn_task(async move {
            tokio::time::sleep(USAGE_LIMIT_READ_DELAY).await;
            let Some(this) = weak.upgrade() else { return };
            let waited = this.refresh().usage_limit_waits.remove(&server_id);
            let online = lock(&this.connections).status_for(&server_id).state == "online";
            if waited && online {
                this.refresh_usage_limits(&server_id).await;
            }
        });
    }

    /// `#refreshUsageLimits(serverId)`.
    async fn refresh_usage_limits(self: &Arc<Self>, server_id: &str) {
        let read = {
            let mut state = self.refresh();
            if let Some(pending) = state.usage_limit_reads.get(server_id) {
                pending.store(true, Ordering::SeqCst);
                return;
            }
            let read = Arc::new(AtomicBool::new(false));
            state.usage_limit_reads.insert(server_id.to_string(), Arc::clone(&read));
            read
        };
        loop {
            read.store(false, Ordering::SeqCst);
            let result = self
                .client_request(server_id, "/v1/agent-usage-limit/list", &http::keep(), RequestInit::post(json!({})))
                .await;
            match result {
                Err(_) => {
                    if read.load(Ordering::SeqCst) {
                        continue;
                    }
                    break;
                }
                Ok(limits) => {
                    if !self.has_server(server_id) {
                        break;
                    }
                    let previous = self.refresh().usage_limits.insert(server_id.to_string(), limits.clone());
                    if previous.as_ref().map(stringify) != Some(stringify(&limits)) {
                        self.emit_runtime_snapshot(server_id, false);
                    }
                }
            }
            if !read.load(Ordering::SeqCst) {
                break;
            }
        }
        let mut state = self.refresh();
        if state.usage_limit_reads.get(server_id).is_some_and(|current| Arc::ptr_eq(current, &read)) {
            state.usage_limit_reads.remove(server_id);
        }
    }

    /// `#refreshConversationPage(serverId, agentId, revision)`.
    async fn refresh_conversation_page(self: &Arc<Self>, server_id: &str, agent_id: &str, revision: u64) {
        let key = key(server_id, agent_id);
        let request = {
            let mut state = self.refresh();
            if let Some(pending) = state.conversations.get(&key) {
                if pending.revision.load(Ordering::SeqCst) == revision {
                    pending.sequence.fetch_add(1, Ordering::SeqCst);
                }
                pending.revision.fetch_max(revision, Ordering::SeqCst);
                return;
            }
            let request = Arc::new(ConversationRefresh { revision: AtomicU64::new(revision), sequence: AtomicU64::new(0) });
            state.conversations.insert(key.clone(), Arc::clone(&request));
            request
        };
        while self.has_server(server_id) {
            let requested_revision = request.revision.load(Ordering::SeqCst);
            let requested_sequence = request.sequence.load(Ordering::SeqCst);
            match self.conversation_page(server_id, agent_id, INVALIDATED_CONVERSATION_LIMIT).await {
                Err(_) => {
                    if request.sequence.load(Ordering::SeqCst) != requested_sequence
                        || request.revision.load(Ordering::SeqCst) != requested_revision
                    {
                        continue;
                    }
                    break;
                }
                Ok(page) => {
                    if request.sequence.load(Ordering::SeqCst) != requested_sequence {
                        continue;
                    }
                    let page_revision = page.get("revision").and_then(Value::as_f64).unwrap_or(0.0);
                    if page_revision >= request.revision.load(Ordering::SeqCst) as f64 {
                        self.emit_agent(server_id, json!({ "type": "conversation-page", "page": page }), false);
                        break;
                    }
                    if request.revision.load(Ordering::SeqCst) == requested_revision {
                        break;
                    }
                }
            }
        }
        let mut state = self.refresh();
        if state.conversations.get(&key).is_some_and(|current| Arc::ptr_eq(current, &request)) {
            state.conversations.remove(&key);
        }
    }

    /// `#refreshAgentRead(reads, serverId, agentId, read)` for the queue (`waits`: false) or the agent waits.
    async fn refresh_agent_read(self: &Arc<Self>, waits: bool, server_id: &str, agent_id: &str) {
        let key = key(server_id, agent_id);
        let request = {
            let mut state = self.refresh();
            let reads = if waits { &mut state.wait_reads } else { &mut state.queues };
            if let Some(pending) = reads.get(&key) {
                pending.store(true, Ordering::SeqCst);
                return;
            }
            let request = Arc::new(AtomicBool::new(false));
            reads.insert(key.clone(), Arc::clone(&request));
            request
        };
        loop {
            request.store(false, Ordering::SeqCst);
            let result = if waits {
                self.client_request(server_id, "/v1/agent-waits/list", &http::keep(), RequestInit::post(json!({ "agentId": agent_id })))
                    .await
                    .map(|snapshot| json!({ "type": "waits-changed", "snapshot": snapshot }))
            } else {
                let path = format!("/v1/agents/{}/queue", urls::encode_uri_component(agent_id));
                self.client_request(server_id, &path, &http::keep(), RequestInit::default())
                    .await
                    .map(|snapshot| json!({ "type": "queue-changed", "snapshot": snapshot }))
            };
            match result {
                Err(_) => {
                    if request.load(Ordering::SeqCst) {
                        continue;
                    }
                    break;
                }
                Ok(event) => {
                    if !self.has_server(server_id) {
                        break;
                    }
                    self.emit_agent(server_id, event, false);
                }
            }
            if !request.load(Ordering::SeqCst) {
                break;
            }
        }
        let mut state = self.refresh();
        let reads = if waits { &mut state.wait_reads } else { &mut state.queues };
        if reads.get(&key).is_some_and(|current| Arc::ptr_eq(current, &request)) {
            reads.remove(&key);
        }
    }

    async fn refresh_queue(self: &Arc<Self>, server_id: &str, agent_id: &str) {
        self.refresh_agent_read(false, server_id, agent_id).await;
    }

    async fn refresh_waits(self: &Arc<Self>, server_id: &str, agent_id: &str) {
        self.refresh_agent_read(true, server_id, agent_id).await;
    }

    /// `forget(serverId)` of the refresh.
    pub(crate) fn forget_refresh(&self, server_id: &str) {
        let mut state = self.refresh();
        state.agent_colors.remove(server_id);
        state.color_event_hosts.remove(server_id);
        state.color_reads.remove(server_id);
        state.agent_rosters.remove(server_id);
        state.agent_chat_colors.remove(server_id);
        state.member_chat_colors.remove(server_id);
        state.browser_holds.remove(server_id);
        state.browser_page_states.remove(server_id);
        state.browser_permissions.remove(server_id);
        state.browser_http_sign_ins.remove(server_id);
        state.browser_states.remove(server_id);
        state.runtime_snapshots.remove(server_id);
        state.usage_limits.remove(server_id);
        state.usage_limit_reads.remove(server_id);
        state.usage_limit_waits.remove(server_id);
        state.statuses.remove(server_id);
        state.model_sources.remove(server_id);
        state.model_source_reads.remove(server_id);
        state.generations.remove(server_id);
        let prefix = format!("{server_id}\0");
        state.conversations.retain(|key, _| !key.starts_with(&prefix));
        state.queues.retain(|key, _| !key.starts_with(&prefix));
        state.wait_reads.retain(|key, _| !key.starts_with(&prefix));
    }

    /// `clear()` of the refresh: the statuses and model sources stay, as in TypeScript.
    pub(crate) fn clear_refresh(&self) {
        let mut state = self.refresh();
        let statuses = std::mem::take(&mut state.statuses);
        let model_sources = std::mem::take(&mut state.model_sources);
        let model_source_reads = std::mem::take(&mut state.model_source_reads);
        *state = RefreshState { statuses, model_sources, model_source_reads, ..RefreshState::default() };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manager::{ManagerConfig, RemoteServerManager};

    struct Cipher;
    impl crate::store::TokenCipher for Cipher {
        fn encrypt(&self, value: &str) -> crate::error::Outcome<Vec<u8>> {
            Ok(value.as_bytes().to_vec())
        }
        fn decrypt(&self, value: &[u8]) -> crate::error::Outcome<String> {
            Ok(String::from_utf8_lossy(value).into_owned())
        }
    }

    #[test]
    fn colors_are_put_on_agents_and_members_as_in_typescript() {
        assert_eq!(with_agent_color(&json!({"id": "a", "avatarColor": "red", "name": "A"}), None), json!({"id": "a", "name": "A"}));
        assert_eq!(
            with_agent_color(&json!({"avatarColor": "red", "id": "a"}), Some(&json!("blue"))),
            json!({"id": "a", "avatarColor": "blue"})
        );
        assert_eq!(with_chat_color(&json!({"chatColor": "red", "id": "m"}), Some(&json!("blue"))), json!({"chatColor": "blue", "id": "m"}));
        assert_eq!(with_chat_color(&json!({"chatColor": "red", "id": "m"}), None), json!({"id": "m"}));
        assert!(same_colors(Some(&vec![("a".into(), json!("red"))]), &[("a".into(), json!("red"))]));
        assert!(!same_colors(None, &[]));
    }

    #[tokio::test]
    async fn an_agent_that_leaves_the_list_forgets_the_cached_files_of_its_server() {
        struct Plain;
        impl crate::store::TokenCipher for Plain {
            fn encrypt(&self, value: &str) -> crate::error::Outcome<Vec<u8>> {
                Ok(value.as_bytes().to_vec())
            }
            fn decrypt(&self, value: &[u8]) -> crate::error::Outcome<String> {
                Ok(String::from_utf8_lossy(value).into_owned())
            }
        }
        let folder = tempfile::tempdir().unwrap();
        let config = crate::manager::ManagerConfig::new(
            folder.path().join("servers.json"),
            Arc::new(Plain),
            codebot_app_services::AppServices::default(),
        );
        let manager = crate::manager::RemoteServerManager::new(config);
        let inner = &manager.0;
        let agent = |id: &str| json!({ "id": id, "name": id });
        inner.files.keep_for_test("host-1", "a").await;
        inner.emit_roster("host-1", vec![agent("a1"), agent("a2")], false);
        inner.emit_roster("host-1", vec![agent("a1"), agent("a2"), agent("a3")], false);
        assert_eq!(inner.files.kept_for_test().len(), 1);
        inner.emit_roster("host-1", vec![agent("a1"), agent("a3")], false);
        assert!(inner.files.kept_for_test().is_empty());
    }

    #[test]
    fn a_short_snapshot_of_a_host_says_that_the_chat_has_older_messages() {
        let snapshot = json!({ "agentId": "a", "threadId": "t", "revision": 3, "messages": [{ "id": "last", "text": "x" }] });
        let page = |has_older: bool| {
            let mut page = snapshot.clone();
            page["references"] = json!({});
            page["readState"] = json!({ "unreadCount": 0 });
            page["pageInfo"] = json!({ "hasOlder": has_older, "olderCursor": null });
            page
        };
        assert_eq!(snapshot_of(&page(false)), snapshot);
        assert_eq!(snapshot_of(&page(true))["hasOlder"], true);

        let marked = |count: usize, size: usize| {
            let messages: Vec<Value> = (0..count).map(|id| json!({ "id": id, "text": "x".repeat(size) })).collect();
            let mut event = json!({ "type": "conversation", "snapshot": { "agentId": "a", "messages": messages } });
            mark_large_conversation(&mut event);
            event["snapshot"].get("hasOlder").is_some()
        };
        assert!(marked(40, 100_000));
        assert!(!marked(40, 1_000), "a short chat is whole");
        assert!(!marked(100, 100_000), "a window knows the limit of the messages");
    }

    #[tokio::test(start_paused = true)]
    async fn a_stopped_connection_frees_the_wait_for_the_usage_limits() {
        let folder = tempfile::tempdir().unwrap();
        let config = ManagerConfig::new(folder.path().join("servers.json"), Arc::new(Cipher), codebot_app_services::AppServices::default());
        let manager = RemoteServerManager::new(config);
        let inner = &manager.0;
        inner.refresh_usage_limits_later("host-1");
        assert!(inner.refresh().usage_limit_waits.contains("host-1"));
        inner.stop_stream();
        assert!(inner.refresh().usage_limit_waits.is_empty());
        inner.refresh_usage_limits_later("host-1");
        tokio::time::sleep(USAGE_LIMIT_READ_DELAY + Duration::from_secs(1)).await;
        assert!(inner.refresh().usage_limit_waits.is_empty());
    }

    #[test]
    fn a_new_token_count_is_told_apart_from_other_status_changes() {
        let status = json!({ "agents": [], "activeTurns": [], "contextStates": [{ "agentId": "a", "usedTokens": 1 }] });
        let with = |field: &str, value: Value| {
            let mut next = status.clone();
            next[field] = value;
            next
        };
        assert!(only_token_counts_changed(&status, &with("contextStates", json!([{ "agentId": "a", "usedTokens": 2 }]))));
        assert!(only_token_counts_changed(&status, &with("threadContextStates", json!([{ "threadId": "t" }]))));
        assert!(!only_token_counts_changed(&status, &status), "a change that the status does not show can be a usage limit");
        let mut turn = with("contextStates", json!([]));
        turn["activeTurns"] = json!([{ "agentId": "a" }]);
        assert!(!only_token_counts_changed(&status, &turn));
        assert!(!only_token_counts_changed(&Value::Null, &status));
    }

    #[test]
    fn model_sources_are_put_on_the_provider_rows() {
        let status = json!({"providers": [{"id": "codex"}, {"id": "claude"}], "x": 1});
        let sources = json!([{"provider": "claude", "source": "api"}]);
        assert_eq!(
            with_model_sources(&status, &sources),
            json!({"providers": [{"id": "codex"}, {"id": "claude", "modelSource": "api"}], "x": 1})
        );
        assert_eq!(with_model_sources(&status, &json!([])), status);
    }
}
