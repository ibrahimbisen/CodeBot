//! The checks of the answers of another server (`packages/contracts`: `ipc-provider-admin.ts`, `ipc-agent-status.ts`,
//! `ipc-custom-providers.ts`, `ipc-mcp-servers.ts`, `team-protocol/*`, and `src/main/remote-agent-decoding.ts`). Each
//! decoder gives the value that the TypeScript decoder returns (a copy with its keys in the TypeScript order, or the
//! value itself for a guard), or an error text; a refused answer fails as `RemoteServers::request_decoded` makes it
//! fail (`error.remote.unsafeData`).
use crate::custom::{is_context_window, is_header_name, is_inputs, is_max_output, is_model_efforts, is_provider_id};
use crate::handlers::{MAX_PROVIDER_ACCOUNTS, is_provider_account_id};
use crate::providers::is_agent_provider;
use serde_json::{Map, Value, json};
use std::collections::HashMap;

type Decoded = Result<Value, String>;

const IDENTIFIER: usize = 128;
const EMAIL: usize = 254;
const MESSAGE_TEXT: usize = 100_000;
const MODEL_NAME: usize = 160;
const AGENT_DESCRIPTION: usize = 2_000;
const SERVICE_TIER: usize = 64;
const AGENT_NAME: usize = 80;
const SIGN_IN_RELAY_ADDRESS: usize = 8_192;
const MCP_URL: usize = 2_048;
const MCP_CLIENT_ID: usize = 1_024;
const MCP_TOOL_COUNT: f64 = 10_000.0;
const MCP_ERROR_TEXT: usize = 2_000;
/// `PROVIDER_HOST_SIGN_IN_ERROR_LIMIT`.
pub const PROVIDER_HOST_SIGN_IN_ERROR_LIMIT: usize = 2_000;
/// `PROVIDER_ACCOUNTS_MESSAGE_LIMIT`.
const PROVIDER_ACCOUNTS_MESSAGE_LIMIT: usize = 2_000;
const PROVIDER_ACCOUNT_LABEL_MAX_LENGTH: usize = 60;
const MAX_USAGE_GROUPS: usize = 16;
const AGENT_PROVIDER_LIMIT: usize = 64;
const PROVIDER_MODEL_SOURCE_NAME_LIMIT: usize = 80;
const CUSTOM_PROVIDER_BASE_URL: usize = 2_048;
const CUSTOM_PROVIDER_MODELS: usize = 64;
const CUSTOM_PROVIDER_HEADERS: usize = 32;

const AGENT_PHASES: [&str; 6] = ["idle", "starting", "ready", "restarting", "blocked", "stopped"];
const CAPABILITY_STATES: [&str; 3] = ["ready", "setup-required", "unavailable"];
const REASONING_EFFORTS: [&str; 8] = ["none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra"];
const MODEL_LISTINGS: [&str; 3] = ["new", "older", "kept"];
const USAGE_RESET_OUTCOMES: [&str; 4] = ["reset", "nothingToReset", "noCredit", "alreadyRedeemed"];
const CUSTOM_PROVIDER_RESTARTS: [&str; 3] = ["restarted", "skipped-busy", "not-running"];
const HARNESSES: [&str; 2] = ["opencode", "pi"];
const RUNTIME_PHASES: [&str; 5] = ["not-downloaded", "downloading", "finishing", "ready", "download-error"];
const LATER_RUNTIMES: [&str; 9] = ["antigravity", "cursor", "cline", "kimi", "devin", "copilot", "mistral", "pi", "muse"];

fn js_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn record(value: Option<&Value>) -> Option<&Map<String, Value>> {
    value.and_then(Value::as_object)
}

/// `isBoundedString(value, max)`.
fn bounded(value: Option<&Value>, max: usize) -> bool {
    value.and_then(Value::as_str).is_some_and(|text| js_len(text) <= max)
}

/// `isNullableBoundedString(value, max)`.
fn nullable_bounded(value: Option<&Value>, max: usize) -> bool {
    matches!(value, Some(Value::Null)) || bounded(value, max)
}

/// `value === undefined || check(value)`.
fn optional(value: Option<&Value>, check: impl FnOnce(&Value) -> bool) -> bool {
    value.is_none_or(check)
}

fn one_of(values: &[&str], value: Option<&Value>) -> bool {
    value.and_then(Value::as_str).is_some_and(|text| values.contains(&text))
}

fn is_number(value: Option<&Value>) -> bool {
    value.is_some_and(Value::is_number)
}

fn is_integer(value: &Value) -> bool {
    value.as_f64().is_some_and(|number| number.fract() == 0.0)
}

fn is_bool(value: Option<&Value>) -> bool {
    value.is_some_and(Value::is_boolean)
}

/// `new URL(value).protocol === "https:"`.
fn is_https_url(value: Option<&Value>) -> bool {
    value.and_then(Value::as_str).and_then(|text| url::Url::parse(text).ok()).is_some_and(|url| url.scheme() == "https")
}

fn account_id(value: Option<&Value>) -> bool {
    value.is_some_and(is_provider_account_id)
}

/// `acceptEmpty`.
pub fn accept_empty(_: &Value) -> Decoded {
    Ok(Value::Null)
}

