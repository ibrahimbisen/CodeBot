//! The MCP part of the agent service (`#mcp` of `agent-service.ts`): the gateway of `codebot_mcp::gateway`
//! (`agent/mcp-gateway.ts`, with the OAuth sign-ins of `codebot_mcp::oauth`) on the app database, the 15 MCP methods of `AgentService`, the thread
//! lifecycle's MCP options and ports, and the MCP redaction of the host.
//!
//! Owner: AGENT-ATTN. The gateway is made on first use ([`gateway`]); the app's values come in through the setters
//! ([`set_agent_access`], [`set_tool_runtimes`], [`set_computer_use_server`], [`set_github_connector`]), and until a
//! setter runs the answer is the one of an app without that value (every agent may use every server, no tool runtimes,
//! no computer use, no GitHub tools).
use crate::error::{AgentError, AgentResult};
use crate::host::{AgentHost, ReportedError};
use crate::ports::{Answer, PortRequest};
use codebot_db::endpoints::MainDb;
use codebot_mcp::gateway::{
    GITHUB_CONNECTOR_MCP_SERVER_NAME, GatewayHooks, GatewayOptions, GitHubConnectorSource, McpGateway, McpServerDrop,
    RefreshTiming, TestOptions,
};
use codebot_mcp::oauth::{MCP_OAUTH_DEEP_LINK, MCP_OAUTH_FILE, McpOAuth, Opener, RecordCipher};
use codebot_mcp::oauth_proxy::{MCP_OAUTH_PROXY_FILE, ProxySettingsFile, ProxySettingsStore};
use codebot_mcp::probe::{ProbeEnv, SignInPlace};
use codebot_mcp::shapes::{EndpointSource, McpToolRuntimes, Platform, usable_mcp_servers};
use codebot_mcp::store::{McpRows, McpServerStore};
use codebot_mcp::{BoxFuture, Failure};
use codebot_runtime::tools::net::mcp::{COMPUTER_USE_MCP_SERVER_ID, COMPUTER_USE_MCP_SERVER_NAME, McpServerConfig};
use serde_json::{Value, json};
use std::sync::{Arc, OnceLock, PoisonError, RwLock, Weak};

/// `mcpAgentAccess(mcpServerId, agentId)`: whether an agent may use a saved server (REV-BD's access store,
/// `channels::mcp_servers::mcp_access_store(context).allows_agent`).
pub type AgentAccess = Arc<dyn Fn(&str, &str) -> bool + Send + Sync>;
/// `credentials.mcpToolRuntimes()`: the app's tool runtimes (bin folders, command aliases, catalog command).
pub type ToolRuntimesSource = Arc<dyn Fn() -> McpToolRuntimes + Send + Sync>;
/// `options.prepareMcpTest(config)`: waits until the app's own runner is ready when the server needs it.
pub type TestPreparation = Arc<dyn Fn(&McpServerConfig) -> BoxFuture<'static, ()> + Send + Sync>;
/// `computerUseMcpServer()`: the built-in computer use server, when it is on.
pub type ComputerUseSource = Arc<dyn Fn() -> Option<McpServerConfig> + Send + Sync>;

pub type GitHubSource = Arc<dyn GitHubConnectorSource>;

/// The MCP state of the host ([`crate::service_parts::Parts::mcp`]).
#[derive(Default)]
pub struct McpPart {
    gateway: OnceLock<McpGateway>,
    agent_access: RwLock<Option<AgentAccess>>,
    tool_runtimes: Arc<RwLock<Option<ToolRuntimesSource>>>,
    test_preparation: RwLock<Option<TestPreparation>>,
    computer_use: Arc<RwLock<Option<ComputerUseSource>>>,
    github: Arc<RwLock<Option<GitHubSource>>>,
    /// The app's secret cipher for the MCP sign-in file (`codebot-mcp-oauth-v1.json`).
    oauth_cipher: Arc<RwLock<Option<Arc<dyn RecordCipher>>>>,
}

/// The `db:mcp.*` calls of the store on the app database (`McpServerStore(store.database)`).
struct Rows(Arc<MainDb>);

