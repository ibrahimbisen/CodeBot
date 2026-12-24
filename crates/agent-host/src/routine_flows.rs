//! The links between the agents of a routine at work (`RoutineFlows` of `routine-flows/routine-flows.ts`): when a run
//! of a routine ends, its answer goes to the agents that the links name, and from them to the next agents. The links
//! are made with the tools of [`crate::tools::routine_flows`].
//!
//! A sweep reads the ended runs and the open steps after a turn, a queue or a routine changed, and once at the start.
//! Without a link it reads nothing. Unlike TypeScript, a run of a routine without links gets no step of its owner:
//! only the canvas of the Electron app showed it.
use crate::error::AgentResult;
use crate::host::AgentHost;
use crate::texts::text as source_text;
use crate::tools::routine_flows::{Link, agents_of_routine, changed, depths, links_for_routines, query, string};
use codebot_db::schema::{iso_from_millis, now_iso, now_millis};
use codebot_runtime::js_text::js_trim;
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// `SWEEP_WINDOW_MS`.
const SWEEP_WINDOW_MS: i64 = 7 * 24 * 60 * 60 * 1000;
/// `FULL_SWEEP_INTERVAL_MS`.
const FULL_SWEEP_INTERVAL_MS: i64 = 30 * 60 * 1000;
/// `SWEEP_OVERLAP_MS`.
const SWEEP_OVERLAP_MS: i64 = 10 * 60 * 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Mark {
    at: i64,
    full_at: i64,
}

#[derive(Default)]
struct Passes {
    sweeping: bool,
    again: bool,
    swept: Option<Mark>,
}

/// The state of the sweeps (`coalescedPasses`).
#[derive(Default)]
pub struct RoutineFlows(Mutex<Passes>);

