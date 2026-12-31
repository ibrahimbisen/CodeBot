//! The access checks of a member through the Team API of a real loopback socket. Each route that takes the id of an
//! agent, a chat, a file, a tab or an approval answers the same for the owner, an admin and a member with access, and
//! refuses a member without access (404 for an agent that the member cannot see, 403 for a level that is too low).
#![allow(clippy::result_large_err)]
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use codebot_host::api_routes::ServiceFailure;
use codebot_host::api_routes::admin_tools::TeamMcpOwners;
use codebot_host::api_routes::agent_view::TeamAgents;
use codebot_host::api_routes::agents::{AttachmentOwners, Caller, TeamAgentApi};
use codebot_host::api_routes::app_calls::TeamAppCalls;
use codebot_host::api_routes::browser::{ControlEnded, StartedView, TabAction, TabHolder, TeamBrowser, ViewEvent, ViewOptions};
use codebot_host::api_routes::live_voice::TeamLiveVoice;
use codebot_host::api_routes::machine_usage::{ComputerUse, Division, TeamMachineUsage, UsedBy};
use codebot_host::api_routes::remote_tools::{DEV_SERVERS_CAPABILITY, StartedServer, TERMINALS_CAPABILITY, TeamDevServers};
use codebot_host::api_routes::voice_server::TeamVoiceServer;
use codebot_host::api_routes::workflows::{TeamWorkflows, WorkflowFailure};
use codebot_host::api_server::LoopbackTeamApi;
use codebot_host::browser_view::TeamBrowserControl;
use codebot_host::ports::{BoxFuture, HostResult, IdleRemoteScreen, NoBrowser, NoMemberStores, TeamApi, WebRtcGateway};
use codebot_host::remote_tools::{RemoteTools, ToolRecord, parse_policy};
use codebot_host::service::{HostConfig, HostOptions, HostPorts, HostService};
use codebot_host_admin::access::{AgentAccessStore, Change, Levels, SetFailure};
use codebot_team::auth::TeamRole;
use codebot_team::store::{RemoteSessionInput, SharedTeamStore, TeamStore};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

const PASSWORD: &str = "correct horse battery";
/// Everyone sees this agent.
const OPEN: &str = "agent-open";
/// The level on this agent is different for each member.
const CLOSED: &str = "agent-closed";

type Answer<'a, T> = BoxFuture<'a, Result<T, ServiceFailure>>;

fn agent(id: &str) -> Value {
    json!({
        "id": id, "provider": "codex", "name": id, "title": "", "description": "", "notifications": true,
        "model": "gpt-5.1", "reasoningEffort": "high", "threadId": format!("thread-{id}"), "workspacePath": "/w",
        "preview": "", "updatedAt": "2026-11-01T10:00:00.000Z", "avatarSeed": "seed:1", "avatarHue": 30, "avatarUrl": null
    })
}

/// The level of each member on [`CLOSED`].
#[derive(Default)]
struct Agents {
    levels: Mutex<HashMap<String, &'static str>>,
    /// The team store, which the app's agent access reads under its lock (the server id) as here.
    store: Option<SharedTeamStore>,
    roles: Option<AgentAccessStore>,
    /// Who changed the roles.
    changed_by: Mutex<Vec<Value>>,
}

#[async_trait]
impl TeamAgents for Agents {
    async fn list_agents(&self) -> Vec<Value> {
        vec![agent(OPEN), agent(CLOSED)]
    }
    fn has_access(&self) -> bool {
        // A caller that still holds this lock never gets past here, as in the app.
        if let Some(store) = &self.store {
            drop(store.lock());
        }
        true
    }
    fn level(&self, member_id: &str, role: &str, agent_id: &str) -> String {
        if role != "member" || agent_id == OPEN {
            return "manage".into();
        }
        self.levels.lock().unwrap().get(member_id).copied().unwrap_or("none").into()
    }
    fn keeps_roles(&self) -> bool {
        self.roles.is_some()
    }
    fn roles(&self) -> Option<Levels> {
        self.roles.as_ref().map(|roles| roles.levels("server"))
    }
    async fn set_roles(&self, change: Change, shown: Vec<String>, existing: Vec<String>, actor: Value) -> Result<(), SetFailure> {
        self.changed_by.lock().unwrap().push(actor);
        self.roles.as_ref().ok_or(SetFailure::Stale)?.set("server", &change, &shown, &existing).map(drop)
    }
}

struct Chat {
    file: String,
    accepted: Mutex<Vec<Value>>,
    /// The browser choice of the stored channel `channel-browser`, which has both agents.
    browser_choice: Mutex<Value>,
    /// The drafts of the saves that reached the channel service.
    saved: Mutex<Vec<Value>>,
    commands: Mutex<Vec<Value>>,
    calls: Mutex<Vec<(String, Value)>>,
    maker: String,
}

fn channel(browser: &Value) -> Value {
    json!({
        "id": "channel-browser", "name": "Team", "title": "", "instructions": "", "leadAgentId": null,
        "members": [{ "agentId": OPEN }, { "agentId": CLOSED }], "browser": browser, "isolated": false, "archived": false,
        "revision": 1, "createdAt": "2026-11-01T10:00:00.000Z", "unreadCount": 0, "activeTasks": 0, "openTasks": 2,
        "threads": [{ "agentId": OPEN, "threadId": "thread-open" }, { "agentId": CLOSED, "threadId": "thread-closed" }],
        "lastMessage": {
            "authorName": "Open", "author": { "kind": "agent", "id": OPEN }, "text": "Done.", "status": "completed",
            "at": "2026-11-01T10:01:00.000Z"
        }
    })
}

fn provider_status() -> Value {
    json!({
        "phase": "ready", "cliVersion": "1.0.0", "auth": { "kind": "claude", "email": "owner-ai@example.test" },
        "providers": [
            { "id": "claude", "state": "available", "version": "1.0.0", "message": null, "email": "owner-ai@example.test", "displayName": "Claude",
              "accounts": [{ "id": "second", "email": "owner-second@example.test" }], "accountPool": { "leftOut": [], "inUse": "second" } },
            { "id": "kimi", "state": "available", "version": "1.0.0", "message": null, "email": null, "displayName": "Kimi" }
        ],
        "capabilities": { "chat": "ready", "browser": "ready", "computerUse": "unavailable" }, "message": null, "fullAccess": true
    })
}

impl TeamAgentApi for Chat {
    fn call<'a>(&'a self, channel: &'a str, payload: Value) -> Answer<'a, Value> {
        self.calls.lock().unwrap().push((channel.to_string(), payload));
        let answer = match channel {
            "agent:search-conversation-messages" => json!({ "results": [], "total": 0, "nextCursor": null }),
            "agent:search-conversation-files" => json!({ "results": [], "nextCursor": null }),
            "agent:get-status" => provider_status(),
            "agent:get-usage" => json!({ "limits": [
                { "id": "claude", "primary": { "usedPercent": 41, "windowDurationMins": 300, "resetsAt": null }, "secondary": null },
                { "id": "claude", "accountId": "second", "primary": null, "secondary": null }
            ] }),
            _ => Value::Null,
        };
        Box::pin(async move { Ok(answer) })
    }
    fn call_as<'a>(&'a self, _: &'a str, _: Value, _: &'a Caller) -> Answer<'a, Value> {
        Box::pin(async { Ok(Value::Null) })
    }
    fn channels<'a>(&'a self, op: &'a str, payload: Value, caller: &'a Caller) -> Answer<'a, Value> {
        let members = |ids: &[&str]| json!({ "members": ids.iter().map(|id| json!({ "agentId": id })).collect::<Vec<_>>() });
        let answer = match (op, payload.as_str()) {
            ("get", Some("channel-open")) => members(&[OPEN, CLOSED]),
            ("get", Some("channel-closed")) => members(&[CLOSED]),
            ("get", Some("channel-empty")) => json!({ "members": [], "instructions": "Old" }),
            ("made", Some("channel-empty")) => json!(caller.id == self.maker),
            ("get", Some("channel-folders")) => json!({ "members": [{ "agentId": OPEN }], "folders": ["/w/shared"] }),
            ("get", Some("channel-browser")) => channel(&self.browser_choice.lock().unwrap()),
            ("list", _) => json!([channel(&self.browser_choice.lock().unwrap())]),
            ("command", _) => {
                self.commands.lock().unwrap().push(payload.clone());
                let draft = payload["draft"].clone();
                let stored = self.browser_choice.lock().unwrap().clone();
                let mut changed = channel(draft.get("browser").unwrap_or(&stored));
                if draft["members"].is_array() {
                    changed["members"] = draft["members"].clone();
                }
                if let Some(isolated) = draft.get("isolated") {
                    changed["isolated"] = isolated.clone();
                }
                self.saved.lock().unwrap().push(draft);
                changed
            }
            _ => Value::Null,
        };
        Box::pin(async move { Ok(answer) })
    }
    fn agent_for_request(&self, request_id: Value) -> BoxFuture<'_, Option<String>> {
        let agent = match request_id.as_i64() {
            Some(1) => Some(OPEN.to_string()),
            Some(2) => Some(CLOSED.to_string()),
            _ => None,
        };
        Box::pin(async move { agent })
    }
    fn prepare_attachment(&self, _: String, _: String, _: Vec<u8>) -> Answer<'_, Value> {
        Box::pin(async { Ok(Value::Null) })
    }
    fn discard_attachment(&self, _: String) -> Answer<'_, ()> {
        Box::pin(async { Ok(()) })
    }
    fn resolve_avatar(&self, _: String) -> BoxFuture<'_, Option<Value>> {
        Box::pin(async { None })
    }
    fn resolve_attachment(&self, id: String) -> Answer<'_, Option<Value>> {
        let found = id.starts_with("file-").then(|| json!({ "path": self.file, "mimeType": "text/plain", "name": "note.txt" }));
        Box::pin(async move { Ok(found) })
    }
    fn attachment_owners(&self, id: String) -> Answer<'_, AttachmentOwners> {
        let list = |ids: &[&str]| ids.iter().map(|id| id.to_string()).collect::<Vec<_>>();
        let (agents, channels) = match id.as_str() {
            "file-closed" => (list(&[CLOSED]), list(&[])),
            "file-open" => (list(&[OPEN]), list(&[])),
            "file-both" => (list(&[CLOSED, OPEN]), list(&[])),
            "file-channel-open" => (list(&[]), list(&["channel-open"])),
            "file-channel-closed" => (list(&[]), list(&["channel-closed"])),
            _ => (list(&[]), list(&[])),
        };
        Box::pin(async move { Ok(AttachmentOwners { agents, channels, chats: Vec::new() }) })
    }
    fn accept_with_phone(&self, request_id: Value, _: bool, _: Value) -> Answer<'_, ()> {
        self.accepted.lock().unwrap().push(request_id);
        Box::pin(async { Ok(()) })
    }
}

struct McpOwners;

impl TeamMcpOwners for McpOwners {
    fn level(&self, mcp_server_id: &str, _: &str) -> String {
        if mcp_server_id == "mcp-own" { "manage" } else { "none" }.into()
    }
    fn add<'a>(&'a self, _: &'a str, _: &'a str) -> Answer<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn remove<'a>(&'a self, _: &'a str) -> Answer<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn sign_in_key(&self, url: &str) -> String {
        url.to_string()
    }
    fn public_address<'a>(&'a self, _: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(async { true })
    }
}

#[derive(Default)]
struct App {
    projects: Mutex<Value>,
    explored: Mutex<Vec<(String, Value)>>,
}

