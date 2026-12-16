//! A new agent: `AgentService.createAgent` (`#createAgent`, the `agent:create` channel and the profile save of a new
//! agent) and `createAgentProfile` (the catalog's agents: marketplace, templates, imports), in
//! `src/backend/agent-service.ts`.
//!
//! The store makes the agent (`store/mod.rs`, `create_agent`), its model is set as `#assignNewAgentModel` decides
//! (AGENT-PROV's [`crate::providers::model_choice::new_agent_model_update`]), and a failure removes the agent again
//! ([`removal::delete_agent_data`]).
//!
//! The model is assigned in `endpoints.runExclusive`. Seam: `#prepareAgentWorkspace` (the app's `managedSkills`,
//! `skillCreator` and `dataSkill` `syncAgent`, CATALOG; TS's default is to do nothing). The `operationId` retry of `createAgent` (a mailbox receipt per `agentCreateKey`) is only
//! reached from the team API, which sends `operationId`; the renderer's `parseCreateAgent` never keeps it.
//!
//! Owner: AGENT-STORE.
use super::removal;
use crate::delivery::{SendMessageInput, send_message};
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::store::{Agent, NewAgentInput};
use codebot_runtime::js_text::{js_trim, utf16_len};
use serde_json::{Map, Value};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

/// `configure(agent)` of `createAgent`: a step after the model, before the first message (the profile save assigns
/// the sidebar section and saves the reviewed profile there).
pub type Configure<'a> = Box<dyn FnOnce(Agent) -> ConfigureFuture<'a> + Send + 'a>;

/// The work of a [`Configure`] step.
pub type ConfigureFuture<'a> = Pin<Box<dyn Future<Output = AgentResult<Agent>> + Send + 'a>>;

/// Boxes the work of a [`Configure`] step.
pub fn configure_step<'a>(work: impl Future<Output = AgentResult<Agent>> + Send + 'a) -> ConfigureFuture<'a> {
    Box::pin(work)
}

fn seam(name: &str) {
    tracing::debug!(seam = name, "This step of the agent creation has no Rust part yet. CodeBot skips it.");
}

fn text_of(input: &Map<String, Value>, key: &str) -> String {
    input.get(key).and_then(Value::as_str).unwrap_or_default().to_string()
}

/// The `store.createAgent(input)` fields of a `CreateAgentInput` (or a reviewed profile draft).
fn new_agent_input(input: &Map<String, Value>) -> NewAgentInput {
    NewAgentInput {
        name: text_of(input, "name"),
        description: text_of(input, "description"),
        avatar_seed: input.get("avatarSeed").cloned().unwrap_or(Value::Null),
        avatar_hue: input.get("avatarHue").cloned(),
        avatar_color: input.get("avatarColor").cloned(),
        project_id: input.get("projectId").and_then(Value::as_str).map(str::to_string),
    }
}

/// `#prepareAgentWorkspace(agent)`.
fn prepare_agent_workspace(_agent: &Agent) {
    seam("prepareAgentWorkspace");
}

/// `#assignNewAgentModel(agent, input, needsModel, startOnRunnableProvider)`: the agent with its model.
fn assign_new_agent_model(
    host: &Arc<AgentHost>,
    agent: Agent,
    input: &Map<String, Value>,
    needs_model: bool,
    start_on_runnable_provider: bool,
) -> AgentResult<Agent> {
    let update =
        crate::providers::model_choice::new_agent_model_update(host, &agent, input, needs_model, start_on_runnable_provider)?;
    match update {
        Some(update) => host.store()?.update_agent(&update, None),
        None => Ok(agent),
    }
}

/// `validate initial message`: the trimmed first message.
fn initial_message(input: &Map<String, Value>) -> AgentResult<String> {
    let given = text_of(input, "initialMessage");
    let text = js_trim(&given);
    if text.is_empty() {
        return Err(AgentError::text("error.agent.initialMessageRequired"));
    }
    if utf16_len(&given) > crate::contracts::MESSAGE_TEXT_LIMIT {
        return Err(AgentError::text("error.agent.initialMessageTooLong"));
    }
    Ok(text.to_string())
}

