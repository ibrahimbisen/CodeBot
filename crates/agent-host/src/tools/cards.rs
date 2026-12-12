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
