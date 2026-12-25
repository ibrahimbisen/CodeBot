//! The built-in provider drivers (`BUILT_IN_PROVIDER_DRIVERS` of `src/backend/provider-drivers.ts`) as far as the
//! provider runtime reads them, and the account decoders of `src/backend/protocol.ts` that it uses.
use crate::texts::text;
use serde_json::{Map, Value, json};

/// `AGENT_PROVIDERS` of `packages/contracts/src/agent-providers.ts` (the order of `INITIAL_STATUS.providers`).
pub const AGENT_PROVIDERS: [&str; 18] = [
    "codex",
    "claude",
    "grok",
    "opencode",
    "antigravity",
    "cursor",
    "cline",
    "pi",
    "muse",
    "inception",
    "deepseek",
    "openrouter",
    "hermes",
    "acp",
    "kimi",
    "devin",
    "copilot",
    "mistral",
];

/// The ids of `BUILT_IN_PROVIDER_DRIVERS`, in their order (the start order and the model list order).
pub const BUILT_IN_PROVIDERS: [&str; 18] = [
    "pi",
    "inception",
    "deepseek",
    "openrouter",
    "muse",
    "codex",
    "claude",
    "grok",
    "opencode",
    "antigravity",
    "cursor",
    "cline",
    "kimi",
    "devin",
    "copilot",
    "mistral",
    "hermes",
    "acp",
];

/// The custom provider harnesses (`CUSTOM_PROVIDER_HARNESSES`).
pub const CUSTOM_PROVIDER_HARNESSES: [&str; 2] = ["opencode", "pi"];

/// `CODEX_MODEL_PROVIDER_ACCOUNT_TYPE`.
pub const CODEX_MODEL_PROVIDER_ACCOUNT_TYPE: &str = "codex-model-provider";

pub fn is_agent_provider(value: &str) -> bool {
    AGENT_PROVIDERS.contains(&value)
}

pub fn is_custom_provider_harness(value: &str) -> bool {
    CUSTOM_PROVIDER_HARNESSES.contains(&value)
}

/// `isKeyOnlyProvider` (the providers that sign in only with a key and run on the Pi CLI).
pub fn is_key_only_provider(value: &str) -> bool {
    matches!(value, "inception" | "deepseek" | "openrouter")
}

/// `agentProviderName(provider)` / `providerLabel(provider)`.
pub fn provider_name(provider: &str) -> &'static str {
    codebot_providers::models::provider_label(provider)
}

/// `driver.cliProvider ?? provider`.
pub fn cli_provider(provider: &str) -> &str {
    if is_key_only_provider(provider) { "pi" } else { provider }
}

/// `driver.catalog.relistWhileRunning`.
pub fn relists_while_running(provider: &str) -> bool {
    matches!(provider, "codex" | "antigravity" | "copilot")
}

/// `driver.catalog.slowList`.
pub fn slow_list(provider: &str) -> bool {
    codebot_providers::models::catalog_spec(provider).slow_list
}

/// `driver.authState(account)`.
pub fn auth_state(provider: &str, account: Option<&Map<String, Value>>) -> Value {
    let email = account.and_then(|account| account.get("email")).cloned().unwrap_or(Value::Null);
    match provider {
        "codex" => json!({ "kind": "chatgpt", "email": email }),
        "acp" => json!({ "kind": "acp", "email": null }),
        "muse" => {
            if account.and_then(|account| account.get("type")).and_then(Value::as_str) == Some("muse") {
                json!({ "kind": "muse", "email": email })
            } else {
                json!({ "kind": "unknown" })
            }
        }
        other => json!({ "kind": other, "email": email }),
    }
}

/// `driver.validateAccount(account)`.
pub fn validate_account(provider: &str, account: &Map<String, Value>) -> Result<(), String> {
    if provider != "codex" {
        return Ok(());
    }
    let kind = account.get("type").and_then(Value::as_str);
    if matches!(kind, Some("chatgpt" | "apiKey")) || kind == Some(CODEX_MODEL_PROVIDER_ACCOUNT_TYPE) {
        Ok(())
    } else {
        Err(text("error.provider.codexLoginRequired"))
    }
}

/// `CODEX_ADDRESS_VARIABLE`.
pub const CODEX_ADDRESS_VARIABLE: &str = "OPENAI_BASE_URL";
/// `CODEX_VARIABLE_PROVIDER`.
pub const CODEX_VARIABLE_PROVIDER: &str = "codebot_environment";

