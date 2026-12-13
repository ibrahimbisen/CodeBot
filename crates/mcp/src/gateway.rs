//! `src/backend/agent/mcp-gateway.ts` and `src/backend/mcp-handoff-log.ts`: the agent host's MCP servers (the saved
//! list, the built-in servers, the test and the tool call, the drop reports, the redaction of their secrets).
//!
//! The OAuth sign-ins are [`crate::oauth::McpOAuth`]: a signed-in web server gets its stored token (refreshed when it
//! is about to expire) as its `Authorization`. The sign-in proxy is not ported yet (AGENT-ATTN), so no server is
//! proxied and every web server is reached at its own address (without the account fragment). The sign-in offer is
//! "none". Without [`GatewayOptions::oauth`] no server signs in.
use crate::Failure;
use crate::oauth::{McpOAuth, Opener, ProbeAuth};
use crate::probe::{
    CallOutcome, ProbeEnv, ProbeOAuth, ProbeOutcome, SignInPlace, TokenSource, call_mcp_server_tool,
    inspect_mcp_server, mcp_oauth_account_key,
};
use crate::redaction::{mcp_secret_values, redact_mcp_values};
use crate::shapes::{EndpointAnswer, EndpointSource, McpEndpoint, McpToolRuntimes};
use crate::store::{McpServerStore, mcp_server_error};
use crate::texts::{Param, text, text_with};
use crate::{BoxFuture, net};
use codebot_runtime::tools::net::mcp::{McpServerConfig, mcp_config_error, normalize_mcp_config};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// `GITHUB_CONNECTOR_MCP_SERVER_ID`.
pub const GITHUB_CONNECTOR_MCP_SERVER_ID: &str = "codebot-github";
/// `SIGN_IN_FAILURE_CHECK_MS`.
const SIGN_IN_FAILURE_CHECK: Duration = Duration::from_millis(5_000);
/// The error code of a server that a provider did not get.
pub const MCP_SERVER_NOT_STARTED: &str = "mcp_server_not_started";

/// `RuntimeRefreshTiming`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshTiming {
    Now,
    AfterBackgroundWork,
}

impl RefreshTiming {
    pub fn as_str(self) -> &'static str {
        match self {
            RefreshTiming::Now => "now",
            RefreshTiming::AfterBackgroundWork => "after-background-work",
        }
    }
}

/// `McpGatewayHooks`, and the gateway's logger.
pub trait GatewayHooks: Send + Sync {
    /// `emitError(code, text)`.
    fn emit_error(&self, code: &str, text: &str);
    /// `refreshAllAgentRuntimes(timing)`.
    fn refresh_all_agent_runtimes(&self, timing: RefreshTiming) -> BoxFuture<'_, Result<(), Failure>>;
    /// `logger.warn(message, data)`.
    fn warn(&self, message: &str, data: Value);
}

/// `GitHubConnectorSource`.
pub trait GitHubConnectorSource: Send + Sync {
    fn mcp_server(&self) -> Option<McpServerConfig>;
    fn mcp_authorization(&self) -> BoxFuture<'_, Result<Option<String>, Failure>>;
}

/// `TestMcpServerOptions` (the sign-in opener and its deep link come with the OAuth port).
#[derive(Debug, Clone, Copy, Default)]
pub struct TestOptions {
    pub interactive: bool,
    pub stored_credentials: bool,
    pub sign_in_place: Option<SignInPlace>,
}

/// `McpServerDrop`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpServerDrop {
    pub name: String,
    /// `McpDropReason`: `command_not_found`, `unusable`, `failed_in_provider`, ...
    pub reason: String,
    pub detail: String,
    pub sign_in: bool,
}

/// `McpHandoffLog`: the names and the secret values of the servers that went to an agent.
#[derive(Debug, Default)]
pub struct McpHandoffLog {
    names: Vec<String>,
    values: Vec<String>,
}

impl McpHandoffLog {
    pub fn record(&mut self, configs: &[McpServerConfig]) -> Vec<McpServerConfig> {
        for config in configs {
            if !self.names.contains(&config.name) {
                self.names.push(config.name.clone());
            }
        }
        for value in mcp_secret_values(configs) {
            self.add_value(value);
        }
        configs.to_vec()
    }

