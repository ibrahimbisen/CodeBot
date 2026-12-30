//! Spawns `claude` and speaks stream-json plus the control protocol.
use crate::launch::{self, Launch, ProcessCommand};
use crate::lock::Platform;
use crate::mcp::SdkMcpServer;
use crate::process::{self as child_process, ProcessControl, ProcessExit, StderrTail};
use crate::protocol::{self, Inbound};
use crate::trace::TraceSink;
use async_trait::async_trait;
use serde_json::{Map, Value, json};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    sync::{mpsc, oneshot},
    task::JoinHandle,
};

const STDOUT_DRAIN_AFTER_EXIT: Duration = Duration::from_secs(3);
const INIT_EXIT_WAIT: Duration = Duration::from_secs(5);

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("could not start the claude CLI: {0}")]
    Spawn(std::io::Error),
    #[error("the claude CLI closed the stream")]
    Closed,
    #[error("the claude CLI answered a control request with an error: {0}")]
    Control(String),
    #[error("control request timed out")]
    Timeout,
    #[error("the claude CLI exited before it answered initialize")]
    Exited(ProcessExit, String),
}

#[derive(Clone, Debug)]
pub struct CanUseToolRequest {
    pub request_id: String,
    pub tool_name: String,
    pub input: Value,
    pub tool_use_id: String,
    /// The whole control request body, for fields not modelled here (suggestions, decision_reason, ...).
    pub raw: Value,
}

#[derive(Clone, Debug)]
pub enum PermissionDecision {
    Allow { updated_input: Option<Value> },
    Deny { message: String, interrupt: bool },
}

#[async_trait]
pub trait Handler: Send + Sync {
    async fn can_use_tool(&self, req: CanUseToolRequest) -> PermissionDecision;
    /// The raw answer to a `can_use_tool` request (`{"behavior":"allow"|"deny",...}`). The default converts
    /// `can_use_tool`; a host that gets the answer from another process overrides this one.
    async fn can_use_tool_raw(&self, req: CanUseToolRequest) -> Value {
        let tool_use_id = req.tool_use_id.clone();
        let input = req.input.clone();
        match self.can_use_tool(req).await {
            PermissionDecision::Allow { updated_input } => {
                json!({"behavior":"allow","updatedInput":updated_input.unwrap_or(input),"toolUseID":tool_use_id})
            }
            PermissionDecision::Deny { message, interrupt } => {
                let mut v = json!({"behavior":"deny","message":message,"toolUseID":tool_use_id});
                if interrupt {
                    v["interrupt"] = json!(true);
                }
                v
            }
        }
    }
    /// A JSON-RPC message for an in-process MCP server that the app owns. `Some(reply)` is the `mcp_response`;
    /// `None` means the host has no such server and `SdkMcpServer` entries are tried.
    async fn mcp_message(&self, _server: &str, _message: &Value) -> Option<Value> {
        None
    }
    /// Result of a hook callback (e.g. `{"decision":"block","reason":"..."}`); `{}` means no opinion.
    async fn hook(&self, _callback_id: &str, _input: Value) -> Value {
        json!({})
    }
    /// MCP elicitation answer: `{"action":"accept"|"decline"|"cancel","content":{...}}`.
    async fn elicitation(&self, _request: Value) -> Value {
        json!({"action": "decline"})
    }
}

#[derive(Clone, Debug)]
pub struct HookRegistration {
    pub event: String,
    pub matcher: Option<String>,
    pub callback_id: String,
}

#[derive(Clone, Debug, Default)]
pub struct LaunchOptions {
    pub executable: Option<PathBuf>,
    pub cwd: PathBuf,
    pub model: Option<String>,
    pub session_id: Option<String>,
    pub resume: Option<String>,
    /// `Some(vec![])` passes `--tools=` (no built-in tools). `None` leaves the default set.
    pub tools: Option<Vec<String>>,
    pub disallowed_tools: Vec<String>,
    pub permission_mode: Option<String>,
    pub max_turns: Option<u32>,
    pub include_partial_messages: bool,
    pub persist_session: bool,
    pub setting_sources: Vec<String>,
    pub strict_mcp_config: bool,
    pub mcp_config_file: Option<PathBuf>,
    pub settings: Option<String>,
    pub add_dirs: Vec<PathBuf>,
    pub extra_args: Vec<(String, Option<String>)>,
    pub env: Vec<(String, String)>,
    pub hooks: Vec<HookRegistration>,
    pub system_prompt: Option<Vec<String>>,
    pub append_system_prompt: Option<String>,
    pub sdk_mcp_servers: Vec<SdkMcpServer>,
    /// True when the host answers can_use_tool (adds `--permission-prompt-tool=stdio`).
    pub permission_prompts: bool,
    /// Fail the session on an unverified CLI version or unknown control message instead of warning.
    pub strict: bool,
}

