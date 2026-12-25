//! `list_models` (`listModelsPayload` of `model-tools.ts`): the models that each provider lists, its accounts, the
//! models that the user turned off, and the models of the custom endpoints.
use super::super::env::{Res, ToolEnv};
use super::super::host_env::HostEnv;
use super::{
    FIX_IN, Hooks, NEEDS_USER_STATES, SHORT_LIST_LENGTH, is_provider, label, list_models_schema, parse, provider_default, s, short_list, sv,
    tool_model, truthy_text,
};
use crate::contracts::AGENT_PROVIDERS;
use crate::custom_endpoints::ListedEndpoint;
use crate::providers::model_choice::provider_can_run;
use codebot_runtime::tools::tool_text;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

const QUERY_RESULT_LIMIT: usize = 20;
const OPENROUTER_NO_MATCH_REASON: &str = "OpenRouter lists only the models that the privacy, provider and guardrail settings of the key's account on openrouter.ai allow. The user changes them on openrouter.ai.";

struct Catalog {
    models: Vec<Value>,
    statuses: Vec<Value>,
    accounts: HashMap<&'static str, Vec<Value>>,
    hidden: HashMap<&'static str, HashSet<String>>,
    endpoints: Vec<ListedEndpoint>,
    in_use: Vec<(String, String)>,
}

struct Query<'a> {
    provider: Option<&'a str>,
    words: Vec<String>,
}

impl Query<'_> {
    fn asks_for(&self, provider: &str) -> bool {
        self.provider.is_none_or(|asked| asked == provider)
    }

    fn matches(&self, model: &Value) -> bool {
        let text = format!("{} {}", sv(model, "id"), sv(model, "name")).to_lowercase();
        self.words.iter().all(|word| text.contains(word.as_str()))
    }
}

pub(super) fn list_models(env: &HostEnv, params: &Value, sender: &str) -> Res<Value> {
    let args = parse(&list_models_schema(), params, false)?;
    let hooks = Hooks { env };
    let mut in_use = Vec::new();
    for agent in hooks.list_agents()? {
        in_use.push((sv(&agent, "provider"), sv(&agent, "model")));
        for choice in agent.pointer("/backupModels/order").and_then(Value::as_array).cloned().unwrap_or_default() {
            in_use.push((sv(&choice, "provider"), sv(&choice, "model")));
        }
        for key in ["pendingRuntime", "usageLimitReturn"] {
            if let Some(choice) = agent.get(key).filter(|c| c.is_object()) {
                in_use.push((sv(choice, "provider"), sv(choice, "model")));
            }
        }
    }
    let host = env.host();
    let visibility = host.providers().model_visibility();
    let catalog = Catalog {
        models: hooks.list_models(),
        statuses: hooks.statuses(),
        accounts: AGENT_PROVIDERS.iter().filter_map(|id| Some((*id, hooks.accounts(id, sender)?))).collect(),
        hidden: AGENT_PROVIDERS.iter().filter_map(|id| Some((*id, visibility.hidden_in(id)?))).collect(),
        endpoints: crate::custom_endpoints::listed(host),
        in_use,
    };
    let words = s(&args, "query").map(|query| query.to_lowercase().split_whitespace().map(str::to_string).collect()).unwrap_or_default();
    let query = Query { provider: s(&args, "provider"), words };
    let payload = list_models_payload(&catalog, &host.providers().preferred_provider(), &query);
    Ok(tool_text(&env.redact_text(&payload.to_string())))
}

fn empty_catalog_message(provider: &str) -> String {
    if provider == "muse" {
        return "Muse is signed in, but Muse sent no models for this account. Muse may not be available in the country where this agent runs, or this account may have no access to Muse models. The provider settings cannot fix this. Choose a model from another provider.".into();
    }
    format!("{} is ready, but it lists no models now. Choose a model from another provider.", label(provider))
}

impl Catalog {
    fn turned_off(&self, model: &Value) -> bool {
        let (provider, id) = (s(model, "provider").unwrap_or_default(), s(model, "id").unwrap_or_default());
        self.hidden.get(provider).is_some_and(|hidden| hidden.contains(id)) && !self.in_use.iter().any(|(p, m)| p == provider && m == id)
    }
}

