//! The work of the agents' workflow tools (`handleWorkflowTool` of src/backend/workflows/workflow-tools.ts and
//! `giveAnswer` of workflows.ts): `list_workflows`, `read_workflow`, `edit_workflow`, `delete_workflow`,
//! `run_workflow`, `read_workflow_runs` and `workflow_answer`.
//!
//! The agent host checks the arguments (the zod schemas), the gates and the delete card; this module gets the parsed
//! arguments and answers with a [`ToolAnswer`]. A refusal of the workflow store is a [`ToolAnswer::Refused`] (the model
//! reads it); another failure is an `Err`.
//!
//! Difference from TypeScript: the answer checks of an edit are those of `nodeAnswerProblemsWithoutPaths` for each
//! node. The path checks of `workflowAnswerProblems` ("path", "repeated") are not ported; a run still fails such a step
//! with its answer gap text.
use super::contract::{self, is_routine_schedule, is_workflow_graph};
use super::media::{catalog_source, fixed_models, media_kind};
use super::service::Workflows;
use crate::fail::{Failure, Outcome};
use crate::js;
use codebot_workflows::answers::{
    answer_fields, last_json_object, node_answer_problems, read_given_answer, tool_answer_fix_ask,
};
use codebot_workflows::github::{GITHUB_EVENTS, is_repository_name, trigger_repositories};
use codebot_workflows::graph::Graph;
use codebot_workflows::nodes::{list_field, runtime_fields, unknown_fields};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// What the agent host knows of the call.
#[derive(Debug, Clone, Default)]
pub struct ToolContext {
    /// The agent that calls the tool.
    pub caller_id: String,
    /// `${threadId}:${turnId}:${callId}`: the request id of a run.
    pub call_key: String,
    /// The ids of the agents of this computer.
    pub agent_ids: HashSet<String>,
    /// The zone of a new schedule (the chosen zone, else the zone of the person who sent the turn).
    pub schedule_timezone: Option<String>,
}

/// The answer of a workflow tool.
#[derive(Debug, Clone, PartialEq)]
pub enum ToolAnswer {
    /// `codeBotToolResult(value)`.
    Done(Value),
    /// `codeBotToolFailure(text)`.
    Refused(String),
    /// `delete_workflow` needs the user's approval first: the title of the workflow for the card.
    ConfirmDelete(String),
}

const STEP_NAME_FIELD: &str = "stepName";
const MAX_COORDINATE: f64 = 1_000_000.0;
const LABEL_CHARS: usize = 40;
const OUTPUT_CHARS: usize = 600;
const COLUMN_GAP: f64 = 120.0;
const ROW_GAP: f64 = 64.0;
const ANNOTATION_KINDS: &[&str] = &["text", "note", "shape"];
const STEP_MODEL_FIELDS: &[&str] = &["provider", "model", "effort"];
const MEDIA_KINDS: &[&str] = &["image", "video"];
const CHAT_EVENTS: &[&str] = &["mention"];

/// A refusal of an edit (`WorkflowEditRefused`).
struct Refusal(String);

type Edit<T> = Result<T, Refusal>;

fn refuse<T>(message: impl Into<String>) -> Edit<T> {
    Err(Refusal(message.into()))
}

/// A store refusal (a text the model reads) or another failure.
fn refused_or_failed(failure: Failure) -> Outcome<ToolAnswer> {
    let internal = failure.reference.as_deref().is_some_and(|reference| !reference.starts_with("code/"));
    if internal { Err(failure) } else { Ok(ToolAnswer::Refused(failure.message)) }
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// A JavaScript truthy value.
fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(on)) => *on,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|n| n != 0.0),
        Some(Value::String(text)) => !text.is_empty(),
        Some(_) => true,
    }
}

/// `String(value)` of a field value.
fn js_string(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => codebot_workflows::answers::js_number_text(number.as_f64().unwrap_or(0.0)),
        Value::Bool(on) => on.to_string(),
        Value::Null => "null".to_owned(),
        other => other.to_string(),
    }
}

// ------------------------------------------------------------------------------------------------ layout

fn usual_size(kind: &str) -> (f64, f64) {
    match kind {
        "trigger" => (320.0, 210.0),
        "agent" | "llm" => (350.0, 230.0),
        "condition" => (300.0, 200.0),
        "approval" => (300.0, 180.0),
        "output" => (320.0, 170.0),
        "prompt" => (296.0, 151.0),
        "image" => (300.0, 300.0),
        "shape" => (208.0, 128.0),
        "text" => (240.0, 48.0),
        _ => (240.0, 240.0),
    }
}

/// `cardSize(node)`: `(width, height)`.
fn card_size(node: &Value) -> (f64, f64) {
    let (width, height) = usual_size(node["kind"].as_str().unwrap_or_default());
    (node["size"]["width"].as_f64().unwrap_or(width), node["size"]["height"].as_f64().unwrap_or(height))
}

fn at_of(node: &Value) -> (f64, f64) {
    (node["at"]["x"].as_f64().unwrap_or(0.0), node["at"]["y"].as_f64().unwrap_or(0.0))
}

fn point(x: f64, y: f64) -> Value {
    json!({ "x": js::number(x), "y": js::number(y) })
}

fn clamp(value: f64) -> f64 {
    value.clamp(-MAX_COORDINATE, MAX_COORDINATE)
}

fn id_of(node: &Value) -> &str {
    node["id"].as_str().unwrap_or_default()
}

fn kind_of(node: &Value) -> &str {
    node["kind"].as_str().unwrap_or_default()
}

fn is_annotation(node: &Value) -> bool {
    ANNOTATION_KINDS.contains(&kind_of(node))
}

fn locked(node: &Value) -> bool {
    node["locked"] == Value::Bool(true)
}

fn crowds(node: &Value, at: (f64, f64), other: &Value) -> bool {
    let (width, height) = card_size(node);
    let (near_width, near_height) = card_size(other);
    let other_at = at_of(other);
    at.0 < other_at.0 + near_width + COLUMN_GAP
        && other_at.0 < at.0 + width + COLUMN_GAP
        && at.1 < other_at.1 + near_height + ROW_GAP
        && other_at.1 < at.1 + height + ROW_GAP
}

/// `freePlace(node, at, others)`.
fn free_place(node: &Value, at: (f64, f64), others: &[&Value]) -> (f64, f64) {
    let mut y = at.1;
    while let Some(block) = others.iter().find(|other| crowds(node, (at.0, y), other)) {
        y = at_of(block).1 + card_size(block).1 + ROW_GAP;
    }
    (clamp(at.0), clamp(y))
}

