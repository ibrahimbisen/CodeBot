//! The app's values behind the agent host's thread options (`codebot_agent_host::engine_routes::thread_ports`,
//! AGENT-ENGINES), owner CORE3. Electron passes them to the agent service in `src/main/application-services.ts`:
//! `replyRule: () => replyRule.rule()`, `workingStyle: () => workingStyle.get().style` (PREFS's stores, `crate::prefs`),
//! and to the agent store `agentDefaults: () => agentDefaults.get()` (the app's agent defaults preference).
//! RT-WIRE3's `channels::agent::host` calls [`connect`] once the host is made. The switches of the server settings and
//! the parts that give the agents their tools are in `crate::agent_features`.
use std::sync::Arc;

use codebot_agent_host::AgentHost;
use codebot_agent_host::engine_routes::thread_ports::set_option_source;
use codebot_agent_host::engine_routes::workspace::{ProjectContextSource, set_project_context_source};
use codebot_agent_host::providers::{AgentGitConfig, EnvironmentSource, ProviderContext};
use codebot_agent_host::service_parts::mcp::set_agent_access;
use codebot_connectors::github::tools::GitConfigForm;
use codebot_workspace_app::ports::ProjectContexts;
use serde_json::Value;

use crate::agent_certificates::AgentCertificates;
use crate::channels::Context;
use crate::prefs::Prefs;
use crate::prefs::fail::Outcome;

/// Sets the option sources that come from the app's preference stores.
pub fn connect(host: &Arc<AgentHost>, context: &Context) {
    let prefs = Prefs::shared(context);
    let reply = Arc::clone(&prefs);
    set_option_source(host, "replyRule", Arc::new(move |_| value(reply.reply_rule(), "replyRule")));
    let defaults = Arc::clone(&prefs);
    // `approvalAutomation.autoApproves(agentId)`: the saved "auto-approve" setting, for the agents the store knows.
    match host.store() {
        Ok(store) => {
            let approvals = Arc::clone(&prefs);
            set_option_source(host, "autoApproves", Arc::new(move |args| {
                let id = args.first().and_then(Value::as_str).unwrap_or("");
                let known: Vec<String> = store.list().iter().filter_map(|agent| agent.get("id").and_then(Value::as_str).map(str::to_owned)).collect();
                Value::Bool(approvals.approval().auto_approves(id, &known).unwrap_or(false))
            }));
        }
        Err(error) => tracing::warn!(%error, "The approval setting has no agent store."),
    }
    set_option_source(host, "workingStyle", Arc::new(move |_| value(prefs.working_style(), "workingStyle")));
    match host.store() {
        Ok(store) => store.set_agent_defaults_source(Arc::new(move || agent_defaults(&defaults))),
        Err(error) => tracing::warn!(%error, "The agent store has no agent defaults source."),
    }
    // The user's `~/.claude` instructions for the providers that do not load them themselves: only with "Use my Claude
    // Code setup" on, the same switch that makes Claude load them.
    let setup = {
        let admin = crate::channels::host_admin::host_admin(context);
        move || switch(&admin.stores().claude_user_setup, false)
    };
    // `responseStyle: () => serverPersonality.responseStyle()`: the server personality (the "natural" or "classic" style).
    let personality = {
        let admin = crate::channels::host_admin::host_admin(context);
        move || admin.stores().server_personality.get().ok().map(|value| value["responseStyle"].clone())
    };
    set_option_source(host, "responseStyle", Arc::new(move |_| personality().unwrap_or(Value::Null)));
    set_option_source(host, "userInstructions", Arc::new(move |args| {
        let provider = args.first().and_then(Value::as_str).unwrap_or("");
        user_instructions_for(provider, setup(), &claude_config_directory())
    }));
    host.providers().set_context(Arc::new(AppProviderContext(context.clone())));
    // `agentMemoryLimit`: the memories of the host and `memoryLimit()` follow the app preference.
    let limit = Arc::clone(&context.preferences.agent_memory_limit);
    host.memories().set_limit(Arc::new(move || {
        let saved = limit.get().ok().and_then(|value| value.get("limit").and_then(Value::as_u64));
        saved.map_or(codebot_db::memory::DEFAULT_AGENT_MEMORY_LIMIT, |limit| limit as usize)
    }));
    // "Compact before the cache expires": the switch and the compaction that the runner's timer starts.
    let expiry = {
        let admin = crate::channels::host_admin::host_admin(context);
        move || switch(&admin.stores().cache_expiry_compaction, true)
    };
    host.compaction().set_cache_expiry_enabled(Arc::new(expiry));
    codebot_agent_host::compaction_expiry::install(host);
    // `mcpAgentAccess: (mcpServerId, agentId) => mcpAccessStore.allowsAgent(mcpServerId, agentId)`.
    let access = crate::channels::mcp_servers::mcp_access_store(context);
    set_agent_access(host, Arc::new(move |server, agent| access.allows_agent(server, Some(agent))));
    // The MCP sign-in file (`codebot-mcp-oauth-v1.json`) is sealed with the app's secret cipher, as in Electron.
    codebot_agent_host::service_parts::mcp::set_oauth_cipher(
        host,
        Arc::new(McpRecordCipher(context.cipher(crate::channels::SECRET_STORAGE_UNAVAILABLE))),
    );
    // `setAgentProjectContextSource` (the projects set it on the shared `ProjectContexts`): the agent's project gives
    // its working directory (`agentWorkingDirectory`), folders, folder lock, reply rule and instructions.
    let projects = context.shared(|_| ProjectContexts::default());
    set_project_context_source(host, Some(Arc::new(AppProjectContexts(projects))));
    // The agents' project tools (`codebot.list_projects`, `create_project`, ...) use the project service as the
    // `projects:*` channels do, and send the same events.
    codebot_agent_host::tools::projects::set_project_tools(host, Some(Arc::new(AppProjectTools(context.clone()))));
    codebot_agent_host::tools::library::set_library(host, Some(crate::channels::storage::agent_library(context)));
    codebot_agent_host::tools::app::set_app_calls(host, Some(Arc::new(AppRequests(context.clone()))));
    crate::channels::workflows::connect_agent_tools(host, context);
    // `feedback: feedbackSender(centralAuth)` and `feedbackFacts` of the agent service (the feedback tools).
    crate::agent_feedback::connect(host, context);
    // The Vault and the password managers for the agents' saved logins.
    crate::agent_vault::connect(host, context);
    crate::channels::crm::connect_agent_tools(host, context);
    crate::agent_features::connect(host, context);
}

