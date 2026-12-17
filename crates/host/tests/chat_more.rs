//! More chat actions of another computer (`api_routes/chat_more.rs`) through the Team API of a real loopback socket:
//! the capabilities are advertised, each route calls the local channel with the IPC payload, and the access checks
//! refuse an unknown agent, a missing capability and a member without the role.
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use codebot_host::api_routes::ServiceFailure;
use codebot_host::api_routes::agent_view::TeamAgents;
use codebot_host::api_routes::agents::{Caller, TeamAgentApi};
use codebot_host::api_routes::app_calls::TeamAppCalls;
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

fn agent() -> Value {
    json!({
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
        "avatarUrl": null,
        "avatarColor": "#0000ff",
        "fastMode": true,
        "ultrafast": true
    })
}

struct Agents;

#[async_trait]
impl TeamAgents for Agents {
    async fn list_agents(&self) -> Vec<Value> {
        vec![agent()]
    }
    fn has_access(&self) -> bool {
        false
    }
    fn level(&self, _: &str, _: &str, _: &str) -> String {
        "manage".into()
    }
}

type Calls = Mutex<Vec<(String, Value)>>;

#[derive(Default)]
struct Chat {
    calls: Calls,
}

impl TeamAgentApi for Chat {
    fn call<'a>(&'a self, channel: &'a str, payload: Value) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
        self.calls.lock().unwrap().push((channel.to_string(), payload));
        let answer = match channel {
            "agent:list" => json!([agent()]),
            "agent:update" => json!({ "id": "a1", "fastMode": false }),
            "agent:create" => {
                let mut made = agent();
                made["id"] = json!("a2");
                made
            }
            "agent:list-active-queues" => json!([
                { "agentId": "a1", "deliveries": [] },
                { "agentId": "a2", "deliveries": vec![json!({}); 201] }
            ]),
            "agent:search-conversation-messages" => json!({ "results": [], "total": 0, "nextCursor": null }),
            "agent:search-conversation-files" => json!({ "results": [], "nextCursor": null }),
            "agent:session-settings:read" => json!({ "agentId": "a1", "providerIdentity": "codex", "pending": false, "overrides": {}, "options": [] }),
            "agent:withdraw-feedback" => json!({ "status": "withdrawn" }),
            "agent:save-skill-suggestion" => json!({ "saved": true }),
            "agent:list-models" => json!([
                { "provider": "codex", "id": "m1", "fastServiceTier": "priority", "steersTurns": true, "listing": "new" },
                { "provider": "claude", "id": "m2", "fastServiceTier": "fast", "listing": "kept" },
                { "provider": "codex", "id": "m3" }
            ]),
            "agent:get-status" => json!({ "providers": [{ "id": "codex", "modelSource": { "kind": "catalog" } }, { "id": "claude" }] }),
            "agent:get-usage" => json!({ "limits": [
                { "id": "codex", "creditsAvailable": true },
                { "id": "codex", "accountId": "a0123456789abcdef", "creditsAvailable": false },
                { "id": "claude" }
            ] }),
            "host:get-analytics" => analytics(0),
            "agent:get-analytics" => analytics(8),
            "agent:get-runtime-snapshot" => json!({ "usageLimits": [{ "agentId": "a1", "resetsAt": null }], "usageLimitedModels": [], "failedModels": [] }),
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

#[derive(Default)]
struct App {
    calls: Calls,
}

impl TeamAppCalls for App {
    fn call<'a>(&'a self, channel: &'a str, payload: Value) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
        self.calls.lock().unwrap().push((channel.to_string(), payload));
        let answer = match channel {
            "agent:admin:get-agent-defaults" => json!({
                "defaults": {
                    "allowAutomation": true, "allowNewChat": true, "quickAcknowledgement": false,
                    "planStartAfterMs": null, "automationRunsPerHour": 4, "commitCoAuthor": true
                },
                "busyMessageMode": "queue",
                "agents": [
                    { "agentId": "a1", "allowAutomation": null, "allowNewChat": null, "quickAcknowledgement": null, "busyMessageMode": null },
                    { "agentId": "x", "allowAutomation": null, "allowNewChat": null, "quickAcknowledgement": null, "busyMessageMode": null }
                ]
            }),
            "agent:admin:list-browser-profiles" => json!({
                "profiles": [{ "id": "0123456789abcdef0123456789abcdef", "name": "Work", "hue": 30, "agentIds": ["a1"], "tabCount": 0 }],
                "sharedAgentIds": []
            }),
            "agent:admin:add-marketplace-agent" => json!({ "id": "a3", "name": "Shop" }),
            "agent:admin:preview-template" => json!({
                "agentId": "a1",
                "name": "Ada",
                "title": "Helper",
                "description": "d",
                "avatarSeed": "seed:1",
                "avatarHue": 30,
                "avatarUrl": "http://127.0.0.1:1/avatar",
                "avatarImage": { "mimeType": "image/png", "bytes": { "$bytes": "iVBO" } },
                "skills": [],
                "routines": [],
                "skillsError": null,
                "publication": null
            }),
            "host-admin:get-skill-learning" => json!({ "mode": "ask", "choices": ["automatic", "ask", "off"] }),
            _ => Value::Null,
        };
        Box::pin(async move { Ok(answer) })
    }
    fn has(&self, _: &str) -> bool {
        true
    }
    fn member_projects_root(&self) -> BoxFuture<'_, Option<std::path::PathBuf>> {
        Box::pin(async { None })
    }
    fn project_call<'a>(&'a self, _: &'a str, _: Value, _: Option<String>, _: Option<Value>) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
        Box::pin(async { Ok(Value::Null) })
    }
}

