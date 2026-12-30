//! `WorkflowRunStore` (src/backend/workflows/workflow-run-store.ts) on the Rust SQL of `codebot_db::workflow_runs`
//! (the `q` statement catalogue, `startRunWith`, `addStep`, `addReceipt`): the row decoders (`toRun`, `toStep`,
//! `toOutput`), the public shapes (`publicRun`, `publicStep`) and the run page. Every function runs on the open
//! connection (inside `Database::run`).
use super::contract::{
    BRANCHES, NODE_KINDS, PORT_TYPES, RUN_SOURCES, RUN_STATUSES, STEP_STATUSES, is_fields, is_identifier,
    is_workflow_graph, one_of, stringify,
};
use super::store::{checked, row, rows};
use crate::db::{optional_string, required_number, required_string};
use crate::fail::{Failure, Outcome};
use codebot_db::line_json::parse_stored;
use codebot_db::store::CodeBotDb;
use codebot_workflows::answers::{js_normalize, js_number_value};
use codebot_workflows::schedule::to_iso;
use serde_json::{Value, json};

pub const OPEN_STEP_STATUSES: &[&str] = &["running", "approval"];
pub const OPEN_RUN_STATUSES: &[&str] = &["running", "approval", "stopping"];
const OUTPUT_STATUSES: &[&str] = &["pending", "sending", "sent", "failed", "uncertain"];

/// `StoredWorkflowRun`.
#[derive(Debug, Clone, PartialEq)]
pub struct Run {
    pub id: String,
    pub workflow_id: String,
    pub number: f64,
    pub trigger_node_id: Option<String>,
    pub from_node_id: Option<String>,
    pub source: String,
    pub status: String,
    pub error: Option<String>,
    pub started_at: String,
    pub ended_at: Option<String>,
    pub scheduled_for: Option<String>,
    pub payload: Option<String>,
    pub graph: Value,
}

impl Run {
    /// `publicRun`.
    pub fn public(&self) -> Value {
        json!({
            "id": self.id,
            "workflowId": self.workflow_id,
            "number": js_number_value(self.number),
            "triggerNodeId": self.trigger_node_id,
            "source": self.source,
            "status": self.status,
            "error": self.error,
            "startedAt": self.started_at,
            "endedAt": self.ended_at,
        })
    }

    /// The run as `codebot_workflows::plan::plan` reads it (`runs.run(id)`).
    pub fn plan_value(&self) -> Value {
        json!({
            "id": self.id,
            "workflowId": self.workflow_id,
            "number": js_number_value(self.number),
            "triggerNodeId": self.trigger_node_id,
            "source": self.source,
            "status": self.status,
            "error": self.error,
            "startedAt": self.started_at,
            "endedAt": self.ended_at,
            "graph": self.graph,
            "fromNodeId": self.from_node_id,
            "scheduledFor": self.scheduled_for,
            "payload": self.payload,
        })
    }
}

/// `StoredWorkflowStep`.
#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    pub id: String,
    pub workflow_id: String,
    pub run_id: Option<String>,
    pub node_id: String,
    pub attempt: f64,
    pub kind: String,
    pub agent_id: Option<String>,
    pub status: String,
    pub delivery_id: Option<String>,
    pub turn_id: Option<String>,
    pub input: String,
    pub settings: Option<Value>,
    pub sources: Option<Value>,
    pub output: Option<String>,
    pub branch: Option<String>,
    pub error: Option<String>,
    pub started_at: Option<String>,
    pub ended_at: Option<String>,
    pub created_at: String,
    pub sequence: f64,
}

impl Step {
    /// `publicStep`.
    pub fn public(&self) -> Value {
        json!({
            "id": self.id,
            "workflowId": self.workflow_id,
            "runId": self.run_id,
            "nodeId": self.node_id,
            "attempt": js_number_value(self.attempt),
            "agentId": self.agent_id,
            "status": self.status,
            "output": self.output,
            "branch": self.branch,
            "error": self.error,
            "startedAt": self.started_at,
            "endedAt": self.ended_at,
        })
    }