/// `placeNode(nodes, node, upstream, branch)`.
fn place_node(nodes: &[Value], node: &Value, upstream: Option<&Value>, branch: Option<&str>) -> (f64, f64) {
    let others: Vec<&Value> = nodes.iter().filter(|other| id_of(other) != id_of(node)).collect();
    if let Some(upstream) = upstream {
        let (up_x, up_y) = at_of(upstream);
        let x = up_x + card_size(upstream).0 + COLUMN_GAP;
        let y = up_y + if branch == Some("no") { card_size(node).1 + ROW_GAP } else { 0.0 };
        return free_place(node, (x, y), &others);
    }
    if others.is_empty() {
        return (0.0, 0.0);
    }
    let x = others.iter().map(|other| at_of(other).0).fold(f64::INFINITY, f64::min);
    let y = others.iter().map(|other| at_of(other).1 + card_size(other).1).fold(f64::NEG_INFINITY, f64::max) + ROW_GAP;
    free_place(node, (x, y), &others)
}

fn with_at(node: &Value, at: (f64, f64)) -> Value {
    let mut next = node.clone();
    next["at"] = point(at.0, at.1);
    next
}

/// `layoutNodes(nodes, edges, moving)`.
fn layout_nodes(nodes: &[Value], edges: &[Value], moving: &HashSet<String>) -> Vec<Value> {
    let flow: Vec<&Value> = nodes.iter().filter(|node| moving.contains(id_of(node))).collect();
    if flow.is_empty() {
        return nodes.to_vec();
    }
    let inner: Vec<&Value> = edges
        .iter()
        .filter(|edge| {
            let (from, to) = (text(edge, "from").unwrap_or(""), text(edge, "to").unwrap_or(""));
            moving.contains(from) && moving.contains(to) && from != to
        })
        .collect();
    let inputs = |id: &str| -> Vec<&Value> { inner.iter().copied().filter(|edge| text(edge, "to") == Some(id)).collect() };
    let mut layer: HashMap<String, i64> = HashMap::new();
    while layer.len() < flow.len() {
        let open: Vec<&Value> = flow.iter().copied().filter(|node| !layer.contains_key(id_of(node))).collect();
        let ready: Vec<&Value> = open
            .iter()
            .copied()
            .filter(|node| inputs(id_of(node)).iter().all(|edge| layer.contains_key(text(edge, "from").unwrap_or(""))))
            .collect();
        let chosen = if ready.is_empty() { open[..1].to_vec() } else { ready };
        for node in chosen {
            let before = inputs(id_of(node))
                .iter()
                .map(|edge| layer.get(text(edge, "from").unwrap_or("")).copied().unwrap_or(-1))
                .fold(-1, i64::max);
            layer.insert(id_of(node).to_owned(), before + 1);
        }
    }
    for node in &flow {
        if kind_of(node) == "trigger" || !inputs(id_of(node)).is_empty() {
            continue;
        }
        let next: Vec<i64> = inner
            .iter()
            .filter(|edge| text(edge, "from") == Some(id_of(node)))
            .map(|edge| layer.get(text(edge, "to").unwrap_or("")).copied().unwrap_or(0))
            .collect();
        if let Some(least) = next.iter().min() {
            layer.insert(id_of(node).to_owned(), (least - 1).max(0));
        }
    }

    let columns = layer.values().copied().max().unwrap_or(0) + 1;
    let left = flow.iter().map(|node| at_of(node).0).fold(f64::INFINITY, f64::min);
    let top = flow.iter().map(|node| at_of(node).1).fold(f64::INFINITY, f64::min);
    let mut xs: Vec<f64> = Vec::new();
    let mut x = left;
    for column in 0..columns {
        xs.push(x);
        let widest = flow
            .iter()
            .filter(|node| layer.get(id_of(node)) == Some(&column))
            .map(|node| card_size(node).0)
            .fold(0.0, f64::max);
        x += widest + COLUMN_GAP;
    }

    let order: HashMap<&str, usize> = nodes.iter().enumerate().map(|(index, node)| (id_of(node), index)).collect();
    let kept: Vec<&Value> = nodes.iter().filter(|node| !moving.contains(id_of(node))).collect();
    let mut done: Vec<Value> = Vec::new();
    for column in 0..columns {
        let mut ranked: Vec<(&Value, f64, i64)> = flow
            .iter()
            .copied()
            .filter(|node| layer.get(id_of(node)) == Some(&column))
            .map(|node| {
                let mut placed: Vec<(f64, i64)> = inputs(id_of(node))
                    .iter()
                    .filter_map(|edge| {
                        let from = done.iter().find(|placed| Some(id_of(placed)) == text(edge, "from"))?;
                        Some((at_of(from).1, i64::from(text(edge, "branch") == Some("no"))))
                    })
                    .collect();
                placed.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
                let (y, branch) = placed.first().copied().unwrap_or((top, 0));
                (node, y, branch)
            })
            .collect();
        ranked.sort_by(|a, b| {
            a.1.total_cmp(&b.1)
                .then(a.2.cmp(&b.2))
                .then(order.get(id_of(a.0)).unwrap_or(&0).cmp(order.get(id_of(b.0)).unwrap_or(&0)))
        });
        let mut below = f64::NEG_INFINITY;
        for (node, y, _) in ranked {
            let others: Vec<&Value> = kept.iter().copied().chain(done.iter()).collect();
            let column_x = xs.get(column as usize).copied().unwrap_or(left);
            let at = free_place(node, (column_x, y.max(below)), &others);
            below = at.1 + card_size(node).1 + ROW_GAP;
            done.push(with_at(node, at));
        }
    }
    nodes
        .iter()
        .map(|node| done.iter().find(|placed| id_of(placed) == id_of(node)).cloned().unwrap_or_else(|| node.clone()))
        .collect()
}