impl LaunchOptions {
    pub fn args(&self) -> Vec<String> {
        let mut a: Vec<String> = ["--output-format", "stream-json", "--verbose", "--input-format", "stream-json"]
            .into_iter()
            .map(String::from)
            .collect();
        if let Some(n) = self.max_turns {
            a.push(format!("--max-turns={n}"));
        }
        if let Some(m) = &self.model {
            a.push(format!("--model={m}"));
        }
        if let Some(r) = &self.resume {
            a.push(format!("--resume={r}")); // the SDK puts --resume right after --model
        }
        if self.permission_prompts {
            a.push("--permission-prompt-tool=stdio".into());
        }
        if let Some(t) = &self.tools {
            a.push(format!("--tools={}", t.join(",")));
        }
        if !self.disallowed_tools.is_empty() {
            a.push(format!("--disallowedTools={}", self.disallowed_tools.join(",")));
        }
        if let Some(f) = &self.mcp_config_file {
            a.push(format!("--mcp-config={}", f.display()));
        }
        a.push(format!("--setting-sources={}", self.setting_sources.join(",")));
        if self.strict_mcp_config {
            a.push("--strict-mcp-config".into());
        }
        if let Some(s) = &self.settings {
            a.push(format!("--settings={s}"));
        }
        for d in &self.add_dirs {
            a.push(format!("--add-dir={}", d.display()));
        }
        a.push(format!("--permission-mode={}", self.permission_mode.as_deref().unwrap_or("default")));
        if self.include_partial_messages {
            a.push("--include-partial-messages".into());
        }
        if !self.persist_session {
            a.push("--no-session-persistence".into());
        }
        if self.resume.is_none()
            && let Some(s) = &self.session_id {
                a.push(format!("--session-id={s}"));
            }
        for (k, v) in &self.extra_args {
            match v {
                Some(v) => a.push(format!("--{k}={v}")),
                None => a.push(format!("--{k}")),
            }
        }
        a
    }

    fn initialize_request(&self) -> Value {
        let mut req = Map::new();
        req.insert("subtype".into(), json!("initialize"));
        if !self.hooks.is_empty() {
            let mut by_event: Vec<(String, Vec<Value>)> = Vec::new();
            for h in &self.hooks {
                let mut entry = Map::new();
                if let Some(m) = &h.matcher {
                    entry.insert("matcher".into(), json!(m));
                }
                entry.insert("hookCallbackIds".into(), json!([h.callback_id]));
                match by_event.iter_mut().find(|(e, _)| *e == h.event) {
                    Some((_, v)) => v.push(Value::Object(entry)),
                    None => by_event.push((h.event.clone(), vec![Value::Object(entry)])),
                }
            }
            req.insert("hooks".into(), Value::Object(by_event.into_iter().map(|(e, v)| (e, Value::Array(v))).collect()));
        }
        if !self.sdk_mcp_servers.is_empty() {
            req.insert("sdkMcpServers".into(), json!(self.sdk_mcp_servers.iter().map(|s| s.name.clone()).collect::<Vec<_>>()));
            req.insert(
                "sdkMcpServerManifests".into(),
                Value::Object(self.sdk_mcp_servers.iter().map(|s| (s.name.clone(), s.manifest())).collect()),
            );
        }
        req.insert("systemPrompt".into(), json!(self.system_prompt.clone().unwrap_or_else(|| vec![String::new()])));
        if let Some(a) = &self.append_system_prompt {
            req.insert("appendSystemPrompt".into(), json!(a));
        }
        Value::Object(req)
    }
}