/// The app's channel handlers, kept for the agents' tools ([`AppRequests`]).
#[derive(Default)]
struct KeptRegistry(std::sync::RwLock<Option<codebot_bridge::server::Registry>>);

/// Keeps the app's channel handlers for the agents' tools.
pub fn keep_registry(context: &Context, registry: &codebot_bridge::server::Registry) {
    let kept = context.shared(|_| KeptRegistry::default());
    *kept.0.write().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(registry.clone());
}

/// The app's channel handlers once they are registered (the Team API routes call them in this process).
pub fn app_registry(context: &Context) -> Option<codebot_bridge::server::Registry> {
    context.shared(|_| KeptRegistry::default()).0.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}

/// The app's channel handlers as the agents' tools call them: in this process, with the events sent to the windows.
struct AppRequests(Context);

impl AppRequests {
    fn registry(&self) -> Option<codebot_bridge::server::Registry> {
        self.0.shared(|_| KeptRegistry::default()).0.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }
}

impl codebot_agent_host::tools::app::AppCalls for AppRequests {
    fn call(&self, method: &str, params: Value) -> codebot_agent_host::providers::BoxFuture<Result<Value, String>> {
        let registry = self.registry();
        let context = self.0.clone();
        let method = method.to_owned();
        Box::pin(async move {
            let Some(registry) = registry else { return Err(format!("The app does not answer {method} yet.")) };
            let (events, mut received) = codebot_bridge::server::EventSink::channel(64);
            tokio::spawn(async move {
                while let Some(outgoing) = received.recv().await {
                    if let codebot_bridge::protocol::Outgoing::Event { event, payload } = outgoing {
                        context.emit(&event, payload);
                    }
                }
            });
            let result = registry.call_in_process(&method, params, events).await;
            result.map_err(|error| error.message)
        })
    }

    fn has(&self, method: &str) -> bool {
        self.registry().is_some_and(|registry| registry.has(method))
    }
}

/// The project service for the agents' project tools.
struct AppProjectTools(Context);

impl codebot_agent_host::tools::projects::ProjectTools for AppProjectTools {
    fn call(&self, channel: &str, payload: Value) -> codebot_agent_host::providers::BoxFuture<Result<Value, String>> {
        let context = self.0.clone();
        let channel = channel.to_owned();
        Box::pin(async move {
            let app = Arc::clone(&crate::channels::projects::projects(&context).0);
            let params = serde_json::json!({ "serverId": "local", "payload": payload });
            let (result, events) = app.answer(&channel, &params).await;
            for (event, payload) in events {
                context.emit(event, payload);
            }
            result.map_err(|failure| failure.message)
        })
    }
}

/// The projects' contexts as the agent host reads them.
struct AppProjectContexts(Arc<ProjectContexts>);

impl ProjectContextSource for AppProjectContexts {
    fn context_of(&self, agent_id: &str) -> Option<Value> {
        self.0.context_of(agent_id)
    }

    fn ready(&self) -> bool {
        self.0.is_ready()
    }

    fn loading(&self) -> bool {
        self.0.is_loading()
    }
}

/// `context.agentEnvironment(process.env, git)`: `{ ...agentDisplayEnvironment(process.platform),
/// ...githubConnector.agentEnvironment(process.env, git) }` (CONN, `codebot_connectors::agent_environment`), read at each
/// call as TS does, and the certificates of this computer.
pub(crate) fn agent_environment(context: &Context, git: AgentGitConfig) -> Vec<(String, String)> {
    let form = match git {
        AgentGitConfig::Parameters => GitConfigForm::Parameters,
        AgentGitConfig::Count => GitConfigForm::Count,
    };
    let certificates = context.shared(|context| AgentCertificates::read(&context.user_data));
    let mut environment = crate::channels::vault::connectors(context).agent_environment(None, form);
    environment.extend(certificates.environment());
    environment.extend(python_text(cfg!(windows), |name| std::env::var_os(name).is_some()));
    environment
}