/// `arrangeInserted(nodes, edges, placed, pinned)`.
fn arrange_inserted(start: Vec<Value>, edges: &[Value], placed: &[(String, bool)], pinned: &HashSet<String>) -> Vec<Value> {
    let mut nodes = start;
    let added: HashSet<&str> = placed.iter().map(|(id, _)| id.as_str()).collect();
    for (id, with_from) in placed {
        let by_id = |nodes: &[Value], id: &str| nodes.iter().find(|node| id_of(node) == id).cloned();
        let Some(node) = by_id(&nodes, id) else { continue };
        let source = edges.iter().find(|edge| text(edge, "to") == Some(id.as_str()));
        let Some(upstream) = source.and_then(|edge| by_id(&nodes, text(edge, "from").unwrap_or(""))) else { continue };
        let later: Vec<&str> = edges
            .iter()
            .filter(|edge| text(edge, "from") == Some(id.as_str()) && !added.contains(text(edge, "to").unwrap_or("")))
            .filter_map(|edge| text(edge, "to"))
            .collect();
        if *with_from && later.is_empty() {
            continue;
        }
        let column = at_of(&upstream).0 + card_size(&upstream).0 + COLUMN_GAP;
        let nearest = later
            .iter()
            .map(|target| by_id(&nodes, target).map_or(f64::INFINITY, |node| at_of(&node).0))
            .fold(f64::INFINITY, f64::min);
        let shift = column + card_size(&node).0 + COLUMN_GAP - nearest;
        if shift > 0.0 {
            let mut moving: HashSet<String> = HashSet::new();
            let mut queue: std::collections::VecDeque<String> = later.iter().map(|target| (*target).to_owned()).collect();
            while let Some(next) = queue.pop_front() {
                if next == *id || moving.contains(&next) {
                    continue;
                }
                queue.extend(edges.iter().filter(|edge| text(edge, "from") == Some(next.as_str())).filter_map(|edge| text(edge, "to")).map(str::to_owned));
                moving.insert(next);
            }
            nodes = nodes
                .into_iter()
                .map(|item| {
                    if moving.contains(id_of(&item)) && !locked(&item) && !pinned.contains(id_of(&item)) {
                        let (x, y) = at_of(&item);
                        with_at(&item, (clamp(x + shift), y))
                    } else {
                        item
                    }
                })
                .collect();
        }
        let branch = source.and_then(|edge| text(edge, "branch"));
        let at = place_node(&nodes, &node, Some(&upstream), branch);
        for item in nodes.iter_mut().filter(|item| id_of(item) == id.as_str()) {
            *item = with_at(item, at);
        }
    }
    nodes
}

// ------------------------------------------------------------------------------------------------ the ops

fn fields_of(node: &Value) -> Map<String, Value> {
    node.get("fields").and_then(Value::as_object).cloned().unwrap_or_default()
}

/// `mergeFields(fields, patch)`: `null` removes a field.
fn merge_fields(mut fields: Map<String, Value>, patch: Option<&Map<String, Value>>) -> Map<String, Value> {
    for (name, value) in patch.into_iter().flatten() {
        if value.is_null() {
            fields.remove(name);
        } else {
            fields.insert(name.clone(), value.clone());
        }
    }
    fields
}

/// `withRepositoryList(kind, fields, patch, op)`.
fn with_repository_list(kind: &str, mut fields: Map<String, Value>, patch: Option<&Map<String, Value>>, op: usize) -> Edit<Map<String, Value>> {
    let Some(value) = patch.and_then(|patch| patch.get("repositories")) else { return Ok(fields) };
    if kind != "trigger" {
        return Ok(fields);
    }
    let repositories = list_field(value);
    if let Some(wrong) = repositories.iter().find(|name| !is_repository_name(Some(&Value::String((*name).clone())))) {
        return refuse(format!("Op {op}: \"{wrong}\" is not a repository name (owner/name)."));
    }
    fields.insert("repository".into(), json!(repositories.first().cloned().unwrap_or_default()));
    fields.insert("repositories".into(), json!(repositories.join("\n")));
    Ok(fields)
}

fn trigger_events(trigger: &str) -> Option<&'static [&'static str]> {
    match trigger {
        "github" => Some(&GITHUB_EVENTS),
        "discord" | "telegram" | "slack" => Some(CHAT_EVENTS),
        _ => None,
    }
}

fn changes_trigger_event(patch: Option<&Map<String, Value>>) -> bool {
    patch.is_some_and(|patch| patch.contains_key("trigger") || patch.contains_key("event"))
}

/// `checkTriggerEvent(node, op)`.
fn check_trigger_event(node: &Value, op: usize) -> Edit<()> {
    let fields = &node["fields"];
    let Some(trigger) = fields.get("trigger").and_then(Value::as_str).filter(|_| kind_of(node) == "trigger") else {
        return Ok(());
    };
    let Some(events) = trigger_events(trigger) else { return Ok(()) };
    let event = fields.get("event");
    if event.and_then(Value::as_str).is_some_and(|event| events.contains(&event)) {
        return Ok(());
    }
    let given = match event {
        None => "has no event".to_owned(),
        Some(event) => format!("has event \"{}\", which is unknown", js_string(event)),
    };
    refuse(format!("Op {op}: the {trigger} trigger {given}. Set event to one of: {}.", events.join(", ")))
}

/// `checkKnownValues(node, op, names)`.
fn check_known_values(node: &Value, op: usize, names: &HashSet<String>) -> Edit<()> {
    let fields = fields_of(node);
    let unknown = unknown_fields(kind_of(node), &fields);
    let Some((name, values)) = unknown.into_iter().find(|(name, _)| names.contains(*name)) else { return Ok(()) };
    let value = fields.get(name).map_or_else(|| "undefined".to_owned(), js_string);
    refuse(format!("Op {op}: {name} \"{value}\" is unknown. Set {name} to one of: {}.", values.join(", ")))
}

/// `checkAgentStepModel(kind, patch, op)`.
fn check_agent_step_model(kind: &str, patch: Option<&Map<String, Value>>, op: usize) -> Edit<()> {
    if kind != "agent" {
        return Ok(());
    }
    let given: Vec<&str> = STEP_MODEL_FIELDS
        .iter()
        .copied()
        .filter(|name| patch.and_then(|patch| patch.get(*name)).is_some_and(|value| !value.is_null() && value != ""))
        .collect();
    if given.is_empty() {
        return Ok(());
    }
    refuse(format!(
        "Op {op}: an agent step runs on its agent's model, so it has no {}. For another model, add an llm step.",
        given.join(", ")
    ))
}

/// `checkedSchedule(value)`.
fn checked_schedule(value: Option<&Value>) -> Edit<Option<Value>> {
    match value {
        None => Ok(None),
        Some(schedule) if is_routine_schedule(schedule) => Ok(Some(schedule.clone())),
        Some(_) => refuse("The schedule is not a valid routine schedule."),
    }
}

/// `withSchedule(node, scheduled, scheduleTimezone)`.
fn with_schedule(node: Value, scheduled: Option<&Value>, zone: Option<&str>) -> Value {
    if kind_of(&node) != "trigger" {
        return node;
    }
    let mut fields = fields_of(&node);
    if scheduled.is_some() && fields.get("trigger").and_then(Value::as_str) == Some("manual") {
        fields.insert("trigger".into(), json!("schedule"));
    }
    let saved = node.get("schedule").filter(|schedule| !schedule.is_null());
    let schedule = scheduled.or(saved).cloned().or_else(|| {
        (fields.get("trigger").and_then(Value::as_str) == Some("schedule")).then(|| json!({ "kind": "daily", "time": "09:00" }))
    });
    let changed = schedule.is_some() && (scheduled.is_some() || saved.is_none());
    let has_zone = fields.get("timezone").and_then(Value::as_str).is_some_and(|zone| !zone.is_empty());
    if let Some(zone) = zone.filter(|zone| changed && !zone.is_empty() && !has_zone) {
        fields.insert("timezone".into(), json!(zone));
    }
    let mut next = node;
    next["fields"] = Value::Object(fields);
    if let Some(schedule) = schedule {
        next["schedule"] = schedule;
    }
    next
}

