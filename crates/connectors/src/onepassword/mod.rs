pub mod client;
pub mod ipc;

use crate::effects::Pending;
use crate::error::ConnError;
use crate::events::Events;
use crate::redact::{redact_text, register_secret};
use crate::text::{text, text_with};
use client::{OpClient, OpError};
use codebot_catalog::password::{
    OP_APP_UNREACHABLE_FIRST_WAIT, OP_APP_UNREACHABLE_RETRIES, OP_CLI_TIMEOUT, OP_SETUP_CHECK_TIMEOUT, OpAccount, OpFailure, VaultAutofill,
    VaultWebsite, op_account_label, op_cli_version_supported, parse_op_accounts, parse_op_vaults, website_matches_origin, www_twin,
};
use codebot_services::Cipher;
use codebot_services::connectors::{ConnectorStore, OnePasswordRecord};
use regex::Regex;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError, Weak};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub const CHANGED: &str = "onepassword-connector:changed";
pub const SHARED_VAULT: &str = "Shared with CodeBot";
pub const DOWNLOAD_URL: &str = "https://1password.com/downloads/";
pub const MAX_TOKEN_LENGTH: usize = 4096;
const INDEX_MAX_AGE_MS: f64 = 5.0 * 60_000.0;
const INDEX_REFRESH_ON_VIEW_MS: f64 = 30_000.0;
const MAX_LISTED_LOGINS: usize = 10;

pub type Installer = Arc<dyn Fn(CancellationToken) -> Pending<Result<PathBuf, ConnError>> + Send + Sync>;
pub type FindCli = Arc<dyn Fn() -> Vec<PathBuf> + Send + Sync>;

#[derive(Debug, Clone, PartialEq)]
pub struct Setup {
    pub cli: &'static str,
    pub cli_version: Option<String>,
    pub can_install: bool,
    pub app_integration: Option<bool>,
}

