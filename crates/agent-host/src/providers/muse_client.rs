use super::client::{ClientFailure, RequestOptions, RuntimeClient, RuntimeEvent};
use super::mcp_bridge::{ActiveTurn, BridgeCall, BridgeSession, CallSignal, McpBridge, ToolCaller, ToolNamespace};
use super::{AgentGitConfig, EnvironmentSource, McpServerSource, ProviderContext, cli};
use crate::texts::{Param, text, text_with};
use async_trait::async_trait;
use base64::Engine;
use codebot_providers::process::{ProviderProcess, SpawnSpec, forward_then_exit, spawn_provider};
use codebot_providers::rpc::{Incoming, RpcError, RpcPeer};
use codebot_runtime::agent_client::{Capabilities, ClientMembers, ContextCompaction};
use codebot_runtime::prompts::turn_context::TurnContext;
use codebot_runtime::redaction::process_redactor;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::sync::{OnceCell, mpsc, oneshot};
use tokio_util::sync::CancellationToken;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
const ACCOUNT_READ_TIMEOUT: Duration = Duration::from_secs(4);
const LOGIN_START_TIMEOUT: Duration = Duration::from_secs(30);
const UNVERIFIED_NOTE: &str =
    "Muse authentication is not verified. The first model request will check the configured credentials.";
const STOPPED_REQUEST: &str = "Muse stopped.";
const FAILED_REQUEST: &str = "Muse connection failed.";

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn failure(key: &str) -> ClientFailure {
    ClientFailure::Other(text(key))
}

fn rpc_failure(error: RpcError) -> ClientFailure {
    match error {
        RpcError::Remote { code, message, data } => ClientFailure::Rpc { code, message, data },
        RpcError::Timeout { method, .. } => ClientFailure::Timeout { provider_name: "Muse".into(), method },
        RpcError::ProcessExit { message, detail } => ClientFailure::ProcessExit { message, detail },
        other => ClientFailure::Other(other.to_string()),
    }
}

fn str_of<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn required(value: &Value, key: &str) -> Result<String, ClientFailure> {
    str_of(value, key).filter(|text| !text.is_empty()).map(str::to_string).ok_or_else(|| ClientFailure::Other(format!("{key} is required.")))
}

fn invalid() -> ClientFailure {
    failure("error.provider.museInvalidProtocol")
}

fn is_item(value: &Value) -> bool {
    str_of(value, "itemId").is_some_and(|id| !id.is_empty())
        && str_of(value, "kind").is_some_and(|kind| !kind.is_empty())
        && value.get("revision").is_some_and(Value::is_i64)
        && value.get("status").is_some_and(Value::is_string)
}

fn item_of(params: &Value) -> Result<Value, ClientFailure> {
    params.get("item").filter(|item| is_item(item)).cloned().ok_or_else(invalid)
}

fn revision(item: &Value) -> i64 {
    item.get("revision").and_then(Value::as_i64).unwrap_or(0)
}

fn uuid_v7() -> String {
    uuid::Uuid::now_v7().to_string()
}

pub fn spawn_environment(cli: &cli::CliInfo, extra: &[(String, String)], api_key: Option<&str>) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = codebot_bridge::process::environment().collect();
    env.extend(cli::cli_path_environment(cli));
    env.extend(extra.iter().cloned());
    env.push(("MUSE_NO_AUTO_UPDATE".into(), "1".into()));
    env.retain(|(name, _)| !name.eq_ignore_ascii_case("META_API_KEY"));
    if let Some(key) = api_key.filter(|key| !key.is_empty()) {
        env.push(("META_API_KEY".into(), key.to_string()));
    }
    let mut seen = HashSet::new();
    let mut unique: Vec<(String, String)> = env.into_iter().rev().filter(|(name, _)| seen.insert(name.clone())).collect();
    unique.reverse();
    unique
}

pub struct MspConnection {
    pub peer: RpcPeer,
    pub process: Arc<ProviderProcess>,
    pub result: Value,
    pub incoming: Option<mpsc::UnboundedReceiver<Incoming>>,
    pub diagnostics: Option<mpsc::UnboundedReceiver<String>>,
}

impl MspConnection {
    pub async fn spawn(
        cli: &cli::CliInfo,
        args: &[&str],
        env: Vec<(String, String)>,
        capabilities: Value,
        timeout: Duration,
        confinement: Option<&super::confinement::ProcessConfinement>,
    ) -> Result<Self, ClientFailure> {
        if cfg!(windows) {
            return Err(failure("error.provider.museNativeWindows"));
        }
        let args: Vec<String> = args.iter().map(|arg| (*arg).to_string()).collect();
        let (executable, args, prepared) = match confinement {
            Some(confinement) => {
                let target = codebot_providers::process::SpawnTarget { command: cli.executable.clone(), args, windows_verbatim: false };
                let paths = super::confinement::prepare_muse(&super::confinement::Env(&[]));
                let confined = super::confinement::confine_spawn_target(target, confinement, &paths).map_err(ClientFailure::Other)?;
                (confined.command, confined.args, Some(confined.windows_verbatim))
            }
            None => (cli.executable.clone(), args, None),
        };
        let spec = SpawnSpec { executable, args, env, cwd: None, label: "Muse".into(), prepared, cause_line: None };
        let spawned = spawn_provider(&spec).map_err(|error| ClientFailure::Other(error.to_string()))?;
        let process = Arc::new(spawned.process);
        let (peer, incoming) = RpcPeer::jsonrpc2("Muse", spawned.stdout, spawned.stdin);
        let mut connection =
            Self { peer, process, result: Value::Null, incoming: Some(incoming), diagnostics: Some(spawned.diagnostics) };
        let params = json!({ "clientInfo": { "name": "codebot", "version": "1" }, "capabilities": capabilities });
        let answer = match tokio::time::timeout(timeout, connection.peer.request("initialize", params, timeout)).await {
            Ok(Ok(answer)) => answer,
            Ok(Err(error)) => {
                connection.close().await;
                return Err(rpc_failure(error));
            }
            Err(_) => {
                connection.close().await;
                return Err(failure("error.provider.museStartTimeout"));
            }
        };
        if !answer.get("schema").and_then(|schema| schema.get("fingerprint")).is_some_and(Value::is_string) {
            connection.close().await;
            return Err(ClientFailure::Other("initialize result has no schema fingerprint".into()));
        }
        let _ = connection.peer.notify("initialized", Value::Null);
        connection.result = answer;
        Ok(connection)
    }

    pub async fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, ClientFailure> {
        self.peer.request(method, params, timeout).await.map_err(rpc_failure)
    }

    pub async fn close(&self) {
        self.peer.abort(RpcError::Closed("Muse connection closed.".into()));
        let _ = tokio::time::timeout(Duration::from_secs(10), self.process.stop()).await;
    }
}

pub async fn read_account(cli: &cli::CliInfo, api_key: Option<String>, extra: Vec<(String, String)>) -> Result<Value, ClientFailure> {
    let work = async {
        let env = spawn_environment(cli, &extra, api_key.as_deref());
        let connection = MspConnection::spawn(
            cli,
            &["serve", "--disable-shell", "--disable-write"],
            env,
            json!({ "experimentalApi": true }),
            ACCOUNT_READ_TIMEOUT,
            None,
        )
        .await?;
        let state = connection.request("account/read", json!({}), ACCOUNT_READ_TIMEOUT).await;
        connection.close().await;
        let state = state?;
        let kind = str_of(&state, "state").ok_or_else(invalid)?.to_string();
        let credential_required = state.get("credentialRequired").and_then(Value::as_bool).ok_or_else(invalid)?;
        let label = str_of(&state, "label").map(str::to_string);
        Ok(json!({
            "authenticated": kind != "loggedOut" || !credential_required,
            "email": if kind == "accountLogin" { label.map_or(Value::Null, Value::from) } else { Value::Null },
            "planType": null,
        }))
    };
    match tokio::time::timeout(ACCOUNT_READ_TIMEOUT, work).await {
        Ok(result) => result,
        Err(_) => Err(failure("error.provider.museStartTimeout")),
    }
}

pub struct DeviceLogin {
    pub user_code: String,
    pub verification_url: String,
    pub done: crate::providers::BoxFuture<Result<(), String>>,
    pub cancel: Arc<dyn Fn() + Send + Sync>,
}

