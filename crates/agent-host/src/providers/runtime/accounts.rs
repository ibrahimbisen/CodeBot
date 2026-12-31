use super::sign_in::{self as si, CliProcess, CodeFlow, LoginChild, OpenPage, PasteInput};
use super::usage::{limit_for_model, names_models, no_limits, read_rate_limits, usage_of_client};
use super::*;
use crate::providers::account_store::{AccountPool, AccountStore, AccountUse, DEFAULT_ACCOUNT, MAX_PROVIDER_ACCOUNTS, PoolOrder, StoredAccount};
use crate::providers::failover::CLAUDE_API_KEY_ACCOUNT_ID;
use crate::providers::person_accounts::{account_allowed, owned_by_person};
use std::path::PathBuf;
use std::sync::OnceLock;

mod own_process;

const ACCOUNT_CHECK_TTL: Duration = Duration::from_millis(5 * 60_000);
const SIGN_OUT_TIMEOUT: Duration = Duration::from_millis(30_000);
const ACCOUNT_USAGE_TTL: Duration = Duration::from_millis(4 * 60_000);
const ACCOUNT_USAGE_RETRY: Duration = Duration::from_millis(5 * 60_000);
const ACCOUNT_USAGE_READ_TIMEOUT: Duration = Duration::from_millis(15_000);

#[derive(Clone, Copy)]
struct HomeSupport {
    home_variable: &'static str,
    code_flow: Option<CodeFlow>,
    sign_out: Option<&'static [&'static str]>,
    /// `supports(cli)`: the lowest CLI version that takes an account folder.
    min_version: Option<&'static [u64]>,
    /// `usageLeavesSession`: reading the usage needs a running agent process (none is started for it).
    usage_leaves_session: bool,
    /// The sign-in is the ACP `authenticate` dialogue (Antigravity), not a CLI command.
    acp_sign_in: bool,
}

/// `ProviderKeyAccountSupport`: each account is an API key (Cursor).
#[derive(Clone, Copy)]
struct KeySupport {
    /// `supports(cli)`: `cli.version >= min_version` (text order, as TS).
    min_version: &'static str,
}

#[derive(Clone, Copy)]
enum Support {
    Home(HomeSupport),
    Key(KeySupport),
}

fn support(provider: &str) -> Option<Support> {
    let home = |home_variable, code_flow, sign_out| HomeSupport {
        home_variable,
        code_flow,
        sign_out,
        min_version: None,
        usage_leaves_session: false,
        acp_sign_in: false,
    };
    match provider {
        "codex" => Some(Support::Home(home("CODEX_HOME", Some(CodeFlow::Device), Some(&["logout"])))),
        "claude" => Some(Support::Home(home("CLAUDE_CONFIG_DIR", Some(CodeFlow::Paste), Some(&["auth", "logout"])))),
        "grok" => Some(Support::Home(home("GROK_HOME", Some(CodeFlow::Device), None))),
        "antigravity" => Some(Support::Home(HomeSupport {
            min_version: Some(&[1, 5, 3]),
            usage_leaves_session: true,
            acp_sign_in: true,
            ..home("GEMINI_HOME", Some(CodeFlow::Paste), None)
        })),
        "cursor" => Some(Support::Key(KeySupport { min_version: CURSOR_KEY_ACCOUNTS_MIN_VERSION })),
        _ => None,
    }
}

fn home_support(provider: &str) -> Option<HomeSupport> {
    match support(provider)? {
        Support::Home(home) => Some(home),
        Support::Key(_) => None,
    }
}

/// The usage of the provider can be read without a running agent process.
pub(super) fn usage_stays_in_session(provider: &str) -> bool {
    home_support(provider).is_some_and(|support| !support.usage_leaves_session)
}

fn key_support(provider: &str) -> Option<KeySupport> {
    match support(provider)? {
        Support::Key(key) => Some(key),
        Support::Home(_) => None,
    }
}

/// `CURSOR_KEY_ACCOUNTS_MIN_VERSION`.
const CURSOR_KEY_ACCOUNTS_MIN_VERSION: &str = "2026.10.01";
/// `CURSOR_API_ENDPOINT` and `EXCHANGE_API_KEY_PATH`.
const CURSOR_API_ENDPOINT: &str = "https://api2.cursor.sh";
const CURSOR_KEY_CHECK_PATH: &str = "/auth/exchange_user_api_key";
const CURSOR_KEY_CHECK_TIMEOUT: Duration = Duration::from_millis(10_000);

/// `isMinimumVersion(version, minimum)`.
fn is_minimum_version(version: &str, minimum: &[u64]) -> bool {
    let parts: Vec<Option<u64>> = version.split('.').map(|part| part.parse().ok()).collect();
    for (index, required) in minimum.iter().enumerate() {
        let Some(Some(part)) = parts.get(index) else { return false };
        if part > required {
            return true;
        }
        if part < required {
            return false;
        }
    }
    true
}

/// `support.supports(cli)`.
fn supports_cli(provider: &str, cli: Option<&CliInfo>) -> bool {
    match support(provider) {
        None => false,
        Some(Support::Home(HomeSupport { min_version: None, .. })) => true,
        Some(Support::Home(HomeSupport { min_version: Some(minimum), .. })) => {
            cli.is_some_and(|cli| is_minimum_version(&cli.version, minimum))
        }
        Some(Support::Key(key)) => cli.is_some_and(|cli| cli.version.as_str() >= key.min_version),
    }
}

/// `isKeyAccount(account)`: the Claude API key account, or an account of a key provider.
fn is_key_account(account: &StoredAccount) -> bool {
    (account.provider == "claude" && account.id == CLAUDE_API_KEY_ACCOUNT_ID) || key_support(&account.provider).is_some()
}

/// `signedOutMessage(provider)`.
fn signed_out_message(provider: &str) -> String {
    if key_support(provider).is_some() {
        with_provider("error.provider.accountKeySignedOut", provider)
    } else {
        with_provider("error.provider.accountSignedOut", provider)
    }
}

/// `ownApiKeyNotice(account)`: Claude Code bills an API key of its own settings, not the plan.
fn own_api_key_notice(account: &Map<String, Value>) -> Option<String> {
    (account.get("type").and_then(Value::as_str) == Some("claude-cli-api-key")).then(|| text("status.provider.claudeOwnApiKey"))
}

/// `checkCursorApiKey(key)`: `Ok(true)` accepted, `Ok(false)` refused, `Err` no answer.
async fn check_cursor_key(key: &str) -> Result<bool, String> {
    let endpoint = std::env::var("CURSOR_API_ENDPOINT")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| CURSOR_API_ENDPOINT.to_owned());
    let mut request = codebot_mcp::fetch::FetchRequest {
        url: format!("{}{CURSOR_KEY_CHECK_PATH}", endpoint.trim_end_matches('/')),
        method: "POST".to_owned(),
        body: Some(b"{}".to_vec()),
        ..Default::default()
    };
    request.set_header("Authorization", &format!("Bearer {key}"));
    request.set_header("Content-Type", "application/json");
    let fetch = codebot_mcp::fetch::global();
    let answer = tokio::time::timeout(CURSOR_KEY_CHECK_TIMEOUT, fetch.fetch(request)).await;
    let mut response = match answer {
        Ok(Ok(response)) => response,
        Ok(Err(failure)) => return Err(failure.message),
        Err(_) => return Err("The Cursor key check timed out.".to_owned()),
    };
    response.cancel_body();
    match response.status {
        200..=299 => Ok(true),
        401 | 403 => Ok(false),
        status => Err(format!("Cursor key check returned HTTP {status}.")),
    }
}

/// `keyEnvironment(key)` of the Cursor driver.
fn key_environment(key: &str) -> Vec<(String, String)> {
    vec![
        ("CURSOR_API_KEY".into(), key.to_owned()),
        ("CURSOR_AUTH_TOKEN".into(), String::new()),
        ("AGENT_CLI_CREDENTIAL_STORE".into(), "memory".into()),
    ]
}

pub fn provider_has_accounts(provider: &str) -> bool {
    support(provider).is_some()
}

#[derive(Clone, Default)]
struct AccountState {
    state: &'static str,
    email: Option<String>,
    organization: Option<String>,
    message: Option<String>,
    checked_at: Option<Instant>,
    /// The person pays for each request of the account, and not with a plan ([`drivers::pays_per_use`]).
    pays_per_use: bool,
}

struct RunningSignIn {
    provider: String,
    run: u64,
    added: bool,
    code: bool,
    child: Option<Arc<LoginChild>>,
    paste: Option<PasteInput>,
    folders: Vec<PathBuf>,
    task: Option<tokio::task::AbortHandle>,
    ended: watch::Sender<Option<Option<String>>>,
}

pub(super) struct AccountClient {
    account_id: String,
    key: String,
    client: Arc<ClientHandle>,
    last_used: Instant,
}

#[derive(Default)]
pub(super) struct Accounts {
    store: OnceLock<Arc<AccountStore>>,
    states: Mutex<HashMap<String, AccountState>>,
    sign_ins: Mutex<HashMap<String, RunningSignIn>>,
    code_results: Mutex<HashMap<String, Option<String>>>,
    generations: Mutex<HashMap<String, u64>>,
    checking: Mutex<HashSet<String>>,
    usage: Mutex<HashMap<String, (Value, Instant)>>,
    usage_failures: Mutex<HashMap<String, Instant>>,
    reset_credits: Mutex<HashMap<String, f64>>,
    /// `#models`: the models that each added account listed at its last check.
    models: Mutex<HashMap<String, Vec<Value>>>,
    usage_reads: Mutex<HashSet<String>>,
    clients: Mutex<HashMap<String, AccountClient>>,
    host_sign_ins: Mutex<HashMap<String, String>>,
    /// `#confinedStarts`: the own process of an agent starts once at a time. The other agents do not wait for it.
    starts: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    next_run: AtomicU64,
}

impl Accounts {
    /// The lock of the start of an agent's own process.
    fn start_of(&self, agent_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut starts = lock(&self.starts);
        starts.retain(|_, start| Arc::strong_count(start) > 1);
        Arc::clone(starts.entry(agent_id.to_string()).or_default())
    }

    fn is_starting(&self, agent_id: &str) -> bool {
        lock(&self.starts).get(agent_id).is_some_and(|start| start.try_lock().is_err())
    }
}

struct AccountContext {
    inner: Arc<dyn ProviderContext>,
    provider: String,
    env: Vec<(String, String)>,
    variables: Vec<(String, String)>,
    launch_arguments: Vec<String>,
}

