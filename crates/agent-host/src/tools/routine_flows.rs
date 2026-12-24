//! The routine flow tools of an agent (`handleRoutineFlowTool` of `routine-flow-tools.ts`): `list_routine_flows`,
//! `connect_routine_agents` and `disconnect_routine_agents`. The argument checks, the graph rules
//! (`routineFlowConnectProblem`, `routineFlowDepths`) and the texts are the TS ones (`routine-flow-store.ts`,
//! `routine-flow-graph.ts`, `RoutineFlows.canvas|connect|disconnect`). The SQL is the catalogue of
//! `codebot_db::routine_extras`; a link write is its compare-and-swap endpoint (`createLink`, `deleteLinks`).
use super::env::Res;
use super::errors;
use super::host_env::{HostEnv, failed};
use super::schema::{Z, text, text_max};
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::routine_crud;
use crate::texts::{Param, text as source_text, text_with};
use codebot_runtime::js_text::js_trim;
use codebot_runtime::tools::{tool_failure, tool_result};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

/// `INPUT_LIMITS.identifier`, `INPUT_LIMITS.routineInstruction`, `INPUT_LIMITS.routineFlowLinks`.
const IDENTIFIER: usize = 128;
const ROUTINE_INSTRUCTION: usize = 100_000;
const ROUTINE_FLOW_LINKS: usize = 50;
/// `LINK_WRITE_ATTEMPTS`.
const LINK_WRITE_ATTEMPTS: usize = 5;

/// A `RoutineFlowError`: a refusal that the model reads (`codeBotToolFailure(message)`).
enum FlowError {
    Refused(String),
    Failed(AgentError),
}

impl From<AgentError> for FlowError {
    fn from(error: AgentError) -> Self {
        FlowError::Failed(error)
    }
}

type F<T> = Result<T, FlowError>;

fn refused<T>(key: &str) -> F<T> {
    Err(FlowError::Refused(source_text(key)))
}

#[derive(Clone)]
pub(crate) struct Link {
    id: String,
    routine_id: String,
    pub(crate) from: String,
    pub(crate) to: String,
    pub(crate) instruction: String,
    pub(crate) created_at: String,
}

impl Link {
    fn from_row(row: &Value) -> Self {
        let column = |key: &str| match row.get(key) {
            Some(Value::String(text)) => text.clone(),
            Some(Value::Null) | None => String::new(),
            Some(other) => other.to_string(),
        };
        Link {
            id: column("link_id"),
            routine_id: column("routine_id"),
            from: column("from_agent_id"),
            to: column("to_agent_id"),
            instruction: column("instruction"),
            created_at: column("created_at"),
        }
    }
}

fn list_schema() -> Z {
    Z::strict(vec![("agentId", text(1, IDENTIFIER).opt())])
}

fn connect_schema() -> Z {
    Z::strict(vec![
        ("routineId", text(1, IDENTIFIER)),
        ("fromAgentId", text(1, IDENTIFIER)),
        ("toAgentId", text(1, IDENTIFIER)),
        ("instruction", text_max(ROUTINE_INSTRUCTION).opt()),
    ])
}

fn disconnect_schema() -> Z {
    Z::strict(vec![("linkId", text(1, IDENTIFIER))])
}

pub(crate) fn string<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// One statement of the catalogue (`db:routineextras.q`).
pub(crate) fn query(host: &Arc<AgentHost>, op: &str, args: Value) -> AgentResult<Value> {
    host.store()?
        .database()
        .with(|db| codebot_db::routine_extras::call(db, "q", &json!({ "op": op, "args": args })))
}

fn endpoint(host: &Arc<AgentHost>, method: &str, input: Value) -> AgentResult<Value> {
    host.store()?
        .database()
        .with(|db| codebot_db::routine_extras::call(db, method, &input))
}

/// `linksForRoutines(routineIds)`.
pub(crate) fn links_for_routines(host: &Arc<AgentHost>, routine_ids: &[String]) -> AgentResult<Vec<Link>> {
    if routine_ids.is_empty() {
        return Ok(Vec::new());
    }
    let ids = serde_json::to_string(routine_ids).unwrap_or_else(|_| "[]".into());
    let rows = query(host, "fLinksForRoutines", json!([ids]))?;
    Ok(rows
        .as_array()
        .map(|rows| rows.iter().map(Link::from_row).collect())
        .unwrap_or_default())
}

