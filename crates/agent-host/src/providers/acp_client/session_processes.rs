//! `sessionProcesses` of `acp-client.ts`: some agents keep one MCP server of each name for their whole process, so in a
//! shared process the tool calls of a chat go out with the access of another chat. Each chat of such an agent has a
//! process of its own. The first process serves the account, the models and the reads of chats that are not open.
use super::*;
use crate::slash_commands::older_version;
use codebot_providers::acp::{NOT_RUNNING, with_detail};
use std::sync::OnceLock;
use std::sync::atomic::AtomicU64;
use tokio::time::Instant;

/// `ACP_SESSION_PROCESS_START_TIMEOUT_MS`.
const START_LIMIT: Duration = Duration::from_secs(180);
/// `ACP_SESSION_IDLE_RELEASE_MS`: the process of a chat that stays idle ends after this; the chat opens again on its next use.
const IDLE_RELEASE: Duration = Duration::from_secs(5 * 60);
/// How often an idle chat that still works in the background is looked at again.
const BUSY_CHECK: Duration = Duration::from_secs(30);
/// How long the last events of a broken turn may take after the exit of its process.
const LAST_EVENTS_WAIT: Duration = Duration::from_secs(2);
const REQUEST_PREFIX: &str = "chat-";
const FIRST: u64 = 0;

type Process = Arc<AcpFacadeRuntimeClient>;

/// The client of `spec`: one process for all chats, or one for each chat when the agent needs that.
pub fn client(
    spec: FacadeSpec,
    mcp: Option<Arc<dyn McpServerSource>>,
    history: Option<Arc<dyn ProviderHistory>>,
) -> Arc<dyn RuntimeClient> {
    let flavor = flavor_from_key(&spec.flavor);
    let before = flavor_value(flavor, "sessionProcessesBefore").as_str().map(str::to_string);
    let separate = flavor_flag(flavor, "sessionProcesses") == Value::Bool(true) || before.is_some();
    if separate && !spec.profile_generation {
        Arc::new(SessionProcesses::new(spec, mcp, history, before, IDLE_RELEASE))
    } else {
        Arc::new(AcpFacadeRuntimeClient::new(spec).with_sources(mcp, history))
    }
}

#[derive(Default)]
struct Chat {
    /// What opens the chat again in a new process.
    params: Value,
    process: Option<(u64, Process)>,
    /// One start or end of the chat's process at a time.
    gate: Arc<tokio::sync::Mutex<()>>,
    /// The order in which the chats became idle; 0 while the chat is in use.
    idle: u64,
    /// The chat finished a turn, so a newer idle chat can take its place.
    used: bool,
}

#[derive(Default)]
struct State {
    chats: HashMap<String, Chat>,
    processes: HashMap<u64, Process>,
    idle_order: u64,
}

struct Inner {
    spec: FacadeSpec,
    mcp: Option<Arc<dyn McpServerSource>>,
    history: Option<Arc<dyn ProviderHistory>>,
    first: Process,
    /// `sessionProcessesBefore`: only an agent older than this version needs the separate processes.
    before: Option<String>,
    separate: OnceLock<bool>,
    running: AtomicBool,
    ended: Mutex<Option<String>>,
    next: AtomicU64,
    out: Mutex<Option<mpsc::UnboundedSender<RuntimeEvent>>>,
    opening: Arc<Mutex<Turns>>,
    state: Mutex<State>,
    idle_release: Duration,
}

pub struct SessionProcesses {
    inner: Arc<Inner>,
    events: Mutex<Option<mpsc::UnboundedReceiver<RuntimeEvent>>>,
}

/// A process whose chat is not open yet: it ends when the opening fails or nobody waits for it any more.
struct Unopened {
    inner: Arc<Inner>,
    number: Option<u64>,
}

impl Drop for Unopened {
    fn drop(&mut self) {
        if let Some(number) = self.number.take()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            let inner = Arc::clone(&self.inner);
            runtime.spawn(async move { inner.end(number).await });
        }
    }
}

fn thread_of(value: &Value) -> Option<&str> {
    value.get("threadId").and_then(Value::as_str).filter(|thread| !thread.is_empty())
}

fn outer_id(number: u64, id: Value) -> Value {
    if number == FIRST { id } else { json!(format!("{REQUEST_PREFIX}{number}:{}", id_text(&id))) }
}

