//! The engine as a plan: `workflows:engine.plan`. The TypeScript host owns the run store (SQLite) and the services that
//! do the work of a step (agent turns, model calls, media, channels). It gives Rust one run with its steps; Rust runs
//! the `advance` loop (`engine.rs`) on a copy and answers with
//!
//! - `ops`: what to write to the real store, in order (add a step, settle it, ask for approval). A step is named by its
//!   request id (`runId:nodeId:attempt`), which the real store keeps unique, so replaying an op is safe;
//! - `dispatches`: steps that stay `running` for the host to do (agent, model, image, outputs to channels, ...). The
//!   host settles them later and asks for a new plan;
//! - `notices`: texts for the person (approval asked, plain output);
//! - `status` and `ended`: the run status after the pass, and the end report when the run finished.
//!
//! Steps that Rust can finish alone: trigger, prompt, asset, approval, a plain output, a condition with a `check`, the
//! skips, and the steps that fail at once (unsupported node, answer fields that do not fit, an invalid check). Step
//! inputs, the approval question and the output title are filled from the answer fields of the steps before
//! (`answers.rs`), like `workflows.ts` does. The secret redaction of error texts in step inputs (`redactText`) stays in
//! TypeScript: the host passes the steps with their `error` already redacted.

use std::collections::HashMap;

use serde_json::{Value, json};

use crate::answers::{
    CHECK_FIELD, Reader, agent_answer_ask, answer_fields_of, check_passes, fill_template, parse_check,
    readable_answer_inputs, step_answer, step_answer_gap, template_values,
};
use crate::engine::{Advanced, RunEnd, RunView, StepEnd, StepRunner, advance};
use crate::events::{EXTERNAL_EVENT_START, workflow_schedule_output};
use crate::graph::{
    Graph, Node, Step, WORKFLOW_STEP_INPUT_LIMIT, agent_step_text, ended_without_answer, input_text, js_slice, js_trim,
    unsupported_node,
};
use crate::runstore::{MemoryRunStore, RunStore};

pub const MSG_NODE_UNSUPPORTED: &str = "This version of CodeBot cannot run image, file and message steps yet.";
/// `error.workflow.answerSetup`.
pub const MSG_ANSWER_SETUP: &str =
    "The answer fields of this workflow have a problem here: {fields}. Correct the workflow, then run the step again.";
/// `error.workflow.answerSourceEnded`.
pub const MSG_ANSWER_SOURCE_ENDED: &str = "These fields have no value, because the step that gives them did not finish: {fields}. Run that step again first.";
/// `error.workflow.checkInvalid`.
pub const MSG_CHECK_INVALID: &str = "The check of this step is not valid. Correct it, then run the step again.";
const AGENT_STEP_DEFAULT: &str = "Do this step of the workflow with the input below.";

/// One write for the real store.
#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    /// `runs.addStep(input, now)`: `input` has `requestId`, `status` (`running` or `skipped`), `input`, settings, sources.
    /// `step_id` is the id the plan gave the row. A source of a later row in the same plan names it (`sources[].stepId`):
    /// the host puts the id its own store gave the row in its place.
    AddStep { step_id: String, input: Value },
    /// `runs.settleStep(<step of the request id>, end, now)`.
    SettleStep { request_id: String, end: Value },
    /// `runs.awaitApproval(<step of the request id>, now)`.
    AwaitApproval { request_id: String },
}

impl Op {
    pub fn to_value(&self) -> Value {
        match self {
            Self::AddStep { step_id, input } => json!({ "op": "addStep", "stepId": step_id, "input": input }),
            Self::SettleStep { request_id, end } => json!({ "op": "settleStep", "requestId": request_id, "end": end }),
            Self::AwaitApproval { request_id } => json!({ "op": "awaitApproval", "requestId": request_id }),
        }
    }
}

/// A step the host has to do. It is `running` in the store after the `AddStep` op.
#[derive(Debug, Clone, PartialEq)]
pub struct Dispatch {
    pub request_id: String,
    pub node_id: String,
    pub kind: String,
    pub agent_id: Option<String>,
    pub input: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    /// Set when Rust does not handle this run (the reason is text for the log). All other fields are empty then.
    pub declined: Option<String>,
    pub status: Option<String>,
    pub changed: bool,
    pub ops: Vec<Op>,
    pub dispatches: Vec<Dispatch>,
    pub notices: Vec<Value>,
    pub ended: Option<RunEnd>,
}

