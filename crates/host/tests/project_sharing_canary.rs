//! The canary of project sharing (`06-bug-list.md` §4): a member who got only some chats of an agent calls the routes of
//! the scope rules and listens to the events, while a secret word sits in a chat that is not picked. The word must not
//! reach the member on any route, event or push; the word of a picked chat must reach the member where the owner gets it.
//! The same checks run with a client that cannot handle a closed chat, and for a member who has no share.
#![allow(clippy::result_large_err)]
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use codebot_host::api_routes::ServiceFailure;
use codebot_host::api_routes::agent_view::TeamAgents;
use codebot_host::api_routes::agents::{AttachmentOwners, Caller, TeamAgentApi};
use codebot_host::api_routes::app_calls::TeamAppCalls;
use codebot_host::api_routes::project_sharing::{Actor, ChatRef, ProjectSharing, ProjectSharingBackend, Readable};
use codebot_host::api_server::LoopbackTeamApi;
use codebot_host::ports::{BoxFuture, IdleRemoteScreen, NoBrowser, TeamApi};
use codebot_host_admin::access::{AgentAccessStore, ServerAuditStore};
use codebot_host_admin::project_shares::{ProjectShareStore, Scope};
use codebot_team::auth::TeamRole;
use codebot_team::store::{SharedTeamStore, TeamStore};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

const PASSWORD: &str = "correct horse battery";
const AGENT: &str = "g1";
const OTHER_AGENT: &str = "g2";
const MAIN_THREAD: &str = "thread-g1";
/// The word of a chat that is not picked. It is made at run time, so no fixed string in the code can pass for it.
fn canary() -> &'static str {
    static WORD: OnceLock<String> = OnceLock::new();
    WORD.get_or_init(|| format!("CANARY-{:x}", std::process::id() as u64 * 2_654_435_761))
}
fn open_word() -> &'static str {
    static WORD: OnceLock<String> = OnceLock::new();
    WORD.get_or_init(|| format!("OPEN-{:x}", std::process::id() as u64 * 40_503))
}

type Answer<'a, T> = BoxFuture<'a, Result<T, ServiceFailure>>;
const AT: &str = "2026-12-01T10:00:00.000Z";

/// The chats of the agent: a picked one, a secret one, and the main chat (not picked).
const OPEN_TASK: &str = "t-open";
const SECRET_TASK: &str = "t-secret";
const OPEN_THREAD: &str = "thr-open";
const SECRET_THREAD: &str = "thr-secret";

fn agent() -> Value {
    agent_in(false)
}

/// The agent in the state A (`false`) or B (`true`) of the T-DIFF test: the state B has another preview.
fn agent_in(b: bool) -> Value {
    let preview = if b { format!("{} other preview of the state B", canary()) } else { format!("{} preview", canary()) };
    json!({
        "id": AGENT, "provider": "codex", "name": AGENT, "title": "", "description": "", "notifications": true,
        "model": "gpt-5.1", "reasoningEffort": "high", "threadId": MAIN_THREAD, "workspacePath": "/w",
        "preview": preview, "updatedAt": AT, "avatarSeed": "seed:1", "avatarHue": 30, "avatarUrl": null
    })
}

fn task(id: &str, thread: &str, title: &str) -> Value {
    json!({
        "id": id, "agentId": AGENT, "threadId": thread, "origin": "user", "title": title, "state": "idle",
        "outcome": null, "hold": null, "activeTurnId": null, "progress": null, "error": null, "queuedMessages": [],
        "queue": [], "awaitedReplies": [], "createdAt": AT, "updatedAt": AT, "closedAt": null, "branch": null, "routineId": null
    })
}

fn branched(mut task: Value) -> Value {
    task["branch"] = json!({ "sourceTaskId": SECRET_TASK, "sourceTitle": format!("{} source title", canary()), "sourceMessageId": "m-source", "throughMessageId": "m-through" });
    task
}

fn closed(mut task: Value) -> Value {
    task["state"] = json!("closed");
    task["outcome"] = json!("completed");
    task["closedAt"] = json!(AT);
    task
}

fn message(id: &str, text: &str) -> Value {
    json!({ "id": id, "turnId": "u1", "author": "user", "text": text, "createdAt": AT, "status": "completed", "itemType": "message", "source": "user" })
}

fn thread_snapshot(task_id: &str, thread: &str, text: &str) -> Value {
    json!({ "agentId": AGENT, "threadId": thread, "activeTurnId": null, "revision": 1, "messages": [message(&format!("m-{task_id}"), text)], "taskId": task_id })
}

/// The world of one test: the calls that reached the agent service, and the snapshot that the service gives.
#[derive(Default)]
struct Chat {
    calls: Mutex<Vec<(String, Value)>>,
    unknown_channels: Mutex<HashSet<String>>,
    b: std::sync::atomic::AtomicBool,
}

impl Chat {
    fn data(&self, channel: &str, payload: &Value) -> Value {
        self.calls.lock().unwrap().push((channel.to_string(), payload.clone()));
        let task_id = payload["taskId"].as_str().unwrap_or_default();
        let b = self.b.load(std::sync::atomic::Ordering::SeqCst);
        let secret = |text: &str| if b { format!("{} B {text} and fifty more messages of the state B", canary()) } else { format!("{} {text}", canary()) };
        let extra_tasks = |count: usize| -> Vec<Value> {
            (0..if b { count } else { 0 }).map(|n| task(&format!("t-extra{n}"), &format!("thr-extra{n}"), &secret("extra title"))).collect()
        };
        match channel {
            "agent:list" => json!([agent_in(b)]),
            "agent:read-conversation" => json!({
                "agentId": AGENT, "threadId": MAIN_THREAD, "activeTurnId": null, "revision": 1,
                "messages": [message("m-main", &secret("main message"))], "readState": { "throughMessageId": null, "firstUnreadMessageId": null, "unreadCount": 0 }
            }),
            "agent:read-conversation-page" => json!({ "snapshot": { "agentId": AGENT, "threadId": MAIN_THREAD, "messages": [message("m-main", &secret("page"))] }, "hasOlder": false }),
            "agent:tasks:list" => {
                let listed = [vec![branched(task(OPEN_TASK, OPEN_THREAD, "Open chat")), task(SECRET_TASK, SECRET_THREAD, &secret("secret title"))], extra_tasks(3)].concat();
                json!({
                "agentId": AGENT, "limit": 4,
                "tasks": listed
            })
            }
            "agent:tasks:read" => match task_id {
                OPEN_TASK => thread_snapshot(OPEN_TASK, OPEN_THREAD, &format!("{} said", open_word())),
                _ => thread_snapshot(SECRET_TASK, SECRET_THREAD, &secret("secret thread message")),
            },
            "agent:tasks:reads" => json!([
                { "taskId": OPEN_TASK, "firstUnreadMessageId": null, "throughMessageId": null, "unreadCount": 1 },
                { "taskId": SECRET_TASK, "firstUnreadMessageId": null, "throughMessageId": null, "unreadCount": if b { 70 } else { 7 } }
            ]),
            "agent:tasks:start" => task("t-new", "thr-new", "New"),
            "agent:send-message" => json!({ "messageId": "m-new", "deliveries": [{ "id": "d-new", "recipientAgentId": AGENT, "status": "queued", "position": 1 }] }),
            "agent:list-queue" => json!({
                "agentId": AGENT, "revision": 1,
                "deliveries": [{ "id": "d-main", "messageId": "m-q", "recipientAgentId": AGENT, "sender": { "kind": "user" }, "text": secret("queued"), "attachments": [], "replyToMessageId": null, "status": "queued", "position": 1, "turnId": null, "error": null, "createdAt": AT }, { "id": "d-main2", "messageId": "m-q2", "recipientAgentId": AGENT, "sender": { "kind": "user" }, "text": secret("queued more"), "attachments": [], "replyToMessageId": null, "status": "queued", "position": 2, "turnId": null, "error": null, "createdAt": AT }]
            }),
            "agent:get-runtime-snapshot" => runtime_in(b),
            "agent:list-pending-prompts" => json!([
                { "requestId": "r-open", "agentId": AGENT, "threadId": OPEN_THREAD, "turnId": "turn-open", "questions": [] },
                { "requestId": "r-secret", "agentId": AGENT, "threadId": SECRET_THREAD, "turnId": "turn-secret", "questions": [{ "question": secret("prompt") }] },
                { "requestId": "r-main", "agentId": AGENT, "threadId": MAIN_THREAD, "turnId": "turn-main", "questions": [{ "question": secret("main prompt") }] }
            ]),
            "agent:list-conversation-reads" => json!({ AGENT: { "throughMessageId": null, "firstUnreadMessageId": null, "unreadCount": if b { 9 } else { 3 } } }),
            "agent:list-pinned-messages" => json!({
                "agentId": AGENT,
                "pins": [
                    { "messageId": "m-pin-open", "taskId": OPEN_TASK, "threadTitle": "Open chat", "pinnedAt": AT, "pinnedBy": { "kind": "agent", "agentId": AGENT }, "author": "user", "sender": null, "senderAgentId": null, "createdAt": AT, "text": format!("{} pinned", open_word()) },
                    { "messageId": "m-pin-secret", "taskId": SECRET_TASK, "threadTitle": secret("title"), "pinnedAt": AT, "pinnedBy": { "kind": "agent", "agentId": AGENT }, "author": "user", "sender": null, "senderAgentId": null, "createdAt": AT, "text": secret("pinned") },
                    { "messageId": "m-pin-extra", "taskId": "t-extra0", "threadTitle": secret("extra pin title"), "pinnedAt": AT, "pinnedBy": { "kind": "agent", "agentId": AGENT }, "author": "user", "sender": null, "senderAgentId": null, "createdAt": AT, "text": secret("extra pin") },
                    { "messageId": "m-pin-main", "taskId": Value::Null, "threadTitle": Value::Null, "pinnedAt": AT, "pinnedBy": { "kind": "agent", "agentId": AGENT }, "author": "user", "sender": null, "senderAgentId": null, "createdAt": AT, "text": secret("main pin") }
                ]
            }),
            "agent:tasks:list-archived" if payload["before"].is_object() => json!({ "tasks": [], "hasMore": false }),
            "agent:tasks:list-archived" => {
                let rows = [vec![closed(task(SECRET_TASK, SECRET_THREAD, &secret("archived title"))), closed(branched(task(OPEN_TASK, OPEN_THREAD, "Archived open")))], extra_tasks(2).into_iter().map(closed).collect::<Vec<_>>()].concat();
                json!({
                "tasks": rows,
                "hasMore": true
            })
            }
            "agent:search-conversation-messages" if payload["cursor"].is_string() => json!({ "results": [], "total": 12, "nextCursor": null }),
            "agent:search-conversation-messages" => json!({
                "results": [
                    { "agentId": AGENT, "message": message("m-s1", &format!("{} hit", open_word())), "taskId": OPEN_TASK },
                    { "agentId": AGENT, "message": message("m-s2", &secret("hit")), "taskId": SECRET_TASK },
                    { "agentId": AGENT, "message": message("m-s3", &secret("main hit")) }
                ],
                "total": if b { 40 } else { 12 }, "nextCursor": "next"
            }),
            _ => {
                self.unknown_channels.lock().unwrap().insert(channel.to_string());
                json!({ "agentId": AGENT, "id": AGENT, "text": secret("unknown channel") })
            }
        }
    }

    fn reached(&self, channel: &str) -> usize {
        self.calls.lock().unwrap().iter().filter(|(name, _)| name == channel).count()
    }
}

fn runtime() -> Value {
    runtime_in(false)
}

fn runtime_in(b: bool) -> Value {
    let turn = |thread: &str, turn: &str| json!({ "agentId": AGENT, "threadId": thread, "turnId": turn });
    let mut turns = vec![turn(OPEN_THREAD, "turn-open"), turn(SECRET_THREAD, "turn-secret"), turn(MAIN_THREAD, "turn-main")];
    if b {
        turns.push(turn("thr-extra0", "turn-extra0"));
    }
    json!({
        "agents": [agent_in(b)],
        "activeTurns": turns,
        "work": [{ "id": "w1", "agentId": AGENT, "turnId": "turn-secret", "status": "running", "text": format!("{} work{}", canary(), if b { " of the state B" } else { "" }), "error": null }],
        "latestMessages": [{ "agentId": AGENT, "id": "m-last", "text": format!("{} latest{}", canary(), if b { " other" } else { "" }), "createdAt": AT }],
        "attentionComplete": true,
        "pendingPrompts": [
            { "requestId": "r-open", "agentId": AGENT, "threadId": OPEN_THREAD, "turnId": "turn-open", "questions": [] },
            { "requestId": "r-secret", "agentId": AGENT, "threadId": SECRET_THREAD, "turnId": "turn-secret", "questions": [] }
        ],
        "pendingApprovals": [], "pendingBrowserTakeovers": [], "failedTurns": [{ "agentId": AGENT, "turnId": "turn-secret" }]
    })
}

impl TeamAgentApi for Chat {
    fn call<'a>(&'a self, channel: &'a str, payload: Value) -> Answer<'a, Value> {
        let answer = self.data(channel, &payload);
        Box::pin(async move { Ok(answer) })
    }
    fn call_as<'a>(&'a self, channel: &'a str, payload: Value, _: &'a Caller) -> Answer<'a, Value> {
        let answer = self.data(channel, &payload);
        Box::pin(async move { Ok(answer) })
    }
    fn channels<'a>(&'a self, _: &'a str, _: Value, _: &'a Caller) -> Answer<'a, Value> {
        Box::pin(async { Ok(Value::Null) })
    }
    fn agent_for_request(&self, request_id: Value) -> BoxFuture<'_, Option<String>> {
        let known = matches!(request_id.as_str(), Some("r-open" | "r-secret" | "r-main"));
        Box::pin(async move { known.then(|| AGENT.to_string()) })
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
        let found = id.starts_with("file-").then(|| json!({ "path": concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"), "mimeType": "text/plain", "name": "note.txt" }));
        Box::pin(async move { Ok(found) })
    }
    fn attachment_owners(&self, id: String) -> Answer<'_, AttachmentOwners> {
        let agents = if id.starts_with("file-") { vec![AGENT.to_string()] } else { Vec::new() };
        let chats = match id.as_str() {
            "file-open" => vec![(AGENT.to_string(), Some(OPEN_TASK.to_string()))],
            "file-secret" => vec![(AGENT.to_string(), Some(SECRET_TASK.to_string()))],
            "file-main" => vec![(AGENT.to_string(), None)],
            "file-unnamed" => Vec::new(),
            _ => Vec::new(),
        };
        Box::pin(async move { Ok(AttachmentOwners { agents, channels: Vec::new(), chats }) })
    }
    fn accept_with_phone(&self, _: Value, _: bool, _: Value) -> Answer<'_, ()> {
        Box::pin(async { Ok(()) })
    }
}

