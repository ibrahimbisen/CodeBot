//! The OpenCode settings that the app gives the agent process: `OPENCODE_CONFIG_CONTENT` with the app's rules, the
//! saved OpenCode Go key and the custom endpoints (`src/backend/opencode-config.ts`), the prompt rules file
//! (`OPENCODE_CONFIG`, `src/backend/opencode-agent-defaults.ts`) and the model names of the custom endpoints
//! (`openCodeModelName`).
//!
//! Owner: AGENT-PROV.
use crate::kimi::Env;
use crate::opencode_usage::has_opencode_web_search_answer;
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

const OPENCODE_CONFIG_ENV: &str = "OPENCODE_CONFIG_CONTENT";
pub const OPENCODE_GO_PROVIDER: &str = "opencode-go";
const COMPATIBLE_NPM: &str = "@ai-sdk/openai-compatible";
const ANTHROPIC_NPM: &str = "@ai-sdk/anthropic";
const OPENAI_NPM: &str = "@ai-sdk/openai";
const MISTRAL_PACKAGE: &str = "aisdk:@ai-sdk/mistral";
/// `CUSTOM_ENDPOINT_SILENCE_MS`.
pub const CUSTOM_ENDPOINT_SILENCE_MS: u64 = 30 * 60_000;
const DEFAULT_OUTPUT_LIMIT: i64 = 16_384;

/// `OPENCODE_AGENT_CONFIG` and `OPENCODE_PROFILE_CONFIG`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigBase {
    Agent,
    Profile,
}

