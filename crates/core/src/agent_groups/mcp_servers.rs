//! The `mcpServers` channels (`src/main/ipc/mcp-server-handlers.ts`): the payload checks of `mcp-inputs.ts`
//! ([`mcp_inputs`](super::mcp_inputs)), then this computer's agent service (the MCP part of the agent host, AGENT-ATTN)
//! and access store ([`McpAccessStore`]), or another server's team API (`context.services.servers()`) with the same
//! capability checks, routes, decoders and texts. A sign-in on another server goes through the app's one sign-in relay
//! (`SignInRelayClient` of `codebot_provider_admin`), or, without relay, through the server's own sign-in tab.
use super::mcp_access::{self, McpAccessStore, SetFailure};
use super::mcp_inputs as parse;
use super::texts::source_text;
use super::{Failure, inputs};
use codebot_app_services::{AppServices, Decoder, RemoteRequestInit};
use codebot_provider_admin::contract::{accept_empty, decode_sign_in_relay_flow};
use codebot_provider_admin::failure::Failure as RelayFailure;
use codebot_provider_admin::manager::BoxFuture;
use codebot_provider_admin::relay::{RelayPost, RelayRemote, SIGN_IN_RELAY_STATUS, SignInRelayClient};
use codebot_runtime::js_text::utf16_len;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// `IPC_ENDPOINTS.mcpServers`.
pub const METHODS: &[&str] = &[
    "servers:mcp:list",
    "servers:mcp:save",
    "servers:mcp:remove",
    "servers:mcp:set-enabled",
    "servers:mcp:test",
    "servers:mcp:sign-in",
    "servers:mcp:sign-in-page",
    "servers:mcp:sign-in-relay",
    "servers:mcp:open-sign-in-relay",
    "servers:mcp:complete-sign-in-relay",
    "servers:mcp:cancel-sign-in",
    "servers:mcp:copy-sign-in-link",
    "servers:mcp:sign-out",
    "servers:mcp:list-sign-ins",
    "servers:mcp:sign-in-app",
    "servers:mcp:save-sign-in-app",
    "servers:mcp:remove-sign-in-app",
    "servers:mcp:get-access",
    "servers:mcp:set-access",
];

// Capabilities (`@codebot/contracts`).
const MCP_SERVERS_CAPABILITY: &str = "mcp-servers-v1";
const MCP_ACCESS_CAPABILITY: &str = "mcp-access-v1";
const MCP_SIGN_IN_CAPABILITY: &str = "mcp-sign-in-v1";
const MCP_SIGN_IN_APP_CAPABILITY: &str = "mcp-sign-in-app-v1";
const SIGN_IN_RELAY_CAPABILITY: &str = "sign-in-relay-v1";
const SIGN_IN_RELAY_DEEP_LINK_CAPABILITY: &str = "sign-in-relay-deep-link-v1";
const TEAM_BROWSER_VIEW_CAPABILITY: &str = "browser-view";

// Routes of the team API.
const MCP_LIST: &str = "/v1/mcp-servers";
const MCP_SAVE: &str = "/v1/mcp-servers/save";
const MCP_REMOVE: &str = "/v1/mcp-servers/delete";
const MCP_TOGGLE: &str = "/v1/mcp-servers/toggle";
const MCP_TEST: &str = "/v1/mcp-servers/test";
const MCP_ACCESS_READ: &str = "/v1/mcp-access";
const MCP_ACCESS_SET: &str = "/v1/mcp-access/set";
const MCP_SIGN_IN_START: &str = "/v1/admin/mcp-servers/sign-in/start";
const MCP_SIGN_IN_STATUS: &str = "/v1/admin/mcp-servers/sign-in/status";
const MCP_SIGN_IN_CANCEL: &str = "/v1/admin/mcp-servers/sign-in/cancel";
const MCP_SIGN_OUT: &str = "/v1/admin/mcp-servers/sign-out";
const MCP_SIGN_INS: &str = "/v1/admin/mcp-servers/sign-ins";
const MCP_SIGN_IN_APP_GET: &str = "/v1/admin/mcp-servers/sign-in-app";
const MCP_SIGN_IN_APP_SAVE: &str = "/v1/admin/mcp-servers/sign-in-app/save";
const MCP_SIGN_IN_APP_REMOVE: &str = "/v1/admin/mcp-servers/sign-in-app/remove";
const SIGN_IN_RELAY_MCP_START: &str = "/v1/admin/sign-in-relay/mcp/start";
const SIGN_IN_RELAY_MCP_START_DEEP_LINK: &str = "/v1/admin/sign-in-relay/mcp/start-deep-link";

/// `TOOL_RUNTIME_TEST_WAIT_MS`: how long a test waits for the app's Bun.
pub const TOOL_RUNTIME_TEST_WAIT: Duration = Duration::from_secs(60);
/// `MCP_STDIO_PROBE_TIMEOUT_MS` (src/backend/mcp-probe.ts).
const MCP_STDIO_PROBE_TIMEOUT_MS: u64 = 60_000;
/// `REMOTE_TEST_TIMEOUT_MS`.
const REMOTE_TEST_TIMEOUT_MS: u64 = 60_000 + MCP_STDIO_PROBE_TIMEOUT_MS + 20_000;
/// `REMOTE_SIGN_IN_POLL`.
const REMOTE_SIGN_IN_POLL: Duration = Duration::from_secs(1);
/// The failure name of `McpHostOnlySignInPage`.
const HOST_ONLY_SIGN_IN_PAGE: &str = "McpHostOnlySignInPage";

// `INPUT_LIMITS`.
const MCP_SERVERS: usize = 100;
const MCP_TOOL_COUNT: f64 = 10_000.0;
const MCP_ERROR_TEXT: usize = 2_000;
const MCP_URL: usize = 2_048;
const MCP_CLIENT_ID: usize = 1_024;
const MCP_SCOPE: usize = 2_048;

/// The app's managed tool runtimes as the MCP channels use them (`startToolRuntimes`, `ensureToolRuntimesReady`,
/// `toolRuntimes` of the handler's dependencies).
pub trait McpToolRuntimes: Send + Sync {
    /// `startToolRuntimes()`: starts the download of the app's Bun when it is missing, without waiting.
    fn start(&self);