impl RoutineFlows {
    fn lock(&self) -> MutexGuard<'_, Passes> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

struct Sweeping(Arc<AgentHost>);

impl Drop for Sweeping {
    fn drop(&mut self) {
        self.0.routine_flows().lock().sweeping = false;
    }
}

/// One agent's part of one run (`RoutineFlowStep`).
#[derive(Debug, Clone)]
struct Step {
    id: String,
    run_id: String,
    agent_id: String,
    delivery_id: Option<String>,
    input: String,
    output: Option<String>,
    status: String,
}

impl Step {
    fn from_row(row: &Value) -> Self {
        let optional = |key: &str| row.get(key).and_then(Value::as_str).map(str::to_owned);
        Step {
            id: string(row, "step_id").to_owned(),
            run_id: string(row, "run_id").to_owned(),
            agent_id: string(row, "agent_id").to_owned(),
            delivery_id: optional("delivery_id"),
            input: string(row, "input").to_owned(),
            output: optional("output"),
            status: string(row, "status").to_owned(),
        }
    }
}

fn rows(host: &Arc<AgentHost>, op: &str, args: Value) -> AgentResult<Vec<Value>> {
    Ok(query(host, op, args)?.as_array().cloned().unwrap_or_default())
}

fn steps(host: &Arc<AgentHost>, run_id: &str) -> AgentResult<Vec<Step>> {
    Ok(rows(host, "fSteps", json!([run_id]))?.iter().map(Step::from_row).collect())
}

/// `run(runId)`: the row of the run.
fn run_row(host: &Arc<AgentHost>, run_id: &str) -> AgentResult<Option<Value>> {
    Ok(Some(query(host, "fRun", json!([run_id]))?).filter(Value::is_object))
}

/// `addStep(input)`: `None` when the agent already has a step in this run.
fn add_step(
    host: &Arc<AgentHost>,
    run_id: &str,
    agent_id: &str,
    input: &str,
    status: &str,
    output: Option<&str>,
    error: Option<&str>,
) -> AgentResult<Option<Step>> {
    let (id, now) = (uuid::Uuid::new_v4().to_string(), now_iso());
    let added = query(host, "fAddStep", json!([id, run_id, agent_id, input, output, status, error, now, now]))?;
    if added.as_i64() == Some(0) {
        return Ok(None);
    }
    Ok(steps(host, run_id)?.into_iter().find(|step| step.id == id))
}

/// `settleStep(stepId, status, output, error)`: true when the step was still open.
fn settle(host: &Arc<AgentHost>, step_id: &str, status: &str, output: Option<&str>, error: Option<&str>) -> AgentResult<bool> {
    Ok(query(host, "fSettleStep", json!([status, output, error, now_iso(), step_id]))?.as_i64().unwrap_or(0) > 0)
}

/// `dependencies.delivery(deliveryId)`: its status, turn and error.
fn delivery(host: &Arc<AgentHost>, delivery_id: &str) -> AgentResult<Option<Value>> {
    let context = host.mailbox().with(|mailbox| mailbox.get_delivery(delivery_id))?;
    Ok(context.and_then(|context| context.get("delivery").cloned()).filter(Value::is_object))
}

fn answer_of(host: &Arc<AgentHost>, agent_id: &str, delivery: Option<&Value>) -> AgentResult<Option<String>> {
    match delivery.and_then(|delivery| delivery["turnId"].as_str()) {
        Some(turn_id) => crate::service::stored_turn_answer(host, agent_id, turn_id),
        None => Ok(None),
    }
}

/// The links that the run has: those that existed when it started.
fn links_of_run(host: &Arc<AgentHost>, run: &Value) -> AgentResult<Vec<Link>> {
    let mut links = links_for_routines(host, &[string(run, "routine_id").to_owned()])?;
    links.retain(|link| link.created_at.as_str() <= string(run, "created_at"));
    Ok(links)
}

/// `quietRoutineRun(run)`.
fn quiet_run(run: &Value) -> bool {
    string(run, "run_kind") == "scheduled" || matches!(string(run, "run_source"), "script" | "webhook")
}

/// `recordOwnerStep(run)`.
fn record_owner_step(host: &Arc<AgentHost>, run: &Value) -> AgentResult<bool> {
    let (run_id, agent_id, instruction) = (string(run, "run_id"), string(run, "agent_id"), string(run, "instruction"));
    let delivery = match run["delivery_id"].as_str() {
        Some(delivery_id) => delivery(host, delivery_id)?,
        None => None,
    };
    let step = match string(run, "status") {
        "succeeded" => {
            let output = answer_of(host, agent_id, delivery.as_ref())?;
            add_step(host, run_id, agent_id, instruction, "succeeded", output.as_deref(), None)?
        }
        status => {
            let status = if status == "cancelled" { "cancelled" } else { "failed" };
            let error = run["error"].as_str().or_else(|| delivery.as_ref().and_then(|delivery| delivery["error"].as_str()));
            add_step(host, run_id, agent_id, instruction, status, None, error)?
        }
    };
    Ok(step.is_some())
}

/// `settleFromDelivery(step)`.
fn settle_from_delivery(host: &Arc<AgentHost>, step: &Step, delivery_id: &str) -> AgentResult<bool> {
    let Some(delivery) = delivery(host, delivery_id)? else {
        return settle(host, &step.id, "failed", None, Some(&source_text("error.backend.routineFlowLinkGone")));
    };
    let error = delivery["error"].as_str();
    match (string(&delivery, "status"), error) {
        ("completed", Some(error)) => settle(host, &step.id, "failed", None, Some(error)),
        ("completed", None) => {
            let output = answer_of(host, &step.agent_id, Some(&delivery))?;
            settle(host, &step.id, "succeeded", output.as_deref(), None)
        }
        ("cancelled", error) => settle(host, &step.id, "cancelled", None, error),
        ("failed" | "interrupted", error) => settle(host, &step.id, "failed", None, error),
        _ => Ok(false),
    }
}

/// `sendStep(run, step)`: the work goes into the mailbox of the agent once, also when the app stops before it is noted.
async fn send_step(host: &Arc<AgentHost>, run: &Value, step: &Step) -> AgentResult<()> {
    let handoff = json!({
        "run": {
            "id": run["run_id"], "routineId": run["routine_id"], "routineName": run["routine_name"],
            "scheduledFor": run["scheduled_for"],
        },
        "agentId": step.agent_id,
        "text": step.input,
        "idempotencyKey": format!("routine-flow-{}", step.id),
    });
    match crate::routines::enqueue_handoff(host, &handoff).await {
        Ok(delivery_id) => query(host, "fAttachDelivery", json!([delivery_id, now_iso(), step.id])).map(drop),
        Err(error) => {
            tracing::warn!(error = %error.message, "A routine flow could not hand work on.");
            settle(host, &step.id, "failed", None, Some(&source_text("error.backend.routineFlowHandoffFailed"))).map(drop)
        }
    }
}

struct Input<'a> {
    from: String,
    answer: &'a str,
    instruction: &'a str,
}

