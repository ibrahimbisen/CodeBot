//! What the router reads about the turn of a call: who asked (`#requestedByPerson`, `#turnRequesters`,
//! `#memberRequesters`, `#fromRemoteMember`, `#servesTeammateRequest`) and the routine run of the turn
//! (`#runRoutinePause`, `#endRoutineRunTurn`).
use super::dispatch::Cx;
use super::env::{Res, ToolEnv};
use super::state::{RoutineRunTurn, RunEnd, RunPause};
use serde_json::Value;

/// `SIGNED_OUT_CHANNEL_MEMBER_ID`.
pub const SIGNED_OUT_MEMBER_ID: &str = "local";

fn delivery_text<'a>(context: &'a Value, key: &str) -> &'a str {
    context.pointer(&format!("/delivery/{key}")).and_then(Value::as_str).unwrap_or_default()
}

fn sender_kind(context: &Value) -> &str {
    context.pointer("/delivery/sender/kind").and_then(Value::as_str).unwrap_or_default()
}

/// `#remoteMember(messageId)`.
pub fn remote_member(cx: &Cx<'_>, message_id: &str) -> Res<bool> {
    remote_member_in(cx.env, message_id)
}

pub(crate) fn remote_member_in(env: &dyn ToolEnv, message_id: &str) -> Res<bool> {
    match env.sender_member(message_id)? {
        Some(member) => env.remote_person(member.get("id").and_then(Value::as_str).unwrap_or_default()),
        None => Ok(false),
    }
}

/// `#requestedByPerson(agentId, turnId, threadId)`.
pub fn requested_by_person(cx: &Cx<'_>, agent_id: &str, turn_id: &str, thread_id: &str) -> Res<bool> {
    requested_by_person_in(cx.env, agent_id, turn_id, thread_id)
}

/// `#requestedByPerson(agentId, turnId, threadId)` with only the services.
pub fn requested_by_person_in(env: &dyn ToolEnv, agent_id: &str, turn_id: &str, thread_id: &str) -> Res<bool> {
    let execution = env.public_thread_id(agent_id, thread_id)?;
    let deliveries = env.find_deliveries_by_turn(agent_id, turn_id)?;
    if deliveries.is_empty() {
        return Ok(false);
    }
    for context in &deliveries {
        if sender_kind(context) != "user" || remote_member_in(env, delivery_text(context, "messageId"))? {
            return Ok(false);
        }
    }
    if !env.is_execution_thread(&execution)? {
        return Ok(true);
    }
    Ok(env.is_person_thread(agent_id, &execution)?
        && env.link_for_thread(&execution)?.is_none()
        && env.channel_for_thread(&execution)?.is_none())
}

/// `#turnRequesters(agentId, turnId)`.
pub fn turn_requesters(cx: &Cx<'_>, agent_id: &str, turn_id: &str) -> Res<Vec<String>> {
    turn_requesters_in(cx.env, agent_id, turn_id)
}

