use super::acp_client::FacadeSpec;
use super::client::{ClientFailure, ClientProcess, RequestOptions, RuntimeClient, RuntimeEvent};
use super::model_choice::custom_agent_id_of_model;
use super::{McpServerSource, ProviderContext, ProviderHistory};
use crate::texts::{Param, text, text_with};
use async_trait::async_trait;
use codebot_providers::pi::client::{encoded_model_id, provider_model_value};
use codebot_runtime::agent_client::{Capabilities, ClientMembers, ContextCompaction};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::sync::{OnceCell, mpsc, watch};

const MODEL_LIST_TIMEOUT: Duration = Duration::from_secs(5);
const SESSION_PROCESS_START_TIMEOUT: Duration = Duration::from_secs(180);
const DEFAULT_MODEL: &str = "default";
const MODELS_LISTED: &str = "codebot/customAgentModels/listed";
const NOT_RUNNING: &str = "ACP client is not running.";

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `isDeniedWriteLine(message)`: a line that shows a write that the confinement refused.
pub fn is_denied_write_line(message: &str) -> bool {
    static WRITE_DENIED: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    WRITE_DENIED
        .get_or_init(|| {
            regex::Regex::new(r"(?i)(?-u:\b)EPERM(?-u:\b)|operation not permitted|attempt to write a readonly database")
                .expect("denied write pattern")
        })
        .is_match(message)
}

/// `WORKSPACE_ONLY_HINT`.
fn workspace_only_hint() -> String {
    text_with("error.provider.customAgentWorkspaceOnly", &[("reason", Param::Text(""))])
}

/// `withWorkspaceOnlyHint(message)`.
fn with_workspace_only_hint(message: &str) -> String {
    let trimmed = message.trim_end();
    let reason = trimmed.strip_suffix('.').unwrap_or(trimmed);
    text_with("error.provider.customAgentWorkspaceOnly", &[("reason", Param::Text(reason))])
}

#[derive(Clone)]
struct AgentConfig {
    id: String,
    name: String,
    command: String,
    args: Vec<String>,
    env: Vec<(String, String)>,
    executable: Result<Option<String>, String>,
}