pub async fn start_device_login(cli: &cli::CliInfo, timeout: Duration) -> Result<DeviceLogin, String> {
    let env = spawn_environment(cli, &[], None);
    let mut connection = MspConnection::spawn(
        cli,
        &["serve", "--disable-shell", "--disable-write"],
        env,
        json!({ "experimentalApi": true }),
        DEFAULT_TIMEOUT,
        None,
    )
    .await
    .map_err(|failure| failure.message())?;
    let mut incoming = connection.incoming.take().ok_or_else(|| text("error.provider.acpSignInFailed"))?;
    let (completed_tx, completed_rx) = oneshot::channel::<Result<(), String>>();
    let answered = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&answered);
    tokio::spawn(async move {
        let mut sender = Some(completed_tx);
        while let Some(message) = incoming.recv().await {
            match message {
                Incoming::Notification { method, params } if method == "account/loginCompleted" => {
                    seen.store(true, Ordering::SeqCst);
                    let outcome = str_of(&params, "outcome").unwrap_or("failed").to_string();
                    let reason = str_of(&params, "message").map(str::to_string);
                    let result = if outcome == "granted" {
                        Ok(())
                    } else {
                        Err(match reason.filter(|reason| !reason.trim().is_empty()) {
                            Some(reason) => text_with("error.provider.acpSignInFailedReason", &[("reason", Param::Text(&reason))]),
                            None => text("error.provider.acpSignInFailed"),
                        })
                    };
                    if let Some(sender) = sender.take() {
                        let _ = sender.send(result);
                    }
                }
                Incoming::Closed(_) => break,
                _ => {}
            }
        }
        if let Some(sender) = sender.take() {
            let _ = sender.send(Err(text("error.provider.acpSignInFailed")));
        }
    });
    let started = match tokio::time::timeout(LOGIN_START_TIMEOUT, connection.request("account/loginStart", json!({ "type": "deviceCode" }), LOGIN_START_TIMEOUT)).await {
        Ok(Ok(started)) => started,
        Ok(Err(error)) => {
            connection.close().await;
            return Err(error.message());
        }
        Err(_) => {
            connection.close().await;
            return Err(text("error.provider.codeLoginNoLink"));
        }
    };
    let url = str_of(&started, "verificationUrl").unwrap_or_default().to_string();
    let code = str_of(&started, "userCode").unwrap_or_default().to_string();
    if !url.starts_with("https://") || url::Url::parse(&url).is_err() || code.is_empty() {
        connection.close().await;
        return Err(text("error.provider.codeLoginNoLink"));
    }
    let connection = Arc::new(connection);
    let closer = Arc::clone(&connection);
    let cancel_token = CancellationToken::new();
    let cancelled = cancel_token.clone();
    let done = Box::pin(async move {
        let result = tokio::select! {
            result = completed_rx => result.unwrap_or_else(|_| Err(text("error.provider.acpSignInFailed"))),
            () = tokio::time::sleep(timeout) => Err(text("error.provider.acpSignInFailed")),
            () = cancelled.cancelled() => Err(text("error.provider.acpSignInFailed")),
        };
        if !answered.load(Ordering::SeqCst) {
            let _ = tokio::time::timeout(Duration::from_secs(15), closer.request("account/loginCancel", json!({}), Duration::from_secs(15))).await;
        }
        closer.close().await;
        result
    });
    Ok(DeviceLogin {
        user_code: code,
        verification_url: url,
        done,
        cancel: Arc::new(move || cancel_token.cancel()),
    })
}

struct MuseTurn {
    id: String,
    compact: bool,
    items: HashMap<String, Value>,
    delta_pending: HashMap<String, String>,
}

struct ThreadState {
    instructions: String,
    instructions_sent: Option<String>,
    turn: Option<MuseTurn>,
    approvals: HashMap<String, CancellationToken>,
    replayed: HashSet<String>,
}

struct MuseThread {
    id: String,
    cwd: String,
    roots: Vec<String>,
    mcp: BridgeSession,
    state: Mutex<ThreadState>,
}

struct Shared {
    cli: cli::CliInfo,
    request_timeout: Duration,
    api_key: Option<String>,
    extra_env: EnvironmentSource,
    confinement: Option<super::confinement::ProcessConfinement>,
    out: Mutex<Option<mpsc::UnboundedSender<RuntimeEvent>>>,
    pending: Mutex<HashMap<String, oneshot::Sender<Result<Value, String>>>>,
    options: Mutex<HashMap<String, RequestOptions>>,
    running: AtomicBool,
    stopping: AtomicBool,
    reported_unknown_auth: AtomicBool,
    turn_context: Mutex<TurnContext>,
    secrets: Mutex<Vec<String>>,
    /// `options.mcpServers` with `reportMcpDrops` (`None` for a profile client).
    mcp: Option<Arc<dyn McpServerSource>>,
}

impl Shared {
    fn emit(&self, event: RuntimeEvent) {
        if let Some(out) = lock(&self.out).as_ref() {
            let _ = out.send(event);
        }
    }

    fn notify(&self, method: &str, params: Value) {
        self.emit(RuntimeEvent::Notification { method: method.into(), params });
    }

    fn redaction_values(&self) -> Vec<String> {
        let mut secrets = lock(&self.secrets).clone();
        if let Some(key) = &self.api_key {
            secrets.push(key.clone());
        }
        secrets
            .iter()
            .flat_map(|secret| {
                let escaped = serde_json::to_string(secret).unwrap_or_default();
                let inner = escaped.get(1..escaped.len().saturating_sub(1)).unwrap_or_default().to_string();
                [secret.clone(), inner]
            })
            .filter(|secret| secret.chars().count() >= 4)
            .collect()
    }

    fn redact(&self, value: &str) -> String {
        codebot_providers::pi::redaction::redact_mcp_values(&codebot_runtime::redaction::redact_text(value), &self.redaction_values())
    }

    fn fail(&self) {
        if !self.running.swap(false, Ordering::SeqCst) {
            return;
        }
        self.reject_all(FAILED_REQUEST);
        self.emit(RuntimeEvent::Exit { message: text("error.provider.museConnectionFailed"), detail: None, process_exit: false });
    }

    fn reject_all(&self, message: &str) {
        let pending: Vec<_> = lock(&self.pending).drain().map(|(_, sender)| sender).collect();
        for sender in pending {
            let _ = sender.send(Err(message.to_string()));
        }
        lock(&self.options).clear();
    }

    async fn call_app(
        &self,
        method: &str,
        params: Value,
        cancel: CancellationToken,
        detach_after_ms: Option<u64>,
        signal: Option<&CallSignal>,
    ) -> Result<Value, String> {
        if cancel.is_cancelled() {
            return Err("The provider cancelled the request.".into());
        }
        let id = uuid::Uuid::new_v4().to_string();
        let (sender, receiver) = oneshot::channel();
        lock(&self.pending).insert(id.clone(), sender);
        if detach_after_ms.is_some() {
            lock(&self.options).insert(id.clone(), RequestOptions { detach_after_ms, ..RequestOptions::default() });
        }
        self.emit(RuntimeEvent::Request { id: json!(id), method: method.into(), params });
        tokio::select! {
            answer = receiver => answer.unwrap_or_else(|_| Err(STOPPED_REQUEST.into())),
            () = cancel.cancelled() => {
                lock(&self.pending).remove(&id);
                lock(&self.options).remove(&id);
                let provider_stopped_waiting = signal.is_some_and(CallSignal::provider_stopped_waiting);
                self.emit(RuntimeEvent::RequestCancelled { id: json!(id), provider_stopped_waiting });
                Err("The provider cancelled the request.".into())
            }
        }
    }
}

struct Host {
    shared: Arc<Shared>,
    connection: OnceCell<Result<Arc<MspConnection>, ClientFailure>>,
    threads: Mutex<HashMap<String, Arc<MuseThread>>>,
    bridge: McpBridge,
    granted_mcp: AtomicBool,
    scope: CancellationToken,
    closing: AtomicBool,
}

impl Host {
    fn new(shared: Arc<Shared>) -> Arc<Self> {
        Arc::new(Self {
            shared,
            connection: OnceCell::new(),
            threads: Mutex::default(),
            bridge: McpBridge::new(),
            granted_mcp: AtomicBool::new(false),
            scope: CancellationToken::new(),
            closing: AtomicBool::new(false),
        })
    }

    async fn ensure(self: &Arc<Self>) -> Result<Arc<MspConnection>, ClientFailure> {
        let host = Arc::clone(self);
        self.connection.get_or_init(|| async move { host.launch().await }).await.clone()
    }