    /// The step as `codebot_workflows::plan::plan` reads it (`runs.steps(id)`).
    pub fn plan_value(&self) -> Value {
        let mut value = self.public();
        value["kind"] = json!(self.kind);
        value["input"] = json!(self.input);
        value["settings"] = self.settings.clone().unwrap_or(Value::Null);
        value["sources"] = self.sources.clone().unwrap_or(Value::Null);
        value["deliveryId"] = json!(self.delivery_id);
        value["turnId"] = json!(self.turn_id);
        value["createdAt"] = json!(self.created_at);
        value["sequence"] = js_number_value(self.sequence);
        value
    }

    pub fn is_open(&self) -> bool {
        OPEN_STEP_STATUSES.contains(&self.status.as_str())
    }
}

/// `WorkflowOutputDelivery`.
#[derive(Debug, Clone, PartialEq)]
pub struct OutputDelivery {
    pub step_id: String,
    pub connection_id: String,
    pub place_id: String,
    pub text: String,
    pub status: String,
    pub reason: Option<String>,
}

/// `WorkflowStepEnd`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct StepEnd {
    pub status: String,
    pub output: Option<String>,
    pub branch: Option<String>,
    pub error: Option<String>,
}

impl StepEnd {
    pub fn failed(error: impl Into<String>) -> Self {
        Self { status: "failed".into(), error: Some(error.into()), ..Self::default() }
    }

    pub fn done(output: impl Into<String>) -> Self {
        Self { status: "done".into(), output: Some(output.into()), ..Self::default() }
    }

    pub fn stopped() -> Self {
        Self { status: "stopped".into(), ..Self::default() }
    }
}

/// `NewWorkflowStep`.
#[derive(Debug, Clone, Default)]
pub struct NewStep {
    pub workflow_id: String,
    pub run_id: Option<String>,
    pub node_id: String,
    pub kind: String,
    pub request_id: String,
    pub agent_id: Option<String>,
    pub status: String,
    pub input: String,
    pub settings: Option<Value>,
    pub sources: Option<Value>,
    pub output: Option<String>,
    pub branch: Option<String>,
    pub error: Option<String>,
}

fn invalid_step_column(column: &str) -> Failure {
    Failure::text(format!("Invalid SQLite column: workflow_steps.{column}"))
}

/// `runGraph`.
fn run_graph(row: &Value) -> Option<Value> {
    let graph = parse_stored(row.get("graph_json")?.as_str()?).ok()?;
    is_workflow_graph(&graph).then(|| js_normalize(graph))
}

fn to_run(row: &Value, graph: Value) -> Outcome<Run> {
    Ok(Run {
        id: required_string(row, "run_id")?,
        workflow_id: required_string(row, "workflow_id")?,
        number: required_number(row, "number")?,
        trigger_node_id: optional_string(row, "trigger_node_id")?,
        from_node_id: optional_string(row, "from_node_id")?,
        source: checked(row, "source", RUN_SOURCES)?,
        status: checked(row, "status", RUN_STATUSES)?,
        error: optional_string(row, "error")?,
        started_at: required_string(row, "started_at")?,
        ended_at: optional_string(row, "ended_at")?,
        scheduled_for: optional_string(row, "scheduled_for")?,
        payload: optional_string(row, "payload")?,
        graph,
    })
}

fn readable_run(row: &Value) -> Outcome<Option<Run>> {
    match run_graph(row) {
        Some(graph) => Ok(Some(to_run(row, graph)?)),
        None => Ok(None),
    }
}

fn strict_run(row: &Value) -> Outcome<Run> {
    readable_run(row)?.ok_or_else(|| Failure::text("Invalid SQLite column: workflow_runs.graph_json"))
}

