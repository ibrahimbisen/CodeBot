use super::failover::{agent_model_choice, backup_order, ready_backup};
use super::model_choice::new_agent_model;
use super::runtime::provider_for_agent;
use crate::host::{AgentHost, ReportedError};
use serde_json::{Map, Value, json};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

const PARTIAL_LIST_AT_START: [&str; 4] = ["grok", "opencode", "mistral", "acp"];
const MODEL_VARIANT_PARTS: [&str; 9] = ["minimal", "low", "medium", "high", "xhigh", "max", "thinking", "latest", "preview"];
const REASONING_EFFORTS: [&str; 8] = ["none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra"];

fn id_of(model: &Value) -> &str {
    model.get("id").and_then(Value::as_str).unwrap_or_default()
}

fn efforts_of(model: &Value) -> Vec<&str> {
    model
        .get("supportedReasoningEfforts")
        .and_then(Value::as_array)
        .map(|efforts| {
            efforts
                .iter()
                .filter_map(|effort| effort.as_str().or_else(|| effort.get("reasoningEffort").and_then(Value::as_str)))
                .collect()
        })
        .unwrap_or_default()
}

fn effort_configurable(model: &Value) -> bool {
    model.get("reasoningEffortConfigurable") != Some(&Value::Bool(false))
}

fn split_parts(id: &str, separators: &[char]) -> Vec<String> {
    id.to_lowercase().split(|c| separators.contains(&c)).map(str::to_owned).collect()
}

fn is_version_part(part: &str) -> bool {
    let digits = part.strip_prefix('v').unwrap_or(part);
    digits.chars().next().is_some_and(|c| c.is_ascii_digit()) && digits.chars().all(|c| c.is_ascii_digit() || c == '.')
}

fn model_family(id: &str) -> Option<String> {
    let lower = id.trim().to_lowercase();
    let (base, window) = match lower.rfind('[') {
        Some(start) if lower.ends_with(']') && !lower[start + 1..lower.len() - 1].contains(']') => {
            (lower[..start].to_owned(), lower[start..].to_owned())
        }
        _ => (lower.clone(), String::new()),
    };
    let parts: Vec<String> = split_parts(&base, &['-', '_', '/'])
        .into_iter()
        .filter(|part| {
            part.chars().any(|c| c.is_ascii_lowercase()) && !MODEL_VARIANT_PARTS.contains(&part.as_str()) && !is_version_part(part)
        })
        .collect();
    (!parts.is_empty()).then(|| format!("{}{window}", parts.join("-")))
}

fn model_variant(id: &str) -> String {
    let mut parts: Vec<String> =
        split_parts(id, &['-', '_', '/']).into_iter().filter(|part| MODEL_VARIANT_PARTS.contains(&part.as_str())).collect();
    parts.sort();
    parts.join("-")
}

fn model_version(name: &str) -> Option<Vec<u64>> {
    let bytes = name.as_bytes();
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut i = 0;
    while i < bytes.len() {
        let glued = i > 0 && (bytes[i - 1].is_ascii_digit() || bytes[i - 1] == b'.');
        if bytes[i].is_ascii_digit() && !glued {
            let mut end = i;
            loop {
                while end < bytes.len() && bytes[end].is_ascii_digit() {
                    end += 1;
                }
                if end + 1 < bytes.len() && bytes[end] == b'.' && bytes[end + 1].is_ascii_digit() {
                    end += 1;
                } else {
                    break;
                }
            }
            let next = bytes.get(end).copied();
            let unit = next.is_some_and(|b| matches!(b.to_ascii_lowercase(), b'b' | b'k' | b'm' | b't'))
                && !bytes.get(end + 1).copied().is_some_and(is_word);
            let bad = next.is_some_and(|b| b.is_ascii_digit() || b == b'.') || unit;
            if !bad {
                return Some(name[i..end].split('.').map(|part| part.parse().unwrap_or(u64::MAX)).collect());
            }
        }
        i += 1;
    }
    None
}

fn compare_versions(left: &str, right: &str) -> Ordering {
    let (Some(a), Some(b)) = (model_version(left), model_version(right)) else {
        return model_version(left).is_none().cmp(&model_version(right).is_none());
    };
    for index in 0..a.len().max(b.len()) {
        let order = b.get(index).copied().unwrap_or(0).cmp(&a.get(index).copied().unwrap_or(0));
        if order.is_ne() {
            return order;
        }
    }
    Ordering::Equal
}

