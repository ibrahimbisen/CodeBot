//! [`RuntimeClient`] on the Rust Claude client (`codebot_claude::agent::ClaudeAgentClient`; TS `ClaudeAgentClient`
//! built by the `claude` driver of `provider-drivers.ts`). The client already speaks the app's Codex-shaped protocol
//! (`thread/start`, `turn/start`, server requests, notifications), so this adapter maps its events and failures and
//! gives it the host facts the TS driver passes (`claudeAgentEnvironment(context)`, `claudeFallbackApiKey(context)`).
//!
//! Gate: [`selected`] (`CODEBOT_RUST_CLAUDE=0` brings back `nativeNotStarted`; the client is on by default).
//!
//! Not here: the in-process MCP servers of the user (`sdkMcpServers`) and the provider state directory (their
//! `ProviderContext` members do not exist yet); the client's own defaults apply. The Chrome and user-setup switches
//! come from `ProviderContext::claude_chrome` and `claude_user_setup`.
use super::client::{ClientFailure, RuntimeClient, RuntimeEvent};
use super::{ProviderContext, cli, drivers};
use async_trait::async_trait;
use codebot_claude::agent::{AgentEvent, ClaudeAgentClient, ClaudeCli, ClaudeFailure, ClaudeHost, CliSource};
use codebot_claude::agent_env::{AgentEnvInput, agent_environment};
use codebot_runtime::agent_client::{Capabilities, ClientMembers, ContextCompaction};
use serde_json::Value;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::sync::mpsc;

/// The Claude client serves `claude` unless `CODEBOT_RUST_CLAUDE=0`.
pub fn selected() -> bool {
    std::env::var("CODEBOT_RUST_CLAUDE").map_or(true, |value| value != "0")
}

struct Host {
    request_timeout: Duration,
    environment: Vec<(String, String)>,
    api_key: Option<String>,
    /// `context.claudeUserSetup`: read at each turn.
    user_setup: Arc<dyn Fn() -> bool + Send + Sync>,
    chrome: Arc<dyn Fn() -> bool + Send + Sync>,
    user_mcp: super::ClaudeUserMcpSource,
}

#[async_trait]
impl ClaudeHost for Host {
    async fn user_mcp(&self) -> Option<codebot_claude::user_mcp::UserMcpChoice> {
        (self.user_mcp)().await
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
    fn agent_environment(&self) -> Option<Vec<(String, String)>> {
        Some(self.environment.clone())
    }
    fn fallback_api_key(&self) -> Option<String> {
        self.api_key.clone()
    }
}

/// `claudeAgentEnvironment(context)(process.env)`: the prompt cache switch, the subagent defaults, then the agent
/// and provider variables.
fn environment(context: &dyn ProviderContext) -> Vec<(String, String)> {
    let inherited: Vec<(String, String)> = std::env::vars().collect();
    let mut own = context.agent_environment();
    for (name, value) in context.provider_environment("claude") {
        codebot_claude::agent_env::set(&mut own, &name, &value);
    }
    agent_environment(&AgentEnvInput { inherited: &inherited, own: &own, prompt_cache_1h: true, compact_window: None })
}

/// `claudeFallbackApiKey(context)`: the saved key, unless the user's variables carry their own credentials.
fn fallback_api_key(context: &dyn ProviderContext) -> Option<String> {
    let variables = context.provider_environment("claude");
    let own = variables.iter().any(|(name, _)| name == "ANTHROPIC_API_KEY" || name == "ANTHROPIC_AUTH_TOKEN");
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
        Self::with_switches(cli, request_timeout, environment, api_key, Arc::new(|| false), Arc::new(|| false), super::no_user_mcp())
    }

    pub fn with_switches(
        cli: &cli::CliInfo,
        request_timeout: Duration,
        environment: Vec<(String, String)>,
        api_key: Option<String>,
        user_setup: Arc<dyn Fn() -> bool + Send + Sync>,
        chrome: Arc<dyn Fn() -> bool + Send + Sync>,
        user_mcp: super::ClaudeUserMcpSource,
    ) -> Self {
        let host = Arc::new(Host { request_timeout, environment, api_key, user_setup, chrome, user_mcp });
        let source = match cli.source {
            cli::CliSource::System => CliSource::System,
            cli::CliSource::Managed => CliSource::Managed,
        };
        let info = ClaudeCli {
            executable: cli.executable.clone(),
            version: cli.version.clone(),
            source,
            launch_path: cli.launch_path.clone(),
            launch_arguments: Vec::new(),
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
            context.claude_user_mcp(),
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
        ClientMembers { wakes_after_background_work: true, holds_background_work: true, ..ClientMembers::default() }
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

    async fn holds_background_work(&self, thread_id: &str) -> Result<bool, ClientFailure> {
        Ok(self.client.holds_background_work(thread_id))
    }

    async fn wakes_after_background_work(&self, thread_id: &str) -> Result<bool, ClientFailure> {
        Ok(self.client.wakes_after_background_work(thread_id))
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
        let client = DriverFactory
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
            environment: Vec::new(),
            api_key: None,
            user_setup: context.claude_user_setup(),
            chrome: context.claude_chrome(),
            user_mcp: crate::providers::no_user_mcp(),
        };
        assert!(!host.user_setup());
        flag.store(true, Ordering::SeqCst);
        assert!(host.user_setup());
        assert!(!host.chrome());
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
        let env = environment(&Context);
        let get = |name: &str| env.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str());
        assert_eq!(get("ENABLE_PROMPT_CACHING_1H"), Some("1"));
        assert_eq!(get("CLAUDE_CODE_SUBAGENT_EFFORT"), Some("high"));
        assert_eq!(fallback_api_key(&Context), Some("test-key".into()));
    }
}
