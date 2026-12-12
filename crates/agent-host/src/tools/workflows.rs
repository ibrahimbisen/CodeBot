//! The workflow tools of the `codebot` namespace (`handleWorkflowTool`, `handleWorkflowAnswerTool` of
//! src/backend/workflows/workflow-tools.ts and their call in `#handleCodeBotTool`): `list_workflows`, `read_workflow`,
//! `edit_workflow`, `delete_workflow`, `run_workflow`, `read_workflow_runs` and `workflow_answer`.
//!
//! The gates are in [`super::codebot`]. This module checks the arguments (the zod schemas of the TS), asks the user on a
//! card before a delete (`status.agent.workflowDelete`, always asked), and gives the work to the app's workflow service:
//! the core sets [`WorkflowTools`] ([`set_workflow_tools`]).
use super::env::{Res, ToolEnv};
use super::errors;
use super::host_env::HostEnv;
use super::request::ToolRequest;
use super::schema::{Z, boolean, int_range, one_of, text, trimmed};
use crate::host::AgentHost;
use crate::providers::BoxFuture;
use crate::texts::{Param, text_with};
use codebot_runtime::tools::zod::{S, Seg};
use codebot_runtime::tools::{ToolError, tool_failure, tool_result};
use serde_json::{Map, Value, json};
use std::sync::{Arc, PoisonError};

/// What a workflow tool knows of the call (`callerId`, `callKey`, the agent ids, the zone of a new schedule).
#[derive(Debug, Clone, Default)]
pub struct WorkflowCall {
    pub caller_id: String,
    pub call_key: String,
    pub agent_ids: Vec<String>,
    pub schedule_timezone: Option<String>,
}

/// The answer of the workflow service.
#[derive(Debug, Clone, PartialEq)]
pub enum WorkflowAnswer {
    /// `codeBotToolResult(value)`.
    Done(Value),
    /// `codeBotToolFailure(text)`.
    Refused(String),
    /// A delete waits for the user's approval: the title of the workflow.
    ConfirmDelete(String),
}

/// The app's workflow service as the tools use it.
pub trait WorkflowTools: Send + Sync {
    /// One workflow tool with its checked arguments; `delete_approved` after the user accepted the delete card. `Err`:
    /// a failure that is not a refusal of the workflow store.
    fn run(&self, tool: &str, args: Value, call: WorkflowCall, delete_approved: bool) -> BoxFuture<Result<WorkflowAnswer, String>>;
    /// `giveAnswer(deliveryIds, answer)` with the checked `answer` of `workflow_answer`.
    fn answer(&self, delivery_ids: Vec<String>, answer: Value) -> BoxFuture<Result<WorkflowAnswer, String>>;
}

/// Sets (or clears) the workflow service of the tools.
pub fn set_workflow_tools(host: &AgentHost, tools: Option<Arc<dyn WorkflowTools>>) {
    *host.tools().workflows.write().unwrap_or_else(PoisonError::into_inner) = tools;
}

fn workflow_tools(host: &AgentHost) -> Option<Arc<dyn WorkflowTools>> {
    host.tools().workflows.read().unwrap_or_else(PoisonError::into_inner).clone()
}

const IDENTIFIER: usize = 128;
const WORKFLOW_TITLE: usize = 160;
const WORKFLOW_NODES: usize = 200;
const WORKFLOW_STEP_INPUT: usize = 32_000;
const OPS: &[&str] = &["add", "update", "move", "remove", "connect", "disconnect"];
/// `WORKFLOW_NODE_KINDS` without `asset`.
const AGENT_NODE_KINDS: &[&str] =
    &["text", "prompt", "llm", "agent", "image", "trigger", "condition", "approval", "output", "note", "shape"];
const BRANCHES: &[&str] = &["yes", "no"];
const PORT_TYPES: &[&str] = &["text", "image", "file"];

fn identifier() -> Z {
    text(1, IDENTIFIER)
}

fn string() -> Z {
    Z::S(S::string())
}

fn number() -> Z {
    Z::S(S::Num { int: false, gt: None, gte: None, max: None })
}

fn point() -> Z {
    Z::strict(vec![("x", number()), ("y", number())])
}

fn any() -> Z {
    Z::S(S::Any)
}

