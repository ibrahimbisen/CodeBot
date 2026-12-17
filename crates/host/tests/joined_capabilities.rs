//! The features that a joined server opens with the capability names the Rust host did not send before: each name is
//! advertised, its route does the work through a real loopback socket, and a member without the role is refused.
use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use codebot_app_services::{AppServices, CentralAuth, ServiceError};
use codebot_host::api_routes::agent_view::TeamAgents;
use codebot_host::api_routes::agents::{Caller, TeamAgentApi};
use codebot_host::api_routes::app_calls::{TeamAppCalls, TeamMemberPrefs};
use codebot_host::api_routes::folders::{FolderOp, TeamFolders};
use codebot_host::api_routes::providers::{ProviderLists, RuntimeAction, TeamProviders};
use codebot_host::api_routes::vault::TeamApiVault;
use codebot_host::api_routes::{ServiceFailure, agents, chat_extras};
use codebot_host::app::{HostApp, open_team_store};
use codebot_host::ports::BoxFuture;
use codebot_team::auth::TeamRole;
use codebot_team::support::{CapabilityLists, expand_capabilities_v10};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const PASSWORD: &str = "correct horse battery";
const PROVIDERS: &[&str] = &["codex", "claude", "mistral", "antigravity"];

type Calls = Arc<Mutex<Vec<(String, Value)>>>;
type Answer<'a, T> = BoxFuture<'a, Result<T, ServiceFailure>>;

fn agent(id: &str) -> Value {
    json!({
        "id": id, "provider": "codex", "name": id, "title": "Helper", "description": "d", "notifications": true,
        "model": "gpt-5.1", "reasoningEffort": "high", "threadId": format!("thread-{id}"), "workspacePath": "/w",
        "preview": "hi", "updatedAt": "2026-11-01T10:00:00.000Z", "avatarSeed": "seed:1", "avatarHue": 30,
        "avatarUrl": null, "avatarColor": "#0000ff"
    })
}

/// A member has `chat` on `open` and on the archived `quiet`, `view` on `seen`, and nothing on `secret`.
struct Levels;

#[async_trait]
impl TeamAgents for Levels {
    async fn list_agents(&self) -> Vec<Value> {
        let mut quiet = agent("quiet");
        quiet["hiddenAt"] = json!("2026-11-02T10:00:00.000Z");
        vec![agent("open"), quiet, agent("seen"), agent("secret")]
    }
    fn has_access(&self) -> bool {
        true
    }
    fn level(&self, _: &str, _: &str, agent_id: &str) -> String {
        match agent_id {
            "secret" => "none",
            "seen" => "view",
            _ => "chat",
        }
        .into()
    }
}

struct Chat(Calls);

impl TeamAgentApi for Chat {
    fn call<'a>(&'a self, channel: &'a str, payload: Value) -> Answer<'a, Value> {
        self.0.lock().unwrap().push((channel.into(), payload));
        let answer = match channel {
            "agent:create" => agent("made"),
            "agent:read-conversation-page" => json!({
                "agentId": "open", "threadId": null, "activeTurnId": null, "revision": 0, "messages": [], "references": {},
                "pageInfo": { "hasOlder": false, "olderCursor": null }
            }),
            "agent:send-message" => json!({ "messageId": "m-1", "deliveries": [] }),
            _ => Value::Null,
        };
        Box::pin(async move { Ok(answer) })
    }
    fn call_as<'a>(&'a self, channel: &'a str, payload: Value, _: &'a Caller) -> Answer<'a, Value> {
        self.call(channel, payload)
    }
    fn channels<'a>(&'a self, _: &'a str, _: Value, _: &'a Caller) -> Answer<'a, Value> {
        Box::pin(async { Ok(Value::Null) })
    }
    fn agent_for_request(&self, id: Value) -> BoxFuture<'_, Option<String>> {
        Box::pin(async move { id.as_str().map(str::to_owned) })
    }
    fn prepare_attachment(&self, name: String, mime: String, bytes: Vec<u8>) -> Answer<'_, Value> {
        let draft = json!({
            "id": "d-1", "name": name, "size": bytes.len(), "kind": "file", "mimeType": mime, "previewKind": "none", "previewUrl": null
        });
        Box::pin(async move { Ok(draft) })
    }
    fn discard_attachment(&self, _: String) -> Answer<'_, ()> {
        Box::pin(async { Ok(()) })
    }
    fn resolve_avatar(&self, _: String) -> BoxFuture<'_, Option<Value>> {
        Box::pin(async { None })
    }
    fn resolve_attachment(&self, _: String) -> Answer<'_, Option<Value>> {
        Box::pin(async { Ok(None) })
    }
    fn accept_with_phone(&self, _: Value, _: bool, _: Value) -> Answer<'_, ()> {
        Box::pin(async { Ok(()) })
    }
}