#[derive(Debug, Clone)]
pub enum Event {
    /// A conversation message from the CLI (everything that is not control traffic).
    Message(Value),
    /// A protocol violation (unknown control message, bad JSON). In strict mode the session also ends.
    ProtocolError(String),
    /// The CLI version is not in `VERIFIED_CLI_VERSIONS`.
    VersionUnverified(String),
    Exited(ProcessExit),
    Control(ControlCall),
    ControlCancelled(String),
}

#[derive(Debug, Clone)]
pub struct ControlCall {
    pub request_id: String,
    pub subtype: String,
    pub request: Value,
}

type Pending = Arc<Mutex<HashMap<String, oneshot::Sender<Result<Value, String>>>>>;

enum Out {
    Line(String),
    CloseInput,
}

struct Start {
    process: ProcessCommand,
    inherit_env: bool,
    initialize: Value,
    servers: Vec<SdkMcpServer>,
    strict: bool,
    ordered: bool,
}

pub struct ClaudeSession {
    tx: mpsc::UnboundedSender<Out>,
    pending: Pending,
    events: mpsc::UnboundedReceiver<Event>,
    process: Arc<ProcessControl>,
    pub init_response: Value,
    pub stderr_tail: Arc<Mutex<StderrTail>>,
}

impl Drop for ClaudeSession {
    fn drop(&mut self) {
        self.process.close();
    }
}

impl ClaudeSession {
    /// Spawns the CLI, sends `initialize`, waits for its answer.
    pub async fn start(
        opts: LaunchOptions,
        handler: Arc<dyn Handler>,
        trace: Option<Arc<TraceSink>>,
    ) -> Result<Self, ClientError> {
        let exe = opts.executable.clone().unwrap_or_else(|| PathBuf::from("claude"));
        let platform = Platform::current();
        let target = launch::cli_spawn_target(&exe.to_string_lossy(), &opts.args(), platform, comspec().as_deref());
        let start = Start {
            process: ProcessCommand {
                command: target.command,
                args: target.args,
                cwd: Some(opts.cwd.to_string_lossy().into_owned()),
                env: [("CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS", "1"), ("CLAUDE_CODE_ENTRYPOINT", "sdk-ts")]
                    .into_iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .chain(opts.env.iter().cloned())
                    .collect(),
                windows_verbatim: target.windows_verbatim,
                own_group: platform != Platform::Windows,
                tree_kill: platform == Platform::Windows,
                refuse_cloud_downloads: false,
            },
            inherit_env: true,
            initialize: opts.initialize_request(),
            servers: opts.sdk_mcp_servers.clone(),
            strict: opts.strict,
            ordered: false,
        };
        Self::launch(start, handler, trace).await
    }

    /// Spawns the exact command, arguments and environment of a `SpawnPlan` (the same the Node SDK would run),
    /// sends the plan's `initialize` request and waits for its answer. `servers` serve `mcp_message` requests.
    pub async fn start_plan(
        plan: &crate::spawn_plan::SpawnPlan,
        process: ProcessCommand,
        servers: Vec<SdkMcpServer>,
        strict: bool,
        handler: Arc<dyn Handler>,
        trace: Option<Arc<TraceSink>>,
    ) -> Result<Self, ClientError> {
        let start = Start {
            process,
            inherit_env: false,
            initialize: plan.initialize.clone(),
            servers,
            strict,
            ordered: false,
        };
        Self::launch(start, handler, trace).await
    }

    pub async fn start_plan_ordered(
        plan: &crate::spawn_plan::SpawnPlan,
        process: ProcessCommand,
        trace: Option<Arc<TraceSink>>,
    ) -> Result<Self, ClientError> {
        let start = Start {
            process,
            inherit_env: false,
            initialize: plan.initialize.clone(),
            servers: Vec::new(),
            strict: false,
            ordered: true,
        };
        Self::launch(start, Arc::new(NoHandler), trace).await
    }

    pub fn respond_control(&self, request_id: &str, result: Result<Value, String>) {
        respond(&self.tx, request_id, result);
    }

