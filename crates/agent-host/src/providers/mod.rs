//! The provider runtime of the agent service (`ProviderRuntime` of `src/backend/agent/provider-runtime.ts`): the
//! provider CLIs (lookup, start, sign-in check, restart with backoff), the per-provider status (`AgentStatus`), the
//! model list, the clients of the turn engine, and the reloads after a credential or custom provider change.
//!
//! - [`runtime`]: the state machine ([`ProviderRuntime`]).
//! - [`status`]: the `AgentStatus` value and its provider rows.
//! - [`cli`]: the CLI lookup of `src/backend/cli.ts`.
//! - [`drivers`]: the built-in drivers as the runtime reads them.
//! - [`client`]: the provider clients ([`client::RuntimeClient`]) and the engine's view of them.
//! - [`catalog`]: the model catalog.
//! - [`source_match`]: the port of `matchingSourceKeys`.
//! - [`diagnostics`]: the provider stderr classifiers and the crash patterns.
//!
//! The parts of the agent service that the runtime calls (`ProviderHooks` of TS) are [`ProviderHooks`]; the provider
//! settings and credentials (`ProviderClientContext` of TS) are [`ProviderContext`]; both have idle defaults.
//!
//! Owner: AGENT-PROV.
pub mod account_store;
pub mod account_use;
pub mod acp_client;
pub mod acp_drivers;
pub mod antigravity;
pub mod catalog;
pub mod claude_client;
pub mod cli;
pub mod client;
pub mod confinement;
pub mod diagnostics;
pub mod drivers;
pub mod agent_update;
pub mod failover;
pub mod history_store;
pub mod host_context;
pub mod mcp_bridge;
pub mod muse_client;
pub mod pi_client;
pub mod custom_agents_client;
pub mod host_hooks;
pub mod model_choice;
pub mod person_accounts;
pub mod project_use;
pub mod unlisted_models;
#[cfg(test)]
mod environment_tests;
pub mod ports;
pub mod runtime;
pub mod service;
pub mod sign_in_waits;
pub mod source_match;
pub mod status;

pub use client::{ClientWait, NO_HISTORY_READER, ReaderEvent, RuntimeClient, UNREADABLE_HISTORY};
pub use ports::register_ports;
pub use runtime::{BindClient, ProviderError, ProviderFailed, ProviderRuntime, ProviderRuntimeOptions};

use client::ClientHandle;
use serde_json::Value;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

/// A future that the runtime can hand to its spawner.
pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

/// The variables of a provider process, read at each start of one.
pub type EnvironmentSource = Arc<dyn Fn() -> Vec<(String, String)> + Send + Sync>;

/// `AgentGitConfigForm`: how the agent environment carries the git settings of the GitHub connection. `Count` is for
/// Claude: its sandbox sets `GIT_CONFIG_PARAMETERS` for each command and goes on with the list of `GIT_CONFIG_COUNT`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AgentGitConfig {
    #[default]
    Parameters,
    Count,
}

/// Runs a job of the runtime (a timer, a client event, background work) where the state of the service changes: the
/// agent thread in the app, `tokio::spawn` in tests. Jobs start in the order they are given.
pub type Spawner = Arc<dyn Fn(BoxFuture<()>) -> bool + Send + Sync>;

fn done<T: Send + 'static>(value: T) -> BoxFuture<T> {
    Box::pin(std::future::ready(value))
}

