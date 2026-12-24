//! The MCP tools: the five MCP server tools (`mcp-tools.ts` with the router glue `#mcpServerTool` and
//! `#keysFromPerson`), the status of an installed Marketplace app (`marketplaceAppStatus`), the sign-in hints that
//! `tool_search` adds (`#searchSignIns`), and the MCP-proxied tool call of a provider without MCP support of its own
//! (`#userMcpTool`, antigravity's `tool_call`).
//!
//! The MCP gateway (probing, OAuth sign-ins, the stdio relay, calling a server's tool) stays behind [`McpHost`]; this
//! module owns every decision, text, limit and redaction the tools make around it.

use super::validate;
use super::{
    Approval, ApprovalOptions, BoxFuture, Decision, NetCtx, NetHandler, Route, json_text,
    profile_tool_error_message, source_text,
};
use crate::js_text::{is_js_space, js_trim, utf16_head, utf16_len};
use crate::tools::zod::{Issue, S};
use crate::tools::{HandlerResult, ToolCall, ToolError, tool_failure, tool_result};
use fancy_regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::sync::{Arc, OnceLock};
use tokio_util::sync::CancellationToken;

pub const COMPUTER_USE_MCP_SERVER_ID: &str = "codebot-computer-use";
pub const COMPUTER_USE_MCP_SERVER_NAME: &str = "computer_use";
const GITHUB_CONNECTOR_MCP_SERVER_ID: &str = "codebot-github";
/// The names of the app's own MCP servers, as the provider sees them. One list for the whole host.
pub const RESERVED_MCP_SERVER_NAMES: [&str; 2] = ["codebot", "codebot_browser"];
const MCP_SIGN_IN_ITEM_TYPE_PREFIX: &str = "mcp-sign-in:";

// INPUT_LIMITS
const MCP_SERVER_NAME: usize = 80;
const MCP_URL: usize = 2_048;
const MCP_COMMAND: usize = 4_096;
const MCP_ARGS: usize = 64;
const MCP_ARG_VALUE: usize = 4_096;
const MCP_ENV_NAME: usize = 255;
const MCP_HEADERS: usize = 32;
const MCP_HEADER_VALUE: usize = 8_192;
const PATH: usize = 4_096;

const APPLIES_FROM: &str = "the next turn of each agent";
const SIGN_IN_NEXT: &str = "A Sign in card is in this conversation. Only the user sees it: do not check it, and do not test again in this turn. Tell the user to press Sign in on it, end your turn, and test again when the user says it is done. Another needs_sign_in means only that the sign-in is not done; it is not an CodeBot fault. If the user sees no card, tell them to sign in from Marketplace, Apps, the server's page, and end your turn. Do not send codebot.send_feedback about the card unless the user asks for it, or says that the sign-in there failed too.";
const NEEDS_KEY_NEXT: &str = "When the user gave the key, call codebot.save_mcp_server again with it in headers, such as Authorization: Bearer <token>, or with the full address when the key is in the address that the user gave. Otherwise ask the user to enter the key with Edit on the server's page in Marketplace, Apps. Do not ask for the key in the chat or show it.";
const SIGN_IN_REFUSED_NEXT: &str = "The tools that need a sign-in fail until the user adds a sign-in app to this server. Tell the user what the error says, in plain words. Do not offer a Sign in card or ask the user to sign in before the sign-in app is there.";
const MASK: &str = "•••";

pub const MCP_SERVER_TOOLS: [&str; 5] = [
    "list_mcp_servers",
    "save_mcp_server",
    "test_mcp_server",
    "set_mcp_server_enabled",
    "remove_mcp_server",
];

/// `isMcpServerTool`.
pub fn is_mcp_server_tool(tool: &str) -> bool {
    MCP_SERVER_TOOLS.contains(&tool)
}

/// `McpKeyValue`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyValue {
    pub key: String,
    pub value: String,
}

/// `McpServerConfig`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpServerConfig {
    pub id: String,
    pub name: String,
    /// `stdio` or `http`.
    pub transport: String,
    pub enabled: bool,
    pub command: String,
    pub args: Vec<String>,
    pub env: Vec<KeyValue>,
    pub env_passthrough: Vec<String>,
    pub working_directory: String,
    pub url: String,
    pub headers: Vec<KeyValue>,
}

fn pairs_json(pairs: &[KeyValue]) -> Value {
    Value::Array(
        pairs
            .iter()
            .map(|p| json!({ "key": p.key, "value": p.value }))
            .collect(),
    )
}

fn pairs_from(value: Option<&Value>) -> Option<Vec<KeyValue>> {
    value?
        .as_array()?
        .iter()
        .map(|p| {
            Some(KeyValue {
                key: p.get("key")?.as_str()?.to_string(),
                value: p.get("value")?.as_str()?.to_string(),
            })
        })
        .collect()
}

fn strings_from(value: Option<&Value>) -> Option<Vec<String>> {
    value?
        .as_array()?
        .iter()
        .map(|v| v.as_str().map(str::to_string))
        .collect()
}

impl McpServerConfig {
    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "transport": self.transport,
            "enabled": self.enabled,
            "command": self.command,
            "args": self.args,
            "env": pairs_json(&self.env),
            "envPassthrough": self.env_passthrough,
            "workingDirectory": self.working_directory,
            "url": self.url,
            "headers": pairs_json(&self.headers),
        })
    }

    pub fn from_json(value: &Value) -> Option<Self> {
        let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
        Some(Self {
            id: text("id")?,
            name: text("name")?,
            transport: text("transport")?,
            enabled: value.get("enabled")?.as_bool()?,
            command: text("command")?,
            args: strings_from(value.get("args"))?,
            env: pairs_from(value.get("env"))?,
            env_passthrough: strings_from(value.get("envPassthrough"))?,
            working_directory: text("workingDirectory")?,
            url: text("url")?,
            headers: pairs_from(value.get("headers"))?,
        })
    }

    fn is_http(&self) -> bool {
        self.transport == "http"
    }

    fn is_stdio(&self) -> bool {
        self.transport == "stdio"
    }
}

/// `McpSignInState`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpSignInState {
    pub mcp_server_id: String,
    pub signed_in: bool,
    pub needs_sign_in: Option<bool>,
}

/// `McpProbeOutcome`.
#[derive(Debug, Clone, PartialEq)]
pub struct McpProbeOutcome {
    pub tool_count: Value,
    pub tools: Value,
    pub error: Option<String>,
    /// `sign_in` or `key`.
    pub needs: Option<String>,
}

impl McpProbeOutcome {
    pub fn from_json(value: &Value) -> Option<Self> {
        Some(Self {
            tool_count: value.get("toolCount")?.clone(),
            tools: value.get("tools")?.clone(),
            error: value
                .get("error")
                .and_then(Value::as_str)
                .map(str::to_string),
            needs: value
                .get("needs")
                .and_then(Value::as_str)
                .map(str::to_string),
        })
    }
}

/// `McpSignInOffer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignInOffer {
    None,
    Offered,
    Refused,
}

/// The answer of `callTool` (`{ result } | { error }`).
#[derive(Debug, Clone, PartialEq)]
pub enum McpCallAnswer {
    Result(Value),
    Error(String),
}

/// A system card in the conversation (`#postSystemCard`).
#[derive(Debug, Clone, PartialEq)]
pub struct SystemCard {
    pub item_type: String,
    pub text: String,
    pub event_type: String,
    pub detail: Value,
}