/// `decodeProviderCodeLoginStart`.
pub fn decode_provider_code_login_start(value: &Value) -> Decoded {
    let invalid = || "Invalid code login.".to_owned();
    let start = value.as_object().ok_or_else(invalid)?;
    if start.get("kind") == Some(&json!("connected")) {
        return Ok(json!({ "kind": "connected" }));
    }
    if !is_https_url(start.get("verificationUrl")) || !is_number(start.get("expiresAt")) {
        return Err(invalid());
    }
    let kind = start.get("kind").and_then(Value::as_str);
    if matches!(kind, Some("paste" | "link")) {
        return Ok(json!({ "kind": kind, "verificationUrl": start["verificationUrl"], "expiresAt": start["expiresAt"] }));
    }
    let complete = start.get("verificationUrlComplete");
    if kind != Some("code") || !start.get("userCode").is_some_and(Value::is_string) || !optional(complete, |url| is_https_url(Some(url))) {
        return Err(invalid());
    }
    let mut out = Map::new();
    out.insert("kind".into(), json!("code"));
    out.insert("userCode".into(), start["userCode"].clone());
    out.insert("verificationUrl".into(), start["verificationUrl"].clone());
    if let Some(complete) = complete {
        out.insert("verificationUrlComplete".into(), complete.clone());
    }
    out.insert("expiresAt".into(), start["expiresAt"].clone());
    Ok(Value::Object(out))
}

/// `decodeProviderAccountCodeLoginStart`.
pub fn decode_provider_account_code_login_start(value: &Value) -> Decoded {
    let start = value.as_object().filter(|start| account_id(start.get("accountId"))).ok_or("Invalid code login.")?;
    Ok(json!({ "accountId": start["accountId"], "start": decode_provider_code_login_start(start.get("start").unwrap_or(&Value::Null))? }))
}

/// `decodeProviderAccountCodeLoginStatus`.
pub fn decode_provider_account_code_login_status(value: &Value) -> Decoded {
    let invalid = || "Invalid sign-in response.".to_owned();
    let status = value.as_object().ok_or_else(invalid)?;
    if status.get("result") == Some(&Value::Null) {
        return Ok(json!({ "result": null }));
    }
    let result = record(status.get("result")).filter(|result| nullable_bounded(result.get("error"), PROVIDER_ACCOUNTS_MESSAGE_LIMIT));
    let result = result.ok_or_else(invalid)?;
    Ok(json!({ "result": { "error": result["error"] } }))
}

/// `decodeProviderHostSignInStatus`.
pub fn decode_provider_host_sign_in_status(value: &Value) -> Decoded {
    let invalid = || "Invalid sign-in response.".to_owned();
    let status = value.as_object().ok_or_else(invalid)?;
    let tab = status.get("tabId");
    if tab != Some(&Value::Null) && !bounded(tab, IDENTIFIER) {
        return Err(invalid());
    }
    let tab = tab.cloned().unwrap_or(Value::Null);
    if status.get("result") == Some(&Value::Null) {
        return Ok(json!({ "tabId": tab, "result": null }));
    }
    let result = record(status.get("result")).filter(|result| nullable_bounded(result.get("error"), PROVIDER_HOST_SIGN_IN_ERROR_LIMIT));
    let result = result.ok_or_else(invalid)?;
    Ok(json!({ "tabId": tab, "result": { "error": result["error"] } }))
}

/// `isAgentModelOption`.
pub fn is_agent_model_option(value: &Value) -> bool {
    let Some(option) = value.as_object() else { return false };
    option.get("provider").and_then(Value::as_str).is_some_and(is_agent_provider) && has_model_option_fields(option)
}

fn has_model_option_fields(option: &Map<String, Value>) -> bool {
    option.get("id").and_then(Value::as_str).is_some_and(crate::custom::is_agent_model)
        && bounded(option.get("name"), MODEL_NAME)
        && bounded(option.get("description"), AGENT_DESCRIPTION)
        && one_of(&REASONING_EFFORTS, option.get("defaultReasoningEffort"))
        && option
            .get("supportedReasoningEfforts")
            .and_then(Value::as_array)
            .is_some_and(|efforts| efforts.iter().all(|effort| one_of(&REASONING_EFFORTS, Some(effort))))
        && optional(option.get("reasoningEffortConfigurable"), Value::is_boolean)
        && optional(option.get("fastServiceTier"), |tier| bounded(Some(tier), SERVICE_TIER))
        && optional(option.get("ultrafastServiceTier"), |tier| bounded(Some(tier), SERVICE_TIER))
        && optional(option.get("listing"), |listing| one_of(&MODEL_LISTINGS, Some(listing)))
        && optional(option.get("steersTurns"), Value::is_boolean)
}

/// `isProviderAccountStatus`.
pub fn is_provider_account_status(value: &Value) -> bool {
    let Some(account) = value.as_object() else { return false };
    account_id(account.get("id"))
        && nullable_bounded(account.get("label"), PROVIDER_ACCOUNT_LABEL_MAX_LENGTH)
        && nullable_bounded(account.get("email"), EMAIL)
        && bounded(account.get("state"), IDENTIFIER)
        && nullable_bounded(account.get("message"), MESSAGE_TEXT)
        && optional(account.get("models"), |models| {
            models.as_array().is_some_and(|models| models.iter().all(is_agent_model_option))
        })
}

/// `isProviderAccountPool`.
pub fn is_provider_account_pool(value: &Value) -> bool {
    let Some(pool) = value.as_object() else { return false };
    pool.get("leftOut").and_then(Value::as_array).is_some_and(|left| {
        left.len() <= MAX_PROVIDER_ACCOUNTS && left.iter().all(is_provider_account_id)
    }) && (pool.get("inUse") == Some(&Value::Null) || account_id(pool.get("inUse")))
        && ["order", "payPerUse"].into_iter().all(|key| {
            optional(pool.get(key), |ids| {
                ids.as_array().is_some_and(|ids| ids.len() <= MAX_PROVIDER_ACCOUNTS && ids.iter().all(is_provider_account_id))
            })
        })
        && optional(pool.get("ask"), Value::is_boolean)
}

/// `isProviderModelSource`.
fn is_provider_model_source(value: &Value) -> bool {
    let Some(source) = value.as_object() else { return false };
    if source.get("kind") == Some(&json!("catalog")) {
        return true;
    }
    source.get("kind") == Some(&json!("provider"))
        && bounded(source.get("name"), PROVIDER_MODEL_SOURCE_NAME_LIMIT)
        && !crate::versions::js_trim(source["name"].as_str().unwrap_or_default()).is_empty()
}