impl McpRows for Rows {
    fn call(&self, method: &str, input: &Value) -> Result<Value, Failure> {
        self.0.call(method, input).map_err(|error| Failure::error(error.message))
    }
}

struct AppGitHub(Arc<RwLock<Option<GitHubSource>>>);

impl AppGitHub {
    fn source(&self) -> Option<GitHubSource> {
        self.0.read().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

impl GitHubConnectorSource for AppGitHub {
    fn mcp_server(&self) -> Option<McpServerConfig> {
        self.source()?.mcp_server()
    }

    fn mcp_authorization(&self) -> BoxFuture<'_, Result<Option<String>, Failure>> {
        Box::pin(async move {
            match self.source() {
                Some(source) => source.mcp_authorization().await,
                None => Ok(None),
            }
        })
    }
}

/// The gateway's hooks: `#emitError(code, error)`, `#threads.refreshAllAgentRuntimes(timing)`, `logger.warn`.
struct Hooks(Weak<AgentHost>);

impl GatewayHooks for Hooks {
    fn emit_error(&self, code: &str, text: &str) {
        if let Some(host) = self.0.upgrade() {
            host.emit_error(code, &ReportedError::error(text, None), None, None, None);
        }
    }

    fn refresh_all_agent_runtimes(&self, timing: RefreshTiming) -> BoxFuture<'_, Result<(), Failure>> {
        Box::pin(async move {
            let Some(host) = self.0.upgrade() else { return Ok(()) };
            crate::engine_routes::thread_calls::refresh_all_agent_runtimes(&host, timing.as_str())
                .await
                .map_err(|error| Failure::error(error.message))
        })
    }

    fn warn(&self, message: &str, data: Value) {
        tracing::warn!(target: "mcp-gateway", data = %data, "{message}");
    }
}

/// `new Date().toISOString()`.
fn now_iso() -> String {
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX));
    codebot_db::schema::iso_from_millis(millis)
}

/// The folders of the probe and the lookup: the host's home folder (`os.homedir()`) and the process launch path.
fn platform(host: &AgentHost) -> Platform {
    Platform { home: host.home().display().to_string(), launch_path: Platform::current().launch_path }
}

pub fn close_gateway(host: &AgentHost) {
    if let Some(gateway) = host.parts().mcp.gateway.get() {
        gateway.close();
    }
}

/// The host's gateway (made on the first call).
pub fn gateway(host: &AgentHost) -> McpGateway {
    let part = &host.parts().mcp;
    part.gateway
        .get_or_init(|| {
            let me = host.arc().map(|host| Arc::downgrade(&host)).unwrap_or_default();
            let runtimes = Arc::clone(&part.tool_runtimes);
            let computer_use = Arc::clone(&part.computer_use);
            let github = AppGitHub(Arc::clone(&part.github));
            let cipher = Arc::clone(&part.oauth_cipher);
            let proxy_cipher = Arc::clone(&part.oauth_cipher);
            let browser = me.clone();
            let open: Opener = Arc::new(move |url: String| {
                let host = browser.upgrade();
                Box::pin(async move {
                    let Some(host) = host else { return Err(codebot_mcp::texts::text("error.backend.mcpSignInNoBrowser")) };
                    host.services().shell().open_link(&url).await.map_err(|error| error.message)
                })
            });
            let oauth = McpOAuth::new(
                host.user_data().join(MCP_OAUTH_FILE),
                Arc::new(move || cipher.read().unwrap_or_else(PoisonError::into_inner).clone()),
                codebot_mcp::fetch::global(),
                open,
            )
            // `mcpOAuthDeepLink`: the packaged app receives `codebot://` links (a debug build is not registered).
            .with_deep_link(Arc::new(|| (!cfg!(debug_assertions)).then(|| MCP_OAUTH_DEEP_LINK.to_owned())));
            let proxy_settings: Arc<dyn ProxySettingsStore> = Arc::new(ProxySettingsFile::new(
                host.user_data().join(MCP_OAUTH_PROXY_FILE),
                Arc::new(move || proxy_cipher.read().unwrap_or_else(PoisonError::into_inner).clone()),
            ));
            let roster = me.clone();
            let owners = me.clone();
            McpGateway::new(GatewayOptions {
                servers: McpServerStore::new(Arc::new(Rows(Arc::clone(host.main_db())))),
                tool_runtimes: Arc::new(move || {
                    let source = runtimes.read().unwrap_or_else(PoisonError::into_inner).clone();
                    source.map_or_else(McpToolRuntimes::none, |source| source())
                }),
                computer_use_mcp_server: Arc::new(move || {
                    let source = computer_use.read().unwrap_or_else(PoisonError::into_inner).clone();
                    source.and_then(|source| source())
                }),
                github_connector: Some(Arc::new(github)),
                hooks: Arc::new(Hooks(me)),
                probe: ProbeEnv { fetch: codebot_mcp::fetch::global(), platform: platform(host) },
                now: Arc::new(now_iso),
                oauth: Some(Arc::new(oauth)),
                proxy_settings: Some(proxy_settings),
                app_version: Some(host.app_version().to_owned()).filter(|version| !version.is_empty()),
                agents: Some(Arc::new(move || {
                    let Some(host) = roster.upgrade() else { return Vec::new() };
                    let Ok(store) = host.store() else { return Vec::new() };
                    store
                        .list()
                        .into_iter()
                        .filter_map(|agent| {
                            let id = agent.get("id")?.as_str()?.to_owned();
                            let name = agent.get("name").and_then(Value::as_str).unwrap_or_default().to_owned();
                            Some((id, name))
                        })
                        .collect()
                })),
                public_only: Some(Arc::new(move |mcp_server_id: &str| {
                    owners.upgrade().is_some_and(|host| host.member_of_mcp_server(mcp_server_id).is_some())
                })),
            })
        })
        .clone()
}

