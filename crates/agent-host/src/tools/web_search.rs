//! `AgentService.#searchWeb(agentId, query)`: a side Codex turn whose only tool is the web search, in a profile client
//! slot. The usage of the search counts as the agent's (`sideSessionUsageObserver`).
use super::env::Res;
use crate::host::AgentHost;
use crate::profile::generation::{GENERATION_TIMEOUT, GenerationFailure, generate_with_web_search};
use crate::texts::text;
use codebot_runtime::tools::ToolError;
use serde_json::{Value, json};
use std::sync::Arc;

fn failed(key: &str) -> ToolError {
    ToolError::Failed(text(key))
}

/// `#sideCodexModel()`.
pub(crate) fn side_codex_model(host: &AgentHost) -> Option<Value> {
    let models: Vec<Value> =
        crate::status::list_models(host).into_iter().filter(|model| model.get("provider") == Some(&json!("codex"))).collect();
    let default = crate::contracts::PROVIDER_MODELS.iter().find(|provider| provider.id == "codex").map(|provider| provider.default_model);
    let mut model = models.iter().find(|model| model.get("id").and_then(Value::as_str) == default).or(models.first())?.clone();
    let low = model
        .get("supportedReasoningEfforts")
        .and_then(Value::as_array)
        .is_some_and(|efforts| efforts.iter().any(|effort| effort == "low" || effort.get("reasoningEffort") == Some(&json!("low"))));
    if low {
        model["defaultReasoningEffort"] = json!("low");
    }
    Some(model)
}

pub async fn search(host: &Arc<AgentHost>, agent_id: &str, query: &str) -> Res<String> {
    if host.store().map_err(|error| ToolError::Failed(error.message))?.get(agent_id).is_none() {
        return Err(failed("error.agent.gone"));
    }
    let providers = host.providers();
    let ready = |host: &AgentHost| -> Res<()> {
        if host.is_stopping() {
            return Err(failed("error.backend.shuttingDown"));
        }
        if !host.providers().profile_clients().has_spare() {
            return Err(failed("error.agent.webSearchBusy"));
        }
        Ok(())
    };
    ready(host)?;
    if let Err(error) = providers.ensure_provider("codex").await {
        tracing::warn!(agent_id, error = %error.message(), "Codex is not ready for a web search.");
        return Err(failed("error.agent.webSearchSignIn"));
    }
    ready(host)?;
    let Some(model) = side_codex_model(host) else {
        return Err(failed("error.provider.noModel"));
    };
    let agent = host.store().ok().and_then(|store| store.get(agent_id)).map(Value::Object);
    let account = providers.live_voice_account_id(agent.as_ref());
    let client = providers.create_profile_client("codex", account.as_deref()).map_err(|_| failed("error.agent.webSearchSignIn"))?;
    let run = providers.profile_clients().begin("codex");
    let model_id = model.get("id").and_then(Value::as_str).unwrap_or_default();
    let observe = crate::usage_collect::side_session_usage_observer(host, "web-search", agent_id, "codex", model_id);
    match generate_with_web_search(&client, &model, query, &|| run.cancelled(), GENERATION_TIMEOUT, Some(&observe)).await {
        Ok(answer) => Ok(answer),
        Err(GenerationFailure::UsageLimit { .. }) => Err(failed("error.provider.usageLimitReached")),
        Err(GenerationFailure::Failed(error)) => {
            tracing::warn!(agent_id, error = %error, "Could not search the web.");
            Err(failed("error.agent.webSearchFailed"))
        }
    }
}
