#![allow(clippy::result_large_err)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use codebot_app_services::AppServices;
use codebot_host::api_routes::agent_view::TeamAgents;
use codebot_host::api_routes::agents::{Caller, TeamAgentApi};
use codebot_host::api_routes::ServiceFailure;
use codebot_host::api_server::LoopbackTeamApi;
use codebot_host::ports::{IdleRemoteScreen, NoBrowser, TeamApi};
use codebot_servers::error::Outcome;
use codebot_servers::manager::{ManagerConfig, RemoteServerManager, RequestInit};
use codebot_servers::store::TokenCipher;
use codebot_team::auth::TeamRole;
use codebot_team::store::{SharedTeamStore, TeamStore};
use futures_util::future::BoxFuture;
use serde_json::{Value, json};

const PASSWORD: &str = "correct horse battery";
const PROBE: &str = "probe";
const PICKED: &str = "#d6b98c";
const AT: &str = "2026-12-16T23:47:55.010Z";

struct Cipher;
impl TokenCipher for Cipher {
    fn encrypt(&self, value: &str) -> Outcome<Vec<u8>> {
        Ok(value.as_bytes().to_vec())
    }
    fn decrypt(&self, value: &[u8]) -> Outcome<String> {
        Ok(String::from_utf8_lossy(value).into_owned())
    }
}

struct Agents;
#[async_trait]
impl TeamAgents for Agents {
    async fn list_agents(&self) -> Vec<Value> {
        let agent = |id: &str| {
            json!({ "id": id, "provider": "claude", "name": id, "title": "", "description": "", "notifications": true,
                "model": "opus", "reasoningEffort": "high", "threadId": "main", "workspacePath": "/work", "preview": "",
                "updatedAt": AT, "avatarSeed": id, "avatarHue": null, "avatarUrl": null })
        };
        let mut picked = agent("a1");
        picked["avatarColor"] = json!(PICKED);
        picked["chatColor"] = json!(PICKED);
        vec![picked, agent("view-only"), agent("secret"), agent(PROBE)]
    }
    fn has_access(&self) -> bool {
        true
    }
    fn level(&self, _member_id: &str, role: &str, agent_id: &str) -> String {
        match (role, agent_id) {
            ("owner", _) => "manage",
            (_, "a1" | PROBE) => "chat",
            (_, "view-only") => "view",
            _ => "none",
        }
        .into()
    }
}

struct Threads(Mutex<Value>);
impl TeamAgentApi for Threads {
    fn call<'a>(&'a self, channel: &'a str, _payload: Value) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
        Box::pin(async move {
            match channel {
                "agent:tasks:read" => Ok(self.0.lock().unwrap().clone()),
                "agent:list" => Ok(json!(Agents.list_agents().await)),
                "agent:get-runtime-snapshot" => Err(ServiceFailure::Failed("not used".into())),
                _ => Ok(json!([])),
            }
        })
    }
    fn call_as<'a>(
        &'a self,
        channel: &'a str,
        payload: Value,
        _caller: &'a Caller,
    ) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
        self.call(channel, payload)
    }
    fn channels<'a>(
        &'a self,
        op: &'a str,
        payload: Value,
        _caller: &'a Caller,
    ) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
        let members = match (op, payload.as_str()) {
            ("get", Some("c-open")) => json!([{ "agentId": "a1" }]),
            ("get", Some("c-both")) => json!([{ "agentId": "secret" }, { "agentId": "view-only" }]),
            ("get", Some("c-secret")) => json!([{ "agentId": "secret" }]),
            _ => return Box::pin(async { Ok(Value::Null) }),
        };
        Box::pin(async move { Ok(json!({ "id": payload, "members": members })) })
    }
    fn agent_for_request(&self, _request_id: Value) -> BoxFuture<'_, Option<String>> {
        Box::pin(async { None })
    }
    fn prepare_attachment(
        &self,
        _name: String,
        _mime_type: String,
        _bytes: Vec<u8>,
    ) -> BoxFuture<'_, Result<Value, ServiceFailure>> {
        Box::pin(async { Err(ServiceFailure::Failed("not used".into())) })
    }
    fn discard_attachment(&self, _id: String) -> BoxFuture<'_, Result<(), ServiceFailure>> {
        Box::pin(async { Ok(()) })
    }
    fn resolve_avatar(&self, _agent_id: String) -> BoxFuture<'_, Option<Value>> {
        Box::pin(async { None })
    }
    fn resolve_attachment(&self, _id: String) -> BoxFuture<'_, Result<Option<Value>, ServiceFailure>> {
        Box::pin(async { Ok(None) })
    }
    fn accept_with_phone(
        &self,
        _request_id: Value,
        _owner: bool,
        _phone: Value,
    ) -> BoxFuture<'_, Result<(), ServiceFailure>> {
        Box::pin(async { Ok(()) })
    }
}

