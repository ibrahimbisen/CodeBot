//! The agent helpers of the router: `unknownAgentMessage` (`src/backend/agent/unknown-agent.ts`), the agents that a
//! turn may reach (`#reachableAgents`) and the `list_agents` tool.
use super::codebot::listed_description;
use super::dispatch::Cx;
use super::env::Res;
use super::share;
use super::turn;
use crate::contracts::{is_generated_agent_id, is_uuid_v4};
use crate::texts::{Param, text_with};
use codebot_runtime::tools::tool_result;
use codebot_runtime::turn_lifecycle::util::{date_parse, iso};
use serde_json::{Map, Value, json};
use std::collections::HashSet;

/// `AGENT_ACCESS_LEVELS`, lowest first.
const ACCESS_LEVELS: [&str; 4] = ["none", "view", "chat", "manage"];

/// `agentAccessRank(level)` (`-1` for a level that is not known).
fn access_rank(level: &str) -> isize {
    ACCESS_LEVELS.iter().position(|known| *known == level).map_or(-1, |rank| rank as isize)
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn may_chat(cx: &Cx<'_>, person: &str, agent_id: &str) -> Res<bool> {
    Ok(access_rank(&cx.env.person_agent_level(person, agent_id)?) >= access_rank("chat"))
}

pub fn member_reaches(cx: &Cx<'_>, member: &str, agent_id: &str) -> Res<bool> {
    Ok(may_chat(cx, member, agent_id)? && share::all_read(cx.env, &[member.to_string()], agent_id, &share::Chat::Main)?)
}

/// `#reachableAgents(senderAgentId, requesterIds)`: the sender, and each agent that every requester may chat with and
/// whose main chat every member of the audience reads. The flag tells that the audience rule left an agent out.
pub fn reachable_agents(
    cx: &Cx<'_>,
    sender: &str,
    turn_id: &str,
    requester_ids: &[String],
    audience: &[String],
) -> Res<(Vec<Value>, bool)> {
    let member = cx.env.agent_member(sender)?;
    let asking = if member.is_some() { turn::asking_agents(cx.env, sender, turn_id)? } else { Vec::new() };
    let mut reachable = Vec::new();
    let mut left_out = false;
    for agent in cx.env.list_agents()? {
        let id = text(&agent, "id");
        let mut allowed = true;
        if id != sender {
            for person in requester_ids {
                if !may_chat(cx, person, id)? {
                    allowed = false;
                    break;
                }
            }
            if allowed && !share::all_read(cx.env, audience, id, &share::Chat::Main)? {
                allowed = false;
                left_out = true;
            }
            if allowed
                && let Some(member) = &member
                && !asking.iter().any(|agent_id| agent_id == id)
            {
                allowed = member_reaches(cx, member, id)?;
            }
        }
        if allowed {
            reachable.push(agent);
        }
    }
    Ok((reachable, left_out))
}

const OTHER_SERVERS_NOTE: &str = "The agents of the other servers of your user. Message one with send_message and its whole id. A message to a server that is offline waits there for at most 7 days. A reply arrives in this chat.";

pub fn peers_open(cx: &Cx<'_>, sender: &str, thread_id: &str, turn_id: &str, addresses: &[String]) -> Res<bool> {
    let env = cx.env;
    if env.agent_member(sender)?.is_some() {
        let asking = turn::asking_agents(env, sender, turn_id)?;
        if addresses.is_empty() || addresses.iter().any(|address| !asking.contains(address)) {
            return Ok(false);
        }
    }
    if !turn::member_requesters(cx, sender, turn_id)?.is_empty()
        || !share::audience(env, sender, thread_id, turn_id)?.is_empty()
    {
        return Ok(false);
    }
    let execution = env.public_thread_id(sender, thread_id)?;
    Ok(env.channel_for_thread(&execution)?.is_none()
        && env.link_for_thread(&execution)?.is_none()
        && !env.answers_messaging_request(sender, turn_id)?)
}

/// `new Date(ms).toISOString()`.
fn iso_at(ms: f64) -> String {
    iso(ms.trunc() as i64)
}

/// `list_agents`: the agents the turn may reach, with their state.
pub async fn list_agents(cx: &Cx<'_>, sender: &str, thread_id: &str, turn_id: &str) -> Res<Value> {
    let env = cx.env;
    let unresolved: HashSet<String> = env
        .unresolved_deliveries()?
        .iter()
        .filter_map(|context| context.pointer("/delivery/recipientAgentId").and_then(Value::as_str))
        .map(str::to_string)
        .collect();
    let open_waits = env.waits_count_by_agent()?;
    let requester_ids = turn::member_requesters(cx, sender, turn_id)?;
    let audience = share::audience(env, sender, thread_id, turn_id)?;
    let (reachable, left_out) = reachable_agents(cx, sender, turn_id, &requester_ids, &audience)?;
    let mut agents = Vec::new();
    for agent in reachable {
        let id = text(&agent, "id");
        let queue = env.list_queue(id)?;
        let deliveries = queue.get("deliveries").and_then(Value::as_array).cloned().unwrap_or_default();
        let queued = deliveries.iter().filter(|delivery| text(delivery, "status") == "queued").count();
        let working = env.runs_turn(id)? || unresolved.contains(id);
        let mut active_turn = env
            .working_snapshot(id)?
            .and_then(|snapshot| snapshot.get("activeTurnId").and_then(Value::as_str).map(str::to_string));
        if active_turn.is_none() {
            active_turn = env.working_channel_snapshots(id)?.iter().find_map(|snapshot| {
                snapshot.get("activeTurnId").and_then(Value::as_str).filter(|turn| !turn.is_empty()).map(str::to_string)
            });
        }
        let (started_at, last_event_at) = env.turn_activity(id, active_turn.as_deref())?;
        let waiting_for = if working { env.waits_for(id)? } else { Vec::new() };
        let last_activity = deliveries.iter().fold(last_event_at.unwrap_or(0.0).max(started_at.unwrap_or(0.0)), |latest, delivery| {
            let created = delivery.get("createdAt").and_then(Value::as_str).and_then(date_parse).unwrap_or(0);
            latest.max(created as f64)
        });
        let mut entry = Map::new();
        for key in ["id", "name", "title"] {
            if let Some(value) = agent.get(key) {
                entry.insert(key.into(), value.clone());
            }
        }
        entry.insert("description".into(), json!(listed_description(text(&agent, "description"))));
        let status = if working {
            "working"
        } else if queued > 0 {
            "queued"
        } else {
            "ready"
        };
        entry.insert("status".into(), json!(status));
        entry.insert("queuedMessages".into(), json!(queued));
        if working && let Some(started_at) = started_at {
            entry.insert("turnStartedAt".into(), json!(iso_at(started_at)));
        }
        if !waiting_for.is_empty() {
            entry.insert("waitingFor".into(), Value::Array(waiting_for));
        }
        if last_activity > 0.0 {
            entry.insert("lastActivityAt".into(), json!(iso_at(last_activity)));
        }
        if let Some((_, count)) = open_waits.iter().find(|(agent_id, _)| agent_id == id) {
            entry.insert("openWaits".into(), json!(count));
        }
        agents.push(Value::Object(entry));
    }
    let servers = if peers_open(cx, sender, thread_id, turn_id, &[])? { env.peer_directory().await? } else { Vec::new() };
    let mut listed = json!({ "agents": agents });
    if !servers.is_empty() {
        listed["otherServers"] = Value::Array(servers);
        listed["otherServersNote"] = json!(OTHER_SERVERS_NOTE);
    }
    let result = tool_result(&listed);
    Ok(if left_out { share::with_left_out(result) } else { result })
}

const NEAR_ID_EDITS: usize = 2;

/// `unknownAgentMessage(id, candidates)`.
pub fn unknown_agent_message(id: &str, candidates: &[Value]) -> String {
    let prefixed = is_uuid_v4(id).then(|| format!("agent-{id}"));
    let near: Vec<&Value> = candidates
        .iter()
        .filter(|agent| {
            let agent_id = agent.get("id").and_then(Value::as_str).unwrap_or_default();
            is_generated_agent_id(agent_id)
                && (prefixed.as_deref() == Some(agent_id) || within_edits(id, agent_id, NEAR_ID_EDITS))
        })
        .collect();
    match near.as_slice() {
        [near] => {
            let name = serde_json::to_string(near.get("name").unwrap_or(&Value::Null)).unwrap_or_default();
            let near_id = near.get("id").and_then(Value::as_str).unwrap_or_default();
            text_with(
                "error.backend.agentIdNear",
                &[("id", Param::Text(id)), ("name", Param::Text(&name)), ("nearId", Param::Text(near_id))],
            )
        }
        _ => text_with("error.backend.agentIdUnknown", &[("id", Param::Text(id))]),
    }
}

/// `withinEdits(from, to, limit)`: the edit distance of the UTF-16 units is at most `limit`.
fn within_edits(from: &str, to: &str, limit: usize) -> bool {
    let from: Vec<u16> = from.encode_utf16().collect();
    let to: Vec<u16> = to.encode_utf16().collect();
    if from.len().abs_diff(to.len()) > limit {
        return false;
    }
    let mut previous: Vec<usize> = (0..=to.len()).collect();
    for row in 1..=from.len() {
        let mut current = vec![row];
        for column in 1..=to.len() {
            let change = usize::from(from[row - 1] != to[column - 1]);
            let value = (previous[column] + 1).min(current[column - 1] + 1).min(previous[column - 1] + change);
            current.push(value);
        }
        if current.iter().min().copied().unwrap_or(0) > limit {
            return false;
        }
        previous = current;
    }
    previous[to.len()] <= limit
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_count_as_the_typescript_counts_them() {
        assert!(within_edits("agent-abc", "agent-abd", 2));
        assert!(!within_edits("agent-abc", "agent-xyz", 2));
        assert!(within_edits("", "ab", 2));
        assert!(!within_edits("", "abc", 2));
    }
}