    /// `prepareToolRuntimeForTest(config, preparation)`: when the server needs the app's Bun
    /// (`needsManagedRuntime`), waits up to [`TOOL_RUNTIME_TEST_WAIT`] for it; a failure or the time limit is ignored.
    fn prepare_for_test(&self, config: Value) -> BoxFuture<()>;
}

/// No managed runtimes (a core without the provider runtimes, the tests).
pub struct NoToolRuntimes;

impl McpToolRuntimes for NoToolRuntimes {
    fn start(&self) {}

    fn prepare_for_test(&self, _config: Value) -> BoxFuture<()> {
        Box::pin(async {})
    }
}

impl From<RelayFailure> for Failure {
    fn from(failure: RelayFailure) -> Self {
        Self { message: failure.message, reference: failure.reference }
    }
}

fn text(key: &str) -> Failure {
    Failure::plain(source_text(key, &[]))
}

fn unsupported() -> Failure {
    text("error.mcp.unsupported")
}

fn sign_in_on_host() -> Failure {
    text("error.mcp.signInOnHost")
}

/// `remotePageKey(serverId, url)`.
fn remote_page_key(server: &str, url: &str) -> String {
    format!("{server}\n{url}")
}

fn bounded(value: Option<&Value>, maximum: usize) -> bool {
    value.and_then(Value::as_str).is_some_and(|text| utf16_len(text) <= maximum)
}

/// `isMcpTestResult`.
fn is_test_result(value: &Value) -> bool {
    let Some(record) = value.as_object() else { return false };
    let count = record.get("toolCount").and_then(Value::as_f64);
    count.is_some_and(|count| count.fract() == 0.0 && (0.0..=MCP_TOOL_COUNT).contains(&count))
        && record.get("error").is_some_and(|error| error.is_null() || bounded(Some(error), MCP_ERROR_TEXT))
}

/// `isMcpServerConfig`.
fn is_server_config(value: &Value) -> bool {
    let Some(config) = value.as_object() else { return false };
    let list = |key: &str, count: usize, each: usize| {
        config.get(key).and_then(Value::as_array).is_some_and(|items| {
            items.len() <= count && items.iter().all(|item| bounded(Some(item), each))
        })
    };
    let pairs = |key: &str, count: usize, each: usize| {
        config.get(key).and_then(Value::as_array).is_some_and(|items| {
            items.len() <= count
                && items.iter().all(|item| {
                    item.is_object() && bounded(item.get("key"), 255) && bounded(item.get("value"), each)
                })
        })
    };
    bounded(config.get("id"), inputs::IDENTIFIER)
        && bounded(config.get("name"), 80)
        && matches!(config.get("transport").and_then(Value::as_str), Some("stdio" | "http"))
        && config.get("enabled").is_some_and(Value::is_boolean)
        && bounded(config.get("command"), 4_096)
        && list("args", 64, 4_096)
        && pairs("env", 64, 8_192)
        && list("envPassthrough", 64, 255)
        && bounded(config.get("workingDirectory"), 4_096)
        && bounded(config.get("url"), MCP_URL)
        && pairs("headers", 32, 8_192)
}

/// `isMcpSignInState`.
fn is_sign_in_state(value: &Value) -> bool {
    value.is_object()
        && bounded(value.get("mcpServerId"), inputs::IDENTIFIER)
        && value.get("signedIn").is_some_and(Value::is_boolean)
        && value.get("needsSignIn").is_none_or(Value::is_boolean)
}

const INVALID_RESPONSE: &str = "Invalid MCP server response.";

/// `decodeMcpServerConfigs`.
fn decode_configs(value: &Value) -> Result<Value, String> {
    match value.as_array() {
        Some(items) if items.len() <= MCP_SERVERS && items.iter().all(is_server_config) => Ok(value.clone()),
        _ => Err(INVALID_RESPONSE.to_owned()),
    }
}

/// `decodeMcpTestResult`.
fn decode_test_result(value: &Value) -> Result<Value, String> {
    if is_test_result(value) { Ok(value.clone()) } else { Err(INVALID_RESPONSE.to_owned()) }
}

/// `decodeMcpSignInStates`.
fn decode_sign_in_states(value: &Value) -> Result<Value, String> {
    match value.as_array() {
        Some(items) if items.len() <= MCP_SERVERS && items.iter().all(is_sign_in_state) => Ok(value.clone()),
        _ => Err(INVALID_RESPONSE.to_owned()),
    }
}

/// `decodeMcpSignInStatus`: `{ tabId, result }`.
fn decode_sign_in_status(value: &Value) -> Result<Value, String> {
    let invalid = || INVALID_RESPONSE.to_owned();
    let record = value.as_object().ok_or_else(invalid)?;
    let tab = record.get("tabId").ok_or_else(invalid)?;
    let result = record.get("result").ok_or_else(invalid)?;
    if (!tab.is_null() && !bounded(Some(tab), inputs::IDENTIFIER)) || (!result.is_null() && !is_test_result(result)) {
        return Err(invalid());
    }
    Ok(json!({ "tabId": tab, "result": result }))
}

/// `decodeMcpSignInAppState`: `{ redirectUrl, app }`.
fn decode_sign_in_app_state(value: &Value) -> Result<Value, String> {
    let invalid = || INVALID_RESPONSE.to_owned();
    let record = value.as_object().ok_or_else(invalid)?;
    let redirect = record.get("redirectUrl").ok_or_else(invalid)?;
    let app = record.get("app").ok_or_else(invalid)?;
    let app_ok = app.is_null()
        || (app.is_object()
            && bounded(app.get("clientId"), MCP_CLIENT_ID)
            && app.get("clientId").and_then(Value::as_str).is_some_and(|id| !id.is_empty())
            && app.get("secretSaved").is_some_and(Value::is_boolean)
            && bounded(app.get("scope"), MCP_SCOPE));
    if (!redirect.is_null() && !bounded(Some(redirect), MCP_URL)) || !app_ok {
        return Err(invalid());
    }
    Ok(json!({ "redirectUrl": redirect, "app": app }))
}