impl Setup {
    fn value(&self) -> Value {
        json!({ "cli": self.cli, "cliVersion": self.cli_version, "canInstall": self.can_install, "appIntegration": self.app_integration })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct IndexedLogin {
    pub id: String,
    pub vault_id: String,
    pub title: String,
    pub websites: Vec<VaultWebsite>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LoginIndex {
    pub read_at: f64,
    pub vault_names: Vec<String>,
    pub logins: Vec<IndexedLogin>,
}

type SharedIndex = Arc<tokio::sync::OnceCell<Result<Arc<LoginIndex>, OpError>>>;

struct State {
    cli_path: Option<PathBuf>,
    setup: Setup,
    installing: Option<Controller>,
    connecting: Option<Controller>,
    accounts: Vec<(String, String)>,
    error: Option<String>,
    read_error: Option<String>,
    index: Option<Arc<LoginIndex>>,
    indexing: Option<SharedIndex>,
    generation: u64,
}

pub struct OnePasswordParts {
    pub host_name: String,
    pub installer: Option<Installer>,
    pub find_cli: FindCli,
    pub parent_env: Arc<dyn Fn() -> BTreeMap<String, String> + Send + Sync>,
    pub now: Arc<dyn Fn() -> f64 + Send + Sync>,
}

impl OnePasswordParts {
    pub fn system(user_data: &Path) -> Self {
        let directory = user_data.join("provider-state").join("1password-cli");
        let release = crate::bitwarden::runtime_target().and_then(crate::installer::onepassword_release).map(Arc::new);
        let installer: Option<Installer> = release.clone().map(|release| {
            let directory = directory.clone();
            let installer: Installer = Arc::new(move |cancel: CancellationToken| {
                let (directory, release) = (directory.clone(), Arc::clone(&release));
                Box::pin(async move {
                    let stop = cancel.clone();
                    let install = tokio::task::spawn_blocking(move || crate::installer::install_onepassword_cli(&directory, &release, &cancel));
                    tokio::select! {
                        installed = install => installed.map_err(|error| ConnError::new(error.to_string()))?,
                        () = stop.cancelled() => Err(crate::installer::aborted()),
                    }
                })
            });
            installer
        });
        let find_cli: FindCli = Arc::new(move || {
            let managed = release.as_ref().and_then(|release| crate::installer::installed_onepassword_cli(&directory, release));
            let path = std::env::var("PATH").unwrap_or_default();
            codebot_catalog::password::find_op_executables(&path, managed)
        });
        Self {
            host_name: crate::password_managers::host_name(),
            installer,
            find_cli,
            parent_env: Arc::new(codebot_catalog::password::process_env),
            now: Arc::new(|| crate::serde_js::now_ms() as f64),
        }
    }
}

pub struct OnePasswordOptions {
    pub store_path: PathBuf,
    pub cipher: Box<dyn Cipher>,
    pub host_name: String,
    pub installer: Option<Installer>,
    pub find_cli: FindCli,
    pub parent_env: Arc<dyn Fn() -> BTreeMap<String, String> + Send + Sync>,
    pub now: Arc<dyn Fn() -> f64 + Send + Sync>,
}

pub struct OnePassword {
    store: Mutex<ConnectorStore<OnePasswordRecord>>,
    host_name: String,
    installer: Option<Installer>,
    find_cli: FindCli,
    parent_env: Arc<dyn Fn() -> BTreeMap<String, String> + Send + Sync>,
    now: Arc<dyn Fn() -> f64 + Send + Sync>,
    state: Mutex<State>,
    cli_turn: tokio::sync::Mutex<()>,
    checking: tokio::sync::Mutex<()>,
    checks: std::sync::atomic::AtomicU64,
    scope: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    events: Arc<Events>,
    me: Weak<OnePassword>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn args(list: &[&str]) -> Vec<String> {
    list.iter().map(|arg| (*arg).to_owned()).collect()
}

fn autofill(value: &str) -> VaultAutofill {
    match value {
        "ExactDomain" => VaultAutofill::Exact,
        "Never" => VaultAutofill::Never,
        _ => VaultAutofill::Anywhere,
    }
}

pub fn vault_websites(websites: &[(String, String)]) -> Vec<VaultWebsite> {
    websites.iter().map(|(url, behavior)| VaultWebsite { url: url.clone(), autofill: autofill(behavior) }).collect()
}

fn sites_match(sites: &[VaultWebsite], origin: &str) -> bool {
    let twin = www_twin(origin);
    std::iter::once(origin).chain(twin.as_deref()).any(|origin| sites.iter().any(|site| website_matches_origin(site, origin)))
}

fn saved_for(websites: &[(String, String)], origin: &str) -> bool {
    sites_match(&vault_websites(websites), origin)
}

fn passing_failure_text(error: &OpError) -> Option<String> {
    static RATE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)rate limit exceeded").expect("regex"));
    static UNREACHABLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)error sending request|request timeout").expect("regex"));
    let message = error.message();
    if RATE.is_match(&message) {
        return Some(text("error.connector.onePasswordRateLimited"));
    }
    if UNREACHABLE.is_match(&message) {
        return Some(text("error.connector.onePasswordUnreachable"));
    }
    None
}

pub fn token_connect_error_text(error: &OpError) -> String {
    static REJECTED: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)(invalid|bad) service account token|create another token|you are not authenticated").expect("regex"));
    if error.is_connect_error() {
        return error.message();
    }
    if let Some(passing) = passing_failure_text(error) {
        return passing;
    }
    let message = error.message();
    if REJECTED.is_match(&message) {
        return text("error.connector.onePasswordTokenRejected");
    }
    text_with("error.connector.onePasswordUnexpected", &[("detail", &redact_text(&message))])
}

fn read_error_text(error: &OpError) -> String {
    passing_failure_text(error).unwrap_or_else(|| text("error.connector.onePasswordReadFailed"))
}

fn otp_code(field: &Value) -> Option<String> {
    let details = field.get("details")?;
    if details.get("type").and_then(Value::as_str) != Some("Otp") {
        return None;
    }
    details.get("content")?.as_object()?.get("code")?.as_str().map(str::to_owned)
}

fn connect_failure(key: &str) -> OpError {
    OpError::Connect(text(key))
}

impl OnePassword {
    pub fn new(options: OnePasswordOptions, events: Arc<Events>) -> Arc<Self> {
        let can_install = options.installer.is_some();
        Arc::new_cyclic(|me| Self {
            store: Mutex::new(ConnectorStore::new(options.store_path, options.cipher)),
            host_name: options.host_name,
            installer: options.installer,
            find_cli: options.find_cli,
            parent_env: options.parent_env,
            now: options.now,
            state: Mutex::new(State {
                cli_path: None,
                setup: Setup { cli: "checking", cli_version: None, can_install, app_integration: None },
                installing: None,
                connecting: None,
                accounts: Vec::new(),
                error: None,
                read_error: None,
                index: None,
                indexing: None,
                generation: 0,
            }),
            cli_turn: tokio::sync::Mutex::new(()),
            checking: tokio::sync::Mutex::new(()),
            checks: std::sync::atomic::AtomicU64::new(0),
            scope: Mutex::new(Vec::new()),
            events,
            me: me.clone(),
        })
    }