    async fn launch(start: Start, handler: Arc<dyn Handler>, trace: Option<Arc<TraceSink>>) -> Result<Self, ClientError> {
        let Start { process, inherit_env, initialize, servers, strict, ordered } = start;
        if let Some(t) = &trace {
            t.record("args", &serde_json::to_string(&process.args).unwrap_or_default());
        }
        let spawned = child_process::spawn(&process, inherit_env).map_err(ClientError::Spawn)?;
        let child_process::Spawned { control, mut stdin, stdout, stderr_tail } = spawned;

        let (tx, mut rx) = mpsc::unbounded_channel::<Out>();
        let (ev_tx, events) = mpsc::unbounded_channel::<Event>();
        let pending: Pending = Arc::default();

        let wtrace = trace.clone();
        tokio::spawn(async move {
            while let Some(m) = rx.recv().await {
                match m {
                    Out::Line(l) => {
                        if let Some(t) = &wtrace {
                            t.record("in", &l);
                        }
                        if stdin.write_all(l.as_bytes()).await.is_err() || stdin.write_all(b"\n").await.is_err() {
                            break;
                        }
                        let _ = stdin.flush().await;
                    }
                    Out::CloseInput => break,
                }
            }
        });
        let ctx = ReaderCtx {
            tx: tx.clone(),
            pending: pending.clone(),
            ev_tx: ev_tx.clone(),
            handler,
            servers: Arc::new(servers),
            trace: trace.clone(),
            strict,
            ordered,
            process: control.clone(),
        };
        tokio::spawn(read_loop(stdout, ctx));

        let mut session = Self { tx, pending, events, process: control, init_response: Value::Null, stderr_tail };
        let init = match session.request_value(initialize, Duration::from_secs(60)).await {
            Ok(init) => init,
            Err(ClientError::Closed) => {
                return match tokio::time::timeout(INIT_EXIT_WAIT, session.process.wait_exit()).await {
                    Ok(exit) => Err(ClientError::Exited(exit, session.stderr_text())),
                    Err(_) => Err(ClientError::Closed),
                };
            }
            Err(error) => {
                session.close().await;
                return Err(error);
            }
        };
        if let Some(v) = init.get("claude_code_version").and_then(Value::as_str)
            && !protocol::is_verified_version(v) {
                let _ = ev_tx.send(Event::VersionUnverified(v.to_string()));
                if strict {
                    session.close().await;
                    return Err(ClientError::Control(format!("CLI version {v} is not verified")));
                }
            }
        session.init_response = init;
        Ok(session)
    }

    pub fn process(&self) -> &Arc<ProcessControl> {
        &self.process
    }

    pub fn stderr_text(&self) -> String {
        self.stderr_tail.lock().map(|tail| tail.text()).unwrap_or_default()
    }

    /// Sends a control request body (`{"subtype":..., ...}`) and waits for the answer.
    pub async fn request_value(&self, body: Value, timeout: Duration) -> Result<Value, ClientError> {
        let id = uuid::Uuid::new_v4().simple().to_string()[..11].to_string();
        let (otx, orx) = oneshot::channel();
        self.pending.lock().map_err(|_| ClientError::Closed)?.insert(id.clone(), otx);
        let line = json!({"request_id": id, "type": "control_request", "request": body}).to_string();
        self.tx.send(Out::Line(line)).map_err(|_| ClientError::Closed)?;
        match tokio::time::timeout(timeout, orx).await {
            Err(_) => {
                if let Ok(mut p) = self.pending.lock() {
                    p.remove(&id);
                }
                Err(ClientError::Timeout)
            }
            Ok(Err(_)) => Err(ClientError::Closed),
            Ok(Ok(Err(e))) => Err(ClientError::Control(e)),
            Ok(Ok(Ok(v))) => Ok(v),
        }
    }