/// `isWorkflowStepSource`.
pub fn is_step_source(value: &Value) -> bool {
    let nullable_id = |key: &str| value.get(key).is_some_and(|id| id.is_null() || is_identifier(id));
    value.is_object()
        && is_identifier(&value["from"])
        && one_of(PORT_TYPES, &value["type"])
        && nullable_id("stepId")
        && nullable_id("attachmentId")
}

fn json_column(row: &Value, column: &str, valid: impl Fn(&Value) -> bool) -> Outcome<Option<Value>> {
    let Some(text) = optional_string(row, column)? else { return Ok(None) };
    let value = parse_stored(&text).map_err(|_| Failure::text(syntax_error_text(&text)))?;
    if !valid(&value) {
        return Err(invalid_step_column(column));
    }
    Ok(Some(js_normalize(value)))
}

/// The `SyntaxError` text of `JSON.parse` for a damaged column (only a damaged database row gives it).
fn syntax_error_text(text: &str) -> String {
    if text.trim().is_empty() { "Unexpected end of JSON input".into() } else { format!("\"{text}\" is not valid JSON") }
}

/// `toStep`.
pub fn to_step(row: &Value) -> Outcome<Step> {
    let branch = row.get("branch").filter(|branch| one_of(BRANCHES, branch)).and_then(Value::as_str);
    Ok(Step {
        id: required_string(row, "step_id")?,
        workflow_id: required_string(row, "workflow_id")?,
        run_id: optional_string(row, "run_id")?,
        node_id: required_string(row, "node_id")?,
        attempt: required_number(row, "attempt")?,
        kind: checked(row, "kind", NODE_KINDS)?,
        agent_id: optional_string(row, "agent_id")?,
        status: checked(row, "status", STEP_STATUSES)?,
        delivery_id: optional_string(row, "delivery_id")?,
        turn_id: optional_string(row, "turn_id")?,
        input: required_string(row, "input")?,
        settings: json_column(row, "settings_json", is_fields)?,
        sources: json_column(row, "sources_json", |value| value.as_array().is_some_and(|list| list.iter().all(is_step_source)))?,
        output: optional_string(row, "output")?,
        branch: branch.map(str::to_owned),
        error: optional_string(row, "error")?,
        started_at: optional_string(row, "started_at")?,
        ended_at: optional_string(row, "ended_at")?,
        created_at: required_string(row, "created_at")?,
        sequence: required_number(row, "sequence")?,
    })
}

fn to_output(row: &Value) -> Outcome<OutputDelivery> {
    Ok(OutputDelivery {
        step_id: required_string(row, "step_id")?,
        connection_id: required_string(row, "connection_id")?,
        place_id: required_string(row, "place_id")?,
        text: required_string(row, "text")?,
        status: checked(row, "status", OUTPUT_STATUSES)?,
        reason: optional_string(row, "reason")?,
    })
}

/// `runCursor(before)`.
fn run_cursor(before: &str) -> (String, String) {
    match before.rfind('|') {
        Some(bar) => (before[..bar].to_owned(), before[bar + 1..].to_owned()),
        None => (before.to_owned(), String::new()),
    }
}

pub struct Runs<'a> {
    db: &'a CodeBotDb,
    create_id: &'a dyn Fn() -> String,
}

impl<'a> Runs<'a> {
    pub fn new(db: &'a CodeBotDb, create_id: &'a dyn Fn() -> String) -> Self {
        Self { db, create_id }
    }

    fn call(&self, op: &str, input: &Value) -> Outcome<Value> {
        codebot_db::workflow_runs::call(self.db, op, input).map_err(Failure::from)
    }

    fn all(&self, op: &str, args: Value) -> Outcome<Vec<Value>> {
        rows(self.call("q", &json!({ "op": op, "args": args }))?)
    }