/// The agent port of the app: levels and scopes from the real rule over the real share store.
struct World {
    sharing: Mutex<Option<Arc<ProjectSharing>>>,
    store: SharedTeamStore,
}

#[async_trait]
impl TeamAgents for World {
    async fn list_agents(&self) -> Vec<Value> {
        let mut other = agent();
        other["id"] = json!(OTHER_AGENT);
        other["name"] = json!(OTHER_AGENT);
        vec![agent(), other]
    }
    fn has_access(&self) -> bool {
        drop(self.store.lock());
        true
    }
    fn level(&self, member_id: &str, role: &str, agent_id: &str) -> String {
        let sharing = self.sharing.lock().unwrap().clone().expect("the sharing");
        sharing.effective(&Actor::plain(member_id, role == "owner" || role == "admin"), agent_id, true).level.to_string()
    }
    fn scope(&self, member_id: &str, role: &str, agent_id: &str) -> Scope {
        let sharing = self.sharing.lock().unwrap().clone().expect("the sharing");
        sharing.effective(&Actor::plain(member_id, role == "owner" || role == "admin"), agent_id, true).scope
    }
    fn task_of_thread(&self, agent_id: &str, thread_id: &str) -> Option<String> {
        if agent_id != AGENT {
            return None;
        }
        match thread_id {
            OPEN_THREAD => Some(OPEN_TASK.into()),
            SECRET_THREAD => Some(SECRET_TASK.into()),
            "thr-new" => Some("t-new".into()),
            _ => None,
        }
    }
    fn limited(&self, member_id: &str, role: &str) -> bool {
        let sharing = self.sharing.lock().unwrap().clone().expect("the sharing");
        let _ = role;
        sharing.state().is_none_or(|state| {
            state.projects.iter().any(|(_, record)| {
                codebot_host_admin::project_shares::deciding_entry(Some(record), member_id).is_some_and(|entry| !entry.chats.all)
            })
        })
    }
}

#[derive(Default)]
struct App {
    owner_id: String,
    log_inputs: Arc<Mutex<Vec<Value>>>,
}

impl TeamAppCalls for App {
    fn call<'a>(&'a self, channel: &'a str, payload: Value) -> Answer<'a, Value> {
        if channel == "explorer:git-log" {
            self.log_inputs.lock().unwrap().push(payload);
        }
        let answer = match channel {
            "projects:list" => json!([
                { "id": "p1", "name": "Shared", "ownerId": null, "agentIds": [AGENT], "archivedAt": null, "folders": [] },
                { "id": "p2", "name": "Other", "ownerId": null, "agentIds": [OTHER_AGENT], "archivedAt": null, "folders": [] }
            ]),
            "projects:get" => json!({ "project": { "id": "p1", "name": "Shared" } }),
            _ => json!({}),
        };
        let _ = &self.owner_id;
        Box::pin(async move { Ok(answer) })
    }
    fn has(&self, _: &str) -> bool {
        true
    }
    fn member_projects_root(&self) -> BoxFuture<'_, Option<std::path::PathBuf>> {
        Box::pin(async { None })
    }
    fn project_call<'a>(&'a self, _: &'a str, _: Value, _: Option<String>, _: Option<Value>) -> Answer<'a, Value> {
        Box::pin(async { Ok(json!({})) })
    }
}

