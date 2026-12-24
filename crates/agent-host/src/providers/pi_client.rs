use super::client::{ClientFailure, ClientProcess, RequestOptions, RuntimeClient, RuntimeEvent};
use super::mcp_bridge::{ActiveTurn, BridgeCall, BridgeSession, CallSignal, McpBridge, ToolCaller, ToolNamespace};
use super::{AgentGitConfig, EnvironmentSource, McpServerSource, ProviderContext, ProviderHistory, cli, drivers};
use async_trait::async_trait;
use codebot_providers::pi::{
    PiActiveTurn, PiBridge, PiClient, PiEvent, PiFailure, PiHistory, PiKeyProvider, PiMcpHandoff, PiMcpServers,
    PiMcpSession, PiOptions, PiRelay, PiSignal, PiStdioRelay, PiToolCaller,
};
use codebot_mcp::stdio_relay::{RelayTimings, StdioMcpLaunch, StdioMcpRelay};
use codebot_providers::process::SpawnTarget;
use codebot_runtime::agent_client::{Capabilities, ClientMembers, ContextCompaction};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::sync::mpsc;

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

struct BridgeAdapter(Arc<McpBridge>);

struct SessionAdapter(BridgeSession);

impl PiMcpSession for SessionAdapter {
    fn servers(&self) -> Vec<Value> {
        self.0.servers()
    }

    fn set_thread_id(&self, thread_id: &str) {
        self.0.set_thread_id(thread_id);
    }

    fn close(&self) {
        self.0.close();
    }
}

fn pi_signal(signal: &CallSignal) -> PiSignal {
    let relayed = PiSignal::default();
    let watched = signal.clone();
    let target = relayed.clone();
    tokio::spawn(async move {
        watched.aborted().await;
        if watched.provider_stopped_waiting() { target.stop_waiting() } else { target.abandon() }
    });
    relayed
}

impl PiBridge for BridgeAdapter {
    fn create_session(
        &self,
        thread_id: String,
        namespaces: Vec<Value>,
        active_turn: PiActiveTurn,
        call: PiToolCaller,
    ) -> codebot_providers::pi::BoxFuture<'static, Result<Arc<dyn PiMcpSession>, String>> {
        let bridge = Arc::clone(&self.0);
        Box::pin(async move {
            let namespaces = namespaces.iter().filter_map(ToolNamespace::from_value).collect();
            let active: ActiveTurn = active_turn;
            let caller: ToolCaller = Arc::new(move |request: BridgeCall, signal: CallSignal, detach: Option<u64>, _subagent: bool| {
                call(request.to_value(), pi_signal(&signal), detach)
            });
            let session = bridge.create_session(&thread_id, namespaces, active, caller, None).await?;
            Ok(Arc::new(SessionAdapter(session)) as Arc<dyn PiMcpSession>)
        })
    }

    fn close(&self) -> codebot_providers::pi::BoxFuture<'static, ()> {
        let bridge = Arc::clone(&self.0);
        Box::pin(async move { bridge.close().await })
    }
}

/// `piCacheEnvironment(context)`: the long cache when the prompt cache setting is one hour.
const PI_CACHE_ENVIRONMENT: (&str, &str) = ("PI_CACHE_RETENTION", "long");

/// `startStdioMcpRelay`: a confined Pi reaches the user's stdio MCP servers through a relay that runs outside the
/// confinement.
struct StdioRelay;

impl PiStdioRelay for StdioRelay {
    fn start(
        &self,
        command: String,
        args: Vec<String>,
        env: Vec<(String, String)>,
        cwd: String,
    ) -> codebot_providers::pi::BoxFuture<'static, Result<PiRelay, String>> {
        Box::pin(async move {
            let launch = StdioMcpLaunch { command, args, windows_verbatim: false, env, cwd, on_start_abandoned: None };
            let relay = Arc::new(StdioMcpRelay::start(launch, RelayTimings::default()).await?);
            let (url, token) = (relay.url.clone(), relay.token.clone());
            let close = Arc::new(move || {
                let relay = Arc::clone(&relay);
                Box::pin(async move { relay.close().await }) as codebot_providers::pi::BoxFuture<'static, ()>
            });
            Ok(PiRelay { url, token, close })
        })
    }
}

/// The `confine` of `piClient`: the target of the Pi process in the agent's confinement.
fn pi_confine(confinement: super::confinement::ProcessConfinement) -> Arc<dyn Fn(SpawnTarget) -> SpawnTarget + Send + Sync> {
    Arc::new(move |target| {
        let paths = super::confinement::prepare_pi(&super::confinement::Env(&[]));
        super::confinement::confine_spawn_target(target, &confinement, &paths).unwrap_or_else(|message| {
            tracing::error!(message = message.as_str(), "Pi cannot start in its confinement.");
            SpawnTarget { command: "/usr/bin/false".into(), args: Vec::new(), windows_verbatim: false }
        })
    })
}

/// The history store of the provider as Pi's port (`options.history`).
struct HistoryAdapter(Arc<dyn ProviderHistory>);

