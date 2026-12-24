//! `AgentService.generateProfile` and `AgentService.askSideQuestion` (`src/backend/agent-service.ts`) with
//! `parseGenerateAgentProfile` and `parseAskSideQuestion` (AGENT-MODEL). Both call a model on a profile client
//! ([`crate::providers::runtime::ProviderRuntime::create_profile_client`]).
//!
//! The failure that the renderer sees is the `cause` of the service failure (`runCauseEffect`): the text of the error.
use super::generation::{self, GenerationFailure, GENERATION_TIMEOUT};
use super::side_question;
use crate::contracts::{MESSAGE_TEXT_LIMIT, is_bounded_string, is_identifier};
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::providers::model_choice;
use crate::texts::text;
use codebot_runtime::js_text::js_trim;
use serde_json::{Map, Value, json};
use std::sync::Arc;
use std::time::Duration;

const INVALID_PROFILE: &str = "Provide a valid profile prompt and draft.";
const INVALID_QUESTION: &str = "Provide a valid side question.";
/// `INPUT_LIMITS.sideQuestionTurns`, `.sideQuestionAnswer`.
const SIDE_QUESTION_TURNS: usize = 20;
const SIDE_QUESTION_ANSWER: usize = 32_000;

/// `GenerateAgentProfileInput`.
#[derive(Debug, Clone, PartialEq)]
pub struct GenerateInput {
    pub prompt: String,
    pub agent_id: Option<String>,
    /// The draft as given: it is checked for its bounds and passed on as it is.
    pub draft: Option<Value>,
}

/// `AskSideQuestionInput`.
#[derive(Debug, Clone, PartialEq)]
pub struct QuestionInput {
    pub agent_id: String,
    pub question: String,
    pub earlier: Vec<Value>,
    pub task_id: Option<String>,
}

/// `parseGenerateAgentProfile(value)`.
pub fn parse_generate(value: &Value) -> AgentResult<GenerateInput> {
    let invalid = || AgentError::new(INVALID_PROFILE);
    let input = value.as_object().ok_or_else(invalid)?;
    let prompt = input.get("prompt");
    if !is_bounded_string(prompt, MESSAGE_TEXT_LIMIT) {
        return Err(invalid());
    }
    let prompt = js_trim(prompt.and_then(Value::as_str).unwrap_or_default());
    let agent_id = input.get("agentId");
    let draft = input.get("draft");
    if prompt.is_empty()
        || (agent_id.is_some() && !is_identifier(agent_id))
        || (draft.is_some() && !crate::lifecycle::profile_save::is_bounded_profile_draft(draft))
    {
        return Err(invalid());
    }
    Ok(GenerateInput {
        prompt: prompt.to_string(),
        agent_id: agent_id.and_then(Value::as_str).map(str::to_string),
        draft: draft.cloned(),
    })
}

/// `parseAskSideQuestion(value)`.
pub fn parse_question(value: &Value) -> AgentResult<QuestionInput> {
    let invalid = || AgentError::new(INVALID_QUESTION);
    let input = value.as_object().ok_or_else(invalid)?;
    let question = input.get("question");
    let earlier = input.get("earlier").and_then(Value::as_array).ok_or_else(invalid)?;
    let task_id = input.get("taskId");
    if !is_identifier(input.get("agentId"))
        || !is_bounded_string(question, MESSAGE_TEXT_LIMIT)
        || js_trim(question.and_then(Value::as_str).unwrap_or_default()).is_empty()
        || earlier.len() > SIDE_QUESTION_TURNS
        || !earlier.iter().all(|turn| {
            turn.is_object()
                && is_bounded_string(turn.get("question"), MESSAGE_TEXT_LIMIT)
                && is_bounded_string(turn.get("answer"), SIDE_QUESTION_ANSWER)
        })
        || (task_id.is_some() && !is_identifier(task_id))
    {
        return Err(invalid());
    }
    Ok(QuestionInput {
        agent_id: input["agentId"].as_str().unwrap_or_default().to_string(),
        question: js_trim(question.and_then(Value::as_str).unwrap_or_default()).to_string(),
        earlier: earlier
            .iter()
            .map(|turn| json!({ "question": turn["question"].clone(), "answer": turn["answer"].clone() }))
            .collect(),
        task_id: task_id.and_then(Value::as_str).map(str::to_string),
    })
}