/// Sets `mcpAgentAccess` (the core's host builder: the access store's `allows_agent`).
pub fn set_agent_access(host: &AgentHost, access: AgentAccess) {
    *host.parts().mcp.agent_access.write().unwrap_or_else(PoisonError::into_inner) = Some(access);
    tools_changed(host);
}

/// Sets `credentials.mcpToolRuntimes` (the provider runtimes' bin folders and aliases).
pub fn set_tool_runtimes(host: &AgentHost, source: ToolRuntimesSource) {
    *host.parts().mcp.tool_runtimes.write().unwrap_or_else(PoisonError::into_inner) = Some(source);
}

/// Sets `prepareMcpTest` (the provider runtimes' install of the app's own runner).
pub fn set_test_preparation(host: &AgentHost, preparation: TestPreparation) {
    *host.parts().mcp.test_preparation.write().unwrap_or_else(PoisonError::into_inner) = Some(preparation);
}

/// `prepareTest?.(config)` of `mcpServersFromGateway`.
pub(crate) async fn prepare_test(host: &AgentHost, config: &McpServerConfig) {
    let preparation = host.parts().mcp.test_preparation.read().unwrap_or_else(PoisonError::into_inner).clone();
    if let Some(preparation) = preparation {
        preparation(config).await;
    }
}

/// Sets the app's secret cipher of the MCP sign-in file (the core's host builder). Until it is set, no MCP sign-in is
/// kept.
pub fn set_oauth_cipher(host: &AgentHost, cipher: Arc<dyn RecordCipher>) {
    *host.parts().mcp.oauth_cipher.write().unwrap_or_else(PoisonError::into_inner) = Some(cipher);
}

/// Sets `computerUseMcpServer` (the computer use feature).
pub fn set_computer_use_server(host: &AgentHost, source: ComputerUseSource) {
    *host.parts().mcp.computer_use.write().unwrap_or_else(PoisonError::into_inner) = Some(source);
}

pub fn set_github_connector(host: &AgentHost, source: GitHubSource) {
    *host.parts().mcp.github.write().unwrap_or_else(PoisonError::into_inner) = Some(source);
}

pub async fn computer_use_changed(host: &AgentHost) -> AgentResult<()> {
    built_in_changed(host, COMPUTER_USE_MCP_SERVER_NAME).await
}

pub async fn github_connector_changed(host: &AgentHost) -> AgentResult<()> {
    built_in_changed(host, GITHUB_CONNECTOR_MCP_SERVER_NAME).await?;
    host.providers().reload_agent_environment().await;
    Ok(())
}

