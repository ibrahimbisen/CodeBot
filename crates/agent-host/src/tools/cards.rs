//! `#postSystemCard(agentId, threadId, turnId, card)`: a system message of the turn in the chat (or the thread) that
//! runs the turn, kept with its event and shown in the windows.
use super::env::Res;
use super::host_env::HostEnv;
use codebot_runtime::tools::ToolError;
use serde_json::{Value, json};

#[allow(clippy::too_many_arguments)]
pub fn post_system_card(
    env: &HostEnv,
    agent_id: &str,
    thread_id: &str,
    turn_id: &str,
    item_type: &str,
    text: &str,
    event_type: &str,
    detail: Value,
) -> Res<()> {
    let host = env.host();
    let side = host
        .conversation()
        .with(host, |runtime| runtime.is_execution_thread(Some(thread_id)))
        .map_err(ToolError::Failed)?;
    let message = json!({
        "id": crate::files::random_uuid(),
        "turnId": turn_id,
        "author": "system",
        "source": "system",
        "status": "completed",
        "createdAt": codebot_db::schema::now_iso(),
        "itemType": item_type,
        "text": text,
    });
    crate::routines::append_event(host, agent_id, side.then_some(thread_id), message, event_type, detail)
        .map_err(|error| ToolError::Failed(error.message))
}

/// `#ownerApproval(client, request, params, senderAgentId, reason)`: the owner's card; its decision.
pub async fn owner_approval(
    env: &HostEnv,
    request: &super::request::ToolRequest,
    params: &Value,
    sender: &str,
    reason: &str,
) -> Res<String> {
    use super::env::ToolEnv;
    let thread_id = params.get("threadId").and_then(Value::as_str).unwrap_or_default();
    let approval = json!({
        "requestId": request.id_json(),
        "agentId": sender,
        "threadId": env.public_thread_id(sender, thread_id)?,
        "turnId": params.get("turnId").cloned().unwrap_or(Value::Null),
        "kind": "permissions",
        "command": null,
        "cwd": null,
        "reason": reason,
        "grantRoot": null,
        "permissions": null,
    });
    crate::attention::await_tool_approval(
        env.host(),
        env.client()?,
        &request.to_json(),
        request.signal.is_cancelled(),
        &approval,
        true,
        true,
    )
    .await
    .map_err(|error| ToolError::Failed(error.message))
}