    fn me(&self) -> Arc<Self> {
        self.me.upgrade().expect("the connector lives while it runs")
    }

    fn now(&self) -> f64 {
        (self.now)()
    }

    fn record(&self) -> Option<OnePasswordRecord> {
        lock(&self.store).read_record().cloned()
    }

    fn emit(&self) {
        self.events.send(CHANGED, self.status());
    }

    fn fork(&self, work: Pending<()>) {
        let handle = tokio::spawn(work);
        let mut scope = lock(&self.scope);
        scope.retain(|task| !task.is_finished());
        scope.push(handle);
    }

    pub async fn load(&self) {
        let error = lock(&self.store).load();
        if let Some(error) = error {
            tracing::warn!(target: "onepassword-connector", cause = %redact_text(&error), "The 1Password connection file could not be read.");
        }
        let Some(record) = self.record() else {
            return;
        };
        register_secret(&record.token);
        self.read_index_in_background(INDEX_MAX_AGE_MS);
    }

    pub fn status(&self) -> Value {
        let stored = self.record().is_some();
        let state = lock(&self.state);
        let connecting = state.connecting.is_some();
        let connected = stored && !connecting;
        let name = if connecting {
            "connecting"
        } else if connected {
            "connected"
        } else if !state.accounts.is_empty() {
            "choose-account"
        } else {
            "disconnected"
        };
        let accounts: Vec<Value> =
            if connecting || connected { Vec::new() } else { state.accounts.iter().map(|(id, label)| json!({ "id": id, "label": label })).collect() };
        let vault_names = if connected { state.index.as_ref().map(|index| index.vault_names.clone()).unwrap_or_default() } else { Vec::new() };
        let login_count = if connected { state.index.as_ref().map_or(Value::Null, |index| json!(index.logins.len())) } else { Value::Null };
        let error = state.error.clone().or_else(|| if connected { state.read_error.clone() } else { None });
        json!({
            "state": name,
            "setup": state.setup.value(),
            "accounts": accounts,
            "vaultNames": vault_names,
            "loginCount": login_count,
            "error": error,
        })
    }

    pub fn connected(&self) -> bool {
        self.record().is_some()
    }

    pub async fn check_setup(&self) -> Value {
        let installing = lock(&self.state).installing.is_some();
        if !installing {
            self.shared_check().await;
        }
        self.refresh_logins().await
    }

    pub async fn refresh_logins(&self) -> Value {
        let connecting = lock(&self.state).connecting.is_some();
        if self.record().is_some() && !connecting {
            self.read_index_in_background(INDEX_REFRESH_ON_VIEW_MS);
        }
        self.status()
    }

    pub async fn install_cli(&self) -> Value {
        let Some(install) = self.installer.clone() else {
            return self.status();
        };
        let controller = Controller::new();
        {
            let mut state = lock(&self.state);
            if state.installing.is_some() {
                drop(state);
                return self.status();
            }
            state.installing = Some(controller.clone());
            state.error = None;
            state.setup.cli = "installing";
        }
        self.emit();
        if let Err(error) = install(controller.token.clone()).await
            && !controller.is_cancelled()
        {
            tracing::warn!(target: "onepassword-connector", cause = %redact_text(&error.message), "Unable to install the 1Password CLI");
            lock(&self.state).error = Some(text("error.connector.onePasswordCliInstallFailed"));
        }
        {
            let mut state = lock(&self.state);
            if state.installing.as_ref().is_some_and(|current| current.is(&controller)) {
                state.installing = None;
            }
        }
        self.check_setup().await
    }

    pub async fn open_app(&self, open: &(dyn Fn(String) -> Pending<Result<(), ConnError>> + Send + Sync)) -> Result<(), ConnError> {
        match open("onepassword://".to_owned()).await {
            Ok(()) => Ok(()),
            Err(_) => open(DOWNLOAD_URL.to_owned()).await,
        }
    }