/// What the MCP tools need from the app: `AgentMcpServers` (the MCP gateway) and the router's state.
pub trait McpHost: Send + Sync {
    /// `this.#mcpServers !== null`.
    fn has_servers(&self) -> bool;
    fn list(&self) -> Vec<McpServerConfig>;
    /// `servers.builtIn()` (all of them: the tools leave out Computer Use for an agent without it).
    fn built_in(&self) -> Vec<McpServerConfig>;
    fn sign_ins(&self) -> Vec<McpSignInState>;
    fn sign_in_failure(&self, config: &McpServerConfig) -> Option<String>;
    fn save<'a>(&'a self, config: &'a McpServerConfig) -> BoxFuture<'a, Result<(), ToolError>>;
    fn set_enabled<'a>(
        &'a self,
        mcp_server_id: &'a str,
        enabled: bool,
    ) -> BoxFuture<'a, Result<(), ToolError>>;
    fn remove<'a>(&'a self, mcp_server_id: &'a str) -> BoxFuture<'a, Result<(), ToolError>>;
    fn inspect<'a>(
        &'a self,
        config: &'a McpServerConfig,
        tested: bool,
    ) -> BoxFuture<'a, Result<McpProbeOutcome, ToolError>>;
    fn sign_in_offer<'a>(&'a self, config: &'a McpServerConfig) -> BoxFuture<'a, SignInOffer>;
    /// `servers.redact`.
    fn redact(&self, text: &str) -> String;
    fn for_agent(&self, agent_id: &str) -> Vec<McpServerConfig>;
    fn allows_agent(&self, mcp_server_id: &str, agent_id: &str) -> bool;
    fn call_tool<'a>(
        &'a self,
        config: &'a McpServerConfig,
        name: &'a str,
        arguments: &'a Value,
    ) -> BoxFuture<'a, Result<McpCallAnswer, ToolError>>;

    /// `agentComputerUseEnabled` of the agent in the store (false for an unknown agent).
    fn computer_use_enabled(&self, agent_id: &str) -> bool;
    fn public_thread_id(&self, agent_id: &str, thread_id: &str) -> String;
    /// `attention.awaitToolApproval`.
    fn await_tool_approval<'a>(
        &'a self,
        approval: Approval,
        options: ApprovalOptions,
    ) -> BoxFuture<'a, Result<Decision, ToolError>>;
    /// `#requestedByPerson(agentId, turnId, threadId)`.
    fn requested_by_person(&self, agent_id: &str, turn_id: &str, thread_id: &str) -> bool;
    /// `messaging.store.linkForThread(threadId)` is set.
    fn messaging_link_for_thread(&self, thread_id: &str) -> bool;
    /// `channels.store.channelForThread(threadId)`.
    fn channel_for_thread(&self, thread_id: &str) -> Option<String>;
    /// `channels.localRequestHolds(channelId, agentId, turnId, token)` (a failure counts as false).
    fn local_request_holds<'a>(
        &'a self,
        channel_id: &'a str,
        agent_id: &'a str,
        turn_id: &'a str,
        token: &'a str,
    ) -> BoxFuture<'a, bool>;
    /// Whether a message of this turn in the thread's snapshot has this item type.
    fn turn_has_card(
        &self,
        agent_id: &str,
        thread_id: &str,
        turn_id: &str,
        item_type: &str,
    ) -> bool;
    /// `#postSystemCard`.
    fn post_system_card(
        &self,
        agent_id: &str,
        thread_id: &str,
        turn_id: &str,
        card: SystemCard,
    ) -> Result<(), ToolError>;
    /// `#recordMcpServerAdder(agentId, turnId, config)` (failures are logged, never raised).
    fn record_mcp_server_adder<'a>(
        &'a self,
        agent_id: &'a str,
        turn_id: &'a str,
        config: &'a McpServerConfig,
    ) -> BoxFuture<'a, ()>;
    /// `#keepMcpServerOwners(mcpServerOwners?.removed(id))`.
    fn mcp_server_owners_removed<'a>(&'a self, mcp_server_id: &'a str) -> BoxFuture<'a, ()>;
    /// `registerSecretValues(values)` of `@codebot/logging`.
    fn register_secret_values(&self, values: &[String]);
    /// `redactText` of `@codebot/logging`.
    fn redact_text(&self, text: &str) -> String;
    /// `process.env[name]`.
    fn env_var(&self, name: &str) -> Option<String>;
    /// `client.relaysMcpServer?.(threadId, config)`: `None` when the client has no relay.
    fn relays_mcp_server(&self, thread_id: &str, config: &McpServerConfig) -> Option<bool>;
    /// `client.callRelayedMcpTool?.(threadId, config, tool, arguments)`: `Ok(None)` when it has none or it gives null.
    fn call_relayed_mcp_tool<'a>(
        &'a self,
        thread_id: &'a str,
        config: &'a McpServerConfig,
        tool: &'a str,
        arguments: &'a Value,
    ) -> BoxFuture<'a, Result<Option<McpCallAnswer>, ToolError>>;
}

// ---------------------------------------------------------------- contracts (ipc-mcp-servers.ts)

/// A key that is exactly the name of an own MCP server (the old, narrow `isReservedMcpServerName`). The host uses it to
/// choose the key of a server in the config of a provider.
pub fn is_own_mcp_server_key(name: &str) -> bool {
    RESERVED_MCP_SERVER_NAMES.contains(&js_trim(name).to_lowercase().as_str())
}

/// `isReservedMcpServerName`.
pub fn is_reserved_mcp_server_name(name: &str) -> bool {
    // The name that the provider sees: each character outside `[A-Za-z0-9_-]` becomes `_`. A name that is not exactly an
    // own name, but starts with one and a `__`, gives tools that look like tools of the app, so it is reserved too.
    let seen: String = js_trim(name)
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
        .collect();
    RESERVED_MCP_SERVER_NAMES.iter().any(|own| seen == *own || seen.starts_with(&format!("{own}__")))
}

