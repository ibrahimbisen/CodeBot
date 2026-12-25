//! The access end of project sharing, end to end: the real Team API routes, the real share rule and host service, the real
//! hooks of the app (`connect_access_end`, `follow_project_list`), the real agent host with a fake Codex. A member sends
//! messages through the routes. The owner changes what the member may do. The turns that only this member asked for
//! stop, the queued messages of this member go, and the work of the owner and of other members goes on.
use async_trait::async_trait;
use codebot_agent_host::providers::cli::{CliError, CliInfo, CliSource, InstalledFirstChoice};
use codebot_agent_host::providers::client::{ClientFailure, RuntimeClient, RuntimeEvent};
use codebot_agent_host::ports::Answer;
use codebot_agent_host::providers::runtime::{CliLookup, provider_for_agent};
use codebot_agent_host::providers::{BoxFuture, ClientFactory, ProviderContext};
use codebot_agent_host::host::HostHooks;
use codebot_agent_host::{AgentHost, AgentHostConfig};
use codebot_app_services::AppServices;
use codebot_db::endpoints::MainDb;
use codebot_runtime::agent_client::Capabilities;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Every provider CLI is found.
struct FakeLookup;

impl CliLookup for FakeLookup {
    fn choose(
        &self,
        cli_provider: &str,
        _bundled: Option<String>,
        _prefer_installed: bool,
        _installed_chosen: bool,
    ) -> BoxFuture<Result<InstalledFirstChoice, CliError>> {
        let cli = CliInfo {
            executable: format!("/fake/bin/{cli_provider}"),
            version: "9.9.9".into(),
            source: CliSource::System,
            launch_path: None,
            incomplete: false,
        };
        Box::pin(async move { Ok(InstalledFirstChoice { cli, passed_over: None }) })
    }
}

/// The Codex app server of `fake-codex.rs`, in process.
struct FakeCodex {
    provider: String,
    sender: mpsc::UnboundedSender<RuntimeEvent>,
    receiver: Mutex<Option<mpsc::UnboundedReceiver<RuntimeEvent>>>,
    running: AtomicBool,
    turns: AtomicU64,
    threads: AtomicU64,
    requests: Arc<Mutex<Vec<String>>>,
    answers: Arc<Mutex<Vec<(Value, Value)>>>,
    /// The next stops fail.
    no_stop: Arc<AtomicBool>,
    /// Turns whose `turn/started` was sent: a process never ends a turn before it announced it.
    started: Arc<Mutex<Vec<String>>>,
    /// The thread and the turn of each turn start.
    turn_ids: Arc<Mutex<Vec<(Value, String)>>>,
    /// The parameters of each `thread/start`.
    starts: Arc<Mutex<Vec<Value>>>,
    /// The parameters of each `turn/start`.
    turn_starts: Arc<Mutex<Vec<Value>>>,
}

impl FakeCodex {
    /// The notifications of a turn, after its `turn/start` answer (a separate thread, as a process writes them later).
    /// A message with "hang" starts a turn that runs until `turn/interrupt`.
    fn run_turn(&self, thread: Value, turn: String, hang: bool, subagent: bool, tools: Vec<String>) {
        let sender = self.sender.clone();
        let started = self.started.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            let note = |method: &str, params: Value| {
                let _ = sender.send(RuntimeEvent::Notification { method: method.into(), params });
            };
            note("turn/started", json!({ "threadId": thread, "turn": { "id": turn } }));
            lock(&started).push(turn.clone());
            for (number, tool) in tools.iter().enumerate() {
                let (namespace, name) = match tool.strip_prefix("browser_") {
                    Some(name) => ("codebot_browser", name),
                    None => ("codebot", tool.as_str()),
                };
                let params = json!({ "threadId": thread, "turnId": turn, "callId": format!("call-{number}"), "namespace": namespace, "tool": name, "arguments": {} });
                let _ = sender.send(RuntimeEvent::Request { id: json!(format!("{turn}-{tool}")), method: "item/tool/call".into(), params });
            }
            if hang {
                return;
            }
            if subagent {
                let subagents = json!([{
                    "id": "sub_1", "title": "Read the logs", "agentType": null, "prompt": null, "status": "running",
                    "startedAt": "2026-12-11T10:00:00.000Z", "endedAt": null, "steps": [], "error": null, "background": true
                }]);
                note("turn/subagents/updated", json!({ "threadId": thread, "turnId": turn, "subagents": subagents }));
                return;
            }
            note(
                "item/started",
                json!({ "threadId": thread, "turnId": turn, "item": { "type": "agentMessage", "id": "msg_1", "text": "" } }),
            );
            note("item/agentMessage/delta", json!({ "threadId": thread, "turnId": turn, "itemId": "msg_1", "delta": "hello" }));
            note(
                "item/completed",
                json!({ "threadId": thread, "turnId": turn, "item": { "type": "agentMessage", "id": "msg_1", "text": "hello" } }),
            );
            note("turn/completed", json!({ "threadId": thread, "turn": { "id": turn, "status": "completed" } }));
        });
    }
}

#[async_trait]
impl RuntimeClient for FakeCodex {
    fn provider(&self) -> &str {
        &self.provider
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities { provider: self.provider.clone(), ..Capabilities::default() }
    }
    fn running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }
    fn start(&self) -> Result<(), String> {
        self.running.store(true, Ordering::SeqCst);
        Ok(())
    }
    async fn request(&self, method: &str, params: Value, _timeout: Option<Duration>) -> Result<Value, ClientFailure> {
        lock(&self.requests).push(method.to_string());
        Ok(match method {
            "initialize" => json!({ "userAgent": "fake-codex/0" }),
            "account/read" => json!({ "account": { "type": "chatgpt", "email": "tester@example.test" } }),
            "model/list" => json!({
                "data": [{ "id": "gpt-5.5", "model": "gpt-5.5", "displayName": "GPT-5.5" }],
                "nextCursor": null,
            }),
            "thread/start" => {
                lock(&self.starts).push(params.clone());
                json!({ "thread": { "id": format!("thr_{}", self.threads.fetch_add(1, Ordering::SeqCst) + 1) } })
            }
            "thread/resume" => json!({ "thread": { "id": params["threadId"] } }),
            "turn/start" => {
                let turn = format!("turn_{}", self.turns.fetch_add(1, Ordering::SeqCst) + 1);
                lock(&self.turn_starts).push(params.clone());
                let hang = params.to_string().contains("hang");
                let subagent = params.to_string().contains("fake-subagent-run");
                let text = params.to_string();
                let tools: Vec<String> = text.split("calltool:").skip(1).map(|rest| rest.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect()).collect();
                lock(&self.turn_ids).push((params["threadId"].clone(), turn.clone()));
                self.run_turn(params["threadId"].clone(), turn.clone(), hang, subagent, tools);
                json!({ "turn": { "id": turn, "status": "inProgress" } })
            }
            "turn/interrupt" if self.no_stop.load(Ordering::SeqCst) => return Err(ClientFailure::Rpc { code: 1, message: "no stop".into(), data: None }),
            "turn/interrupt" => {
                let note = json!({ "threadId": params["threadId"], "turn": { "id": params["turnId"], "status": "interrupted" } });
                let (sender, started, turn) = (self.sender.clone(), self.started.clone(), params["turnId"].as_str().unwrap_or_default().to_string());
                // The answer comes now; the turn ends after its `turn/started` (a stop right after `turn/start` arrives first).
                std::thread::spawn(move || {
                    for _ in 0..200 {
                        if lock(&started).contains(&turn) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    let _ = sender.send(RuntimeEvent::Notification { method: "turn/completed".into(), params: note });
                });
                json!({})
            }
            _ => json!({}),
        })
    }
    fn notify(&self, _method: &str, _params: Option<Value>) {}
    fn respond(&self, id: &Value, result: Value) {
        lock(&self.answers).push((id.clone(), result));
    }
    fn respond_error(&self, _id: &Value, _code: i64, _message: &str, _data: Option<Value>) {}
    async fn stop(&self) {
        self.running.store(false, Ordering::SeqCst);
    }
    fn take_events(&self) -> Option<mpsc::UnboundedReceiver<RuntimeEvent>> {
        lock(&self.receiver).take()
    }
}