    fn get(&self, op: &str, args: Value) -> Outcome<Option<Value>> {
        Ok(row(self.call("q", &json!({ "op": op, "args": args }))?))
    }

    fn exec(&self, op: &str, args: Value) -> Outcome<f64> {
        Ok(self.call("q", &json!({ "op": op, "args": args }))?.as_f64().unwrap_or(0.0))
    }

    /// `startRun(input, now, created, follow)` on the Rust path: an id only for a new run, the `after` writes in the
    /// same transaction. Gives the run and whether it is new.
    #[allow(clippy::too_many_arguments)]
    pub fn start_run(
        &self,
        workflow_id: &str,
        trigger_node_id: Option<&str>,
        from_node_id: Option<&str>,
        source: &str,
        scheduled_for: Option<&str>,
        idempotency_key: &str,
        revision: &Value,
        graph: &Value,
        payload: Option<&str>,
        now_ms: i64,
        follow: &dyn Fn(&str, &str) -> Vec<Value>,
    ) -> Outcome<(Run, bool)> {
        if let Some(known) = self.get("runIdByKey", json!([workflow_id, idempotency_key]))?
            && let Some(run) = self.run(&required_string(&known, "run_id")?)?
        {
            return Ok((run, false));
        }
        let run_id = (self.create_id)();
        let started_at = to_iso(now_ms);
        let result = self.call(
            "startRunWith",
            &json!({
                "workflowId": workflow_id,
                "idempotencyKey": idempotency_key,
                "runId": run_id,
                "triggerNodeId": trigger_node_id,
                "fromNodeId": from_node_id,
                "source": source,
                "scheduledFor": scheduled_for,
                "revision": revision,
                "graphJson": stringify(graph),
                "payload": payload,
                "now": started_at,
                "after": follow(&run_id, &started_at),
            }),
        )?;
        let stored = result["runId"].as_str().unwrap_or_default().to_owned();
        let run = self.run(&stored)?.ok_or_else(|| Failure::text("A new workflow run was not stored."))?;
        Ok((run, result["created"] == Value::Bool(true)))
    }

    /// `run(runId)`.
    pub fn run(&self, run_id: &str) -> Outcome<Option<Run>> {
        match self.get("run", json!([run_id]))? {
            Some(row) => Ok(Some(strict_run(&row)?)),
            None => Ok(None),
        }
    }

    /// `handoffSource(runId)`.
    pub fn handoff_source(&self, run_id: &str) -> Outcome<Option<String>> {
        if let Some(run) = self.get("handoffRun", json!([run_id]))? {
            return Ok(run["source"].as_str().filter(|source| RUN_SOURCES.contains(source)).map(str::to_owned));
        }
        Ok(self.get("handoffSolo", json!([run_id]))?.map(|_| "manual".to_owned()))
    }

    /// `openRuns()`.
    pub fn open_runs(&self) -> Outcome<Vec<Run>> {
        let mut runs = Vec::new();
        for row in self.all("openRuns", json!([]))? {
            if let Some(run) = readable_run(&row)? {
                runs.push(run);
            }
        }
        Ok(runs)
    }

    /// `unreadableOpenRunIds()`.
    pub fn unreadable_open_run_ids(&self) -> Outcome<Vec<String>> {
        let mut ids = Vec::new();
        for row in self.all("openRunGraphs", json!([]))? {
            if run_graph(&row).is_none() {
                ids.push(required_string(&row, "run_id")?);
            }
        }
        Ok(ids)
    }

    /// `setRunStatus(runId, status, error, now)`.
    pub fn set_run_status(&self, run_id: &str, status: &str, error: Option<&str>, now_ms: i64) -> Outcome<bool> {
        let at = to_iso(now_ms);
        let ended = if OPEN_RUN_STATUSES.contains(&status) { None } else { Some(at.clone()) };
        Ok(self.exec("setRunStatus", json!([status, error, ended, at, run_id, status, error]))? > 0.0)
    }