fn python_text(windows: bool, chosen: impl Fn(&str) -> bool) -> Option<(String, String)> {
    let free = !["PYTHONUTF8", "PYTHONIOENCODING"].into_iter().any(chosen);
    (windows && free).then(|| ("PYTHONUTF8".to_owned(), "1".to_owned()))
}

/// The app's side of the provider runtime (`ProviderContext`): what Electron's agent service gets from
/// `application-services.ts`. The methods this app has no value for yet keep the trait's defaults (as `EmptyContext`).
struct AppProviderContext(Context);

impl ProviderContext for AppProviderContext {
    fn save_provider_use(&self, provider: &str, on: bool) -> codebot_agent_host::providers::BoxFuture<Result<(), String>> {
        let path = self.0.user_data.join(codebot_provider_admin::admin::PROVIDER_USE_FILE);
        let admin = crate::channels::provider_admin::provider_admin(&self.0);
        let provider = provider.to_owned();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || codebot_provider_admin::admin::save_provider_use(&path, &provider, on))
                .await
                .map_err(|error| error.to_string())??;
            admin.provider_use_changed().await;
            Ok(())
        })
    }

    fn save_installed_cli_choice(
        &self,
        provider: &str,
        installed: bool,
    ) -> codebot_agent_host::providers::BoxFuture<Result<(), String>> {
        let path = self.0.user_data.join(codebot_provider_admin::admin::PROVIDER_USE_FILE);
        let provider = provider.to_owned();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                codebot_provider_admin::admin::save_installed_cli_choice(&path, &provider, installed)
            })
            .await
            .map_err(|error| error.to_string())?
        })
    }

    /// `customProviderChanges.save(input)`, create-only: an id that is saved already is refused, so an import never
    /// writes over a provider of the user.
    fn save_custom_provider(&self, input: Value) -> codebot_agent_host::providers::BoxFuture<Result<Value, String>> {
        let admin = crate::channels::provider_admin::provider_admin(&self.0);
        Box::pin(async move {
            let saved = admin.custom_providers().list();
            if saved.as_array().is_some_and(|list| list.iter().any(|provider| provider["id"] == input["id"])) {
                return Err("A custom provider with this id already exists.".to_owned());
            }
            let parsed = codebot_provider_admin::custom::parse_save(&input).map_err(|failure| failure.message)?;
            admin.custom_provider_changes().save(parsed).await.map_err(|failure| failure.message)
        })
    }

    /// `claudeUserSetup: () => claudeUserSetup.get().enabled`: the store of `host-admin:set-claude-user-setup`, so a
    /// change applies to the next turn.
    fn claude_user_setup(&self) -> Arc<dyn Fn() -> bool + Send + Sync> {
        let admin = crate::channels::host_admin::host_admin(&self.0);
        Arc::new(move || switch(&admin.stores().claude_user_setup, false))
    }

    fn claude_user_mcp(&self) -> codebot_agent_host::providers::ClaudeUserMcpSource {
        let claude = crate::channels::mcp_servers::claude_mcp(&self.0);
        Arc::new(move |_| {
            let claude = Arc::clone(&claude);
            Box::pin(async move { Some(claude.choice().await) })
        })
    }

    /// `claudeChrome: () => claudeChrome.get().enabled` (on by default).
    fn claude_chrome(&self) -> Arc<dyn Fn() -> bool + Send + Sync> {
        let admin = crate::channels::host_admin::host_admin(&self.0);
        Arc::new(move || switch(&admin.stores().claude_chrome, true))
    }

    /// `context.agentEnvironment()`.
    fn agent_environment(&self) -> Vec<(String, String)> {
        agent_environment(&self.0, AgentGitConfig::Parameters)
    }

    /// `providerEnvironment.resolve(provider)`: the variables of Settings > Providers, read at each provider start.
    fn provider_environment(&self, provider: &str) -> Vec<(String, String)> {
        crate::channels::host_admin::host_admin(&self.0).resolve_provider_environment(provider)
    }

    /// `providerInstances.resolve(provider, accountId)`: the setup of an added account, read at each start of its CLI.
    fn account_setup(&self, provider: &str, account_id: &str) -> Option<codebot_agent_host::providers::AccountSetup> {
        let setup = crate::channels::host_admin::host_admin(&self.0).resolve_provider_instance(provider, account_id)?;
        let text = |value: &Value| value.as_str().map(str::to_owned);
        let variables = setup["variables"].as_object().into_iter().flatten();
        Some(codebot_agent_host::providers::AccountSetup {
            variables: variables.filter_map(|(name, value)| Some((name.clone(), text(value)?))).collect(),
            cli_path: text(&setup["cliPath"]),
            launch_arguments: setup["launchArguments"].as_array().into_iter().flatten().filter_map(text).collect(),
            revision: text(&setup["revision"]).unwrap_or_default(),
        })
    }

    /// `providerInstances.remove(provider, accountId)`.
    fn account_removed(&self, provider: &str, account_id: &str) -> codebot_agent_host::providers::BoxFuture<()> {
        let admin = crate::channels::host_admin::host_admin(&self.0);
        let (provider, account_id) = (provider.to_owned(), account_id.to_owned());
        Box::pin(async move { admin.remove_provider_instance(&provider, &account_id).await })
    }

    fn bundled_executable(&self, cli_provider: &str) -> Option<String> {
        let admin = crate::channels::provider_admin::provider_admin(&self.0);
        admin.runtimes().agent_executable(cli_provider).map(|path| path.to_string_lossy().into_owned())
    }

    fn bundled_executables_read(&self) -> codebot_agent_host::providers::BoxFuture<()> {
        let admin = crate::channels::provider_admin::provider_admin(&self.0);
        Box::pin(async move { admin.ready().await })
    }

    /// `credentials.apiKey(provider)`: `providerCredentials.get(provider)`.
    fn api_key(&self, provider: &str) -> Option<String> {
        let admin = crate::channels::provider_admin::provider_admin(&self.0);
        admin.credentials().get(provider).ok().flatten().filter(|key| !key.is_empty())
    }

    /// `() => context.agentEnvironment(process.env, git)`, read at each call.
    fn agent_environment_reader(&self, git: AgentGitConfig) -> EnvironmentSource {
        let context = self.0.clone();
        Arc::new(move || agent_environment(&context, git))
    }

    /// `() => context.apiKey(provider)`, read at each call.
    fn api_key_reader(&self, provider: &str) -> Arc<dyn Fn() -> Option<String> + Send + Sync> {
        let admin = crate::channels::provider_admin::provider_admin(&self.0);
        let provider = provider.to_owned();
        Arc::new(move || admin.credentials().get(&provider).ok().flatten().filter(|key| !key.is_empty()))
    }

    /// `credentials.openCodeServer()`.
    fn opencode_server(&self) -> Option<codebot_providers::opencode_remote::Connection> {
        crate::channels::providers::opencode_connection(&self.0)
    }

    fn custom_providers(&self, harness: &str) -> Vec<Value> {
        let admin = crate::channels::provider_admin::provider_admin(&self.0);
        admin.custom_providers().configs().into_iter().filter(|config| config["harness"].as_str() == Some(harness)).collect()
    }

    fn custom_providers_on(&self, harness: &str) -> usize {
        self.custom_providers(harness).len()
    }

    fn custom_agent_configs(&self) -> Vec<Value> {
        let agents = crate::channels::custom_agents::custom_agents(&self.0).store();
        let configs = agents.lock().unwrap_or_else(std::sync::PoisonError::into_inner).configs();
        configs
    }

    fn saved_custom_agents(&self) -> usize {
        self.custom_agent_configs().len()
    }

    fn custom_provider_summaries(&self) -> Option<Vec<Value>> {
        let admin = crate::channels::provider_admin::provider_admin(&self.0);
        admin.custom_providers().list().as_array().cloned()
    }

    fn custom_agent_summaries(&self) -> Option<Vec<Value>> {
        let agents = crate::channels::custom_agents::custom_agents(&self.0).store();
        let list = agents.lock().unwrap_or_else(std::sync::PoisonError::into_inner).list();
        Some(list)
    }

    fn resolve_agent_command(&self, command: &str) -> Result<Option<String>, String> {
        codebot_app_catalog::custom_agents::command::resolve_agent_command(command).map_err(|error| error.to_string())
    }

    fn agent_launch_path(&self) -> Option<String> {
        codebot_app_catalog::custom_agents::command::agent_launch_path()
    }

    /// `credentials.accountKeys.get(provider, accountId)`.
    fn account_key(&self, provider: &str, account_id: &str) -> Option<String> {
        let admin = crate::channels::provider_admin::provider_admin(&self.0);
        admin.credentials().account_key(provider, account_id).ok().flatten().filter(|key| !key.is_empty())
    }

    /// `credentials.accountKeys.set(provider, accountId, key)`.
    fn set_account_key(&self, provider: &str, account_id: &str, key: Option<&str>) -> Result<(), String> {
        let admin = crate::channels::provider_admin::provider_admin(&self.0);
        admin.credentials().set_account_key(provider, account_id, key).map_err(|failure| failure.message)
    }

    /// `promptCacheTtl: () => promptCacheTtl.get().ttl` ("5m" when the file cannot be read).
    fn prompt_cache_ttl(&self) -> Arc<dyn Fn() -> String + Send + Sync> {
        let admin = crate::channels::host_admin::host_admin(&self.0);
        Arc::new(move || {
            let value = admin.stores().prompt_cache_ttl.get().ok();
            value.and_then(|value| value["ttl"].as_str().map(str::to_owned)).unwrap_or_else(|| "5m".to_owned())
        })
    }

    /// `claudeCompactWindow: () => claudeCompactWindow.get().tokens`.
    fn claude_compact_window(&self) -> Arc<dyn Fn() -> Option<i64> + Send + Sync> {
        let admin = crate::channels::host_admin::host_admin(&self.0);
        Arc::new(move || admin.stores().claude_compact_window.get().ok().and_then(|value| value["tokens"].as_i64()))
    }
}