    pub async fn connect(&self, account_id: Option<String>) -> Value {
        let controller = self.start_connecting();
        let outcome = async {
            let token = self.create_service_account(account_id.as_deref(), &controller).await?;
            if let Some(token) = token {
                let record = OnePasswordRecord { token, account_id: account_id.clone(), connected_at: self.now() };
                self.save(record, &controller).await?;
            }
            Ok::<(), OpError>(())
        }
        .await;
        if let Err(error) = outcome {
            self.connect_failed(&controller, &error, "Unable to connect 1Password");
        }
        self.finish_connecting(&controller);
        self.status()
    }

    pub async fn connect_with_token(&self, token: &str) -> Value {
        let trimmed = codebot_catalog::skills::js_trim(token).to_owned();
        register_secret(&trimmed);
        let controller = self.start_connecting();
        let record = OnePasswordRecord { token: trimmed, account_id: None, connected_at: self.now() };
        if let Err(error) = self.save(record, &controller).await {
            self.connect_failed(&controller, &error, "Unable to connect 1Password with a token");
        }
        self.finish_connecting(&controller);
        self.status()
    }

    fn connect_failed(&self, controller: &Controller, error: &OpError, log: &'static str) {
        let mut state = lock(&self.state);
        if !state.connecting.as_ref().is_some_and(|current| current.is(controller)) || controller.is_cancelled() {
            return;
        }
        tracing::warn!(target: "onepassword-connector", cause = %redact_text(&error.message()), "{log}");
        state.error = Some(token_connect_error_text(error));
    }

    pub fn cancel(&self) -> Value {
        {
            let mut state = lock(&self.state);
            if let Some(connecting) = state.connecting.take() {
                connecting.cancel();
            }
            state.accounts.clear();
            state.error = None;
        }
        self.emit();
        self.status()
    }

    pub async fn disconnect(&self) -> Result<Value, ConnError> {
        {
            let mut state = lock(&self.state);
            if let Some(connecting) = state.connecting.take() {
                connecting.cancel();
            }
            state.accounts.clear();
            state.error = None;
            state.read_error = None;
            state.generation += 1;
            state.index = None;
            state.indexing = None;
        }
        lock(&self.store).clear().map_err(|error| ConnError::new(error.message))?;
        self.emit();
        Ok(self.status())
    }

    pub async fn dispose(&self) {
        {
            let mut state = lock(&self.state);
            if let Some(connecting) = state.connecting.take() {
                connecting.cancel();
            }
            if let Some(installing) = state.installing.take() {
                installing.cancel();
            }
        }
        let tasks: Vec<_> = lock(&self.scope).drain(..).collect();
        for task in &tasks {
            task.abort();
        }
        for task in tasks {
            let _ = task.await;
        }
    }

    fn start_connecting(&self) -> Controller {
        let controller = Controller::new();
        {
            let mut state = lock(&self.state);
            if let Some(previous) = state.connecting.replace(controller.clone()) {
                previous.cancel();
            }
            state.accounts.clear();
            state.error = None;
        }
        self.emit();
        controller
    }

    fn finish_connecting(&self, controller: &Controller) {
        {
            let mut state = lock(&self.state);
            if state.connecting.as_ref().is_some_and(|current| current.is(controller)) {
                state.connecting = None;
            }
        }
        self.emit();
    }

