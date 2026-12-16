//! `WorkflowStore` (src/backend/workflows/workflow-store.ts) on the Rust SQL of `codebot_db::workflows` (the same ops
//! the TypeScript store calls with `CODEBOT_RUST_DB_WORKFLOWS`): the reads and decoders of the TypeScript side
//! (`toGraph`, `toNode`, `toSummary`, placeholders), the checks before a write (`assertRunnable`, `assertKnownValues`,
//! `#refusePlaceholders`) and the trigger rows with their next due time. Every function runs on the open connection
//! (inside `Database::run`).
use super::contract::{
    self, AUTO_VERSION_INTERVAL_MS, MAX_VERSIONS, RUN_STATUSES, VERSION_KINDS, WORKFLOW_FORMAT, graph_format,
    graph_problem, is_routine_schedule, is_workflow_edge, is_workflow_graph, is_workflow_node, node_agent_id,
    problem_key, stringify,
};
use super::text::text;
use crate::db::{optional_string, required_number, required_string};
use crate::fail::{Failure, Outcome, message_reference};
use crate::js;
use codebot_db::store::CodeBotDb;
use codebot_workflows::answers::js_number_value;
use codebot_workflows::schedule::{Schedule, js_number, next_valid_occurrence, to_iso};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

/// `STORED_TRIGGER_KINDS`.
const STORED_TRIGGER_KINDS: &[&str] = &["manual", "schedule", "webhook"];

/// A `WorkflowStoreError` (`code` "missing" or "refused"): the message, and the reference `errorReference` gives it:
/// the one the text names, else `code/<code>`.
pub fn store_error(code: &str, message: impl Into<String>) -> Failure {
    let message = message.into();
    let reference = message_reference(&message).unwrap_or_else(|| format!("code/{code}"));
    Failure { message, reference: Some(reference) }
}

/// `refuse("missing", sourceText(key))`.
pub fn missing_error(key: &str) -> Failure {
    store_error("missing", text(key))
}

/// `refuse("refused", sourceText(key))`.
pub fn refused_error(key: &str) -> Failure {
    store_error("refused", text(key))
}

pub fn missing() -> Failure {
    missing_error("error.workflow.missing")
}

fn newer_steps() -> Failure {
    refused_error("error.workflow.newerSteps")
}

/// `databaseRows`.
pub fn rows(value: Value) -> Outcome<Vec<Value>> {
    let Value::Array(items) = value else { return Err(Failure::text("Invalid SQLite result set.")) };
    for (index, row) in items.iter().enumerate() {
        if !row.is_object() {
            return Err(Failure::text(format!("Invalid SQLite row at index {index}.")));
        }
    }
    Ok(items)
}

/// `databaseRow`.
pub fn row(value: Value) -> Option<Value> {
    value.is_object().then_some(value)
}

/// `checkedColumn`.
pub fn checked(row: &Value, key: &str, values: &[&str]) -> Outcome<String> {
    match row.get(key).and_then(Value::as_str) {
        Some(value) if values.contains(&value) => Ok(value.to_owned()),
        _ => Err(Failure::text(format!("Invalid SQLite column {key}."))),
    }
}

/// A number column as JSON, the way the TypeScript row reader gives it.
fn number_json(row: &Value, key: &str) -> Outcome<Value> {
    Ok(js_number_value(required_number(row, key)?))
}

/// `Number(value)` of a column value.
fn js_number_of(value: Option<&Value>) -> f64 {
    match value {
        None => f64::NAN,
        Some(Value::Null) => 0.0,
        Some(Value::Bool(flag)) => f64::from(u8::from(*flag)),
        Some(Value::Number(number)) => number.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(text)) => js_number(text),
        Some(_) => f64::NAN,
    }
}

fn number_or_nan(n: f64) -> Value {
    // NaN is not JSON; a node with it is not readable, and nothing keeps it.
    if n.is_finite() { js_number_value(n) } else { Value::String("NaN".into()) }
}