impl SessionProcesses {
    fn new(
        spec: FacadeSpec,
        mcp: Option<Arc<dyn McpServerSource>>,
        history: Option<Arc<dyn ProviderHistory>>,
        before: Option<String>,
        idle_release: Duration,
    ) -> Self {
        let (sender, events) = mpsc::unbounded_channel();
        let first = Arc::new(AcpFacadeRuntimeClient::new(spec.clone()).with_sources(mcp.clone(), history.clone()));
        Self {
            inner: Arc::new(Inner {
                spec,
                mcp,
                history,
                first,
                before,
                separate: OnceLock::new(),
                running: AtomicBool::new(false),
                ended: Mutex::default(),
                next: AtomicU64::new(FIRST),
                out: Mutex::new(Some(sender)),
                opening: Arc::default(),
                state: Mutex::default(),
                idle_release,
            }),
            events: Mutex::new(Some(events)),
        }
    }
}

impl Inner {
    fn running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    fn emit(&self, event: RuntimeEvent) {
        if let Some(out) = lock(&self.out).as_ref() {
            let _ = out.send(event);
        }
    }

    /// `#sessionProcesses`: known after the agent answered `initialize`.
    async fn separate(&self) -> Result<bool, ClientFailure> {
        if let Some(separate) = self.separate.get() {
            return Ok(*separate);
        }
        self.first.request("initialize", json!({}), None).await?;
        let separate = match &self.before {
            None => true,
            Some(before) => self.first.agent_version().is_some_and(|version| older_version(&version, before)),
        };
        Ok(*self.separate.get_or_init(|| separate))
    }

    fn read_events(self: &Arc<Self>, number: u64, process: &Process) {
        let Some(mut events) = process.take_events() else { return };
        let inner = Arc::downgrade(self);
        tokio::spawn(async move {
            while let Some(event) = events.recv().await {
                let Some(inner) = inner.upgrade() else { break };
                inner.event(number, event);
            }
        });
    }

    fn event(self: &Arc<Self>, number: u64, event: RuntimeEvent) {
        match event {
            RuntimeEvent::Request { id, method, params } => {
                self.emit(RuntimeEvent::Request { id: outer_id(number, id), method, params });
            }
            RuntimeEvent::RequestCancelled { id, provider_stopped_waiting } => {
                self.emit(RuntimeEvent::RequestCancelled { id: outer_id(number, id), provider_stopped_waiting });
            }
            RuntimeEvent::Notification { method, params } => {
                let idle = if method == "turn/completed" { thread_of(&params).map(str::to_string) } else { None };
                self.emit(RuntimeEvent::Notification { method, params });
                if let Some(thread) = idle {
                    self.mark_idle(&thread, true);
                }
            }
            RuntimeEvent::Exit { message, detail, process_exit } => self.process_ended(number, message, detail, process_exit),
            other => self.emit(other),
        }
    }

