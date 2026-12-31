use async_trait::async_trait;
use codebot_agent_host::store::NewAgentInput;
use codebot_agent_host::host::HostHooks;
use codebot_agent_host::ports::Answer;
use codebot_agent_host::providers::cli::{CliError, CliInfo, CliSource, InstalledFirstChoice};
use codebot_agent_host::providers::client::{ClientFailure, RuntimeClient, RuntimeEvent};
use codebot_agent_host::providers::runtime::{CliLookup, provider_for_agent};
use codebot_agent_host::providers::{BoxFuture, ClientFactory, ProviderContext};
use codebot_agent_host::{AgentHost, AgentHostConfig};
use codebot_app_services::{AppServices, HostService, RemoteRequestInit, RemoteServers, ServiceError};
use codebot_bridge::server::{EventSink, Registry};
use codebot_core::channels::host::team_api_routes::AgentRoutes;
use codebot_db::endpoints::MainDb;
use codebot_host::api_server::LoopbackTeamApi;
use codebot_host::ports::{IdleRemoteScreen, NoBrowser, TeamApi};
use codebot_runtime::agent_client::Capabilities;
use codebot_team::auth::TeamRole;
use codebot_team::store::{SharedTeamStore, TeamStore};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;

const PASSWORD: &str = "correct horse battery";

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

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

struct FakeCodex {
    provider: String,
    sender: mpsc::UnboundedSender<RuntimeEvent>,
    receiver: Mutex<Option<mpsc::UnboundedReceiver<RuntimeEvent>>>,
    running: AtomicBool,
    turns: AtomicU64,
    threads: AtomicU64,
    requests: Arc<Mutex<Vec<String>>>,
    started: Arc<Mutex<Vec<String>>>,
    log: Arc<Log>,
}

#[derive(Default)]
pub struct Log {
    turns: Mutex<Vec<(String, String, String)>>,
    answers: Mutex<Vec<(String, Value)>>,
    next_call: AtomicU64,
}