    pub async fn request(&self, subtype: &str, extra: Value) -> Result<Value, ClientError> {
        let mut body = match extra {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        body.insert("subtype".into(), json!(subtype));
        self.request_value(Value::Object(body), Duration::from_secs(60)).await
    }

    pub async fn send_user(&self, content: Value) -> Result<(), ClientError> {
        let line = json!({"type":"user","message":{"role":"user","content":content},"parent_tool_use_id":null,"session_id":""})
            .to_string();
        self.tx.send(Out::Line(line)).map_err(|_| ClientError::Closed)
    }

    /// Writes one raw stream-json line (a complete user message as the SDK builds it).
    pub fn send_raw(&self, message: &Value) -> Result<(), ClientError> {
        self.tx.send(Out::Line(message.to_string())).map_err(|_| ClientError::Closed)
    }

    pub async fn interrupt(&self) -> Result<Value, ClientError> {
        self.request("interrupt", json!({})).await
    }
    pub async fn set_model(&self, model: Option<&str>) -> Result<Value, ClientError> {
        self.request("set_model", json!({ "model": model })).await
    }
    pub async fn set_permission_mode(&self, mode: &str) -> Result<Value, ClientError> {
        self.request("set_permission_mode", json!({ "mode": mode })).await
    }
    pub async fn get_context_usage(&self) -> Result<Value, ClientError> {
        self.request("get_context_usage", json!({})).await
    }
    pub async fn apply_flag_settings(&self, settings: Value) -> Result<Value, ClientError> {
        self.request("apply_flag_settings", json!({ "settings": settings })).await
    }

    /// Ends stdin; the CLI finishes the current turn and exits.
    pub fn end_input(&self) {
        let _ = self.tx.send(Out::CloseInput);
    }

    /// Hands the event stream to a pump task, so the session can be shared (`Arc`) for control requests.
    pub fn take_events(&mut self) -> mpsc::UnboundedReceiver<Event> {
        let (_tx, rx) = mpsc::unbounded_channel();
        std::mem::replace(&mut self.events, rx)
    }

    pub async fn next_event(&mut self) -> Option<Event> {
        self.events.recv().await
    }

    pub async fn close(&self) {
        self.end_input();
        self.process.close();
    }

    pub async fn shutdown(&self) {
        self.end_input();
        self.process.shutdown().await;
    }
}

pub fn comspec() -> Option<String> {
    std::env::var("ComSpec").ok()
}

pub fn plan_process(plan: &crate::spawn_plan::SpawnPlan, launch: &Launch) -> ProcessCommand {
    launch::process_command(plan, launch, Platform::current(), comspec().as_deref())
}

struct ReaderCtx {
    tx: mpsc::UnboundedSender<Out>,
    pending: Pending,
    ev_tx: mpsc::UnboundedSender<Event>,
    handler: Arc<dyn Handler>,
    servers: Arc<Vec<SdkMcpServer>>,
    trace: Option<Arc<TraceSink>>,
    strict: bool,
    ordered: bool,
    process: Arc<ProcessControl>,
}

struct NoHandler;

#[async_trait]
impl Handler for NoHandler {
    async fn can_use_tool(&self, _req: CanUseToolRequest) -> PermissionDecision {
        PermissionDecision::Deny { message: String::new(), interrupt: false }
    }
}

fn respond(tx: &mpsc::UnboundedSender<Out>, request_id: &str, result: Result<Value, String>) {
    let response = match result {
        Ok(v) => json!({"subtype":"success","request_id":request_id,"response":v}),
        Err(e) => json!({"subtype":"error","request_id":request_id,"error":e}),
    };
    let _ = tx.send(Out::Line(json!({"type":"control_response","response":response}).to_string()));
}

async fn read_loop(stdout: tokio::process::ChildStdout, ctx: ReaderCtx) {
    let mut lines = BufReader::with_capacity(1 << 20, stdout).split(b'\n');
    let inflight: Arc<Mutex<HashMap<String, JoinHandle<()>>>> = Arc::default();
    let mut exited = false;
    loop {
        let next = if exited {
            match tokio::time::timeout(STDOUT_DRAIN_AFTER_EXIT, lines.next_segment()).await {
                Ok(next) => next,
                Err(_) => break,
            }
        } else {
            tokio::select! {
                next = lines.next_segment() => next,
                _ = ctx.process.wait_exit() => {
                    exited = true;
                    continue;
                }
            }
        };
        let Ok(Some(line)) = next else { break };
        let line = String::from_utf8_lossy(&line);
        let line = line.strip_suffix('\r').unwrap_or(&line);
        if line.trim().is_empty() {
            continue;
        }
        if let Some(t) = &ctx.trace {
            t.record("out", line);
        }
        match protocol::parse_line(line) {
            Err(e) => {
                // Answer unknown control requests so the CLI does not wait forever.
                if let Ok(v) = codebot_bridge::line_json::parse_value(line.as_bytes())
                    && v.get("type").and_then(Value::as_str) == Some("control_request")
                        && let Some(id) = v.get("request_id").and_then(Value::as_str) {
                            respond(&ctx.tx, id, Err(format!("unsupported control request: {e}")));
                        }
                let _ = ctx.ev_tx.send(Event::ProtocolError(e.to_string()));
                if ctx.strict {
                    ctx.process.kill_now();
                    break;
                }
            }
            Ok(Inbound::KeepAlive) => {}
            Ok(Inbound::Message(m)) => {
                let _ = ctx.ev_tx.send(Event::Message(m));
            }
            Ok(Inbound::ControlResponse { request_id, result }) => {
                if let Some(s) = ctx.pending.lock().ok().and_then(|mut p| p.remove(&request_id)) {
                    let _ = s.send(result);
                }
            }
            Ok(Inbound::ControlCancel { request_id }) if ctx.ordered => {
                let _ = ctx.ev_tx.send(Event::ControlCancelled(request_id));
            }
            Ok(Inbound::ControlRequest { request_id, subtype, request }) if ctx.ordered => {
                let _ = ctx.ev_tx.send(Event::Control(ControlCall { request_id, subtype, request }));
            }
            Ok(Inbound::ControlCancel { request_id }) => {
                if let Some(h) = inflight.lock().ok().and_then(|mut m| m.remove(&request_id)) {
                    h.abort();
                }
            }
            Ok(Inbound::ControlRequest { request_id, subtype, request }) => {
                let tx = ctx.tx.clone();
                let handler = ctx.handler.clone();
                let servers = ctx.servers.clone();
                let rid = request_id.clone();
                let map = inflight.clone();
                let h = tokio::spawn(async move {
                    let result = handle_cli_request(&subtype, &request, &rid, handler, servers).await;
                    respond(&tx, &rid, result);
                    if let Ok(mut m) = map.lock() {
                        m.remove(&rid);
                    }
                });
                if let Ok(mut m) = inflight.lock() {
                    m.insert(request_id, h);
                }
            }
        }
    }
    if let Ok(mut p) = ctx.pending.lock() {
        p.clear();
    }
    let exit = ctx.process.wait_exit().await;
    let _ = ctx.ev_tx.send(Event::Exited(exit));
}

async fn handle_cli_request(
    subtype: &str,
    req: &Value,
    request_id: &str,
    handler: Arc<dyn Handler>,
    servers: Arc<Vec<SdkMcpServer>>,
) -> Result<Value, String> {
    match subtype {
        "can_use_tool" => {
            let tool_use_id = req.get("tool_use_id").and_then(Value::as_str).unwrap_or("").to_string();
            let input = req.get("input").cloned().unwrap_or(Value::Null);
            let _ = &input;
            Ok(handler
                .can_use_tool_raw(CanUseToolRequest {
                    request_id: request_id.to_string(),
                    tool_name: req.get("tool_name").and_then(Value::as_str).unwrap_or("").to_string(),
                    input,
                    tool_use_id,
                    raw: req.clone(),
                })
                .await)
        }
        "hook_callback" => {
            let id = req.get("callback_id").and_then(Value::as_str).unwrap_or("");
            Ok(handler.hook(id, req.get("input").cloned().unwrap_or(Value::Null)).await)
        }
        "mcp_message" => {
            let name = req.get("server_name").and_then(Value::as_str).unwrap_or("");
            let msg = req.get("message").cloned().unwrap_or(Value::Null);
            if let Some(reply) = handler.mcp_message(name, &msg).await {
                return Ok(json!({"mcp_response": reply}));
            }
            match servers.iter().find(|s| s.name == name) {
                Some(s) => Ok(json!({"mcp_response": s.handle(&msg).await})),
                None => Err(format!("unknown sdk MCP server {name}")),
            }
        }
        "elicitation" => Ok(handler.elicitation(req.clone()).await),
        other => Err(format!("control request `{other}` is not supported by this host")),
    }
}
