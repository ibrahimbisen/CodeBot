//! [`RuntimeClient`] on the Rust Claude client (`codebot_claude::agent::ClaudeAgentClient`; TS `ClaudeAgentClient`
//! built by the `claude` driver of `provider-drivers.ts`). The client already speaks the app's Codex-shaped protocol
//! (`thread/start`, `turn/start`, server requests, notifications), so this adapter maps its events and failures and
//! gives it the host facts the TS driver passes (`claudeAgentEnvironment(context)`, `claudeFallbackApiKey(context)`).
//!
//! Gate: [`selected`] (`CODEBOT_RUST_CLAUDE=0` brings back `nativeNotStarted`; the client is on by default).
//!
//! The user's MCP servers come from `ProviderContext::mcp_servers`, the prompt cache and compact window from
//! `prompt_cache_ttl` and `claude_compact_window` at each process start. The private files of a process (its servers and
//! the sign-in settings) go to the provider state directory. The Chrome and user-setup switches come from
//! `ProviderContext::claude_chrome` and `claude_user_setup`.
use super::client::{ClientFailure, ClientProcess, RuntimeClient, RuntimeEvent};
use super::{McpServerSource, ProviderContext, cli, drivers};
use async_trait::async_trait;
use codebot_claude::agent::{AgentEvent, ClaudeAgentClient, ClaudeCli, ClaudeFailure, ClaudeHost, CliSource};
use codebot_claude::agent_env::{AgentEnvInput, agent_environment};
use codebot_runtime::agent_client::{Capabilities, ClientMembers, ContextCompaction};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::sync::mpsc;

/// The Claude client serves `claude` unless `CODEBOT_RUST_CLAUDE=0`.
pub fn selected() -> bool {
    std::env::var("CODEBOT_RUST_CLAUDE").map_or(true, |value| value != "0")
}

/// The environment of each Claude process (`claudeAgentEnvironment(context)`), read at each start.
pub type EnvironmentSource = Arc<dyn Fn() -> Vec<(String, String)> + Send + Sync>;

struct Host {
    request_timeout: Duration,
    environment: EnvironmentSource,
    api_key: Option<String>,
    /// `context.claudeUserSetup`: read at each turn.
    user_setup: Arc<dyn Fn() -> bool + Send + Sync>,
    chrome: Arc<dyn Fn() -> bool + Send + Sync>,
    /// `context.mcpServers` with `reportMcpDrops`.
    mcp: Option<Arc<dyn McpServerSource>>,
    /// The choice of the MCP servers of the user's Claude Code setup.
    user_mcp: super::ClaudeUserMcpSource,
    /// The per-call decision about the tools that Claude runs itself.
    gate: Option<Arc<dyn super::ExternalToolGate>>,
    private_files: PathBuf,
}

/// `CLAUDE_MCP_USER_AGENT`.
const CLAUDE_MCP_USER_AGENT: &str = "claude-code-mcp-client";

#[async_trait]
impl ClaudeHost for Host {
    async fn user_mcp(&self, agent_id: Option<String>) -> Option<codebot_claude::user_mcp::UserMcpChoice> {
        (self.user_mcp)(agent_id).await
    }
    fn user_setup(&self) -> bool {
        (self.user_setup)()
    }
    fn chrome(&self) -> bool {
        (self.chrome)()
    }
    fn request_timeout(&self) -> Duration {
        self.request_timeout
    }
    fn private_file_directory(&self) -> PathBuf {
        self.private_files.clone()
    }
    fn external_tool_refusal(&self, thread_id: &str, turn_id: &str) -> Option<String> {
        self.gate.as_ref()?.refusal(thread_id, turn_id)
    }
    fn agent_environment(&self) -> Option<Vec<(String, String)>> {
        Some((self.environment)())
    }
    fn fallback_api_key(&self) -> Option<String> {
        self.api_key.clone()
    }
    async fn user_mcp_servers(&self, agent_id: Option<String>, computer_use: bool) -> Vec<(String, Value)> {
        let Some(mcp) = &self.mcp else { return Vec::new() };
        let usable = match mcp.usable(agent_id, computer_use).await {
            Ok(usable) => usable,
            Err(error) => {
                tracing::warn!(error = %codebot_runtime::redaction::redact_text(&error), "Claude starts without the user's MCP servers.");
                return Vec::new();
            }
        };
        let (servers, dropped) = codebot_providers::acp_mcp::claude_mcp_servers(&usable, Some(CLAUDE_MCP_USER_AGENT));
        mcp.report_drops("claude", &Value::Array(dropped));
        servers
    }
}

