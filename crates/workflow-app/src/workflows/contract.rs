//! The workflow contracts the channels use (`packages/contracts/src/ipc-workflows.ts`, `ipc-workflow-format.ts`) and
//! the payload parsers of `src/main/ipc/workflow-inputs.ts`, with their error texts. Values stay JSON in the shape of
//! the TypeScript types; a checked value keeps the key order the TypeScript parser gives.
use super::text::text;
use crate::fail::{Failure, Outcome};
use crate::js;
use codebot_workflows::answers::{answer_sources, js_keys, js_number_text, node_answer_names};
use codebot_workflows::graph::Graph;
use codebot_workflows::schedule::Schedule;
use serde_json::{Map, Value, json};
use std::collections::HashSet;

/// `INPUT_LIMITS` of the workflows.
pub mod limits {
    pub const IDENTIFIER: usize = 128;
    pub const NODES: usize = 200;
    pub const EDGES: usize = 400;
    pub const NODE_FIELDS: usize = 32;
    pub const NODE_TEXT: usize = 20_000;
    pub const STROKES: usize = 500;
    pub const STROKE_POINTS: usize = 2_000;
    pub const TITLE: usize = 160;
    pub const GRAPH_BYTES: usize = 1024 * 1024;
    pub const RUNS_PAGE: f64 = 50.0;
    pub const ATTACHMENTS: usize = 10;
}

pub const NODE_KINDS: &[&str] =
    &["text", "prompt", "asset", "llm", "agent", "image", "trigger", "condition", "approval", "output", "note", "shape"];
pub const ANNOTATION_KINDS: &[&str] = &["text", "note", "shape"];
pub const PORT_TYPES: &[&str] = &["text", "image", "file"];
pub const BRANCHES: &[&str] = &["yes", "no"];
pub const TRIGGER_TYPES: &[&str] = &["manual", "schedule", "webhook", "message", "github", "discord", "telegram", "slack"];
pub const RUN_STATUSES: &[&str] = &["running", "approval", "stopping", "done", "failed", "stopped"];
pub const STEP_STATUSES: &[&str] = &["running", "approval", "done", "failed", "stopped", "skipped"];
pub const RUN_SOURCES: &[&str] = &["manual", "schedule", "webhook", "github", "discord", "telegram", "slack"];
pub const VERSION_KINDS: &[&str] = &["auto", "restore", "run"];
pub const AUTO_VERSION_INTERVAL_MS: i64 = 5 * 60_000;
pub const MAX_VERSIONS: i64 = 50;
/// `WORKFLOW_FORMAT`.
pub const WORKFLOW_FORMAT: i64 = 3;
/// `WORKFLOW_TRIGGER_FIELDS_FORMAT`.
const TRIGGER_FIELDS_FORMAT: i64 = 3;
const MAX_COORDINATE: f64 = 1_000_000.0;
const MAX_SIZE: f64 = 100_000.0;
const FIELD_NAME: usize = 64;
const RUN_CURSOR: usize = 64;

fn fail<T>(message: impl Into<String>) -> Outcome<T> {
    Err(Failure::text(message))
}

pub fn one_of(values: &[&str], value: &Value) -> bool {
    value.as_str().is_some_and(|text| values.contains(&text))
}

// ------------------------------------------------------------------------------------------------ JSON text

/// `JSON.stringify(value)` exactly: object keys in JavaScript order (integer-like keys first), numbers as JavaScript
/// writes them.
pub fn stringify(value: &Value) -> String {
    let mut out = String::new();
    write_json(value, &mut out);
    out
}

fn write_json(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(flag) => out.push_str(if *flag { "true" } else { "false" }),
        Value::Number(number) => match (number.as_u64(), number.as_i64()) {
            (Some(n), _) => out.push_str(&js_number_text(n as f64)),
            (_, Some(n)) => out.push_str(&js_number_text(n as f64)),
            _ => {
                let n = number.as_f64().unwrap_or(f64::NAN);
                if n.is_finite() { out.push_str(&js_number_text(n)) } else { out.push_str("null") }
            }
        },
        Value::String(text) => out.push_str(&serde_json::to_string(text).unwrap_or_default()),
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_json(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            for (index, key) in js_keys(map).into_iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(key).unwrap_or_default());
                out.push(':');
                write_json(&map[key], out);
            }
            out.push('}');
        }
    }
}