/// The folder of the user's Claude Code setup: `CLAUDE_CONFIG_DIR`, else `~/.claude`.
fn claude_config_directory() -> std::path::PathBuf {
    match std::env::var_os("CLAUDE_CONFIG_DIR").filter(|folder| !folder.is_empty()) {
        Some(folder) => folder.into(),
        None => std::env::home_dir().unwrap_or_default().join(".claude"),
    }
}

/// The `userInstructions` answer: the text for a provider other than Claude when the setup is on, else null.
fn user_instructions_for(provider: &str, setup_on: bool, config: &std::path::Path) -> Value {
    if provider == "claude" || !setup_on {
        return Value::Null;
    }
    match user_instructions(config) {
        text if text.is_empty() => Value::Null,
        text => Value::String(text),
    }
}

/// The most text of the user's instructions that a turn gets (`INPUT_LIMITS.agentInstructionsFile`).
const USER_INSTRUCTIONS_LIMIT: usize = 32_000;

/// `CLAUDE.md` of a Claude Code folder, then its `rules/**/*.md` in name order, joined by blank lines. A file that
/// cannot be read counts as empty.
pub fn user_instructions(config: &std::path::Path) -> String {
    fn rules(folder: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = std::fs::read_dir(folder) else { return };
        let mut paths: Vec<_> = entries.filter_map(Result::ok).map(|entry| entry.path()).collect();
        paths.sort();
        for path in paths {
            if path.is_dir() {
                rules(&path, out);
            } else if path.extension().is_some_and(|extension| extension == "md") {
                out.push(path);
            }
        }
    }
    let mut files = vec![config.join("CLAUDE.md")];
    rules(&config.join("rules"), &mut files);
    let parts: Vec<String> = files
        .iter()
        .filter_map(|file| std::fs::read_to_string(file).ok())
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
        .collect();
    let joined = parts.join("\n\n");
    joined.chars().take(USER_INSTRUCTIONS_LIMIT).collect()
}