fn newest_of_family<'a>(models: &'a [Value], model_id: &str) -> Option<&'a Value> {
    let family = model_family(model_id)?;
    let variant = model_variant(model_id);
    let short_name = |model: &Value| {
        let name = model.get("name").and_then(Value::as_str).unwrap_or_default();
        name[name.rfind('/').map_or(0, |slash| slash + 1)..].to_owned()
    };
    let mut candidates: Vec<&Value> =
        models.iter().filter(|model| model_family(id_of(model)).as_deref() == Some(family.as_str())).collect();
    candidates.sort_by(|left, right| {
        compare_versions(&short_name(left), &short_name(right))
            .then_with(|| (model_variant(id_of(left)) != variant).cmp(&(model_variant(id_of(right)) != variant)))
    });
    candidates.first().copied()
}

fn effort_variant<'a>(models: &'a [Value], model_id: &str) -> Option<(&'a Value, String)> {
    models.iter().find_map(|model| {
        if !effort_configurable(model) {
            return None;
        }
        let suffix = model_id.strip_prefix(id_of(model))?.strip_prefix('-')?;
        efforts_of(model).into_iter().find(|effort| *effort == suffix).map(|effort| (model, effort.to_owned()))
    })
}

fn effort_in_model_id(model_id: &str) -> Option<String> {
    split_parts(model_id, &['-', '_']).into_iter().rev().find(|part| REASONING_EFFORTS.contains(&part.as_str()))
}

fn agent_models(host: &AgentHost, provider: &str, agent: &Value, models: &[Value]) -> Option<Vec<Value>> {
    let runtime = host.providers();
    let account = agent.get("providerAccountId").and_then(Value::as_str).unwrap_or_default();
    if !runtime.has_provider_account(provider, account) {
        return Some(models.to_vec());
    }
    let own = runtime.listed_account_models(provider, Some(account)).filter(|own| !own.is_empty())?;
    let mut listed = models.to_vec();
    listed.extend(own.into_iter().filter(|model| !models.iter().any(|known| id_of(known) == id_of(model))));
    Some(listed)
}

fn provider_models(host: &AgentHost, provider: &str) -> Vec<Value> {
    crate::status::list_models(host)
        .into_iter()
        .filter(|model| model.get("provider").and_then(Value::as_str) == Some(provider))
        .collect()
}

fn agents_off_list(host: &AgentHost, provider: &str, models: &[Value], agent_ids: Option<&HashSet<String>>) -> Vec<Value> {
    let Ok(store) = host.store() else { return Vec::new() };
    store
        .list()
        .into_iter()
        .map(Value::Object)
        .filter(|agent| {
            let id = agent.get("id").and_then(Value::as_str).unwrap_or_default();
            if provider_for_agent(agent) != provider || agent_ids.is_some_and(|ids| !ids.contains(id)) {
                return false;
            }
            let model_id = agent.get("model").and_then(Value::as_str).unwrap_or_default();
            agent_models(host, provider, agent, models).is_some_and(|listed| !listed.iter().any(|model| id_of(model) == model_id))
                && !host.endpoints().has_pending_move(host, agent)
        })
        .collect()
}

/// `moveAccountAgentsOffUnlistedModels(provider, accountId)`: holds the chain of the custom endpoints.
pub async fn move_account_agents_off_unlisted_models(host: &Arc<AgentHost>, provider: &str, account_id: &str) {
    if PARTIAL_LIST_AT_START.contains(&provider) {
        return;
    }
    let _chain = host.endpoints().exclusive().await;
    let Ok(store) = host.store() else { return };
    let ids: HashSet<String> = store
        .list()
        .into_iter()
        .map(Value::Object)
        .filter(|agent| {
            provider_for_agent(agent) == provider && agent.get("providerAccountId").and_then(Value::as_str) == Some(account_id)
        })
        .filter_map(|agent| agent.get("id").and_then(Value::as_str).map(str::to_owned))
        .collect();
    if !ids.is_empty() {
        move_agents_off_unlisted_models(host, provider, Some(&ids)).await;
    }
}

