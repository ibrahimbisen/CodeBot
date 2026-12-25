//! The provider context with the host's own parts (`ProviderClientContext` of `agent-service.ts`): the app's context
//! ([`ProviderRuntime::set_context`](super::ProviderRuntime::set_context)) plus what the agent service itself gives
//! each client: the user's MCP servers with the per-agent access rules (`mcpServers`, `mcpEndpoint`,
//! `mcpToolRuntimes`, `reportMcpDrops`), the MCP redaction and the history store (`history(provider)`).
//!
//! Owner: AGENT-PROV.
use super::{BoxFuture, McpServerSource, McpStartupFailure, ProviderContext, ProviderHistory};
use crate::host::AgentHost;
use serde_json::Value;
use std::sync::{Arc, Weak};

/// The app's context with the host's parts.
pub struct HostContext {
    inner: Arc<dyn ProviderContext>,
    host: Weak<AgentHost>,
}

impl HostContext {
    pub fn new(inner: Arc<dyn ProviderContext>, host: Weak<AgentHost>) -> Self {
        Self { inner, host }
    }
}

/// The host's MCP servers for the provider clients ([`crate::service_parts::mcp::provider_usable_servers`]).
struct HostMcpServers(Weak<AgentHost>);

impl McpServerSource for HostMcpServers {
    fn usable(&self, agent_id: Option<String>, computer_use: bool) -> BoxFuture<Result<Vec<Value>, String>> {
        let host = self.0.upgrade();
        Box::pin(async move {
            let Some(host) = host else { return Ok(Vec::new()) };
            crate::service_parts::mcp::provider_usable_servers(host, agent_id, computer_use).await
        })
    }

    fn report_drops(&self, provider: &str, drops: &Value) {
        if let Some(host) = self.0.upgrade() {
            crate::service_parts::mcp::report_provider_drops(&host, provider, drops);
        }
    }

    fn secret_values(&self) -> Vec<String> {
        self.0.upgrade().map(|host| crate::service_parts::mcp::provider_secret_values(&host)).unwrap_or_default()
    }
}

/// The limited asker of a turn: the tools that the provider runs itself are closed in it.
struct HostToolGate(Weak<AgentHost>);

impl super::ExternalToolGate for HostToolGate {
    fn refusal(&self, thread_id: &str, turn_id: &str) -> Option<String> {
        let host = self.0.upgrade()?;
        let env = crate::tools::host_env::HostEnv::detached(&host);
        let params = serde_json::json!({ "threadId": thread_id, "turnId": turn_id });
        // A failure to decide closes the call.
        match crate::tools::share::limited_call(&env, &params) {
            Ok(false) => None,
            _ => Some(crate::tools::share::OWNER_TOOLS_TEXT.to_string()),
        }
    }
}

fn marked(environment: Vec<(String, String)>) -> Vec<(String, String)> {
    std::iter::once(crate::background_processes::agent_process_marker()).chain(environment).collect()
}