/// `isMcpHeaderName`.
pub fn is_mcp_header_name(key: &str) -> bool {
    let name = js_trim(key);
    name.is_empty()
        || name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+.^_`|~-".contains(&b))
}

fn is_http_url(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "http" | "https"))
}

/// `mcpConfigErrors`: the first error of name, command, url, headers, in that order.
pub fn mcp_config_error(config: &McpServerConfig) -> Option<String> {
    let name = js_trim(&config.name);
    let name_error = if name.is_empty() {
        Some("Enter a name for this MCP server.".to_string())
    } else if utf16_len(name) > MCP_SERVER_NAME {
        Some(format!(
            "Use {MCP_SERVER_NAME} characters or fewer for the name."
        ))
    } else if is_reserved_mcp_server_name(name)
        || name.to_lowercase() == COMPUTER_USE_MCP_SERVER_NAME
    {
        Some(format!("CodeBot already uses the name {name}."))
    } else {
        None
    };
    if name_error.is_some() {
        return name_error;
    }
    if config.transport == "stdio" {
        return js_trim(&config.command)
            .is_empty()
            .then(|| "Enter the command that launches this server.".to_string());
    }
    if !is_http_url(&config.url) {
        return Some("Enter an http or https address.".into());
    }
    if config.headers.iter().any(|h| !is_mcp_header_name(&h.key)) {
        return Some("Header names cannot contain spaces or symbols such as : ( ) /. Use a name such as Authorization, and put the key or token in Value.".into());
    }
    None
}

fn normalize_pairs(pairs: &[KeyValue]) -> Vec<KeyValue> {
    pairs
        .iter()
        .map(|p| KeyValue {
            key: js_trim(&p.key).to_string(),
            value: p.value.clone(),
        })
        .filter(|p| !p.key.is_empty())
        .collect()
}

/// `normalizeMcpConfig`.
pub fn normalize_mcp_config(config: &McpServerConfig) -> McpServerConfig {
    let stdio = config.is_stdio();
    McpServerConfig {
        id: config.id.clone(),
        name: js_trim(&config.name).to_string(),
        transport: config.transport.clone(),
        enabled: config.enabled,
        command: if stdio {
            js_trim(&config.command).to_string()
        } else {
            String::new()
        },
        args: if stdio {
            config
                .args
                .iter()
                .filter(|a| !js_trim(a).is_empty())
                .cloned()
                .collect()
        } else {
            vec![]
        },
        env: if stdio {
            normalize_pairs(&config.env)
        } else {
            vec![]
        },
        env_passthrough: if stdio {
            config
                .env_passthrough
                .iter()
                .map(|v| js_trim(v).to_string())
                .filter(|v| !v.is_empty())
                .collect()
        } else {
            vec![]
        },
        working_directory: if stdio {
            js_trim(&config.working_directory).to_string()
        } else {
            String::new()
        },
        url: if stdio {
            String::new()
        } else {
            js_trim(&config.url).to_string()
        },
        headers: if stdio {
            vec![]
        } else {
            normalize_pairs(&config.headers)
        },
    }
}

/// `agentMcpServers(configs, computerUse)`.
pub fn agent_mcp_servers(
    configs: Vec<McpServerConfig>,
    computer_use: bool,
) -> Vec<McpServerConfig> {
    if computer_use {
        configs
    } else {
        configs
            .into_iter()
            .filter(|c| c.id != COMPUTER_USE_MCP_SERVER_ID)
            .collect()
    }
}

/// `agentFallbackMcpServers`: the servers that a provider without its own MCP support gets through CodeBot.
pub fn agent_fallback_mcp_servers(
    enabled: &[McpServerConfig],
    saved_ids: &HashSet<String>,
    workspace_access: bool,
    computer_use: bool,
) -> Vec<McpServerConfig> {
    enabled
        .iter()
        .filter(|c| {
            (c.id == GITHUB_CONNECTOR_MCP_SERVER_ID
                || (c.id == COMPUTER_USE_MCP_SERVER_ID && computer_use)
                || (saved_ids.contains(&c.id) && !is_reserved_mcp_server_name(&c.name)))
                && (c.is_http() || !workspace_access)
        })
        .cloned()
        .collect()
}

/// `providerMcpServerName`.
pub fn provider_mcp_server_name(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// `findAgentMcpTool`: the server whose name (as given, as the provider name, or `codebot_` + it) prefixes the tool
/// name; the longest prefix wins, and the first server on a tie.
pub fn find_agent_mcp_tool(
    configs: &[McpServerConfig],
    name: &str,
) -> Option<(McpServerConfig, String)> {
    let mut found: Option<(usize, &McpServerConfig, String)> = None;
    for config in configs {
        let provider = provider_mcp_server_name(&config.name);
        for server in [
            config.name.clone(),
            provider.clone(),
            format!("codebot_{provider}"),
        ] {
            let prefix = format!("{server}.");
            if !name.starts_with(&prefix) || name.len() == prefix.len() {
                continue;
            }
            let length = utf16_len(&prefix);
            if found.as_ref().is_none_or(|(best, _, _)| length > *best) {
                found = Some((length, config, name[prefix.len()..].to_string()));
            }
        }
    }
    found.map(|(_, config, tool)| (config.clone(), tool))
}

// ---------------------------------------------------------------- redaction (mcp-redaction.ts)

const USER_PROFILE_VARIABLES: [&str; 14] = [
    "HOME",
    "USER",
    "LOGNAME",
    "TMPDIR",
    "PATH",
    "SHELL",
    "USERNAME",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    "TEMP",
    "TMP",
    "SYSTEMROOT",
    "WINDIR",
];

/// `mcpEnvironment(config)`: the pass-through variables that are set, then the configured ones (a key given twice
/// keeps its first place and its last value, like a JS object).
fn mcp_environment(host: &dyn McpHost, config: &McpServerConfig) -> Vec<(String, String)> {
    let mut environment: Vec<(String, String)> = Vec::new();
    let mut set = |key: &str, value: String| match environment.iter_mut().find(|(k, _)| k == key) {
        Some(entry) => entry.1 = value,
        None => environment.push((key.to_string(), value)),
    };
    for name in &config.env_passthrough {
        if let Some(value) = host.env_var(name) {
            set(name, value);
        }
    }
    for pair in &config.env {
        set(&pair.key, pair.value.clone());
    }
    environment
}

/// `mcpSecretValues([config])`.
fn mcp_secret_values(host: &dyn McpHost, config: &McpServerConfig) -> Vec<String> {
    let mut values: Vec<String> = Vec::new();
    let mut add = |value: String| {
        if !values.contains(&value) {
            values.push(value);
        }
    };
    for (name, value) in mcp_environment(host, config) {
        let inherited = USER_PROFILE_VARIABLES.contains(&name.to_uppercase().as_str())
            && host.env_var(&name).as_deref() == Some(value.as_str());
        if !inherited {
            add(value);
        }
    }
    for pair in &config.headers {
        add(pair.value.clone());
    }
    if !config.url.is_empty()
        && let Ok(url) = url::Url::parse(&config.url)
        && let Some(query) = url.query()
        && !query.is_empty()
    {
        add(query.to_string());
    }
    values.into_iter().filter(|v| utf16_len(v) >= 4).collect()
}

/// `redactMcpSecrets(text, config)`: mask the server's own values, then the logging rules.
pub fn redact_mcp_secrets(host: &dyn McpHost, text: &str, config: &McpServerConfig) -> String {
    let mut result = text.to_string();
    for value in mcp_secret_values(host, config) {
        if utf16_len(&value) < 4
            || matches!(
                value.to_lowercase().as_str(),
                "true" | "false" | "null" | "none"
            )
        {
            continue;
        }
        result = result.split(value.as_str()).collect::<Vec<_>>().join(MASK);
    }
    host.redact_text(&result)
}

/// `isSecretName` of `@codebot/logging`.
pub fn is_secret_name(name: &str) -> bool {
    static SECRET_KEY: OnceLock<Regex> = OnceLock::new();
    SECRET_KEY
        .get_or_init(|| {
            Regex::new(r"(?i)^(?:[A-Za-z0-9_.-]{0,64}(?:password|passwd|passphrase|secret|token|credential|authorization|cookie|api[_-]?key|private[_-]?key|signing[_-]?key)[A-Za-z0-9_.-]{0,64}|keys?)$")
                .expect("secret key pattern")
        })
        .is_match(name)
        .unwrap_or(false)
}

// ---------------------------------------------------------------- tool results

/// `addressWithoutQuery`.
fn address_without_query(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(address) => format!(
            "{}{}",
            address.origin().ascii_serialization(),
            address.path()
        ),
        Err(_) => url.to_string(),
    }
}

/// `describeServer`.
fn describe_server(config: &McpServerConfig, sign_ins: &[McpSignInState]) -> Value {
    if config.is_http() {
        let sign_in = sign_ins.iter().find(|s| s.mcp_server_id == config.id);
        let mut out = json!({
            "name": config.name,
            "transport": config.transport,
            "enabled": config.enabled,
            "url": address_without_query(&config.url),
            "headerNames": config.headers.iter().map(|h| h.key.clone()).collect::<Vec<_>>(),
            "signedIn": sign_in.is_some_and(|s| s.signed_in),
        });
        if sign_in.and_then(|s| s.needs_sign_in) == Some(true) {
            out["needsSignIn"] = json!(true);
        }
        return out;
    }
    let mut out = json!({
        "name": config.name,
        "transport": config.transport,
        "enabled": config.enabled,
        "command": config.command,
        "argumentCount": config.args.len(),
    });
    if !config.working_directory.is_empty() {
        out["workingDirectory"] = json!(config.working_directory);
    }
    let names: Vec<String> = config
        .env
        .iter()
        .map(|p| p.key.clone())
        .chain(config.env_passthrough.iter().cloned())
        .collect();
    out["environmentNames"] = json!(names);
    out
}

fn describe_built_in_server(config: &McpServerConfig) -> Value {
    json!({ "name": config.name, "transport": config.transport, "enabled": true, "builtIn": true })
}

fn holds_keys(config: &McpServerConfig) -> bool {
    !config.headers.is_empty() || !config.env.is_empty() || !config.env_passthrough.is_empty()
}

/// `serverMoves(saved, next)`.
fn server_moves(saved: &McpServerConfig, next: &McpServerConfig) -> bool {
    if saved.transport != next.transport {
        return true;
    }
    if saved.is_stdio() {
        return saved.command != next.command
            || saved.working_directory != next.working_directory
            || saved.args != next.args;
    }
    match (url::Url::parse(&saved.url), url::Url::parse(&next.url)) {
        (Ok(a), Ok(b)) => a.origin().ascii_serialization() != b.origin().ascii_serialization(),
        _ => saved.url != next.url,
    }
}

/// `serverTarget`.
fn server_target(config: &McpServerConfig) -> String {
    if config.is_http() {
        return address_without_query(&config.url);
    }
    let line = std::iter::once(config.command.as_str())
        .chain(config.args.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join(" ");
    if utf16_len(&line) > 500 {
        format!("{}…", utf16_head(&line, 499))
    } else {
        line
    }
}

fn same_header(left: &str, right: &str) -> bool {
    js_trim(left).to_lowercase() == js_trim(right).to_lowercase()
}

/// A header of the `save_mcp_server` input.
#[derive(Debug, Clone)]
struct HeaderInput {
    name: String,
    value: String,
}

fn unreplaced_headers(saved: &[KeyValue], input: &[HeaderInput]) -> Vec<KeyValue> {
    saved
        .iter()
        .filter(|pair| !input.iter().any(|h| same_header(&h.name, &pair.key)))
        .cloned()
        .collect()
}

fn merge_headers(saved: &[KeyValue], input: Option<&[HeaderInput]>) -> Vec<KeyValue> {
    let Some(input) = input else {
        return saved.to_vec();
    };
    let latest = input.iter().enumerate().filter(|(index, header)| {
        !input[index + 1..]
            .iter()
            .any(|h| same_header(&h.name, &header.name))
    });
    let mut out = unreplaced_headers(saved, input);
    out.extend(
        latest
            .filter(|(_, h)| !h.value.is_empty())
            .map(|(_, h)| KeyValue {
                key: h.name.clone(),
                value: h.value.clone(),
            }),
    );
    out
}

fn header_names(input: &[HeaderInput]) -> String {
    let mut names: Vec<&str> = Vec::new();
    for header in input {
        if !names.contains(&header.name.as_str()) {
            names.push(&header.name);
        }
    }
    names.join(", ")
}

/// The parsed `save_mcp_server` arguments.
struct SaveInput {
    name: String,
    transport: Option<String>,
    url: Option<String>,
    command: Option<String>,
    args: Option<Vec<String>>,
    working_directory: Option<String>,
    headers: Option<Vec<HeaderInput>>,
    enabled: Option<bool>,
}

fn server_name_schema() -> S {
    S::trimmed(1, MCP_SERVER_NAME)
}

fn save_schema() -> S {
    S::strict(vec![
        ("name", server_name_schema()),
        ("transport", S::Enum(&["stdio", "http"]).opt()),
        (
            "url",
            S::Str {
                trim: true,
                min: None,
                max: Some(MCP_URL),
                pattern: None,
            }
            .opt(),
        ),
        (
            "command",
            S::Str {
                trim: true,
                min: None,
                max: Some(MCP_COMMAND),
                pattern: None,
            }
            .opt(),
        ),
        (
            "args",
            S::Arr {
                item: Box::new(S::Str {
                    trim: false,
                    min: None,
                    max: Some(MCP_ARG_VALUE),
                    pattern: None,
                }),
                min: None,
                max: Some(MCP_ARGS),
            }
            .opt(),
        ),
        (
            "workingDirectory",
            S::Str {
                trim: false,
                min: None,
                max: Some(PATH),
                pattern: None,
            }
            .opt(),
        ),
        (
            "headers",
            S::Arr {
                item: Box::new(S::strict(vec![
                    ("name", S::trimmed(1, MCP_ENV_NAME)),
                    (
                        "value",
                        S::Str {
                            trim: false,
                            min: None,
                            max: Some(MCP_HEADER_VALUE),
                            pattern: None,
                        },
                    ),
                ])),
                min: None,
                max: Some(MCP_HEADERS),
            }
            .opt(),
        ),
        ("enabled", S::Bool.opt()),
    ])
}

fn parse_save(arguments: Option<&Value>) -> Result<SaveInput, Vec<Issue>> {
    let parsed = save_schema().safe_parse(arguments)?;
    let text = |key: &str| parsed.get(key).and_then(Value::as_str).map(str::to_string);
    Ok(SaveInput {
        name: text("name").unwrap_or_default(),
        transport: text("transport"),
        url: text("url"),
        command: text("command"),
        args: strings_from(parsed.get("args")),
        working_directory: text("workingDirectory"),
        headers: parsed.get("headers").and_then(Value::as_array).map(|list| {
            list.iter()
                .map(|h| HeaderInput {
                    name: h["name"].as_str().unwrap_or_default().to_string(),
                    value: h["value"].as_str().unwrap_or_default().to_string(),
                })
                .collect()
        }),
        enabled: parsed.get("enabled").and_then(Value::as_bool),
    })
}

/// `mergeServer(existing, input)`.
fn merge_server(existing: Option<&McpServerConfig>, input: &SaveInput) -> McpServerConfig {
    let base = existing.cloned().unwrap_or_else(|| McpServerConfig {
        id: String::new(),
        name: input.name.clone(),
        transport: if input.command.as_deref().is_some_and(|c| !c.is_empty()) {
            "stdio"
        } else {
            "http"
        }
        .into(),
        enabled: true,
        command: String::new(),
        args: vec![],
        env: vec![],
        env_passthrough: vec![],
        working_directory: String::new(),
        url: String::new(),
        headers: vec![],
    });
    let transport = input.transport.clone().unwrap_or_else(|| {
        if input.url.as_deref().is_some_and(|u| !u.is_empty()) {
            "http".into()
        } else if input.command.as_deref().is_some_and(|c| !c.is_empty()) {
            "stdio".into()
        } else {
            base.transport.clone()
        }
    });
    McpServerConfig {
        transport,
        enabled: input.enabled.unwrap_or(base.enabled),
        url: input.url.clone().unwrap_or_else(|| base.url.clone()),
        command: input
            .command
            .clone()
            .unwrap_or_else(|| base.command.clone()),
        args: input.args.clone().unwrap_or_else(|| base.args.clone()),
        working_directory: input
            .working_directory
            .clone()
            .unwrap_or_else(|| base.working_directory.clone()),
        headers: merge_headers(&base.headers, input.headers.as_deref()),
        ..base
    }
}

/// `registerHeaderSecrets(input)`: the values of secret-named headers, when every header is a `{ name, value }` of
/// strings (`headerValuesArgument`).
fn header_secret_values(arguments: Option<&Value>) -> Option<Vec<String>> {
    let headers = arguments?.as_object()?.get("headers")?.as_array()?;
    let pairs = headers
        .iter()
        .map(|h| {
            let h = h.as_object()?;
            Some((h.get("name")?.as_str()?, h.get("value")?.as_str()?))
        })
        .collect::<Option<Vec<_>>>()?;
    Some(
        pairs
            .into_iter()
            .filter(|(name, _)| is_secret_name(name))
            .map(|(_, value)| value.to_string())
            .collect(),
    )
}

/// `mcpSignInItemType({ mcpServerId })`.
pub fn mcp_sign_in_item_type(mcp_server_id: &str) -> Result<String, ToolError> {
    let ok = (1..=116).contains(&mcp_server_id.chars().count())
        && mcp_server_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if !ok {
        return Err(ToolError::failed("A valid MCP server id is required."));
    }
    Ok(format!("{MCP_SIGN_IN_ITEM_TYPE_PREFIX}{mcp_server_id}"))
}

/// The JSON of a probe's tool count and tools, `{ ...base, toolCount, tools }`.
fn with_tools(mut base: Value, outcome: &McpProbeOutcome) -> Value {
    base["toolCount"] = outcome.tool_count.clone();
    base["tools"] = outcome.tools.clone();
    base
}

/// The MCP tools (`#mcpServerTool` and `mcp-tools.ts`).
pub struct McpTools {
    host: Arc<dyn McpHost>,
}

/// The caller of an MCP server tool (`McpServerToolCall` without the tool and arguments).
struct Caller<'a> {
    agent_id: &'a str,
    turn_id: &'a str,
    /// The public thread id.
    thread_id: String,
}