impl Plan {
    fn declined(reason: &str) -> Self {
        Self {
            declined: Some(reason.to_owned()),
            status: None,
            changed: false,
            ops: Vec::new(),
            dispatches: Vec::new(),
            notices: Vec::new(),
            ended: None,
        }
    }

    pub fn to_value(&self) -> Value {
        json!({
            "declined": self.declined,
            "status": self.status,
            "changed": self.changed,
            "ops": self.ops.iter().map(Op::to_value).collect::<Vec<_>>(),
            "dispatches": self.dispatches.iter().map(|d| json!({
                "requestId": d.request_id, "nodeId": d.node_id, "kind": d.kind, "agentId": d.agent_id, "input": d.input,
            })).collect::<Vec<_>>(),
            "notices": self.notices,
            "ended": self.ended.as_ref().map(|end| json!({
                "runId": end.run_id, "status": end.status, "source": end.source, "startedAt": end.started_at,
                "endedAtMs": end.ended_at_ms, "stepKinds": end.step_kinds,
            })),
        })
    }
}

/// Records what the engine writes, so the host can write the same to its store.
struct Recorder {
    inner: MemoryRunStore,
    ops: Vec<Op>,
}

impl Recorder {
    fn request_of(&self, step_id: &str) -> String {
        self.inner.request_id_of(step_id).unwrap_or_default()
    }
}

impl RunView for Recorder {
    fn run(&self, run_id: &str) -> Value {
        RunView::run(&self.inner, run_id)
    }
    fn steps(&self, run_id: &str) -> Vec<Value> {
        RunView::steps(&self.inner, run_id)
    }
}

impl RunStore for Recorder {
    fn start_run(&mut self, input: &Value, now: i64) -> Result<Value, String> {
        self.inner.start_run(input, now)
    }
    fn add_step(&mut self, input: &Value, now: i64) -> Result<Value, String> {
        let before = RunView::steps(&self.inner, input["runId"].as_str().unwrap_or("")).len();
        let step = self.inner.add_step(input, now)?;
        // An idempotent add (the request id exists) returns the old row and writes nothing.
        if RunView::steps(&self.inner, input["runId"].as_str().unwrap_or("")).len() > before {
            let step_id = step["id"].as_str().unwrap_or_default().to_owned();
            self.ops.push(Op::AddStep { step_id, input: input.clone() });
        }
        Ok(step)
    }
    fn set_run_status(&mut self, run_id: &str, status: &str, error: Option<&str>, now: i64) -> bool {
        self.inner.set_run_status(run_id, status, error, now)
    }
    fn reopen_run(&mut self, run_id: &str, now: i64) -> bool {
        self.inner.reopen_run(run_id, now)
    }
    fn settle_step(&mut self, step_id: &str, end: &Value, now: i64) -> bool {
        let request_id = self.request_of(step_id);
        let settled = self.inner.settle_step(step_id, end, now);
        if settled {
            self.ops.push(Op::SettleStep { request_id, end: end.clone() });
        }
        settled
    }
    fn await_approval(&mut self, step_id: &str, now: i64) -> bool {
        let request_id = self.request_of(step_id);
        let moved = self.inner.await_approval(step_id, now);
        if moved {
            self.ops.push(Op::AwaitApproval { request_id });
        }
        moved
    }
}

/// The runner of a plan: it finishes the steps Rust can and lists the others as dispatches.
struct PlanRunner {
    graph: Graph,
    workflow_title: String,
    default_timezone: String,
    dispatches: Vec<Dispatch>,
    notices: Vec<Value>,
}

fn field_text(node: &Node, name: &str) -> String {
    node.fields.get(name).and_then(Value::as_str).unwrap_or("").to_owned()
}