async fn built_in_changed(host: &AgentHost, name: &str) -> AgentResult<()> {
    gateway(host).changed(RefreshTiming::Now, &[Some(name.to_owned())]).await.map_err(failed)?;
    Ok(())
}

/// The error of a failed MCP call, as `runCauseEffect` throws the cause of `AgentLifecycleFailed`.
fn failed(failure: Failure) -> AgentError {
    match failure.name.as_str() {
        "Error" => AgentError::new(failure.message),
        // Electron sends the runtime errors with their name and without a reference (`withReference`).
        "TypeError" | "SyntaxError" | "ReferenceError" | "RangeError" => {
            let mut error = AgentError::new(failure.message);
            error.reference = None;
            error.name = Some(failure.name);
            error
        }
        name => AgentError::tagged(failure.message, name),
    }
}

fn configs_json(configs: &[McpServerConfig]) -> Vec<Value> {
    configs.iter().map(McpServerConfig::to_json).collect()
}

/// The `config` of `SaveMcpServerInput` / `TestMcpServerInput` (the channel decoder checked it).
fn input_config(input: &Value) -> AgentResult<McpServerConfig> {
    McpServerConfig::from_json(&input["config"]).ok_or_else(|| AgentError::invalid("Invalid MCP server."))
}

fn input_text<'a>(input: &'a Value, key: &str) -> &'a str {
    input[key].as_str().unwrap_or_default()
}

fn test_result((tool_count, error): (u64, Option<String>)) -> Value {
    json!({ "toolCount": tool_count, "error": error })
}

/// `#mcpServersFor(configs, agentId)`: without an agent every server; with one, the saved servers the agent may use
/// and every built-in one. With an agent but no access source set yet, this fails closed: no grants, so only the
/// built-in servers (what TS gives an agent with no grants).
fn servers_for(
    host: &AgentHost,
    configs: Vec<McpServerConfig>,
    agent_id: Option<&str>,
) -> AgentResult<Vec<McpServerConfig>> {
    let access = host.parts().mcp.agent_access.read().unwrap_or_else(PoisonError::into_inner).clone();
    let saved = gateway(host).list().map_err(failed)?;
    let saved_ids: Vec<String> = saved.iter().map(|server| server.id.clone()).collect();
    let configs = match agent_id {
        Some(agent_id) => filter_for_agent(configs, &saved_ids, agent_id, access.as_ref()),
        None => configs,
    };
    Ok(configs.into_iter().filter(|config| member_rules_allow(host, config, &saved, agent_id)).collect())
}

fn member_rules_allow(host: &AgentHost, config: &McpServerConfig, saved: &[McpServerConfig], agent_id: Option<&str>) -> bool {
    let Some(rules) = host.member_rules() else { return true };
    let agent_member = agent_id.and_then(|agent_id| rules.member_of_agent(agent_id));
    if !saved.iter().any(|server| server.id == config.id) {
        return agent_member.is_none();
    }
    let listed = agent_id.is_some_and(|agent_id| rules.mcp_server_lists_agent(&config.id, agent_id));
    let Some(adder) = rules.member_of_mcp_server(&config.id) else { return agent_member.is_none() || listed };
    config.transport == "http"
        && (listed || agent_member.as_deref() == Some(adder.as_str()))
        && !shares_sign_in(rules.as_ref(), config, saved, &adder)
}

fn shares_sign_in(
    rules: &dyn crate::member_rules::MemberRules,
    config: &McpServerConfig,
    saved: &[McpServerConfig],
    adder: &str,
) -> bool {
    let own_key = config
        .headers
        .iter()
        .any(|header| header.key.trim().eq_ignore_ascii_case("authorization") && !header.value.trim().is_empty());
    if own_key {
        return false;
    }
    let Some(key) = codebot_mcp::probe::mcp_oauth_account_key(&config.url) else { return false };
    saved.iter().any(|server| {
        server.id != config.id
            && server.transport == "http"
            && codebot_mcp::probe::mcp_oauth_account_key(&server.url).as_ref() == Some(&key)
            && rules.member_of_mcp_server(&server.id).as_deref() != Some(adder)
    })
}