    /// `recordSecret(value)`: a value of 4 or more UTF-16 units.
    pub fn record_secret(&mut self, value: &str) {
        if crate::js::utf16_len(value) >= 4 {
            self.add_value(value.to_owned());
        }
    }

    fn add_value(&mut self, value: String) {
        if !self.values.contains(&value) {
            self.values.push(value);
        }
    }

    pub fn names(&self) -> Vec<String> {
        self.names.clone()
    }

    pub fn values(&self) -> Vec<String> {
        self.values.clone()
    }
}

#[derive(Default)]
struct State {
    handoff: McpHandoffLog,
    reported_drops: HashSet<String>,
    reported_missing_commands: HashMap<String, String>,
    tested_tools: HashMap<String, String>,
    provider_failed_starts: HashSet<String>,
    sign_in_failures: HashMap<String, String>,
}

/// What the gateway is built from (`McpGatewayOptions`).
pub struct GatewayOptions {
    pub servers: McpServerStore,
    /// `credentials.mcpToolRuntimes`.
    pub tool_runtimes: Arc<dyn Fn() -> McpToolRuntimes + Send + Sync>,
    pub computer_use_mcp_server: Arc<dyn Fn() -> Option<McpServerConfig> + Send + Sync>,
    pub github_connector: Option<Arc<dyn GitHubConnectorSource>>,
    pub hooks: Arc<dyn GatewayHooks>,
    /// The fetch and the folders of the probe.
    pub probe: ProbeEnv,
    /// The clock of the saved rows (`new Date().toISOString()`).
    pub now: Arc<dyn Fn() -> String + Send + Sync>,
    /// `McpOAuth`: the sign-ins of the web servers (`None`: no server signs in).
    pub oauth: Option<Arc<McpOAuth>>,
}

/// `McpGateway`.
#[derive(Clone)]
pub struct McpGateway {
    inner: Arc<Inner>,
}

struct Inner {
    options: GatewayOptions,
    state: Mutex<State>,
}

/// The GitHub connector's token as the probe's token.
struct FixedToken(Option<String>);

impl TokenSource for FixedToken {
    fn access_token<'a>(&'a self, _url: &'a str) -> BoxFuture<'a, Result<Option<String>, Failure>> {
        Box::pin(async move { Ok(self.0.clone()) })
    }
}

/// `options.mcpEndpoint` of the thread lifecycle (`#mcp.endpoint(config, agentId)`).
impl EndpointSource for McpGateway {
    fn endpoint<'a>(
        &'a self,
        config: &'a McpServerConfig,
        agent_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<EndpointAnswer, Failure>> {
        Box::pin(McpGateway::endpoint(self, config, agent_id))
    }
}