    async fn launch(self: &Arc<Self>) -> Result<Arc<MspConnection>, ClientFailure> {
        let shared = &self.shared;
        if let Some(key) = &shared.api_key {
            lock(&shared.secrets).push(key.clone());
        }
        let env = spawn_environment(&shared.cli, &(shared.extra_env)(), shared.api_key.as_deref());
        let mut connection = MspConnection::spawn(
            &shared.cli,
            &["serve", "--trust-workspace", "--disable-sandbox"],
            env,
            json!({ "requestedCapabilities": ["sessionMcp"] }),
            shared.request_timeout,
            shared.confinement.as_ref(),
        )
        .await?;
        if shared.stopping.load(Ordering::SeqCst) {
            connection.close().await;
            return Err(failure("error.provider.museStartStopped"));
        }
        let schema_version = connection.result.get("schema").and_then(|schema| schema.get("version")).and_then(Value::as_i64);
        if schema_version != Some(1) {
            connection.close().await;
            return Err(failure("error.provider.museProtocolVersion"));
        }
        if str_of(&connection.result, "sessionDurability") == Some("ephemeral") {
            connection.close().await;
            return Err(failure("error.provider.museHistoryRequired"));
        }
        let granted = connection
            .result
            .get("grantedCapabilities")
            .and_then(Value::as_array)
            .is_some_and(|granted| granted.iter().any(|entry| entry.as_str() == Some("sessionMcp")));
        self.granted_mcp.store(granted, Ordering::SeqCst);
        let incoming = connection.incoming.take();
        let diagnostics = connection.diagnostics.take();
        let connection = Arc::new(connection);
        if let Some(diagnostics) = diagnostics {
            let shared = Arc::clone(&self.shared);
            let watched = Arc::downgrade(self);
            forward_then_exit(
                Arc::clone(&connection.process),
                diagnostics,
                move |message| {
                    let during_stop = shared.stopping.load(Ordering::SeqCst);
                    shared.emit(RuntimeEvent::Diagnostic { message: shared.redact(&message), during_stop, stderr: true });
                },
                move |_| {
                    if let Some(host) = watched.upgrade()
                        && !host.closing.load(Ordering::SeqCst)
                        && !host.shared.stopping.load(Ordering::SeqCst)
                    {
                        host.shared.fail();
                    }
                },
            );
        }
        if let Some(mut incoming) = incoming {
            let host = Arc::clone(self);
            let peer = connection.peer.clone();
            tokio::spawn(async move {
                while let Some(message) = incoming.recv().await {
                    match message {
                        Incoming::Notification { method, params } => {
                            let shared = &host.shared;
                            if shared.stopping.load(Ordering::SeqCst) || !shared.running.load(Ordering::SeqCst) {
                                continue;
                            }
                            if host.notification(&method, &params, false).await.is_err() {
                                shared.fail();
                            }
                        }
                        Incoming::Request { id, method, .. } => {
                            if method == "approval/request" || method == "userInput/request" {
                                let _ = peer.respond(id, json!({}));
                            } else {
                                let _ = peer.respond_error(id, -32603, &text("error.provider.museRequestUnsupported"));
                            }
                        }
                        Incoming::Closed(_) => {
                            if !host.closing.load(Ordering::SeqCst) && !host.shared.stopping.load(Ordering::SeqCst) {
                                host.shared.fail();
                            }
                            break;
                        }
                    }
                }
            });
        }
        Ok(connection)
    }

    async fn read(self: &Arc<Self>, method: &str, params: Value) -> Result<Value, ClientFailure> {
        let connection = self.ensure().await?;
        let timeout = self.shared.request_timeout;
        match tokio::time::timeout(timeout, connection.request(method, params, timeout)).await {
            Ok(result) => result,
            Err(_) => Err(ClientFailure::Timeout { provider_name: "Muse".into(), method: method.into() }),
        }
    }

    async fn command(self: &Arc<Self>, method: &str, params: Value, command_id: Option<String>) -> Result<Value, ClientFailure> {
        let connection = self.ensure().await?;
        let command_id = command_id.unwrap_or_else(uuid_v7);
        let mut record = params.as_object().cloned().unwrap_or_default();
        record.insert("commandId".into(), json!(command_id));
        let ack = connection.request(method, Value::Object(record), Duration::from_secs(24 * 3600)).await?;
        if let Some(echo) = ack.get("commandId")
            && echo.as_str() != Some(command_id.as_str())
        {
            return Err(ClientFailure::Other(format!("{method} ack commandId {echo} did not echo {command_id}")));
        }
        Ok(ack)
    }

    fn thread(&self, params: &Value) -> Result<Arc<MuseThread>, ClientFailure> {
        let id = required(params, "threadId")?;
        lock(&self.threads).get(&id).cloned().ok_or_else(|| failure("error.provider.museUnknownSession"))
    }

    fn can_release(&self) -> bool {
        lock(&self.threads).values().all(|thread| lock(&thread.state).turn.is_none())
    }

