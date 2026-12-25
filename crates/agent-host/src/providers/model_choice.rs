//! The model of a new agent: `src/backend/agent/model-choice.ts` (`creationModel`, `startingChoice`,
//! `runnableStartingChoice`, `modelUnavailableError`), the parts of `model-tools.ts` they use (`providerCanRun`,
//! `providerNotReadyText`), `developmentStartingModel` of `packages/contracts/src/development-defaults.ts`, and the
//! decision of `AgentService.#assignNewAgentModel` with `#startingChoice`, `#runnableStartingChoice` and
//! `#landOnStartingChoice` ([`new_agent_model_update`]).
//!
//! Models and status rows are the JSON of the TS types (`AgentModelOption`, `AgentProviderStatus`).
use crate::contracts::default_provider_model;
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::texts::{Param, text, text_with};
use serde_json::{Map, Value};

/// `ModelChoice`.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelChoice {
    pub provider: String,
    pub model: Value,
}

/// `ProviderPreference`.
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderPreference {
    pub provider: String,
    pub model: Option<String>,
}

/// `PICKER_PROVIDERS`: the providers of the model picker by `pickerOrder` (no `acp`).
pub const PICKER_PROVIDERS: [&str; 17] = [
    "claude",
    "codex",
    "grok",
    "opencode",
    "antigravity",
    "cursor",
    "cline",
    "kimi",
    "devin",
    "copilot",
    "mistral",
    "pi",
    "muse",
    "inception",
    "deepseek",
    "openrouter",
    "hermes",
];

/// `DEFAULT_AGENT_PROVIDER`.
const DEFAULT_AGENT_PROVIDER: &str = "codex";

/// `newAgentModelFamily` of the descriptors that have one: provider, model, id prefix.
const NEW_AGENT_MODEL_FAMILIES: [(&str, &str, &str); 1] = [("claude", "claude-opus-5-6", "claude-opus-")];

/// `DEVELOPMENT_DEFAULTS`: provider, model, reasoning effort.
const DEVELOPMENT_DEFAULTS: [(&str, &str, &str); 2] =
    [("claude", "claude-haiku-5-5", "medium"), ("opencode", "opencode/beam-free", "medium")];

/// `CUSTOM_AGENT_ID_PATTERN` and `AGENT_IDS_RESERVED_AT_RELEASE` (`isCustomAgentId`).
fn is_custom_agent_id(value: &str) -> bool {
    let bytes = value.as_bytes();
    let pattern = !bytes.is_empty()
        && bytes.len() <= 40
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes.iter().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-');
    pattern && !["codex", "claude", "grok", "opencode", "antigravity", "acp", "custom"].contains(&value)
}

/// `customAgentIdOfModel(model)`.
pub fn custom_agent_id_of_model(model: &str) -> Option<&str> {
    let slash = model.find('/')?;
    if slash == 0 {
        return None;
    }
    let id = &model[..slash];
    is_custom_agent_id(id).then_some(id)
}

fn text_of<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn is_provider(model: &Value, provider: &str) -> bool {
    text_of(model, "provider") == Some(provider)
}

fn label(provider: &str) -> &'static str {
    super::drivers::provider_name(provider)
}

/// `leadingModel(provider, models)`.
fn leading_model<'a>(provider: &str, models: &'a [Value]) -> Option<&'a Value> {
    let (_, family, prefix) = NEW_AGENT_MODEL_FAMILIES.iter().find(|(id, _, _)| *id == provider)?;
    let own: Vec<&Value> = models.iter().filter(|model| is_provider(model, provider)).collect();
    let id = |model: &&Value| text_of(model, "id").unwrap_or_default().to_string();
    // The newest Opus of the list leads, so a new Opus release is the default by itself.
    if provider == "claude"
        && let Some(at) =
            codebot_providers::models::newest_opus_index(own.iter().map(|model| text_of(model, "id").unwrap_or_default()))
    {
        return Some(own[at]);
    }
    own.iter()
        .find(|model| id(model) == *family)
        .or_else(|| own.iter().find(|model| id(model).starts_with(&format!("{family}["))))
        .or_else(|| own.iter().find(|model| id(model).starts_with(prefix)))
        .copied()
}