impl McpTools {
    pub fn new(host: Arc<dyn McpHost>) -> Self {
        Self { host }
    }

    fn h(&self) -> &dyn McpHost {
        self.host.as_ref()
    }

    /// `asToolResult`: any failure becomes a redacted, worded failure.
    fn as_tool_result(&self, result: Result<Value, ToolError>) -> Value {
        result.unwrap_or_else(|error| {
            let message = match &error {
                ToolError::Invalid(issues) => profile_tool_error_message(issues, false),
                ToolError::Failed(m) | ToolError::Other(m) => m.clone(),
            };
            tool_failure(&self.h().redact(&message))
        })
    }

    fn awaits_sign_in(&self, config: &McpServerConfig) -> bool {
        self.h()
            .sign_ins()
            .iter()
            .any(|s| s.mcp_server_id == config.id && s.needs_sign_in == Some(true))
    }

    /// `signInNeeded(servers, config, when)`.
    fn sign_in_needed(&self, config: &McpServerConfig, when: &str, out: &mut Value) {
        match self.h().sign_in_failure(config) {
            None => out["next"] = json!(format!("{when}{SIGN_IN_NEXT}")),
            Some(failure) => {
                out["lastSignInError"] = json!(self.h().redact(&failure));
                out["next"] = json!(format!(
                    "{when}The user's last sign-in to this server failed with lastSignInError. Tell the user this reason in plain words first. {SIGN_IN_NEXT}"
                ));
            }
        }
    }