/// `link(linkId)`.
fn link(host: &Arc<AgentHost>, link_id: &str) -> AgentResult<Option<Link>> {
    let row = query(host, "fLink", json!([link_id]))?;
    Ok(if row.is_object() {
        Some(Link::from_row(&row))
    } else {
        None
    })
}

/// `routineOwner(routineId)`.
fn routine_owner(host: &Arc<AgentHost>, routine_id: &str) -> AgentResult<Option<String>> {
    let row = query(host, "routineOwner", json!([routine_id]))?;
    Ok(match row.get("agent_id") {
        Some(Value::String(id)) => Some(id.clone()),
        Some(Value::Null) | None => None,
        Some(other) => Some(other.to_string()),
    })
}

/// `routineIdsTouching(agentId)`.
fn routine_ids_touching(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<Vec<String>> {
    let rows = query(host, "fRoutineIdsTouching", json!([agent_id, agent_id]))?;
    Ok(rows
        .as_array()
        .map(|rows| {
            rows.iter()
                .map(|row| string(row, "routine_id").to_string())
                .collect()
        })
        .unwrap_or_default())
}

/// `routineFlowRoutines(...).get(agentId, routineId)` with `agentId` from the record's owner.
fn owner_routine(host: &Arc<AgentHost>, routine_id: &str) -> AgentResult<Option<Value>> {
    let Some(owner) = routine_owner(host, routine_id)? else {
        return Ok(None);
    };
    // A deleted owner has no routines (the TS store answers null).
    Ok(routine_crud::get_record(host, &owner, routine_id)
        .ok()
        .flatten())
}

/// `agentsOfRoutine(routineId)`: the owner and every agent of the links, without repeats.
pub(crate) fn agents_of_routine(host: &Arc<AgentHost>, routine_id: &str) -> AgentResult<Vec<String>> {
    let mut agents = Vec::new();
    if let Some(owner) = routine_owner(host, routine_id)? {
        agents.push(owner);
    }
    for link in links_for_routines(host, &[routine_id.to_string()])? {
        for id in [link.from, link.to] {
            if !agents.contains(&id) {
                agents.push(id);
            }
        }
    }
    Ok(agents)
}

/// `changed(agentIds)`: `routine-flows-changed` for each agent.
pub(crate) fn changed(host: &Arc<AgentHost>, agent_ids: &[String]) {
    for agent_id in agent_ids {
        host.emit(json!({ "type": "routine-flows-changed", "agentId": agent_id }));
    }
}

/// `routineFlowDepths(ownerAgentId, links)`.
pub(crate) fn depths(owner: &str, links: &[Link]) -> HashMap<String, usize> {
    let mut depth = HashMap::from([(owner.to_string(), 0)]);
    let mut queue = VecDeque::from([owner.to_string()]);
    while let Some(next) = queue.pop_front() {
        let current = depth.get(&next).copied().unwrap_or(0);
        for link in links {
            if link.from != next
                || depth
                    .get(&link.to)
                    .is_some_and(|known| *known > current)
            {
                continue;
            }
            depth.insert(link.to.clone(), current + 1);
            queue.push_back(link.to.clone());
        }
    }
    depth
}

/// `reaches(links, start, target)`.
fn reaches(links: &[Link], start: &str, target: &str) -> bool {
    let mut seen = HashSet::new();
    let mut queue = VecDeque::from([start.to_string()]);
    while let Some(next) = queue.pop_front() {
        if next == target {
            return true;
        }
        if !seen.insert(next.clone()) {
            continue;
        }
        queue.extend(
            links
                .iter()
                .filter(|link| link.from == next)
                .map(|link| link.to.clone()),
        );
    }
    false
}

/// `routineFlowConnectProblem(...)`: the text key of the problem.
fn connect_problem(owner: &str, links: &[Link], from: &str, to: &str) -> Option<&'static str> {
    if from == to {
        return Some("error.backend.routineFlowSameAgent");
    }
    if to == owner {
        return Some("error.backend.routineFlowIntoOwner");
    }
    if !depths(owner, links).contains_key(from) {
        return Some("error.backend.routineFlowNotOnPath");
    }
    if links.iter().any(|link| link.from == from && link.to == to) {
        return Some("error.backend.routineFlowDuplicate");
    }
    reaches(links, to, from).then_some("error.backend.routineFlowCycle")
}

/// `strandedLinks(owner, links)`.
fn stranded(owner: Option<&str>, links: &[Link]) -> Vec<Link> {
    let Some(owner) = owner else {
        return Vec::new();
    };
    let reached = depths(owner, links);
    links
        .iter()
        .filter(|link| !reached.contains_key(&link.from))
        .cloned()
        .collect()
}