/// `hostOnlySignInPage(address)`: an `http:` page on this computer's loopback name.
fn host_only_sign_in_page(address: &str) -> bool {
    url::Url::parse(address).is_ok_and(|page| {
        page.scheme() == "http" && matches!(page.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
    })
}

/// `canAdministerServer(role)`.
fn can_administer(role: Option<&str>) -> bool {
    matches!(role, Some("owner" | "admin"))
}

/// The `mcpServers` channels of one app.
pub struct McpServers {
    services: AppServices,
    access: Arc<McpAccessStore>,
    tools: Arc<dyn McpToolRuntimes>,
    relay: SignInRelayClient,
    /// `remotePages`: the sign-in tab of a server's own sign-in (`null` until the server opened it).
    remote_pages: Mutex<HashMap<String, Value>>,
}

/// The result of a call that gives nothing (`undefined`).
fn nothing() -> Value {
    Value::Null
}

impl McpServers {
    pub fn new(
        services: AppServices,
        access: Arc<McpAccessStore>,
        tools: Arc<dyn McpToolRuntimes>,
        relay: SignInRelayClient,
    ) -> Self {
        Self { services, access, tools, relay, remote_pages: Mutex::default() }
    }

    /// Answers one channel; `None` for a name that is not one of [`METHODS`].
    pub async fn call(&self, method: &str, params: &Value) -> Option<Result<Value, Failure>> {
        if !METHODS.contains(&method) {
            return None;
        }
        Some(self.answer(method, params).await)
    }

    async fn answer(&self, method: &str, params: &Value) -> Result<Value, Failure> {
        let agents = self.services.agents();
        match method {
            "servers:mcp:list" => match scope(params)? {
                None => Ok(Value::Array(agents.list_mcp_servers().await?)),
                Some(server) => {
                    self.require_remote_support(&server).await?;
                    self.get(&server, MCP_LIST, decode_configs).await
                }
            },
            "servers:mcp:save" => match scoped(params, parse::server)? {
                (None, input) => {
                    self.tools.start();
                    Ok(Value::Array(agents.save_mcp_server(input).await?))
                }
                (Some(server), input) => self.remote_list(&server, MCP_SAVE, input).await,
            },
            "servers:mcp:remove" => match scoped(params, parse::remove)? {
                (None, input) => {
                    let id = input["mcpServerId"].as_str().unwrap_or_default().to_owned();
                    let servers = agents.remove_mcp_server(input).await?;
                    self.blocking_access(move |access| access.remove(&id)).await?;
                    Ok(Value::Array(servers))
                }
                (Some(server), input) => self.remote_list(&server, MCP_REMOVE, input).await,
            },
            "servers:mcp:get-access" => match scope(params)? {
                None => self.local_access().await,
                Some(server) => self.remote_access(&server, MCP_ACCESS_READ, json!({})).await,
            },
            "servers:mcp:set-access" => {
                let (server, change) = scoped(params, mcp_access::parse_set_access)?;
                match server {
                    None => self.set_access(change).await,
                    Some(server) => {
                        let body = json!({
                            "revision": mcp_access::revision_json(change.revision),
                            "mcpServerId": change.mcp_server_id,
                            "access": change.access.to_json(),
                        });
                        self.remote_access(&server, MCP_ACCESS_SET, body).await
                    }
                }
            }
            "servers:mcp:set-enabled" => match scoped(params, parse::set_enabled)? {
                (None, input) => {
                    if input["enabled"] == json!(true) {
                        self.tools.start();
                    }
                    Ok(Value::Array(agents.set_mcp_server_enabled(input).await?))
                }
                (Some(server), input) => self.remote_list(&server, MCP_TOGGLE, input).await,
            },
            "servers:mcp:test" => match scoped(params, parse::server)? {
                (None, input) => {
                    self.tools.prepare_for_test(input["config"].clone()).await;
                    let options = json!({ "storedCredentials": true, "signInPlace": "here" });
                    Ok(agents.test_mcp_server(input, options).await?)
                }
                (Some(server), input) => {
                    self.require_remote_support(&server).await?;
                    let init = RemoteRequestInit { timeout_ms: Some(REMOTE_TEST_TIMEOUT_MS), ..RemoteRequestInit::post(input) };
                    Ok(self.services.servers().request_decoded(&server, MCP_TEST, init, decode_test_result).await?)
                }
            },
            "servers:mcp:sign-in" => match scoped(params, parse::server)? {
                (None, input) => Ok(agents.sign_in_mcp_server(input, None).await?),
                (Some(server), input) => {
                    if !self.supports(&server, SIGN_IN_RELAY_CAPABILITY).await {
                        self.require_remote_sign_in(&server).await?;
                    }
                    self.sign_in_remotely(&server, input).await
                }
            },
            "servers:mcp:sign-in-page" => match scoped(params, parse::cancel_sign_in)? {
                (None, _) => Ok(Value::Null),
                (Some(server), input) => {
                    let key = remote_page_key(&server, input["url"].as_str().unwrap_or_default());
                    Ok(self.pages().get(&key).cloned().unwrap_or(Value::Null))
                }
            },
            "servers:mcp:sign-in-relay" => match scoped(params, parse::cancel_sign_in)? {
                (None, _) => Ok(Value::Null),
                (Some(server), input) => {
                    Ok(self.relay.page(&remote_page_key(&server, input["url"].as_str().unwrap_or_default())))
                }
            },
            "servers:mcp:open-sign-in-relay" => match scoped(params, parse::cancel_sign_in)? {
                (None, _) => Err(text("error.mcp.relayEnded")),
                (Some(server), input) => {
                    self.relay.open(&remote_page_key(&server, input["url"].as_str().unwrap_or_default())).await?;
                    Ok(nothing())
                }
            },
            "servers:mcp:complete-sign-in-relay" => match scoped(params, parse::complete_sign_in_relay)? {
                (None, input) => match agents.receive_mcp_sign_in_address(input).await?.as_str() {
                    Some("ended") => Err(text("error.mcp.relayEnded")),
                    Some("invalid") => Err(text("error.mcp.relayAddressInvalid")),
                    _ => Ok(nothing()),
                },
                (Some(server), input) => {
                    let key = remote_page_key(&server, input["url"].as_str().unwrap_or_default());
                    self.relay.paste(&key, input["address"].as_str().unwrap_or_default())?;
                    Ok(nothing())
                }
            },
            "servers:mcp:cancel-sign-in" => match scoped(params, parse::cancel_sign_in)? {
                (None, input) => {
                    agents.cancel_mcp_sign_in(input).await?;
                    Ok(nothing())
                }
                (Some(server), input) => {
                    self.require_remote_sign_in(&server).await?;
                    self.post(&server, MCP_SIGN_IN_CANCEL, input, accept_empty).await?;
                    Ok(nothing())
                }
            },
            "servers:mcp:copy-sign-in-link" => match scoped(params, parse::cancel_sign_in)? {
                (None, input) => {
                    let link = agents.mcp_sign_in_link(input).await?.filter(|link| !link.is_empty());
                    let link = link.ok_or_else(|| text("error.mcp.signInLinkNotReady"))?;
                    self.services.shell().write_clipboard_text(&link).await?;
                    Ok(nothing())
                }
                (Some(_), _) => Err(sign_in_on_host()),
            },
            "servers:mcp:sign-out" => match scoped(params, parse::remove)? {
                (None, input) => Ok(Value::Array(agents.sign_out_mcp_server(input).await?)),
                (Some(server), input) => {
                    self.require_remote_sign_in(&server).await?;
                    self.post(&server, MCP_SIGN_OUT, input, decode_sign_in_states).await
                }
            },
            "servers:mcp:list-sign-ins" => match scope(params)? {
                None => Ok(Value::Array(agents.list_mcp_sign_ins().await?)),
                Some(server) => {
                    if !self.supports(&server, MCP_SIGN_IN_CAPABILITY).await {
                        return Ok(json!([]));
                    }
                    self.post(&server, MCP_SIGN_INS, json!({}), decode_sign_in_states).await
                }
            },
            "servers:mcp:sign-in-app" => match scoped(params, parse::sign_in_app)? {
                (None, input) => Ok(agents.mcp_sign_in_app(input).await?),
                (Some(server), input) => self.remote_sign_in_app(&server, MCP_SIGN_IN_APP_GET, input).await,
            },
            "servers:mcp:save-sign-in-app" => match scoped(params, parse::save_sign_in_app)? {
                (None, input) => Ok(agents.save_mcp_sign_in_app(input).await?),
                (Some(server), input) => self.remote_sign_in_app(&server, MCP_SIGN_IN_APP_SAVE, input).await,
            },
            "servers:mcp:remove-sign-in-app" => match scoped(params, parse::sign_in_app)? {
                (None, input) => Ok(agents.remove_mcp_sign_in_app(input).await?),
                (Some(server), input) => self.remote_sign_in_app(&server, MCP_SIGN_IN_APP_REMOVE, input).await,
            },
            _ => Err(Failure::plain(format!("Unknown channel: {method}"))),
        }
    }

    fn pages(&self) -> std::sync::MutexGuard<'_, HashMap<String, Value>> {
        self.remote_pages.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn supports(&self, server: &str, capability: &str) -> bool {
        self.services.servers().supports_capability(server, capability).await
    }

    /// `requireRemoteSupport(serverId)`.
    async fn require_remote_support(&self, server: &str) -> Result<(), Failure> {
        if self.supports(server, MCP_SERVERS_CAPABILITY).await { Ok(()) } else { Err(unsupported()) }
    }

    /// `requireRemoteSignIn(serverId)`.
    async fn require_remote_sign_in(&self, server: &str) -> Result<(), Failure> {
        self.require_remote_support(server).await?;
        if self.supports(server, MCP_SIGN_IN_CAPABILITY).await { Ok(()) } else { Err(sign_in_on_host()) }
    }

    async fn get(&self, server: &str, path: &str, decode: Decoder) -> Result<Value, Failure> {
        Ok(self.services.servers().request_decoded(server, path, RemoteRequestInit::default(), decode).await?)
    }

    async fn post(&self, server: &str, path: &str, body: Value, decode: Decoder) -> Result<Value, Failure> {
        Ok(self.services.servers().request_decoded(server, path, RemoteRequestInit::post(body), decode).await?)
    }

    /// `remoteList(serverId, path, body)`.
    async fn remote_list(&self, server: &str, path: &str, body: Value) -> Result<Value, Failure> {
        self.require_remote_support(server).await?;
        self.post(server, path, body, decode_configs).await
    }

    /// `remoteAccess(serverId, path, body)`.
    async fn remote_access(&self, server: &str, path: &str, body: Value) -> Result<Value, Failure> {
        self.require_remote_support(server).await?;
        if !self.supports(server, MCP_ACCESS_CAPABILITY).await {
            return Err(unsupported());
        }
        self.post(server, path, body, mcp_access::decode_snapshot).await
    }

    /// `remoteSignInApp(serverId, path, body)`.
    async fn remote_sign_in_app(&self, server: &str, path: &str, body: Value) -> Result<Value, Failure> {
        self.require_remote_support(server).await?;
        if !self.supports(server, MCP_SIGN_IN_APP_CAPABILITY).await {
            return Err(text("error.mcp.signInAppUnsupported"));
        }
        self.post(server, path, body, decode_sign_in_app_state).await
    }

    /// Store work off the async threads (a file read or write).
    async fn blocking_access<T: Send + 'static>(
        &self,
        work: impl FnOnce(&McpAccessStore) -> Result<T, crate::prefs::fail::Failure> + Send + 'static,
    ) -> Result<T, Failure> {
        let access = Arc::clone(&self.access);
        tokio::task::spawn_blocking(move || work(&access))
            .await
            .map_err(|error| Failure::plain(error.to_string()))?
            .map_err(|failure| Failure { message: failure.message, reference: failure.reference })
    }

    async fn server_ids(&self) -> Result<Vec<String>, Failure> {
        let servers = self.services.agents().list_mcp_servers().await?;
        Ok(servers.iter().filter_map(|server| server.get("id").and_then(Value::as_str).map(str::to_owned)).collect())
    }

    /// `localAccess()`.
    async fn local_access(&self) -> Result<Value, Failure> {
        let ids = self.server_ids().await?;
        Ok(self.access.local_snapshot(&ids))
    }

    /// The local `setMcpAccess`: the server must exist; the agents' runtimes start again when the agents changed
    /// (only added: after their background work).
    async fn set_access(&self, change: mcp_access::SetAccess) -> Result<Value, Failure> {
        let existing = self.server_ids().await?;
        if !existing.contains(&change.mcp_server_id) {
            return Err(Failure::plain(mcp_access::INVALID_CHANGE));
        }
        let before = self.access.get(&change.mcp_server_id).agents;
        let after = change.access.agents.clone();
        let access = Arc::clone(&self.access);
        let saved = tokio::task::spawn_blocking(move || access.set(&change, &existing))
            .await
            .map_err(|error| Failure::plain(error.to_string()))?;
        match saved {
            Ok(()) => {}
            Err(SetFailure::Stale) => return Err(text("error.team.mcpAccessStale")),
            Err(SetFailure::File(failure)) => {
                return Err(Failure { message: failure.message, reference: failure.reference });
            }
        }
        if !mcp_access::same_agents(before.as_deref(), after.as_deref()) {
            let timing =
                if mcp_access::agents_only_added(before.as_deref(), after.as_deref()) { "after-background-work" } else { "now" };
            self.services.agents().refresh_all_agent_runtimes(timing).await?;
        }
        self.local_access().await
    }

    /// `relayRemote(serverId, input)` with `hostOnlyRelayRemote`: a status whose page opens only on the server ends
    /// the relay with [`HOST_ONLY_SIGN_IN_PAGE`].
    fn relay_remote(&self, server: &str, input: Value, deep_link: bool) -> RelayRemote {
        let servers = self.services.servers();
        let target = server.to_owned();
        let post: RelayPost = Arc::new(move |path, decode, body| {
            let (servers, target) = (Arc::clone(&servers), target.clone());
            Box::pin(async move {
                let answer = servers.request_decoded(&target, path, RemoteRequestInit::post(body), decode).await?;
                if path == SIGN_IN_RELAY_STATUS
                    && answer["result"].is_null()
                    && answer["authorizeUrl"].as_str().is_some_and(host_only_sign_in_page)
                {
                    return Err(RelayFailure::named(HOST_ONLY_SIGN_IN_PAGE, ""));
                }
                Ok(answer)
            })
        });
        let start = if deep_link { SIGN_IN_RELAY_MCP_START_DEEP_LINK } else { SIGN_IN_RELAY_MCP_START };
        let started = post(start, decode_sign_in_relay_flow, input);
        RelayRemote::new(post, started)
    }

    /// `signInRemotely(serverId, input)`.
    async fn sign_in_remotely(&self, server: &str, input: Value) -> Result<Value, Failure> {
        let url = input["config"]["url"].as_str().unwrap_or_default().to_owned();
        let key = remote_page_key(server, &url);
        if self.supports(server, SIGN_IN_RELAY_CAPABILITY).await {
            let deep_link =
                self.supports(server, SIGN_IN_RELAY_DEEP_LINK_CAPABILITY).await && self.relay.receives_deep_link();
            let remote = self.relay_remote(server, input.clone(), deep_link);
            match self.relay.run(&key, remote, None, CancellationToken::new()).await {
                Ok(result) => return Ok(result),
                Err(failure) if failure.name() == HOST_ONLY_SIGN_IN_PAGE => {}
                Err(failure) => return Err(failure.into()),
            }
            let summaries = self.services.servers().list().await;
            let summary = summaries.iter().find(|summary| summary.get("id").and_then(Value::as_str) == Some(server));
            if !can_administer(summary.and_then(|summary| summary.get("role")).and_then(Value::as_str)) {
                return Ok(json!({ "toolCount": 0, "error": source_text("error.mcp.signInPageOnServer", &[]) }));
            }
            if !self.supports(server, MCP_SIGN_IN_CAPABILITY).await
                || !self.supports(server, TEAM_BROWSER_VIEW_CAPABILITY).await
            {
                return Ok(json!({ "toolCount": 0, "error": source_text("error.mcp.signInOnHost", &[]) }));
            }
            if summary.and_then(|summary| summary.get("active")) != Some(&json!(true)) {
                return Ok(json!({ "toolCount": 0, "error": source_text("error.mcp.signInPageOnServerSwitch", &[]) }));
            }
        }
        let body = json!({ "url": url });
        self.post(server, MCP_SIGN_IN_START, input, accept_empty).await?;
        self.pages().insert(key.clone(), Value::Null);
        let outcome = self.poll_sign_in(server, &key, &body).await;
        if outcome.is_err() {
            let _ = self.post(server, MCP_SIGN_IN_CANCEL, body, accept_empty).await;
        }
        self.pages().remove(&key);
        outcome
    }

    /// The status of the server's own sign-in, every second until it has a result.
    async fn poll_sign_in(&self, server: &str, key: &str, body: &Value) -> Result<Value, Failure> {
        loop {
            let status = self.post(server, MCP_SIGN_IN_STATUS, body.clone(), decode_sign_in_status).await?;
            if !status["result"].is_null() {
                return Ok(status["result"].clone());
            }
            self.pages().insert(key.to_owned(), status["tabId"].clone());
            tokio::time::sleep(REMOTE_SIGN_IN_POLL).await;
        }
    }
}