fn new_node_fields(kind: &str) -> Map<String, Value> {
    let mut fields = Map::new();
    match kind {
        "trigger" => {
            fields.insert("trigger".into(), json!("manual"));
        }
        "output" => {
            fields.insert("target".into(), json!("notify"));
        }
        _ => {}
    }
    fields
}

/// `checkMedia(node, op)`.
fn check_media(node: &Value, op: usize) -> Edit<()> {
    if kind_of(node) != "image" {
        return Ok(());
    }
    let fields = fields_of(node);
    if let Some(media) = fields.get("media")
        && !media.as_str().is_some_and(|media| MEDIA_KINDS.contains(&media))
    {
        return refuse(format!("Op {op}: media \"{}\" is unknown. Set media to one of: {}.", js_string(media), MEDIA_KINDS.join(", ")));
    }
    let Some(model) = fields.get("model").filter(|model| *model != "") else { return Ok(()) };
    if model.as_str().is_some_and(|model| catalog_source(model).is_some()) {
        return Ok(());
    }
    let kind = media_kind(&fields);
    let known: Vec<String> = fixed_models()
        .iter()
        .filter(|item| item["kinds"].as_array().is_some_and(|kinds| kinds.iter().any(|item| item == kind)))
        .filter_map(|item| text(item, "id").map(str::to_owned))
        .collect();
    if model.as_str().is_some_and(|model| known.iter().any(|id| id == model)) {
        return Ok(());
    }
    refuse(format!(
        "Op {op}: model \"{}\" cannot make {kind}. Leave out model, or set one of: {}.",
        js_string(model),
        known.join(", ")
    ))
}

/// `newEdge(from, to, type, branch, op)`.
fn new_edge(from: &Value, to: &Value, ty: Option<&str>, branch: Option<&str>, op: usize) -> Edit<Value> {
    if id_of(from) == id_of(to) {
        return refuse(format!("Op {op}: a node cannot connect to itself."));
    }
    let outs = contract::ports(kind_of(from)).1;
    let ins = contract::ports(kind_of(to)).0;
    let Some(port) = ty.or_else(|| outs.iter().copied().find(|candidate| ins.contains(candidate))) else {
        return refuse(format!("Op {op}: {} cannot connect to {}.", kind_of(from), kind_of(to)));
    };
    let (from_id, to_id) = (id_of(from), id_of(to));
    let id = match branch {
        Some(branch) => format!("{from_id}.{branch}>{to_id}:{port}"),
        None => format!("{from_id}>{to_id}:{port}"),
    };
    let mut edge = json!({ "id": id, "from": from_id, "to": to_id, "type": port });
    if let Some(branch) = branch {
        edge["branch"] = json!(branch);
    }
    Ok(edge)
}

/// The graph after the ops, and the node ids of the refs (`applyWorkflowOps`).
struct Applied {
    graph: Value,
    ids: Map<String, Value>,
}

fn arg_point(op: &Value) -> Option<(f64, f64)> {
    let at = op.get("at")?;
    Some((clamp(at["x"].as_f64()?), clamp(at["y"].as_f64()?)))
}