    /// `requestSignIn`: `toolStep(() => #postMcpSignInCard(agentId, threadId, turnId, config))`.
    fn request_sign_in(
        &self,
        agent_id: &str,
        thread_id: &str,
        turn_id: &str,
        config: &McpServerConfig,
    ) -> Result<(), ToolError> {
        let item_type = mcp_sign_in_item_type(&config.id)?;
        if self
            .h()
            .turn_has_card(agent_id, thread_id, turn_id, &item_type)
        {
            return Ok(());
        }
        let text = source_text_mcp_sign_in(&config.name);
        self.h().post_system_card(
            agent_id,
            thread_id,
            turn_id,
            SystemCard {
                item_type,
                text,
                event_type: "mcp.sign_in_requested".into(),
                detail: json!({ "mcpServerId": config.id }),
            },
        )
    }

    /// `findServer(servers, name)` with the agent's built-in servers.
    fn find_server(
        &self,
        name: &str,
        built_in: &[McpServerConfig],
    ) -> Result<McpServerConfig, ToolError> {
        if let Some(config) = self.h().list().into_iter().find(|c| c.name == name) {
            return Ok(config);
        }
        let key = if built_in.iter().any(|c| c.name == name) {
            "error.agent.mcpServerBuiltIn"
        } else {
            "error.agent.mcpServerUnknown"
        };
        Err(ToolError::Failed(source_text(key, &[("name", name)])))
    }

    async fn approve(
        &self,
        caller: &Caller<'_>,
        reason: String,
        cwd: Option<String>,
    ) -> Result<bool, ToolError> {
        let approval = Approval {
            agent_id: caller.agent_id.into(),
            thread_id: caller.thread_id.clone(),
            turn_id: caller.turn_id.into(),
            command: None,
            cwd,
            reason,
        };
        Ok(self
            .h()
            .await_tool_approval(approval, ApprovalOptions::default())
            .await?
            == Decision::Accept)
    }

    /// `#keysFromPerson`.
    async fn keys_from_person(&self, caller: &Caller<'_>, values: &[String]) -> bool {
        let thread_id = &caller.thread_id;
        if self.h().messaging_link_for_thread(thread_id) {
            return false;
        }
        let Some(channel_id) = self.h().channel_for_thread(thread_id) else {
            return self
                .h()
                .requested_by_person(caller.agent_id, caller.turn_id, thread_id);
        };
        for value in values {
            let token = js_trim(value)
                .split(is_js_space)
                .next_back()
                .unwrap_or(value)
                .to_string();
            if !self
                .h()
                .local_request_holds(&channel_id, caller.agent_id, caller.turn_id, &token)
                .await
            {
                return false;
            }
        }
        true
    }

    /// `report(servers, call, config, outcome, justSaved)`.
    fn report(
        &self,
        caller: &Caller<'_>,
        config: &McpServerConfig,
        outcome: &McpProbeOutcome,
        just_saved: bool,
    ) -> Result<Value, ToolError> {
        let saved = self
            .h()
            .list()
            .into_iter()
            .find(|c| c.name == config.name)
            .unwrap_or_else(|| config.clone());
        let server = describe_server(&saved, &self.h().sign_ins());
        if outcome.error.is_none() && !self.awaits_sign_in(&saved) {
            let mut out = with_tools(json!({ "status": "ready", "server": server }), outcome);
            if just_saved {
                out["appliesFrom"] = json!(APPLIES_FROM);
            }
            return Ok(tool_result(&out));
        }
        if outcome.error.is_none() || outcome.needs.as_deref() == Some("sign_in") {
            self.request_sign_in(caller.agent_id, &caller.thread_id, caller.turn_id, &saved)?;
            let mut out = json!({ "status": "needs_sign_in", "server": server });
            self.sign_in_needed(&saved, "", &mut out);
            return Ok(tool_result(&out));
        }
        let error = self
            .h()
            .redact(outcome.error.as_deref().unwrap_or_default());
        if outcome.needs.as_deref() == Some("key") {
            return Ok(tool_result(&json!({
                "status": "needs_key",
                "server": server,
                "error": error,
                "next": NEEDS_KEY_NEXT,
            })));
        }
        Ok(tool_result(
            &json!({ "status": "error", "server": server, "error": error }),
        ))
    }