/// `newAgentModel(provider, models)`.
pub fn new_agent_model<'a>(provider: &str, models: &'a [Value]) -> Option<&'a Value> {
    leading_model(provider, models).or_else(|| {
        let default = default_provider_model(provider);
        models.iter().find(|model| is_provider(model, provider) && text_of(model, "id") == Some(default))
    })
}

fn first_of<'a>(provider: &str, models: &'a [Value]) -> Option<&'a Value> {
    models.iter().find(|model| is_provider(model, provider))
}

fn preferred_model<'a>(provider: &str, models: &'a [Value], preference: &ProviderPreference) -> Option<&'a Value> {
    let wanted = preference.model.as_deref()?;
    if provider != preference.provider {
        return None;
    }
    models.iter().find(|model| is_provider(model, provider) && text_of(model, "id") == Some(wanted))
}

/// `startingModel(provider, models, preference)`.
pub fn starting_model<'a>(provider: &str, models: &'a [Value], preference: &ProviderPreference) -> Option<&'a Value> {
    preferred_model(provider, models, preference)
        .or_else(|| {
            let default = default_provider_model(provider);
            models.iter().find(|model| is_provider(model, provider) && text_of(model, "id") == Some(default))
        })
        .or_else(|| first_of(provider, models))
}

/// `newAgentStartingModel(provider, models, preference)`.
pub fn new_agent_starting_model<'a>(
    provider: &str,
    models: &'a [Value],
    preference: &ProviderPreference,
) -> Option<&'a Value> {
    preferred_model(provider, models, preference)
        .or_else(|| new_agent_model(provider, models))
        .or_else(|| first_of(provider, models))
}

fn status_row<'a>(provider: &str, providers: &'a [Value]) -> Option<&'a Value> {
    providers.iter().find(|row| text_of(row, "id") == Some(provider))
}

fn row_off(row: Option<&Value>) -> bool {
    row.and_then(|row| row.get("off")).is_some_and(|off| match off {
        Value::Bool(flag) => *flag,
        Value::Null => false,
        _ => true,
    })
}

/// `providerCanRun(provider, statuses)`.
pub fn provider_can_run(provider: &str, providers: &[Value]) -> bool {
    let Some(row) = status_row(provider, providers) else { return true };
    if provider == "acp" {
        return true;
    }
    !row_off(Some(row)) && matches!(text_of(row, "state"), Some("available" | "checking" | "not-started"))
}

/// `workflowProvider(starting, preference, providers, models)`: a step without a chosen model does not wait for the
/// built-in default provider when that one cannot run.
pub fn workflow_provider(starting: &str, preference: &ProviderPreference, providers: &[Value], models: &[Value]) -> String {
    if starting != DEFAULT_AGENT_PROVIDER || !built_in_default(preference) || provider_can_run(starting, providers) {
        return starting.to_string();
    }
    let runs = |provider: &&str| {
        status_row(provider, providers).is_some_and(|row| text_of(row, "state") == Some("available"))
            && models.iter().any(|model| is_provider(model, provider))
    };
    PICKER_PROVIDERS.iter().copied().find(runs).unwrap_or(starting).to_string()
}

/// `providerNotReadyText(model, provider, row)`.
pub fn provider_not_ready_text(model: &str, provider: &str, row: Option<&Value>) -> String {
    let params = [("model", Param::Text(model)), ("provider", Param::Text(provider))];
    if row_off(row) {
        return text_with("error.agent.modelProviderNotConnected", &params);
    }
    let key = match row.and_then(|row| text_of(row, "state")) {
        Some("sign-in-required") => "error.agent.modelProviderSignInRequired",
        Some("not-installed") => "error.agent.modelProviderNotInstalled",
        Some("outdated") => "error.agent.modelProviderOutdated",
        _ => "error.agent.modelProviderNotConnected",
    };
    text_with(key, &params)
}