impl AgentConfig {
    fn from_value(value: &Value, context: &dyn ProviderContext) -> Option<Self> {
        let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
        let command = text("command")?;
        let args = value
            .get("args")
            .and_then(Value::as_array)
            .map(|args| args.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default();
        let env = value
            .get("env")
            .and_then(Value::as_array)
            .map(|env| {
                env.iter()
                    .filter_map(|entry| {
                        Some((entry.get("name")?.as_str()?.to_string(), entry.get("value")?.as_str()?.to_string()))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let executable = context.resolve_agent_command(&command);
        Some(Self { id: text("id")?, name: text("name").unwrap_or_default(), command, args, env, executable })
    }
}

struct Child {
    client: Arc<dyn RuntimeClient>,
    agent_id: String,
    prefix: String,
}

type ChildSlot = Arc<OnceCell<Result<Arc<Child>, ClientFailure>>>;

#[derive(Default)]
struct State {
    children: HashMap<String, ChildSlot>,
    sessions: HashMap<String, (Arc<Child>, String)>,
    session_keys: HashSet<String>,
    requests: HashMap<String, (Arc<Child>, Value)>,
    last_models: HashMap<String, Vec<Value>>,
    start_reads: HashMap<String, watch::Receiver<Option<Result<Vec<Value>, ClientFailure>>>>,
    outwaited: HashSet<String>,
    late_models: HashSet<String>,
}

struct Inner {
    configs: Vec<AgentConfig>,
    agent_environment: Vec<(String, String)>,
    launch_path: Option<String>,
    request_timeout: Duration,
    tool_gate: codebot_runtime::tool_catalog::Gate,
    running: AtomicBool,
    next_request: AtomicU64,
    out: Mutex<Option<mpsc::UnboundedSender<RuntimeEvent>>>,
    state: Mutex<State>,
    discovery_root: Mutex<Option<std::path::PathBuf>>,
    /// `options.mcpServers`: the user's MCP servers of each session.
    mcp: Option<Arc<dyn McpServerSource>>,
    /// `context.history("acp")`: the app's store of the finished turns, by the app's thread id.
    history: Option<Arc<dyn ProviderHistory>>,
    /// The profile client (`createProfileClient`): the agents run with `profileGeneration`.
    profile_generation: bool,
    /// The confinement of a Workspace only agent's own process (`customAgentStatePaths`).
    confinement: Option<super::confinement::ProcessConfinement>,
}

/// The history store of one agent process: the agent's session ids become the app's thread ids.
struct RoutedHistory {
    inner: Arc<dyn ProviderHistory>,
    owner: std::sync::Weak<Inner>,
    prefix: String,
}

impl RoutedHistory {
    fn thread_id(&self, session_id: &str) -> String {
        let Some(owner) = self.owner.upgrade() else { return format!("{}:{session_id}", self.prefix) };
        let state = lock(&owner.state);
        state
            .sessions
            .iter()
            .find(|(_, (held, held_session))| held.prefix == self.prefix && held_session == session_id)
            .map(|(thread_id, _)| thread_id.clone())
            .unwrap_or_else(|| format!("{}:{session_id}", self.prefix))
    }

    fn routed(&self, mut request: Value) -> Value {
        let session = request.get("threadId").and_then(Value::as_str).map(str::to_string);
        if let (Some(session), Some(record)) = (session, request.as_object_mut()) {
            record.insert("threadId".into(), json!(self.thread_id(&session)));
        }
        request
    }
}

impl ProviderHistory for RoutedHistory {
    fn read(&self, request: Value) -> super::BoxFuture<Result<Vec<Value>, String>> {
        self.inner.read(self.routed(request))
    }

    fn complete(&self, request: Value) -> super::BoxFuture<Result<bool, String>> {
        self.inner.complete(self.routed(request))
    }

    fn append(&self, thread_id: String, fragment: Value) -> super::BoxFuture<Result<(), String>> {
        self.inner.append(self.thread_id(&thread_id), fragment)
    }
}

pub struct CustomAgentsClient {
    inner: Arc<Inner>,
    events: Mutex<Option<mpsc::UnboundedReceiver<RuntimeEvent>>>,
}

fn folder_tag(folder: &str) -> String {
    let digest = Sha256::digest(folder.as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect::<String>()[..12].to_string()
}

fn child_key(agent_id: &str, folder: Option<&str>) -> String {
    format!("{agent_id}\0{}", folder.unwrap_or(""))
}

fn session_agent(value: &str) -> Option<String> {
    let colon = value.find(':')?;
    if colon == 0 || colon == value.len() - 1 {
        return None;
    }
    let agent_id = &value[..colon];
    (custom_agent_id_of_model(&format!("{agent_id}/x")) == Some(agent_id)).then(|| agent_id.to_string())
}

fn own_session_id(thread_id: &str, agent_id: &str, folder: &str) -> String {
    let tagged = format!("{agent_id}:{}:", folder_tag(folder));
    match thread_id.strip_prefix(&tagged) {
        Some(rest) => rest.to_string(),
        None => thread_id.get(agent_id.len() + 1..).unwrap_or_default().to_string(),
    }
}

fn unknown_session(thread_id: &str) -> ClientFailure {
    ClientFailure::Other(format!("Unknown ACP session: {thread_id}"))
}

fn text_of<'a>(params: &'a Value, key: &str) -> Option<&'a str> {
    params.get(key).and_then(Value::as_str)
}

fn for_child(params: &Value, session_id: Option<&str>) -> Value {
    let mut record = params.as_object().cloned().unwrap_or_default();
    let model = record.remove("model");
    if let Some(session_id) = session_id {
        record.insert("threadId".into(), json!(session_id));
    }
    if let Some(model) = model.as_ref().and_then(Value::as_str) {
        let after = model.find('/').map_or(model, |slash| &model[slash + 1..]);
        let agent_model = provider_model_value(after);
        if !agent_model.is_empty() && agent_model != DEFAULT_MODEL {
            record.insert("model".into(), json!(agent_model));
        }
    }
    Value::Object(record)
}

fn with_thread_id(mut response: Value, route: impl FnOnce(&str) -> String) -> Value {
    let id = response.get("thread").and_then(|thread| thread.get("id")).and_then(Value::as_str).map(str::to_string);
    if let (Some(id), Some(thread)) = (id, response.get_mut("thread").and_then(Value::as_object_mut)) {
        thread.insert("id".into(), json!(route(&id)));
    }
    response
}

fn routed_models(config: &AgentConfig, data: &[Value], steers: bool) -> Vec<Value> {
    let steering = |mut entry: Map<String, Value>| {
        if steers {
            entry.insert("steersTurns".into(), json!(true));
        }
        Value::Object(entry)
    };
    if data.is_empty() {
        let mut entry = Map::new();
        entry.insert("model".into(), json!(format!("{}/{DEFAULT_MODEL}", config.id)));
        entry.insert("displayName".into(), json!(config.name));
        return vec![steering(entry)];
    }
    data.iter()
        .filter_map(|item| {
            let model = item.get("model").and_then(Value::as_str)?.trim();
            if model.is_empty() {
                return None;
            }
            let id = encoded_model_id(&format!("{}/", config.id), model);
            if !codebot_providers::models::is_agent_model(&id) {
                return None;
            }
            let mut entry = item.as_object().cloned().unwrap_or_default();
            let shown = item.get("displayName").and_then(Value::as_str).unwrap_or(model);
            entry.insert("model".into(), json!(id));
            entry.insert("displayName".into(), json!(format!("{}/{shown}", config.name)));
            Some(steering(entry))
        })
        .collect()
}

impl CustomAgentsClient {
    /// `createProfileClient`: the agents run with `profileGeneration`, without the user's MCP servers.
    pub fn create_profile(request_timeout: Duration, context: &dyn ProviderContext) -> Self {
        let client = Self::create(request_timeout, context);
        let inner = Arc::try_unwrap(client.inner).ok().map(|mut inner| {
            inner.profile_generation = true;
            inner.mcp = None;
            inner.agent_environment = Vec::new();
            inner.confinement = None;
            Arc::new(inner)
        });
        Self { inner: inner.expect("a new client has one owner"), events: client.events }
    }

    pub fn create(request_timeout: Duration, context: &dyn ProviderContext) -> Self {
        let configs = context.custom_agent_configs().iter().filter_map(|value| AgentConfig::from_value(value, context)).collect();
        let (sender, events) = mpsc::unbounded_channel();
        Self {
            inner: Arc::new(Inner {
                configs,
                agent_environment: context.agent_environment(),
                launch_path: context.agent_launch_path(),
                request_timeout,
                tool_gate: context.tool_gate(),
                running: AtomicBool::new(false),
                next_request: AtomicU64::new(0),
                out: Mutex::new(Some(sender)),
                state: Mutex::default(),
                discovery_root: Mutex::default(),
                mcp: context.mcp_servers(),
                history: context.history("acp"),
                profile_generation: false,
                confinement: context.confinement(),
            }),
            events: Mutex::new(Some(events)),
        }
    }
}

impl Inner {
    fn emit(&self, event: RuntimeEvent) {
        if let Some(out) = lock(&self.out).as_ref() {
            let _ = out.send(event);
        }
    }

    fn config(&self, agent_id: &str) -> Option<&AgentConfig> {
        self.configs.iter().find(|config| config.id == agent_id)
    }

    /// `#flavorOf(agentId)?.[name] === true`.
    fn flavor_has(&self, agent_id: Option<&str>, name: &str) -> bool {
        agent_id.and_then(|agent_id| self.config(agent_id)).is_some_and(|config| {
            let flavor = codebot_providers::acp_flavor::custom_agent_flavor(&config.command);
            codebot_providers::acp_flavor::flavor_flag(flavor, name) == Value::Bool(true)
        })
    }

    fn redact(&self, text: &str) -> String {
        let mut result = text.to_string();
        for config in &self.configs {
            for (_, value) in &config.env {
                if value.chars().count() >= 4 {
                    result = result.replace(value.as_str(), "[redacted]");
                }
            }
        }
        result
    }

    fn redact_failure(&self, failure: ClientFailure) -> ClientFailure {
        match failure {
            ClientFailure::Other(message) => ClientFailure::Other(self.redact(&message)),
            ClientFailure::TimedOut(message) => ClientFailure::TimedOut(self.redact(&message)),
            ClientFailure::ProcessExit { message, detail } => {
                ClientFailure::ProcessExit { message: self.redact(&message), detail: detail.map(|detail| self.redact(&detail)) }
            }
            ClientFailure::Rpc { code, message, data } => ClientFailure::Rpc { code, message: self.redact(&message), data },
            other => other,
        }
    }

    /// `#deniedWrite(message)`.
    fn denied_write(&self, message: &str) -> bool {
        self.confinement.is_some() && is_denied_write_line(message) && !message.contains(&workspace_only_hint())
    }

    /// `#explain(message)`.
    fn explain(&self, message: &str) -> String {
        if self.denied_write(message) { with_workspace_only_hint(message) } else { message.to_string() }
    }

    /// `#publicError(error)`: redacted, with the Workspace only hint when the confinement refused a write.
    fn public_failure(&self, failure: ClientFailure) -> ClientFailure {
        match self.redact_failure(failure) {
            ClientFailure::ProcessExit { message, detail } => {
                let full = match &detail {
                    Some(detail) => format!("{message} {detail}"),
                    None => message.clone(),
                };
                let message = if self.denied_write(&full) { with_workspace_only_hint(&message) } else { message };
                ClientFailure::ProcessExit { message, detail }
            }
            other => {
                let message = other.message();
                if self.denied_write(&message) { ClientFailure::Other(with_workspace_only_hint(&message)) } else { other }
            }
        }
    }

    fn discovery_folder(&self, agent_id: &str) -> String {
        let mut root = lock(&self.discovery_root);
        let base = root
            .get_or_insert_with(|| std::env::temp_dir().join(format!("codebot-custom-agents-{}", uuid::Uuid::new_v4().simple())))
            .clone();
        drop(root);
        let folder = base.join(agent_id);
        let _ = std::fs::create_dir_all(&folder);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700));
            let _ = std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700));
        }
        folder.to_string_lossy().into_owned()
    }

    fn spec(&self, config: &AgentConfig, executable: String, folder: Option<&str>) -> FacadeSpec {
        let mut env: Vec<(String, String)> = Vec::new();
        if let Some(path) = &self.launch_path {
            env.push(("PATH".into(), path.clone()));
        }
        env.extend(config.env.iter().cloned());
        let own: HashSet<&str> = config.env.iter().map(|(name, _)| name.as_str()).collect();
        let has_cert_dir = own.contains("SSL_CERT_DIR");
        for (name, value) in &self.agent_environment {
            let kept = name.starts_with("GIT_CONFIG_")
                || !(own.contains(name.as_str()) || (name == "SSL_CERT_FILE" && has_cert_dir));
            if kept {
                env.push((name.clone(), value.clone()));
            }
        }
        FacadeSpec {
            provider: "acp".into(),
            label: config.name.clone(),
            flavor: format!("custom:{}", config.command),
            executable,
            args: config.args.clone(),
            env,
            discovery_cwd: folder.map_or_else(|| self.discovery_folder(&config.id), str::to_string),
            request_timeout: self.request_timeout,
            turn_stall: None,
            allow_no_models: true,
            no_models_when_signed_out: false,
            sign_in_message: text("error.provider.customAgentSignIn"),
            kimi: None,
            authenticate: None,
            profile_generation: self.profile_generation,
            antigravity: None,
            tool_gate: self.tool_gate.clone(),
            confine: self
                .confinement
                .clone()
                .map(|confinement| {
                    super::acp_client::Confine::new(confinement, super::confinement::custom_agent_state_paths)
                        .with_cause_line(is_denied_write_line)
                }),
            own_mcp_server_names: None,
            extras: super::acp_client::SpecExtras::default(),
        }
    }

    fn routed_session_id(&self, child: &Arc<Child>, session_id: &str) -> String {
        let state = lock(&self.state);
        state
            .sessions
            .iter()
            .find(|(_, (held, held_session))| Arc::ptr_eq(held, child) && held_session == session_id)
            .map(|(thread_id, _)| thread_id.clone())
            .unwrap_or_else(|| format!("{}:{session_id}", child.prefix))
    }

    fn route_params(&self, child: &Arc<Child>, params: Value) -> Value {
        let Value::Object(mut record) = params else { return params };
        if let Some(thread) = record.get("threadId").and_then(Value::as_str).map(str::to_string) {
            record.insert("threadId".into(), json!(self.routed_session_id(child, &thread)));
        }
        Value::Object(record)
    }

    fn drop_requests_of(&self, child: &Arc<Child>) {
        lock(&self.state).requests.retain(|_, (held, _)| !Arc::ptr_eq(held, child));
    }

    async fn child(self: &Arc<Self>, agent_id: &str, folder: Option<&str>) -> Result<Arc<Child>, ClientFailure> {
        let key = child_key(agent_id, folder);
        let slot = lock(&self.state).children.entry(key.clone()).or_default().clone();
        let result = slot.get_or_init(|| self.start_child(agent_id, folder, key.clone())).await.clone();
        if result.is_err() {
            let mut state = lock(&self.state);
            if state.children.get(&key).is_some_and(|current| Arc::ptr_eq(current, &slot)) {
                state.children.remove(&key);
            }
        }
        result
    }

    async fn start_child(self: &Arc<Self>, agent_id: &str, folder: Option<&str>, key: String) -> Result<Arc<Child>, ClientFailure> {
        let config = self.config(agent_id).cloned().ok_or_else(|| ClientFailure::Other(text("error.provider.customAgentMissing")))?;
        let executable = match &config.executable {
            Ok(Some(executable)) => executable.clone(),
            Ok(None) => {
                return Err(ClientFailure::Other(text_with(
                    "error.provider.customAgentNotFound",
                    &[("command", Param::Text(&config.command))],
                )));
            }
            Err(message) => return Err(ClientFailure::Other(message.clone())),
        };
        let prefix = match folder {
            Some(folder) => format!("{agent_id}:{}", folder_tag(folder)),
            None => agent_id.to_string(),
        };
        let history = self.history.clone().map(|inner| {
            Arc::new(RoutedHistory { inner, owner: Arc::downgrade(self), prefix: prefix.clone() }) as Arc<dyn ProviderHistory>
        });
        let client = super::acp_client::client(self.spec(&config, executable, folder), self.mcp.clone(), history);
        let child = Arc::new(Child { client: Arc::clone(&client), agent_id: agent_id.to_string(), prefix });
        let events = client.take_events();
        client.start().map_err(|message| self.redact_failure(ClientFailure::Other(message)))?;
        if let Some(mut events) = events {
            let inner = Arc::clone(self);
            let watched = Arc::clone(&child);
            let folder = folder.map(str::to_string);
            tokio::spawn(async move {
                while let Some(event) = events.recv().await {
                    if !inner.child_event(&watched, &key, folder.as_deref(), event) {
                        break;
                    }
                }
            });
        }
        if let Err(failure) =
            client.request("initialize", json!({}), Some(SESSION_PROCESS_START_TIMEOUT)).await
        {
            client.stop().await;
            return Err(self.redact_failure(failure));
        }
        Ok(child)
    }

    fn child_event(self: &Arc<Self>, child: &Arc<Child>, key: &str, folder: Option<&str>, event: RuntimeEvent) -> bool {
        match event {
            RuntimeEvent::Notification { method, mut params } => {
                if method == "error"
                    && let Some(message) = params.get("message").and_then(Value::as_str).map(str::to_string)
                {
                    params["message"] = json!(self.explain(&message));
                }
                let params = self.route_params(child, params);
                self.emit(RuntimeEvent::Notification { method, params });
            }
            RuntimeEvent::Request { id, method, params } => {
                let number = self.next_request.fetch_add(1, Ordering::SeqCst) + 1;
                let outer = format!("{}:{number}", child.agent_id);
                lock(&self.state).requests.insert(outer.clone(), (Arc::clone(child), id));
                let params = self.route_params(child, params);
                self.emit(RuntimeEvent::Request { id: json!(outer), method, params });
            }
            RuntimeEvent::RequestCancelled { id, provider_stopped_waiting } => {
                let outer = lock(&self.state)
                    .requests
                    .iter()
                    .find(|(_, (held, held_id))| Arc::ptr_eq(held, child) && *held_id == id)
                    .map(|(outer, _)| outer.clone());
                if let Some(outer) = outer {
                    self.emit(RuntimeEvent::RequestCancelled { id: json!(outer), provider_stopped_waiting });
                }
            }
            RuntimeEvent::Diagnostic { message, during_stop, stderr } => {
                self.emit(RuntimeEvent::Diagnostic { message: self.redact(&message), during_stop, stderr });
            }
            RuntimeEvent::Exit { message, detail, process_exit } => {
                self.child_exited(child, key, folder, message, detail, process_exit);
                return false;
            }
        }
        true
    }

    fn child_exited(
        &self,
        child: &Arc<Child>,
        key: &str,
        folder: Option<&str>,
        message: String,
        detail: Option<String>,
        process_exit: bool,
    ) {
        if !self.running.load(Ordering::SeqCst) {
            return;
        }
        let mut state = lock(&self.state);
        let current = state
            .children
            .get(key)
            .and_then(|slot| slot.get().cloned())
            .is_some_and(|started| started.is_ok_and(|started| Arc::ptr_eq(&started, child)));
        if !current {
            return;
        }
        if folder.is_none() || !state.session_keys.contains(key) {
            state.children.remove(key);
            drop(state);
            self.drop_requests_of(child);
            return;
        }
        drop(state);
        self.running.store(false, Ordering::SeqCst);
        let (message, detail) = if process_exit {
            match self.public_failure(ClientFailure::ProcessExit { message, detail }) {
                ClientFailure::ProcessExit { message, detail } => (message, detail),
                other => (other.message(), None),
            }
        } else {
            let message = self.redact(&message);
            (self.explain(&message), detail.map(|detail| self.redact(&detail)))
        };
        self.emit(RuntimeEvent::Exit { message, detail, process_exit });
    }

    async fn read_models(self: &Arc<Self>, config: &AgentConfig, params: &Value, timeout: Duration) -> Result<Vec<Value>, ClientFailure> {
        let started = !lock(&self.state).children.contains_key(&child_key(&config.id, None));
        let work = async {
            let child = self.child(&config.id, None).await?;
            let mut params = params.as_object().cloned().unwrap_or_default();
            if started {
                params.insert("codebotStartModels".into(), json!(true));
            }
            child.client.request("model/list", Value::Object(params), Some(timeout)).await
        };
        let response = match tokio::time::timeout(timeout, work).await {
            Ok(result) => result?,
            Err(_) => {
                return Err(ClientFailure::Other(text_with(
                    "error.provider.acpModelsTimedOut",
                    &[("provider", Param::Text(&config.name)), ("seconds", Param::Text(&timeout.as_secs().to_string()))],
                )));
            }
        };
        let data = response.get("data").and_then(Value::as_array).cloned().unwrap_or_default();
        let models = routed_models(config, &data, response.get("steersTurns") == Some(&Value::Bool(true)));
        lock(&self.state).last_models.insert(config.id.clone(), models.clone());
        Ok(models)
    }

    fn models_not_listed(&self, config: &AgentConfig, failure: &ClientFailure) -> Vec<Value> {
        let message = format!("Custom agent {} did not list its models: Error: {}", config.id, failure.message());
        self.emit(RuntimeEvent::Diagnostic { message: self.redact(&message), during_stop: false, stderr: false });
        lock(&self.state).last_models.get(&config.id).cloned().unwrap_or_default()
    }

    async fn agent_models(self: &Arc<Self>, config: AgentConfig, params: Value, timeout: Duration) -> Vec<Value> {
        let reading = {
            let mut state = lock(&self.state);
            if state.late_models.remove(&config.id) {
                return state.last_models.get(&config.id).cloned().unwrap_or_default();
            }
            match state.start_reads.get(&config.id).cloned() {
                Some(reading) => Some(reading),
                None if !state.children.contains_key(&child_key(&config.id, None)) => {
                    let (sender, receiver) = watch::channel(None);
                    state.start_reads.insert(config.id.clone(), receiver.clone());
                    state.outwaited.remove(&config.id);
                    let inner = Arc::clone(self);
                    let (read_config, read_params) = (config.clone(), params.clone());
                    tokio::spawn(async move {
                        let result = inner.read_models(&read_config, &read_params, SESSION_PROCESS_START_TIMEOUT).await;
                        let current = inner.running.load(Ordering::SeqCst)
                            && lock(&inner.state).start_reads.get(&read_config.id).is_some_and(|known| known.same_channel(&receiver));
                        if current {
                            lock(&inner.state).start_reads.remove(&read_config.id);
                        }
                        let outwaited = lock(&inner.state).outwaited.remove(&read_config.id);
                        match &result {
                            Err(failure) if current => {
                                inner.models_not_listed(&read_config, failure);
                            }
                            Ok(_) if outwaited && current => {
                                lock(&inner.state).late_models.insert(read_config.id.clone());
                                inner.emit(RuntimeEvent::Notification { method: MODELS_LISTED.into(), params: json!({}) });
                            }
                            _ => {}
                        }
                        let _ = sender.send(Some(result));
                    });
                    lock(&self.state).start_reads.get(&config.id).cloned()
                }
                None => None,
            }
        };
        let Some(mut reading) = reading else {
            return match self.read_models(&config, &params, timeout).await {
                Ok(models) => models,
                Err(failure) => self.models_not_listed(&config, &failure),
            };
        };
        let waited = tokio::time::timeout(timeout, reading.wait_for(Option::is_some)).await;
        if let Ok(Ok(done)) = waited
            && let Some(Ok(models)) = done.as_ref()
        {
            return models.clone();
        }
        let mut state = lock(&self.state);
        state.outwaited.insert(config.id.clone());
        state.last_models.get(&config.id).cloned().unwrap_or_default()
    }

    async fn list_models(self: &Arc<Self>, params: &Value, timeout: Duration) -> Vec<Value> {
        let reads = self.configs.iter().cloned().map(|config| {
            let inner = Arc::clone(self);
            let params = params.clone();
            async move { inner.agent_models(config, params, timeout).await }
        });
        futures_util::future::join_all(reads).await.into_iter().flatten().collect()
    }

    fn model_agent(&self, params: &Value) -> Result<String, ClientFailure> {
        let model = text_of(params, "model").unwrap_or_default();
        custom_agent_id_of_model(model)
            .map(str::to_string)
            .ok_or_else(|| ClientFailure::Other(text("error.provider.customAgentMissing")))
    }

    fn routed_agent(&self, params: &Value) -> Result<String, ClientFailure> {
        let thread_id = text_of(params, "threadId").unwrap_or_default();
        let agent_id = session_agent(thread_id).ok_or_else(|| unknown_session(thread_id))?;
        if let Some(model) = text_of(params, "model").filter(|model| !model.is_empty())
            && custom_agent_id_of_model(model) != Some(agent_id.as_str())
        {
            return Err(unknown_session(thread_id));
        }
        Ok(agent_id)
    }

    fn held(&self, thread_id: &str) -> Option<(Arc<Child>, String)> {
        lock(&self.state).sessions.get(thread_id).cloned()
    }

    async fn request(self: &Arc<Self>, method: &str, params: Value, timeout: Option<Duration>) -> Result<Value, ClientFailure> {
        if !self.running.load(Ordering::SeqCst) {
            return Err(ClientFailure::Other(NOT_RUNNING.into()));
        }
        match method {
            "initialize" | "thread/compact/start" => Ok(json!({})),
            "account/read" => Ok(if self.configs.is_empty() {
                json!({ "account": null, "requiresOpenaiAuth": false })
            } else {
                json!({ "account": { "type": "acp", "email": null, "planType": null }, "requiresOpenaiAuth": false })
            }),
            "account/rateLimits/read" => Ok(json!({ "rateLimits": null, "rateLimitsByLimitId": null })),
            "plugin/list" => Ok(json!({ "marketplaces": [] })),
            "model/list" => Ok(json!({ "data": self.list_models(&params, timeout.unwrap_or(MODEL_LIST_TIMEOUT)).await })),
            "thread/start" => {
                let agent_id = self.model_agent(&params)?;
                let cwd = text_of(&params, "cwd").filter(|cwd| !cwd.is_empty()).ok_or_else(|| ClientFailure::Other("cwd is required.".into()))?.to_string();
                lock(&self.state).session_keys.insert(child_key(&agent_id, Some(&cwd)));
                let child = self.child(&agent_id, Some(&cwd)).await?;
                let response = child.client.request(method, for_child(&params, None), timeout).await?;
                Ok(with_thread_id(response, |session_id| {
                    let thread_id = format!("{agent_id}:{}:{session_id}", folder_tag(&cwd));
                    lock(&self.state).sessions.insert(thread_id.clone(), (Arc::clone(&child), session_id.to_string()));
                    thread_id
                }))
            }
            "thread/resume" => {
                let thread_id = text_of(&params, "threadId").unwrap_or_default().to_string();
                let agent_id = self.routed_agent(&params)?;
                let cwd = text_of(&params, "cwd").filter(|cwd| !cwd.is_empty()).ok_or_else(|| ClientFailure::Other("cwd is required.".into()))?.to_string();
                lock(&self.state).session_keys.insert(child_key(&agent_id, Some(&cwd)));
                let child = self.child(&agent_id, Some(&cwd)).await?;
                let session_id = own_session_id(&thread_id, &agent_id, &cwd);
                lock(&self.state).sessions.insert(thread_id.clone(), (Arc::clone(&child), session_id.clone()));
                match child.client.request(method, for_child(&params, Some(&session_id)), timeout).await {
                    Ok(response) => Ok(with_thread_id(response, |_| thread_id.clone())),
                    Err(failure) => {
                        let mut state = lock(&self.state);
                        if state.sessions.get(&thread_id).is_some_and(|(held, id)| Arc::ptr_eq(held, &child) && *id == session_id) {
                            state.sessions.remove(&thread_id);
                        }
                        Err(failure)
                    }
                }
            }
            "thread/read" => {
                let thread_id = text_of(&params, "threadId").unwrap_or_default().to_string();
                if params.get("includeTurns") == Some(&Value::Bool(true)) {
                    let mut request = json!({ "threadId": thread_id, "items": "full" });
                    if let Some(cwd) = text_of(&params, "cwd") {
                        request["cwd"] = json!(cwd);
                    }
                    let fragments = self.read_history(request).await?;
                    let mut order: Vec<String> = Vec::new();
                    let mut turns: HashMap<String, Map<String, Value>> = HashMap::new();
                    let mut seen: HashMap<String, HashSet<String>> = HashMap::new();
                    for fragment in fragments.as_array().into_iter().flatten() {
                        let turn_id = fragment.get("turnId").and_then(Value::as_str).unwrap_or_default().to_string();
                        let turn = turns.entry(turn_id.clone()).or_insert_with(|| {
                            order.push(turn_id.clone());
                            let mut turn = Map::new();
                            turn.insert("id".into(), json!(turn_id));
                            turn.insert("items".into(), json!([]));
                            turn
                        });
                        for key in ["status", "startedAt"] {
                            if let Some(value) = fragment.get(key) {
                                turn.insert(key.into(), value.clone());
                            }
                        }
                        let ids = seen.entry(turn_id.clone()).or_default();
                        let items = turn.get_mut("items").and_then(Value::as_array_mut).expect("items");
                        for item in fragment.get("items").and_then(Value::as_array).into_iter().flatten() {
                            if let Some(id) = item.get("id").and_then(Value::as_str).filter(|id| !id.is_empty()) {
                                if !ids.insert(id.to_string()) {
                                    continue;
                                }
                            }
                            items.push(item.clone());
                        }
                    }
                    let turns: Vec<Value> = order.iter().rev().filter_map(|id| turns.remove(id)).map(Value::Object).collect();
                    return Ok(json!({ "thread": { "id": thread_id, "turns": turns } }));
                }
                let empty = json!({ "thread": { "id": thread_id, "turns": [] } });
                let Some(agent_id) = session_agent(&thread_id).filter(|agent_id| self.config(agent_id).is_some()) else {
                    return Ok(empty);
                };
                let held = match (self.held(&thread_id), text_of(&params, "cwd").filter(|cwd| !cwd.is_empty())) {
                    (Some(held), _) => held,
                    (None, Some(cwd)) => (self.child(&agent_id, Some(cwd)).await?, own_session_id(&thread_id, &agent_id, cwd)),
                    (None, None) => return Ok(empty),
                };
                let response = held.0.client.request(method, for_child(&params, Some(&held.1)), timeout).await?;
                Ok(with_thread_id(response, |_| thread_id.clone()))
            }
            "turn/start" | "turn/steer" => {
                let thread_id = text_of(&params, "threadId").unwrap_or_default().to_string();
                self.routed_agent(&params)?;
                let (child, session_id) = self.held(&thread_id).ok_or_else(|| unknown_session(&thread_id))?;
                child.client.request(method, for_child(&params, Some(&session_id)), timeout).await
            }
            "turn/interrupt" => {
                let thread_id = text_of(&params, "threadId").unwrap_or_default();
                let Some((child, session_id)) = self.held(thread_id) else { return Ok(json!({})) };
                child.client.request(method, for_child(&params, Some(&session_id)), timeout).await
            }
            "codebot/sessionSettings/read" | "codebot/sessionSettings/set" => {
                let held = self.held(text_of(&params, "threadId").unwrap_or_default());
                let (child, session_id) = held.ok_or_else(|| ClientFailure::Other(text("error.provider.sessionSettingUnavailable")))?;
                child.client.request(method, for_child(&params, Some(&session_id)), timeout).await
            }
            "codebot/usageText" => {
                let agent_id = self.model_agent(&params)?;
                self.child(&agent_id, None).await?.client.request(method, params, timeout).await
            }
            other => Err(ClientFailure::Other(format!("ACP adapter does not implement {other}."))),
        }
    }

    async fn read_history(self: &Arc<Self>, request: Value) -> Result<Value, ClientFailure> {
        let thread_id = text_of(&request, "threadId").unwrap_or_default().to_string();
        let provider_only = request.get("providerOnly") == Some(&Value::Bool(true));
        let agent_id = session_agent(&thread_id);
        let cwd = text_of(&request, "cwd").filter(|cwd| !cwd.is_empty()).map(str::to_string);
        if let Some(history) = &self.history {
            // The app's own store answers without a process of the agent when it is complete, or when nothing says where
            // the agent ran.
            let complete = history.complete(request.clone()).await.map_err(ClientFailure::Other)?;
            if complete || agent_id.is_none() || cwd.is_none() {
                let stored = if provider_only { Vec::new() } else { history.read(request).await.map_err(ClientFailure::Other)? };
                return Ok(Value::Array(stored));
            }
        }
        let (Some(agent_id), Some(cwd)) = (agent_id, cwd) else { return Ok(json!([])) };
        let key = child_key(&agent_id, Some(&cwd));
        let for_import = provider_only && !lock(&self.state).children.contains_key(&key);
        let child = self.child(&agent_id, Some(&cwd)).await?;
        let mut forwarded = request.as_object().cloned().unwrap_or_default();
        forwarded.insert("threadId".into(), json!(own_session_id(&thread_id, &agent_id, &cwd)));
        let result = child.client.read_history(Value::Object(forwarded)).await;
        if for_import && !lock(&self.state).session_keys.contains(&key) && child.client.can_release_process() != Some(false) {
            lock(&self.state).children.remove(&key);
            self.drop_requests_of(&child);
            child.client.stop().await;
        }
        result
    }

    fn session_children(&self) -> Vec<Arc<Child>> {
        let state = lock(&self.state);
        let mut children: Vec<Arc<Child>> = Vec::new();
        for (child, _) in state.sessions.values() {
            if !children.iter().any(|known| Arc::ptr_eq(known, child)) {
                children.push(Arc::clone(child));
            }
        }
        children
    }

    async fn stop(&self) {
        self.running.store(false, Ordering::SeqCst);
        let slots: Vec<ChildSlot> = {
            let mut state = lock(&self.state);
            state.late_models.clear();
            state.start_reads.clear();
            state.session_keys.clear();
            state.sessions.clear();
            state.requests.clear();
            state.children.drain().map(|(_, slot)| slot).collect()
        };
        let stops = slots.into_iter().filter_map(|slot| slot.get().cloned()).filter_map(Result::ok).map(|child| async move {
            child.client.stop().await;
        });
        futures_util::future::join_all(stops).await;
    }
}