/// `turnedOffModels(provider, off)`.
fn turned_off_models(provider: &str, off: &[&Value]) -> Value {
    let listed: Vec<String> = off.iter().take(SHORT_LIST_LENGTH).map(|model| sv(model, "id")).collect();
    let mut out = Map::new();
    let omitted = off.len() - listed.len();
    out.insert("models".into(), json!(listed));
    if omitted > 0 {
        out.insert("omittedModels".into(), json!(omitted));
    }
    let reason = format!(
        "These models are turned off, so the model picker does not show them. An admin turns them on in {FIX_IN} > {} > Models.",
        label(provider)
    );
    out.insert("reason".into(), json!(reason));
    Value::Object(out)
}

fn account_row(account: &Value, query: &Query<'_>) -> Value {
    let mut out = Map::new();
    for key in ["id", "label", "state"] {
        out.insert(key.into(), account.get(key).cloned().unwrap_or(Value::Null));
    }
    let models = account.get("models").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    let extra: Vec<Value> = models.iter().filter(|model| query.matches(model)).map(tool_model).collect();
    if !extra.is_empty() {
        out.insert("models".into(), Value::Array(extra));
    }
    Value::Object(out)
}

fn provider_rows(catalog: &Catalog, query: &Query<'_>) -> Vec<Value> {
    let mut result_room = QUERY_RESULT_LIMIT;
    let mut rows = Vec::new();
    for id in AGENT_PROVIDERS.iter().copied().filter(|id| query.asks_for(id)) {
        let Some(fallback) = provider_default(id, &catalog.models) else { continue };
        if !provider_can_run(id, &catalog.statuses) {
            continue;
        }
        let (off, own): (Vec<&Value>, Vec<&Value>) =
            catalog.models.iter().filter(|model| is_provider(model, id)).partition(|model| catalog.turned_off(model));
        let candidates: Vec<&Value> = own.iter().copied().filter(|model| query.matches(model)).collect();
        let listed: Vec<&Value> = if query.words.is_empty() {
            let used = catalog.in_use.iter().filter(|(provider, _)| provider == id).map(|(_, model)| model.clone());
            short_list(&own, &std::iter::once(sv(fallback, "id")).chain(used).collect::<Vec<_>>())
        } else {
            let taken: Vec<&Value> = candidates.iter().copied().take(result_room).collect();
            result_room -= taken.len();
            taken
        };
        let mut row = Map::new();
        row.insert("provider".into(), json!(id));
        row.insert("defaultModel".into(), fallback.get("id").cloned().unwrap_or(Value::Null));
        row.insert("models".into(), Value::Array(listed.iter().map(|model| tool_model(model)).collect()));
        let omitted = candidates.len().saturating_sub(listed.len());
        if omitted > 0 {
            row.insert("omittedModels".into(), json!(omitted));
        }
        let off: Vec<&Value> = off.into_iter().filter(|model| query.matches(model)).collect();
        if !off.is_empty() {
            row.insert("turnedOffModels".into(), turned_off_models(id, &off));
        }
        if id == "openrouter" && !query.words.is_empty() && candidates.is_empty() {
            row.insert("noMatchReason".into(), json!(OPENROUTER_NO_MATCH_REASON));
        }
        if let Some(accounts) = catalog.accounts.get(id) {
            row.insert("accounts".into(), Value::Array(accounts.iter().map(|account| account_row(account, query)).collect()));
        }
        rows.push(Value::Object(row));
    }
    rows
}