/// `isAgentProviderStatus`.
fn is_agent_provider_status(value: &Value) -> bool {
    let Some(row) = value.as_object() else { return false };
    let flag = |name: &str| optional(row.get(name), Value::is_boolean);
    bounded(row.get("id"), IDENTIFIER)
        && bounded(row.get("state"), IDENTIFIER)
        && optional(row.get("displayName"), |name| bounded(Some(name), 80))
        && nullable_bounded(row.get("version"), 160)
        && nullable_bounded(row.get("message"), MESSAGE_TEXT)
        && optional(row.get("email"), |email| nullable_bounded(Some(email), EMAIL))
        && optional(row.get("connectionState"), |state| bounded(Some(state), IDENTIFIER))
        && flag("signInPending")
        && optional(row.get("checkError"), |error| nullable_bounded(Some(error), MESSAGE_TEXT))
        && optional(row.get("cliSource"), |source| bounded(Some(source), IDENTIFIER))
        && flag("cliIncomplete")
        && optional(row.get("otherCliVersion"), |version| bounded(Some(version), 160))
        && flag("off")
        && flag("restartPending")
        && flag("endpointsPending")
        && flag("apiKeyInUse")
        && optional(row.get("lastError"), |error| nullable_bounded(Some(error), MESSAGE_TEXT))
        && optional(row.get("lastErrorAt"), Value::is_number)
        && optional(row.get("accounts"), |accounts| {
            accounts
                .as_array()
                .is_some_and(|accounts| accounts.len() <= MAX_PROVIDER_ACCOUNTS && accounts.iter().all(is_provider_account_status))
        })
        && optional(row.get("accountPool"), is_provider_account_pool)
        && optional(row.get("accountUse"), is_provider_account_use)
        && optional(row.get("liveVoiceAccount"), is_provider_account_id)
        && optional(row.get("modelSource"), is_provider_model_source)
}

/// `isAgentStatus`.
pub fn is_agent_status(value: &Value) -> bool {
    let Some(status) = value.as_object() else { return false };
    let (Some(auth), Some(capabilities)) = (record(status.get("auth")), record(status.get("capabilities"))) else {
        return false;
    };
    one_of(&AGENT_PHASES, status.get("phase"))
        && nullable_bounded(status.get("cliVersion"), 160)
        && bounded(auth.get("kind"), IDENTIFIER)
        && one_of(&CAPABILITY_STATES, capabilities.get("chat"))
        && one_of(&CAPABILITY_STATES, capabilities.get("browser"))
        && one_of(&CAPABILITY_STATES, capabilities.get("computerUse"))
        && optional(status.get("providers"), |rows| rows.as_array().is_some_and(|rows| rows.iter().all(is_agent_provider_status)))
        && nullable_bounded(status.get("message"), MESSAGE_TEXT)
        && status.get("fullAccess") == Some(&Value::Bool(true))
}

/// `decodeAgentStatusFromHost`.
pub fn decode_agent_status_from_host(value: &Value) -> Decoded {
    if is_agent_status(value) { Ok(value.clone()) } else { Err("Invalid remote agent status.".into()) }
}

/// `decodeProviderModelSources`.
pub fn decode_provider_model_sources(value: &Value) -> Decoded {
    let sources = record(Some(value))
        .and_then(|list| list.get("sources"))
        .and_then(Value::as_array)
        .filter(|sources| {
            sources.len() <= AGENT_PROVIDER_LIMIT
                && sources.iter().all(|entry| {
                    entry.as_object().is_some_and(|entry| {
                        bounded(entry.get("provider"), IDENTIFIER) && entry.get("source").is_some_and(is_provider_model_source)
                    })
                })
        })
        .ok_or("Invalid model source list.")?;
    Ok(Value::Array(
        sources
            .iter()
            .map(|entry| {
                let source = &entry["source"];
                let source = if source["kind"] == "provider" {
                    json!({ "kind": "provider", "name": source["name"] })
                } else {
                    json!({ "kind": "catalog" })
                };
                json!({ "provider": entry["provider"], "source": source })
            })
            .collect(),
    ))
}

/// `withModelSources(status, sources)`.
pub fn with_model_sources(status: Value, sources: &[Value]) -> Value {
    let Some(rows) = status.get("providers").and_then(Value::as_array) else { return status };
    if sources.is_empty() {
        return status;
    }
    let mut by_provider: HashMap<&str, &Value> = HashMap::new();
    for entry in sources {
        if let Some(provider) = entry.get("provider").and_then(Value::as_str) {
            by_provider.insert(provider, &entry["source"]);
        }
    }
    let rows: Vec<Value> = rows
        .iter()
        .map(|row| match row.get("id").and_then(Value::as_str).and_then(|id| by_provider.get(id)) {
            Some(source) => {
                let mut row = row.clone();
                if let Value::Object(fields) = &mut row {
                    fields.insert("modelSource".into(), (*source).clone());
                }
                row
            }
            None => row.clone(),
        })
        .collect();
    let mut status = status;
    if let Value::Object(fields) = &mut status {
        fields.insert("providers".into(), Value::Array(rows));
    }
    status
}