    async fn open_thread(self: &Arc<Self>, params: &Value, resume: bool) -> Result<Value, ClientFailure> {
        self.ensure().await?;
        let id = if resume { required(params, "threadId")? } else { uuid_v7() };
        let held = lock(&self.threads).get(&id).cloned();
        if let Some(held) = held {
            if let Some(instructions) = str_of(params, "developerInstructions") {
                lock(&held.state).instructions = instructions.to_string();
            }
            lock(&self.shared.turn_context).set(&id, params, true);
            return Ok(json!({ "thread": { "id": id } }));
        }
        let cwd = required(params, "cwd")?;
        let tools: Vec<ToolNamespace> = params
            .get("dynamicTools")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|value| is_namespace(value))
            .filter_map(ToolNamespace::from_value)
            .collect();
        let reader = Arc::downgrade(self);
        let thread_key = id.clone();
        let active: ActiveTurn = Arc::new(move || {
            let host = reader.upgrade()?;
            let thread = lock(&host.threads).get(&thread_key).cloned()?;
            let state = lock(&thread.state);
            state.turn.as_ref().map(|turn| turn.id.clone())
        });
        let shared = Arc::clone(&self.shared);
        let caller: ToolCaller = Arc::new(move |call: BridgeCall, signal: CallSignal, detach: Option<u64>, _subagent: bool| {
            let shared = Arc::clone(&shared);
            Box::pin(async move {
                let cancel = CancellationToken::new();
                let watched = cancel.clone();
                let watcher = signal.clone();
                tokio::spawn(async move {
                    watcher.aborted().await;
                    watched.cancel();
                });
                let value = shared.call_app("item/tool/call", call.to_value(), cancel, detach, Some(&signal)).await?;
                if value.get("success").is_some_and(Value::is_boolean) && value.get("contentItems").is_some_and(Value::is_array) {
                    Ok(value)
                } else {
                    Err(text("error.provider.museInvalidToolResult"))
                }
            })
        });
        let session = self.bridge.create_session(&id, tools, active, caller, None).await.map_err(ClientFailure::Other)?;
        let servers = session.servers();
        for server in &servers {
            for header in server.get("headers").and_then(Value::as_array).into_iter().flatten() {
                if let Some(value) = str_of(header, "value") {
                    lock(&self.shared.secrets).push(value.to_string());
                }
            }
        }
        let mut mcp_servers = Map::new();
        // The user's MCP servers (`acpMcpServers(usableMcpServers(...))`), optional for the session.
        if let Some(source) = &self.shared.mcp {
            let agent_id = str_of(params, "codebotAgentId").map(str::to_string);
            let computer_use = params.get("computerUse") != Some(&Value::Bool(false));
            let usable = match source.usable(agent_id, computer_use).await {
                Ok(usable) => usable,
                Err(error) => {
                    session.close();
                    return Err(ClientFailure::Other(error));
                }
            };
            lock(&self.shared.secrets).extend(source.secret_values());
            let handoff = codebot_providers::acp_mcp::acp_mcp_servers(&usable, &[], &Default::default());
            source.report_drops("muse", &Value::Array(handoff.dropped));
            for server in &handoff.servers {
                let pairs = |key: &str| -> Map<String, Value> {
                    server
                        .get(key)
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(|pair| Some((str_of(pair, "name")?.to_string(), json!(str_of(pair, "value")?))))
                        .collect()
                };
                for list in ["headers", "env"] {
                    for (name, value) in pairs(list) {
                        let value = value.as_str().unwrap_or_default();
                        if !codebot_mcp::redaction::is_inherited_profile_value(&name, value) {
                            lock(&self.shared.secrets).push(value.to_string());
                        }
                    }
                }
                let name = str_of(server, "name").unwrap_or_default().to_string();
                let entry = if server.get("url").is_some() {
                    json!({ "transport": "streamableHttp", "mode": "optional", "url": server["url"], "headers": pairs("headers") })
                } else {
                    json!({ "transport": "stdio", "mode": "optional", "command": server["command"], "args": server["args"], "env": pairs("env") })
                };
                mcp_servers.insert(name, entry);
            }
        }
        for server in &servers {
            let headers: Map<String, Value> = server
                .get("headers")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|header| Some((str_of(header, "name")?.to_string(), json!(str_of(header, "value")?))))
                .collect();
            mcp_servers.insert(
                str_of(server, "name").unwrap_or_default().to_string(),
                json!({ "transport": "streamableHttp", "mode": "required", "url": server.get("url").cloned().unwrap_or(Value::Null), "headers": headers }),
            );
        }
        if !mcp_servers.is_empty() && !self.granted_mcp.load(Ordering::SeqCst) {
            session.close();
            return Err(failure("error.provider.museMcpRequired"));
        }
        let roots = params
            .get("runtimeWorkspaceRoots")
            .and_then(Value::as_array)
            .map(|roots| roots.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default();
        let thread = Arc::new(MuseThread {
            id: id.clone(),
            cwd: cwd.clone(),
            roots,
            mcp: session,
            state: Mutex::new(ThreadState {
                instructions: str_of(params, "developerInstructions").unwrap_or_default().to_string(),
                instructions_sent: None,
                turn: None,
                approvals: HashMap::new(),
                replayed: HashSet::new(),
            }),
        });
        lock(&self.threads).insert(id.clone(), Arc::clone(&thread));
        let model = str_of(params, "model").filter(|model| !model.is_empty() && *model != "default");
        let mut request = json!({ "sessionId": id, "config": { "mcpServers": mcp_servers } });
        if resume {
            request["excludeItems"] = json!(true);
        } else {
            request["workspaceRoot"] = json!(cwd);
            request["providerId"] = json!("meta");
            request["approvalMode"] = json!("promptUnmatched");
            if let Some(model) = model {
                request["modelId"] = json!(model);
            }
        }
        let opened = self.command(if resume { "session/resume" } else { "session/start" }, request, None).await;
        let session_id = opened.as_ref().ok().and_then(|value| value.get("session")).and_then(|session| str_of(session, "sessionId")).map(str::to_string);
        let result = match (opened, session_id) {
            (Err(error), _) => Err(error),
            (Ok(_), None) => Err(invalid()),
            (Ok(_), Some(session)) if session != id => Err(failure("error.provider.museSessionMismatch")),
            (Ok(_), Some(_)) => Ok(()),
        };
        if let Err(error) = result {
            thread.mcp.close();
            lock(&self.threads).remove(&id);
            return Err(error);
        }
        lock(&self.shared.turn_context).set(&id, params, resume);
        Ok(json!({ "thread": { "id": id } }))
    }

    async fn start_turn(self: &Arc<Self>, params: &Value, compact: bool) -> Result<Value, ClientFailure> {
        let thread = self.thread(params)?;
        if lock(&thread.state).turn.is_some() {
            return Err(failure("error.provider.museBusy"));
        }
        self.ensure().await?;
        if let Some(model) = str_of(params, "model").filter(|model| !model.is_empty() && *model != "default") {
            self.command("session/setModel", json!({ "sessionId": thread.id, "model": { "modelId": model, "providerId": "meta" } }), None)
                .await?;
        }
        let mut input = if compact { Vec::new() } else { muse_prompt(params).await? };
        let send_instructions = {
            let state = lock(&thread.state);
            !compact && !state.instructions.is_empty() && state.instructions_sent.as_deref() != Some(state.instructions.as_str())
        };
        if send_instructions {
            lock(&self.shared.turn_context).resend(&thread.id);
        }
        let command = input.first().is_some_and(|first| str_of(first, "type") == Some("text") && str_of(first, "text").is_some_and(|text| text.starts_with('/')));
        if !compact {
            let context = lock(&self.shared.turn_context).take(&thread.id, command, &process_redactor());
            for (index, text) in context.into_iter().enumerate() {
                input.insert(index, json!({ "type": "text", "text": text }));
            }
        }
        if send_instructions {
            let mut state = lock(&thread.state);
            input.insert(0, json!({ "type": "text", "text": state.instructions }));
            state.instructions_sent = Some(state.instructions.clone());
        }
        let roots = if compact { Vec::new() } else { workspace_roots(std::iter::once(thread.cwd.clone()).chain(thread.roots.iter().cloned())) };
        let id = uuid_v7();
        lock(&thread.state).turn = Some(MuseTurn { id: id.clone(), compact, items: HashMap::new(), delta_pending: HashMap::new() });
        self.shared.notify("turn/started", json!({ "threadId": thread.id, "turn": { "id": id, "status": "inProgress" } }));
        let mut request = json!({ "sessionId": thread.id });
        if !compact {
            request["input"] = Value::Array(input);
            request["workspaceRoots"] = json!(roots);
            request["ifBusy"] = json!("queue");
            if let Some(effort) = str_of(params, "effort").filter(|effort| !effort.is_empty()) {
                request["reasoningEffort"] = json!(effort);
            }
        }
        let result = match self.command(if compact { "session/compact" } else { "turn/start" }, request, Some(id.clone())).await {
            Ok(result) => result,
            Err(error) => {
                if lock(&thread.state).turn.as_ref().is_some_and(|turn| turn.id == id) {
                    self.finish(&thread, "failed");
                }
                return Err(error);
            }
        };
        if compact {
            if str_of(&result, "status") != Some("accepted") {
                self.finish(&thread, "failed");
                return Err(failure("error.provider.museCompactRejected"));
            }
        } else if str_of(&result, "turnId") != Some(id.as_str()) {
            self.shared.fail();
            return Err(failure("error.provider.museTurnMismatch"));
        }
        Ok(json!({ "turn": { "id": id, "status": "inProgress" } }))
    }

    fn stream_delta(&self, turn: &mut MuseTurn, item_id: &str, field: &str, delta: &str) -> String {
        let key = format!("{item_id}:{field}");
        let joined = format!("{}{delta}", turn.delta_pending.get(&key).cloned().unwrap_or_default());
        let redacted = self.shared.redact(&joined);
        let chars: Vec<char> = redacted.chars().collect();
        let mut held = 0;
        for secret in self.shared.redaction_values() {
            let secret_len = secret.chars().count();
            let mut length = (secret_len.saturating_sub(1)).min(chars.len());
            while length > held {
                let tail: String = chars[chars.len() - length..].iter().collect();
                if secret.starts_with(&tail) {
                    held = length;
                    break;
                }
                length -= 1;
            }
        }
        if held > 0 {
            turn.delta_pending.insert(key, chars[chars.len() - held..].iter().collect());
        } else {
            turn.delta_pending.remove(&key);
        }
        chars[..chars.len() - held].iter().collect()
    }

    fn public_item(&self, item: &Value, turn: Option<&mut MuseTurn>) -> Value {
        let mut turn = turn.filter(|_| str_of(item, "status") == Some("inProgress"));
        let item_id = str_of(item, "itemId").unwrap_or_default().to_string();
        let mut redact = |value: &str, field: &str| -> String {
            match turn.as_deref_mut() {
                Some(turn) => {
                    turn.delta_pending.remove(&format!("{item_id}:{field}"));
                    self.stream_delta(turn, &item_id, field, value)
                }
                None => self.shared.redact(value),
            }
        };
        let mut shown = item.as_object().cloned().unwrap_or_default();
        let tool = str_of(item, "tool").or_else(|| str_of(item, "kind")).unwrap_or_default().to_string();
        shown.insert("tool".into(), json!(self.shared.redact(&tool)));
        for (key, field) in [("text", "text"), ("args", "args"), ("visibleOutput", "output"), ("commandText", "commandText"), ("failureReason", "failureReason")] {
            if let Some(value) = str_of(item, key) {
                let value = redact(value, field);
                shown.insert(key.into(), json!(value));
            }
        }
        if let Some(summary) = item.get("summary").and_then(Value::as_array) {
            let values: Vec<Value> = summary
                .iter()
                .enumerate()
                .map(|(index, value)| json!(redact(value.as_str().unwrap_or_default(), &format!("summary.{index}"))))
                .collect();
            shown.insert("summary".into(), Value::Array(values));
        }
        muse_thread_item(&Value::Object(shown))
    }

    fn publish(&self, thread: &MuseThread, item: &Value) {
        let mut state = lock(&thread.state);
        let Some(turn) = state.turn.as_mut() else { return };
        let item_turn = str_of(item, "turnId").filter(|id| !id.is_empty());
        if item_turn.is_some_and(|id| id != turn.id) && !turn.compact {
            return;
        }
        let item_id = str_of(item, "itemId").unwrap_or_default().to_string();
        if turn.items.get(&item_id).is_some_and(|old| revision(old) >= revision(item)) {
            return;
        }
        turn.items.insert(item_id.clone(), item.clone());
        let in_progress = str_of(item, "status") == Some("inProgress");
        if !in_progress {
            let prefix = format!("{item_id}:");
            turn.delta_pending.retain(|key, _| !key.starts_with(&prefix));
        }
        let turn_id = turn.id.clone();
        let shown = self.public_item(item, Some(turn));
        drop(state);
        self.shared.notify(
            if in_progress { "item/started" } else { "item/completed" },
            json!({ "threadId": thread.id, "turnId": turn_id, "item": shown }),
        );
    }

    fn finish(&self, thread: &MuseThread, status: &str) {
        let (turn, approvals) = {
            let mut state = lock(&thread.state);
            let Some(turn) = state.turn.take() else { return };
            if status == "failed" && !turn.compact {
                state.instructions_sent = None;
            }
            (turn, state.approvals.drain().map(|(_, token)| token).collect::<Vec<_>>())
        };
        if status == "failed" && !turn.compact {
            lock(&self.shared.turn_context).resend(&thread.id);
        }
        for token in approvals {
            token.cancel();
        }
        self.shared.notify("turn/completed", json!({ "threadId": thread.id, "turn": { "id": turn.id, "status": status } }));
    }

    fn turn_failure_text(&self, message: &str, unexplained: bool) -> String {
        static UNAVAILABLE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
        static CREDENTIAL: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
        let unavailable = UNAVAILABLE.get_or_init(|| regex::Regex::new(r"(?i)\bmodel\b.{0,80}\bdoes not exist or you lack access\b").expect("pattern"));
        let credential = CREDENTIAL.get_or_init(|| {
            regex::Regex::new(r"(?i)\b(?:40[123]|unauthori[sz]ed|forbidden|payment required|billing|invalid[ _-]?(?:api[ _-]?)?key|api[ _-]?key)\b").expect("pattern")
        });
        if unavailable.is_match(message) {
            let detail = codebot_providers::acp_flavor::shown_failure_detail(message);
            return text_with("error.provider.museModelUnavailable", &[("detail", Param::Text(&detail))]);
        }
        if self.shared.api_key.is_some() && (unexplained || credential.is_match(message)) {
            return text_with("error.provider.museSavedKeyFailed", &[("detail", Param::Text(message))]);
        }
        message.to_string()
    }

    fn notification(self: &Arc<Self>, method: &str, params: &Value, replay: bool) -> crate::providers::BoxFuture<Result<(), ClientFailure>> {
        let host = Arc::clone(self);
        let method = method.to_string();
        let params = params.clone();
        Box::pin(async move { host.handle(&method, &params, replay).await })
    }

    async fn handle(self: &Arc<Self>, method: &str, params: &Value, replay: bool) -> Result<(), ClientFailure> {
        let Some(id) = str_of(params, "sessionId") else { return Ok(()) };
        let Some(thread) = lock(&self.threads).get(id).cloned() else { return Ok(()) };
        if !replay
            && let Some(cursor) = str_of(params, "viewCursor")
            && lock(&thread.state).replayed.remove(cursor)
        {
            return Ok(());
        }
        match method {
            "view/gap" => {
                let mut after = required(params, "after")?;
                let next = required(params, "next")?;
                let mut visited = HashSet::new();
                while visited.insert(after.clone()) {
                    let page = self
                        .read("view/page", json!({ "sessionId": thread.id, "cursor": after, "direction": "forward", "limit": 100 }))
                        .await?;
                    let events = page.get("events").and_then(Value::as_array).ok_or_else(invalid)?.clone();
                    for event in events {
                        let event_params = event.get("params").cloned().unwrap_or(Value::Null);
                        let cursor = str_of(&event_params, "viewCursor").map(str::to_string);
                        if cursor.as_deref() == Some(next.as_str()) {
                            return Ok(());
                        }
                        if str_of(&event_params, "sessionId") != Some(thread.id.as_str()) {
                            return Err(failure("error.provider.museHistoryMismatch"));
                        }
                        self.notification(str_of(&event, "method").unwrap_or_default(), &event_params, true).await?;
                        if let Some(cursor) = cursor {
                            lock(&thread.state).replayed.insert(cursor);
                        }
                    }
                    match str_of(&page, "nextCursor") {
                        Some(cursor) => after = cursor.to_string(),
                        None => return Err(failure("error.provider.museRecoveryFailed")),
                    }
                }
                Err(failure("error.provider.museHistoryStalled"))
            }
            "approval/requested" | "approval/updated" => {
                let approval_id = str_of(params, "approvalId").ok_or_else(invalid)?.to_string();
                let source = params.get("currentRequirementId").and_then(|requirement| requirement.get("sourceIndex")).and_then(Value::as_i64).ok_or_else(invalid)?;
                let key = format!("{approval_id}:{source}");
                let token = {
                    let mut state = lock(&thread.state);
                    if state.approvals.contains_key(&key) {
                        return Ok(());
                    }
                    let prefix = format!("{approval_id}:");
                    state.approvals.retain(|previous, token| {
                        let stale = previous.starts_with(&prefix);
                        if stale {
                            token.cancel();
                        }
                        !stale
                    });
                    let token = self.scope.child_token();
                    state.approvals.insert(key, token.clone());
                    token
                };
                let host = Arc::clone(self);
                let approval = params.clone();
                tokio::spawn(async move {
                    if host.approve(&thread, &approval, token.clone()).await.is_err() && !token.is_cancelled() {
                        host.shared.fail();
                    }
                });
                Ok(())
            }
            "approval/resolved" => {
                let prefix = format!("{}:", str_of(params, "approvalId").unwrap_or_default());
                lock(&thread.state).approvals.retain(|key, token| {
                    let done = key.starts_with(&prefix);
                    if done {
                        token.cancel();
                    }
                    !done
                });
                Ok(())
            }
            "userInput/requested" => {
                let input_id = str_of(params, "userInputId").ok_or_else(invalid)?.to_string();
                let key = format!("input:{input_id}");
                let token = {
                    let mut state = lock(&thread.state);
                    if state.approvals.contains_key(&key) {
                        return Ok(());
                    }
                    let token = self.scope.child_token();
                    state.approvals.insert(key, token.clone());
                    token
                };
                let host = Arc::clone(self);
                let input = params.clone();
                tokio::spawn(async move {
                    if host.answer(&thread, &input, token.clone()).await.is_err() && !token.is_cancelled() {
                        host.shared.fail();
                    }
                });
                Ok(())
            }
            "userInput/settled" => {
                let key = format!("input:{}", str_of(params, "userInputId").unwrap_or_default());
                if let Some(token) = lock(&thread.state).approvals.remove(&key) {
                    token.cancel();
                }
                Ok(())
            }
            "item/started" | "item/updated" | "item/completed" => {
                let item = item_of(params)?;
                self.publish(&thread, &item);
                let kind = str_of(&item, "kind");
                let status = str_of(&item, "status");
                if kind == Some("compaction") && status == Some("completed") {
                    lock(&thread.state).instructions_sent = None;
                    lock(&self.shared.turn_context).resend(&thread.id);
                }
                let compacting = lock(&thread.state).turn.as_ref().is_some_and(|turn| turn.compact);
                if compacting && kind == Some("compaction") && status != Some("inProgress") {
                    let done = status == Some("completed") && str_of(&item, "outcome") != Some("noop");
                    self.finish(&thread, if done { "completed" } else { "failed" });
                }
                Ok(())
            }
            "item/delta" => {
                let (Some(item_id), Some(delta)) = (str_of(params, "itemId"), str_of(params, "delta")) else { return Ok(()) };
                let field = str_of(params, "field").unwrap_or("text");
                let mut state = lock(&thread.state);
                let Some(turn) = state.turn.as_mut() else { return Ok(()) };
                let Some(kind) = turn.items.get(item_id).and_then(|item| str_of(item, "kind")).map(str::to_string) else { return Ok(()) };
                let event = if kind == "agentMessage" && field == "text" {
                    "item/agentMessage/delta"
                } else if kind == "reasoning" {
                    "item/reasoning/summaryTextDelta"
                } else {
                    "item/commandExecution/outputDelta"
                };
                let safe = self.stream_delta(turn, item_id, if field == "visibleOutput" { "output" } else { field }, delta);
                let turn_id = turn.id.clone();
                drop(state);
                if !safe.is_empty() {
                    self.shared.notify(event, json!({ "threadId": thread.id, "turnId": turn_id, "itemId": item_id, "delta": safe, "summaryIndex": 0 }));
                }
                Ok(())
            }
            "session/tokenUsage" => {
                let turn_id = str_of(params, "turnId").ok_or_else(invalid)?;
                let total = params.get("cumulative").ok_or_else(invalid)?;
                let number = |key: &str| total.get(key).and_then(Value::as_f64);
                let (Some(input), Some(output)) = (number("promptTokens"), number("outputTokens")) else { return Err(invalid()) };
                self.shared.notify(
                    "codebot/usage",
                    json!({
                        "threadId": thread.id,
                        "turnId": turn_id,
                        "usage": {
                            "inputTokens": input,
                            "outputTokens": output,
                            "cachedReadTokens": number("cacheReadTokens").unwrap_or(0.0),
                            "cachedWriteTokens": number("cacheWriteTokens").unwrap_or(0.0),
                        },
                    }),
                );
                Ok(())
            }
            "turn/completed" => {
                let current = lock(&thread.state).turn.as_ref().filter(|turn| !turn.compact).map(|turn| turn.id.clone());
                let Some(current) = current else { return Ok(()) };
                let turn_id = str_of(params, "turnId").ok_or_else(invalid)?.to_string();
                let terminal = str_of(params, "terminal").ok_or_else(invalid)?.to_string();
                if turn_id != current {
                    return Ok(());
                }
                for item in self.history(&thread.id, None).await? {
                    self.publish(&thread, &item);
                }
                if terminal == "failed" {
                    let error = params.get("error").and_then(|error| str_of(error, "message"));
                    let reason = str_of(params, "reason");
                    let message = self.shared.redact(error.or(reason).map_or_else(|| text("error.provider.museTurnFailed"), str::to_string).as_str());
                    self.shared.notify(
                        "error",
                        json!({
                            "threadId": thread.id,
                            "turnId": turn_id,
                            "error": { "message": self.turn_failure_text(&message, error.is_none() && reason.is_none()) },
                            "willRetry": false,
                        }),
                    );
                }
                self.finish(&thread, terminal_status(&terminal));
                Ok(())
            }
            _ => Ok(()),
        }
    }

    async fn approve(self: &Arc<Self>, thread: &Arc<MuseThread>, approval: &Value, token: CancellationToken) -> Result<(), ClientFailure> {
        let subject = approval.get("subject").cloned().unwrap_or(Value::Null);
        let turn_id = lock(&thread.state).turn.as_ref().map(|turn| turn.id.clone());
        let response = self
            .shared
            .call_app(
                "item/commandExecution/requestApproval",
                json!({
                    "threadId": thread.id,
                    "turnId": turn_id,
                    "command": subject.get("command").cloned().unwrap_or(Value::Null),
                    "reason": str_of(&subject, "path").or_else(|| str_of(&subject, "kind")),
                }),
                token,
                None,
                None,
            )
            .await
            .map_err(ClientFailure::Other)?;
        let decision = str_of(&response, "decision");
        let accept = matches!(decision, Some("accept" | "approved"));
        let choices = approval.get("availableChoices").and_then(Value::as_array).cloned().unwrap_or_default();
        let find = |decision: &str, scope: Option<&str>| {
            choices.iter().find(|choice| str_of(choice, "decision") == Some(decision) && scope.is_none_or(|scope| str_of(choice, "scope") == Some(scope))).cloned()
        };
        let choice = if accept { find("approved", Some("once")) } else { find("denied", None).or_else(|| find("abort", None)) };
        let Some(choice) = choice else { return Err(failure("error.provider.museApprovalUnavailable")) };
        self.command(
            "approval/decide",
            json!({
                "sessionId": thread.id,
                "approvalId": approval.get("approvalId"),
                "requirementId": approval.get("currentRequirementId"),
                "choiceId": choice.get("choiceId"),
            }),
            None,
        )
        .await
        .map(|_| ())
    }

    async fn answer(self: &Arc<Self>, thread: &Arc<MuseThread>, input: &Value, token: CancellationToken) -> Result<(), ClientFailure> {
        let questions = input.get("questions").and_then(Value::as_array).cloned().unwrap_or_default();
        let shown: Vec<Value> = questions
            .iter()
            .map(|question| {
                let mut entry = question.as_object().cloned().unwrap_or_default();
                let label = format!(
                    "{} {} {}",
                    str_of(question, "id").unwrap_or_default(),
                    str_of(question, "header").unwrap_or_default(),
                    str_of(question, "question").unwrap_or_default()
                );
                entry.insert("isOther".into(), json!(true));
                entry.insert("isSecret".into(), json!(codebot_runtime::attention_prompts::secret_elicitation_field(&label, None)));
                Value::Object(entry)
            })
            .collect();
        let turn_id = lock(&thread.state).turn.as_ref().map(|turn| turn.id.clone());
        let result = self
            .shared
            .call_app("item/tool/requestUserInput", json!({ "threadId": thread.id, "turnId": turn_id, "questions": shown }), token, None, None)
            .await
            .map_err(ClientFailure::Other)?;
        let raw = result.get("answers").filter(|answers| answers.is_object()).cloned().unwrap_or_else(|| json!({}));
        let answers: Vec<Value> = questions
            .iter()
            .map(|question| {
                let question_id = str_of(question, "id").unwrap_or_default();
                let values: Vec<String> = raw
                    .get(question_id)
                    .and_then(|entry| entry.get("answers"))
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect();
                let labels: Vec<&str> = question.get("options").and_then(Value::as_array).into_iter().flatten().filter_map(|option| str_of(option, "label")).collect();
                let selected: Vec<String> = values.iter().filter(|value| labels.contains(&value.as_str())).cloned().collect();
                let free_text = values.iter().filter(|value| !selected.contains(value)).cloned().collect::<Vec<_>>().join("\n");
                let mut answer = Map::new();
                answer.insert("questionId".into(), json!(question_id));
                if !selected.is_empty() {
                    let single = question.get("selection").and_then(|selection| str_of(selection, "mode")) == Some("single");
                    if single {
                        answer.insert("selectedLabel".into(), json!(selected[0]));
                    } else {
                        answer.insert("selectedLabels".into(), json!(selected));
                    }
                }
                if !free_text.is_empty() {
                    answer.insert(if selected.is_empty() { "freeText" } else { "note" }.into(), json!(free_text));
                }
                Value::Object(answer)
            })
            .collect();
        self.command("userInput/answer", json!({ "sessionId": thread.id, "userInputId": input.get("userInputId"), "answers": answers }), None)
            .await
            .map(|_| ())
    }

    async fn history(self: &Arc<Self>, id: &str, mut terminals: Option<&mut Vec<(String, String)>>) -> Result<Vec<Value>, ClientFailure> {
        let result = self.read("session/read", json!({ "sessionId": id, "excludeItems": false })).await?;
        if result.get("session").and_then(|session| str_of(session, "sessionId")) != Some(id) {
            return Err(failure("error.provider.museHistoryOwner"));
        }
        let history = result.get("history").filter(|history| history.is_object()).ok_or_else(|| failure("error.provider.museHistoryMissing"))?;
        if terminals.is_none() {
            if let Some(items) = history.get("items").and_then(Value::as_array) {
                return Ok(items.iter().filter(|item| is_item(item)).cloned().collect());
            }
            let snapshot = history.get("snapshot");
            if str_of(history, "mode") == Some("snapshot")
                && snapshot.and_then(|snapshot| snapshot.get("schemaVersion")).and_then(Value::as_i64) == Some(1)
                && let Some(items) = snapshot.and_then(|snapshot| snapshot.get("state")).and_then(|state| state.get("items")).and_then(Value::as_array)
            {
                return Ok(items.iter().filter(|item| is_item(item)).cloned().collect());
            }
        }
        let mut order: Vec<String> = Vec::new();
        let mut items: HashMap<String, Value> = HashMap::new();
        let mut cursors = HashSet::new();
        let mut cursor: Option<String> = None;
        loop {
            let mut request = json!({ "sessionId": id, "limit": 100, "direction": "forward" });
            if let Some(cursor) = &cursor {
                request["cursor"] = json!(cursor);
            }
            let page = self.read("view/page", request).await?;
            for event in page.get("events").and_then(Value::as_array).ok_or_else(invalid)? {
                let params = event.get("params").cloned().unwrap_or(Value::Null);
                if str_of(&params, "sessionId") != Some(id) {
                    return Err(failure("error.provider.museHistoryMismatch"));
                }
                let method = str_of(event, "method").unwrap_or_default();
                if method == "turn/completed"
                    && let Some(terminals) = terminals.as_deref_mut()
                {
                    let turn = str_of(&params, "turnId").ok_or_else(invalid)?.to_string();
                    let terminal = str_of(&params, "terminal").ok_or_else(invalid)?;
                    terminals.retain(|(known, _)| *known != turn);
                    terminals.push((turn, terminal_status(terminal).to_string()));
                }
                if matches!(method, "item/started" | "item/updated" | "item/completed") {
                    let item = item_of(&params)?;
                    let item_id = str_of(&item, "itemId").unwrap_or_default().to_string();
                    match items.get(&item_id) {
                        Some(previous) if revision(&item) <= revision(previous) => {}
                        Some(_) => {
                            items.insert(item_id, item);
                        }
                        None => {
                            order.push(item_id.clone());
                            items.insert(item_id, item);
                        }
                    }
                }
            }
            cursor = str_of(&page, "nextCursor").map(str::to_string);
            match &cursor {
                Some(next) if !cursors.insert(next.clone()) => return Err(failure("error.provider.museHistoryStalled")),
                Some(_) => {}
                None => break,
            }
        }
        Ok(order.into_iter().filter_map(|id| items.remove(&id)).collect())
    }

    async fn read_history(self: &Arc<Self>, request: &Value) -> Result<Value, ClientFailure> {
        let thread_id = required(request, "threadId")?;
        let mut terminals: Vec<(String, String)> = Vec::new();
        let items = self.history(&thread_id, Some(&mut terminals)).await?;
        let mut order: Vec<String> = Vec::new();
        let mut turns: HashMap<String, Vec<Value>> = HashMap::new();
        for item in items {
            let Some(turn_id) = str_of(&item, "turnId").filter(|id| !id.is_empty()).map(str::to_string) else { continue };
            if !turns.contains_key(&turn_id) {
                order.push(turn_id.clone());
            }
            turns.entry(turn_id).or_default().push(item);
        }
        for (turn_id, _) in &terminals {
            if !turns.contains_key(turn_id) {
                order.push(turn_id.clone());
                turns.insert(turn_id.clone(), Vec::new());
            }
        }
        let full = str_of(request, "items") == Some("full");
        let fragments: Vec<Value> = order
            .iter()
            .rev()
            .map(|turn_id| {
                let mut fragment = Map::new();
                fragment.insert("turnId".into(), json!(turn_id));
                if let Some((_, status)) = terminals.iter().find(|(known, _)| known == turn_id) {
                    fragment.insert("status".into(), json!(status));
                }
                let items: Vec<Value> = if full {
                    turns.get(turn_id).into_iter().flatten().map(|item| self.public_item(item, None)).collect()
                } else {
                    Vec::new()
                };
                fragment.insert("items".into(), Value::Array(items));
                fragment.insert("complete".into(), json!(true));
                Value::Object(fragment)
            })
            .collect();
        Ok(Value::Array(fragments))
    }

    async fn close(&self) {
        self.closing.store(true, Ordering::SeqCst);
        self.scope.cancel();
        let threads: Vec<Arc<MuseThread>> = lock(&self.threads).drain().map(|(_, thread)| thread).collect();
        for thread in threads {
            for (_, token) in lock(&thread.state).approvals.drain() {
                token.cancel();
            }
            thread.mcp.close();
        }
        if let Some(Ok(connection)) = self.connection.get() {
            connection.close().await;
        }
        self.bridge.close().await;
    }
}