fn node_agent_id(node: &Node) -> Option<String> {
    let id = node.fields.get("agentId").and_then(Value::as_str).filter(|id| !id.is_empty());
    id.filter(|_| node.kind == "agent").map(str::to_owned)
}

/// `githubOutputInput`: the message (or the plain inputs) first, then the external event blocks of the inputs.
pub fn github_output_input(inputs: &[String], message: Option<String>) -> String {
    let is_event = |input: &str| js_trim(input).starts_with(EXTERNAL_EVENT_START);
    let events: Vec<&str> = inputs.iter().map(|input| js_trim(input)).filter(|input| is_event(input)).collect();
    let text = message.unwrap_or_else(|| {
        let plain: Vec<String> = inputs.iter().filter(|input| !is_event(input)).cloned().collect();
        input_text(&plain)
    });
    let parts: Vec<&str> = std::iter::once(text.as_str()).chain(events).filter(|part| !part.is_empty()).collect();
    js_slice(&parts.join("\n\n"), WORKFLOW_STEP_INPUT_LIMIT)
}

impl PlanRunner {
    /// `answerGapOf`: the error of a step whose answer fields cannot be read.
    fn answer_gap(&self, node: &Node, latest: &HashMap<String, Step>) -> Option<String> {
        answer_gap_text(&self.graph, node, latest)
    }

    /// `fillOf(step, run)(text, reader)`.
    fn fill(&self, text: &str, node_id: &str, latest: &HashMap<String, Step>, reader: Reader) -> String {
        if !text.contains("{{") {
            return text.to_owned();
        }
        fill_template(text, &template_values(&self.graph, node_id, latest, reader))
    }
}

/// `answerGapOf(step, node, run)`: the error of a step whose answer fields cannot be read (`error.workflow.answerSetup`
/// or `error.workflow.answerSourceEnded`).
pub fn answer_gap_text(graph: &Graph, node: &Node, latest: &HashMap<String, Step>) -> Option<String> {
    let identity = |text: &str| text.to_owned();
    let ended = |node_id: &str| ended_without_answer(graph, node_id, latest, &identity);
    let gap = step_answer_gap(graph, node, &ended)?;
    let text = if gap.kind == "setup" { MSG_ANSWER_SETUP } else { MSG_ANSWER_SOURCE_ENDED };
    Some(text.replace("{fields}", &gap.names))
}

/// `stepInput(node, workflowId, inputs, graph, latest)` of workflows.ts: the input text a new step gets.
pub fn step_input(
    graph: &Graph,
    workflow_title: &str,
    node: &Node,
    inputs: &[String],
    latest: &HashMap<String, Step>,
) -> String {
    if node.kind == "output" {
        let message = field_text(node, "message");
        let filled = (!js_trim(&message).is_empty())
            .then(|| fill_template(&message, &template_values(graph, &node.id, latest, Reader::Person)));
        if field_text(node, "target") == "github" {
            return github_output_input(inputs, filled);
        }
        return filled
            .unwrap_or_else(|| input_text(&readable_answer_inputs(graph, &node.id, latest, inputs)));
    }
    let text = input_text(inputs);
    if node.kind != "agent" {
        return text;
    }
    let task = fill_template(
        &field_text(node, "task"),
        &template_values(graph, &node.id, latest, Reader::Model),
    );
    let fields = answer_fields_of(node);
    let task = if fields.is_empty() {
        task
    } else {
        let trimmed = js_trim(&task);
        let first = if trimmed.is_empty() { AGENT_STEP_DEFAULT } else { trimmed };
        format!("{first}\n\n{}", agent_answer_ask(&fields))
    };
    agent_step_text(workflow_title, &task, &text)
}

impl StepRunner for PlanRunner {
    fn step_input(&mut self, _run: &Value, node: &Node, inputs: &[String], latest: &HashMap<String, Step>) -> String {
        step_input(&self.graph, &self.workflow_title, node, inputs, latest)
    }

    fn agent_id(&self, node: &Node) -> Option<String> {
        node_agent_id(node)
    }

