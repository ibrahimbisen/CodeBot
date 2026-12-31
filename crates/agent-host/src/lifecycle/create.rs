//! A new agent: `AgentService.createAgent` (`#createAgent`, the `agent:create` channel and the profile save of a new
//! agent) and `createAgentProfile` (the catalog's agents: marketplace, templates, imports), in
//! `src/backend/agent-service.ts`.
//!
//! The store makes the agent (`store/mod.rs`, `create_agent`), its model is set as `#assignNewAgentModel` decides
//! (AGENT-PROV's [`crate::providers::model_choice::new_agent_model_update`]), and a failure removes the agent again
//! ([`removal::delete_agent_data`]).
//!
//! The model is assigned in `endpoints.runExclusive`. `#prepareAgentWorkspace` writes the 3 built-in skills. The `operationId` retry of `createAgent` (a mailbox receipt per `agentCreateKey`) is only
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

pub fn for_member(host: Arc<AgentHost>, member_id: String) -> Configure<'static> {
    Box::new(move |agent| configure_step(async move { give_to_member(&host, &agent, &member_id, Map::new()).await }))
}

pub(super) async fn give_to_member(
    host: &Arc<AgentHost>,
    agent: &Agent,
    member_id: &str,
    mut change: Map<String, Value>,
) -> AgentResult<Agent> {
    let agent_id = crate::store::agent::id(agent).to_string();
    host.claim_agent_for_member(&agent_id, member_id).map_err(AgentError::new)?;
    change.insert("agentId".into(), Value::String(agent_id));
    change.insert("access".into(), Value::String("workspace".into()));
    change.insert("computerUse".into(), Value::Bool(false));
    super::service::update(host, change, None, false).await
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

/// The built-in skills every agent gets (`resources/managed-skills`), as `ManagedSkillService.syncAgent` of the old app.
const MANAGED_SKILLS: [(&str, &str); 3] = [
    ("codebot-site-hosting", include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../resources/managed-skills/codebot-site-hosting/SKILL.md"))),
    ("codebot-skill-creator", include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../resources/managed-skills/codebot-skill-creator/SKILL.md"))),
    ("codebot-data", include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../resources/managed-skills/codebot-data/SKILL.md"))),
];
const MANAGED_SKILL_FOLDERS: [&str; 2] = [".agents/skills", ".claude/skills"];
const SKILL_OWNERSHIP_MARKER: &str = ".codebot-managed.json";

/// `#prepareAgentWorkspace(agent)`: writes the built-in skills into the workspace. A failure is logged, not raised.
pub(crate) fn prepare_agent_workspace(agent: &Agent) {
    let workspace = crate::store::agent::text(agent, "workspacePath").unwrap_or_default();
    if workspace.is_empty() {
        return;
    }
    for (slug, content) in MANAGED_SKILLS {
        if let Err(error) = sync_managed_skill(std::path::Path::new(workspace), slug, content) {
            tracing::warn!(slug, %error, "CodeBot could not write a built-in skill into the new agent workspace.");
        }
    }
}

/// `syncTargets`: writes `SKILL.md` and the ownership marker in each skill folder. A file that has no marker is kept.
fn sync_managed_skill(workspace: &std::path::Path, slug: &str, content: &str) -> std::io::Result<()> {
    let root = std::fs::canonicalize(workspace)?;
    let marker_text = format!("{}\n", serde_json::json!({ "managedBy": "codebot", "slug": slug, "version": 1 }));
    for folder in MANAGED_SKILL_FOLDERS {
        let mut dir = root.clone();
        for part in folder.split('/').chain([slug]) {
            dir.push(part);
            match std::fs::symlink_metadata(&dir) {
                Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
                    return Err(std::io::Error::other(format!("Managed skill path must be a real directory: {}", dir.display())));
                }
                Ok(_) => {}
                Err(_) => std::fs::create_dir(&dir)?,
            }
        }
        let (target, marker) = (dir.join("SKILL.md"), dir.join(SKILL_OWNERSHIP_MARKER));
        for path in [&target, &marker] {
            if std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink()) {
                return Err(std::io::Error::other(format!("Managed skill path cannot be a symlink: {}", path.display())));
            }
        }
        if target.exists() {
            if std::fs::read_to_string(&marker).ok().as_deref() != Some(marker_text.as_str()) {
                tracing::warn!(target = %target.display(), "CodeBot kept a skill file that it does not own.");
            } else if std::fs::read_to_string(&target).ok().as_deref() != Some(content) {
                std::fs::write(&target, content)?;
            }
            continue;
        }
        std::fs::write(&target, content)?;
        if let Err(error) = std::fs::write(&marker, &marker_text) {
            let _ = std::fs::remove_file(&target);
            return Err(error);
        }
    }
    Ok(())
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
    let made = finish_profile(host, &mut agent, input);
    drop(endpoints);
    let result = match (made, input.get("memberId").and_then(Value::as_str)) {
        (Ok(made), Some(member_id)) => give_to_member(host, &made, member_id, Map::new()).await,
        (made, _) => made,
    };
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
    let member = input.get("ownerId").and_then(Value::as_str).filter(|owner| host.is_member(owner)).map(str::to_string);
    let mut agent = host.store()?.create_agent(&new_agent_input(&fields), None).await?;
    let endpoints = host.endpoints_exclusive().await;
    let result: AgentResult<Agent> = (|| {
        if let Some(member) = &member {
            host.claim_agent_for_member(crate::store::agent::id(&agent), member).map_err(AgentError::new)?;
        }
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

#[cfg(test)]
mod managed_skill_tests {
    use super::*;

    #[test]
    fn a_new_workspace_gets_the_built_in_skills_and_keeps_a_foreign_file() {
        let dir = std::env::temp_dir().join(format!("codebot-skill-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".claude/skills/codebot-data")).unwrap();
        std::fs::write(dir.join(".claude/skills/codebot-data/SKILL.md"), "mine").unwrap();
        let mut agent = Agent::new();
        agent.insert("workspacePath".into(), Value::String(dir.to_string_lossy().into_owned()));
        prepare_agent_workspace(&agent);
        for (slug, content) in MANAGED_SKILLS {
            assert_eq!(std::fs::read_to_string(dir.join(".agents/skills").join(slug).join("SKILL.md")).unwrap(), content);
        }
        assert_eq!(std::fs::read_to_string(dir.join(".claude/skills/codebot-data/SKILL.md")).unwrap(), "mine");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
