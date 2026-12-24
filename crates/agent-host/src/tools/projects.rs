//! The project tools of the `codebot` namespace: `list_projects`, `create_project`, `update_project`,
//! `add_agent_to_project` and `remove_agent_from_project`. Rust only (the TypeScript app had no project tools).
//!
//! The work is the app's project service: the core sets [`ProjectTools`] ([`set_project_tools`]), which answers as the
//! `projects:*` IPC channels do (with their checks and their `projects:changed` events). A change needs the user's
//! approval on a card, unless a person's message in the agent's own chat started the turn. An agent with limits always
//! needs the card for a change that can give it more folders or more access.
use super::host_env::HostEnv;
use super::request::ToolRequest;
use super::env::{Res, ToolEnv};
use crate::host::AgentHost;
use crate::providers::BoxFuture;
use codebot_runtime::tools::{ToolError, tool_failure, tool_result};
use serde_json::{Map, Value, json};
use std::sync::{Arc, PoisonError};

/// The project tools.
pub const PROJECT_TOOLS: [&str; 5] =
    ["list_projects", "create_project", "update_project", "add_agent_to_project", "remove_agent_from_project"];

/// The app's project service as the tools use it.
pub trait ProjectTools: Send + Sync {
    /// One local `projects:*` request (`channel`, its payload): the answer of the channel, or its failure text. The
    /// events of the change go to the windows as for the channel.
    fn call(&self, channel: &str, payload: Value) -> BoxFuture<Result<Value, String>>;
}

/// Sets (or clears) the project service of the tools.
pub fn set_project_tools(host: &AgentHost, tools: Option<Arc<dyn ProjectTools>>) {
    *host.engine_routes().folders().project_tools.write().unwrap_or_else(PoisonError::into_inner) = tools;
}

fn project_tools(host: &AgentHost) -> Option<Arc<dyn ProjectTools>> {
    host.engine_routes().folders().project_tools.read().unwrap_or_else(PoisonError::into_inner).clone()
}