/// `readJson(text, valid)`.
fn read_json(text: Option<&Value>, valid: impl Fn(&Value) -> bool) -> Value {
    let Some(source) = text.and_then(Value::as_str) else { return Value::Null };
    match serde_json::from_str::<Value>(source) {
        Ok(value) if valid(&value) => codebot_workflows::answers::js_normalize(value),
        _ => Value::Null,
    }
}

fn optional_number(row: &Value, key: &str) -> Option<Value> {
    match row.get(key) {
        None | Some(Value::Null) => None,
        value => Some(number_or_nan(js_number_of(value))),
    }
}

/// `toNode`.
pub fn to_node(row: &Value) -> Option<Value> {
    let mut node = Map::new();
    node.insert("id".into(), row.get("node_id").cloned().unwrap_or(Value::Null));
    node.insert("kind".into(), row.get("kind").cloned().unwrap_or(Value::Null));
    node.insert(
        "at".into(),
        json!({ "x": number_or_nan(js_number_of(row.get("x"))), "y": number_or_nan(js_number_of(row.get("y"))) }),
    );
    let sizes: Vec<(&str, Value)> = ["width", "height", "font"]
        .into_iter()
        .filter_map(|key| optional_number(row, key).map(|value| (key, value)))
        .collect();
    if !sizes.is_empty() {
        node.insert("size".into(), Value::Object(sizes.into_iter().map(|(k, v)| (k.to_owned(), v)).collect()));
    }
    if row.get("locked").and_then(Value::as_f64) == Some(1.0) {
        node.insert("locked".into(), Value::Bool(true));
    }
    node.insert("fields".into(), read_json(row.get("fields_json"), Value::is_object));
    match row.get("schedule_json") {
        None | Some(Value::Null) => {}
        schedule => {
            node.insert("schedule".into(), read_json(schedule, is_routine_schedule));
        }
    }
    let node = Value::Object(node);
    is_workflow_node(&node).then_some(node)
}

/// `toEdge`.
pub fn to_edge(row: &Value) -> Option<Value> {
    let mut edge = Map::new();
    edge.insert("id".into(), row.get("edge_id").cloned().unwrap_or(Value::Null));
    edge.insert("from".into(), row.get("from_node_id").cloned().unwrap_or(Value::Null));
    edge.insert("to".into(), row.get("to_node_id").cloned().unwrap_or(Value::Null));
    edge.insert("type".into(), row.get("port_type").cloned().unwrap_or(Value::Null));
    match row.get("branch") {
        None | Some(Value::Null) => {}
        Some(branch) => {
            edge.insert("branch".into(), branch.clone());
        }
    }
    let edge = Value::Object(edge);
    is_workflow_edge(&edge).then_some(edge)
}

/// `placeholder`: a locked note where a node of a newer app is.
fn placeholder(row: &Value) -> Option<Value> {
    let (x, y) = (js_number_of(row.get("x")), js_number_of(row.get("y")));
    let at = if x.is_finite() && y.is_finite() { json!({ "x": js_number_value(x), "y": js_number_value(y) }) } else { json!({ "x": 0, "y": 0 }) };
    let node = json!({
        "id": row.get("node_id").cloned().unwrap_or(Value::Null),
        "kind": "note",
        "at": at,
        "locked": true,
        "fields": {},
    });
    is_workflow_node(&node).then_some(node)
}

/// A graph read from the rows, and whether a part of it could not be read (`StoredGraph`).
pub struct StoredGraph {
    pub graph: Value,
    pub unreadable: bool,
}

