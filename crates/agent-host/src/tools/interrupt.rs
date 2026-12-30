//! `interrupt_agent` (`AgentInterruptTool.handle` of `agent-interrupt-tool.ts`): an agent stops the turn that another
//! agent runs for its own message, and cancels its own queued messages to that agent. The checks of the arguments and
//! of the target are here; the work on the mailbox and the provider is the environment's
//! ([`super::env::ToolEnv::interrupt_agent`]).
use super::agents::unknown_agent_message;
use super::call::param;
use super::dispatch::Cx;
use super::env::Res;
use super::schema::{Z, trimmed};
use super::{errors, share, turn};
use crate::texts::text;
use codebot_runtime::tools::{ToolError, tool_failure};
use serde_json::{Map, Value};

/// `interruptAgentToolSchema`.
fn schema() -> Z {
    Z::strict(vec![("agentId", trimmed(1, 128)), ("reason", trimmed(1, 2_000).opt())])
}

/// `handle(params, callerAgentId, requesterIds)`.
pub async fn handle(cx: &Cx<'_>, params: &Value, caller: &str) -> Res<Value> {
    let env = cx.env;
    let empty = Value::Object(Map::new());
    let arguments = match params.get("arguments") {
        None | Some(Value::Null) => &empty,
        Some(value) => value,
    };
    let args = schema().safe_parse(Some(arguments)).map_err(|issues| errors::invalid(issues, false))?;
    let agent_id = args.get("agentId").and_then(Value::as_str).unwrap_or_default().to_string();
    let reason = args.get("reason").and_then(Value::as_str).map(str::to_string);
    if agent_id == caller {
        return Ok(tool_failure(&text("error.backend.interruptSelf")));
    }
    let agents = env.list_agents()?;
    if !agents.iter().any(|agent| agent.get("id").and_then(Value::as_str) == Some(agent_id.as_str())) {
        let candidates: Vec<Value> =
            agents.into_iter().filter(|agent| agent.get("id").and_then(Value::as_str) != Some(caller)).collect();
        return Err(ToolError::failed(unknown_agent_message(&agent_id, &candidates)));
    }
    let mut requester_ids = turn::member_requesters(cx, caller, param(params, "turnId"))?;
    if let Some(member) = env.agent_member(caller)?
        && !requester_ids.contains(&member)
    {
        requester_ids.push(member);
    }
    let audience = share::audience(env, caller, param(params, "threadId"), param(params, "turnId"))?;
    env.interrupt_agent(params, &agent_id, reason.as_deref(), caller, &requester_ids, &audience).await
}
