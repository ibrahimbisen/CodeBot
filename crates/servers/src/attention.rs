use crate::LOCAL_SERVER_ID;
use crate::http;
use crate::manager::{Inner, RequestInit, lock};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

const AGENT_HIDDEN_CAPABILITY: &str = "agent-hidden-v1";
const SIDEBAR_ARCHIVE_CAPABILITY: &str = "sidebar-archive-v1";
const AGENT_NOTIFICATION_LEVELS: &str = "agent-notification-levels-v1";
const READ_SETTLE: std::time::Duration = std::time::Duration::from_millis(400);
const READ_PAUSE: std::time::Duration = std::time::Duration::from_millis(1_500);
const CHAT_LIMIT: usize = 100;

fn text_of<'a>(value: &'a Value, field: &str) -> &'a str {
    value.get(field).and_then(Value::as_str).unwrap_or_default()
}

fn list_of<'a>(value: &'a Value, field: &str) -> &'a [Value] {
    value.get(field).and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default()
}

#[derive(Debug, Clone, Default)]
struct Request {
    agent_id: String,
    thread_id: String,
    detached: bool,
}

#[derive(Debug, Default)]
pub(crate) struct Chats {
    agents: Vec<Value>,
    reads: HashMap<String, u64>,
    channels: Vec<Value>,
    hidden: HashSet<String>,
    archived: HashSet<String>,
    turns: HashSet<(String, String)>,
    requests: HashMap<String, Request>,
}

fn request_key(kind: &str, request: &Value) -> Option<String> {
    let id = request.get("requestId").filter(|id| !id.is_null())?;
    Some(format!("{kind}:{}:{id}", text_of(request, "agentId")))
}

fn ids_of(value: &Value, fields: &[&str]) -> HashSet<String> {
    let mut ids = HashSet::new();
    for field in fields {
        for entry in list_of(value, field) {
            let id = entry
                .as_str()
                .or_else(|| ["agentId", "channelId", "id"].iter().find_map(|key| entry.get(*key)?.as_str()));
            ids.extend(id.map(str::to_string));
        }
    }
    ids
}

impl Chats {
    pub(crate) fn set_agents(&mut self, agents: &[Value]) {
        self.agents = agents.to_vec();
    }