pub fn is_project_tool(tool: &str) -> bool {
    PROJECT_TOOLS.contains(&tool)
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// A request of the project service.
async fn call(service: &Arc<dyn ProjectTools>, channel: &str, payload: Value) -> Result<Value, String> {
    service.call(channel, payload).await.map(project_with_agents)
}

fn project_with_agents(answer: Value) -> Value {
    let Value::Object(mut detail) = answer else { return answer };
    match detail.remove("project") {
        Some(Value::Object(mut project)) => {
            project.extend(detail);
            Value::Object(project)
        }
        Some(other) => {
            detail.insert("project".into(), other);
            Value::Object(detail)
        }
        None => Value::Object(detail),
    }
}

/// The fields of `arguments` that the project payload takes.
fn pick(arguments: &Map<String, Value>, keys: &[&str]) -> Map<String, Value> {
    keys.iter().filter_map(|key| arguments.get(*key).map(|value| ((*key).to_string(), value.clone()))).collect()
}

/// The project as the agent reads it.
fn shown(project: &Value) -> Value {
    let mut out = Map::new();
    for key in [
        "id",
        "name",
        "mainFolder",
        "additionalFolders",
        "accessLevel",
        "instructions",
        "replyRule",
        "agentIds",
        "agents",
        "archivedAt",
        "notMoved",
    ] {
        if let Some(value) = project.get(key) {
            out.insert(key.to_string(), value.clone());
        }
    }
    if out.is_empty() { project.clone() } else { Value::Object(out) }
}

/// The project tools.
pub async fn handle(env: &HostEnv, request: &ToolRequest, params: &Value, sender: &str) -> Res<Value> {
    let tool = text(params, "tool").unwrap_or_default();
    let Some(service) = project_tools(env.host()) else {
        return Ok(tool_failure("Projects are not available on this CodeBot."));
    };
    let arguments = params.get("arguments").and_then(Value::as_object).cloned().unwrap_or_default();
    if tool == "list_projects" {
        return Ok(match call(&service, "projects:list", Value::Null).await {
            Ok(projects) => {
                let listed: Vec<Value> = projects.as_array().map(|all| all.iter().map(shown).collect()).unwrap_or_default();
                tool_result(&json!({ "projects": listed }))
            }
            Err(message) => tool_failure(&message),
        });
    }

    // Check the input and the targets before the card, so the user does not approve a change that then fails.
    let agent_name = |agent_id: &str| -> Res<Option<Value>> {
        Ok(env.store_list()?.into_iter().find(|agent| text(agent, "id") == Some(agent_id)))
    };
    let projects = call(&service, "projects:list", Value::Null).await.map_err(ToolError::Failed)?;
    let project_named = |id: &str| {
        projects.as_array().and_then(|all| all.iter().find(|project| text(project, "id") == Some(id)).cloned())
    };
    let summary = match tool {
        "create_project" => {
            let Some(name) = arguments.get("name").and_then(Value::as_str).filter(|name| !name.trim().is_empty()) else {
                return Ok(tool_failure("Give the project a name (name) and its main folder (mainFolder)."));
            };
            let Some(folder) = arguments.get("mainFolder").and_then(Value::as_str).filter(|path| !path.trim().is_empty())
            else {
                return Ok(tool_failure("Give the project's main folder (mainFolder): an absolute path of an existing folder."));
            };
            let moved = existing_agents(&arguments)?;
            for agent_id in &moved {
                if agent_name(agent_id)?.is_none() {
                    return Ok(tool_failure(&format!("No agent has the id {agent_id}. Call list_agents for the ids.")));
                }
            }
            let mut folders = vec![folder];
            folders.extend(arguments.get("additionalFolders").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str));
            let mut summary = format!("create the project \"{name}\" in {}", folders.join(", "));
            if let Some(level) = arguments.get("accessLevel").and_then(Value::as_str) {
                summary.push_str(&format!(" with the access level \"{level}\""));
            }
            if !moved.is_empty() {
                summary.push_str(&format!(" and move {} agent(s) into it", moved.len()));
            }
            summary
        }
        "update_project" | "add_agent_to_project" | "remove_agent_from_project" => {
            let Some(project_id) = arguments.get("projectId").and_then(Value::as_str) else {
                return Ok(tool_failure("projectId is required. Call list_projects for the ids."));
            };
            let Some(project) = project_named(project_id) else {
                return Ok(tool_failure(&format!("No project has the id {project_id}. Call list_projects for the ids.")));
            };
            let project_name = text(&project, "name").unwrap_or(project_id).to_string();
            if tool == "update_project" {
                let changed: Vec<String> = ["name", "mainFolder", "instructions", "replyRule", "accessLevel"]
                    .into_iter()
                    .filter_map(|key| match (key, arguments.get(key)?) {
                        ("mainFolder" | "accessLevel", Value::String(value)) => Some(format!("{key} to \"{value}\"")),
                        _ => Some(key.to_string()),
                    })
                    .collect();
                if changed.is_empty() {
                    return Ok(tool_failure("Give at least one field to change."));
                }
                format!("change {} of the project \"{project_name}\"", changed.join(", "))
            } else {
                let Some(agent_id) = arguments.get("agentId").and_then(Value::as_str) else {
                    return Ok(tool_failure("agentId is required. Call list_agents for the ids."));
                };
                let Some(agent) = agent_name(agent_id)? else {
                    return Ok(tool_failure(&format!("No agent has the id {agent_id}. Call list_agents for the ids.")));
                };
                let name = text(&agent, "name").unwrap_or(agent_id).to_string();
                if tool == "remove_agent_from_project" && text(&agent, "projectId") == Some(project_id) {
                    // The project service deletes an agent that was made in the project when it leaves.
                    return Ok(tool_failure(
                        "This agent was made in the project, so taking it out would delete it. Ask the user to do it in the project settings.",
                    ));
                }
                if tool == "add_agent_to_project" {
                    format!("move the agent \"{name}\" into the project \"{project_name}\"")
                } else {
                    format!("take the agent \"{name}\" out of the project \"{project_name}\"")
                }
            }
        }
        _ => return Ok(tool_failure(&format!("Unknown project tool {tool}."))),
    };

    let widens = tool != "update_project" || arguments.contains_key("mainFolder") || arguments.contains_key("accessLevel");
    let limited = super::limits::of(env.host(), sender).map_err(ToolError::Failed)?.is_some();
    if let Some(refused) = approve(env, request, params, sender, &summary, widens && limited).await? {
        return Ok(refused);
    }

    let answer = match tool {
        "create_project" => create(&service, &arguments).await,
        "update_project" => {
            let payload = pick(&arguments, &["projectId", "name", "mainFolder", "instructions", "replyRule", "accessLevel"]);
            call(&service, "projects:update", Value::Object(payload)).await
        }
        "add_agent_to_project" => call(&service, "projects:add-agent", Value::Object(pick(&arguments, &["projectId", "agentId"]))).await,
        _ => call(&service, "projects:remove-agent", Value::Object(pick(&arguments, &["projectId", "agentId"]))).await,
    };
    Ok(match answer {
        Ok(project) => tool_result(&json!({ "status": "done", "project": shown(&project) })),
        Err(message) => tool_failure(&message),
    })
}