/// `toGraph`.
pub fn to_graph(node_rows: &[Value], edge_rows: &[Value], strokes_json: Option<&Value>) -> StoredGraph {
    let mut nodes = Vec::new();
    let mut readable: HashSet<String> = HashSet::new();
    let mut unreadable = false;
    for row in node_rows {
        let node = to_node(row);
        match &node {
            Some(node) => {
                readable.insert(node["id"].as_str().unwrap_or_default().to_owned());
            }
            None => unreadable = true,
        }
        if let Some(shown) = node.or_else(|| placeholder(row)) {
            nodes.push(shown);
        }
    }
    let mut edges = Vec::new();
    for row in edge_rows {
        match to_edge(row) {
            Some(edge)
                if edge["from"].as_str().is_some_and(|from| readable.contains(from))
                    && edge["to"].as_str().is_some_and(|to| readable.contains(to)) =>
            {
                edges.push(edge);
            }
            _ => unreadable = true,
        }
    }
    let strokes = read_json(strokes_json, Value::is_array);
    let graph = json!({ "nodes": nodes, "edges": edges, "strokes": strokes });
    if is_workflow_graph(&graph) {
        return StoredGraph { graph, unreadable };
    }
    let bare = json!({ "nodes": graph["nodes"], "edges": graph["edges"], "strokes": [] });
    let graph = if is_workflow_graph(&bare) { bare } else { json!({ "nodes": [], "edges": [], "strokes": [] }) };
    StoredGraph { graph, unreadable: true }
}

/// `toSummary`.
pub fn to_summary(row: &Value) -> Outcome<Value> {
    let status = row.get("last_run_status").cloned().unwrap_or(Value::Null);
    let at = optional_string(row, "last_run_at")?;
    let id = required_string(row, "workflow_id")?;
    let title = required_string(row, "title")?;
    let steps = number_json(row, "steps")?;
    let updated = required_string(row, "updated_at")?;
    let last_run = match at {
        Some(at) if contract::one_of(RUN_STATUSES, &status) => json!({ "status": status, "at": at }),
        _ => Value::Null,
    };
    let mut summary = json!({ "id": id, "title": title, "steps": steps, "updatedAt": updated, "lastRun": last_run });
    if required_number(row, "paused")? == 1.0 {
        summary["paused"] = Value::Bool(true);
    }
    Ok(summary)
}

/// `toVersion`.
fn to_version(row: &Value) -> Outcome<Value> {
    Ok(json!({
        "id": required_string(row, "version_id")?,
        "at": required_string(row, "created_at")?,
        "kind": checked(row, "kind", VERSION_KINDS)?,
        "revision": number_json(row, "graph_revision")?,
    }))
}

/// `storedGraph`.
fn stored_graph(source: &str) -> Outcome<Value> {
    match serde_json::from_str::<Value>(source) {
        Ok(graph) if is_workflow_graph(&graph) => Ok(codebot_workflows::answers::js_normalize(graph)),
        Ok(_) => Err(Failure::text("The stored workflow graph is invalid.")),
        Err(error) => Err(Failure::text(json_syntax_text(source, &error))),
    }
}

/// The text of the `SyntaxError` of `JSON.parse` (V8). Only a damaged database row gives it.
fn json_syntax_text(source: &str, _error: &serde_json::Error) -> String {
    if source.trim().is_empty() {
        return "Unexpected end of JSON input".to_owned();
    }
    format!("Unexpected token in JSON: \"{}\" is not valid JSON", js::slice(source, 0, 10))
}

/// `triggerKind`.
fn trigger_kind(node: &Value) -> Option<&'static str> {
    if node["kind"] != "trigger" {
        return None;
    }
    let value = node["fields"].get("trigger").unwrap_or(&Value::Null);
    let value = if value.is_null() { "manual" } else { value.as_str()? };
    STORED_TRIGGER_KINDS.iter().copied().find(|kind| *kind == value)
}

/// `nodeTimezone`.
pub fn node_timezone(node: &Value) -> Option<String> {
    node["fields"]["timezone"].as_str().filter(|zone| !zone.is_empty()).map(str::to_owned)
}

/// The options of the store: the id maker and `nextDueAt` (`workflowScheduleDueAt(() => serverTimezone.effective())`).
pub struct StoreOptions<'a> {
    pub create_id: &'a dyn Fn() -> String,
    /// The app's time zone (`serverTimezone.effective()`), for a trigger without its own zone.
    pub timezone: &'a dyn Fn() -> String,
    /// Whether the schedule trigger `workflowId/nodeId` has no computable next time (it retries later).
    pub schedule_problem: &'a dyn Fn(&str) -> bool,
}