/// `codexVariableOverrides(variables)`: the `-c` settings that send Codex to the address in `OPENAI_BASE_URL`.
pub fn codex_variable_overrides(variables: &[(String, String)]) -> Vec<String> {
    let value = |name: &str| variables.iter().rev().find(|(key, _)| key == name).map(|(_, value)| value.as_str());
    let Some(base_url) = value(CODEX_ADDRESS_VARIABLE).map(|url| url.trim().trim_end_matches('/')) else {
        return Vec::new();
    };
    let address = regex::Regex::new(r"^https?://[^/\s]+").expect("address pattern");
    if base_url.is_empty() || !address.is_match(base_url) || base_url.chars().any(char::is_whitespace) {
        return Vec::new();
    }
    let mut overrides = vec![
        format!("model_provider={CODEX_VARIABLE_PROVIDER}"),
        format!("model_providers.{CODEX_VARIABLE_PROVIDER}.name=CodeBot"),
        format!("model_providers.{CODEX_VARIABLE_PROVIDER}.base_url={base_url}"),
        format!("model_providers.{CODEX_VARIABLE_PROVIDER}.wire_api=responses"),
    ];
    if value("OPENAI_API_KEY").is_some() {
        overrides.push(format!("model_providers.{CODEX_VARIABLE_PROVIDER}.env_key=OPENAI_API_KEY"));
    }
    overrides
}

/// `agentProviderDescriptor(provider).signInMessage`.
pub fn descriptor_sign_in_message(provider: &str) -> &'static str {
    match provider {
        "codex" => "Connect ChatGPT to continue.",
        "claude" => "Connect Claude to continue.",
        "grok" => "Run `grok login` or set XAI_API_KEY to use Grok.",
        "opencode" => "OpenCode listed no model. Add an OpenCode Go key to continue.",
        "antigravity" => "Sign in with Google to use Gemini.",
        "cursor" => "Sign in with Cursor or set CURSOR_API_KEY to use Cursor.",
        "cline" => "Sign in with Cline or set CLINE_API_KEY to use Cline.",
        "kimi" => "Sign in with Kimi to use Kimi.",
        "devin" => "Sign in with Devin to use Devin.",
        "copilot" => "Sign in with GitHub or set COPILOT_GITHUB_TOKEN to use GitHub Copilot.",
        "mistral" => "Sign in with Mistral or set MISTRAL_API_KEY to use Mistral.",
        "pi" => "Use /login in Pi on the host computer. Close Pi when sign-in is complete.",
        "muse" => "Sign in to Muse on the host computer to continue.",
        "inception" => "Add an Inception API key to continue.",
        "deepseek" => "Add a DeepSeek API key to continue.",
        "openrouter" => "Add an OpenRouter API key to continue.",
        "hermes" => "Sign in with Nous Portal or run `hermes setup` to use Hermes.",
        _ => "Sign in with the agent's own command, then try again.",
    }
}

/// `agentProviderDescriptor(provider).reportsUsage`.
pub fn reports_usage(provider: &str) -> bool {
    matches!(provider, "codex" | "claude" | "grok" | "opencode" | "antigravity" | "cursor" | "kimi" | "muse")
}

/// `AccountReadResult`.
#[derive(Debug, Clone, PartialEq)]
pub struct AccountRead {
    pub account: Option<Map<String, Value>>,
    pub requires_openai_auth: bool,
}

fn optional_string(record: &Map<String, Value>, key: &str) -> Result<Option<Value>, String> {
    match record.get(key) {
        None => Ok(None),
        Some(value @ (Value::Null | Value::String(_))) => Ok(Some(value.clone())),
        Some(_) => Err(format!("Invalid {key}.")),
    }
}

fn record_boolean(record: &Map<String, Value>, key: &str) -> Result<bool, String> {
    record.get(key).and_then(Value::as_bool).ok_or_else(|| format!("Invalid {key}."))
}