fn op_schema() -> Z {
    Z::strict(vec![
        ("op", one_of(OPS)),
        ("ref", string().opt()),
        ("node", string().opt()),
        ("kind", one_of(AGENT_NODE_KINDS).opt()),
        // `z.object({}).catchall(fieldValue)` and `z.object({ kind: z.string() }).catchall(z.unknown())`: checked in
        // [`check_op_values`].
        ("fields", any().opt()),
        ("schedule", any().opt()),
        ("at", point().opt()),
        ("from", string().opt()),
        ("to", string().opt()),
        ("branch", one_of(BRANCHES).opt()),
        ("type", one_of(PORT_TYPES).opt()),
    ])
}

fn schema(tool: &str) -> Z {
    match tool {
        "list_workflows" => Z::strict(vec![]),
        "read_workflow" => Z::strict(vec![("workflowId", identifier()), ("layout", boolean().opt())]),
        "edit_workflow" => Z::strict(vec![
            ("workflowId", identifier().opt()),
            ("title", trimmed(1, WORKFLOW_TITLE).opt()),
            ("ops", Z::array(op_schema(), None, Some(WORKFLOW_NODES)).opt()),
            ("tidy", boolean().opt()),
        ]),
        "delete_workflow" => Z::strict(vec![("workflowId", identifier())]),
        "run_workflow" => Z::strict(vec![
            ("workflowId", identifier()),
            ("fromNodeId", identifier().opt()),
            ("only", boolean().opt()),
            ("input", trimmed(1, WORKFLOW_STEP_INPUT).opt()),
        ]),
        _ => Z::strict(vec![
            ("workflowId", identifier()),
            ("runId", identifier().opt()),
            ("limit", int_range(1.0, 5.0).opt()),
        ]),
    }
}

/// The catchall members of the ops: `fields` (each value a string, number, boolean or null) and `schedule` (an object
/// with a string `kind`). The parsed op keeps the given values.
fn check_op_values(args: &Value, issues: &mut Vec<codebot_runtime::tools::zod::Issue>) {
    let field_value = || Z::Union(vec![string(), number(), boolean(), Z::S(S::Null)]);
    for (index, op) in args["ops"].as_array().into_iter().flatten().enumerate() {
        let base = vec![Seg::Key("ops".into()), Seg::Idx(index)];
        if let Some(fields) = op.get("fields") {
            let mut path = [base.clone(), vec![Seg::Key("fields".into())]].concat();
            match fields.as_object() {
                Some(fields) => {
                    for (name, value) in fields {
                        path.push(Seg::Key(name.clone()));
                        field_value().parse(Some(value), &mut path, issues);
                        path.pop();
                    }
                }
                None => {
                    Z::object(vec![]).parse(Some(fields), &mut path, issues);
                }
            }
        }
        if let Some(schedule) = op.get("schedule") {
            let mut path = [base, vec![Seg::Key("schedule".into())]].concat();
            Z::object(vec![("kind", string())]).parse(Some(schedule), &mut path, issues);
        }
    }
}

/// `schema.parse(args)` (`args ?? {}` for `list_workflows`).
fn parse(tool: &str, arguments: Option<&Value>) -> Res<Value> {
    let empty = json!({});
    let value = match arguments {
        None | Some(Value::Null) if tool == "list_workflows" => Some(&empty),
        other => other,
    };
    let mut parsed = schema(tool).safe_parse(value).map_err(|issues| errors::invalid(issues, false))?;
    if tool == "edit_workflow" {
        let mut issues = Vec::new();
        check_op_values(&parsed, &mut issues);
        if !issues.is_empty() {
            return Err(errors::invalid(issues, false));
        }
        // The catchall members keep every given key (the strict op schema keeps only its own keys and their values).
        if let (Some(ops), Some(given)) = (parsed.get_mut("ops").and_then(Value::as_array_mut), value.and_then(|value| value["ops"].as_array())) {
            for (op, given) in ops.iter_mut().zip(given) {
                for key in ["fields", "schedule"] {
                    if let Some(member) = given.get(key) {
                        op[key] = member.clone();
                    }
                }
            }
        }
    }
    Ok(parsed)
}

fn answer_of(result: Result<WorkflowAnswer, String>) -> Res<Value> {
    match result.map_err(ToolError::Failed)? {
        WorkflowAnswer::Done(value) => Ok(tool_result(&value)),
        WorkflowAnswer::Refused(message) => Ok(tool_failure(&message)),
        WorkflowAnswer::ConfirmDelete(_) => Err(ToolError::Failed("The workflow delete needs an approval.".into())),
    }
}