    async fn run(
        &self,
        tool: &str,
        arguments: Option<&Value>,
        caller: &Caller<'_>,
    ) -> Result<Value, ToolError> {
        let built_in = agent_mcp_servers(
            self.h().built_in(),
            self.h().computer_use_enabled(caller.agent_id),
        );
        let named = |arguments: Option<&Value>| -> Result<String, ToolError> {
            let parsed = S::strict(vec![("name", server_name_schema())])
                .safe_parse(arguments)
                .map_err(ToolError::Invalid)?;
            Ok(parsed["name"].as_str().unwrap_or_default().to_string())
        };
        match tool {
            "list_mcp_servers" => {
                let sign_ins = self.h().sign_ins();
                let mut servers: Vec<Value> = self
                    .h()
                    .list()
                    .iter()
                    .map(|config| {
                        let mut entry = describe_server(config, &sign_ins);
                        entry["forYou"] = json!(self.h().allows_agent(&config.id, caller.agent_id));
                        entry
                    })
                    .collect();
                servers.extend(built_in.iter().map(describe_built_in_server));
                Ok(tool_result(&json!({ "servers": servers })))
            }
            "test_mcp_server" => {
                let name = named(arguments)?;
                let config = self.find_server(&name, &built_in)?;
                let outcome = self.h().inspect(&config, true).await?;
                let offer = if outcome.error.is_none() {
                    self.h().sign_in_offer(&config).await
                } else {
                    SignInOffer::None
                };
                match offer {
                    SignInOffer::Refused => Ok(tool_result(&with_tools_then(
                        json!({ "status": "ready", "server": describe_server(&config, &self.h().sign_ins()) }),
                        &outcome,
                        json!({
                            "error": source_text("error.backend.mcpSignInAppNeeded", &[]),
                            "next": SIGN_IN_REFUSED_NEXT,
                        }),
                    ))),
                    SignInOffer::Offered => {
                        self.request_sign_in(
                            caller.agent_id,
                            &caller.thread_id,
                            caller.turn_id,
                            &config,
                        )?;
                        Ok(tool_result(&with_tools_then(
                            json!({ "status": "ready", "server": describe_server(&config, &self.h().sign_ins()) }),
                            &outcome,
                            json!({
                                "next": format!("The server offers a sign-in, which some tools can need. When the user's request needs such a tool: {SIGN_IN_NEXT}"),
                            }),
                        )))
                    }
                    SignInOffer::None => self.report(caller, &config, &outcome, false),
                }
            }
            "save_mcp_server" => self.save(arguments, caller).await,
            "set_mcp_server_enabled" => {
                let parsed = S::strict(vec![("name", server_name_schema()), ("enabled", S::Bool)])
                    .safe_parse(arguments)
                    .map_err(ToolError::Invalid)?;
                let name = parsed["name"].as_str().unwrap_or_default();
                let enabled = parsed["enabled"].as_bool().unwrap_or(false);
                let config = self.find_server(name, &built_in)?;
                let key = if enabled {
                    "status.agent.mcpServerEnable"
                } else {
                    "status.agent.mcpServerDisable"
                };
                if !self
                    .approve(caller, source_text(key, &[("name", &config.name)]), None)
                    .await?
                {
                    return Ok(tool_failure(&source_text(
                        "error.agent.mcpServerDeclined",
                        &[],
                    )));
                }
                self.h().set_enabled(&config.id, enabled).await?;
                Ok(tool_result(
                    &json!({ "name": config.name, "enabled": enabled, "appliesFrom": APPLIES_FROM }),
                ))
            }
            "remove_mcp_server" => {
                let name = named(arguments)?;
                let config = self.find_server(&name, &built_in)?;
                let reason = source_text("status.agent.mcpServerRemove", &[("name", &config.name)]);
                if !self.approve(caller, reason, None).await? {
                    return Ok(tool_failure(&source_text(
                        "error.agent.mcpServerDeclined",
                        &[],
                    )));
                }
                self.h().remove(&config.id).await?;
                self.h().mcp_server_owners_removed(&config.id).await;
                Ok(tool_result(
                    &json!({ "name": config.name, "removed": true, "appliesFrom": APPLIES_FROM }),
                ))
            }
            _ => Err(ToolError::failed(source_text(
                "error.agent.toolRequestInvalid",
                &[],
            ))),
        }
    }

    async fn save(
        &self,
        arguments: Option<&Value>,
        caller: &Caller<'_>,
    ) -> Result<Value, ToolError> {
        if let Some(values) = header_secret_values(arguments) {
            self.h().register_secret_values(&values);
        }
        let input = parse_save(arguments).map_err(ToolError::Invalid)?;
        let existing = self.h().list().into_iter().find(|c| c.name == input.name);
        let config = normalize_mcp_config(&merge_server(existing.as_ref(), &input));
        if let Some(invalid) = mcp_config_error(&config) {
            return Ok(tool_failure(&invalid));
        }
        let headers = input.headers.clone().unwrap_or_default();
        if !headers.is_empty() && !config.is_http() {
            return Ok(tool_failure(&source_text(
                "error.agent.mcpServerHeadersNeedHttp",
                &[("name", &config.name)],
            )));
        }
        let given_keys: Vec<String> = headers
            .iter()
            .filter(|h| !h.value.is_empty())
            .map(|h| h.value.clone())
            .collect();
        if !given_keys.is_empty() && !self.keys_from_person(caller, &given_keys).await {
            return Ok(tool_failure(&source_text(
                "error.agent.mcpServerHeadersNeedPerson",
                &[("name", &config.name)],
            )));
        }
        if let Some(existing) = &existing {
            let kept = McpServerConfig {
                headers: unreplaced_headers(&existing.headers, &headers),
                ..existing.clone()
            };
            if holds_keys(&kept) && server_moves(existing, &config) {
                return Ok(tool_failure(&source_text(
                    "error.agent.mcpServerKeysMove",
                    &[("name", &existing.name)],
                )));
            }
        }
        let key = if existing.is_some() {
            "status.agent.mcpServerChange"
        } else {
            "status.agent.mcpServerAdd"
        };
        let change = source_text(
            key,
            &[("name", &config.name), ("target", &server_target(&config))],
        );
        let reason = self.h().redact(&if headers.is_empty() {
            change
        } else {
            format!(
                "{change} {}",
                source_text(
                    "status.agent.mcpServerHeaders",
                    &[("names", &header_names(&headers))]
                )
            )
        });
        let cwd = (config.is_stdio() && !config.working_directory.is_empty())
            .then(|| config.working_directory.clone());
        if !self.approve(caller, reason, cwd).await? {
            return Ok(tool_failure(&source_text(
                "error.agent.mcpServerDeclined",
                &[],
            )));
        }
        if !config.enabled {
            self.save_config(caller, &config).await?;
            let saved = self
                .h()
                .list()
                .into_iter()
                .find(|c| c.name == config.name)
                .unwrap_or_else(|| config.clone());
            return Ok(tool_result(&json!({
                "status": "disabled",
                "server": describe_server(&saved, &self.h().sign_ins()),
                "appliesFrom": APPLIES_FROM,
            })));
        }
        let outcome = self.h().inspect(&config, false).await?;
        if let (Some(error), None) = (&outcome.error, &outcome.needs) {
            let text = self.h().redact(&source_text(
                "error.agent.mcpServerNotSaved",
                &[("error", error)],
            ));
            return Ok(tool_failure(&redact_mcp_secrets(self.h(), &text, &config)));
        }
        self.save_config(caller, &config).await?;
        self.report(caller, &config, &outcome, true)
    }

    async fn save_config(
        &self,
        caller: &Caller<'_>,
        config: &McpServerConfig,
    ) -> Result<(), ToolError> {
        let before: HashSet<String> = self.h().list().into_iter().map(|c| c.id).collect();
        self.h().save(config).await?;
        let added = self
            .h()
            .list()
            .into_iter()
            .find(|c| !before.contains(&c.id) && c.name == config.name);
        if let Some(added) = added {
            self.h()
                .record_mcp_server_adder(caller.agent_id, caller.turn_id, &added)
                .await;
        }
        Ok(())
    }

    /// `marketplaceAppStatus(servers, app, requestSignIn)` for `suggest_marketplace_app`: the status of an installed
    /// Marketplace app server.
    pub async fn marketplace_app_status(
        &self,
        caller_agent_id: &str,
        caller_thread_id: &str,
        turn_id: &str,
        config: &McpServerConfig,
        setup_steps: &[String],
    ) -> Value {
        let caller = Caller {
            agent_id: caller_agent_id,
            turn_id,
            thread_id: caller_thread_id.to_string(),
        };
        let result = async {
            let server = describe_server(config, &self.h().sign_ins());
            if !config.enabled {
                return Ok(tool_result(&json!({
                    "status": "disabled",
                    "server": server,
                    "next": "The app is installed and turned off. Tell the user to turn it on in Marketplace, Apps, or call codebot.set_mcp_server_enabled when the user asks.",
                })));
            }
            let outcome = self.h().inspect(config, false).await?;
            if outcome.error.is_none() && !self.awaits_sign_in(config) {
                return Ok(tool_result(&with_tools_then(
                    json!({ "status": "ready", "server": server }),
                    &outcome,
                    json!({ "next": "The app answers. Use these tools when your tool search finds them. Otherwise they reach you from your next turn: ask the user to send the request again." }),
                )));
            }
            if let (Some(error), None) = (&outcome.error, &outcome.needs)
                && !setup_steps.is_empty()
            {
                return Ok(tool_result(&json!({
                    "status": "not_running",
                    "server": server,
                    "error": self.h().redact(error),
                    "setupSteps": setup_steps,
                    "next": "Give the user these steps, end your turn, and call codebot.test_mcp_server when the user says it is done.",
                })));
            }
            self.report(&caller, config, &outcome, false)
        }
        .await;
        self.as_tool_result(result)
    }