impl PiHistory for HistoryAdapter {
    fn complete(&self, request: Value) -> Option<codebot_providers::pi::BoxFuture<'static, Result<bool, String>>> {
        Some(self.0.complete(request))
    }

    fn read(&self, request: Value) -> codebot_providers::pi::BoxFuture<'static, Result<Vec<Value>, String>> {
        self.0.read(request)
    }

    fn append(&self, thread_id: String, fragment: Value) -> Option<codebot_providers::pi::BoxFuture<'static, Result<(), String>>> {
        Some(self.0.append(thread_id, fragment))
    }
}

/// `options.mcpServers` of the Pi client: `claudeMcpServers(usableMcpServers(agentMcpServers(mcpServers(agentId),
/// computerUse), ...))` for the `thread/start` params.
fn pi_mcp_servers(source: Arc<dyn McpServerSource>) -> PiMcpServers {
    Arc::new(move |params: Value| {
        let source = Arc::clone(&source);
        Box::pin(async move {
            let agent_id = params.get("codebotAgentId").and_then(Value::as_str).map(str::to_string);
            let computer_use = params.get("computerUse") != Some(&Value::Bool(false));
            let usable = source.usable(agent_id, computer_use).await?;
            let (servers, dropped) = codebot_providers::acp_mcp::claude_mcp_servers(&usable, None);
            Ok(PiMcpHandoff { servers, dropped: Value::Array(dropped) })
        })
    })
}

/// `extraEnv: () => ({ ...piCacheEnvironment(context), ...context.agentEnvironment?.() })` and the variables of the
/// provider, read at each start of a process.
pub(super) fn environment(provider: &str, context: &dyn ProviderContext) -> EnvironmentSource {
    let agent = context.agent_environment_reader(AgentGitConfig::Parameters);
    let (variables, ttl) = (context.provider_environment(provider), context.prompt_cache_ttl());
    Arc::new(move || {
        let cache = (ttl() == "1h").then(|| (PI_CACHE_ENVIRONMENT.0.to_string(), PI_CACHE_ENVIRONMENT.1.to_string()));
        cache.into_iter().chain(agent()).chain(variables.iter().cloned()).collect()
    })
}

pub struct PiRuntimeClient {
    provider: String,
    client: PiClient,
    events: Mutex<Option<mpsc::UnboundedReceiver<PiEvent>>>,
    stopping: Arc<AtomicBool>,
    request_options: Arc<Mutex<HashMap<String, RequestOptions>>>,
}

impl PiRuntimeClient {
    pub fn create(provider: &str, cli: &cli::CliInfo, request_timeout: Duration, context: &dyn ProviderContext) -> Self {
        let mcp = context.mcp_servers();
        let mut options = PiOptions {
            executable: cli.executable.clone(),
            launch_path: cli.launch_path.clone(),
            request_timeout: Some(request_timeout),
            extra_env: Some(environment(provider, context)),
            bridge: Some(Arc::new(BridgeAdapter(Arc::new(McpBridge::new())))),
            mcp_servers: mcp.clone().map(pi_mcp_servers),
            mcp_secret_values: mcp.clone().map(|source| Arc::new(move || source.secret_values()) as Arc<dyn Fn() -> Vec<String> + Send + Sync>),
            report_mcp_drops: mcp.map(|source| {
                Arc::new(move |provider: &str, drops: &Value| source.report_drops(provider, drops))
                    as Arc<dyn Fn(&str, &Value) + Send + Sync>
            }),
            history: context.history(provider).map(|history| Arc::new(HistoryAdapter(history)) as Arc<dyn PiHistory>),
            provider_state_directory: context.provider_state_directory(),
            ..PiOptions::default()
        };
        if let Some(mut confinement) = context.confinement() {
            if let Some(folder) = &options.provider_state_directory {
                confinement.readable_folders.push(folder.to_string_lossy().into_owned());
            }
            options.confine = Some(pi_confine(confinement));
            options.stdio_relay = Some(Arc::new(StdioRelay));
        }
        if drivers::is_key_only_provider(provider) {
            let key = context.api_key(provider);
            options.key_provider = Some(PiKeyProvider { id: provider.to_string(), api_key: Arc::new(move || key.clone()) });
        } else {
            let endpoints = context.custom_providers("pi");
            options.custom_endpoints = Some(Arc::new(move || endpoints.clone()));
        }
        let (client, events) = PiClient::new(options);
        Self {
            provider: provider.to_string(),
            client,
            events: Mutex::new(Some(events)),
            stopping: Arc::default(),
            request_options: Arc::default(),
        }
    }
}

impl PiRuntimeClient {
    /// `piProfileClient(provider, cli, timeout, context)`: no tools, no extensions, no MCP, the provider's key or
    /// custom endpoints only.
    pub fn create_profile(provider: &str, cli: &cli::CliInfo, request_timeout: Duration, context: &dyn ProviderContext) -> Self {
        let mut options = PiOptions {
            executable: cli.executable.clone(),
            launch_path: cli.launch_path.clone(),
            request_timeout: Some(request_timeout),
            profile_generation: true,
            provider_state_directory: context.provider_state_directory(),
            ..PiOptions::default()
        };
        if drivers::is_key_only_provider(provider) {
            let key = context.api_key(provider);
            options.key_provider = Some(PiKeyProvider { id: provider.to_string(), api_key: Arc::new(move || key.clone()) });
        } else {
            let endpoints = context.custom_providers("pi");
            options.custom_endpoints = Some(Arc::new(move || endpoints.clone()));
        }
        let (client, events) = PiClient::new(options);
        Self {
            provider: provider.to_string(),
            client,
            events: Mutex::new(Some(events)),
            stopping: Arc::default(),
            request_options: Arc::default(),
        }
    }
}