impl TeamAppCalls for App {
    fn call<'a>(&'a self, channel: &'a str, payload: Value) -> Answer<'a, Value> {
        let answer = match channel {
            "agent:admin:list-browser-tab-profiles" => json!([
                { "tabId": "tab-open", "name": "Work", "hue": 30 },
                { "tabId": "tab-closed", "name": "Closed", "hue": 30 }
            ]),
            "projects:list" => self.projects.lock().unwrap().clone(),
            "storage:get-disk" => json!({ "freeBytes": 5_000, "totalBytes": 9_000, "userBytes": 2_000 }),
            "storage:get-usage" => json!({ "scope": "host", "agentId": null, "conversationId": null, "scannedAt": "2026-12-20T00:00:00.000Z",
                "freeBytes": 7_777, "breakdown": [{ "category": "caches", "bytes": 6_666, "removable": true }], "agents": [], "conversations": [], "files": [],
                "truncated": false }),
            _ => {
                self.explored.lock().unwrap().push((channel.to_string(), payload));
                json!({})
            }
        };
        Box::pin(async move { Ok(answer) })
    }
    fn has(&self, _: &str) -> bool {
        true
    }
    fn member_projects_root(&self) -> BoxFuture<'_, Option<std::path::PathBuf>> {
        Box::pin(async { None })
    }
    fn project_call<'a>(&'a self, _: &'a str, _: Value, _: Option<String>, _: Option<Value>) -> Answer<'a, Value> {
        Box::pin(async { Ok(Value::Null) })
    }
}

/// Two tabs: one of each agent.
#[derive(Default)]
struct Browser {
    opened: Mutex<Vec<(Option<String>, Option<String>)>>,
    /// Who controls each tab.
    control: Mutex<HashMap<String, TabHolder>>,
    /// The open view.
    view: Mutex<Option<tokio::sync::mpsc::UnboundedSender<ViewEvent>>>,
}

fn tabs() -> Value {
    json!([
        { "id": "tab-open", "title": "", "url": "https://example.test/", "loading": false, "ownerAgentId": OPEN, "ownerThreadId": "task-open" },
        { "id": "tab-closed", "title": "", "url": "https://example.test/", "loading": false, "ownerAgentId": CLOSED, "ownerThreadId": "task-closed" }
    ])
}

impl TeamBrowser for Browser {
    fn list_tabs(&self) -> BoxFuture<'_, Value> {
        Box::pin(async { tabs() })
    }
    fn display_state(&self) -> BoxFuture<'_, Value> {
        Box::pin(async { Value::Null })
    }
    fn control_state(&self) -> BoxFuture<'_, Value> {
        Box::pin(async { json!({ "sessions": [] }) })
    }
    fn open(&self, _: String, thread: Option<String>, agent: Option<String>, _: bool) -> Answer<'_, Value> {
        let tab = json!({
            "id": "tab-new", "title": "", "url": "https://example.test/", "loading": false,
            "ownerThreadId": thread, "ownerAgentId": agent
        });
        self.opened.lock().unwrap().push((thread, agent));
        Box::pin(async move { Ok(tab) })
    }
    fn tab_action(&self, _: String, _: TabAction) -> Answer<'_, Value> {
        Box::pin(async { Ok(Value::Null) })
    }
    fn start_view(&self, _: String, _: ViewOptions) -> Answer<'_, StartedView> {
        let (sender, events) = tokio::sync::mpsc::unbounded_channel();
        *self.view.lock().unwrap() = Some(sender);
        Box::pin(async { Ok((7, events)) })
    }
    fn view_context_menu(&self, _: u64, _: (f64, f64), _: (u32, u32)) -> Answer<'_, Value> {
        Box::pin(async { Ok(Value::Null) })
    }
    fn take_user_control(&self, tab: String, holder: TabHolder) -> Answer<'_, ()> {
        self.control.lock().unwrap().insert(tab, holder);
        Box::pin(async { Ok(()) })
    }
    fn release_user_control(&self, _: String) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
    fn release_member_control(&self, ended: ControlEnded) -> BoxFuture<'_, ()> {
        self.control.lock().unwrap().retain(|tab, holder| !ended(tab, holder));
        Box::pin(async {})
    }
    fn start_teach(&self, _: String, _: TabHolder) -> Answer<'_, ()> {
        Box::pin(async { Ok(()) })
    }
    fn stop_teach(&self, _: String, _: TabHolder, _: bool) -> BoxFuture<'_, Value> {
        Box::pin(async { json!([]) })
    }
    fn stop_loading(&self, _: String) -> Answer<'_, ()> {
        Box::pin(async { Ok(()) })
    }
    fn answer_permission(&self, _: Value) -> Answer<'_, ()> {
        Box::pin(async { Ok(()) })
    }
    fn answer_http_sign_in(&self, _: Value) -> Answer<'_, ()> {
        Box::pin(async { Ok(()) })
    }
    fn import_sign_in(&self, _: String, _: Vec<Value>, _: Option<Value>) -> Answer<'_, (u64, u64)> {
        Box::pin(async { Ok((0, 0)) })
    }
    fn set_visible(&self, _: Value) -> Answer<'_, ()> {
        Box::pin(async { Ok(()) })
    }
    fn stop_view(&self, _: u64) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
    fn check_view_input(&self, _: &Value) -> bool {
        false
    }
    fn view_input(&self, _: u64, _: Value, _: Option<(u32, u32)>) -> Answer<'_, ()> {
        Box::pin(async { Ok(()) })
    }
    fn view_copy(&self, _: u64, _: usize) -> Answer<'_, Option<String>> {
        Box::pin(async { Ok(None) })
    }
    fn view_dialog(&self, _: u64, _: String, _: bool) -> Answer<'_, ()> {
        Box::pin(async { Ok(()) })
    }
    fn view_keep_file(&self, view: u64, name: String, bytes: Vec<u8>) -> Answer<'_, String> {
        Box::pin(async move { Ok(format!("{view} {name} {}", bytes.len())) })
    }
    fn view_files(&self, _: u64, _: String, _: Vec<String>) -> Answer<'_, ()> {
        Box::pin(async { Ok(()) })
    }
    fn view_drop(&self, _: u64, _: (f64, f64), _: (u32, u32), _: Vec<String>) -> Answer<'_, ()> {
        Box::pin(async { Ok(()) })
    }
}

#[derive(Default)]
struct DevServers {
    calls: Mutex<Vec<String>>,
    starters: Mutex<Vec<String>>,
    stopped: Mutex<Vec<String>>,
    before_the_answer: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

fn dev_server() -> Value {
    json!({
        "id": "dev-1", "name": "Site", "command": "bun run dev", "cwd": "/w", "status": "running", "pid": 7,
        "ports": [5173], "startedAt": 1, "exitCode": null, "agentId": null, "scriptId": null, "path": null
    })
}

impl DevServers {
    fn answer(&self, call: &str, answer: Value) -> Answer<'_, Value> {
        self.calls.lock().unwrap().push(call.to_string());
        Box::pin(async move { Ok(answer) })
    }
}

impl TeamDevServers for DevServers {
    fn list(&self) -> Vec<Value> {
        vec![dev_server()]
    }
    fn start(&self, _: Value, person: Option<String>) -> Answer<'_, StartedServer> {
        self.calls.lock().unwrap().push("start".into());
        self.starters.lock().unwrap().extend(person);
        if let Some(work) = self.before_the_answer.lock().unwrap().take() {
            work();
        }
        Box::pin(async { Ok(StartedServer { server: dev_server(), new: true }) })
    }
    fn stop<'a>(&'a self, _: &'a str) -> Answer<'a, Value> {
        self.answer("stop", json!({ "id": "dev-1", "name": "Site", "command": "bun run dev", "cwd": "/w", "status": "failed", "pid": null,
            "ports": [], "startedAt": 1, "exitCode": -1, "agentId": null, "scriptId": null, "path": null }))
    }
    fn restart<'a>(&'a self, _: &'a str, _: Option<String>) -> Answer<'a, Value> {
        self.answer("restart", dev_server())
    }
    fn remove<'a>(&'a self, _: &'a str) -> Answer<'a, ()> {
        self.calls.lock().unwrap().push("remove".into());
        Box::pin(async { Ok(()) })
    }
    fn logs(&self, _: &str) -> Result<String, ServiceFailure> {
        Ok("ready".into())
    }
    fn set_path(&self, _: &str, _: &str) -> Result<Value, ServiceFailure> {
        Ok(dev_server())
    }
    fn scripts<'a>(&'a self, _: &'a str) -> Answer<'a, Value> {
        self.answer("scripts", json!({ "scripts": [], "setupScriptId": null, "runSetupOnNewChat": false }))
    }
    fn save_scripts<'a>(&'a self, _: &'a str, scripts: Value) -> Answer<'a, Value> {
        self.answer("save-scripts", scripts)
    }
    fn starters(&self) -> Vec<String> {
        self.starters.lock().unwrap().clone()
    }
    fn stop_started_by(&self, member_id: &str) {
        self.starters.lock().unwrap().retain(|person| person != member_id);
        self.stopped.lock().unwrap().push(member_id.to_string());
    }
}

/// The people of the server: the owner, an admin, and three members with `chat`, `view` and no level on [`CLOSED`].
const PEOPLE: [&str; 5] = ["owner", "admin", "chatter", "viewer", "outsider"];

struct Setup {
    api: Arc<LoopbackTeamApi>,
    port: u16,
    tokens: HashMap<&'static str, String>,
    ids: HashMap<&'static str, String>,
    chat: Arc<Chat>,
    app: Arc<App>,
    browser: Arc<Browser>,
    agents: Arc<Agents>,
    tools: Arc<RemoteTools>,
    dev_servers: Arc<DevServers>,
    records: Arc<Mutex<Vec<ToolRecord>>>,
    _folder: tempfile::TempDir,
}

/// The team file with [`PEOPLE`] signed in, with their session tokens and ids. The passwords take long to hash, so all
/// tests use one file.
fn team() -> &'static (String, HashMap<&'static str, String>, HashMap<&'static str, String>) {
    static TEAM: OnceLock<(String, HashMap<&'static str, String>, HashMap<&'static str, String>)> = OnceLock::new();
    TEAM.get_or_init(|| {
        let folder = tempfile::tempdir().expect("a folder");
        let team_file = folder.path().join("codebot-team-server-v2.json");
        let mut store = TeamStore::open(&team_file);
        store.initialize().expect("initialize");
        store.configure("Test Server", "owner", PASSWORD).expect("configure");
        // The store lets three people in at a time: each person joins and gets disabled, and the test file enables them all.
        for name in &PEOPLE[1..] {
            let role = if *name == "admin" { TeamRole::Admin } else { TeamRole::Member };
            let invite = store.create_invite(role, None, false).expect("an invitation");
            let joined = store.accept_invite(&invite.token, name, PASSWORD).expect("the person joins");
            store.update_member(&joined.member.id, None, Some(true)).expect("disable");
        }
        drop(store);
        let text = std::fs::read_to_string(&team_file).expect("the team file");
        std::fs::write(&team_file, text.replace("\"disabled\":true", "\"disabled\":false").replace("\"disabled\": true", "\"disabled\": false"))
            .expect("write the team file");
        let mut store = TeamStore::open(&team_file);
        store.initialize().expect("initialize again");
        let (mut tokens, mut ids) = (HashMap::new(), HashMap::new());
        for name in PEOPLE {
            let signed = store.login(name, PASSWORD).expect("the person signs in");
            tokens.insert(name, signed.session_token);
            ids.insert(name, signed.member.id);
        }
        drop(store);
        let mut file: Value = serde_json::from_str(&std::fs::read_to_string(&team_file).expect("the team file")).expect("JSON");
        for host in file["hosts"].as_array_mut().expect("the hosts") {
            for member in host["members"].as_array_mut().expect("the members") {
                member["email"] = json!(format!("{}@example.test", member["username"].as_str().expect("a name")));
            }
        }
        (file.to_string(), tokens, ids)
    })
}

