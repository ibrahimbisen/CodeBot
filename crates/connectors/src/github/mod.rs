pub mod bot_tokens;
pub mod flow;
pub mod http;
pub mod ipc;
pub mod proxy;
pub mod rest;
pub mod tools;

use crate::effects::Pending;
use crate::events::Events;
use crate::redact::{redact_text, register_secret};
use crate::text::text;
use bot_tokens::{BotTokens, api_address};
use codebot_services::Cipher;
use codebot_services::connectors::{ConnectorStore, GitHubAppConfig, GitHubRecord, McpProxy};
use flow::{DeviceCode, Failure, GitHubError, TokenSet};
use http::{HttpError, HttpRequest, SharedHttp};
use proxy::{GitHubMcpProxy, ProxyHooks};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use tools::{GitConfigForm, ToolFiles};

pub const CHANGED: &str = "github-connector:changed";
pub const ROUTE_EVENTS: [&str; 5] = ["issues", "issue_comment", "pull_request", "pull_request_review", "check_suite"];
const REFRESH_MARGIN_MS: f64 = 10.0 * 60_000.0;
const REFRESH_CHECK: Duration = Duration::from_secs(60);
const PAGE_SIZE: u32 = 100;
const MAX_LISTED_REPOSITORIES: usize = 500;
const PUBLIC_REPOSITORIES_CACHE_MS: f64 = 60_000.0;
const USER_URL: &str = "https://api.github.com/user";

pub type Now = Arc<dyn Fn() -> f64 + Send + Sync>;
pub type OpenPage = Arc<dyn Fn(String) -> Pending<Result<(), crate::error::ConnError>> + Send + Sync>;

#[derive(Debug, Clone, PartialEq)]
pub struct Repository {
    pub full_name: String,
    pub private: bool,
    pub events: bool,
}

#[derive(Debug, Clone, PartialEq)]
struct PublicRepository {
    installation_id: f64,
    full_name: String,
}

struct PendingSignIn {
    id: u64,
    cancel: CancellationToken,
    device: Option<DeviceCode>,
}

#[derive(Default)]
struct State {
    pending: Option<PendingSignIn>,
    next_pending: u64,
    expired: bool,
    error: Option<String>,
    refresh_failures: u32,
    generation: u64,
    record_version: u64,
    disposed: bool,
    agent_access: bool,
    proxy_secret: String,
    proxy: Option<Arc<GitHubMcpProxy>>,
    public_cache: Option<(String, f64, Vec<PublicRepository>)>,
    refresh_timer: Option<tokio::task::JoinHandle<()>>,
}

type SharedRefresh = Arc<tokio::sync::OnceCell<Option<GitHubRecord>>>;
type SharedRenewal = Arc<tokio::sync::OnceCell<Result<(), GitHubError>>>;

pub struct GitHubParts {
    pub app: Option<GitHubAppConfig>,
    pub api_url: String,
    pub http: SharedHttp,
    pub now: Now,
    pub upstream_url: String,
    pub proxy: bool,
}

impl GitHubParts {
    pub fn system(api_url: String) -> Self {
        let environment: BTreeMap<String, String> = codebot_bridge::process::environment().collect();
        Self {
            app: codebot_services::connectors::github_app_config(&environment),
            api_url,
            http: Arc::new(http::SystemHttp),
            now: Arc::new(|| crate::serde_js::now_ms() as f64),
            upstream_url: tools::MCP_SERVER_URL.to_owned(),
            proxy: true,
        }
    }
}

pub struct GitHubConnector {
    app: Option<GitHubAppConfig>,
    store: Mutex<ConnectorStore<GitHubRecord>>,
    tools: ToolFiles,
    http: SharedHttp,
    api_url: String,
    upstream_url: String,
    uses_proxy: bool,
    now: Now,
    state: Mutex<State>,
    queue: tokio::sync::Mutex<()>,
    bot_tokens: BotTokens,
    refreshing: Mutex<Option<SharedRefresh>>,
    renewing: Mutex<Option<SharedRenewal>>,
    scope: Mutex<Option<Vec<tokio::task::JoinHandle<()>>>>,
    operations: AtomicUsize,
    settled: tokio::sync::Notify,
    disposal: tokio::sync::OnceCell<()>,
    open_page: Mutex<Option<OpenPage>>,
    access_listeners: Mutex<Vec<Arc<dyn Fn() + Send + Sync>>>,
    events: Arc<Events>,
    me: Weak<GitHubConnector>,
}

struct Operation<'a>(&'a GitHubConnector);