fn failure(error: GenerationFailure) -> AgentError {
    AgentError::new(error.message())
}

fn text_of<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// `withBackgroundEffort(model)`: the first effort the model lists, other than `none`.
pub fn with_background_effort(model: &Value) -> Value {
    if model.get("reasoningEffortConfigurable") == Some(&Value::Bool(false)) {
        return model.clone();
    }
    let supported = model.get("supportedReasoningEfforts").and_then(Value::as_array);
    let effort = crate::contracts::AGENT_REASONING_EFFORTS
        .iter()
        .find(|candidate| **candidate != "none" && supported.is_some_and(|list| list.iter().any(|item| item == *candidate)));
    match (effort, model.as_object()) {
        (Some(effort), Some(fields)) => {
            let mut fields: Map<String, Value> = fields.clone();
            fields.insert("defaultReasoningEffort".into(), json!(effort));
            Value::Object(fields)
        }
        _ => model.clone(),
    }
}

/// `#agentModels(agent)`: the available models (the account's own models are not in the runtime yet).
fn agent_models(host: &AgentHost) -> Vec<Value> {
    crate::status::list_models(host)
}

fn busy_or_stopping(host: &AgentHost, busy: &str) -> AgentResult<()> {
    if host.is_stopping() {
        return Err(AgentError::text("error.backend.shuttingDown"));
    }
    if host.providers().profile_clients().busy() {
        return Err(AgentError::text(busy));
    }
    Ok(())
}

/// `AgentService.generateProfile(input, sections)`.
pub async fn generate_profile(host: &Arc<AgentHost>, input: &GenerateInput) -> AgentResult<Value> {
    generate_profile_with(host, input, GENERATION_TIMEOUT).await
}

pub async fn generate_profile_with(host: &Arc<AgentHost>, input: &GenerateInput, timeout: Duration) -> AgentResult<Value> {
    let sections = crate::admin::sidebar_layout_snapshot(host)?.get("sections").cloned().unwrap_or_else(|| json!([]));
    let agent = match &input.agent_id {
        Some(id) => Some(host.store()?.get(id).ok_or_else(|| AgentError::text("error.agent.gone"))?),
        None => None,
    };
    busy_or_stopping(host, "error.agent.profileGenerationBusy")?;
    let providers = host.providers();
    let provider = match &agent {
        Some(agent) => text_of(&Value::Object(agent.clone()), "provider").unwrap_or_default().to_string(),
        None => model_choice::host_starting_choice(host).map_or_else(|| providers.preferred_provider(), |choice| choice.provider),
    };
    providers.ensure_provider(&provider).await.map_err(|error| AgentError::new(error.message()))?;
    let models = agent_models(host);
    let model = match &agent {
        Some(agent) => {
            let (id, own) = (text_of_map(agent, "model"), &provider);
            models.iter().find(|model| text_of(model, "id") == id && text_of(model, "provider") == Some(own.as_str())).cloned()
        }
        None => model_choice::starting_model(&provider, &models, &model_choice::preference(host)).cloned(),
    };
    let model = model.ok_or_else(|| AgentError::text("error.provider.noModel"))?;
    busy_or_stopping(host, "error.agent.profileGenerationBusy")?;
    let account = agent.as_ref().and_then(|agent| text_of_map(agent, "providerAccountId"));
    let client = providers.create_profile_client(&provider, account).map_err(|error| AgentError::new(error.message()))?;
    let run = providers.profile_clients().begin(&provider);
    let prompt = generation::profile_prompt(&input.prompt, input.draft.as_ref(), &sections);
    let answer = generation::generate_text_without_tools(&client, &with_background_effort(&model), &prompt, &|| run.cancelled(), timeout)
        .await
        .map_err(failure)?;
    let draft = generation::decode_answer(&answer, &sections).map_err(failure)?;
    Ok(Value::Object(draft))
}

fn text_of_map<'a>(map: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    map.get(key).and_then(Value::as_str)
}