async fn setup() -> Setup {
    let folder = tempfile::tempdir().expect("a folder");
    let file = folder.path().join("note.txt");
    std::fs::write(&file, "the file").expect("write the file");
    let (text, tokens, ids) = tokio::task::spawn_blocking(team).await.expect("the team").clone();
    let team_file = folder.path().join("codebot-team-server-v2.json");
    std::fs::write(&team_file, text).expect("write the team file");
    let mut store = TeamStore::open(&team_file);
    store.initialize().expect("initialize");
    let store = SharedTeamStore::new(store);
    let agents = Agents { store: Some(store.clone()), roles: Some(AgentAccessStore::new(folder.path())), ..Agents::default() };
    let tools = RemoteTools::new(folder.path());
    tools.set_members(store.clone());
    let dev_servers = Arc::new(DevServers::default());
    tools.set_dev_servers(dev_servers.clone());
    let records = Arc::new(Mutex::new(Vec::new()));
    let kept = Arc::clone(&records);
    tools.set_recorder(Box::new(move |record| kept.lock().unwrap().push(record)));
    let (set_tools, set_dev_servers) = (Arc::clone(&tools), Arc::clone(&dev_servers));
    agents.levels.lock().unwrap().extend([(ids["chatter"].clone(), "chat"), (ids["viewer"].clone(), "view")]);
    let control = Arc::new(TeamBrowserControl::default());
    let screen = Arc::new(IdleRemoteScreen::new("darwin", false, false, None));
    let api = Arc::new(LoopbackTeamApi::new(store, screen, control.clone(), None, None));
    control.attach(&api);
    let chat = Arc::new(Chat {
        file: file.display().to_string(),
        accepted: Mutex::default(),
        browser_choice: Mutex::new(json!({ "kind": "members" })),
        saved: Mutex::default(),
        commands: Mutex::default(),
        calls: Mutex::default(),
        maker: ids["viewer"].clone(),
    });
    let app = Arc::new(App::default());
    let browser = Arc::new(Browser::default());
    let agents = Arc::new(agents);
    let (set_chat, set_app, set_browser, set_agents) =
        (Arc::clone(&chat), Arc::clone(&app), Arc::clone(&browser), Arc::clone(&agents));
    api.install_routes(move |routes| {
        routes.set_agents(set_agents);
        routes.set_chat_agents(set_chat);
        routes.set_app(set_app);
        routes.set_mcp_owners(Arc::new(McpOwners));
        routes.set_browser(set_browser);
        routes.set_remote_tools(set_tools);
        routes.set_dev_servers(set_dev_servers);
    });
    let port = api.start().await.expect("start").expect("a port");
    Setup { api, port, tokens, ids, chat, app, browser, agents, tools, dev_servers, records, _folder: folder }
}

impl Setup {
    async fn send(&self, who: &str, method: &str, target: &str, body: Option<Value>) -> (u16, String) {
        self.send_without(who, method, target, body, &[]).await
    }