impl StoreOptions<'_> {
    /// `workflowScheduleDueAt(timezone)(schedule, zone, now)`: the next run after `now`, or none when the schedule
    /// has none (a `RoutineInputError`).
    fn next_due_at(&self, schedule: &Value, zone: Option<&str>, now_ms: i64) -> Option<String> {
        let parsed = Schedule::from_value(schedule)?;
        let zone = zone.map_or_else(|| (self.timezone)(), str::to_owned);
        next_valid_occurrence(&parsed, &zone, now_ms).ok().map(to_iso)
    }
}

pub struct Store<'a> {
    db: &'a CodeBotDb,
    options: StoreOptions<'a>,
}

impl<'a> Store<'a> {
    pub fn new(db: &'a CodeBotDb, options: StoreOptions<'a>) -> Self {
        Self { db, options }
    }

    pub fn call(&self, op: &str, input: &Value) -> Outcome<Value> {
        codebot_db::workflows::call(self.db, op, input).map_err(Failure::from)
    }

    fn rows(&self, op: &str, input: &Value) -> Outcome<Vec<Value>> {
        rows(self.call(op, input)?)
    }

    fn row(&self, op: &str, input: &Value) -> Outcome<Option<Value>> {
        Ok(row(self.call(op, input)?))
    }

    /// `list()`.
    pub fn list(&self) -> Outcome<Vec<Value>> {
        self.rows("summaries", &json!({}))?.iter().map(to_summary).collect()
    }

    /// `listWithGraphs()`.
    pub fn list_with_graphs(&self) -> Outcome<Vec<Value>> {
        let summaries = self.rows("summaries", &json!({}))?;
        let nodes = by_workflow(self.rows("allNodes", &json!({}))?)?;
        let edges = by_workflow(self.rows("allEdges", &json!({}))?)?;
        summaries
            .iter()
            .map(|row| {
                let workflow_id = required_string(row, "workflow_id")?;
                let stored = to_graph(
                    nodes.get(&workflow_id).map_or(&[][..], Vec::as_slice),
                    edges.get(&workflow_id).map_or(&[][..], Vec::as_slice),
                    row.get("strokes_json"),
                );
                let mut item = json!({ "summary": to_summary(row)?, "graph": stored.graph });
                if stored.unreadable {
                    item["needsNewerApp"] = Value::Bool(true);
                }
                Ok(item)
            })
            .collect()
    }

    /// `workflowsOfAgent(agentId)`.
    pub fn workflows_of_agent(&self, agent_id: &str) -> Outcome<Vec<String>> {
        self.rows("workflowsOfAgent", &json!({ "agentId": agent_id }))?
            .iter()
            .map(|row| required_string(row, "workflow_id"))
            .collect()
    }

    /// `detail(workflowId)`.
    pub fn detail(&self, workflow_id: &str) -> Outcome<Option<Value>> {
        let Some(row) = self.row("summary", &json!({ "workflowId": workflow_id }))? else { return Ok(None) };
        let stored = self.graph(workflow_id, row.get("strokes_json"))?;
        let mut detail = json!({
            "summary": to_summary(&row)?,
            "graph": stored.graph,
            "revision": number_json(&row, "graph_revision")?,
            "triggers": self.triggers(workflow_id)?,
        });
        detail["format"] = json!(graph_format(&detail["graph"]));
        detail["hostFormat"] = json!(WORKFLOW_FORMAT);
        if stored.unreadable {
            detail["needsNewerApp"] = Value::Bool(true);
        }
        Ok(Some(detail))
    }

    pub fn require_detail(&self, workflow_id: &str) -> Outcome<Value> {
        self.detail(workflow_id)?.ok_or_else(missing)
    }