/// The messages of the chat of an agent or of one of its tasks: the loaded snapshot's, else the latest stored page.
fn chat_messages(host: &Arc<AgentHost>, agent_id: &str, task_thread: Option<&str>, thread_id: Option<&str>) -> AgentResult<Vec<Value>> {
    let loaded = host
        .conversation()
        .with(host, |runtime| match task_thread {
            Some(thread) => runtime.loaded_execution_snapshot(thread).cloned(),
            None => runtime.loaded_snapshot(agent_id).cloned(),
        })
        .map_err(AgentError::new)?;
    let messages = |snapshot: &Value| snapshot.get("messages").and_then(Value::as_array).cloned();
    if let Some(found) = loaded.as_ref().and_then(messages) {
        return Ok(found);
    }
    let page = host.store()?.database().with(|db| {
        codebot_db::conversation_queries::read_conversation_page(
            db.connection(),
            agent_id,
            thread_id,
            &json!({ "type": "latest" }),
            side_question::SIDE_QUESTION_CHAT_MESSAGES,
            &json!({}),
        )
    })?;
    Ok(messages(&page).unwrap_or_default())
}

/// `AgentService.askSideQuestion(input)`.
pub async fn ask_side_question(host: &Arc<AgentHost>, input: &QuestionInput) -> AgentResult<Value> {
    ask_side_question_with(host, input, GENERATION_TIMEOUT).await
}

pub async fn ask_side_question_with(host: &Arc<AgentHost>, input: &QuestionInput, timeout: Duration) -> AgentResult<Value> {
    let failed = |key: &str| AgentError::text(key);
    let agent = host.store()?.get(&input.agent_id).ok_or_else(|| failed("error.agent.gone"))?;
    busy_or_stopping(host, "error.agent.sideQuestionBusy")?;
    let providers = host.providers();
    let provider = text_of_map(&agent, "provider").unwrap_or_default().to_string();
    providers.ensure_provider(&provider).await.map_err(|error| AgentError::new(error.message()))?;
    let model_id = text_of_map(&agent, "model");
    let model = agent_models(host)
        .into_iter()
        .find(|model| text_of(model, "provider") == Some(provider.as_str()) && text_of(model, "id") == model_id)
        .ok_or_else(|| failed("error.provider.noModel"))?;
    busy_or_stopping(host, "error.agent.sideQuestionBusy")?;
    let task_thread = match &input.task_id {
        Some(task_id) => {
            if !crate::threads::tasks::has(host, &input.agent_id, task_id)? {
                return Err(failed("error.backend.threadNotFound"));
            }
            Some(crate::threads::tasks::require(host, &input.agent_id, task_id)?.thread_id)
        }
        None => None,
    };
    let thread_id = task_thread.as_deref().or_else(|| text_of_map(&agent, "threadId")).map(str::to_string);
    let messages = chat_messages(host, &input.agent_id, task_thread.as_deref(), thread_id.as_deref())?;
    let account = text_of_map(&agent, "providerAccountId");
    let client = providers.create_profile_client(&provider, account).map_err(|error| AgentError::new(error.message()))?;
    let run = providers.profile_clients().begin(&provider);
    let name = text_of_map(&agent, "name").unwrap_or_default();
    let prompt = side_question::side_question_prompt(
        name,
        text_of_map(&agent, "title").unwrap_or_default(),
        text_of_map(&agent, "description").unwrap_or_default(),
        &messages,
        &input.question,
        &input.earlier,
    );
    // `{ ...model, defaultReasoningEffort: agent.reasoningEffort }`: no effort on the agent drops the key.
    let mut with_effort = model.as_object().cloned().unwrap_or_default();
    match agent.get("reasoningEffort") {
        Some(effort) => with_effort.insert("defaultReasoningEffort".into(), effort.clone()),
        None => with_effort.remove("defaultReasoningEffort"),
    };
    match generation::generate_text_without_tools(&client, &Value::Object(with_effort), &prompt, &|| run.cancelled(), timeout).await {
        Ok(answer) => Ok(Value::String(answer)),
        Err(error) => {
            tracing::warn!(provider = provider.as_str(), error = error.message(), said = error.said(), "Could not answer a side question.");
            Err(failed(match error {
                GenerationFailure::UsageLimit { .. } => "error.provider.usageLimitReached",
                GenerationFailure::Failed(_) | GenerationFailure::Refused { .. } => "error.agent.sideQuestionFailed",
            }))
        }
    }
}

/// Unused text helper kept for the shared texts.
#[allow(dead_code)]
fn _texts() -> String {
    text("error.agent.gone")
}