/// `modelUnavailableError(model, provider, models, providers)` (an `AgentSettingsRefused`, a plain `Error`).
pub fn model_unavailable_error(model: &str, provider: Option<&str>, models: &[Value], providers: &[Value]) -> AgentError {
    let Some(provider) = provider else { return AgentError::new(text("error.agent.modelUnavailable")) };
    let custom_agent_id = if provider == "acp" { custom_agent_id_of_model(model) } else { None };
    let name = custom_agent_id.unwrap_or_else(|| label(provider));
    let row = status_row(provider, providers);
    if row.and_then(|row| text_of(row, "state")) != Some("available") {
        return AgentError::new(provider_not_ready_text(model, name, row));
    }
    let listed = models.iter().any(|candidate| {
        is_provider(candidate, provider)
            && (custom_agent_id.is_none()
                || custom_agent_id_of_model(text_of(candidate, "id").unwrap_or_default()) == custom_agent_id)
    });
    let params = [("model", Param::Text(model)), ("provider", Param::Text(name))];
    if listed {
        return AgentError::new(text_with("error.agent.modelNotInProviderList", &params));
    }
    match row.and_then(|row| text_of(row, "lastError")).filter(|detail| !detail.is_empty()) {
        Some(detail) => AgentError::new(text_with(
            "error.agent.modelListEmpty",
            &[("model", Param::Text(model)), ("provider", Param::Text(name)), ("detail", Param::Text(detail))],
        )),
        None => AgentError::new(text_with("error.agent.modelListEmptyNoError", &params)),
    }
}

/// `creationModel(input, models, providers)`: the model that a new agent asked for, `None` when it asked for none.
pub fn creation_model(input: &Map<String, Value>, models: &[Value], providers: &[Value]) -> AgentResult<Option<ModelChoice>> {
    let provider = input.get("provider").and_then(Value::as_str);
    let requested = input.get("model").and_then(Value::as_str);
    if provider.is_none() && requested.is_none() {
        return Ok(None);
    }
    if let Some(requested) = requested {
        let Some(model) = models.iter().find(|candidate| {
            text_of(candidate, "id") == Some(requested) && provider.is_none_or(|provider| is_provider(candidate, provider))
        }) else {
            return Err(model_unavailable_error(requested, provider, models, providers));
        };
        let model_provider = text_of(model, "provider").unwrap_or_default();
        if provider.is_some_and(|provider| provider != model_provider) {
            return Err(AgentError::new(text("error.agent.modelProviderMismatch")));
        }
        return Ok(Some(ModelChoice { provider: model_provider.to_string(), model: model.clone() }));
    }
    let Some(provider) = provider else { return Ok(None) };
    let Some(model) = new_agent_model(provider, models).or_else(|| first_of(provider, models)) else {
        return Err(AgentError::new(text_with("error.provider.noModelNamed", &[("provider", Param::Text(label(provider)))])));
    };
    Ok(Some(ModelChoice { provider: provider.to_string(), model: model.clone() }))
}

fn built_in_default(preference: &ProviderPreference) -> bool {
    preference.provider == DEFAULT_AGENT_PROVIDER && preference.model.is_none()
}

/// `developmentDefaultsApply(preference, developmentDefaults)`.
pub fn development_defaults_apply(preference: &ProviderPreference, development_defaults: bool) -> bool {
    development_defaults && built_in_default(preference)
}