fn filter_for_agent(
    configs: Vec<McpServerConfig>,
    saved: &[String],
    agent_id: &str,
    access: Option<&AgentAccess>,
) -> Vec<McpServerConfig> {
    configs
        .into_iter()
        .filter(|config| !saved.contains(&config.id) || access.is_some_and(|allows| allows(&config.id, agent_id)))
        .collect()
}

/// `mcpAgentAccess?.(mcpServerId, agentId) ?? true`: the `allowsAgent` of the tool router's MCP servers.
pub fn allows_agent(host: &AgentHost, mcp_server_id: &str, agent_id: &str) -> bool {
    let access = host.parts().mcp.agent_access.read().unwrap_or_else(PoisonError::into_inner).clone();
    if !access.is_none_or(|allows| allows(mcp_server_id, agent_id)) {
        return false;
    }
    if host.member_rules().is_none() {
        return true;
    }
    let Ok(saved) = gateway(host).list() else { return false };
    let config = saved.iter().find(|server| server.id == mcp_server_id);
    config.is_some_and(|config| member_rules_allow(host, config, &saved, Some(agent_id)))
}

// ---------------------------------------------------------------- the AgentService methods

/// `listMcpServers()`.
pub fn list_mcp_servers(host: &AgentHost) -> AgentResult<Vec<Value>> {
    Ok(configs_json(&gateway(host).list().map_err(failed)?))
}

/// `enabledMcpServers(agentId?)`.
pub fn enabled_mcp_servers(host: &AgentHost, agent_id: Option<&str>) -> AgentResult<Vec<Value>> {
    let enabled = gateway(host).enabled().map_err(failed)?;
    Ok(configs_json(&servers_for(host, enabled, agent_id)?))
}

/// `listMcpSignIns()`.
pub fn list_mcp_sign_ins(host: &AgentHost) -> AgentResult<Vec<Value>> {
    gateway(host).sign_ins().map_err(failed)
}

/// The connected tools of the agents changed: the work of limited people that a provider cannot hold back from them is
/// judged again.
fn tools_changed(host: &AgentHost) {
    if let Some(host) = host.arc() {
        crate::access_end::schedule(&host);
    }
}

/// `saveMcpServer({ config })`.
pub async fn save_mcp_server(host: &AgentHost, input: &Value) -> AgentResult<Vec<Value>> {
    let config = input_config(input)?;
    let saved = configs_json(&gateway(host).save(&config).await.map_err(failed)?);
    tools_changed(host);
    Ok(saved)
}

/// `removeMcpServer({ mcpServerId })`.
pub async fn remove_mcp_server(host: &AgentHost, input: &Value) -> AgentResult<Vec<Value>> {
    Ok(configs_json(&gateway(host).remove(input_text(input, "mcpServerId")).await.map_err(failed)?))
}

/// `setMcpServerEnabled({ mcpServerId, enabled })`.
pub async fn set_mcp_server_enabled(host: &AgentHost, input: &Value) -> AgentResult<Vec<Value>> {
    let enabled = input["enabled"].as_bool().unwrap_or(false);
    let saved = configs_json(&gateway(host).set_enabled(input_text(input, "mcpServerId"), enabled).await.map_err(failed)?);
    tools_changed(host);
    Ok(saved)
}

/// `TestMcpServerOptions` (`interactive`, `storedCredentials`, `signInPlace`; the opener is the caller's).
fn test_options(options: &Value) -> TestOptions {
    TestOptions {
        interactive: options["interactive"].as_bool().unwrap_or(false),
        stored_credentials: options["storedCredentials"].as_bool().unwrap_or(false),
        sign_in_place: options["signInPlace"].as_str().and_then(SignInPlace::parse),
    }
}

/// `testMcpServer({ config }, options)`.
pub async fn test_mcp_server(host: &AgentHost, input: &Value, options: &Value) -> AgentResult<Value> {
    let config = input_config(input)?;
    Ok(test_result(gateway(host).test(&config, test_options(options)).await.map_err(failed)?))
}