impl ProviderContext for AccountContext {
    fn api_key(&self, provider: &str) -> Option<String> {
        if provider == self.provider && provider == "claude" { None } else { self.inner.api_key(provider) }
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
        let mut variables = self.inner.provider_environment(provider);
        variables.retain(|(name, _)| !self.variables.iter().any(|(own, _)| own == name));
        variables.extend(self.variables.iter().cloned());
        variables
    }
    fn account_environment(&self) -> Vec<(String, String)> {
        self.env.clone()
    }
    fn account_key(&self, provider: &str, account_id: &str) -> Option<String> {
        self.inner.account_key(provider, account_id)
    }
    fn set_account_key(&self, provider: &str, account_id: &str, key: Option<&str>) -> Result<(), String> {
        self.inner.set_account_key(provider, account_id, key)
    }
    fn account_setup(&self, provider: &str, account_id: &str) -> Option<super::super::AccountSetup> {
        self.inner.account_setup(provider, account_id)
    }
    fn account_removed(&self, provider: &str, account_id: &str) -> BoxFuture<()> {
        self.inner.account_removed(provider, account_id)
    }
    fn launch_arguments(&self) -> Vec<String> {
        self.launch_arguments.clone()
    }
    fn claude_user_setup(&self) -> Arc<dyn Fn() -> bool + Send + Sync> {
        self.inner.claude_user_setup()
    }
    fn claude_user_mcp(&self) -> super::super::ClaudeUserMcpSource {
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
    fn mcp_startup_failure(&self, provider: &str, key: &str, message: &str) -> Option<super::super::McpStartupFailure> {
        self.inner.mcp_startup_failure(provider, key, message)
    }
    fn report_mcp_sign_in(&self, provider: &str, server: &str, text: &str) -> bool {
        self.inner.report_mcp_sign_in(provider, server, text)
    }
    fn save_installed_cli_choice(&self, provider: &str, installed: bool) -> BoxFuture<Result<(), String>> {
        self.inner.save_installed_cli_choice(provider, installed)
    }
    fn mcp_servers(&self) -> Option<Arc<dyn super::super::McpServerSource>> {
        self.inner.mcp_servers()
    }
    fn external_tool_gate(&self) -> Option<Arc<dyn super::super::ExternalToolGate>> {
        self.inner.external_tool_gate()
    }
    fn confinement(&self) -> Option<super::super::confinement::ProcessConfinement> {
        self.inner.confinement()
    }
    fn serves_model(&self) -> Option<Arc<dyn Fn(&str) -> bool + Send + Sync>> {
        self.inner.serves_model()
    }
    fn history(&self, provider: &str) -> Option<Arc<dyn super::super::ProviderHistory>> {
        self.inner.history(provider)
    }
    fn prompt_cache_ttl(&self) -> Arc<dyn Fn() -> String + Send + Sync> {
        self.inner.prompt_cache_ttl()
    }
    fn claude_compact_window(&self) -> Arc<dyn Fn() -> Option<i64> + Send + Sync> {
        self.inner.claude_compact_window()
    }
    fn provider_state_directory(&self) -> Option<std::path::PathBuf> {
        self.inner.provider_state_directory()
    }
    fn agent_environment_reader(&self, git: super::super::AgentGitConfig) -> super::super::EnvironmentSource {
        self.inner.agent_environment_reader(git)
    }
    fn api_key_reader(&self, provider: &str) -> Arc<dyn Fn() -> Option<String> + Send + Sync> {
        if provider == self.provider && provider == "claude" { Arc::new(|| None) } else { self.inner.api_key_reader(provider) }
    }
    fn opencode_server(&self) -> Option<codebot_providers::opencode_remote::Connection> {
        self.inner.opencode_server()
    }
}

fn failure(message: String) -> ProviderError {
    ProviderError::Other(message)
}

fn named(key: &str, provider: &str) -> ProviderError {
    failure(with_provider(key, provider))
}

fn agent_account_id(agent: &Value) -> Option<String> {
    agent
        .get("providerAccountId")
        .and_then(Value::as_str)
        .filter(|account| !account.is_empty() && *account != DEFAULT_ACCOUNT)
        .map(str::to_string)
}

fn agent_id_of(agent: &Value) -> String {
    agent.get("id").and_then(Value::as_str).unwrap_or_default().to_string()
}

impl Accounts {
    fn set_state(&self, account_id: &str, state: &'static str, message: Option<String>) {
        let mut states = lock(&self.states);
        let entry = states.entry(account_id.to_string()).or_default();
        if entry.state != state {
            tracing::info!(account_id, from = entry.state, to = state, "A provider account changed state.");
        }
        entry.state = state;
        entry.message = message;
        if state == "connected" || state == "signed-out" {
            entry.checked_at = Some(Instant::now());
        }
    }

    fn state_of(&self, account_id: &str) -> Option<AccountState> {
        lock(&self.states).get(account_id).cloned()
    }

    fn bump(&self, account_id: &str) -> u64 {
        let mut generations = lock(&self.generations);
        let next = generations.get(account_id).copied().unwrap_or(0) + 1;
        generations.insert(account_id.to_string(), next);
        next
    }

    fn generation(&self, account_id: &str) -> u64 {
        lock(&self.generations).get(account_id).copied().unwrap_or(0)
    }

    fn forget_usage(&self, account_id: &str) {
        lock(&self.usage).remove(account_id);
        lock(&self.usage_failures).remove(account_id);
    }

    fn forget(&self, account_id: &str) {
        lock(&self.states).remove(account_id);
        lock(&self.code_results).remove(account_id);
        self.forget_usage(account_id);
        lock(&self.models).remove(account_id);
    }
}

impl ProviderRuntime {
    pub fn set_accounts_folder(&self, user_data: &std::path::Path) {
        let _ = self.accounts.store.set(Arc::new(AccountStore::load(user_data)));
    }

    fn account_store(&self) -> Option<Arc<AccountStore>> {
        self.accounts.store.get().cloned()
    }

    /// `#support(provider)`: the provider has accounts, and its CLI is new enough for them.
    fn accounts_supported(&self, provider: &str) -> bool {
        self.account_store().is_some() && supports_cli(provider, self.state().cli.get(provider))
    }

    /// `account(provider, accountId)`: the static support (`ProviderAccounts.support`), without the CLI check.
    pub(super) fn stored_account(&self, provider: &str, account_id: Option<&str>) -> Option<StoredAccount> {
        let account_id = account_id.filter(|account| !account.is_empty() && *account != DEFAULT_ACCOUNT)?;
        if support(provider).is_none() {
            return None;
        }
        self.account_store()?.get(provider, account_id)
    }

    /// `#instance(account)`: the setup that the user gave the account.
    fn account_setup(&self, account: &StoredAccount) -> Option<super::super::AccountSetup> {
        self.context().account_setup(&account.provider, &account.id)
    }

    /// `cliFor(account, cli)`: the account's own CLI, when the user chose one.
    pub(super) fn account_cli(&self, account: &StoredAccount, cli: CliInfo) -> CliInfo {
        match self.account_setup(account).and_then(|setup| setup.cli_path) {
            Some(executable) => CliInfo { executable, launch_path: None, incomplete: false, ..cli },
            None => cli,
        }
    }

    /// `#accountContext(environment(account), variables(account))`.
    pub(super) fn account_context(&self, account: &StoredAccount) -> Result<Arc<dyn ProviderContext>, ProviderError> {
        let setup = self.account_setup(account).unwrap_or_default();
        Ok(Arc::new(AccountContext {
            inner: self.context(),
            provider: account.provider.clone(),
            env: self.account_environment(account)?,
            variables: setup.variables,
            launch_arguments: setup.launch_arguments,
        }))
    }

    /// `environment(account)`: the account's own variables and CLI folder (and the saved Claude key for the Claude API
    /// key account), or the key variables of a key account.
    fn account_environment(&self, account: &StoredAccount) -> Result<Vec<(String, String)>, ProviderError> {
        let unsupported = || named("error.provider.accountsUnsupported", &account.provider);
        match support(&account.provider).ok_or_else(unsupported)? {
            Support::Key(_) => {
                let key = self.context().account_key(&account.provider, &account.id).unwrap_or_default();
                Ok(key_environment(&key))
            }
            Support::Home(home_support) => {
                let store = self.account_store().ok_or_else(unsupported)?;
                let home = store.home(account).map_err(failure)?;
                let mut env = self.account_setup(account).map(|setup| setup.variables).unwrap_or_default();
                env.push((home_support.home_variable.to_string(), home.display().to_string()));
                if account.provider == "claude"
                    && account.id == CLAUDE_API_KEY_ACCOUNT_ID
                    && let Some(key) = self.context().api_key("claude")
                {
                    env.push(("ANTHROPIC_API_KEY".into(), key));
                }
                Ok(env)
            }
        }
    }

    /// `liveVoiceAccount()`: the chosen account of live voice, when it still exists.
    pub fn live_voice_account(&self) -> Option<String> {
        if !self.accounts_supported("codex") {
            return None;
        }
        let chosen = self.account_store()?.live_voice_account()?;
        if chosen == DEFAULT_ACCOUNT {
            return Some(chosen);
        }
        self.stored_account("codex", Some(&chosen)).map(|account| account.id)
    }

    /// `#liveVoiceAccountId(agent)`: the chosen account (unless it is the own sign-in while a plan account replaces a
    /// key), else the Codex agent's own account, else the plan account.
    pub fn live_voice_account_id(&self, agent: Option<&Value>) -> Option<String> {
        let agent_account = agent
            .filter(|agent| agent.get("provider").and_then(Value::as_str) == Some("codex"))
            .and_then(|agent| agent.get("providerAccountId").and_then(Value::as_str))
            .map(str::to_owned);
        let own_account = agent_account.clone().filter(|account| account != DEFAULT_ACCOUNT);
        let agent_id = agent.and_then(|agent| agent.get("id").and_then(Value::as_str));
        let allowed = |account: &String| account_allowed(agent_id, Some(account));
        let plan_account = self.codex_plan_account_in_place_of_key().filter(allowed);
        let chosen = self.live_voice_account().filter(allowed);
        let usable = if plan_account.is_some() && chosen.as_deref() == Some(DEFAULT_ACCOUNT) { None } else { chosen };
        let of_person = || self.plan_accounts("codex").into_iter().find(|account| owned_by_person(account) && allowed(account));
        usable.or(own_account).or_else(of_person).or(plan_account).or(agent_account)
    }

    /// `codexPlanAccountInPlaceOfKey()`: the first connected plan account while the own Codex sign-in is an API key.
    pub fn codex_plan_account_in_place_of_key(&self) -> Option<String> {
        let own_key = self.state().accounts.get("codex").and_then(|account| account.get("type")).and_then(Value::as_str)
            == Some("apiKey");
        if !own_key {
            return None;
        }
        self.plan_accounts("codex").into_iter().find(|account| !owned_by_person(account))
    }

    pub fn other_codex_accounts(&self, in_use: &str) -> bool {
        let row = self.state().row("codex");
        let available = row.as_ref().and_then(st::row_state) == Some("available");
        let own_sign_in = available && !self.own_sign_in_uses_key("codex");
        let mut accounts = Vec::new();
        if own_sign_in {
            accounts.push(DEFAULT_ACCOUNT.to_string());
        }
        accounts.extend(self.plan_accounts("codex").into_iter().filter(|account| !owned_by_person(account)));
        accounts.iter().any(|account| account != in_use)
    }

    /// `planAccounts(provider)`: the connected accounts that are not key accounts.
    pub fn plan_accounts(&self, provider: &str) -> Vec<String> {
        let Some(store) = self.account_store().filter(|_| self.accounts_supported(provider)) else { return Vec::new() };
        let states = lock(&self.accounts.states);
        store
            .list(Some(provider))
            .into_iter()
            .filter(|account| !is_key_account(account) && states.get(&account.id).is_some_and(|known| known.state == "connected"))
            .map(|account| account.id)
            .collect()
    }