impl McpGateway {
    pub fn new(options: GatewayOptions) -> Self {
        Self { inner: Arc::new(Inner { options, state: Mutex::new(State::default()) }) }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.inner.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn servers(&self) -> &McpServerStore {
        &self.inner.options.servers
    }

    fn hooks(&self) -> &Arc<dyn GatewayHooks> {
        &self.inner.options.hooks
    }

    /// `handoffLog()`: the names and the values so far.
    pub fn handoff_names(&self) -> Vec<String> {
        self.state().handoff.names()
    }

    pub fn handoff_values(&self) -> Vec<String> {
        self.state().handoff.values()
    }

    /// `toolRuntimes()`.
    pub fn tool_runtimes(&self) -> McpToolRuntimes {
        (self.inner.options.tool_runtimes)()
    }

    /// `endpoint(config, agentId)`.
    pub async fn endpoint(&self, config: &McpServerConfig, _agent_id: Option<&str>) -> Result<EndpointAnswer, Failure> {
        if config.id == GITHUB_CONNECTOR_MCP_SERVER_ID {
            let authorization = self.github_authorization().await?;
            return Ok(EndpointAnswer::Endpoint(McpEndpoint {
                url: config.url.clone(),
                authorization,
                proxied: false,
            }));
        }
        let authorization = match (&self.inner.options.oauth, config.transport == "http") {
            (Some(oauth), true) => oauth.access_token(&config.url).await?,
            _ => None,
        };
        if let Some(token) = authorization.as_deref().filter(|token| !token.is_empty()) {
            self.state().handoff.record_secret(token);
        }
        Ok(EndpointAnswer::Endpoint(McpEndpoint {
            url: net::without_mcp_account_fragment(&config.url),
            authorization,
            proxied: false,
        }))
    }

    /// The stored tokens for a probe, and a sign-in when an opener is given.
    fn probe_auth(&self, open: Option<Opener>) -> Option<ProbeAuth> {
        self.inner.options.oauth.as_ref().map(|oauth| ProbeAuth { oauth: Arc::clone(oauth), open })
    }

    async fn github_authorization(&self) -> Result<Option<String>, Failure> {
        let Some(github) = &self.inner.options.github_connector else { return Ok(None) };
        let token = github.mcp_authorization().await?;
        if let Some(token) = token.as_deref().filter(|token| !token.is_empty()) {
            self.state().handoff.record_secret(token);
        }
        Ok(token)
    }

    /// `proxyFingerprint(configs)`: no server is proxied without sign-ins.
    pub fn proxy_fingerprint(&self, _configs: &[McpServerConfig]) -> Option<String> {
        None
    }

    /// `proxiedServerIds(configs)`.
    pub fn proxied_server_ids(&self, _configs: &[McpServerConfig]) -> Vec<String> {
        Vec::new()
    }

    /// `recordFailedStart(config)`.
    pub fn record_failed_start(&self, config: &McpServerConfig) {
        self.state().provider_failed_starts.insert(config.id.clone());
    }

    /// `record(configs)`.
    pub fn record(&self, configs: &[McpServerConfig]) -> Vec<McpServerConfig> {
        self.state().handoff.record(configs)
    }

    /// `list()` (the store throws when the database fails).
    pub fn list(&self) -> Result<Vec<McpServerConfig>, Failure> {
        self.servers().list()
    }

    /// `save({ config })`.
    pub async fn save(&self, config: &McpServerConfig) -> Result<Vec<McpServerConfig>, Failure> {
        let previous = self.list()?.into_iter().find(|row| row.id == config.id);
        self.servers().save(config, &(self.inner.options.now)())?;
        let timing = if previous.is_some() { RefreshTiming::Now } else { RefreshTiming::AfterBackgroundWork };
        let names = [Some(config.name.clone()), previous.map(|row| row.name)];
        self.changed(timing, &names).await
    }

    /// `remove({ mcpServerId })`.
    pub async fn remove(&self, mcp_server_id: &str) -> Result<Vec<McpServerConfig>, Failure> {
        let removed = self.list()?.into_iter().find(|row| row.id == mcp_server_id);
        self.servers().remove(mcp_server_id)?;
        self.state().provider_failed_starts.remove(mcp_server_id);
        let list = self.changed(RefreshTiming::Now, &[removed.as_ref().map(|row| row.name.clone())]).await?;
        let resource =
            removed.as_ref().filter(|row| row.transport == "http").and_then(|row| mcp_oauth_account_key(&row.url));
        if let Some(resource) = resource
            && !list
                .iter()
                .any(|row| row.transport == "http" && mcp_oauth_account_key(&row.url).as_ref() == Some(&resource))
        {
            self.state().sign_in_failures.remove(&resource);
            if let (Some(oauth), Some(removed)) = (&self.inner.options.oauth, &removed) {
                oauth.forget(&removed.url)?;
            }
        }
        Ok(list)
    }

    /// `setEnabled({ mcpServerId, enabled })`.
    pub async fn set_enabled(&self, mcp_server_id: &str, enabled: bool) -> Result<Vec<McpServerConfig>, Failure> {
        let changed = self.list()?.into_iter().find(|row| row.id == mcp_server_id);
        self.servers().set_enabled(mcp_server_id, enabled, &(self.inner.options.now)())?;
        let timing = if enabled { RefreshTiming::AfterBackgroundWork } else { RefreshTiming::Now };
        self.changed(timing, &[changed.map(|row| row.name)]).await
    }

    /// `changed(timing, changedServers)`.
    pub async fn changed(
        &self,
        timing: RefreshTiming,
        names: &[Option<String>],
    ) -> Result<Vec<McpServerConfig>, Failure> {
        {
            let mut state = self.state();
            state.reported_drops.clear();
            for name in names.iter().flatten() {
                state.reported_missing_commands.remove(name);
            }
        }
        self.hooks().refresh_all_agent_runtimes(timing).await?;
        self.list()
    }

    /// `migrateCatalogRows()`.
    pub fn migrate_catalog_rows(&self) -> Result<i64, Failure> {
        self.servers().migrate_catalog_rows(&(self.inner.options.now)())
    }

    /// `test({ config }, options)`: `{ toolCount, error }`.
    pub async fn test(&self, config: &McpServerConfig, options: TestOptions) -> Result<(u64, Option<String>), Failure> {
        self.test_with(config, options, None).await
    }

    /// `test({ config }, { ...options, open })`: an interactive test signs in with `open` (the gateway's browser when
    /// it is `None`).
    async fn test_with(
        &self,
        config: &McpServerConfig,
        options: TestOptions,
        open: Option<Opener>,
    ) -> Result<(u64, Option<String>), Failure> {
        let config = normalize_mcp_config(config);
        if let Some(error) = mcp_config_error(&config) {
            return Err(Failure::error(error));
        }
        if options.interactive {
            let open = open.or_else(|| self.inner.options.oauth.as_ref().map(|oauth| oauth.default_opener()));
            let auth = self.probe_auth(open);
            let outcome = self.probe(&config, auth.as_ref().map(|auth| auth as &dyn ProbeOAuth), options.sign_in_place).await?;
            return Ok((outcome.tool_count, outcome.error));
        }
        let auth = if options.stored_credentials { self.probe_auth(None) } else { None };
        let outcome =
            self.probe(&config, auth.as_ref().map(|auth| auth as &dyn ProbeOAuth), options.sign_in_place).await?;
        self.refresh_for_tested_tools(&config, &outcome).await?;
        Ok((outcome.tool_count, outcome.error))
    }

    async fn probe(
        &self,
        config: &McpServerConfig,
        oauth: Option<&dyn ProbeOAuth>,
        place: Option<SignInPlace>,
    ) -> Result<ProbeOutcome, Failure> {
        inspect_mcp_server(config, None, &self.tool_runtimes(), oauth, place, &self.inner.options.probe).await
    }

    /// `#refreshForTestedTools(config, outcome)`: a saved server whose tools changed refreshes the agents.
    async fn refresh_for_tested_tools(&self, config: &McpServerConfig, outcome: &ProbeOutcome) -> Result<(), Failure> {
        if outcome.error.is_some() {
            return Ok(());
        }
        let saved = self.servers().list_enabled()?.into_iter().find(|row| row.id == config.id);
        let Some(saved) = saved else { return Ok(()) };
        let key = fingerprint(&saved);
        let mut enabled = config.clone();
        enabled.enabled = true;
        if key.is_none() || key != fingerprint(&enabled) {
            return Ok(());
        }
        let key = key.unwrap_or_default();
        let mut names = outcome.tools.clone();
        crate::js::js_sort(&mut names);
        let tools = std::iter::once(outcome.tool_count.to_string()).chain(names).collect::<Vec<_>>().join("\u{0}");
        let failed_start = self.state().provider_failed_starts.contains(&config.id);
        if self.state().tested_tools.get(&key) == Some(&tools) && !failed_start {
            return Ok(());
        }
        self.hooks().refresh_all_agent_runtimes(RefreshTiming::AfterBackgroundWork).await?;
        let mut state = self.state();
        if failed_start {
            state.provider_failed_starts.remove(&config.id);
        }
        state.tested_tools.insert(key, tools);
        Ok(())
    }

    /// `inspect(config, tested)`.
    pub async fn inspect(&self, config: &McpServerConfig, tested: bool) -> Result<ProbeOutcome, Failure> {
        let normalized = normalize_mcp_config(config);
        if let Some(error) = mcp_config_error(&normalized) {
            let headers_only = {
                let mut without = normalized.clone();
                without.headers.clear();
                mcp_config_error(&without).is_none()
            };
            if !headers_only {
                return Err(Failure::error(error));
            }
        }
        let auth = self.probe_auth(None);
        let outcome =
            self.probe(&normalized, auth.as_ref().map(|auth| auth as &dyn ProbeOAuth), Some(SignInPlace::Here)).await?;
        if tested {
            self.refresh_for_tested_tools(&normalized, &outcome).await?;
        }
        Ok(outcome)
    }

    /// `callTool(config, name, args)`.
    pub async fn call_tool(
        &self,
        config: &McpServerConfig,
        name: &str,
        arguments: &Value,
    ) -> Result<CallOutcome, Failure> {
        let github =
            if config.id == GITHUB_CONNECTOR_MCP_SERVER_ID { Some(self.github_authorization().await?) } else { None };
        let token = github.map(FixedToken);
        let stored = if token.is_none() && config.transport == "http" { self.probe_auth(None) } else { None };
        let oauth = match (&token, &stored) {
            (Some(token), _) => Some(token as &dyn TokenSource),
            (None, Some(stored)) => Some(stored as &dyn TokenSource),
            (None, None) => None,
        };
        call_mcp_server_tool(config, name, arguments, &self.tool_runtimes(), oauth, &self.inner.options.probe).await
    }

    /// `signIn(input, open)`: the interactive test (the page opens with `open`, else in the browser of this computer),
    /// then the sign-in failure of the address.
    pub async fn sign_in(
        &self,
        config: &McpServerConfig,
        open: Option<Opener>,
    ) -> Result<(u64, Option<String>), Failure> {
        let options =
            TestOptions { interactive: true, stored_credentials: false, sign_in_place: Some(SignInPlace::Here) };
        let (tool_count, error) = self.test_with(config, options, open).await?;
        let resource = mcp_oauth_account_key(&config.url);
        let enabled = self.servers().list_enabled()?;
        let in_use = resource.as_ref().is_some_and(|resource| {
            enabled
                .iter()
                .any(|row| row.transport == "http" && mcp_oauth_account_key(&row.url).as_ref() == Some(resource))
        });
        if error.is_none() && in_use {
            self.hooks().refresh_all_agent_runtimes(RefreshTiming::AfterBackgroundWork).await?;
        }
        if let Some(resource) = resource {
            let mut state = self.state();
            match &error {
                None => {
                    state.sign_in_failures.remove(&resource);
                }
                Some(error) if *error != text("error.backend.mcpSignInCancelled") => {
                    state.sign_in_failures.insert(resource, error.clone());
                }
                Some(_) => {}
            }
        }
        Ok((tool_count, error))
    }

    /// `signInFailure(url)`.
    pub fn sign_in_failure(&self, url: &str) -> Option<String> {
        let resource = mcp_oauth_account_key(url)?;
        self.state().sign_in_failures.get(&resource).filter(|failure| !failure.is_empty()).cloned()
    }

    /// `cancelSignIn(url)`.
    pub fn cancel_sign_in(&self, url: &str) {
        if let Some(oauth) = &self.inner.options.oauth {
            oauth.cancel_sign_in(url);
        }
    }

    /// `signInLink(url)`.
    pub fn sign_in_link(&self, url: &str) -> Option<String> {
        self.inner.options.oauth.as_ref()?.sign_in_link(url)
    }

    /// `receiveSignInAddress(url, address)`.
    pub fn receive_sign_in_address(&self, url: &str, address: &str) -> &'static str {
        match &self.inner.options.oauth {
            Some(oauth) => oauth.receive_sign_in_address(url, address),
            None => "ended",
        }
    }