/// `signInMcpServer({ config }, open, deepLinkRedirectUrl)`: the sign-in page opens in the browser of this computer
/// (the `codebot://` redirect is not ported).
pub async fn sign_in_mcp_server(
    host: &AgentHost,
    input: &Value,
    _deep_link_redirect_url: Option<&str>,
) -> AgentResult<Value> {
    let config = input_config(input)?;
    Ok(test_result(gateway(host).sign_in(&config, None, None).await.map_err(failed)?))
}

/// `signInMcpServer({ config }, openPage, deepLinkRedirectUrl)` for a sign-in that a peer starts on this host: the
/// sign-in page opens with `open_page` (a private tab of the host, or the peer's device for the relay).
/// `deep_link` is the `codebot://` retry that the peer's device receives (`sign-in-relay-deep-link-v1`).
pub async fn sign_in_mcp_server_on_host(
    host: &AgentHost,
    input: &Value,
    open_page: codebot_app_services::OpenExternal,
    deep_link: Option<String>,
) -> AgentResult<Value> {
    let config = input_config(input)?;
    let open: Opener = Arc::new(move |url: String| {
        let open_page = Arc::clone(&open_page);
        Box::pin(async move { open_page(url).await.map_err(|error| error.message) })
    });
    Ok(test_result(gateway(host).sign_in(&config, Some(open), deep_link).await.map_err(failed)?))
}

/// `signOutMcpServer({ mcpServerId })`.
pub fn sign_out_mcp_server(host: &AgentHost, input: &Value) -> AgentResult<Vec<Value>> {
    gateway(host).sign_out(input_text(input, "mcpServerId")).map_err(failed)
}

/// `cancelMcpSignIn({ url })`.
pub fn cancel_mcp_sign_in(host: &AgentHost, input: &Value) {
    gateway(host).cancel_sign_in(input_text(input, "url"));
}

/// `mcpSignInLink({ url })`.
pub fn mcp_sign_in_link(host: &AgentHost, input: &Value) -> Option<String> {
    gateway(host).sign_in_link(input_text(input, "url"))
}

/// `receiveMcpSignInAddress({ url, address })`: `"received"`, `"invalid"` or `"ended"`.
pub fn receive_mcp_sign_in_address(host: &AgentHost, input: &Value) -> Value {
    json!(gateway(host).receive_sign_in_address(input_text(input, "url"), input_text(input, "address")))
}

/// `mcpSignInApp({ mcpServerId })`.
pub fn mcp_sign_in_app(host: &AgentHost, input: &Value) -> Value {
    gateway(host).sign_in_app(input_text(input, "mcpServerId"))
}

/// `saveMcpSignInApp(input)`: `clientSecret` null keeps the saved secret.
pub async fn save_mcp_sign_in_app(host: &AgentHost, input: &Value) -> AgentResult<Value> {
    gateway(host)
        .save_sign_in_app(
            input_text(input, "mcpServerId"),
            input_text(input, "clientId"),
            input["clientSecret"].as_str(),
            input_text(input, "scope"),
        )
        .await
        .map_err(failed)
}

/// `removeMcpSignInApp(input)`.
pub async fn remove_mcp_sign_in_app(host: &AgentHost, input: &Value) -> AgentResult<Value> {
    gateway(host).remove_sign_in_app(input_text(input, "mcpServerId")).await.map_err(failed)
}

/// `receiveAuthorizationCode(state, code)` of the `codebot://mcp-auth` link.
pub fn receive_mcp_authorization_code(host: &AgentHost, input: &Value) -> bool {
    gateway(host).receive_authorization_code(input_text(input, "state"), input_text(input, "code"))
}

/// `refuseAuthorization(state)` of a relayed sign-in whose page answered with an error.
pub fn refuse_mcp_authorization(host: &AgentHost, input: &Value) -> bool {
    gateway(host).refuse_authorization(input_text(input, "state"))
}

/// `#mcp.redact(text)`: the process redaction with the MCP values of the agents' servers masked.
pub fn redact(host: &AgentHost, text: &str) -> String {
    gateway(host).redact(text)
}

/// `#mcp.redactForAgent(text)` (the tool router's `redactMcpForAgent`).
pub fn redact_for_agent(host: &AgentHost, text: &str) -> String {
    gateway(host).redact_for_agent(text)
}

// ---------------------------------------------------------------- the thread lifecycle