    /// `#searchSignIns(agentId, params)`: the servers named by a `tool_search` that need a sign-in (a card is posted for
    /// each). Empty for any other tool, without servers, or when a probe fails.
    pub async fn search_sign_ins(&self, agent_id: &str, call: &ToolCall) -> Vec<Value> {
        if !self.h().has_servers() || call.tool != "tool_search" {
            return vec![];
        }
        let configs = self.h().list();
        let names: Vec<String> = configs.iter().map(|c| c.name.clone()).collect();
        let params = json!({ "tool": call.tool, "arguments": call.arguments.clone().unwrap_or(Value::Null) });
        let named: HashSet<String> = crate::tool_catalog::names_in_search(&params, &names)
            .into_iter()
            .collect();
        if named.is_empty() {
            return vec![];
        }
        let thread_id = self.h().public_thread_id(agent_id, &call.thread_id);
        let sign_ins = self.h().sign_ins();
        let signed_in: HashSet<&str> = sign_ins
            .iter()
            .filter(|s| s.signed_in)
            .map(|s| s.mcp_server_id.as_str())
            .collect();
        let candidates: Vec<&McpServerConfig> = configs
            .iter()
            .filter(|c| {
                named.contains(&c.name)
                    && c.enabled
                    && c.is_http()
                    && !signed_in.contains(c.id.as_str())
            })
            .collect();
        let probes = join_all(
            candidates
                .iter()
                .map(|config| self.h().inspect(config, false))
                .collect(),
        )
        .await;
        let mut found = Vec::new();
        for (config, outcome) in candidates.into_iter().zip(probes) {
            let Ok(outcome) = outcome else {
                return vec![];
            };
            if outcome.needs.as_deref() != Some("sign_in")
                && !(outcome.error.is_none() && self.awaits_sign_in(config))
            {
                continue;
            }
            if self
                .request_sign_in(agent_id, &thread_id, &call.turn_id, config)
                .is_err()
            {
                return vec![];
            }
            let mut entry =
                json!({ "status": "needs_sign_in", "server": describe_server(config, &sign_ins) });
            self.sign_in_needed(
                config,
                "When the user's request needs this server: ",
                &mut entry,
            );
            found.push(entry);
        }
        found
    }

    /// `#userMcpTool`: a `tool_call` that names a tool of one of the agent's MCP servers, for a provider that reaches
    /// them only through CodeBot. `None` when the call names no such tool (the caller answers with its own failure);
    /// otherwise the answer, or [`super::NetOutcome::Cancelled`] when the provider stopped waiting.
    pub async fn user_mcp_tool(
        &self,
        call: &ToolCall,
        agent_id: Option<&str>,
        cancel: &CancellationToken,
    ) -> Option<super::NetOutcome> {
        let agent_id = agent_id?;
        if !self.h().has_servers() {
            return None;
        }
        let params = json!({ "tool": call.tool, "arguments": call.arguments.clone().unwrap_or(Value::Null) });
        let deferred = crate::tool_catalog::deferred_call(&params);
        let name = deferred.get("name")?.as_str()?;
        let arguments = deferred.get("arguments").cloned().unwrap_or(Value::Null);
        let (config, tool) = find_agent_mcp_tool(&self.h().for_agent(agent_id), name)?;
        let computer_use = config.id == COMPUTER_USE_MCP_SERVER_ID;
        if computer_use && self.h().relays_mcp_server(&call.thread_id, &config) != Some(true) {
            return None;
        }
        let approval = Approval {
            agent_id: agent_id.into(),
            thread_id: self.h().public_thread_id(agent_id, &call.thread_id),
            turn_id: call.turn_id.clone(),
            command: None,
            cwd: None,
            reason: source_text(
                "status.agent.mcpToolCall",
                &[("tool", &tool), ("name", &config.name)],
            ),
        };
        let decision = self
            .h()
            .await_tool_approval(approval, ApprovalOptions::default())
            .await
            .unwrap_or(Decision::Cancel);
        if decision != Decision::Accept {
            if cancel.is_cancelled() {
                return Some(super::NetOutcome::Cancelled);
            }
            return Some(super::NetOutcome::Answer(tool_failure(&source_text(
                "error.agent.mcpToolDeclined",
                &[],
            ))));
        }
        let run = async {
            match self
                .h()
                .call_relayed_mcp_tool(&call.thread_id, &config, &tool, &arguments)
                .await?
            {
                Some(answer) => Ok(answer),
                None if computer_use => Ok(McpCallAnswer::Error(source_text(
                    "error.backend.mcpServerStoppedDuringCall",
                    &[],
                ))),
                None => self.h().call_tool(&config, &tool, &arguments).await,
            }
        };
        let outcome = tokio::select! {
            biased;
            () = cancel.cancelled() => return Some(super::NetOutcome::Cancelled),
            outcome = run => outcome,
        };
        if cancel.is_cancelled() {
            return Some(super::NetOutcome::Cancelled);
        }
        Some(super::NetOutcome::Answer(match outcome {
            Err(error) => {
                let message = match &error {
                    ToolError::Invalid(issues) => profile_tool_error_message(issues, false),
                    ToolError::Failed(m) | ToolError::Other(m) => m.clone(),
                };
                tool_failure(&self.h().redact(&message))
            }
            Ok(McpCallAnswer::Error(error)) => tool_failure(&self.h().redact(&error)),
            Ok(McpCallAnswer::Result(result)) => mcp_tool_call_response(&result),
        }))
    }
}

fn source_text_mcp_sign_in(name: &str) -> String {
    source_text("status.agent.mcpSignInRequested", &[("name", name)])
}

/// `{ ...base, toolCount, tools, ...after }`.
fn with_tools_then(base: Value, outcome: &McpProbeOutcome, after: Value) -> Value {
    let mut out = with_tools(base, outcome);
    if let (Some(out), Value::Object(after)) = (out.as_object_mut(), after) {
        out.extend(after);
    }
    out
}

/// Poll every future until all are done; the results keep the order of the input (`Effect.forEach` with unbounded
/// concurrency).
pub(crate) async fn join_all<'a, T>(futures: Vec<BoxFuture<'a, T>>) -> Vec<T> {
    let mut slots: Vec<(Option<BoxFuture<'a, T>>, Option<T>)> =
        futures.into_iter().map(|f| (Some(f), None)).collect();
    std::future::poll_fn(|cx| {
        let mut pending = false;
        for (future, out) in &mut slots {
            if let Some(f) = future {
                match f.as_mut().poll(cx) {
                    std::task::Poll::Ready(value) => {
                        *out = Some(value);
                        *future = None;
                    }
                    std::task::Poll::Pending => pending = true,
                }
            }
        }
        if pending {
            std::task::Poll::Pending
        } else {
            std::task::Poll::Ready(())
        }
    })
    .await;
    slots.into_iter().filter_map(|(_, out)| out).collect()
}

impl NetHandler for McpTools {
    fn tools(&self) -> Vec<&'static str> {
        MCP_SERVER_TOOLS.to_vec()
    }

    fn route(&self, _tool: &str) -> Route {
        Route::Direct
    }

    fn handle<'a>(&'a self, ctx: NetCtx<'a>) -> BoxFuture<'a, HandlerResult> {
        Box::pin(async move {
            let call = ctx.call;
            let Some(agent_id) = ctx
                .sender
                .filter(|_| self.h().has_servers() && is_mcp_server_tool(&call.tool))
            else {
                return Ok(Some(tool_failure(&source_text(
                    "error.agent.toolRequestInvalid",
                    &[],
                ))));
            };
            let caller = Caller {
                agent_id,
                turn_id: &call.turn_id,
                thread_id: self.h().public_thread_id(agent_id, &call.thread_id),
            };
            let result = self.run(&call.tool, call.arguments.as_ref(), &caller).await;
            Ok(Some(self.as_tool_result(result)))
        })
    }
}

// ---------------------------------------------------------------- mcpToolCallResponse