    /// `signOut({ mcpServerId })`.
    pub fn sign_out(&self, mcp_server_id: &str) -> Result<Vec<Value>, Failure> {
        if let (Some(oauth), Some(row)) = (&self.inner.options.oauth, self.http_row(mcp_server_id)?) {
            oauth.sign_out(&row.url)?;
            if let Some(resource) = mcp_oauth_account_key(&row.url) {
                self.state().sign_in_failures.remove(&resource);
            }
        }
        self.sign_ins()
    }

    /// `signInApp({ mcpServerId })`.
    pub fn sign_in_app(&self, mcp_server_id: &str) -> Value {
        let Some(oauth) = &self.inner.options.oauth else { return json!({ "redirectUrl": null, "app": null }) };
        match self.http_row(mcp_server_id).ok().flatten() {
            Some(config) => json!({
                "redirectUrl": oauth.sign_in_app_redirect_url(&config.url),
                "app": oauth.sign_in_app(&config.url),
            }),
            None => json!({ "redirectUrl": oauth.default_redirect_url(), "app": null }),
        }
    }

    /// `saveSignInApp(input)` and `removeSignInApp(input)`: the server must be a saved web server.
    pub fn sign_in_app_target(&self, mcp_server_id: &str) -> Result<(McpServerConfig, Arc<McpOAuth>), Failure> {
        let Some(config) = self.http_row(mcp_server_id)? else {
            return Err(mcp_server_error(text("error.backend.mcpSignInAppNoServer")));
        };
        match &self.inner.options.oauth {
            Some(oauth) => Ok((config, Arc::clone(oauth))),
            None => Err(mcp_server_error(text("error.backend.mcpSignInAppUnavailable"))),
        }
    }