impl Drop for Operation<'_> {
    fn drop(&mut self) {
        if self.0.operations.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.0.settled.notify_waiters();
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn proxy_secret() -> String {
    use base64::Engine;
    let bytes: [u8; 32] = rand::random();
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn register_token_secrets(access_token: &str, refresh_token: Option<&str>) {
    register_secret(access_token);
    if let Some(refresh) = refresh_token {
        register_secret(refresh);
    }
}

fn encode_component(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect::<String>().replace('+', "%20").replace("%21", "!").replace("%27", "'").replace("%28", "(").replace("%29", ")").replace("%2A", "*").replace("%7E", "~")
}

fn js_count(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9.007_199_254_740_992e15 { json!(value as i64) } else { json!(value) }
}

fn number_text(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 9.007_199_254_740_992e15 { (value as i64).to_string() } else { value.to_string() }
}

pub fn api_headers(request: HttpRequest, token: &str) -> HttpRequest {
    request
        .header("Accept", "application/vnd.github+json")
        .header("Authorization", format!("Bearer {token}"))
        .header("User-Agent", "CodeBot")
        .header("X-GitHub-Api-Version", "2022-11-28")
}

fn english_order() -> &'static icu_collator::CollatorBorrowed<'static> {
    static ORDER: std::sync::LazyLock<icu_collator::CollatorBorrowed<'static>> = std::sync::LazyLock::new(|| {
        let locale: icu_locale_core::Locale = "en".parse().expect("locale");
        let mut options = icu_collator::options::CollatorOptions::default();
        options.strength = Some(icu_collator::options::Strength::Primary);
        icu_collator::Collator::try_new(icu_collator::CollatorPreferences::from(&locale), options).expect("collator")
    });
    &ORDER
}

struct UserAnswer {
    login: String,
    id: f64,
    avatar_url: Option<String>,
}

fn user_answer(value: &Value) -> Option<UserAnswer> {
    let map = value.as_object()?;
    let login = map.get("login")?.as_str().filter(|login| !login.is_empty())?.to_owned();
    let id = map.get("id")?.as_f64()?;
    let avatar_url = match map.get("avatar_url") {
        None | Some(Value::Null) => None,
        Some(Value::String(url)) => Some(url.clone()),
        Some(_) => return None,
    };
    Some(UserAnswer { login, id, avatar_url })
}

fn installations_answer(value: &Value) -> Option<Vec<(f64, bool)>> {
    let list = value.as_object()?.get("installations")?.as_array()?;
    list.iter()
        .map(|item| {
            let item = item.as_object()?;
            let id = item.get("id")?.as_f64()?;
            let subscribed: Vec<&str> = match item.get("events") {
                None => Vec::new(),
                Some(events) => events.as_array()?.iter().map(Value::as_str).collect::<Option<Vec<_>>>()?,
            };
            Some((id, ROUTE_EVENTS.iter().all(|event| subscribed.contains(event))))
        })
        .collect()
}

fn repositories_answer(value: &Value) -> Option<(f64, Vec<(String, bool)>)> {
    let map = value.as_object()?;
    let total = map.get("total_count")?.as_f64()?;
    let repositories = map
        .get("repositories")?
        .as_array()?
        .iter()
        .map(|item| {
            let item = item.as_object()?;
            let name = item.get("full_name")?.as_str().filter(|name| !name.is_empty())?.to_owned();
            Some((name, item.get("private")?.as_bool()?))
        })
        .collect::<Option<Vec<_>>>()?;
    Some((total, repositories))
}

fn public_answer(value: &Value) -> Option<Vec<PublicRepository>> {
    value
        .as_object()?
        .get("repositories")?
        .as_array()?
        .iter()
        .map(|item| {
            let item = item.as_object()?;
            Some(PublicRepository {
                installation_id: item.get("installationId")?.as_f64()?,
                full_name: item.get("fullName")?.as_str().filter(|name| !name.is_empty())?.to_owned(),
            })
        })
        .collect()
}