    /// `create(input, now, values)`.
    pub fn create(&self, title: &str, graph: Option<&Value>, paused: bool, now_ms: i64, new_values: bool) -> Outcome<Value> {
        let empty = json!({ "nodes": [], "edges": [], "strokes": [] });
        let graph = graph.unwrap_or(&empty);
        assert_runnable(graph)?;
        if new_values {
            assert_known_values(graph, || self.saved_nodes(graph))?;
        }
        let workflow_id = (self.options.create_id)();
        self.call(
            "create",
            &json!({
                "workflowId": workflow_id,
                "title": js::trim(title),
                "paused": paused,
                "now": to_iso(now_ms),
                "plan": self.plan(graph, now_ms),
            }),
        )?;
        self.require_detail(&workflow_id)
    }

    /// `rename(workflowId, title, now)`.
    pub fn rename(&self, workflow_id: &str, title: &str, now_ms: i64) -> Outcome<Value> {
        let changes = self.call(
            "rename",
            &json!({ "workflowId": workflow_id, "title": js::trim(title), "now": to_iso(now_ms) }),
        )?;
        if changes.as_f64() == Some(0.0) {
            return Err(missing());
        }
        Ok(self.require_detail(workflow_id)?["summary"].clone())
    }

    /// `setPaused(workflowId, paused, now)`.
    pub fn set_paused(&self, workflow_id: &str, paused: bool, now_ms: i64) -> Outcome<Value> {
        let changes =
            self.call("setPaused", &json!({ "workflowId": workflow_id, "paused": paused, "now": to_iso(now_ms) }))?;
        if changes.as_f64() == Some(0.0) {
            return Err(missing());
        }
        Ok(self.require_detail(workflow_id)?["summary"].clone())
    }

    /// `remove(workflowId, now)`: true when the workflow was there.
    pub fn remove(&self, workflow_id: &str, now_ms: i64) -> Outcome<bool> {
        Ok(self.call("remove", &json!({ "workflowId": workflow_id, "now": to_iso(now_ms) }))? == Value::Bool(true))
    }

    /// `saveGraph(workflowId, baseRevision, graph, now)`: `{ ok: true, revision }` or `{ ok: false, conflict }`.
    pub fn save_graph(&self, workflow_id: &str, base_revision: f64, graph: &Value, now_ms: i64) -> Outcome<Value> {
        assert_runnable(graph)?;
        if self.revision(workflow_id)? != base_revision {
            return Ok(json!({ "ok": false, "conflict": self.require_detail(workflow_id)? }));
        }
        let saved = self.require_detail(workflow_id)?;
        self.refuse_placeholders(workflow_id, &saved, graph)?;
        assert_known_values(graph, || Ok(saved["graph"]["nodes"].as_array().cloned().unwrap_or_default()))?;
        let result = self.call(
            "saveGraph",
            &json!({
                "workflowId": workflow_id,
                "baseRevision": js_number_value(base_revision),
                "plan": self.plan(graph, now_ms),
                "now": to_iso(now_ms),
                "versionId": (self.options.create_id)(),
                "intervalMs": AUTO_VERSION_INTERVAL_MS,
                "maxVersions": MAX_VERSIONS,
                "graphJson": stringify(graph),
            }),
        )?;
        match result["status"].as_str() {
            Some("missing") => Err(missing()),
            Some("conflict") => Ok(json!({ "ok": false, "conflict": self.require_detail(workflow_id)? })),
            _ => {
                let revision = result.get("revision").cloned().unwrap_or_else(|| js_number_value(base_revision + 1.0));
                Ok(json!({ "ok": true, "revision": revision }))
            }
        }
    }

    /// `versions(workflowId)`.
    pub fn versions(&self, workflow_id: &str) -> Outcome<Vec<Value>> {
        self.rows("versions", &json!({ "workflowId": workflow_id }))?.iter().map(to_version).collect()
    }

    /// `versionGraph(workflowId, versionId)`.
    pub fn version_graph(&self, workflow_id: &str, version_id: &str) -> Outcome<Option<Value>> {
        match self.row("versionGraph", &json!({ "workflowId": workflow_id, "versionId": version_id }))? {
            Some(row) => Ok(Some(stored_graph(&required_string(&row, "graph_json")?)?)),
            None => Ok(None),
        }
    }