struct App(Calls);

impl TeamAppCalls for App {
    fn call<'a>(&'a self, channel: &'a str, payload: Value) -> Answer<'a, Value> {
        self.0.lock().unwrap().push((channel.into(), payload));
        let answer = if channel == "servers:mcp:list" { json!([]) } else { json!({}) };
        Box::pin(async move { Ok(answer) })
    }
    fn has(&self, channel: &str) -> bool {
        channel.starts_with("servers:mcp:")
    }
    fn member_projects_root(&self) -> BoxFuture<'_, Option<std::path::PathBuf>> {
        Box::pin(async { None })
    }
    fn project_call<'a>(&'a self, _: &'a str, _: Value, _: Option<String>, _: Option<Value>) -> Answer<'a, Value> {
        Box::pin(async { Ok(Value::Null) })
    }
}

/// Notes the key of each member's own places and archive.
struct Prefs(Calls);

impl Prefs {
    fn note(&self, call: &str, member_id: &str, answer: Value) -> Answer<'_, Value> {
        self.0.lock().unwrap().push((call.into(), json!(member_id)));
        Box::pin(async move { Ok(answer) })
    }
}

impl TeamMemberPrefs for Prefs {
    fn levels(&self, _: &str, _: &HashSet<String>) -> Value {
        Value::Null
    }
    fn set_level<'a>(&'a self, _: &'a str, _: &'a str, _: Option<&'a str>) -> Answer<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn set_server_level<'a>(&'a self, _: &'a str, _: Option<&'a str>) -> Answer<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn pins<'a>(&'a self, _: &'a str, _: &'a HashSet<String>) -> Answer<'a, Value> {
        Box::pin(async { Ok(Value::Null) })
    }
    fn set_pins<'a>(&'a self, _: &'a str, _: Value, _: &'a HashSet<String>, _: bool) -> Answer<'a, Value> {
        Box::pin(async { Ok(Value::Null) })
    }
    fn placements<'a>(&'a self, member_id: &'a str) -> Answer<'a, Value> {
        self.note("placements", member_id, json!({ "placements": {}, "updatedAt": "2026-12-01T10:00:00.000Z" }))
    }
    fn set_placements<'a>(&'a self, member_id: &'a str, _: Value) -> Answer<'a, Value> {
        self.note("set-placements", member_id, json!({ "placements": {}, "updatedAt": "2026-12-01T10:00:00.000Z" }))
    }
    fn archive<'a>(&'a self, member_id: &'a str) -> Answer<'a, Value> {
        self.note("archive", member_id, json!({ "agents": [], "channels": [], "updatedAt": null }))
    }
    fn set_archive<'a>(&'a self, member_id: &'a str, _: Value) -> Answer<'a, Value> {
        self.note("set-archive", member_id, json!({ "agents": ["open"], "channels": [], "updatedAt": null }))
    }
}

struct Vault;