fn terminal_status(terminal: &str) -> &'static str {
    match terminal {
        "completed" => "completed",
        "cancelled" => "interrupted",
        _ => "failed",
    }
}

/// `extraEnv: () => ({ ...context.agentEnvironment?.() })` and the variables of the provider, read at each start.
pub(super) fn environment(context: &dyn ProviderContext) -> EnvironmentSource {
    let agent = context.agent_environment_reader(AgentGitConfig::Parameters);
    let variables = context.provider_environment("muse");
    Arc::new(move || agent().into_iter().chain(variables.iter().cloned()).collect())
}

pub struct MuseRuntimeClient {
    shared: Arc<Shared>,
    root: Arc<Host>,
    children: Mutex<HashMap<String, Arc<Host>>>,
    opening: Mutex<Vec<Arc<Host>>>,
    events: Mutex<Option<mpsc::UnboundedReceiver<RuntimeEvent>>>,
}

impl MuseRuntimeClient {
    pub fn create(cli: &cli::CliInfo, request_timeout: Duration, context: &dyn ProviderContext) -> Self {
        let (sender, events) = mpsc::unbounded_channel();
        let shared = Arc::new(Shared {
            cli: cli.clone(),
            request_timeout,
            api_key: context.api_key("muse"),
            extra_env: environment(context),
            confinement: context.confinement(),
            out: Mutex::new(Some(sender)),
            pending: Mutex::default(),
            options: Mutex::default(),
            running: AtomicBool::new(false),
            stopping: AtomicBool::new(false),
            reported_unknown_auth: AtomicBool::new(false),
            turn_context: Mutex::new(TurnContext::new()),
            secrets: Mutex::default(),
            mcp: context.mcp_servers(),
        });
        Self {
            root: Host::new(Arc::clone(&shared)),
            shared,
            children: Mutex::default(),
            opening: Mutex::default(),
            events: Mutex::new(Some(events)),
        }
    }