    /// `restoreVersion(workflowId, versionId, now)`.
    pub fn restore_version(&self, workflow_id: &str, version_id: &str, now_ms: i64) -> Outcome<Value> {
        loop {
            let Some(row) = self.row("versionGraph", &json!({ "workflowId": workflow_id, "versionId": version_id }))?
            else {
                return Err(missing_error("error.workflow.versionMissing"));
            };
            let graph = stored_graph(&required_string(&row, "graph_json")?)?;
            assert_runnable(&graph)?;
            let current = self.require_detail(workflow_id)?;
            if current.get("needsNewerApp").is_some() {
                return Err(newer_steps());
            }
            let result = self.call(
                "restore",
                &json!({
                    "workflowId": workflow_id,
                    "expectedRevision": current["revision"],
                    "plan": self.plan(&graph, now_ms),
                    "now": to_iso(now_ms),
                    "versionId": (self.options.create_id)(),
                    "currentGraphJson": stringify(&current["graph"]),
                    "maxVersions": MAX_VERSIONS,
                }),
            )?;
            match result["status"].as_str() {
                Some("missing") => return Err(missing()),
                Some("conflict") => continue,
                _ => return self.require_detail(workflow_id),
            }
        }
    }

    /// `runVersionWrite(workflowId, revision, graph, now)`: the `addRunVersion` write (takes the version id now).
    pub fn run_version_write(&self, workflow_id: &str, revision: &Value, graph: &Value, now_ms: i64) -> Value {
        json!({
            "op": "addRunVersion",
            "input": {
                "workflowId": workflow_id,
                "revision": revision,
                "graphJson": stringify(graph),
                "versionId": (self.options.create_id)(),
                "now": to_iso(now_ms),
                "maxVersions": MAX_VERSIONS,
            },
        })
    }

    /// `nextTriggerDueAt()`.
    pub fn next_trigger_due_at(&self) -> Outcome<Option<String>> {
        match self.row("nextTriggerDueAt", &json!({}))? {
            Some(row) => optional_string(&row, "due"),
            None => Ok(None),
        }
    }

    /// `dueTriggers(now)`: `{ workflowId, nodeId, schedule, timezone, dueAt }`.
    pub fn due_triggers(&self, now_ms: i64) -> Outcome<Vec<Value>> {
        let mut due = Vec::new();
        for row in self.rows("dueTriggers", &json!({ "now": to_iso(now_ms) }))? {
            let source = optional_string(&row, "schedule_json")?.unwrap_or_else(|| "null".to_owned());
            let schedule: Value =
                serde_json::from_str(&source).map_err(|error| Failure::text(json_syntax_text(&source, &error)))?;
            if !is_routine_schedule(&schedule) {
                continue;
            }
            due.push(json!({
                "workflowId": required_string(&row, "workflow_id")?,
                "nodeId": required_string(&row, "node_id")?,
                "schedule": schedule,
                "timezone": optional_string(&row, "timezone")?,
                "dueAt": required_string(&row, "next_due_at")?,
            }));
        }
        Ok(due)
    }

    /// `advanceTrigger(due, nextDueAt, now)`.
    pub fn advance_trigger(&self, due: &Value, next_due_at: Option<&str>, now_ms: i64) -> Outcome<bool> {
        let changed = self.call(
            "advanceTrigger",
            &json!({
                "workflowId": due["workflowId"],
                "nodeId": due["nodeId"],
                "dueAt": due["dueAt"],
                "nextDueAt": next_due_at,
                "now": to_iso(now_ms),
            }),
        )?;
        Ok(changed == Value::Bool(true))
    }

    fn revision(&self, workflow_id: &str) -> Outcome<f64> {
        self.call("revision", &json!({ "workflowId": workflow_id }))?.as_f64().ok_or_else(missing)
    }