impl TeamApiVault for Vault {
    fn state(&self) -> Value {
        Value::Null
    }
    fn reload(&self) -> Answer<'_, Value> {
        Box::pin(async { Ok(Value::Null) })
    }
    fn save(&self, _: Value) -> Answer<'_, Value> {
        Box::pin(async { Ok(Value::Null) })
    }
    fn delete(&self, _: String) -> Answer<'_, Value> {
        Box::pin(async { Ok(Value::Null) })
    }
    fn reveal(&self, _: Value) -> Result<String, ServiceFailure> {
        Ok(String::new())
    }
    fn reset(&self) -> Answer<'_, Value> {
        Box::pin(async { Ok(Value::Null) })
    }
    fn codes(&self) -> Answer<'_, Value> {
        Box::pin(async { Ok(Value::Null) })
    }
    fn import_csv(&self, _: String) -> Answer<'_, Value> {
        Box::pin(async { Ok(Value::Null) })
    }
}

struct Providers {
    lists: ProviderLists,
    calls: Calls,
}

impl Providers {
    fn note(&self, call: &str, provider: &str) {
        self.calls.lock().unwrap().push((call.into(), json!(provider)));
    }
}

impl TeamProviders for Providers {
    fn lists(&self) -> &ProviderLists {
        &self.lists
    }
    fn no_code_sign_in(&self, _: &str) -> String {
        String::new()
    }
    fn pasted_code(&self, code: &str) -> Result<String, String> {
        Ok(code.into())
    }
    fn parse_api_key(&self, body: &Map<String, Value>) -> Result<(String, String), String> {
        let field = |name: &str| body.get(name).and_then(Value::as_str).map(str::to_owned).ok_or("Invalid key.");
        Ok((field("provider")?, field("key")?))
    }
    fn start_code_login<'a>(&'a self, provider: &'a str) -> Answer<'a, Value> {
        self.note("code", provider);
        Box::pin(async { Ok(json!({
                "kind": "link", "verificationUrl": "https://example.test/sign-in", "expiresAt": 1_900_000_000_000_i64
            })) })
    }
    fn submit_code_login<'a>(&'a self, _: &'a str, _: &'a str) -> Answer<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn cancel_code_login<'a>(&'a self, _: &'a str) -> Answer<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn api_key_status<'a>(&'a self, _: &'a str) -> Answer<'a, String> {
        Box::pin(async { Ok("saved".into()) })
    }
    fn set_api_key<'a>(&'a self, provider: &'a str, _: &'a str) -> Answer<'a, ()> {
        self.note("key", provider);
        Box::pin(async { Ok(()) })
    }
    fn clear_api_key<'a>(&'a self, _: &'a str) -> Answer<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn runtimes<'a>(&'a self, _: RuntimeAction, _: Option<&'a str>) -> Answer<'a, Value> {
        Box::pin(async { Ok(Value::Null) })
    }
    fn custom_list(&self) -> Value {
        Value::Null
    }
    fn custom_save(&self, _: Value) -> Answer<'_, Value> {
        Box::pin(async { Ok(Value::Null) })
    }
    fn custom_update(&self, _: Value, _: bool) -> Answer<'_, Value> {
        Box::pin(async { Ok(Value::Null) })
    }
    fn custom_remove(&self, _: Value) -> Answer<'_, Value> {
        Box::pin(async { Ok(Value::Null) })
    }
}

/// Makes `Plans`; `Taken` exists; every other name is refused.
struct Folders(Calls);

impl TeamFolders for Folders {
    fn agent_folders<'a>(&'a self, op: FolderOp, body: Value) -> Answer<'a, Option<Value>> {
        assert_eq!(op, FolderOp::Create);
        let name = body["name"].as_str().unwrap_or_default().to_owned();
        self.0.lock().unwrap().push(("create".into(), body));
        Box::pin(async move {
            match name.as_str() {
                "Plans" => Ok(Some(json!({
                    "path": "/home/Plans", "parentPath": "/home", "entries": [], "truncated": false, "home": "/home", "volumes": []
                }))),
                "Taken" => Err(ServiceFailure::Conflict("Exists.".into())),
                _ => Err(ServiceFailure::Input("Refused.".into())),
            }
        })
    }
    fn channel_folders<'a>(&'a self, _: FolderOp, _: Value) -> Answer<'a, Option<Value>> {
        Box::pin(async { Ok(None) })
    }
    fn has_channel<'a>(&'a self, _: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(async { false })
    }
}