// ------------------------------------------------------------------------------------------------ plain values

/// `isFiniteNumber`.
pub fn number(value: &Value) -> Option<f64> {
    value.as_f64().filter(|n| n.is_finite())
}

/// `isNumber(value) && Number.isSafeInteger(value) && value >= 0`.
pub fn is_revision(value: &Value) -> bool {
    number(value).is_some_and(|n| n.fract() == 0.0 && (0.0..=9_007_199_254_740_991.0).contains(&n))
}

/// `integerInRange`.
pub fn integer_in_range(value: &Value, min: f64, max: f64) -> bool {
    number(value).is_some_and(|n| n.fract() == 0.0 && n >= min && n <= max)
}

/// `isIdentifier`.
pub fn is_identifier(value: &Value) -> bool {
    js::identifier(value)
}

fn is_title(value: &Value) -> bool {
    value.as_str().is_some_and(|title| js::len(title) <= limits::TITLE && !js::trim(title).is_empty())
}

fn is_coordinate(value: &Value) -> bool {
    number(value).is_some_and(|n| n.abs() <= MAX_COORDINATE)
}

fn is_point(value: &Value) -> bool {
    value.is_object() && is_coordinate(&value["x"]) && is_coordinate(&value["y"])
}

fn is_optional_size(value: Option<&Value>) -> bool {
    value.is_none_or(|value| number(value).is_some_and(|n| n > 0.0 && n <= MAX_SIZE))
}

fn is_node_size(value: &Value) -> bool {
    value.is_object()
        && is_optional_size(value.get("width"))
        && is_optional_size(value.get("height"))
        && is_optional_size(value.get("font"))
}

fn is_field_value(value: &Value) -> bool {
    value.is_boolean() || number(value).is_some() || js::bounded(value, limits::NODE_TEXT)
}

/// `isWorkflowFields`.
pub fn is_fields(value: &Value) -> bool {
    let Some(map) = value.as_object() else { return false };
    map.len() <= limits::NODE_FIELDS
        && map.iter().all(|(name, field)| !name.is_empty() && js::len(name) <= FIELD_NAME && is_field_value(field))
}

/// `isRoutineSchedule`.
pub fn is_routine_schedule(value: &Value) -> bool {
    Schedule::from_value(value).is_some()
}

/// `isWorkflowNode`.
pub fn is_workflow_node(value: &Value) -> bool {
    value.is_object()
        && is_identifier(&value["id"])
        && one_of(NODE_KINDS, &value["kind"])
        && is_point(&value["at"])
        && value.get("size").is_none_or(is_node_size)
        && value.get("locked").is_none_or(Value::is_boolean)
        && is_fields(&value["fields"])
        && value.get("schedule").is_none_or(|schedule| value["kind"] == "trigger" && is_routine_schedule(schedule))
}

/// `isWorkflowEdge`.
pub fn is_workflow_edge(value: &Value) -> bool {
    value.is_object()
        && is_identifier(&value["id"])
        && is_identifier(&value["from"])
        && is_identifier(&value["to"])
        && value["from"] != value["to"]
        && one_of(PORT_TYPES, &value["type"])
        && value.get("branch").is_none_or(|branch| one_of(BRANCHES, branch))
}

fn is_stroke(value: &Value) -> bool {
    value.is_object()
        && is_identifier(&value["id"])
        && is_identifier(&value["brush"])
        && is_identifier(&value["color"])
        && number(&value["width"]).is_some_and(|width| width > 0.0 && width <= MAX_SIZE)
        && value["points"].as_array().is_some_and(|points| points.len() <= limits::STROKE_POINTS && points.iter().all(is_point))
}

fn unique_ids(items: &[Value]) -> bool {
    items.iter().filter_map(|item| item["id"].as_str()).collect::<HashSet<_>>().len() == items.len()
}

/// `isWorkflowGraph`.
pub fn is_workflow_graph(value: &Value) -> bool {
    let (Some(nodes), Some(edges), Some(strokes)) =
        (value["nodes"].as_array(), value["edges"].as_array(), value["strokes"].as_array())
    else {
        return false;
    };
    if !value.is_object()
        || nodes.len() > limits::NODES
        || !nodes.iter().all(is_workflow_node)
        || edges.len() > limits::EDGES
        || !edges.iter().all(is_workflow_edge)
        || strokes.len() > limits::STROKES
        || !strokes.iter().all(is_stroke)
    {
        return false;
    }
    let ids: HashSet<&str> = nodes.iter().filter_map(|node| node["id"].as_str()).collect();
    ids.len() == nodes.len()
        && unique_ids(edges)
        && unique_ids(strokes)
        && edges.iter().all(|edge| {
            edge["from"].as_str().is_some_and(|from| ids.contains(from))
                && edge["to"].as_str().is_some_and(|to| ids.contains(to))
        })
}