    fn execute(&mut self, step: &Value, node: &Node, run: &Value, latest: &HashMap<String, Step>) -> StepEnd {
        if unsupported_node(node) {
            return StepEnd::Failed { error: MSG_NODE_UNSUPPORTED.to_owned() };
        }
        if let Some(error) = self.answer_gap(node, latest) {
            return StepEnd::Failed { error };
        }
        let done = |output: String| StepEnd::Done { output: Some(output), branch: None };
        let input = step["input"].as_str().unwrap_or("").to_owned();
        match node.kind.as_str() {
            "trigger" => {
                if let Some(payload) = run["payload"].as_str().filter(|p| !p.is_empty()) {
                    return done(payload.to_owned());
                }
                if node.fields.get("trigger").and_then(Value::as_str) != Some("schedule") {
                    return done(String::new());
                }
                let at = run["scheduledFor"].as_str().or_else(|| run["startedAt"].as_str()).unwrap_or("");
                let zone = Some(field_text(node, "timezone")).filter(|z| !z.is_empty());
                done(workflow_schedule_output(at, zone.as_deref().unwrap_or(&self.default_timezone)))
            }
            "prompt" => done(field_text(node, "text")),
            "asset" => done(field_text(node, "fileId")),
            "condition" if !js_trim(&field_text(node, CHECK_FIELD)).is_empty() => {
                match parse_check(&field_text(node, CHECK_FIELD)) {
                    Some(check) => {
                        let answer = step_answer(&self.graph, &node.id, latest);
                        let branch = if check_passes(&check, &answer) { "yes" } else { "no" };
                        StepEnd::Done { output: Some(input), branch: Some(json!(branch)) }
                    }
                    None => StepEnd::Failed { error: MSG_CHECK_INVALID.to_owned() },
                }
            }
            "approval" => {
                self.notices.push(json!({
                    "kind": "approval", "workflowId": step["workflowId"], "workflowTitle": self.workflow_title,
                    "text": self.fill(&field_text(node, "question"), &node.id, latest, Reader::Person),
                }));
                StepEnd::Approval
            }
            "output" if !is_channel_target(node) => {
                let title = self.fill(&field_text(node, "title"), &node.id, latest, Reader::Person);
                let title = js_trim(&title);
                self.notices.push(json!({
                    "kind": "output", "workflowId": step["workflowId"],
                    "workflowTitle": if title.is_empty() { self.workflow_title.as_str() } else { title },
                    "text": input,
                }));
                done(input)
            }
            _ => {
                self.dispatches.push(Dispatch {
                    request_id: format!(
                        "{}:{}:{}",
                        step["runId"].as_str().unwrap_or(""),
                        node.id,
                        step["attempt"].as_i64().unwrap_or(1)
                    ),
                    node_id: node.id.clone(),
                    kind: node.kind.clone(),
                    agent_id: node_agent_id(node),
                    input,
                });
                StepEnd::Waiting
            }
        }
    }
}

/// An output that goes to a connected place or to a file instead of the app notice.
fn is_channel_target(node: &Node) -> bool {
    matches!(
        field_text(node, "target").as_str(),
        "channel" | "chat-channel" | "file" | "github" | "discord" | "telegram" | "slack"
    )
}

/// Plan one `advance` pass. `run` and `steps` are `runs.run(id)` and `runs.steps(id)` of the host; `now_ms` is its clock.
pub fn plan(run: &Value, steps: &[Value], workflow_title: &str, default_timezone: &str, now_ms: i64) -> Plan {
    let run_id = run["id"].as_str().unwrap_or("").to_owned();
    let mut inner = MemoryRunStore::new();
    inner.seed(run, steps);
    let mut store = Recorder { inner, ops: Vec::new() };
    let mut runner = PlanRunner {
        graph: Graph::from_value(&run["graph"]),
        workflow_title: workflow_title.to_owned(),
        default_timezone: default_timezone.to_owned(),
        dispatches: Vec::new(),
        notices: Vec::new(),
    };
    match advance(&mut store, &mut runner, &run_id, now_ms) {
        Ok(Advanced { status, changed, ended, .. }) => Plan {
            declined: None,
            status,
            changed,
            ops: store.ops,
            dispatches: runner.dispatches,
            notices: runner.notices,
            ended,
        },
        Err(error) => Plan::declined(&error),
    }
}