impl GitHubConnector {
    pub fn new(store_path: PathBuf, cipher: Box<dyn Cipher>, tool_directory: PathBuf, parts: GitHubParts, events: Arc<Events>) -> Arc<Self> {
        let bot_tokens = BotTokens::new(parts.api_url.clone(), Arc::clone(&parts.http), Arc::clone(&parts.now));
        let secret = proxy_secret();
        register_secret(&secret);
        Arc::new_cyclic(|me| Self {
            app: parts.app,
            store: Mutex::new(ConnectorStore::new(store_path, cipher)),
            tools: ToolFiles::new(tool_directory),
            http: parts.http,
            api_url: parts.api_url,
            upstream_url: parts.upstream_url,
            uses_proxy: parts.proxy,
            now: parts.now,
            state: Mutex::new(State { proxy_secret: secret, ..State::default() }),
            queue: tokio::sync::Mutex::new(()),
            bot_tokens,
            refreshing: Mutex::new(None),
            renewing: Mutex::new(None),
            scope: Mutex::new(Some(Vec::new())),
            operations: AtomicUsize::new(0),
            settled: tokio::sync::Notify::new(),
            disposal: tokio::sync::OnceCell::new(),
            open_page: Mutex::new(None),
            access_listeners: Mutex::new(Vec::new()),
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

    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    fn record(&self) -> Option<GitHubRecord> {
        lock(&self.store).read_record().cloned()
    }

    fn owned(&self) -> Operation<'_> {
        self.operations.fetch_add(1, Ordering::SeqCst);
        Operation(self)
    }

    fn fork(&self, work: Pending<()>) {
        let mut scope = lock(&self.scope);
        let Some(tasks) = scope.as_mut() else { return };
        tasks.retain(|task| !task.is_finished());
        tasks.push(tokio::spawn(work));
    }

    fn fork_owned<F>(&self, work: F)
    where
        F: FnOnce(Arc<Self>) -> Pending<()> + Send + 'static,
    {
        let me = self.me();
        self.fork(Box::pin(async move {
            let _operation = me.owned();
            work(Arc::clone(&me)).await;
        }));
    }

    pub fn set_open_page(&self, open: OpenPage) {
        *lock(&self.open_page) = Some(open);
    }

    pub fn on_agent_access_changed(&self, listener: Arc<dyn Fn() + Send + Sync>) {
        lock(&self.access_listeners).push(listener);
    }

    pub fn available(&self) -> bool {
        self.app.is_some()
    }

    /// The GitHub App's slug: the events that its own token causes carry it.
    pub fn app_slug(&self) -> Option<String> {
        self.app.as_ref().map(|app| app.slug.clone())
    }

    /// The REST client of the workflows on this account.
    pub fn workflow_rest(self: &Arc<Self>) -> rest::GitHubRest {
        let connector = Arc::clone(self);
        let tokens: rest::RepositoryTokens = Arc::new(move |repository: String| {
            let connector = Arc::clone(&connector);
            Box::pin(async move { connector.repository_tokens(&repository).await })
        });
        rest::GitHubRest::new(rest::API, Arc::clone(&self.http), tokens, rest::discord_download())
    }

    fn store_write(&self, record: GitHubRecord) -> Result<(), GitHubError> {
        lock(&self.store).write(record, || true).map_err(|error| GitHubError::Other(error.message))?;
        self.state().record_version += 1;
        Ok(())
    }

    pub async fn load(&self) {
        let _operation = self.owned();
        let error = lock(&self.store).load();
        if let Some(error) = error {
            tracing::warn!(target: "github-connector", cause = %redact_text(&error), "The GitHub connection file could not be read.");
        }
        let record = self.record();
        if self.app.is_some() {
            self.start_mcp_proxy(record.as_ref()).await;
        }
        {
            let _turn = self.queue.lock().await;
            match (&record, &self.app) {
                (Some(record), Some(_)) => {
                    register_token_secrets(&record.access_token, record.refresh_token.as_deref());
                    if !self.can_refresh(record) && self.access_token_expired(record) {
                        self.state().expired = true;
                        self.tools.remove();
                    } else if let Err(error) = self.tools.write(record, &self.bot_tokens.entries()) {
                        tracing::warn!(target: "github-connector", cause = %redact_text(&error.message()), "The GitHub token files could not be written.");
                    }
                }
                _ => self.tools.remove(),
            }
        }
        let access = self.agent_connected();
        self.state().agent_access = access;
        if self.app.is_none() || self.state().disposed {
            return;
        }
        let me = self.me.clone();
        let timer = tokio::spawn(async move {
            let mut interval = tokio::time::interval_at(tokio::time::Instant::now() + REFRESH_CHECK, REFRESH_CHECK);
            loop {
                interval.tick().await;
                let Some(me) = me.upgrade() else { return };
                me.fork_owned(|me| Box::pin(async move { me.check_refresh() }));
            }
        });
        self.state().refresh_timer = Some(timer);
        self.check_refresh();
    }

    pub fn status(&self) -> Value {
        let record = self.record();
        let state = self.state();
        let device = state.pending.as_ref().and_then(|pending| pending.device.as_ref());
        json!({
            "available": self.app.is_some(),
            "state": self.state_name(&state, record.is_some()),
            "login": record.as_ref().map(|record| record.login.clone()),
            "avatarUrl": record.as_ref().and_then(|record| record.avatar_url.clone()),
            "userCode": device.map(|device| device.user_code.clone()),
            "verificationUri": device.map(|device| device.verification_uri.clone()),
            "error": state.error.clone(),
        })
    }

    pub fn host_status(&self) -> Value {
        let mut status = self.status();
        let (install, revoke) = self.pages();
        if let Some(map) = status.as_object_mut() {
            map.insert("installUrl".into(), json!(install));
            map.insert("revokeUrl".into(), json!(revoke));
        }
        status
    }

    fn state_name(&self, state: &State, stored: bool) -> &'static str {
        if self.app.is_none() {
            return "disconnected";
        }
        if state.pending.is_some() {
            return "pending";
        }
        if !stored {
            return "disconnected";
        }
        if state.expired { "expired" } else { "connected" }
    }

    fn emit_status(&self) {
        if self.state().disposed {
            return;
        }
        self.events.send(CHANGED, self.status());
    }

    fn sync_agent_access(&self) {
        let access = self.agent_connected();
        {
            let mut state = self.state();
            if access == state.agent_access {
                return;
            }
            state.agent_access = access;
            if state.disposed {
                return;
            }
        }
        let listeners: Vec<_> = lock(&self.access_listeners).clone();
        for listener in listeners {
            listener();
        }
    }

    fn agent_connected(&self) -> bool {
        self.app.is_some() && self.record().is_some() && !self.state().expired
    }

    pub fn agent_access(&self) -> bool {
        self.agent_connected()
    }

    pub async fn connect(&self, opens_page: bool) -> Result<Value, GitHubError> {
        let _operation = self.owned();
        let Some(app) = self.app.clone() else {
            return Err(GitHubError::Other(text("error.connector.githubUnavailable")));
        };
        let (id, cancel) = {
            let mut state = self.state();
            if let Some(previous) = state.pending.take() {
                previous.cancel.cancel();
            }
            state.next_pending += 1;
            let id = state.next_pending;
            let cancel = CancellationToken::new();
            state.pending = Some(PendingSignIn { id, cancel: cancel.clone(), device: None });
            state.error = None;
            (id, cancel)
        };
        self.emit_status();
        let device = match flow::request_device_code(&self.http, &app.client_id, self.now(), &cancel).await {
            Ok(device) => device,
            Err(error) => {
                if self.is_pending(id) && !cancel.is_cancelled() {
                    self.fail(id, &error);
                }
                return Ok(self.status());
            }
        };
        {
            let mut state = self.state();
            match state.pending.as_mut().filter(|pending| pending.id == id) {
                Some(pending) => pending.device = Some(device.clone()),
                None => {
                    drop(state);
                    return Ok(self.status());
                }
            }
        }
        self.emit_status();
        if opens_page {
            self.fork_owned(|me| Box::pin(async move { me.open_verification().await }));
        }
        self.fork_owned(move |me| Box::pin(async move { me.finish_sign_in(app, id, cancel, device).await }));
        Ok(self.status())
    }

    fn is_pending(&self, id: u64) -> bool {
        self.state().pending.as_ref().is_some_and(|pending| pending.id == id)
    }

    pub fn cancel(&self) -> Value {
        {
            let mut state = self.state();
            if let Some(pending) = state.pending.take() {
                pending.cancel.cancel();
            }
            state.error = None;
        }
        self.emit_status();
        self.status()
    }

    pub async fn disconnect(&self, opens_page: bool) -> Result<Value, GitHubError> {
        let _operation = self.owned();
        {
            let mut state = self.state();
            if let Some(pending) = state.pending.take() {
                pending.cancel.cancel();
            }
            state.generation += 1;
        }
        let had_record = self.record().is_some();
        {
            let _turn = self.queue.lock().await;
            lock(&self.store).clear().map_err(|error| GitHubError::Other(error.message))?;
            self.state().record_version += 1;
            self.bot_tokens.clear();
            if let Some(proxy) = self.proxy() {
                proxy.retain(&HashSet::new()).await;
            }
            self.tools.remove();
        }
        {
            let mut state = self.state();
            state.expired = false;
            state.error = None;
        }
        self.emit_status();
        self.sync_agent_access();
        let (_, revoke) = self.pages();
        if let Some(revoke) = revoke.filter(|_| had_record && opens_page) {
            self.fork_owned(move |me| Box::pin(async move { me.open(&revoke).await }));
        }
        Ok(self.status())
    }

    pub async fn open_verification(&self) {
        let _operation = self.owned();
        let uri = self.state().pending.as_ref().and_then(|pending| pending.device.as_ref()).map(|device| device.verification_uri.clone());
        if let Some(uri) = uri {
            self.open(&uri).await;
        }
    }

    pub fn pages(&self) -> (Option<String>, Option<String>) {
        match &self.app {
            None => (None, None),
            Some(app) => (
                Some(format!("https://github.com/apps/{}/installations/new", app.slug)),
                Some(format!("https://github.com/settings/connections/applications/{}", encode_component(&app.client_id))),
            ),
        }
    }

    pub async fn open_install(&self) {
        let _operation = self.owned();
        if let (Some(install), _) = self.pages() {
            self.open(&install).await;
        }
    }

    async fn open(&self, url: &str) {
        let open = lock(&self.open_page).clone();
        let outcome = match open {
            Some(open) => open(url.to_owned()).await,
            None => Err(crate::error::ConnError::text("error.app.notReady")),
        };
        if let Err(error) = outcome {
            tracing::warn!(target: "github-connector", cause = %redact_text(&error.message), "The GitHub page could not be opened.");
        }
    }

    pub async fn repositories(&self) -> Result<Value, GitHubError> {
        let _operation = self.owned();
        let Some(token) = self.access_token().await else {
            return Ok(json!({ "repositories": [], "total": 0 }));
        };
        self.bot_tokens.invalidate();
        self.check_refresh();
        let (repositories, total) = self.installation_repositories(&token).await?;
        let listed: Vec<Value> = repositories.iter().map(|repository| json!({ "fullName": repository.full_name, "private": repository.private })).collect();
        Ok(json!({ "repositories": listed, "total": js_count(total) }))
    }

    pub async fn workflow_catalog(&self) -> Result<Value, GitHubError> {
        let _operation = self.owned();
        let Some(token) = self.access_token().await else {
            return Ok(json!({ "connected": false, "repositories": [] }));
        };
        if self.bot_tokens.due() {
            let _ = self.renew_bot_tokens().await;
        }
        let (repositories, _) = self.installation_repositories(&token).await?;
        let listed: Vec<Value> = repositories
            .iter()
            .map(|repository| {
                let mut parts = repository.full_name.split('/');
                let owner = parts.next().unwrap_or_default();
                let name = parts.next().unwrap_or_default();
                json!({
                    "fullName": repository.full_name,
                    "private": repository.private,
                    "canWrite": self.bot_tokens.for_repository(owner, name).is_some(),
                    "events": repository.events,
                })
            })
            .collect();
        Ok(json!({ "connected": true, "repositories": listed }))
    }

    pub async fn access_token(&self) -> Option<String> {
        let _operation = self.owned();
        let record = self.record()?;
        if !self.agent_connected() {
            return None;
        }
        if !self.needs_refresh(&record) {
            return Some(record.access_token);
        }
        let current = self.refresh().await.or_else(|| self.record())?;
        (self.agent_connected() && !self.access_token_expired(&current)).then_some(current.access_token)
    }

    pub async fn repository_tokens(&self, full_name: &str) -> Option<(String, Option<String>)> {
        let _operation = self.owned();
        let user = self.access_token().await?;
        if self.bot_tokens.due() {
            let _ = self.renew_bot_tokens().await;
        }
        let mut parts = full_name.split('/');
        let owner = parts.next().unwrap_or_default();
        let name = parts.next().unwrap_or_default();
        Some((user, self.bot_tokens.for_repository(owner, name)))
    }

    pub async fn mcp_authorization(&self) -> Option<String> {
        let _operation = self.owned();
        if !self.agent_connected() {
            return None;
        }
        if self.proxy().is_some() {
            return Some(self.state().proxy_secret.clone());
        }
        self.access_token().await
    }

    pub fn mcp_server(&self) -> Option<Value> {
        if !self.agent_connected() {
            return None;
        }
        Some(tools::mcp_server(self.proxy().and_then(|proxy| proxy.url())))
    }

    pub fn agent_environment(&self, inherited: &BTreeMap<String, String>, form: GitConfigForm) -> Vec<(String, String)> {
        if !self.agent_connected() {
            return Vec::new();
        }
        self.tools.agent_environment(inherited, form)
    }

    fn proxy(&self) -> Option<Arc<GitHubMcpProxy>> {
        self.state().proxy.clone()
    }

    pub async fn dispose(&self) {
        let me = self.me();
        self.disposal
            .get_or_init(|| async move {
                me.dispose_work().await;
                let tasks = lock(&me.scope).take().unwrap_or_default();
                for task in &tasks {
                    task.abort();
                }
                for task in tasks {
                    let _ = task.await;
                }
                loop {
                    let settled = me.settled.notified();
                    if me.operations.load(Ordering::SeqCst) == 0 {
                        break;
                    }
                    settled.await;
                }
            })
            .await;
    }

    async fn dispose_work(&self) {
        let proxy = {
            let mut state = self.state();
            state.disposed = true;
            state.generation += 1;
            if let Some(pending) = state.pending.take() {
                pending.cancel.cancel();
            }
            if let Some(timer) = state.refresh_timer.take() {
                timer.abort();
            }
            state.proxy.clone()
        };
        lock(&self.access_listeners).clear();
        self.bot_tokens.clear();
        if let Some(proxy) = proxy {
            proxy.stop().await;
        }
        let _turn = self.queue.lock().await;
        self.tools.remove();
    }

    async fn finish_sign_in(&self, app: GitHubAppConfig, id: u64, cancel: CancellationToken, device: DeviceCode) {
        let outcome = async {
            let now = Arc::clone(&self.now);
            let tokens = flow::poll_device_token(&self.http, &app.client_id, &device, &*now, &cancel).await?;
            register_token_secrets(&tokens.access_token, tokens.refresh_token.as_deref());
            let user = self.read_user(&tokens.access_token, &cancel).await?;
            let record = GitHubRecord {
                access_token: tokens.access_token,
                access_token_expires_at: tokens.access_token_expires_at,
                refresh_token: tokens.refresh_token,
                refresh_token_expires_at: tokens.refresh_token_expires_at,
                login: user.login,
                user_id: user.id,
                avatar_url: user.avatar_url,
                mcp_proxy: Some(self.mcp_proxy_settings()),
            };
            let committed = {
                let _turn = self.queue.lock().await;
                if !self.is_pending(id) || self.state().disposed {
                    false
                } else {
                    self.store_write(record.clone())?;
                    {
                        let mut state = self.state();
                        state.generation += 1;
                        state.pending = None;
                        state.expired = false;
                        state.error = None;
                    }
                    self.bot_tokens.clear();
                    if let Err(error) = self.tools.write(&record, &self.bot_tokens.entries()) {
                        tracing::warn!(target: "github-connector", cause = %redact_text(&error.message()), "The GitHub token files could not be written.");
                    }
                    true
                }
            };
            if !committed {
                return Ok(());
            }
            self.emit_status();
            self.sync_agent_access();
            self.check_refresh();
            Ok::<(), GitHubError>(())
        }
        .await;
        if let Err(error) = outcome
            && !cancel.is_cancelled()
            && self.is_pending(id)
        {
            self.fail(id, &error);
        }
    }

    fn fail(&self, id: u64, error: &GitHubError) {
        {
            let mut state = self.state();
            if let Some(pending) = state.pending.take() {
                if pending.id != id {
                    state.pending = Some(pending);
                } else {
                    pending.cancel.cancel();
                }
            }
            state.error = Some(redact_text(&error.message()));
        }
        if !error.is_flow() {
            tracing::warn!(target: "github-connector", cause = %redact_text(&error.message()), "The GitHub sign-in failed.");
        }
        self.emit_status();
    }

    async fn read_user(&self, access_token: &str, signal: &CancellationToken) -> Result<UserAnswer, GitHubError> {
        let value = self.get_github(USER_URL, access_token, Some(signal), user_answer).await?;
        Ok(value)
    }

    async fn get_github<T>(&self, url: &str, token: &str, signal: Option<&CancellationToken>, decode: fn(&Value) -> Option<T>) -> Result<T, GitHubError> {
        let request = api_headers(HttpRequest::new("GET", url), token);
        let response = match self.http.send(request, signal.cloned().unwrap_or_default()).await {
            Ok(response) => response,
            Err(error) => {
                if signal.is_some_and(CancellationToken::is_cancelled) {
                    return Err(GitHubError::Aborted);
                }
                return Err(flow::unreachable(&error));
            }
        };
        let answer = decode(&response.json().unwrap_or(Value::Null));
        if response.status == 401 {
            self.refused(token);
        }
        match answer {
            Some(answer) if response.ok() => Ok(answer),
            _ => {
                let path = url::Url::parse(url).map(|url| url.path().to_owned()).unwrap_or_default();
                Err(flow::unexpected(&format!("{path} HTTP {}", response.status)))
            }
        }
    }

    async fn installation_repositories(&self, token: &str) -> Result<(Vec<Repository>, f64), GitHubError> {
        let installations_url = format!("https://api.github.com/user/installations?per_page={PAGE_SIZE}");
        let public = async { Ok::<_, GitHubError>(self.public_repositories(token).await.unwrap_or_default()) };
        let (installations, public) = tokio::try_join!(self.get_github(&installations_url, token, None, installations_answer), public)?;
        let mut repositories: Vec<Repository> = Vec::new();
        let events_by_installation: Vec<(f64, bool)> = installations.clone();
        let events_of = |id: f64| events_by_installation.iter().rev().find(|(known, _)| *known == id).map(|(_, events)| *events);
        let mut total = 0.0;
        for (id, _) in &installations {
            let events = events_of(*id).unwrap_or(false);
            let mut page = 1u32;
            loop {
                let url = format!("https://api.github.com/user/installations/{}/repositories?per_page={PAGE_SIZE}&page={page}", number_text(*id));
                let (count, listed) = self.get_github(&url, token, None, repositories_answer).await?;
                if page == 1 {
                    total += count;
                }
                let empty = listed.is_empty();
                for (full_name, private) in listed {
                    repositories.push(Repository { full_name, private, events });
                }
                let listed_all = f64::from(page * PAGE_SIZE) >= count || empty;
                if listed_all || repositories.len() >= MAX_LISTED_REPOSITORIES {
                    break;
                }
                page += 1;
            }
            if repositories.len() >= MAX_LISTED_REPOSITORIES {
                break;
            }
        }
        let mut listed: HashSet<String> = repositories.iter().map(|repository| repository.full_name.to_lowercase()).collect();
        for repository in public {
            if repositories.len() >= MAX_LISTED_REPOSITORIES {
                break;
            }
            let Some(events) = events_of(repository.installation_id) else { continue };
            let key = repository.full_name.to_lowercase();
            if listed.contains(&key) {
                continue;
            }
            listed.insert(key);
            repositories.push(Repository { full_name: repository.full_name, private: false, events });
            total += 1.0;
        }
        let order = english_order();
        repositories.sort_by(|left, right| order.compare(&left.full_name, &right.full_name));
        let count = repositories.len();
        repositories.truncate(MAX_LISTED_REPOSITORIES);
        Ok((repositories, total.max(count as f64)))
    }

    async fn public_repositories(&self, token: &str) -> Result<Vec<PublicRepository>, GitHubError> {
        let now = self.now();
        if let Some((cached_token, at, repositories)) = &self.state().public_cache
            && cached_token == token
            && now - at < PUBLIC_REPOSITORIES_CACHE_MS
        {
            return Ok(repositories.clone());
        }
        let request = HttpRequest::new("POST", api_address(&self.api_url, "/v1/github/public-repositories"))
            .header("Authorization", format!("Bearer {token}"))
            .header("Accept", "application/json");
        let response = self.http.send(request, CancellationToken::new()).await.map_err(|error| match error {
            HttpError::Aborted => GitHubError::Aborted,
            other => flow::unreachable(&other),
        })?;
        if !response.ok() {
            return Ok(Vec::new());
        }
        let Some(repositories) = response.json().as_ref().and_then(public_answer) else {
            return Ok(Vec::new());
        };
        self.state().public_cache = Some((token.to_owned(), self.now(), repositories.clone()));
        Ok(repositories)
    }

    pub async fn can_read(&self, owner: &str, name: &str, signal: &CancellationToken) -> Option<bool> {
        let _operation = self.owned();
        let token = self.access_token().await?;
        let url = format!("https://api.github.com/repos/{}/{}", encode_component(owner), encode_component(name));
        let response = self.http.send(api_headers(HttpRequest::new("GET", url), &token), signal.clone()).await.ok()?;
        if response.status == 404 {
            return Some(false);
        }
        response.ok().then_some(true)
    }

    fn needs_refresh(&self, record: &GitHubRecord) -> bool {
        record.access_token_expires_at.is_some_and(|at| at - self.now() < REFRESH_MARGIN_MS)
    }

    fn access_token_expired(&self, record: &GitHubRecord) -> bool {
        record.access_token_expires_at.is_some_and(|at| at <= self.now())
    }

    fn can_refresh(&self, record: &GitHubRecord) -> bool {
        record.refresh_token.is_some() && record.refresh_token_expires_at.is_none_or(|at| at > self.now())
    }

    fn check_refresh(&self) {
        let Some(record) = self.record() else { return };
        if self.state().disposed || !self.agent_connected() {
            return;
        }
        if self.needs_refresh(&record) {
            self.fork_owned(|me| {
                Box::pin(async move {
                    me.refresh().await;
                })
            });
        }
        if self.bot_tokens.due() {
            self.fork_owned(|me| {
                Box::pin(async move {
                    let _ = me.renew_bot_tokens().await;
                })
            });
        }
    }

    pub async fn renew_bot_tokens(&self) -> Result<(), GitHubError> {
        let cell = Arc::clone(lock(&self.renewing).get_or_insert_with(Default::default));
        let result = cell.get_or_init(|| async { self.run_bot_token_renewal().await }).await.clone();
        let mut renewing = lock(&self.renewing);
        if renewing.as_ref().is_some_and(|known| Arc::ptr_eq(known, &cell)) {
            *renewing = None;
        }
        result
    }

    async fn run_bot_token_renewal(&self) -> Result<(), GitHubError> {
        let generation = self.state().generation;
        let Some(user_token) = self.access_token().await else {
            return Ok(());
        };
        if self.bot_tokens.renew(&user_token, None).await {
            self.refused(&user_token);
        }
        let current = {
            let _turn = self.queue.lock().await;
            let state_ok = {
                let state = self.state();
                !state.disposed && state.generation == generation
            };
            if !state_ok || !self.agent_connected() {
                false
            } else {
                self.tools.write_repositories(&self.bot_tokens.entries())?;
                true
            }
        };
        if !current {
            return Ok(());
        }
        if let Some(proxy) = self.proxy() {
            let mut keep: HashSet<String> = self.bot_tokens.entries().into_iter().map(|(_, token)| token).collect();
            keep.insert(user_token);
            proxy.retain(&keep).await;
        }
        Ok(())
    }

    pub fn refused(&self, token: &str) {
        if self.state().disposed || self.record().is_none_or(|record| record.access_token != token) || !self.agent_connected() {
            return;
        }
        self.fork_owned(|me| {
            Box::pin(async move {
                me.refresh().await;
            })
        });
    }

    async fn refresh(&self) -> Option<GitHubRecord> {
        let cell = Arc::clone(lock(&self.refreshing).get_or_insert_with(Default::default));
        let result = cell.get_or_init(|| async { self.run_refresh().await }).await.clone();
        let mut refreshing = lock(&self.refreshing);
        if refreshing.as_ref().is_some_and(|known| Arc::ptr_eq(known, &cell)) {
            *refreshing = None;
        }
        result
    }

    fn current(&self, generation: u64, version: u64) -> bool {
        let state = self.state();
        !state.disposed && state.generation == generation && state.record_version == version
    }

    async fn run_refresh(&self) -> Option<GitHubRecord> {
        let (generation, version, expired) = {
            let state = self.state();
            (state.generation, state.record_version, state.expired)
        };
        let record = self.record()?;
        let app = self.app.clone()?;
        if expired {
            return None;
        }
        let outcome = self.refresh_record(&record, &app, generation, version).await;
        match outcome {
            Ok(result) => result,
            Err(error) => {
                let failures = {
                    let mut state = self.state();
                    state.refresh_failures += 1;
                    state.refresh_failures
                };
                if failures == 1 {
                    tracing::warn!(target: "github-connector", cause = %redact_text(&error.message()), "The GitHub token could not be refreshed. CodeBot tries again each minute.");
                }
                Some(record)
            }
        }
    }

    async fn refresh_record(&self, record: &GitHubRecord, app: &GitHubAppConfig, generation: u64, version: u64) -> Result<Option<GitHubRecord>, GitHubError> {
        let refresh_token = match &record.refresh_token {
            Some(token) if self.can_refresh(record) => token.clone(),
            _ => {
                let _turn = self.queue.lock().await;
                if self.current(generation, version) {
                    self.expire().await;
                }
                return Ok(None);
            }
        };
        let now = Arc::clone(&self.now);
        let tokens: TokenSet = match flow::refresh_token(&self.http, &app.client_id, &refresh_token, &*now).await {
            Ok(tokens) => tokens,
            Err(error) if error.failure() == Some(Failure::RefreshRejected) => {
                let _turn = self.queue.lock().await;
                if !self.current(generation, version) {
                    return Ok(None);
                }
                let now = self.now();
                let mut ended = record.clone();
                ended.access_token_expires_at = Some(record.access_token_expires_at.unwrap_or(now).min(now));
                ended.refresh_token = None;
                ended.refresh_token_expires_at = None;
                self.store_write(ended)?;
                self.expire().await;
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        register_token_secrets(&tokens.access_token, tokens.refresh_token.as_deref());
        let mut next = record.clone();
        next.access_token = tokens.access_token.clone();
        next.access_token_expires_at = tokens.access_token_expires_at;
        if tokens.refresh_token.is_some() {
            next.refresh_token = tokens.refresh_token.clone();
            next.refresh_token_expires_at = tokens.refresh_token_expires_at;
        }
        let committed = {
            let _turn = self.queue.lock().await;
            if self.current(generation, version) {
                self.store_write(next.clone())?;
                self.tools.write(&next, &self.bot_tokens.entries())?;
                true
            } else {
                false
            }
        };
        self.state().refresh_failures = 0;
        Ok(committed.then_some(next))
    }

    async fn expire(&self) {
        {
            let mut state = self.state();
            state.expired = true;
            state.error = Some(text("error.connector.githubExpired"));
        }
        self.bot_tokens.clear();
        if let Some(proxy) = self.proxy() {
            proxy.retain(&HashSet::new()).await;
        }
        self.tools.remove();
        self.emit_status();
        self.sync_agent_access();
    }

    fn mcp_proxy_settings(&self) -> Option<McpProxy> {
        let state = self.state();
        let port = state.proxy.as_ref().and_then(|proxy| proxy.port())?;
        Some(McpProxy { port: f64::from(port), secret: state.proxy_secret.clone() })
    }

    async fn start_mcp_proxy(&self, record: Option<&GitHubRecord>) {
        if !self.uses_proxy {
            return;
        }
        let saved = record.and_then(|record| record.mcp_proxy.clone().flatten());
        if let Some(saved) = &saved {
            register_secret(&saved.secret);
            self.state().proxy_secret = saved.secret.clone();
        }
        let proxy = GitHubMcpProxy::new(self.upstream_url.clone(), self.proxy_hooks());
        let preferred = saved.as_ref().and_then(|saved| u16::try_from(saved.port as i64).ok());
        let port = match proxy.start(preferred).await {
            Ok(port) => port,
            Err(error) => {
                tracing::warn!(target: "github-connector", cause = %error, "The GitHub MCP server of this computer did not start.");
                return;
            }
        };
        self.state().proxy = Some(proxy);
        let Some(record) = record else { return };
        if saved.as_ref().is_some_and(|saved| saved.port == f64::from(port)) {
            return;
        }
        if record.mcp_proxy.as_ref().is_some_and(Option::is_some) {
            let secret = proxy_secret();
            register_secret(&secret);
            self.state().proxy_secret = secret;
        }
        let mut next = record.clone();
        next.mcp_proxy = Some(self.mcp_proxy_settings());
        if let Err(error) = self.store_write(next) {
            tracing::warn!(target: "github-connector", cause = %redact_text(&error.message()), "The GitHub MCP server port could not be saved.");
        }
    }

    fn proxy_hooks(&self) -> ProxyHooks {
        let secret = self.me.clone();
        let user = self.me.clone();
        let bot = self.me.clone();
        let read = self.me.clone();
        let refused = self.me.clone();
        ProxyHooks {
            secret: Arc::new(move || secret.upgrade().map(|me| me.state().proxy_secret.clone()).unwrap_or_default()),
            user_token: Arc::new(move || {
                let me = user.upgrade();
                Box::pin(async move {
                    match me {
                        Some(me) => me.access_token().await,
                        None => None,
                    }
                })
            }),
            bot_token: Arc::new(move |owner: &str, name: &str| bot.upgrade().and_then(|me| me.bot_tokens.for_repository(owner, name))),
            can_read: Arc::new(move |owner: String, name: String, signal: CancellationToken| {
                let me = read.upgrade();
                Box::pin(async move {
                    match me {
                        Some(me) => me.can_read(&owner, &name, &signal).await,
                        None => None,
                    }
                })
            }),
            refused: Arc::new(move |token: &str| {
                if let Some(me) = refused.upgrade() {
                    me.refused(token);
                }
            }),
        }
    }
}