// ------------------------------------------------------------------------------------------------ graph rules

/// `WORKFLOW_PORTS[kind]`: the `(in, out)` port types.
pub fn ports(kind: &str) -> (&'static [&'static str], &'static [&'static str]) {
    const ALL: &[&str] = &["text", "image", "file"];
    const TEXT: &[&str] = &["text"];
    const NONE: &[&str] = &[];
    match kind {
        "trigger" | "prompt" => (NONE, TEXT),
        "asset" => (NONE, ALL),
        "llm" | "agent" => (ALL, TEXT),
        "image" => (ALL, &["image", "file"]),
        "condition" | "approval" => (TEXT, TEXT),
        "output" => (ALL, NONE),
        _ => (NONE, NONE),
    }
}

/// `workflowGraphProblem` of a checked graph: the problem key, if any.
pub fn graph_problem(graph: &Value) -> Option<&'static str> {
    graph_problem_at(graph).map(|(problem, _)| problem)
}

/// `workflowGraphProblemAt` of a checked graph: the problem key and its edge, if any.
pub fn graph_problem_at(graph: &Value) -> Option<(&'static str, &Value)> {
    let nodes: Vec<&Value> = graph["nodes"].as_array().map(|nodes| nodes.iter().collect()).unwrap_or_default();
    let find = |id: &Value| nodes.iter().copied().find(|node| node["id"] == *id);
    let mut seen: HashSet<String> = HashSet::new();
    for edge in graph["edges"].as_array().into_iter().flatten() {
        let (Some(from), Some(to)) = (find(&edge["from"]), find(&edge["to"])) else { return Some(("port", edge)) };
        let (from_kind, to_kind) = (from["kind"].as_str().unwrap_or(""), to["kind"].as_str().unwrap_or(""));
        let ty = edge["type"].as_str().unwrap_or("");
        let branch = edge.get("branch");
        let problem = if ANNOTATION_KINDS.contains(&from_kind) || ANNOTATION_KINDS.contains(&to_kind) {
            Some("annotation")
        } else if !ports(from_kind).1.contains(&ty) || !ports(to_kind).0.contains(&ty) {
            Some("port")
        } else if from_kind == "condition" {
            branch.is_none().then_some("condition-branch")
        } else {
            branch.is_some().then_some("branch")
        };
        if let Some(problem) = problem {
            return Some((problem, edge));
        }
        let key = format!(
            "{}\u{0}{}\u{0}{ty}\u{0}{}",
            edge["from"].as_str().unwrap_or(""),
            edge["to"].as_str().unwrap_or(""),
            branch.and_then(Value::as_str).unwrap_or("")
        );
        if !seen.insert(key) {
            return Some(("duplicate", edge));
        }
    }
    None
}

/// The catalog key of a graph problem (`PROBLEM_TEXT` of workflow-store.ts).
pub fn problem_key(problem: &str) -> &'static str {
    match problem {
        "annotation" => "error.workflow.annotation",
        "branch" => "error.workflow.branch",
        "condition-branch" => "error.workflow.conditionBranch",
        "duplicate" => "error.workflow.duplicateEdge",
        _ => "error.workflow.port",
    }
}

/// `nodeAgentId`.
pub fn node_agent_id(node: &Value) -> Option<String> {
    let agent = node["fields"]["agentId"].as_str()?;
    (node["kind"] == "agent" && !agent.is_empty()).then(|| agent.to_owned())
}

/// `/\{\{\s*[A-Za-z_][A-Za-z0-9_]{0,39}\s*\}\}/u.test(text)`.
fn has_name_template(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    let ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
    (0..chars.len().saturating_sub(1)).any(|start| {
        if chars[start] != '{' || chars[start + 1] != '{' {
            return false;
        }
        let mut at = start + 2;
        while at < chars.len() && js::is_space(chars[at]) {
            at += 1;
        }
        if at >= chars.len() || !(chars[at].is_ascii_alphabetic() || chars[at] == '_') {
            return false;
        }
        let begin = at;
        while at < chars.len() && ident(chars[at]) {
            at += 1;
        }
        if at - begin > 40 {
            return false;
        }
        while at < chars.len() && js::is_space(chars[at]) {
            at += 1;
        }
        at + 1 < chars.len() && chars[at] == '}' && chars[at + 1] == '}'
    })
}