/// `existingAgentIds` without repeats.
fn existing_agents(arguments: &Map<String, Value>) -> Res<Vec<String>> {
    let mut ids: Vec<String> = Vec::new();
    match arguments.get("existingAgentIds") {
        None | Some(Value::Null) => {}
        Some(Value::Array(items)) => {
            for item in items {
                let Some(id) = item.as_str() else {
                    return Err(ToolError::Failed("existingAgentIds must be a list of agent ids.".into()));
                };
                if !ids.iter().any(|known| known == id) {
                    ids.push(id.to_string());
                }
            }
        }
        Some(_) => return Err(ToolError::Failed("existingAgentIds must be a list of agent ids.".into())),
    }
    Ok(ids)
}

/// `create_project`: the project service makes the project with one new agent. With `existingAgentIds` the existing
/// agents move in, and the new agent (made in the project a moment before, never used) is removed again.
async fn create(service: &Arc<dyn ProjectTools>, arguments: &Map<String, Value>) -> Result<Value, String> {
    let moved = existing_agents(arguments).map_err(|error| error.message())?;
    let payload = pick(arguments, &["name", "mainFolder", "additionalFolders", "instructions", "replyRule", "accessLevel"]);
    let mut project = call(service, "projects:create", Value::Object(payload)).await?;
    let Some(project_id) = text(&project, "id").map(str::to_string) else {
        return Ok(project);
    };
    if moved.is_empty() {
        return Ok(project);
    }
    let made: Vec<String> = project
        .get("agentIds")
        .and_then(Value::as_array)
        .map(|ids| ids.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default();
    let mut failures: Vec<String> = Vec::new();
    for agent_id in &moved {
        match call(service, "projects:add-agent", json!({ "projectId": project_id, "agentId": agent_id })).await {
            Ok(next) => project = next,
            Err(message) => failures.push(format!("{agent_id}: {message}")),
        }
    }
    if failures.len() < moved.len() {
        for agent_id in made.iter().filter(|id| !moved.contains(id)) {
            if let Ok(next) =
                call(service, "projects:remove-agent", json!({ "projectId": project_id, "agentId": agent_id })).await
            {
                project = next;
            }
        }
    }
    if failures.is_empty() {
        Ok(project)
    } else {
        let mut out = project.as_object().cloned().unwrap_or_default();
        out.insert("notMoved".into(), json!(failures));
        Ok(Value::Object(out))
    }
}

/// The user's approval: `None` when the change may go on, else the answer of a refused or unanswered card. A person's
/// message in the agent's own chat is the approval, but not for a change that must have a card (`always`).
async fn approve(
    env: &HostEnv,
    request: &ToolRequest,
    params: &Value,
    sender: &str,
    summary: &str,
    always: bool,
) -> Res<Option<Value>> {
    let thread_id = text(params, "threadId").unwrap_or_default();
    let turn_id = text(params, "turnId").unwrap_or_default();
    if !always && super::turn::requested_by_person_in(env, sender, turn_id, thread_id)? {
        return Ok(None);
    }
    let caller = env.store_list()?.into_iter().find(|agent| text(agent, "id") == Some(sender));
    let caller_name = caller.as_ref().and_then(|agent| text(agent, "name")).unwrap_or("An agent").to_string();
    let approval = json!({
        "requestId": request.id_json(),
        "agentId": sender,
        "threadId": env.public_thread_id(sender, thread_id)?,
        "turnId": params.get("turnId").cloned().unwrap_or(Value::Null),
        "kind": "permissions",
        "command": null,
        "cwd": null,
        "reason": format!("{caller_name} wants to {summary}."),
        "grantRoot": null,
        "permissions": null,
    });
    let decision = crate::attention::await_tool_approval(
        env.host(),
        env.client()?,
        &request.to_json(),
        request.signal.is_cancelled(),
        &approval,
        true,
        true,
    )
    .await
    .map_err(|error| ToolError::Failed(error.message))?;
    if decision == "accept" || decision == "acceptForSession" {
        return Ok(None);
    }
    Ok(Some(tool_result(&if decision == "cancel" {
        json!({ "status": "cancelled", "next": "Nobody answered the card, so nothing changed." })
    } else {
        json!({ "status": "declined", "next": "The user selected Deny, so nothing changed. Do not try again for this request." })
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Service(Mutex<Vec<String>>);

    impl ProjectTools for Service {
        fn call(&self, channel: &str, payload: Value) -> BoxFuture<Result<Value, String>> {
            let mut agents = self.0.lock().unwrap();
            let agent = payload["agentId"].as_str().unwrap_or_default().to_string();
            match channel {
                "projects:create" => agents.push("made".into()),
                "projects:add-agent" if agent == "busy" => return Box::pin(async { Err("The agent works.".to_string()) }),
                "projects:add-agent" => agents.push(agent),
                "projects:remove-agent" => agents.retain(|id| *id != agent),
                other => panic!("{other}"),
            }
            let project = json!({ "id": "p1", "name": "Shop", "agentIds": *agents });
            Box::pin(async move { Ok(json!({ "project": project, "agents": [], "folders": [] })) })
        }
    }

    async fn created(existing: &[&str]) -> Value {
        let service: Arc<dyn ProjectTools> = Arc::new(Service::default());
        let arguments = json!({ "name": "Shop", "mainFolder": "/shop", "existingAgentIds": existing });
        shown(&create(&service, arguments.as_object().unwrap()).await.unwrap())
    }

    #[tokio::test]
    async fn a_new_project_takes_the_existing_agents() {
        let project = created(&["a1", "a2"]).await;
        assert_eq!(project["id"], "p1");
        assert_eq!(project["name"], "Shop");
        assert_eq!(project["agentIds"], json!(["a1", "a2"]));
        assert_eq!(project.get("notMoved"), None);
        assert_eq!(created(&[]).await["agentIds"], json!(["made"]));
        let some = created(&["busy", "a1"]).await;
        assert_eq!(some["agentIds"], json!(["a1"]));
        assert_eq!(some["notMoved"], json!(["busy: The agent works."]));
        assert_eq!(created(&["busy"]).await["agentIds"], json!(["made"]));
    }
}