/// `moveAgentsOffModelsUnlistedTwice(provider)`: the caller holds the chain.
pub async fn move_agents_off_models_unlisted_twice(host: &Arc<AgentHost>, provider: &str) {
    let models = provider_models(host, provider);
    if models.is_empty() {
        return;
    }
    let unlisted: HashMap<String, String> = agents_off_list(host, provider, &models, None)
        .iter()
        .map(|agent| {
            let text = |key: &str| agent.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
            (text("id"), text("model"))
        })
        .collect();
    let twice = host.endpoints().unlisted_twice(host, provider, &unlisted);
    if !twice.is_empty() {
        move_agents_off_unlisted_models(host, provider, Some(&twice)).await;
    }
}

/// `moveAgentsOffUnlistedModels(provider, agentIds)`: the caller holds the chain.
pub async fn move_agents_off_unlisted_models(host: &Arc<AgentHost>, provider: &str, agent_ids: Option<&HashSet<String>>) {
    let models = provider_models(host, provider);
    let Some(provider_fallback) = new_agent_model(provider, &models).or(models.first()).cloned() else { return };
    for agent in agents_off_list(host, provider, &models, agent_ids) {
        let model_id = agent.get("model").and_then(Value::as_str).unwrap_or_default().to_owned();
        let listed = agent_models(host, provider, &agent, &models).unwrap_or_else(|| models.clone());
        Box::pin(move_agent(host, provider, &agent, &model_id, &listed, &provider_fallback)).await;
    }
}

async fn move_agent(host: &Arc<AgentHost>, provider: &str, agent: &Value, model_id: &str, listed: &[Value], provider_fallback: &Value) {
    let agent_id = agent.get("id").and_then(Value::as_str).unwrap_or_default().to_owned();
    let acp = provider == "acp";
    let variant = if acp { None } else { effort_variant(listed, model_id) };
    let family = if acp || variant.is_some() { None } else { newest_of_family(listed, model_id) };
    let nearest = variant.as_ref().map(|(model, _)| *model).or(family).or_else(|| {
        if !acp {
            return None;
        }
        let own = super::model_choice::custom_agent_id_of_model(model_id)?;
        listed.iter().find(|model| {
            super::model_choice::custom_agent_id_of_model(id_of(model)) == Some(own)
                && id_of(model).split_once('/').map(|(_, rest)| rest) != Some("default")
        })
    });
    if acp && nearest.is_none() {
        return;
    }
    let backup = if nearest.is_some() || acp {
        None
    } else {
        ready_backup(host, agent, &backup_order(agent))
            .map(|choice| crate::engine_routes::limits::move_input(host, &agent_id, &choice, agent.get("reasoningEffort")))
    };
    let fallback = nearest.unwrap_or(provider_fallback);
    let kept_effort = family.filter(|family| effort_configurable(family)).and_then(|family| {
        let supported = efforts_of(family);
        [effort_in_model_id(model_id), agent.get("reasoningEffort").and_then(Value::as_str).map(str::to_owned)]
            .into_iter()
            .flatten()
            .find(|effort| supported.contains(&effort.as_str()))
    });
    let effort = variant
        .as_ref()
        .map(|(_, effort)| json!(effort))
        .or_else(|| kept_effort.map(Value::String))
        .unwrap_or_else(|| fallback.get("defaultReasoningEffort").cloned().unwrap_or(Value::Null));
    let mut fallback_move = Map::new();
    fallback_move.insert("agentId".into(), json!(agent_id));
    fallback_move.insert("model".into(), json!(id_of(fallback)));
    fallback_move.insert("reasoningEffort".into(), effort);
    let moves: Vec<Map<String, Value>> = backup.into_iter().chain(std::iter::once(fallback_move)).collect();
    let mut removed = Map::new();
    removed.insert("provider".into(), json!(provider));
    removed.insert("model".into(), json!(model_id));
    if let Some(account) = agent_model_choice(agent).get("providerAccountId") {
        removed.insert("providerAccountId".into(), account.clone());
    }
    let mut last_error = None;
    for input in moves {
        match Box::pin(super::agent_update::apply_agent_update(host, input, None, None, false)).await {
            Ok(moved) => {
                if variant.is_none() {
                    super::agent_update::append_model_switch_marker(host, &moved, "model-removed", Some(&Value::Object(removed)), false);
                }
                return;
            }
            Err(error) => last_error = Some(error),
        }
    }
    if let Some(error) = last_error {
        host.emit_error("agent_model_fallback_failed", &ReportedError::from(&error), Some(&agent_id), None, None);
    }
}