    pub(crate) fn set_reads(&mut self, reads: &Value) {
        self.reads = reads
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(id, state)| Some((id.clone(), state.get("unreadCount")?.as_u64()?)))
            .collect();
    }

    pub(crate) fn set_channels(&mut self, channels: &Value) {
        self.channels = channels.as_array().cloned().unwrap_or_default();
    }

    pub(crate) fn set_hidden(&mut self, hidden: &Value) {
        self.hidden = ids_of(hidden, &["agents"]);
    }

    pub(crate) fn set_archived(&mut self, archive: &Value) {
        self.archived = ids_of(archive, &["agents", "channels"]);
    }

    pub(crate) fn clear_live(&mut self) {
        self.turns.clear();
        self.requests.clear();
    }

    fn ask(&mut self, kind: &str, request: &Value) {
        let Some(key) = request_key(kind, request) else { return };
        self.requests.insert(
            key,
            Request {
                agent_id: text_of(request, "agentId").to_string(),
                thread_id: text_of(request, "threadId").to_string(),
                detached: request.get("detached").and_then(Value::as_bool) == Some(true),
            },
        );
    }

    pub(crate) fn set_snapshot(&mut self, snapshot: &Value) {
        self.clear_live();
        for turn in list_of(snapshot, "activeTurns") {
            self.turns.insert((text_of(turn, "agentId").to_string(), text_of(turn, "threadId").to_string()));
        }
        for work in list_of(snapshot, "work") {
            if matches!(text_of(work, "status"), "starting" | "running") {
                self.turns.insert((text_of(work, "agentId").to_string(), String::new()));
            }
        }
        for prompt in list_of(snapshot, "pendingPrompts") {
            self.ask("prompt", prompt);
        }
        for approval in list_of(snapshot, "pendingApprovals") {
            self.ask("approval", approval);
        }
        for takeover in list_of(snapshot, "pendingBrowserTakeovers") {
            self.ask("takeover", takeover);
        }
    }

    pub(crate) fn works(&self, agent_id: &str) -> bool {
        self.turns.iter().any(|(agent, _)| agent == agent_id)
    }

    pub(crate) fn observe(&mut self, event: &Value) -> bool {
        let agent_id = text_of(event, "agentId");
        let thread_id = text_of(event, "threadId");
        match text_of(event, "type") {
            "runtime-snapshot" => {
                if let Some(snapshot) = event.get("snapshot") {
                    self.set_snapshot(snapshot);
                }
            }
            "agents-changed" => {
                let agents = list_of(event, "agents").to_vec();
                let added = agents.iter().any(|agent| {
                    !self.agents.iter().any(|known| text_of(known, "id") == text_of(agent, "id"))
                });
                self.agents = agents;
                return added;
            }
            "turn-started" => {
                self.turns.insert((agent_id.to_string(), thread_id.to_string()));
            }
            "turn-completed" => {
                if event.get("continues").and_then(Value::as_bool) != Some(true) {
                    self.turns.remove(&(agent_id.to_string(), thread_id.to_string()));
                    self.turns.remove(&(agent_id.to_string(), String::new()));
                    self.requests.retain(|_, request| {
                        request.detached || request.agent_id != agent_id || request.thread_id != thread_id
                    });
                }
                return true;
            }
            "prompt" => self.ask("prompt", event),
            "approval" => {
                if let Some(approval) = event.get("approval") {
                    self.ask("approval", approval);
                }
            }
            "browser-takeover-requested" => {
                if let Some(request) = event.get("request") {
                    self.ask("takeover", request);
                }
            }
            "agent-input-resolved" => {
                if let Some(key) = request_key(text_of(event, "kind"), event) {
                    self.requests.remove(&key);
                }
            }
            "browser-takeover-resolved" => {
                if let Some(key) = request_key("takeover", event) {
                    self.requests.remove(&key);
                }
            }
            "conversation-invalidated" => return !self.works(agent_id),
            "channels-changed" | "hidden-agents-changed" | "sidebar-archive-changed" => return true,
            _ => {}
        }
        false
    }

    fn left_out(&self, id: &str) -> bool {
        self.hidden.contains(id) || self.archived.contains(id)
    }

    pub(crate) fn summary(&self, muted: &HashSet<String>) -> Option<Value> {
        let channels: Vec<&Value> = self
            .channels
            .iter()
            .filter(|channel| {
                channel.get("archived").and_then(Value::as_bool) != Some(true) && !self.left_out(text_of(channel, "id"))
            })
            .collect();
        let mut waiting_agents = HashSet::new();
        let mut waiting_channels = HashSet::new();
        for request in self.requests.values() {
            let channel = self.channels.iter().find(|channel| {
                list_of(channel, "threads").iter().any(|thread| {
                    text_of(thread, "agentId") == request.agent_id && text_of(thread, "threadId") == request.thread_id
                })
            });
            if let Some(channel) = channel {
                waiting_channels.insert(text_of(channel, "id"));
                continue;
            }
            let main = self.agents.iter().find(|agent| text_of(agent, "id") == request.agent_id).is_some_and(|agent| {
                let thread = text_of(agent, "threadId");
                thread.is_empty() || thread == request.thread_id
            });
            if main {
                waiting_agents.insert(request.agent_id.as_str());
            }
        }
        let mut agents: Vec<&Value> =
            self.agents.iter().filter(|agent| !self.left_out(text_of(agent, "id"))).collect();
        agents.sort_by(|left, right| text_of(right, "updatedAt").cmp(text_of(left, "updatedAt")));
        let mut waiting = Vec::new();
        let mut unread = Vec::new();
        let mut working = false;
        for agent in agents {
            let id = text_of(agent, "id");
            let works = self.works(id);
            working |= works;
            if waiting_agents.contains(id) {
                waiting.push(agent_chat(agent, true));
            } else if !works && !muted.contains(id) && self.reads.get(id).is_some_and(|count| *count > 0) {
                unread.push(agent_chat(agent, false));
            }
        }
        for channel in channels {
            let id = text_of(channel, "id");
            if waiting_channels.contains(id) {
                waiting.push(channel_chat(channel, true));
            } else if !muted.contains(id) && channel.get("unreadCount").and_then(Value::as_u64).is_some_and(|count| count > 0)
            {
                unread.push(channel_chat(channel, false));
            }
        }
        waiting.append(&mut unread);
        waiting.truncate(CHAT_LIMIT);
        (!waiting.is_empty() || working).then(|| json!({ "chats": waiting, "working": working }))
    }
}