/// `claudeAgentEnvironment(context)(process.env)`: the prompt cache switch, the subagent defaults, then the agent
/// and provider variables.
fn environment(context: &dyn ProviderContext) -> EnvironmentSource {
    let mut own = context.agent_environment();
    for (name, value) in context.account_environment() {
        codebot_claude::agent_env::set(&mut own, &name, &value);
    }
    for (name, value) in context.provider_environment("claude") {
        codebot_claude::agent_env::set(&mut own, &name, &value);
    }
    let (ttl, compact_window) = (context.prompt_cache_ttl(), context.claude_compact_window());
    Arc::new(move || {
        let inherited: Vec<(String, String)> = std::env::vars().collect();
        agent_environment(&AgentEnvInput {
            inherited: &inherited,
            own: &own,
            prompt_cache_1h: ttl() == "1h",
            compact_window: compact_window(),
        })
    })
}

/// `claudeFallbackApiKey(context)`: the saved key, unless the user's variables carry their own credentials.
fn fallback_api_key(context: &dyn ProviderContext) -> Option<String> {
    let variables = context.provider_environment("claude");
    let own = !context.account_environment().is_empty()
        || variables.iter().any(|(name, _)| name == "ANTHROPIC_API_KEY" || name == "ANTHROPIC_AUTH_TOKEN");
    if own { None } else { context.api_key("claude") }
}

pub struct ClaudeRuntimeClient {
    client: ClaudeAgentClient,
    events: Mutex<Option<mpsc::UnboundedReceiver<AgentEvent>>>,
    stopping: Arc<AtomicBool>,
}

impl ClaudeRuntimeClient {
    pub fn new(
        cli: &cli::CliInfo,
        request_timeout: Duration,
        environment: Vec<(String, String)>,
        api_key: Option<String>,
    ) -> Self {
        let environment: EnvironmentSource = Arc::new(move || environment.clone());
        Self::with_switches(cli, request_timeout, environment, api_key, Arc::new(|| false), Arc::new(|| false), None, super::no_user_mcp(), None, Vec::new(), None)
    }

    pub fn with_switches(
        cli: &cli::CliInfo,
        request_timeout: Duration,
        environment: EnvironmentSource,
        api_key: Option<String>,
        user_setup: Arc<dyn Fn() -> bool + Send + Sync>,
        chrome: Arc<dyn Fn() -> bool + Send + Sync>,
        mcp: Option<Arc<dyn McpServerSource>>,
        user_mcp: super::ClaudeUserMcpSource,
        gate: Option<Arc<dyn super::ExternalToolGate>>,
        launch_arguments: Vec<String>,
        state_directory: Option<PathBuf>,
    ) -> Self {
        let private_files = state_directory.unwrap_or_else(|| std::env::temp_dir().join("codebot-claude"));
        let host = Arc::new(Host { request_timeout, environment, api_key, user_setup, chrome, mcp, user_mcp, gate, private_files });
        let source = match cli.source {
            cli::CliSource::System => CliSource::System,
            cli::CliSource::Managed => CliSource::Managed,
        };
        let info = ClaudeCli {
            executable: cli.executable.clone(),
            version: cli.version.clone(),
            source,
            launch_path: cli.launch_path.clone(),
            launch_arguments,
        };
        let (client, events) = ClaudeAgentClient::new(host, info);
        Self { client, events: Mutex::new(Some(events)), stopping: Arc::default() }
    }

