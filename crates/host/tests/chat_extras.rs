//! The chat actions of another computer (`api_routes/chat_extras.rs`) through the Team API of a real loopback socket:
//! the capabilities are advertised, each route calls the local agent channel with the IPC payload, and the access
//! checks refuse an unknown agent.
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use codebot_host::api_routes::ServiceFailure;
use codebot_host::api_routes::agent_view::TeamAgents;
use codebot_host::api_routes::agents::{Caller, TeamAgentApi};
use codebot_host::api_server::LoopbackTeamApi;
use codebot_host::ports::{BoxFuture, IdleRemoteScreen, NoBrowser, TeamApi};
use codebot_team::store::{SharedTeamStore, TeamStore};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const OWNER: &str = "owner";
const PASSWORD: &str = "correct horse battery";

async fn send(port: u16, method: &str, target: &str, headers: &[(&str, &str)], body: Option<&str>) -> (u16, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.expect("connect");
    let mut head = format!("{method} {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n");
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    if let Some(body) = body {
        head.push_str(&format!("Content-Type: application/json\r\nContent-Length: {}\r\n", body.len()));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await.expect("write head");
    if let Some(body) = body {
        stream.write_all(body.as_bytes()).await.expect("write body");
    }
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.expect("read");
    let text = String::from_utf8_lossy(&raw).to_string();
    let (head, body) = text.split_once("\r\n\r\n").expect("a head");
    let status = head.split(' ').nth(1).and_then(|code| code.parse().ok()).expect("status");
    (status, body.to_string())
}

struct Agents(Option<&'static str>);

#[async_trait]
impl TeamAgents for Agents {
    async fn list_agents(&self) -> Vec<Value> {
        vec![json!({
            "id": "a1",
            "provider": "codex",
            "name": "Ada",
            "title": "Helper",
            "description": "d",
            "notifications": true,
            "model": "gpt-5.1",
            "reasoningEffort": "high",
            "threadId": "thread-a1",
            "workspacePath": "/w",
            "preview": "hi",
            "updatedAt": "2026-11-01T10:00:00.000Z",
            "avatarSeed": "seed:1",
            "avatarHue": 30,
            "avatarUrl": null
        })]
    }
    fn has_access(&self) -> bool {
        self.0.is_some()
    }
    fn level(&self, _: &str, _: &str, _: &str) -> String {
        self.0.unwrap_or("manage").into()
    }
}

#[derive(Default)]
struct Chat {
    calls: Mutex<Vec<(String, Value)>>,
}

impl TeamAgentApi for Chat {
    fn call<'a>(&'a self, channel: &'a str, payload: Value) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
        self.calls.lock().unwrap().push((channel.to_string(), payload));
        let answer = match channel {
            "agent:hidden:list" => json!({ "agents": [{ "agentId": "a1", "hiddenAt": "2026-12-15T00:00:00.000Z" }] }),
            "agent:ask-side-question" => json!("The answer."),
            "agent:checker:list" | "agent:checker:start" | "agent:checker:control" => json!({ "checkers": [] }),
            "agent:read-chat-rewind" => json!({ "offer": null, "undo": null }),
            "agent:rewind-chat" => json!({ "rewindId": "r1", "messageCount": 3 }),
            "agent:undo-chat-rewind" => {
                let ended = codebot_host::texts::text("error.backend.chatRewindUndoEnded");
                return Box::pin(async move { Err(ServiceFailure::Failed(ended)) });
            }
            "agent:set-message-pinned" => json!({ "agentId": "a1", "pins": [] }),
            "agent:list-waits" => json!({ "agentId": "a1", "waits": [{ "id": "w1", "agentId": "a1", "note": "", "requestMessageId": "m1", "requestText": "x".repeat(3_000), "routineId": null, "createdAt": "2026-01-01T00:00:00Z", "wokenAt": null, "wakeDeliveryId": null }] }),
            _ => Value::Null,
        };
        Box::pin(async move { Ok(answer) })
    }
    fn call_as<'a>(&'a self, channel: &'a str, payload: Value, _: &'a Caller) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
        self.call(channel, payload)
    }
    fn channels<'a>(&'a self, _: &'a str, _: Value, _: &'a Caller) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
        Box::pin(async { Ok(Value::Null) })
    }
    fn agent_for_request(&self, _: Value) -> BoxFuture<'_, Option<String>> {
        Box::pin(async { None })
    }
    fn prepare_attachment(&self, _: String, _: String, _: Vec<u8>) -> BoxFuture<'_, Result<Value, ServiceFailure>> {
        Box::pin(async { Ok(Value::Null) })
    }
    fn discard_attachment(&self, _: String) -> BoxFuture<'_, Result<(), ServiceFailure>> {
        Box::pin(async { Ok(()) })
    }
    fn resolve_avatar(&self, _: String) -> BoxFuture<'_, Option<Value>> {
        Box::pin(async { None })
    }
    fn resolve_attachment(&self, _: String) -> BoxFuture<'_, Result<Option<Value>, ServiceFailure>> {
        Box::pin(async { Ok(None) })
    }
    fn attachment_owners(
        &self,
        _: String,
    ) -> BoxFuture<'_, Result<codebot_host::api_routes::agents::AttachmentOwners, ServiceFailure>> {
        Box::pin(async { Ok(Default::default()) })
    }
    fn accept_with_phone(&self, _: Value, _: bool, _: Value) -> BoxFuture<'_, Result<(), ServiceFailure>> {
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_chat_actions_of_another_computer_reach_the_agent_channels() {
    let folder = tempfile::tempdir().expect("a folder");
    let mut store = TeamStore::open(folder.path().join("codebot-team-server-v2.json"));
    store.initialize().expect("initialize");
    store.configure("Test Server", OWNER, PASSWORD).expect("configure");
    let api = LoopbackTeamApi::new(
        SharedTeamStore::new(store),
        Arc::new(IdleRemoteScreen::new("darwin", false, false, None)),
        Arc::new(NoBrowser),
        None,
        None,
    );
    let chat = Arc::new(Chat::default());
    let installed = Arc::clone(&chat);
    api.install_routes(move |routes| {
        routes.set_agents(Arc::new(Agents(None)));
        routes.set_chat_agents(installed);
    });
    let port = api.start().await.expect("start").expect("a port");

    let login = json!({ "username": OWNER, "password": PASSWORD }).to_string();
    let base = [("CodeBot-Protocol-Version", "9"), ("CodeBot-App-Version", "1.2.3")];
    let (status, body) = send(port, "POST", "/v1/auth/login", &base, Some(&login)).await;
    assert_eq!(status, 200, "{body}");
    let token: Value = serde_json::from_str(&body).unwrap();
    let bearer = format!("Bearer {}", token["sessionToken"].as_str().unwrap());
    let capabilities = "context-reset-v1,context-compact-v1,chat-history-v1,message-delete-v1,message-pins-v1,agent-hidden-v1,agent-waits-v1,side-question-v1";
    let headers = [
        ("CodeBot-Protocol-Version", "9"),
        ("CodeBot-App-Version", "1.2.3"),
        ("CodeBot-Capabilities", capabilities),
        ("Authorization", bearer.as_str()),
    ];
    let post = |path: &'static str, body: Value| {
        let headers = headers;
        async move { send(port, "POST", path, &headers, Some(&body.to_string())).await }
    };

    let (status, body) = post("/v1/agent-context/clear", json!({ "agentId": "a1" })).await;
    assert_eq!((status, body.trim()), (200, "{}"));
    let (status, _) = post("/v1/agent-context/compact-task", json!({ "agentId": "a1", "taskId": "t1" })).await;
    assert_eq!(status, 200);
    let (status, _) = post("/v1/agent-history/delete", json!({ "agentId": "a1" })).await;
    assert_eq!(status, 200);
    let (status, _) = post("/v1/messages/delete", json!({ "agentId": "a1", "messageId": "m1" })).await;
    assert_eq!(status, 200);
    let (status, body) = post("/v1/message-pins/set", json!({ "agentId": "a1", "taskId": null, "messageId": "m1", "pinned": true })).await;
    assert_eq!(status, 200, "{body}");
    let (status, body) = post("/v1/hidden-agents", json!({})).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["agents"][0]["agentId"], json!("a1"));
    let (status, body) = post("/v1/agent-waits/list", json!({ "agentId": "a1" })).await;
    assert_eq!(status, 200, "{body}");
    let waits: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(waits["waits"][0]["requestText"].as_str().unwrap().len(), 2_000);
    let (status, body) = post("/v1/side-questions/ask", json!({ "agentId": "a1", "question": "Why?", "earlier": [] })).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap(), json!({ "answer": "The answer." }));
    // An agent the host does not list is not found, and no channel runs for it.
    let before = chat.calls.lock().unwrap().len();
    let (status, _) = post("/v1/agent-context/clear", json!({ "agentId": "nobody" })).await;
    assert_eq!(status, 404);
    assert_eq!(chat.calls.lock().unwrap().len(), before);

    let calls = chat.calls.lock().unwrap().clone();
    let channels: Vec<&str> = calls.iter().map(|(channel, _)| channel.as_str()).collect();
    assert_eq!(
        channels,
        [
            "agent:clear-context",
            "agent:tasks:compact-context",
            "agent:delete-history",
            "agent:delete-conversation-message",
            "agent:set-message-pinned",
            "agent:hidden:list",
            "agent:list-waits",
            "agent:ask-side-question",
        ]
    );
    assert_eq!(calls[0].1, json!("a1"));
    assert_eq!(calls[1].1, json!({ "agentId": "a1", "taskId": "t1" }));
    assert_eq!(calls[4].1, json!({ "agentId": "a1", "messageId": "m1", "pinned": true }));
    api.stop().await.expect("stop");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_checker_of_another_computer_needs_the_right_to_message_the_agent() {
    for (level, wanted) in [("view", 403), ("chat", 200), ("manage", 200)] {
        let folder = tempfile::tempdir().expect("a folder");
        let mut store = TeamStore::open(folder.path().join("codebot-team-server-v2.json"));
        store.initialize().expect("initialize");
        store.configure("Test Server", OWNER, PASSWORD).expect("configure");
        let api = LoopbackTeamApi::new(
            SharedTeamStore::new(store),
            Arc::new(IdleRemoteScreen::new("darwin", false, false, None)),
            Arc::new(NoBrowser),
            None,
            None,
        );
        let chat = Arc::new(Chat::default());
        let installed = Arc::clone(&chat);
        api.install_routes(move |routes| {
            routes.set_agents(Arc::new(Agents(Some(level))));
            routes.set_chat_agents(installed);
        });
        let port = api.start().await.expect("start").expect("a port");
        let login = json!({ "username": OWNER, "password": PASSWORD }).to_string();
        let base = [("CodeBot-Protocol-Version", "9"), ("CodeBot-App-Version", "1.2.3")];
        let (status, body) = send(port, "POST", "/v1/auth/login", &base, Some(&login)).await;
        assert_eq!(status, 200, "{body}");
        let token: Value = serde_json::from_str(&body).unwrap();
        let bearer = format!("Bearer {}", token["sessionToken"].as_str().unwrap());
        let headers = [
            ("CodeBot-Protocol-Version", "9"),
            ("CodeBot-App-Version", "1.2.3"),
            ("CodeBot-Capabilities", "agent-checker-v1"),
            ("Authorization", bearer.as_str()),
        ];
        let start = json!({ "agentId": "a1", "message": "Are you done?", "intervalMinutes": 10, "onDone": true }).to_string();
        let control = json!({ "agentId": "a1", "checkerId": "c1", "action": "stop" }).to_string();
        let list = json!({ "agentId": "a1" }).to_string();
        for (path, input) in [("/v1/agent-checkers/start", &start), ("/v1/agent-checkers/control", &control), ("/v1/agent-checkers/list", &list)] {
            let (status, body) = send(port, "POST", path, &headers, Some(input)).await;
            assert_eq!(status, wanted, "{level} {path} {body}");
        }
        let older = [headers[0], headers[1], headers[3]];
        let (status, _) = send(port, "POST", "/v1/agent-checkers/start", &older, Some(&start)).await;
        assert_eq!(status, 400);
        let channels: Vec<String> = chat.calls.lock().unwrap().iter().map(|(channel, _)| channel.clone()).collect();
        if wanted == 200 {
            assert_eq!(channels, ["agent:checker:start", "agent:checker:control", "agent:checker:list"]);
        } else {
            assert!(channels.is_empty(), "{channels:?}");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_computer_goes_back_in_a_chat_with_the_right_to_message_the_agent() {
    for (level, wanted) in [("view", 403), ("chat", 200), ("manage", 200)] {
        let folder = tempfile::tempdir().expect("a folder");
        let mut store = TeamStore::open(folder.path().join("codebot-team-server-v2.json"));
        store.initialize().expect("initialize");
        store.configure("Test Server", OWNER, PASSWORD).expect("configure");
        let api = LoopbackTeamApi::new(
            SharedTeamStore::new(store),
            Arc::new(IdleRemoteScreen::new("darwin", false, false, None)),
            Arc::new(NoBrowser),
            None,
            None,
        );
        let chat = Arc::new(Chat::default());
        let installed = Arc::clone(&chat);
        api.install_routes(move |routes| {
            routes.set_agents(Arc::new(Agents(Some(level))));
            routes.set_chat_agents(installed);
        });
        let port = api.start().await.expect("start").expect("a port");
        let login = json!({ "username": OWNER, "password": PASSWORD }).to_string();
        let base = [("CodeBot-Protocol-Version", "10"), ("CodeBot-App-Version", "1.2.3")];
        let (status, body) = send(port, "POST", "/v1/auth/login", &base, Some(&login)).await;
        assert_eq!(status, 200, "{body}");
        let token: Value = serde_json::from_str(&body).unwrap();
        let bearer = format!("Bearer {}", token["sessionToken"].as_str().unwrap());
        let headers = [
            ("CodeBot-Protocol-Version", "10"),
            ("CodeBot-App-Version", "1.2.3"),
            ("CodeBot-Capabilities", "chat-rewind-v1"),
            ("Authorization", bearer.as_str()),
        ];
        let read = json!({ "agentId": "a1", "messageId": "m1" }).to_string();
        let undo = json!({ "agentId": "a1", "rewindId": "r1" }).to_string();
        let ended = if wanted == 200 { 409 } else { wanted };
        for (path, input, wanted) in
            [("/v1/chat-rewind/read", &read, wanted), ("/v1/chat-rewind/run", &read, wanted), ("/v1/chat-rewind/undo", &undo, ended)]
        {
            let (status, body) = send(port, "POST", path, &headers, Some(input)).await;
            assert_eq!(status, wanted, "{level} {path} {body}");
        }
        let older = [headers[0], headers[1], headers[3]];
        let (status, _) = send(port, "POST", "/v1/chat-rewind/run", &older, Some(&read)).await;
        assert_eq!(status, 400);
        let calls = chat.calls.lock().unwrap().clone();
        if wanted == 200 {
            let channels: Vec<&str> = calls.iter().map(|(channel, _)| channel.as_str()).collect();
            assert_eq!(channels, ["agent:read-chat-rewind", "agent:rewind-chat", "agent:undo-chat-rewind"]);
            assert_eq!(calls[1].1, json!({ "agentId": "a1", "messageId": "m1", "rewindAny": level == "manage" }));
        } else {
            assert!(calls.is_empty(), "{calls:?}");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_computer_stops_background_work_only_with_the_right_to_manage_the_agent() {
    for (level, wanted) in [("view", 403), ("chat", 403), ("manage", 200)] {
        let folder = tempfile::tempdir().expect("a folder");
        let mut store = TeamStore::open(folder.path().join("codebot-team-server-v2.json"));
        store.initialize().expect("initialize");
        store.configure("Test Server", OWNER, PASSWORD).expect("configure");
        let api = LoopbackTeamApi::new(
            SharedTeamStore::new(store),
            Arc::new(IdleRemoteScreen::new("darwin", false, false, None)),
            Arc::new(NoBrowser),
            None,
            None,
        );
        let chat = Arc::new(Chat::default());
        let installed = Arc::clone(&chat);
        api.install_routes(move |routes| {
            routes.set_agents(Arc::new(Agents(Some(level))));
            routes.set_chat_agents(installed);
        });
        let port = api.start().await.expect("start").expect("a port");
        let login = json!({ "username": OWNER, "password": PASSWORD }).to_string();
        let base = [("CodeBot-Protocol-Version", "9"), ("CodeBot-App-Version", "1.2.3")];
        let (status, body) = send(port, "POST", "/v1/auth/login", &base, Some(&login)).await;
        assert_eq!(status, 200, "{body}");
        let token: Value = serde_json::from_str(&body).unwrap();
        let bearer = format!("Bearer {}", token["sessionToken"].as_str().unwrap());
        let headers = [
            ("CodeBot-Protocol-Version", "9"),
            ("CodeBot-App-Version", "1.2.3"),
            ("CodeBot-Capabilities", "agent-background-stop-v1"),
            ("Authorization", bearer.as_str()),
        ];
        let stop = json!({ "agentId": "a1", "taskIds": ["t1"] }).to_string();
        let (status, answer) = send(port, "POST", "/v1/agent-background/stop", &headers, Some(&stop)).await;
        assert_eq!(status, wanted, "{level} {answer}");
        let older = [headers[0], headers[1], headers[3]];
        let (status, _) = send(port, "POST", "/v1/agent-background/stop", &older, Some(&stop)).await;
        assert_eq!(status, 400);
        let calls = chat.calls.lock().unwrap().clone();
        if wanted == 200 {
            assert_eq!(calls, [("agent:stop-subagents".to_string(), json!({ "agentId": "a1", "taskIds": ["t1"] }))]);
        } else {
            assert!(calls.is_empty(), "{calls:?}");
        }
    }
}