fn agent_chat(agent: &Value, waiting: bool) -> Value {
    let mut chat = Map::new();
    chat.insert("kind".into(), json!("agent"));
    for field in ["id", "name", "avatarSeed", "avatarHue", "avatarColor", "avatarUrl"] {
        if let Some(value) = agent.get(field) {
            chat.insert(field.into(), value.clone());
        }
    }
    chat.insert("waiting".into(), json!(waiting));
    Value::Object(chat)
}

fn channel_chat(channel: &Value, waiting: bool) -> Value {
    let name = ["name", "title"].iter().map(|field| text_of(channel, field)).find(|name| !name.is_empty());
    json!({ "kind": "channel", "id": text_of(channel, "id"), "name": name.unwrap_or_default(), "waiting": waiting })
}

#[derive(Default)]
pub(crate) struct AttentionState {
    servers: HashMap<String, Chats>,
    reads: HashMap<String, Arc<AtomicBool>>,
    shown: HashMap<String, Value>,
}

impl Inner {
    fn attention(&self) -> std::sync::MutexGuard<'_, AttentionState> {
        lock(&self.attention)
    }

    pub(crate) fn attention_of(&self, server_id: &str) -> Option<Value> {
        self.attention().shown.get(server_id).cloned()
    }

    fn muted_chats(&self, server_id: &str) -> HashSet<String> {
        let levels = self.cached_levels(server_id);
        list_of(&levels, "agents")
            .iter()
            .filter(|entry| text_of(entry, "level") == "nothing")
            .map(|entry| text_of(entry, "agentId").to_string())
            .collect()
    }

    pub(crate) fn publish_attention(&self, server_id: &str) {
        let muted = self.muted_chats(server_id);
        let changed = {
            let mut state = self.attention();
            let summary = state.servers.get(server_id).and_then(|chats| chats.summary(&muted));
            match summary {
                Some(summary) if state.shown.get(server_id) != Some(&summary) => {
                    state.shown.insert(server_id.to_string(), summary);
                    true
                }
                Some(_) => false,
                None => state.shown.remove(server_id).is_some(),
            }
        };
        if changed {
            self.emit_changed();
        }
    }

    pub(crate) fn attention_event(self: &Arc<Self>, server_id: &str, event: &Value) {
        let read = self.attention().servers.entry(server_id.to_string()).or_default().observe(event);
        if read {
            self.attention_read(server_id);
        }
        self.publish_attention(server_id);
    }

    pub(crate) fn local_attention_event(self: &Arc<Self>, event: &Value) {
        let relevant = match text_of(event, "type") {
            "turn-started" | "turn-completed" | "prompt" | "approval" | "agent-input-resolved"
            | "browser-takeover-requested" | "browser-takeover-resolved" | "channels-changed"
            | "hidden-agents-changed" | "sidebar-archive-changed" => true,
            "conversation-invalidated" => !self
                .attention()
                .servers
                .get(LOCAL_SERVER_ID)
                .is_some_and(|chats| chats.works(text_of(event, "agentId"))),
            _ => false,
        };
        if relevant {
            self.attention_read(LOCAL_SERVER_ID);
        }
    }

    pub(crate) fn clear_live_attention(&self, server_id: &str) {
        if let Some(chats) = self.attention().servers.get_mut(server_id) {
            chats.clear_live();
        }
    }

    pub(crate) fn forget_attention(&self, server_id: &str) {
        let mut state = self.attention();
        state.servers.remove(server_id);
        state.shown.remove(server_id);
    }

    pub(crate) fn attention_read(self: &Arc<Self>, server_id: &str) {
        if server_id == LOCAL_SERVER_ID {
            let store = lock(&self.store);
            if store.active_server_id == LOCAL_SERVER_ID || store.servers.is_empty() {
                return;
            }
        }
        let again = {
            let mut state = self.attention();
            if let Some(pending) = state.reads.get(server_id) {
                pending.store(true, Ordering::SeqCst);
                return;
            }
            let again = Arc::new(AtomicBool::new(false));
            state.reads.insert(server_id.to_string(), Arc::clone(&again));
            again
        };
        let this = Arc::clone(self);
        let id = server_id.to_string();
        let started = self.background(async move {
            tokio::time::sleep(READ_SETTLE).await;
            loop {
                again.store(false, Ordering::SeqCst);
                if id == LOCAL_SERVER_ID {
                    this.read_local_attention().await;
                } else {
                    this.read_remote_attention(&id).await;
                }
                this.publish_attention(&id);
                if !again.load(Ordering::SeqCst) {
                    break;
                }
                tokio::time::sleep(READ_PAUSE).await;
            }
            this.attention().reads.remove(&id);
        });
        if !started {
            self.attention().reads.remove(server_id);
        }
    }

    async fn read_local_attention(self: &Arc<Self>) {
        let Some(sources) = self.config.local_chats.read().await else { return };
        let mut chats = Chats::default();
        chats.set_agents(sources.agents.as_array().map(Vec::as_slice).unwrap_or_default());
        chats.set_reads(&sources.reads);
        chats.set_channels(&sources.channels);
        chats.set_hidden(&sources.hidden);
        chats.set_snapshot(&sources.snapshot);
        self.attention().servers.insert(LOCAL_SERVER_ID.to_string(), chats);
    }

    async fn quiet_read(self: &Arc<Self>, server_id: &str, path: &str, init: RequestInit) -> Option<Value> {
        let server = lock(&self.store).find(server_id).cloned()?;
        if lock(&self.connections).status_for(server_id).state != "online" {
            return None;
        }
        self.request_server(&server, path, &http::keep(), init).await.ok()
    }

    async fn read_remote_attention(self: &Arc<Self>, server_id: &str) {
        if self.supports_capability(server_id, AGENT_NOTIFICATION_LEVELS)
            && let Some(levels) = self.quiet_read(server_id, "/v1/agent-notification-levels", RequestInit::post(json!({}))).await
            && crate::decode::notification_levels(&levels).is_ok()
        {
            self.remember_levels(server_id, levels);
        }
        let agents = self.quiet_read(server_id, "/v1/agents", RequestInit::default()).await;
        let reads = self.quiet_read(server_id, "/v1/agents/conversation-reads", RequestInit::default()).await;
        let channels = self.quiet_read(server_id, "/v1/channels", RequestInit::default()).await;
        let mut hidden = None;
        if self.supports_capability(server_id, AGENT_HIDDEN_CAPABILITY) {
            hidden = self.quiet_read(server_id, "/v1/hidden-agents", RequestInit::post(json!({}))).await;
        }
        let mut archive = None;
        if self.supports_capability(server_id, SIDEBAR_ARCHIVE_CAPABILITY) {
            archive = self.quiet_read(server_id, "/v1/sidebar-archive", RequestInit::post(json!({}))).await;
        }
        let agents = agents.and_then(|agents| agents.as_array().map(|agents| self.with_agent_colors(server_id, agents)));
        if !lock(&self.store).has(server_id) {
            return;
        }
        let mut state = self.attention();
        let chats = state.servers.entry(server_id.to_string()).or_default();
        if let Some(agents) = agents {
            chats.set_agents(&agents);
        }
        if let Some(reads) = reads {
            chats.set_reads(&reads);
        }
        if let Some(channels) = channels {
            chats.set_channels(&channels);
        }
        if let Some(hidden) = hidden {
            chats.set_hidden(&hidden);
        }
        if let Some(archive) = archive {
            chats.set_archived(&archive);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chats() -> Chats {
        let mut chats = Chats::default();
        chats.set_agents(&[
            json!({ "id": "a", "name": "Ada", "threadId": "ta", "updatedAt": "3", "avatarSeed": "s" }),
            json!({ "id": "b", "name": "Bo", "threadId": "tb", "updatedAt": "2" }),
            json!({ "id": "c", "name": "Cy", "threadId": "tc", "updatedAt": "1" }),
        ]);
        chats.set_reads(&json!({ "a": { "unreadCount": 2 }, "b": { "unreadCount": 1 }, "c": { "unreadCount": 0 } }));
        chats
    }

    fn shown(chats: &Chats) -> Vec<(String, bool)> {
        chats.summary(&HashSet::new()).map_or_else(Vec::new, |summary| {
            list_of(&summary, "chats")
                .iter()
                .map(|chat| (text_of(chat, "id").to_string(), chat["waiting"] == true))
                .collect()
        })
    }

    fn pair(id: &str, waiting: bool) -> (String, bool) {
        (id.to_string(), waiting)
    }

    #[test]
    fn counts_unread_chats_and_puts_the_waiting_ones_first() {
        let mut chats = chats();
        assert_eq!(shown(&chats), [pair("a", false), pair("b", false)]);
        chats.observe(&json!({ "type": "prompt", "agentId": "c", "threadId": "tc", "requestId": 1 }));
        assert_eq!(shown(&chats), [pair("c", true), pair("a", false), pair("b", false)]);
        chats.observe(&json!({ "type": "agent-input-resolved", "kind": "prompt", "agentId": "c", "requestId": 1 }));
        assert_eq!(shown(&chats), [pair("a", false), pair("b", false)]);
    }

    #[test]
    fn a_read_on_another_device_clears_the_chat() {
        let mut chats = chats();
        assert!(chats.observe(&json!({ "type": "conversation-invalidated", "agentId": "a", "revision": 4 })));
        chats.set_reads(&json!({ "a": { "unreadCount": 0 }, "b": { "unreadCount": 0 } }));
        assert_eq!(chats.summary(&HashSet::new()), None);
    }

    #[test]
    fn a_working_agent_is_not_unread_and_turns_the_ring() {
        let mut chats = chats();
        chats.set_reads(&json!({ "a": { "unreadCount": 2 } }));
        chats.observe(&json!({ "type": "turn-started", "agentId": "a", "threadId": "ta", "turnId": "1" }));
        assert_eq!(chats.summary(&HashSet::new()), Some(json!({ "chats": [], "working": true })));
        assert!(!chats.observe(&json!({ "type": "conversation-invalidated", "agentId": "a", "revision": 1 })));
        assert!(chats.observe(&json!({ "type": "turn-completed", "agentId": "a", "threadId": "ta", "turnId": "1" })));
        assert_eq!(shown(&chats), [pair("a", false)]);
    }

    #[test]
    fn a_muted_chat_does_not_count_but_its_question_does() {
        let mut chats = chats();
        let muted = HashSet::from(["a".to_string(), "b".to_string()]);
        assert_eq!(chats.summary(&muted), None);
        chats.observe(&json!({ "type": "approval", "approval": { "requestId": "r", "agentId": "a", "threadId": "ta" } }));
        assert_eq!(chats.summary(&muted).map(|summary| summary["chats"][0]["waiting"].clone()), Some(json!(true)));
    }

    #[test]
    fn shows_nothing_of_a_chat_that_the_member_cannot_see() {
        let mut chats = chats();
        chats.set_reads(&json!({ "secret": { "unreadCount": 5 } }));
        chats.observe(&json!({ "type": "prompt", "agentId": "secret", "threadId": "t", "requestId": 2 }));
        assert_eq!(chats.summary(&HashSet::new()), None);
    }

    #[test]
    fn leaves_out_hidden_and_archived_chats() {
        let mut chats = chats();
        chats.set_hidden(&json!({ "agents": [{ "agentId": "a" }] }));
        chats.set_archived(&json!({ "agents": ["b"], "channels": [] }));
        assert_eq!(chats.summary(&HashSet::new()), None);
    }

    #[test]
    fn a_group_chat_shows_its_unread_and_its_question() {
        let mut chats = chats();
        chats.set_reads(&json!({}));
        let channel = json!({ "id": "g", "name": "Team", "unreadCount": 3, "archived": false,
            "threads": [{ "agentId": "a", "threadId": "tg" }] });
        chats.set_channels(&json!([channel]));
        assert_eq!(shown(&chats), [pair("g", false)]);
        chats.observe(&json!({ "type": "prompt", "agentId": "a", "threadId": "tg", "requestId": 3 }));
        assert_eq!(shown(&chats), [pair("g", true)]);
    }

    #[test]
    fn a_snapshot_replaces_the_turns_and_requests() {
        let mut chats = chats();
        chats.set_reads(&json!({}));
        chats.observe(&json!({ "type": "prompt", "agentId": "a", "threadId": "ta", "requestId": 1 }));
        chats.observe(&json!({ "type": "runtime-snapshot", "snapshot": {
            "activeTurns": [], "work": [],
            "pendingPrompts": [{ "agentId": "b", "threadId": "tb", "requestId": 2 }] } }));
        assert_eq!(shown(&chats), [pair("b", true)]);
        chats.clear_live();
        assert_eq!(chats.summary(&HashSet::new()), None);
    }

    struct Cipher;
    impl crate::store::TokenCipher for Cipher {
        fn encrypt(&self, value: &str) -> crate::error::Outcome<Vec<u8>> {
            Ok(value.as_bytes().to_vec())
        }
        fn decrypt(&self, value: &[u8]) -> crate::error::Outcome<String> {
            Ok(String::from_utf8_lossy(value).into_owned())
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_older_host_is_read_and_an_offline_one_shows_nothing() {
        use axum::routing::get;
        let unread = Arc::new(std::sync::atomic::AtomicU64::new(1));
        let count = Arc::clone(&unread);
        let routes = axum::Router::new()
            .route("/v1/compatibility", get(|| async {
                axum::Json(json!({ "appVersion": "0.81.8", "protocol": { "minimum": 1, "maximum": 7 }, "capabilities": [] }))
            }))
            .route("/v1/agents", get(|| async {
                axum::Json(json!([{ "id": "a", "provider": "codex", "name": "Ada", "title": "Helper", "description": "",
                    "notifications": true, "model": "gpt-5.1", "reasoningEffort": "high", "threadId": "t", "workspacePath": "/w",
                    "preview": "", "updatedAt": "2026-01-01T00:00:00.000Z", "avatarSeed": "s", "avatarHue": null, "avatarUrl": null }]))
            }))
            .route("/v1/agents/conversation-reads", get(move || async move {
                axum::Json(json!({ "a": { "unreadCount": count.load(Ordering::SeqCst), "firstUnreadMessageId": null, "throughMessageId": null } }))
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let serving = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });

        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("servers.json");
        let server = json!({
            "id": "host", "name": "Studio", "apiUrl": url, "fingerprint": "f", "username": "max@example.com",
            "encryptedToken": "dG9rZW4=", "remoteDesktopAvailable": false, "logoVersion": null, "role": "member",
        });
        std::fs::write(&path, serde_json::to_vec(&json!({ "version": 1, "activeServerId": "local", "servers": [server] })).unwrap()).unwrap();
        let mut config = crate::manager::ManagerConfig::new(path, Arc::new(Cipher), codebot_app_services::AppServices::default());
        config.app_version = Some("0.81.8".into());
        let manager = crate::manager::RemoteServerManager::new(config);
        manager.initialize().await.unwrap();
        lock(&manager.0.connections).mark_connected("host");
        let attention = || {
            manager.list().into_iter().find(|entry| entry["id"] == "host").and_then(|entry| entry.get("attention").cloned())
        };
        async fn until(check: impl Fn() -> bool) {
            for _ in 0..600 {
                if check() {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            panic!("the summary did not change");
        }

        manager.0.attention_read("host");
        until(|| attention().is_some()).await;
        assert_eq!(attention().unwrap()["chats"], json!([{ "kind": "agent", "id": "a", "name": "Ada", "avatarSeed": "s", "avatarHue": null, "avatarUrl": null,
                "waiting": false }]));

        unread.store(0, Ordering::SeqCst);
        manager.0.attention_event("host", &json!({ "type": "conversation-invalidated", "agentId": "a", "revision": 2 }));
        until(|| attention().is_none()).await;

        unread.store(2, Ordering::SeqCst);
        manager.0.attention_read("host");
        until(|| attention().is_some()).await;
        lock(&manager.0.connections).set_state("host", "offline");
        assert_eq!(attention(), None);
        serving.abort();
    }
}