/// The account of the host: it knows the owner, and notes each member that the host removes.
struct Account {
    owner: String,
    calls: Calls,
}

#[async_trait]
impl CentralAuth for Account {
    async fn list_remote_members(&self, _: &str) -> Result<Vec<Value>, ServiceError> {
        Ok(vec![json!({
            "membershipId": self.owner, "email": "owner@example.test", "name": "Owner", "avatarUrl": null,
            "role": "owner", "status": "active", "createdAt": 1_700_000_000_000_i64
        })])
    }
    async fn remove_remote_member(&self, _: &str, id: &str) -> Result<(), ServiceError> {
        self.calls.lock().unwrap().push(("remove".into(), json!(id)));
        Ok(())
    }
}

struct Peer {
    port: u16,
    token: String,
    capabilities: String,
}

impl Peer {
    async fn send(&self, method: &str, target: &str, body: &[u8]) -> (u16, Value) {
        let mut request = format!(
            "{method} {target} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nCodeBot-Protocol-Version: 10\r\n\
             CodeBot-App-Version: 1.2.3\r\nCodeBot-Capabilities: {}\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\n",
            self.capabilities,
            body.len()
        );
        if !self.token.is_empty() {
            request.push_str(&format!("Authorization: Bearer {}\r\n", self.token));
        }
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).await.expect("connect");
        stream.write_all(format!("{request}\r\n").as_bytes()).await.expect("write");
        stream.write_all(body).await.expect("write the body");
        let mut raw = String::new();
        stream.read_to_string(&mut raw).await.expect("read");
        let (head, body) = raw.split_once("\r\n\r\n").expect("a head");
        let status = head.split(' ').nth(1).and_then(|code| code.parse().ok()).expect("a status");
        (status, serde_json::from_str(body).unwrap_or(Value::Null))
    }
    async fn get(&self, target: &str) -> (u16, Value) {
        self.send("GET", target, b"").await
    }
    async fn post(&self, target: &str, body: Value) -> (u16, Value) {
        self.send("POST", target, body.to_string().as_bytes()).await
    }
    fn with(&self, token: &Value) -> Self {
        Self { port: self.port, token: token.as_str().expect("a session").into(), capabilities: self.capabilities.clone() }
    }
}

struct World {
    app: Arc<HostApp>,
    calls: Calls,
    owner: Peer,
    member: Peer,
}