fn unavailable() -> ToolError {
    ToolError::Failed("Workflows are unavailable.".into())
}

fn param<'a>(params: &'a Value, key: &str) -> &'a str {
    params.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// `handleWorkflowTool(tool, args, workflows, callerId, callKey, agentIds, scheduleTimezone, confirmDelete)`.
pub async fn handle(env: &HostEnv, request: &ToolRequest, params: &Value, sender: &str) -> Res<Value> {
    let tool = param(params, "tool");
    let Some(service) = workflow_tools(env.host()) else { return Err(unavailable()) };
    let args = parse(tool, params.get("arguments"))?;
    let (thread_id, turn_id) = (param(params, "threadId"), param(params, "turnId"));
    let agent_ids = env.store_list()?.iter().filter_map(|agent| agent.get("id").and_then(Value::as_str).map(str::to_owned)).collect();
    let schedule_timezone = match env.chosen_timezone()? {
        Some(zone) => Some(zone),
        None => env.turn_sender_timezone(sender, turn_id)?,
    };
    let call = WorkflowCall {
        caller_id: sender.to_owned(),
        call_key: format!("{thread_id}:{turn_id}:{}", param(params, "callId")),
        agent_ids,
        schedule_timezone,
    };
    let first = service.run(tool, args.clone(), call.clone(), false).await;
    let title = match first {
        Ok(WorkflowAnswer::ConfirmDelete(title)) => title,
        other => return answer_of(other),
    };
    if !confirm_delete(env, request, params, sender, &title).await? {
        return Ok(tool_failure("The user declined the delete. Do not try again unless they ask."));
    }
    answer_of(service.run(tool, args, call, true).await)
}

/// `confirmDelete(title)`: the user's card, always asked; true only for "accept".
async fn confirm_delete(env: &HostEnv, request: &ToolRequest, params: &Value, sender: &str, title: &str) -> Res<bool> {
    let approval = json!({
        "requestId": request.id_json(),
        "agentId": sender,
        "threadId": env.public_thread_id(sender, param(params, "threadId"))?,
        "turnId": params.get("turnId").cloned().unwrap_or(Value::Null),
        "kind": "permissions",
        "command": null,
        "cwd": null,
        "reason": text_with("status.agent.workflowDelete", &[("title", Param::Text(title))]),
        "grantRoot": null,
        "permissions": null,
    });
    let decision = crate::attention::await_tool_approval(
        env.host(),
        env.client()?,
        &request.to_json(),
        request.signal.is_cancelled(),
        &approval,
        true,
        false,
    )
    .await
    .map_err(|error| ToolError::Failed(error.message))?;
    Ok(decision == "accept")
}

/// `handleWorkflowAnswerTool(args, workflows, deliveryIds)`: the deliveries of the turn are the sender's.
pub async fn answer(env: &HostEnv, params: &Value, sender: &str) -> Res<Value> {
    let empty = json!({});
    let arguments = match params.get("arguments") {
        None | Some(Value::Null) => &empty,
        Some(value) => value,
    };
    let parsed = Z::strict(vec![("answer", any())]).safe_parse(Some(arguments)).map_err(|issues| errors::invalid(issues, false))?;
    let given = parsed.get("answer").cloned();
    // `z.union([z.object({}).catchall(z.unknown()), z.string().max(INPUT_LIMITS.workflowStepInput)])`.
    if !given.as_ref().is_some_and(Value::is_object) {
        let mut issues = Vec::new();
        let mut path = vec![Seg::Key("answer".into())];
        Z::Union(vec![Z::object(vec![]), super::schema::text_max(WORKFLOW_STEP_INPUT)]).parse(given.as_ref(), &mut path, &mut issues);
        if !issues.is_empty() {
            return Err(errors::invalid(issues, false));
        }
    }
    let Some(service) = workflow_tools(env.host()) else { return Err(unavailable()) };
    let delivery_ids: Vec<String> = env
        .find_deliveries_by_turn(sender, param(params, "turnId"))?
        .iter()
        .filter_map(|context| context.pointer("/delivery/id").and_then(Value::as_str).map(str::to_owned))
        .collect();
    answer_of(service.answer(delivery_ids, given.unwrap_or(Value::Object(Map::new()))).await)
}