/// `handoffText(routineName, inputs)`.
fn handoff_text(routine_name: &str, inputs: &[Input<'_>]) -> String {
    let parts: Vec<String> = inputs
        .iter()
        .map(|input| {
            let answer = if input.answer.is_empty() { "(no answer text)" } else { input.answer };
            format!("{} answered:\n\n{answer}", input.from)
        })
        .collect();
    let mut instructions: Vec<&str> = Vec::new();
    for instruction in inputs.iter().map(|input| js_trim(input.instruction)) {
        if !instruction.is_empty() && !instructions.contains(&instruction) {
            instructions.push(instruction);
        }
    }
    let task = if instructions.is_empty() { "Do your part of the routine with this.".to_owned() } else { instructions.join("\n\n") };
    format!("The routine \"{routine_name}\" continues with you.\n\n{}\n\n{task}", parts.join("\n\n---\n\n"))
}

fn agent_name(host: &Arc<AgentHost>, agent_id: &str) -> String {
    let agent = host.store().ok().and_then(|store| store.get(agent_id));
    agent.and_then(|agent| agent["name"].as_str().map(str::to_owned)).unwrap_or_else(|| agent_id.to_owned())
}

/// `advance(run)`: the next agents of the run get their work. Answers the agents whose steps changed.
async fn advance(host: &Arc<AgentHost>, run: &Value) -> AgentResult<Vec<String>> {
    let mut touched = Vec::new();
    let links = links_of_run(host, run)?;
    if links.is_empty() {
        return Ok(touched);
    }
    let (run_id, owner) = (string(run, "run_id"), string(run, "agent_id"));
    let depth = depths(owner, &links);
    let mut known: HashMap<String, Step> =
        steps(host, run_id)?.into_iter().map(|step| (step.agent_id.clone(), step)).collect();
    let mut order: Vec<&String> = depth.keys().filter(|agent_id| agent_id.as_str() != owner).collect();
    order.sort_by_key(|agent_id| (depth[*agent_id], links.iter().position(|link| link.to == **agent_id)));
    for agent_id in order {
        if known.contains_key(agent_id) {
            continue;
        }
        let incoming: Vec<&Link> = links.iter().filter(|link| link.to == *agent_id && depth.contains_key(&link.from)).collect();
        let sources: Vec<(&Link, Option<&Step>)> = incoming.iter().map(|link| (*link, known.get(&link.from))).collect();
        if sources.iter().any(|(_, step)| step.is_none_or(|step| step.status == "running")) {
            continue;
        }
        let inputs: Vec<Input<'_>> = sources
            .iter()
            .filter_map(|(link, step)| step.map(|step| (*link, step)))
            .filter(|(_, step)| step.status == "succeeded" && !(step.output.is_none() && quiet_run(run)))
            .map(|(link, step)| Input {
                from: agent_name(host, &link.from),
                answer: step.output.as_deref().unwrap_or_default(),
                instruction: &link.instruction,
            })
            .collect();
        if inputs.is_empty() {
            if let Some(skipped) = add_step(host, run_id, agent_id, "", "skipped", None, None)? {
                known.insert(agent_id.clone(), skipped);
                touched.push(agent_id.clone());
            }
            continue;
        }
        let text = handoff_text(string(run, "routine_name"), &inputs);
        let Some(step) = add_step(host, run_id, agent_id, &text, "running", None, None)? else { continue };
        touched.push(agent_id.clone());
        send_step(host, run, &step).await?;
        let sent = steps(host, run_id)?.into_iter().find(|candidate| candidate.id == step.id).unwrap_or(step);
        known.insert(agent_id.clone(), sent);
    }
    Ok(touched)
}

/// `sweepWindow(swept, at)`: since when the sweep reads, and the time of the last full sweep.
fn window(swept: Option<Mark>, at: i64) -> (i64, i64) {
    match swept {
        Some(swept) if at >= swept.at && at - swept.full_at < FULL_SWEEP_INTERVAL_MS => {
            (swept.at - SWEEP_OVERLAP_MS, swept.full_at)
        }
        _ => (at - SWEEP_WINDOW_MS, at),
    }
}

async fn sweep_once(host: &Arc<AgentHost>) -> AgentResult<()> {
    if query(host, "fInUse", json!([]))?["used"].as_i64() != Some(1) {
        return Ok(());
    }
    let at = now_millis();
    let (since, full_at) = window(host.routine_flows().lock().swept, at);
    let since = iso_from_millis(since);
    let mut touched = BTreeSet::new();
    let mut run_ids = BTreeSet::new();
    for run in rows(host, "fEndedRuns", json!([since]))? {
        if !links_of_run(host, &run)?.is_empty() && record_owner_step(host, &run)? {
            touched.insert(string(&run, "agent_id").to_owned());
            run_ids.insert(string(&run, "run_id").to_owned());
        }
    }
    for step in rows(host, "fRunningSteps", json!([]))?.iter().map(Step::from_row) {
        let moved = match &step.delivery_id {
            Some(delivery_id) => settle_from_delivery(host, &step, delivery_id)?,
            None => match run_row(host, &step.run_id)? {
                Some(run) => {
                    send_step(host, &run, &step).await?;
                    true
                }
                None => false,
            },
        };
        if moved {
            touched.insert(step.agent_id);
            run_ids.insert(step.run_id);
        }
    }
    run_ids.extend(rows(host, "fPendingHandoff", json!([since]))?.iter().map(|row| string(row, "run_id").to_owned()));
    for run_id in run_ids {
        let Some(run) = run_row(host, &run_id)? else { continue };
        touched.extend(advance(host, &run).await?);
        if !touched.is_empty() {
            touched.extend(agents_of_routine(host, string(&run, "routine_id"))?);
        }
    }
    host.routine_flows().lock().swept = Some(Mark { at, full_at });
    changed(host, &touched.into_iter().collect::<Vec<_>>());
    Ok(())
}

/// `sweep()`: one at a time; an ask during a sweep makes one more pass. Runs on the agent thread.
pub async fn sweep(host: Arc<AgentHost>) {
    {
        let mut passes = host.routine_flows().lock();
        if passes.sweeping {
            passes.again = true;
            return;
        }
        passes.sweeping = true;
    }
    let sweeping = Sweeping(Arc::clone(&host));
    loop {
        host.routine_flows().lock().again = false;
        if let Err(error) = sweep_once(&host).await {
            tracing::warn!(error = %error.message, "A routine flow sweep failed.");
        }
        if !host.routine_flows().lock().again {
            break;
        }
    }
    drop(sweeping);
}

/// `notice(event)` (`routineFlowNoticeEvent`).
fn observe(host: &Arc<AgentHost>, event: &Value) {
    if matches!(event["type"].as_str(), Some("turn-completed" | "queue-changed" | "routines-changed")) {
        host.spawn(sweep);
    }
}

pub fn install(host: &Arc<AgentHost>) {
    host.observe_events_after(observe);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sweep_reads_a_week_at_first_and_each_half_hour_and_else_the_last_minutes() {
        let at = 1_800_000_000_000;
        assert_eq!(window(None, at), (at - SWEEP_WINDOW_MS, at));
        let mark = Mark { at, full_at: at - 60_000 };
        assert_eq!(window(Some(mark), at + 1_000), (at - SWEEP_OVERLAP_MS, at - 60_000));
        assert_eq!(window(Some(mark), at - 1), (at - 1 - SWEEP_WINDOW_MS, at - 1));
        let late = at - 60_000 + FULL_SWEEP_INTERVAL_MS;
        assert_eq!(window(Some(mark), late), (late - SWEEP_WINDOW_MS, late));
    }

    #[test]
    fn the_work_names_each_answer_and_each_instruction_once() {
        let inputs = [
            Input { from: "Ada".into(), answer: "Three bugs.", instruction: " Fix them. " },
            Input { from: "Ben".into(), answer: "", instruction: "Fix them." },
        ];
        assert_eq!(
            handoff_text("Bug hunt", &inputs),
            "The routine \"Bug hunt\" continues with you.\n\nAda answered:\n\nThree bugs.\n\n---\n\nBen answered:\n\n(no answer text)\n\nFix them."
        );
        assert!(handoff_text("Bug hunt", &[Input { from: "Ada".into(), answer: "x", instruction: "" }])
            .ends_with("\n\nDo your part of the routine with this."));
    }
}