#[derive(Default)]
struct FakeFactory {
    requests: Arc<Mutex<Vec<String>>>,
    answers: Arc<Mutex<Vec<(Value, Value)>>>,
    no_stop: Arc<AtomicBool>,
    turn_ids: Arc<Mutex<Vec<(Value, String)>>>,
    starts: Arc<Mutex<Vec<Value>>>,
    turn_starts: Arc<Mutex<Vec<Value>>>,
    /// The per-call gate of the context that the provider got.
    gate: Mutex<Option<Arc<dyn codebot_agent_host::providers::ExternalToolGate>>>,
}

impl ClientFactory for FakeFactory {
    fn create(
        &self,
        provider: &str,
        _cli: &CliInfo,
        _request_timeout: Duration,
        context: &dyn ProviderContext,
    ) -> Result<Arc<dyn RuntimeClient>, String> {
        *lock(&self.gate) = context.external_tool_gate();
        let (sender, receiver) = mpsc::unbounded_channel();
        Ok(Arc::new(FakeCodex {
            provider: provider.to_string(),
            sender,
            receiver: Mutex::new(Some(receiver)),
            running: AtomicBool::new(false),
            turns: AtomicU64::new(0),
            threads: AtomicU64::new(0),
            requests: Arc::clone(&self.requests),
            answers: Arc::clone(&self.answers),
            no_stop: Arc::clone(&self.no_stop),
            started: Arc::default(),
            turn_ids: Arc::clone(&self.turn_ids),
            starts: Arc::clone(&self.starts),
            turn_starts: Arc::clone(&self.turn_starts),
        }))
    }
}