fn unavailable_rows(catalog: &Catalog, query: &Query<'_>, listed: &[Value]) -> Vec<Value> {
    let mut rows = Vec::new();
    for row in &catalog.statuses {
        let id = s(row, "id").unwrap_or_default();
        let off = row.get("off") == Some(&Value::Bool(true));
        let state = s(row, "state").unwrap_or_default();
        let wanted = match query.provider {
            None => !off && NEEDS_USER_STATES.contains(&state),
            Some(provider) => id == provider,
        };
        if !wanted || listed.iter().any(|listed| s(listed, "provider") == Some(id)) {
            continue;
        }
        let available = !off && state == "available";
        let ready = available && truthy_text(row.get("message")).is_none() && truthy_text(row.get("lastError")).is_none();
        let message = if ready {
            Some(empty_catalog_message(id))
        } else {
            let last_error = if available { truthy_text(row.get("lastError")) } else { None };
            truthy_text(row.get("message")).or(last_error).map(str::to_string)
        };
        let mut entry = Map::new();
        entry.insert("provider".into(), json!(id));
        entry.insert("state".into(), json!(state));
        if off {
            entry.insert("off".into(), json!(true));
        }
        if let Some(message) = message {
            entry.insert("message".into(), json!(message));
        }
        if !(ready && id == "muse") {
            entry.insert("fixIn".into(), json!(FIX_IN));
        }
        rows.push(Value::Object(entry));
    }
    rows
}

/// `customEndpointModels(endpoints, models, statuses, words, turnedOff)`.
fn endpoint_rows(catalog: &Catalog, query: &Query<'_>) -> Vec<Value> {
    let mut rows = Vec::new();
    for endpoint in catalog.endpoints.iter().filter(|endpoint| query.asks_for(&endpoint.harness)) {
        let runner = label(&endpoint.harness);
        let can_run = provider_can_run(&endpoint.harness, &catalog.statuses);
        let prefix = format!("{}/", endpoint.id);
        let all = catalog.models.iter().filter(|model| {
            can_run && is_provider(model, &endpoint.harness) && s(model, "id").is_some_and(|id| id.starts_with(&prefix))
        });
        let (off, own): (Vec<&Value>, Vec<&Value>) = all.partition(|model| catalog.turned_off(model));
        let message = if !can_run {
            Some(format!("{runner} runs this endpoint and cannot run now. The user fixes it in {FIX_IN}."))
        } else if endpoint.loading {
            Some(format!("{runner} reads the last change of this endpoint after its current task stops."))
        } else if off.is_empty() && own.is_empty() {
            Some(format!("{runner} lists no model of this endpoint. The user checks it in {FIX_IN} > Custom provider."))
        } else {
            None
        };
        let off: Vec<&Value> = off.into_iter().filter(|model| query.matches(model)).collect();
        let matching: Vec<&Value> = own.into_iter().filter(|model| query.matches(model)).collect();
        let listed: Vec<String> = matching.iter().take(SHORT_LIST_LENGTH).map(|model| sv(model, "id")).collect();
        if listed.is_empty() && message.is_none() && off.is_empty() {
            continue;
        }
        let omitted = matching.len() - listed.len();
        let mut row = Map::new();
        row.insert("id".into(), json!(endpoint.id));
        row.insert("name".into(), json!(endpoint.name));
        row.insert("provider".into(), json!(endpoint.harness));
        row.insert("models".into(), json!(listed));
        if omitted > 0 {
            row.insert("omittedModels".into(), json!(omitted));
        }
        if !off.is_empty() {
            row.insert("turnedOffModels".into(), turned_off_models(&endpoint.harness, &off));
        }
        if let Some(message) = message {
            row.insert("message".into(), json!(message));
        }
        rows.push(Value::Object(row));
    }
    rows
}