/// `decodeAccountReadResult(value)`.
pub fn decode_account_read(value: &Value) -> Result<AccountRead, String> {
    let record = value.as_object().ok_or("Invalid account response.")?;
    let requires = match record.get("requiresOpenaiAuth") {
        None => false,
        Some(_) => record_boolean(record, "requiresOpenaiAuth")?,
    };
    let account = record.get("account");
    if matches!(account, Some(Value::Null)) {
        return Ok(AccountRead { account: None, requires_openai_auth: requires });
    }
    let account = account.and_then(Value::as_object).ok_or("Invalid account.")?;
    let email = optional_string(account, "email")?;
    let plan_type = optional_string(account, "planType")?;
    let organization = match optional_string(account, "organization")? {
        Some(Value::String(organization)) => Some(Value::String(organization)),
        _ => optional_string(account, "workspaceName")?,
    };
    let kind = account.get("type").and_then(Value::as_str).ok_or("Invalid type.")?;
    let mut decoded = Map::new();
    decoded.insert("type".into(), json!(kind));
    if let Some(email) = email {
        decoded.insert("email".into(), email);
    }
    if let Some(plan_type) = plan_type {
        decoded.insert("planType".into(), plan_type);
    }
    if let Some(organization) = organization {
        decoded.insert("organization".into(), organization);
    }
    if account.get("paysPerUse") == Some(&Value::Bool(true)) {
        decoded.insert("paysPerUse".into(), json!(true));
    }
    Ok(AccountRead { account: Some(decoded), requires_openai_auth: requires })
}

/// Whether the person pays for each request of a sign-in (an API key, a cloud or model provider of their own), and not
/// with a plan.
pub fn pays_per_use(account: &Map<String, Value>) -> bool {
    let kind = account.get("type").and_then(Value::as_str);
    matches!(kind, Some("apiKey" | CODEX_MODEL_PROVIDER_ACCOUNT_TYPE)) || account.get("paysPerUse") == Some(&Value::Bool(true))
}

/// `decodeCodexAccountReadResult(value)`: a Codex that needs no OpenAI sign-in runs on a model provider.
pub fn decode_codex_account_read(value: &Value) -> Result<AccountRead, String> {
    let result = decode_account_read(value)?;
    let requires = value.get("requiresOpenaiAuth");
    if result.account.is_some() || requires != Some(&Value::Bool(false)) {
        return Ok(result);
    }
    let mut account = Map::new();
    account.insert("type".into(), json!(CODEX_MODEL_PROVIDER_ACCOUNT_TYPE));
    account.insert("email".into(), Value::Null);
    Ok(AccountRead { account: Some(account), requires_openai_auth: false })
}

/// `accountReadDecoder(provider)`.
pub fn decode_account_for(provider: &str, value: &Value) -> Result<AccountRead, String> {
    if provider == "codex" { decode_codex_account_read(value) } else { decode_account_read(value) }
}

/// `decodeRecordResponse(value)`.
pub fn decode_record_response(value: &Value) -> Result<(), String> {
    if value.is_object() { Ok(()) } else { Err("Invalid response.".into()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_codex_without_openai_sign_in_runs_on_a_model_provider() {
        let read = decode_codex_account_read(&json!({ "account": null, "requiresOpenaiAuth": false })).unwrap();
        assert_eq!(read.account.unwrap()["type"], json!(CODEX_MODEL_PROVIDER_ACCOUNT_TYPE));
        let read = decode_codex_account_read(&json!({ "account": null, "requiresOpenaiAuth": true })).unwrap();
        assert!(read.account.is_none());
        let read = decode_account_read(&json!({ "account": { "type": "chatgpt", "email": "a@b", "workspaceName": "W" } }));
        assert_eq!(
            read.unwrap().account.unwrap(),
            json!({ "type": "chatgpt", "email": "a@b", "organization": "W" }).as_object().cloned().unwrap()
        );
        assert_eq!(decode_account_read(&json!([])).unwrap_err(), "Invalid account response.");
        assert_eq!(decode_account_read(&json!({ "account": { "email": 1, "type": "x" } })).unwrap_err(), "Invalid email.");
    }

    #[test]
    fn codex_needs_a_codex_sign_in_type() {
        let account = json!({ "type": "claude" }).as_object().cloned().unwrap();
        assert!(validate_account("codex", &account).is_err());
        assert!(validate_account("claude", &account).is_ok());
        assert_eq!(auth_state("muse", None), json!({ "kind": "unknown" }));
        assert_eq!(auth_state("grok", Some(&account)), json!({ "kind": "grok", "email": null }));
    }
}