    async fn send_without(&self, who: &str, method: &str, target: &str, body: Option<Value>, unknown: &[&str]) -> (u16, String) {
        let served = self.api.served_capabilities();
        let capabilities = served.into_iter().filter(|name| !unknown.contains(&name.as_str())).collect::<Vec<_>>().join(",");
        let mut request = format!(
            "{method} {target} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\nCodeBot-Protocol-Version: 10\r\n\
             CodeBot-App-Version: 1.2.3\r\nCodeBot-Capabilities: {capabilities}\r\nAuthorization: Bearer {}\r\n",
            self.port, self.tokens[who]
        );
        let body = body.map(|body| body.to_string()).unwrap_or_default();
        if !body.is_empty() {
            request.push_str(&format!("Content-Type: application/json\r\nContent-Length: {}\r\n", body.len()));
        }
        request.push_str("\r\n");
        request.push_str(&body);
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).await.expect("connect");
        stream.write_all(request.as_bytes()).await.expect("write");
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.expect("read");
        let text = String::from_utf8_lossy(&raw).to_string();
        let (head, body) = text.split_once("\r\n\r\n").expect("a head");
        (head.split(' ').nth(1).and_then(|code| code.parse().ok()).expect("a status"), body.to_string())
    }

    /// The status of the same request for each of [`PEOPLE`], in order.
    async fn statuses(&self, method: &str, target: &str, body: Option<Value>) -> [u16; 5] {
        let mut out = [0; 5];
        for (index, who) in PEOPLE.into_iter().enumerate() {
            out[index] = self.send(who, method, target, body.clone()).await.0;
        }
        out
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn phone_feedback_needs_the_chat_level_on_the_agent_of_the_approval() {
    let setup = setup().await;
    let send = |id: i64| setup.statuses("POST", "/v1/agent-approvals/send-phone-feedback", Some(json!({ "requestId": id, "phone": { "platform": "iOS", "appVersion": "1", "system": "26", "network": "wifi", "log": "" } })));
    assert_eq!(send(1).await, [204; 5], "everyone can use the open agent");
    setup.chat.accepted.lock().unwrap().clear();
    assert_eq!(send(2).await, [204, 204, 204, 403, 404]);
    assert_eq!(setup.chat.accepted.lock().unwrap().len(), 3, "a refused request does not reach the approval");
    // The approval service answers an id that is not pending, as before.
    assert_eq!(send(99).await, [204; 5]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_is_open_to_the_members_who_see_one_of_its_chats() {
    let setup = setup().await;
    let people = &setup;
    let get = |id: &'static str| async move { people.statuses("GET", &format!("/v1/attachments/{id}"), None).await };
    for id in ["file-open", "file-both", "file-channel-open", "file-draft"] {
        assert_eq!(get(id).await, [200; 5], "{id}");
    }
    for id in ["file-closed", "file-channel-closed"] {
        assert_eq!(get(id).await, [200, 200, 200, 200, 404], "{id}");
    }
    assert_eq!(get("unknown").await, [404; 5]);
    // The answer does not say that the file exists.
    let closed = setup.send("outsider", "GET", "/v1/attachments/file-closed", None).await;
    assert_eq!(closed, setup.send("outsider", "GET", "/v1/attachments/unknown", None).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_tab_profiles_leave_out_the_tabs_of_a_hidden_agent() {
    let setup = setup().await;
    for who in PEOPLE {
        let (status, body) = setup.send(who, "POST", "/v1/browser/tab-profiles", Some(json!({}))).await;
        assert_eq!(status, 200, "{who}: {body}");
        assert!(body.contains("tab-open"), "{who}: {body}");
        assert_eq!(body.contains("tab-closed"), matches!(who, "owner" | "admin"), "{who}: {body}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tab_opens_only_for_a_chat_that_the_member_sees() {
    let setup = setup().await;
    let open = |thread: Value, agent: Value| {
        setup.statuses("POST", "/v1/browser/open", Some(json!({ "url": "https://example.test/", "ownerThreadId": thread, "ownerBotId": agent })))
    };
    let (closed, opened) = (format!("thread-{CLOSED}"), format!("thread-{OPEN}"));
    // A tab without a chat, the chat of the agent, another chat of the agent, and the chat of a tab.
    assert_eq!(open(Value::Null, Value::Null).await, [201, 201, 403, 403, 403], "a tab without an agent");
    for (thread, agent) in [(json!(opened), json!(OPEN)), (json!("task-new"), json!(OPEN))] {
        assert_eq!(open(thread.clone(), agent.clone()).await, [201; 5], "{thread} {agent}");
    }
    setup.browser.opened.lock().unwrap().clear();
    for (thread, agent) in [(json!(closed), Value::Null), (json!("task-closed"), Value::Null), (json!(closed), json!(CLOSED))] {
        let statuses = open(thread.clone(), agent.clone()).await;
        assert_eq!(statuses[..2], [201, 201], "{thread} {agent}");
        assert!(statuses[2..].iter().all(|status| matches!(status, 403 | 404)), "{thread} {agent}: {statuses:?}");
    }
    assert_eq!(open(json!(closed), json!(OPEN)).await, [201, 201, 201, 201, 404], "the chat of another agent");
    assert_eq!(setup.browser.opened.lock().unwrap().len(), 10);
    assert_eq!(open(json!("unknown"), Value::Null).await, [201, 201, 403, 403, 403], "an unknown chat without an agent");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_explorer_checks_the_agent_whose_files_it_uses() {
    let setup = setup().await;
    // The outsider owns a project with the open agent.
    *setup.app.projects.lock().unwrap() = json!([{ "id": "p1", "ownerId": setup.ids["outsider"], "agentIds": [OPEN] }]);
    let own = [200, 200, 403, 403, 200];
    let admins = [200, 200, 403, 403, 403];
    let list = |input: Value| setup.statuses("POST", "/v1/explorer/list", Some(json!({ "input": input })));
    let roots = |input: Value| setup.statuses("POST", "/v1/explorer/roots", Some(json!({ "input": input })));
    assert_eq!(roots(json!({ "agentId": OPEN })).await, own);
    assert_eq!(roots(json!({ "agentId": CLOSED })).await, admins);
    assert_eq!(roots(json!({ "agentId": CLOSED, "scope": { "agentId": OPEN } })).await, admins);
    assert_eq!(list(json!({ "scope": { "agentId": OPEN }, "path": "/w" })).await, own);
    assert_eq!(list(json!({ "scope": { "agentId": CLOSED }, "path": "/w" })).await, admins);
    assert_eq!(list(json!({ "agentId": OPEN, "scope": { "agentId": CLOSED }, "path": "/w" })).await, admins);
    assert_eq!(list(json!({ "scope": { "agentId": "unknown" }, "path": "/w" })).await, admins);
    assert!(!setup.app.explored.lock().unwrap().is_empty());
}

fn save(members: &[&str], browser: Value) -> Value {
    let members: Vec<Value> = members.iter().map(|id| json!({ "agentId": id })).collect();
    let mut draft = json!({ "name": "Team", "title": "", "instructions": "", "members": members, "leadAgentId": null });
    if !browser.is_null() {
        draft["browser"] = browser;
    }
    json!({ "type": "save", "operationId": "save-1", "channelId": "channel-browser", "draft": draft })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_browser_of_a_channel_goes_only_to_an_agent_with_the_chat_level() {
    let setup = setup().await;
    let member = |id: &str| json!({ "kind": "member", "agentId": id });
    let both = [OPEN, CLOSED];
    let command = |body: Value| setup.statuses("POST", "/v1/channels/commands", Some(body));
    // Both agents are in the channel already; only the choice changes.
    assert_eq!(command(save(&both, member(CLOSED))).await, [200, 200, 200, 403, 404]);
    assert_eq!(setup.chat.saved.lock().unwrap().len(), 3, "a refused save does not reach the channel");
    for browser in [member(OPEN), json!({ "kind": "none" }), json!({ "kind": "members" }), Value::Null] {
        assert_eq!(command(save(&both, browser.clone())).await, [200; 5], "{browser}");
    }
    // The choice of somebody else does not stop a save that keeps it.
    *setup.chat.browser_choice.lock().unwrap() = member(CLOSED);
    assert_eq!(command(save(&both, member(CLOSED))).await, [200; 5]);
    assert_eq!(command(save(&both, member(OPEN))).await, [200; 5]);
    // An agent that is not in the channel is refused for everyone without the level, also in a new channel.
    let mut new_channel = save(&both, member(CLOSED));
    new_channel["channelId"] = json!("channel-new");
    assert_eq!(command(new_channel).await, [200, 200, 200, 403, 404]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_channel_with_folders_takes_new_agents_only_from_an_admin() {
    let setup = setup().await;
    let command = |channel: &str, members: &[&str]| {
        let mut body = save(members, Value::Null);
        body["channelId"] = json!(channel);
        body
    };
    let (status, answer) = setup.send("chatter", "POST", "/v1/channels/commands", Some(command("channel-folders", &[OPEN, CLOSED]))).await;
    assert_eq!(status, 403, "{answer}");
    assert!(setup.chat.saved.lock().unwrap().is_empty());
    for who in ["owner", "admin"] {
        let (status, answer) = setup.send(who, "POST", "/v1/channels/commands", Some(command("channel-folders", &[OPEN, CLOSED]))).await;
        assert_eq!(status, 200, "{who}: {answer}");
    }
    assert_eq!(setup.statuses("POST", "/v1/channels/commands", Some(command("channel-folders", &[OPEN]))).await, [200; 5]);
    let (status, answer) = setup.send("chatter", "POST", "/v1/channels/commands", Some(command("channel-new", &[OPEN, CLOSED]))).await;
    assert_eq!(status, 200, "{answer}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_channel_change_needs_the_level_of_its_agents() {
    let setup = setup().await;
    let task = |kind: &str| json!({ "type": kind, "operationId": "op", "channelId": "channel-closed", "taskId": "t", "recipientAgentId": null });
    let mut rename = save(&[CLOSED], Value::Null);
    rename["channelId"] = json!("channel-closed");
    let send = json!({ "type": "send", "operationId": "op", "channelId": "channel-closed", "text": "Hello", "recipientAgentId": null, "replyToMessageId": null, "attachmentDraftIds": [] });
    for body in [send, rename, task("stop"), task("resume"), task("cancel")] {
        assert_eq!(setup.statuses("POST", "/v1/channels/commands", Some(body.clone())).await, [200, 200, 200, 403, 404], "{body}");
    }
    let statuses = |path: &'static str, channel: &str| {
        let body = json!({ "channelId": channel, "memoryId": "m", "text": "x", "routineId": "r", "name": "x", "instruction": "x", "active": true, "timezone": "UTC", "schedule": { "kind": "daily", "time": "09:00" } });
        setup.statuses("POST", path, Some(body))
    };
    for path in ["/v1/channels/memories/create", "/v1/channels/memories/update", "/v1/channels/memories/delete", "/v1/channels/memories/clear"] {
        assert_eq!(statuses(path, "channel-closed").await[2..], [403, 403, 404], "{path}");
        for (channel, may) in [
            ("channel-open", [true, true, false, false, false]),
            ("channel-folders", [true; 5]),
            ("channel-empty", [true, true, false, true, false]),
        ] {
            let got = statuses(path, channel).await;
            assert_eq!(got.map(|status| status != 403), may, "{path} {channel}: {got:?}");
        }
    }
    for path in ["/v1/channels/routines/create", "/v1/channels/routines/update", "/v1/channels/routines/delete", "/v1/channels/routines/test"] {
        let got = statuses(path, "channel-open").await;
        assert_eq!(got[2..], [403, 403, 403], "{path}");
        assert!(got[..2].iter().all(|status| *status != 403), "{path}: {got:?}");
        assert!(statuses(path, "channel-folders").await.iter().all(|status| *status != 403), "{path}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_instructions_of_a_channel_need_the_right_to_change_all_of_its_agents() {
    let setup = setup().await;
    let change = |channel: &str, members: &[&str], instructions: &str| {
        let mut body = save(members, Value::Null);
        body["channelId"] = json!(channel);
        body["draft"]["instructions"] = json!(instructions);
        body
    };
    for (channel, members, instructions, may) in [
        ("channel-browser", &[OPEN, CLOSED][..], "New", [200, 200, 403, 403, 403]),
        ("channel-browser", &[OPEN, CLOSED][..], "", [200; 5]),
        ("channel-folders", &[OPEN][..], "New", [200; 5]),
        ("channel-empty", &[][..], "New", [200, 200, 403, 200, 403]),
        ("channel-empty", &[][..], "Old", [200, 200, 403, 200, 403]),
        ("channel-new", &[OPEN][..], "New", [200; 5]),
    ] {
        let got = setup.statuses("POST", "/v1/channels/commands", Some(change(channel, members, instructions))).await;
        assert_eq!(got, may, "{channel} {instructions}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_agents_that_a_member_may_not_chat_with_stay_closed_in_a_channel() {
    let setup = setup().await;
    let send = json!({ "type": "send", "operationId": "op", "channelId": "channel-open", "text": "Hello", "recipientAgentId": null, "replyToMessageId": null, "attachmentDraftIds": [], "closedAgentIds": [OPEN] });
    for (who, closed) in [("owner", Value::Null), ("admin", Value::Null), ("chatter", Value::Null), ("viewer", json!([CLOSED])), ("outsider", json!([CLOSED]))] {
        setup.chat.commands.lock().unwrap().clear();
        let (status, answer) = setup.send(who, "POST", "/v1/channels/commands", Some(send.clone())).await;
        assert_eq!(status, 200, "{who}: {answer}");
        let command = setup.chat.commands.lock().unwrap().pop().expect("a command");
        assert_eq!(command["closedAgentIds"], closed, "{who}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_member_who_lost_the_browser_agent_still_reads_and_saves_the_channel() {
    let setup = setup().await;
    let chosen = json!({ "kind": "member", "agentId": CLOSED });
    *setup.chat.browser_choice.lock().unwrap() = chosen.clone();
    for who in PEOPLE {
        let (status, body) = setup.send(who, "GET", "/v1/channels", None).await;
        assert_eq!(status, 200, "{who}: {body}");
        let listed: Value = serde_json::from_str(&body).expect("JSON");
        let want = if who == "outsider" { json!({ "kind": "none" }) } else { chosen.clone() };
        assert_eq!(listed[0]["browser"], want, "{who}");
    }
    // The client sends back what it got: the stored choice and the hidden member stay.
    let body = save(&[OPEN], json!({ "kind": "none" }));
    let (status, answer) = setup.send("outsider", "POST", "/v1/channels/commands", Some(body)).await;
    assert_eq!(status, 200, "{answer}");
    assert!(!answer.contains(CLOSED), "{answer}");
    let saved = setup.chat.saved.lock().unwrap().pop().expect("a save");
    assert_eq!(saved["browser"], chosen);
    assert_eq!(saved["members"], json!([{ "agentId": OPEN }, { "agentId": CLOSED }]));
    // A person who sees the agent turns the browser off.
    let (status, _) = setup.send("chatter", "POST", "/v1/channels/commands", Some(save(&[OPEN, CLOSED], json!({ "kind": "none" })))).await;
    assert_eq!(status, 200);
    assert_eq!(setup.chat.saved.lock().unwrap().pop().expect("a save")["browser"], json!({ "kind": "none" }));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_computer_gets_the_switches_and_the_threads_of_a_channel() {
    let setup = setup().await;
    let served = setup.api.served_capabilities();
    for name in ["channel-attention-v1", "channel-browser-v1", "channel-isolation-v1"] {
        assert!(served.contains(name), "{name}");
    }
    let open = json!({ "agentId": OPEN, "threadId": "thread-open" });
    for (who, threads) in [
        ("viewer", json!([open, { "agentId": CLOSED, "threadId": "thread-closed" }])),
        ("outsider", json!([open])),
    ] {
        let (status, body) = setup.send(who, "GET", "/v1/channels", None).await;
        assert_eq!(status, 200, "{who}: {body}");
        let listed: Value = serde_json::from_str(&body).expect("JSON");
        assert_eq!(listed[0]["threads"], threads, "{who}");
        assert_eq!(listed[0]["openTasks"], json!(2), "{who}");
        assert_eq!(listed[0]["isolated"], json!(false), "{who}");
        assert_eq!(listed[0]["lastMessage"]["author"], json!({ "kind": "agent", "id": OPEN }), "{who}");
    }
    let mut isolated = save(&[OPEN, CLOSED], json!({ "kind": "members" }));
    isolated["draft"]["isolated"] = json!(true);
    let (status, body) = setup.send("chatter", "POST", "/v1/channels/commands", Some(isolated)).await;
    assert_eq!(status, 200, "{body}");
    let answer: Value = serde_json::from_str(&body).expect("JSON");
    assert_eq!(answer["isolated"], json!(true));
    assert_eq!(setup.chat.saved.lock().unwrap().pop().expect("a save")["isolated"], json!(true));
}

struct Peer {
    frames: Arc<Mutex<Vec<Value>>>,
    out: tokio::sync::mpsc::UnboundedSender<Message>,
}

impl Peer {
    async fn open(setup: &Setup, who: &str) -> Self {
        let mut request = format!("ws://127.0.0.1:{}/v1/events", setup.port).into_client_request().expect("a request");
        let protocols = format!("codebot-team-v1, codebot-token.{}", setup.tokens[who]);
        request.headers_mut().insert("Sec-WebSocket-Protocol", protocols.parse().expect("a header"));
        let (mut socket, _) = tokio_tungstenite::connect_async(request).await.expect("the socket opens");
        let frames = Arc::new(Mutex::new(Vec::new()));
        let got = Arc::clone(&frames);
        let (out, mut outgoing) = tokio::sync::mpsc::unbounded_channel::<Message>();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    frame = socket.next() => match frame {
                        Some(Ok(Message::Text(text))) => got.lock().unwrap().push(serde_json::from_str(text.as_str()).expect("JSON")),
                        Some(Ok(_)) => {}
                        _ => break,
                    },
                    message = outgoing.recv() => match message {
                        Some(message) => socket.send(message).await.expect("send"),
                        None => break,
                    },
                }
            }
        });
        let peer = Self { frames, out };
        peer.say(json!({ "type": "agent-event-scope", "includeConversations": false, "capabilities": [] }));
        peer
    }

    fn say(&self, event: Value) {
        self.out.send(Message::text(event.to_string())).expect("the socket task runs");
    }

    /// The agents that `member_id` typed to in the presence events, as this client got them.
    fn typing_of(&self, member_id: &str) -> Vec<String> {
        let frames = self.frames.lock().unwrap();
        frames
            .iter()
            .filter(|frame| frame["type"] == "team-presence")
            .flat_map(|frame| frame["snapshot"]["members"].as_array().cloned().unwrap_or_default())
            .filter(|member| member["id"] == member_id)
            .filter_map(|member| member["typingBotId"].as_str().map(str::to_string))
            .collect()
    }
}

/// `typingBotId` of `member_id` in the presence that `who` reads.
async fn read_typing(setup: &Setup, who: &str, member_id: &str) -> Value {
    let (status, body) = setup.send(who, "GET", "/v1/team/presence", None).await;
    assert_eq!(status, 200, "{body}");
    let presence: Value = serde_json::from_str(&body).expect("JSON");
    let members = presence["members"].as_array().expect("the members");
    members.iter().find(|member| member["id"] == member_id).expect("the member")["typingBotId"].clone()
}

async fn shows_online(setup: &Setup, who: &str, member_id: &str) -> Value {
    let (status, body) = setup.send(who, "GET", "/v1/team/presence", None).await;
    assert_eq!(status, 200, "{body}");
    let presence: Value = serde_json::from_str(&body).expect("JSON");
    let members = presence["members"].as_array().expect("the members");
    members.iter().find(|member| member["id"] == member_id).expect("the member")["online"].clone()
}

const SETTLE: Duration = Duration::from_millis(400);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_person_whose_link_stays_broken_is_offline_and_a_short_break_does_not_show() {
    let setup = setup().await;
    setup.api.show_breaks_after(SETTLE);
    let (viewer, reader) = (Peer::open(&setup, "viewer").await, Peer::open(&setup, "chatter").await);
    tokio::time::sleep(SETTLE).await;
    let id = setup.ids["viewer"].as_str();
    let session = setup.agents.store.as_ref().expect("the store").lock().authenticate_session(&setup.tokens["viewer"]);
    let session = &session.expect("the session of the viewer").session_id;
    let told = |reader: &Peer| {
        let frames = reader.frames.lock().unwrap();
        let of = |frame: &Value| frame["snapshot"]["members"].as_array()?.iter().find(|member| member["id"] == id)?["online"].as_bool();
        frames.iter().filter(|frame| frame["type"] == "team-presence").filter_map(of).collect::<Vec<bool>>()
    };
    assert_eq!(shows_online(&setup, "owner", id).await, json!(true));
    let before = told(&reader).len();

    TeamApi::session_path_changed(&*setup.api, session, true);
    tokio::time::sleep(SETTLE / 4).await;
    TeamApi::session_path_changed(&*setup.api, session, false);
    tokio::time::sleep(SETTLE * 2).await;
    assert_eq!(shows_online(&setup, "owner", id).await, json!(true));
    assert_eq!(told(&reader).len(), before, "nobody hears of a short break");

    TeamApi::session_path_changed(&*setup.api, session, true);
    TeamApi::session_path_changed(&*setup.api, session, true);
    assert_eq!(shows_online(&setup, "owner", id).await, json!(true));
    tokio::time::sleep(SETTLE * 2).await;
    assert_eq!(shows_online(&setup, "owner", id).await, json!(false));
    assert_eq!(told(&reader)[before..], [false]);

    TeamApi::session_path_changed(&*setup.api, session, false);
    assert_eq!(shows_online(&setup, "owner", id).await, json!(true));
    tokio::time::sleep(SETTLE).await;
    assert_eq!(told(&reader)[before..], [false, true]);
    drop(viewer);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn typing_to_a_hidden_agent_is_ignored_and_a_hidden_agent_is_not_in_the_presence() {
    let setup = setup().await;
    let mut peers = HashMap::new();
    for who in PEOPLE {
        peers.insert(who, Peer::open(&setup, who).await);
    }
    tokio::time::sleep(SETTLE).await;
    let typing = |agent: &str| json!({ "type": "team-typing", "botId": agent, "typing": true });
    // Typing of the outsider to the hidden agent and to an unknown agent is ignored; the socket stays open.
    let outsider = setup.ids["outsider"].as_str();
    for agent in [CLOSED, "unknown"] {
        peers["outsider"].say(typing(agent));
        tokio::time::sleep(SETTLE).await;
        assert_eq!(read_typing(&setup, "owner", outsider).await, Value::Null, "{agent}");
    }
    peers["outsider"].say(typing(OPEN));
    tokio::time::sleep(SETTLE).await;
    assert_eq!(read_typing(&setup, "owner", outsider).await, json!(OPEN));
    assert_eq!(peers["viewer"].typing_of(outsider), vec![OPEN.to_string()]);

    // The others type to the closed agent: everyone but the outsider sees to whom.
    for who in ["owner", "admin", "chatter", "viewer"] {
        let id = setup.ids[who].as_str();
        peers[who].say(typing(CLOSED));
        tokio::time::sleep(SETTLE).await;
        for reader in PEOPLE {
            let seen = reader != "outsider";
            let want = if seen { json!(CLOSED) } else { Value::Null };
            assert_eq!(read_typing(&setup, reader, id).await, want, "{reader} reads {who}");
            assert_eq!(peers[reader].typing_of(id).contains(&CLOSED.to_string()), seen, "{reader} hears {who}");
        }
    }
    setup.api.stop().await.expect("stop");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_connected_member_gets_the_agents_again_when_the_access_changes() {
    let setup = setup().await;
    let peer = Peer::open(&setup, "outsider").await;
    peer.say(json!({ "type": "agent-event-scope", "includeConversations": false, "capabilities": ["open-providers-v1"] }));
    tokio::time::sleep(SETTLE).await;
    let lists = || {
        let frames = peer.frames.lock().unwrap();
        let ids = |frame: &Value| frame["bots"].as_array().unwrap().iter().map(|agent| agent["id"].clone()).collect::<Vec<_>>();
        frames.iter().filter(|frame| frame["type"] == "bots-changed").map(ids).collect::<Vec<_>>()
    };
    assert!(lists().is_empty(), "{:?}", lists());
    for (level, seen) in [("chat", vec![json!(OPEN), json!(CLOSED)]), ("none", vec![json!(OPEN)])] {
        setup.agents.levels.lock().unwrap().insert(setup.ids["outsider"].clone(), level);
        TeamApi::agent_access_changed(&*setup.api);
        tokio::time::sleep(SETTLE).await;
        assert_eq!(lists().last(), Some(&seen), "the agents after the level {level}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_person_reads_the_own_levels_and_only_the_owner_and_the_admins_change_the_roles() {
    let setup = setup().await;
    let people = &setup;
    let read = |who: &'static str| async move {
        let (status, body) = people.send(who, "POST", "/v1/agent-access", Some(json!({}))).await;
        assert_eq!(status, 200, "{who}: {body}");
        serde_json::from_str::<Value>(&body).expect("JSON")
    };
    for (who, level) in [("owner", "manage"), ("admin", "manage"), ("chatter", "chat"), ("viewer", "view")] {
        assert_eq!(read(who).await["mine"], json!({ OPEN: "manage", CLOSED: level }), "{who}");
    }
    assert_eq!(read("outsider").await, json!({ "revision": 0, "mine": { OPEN: "manage" } }), "a member reads no roles");
    let role = json!({ "id": "r", "name": "Team", "agents": { CLOSED: "view" }, "memberIds": [setup.ids["outsider"]] });
    let change = json!({ "revision": 0, "everyone": { OPEN: "chat" }, "roles": [role] });
    let set = |revision: i64| {
        let mut change = change.clone();
        change["revision"] = json!(revision);
        setup.statuses("POST", "/v1/agent-access/set", Some(change))
    };
    assert_eq!(set(0).await, [200, 409, 403, 403, 403], "the admin sends an old revision");
    let shown = read("admin").await;
    assert_eq!((&shown["revision"], &shown["roles"][0], &shown["everyone"]), (&json!(1), &role, &change["everyone"]));
    assert_eq!(setup.agents.changed_by.lock().unwrap()[0], json!({ "id": setup.ids["owner"], "name": "owner" }));
    let wrong = setup.send("owner", "POST", "/v1/agent-access/set", Some(json!({ "revision": 1, "everyone": { OPEN: "all" }, "roles": [] }))).await;
    assert_eq!(wrong.0, 400, "{}", wrong.1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_that_knows_the_roles_hears_their_change() {
    let setup = setup().await;
    let (new, old) = (Peer::open(&setup, "viewer").await, Peer::open(&setup, "viewer").await);
    new.say(json!({ "type": "agent-event-scope", "includeConversations": false, "capabilities": ["agent-access-v1"] }));
    tokio::time::sleep(SETTLE).await;
    TeamApi::agent_access_changed(&*setup.api);
    tokio::time::sleep(SETTLE).await;
    let heard = |peer: &Peer| peer.frames.lock().unwrap().iter().filter(|frame| frame["type"] == "agent-access-changed").cloned().collect::<Vec<_>>();
    assert_eq!(heard(&new), [json!({ "type": "agent-access-changed", "revision": 0 })]);
    assert!(heard(&old).is_empty());
}

impl Setup {
    async fn take_control(&self, who: &str, tab: &str) {
        let (status, body) = self.send(who, "POST", "/v1/browser/user-control/take", Some(json!({ "tabId": tab }))).await;
        assert_eq!(status, 200, "{who}: {body}");
        assert!(self.controlled().contains(&tab.to_string()));
    }

    fn controlled(&self) -> Vec<String> {
        self.browser.control.lock().unwrap().keys().cloned().collect()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_gets_its_tab_back_when_the_person_who_controls_it_disconnects() {
    let setup = setup().await;
    let (first, second) = (Peer::open(&setup, "admin").await, Peer::open(&setup, "admin").await);
    let other = Peer::open(&setup, "owner").await;
    tokio::time::sleep(SETTLE).await;
    setup.take_control("admin", "tab-open").await;
    drop(first);
    drop(other);
    tokio::time::sleep(SETTLE).await;
    assert_eq!(setup.controlled(), ["tab-open"], "the person is still connected");
    drop(second);
    tokio::time::sleep(SETTLE).await;
    assert!(setup.controlled().is_empty(), "the person is gone");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_member_who_loses_the_agent_loses_the_control_and_the_view_of_its_tab() {
    let setup = setup().await;
    let level = |level: &'static str| setup.agents.levels.lock().unwrap().insert(setup.ids["outsider"].clone(), level);
    level("manage");
    let peer = Peer::open(&setup, "outsider").await;
    setup.api.browser_changed(&json!({ "tabs": tabs(), "activeTabId": null }));
    setup.take_control("outsider", "tab-closed").await;
    setup.take_control("owner", "tab-open").await;
    let (status, view) = setup.send("outsider", "POST", "/v1/browser/view/sessions", Some(json!({ "tabId": "tab-closed" }))).await;
    assert_eq!(status, 201, "{view}");
    let view: Value = serde_json::from_str(&view).expect("JSON");
    tokio::time::sleep(SETTLE).await;
    level("none");
    TeamApi::agent_access_changed(&*setup.api);
    tokio::time::sleep(SETTLE).await;
    assert_eq!(setup.controlled(), ["tab-open"], "only the control of the member ends");
    let gone = setup.send("outsider", "DELETE", &format!("/v1/browser/view/sessions/{}", view["id"].as_str().expect("an id")), None).await;
    assert_eq!(gone.0, 404, "the view is closed: {}", gone.1);
    let frames = peer.frames.lock().unwrap();
    let last = frames.iter().rfind(|frame| frame["type"] == "browser-changed").expect("the tabs again");
    let shown: Vec<_> = last["tabs"].as_array().unwrap().iter().map(|tab| tab["id"].clone()).collect();
    assert_eq!(shown, [json!("tab-open")]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_member_sends_files_only_to_the_page_that_the_member_sees() {
    let setup = setup().await;
    let (status, view) = setup.send("chatter", "POST", "/v1/browser/view/sessions", Some(json!({ "tabId": "tab-open" }))).await;
    assert_eq!(status, 201, "{view}");
    let view: Value = serde_json::from_str(&view).expect("JSON");
    let files = format!("/v1/browser/view/files?session={}", view["id"].as_str().expect("an id"));
    let send = async |name: &str| setup.statuses("POST", &format!("{files}{name}"), Some(json!("content"))).await;
    assert_eq!(send("&name=a.txt").await, [404; 5], "nobody sees the page yet");

    let address = format!("ws://127.0.0.1:{}{}?files=1", setup.port, view["streamPath"].as_str().expect("a path"));
    let mut request = address.into_client_request().expect("a request");
    let protocol = format!("codebot-token.{}", setup.tokens["chatter"]);
    request.headers_mut().insert("Sec-WebSocket-Protocol", protocol.parse().expect("a header"));
    let (socket, _) = tokio_tungstenite::connect_async(request).await.expect("the view opens");
    tokio::time::sleep(SETTLE).await;
    assert_eq!(send("&name=a.txt").await, [404, 404, 201, 404, 404], "the view belongs to one member");
    assert_eq!(send("").await, [400; 5]);
    let (_, kept) = setup.send("chatter", "POST", &format!("{files}&name=b%20c.txt"), Some(json!("content"))).await;
    assert!(kept.contains("7 b c.txt 9"), "{kept}");
    drop(socket);
    tokio::time::sleep(SETTLE).await;
    assert_eq!(send("&name=a.txt").await, [404; 5], "the view ended");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_member_sees_only_the_tabs_of_its_own_agents() {
    let setup = setup().await;
    for who in PEOPLE {
        let (status, body) = setup.send(who, "GET", "/v1/browser/tabs", None).await;
        assert_eq!(status, 200, "{who}: {body}");
        assert!(body.contains("tab-open"), "{who}: {body}");
        assert_eq!(body.contains("tab-closed"), matches!(who, "owner" | "admin"), "{who}: {body}");
    }
    let navigate = json!({ "tabId": "tab-closed", "url": "https://example.test/" });
    let [owner, admin, rest @ ..] = setup.statuses("POST", "/v1/browser/load", Some(navigate)).await;
    assert!(owner < 300 && admin < 300 && rest.iter().all(|status| *status >= 400), "{owner} {admin} {rest:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_member_cannot_approve_for_the_agent_of_the_owner() {
    let setup = setup().await;
    let answer = |id: i64, decision: &str| setup.statuses("POST", "/v1/approvals/respond", Some(json!({ "requestId": id, "decision": decision })));
    assert_eq!(answer(2, "accept").await, [204, 204, 403, 403, 404]);
    assert_eq!(answer(2, "decline").await, [204, 204, 204, 403, 404]);
    assert_eq!(answer(1, "accept").await, [204; 5]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_member_does_not_get_the_ai_account_emails_of_the_owner() {
    let setup = setup().await;
    for who in PEOPLE {
        let (status, body) = setup.send(who, "GET", "/v1/agents/status", None).await;
        assert_eq!(status, 200, "{who}: {body}");
        let sees = body.contains("owner-ai@example.test") || body.contains("owner-second@example.test");
        assert_eq!(sees, matches!(who, "owner" | "admin"), "{who}: {body}");
        assert!(body.contains(r#""state":"available""#) && body.contains(r#""kind":"claude""#), "{who} keeps the state of the providers: {body}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_member_gets_the_email_of_no_other_person() {
    let setup = setup().await;
    for who in PEOPLE {
        let (status, body) = setup.send(who, "GET", "/v1/team/presence", None).await;
        assert_eq!(status, 200, "{who}: {body}");
        let others = PEOPLE.iter().filter(|other| **other != who && body.contains(&format!("{other}@example.test"))).count();
        let expected = if matches!(who, "owner" | "admin") { PEOPLE.len() - 1 } else { 0 };
        assert_eq!(others, expected, "{who}: {body}");
        assert!(body.contains(&format!("{who}@example.test")), "{who} keeps the own email: {body}");
        let listed = serde_json::from_str::<Value>(&body).unwrap()["members"].as_array().unwrap().len();
        assert_eq!(listed, PEOPLE.len(), "{who} still sees who is on the server");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_member_gets_no_storage_totals_and_no_usage_limits_of_the_owner() {
    let setup = setup().await;
    for who in PEOPLE {
        let admin = matches!(who, "owner" | "admin");
        for path in ["/v1/storage/disk", "/v1/storage/user-files"] {
            let (status, body) = setup.send(who, "POST", path, Some(json!({}))).await;
            assert_eq!(status, 200, "{who} {path}: {body}");
            assert_eq!(body.contains("9000"), admin, "{who} {path}: {body}");
        }
        let (status, body) = setup.send(who, "POST", "/v1/storage/usage", Some(json!({ "scope": "host" }))).await;
        assert_eq!(status, 200, "{who}: {body}");
        assert_eq!((body.contains("7777"), body.contains("6666")), (admin, admin), "{who}: {body}");
        let (status, body) = setup.send(who, "POST", "/v1/storage/usage", Some(json!({ "scope": "agent", "agentId": OPEN }))).await;
        assert_eq!(status, 200, "{who}: {body}");
        assert_eq!((body.contains("7777"), body.contains("6666")), (admin, true), "{who}: {body}");
        let (status, body) = setup.send(who, "POST", "/v1/storage/usage", Some(json!({ "scope": "agent", "agentId": CLOSED }))).await;
        assert_eq!((status, body.contains("6666")), if who == "outsider" { (404, false) } else { (200, true) }, "{who}: {body}");
        let (status, body) = setup.send(who, "GET", "/v1/agents/usage", None).await;
        assert_eq!(status, 200, "{who}: {body}");
        let limits = serde_json::from_str::<Value>(&body).unwrap()["limits"].as_array().unwrap().len();
        assert_eq!(limits, usize::from(admin), "{who}: {body}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_searches_and_the_usage_report_ask_only_for_the_agents_that_the_person_sees() {
    let setup = setup().await;
    let every = |who: &str| if who == "outsider" { json!([OPEN]) } else { json!([OPEN, CLOSED]) };
    let sorted = |value: &Value| {
        let mut ids: Vec<String> = value.as_array().expect("a list").iter().filter_map(|id| id.as_str().map(str::to_string)).collect();
        ids.sort();
        ids
    };
    for who in PEOPLE {
        for (method, path, body, channel) in [
            ("GET", "/v1/messages/search?q=word", None, "agent:search-conversation-messages"),
            ("POST", "/v1/messages/search-threads", Some(json!({ "query": "word", "agentId": null, "cursor": null, "limit": 10 })), "agent:search-conversation-messages"),
            ("POST", "/v1/conversation-files/search", Some(json!({ "query": "word", "cursor": null, "limit": 10 })), "agent:search-conversation-files"),
        ] {
            setup.chat.calls.lock().unwrap().clear();
            let (status, answer) = setup.send(who, method, path, body).await;
            assert_eq!(status, 200, "{who} {path}: {answer}");
            let calls = setup.chat.calls.lock().unwrap().clone();
            let input = calls.iter().find(|(name, _)| name == channel).map(|(_, input)| input.clone()).expect("a search");
            assert_eq!(input.get("agentIds"), (who == "outsider").then(|| json!([OPEN])).as_ref(), "{who} {path}");
        }
        setup.chat.calls.lock().unwrap().clear();
        let range = "startDate=2026-11-16&endDate=2026-11-18&timeZone=UTC";
        setup.send(who, "GET", &format!("/v1/analytics?{range}"), None).await;
        let calls = setup.chat.calls.lock().unwrap().clone();
        let input = calls.iter().find(|(name, _)| name == "host:get-analytics").map(|(_, input)| input.clone()).expect("a report");
        let admin = matches!(who, "owner" | "admin");
        assert_eq!(input.get("agentIds").is_none(), admin, "{who}: {input}");
        if !admin {
            assert_eq!(sorted(&input["agentIds"]), sorted(&every(who)), "{who}");
        }
        let (status, _) = setup.send(who, "GET", &format!("/v1/analytics?agentId=codebot:workflows&{range}"), None).await;
        assert!(admin || status == 404, "{who}: {status}");
        let (status, _) = setup.send(who, "GET", &format!("/v1/analytics?agentId={CLOSED}&{range}"), None).await;
        assert_eq!(status == 404, who == "outsider", "{who}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_member_reads_the_sign_in_app_only_of_an_own_mcp_server() {
    let setup = setup().await;
    let refused = |statuses: [u16; 5]| statuses.map(|status| status == 403);
    let read = |id: &str| setup.statuses("POST", "/v1/admin/mcp-servers/sign-in-app", Some(json!({ "mcpServerId": id })));
    assert_eq!(refused(read("mcp-other").await), [false, false, true, true, true]);
    assert_eq!(refused(read("mcp-own").await), [false; 5]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_host_does_not_wait_for_itself_when_an_agent_asks_for_the_level_of_a_person() {
    let setup = setup().await;
    let service = HostService::new(HostConfig {
        store: setup.api.store(),
        services: codebot_app_services::AppServices::not_ready(),
        policy: None,
        ports: HostPorts {
            screen: Arc::new(IdleRemoteScreen::new("darwin", false, false, None)),
            api: setup.api.clone(),
            webrtc: None,
            browser: Arc::new(NoBrowser),
            locked: None,
            members: Arc::new(NoMemberStores),
        },
        options: HostOptions::default(),
        on_status: None,
    });
    let people = ["admin", "chatter", "viewer", "outsider"].map(|who| setup.ids[who].clone());
    let (answer, levels) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let levels = people.map(|id| [service.channel_person_agent_level(&id, CLOSED), service.member_agent_level(&id, CLOSED)]);
        let _ = answer.send(levels);
    });
    let levels = levels.recv_timeout(Duration::from_secs(10)).expect("the host answers");
    assert_eq!(levels, ["manage", "chat", "view", "none"].map(|level| [level.to_string(), level.to_string()]));
}

/// The voice calls of the app: `(what, agent or call, who)`.
#[derive(Default)]
struct Voice {
    calls: Mutex<Vec<(&'static str, String, String)>>,
    refuse: Mutex<Option<String>>,
}

impl Voice {
    fn note(&self, what: &'static str, of: &str, who: &str) -> usize {
        let mut calls = self.calls.lock().unwrap();
        calls.push((what, of.to_owned(), who.to_owned()));
        calls.iter().filter(|(kind, _, _)| *kind == what).count()
    }

    fn stopped(&self) -> Vec<String> {
        self.calls.lock().unwrap().iter().filter(|(what, _, _)| *what == "stop").map(|(_, call, _)| call.clone()).collect()
    }
}

impl TeamLiveVoice for Voice {
    fn ready(&self) -> bool {
        true
    }
    fn start(&self, input: Value, voice: Option<String>, owner: Value) -> BoxFuture<'static, Result<Value, String>> {
        assert_eq!((voice.as_deref(), &input["sdp"], &owner["sender"]["id"]), (Some("cove"), &json!("offer"), &owner["memberId"]));
        let refused = self.refuse.lock().unwrap().clone();
        let count = self.note("start", input["agentId"].as_str().unwrap(), owner["memberId"].as_str().unwrap());
        Box::pin(async move { refused.map_or_else(|| Ok(json!({ "sessionId": format!("call-{count}"), "sdp": "answer" })), Err) })
    }
    fn stop(&self, call: String, member_id: String) -> BoxFuture<'static, ()> {
        self.note("stop", &call, &member_id);
        Box::pin(async {})
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_member_talks_by_voice_to_an_agent_until_the_connection_or_the_access_ends() {
    let setup = setup().await;
    let voice = Arc::new(Voice::default());
    setup.api.routes().live_voice().set_app(voice.clone());
    let start = |who: &'static str, agent: &'static str| {
        setup.send(who, "POST", "/v1/live-voice/start", Some(json!({ "agentId": agent, "sdp": "offer", "voice": "cove" })))
    };
    let error = |key: &str| json!({ "error": codebot_host::texts::text(key) });
    let json_of = |(status, body): (u16, String)| (status, serde_json::from_str::<Value>(&body).expect("JSON"));
    let unheard = json_of(start("chatter", CLOSED).await);
    assert_eq!(unheard, (409, error("error.voice.live.disconnected")), "nobody hears the end of the call");
    let takes_calls = json!({
        "type": "agent-event-scope", "includeConversations": false, "capabilities": ["open-providers-v1", "live-voice-v1"]
    });
    let (peer, other) = (Peer::open(&setup, "chatter").await, Peer::open(&setup, "owner").await);
    let (viewer, outsider) = (Peer::open(&setup, "viewer").await, Peer::open(&setup, "outsider").await);
    for connected in [&peer, &other, &viewer, &outsider] {
        connected.say(takes_calls.clone());
    }
    tokio::time::sleep(SETTLE).await;
    assert_eq!(start("viewer", CLOSED).await.0, 403);
    assert_eq!(start("outsider", CLOSED).await.0, 404);
    assert!(voice.calls.lock().unwrap().is_empty(), "a refused request reaches no agent");

    let started = json!({ "sessionId": "call-1", "sdp": "answer" });
    assert_eq!(json_of(start("chatter", CLOSED).await), (200, started));
    let said = json!({ "type": "transcript", "sessionId": "call-1", "role": "user", "text": "Hello", "final": true });
    setup.api.live_voice_event(&said, Some(&setup.ids["chatter"]));
    setup.api.live_voice_event(&json!({ "type": "ended", "sessionId": "own", "error": null }), None);
    tokio::time::sleep(SETTLE).await;
    let heard = |peer: &Peer| {
        let frames = peer.frames.lock().unwrap();
        frames.iter().filter(|frame| frame["type"] == "live-voice").cloned().collect::<Vec<_>>()
    };
    let sent = json!({ "type": "live-voice", "kind": "transcript", "sessionId": "call-1", "role": "user", "text": "Hello", "final": true });
    assert_eq!((heard(&peer), heard(&other)), (vec![sent], vec![]), "only the person who calls gets the text");

    TeamApi::agent_access_changed(&*setup.api);
    tokio::time::sleep(SETTLE).await;
    assert!(voice.stopped().is_empty(), "the person still has the agent");
    setup.agents.levels.lock().unwrap().insert(setup.ids["chatter"].clone(), "view");
    TeamApi::agent_access_changed(&*setup.api);
    tokio::time::sleep(SETTLE).await;
    assert_eq!(voice.stopped(), ["call-1"]);

    assert_eq!(start("chatter", OPEN).await.0, 200);
    assert_eq!(start("owner", OPEN).await.0, 200);
    setup.api.live_voice_event(&json!({ "type": "ended", "sessionId": "call-3", "error": "Gone." }), Some(&setup.ids["owner"]));
    tokio::time::sleep(SETTLE).await;
    assert_eq!(heard(&other), [json!({ "type": "live-voice", "kind": "ended", "sessionId": "call-3", "error": "Gone." })]);
    drop((peer, other));
    tokio::time::sleep(SETTLE).await;
    assert_eq!(voice.stopped(), ["call-1", "call-2"], "a call that ended is not stopped again");

    let reason = codebot_host::texts::text_with("error.voice.live.startFailed", &[("reason", "no plan".into())]);
    for (failure, answer) in [
        (reason.clone(), (409, json!({ "error": reason }))),
        ("ENOENT: /w/codex".to_owned(), (500, error("error.team.requestFailed"))),
    ] {
        *voice.refuse.lock().unwrap() = Some(failure);
        assert_eq!(json_of(start("viewer", OPEN).await), answer);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_terminals_and_the_dev_servers_are_for_the_owner_until_the_owner_allows_more() {
    let setup = setup().await;
    let calls = [
        ("/v1/terminals/list", json!({})),
        ("/v1/dev-servers/list", json!({})),
        ("/v1/dev-servers/start", json!({ "cwd": "/w", "command": "bun run dev" })),
        ("/v1/dev-servers/stop", json!({ "id": "dev-1" })),
        ("/v1/dev-servers/restart", json!({ "id": "dev-1" })),
        ("/v1/dev-servers/remove", json!({ "id": "dev-1" })),
        ("/v1/dev-servers/logs", json!({ "id": "dev-1" })),
        ("/v1/dev-servers/set-path", json!({ "id": "dev-1", "path": "/plan" })),
        ("/v1/dev-servers/open", json!({ "id": "dev-1", "port": 5173 })),
        ("/v1/dev-servers/scripts", json!({ "folder": "/w" })),
        ("/v1/dev-servers/scripts/save", json!({ "folder": "/w", "scripts": { "scripts": [], "setupScriptId": null, "runSetupOnNewChat": false } })),
    ];
    for (route, body) in &calls {
        assert_eq!(setup.statuses("POST", route, Some(body.clone())).await, [200, 403, 403, 403, 403], "{route}");
    }
    assert_eq!(setup.dev_servers.calls.lock().unwrap().as_slice(), ["start", "stop", "restart", "remove", "scripts", "save-scripts"]);
    for (route, body) in [
        ("/v1/terminals/open", json!({ "key": "k", "cwd": null, "cols": 80, "rows": 24 })),
        ("/v1/terminals/output", json!({ "id": "t", "after": 0, "waitMs": 0 })),
        ("/v1/terminals/input", json!({ "id": "t", "sequence": 1, "data": "ls" })),
        ("/v1/terminals/resize", json!({ "id": "t", "cols": 80, "rows": 24 })),
        ("/v1/terminals/close", json!({ "id": "t" })),
    ] {
        assert_eq!(setup.send("admin", "POST", route, Some(body)).await.0, 403, "{route}");
    }
    setup.tools.set_policy(parse_policy(&json!({ "access": "admins" })).unwrap()).unwrap();
    assert_eq!(setup.statuses("POST", "/v1/terminals/list", Some(json!({}))).await, [200, 200, 403, 403, 403]);
    assert_eq!(setup.statuses("POST", "/v1/dev-servers/list", Some(json!({}))).await, [200, 200, 403, 403, 403]);
    setup.tools.set_policy(parse_policy(&json!({ "access": "members" })).unwrap()).unwrap();
    assert_eq!(setup.statuses("POST", "/v1/dev-servers/list", Some(json!({}))).await, [200, 403, 403, 403, 403]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_page_opens_only_for_a_port_of_the_dev_server() {
    let setup = setup().await;
    let open = |body: Value| setup.send("owner", "POST", "/v1/dev-servers/open", Some(body));
    let (status, answer) = open(json!({ "id": "dev-1", "port": 5173 })).await;
    assert_eq!((status, serde_json::from_str::<Value>(&answer).unwrap()), (200, json!({ "tabId": "tab-new" })));
    assert_eq!(open(json!({ "id": "dev-1", "port": 22 })).await.0, 400);
    assert_eq!(open(json!({ "id": "dev-2", "port": 5173 })).await.0, 400);
    assert_eq!(setup.browser.opened.lock().unwrap().len(), 1);
    assert_eq!(open(json!({ "id": "dev-1", "port": 5173, "agentId": OPEN, "threadId": "thread-open" })).await.0, 200);
    assert_eq!(setup.browser.opened.lock().unwrap().last().cloned().unwrap(), (Some("thread-open".into()), Some(OPEN.into())));
    let (_, stopped) = setup.send("owner", "POST", "/v1/dev-servers/stop", Some(json!({ "id": "dev-1" }))).await;
    assert_eq!(serde_json::from_str::<Value>(&stopped).unwrap()["exitCode"], 4_294_967_295_u32);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_that_does_not_know_the_tools_gets_a_refusal() {
    let setup = setup().await;
    let unknown = [TERMINALS_CAPABILITY, DEV_SERVERS_CAPABILITY];
    for route in ["/v1/terminals/list", "/v1/dev-servers/list"] {
        assert_eq!(setup.send_without("owner", "POST", route, Some(json!({})), &unknown).await.0, 400, "{route}");
    }
}

#[derive(Default)]
struct Link(Mutex<Vec<String>>);

impl WebRtcGateway for Link {
    fn prepare(&self) -> BoxFuture<'_, HostResult<()>> {
        Box::pin(async { Ok(()) })
    }
    fn start(&self, _: String, _: String, _: String, _: Option<u16>) -> BoxFuture<'_, HostResult<()>> {
        Box::pin(async { Ok(()) })
    }
    fn stop(&self) -> BoxFuture<'_, HostResult<()>> {
        Box::pin(async { Ok(()) })
    }
    fn revoke_session(&self, session_id: String) -> BoxFuture<'_, HostResult<()>> {
        self.0.lock().unwrap().push(session_id);
        Box::pin(async { Ok(()) })
    }
}

#[cfg(unix)]
impl Setup {
    fn let_admins_use_the_tools(&self) {
        self.tools.set_policy(parse_policy(&json!({ "access": "admins" })).unwrap()).unwrap();
    }

    async fn open_terminal(&self, who: &str) {
        let input = json!({ "key": "k", "cwd": null, "cols": 80, "rows": 24 });
        let opened = self.send(who, "POST", "/v1/terminals/open", Some(input)).await;
        assert_eq!(opened.0, 200, "{}", opened.1);
    }

    fn own_people(&self, link: Arc<Link>) -> Arc<HostService> {
        let service = HostService::new(HostConfig {
            store: self.api.store(),
            services: codebot_app_services::AppServices::not_ready(),
            policy: None,
            ports: HostPorts {
                screen: Arc::new(IdleRemoteScreen::new("darwin", false, false, None)),
                api: self.api.clone(),
                webrtc: Some(link),
                browser: Arc::new(NoBrowser),
                locked: None,
                members: Arc::new(NoMemberStores),
            },
            options: HostOptions { local_development_host: true, ..HostOptions::default() },
            on_status: None,
        });
        self.api.attach(&service);
        service
    }

    fn records_of(&self, who: &str) -> Vec<&'static str> {
        let records = self.records.lock().unwrap();
        records.iter().filter(|record| record.member_id == self.ids[who]).map(|record| record.action.kind()).collect()
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_person_without_the_right_loses_the_terminal_and_the_dev_servers_at_once() {
    for (method, body) in [("DELETE", None), ("PATCH", Some(json!({ "role": "member" }))), ("PATCH", Some(json!({ "disabled": true })))] {
        let setup = setup().await;
        let _service = setup.own_people(Arc::default());
        setup.let_admins_use_the_tools();
        setup.open_terminal("admin").await;
        let start = json!({ "cwd": "/w", "command": "bun run dev" });
        for who in ["admin", "owner"] {
            assert_eq!(setup.send(who, "POST", "/v1/dev-servers/start", Some(start.clone())).await.0, 200);
        }
        assert_eq!(setup.dev_servers.starters(), [setup.ids["admin"].clone()], "the servers of the owner have no mark");
        assert_eq!(setup.records_of("admin"), ["terminal-opened", "dev-server-started"]);
        let target = format!("/v1/team/members/{}", setup.ids["admin"]);
        let changed = setup.send("owner", method, &target, body).await;
        assert!(changed.0 < 300, "{changed:?}");
        assert_eq!(setup.records_of("admin"), ["terminal-opened", "dev-server-started", "terminal-closed"]);
        assert_eq!(setup.dev_servers.stopped.lock().unwrap().first(), Some(&setup.ids["admin"]));
        assert_ne!(setup.send("admin", "POST", "/v1/terminals/list", Some(json!({}))).await.0, 200);
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sign_out_and_a_closed_session_end_the_terminal() {
    let setup = setup().await;
    setup.let_admins_use_the_tools();
    setup.open_terminal("admin").await;
    assert_eq!(setup.send("admin", "POST", "/v1/auth/logout", None).await.0, 204);
    assert_eq!(setup.records_of("admin"), ["terminal-opened", "terminal-closed"]);

    setup.open_terminal("owner").await;
    let (_, sessions) = setup.send("owner", "GET", "/v1/team/sessions", None).await;
    let sessions: Value = serde_json::from_str(&sessions).unwrap();
    let of_owner = |session: &&Value| session["memberId"] == setup.ids["owner"].as_str();
    for session in sessions.as_array().unwrap().iter().filter(of_owner) {
        setup.send("owner", "DELETE", &format!("/v1/team/sessions/{}", session["id"].as_str().unwrap()), None).await;
    }
    assert_eq!(setup.records_of("owner"), ["terminal-opened", "terminal-closed"]);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_person_who_is_removed_while_a_dev_server_starts_leaves_none() {
    let setup = setup().await;
    setup.let_admins_use_the_tools();
    let (store, admin) = (setup.api.store(), setup.ids["admin"].clone());
    *setup.dev_servers.before_the_answer.lock().unwrap() = Some(Box::new(move || {
        store.lock().remove_member(&admin).expect("removed");
    }));
    let start = json!({ "cwd": "/w", "command": "bun run dev" });
    assert_eq!(setup.send("admin", "POST", "/v1/dev-servers/start", Some(start)).await.0, 403);
    assert_eq!(setup.dev_servers.stopped.lock().unwrap().as_slice(), [setup.ids["admin"].clone()]);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_folder_that_does_not_exist_opens_no_terminal() {
    let setup = setup().await;
    let input = json!({ "key": "k", "cwd": "/no/such/folder", "cols": 80, "rows": 24 });
    let (status, answer) = setup.send("owner", "POST", "/v1/terminals/open", Some(input)).await;
    assert_eq!(status, 400);
    assert_eq!(serde_json::from_str::<Value>(&answer).unwrap()["error"], codebot_host::texts::text("error.team.terminalNoFolder"));
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_on_a_host_with_its_own_people_closes_the_connection_of_the_person() {
    for remove in [false, true] {
        let setup = setup().await;
        setup.let_admins_use_the_tools();
        let store = setup.api.store();
        let link = Arc::new(Link::default());
        let service = setup.own_people(link.clone());
        let connected = store
            .lock()
            .open_remote_session(RemoteSessionInput {
                session_id: "session-remote".into(),
                membership_id: setup.ids["admin"].clone(),
                user_id: "user-admin".into(),
                role: TeamRole::Admin,
                expires_at: None,
            })
            .expect("a session");
        let input = codebot_host::remote_tools::OpenTerminal { key: "k".into(), cwd: None, cols: 80, rows: 24 };
        setup.tools.open(&connected.member, "session-remote", &input).expect("a terminal");
        if remove {
            service.remove_member(&setup.ids["admin"], None).await.expect("removed");
        } else {
            service.update_member(&setup.ids["admin"], Some(TeamRole::Member), None, None).await.expect("changed");
        }
        assert_eq!(link.0.lock().unwrap().as_slice(), ["session-remote"]);
        assert!(store.lock().authenticate(&connected.session_token).is_none());
        assert!(setup.tools.open(&connected.member, "session-remote", &input).is_err());
        assert_eq!(setup.records_of("admin"), ["terminal-opened", "terminal-closed"]);
    }
}

#[derive(Default)]
struct OwnVoiceServer(Mutex<Vec<String>>);

impl TeamVoiceServer for OwnVoiceServer {
    fn status(&self) -> Value {
        json!({ "dictation": true, "speech": true, "transcriptionModel": "whisper", "speechModel": "kokoro", "voice": "af" })
    }
    fn transcribe(&self, wav: Vec<u8>, language: String) -> BoxFuture<'_, Result<Value, ServiceFailure>> {
        self.0.lock().unwrap().push(format!("transcribe {} {language}", wav.len()));
        Box::pin(async { Ok(json!({ "text": "Hello" })) })
    }
    fn speak(&self, text: String) -> BoxFuture<'_, Result<Vec<u8>, ServiceFailure>> {
        self.0.lock().unwrap().push(format!("speak {text}"));
        Box::pin(async { Ok(b"RIFF".to_vec()) })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_an_owner_or_an_admin_uses_the_voice_server_of_this_computer() {
    let setup = setup().await;
    let status = "/v1/voice-server/status";
    assert_eq!(setup.send("owner", "POST", status, Some(json!({}))).await.0, 400, "no voice server is served");
    let voice = Arc::new(OwnVoiceServer::default());
    setup.api.routes().set_voice_server(voice.clone());
    let speak = json!({ "text": "Good morning", "address": "http://192.168.1.1/" });
    for who in ["chatter", "viewer", "outsider"] {
        assert_eq!(setup.send(who, "POST", status, Some(json!({}))).await.0, 403, "{who}");
        assert_eq!(setup.send(who, "POST", "/v1/voice-server/speak", Some(speak.clone())).await.0, 403, "{who}");
        assert_eq!(setup.send(who, "POST", "/v1/voice-server/transcribe?language=tr", Some(json!({}))).await.0, 403, "{who}");
    }
    assert!(voice.0.lock().unwrap().is_empty(), "a refused request reaches no voice server");
    let (code, body) = setup.send("owner", "POST", status, Some(json!({}))).await;
    assert_eq!((code, serde_json::from_str::<Value>(&body).unwrap()), (200, voice.status()));
    let (code, body) = setup.send("owner", "POST", "/v1/voice-server/transcribe?language=tr", Some(json!({}))).await;
    assert_eq!((code, serde_json::from_str::<Value>(&body).unwrap()), (200, json!({ "text": "Hello" })));
    assert_eq!(setup.send("owner", "POST", "/v1/voice-server/speak", Some(speak)).await, (200, "RIFF".to_string()));
    assert_eq!(setup.send("owner", "POST", "/v1/voice-server/speak", Some(json!({ "text": " " }))).await.0, 400);
    assert_eq!(*voice.0.lock().unwrap(), ["transcribe 2 tr", "speak Good morning"]);
}

struct OldRuns;

impl OldRuns {
    fn step(id: &str, run: Option<&str>, agent: Option<&str>) -> Value {
        json!({ "id": id, "workflowId": "flow", "runId": run, "nodeId": "node", "attempt": 1, "agentId": agent, "status": "done",
            "output": format!("answer of {}", run.unwrap_or(id)), "branch": null, "error": null,
            "startedAt": "2026-11-01T10:00:00.000Z", "endedAt": "2026-11-01T10:00:00.000Z" })
    }

    fn run(id: &str, step_agent: Option<&str>) -> Value {
        json!({ "run": { "id": id, "workflowId": "flow", "number": 1, "triggerNodeId": null, "source": "manual", "status": "done",
                "error": null, "startedAt": "2026-11-01T10:00:00.000Z", "endedAt": "2026-11-01T10:00:00.000Z" },
            "steps": [Self::step(&format!("step-{id}"), Some(id), step_agent)] })
    }
}

#[async_trait]
impl TeamWorkflows for OldRuns {
    fn parse(&self, _: &str, payload: &Value) -> Result<Value, WorkflowFailure> {
        Ok(payload.clone())
    }
    async fn call(&self, channel: &str, payload: Value) -> Result<Value, WorkflowFailure> {
        Ok(match channel {
            "workflows:get" => json!({ "graph": { "nodes": [], "edges": [], "strokes": [] } }),
            "workflows:runs" => json!({
                "runs": [Self::run("now", None), Self::run("graph", None), Self::run("step", Some(CLOSED))],
                "soloSteps": [Self::step("solo-open", None, Some(OPEN)), Self::step("solo-closed", None, Some(CLOSED))],
                "nextBefore": "older",
            }),
            "workflows:run" => {
                let id = payload.as_str().unwrap_or_default();
                Self::run(id, (id == "step").then_some(CLOSED))
            }
            _ => Value::Null,
        })
    }
    async fn list_with_graphs(&self) -> Result<Vec<Value>, WorkflowFailure> {
        Ok(Vec::new())
    }
    async fn workflow_of(&self, run_id: Option<&str>, _: Option<&str>) -> Result<Option<Value>, WorkflowFailure> {
        let agents = if run_id == Some("graph") { json!([CLOSED]) } else { json!([]) };
        Ok(run_id.map(|_| json!({ "workflowId": "flow", "agentIds": agents })))
    }
    fn has_github(&self) -> bool {
        false
    }
    async fn export_source(&self, _: &Value) -> Option<Result<Value, WorkflowFailure>> {
        None
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_earlier_runs_of_a_workflow_follow_the_agents_that_the_person_sees() {
    let setup = setup().await;
    setup.api.install_routes(|routes| routes.set_workflows(Arc::new(OldRuns)));
    for who in PEOPLE {
        let sees_all = who != "outsider";
        let (status, answer) = setup.send(who, "POST", "/v1/workflows/runs", Some(json!({ "workflowId": "flow", "limit": 10 }))).await;
        assert_eq!(status, 200, "{who}: {answer}");
        let page: Value = serde_json::from_str(&answer).expect("a page");
        let runs: Vec<&str> = page["runs"].as_array().unwrap().iter().filter_map(|run| run["run"]["id"].as_str()).collect();
        assert_eq!(runs, if sees_all { vec!["now", "graph", "step"] } else { vec!["now"] }, "{who}");
        assert_eq!(page["soloSteps"].as_array().unwrap().len(), if sees_all { 2 } else { 1 }, "{who}");
        assert_eq!(page["nextBefore"], "older");
        for (id, open) in [("now", true), ("graph", sees_all), ("step", sees_all)] {
            let (status, answer) = setup.send(who, "POST", "/v1/workflows/run", Some(json!({ "runId": id }))).await;
            assert_eq!(status, if open { 200 } else { 404 }, "{who} {id}: {answer}");
            assert_eq!(answer.contains("answer of"), open, "{who} {id}");
        }
    }
}

struct OwnMachineUsage;

impl TeamMachineUsage for OwnMachineUsage {
    fn usage(&self) -> BoxFuture<'_, Option<Arc<ComputerUse>>> {
        let parts = [
            (UsedBy::Agent(OPEN.into()), 0.2),
            (UsedBy::Agent(CLOSED.into()), 0.3),
            (UsedBy::Shared([OPEN.to_string(), CLOSED.to_string()].into()), 0.1),
            (UsedBy::App, 0.05),
            (UsedBy::Rest, 0.15),
            (UsedBy::Free, 0.2),
        ];
        let programs = [("Xcode".to_string(), 0.1)].into();
        let cpu = Some(Division { parts: parts.into(), programs });
        Box::pin(async { Some(Arc::new(ComputerUse { cpu, memory: None, memory_total_bytes: Some(16) })) })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_member_reads_the_use_of_the_computer_without_closed_agents_and_programs() {
    let setup = setup().await;
    let route = "/v1/host/machine/usage";
    assert_eq!(setup.send("owner", "POST", route, Some(json!({}))).await.0, 400, "the use is not served");
    setup.api.routes().set_machine_usage(Arc::new(OwnMachineUsage));
    for who in ["owner", "chatter", "viewer", "outsider"] {
        let (code, body) = setup.send(who, "POST", route, Some(json!({}))).await;
        assert_eq!(code, 200, "{who}: {body}");
        let answer: Value = serde_json::from_str(&body).unwrap();
        let parts = answer["cpu"]["parts"].as_array().unwrap();
        assert_eq!(parts.iter().filter_map(|part| part["share"].as_u64()).sum::<u64>(), 10_000, "{who}");
        let share = |kind: &str| parts.iter().find(|part| part["kind"] == kind).and_then(|part| part["share"].as_u64());
        assert_eq!(body.contains(CLOSED), who != "outsider", "{who}: {body}");
        assert_eq!(body.contains("Xcode"), who == "owner", "{who}: {body}");
        let (shared, others) = if who == "outsider" { (None, Some(4_000)) } else { (Some(1_000), None) };
        assert_eq!((share("shared"), share("other-agents")), (shared, others), "{who}");
    }
}