    /// The end of a chat's process ends only the turn of that chat; its next message opens the chat in a new process. The
    /// end of the first process, or a lost sign-in, ends the client.
    fn process_ended(self: &Arc<Self>, number: u64, message: String, detail: Option<String>, process_exit: bool) {
        let process = lock(&self.state).processes.get(&number).cloned();
        if number != FIRST && process.is_none() && process_exit {
            return;
        }
        let Some(process) = process.filter(|process| !process.sign_in_lost()) else {
            *lock(&self.ended) = Some(with_detail(&message, detail.as_deref()));
            if !self.running.swap(false, Ordering::SeqCst) {
                return;
            }
            self.emit(RuntimeEvent::Exit { message, detail, process_exit });
            let inner = Arc::clone(self);
            tokio::spawn(async move { inner.stop_all().await });
            return;
        };
        for chat in lock(&self.state).chats.values_mut() {
            if chat.process.as_ref().is_some_and(|(held, _)| *held == number) {
                chat.process = None;
                chat.idle = 0;
            }
        }
        self.emit(RuntimeEvent::Diagnostic { message, during_stop: false, stderr: false });
        let inner = Arc::clone(self);
        tokio::spawn(async move {
            let until = Instant::now() + LAST_EVENTS_WAIT;
            while process.works() && Instant::now() < until {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            inner.end(number).await;
        });
    }

    async fn end(&self, number: u64) {
        let process = lock(&self.state).processes.get(&number).cloned();
        if let Some(process) = process {
            process.stop().await;
            lock(&self.state).processes.remove(&number);
        }
    }

    async fn stop_all(&self) {
        let processes: Vec<Process> = {
            let mut state = lock(&self.state);
            state.chats.clear();
            state.processes.drain().map(|(_, process)| process).collect()
        };
        futures_util::future::join_all(processes.iter().map(|process| process.stop())).await;
        self.first.stop().await;
    }

    /// `#startSessionProcess` with the request that opens the chat (`thread/start`, `thread/resume`) in it.
    async fn open(self: &Arc<Self>, method: &str, params: Value, timeout: Option<Duration>) -> Result<Value, ClientFailure> {
        if !self.first.signed_in() {
            return Err(ClientFailure::Other(self.spec.sign_in_message.clone()));
        }
        let number = self.next.fetch_add(1, Ordering::SeqCst) + 1;
        let mut spec = self.spec.clone();
        spec.extras.known_models = Some(self.first.known_models());
        spec.extras.one_chat = true;
        let process = Arc::new(AcpFacadeRuntimeClient::new(spec).with_sources(self.mcp.clone(), self.history.clone()));
        lock(&self.state).processes.insert(number, Arc::clone(&process));
        let mut unopened = Unopened { inner: Arc::clone(self), number: Some(number) };
        self.read_events(number, &process);
        process.start().map_err(ClientFailure::Other)?;
        process.request("initialize", json!({}), Some(START_LIMIT)).await?;
        let opened = process.request(method, params.clone(), timeout).await?;
        let thread = opened["thread"]["id"].as_str().unwrap_or_default().to_string();
        if !self.running() {
            return Err(ClientFailure::Other(with_detail(NOT_RUNNING, lock(&self.ended).as_deref())));
        }
        {
            let mut state = lock(&self.state);
            let chat = state.chats.entry(thread.clone()).or_default();
            chat.params = params;
            chat.process = Some((number, process));
        }
        unopened.number = None;
        self.mark_idle(&thread, false);
        Ok(opened)
    }

    /// `markIdle`: the chat finished its work. Only the newest idle chat keeps its process, and not longer than the idle
    /// time (`ACP_IDLE_SESSION_LIMIT`).
    fn mark_idle(self: &Arc<Self>, thread: &str, used: bool) {
        let (idle, others) = {
            let mut state = lock(&self.state);
            state.idle_order += 1;
            let idle = state.idle_order;
            let Some(chat) = state.chats.get_mut(thread).filter(|chat| chat.process.is_some()) else { return };
            chat.idle = idle;
            chat.used |= used;
            let others: Vec<(String, u64)> = state
                .chats
                .iter()
                .filter(|(id, chat)| used && *id != thread && chat.used && chat.idle > 0 && chat.process.is_some())
                .map(|(id, chat)| (id.clone(), chat.idle))
                .collect();
            (idle, others)
        };
        for (other, idle) in others {
            self.end_when_idle(other, idle, Duration::ZERO);
        }
        self.end_when_idle(thread.to_string(), idle, self.idle_release);
    }

    /// Ends the process of a chat that is still idle after `wait`; work in the background keeps it.
    fn end_when_idle(self: &Arc<Self>, thread: String, idle: u64, wait: Duration) {
        let inner = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut wait = wait;
            loop {
                tokio::time::sleep(wait).await;
                let Some(inner) = inner.upgrade() else { return };
                let still_idle = |state: &State| {
                    state.chats.get(&thread).filter(|chat| chat.idle == idle).and_then(|chat| Some((chat.process.clone()?, Arc::clone(&chat.gate))))
                };
                let Some((_, gate)) = still_idle(&lock(&inner.state)) else { return };
                let _gate = gate.lock().await;
                let Some(((number, process), _)) = still_idle(&lock(&inner.state)) else { return };
                let starts = lock(&inner.opening).opening.contains_key(&thread);
                if starts || process.works() || process.can_release_process() == Some(false) {
                    wait = BUSY_CHECK;
                    continue;
                }
                if let Some(chat) = lock(&inner.state).chats.get_mut(&thread) {
                    chat.process = None;
                    chat.idle = 0;
                }
                inner.end(number).await;
                return;
            }
        });
    }

    fn live(&self, thread: &str) -> Option<Process> {
        let state = lock(&self.state);
        state.chats.get(thread).and_then(|chat| chat.process.as_ref()).map(|(_, process)| Arc::clone(process)).filter(|process| process.connected())
    }

    /// The process of a chat that is used now: a chat without one opens again. `None`: the chat was never open here.
    async fn process_of(self: &Arc<Self>, thread: &str) -> Result<Option<Process>, ClientFailure> {
        let Some(gate) = lock(&self.state).chats.get(thread).map(|chat| Arc::clone(&chat.gate)) else { return Ok(None) };
        let _gate = gate.lock().await;
        if let Some(process) = self.live(thread) {
            self.in_use(thread);
            return Ok(Some(process));
        }
        let Some(mut params) = lock(&self.state).chats.get(thread).map(|chat| chat.params.clone()) else { return Ok(None) };
        params["threadId"] = json!(thread);
        self.open("thread/resume", params, None).await?;
        self.in_use(thread);
        Ok(self.live(thread))
    }

    fn in_use(&self, thread: &str) {
        if let Some(chat) = lock(&self.state).chats.get_mut(thread) {
            chat.idle = 0;
        }
    }

    /// `thread/resume`: in the chat's own process while it runs, else in a new one.
    async fn resume(self: &Arc<Self>, thread: &str, params: Value, timeout: Option<Duration>) -> Result<Value, ClientFailure> {
        let gate = Arc::clone(&lock(&self.state).chats.entry(thread.to_string()).or_default().gate);
        let _gate = gate.lock().await;
        if let Some(process) = self.live(thread) {
            let resumed = process.request("thread/resume", params.clone(), timeout).await?;
            if let Some(chat) = lock(&self.state).chats.get_mut(thread) {
                chat.params = params;
            }
            return Ok(resumed);
        }
        let opened = self.open("thread/resume", params, timeout).await;
        if opened.is_err() {
            let mut state = lock(&self.state);
            if state.chats.get(thread).is_some_and(|chat| chat.params.is_null()) {
                state.chats.remove(thread);
            }
        }
        opened
    }

    async fn request(self: &Arc<Self>, method: &str, params: Value, timeout: Option<Duration>) -> Result<Value, ClientFailure> {
        if !matches!(method, "thread/start" | "thread/resume" | "thread/read" | "turn/start" | "turn/steer" | "turn/interrupt")
            && !method.starts_with("codebot/")
            || !self.separate().await?
        {
            return self.first.request(method, params, timeout).await;
        }
        let thread = thread_of(&params).map(str::to_string);
        match (method, thread) {
            ("thread/start", _) => self.open(method, params, timeout).await,
            ("thread/resume", Some(thread)) => self.resume(&thread, params, timeout).await,
            ("turn/start", Some(thread)) => {
                let _opening = Opening::new(&self.opening, &thread);
                let Some(process) = self.process_of(&thread).await? else {
                    return self.first.request(method, params, timeout).await;
                };
                let started = process.request(method, params, timeout).await;
                if started.is_err() {
                    self.mark_idle(&thread, false);
                }
                started
            }
            ("codebot/sessionSettings/read" | "codebot/sessionSettings/set" | "codebot/currentModel", Some(thread)) => {
                let Some(process) = self.process_of(&thread).await? else {
                    return self.first.request(method, params, timeout).await;
                };
                let answer = process.request(method, params, timeout).await;
                if !process.works() {
                    self.mark_idle(&thread, false);
                }
                answer
            }
            ("turn/interrupt", Some(thread)) => match self.live(&thread) {
                Some(process) => process.request(method, params, timeout).await,
                None => Ok(if params.get("turnId").is_some_and(Value::is_string) { json!({ "turnActive": false }) } else { json!({}) }),
            },
            ("codebot/markStopped", _) => {
                let processes: Vec<Process> = lock(&self.state).processes.values().cloned().collect();
                for process in processes {
                    let _ = process.request(method, params.clone(), timeout).await;
                }
                Ok(json!({}))
            }
            (_, Some(thread)) => match self.live(&thread) {
                Some(process) => process.request(method, params, timeout).await,
                None => {
                    let answer = self.first.request(method, params, timeout).await;
                    self.close_in_first(&thread).await;
                    answer
                }
            },
            (_, None) => self.first.request(method, params, timeout).await,
        }
    }

    /// A read of a chat that is not open loads it in the first process, which must not keep it.
    async fn close_in_first(&self, thread: &str) {
        if self.first.open_threads().iter().any(|open| open == thread) {
            let _ = self.first.release_thread(thread, true).await;
        }
    }

    /// The process that sent the request with this id, and the id that it gave.
    fn asked_by(&self, id: &Value) -> Option<(Process, Value)> {
        let text = id_text(id);
        let Some((number, own)) = text.strip_prefix(REQUEST_PREFIX).and_then(|rest| rest.split_once(':')) else {
            return Some((Arc::clone(&self.first), id.clone()));
        };
        let process = lock(&self.state).processes.get(&number.parse().ok()?).cloned()?;
        Some((process, json!(own)))
    }

    /// The first process and the processes of the open chats.
    fn all(&self) -> Vec<Process> {
        let mut processes = vec![Arc::clone(&self.first)];
        processes.extend(lock(&self.state).chats.values().filter_map(|chat| chat.process.as_ref()).map(|(_, process)| Arc::clone(process)));
        processes
    }
}

