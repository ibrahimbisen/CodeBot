//! `handleDeleteAgentTool` (delete-agent-tool.ts): other agents, deleted with their sidebar places after one owner card.
use super::env::{Res, ToolEnv};
use super::host_env::HostEnv;
use super::request::ToolRequest;
use crate::texts::{Param, text_with};
use codebot_runtime::tools::{tool_failure, tool_result};
use serde_json::{Value, json};

const DELETE_AGENT_LIMIT: usize = 20;
const IDENTIFIER_LIMIT: usize = 200;

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn agent_ids(args: &Value) -> Result<Vec<String>, String> {
    let Some(object) = args.as_object() else {
        return Err("Invalid input: expected object. Correct the arguments and retry.".into());
    };
    if let Some(extra) = object.keys().find(|key| *key != "agentIds") {
        return Err(format!("Unrecognized key: \"{extra}\". delete_agent takes only: agentIds. Correct the arguments and retry."));
    }
    let Some(list) = object.get("agentIds").and_then(Value::as_array) else {
        return Err("agentIds: Invalid input: expected array. Correct the arguments and retry.".into());
    };
    if list.is_empty() || list.len() > DELETE_AGENT_LIMIT {
        return Err(format!("agentIds must have 1 to {DELETE_AGENT_LIMIT} ids. Correct the arguments and retry."));
    }
    let mut ids: Vec<String> = Vec::new();
    for item in list {
        let id = item.as_str().map(super::schema::js_trim).unwrap_or_default();
        if id.is_empty() || id.encode_utf16().count() > IDENTIFIER_LIMIT {
            return Err("agentIds: each id is an agent id from list_agents. Correct the arguments and retry.".into());
        }
        if ids.iter().any(|known| known == id) {
            return Err("agentIds: Pass each agent id once. Correct the arguments and retry.".into());
        }
        ids.push(id.to_string());
    }
    Ok(ids)
}

fn card_label(agent: &Value, agents: &[Value]) -> String {
    let (id, name) = (text(agent, "id"), text(agent, "name"));
    if agents.iter().any(|other| text(other, "id") != id && text(other, "name") == name) {
        format!("{name} ({id})")
    } else {
        name.to_string()
    }
}

pub async fn handle(env: &HostEnv, request: &ToolRequest, params: &Value, sender: &str) -> Res<Value> {
    let ids = match agent_ids(params.get("arguments").unwrap_or(&Value::Null)) {
        Ok(ids) => ids,
        Err(message) => return Ok(tool_failure(&message)),
    };
    if ids.iter().any(|id| id == sender) {
        return Ok(tool_failure(
            "You cannot delete yourself. Remove your id and retry for the others. To delete you, the user opens your menu in the sidebar and selects Delete agent.",
        ));
    }
    let (thread_id, turn_id) = (text(params, "threadId"), text(params, "turnId"));
    if !super::turn::requested_by_person_in(env, sender, turn_id, thread_id)? {
        return Ok(tool_failure(
            "Only a person's message, in your CodeBot chat or a thread they opened, can delete an agent. Do not retry in this turn: tell the user to send the request there as a new message, or to delete the agent from its menu in the sidebar.",
        ));
    }
    let agents = env.store_list()?;
    let mut targets: Vec<Value> = Vec::new();
    for id in &ids {
        match agents.iter().find(|agent| text(agent, "id") == id) {
            Some(agent) => targets.push(agent.clone()),
            None => return Ok(tool_failure(&text_with("error.agent.unknown", &[("id", Param::Text(id))]))),
        }
    }
    let host = env.host();
    let busy: Vec<Value> = targets
        .iter()
        .filter_map(|agent| {
            crate::lifecycle::removal::ensure_deletable(host, text(agent, "id")).err().map(|error| {
                json!({ "agentId": text(agent, "id"), "name": text(agent, "name"), "error": env.redact_mcp(&error.message) })
            })
        })
        .collect();
    if !busy.is_empty() {
        return Ok(tool_failure(&format!(
            "No agent was deleted, and no card was shown. These agents cannot be deleted now: {}. Tell the user, or retry without them.",
            Value::Array(busy)
        )));
    }
    let labels: Vec<String> = targets.iter().map(|agent| card_label(agent, &agents)).collect();
    let reason = text_with("status.agent.deleteAgents", &[("agents", Param::Text(&labels.join(", ")))]);
    let decision = super::cards::owner_approval(env, request, params, sender, &reason).await?;
    if decision == "cancel" {
        return Ok(tool_result(&json!({ "status": "cancelled", "next": "Nobody answered the card, so no agent was deleted." })));
    }
    if decision != "accept" && decision != "acceptForSession" {
        return Ok(tool_result(&json!({
            "status": "declined",
            "next": "The user selected Deny, so no agent was deleted. Do not delete them another way, and do not ask again for this request.",
        })));
    }
    let mut results: Vec<Value> = Vec::new();
    for agent in &targets {
        let (id, name) = (text(agent, "id"), text(agent, "name"));
        match crate::lifecycle::removal::delete_with_places(host, id).await {
            Ok(_) => results.push(json!({ "agentId": id, "name": name, "ok": true })),
            Err(error) => {
                let error = env.redact_mcp(&error.message);
                tracing::warn!(agent_id = %id, "An agent in delete_agent was not deleted.");
                results.push(json!({ "agentId": id, "name": name, "ok": false, "error": error }));
            }
        }
    }
    let count = results.iter().filter(|result| result["ok"] == true).count();
    let mut out = json!({ "status": "deleted", "deleted": count, "failed": results.len() - count, "results": results });
    if count < targets.len() {
        out["next"] = json!("Tell the user which agents were not deleted, and why. Do not delete their folders or files another way.");
    }
    Ok(tool_result(&out))
}