    async fn shared_check(&self) {
        let seen = self.checks.load(std::sync::atomic::Ordering::SeqCst);
        let _turn = self.checking.lock().await;
        if self.checks.load(std::sync::atomic::Ordering::SeqCst) != seen {
            return;
        }
        self.check().await;
        self.checks.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    async fn check(&self) {
        let mut found: Option<(PathBuf, String)> = None;
        for path in (self.find_cli)() {
            let version = self.run(&path, &args(&["--version"]), None, Some(OP_SETUP_CHECK_TIMEOUT)).await.ok().map(|output| codebot_catalog::skills::js_trim(&output).to_owned());
            if let Some(version) = version.filter(|version| !version.is_empty() && op_cli_version_supported(version)) {
                found = Some((path, version));
                break;
            }
        }
        let app_integration = match &found {
            Some((path, _)) => Some(
                self.run(path, &args(&["account", "list", "--format", "json"]), None, Some(OP_SETUP_CHECK_TIMEOUT))
                    .await
                    .ok()
                    .and_then(|output| parse_op_accounts(&output).ok())
                    .is_some_and(|accounts| !accounts.is_empty()),
            ),
            None => None,
        };
        {
            let mut state = lock(&self.state);
            state.cli_path = found.as_ref().map(|(path, _)| path.clone());
            state.setup = Setup {
                cli: if found.is_some() { "ready" } else { "missing" },
                cli_version: found.map(|(_, version)| version),
                can_install: self.installer.is_some(),
                app_integration,
            };
        }
        self.emit();
    }

    async fn run(&self, executable: &Path, arguments: &[String], signal: Option<&CancellationToken>, timeout: Option<Duration>) -> Result<String, OpError> {
        let _turn = self.cli_turn.lock().await;
        let stop = signal.map_or_else(CancellationToken::new, CancellationToken::child_token);
        let timer = timeout.map(|limit| {
            let stop = stop.clone();
            tokio::spawn(async move {
                tokio::time::sleep(limit).await;
                stop.cancel();
            })
        });
        let parent = (self.parent_env)();
        let redact = |value: &str| redact_text(value);
        let mut wait = OP_APP_UNREACHABLE_FIRST_WAIT;
        let mut attempt = 0;
        let outcome = loop {
            let result = codebot_catalog::password::run_op_cli(executable, arguments, &parent, OP_CLI_TIMEOUT, &stop, &redact).await;
            match result {
                Ok(stdout) => break Ok(stdout),
                Err(OpFailure::Cancelled) => break Err(OpError::Aborted),
                Err(OpFailure::AppUnreachable { stderr }) => {
                    tracing::warn!(target: "onepassword-connector", detail = %redact_text(codebot_catalog::skills::js_trim(&stderr)), "The 1Password CLI could not reach the 1Password app");
                    if attempt >= OP_APP_UNREACHABLE_RETRIES {
                        break Err(OpError::AppUnreachable(text("error.connector.onePasswordAppUnreachable")));
                    }
                    attempt += 1;
                    tokio::select! {
                        () = tokio::time::sleep(wait) => {}
                        () = stop.cancelled() => break Err(OpError::Aborted),
                    }
                    wait *= 2;
                }
                Err(OpFailure::Cli { detail, forbidden }) => {
                    break Err(OpError::Cli { message: text_with("error.connector.onePasswordCliFailed", &[("detail", &detail)]), forbidden });
                }
            }
        };
        if let Some(timer) = timer {
            timer.abort();
        }
        outcome
    }

    async fn cli(&self, arguments: &[String], signal: &CancellationToken) -> Result<String, OpError> {
        if lock(&self.state).cli_path.is_none() {
            self.check_setup().await;
        }
        let Some(path) = lock(&self.state).cli_path.clone() else {
            return Err(connect_failure("error.connector.onePasswordCliMissing"));
        };
        self.run(&path, arguments, Some(signal), None).await
    }

    fn explain_refused_create(error: OpError) -> OpError {
        match error {
            OpError::Cli { message, forbidden: true } => {
                tracing::warn!(target: "onepassword-connector", detail = %message, "1Password refused to create the shared vault or the service account");
                connect_failure("error.connector.onePasswordCliForbidden")
            }
            other => other,
        }
    }

    async fn create_service_account(&self, account_id: Option<&str>, controller: &Controller) -> Result<Option<String>, OpError> {
        let signal = &controller.token;
        let output = self.cli(&args(&["account", "list", "--format", "json"]), signal).await?;
        let accounts: Vec<OpAccount> = parse_op_accounts(&output).map_err(|error| OpError::Other(error.message))?;
        if accounts.is_empty() {
            return Err(connect_failure("error.connector.onePasswordCliSignedOut"));
        }
        let account = match account_id {
            Some(id) => accounts.iter().find(|candidate| candidate.account_uuid == id),
            None if accounts.len() == 1 => accounts.first(),
            None => None,
        };
        let Some(account) = account else {
            if account_id.is_some() {
                return Err(connect_failure("error.connector.onePasswordCliSignedOut"));
            }
            lock(&self.state).accounts = accounts.iter().map(|candidate| (candidate.account_uuid.clone(), op_account_label(candidate))).collect();
            return Ok(None);
        };
        let uuid = account.account_uuid.clone();
        let vaults_output = self.cli(&args(&["vault", "list", "--account", &uuid, "--format", "json"]), signal).await?;
        let vaults = parse_op_vaults(&vaults_output).map_err(|error| OpError::Other(error.message))?;
        let vault_id = match vaults.iter().find(|vault| vault.name == SHARED_VAULT) {
            Some(vault) => vault.id.clone(),
            None => {
                let created = self
                    .cli(&codebot_catalog::password::op_args::vault_create(&uuid), signal)
                    .await
                    .map_err(Self::explain_refused_create)?;
                let value: Value = serde_json::from_str(&created).map_err(|error| OpError::Other(error.to_string()))?;
                match value.get("id").and_then(Value::as_str).filter(|id| !id.is_empty()) {
                    Some(id) => id.to_owned(),
                    None => return Err(OpError::Other("The 1Password CLI answered in an unexpected form.".to_owned())),
                }
            }
        };
        let name = format!("CodeBot on {}", self.host_name);
        let access = format!("{vault_id}:read_items");
        let created = self
            .cli(&args(&["service-account", "create", &name, "--vault", &access, "--account", &uuid, "--raw"]), signal)
            .await
            .map_err(Self::explain_refused_create)?;
        let token = codebot_catalog::skills::js_trim(&created).to_owned();
        if token.is_empty() {
            return Err(connect_failure("error.connector.onePasswordTokenRejected"));
        }
        register_secret(&token);
        Ok(Some(token))
    }

    fn client(&self, token: &str) -> OpClient {
        let me = self.me();
        OpClient::new(token.to_owned(), Arc::new(move || me.client_cli()), Arc::clone(&self.parent_env))
    }

    fn client_cli(&self) -> Option<PathBuf> {
        if let Some(path) = lock(&self.state).cli_path.clone() {
            return Some(path);
        }
        (self.find_cli)().into_iter().next()
    }

    async fn save(&self, record: OnePasswordRecord, controller: &Controller) -> Result<(), OpError> {
        let signal = &controller.token;
        let client = self.client(&record.token);
        let index = self.build_index(&client).await?;
        if index.vault_names.is_empty() {
            return Err(connect_failure("error.connector.onePasswordNoVault"));
        }
        let kept = lock(&self.store).write(record, || !signal.is_cancelled()).map_err(|error| OpError::Other(error.message))?;
        if !kept {
            return Ok(());
        }
        let mut state = lock(&self.state);
        state.generation += 1;
        state.read_error = None;
        state.index = Some(Arc::new(index));
        state.indexing = None;
        Ok(())
    }

    async fn client_for_token(&self) -> Result<OpClient, OpError> {
        match self.record() {
            Some(record) => Ok(self.client(&record.token)),
            None => Err(OpError::Other(text("error.connector.onePasswordNoVault"))),
        }
    }

    async fn read_index(&self, max_age: f64) -> Result<Arc<LoginIndex>, OpError> {
        let (cell, generation) = {
            let mut state = lock(&self.state);
            if let Some(index) = state.index.as_ref().filter(|index| self.now() - index.read_at < max_age) {
                return Ok(Arc::clone(index));
            }
            let cell = Arc::clone(state.indexing.get_or_insert_with(Default::default));
            (cell, state.generation)
        };
        let result = cell
            .get_or_init(|| async {
                let read = async {
                    let client = self.client_for_token().await?;
                    let index = Arc::new(self.build_index(&client).await?);
                    let current = {
                        let mut state = lock(&self.state);
                        let current = state.generation == generation;
                        if current {
                            state.index = Some(Arc::clone(&index));
                            state.read_error = None;
                        }
                        current
                    };
                    if current {
                        self.emit();
                    }
                    Ok(index)
                };
                read.await
            })
            .await
            .clone();
        {
            let mut state = lock(&self.state);
            if state.indexing.as_ref().is_some_and(|known| Arc::ptr_eq(known, &cell)) {
                state.indexing = None;
            }
        }
        result
    }

    fn reported(&self, generation: u64, error: &OpError) {
        let message = read_error_text(error);
        {
            let mut state = lock(&self.state);
            if generation != state.generation || state.read_error.as_deref() == Some(message.as_str()) {
                return;
            }
            state.read_error = Some(message);
        }
        self.emit();
    }

    fn read_worked(&self, generation: u64) {
        {
            let mut state = lock(&self.state);
            if generation != state.generation || state.read_error.is_none() {
                return;
            }
            state.read_error = None;
        }
        self.emit();
    }

    fn read_index_in_background(&self, max_age: f64) {
        let me = self.me();
        self.fork(Box::pin(async move {
            let generation = lock(&me.state).generation;
            if let Err(error) = me.read_index(max_age).await {
                me.reported(generation, &error);
                tracing::warn!(target: "onepassword-connector", cause = %redact_text(&error.message()), "The 1Password vault could not be read.");
            }
        }));
    }

    async fn build_index(&self, client: &OpClient) -> Result<LoginIndex, OpError> {
        let vaults = client.vaults().await?;
        let mut logins = Vec::new();
        for (vault_id, _) in &vaults {
            for item in client.items(vault_id).await? {
                if item.category != "Login" {
                    continue;
                }
                logins.push(IndexedLogin { id: item.id, vault_id: vault_id.clone(), title: item.title, websites: vault_websites(&item.websites) });
            }
        }
        Ok(LoginIndex { read_at: self.now(), vault_names: vaults.into_iter().map(|(_, title)| title).collect(), logins })
    }

    pub async fn logins_for(&self, origin: &str) -> Result<Option<Vec<Value>>, ConnError> {
        if self.record().is_none() {
            return Ok(None);
        }
        let generation = lock(&self.state).generation;
        let outcome = async {
            let index = self.read_index(INDEX_MAX_AGE_MS).await?;
            let client = self.client_for_token().await?;
            let matches: Vec<&IndexedLogin> =
                index.logins.iter().filter(|login| sites_match(&login.websites, origin)).take(MAX_LISTED_LOGINS).collect();
            let mut items = Vec::new();
            for login in matches {
                items.push((login.clone(), client.item(&login.vault_id, &login.id).await?));
            }
            if generation != lock(&self.state).generation {
                return Ok(None);
            }
            if !items.is_empty() {
                self.read_worked(generation);
            }
            Ok(Some(
                items
                    .into_iter()
                    .filter(|(_, item)| saved_for(&item.websites, origin))
                    .map(|(login, item)| {
                        let username = item.fields.iter().find(|field| field["id"] == "username").and_then(|field| field["value"].as_str()).filter(|value| !value.is_empty());
                        json!({
                            "id": login.id,
                            "title": login.title,
                            "username": username,
                            "hasOneTimePassword": item.fields.iter().any(|field| field["fieldType"] == "Totp"),
                        })
                    })
                    .collect(),
            ))
        }
        .await;
        outcome.map_err(|error: OpError| {
            self.reported(generation, &error);
            ConnError::new(error.message())
        })
    }

    pub async fn secret_for(&self, login_id: &str, origin: &str, kind: &str) -> Result<Option<String>, ConnError> {
        if self.record().is_none() {
            return Ok(None);
        }
        let generation = lock(&self.state).generation;
        let outcome = async {
            let index = self.read_index(INDEX_MAX_AGE_MS).await?;
            let Some(login) = index.logins.iter().find(|candidate| candidate.id == login_id).cloned() else {
                return Ok(None);
            };
            let client = self.client_for_token().await?;
            let item = client.item(&login.vault_id, &login.id).await?;
            self.read_worked(generation);
            if generation != lock(&self.state).generation || !saved_for(&item.websites, origin) {
                return Ok(None);
            }
            let value = if kind == "password" {
                item.fields.iter().find(|field| field["id"] == "password").and_then(|field| field["value"].as_str()).map(str::to_owned)
            } else {
                item.fields.iter().find(|field| field["fieldType"] == "Totp").and_then(otp_code)
            };
            Ok(value.filter(|value| !value.is_empty()))
        }
        .await;
        match outcome {
            Ok(Some(value)) => {
                register_secret(&value);
                Ok(Some(value))
            }
            Ok(None) => Ok(None),
            Err(error) => {
                self.reported(generation, &error);
                Err(ConnError::new(error.message()))
            }
        }
    }
}

#[derive(Clone)]
pub struct Controller {
    id: u64,
    pub token: CancellationToken,
}

impl Controller {
    fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Self { id: NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst), token: CancellationToken::new() }
    }

    fn is(&self, other: &Controller) -> bool {
        self.id == other.id
    }

    fn cancel(&self) {
        self.token.cancel();
    }

    fn is_cancelled(&self) -> bool {
        self.token.is_cancelled()
    }
}