    /// `reopenRun(runId, now)`.
    pub fn reopen_run(&self, run_id: &str, now_ms: i64) -> Outcome<bool> {
        Ok(self.exec("reopenRun", json!([to_iso(now_ms), run_id]))? > 0.0)
    }

    /// `steps(runId)`.
    pub fn steps(&self, run_id: &str) -> Outcome<Vec<Step>> {
        self.all("steps", json!([run_id]))?.iter().map(to_step).collect()
    }

    /// `step(stepId)`.
    pub fn step(&self, step_id: &str) -> Outcome<Option<Step>> {
        self.get("step", json!([step_id]))?.as_ref().map(to_step).transpose()
    }

    /// `earlierAttempts(step, limit)`.
    pub fn earlier_attempts(&self, step: &Step, limit: i64) -> Outcome<Vec<Step>> {
        let rows = match &step.run_id {
            None => self.all(
                "earlierSolo",
                json!([step.workflow_id, step.node_id, js_number_value(step.sequence), limit]),
            )?,
            Some(run_id) => {
                self.all("earlierRun", json!([run_id, step.node_id, js_number_value(step.attempt), limit]))?
            }
        };
        rows.iter().map(to_step).collect()
    }

    pub fn retried_by_another(&self, step_id: &str, request_id: &str) -> Outcome<bool> {
        Ok(self.get("retriedByAnother", json!([step_id, request_id]))?.is_some())
    }

    /// `runningAgentStep(deliveryId)`.
    pub fn running_agent_step(&self, delivery_id: &str) -> Outcome<Option<Step>> {
        self.get("runningAgentStep", json!([delivery_id]))?.as_ref().map(to_step).transpose()
    }

    /// `keepAgentAnswer(stepId, deliveryId, output, now)`.
    pub fn keep_agent_answer(&self, step_id: &str, delivery_id: &str, output: &str, now_ms: i64) -> Outcome<bool> {
        Ok(self.exec("keepAgentAnswer", json!([output, to_iso(now_ms), step_id, delivery_id]))? > 0.0)
    }

    /// `openSteps()`.
    pub fn open_steps(&self) -> Outcome<Vec<Step>> {
        self.all("openSteps", json!([]))?.iter().map(to_step).collect()
    }

    /// `latestDone(workflowId)`: the last done step of each node, in step order.
    pub fn latest_done(&self, workflow_id: &str) -> Outcome<Vec<Step>> {
        latest_by_node(self.all("latestDone", json!([workflow_id]))?.iter().map(to_step).collect::<Outcome<_>>()?)
    }

    /// `latestSettled(workflowId)`.
    pub fn latest_settled(&self, workflow_id: &str) -> Outcome<Vec<Step>> {
        latest_by_node(self.all("latestSettled", json!([workflow_id]))?.iter().map(to_step).collect::<Outcome<_>>()?)
    }

    /// `addStep(input, now)`.
    pub fn add_step(&self, input: &NewStep, now_ms: i64) -> Outcome<Step> {
        let write = self.step_write(input, now_ms);
        let stored = row(self.call("addStep", &write["input"])?)
            .ok_or_else(|| Failure::text("A new workflow step was not stored."))?;
        to_step(&stored)
    }

    /// `stepWrite(input, now)`: the `addStep` write (takes the step id now).
    pub fn step_write(&self, input: &NewStep, now_ms: i64) -> Value {
        json!({
            "op": "addStep",
            "input": {
                "stepId": (self.create_id)(),
                "workflowId": input.workflow_id,
                "runId": input.run_id,
                "nodeId": input.node_id,
                "requestId": input.request_id,
                "kind": input.kind,
                "agentId": input.agent_id,
                "status": input.status,
                "input": input.input,
                "settingsJson": input.settings.as_ref().map(stringify),
                "sourcesJson": input.sources.as_ref().map(stringify),
                "output": input.output,
                "branch": input.branch,
                "error": input.error,
                "now": to_iso(now_ms),
            },
        })
    }