    pub async fn save_sign_in_app(
        &self,
        mcp_server_id: &str,
        client_id: &str,
        client_secret: Option<&str>,
        scope: &str,
    ) -> Result<Value, Failure> {
        let (config, oauth) = self.sign_in_app_target(mcp_server_id)?;
        if client_id.trim().is_empty() {
            return Err(mcp_server_error(text("error.backend.mcpSignInAppClientId")));
        }
        if oauth.save_sign_in_app(&config.url, client_id, client_secret, scope)? {
            self.hooks().refresh_all_agent_runtimes(RefreshTiming::Now).await?;
        }
        Ok(self.sign_in_app(mcp_server_id))
    }

    pub async fn remove_sign_in_app(&self, mcp_server_id: &str) -> Result<Value, Failure> {
        let (config, oauth) = self.sign_in_app_target(mcp_server_id)?;
        if oauth.remove_sign_in_app(&config.url)? {
            self.hooks().refresh_all_agent_runtimes(RefreshTiming::Now).await?;
        }
        Ok(self.sign_in_app(mcp_server_id))
    }

    pub fn receive_authorization_code(&self, state: &str, code: &str) -> bool {
        self.inner.options.oauth.as_ref().is_some_and(|oauth| oauth.receive_authorization_code(state, code))
    }