    /// `personRows()`: the accounts that members of this computer own.
    pub fn person_rows(&self) -> Vec<Value> {
        let Some(store) = self.account_store() else { return Vec::new() };
        let states = lock(&self.accounts.states);
        store
            .list(None)
            .into_iter()
            .filter(|account| owned_by_person(&account.id))
            .map(|account| {
                let state = states.get(&account.id).map(|known| known.state).filter(|state| !state.is_empty());
                json!({ "provider": account.provider, "id": account.id, "label": account.label, "state": state.unwrap_or("checking") })
            })
            .collect()
    }

    /// `models(provider, accountId)` / `listedModels`: the models that an added account listed (`None`: not listed
    /// yet; an empty list for no added account).
    pub fn listed_account_models(&self, provider: &str, account_id: Option<&str>) -> Option<Vec<Value>> {
        let Some(account) = self.stored_account(provider, account_id) else { return Some(Vec::new()) };
        lock(&self.accounts.models).get(&account.id).cloned()
    }

    /// `#ensureKeyAccount(provider)`: the Claude API key account while a Claude key is saved.
    fn ensure_key_account(&self, provider: &str) -> Option<StoredAccount> {
        if provider != "claude" || self.context().api_key(provider).is_none() {
            return None;
        }
        let store = self.account_store()?;
        match store.ensure(provider, CLAUDE_API_KEY_ACCOUNT_ID) {
            Ok(Some(account)) => Some(account),
            Ok(None) => {
                tracing::warn!(provider, "No room for the account of a saved key.");
                None
            }
            Err(message) => {
                tracing::warn!(provider, message = shorten(&self.redact_mcp(&message)).as_str(), "Could not add the account of a saved key.");
                None
            }
        }
    }

    /// `keyChanged(provider)`: the saved key changed, so its account is checked again.
    pub async fn account_key_changed(&self, provider: &str) {
        if !self.accounts_supported(provider) {
            return;
        }
        let Some(account) = self.ensure_key_account(provider) else { return };
        self.interrupt_account(&account.id).await;
        self.accounts.forget_usage(&account.id);
        lock(&self.accounts.models).remove(&account.id);
        self.start_account_check(account);
        self.touch_status();
    }

    /// `rows(provider, defaultEmail, defaultMessage)`, with the account models that the catalog does not list
    /// (`#extraModels`). The key account is hidden while the own sign-in uses the key; the accounts of the members are
    /// not shown.
    pub(super) fn account_rows(&self, provider: &str, default_email: Value) -> Option<Vec<Value>> {
        if !self.accounts_supported(provider) {
            return None;
        }
        let store = self.account_store()?;
        let default_message = self.state().accounts.get(provider).and_then(own_api_key_notice);
        let uses_key = self.own_sign_in_uses_key(provider);
        let catalog: HashSet<String> = self
            .state()
            .catalog
            .list()
            .into_iter()
            .filter(|model| model.get("provider").and_then(Value::as_str) == Some(provider))
            .filter_map(|model| model.get("id").and_then(Value::as_str).map(str::to_owned))
            .collect();
        let states = lock(&self.accounts.states);
        let models = lock(&self.accounts.models);
        let mut rows = vec![json!({
            "id": DEFAULT_ACCOUNT,
            "label": store.default_label(provider),
            "email": default_email,
            "state": "connected",
            "message": default_message,
        })];
        for account in store.list(Some(provider)) {
            if (is_key_account(&account) && uses_key) || owned_by_person(&account.id) {
                continue;
            }
            let known = states.get(&account.id);
            let mut row = json!({
                "id": account.id,
                "label": account.label,
                "email": known.and_then(|known| known.email.clone()),
                "state": known.map(|known| known.state).filter(|state| !state.is_empty()).unwrap_or("checking"),
                "message": known.and_then(|known| known.message.clone()),
            });
            if let Some(listed) = models.get(&account.id) {
                let extra: Vec<Value> = listed
                    .iter()
                    .filter(|model| !model.get("id").and_then(Value::as_str).is_some_and(|id| catalog.contains(id)))
                    .cloned()
                    .collect();
                row["models"] = Value::Array(extra);
            }
            rows.push(row);
        }
        Some(rows)
    }

    /// A pool shares accounts that sign in. Where each further account is a key (Cursor), an agent stays on the account
    /// that the person gave it, also when an older version saved a pool.
    pub(super) fn account_pool_value(&self, provider: &str) -> Option<Value> {
        if !self.accounts_supported(provider) || key_support(provider).is_some() {
            return None;
        }
        let store = self.account_store()?;
        let pool = store.pool(provider)?;
        let saved = store.pool_order(provider);
        let mut value = json!({ "leftOut": self.not_in_pool(provider, &pool), "inUse": self.pool_in_use(provider) });
        let paid = self.paid_accounts(provider);
        if !paid.is_empty() {
            value["payPerUse"] = json!(paid);
        }
        if !saved.order.is_empty() {
            value["order"] = json!(self.complete_order(provider, &saved.order));
        }
        if saved.ask {
            value["ask"] = json!(true);
        }
        Some(value)
    }

    pub fn account_use(&self, provider: &str) -> Option<AccountUse> {
        self.account_store()?.account_use(provider)
    }

    pub fn account_uses(&self) -> Vec<(String, AccountUse)> {
        self.account_store().map(|store| store.account_uses()).unwrap_or_default()
    }

    pub fn set_account_use(&self, provider: &str, value: Option<AccountUse>) {
        let Some(store) = self.account_store() else { return };
        if store.account_use(provider) == value {
            return;
        }
        if let Err(message) = store.set_account_use(provider, value) {
            tracing::warn!(provider, message = message.as_str(), "Could not save the account in use.");
        }
        self.touch_status();
    }

    pub fn account_needs_cost_consent(&self, provider: &str, account_id: &str) -> bool {
        if provider == "claude" && account_id == CLAUDE_API_KEY_ACCOUNT_ID {
            return true;
        }
        let pool = self.account_store().and_then(|store| store.pool(provider)).unwrap_or_default();
        !pool.paid_in.is_some_and(|paid_in| paid_in.iter().any(|id| id == account_id))
            && self.paid_accounts(provider).iter().any(|id| id == account_id)
    }

    fn account_reading(&self, provider: &str, account_id: &str) -> Option<Value> {
        if account_id == DEFAULT_ACCOUNT { self.kept_own_usage(provider) } else { self.kept_account_usage(account_id) }
    }

    pub fn account_block(&self, provider: &str, account_id: &str) -> Option<(&'static str, Option<f64>)> {
        if provider == "claude" && account_id == CLAUDE_API_KEY_ACCOUNT_ID {
            return None;
        }
        if account_id != DEFAULT_ACCOUNT {
            match self.accounts.state_of(account_id).map(|known| known.state) {
                Some("connected") => {}
                Some("signed-out") => return Some(("signed-out", None)),
                _ => return Some(("not-ready", None)),
            }
        }
        let now = codebot_db::schema::now_millis() as f64 / 1000.0;
        let reading = self.account_reading(provider, account_id);
        crate::providers::failover::used_up_until(provider, None, &reading, now)
            .map(|resets| ("limit", Some(resets).filter(|resets| resets.is_finite())))
    }

    pub fn use_account_in_pool(&self, provider: &str, account_id: &str) -> Result<(), ProviderError> {
        let store = self.require_accounts(provider)?;
        if key_support(provider).is_some() || (provider == "claude" && account_id == CLAUDE_API_KEY_ACCOUNT_ID) {
            return Ok(());
        }
        let Some(mut pool) = store.pool(provider) else { return Ok(()) };
        pool.left_out.retain(|id| id != account_id);
        if self.paid_accounts(provider).iter().any(|id| id == account_id) {
            pool.paid_in.get_or_insert_default().push(account_id.to_string());
        }
        store.set_pool(provider, Some(pool)).map_err(failure)?;
        let mut order = self.complete_order(provider, &store.pool_order(provider).order);
        order.retain(|id| id != account_id);
        order.insert(0, account_id.to_string());
        store.set_pool_order(provider, PoolOrder { order, ask: false }).map_err(failure)?;
        self.set_pool_in_use(provider, Some(account_id));
        Ok(())
    }

    pub(super) fn account_use_value(&self, provider: &str) -> Option<Value> {
        if !self.accounts_supported(provider) {
            return None;
        }
        let store = self.account_store()?;
        let added: Vec<String> = store
            .list(Some(provider))
            .into_iter()
            .filter(|account| !owned_by_person(&account.id) && !(is_key_account(account) && self.own_sign_in_uses_key(provider)))
            .map(|account| account.id)
            .collect();
        if added.is_empty() {
            return None;
        }
        let ids: Vec<String> = std::iter::once(DEFAULT_ACCOUNT.to_string()).chain(added).collect();
        let used = store.account_use(provider);
        let agents = self.hooks().agent_accounts(provider);
        let shared = agents.first().filter(|first| agents.iter().all(|account| account == *first)).cloned();
        let pooled = store.pool(provider).is_some() && key_support(provider).is_none();
        let waiting: Vec<String> = used.as_ref().map_or_else(Vec::new, |used| {
            used.waiting.keys().filter_map(|id| self.hooks().agent_name(id)).collect()
        });
        let in_use = match &used {
            Some(used) if !used.waiting.is_empty() => Some(used.account.clone()),
            _ if pooled && !shared.as_ref().is_some_and(|account| self.account_needs_cost_consent(provider, account)) => {
                self.pool_in_use(provider).or_else(|| self.first_of_pool(provider, store.as_ref()))
            }
            _ if agents.is_empty() => Some(used.as_ref().map_or_else(|| DEFAULT_ACCOUNT.to_string(), |used| used.account.clone())),
            _ => shared,
        };
        let blocked: Vec<Value> = ids
            .iter()
            .filter_map(|id| {
                let (reason, resets) = self.account_block(provider, id)?;
                Some(json!({ "accountId": id, "reason": reason, "resetsAt": resets }))
            })
            .collect();
        let paid: Vec<&String> = ids.iter().filter(|id| self.account_needs_cost_consent(provider, id)).collect();
        Some(json!({
            "inUse": in_use,
            "waiting": waiting,
            "blocked": blocked,
            "paid": paid,
            "moved": used.as_ref().map_or(0, |used| used.moved),
            "fixed": used.as_ref().map_or(0, |used| used.fixed),
        }))
    }

    fn first_of_pool(&self, provider: &str, store: &AccountStore) -> Option<String> {
        let pool = store.pool(provider)?;
        let left_out = self.not_in_pool(provider, &pool);
        store
            .pool_order(provider)
            .order
            .into_iter()
            .chain(self.computer_accounts(provider))
            .find(|id| !left_out.contains(id))
    }

    /// The accounts that the pool may use one after another: the computer's own sign-in (`default`), then the added
    /// accounts in the order in which they were added. The accounts of members are not in it.
    fn computer_accounts(&self, provider: &str) -> Vec<String> {
        let Some(store) = self.account_store() else { return Vec::new() };
        let added = store.list(Some(provider)).into_iter().filter(|account| !owned_by_person(&account.id));
        std::iter::once(DEFAULT_ACCOUNT.to_string()).chain(added.map(|account| account.id)).collect()
    }