    /// The client of the `claude` driver (`createClient(cli, requestTimeoutMs, context)`).
    pub fn create(cli: &cli::CliInfo, request_timeout: Duration, context: &dyn ProviderContext) -> Self {
        Self::with_switches(
            cli,
            request_timeout,
            environment(context),
            fallback_api_key(context),
            context.claude_user_setup(),
            context.claude_chrome(),
            context.mcp_servers(),
            context.claude_user_mcp(),
            context.external_tool_gate(),
            context.launch_arguments(),
            context.provider_state_directory(),
        )
    }
}

fn failure(error: ClaudeFailure) -> ClientFailure {
    match error {
        ClaudeFailure::Timeout { method } => {
            ClientFailure::Timeout { provider_name: drivers::provider_name("claude").into(), method }
        }
        ClaudeFailure::TurnActive => ClientFailure::TurnActive(ClaudeFailure::TurnActive.to_string()),
        ClaudeFailure::MissingSession(id) => ClientFailure::MissingSession(ClaudeFailure::MissingSession(id).to_string()),
        ClaudeFailure::ModelLimited(message) => ClientFailure::ModelLimited(message),
        ClaudeFailure::Rpc { code, message } => ClientFailure::Rpc { code, message, data: None },
        other => ClientFailure::Other(other.to_string()),
    }
}

#[async_trait]
impl RuntimeClient for ClaudeRuntimeClient {
    fn provider(&self) -> &str {
        "claude"
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            provider: "claude".into(),
            context_compaction: Some(ContextCompaction::Native),
            compacts_on_demand: codebot_claude::agent::COMPACTS_ON_DEMAND,
            turn_context: codebot_claude::agent::TURN_CONTEXT,
            user_input_note: codebot_claude::agent::USER_INPUT_NOTE,
            structured_output: codebot_claude::agent::STRUCTURED_OUTPUT,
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

    async fn request(&self, method: &str, mut params: Value, timeout: Option<Duration>) -> Result<Value, ClientFailure> {
        if method == "turn/start" {
            let plan = params
                .get("clientUserMessageId")
                .and_then(Value::as_str)
                .is_some_and(crate::plan_mode::requested);
            if let Some(object) = params.as_object_mut() {
                object.insert("permissionMode".into(), Value::from(if plan { "plan" } else { "default" }));
            }
        }
        self.client.request(method, params, timeout).await.map_err(failure)
    }

    fn notify(&self, _method: &str, _params: Option<Value>) {
        self.client.notify();
    }

    fn respond(&self, id: &Value, result: Value) {
        self.client.respond(&id_text(id), result);
    }

    fn respond_error(&self, id: &Value, code: i64, message: &str, _data: Option<Value>) {
        self.client.respond_error(&id_text(id), code, message);
    }

    async fn stop(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        self.client.stop().await;
    }

    fn take_events(&self) -> Option<mpsc::UnboundedReceiver<RuntimeEvent>> {
        let mut source = self.events.lock().unwrap_or_else(PoisonError::into_inner).take()?;
        let stopping = Arc::clone(&self.stopping);
        let (sender, receiver) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Some(event) = source.recv().await {
                let mapped = match event {
                    AgentEvent::Notification { method, params } => RuntimeEvent::Notification { method, params },
                    AgentEvent::Request { id, method, params } => {
                        RuntimeEvent::Request { id: Value::from(id), method, params }
                    }
                    AgentEvent::RequestCancelled { id } => {
                        RuntimeEvent::RequestCancelled { id: Value::from(id), provider_stopped_waiting: false }
                    }
                    AgentEvent::Diagnostic { message } => {
                        RuntimeEvent::Diagnostic { message, during_stop: stopping.load(Ordering::SeqCst), stderr: false }
                    }
                    AgentEvent::Exit { message } => RuntimeEvent::Exit { message, detail: None, process_exit: false },
                };
                if sender.send(mapped).is_err() {
                    break;
                }
            }
        });
        Some(receiver)
    }

    fn members(&self) -> ClientMembers {
        ClientMembers {
            wakes_after_background_work: true,
            wake_after_lost_work: true,
            release_thread: true,
            holds_background_work: true,
            read_history: true,
            ..ClientMembers::default()
        }
    }

    fn can_release_process(&self) -> Option<bool> {
        Some(self.client.can_release_process())
    }

    fn runs_background_work(&self) -> bool {
        self.client.runs_background_work()
    }

    fn prompt_cache_ttl_ms(&self, external_thread_id: &str) -> Option<u64> {
        self.client.prompt_cache_ttl_ms(external_thread_id)
    }

    fn image_input(&self, _external_thread_id: &str) -> bool {
        codebot_claude::agent::IMAGE_INPUT
    }

    fn structured_output(&self) -> bool {
        true
    }

    async fn holds_background_work(&self, thread_id: &str) -> Result<bool, ClientFailure> {
        Ok(self.client.holds_background_work(thread_id))
    }

    async fn wakes_after_background_work(&self, thread_id: &str) -> Result<bool, ClientFailure> {
        Ok(self.client.wakes_after_background_work(thread_id))
    }

    async fn wake_after_lost_work(&self, thread_id: &str) -> Result<(), ClientFailure> {
        self.client.wake_after_lost_work(thread_id).await.map_err(failure)
    }

    async fn release_thread(&self, thread_id: &str, resumes: bool) -> Result<(), ClientFailure> {
        self.client.release_thread(thread_id, resumes);
        Ok(())
    }

    async fn release_idle_threads(&self) -> Result<(), ClientFailure> {
        self.client.release_idle_threads();
        Ok(())
    }

    async fn read_history(&self, request: Value) -> Result<Value, ClientFailure> {
        let mut fragments = Vec::new();
        let mut keep = |fragment| {
            fragments.push(fragment);
            true
        };
        self.consume_history(request, &mut keep).await?;
        Ok(Value::Array(fragments))
    }

    async fn consume_history(&self, request: Value, consume: &mut (dyn FnMut(Value) -> bool + Send)) -> Result<(), ClientFailure> {
        self.client.read_history(&request, consume).await.map_err(failure)
    }
}

