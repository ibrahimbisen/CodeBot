use super::sign_in::{self as si, CliProcess, CodeFlow, LoginChild, OpenPage, PasteInput};
use super::*;
use crate::providers::account_store::{AccountPool, AccountStore, DEFAULT_ACCOUNT, MAX_PROVIDER_ACCOUNTS, StoredAccount};
use std::path::PathBuf;
use std::sync::OnceLock;

const ACCOUNT_CHECK_TTL: Duration = Duration::from_millis(5 * 60_000);
const SIGN_OUT_TIMEOUT: Duration = Duration::from_millis(30_000);
const ACCOUNT_USAGE_TTL: Duration = Duration::from_millis(4 * 60_000);
const ACCOUNT_USAGE_READ_TIMEOUT: Duration = Duration::from_millis(15_000);

#[derive(Clone, Copy)]
struct HomeSupport {
    home_variable: &'static str,
    code_flow: Option<CodeFlow>,
    sign_out: Option<&'static [&'static str]>,
}

fn home_support(provider: &str) -> Option<HomeSupport> {
    match provider {
        "codex" => Some(HomeSupport { home_variable: "CODEX_HOME", code_flow: Some(CodeFlow::Device), sign_out: Some(&["logout"]) }),
        "claude" => Some(HomeSupport {
            home_variable: "CLAUDE_CONFIG_DIR",
            code_flow: Some(CodeFlow::Paste),
            sign_out: Some(&["auth", "logout"]),
        }),
        "grok" => Some(HomeSupport { home_variable: "GROK_HOME", code_flow: Some(CodeFlow::Device), sign_out: None }),
        _ => None,
    }
}

pub fn provider_has_accounts(provider: &str) -> bool {
    home_support(provider).is_some()
}

#[derive(Clone, Default)]
struct AccountState {
    state: &'static str,
    email: Option<String>,
    organization: Option<String>,
    message: Option<String>,
    checked_at: Option<Instant>,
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
    usage_reads: Mutex<HashSet<String>>,
    clients: Mutex<HashMap<String, AccountClient>>,
    host_sign_ins: Mutex<HashMap<String, String>>,
    starts: tokio::sync::Mutex<()>,
    next_run: AtomicU64,
}