/// `applyWorkflowOps(graph, ops, agentIds, tidy, scheduleTimezone)`.
fn apply_ops(graph: &Value, ops: &[Value], agent_ids: &HashSet<String>, tidy: bool, zone: Option<&str>) -> Edit<Applied> {
    let mut nodes: Vec<Value> = graph["nodes"].as_array().cloned().unwrap_or_default();
    let mut edges: Vec<Value> = graph["edges"].as_array().cloned().unwrap_or_default();
    let mut ids: Map<String, Value> = Map::new();
    let resolve = |nodes: &[Value], ids: &Map<String, Value>, reference: Option<&str>, op: usize| -> Edit<Value> {
        let Some(reference) = reference else { return refuse(format!("Op {op}: name the node.")) };
        let id = ids.get(reference).and_then(Value::as_str).unwrap_or(reference);
        match nodes.iter().find(|node| id_of(node) == id) {
            Some(node) => Ok(node.clone()),
            None => refuse(format!("Op {op}: no node {reference}.")),
        }
    };
    let check_agent = |fields: &Map<String, Value>, op: usize| -> Edit<()> {
        match fields.get("agentId").and_then(Value::as_str) {
            Some(agent) if !agent.is_empty() && !agent_ids.contains(agent) => refuse(format!("Op {op}: unknown agent {agent}.")),
            _ => Ok(()),
        }
    };
    let replace = |nodes: &mut Vec<Value>, next: Value| {
        for node in nodes.iter_mut().filter(|node| id_of(node) == id_of(&next)) {
            *node = next.clone();
        }
    };
    let mut placed: Vec<(String, bool)> = Vec::new();
    let mut pinned: HashSet<String> = HashSet::new();
    let mut event_changes: HashMap<String, usize> = HashMap::new();
    let mut value_changes: HashMap<String, (usize, HashSet<String>)> = HashMap::new();
    let note_values = |changes: &mut HashMap<String, (usize, HashSet<String>)>, id: &str, op: usize, patch: Option<&Map<String, Value>>| {
        let Some(patch) = patch else { return };
        let mut names = changes.remove(id).map(|(_, names)| names).unwrap_or_default();
        names.extend(patch.keys().cloned());
        changes.insert(id.to_owned(), (op, names));
    };

    for (index, op) in ops.iter().enumerate() {
        let n = index + 1;
        let patch = op.get("fields").and_then(Value::as_object);
        match text(op, "op").unwrap_or_default() {
            "add" => {
                let Some(kind) = text(op, "kind") else { return refuse(format!("Op {n}: add needs kind.")) };
                let reference = text(op, "ref");
                if let Some(reference) = reference
                    && ids.contains_key(reference)
                {
                    return refuse(format!("Op {n}: ref {reference} is already used."));
                }
                check_agent_step_model(kind, patch, n)?;
                let id = format!("{kind}-{}", uuid::Uuid::new_v4());
                let fields = with_repository_list(kind, merge_fields(new_node_fields(kind), patch), patch, n)?;
                check_agent(&fields, n)?;
                let scheduled = checked_schedule(op.get("schedule"))?;
                if scheduled.is_some() && kind != "trigger" {
                    return refuse(format!("Op {n}: only a trigger has a schedule."));
                }
                let mut node = with_schedule(
                    json!({ "id": id, "kind": kind, "at": point(0.0, 0.0), "fields": fields }),
                    scheduled.as_ref(),
                    zone,
                );
                check_media(&node, n)?;
                if changes_trigger_event(patch) {
                    event_changes.insert(id.clone(), n);
                }
                note_values(&mut value_changes, &id, n, patch);
                let upstream = match text(op, "from") {
                    Some(from) => Some(resolve(&nodes, &ids, Some(from), n)?),
                    None => None,
                };
                let at = match arg_point(op) {
                    Some(at) => at,
                    None => place_node(&nodes, &node, upstream.as_ref(), text(op, "branch")),
                };
                node["at"] = point(at.0, at.1);
                nodes.push(node.clone());
                if op.get("at").is_some() {
                    pinned.insert(id.clone());
                } else {
                    placed.push((id.clone(), upstream.is_some()));
                }
                if let Some(reference) = reference {
                    ids.insert(reference.to_owned(), json!(id));
                }
                if let Some(upstream) = upstream {
                    edges.push(new_edge(&upstream, &node, text(op, "type"), text(op, "branch"), n)?);
                }
            }
            "update" => {
                let node = resolve(&nodes, &ids, text(op, "node"), n)?;
                check_agent_step_model(kind_of(&node), patch, n)?;
                let fields = with_repository_list(kind_of(&node), merge_fields(fields_of(&node), patch), patch, n)?;
                check_agent(&fields, n)?;
                let scheduled = checked_schedule(op.get("schedule"))?;
                if scheduled.is_some() && kind_of(&node) != "trigger" {
                    return refuse(format!("Op {n}: only a trigger has a schedule."));
                }
                let mut next = node.clone();
                next["fields"] = Value::Object(fields);
                let next = with_schedule(next, scheduled.as_ref(), zone);
                if patch.is_some_and(|patch| patch.contains_key("media") || patch.contains_key("model")) {
                    check_media(&next, n)?;
                }
                replace(&mut nodes, next);
                if changes_trigger_event(patch) {
                    event_changes.insert(id_of(&node).to_owned(), n);
                }
                note_values(&mut value_changes, id_of(&node), n, patch);
            }
            "move" => {
                let node = resolve(&nodes, &ids, text(op, "node"), n)?;
                if locked(&node) {
                    return refuse(format!("Op {n}: node {} is locked.", id_of(&node)));
                }
                let Some(at) = arg_point(op) else { return refuse(format!("Op {n}: move needs at.")) };
                replace(&mut nodes, with_at(&node, at));
                pinned.insert(id_of(&node).to_owned());
            }
            "remove" => {
                let node = resolve(&nodes, &ids, text(op, "node"), n)?;
                if locked(&node) {
                    return refuse(format!("Op {n}: node {} is locked.", id_of(&node)));
                }
                let id = id_of(&node);
                nodes.retain(|item| id_of(item) != id);
                edges.retain(|edge| text(edge, "from") != Some(id) && text(edge, "to") != Some(id));
            }
            "connect" => {
                let from = resolve(&nodes, &ids, text(op, "from"), n)?;
                let to = resolve(&nodes, &ids, text(op, "to"), n)?;
                let edge = new_edge(&from, &to, text(op, "type"), text(op, "branch"), n)?;
                if !edges.iter().any(|item| item["id"] == edge["id"]) {
                    edges.push(edge);
                }
            }
            "disconnect" => {
                let before = edges.len();
                let from = resolve(&nodes, &ids, text(op, "from"), n)?;
                let to = resolve(&nodes, &ids, text(op, "to"), n)?;
                edges.retain(|edge| text(edge, "from") != Some(id_of(&from)) || text(edge, "to") != Some(id_of(&to)));
                if edges.len() == before {
                    return refuse(format!(
                        "Op {n}: no edge from {} to {}.",
                        text(op, "from").unwrap_or_default(),
                        text(op, "to").unwrap_or_default()
                    ));
                }
            }
            other => return refuse(format!("Op {n}: unknown op {other}.")),
        }
    }
    for node in &nodes {
        if let Some(op) = event_changes.get(id_of(node)) {
            check_trigger_event(node, *op)?;
        }
        if let Some((op, names)) = value_changes.get(id_of(node)) {
            check_known_values(node, *op, names)?;
        }
    }
    let empty = graph["nodes"].as_array().is_none_or(|nodes| nodes.iter().all(is_annotation));
    let nodes = if tidy || empty {
        let fixed = |node: &Value| is_annotation(node) || locked(node) || pinned.contains(id_of(node));
        let moving: HashSet<String> = nodes
            .iter()
            .filter(|node| !fixed(node) && (tidy || placed.iter().any(|(id, _)| id == id_of(node))))
            .map(|node| id_of(node).to_owned())
            .collect();
        layout_nodes(&nodes, &edges, &moving)
    } else {
        arrange_inserted(nodes, &edges, &placed, &pinned)
    };
    let mut next = graph.clone();
    next["nodes"] = Value::Array(nodes);
    next["edges"] = Value::Array(edges);
    Ok(Applied { graph: next, ids })
}

/// The answer problems of every node (`workflowAnswerProblems`, without the path checks): `(key, code, text)`.
fn answer_problems(graph: &Value) -> Vec<(String, String, &'static str, String)> {
    let walk = Graph::from_value(graph);
    walk.nodes
        .iter()
        .flat_map(|node| {
            node_answer_problems(&walk, node)
                .into_iter()
                .map(|problem| (problem.to_value(&node.id).to_string(), node.id.clone(), problem.code(), problem.text()))
        })
        .collect()
}

/// `newAnswerProblems(before, applied)`: the refusal, and the notes (template problems).
fn new_answer_problems(before: &Value, applied: &Applied) -> (Option<String>, Vec<String>) {
    let known: HashSet<String> = answer_problems(before).into_iter().map(|(key, ..)| key).collect();
    let found: Vec<_> = answer_problems(&applied.graph).into_iter().filter(|(key, ..)| !known.contains(key)).collect();
    let named = |node_id: &str, text: &str| {
        let reference = applied.ids.iter().find(|(_, id)| id.as_str() == Some(node_id)).map(|(reference, _)| reference.as_str());
        format!("Node {}: {text}", reference.unwrap_or(node_id))
    };
    let refusal = found.iter().find(|(_, _, code, _)| *code != "template").map(|(_, node, _, text)| named(node, text));
    let notes = found.iter().filter(|(_, _, code, _)| *code == "template").map(|(_, node, _, text)| named(node, text)).collect();
    (refusal, notes)
}