fn id_text(id: &Value) -> String {
    match id {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::{ClientFactory, DriverFactory, EmptyContext};
    use serde_json::json;

    fn cli_info() -> cli::CliInfo {
        cli::CliInfo {
            executable: "/nonexistent/claude".into(),
            version: "2.1.0".into(),
            source: cli::CliSource::System,
            launch_path: None,
            incomplete: false,
        }
    }

    #[tokio::test]
    async fn the_driver_factory_makes_a_claude_client_that_starts() {
        let client = DriverFactory::default()
            .create("claude", &cli_info(), Duration::from_secs(5), &EmptyContext)
            .expect("claude has a client");
        assert_eq!(client.provider(), "claude");
        assert!(!client.running());
        client.start().expect("starts");
        assert!(client.running());
        let capabilities = client.capabilities();
        assert_eq!(capabilities.context_compaction, Some(ContextCompaction::Native));
        assert!(client.take_events().is_some());
        let answer = client.request("initialize", serde_json::json!({}), None).await.expect("initialize");
        assert_eq!(answer, serde_json::json!({}));
        client.stop().await;
        assert!(!client.running());
    }

    #[test]
    fn the_client_reads_the_user_setup_and_chrome_switches_of_the_context_at_each_call() {
        use std::sync::atomic::AtomicBool;
        struct Context(Arc<AtomicBool>);
        impl ProviderContext for Context {
            fn claude_user_setup(&self) -> Arc<dyn Fn() -> bool + Send + Sync> {
                let flag = Arc::clone(&self.0);
                Arc::new(move || flag.load(Ordering::SeqCst))
            }
        }
        let flag = Arc::new(AtomicBool::new(false));
        let context = Context(Arc::clone(&flag));
        let host = Host {
            request_timeout: Duration::from_secs(1),
            environment: Arc::new(Vec::new),
            api_key: None,
            user_setup: context.claude_user_setup(),
            chrome: context.claude_chrome(),
            mcp: None,
            user_mcp: crate::providers::no_user_mcp(),
            gate: None,
            private_files: PathBuf::new(),
        };
        assert!(!host.user_setup());
        flag.store(true, Ordering::SeqCst);
        assert!(host.user_setup());
        assert!(!host.chrome());
    }

    /// When Claude reaches its limit, the provider that takes over gets the steps that Claude did already.
    #[tokio::test]
    async fn the_work_steps_of_a_saved_chat_can_be_read() {
        let folder = tempfile::tempdir().expect("folder");
        let thread = "11111111-2222-4333-8444-555555555555";
        let row = |id: u32, parent: Value, kind: &str, content: Value| {
            json!({
                "type": kind,
                "uuid": format!("00000000-0000-4000-8000-{id:012}"),
                "parentUuid": parent,
                "sessionId": thread,
                "timestamp": "2026-12-01T10:00:00.000Z",
                "message": {"id": format!("msg_{id}"), "role": kind, "content": content},
            })
        };
        let parent = |id: u32| json!(format!("00000000-0000-4000-8000-{id:012}"));
        let rows = [
            row(1, Value::Null, "user", json!("Fix the bug")),
            row(2, parent(1), "assistant", json!([{"type": "tool_use", "id": "call-1", "name": "Bash", "input": {"command": "ls"}}])),
            row(3, parent(2), "user", json!([{"type": "tool_result", "tool_use_id": "call-1", "content": "a.rs"}])),
            row(4, parent(3), "assistant", json!([{"type": "text", "text": "Done."}])),
        ];
        let project = folder.path().join("projects/-work");
        std::fs::create_dir_all(&project).expect("project");
        std::fs::write(project.join(format!("{thread}.jsonl")), rows.map(|row| format!("{row}\n")).concat()).expect("transcript");

        let environment = vec![("CLAUDE_CONFIG_DIR".into(), folder.path().to_string_lossy().into_owned())];
        let client = ClaudeRuntimeClient::new(&cli_info(), Duration::from_secs(5), environment, None);
        let steps = crate::captured_steps::read_captured_steps(&client, thread, None, Duration::from_secs(10)).await.expect("steps");
        let text = steps.as_object().and_then(|turns| turns.values().next()).and_then(Value::as_str).expect("a turn");
        assert_eq!(text, "[work steps]\ntool Bash (in_progress)\n[end work steps]");
    }

    #[test]
    fn the_environment_has_the_subagent_defaults_and_the_provider_variables() {
        struct Context;
        impl ProviderContext for Context {
            fn provider_environment(&self, provider: &str) -> Vec<(String, String)> {
                assert_eq!(provider, "claude");
                vec![("CLAUDE_CODE_SUBAGENT_EFFORT".into(), "high".into())]
            }
            fn api_key(&self, _provider: &str) -> Option<String> {
                Some("test-key".into())
            }
        }
        let env = environment(&Context)();
        let get = |name: &str| env.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str());
        assert_eq!(get("ENABLE_PROMPT_CACHING_1H"), None);
        assert_eq!(get("CLAUDE_CODE_SUBAGENT_EFFORT"), Some("high"));
        assert_eq!(fallback_api_key(&Context), Some("test-key".into()));
    }

    #[test]
    fn the_one_hour_prompt_cache_setting_turns_on_the_long_cache() {
        struct Context;
        impl ProviderContext for Context {
            fn prompt_cache_ttl(&self) -> Arc<dyn Fn() -> String + Send + Sync> {
                Arc::new(|| "1h".to_owned())
            }
        }
        let env = environment(&Context)();
        assert!(env.iter().any(|(key, value)| key == "ENABLE_PROMPT_CACHING_1H" && value == "1"));
    }
}