impl ProviderContext for HostContext {
    fn api_key(&self, provider: &str) -> Option<String> {
        self.inner.api_key(provider)
    }
    fn agent_environment(&self) -> Vec<(String, String)> {
        marked(self.inner.agent_environment())
    }
    fn has_provider_account(&self, provider: &str, account_id: &str) -> bool {
        self.inner.has_provider_account(provider, account_id)
    }
    fn tool_gate(&self) -> codebot_runtime::tool_catalog::Gate {
        self.host.upgrade().map_or_else(|| self.inner.tool_gate(), |host| host.tools().gate())
    }
    fn provider_environment(&self, provider: &str) -> Vec<(String, String)> {
        self.inner.provider_environment(provider)
    }
    fn account_environment(&self) -> Vec<(String, String)> {
        self.inner.account_environment()
    }
    fn account_key(&self, provider: &str, account_id: &str) -> Option<String> {
        self.inner.account_key(provider, account_id)
    }
    fn set_account_key(&self, provider: &str, account_id: &str, key: Option<&str>) -> Result<(), String> {
        self.inner.set_account_key(provider, account_id, key)
    }
    fn account_setup(&self, provider: &str, account_id: &str) -> Option<super::AccountSetup> {
        self.inner.account_setup(provider, account_id)
    }
    fn account_removed(&self, provider: &str, account_id: &str) -> BoxFuture<()> {
        self.inner.account_removed(provider, account_id)
    }
    fn launch_arguments(&self) -> Vec<String> {
        self.inner.launch_arguments()
    }
    fn claude_user_setup(&self) -> Arc<dyn Fn() -> bool + Send + Sync> {
        self.inner.claude_user_setup()
    }
    fn claude_user_mcp(&self) -> super::ClaudeUserMcpSource {
        let (source, host) = (self.inner.claude_user_mcp(), self.host.clone());
        Arc::new(move |agent_id: Option<String>| {
            let of_member = |host: Arc<AgentHost>| agent_id.as_deref().is_some_and(|id| host.member_of_agent(id).is_some());
            if host.upgrade().is_some_and(of_member) { super::done(None) } else { source(agent_id) }
        })
    }
    fn claude_chrome(&self) -> Arc<dyn Fn() -> bool + Send + Sync> {
        self.inner.claude_chrome()
    }
    fn custom_providers_on(&self, harness: &str) -> usize {
        self.inner.custom_providers_on(harness)
    }
    fn saved_custom_agents(&self) -> usize {
        self.inner.saved_custom_agents()
    }
    fn custom_providers(&self, harness: &str) -> Vec<Value> {
        self.inner.custom_providers(harness)
    }
    fn custom_agent_configs(&self) -> Vec<Value> {
        self.inner.custom_agent_configs()
    }
    fn custom_provider_summaries(&self) -> Option<Vec<Value>> {
        self.inner.custom_provider_summaries()
    }
    fn custom_agent_summaries(&self) -> Option<Vec<Value>> {
        self.inner.custom_agent_summaries()
    }
    fn resolve_agent_command(&self, command: &str) -> Result<Option<String>, String> {
        self.inner.resolve_agent_command(command)
    }
    fn agent_launch_path(&self) -> Option<String> {
        self.inner.agent_launch_path()
    }
    /// `#mcp.redact(text)`: the gateway's redaction when the host runs.
    fn redact_mcp(&self, text: &str) -> String {
        let text = self.inner.redact_mcp(text);
        match self.host.upgrade() {
            Some(host) => crate::service_parts::mcp::redact(&host, &text),
            None => text,
        }
    }
    fn bundled_executable(&self, cli_provider: &str) -> Option<String> {
        self.inner.bundled_executable(cli_provider)
    }
    fn bundled_executables_read(&self) -> BoxFuture<()> {
        self.inner.bundled_executables_read()
    }
    fn save_custom_provider(&self, input: Value) -> BoxFuture<Result<Value, String>> {
        self.inner.save_custom_provider(input)
    }
    fn save_provider_use(&self, provider: &str, on: bool) -> BoxFuture<Result<(), String>> {
        self.inner.save_provider_use(provider, on)
    }
    fn configured_mcp_server(&self, message: &str) -> Option<(String, bool)> {
        match self.host.upgrade() {
            Some(host) => crate::service_parts::mcp_failures::server_in_diagnostic(&host, message),
            None => self.inner.configured_mcp_server(message),
        }
    }
    fn mcp_startup_failure(&self, provider: &str, key: &str, message: &str) -> Option<McpStartupFailure> {
        match self.host.upgrade() {
            Some(host) => crate::service_parts::mcp_failures::startup_failure(&host, provider, key),
            None => self.inner.mcp_startup_failure(provider, key, message),
        }
    }
    fn report_mcp_sign_in(&self, provider: &str, server: &str, text: &str) -> bool {
        match self.host.upgrade() {
            Some(host) => {
                crate::service_parts::mcp::gateway(&host).report_sign_in_failure(provider, server, text);
                true
            }
            None => self.inner.report_mcp_sign_in(provider, server, text),
        }
    }
    fn save_installed_cli_choice(&self, provider: &str, installed: bool) -> BoxFuture<Result<(), String>> {
        self.inner.save_installed_cli_choice(provider, installed)
    }
    fn mcp_servers(&self) -> Option<Arc<dyn McpServerSource>> {
        if self.host.upgrade().is_none() {
            return self.inner.mcp_servers();
        }
        Some(Arc::new(HostMcpServers(self.host.clone())))
    }
    fn external_tool_gate(&self) -> Option<Arc<dyn super::ExternalToolGate>> {
        if self.host.upgrade().is_none() {
            return self.inner.external_tool_gate();
        }
        Some(Arc::new(HostToolGate(self.host.clone())))
    }
    fn history(&self, provider: &str) -> Option<Arc<dyn ProviderHistory>> {
        if self.host.upgrade().is_none() {
            return self.inner.history(provider);
        }
        Some(super::history_store::host_history(self.host.clone(), provider))
    }
    fn prompt_cache_ttl(&self) -> Arc<dyn Fn() -> String + Send + Sync> {
        self.inner.prompt_cache_ttl()
    }
    fn claude_compact_window(&self) -> Arc<dyn Fn() -> Option<i64> + Send + Sync> {
        self.inner.claude_compact_window()
    }
    fn provider_state_directory(&self) -> Option<std::path::PathBuf> {
        match self.host.upgrade() {
            Some(host) => Some(host.user_data().join("provider-state")),
            None => self.inner.provider_state_directory(),
        }
    }
    /// `(modelId) => endpoints.serves(modelId, "opencode")`.
    fn serves_model(&self) -> Option<Arc<dyn Fn(&str) -> bool + Send + Sync>> {
        if self.host.upgrade().is_none() {
            return self.inner.serves_model();
        }
        let host = self.host.clone();
        Some(Arc::new(move |model: &str| host.upgrade().is_none_or(|host| host.endpoints().serves(model, "opencode"))))
    }
    fn confinement(&self) -> Option<super::confinement::ProcessConfinement> {
        self.inner.confinement()
    }
    fn agent_environment_reader(&self, git: super::AgentGitConfig) -> super::EnvironmentSource {
        let environment = self.inner.agent_environment_reader(git);
        Arc::new(move || marked(environment()))
    }
    fn api_key_reader(&self, provider: &str) -> Arc<dyn Fn() -> Option<String> + Send + Sync> {
        self.inner.api_key_reader(provider)
    }
    fn opencode_server(&self) -> Option<codebot_providers::opencode_remote::Connection> {
        self.inner.opencode_server()
    }
}