    /// The accounts of the computer whose requests cost money one by one, as far as they are known. Without the account
    /// of the saved Claude key, which is never in a pool.
    fn paid_accounts(&self, provider: &str) -> Vec<String> {
        let Some(store) = self.account_store() else { return Vec::new() };
        let own = self.state().accounts.get(provider).is_some_and(drivers::pays_per_use);
        let states = lock(&self.accounts.states);
        let added = store.list(Some(provider)).into_iter().filter(|account| {
            !is_key_account(account)
                && !owned_by_person(&account.id)
                && states.get(&account.id).is_some_and(|known| known.pays_per_use)
        });
        own.then(|| DEFAULT_ACCOUNT.to_string()).into_iter().chain(added.map(|account| account.id)).collect()
    }

    /// The accounts that the pool does not use: those that the person left out, and those whose requests cost money one
    /// by one, until the person adds them. No agent spends money without a question.
    fn not_in_pool(&self, provider: &str, pool: &AccountPool) -> Vec<String> {
        let paid_in = pool.paid_in.as_deref().unwrap_or_default();
        let mut out = pool.left_out.clone();
        for account in self.paid_accounts(provider) {
            if !paid_in.contains(&account) && !out.contains(&account) {
                out.push(account);
            }
        }
        out
    }

    /// The account costs money for each request, and the person did not add it to the pool.
    pub fn is_paid_and_not_in_pool(&self, provider: &str, account_id: &str) -> bool {
        let pool = self.account_store().and_then(|store| store.pool(provider)).unwrap_or_default();
        !pool.paid_in.is_some_and(|paid_in| paid_in.iter().any(|id| id == account_id))
            && self.paid_accounts(provider).iter().any(|id| id == account_id)
    }

    /// The accounts of the pool that are not connected (they are read again after a start, or need a sign-in), first to
    /// last. Not those with variables of their own that were not read yet: a key can be in them.
    pub fn unready_pool_accounts(&self, provider: &str) -> Vec<String> {
        let Some(store) = self.account_store().filter(|_| self.accounts_supported(provider)) else { return Vec::new() };
        let Some(pool) = store.pool(provider) else { return Vec::new() };
        let out = self.not_in_pool(provider, &pool);
        let order = self.complete_order(provider, &store.pool_order(provider).order);
        let unread_variables = |account: &StoredAccount| {
            self.accounts.state_of(&account.id).is_none_or(|known| known.checked_at.is_none())
                && self.account_setup(account).is_some_and(|setup| !setup.variables.is_empty())
        };
        let accounts = order.into_iter().filter(|id| !out.contains(id)).filter_map(|id| store.get(provider, &id));
        accounts
            .filter(|account| !is_key_account(account) && !unread_variables(account))
            .filter(|account| self.accounts.state_of(&account.id).is_none_or(|known| known.state != "connected"))
            .map(|account| account.id)
            .collect()
    }

    /// The own sign-in of the provider was read.
    pub(super) fn own_account_read(&self, provider: &str, account: &Map<String, Value>) {
        if !drivers::pays_per_use(account) {
            self.no_longer_paid(provider, DEFAULT_ACCOUNT);
        }
    }

    fn no_longer_paid(&self, provider: &str, account_id: &str) {
        let Some(store) = self.account_store() else { return };
        if let Err(message) = store.no_longer_paid(provider, account_id) {
            tracing::warn!(provider, message = message.as_str(), "Could not save the accounts of the pool.");
        }
    }

    /// `saved` without the accounts that are gone, and after it the accounts that it does not have yet. Those whose
    /// requests cost money one by one come last, with the account of the saved Claude key.
    fn complete_order(&self, provider: &str, saved: &[String]) -> Vec<String> {
        let known = self.computer_accounts(provider);
        let paid = self.paid_accounts(provider);
        let mut order: Vec<String> = saved.iter().filter(|id| known.contains(*id)).cloned().collect();
        let mut rest: Vec<String> = known.into_iter().filter(|id| !order.contains(id)).collect();
        rest.sort_by_key(|id| paid.contains(id) || (provider == "claude" && id == CLAUDE_API_KEY_ACCOUNT_ID));
        order.extend(rest);
        order
    }

    /// The saved order of the pool, complete. `None`: no order is set, so the pool keeps its rule without an order.
    pub fn pool_order(&self, provider: &str) -> Option<Vec<String>> {
        let saved = self.account_store()?.pool_order(provider).order;
        (!saved.is_empty()).then(|| self.complete_order(provider, &saved))
    }

    /// A sign-in added an account of the computer. The second account turns the pool on, with the older account
    /// first, and asks which one to use first. A third one and more asks again when the pool is on. With the pool off
    /// and more than two accounts nothing changes: the person turned it off, or never turned it on. An account whose
    /// requests cost money one by one does not count until the person adds it to the pool.
    pub(super) fn account_added(&self, provider: &str, account: &StoredAccount) {
        let Some(store) = self.account_store() else { return };
        let pool = store.pool(provider);
        let paid_in = pool.as_ref().and_then(|pool| pool.paid_in.clone()).unwrap_or_default();
        let mut paid = self.paid_accounts(provider);
        paid.retain(|id| !paid_in.contains(id));
        if owned_by_person(&account.id) || is_key_account(account) || paid.contains(&account.id) {
            return;
        }
        let mut accounts = self.computer_accounts(provider);
        accounts.retain(|id| !paid.contains(id) && !(provider == "claude" && id == CLAUDE_API_KEY_ACCOUNT_ID));
        let saved = store.pool_order(provider);
        let result = if accounts.len() == 2 {
            let pool = match pool {
                Some(_) => Ok(()),
                None => store.set_pool(provider, Some(AccountPool::default())),
            };
            let order = self.complete_order(provider, &saved.order);
            pool.and_then(|()| store.set_pool_order(provider, PoolOrder { order, ask: true }))
        } else if accounts.len() > 2 && pool.is_some() {
            // A pool without an order keeps its rule until the person saves one.
            let order = if saved.order.is_empty() { Vec::new() } else { self.complete_order(provider, &saved.order) };
            store.set_pool_order(provider, PoolOrder { order, ask: true })
        } else {
            Ok(())
        };
        if let Err(message) = result {
            tracing::warn!(provider, message = message.as_str(), "Could not add an account to the pool.");
        }
    }

    pub(super) fn client_context(&self, provider: &str, account_id: Option<&str>) -> Result<Arc<dyn ProviderContext>, ProviderError> {
        match self.stored_account(provider, account_id) {
            Some(account) => self.account_context(&account),
            None => Ok(self.context()),
        }
    }

    pub(super) fn connected_accounts(&self, provider: &str) -> Vec<String> {
        let Some(store) = self.account_store().filter(|_| self.accounts_supported(provider)) else { return Vec::new() };
        let states = lock(&self.accounts.states);
        store
            .list(Some(provider))
            .into_iter()
            .filter(|account| states.get(&account.id).is_some_and(|known| known.state == "connected"))
            .map(|account| account.id)
            .collect()
    }

    pub(super) fn kept_account_usage(&self, account_id: &str) -> Option<Value> {
        lock(&self.accounts.usage).get(account_id).map(|(limit, _)| limit.clone())
    }

    fn account_busy(&self, account_id: &str) -> bool {
        let agents: Vec<String> = lock(&self.accounts.clients)
            .iter()
            .filter(|(_, client)| client.account_id == account_id)
            .map(|(agent, _)| agent.clone())
            .collect();
        let hooks = self.hooks();
        agents.iter().any(|agent| hooks.is_agent_busy(agent))
    }

    async fn stop_account_clients(&self, account_id: &str) {
        self.stop_clients(|client| client.account_id == account_id).await;
    }

    /// The own processes of the agents of a provider (`#confined`): all of them, or those that use its own sign-in.
    pub(super) async fn stop_own_clients(&self, provider: &str, own_sign_in: bool) {
        self.stop_clients(|client| client.client.provider() == provider && !(own_sign_in && !client.account_id.is_empty())).await;
    }

    async fn stop_clients(&self, stops: impl Fn(&AccountClient) -> bool) {
        let stopped: Vec<AccountClient> = {
            let mut clients = lock(&self.accounts.clients);
            let agents: Vec<String> = clients.iter().filter(|(_, client)| stops(client)).map(|(agent, _)| agent.clone()).collect();
            agents.into_iter().filter_map(|agent| clients.remove(&agent)).collect()
        };
        for stopped in stopped {
            self.stop_account_client(stopped).await;
        }
    }

    async fn stop_account_client(&self, stopped: AccountClient) {
        let hooks = self.hooks();
        hooks.unload_client_threads(&stopped.client);
        stopped.client.client.stop().await;
        hooks.on_client_stopped(&stopped.client).await;
    }

    async fn interrupt_account(&self, account_id: &str) {
        self.accounts.bump(account_id);
        lock(&self.accounts.checking).remove(account_id);
        let running = lock(&self.accounts.sign_ins).remove(account_id);
        if let Some(running) = running {
            end_sign_in(running, None).await;
        }
    }

    async fn authenticate_account_client(
        &self,
        account: &StoredAccount,
        cli: &CliInfo,
        start_timeout: Option<Duration>,
    ) -> Result<(Arc<ClientHandle>, Map<String, Value>), ProviderError> {
        let context = self.account_context(account)?;
        self.authenticate_client_in(&account.provider, &self.account_cli(account, cli.clone()), start_timeout, context).await
    }

    fn require_account_cli(&self, provider: &str) -> Result<CliInfo, ProviderError> {
        self.state().cli.get(provider).cloned().ok_or_else(|| named("error.provider.accountNeedsConnection", provider))
    }

    fn require_accounts(&self, provider: &str) -> Result<Arc<AccountStore>, ProviderError> {
        if !self.accounts_supported(provider) {
            return Err(named("error.provider.accountsUnsupported", provider));
        }
        self.account_store().ok_or_else(|| named("error.provider.accountsUnsupported", provider))
    }

    fn new_or_stored(&self, provider: &str, account_id: Option<&str>) -> Result<(StoredAccount, bool), ProviderError> {
        let store = self.require_accounts(provider)?;
        match account_id {
            None => {
                let created = store.create(provider).map_err(failure)?;
                let account = created.ok_or_else(|| {
                    failure(text_with(
                        "error.provider.accountLimit",
                        &[("provider", Param::Text(label(provider))), ("limit", Param::Number(MAX_PROVIDER_ACCOUNTS as f64))],
                    ))
                })?;
                Ok((account, true))
            }
            Some(account_id) => {
                let account = self.stored_account(provider, Some(account_id)).ok_or_else(|| named("error.provider.accountNotFound", provider))?;
                Ok((account, false))
            }
        }
    }

    async fn prepare_account_sign_in(&self, account: &StoredAccount, added: bool, code: bool) -> Result<(), ProviderError> {
        if !added && !code {
            if self.account_busy(&account.id) {
                return Err(named("error.provider.cliBusyReconnect", &account.provider));
            }
            self.stop_account_clients(&account.id).await;
        }
        self.interrupt_account(&account.id).await;
        if !added {
            self.accounts.forget_usage(&account.id);
        }
        if code {
            lock(&self.accounts.code_results).remove(&account.id);
        }
        self.accounts.set_state(&account.id, "connecting", None);
        self.touch_status();
        Ok(())
    }