/// `ProviderHooks` of TS: what the runtime asks of the rest of the agent service. The defaults are the answers of a
/// service with no agent, no turn and no queue.
pub trait ProviderHooks: Send + Sync {
    /// `bindClient(client)`: the engine side of a new client (its events reach [`ProviderHooks::client_event`]).
    fn bind_client(&self, _client: &Arc<ClientHandle>) {}
    /// One event of a client, after it is in the engine's stream and before the runtime handles it (the TS listeners
    /// of `bindClient` come first).
    fn client_event(&self, _client: &Arc<ClientHandle>, _event: &client::RuntimeEvent) {}
    fn on_providers_ready(&self) -> BoxFuture<Result<(), String>> {
        done(Ok(()))
    }
    fn on_provider_lost(&self, _client: &Arc<ClientHandle>) {}
    fn on_client_stopped(&self, _client: &Arc<ClientHandle>) -> BoxFuture<()> {
        done(())
    }
    /// `onAgentClientLost(agentId, client)`: the own process of an agent ended by itself.
    fn on_agent_client_lost(&self, _agent_id: &str, _client: &Arc<ClientHandle>) {}
    /// `onAccountSignedIn(provider, accountId)`.
    fn on_account_signed_in(&self, _provider: &str, _account_id: &str) {}
    /// `afterIdleCheck()`.
    fn after_idle_check(&self) -> BoxFuture<()> {
        done(())
    }
    /// `releasePersonWaits(provider)`: the questions that wait for the user leave their turns.
    fn release_person_waits(&self, _provider: &str) {}
    /// `endDroppedTurns(provider)`: the turns that the app shows as working and that the provider does not run end.
    fn end_dropped_turns(&self, _provider: &str) {}
    fn is_stopping(&self) -> bool {
        false
    }
    fn is_provider_busy(&self, _provider: &str) -> bool {
        false
    }
    /// `isProviderBusyApartFrom?(provider, agentId)`: `None` when the service has no such hook.
    fn is_provider_busy_apart_from(&self, _provider: &str, _agent_id: &str) -> Option<bool> {
        None
    }
    fn is_agent_busy(&self, _agent_id: &str) -> bool {
        false
    }
    fn agent_name(&self, _agent_id: &str) -> Option<String> {
        None
    }
    fn agent_accounts(&self, _provider: &str) -> Vec<String> {
        Vec::new()
    }
    fn is_provider_assigned(&self, _provider: &str) -> bool {
        false
    }
    fn shared_root(&self) -> PathBuf {
        PathBuf::new()
    }
    fn on_provider_resumed(&self, _provider: &str) {}
    fn on_provider_held(&self, _provider: &str) {}
    fn on_provider_activated(&self, _provider: &str, _config_revision: u64) -> BoxFuture<Result<(), String>> {
        done(Ok(()))
    }
    fn on_models_relisted(&self, _provider: &str, _config_revision: u64) {}
    fn on_accounts_changed(&self) {}
    fn on_account_models_listed(&self, _provider: &str, _account_id: &str) {}
    fn on_providers_unready(&self) {}
    fn capture_config_revision(&self) -> u64 {
        0
    }
    /// `endpointsPending?(harness)`: `None` when the service has no such hook.
    fn endpoints_pending(&self, _harness: &str) -> Option<bool> {
        None
    }
    /// `conversation.clearLoadedThreads()`.
    fn clear_loaded_threads(&self) {}
    /// `conversation.unloadClientThreads(client)`.
    fn unload_client_threads(&self, _client: &Arc<ClientHandle>) {}
    /// `conversation.clientThreads(client)`.
    fn client_threads(&self, _client: &Arc<ClientHandle>) -> Vec<String> {
        Vec::new()
    }
}

pub type ClaudeUserMcpSource =
    Arc<dyn Fn(Option<String>) -> BoxFuture<Option<codebot_claude::user_mcp::UserMcpChoice>> + Send + Sync>;

pub fn no_user_mcp() -> ClaudeUserMcpSource {
    Arc::new(|_| done(None))
}

/// The hooks of a service with nothing in it.
pub struct IdleHooks;

impl ProviderHooks for IdleHooks {}

