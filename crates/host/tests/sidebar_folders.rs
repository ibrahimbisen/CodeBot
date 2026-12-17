use std::collections::HashSet;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

use async_trait::async_trait;
use codebot_host::api_routes::ServiceFailure;
use codebot_host::api_routes::agent_view::TeamAgents;
use codebot_host::api_routes::agents::{Caller, TeamAgentApi};
use codebot_host::api_server::LoopbackTeamApi;
use codebot_host::ports::{BoxFuture, IdleRemoteScreen, NoBrowser, TeamApi};
use codebot_team::auth::TeamRole;
use codebot_team::store::{SharedTeamStore, TeamStore};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

type Socket = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>;

const PASSWORD: &str = "correct horse battery";
const FOLDER: &str = "11111111-1111-4111-8111-111111111111";
const CAPABILITIES: &str = "open-providers-v1,sidebar-layout,sidebar-folders-v1";

fn agent(id: &str) -> Value {
    json!({
        "id": id, "provider": "codex", "name": id, "title": "Helper", "description": "d", "notifications": true,
        "model": "gpt-5.1", "reasoningEffort": "high", "threadId": format!("thread-{id}"), "workspacePath": "/w",
        "preview": "hi", "updatedAt": "2026-11-01T10:00:00.000Z", "avatarSeed": "seed:1", "avatarHue": 30,
        "avatarUrl": null, "avatarColor": "#0000ff"
    })
}

struct Agents;

#[async_trait]
impl TeamAgents for Agents {
    async fn list_agents(&self) -> Vec<Value> {
        vec![agent("open"), agent("secret")]
    }
    fn has_access(&self) -> bool {
        true
    }
    fn level(&self, _: &str, _: &str, agent_id: &str) -> String {
        if agent_id == "secret" { "none" } else { "chat" }.into()
    }
}

struct Layout {
    value: Mutex<Value>,
    api: OnceLock<Weak<LoopbackTeamApi>>,
}

impl Layout {
    fn mutate(&self, action: &Value) -> Result<Value, ServiceFailure> {
        let mut layout = self.value.lock().unwrap();
        match action["type"].as_str() {
            Some("create") => {
                layout["sections"] = json!([{ "id": FOLDER, "name": action["name"] }]);
                layout["order"] = json!(["people", FOLDER, "unassigned"]);
            }
            Some("rename") => layout["sections"][0]["name"] = action["name"].clone(),
            Some("assign") => layout["agentAssignments"] = json!({ action["agentId"].as_str().unwrap(): action["sectionId"] }),
            Some("delete") => {
                layout["sections"] = json!([]);
                layout["order"] = json!(["people", "unassigned"]);
                layout["agentAssignments"] = json!({});
            }
            _ => return Err(ServiceFailure::Input("Invalid action.".into())),
        }
        layout["revision"] = json!(layout["revision"].as_u64().unwrap() + 1);
        let changed = layout.clone();
        drop(layout);
        if let Some(api) = self.api.get().and_then(Weak::upgrade) {
            api.agent_event(&json!({ "type": "sidebar-layout-changed", "layout": changed }), None);
        }
        Ok(changed)
    }
}

impl TeamAgentApi for Layout {
    fn call<'a>(&'a self, channel: &'a str, payload: Value) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
        Box::pin(async move {
            match channel {
                "agent:get-sidebar-layout" => Ok(self.value.lock().unwrap().clone()),
                "agent:mutate-sidebar-layout" => self.mutate(&payload),
                _ => Ok(Value::Null),
            }
        })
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
    fn accept_with_phone(&self, _: Value, _: bool, _: Value) -> BoxFuture<'_, Result<(), ServiceFailure>> {
        Box::pin(async { Ok(()) })
    }
}

async fn send(port: u16, method: &str, target: &str, token: Option<&str>, body: Option<&Value>) -> (u16, Value) {
    let mut request = format!(
        "{method} {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nCodeBot-Protocol-Version: 9\r\n\
         CodeBot-App-Version: 1.2.3\r\nCodeBot-Capabilities: {CAPABILITIES}\r\n"
    );
    if let Some(token) = token {
        request.push_str(&format!("Authorization: Bearer {token}\r\n"));
    }
    let body = body.map(Value::to_string).unwrap_or_default();
    if !body.is_empty() {
        request.push_str(&format!("Content-Type: application/json\r\nContent-Length: {}\r\n", body.len()));
    }
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.expect("connect");
    stream.write_all(format!("{request}\r\n{body}").as_bytes()).await.expect("write");
    let mut raw = String::new();
    stream.read_to_string(&mut raw).await.expect("read");
    let (head, body) = raw.split_once("\r\n\r\n").expect("a head");
    let status = head.split(' ').nth(1).and_then(|code| code.parse().ok()).expect("a status");
    (status, serde_json::from_str(body).unwrap_or(Value::Null))
}