fn failure(error: PiFailure) -> ClientFailure {
    match error {
        PiFailure::Timeout { provider_name, method } => ClientFailure::Timeout { provider_name, method },
        PiFailure::TurnActive(text) => ClientFailure::TurnActive(text),
        PiFailure::MissingSession(text) => ClientFailure::MissingSession(text),
        PiFailure::Closed(text) => ClientFailure::ProcessExit { message: text, detail: None },
        PiFailure::Other(text) => ClientFailure::Other(text),
    }
}

fn id_text(id: &Value) -> String {
    match id {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

#[async_trait]
impl RuntimeClient for PiRuntimeClient {
    fn provider(&self) -> &str {
        &self.provider
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            provider: self.provider.clone(),
            context_compaction: Some(ContextCompaction::Request),
            provisional_answers: true,
            turn_context: true,
            ..Capabilities::default()
        }
    }

    fn processes(&self) -> Vec<ClientProcess> {
        ClientProcess::of_threads(self.client.thread_processes())
    }

    fn running(&self) -> bool {
        self.client.running()
    }

    fn start(&self) -> Result<(), String> {
        self.stopping.store(false, Ordering::SeqCst);
        self.client.start();
        Ok(())
    }

    async fn request(&self, method: &str, params: Value, timeout: Option<Duration>) -> Result<Value, ClientFailure> {
        self.client.request(method, params, timeout).await.map_err(failure)
    }

    fn notify(&self, _method: &str, _params: Option<Value>) {
        self.client.notify();
    }

    fn respond(&self, id: &Value, result: Value) {
        self.client.respond(&id_text(id), result);
    }

    fn respond_error(&self, id: &Value, _code: i64, message: &str, _data: Option<Value>) {
        self.client.respond_error(&id_text(id), message);
    }

    async fn stop(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        self.client.stop().await;
    }

    fn take_events(&self) -> Option<mpsc::UnboundedReceiver<RuntimeEvent>> {
        let mut source = lock(&self.events).take()?;
        let stopping = Arc::clone(&self.stopping);
        let options = Arc::clone(&self.request_options);
        let (sender, receiver) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Some(event) = source.recv().await {
                let mapped = match event {
                    PiEvent::Notification { method, params } => RuntimeEvent::Notification { method, params },
                    PiEvent::Request { id, method, params, detach_after_ms } => {
                        if detach_after_ms.is_some() {
                            lock(&options).insert(id.clone(), RequestOptions { detach_after_ms, ..RequestOptions::default() });
                        }
                        RuntimeEvent::Request { id: Value::from(id), method, params }
                    }
                    PiEvent::RequestCancelled { id, provider_stopped_waiting } => {
                        RuntimeEvent::RequestCancelled { id: Value::from(id), provider_stopped_waiting }
                    }
                    PiEvent::Diagnostic { message, during_stop } => RuntimeEvent::Diagnostic {
                        message,
                        during_stop: during_stop.unwrap_or_else(|| stopping.load(Ordering::SeqCst)),
                        stderr: true,
                    },
                    PiEvent::Exit { message } => RuntimeEvent::Exit { message, detail: None, process_exit: true },
                };
                if sender.send(mapped).is_err() {
                    break;
                }
            }
        });
        Some(receiver)
    }

    fn members(&self) -> ClientMembers {
        ClientMembers { read_history: true, release_thread: true, ..ClientMembers::default() }
    }

    fn take_request_options(&self, id: &Value) -> RequestOptions {
        lock(&self.request_options).remove(&id_text(id)).unwrap_or_default()
    }

    fn can_release_process(&self) -> Option<bool> {
        Some(self.client.can_release_process())
    }

    fn prompt_cache_ttl_ms(&self, external_thread_id: &str) -> Option<u64> {
        self.client.prompt_cache_ttl_ms(external_thread_id)
    }

    fn deferred_mcp_tools(&self, external_thread_id: &str) -> bool {
        self.client.deferred_mcp_tools(external_thread_id)
    }

    fn image_input(&self, _external_thread_id: &str) -> bool {
        self.client.image_input()
    }

    async fn release_idle_threads(&self) -> Result<(), ClientFailure> {
        self.client.release_idle_threads().await.map_err(failure)
    }

    async fn release_thread(&self, thread_id: &str, _resumes: bool) -> Result<(), ClientFailure> {
        self.client.release_thread(thread_id).await.map_err(failure)
    }

    async fn read_history(&self, request: Value) -> Result<Value, ClientFailure> {
        self.client.read_history(&request).await.map(Value::Array).map_err(failure)
    }
}