/// `RoutineFlows.canvas(agentId)`, the parts the tool reads: the routines and their links.
fn canvas(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<(Vec<Value>, Vec<Link>)> {
    let mut routines = routine_crud::list_records(host, agent_id)?;
    let own: HashSet<String> = routines
        .iter()
        .map(|routine| string(routine, "id").to_string())
        .collect();
    for routine_id in routine_ids_touching(host, agent_id)? {
        if own.contains(&routine_id) {
            continue;
        }
        if let Some(routine) = owner_routine(host, &routine_id)? {
            routines.push(routine);
        }
    }
    let ids: Vec<String> = routines
        .iter()
        .map(|routine| string(routine, "id").to_string())
        .collect();
    let links = links_for_routines(host, &ids)?;
    Ok((routines, links))
}

/// `RoutineFlows.connect(input)` (`createLink` with its checks): the new link.
fn connect(host: &Arc<AgentHost>, input: &Value) -> F<Link> {
    let routine_id = string(input, "routineId");
    let Some(routine) = owner_routine(host, routine_id)? else {
        return refused("error.backend.routineGone");
    };
    let owner = routine
        .get("ownerId")
        .or_else(|| routine.get("agentId"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let now = host.threads().clock.now_iso();
    for _ in 0..LINK_WRITE_ATTEMPTS {
        let links = links_for_routines(host, &[routine_id.to_string()])?;
        if links.len() >= ROUTINE_FLOW_LINKS {
            return Err(FlowError::Refused(text_with(
                "error.backend.routineFlowLinkLimit",
                &[("limit", Param::Number(ROUTINE_FLOW_LINKS as f64))],
            )));
        }
        let (from, to) = (string(input, "fromAgentId"), string(input, "toAgentId"));
        if let Some(problem) = connect_problem(&owner, &links, from, to) {
            return refused(problem);
        }
        let link = Link {
            id: uuid::Uuid::new_v4().to_string(),
            routine_id: routine_id.to_string(),
            from: from.to_string(),
            to: to.to_string(),
            instruction: js_trim(string(input, "instruction")).to_string(),
            created_at: now.clone(),
        };
        let reply = endpoint(
            host,
            "createLink",
            json!({
                "routineId": routine_id,
                "expectedLinkIds": links.iter().map(|link| link.id.as_str()).collect::<Vec<_>>(),
                "link": {
                    "id": link.id, "routineId": link.routine_id, "fromAgentId": link.from, "toAgentId": link.to,
                    "instruction": link.instruction, "createdAt": link.created_at,
                },
            }),
        )?;
        if reply.get("conflict") != Some(&Value::Bool(true)) {
            return Ok(link);
        }
    }
    refused("error.backend.routineFlowLinkGone")
}

/// `RoutineFlows.disconnect({linkId})` (`deleteLink` with the stranded links): the agents to tell.
fn disconnect(host: &Arc<AgentHost>, link_id: &str) -> F<Vec<String>> {
    let affected = match link(host, link_id)? {
        Some(before) => agents_of_routine(host, &before.routine_id)?,
        None => Vec::new(),
    };
    for _ in 0..LINK_WRITE_ATTEMPTS {
        let Some(gone) = link(host, link_id)? else {
            return refused("error.backend.routineFlowLinkGone");
        };
        let owner = routine_owner(host, &gone.routine_id)?;
        let all = links_for_routines(host, std::slice::from_ref(&gone.routine_id))?;
        let mut remaining: Vec<Link> = all
            .iter()
            .filter(|candidate| candidate.id != gone.id)
            .cloned()
            .collect();
        let mut removed = vec![gone.id.clone()];
        loop {
            let lost = stranded(owner.as_deref(), &remaining);
            if lost.is_empty() {
                break;
            }
            removed.extend(lost.iter().map(|link| link.id.clone()));
            remaining.retain(|candidate| !lost.iter().any(|link| link.id == candidate.id));
        }
        let reply = endpoint(
            host,
            "deleteLinks",
            json!({
                "routineId": gone.routine_id,
                "expectedLinkIds": all.iter().map(|link| link.id.as_str()).collect::<Vec<_>>(),
                "removeIds": removed,
            }),
        )?;
        if reply.get("conflict") != Some(&Value::Bool(true)) {
            return Ok(affected);
        }
    }
    refused("error.backend.routineFlowLinkGone")
}

fn answer(result: F<Value>) -> Res<Value> {
    match result {
        Ok(value) => Ok(tool_result(&value)),
        Err(FlowError::Refused(message)) => Ok(tool_failure(&message)),
        Err(FlowError::Failed(error)) => Err(failed(error)),
    }
}

/// `handleRoutineFlowTool(tool, args, senderAgentId, flows, agentIds)`: `None` for another tool.
pub(super) fn handle_tool(
    env: &HostEnv,
    params: &Value,
    sender: &str,
    agent_ids: &HashSet<String>,
) -> Res<Option<Value>> {
    let host = env.host();
    let tool = string(params, "tool");
    let arguments = params.get("arguments");
    let unknown = |ids: &[&str]| {
        ids.iter()
            .find(|id| !agent_ids.contains(**id))
            .map(|id| id.to_string())
    };
    let parse = |schema: Z, value: Option<&Value>| {
        schema
            .safe_parse(value)
            .map_err(|issues| errors::invalid(issues, false))
    };
    let result = match tool {
        "list_routine_flows" => {
            let empty = json!({});
            let value = match arguments {
                None | Some(Value::Null) => Some(&empty),
                other => other,
            };
            let input = parse(list_schema(), value)?;
            let agent_id = input
                .get("agentId")
                .and_then(Value::as_str)
                .unwrap_or(sender)
                .to_string();
            if unknown(&[&agent_id]).is_some() {
                return Ok(Some(tool_failure(&format!("Unknown agent: {agent_id}."))));
            }
            canvas(host, &agent_id)
                .map_err(FlowError::from)
                .map(|(routines, links)| {
                    json!({
                        "routines": routines.iter().map(|routine| json!({
                            "routineId": routine.get("id"),
                            "name": routine.get("name"),
                            "agentId": routine.get("ownerId").or_else(|| routine.get("agentId")),
                            "active": routine.get("active"),
                        })).collect::<Vec<_>>(),
                        "links": links.iter().map(|link| json!({
                            "linkId": link.id,
                            "routineId": link.routine_id,
                            "fromAgentId": link.from,
                            "toAgentId": link.to,
                            "instruction": link.instruction,
                        })).collect::<Vec<_>>(),
                    })
                })
        }
        "connect_routine_agents" => {
            let input = parse(connect_schema(), arguments)?;
            if let Some(id) = unknown(&[string(&input, "fromAgentId"), string(&input, "toAgentId")])
            {
                return Ok(Some(tool_failure(&format!("Unknown agent: {id}."))));
            }
            connect(host, &input).map(|link| {
                if let Ok(agents) = agents_of_routine(host, &link.routine_id) {
                    changed(host, &agents);
                }
                json!({ "linkId": link.id })
            })
        }
        "disconnect_routine_agents" => {
            let input = parse(disconnect_schema(), arguments)?;
            let link_id = string(&input, "linkId");
            disconnect(host, link_id).map(|affected| {
                changed(host, &affected);
                json!({ "removed": link_id })
            })
        }
        _ => return Ok(None),
    };
    answer(result).map(Some)
}

pub(crate) fn connect_link(host: &Arc<AgentHost>, input: &Value) -> AgentResult<Value> {
    match connect(host, input) {
        Ok(link) => {
            if let Ok(agents) = agents_of_routine(host, &link.routine_id) {
                changed(host, &agents);
            }
            Ok(json!({
                "id": link.id, "routineId": link.routine_id, "fromAgentId": link.from, "toAgentId": link.to,
                "instruction": link.instruction, "createdAt": link.created_at,
            }))
        }
        Err(FlowError::Refused(message)) => Err(AgentError::new(message)),
        Err(FlowError::Failed(error)) => Err(error),
    }
}

pub(crate) fn positions(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<Vec<Value>> {
    let rows = query(host, "fPositions", json!([agent_id]))?;
    Ok(rows
        .as_array()
        .into_iter()
        .flatten()
        .map(|row| json!({ "nodeKey": row["node_key"], "x": row["x"], "y": row["y"] }))
        .collect())
}

pub(crate) fn save_position(host: &Arc<AgentHost>, input: &Value) -> AgentResult<()> {
    let agent_id = string(input, "agentId");
    let now = host.threads().clock.now_iso();
    query(host, "fSavePosition", json!([agent_id, string(input, "nodeKey"), input["x"], input["y"], now]))?;
    changed(host, &[agent_id.to_owned()]);
    Ok(())
}