    /// `recordUsedSettings(stepId, used)`.
    pub fn record_used_settings(&self, step_id: &str, used: &serde_json::Map<String, Value>) -> Outcome<()> {
        let Some(Some(Value::Object(mut settings))) = self.step(step_id)?.map(|step| step.settings) else {
            return Ok(());
        };
        for (key, value) in used {
            settings.insert(key.clone(), value.clone());
        }
        self.exec("recordUsedSettings", json!([stringify(&Value::Object(settings)), step_id]))?;
        Ok(())
    }

    /// `attachDelivery(stepId, deliveryId, now)`.
    pub fn attach_delivery(&self, step_id: &str, delivery_id: &str, now_ms: i64) -> Outcome<()> {
        self.exec("attachDelivery", json!([delivery_id, to_iso(now_ms), step_id]))?;
        Ok(())
    }

    /// `replaceDelivery(stepId, deliveryId, nextDeliveryId, now)`.
    pub fn replace_delivery(&self, step_id: &str, delivery_id: &str, next: &str, now_ms: i64) -> Outcome<bool> {
        Ok(self.exec("replaceDelivery", json!([next, to_iso(now_ms), step_id, delivery_id]))? > 0.0)
    }

    /// `attachTurn(stepId, turnId, now)`.
    pub fn attach_turn(&self, step_id: &str, turn_id: &str, now_ms: i64) -> Outcome<()> {
        self.exec("attachTurn", json!([turn_id, to_iso(now_ms), step_id, turn_id]))?;
        Ok(())
    }

    /// `awaitApproval(stepId, now)`.
    pub fn await_approval(&self, step_id: &str, now_ms: i64) -> Outcome<bool> {
        Ok(self.exec("awaitApproval", json!([to_iso(now_ms), step_id]))? > 0.0)
    }

    /// `settleStep(stepId, end, now)`: true when an open step ended.
    pub fn settle_step(&self, step_id: &str, end: &StepEnd, now_ms: i64) -> Outcome<bool> {
        let at = to_iso(now_ms);
        let bound = json!([end.status, end.output, end.branch, end.error, at, at, at, step_id]);
        Ok(self.exec("settleStep", bound)? > 0.0)
    }

    /// `addOutput(output, now)`.
    pub fn add_output(&self, step_id: &str, connection_id: &str, place_id: &str, text: &str, now_ms: i64) -> Outcome<()> {
        let at = to_iso(now_ms);
        self.exec("addOutput", json!([step_id, connection_id, place_id, text, at, at]))?;
        Ok(())
    }

    /// `output(stepId)`.
    pub fn output(&self, step_id: &str) -> Outcome<Option<OutputDelivery>> {
        self.get("output", json!([step_id]))?.as_ref().map(to_output).transpose()
    }

    /// `claimOutput(stepId, now)`.
    pub fn claim_output(&self, step_id: &str, now_ms: i64) -> Outcome<bool> {
        Ok(self.exec("claimOutput", json!([to_iso(now_ms), step_id]))? > 0.0)
    }

    /// `endOutput(stepId, status, reason, now)`.
    pub fn end_output(&self, step_id: &str, status: &str, reason: Option<&str>, now_ms: i64) -> Outcome<()> {
        let at = to_iso(now_ms);
        let sent = (status == "sent").then(|| at.clone());
        self.exec("endOutput", json!([status, reason, sent, at, step_id]))?;
        Ok(())
    }