/// The engine ports whose owners have not registered their answers yet, with the TypeScript answer of an app with no
/// duplication, profile save, routine, memory hold, channel or MCP server (the names and owners are in
/// `agent-host.md`). An owner's answer makes its line here unneeded.
fn stand_in_ports(host: &Arc<AgentHost>) {
    let ports = host.ports();
    let gates: [(&'static str, &str, Value); 10] = [
        ("drain", "duplication.mayDrain", json!(true)),
        ("drain", "profileSave.mayDrain", json!(true)),
        ("drain", "routines.mayDrain", json!(true)),
        ("drain", "routines.linkedRunForDelivery", Value::Null),
        ("drain", "memory.mayDrain", json!(true)),
        ("drain", "memory.held", Value::Null),
        ("drain", "memory.turnLimit", Value::Null),
        ("drain", "memory.reserveTurn", Value::Null),
        ("drain", "memory.releaseTurn", Value::Null),
        ("threads", "mcpShapes.usableMcpServers", json!([])),
    ];
    for (scope, name, answer) in gates {
        if !ports.answered(scope).iter().any(|known| known == name) {
            ports.answer(scope, name, move |_| Ok(answer.clone()));
        }
    }
    // The drain reads the client of `providers.ensureAgentClient` as an id or `{id, provider}` and passes the id on;
    // the provider port answers the encoded client `{$client, provider, ...}`. Until one of them changes, the drain
    // gets `{id: <encoded client>, provider}` here (see integration-health, RT-WIRE3 2026-12-10).
    let weak = Arc::downgrade(host);
    ports.answer_async("drain", "providers.ensureAgentClient", move |request| {
        let agent = request.arg(0).clone();
        let Some(host) = weak.upgrade() else { return Answer::Now(Err("stopped".into())) };
        Answer::Later(Box::pin(async move {
            let client = host.providers().ensure_agent_client(&agent).await.map_err(|error| error.message())?;
            let provider = provider_for_agent(&agent);
            let encoded = host.ports().encode_client(&client, &provider, false);
            Ok(json!({ "id": encoded, "provider": provider }))
        }))
    });
}



fn open_rows(host: &Arc<AgentHost>) -> Vec<codebot_agent_host::mailbox::queries::EndDelivery> {
    host.mailbox().with(|mailbox| mailbox.access_end_deliveries())
}

async fn wait_for(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !ready() {
        assert!(Instant::now() < deadline, "timeout: {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn interrupts(factory: &FakeFactory) -> usize {
    lock(&factory.requests).iter().filter(|method| *method == "turn/interrupt").count()
}

async fn start_agent(host: &Arc<AgentHost>) {
    send(host, "hello", None, None).await;
    wait_for("the first turn ends", || open_rows(host).is_empty()).await;
}

async fn send(host: &Arc<AgentHost>, text: &str, task: Option<&str>, sender: Option<Value>) {
    let mut input = json!({ "agentId": "agent-1", "text": text });
    if let Some(task) = task {
        input["taskId"] = json!(task);
    }
    let input = codebot_agent_host::delivery::SendMessageInput::from_value(&input);
    host.run(move |host| async move { codebot_agent_host::delivery::send_message(&host, input, sender, None, false).await })
        .await
        .expect("the agent thread runs")
        .expect("the message is accepted");
}


use codebot_agent_host::tools::share::CLOSED_TEXT;
use codebot_core::channels::host::team_api_routes::{agent_routes, app_agents, connect_access_end, follow_project_list};
use codebot_host::api_routes::project_sharing::{ChatRef, ProjectSharing, ProjectSharingBackend, Readable};
use codebot_host::api_routes::{ServiceFailure, RouteServices};
use codebot_host::api_server::LoopbackTeamApi;
use codebot_host::ports::{IdleRemoteScreen, NoBrowser, NoMemberStores, TeamApi};
use codebot_host::service::{HostConfig, HostOptions, HostPorts, HostService};
use codebot_host_admin::access::{AgentAccessStore, ServerAuditStore};
use codebot_host_admin::project_shares::ProjectShareStore;
use codebot_team::auth::TeamRole;
use codebot_team::store::{SharedTeamStore, TeamStore};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const PASSWORD: &str = "correct horse battery";
const AGENT: &str = "agent-1";
const OTHER: &str = "agent-2";
const PEOPLE: [&str; 4] = ["olga", "dana", "ben", "cat"];

type Team = (String, HashMap<&'static str, String>, HashMap<&'static str, String>);

fn team() -> &'static Team {
    static TEAM: std::sync::OnceLock<Team> = std::sync::OnceLock::new();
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

/// The chats of the project: the threads that the test made.
#[derive(Clone, Default)]
struct Tasks(Arc<Mutex<Vec<String>>>);

impl ProjectSharingBackend for Tasks {
    fn chat_refs<'a>(&'a self, _: &'a str) -> codebot_host::ports::BoxFuture<'a, Result<Vec<ChatRef>, ServiceFailure>> {
        let rows: Vec<ChatRef> = lock(&self.0)
            .iter()
            .map(|task| ChatRef { agent_id: AGENT.into(), task_id: task.clone(), title: task.clone(), updated_at: "2026-12-01T10:00:00.000Z".into(), archived: false, origin: "user".into() })
            .collect();
        Box::pin(async move { Ok(rows) })
    }
    fn read_chats<'a>(&'a self, _: &'a str, _: Value, _: Readable) -> codebot_host::ports::BoxFuture<'a, Result<Value, ServiceFailure>> {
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

/// The host service of the app over the real host service of the Team host: the share rule and the person kind.
struct Adapter(Arc<HostService>);

impl codebot_app_services::host::HostService for Adapter {
    fn channel_person_is_remote(&self, person_id: &str) -> bool {
        self.0.channel_person_is_remote(person_id)
    }
    fn sharing_readers_of(&self, agent_id: &str, chat: SharedChat<'_>) -> Vec<String> {
        self.0.sharing_readers_of(agent_id, chat)
    }
    fn sharing_can_read(&self, member_id: &str, agent_id: &str, chat: SharedChat<'_>) -> bool {
        self.0.sharing_can_read(member_id, agent_id, chat)
    }
    fn sharing_can_write(&self, member_id: &str, agent_id: &str, chat: SharedChat<'_>) -> bool {
        self.0.sharing_can_write(member_id, agent_id, chat)
    }
    fn sharing_ready(&self) -> bool {
        self.0.sharing_ready()
    }
    fn sharing_limited_members(&self, agent_id: &str) -> Vec<String> {
        self.0.sharing_limited_members(agent_id)
    }
    fn sharing_limited_person(&self, person_id: &str, agent_id: &str) -> bool {
        self.0.sharing_limited_person(person_id, agent_id)
    }
    fn sharing_add_started(&self, agent_id: &str, member_ids: &[String], task_id: &str) {
        self.0.sharing_add_started(agent_id, member_ids, task_id);
    }
}

use codebot_app_services::host::SharedChat;

#[derive(Clone)]
struct Calls(Arc<Mutex<Vec<Value>>>);

impl codebot_host::api_routes::app_calls::TeamAppCalls for Calls {
    fn call<'a>(&'a self, channel: &'a str, _: Value) -> codebot_host::ports::BoxFuture<'a, Result<Value, ServiceFailure>> {
        let list = lock(&self.0).clone();
        let answer = match channel {
            "projects:list" => Value::Array(list),
            "projects:get" => list.first().cloned().map_or_else(|| json!({}), |project| json!({ "project": project })),
            _ => json!({}),
        };
        Box::pin(async move { Ok(answer) })
    }
    fn has(&self, _: &str) -> bool {
        true
    }
    fn member_projects_root(&self) -> codebot_host::ports::BoxFuture<'_, Option<std::path::PathBuf>> {
        Box::pin(async { None })
    }
    fn project_call<'a>(&'a self, _: &'a str, _: Value, _: Option<String>, _: Option<Value>) -> codebot_host::ports::BoxFuture<'a, Result<Value, ServiceFailure>> {
        Box::pin(async { Ok(json!({})) })
    }
}

struct World {
    api: Arc<LoopbackTeamApi>,
    port: u16,
    tokens: HashMap<&'static str, String>,
    ids: HashMap<&'static str, String>,
    host: Arc<AgentHost>,
    factory: Arc<FakeFactory>,
    sharing: Arc<ProjectSharing>,
    tasks: Tasks,
    calls: Calls,
    changed: Arc<dyn Fn() + Send + Sync>,
    ended: Arc<dyn Fn() + Send + Sync>,
    _folder: tempfile::TempDir,
}

fn project(agents: &[&str], archived: bool) -> Value {
    json!({ "id": "p1", "ownerId": null, "agentIds": agents, "archivedAt": if archived { json!("2026-12-02T10:00:00.000Z") } else { Value::Null } })
}

async fn world() -> World {
    world_with(true, false).await
}

/// `indexed`: the app told its project list. `open`: every member has the chat level of the agent by the agent access.
async fn world_with(indexed: bool, open: bool) -> World {
    let folder = tempfile::tempdir().expect("a folder");
    let (text, tokens, ids) = tokio::task::spawn_blocking(team).await.expect("the team").clone();
    let team_file = folder.path().join("codebot-team-server-v2.json");
    std::fs::write(&team_file, text).expect("write the team file");
    let mut store = TeamStore::open(&team_file);
    store.initialize().expect("initialize");
    if open {
        let server = store.identity().expect("an identity").server_id;
        let file = json!({ "version": 1, "servers": { server: { "revision": 1, "everyone": { AGENT: "chat", OTHER: "chat" }, "roles": [] } } });
        std::fs::write(folder.path().join("codebot-agent-access-v1.json"), file.to_string()).expect("write the access file");
    }
    let store = SharedTeamStore::new(store);
    let api = Arc::new(LoopbackTeamApi::new(store.clone(), Arc::new(IdleRemoteScreen::new("darwin", false, false, None)), Arc::new(NoBrowser), None, None));

    let services = AppServices::not_ready();
    let config = AgentHostConfig {
        user_data: folder.path().join("userData"),
        home: folder.path().join("home"),
        app_version: "0.0.0".into(),
        db: Arc::new(MainDb::new(None)),
        services: services.clone(),
    };
    let host = AgentHost::with_hooks(config, HostHooks { start_on_first_call: true, ..HostHooks::default() });
    stand_in_ports(&host);
    let factory = Arc::new(FakeFactory::default());
    host.providers().set_cli_lookup(Arc::new(FakeLookup));
    host.providers().set_client_factory(factory.clone());
    services.install_agents(host.clone());

    let service = HostService::new(HostConfig {
        store: store.clone(),
        services: services.clone(),
        policy: None,
        ports: HostPorts {
            screen: Arc::new(IdleRemoteScreen::new("darwin", false, false, None)),
            api: api.clone() as Arc<dyn TeamApi>,
            webrtc: None,
            browser: Arc::new(NoBrowser),
            locked: None,
            members: Arc::new(NoMemberStores),
        },
        options: HostOptions { local_development_host: true, ..HostOptions::default() },
        on_status: None,
    });
    api.attach(&service);
    services.install_host(Arc::new(Adapter(Arc::clone(&service))));

    let access = Arc::new(AgentAccessStore::new(folder.path()));
    let tasks = Tasks::default();
    let calls = Calls(Arc::new(Mutex::new(vec![project(&[AGENT], false)])));
    let set_calls = calls.clone();
    let mut registry = codebot_bridge::server::Registry::new();
    codebot_agent_host::register_agent(&mut registry, &host);
    let slot: Arc<Mutex<Option<(Arc<ProjectSharing>, Arc<dyn Fn() + Send + Sync>)>>> = Arc::default();
    let (data, set_tasks, set_host, set_services, set_access, set_store, set_slot, set_service) =
        (folder.path().to_path_buf(), tasks.clone(), host.clone(), services.clone(), Arc::clone(&access), store.clone(), Arc::clone(&slot), Arc::clone(&service));
    api.install_routes(move |routes: &RouteServices| {
        let sharing = ProjectSharing::new(
            Arc::new(ProjectShareStore::new(&data)),
            Arc::clone(&set_access),
            Arc::new(ServerAuditStore::new(&data)),
            set_store.clone(),
            Arc::new(set_tasks),
        );
        if indexed {
            sharing.set_projects(&[project(&[AGENT], false)]);
        }
        routes.set_project_sharing(Arc::clone(&sharing));
        routes.set_chat_agents(agent_routes(set_host.clone(), registry));
        routes.set_agents(app_agents(set_services, Arc::clone(&set_access), set_store, Arc::clone(&sharing), set_host.clone()));
        routes.set_app(Arc::new(set_calls));
        let _ = &set_service;
        *lock(&set_slot) = Some((sharing, routes.access_notifier()));
    });
    let (sharing, changed) = lock(&slot).clone().expect("the routes are installed");
    let ended = connect_access_end(&host, &service, &sharing, &access);
    let port = api.start().await.expect("start").expect("a port");
    World { api, port, tokens, ids, host, factory, sharing, tasks, calls, changed, ended, _folder: folder }
}

impl World {
    async fn http(&self, who: &str, method: &str, target: &str, body: Option<Value>) -> (u16, String) {
        let mut names: Vec<String> = self.api.served_capabilities().into_iter().collect();
        names.extend(["open-providers-v1", "agent-runtime-snapshots", "agent-tasks-v1", "agent-queue-task-v1", "agent-threads-v1"].map(str::to_string));
        names.sort();
        names.dedup();
        let capabilities = names.join(",");
        let mut request = format!(
            "{method} {target} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\nCodeBot-Protocol-Version: 10\r\nCodeBot-App-Version: 1.2.3\r\nCodeBot-Capabilities: {capabilities}\r\nAuthorization: Bearer {}\r\n",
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

    /// The owner's share of the project: `(name, level, chats)` for each member. The route is the real one.
    async fn share(&self, members: &[(&str, &str, Value)]) {
        let (status, body) = self.http("dana", "POST", "/v1/projects/sharing/get", Some(json!({ "input": { "projectId": "p1" } }))).await;
        assert_eq!(status, 200, "{body}");
        let revision = serde_json::from_str::<Value>(&body).expect("JSON")["revision"].as_u64().unwrap_or(0);
        let members: Vec<Value> = members.iter().map(|(name, level, chats)| json!({ "memberId": self.ids[name], "level": level, "chats": chats })).collect();
        let input = json!({ "projectId": "p1", "revision": revision, "everyone": null, "trustFullAccess": true, "members": members });
        let (status, answer) = self.http("dana", "POST", "/v1/projects/sharing/set", Some(json!({ "input": input }))).await;
        assert_eq!(status, 200, "{answer}");
    }

    /// A message of `who` through the route, to the main chat or to a thread.
    async fn say(&self, who: &str, text: &str, task: Option<&str>) -> u16 {
        match task {
            Some(task) => self.http(who, "POST", "/v1/agent-tasks/send", Some(json!({ "agentId": AGENT, "taskId": task, "text": text }))).await.0,
            None => self.http(who, "POST", &format!("/v1/agents/{AGENT}/messages"), Some(json!({ "text": text }))).await.0,
        }
    }

    fn rows(&self) -> Vec<codebot_agent_host::mailbox::queries::EndDelivery> {
        open_rows(&self.host)
    }

    fn of(&self, who: &str) -> Vec<codebot_agent_host::mailbox::queries::EndDelivery> {
        self.rows().into_iter().filter(|row| row.people.contains(&self.ids[who])).collect()
    }

    fn stops(&self) -> usize {
        interrupts(&self.factory)
    }

    async fn thread(&self, name: &str) -> String {
        let name = name.to_string();
        let task = self
            .host
            .run(move |host| async move { codebot_agent_host::threads::tasks::create(&host, AGENT, &name, "user").map(|task| task.task_id) })
            .await
            .expect("the agent thread runs")
            .expect("a thread");
        lock(&self.tasks.0).push(task.clone());
        self.sharing.set_projects(&[project(&[AGENT], false)]);
        task
    }

    /// The owner's app tells a new project list, as the project observer of the app does.
    fn projects_now(&self, list: &[Value]) {
        *lock(&self.calls.0) = list.to_vec();
        follow_project_list(&self.sharing, &self.changed, &self.ended, list);
    }

    async fn ends(&self, what: &str) {
        wait_for(what, || self.stops() >= 1).await;
        wait_for("Ben has no open work", || self.of("ben").is_empty()).await;
    }
}

async fn ready() -> World {
    let world = world().await;
    start_agent(&world.host).await;
    world
}

fn all() -> Value {
    json!({ "all": true, "main": [], "tasks": [] })
}

fn picked(tasks: &[&str]) -> Value {
    json!({ "all": false, "main": [], "tasks": tasks })
}

async fn running_turn_of(world: &World, who: &str) {
    wait_for("the turn runs", || world.of(who).iter().any(|row| row.turn_id.is_some())).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_person_on_another_computer_hears_that_the_message_to_edit_is_gone() {
    let world = ready().await;
    let edit = json!({ "action": "begin", "deliveryId": "gone", "editId": "11111111-1111-4111-8111-111111111111" });
    let (status, body) = world.http("olga", "POST", &format!("/v1/agents/{AGENT}/queue/edit"), Some(edit)).await;
    assert_eq!(status, 409, "{body}");
    assert!(body.contains("Queue edit rejected: This queued message is no longer available."), "{body}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_from_the_chat_level_to_the_view_level_stops_the_turn_of_the_member() {
    let world = ready().await;
    world.share(&[("ben", "chat", all())]).await;
    assert_eq!(world.say("ben", "please hang", None).await, 202);
    running_turn_of(&world, "ben").await;
    assert_eq!(world.say("ben", "and then this", None).await, 202);
    world.share(&[("ben", "view", all())]).await;
    world.ends("the turn of Ben stops").await;
    assert_eq!(world.stops(), 1);
    assert_eq!(world.say("ben", "once more", None).await, 403, "a view member cannot write any more");
    assert_eq!(world.say("olga", "later by the owner", None).await, 202, "the owner still writes");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_thread_that_the_owner_unticks_stops_its_turn_and_only_that_one() {
    let world = ready().await;
    let (one, two) = (world.thread("one").await, world.thread("two").await);
    world.share(&[("ben", "chat", picked(&[&one, &two]))]).await;
    assert_eq!(world.say("ben", "please hang one", Some(&one)).await, 202);
    assert_eq!(world.say("ben", "please hang two", Some(&two)).await, 202);
    wait_for("both turns run", || world.of("ben").iter().filter(|row| row.turn_id.is_some()).count() == 2).await;
    world.share(&[("ben", "chat", picked(&[&two]))]).await;
    wait_for("one stop", || world.stops() == 1).await;
    wait_for("the turn of thread one is gone", || world.of("ben").iter().all(|row| row.task_id.as_deref() != Some(one.as_str()))).await;
    assert!(world.of("ben").iter().any(|row| row.task_id.as_deref() == Some(two.as_str()) && row.turn_id.is_some()), "{:?}", world.rows());
    assert_eq!(world.say("ben", "to the unticked thread", Some(&one)).await, 404);
    assert_eq!(world.say("ben", "to the other thread", Some(&two)).await, 202);
    assert_eq!(world.stops(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deleted_project_and_an_agent_that_leaves_the_project_end_the_access() {
    for how in ["deleted", "moved out"] {
        let world = ready().await;
        world.share(&[("ben", "chat", all())]).await;
        assert_eq!(world.say("ben", "please hang", None).await, 202, "{how}");
        running_turn_of(&world, "ben").await;
        assert_eq!(world.say("ben", "and then this", None).await, 202, "{how}");
        world.projects_now(&if how == "deleted" { Vec::new() } else { vec![project(&[], false)] });
        world.ends(how).await;
        assert_eq!(world.say("ben", "once more", None).await, 404, "{how}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_archived_project_ends_the_writing_of_the_member() {
    let world = ready().await;
    world.share(&[("ben", "chat", all())]).await;
    assert_eq!(world.say("ben", "please hang", None).await, 202);
    running_turn_of(&world, "ben").await;
    world.projects_now(&[project(&[AGENT], true)]);
    let after = world.say("ben", "once more", None).await;
    if after == 202 {
        panic!("a member may still write in an archived project");
    }
    world.ends("the archived project").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_member_who_is_removed_from_the_server_loses_the_running_turn() {
    let world = ready().await;
    world.share(&[("ben", "chat", all())]).await;
    assert_eq!(world.say("ben", "please hang", None).await, 202);
    running_turn_of(&world, "ben").await;
    assert_eq!(world.say("ben", "and then this", None).await, 202);
    let (status, body) = world.http("dana", "DELETE", &format!("/v1/team/members/{}", world.ids["ben"]), None).await;
    assert_eq!(status, 204, "{body}");
    world.ends("the removed member").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_that_the_owner_and_another_member_share_runs_on_when_one_asker_loses_access() {
    let world = ready().await;
    world.share(&[("ben", "chat", all()), ("cat", "chat", all())]).await;
    assert_eq!(world.say("olga", "please hang", None).await, 202);
    running_turn_of(&world, "olga").await;
    assert_eq!(world.say("ben", "from ben", None).await, 202);
    assert_eq!(world.say("cat", "from cat", None).await, 202);
    world.share(&[("ben", "view", all()), ("cat", "chat", all())]).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(world.stops(), 0, "the turn of the owner is never stopped");
    assert!(world.rows().iter().any(|row| row.turn_id.is_some()), "the turn runs on: {:?}", world.rows());
    assert!(!world.of("cat").is_empty(), "the message of Cat stays: {:?}", world.rows());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_limited_member_who_writes_in_a_shared_thread_gets_the_tool_rules_in_that_turn() {
    let world = ready().await;
    let one = world.thread("one").await;
    world.share(&[("ben", "chat", picked(&[&one]))]).await;
    assert_eq!(world.say("ben", "calltool:crm_find calltool:read_agent calltool:list_models calltool:browser_open calltool:browser_snapshot please hang", Some(&one)).await, 202);
    wait_for("five answers", || lock(&world.factory.answers).len() >= 5).await;
    let answers: Vec<(String, bool)> = lock(&world.factory.answers).iter().map(|(id, result)| (id.as_str().unwrap_or_default().to_string(), result.to_string().contains(CLOSED_TEXT))).collect();
    let closed = |tool: &str| answers.iter().find(|(id, _)| id.ends_with(tool)).map(|(_, closed)| *closed);
    assert_eq!(closed("crm_find"), Some(true), "{answers:?}");
    assert_eq!(closed("read_agent"), Some(true), "{answers:?}");
    assert_eq!(closed("list_models"), Some(false), "{answers:?}");
    let owner_browser = |tool: &str| lock(&world.factory.answers).iter().any(|(id, result)| id.as_str().is_some_and(|id| id.ends_with(tool)) && result.to_string().contains(codebot_agent_host::tools::share::OWNER_TOOLS_TEXT));
    assert!(owner_browser("open") && owner_browser("snapshot"), "a limited turn gets the closed browser text: {answers:?}");
    world.share(&[("ben", "view", picked(&[&one]))]).await;
    world.ends("the turn of Ben stops").await;
    let before = lock(&world.factory.answers).len();
    assert_eq!(world.say("olga", "calltool:crm_find please hang", None).await, 202);
    wait_for("the owner's tool answer", || lock(&world.factory.answers).len() > before).await;
    assert!(lock(&world.factory.answers)[before..].iter().all(|(_, result)| !result.to_string().contains(CLOSED_TEXT)), "the owner's turn has no closed tool");
    world.api.stop().await.expect("stop");
}

/// A server with no share: the messages of a plain member stay when a sweep runs before the project list is known.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sweep_before_the_project_list_is_known_ends_no_work() {
    for indexed in [true, false] {
        let world = world_with(indexed, true).await;
        start_agent(&world.host).await;
        let ben = json!({ "id": world.ids["ben"], "name": "Ben" });
        send(&world.host, "please hang", None, Some(ben.clone())).await;
        running_turn_of(&world, "ben").await;
        send(&world.host, "and then this", None, Some(ben)).await;
        assert_eq!(world.of("ben").len(), 2, "{:?}", world.rows());
        (world.ended)();
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!((world.stops(), world.of("ben").len()), (0, 2), "indexed {indexed}: {:?}", world.rows());
    }
}

/// The turn of a removed member has the tool rules until it ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_removed_member_reads_no_chat_through_the_tools() {
    let world = ready().await;
    let one = world.thread("one").await;
    world.share(&[("ben", "chat", picked(&[&one]))]).await;
    let before = (world.sharing.limited_members(AGENT), world.sharing.can_read_chat(&world.ids["ben"], AGENT, &codebot_host_admin::project_shares::Chat::Main));
    assert_eq!(before, (vec![world.ids["ben"].clone()], false));
    let (status, body) = world.http("dana", "DELETE", &format!("/v1/team/members/{}", world.ids["ben"]), None).await;
    assert_eq!(status, 204, "{body}");
    assert!(!world.sharing.can_read_chat(&world.ids["ben"], AGENT, &codebot_host_admin::project_shares::Chat::Main), "a removed member reads the main chat through the tools");
}

/// A stop that fails is tried again later, with no other change of access.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_that_fails_is_tried_again() {
    let world = ready().await;
    world.share(&[("ben", "chat", all())]).await;
    assert_eq!(world.say("ben", "please hang", None).await, 202);
    running_turn_of(&world, "ben").await;
    world.factory.no_stop.store(true, Ordering::SeqCst);
    world.share(&[]).await;
    wait_for("the first stop", || world.stops() >= 1).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    world.factory.no_stop.store(false, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_secs(35)).await;
    assert!(world.of("ben").is_empty(), "{} stops, the turn still runs: {:?}", world.stops(), world.rows());
}

/// A provider that runs the tools of the owner's servers in its own process takes no message of a limited person when
/// the agent has such servers; a message of the owner, and a message to an agent without such servers, go through.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_limited_person_sends_nothing_to_an_agent_with_connected_tools_on_a_provider_without_a_per_call_refusal() {
    let world = ready().await;
    let one = world.thread("one").await;
    world.share(&[("ben", "chat", picked(&[&one]))]).await;
    assert_eq!(world.say("ben", "hello", Some(&one)).await, 202, "no tools: the message goes through");
    wait_for("the turn ends", || world.of("ben").is_empty()).await;
    let config = json!({
        "id": "", "name": "s1", "transport": "stdio", "enabled": true, "command": "c", "args": [], "env": [],
        "envPassthrough": [], "workingDirectory": "", "url": "", "headers": [],
    });
    world
        .host
        .run(move |host| async move { codebot_agent_host::service_parts::mcp::save_mcp_server(&host, &json!({ "config": config })).await })
        .await
        .expect("the agent thread runs")
        .expect("the server is saved");
    codebot_agent_host::service_parts::mcp::set_agent_access(&world.host, Arc::new(|_, _| true));
    let (status, body) = world.http("ben", "POST", "/v1/agent-tasks/send", Some(json!({ "agentId": AGENT, "taskId": one, "text": "hello again" }))).await;
    assert_ne!(status, 202, "{body}");
    assert!(body.contains("connected tools"), "{body}");
    assert!(world.of("ben").is_empty(), "the refused message started no work");
    let (status, body) = world.http("dana", "POST", &format!("/v1/agents/{AGENT}/messages"), Some(json!({ "text": "owner" }))).await;
    assert_eq!(status, 202, "{body}");
}

/// The per-call gate that a provider with its own tool process asks: closed in a turn with a limited asker, also when the
/// limited person joins a running turn; open in a turn of the owner.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_gate_for_tools_that_the_provider_runs_itself_follows_the_askers_of_the_turn() {
    let world = ready().await;
    let one = world.thread("one").await;
    world.share(&[("ben", "chat", picked(&[&one]))]).await;
    let gate = lock(&world.factory.gate).clone().expect("the provider got a gate");
    let last = || lock(&world.factory.turn_ids).last().cloned().expect("a turn");
    assert_eq!(world.say("ben", "please hang", Some(&one)).await, 202);
    running_turn_of(&world, "ben").await;
    let (thread, turn) = last();
    let thread = thread.as_str().unwrap_or_default().to_string();
    assert_eq!(gate.refusal(&thread, &turn).as_deref(), Some(codebot_agent_host::tools::share::OWNER_TOOLS_TEXT), "a turn of a limited person is closed");
    world.share(&[]).await;
    world.ends("the turn of Ben stops").await;
    assert_eq!(world.say("olga", "please hang", None).await, 202);
    wait_for("the owner's turn runs", || !world.of("olga").is_empty()).await;
    let (thread, turn) = last();
    let thread = thread.as_str().unwrap_or_default().to_string();
    assert_eq!(gate.refusal(&thread, &turn), None, "a turn with no limited asker is open");
    world.api.stop().await.expect("stop");
}

/// More ways to a turn with a limited asker on a provider that offers no per-call refusal.
mod later_ways_to_the_connected_tools {
    use super::*;

    async fn connect_tools(world: &World) {
        let config = json!({
            "id": "", "name": "s1", "transport": "stdio", "enabled": true, "command": "c", "args": [], "env": [],
            "envPassthrough": [], "workingDirectory": "", "url": "", "headers": [],
        });
        world
            .host
            .run(move |host| async move { codebot_agent_host::service_parts::mcp::save_mcp_server(&host, &json!({ "config": config })).await })
            .await
            .expect("the agent thread runs")
            .expect("the server is saved");
        codebot_agent_host::service_parts::mcp::set_agent_access(&world.host, Arc::new(|_, _| true));
    }

    /// A message to a busy agent waits in the queue.
    async fn queue_mode(world: &World) {
        world
            .host
            .run(move |host| async move {
                let input = json!({ "agentId": AGENT, "busyMessageMode": "queue" });
                host.store()?.update_agent(input.as_object().expect("an object"), None).map(|_| ())
            })
            .await
            .expect("the agent thread runs")
            .expect("the agent is updated");
    }

    fn turns(world: &World) -> usize {
        lock(&world.factory.turn_ids).len()
    }

    async fn stop_turn(world: &World) {
        let (_, turn) = lock(&world.factory.turn_ids).last().cloned().expect("a turn");
        let (status, body) = world.http("olga", "POST", &format!("/v1/agents/{AGENT}/interrupt"), Some(json!({ "turnId": turn }))).await;
        assert!(status < 300, "{status} {body}");
    }

    /// The message waits; the owner connects a tool; the message runs.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_waiting_message_of_a_limited_person_does_not_run_after_a_tool_is_connected() {
        let world = ready().await;
        queue_mode(&world).await;
        let one = world.thread("one").await;
        world.share(&[("ben", "chat", json!({ "all": false, "main": [AGENT], "tasks": [one] }))]).await;
        assert_eq!(world.say("olga", "please hang", None).await, 202);
        running_turn_of(&world, "olga").await;
        assert_eq!(world.say("ben", "from ben, please hang", None).await, 202);
        let before = turns(&world);
        connect_tools(&world).await;
        eprintln!("ROWS {:?}", world.rows());
        stop_turn(&world).await;
        tokio::time::sleep(Duration::from_secs(3)).await;
        let running = world.of("ben").iter().any(|row| row.turn_id.is_some());
        assert!(!running && turns(&world) == before, "the turn of Ben runs with the connected tools: {:?}", world.rows());
    }

    /// The owner's message waits; the limited person writes another text into it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_limited_person_does_not_put_a_text_into_a_waiting_message_of_the_owner() {
        let world = ready().await;
        queue_mode(&world).await;
        world.share(&[("ben", "chat", json!({ "all": false, "main": [AGENT], "tasks": [] }))]).await;
        connect_tools(&world).await;
        assert_eq!(world.say("olga", "please hang", None).await, 202);
        running_turn_of(&world, "olga").await;
        assert_eq!(world.say("olga", "wait for me", None).await, 202);
        let (_, queue) = world.http("ben", "GET", &format!("/v1/agents/{AGENT}/queue"), None).await;
        let queue: Value = serde_json::from_str(&queue).expect("JSON");
        let waiting = queue["deliveries"].as_array().into_iter().flatten().find(|row| row["text"] == "wait for me").cloned().unwrap_or_else(|| panic!("{queue}"));
        let edit = |action: &str| json!({ "deliveryId": waiting["id"], "editId": "11111111-1111-4111-8111-111111111111", "action": action, "text": "the text of ben, please hang", "keepAttachmentIds": [], "attachmentDraftIds": [] });
        let begin = world.http("ben", "POST", &format!("/v1/agents/{AGENT}/queue/edit"), Some(edit("begin"))).await;
        let save = world.http("ben", "POST", &format!("/v1/agents/{AGENT}/queue/edit"), Some(edit("save"))).await;
        eprintln!("EDIT {begin:?} {save:?}");
        stop_turn(&world).await;
        tokio::time::sleep(Duration::from_secs(3)).await;
        let running = world.of("ben").iter().any(|row| row.turn_id.is_some());
        assert!(!running, "the text of Ben runs with the connected tools: {:?}", world.rows());
    }

    /// Another agent passes the request of the limited person on, with the audience record that the tools write.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_agent_message_with_a_limited_audience_does_not_start_a_turn_with_the_connected_tools() {
        let world = ready().await;
        world.share(&[("ben", "chat", json!({ "all": false, "main": [AGENT], "tasks": [] }))]).await;
        connect_tools(&world).await;
        let before = turns(&world);
        let ben = world.ids["ben"].clone();
        let input = json!({
            "sender": { "kind": "agent", "agentId": "agent-2" }, "recipientAgentIds": [AGENT], "text": "ben asks, please hang",
            "requesterIds": [ben], "audienceIds": [ben]
        });
        let result = world
            .host
            .run(move |host| async move {
                let result = host.mailbox().enqueue(codebot_agent_host::mailbox::ops::EnqueueInput::from_value(&input), codebot_agent_host::mailbox::Io::Spawn).await.map(|_| ()).map_err(|error| format!("{error:?}"));
                host.schedule_drain(AGENT);
                result
            })
            .await
            .expect("the agent thread runs");
        eprintln!("ENQUEUE {result:?}");
        tokio::time::sleep(Duration::from_secs(3)).await;
        let gate = lock(&world.factory.gate).clone().expect("a gate");
        let (thread, turn) = lock(&world.factory.turn_ids).last().cloned().expect("a turn");
        eprintln!("GATE {:?}", gate.refusal(thread.as_str().unwrap_or_default(), &turn));
        assert_eq!(turns(&world), before, "a turn for Ben runs with the connected tools: {:?}", world.rows());
    }

    /// A tool that is connected while the turn of a limited person runs must not reach the turn: the turn stops.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_tool_that_is_connected_while_the_turn_of_a_limited_person_runs_stops_the_turn() {
        let world = ready().await;
        let one = world.thread("one").await;
        world.share(&[("ben", "chat", picked(&[&one]))]).await;
        assert_eq!(world.say("ben", "please hang", Some(&one)).await, 202);
        running_turn_of(&world, "ben").await;
        connect_tools(&world).await;
        wait_for("the turn of Ben stops", || world.stops() >= 1).await;
        wait_for("Ben has no open work", || world.of("ben").is_empty()).await;
    }

    /// The stop of one person keeps failing; another person loses access meanwhile.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stop_that_keeps_failing_does_not_delay_the_access_end_of_another_person() {
        let world = ready().await;
        let (one, two) = (world.thread("one").await, world.thread("two").await);
        world.share(&[("ben", "chat", picked(&[&one])), ("cat", "chat", picked(&[&two]))]).await;
        assert_eq!(world.say("ben", "please hang", Some(&one)).await, 202);
        running_turn_of(&world, "ben").await;
        assert_eq!(world.say("cat", "please hang", Some(&two)).await, 202);
        running_turn_of(&world, "cat").await;
        world.factory.no_stop.store(true, Ordering::SeqCst);
        world.share(&[("cat", "chat", picked(&[&two]))]).await;
        wait_for("three stops of Ben fail", || world.stops() >= 3).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        world.factory.no_stop.store(false, Ordering::SeqCst);
        let started = std::time::Instant::now();
        world.share(&[]).await;
        while !world.of("cat").is_empty() && started.elapsed() < Duration::from_secs(40) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let spent = started.elapsed();
        eprintln!("CAT ENDED AFTER {spent:?}");
        assert!(spent < Duration::from_secs(3), "{spent:?}");
    }

    /// The text of the dialog: "In a turn that this person asks for". A turn that the owner asks for in a chat that the
    /// person only reads is not such a turn.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_turn_of_the_owner_in_a_chat_that_a_limited_person_only_reads_keeps_the_connected_tools() {
        let world = ready().await;
        let one = world.thread("one").await;
        world.share(&[("ben", "view", picked(&[&one]))]).await;
        assert_eq!(world.say("olga", "please hang", Some(&one)).await, 202);
        running_turn_of(&world, "olga").await;
        let gate = lock(&world.factory.gate).clone().expect("a gate");
        let (thread, turn) = lock(&world.factory.turn_ids).last().cloned().expect("a turn");
        assert_eq!(gate.refusal(thread.as_str().unwrap_or_default(), &turn), None);
    }
}

/// A Codex thread that started with the apps of the owner on is replaced at the next start, when the agent is shared with a
/// limited person; and when the share ends, the next start gives the apps back. A running turn is not cut.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_codex_thread_that_started_before_the_share_starts_again_with_the_apps_off_and_back_on() {
    let world = ready().await;
    let apps_off = |starts: &[Value]| starts.last().is_some_and(|start| start.to_string().contains("features.apps"));
    let first = lock(&world.factory.starts).clone();
    assert!(!first.is_empty() && !apps_off(&first), "the first thread has the apps: {first:?}");
    let one = world.thread("one").await;
    assert_eq!(world.say("olga", "the word is purple-elephant", None).await, 202);
    wait_for("the turn ends", || world.rows().is_empty()).await;
    world.share(&[("ben", "chat", picked(&[&one]))]).await;
    assert_eq!(world.say("olga", "hello", None).await, 202);
    wait_for("the turn ends", || world.rows().is_empty()).await;
    let shared = lock(&world.factory.starts).clone();
    assert!(shared.len() > first.len() && apps_off(&shared), "the thread after the share has the apps off: {shared:?}");
    // The new thread gets the earlier chat in its first turn, as after a change of the lock level.
    let turns = lock(&world.factory.turn_starts).clone();
    let (before, after) = (&turns[turns.len() - 2], &turns[turns.len() - 1]);
    assert_ne!(before["threadId"], after["threadId"], "a new thread");
    assert!(after.to_string().contains("purple-elephant"), "the first turn of the new thread has the earlier chat: {after}");
    world.share(&[]).await;
    assert_eq!(world.say("olga", "hello again", None).await, 202);
    wait_for("the turn ends", || world.rows().is_empty()).await;
    let back = lock(&world.factory.starts).clone();
    assert!(back.len() > shared.len() && !apps_off(&back), "the thread after the share ends has the apps again: {back:?}");
    let turns = lock(&world.factory.turn_starts).clone();
    assert!(turns[turns.len() - 1].to_string().contains("purple-elephant"), "the chat is kept when the share ends");
    world.api.stop().await.expect("stop");
}

mod through_a_channel {
    use super::*;
    use codebot_agent_host::channels::apply::{apply, parse_command};

    async fn in_channel(world: &World, people: bool, members: &[&str]) {
        start_agent(&world.host).await;
        let input = codebot_agent_host::delivery::SendMessageInput::from_value(&json!({ "agentId": OTHER, "text": "hello" }));
        world
            .host
            .run(move |host| async move { codebot_agent_host::delivery::send_message(&host, input, None, None, false).await })
            .await
            .expect("the agent thread runs")
            .expect("the message is accepted");
        wait_for("the first turns end", || open_rows(&world.host).is_empty()).await;
        let members: Vec<Value> = members.iter().map(|id| json!({ "agentId": id, "responsibilities": "" })).collect();
        let mut draft = json!({ "name": "Team", "title": "", "instructions": "", "members": members, "leadAgentId": OTHER });
        if people {
            draft["people"] = ["olga", "ben"].iter().map(|who| json!({ "memberId": world.ids[who], "since": "start" })).collect();
        }
        let command = parse_command(&json!({ "type": "save", "operationId": "s1", "channelId": "c1", "draft": draft })).expect("a save");
        let actor = json!({ "kind": "member", "id": world.ids["olga"], "name": "Olga" });
        world.host.run(move |host| async move { apply(&host, command, actor, Vec::new()).await }).await.expect("the agent thread runs").expect("the channel is saved");
    }

    async fn ask(world: &World, who: &str, operation: &str, recipient: Value) -> (u16, String) {
        let body = json!({ "type": "send", "operationId": operation, "channelId": "c1", "text": "please hang", "recipientAgentId": recipient, "replyToMessageId": null, "attachmentDraftIds": [] });
        world.http(who, "POST", "/v1/channels/commands", Some(body)).await
    }

    fn channel_rows(world: &World) -> Vec<codebot_agent_host::mailbox::queries::EndDelivery> {
        world.host.mailbox().with(|mailbox| mailbox.channel_deliveries())
    }

    async fn running(world: &World, before: usize) -> (String, String) {
        wait_for("the channel turn runs", || {
            lock(&world.factory.turn_ids).len() > before && channel_rows(world).iter().any(|row| row.turn_id.is_some())
        })
        .await;
        let (thread, turn) = lock(&world.factory.turn_ids).last().cloned().expect("a turn");
        (thread.as_str().unwrap_or_default().to_string(), turn)
    }

    async fn connect(world: &World) {
        let config = json!({
            "id": "", "name": "s1", "transport": "stdio", "enabled": true, "command": "c", "args": [], "env": [],
            "envPassthrough": [], "workingDirectory": "", "url": "", "headers": [],
        });
        world
            .host
            .run(move |host| async move { codebot_agent_host::service_parts::mcp::save_mcp_server(&host, &json!({ "config": config })).await })
            .await
            .expect("the agent thread runs")
            .expect("the server is saved");
        codebot_agent_host::service_parts::mcp::set_agent_access(&world.host, Arc::new(|_, _| true));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_turn_that_a_limited_person_asks_for_in_a_channel_is_closed_for_the_tools_of_the_owner() {
        for people in [false, true] {
            let world = world_with(true, true).await;
            in_channel(&world, people, &[OTHER]).await;
            let one = world.thread("one").await;
            world.share(&[("ben", "chat", picked(&[&one]))]).await;
            let gate = lock(&world.factory.gate).clone().expect("the provider got a gate");
            let before = lock(&world.factory.turn_ids).len();
            let (status, body) = ask(&world, "ben", "m1", json!(OTHER)).await;
            assert_eq!(status, 200, "{body}");
            let (thread, turn) = running(&world, before).await;
            assert!(gate.refusal(&thread, &turn).is_some(), "people {people}: the turn of Ben in the channel reaches the connected tools");
            world.api.stop().await.expect("stop");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_owner_keeps_the_tools_in_a_channel_with_a_limited_person() {
        let world = world_with(true, true).await;
        in_channel(&world, true, &[OTHER]).await;
        let one = world.thread("one").await;
        world.share(&[("ben", "chat", picked(&[&one]))]).await;
        let gate = lock(&world.factory.gate).clone().expect("the provider got a gate");
        let before = lock(&world.factory.turn_ids).len();
        let (status, body) = ask(&world, "olga", "m1", json!(OTHER)).await;
        assert_eq!(status, 200, "{body}");
        let (thread, turn) = running(&world, before).await;
        assert_eq!(gate.refusal(&thread, &turn), None);
        world.api.stop().await.expect("stop");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_channel_turn_of_a_limited_person_does_not_start_and_does_not_go_on_with_connected_tools() {
        let world = world_with(true, true).await;
        in_channel(&world, true, &[OTHER]).await;
        let one = world.thread("one").await;
        world.share(&[("ben", "chat", picked(&[&one]))]).await;
        let before = lock(&world.factory.turn_ids).len();
        assert_eq!(ask(&world, "ben", "m1", json!(OTHER)).await.0, 200);
        running(&world, before).await;
        let stops = world.stops();
        connect(&world).await;
        wait_for("the running channel turn stops", || world.stops() > stops && channel_rows(&world).is_empty()).await;
        let turns = lock(&world.factory.turn_ids).len();
        let _ = ask(&world, "ben", "m2", json!(OTHER)).await;
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert_eq!(lock(&world.factory.turn_ids).len(), turns, "a new turn of Ben started with the connected tools");
        assert_eq!(ask(&world, "olga", "m3", json!(OTHER)).await.0, 200);
        wait_for("the owner's turn runs", || lock(&world.factory.turn_ids).len() > turns).await;
        world.api.stop().await.expect("stop");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_limited_person_does_not_ask_an_agent_of_which_they_read_only_some_chats() {
        for people in [false, true] {
            let world = world_with(true, true).await;
            in_channel(&world, people, &[AGENT, OTHER]).await;
            let one = world.thread("one").await;
            world.share(&[("ben", "chat", picked(&[&one]))]).await;
            let before = lock(&world.factory.turn_ids).len();
            let (status, body) = ask(&world, "ben", "m1", json!(AGENT)).await;
            assert!(status >= 400 && !body.contains("Channel not found"), "people {people}: {status} {body}");
            assert_eq!(lock(&world.factory.turn_ids).len(), before);
            world.api.stop().await.expect("stop");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_turn_of_a_member_in_a_channel_is_a_turn_of_a_member_for_the_rules_of_members() {
        struct Rules(String);
        impl codebot_agent_host::member_rules::MemberRules for Rules {
            fn member_of_agent(&self, _: &str) -> Option<String> {
                None
            }
            fn member_of_mcp_server(&self, _: &str) -> Option<String> {
                None
            }
            fn is_member(&self, person_id: &str) -> bool {
                person_id == self.0
            }
            fn mcp_server_lists_agent(&self, _: &str, _: &str) -> bool {
                true
            }
            fn claim_agent(&self, _: &str, _: &str) -> Result<(), String> {
                Ok(())
            }
        }
        for (who, stopped) in [("olga", 0), ("ben", 1)] {
            let world = world_with(true, true).await;
            world.host.set_member_rules(Arc::new(Rules(world.ids["ben"].clone())));
            in_channel(&world, true, &[OTHER]).await;
            let before = lock(&world.factory.turn_ids).len();
            assert_eq!(ask(&world, who, "m1", json!(OTHER)).await.0, 200);
            running(&world, before).await;
            let count = world.host.run(|host| async move { codebot_agent_host::people::stop_member_turns(&host).await }).await.expect("the agent thread runs").expect("the turns stop");
            assert_eq!(count, stopped, "{who}");
            world.api.stop().await.expect("stop");
        }
    }
}