async fn connect(port: u16, token: &str) -> Socket {
    let mut request = format!("ws://127.0.0.1:{port}/v1/events").into_client_request().expect("a request");
    let protocols = format!("codebot-team-v1, codebot-token.{token}").parse().expect("a header");
    request.headers_mut().insert("Sec-WebSocket-Protocol", protocols);
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.expect("the socket opens");
    let capabilities: Vec<&str> = CAPABILITIES.split(',').collect();
    let scope = json!({ "type": "agent-event-scope", "includeConversations": false, "capabilities": capabilities });
    socket.send(Message::text(scope.to_string())).await.expect("the scope");
    socket
}

async fn next_layout(socket: &mut Socket) -> Value {
    let wait = async {
        loop {
            if let Message::Text(text) = socket.next().await.expect("a frame").expect("no error") {
                let event: Value = serde_json::from_str(text.as_str()).expect("JSON");
                if matches!(event["type"].as_str(), Some("sidebar-layout-changed" | "sidebar-folders-changed")) {
                    return event["layout"].clone();
                }
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(5), wait).await.expect("a layout event")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_member_of_a_joined_server_manages_the_shared_sidebar_folders() {
    let folder = tempfile::tempdir().expect("a folder");
    let mut store = TeamStore::open(folder.path().join("codebot-team-server-v2.json"));
    store.initialize().expect("initialize");
    store.configure("Test Server", "owner", PASSWORD).expect("configure");
    let invite = store.create_invite(TeamRole::Member, None, false).expect("an invitation").token;
    let screen = Arc::new(IdleRemoteScreen::new("darwin", false, false, None));
    let version = Some("1.2.3".to_string());
    let api = Arc::new(LoopbackTeamApi::new(SharedTeamStore::new(store), screen, Arc::new(NoBrowser), version, None));
    let empty = json!({
        "revision": 0, "sections": [], "order": ["people", "unassigned"], "agentAssignments": {}, "agentOrder": ["open", "secret"]
    });
    let layout = Arc::new(Layout { value: Mutex::new(empty), api: OnceLock::new() });
    let _ = layout.api.set(Arc::downgrade(&api));
    let installed = Arc::clone(&layout);
    api.install_routes(move |routes| {
        routes.set_agents(Arc::new(Agents));
        routes.set_chat_agents(installed);
    });
    let port = api.start().await.expect("start").expect("a port");

    let (status, support) = send(port, "GET", "/v1/compatibility", None, None).await;
    assert_eq!(status, 200, "{support}");
    let names: HashSet<&str> = support["capabilities"].as_array().expect("a list").iter().filter_map(Value::as_str).collect();
    assert!(names.contains("sidebar-folders-v1"));
    assert!(names.contains("sidebar-layout"), "released apps show the folder actions only with this name");

    let login = json!({ "username": "owner", "password": PASSWORD });
    let (_, owner) = send(port, "POST", "/v1/auth/login", None, Some(&login)).await;
    let join = json!({ "username": "member.one", "password": "member password 1", "inviteToken": invite });
    let (_, member) = send(port, "POST", "/v1/join", None, Some(&join)).await;
    let owner = owner["sessionToken"].as_str().expect("an owner session");
    let member = member["sessionToken"].as_str().expect("a member session");
    let mut sockets = [connect(port, owner).await, connect(port, member).await];
    tokio::time::sleep(Duration::from_millis(200)).await;

    let steps = [
        ("/v1/sidebar-folders/actions", json!({ "type": "create", "name": "Work" }), json!([{ "id": FOLDER, "name": "Work" }])),
        (
            "/v1/sidebar-layout/actions",
            json!({ "type": "rename", "sectionId": FOLDER, "name": "Maps" }),
            json!([{ "id": FOLDER, "name": "Maps" }]),
        ),
        (
            "/v1/sidebar-folders/actions",
            json!({ "type": "assign", "agentId": "open", "sectionId": FOLDER }),
            json!([{ "id": FOLDER, "name": "Maps" }]),
        ),
        ("/v1/sidebar-folders/actions", json!({ "type": "delete", "sectionId": FOLDER }), json!([])),
    ];
    for (route, action, sections) in &steps {
        let (status, answer) = send(port, "POST", route, Some(member), Some(action)).await;
        assert_eq!((status, &answer["sections"]), (200, sections), "{action}: {answer}");
        for socket in &mut sockets {
            let seen = next_layout(socket).await;
            assert_eq!((&seen["sections"], &seen["revision"]), (sections, &answer["revision"]), "{action}");
        }
    }

    let before = layout.value.lock().unwrap().clone();
    let create = json!({ "type": "create", "name": "No" });
    let steal = json!({ "type": "assign", "agentId": "secret", "sectionId": null });
    for route in ["/v1/sidebar-folders/actions", "/v1/sidebar-layout/actions"] {
        assert_eq!(send(port, "POST", route, None, Some(&create)).await.0, 401, "{route}");
        assert_eq!(send(port, "POST", route, Some(member), Some(&steal)).await.0, 404, "{route}");
    }
    assert_eq!(*layout.value.lock().unwrap(), before);
    let (_, shown) = send(port, "GET", "/v1/sidebar-layout", Some(member), None).await;
    assert_eq!(shown["agentOrder"], json!(["open"]));
    api.stop().await.expect("stop");
}