/// The `enabled` flag of a host switch store; `fallback` when the file cannot be read.
pub(crate) fn switch(store: &codebot_host_admin::store::Store, fallback: bool) -> bool {
    store.get().ok().and_then(|value| value["enabled"].as_bool()).unwrap_or(fallback)
}

/// `agentDefaults.get()`: the app's agent defaults preference (`codebot-agent-defaults-v1.json`); a file that cannot be
/// read gives the defaults (`DEFAULT_AGENT_DEFAULTS`), as the store has no value without one.
fn agent_defaults(prefs: &Prefs) -> Value {
    prefs.agent_defaults().unwrap_or_else(|failure| {
        tracing::warn!(error = %failure.message, "The agent defaults could not be read.");
        codebot_agent_host::store::default_agent_defaults()
    })
}

/// Electron's stores keep the loaded value in memory and never fail here; a store that cannot be read counts as no
/// value (the host's default), with a log line.
fn value(read: Outcome<Value>, name: &str) -> Value {
    read.unwrap_or_else(|failure| {
        tracing::warn!(name, error = %failure.message, "An agent option could not be read.");
        Value::Null
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_claude_folder() -> tempfile::TempDir {
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join(".claude");
        std::fs::create_dir_all(folder.join("rules/deep")).unwrap();
        std::fs::write(folder.join("CLAUDE.md"), "Reply like a friend texting me.\n").unwrap();
        std::fs::write(folder.join("rules/b.md"), "Rule B").unwrap();
        std::fs::write(folder.join("rules/deep/a.md"), "Rule A").unwrap();
        std::fs::write(folder.join("rules/notes.txt"), "not markdown").unwrap();
        home
    }

    #[test]
    fn the_user_instructions_are_claude_md_then_the_rules() {
        let home = fake_claude_folder();
        let text = user_instructions(&home.path().join(".claude"));
        assert_eq!(text, "Reply like a friend texting me.\n\nRule B\n\nRule A");
        assert_eq!(user_instructions(&home.path().join("nothing")), "");
    }

    #[test]
    fn only_other_providers_get_the_user_instructions_and_only_with_the_setup_on() {
        let home = fake_claude_folder();
        let folder = home.path().join(".claude");
        for provider in ["codex", "kimi", "opencode"] {
            assert_ne!(user_instructions_for(provider, true, &folder), Value::Null, "{provider}");
            assert_eq!(user_instructions_for(provider, false, &folder), Value::Null, "{provider}");
        }
        // Claude loads the folder itself (setting sources).
        assert_eq!(user_instructions_for("claude", true, &folder), Value::Null);
        assert_eq!(user_instructions_for("codex", true, &home.path().join("nothing")), Value::Null);
    }
    use crate::channels::{App, Renderer};
    use crate::{Services, ServicesConfig};
    use codebot_agent_host::engine_routes::thread_ports::{DEFAULT_WORKING_STYLE, reply_rule, working_style};
    use codebot_db::endpoints::MainDb;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_added_account_has_the_setup_of_the_settings_until_it_is_removed() {
        let folder = tempfile::tempdir().unwrap();
        let data = folder.path().to_path_buf();
        let account = "a0123456789abcdef";
        let file = data.join("codebot-provider-instances-v1.json");
        let setup = serde_json::json!({
            "variables": [{ "name": "TEAM", "value": "blue", "sensitive": false }],
            "cliPath": "/own/claude", "launchArguments": ["--own"],
        });
        std::fs::write(&file, serde_json::json!({ "version": 1, "instances": { format!("claude:{account}"): setup } }).to_string()).unwrap();
        let services =
            Services::register_with(ServicesConfig::with_shared_folders(Vec::new()).with_user_data(data.clone()));
        let context = Context::new(
            App { user_data: data.clone(), ..App::default() },
            Arc::new(MainDb::new(Some(data))),
            services.background.app.clone().expect("the app's preference files"),
            services.background.clone(),
            Renderer::default(),
        );
        let provider = AppProviderContext(context);
        let given = provider.account_setup("claude", account).expect("the setup");
        assert_eq!(given.variables, [("TEAM".to_owned(), "blue".to_owned())]);
        assert_eq!((given.cli_path.as_deref(), given.launch_arguments), (Some("/own/claude"), vec!["--own".to_owned()]));
        assert_eq!(provider.account_setup("claude", "a1111111111111111"), None);

        provider.account_removed("claude", account).await;
        assert_eq!(provider.account_setup("claude", account), None);
        assert!(!std::fs::read_to_string(&file).unwrap().contains(account));
        tokio::time::timeout(std::time::Duration::from_secs(10), services.background.shutdown()).await.unwrap();
    }

    /// `options.replyRule` and `options.workingStyle` of the thread lifecycle read the app's two preference files once
    /// connected, as Electron's `replyRule.rule()` and `workingStyle.get().style`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_host_reads_the_reply_rule_and_the_working_style_of_the_app() {
        let folder = tempfile::tempdir().unwrap();
        let data = folder.path().to_path_buf();
        std::fs::write(data.join("codebot-reply-rule-v1.json"), r#"{"version":1,"rule":"Reply in French."}"#).unwrap();
        std::fs::write(data.join("codebot-working-style-v1.json"), r#"{"version":1,"style":" Be brief. "}"#).unwrap();
        let services =
            Services::register_with(ServicesConfig::with_shared_folders(Vec::new()).with_user_data(data.clone()));
        let context = Context::new(
            App { user_data: data.clone(), ..App::default() },
            Arc::new(MainDb::new(Some(data))),
            services.background.app.clone().expect("the app's preference files"),
            services.background.clone(),
            Renderer::default(),
        );
        let host = crate::channels::agent::host(&context);
        // `channels::agent::host` connects the host when it makes it.
        assert_ne!(working_style(&host), DEFAULT_WORKING_STYLE);
        assert_eq!(working_style(&host), "Be brief.");
        // The provider runtime's context (installed by `connect`) gives the connectors' agent environment: no GitHub
        // connection here, so no GitHub variable.
        let environment = AppProviderContext(context.clone()).agent_environment();
        let mut expected =
            crate::channels::vault::connectors(&context).agent_environment(None, GitConfigForm::Parameters);
        expected.extend(AgentCertificates::read(folder.path()).environment());
        expected.extend(python_text(cfg!(windows), |name| std::env::var_os(name).is_some()));
        assert_eq!(environment, expected);
        assert!(environment.iter().all(|(name, _)| !name.starts_with("GIT_CONFIG")), "{environment:?}");
        assert_eq!(reply_rule(&host, "agent-1"), "Reply in French.");
        tokio::time::timeout(std::time::Duration::from_secs(10), services.background.shutdown()).await.unwrap();
    }

    #[test]
    fn python_of_an_agent_on_windows_writes_utf8_unless_the_user_chose_an_encoding() {
        assert_eq!(python_text(true, |_| false), Some(("PYTHONUTF8".to_owned(), "1".to_owned())));
        assert_eq!(python_text(true, |name| name == "PYTHONUTF8"), None);
        assert_eq!(python_text(true, |name| name == "PYTHONIOENCODING"), None);
        assert_eq!(python_text(false, |_| false), None);
    }

    /// The agent store's `agentDefaults()` reads the app's agent defaults preference once connected (TS
    /// `agentDefaults: () => agentDefaults.get()`); before, the TypeScript defaults.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_agent_store_reads_the_agent_defaults_of_the_app() {
        let folder = tempfile::tempdir().unwrap();
        let data = folder.path().to_path_buf();
        let file = r#"{"version":1,"allowNewChat":true,"automationRunsPerHour":12,"planStartAfterMs":7}"#;
        std::fs::write(data.join(crate::app_prefs::AGENT_DEFAULTS_FILE), file).unwrap();
        let services =
            Services::register_with(ServicesConfig::with_shared_folders(Vec::new()).with_user_data(data.clone()));
        let context = Context::new(
            App { user_data: data.clone(), ..App::default() },
            Arc::new(MainDb::new(Some(data))),
            services.background.app.clone().expect("the app's preference files"),
            services.background.clone(),
            Renderer::default(),
        );
        let host = crate::channels::agent::host(&context);
        let store = host.store().expect("the agent store");
        // A bad `planStartAfterMs` (not whole seconds) keeps its default, as `createAgentDefaultsPreferenceStore`.
        let mut expected = codebot_agent_host::store::default_agent_defaults();
        expected["allowNewChat"] = serde_json::json!(true);
        expected["automationRunsPerHour"] = serde_json::json!(12);
        assert_eq!(store.agent_defaults(), expected);
        tokio::time::timeout(std::time::Duration::from_secs(10), services.background.shutdown()).await.unwrap();
    }

    /// The Claude client's "Use my Claude Code setup" and "Claude in Chrome" switches read the host-admin stores, so the
    /// value that Electron saved (`codebot-claude-user-setup-v1.json`) is honored and a change applies to the next turn.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_claude_switches_follow_the_host_settings_files() {
        let folder = tempfile::tempdir().unwrap();
        let data = folder.path().to_path_buf();
        let services =
            Services::register_with(ServicesConfig::with_shared_folders(Vec::new()).with_user_data(data.clone()));
        let context = Context::new(
            App { user_data: data.clone(), ..App::default() },
            Arc::new(MainDb::new(Some(data.clone()))),
            services.background.app.clone().expect("the app's preference files"),
            services.background.clone(),
            Renderer::default(),
        );
        let app = AppProviderContext(context.clone());
        // No file: the defaults of Electron (setup off, Chrome on).
        assert!(!(app.claude_user_setup())());
        assert!((app.claude_chrome())());
        // The setting changes through the same store as the settings page.
        let admin = crate::channels::host_admin::host_admin(&context);
        admin.stores().claude_user_setup.set(serde_json::json!({ "enabled": true })).unwrap();
        assert!((app.claude_user_setup())());
        let saved = std::fs::read_to_string(data.join("codebot-claude-user-setup-v1.json")).unwrap();
        assert!(saved.contains("\"enabled\": true") || saved.contains("\"enabled\":true"), "{saved}");
        tokio::time::timeout(std::time::Duration::from_secs(10), services.background.shutdown()).await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_feature_switches_show_and_hide_the_tools_of_the_agents() {
        let folder = tempfile::tempdir().unwrap();
        let data = folder.path().to_path_buf();
        let services =
            Services::register_with(ServicesConfig::with_shared_folders(Vec::new()).with_user_data(data.clone()));
        let context = Context::new(
            App { user_data: data.clone(), ..App::default() },
            Arc::new(MainDb::new(Some(data))),
            services.background.app.clone().expect("the app's preference files"),
            services.background.clone(),
            Renderer::default(),
        );
        let host = crate::channels::agent::host(&context);
        let hidden = |tool: &str| codebot_runtime::tool_catalog::tool_hidden(tool, &host.tools().gate());
        assert!(hidden("list_channels") && hidden("list_routine_flows"));
        assert!(host.tools().gate().browser);
        let admin = crate::channels::host_admin::host_admin(&context);
        admin.stores().advanced_features.set(serde_json::json!({ "channels": true })).unwrap();
        assert!(!hidden("list_channels") && hidden("list_routine_flows"));
        admin.stores().browser_switch.set(serde_json::json!({ "enabled": false })).unwrap();
        assert!(!host.tools().gate().browser);
        tokio::time::timeout(std::time::Duration::from_secs(10), services.background.shutdown()).await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_agent_host_gets_the_cli_copies_that_the_app_downloaded() {
        let folder = tempfile::tempdir().unwrap();
        let data = folder.path().to_path_buf();
        let services =
            Services::register_with(ServicesConfig::with_shared_folders(Vec::new()).with_user_data(data.clone()));
        let context = Context::new(
            App { user_data: data.clone(), ..App::default() },
            Arc::new(MainDb::new(Some(data.clone()))),
            services.background.app.clone().expect("the app's preference files"),
            services.background.clone(),
            Renderer::default(),
        );
        let app = AppProviderContext(context.clone());
        app.bundled_executables_read().await;
        for provider in codebot_provider_admin::admin::managed_providers() {
            let path = app.bundled_executable(provider).unwrap_or_else(|| panic!("no copy path for {provider}"));
            assert!(std::path::Path::new(&path).starts_with(data.join("provider-runtimes").join(provider)), "{path}");
        }
        assert_eq!(app.bundled_executable("hermes"), None);
        tokio::time::timeout(std::time::Duration::from_secs(10), services.background.shutdown()).await.unwrap();
    }

    /// `mcpAgentAccess` of the host is the access store's `allowsAgent` once connected: an agent sees exactly the saved
    /// servers granted to it, and no other saved one (a change in the store shows at once).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_agent_gets_exactly_the_mcp_servers_granted_to_it() {
        use crate::agent_groups::mcp_access::{Access, SetAccess};
        use codebot_agent_host::service_parts::mcp::{enabled_mcp_servers, save_mcp_server};
        let folder = tempfile::tempdir().unwrap();
        let data = folder.path().to_path_buf();
        let services =
            Services::register_with(ServicesConfig::with_shared_folders(Vec::new()).with_user_data(data.clone()));
        let context = Context::new(
            App { user_data: data.clone(), ..App::default() },
            Arc::new(MainDb::new(Some(data))),
            services.background.app.clone().expect("the app's preference files"),
            services.background.clone(),
            Renderer::default(),
        );
        let host = crate::channels::agent::host(&context);
        // A new server is saved with an empty id and gets one from the store (`mcp-server-store.ts`: a given id that is
        // not stored is "no longer exists"), so the test reads the ids back.
        let mut saved: Vec<String> = Vec::new();
        for name in ["s1", "s2", "s3"] {
            let config = serde_json::json!({
                "id": "", "name": name, "transport": "stdio", "enabled": true, "command": "c", "args": [], "env": [],
                "envPassthrough": [], "workingDirectory": "", "url": "", "headers": [],
            });
            let all = save_mcp_server(&host, &serde_json::json!({ "config": config })).await.expect("save");
            let id = all.iter().find(|server| server["name"] == name).expect("saved")["id"].as_str().unwrap().to_owned();
            saved.push(id);
        }
        let [s1, s2, s3] = <[String; 3]>::try_from(saved).expect("three servers");
        let ids = |agent: &str| -> Vec<String> {
            let mut ids: Vec<String> = enabled_mcp_servers(&host, Some(agent))
                .expect("servers")
                .iter()
                .map(|server| server["id"].as_str().unwrap().to_owned())
                .collect();
            ids.sort();
            ids
        };
        let sorted = |pair: [&String; 2]| -> Vec<String> {
            let mut ids: Vec<String> = pair.iter().map(|id| (*id).clone()).collect();
            ids.sort();
            ids
        };
        // The host is connected when it is made; a server with no saved access is open to every agent.
        assert_eq!(ids("agent-a").len(), 3);

        let store = crate::channels::mcp_servers::mcp_access_store(&context);
        let existing = vec![s1.clone(), s2.clone(), s3.clone()];
        let grant = |store: &crate::agent_groups::mcp_access::McpAccessStore, id: &str, agents: Option<Vec<&str>>| {
            let access = Access {
                agents: agents.map(|agents| agents.into_iter().map(str::to_owned).collect()),
                ..Access::default_access()
            };
            let change = SetAccess { revision: store.revision(), mcp_server_id: id.to_owned(), access };
            store.set(&change, &existing).expect("set access");
        };
        grant(&store, &s1, Some(vec!["agent-a"]));
        grant(&store, &s2, Some(vec!["agent-a", "agent-b"]));
        grant(&store, &s3, Some(vec![]));
        assert_eq!(ids("agent-a"), sorted([&s1, &s2]));
        assert_eq!(ids("agent-b"), [s2.clone()]);
        assert!(ids("agent-c").is_empty());
        // Every agent gets every server when no agent is asked for.
        assert_eq!(enabled_mcp_servers(&host, None).expect("all").len(), 3);
        // A server open to everyone (`agents: null`) is for every agent.
        grant(&store, &s3, None);
        assert_eq!(ids("agent-c"), [s3.clone()]);
        tokio::time::timeout(std::time::Duration::from_secs(10), services.background.shutdown()).await.unwrap();
    }

    /// The settings' `saveCustomProvider` of the transfer is create-only: an id that is saved already is refused and
    /// the saved provider stays as it is.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn saving_a_custom_provider_that_exists_is_refused() {
        let folder = tempfile::tempdir().unwrap();
        let data = folder.path().to_path_buf();
        let services =
            Services::register_with(ServicesConfig::with_shared_folders(Vec::new()).with_user_data(data.clone()));
        let context = Context::new(
            App { user_data: data.clone(), ..App::default() },
            Arc::new(MainDb::new(Some(data))),
            services.background.app.clone().expect("the app's preference files"),
            services.background.clone(),
            Renderer::default(),
        );
        let input = serde_json::json!({
            "id": "my-llm", "name": "Mine", "baseUrl": "http://localhost:1/v1", "apiKey": null,
            "models": [{ "id": "m1", "name": "M1" }], "headers": [],
        });
        let store = crate::channels::provider_admin::provider_admin(&context).custom_providers().clone();
        store.save(&codebot_provider_admin::custom::parse_save(&input).expect("a valid provider")).expect("saved first");
        let renamed = serde_json::json!({ "id": "my-llm", "name": "Other", "baseUrl": "http://localhost:2/v1", "apiKey": null, "models": [], "headers": [] });
        let refused = AppProviderContext(context.clone()).save_custom_provider(renamed).await;
        assert_eq!(refused, Err("A custom provider with this id already exists.".to_owned()));
        let kept = store.list();
        assert_eq!(kept.as_array().map(Vec::len), Some(1));
        assert_eq!(kept[0]["name"], "Mine");
    }
}

/// The app's secret cipher as the cipher of the MCP sign-in file.
struct McpRecordCipher(codebot_services::secret_cipher::AppCipher);

impl codebot_mcp::oauth::RecordCipher for McpRecordCipher {
    fn encrypt(&self, plain: &str) -> Result<Vec<u8>, String> {
        codebot_services::Cipher::encrypt(&self.0, plain).map_err(|error| error.message)
    }

    fn decrypt(&self, sealed: &[u8]) -> Result<String, String> {
        codebot_services::Cipher::decrypt(&self.0, sealed).map_err(|error| error.message)
    }
}