/// `#createAgent(input, configure, profileOperationId, sender, welcome, agentSetup)`: the agent, its model, the
/// `configure` step, its main thread and its first message. On a failure the agent is removed again and the
/// renderer gets `agents-changed`.
pub async fn create_agent(
    host: &Arc<AgentHost>,
    input: &Map<String, Value>,
    configure: Option<Configure<'_>>,
    profile_operation_id: Option<&str>,
    sender: Option<Value>,
    welcome: bool,
) -> AgentResult<Agent> {
    let text = initial_message(input)?;
    let mut agent = host.store()?.create_agent(&new_agent_input(input), profile_operation_id).await?;
    let result: AgentResult<Agent> = async {
        prepare_agent_workspace(&agent);
        let endpoints = host.endpoints_exclusive().await;
        agent = assign_new_agent_model(host, agent.clone(), input, true, false)?;
        drop(endpoints);
        if let Some(configure) = configure {
            agent = configure(agent.clone()).await?;
        }
        let agent_id = crate::store::agent::id(&agent).to_string();
        host.store()?.ensure_thread_id(&agent_id)?;
        let message = SendMessageInput {
            agent_id: agent_id.clone(),
            text,
            welcome,
            provider_starts_later: true,
            ..SendMessageInput::default()
        };
        send_message(host, message, sender, None, false).await?;
        Ok(host.store()?.get(&agent_id).unwrap_or_else(|| agent.clone()))
    }
    .await;
    let Err(failure) = result else { return result };
    let rollback = removal::delete_agent_data(host, &agent).await;
    let _ = super::emit_agents_changed(host);
    match rollback {
        // `new AggregateError([failure.cause, rollback.cause], setupCleanupFailed)`.
        Err(_) => Err(AgentError::text("error.agent.setupCleanupFailed")),
        Ok(()) => Err(failure),
    }
}

/// `createAgentProfile(input)`: an agent without a first message (`name`, `title?`, `description`, `avatarSeed`,
/// `avatarHue`, and the model fields of `CreateAgentInput`, `startOnRunnableProvider?`), then `agents-changed`. On a
/// failure the agent is removed again; a failed removal is the error then.
pub async fn create_agent_profile(host: &Arc<AgentHost>, input: &Map<String, Value>) -> AgentResult<Agent> {
    let mut agent = host.store()?.create_agent(&new_agent_input(input), None).await?;
    let endpoints = host.endpoints_exclusive().await;
    let result = finish_profile(host, &mut agent, input);
    drop(endpoints);
    let Err(failure) = result else { return result };
    removal::delete_agent_data(host, &agent).await?;
    Err(failure)
}

/// `createProjectAgent(input: ProjectAgentCreation)` (`projects:create`'s first agent, RP-016): the store makes the
/// agent in the project with `description: ""` and `avatarHue: null`, then the workspace, the model (needs no model,
/// no start), the role as `title` and the main thread. `agents-changed` follows a success and a failure; a failure
/// removes the agent again (the rollback's own failure is ignored, as `Effect.result(deleteData)`).
pub async fn create_project_agent(host: &Arc<AgentHost>, input: &Map<String, Value>) -> AgentResult<Agent> {
    let mut fields = input.clone();
    fields.insert("description".into(), Value::String(String::new()));
    fields.insert("avatarHue".into(), Value::Null);
    let mut agent = host.store()?.create_agent(&new_agent_input(&fields), None).await?;
    let endpoints = host.endpoints_exclusive().await;
    let result: AgentResult<Agent> = (|| {
        prepare_agent_workspace(&agent);
        agent = assign_new_agent_model(host, agent.clone(), &fields, false, true)?;
        let agent_id = crate::store::agent::id(&agent).to_string();
        let mut update = Map::new();
        update.insert("agentId".into(), Value::String(agent_id.clone()));
        update.insert("title".into(), input.get("role").cloned().unwrap_or(Value::Null));
        agent = host.store()?.update_agent(&update, None)?;
        host.store()?.ensure_thread_id(&agent_id)?;
        Ok(host.store()?.get(&agent_id).unwrap_or_else(|| agent.clone()))
    })();
    drop(endpoints);
    if result.is_err() {
        let _ = removal::delete_agent_data(host, &agent).await;
    }
    let _ = super::emit_agents_changed(host);
    result
}

/// The steps of `createAgentProfile` after the store made the agent; `agent` is the latest form of it.
fn finish_profile(host: &Arc<AgentHost>, agent: &mut Agent, input: &Map<String, Value>) -> AgentResult<Agent> {
    prepare_agent_workspace(agent);
    let start_on_runnable = input.get("startOnRunnableProvider").and_then(Value::as_bool).unwrap_or(false);
    *agent = assign_new_agent_model(host, agent.clone(), input, false, start_on_runnable)?;
    if let Some(title) = input.get("title").and_then(Value::as_str).filter(|title| !title.is_empty()) {
        let mut update = Map::new();
        update.insert("agentId".into(), Value::String(crate::store::agent::id(agent).to_string()));
        update.insert("title".into(), Value::String(title.to_string()));
        *agent = host.store()?.update_agent(&update, None)?;
    }
    super::emit_agents_changed(host)?;
    Ok(agent.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn input(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap()
    }

    #[test]
    fn the_first_message_is_trimmed_and_required() {
        assert_eq!(initial_message(&input(json!({ "initialMessage": "  Hi \n" }))).unwrap(), "Hi");
        let empty = initial_message(&input(json!({ "initialMessage": " \u{feff}\n" }))).unwrap_err();
        assert_eq!(empty.message, crate::texts::text("error.agent.initialMessageRequired"));
        let long = "x".repeat(crate::contracts::MESSAGE_TEXT_LIMIT + 1);
        let too_long = initial_message(&input(json!({ "initialMessage": long }))).unwrap_err();
        assert_eq!(too_long.message, crate::texts::text("error.agent.initialMessageTooLong"));
    }
}