    fn child_of(&self, params: &Value) -> Option<Arc<Host>> {
        let id = str_of(params, "threadId")?;
        lock(&self.children).get(id).cloned()
    }

    async fn open_owned(&self, params: &Value, resume: bool) -> Result<Value, ClientFailure> {
        let child = Host::new(Arc::clone(&self.shared));
        lock(&self.opening).push(Arc::clone(&child));
        let opened = child.open_thread(params, resume).await;
        lock(&self.opening).retain(|known| !Arc::ptr_eq(known, &child));
        let opened = match opened {
            Ok(_) if self.shared.stopping.load(Ordering::SeqCst) => Err(failure("error.provider.museStopped")),
            other => other,
        };
        match opened {
            Ok(response) => {
                let id = response.get("thread").and_then(|thread| str_of(thread, "id")).unwrap_or_default().to_string();
                lock(&self.children).insert(id, child);
                Ok(response)
            }
            Err(error) => {
                child.close().await;
                Err(error)
            }
        }
    }

    async fn dispatch(&self, method: &str, params: Value) -> Result<Value, ClientFailure> {
        let child = self.child_of(&params);
        let host = match (&child, method) {
            (Some(child), method) if method != "thread/resume" => Arc::clone(child),
            _ => Arc::clone(&self.root),
        };
        let owned = child.is_some();
        match method {
            "initialize" => {
                host.ensure().await?;
                Ok(json!({}))
            }
            "account/read" => {
                let verified = read_account(&self.shared.cli, self.shared.api_key.clone(), (self.shared.extra_env)()).await.ok();
                if verified.is_none() && !self.shared.reported_unknown_auth.swap(true, Ordering::SeqCst) {
                    self.shared.emit(RuntimeEvent::Diagnostic { message: UNVERIFIED_NOTE.into(), during_stop: false, stderr: false });
                }
                let status = verified.clone().unwrap_or_else(|| json!({ "authenticated": true, "email": null, "planType": null }));
                let account = if status.get("authenticated") == Some(&Value::Bool(true)) {
                    json!({
                        "type": if verified.is_some() { "muse" } else { "muse-unverified" },
                        "email": status.get("email").cloned().unwrap_or(Value::Null),
                        "planType": status.get("planType").cloned().unwrap_or(Value::Null),
                    })
                } else {
                    Value::Null
                };
                Ok(json!({ "account": account, "requiresOpenaiAuth": false }))
            }
            "account/rateLimits/read" => Ok(json!({ "rateLimits": null, "rateLimitsByLimitId": null })),
            "plugin/list" => Ok(json!({ "marketplaces": [] })),
            "model/list" => {
                let catalog = host.read("model/list", json!({})).await?;
                if str_of(&catalog, "providerId").ok_or_else(invalid)? != "meta" {
                    return Err(failure("error.provider.museUnexpectedProvider"));
                }
                let data: Vec<Value> = catalog
                    .get("models")
                    .and_then(Value::as_array)
                    .ok_or_else(invalid)?
                    .iter()
                    .filter(|row| str_of(row, "providerId") == Some("meta"))
                    .map(|row| {
                        let efforts: Vec<Value> = match row.get("variants").and_then(Value::as_array) {
                            Some(variants) => variants.iter().map(|effort| json!({ "reasoningEffort": effort })).collect(),
                            None => ["low", "medium", "high", "xhigh", "max"].iter().map(|effort| json!({ "reasoningEffort": effort })).collect(),
                        };
                        json!({
                            "model": row.get("modelId"),
                            "displayName": row.get("displayLabel"),
                            "defaultReasoningEffort": str_of(row, "defaultReasoningEffort").unwrap_or("high"),
                            "supportedReasoningEfforts": efforts,
                        })
                    })
                    .collect();
                Ok(json!({ "data": data }))
            }
            "thread/start" => self.open_owned(&params, false).await,
            "thread/resume" => match child {
                Some(child) => child.open_thread(&params, true).await,
                None => self.open_owned(&params, true).await,
            },
            "thread/read" => {
                let id = required(&params, "threadId")?;
                let mut turns: Vec<Value> = Vec::new();
                if params.get("includeTurns") == Some(&Value::Bool(true)) {
                    let fragments = host.read_history(&json!({ "threadId": id, "items": "full" })).await?;
                    for fragment in fragments.as_array().into_iter().flatten() {
                        let mut turn = Map::new();
                        turn.insert("id".into(), fragment.get("turnId").cloned().unwrap_or(Value::Null));
                        if let Some(status) = fragment.get("status") {
                            turn.insert("status".into(), status.clone());
                        }
                        turn.insert("items".into(), fragment.get("items").cloned().unwrap_or_else(|| json!([])));
                        turns.insert(0, Value::Object(turn));
                    }
                }
                Ok(json!({ "thread": { "id": id, "turns": turns } }))
            }
            "turn/start" if owned => host.start_turn(&params, false).await,
            "thread/compact/start" if owned => host.start_turn(&params, true).await,
            "turn/interrupt" if owned => {
                let thread = host.thread(&params)?;
                let turn = lock(&thread.state).turn.as_ref().map(|turn| turn.id.clone());
                if let Some(turn) = turn {
                    host.command("turn/interrupt", json!({ "sessionId": thread.id, "turnId": turn }), None).await?;
                }
                Ok(json!({}))
            }
            "turn/steer" if owned => {
                let thread = host.thread(&params)?;
                let turn = lock(&thread.state).turn.as_ref().map(|turn| turn.id.clone());
                let Some(turn) = turn else { return Err(failure("error.provider.museNoActiveTurn")) };
                let input = muse_prompt(&params).await?;
                host.command("turn/steer", json!({ "sessionId": thread.id, "expectedTurnId": turn, "input": input }), None).await?;
                Ok(json!({ "turn": { "id": turn, "status": "inProgress" }, "turnId": turn }))
            }
            "turn/start" | "thread/compact/start" | "turn/interrupt" | "turn/steer" => Err(failure("error.provider.museUnknownSession")),
            other => Err(ClientFailure::Other(text_with("error.provider.museMethodUnsupported", &[("method", Param::Text(other))]))),
        }
    }