    /// `#savedNodes(nodes)`.
    fn saved_nodes(&self, graph: &Value) -> Outcome<Vec<Value>> {
        let mut ids: Vec<&str> = Vec::new();
        for node in graph["nodes"].as_array().into_iter().flatten() {
            let id = node["id"].as_str().unwrap_or_default();
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        Ok(self.rows("savedNodes", &json!({ "ids": ids }))?.iter().filter_map(to_node).collect())
    }

    fn graph(&self, workflow_id: &str, strokes_json: Option<&Value>) -> Outcome<StoredGraph> {
        let nodes = self.rows("nodes", &json!({ "workflowId": workflow_id }))?;
        let edges = self.rows("edges", &json!({ "workflowId": workflow_id }))?;
        Ok(to_graph(&nodes, &edges, strokes_json))
    }

    fn triggers(&self, workflow_id: &str) -> Outcome<Vec<Value>> {
        self.rows("triggers", &json!({ "workflowId": workflow_id }))?
            .iter()
            .map(|row| {
                let node_id = required_string(row, "node_id")?;
                let mut trigger = json!({
                    "nodeId": node_id,
                    "type": checked(row, "kind", STORED_TRIGGER_KINDS)?,
                    "nextDueAt": optional_string(row, "next_due_at")?,
                    "webhookUrl": optional_string(row, "url")?,
                });
                if (self.options.schedule_problem)(&format!("{workflow_id}/{node_id}")) {
                    trigger["scheduleProblem"] = Value::Bool(true);
                }
                Ok(trigger)
            })
            .collect()
    }

    /// `#refusePlaceholders`.
    fn refuse_placeholders(&self, workflow_id: &str, saved: &Value, graph: &Value) -> Outcome<()> {
        if saved.get("needsNewerApp").is_some() {
            return Err(newer_steps());
        }
        let stored: HashMap<String, String> = self
            .rows("nodeKinds", &json!({ "workflowId": workflow_id }))?
            .iter()
            .map(|row| Ok((required_string(row, "node_id")?, required_string(row, "kind")?)))
            .collect::<Outcome<_>>()?;
        let placeholder = |node: &Value| {
            node["kind"] == "note"
                && node.get("locked") == Some(&Value::Bool(true))
                && node["id"].as_str().and_then(|id| stored.get(id)).is_some_and(|kind| kind != "note")
        };
        if graph["nodes"].as_array().into_iter().flatten().any(placeholder) {
            return Err(newer_steps());
        }
        Ok(())
    }

    /// `#plan(graph, now)`: the rows of a graph write (schedules and due times).
    fn plan(&self, graph: &Value, now_ms: i64) -> Value {
        let nodes: Vec<Value> = graph["nodes"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|node| {
                let size = node.get("size");
                let size_of = |key: &str| size.and_then(|size| size.get(key)).cloned().unwrap_or(Value::Null);
                json!({
                    "id": node["id"],
                    "kind": node["kind"],
                    "agentId": node_agent_id(node),
                    "x": node["at"]["x"],
                    "y": node["at"]["y"],
                    "width": size_of("width"),
                    "height": size_of("height"),
                    "font": size_of("font"),
                    "locked": node.get("locked") == Some(&Value::Bool(true)),
                    "fieldsJson": stringify(&node["fields"]),
                    "scheduleJson": node.get("schedule").map(stringify),
                })
            })
            .collect();
        let edges: Vec<Value> = graph["edges"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|edge| {
                json!({
                    "id": edge["id"],
                    "from": edge["from"],
                    "to": edge["to"],
                    "type": edge["type"],
                    "branch": edge.get("branch").cloned().unwrap_or(Value::Null),
                })
            })
            .collect();
        let triggers: Vec<Value> = graph["nodes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|node| {
                let kind = trigger_kind(node)?;
                let timezone = node_timezone(node);
                let schedule = node.get("schedule").filter(|_| kind == "schedule");
                let next = schedule.and_then(|schedule| self.options.next_due_at(schedule, timezone.as_deref(), now_ms));
                Some(json!({
                    "nodeId": node["id"],
                    "kind": kind,
                    "timezone": timezone,
                    "scheduleJson": schedule.map(stringify),
                    "nextDueAt": next,
                }))
            })
            .collect();
        json!({ "nodes": nodes, "edges": edges, "triggers": triggers, "strokesJson": stringify(&graph["strokes"]) })
    }
}