#[async_trait]
impl RuntimeClient for SessionProcesses {
    fn provider(&self) -> &str {
        self.inner.first.provider()
    }

    fn capabilities(&self) -> Capabilities {
        self.inner.first.capabilities()
    }

    fn members(&self) -> ClientMembers {
        self.inner.first.members()
    }

    fn running(&self) -> bool {
        self.inner.running()
    }

    fn start(&self) -> Result<(), String> {
        if self.running() {
            return Ok(());
        }
        self.inner.first.start()?;
        self.inner.running.store(true, Ordering::SeqCst);
        self.inner.read_events(FIRST, &self.inner.first);
        Ok(())
    }

    async fn request(&self, method: &str, params: Value, timeout: Option<Duration>) -> Result<Value, ClientFailure> {
        self.inner.request(method, params, timeout).await
    }

    fn notify(&self, method: &str, params: Option<Value>) {
        self.inner.first.notify(method, params);
    }

    fn respond(&self, id: &Value, result: Value) {
        if let Some((process, id)) = self.inner.asked_by(id) {
            process.respond(&id, result);
        }
    }

    fn respond_error(&self, id: &Value, code: i64, message: &str, data: Option<Value>) {
        if let Some((process, id)) = self.inner.asked_by(id) {
            process.respond_error(&id, code, message, data);
        }
    }