fn configs_arg(value: &Value) -> Vec<McpServerConfig> {
    value.as_array().map(|list| list.iter().filter_map(McpServerConfig::from_json).collect()).unwrap_or_default()
}

fn drops_arg(value: &Value) -> Vec<McpServerDrop> {
    let text = |drop: &Value, key: &str| drop[key].as_str().unwrap_or_default().to_owned();
    let list = value.as_array().map(Vec::as_slice).unwrap_or_default();
    list.iter()
        .map(|drop| McpServerDrop {
            name: text(drop, "name"),
            reason: text(drop, "reason"),
            detail: text(drop, "detail"),
            sign_in: drop["signIn"].as_bool().unwrap_or(false),
        })
        .collect()
}

/// `mcpShapes.usableMcpServers(configs, toolRuntimes, withEndpoint, agentId)`: the lookup with the gateway's tool
/// runtimes (the JSON copy of the engine has no catalog command function) and, with `withEndpoint`, the gateway as
/// `options.mcpEndpoint`.
async fn usable(
    host: Arc<AgentHost>,
    configs: Vec<McpServerConfig>,
    with_endpoint: bool,
    agent_id: Option<String>,
) -> Result<Value, String> {
    let gateway = gateway(&host);
    let endpoint = with_endpoint.then_some(&gateway as &dyn EndpointSource);
    let tools = gateway.tool_runtimes();
    let found = usable_mcp_servers(&configs, &tools, endpoint, agent_id.as_deref(), &platform(&host))
        .await
        .map_err(|failure| failure.message)?;
    Ok(Value::Array(found.iter().map(codebot_mcp::shapes::UsableMcpServer::to_json).collect()))
}

/// The thread lifecycle's MCP options (`set_option_source`), its `threads` ports (`mcpShapes.usableMcpServers`,
/// `toolRuntimes.catalogCommand`, `hooks.reportMcpDrops`) and the host's MCP redactor. In `install_parts`, after
/// `engine_routes::install` (a later port answer replaces the earlier one).
pub fn install(host: &Arc<AgentHost>) {
    use crate::engine_routes::thread_ports::set_option_source;
    codebot_mcp::shapes::set_process_launch_path(Arc::new(|| Box::pin(crate::providers::cli::agent_launch_path())));
    let weak = Arc::downgrade(host);
    let me = weak.clone();
    set_option_source(
        host,
        "mcpServers",
        Arc::new(move |args: &[Value]| {
            let Some(host) = me.upgrade() else { return json!([]) };
            let agent_id = args.first().and_then(Value::as_str);
            match enabled_mcp_servers(&host, agent_id) {
                Ok(servers) => Value::Array(servers),
                Err(error) => {
                    tracing::warn!(error = %error.message, "Could not read the MCP servers.");
                    json!([])
                }
            }
        }),
    );
    let me = weak.clone();
    set_option_source(
        host,
        "mcpToolRuntimes",
        Arc::new(move |_: &[Value]| {
            me.upgrade().map_or_else(|| McpToolRuntimes::none().shown(), |host| gateway(&host).tool_runtimes().shown())
        }),
    );
    let me = weak.clone();
    set_option_source(
        host,
        "mcpProxiedServerIds",
        Arc::new(move |args: &[Value]| {
            let Some(host) = me.upgrade() else { return json!([]) };
            json!(gateway(&host).proxied_server_ids(&configs_arg(args.first().unwrap_or(&Value::Null))))
        }),
    );
    let me = weak.clone();
    set_option_source(
        host,
        "mcpProxyFingerprint",
        Arc::new(move |args: &[Value]| {
            let Some(host) = me.upgrade() else { return Value::Null };
            gateway(&host).proxy_fingerprint(&configs_arg(args.first().unwrap_or(&Value::Null))).map_or(Value::Null, Value::String)
        }),
    );
    let me = weak.clone();
    host.set_mcp_redactor(Box::new(move |text| {
        me.upgrade().map_or_else(|| text.to_owned(), |host| redact(&host, text))
    }));

    let ports = host.ports();
    let me = weak.clone();
    ports.answer_async("threads", "mcpShapes.usableMcpServers", move |request: &mut PortRequest<'_>| {
        let Some(host) = me.upgrade() else { return Answer::Now(Err(AgentError::text("error.app.notReady").message)) };
        let configs = configs_arg(request.arg(0));
        let with_endpoint = request.arg(2).as_bool().unwrap_or(false);
        let agent_id = request.arg(3).as_str().map(str::to_owned);
        Answer::Later(Box::pin(usable(host, configs, with_endpoint, agent_id)))
    });
    let me = weak.clone();
    ports.answer("threads", "toolRuntimes.catalogCommand", move |request| {
        let host = me.upgrade().ok_or_else(|| AgentError::text("error.app.notReady").message)?;
        let Some(config) = McpServerConfig::from_json(request.arg(0)) else { return Ok(Value::Null) };
        Ok(gateway(&host).tool_runtimes().catalog_command_json(&config))
    });
    let me = weak;
    ports.answer("threads", "hooks.reportMcpDrops", move |request| {
        let host = me.upgrade().ok_or_else(|| AgentError::text("error.app.notReady").message)?;
        let provider = request.arg(0).as_str().unwrap_or_default().to_owned();
        gateway(&host).report_drops(&provider, &drops_arg(request.arg(1)));
        Ok(Value::Null)
    });
}