fn by_workflow(rows: Vec<Value>) -> Outcome<HashMap<String, Vec<Value>>> {
    let mut groups: HashMap<String, Vec<Value>> = HashMap::new();
    for row in rows {
        groups.entry(required_string(&row, "workflow_id")?).or_default().push(row);
    }
    Ok(groups)
}

/// `assertRunnable`.
pub fn assert_runnable(graph: &Value) -> Outcome<()> {
    match graph_problem(graph) {
        Some(problem) => Err(refused_error(problem_key(problem))),
        None => Ok(()),
    }
}

/// `assertKnownValues(graph, saved)`.
fn assert_known_values(graph: &Value, saved: impl FnOnce() -> Outcome<Vec<Value>>) -> Outcome<()> {
    let empty = Map::new();
    let mut unknown: Vec<(&Value, &'static str)> = Vec::new();
    for node in graph["nodes"].as_array().into_iter().flatten() {
        let kind = node["kind"].as_str().unwrap_or_default();
        let fields = node["fields"].as_object().unwrap_or(&empty);
        for (name, _) in codebot_workflows::nodes::unknown_fields(kind, fields) {
            unknown.push((node, name));
        }
    }
    if unknown.is_empty() {
        return Ok(());
    }
    let before = saved()?;
    let changed = unknown.iter().any(|(node, name)| {
        !before.iter().any(|old| {
            old["id"] == node["id"] && old["kind"] == node["kind"] && same_field(old["fields"].get(*name), node["fields"].get(*name))
        })
    });
    if changed {
        return Err(refused_error("error.workflow.unknownValue"));
    }
    Ok(())
}

/// `old.fields[name] === node.fields[name]` (numbers compare by value).
fn same_field(left: Option<&Value>, right: Option<&Value>) -> bool {
    match (left, right) {
        (Some(Value::Number(a)), Some(Value::Number(b))) => a.as_f64() == b.as_f64(),
        (a, b) => a == b,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_decode_like_the_typescript_store() {
        let row = json!({ "node_id": "n", "kind": "trigger", "x": 1.5, "y": 2, "width": null, "height": 3, "font": null,
            "locked": 1, "fields_json": "{\"trigger\":\"schedule\"}", "schedule_json": "{\"kind\":\"hourly\",\"minute\":5}" });
        assert_eq!(
            to_node(&row).unwrap(),
            json!({ "id": "n", "kind": "trigger", "at": { "x": 1.5, "y": 2 }, "size": { "height": 3 }, "locked": true,
                "fields": { "trigger": "schedule" }, "schedule": { "kind": "hourly", "minute": 5 } })
        );
        let newer = json!({ "node_id": "m", "kind": "video", "x": 4, "y": 5, "locked": 0, "fields_json": "{}", "schedule_json": null });
        assert_eq!(to_node(&newer), None);
        let stored = to_graph(
            &[row, newer],
            &[json!({ "edge_id": "e", "from_node_id": "n", "to_node_id": "m", "port_type": "text", "branch": null })],
            Some(&json!("[]")),
        );
        assert!(stored.unreadable);
        assert_eq!(stored.graph["nodes"][1], json!({ "id": "m", "kind": "note", "at": { "x": 4, "y": 5 }, "locked": true, "fields": {} }));
        assert_eq!(stored.graph["edges"], json!([]));
    }

    #[test]
    fn summary_keys_and_errors() {
        let row = json!({ "workflow_id": "w", "title": "T", "steps": 2, "updated_at": "u", "paused": 1,
            "last_run_status": "done", "last_run_at": "a" });
        assert_eq!(
            to_summary(&row).unwrap(),
            json!({ "id": "w", "title": "T", "steps": 2, "updatedAt": "u", "lastRun": { "status": "done", "at": "a" }, "paused": true })
        );
        let mut bad = row.clone();
        bad["title"] = json!(3);
        assert_eq!(to_summary(&bad).unwrap_err().message, "Invalid SQLite column title.");
        assert_eq!(store_error("missing", "x").reference.as_deref(), Some("code/missing"));
    }
}