/// `listModelsPayload(models, preferredProvider, accounts, statuses, request)`.
fn list_models_payload(catalog: &Catalog, preferred: &str, query: &Query<'_>) -> Value {
    let providers = provider_rows(catalog, query);
    let unavailable = unavailable_rows(catalog, query, &providers);
    let endpoints = endpoint_rows(catalog, query);
    let mut payload = Map::new();
    payload.insert("preferredProvider".into(), json!(preferred));
    payload.insert("providers".into(), Value::Array(providers));
    if !unavailable.is_empty() {
        payload.insert("unavailableProviders".into(), Value::Array(unavailable));
    }
    if !endpoints.is_empty() {
        payload.insert("customProviders".into(), json!({ "settings": format!("{FIX_IN} > Custom provider"), "endpoints": endpoints }));
    }
    Value::Object(payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(provider: &str, id: &str) -> Value {
        json!({ "provider": provider, "id": id, "name": id, "defaultReasoningEffort": "low", "supportedReasoningEfforts": ["low"] })
    }

    fn catalog() -> Catalog {
        let models = vec![
            model("codex", "gpt-6"),
            model("codex", "gpt-old"),
            model("codex", "gpt-used"),
            model("opencode", "acme/fast"),
            model("opencode", "acme/off"),
        ];
        let hidden = HashMap::from([
            ("codex", HashSet::from(["gpt-old".to_string(), "gpt-used".to_string()])),
            ("opencode", HashSet::from(["acme/off".to_string()])),
        ]);
        let added = json!({ "id": "a1", "label": "Second", "email": "person@example.com", "state": "connected", "models": [model("codex", "gpt-pro")] });
        let endpoint = |id: &str, loading| ListedEndpoint { id: id.into(), name: id.to_uppercase(), harness: "opencode".into(), loading };
        Catalog {
            models,
            statuses: vec![json!({ "id": "codex", "state": "available" }), json!({ "id": "opencode", "state": "available" })],
            accounts: HashMap::from([("codex", vec![json!({ "id": "default", "label": "First", "state": "connected" }), added])]),
            hidden,
            endpoints: vec![endpoint("acme", false), endpoint("empty", false), endpoint("late", true)],
            in_use: vec![("codex".into(), "gpt-used".into())],
        }
    }

    fn listed(provider: Option<&str>, words: &[&str]) -> Value {
        list_models_payload(&catalog(), "codex", &Query { provider, words: words.iter().map(ToString::to_string).collect() })
    }

    #[test]
    fn the_accounts_of_a_provider_are_listed_with_their_own_models() {
        let codex = listed(Some("codex"), &[])["providers"][0].clone();
        assert_eq!(codex["accounts"][0], json!({ "id": "default", "label": "First", "state": "connected" }));
        assert_eq!((&codex["accounts"][1]["id"], &codex["accounts"][1]["models"][0]["id"]), (&json!("a1"), &json!("gpt-pro")));
        assert!(codex["accounts"][1].get("email").is_none(), "{codex}");
    }

    #[test]
    fn a_model_that_is_turned_off_is_named_but_not_offered_unless_an_agent_uses_it() {
        let codex = listed(Some("codex"), &[])["providers"][0].clone();
        let ids: Vec<&str> = codex["models"].as_array().unwrap().iter().filter_map(|model| model["id"].as_str()).collect();
        assert_eq!(ids, ["gpt-6", "gpt-used"]);
        assert_eq!(codex["turnedOffModels"]["models"], json!(["gpt-old"]));
        assert!(codex["turnedOffModels"]["reason"].as_str().unwrap().ends_with("Server settings > Providers > ChatGPT > Models."), "{codex}");
        assert!(codex.get("omittedModels").is_none(), "{codex}");
    }

    #[test]
    fn the_custom_providers_say_which_models_they_have_and_why_they_have_none() {
        let custom = listed(None, &[])["customProviders"].clone();
        assert_eq!(custom["settings"], "Server settings > Providers > Custom provider");
        let endpoints = custom["endpoints"].as_array().unwrap();
        assert_eq!((&endpoints[0]["models"], &endpoints[0]["turnedOffModels"]["models"]), (&json!(["acme/fast"]), &json!(["acme/off"])));
        assert!(endpoints[0].get("message").is_none(), "{custom}");
        assert!(endpoints[1]["message"].as_str().unwrap().contains("lists no model of this endpoint"), "{custom}");
        assert!(endpoints[2]["message"].as_str().unwrap().contains("after its current task stops"), "{custom}");
        assert!(listed(Some("codex"), &[]).get("customProviders").is_none());
        assert_eq!(listed(None, &["fast"])["customProviders"]["endpoints"][0]["models"], json!(["acme/fast"]));
    }
}