/// `ProviderClientContext` and the settings of TS that the runtime reads. The defaults: no key, no variable, no custom
/// provider or agent, no copy of a CLI in the app.
pub trait ProviderContext: Send + Sync {
    /// `credentials.apiKey(provider)`.
    fn api_key(&self, _provider: &str) -> Option<String> {
        None
    }
    /// `agentEnvironment()`: the variables of every agent process (the display variables and the GitHub connector's;
    /// `application-services.ts`). The shell sets them (CORE3, CONN); none until then.
    fn agent_environment(&self) -> Vec<(String, String)> {
        Vec::new()
    }
    /// `providerAccounts.account(provider, accountId) != null`: the provider has this added account. ProviderAccounts
    /// is not in the host yet (none until then; the shell or the accounts port answers it).
    fn has_provider_account(&self, _provider: &str, _account_id: &str) -> bool {
        false
    }
    /// `toolGate()`: the advanced features and the browser gate that shape the tool catalog (the channel and catalog
    /// tools that a facade agent gets through the MCP bridge). The defaults of a new app until the shell sets them.
    fn tool_gate(&self) -> codebot_runtime::tool_catalog::Gate {
        crate::tools::default_gate()
    }
    /// `providerEnvironment(provider)`: the variables the user set for the provider.
    fn provider_environment(&self, _provider: &str) -> Vec<(String, String)> {
        Vec::new()
    }
    fn account_environment(&self) -> Vec<(String, String)> {
        Vec::new()
    }
    /// `credentials.accountKeys.get(provider, accountId)`: the API key of a key account (Cursor).
    fn account_key(&self, _provider: &str, _account_id: &str) -> Option<String> {
        None
    }
    /// `credentials.accountKeys.set(provider, accountId, key)`: `None` removes the key.
    fn set_account_key(&self, _provider: &str, _account_id: &str, _key: Option<&str>) -> Result<(), String> {
        Err("This part of the app is not ready yet.".to_owned())
    }
    /// `host.instance(provider, accountId)`: the setup of an added account, `None` when the user gave it none.
    fn account_setup(&self, _provider: &str, _account_id: &str) -> Option<AccountSetup> {
        None
    }
    /// `host.instanceRemoved(provider, accountId)`: the setup of a removed account and its saved values go too.
    fn account_removed(&self, _provider: &str, _account_id: &str) -> BoxFuture<()> {
        Box::pin(async {})
    }
    /// `cli.launchArguments`: the user's arguments for the CLI of the account that this client runs for.
    fn launch_arguments(&self) -> Vec<String> {
        Vec::new()
    }
    /// `context.claudeUserSetup`: the "Use my Claude Code setup" switch. The client calls it at each turn, so a change
    /// applies to the next turn. Off until the app answers (the default of the setting).
    fn claude_user_setup(&self) -> Arc<dyn Fn() -> bool + Send + Sync> {
        Arc::new(|| false)
    }
    fn claude_user_mcp(&self) -> ClaudeUserMcpSource {
        no_user_mcp()
    }
    /// `context.claudeChrome`: the "Claude in Chrome" switch, called at each thread start.
    fn claude_chrome(&self) -> Arc<dyn Fn() -> bool + Send + Sync> {
        Arc::new(|| false)
    }
    /// `customProvidersOn(customProviders, harness)().length`.
    fn custom_providers_on(&self, _harness: &str) -> usize {
        0
    }
    /// `savedCustomAgents(credentials).length`.
    fn saved_custom_agents(&self) -> usize {
        0
    }
    fn custom_providers(&self, _harness: &str) -> Vec<Value> {
        Vec::new()
    }
    fn custom_agent_configs(&self) -> Vec<Value> {
        Vec::new()
    }
    /// `customProviderChanges.list()`: the summaries of the custom providers (no keys). `None`: not known.
    fn custom_provider_summaries(&self) -> Option<Vec<Value>> {
        None
    }
    /// `customAgentChanges.list()`: the summaries of the custom agents (no secret values). `None`: not known.
    fn custom_agent_summaries(&self) -> Option<Vec<Value>> {
        None
    }
    fn resolve_agent_command(&self, _command: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn agent_launch_path(&self) -> Option<String> {
        None
    }
    /// `redactMcp(text)`: hides the secrets of the MCP servers.
    fn redact_mcp(&self, text: &str) -> String {
        text.to_string()
    }
    /// `bundledExecutables[cliProvider]`: the copy of the CLI in the app.
    fn bundled_executable(&self, _cli_provider: &str) -> Option<String> {
        None
    }
    fn bundled_executables_read(&self) -> BoxFuture<()> {
        Box::pin(async {})
    }
    /// The settings' `saveCustomProvider(input)` (`customProviderChanges.save`): the new provider and the restart of
    /// its harness, as `{ providers, restart }`. The app answers it; a refused id that exists is its job too.
    fn save_custom_provider(&self, _input: Value) -> BoxFuture<Result<Value, String>> {
        done(Err("This part of the app is not ready yet.".to_owned()))
    }
    /// `saveProviderUse(provider, on)`.
    fn save_provider_use(&self, _provider: &str, _on: bool) -> BoxFuture<Result<(), String>> {
        done(Ok(()))
    }
    /// `#configuredMcpServerIn(message)`: the configured MCP server that a diagnostic names, as `(name, builtIn)`.
    fn configured_mcp_server(&self, _message: &str) -> Option<(String, bool)> {
        None
    }
    /// The configured MCP server of a failed `mcpServer/startupStatus/updated` (`key`: its `name`); the context also
    /// records the failure (`recordMcpStartFailure`). `None`: no configured server has this key.
    fn mcp_startup_failure(&self, _provider: &str, _key: &str, _message: &str) -> Option<McpStartupFailure> {
        None
    }
    /// `reportMcpSignIn?(provider, server, text)`: true when the service shows the sign-in itself.
    fn report_mcp_sign_in(&self, _provider: &str, _server: &str, _text: &str) -> bool {
        false
    }
    /// `saveInstalledCliChoice(provider, installed)`.
    fn save_installed_cli_choice(&self, _provider: &str, _installed: bool) -> BoxFuture<Result<(), String>> {
        done(Ok(()))
    }
    /// `context.mcpServers` with `mcpToolRuntimes`, `mcpEndpoint` and `reportMcpDrops`: the user's MCP servers that an
    /// agent may use (Settings > MCP, the signed-in servers through the gateway). `None`: the app has no MCP servers.
    fn mcp_servers(&self) -> Option<Arc<dyn McpServerSource>> {
        None
    }
    /// The per-call decision about the tools of the user's MCP servers that the provider runs itself.
    fn external_tool_gate(&self) -> Option<Arc<dyn ExternalToolGate>> {
        None
    }
    /// `context.history(provider)`: the app's store of the provider's turns (`providerHistoryPersistence`).
    fn history(&self, _provider: &str) -> Option<Arc<dyn ProviderHistory>> {
        None
    }
    /// `context.promptCacheTtl()`: `"5m"` or `"1h"` (Settings > Prompt cache). Read at each process start.
    fn prompt_cache_ttl(&self) -> Arc<dyn Fn() -> String + Send + Sync> {
        Arc::new(|| "5m".to_owned())
    }
    /// `context.claudeCompactWindow()`: the token count where Claude compacts, `None` for Claude's own default.
    fn claude_compact_window(&self) -> Arc<dyn Fn() -> Option<i64> + Send + Sync> {
        Arc::new(|| None)
    }
    /// The `confinement` of `createClient`: the folders of the Workspace only agent whose own process this client
    /// starts, `None` for a process that is not confined.
    fn confinement(&self) -> Option<confinement::ProcessConfinement> {
        None
    }
    /// `providerStateDirectory`: the app's private folder for the files that a provider client writes for its CLI
    /// (`<userData>/provider-state`), `None` for the system temporary folder.
    fn provider_state_directory(&self) -> Option<std::path::PathBuf> {
        None
    }
    /// `context.servesModel`: `endpoints.serves(modelId, "opencode")`, false for a model of a held-back endpoint.
    fn serves_model(&self) -> Option<Arc<dyn Fn(&str) -> bool + Send + Sync>> {
        None
    }
    /// `() => context.agentEnvironment(inherited, git)`: the agent environment read again at each call (a client reads it
    /// at each start of a process or at each request). The default keeps the value of now.
    fn agent_environment_reader(&self, _git: AgentGitConfig) -> EnvironmentSource {
        let now = self.agent_environment();
        Arc::new(move || now.clone())
    }
    /// `() => context.apiKey(provider)`: the saved key read again at each call. The default keeps the value of now.
    fn api_key_reader(&self, provider: &str) -> Arc<dyn Fn() -> Option<String> + Send + Sync> {
        let now = self.api_key(provider);
        Arc::new(move || now.clone())
    }
    /// `credentials.openCodeServer()`: the OpenCode server that OpenCode runs on (Settings > Providers > OpenCode),
    /// `None` when OpenCode starts on this computer.
    fn opencode_server(&self) -> Option<codebot_providers::opencode_remote::Connection> {
        None
    }
}

/// `ProviderInstanceLaunch`: the setup that the user gave an added account (Settings > Providers). The revision changes
/// when the user saves it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AccountSetup {
    pub variables: Vec<(String, String)>,
    pub cli_path: Option<String>,
    pub launch_arguments: Vec<String>,
    pub revision: String,
}