fn output_uses_names(node: &Value) -> bool {
    if node["kind"] != "output" {
        return false;
    }
    if node["fields"]["message"].as_str().is_some_and(|message| !js::trim(message).is_empty()) {
        return true;
    }
    ["title", "labels", "person"].iter().any(|name| node["fields"][*name].as_str().is_some_and(has_name_template))
}

/// `workflowGraphFormat`.
pub fn graph_format(graph: &Value) -> i64 {
    let nodes = graph["nodes"].as_array().cloned().unwrap_or_default();
    let mut format = 1;
    if nodes.iter().any(output_uses_names) {
        format = format.max(2);
    }
    let walk = Graph::from_value(graph);
    let reads_trigger_fields = walk.nodes.iter().any(|node| {
        let used = node_answer_names(node);
        if node.kind == "trigger" || used.is_empty() {
            return false;
        }
        let sources = answer_sources(&walk, &node.id);
        let declared: HashSet<&str> = sources
            .iter()
            .filter(|source| !source.built_in)
            .flat_map(|source| source.fields.iter().map(|field| field.name.as_str()))
            .collect();
        let built_in: HashSet<&str> = sources
            .iter()
            .filter(|source| source.built_in)
            .flat_map(|source| source.fields.iter().map(|field| field.name.as_str()))
            .collect();
        used.iter().any(|name| built_in.contains(name.as_str()) && !declared.contains(name.as_str()))
    });
    if reads_trigger_fields {
        format = format.max(TRIGGER_FIELDS_FORMAT);
    }
    format
}

// ------------------------------------------------------------------------------------------------ payload parsers

fn field<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.get(key)
}

/// `requireString(value, field, maxLength)`.
pub fn require_string(value: Option<&Value>, name: &str, max: usize) -> Outcome<String> {
    match value.and_then(Value::as_str) {
        Some(text) if !js::trim(text).is_empty() => {
            if js::len(text) > max {
                fail(format!("{name} is too long."))
            } else {
                Ok(text.to_owned())
            }
        }
        _ => fail(format!("{name} is required.")),
    }
}

fn point(value: &Value) -> Value {
    json!({ "x": value["x"], "y": value["y"] })
}

fn known_node(node: &Value) -> Value {
    let mut out = Map::new();
    out.insert("id".into(), node["id"].clone());
    out.insert("kind".into(), node["kind"].clone());
    out.insert("at".into(), point(&node["at"]));
    if let Some(size) = node.get("size") {
        let mut known = Map::new();
        for key in ["width", "height", "font"] {
            if let Some(value) = size.get(key) {
                known.insert(key.into(), value.clone());
            }
        }
        out.insert("size".into(), Value::Object(known));
    }
    if let Some(locked) = node.get("locked") {
        out.insert("locked".into(), locked.clone());
    }
    out.insert("fields".into(), node["fields"].clone());
    if let Some(schedule) = node.get("schedule") {
        out.insert("schedule".into(), schedule.clone());
    }
    Value::Object(out)
}

fn known_edge(edge: &Value) -> Value {
    let mut out = Map::new();
    for key in ["id", "from", "to", "type"] {
        out.insert(key.into(), edge[key].clone());
    }
    if let Some(branch) = edge.get("branch") {
        out.insert("branch".into(), branch.clone());
    }
    Value::Object(out)
}