/// `scopedQueryHandler`: the server of the call (`None`: this computer).
fn scope(params: &Value) -> Result<Option<String>, Failure> {
    let server = inputs::agent_scope(params).map_err(Failure::plain)?;
    Ok((server != inputs::LOCAL_SERVER_ID).then_some(server))
}

/// `scopedHandler(decode, ...)`: the server of the call (`None`: this computer) and the checked payload.
fn scoped<T>(params: &Value, parse: impl FnOnce(&Value) -> inputs::Checked<T>) -> Result<(Option<String>, T), Failure> {
    let (server, payload) = inputs::agent_request(params, parse).map_err(Failure::plain)?;
    Ok(((server != inputs::LOCAL_SERVER_ID).then_some(server), payload))
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use codebot_app_services::{AgentService, RemoteServers, ServiceError, ShellEffects};
    use codebot_provider_admin::relay::RelayDependencies;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// The agent service and the shell of this computer: keeps the calls it gets.
    #[derive(Default)]
    struct Local {
        calls: Mutex<Vec<(String, Value)>>,
        link: Mutex<Option<String>>,
        outcome: Mutex<String>,
    }

    impl Local {
        fn note(&self, name: &str, value: Value) {
            self.calls.lock().unwrap().push((name.to_owned(), value));
        }

        fn calls(&self) -> Vec<(String, Value)> {
            self.calls.lock().unwrap().clone()
        }
    }

    fn servers_list() -> Vec<Value> {
        vec![json!({ "id": "m1", "name": "Files" }), json!({ "id": "m2", "name": "Mail" })]
    }

    #[async_trait]
    impl AgentService for Local {
        async fn list_mcp_servers(&self) -> Result<Vec<Value>, ServiceError> {
            Ok(servers_list())
        }
        async fn save_mcp_server(&self, input: Value) -> Result<Vec<Value>, ServiceError> {
            self.note("saveMcpServer", input);
            Ok(servers_list())
        }
        async fn remove_mcp_server(&self, input: Value) -> Result<Vec<Value>, ServiceError> {
            self.note("removeMcpServer", input);
            Ok(vec![servers_list()[1].clone()])
        }
        async fn set_mcp_server_enabled(&self, input: Value) -> Result<Vec<Value>, ServiceError> {
            self.note("setMcpServerEnabled", input);
            Ok(servers_list())
        }
        async fn test_mcp_server(&self, input: Value, options: Value) -> Result<Value, ServiceError> {
            self.note("testMcpServer", json!([input, options]));
            Ok(json!({ "toolCount": 3, "error": null }))
        }
        async fn refresh_all_agent_runtimes(&self, timing: &str) -> Result<(), ServiceError> {
            self.note("refreshAllAgentRuntimes", json!(timing));
            Ok(())
        }
        async fn mcp_sign_in_link(&self, input: Value) -> Result<Option<String>, ServiceError> {
            self.note("mcpSignInLink", input);
            Ok(self.link.lock().unwrap().clone())
        }
        async fn receive_mcp_sign_in_address(&self, input: Value) -> Result<Value, ServiceError> {
            self.note("receiveMcpSignInAddress", input);
            Ok(json!(*self.outcome.lock().unwrap()))
        }
    }

    #[async_trait]
    impl ShellEffects for Local {
        async fn write_clipboard_text(&self, text: &str) -> Result<(), ServiceError> {
            self.note("writeClipboard", json!(text));
            Ok(())
        }
    }

    /// Other servers: the capabilities they have, their answers by route, and the calls they got.
    #[derive(Default)]
    struct Remote {
        capabilities: Mutex<Vec<&'static str>>,
        answers: Mutex<HashMap<String, Vec<Value>>>,
        calls: Mutex<Vec<(String, Option<String>, Option<Value>, Option<u64>)>>,
        summaries: Mutex<Vec<Value>>,
    }

    impl Remote {
        fn answer(&self, path: &str, value: Value) {
            self.answers.lock().unwrap().entry(path.to_owned()).or_default().push(value);
        }

        fn paths(&self) -> Vec<String> {
            self.calls.lock().unwrap().iter().map(|(path, ..)| path.clone()).collect()
        }
    }

    #[async_trait]
    impl RemoteServers for Remote {
        async fn list(&self) -> Vec<Value> {
            self.summaries.lock().unwrap().clone()
        }
        async fn supports_capability(&self, server_id: &str, capability: &str) -> bool {
            server_id == "s1" && self.capabilities.lock().unwrap().contains(&capability)
        }
        async fn request(&self, _server_id: &str, path: &str, init: RemoteRequestInit) -> Result<Value, ServiceError> {
            self.calls.lock().unwrap().push((path.to_owned(), init.method, init.body, init.timeout_ms));
            let mut answers = self.answers.lock().unwrap();
            match answers.get_mut(path) {
                Some(list) if list.len() > 1 => Ok(list.remove(0)),
                Some(list) if !list.is_empty() => Ok(list[0].clone()),
                _ => Err(ServiceError::new(format!("no answer for {path}"))),
            }
        }
    }

    #[derive(Default)]
    struct Tools {
        started: AtomicUsize,
        prepared: Mutex<Vec<Value>>,
    }

    impl McpToolRuntimes for Tools {
        fn start(&self) {
            self.started.fetch_add(1, Ordering::SeqCst);
        }

        fn prepare_for_test(&self, config: Value) -> BoxFuture<()> {
            self.prepared.lock().unwrap().push(config);
            Box::pin(async {})
        }
    }

    struct Setup {
        channels: McpServers,
        local: Arc<Local>,
        remote: Arc<Remote>,
        tools: Arc<Tools>,
        access: Arc<McpAccessStore>,
        _folder: tempfile::TempDir,
    }

    fn setup() -> Setup {
        let folder = tempfile::tempdir().unwrap();
        let services = AppServices::default();
        let local = Arc::new(Local::default());
        let remote = Arc::new(Remote::default());
        services.install_agents(local.clone());
        services.install_shell(local.clone());
        services.install_servers(remote.clone());
        let access = Arc::new(McpAccessStore::new(folder.path()));
        assert!(access.load());
        let tools = Arc::new(Tools::default());
        let relay = SignInRelayClient::new(RelayDependencies::new(Arc::new(|_| Box::pin(async { Ok(()) }))));
        let channels = McpServers::new(services, Arc::clone(&access), tools.clone(), relay);
        Setup { channels, local, remote, tools, access, _folder: folder }
    }

    fn config() -> Value {
        json!({
            "id": "m1", "name": "Files", "transport": "http", "enabled": true, "command": "", "args": [], "env": [],
            "envPassthrough": [], "workingDirectory": "", "url": "https://mcp.example/x", "headers": [],
        })
    }

    async fn call(setup: &Setup, method: &str, server: &str, payload: Value) -> Result<Value, Failure> {
        setup.channels.call(method, &json!({ "serverId": server, "payload": payload })).await.expect("a channel")
    }

    #[tokio::test]
    async fn local_calls_reach_the_agent_service() {
        let setup = setup();
        assert_eq!(setup.channels.call("servers:mcp:unknown", &json!({})).await, None);
        assert_eq!(call(&setup, "servers:mcp:list", "local", Value::Null).await.unwrap(), json!(servers_list()));
        call(&setup, "servers:mcp:save", "local", json!({ "config": config() })).await.unwrap();
        assert_eq!(setup.tools.started.load(Ordering::SeqCst), 1, "a save starts the tool runtimes");
        call(&setup, "servers:mcp:set-enabled", "local", json!({ "mcpServerId": "m1", "enabled": false })).await.unwrap();
        assert_eq!(setup.tools.started.load(Ordering::SeqCst), 1, "turning a server off starts nothing");
        call(&setup, "servers:mcp:set-enabled", "local", json!({ "mcpServerId": "m1", "enabled": true })).await.unwrap();
        assert_eq!(setup.tools.started.load(Ordering::SeqCst), 2);
        let tested = call(&setup, "servers:mcp:test", "local", json!({ "config": config() })).await.unwrap();
        assert_eq!(tested, json!({ "toolCount": 3, "error": null }));
        assert_eq!(*setup.tools.prepared.lock().unwrap(), vec![config()]);
        assert_eq!(
            setup.local.calls().last().unwrap().1,
            json!([{ "config": config() }, { "storedCredentials": true, "signInPlace": "here" }])
        );
        assert_eq!(
            call(&setup, "servers:mcp:save", "local", json!({ "config": 1 })).await.unwrap_err().message,
            "An MCP server is required."
        );
        assert_eq!(call(&setup, "servers:mcp:list", "", Value::Null).await.unwrap_err().message, "serverId is required.");
    }

    #[tokio::test]
    async fn access_is_saved_checked_and_removed_with_its_server() {
        let setup = setup();
        let snapshot = call(&setup, "servers:mcp:get-access", "local", Value::Null).await.unwrap();
        assert_eq!(snapshot["revision"], json!(0));
        assert_eq!(snapshot["mine"], json!({ "m1": "manage", "m2": "manage" }));
        let change = |revision: u64, id: &str, agents: Value| {
            json!({ "revision": revision, "mcpServerId": id, "access": { "agents": agents, "everyone": "use", "roles": {} } })
        };
        let unknown = call(&setup, "servers:mcp:set-access", "local", change(0, "m9", json!(null))).await.unwrap_err();
        assert_eq!(unknown.message, "Invalid MCP access change.");
        let saved = call(&setup, "servers:mcp:set-access", "local", change(0, "m1", json!(["a1"]))).await.unwrap();
        assert_eq!(saved["revision"], json!(1));
        assert_eq!(saved["servers"]["m1"]["agents"], json!(["a1"]));
        assert_eq!(setup.local.calls().last().unwrap(), &("refreshAllAgentRuntimes".to_owned(), json!("now")));
        call(&setup, "servers:mcp:set-access", "local", change(1, "m1", json!(["a1", "a2"]))).await.unwrap();
        assert_eq!(setup.local.calls().last().unwrap().1, json!("after-background-work"));
        let before = setup.local.calls().len();
        call(&setup, "servers:mcp:set-access", "local", change(2, "m1", json!(["a2", "a1"]))).await.unwrap();
        assert_eq!(setup.local.calls().len(), before, "the same agents start nothing again");
        let stale = call(&setup, "servers:mcp:set-access", "local", change(0, "m1", json!(null))).await.unwrap_err();
        assert_eq!(stale.message, "Someone changed the access to this MCP server. Make your change again.");
        call(&setup, "servers:mcp:remove", "local", json!({ "mcpServerId": "m1" })).await.unwrap();
        assert_eq!(setup.access.get("m1"), mcp_access::Access::default_access(), "the access goes with the server");
    }

    #[tokio::test]
    async fn sign_in_links_and_relay_outcomes_of_this_computer() {
        let setup = setup();
        let link = call(&setup, "servers:mcp:copy-sign-in-link", "local", json!({ "url": "https://x" })).await;
        assert_eq!(link.unwrap_err().message, "The sign-in page is not open yet. Try again in a moment.");
        *setup.local.link.lock().unwrap() = Some("https://sign.in/page".to_owned());
        call(&setup, "servers:mcp:copy-sign-in-link", "local", json!({ "url": "https://x" })).await.unwrap();
        assert_eq!(setup.local.calls().last().unwrap(), &("writeClipboard".to_owned(), json!("https://sign.in/page")));
        let complete = json!({ "url": "https://x", "address": "http://127.0.0.1:1/cb?code=1" });
        *setup.local.outcome.lock().unwrap() = "ended".to_owned();
        let ended = call(&setup, "servers:mcp:complete-sign-in-relay", "local", complete.clone()).await.unwrap_err();
        assert_eq!(ended.message, "This sign-in ended. Start it again.");
        *setup.local.outcome.lock().unwrap() = "invalid".to_owned();
        let invalid = call(&setup, "servers:mcp:complete-sign-in-relay", "local", complete.clone()).await.unwrap_err();
        assert_eq!(invalid.message, "This is not the address at the end of this sign-in. Copy the full address from the browser.");
        *setup.local.outcome.lock().unwrap() = "accepted".to_owned();
        assert_eq!(call(&setup, "servers:mcp:complete-sign-in-relay", "local", complete).await.unwrap(), Value::Null);
        assert_eq!(call(&setup, "servers:mcp:sign-in-page", "local", json!({ "url": "https://x" })).await.unwrap(), Value::Null);
        assert_eq!(call(&setup, "servers:mcp:sign-in-relay", "local", json!({ "url": "https://x" })).await.unwrap(), Value::Null);
        let open = call(&setup, "servers:mcp:open-sign-in-relay", "local", json!({ "url": "https://x" })).await.unwrap_err();
        assert_eq!(open.message, "This sign-in ended. Start it again.");
    }

    #[tokio::test]
    async fn other_servers_need_their_capabilities() {
        let setup = setup();
        let unsupported = call(&setup, "servers:mcp:list", "s1", Value::Null).await.unwrap_err();
        assert_eq!(unsupported.message, "MCP servers are not supported by this server.");
        assert_eq!(call(&setup, "servers:mcp:list-sign-ins", "s1", Value::Null).await.unwrap(), json!([]));
        let copy = call(&setup, "servers:mcp:copy-sign-in-link", "s1", json!({ "url": "https://x" })).await.unwrap_err();
        assert_eq!(copy.message, "Sign-in to an MCP server works only in CodeBot on the host computer.");
        setup.remote.capabilities.lock().unwrap().push(MCP_SERVERS_CAPABILITY);
        let access = call(&setup, "servers:mcp:get-access", "s1", Value::Null).await.unwrap_err();
        assert_eq!(access.message, "MCP servers are not supported by this server.");
        let app = call(&setup, "servers:mcp:sign-in-app", "s1", json!({ "mcpServerId": "m1" })).await.unwrap_err();
        assert_eq!(app.message, "This server does not support sign-in apps. Update CodeBot on the host.");
        let sign_out = call(&setup, "servers:mcp:sign-out", "s1", json!({ "mcpServerId": "m1" })).await.unwrap_err();
        assert_eq!(sign_out.message, "Sign-in to an MCP server works only in CodeBot on the host computer.");
    }

    #[tokio::test]
    async fn other_servers_answer_through_their_team_api() {
        let setup = setup();
        setup.remote.capabilities.lock().unwrap().extend([MCP_SERVERS_CAPABILITY, MCP_ACCESS_CAPABILITY]);
        setup.remote.answer(MCP_LIST, json!([config()]));
        setup.remote.answer(MCP_TEST, json!({ "toolCount": 2, "error": null }));
        setup.remote.answer(
            MCP_ACCESS_READ,
            json!({ "revision": 4, "mine": { "m1": "use" }, "servers": { "m1": { "agents": ["a", "a"], "everyone": "use", "roles": {} } } }),
        );
        setup.remote.answer(MCP_SAVE, json!([{ "id": "bad" }]));
        assert_eq!(call(&setup, "servers:mcp:list", "s1", Value::Null).await.unwrap(), json!([config()]));
        assert_eq!(
            call(&setup, "servers:mcp:test", "s1", json!({ "config": config() })).await.unwrap(),
            json!({ "toolCount": 2, "error": null })
        );
        assert_eq!(
            call(&setup, "servers:mcp:get-access", "s1", Value::Null).await.unwrap(),
            json!({ "revision": 4, "mine": { "m1": "use" }, "servers": { "m1": { "agents": ["a"], "everyone": "use", "roles": {} } } })
        );
        let refused = call(&setup, "servers:mcp:save", "s1", json!({ "config": config() })).await.unwrap_err();
        assert_eq!(refused.message, codebot_app_services::servers::TEXT_UNSAFE_DATA);
        assert_eq!(refused.reference.as_deref(), Some("code/protocol_error"));
        let calls = setup.remote.calls.lock().unwrap().clone();
        assert_eq!(calls[0], (MCP_LIST.to_owned(), None, None, None), "the list is a GET");
        assert_eq!(calls[1].0, MCP_TEST);
        assert_eq!(calls[1].3, Some(REMOTE_TEST_TIMEOUT_MS));
        assert_eq!(calls[2], (MCP_ACCESS_READ.to_owned(), Some("POST".to_owned()), Some(json!({})), None));
    }

    #[tokio::test(start_paused = true)]
    async fn a_sign_in_without_relay_follows_the_server_tab() {
        let setup = Arc::new(setup());
        setup.remote.capabilities.lock().unwrap().extend([MCP_SERVERS_CAPABILITY, MCP_SIGN_IN_CAPABILITY]);
        setup.remote.answer(MCP_SIGN_IN_START, Value::Null);
        setup.remote.answer(MCP_SIGN_IN_STATUS, json!({ "tabId": "t1", "result": null }));
        setup.remote.answer(MCP_SIGN_IN_STATUS, json!({ "tabId": "t1", "result": { "toolCount": 5, "error": null } }));
        let running = Arc::clone(&setup);
        let sign_in = tokio::spawn(async move {
            call(&running, "servers:mcp:sign-in", "s1", json!({ "config": config() })).await
        });
        tokio::time::sleep(Duration::from_millis(500)).await;
        let page = call(&setup, "servers:mcp:sign-in-page", "s1", json!({ "url": "https://mcp.example/x" })).await;
        assert_eq!(page.unwrap(), json!("t1"), "the tab shows while the sign-in runs");
        assert_eq!(sign_in.await.unwrap().unwrap(), json!({ "toolCount": 5, "error": null }));
        let page = call(&setup, "servers:mcp:sign-in-page", "s1", json!({ "url": "https://mcp.example/x" })).await;
        assert_eq!(page.unwrap(), Value::Null);
        assert_eq!(setup.remote.paths(), [MCP_SIGN_IN_START, MCP_SIGN_IN_STATUS, MCP_SIGN_IN_STATUS]);
    }

    #[tokio::test]
    async fn a_relayed_sign_in_whose_page_opens_on_the_server_asks_for_an_admin() {
        let setup = setup();
        setup.remote.capabilities.lock().unwrap().push(SIGN_IN_RELAY_CAPABILITY);
        setup.remote.answer(SIGN_IN_RELAY_MCP_START, json!({ "flowId": "f1" }));
        setup.remote.answer(
            SIGN_IN_RELAY_STATUS,
            json!({ "authorizeUrl": "http://127.0.0.1:9/authorize", "callback": null, "result": null }),
        );
        setup.remote.answer("/v1/admin/sign-in-relay/cancel", Value::Null);
        *setup.remote.summaries.lock().unwrap() = vec![json!({ "id": "s1", "role": "member", "active": true })];
        let result = call(&setup, "servers:mcp:sign-in", "s1", json!({ "config": config() })).await.unwrap();
        assert_eq!(
            result,
            json!({ "toolCount": 0, "error": "This sign-in page opens only on the server. Ask an owner or admin of the server to sign in." })
        );
        *setup.remote.summaries.lock().unwrap() = vec![json!({ "id": "s1", "role": "admin", "active": true })];
        let result = call(&setup, "servers:mcp:sign-in", "s1", json!({ "config": config() })).await.unwrap();
        assert_eq!(result["error"], json!("Sign-in to an MCP server works only in CodeBot on the host computer."));
        assert!(!host_only_sign_in_page("https://127.0.0.1/a"));
        assert!(host_only_sign_in_page("http://[::1]:8/a"));
        assert!(host_only_sign_in_page("http://LOCALHOST:8/a"));
    }
}