/// The context of an agent's own confined process: the context of the shared process (or of the agent's account)
/// with the agent's confinement.
pub struct ConfinedContext {
    pub inner: Arc<dyn ProviderContext>,
    pub confinement: confinement::ProcessConfinement,
}

impl ProviderContext for ConfinedContext {
    fn api_key(&self, provider: &str) -> Option<String> {
        self.inner.api_key(provider)
    }
    fn agent_environment(&self) -> Vec<(String, String)> {
        self.inner.agent_environment()
    }
    fn has_provider_account(&self, provider: &str, account_id: &str) -> bool {
        self.inner.has_provider_account(provider, account_id)
    }
    fn tool_gate(&self) -> codebot_runtime::tool_catalog::Gate {
        self.inner.tool_gate()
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
    fn account_setup(&self, provider: &str, account_id: &str) -> Option<AccountSetup> {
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
    fn claude_user_mcp(&self) -> ClaudeUserMcpSource {
        self.inner.claude_user_mcp()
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
    fn redact_mcp(&self, text: &str) -> String {
        self.inner.redact_mcp(text)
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
        self.inner.configured_mcp_server(message)
    }
    fn mcp_startup_failure(&self, provider: &str, key: &str, message: &str) -> Option<McpStartupFailure> {
        self.inner.mcp_startup_failure(provider, key, message)
    }
    fn report_mcp_sign_in(&self, provider: &str, server: &str, text: &str) -> bool {
        self.inner.report_mcp_sign_in(provider, server, text)
    }
    fn save_installed_cli_choice(&self, provider: &str, installed: bool) -> BoxFuture<Result<(), String>> {
        self.inner.save_installed_cli_choice(provider, installed)
    }
    fn mcp_servers(&self) -> Option<Arc<dyn McpServerSource>> {
        self.inner.mcp_servers()
    }
    fn external_tool_gate(&self) -> Option<Arc<dyn ExternalToolGate>> {
        self.inner.external_tool_gate()
    }
    fn history(&self, provider: &str) -> Option<Arc<dyn ProviderHistory>> {
        self.inner.history(provider)
    }
    fn prompt_cache_ttl(&self) -> Arc<dyn Fn() -> String + Send + Sync> {
        self.inner.prompt_cache_ttl()
    }
    fn claude_compact_window(&self) -> Arc<dyn Fn() -> Option<i64> + Send + Sync> {
        self.inner.claude_compact_window()
    }
    fn confinement(&self) -> Option<confinement::ProcessConfinement> {
        Some(self.confinement.clone())
    }
    fn provider_state_directory(&self) -> Option<std::path::PathBuf> {
        self.inner.provider_state_directory()
    }
    fn serves_model(&self) -> Option<Arc<dyn Fn(&str) -> bool + Send + Sync>> {
        self.inner.serves_model()
    }
    fn agent_environment_reader(&self, git: AgentGitConfig) -> EnvironmentSource {
        self.inner.agent_environment_reader(git)
    }
    fn api_key_reader(&self, provider: &str) -> Arc<dyn Fn() -> Option<String> + Send + Sync> {
        self.inner.api_key_reader(provider)
    }
    fn opencode_server(&self) -> Option<codebot_providers::opencode_remote::Connection> {
        self.inner.opencode_server()
    }
}

/// The per-call decision about a tool that the provider runs itself (the tools of the user's MCP servers, the
/// connectors and the browser plugins): the text that the agent gets when the turn has a limited asker, else `None`.
pub trait ExternalToolGate: Send + Sync {
    fn refusal(&self, thread_id: &str, turn_id: &str) -> Option<String>;
}

/// The user's MCP servers as the provider clients get them (`McpServerSource`, `usableMcpServers`,
/// `reportMcpDrops`, `mcpSecretValues` of TS).
pub trait McpServerSource: Send + Sync {
    /// `usableMcpServers(agentMcpServers(mcpServers(agentId), computerUse), mcpToolRuntimes(), mcpEndpoint, agentId)`:
    /// the servers that the agent may use, resolved (the `UsableMcpServer` JSON). The access rules of each agent
    /// apply (`#mcpServersFor`).
    fn usable(&self, agent_id: Option<String>, computer_use: bool) -> BoxFuture<Result<Vec<Value>, String>>;
    /// `reportMcpDrops(provider, drops)`.
    fn report_drops(&self, provider: &str, drops: &Value);
    /// `mcpSecretValues(mcpServers())`: the secret values of the enabled servers, for redaction.
    fn secret_values(&self) -> Vec<String>;
}

/// `AcpHistoryPersistence` (`providerHistoryPersistence`): the app's store of a provider's turns.
pub trait ProviderHistory: Send + Sync {
    /// `read(request, consume)`: every stored fragment of the request's thread, newest turn first.
    fn read(&self, request: Value) -> BoxFuture<Result<Vec<Value>, String>>;
    /// `complete(request)`: the stored history of the thread is complete.
    fn complete(&self, request: Value) -> BoxFuture<Result<bool, String>>;
    /// `append(threadId, fragment)`: one finished turn. A routine session keeps no history.
    fn append(&self, thread_id: String, fragment: Value) -> BoxFuture<Result<(), String>>;
}

/// A configured MCP server that did not start (`#reportMcpStartupStatus`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpStartupFailure {
    /// `config.id`.
    pub id: String,
    /// `config.name`, or `None` for a built-in server.
    pub server: Option<String>,
    /// The GitHub connector failed (`config.id === GITHUB_CONNECTOR_MCP_SERVER_ID && key === githubKey`).
    pub github_tools: bool,
}

/// The context of an app with no settings.
pub struct EmptyContext;

impl ProviderContext for EmptyContext {}

/// A future of the model visibility (it reads the catalog).
pub type VisibilityFuture = Pin<Box<dyn Future<Output = Vec<Value>> + Send>>;

/// The model visibility of the host settings (`ModelVisibility` of `src/main/model-visibility.ts`, PROV-ADMIN's
/// `codebot-host-admin`), as `agent:list-models` and the starting models of a new agent use it. The core sets it
/// ([`ProviderRuntime::set_model_visibility`]).
pub trait ModelVisibility: Send + Sync {
    /// `modelVisibility.picker(models)`: the models of the picker, with their `listing`.
    fn picker(&self, models: Vec<Value>) -> VisibilityFuture;
    /// `modelVisibility.named(models)`: the models with the names that the user gave.
    fn named(&self, models: Vec<Value>) -> Vec<Value>;
    /// `modelVisibility.hiddenIn(provider)`: the ids of the hidden models of `provider`.
    fn hidden_in(&self, provider: &str) -> Option<std::collections::HashSet<String>>;
    /// `modelName(provider, model)` of the service options (`ModelNames.nameOf`): the name that the user gave the
    /// model, `None` when there is none.
    fn model_name(&self, _provider: &str, _model: &str) -> Option<String> {
        None
    }
}

/// The visibility of an app with no model settings: every model shows, with its own name.
pub struct AllModelsVisible;

impl ModelVisibility for AllModelsVisible {
    fn picker(&self, models: Vec<Value>) -> VisibilityFuture {
        Box::pin(async move { models })
    }

    fn named(&self, models: Vec<Value>) -> Vec<Value> {
        models
    }

    fn hidden_in(&self, _provider: &str) -> Option<std::collections::HashSet<String>> {
        None
    }
}

/// `driver.createClient(cli, requestTimeoutMs, context)` (or the `clientFactory` of the tests).
pub trait ClientFactory: Send + Sync {
    fn create(
        &self,
        provider: &str,
        cli: &cli::CliInfo,
        request_timeout: Duration,
        context: &dyn ProviderContext,
    ) -> Result<Arc<dyn RuntimeClient>, String>;

    /// `driver.createProfileClient ?? driver.createClient`: the client of a one-shot, tool-less generation (profile,
    /// side question). The default is the normal client.
    fn create_profile(
        &self,
        provider: &str,
        cli: &cli::CliInfo,
        request_timeout: Duration,
        context: &dyn ProviderContext,
    ) -> Result<Arc<dyn RuntimeClient>, String> {
        self.create(provider, cli, request_timeout, context)
    }

    /// `driver.createMediaClient ?? driver.createProfileClient`: the client of a one-shot turn that makes a picture or
    /// a video.
    fn create_media(
        &self,
        provider: &str,
        cli: &cli::CliInfo,
        request_timeout: Duration,
        context: &dyn ProviderContext,
    ) -> Result<Arc<dyn RuntimeClient>, String> {
        self.create_profile(provider, cli, request_timeout, context)
    }
}

/// The clients of the Rust provider crates: Codex (`codebot_providers::codex`) and the providers that TS sends to the
/// Rust ACP facade ([`acp_client::facade_spec`]: Kimi). A provider with no Rust client yet (Claude, Pi, Muse, the
/// custom agents, the other ACP flavors) fails to start with a text that says so.
#[derive(Default)]
pub struct DriverFactory {
    codex_context: client::CodexTurnContext,
}

impl ClientFactory for DriverFactory {
    fn create(
        &self,
        provider: &str,
        cli: &cli::CliInfo,
        request_timeout: Duration,
        context: &dyn ProviderContext,
    ) -> Result<Arc<dyn RuntimeClient>, String> {
        match provider {
            "codex" => {
                let variables = context.provider_environment("codex");
                let overrides = drivers::codex_variable_overrides(&variables);
                let mut config = codebot_providers::codex::CodexConfig::new(cli.executable.clone());
                config.request_timeout = request_timeout;
                config.extra_env = cli::cli_path_environment(cli);
                config.extra_env.push(crate::background_processes::agent_process_marker());
                config.extra_env.extend(context.account_environment());
                config.extra_env.extend(variables);
                config.config_overrides = overrides;
                config.launch_args = context.launch_arguments();
                Ok(Arc::new(client::CodexRuntimeClient::new(config, self.codex_context.clone())))
            }
            "claude" if claude_client::selected() => {
                Ok(Arc::new(claude_client::ClaudeRuntimeClient::create(cli, request_timeout, context)))
            }
            "pi" | "inception" | "deepseek" | "openrouter" => {
                Ok(Arc::new(pi_client::PiRuntimeClient::create(provider, cli, request_timeout, context)))
            }
            "muse" => Ok(Arc::new(muse_client::MuseRuntimeClient::create(cli, request_timeout, context))),
            "acp" => Ok(Arc::new(custom_agents_client::CustomAgentsClient::create(request_timeout, context))),
            other => acp_client::create(other, cli, request_timeout, context).ok_or_else(|| {
                crate::texts::text_with(
                    "error.provider.nativeNotStarted",
                    &[("provider", crate::texts::Param::Text(drivers::provider_name(other)))],
                )
            }),
        }
    }

    /// The profile variants of the drivers: Pi without tools, extensions and MCP (`piProfileClient`), Muse refused
    /// (`museProfileUnsupported`), the ACP agents and the custom agents with `profileGeneration` and without the
    /// user's MCP servers or the history store. Codex and Claude turn their tools off in the thread params.
    fn create_profile(
        &self,
        provider: &str,
        cli: &cli::CliInfo,
        request_timeout: Duration,
        context: &dyn ProviderContext,
    ) -> Result<Arc<dyn RuntimeClient>, String> {
        match provider {
            "pi" | "inception" | "deepseek" | "openrouter" => {
                Ok(Arc::new(pi_client::PiRuntimeClient::create_profile(provider, cli, request_timeout, context)))
            }
            "muse" => Err(crate::texts::text("error.provider.museProfileUnsupported")),
            "acp" => Ok(Arc::new(custom_agents_client::CustomAgentsClient::create_profile(request_timeout, context))),
            "kimi" | "grok" | "cursor" | "antigravity" | "opencode" | "cline" | "hermes" | "devin" | "copilot" | "mistral" => acp_client::create_profile(provider, cli, request_timeout, context)
                .ok_or_else(|| {
                    crate::texts::text_with(
                        "error.provider.nativeNotStarted",
                        &[("provider", crate::texts::Param::Text(drivers::provider_name(provider)))],
                    )
                }),
            _ => self.create(provider, cli, request_timeout, context),
        }
    }

    /// Grok gets a client with only its media tools. Codex turns its other tools off in the thread params.
    fn create_media(
        &self,
        provider: &str,
        cli: &cli::CliInfo,
        request_timeout: Duration,
        context: &dyn ProviderContext,
    ) -> Result<Arc<dyn RuntimeClient>, String> {
        let grok = (provider == "grok").then(|| acp_client::create_grok_media(cli, request_timeout, context)).flatten();
        grok.map_or_else(|| self.create_profile(provider, cli, request_timeout, context), Ok)
    }
}

/// Where the runtime's events go: `this.#emit(event)` of the service (the `agent:event` to the renderer) and the
/// service's `failure` records.
pub trait ProviderSink: Send + Sync {
    fn emit(&self, event: Value);
    fn failure(&self, _record: Value) {}
}