struct Backend(Vec<&'static str>);

impl ProjectSharingBackend for Backend {
    fn chat_refs<'a>(&'a self, _: &'a str) -> Answer<'a, Vec<ChatRef>> {
        let row = |task: &str| ChatRef {
            agent_id: AGENT.into(),
            task_id: task.into(),
            title: task.into(),
            updated_at: AT.into(),
            archived: false,
            origin: "user".into(),
        };
        let rows: Vec<ChatRef> = self.0.iter().map(|task| row(task)).collect();
        Box::pin(async move { Ok(rows) })
    }
    fn read_chats<'a>(&'a self, _: &'a str, _: Value, _: Readable) -> Answer<'a, Value> {
        Box::pin(async { Ok(json!({ "chats": [], "nextCursor": null })) })
    }
    fn lock_enforced(&self, _: &str, _: &Value) -> bool {
        false
    }
    fn auto_approves(&self, _: &str) -> bool {
        false
    }
    fn remote_screen_all_members(&self) -> bool {
        false
    }
}

/// Olga owns the host. Ben has a pick (the `chat` level, one thread). Cy has no share. Dee is an admin.
const PEOPLE: [&str; 4] = ["olga", "dana", "ben", "cyrus"];

fn team() -> &'static (String, HashMap<&'static str, String>, HashMap<&'static str, String>) {
    static TEAM: OnceLock<(String, HashMap<&'static str, String>, HashMap<&'static str, String>)> = OnceLock::new();
    TEAM.get_or_init(|| {
        let folder = tempfile::tempdir().expect("a folder");
        let team_file = folder.path().join("codebot-team-server-v2.json");
        let mut store = TeamStore::open(&team_file);
        store.initialize().expect("initialize");
        store.configure("Test Server", "olga", PASSWORD).expect("configure");
        for name in &PEOPLE[1..] {
            let role = if *name == "dana" { TeamRole::Admin } else { TeamRole::Member };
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
        (std::fs::read_to_string(&team_file).expect("the team file"), tokens, ids)
    })
}

struct Setup {
    api: LoopbackTeamApi,
    port: u16,
    tokens: HashMap<&'static str, String>,
    ids: HashMap<&'static str, String>,
    chat: Arc<Chat>,
    log_inputs: Arc<Mutex<Vec<Value>>>,
    sharing: Arc<ProjectSharing>,
    access: Arc<AgentAccessStore>,
    _folder: tempfile::TempDir,
}

/// `tasks`: the threads of the project. `file`: `ok`, `damaged` (the share file does not decode) or `noindex` (the host
/// has not read the project list). `ownerIndex`: the project index is made by the test.
async fn setup_with(tasks: Vec<&'static str>, file: &str) -> Setup {
    let folder = tempfile::tempdir().expect("a folder");
    if file == "damaged" {
        std::fs::write(folder.path().join(codebot_host_admin::project_shares::PROJECT_SHARES_FILE), "{ this is not a share file").expect("write");
    }
    let (text, tokens, ids) = tokio::task::spawn_blocking(team).await.expect("the team").clone();
    let team_file = folder.path().join("codebot-team-server-v2.json");
    std::fs::write(&team_file, text).expect("write the team file");
    let mut store = TeamStore::open(&team_file);
    store.initialize().expect("initialize");
    let store = SharedTeamStore::new(store);
    let api = LoopbackTeamApi::new(
        store.clone(),
        Arc::new(IdleRemoteScreen::new("darwin", false, false, None)),
        Arc::new(NoBrowser),
        None,
        None,
    );
    let chat = Arc::new(Chat::default());
    let log_inputs: Arc<Mutex<Vec<Value>>> = Arc::default();
    let set_log = Arc::clone(&log_inputs);
    let world = Arc::new(World { sharing: Mutex::new(None), store: store.clone() });
    let installed: Arc<Mutex<Option<Arc<ProjectSharing>>>> = Arc::default();
    let access = Arc::new(AgentAccessStore::new(folder.path()));
    let (set_chat, set_world, data, slot, set_access) = (Arc::clone(&chat), Arc::clone(&world), folder.path().to_path_buf(), Arc::clone(&installed), Arc::clone(&access));
    let with_index = file != "noindex";
    api.install_routes(move |routes| {
        let sharing = ProjectSharing::new(
            Arc::new(ProjectShareStore::new(&data)),
            set_access,
            Arc::new(ServerAuditStore::new(&data)),
            store.clone(),
            Arc::new(Backend(tasks)),
        );
        if with_index {
            sharing.set_projects(&[
                json!({ "id": "p1", "ownerId": null, "agentIds": [AGENT], "archivedAt": null }),
                json!({ "id": "p2", "ownerId": null, "agentIds": [OTHER_AGENT], "archivedAt": null }),
            ]);
        }
        *set_world.sharing.lock().unwrap() = Some(Arc::clone(&sharing));
        *slot.lock().unwrap() = Some(Arc::clone(&sharing));
        sharing.set_index_wait(std::time::Duration::from_millis(20));
        routes.set_project_sharing(sharing);
        routes.set_agents(set_world);
        routes.set_chat_agents(set_chat);
        routes.set_app(Arc::new(App { log_inputs: set_log, ..App::default() }));
    });
    let port = api.start().await.expect("start").expect("a port");
    let sharing = installed.lock().unwrap().clone().expect("the sharing");
    let setup = Setup { api, port, tokens, ids, chat, log_inputs, sharing, access, _folder: folder };
    setup
}

/// The host with the share of Ben: `chat`, only the thread `t-open`.
async fn setup() -> Setup {
    let setup = setup_with(vec![OPEN_TASK, SECRET_TASK], "ok").await;
    setup.share_ben(json!({ "all": false, "main": [], "tasks": [OPEN_TASK] }), "chat").await;
    setup
}

impl Setup {
    async fn raw(&self, who: &str, method: &str, target: &str, body: Option<Value>, capabilities: &str) -> (u16, String) {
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

    fn capabilities(&self) -> String {
        self.api.served_capabilities().into_iter().collect::<Vec<_>>().join(",")
    }

    /// The capabilities of an old client: everything but the project sharing.
    fn old_capabilities(&self) -> String {
        self.api.served_capabilities().into_iter().filter(|name| name != "project-sharing-v1").collect::<Vec<_>>().join(",")
    }

    async fn send(&self, who: &str, method: &str, target: &str, body: Option<Value>) -> (u16, String) {
        self.raw(who, method, target, body, &self.capabilities()).await
    }

    async fn send_old(&self, who: &str, method: &str, target: &str, body: Option<Value>) -> (u16, String) {
        self.raw(who, method, target, body, &self.old_capabilities()).await
    }

    async fn post(&self, who: &str, target: &str, body: Value) -> (u16, String) {
        self.send(who, "POST", target, Some(body)).await
    }

    async fn share_ben(&self, chats: Value, level: &str) {
        let (status, body) = self.raw("dana", "POST", "/v1/projects/sharing/get", Some(json!({ "input": { "projectId": "p1" } })), &self.capabilities()).await;
        assert_eq!(status, 200, "{body}");
        let view: Value = serde_json::from_str(&body).expect("JSON");
        let input = json!({
            "projectId": "p1", "revision": view["revision"].as_u64().unwrap_or(0), "everyone": null, "trustFullAccess": true,
            "members": [{ "memberId": self.ids["ben"], "level": level, "chats": chats }]
        });
        let (status, answer) = self.raw("dana", "POST", "/v1/projects/sharing/set", Some(json!({ "input": input })), &self.capabilities()).await;
        assert_eq!(status, 200, "{answer}");
    }
}

fn list_of(event: &Value) -> &Value {
    if event["agents"].is_array() { &event["agents"] } else { &event["bots"] }
}

fn leaks(body: &str) -> bool {
    body.contains(canary())
}

fn assert_clean(who: &str, what: &str, status: u16, body: &str) {
    assert!(!leaks(body), "{who} {what}: the canary word is in the answer ({status}): {body}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_agent_list_shows_the_agent_without_the_text_of_a_closed_main_chat() {
    let setup = setup().await;
    let (status, body) = setup.send("ben", "GET", "/v1/agents", None).await;
    assert_eq!(status, 200, "{body}");
    assert_clean("ben", "GET /v1/agents", status, &body);
    let list: Value = serde_json::from_str(&body).expect("JSON");
    assert_eq!(list[0]["id"], AGENT);
    assert_eq!(list[0]["preview"], "");
    assert_eq!(list[0]["updatedAt"], Value::Null);
    // The owner reads the preview. A person with no share does not see the agent at all (no level on it).
    let (_, owner) = setup.send("olga", "GET", "/v1/agents", None).await;
    assert!(leaks(&owner), "the positive control: the owner gets the word");
    // An old client does not see the agent.
    let (status, old) = setup.send_old("ben", "GET", "/v1/agents", None).await;
    assert_eq!(status, 200);
    assert_eq!(serde_json::from_str::<Value>(&old).expect("JSON"), json!([]), "{old}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_main_chat_and_its_queue_are_closed_and_the_picked_thread_opens() {
    let setup = setup().await;
    let closed = |status: u16| assert_eq!(status, 404);
    for (method, path) in [
        ("GET", "/v1/agents/g1/conversation"),
        ("GET", "/v1/agents/g1/conversation-page"),
        ("GET", "/v1/agents/g1/queue"),
    ] {
        let (status, body) = setup.send("ben", method, path, None).await;
        closed(status);
        assert_clean("ben", path, status, &body);
    }
    for path in ["/v1/agents/g1/conversation/read", "/v1/agents/g1/conversation/unread", "/v1/agents/g1/queue/cancel", "/v1/agents/g1/queue/edit", "/v1/agents/g1/queue/steer", "/v1/agents/g1/queue/update", "/v1/agents/g1/queue/reorder"] {
        let body = json!({ "throughMessageId": "m-main", "fromMessageId": "m-main", "deliveryId": "d-main", "deliveryIds": ["d-main"], "expectedTurnId": "turn-main", "text": "x" });
        let (status, answer) = setup.post("ben", path, body).await;
        closed(status);
        assert_clean("ben", path, status, &answer);
    }
    let (status, _) = setup.post("ben", "/v1/conversations/unread-from", json!({ "agentId": AGENT, "fromMessageId": "m-main" })).await;
    closed(status);
    // The same calls by the owner do reach the service and find the word.
    let (status, owner) = setup.send("olga", "GET", "/v1/agents/g1/conversation", None).await;
    assert_eq!(status, 200, "{owner}");
    assert!(leaks(&owner));
    // A message to the main chat, with or without `taskId: null`, is closed; to the picked thread it is not.
    let message = |task: Value| json!({ "text": "hello", "taskId": task });
    let sent = setup.chat.reached("agent:send-message");
    for task in [Value::Null, json!(SECRET_TASK)] {
        let (status, _) = setup.post("ben", "/v1/agents/g1/messages", message(task)).await;
        closed(status);
    }
    let (status, _) = setup.post("ben", "/v1/agents/g1/messages", json!({ "text": "hello" })).await;
    closed(status);
    assert_eq!(setup.chat.reached("agent:send-message"), sent, "a closed message reaches no service");
    // The main-chat route has no `taskId` for the handler, so the gate judges it as the main chat, which is closed.
    let (status, _) = setup.post("ben", "/v1/agents/g1/messages", message(json!(OPEN_TASK))).await;
    closed(status);
    let (status, body) = setup.post("ben", "/v1/agent-tasks/send", json!({ "agentId": AGENT, "taskId": OPEN_TASK, "text": "hello" })).await;
    assert_eq!(status, 202, "{body}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_archived_list_and_the_search_do_not_tell_that_hidden_chats_exist() {
    let setup = setup().await;
    let (status, body) = setup.post("ben", "/v1/agent-threads/list-archived", json!({ "agentId": AGENT, "before": null })).await;
    assert_eq!(status, 200, "{body}");
    assert_clean("ben", "list-archived", status, &body);
    let page: Value = serde_json::from_str(&body).expect("JSON");
    let ids: Vec<&str> = page["tasks"].as_array().expect("tasks").iter().filter_map(|task| task["id"].as_str()).collect();
    assert_eq!(ids, [OPEN_TASK], "the readable archived chat shows: {body}");
    assert_eq!(page["hasMore"], false, "the service had more raw rows, but none that Ben can read: {body}");
    let (_, owner) = setup.post("olga", "/v1/agent-threads/list-archived", json!({ "agentId": AGENT, "before": null })).await;
    assert!(leaks(&owner) && owner.contains("\"hasMore\":true"), "the owner's answer is not cut: {owner}");
    // The search: the total and the cursor count only what Ben can read, and a cursor of the service is never passed on.
    let (status, body) = setup.send("ben", "GET", "/v1/messages/search?q=hit&limit=1", None).await;
    assert_eq!(status, 200, "{body}");
    let found: Value = serde_json::from_str(&body).expect("JSON");
    assert_eq!((found["total"].clone(), found["nextCursor"].clone()), (json!(1), Value::Null), "{body}");
    let (status, _) = setup.send("ben", "GET", "/v1/messages/search?q=hit&cursor=next", None).await;
    assert_eq!(status, 400, "a cursor that this host did not make is refused");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_threads_of_the_agent_are_cut_to_the_picked_one() {
    let setup = setup().await;
    let (status, body) = setup.post("ben", "/v1/agent-tasks/list", json!({ "agentId": AGENT })).await;
    assert_eq!(status, 200, "{body}");
    assert_clean("ben", "agent-tasks/list", status, &body);
    let list: Value = serde_json::from_str(&body).expect("JSON");
    let ids: Vec<&str> = list["tasks"].as_array().expect("tasks").iter().filter_map(|task| task["id"].as_str()).collect();
    assert_eq!(ids, [OPEN_TASK]);
    let (_, owner) = setup.post("olga", "/v1/agent-tasks/list", json!({ "agentId": AGENT })).await;
    assert!(leaks(&owner));
    let (status, body) = setup.post("ben", "/v1/agent-threads/branches", json!({ "agentId": AGENT })).await;
    assert_eq!((status, body.as_str()), (200, "{\"branches\":[]}\n"));
    let (_, owner) = setup.post("olga", "/v1/agent-threads/branches", json!({ "agentId": AGENT })).await;
    assert!(owner.contains(SECRET_TASK), "{owner}");
    let (status, body) = setup.post("ben", "/v1/agent-tasks/read", json!({ "agentId": AGENT, "taskId": OPEN_TASK })).await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains(open_word()), "the positive control: the picked thread opens");
    for path in ["/v1/agent-tasks/read", "/v1/agent-tasks/send", "/v1/agent-tasks/stop", "/v1/agent-tasks/close", "/v1/agent-tasks/reopen", "/v1/agent-threads/read", "/v1/agent-threads/read-older", "/v1/agent-threads/rename", "/v1/agent-threads/send-reply", "/v1/agent-threads/send-with-files", "/v1/message-pins/read-thread"] {
        let body = json!({ "agentId": AGENT, "taskId": SECRET_TASK, "text": "x", "title": "x", "throughMessageId": "m", "beforeMessageId": "m", "messageId": "m", "replyToMessageId": "m", "attachmentDraftIds": [] });
        let (status, answer) = setup.post("ben", path, body).await;
        assert_eq!(status, 404, "{path}: {answer}");
        assert_clean("ben", path, status, &answer);
    }
    assert_eq!(setup.chat.reached("agent:tasks:stop"), 0);
    for path in ["/v1/channels/routines/create", "/v1/channels/routines/update", "/v1/channels/routines/delete", "/v1/channels/routines/test", "/v1/routines-once/create", "/v1/routines-once/update"] {
        let body = json!({ "channelId": "c1", "routineId": "r1", "name": "x", "instructions": "x", "schedule": { "kind": "daily", "time": "09:00" } });
        let (status, answer) = setup.post("ben", path, body.clone()).await;
        assert!(status == 404 && answer.contains("This chat is not shared"), "{path}: {status} {answer}");
        let (_, owner) = setup.post("olga", path, body).await;
        assert!(!owner.contains("This chat is not shared"), "{path}: {owner}");
    }
    // A missing task id is not a way past the check.
    let (status, _) = setup.post("ben", "/v1/agent-tasks/read", json!({ "agentId": AGENT })).await;
    assert_eq!(status, 404);
    for (path, key) in [("/v1/agent-threads/reads", "reads"), ("/v1/agent-threads/list-archived", "tasks"), ("/v1/agent-thread-queue/list", "threads"), ("/v1/agent-thread-requests/list", "threads")] {
        let input = if path.ends_with("list-archived") { json!({ "agentId": AGENT, "before": null }) } else { json!({ "agentId": AGENT }) };
        let (status, body) = setup.post("ben", path, input).await;
        assert_eq!(status, 200, "{path}: {body}");
        assert_clean("ben", path, status, &body);
        let answer: Value = serde_json::from_str(&body).expect("JSON");
        assert!(answer[key].as_array().is_some_and(|list| list.iter().all(|row| row["taskId"] != SECRET_TASK && row["id"] != SECRET_TASK)), "{path}: {body}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_thread_of_the_sharee_is_theirs_and_nobody_elses() {
    let setup = setup().await;
    let (status, body) = setup.post("ben", "/v1/agent-tasks/start", json!({ "agentId": AGENT, "text": "hello" })).await;
    assert_eq!(status, 200, "{body}");
    // The new thread is in Ben's started record; the entry did not change.
    let (status, body) = setup.post("ben", "/v1/agent-tasks/list", json!({ "agentId": AGENT })).await;
    assert_eq!(status, 200);
    assert_clean("ben", "list after start", status, &body);
    let (status, _) = setup.post("ben", "/v1/agent-tasks/read", json!({ "agentId": AGENT, "taskId": "t-new" })).await;
    assert_eq!(status, 200);
    // A view level cannot start a chat.
    setup.share_ben(json!({ "all": false, "main": [], "tasks": [OPEN_TASK] }), "view").await;
    let (status, body) = setup.post("ben", "/v1/agent-tasks/start", json!({ "agentId": AGENT, "text": "hello" })).await;
    assert_eq!(status, 403, "{body}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_and_a_request_are_judged_by_their_thread() {
    let setup = setup().await;
    let (status, _) = setup.post("ben", "/v1/agents/g1/interrupt", json!({ "turnId": "turn-secret" })).await;
    assert_eq!(status, 404);
    let (status, _) = setup.post("ben", "/v1/agents/g1/interrupt", json!({ "turnId": "turn-main" })).await;
    assert_eq!(status, 404);
    let (status, _) = setup.post("ben", "/v1/agents/g1/interrupt", json!({ "turnId": "turn-unknown" })).await;
    assert_eq!(status, 404);
    assert_eq!(setup.chat.reached("agent:interrupt"), 0);
    let (status, body) = setup.post("ben", "/v1/agents/g1/interrupt", json!({ "turnId": "turn-open" })).await;
    assert_eq!(status, 204, "{body}");
    for request in ["r-secret", "r-main"] {
        let (status, body) = setup.post("ben", "/v1/prompts/respond", json!({ "requestId": request, "answers": {} })).await;
        assert_eq!(status, 404, "{request}: {body}");
    }
    assert_eq!(setup.chat.reached("agent:respond-to-prompt"), 0);
    let (status, body) = setup.post("ben", "/v1/prompts/respond", json!({ "requestId": "r-open", "answers": {} })).await;
    assert_eq!(status, 204, "{body}");
    for request in ["r-secret", "r-main"] {
        let (status, body) = setup.post("ben", "/v1/approvals/respond", json!({ "requestId": request, "decision": "accept" })).await;
        assert_eq!(status, 404, "{request}: {body}");
        let (status, body) = setup.post("ben", "/v1/browser-takeovers/respond", json!({ "requestId": request, "decision": "cancel" })).await;
        assert_eq!(status, 404, "{request}: {body}");
    }
    let (status, body) = setup.post("ben", "/v1/agent-prompts/list", json!({})).await;
    assert_eq!(status, 200, "{body}");
    assert_clean("ben", "agent-prompts/list", status, &body);
    let prompts: Value = serde_json::from_str(&body).expect("JSON");
    assert_eq!(prompts["prompts"].as_array().map(Vec::len), Some(1), "{body}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pins_search_reads_and_files_show_only_the_picked_chat() {
    let setup = setup().await;
    let (status, body) = setup.post("ben", "/v1/message-pins/list", json!({ "agentId": AGENT })).await;
    assert_eq!(status, 200, "{body}");
    assert_clean("ben", "message-pins/list", status, &body);
    assert!(body.contains(open_word()));
    let (status, body) = setup.send("ben", "GET", "/v1/messages/search?q=hit", None).await;
    assert_eq!(status, 200, "{body}");
    assert_clean("ben", "messages/search", status, &body);
    let found: Value = serde_json::from_str(&body).expect("JSON");
    assert_eq!(found["results"].as_array().map(Vec::len), Some(1));
    assert_eq!(found["total"], 1);
    assert!(found["nextCursor"].is_null(), "the cursor of the service must not tell that hidden chats match: {body}");
    let (status, body) = setup.send("ben", "GET", "/v1/agents/conversation-reads", None).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(serde_json::from_str::<Value>(&body).expect("JSON"), json!({}), "the main chat is closed");
    // A file opens only when it belongs to a chat that the member reads. Every other file looks like a missing file.
    for file in ["file-secret", "file-main", "file-unnamed"] {
        let (status, body) = setup.send("ben", "GET", &format!("/v1/attachments/{file}"), None).await;
        assert_eq!(status, 404, "{file}: {body}");
        assert_eq!((status, body), setup.send("ben", "GET", "/v1/attachments/nothing-here", None).await, "{file} looks like a missing file");
    }
    let (status, body) = setup.send("ben", "GET", "/v1/attachments/file-open", None).await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("codebot-host"), "the picked chat's file is served");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_route_with_no_row_is_closed_for_the_scoped_agent_whatever_the_body_says() {
    let setup = setup().await;
    for (method, path, body) in [
        ("GET", "/v1/agents/g1/memories", json!(null)),
        ("GET", "/v1/agents/g1/usage", json!(null)),
        ("GET", "/v1/agents/g1/skills", json!(null)),
        ("POST", "/v1/agent-context/clear", json!({ "agentId": AGENT })),
        ("POST", "/v1/agent-history/delete", json!({ "agentId": AGENT })),
        ("POST", "/v1/agent-waits/list", json!({ "agentId": AGENT })),
        ("POST", "/v1/agent-tasks/from-queued-message", json!({ "agentId": AGENT, "deliveryId": "d" })),
        ("POST", "/v1/agent-threads/branch", json!({ "agentId": AGENT, "taskId": OPEN_TASK, "messageId": "m", "requestId": "r" })),
        ("POST", "/v1/agent-threads/delete", json!({ "agentId": AGENT, "taskId": OPEN_TASK })),
        ("POST", "/v1/agents/g1/reactions", json!({ "messageId": "m", "emoji": "x" })),
        ("POST", "/v1/some/unknown/route", json!({ "nested": { "list": [AGENT] } })),
        ("POST", "/v1/side-questions/ask", json!({ "agentId": AGENT, "question": "q", "taskId": SECRET_TASK })),
    ] {
        let body = (!body.is_null()).then_some(body);
        let (status, answer) = setup.send("ben", method, path, body).await;
        assert!(status == 404 || status == 400, "{method} {path}: {status} {answer}");
        assert_clean("ben", path, status, &answer);
    }
    assert_eq!(setup.chat.reached("agent:clear-context"), 0);
    assert_eq!(setup.chat.reached("agent:delete-history"), 0);
    assert_eq!(setup.chat.reached("agent:tasks:delete"), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_browser_tabs_the_totals_the_webhooks_and_the_workflows_are_closed_for_the_scoped_agent() {
    let setup = setup().await;
    let routes = [
        ("GET", "/v1/browser/tabs"),
        ("GET", "/v1/browser/tab-profiles"),
        ("GET", "/v1/browser/visible"),
        ("GET", "/v1/browser/page-state"),
        ("GET", "/v1/browser/preview"),
        ("GET", "/v1/browser/view/sessions"),
        ("GET", "/v1/browser/view/sessions/abc/stream"),
        ("POST", "/v1/browser/open"),
        ("POST", "/v1/browser/navigate"),
        ("POST", "/v1/browser/close"),
        ("POST", "/v1/browser/control"),
        ("POST", "/v1/browser/user-control/take"),
        ("POST", "/v1/browser/sign-in/storage"),
        ("POST", "/v1/browser/permissions/answer"),
        ("POST", "/v1/browser/view/sessions"),
        ("POST", "/v1/browser/view/files"),
        ("GET", "/v1/analytics"),
        ("POST", "/v1/analytics"),
        ("POST", "/v1/usage-credits/list"),
        ("GET", "/v1/agents/g1/usage"),
        ("POST", "/v1/webhooks/list"),
        ("POST", "/v1/webhooks/create"),
        ("POST", "/v1/workflows/list"),
        ("POST", "/v1/workflows/get"),
        ("POST", "/v1/workflows/create"),
        ("POST", "/v1/workflows/decide"),
        ("POST", "/v1/workflows/export"),
        ("POST", "/v1/workflows/github/history"),
        ("POST", "/v1/workflows/delete"),
        ("GET", "/v1/workflow-folders"),
        ("POST", "/v1/workflow-folders/actions"),
    ];
    for (method, path) in routes {
        for body in [json!(null), json!({ "agentId": AGENT, "taskId": OPEN_TASK })] {
            let body = (!body.is_null()).then_some(body);
            let (status, answer) = setup.send("ben", method, path, body).await;
            assert_eq!(status, 404, "{method} {path}: {answer}");
            assert_clean("ben", path, status, &answer);
        }
    }
}

/// A member with picks on one agent and the whole of another one: the routes of the browser, the totals and the wallets are
/// judged by the agent that the route names. A route that names none, or the agent with picks, stays closed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_route_that_names_an_agent_with_full_access_is_not_closed_by_the_picks_on_another_agent() {
    let setup = setup().await;
    let server_id = setup.sharing.server_id().expect("the server id");
    let mut everyone = serde_json::Map::new();
    everyone.insert(OTHER_AGENT.to_string(), json!("chat"));
    let change = codebot_host_admin::access::Change { revision: setup.access.get(&server_id).revision, everyone, roles: Vec::new() };
    setup.access.set(&server_id, &change, &[AGENT.to_string(), OTHER_AGENT.to_string()], &[AGENT.to_string(), OTHER_AGENT.to_string()]).expect("the access saves");
    let closed = |status: u16, answer: &str| status == 404 && (answer.contains("not shared") || answer.contains("Agent not found"));
    let (status, answer) = setup.send("ben", "GET", &format!("/v1/analytics?agentId={AGENT}"), None).await;
    assert!(closed(status, &answer), "the agent with picks: {status} {answer}");
    let (status, answer) = setup.send("ben", "GET", "/v1/analytics", None).await;
    assert!(closed(status, &answer), "no agent: {status} {answer}");
    let (status, answer) = setup.send("ben", "GET", &format!("/v1/analytics?agentId={OTHER_AGENT}"), None).await;
    assert!(!closed(status, &answer), "the agent in full: {status} {answer}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_without_the_capability_gets_nothing_of_the_agent_and_a_member_without_a_share_neither() {
    let setup = setup().await;
    for (who, old) in [("ben", true), ("cyrus", false)] {
        for (method, path, body) in [
            ("GET", "/v1/agents/g1/conversation", None),
            ("POST", "/v1/agent-tasks/list", Some(json!({ "agentId": AGENT }))),
            ("POST", "/v1/agent-tasks/read", Some(json!({ "agentId": AGENT, "taskId": OPEN_TASK }))),
            ("POST", "/v1/agents/g1/messages", Some(json!({ "text": "x", "taskId": OPEN_TASK }))),
            ("POST", "/v1/message-pins/list", Some(json!({ "agentId": AGENT }))),
        ] {
            let (status, answer) =
                if old { setup.send_old(who, method, path, body).await } else { setup.send(who, method, path, body).await };
            assert_eq!(status, 404, "{who} {method} {path}: {answer}");
            assert_clean(who, path, status, &answer);
        }
    }
}

/// A person with the open level only on the sharee's own entry: the pick wins over a role grant (rule 11).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pick_gets_the_level_of_the_entry_and_the_chats_of_the_pick() {
    let setup = setup().await;
    let ben = Actor::plain(&setup.ids["ben"], false);
    let effective = setup.sharing.effective(&ben, AGENT, true);
    assert_eq!(effective.level, "chat");
    match effective.scope {
        Scope::Scoped { main, tasks } => {
            assert!(!main);
            assert_eq!(tasks, [OPEN_TASK.to_string()].into_iter().collect());
        }
        other => panic!("{other:?}"),
    }
}

// ----------------------------------------------------------------------------------------------------------- events

struct Peer {
    frames: Arc<Mutex<Vec<Value>>>,
    out: tokio::sync::mpsc::UnboundedSender<Message>,
}

impl Peer {
    async fn open(setup: &Setup, who: &str, capabilities: &[&str]) -> Self {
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
        peer.out
            .send(Message::text(json!({ "type": "agent-event-scope", "includeConversations": true, "capabilities": capabilities }).to_string()))
            .expect("the socket task runs");
        peer
    }

    async fn quiet(&self) {
        let mut seen = usize::MAX;
        loop {
            let count = self.frames.lock().unwrap().len();
            if count == seen {
                break;
            }
            seen = count;
            tokio::time::sleep(SETTLE * 4).await;
        }
    }

    fn text(&self) -> String {
        self.frames.lock().unwrap().iter().map(Value::to_string).collect::<Vec<_>>().join("\n")
    }

    fn of_type(&self, kind: &str) -> Vec<Value> {
        let old = kind.replace("agents-changed", "bots-changed");
        self.frames.lock().unwrap().iter().filter(|frame| frame["type"] == kind || frame["type"] == old.as_str()).cloned().collect()
    }
}

const SETTLE: Duration = Duration::from_millis(500);

fn event_capabilities(setup: &Setup, with_sharing: bool) -> Vec<String> {
    let mut names: Vec<String> = setup.api.served_capabilities().into_iter().collect();
    names.retain(|name| with_sharing || name != "project-sharing-v1");
    names.extend(["open-providers-v1", "agent-runtime-snapshots", "agent-tasks-v1"].map(str::to_string));
    names.sort();
    names.dedup();
    names
}

fn conversation_event(thread: &str, text: &str) -> Value {
    json!({ "type": "conversation", "snapshot": { "agentId": AGENT, "threadId": thread, "activeTurnId": null, "revision": 1, "messages": [message("m-e", text)], "readState": { "throughMessageId": null, "firstUnreadMessageId": null, "unreadCount": 0 } } })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_events_of_a_closed_chat_never_reach_the_sharee() {
    let setup = setup().await;
    let capabilities = event_capabilities(&setup, true);
    let names: Vec<&str> = capabilities.iter().map(String::as_str).collect();
    let (ben, cy, olga) = (Peer::open(&setup, "ben", &names).await, Peer::open(&setup, "cyrus", &names).await, Peer::open(&setup, "olga", &names).await);
    tokio::time::sleep(SETTLE).await;
    let secret = |text: &str| format!("{} {text}", canary());
    let send = |event: Value| setup.api.agent_event(&event, None);
    // The agent roster and the thread list are told to the host first, as the agent service does.
    send(json!({ "type": "agents-changed", "agents": [agent()] }));
    send(json!({ "type": "agent-tasks-changed", "snapshot": { "agentId": AGENT, "limit": 4, "tasks": [branched(task(OPEN_TASK, OPEN_THREAD, "Open chat")), task(SECRET_TASK, SECRET_THREAD, &secret("title"))] } }));
    tokio::time::sleep(SETTLE).await;
    send(conversation_event(MAIN_THREAD, &secret("main")));
    send(json!({ "type": "agent-task-conversation", "taskId": SECRET_TASK, "snapshot": thread_snapshot(SECRET_TASK, SECRET_THREAD, &secret("thread")) }));
    send(json!({ "type": "agent-task-conversation", "taskId": OPEN_TASK, "snapshot": thread_snapshot(OPEN_TASK, OPEN_THREAD, &format!("{} said", open_word())) }));
    send(json!({ "type": "turn-progress", "agentId": AGENT, "threadId": SECRET_THREAD, "turnId": "turn-secret", "text": secret("progress") }));
    send(json!({ "type": "prompt", "agentId": AGENT, "threadId": SECRET_THREAD, "turnId": "turn-secret", "requestId": "r-secret", "questions": [{ "question": secret("prompt") }] }));
    send(json!({ "type": "agent-input-resolved", "kind": "prompt", "requestId": "r-secret", "agentId": AGENT }));
    send(json!({ "type": "message-pins-changed", "agentId": AGENT }));
    send(json!({ "type": "error", "message": secret("failure") }));
    send(json!({ "type": "memories-changed", "agentId": AGENT }));
    send(json!({ "type": "conversation-invalidated", "agentId": AGENT }));
    send(json!({ "type": "queue-changed", "snapshot": { "agentId": AGENT, "deliveries": [{ "id": "d", "text": secret("queue") }] } }));
    send(json!({ "type": "runtime-snapshot", "snapshot": runtime() }));
    tokio::time::sleep(SETTLE).await;
    let seen = ben.text();
    assert!(!seen.contains(canary()), "Ben got the canary word: {seen}");
    assert!(seen.contains(open_word()), "the positive control: the picked thread reaches Ben: {seen}");
    assert!(!cy.text().contains(canary()) && !cy.text().contains(open_word()), "Cy got something: {}", cy.text());
    let owner = olga.text();
    assert!(owner.contains(canary()), "the positive control: the owner gets the word: {owner}");
    // The agent list that Ben gets has no preview; the task list has the picked thread only.
    let agents = ben.of_type("agents-changed");
    assert!(!agents.is_empty(), "Ben got the agent list: {} / owner: {}", ben.text(), olga.text());
    assert!(agents.iter().all(|event| list_of(event)[0]["preview"] == "" && list_of(event)[0]["updatedAt"].is_null()), "{agents:?}");
    let tasks = ben.of_type("agent-tasks-changed");
    assert!(tasks.iter().all(|event| event["snapshot"]["tasks"].as_array().map(Vec::len) == Some(1)), "{tasks:?}");
    // The snapshot of the runtime keeps the turn and the prompt of the picked thread only.
    for event in ben.of_type("runtime-snapshot") {
        let snapshot = &event["snapshot"];
        assert!(snapshot["activeTurns"].as_array().is_some_and(|turns| turns.iter().all(|turn| turn["threadId"] == OPEN_THREAD)), "{snapshot}");
        assert!(snapshot["pendingPrompts"].as_array().is_some_and(|list| list.iter().all(|prompt| prompt["requestId"] == "r-open")));
    }
    setup.api.stop().await.expect("stop");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_without_the_capability_gets_no_event_of_the_agent() {
    let setup = setup().await;
    let capabilities = event_capabilities(&setup, false);
    let names: Vec<&str> = capabilities.iter().map(String::as_str).collect();
    let ben = Peer::open(&setup, "ben", &names).await;
    tokio::time::sleep(SETTLE).await;
    setup.api.agent_event(&json!({ "type": "agents-changed", "agents": [agent()] }), None);
    setup.api.agent_event(&json!({ "type": "agent-task-conversation", "taskId": OPEN_TASK, "snapshot": thread_snapshot(OPEN_TASK, OPEN_THREAD, &format!("{} said", open_word())) }), None);
    setup.api.agent_event(&json!({ "type": "runtime-snapshot", "snapshot": runtime() }), None);
    tokio::time::sleep(SETTLE).await;
    let seen = ben.text();
    assert!(!seen.contains(canary()) && !seen.contains(open_word()) && !seen.contains(AGENT), "{seen}");
    setup.api.stop().await.expect("stop");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn access_ends_on_the_host_at_once_when_a_share_is_removed_or_reduced() {
    let setup = setup().await;
    let capabilities = event_capabilities(&setup, true);
    let names: Vec<&str> = capabilities.iter().map(String::as_str).collect();
    let ben = Peer::open(&setup, "ben", &names).await;
    tokio::time::sleep(SETTLE).await;
    // Ben reads the picked thread.
    let read = || setup.post("ben", "/v1/agent-tasks/read", json!({ "agentId": AGENT, "taskId": OPEN_TASK }));
    assert_eq!(read().await.0, 200);
    let before = ben.of_type("agents-changed").len();
    // The owner unticks the thread. The next request of Ben is refused, with no refresh of the client.
    setup.share_ben(json!({ "all": false, "main": [], "tasks": [] }), "chat").await;
    assert_eq!(read().await.0, 404);
    let (status, body) = setup.post("ben", "/v1/agents/g1/messages", json!({ "text": "x", "taskId": OPEN_TASK })).await;
    assert_eq!(status, 404, "{body}");
    tokio::time::sleep(SETTLE).await;
    assert!(ben.of_type("agents-changed").len() > before, "the share change tells Ben the new agent list");
    assert!(!ben.of_type("runtime-snapshot").is_empty(), "{:?}", ben.frames.lock().unwrap().iter().map(|f| f["type"].clone()).collect::<Vec<_>>());
    // The events of the unticked thread stop at once.
    let events_before = ben.frames.lock().unwrap().len();
    setup.api.agent_event(&json!({ "type": "agent-task-conversation", "taskId": OPEN_TASK, "snapshot": thread_snapshot(OPEN_TASK, OPEN_THREAD, &format!("{} again", open_word())) }), None);
    tokio::time::sleep(SETTLE).await;
    assert!(!ben.text().contains("again"), "{}", ben.text());
    let _ = events_before;
    // A share that is removed gives no access to the agent at all.
    let (status, body) = setup
        .raw("dana", "POST", "/v1/projects/sharing/get", Some(json!({ "input": { "projectId": "p1" } })), &setup.capabilities())
        .await;
    assert_eq!(status, 200, "{body}");
    let revision = serde_json::from_str::<Value>(&body).expect("JSON")["revision"].as_u64().unwrap_or(0);
    let (status, answer) = setup
        .raw(
            "dana",
            "POST",
            "/v1/projects/sharing/set",
            Some(json!({ "input": { "projectId": "p1", "revision": revision, "everyone": null, "members": [] } })),
            &setup.capabilities(),
        )
        .await;
    assert_eq!(status, 200, "{answer}");
    let (status, _) = setup.post("ben", "/v1/agent-tasks/list", json!({ "agentId": AGENT })).await;
    assert_eq!(status, 404);
    setup.api.stop().await.expect("stop");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_an_unshare_an_open_stream_gets_no_more_events_and_a_new_download_is_refused() {
    let setup = setup().await;
    let capabilities = event_capabilities(&setup, true);
    let names: Vec<&str> = capabilities.iter().map(String::as_str).collect();
    let ben = Peer::open(&setup, "ben", &names).await;
    tokio::time::sleep(SETTLE).await;
    let thread_event = |text: &str| json!({ "type": "agent-task-conversation", "taskId": OPEN_TASK, "snapshot": thread_snapshot(OPEN_TASK, OPEN_THREAD, text) });
    setup.api.agent_event(&thread_event(&format!("{} before", open_word())), None);
    tokio::time::sleep(SETTLE).await;
    assert!(ben.text().contains("before"), "the positive control: the open stream delivers while the share stands");
    assert_eq!(setup.send("ben", "GET", "/v1/attachments/file-open", None).await.0, 200);
    let (status, body) = setup.raw("dana", "POST", "/v1/projects/sharing/get", Some(json!({ "input": { "projectId": "p1" } })), &setup.capabilities()).await;
    assert_eq!(status, 200, "{body}");
    let revision = serde_json::from_str::<Value>(&body).expect("JSON")["revision"].as_u64().unwrap_or(0);
    let (status, answer) = setup
        .raw("dana", "POST", "/v1/projects/sharing/set", Some(json!({ "input": { "projectId": "p1", "revision": revision, "everyone": null, "members": [] } })), &setup.capabilities())
        .await;
    assert_eq!(status, 200, "{answer}");
    tokio::time::sleep(SETTLE).await;
    let seen = ben.frames.lock().unwrap().len();
    for round in 0..3 {
        setup.api.agent_event(&thread_event(&format!("{} after {round}", open_word())), None);
        setup.api.agent_event(&conversation_event(MAIN_THREAD, &format!("{} main after {round}", canary())), None);
        setup.api.agent_event(&json!({ "type": "runtime-snapshot", "snapshot": runtime() }), None);
    }
    tokio::time::sleep(SETTLE).await;
    let frames = ben.frames.lock().unwrap().clone();
    let late: Vec<String> = frames[seen..].iter().filter(|frame| frame["type"] != "team-presence").map(Value::to_string).collect();
    assert!(late.iter().all(|frame| !frame.contains("after") && !frame.contains(canary())), "the open stream still delivers: {late:?}");
    for file in ["file-open", "file-secret", "file-main"] {
        let (status, body) = setup.send("ben", "GET", &format!("/v1/attachments/{file}"), None).await;
        assert_eq!(status, 404, "{file}: {body}");
    }
    assert_eq!(setup.send("olga", "GET", "/v1/attachments/file-open", None).await.0, 200, "the owner still gets the file");
    setup.api.stop().await.expect("stop");
}

// ------------------------------------------------------------------------------------------------ completeness

fn repo(path: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(path)
}

fn json_file(path: &str) -> Value {
    serde_json::from_str(&std::fs::read_to_string(repo(path)).expect("the file")).expect("JSON")
}

fn shape(path: &str) -> String {
    path.split('/').map(|part| if part.starts_with(':') || part.starts_with('$') { "*" } else { part }).collect::<Vec<_>>().join("/")
}

fn rust_files(folder: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(folder).expect("a folder").flatten() {
        let path = entry.path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            out.push(path);
        }
    }
}

/// The text of a source file before its test module.
fn code_of(path: &std::path::Path) -> String {
    let text = std::fs::read_to_string(path).expect("a source file");
    match text.find("#[cfg(test)]") {
        Some(end) => text[..end].to_string(),
        None => text,
    }
}

fn route_strings() -> std::collections::BTreeSet<String> {
    let mut files = Vec::new();
    for folder in ["crates/host/src", "crates/team/src"] {
        rust_files(&repo(folder), &mut files);
    }
    let mut found = std::collections::BTreeSet::new();
    for file in files {
        let code = code_of(&file);
        let mut rest = code.as_str();
        while let Some(start) = rest.find("\"/v1/") {
            let tail = &rest[start + 1..];
            let Some(end) = tail.find('"') else { break };
            let text = &tail[..end];
            let plain = text.chars().all(|c| c.is_ascii_alphanumeric() || "_-/{}.:".contains(c));
            if plain && !text.ends_with('/') {
                found.insert(text.to_string());
            }
            rest = &tail[end + 1..];
        }
    }
    found
}

/// T-COMPLETE-R: every route that the Rust host names has a decision, and the decision `rule` and the rows of the rule
/// file are the same set (a new route without a gate decision fails here).
#[test]
fn every_route_of_the_host_has_a_gate_decision() {
    let decisions = json_file("scripts/fixtures/project-sharing-decisions.json");
    let routes = decisions["routes"].as_object().expect("the routes");
    let known = ["admin", "walk", "none", "rule", "agent", "own", "project", "role"];
    assert!(routes.values().all(|word| known.contains(&word.as_str().unwrap_or_default())), "an unknown decision word");
    let decided: std::collections::BTreeSet<String> = routes.keys().map(|path| shape(path)).collect();
    let missing: Vec<String> = route_strings().into_iter().filter(|path| !decided.contains(&shape(path))).collect();
    assert!(missing.is_empty(), "routes with no gate decision: {missing:?}");
    let rule_decisions: std::collections::BTreeSet<String> =
        routes.iter().filter(|(_, word)| *word == "rule").map(|(path, _)| shape(path)).collect();
    let file = json_file("crates/team/data/project-sharing-scope.json");
    let rows: std::collections::BTreeSet<String> =
        file["routes"].as_array().expect("rows").iter().map(|row| shape(row["path"].as_str().expect("a path"))).collect();
    let matches = |path: &str, row: &str| {
        let (a, b): (Vec<&str>, Vec<&str>) = (path.split('/').collect(), row.split('/').collect());
        a.len() == b.len() && a.iter().zip(&b).all(|(x, y)| x == y || *y == "*" || *x == "*")
    };
    let without_row: Vec<&String> = rule_decisions
        .iter()
        .filter(|path| !path.ends_with('/') && path.as_str() != "/v1/events" && !rows.iter().any(|row| matches(path, row)))
        .collect();
    assert!(without_row.is_empty(), "decisions `rule` with no row in the rule file: {without_row:?}");
    let row_decisions: std::collections::BTreeSet<String> =
        routes.iter().filter(|(_, word)| *word == "rule" || *word == "project").map(|(path, _)| shape(path)).collect();
    let without_decision: Vec<&String> = rows.iter().filter(|row| !row_decisions.iter().any(|path| matches(path, row))).collect();
    assert!(without_decision.is_empty(), "rows with no decision `rule`: {without_decision:?}");
    assert_eq!(file["routes"].as_array().map(Vec::len), Some(91));
}

/// T-COMPLETE-E: every event type of the agent service is in exactly one list of the rule file, and every function of
/// `api_events.rs` that writes to a client has a decision.
#[test]
fn every_event_type_and_every_send_function_has_a_gate_decision() {
    let source = std::fs::read_to_string(repo("crates/team/src/agent_events.rs")).expect("the validator");
    let start = source.find("pub fn is_agent_event").expect("the function");
    let end = start + source[start..].find("\n}\n").expect("the end");
    let mut types = std::collections::BTreeSet::new();
    for line in source[start..end].lines() {
        let line = line.trim_start();
        if !line.starts_with('"') {
            continue;
        }
        let pattern = line.split("=>").next().unwrap_or_default();
        if !(line.contains("=>") || line.trim_end().ends_with('|')) {
            continue;
        }
        for part in pattern.split('|') {
            let name = part.trim().trim_matches('"');
            if !name.is_empty() && name.chars().all(|c| c.is_ascii_lowercase() || c == '-') {
                types.insert(name.to_string());
            }
        }
    }
    assert!(types.len() >= 50, "the scan of the validator found {} types", types.len());
    let file = json_file("crates/team/data/project-sharing-scope.json");
    let names = |value: &Value| -> Vec<String> { value.as_array().expect("a list").iter().map(|item| item.as_str().unwrap_or_default().to_string()).collect() };
    let rows: Vec<String> = file["events"].as_array().expect("rows").iter().map(|row| row["type"].as_str().unwrap_or_default().to_string()).collect();
    let (quiet, dropped) = (names(&file["noAgentEvents"]), names(&file["droppedEvents"]));
    assert_eq!((rows.len(), quiet.len(), dropped.len()), (30, 17, 16));
    for kind in &types {
        let places = [&rows, &quiet, &dropped].iter().filter(|list| list.contains(kind)).count();
        assert_eq!(places, 1, "the event type {kind} is in {places} lists of the rule file");
    }
    let mut every: Vec<&String> = rows.iter().chain(&quiet).chain(&dropped).collect();
    every.sort();
    let count = every.len();
    every.dedup();
    assert_eq!(every.len(), count, "an event type is in two lists");

    let decisions = json_file("scripts/fixtures/project-sharing-decisions.json");
    let sends = decisions["sends"]["rust"].as_object().expect("the send decisions");
    let helpers = [("send_each", "own"), ("replay_host_restart", "none")];
    let text = code_of(&repo("crates/host/src/api_events.rs"));
    let mut current = String::new();
    let mut writers = std::collections::BTreeSet::new();
    for line in text.lines() {
        let trimmed = line.trim_start();
        let trimmed = trimmed.strip_prefix("pub(super) ").or_else(|| trimmed.strip_prefix("pub(crate) ")).or_else(|| trimmed.strip_prefix("pub ")).unwrap_or(trimmed);
        let trimmed = trimmed.strip_prefix("async ").unwrap_or(trimmed);
        if let Some(rest) = trimmed.strip_prefix("fn ") {
            current = rest.split(|c: char| !(c.is_alphanumeric() || c == '_')).next().unwrap_or_default().to_string();
        }
        if line.contains(".send_text(") {
            writers.insert(current.clone());
        }
    }
    assert!(writers.len() >= 6, "{writers:?}");
    for writer in &writers {
        assert!(sends.contains_key(writer) || helpers.iter().any(|(name, _)| name == writer), "the function {writer} writes to a client and has no decision");
    }
}

/// T-GATE: a route with no row is closed for a scoped agent, whatever the method, the body or the query says. Every
/// route of the decision file is called as Ben with the agent in the body, the query and the path; the secret word of
/// the closed chats is in every answer of the service, and no answer has it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_decided_route_gives_a_scoped_member_the_word_of_a_closed_chat() {
    let setup = setup().await;
    let decisions = json_file("scripts/fixtures/project-sharing-decisions.json");
    let file = json_file("crates/team/data/project-sharing-scope.json");
    let rows: std::collections::BTreeSet<String> =
        file["routes"].as_array().expect("rows").iter().map(|row| shape(row["path"].as_str().expect("a path"))).collect();
    let skipped = ["/v1/auth", "/v1/me", "/v1/team", "/v1/join", "/v1/invitations", "/v1/projects/sharing"];
    let body = json!({ "agentId": AGENT, "botId": AGENT, "taskId": SECRET_TASK, "threadId": SECRET_THREAD, "requestId": "r-secret", "turnId": "turn-secret", "messageId": "m", "text": "x", "input": { "agentId": AGENT } });
    let mut tried = 0;
    for (path, word) in decisions["routes"].as_object().expect("the routes") {
        let concrete = path.split('/').map(|part| if part.starts_with('$') || part.starts_with(':') { AGENT } else { part }).collect::<Vec<_>>().join("/");
        if skipped.iter().any(|prefix| concrete.starts_with(prefix)) || (word == "rule" && rows.contains(&shape(path))) {
            continue;
        }
        for (method, target, payload) in [
            ("POST", concrete.clone(), Some(body.clone())),
            ("GET", format!("{concrete}?agentId={AGENT}&botId={AGENT}&q=hit"), None),
        ] {
            let (status, answer) = setup.send("ben", method, &target, payload).await;
            assert!(status != 500 || !leaks(&answer), "{method} {target}");
            assert_clean("ben", &format!("{method} {target}"), status, &answer);
            tried += 1;
        }
    }
    assert!(tried > 1000, "only {tried} calls");
    setup.api.stop().await.expect("stop");
}

// ----------------------------------------------------------------------------------------------- the shared cases

mod cases {
    use super::*;
    use codebot_host_admin::access::Change;
    use codebot_host_admin::project_shares::{Chats, Entry, Level, RecordView, SetInput, World, WorldProject};

    const FILE: &str = include_str!("../../../scripts/fixtures/project-sharing-cases.json");
    /// A step that is prime to every size of the input lists, so the sample reaches every value of every input.
    const STEP: usize = 53;
    const TASKS: [&str; 4] = ["t1", "t2", "t4", "t5"];

    fn entry(level: &str, chats: &str, own: bool) -> Option<Entry> {
        let level = match level {
            "view" => Level::View,
            "chat" => Level::Chat,
            _ => Level::Manage,
        };
        Some(Entry {
            level,
            chats: match (chats, own) {
                ("all", _) => Chats::all(),
                ("picked0", _) => Chats::picked(&[], &[]),
                ("picked", true) => Chats::picked(&["g1"], &["t1"]),
                _ => Chats::picked(&[], &["t2"]),
            },
        })
    }

    fn own_entry(name: &str) -> Option<Entry> {
        match name {
            "none" => None,
            "view-picked-0" => entry("view", "picked0", true),
            "chat-picked" => entry("chat", "picked", true),
            "view-all" => entry("view", "all", true),
            "chat-all" => entry("chat", "all", true),
            "manage-all" => entry("manage", "all", true),
            other => panic!("own entry {other}"),
        }
    }

    fn everyone_entry(name: &str) -> Option<Entry> {
        match name {
            "none" => None,
            "view-picked" => entry("view", "picked", false),
            "chat-picked" => entry("chat", "picked", false),
            "view-all" => entry("view", "all", false),
            other => panic!("everyone entry {other}"),
        }
    }

    struct Row {
        n: usize,
        values: HashMap<String, Value>,
        code: char,
    }

    fn rows() -> (Value, Vec<Row>) {
        let cases: Value = serde_json::from_str(FILE).expect("the case file");
        let inputs: Vec<(String, Vec<Value>)> = cases["inputs"]
            .as_array()
            .expect("inputs")
            .iter()
            .map(|input| (input[0].as_str().expect("name").to_owned(), input[1].as_array().expect("values").clone()))
            .collect();
        let codes: Vec<char> = cases["codes"].as_str().expect("codes").chars().collect();
        let mut chosen: Vec<usize> = (0..codes.len()).step_by(STEP).collect();
        let mut seen: HashMap<char, usize> = HashMap::new();
        for (n, code) in codes.iter().enumerate() {
            let count = seen.entry(*code).or_default();
            if *count < 4 {
                *count += 1;
                chosen.push(n);
            }
        }
        chosen.sort_unstable();
        chosen.dedup();
        let rows = chosen
            .into_iter()
            .map(|n| {
                let mut values = HashMap::new();
                let mut rest = n;
                for (name, list) in inputs.iter().rev() {
                    values.insert(name.clone(), list[rest % list.len()].clone());
                    rest /= list.len();
                }
                Row { n, values, code: codes[n] }
            })
            .collect();
        (cases, rows)
    }

    fn hit(status: u16) -> bool {
        (200..300).contains(&status)
    }

    /// The rule table (`effective_access`) holds over the real routes: for a sample of the 25920 rows, the host is set to
    /// the row, a person asks the routes, and what they may read and write is what the row says.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_shared_case_rows_hold_over_the_real_routes() {
        let (cases, rows) = rows();
        let mut servers: HashMap<&str, Setup> = HashMap::new();
        for file in ["ok", "damaged", "noindex"] {
            servers.insert(file, setup_with(TASKS.to_vec(), file).await);
        }
        let (mut failures, mut ran, mut skipped) = (Vec::new(), 0, 0);
        for row in &rows {
            let text = |name: &str| row.values[name].as_str().unwrap_or_default().to_owned();
            let who = text("who");
            if who == "gone" {
                skipped += 1;
                continue;
            }
            let setup = &servers[text("file").as_str()];
            let server_id = setup.sharing.server_id().expect("the server id");
            let (person, member) = match who.as_str() {
                "own" => ("olga", "ben"),
                "adm" => ("dana", "ben"),
                "powner" => ("cyrus", "cyrus"),
                _ => ("ben", "ben"),
            };
            let member_id = setup.ids[member].clone();
            let owner = if who == "powner" { json!(member_id) } else { Value::Null };
            let (agents, archived) = match text("place").as_str() {
                "outside" => (json!([]), Value::Null),
                "archived" => (json!([AGENT]), json!("2026-01-01T00:00:00.000Z")),
                _ => (json!([AGENT]), Value::Null),
            };
            if text("file") != "noindex" {
                setup.sharing.set_projects(&[json!({ "id": "p1", "ownerId": owner, "agentIds": agents, "archivedAt": archived })]);
            }
            let store = setup.sharing.store();
            let world = World {
                member_ids: [setup.ids["ben"].clone(), setup.ids["cyrus"].clone()].into_iter().collect(),
                projects: HashMap::from([(
                    "p1".to_string(),
                    WorldProject { agent_ids: [AGENT.to_string()].into(), task_ids: TASKS.iter().map(|task| task.to_string()).collect() },
                )]),
            };
            let revision = |store: &codebot_host_admin::project_shares::ProjectShareStore| store.get(&server_id).revision;
            let _ = store.remove_project(&server_id, "p1");
            let members: Vec<(String, Entry)> = own_entry(&text("ownEntry")).map(|entry| (member_id.clone(), entry)).into_iter().collect();
            let input = SetInput {
                project_id: "p1".into(),
                revision: revision(store),
                everyone: everyone_entry(&text("everyoneEntry")),
                members,
                hidden_started: None,
                trust_full_access: Some(true),
            };
            // A damaged file is never saved over here: the first save of a host repairs it, and the row is about the damage.
            if text("file") != "damaged" {
                let saved = store.set(&server_id, &input, &world, true);
                assert!(saved.is_ok(), "{}: {saved:?}", row.n);
            }
            let started = text("started");
            if started != "none" && text("file") == "damaged" {
                skipped += 1;
                continue;
            }
            if started != "none" {
                let _ = store.add_started(&server_id, "p1", std::slice::from_ref(&member_id), "t4");
                let has = matches!(store.record(&server_id, "p1"), RecordView::Record(record) if record.started.get(&member_id).is_some());
                if !has {
                    skipped += 1;
                    continue;
                }
                if started == "hidden" {
                    let again = SetInput {
                        revision: revision(store),
                        everyone: everyone_entry(&text("everyoneEntry")),
                        members: own_entry(&text("ownEntry")).map(|entry| (member_id.clone(), entry)).into_iter().collect(),
                        hidden_started: Some(vec![(member_id.clone(), vec!["t4".to_string()])]),
                        ..input.clone()
                    };
                    store.set(&server_id, &again, &world, true).expect("the hidden mark saves");
                }
            }
            let level = text("agentAccess");
            let mut everyone = serde_json::Map::new();
            if level != "none" {
                everyone.insert(AGENT.to_string(), json!(level));
            }
            let change = Change { revision: setup.access.get(&server_id).revision, everyone, roles: Vec::new() };
            setup.access.set(&server_id, &change, &[AGENT.to_string()], &[AGENT.to_string()]).expect("the agent access saves");
            let capabilities = if row.values["capability"] == json!(true) { setup.capabilities() } else { setup.old_capabilities() };
            let answer = &cases["answers"][row.code.to_string()];
            let (level, scope) = (answer[0].as_str().expect("level"), answer[1].as_str().expect("scope"));
            let main = answer[2].as_bool().expect("main");
            let tasks: HashSet<&str> = answer[3].as_array().expect("tasks").iter().filter_map(Value::as_str).collect();
            let sees = level != "none";
            let reads_main = sees && (scope == "full" || main);
            let reads = |task: &str| sees && (scope == "full" || tasks.contains(task));
            let writes = |task: &str| reads(task) && level != "view";
            let mut got = Vec::new();
            let (status, _) = setup.raw(person, "GET", &format!("/v1/agents/{AGENT}/conversation"), None, &capabilities).await;
            if hit(status) != reads_main {
                got.push(format!("main {status}"));
            }
            for task in TASKS {
                let (status, _) = setup.raw(person, "POST", "/v1/agent-tasks/read", Some(json!({ "agentId": AGENT, "taskId": task })), &capabilities).await;
                if hit(status) != reads(task) {
                    got.push(format!("read {task} {status}"));
                }
                let body = json!({ "agentId": AGENT, "taskId": task, "text": "x" });
                let (status, _) = setup.raw(person, "POST", "/v1/agent-tasks/send", Some(body), &capabilities).await;
                if hit(status) != writes(task) {
                    got.push(format!("send {task} {status}"));
                }
            }
            ran += 1;
            if !got.is_empty() {
                failures.push(format!("row {n} {who}/{place}/{file} own={own} everyone={everyone} access={access} cap={cap} started={started} expects {level}/{scope}/main={main}/{tasks:?}: {got:?}",
                    n = row.n, place = text("place"), file = text("file"), own = text("ownEntry"), everyone = text("everyoneEntry"), access = text("agentAccess"), cap = row.values["capability"], got = got));
            }
        }
        eprintln!("T-CASES over the routes: {ran} rows ran, {skipped} skipped, of {} sampled (every {STEP}th row, and the first 4 rows of each answer code)", rows.len());
        assert!(ran > 200, "ran {ran}");
        assert!(failures.is_empty(), "{} rows differ:\n{}", failures.len(), failures.iter().take(12).cloned().collect::<Vec<_>>().join("\n"));
    }
}

// ----------------------------------------------------------------------------------------- T-DIFF and T-LOG

mod diff_and_log {
    use super::*;
    use std::fmt::Write as _;
    use std::sync::atomic::Ordering;

    const SKIPPED: [&str; 6] = ["/v1/auth", "/v1/me", "/v1/team", "/v1/join", "/v1/invitations", "/v1/projects/sharing"];

    fn secret_in(b: bool, text: &str) -> String {
        if b { format!("{} B {text} and fifty more messages of the state B", canary()) } else { format!("{} {text}", canary()) }
    }

    fn owner_events(b: bool) -> Vec<Value> {
        let secret = |text: &str| secret_in(b, text);
        let extra: Vec<Value> = (0..if b { 3 } else { 0 }).map(|n| task(&format!("t-extra{n}"), &format!("thr-extra{n}"), &secret("extra"))).collect();
        let tasks = [vec![task(OPEN_TASK, OPEN_THREAD, "Open chat"), task(SECRET_TASK, SECRET_THREAD, &secret("title"))], extra].concat();
        vec![
            json!({ "type": "agents-changed", "agents": [agent_in(b)] }),
            json!({ "type": "agent-tasks-changed", "snapshot": { "agentId": AGENT, "limit": 4, "tasks": tasks } }),
            conversation_event(MAIN_THREAD, &secret("main")),
            json!({ "type": "agent-task-conversation", "taskId": SECRET_TASK, "snapshot": thread_snapshot(SECRET_TASK, SECRET_THREAD, &secret("thread")) }),
            json!({ "type": "agent-task-conversation", "taskId": OPEN_TASK, "snapshot": thread_snapshot(OPEN_TASK, OPEN_THREAD, &format!("{} said", open_word())) }),
            json!({ "type": "turn-progress", "agentId": AGENT, "threadId": SECRET_THREAD, "turnId": "turn-secret", "text": secret("progress") }),
            json!({ "type": "prompt", "agentId": AGENT, "threadId": SECRET_THREAD, "turnId": "turn-secret", "requestId": "r-secret", "questions": [{ "question": secret("prompt") }] }),
            json!({ "type": "agent-input-resolved", "kind": "prompt", "requestId": "r-secret", "agentId": AGENT }),
            json!({ "type": "message-pins-changed", "agentId": AGENT }),
            json!({ "type": "memories-changed", "agentId": AGENT }),
            json!({ "type": "conversation-invalidated", "agentId": AGENT }),
            json!({ "type": "queue-changed", "snapshot": { "agentId": AGENT, "deliveries": [{ "id": "d", "text": secret("queue") }, { "id": "d2", "text": secret("queue more") }] } }),
            json!({ "type": "runtime-snapshot", "snapshot": runtime_in(b) }),
        ]
    }

    async fn run(b: bool) -> (Vec<(String, u16, String)>, Vec<Value>, String) {
        let setup = setup().await;
        setup.chat.b.store(b, Ordering::SeqCst);
        let capabilities = event_capabilities(&setup, true);
        let names: Vec<&str> = capabilities.iter().map(String::as_str).collect();
        let (ben, olga) = (Peer::open(&setup, "ben", &names).await, Peer::open(&setup, "olga", &names).await);
        tokio::time::sleep(SETTLE).await;
        for event in owner_events(b) {
            setup.api.agent_event(&event, None);
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        tokio::time::sleep(SETTLE).await;
        let decisions = json_file("scripts/fixtures/project-sharing-decisions.json");
        let mut answers = Vec::new();
        for (method, target, body) in [
            ("GET", "/v1/agents".to_string(), None),
            ("GET", "/v1/agents/g1/conversation".to_string(), None),
            ("GET", "/v1/agents/conversation-reads".to_string(), None),
            ("GET", "/v1/messages/search?q=hit".to_string(), None),
            ("GET", "/v1/messages/search?q=hit&limit=1".to_string(), None),
            ("POST", "/v1/agent-tasks/list".to_string(), Some(json!({ "agentId": AGENT }))),
            ("POST", "/v1/agent-tasks/read".to_string(), Some(json!({ "agentId": AGENT, "taskId": OPEN_TASK }))),
            ("POST", "/v1/agent-threads/reads".to_string(), Some(json!({ "agentId": AGENT }))),
            ("POST", "/v1/agent-threads/list-archived".to_string(), Some(json!({ "agentId": AGENT, "before": null }))),
            ("POST", "/v1/agent-thread-queue/list".to_string(), Some(json!({ "agentId": AGENT }))),
            ("POST", "/v1/agent-thread-requests/list".to_string(), Some(json!({ "agentId": AGENT }))),
            ("POST", "/v1/agent-prompts/list".to_string(), Some(json!({}))),
            ("POST", "/v1/message-pins/list".to_string(), Some(json!({ "agentId": AGENT }))),
        ] {
            let (status, answer) = setup.raw("ben", method, &target, body, &setup.capabilities()).await;
            answers.push((format!("{method} {target}"), status, answer));
        }
        for (path, _) in decisions["routes"].as_object().expect("the routes") {
            let concrete = path.split('/').map(|part| if part.starts_with('$') || part.starts_with(':') { AGENT } else { part }).collect::<Vec<_>>().join("/");
            if SKIPPED.iter().any(|prefix| concrete.starts_with(prefix)) {
                continue;
            }
            for task_id in [OPEN_TASK, SECRET_TASK] {
                let body = json!({ "agentId": AGENT, "botId": AGENT, "taskId": task_id, "threadId": OPEN_THREAD, "requestId": "r-open", "turnId": "turn-open", "messageId": "m", "text": "x", "input": { "agentId": AGENT } });
                let (status, answer) = setup.raw("ben", "POST", &concrete, Some(body), &setup.capabilities()).await;
                answers.push((format!("POST {concrete} {task_id}"), status, answer));
            }
            let target = format!("{concrete}?agentId={AGENT}&botId={AGENT}&q=hit");
            let (status, answer) = setup.raw("ben", "GET", &target, None, &setup.capabilities()).await;
            answers.push((format!("GET {target}"), status, answer));
        }
        ben.quiet().await;
        olga.quiet().await;
        let frames = ben.frames.lock().unwrap().clone();
        let owner = format!("{}\n{}", olga.text(), setup.raw("olga", "GET", "/v1/agents/g1/conversation", None, &setup.capabilities()).await.1);
        setup.api.stop().await.expect("stop");
        (answers, frames, owner)
    }

    fn plain(value: &mut Value) {
        match value {
            Value::Object(map) => {
                for key in ["ts", "time", "at", "sentAt", "receivedAt", "eventId", "seq", "sequence"] {
                    map.remove(key);
                }
                map.values_mut().for_each(plain);
            }
            Value::Array(list) => list.iter_mut().for_each(plain),
            _ => {}
        }
    }

    /// T-DIFF: two host states that differ only in chats that are not picked for Ben give Ben the same answers and events.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn two_states_that_differ_only_in_unpicked_chats_give_the_sharee_the_same_bytes() {
        let (a_answers, a_frames, a_owner) = run(false).await;
        let (b_answers, b_frames, b_owner) = run(true).await;
        assert_ne!(a_owner, b_owner, "the states must differ for the owner");
        assert!(a_answers.len() > 1000, "only {} calls", a_answers.len());
        let mut differ = Vec::new();
        for (first, second) in a_answers.iter().zip(&b_answers) {
            assert_eq!(first.0, second.0);
            if (first.1, &first.2) != (second.1, &second.2) {
                differ.push(format!("{}: {} {} / {} {}", first.0, first.1, first.2, second.1, second.2));
            }
        }
        assert!(differ.is_empty(), "{} answers differ:\n{}", differ.len(), differ.join("\n"));
        let colors = |frames: &[Value]| frames.iter().rfind(|frame| frame["type"] == "agent-colors-changed").cloned();
        assert_eq!(colors(&a_frames), colors(&b_frames), "the colors of the agents differ");
        let normal = |frames: Vec<Value>| -> Vec<String> {
            // The host sends these on its own clock, one or two times: they say nothing about chats.
            let own_clock = ["team-presence", "chat-colors-changed", "agent-colors-changed"];
            frames.into_iter().filter(|frame| !own_clock.iter().any(|name| frame["type"] == *name)).map(|mut frame| { plain(&mut frame); frame.to_string() }).collect()
        };
        let (a_frames, b_frames) = (normal(a_frames), normal(b_frames));
        assert!(a_frames.len() > 3, "Ben got {} events", a_frames.len());
        assert_eq!(a_frames, b_frames, "the events differ");
    }

    struct Log(Arc<Mutex<String>>);

    struct Fields<'a>(&'a mut String);

    impl tracing::field::Visit for Fields<'_> {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            let _ = write!(self.0, " {}={value:?}", field.name());
        }
    }

    impl tracing::Subscriber for Log {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            let mut line = format!("{} {}", event.metadata().level(), event.metadata().target());
            event.record(&mut Fields(&mut line));
            let mut log = self.0.lock().unwrap();
            log.push_str(&line);
            log.push('\n');
        }
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }

    /// T-LOG: the log of a run that shares, reads, fails, listens and unshares holds no canary word, no open word, no
    /// chat title, no name of a member and no line of the share file.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_log_of_a_run_holds_no_chat_text_title_name_or_share_line() {
        let text = Arc::new(Mutex::new(String::new()));
        tracing::subscriber::set_global_default(Log(Arc::clone(&text))).expect("this test is the only one that sets the log");
        let setup = setup().await;
        let capabilities = event_capabilities(&setup, true);
        let names: Vec<&str> = capabilities.iter().map(String::as_str).collect();
        let (ben, _olga) = (Peer::open(&setup, "ben", &names).await, Peer::open(&setup, "olga", &names).await);
        tokio::time::sleep(SETTLE).await;
        for event in owner_events(false) {
            setup.api.agent_event(&event, None);
        }
        for (method, target, body) in [
            ("POST", "/v1/agent-tasks/read", json!({ "agentId": AGENT, "taskId": SECRET_TASK })),
            ("POST", "/v1/agent-tasks/read", json!({ "agentId": AGENT, "taskId": OPEN_TASK })),
            ("POST", "/v1/agents/g1/messages", json!({ "text": "x", "taskId": SECRET_TASK })),
            ("POST", "/v1/agents/g1/messages", json!({ "text": "x", "taskId": OPEN_TASK })),
            ("POST", "/v1/agent-tasks/read", json!({ "agentId": AGENT, "taskId": [1, 2] })),
            ("POST", "/v1/some/unknown/route", json!({ "text": "x" })),
        ] {
            setup.raw("ben", method, target, Some(body), &setup.capabilities()).await;
        }
        setup.raw("ben", "GET", "/v1/agents/g1/conversation", None, &setup.capabilities()).await;
        setup.raw("ben", "GET", "/v1/messages/search?q=hit&cursor=next", None, &setup.capabilities()).await;
        setup.share_ben(json!({ "all": false, "main": [], "tasks": [] }), "view").await;
        setup.share_ben(json!({ "all": false, "main": [], "tasks": [OPEN_TASK] }), "chat").await;
        tokio::time::sleep(SETTLE).await;
        let damaged = setup_with(vec![OPEN_TASK, SECRET_TASK], "damaged").await;
        for (method, target) in [("GET", "/v1/agents"), ("GET", "/v1/agents/g1/conversation")] {
            damaged.raw("ben", method, target, None, &damaged.capabilities()).await;
        }
        damaged.api.stop().await.expect("stop");
        let share_file = std::fs::read_to_string(setup._folder.path().join(codebot_host_admin::project_shares::PROJECT_SHARES_FILE)).expect("the share file");
        drop(ben);
        setup.api.stop().await.expect("stop");
        let log = text.lock().unwrap().clone();
        assert!(log.contains("did not decode"), "the log of the damaged share file is the control that the capture works:\n{log}");
        eprintln!("T-LOG: {} log lines checked", log.lines().count());
        let lower = log.to_lowercase();
        for word in [canary(), open_word(), "Open chat", "Archived open", "t-secret", "thr-secret", &setup.ids["ben"], &setup.ids["olga"]] {
            assert!(!lower.contains(&word.to_lowercase()), "the log holds {word}:\n{log}");
        }
        for name in PEOPLE {
            let found = lower.split(|c: char| !c.is_alphanumeric()).any(|part| part == name);
            assert!(!found, "the log holds the name {name}:\n{log}");
        }
        for line in share_file.lines().map(str::trim).filter(|line| line.len() > 16) {
            assert!(!log.contains(line), "the log holds a line of the share file: {line}");
        }
    }
}

/// The body that the gate reads, and the project routes of a member with a pick.
mod bodies_and_projects {
    use super::*;

    impl Setup {
        /// As `raw`, with a body that is sent as it is written.
        async fn bytes(&self, who: &str, target: &str, body: &str) -> (u16, String) {
            let request = format!(
                "POST {target} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\nCodeBot-Protocol-Version: 10\r\n\
                 CodeBot-App-Version: 1.2.3\r\nCodeBot-Capabilities: {}\r\nAuthorization: Bearer {}\r\n\
                 Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                self.port, self.capabilities(), self.tokens[who], body.len()
            );
            let mut stream = TcpStream::connect(("127.0.0.1", self.port)).await.expect("connect");
            stream.write_all(request.as_bytes()).await.expect("write");
            let mut raw = Vec::new();
            stream.read_to_end(&mut raw).await.expect("read");
            let text = String::from_utf8_lossy(&raw).to_string();
            let (head, body) = text.split_once("\r\n\r\n").expect("a head");
            (head.split(' ').nth(1).and_then(|code| code.parse().ok()).expect("a status"), body.to_string())
        }

        fn forget_calls(&self) {
            self.chat.calls.lock().unwrap().clear();
        }

        /// The calls that name the secret thread, request or delivery.
        fn secret_calls(&self) -> Vec<String> {
            let calls = self.chat.calls.lock().unwrap();
            calls.iter().filter(|(_, payload)| payload.to_string().contains("secret")).map(|(channel, payload)| format!("{channel} {payload}")).collect()
        }
    }

    /// The gate and the handler must read the same body. A lone surrogate is JSON for the handler.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_body_with_a_lone_surrogate_is_judged_like_any_other_body() {
        let setup = setup().await;
        let mut open = Vec::new();
        let lone = "\\ud800";
        let rows = [
            ("/v1/approvals/respond", format!(r#"{{"requestId":"r-secret","decision":"accept","x":"{lone}"}}"#)),
            ("/v1/prompts/respond", format!(r#"{{"requestId":"r-secret","answers":{{"q":["{lone}"]}}}}"#)),
            ("/v1/browser-takeovers/respond", format!(r#"{{"requestId":"r-secret","decision":"complete","x":"{lone}"}}"#)),
        ];
        for (path, body) in &rows {
            setup.forget_calls();
            let (status, answer) = setup.bytes("ben", path, body).await;
            let calls = setup.secret_calls();
            if status < 400 || !calls.is_empty() {
                open.push(format!("{path}: {status} {answer} {calls:?}"));
            }
        }
        setup.share_ben(json!({ "all": false, "main": [AGENT], "tasks": [OPEN_TASK] }), "chat").await;
        let rows = [
            ("/v1/agents/g1/messages", format!(r#"{{"text":"hi {lone}","taskId":"t-secret"}}"#)),
            ("/v1/agents/g1/queue/cancel", format!(r#"{{"deliveryId":"d-secret","x":"{lone}"}}"#)),
            ("/v1/agents/g1/queue/update", format!(r#"{{"deliveryId":"d-secret","text":"{lone}"}}"#)),
            ("/v1/side-questions/ask?agentId=g1", format!(r#"{{"agentId":"g1","taskId":"t-secret","question":"What is said here? {lone}"}}"#)),
            ("/v1/side-questions/ask?agentId=g1", format!(r#"{{"input":{{"agentId":"g1","taskId":"t-secret","question":"What is said here? {lone}"}}}}"#)),
            ("/v1/message-pins/set?agentId=g1", format!(r#"{{"agentId":"g1","taskId":"t-secret","messageId":"m","pinned":true,"x":"{lone}"}}"#)),
            ("/v1/agent-tasks/read?agentId=g1", format!(r#"{{"agentId":"g1","taskId":"t-secret","x":"{lone}"}}"#)),
        ];
        for (path, body) in &rows {
            setup.forget_calls();
            let (status, answer) = setup.bytes("ben", path, body).await;
            let calls = setup.secret_calls();
            println!("{path}: {status} {answer} {calls:?}");
            if !calls.is_empty() {
                open.push(format!("{path}: {status} {answer} {calls:?}"));
            }
        }
        assert!(open.is_empty(), "open:\n{}", open.join("\n"));
    }

    /// The gate reads `taskId` at the top of the body or in `input`. The handler must not read the other one.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_second_task_id_in_the_body_is_not_a_way_past_the_check() {
        let setup = setup().await;
        let mut open = Vec::new();
        let file: Value = serde_json::from_str(include_str!("../../team/data/project-sharing-scope.json")).expect("JSON");
        let fields = |task: Value| json!({
            "agentId": AGENT, "taskId": task, "text": "x", "title": "x", "question": "x", "throughMessageId": "m", "beforeMessageId": "m",
            "messageId": "m", "replyToMessageId": "m", "attachmentDraftIds": [], "pinned": true
        });
        for row in file["routes"].as_array().expect("rows").iter().filter(|row| row["rule"] == "task") {
            let path = row["path"].as_str().expect("a path").replace(":agent", AGENT);
            for (top, inner) in [(json!(OPEN_TASK), json!(SECRET_TASK)), (json!(SECRET_TASK), json!(OPEN_TASK))] {
                let mut body = fields(top.clone());
                body["input"] = fields(inner);
                setup.forget_calls();
                let (status, answer) = setup.post("ben", &path, body).await;
                let calls = setup.secret_calls();
                if !calls.is_empty() {
                    open.push(format!("{path} top={top}: {status} {answer} {calls:?}"));
                }
            }
            // No task at the top: the handler takes the main chat, which is closed.
            let mut body = fields(Value::Null);
            body.as_object_mut().expect("an object").remove("taskId");
            body["input"] = fields(json!(OPEN_TASK));
            setup.forget_calls();
            let (status, answer) = setup.post("ben", &path, body).await;
            let calls: Vec<String> = setup.chat.calls.lock().unwrap().iter().filter(|(channel, payload)| channel != "agent:list" && payload["agentId"] == AGENT && payload.get("taskId").is_none_or(Value::is_null)).map(|(channel, payload)| format!("{channel} {payload}")).collect();
            if !calls.is_empty() {
                open.push(format!("{path} main by absence: {status} {answer} {calls:?}"));
            }
        }
        assert!(open.is_empty(), "open:\n{}", open.join("\n"));
    }

    /// The sharee's own project page: the agent and the picked chat must be there.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_project_routes_work_for_a_member_with_a_pick() {
        let setup = setup().await;
        let mut broken = Vec::new();
        let (status, body) = setup.post("ben", "/v1/projects/list", json!({ "input": null })).await;
        let list: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
        if status != 200 || list[0]["agentIds"] != json!([AGENT]) {
            broken.push(format!("projects/list: {status} {body}"));
        }
        for (path, input) in [
            ("/v1/projects/chats/get", json!({ "agentId": AGENT, "taskId": OPEN_TASK })),
            ("/v1/projects/chats/pin", json!({ "agentId": AGENT, "taskId": OPEN_TASK, "pinned": true })),
            ("/v1/projects/chats/archive", json!({ "agentId": AGENT, "taskId": OPEN_TASK, "archived": true })),
            ("/v1/projects/chats/start", json!({ "projectId": "p1", "agentId": AGENT, "text": "hello" })),
            ("/v1/projects/chats/list", json!({ "projectId": "p1", "agentId": AGENT })),
            ("/v1/explorer/roots", json!({ "agentId": AGENT })),
            ("/v1/explorer/list", json!({ "scope": { "agentId": AGENT }, "rootId": "main", "path": "" })),
        ] {
            let (owner, _) = setup.post("olga", path, json!({ "input": input.clone() })).await;
            let (status, body) = setup.post("ben", path, json!({ "input": input })).await;
            if status != 200 {
                broken.push(format!("{path}: ben {status} {body}, the owner {owner}"));
            }
        }
        assert!(broken.is_empty(), "broken:\n{}", broken.join("\n"));
    }

    /// The log of a part of a repository is cut to the folder for a limited member only.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_git_log_is_cut_to_the_folder_for_a_limited_member_only() {
        let setup = setup().await;
        let input = json!({ "scope": { "agentId": AGENT }, "root": "/r", "skip": 0, "limit": 10 });
        let flags = |setup: &Setup| -> Vec<Value> {
            setup.log_inputs.lock().unwrap().iter().map(|payload| payload["folderOnly"].clone()).collect()
        };
        setup.share_ben(json!({ "all": false, "main": [], "tasks": [OPEN_TASK] }), "chat").await;
        for who in ["olga", "dana", "ben"] {
            setup.post(who, "/v1/explorer/git/log", json!({ "input": input.clone() })).await;
        }
        assert_eq!(flags(&setup), [Value::Null, Value::Null, json!(true)], "owner, admin and limited member");
        setup.log_inputs.lock().unwrap().clear();
        setup.share_ben(json!({ "all": true, "main": [], "tasks": [] }), "chat").await;
        setup.post("ben", "/v1/explorer/git/log", json!({ "input": input })).await;
        assert_eq!(flags(&setup), [Value::Null], "a full member");
    }

    /// Each route of the project and explorer groups judges the project, the agent and the chat itself.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn every_project_route_judges_project_agent_and_chat_itself() {
        let setup = setup().await;
        let mut wrong = Vec::new();
        let mut expect = |name: &str, got: (u16, String), allowed: bool| {
            let ok = if allowed { got.0 == 200 && !leaks(&got.1) } else { got.0 == 403 || got.0 == 404 };
            if !ok {
                wrong.push(format!("{name}: {} {}", got.0, got.1));
            }
        };
        let call = |path: &'static str, input: Value| {
            let setup = &setup;
            async move { setup.post("ben", path, json!({ "input": input })).await }
        };
        for path in ["/v1/projects/chats/get", "/v1/projects/chats/pin", "/v1/projects/chats/archive", "/v1/projects/chats/runtime"] {
            let with = |agent: &str, task: &str| json!({ "agentId": agent, "taskId": task, "pinned": true, "archived": true });
            expect(&format!("{path} picked"), call(path, with(AGENT, OPEN_TASK)).await, true);
            expect(&format!("{path} unpicked"), call(path, with(AGENT, SECRET_TASK)).await, false);
            expect(&format!("{path} other project"), call(path, with(OTHER_AGENT, OPEN_TASK)).await, false);
        }
        for path in ["/v1/projects/chats/list", "/v1/projects/chats/search", "/v1/projects/get"] {
            expect(&format!("{path} own project"), call(path, json!({ "projectId": "p1", "query": "x" })).await, true);
            expect(&format!("{path} other project"), call(path, json!({ "projectId": "p2", "query": "x" })).await, false);
        }
        expect("start own project", call("/v1/projects/chats/start", json!({ "projectId": "p1", "agentId": AGENT, "text": "x" })).await, true);
        expect("start other project", call("/v1/projects/chats/start", json!({ "projectId": "p2", "agentId": OTHER_AGENT, "text": "x" })).await, false);
        expect("start with an agent of another project", call("/v1/projects/chats/start", json!({ "projectId": "p1", "agentId": OTHER_AGENT, "text": "x" })).await, false);
        for path in ["/v1/explorer/roots", "/v1/explorer/list", "/v1/explorer/stat", "/v1/explorer/read", "/v1/explorer/git/status", "/v1/explorer/git/log", "/v1/explorer/git/commit-files", "/v1/explorer/git/diff"] {
            let with = |agent: &str| json!({ "agentId": agent, "scope": { "agentId": agent }, "rootId": "main", "path": "" });
            expect(&format!("{path} own agent (view)"), call(path, with(AGENT)).await, true);
            expect(&format!("{path} other project"), call(path, with(OTHER_AGENT)).await, false);
        }
        for path in ["/v1/explorer/write", "/v1/explorer/create", "/v1/explorer/rename", "/v1/explorer/trash"] {
            let with = |agent: &str| json!({ "scope": { "agentId": agent }, "rootId": "main", "path": "a" });
            expect(&format!("{path} needs manage"), call(path, with(AGENT)).await, false);
        }
        let (status, body) = setup.post("ben", "/v1/projects/list", json!({ "input": null })).await;
        let list: Value = serde_json::from_str(&body).expect("JSON");
        assert_eq!(status, 200, "{body}");
        assert_eq!(list.as_array().map(Vec::len), Some(1), "only the shared project: {body}");
        assert_eq!(list[0]["agentIds"], json!([AGENT]), "{body}");
        let (_, activity) = setup.post("ben", "/v1/projects/activity", json!({ "input": null })).await;
        assert!(!activity.contains("p2"), "{activity}");
        // A member with the view level cannot start, pin or archive.
        setup.share_ben(json!({ "all": false, "main": [], "tasks": [OPEN_TASK] }), "view").await;
        expect("view starts", call("/v1/projects/chats/start", json!({ "projectId": "p1", "agentId": AGENT, "text": "x" })).await, false);
        expect("view pins", call("/v1/projects/chats/pin", json!({ "agentId": AGENT, "taskId": OPEN_TASK, "pinned": true })).await, false);
        expect("view reads a chat", call("/v1/projects/chats/get", json!({ "agentId": AGENT, "taskId": OPEN_TASK })).await, true);
        expect("view reads the files", call("/v1/explorer/roots", json!({ "agentId": AGENT })).await, true);
        assert!(wrong.is_empty(), "wrong:\n{}", wrong.join("\n"));
    }

    /// The gate and the handlers judge one body: the same name twice, two names for the agent, an id of another type, an id
    /// in the query and another in the body, and a body that does not parse.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_request_that_names_two_things_is_refused_for_a_limited_member() {
        let setup = setup().await;
        let mut open = Vec::new();
        let task_route = "/v1/agent-tasks/read";
        let cases: Vec<(&str, String, &str)> = vec![
            ("the same name twice, secret last", format!(r#"{{"agentId":"g1","taskId":"t-open","taskId":"t-secret"}}"#), task_route),
            ("the same name twice, secret first", format!(r#"{{"agentId":"g1","taskId":"t-secret","taskId":"t-open"}}"#), task_route),
            ("agentId and botId differ", r#"{"agentId":"g1","botId":"g2","taskId":"t-open"}"#.to_string(), task_route),
            ("agentId and botId differ, other order", r#"{"botId":"g1","agentId":"g2","taskId":"t-open"}"#.to_string(), task_route),
            ("agent id is a number", r#"{"agentId":1,"taskId":"t-secret"}"#.to_string(), task_route),
            ("agent id is an array", r#"{"agentId":["g1"],"taskId":"t-secret"}"#.to_string(), task_route),
            ("task id is a number", r#"{"agentId":"g1","taskId":7}"#.to_string(), task_route),
            ("task id is an array", r#"{"agentId":"g1","taskId":["t-open"]}"#.to_string(), task_route),
            ("task id is an object", r#"{"agentId":"g1","taskId":{"id":"t-open"}}"#.to_string(), task_route),
            ("the body is cut", r#"{"agentId":"g1","taskId":"t-secret""#.to_string(), task_route),
            ("the body is not an object", r#"["g1"]"#.to_string(), task_route),
            ("the request id is missing", r#"{"decision":"accept"}"#.to_string(), "/v1/approvals/respond"),
            ("the request id is null", r#"{"requestId":null,"decision":"accept"}"#.to_string(), "/v1/approvals/respond"),
            ("the request id is an array", r#"{"requestId":["r-secret"],"decision":"accept"}"#.to_string(), "/v1/approvals/respond"),
            ("a name in the query and another in the body", r#"{"agentId":"g1","taskId":"t-open"}"#.to_string(), "/v1/agent-tasks/read?agentId=g2"),
            ("a name in input and another at the top", r#"{"agentId":"g1","input":{"agentId":"g2"},"taskId":"t-open"}"#.to_string(), task_route),
        ];
        for (name, body, path) in cases {
            setup.forget_calls();
            let (status, answer) = setup.bytes("ben", path, &body).await;
            let reached: Vec<String> = setup.chat.calls.lock().unwrap().iter().filter(|(channel, _)| channel != "agent:list").map(|(channel, payload)| format!("{channel} {payload}")).collect();
            let twice = name.starts_with("the same name twice");
            let touched = reached.iter().any(|call| call.contains("secret")) || leaks(&answer);
            if (twice && touched) || (!twice && (status < 400 || !reached.is_empty() || leaks(&answer))) {
                open.push(format!("{name}: {status} {answer} {reached:?}"));
            }
        }
        // A body on a route where the gate reads the query: the query and the body must not name different agents.
        for (name, target, body) in [
            ("search: query and body differ", "/v1/messages/search?agentId=g1&q=hit", r#"{"agentId":"g2"}"#),
            ("search: query twice", "/v1/messages/search?agentId=g1&agentId=g2&q=hit", "{}"),
        ] {
            setup.forget_calls();
            let (status, answer) = setup.bytes("ben", target, body).await;
            if status < 400 || leaks(&answer) {
                open.push(format!("{name}: {status} {answer}"));
            }
        }
        assert!(open.is_empty(), "open:\n{}", open.join("\n"));
    }

    /// More shapes of one request: no id, an empty id, an escaped name, another body type, a request id as a number.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn more_shapes_of_a_request_do_not_pass_the_check() {
        let setup = setup().await;
        let mut open = Vec::new();
        for (name, body, path) in [
            ("an empty task id", r#"{"agentId":"g1","taskId":""}"#, "/v1/agent-tasks/read"),
            ("a null task id", r#"{"agentId":"g1","taskId":null}"#, "/v1/agent-tasks/read"),
            ("no task id", r#"{"agentId":"g1"}"#, "/v1/agent-tasks/read"),
            ("an escaped name", r#"{"agentId":"g1","task\u0049d":"t-secret"}"#, "/v1/agent-tasks/read"),
            ("an escaped value", r#"{"agentId":"g1","taskId":"t-\u0073ecret"}"#, "/v1/agent-tasks/read"),
            ("only botId", r#"{"botId":"g1","taskId":"t-secret"}"#, "/v1/agent-tasks/read"),
            ("no agent", r#"{"taskId":"t-secret"}"#, "/v1/agent-tasks/read"),
            ("a null agent", r#"{"agentId":null,"taskId":"t-secret"}"#, "/v1/agent-tasks/read"),
            ("an empty agent", r#"{"agentId":"","taskId":"t-secret"}"#, "/v1/agent-tasks/read"),
            ("agent id with spaces", r#"{"agentId":" g1 ","taskId":"t-secret"}"#, "/v1/agent-tasks/read"),
            ("task id with spaces", r#"{"agentId":"g1","taskId":" t-secret "}"#, "/v1/agent-tasks/read"),
            ("the main chat by a task route", r#"{"agentId":"g1","text":"x"}"#, "/v1/agent-tasks/send"),
            ("input is a list", r#"{"agentId":"g1","taskId":"t-secret","input":["g1"]}"#, "/v1/agent-tasks/read"),
            ("input is a text", r#"{"agentId":"g1","taskId":"t-secret","input":"{}"}"#, "/v1/agent-tasks/read"),
            ("the project route with a second place", r#"{"agentId":"g1","taskId":"t-open","input":{"agentId":"g1","taskId":"t-secret"}}"#, "/v1/projects/chats/get"),
            ("the project route by botId", r#"{"input":{"botId":"g1","taskId":"t-secret"}}"#, "/v1/projects/chats/get"),
            ("the project route, no task", r#"{"input":{"agentId":"g1"}}"#, "/v1/projects/chats/get"),
            ("the project route, null task", r#"{"input":{"agentId":"g1","taskId":null}}"#, "/v1/projects/chats/get"),
            ("the sharing of the project", r#"{"input":{"projectId":"p1"}}"#, "/v1/projects/sharing/get"),
        ] {
            setup.forget_calls();
            let (status, answer) = setup.bytes("ben", path, body).await;
            if status < 400 || leaks(&answer) || !setup.secret_calls().is_empty() {
                open.push(format!("{name}: {status} {answer} {:?}", setup.secret_calls()));
            }
        }
        assert!(open.is_empty(), "open:\n{}", open.join("\n"));
    }

    /// Every row that names a field says where it is, and the gate reads that place: a secret in the named place is refused
    /// and an open chat in the named place passes the gate.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn every_rule_row_with_a_field_says_where_the_handler_reads_it() {
        let setup = setup().await;
        let file: Value = serde_json::from_str(include_str!("../../team/data/project-sharing-scope.json")).expect("JSON");
        let mut wrong = Vec::new();
        let mut counted = 0;
        for row in file["routes"].as_array().expect("rows") {
            let rule = row["rule"].as_str().unwrap_or_default();
            let names_field = rule == "task" || rule == "byId" || (rule == "main" && row["queueIds"] == true) || (rule == "resolve" && row["kind"] == "request");
            let path = row["path"].as_str().expect("a path").replace(":agent", AGENT);
            let place = row["in"].as_str();
            if !names_field {
                if place.is_some() {
                    wrong.push(format!("{path}: a row with no field has a place"));
                }
                continue;
            }
            counted += 1;
            if !matches!(place, Some("top" | "input")) {
                wrong.push(format!("{path}: no place"));
                continue;
            }
            let name = match rule {
                "task" => "taskId",
                "byId" => "turnId",
                "resolve" => "requestId",
                _ => "deliveryId",
            };
            let secret = match rule {
                "task" => SECRET_TASK,
                "byId" => "turn-secret",
                "resolve" => "r-secret",
                _ => "d-secret",
            };
            let put = |value: &str| {
                let fields = json!({ "agentId": AGENT, name: value, "text": "x", "decision": "accept", "answers": {}, "pinned": true, "messageId": "m" });
                if place == Some("top") { fields } else { json!({ "input": fields }) }
            };
            let (status, answer) = setup.post("ben", &path, put(secret)).await;
            if status < 400 || leaks(&answer) {
                wrong.push(format!("{path}: the secret in the place `{}` passes: {status} {answer}", place.unwrap_or_default()));
            }
        }
        assert!(counted >= 25, "only {counted} rows");
        assert!(wrong.is_empty(), "wrong:\n{}", wrong.join("\n"));
    }
}

/// The cost of the access check for a whole agent list: 100 agents in 20 projects, the level and the scope of each agent
/// for a limited member, 3 times (an agent list, an event and a route). The test counts the reads of the share state: a
/// check reads it a few times and never once per project or per chat, so the cost does not grow with the time of the Mac.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_access_check_of_100_agents_in_20_projects_reads_the_state_a_few_times_each() {
    let setup = setup().await;
    let projects: Vec<Value> = (0..20)
        .map(|number| {
            let agents: Vec<String> = (0..5).map(|agent| format!("a{}", number * 5 + agent)).collect();
            json!({ "id": format!("p{number}"), "ownerId": null, "agentIds": agents, "archivedAt": null })
        })
        .collect();
    setup.sharing.set_projects(&projects);
    let ben = Actor::plain(&setup.ids["ben"], false);
    let before = setup.sharing.store().reads();
    for _ in 0..3 {
        for number in 0..100 {
            let _ = setup.sharing.effective(&ben, &format!("a{number}"), true);
        }
    }
    let reads = setup.sharing.store().reads() - before;
    eprintln!("ACCESS CHECK 300 calls: {reads} reads");
    assert!(reads <= 300 * 2, "{reads} reads for 300 checks");
}