/// `decodeHostProviderAccounts`.
pub fn decode_host_provider_accounts(value: &Value) -> Decoded {
    let invalid = || "Invalid provider accounts.".to_owned();
    let list = value.as_object().ok_or_else(invalid)?;
    let (Some(rows), Some(agents)) = (list.get("providers").and_then(Value::as_array), list.get("agents").and_then(Value::as_array)) else {
        return Err(invalid());
    };
    let mut providers = Vec::new();
    for row in rows {
        let accounts = record(Some(row))
            .and_then(|row| row.get("accounts"))
            .and_then(Value::as_array)
            .filter(|accounts| accounts.len() <= MAX_PROVIDER_ACCOUNTS && accounts.iter().all(is_provider_account_status))
            .ok_or_else(invalid)?;
        if row.get("provider").and_then(Value::as_str).is_some_and(is_agent_provider) {
            providers.push(json!({ "provider": row["provider"], "accounts": accounts }));
        }
    }
    let agents = agents
        .iter()
        .map(|row| {
            let row = row.as_object().ok_or_else(invalid)?;
            let agent = row.get("agentId").filter(|id| bounded(Some(id), IDENTIFIER) && id.as_str().is_some_and(|id| !id.is_empty()));
            match (agent, row.get("accountId").filter(|id| is_provider_account_id(id))) {
                (Some(agent), Some(account)) => Ok(json!({ "agentId": agent, "accountId": account })),
                _ => Err(invalid()),
            }
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(json!({ "providers": providers, "agents": agents }))
}

/// `decodeHostProviderAccountModels`.
pub fn decode_host_provider_account_models(value: &Value) -> Decoded {
    let invalid = || "Invalid provider account models.".to_owned();
    let rows = record(Some(value)).and_then(|list| list.get("providers")).and_then(Value::as_array).ok_or_else(invalid)?;
    let mut providers = Vec::new();
    for row in rows {
        let accounts = record(Some(row))
            .and_then(|row| row.get("accounts"))
            .and_then(Value::as_array)
            .filter(|accounts| accounts.len() <= MAX_PROVIDER_ACCOUNTS)
            .ok_or_else(invalid)?;
        let Some(provider) = row.get("provider").and_then(Value::as_str).filter(|provider| is_agent_provider(provider)) else {
            continue;
        };
        let mut decoded = Vec::new();
        for account in accounts {
            let account = account.as_object().ok_or_else(invalid)?;
            let models = account.get("models").and_then(Value::as_array);
            let (true, Some(models)) = (account_id(account.get("accountId")), models) else { return Err(invalid()) };
            let mut options = Vec::new();
            for model in models {
                let model = model.as_object().ok_or_else(invalid)?;
                let efforts = model.get("supportedReasoningEfforts").and_then(Value::as_array).ok_or_else(invalid)?;
                let mut option = model.clone();
                option.insert("provider".into(), json!(provider));
                option.insert(
                    "supportedReasoningEfforts".into(),
                    Value::Array(efforts.iter().filter(|effort| one_of(&REASONING_EFFORTS, Some(effort))).cloned().collect()),
                );
                let option = Value::Object(option);
                if is_agent_model_option(&option) {
                    options.push(option);
                }
            }
            decoded.push(json!({ "accountId": account["accountId"], "models": options }));
        }
        providers.push(json!({ "provider": provider, "accounts": decoded }));
    }
    Ok(json!({ "providers": providers }))
}

/// `decodeHostProviderAccountPools`.
pub fn decode_host_provider_account_pools(value: &Value) -> Decoded {
    let invalid = || "Invalid provider account pools.".to_owned();
    let rows = record(Some(value)).and_then(|list| list.get("pools")).and_then(Value::as_array).ok_or_else(invalid)?;
    let mut pools = Vec::new();
    for row in rows {
        let row = row.as_object().ok_or_else(invalid)?;
        let mut pool = json!({ "leftOut": row.get("leftOut"), "inUse": row.get("inUse") });
        for key in ["order", "ask", "payPerUse"] {
            if let Some(value) = row.get(key) {
                pool[key] = value.clone();
            }
        }
        if !row.contains_key("inUse") || !is_provider_account_pool(&pool) {
            return Err(invalid());
        }
        if row.get("provider").and_then(Value::as_str).is_some_and(is_agent_provider) {
            pools.push(json!({ "provider": row["provider"], "pool": pool }));
        }
    }
    Ok(Value::Array(pools))
}

pub fn decode_host_provider_account_uses(value: &Value) -> Decoded {
    let invalid = || "Invalid accounts in use.".to_owned();
    let rows = record(Some(value)).and_then(|list| list.get("uses")).and_then(Value::as_array).ok_or_else(invalid)?;
    let mut uses = Vec::new();
    for row in rows {
        let mut used = row.as_object().ok_or_else(invalid)?.clone();
        let provider = used.shift_remove("provider");
        let used = Value::Object(used);
        if !is_provider_account_use(&used) {
            return Err(invalid());
        }
        if let Some(provider) = provider.filter(|provider| provider.as_str().is_some_and(is_agent_provider)) {
            uses.push(json!({ "provider": provider, "use": used }));
        }
    }
    Ok(Value::Array(uses))
}

pub fn is_provider_account_use(value: &Value) -> bool {
    let ids = |key: &str| value.get(key).and_then(Value::as_array).is_some_and(|ids| ids.iter().all(is_provider_account_id));
    value.get("inUse").is_some_and(|id| id.is_null() || is_provider_account_id(id))
        && value.get("waiting").and_then(Value::as_array).is_some_and(|ids| ids.iter().all(Value::is_string))
        && value.get("blocked").and_then(Value::as_array).is_some_and(|rows| {
            rows.iter().all(|row| {
                row.get("accountId").is_some_and(is_provider_account_id)
                    && matches!(row.get("reason").and_then(Value::as_str), Some("limit" | "signed-out" | "not-ready"))
                    && row.get("resetsAt").is_some_and(|at| at.is_null() || at.is_number())
            })
        })
        && ids("paid")
        && value.get("moved").is_some_and(Value::is_u64)
        && value.get("fixed").is_some_and(Value::is_u64)
}

/// `withHostProviderAccountModels(accounts, models)`.
pub fn with_host_provider_account_models(accounts: Value, models: &Value) -> Value {
    let mut by_account: HashMap<String, Value> = HashMap::new();
    for row in models["providers"].as_array().into_iter().flatten() {
        let provider = row["provider"].as_str().unwrap_or_default();
        for account in row["accounts"].as_array().into_iter().flatten() {
            by_account.insert(format!("{provider}\n{}", account["accountId"].as_str().unwrap_or_default()), account["models"].clone());
        }
    }
    let mut accounts = accounts;
    if let Some(rows) = accounts.get_mut("providers").and_then(Value::as_array_mut) {
        for row in rows {
            let provider = row["provider"].as_str().unwrap_or_default().to_owned();
            for account in row.get_mut("accounts").and_then(Value::as_array_mut).into_iter().flatten() {
                let key = format!("{provider}\n{}", account["id"].as_str().unwrap_or_default());
                if let Some(extra) = by_account.get(&key).filter(|extra| extra.as_array().is_some_and(|extra| !extra.is_empty()))
                    && let Value::Object(fields) = account
                {
                    fields.insert("models".into(), extra.clone());
                }
            }
        }
    }
    accounts
}

fn is_usage_window(value: &Value) -> bool {
    let Some(window) = value.as_object() else { return false };
    is_number(window.get("usedPercent"))
        && (window.get("windowDurationMins") == Some(&Value::Null)
            || window.get("windowDurationMins").is_some_and(|mins| is_integer(mins) && mins.as_f64().is_some_and(|mins| mins >= 0.0)))
        && (window.get("resetsAt") == Some(&Value::Null) || is_number(window.get("resetsAt")))
}

fn nullable_window(value: Option<&Value>) -> bool {
    matches!(value, Some(Value::Null)) || value.is_some_and(is_usage_window)
}

fn is_usage_group(value: &Value) -> bool {
    let Some(group) = value.as_object() else { return false };
    bounded(group.get("name"), IDENTIFIER)
        && group.get("models").and_then(Value::as_array).is_some_and(|models| {
            models.len() <= MAX_USAGE_GROUPS && models.iter().all(|model| bounded(Some(model), IDENTIFIER))
        })
        && nullable_window(group.get("primary"))
        && nullable_window(group.get("secondary"))
}

/// `isAccountUsage`.
pub fn is_account_usage(value: &Value) -> bool {
    let Some(limits) = record(Some(value)).and_then(|usage| usage.get("limits")).and_then(Value::as_array) else { return false };
    limits.iter().all(|limit| {
        let Some(limit) = limit.as_object() else { return false };
        bounded(limit.get("id"), IDENTIFIER)
            && optional(limit.get("accountId"), is_provider_account_id)
            && nullable_window(limit.get("primary"))
            && nullable_window(limit.get("secondary"))
            && optional(limit.get("tertiary"), is_usage_window)
            && optional(limit.get("groups"), |groups| {
                groups.as_array().is_some_and(|groups| groups.len() <= MAX_USAGE_GROUPS && groups.iter().all(is_usage_group))
            })
            && optional(limit.get("sharedQuotaWith"), |provider| provider.as_str().is_some_and(is_agent_provider))
            && optional(limit.get("creditsAvailable"), Value::is_boolean)
            && optional(limit.get("readFailed"), |failed| failed == &Value::Bool(true))
    })
}

/// `decodeHostProviderAccountUsage`.
pub fn decode_host_provider_account_usage(value: &Value) -> Decoded {
    let every_account = value["limits"].as_array().is_some_and(|limits| limits.iter().all(|limit| limit.get("accountId").is_some()));
    if is_account_usage(value) && every_account { Ok(value.clone()) } else { Err("Invalid provider account usage.".into()) }
}

/// `decodeProviderUsageResets`.
fn decode_provider_usage_resets(value: Option<&Value>) -> Decoded {
    let invalid = || "Invalid provider usage resets.".to_owned();
    let rows = value.and_then(Value::as_array).ok_or_else(invalid)?;
    let mut resets = Vec::new();
    for row in rows {
        let row = row.as_object().ok_or_else(invalid)?;
        let available = row.get("available").filter(|available| is_integer(available) && available.as_f64().is_some_and(|n| n >= 0.0));
        let (true, Some(available)) = (account_id(row.get("accountId")), available) else { return Err(invalid()) };
        if row.get("provider").and_then(Value::as_str).is_some_and(is_agent_provider) {
            resets.push(json!({ "provider": row["provider"], "accountId": row["accountId"], "available": available }));
        }
    }
    Ok(Value::Array(resets))
}

/// `decodeProviderUsageResetsFromHost`.
pub fn decode_provider_usage_resets_from_host(value: &Value) -> Decoded {
    let list = value.as_object().ok_or("Invalid provider usage resets.")?;
    decode_provider_usage_resets(list.get("accounts"))
}

/// `decodeProviderUsageResetOutcomeFromHost`.
pub fn decode_provider_usage_reset_outcome_from_host(value: &Value) -> Decoded {
    let outcome = value.as_object().ok_or("Invalid provider usage reset.")?.get("outcome");
    if one_of(&USAGE_RESET_OUTCOMES, outcome) { Ok(outcome.cloned().unwrap_or_default()) } else { Err("Invalid provider usage reset.".into()) }
}

/// `decodeProviderApiKeyStatus`.
pub fn decode_provider_api_key_status(value: &Value) -> Decoded {
    let status = value.as_object().and_then(|state| state.get("status"));
    if one_of(&["missing", "saved", "unreadable"], status) { Ok(status.cloned().unwrap_or_default()) } else { Err("Invalid provider key state.".into()) }
}

fn decode_runtime_status(value: Option<&Value>) -> Decoded {
    let invalid = || "Invalid provider runtime.".to_owned();
    let status = record(value).ok_or_else(invalid)?;
    let nullable = |name: &str, check: fn(&Value) -> bool| status.get(name) == Some(&Value::Null) || status.get(name).is_some_and(check);
    let available = status.get("availableVersion");
    let valid = one_of(&RUNTIME_PHASES, status.get("phase"))
        && nullable("progress", Value::is_number)
        && nullable("message", Value::is_string)
        && nullable("version", Value::is_string)
        && available.is_none_or(|available| available.is_null() || available.is_string());
    if !valid {
        return Err(invalid());
    }
    Ok(json!({
        "phase": status["phase"],
        "progress": status["progress"],
        "message": status["message"],
        "version": status["version"],
        "availableVersion": available.cloned().unwrap_or(Value::Null),
    }))
}

/// `decodeProviderRuntimeSnapshot`.
pub fn decode_provider_runtime_snapshot(value: &Value) -> Decoded {
    let invalid = || "Invalid provider runtimes.".to_owned();
    let snapshot = value.as_object().ok_or_else(invalid)?;
    let (Some(providers), Some(tools)) = (record(snapshot.get("providers")), record(snapshot.get("toolRuntimes"))) else {
        return Err(invalid());
    };
    if !is_number(snapshot.get("revision")) {
        return Err(invalid());
    }
    let mut decoded = Map::new();
    for provider in ["codex", "claude", "grok", "opencode"] {
        decoded.insert(provider.into(), decode_runtime_status(providers.get(provider))?);
    }
    for provider in LATER_RUNTIMES {
        let status = match providers.get(provider) {
            None => json!({ "phase": "not-downloaded", "progress": null, "message": null, "version": null, "availableVersion": null }),
            Some(status) => decode_runtime_status(Some(status))?,
        };
        decoded.insert(provider.into(), status);
    }
    if let Some(hermes) = providers.get("hermes") {
        decoded.insert("hermes".into(), decode_runtime_status(Some(hermes))?);
    }
    Ok(json!({
        "revision": snapshot["revision"],
        "providers": decoded,
        "toolRuntimes": { "bun": decode_runtime_status(tools.get("bun"))? },
    }))
}

fn runtime_rows(rows: &[Value]) -> Result<Map<String, Value>, String> {
    let mut by_id = Map::new();
    for row in rows {
        let id = row.as_object().and_then(|row| row.get("id")).and_then(Value::as_str);
        let Some(id) = id.filter(|id| !by_id.contains_key(*id)) else { return Err("Invalid provider runtimes.".into()) };
        by_id.insert(id.to_owned(), row.clone());
    }
    Ok(by_id)
}

/// `decodeProviderRuntimeSnapshotV8`.
pub fn decode_provider_runtime_snapshot_v8(value: &Value) -> Decoded {
    let invalid = || "Invalid provider runtimes.".to_owned();
    let snapshot = value.as_object().ok_or_else(invalid)?;
    let (Some(providers), Some(tools)) = (
        snapshot.get("providers").and_then(Value::as_array),
        snapshot.get("toolRuntimes").and_then(Value::as_array),
    ) else {
        return Err(invalid());
    };
    let mut rebuilt = Map::new();
    if let Some(revision) = snapshot.get("revision") {
        rebuilt.insert("revision".into(), revision.clone());
    }
    rebuilt.insert("providers".into(), Value::Object(runtime_rows(providers)?));
    rebuilt.insert("toolRuntimes".into(), Value::Object(runtime_rows(tools)?));
    decode_provider_runtime_snapshot(&Value::Object(rebuilt))
}

fn is_custom_provider_model(value: &Value) -> bool {
    let Some(model) = value.as_object() else { return false };
    bounded(model.get("id"), IDENTIFIER)
        && bounded(model.get("name"), MODEL_NAME)
        && optional(model.get("contextWindow"), is_context_window)
        && optional(model.get("maxOutput"), is_max_output)
        && optional(model.get("reasoningEfforts"), is_model_efforts)
        && optional(model.get("inputs"), is_inputs)
}

/// `isCustomProviderSummary`.
pub fn is_custom_provider_summary(value: &Value) -> bool {
    let Some(summary) = value.as_object() else { return false };
    !summary.contains_key("apiKey")
        && !summary.contains_key("headers")
        && summary.get("id").is_some_and(is_provider_id)
        && bounded(summary.get("name"), AGENT_NAME)
        && bounded(summary.get("baseUrl"), CUSTOM_PROVIDER_BASE_URL)
        && is_bool(summary.get("hasApiKey"))
        && optional(summary.get("headerNames"), |names| {
            names.as_array().is_some_and(|names| {
                names.len() <= CUSTOM_PROVIDER_HEADERS && names.iter().all(|name| is_header_name(name) && bounded(Some(name), IDENTIFIER))
            })
        })
        && optional(summary.get("harness"), |harness| one_of(&HARNESSES, Some(harness)))
        && summary
            .get("models")
            .and_then(Value::as_array)
            .is_some_and(|models| models.len() <= CUSTOM_PROVIDER_MODELS && models.iter().all(is_custom_provider_model))
}

/// `decodeCustomProviderSummaries`.
pub fn decode_custom_provider_summaries(value: &Value) -> Decoded {
    if value.as_array().is_some_and(|list| list.iter().all(is_custom_provider_summary)) {
        Ok(value.clone())
    } else {
        Err("Invalid custom providers.".into())
    }
}

/// `decodeCustomProviderResult`.
pub fn decode_custom_provider_result(value: &Value) -> Decoded {
    let valid = value.as_object().is_some_and(|result| {
        result.get("providers").and_then(Value::as_array).is_some_and(|list| list.iter().all(is_custom_provider_summary))
            && one_of(&CUSTOM_PROVIDER_RESTARTS, result.get("restart"))
    });
    if valid { Ok(value.clone()) } else { Err("Invalid custom provider result.".into()) }
}

/// `decodeLiveVoiceAccount`: the account id or null.
pub fn decode_live_voice_account(value: &Value) -> Decoded {
    match value.as_object().and_then(|settings| settings.get("accountId")) {
        Some(Value::Null) => Ok(Value::Null),
        Some(id) if is_provider_account_id(id) => Ok(id.clone()),
        _ => Err("Invalid live voice account.".into()),
    }
}

/// `decodeHostDefaultProviderFromHost`.
pub fn decode_host_default_provider_from_host(value: &Value) -> Decoded {
    let choice = value.as_object().ok_or("Invalid default provider.")?;
    let provider = choice.get("provider");
    let model = choice.get("model");
    if !provider.is_some_and(|provider| provider.is_null() || provider.is_string()) {
        return Err("Invalid default provider.".into());
    }
    if !provider.and_then(Value::as_str).is_some_and(is_agent_provider) {
        return Ok(json!({ "preferredProvider": null, "preferredModel": null }));
    }
    if !model.is_some_and(|model| model.is_null() || model.as_str().is_some_and(crate::custom::is_agent_model)) {
        return Err("Invalid default model.".into());
    }
    Ok(json!({ "preferredProvider": provider, "preferredModel": model }))
}

/// `decodeProviderUseFromHost` (`decodeProviderUseResponse`).
pub fn decode_provider_use_from_host(value: &Value) -> Decoded {
    let off = value.as_object().and_then(|list| list.get("off")).and_then(Value::as_array).ok_or("Invalid provider use.")?;
    Ok(Value::Array(off.iter().filter(|id| id.as_str().is_some_and(is_agent_provider)).cloned().collect()))
}

/// `decodeSignInRelayFlow`.
pub fn decode_sign_in_relay_flow(value: &Value) -> Decoded {
    let flow = value.as_object().and_then(|flow| flow.get("flowId")).filter(|id| bounded(Some(id), IDENTIFIER) && id.as_str().is_some_and(|id| !id.is_empty()));
    flow.map(|id| json!({ "flowId": id })).ok_or_else(|| "Invalid sign-in relay response.".into())
}

/// `isMcpTestResult`.
pub fn is_mcp_test_result(value: &Value) -> bool {
    let Some(result) = value.as_object() else { return false };
    result.get("toolCount").is_some_and(|count| is_integer(count) && count.as_f64().is_some_and(|n| (0.0..=MCP_TOOL_COUNT).contains(&n)))
        && nullable_bounded(result.get("error"), MCP_ERROR_TEXT)
}

fn is_relay_callback(value: &Value) -> bool {
    let Some(callback) = value.as_object() else { return false };
    callback.get("port").is_some_and(|port| is_integer(port) && port.as_f64().is_some_and(|port| port > 0.0 && port < 65_536.0))
        && bounded(callback.get("path"), MCP_URL)
        && nullable_bounded(callback.get("state"), MCP_CLIENT_ID)
}

/// `decodeSignInRelayStatus`.
pub fn decode_sign_in_relay_status(value: &Value) -> Decoded {
    let invalid = || "Invalid sign-in relay response.".to_owned();
    let status = value.as_object().ok_or_else(invalid)?;
    let url = status.get("authorizeUrl");
    let callback = status.get("callback");
    let result = status.get("result");
    let valid = (url == Some(&Value::Null) || bounded(url, SIGN_IN_RELAY_ADDRESS))
        && (callback == Some(&Value::Null) || callback.is_some_and(is_relay_callback))
        && (result == Some(&Value::Null) || result.is_some_and(is_mcp_test_result));
    if !valid {
        return Err(invalid());
    }
    Ok(json!({ "authorizeUrl": url, "callback": callback, "result": result }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decoder(name: &str) -> fn(&Value) -> Decoded {
        match name {
            "decodeProviderCodeLoginStart" => decode_provider_code_login_start,
            "decodeProviderAccountCodeLoginStart" => decode_provider_account_code_login_start,
            "decodeProviderAccountCodeLoginStatus" => decode_provider_account_code_login_status,
            "decodeProviderHostSignInStatus" => decode_provider_host_sign_in_status,
            "decodeHostProviderAccounts" => decode_host_provider_accounts,
            "decodeHostProviderAccountModels" => decode_host_provider_account_models,
            "decodeHostProviderAccountPools" => decode_host_provider_account_pools,
            "decodeHostProviderAccountUsage" => decode_host_provider_account_usage,
            "decodeProviderUsageResetsFromHost" => decode_provider_usage_resets_from_host,
            "decodeProviderUsageResetOutcomeFromHost" => decode_provider_usage_reset_outcome_from_host,
            "decodeProviderApiKeyStatus" => decode_provider_api_key_status,
            "decodeProviderRuntimeSnapshot" => decode_provider_runtime_snapshot,
            "decodeProviderRuntimeSnapshotV8" => decode_provider_runtime_snapshot_v8,
            "decodeCustomProviderSummaries" => decode_custom_provider_summaries,
            "decodeCustomProviderResult" => decode_custom_provider_result,
            "decodeLiveVoiceAccount" => decode_live_voice_account,
            "decodeHostDefaultProviderFromHost" => decode_host_default_provider_from_host,
            "decodeProviderUseFromHost" => decode_provider_use_from_host,
            "decodeSignInRelayFlow" => decode_sign_in_relay_flow,
            "decodeSignInRelayStatus" => decode_sign_in_relay_status,
            "decodeAgentStatusFromHost" => decode_agent_status_from_host,
            "decodeProviderModelSources" => decode_provider_model_sources,
            other => panic!("no decoder {other}"),
        }
    }

    /// The answers of the TypeScript decoders (`tests/fixtures/contract-decoders.json`, recorded by
    /// `tools/record-contract-decoders.ts` with tsx from `packages/contracts` and `src/main/remote-agent-decoding.ts`):
    /// the same values, keys in the same order, and a refusal where TypeScript throws.
    #[test]
    fn decoders_answer_as_the_typescript_decoders() {
        let fixtures: Value = serde_json::from_str(include_str!("../tests/fixtures/contract-decoders.json")).unwrap();
        let mut failures = Vec::new();
        for case in fixtures["cases"].as_array().unwrap() {
            let name = case["decoder"].as_str().unwrap();
            let got = decoder(name)(&case["input"]);
            let expected = &case["expected"];
            let same = match (&got, expected.get("ok")) {
                (Ok(value), Some(ok)) => serde_json::to_string(value).unwrap() == serde_json::to_string(ok).unwrap(),
                (Err(_), None) => true,
                _ => false,
            };
            if !same {
                failures.push(format!("{name} {}: expected {expected}, got {got:?}", case["input"]));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
        let merges = &fixtures["merges"];
        let accounts = &merges["withHostProviderAccountModels"];
        let merged = with_host_provider_account_models(accounts["accounts"].clone(), &accounts["models"]);
        assert_eq!(merged.to_string(), accounts["expected"].to_string());
        let sources = &merges["withModelSources"];
        let merged = with_model_sources(sources["status"].clone(), sources["sources"].as_array().unwrap());
        assert_eq!(merged.to_string(), sources["expected"].to_string());
    }

    fn status() -> Value {
        json!({
            "phase": "ready", "cliVersion": null, "auth": { "kind": "unknown" },
            "capabilities": { "chat": "ready", "browser": "ready", "computerUse": "unavailable" },
            "providers": [{ "id": "codex", "state": "available", "version": "1.0.0", "message": null }],
            "message": null, "fullAccess": true
        })
    }

    #[test]
    fn statuses_and_model_sources() {
        assert!(is_agent_status(&status()));
        let mut bad = status();
        bad["fullAccess"] = json!(false);
        assert!(!is_agent_status(&bad));
        let sources = decode_provider_model_sources(&json!({ "sources": [{ "provider": "codex", "source": { "kind": "provider", "name": "OpenAI", "x": 1 } }] })).unwrap();
        assert_eq!(sources, json!([{ "provider": "codex", "source": { "kind": "provider", "name": "OpenAI" } }]));
        let with = with_model_sources(status(), sources.as_array().unwrap());
        assert_eq!(with["providers"][0]["modelSource"], json!({ "kind": "provider", "name": "OpenAI" }));
        assert!(decode_provider_model_sources(&json!({ "sources": [{ "provider": "codex", "source": { "kind": "provider", "name": " " } }] })).is_err());
    }

    #[test]
    fn code_logins_are_copied_in_the_typescript_order() {
        let start = decode_provider_code_login_start(&json!({ "expiresAt": 5, "verificationUrl": "https://x.test/a", "userCode": "AB", "kind": "code" })).unwrap();
        assert_eq!(start.to_string(), r#"{"kind":"code","userCode":"AB","verificationUrl":"https://x.test/a","expiresAt":5}"#);
        assert!(decode_provider_code_login_start(&json!({ "kind": "code", "verificationUrl": "http://x.test", "expiresAt": 5 })).is_err());
        assert_eq!(decode_provider_code_login_start(&json!({ "kind": "connected", "x": 1 })).unwrap(), json!({ "kind": "connected" }));
    }

    #[test]
    fn runtime_snapshots_fill_the_later_runtimes() {
        let row = json!({ "phase": "ready", "progress": null, "message": null, "version": "1" });
        let snapshot = json!({ "revision": 3, "providers": { "codex": row, "claude": row, "grok": row, "opencode": row }, "toolRuntimes": { "bun": row } });
        let decoded = decode_provider_runtime_snapshot(&snapshot).unwrap();
        assert_eq!(decoded["providers"]["pi"]["phase"], "not-downloaded");
        assert_eq!(decoded["providers"]["codex"]["availableVersion"], Value::Null);
        let v8 = json!({ "revision": 3, "providers": [
            { "id": "codex", "phase": "ready", "progress": null, "message": null, "version": "1" },
            { "id": "claude", "phase": "ready", "progress": null, "message": null, "version": "1" },
            { "id": "grok", "phase": "ready", "progress": null, "message": null, "version": "1" },
            { "id": "opencode", "phase": "ready", "progress": null, "message": null, "version": "1" }
        ], "toolRuntimes": [{ "id": "bun", "phase": "ready", "progress": null, "message": null, "version": "1" }] });
        assert_eq!(decode_provider_runtime_snapshot_v8(&v8).unwrap()["providers"]["codex"], decoded["providers"]["codex"]);
    }

    #[test]
    fn accounts_keep_known_providers() {
        let account = json!({ "id": "default", "label": null, "email": null, "state": "connected", "message": null });
        let accounts = decode_host_provider_accounts(&json!({
            "providers": [{ "provider": "codex", "accounts": [account] }, { "provider": "future", "accounts": [] }],
            "agents": [{ "agentId": "a1", "accountId": "default" }]
        }))
        .unwrap();
        assert_eq!(accounts["providers"].as_array().unwrap().len(), 1);
        let models = decode_host_provider_account_models(&json!({ "providers": [{ "provider": "codex", "accounts": [{ "accountId": "default", "models": [
            { "id": "gpt-5", "name": "GPT-5", "description": "", "defaultReasoningEffort": "low", "supportedReasoningEfforts": ["low", "weird"] }
        ] }] }] }))
        .unwrap();
        assert_eq!(models["providers"][0]["accounts"][0]["models"][0]["supportedReasoningEfforts"], json!(["low"]));
        let merged = with_host_provider_account_models(accounts, &models);
        assert_eq!(merged["providers"][0]["accounts"][0]["models"][0]["provider"], "codex");
        assert_eq!(decode_host_default_provider_from_host(&json!({ "provider": "nope", "model": "x" })).unwrap()["preferredProvider"], Value::Null);
        assert_eq!(decode_provider_use_from_host(&json!({ "off": ["codex", "nope"] })).unwrap(), json!(["codex"]));
    }
}