    fn http_row(&self, mcp_server_id: &str) -> Result<Option<McpServerConfig>, Failure> {
        Ok(self.list()?.into_iter().find(|row| row.id == mcp_server_id && row.transport == "http"))
    }

    /// `signIns()`: `McpSignInState` of every web server.
    pub fn sign_ins(&self) -> Result<Vec<Value>, Failure> {
        Ok(self
            .list()?
            .into_iter()
            .filter(|row| row.transport == "http")
            .map(|row| {
                let (signed_in, needs) = match &self.inner.options.oauth {
                    Some(oauth) => (oauth.signed_in(&row.url), oauth.needs_sign_in(&row.url)),
                    None => (false, false),
                };
                json!({ "mcpServerId": row.id, "signedIn": signed_in, "needsSignIn": needs })
            })
            .collect())
    }

    /// `signInOffer(config)`.
    pub fn sign_in_offer(&self, _config: &McpServerConfig) -> &'static str {
        "none"
    }

    /// `enabled()`: the saved enabled servers and the built-in ones, noted in the handoff log.
    pub fn enabled(&self) -> Result<Vec<McpServerConfig>, Failure> {
        let configured = self.servers().list_enabled()?;
        let mut all = configured.clone();
        all.extend(self.built_in_of(&configured));
        Ok(self.record(&all))
    }

    /// `builtIn()`.
    pub fn built_in(&self) -> Result<Vec<McpServerConfig>, Failure> {
        Ok(self.built_in_of(&self.servers().list_enabled()?))
    }

    fn built_in_of(&self, configured: &[McpServerConfig]) -> Vec<McpServerConfig> {
        let mut built_in = Vec::new();
        if let Some(computer_use) = (self.inner.options.computer_use_mcp_server)() {
            built_in.push(computer_use);
        }
        let github = self.inner.options.github_connector.as_ref().and_then(|github| github.mcp_server());
        if let Some(github) = github
            && !configured.iter().any(|row| row.name == github.name)
        {
            built_in.push(github);
        }
        built_in
    }

    /// `reportDrops(provider, drops)`.
    pub fn report_drops(&self, provider: &str, drops: &[McpServerDrop]) {
        for drop in drops {
            if !self.claim_drop_report(provider, drop) {
                continue;
            }
            self.hooks().warn(
                "An MCP server was not given to a provider.",
                json!({ "provider": provider, "server": drop.name, "reason": drop.reason, "detail": self.redact(&drop.detail) }),
            );
            if drop.sign_in {
                self.report_sign_in_failure(provider, &drop.name, &drop.detail);
                continue;
            }
            self.hooks().emit_error(MCP_SERVER_NOT_STARTED, &drop_text(provider, drop));
        }
    }

    fn claim_drop_report(&self, provider: &str, drop: &McpServerDrop) -> bool {
        let mut state = self.state();
        if drop.reason == crate::shapes::COMMAND_NOT_FOUND {
            if state.reported_missing_commands.get(&drop.name) == Some(&drop.detail) {
                return false;
            }
            state.reported_missing_commands.insert(drop.name.clone(), drop.detail.clone());
            return true;
        }
        let key = [provider, &drop.name, &drop.reason, &drop.detail].join("\u{0}");
        state.reported_drops.insert(key)
    }

    /// `reportSignInFailure(provider, name, signInText)`: a server that takes a key, not a sign-in, gets the key text
    /// (the check runs for at most 5 seconds in the background).
    pub fn report_sign_in_failure(&self, provider: &str, name: &str, sign_in_text: &str) {
        // A store that cannot be read counts as "no such server" (TS would throw out of the drop report).
        let enabled = self.servers().list_enabled().unwrap_or_default();
        let config = enabled.into_iter().find(|row| row.transport == "http" && row.name == name);
        let Some(config) = config else {
            self.hooks().emit_error(MCP_SERVER_NOT_STARTED, sign_in_text);
            return;
        };
        let label = codebot_runtime::thread_lifecycle::provider::provider_label(provider).to_owned();
        let key_text = text_with(
            "error.backend.mcpServerKeyForProvider",
            &[("provider", Param::Text(&label)), ("name", Param::Text(name))],
        );
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            // Without a runtime the background check cannot run: the sign-in text is shown as is.
            self.hooks().emit_error(MCP_SERVER_NOT_STARTED, sign_in_text);
            return;
        };
        let gateway = self.clone();
        let sign_in_text = sign_in_text.to_owned();
        handle.spawn(async move {
            let found = tokio::time::timeout(SIGN_IN_FAILURE_CHECK, gateway.inspect(&config, false)).await;
            let needs_key = matches!(&found, Ok(Ok(outcome)) if outcome.needs == Some("key"));
            gateway.hooks().emit_error(MCP_SERVER_NOT_STARTED, if needs_key { &key_text } else { &sign_in_text });
        });
    }

    /// `redact(text)`.
    pub fn redact(&self, text: &str) -> String {
        redact_mcp_values(text, &self.secret_values(), codebot_runtime::redaction::redact_text)
    }

    /// `redactForAgent(text)`.
    pub fn redact_for_agent(&self, text: &str) -> String {
        redact_mcp_values(text, &self.secret_values(), codebot_runtime::redaction::redact_secrets)
    }

    fn secret_values(&self) -> Vec<String> {
        // A store that cannot be read masks only the handed-off values.
        let mut values = mcp_secret_values(&self.list().unwrap_or_default());
        values.extend(self.state().handoff.values());
        values
    }
}