struct Host {
    _folder: tempfile::TempDir,
    api: LoopbackTeamApi,
    threads: Arc<Threads>,
    port: u16,
}

async fn host() -> Host {
    let folder = tempfile::tempdir().expect("a folder");
    let mut store = TeamStore::open(folder.path().join("codebot-team-server-v2.json"));
    store.initialize().expect("initialize");
    store.configure("Test Server", "owner", PASSWORD).expect("configure");
    let invite = store.create_invite(TeamRole::Member, None, false).expect("an invite");
    store.accept_invite(&invite.token, "member", PASSWORD).expect("a member");
    let screen = Arc::new(IdleRemoteScreen::new("darwin", false, false, None));
    let api = LoopbackTeamApi::new(SharedTeamStore::new(store), screen, Arc::new(NoBrowser), None, None);
    let threads = Arc::new(Threads(Mutex::new(Value::Null)));
    api.install_routes(|routes| {
        routes.set_agents(Arc::new(Agents));
        routes.set_chat_agents(Arc::clone(&threads) as Arc<dyn TeamAgentApi>);
    });
    let port = api.start().await.expect("start").expect("a port");
    Host { _folder: folder, api, threads, port }
}

struct Computer {
    _folder: tempfile::TempDir,
    manager: RemoteServerManager,
    server_id: String,
    seen: Arc<Mutex<Vec<Value>>>,
}

impl Computer {
    async fn joined(host: &Host, username: &str) -> Self {
        let folder = tempfile::tempdir().expect("a folder");
        let mut config =
            ManagerConfig::new(folder.path().join("servers.json"), Arc::new(Cipher), AppServices::default());
        config.app_version = Some("1.2.3".into());
        let manager = RemoteServerManager::new(config);
        let seen: Arc<Mutex<Vec<Value>>> = Arc::default();
        let events = Arc::clone(&seen);
        manager
            .hub()
            .subscribe(move |name, args| {
                if name == "agent" {
                    events.lock().unwrap().push(args[1].clone());
                }
            })
            .keep();
        let identity = host.api.store().lock().identity().expect("an identity");
        manager.start_event_connections().await;
        manager
            .attach_local_server(&json!({
                "serverId": identity.server_id,
                "apiUrl": format!("http://127.0.0.1:{}", host.port),
                "fingerprint": identity.fingerprint,
                "publicKey": identity.public_key,
                "username": username,
                "password": PASSWORD,
            }))
            .await
            .expect("the computer joins");
        manager.select(&identity.server_id).await.expect("the server opens");
        let computer = Self { _folder: folder, manager, server_id: identity.server_id, seen };
        for _ in 0..600 {
            host.api.agent_event(&delta(PROBE, 1), None);
            tokio::time::sleep(Duration::from_millis(50)).await;
            if computer.probed() {
                return computer;
            }
        }
        panic!("no live event reached the joined computer");
    }

    fn probed(&self) -> bool {
        self.seen.lock().unwrap().iter().any(|event| event["agentId"] == json!(PROBE))
    }

    fn of(&self, kind: &str) -> Vec<Value> {
        self.seen.lock().unwrap().iter().filter(|event| event["type"] == json!(kind) && event["agentId"] != json!(PROBE)).cloned().collect()
    }