fn efforts(model: &Value) -> Vec<&str> {
    model
        .get("supportedReasoningEfforts")
        .and_then(Value::as_array)
        .map(|efforts| efforts.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

/// `developmentStartingModel({ enabled, models, providerAvailable })`.
pub fn development_starting_model(
    enabled: bool,
    models: &[Value],
    provider_available: &dyn Fn(&str) -> bool,
) -> Option<ModelChoice> {
    if !enabled {
        return None;
    }
    for (provider, id, effort) in DEVELOPMENT_DEFAULTS {
        let Some(listed) = models.iter().find(|model| is_provider(model, provider) && text_of(model, "id") == Some(id))
        else {
            continue;
        };
        if !provider_available(provider) {
            continue;
        }
        let mut model = listed.clone();
        if efforts(listed).contains(&effort)
            && let Value::Object(record) = &mut model
        {
            record.insert("defaultReasoningEffort".into(), Value::String(effort.to_string()));
        }
        return Some(ModelChoice { provider: provider.to_string(), model });
    }
    None
}

/// `startingChoice(models, preference, { developmentDefaults, providerAvailable })`.
pub fn starting_choice(
    models: &[Value],
    preference: &ProviderPreference,
    development_defaults: bool,
    provider_available: &dyn Fn(&str) -> bool,
) -> Option<ModelChoice> {
    let development_start = development_defaults_apply(preference, development_defaults);
    if let Some(development) = development_starting_model(development_start, models, provider_available) {
        return Some(development);
    }
    let others = PICKER_PROVIDERS.iter().copied().filter(|provider| *provider != preference.provider);
    for provider in std::iter::once(preference.provider.as_str()).chain(others) {
        let chosen = provider == preference.provider && !development_start;
        if !chosen && !provider_available(provider) {
            continue;
        }
        if let Some(model) = new_agent_starting_model(provider, models, preference) {
            return Some(ModelChoice { provider: provider.to_string(), model: model.clone() });
        }
    }
    None
}

/// `runnableStartingChoice(models, preference, providers, context)`.
pub fn runnable_starting_choice(
    models: &[Value],
    preference: &ProviderPreference,
    providers: &[Value],
    development_defaults: bool,
    provider_available: &dyn Fn(&str) -> bool,
) -> Option<ModelChoice> {
    let starting = starting_choice(models, preference, development_defaults, provider_available)?;
    if provider_can_run(&starting.provider, providers) {
        return Some(starting);
    }
    for provider in PICKER_PROVIDERS {
        if provider == starting.provider || !provider_available(provider) {
            continue;
        }
        if let Some(model) = new_agent_starting_model(provider, models, preference) {
            return Some(ModelChoice { provider: provider.to_string(), model: model.clone() });
        }
    }
    Some(starting)
}

// ---------- the service's side (AgentService) ----------

/// `#preference()`.
pub fn preference(host: &AgentHost) -> ProviderPreference {
    let runtime = host.providers();
    ProviderPreference { provider: runtime.preferred_provider(), model: runtime.preferred_model() }
}

fn status_rows(host: &AgentHost) -> Vec<Value> {
    host.providers().status().get("providers").and_then(Value::as_array).cloned().unwrap_or_default()
}

/// `#providerAvailable(provider)`.
pub fn provider_available(host: &AgentHost, provider: &str) -> bool {
    status_rows(host).iter().any(|row| text_of(row, "id") == Some(provider) && text_of(row, "state") == Some("available"))
}

/// `#startingModels()`: the available models that the user did not hide.
pub fn starting_models(host: &AgentHost) -> Vec<Value> {
    let visibility = host.providers().model_visibility();
    crate::status::list_models(host)
        .into_iter()
        .filter(|model| {
            let provider = text_of(model, "provider").unwrap_or_default();
            let id = text_of(model, "id").unwrap_or_default();
            !visibility.hidden_in(provider).is_some_and(|hidden| hidden.contains(id))
        })
        .collect()
}

/// `#startingChoice()`.
pub fn host_starting_choice(host: &AgentHost) -> Option<ModelChoice> {
    let available = |provider: &str| provider_available(host, provider);
    starting_choice(&starting_models(host), &preference(host), host.providers().development_defaults(), &available)
}

/// The provider of a workflow step that has no provider and no model.
pub fn host_workflow_provider(host: &AgentHost, starting: String) -> String {
    workflow_provider(&starting, &preference(host), &status_rows(host), &crate::status::list_models(host))
}

/// The model of a side turn (web search, voice, a picture): the provider's default model with its low effort.
pub fn side_model(host: &AgentHost, provider: &str) -> Option<Value> {
    let models = crate::status::list_models(host);
    let default = default_provider_model(provider);
    let mut model = models
        .iter()
        .find(|model| is_provider(model, provider) && text_of(model, "id") == Some(default))
        .or_else(|| starting_model(provider, &models, &preference(host)))?
        .clone();
    let is_low = |effort: &Value| effort == "low" || effort.get("reasoningEffort").is_some_and(|effort| effort == "low");
    if model.get("supportedReasoningEfforts").and_then(Value::as_array).is_some_and(|efforts| efforts.iter().any(is_low)) {
        model["defaultReasoningEffort"] = Value::from("low");
    }
    Some(model)
}

/// `#runnableStartingChoice()`.
pub fn host_runnable_starting_choice(host: &AgentHost) -> Option<ModelChoice> {
    let available = |provider: &str| provider_available(host, provider);
    runnable_starting_choice(
        &starting_models(host),
        &preference(host),
        &status_rows(host),
        host.providers().development_defaults(),
        &available,
    )
}

/// `agentProviderAccount(input)`: the account of the input, unless it is empty or the default one.
fn input_account(input: &Map<String, Value>) -> Option<String> {
    input
        .get("providerAccountId")
        .and_then(Value::as_str)
        .filter(|account| !account.is_empty() && *account != super::failover::DEFAULT_PROVIDER_ACCOUNT_ID)
        .map(str::to_string)
}

fn default_effort(model: &Value) -> Value {
    model.get("defaultReasoningEffort").cloned().unwrap_or(Value::Null)
}

/// The decision of `#assignNewAgentModel(agent, input, needsModel, startOnRunnableProvider)`: the `updateAgent` input
/// to apply to the new agent, `None` to keep it as it is. The caller runs it inside `endpoints.runExclusive` and
/// writes it with `store.updateAgent` (AGENT-STORE).
pub fn new_agent_model_update(
    host: &AgentHost,
    agent: &Map<String, Value>,
    input: &Map<String, Value>,
    needs_model: bool,
    start_on_runnable_provider: bool,
) -> AgentResult<Option<Map<String, Value>>> {
    let update = model_update_of_new_agent(host, agent, input, needs_model, start_on_runnable_provider)?;
    Ok(super::account_use::with_account_of_new_agents(host, agent, input, update))
}

fn model_update_of_new_agent(
    host: &AgentHost,
    agent: &Map<String, Value>,
    input: &Map<String, Value>,
    needs_model: bool,
    start_on_runnable_provider: bool,
) -> AgentResult<Option<Map<String, Value>>> {
    let agent_id = agent.get("id").cloned().unwrap_or(Value::Null);
    let runtime = host.providers();
    let requested = creation_model(input, &crate::status::list_models(host), &status_rows(host))?;
    if let Some(requested) = requested {
        runtime.require_provider_on(&requested.provider)?;
        let account = input_account(input);
        if let Some(account) = &account
            && !runtime.has_provider_account(&requested.provider, account)
        {
            return Err(AgentError::new(text_with(
                "error.provider.accountNotFound",
                &[("provider", Param::Text(label(&requested.provider)))],
            )));
        }
        let development = development_starting_model(
            development_defaults_apply(&preference(host), runtime.development_defaults()),
            std::slice::from_ref(&requested.model),
            &|_| true,
        );
        let wanted = input.get("reasoningEffort").and_then(Value::as_str);
        let effort = match wanted {
            Some(effort) if efforts(&requested.model).contains(&effort) => Value::String(effort.to_string()),
            _ => default_effort(development.as_ref().map_or(&requested.model, |choice| &choice.model)),
        };
        let mut update = Map::new();
        update.insert("agentId".into(), agent_id);
        update.insert("provider".into(), Value::String(requested.provider.clone()));
        update.insert("model".into(), requested.model.get("id").cloned().unwrap_or(Value::Null));
        update.insert("reasoningEffort".into(), effort);
        if let Some(account) = account {
            update.insert("providerAccountId".into(), Value::String(account));
        }
        return Ok(Some(update));
    }
    let starting =
        if start_on_runnable_provider { host_runnable_starting_choice(host) } else { host_starting_choice(host) };
    if let Some(starting) = starting {
        // `#landOnStartingChoice(agent, starting)`.
        if agent.get("provider").and_then(Value::as_str) == Some(starting.provider.as_str())
            && starting.model.get("id") == agent.get("model")
        {
            return Ok(None);
        }
        let mut update = Map::new();
        update.insert("agentId".into(), agent_id);
        update.insert("provider".into(), Value::String(starting.provider.clone()));
        update.insert("model".into(), starting.model.get("id").cloned().unwrap_or(Value::Null));
        update.insert("reasoningEffort".into(), default_effort(&starting.model));
        return Ok(Some(update));
    }
    runtime.require_provider_on(agent.get("provider").and_then(Value::as_str).unwrap_or_default())?;
    if needs_model {
        let provider = preference(host).provider;
        return Err(AgentError::new(text_with(
            "error.agent.noStartingModelInSettings",
            &[("provider", Param::Text(label(&provider)))],
        )));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn model(provider: &str, id: &str) -> Value {
        json!({
            "provider": provider, "id": id, "name": id,
            "defaultReasoningEffort": "low", "supportedReasoningEfforts": ["low", "medium"],
        })
    }

    #[test]
    fn a_new_agent_starts_on_the_leading_or_the_default_model() {
        let models = vec![model("claude", "claude-sonnet-5"), model("claude", "claude-opus-5-5[1m]"), model("codex", "gpt-6-luna")];
        assert_eq!(text_of(new_agent_model("claude", &models).unwrap(), "id"), Some("claude-opus-5-5[1m]"));
        assert_eq!(text_of(new_agent_model("codex", &models).unwrap(), "id"), Some("gpt-6-luna"));
        assert!(new_agent_model("grok", &models).is_none());
    }

    #[test]
    fn a_new_agent_starts_on_the_newest_opus() {
        let models = vec![
            model("claude", "claude-opus-5-5"),
            model("claude", "claude-opus-5-6[1m]"),
            model("claude", "claude-opus-5-6"),
            model("claude", "claude-haiku-5-5"),
        ];
        assert_eq!(text_of(new_agent_model("claude", &models).unwrap(), "id"), Some("claude-opus-5-6"));
    }

    #[test]
    fn the_requested_model_must_be_listed() {
        let models = vec![model("codex", "gpt-6-luna")];
        let rows = vec![json!({ "id": "codex", "state": "available" }), json!({ "id": "grok", "state": "sign-in-required" })];
        let input = |value: Value| value.as_object().cloned().unwrap();
        assert_eq!(creation_model(&input(json!({})), &models, &rows).unwrap(), None);
        let chosen = creation_model(&input(json!({ "model": "gpt-6-luna" })), &models, &rows).unwrap().unwrap();
        assert_eq!(chosen.provider, "codex");
        let refused = creation_model(&input(json!({ "provider": "grok", "model": "grok-4.7" })), &models, &rows).unwrap_err();
        assert_eq!(refused.message, provider_not_ready_text("grok-4.7", "Grok", rows.get(1)));
        let none = creation_model(&input(json!({ "model": "x" })), &models, &rows).unwrap_err();
        assert_eq!(none.message, text("error.agent.modelUnavailable"));
    }

    #[test]
    fn development_defaults_pick_their_effort() {
        let models = vec![model("claude", "claude-haiku-5-5"), model("codex", "gpt-6-luna")];
        let preference = ProviderPreference { provider: "codex".into(), model: None };
        let chosen = starting_choice(&models, &preference, true, &|_| true).unwrap();
        assert_eq!(chosen.provider, "claude");
        assert_eq!(chosen.model["defaultReasoningEffort"], "medium");
        let plain = starting_choice(&models, &preference, false, &|_| false).unwrap();
        assert_eq!(plain.provider, "codex");
    }

    #[test]
    fn a_workflow_step_moves_off_a_default_provider_that_cannot_run() {
        let models = vec![model("codex", "gpt-6-luna"), model("claude", "claude-opus-5-5")];
        let rows = |codex: &str| vec![json!({ "id": "codex", "state": codex }), json!({ "id": "claude", "state": "available" })];
        let built_in = ProviderPreference { provider: "codex".into(), model: None };
        assert_eq!(workflow_provider("codex", &built_in, &rows("sign-in-required"), &models), "claude");
        assert_eq!(workflow_provider("codex", &built_in, &rows("available"), &models), "codex");
        assert_eq!(workflow_provider("codex", &built_in, &rows("sign-in-required"), &models[..1]), "codex");
        let chosen = ProviderPreference { provider: "codex".into(), model: Some("gpt-6-luna".into()) };
        assert_eq!(workflow_provider("codex", &chosen, &rows("sign-in-required"), &models), "codex");
    }

    #[test]
    fn a_runnable_start_moves_off_a_provider_that_cannot_run() {
        let models = vec![model("codex", "gpt-6-luna"), model("claude", "claude-opus-5-5")];
        let preference = ProviderPreference { provider: "codex".into(), model: None };
        let rows = vec![json!({ "id": "codex", "state": "sign-in-required" }), json!({ "id": "claude", "state": "available" })];
        let chosen = runnable_starting_choice(&models, &preference, &rows, false, &|provider| provider == "claude").unwrap();
        assert_eq!(chosen.provider, "claude");
    }
}