/// A report of the analytics fixture of the agent host (`mixed` scenario): call 0 is a host report, call 8 the report
/// of agent `a1`.
fn analytics(call: usize) -> Value {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../agent-host/tests/fixtures/analytics.json");
    let text = std::fs::read_to_string(path).expect("the analytics fixture").replace("<started>", "2026-11-16T00:00:00.000Z");
    let fixture: Value = serde_json::from_str(&text).expect("JSON");
    fixture["scenarios"][1]["calls"][call]["result"].clone()
}

fn parsed(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or_else(|_| panic!("JSON: {body}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn more_chat_actions_of_another_computer_reach_the_local_channels() {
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
    let app = Arc::new(App::default());
    let (installed_chat, installed_app) = (Arc::clone(&chat), Arc::clone(&app));
    api.install_routes(move |routes| {
        routes.set_agents(Arc::new(Agents));
        routes.set_chat_agents(installed_chat);
        routes.set_app(installed_app);
    });
    let served = api.served_capabilities();
    for capability in [
        "agent-colors-v1",
        "chat-colors-v1",
        "agent-usage-limit-v1",
        "agent-pending-runtime-v1",
        "agent-active-queues-v1",
        "conversation-file-search-v1",
        "thread-message-search-v1",
        "feedback-withdraw-v1",
        "channel-compact-availability-v1",
        "agent-analytics",
        "host-analytics",
        "model-scoped-usage",
        "usage-credits-v1",
        "provider-model-source-v1",
        "agent-create-operation-v1",
        "browser-secret-handoff",
        "agent-speed-v1",
        "agent-fast-mode-v1",
        "model-steering-v1",
        "model-visibility-kept-v1",
        "model-visibility-v1",
        "model-names-v1",
        "agent-session-settings-v1",
        "skill-learning-v1",
        "agent-defaults-v1",
        "browser-profiles-v1",
        "browser-proxies-v1",
        "agent-install-v1",
        "agent-update-v1",
        "agent-publish-v1",
    ] {
        assert!(served.contains(capability), "advertises {capability}");
    }
    // The vault answer needs the vault of the host.
    assert!(!served.contains("browser-secret-vault-v1"));
    let port = api.start().await.expect("start").expect("a port");

    let login = json!({ "username": OWNER, "password": PASSWORD }).to_string();
    let base = [("CodeBot-Protocol-Version", "10"), ("CodeBot-App-Version", "1.2.3")];
    let (status, body) = send(port, "POST", "/v1/auth/login", &base, Some(&login)).await;
    assert_eq!(status, 200, "{body}");
    let bearer = format!("Bearer {}", parsed(&body)["sessionToken"].as_str().unwrap());
    let capabilities = served.iter().cloned().collect::<Vec<_>>().join(",") + ",workflows-v1";
    let headers = [
        ("CodeBot-Protocol-Version", "10"),
        ("CodeBot-App-Version", "1.2.3"),
        ("CodeBot-Capabilities", capabilities.as_str()),
        ("Authorization", bearer.as_str()),
    ];
    let post = |path: &'static str, body: Value| {
        let headers = headers;
        async move { send(port, "POST", path, &headers, Some(&body.to_string())).await }
    };
    let get = |path: &'static str| {
        let headers = headers;
        async move { send(port, "GET", path, &headers, None).await }
    };

    let (status, body) = post("/v1/agent-colors", json!({})).await;
    assert_eq!((status, parsed(&body)), (200, json!({ "agents": [{ "agentId": "a1", "color": "#0000ff" }] })));
    let (status, body) = post("/v1/agent-colors/set", json!({ "agentId": "a1", "color": "#ff0000" })).await;
    assert_eq!(status, 200, "{body}");
    let (status, body) = post(
        "/v1/agent-usage-limit/switch",
        json!({ "agentId": "a1", "provider": "claude", "model": "opus", "reasoningEffort": "high" }),
    )
    .await;
    assert_eq!((status, body.trim()), (200, "{}"));
    let (status, body) = post("/v1/agent-usage-limit/list", json!({})).await;
    assert_eq!(parsed(&body)["usageLimits"], json!([{ "agentId": "a1", "resetsAt": null }]), "{status}");
    let (status, body) = post("/v1/agent-pending-runtime/update", json!({ "agentId": "a1", "model": "gpt-5.2" })).await;
    assert_eq!(status, 200, "{body}");
    let (status, body) = post("/v1/agent-active-queues/list", json!({ "agentIds": ["a1"] })).await;
    assert_eq!((status, parsed(&body)), (200, json!({ "queues": [{ "agentId": "a1", "deliveries": [] }], "omitted": ["a2"] })));
    let (status, body) = post("/v1/conversation-files/search", json!({ "query": "", "cursor": null, "limit": 500 })).await;
    assert_eq!(status, 200, "{body}");
    let (status, body) =
        post("/v1/messages/search-threads", json!({ "query": "hi", "agentId": "a1", "cursor": null, "limit": 50 })).await;
    assert_eq!(status, 200, "{body}");
    let (status, body) = post("/v1/feedback/withdraw", json!({ "agentId": "a1", "messageId": "m1" })).await;
    assert_eq!((status, parsed(&body)), (200, json!({ "status": "withdrawn" })));
    let (status, body) = post("/v1/skill-suggestions/save", json!({ "agentId": "a1", "messageId": "m1" })).await;
    assert_eq!((status, parsed(&body)), (200, json!({ "saved": true })));
    let (status, body) = post("/v1/agent-speed", json!({ "agentId": "a1" })).await;
    assert_eq!((status, parsed(&body)), (200, json!({ "speed": "ultrafast" })));
    let (status, body) = post("/v1/agent-speed/update", json!({ "agentId": "a1", "speed": "standard" })).await;
    assert_eq!((status, parsed(&body)), (200, json!({ "speed": "standard" })));
    let (status, body) = post("/v1/agent-fast-mode/models", json!({})).await;
    assert_eq!(
        (status, parsed(&body)),
        (200, json!({ "models": [{ "provider": "codex", "id": "m1", "fastServiceTier": "priority" }] }))
    );
    let (_, body) = post("/v1/model-steering/list", json!({})).await;
    assert_eq!(parsed(&body), json!({ "models": [{ "provider": "codex", "id": "m1" }] }));
    let (_, body) = post("/v1/model-visibility/kept", json!({})).await;
    assert_eq!(parsed(&body), json!({ "models": [{ "provider": "claude", "id": "m2" }] }));
    let (_, body) = post("/v1/model-visibility/listing", json!({})).await;
    assert_eq!(parsed(&body), json!({ "models": [{ "provider": "codex", "id": "m1", "listing": "new" }] }));
    let (_, body) = post("/v1/providers/model-sources", json!({})).await;
    assert_eq!(parsed(&body), json!({ "sources": [{ "provider": "codex", "source": { "kind": "catalog" } }] }));
    let (_, body) = post("/v1/usage-credits/list", json!({})).await;
    assert_eq!(
        parsed(&body),
        json!({ "accounts": [
            { "provider": "codex", "accountId": "default", "available": true },
            { "provider": "codex", "accountId": "a0123456789abcdef", "available": false }
        ] })
    );
    let (status, body) = get("/v1/analytics?startDate=2026-11-16&endDate=2026-11-18&timeZone=UTC").await;
    assert_eq!(status, 200, "{body}");
    let report = parsed(&body);
    assert!(report.get("skills").is_none());
    let rows: Vec<&str> = report["agents"].as_array().unwrap().iter().filter_map(|row| row["agentId"].as_str()).collect();
    assert_eq!(rows, ["a1", "a2", "codebot:workflows", "a3"]);
    let (status, body) = get("/v1/agents/a1/analytics?startDate=2026-11-16&endDate=2026-11-18&timeZone=UTC").await;
    assert_eq!(status, 200, "{body}");
    let (status, body) = post("/v1/browser-secrets/respond", json!({ "requestId": 1, "agentId": "a1", "decision": "cancel" })).await;
    assert_eq!(status, 204, "{body}");
    let (status, _) = post("/v1/browser-secrets/respond-and-save", json!({ "requestId": 1, "agentId": "a1", "secret": "s" })).await;
    assert_eq!(status, 400, "no vault on this host");
    let (status, body) = post("/v1/admin/agents/session-settings", json!({ "agentId": "a1" })).await;
    assert_eq!(status, 200, "{body}");

    // A retry of the same create operation answers the first agent.
    let create = json!({
        "name": "New", "description": "", "avatarSeed": "seed:2", "avatarHue": 30, "initialMessage": "Hi",
        "operationId": "0b9a3c1e-2f4d-4a6b-8c7d-1e2f3a4b5c6d"
    });
    let (status, first) = post("/v1/agents", create.clone()).await;
    assert_eq!(status, 201, "{first}");
    let (status, second) = post("/v1/agents", create).await;
    assert_eq!((status, parsed(&second)), (201, parsed(&first)));

    // The admin routes over the app's channels.
    let (status, body) = post("/v1/admin/agents/defaults", json!({})).await;
    assert_eq!((status, parsed(&body)["agents"].as_array().map(Vec::len)), (200, Some(2)));
    let (status, body) = post("/v1/admin/browser-profiles", json!({})).await;
    assert_eq!(parsed(&body)["profiles"][0]["agentIds"], json!(["a1"]), "{status}");
    let (status, body) =
        post("/v1/admin/agents/install-marketplace", json!({ "listingId": "l1", "timezone": "UTC", "receiptId": "r1", "agentId": "a1" })).await;
    assert_eq!((status, parsed(&body)), (200, json!({ "agentId": "a3", "name": "Shop" })));
    // The list of confirmed community skill updates reaches the app, on an update and on a new install.
    let confirmed = json!(["s1"]);
    let (status, body) = post(
        "/v1/admin/agents/update-marketplace",
        json!({ "listingId": "l1", "timezone": "UTC", "agentId": "a1", "acceptSkillUpdates": confirmed }),
    )
    .await;
    assert_eq!((status, parsed(&body)), (200, json!({ "agentId": "a3", "name": "Shop" })));
    let (status, _) = post(
        "/v1/admin/agents/install-marketplace",
        json!({ "listingId": "l2", "timezone": "UTC", "receiptId": "r2", "acceptSkillUpdates": confirmed }),
    )
    .await;
    assert_eq!(status, 200);
    let (status, body) = post("/v1/admin/agents/template-preview", json!({ "agentId": "a1" })).await;
    assert_eq!(status, 200, "{body}");
    let preview = parsed(&body);
    assert!(preview.get("avatarUrl").is_none());
    assert_eq!(preview["avatarImage"], json!({ "mimeType": "image/png", "data": "iVBO" }));
    let (status, body) = post("/v1/admin/host/skill-learning", json!({})).await;
    assert_eq!((status, parsed(&body)["mode"].clone()), (200, json!("ask")));
    let (status, _) = post("/v1/admin/host/skill-learning/update", json!({ "mode": "sometimes" })).await;
    assert_eq!(status, 400);

    // An agent the host does not list is not found, and no channel runs for it.
    let before = chat.calls.lock().unwrap().len();
    let (status, _) = post("/v1/agent-usage-limit/switch", json!({ "agentId": "nobody", "provider": "codex", "model": "m", "reasoningEffort": "high" })).await;
    assert_eq!(status, 404);
    let (status, _) = post("/v1/feedback/withdraw", json!({ "agentId": "nobody", "messageId": "m1" })).await;
    assert_eq!(status, 404);
    assert_eq!(chat.calls.lock().unwrap().len(), before);
    // A client that does not name the capability is refused.
    let old = [("CodeBot-Protocol-Version", "9"), ("CodeBot-App-Version", "1.2.3"), ("Authorization", bearer.as_str())];
    let (status, _) = send(port, "POST", "/v1/agent-colors", &old, Some("{}")).await;
    assert_eq!(status, 400);

    let calls = chat.calls.lock().unwrap().clone();
    let find = |channel: &str| calls.iter().find(|(name, _)| name == channel).map(|(_, payload)| payload.clone());
    assert_eq!(
        find("agent:update").unwrap(),
        json!({ "agentId": "a1", "avatarColor": "#ff0000" })
    );
    let updates: Vec<Value> = calls.iter().filter(|(name, _)| name == "agent:update").map(|(_, payload)| payload.clone()).collect();
    assert_eq!(
        updates[1],
        json!({ "agentId": "a1", "provider": "claude", "model": "opus", "reasoningEffort": "high", "providerAccountId": null, "leaveUsageLimit": true })
    );
    assert_eq!(updates[2], json!({ "agentId": "a1", "model": "gpt-5.2" }));
    assert_eq!(updates[3], json!({ "agentId": "a1", "fastMode": false }));
    assert_eq!(find("agent:list-active-queues").unwrap(), json!(["a1"]));
    assert_eq!(find("agent:search-conversation-files").unwrap(), json!({ "query": "", "limit": 100 }));
    assert_eq!(
        find("agent:search-conversation-messages").unwrap(),
        json!({ "query": "hi", "includeSideThreads": true, "agentId": "a1", "limit": 50 })
    );
    assert_eq!(find("agent:respond-to-browser-secret").unwrap(), json!({ "requestId": 1, "agentId": "a1", "decision": "cancel" }));
    assert_eq!(find("agent:session-settings:read").unwrap(), json!("a1"));
    assert_eq!(calls.iter().filter(|(name, _)| name == "agent:create").count(), 1);
    let app_calls = app.calls.lock().unwrap().clone();
    let (_, install) = app_calls.iter().find(|(name, _)| name == "agent:admin:add-marketplace-agent").unwrap();
    assert_eq!(install, &json!({ "listingId": "l1", "timezone": "UTC", "receiptId": "r1" }));
    let marketplace: Vec<&Value> = app_calls.iter().filter(|(name, _)| name == "agent:admin:add-marketplace-agent").map(|(_, p)| p).collect();
    assert_eq!(marketplace[1]["acceptSkillUpdates"], json!(["s1"]));
    assert_eq!(marketplace[1]["agentId"], json!("a1"));
    assert_eq!(marketplace[2]["acceptSkillUpdates"], json!(["s1"]));
    api.stop().await.expect("stop");
}