    fn take_request_options(&self, id: &Value) -> RequestOptions {
        self.inner.asked_by(id).map(|(process, id)| process.take_request_options(&id)).unwrap_or_default()
    }

    async fn stop(&self) {
        self.inner.running.store(false, Ordering::SeqCst);
        self.inner.stop_all().await;
        *lock(&self.inner.out) = None;
    }

    fn take_events(&self) -> Option<mpsc::UnboundedReceiver<RuntimeEvent>> {
        lock(&self.events).take()
    }

    fn processes(&self) -> Vec<ClientProcess> {
        let chats: Vec<(String, Process)> = lock(&self.inner.state)
            .chats
            .iter()
            .filter_map(|(thread, chat)| Some((thread.clone(), Arc::clone(&chat.process.as_ref()?.1))))
            .collect();
        let mut processes = self.inner.first.processes();
        for (thread, process) in chats {
            processes.extend(process.processes().into_iter().map(|own| ClientProcess { pid: own.pid, thread: Some(thread.clone()) }));
        }
        processes.sort_by_key(|process| process.pid);
        processes
    }

    fn can_release_process(&self) -> Option<bool> {
        Some(self.inner.all().iter().all(|process| process.can_release_process() != Some(false)))
    }

    fn runs_background_work(&self) -> bool {
        self.inner.all().iter().any(|process| process.runs_background_work())
    }

    async fn wakes_after_background_work(&self, thread_id: &str) -> Result<bool, ClientFailure> {
        let process = self.inner.live(thread_id).unwrap_or_else(|| Arc::clone(&self.inner.first));
        process.wakes_after_background_work(thread_id).await
    }

    fn mcp_tools_fixed_at_start(&self, external_thread_id: &str) -> bool {
        self.inner.first.mcp_tools_fixed_at_start(external_thread_id)
    }

    fn catalog_as_mcp_tools(&self, model: &str) -> bool {
        self.inner.first.catalog_as_mcp_tools(model)
    }

    fn runs_turn(&self, external_thread_id: &str, turn_id: &str) -> Option<bool> {
        if lock(&self.inner.opening).opening.contains_key(external_thread_id) {
            return Some(true);
        }
        match self.inner.live(external_thread_id) {
            Some(process) => process.runs_turn(external_thread_id, turn_id),
            None => self.inner.first.runs_turn(external_thread_id, turn_id),
        }
    }

    fn session_mcp_server_name(&self, config: &Value, workspace: Option<&str>) -> Option<String> {
        self.inner.first.session_mcp_server_name(config, workspace)
    }

    fn image_input(&self, external_thread_id: &str) -> bool {
        self.inner.first.image_input(external_thread_id)
    }

    async fn release_thread(&self, thread_id: &str, resumes: bool) -> Result<(), ClientFailure> {
        let chat = lock(&self.inner.state).chats.remove(thread_id);
        if let Some(chat) = chat {
            let _gate = chat.gate.lock().await;
            if let Some((number, _)) = chat.process {
                self.inner.end(number).await;
            }
        }
        self.inner.first.release_thread(thread_id, resumes).await
    }