    async fn sign_in_not_started(&self, account: &StoredAccount, added: bool, error: &ProviderError) {
        if added {
            self.discard_added(account).await;
        } else {
            self.accounts.set_state(&account.id, "error", Some(self.account_message(&account.provider, error)));
            self.touch_status();
        }
    }

    async fn discard_added(&self, account: &StoredAccount) {
        self.run_account_sign_out(account).await;
        if key_support(&account.provider).is_some() {
            let _ = self.context().set_account_key(&account.provider, &account.id, None);
        }
        if let Some(store) = self.account_store()
            && let Err(message) = store.remove(account)
        {
            tracing::warn!(provider = account.provider.as_str(), message = message.as_str(), "Could not remove a provider account.");
        }
        self.accounts.forget(&account.id);
        self.touch_status();
    }

    /// How many sign-ins of added accounts run now.
    pub(super) fn account_sign_in_count(&self) -> usize {
        lock(&self.accounts.sign_ins).len()
    }

    fn track_sign_in(
        &self,
        account: &StoredAccount,
        added: bool,
        code: bool,
        process: CliProcess,
    ) -> watch::Receiver<Option<Option<String>>> {
        let run = self.accounts.next_run.fetch_add(1, Ordering::Relaxed);
        let (ended, receiver) = watch::channel(None);
        let CliProcess { child, folders, done, paste, prompt: _ } = process;
        lock(&self.accounts.sign_ins).insert(
            account.id.clone(),
            RunningSignIn { provider: account.provider.clone(), run, added, code, child, paste, folders, task: None, ended },
        );
        let runtime = self.arc();
        let spawner = Arc::clone(&self.spawner);
        let account_id = account.id.clone();
        let account = account.clone();
        let task = self.io.spawn(async move {
            let result = done.await;
            let job = async move { runtime.finish_account_sign_in(account, run, result).await };
            spawner(Box::pin(job));
        });
        if let Some(running) = lock(&self.accounts.sign_ins).get_mut(&account_id).filter(|running| running.run == run) {
            running.task = Some(task.abort_handle());
        }
        receiver
    }

    async fn finish_account_sign_in(&self, account: StoredAccount, run: u64, result: Result<(), ProviderError>) {
        let current = lock(&self.accounts.sign_ins).get(&account.id).is_some_and(|running| running.run == run);
        if !current {
            return;
        }
        let generation = self.accounts.generation(&account.id);
        let result = match result {
            Ok(()) => self.check_account(&account, true).await,
            Err(error) => Err(error),
        };
        let Some(running) = lock(&self.accounts.sign_ins).remove(&account.id).filter(|running| running.run == run) else { return };
        if self.accounts.generation(&account.id) != generation {
            end_sign_in(running, None).await;
            return;
        }
        let error = match result {
            Ok(()) => None,
            Err(error) => {
                let message = self.account_message(&account.provider, &error);
                tracing::warn!(provider = account.provider.as_str(), message = message.as_str(), "A provider account did not sign in.");
                if running.added {
                    self.discard_added(&account).await;
                } else {
                    self.accounts.set_state(&account.id, "error", Some(message.clone()));
                }
                Some(message)
            }
        };
        if running.code {
            lock(&self.accounts.code_results).insert(account.id.clone(), error.clone());
        }
        if error.is_none() {
            if running.added {
                self.account_added(&account.provider, &account);
            }
            self.hooks().on_account_signed_in(&account.provider, &account.id);
            self.hooks().on_accounts_changed();
        }
        self.touch_status();
        end_sign_in(running, Some(error)).await;
    }

    fn account_message(&self, provider: &str, error: &ProviderError) -> String {
        let message = shorten(&self.redact_mcp(&error.message()));
        if message.is_empty() { label(provider).to_string() } else { message }
    }

    pub async fn connect_provider_account(
        &self,
        provider: &str,
        account_id: Option<&str>,
        open: OpenPage,
        on_host: bool,
    ) -> Result<(String, watch::Receiver<Option<Option<String>>>), ProviderError> {
        self.require_provider_on(provider)?;
        self.require_accounts(provider)?;
        if key_support(provider).is_some() {
            return Err(named("error.provider.accountNeedsKey", provider));
        }
        let cli = self.require_account_cli(provider)?;
        let (account, added) = self.new_or_stored(provider, account_id)?;
        if !added && is_key_account(&account) {
            return Err(named("error.provider.accountUsesKey", provider));
        }
        let acp = home_support(provider).is_some_and(|support| support.acp_sign_in);
        if let Err(error) = self.prepare_account_sign_in(&account, added, false).await {
            if added {
                self.discard_added(&account).await;
            }
            return Err(error);
        }
        let env = match self.account_environment(&account) {
            Ok(env) => env,
            Err(error) => {
                self.sign_in_not_started(&account, added, &error).await;
                return Err(error);
            }
        };
        let cli = self.account_cli(&account, cli);
        let spawned = if acp {
            // `startAcpAuthentication(...)` with the account's folder; an account that signs in again signs out first.
            let page = (provider == "antigravity" && si::google_sign_in_by_codebot(cfg!(windows), on_host)).then_some(open);
            si::start_acp_authentication(&self.io, provider, &cli, !added, page, false, &env).await
        } else {
            let capture = on_host || provider == "claude";
            si::spawn_cli_sign_in(&self.io, provider, &cli, "global", capture.then_some(open), &env).await
        };
        let process = match spawned {
            Ok(process) => process,
            Err(error) => {
                self.sign_in_not_started(&account, added, &error).await;
                return Err(error);
            }
        };
        let ended = self.track_sign_in(&account, added, false, process);
        Ok((account.id, ended))
    }

    /// `connectKey(provider, accountId, key)`: adds a key account (or gives an account a new key) and checks it. A
    /// refused key removes the added account, or puts the old key back.
    pub async fn connect_provider_account_key(&self, provider: &str, account_id: Option<&str>, key: &str) -> Result<String, ProviderError> {
        self.require_provider_on(provider)?;
        if key_support(provider).is_none() || !self.accounts_supported(provider) {
            return Err(named("error.provider.accountsUnsupported", provider));
        }
        self.require_account_cli(provider)?;
        let (account, added) = self.new_or_stored(provider, account_id)?;
        codebot_runtime::redaction::register_secret_value(key, false);
        let previous = if added { None } else { self.context().account_key(provider, &account.id) };
        if !added {
            if self.account_busy(&account.id) {
                return Err(named("error.provider.cliBusyReconnect", provider));
            }
            self.interrupt_account(&account.id).await;
            self.stop_account_clients(&account.id).await;
        }
        if let Err(message) = self.context().set_account_key(provider, &account.id, Some(key)) {
            if added {
                self.discard_added(&account).await;
            }
            return Err(failure(message));
        }
        self.accounts.forget_usage(&account.id);
        self.accounts.set_state(&account.id, "connecting", None);
        self.touch_status();
        if let Err(error) = self.check_account(&account, true).await {
            tracing::warn!(provider, added, "A provider account did not accept its key.");
            let message = self.account_message(provider, &error);
            if added {
                self.discard_added(&account).await;
            } else {
                let _ = self.context().set_account_key(provider, &account.id, previous.as_deref());
                self.start_account_check(account);
            }
            return Err(ProviderError::Other(message));
        }
        if added {
            self.account_added(provider, &account);
            self.touch_status();
        }
        Ok(account.id)
    }

    pub async fn connect_provider_account_now(
        &self,
        provider: &str,
        account_id: Option<&str>,
        open: OpenPage,
    ) -> Result<Value, ProviderError> {
        let added = account_id.is_none();
        let (_, mut ended) = self.connect_provider_account(provider, account_id, open, false).await?;
        if added {
            let runtime = self.arc();
            let target = provider.to_string();
            self.io.spawn(async move {
                let error = ended.wait_for(Option::is_some).await.ok().and_then(|value| value.clone()).flatten();
                if let Some(error) = error {
                    runtime.emit_error(&format!("{target}_account_sign_in_failed"), &ProviderError::Other(error), None, None);
                }
            });
        }
        Ok(self.status())
    }

    pub async fn sign_in_provider_account_on_host(
        &self,
        provider: &str,
        account_id: Option<&str>,
        open: OpenPage,
    ) -> Result<(), ProviderError> {
        self.cancel_provider_account_host_sign_in(provider).await;
        let (account_id, mut ended) = self.connect_provider_account(provider, account_id, open, true).await?;
        lock(&self.accounts.host_sign_ins).insert(provider.to_string(), account_id.clone());
        let error = ended.wait_for(Option::is_some).await.ok().and_then(|value| value.clone()).flatten();
        let mut host_sign_ins = lock(&self.accounts.host_sign_ins);
        if host_sign_ins.get(provider) == Some(&account_id) {
            host_sign_ins.remove(provider);
        }
        drop(host_sign_ins);
        match error {
            Some(error) => Err(ProviderError::Other(error)),
            None => Ok(()),
        }
    }

    pub async fn cancel_provider_account_host_sign_in(&self, provider: &str) {
        let account_id = lock(&self.accounts.host_sign_ins).remove(provider);
        if let Some(account_id) = account_id {
            self.cancel_provider_account_sign_in(provider, &account_id).await;
        }
    }

    pub async fn start_provider_account_code_login(&self, provider: &str, account_id: Option<&str>) -> Result<Value, ProviderError> {
        self.require_provider_on(provider)?;
        self.require_accounts(provider)?;
        if key_support(provider).is_some() {
            return Err(named("error.provider.accountNeedsKey", provider));
        }
        let cli = self.require_account_cli(provider)?;
        let flow = home_support(provider).and_then(|support| support.code_flow).ok_or_else(|| named("error.provider.noCodeSignIn", provider))?;
        // Antigravity reads the pasted code from a pipe, so it does not need a terminal (Linux only).
        let piped = home_support(provider).is_some_and(|support| support.acp_sign_in);
        if flow == CodeFlow::Paste && !piped && !cfg!(target_os = "linux") {
            return Err(failure(text("error.provider.codeLoginUnsupported")));
        }
        let (account, added) = self.new_or_stored(provider, account_id)?;
        if !added && is_key_account(&account) {
            return Err(named("error.provider.accountUsesKey", provider));
        }
        if let Err(error) = self.prepare_account_sign_in(&account, added, true).await {
            if added {
                self.discard_added(&account).await;
            }
            return Err(error);
        }
        let env = match self.account_environment(&account) {
            Ok(env) => env,
            Err(error) => {
                self.sign_in_not_started(&account, added, &error).await;
                return Err(error);
            }
        };
        let cli = self.account_cli(&account, cli);
        let started = si::start_cli_code_login(&self.io, provider, &cli, flow, piped, false, &env).await;
        let mut process = match started {
            Ok(process) => process,
            Err(error) => {
                self.sign_in_not_started(&account, added, &error).await;
                return Err(error);
            }
        };
        let prompt = process.prompt.take();
        let mut ended = self.track_sign_in(&account, added, true, process);
        let expires_at = now_ms() + si::CLI_LOGIN_TIMEOUT.as_millis() as f64;
        let found = match prompt {
            None => Ok(None),
            Some(mut prompt) => {
                let waited = async {
                    loop {
                        if let Some(found) = prompt.borrow_and_update().clone() {
                            return found;
                        }
                        if prompt.changed().await.is_err() {
                            return Err(text("error.provider.codeLoginNoLink"));
                        }
                    }
                };
                let finished = async {
                    let value = ended.wait_for(Option::is_some).await.ok().and_then(|value| value.clone()).flatten();
                    Err(value.unwrap_or_else(|| with_provider("error.provider.hostSignInEnded", provider)))
                };
                tokio::select! {
                    found = waited => found,
                    end = finished => end,
                }
            }
        };
        match found {
            Ok(None) => Ok(json!({ "accountId": account.id, "start": { "kind": "connected" } })),
            Ok(Some(prompt)) => Ok(json!({ "accountId": account.id, "start": si::prompt_json(&prompt, expires_at) })),
            Err(message) => {
                self.cancel_provider_account_sign_in(provider, &account.id).await;
                Err(ProviderError::Other(message))
            }
        }
    }