    /// `page(workflowId, before, limit, shown)`: the stored page; [`Page::render`] gives the answer with the shown
    /// steps (the delivery reads of `shown` happen after the database work).
    pub fn page(&self, workflow_id: &str, before: Option<&str>, limit: i64) -> Outcome<Page> {
        let rows = match before {
            None => self.all("pageFirst", json!([workflow_id, limit + 1]))?,
            Some(before) => {
                let (started_at, run_id) = run_cursor(before);
                self.all("pageBefore", json!([workflow_id, started_at, started_at, run_id, limit + 1]))?
            }
        };
        let empty = json!({ "nodes": [], "edges": [], "strokes": [] });
        let mut runs: Vec<Run> =
            rows.iter().map(|row| to_run(row, run_graph(row).unwrap_or_else(|| empty.clone()))).collect::<Outcome<_>>()?;
        let more = runs.len() as i64 > limit;
        runs.truncate(usize::try_from(limit).unwrap_or(0));
        let next_before = match runs.last() {
            Some(last) if more => Some(format!("{}|{}", last.started_at, last.id)),
            _ => None,
        };
        let solo = match before {
            None => self.all("pageSolo", json!([workflow_id, limit]))?.iter().map(to_step).collect::<Outcome<Vec<_>>>()?,
            Some(_) => Vec::new(),
        };
        let mut details = Vec::new();
        for run in runs {
            let steps = self.steps(&run.id)?;
            details.push((run, steps));
        }
        Ok(Page { runs: details, solo, next_before })
    }
}

/// A stored page of runs (`WorkflowRunPage` before `shown`).
pub struct Page {
    pub runs: Vec<(Run, Vec<Step>)>,
    pub solo: Vec<Step>,
    pub next_before: Option<String>,
}

impl Page {
    /// Every step of the page, in the order `shown` sees them.
    pub fn steps(&self) -> impl Iterator<Item = &Step> {
        self.runs.iter().flat_map(|(_, steps)| steps.iter()).chain(self.solo.iter())
    }

    /// `{ runs: [{ run, steps }], soloSteps, nextBefore }`.
    pub fn render(&self, shown: &mut dyn FnMut(&Step) -> Value) -> Value {
        let runs: Vec<Value> = self
            .runs
            .iter()
            .map(|(run, steps)| json!({ "run": run.public(), "steps": steps.iter().map(&mut *shown).collect::<Vec<_>>() }))
            .collect();
        let solo: Vec<Value> = self.solo.iter().map(&mut *shown).collect();
        json!({ "runs": runs, "soloSteps": solo, "nextBefore": self.next_before })
    }
}

/// `new Map(steps.map((step) => [step.nodeId, step]))`: the last step of each node, in the order of first insertion.
fn latest_by_node(steps: Vec<Step>) -> Outcome<Vec<Step>> {
    let mut latest: Vec<Step> = Vec::new();
    for step in steps {
        match latest.iter_mut().find(|known| known.node_id == step.node_id) {
            Some(slot) => *slot = step,
            None => latest.push(step),
        }
    }
    Ok(latest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn step_rows_decode() {
        let row = json!({ "step_id": "s", "workflow_id": "w", "run_id": null, "node_id": "n", "attempt": 1, "kind": "llm",
            "agent_id": null, "status": "done", "delivery_id": null, "turn_id": null, "input": "", "settings_json": "{\"model\":\"m\"}",
            "sources_json": "[{\"from\":\"a\",\"type\":\"text\",\"stepId\":null,\"attachmentId\":null}]", "output": "o", "branch": "maybe",
            "error": null, "started_at": "a", "ended_at": "b", "created_at": "c", "sequence": 7 });
        let step = to_step(&row).unwrap();
        assert_eq!(step.branch, None);
        assert_eq!(step.public()["attempt"], json!(1));
        let mut bad = row.clone();
        bad["sources_json"] = json!("[{\"from\":\"a\",\"type\":\"text\"}]");
        assert_eq!(to_step(&bad).unwrap_err().message, "Invalid SQLite column: workflow_steps.sources_json");
        assert_eq!(run_cursor("2026-01-01T00:00:00.000Z|r|x"), ("2026-01-01T00:00:00.000Z|r".into(), "x".into()));
    }
}