/// `graphProblem(graph)`.
fn graph_problem(graph: &Value) -> Option<String> {
    if !is_workflow_graph(graph) {
        return Some("The workflow is over a limit or has an invalid node or field.".to_owned());
    }
    let (problem, edge) = contract::graph_problem_at(graph)?;
    let wording = match problem {
        "annotation" => "text, note and shape nodes cannot connect",
        "port" => "the nodes have no matching port of this type",
        "condition-branch" => "an edge from a condition needs branch yes or no",
        "branch" => "only an edge from a condition has a branch",
        "duplicate" => "the edge is there twice",
        other => other,
    };
    Some(format!("Edge {} -> {}: {wording}.", text(edge, "from").unwrap_or(""), text(edge, "to").unwrap_or("")))
}

/// The checked graph of the ops, or the refusal (`applyWorkflowOps`, `newAnswerProblems`, `graphProblem`).
fn checked_edit(before: &Value, ops: &[Value], context: &ToolContext, tidy: bool) -> Edit<(Applied, Vec<String>)> {
    let applied = apply_ops(before, ops, &context.agent_ids, tidy, context.schedule_timezone.as_deref())?;
    let (refusal, notes) = new_answer_problems(before, &applied);
    if let Some(problem) = graph_problem(&applied.graph).or(refusal) {
        return refuse(problem);
    }
    Ok((applied, notes))
}

// ------------------------------------------------------------------------------------------------ the read shapes

fn step_name(node: &Value) -> String {
    node["fields"][STEP_NAME_FIELD].as_str().map(|name| js::trim(name).to_owned()).unwrap_or_default()
}

/// `readFields(node)`.
fn read_fields(node: &Value) -> Map<String, Value> {
    let fields = fields_of(node);
    let mut out = Map::new();
    for name in runtime_fields(kind_of(node)) {
        if let Some(value) = fields.get(name).filter(|value| *value != "") {
            out.insert(name.to_owned(), value.clone());
        }
    }
    let name = step_name(node);
    if !name.is_empty() {
        out.insert(STEP_NAME_FIELD.to_owned(), json!(name));
    }
    if kind_of(node) != "trigger" || fields.get("trigger").and_then(Value::as_str) != Some("github") {
        return out;
    }
    let repositories = trigger_repositories(node).join("\n");
    out.remove("repositories");
    if !repositories.is_empty() {
        out.insert("repositories".into(), json!(repositories));
    }
    out
}

/// `compactGraph(graph, layout)`.
fn compact_graph(graph: &Value, layout: bool, out: &mut Map<String, Value>) {
    let nodes: Vec<Value> = graph["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|node| {
            let mut item = json!({ "id": node["id"], "kind": node["kind"], "fields": read_fields(node) });
            if truthy(node.get("schedule")) {
                item["schedule"] = node["schedule"].clone();
            }
            if locked(node) {
                item["locked"] = json!(true);
            }
            if layout {
                let (width, height) = card_size(node);
                item["at"] = node["at"].clone();
                item["size"] = json!({ "width": js::number(width), "height": js::number(height) });
            }
            item
        })
        .collect();
    let edges: Vec<Value> = graph["edges"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|edge| {
            let mut item = json!({ "from": edge["from"], "to": edge["to"] });
            if edge["type"] != "text" {
                item["type"] = edge["type"].clone();
            }
            if truthy(edge.get("branch")) {
                item["branch"] = edge["branch"].clone();
            }
            item
        })
        .collect();
    out.insert("nodes".into(), Value::Array(nodes));
    out.insert("edges".into(), Value::Array(edges));
}

fn label_field(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "trigger" => "trigger",
        "agent" => "agentId",
        "llm" | "image" => "prompt",
        "condition" => "rule",
        "approval" => "question",
        "output" => "target",
        "prompt" => "text",
        _ => return None,
    })
}

/// `stepLabel(node)`.
fn step_label(node: Option<&Value>, out: &mut Map<String, Value>) {
    let Some(node) = node else { return };
    out.insert("kind".into(), node["kind"].clone());
    let name = step_name(node);
    let value = label_field(kind_of(node)).and_then(|field| node["fields"][field].as_str()).unwrap_or_default();
    let label = js::trim(&js::collapse_spaces(if name.is_empty() { value } else { &name })).to_owned();
    if label.is_empty() {
        return;
    }
    let label = if js::len(&label) > LABEL_CHARS { format!("{}…", js::slice(&label, 0, LABEL_CHARS)) } else { label };
    out.insert("label".into(), json!(label));
}

/// `cut(text)`.
fn cut(text: &str) -> String {
    if js::len(text) > OUTPUT_CHARS { format!("{}… (cut)", js::slice(text, 0, OUTPUT_CHARS)) } else { text.to_owned() }
}

/// `compactSettings(saved)`.
fn compact_settings(saved: Option<&Value>, out: &mut Map<String, Value>) {
    let Some(saved) = saved else { return };
    let Some(settings) = saved.get("settings").filter(|settings| truthy(Some(settings))) else { return };
    let settings: Map<String, Value> = settings
        .as_object()
        .into_iter()
        .flatten()
        .map(|(key, value)| (key.clone(), value.as_str().map_or_else(|| value.clone(), |text| json!(cut(text)))))
        .collect();
    out.insert("settings".into(), Value::Object(settings));
    let inputs: Vec<Value> = saved["sources"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|source| {
            let mut input = json!({ "from": source["from"], "type": source["type"] });
            if truthy(source.get("stepId")) {
                input["stepId"] = source["stepId"].clone();
            }
            input
        })
        .collect();
    if !inputs.is_empty() {
        out.insert("inputs".into(), Value::Array(inputs));
    }
}

type Nodes = HashMap<String, Value>;
type Saved = HashMap<String, Value>;

/// `compactStep(step, nodes, saved)`.
fn compact_step(step: &Value, nodes: &Nodes, saved: &Saved) -> Value {
    let mut out = Map::new();
    out.insert("stepId".into(), step["id"].clone());
    out.insert("nodeId".into(), step["nodeId"].clone());
    step_label(text(step, "nodeId").and_then(|id| nodes.get(id)), &mut out);
    out.insert("status".into(), step["status"].clone());
    if truthy(step.get("waiting")) {
        out.insert("waitsInAgentQueue".into(), json!(true));
    }
    for key in ["branch", "error"] {
        if truthy(step.get(key)) {
            out.insert(key.into(), step[key].clone());
        }
    }
    if let Some(output) = text(step, "output").filter(|output| !output.is_empty()) {
        out.insert("output".into(), json!(cut(output)));
    }
    compact_settings(text(step, "id").and_then(|id| saved.get(id)), &mut out);
    Value::Object(out)
}