    fn all_hosts(&self) -> Vec<Arc<Host>> {
        let mut hosts: Vec<Arc<Host>> = lock(&self.children).values().cloned().collect();
        hosts.extend(lock(&self.opening).iter().cloned());
        hosts
    }
}

#[async_trait]
impl RuntimeClient for MuseRuntimeClient {
    fn provider(&self) -> &str {
        "muse"
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities { provider: "muse".into(), context_compaction: Some(ContextCompaction::Events), turn_context: true, ..Capabilities::default() }
    }

    fn running(&self) -> bool {
        self.shared.running.load(Ordering::SeqCst)
    }

    fn start(&self) -> Result<(), String> {
        self.shared.running.store(true, Ordering::SeqCst);
        Ok(())
    }

    async fn request(&self, method: &str, params: Value, timeout: Option<Duration>) -> Result<Value, ClientFailure> {
        if !self.running() {
            return Err(failure("error.provider.museStopped"));
        }
        let limit = timeout.unwrap_or(self.shared.request_timeout);
        match tokio::time::timeout(limit, self.dispatch(method, params)).await {
            Ok(result) => result,
            Err(_) => Err(ClientFailure::Timeout { provider_name: "Muse".into(), method: method.into() }),
        }
    }

    fn notify(&self, _method: &str, _params: Option<Value>) {}