    async fn read_history(&self, request: Value) -> Result<Value, ClientFailure> {
        let thread = thread_of(&request).unwrap_or_default().to_string();
        if let Some(process) = self.inner.live(&thread) {
            return process.read_history(request).await;
        }
        let history = self.inner.first.read_history(request).await;
        if self.inner.separate.get() == Some(&true) {
            self.inner.close_in_first(&thread).await;
        }
        history
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    /// The fake agent of `tests/support`, which keeps one MCP server for its whole process.
    fn agent(folder: &Path, flavor: &str, version: &str) -> Option<(FacadeSpec, PathBuf)> {
        if !std::process::Command::new("node").arg("--version").output().is_ok_and(|output| output.status.success()) {
            eprintln!("SKIPPED: the fake agent needs Node on PATH.");
            return None;
        }
        let executable = folder.join("fake-agent");
        crate::test_executable::write(&executable, std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/fake-acp-agent.cjs")).unwrap());
        let log = folder.join("agent.log");
        let variable = |name: &str, value: &str| (name.to_string(), value.to_string());
        let spec = FacadeSpec {
            provider: flavor.into(),
            label: flavor.into(),
            flavor: flavor.into(),
            executable: executable.to_string_lossy().into_owned(),
            args: Vec::new(),
            env: vec![
                variable("FAKE_TOOL", "echo"),
                variable("FAKE_ONE_SERVER", "1"),
                variable("FAKE_VERSION", version),
                variable("FAKE_LOG", &log.to_string_lossy()),
            ],
            discovery_cwd: folder.to_string_lossy().into_owned(),
            request_timeout: Duration::from_secs(20),
            turn_stall: None,
            allow_no_models: false,
            no_models_when_signed_out: false,
            sign_in_message: String::new(),
            kimi: None,
            authenticate: None,
            profile_generation: false,
            antigravity: None,
            tool_gate: crate::tools::default_gate(),
            confine: None,
            own_mcp_server_names: None,
            extras: SpecExtras::default(),
        };
        Some((spec, log))
    }

    /// The processes that got a request with this method, each one time.
    fn processes_with(log: &Path, method: &str) -> Vec<String> {
        let mut found: Vec<String> = Vec::new();
        for line in std::fs::read_to_string(log).unwrap_or_default().lines() {
            if let Some((process, asked)) = line.split_once(' ')
                && asked == method
                && !found.iter().any(|known| known == process)
            {
                found.push(process.to_string());
            }
        }
        found
    }

    struct App {
        client: Arc<dyn RuntimeClient>,
        events: mpsc::UnboundedReceiver<RuntimeEvent>,
        cwd: String,
    }

    impl App {
        async fn start(client: Arc<dyn RuntimeClient>, folder: &Path) -> Self {
            client.start().unwrap();
            let mut events = client.take_events().unwrap();
            let ready = client.request("initialize", json!({ "clientInfo": { "name": "codebot", "title": "CodeBot", "version": "0" } }), None).await;
            if let Err(error) = ready {
                let mut heard = Vec::new();
                while let Ok(Some(event)) = tokio::time::timeout(Duration::from_secs(5), events.recv()).await {
                    let ended = matches!(event, RuntimeEvent::Exit { .. });
                    heard.push(format!("{event:?}"));
                    if ended {
                        break;
                    }
                }
                panic!("the agent did not start: {error:?}, {heard:?}");
            }
            Self { client, events, cwd: folder.to_string_lossy().into_owned() }
        }

        async fn chat(&self) -> String {
            let echo = json!({ "type": "function", "name": "echo", "description": "Says it back.", "inputSchema": { "type": "object" } });
            let tools = json!([{ "type": "namespace", "name": "codebot", "description": "CodeBot tools.", "tools": [echo] }]);
            let started = self.client.request("thread/start", json!({ "cwd": self.cwd, "dynamicTools": tools }), None).await.unwrap();
            started["thread"]["id"].as_str().unwrap().to_string()
        }

        /// One turn: the thread that its tool call came for, and the thread and the state of its end.
        async fn turn(&mut self, thread: &str, text: &str) -> (Option<String>, String, String) {
            let input = json!([{ "type": "text", "text": text, "text_elements": [] }]);
            let params = json!({ "threadId": thread, "input": input, "wakeAfterCommands": true });
            self.client.request("turn/start", params, None).await.unwrap();
            self.turn_end().await
        }

        async fn turn_end(&mut self) -> (Option<String>, String, String) {
            let mut called = None;
            loop {
                let event = tokio::time::timeout(Duration::from_secs(20), self.events.recv()).await.expect("an event in time").expect("the client runs");
                match event {
                    RuntimeEvent::Request { id, method, params } if method == "item/tool/call" => {
                        called = thread_of(&params).map(str::to_string);
                        self.client.respond(&id, json!({ "success": true, "contentItems": [{ "type": "inputText", "text": "echoed" }] }));
                    }
                    RuntimeEvent::Notification { method, params } if method == "turn/completed" => {
                        let state = params["turn"]["status"].as_str().unwrap_or_default().to_string();
                        return (called, thread_of(&params).unwrap_or_default().to_string(), state);
                    }
                    RuntimeEvent::Exit { message, .. } => panic!("the client ended: {message}"),
                    _ => {}
                }
            }
        }

        /// The chats that have a running process.
        fn running_chats(&self) -> Vec<String> {
            self.client.processes().into_iter().filter_map(|process| process.thread).collect()
        }

        async fn until_running(&self, chats: &[&str]) {
            for _ in 0..200 {
                if self.running_chats() == chats {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            panic!("the running chats are {:?}, not {chats:?}", self.running_chats());
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn each_chat_of_an_agent_with_one_tool_server_has_a_process_of_its_own() {
        for flavor in ["mistral", "antigravity"] {
            each_chat_has_its_own_process(flavor).await;
        }
    }

    async fn each_chat_has_its_own_process(flavor: &str) {
        let folder = tempfile::tempdir().unwrap();
        let Some((spec, log)) = agent(folder.path(), flavor, "9.9.9") else { return };
        let mut app = App::start(client(spec, None, None), folder.path()).await;
        let first = app.chat().await;
        let second = app.chat().await;
        let done = |thread: &str| (Some(thread.to_string()), thread.to_string(), "completed".to_string());
        assert_eq!(app.turn(&first, "Use the tool.").await, done(&first), "the tool call of a chat ran as another chat");
        assert_eq!(app.turn(&second, "Use the tool.").await, done(&second));

        app.until_running(&[&second]).await;
        assert_eq!(app.turn(&first, "Use the tool again.").await, done(&first), "a chat opens again in a new process");
        assert_eq!(processes_with(&log, "session/load").len(), 1);

        let failed = app.turn(&first, "please crash").await;
        assert_eq!(failed, (None, first.clone(), "failed".to_string()));
        assert!(app.client.running(), "the end of one chat's process ends the client");
        assert_eq!(app.turn(&first, "Use the tool.").await, done(&first), "a chat goes on after a crash of its process");
        app.client.stop().await;
        assert!(app.running_chats().is_empty());
    }

    #[tokio::test]
    async fn the_late_end_of_a_closed_chat_process_does_not_end_the_client() {
        let folder = tempfile::tempdir().unwrap();
        let Some((spec, _)) = agent(folder.path(), "mistral", "9.9.9") else { return };
        let client = SessionProcesses::new(spec, None, None, None, IDLE_RELEASE);
        client.inner.running.store(true, Ordering::SeqCst);
        client.inner.process_ended(7, "mistral exited with code 1.".into(), None, true);
        assert!(client.running());
        client.inner.process_ended(FIRST, "mistral exited with code 3.".into(), Some("fatal: no memory".into()), true);
        assert!(!client.running());
        assert_eq!(lock(&client.inner.ended).as_deref(), Some("mistral exited with code 3. fatal: no memory"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_process_of_an_idle_chat_ends_and_the_chat_opens_again() {
        let folder = tempfile::tempdir().unwrap();
        let Some((spec, log)) = agent(folder.path(), "mistral", "9.9.9") else { return };
        let mut app = App::start(Arc::new(SessionProcesses::new(spec, None, None, None, Duration::from_millis(300))), folder.path()).await;
        let chat = app.chat().await;
        app.turn(&chat, "Use the tool.").await;
        app.until_running(&[]).await;
        assert!(app.client.running());
        assert_eq!(app.turn(&chat, "Use the tool.").await, (Some(chat.clone()), chat.clone(), "completed".to_string()));
        assert_eq!(processes_with(&log, "session/load").len(), 1);
        app.client.stop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_process_of_a_chat_lives_while_its_command_runs() {
        let folder = tempfile::tempdir().unwrap();
        let Some((spec, _)) = agent(folder.path(), "antigravity", "1.5.16") else { return };
        let mut app = App::start(Arc::new(SessionProcesses::new(spec, None, None, None, Duration::from_millis(50))), folder.path()).await;
        let chat = app.chat().await;
        let done = (None, chat.clone(), "completed".to_string());
        assert_eq!(app.turn(&chat, "please build").await, done);
        assert!(app.client.wakes_after_background_work(&chat).await.unwrap());
        assert!(app.client.runs_background_work());
        assert_eq!(app.turn_end().await, done, "the agent told the end of its command, and no turn showed it");
        assert!(!app.client.wakes_after_background_work(&chat).await.unwrap());
        app.client.stop().await;
        assert!(!app.client.wakes_after_background_work(&chat).await.unwrap());
    }

    /// The user's MCP servers "mail" and "notes", and what the user hears about them.
    #[derive(Default)]
    struct Servers(Mutex<Vec<Value>>);

    impl McpServerSource for Servers {
        fn usable(&self, _: Option<String>, _: bool) -> super::super::super::BoxFuture<Result<Vec<Value>, String>> {
            let server = |name: &str| {
                let config = json!({ "id": name, "name": name, "transport": "http", "enabled": true, "url": "http://127.0.0.1:9/mcp", "headers": [] });
                json!({ "config": config, "command": "", "args": [], "workingDirectory": "", "url": "http://127.0.0.1:9/mcp", "proxied": false })
            };
            Box::pin(std::future::ready(Ok(vec![server("mail"), server("notes")])))
        }

        fn report_drops(&self, _: &str, drops: &Value) {
            lock(&self.0).extend(drops.as_array().cloned().unwrap_or_default());
        }

        fn secret_values(&self) -> Vec<String> {
            Vec::new()
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_chat_goes_on_in_a_new_process_without_a_server_that_the_provider_refuses() {
        let folder = tempfile::tempdir().unwrap();
        let Some((mut spec, log)) = agent(folder.path(), "antigravity", "1.5.4") else { return };
        spec.env.extend([("FAKE_RESUME", "1"), ("FAKE_REFUSED", "mail")].map(|(name, value)| (name.to_string(), value.to_string())));
        let servers = Arc::new(Servers::default());
        let mut app = App::start(client(spec, Some(servers.clone()), None), folder.path()).await;
        let chat = app.chat().await;
        let before = app.client.processes();
        let done = (Some(chat.clone()), chat.clone(), "completed".to_string());
        assert_eq!(app.turn(&chat, "Use the tool.").await, done);
        assert_eq!(app.turn(&chat, "Use the tool.").await, done);
        let after = app.client.processes();
        assert_eq!((before.len(), after.len()), (2, 2), "the old process of the chat did not end: {after:?}");
        assert_ne!(before, after);

        let lines = std::fs::read_to_string(&log).unwrap();
        let of = |what: &str| lines.lines().filter_map(|line| line.split_once(' ')).filter(|(_, said)| *said == what).map(|(process, _)| process).collect::<Vec<_>>();
        let (first, second) = (of("opened with codebot,mail,notes"), of("opened with codebot,notes"));
        let (first, second) = if first.is_empty() { (of("opened with mail,notes,codebot"), of("opened with notes,codebot")) } else { (first, second) };
        assert_eq!((first.len(), second.len()), (1, 1), "{lines}");
        assert_eq!(of("session/prompt"), [first[0], second[0], second[0]], "{lines}");
        let told = lock(&servers.0).clone();
        assert_eq!(told.len(), 1, "{told:?}");
        assert_eq!((&told[0]["name"], &told[0]["reason"]), (&json!("mail"), &json!("failed_to_start")));
        assert!(told[0]["detail"].as_str().unwrap().starts_with("Its tool find has an input format"), "{told:?}");
        app.client.stop().await;
    }

    /// An agent that opens its next sessions in a bad way: `faults` of `FAKE_FAULTS`.
    async fn app_with(folder: &Path, version: &str, faults: &[(&str, &str)]) -> Option<(App, PathBuf)> {
        let (mut spec, log) = agent(folder, "antigravity", version)?;
        spec.env.push(("FAKE_FAULTS".into(), folder.to_string_lossy().into_owned()));
        let app = App::start(client(spec, None, None), folder).await;
        for (name, count) in faults {
            std::fs::write(folder.join(name), count).unwrap();
        }
        Some((app, log))
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_chat_that_opens_without_models_opens_one_more_time_in_a_new_process() {
        let folder = tempfile::tempdir().unwrap();
        let Some((mut app, log)) = app_with(folder.path(), "1.5.14", &[("no-models", "1")]).await else { return };
        let chat = app.chat().await;
        assert_eq!(processes_with(&log, "session/new").len(), 3, "the list of models, the process without models, the new one");
        assert_eq!(app.client.processes().len(), 2, "the process without models did not end");
        assert_eq!(app.turn(&chat, "Use the tool.").await, (Some(chat.clone()), chat.clone(), "completed".to_string()));

        std::fs::write(folder.path().join("no-models"), "2").unwrap();
        let failed = app.client.request("thread/start", json!({ "cwd": app.cwd }), None).await.unwrap_err();
        assert_eq!(failed.message(), "antigravity could not load its models. Send your message again.");
        app.until_running(&[&chat]).await;
        app.client.stop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_turn_without_the_tools_of_codebot_is_no_success() {
        for (version, state) in [("1.5.14", "failed"), ("1.5.10", "completed")] {
            let folder = tempfile::tempdir().unwrap();
            let Some((mut app, log)) = app_with(folder.path(), version, &[("no-tools", "2")]).await else { return };
            let chat = app.chat().await;
            assert_eq!(app.turn(&chat, "Hello").await.2, state, "Gemini {version}");
            assert_eq!(app.turn(&chat, "Hello again").await.2, "completed");
            assert_eq!(processes_with(&log, "session/load").len(), usize::from(state == "failed"), "Gemini {version}");
            app.client.stop().await;
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn only_an_old_hermes_needs_a_process_for_each_chat() {
        for (version, processes) in [("0.21.5", 2), ("0.22.3", 0)] {
            let folder = tempfile::tempdir().unwrap();
            let Some((spec, _)) = agent(folder.path(), "hermes", version) else { return };
            let app = App::start(client(spec, None, None), folder.path()).await;
            app.chat().await;
            app.chat().await;
            assert_eq!(app.running_chats().len(), processes, "Hermes {version}");
            app.client.stop().await;
        }
    }
}
