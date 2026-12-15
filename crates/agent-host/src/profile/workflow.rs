use super::generation::{self, GENERATION_TIMEOUT, GenerationFailure};
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::providers::model_choice;
use serde_json::{Value, json};
use std::sync::Arc;

fn text_of<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str).filter(|text| !text.is_empty())
}

fn stopping(host: &AgentHost) -> AgentResult<()> {
    if host.is_stopping() {
        return Err(AgentError::text("error.backend.shuttingDown"));
    }
    Ok(())
}

fn busy(host: &AgentHost) -> AgentResult<()> {
    stopping(host)?;
    if host.providers().profile_clients().busy() {
        return Err(AgentError::text("error.workflow.modelBusy"));
    }
    Ok(())
}

async fn workflow_model(host: &Arc<AgentHost>, input: &Value) -> AgentResult<(String, Value)> {
    let providers = host.providers();
    let starting = model_choice::host_starting_choice(host)
        .map_or_else(|| providers.preferred_provider(), |choice| choice.provider);
    let provider = text_of(input, "provider").map_or(starting, str::to_string);
    providers.ensure_provider(&provider).await.map_err(|error| AgentError::new(error.message()))?;
    let models = crate::status::list_models(host);
    let chosen = text_of(input, "model").and_then(|id| {
        models.iter().find(|model| text_of(model, "provider") == Some(provider.as_str()) && text_of(model, "id") == Some(id))
    });
    let model = chosen
        .or_else(|| model_choice::starting_model(&provider, &models, &model_choice::preference(host)))
        .cloned()
        .ok_or_else(|| AgentError::text("error.provider.noModel"))?;
    Ok((provider, model))
}

fn with_effort(model: &Value, input: &Value) -> Value {
    let mut model = model.clone();
    if let Some(effort) = text_of(input, "effort") {
        model["defaultReasoningEffort"] = json!(effort);
    }
    model
}

pub async fn choose_workflow_model(host: &Arc<AgentHost>, input: &Value) -> AgentResult<Value> {
    stopping(host)?;
    let (provider, model) = workflow_model(host, input).await?;
    let model = with_effort(&model, input);
    Ok(json!({
        "provider": provider,
        "model": model.get("id").cloned().unwrap_or(Value::Null),
        "effort": model.get("defaultReasoningEffort").cloned().unwrap_or(Value::Null),
    }))
}

pub async fn generate_workflow_text(host: &Arc<AgentHost>, input: &Value) -> AgentResult<String> {
    busy(host)?;
    let (provider, model) = workflow_model(host, input).await?;
    busy(host)?;
    let prompt = input.get("prompt").and_then(Value::as_str).unwrap_or_default();
    let images: Vec<String> = input
        .get("images")
        .and_then(Value::as_array)
        .map(|images| images.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default();
    let providers = host.providers();
    let client = providers.create_profile_client(&provider, None).map_err(|error| AgentError::new(error.message()))?;
    let run = providers.profile_clients().begin(&provider);
    let model = with_effort(&model, input);
    generation::generate_with_images(&client, &model, prompt, &images, &|| run.cancelled(), GENERATION_TIMEOUT)
        .await
        .map_err(|failure| match failure {
            GenerationFailure::UsageLimit { .. } => AgentError::text("error.provider.usageLimitReached"),
            other => {
                let message = host.redact_mcp(&other.message());
                tracing::warn!(%provider, error = %message, "Could not answer a workflow step.");
                AgentError::new(message)
            }
        })
}