/// [`turn_requesters`] with only the services.
pub fn turn_requesters_in(env: &dyn ToolEnv, agent_id: &str, turn_id: &str) -> Res<Vec<String>> {
    let mut ids: Vec<String> = Vec::new();
    for context in env.asking_deliveries(agent_id, turn_id)? {
        if sender_kind(&context) != "user" {
            continue;
        }
        let id = env
            .sender_member(delivery_text(&context, "messageId"))?
            .and_then(|member| member.get("id").and_then(Value::as_str).map(str::to_string))
            .unwrap_or_else(|| SIGNED_OUT_MEMBER_ID.to_string());
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    Ok(ids)
}

/// `#memberRequesters(agentId, turnId)`.
pub fn member_requesters(cx: &Cx<'_>, agent_id: &str, turn_id: &str) -> Res<Vec<String>> {
    member_requesters_in(cx.env, agent_id, turn_id)
}

/// [`member_requesters`] with only the services.
pub fn member_requesters_in(env: &dyn ToolEnv, agent_id: &str, turn_id: &str) -> Res<Vec<String>> {
    let mut ids: Vec<String> = Vec::new();
    let mut add = |id: String| {
        if !ids.contains(&id) {
            ids.push(id);
        }
    };
    for context in env.asking_deliveries(agent_id, turn_id)? {
        let message_id = delivery_text(&context, "messageId");
        if matches!(sender_kind(&context), "agent" | "routine") {
            for id in env.requester_ids(message_id)? {
                if env.limited_person(&id)? {
                    add(id);
                }
            }
            continue;
        }
        if let Some(member) = env.sender_member(message_id)?
            && let id = member.get("id").and_then(Value::as_str).unwrap_or_default()
            && !crate::member_rules::is_person_at_this_app(id)
            && remote_member_in(env, message_id)?
        {
            add(id.to_string());
        }
    }
    Ok(ids)
}

pub fn asking_agents(env: &dyn ToolEnv, agent_id: &str, turn_id: &str) -> Res<Vec<String>> {
    let deliveries = env.origin_deliveries(agent_id, turn_id)?;
    let asking = deliveries.iter().filter(|context| sender_kind(context) == "agent");
    Ok(asking.filter_map(|context| context.pointer("/delivery/sender/agentId")?.as_str()).map(str::to_string).collect())
}

/// The members whose own message is in the turn (a `user` delivery with a sender member; not the requesters that an
/// agent message carries). A thread that the turn starts is recorded for the limited ones of them.
pub fn message_senders_in(env: &dyn ToolEnv, agent_id: &str, turn_id: &str) -> Res<Vec<String>> {
    let mut ids: Vec<String> = Vec::new();
    for context in env.asking_deliveries(agent_id, turn_id)? {
        if sender_kind(&context) != "user" {
            continue;
        }
        if let Some(member) = env.sender_member(delivery_text(&context, "messageId"))?
            && let Some(id) = member.get("id").and_then(Value::as_str)
            && !ids.iter().any(|known| known == id)
        {
            ids.push(id.to_string());
        }
    }
    Ok(ids)
}

/// `#fromRemoteMember(agentId, turnId)`.
pub fn from_remote_member(cx: &Cx<'_>, agent_id: &str, turn_id: &str) -> Res<bool> {
    from_remote_member_in(cx.env, agent_id, turn_id)
}

/// [`from_remote_member`] with only the services (the engine's `velm.fromRemoteMember` port).
pub fn from_remote_member_in(env: &dyn ToolEnv, agent_id: &str, turn_id: &str) -> Res<bool> {
    Ok(!member_requesters_in(env, agent_id, turn_id)?.is_empty())
}

/// `#servesTeammateRequest(agentId, turnId, executionThreadId)`.
pub fn serves_teammate_request(cx: &Cx<'_>, agent_id: &str, turn_id: &str, execution: &str) -> Res<bool> {
    let deliveries = cx.env.find_deliveries_by_turn(agent_id, turn_id)?.len();
    Ok(deliveries > 0
        && cx.env.channel_for_thread(execution)?.is_none()
        && cx.env.open_teammate_request_ids(agent_id, turn_id)?.len() == deliveries)
}

/// The routine pause of a run (`{ agentId, routineId, scheduledFor }`).
pub struct RunPauseCall {
    pub agent_id: String,
    pub routine_id: String,
    pub scheduled_for: String,
}

/// `#runRoutinePause(params, senderAgentId)`.
pub fn run_routine_pause(cx: &Cx<'_>, params: &Value, sender: &str) -> Res<Option<RunPauseCall>> {
    let Some(args) = params.get("arguments").and_then(Value::as_object) else { return Ok(None) };
    if params.get("tool").and_then(Value::as_str) != Some("update_routine") || args.get("active") != Some(&Value::Bool(false)) {
        return Ok(None);
    }
    let agent_ok = match args.get("agentId") {
        None => true,
        Some(agent) => agent.as_str() == Some(sender),
    };
    let Some(routine_id) = args.get("routineId").and_then(Value::as_str).filter(|_| agent_ok) else { return Ok(None) };
    let turn_id = params.get("turnId").and_then(Value::as_str).unwrap_or_default();
    let own_run = cx
        .env
        .find_deliveries_by_turn(sender, turn_id)?
        .into_iter()
        .filter_map(|context| context.pointer("/delivery/sender").cloned())
        .find(|delivery_sender| {
            delivery_sender.get("kind").and_then(Value::as_str) == Some("routine")
                && delivery_sender.get("routineId").and_then(Value::as_str) == Some(routine_id)
        });
    let Some(own_run) = own_run else { return Ok(None) };
    let active = cx.env.routines_list_for(sender)?.iter().any(|routine| {
        routine.get("id").and_then(Value::as_str) == Some(routine_id) && routine.get("active") == Some(&Value::Bool(true))
    });
    Ok(active.then(|| RunPauseCall {
        agent_id: sender.to_string(),
        routine_id: routine_id.to_string(),
        scheduled_for: own_run.get("scheduledFor").and_then(Value::as_str).unwrap_or_default().to_string(),
    }))
}

/// `#endRoutineRunTurn(params, ended)`: the results of the resumed pauses.
pub fn end_routine_run_turn(cx: &Cx<'_>, params: &Value, ended: RunEnd) -> Res<Vec<String>> {
    let turn_id = params.get("turnId").and_then(Value::as_str).unwrap_or_default();
    let run_turn = cx.state.routine_run_turn(turn_id);
    let ended = if run_turn.as_ref().and_then(|turn| turn.ended) == Some(RunEnd::Failed) { RunEnd::Failed } else { ended };
    cx.state.note_routine_run_turn(turn_id, RoutineRunTurn { ended: Some(ended), paused: Vec::new() });
    let mut results = Vec::new();
    for pause in run_turn.map(|turn| turn.paused).unwrap_or_default() {
        results.push(cx.env.resume_after_run_pause(&pause.to_json(), params)?);
    }
    Ok(results)
}

/// A pause to keep for the turn.
pub fn run_pause(call: &RunPauseCall, updated_at: &str) -> RunPause {
    RunPause { agent_id: call.agent_id.clone(), routine_id: call.routine_id.clone(), updated_at: updated_at.to_string() }
}