struct AccountContext {
    inner: Arc<dyn ProviderContext>,
    provider: String,
    env: Vec<(String, String)>,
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
        self.inner.provider_environment(provider)
    }
    fn account_environment(&self) -> Vec<(String, String)> {
        self.env.clone()
    }
    fn claude_user_setup(&self) -> Arc<dyn Fn() -> bool + Send + Sync> {
        self.inner.claude_user_setup()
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
    fn redact_mcp(&self, text: &str) -> String {
        self.inner.redact_mcp(text)
    }
    fn bundled_executable(&self, cli_provider: &str) -> Option<String> {
        self.inner.bundled_executable(cli_provider)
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

    fn forget(&self, account_id: &str) {
        lock(&self.states).remove(account_id);
        lock(&self.code_results).remove(account_id);
        lock(&self.usage).remove(account_id);
    }
}

impl ProviderRuntime {
    pub fn set_accounts_folder(&self, user_data: &std::path::Path) {
        let _ = self.accounts.store.set(Arc::new(AccountStore::load(user_data)));
    }

    fn account_store(&self) -> Option<Arc<AccountStore>> {
        self.accounts.store.get().cloned()
    }

    fn accounts_supported(&self, provider: &str) -> bool {
        home_support(provider).is_some() && self.account_store().is_some()
    }

    pub(super) fn stored_account(&self, provider: &str, account_id: Option<&str>) -> Option<StoredAccount> {
        let account_id = account_id.filter(|account| !account.is_empty() && *account != DEFAULT_ACCOUNT)?;
        if !self.accounts_supported(provider) {
            return None;
        }
        self.account_store()?.get(provider, account_id)
    }

    fn account_environment(&self, account: &StoredAccount) -> Result<Vec<(String, String)>, ProviderError> {
        let support = home_support(&account.provider).ok_or_else(|| named("error.provider.accountsUnsupported", &account.provider))?;
        let store = self.account_store().ok_or_else(|| named("error.provider.accountsUnsupported", &account.provider))?;
        let home = store.home(account).map_err(failure)?;
        Ok(vec![(support.home_variable.to_string(), home.display().to_string())])
    }

    pub(super) fn account_rows(&self, provider: &str, default_email: Value) -> Option<Vec<Value>> {
        if !self.accounts_supported(provider) {
            return None;
        }
        let store = self.account_store()?;
        let states = lock(&self.accounts.states);
        let mut rows = vec![json!({
            "id": DEFAULT_ACCOUNT,
            "label": store.default_label(provider),
            "email": default_email,
            "state": "connected",
            "message": null,
        })];
        for account in store.list(Some(provider)) {
            let known = states.get(&account.id);
            rows.push(json!({
                "id": account.id,
                "label": account.label,
                "email": known.and_then(|known| known.email.clone()),
                "state": known.map(|known| known.state).filter(|state| !state.is_empty()).unwrap_or("checking"),
                "message": known.and_then(|known| known.message.clone()),
            }));
        }
        Some(rows)
    }

    pub(super) fn account_pool_value(&self, provider: &str) -> Option<Value> {
        if !self.accounts_supported(provider) {
            return None;
        }
        let pool = self.account_store()?.pool(provider)?;
        Some(json!({ "leftOut": pool.left_out, "inUse": self.pool_in_use(provider) }))
    }

    pub(super) fn client_context(&self, provider: &str, account_id: Option<&str>) -> Result<Arc<dyn ProviderContext>, ProviderError> {
        let Some(account) = self.stored_account(provider, account_id) else { return Ok(self.context()) };
        Ok(Arc::new(AccountContext { inner: self.context(), provider: account.provider.clone(), env: self.account_environment(&account)? }))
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
        let stopped: Vec<AccountClient> = {
            let mut clients = lock(&self.accounts.clients);
            let agents: Vec<String> =
                clients.iter().filter(|(_, client)| client.account_id == account_id).map(|(agent, _)| agent.clone()).collect();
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
        let context: Arc<dyn ProviderContext> = Arc::new(AccountContext {
            inner: self.context(),
            provider: account.provider.clone(),
            env: self.account_environment(account)?,
        });
        self.authenticate_client_in(&account.provider, cli, start_timeout, context).await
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
            lock(&self.accounts.usage).remove(&account.id);
        }
        if code {
            lock(&self.accounts.code_results).remove(&account.id);
        }
        self.accounts.set_state(&account.id, "connecting", None);
        self.touch_status();
        Ok(())
    }

    async fn discard_added(&self, account: &StoredAccount) {
        self.run_account_sign_out(account).await;
        if let Some(store) = self.account_store()
            && let Err(message) = store.remove(account)
        {
            tracing::warn!(provider = account.provider.as_str(), message = message.as_str(), "Could not remove a provider account.");
        }
        self.accounts.forget(&account.id);
        self.touch_status();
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
        let cli = self.require_account_cli(provider)?;
        let (account, added) = self.new_or_stored(provider, account_id)?;
        if let Err(error) = self.prepare_account_sign_in(&account, added, false).await {
            if added {
                self.discard_added(&account).await;
            }
            return Err(error);
        }
        let env = self.account_environment(&account)?;
        let capture = on_host || provider == "claude";
        let spawned = si::spawn_cli_sign_in(&self.io, provider, &cli, "global", capture.then_some(open), &env).await;
        let process = match spawned {
            Ok(process) => process,
            Err(error) => {
                if added {
                    self.discard_added(&account).await;
                } else {
                    self.accounts.set_state(&account.id, "error", Some(self.account_message(provider, &error)));
                    self.touch_status();
                }
                return Err(error);
            }
        };
        let ended = self.track_sign_in(&account, added, false, process);
        Ok((account.id, ended))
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
        let cli = self.require_account_cli(provider)?;
        let flow = home_support(provider).and_then(|support| support.code_flow).ok_or_else(|| named("error.provider.noCodeSignIn", provider))?;
        if flow == CodeFlow::Paste && !cfg!(target_os = "linux") {
            return Err(failure(text("error.provider.codeLoginUnsupported")));
        }
        let (account, added) = self.new_or_stored(provider, account_id)?;
        if let Err(error) = self.prepare_account_sign_in(&account, added, true).await {
            if added {
                self.discard_added(&account).await;
            }
            return Err(error);
        }
        let env = self.account_environment(&account)?;
        let started = si::start_cli_code_login(&self.io, provider, &cli, flow, false, false, &env).await;
        let mut process = match started {
            Ok(process) => process,
            Err(error) => {
                if added {
                    self.discard_added(&account).await;
                } else {
                    self.accounts.set_state(&account.id, "error", Some(self.account_message(provider, &error)));
                    self.touch_status();
                }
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

    pub fn rename_provider_account(&self, provider: &str, account_id: &str, label_text: Option<&str>) -> Result<(), ProviderError> {
        let store = self.require_accounts(provider)?;
        if account_id != DEFAULT_ACCOUNT && store.get(provider, account_id).is_none() {
            return Err(named("error.provider.accountNotFound", provider));
        }
        store.rename(provider, account_id, label_text).map_err(failure)?;
        self.touch_status();
        Ok(())
    }

    pub fn set_provider_account_pool(&self, provider: &str, enabled: bool, left_out: &[String]) -> Result<(), ProviderError> {
        let store = self.require_accounts(provider)?;
        let known: HashSet<String> =
            std::iter::once(DEFAULT_ACCOUNT.to_string()).chain(store.list(Some(provider)).into_iter().map(|account| account.id)).collect();
        let pool = enabled.then(|| AccountPool { left_out: left_out.iter().filter(|id| known.contains(*id)).cloned().collect() });
        store.set_pool(provider, pool).map_err(failure)?;
        if !enabled {
            lock(&self.pool_in_use).remove(provider);
        }
        self.touch_status();
        Ok(())
    }

    pub fn set_live_voice_account(&self, account_id: Option<&str>) -> Result<(), ProviderError> {
        let store = self.require_accounts("codex")?;
        if let Some(account_id) = account_id.filter(|account| *account != DEFAULT_ACCOUNT)
            && store.get("codex", account_id).is_none()
        {
            return Err(named("error.provider.accountNotFound", "codex"));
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
        self.accounts.forget(account_id);
        self.touch_status();
        Ok(())
    }

    async fn run_account_sign_out(&self, account: &StoredAccount) {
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
        let cli = self.require_account_cli(provider)?;
        if self.accounts.state_of(&account.id).map(|known| known.state) != Some("connecting") {
            self.accounts.set_state(&account.id, "checking", None);
            self.touch_status();
        }
        let wait = self.long_start_wait(provider);
        let (client, signed_in) = self.authenticate_account_client(account, &cli, Some(wait)).await?;
        let email = signed_in.get("email").and_then(Value::as_str).map(str::to_string);
        let organization = signed_in.get("organization").and_then(Value::as_str).map(str::to_string);
        if after_sign_in && let Some(email) = &email && self.login_taken(provider, &account.id, email, organization.as_deref()) {
            client.client.stop().await;
            lock(&self.accounts.usage).remove(&account.id);
            return Err(named("error.provider.accountAlreadyAdded", provider));
        }
        if drivers::reports_usage(provider)
            && let Some(limit) = read_client_limit(&client, provider).await
        {
            self.keep_account_usage(account, limit);
        }
        client.client.stop().await;
        {
            let mut states = lock(&self.accounts.states);
            let entry = states.entry(account.id.clone()).or_default();
            entry.state = "connected";
            entry.email = email;
            entry.organization = organization;
            entry.message = None;
            entry.checked_at = Some(Instant::now());
        }
        tracing::info!(provider, account_id = account.id.as_str(), "A provider account is connected.");
        self.touch_status();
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

    fn keep_account_usage(&self, account: &StoredAccount, mut limit: Value) {
        limit["id"] = json!(account.provider);
        limit["accountId"] = json!(account.id);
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
                    with_provider("error.provider.accountSignedOut", &account.provider)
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
        let message = with_provider("error.provider.accountSignedOut", &account.provider);
        self.accounts.set_state(&account.id, "signed-out", Some(message.clone()));
        self.touch_status();
        Some(message)
    }

    pub async fn account_usage_limits_of_all(&self) -> Vec<Value> {
        self.account_usage_limits(None).await
    }

    pub(super) async fn account_usage_limits(&self, only: Option<&str>) -> Vec<Value> {
        let mut limits = Vec::new();
        for provider in ["codex", "claude", "grok"] {
            if only.is_some_and(|only| only != provider) || !self.accounts_supported(provider) || !drivers::reports_usage(provider) {
                continue;
            }
            for account_id in self.connected_accounts(provider) {
                let Some(account) = self.stored_account(provider, Some(&account_id)) else { continue };
                if let Some(limit) = self.read_account_usage(&account).await {
                    limits.push(limit);
                }
            }
        }
        limits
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
        let running = lock(&self.accounts.clients)
            .values()
            .find(|client| client.account_id == account.id)
            .map(|client| Arc::clone(&client.client));
        let read = match running {
            Some(client) => read_client_limit(&client, &account.provider).await,
            None => match self.state().cli.get(&account.provider).cloned() {
                Some(cli) => match self.authenticate_account_client(account, &cli, None).await {
                    Ok((client, _)) => {
                        let limit = read_client_limit(&client, &account.provider).await;
                        client.client.stop().await;
                        limit
                    }
                    Err(_) => None,
                },
                None => None,
            },
        };
        lock(&self.accounts.usage_reads).remove(&account.id);
        match read {
            Some(limit) => {
                self.keep_account_usage(account, limit);
                self.kept_account_usage(&account.id)
            }
            None => kept.map(|(limit, _)| limit),
        }
    }

    fn account_client_key(&self, provider: &str, account_id: &str) -> String {
        let state = self.state();
        let cli = state.cli.get(provider);
        format!(
            "{}|{}|{}|{account_id}",
            cli.map(|cli| cli.executable.as_str()).unwrap_or_default(),
            cli.map(|cli| cli.version.as_str()).unwrap_or_default(),
            state.activations.get(provider).copied().unwrap_or(0)
        )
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

    pub(super) fn account_client_matches(&self, agent: &Value) -> Option<bool> {
        let agent_id = agent_id_of(agent);
        let (account_id, key) = {
            let clients = lock(&self.accounts.clients);
            let current = clients.get(&agent_id)?;
            (current.account_id.clone(), current.key.clone())
        };
        let account = self.agent_account(agent)?;
        Some(account.id == account_id && key == self.account_client_key(&account.provider, &account.id))
    }

    pub(super) fn has_account_client(&self, agent_id: &str) -> bool {
        lock(&self.accounts.clients).contains_key(agent_id)
    }

    pub(super) async fn stop_agent_account_client(&self, agent_id: &str) {
        let removed = lock(&self.accounts.clients).remove(agent_id);
        if let Some(removed) = removed {
            self.stop_account_client(removed).await;
        }
    }

    pub(super) async fn ensure_account_client(&self, agent: &Value, account: StoredAccount) -> Result<SharedClient, ProviderError> {
        let _starting = self.accounts.starts.lock().await;
        let agent_id = agent_id_of(agent);
        let provider = account.provider.clone();
        let key = self.account_client_key(&provider, &account.id);
        let current = lock(&self.accounts.clients).get(&agent_id).map(|current| (current.key.clone(), Arc::clone(&current.client)));
        if let Some((current_key, client)) = current {
            if current_key == key && !self.must_replace(&client).await {
                return Ok(self.account_client_of(&agent_id).map(|client| client.shared()).unwrap_or_else(|| client.shared()));
            }
            self.stop_agent_account_client(&agent_id).await;
        }
        let cli = self.state().cli.get(&provider).cloned().ok_or_else(|| named("error.provider.cliNotReady", &provider))?;
        let disposals = self.state().disposals;
        let wait = self.long_start_wait(&provider);
        let (client, _) = self.authenticate_account_client(&account, &cli, Some(wait)).await.map_err(|error| match error {
            ProviderError::SignIn(message) if message == self.no_account_message(&provider) => {
                ProviderError::SignIn(self.found_signed_out(&account).unwrap_or(message))
            }
            other => other,
        })?;
        if self.disposed(disposals) || self.hooks().is_stopping() {
            client.client.stop().await;
            return Err(named("error.provider.stoppedBeforeAgentProcess", &provider));
        }
        lock(&self.accounts.clients).insert(
            agent_id.clone(),
            AccountClient { account_id: account.id.clone(), key, client: Arc::clone(&client), last_used: Instant::now() },
        );
        self.state().compaction_modes.insert(provider.clone(), compaction_mode(&client));
        tracing::info!(provider = provider.as_str(), agent_id = agent_id.as_str(), "Started an agent's own provider process.");
        Ok(client.shared())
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
        let provider = client.provider().to_string();
        let error = ProviderError::Other(self.redact_mcp(&error.message()));
        self.emit_provider_error(&provider, "exited", &error, Some(&agent_id));
        true
    }

    pub(super) async fn release_idle_account_clients(&self) {
        let hooks = self.hooks();
        let idle: Vec<String> = lock(&self.accounts.clients)
            .iter()
            .filter(|(agent, client)| client.last_used.elapsed() >= PROVIDER_IDLE_RELEASE && !hooks.is_agent_busy(agent))
            .map(|(agent, _)| agent.clone())
            .collect();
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

    pub(super) fn pool_candidates(&self, provider: &str) -> Vec<(String, Option<Value>)> {
        let Some(pool) = self.account_store().filter(|_| self.accounts_supported(provider)).and_then(|store| store.pool(provider)) else {
            return Vec::new();
        };
        let own_sign_in = {
            let state = self.state();
            (state.has_client(provider) || state.released.contains(provider))
                && state.row(provider).as_ref().and_then(st::row_state) == Some("available")
        } && !self.own_sign_in_uses_key(provider);
        let mut members = Vec::new();
        if own_sign_in {
            members.push((DEFAULT_ACCOUNT.to_string(), self.kept_own_usage(provider)));
        }
        for account_id in self.connected_accounts(provider) {
            let reading = self.kept_account_usage(&account_id);
            members.push((account_id, reading));
        }
        members.retain(|(account_id, _)| !pool.left_out.contains(account_id));
        members
    }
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

async fn read_client_limit(client: &Arc<ClientHandle>, provider: &str) -> Option<Value> {
    let model = default_usage_model(provider);
    let params = if provider == "codex" { json!({}) } else { model.as_ref().map(|model| json!({ "model": model })).unwrap_or_else(|| json!({})) };
    let answer = tokio::time::timeout(ACCOUNT_USAGE_READ_TIMEOUT, client.client.request("account/rateLimits/read", params, None)).await;
    let rate_limits = answer.ok()?.ok()?;
    let usage = normalize_account_usage(&rate_limits, if provider == "codex" { None } else { model.as_deref() });
    let first = usage["limits"].get(0).cloned()?;
    (!first["primary"].is_null() || !first["secondary"].is_null()).then_some(first)
}