impl FakeCodex {
    fn run_turn(&self, thread: Value, turn: String, hang: bool, subagent: bool, text: String) {
        let sender = self.sender.clone();
        let started = self.started.clone();
        let log = self.log.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            let note = |method: &str, params: Value| {
                let _ = sender.send(RuntimeEvent::Notification { method: method.into(), params });
            };
            note("turn/started", json!({ "threadId": thread, "turn": { "id": turn } }));
            lock(&started).push(turn.clone());
            if hang {
                return;
            }
            if text.contains("RUN_COMMAND") {
                let process = json!({ "id": "b1", "kind": "local_bash", "title": "Dev server", "command": "npm run dev",
                    "status": "running", "startedAt": "2026-12-25T09:00:00.000Z", "endedAt": null, "exitCode": null,
                    "summary": null, "output": null });
                note("codebot/background-process", json!({ "threadId": thread, "process": process }));
                note("codebot/background-work", json!({ "threadId": thread, "running": true }));
                note("turn/completed", json!({ "threadId": thread, "turn": { "id": turn, "status": "completed" } }));
                return;
            }
            let mut calls: Vec<Value> = Vec::new();
            if let Some(at) = text.find("TOOLCALL ").filter(|_| !text.contains("collaborator input")) {
                let line = text[at + 9..].lines().next().unwrap_or_default();
                calls.push(serde_json::from_str(line).unwrap_or_else(|e| panic!("TOOLCALL not JSON {e}: {text}")));
            }
            if text.contains("send a concise result to") || text.contains("send the result to") {
                let find = |marker: &str| {
                    let at = text.find(marker).expect(marker) + marker.len();
                    text[at..].split('"').next().unwrap_or_default().to_string()
                };
                calls.push(json!({ "tool": "send_message", "arguments": {
                    "recipientAgentIds": [find("recipientAgentIds [\"")],
                    "replyToMessageId": find("replyToMessageId \""),
                    "expectsReply": false,
                    "text": "the answer",
                } }));
            }
            for call in calls {
                let call_id = format!("call-{}", log.next_call.fetch_add(1, Ordering::SeqCst) + 1);
                let _ = sender.send(RuntimeEvent::Request {
                    id: json!(format!("req-{call_id}")),
                    method: "item/tool/call".into(),
                    params: json!({ "threadId": thread, "turnId": turn, "callId": call_id, "namespace": "codebot",
                        "tool": call["tool"], "arguments": call["arguments"] }),
                });
                for _ in 0..500 {
                    if lock(&log.answers).iter().any(|(id, _)| *id == call_id) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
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
            "codebot/subagents/stop" => {
                let thread = lock(&self.log.turns).iter().rev().find(|(_, _, text)| text.contains("RUN_COMMAND")).map(|turn| turn.0.clone()).unwrap_or_default();
                let process = json!({ "id": "b1", "kind": "local_bash", "title": "Dev server", "command": "npm run dev",
                    "status": "stopped", "startedAt": "2026-12-25T09:00:00.000Z", "endedAt": "2026-12-25T09:05:00.000Z",
                    "exitCode": null, "summary": null, "output": null });
                for (method, params) in [
                    ("codebot/background-process", json!({ "threadId": thread, "process": process })),
                    ("codebot/background-work", json!({ "threadId": thread, "running": false })),
                ] {
                    let _ = self.sender.send(RuntimeEvent::Notification { method: method.into(), params });
                }
                json!({})
            }
            "initialize" => json!({ "userAgent": "fake-codex/0" }),
            "account/read" => json!({ "account": { "type": "chatgpt", "email": "tester@example.test" } }),
            "model/list" => json!({
                "data": [{ "id": "gpt-5.5", "model": "gpt-5.5", "displayName": "GPT-5.5" }],
                "nextCursor": null,
            }),
            "thread/start" => json!({ "thread": { "id": format!("thr_{}", self.threads.fetch_add(1, Ordering::SeqCst) + 1) } }),
            "thread/resume" => json!({ "thread": { "id": params["threadId"] } }),
            "turn/start" => {
                let turn = format!("turn_{}", self.turns.fetch_add(1, Ordering::SeqCst) + 1);
                let hang = false;
                let subagent = false;
                let text = params["input"]
                    .as_array()
                    .map(|items| items.iter().filter_map(|item| item["text"].as_str()).collect::<Vec<_>>().join("\n"))
                    .unwrap_or_default();
                lock(&self.log.turns).push((params["threadId"].as_str().unwrap_or_default().into(), turn.clone(), text.clone()));
                self.run_turn(params["threadId"].clone(), turn.clone(), hang, subagent, text);
                json!({ "turn": { "id": turn, "status": "inProgress" } })
            }
            "turn/interrupt" => {
                let note = json!({ "threadId": params["threadId"], "turn": { "id": params["turnId"], "status": "interrupted" } });
                let (sender, started, turn) = (self.sender.clone(), self.started.clone(), params["turnId"].as_str().unwrap_or_default().to_string());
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
        let call_id = id.as_str().unwrap_or_default().trim_start_matches("req-").to_string();
        lock(&self.log.answers).push((call_id, result));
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
    log: Arc<Log>,
}

impl ClientFactory for FakeFactory {
    fn create(
        &self,
        provider: &str,
        _cli: &CliInfo,
        _request_timeout: Duration,
        _context: &dyn ProviderContext,
    ) -> Result<Arc<dyn RuntimeClient>, String> {
        let (sender, receiver) = mpsc::unbounded_channel();
        Ok(Arc::new(FakeCodex {
            provider: provider.to_string(),
            sender,
            receiver: Mutex::new(Some(receiver)),
            running: AtomicBool::new(false),
            turns: AtomicU64::new(0),
            requests: Arc::clone(&self.requests),
            started: Arc::default(),
            threads: AtomicU64::new(0),
            log: self.log.clone(),
        }))
    }
}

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


#[derive(Clone)]
struct Link {
    name: &'static str,
    role: &'static str,
    port: u16,
    token: String,
    capabilities: String,
    online: bool,
    capable: bool,
    /// The capabilities of this computer are still being read.
    checking: bool,
}

#[derive(Default)]
struct Network(Mutex<HashMap<String, Link>>);

struct Servers {
    own: String,
    network: Arc<Network>,
}

impl Servers {
    fn link(&self, server_id: &str) -> Result<Link, ServiceError> {
        lock(&self.network.0)
            .get(server_id)
            .filter(|link| link.online)
            .cloned()
            .ok_or_else(|| ServiceError::new("offline"))
    }
}

async fn http(link: &Link, token: &str, method: &str, target: &str, kind: &str, body: Vec<u8>) -> (u16, Vec<u8>) {
    let mut head = format!(
        "{method} {target} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\nCodeBot-Protocol-Version: 10\r\nCodeBot-App-Version: 1.2.3\r\nCodeBot-Capabilities: {}\r\nAuthorization: Bearer {token}\r\n",
        link.port, link.capabilities
    );
    if !body.is_empty() {
        head.push_str(&format!("Content-Type: {kind}\r\nContent-Length: {}\r\n", body.len()));
    }
    head.push_str("\r\n");
    let mut stream = TcpStream::connect(("127.0.0.1", link.port)).await.expect("connect");
    stream.write_all(head.as_bytes()).await.expect("write");
    stream.write_all(&body).await.expect("write body");
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.expect("read");
    let at = raw.windows(4).position(|window| window == b"\r\n\r\n").expect("a head");
    let head = String::from_utf8_lossy(&raw[..at]).to_string();
    let status = head.split(' ').nth(1).and_then(|code| code.parse().ok()).expect("a status");
    let mut body = raw[at + 4..].to_vec();
    if head.to_ascii_lowercase().contains("transfer-encoding: chunked") {
        let mut plain = Vec::new();
        let mut rest = body.as_slice();
        while let Some(end) = rest.windows(2).position(|window| window == b"\r\n") {
            let size = usize::from_str_radix(String::from_utf8_lossy(&rest[..end]).trim(), 16).unwrap_or(0);
            if size == 0 {
                break;
            }
            plain.extend_from_slice(&rest[end + 2..end + 2 + size]);
            rest = &rest[end + 4 + size..];
        }
        body = plain;
    }
    (status, body)
}

fn answered(status: u16, body: &[u8]) -> Result<Value, ServiceError> {
    let value: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    if (200..300).contains(&status) {
        Ok(value)
    } else {
        Err(ServiceError::new(value["error"].as_str().unwrap_or("request failed").to_string()))
    }
}

#[async_trait]
impl RemoteServers for Servers {
    async fn list(&self) -> Vec<Value> {
        lock(&self.network.0)
            .iter()
            .map(|(id, link)| {
                json!({ "id": id, "name": link.name, "kind": "remote", "role": link.role, "apiUrl": null,
                    "state": if link.online { "online" } else { "offline" }, "thisComputer": *id == self.own,
                    "capabilitiesPending": link.checking })
            })
            .collect()
    }
    async fn active_server_id(&self) -> String {
        "local".into()
    }
    async fn supports_capability(&self, server_id: &str, _capability: &str) -> bool {
        self.link(server_id).is_ok_and(|link| link.capable)
    }
    async fn request(&self, server_id: &str, path: &str, init: RemoteRequestInit) -> Result<Value, ServiceError> {
        let link = self.link(server_id)?;
        let method = init.method.unwrap_or_else(|| "GET".into());
        // The request and the answer pass the wire tables, as between two real computers (WebRTC).
        let sent = codebot_servers::wire_body(&method, path, init.body.as_ref(), &Default::default())
            .map_err(|error| ServiceError::new(error.to_string()))?;
        let body = if method == "GET" { Vec::new() } else { sent.to_string().into_bytes() };
        let (status, answer) = http(&link, &link.token, &method, path, "application/json", body).await;
        let answer = answered(status, &answer)?;
        match codebot_team::side::team_side_route_codec(path) {
            Some(side) => side
                .response(path, status, &answer, &Default::default())
                .map_err(|error| ServiceError::new(error.0)),
            None => Ok(answer),
        }
    }
    async fn upload_attachment(
        &self,
        name: &str,
        mime_type: &str,
        bytes: Vec<u8>,
        server_id: &str,
        _request_id: Option<&str>,
    ) -> Result<Value, ServiceError> {
        let link = self.link(server_id)?;
        let target = format!("/v1/attachments?name={}&mime={mime_type}", name.replace(' ', "%20"));
        let (status, answer) = http(&link, &link.token, "POST", &target, "application/octet-stream", bytes).await;
        answered(status, &answer)
    }
    async fn download_attachment(&self, attachment_id: &str, server_id: &str, _options: Value) -> Result<Value, ServiceError> {
        use base64::Engine;
        let link = self.link(server_id)?;
        let (status, bytes) =
            http(&link, &link.token, "GET", &format!("/v1/attachments/{attachment_id}"), "", Vec::new()).await;
        if status != 200 {
            return Err(ServiceError::new("no file"));
        }
        Ok(json!({ "bytes": base64::engine::general_purpose::STANDARD.encode(bytes), "name": "file", "mimeType": "text/plain" }))
    }
}

struct HostAgents(Arc<AgentHost>);

#[async_trait]
impl codebot_host::api_routes::agent_view::TeamAgents for HostAgents {
    async fn list_agents(&self) -> Vec<Value> {
        codebot_agent_host::lifecycle::list_agents_value(&self.0).ok().and_then(|value| value.as_array().cloned()).unwrap_or_default()
    }
    fn has_access(&self) -> bool {
        false
    }
    fn level(&self, _member_id: &str, _role: &str, _agent_id: &str) -> String {
        "manage".into()
    }
}

struct Account(Option<String>);

#[async_trait]
impl HostService for Account {
    async fn peer_account_host_id(&self) -> Option<String> {
        self.0.clone()
    }
}

struct Computer {
    host: Arc<AgentHost>,
    registry: Registry,
    api: Arc<LoopbackTeamApi>,
    factory: Arc<FakeFactory>,
    agent: String,
}

struct Seat {
    id: &'static str,
    name: &'static str,
    folder: PathBuf,
    tokens: HashMap<&'static str, String>,
    network: Arc<Network>,
}

impl Seat {
    async fn new(root: &Path, id: &'static str, name: &'static str, network: &Arc<Network>) -> Self {
        let folder = root.join(id);
        std::fs::create_dir_all(folder.join("userData")).expect("a folder");
        let team_file = folder.join("team.json");
        let tokens = tokio::task::spawn_blocking(move || {
            let mut store = TeamStore::open(&team_file);
            store.initialize().expect("initialize");
            store.configure("Test Server", "owner", PASSWORD).expect("configure");
            for (name, role) in [("member", TeamRole::Member), ("admin", TeamRole::Admin)] {
                let invite = store.create_invite(role, None, false).expect("an invitation");
                store.accept_invite(&invite.token, name, PASSWORD).expect("the person joins");
            }
            ["owner", "member", "admin"]
                .into_iter()
                .map(|name| (name, store.login(name, PASSWORD).expect("sign in").session_token))
                .collect::<HashMap<_, _>>()
        })
        .await
        .expect("the team");
        Self { id, name, folder, tokens, network: Arc::clone(network) }
    }

    async fn start(&self, agent_name: &str) -> Computer {
        let services = AppServices::not_ready();
        services.install_host(Arc::new(Account(Some(self.id.to_string()))));
        services.install_servers(Arc::new(Servers { own: self.id.to_string(), network: Arc::clone(&self.network) }));
        let config = AgentHostConfig {
            user_data: self.folder.join("userData"),
            home: self.folder.join("home"),
            app_version: "0.0.0".into(),
            db: Arc::new(MainDb::new(None)),
            services,
        };
        let host = AgentHost::with_hooks(config, HostHooks { start_on_first_call: true, ..HostHooks::default() });
        stand_in_ports(&host);
        let factory = Arc::new(FakeFactory::default());
        host.providers().set_cli_lookup(Arc::new(FakeLookup));
        host.providers().set_client_factory(factory.clone());
        let mut registry = Registry::new();
        codebot_agent_host::register(&mut registry, &host);
        local(&registry, "agent:list", Value::Null).await.expect("the service starts");
        let listed = local(&registry, "agent:list", Value::Null).await.expect("agents");
        let existing = listed
            .as_array()
            .into_iter()
            .flatten()
            .find(|agent| agent["name"] == agent_name)
            .and_then(|agent| agent["id"].as_str())
            .map(str::to_string);
        let agent = match existing {
            Some(id) => id,
            None => {
                let input = NewAgentInput {
                    name: agent_name.to_string(),
                    description: "Keeps the books".into(),
                    avatar_seed: json!("seed-1"),
                    avatar_hue: Some(Value::Null),
                    avatar_color: None,
                    project_id: None,
                };
                let made = host
                    .run(move |host| async move { host.store()?.create_agent(&input, None).await })
                    .await
                    .expect("runs")
                    .expect("created");
                made["id"].as_str().expect("an id").to_string()
            }
        };
        let api = Arc::new(LoopbackTeamApi::new(
            SharedTeamStore::new({
                let mut store = TeamStore::open(&self.folder.join("team.json"));
                store.initialize().expect("initialize");
                store
            }),
            Arc::new(IdleRemoteScreen::new("darwin", false, false, None)),
            Arc::new(NoBrowser),
            Some("1.2.3".into()),
            None,
        ));
        let (routes_host, routes_registry) = (host.clone(), registry.clone());
        api.install_routes(move |routes| {
            routes.set_chat_agents(Arc::new(AgentRoutes::new(routes_host.clone(), routes_registry)));
            routes.set_agents(Arc::new(HostAgents(routes_host)));
        });
        let port = api.start().await.expect("start").expect("a port");
        let capabilities = api.served_capabilities().into_iter().collect::<Vec<_>>().join(",");
        lock(&self.network.0).insert(
            self.id.to_string(),
            Link { name: self.name, role: "owner", port, token: self.tokens["owner"].clone(), capabilities, online: true, capable: true, checking: false },
        );
        Computer { host, registry, api, factory, agent }
    }

    fn set(&self, change: impl FnOnce(&mut Link)) {
        change(lock(&self.network.0).get_mut(self.id).expect("a computer"));
    }

    fn link(&self) -> Link {
        lock(&self.network.0)[self.id].clone()
    }

    async fn call(&self, who: &str, method: &str, target: &str, body: Option<Value>) -> (u16, Value) {
        let body = body.map(|body| body.to_string().into_bytes()).unwrap_or_default();
        let (status, answer) = http(&self.link(), &self.tokens[who], method, target, "application/json", body).await;
        (status, serde_json::from_slice(&answer).unwrap_or(Value::Null))
    }
}

async fn local(registry: &Registry, method: &str, payload: Value) -> Result<Value, String> {
    let mut params = json!({ "serverId": "local" });
    if !payload.is_null() {
        params["payload"] = payload;
    }
    registry.call_in_process(method, params, EventSink::channel(64).0).await.map_err(|error| error.message)
}

impl Computer {
    async fn stop(self) {
        self.host.set_stopping(true);
        self.api.stop().await.expect("stop");
    }

    fn turns(&self, needle: &str) -> Vec<String> {
        lock(&self.factory.log.turns).iter().filter(|(_, _, text)| text.contains(needle)).map(|(_, _, text)| text.clone()).collect()
    }

    async fn idle(&self) {
        let deadline = Instant::now() + Duration::from_secs(40);
        let mut quiet = 0;
        while quiet < 6 {
            let shown = self.conversation().await;
            let busy = !shown["activeTurnId"].is_null()
                || shown["messages"].as_array().into_iter().flatten().any(|message| {
                    matches!(message["delivery"]["status"].as_str(), Some("queued" | "starting" | "running"))
                });
            quiet = if busy { 0 } else { quiet + 1 };
            assert!(Instant::now() < deadline, "never idle: {shown}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn tool(&self, tool: &str, arguments: Value) -> (bool, String) {
        self.idle().await;
        let before = lock(&self.factory.log.answers).len();
        let text = format!("TOOLCALL {}", json!({ "tool": tool, "arguments": arguments }));
        local(&self.registry, "agent:send-message", json!({ "agentId": self.agent, "text": text })).await.expect("queued");
        let deadline = Instant::now() + Duration::from_secs(40);
        while lock(&self.factory.log.answers).len() <= before {
            if Instant::now() > deadline {
                panic!("no answer to {tool} {arguments}: {} {:?}", self.conversation().await, lock(&self.factory.log.turns));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let answer = lock(&self.factory.log.answers)[before].1.clone();
        let text = answer["contentItems"][0]["text"].as_str().unwrap_or_default().to_string();
        (answer["success"] == true, text)
    }

    async fn conversation(&self) -> Value {
        local(&self.registry, "agent:read-conversation", json!(self.agent)).await.expect("conversation")
    }
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(40);
    while !done() {
        assert!(Instant::now() < deadline, "timeout: {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn settle() {
    tokio::time::sleep(Duration::from_millis(1500)).await;
}

struct Pair {
    _root: tempfile::TempDir,
    a: Seat,
    b: Seat,
}

async fn pair() -> (Pair, Computer, Computer) {
    let root = tempfile::tempdir().expect("a folder");
    let network = Arc::new(Network::default());
    let a = Seat::new(root.path(), "host-a", "Laptop", &network).await;
    let b = Seat::new(root.path(), "host-b", "Desk", &network).await;
    let first = a.start("Ada").await;
    let second = b.start("Bela").await;
    (Pair { _root: root, a, b }, first, second)
}

fn address(computer: &Computer, seat: &Seat) -> String {
    format!("{}@{}", computer.agent, seat.id)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_agent_lists_and_messages_an_agent_of_another_server_and_gets_the_reply() {
    let (pair, a, b) = pair().await;
    let (ok, listed) = a.tool("list_agents", json!({})).await;
    assert!(ok, "{listed}");
    let listed: Value = serde_json::from_str(&listed).expect("JSON");
    assert!(listed["otherServersNote"].as_str().is_some_and(|note| note.contains("send_message")), "{listed}");
    assert_eq!(listed["otherServers"][0]["server"], "Desk", "{listed}");
    assert_eq!(listed["otherServers"][0]["status"], "online", "{listed}");
    assert_eq!(listed["otherServers"][0]["agents"][0]["id"], address(&b, &pair.b), "{listed}");

    let file = pair.a.folder.join("notes.txt");
    std::fs::write(&file, "numbers").expect("a file");
    let (ok, receipt) = a
        .tool("send_message", json!({ "recipientAgentIds": [address(&b, &pair.b)], "text": "please add these", "paths": [file.display().to_string()] }))
        .await;
    assert!(ok, "{receipt}");
    until("B gets the request", || !b.turns("please add these").is_empty()).await;
    let framed = b.turns("please add these").remove(0);
    assert!(framed.contains("Ada on the server Laptop"), "{framed}");
    assert!(framed.contains(&address(&a, &pair.a)), "{framed}");
    assert!(framed.contains("notes.txt"), "{framed}");
    assert!(!framed.contains(&pair.a.folder.display().to_string()), "{framed}");
    until("A gets the reply", || !a.turns("the answer").is_empty()).await;
    let reply = a.turns("the answer").remove(0);
    assert!(reply.contains("Bela on the server Desk"), "{reply}");
    settle().await;
    assert_eq!(a.turns("the answer").len(), 1);
    assert_eq!(b.turns("please add these").len(), 1);

    let shown = a.conversation().await;
    let exchanges: Vec<&Value> = shown["messages"].as_array().expect("messages").iter().filter(|message| message["exchange"].is_object()).collect();
    assert!(exchanges.iter().any(|message| message["exchange"]["direction"] == "outgoing" && message["exchange"]["peers"][0]["server"] == "Desk"), "{shown}");
    assert!(exchanges.iter().any(|message| message["exchange"]["direction"] == "incoming" && message["exchange"]["peers"][0]["server"] == "Desk"), "{shown}");
    let seen = b.conversation().await;
    assert!(seen["messages"].as_array().expect("messages").iter().any(|message| message["exchange"]["peers"][0]["name"] == "Ada"), "{seen}");

    let mentions = local(&a.registry, "agent:list-peer-agents", Value::Null).await.expect("mention list");
    assert_eq!(mentions["agents"][0]["id"], address(&b, &pair.b), "{mentions}");
    assert_eq!(mentions["agents"][0]["server"], "Desk", "{mentions}");
    assert_eq!(mentions["agents"][0]["online"], true, "{mentions}");
    let params = json!({ "serverId": pair.b.id });
    let there = a.registry.call_in_process("agent:list-peer-agents", params, EventSink::channel(64).0).await;
    let there = there.map_err(|error| error.message).expect("the list of the other server");
    assert_eq!(there["agents"][0]["id"], address(&a, &pair.a), "{there}");
    a.idle().await;
    let tag = format!("@[Bela](agent+uri:{}) knows the tagged numbers", address(&b, &pair.b).replace('@', "%40"));
    local(&a.registry, "agent:send-message", json!({ "agentId": a.agent, "text": tag })).await.expect("queued");
    until("A gets the tag note", || !a.turns("tagged numbers").is_empty()).await;
    let noted = a.turns("tagged numbers").remove(0);
    assert!(noted.contains(&format!("Bela on the server Desk ({})", address(&b, &pair.b))), "{noted}");
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_empty_list_of_another_server_says_why() {
    let (pair, a, b) = pair().await;
    let other = |listed: &str| serde_json::from_str::<Value>(listed).expect("JSON")["otherServers"][0].clone();

    pair.b.set(|link| {
        link.capable = false;
        link.checking = true;
    });
    let (_, listed) = a.tool("list_agents", json!({})).await;
    let status = other(&listed)["status"].as_str().expect("a status").to_string();
    assert!(status.contains("not known yet"), "{status}");

    pair.b.set(|link| {
        link.capable = true;
        link.checking = false;
        link.token = "refused".into();
    });
    let (_, listed) = a.tool("list_agents", json!({})).await;
    let server = other(&listed);
    let status = server["status"].as_str().expect("a status");
    assert!(status.starts_with("connected, but its list of agents could not be read: "), "{server}");
    assert_eq!(server["agents"], json!([]), "{server}");
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_message_to_an_offline_server_waits_survives_restarts_and_arrives_once() {
    let (pair, a, b) = pair().await;
    let to = address(&b, &pair.b);
    a.tool("list_agents", json!({})).await;
    pair.b.set(|link| link.online = false);
    b.stop().await;
    let (ok, listed) = a.tool("list_agents", json!({})).await;
    assert!(ok && listed.contains("offline") && listed.contains(&to), "{listed}");
    let (ok, receipt) = a.tool("send_message", json!({ "recipientAgentIds": [to], "text": "for later" })).await;
    assert!(ok && receipt.contains("Waits for Desk"), "{receipt}");

    a.stop().await;
    let a = pair.a.start("Ada").await;
    settle().await;
    let b = pair.b.start("Bela").await;
    until("B gets the waiting message", || !b.turns("for later").is_empty()).await;
    until("A gets the reply", || !a.turns("the answer").is_empty()).await;
    settle().await;
    b.stop().await;
    let b = pair.b.start("Bela").await;
    tokio::time::sleep(Duration::from_secs(7)).await;
    assert!(b.turns("for later").is_empty(), "delivered again after a restart");
    assert_eq!(a.turns("the answer").len(), 1);
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_reply_arrives_when_the_receiver_cannot_connect_back_and_a_waiting_message_can_be_cancelled() {
    let (pair, a, b) = pair().await;
    let to = address(&b, &pair.b);
    a.tool("list_agents", json!({})).await;
    pair.a.set(|link| link.online = false);
    let (ok, receipt) = a.tool("send_message", json!({ "recipientAgentIds": [to], "text": "one way link" })).await;
    assert!(ok, "{receipt}");
    until("B gets it", || !b.turns("one way link").is_empty()).await;
    until("A fetches the reply", || !a.turns("the answer").is_empty()).await;
    settle().await;
    assert_eq!(a.turns("the answer").len(), 1);

    pair.b.set(|link| link.online = false);
    let (ok, receipt) = a.tool("send_message", json!({ "recipientAgentIds": [to], "text": "never mind" })).await;
    assert!(ok, "{receipt}");
    let receipt: Value = serde_json::from_str(&receipt).expect("JSON");
    local(&a.registry, "agent:cancel-queued-message", json!({ "agentId": to, "deliveryId": receipt["deliveries"][0]["id"] }))
        .await
        .expect("cancelled");
    pair.b.set(|link| link.online = true);
    a.host.peers().wake();
    tokio::time::sleep(Duration::from_secs(7)).await;
    assert!(b.turns("never mind").is_empty(), "a cancelled message arrived");
    a.stop().await;
    b.stop().await;
}

fn wire(a: &Computer, b: &Computer, id: &str, text: &str, hop: u64) -> Value {
    json!({ "hostId": "host-a", "message": { "id": id, "senderAgentId": a.agent, "senderName": "Ada",
        "recipientAgentId": b.agent, "text": text, "replyToMessageId": null, "expectsReply": false, "hop": hop, "attachmentDraftIds": [] } })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_the_owner_of_an_own_server_is_accepted_once_within_the_limits() {
    let (pair, a, b) = pair().await;
    let post = "/v1/peer/messages";
    for (method, path) in [("GET", "/v1/peer/agents"), ("GET", "/v1/peer/outbox"), ("POST", post), ("POST", "/v1/peer/ack")] {
        assert!(!codebot_host::guest_door::open_route(method, path), "a guest reaches {path}");
    }
    for who in ["member", "admin"] {
        for (method, path, body) in [
            ("GET", "/v1/peer/agents", None),
            ("GET", "/v1/peer/outbox?hostId=host-a", None),
            ("POST", post, Some(wire(&a, &b, "m-role", "refused role", 1))),
            ("POST", "/v1/peer/ack", Some(json!({ "hostId": "host-a", "results": [] }))),
            ("POST", "/v1/admin/host/peer-messages/update", Some(json!({ "enabled": false }))),
        ] {
            let (status, answer) = pair.b.call(who, method, path, body).await;
            assert_eq!(status, 403, "{who} {path}: {answer}");
        }
    }
    let mut changed = wire(&a, &b, "m-host", "changed server", 1);
    for host in ["host-x", "host-b"] {
        changed["hostId"] = json!(host);
        let (status, answer) = pair.b.call("owner", "POST", post, Some(changed.clone())).await;
        assert_eq!((status, &answer["reason"]), (200, &json!("unknownServer")), "{answer}");
    }
    let stranger = Link { role: "member", ..pair.a.link() };
    lock(&pair.b.network.0).insert("host-x".into(), stranger);
    changed["hostId"] = json!("host-x");
    let (_, answer) = pair.b.call("owner", "POST", post, Some(changed)).await;
    assert_eq!(answer["reason"], "unknownServer", "a joined server of another person: {answer}");

    let message = wire(&a, &b, "m-once", "only once", 1);
    for _ in 0..3 {
        let (status, answer) = pair.b.call("owner", "POST", post, Some(message.clone())).await;
        assert_eq!((status, &answer["status"]), (200, &json!("accepted")), "{answer}");
    }
    until("B gets it", || !b.turns("only once").is_empty()).await;
    settle().await;
    assert_eq!(b.turns("only once").len(), 1);

    let full = "CREATE TRIGGER full_disk BEFORE INSERT ON projection_mailbox_messages WHEN NEW.text = 'try again' BEGIN SELECT RAISE(ABORT, 'disk full'); END";
    b.host.with_db(|db| db.connection().execute_batch(full)).expect("the database").expect("a full disk");
    let (_, answer) = pair.b.call("owner", "POST", post, Some(wire(&a, &b, "m-again", "try again", 1))).await;
    assert_eq!(answer["reason"], "rateLimit", "the sender keeps the message: {answer}");
    b.host.with_db(|db| db.connection().execute_batch("DROP TRIGGER full_disk")).expect("the database").expect("space again");
    for _ in 0..2 {
        let (_, answer) = pair.b.call("owner", "POST", post, Some(wire(&a, &b, "m-again", "try again", 1))).await;
        assert_eq!(answer["status"], "accepted", "{answer}");
    }
    until("B gets the second try", || !b.turns("try again").is_empty()).await;
    settle().await;
    assert_eq!(b.turns("try again").len(), 1);

    let (_, answer) = pair.b.call("owner", "POST", post, Some(wire(&a, &b, "m-hop", "too far", 17))).await;
    assert_eq!(answer["reason"], "hopLimit", "{answer}");
    let mut limited = 0;
    for index in 0..61 {
        let (_, answer) = pair.b.call("owner", "POST", post, Some(wire(&a, &b, &format!("m-{index}"), "many", 1))).await;
        if answer["reason"] == "rateLimit" {
            limited += 1;
        }
    }
    assert_eq!(limited, 3, "60 an hour for one sender, the first ones included");
    assert!(b.turns("changed server").is_empty() && b.turns("too far").is_empty() && b.turns("refused role").is_empty());
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_switch_and_an_older_version_on_each_side_refuse_with_a_clear_text() {
    let (pair, a, b) = pair().await;
    let to = address(&b, &pair.b);
    a.tool("list_agents", json!({})).await;
    local(&b.registry, "agent:set-peer-messages", json!({ "enabled": false })).await.expect("off");
    let (_, answer) = pair.b.call("owner", "POST", "/v1/peer/messages", Some(wire(&a, &b, "m-off", "while off", 1))).await;
    assert_eq!(answer["reason"], "off", "{answer}");
    let (_, listed) = pair.b.call("owner", "GET", "/v1/peer/agents", None).await;
    assert_eq!(listed, json!({ "enabled": false, "agents": [] }));
    let (ok, receipt) = a.tool("send_message", json!({ "recipientAgentIds": [to], "text": "to a closed door" })).await;
    assert!(ok, "{receipt}");
    until("A is told", || !a.turns("was not delivered").is_empty()).await;
    assert!(b.turns("to a closed door").is_empty());
    // The note names the other server, so the chat can label it.
    let shown = a.conversation().await;
    assert!(
        shown["messages"].as_array().expect("messages").iter().any(|message| message["exchange"]["direction"] == "incoming" && message["exchange"]["peers"][0]["server"] == "Desk"),
        "{shown}"
    );

    local(&b.registry, "agent:set-peer-messages", json!({ "enabled": true })).await.expect("on");
    pair.b.set(|link| link.capable = false);
    let (ok, refused) = a.tool("send_message", json!({ "recipientAgentIds": [to], "text": "to an old one" })).await;
    assert!(!ok && refused.contains("Desk needs a newer version"), "{refused}");
    let (_, listed) = a.tool("list_agents", json!({})).await;
    assert!(listed.contains("Desk needs a newer version"), "{listed}");

    let old = Link { capabilities: "queue-edit-v1".into(), ..pair.b.link() };
    let token = pair.b.tokens["owner"].clone();
    let (status, answer) = http(&old, &token, "GET", "/v1/peer/agents", "", Vec::new()).await;
    assert_eq!(status, 400, "{}", String::from_utf8_lossy(&answer));
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn messages_between_servers_stop_at_the_loop_limit() {
    let (pair, a, b) = pair().await;
    let (_, answer) = pair.a.call("owner", "POST", "/v1/peer/messages", Some(json!({ "hostId": "host-b", "message": {
        "id": "m-loop", "senderAgentId": b.agent, "senderName": "Bela", "recipientAgentId": a.agent,
        "text": format!("TOOLCALL-free {}", 16), "replyToMessageId": null, "expectsReply": true, "hop": 16, "attachmentDraftIds": [] } }))).await;
    assert_eq!(answer["status"], "accepted", "{answer}");
    until("A tries to answer", || !lock(&a.factory.log.answers).is_empty()).await;
    let answer = lock(&a.factory.log.answers)[0].1.clone();
    assert_eq!(answer["success"], false, "{answer}");
    assert!(answer.to_string().contains("too often"), "{answer}");
    settle().await;
    assert!(b.turns("the answer").is_empty());
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_joined_computer_sees_a_background_command_that_runs_and_stops_it() {
    use futures_util::SinkExt;
    use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};

    let (pair, a, b) = pair().await;
    local(&a.registry, "agent:update", json!({ "agentId": a.agent, "provider": "claude", "model": "gpt-5.5" })).await.expect("a Claude agent");
    local(&a.registry, "agent:send-message", json!({ "agentId": a.agent, "text": "RUN_COMMAND" })).await.expect("queued");
    until("the command starts", || !a.turns("RUN_COMMAND").is_empty()).await;
    a.idle().await;

    // The other computer connects after the command started: the first snapshot of the socket has it.
    let link = pair.a.link();
    let mut request = format!("ws://127.0.0.1:{}/v1/events", link.port).into_client_request().expect("a request");
    let protocols = format!("codebot-team-v1, codebot-token.{}", link.token);
    request.headers_mut().insert("Sec-WebSocket-Protocol", protocols.parse().expect("a header"));
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.expect("the socket opens");
    // What the app of the other computer declares.
    let capabilities = codebot_team::capabilities::registry().for_protocol(Some(10));
    let scope = json!({ "type": "agent-event-scope", "includeConversations": false, "capabilities": capabilities });
    socket.send(Message::text(scope.to_string())).await.expect("the scope");
    tokio::time::sleep(Duration::from_millis(300)).await;
    let asked = json!({ "type": "runtime-snapshot-request" });
    socket.send(Message::text(asked.to_string())).await.expect("the request");

    let running = |snapshot: &Value| {
        snapshot["backgroundProcesses"].as_array().into_iter().flatten().filter(|process| process["status"] == "running").count()
    };
    let snapshot = next_snapshot(&mut socket, |snapshot| running(snapshot) == 1).await;
    let process = &snapshot["backgroundProcesses"][0];
    assert_eq!(process["agentId"], a.agent.as_str(), "{snapshot}");
    assert_eq!(process["command"], "npm run dev", "{snapshot}");
    assert_eq!(process["startedAt"], "2026-12-25T09:00:00.000Z", "{snapshot}");
    assert_eq!(snapshot["backgroundWork"][0]["agentId"], a.agent.as_str(), "{snapshot}");

    let (status, answer) = pair
        .a
        .call("owner", "POST", "/v1/agent-background/stop", Some(json!({ "agentId": a.agent, "taskIds": ["b1"] })))
        .await;
    assert_eq!(status, 200, "{answer}");
    // This harness does not push the host's events to the socket, so the computer asks again, as a switch does.
    tokio::time::sleep(Duration::from_secs(1)).await;
    socket.send(Message::text(asked.to_string())).await.expect("the request");
    let stopped = next_snapshot(&mut socket, |snapshot| running(snapshot) == 0).await;
    assert_eq!(stopped["backgroundWork"], json!([]), "{stopped}");
    a.stop().await;
    b.stop().await;
}

async fn next_snapshot<S>(socket: &mut S, wanted: impl Fn(&Value) -> bool) -> Value
where
    S: futures_util::Stream<Item = Result<tokio_tungstenite::tungstenite::Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    use codebot_team::event_adapter::{Version, decode_current_event};
    use codebot_team::v1_http::events::EventDecode;
    use futures_util::StreamExt;
    let mut last = Value::Null;
    let found = tokio::time::timeout(Duration::from_secs(20), async {
        while let Some(message) = socket.next().await {
            let Ok(text) = message.expect("a message").into_text() else { continue };
            let Ok(value) = serde_json::from_str::<Value>(&text) else { continue };
            // Decoded as the joined computer decodes it.
            let Ok(EventDecode::Known(event)) = decode_current_event(Version::V8, &value) else { continue };
            if event["type"] == "runtime-snapshot" {
                last = event["snapshot"].clone();
                if wanted(&last) {
                    return last.clone();
                }
            }
        }
        panic!("the socket closed");
    })
    .await;
    found.unwrap_or_else(|_| panic!("no such snapshot: {last}"))
}