/// `knownGraph`: the graph with only the known keys, refused when its JSON is over 1 MiB.
pub fn known_graph(graph: &Value) -> Outcome<Value> {
    let list = |key: &str| graph[key].as_array().cloned().unwrap_or_default();
    let known = json!({
        "nodes": list("nodes").iter().map(known_node).collect::<Vec<_>>(),
        "edges": list("edges").iter().map(known_edge).collect::<Vec<_>>(),
        "strokes": list("strokes").iter().map(|stroke| json!({
            "id": stroke["id"],
            "brush": stroke["brush"],
            "color": stroke["color"],
            "width": stroke["width"],
            "points": stroke["points"].as_array().into_iter().flatten().map(point).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
    });
    if stringify(&known).len() > limits::GRAPH_BYTES {
        return fail(text("error.workflow.tooLarge"));
    }
    Ok(known)
}

/// `parseWorkflowId` and the other id parsers (`draftId`, `stepId`, `runId`).
pub fn parse_id(value: Option<&Value>, name: &str) -> Outcome<String> {
    require_string(value, name, limits::IDENTIFIER)
}

/// `parseCreateWorkflow`.
pub fn parse_create(value: &Value) -> Outcome<Value> {
    let valid = value.is_object()
        && is_title(&value["title"])
        && field(value, "graph").is_none_or(is_workflow_graph)
        && field(value, "paused").is_none_or(|paused| *paused == Value::Bool(true));
    if !valid {
        return fail("Invalid workflow.");
    }
    let mut out = Map::new();
    out.insert("title".into(), value["title"].clone());
    if let Some(graph) = field(value, "graph") {
        out.insert("graph".into(), known_graph(graph)?);
    }
    if value["paused"] == Value::Bool(true) {
        out.insert("paused".into(), Value::Bool(true));
    }
    Ok(Value::Object(out))
}

/// `parseRenameWorkflow`.
pub fn parse_rename(value: &Value) -> Outcome<Value> {
    if !(value.is_object() && is_identifier(&value["workflowId"]) && is_title(&value["title"])) {
        return fail("Invalid workflow title.");
    }
    Ok(json!({ "workflowId": value["workflowId"], "title": value["title"] }))
}

/// `parseSetWorkflowPaused`.
pub fn parse_set_paused(value: &Value) -> Outcome<Value> {
    if !(value.is_object() && is_identifier(&value["workflowId"]) && value["paused"].is_boolean()) {
        return fail("Invalid workflow.");
    }
    Ok(json!({ "workflowId": value["workflowId"], "paused": value["paused"] }))
}

/// `parseSaveWorkflowGraph`.
pub fn parse_save_graph(value: &Value) -> Outcome<Value> {
    if !(value.is_object()
        && is_identifier(&value["workflowId"])
        && is_revision(&value["baseRevision"])
        && is_workflow_graph(&value["graph"]))
    {
        return fail("Invalid workflow graph.");
    }
    Ok(json!({
        "workflowId": value["workflowId"],
        "baseRevision": value["baseRevision"],
        "graph": known_graph(&value["graph"])?,
    }))
}

/// `parseWorkflowVersion`.
pub fn parse_version(value: &Value) -> Outcome<Value> {
    if !(value.is_object() && is_identifier(&value["workflowId"]) && is_identifier(&value["versionId"])) {
        return fail("Invalid workflow version.");
    }
    Ok(json!({ "workflowId": value["workflowId"], "versionId": value["versionId"] }))
}

/// `parseStartWorkflowRun`.
pub fn parse_start_run(value: &Value) -> Outcome<Value> {
    if !(value.is_object()
        && is_identifier(&value["workflowId"])
        && is_identifier(&value["requestId"])
        && field(value, "fromNodeId").is_none_or(is_identifier))
    {
        return fail("Invalid workflow run.");
    }
    let mut out = json!({ "workflowId": value["workflowId"], "requestId": value["requestId"] });
    if let Some(from) = field(value, "fromNodeId") {
        out["fromNodeId"] = from.clone();
    }
    Ok(out)
}

/// `parseRunWorkflowStep`.
pub fn parse_run_step(value: &Value) -> Outcome<Value> {
    if !(value.is_object()
        && is_identifier(&value["workflowId"])
        && is_identifier(&value["nodeId"])
        && is_identifier(&value["requestId"]))
    {
        return fail("Invalid workflow step.");
    }
    Ok(json!({ "workflowId": value["workflowId"], "nodeId": value["nodeId"], "requestId": value["requestId"] }))
}

/// `parseRetryWorkflowStep`.
pub fn parse_retry_step(value: &Value) -> Outcome<Value> {
    if !(value.is_object() && is_identifier(&value["stepId"]) && is_identifier(&value["requestId"])) {
        return fail("Invalid workflow step.");
    }
    Ok(json!({ "stepId": value["stepId"], "requestId": value["requestId"] }))
}

/// `parseDecideWorkflowStep`.
pub fn parse_decide(value: &Value) -> Outcome<Value> {
    if !(value.is_object() && is_identifier(&value["stepId"]) && value["approved"].is_boolean()) {
        return fail("Invalid workflow decision.");
    }
    Ok(json!({ "stepId": value["stepId"], "approved": value["approved"] }))
}

/// `parseWorkflowRuns`.
pub fn parse_runs(value: &Value) -> Outcome<Value> {
    let before_ok = field(value, "before")
        .is_none_or(|before| before.as_str().is_some_and(|text| !text.is_empty() && js::len(text) <= RUN_CURSOR));
    if !(value.is_object()
        && is_identifier(&value["workflowId"])
        && before_ok
        && integer_in_range(&value["limit"], 1.0, limits::RUNS_PAGE))
    {
        return fail("Invalid workflow runs request.");
    }
    let mut out = json!({ "workflowId": value["workflowId"], "limit": value["limit"] });
    if let Some(before) = field(value, "before") {
        out["before"] = before.clone();
    }
    Ok(out)
}

/// `parseWorkflowTrigger`.
pub fn parse_trigger(value: &Value) -> Outcome<Value> {
    if !(value.is_object() && is_identifier(&value["workflowId"]) && is_identifier(&value["nodeId"])) {
        return fail("Invalid workflow trigger.");
    }
    Ok(json!({ "workflowId": value["workflowId"], "nodeId": value["nodeId"] }))
}

/// `parseWorkflowGitHubRepository`.
pub fn parse_github_repository(value: &Value) -> Outcome<Value> {
    if !(value.is_object() && codebot_workflows::github::is_repository_name(value.get("repository"))) {
        return fail("Invalid GitHub repository.");
    }
    Ok(json!({ "repository": value["repository"] }))
}

/// `parseWorkflowGitHubLastEvent`.
pub fn parse_github_last_event(value: &Value) -> Outcome<Value> {
    if !(value.is_object()
        && is_identifier(&value["workflowId"])
        && is_identifier(&value["nodeId"])
        && is_identifier(&value["requestId"]))
    {
        return fail("Invalid GitHub trigger run.");
    }
    Ok(json!({ "workflowId": value["workflowId"], "nodeId": value["nodeId"], "requestId": value["requestId"] }))
}

pub const MEDIA_KINDS: &[&str] = &["image", "video"];
pub const MEDIA_ASPECTS: &[&str] = &["1:1", "4:3", "16:9", "9:16", "4:5", "5:4", "21:9", "3:4"];
const MEDIA_RESOLUTION_MAX: usize = 16;
const MEDIA_OPTIONS_MAX: usize = 16;
const MEDIA_OPTION_TEXT_MAX: usize = 64;

/// `Number.isSafeInteger(value) && value >= 0` (`isCreditCount`).
fn is_credit_count(value: &Value) -> bool {
    value.as_f64().is_some_and(|n| n.fract() == 0.0 && (0.0..=9_007_199_254_740_991.0).contains(&n))
}

/// `isOptionText`.
fn is_option_text(value: &Value) -> bool {
    value.as_str().is_some_and(|text| !text.is_empty() && js::len(text) <= MEDIA_OPTION_TEXT_MAX)
}

/// `parseWorkflowMediaPrice` (`isWorkflowMediaPriceRequest`).
pub fn parse_media_price(value: &Value) -> Outcome<Value> {
    let options_ok = field(value, "options").is_none_or(|options| {
        options.as_array().is_some_and(|list| {
            list.len() <= MEDIA_OPTIONS_MAX
                && list.iter().all(|option| {
                    option.is_object() && is_identifier(&option["name"]) && is_option_text(&option["value"])
                })
        })
    });
    let resolution_ok = field(value, "resolution").is_some_and(|resolution| {
        resolution.is_null() || resolution.as_str().is_some_and(|text| js::len(text) <= MEDIA_RESOLUTION_MAX)
    });
    if !(value.is_object()
        && is_identifier(&value["model"])
        && one_of(MEDIA_KINDS, &value["kind"])
        && one_of(MEDIA_ASPECTS, &value["aspect"])
        && is_credit_count(&value["duration"])
        && resolution_ok
        && value["transparent"].is_boolean()
        && options_ok)
    {
        return fail("Invalid media price request.");
    }
    let mut out = json!({
        "model": value["model"],
        "kind": value["kind"],
        "aspect": value["aspect"],
        "duration": value["duration"],
        "resolution": value["resolution"],
        "transparent": value["transparent"],
    });
    if let Some(Value::Array(options)) = field(value, "options") {
        let options: Vec<Value> =
            options.iter().map(|option| json!({ "name": option["name"], "value": option["value"] })).collect();
        out["options"] = Value::Array(options);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stringify_is_javascript_json() {
        let value: Value = serde_json::from_str(r#"{"b":1.0,"2":"x","a":[1e21,0.5,-0.0],"1":{"z":true}}"#).unwrap();
        assert_eq!(stringify(&value), r#"{"1":{"z":true},"2":"x","b":1,"a":[1e+21,0.5,0]}"#);
        assert_eq!(stringify(&json!("a\u{2028}\"\n")), "\"a\u{2028}\\\"\\n\"");
    }

    #[test]
    fn name_templates_match_the_regex() {
        assert!(has_name_template("{{ title }}"));
        assert!(has_name_template("x{{{a}}"));
        assert!(!has_name_template("{{ 1a }}"));
        assert!(has_name_template(&format!("{{{{{}}}}}", "a".repeat(40))));
        assert!(!has_name_template(&format!("{{{{{}}}}}", "a".repeat(41))));
        assert!(!has_name_template("{{a b}}"));
    }

    fn node(id: &str, kind: &str) -> Value {
        json!({ "id": id, "kind": kind, "at": { "x": 0, "y": 0 }, "fields": {} })
    }

    #[test]
    fn graph_checks_and_problems() {
        let mut graph = json!({ "nodes": [node("a", "prompt"), node("b", "llm")], "edges": [], "strokes": [] });
        assert!(is_workflow_graph(&graph));
        graph["edges"] = json!([{ "id": "e", "from": "a", "to": "b", "type": "text" }]);
        assert_eq!(graph_problem(&graph), None);
        graph["edges"][0]["branch"] = json!("yes");
        assert_eq!(graph_problem(&graph), Some("branch"));
        graph["edges"] = json!([{ "id": "e", "from": "a", "to": "b", "type": "image" }]);
        assert_eq!(graph_problem(&graph), Some("port"));
        graph["edges"] = json!([
            { "id": "e", "from": "a", "to": "b", "type": "text" },
            { "id": "f", "from": "a", "to": "b", "type": "text" }
        ]);
        assert_eq!(graph_problem(&graph), Some("duplicate"));
        graph["edges"] = json!([{ "id": "e", "from": "a", "to": "a", "type": "text" }]);
        assert!(!is_workflow_graph(&graph));
        graph["edges"] = json!([]);
        graph["nodes"][0]["schedule"] = json!({ "kind": "hourly", "minute": 3 });
        assert!(!is_workflow_graph(&graph));
    }

    #[test]
    fn parsers_keep_known_keys_and_texts() {
        let input = json!({ "title": "T", "graph": { "nodes": [{ "id": "a", "kind": "note", "at": { "x": 1, "y": 2, "z": 3 }, "fields": {}, "extra": 1 }], "edges": [], "strokes": [], "more": 1 }, "paused": true });
        assert_eq!(
            parse_create(&input).unwrap(),
            json!({ "title": "T", "graph": { "nodes": [{ "id": "a", "kind": "note", "at": { "x": 1, "y": 2 }, "fields": {} }], "edges": [], "strokes": [] }, "paused": true })
        );
        assert_eq!(parse_create(&json!({ "title": " " })).unwrap_err().message, "Invalid workflow.");
        assert_eq!(parse_id(Some(&json!(" ")), "workflowId").unwrap_err().message, "workflowId is required.");
        assert_eq!(parse_id(Some(&json!("x".repeat(129))), "runId").unwrap_err().message, "runId is too long.");
        assert_eq!(parse_runs(&json!({ "workflowId": "w", "limit": 51 })).unwrap_err().message, "Invalid workflow runs request.");
        let long = "x".repeat(20_000);
        let nodes: Vec<Value> = (0..60).map(|i| json!({ "id": format!("n{i}"), "kind": "note", "at": { "x": 0, "y": 0 }, "fields": { "text": long } })).collect();
        let big = json!({ "workflowId": "w", "baseRevision": 0, "graph": { "nodes": nodes, "edges": [], "strokes": [] } });
        assert_eq!(parse_save_graph(&big).unwrap_err().message, text("error.workflow.tooLarge"));
    }
}