#[async_trait]
impl RuntimeClient for CustomAgentsClient {
    fn provider(&self) -> &str {
        "acp"
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            provider: "acp".into(),
            context_compaction: Some(ContextCompaction::Unsupported),
            turn_context: true,
            ..Capabilities::default()
        }
    }

    fn processes(&self) -> Vec<ClientProcess> {
        let state = lock(&self.inner.state);
        let mut processes: Vec<ClientProcess> = state
            .sessions
            .iter()
            .flat_map(|(thread, (child, session))| {
                let own = child.client.processes().into_iter().filter(move |process| process.thread.as_ref().is_none_or(|held| held == session));
                own.map(|process| ClientProcess { pid: process.pid, thread: Some(thread.clone()) })
            })
            .collect();
        processes.sort_by(|a, b| (a.pid, &a.thread).cmp(&(b.pid, &b.thread)));
        processes
    }

    fn running(&self) -> bool {
        self.inner.running.load(Ordering::SeqCst)
    }

    fn start(&self) -> Result<(), String> {
        self.inner.running.store(true, Ordering::SeqCst);
        Ok(())
    }

    async fn request(&self, method: &str, params: Value, timeout: Option<Duration>) -> Result<Value, ClientFailure> {
        self.inner.request(method, params, timeout).await.map_err(|failure| self.inner.public_failure(failure))
    }

    fn notify(&self, _method: &str, _params: Option<Value>) {}

    fn respond(&self, id: &Value, result: Value) {
        let pending = lock(&self.inner.state).requests.remove(id.as_str().unwrap_or_default());
        if let Some((child, inner_id)) = pending {
            child.client.respond(&inner_id, result);
        }
    }

    fn respond_error(&self, id: &Value, code: i64, message: &str, data: Option<Value>) {
        let pending = lock(&self.inner.state).requests.remove(id.as_str().unwrap_or_default());
        if let Some((child, inner_id)) = pending {
            child.client.respond_error(&inner_id, code, message, data);
        }
    }

    fn take_request_options(&self, id: &Value) -> RequestOptions {
        let pending = lock(&self.inner.state).requests.get(id.as_str().unwrap_or_default()).cloned();
        pending.map(|(child, inner_id)| child.client.take_request_options(&inner_id)).unwrap_or_default()
    }

    async fn stop(&self) {
        self.inner.stop().await;
    }

    fn take_events(&self) -> Option<mpsc::UnboundedReceiver<RuntimeEvent>> {
        lock(&self.events).take()
    }

    fn members(&self) -> ClientMembers {
        ClientMembers { read_history: true, release_thread: true, mcp_tools_fixed_at_start: true, catalog_as_mcp_tools: true, ..ClientMembers::default() }
    }

    fn can_release_process(&self) -> Option<bool> {
        Some(self.inner.session_children().iter().all(|child| child.client.can_release_process() != Some(false)))
    }

    fn runs_background_work(&self) -> bool {
        self.inner.session_children().iter().any(|child| child.client.runs_background_work())
    }

    fn image_input(&self, external_thread_id: &str) -> bool {
        self.inner.held(external_thread_id).is_some_and(|(child, session_id)| child.client.image_input(&session_id))
    }

    fn mcp_tools_fixed_at_start(&self, external_thread_id: &str) -> bool {
        self.inner.flavor_has(session_agent(external_thread_id).as_deref(), "mcpToolsFixedAtStart")
    }

    fn catalog_as_mcp_tools(&self, model: &str) -> bool {
        self.inner.flavor_has(custom_agent_id_of_model(model), "catalogAsMcpTools")
    }

    fn runs_turn(&self, external_thread_id: &str, turn_id: &str) -> Option<bool> {
        let (child, session_id) = self.inner.held(external_thread_id)?;
        child.client.runs_turn(&session_id, turn_id)
    }

    async fn release_thread(&self, thread_id: &str, resumes: bool) -> Result<(), ClientFailure> {
        let Some((child, session_id)) = self.inner.held(thread_id) else { return Ok(()) };
        child.client.release_thread(&session_id, resumes).await
    }

    async fn read_history(&self, request: Value) -> Result<Value, ClientFailure> {
        self.inner.read_history(request).await.map_err(|failure| self.inner.public_failure(failure))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::path::Path;

    /// The app's store of the finished turns: complete, with one stored turn.
    struct Stored;

    impl ProviderHistory for Stored {
        fn read(&self, request: Value) -> super::super::BoxFuture<Result<Vec<Value>, String>> {
            Box::pin(async move { Ok(vec![json!({ "of": request["threadId"] })]) })
        }
        fn complete(&self, _request: Value) -> super::super::BoxFuture<Result<bool, String>> {
            Box::pin(async { Ok(true) })
        }
        fn append(&self, _thread_id: String, _fragment: Value) -> super::super::BoxFuture<Result<(), String>> {
            Box::pin(async { Ok(()) })
        }
    }

    /// One custom agent "fake": the fake agent of `tests/support`.
    struct Agents {
        command: String,
        log: String,
    }

    impl ProviderContext for Agents {
        fn custom_agent_configs(&self) -> Vec<Value> {
            vec![json!({ "id": "fake", "name": "Fake", "command": self.command, "args": [], "env": [{ "name": "FAKE_LOG", "value": self.log }] })]
        }
        fn resolve_agent_command(&self, command: &str) -> Result<Option<String>, String> {
            Ok(Some(command.to_string()))
        }
        fn history(&self, _provider: &str) -> Option<Arc<dyn ProviderHistory>> {
            Some(Arc::new(Stored))
        }
    }

    fn agents(folder: &Path) -> Option<CustomAgentsClient> {
        use std::os::unix::fs::PermissionsExt;
        if !std::process::Command::new("node").arg("--version").output().is_ok_and(|output| output.status.success()) {
            eprintln!("SKIPPED: the fake agent needs Node on PATH.");
            return None;
        }
        let command = folder.join("fake-agent");
        std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/fake-acp-agent.cjs"), &command).unwrap();
        std::fs::set_permissions(&command, std::fs::Permissions::from_mode(0o755)).unwrap();
        let log = folder.join("agent.log").to_string_lossy().into_owned();
        let client = CustomAgentsClient::create(Duration::from_secs(20), &Agents { command: command.to_string_lossy().into_owned(), log });
        client.start().unwrap();
        Some(client)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_custom_agent_gives_its_session_settings_and_its_usage() {
        let folder = tempfile::tempdir().unwrap();
        let Some(client) = agents(folder.path()) else { return };
        client.request("initialize", json!({}), None).await.unwrap();
        let cwd = folder.path().to_string_lossy().into_owned();
        let started = client.request("thread/start", json!({ "cwd": cwd, "model": "fake/default" }), None).await.unwrap();
        let settings = client.request("codebot/sessionSettings/read", json!({ "threadId": started["thread"]["id"] }), None).await;
        assert!(settings.as_ref().is_ok_and(Value::is_object), "{settings:?}");
        let unknown = client.request("codebot/sessionSettings/read", json!({ "threadId": "fake:none" }), None).await;
        assert_eq!(unknown.unwrap_err().message(), text("error.provider.sessionSettingUnavailable"));
        let usage = client.request("codebot/usageText", json!({ "model": "fake/default", "prompt": "/usage" }), None).await.unwrap();
        assert_eq!(usage, json!({ "text": "Done." }));
        client.stop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_stored_history_of_a_custom_agent_needs_no_process() {
        let folder = tempfile::tempdir().unwrap();
        let Some(client) = agents(folder.path()) else { return };
        let request = json!({ "threadId": "fake:old", "cwd": folder.path().to_string_lossy() });
        assert_eq!(client.read_history(request).await.unwrap(), json!([{ "of": "fake:old" }]));
        assert!(!folder.path().join("agent.log").exists(), "a process of the agent started for a read of the store");
        client.stop().await;
    }
}