/// `compactRun(detail, nodes, saved)`.
fn compact_run(detail: &Value, nodes: &Nodes, saved: &Saved) -> Value {
    let run = &detail["run"];
    let mut out = Map::new();
    out.insert("runId".into(), run["id"].clone());
    out.insert("number".into(), run["number"].clone());
    out.insert("status".into(), run["status"].clone());
    if truthy(run.get("error")) {
        out.insert("error".into(), run["error"].clone());
    }
    out.insert("startedAt".into(), run["startedAt"].clone());
    let steps: Vec<Value> = detail["steps"].as_array().into_iter().flatten().map(|step| compact_step(step, nodes, saved)).collect();
    out.insert("steps".into(), Value::Array(steps));
    Value::Object(out)
}

// ------------------------------------------------------------------------------------------------ the service calls

impl Workflows {
    /// `create(input, agentId)`.
    async fn create_for(self: &Arc<Self>, title: String, graph: Value, agent_id: String) -> Outcome<Value> {
        self.blocking(move |this, db| {
            let graph = this.prepare_graph(&graph, js::now_ms())?;
            let detail = this.with_store(db, |store| store.create(&title, Some(&graph), false, js::now_ms(), true))?;
            let workflow_id = detail["summary"]["id"].as_str().unwrap_or_default().to_owned();
            this.announce(db, &workflow_id, Some(&agent_id));
            Ok(detail)
        })
        .await
    }

    /// `saveGraph(input, agentId)`.
    async fn save_graph_for(self: &Arc<Self>, workflow_id: String, base_revision: f64, graph: Value, agent_id: String) -> Outcome<Value> {
        self.blocking(move |this, db| {
            let graph = this.prepare_graph(&graph, js::now_ms())?;
            let result = this.with_store(db, |store| store.save_graph(&workflow_id, base_revision, &graph, js::now_ms()))?;
            if result["ok"] == Value::Bool(true) {
                this.announce(db, &workflow_id, Some(&agent_id));
            }
            Ok(result)
        })
        .await
    }

    /// `giveAnswer(deliveryIds, value)`: `none`, `several`, `free`, `problems` (with the text) or `saved`.
    async fn give_answer(self: &Arc<Self>, delivery_ids: Vec<String>, value: Value) -> Outcome<(&'static str, String)> {
        self.blocking(move |this, db| {
            let runs = Self::runs(db);
            let mut steps = Vec::new();
            for delivery_id in &delivery_ids {
                if let Some(step) = runs.running_agent_step(delivery_id)? {
                    steps.push((step, delivery_id.clone()));
                }
            }
            let Some((step, delivery_id)) = steps.first() else { return Ok(("none", String::new())) };
            if steps.len() > 1 {
                return Ok(("several", String::new()));
            }
            let fields = answer_fields(step.settings.as_ref().and_then(Value::as_object));
            if fields.is_empty() {
                return Ok(("free", String::new()));
            }
            let output = match read_given_answer(&fields, &value) {
                Ok(output) => output,
                Err(problems) => return Ok(("problems", tool_answer_fix_ask(&fields, &problems))),
            };
            if !runs.keep_agent_answer(&step.id, delivery_id, &output, js::now_ms())? {
                return Ok(("none", String::new()));
            }
            this.changed(&step.workflow_id, None);
            Ok(("saved", String::new()))
        })
        .await
    }

    /// `save(workflowId, ops, tidy)` of `handleWorkflowTool`: two tries against a newer revision.
    async fn save_ops(self: &Arc<Self>, workflow_id: &str, ops: &[Value], tidy: bool, context: &ToolContext) -> Outcome<Result<Value, String>> {
        let mut detail = self.get(workflow_id.to_owned()).await?;
        for _ in 0..2 {
            let (applied, notes) = match checked_edit(&detail["graph"], ops, context, tidy) {
                Ok(checked) => checked,
                Err(Refusal(problem)) => return Ok(Err(problem)),
            };
            let base = detail["revision"].as_f64().unwrap_or_default();
            let result = self.save_graph_for(workflow_id.to_owned(), base, applied.graph, context.caller_id.clone()).await?;
            if result["ok"] == Value::Bool(true) {
                let mut out = json!({ "workflowId": workflow_id, "revision": result["revision"] });
                if !applied.ids.is_empty() {
                    out["ids"] = Value::Object(applied.ids);
                }
                if !notes.is_empty() {
                    out["notes"] = json!(notes);
                }
                return Ok(Ok(out));
            }
            detail = result["conflict"].clone();
        }
        Ok(Err("The workflow changed during the edit. Read it and try again.".to_owned()))
    }

    async fn settings_of(self: &Arc<Self>, steps: &[&Value]) -> Outcome<Saved> {
        let mut saved = Saved::new();
        for step in steps {
            let id = text(step, "id").unwrap_or_default().to_owned();
            let settings = self.step_settings(id.clone()).await?;
            saved.insert(id, settings);
        }
        Ok(saved)
    }
}

/// One workflow tool with its parsed arguments. `delete_approved`: the user accepted the delete card.
pub async fn handle(workflows: &Arc<Workflows>, tool: &str, args: &Value, context: &ToolContext, delete_approved: bool) -> Outcome<ToolAnswer> {
    match run(workflows, tool, args, context, delete_approved).await {
        Ok(answer) => Ok(answer),
        Err(failure) => refused_or_failed(failure),
    }
}