    async fn wait(&self, kind: &str, count: usize) -> Vec<Value> {
        for _ in 0..1500 {
            if self.of(kind).len() >= count {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let events = self.of(kind);
        assert_eq!(events.len(), count, "{kind}");
        events
    }
}

fn message(id: &str, author: &str, text: &str) -> Value {
    json!({ "id": id, "turnId": "u1", "author": author, "text": text, "createdAt": AT, "status": "completed" })
}

fn conversation(agent_id: &str, revision: u64, messages: Value) -> Value {
    json!({ "agentId": agent_id, "threadId": "th1", "activeTurnId": "u1", "revision": revision, "messages": messages })
}

fn delta(agent_id: &str, revision: u64) -> Value {
    json!({ "type": "agent-task-conversation-delta", "taskId": "t1", "agentId": agent_id, "threadId": "th1",
        "turnId": "u1", "messageId": "m4", "delta": "x", "createdAt": AT, "revision": revision })
}

fn thread(agent_id: &str, state: &str) -> Value {
    json!({ "type": "agent-tasks-changed", "snapshot": { "agentId": agent_id, "limit": 2, "tasks": [{
        "id": "t1", "agentId": agent_id, "threadId": "th1", "origin": "user", "title": "Do", "state": state,
        "outcome": null, "hold": null, "activeTurnId": "u1", "progress": null, "error": null,
        "queuedMessages": [], "createdAt": AT, "updatedAt": AT, "closedAt": null,
    }] } })
}

fn card() -> Value {
    let mut card = message("m2", "assistant", "");
    card["itemType"] = json!("subagents");
    card["subagents"] = json!([{
        "id": "s1", "title": "Look", "agentType": "Explore", "prompt": "Look", "status": "running",
        "steps": [{ "id": "p1", "kind": "read", "text": "file.rs" }],
        "error": null, "startedAt": AT, "endedAt": null,
    }]);
    card
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_thread_of_the_host_shows_live_on_a_joined_computer() {
    let host = host().await;
    let computer = Computer::joined(&host, "owner").await;

    host.api.agent_event(&thread("a1", "running"), None);
    assert_eq!(computer.wait("agent-tasks-changed", 1).await[0]["snapshot"]["tasks"][0]["state"], json!("running"));

    let messages = json!([message("m1", "user", "Sent from the host"), card(), message("m3", "assistant", "Answer")]);
    let snapshot = conversation("a1", 1, messages);
    host.api.agent_event(&json!({ "type": "agent-task-conversation", "taskId": "t1", "snapshot": snapshot }), None);
    let shown = &computer.wait("agent-task-conversation", 1).await[0];
    assert_eq!(shown["taskId"], json!("t1"));
    assert_eq!(shown["snapshot"]["messages"][0]["text"], json!("Sent from the host"));
    assert_eq!(shown["snapshot"]["messages"][1]["subagents"][0]["steps"][0]["text"], json!("file.rs"));
    assert_eq!(shown["snapshot"]["messages"][2]["text"], json!("Answer"));

    for revision in 2..302 {
        host.api.agent_event(&delta("a1", revision), None);
    }
    let deltas = computer.wait("agent-task-conversation-delta", 300).await;
    let revisions: Vec<u64> = deltas.iter().filter_map(|delta| delta["revision"].as_u64()).collect();
    assert_eq!(revisions, (2..302).collect::<Vec<u64>>());

    *host.threads.0.lock().unwrap() = snapshot.clone();
    let read = RequestInit::post(json!({ "agentId": "a1", "taskId": "t1" }));
    let opened = computer
        .manager
        .request(&computer.server_id, "/v1/agent-tasks/read", &(Arc::new(Ok) as _), read)
        .await
        .expect("the thread opens");
    assert_eq!(opened["messages"], shown["snapshot"]["messages"]);
    computer.manager.stop().await;
    host.api.stop().await.expect("stop");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_member_gets_no_event_of_an_agent_that_the_member_cannot_see() {
    let host = host().await;
    let owner = Computer::joined(&host, "owner").await;
    let member = Computer::joined(&host, "member").await;
    let talk = |agent: &str| json!({ "type": "agent-task-conversation", "taskId": "t1",
        "snapshot": conversation(agent, 1, json!([message("m1", "user", "Hi")])) });
    let by_agent = |agent: &str| {
        let mut events = vec![thread(agent, "running"), talk(agent), delta(agent, 1)];
        events.extend(
            ["message-pins-changed", "skills-changed", "agent-session-settings-changed", "routine-flows-changed"]
                .map(|kind| json!({ "type": kind, "agentId": agent })),
        );
        events.push(json!({ "type": "workflows-changed", "workflowId": format!("w-{agent}"), "agentId": agent }));
        events
    };
    for event in by_agent("secret") {
        host.api.agent_event(&event, None);
    }
    for kind in ["channels-changed", "channel-memories-changed", "channel-routines-changed"] {
        host.api.agent_event(&json!({ "type": kind, "channelId": "c1", "revision": 1 }), None);
    }
    host.api.agent_event(&json!({ "type": "workflows-changed", "workflowId": "w-none" }), None);
    host.api.agent_event(&json!({ "type": "crm-changed" }), None);
    let owner_id = host.api.store().lock().owner_member_id().expect("an owner");
    let reminder = json!({ "type": "leftover-reminder", "kind": "job-ask", "provider": "claude", "leftPercent": 50,
        "resetsAt": null, "job": "Nightly" });
    host.api.agent_event(&reminder, Some(&owner_id));
    let hidden = json!([{ "agentId": "a1", "hiddenAt": AT }, { "agentId": "secret", "hiddenAt": AT }]);
    host.api.agent_event(&json!({ "type": "hidden-agents-changed", "agents": hidden }), None);
    for event in by_agent("a1") {
        host.api.agent_event(&event, None);
    }
    host.api.agent_event(&json!({ "type": "workflow-folders-changed" }), None);

    for (computer, agents, all) in [(&owner, 2, 1), (&member, 1, 0)] {
        computer.wait("workflow-folders-changed", 1).await;
        for event in by_agent("a1") {
            let kind = event["type"].as_str().unwrap();
            let extra = if kind == "workflows-changed" { all } else { 0 };
            let events = computer.wait(kind, agents + extra).await;
            let names_secret = serde_json::to_string(&events).unwrap().contains("secret");
            assert_eq!(names_secret, all == 1, "{kind}");
        }
        let list = computer.wait("hidden-agents-changed", 1).await;
        assert_eq!(list[0]["agents"].as_array().map(Vec::len), Some(agents));
        for kind in
            ["channels-changed", "channel-memories-changed", "channel-routines-changed", "crm-changed", "leftover-reminder"]
        {
            computer.wait(kind, all).await;
        }
        computer.manager.stop().await;
    }
    host.api.stop().await.expect("stop");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_member_gets_the_whole_live_event_of_an_agent_that_the_member_sees() {
    let host = host().await;
    let owner = Computer::joined(&host, "owner").await;
    let member = Computer::joined(&host, "member").await;
    let queue = |agent: &str| json!({ "type": "queue-changed", "snapshot": { "agentId": agent, "deliveries": [{
        "id": "d1", "messageId": "m9", "recipientAgentId": agent, "sender": { "kind": "user" }, "text": "Next",
        "attachments": [], "replyToMessageId": null, "status": "queued", "position": 1, "turnId": null, "error": null,
        "createdAt": AT,
    }] } });
    let talk = |agent: &str| {
        let messages = json!([message("m1", "user", "Sent"), card(), message("m3", "assistant", "Answer")]);
        json!({ "type": "conversation", "snapshot": conversation(agent, 4, messages) })
    };
    for agent in ["secret", "unknown", "a1", "view-only"] {
        for event in [talk(agent), queue(agent), thread(agent, "running")] {
            host.api.agent_event(&event, None);
        }
    }
    let texts = |events: Vec<Value>| -> Vec<Value> {
        events.iter().map(|event| json!([event["snapshot"]["agentId"], event["snapshot"]["messages"][0]["text"]])).collect()
    };
    let talks = texts(member.wait("conversation", 2).await);
    assert_eq!(talks, [json!(["a1", "Sent"]), json!(["view-only", "Sent"])], "the chat keeps its messages");
    host.api.agent_event(&json!({ "type": "sidebar-layout-changed", "layout": {
        "revision": 1, "sections": [{ "id": "s1", "name": "Work" }], "order": ["people", "s1", "unassigned"],
        "agentAssignments": { "a1": "s1", "secret": "s1" }, "agentOrder": ["secret", "a1"],
    } }), None);
    host.api.agent_event(&json!({ "type": "workflow-folders-changed" }), None);
    owner.wait("workflow-folders-changed", 1).await;
    member.wait("workflow-folders-changed", 1).await;

    for kind in ["conversation", "queue-changed", "agent-tasks-changed"] {
        let all = owner.of(kind);
        let agent = |event: &Value| event["snapshot"]["agentId"].as_str().unwrap_or_default().to_string();
        let visible: Vec<Value> =
            all.into_iter().filter(|event| matches!(agent(event).as_str(), "a1" | "view-only")).collect();
        assert_eq!(visible.len(), 2, "the owner gets the events: {kind}");
        assert_eq!(member.of(kind), visible, "{kind}");
    }
    let layouts: Vec<Value> = ["sidebar-folders-changed", "sidebar-layout-changed"].iter().flat_map(|kind| member.of(kind)).collect();
    let layout = &layouts.first().expect("the layout")["layout"];
    assert_eq!(layout["sections"][0]["name"], json!("Work"));
    assert_eq!(layout["agentOrder"], json!(["a1"]));
    assert_eq!(layout["agentAssignments"], json!({ "a1": "s1" }));
    for computer in [owner, member] {
        computer.manager.stop().await;
    }
    host.api.stop().await.expect("stop");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_member_gets_the_events_of_the_channels_that_the_member_sees() {
    let host = host().await;
    let owner = Computer::joined(&host, "owner").await;
    let member = Computer::joined(&host, "member").await;
    let all = ["c-secret", "c-unknown", "c-open", "c-both"];
    let kinds = ["channels-changed", "channel-memories-changed", "channel-routines-changed"];
    for kind in kinds {
        for (index, channel) in all.iter().enumerate() {
            host.api.agent_event(&json!({ "type": kind, "channelId": channel, "revision": index }), None);
        }
    }
    for kind in kinds {
        let ids = |events: Vec<Value>| -> Vec<String> {
            events.iter().filter_map(|event| event["channelId"].as_str().map(str::to_string)).collect()
        };
        assert_eq!(ids(owner.wait(kind, 4).await), all, "{kind}");
        assert_eq!(ids(member.wait(kind, 2).await), ["c-open", "c-both"], "{kind}");
    }
    for computer in [owner, member] {
        computer.manager.stop().await;
    }
    host.api.stop().await.expect("stop");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_agent_keeps_its_saved_colors_on_a_joined_computer() {
    let host = host().await;
    let computer = Computer::joined(&host, "owner").await;
    for _ in 0..3 {
        let agents = Agents.list_agents().await;
        host.api.agent_event(&json!({ "type": "agents-changed", "agents": agents }), None);
        tokio::time::sleep(Duration::from_millis(300)).await;
    }

    let rosters = computer.of("agents-changed");
    assert!(!rosters.is_empty(), "no roster reached the joined computer");
    let looks = |agents: &Value| -> Vec<(Value, Value, Value)> {
        agents
            .as_array()
            .expect("agents")
            .iter()
            .filter(|agent| agent["id"] == "a1" || agent["id"] == "view-only")
            .map(|agent| (agent["id"].clone(), agent["avatarColor"].clone(), agent["chatColor"].clone()))
            .collect()
    };
    let saved = vec![(json!("a1"), json!(PICKED), json!(PICKED)), (json!("view-only"), Value::Null, Value::Null)];
    for roster in &rosters {
        assert_eq!(looks(&roster["agents"]), saved);
    }

    let listed = computer
        .manager
        .request(&computer.server_id, "/v1/agents", &(Arc::new(Ok) as _), RequestInit::default())
        .await
        .expect("the agents");
    assert_eq!(looks(&listed), saved);
    computer.manager.stop().await;
    host.api.stop().await.expect("stop");
}