impl ConfigBase {
    fn permission(self) -> Value {
        match self {
            ConfigBase::Agent => json!({
                "opencode_session_*": "deny",
                "opencode_worktree_*": "deny",
                "automation_create": "deny",
                "automation_resume": "deny",
            }),
            ConfigBase::Profile => json!({ "*": "deny", "bash": "ask", "read": "ask" }),
        }
    }
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn https_host(base_url: &str) -> Option<url::Url> {
    url::Url::parse(base_url).ok().filter(|url| url.scheme() == "https")
}

fn anthropic_base_url(base_url: &str) -> Option<String> {
    let url = https_host(base_url)?;
    (url.host_str() == Some("api.anthropic.com")).then(|| format!("{}/v1", url.origin().ascii_serialization()))
}

fn uses_responses_api(provider: &Value) -> bool {
    let has_key = provider.get("apiKey").and_then(Value::as_str).is_some_and(|key| !key.is_empty());
    let Some(url) = https_host(text(provider, "baseUrl")).filter(|_| has_key) else { return false };
    let host = url.host_str().unwrap_or_default();
    let path = url.path();
    if host == "api.openai.com" {
        return path == "/v1" || path == "/v1/";
    }
    (host.ends_with(".openai.azure.com") || host.ends_with(".services.ai.azure.com"))
        && (path == "/openai/v1" || path == "/openai/v1/")
}

/// `isMistralApi(baseUrl)`.
fn is_mistral_api(base_url: &str) -> bool {
    https_host(base_url).and_then(|url| url.host_str().map(str::to_string)).is_some_and(|host| host == "mistral.ai" || host.ends_with(".mistral.ai"))
}

fn is_groq_api(base_url: &str) -> bool {
    https_host(base_url).and_then(|url| url.host_str().map(str::to_string)).is_some_and(|host| host == "groq.com" || host.ends_with(".groq.com"))
}

/// `composedCustomModelId(providerId, modelId)`.
pub fn composed_custom_model_id(provider_id: &str, model_id: &str) -> String {
    let plain = format!("{provider_id}/{model_id}");
    let escapable = |letter: char| letter.is_ascii_alphanumeric() || "._:/[],!#$%&()*+;<>?@^{|}~=-".contains(letter);
    if crate::models::is_agent_model(&plain) || !model_id.chars().all(escapable) {
        return plain;
    }
    let escaped: String = model_id
        .chars()
        .map(|letter| if "!#$%&()*+;<>?@^{|}~=".contains(letter) { format!("={:X}", letter as u32) } else { letter.to_string() })
        .collect();
    format!("{provider_id}/{escaped}")
}

fn custom_model_key(provider_id: &str, model_id: &str) -> String {
    composed_custom_model_id(provider_id, model_id)[provider_id.len() + 1..].to_string()
}

fn model_entry(model: &Value) -> Map<String, Value> {
    let mut entry = Map::new();
    entry.insert("name".into(), json!(text(model, "name")));
    if let Some(context) = model.get("contextWindow").and_then(Value::as_i64) {
        let output = model.get("maxOutput").and_then(Value::as_i64).unwrap_or_else(|| DEFAULT_OUTPUT_LIMIT.min(context / 2));
        entry.insert("limit".into(), json!({ "context": context, "output": output }));
    }
    if let Some(efforts) = model.get("reasoningEfforts").and_then(Value::as_array) {
        let variants: Map<String, Value> = efforts
            .iter()
            .filter_map(Value::as_str)
            .map(|effort| (effort.to_string(), json!({ "reasoningEffort": effort })))
            .collect();
        entry.insert("variants".into(), Value::Object(variants));
    }
    if let Some(inputs) = model.get("inputs").and_then(Value::as_array) {
        let mut input = vec![json!("text")];
        input.extend(inputs.iter().cloned());
        entry.insert("modalities".into(), json!({ "input": input, "output": ["text"] }));
    }
    entry
}

fn provider_entry(provider: &Value) -> Value {
    let id = text(provider, "id");
    let base_url = text(provider, "baseUrl");
    let anthropic = anthropic_base_url(base_url);
    let npm = if anthropic.is_some() {
        ANTHROPIC_NPM
    } else if uses_responses_api(provider) {
        OPENAI_NPM
    } else {
        COMPATIBLE_NPM
    };
    let mut options = Map::new();
    options.insert("baseURL".into(), json!(anthropic.unwrap_or_else(|| base_url.to_string())));
    options.insert("headerTimeout".into(), json!(CUSTOM_ENDPOINT_SILENCE_MS));
    options.insert("chunkTimeout".into(), json!(CUSTOM_ENDPOINT_SILENCE_MS));
    if let Some(key) = provider.get("apiKey").and_then(Value::as_str).filter(|key| !key.is_empty()) {
        options.insert("apiKey".into(), json!(key));
    }
    let headers: Map<String, Value> = provider
        .get("headers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|header| (text(header, "name").to_string(), json!(text(header, "value"))))
        .collect();
    if !headers.is_empty() {
        options.insert("headers".into(), Value::Object(headers));
    }
    let models: Map<String, Value> = provider
        .get("models")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|model| {
            let model_id = text(model, "id");
            let key = custom_model_key(id, model_id);
            let mut entry = model_entry(model);
            if key != model_id {
                let mut with_id = Map::new();
                with_id.insert("id".into(), json!(model_id));
                with_id.extend(entry);
                entry = with_id;
            }
            (key, Value::Object(entry))
        })
        .collect();
    json!({ "npm": npm, "name": text(provider, "name"), "options": options, "models": models })
}

fn native_provider_entry(entry: &Value, groq: bool) -> Value {
    let mut settings = entry["options"].as_object().cloned().unwrap_or_default();
    let headers = settings.remove("headers");
    let has_key = settings.contains_key("apiKey");
    let package = if has_key && !groq { MISTRAL_PACKAGE.to_string() } else { format!("aisdk:{}", text(entry, "npm")) };
    let compatibility = if groq {
        json!({ "reasoningField": "reasoning", "requireReasoning": false })
    } else {
        json!({ "requireReasoning": false })
    };
    let models: Map<String, Value> = entry["models"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(id, model)| {
            let mut native = Map::new();
            if let Some(model_id) = model.get("id") {
                native.insert("modelID".into(), model_id.clone());
            }
            native.insert("name".into(), model["name"].clone());
            if let Some(limit) = model.get("limit") {
                native.insert("limit".into(), limit.clone());
            }
            if let Some(modalities) = model.get("modalities") {
                native.insert("capabilities".into(), modalities.clone());
            }
            if let Some(variants) = model.get("variants").and_then(Value::as_object) {
                let list: Vec<Value> = variants.iter().map(|(id, settings)| json!({ "id": id, "settings": settings })).collect();
                native.insert("variants".into(), Value::Array(list));
            }
            (id.clone(), Value::Object(native))
        })
        .collect();
    let mut out = Map::new();
    out.insert("package".into(), json!(package));
    out.insert("name".into(), entry["name"].clone());
    out.insert("compatibility".into(), compatibility);
    out.insert("settings".into(), Value::Object(settings));
    if let Some(headers) = headers {
        out.insert("headers".into(), headers);
    }
    out.insert("models".into(), Value::Object(models));
    Value::Object(out)
}

fn has_models(provider: &Value) -> bool {
    provider.get("models").and_then(Value::as_array).is_some_and(|models| !models.is_empty())
}

/// `mergeOpenCodeConfig(base, providers, apiKey)`.
pub fn opencode_config(base: ConfigBase, providers: &[Value], api_key: Option<&str>) -> Value {
    let mut entries = Map::new();
    if let Some(key) = api_key.filter(|key| !key.is_empty()) {
        entries.insert(OPENCODE_GO_PROVIDER.into(), json!({ "options": { "apiKey": key } }));
    }
    for provider in providers.iter().filter(|provider| has_models(provider)) {
        entries.insert(text(provider, "id").to_string(), provider_entry(provider));
    }
    let native: Map<String, Value> = providers
        .iter()
        .filter(|provider| has_models(provider))
        .filter(|provider| is_mistral_api(text(provider, "baseUrl")) || is_groq_api(text(provider, "baseUrl")))
        .map(|provider| {
            let groq = is_groq_api(text(provider, "baseUrl"));
            (text(provider, "id").to_string(), native_provider_entry(&provider_entry(provider), groq))
        })
        .collect();
    let mut config = Map::new();
    config.insert("permission".into(), base.permission());
    config.insert("agent".into(), json!({ "title": { "disable": true } }));
    if !entries.is_empty() {
        config.insert("provider".into(), Value::Object(entries));
    }
    if !native.is_empty() {
        config.insert("providers".into(), Value::Object(native));
    }
    Value::Object(config)
}

/// `openCodeConfigEnv(base, providers, apiKey)` with `clearedInheritedOpenCodeKeyEnv(apiKey)`.
pub fn opencode_config_env(base: ConfigBase, providers: &[Value], api_key: Option<&str>) -> Vec<(String, String)> {
    let mut env = vec![(OPENCODE_CONFIG_ENV.to_string(), opencode_config(base, providers, api_key).to_string())];
    let inherited = std::env::var("OPENCODE_API_KEY").is_ok_and(|key| !key.trim().is_empty());
    if api_key.is_some_and(|key| !key.is_empty()) && inherited {
        env.push(("OPENCODE_API_KEY".into(), String::new()));
    }
    env
}

/// `openCodeModelName(id, name, endpoints)`: the name of the provider in place of its id.
pub fn opencode_model_name(id: &str, name: &str, providers: &[Value]) -> String {
    let Some(separator) = id.find('/').filter(|at| *at > 0) else { return name.to_string() };
    let provider_id = &id[..separator];
    let Some(rest) = name.strip_prefix(&format!("{provider_id}/")) else { return name.to_string() };
    let provider_name = providers
        .iter()
        .find(|provider| text(provider, "id") == provider_id)
        .map(|provider| text(provider, "name").to_string())
        .or_else(|| match provider_id {
            "opencode" => Some("OpenCode".to_string()),
            "opencode-go" => Some("OpenCode Go".to_string()),
            _ => None,
        });
    match provider_name {
        Some(provider_name) => format!("{provider_name}/{rest}"),
        None => name.to_string(),
    }
}

/// The custom endpoint of a model id (`customProviderOfModel`): `(name, hasCredentials)`.
pub fn custom_endpoint_of_model(model: &str, providers: &[Value]) -> Option<(String, bool)> {
    providers.iter().find_map(|provider| {
        let id = text(provider, "id");
        let served = provider
            .get("models")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .any(|entry| composed_custom_model_id(id, text(entry, "id")) == model);
        served.then(|| {
            let has_key = provider.get("apiKey").and_then(Value::as_str).is_some_and(|key| !key.is_empty());
            let has_headers = provider.get("headers").and_then(Value::as_array).is_some_and(|headers| !headers.is_empty());
            (text(provider, "name").to_string(), has_key || has_headers)
        })
    })
}

/// `customEndpoint(model)?.contextWindow`: the window of a model of a custom endpoint, in tokens.
pub fn custom_endpoint_context_window(model: &str, providers: &[Value]) -> Option<u64> {
    providers.iter().find_map(|provider| {
        let id = text(provider, "id");
        let mut models = provider.get("models").and_then(Value::as_array)?.iter();
        models.find(|entry| composed_custom_model_id(id, text(entry, "id")) == model)?.get("contextWindow")?.as_u64()
    })
}

/// Every model id served by a custom endpoint, so a turn can re-check its current model (`customEndpoint(model)`).
pub fn custom_endpoint_model_ids(providers: &[Value]) -> Vec<String> {
    providers
        .iter()
        .flat_map(|provider| {
            let id = text(provider, "id");
            provider
                .get("models")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(move |entry| composed_custom_model_id(id, text(entry, "id")))
        })
        .collect()
}

/// `openCodeSignInMessage(customProviderCount)`.
pub fn opencode_sign_in_message(custom_providers: usize) -> String {
    if custom_providers == 0 {
        return "OpenCode listed no model. Add an OpenCode Go key to continue.".to_string();
    }
    "OpenCode could not start a session. Check your custom provider's base URL and API key, or add an OpenCode Go key if you also use OpenCode's own models.".to_string()
}

const AGENT_DEFAULTS: [(&str, &str); 3] =
    [("question", "deny"), ("opencode_list_mcp_resources", "deny"), ("opencode_read_mcp_resource", "deny")];
const APPROVAL_TOOLS: [(&str, &[&str]); 2] = [("bash", &["bash", "shell"]), ("edit", &["edit", "write", "patch"])];
const SKILL_DEFAULTS: [(&str, &str); 2] = [("report", "deny"), ("opencode", "deny")];
const GLOBAL_CONFIG_FILES: [&str; 3] = ["config.json", "opencode.json", "opencode.jsonc"];
const DEFAULTS_FILE: &str = "codebot-agent-defaults.json";
const APPROVAL_DEFAULTS_FILE: &str = "codebot-agent-approval-defaults.json";

#[derive(Default)]
struct UserRules {
    tools: Vec<String>,
    skills: Vec<String>,
    web_search: bool,
    all_tools: bool,
}

fn matches(pattern: &str, name: &str) -> bool {
    let mut source = String::from("^");
    for letter in pattern.chars() {
        match letter {
            '*' => source.push_str(".*"),
            '?' => source.push('.'),
            other => source.push_str(&regex::escape(&other.to_string())),
        }
    }
    source.push('$');
    regex::Regex::new(&source).is_ok_and(|pattern| pattern.is_match(name))
}

/// `stripJsonc`: comments and trailing commas out, strings kept.
fn strip_jsonc(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut index = 0;
    while index < chars.len() {
        let letter = chars[index];
        if letter == '"' {
            let mut end = index + 1;
            while end < chars.len() && chars[end] != '"' {
                end += if chars[end] == '\\' { 2 } else { 1 };
            }
            let stop = (end + 1).min(chars.len());
            out.extend(&chars[index..stop]);
            index = end + 1;
        } else if letter == '/' && chars.get(index + 1) == Some(&'/') {
            while index < chars.len() && chars[index] != '\n' {
                index += 1;
            }
        } else if letter == '/' && chars.get(index + 1) == Some(&'*') {
            let rest: String = chars[index + 2..].iter().collect();
            index = match rest.find("*/") {
                Some(at) => index + 2 + rest[..at].chars().count() + 2,
                None => chars.len(),
            };
        } else {
            out.push(letter);
            index += 1;
        }
    }
    let trailing = regex::Regex::new(r",(\s*[}\]])").expect("trailing comma pattern");
    let mut result = String::new();
    let mut outside = String::new();
    let mut in_string = false;
    let mut escaped = false;
    for letter in out.chars() {
        if in_string {
            result.push(letter);
            if escaped {
                escaped = false;
            } else if letter == '\\' {
                escaped = true;
            } else if letter == '"' {
                in_string = false;
            }
            continue;
        }
        if letter == '"' {
            result.push_str(&trailing.replace_all(&outside, "$1"));
            outside.clear();
            result.push(letter);
            in_string = true;
        } else {
            outside.push(letter);
        }
    }
    result.push_str(&trailing.replace_all(&outside, "$1"));
    result
}

fn collect_rules(config: &Value, rules: &mut UserRules) -> Option<()> {
    let add_tool = |pattern: &str, rules: &mut UserRules| {
        if pattern == "*" { rules.all_tools = true } else { rules.tools.push(pattern.to_string()) }
    };
    match config.get("permission") {
        None => {}
        Some(Value::String(_)) => rules.all_tools = true,
        Some(Value::Object(permission)) => {
            for (tool, rule) in permission {
                if tool != "skill" {
                    if !(rule.is_string() || rule.as_object().is_some_and(|map| map.values().all(Value::is_string))) {
                        return None;
                    }
                    add_tool(tool, rules);
                } else if rule.is_string() {
                    rules.skills.push("*".into());
                } else {
                    rules.skills.extend(rule.as_object()?.keys().cloned());
                }
            }
        }
        Some(_) => return None,
    }
    if let Some(list) = config.get("permissions") {
        for rule in list.as_array()? {
            let action = rule.get("action")?.as_str()?;
            if action != "skill" {
                add_tool(action, rules);
            } else {
                rules.skills.push(rule.get("resource").and_then(Value::as_str).unwrap_or("*").to_string());
            }
        }
    }
    if let Some(tools) = config.get("tools") {
        for (tool, on) in tools.as_object()? {
            on.as_bool()?;
            add_tool(tool, rules);
        }
    }
    Some(())
}

fn global_config_folders(env: &Env, home: &Path) -> Vec<PathBuf> {
    let value = |name: &str| env.get(name).map(|value| value.trim().to_string()).filter(|value| !value.is_empty());
    let mut folders = vec![value("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".config")).join("opencode")];
    if let Some(folder) = value("OPENCODE_CONFIG_DIR").map(PathBuf::from)
        && !folders.contains(&folder)
    {
        folders.push(folder);
    }
    folders
}

fn read_user_rules(env: &Env, home: &Path) -> Option<UserRules> {
    let mut rules = UserRules::default();
    for folder in global_config_folders(env, home) {
        for name in GLOBAL_CONFIG_FILES {
            let Ok(text) = std::fs::read_to_string(folder.join(name)) else { continue };
            let config: Value = serde_json::from_str(&strip_jsonc(&text)).ok()?;
            if !config.is_object() {
                return None;
            }
            collect_rules(&config, &mut rules)?;
            if config.get("websearch").is_some() {
                rules.web_search = true;
            }
            for key in ["agent", "agents"] {
                if let Some(agents) = config.get(key) {
                    for agent in agents.as_object()?.values() {
                        collect_rules(agent, &mut rules)?;
                    }
                }
            }
        }
    }
    Some(rules)
}

fn defaults_layer(rules: &UserRules, web_search: bool, asks_before_changes: bool) -> Option<Value> {
    let named = |patterns: &[String], name: &str| patterns.iter().any(|pattern| matches(pattern, name));
    let mut tools = Map::new();
    for (tool, action) in AGENT_DEFAULTS {
        if !named(&rules.tools, tool) {
            tools.insert(tool.into(), json!(action));
        }
    }
    if asks_before_changes && !rules.all_tools {
        for (tool, names) in APPROVAL_TOOLS {
            if !names.iter().any(|name| named(&rules.tools, name)) {
                tools.insert(tool.into(), json!("ask"));
            }
        }
    }
    let skill: Map<String, Value> =
        SKILL_DEFAULTS.iter().filter(|(id, _)| !named(&rules.skills, id)).map(|(id, action)| (id.to_string(), json!(action))).collect();
    let has_rules = !tools.is_empty() || !skill.is_empty();
    if !has_rules && !web_search {
        return None;
    }
    let mut layer = Map::new();
    if has_rules {
        if !skill.is_empty() {
            tools.insert("skill".into(), Value::Object(skill));
        }
        layer.insert("permission".into(), Value::Object(tools));
    }
    if web_search {
        layer.insert("websearch".into(), json!({ "provider": "random" }));
    }
    Some(Value::Object(layer))
}

/// `openCodeAgentDefaultsEnv(stateDirectory, env, cliVersion, approvals)`: the prompt rules file that the agent reads
/// (`OPENCODE_CONFIG`), written in the app's provider state folder. `confined`: the confined process asks no approval.
pub fn opencode_agent_defaults_env(state_directory: Option<&Path>, env: &Env, cli_version: &str, confined: bool) -> Vec<(String, String)> {
    let Some(state_directory) = state_directory else { return Vec::new() };
    if env.get("OPENCODE_CONFIG").is_some_and(|value| !value.trim().is_empty()) {
        return Vec::new();
    }
    let home = std::env::home_dir().unwrap_or_default();
    let Some(rules) = read_user_rules(env, &home) else { return Vec::new() };
    let major: u64 = cli_version.split(|c: char| !c.is_ascii_digit()).next().and_then(|digits| digits.parse().ok()).unwrap_or(0);
    let second_major = major >= 2;
    let web_search =
        second_major && !rules.web_search && has_opencode_web_search_answer(env, &home.to_string_lossy()) == Some(false);
    let asks_before_changes = second_major && !confined;
    let Some(layer) = defaults_layer(&rules, web_search, asks_before_changes) else { return Vec::new() };
    let folder = state_directory.join("opencode");
    let file = folder.join(if asks_before_changes { APPROVAL_DEFAULTS_FILE } else { DEFAULTS_FILE });
    let content = format!("{}\n", serde_json::to_string_pretty(&layer).unwrap_or_default());
    if std::fs::read_to_string(&file).ok().as_deref() != Some(content.as_str()) {
        let temporary = folder.join(format!("{}.{}.tmp", file.file_name().unwrap_or_default().to_string_lossy(), std::process::id()));
        let written = std::fs::create_dir_all(&folder)
            .and_then(|()| std::fs::write(&temporary, &content))
            .and_then(|()| std::fs::rename(&temporary, &file));
        if written.is_err() {
            return Vec::new();
        }
    }
    vec![("OPENCODE_CONFIG".into(), file.to_string_lossy().into_owned())]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_config_has_the_rules_the_key_and_the_endpoints() {
        let providers = vec![json!({
            "id": "local", "name": "Local", "baseUrl": "http://127.0.0.1:1234/v1", "apiKey": null,
            "models": [{ "id": "qwen", "name": "Qwen", "contextWindow": 8000 }], "headers": [],
        })];
        let config = opencode_config(ConfigBase::Agent, &providers, Some("k"));
        assert_eq!(config["provider"]["opencode-go"]["options"]["apiKey"], "k");
        assert_eq!(config["provider"]["local"]["npm"], COMPATIBLE_NPM);
        assert_eq!(config["provider"]["local"]["models"]["qwen"]["limit"]["output"], 4000);
        assert_eq!(custom_endpoint_context_window("local/qwen", &providers), Some(8000));
        assert_eq!(custom_endpoint_context_window("other/qwen", &providers), None);
        assert_eq!(config["agent"]["title"]["disable"], true);
        assert!(config.get("providers").is_none());
    }

    #[test]
    fn model_names_show_the_provider_name() {
        let providers = vec![json!({ "id": "local", "name": "Local" })];
        assert_eq!(opencode_model_name("local/qwen", "local/Qwen", &providers), "Local/Qwen");
        assert_eq!(opencode_model_name("opencode-go/x", "opencode-go/X", &[]), "OpenCode Go/X");
        assert_eq!(opencode_model_name("other/x", "other/X", &[]), "other/X");
    }

    #[test]
    fn jsonc_comments_and_trailing_commas_go() {
        let text = "{ // c\n \"a\": \"//x\", /* b */ \"t\": [1,], }";
        let value: Value = serde_json::from_str(&strip_jsonc(text)).expect("json");
        assert_eq!(value["a"], "//x");
    }
}