async fn run(workflows: &Arc<Workflows>, tool: &str, args: &Value, context: &ToolContext, delete_approved: bool) -> Outcome<ToolAnswer> {
    let workflow_id = text(args, "workflowId").map(str::to_owned);
    match tool {
        "list_workflows" => {
            let summaries = workflows.list().await?;
            let listed: Vec<Value> = summaries
                .as_array()
                .into_iter()
                .flatten()
                .map(|summary| {
                    let mut item = json!({ "workflowId": summary["id"], "title": summary["title"], "steps": summary["steps"] });
                    if truthy(summary.get("lastRun")) {
                        item["lastRun"] = summary["lastRun"].clone();
                    }
                    item
                })
                .collect();
            Ok(ToolAnswer::Done(Value::Array(listed)))
        }
        "read_workflow" => {
            let detail = workflows.get(workflow_id.unwrap_or_default()).await?;
            let mut out = Map::new();
            out.insert("title".into(), detail["summary"]["title"].clone());
            out.insert("revision".into(), detail["revision"].clone());
            compact_graph(&detail["graph"], args["layout"] == Value::Bool(true), &mut out);
            let triggers: Vec<Value> = detail["triggers"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|trigger| {
                    let mut item = json!({ "nodeId": trigger["nodeId"], "type": trigger["type"] });
                    for key in ["nextDueAt", "webhookUrl"] {
                        if truthy(trigger.get(key)) {
                            item[key] = trigger[key].clone();
                        }
                    }
                    item
                })
                .collect();
            out.insert("triggers".into(), Value::Array(triggers));
            Ok(ToolAnswer::Done(Value::Object(out)))
        }
        "edit_workflow" => {
            let ops: Vec<Value> = args["ops"].as_array().cloned().unwrap_or_default();
            let tidy = args["tidy"] == Value::Bool(true);
            let title = text(args, "title").map(str::to_owned);
            let Some(workflow_id) = workflow_id else {
                let Some(title) = title else { return Ok(ToolAnswer::Refused("A new workflow needs a title.".into())) };
                let empty = json!({ "nodes": [], "edges": [], "strokes": [] });
                let (applied, notes) = match checked_edit(&empty, &ops, context, tidy) {
                    Ok(checked) => checked,
                    Err(Refusal(problem)) => return Ok(ToolAnswer::Refused(problem)),
                };
                let created = workflows.create_for(title, applied.graph, context.caller_id.clone()).await?;
                let mut out = json!({ "workflowId": created["summary"]["id"], "revision": created["revision"] });
                if !applied.ids.is_empty() {
                    out["ids"] = Value::Object(applied.ids);
                }
                if !notes.is_empty() {
                    out["notes"] = json!(notes);
                }
                return Ok(ToolAnswer::Done(out));
            };
            let saved = if !ops.is_empty() || tidy {
                match workflows.save_ops(&workflow_id, &ops, tidy, context).await? {
                    Ok(saved) => Some(saved),
                    Err(problem) => return Ok(ToolAnswer::Refused(problem)),
                }
            } else {
                None
            };
            if let Some(title) = title {
                workflows.rename(json!({ "workflowId": workflow_id, "title": title })).await?;
            }
            Ok(ToolAnswer::Done(saved.unwrap_or_else(|| json!({ "workflowId": workflow_id }))))
        }
        "delete_workflow" => {
            let workflow_id = workflow_id.unwrap_or_default();
            let detail = workflows.get(workflow_id.clone()).await?;
            if !delete_approved {
                return Ok(ToolAnswer::ConfirmDelete(text(&detail["summary"], "title").unwrap_or_default().to_owned()));
            }
            workflows.remove(workflow_id.clone()).await?;
            Ok(ToolAnswer::Done(json!({ "removed": workflow_id })))
        }
        "run_workflow" => {
            let workflow_id = workflow_id.unwrap_or_default();
            let from = text(args, "fromNodeId").map(str::to_owned);
            let input = text(args, "input").map(str::to_owned);
            if args["only"] == Value::Bool(true) {
                let Some(from) = from else { return Ok(ToolAnswer::Refused("only needs fromNodeId.".into())) };
                if input.is_some() {
                    return Ok(ToolAnswer::Refused("only takes no input. Leave out input.".into()));
                }
                let step = workflows
                    .run_step(json!({ "workflowId": workflow_id, "nodeId": from, "requestId": context.call_key }))
                    .await?;
                return Ok(ToolAnswer::Done(json!({ "stepId": step["id"], "status": step["status"] })));
            }
            if input.is_some()
                && let Some(from) = &from
            {
                let detail = workflows.get(workflow_id.clone()).await?;
                let node = detail["graph"]["nodes"].as_array().into_iter().flatten().find(|node| text(node, "id") == Some(from.as_str()));
                if node.is_some_and(|node| kind_of(node) != "trigger") {
                    return Ok(ToolAnswer::Refused(
                        "input needs a full run or a run from a trigger. Leave out fromNodeId, or leave out input.".into(),
                    ));
                }
            }
            let mut start = json!({ "workflowId": workflow_id, "requestId": context.call_key });
            if let Some(from) = from {
                start["fromNodeId"] = json!(from);
            }
            let detail = workflows.start_run(start, input).await?;
            let run = &detail["run"];
            Ok(ToolAnswer::Done(json!({ "runId": run["id"], "number": run["number"], "status": run["status"] })))
        }
        "read_workflow_runs" => {
            let workflow_id = workflow_id.unwrap_or_default();
            let detail = workflows.get(workflow_id.clone()).await?;
            let nodes: Nodes = detail["graph"]["nodes"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|node| (id_of(node).to_owned(), node.clone()))
                .collect();
            if let Some(run_id) = text(args, "runId") {
                let detail = workflows.run(run_id.to_owned()).await?;
                if text(&detail["run"], "workflowId") != Some(workflow_id.as_str()) {
                    return Ok(ToolAnswer::Refused(format!("No run {run_id} in this workflow.")));
                }
                let steps: Vec<&Value> = detail["steps"].as_array().into_iter().flatten().collect();
                let saved = workflows.settings_of(&steps).await?;
                return Ok(ToolAnswer::Done(compact_run(&detail, &nodes, &saved)));
            }
            let limit = args["limit"].as_f64().unwrap_or(1.0);
            let page = workflows.runs_page(json!({ "workflowId": workflow_id, "limit": js::number(limit) })).await?;
            let runs: Vec<&Value> = page["runs"].as_array().into_iter().flatten().collect();
            let solo: Vec<&Value> = page["soloSteps"].as_array().into_iter().flatten().collect();
            let all: Vec<&Value> = runs.iter().flat_map(|run| run["steps"].as_array().into_iter().flatten()).chain(solo.iter().copied()).collect();
            let saved = workflows.settings_of(&all).await?;
            let mut out = json!({ "runs": runs.iter().map(|run| compact_run(run, &nodes, &saved)).collect::<Vec<_>>() });
            if !solo.is_empty() {
                out["steps"] = solo.iter().map(|step| compact_step(step, &nodes, &saved)).collect();
            }
            Ok(ToolAnswer::Done(out))
        }
        _ => Err(Failure::text(format!("Unknown workflow tool {tool}."))),
    }
}

/// `handleWorkflowAnswerTool` after the argument check: `answer` is the object or the text of the call.
pub async fn answer(workflows: &Arc<Workflows>, delivery_ids: Vec<String>, answer: &Value) -> Outcome<ToolAnswer> {
    let value = match answer {
        Value::String(text) => last_json_object(text).unwrap_or_else(|| answer.clone()),
        other => other.clone(),
    };
    let (kind, text) = workflows.give_answer(delivery_ids, value).await?;
    Ok(match kind {
        "saved" => ToolAnswer::Done(json!({
            "status": "saved",
            "note": "CodeBot keeps this answer as the result of the step. Finish your turn.",
        })),
        "problems" => ToolAnswer::Refused(text),
        "free" => ToolAnswer::Refused("This workflow step asks for no answer fields. Give your answer as text.".into()),
        "several" => ToolAnswer::Refused(
            "This turn has more than one workflow step. End your reply with one JSON object with the answer fields.".into(),
        ),
        _ => ToolAnswer::Refused("Use this tool only in a workflow step that asks for answer fields. Give your answer as usual.".into()),
    })
}