    pub fn submit_provider_account_code_login(&self, provider: &str, account_id: &str, code: &str) -> Result<(), ProviderError> {
        let not_waiting = || failure(text("error.provider.codeLoginNotWaiting"));
        if self.stored_account(provider, Some(account_id)).is_none() {
            return Err(not_waiting());
        }
        let value = si::normalize_pasted_code(code).map_err(failure)?;
        codebot_runtime::redaction::register_secret_value(&value, false);
        let sign_ins = lock(&self.accounts.sign_ins);
        let paste = sign_ins.get(account_id).and_then(|running| running.paste.as_ref()).ok_or_else(not_waiting)?;
        if paste.child.exited() {
            return Err(not_waiting());
        }
        paste.submitted.store(true, Ordering::SeqCst);
        let line = format!("{value}{}", if paste.piped { "\n" } else { "\r" });
        if !paste.child.write(line.into_bytes()) {
            return Err(not_waiting());
        }
        Ok(())
    }

    pub fn provider_account_code_login_status(&self, provider: &str, account_id: &str) -> Value {
        let ended = || json!({ "result": { "error": with_provider("error.provider.hostSignInEnded", provider) } });
        if !self.accounts_supported(provider) {
            return json!({ "result": { "error": with_provider("error.provider.accountsUnsupported", provider) } });
        }
        if let Some(running) = lock(&self.accounts.sign_ins).get(account_id) {
            return if running.code { json!({ "result": null }) } else { ended() };
        }
        match lock(&self.accounts.code_results).get(account_id) {
            Some(error) if error.is_some() || self.stored_account(provider, Some(account_id)).is_some() => {
                json!({ "result": { "error": error } })
            }
            _ => ended(),
        }
    }

    pub async fn cancel_provider_account_sign_in(&self, provider: &str, account_id: &str) {
        let Some(account) = self.stored_account(provider, Some(account_id)) else { return };
        let added = match lock(&self.accounts.sign_ins).get(account_id) {
            Some(running) => running.added,
            None => return,
        };
        tracing::info!(provider, account_id, added, "A provider account sign-in was canceled.");
        self.interrupt_account(account_id).await;
        if added {
            self.discard_added(&account).await;
        } else {
            self.accounts.set_state(account_id, "signed-out", None);
            self.touch_status();
        }
    }

    pub fn add_provider_instance(&self, provider: &str, label_text: Option<&str>) -> Result<String, ProviderError> {
        if key_support(provider).is_some() {
            return Err(named("error.provider.accountsUnsupported", provider));
        }
        let (account, _) = self.new_or_stored(provider, None)?;
        if let Some(label_text) = label_text.filter(|text| !text.is_empty()) {
            self.require_accounts(provider)?.rename(provider, &account.id, Some(label_text)).map_err(failure)?;
        }
        self.accounts.set_state(&account.id, "checking", None);
        self.touch_status();
        Ok(account.id)
    }

    pub fn provider_instance_changed(&self, provider: &str, account_id: &str) {
        let Some(account) = self.stored_account(provider, Some(account_id)) else { return };
        if self.accounts.state_of(&account.id).is_some_and(|known| known.state == "connecting") {
            return;
        }
        self.accounts.forget_usage(&account.id);
        self.start_account_check(account);
        self.touch_status();
    }

    pub fn rename_provider_account(&self, provider: &str, account_id: &str, label_text: Option<&str>) -> Result<(), ProviderError> {
        let store = self.require_accounts(provider)?;
        if account_id != DEFAULT_ACCOUNT && store.get(provider, account_id).is_none() {
            return Err(named("error.provider.accountNotFound", provider));
        }
        store.rename(provider, account_id, label_text).map_err(failure)?;
        self.touch_status();
        Ok(())
    }

    /// `order`: `None` leaves the saved order (an app without orders, or a change that is not about it), an empty list
    /// leaves it and ends the question about it, a list saves it. Turning the pool off also ends the question.
    ///
    /// `left_out` names the accounts whose requests cost money one by one too. The person adds one by taking it, and
    /// nothing else, from the list of a pool that is on ([`put_back`]); it goes to the end of the order.
    pub fn set_provider_account_pool(
        &self,
        provider: &str,
        enabled: bool,
        left_out: &[String],
        order: Option<&[String]>,
    ) -> Result<(), ProviderError> {
        let store = self.require_accounts(provider)?;
        let known: HashSet<String> =
            std::iter::once(DEFAULT_ACCOUNT.to_string()).chain(store.list(Some(provider)).into_iter().map(|account| account.id)).collect();
        let paid = self.paid_accounts(provider);
        let before = store.pool(provider);
        let added = before.as_ref().filter(|_| order.is_none()).and_then(|pool| put_back(&self.not_in_pool(provider, pool), left_out));
        let added = added.filter(|id| paid.contains(id));
        let mut paid_in = before.and_then(|pool| pool.paid_in).unwrap_or_default();
        paid_in.extend(added.clone());
        paid_in.retain(|id| !left_out.contains(id));
        let pool = enabled.then(|| AccountPool {
            left_out: left_out.iter().filter(|id| known.contains(*id) && !paid.contains(id)).cloned().collect(),
            paid_in: Some(paid_in),
        });
        store.set_pool(provider, pool).map_err(failure)?;
        let saved = store.pool_order(provider);
        let mut next = match order {
            Some(order) if !order.is_empty() => PoolOrder { order: self.complete_order(provider, order), ask: false },
            Some(_) => PoolOrder { ask: false, ..saved.clone() },
            None => PoolOrder { ask: saved.ask && enabled, ..saved.clone() },
        };
        if let Some(added) = added.filter(|_| !next.order.is_empty()) {
            next.order.retain(|id| *id != added);
            next.order = self.complete_order(provider, &next.order);
        }
        if next != saved {
            store.set_pool_order(provider, next).map_err(failure)?;
        }
        if !enabled {
            lock(&self.pool_in_use).remove(provider);
        }
        self.touch_status();
        Ok(())
    }

    pub fn set_live_voice_account(&self, account_id: Option<&str>) -> Result<(), ProviderError> {
        let store = self.require_accounts("codex")?;
        if let Some(account_id) = account_id.filter(|account| *account != DEFAULT_ACCOUNT) {
            let account = store.get("codex", account_id).ok_or_else(|| named("error.provider.accountNotFound", "codex"))?;
            if is_key_account(&account) {
                return Err(named("error.provider.accountUsesKey", "codex"));
            }
        }
        store.set_live_voice_account(account_id).map_err(failure)?;
        self.touch_status();
        Ok(())
    }

    pub async fn remove_provider_account(&self, provider: &str, account_id: &str) -> Result<(), ProviderError> {
        self.require_accounts(provider)?;
        if account_id == DEFAULT_ACCOUNT {
            return Err(named("error.provider.accountDefault", provider));
        }
        let account = self.stored_account(provider, Some(account_id)).ok_or_else(|| named("error.provider.accountNotFound", provider))?;
        self.interrupt_account(account_id).await;
        self.stop_account_clients(account_id).await;
        self.run_account_sign_out(&account).await;
        let store = self.account_store().ok_or_else(|| named("error.provider.accountsUnsupported", provider))?;
        store.remove(&account).map_err(failure)?;
        if key_support(provider).is_some()
            && let Err(message) = self.context().set_account_key(provider, account_id, None)
        {
            tracing::warn!(provider, message = shorten(&self.redact_mcp(&message)).as_str(), "Could not remove the key of a removed account.");
        }
        self.context().account_removed(provider, account_id).await;
        self.accounts.forget(account_id);
        self.touch_status();
        Ok(())
    }

    async fn run_account_sign_out(&self, account: &StoredAccount) {
        if is_key_account(account) {
            return;
        }
        let Some(argv) = home_support(&account.provider).and_then(|support| support.sign_out) else { return };
        let Some(cli) = self.state().cli.get(&account.provider).cloned() else { return };
        let Ok(mut env) = self.account_environment(account) else { return };
        if account.provider == "claude" && cli.source == CliSource::Managed {
            env.push(("DISABLE_AUTOUPDATER".into(), "1".into()));
        }
        let argv: Vec<String> = argv.iter().map(|argument| argument.to_string()).collect();
        let spawned = si::spawn_login(&self.io, &cli.executable, &argv, &si::login_env(&cli, &env));
        let Ok(spawned) = spawned else {
            tracing::warn!(provider = account.provider.as_str(), "A provider account did not sign out.");
            return;
        };
        let child = spawned.child;
        child.close_input();
        let ended = tokio::time::timeout(SIGN_OUT_TIMEOUT, child.wait()).await;
        if !matches!(ended, Ok(Some(0))) {
            child.stop().await;
            tracing::warn!(provider = account.provider.as_str(), "A provider account did not sign out.");
        }
    }

    async fn check_account(&self, account: &StoredAccount, after_sign_in: bool) -> Result<(), ProviderError> {
        let provider = account.provider.as_str();
        let generation = self.accounts.generation(&account.id);
        let replaced = || self.accounts.generation(&account.id) != generation;
        let cli = self.require_account_cli(provider)?;
        if self.accounts.state_of(&account.id).map(|known| known.state) != Some("connecting") {
            self.accounts.set_state(&account.id, "checking", None);
            self.touch_status();
        }
        if key_support(provider).is_some() {
            let Some(key) = self.context().account_key(provider, &account.id) else {
                return Err(ProviderError::SignIn(signed_out_message(provider)));
            };
            match check_cursor_key(&key).await {
                Ok(true) => {}
                Ok(false) => return Err(named("error.provider.accountKeyRefused", provider)),
                Err(_) => return Err(named("error.provider.accountKeyUnreachable", provider)),
            }
        }
        let wait = self.long_start_wait(provider);
        let (client, signed_in) = self.authenticate_account_client(account, &cli, Some(wait)).await?;
        if replaced() {
            client.client.stop().await;
            return Ok(());
        }
        let email = signed_in.get("email").and_then(Value::as_str).map(str::to_string);
        let organization = signed_in.get("organization").and_then(Value::as_str).map(str::to_string);
        if after_sign_in && let Some(email) = &email && self.login_taken(provider, &account.id, email, organization.as_deref()) {
            client.client.stop().await;
            self.accounts.forget_usage(&account.id);
            return Err(named("error.provider.accountAlreadyAdded", provider));
        }
        if !is_key_account(account)
            && drivers::reports_usage(provider)
            && let Ok(Some((limit, credits))) = read_client_limit(&client, provider).await
            && !replaced()
        {
            self.keep_account_usage(account, limit);
            self.keep_reset_credits(&account.id, credits);
        }
        let listed = catalog::read(&client, self.request_timeout, None)
            .await
            .ok()
            .map(|read| read.models.iter().map(|model| serde_json::to_value(model).unwrap_or(Value::Null)).collect::<Vec<_>>());
        client.client.stop().await;
        if replaced() {
            return Ok(());
        }
        let models_listed = listed.is_some();
        if let Some(listed) = listed {
            lock(&self.accounts.models).insert(account.id.clone(), listed);
        }
        let message = own_api_key_notice(&signed_in);
        let pays_per_use = drivers::pays_per_use(&signed_in);
        {
            let mut states = lock(&self.accounts.states);
            let entry = states.entry(account.id.clone()).or_default();
            entry.state = "connected";
            entry.email = email;
            entry.organization = organization;
            entry.message = message;
            entry.checked_at = Some(Instant::now());
            entry.pays_per_use = pays_per_use;
        }
        if !pays_per_use {
            self.no_longer_paid(provider, &account.id);
        }
        tracing::info!(provider, account_id = account.id.as_str(), "A provider account is connected.");
        self.touch_status();
        if models_listed {
            self.hooks().on_account_models_listed(provider, &account.id);
        }
        Ok(())
    }