    fn respond(&self, id: &Value, result: Value) {
        let key = id.as_str().map_or_else(|| id.to_string(), str::to_string);
        if let Some(sender) = lock(&self.shared.pending).remove(&key) {
            let _ = sender.send(Ok(result));
        }
    }

    fn respond_error(&self, id: &Value, _code: i64, message: &str, _data: Option<Value>) {
        let key = id.as_str().map_or_else(|| id.to_string(), str::to_string);
        if let Some(sender) = lock(&self.shared.pending).remove(&key) {
            let _ = sender.send(Err(message.to_string()));
        }
    }

    fn take_request_options(&self, id: &Value) -> RequestOptions {
        let key = id.as_str().map_or_else(|| id.to_string(), str::to_string);
        lock(&self.shared.options).remove(&key).unwrap_or_default()
    }

    async fn stop(&self) {
        self.shared.stopping.store(true, Ordering::SeqCst);
        self.shared.running.store(false, Ordering::SeqCst);
        self.shared.reject_all(STOPPED_REQUEST);
        let hosts = self.all_hosts();
        lock(&self.children).clear();
        for host in hosts {
            host.close().await;
        }
        self.root.close().await;
    }

    fn take_events(&self) -> Option<mpsc::UnboundedReceiver<RuntimeEvent>> {
        lock(&self.events).take()
    }

    fn members(&self) -> ClientMembers {
        ClientMembers { read_history: true, release_thread: true, ..ClientMembers::default() }
    }

    fn can_release_process(&self) -> Option<bool> {
        Some(self.root.can_release() && lock(&self.children).values().all(|child| child.can_release()))
    }

    fn image_input(&self, _external_thread_id: &str) -> bool {
        true
    }

    async fn release_thread(&self, thread_id: &str, _resumes: bool) -> Result<(), ClientFailure> {
        let child = lock(&self.children).get(thread_id).cloned();
        let Some(child) = child else { return Ok(()) };
        if !child.can_release() {
            return Err(failure("error.provider.museBusy"));
        }
        lock(&self.children).remove(thread_id);
        child.close().await;
        lock(&self.shared.turn_context).forget(thread_id);
        Ok(())
    }

    async fn read_history(&self, request: Value) -> Result<Value, ClientFailure> {
        let host = self.child_of(&request).unwrap_or_else(|| Arc::clone(&self.root));
        host.read_history(&request).await
    }
}

fn is_namespace(value: &Value) -> bool {
    str_of(value, "type") == Some("namespace")
        && value.get("name").is_some_and(Value::is_string)
        && value.get("tools").and_then(Value::as_array).is_some_and(|tools| {
            tools.iter().all(|tool| {
                str_of(tool, "type") == Some("function") && tool.get("name").is_some_and(Value::is_string) && tool.get("inputSchema").is_some_and(Value::is_object)
            })
        })
}

async fn muse_prompt(params: &Value) -> Result<Vec<Value>, ClientFailure> {
    let mut input = Vec::new();
    for item in params.get("input").and_then(Value::as_array).into_iter().flatten() {
        match (str_of(item, "type"), str_of(item, "text"), str_of(item, "path")) {
            (Some("text"), Some(text), _) => input.push(json!({ "type": "text", "text": text })),
            (Some("mention"), _, Some(path)) => input.push(json!({ "type": "text", "text": format!("Attached local file: {path}") })),
            (Some("localImage"), _, Some(path)) => {
                let bytes = tokio::fs::read(path).await.map_err(|error| ClientFailure::Other(error.to_string()))?;
                input.push(json!({
                    "type": "image",
                    "base64Data": base64::engine::general_purpose::STANDARD.encode(bytes),
                    "mediaType": crate::mailbox::names::attachment_mime_type_for_name(path),
                }));
            }
            _ => {}
        }
    }
    if input.is_empty() {
        return Err(failure("error.provider.museEmptyInput"));
    }
    Ok(input)
}

fn workspace_roots(paths: impl Iterator<Item = String>) -> Vec<String> {
    let mut roots: Vec<String> = Vec::new();
    for path in paths {
        let root = codebot_bridge::paths::real_path(&path).map(|real| real.to_string_lossy().into_owned()).unwrap_or(path);
        if !roots.contains(&root) {
            roots.push(root);
        }
    }
    roots
}

fn muse_thread_item(item: &Value) -> Value {
    let id = item.get("itemId").cloned().unwrap_or(Value::Null);
    let status = item.get("status").cloned().unwrap_or(Value::Null);
    let text_or = |key: &str| str_of(item, key).unwrap_or_default().to_string();
    match str_of(item, "kind").unwrap_or_default() {
        "agentMessage" => json!({ "id": id, "status": status, "type": "agentMessage", "text": text_or("text") }),
        "userMessage" => json!({
            "id": id, "status": status, "type": "userMessage",
            "content": [{ "type": "inputText", "text": codebot_runtime::prompts::without_turn_context(&text_or("text")) }],
        }),
        "reasoning" => {
            let summary: Vec<Value> = item
                .get("summary")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|value| json!({ "type": "summaryText", "text": value.as_str().unwrap_or_default() }))
                .collect();
            json!({ "id": id, "status": status, "type": "reasoning", "summary": summary })
        }
        "userShell" | "commandExecution" => json!({
            "id": id, "status": status, "type": "commandExecution",
            "command": text_or("commandText"), "aggregatedOutput": text_or("visibleOutput"),
            "exitCode": item.get("exitCode").filter(|code| code.is_i64()).cloned().unwrap_or(Value::Null),
        }),
        "compaction" => json!({ "id": id, "status": status, "type": "contextCompaction" }),
        kind => json!({
            "id": id, "status": status, "type": "mcpToolCall", "server": "muse",
            "tool": str_of(item, "tool").unwrap_or(kind),
            "arguments": text_or("args"),
            "result": str_of(item, "visibleOutput").or_else(|| str_of(item, "text")).unwrap_or_default(),
            "error": item.get("failureReason").filter(|reason| reason.is_string()).cloned().unwrap_or(Value::Null),
        }),
    }
}