// ---------------------------------------------------------------- the provider clients

/// `usableMcpServers(agentMcpServers(context.mcpServers(agentId), computerUse), mcpToolRuntimes(), mcpEndpoint,
/// agentId)` of the provider clients: the enabled servers that the agent may use (`#mcpServersFor`, recorded for the
/// redaction as `#mcp.record` does), without computer use when it is off, resolved with the gateway's endpoint.
pub async fn provider_usable_servers(
    host: Arc<AgentHost>,
    agent_id: Option<String>,
    computer_use: bool,
) -> Result<Vec<Value>, String> {
    let enabled = gateway(&host).enabled().map_err(|failure| failure.message)?;
    let configs = servers_for(&host, enabled, agent_id.as_deref()).map_err(|error| error.message)?;
    let configs: Vec<McpServerConfig> = gateway(&host)
        .record(&configs)
        .into_iter()
        .filter(|config| computer_use || config.id != COMPUTER_USE_MCP_SERVER_ID)
        .collect();
    match usable(host, configs, true, agent_id).await? {
        Value::Array(list) => Ok(list),
        _ => Ok(Vec::new()),
    }
}

/// `reportMcpDrops(provider, drops)` of the provider clients.
pub fn report_provider_drops(host: &AgentHost, provider: &str, drops: &Value) {
    let drops = drops_arg(drops);
    if !drops.is_empty() {
        gateway(host).report_drops(provider, &drops);
    }
}

/// `mcpSecretValues(context.mcpServers())`: the secret values of the enabled servers.
pub fn provider_secret_values(host: &AgentHost) -> Vec<String> {
    let enabled = gateway(host).enabled().unwrap_or_default();
    codebot_mcp::redaction::mcp_secret_values(&enabled)
}

#[cfg(test)]
mod access_tests {
    use super::*;

    fn config(id: &str) -> McpServerConfig {
        McpServerConfig::from_json(&json!({
            "id": id, "name": id, "transport": "stdio", "enabled": true, "command": "c", "args": [], "env": [],
            "envPassthrough": [], "workingDirectory": "", "url": "", "headers": [],
        }))
        .expect("config")
    }

    #[test]
    fn an_agent_without_an_access_source_gets_only_the_built_in_servers() {
        let configs = vec![config("saved-1"), config("builtin")];
        let saved = vec!["saved-1".to_owned()];
        let ids = |list: Vec<McpServerConfig>| list.into_iter().map(|config| config.id).collect::<Vec<_>>();
        assert_eq!(ids(filter_for_agent(configs.clone(), &saved, "a1", None)), ["builtin"]);
        let allow: AgentAccess = Arc::new(|_, _| true);
        assert_eq!(ids(filter_for_agent(configs.clone(), &saved, "a1", Some(&allow))), ["saved-1", "builtin"]);
        let deny: AgentAccess = Arc::new(|_, _| false);
        assert_eq!(ids(filter_for_agent(configs, &saved, "a1", Some(&deny))), ["builtin"]);
    }
}