    fn login_taken(&self, provider: &str, account_id: &str, email: &str, organization: Option<&str>) -> bool {
        let same = |other_email: Option<&str>, other_organization: Option<&str>| {
            other_email.is_some_and(|other| other.to_lowercase() == email.to_lowercase()) && other_organization == organization
        };
        let own = self.state().accounts.get(provider).cloned();
        if let Some(own) = own
            && same(own.get("email").and_then(Value::as_str), own.get("organization").and_then(Value::as_str))
        {
            return true;
        }
        let Some(store) = self.account_store() else { return false };
        let states = lock(&self.accounts.states);
        store.list(Some(provider)).iter().any(|other| {
            other.id != account_id
                && states.get(&other.id).is_some_and(|known| same(known.email.as_deref(), known.organization.as_deref()))
        })
    }

    fn keep_reset_credits(&self, account_id: &str, credits: Option<f64>) {
        let mut kept = lock(&self.accounts.reset_credits);
        match credits {
            Some(available) => kept.insert(account_id.to_string(), available),
            None => kept.remove(account_id),
        };
    }

    pub(super) async fn account_usage_resets(&self, provider: &str) -> Vec<Value> {
        if !self.accounts_supported(provider) {
            return Vec::new();
        }
        self.account_usage_limits(Some(provider)).await;
        let credits = lock(&self.accounts.reset_credits).clone();
        self.connected_accounts(provider)
            .into_iter()
            .filter_map(|account_id| {
                let available = *credits.get(&account_id)?;
                Some(json!({ "provider": provider, "accountId": account_id, "available": available }))
            })
            .collect()
    }

    pub(super) async fn reset_account_usage(
        &self,
        provider: &str,
        account_id: &str,
    ) -> Result<(String, Option<Value>), ProviderError> {
        let not_connected = || named("error.provider.usageResetNotConnected", provider);
        let account = self.stored_account(provider, Some(account_id)).filter(|account| account.id == account_id).ok_or_else(not_connected)?;
        if !self.connected_accounts(provider).iter().any(|id| id == account_id) {
            return Err(not_connected());
        }
        let cli = self.state().cli.get(provider).cloned().ok_or_else(not_connected)?;
        let running = lock(&self.accounts.clients)
            .values()
            .find(|client| client.account_id == account_id)
            .map(|client| Arc::clone(&client.client));
        let (client, own) = match running {
            Some(client) => (client, false),
            None => (self.authenticate_account_client(&account, &cli, None).await?.0, true),
        };
        let consumed = super::usage::consume_usage_reset(&client).await;
        let limit = match &consumed {
            Ok(_) => read_client_limit(&client, provider).await.ok().flatten().map(|(limit, credits)| {
                self.keep_account_usage(&account, limit);
                self.keep_reset_credits(&account.id, credits);
                self.kept_account_usage(&account.id)
            }),
            Err(_) => None,
        };
        if own {
            client.client.stop().await;
        }
        Ok((consumed?, limit.flatten()))
    }

    fn keep_account_usage(&self, account: &StoredAccount, mut limit: Value) {
        limit["id"] = json!(account.provider);
        limit["accountId"] = json!(account.id);
        limit["readAt"] = json!(super::usage::now_seconds());
        lock(&self.accounts.usage_failures).remove(&account.id);
        lock(&self.accounts.usage).insert(account.id.clone(), (limit, Instant::now()));
    }

    fn start_account_check(&self, account: StoredAccount) {
        if !lock(&self.accounts.checking).insert(account.id.clone()) {
            return;
        }
        let generation = self.accounts.generation(&account.id);
        let runtime = self.arc();
        self.fork(async move {
            let result = runtime.check_account(&account, false).await;
            lock(&runtime.accounts.checking).remove(&account.id);
            if runtime.accounts.generation(&account.id) != generation {
                return;
            }
            if let Err(error) = result {
                let signed_out = matches!(error, ProviderError::SignIn(_));
                let message = if signed_out {
                    signed_out_message(&account.provider)
                } else {
                    runtime.account_message(&account.provider, &error)
                };
                runtime.accounts.set_state(&account.id, if signed_out { "signed-out" } else { "error" }, Some(message));
                runtime.touch_status();
            }
        });
    }

    pub(super) fn check_all_accounts(&self, provider: &str) {
        if !self.accounts_supported(provider) {
            return;
        }
        let Some(store) = self.account_store() else { return };
        self.ensure_key_account(provider);
        for account in store.list(Some(provider)) {
            if lock(&self.accounts.sign_ins).contains_key(&account.id) || lock(&self.accounts.checking).contains(&account.id) {
                continue;
            }
            let fresh = self
                .accounts
                .state_of(&account.id)
                .and_then(|known| known.checked_at)
                .is_some_and(|checked| checked.elapsed() < ACCOUNT_CHECK_TTL);
            if !fresh {
                self.start_account_check(account);
            }
        }
    }

    fn found_signed_out(&self, account: &StoredAccount) -> Option<String> {
        if lock(&self.accounts.sign_ins).contains_key(&account.id) {
            return None;
        }
        let message = signed_out_message(&account.provider);
        self.accounts.set_state(&account.id, "signed-out", Some(message.clone()));
        self.touch_status();
        Some(message)
    }

    /// `#reportTurnSignedOut(client, params)`: a turn on an added account failed because its sign-in ended.
    pub(super) fn turn_signed_out(&self, client: &Arc<ClientHandle>) {
        let account_id =
            lock(&self.accounts.clients).values().find(|own| own.client.id == client.id).map(|own| own.account_id.clone());
        if let Some(account) = self.stored_account(client.provider(), account_id.as_deref()) {
            self.found_signed_out(&account);
        }
    }

    pub async fn account_usage_limits_of_all(&self) -> Vec<Value> {
        self.account_usage_limits(None).await
    }

    pub(super) async fn account_usage_limits(&self, only: Option<&str>) -> Vec<Value> {
        let mut limits = Vec::new();
        for provider in ["codex", "claude", "grok", "antigravity"] {
            if only.is_some_and(|only| only != provider) || !self.accounts_supported(provider) || !drivers::reports_usage(provider) {
                continue;
            }
            for account in self.account_store().map(|store| store.list(Some(provider))).unwrap_or_default() {
                if is_key_account(&account) {
                    continue;
                }
                let state = self.accounts.state_of(&account.id).map(|known| known.state).unwrap_or_default();
                if state == "connected" {
                    limits.extend(self.read_account_usage(&account).await);
                } else if state == "checking" || state == "error" {
                    let kept = self.kept_account_usage(&account.id).filter(|limit| !super::usage::usage_window_has_reset(limit));
                    limits.extend(kept.or_else(|| (state == "error").then(|| read_failed_account(&account))));
                }
            }
        }
        limits
    }

    fn running_account_client(&self, account_id: &str) -> Option<Arc<ClientHandle>> {
        lock(&self.accounts.clients).values().find(|client| client.account_id == account_id).map(|client| Arc::clone(&client.client))
    }

    fn account_read_waits(&self, account_id: &str) -> bool {
        lock(&self.accounts.usage_failures).get(account_id).is_some_and(|failed| failed.elapsed() < ACCOUNT_USAGE_RETRY)
    }

    /// `usageFor(provider, accountId, model)`: the running process of the account answers, else its last reading.
    pub(super) async fn account_usage_for(&self, account: &StoredAccount, model: &str) -> Result<Value, ProviderError> {
        let Some(client) = self.running_account_client(&account.id) else {
            let kept = self.kept_account_usage(&account.id).and_then(|kept| limit_for_model(&kept, model));
            return Ok(json!({ "limits": kept.into_iter().collect::<Vec<_>>() }));
        };
        if self.account_read_waits(&account.id) {
            return Ok(no_limits());
        }
        let read = read_rate_limits(&client, &account.provider, Some(model)).await;
        let mut failures = lock(&self.accounts.usage_failures);
        match &read {
            Ok(_) => failures.remove(&account.id),
            Err(_) => failures.insert(account.id.clone(), Instant::now()),
        };
        Ok(usage_of_client(&read?, &account.provider, Some(model)))
    }

    async fn read_account_usage(&self, account: &StoredAccount) -> Option<Value> {
        let kept = lock(&self.accounts.usage).get(&account.id).cloned();
        if let Some((limit, read_at)) = &kept
            && read_at.elapsed() < ACCOUNT_USAGE_TTL
        {
            return Some(limit.clone());
        }
        if !lock(&self.accounts.usage_reads).insert(account.id.clone()) {
            return kept.map(|(limit, _)| limit);
        }
        let running = self.running_account_client(&account.id);
        let leaves_session = !usage_stays_in_session(&account.provider);
        let waiting = self.account_read_waits(&account.id);
        // Not in the `match`: the state lock would stay held while the account client starts, which takes it too.
        let cli = self.state().cli.get(&account.provider).cloned();
        let read = match running {
            _ if waiting => Err(()),
            Some(client) => read_client_limit(&client, &account.provider).await,
            None if leaves_session => Err(()),
            None => match cli {
                Some(cli) => match self.authenticate_account_client(account, &cli, None).await {
                    Ok((client, _)) => {
                        let limit = read_client_limit(&client, &account.provider).await;
                        client.client.stop().await;
                        limit
                    }
                    Err(_) => Err(()),
                },
                None => Err(()),
            },
        };
        if read.is_err() && !waiting && !leaves_session {
            tracing::warn!(provider = account.provider.as_str(), account_id = account.id.as_str(), "Could not read provider account usage.");
            lock(&self.accounts.usage_failures).insert(account.id.clone(), Instant::now());
        }
        lock(&self.accounts.usage_reads).remove(&account.id);
        match read {
            Ok(Some((limit, credits))) => {
                self.keep_account_usage(account, limit);
                self.keep_reset_credits(&account.id, credits);
                self.kept_account_usage(&account.id)
            }
            Ok(None) => kept.map(|(limit, _)| limit),
            Err(()) => kept
                .map(|(limit, _)| limit)
                .filter(|limit| !super::usage::usage_window_has_reset(limit))
                .or_else(|| Some(read_failed_account(account))),
        }
    }