/// `mcpFingerprintValues([config])[0]`.
fn fingerprint(config: &McpServerConfig) -> Option<String> {
    codebot_runtime::thread_lifecycle::mcp::mcp_fingerprint_values(&[config.to_json()]).into_iter().next()
}

/// `dropText(provider, drop)`.
fn drop_text(provider: &str, drop: &McpServerDrop) -> String {
    if drop.reason == "failed_in_provider" {
        return drop.detail.clone();
    }
    if drop.reason == crate::shapes::COMMAND_NOT_FOUND && is_program_path(&drop.detail) {
        return text_with("error.backend.mcpServerProgramMissing", &[("name", Param::Text(&drop.name))]);
    }
    let label = codebot_runtime::thread_lifecycle::provider::provider_label(provider);
    format!("{label} did not get the MCP server \"{}\". {}", drop.name, drop.detail)
}

/// `isProgramPath(detail)`: the command of a `Command not found: <command>` text starts at `~` or is absolute.
fn is_program_path(detail: &str) -> bool {
    let command = detail
        .strip_prefix("Command not found: ")
        .filter(|command| !command.is_empty() && !command.contains('\n'))
        .map(codebot_runtime::js_text::js_trim)
        .unwrap_or_default();
    command.starts_with('~') || crate::js::is_absolute(command)
}