/// `mcpToolCallResponse(answer)`: the content of a `CallToolResult` as tool content (text as text, images as images,
/// any other block as its JSON); an answer that is not a valid `CallToolResult` is given as its JSON.
pub fn mcp_tool_call_response(answer: &Value) -> Value {
    let Some((content, structured, is_error)) = call_tool_result(answer) else {
        return json!({ "success": true, "contentItems": [{ "type": "inputText", "text": json_text(answer) }] });
    };
    let mut items: Vec<Value> = content
        .iter()
        .map(|item| match item.get("type").and_then(Value::as_str) {
            Some("text") => json!({ "type": "inputText", "text": item["text"] }),
            Some("image") => json!({
                "type": "inputImage",
                "imageUrl": format!(
                    "data:{};base64,{}",
                    item["mimeType"].as_str().unwrap_or_default(),
                    item["data"].as_str().unwrap_or_default()
                ),
            }),
            _ => json!({ "type": "inputText", "text": json_text(item) }),
        })
        .collect();
    if items.is_empty() {
        let structured = structured.unwrap_or_else(|| Value::Object(Map::new()));
        items.push(json!({ "type": "inputText", "text": json_text(&structured) }));
    }
    json!({ "success": !is_error, "contentItems": items })
}

/// `CallToolResultSchema.safeParse(answer)` of MCP SDK 1.32.1: the parsed content blocks (unknown keys dropped, keys in
/// schema order), the structured content, and `isError`.
fn call_tool_result(answer: &Value) -> Option<(Vec<Value>, Option<Value>, bool)> {
    let object = answer.as_object()?;
    if let Some(meta) = object.get("_meta") {
        request_meta(meta)?;
    }
    let content = match object.get("content") {
        None => vec![],
        Some(list) => list
            .as_array()?
            .iter()
            .map(content_block)
            .collect::<Option<Vec<_>>>()?,
    };
    let structured = match object.get("structuredContent") {
        None => None,
        Some(value) => Some(record(value)?.clone()),
    };
    let is_error = match object.get("isError") {
        None => false,
        Some(value) => value.as_bool()?,
    };
    Some((content, structured, is_error))
}

fn record(value: &Value) -> Option<&Value> {
    value.is_object().then_some(value)
}

/// `RequestMetaSchema` (loose): `progressToken` a string or an integer, the related task `{ taskId: string }`.
fn request_meta(value: &Value) -> Option<()> {
    let object = value.as_object()?;
    if let Some(token) = object.get("progressToken") {
        let ok = token.is_string() || token.as_f64().is_some_and(|n| n.fract() == 0.0);
        ok.then_some(())?;
    }
    if let Some(task) = object.get("io.modelcontextprotocol/related-task") {
        task.as_object()?.get("taskId")?.as_str()?;
    }
    Some(())
}

/// A field of a strict-less zod object: `(key, parser)`; the parser gets the value and gives the parsed value.
type Field = (&'static str, bool, fn(&Value) -> Option<Value>);

fn string(value: &Value) -> Option<Value> {
    value.is_string().then(|| value.clone())
}

fn number(value: &Value) -> Option<Value> {
    value.is_number().then(|| value.clone())
}

fn any_record(value: &Value) -> Option<Value> {
    record(value).cloned()
}

fn base64(value: &Value) -> Option<Value> {
    atob_ok(value.as_str()?).then(|| value.clone())
}

/// Whether `atob` accepts the text (the forgiving-base64 decode of the HTML standard).
fn atob_ok(text: &str) -> bool {
    let data: Vec<u8> = text
        .bytes()
        .filter(|b| !matches!(b, b'\t' | b'\n' | 0x0c | b'\r' | b' '))
        .collect();
    if !text.is_ascii() {
        return false;
    }
    let mut data = data.as_slice();
    if data.len().is_multiple_of(4) {
        if data.ends_with(b"==") {
            data = &data[..data.len() - 2];
        } else if data.ends_with(b"=") {
            data = &data[..data.len() - 1];
        }
    }
    data.len() % 4 != 1
        && data
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'+' || *b == b'/')
}

fn annotations(value: &Value) -> Option<Value> {
    object(
        value,
        &[
            ("audience", false, |v| {
                let list = v.as_array()?;
                list.iter()
                    .all(|r| matches!(r.as_str(), Some("user" | "assistant")))
                    .then(|| v.clone())
            }),
            ("priority", false, |v| {
                let n = v.as_f64()?;
                (0.0..=1.0).contains(&n).then(|| v.clone())
            }),
            ("lastModified", false, |v| {
                validate::is_iso_datetime_offset(v.as_str()?).then(|| v.clone())
            }),
        ],
    )
}

fn icon(value: &Value) -> Option<Value> {
    object(
        value,
        &[
            ("src", true, string),
            ("mimeType", false, string),
            ("sizes", false, |v| {
                v.as_array()?
                    .iter()
                    .all(Value::is_string)
                    .then(|| v.clone())
            }),
            ("theme", false, |v| {
                matches!(v.as_str(), Some("light" | "dark")).then(|| v.clone())
            }),
        ],
    )
}

fn icons(value: &Value) -> Option<Value> {
    Some(Value::Array(
        value
            .as_array()?
            .iter()
            .map(icon)
            .collect::<Option<Vec<_>>>()?,
    ))
}

/// A zod object (unknown keys dropped): the fields present, in shape order.
fn object(value: &Value, fields: &[Field]) -> Option<Value> {
    let input = value.as_object()?;
    let mut out = Map::new();
    for (key, required, parse) in fields {
        match input.get(*key) {
            None if *required => return None,
            None => {}
            Some(v) => {
                out.insert((*key).to_string(), parse(v)?);
            }
        }
    }
    Some(Value::Object(out))
}

/// One `ContentBlockSchema` (the first option of the union that accepts it).
fn content_block(value: &Value) -> Option<Value> {
    let kind = value.get("type").and_then(Value::as_str)?;
    let typed = |fields: &[Field]| {
        let mut out = object(value, fields)?;
        // `type` is the first member of these shapes except the resource link, where `extend` puts it last
        let mut ordered = Map::new();
        ordered.insert("type".into(), json!(kind));
        ordered.extend(out.as_object_mut()?.clone());
        Some(Value::Object(ordered))
    };
    match kind {
        "text" => typed(&[
            ("text", true, string),
            ("annotations", false, annotations),
            ("_meta", false, any_record),
        ]),
        "image" | "audio" => typed(&[
            ("data", true, base64),
            ("mimeType", true, string),
            ("annotations", false, annotations),
            ("_meta", false, any_record),
        ]),
        "resource_link" => {
            let mut out = object(
                value,
                &[
                    ("name", true, string),
                    ("title", false, string),
                    ("icons", false, icons),
                    ("uri", true, string),
                    ("description", false, string),
                    ("mimeType", false, string),
                    ("size", false, number),
                    ("annotations", false, annotations),
                    ("_meta", false, any_record),
                ],
            )?;
            out.as_object_mut()?
                .insert("type".into(), json!("resource_link"));
            Some(out)
        }
        "resource" => typed(&[
            ("resource", true, |v| {
                let base: [Field; 3] = [
                    ("uri", true, string),
                    ("mimeType", false, string),
                    ("_meta", false, any_record),
                ];
                let mut text_fields = base.to_vec();
                text_fields.push(("text", true, string));
                if let Some(parsed) = object(v, &text_fields) {
                    return Some(parsed);
                }
                let mut blob_fields = base.to_vec();
                blob_fields.push(("blob", true, base64));
                object(v, &blob_fields)
            }),
            ("annotations", false, annotations),
            ("_meta", false, any_record),
        ]),
        _ => None,
    }
}

#[cfg(test)]
mod reserved_name_tests {
    use super::is_reserved_mcp_server_name;

    #[test]
    fn a_name_that_the_provider_sees_as_an_own_server_is_reserved() {
        for name in ["codebot", " CodeBot ", "codebot_browser", "codebot: files", "codebot__y"] {
            assert!(is_reserved_mcp_server_name(name), "{name}");
        }
        for name in ["codebots", "my codebot", "files"] {
            assert!(!is_reserved_mcp_server_name(name), "{name}");
        }
    }
}