    /// The identity of a sign-in, equal on each computer, without its email address or organization.
    pub(super) fn usage_account_key(&self, provider: &str, account_id: Option<&str>) -> Option<String> {
        let (email, organization) = match account_id.filter(|account| *account != DEFAULT_ACCOUNT) {
            Some(account_id) => {
                let known = self.accounts.state_of(account_id)?;
                (known.email?, known.organization)
            }
            None => {
                let own = self.state().accounts.get(provider).cloned()?;
                let field = |key: &str| own.get(key).and_then(Value::as_str).map(str::to_string);
                (field("email")?, field("organization"))
            }
        };
        Some(account_key(provider, &email, organization.as_deref()))
    }

    pub(super) fn agent_account(&self, agent: &Value) -> Option<StoredAccount> {
        let provider = provider_for_agent(agent);
        self.stored_account(&provider, agent_account_id(agent).as_deref())
    }

    pub(super) fn account_client_of(&self, agent_id: &str) -> Option<Arc<ClientHandle>> {
        let mut clients = lock(&self.accounts.clients);
        let client = clients.get_mut(agent_id)?;
        client.last_used = Instant::now();
        Some(Arc::clone(&client.client))
    }

    pub(super) fn has_account_client(&self, agent_id: &str) -> bool {
        lock(&self.accounts.clients).contains_key(agent_id)
    }

    /// The agent has an own process, or one starts.
    pub(super) fn has_or_starts_own_process(&self, agent_id: &str) -> bool {
        self.has_account_client(agent_id) || self.accounts.is_starting(agent_id)
    }

    /// Ends the agent's own process, after its start (`#awaitConfinedStart(agentId)`).
    pub(super) async fn end_own_process(&self, agent_id: &str) {
        let _started = self.accounts.start_of(agent_id).lock_owned().await;
        self.stop_agent_account_client(agent_id).await;
    }

    pub(super) async fn stop_agent_account_client(&self, agent_id: &str) {
        let removed = lock(&self.accounts.clients).remove(agent_id);
        if let Some(removed) = removed {
            self.stop_account_client(removed).await;
        }
    }

    pub(super) fn account_client_exited(&self, client: &Arc<ClientHandle>, error: &ProviderError) -> bool {
        let agent_id = {
            let mut clients = lock(&self.accounts.clients);
            let Some(agent_id) = clients.iter().find(|(_, current)| current.client.id == client.id).map(|(agent, _)| agent.clone())
            else {
                return false;
            };
            clients.remove(&agent_id);
            agent_id
        };
        if self.hooks().is_stopping() {
            return true;
        }
        let stopping = Arc::clone(client);
        self.fork(async move { stopping.client.stop().await });
        self.hooks().unload_client_threads(client);
        self.hooks().on_agent_client_lost(&agent_id, client);
        let provider = client.provider().to_string();
        let error = ProviderError::Other(self.redact_mcp(&error.message()));
        self.emit_provider_error(&provider, "exited", &error, Some(&agent_id));
        true
    }

    pub(super) async fn release_idle_account_clients(&self) {
        let hooks = self.hooks();
        let mut idle: Vec<String> = Vec::new();
        for (agent, client) in lock(&self.accounts.clients).iter_mut() {
            let (works, can_release) = (hooks.is_agent_busy(agent), client.client.client.can_release_process());
            if account_client_is_idle(client.last_used.elapsed(), works, can_release) {
                idle.push(agent.clone());
            } else if works || can_release == Some(false) {
                client.last_used = Instant::now();
            }
        }
        for agent in idle {
            tracing::info!(agent_id = agent.as_str(), "Stopped an idle provider account CLI.");
            self.stop_agent_account_client(&agent).await;
        }
    }

    pub(super) fn dispose_accounts(&self) -> Vec<Arc<ClientHandle>> {
        let running: Vec<RunningSignIn> = lock(&self.accounts.sign_ins).drain().map(|(_, running)| running).collect();
        self.io.spawn(async move {
            for running in running {
                end_sign_in(running, None).await;
            }
        });
        lock(&self.accounts.clients).drain().map(|(_, client)| client.client).collect()
    }

    /// `poolMembers(provider, model, personal)`: the accounts of the pool with the windows that count for the model. The
    /// pool of a person has only accounts with a plan.
    pub(super) fn pool_candidates(&self, provider: &str, model: &str, personal: bool) -> Vec<(String, Option<Value>)> {
        let Some(store) = self.account_store().filter(|_| self.accounts_supported(provider)) else { return Vec::new() };
        let left_out = if personal {
            self.paid_accounts(provider)
        } else {
            let Some(pool) = store.pool(provider) else { return Vec::new() };
            self.not_in_pool(provider, &pool)
        };
        let own_sign_in = {
            let state = self.state();
            (state.has_client(provider) || state.released.contains(provider))
                && state.row(provider).as_ref().and_then(st::row_state) == Some("available")
        };
        let mut members = Vec::new();
        if own_sign_in {
            members.push((DEFAULT_ACCOUNT.to_string(), self.kept_own_usage(provider)));
        }
        for account_id in self.plan_accounts(provider) {
            let reading = self.kept_account_usage(&account_id);
            members.push((account_id, reading));
        }
        let mut members = members_for_model(members, model);
        members.retain(|(account_id, _)| !left_out.contains(account_id));
        members
    }
}

/// The account that `now` does not leave out any more, when that is the one change. A list with another change is about
/// other accounts, and it can come from a page that did not know yet that the requests of an account cost money.
fn put_back(before: &[String], now: &[String]) -> Option<String> {
    let mut back = before.iter().filter(|id| !now.contains(id));
    let first = back.next()?;
    (back.next().is_none() && now.iter().all(|id| before.contains(id))).then(|| first.clone())
}

/// When one account has its own windows for the model, an account whose windows are only for other models is left out.
fn members_for_model(members: Vec<(String, Option<Value>)>, model: &str) -> Vec<(String, Option<Value>)> {
    let members: Vec<(String, Option<Value>, bool)> = members
        .into_iter()
        .map(|(account_id, reading)| {
            let named = reading.as_ref().is_some_and(names_models);
            (account_id, reading.and_then(|limit| limit_for_model(&limit, model)), named)
        })
        .collect();
    let one_has_the_model = members.iter().any(|(_, windows, named)| *named && windows.is_some());
    members
        .into_iter()
        .filter(|(_, windows, named)| !(one_has_the_model && *named && windows.is_none()))
        .map(|(account_id, windows, _)| (account_id, windows))
        .collect()
}

async fn end_sign_in(running: RunningSignIn, result: Option<Option<String>>) {
    if let Some(task) = running.task {
        task.abort();
    }
    if let Some(child) = &running.child {
        child.stop().await;
    }
    for folder in &running.folders {
        let _ = std::fs::remove_dir_all(folder);
    }
    let value = result.unwrap_or_else(|| Some(with_provider("error.provider.hostSignInEnded", &running.provider)));
    running.ended.send_replace(Some(value));
}

fn read_failed_account(account: &StoredAccount) -> Value {
    json!({ "id": account.provider, "accountId": account.id, "primary": null, "secondary": null, "readFailed": true })
}

fn account_key(provider: &str, email: &str, organization: Option<&str>) -> String {
    use sha2::{Digest, Sha256};
    let identity = [provider, &email.trim().to_lowercase(), organization.unwrap_or_default()].join("\u{0}");
    Sha256::digest(identity.as_bytes())[..8].iter().map(|byte| format!("{byte:02x}")).collect()
}

/// `Ok(None)`: the account reports no limit. `Err`: the read failed.
async fn read_client_limit(client: &Arc<ClientHandle>, provider: &str) -> Result<Option<(Value, Option<f64>)>, ()> {
    let model = default_usage_model(provider);
    let params = if provider == "codex" { json!({}) } else { model.as_ref().map(|model| json!({ "model": model })).unwrap_or_else(|| json!({})) };
    let answer = tokio::time::timeout(ACCOUNT_USAGE_READ_TIMEOUT, client.client.request("account/rateLimits/read", params, None)).await;
    let rate_limits = answer.map_err(|_| ())?.map_err(|_| ())?;
    let credits = rate_limits.get("rateLimitResetCredits").and_then(|credits| credits.get("availableCount")).and_then(Value::as_f64);
    let usage = normalize_account_usage(&rate_limits, if provider == "codex" { None } else { model.as_deref() });
    let first = usage["limits"].get(0).filter(|first| !first["primary"].is_null() || !first["secondary"].is_null()).cloned();
    Ok(first.map(|first| (first, credits)))
}


/// Whether the idle check may stop the CLI of an agent's own account: it was not used for [`PROVIDER_IDLE_RELEASE`], the
/// agent runs no turn, and the CLI does not say that it still has work (`canReleaseProcess`: background subagents or
/// commands of a thread whose turn ended), as for a shared provider CLI (`#releaseIdleProviders`).
fn account_client_is_idle(unused: Duration, agent_busy: bool, can_release: Option<bool>) -> bool {
    unused >= PROVIDER_IDLE_RELEASE && !agent_busy && can_release != Some(false)
}

#[cfg(test)]
mod tests {
    use super::{PROVIDER_IDLE_RELEASE, account_client_is_idle, account_key, own_api_key_notice};
    use serde_json::json;

    /// Before, the note was on the key that the person saved in CodeBot, and never on the one that they did not know of.
    #[test]
    fn a_key_in_the_settings_of_claude_code_is_told() {
        let notice = |kind: &str| own_api_key_notice(json!({ "type": kind }).as_object().unwrap());
        assert!(notice("claude-cli-api-key").is_some_and(|text| text.contains("not to your Claude plan")));
        assert_eq!((notice("claude-api-key"), notice("claude")), (None, None));
    }

    /// The CLI of an agent's own account holds the background subagents of a thread whose turn ended. The idle check
    /// stopped it after 10 minutes, because only a running turn counted.
    #[test]
    fn an_account_cli_with_background_work_is_not_idle() {
        assert!(account_client_is_idle(PROVIDER_IDLE_RELEASE, false, Some(true)));
        assert!(account_client_is_idle(PROVIDER_IDLE_RELEASE, false, None));
        assert!(!account_client_is_idle(PROVIDER_IDLE_RELEASE, false, Some(false)));
        assert!(!account_client_is_idle(PROVIDER_IDLE_RELEASE, true, Some(true)));
        assert!(!account_client_is_idle(PROVIDER_IDLE_RELEASE / 2, false, Some(true)));
    }

    #[test]
    fn an_account_key_is_the_same_on_each_computer_and_hides_the_email() {
        let key = account_key("claude", "Person@Example.com ", Some("org"));
        assert_eq!(key, account_key("claude", "person@example.com", Some("org")));
        assert_ne!(key, account_key("claude", "person@example.com", Some("other")));
        assert_ne!(key, account_key("codex", "person@example.com", Some("org")));
        assert_eq!(key.len(), 16);
    }
}