async fn world(folder: &Path) -> World {
    let (owner_id, invite) = {
        let store = open_team_store(folder);
        let mut store = store.lock();
        store.configure("Studio", "owner", PASSWORD).expect("configure");
        let invite = store.create_invite(TeamRole::Member, None, false).expect("an invitation").token;
        (store.owner_member_id().expect("an owner"), invite)
    };
    let (services, calls) = (AppServices::not_ready(), Calls::default());
    services.install_account(Arc::new(Account { owner: owner_id, calls: Arc::clone(&calls) }));
    let app = HostApp::new(folder, services, None);
    app.team_api().install_routes(|routes| {
        routes.set_agents(Arc::new(Levels));
        routes.set_chat_agents(Arc::new(Chat(Arc::clone(&calls))));
        routes.set_app(Arc::new(App(Arc::clone(&calls))));
        routes.set_vault(Arc::new(Vault));
        routes.set_member_prefs(Arc::new(Prefs(Arc::clone(&calls))));
        routes.set_folders(Arc::new(Folders(Arc::clone(&calls))));
        let lists = ProviderLists { agent: PROVIDERS, managed: PROVIDERS, tool_runtimes: &[], key_only: &[], installers: &[] };
        routes.set_providers(Arc::new(Providers { lists, calls: Arc::clone(&calls) }));
    });
    let status = app.service.start_loopback_only().await.expect("the loopback host starts");
    let url = status["apiUrl"].as_str().expect("an API address");
    let port = url.rsplit(':').next().and_then(|port| port.parse().ok()).expect("a port");
    let guest = Peer { port, token: String::new(), capabilities: String::new() };
    let (code, support) = guest.get("/v1/compatibility").await;
    assert_eq!(code, 200, "{support}");
    let names = |field: &str| -> Vec<String> { serde_json::from_value(support[field].clone()).expect("a list") };
    let lists = CapabilityLists { capabilities: names("capabilities"), absent: names("absent") };
    let guest = Peer { capabilities: expand_capabilities_v10(&lists).join(","), ..guest };
    let (_, owner) = guest.post("/v1/auth/login", json!({ "username": "owner", "password": PASSWORD })).await;
    let join = json!({ "username": "member.one", "password": "member password 1", "inviteToken": invite });
    let (_, member) = guest.post("/v1/join", join).await;
    let (owner, member) = (guest.with(&owner["sessionToken"]), guest.with(&member["sessionToken"]));
    calls.lock().unwrap().clear();
    World { app, calls, owner, member }
}

impl World {
    /// The payload of the last call of `channel`.
    fn last(&self, channel: &str) -> Value {
        let calls = self.calls.lock().unwrap();
        calls.iter().rev().find(|(name, _)| name == channel).map(|(_, payload)| payload.clone()).expect("a call")
    }
    fn count(&self) -> usize {
        self.calls.lock().unwrap().len()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_joined_server_advertises_the_names_that_its_routes_serve() {
    let folder = tempfile::tempdir().expect("a folder");
    let world = world(folder.path()).await;
    let names: Vec<&str> = world.owner.capabilities.split(',').collect();
    for name in agents::CAPABILITIES.iter().chain(chat_extras::AGENT_CAPABILITIES).chain(&[
        "agent-create-model",
        "any-file-attachments",
        "conversation-pagination",
        "eml-attachments",
        "media-attachments",
        "message-client-id-v1",
        "mp4-attachments",
        "svg-attachments",
        "ui-block-preview-edit-v1",
        "zip-attachments",
        "agent-hidden-work",
        "vault-member-save-v1",
        "claude-api-key-v1",
        "codex-api-key-v1",
        "mistral-code-sign-in-v1",
        "antigravity-code-sign-in-v1",
        "mcp-accounts-v1",
        "member-leave-v1",
        "agent-folder-create-v1",
        "agent-welcome-v1",
        "sidebar-placements-v1",
        "sidebar-archive-v1",
    ]) {
        assert!(names.contains(name), "advertises {name}");
    }
    for name in ["agent-access-v1", "agent-profile-generation", "agent-activity"] {
        assert!(!names.contains(&name), "does not advertise {name}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_chat_of_a_joined_server_takes_pages_files_message_ids_and_previews() {
    let folder = tempfile::tempdir().expect("a folder");
    let world = world(folder.path()).await;
    let member = &world.member;

    assert_eq!(member.get("/v1/agents/open/conversation-page?around=m-7&limit=20").await.0, 200);
    assert_eq!(world.last("agent:read-conversation-page")["anchor"], json!({ "type": "around", "messageId": "m-7" }));
    assert_eq!(member.get("/v1/agents/open/conversation-page?before=c-1").await.0, 200);
    assert_eq!(world.last("agent:read-conversation-page")["anchor"], json!({ "type": "before", "cursor": "c-1" }));
    assert_eq!(member.get("/v1/agents/secret/conversation-page?around=m-7").await.0, 404);

    for (name, mime) in [
        ("logo.svg", "image/svg+xml"),
        ("mail.eml", "message/rfc822"),
        ("files.zip", "application/zip"),
        ("clip.mp4", "video/mp4"),
        ("sound.mp3", "audio/mpeg"),
        ("model.blend", "application/x-unknown"),
    ] {
        let target = format!("/v1/attachments?name={name}&mime={}", mime.replace('+', "%2B"));
        let (status, draft) = member.send("POST", &target, &[0, 159, 146, 150]).await;
        assert_eq!((status, &draft["name"], &draft["mimeType"], &draft["size"]), (201, &json!(name), &json!(mime), &json!(4)));
    }

    let message = json!({ "text": "Hi", "clientMessageId": "client-1" });
    assert_eq!(member.post("/v1/agents/quiet/messages", message.clone()).await.0, 202, "a hidden agent still works");
    assert_eq!(world.last("agent:send-message")["clientMessageId"], "client-1");
    let before = world.count();
    assert_eq!(member.post("/v1/agents/seen/messages", message).await.0, 403);

    let answers = json!({ "_preview": ["{\"subject\":\"New\"}"] });
    assert_eq!(member.post("/v1/prompts/respond", json!({ "requestId": "seen", "answers": answers })).await.0, 403);
    assert_eq!(world.count(), before, "a refused request reaches no service");
    assert_eq!(member.post("/v1/prompts/respond", json!({ "requestId": "open", "answers": answers })).await.0, 204);
    assert_eq!(world.last("agent:respond-to-prompt"), json!({ "requestId": "open", "answers": answers }));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_member_saves_a_secret_only_for_an_agent_they_can_write_to() {
    let folder = tempfile::tempdir().expect("a folder");
    let world = world(folder.path()).await;
    let route = "/v1/browser-secrets/respond-and-save";
    let body = |agent: &str| json!({ "agentId": agent, "requestId": "r-1", "secret": "typed" });
    assert_eq!(world.member.post(route, body("seen")).await.0, 403);
    assert_eq!(world.member.post(route, body("secret")).await.0, 404);
    assert_eq!(world.count(), 0);
    assert_eq!(world.member.post(route, body("open")).await.0, 200);
    assert_eq!(world.last("agent:respond-to-browser-secret")["saveToVault"], true);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_an_owner_or_admin_makes_an_agent_with_a_model_or_changes_a_provider() {
    let folder = tempfile::tempdir().expect("a folder");
    let world = world(folder.path()).await;
    let create = json!({
        "name": "Bob", "description": "d", "avatarSeed": "seed:2", "avatarHue": 30, "initialMessage": "Hello",
        "provider": "claude", "model": "sonnet", "reasoningEffort": "low" });
    let (status, made) = world.owner.post("/v1/agents", create).await;
    assert_eq!((status, &made["id"]), (201, &json!("made")));
    assert_eq!(world.last("agent:create")["welcome"], true);
    let input = &world.last("agent:create")["input"];
    assert_eq!((&input["provider"], &input["model"], &input["reasoningEffort"]), (&json!("claude"), &json!("sonnet"), &json!("low")));

    let before = world.count();
    let key = |provider: &str| json!({ "provider": provider, "key": "not-a-real-key" });
    for provider in ["claude", "codex"] {
        assert_eq!(world.member.post("/v1/admin/providers/v8/api-key/set", key(provider)).await.0, 403);
    }
    for provider in ["mistral", "antigravity"] {
        let start = json!({ "provider": provider });
        assert_eq!(world.member.post("/v1/admin/providers/v8/code-login/start", start).await.0, 403);
    }
    assert_eq!(world.count(), before);
    for provider in ["claude", "codex"] {
        assert_eq!(world.owner.post("/v1/admin/providers/v8/api-key/set", key(provider)).await.0, 200);
        assert_eq!(world.last("key"), provider);
    }
    for provider in ["mistral", "antigravity"] {
        let start = json!({ "provider": provider });
        assert_eq!(world.owner.post("/v1/admin/providers/v8/code-login/start", start).await.0, 200);
        assert_eq!(world.last("code"), provider);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_mcp_sign_in_keeps_the_account_of_the_address() {
    let folder = tempfile::tempdir().expect("a folder");
    let world = world(folder.path()).await;
    let url = "https://mcp.example.test/mcp#account-2";
    let config = json!({ "config": {
        "id": "m1", "name": "Mail", "transport": "http", "url": url, "enabled": true,
        "command": "", "args": [], "env": [], "envPassthrough": [], "workingDirectory": "", "headers": []
    } });
    assert_eq!(world.owner.post("/v1/admin/mcp-servers/sign-in/start", config).await.0, 200);
    for _ in 0..100 {
        if world.calls.lock().unwrap().iter().any(|(channel, _)| channel == "servers:mcp:sign-in") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(world.last("servers:mcp:sign-in").to_string().contains(url));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_member_who_leaves_is_removed_from_the_server() {
    let folder = tempfile::tempdir().expect("a folder");
    let world = world(folder.path()).await;
    let active = || world.app.team_api().store().lock().list_stored_members().iter().filter(|member| !member.disabled).count();
    assert_eq!(active(), 2);
    assert_eq!(world.member.post("/v1/team/leave", json!({})).await.0, 204);
    assert!(world.last("remove").as_str().is_some_and(|id| !id.is_empty()), "the account removes the member");
    assert_eq!(active(), 1);
    assert_eq!(world.member.get("/v1/agents").await.0, 401, "the session ends");
    assert_ne!(world.owner.post("/v1/team/leave", json!({})).await.0, 204, "the owner stays");
    assert_eq!(active(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_an_owner_or_admin_makes_a_folder_on_the_server() {
    let folder = tempfile::tempdir().expect("a folder");
    let mut world = world(folder.path()).await;
    let route = "/v1/admin/agents/folders/create";
    let body = |agent: &str, name: &str| json!({ "agentId": agent, "path": "/home", "name": name });
    assert_eq!(world.member.post(route, body("open", "Plans")).await.0, 403);
    assert_eq!(world.owner.post(route, body("nobody", "Plans")).await.0, 404);
    assert_eq!(Peer { token: String::new(), ..world.owner.with(&json!("x")) }.post(route, body("open", "Plans")).await.0, 401);
    assert_eq!(world.count(), 0);
    let (status, listing) = world.owner.post(route, body("open", "Plans")).await;
    assert_eq!((status, &listing["path"]), (200, &json!("/home/Plans")));
    assert_eq!(world.last("create"), body("open", "Plans"));
    assert_eq!(world.owner.post(route, body("open", "Taken")).await.0, 409);
    assert_eq!(world.owner.post(route, body("open", "..")).await.0, 400);
    let before = world.count();
    world.owner.capabilities = "agent-folders-v1".into();
    assert_eq!(world.owner.post(route, body("open", "Plans")).await.0, 400, "an app without the name");
    assert_eq!(world.count(), before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_member_keeps_their_own_places_and_archive() {
    let folder = tempfile::tempdir().expect("a folder");
    let world = world(folder.path()).await;
    let change = json!({ "changes": [{ "kind": "agent", "id": "open", "archived": true }] });
    for (route, body, call) in [
        ("/v1/sidebar-placements", json!({}), "placements"),
        ("/v1/sidebar-placements/set", json!({ "placements": {} }), "set-placements"),
        ("/v1/sidebar-archive", json!({}), "archive"),
        ("/v1/sidebar-archive/set", change, "set-archive"),
    ] {
        assert_eq!(world.member.post(route, body.clone()).await.0, 200, "{route}");
        let member = world.last(call);
        assert!(member != "owner" && member.as_str().is_some_and(|id| !id.is_empty()), "{route}: {member}");
        assert_eq!(world.owner.post(route, body.clone()).await.0, 200, "{route}");
        assert_eq!(world.last(call), "owner", "{route}");
        let guest = Peer { token: String::new(), ..world.member.with(&json!("x")) };
        assert_eq!(guest.post(route, body).await.0, 401, "{route}");
    }
}
