//! The routine runs in the agent host: what `RoutineScheduler` of `src/backend/agent/routine-scheduler.ts` does with a
//! due run after the timer made it (`enqueueRun`), when its delivery changes (`reconcileDelivery`), at the start
//! (`pauseForAgentsHiddenBeforeWork`, `skipMissed`, `resumePendingRuns`), and the state that the timer reads
//! (`excludedAgents`, `usageLimited`, `#hasLiveRun`).
//!
//! The timer and the due check are in the core (`codebot_core::routine_scheduler`); it sends a thin run (`id`,
//! `agentId`, `routineId`) and this module reads the whole run from the database, as the TypeScript scheduler holds it.
//!
//! A run that is set to run in its own thread uses [`crate::threads::tasks::routine_thread`], as in TypeScript.
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::mailbox::sync::RoutineHooks;
use crate::mailbox::{EnqueueInput, Io};
use codebot_db::routines::{INPUT_ERROR, RoutineStore};
use codebot_runtime::conversation_runtime::Target;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::{Arc, Weak};

const ROUTINE_GONE: &str = "This routine no longer exists.";

pub(crate) fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// The store marks a wrong input with [`INPUT_ERROR`]. The mark is not for a person.
pub(crate) fn failed(error: impl ToString) -> AgentError {
    let message = error.to_string();
    AgentError::new(message.strip_prefix(INPUT_ERROR).unwrap_or(&message))
}

/// Runs `work` on the agent routine tables.
pub(crate) fn routines<T>(host: &AgentHost, work: impl FnOnce(&RoutineStore<'_>) -> codebot_db::schema::Result<T>) -> AgentResult<T> {
    host.with_db(|db| RoutineStore::new(db, "agent").and_then(|store| work(&store)))?.map_err(failed)
}

/// `idempotencyKey` of `enqueueRun`.
fn idempotency_key(run: &Value) -> String {
    match run.get("triggerId").and_then(Value::as_str).filter(|trigger| !trigger.is_empty()) {
        Some(trigger) => format!("routine:{trigger}:{}", text(run, "scheduledFor")),
        None => format!("routine:manual:{}", text(run, "id")),
    }
}

/// `routines.stateChanged(agentId)`.
pub fn state_changed(host: &Arc<AgentHost>, agent_id: &str) {
    host.emit(json!({ "type": "routines-changed", "agentId": agent_id }));
}

/// `usageLimited(agentId)` of the scheduler's hooks.
fn usage_limited(host: &Arc<AgentHost>, agent_id: &str) -> bool {
    !host.usage_limits().may_drain(agent_id) && crate::providers::failover::waits_for_limit(host, agent_id)
}

pub(crate) fn delivery_status(host: &Arc<AgentHost>, delivery_id: &str) -> Option<String> {
    let context = host.mailbox().with(|mailbox| mailbox.get_delivery(delivery_id)).ok().flatten()?;
    context.get("delivery")?.get("status")?.as_str().map(str::to_owned)
}

pub(crate) fn ensure_snapshot(host: &Arc<AgentHost>, agent_id: &str, thread_id: Option<&str>) -> AgentResult<Value> {
    host.conversation().with(host, |runtime| runtime.ensure_snapshot(agent_id, thread_id)).and_then(|snapshot| snapshot).map_err(failed)
}

pub(crate) fn put_back(host: &Arc<AgentHost>, agent_id: &str, snapshot: &Value) -> AgentResult<()> {
    let copy = snapshot.clone();
    host.conversation()
        .with(host, |runtime| runtime.edit_snapshot(&Target::Agent(agent_id.to_string()), |live| *live = copy))
        .map(|_| ())
        .map_err(failed)
}

/// `#conversation.withConversationTransaction` + `appendConversationMessage`: a system message in the agent's chat (or in a
/// side thread) with its event.
pub(crate) fn append_event(
    host: &Arc<AgentHost>,
    agent_id: &str,
    side_thread: Option<&str>,
    message: Value,
    event_type: &str,
    detail: Value,
) -> AgentResult<()> {
    host.conversation()
        .with(host, |runtime| -> Result<(), String> {
            let mut transaction = runtime.begin_transaction(agent_id, side_thread)?;
            let mut messages = transaction.snapshot.get("messages").and_then(Value::as_array).cloned().unwrap_or_default();
            messages.push(message.clone());
            transaction.snapshot["messages"] = Value::Array(codebot_runtime::conversation_order::sort_conversation_messages(&messages));
            let input = json!({
                "agentId": agent_id,
                "threadId": transaction.thread_id,
                "activeTurnId": transaction.snapshot.get("activeTurnId").cloned().unwrap_or(Value::Null),
                "message": message,
                "eventType": event_type,
                "detail": detail,
                "commandId": format!("conversation:{event_type}:{}", crate::files::random_uuid()),
                "activityId": crate::files::random_uuid(),
                "now": codebot_db::schema::now_iso(),
            });
            let written = host
                .with_db(|db| codebot_db::conversation_writer::append_conversation_message(db, &input))
                .map_err(|error| error.message)
                .and_then(|written| written.map_err(|error| error.to_string()));
            match written {
                Ok(revision) => {
                    transaction.snapshot["revision"] = json!(revision);
                    runtime.end_transaction(transaction, true)
                }
                Err(error) => {
                    runtime.end_transaction(transaction, false)?;
                    Err(error)
                }
            }
        })
        .and_then(|appended| appended)
        .map_err(failed)
}

/// `#transitionRunWithConversation(run, status, error)`: the run row changes and the chat gets the event item.
pub fn transition_run(host: &Arc<AgentHost>, run: &Value, status: &str, error: Option<&str>) -> AgentResult<Value> {
    let same_error = run.get("error").and_then(Value::as_str) == error;
    if text(run, "status") == status && same_error {
        return Ok(run.clone());
    }
    let agent_id = text(run, "ownerId").to_owned();
    let (run_id, routine_id) = (text(run, "id").to_owned(), text(run, "routineId").to_owned());
    let item_type = codebot_runtime::routine_scheduler::run_event_item_type(status, &routine_id, &run_id).map_err(failed)?;
    let (now, suffix) = (codebot_db::schema::now_iso(), crate::files::random_uuid());
    let updated = routines(host, |store| store.update_run_status(&run_id, status, error, &suffix, &now))?;
    let message = json!({
        "id": crate::files::random_uuid(),
        "author": "system",
        "source": "system",
        "text": text(run, "routineName"),
        "createdAt": updated.get("updatedAt").cloned().unwrap_or(Value::Null),
        "status": "completed",
        "itemType": item_type,
    });
    let event_type = format!("routine.run-{status}");
    let detail = json!({ "routineId": routine_id, "runId": run_id, "status": status });
    append_event(host, &agent_id, None, message, &event_type, detail)?;
    Ok(updated)
}

/// `enqueueRun(run)`: puts the due run in the agent's mailbox. `event` is what the core scheduler sends (`id`, `agentId`,
/// `routineId`); the run itself is read again. An error marks the run failed (the TypeScript `tapError`).
pub async fn enqueue_run(host: &Arc<AgentHost>, event: &Value) -> AgentResult<()> {
    enqueue_run_waiting(host, event, None).await
}

/// `enqueueRun(run, waitId)`: `wait_id` is the open wait that a manual run (a script) answers.
pub async fn enqueue_run_waiting(host: &Arc<AgentHost>, event: &Value, wait_id: Option<&str>) -> AgentResult<()> {
    let run_id = text(event, "id").to_owned();
    let Some(run) = routines(host, |store| store.run_by_id(&run_id))? else { return Err(failed("The routine run no longer exists.")) };
    let (agent_id, routine_id) = (text(&run, "ownerId").to_owned(), text(&run, "routineId").to_owned());
    let record = routines(host, |store| store.get_record(&agent_id, &routine_id))?;
    if record.as_ref().is_some_and(|record| text(record, "limitPolicy") == "skip") && usage_limited(host, &agent_id) {
        transition_run(host, &run, "cancelled", None)?;
        state_changed(host, &agent_id);
        return Ok(());
    }
    match deliver(host, &run, record.as_ref(), wait_id).await {
        Ok(()) => Ok(()),
        Err(error) => {
            if routines(host, |store| store.get_record(&agent_id, &routine_id)).ok().flatten().is_some() {
                let _ = transition_run(host, &run, "failed", Some(&error.message));
            }
            state_changed(host, &agent_id);
            Err(error)
        }
    }
}

fn askers(host: &AgentHost, run: &Value) -> AgentResult<Vec<String>> {
    routines(host, |store| store.askers(text(run, "routineId")))
}

async fn deliver(host: &Arc<AgentHost>, run: &Value, record: Option<&Value>, wait_id: Option<&str>) -> AgentResult<()> {
    let agent_id = text(run, "ownerId").to_owned();
    let routine_id = text(run, "routineId").to_owned();
    let agent = host.store()?.existing(&agent_id)?;
    let thread_id = agent.get("threadId").and_then(Value::as_str).filter(|thread| !thread.is_empty()).map(str::to_owned);
    let wait_thread = match wait_id {
        Some(wait) => match crate::waits::side_thread_of_wait(host, &agent_id, wait)? {
            Some(task) => crate::threads::tasks::wait_thread(host, &agent_id, &task)?,
            None => None,
        },
        None => None,
    };
    let task_id = if let Some(thread) = wait_thread {
        Some(thread.task_id)
    } else if record.is_some_and(|record| text(record, "runIn") == "thread") {
        crate::threads::tasks::routine_thread(host, &agent_id, &routine_id, text(run, "routineName"))?.map(|task| task.task_id)
    } else {
        None
    };
    let mut payload = json!({
        "sender": {
            "kind": "routine",
            "routineId": routine_id,
            "runId": text(run, "id"),
            "routineName": text(run, "routineName"),
            "scheduledFor": text(run, "scheduledFor"),
        },
        "recipientAgentIds": [agent_id],
        "text": text(run, "instruction"),
        "draftIds": [],
        "replyToMessageId": null,
        "requesterIds": askers(host, run)?,
        "idempotencyKey": idempotency_key(run),
    });
    if let Some(task) = &task_id {
        payload["taskId"] = json!(task);
    }
    let receipt = host.mailbox().enqueue(EnqueueInput::from_value(&payload), Io::Spawn).await?;
    let delivery_id = receipt
        .pointer("/deliveries/0/id")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| failed("Unable to create the routine delivery."))?;
    let run_id = text(run, "id").to_owned();
    let still_active = routines(host, |store| store.active_runs(&agent_id, &routine_id))?.iter().any(|entry| text(entry, "id") == run_id);
    let cancel_queued = |host: &Arc<AgentHost>| {
        if delivery_status(host, &delivery_id).as_deref() == Some("queued") {
            let _ = crate::mailbox::queue_controls::cancel(host, &agent_id, &delivery_id);
        }
    };
    if !still_active {
        cancel_queued(host);
        crate::mailbox::sync::emit_queue(host, &agent_id);
        return Ok(());
    }
    let (now, suffix) = (codebot_db::schema::now_iso(), crate::files::random_uuid());
    if let Err(error) = routines(host, |store| store.attach_handle(&run_id, &delivery_id, &suffix, &now)) {
        cancel_queued(host);
        if routines(host, |store| store.get_record(&agent_id, &routine_id))?.is_none() {
            return Err(failed(ROUTINE_GONE));
        }
        return Err(error);
    }
    // Open waits that this run answers (`wakeForRun`): each continues in the chat of its request.
    let in_request_chats = crate::waits::wake_for_run(host, &agent_id, &routine_id, &delivery_id, wait_id, task_id.as_deref()).unwrap_or_else(|error| {
        tracing::warn!(%agent_id, error = %error.message, "The open waits of a routine run were not continued.");
        Default::default()
    });
    for (request_task, wait_ids) in &in_request_chats {
        wake_in_request_chat(host, run, &agent_id, thread_id.as_deref(), request_task.as_deref(), wait_ids, &delivery_id).await;
    }
    if task_id.is_none() {
        let detail = json!({ "routineId": routine_id, "runId": run_id });
        show_queued(host, &agent_id, thread_id.as_deref(), Some("routine.run-queued"), Some(detail));
    }
    crate::mailbox::sync::emit_queue(host, &agent_id);
    host.schedule_drain(&agent_id);
    Ok(())
}

fn show_queued(host: &Arc<AgentHost>, agent_id: &str, thread_id: Option<&str>, event_type: Option<&str>, detail: Option<Value>) {
    let show = || -> AgentResult<()> {
        let mut snapshot = ensure_snapshot(host, agent_id, thread_id)?;
        crate::mailbox::sync::sync_mailbox_messages(host, &mut snapshot);
        put_back(host, agent_id, &snapshot)?;
        host.conversation()
            .with(host, |runtime| runtime.emit_conversation(&Target::Agent(agent_id.to_owned()), event_type, detail))
            .and_then(|emitted| emitted)
            .map_err(failed)
    };
    if let Err(error) = show() {
        tracing::warn!(agent_id, error = %error.message, "A queued routine message is not in the chat yet.");
    }
}

pub async fn enqueue_handoff(host: &Arc<AgentHost>, input: &Value) -> AgentResult<String> {
    let agent_id = text(input, "agentId").to_owned();
    let known = host.store()?.list().into_iter().any(|agent| agent.get("id").and_then(Value::as_str) == Some(agent_id.as_str()));
    if !known {
        return Err(AgentError::new(crate::texts::text_with("error.agent.unknown", &[("id", agent_id.as_str().into())])));
    }
    let agent = host.store()?.existing(&agent_id)?;
    let thread_id = agent.get("threadId").and_then(Value::as_str).filter(|thread| !thread.is_empty()).map(str::to_owned);
    let run = input.get("run").cloned().unwrap_or(Value::Null);
    let payload = json!({
        "sender": {
            "kind": "routine",
            "routineId": text(&run, "routineId"),
            "runId": text(&run, "id"),
            "routineName": text(&run, "routineName"),
            "scheduledFor": text(&run, "scheduledFor"),
        },
        "recipientAgentIds": [agent_id],
        "text": text(input, "text"),
        "draftIds": [],
        "sourcePaths": input.get("sourcePaths").filter(|paths| paths.is_array()).cloned().unwrap_or_else(|| json!([])),
        "replyToMessageId": null,
        "requesterIds": askers(host, &run)?,
        "idempotencyKey": text(input, "idempotencyKey"),
    });
    let receipt = host.mailbox().enqueue(EnqueueInput::from_value(&payload), Io::Spawn).await?;
    let delivery_id = receipt
        .pointer("/deliveries/0/id")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| failed("Unable to create the routine handoff delivery."))?;
    show_queued(host, &agent_id, thread_id.as_deref(), None, None);
    if let Err(error) = crate::lifecycle::emit_agents_changed(host) {
        tracing::warn!(%agent_id, error = %error.message, "The list of agents was not sent again.");
    }
    crate::mailbox::sync::emit_queue(host, &agent_id);
    host.schedule_drain(&agent_id);
    Ok(delivery_id)
}

/// `#wakeInRequestChat`: never fails; a wake that fails keeps the waits in the run's own delivery.
async fn wake_in_request_chat(
    host: &Arc<AgentHost>,
    run: &Value,
    agent_id: &str,
    thread_id: Option<&str>,
    task_id: Option<&str>,
    wait_ids: &[String],
    run_delivery_id: &str,
) {
    let woken_in = async {
        if let Some(task) = task_id
            && crate::threads::tasks::wait_thread(host, agent_id, task)?.is_none()
        {
            return Ok::<String, AgentError>(run_delivery_id.to_owned());
        }
        let mut payload = json!({
            "sender": {
                "kind": "routine",
                "routineId": text(run, "routineId"),
                "runId": text(run, "id"),
                "routineName": text(run, "routineName"),
                "scheduledFor": text(run, "scheduledFor"),
            },
            "recipientAgentIds": [agent_id],
            "text": text(run, "instruction"),
            "draftIds": [],
            "replyToMessageId": null,
            "requesterIds": askers(host, run)?,
            "idempotencyKey": codebot_runtime::routine_scheduler::wait_wake_key(run_delivery_id, task_id),
        });
        if let Some(task) = task_id {
            payload["taskId"] = json!(task);
        }
        let receipt = host.mailbox().enqueue(EnqueueInput::from_value(&payload), Io::Spawn).await?;
        Ok(receipt.pointer("/deliveries/0/id").and_then(Value::as_str).map_or_else(|| run_delivery_id.to_owned(), str::to_owned))
    }
    .await
    .unwrap_or_else(|error| {
        tracing::warn!(agent_id, error = %error.message, "Could not continue open waits in the chat of their request.");
        run_delivery_id.to_owned()
    });
    let finish = || -> AgentResult<()> {
        crate::waits::mark_woken(host, agent_id, wait_ids, &woken_in)?;
        if woken_in == run_delivery_id {
            return Ok(());
        }
        if task_id.is_none() {
            let mut snapshot = ensure_snapshot(host, agent_id, thread_id)?;
            crate::mailbox::sync::sync_mailbox_messages(host, &mut snapshot);
            put_back(host, agent_id, &snapshot)?;
            host.conversation().with(host, |runtime| runtime.emit_conversation(&Target::Agent(agent_id.to_owned()), None, None)).and_then(|emitted| emitted).map_err(failed)?;
        }
        crate::mailbox::sync::emit_queue(host, agent_id);
        host.schedule_drain(agent_id);
        Ok(())
    };
    if let Err(error) = finish() {
        tracing::warn!(agent_id, error = %error.message, "Could not continue open waits in the chat of their request.");
    }
}

/// `routineStatusForDelivery(delivery)` and `reconcileDelivery(delivery)`: true when the run row changed.
pub fn reconcile_delivery(host: &Arc<AgentHost>, delivery: &Value) -> bool {
    if delivery.pointer("/sender/kind").and_then(Value::as_str) != Some("routine") {
        return false;
    }
    let delivery_id = text(delivery, "id").to_owned();
    let Ok(Some(run)) = routines(host, |store| store.run_for_handle(&delivery_id)) else { return false };
    if text(&run, "status") == "cancelled" {
        return false;
    }
    let (delivery_status, delivery_error) = (text(delivery, "status"), delivery.get("error").and_then(Value::as_str));
    let Some(status) = codebot_runtime::routine_ops::routine_status_for_delivery(delivery_status, delivery_error) else { return false };
    if text(&run, "status") == "needs-attention" && matches!(delivery_status, "starting" | "running") {
        return false;
    }
    let error = if status == "failed" {
        codebot_runtime::routine_ops::failed_run_reason(delivery_error, &run)
    } else {
        delivery_error.map(str::to_owned)
    };
    if text(&run, "status") == status && run.get("error").and_then(Value::as_str) == error.as_deref() {
        return false;
    }
    let done = if status == "queued" {
        let (now, suffix) = (codebot_db::schema::now_iso(), crate::files::random_uuid());
        routines(host, |store| store.update_run_status(text(&run, "id"), status, error.as_deref(), &suffix, &now)).map(|_| ())
    } else {
        transition_run(host, &run, status, error.as_deref()).map(|_| ())
    };
    if let Err(error) = done {
        tracing::warn!(error = %error.message, "A routine run did not follow its delivery.");
        return false;
    }
    true
}

/// The hooks that the mailbox sync calls (`routines.reconcileDelivery`, `routines.stateChanged`).
struct Hooks(Weak<AgentHost>);

impl RoutineHooks for Hooks {
    fn reconcile_delivery(&self, delivery: &Value) -> bool {
        self.0.upgrade().is_some_and(|host| reconcile_delivery(&host, delivery))
    }

    fn state_changed(&self, agent_id: &str) {
        if let Some(host) = self.0.upgrade() {
            state_changed(&host, agent_id);
        }
    }
}

/// Installs the routine hooks of the mailbox sync (once, when the host starts).
pub fn install(host: &Arc<AgentHost>) {
    host.mailbox().sync_state().set_routines(Arc::new(Hooks(Arc::downgrade(host))));
}

/// The hold window that an update restart left (`takeRoutineHold`): `(since, until)`. The file is removed.
fn take_hold(host: &AgentHost) -> Option<(String, String)> {
    let path = host.user_data().join("routine-hold.json");
    let content = std::fs::read_to_string(&path).ok()?;
    if let Err(error) = std::fs::remove_file(&path) {
        tracing::warn!(%error, "The routine hold could not be removed.");
    }
    let parsed: Value = serde_json::from_str(&content).ok()?;
    if parsed.get("version").and_then(Value::as_i64) != Some(1) {
        return None;
    }
    let (since, until) = (text(&parsed, "since"), text(&parsed, "until"));
    let valid = |at: &str| codebot_workflows::schedule::parse_js_date(at).is_some();
    (valid(since) && valid(until)).then(|| (since.to_owned(), until.to_owned()))
}

/// `recover agent state` of `initialize`: `pauseForAgentsHiddenBeforeWork()` and `skipMissed(now, held)`.
pub fn recover(host: &Arc<AgentHost>) -> AgentResult<()> {
    let hidden: Vec<String> = host
        .store()?
        .list()
        .iter()
        .filter(|agent| agent.get("hiddenAt").is_some_and(|hidden| !hidden.is_null()))
        .map(|agent| crate::store::agent::id(agent).to_owned())
        .collect();
    let now = codebot_db::schema::now_iso();
    let paused = routines(host, |store| store.pause_hidden_agents(&hidden, &now))?;
    if !paused.is_empty() {
        tracing::info!(count = paused.len(), "Routines of agents hidden by an earlier version were turned off.");
    }
    let held = take_hold(host);
    let run_ids: Vec<String> = (0..4096).map(|_| crate::files::random_uuid()).collect();
    // The hold file is read once: the channel routines settle with the same window.
    if let Err(error) = crate::channel_routines::recover(host, held.as_ref()) {
        tracing::error!(error = %error.message, "The overdue channel routines could not be settled at the start.");
    }
    routines(host, |store| store.skip_missed(&now, held.as_ref().map(|(since, until)| (since.as_str(), until.as_str())), &run_ids))
}

/// `resumePendingRuns()`: every run that has no delivery yet is put in its mailbox; a failure is reported per run.
pub async fn resume_pending_runs(host: &Arc<AgentHost>) -> AgentResult<()> {
    for run in routines(host, |store| store.pending_runs())? {
        let event = json!({ "id": text(&run, "id") });
        if let Err(error) = enqueue_run(host, &event).await {
            tracing::warn!(error = %error.message, "A pending routine run could not be queued again.");
            host.emit_error("routine_delivery_recovery_failed", &crate::host::ReportedError::error(&error.message, None), Some(text(&run, "ownerId")), None, None);
        }
    }
    Ok(())
}

/// What the timer reads from the agent side (`workflows:scheduler.state`): `excludedAgents`, `usageLimitedAgents` and
/// `liveRuns` (a run whose delivery is queued, starting or running: `#hasLiveRun`).
pub fn scheduler_state(host: &Arc<AgentHost>) -> AgentResult<Value> {
    let owners = routines(host, |store| store.owners_with_open_runs())?;
    let mut live = Vec::new();
    for owner in &owners {
        for run in routines(host, |store| store.open_runs(owner))? {
            let live_delivery = text_opt(&run, "handleId")
                .and_then(|delivery| delivery_status(host, &delivery))
                .is_some_and(|status| matches!(status.as_str(), "queued" | "starting" | "running"));
            if live_delivery && run.get("status").and_then(Value::as_str).is_some() {
                live.push(json!({ "agentId": owner, "routineId": text(&run, "routineId") }));
            }
        }
    }
    let agents: HashSet<String> = host.store()?.list().iter().map(|agent| crate::store::agent::id(agent).to_owned()).collect();
    let limited: Vec<&String> = agents.iter().filter(|agent| usage_limited(host, agent)).collect();
    // `excludedAgents`: the copies that a duplication still makes and the agents that a removal deletes.
    let lifecycle = host.lifecycle();
    let mut excluded: Vec<String> = lifecycle.pending_agents();
    excluded.extend(lifecycle.deleting());
    excluded.sort();
    excluded.dedup();
    let mut state = json!({ "excludedAgents": excluded, "usageLimitedAgents": limited, "liveRuns": live });
    // The channel routines read their own keys of the same push.
    if let (Some(state), Ok(Value::Object(channels))) = (state.as_object_mut(), crate::channel_routines::scheduler_state(host)) {
        state.extend(channels);
    }
    Ok(state)
}

fn text_opt(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).filter(|text| !text.is_empty()).map(str::to_owned)
}

// ---------- the ports that the engines ask for a routine delivery (`RoutineScheduler` as the drain's hooks) ----------

const WORKFLOW_RUN_SOURCES: [&str; 7] = ["manual", "schedule", "webhook", "github", "discord", "telegram", "slack"];
const SKIPPED_WHILE_CLOSED: &str = "Skipped: CodeBot was closed at the scheduled time.";
/// `LONG_PROMPT_CACHE_MS`.
const LONG_PROMPT_CACHE_MS: i64 = 60 * 60_000;

/// The run as the TypeScript `RoutineRun` has it (`agentId`, `deliveryId`), from the stored one (`ownerId`, `handleId`).
pub(crate) fn ts_run(run: &Value) -> Value {
    let mut out = run.clone();
    if let Some(map) = out.as_object_mut() {
        if let Some(owner) = map.remove("ownerId") {
            map.insert("agentId".into(), owner);
        }
        let handle = map.remove("handleId").unwrap_or(Value::Null);
        map.insert("deliveryId".into(), handle);
    }
    out
}

fn delivery_of(host: &Arc<AgentHost>, delivery_id: &str) -> Option<Value> {
    let context = host.mailbox().with(|mailbox| mailbox.get_delivery(delivery_id)).ok().flatten()?;
    context.get("delivery").cloned()
}

/// `runForDelivery(deliveryId)`: the stored run.
pub(crate) fn run_for_delivery(host: &Arc<AgentHost>, delivery_id: &str) -> AgentResult<Option<Value>> {
    routines(host, |store| store.run_for_handle(delivery_id))
}

/// `linkedRunForDelivery(deliveryId)`: the run of a routine delivery that went to another agent.
fn linked_run_for_delivery(host: &Arc<AgentHost>, delivery_id: &str) -> AgentResult<Option<Value>> {
    let Some(delivery) = delivery_of(host, delivery_id) else { return Ok(None) };
    if delivery.pointer("/sender/kind").and_then(Value::as_str) != Some("routine") {
        return Ok(None);
    }
    let sender_run = text(&delivery["sender"], "runId").to_owned();
    let run = routines(host, |store| store.run_by_id(&sender_run))?;
    Ok(run.filter(|run| text(run, "ownerId") != text(&delivery, "recipientAgentId")))
}

/// `timezoneForDelivery(deliveryId)`.
fn timezone_for_delivery(host: &Arc<AgentHost>, delivery_id: &str) -> AgentResult<String> {
    let zone_of = |record: Option<Value>| record.as_ref().map(|record| text(record, "timezone").to_owned()).filter(|zone| !zone.is_empty());
    if let Some(run) = run_for_delivery(host, delivery_id)? {
        let record = routines(host, |store| store.get_record(text(&run, "ownerId"), text(&run, "routineId")))?;
        return Ok(zone_of(record).unwrap_or_else(|| host.tools().timezone()));
    }
    if let Some(delivery) = delivery_of(host, delivery_id)
        && delivery.pointer("/sender/kind").and_then(Value::as_str) == Some("routine")
    {
        let routine_id = text(&delivery["sender"], "routineId").to_owned();
        for agent in host.store()?.list() {
            let agent_id = crate::store::agent::id(&agent).to_owned();
            if let Some(record) = routines(host, |store| store.get_record(&agent_id, &routine_id))? {
                return Ok(zone_of(Some(record)).unwrap_or_else(|| host.tools().timezone()));
            }
        }
    }
    Ok(host.tools().timezone())
}

/// `continuesWait(deliveryId)`.
fn continues_wait(host: &Arc<AgentHost>, delivery_id: &str) -> AgentResult<bool> {
    let Some(delivery) = delivery_of(host, delivery_id) else { return Ok(false) };
    if delivery.pointer("/sender/kind").and_then(Value::as_str) != Some("routine") {
        return Ok(false);
    }
    let sender_run = text(&delivery["sender"], "runId").to_owned();
    let Some(run) = routines(host, |store| store.run_by_id(&sender_run))? else { return Ok(false) };
    let run_delivery = text_opt(&run, "handleId");
    if text(&run, "ownerId") != text(&delivery, "recipientAgentId") || run_delivery.is_none() || run_delivery.as_deref() == Some(delivery_id) {
        return Ok(false);
    }
    if host.mailbox().with(|mailbox| mailbox.task_id_for_delivery(delivery_id)).is_some() {
        return Ok(true);
    }
    let key = codebot_runtime::routine_scheduler::wait_wake_key(run_delivery.as_deref().unwrap_or_default(), None);
    let found = host.mailbox().with(|mailbox| mailbox.delivery_for_key(&key))?;
    Ok(found.and_then(|context| context.pointer("/delivery/id").and_then(Value::as_str).map(str::to_owned)).as_deref() == Some(delivery_id))
}

/// `skippedBefore(run)`: `{ count, complete, reasons }` of the occurrences that were skipped just before a scheduled run.
fn skipped_before(host: &Arc<AgentHost>, run: &Value) -> AgentResult<Value> {
    if text(run, "kind") != "scheduled" || run.get("source").is_some_and(|source| !source.is_null()) {
        return Ok(Value::Null);
    }
    let (owner, routine, id, created) = (
        text(run, "agentId").to_owned(),
        text(run, "routineId").to_owned(),
        text(run, "id").to_owned(),
        text(run, "createdAt").to_owned(),
    );
    let skipped = routines(host, |store| store.skipped_before(&owner, &routine, &id, &created))?;
    let rows = skipped["rows"].as_array().cloned().unwrap_or_default();
    if rows.is_empty() {
        return Ok(Value::Null);
    }
    let count: i64 = rows.iter().map(|row| row["count"].as_i64().unwrap_or(0)).sum();
    let redactor = host.parts().redactor().clone();
    let mut reasons: Vec<String> = Vec::new();
    for row in &rows {
        let reason = match row.get("error").and_then(Value::as_str).filter(|error| !error.is_empty()) {
            Some(error) => redactor.redact_text(error),
            None => SKIPPED_WHILE_CLOSED.to_owned(),
        };
        if !reasons.contains(&reason) {
            reasons.push(reason);
        }
    }
    Ok(json!({ "count": count, "complete": skipped["complete"], "reasons": reasons }))
}

/// `runsTooFarApartForLongCache(agentId)`.
fn runs_too_far_apart(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<bool> {
    let now = codebot_workflows::timer::system_clock();
    let list = routines(host, |store| store.list(agent_id))?;
    Ok(!list.iter().any(|routine| {
        routine.get("active").and_then(Value::as_bool).unwrap_or(false)
            && codebot_workflows::schedule::parse_js_date(text(&routine["trigger"], "nextRunAt")).is_some_and(|due| due - now <= LONG_PROMPT_CACHE_MS)
    }))
}

fn workflow_run_source(host: &Arc<AgentHost>, delivery_id: &str) -> AgentResult<Option<String>> {
    let Some(delivery) = delivery_of(host, delivery_id) else { return Ok(None) };
    if delivery.pointer("/sender/kind").and_then(Value::as_str) != Some("routine") {
        return Ok(None);
    }
    let read = |op: &str| {
        let input = json!({ "op": op, "args": [delivery["sender"]["runId"]] });
        host.with_db(|db| codebot_db::workflow_runs::call(db, "q", &input))?.map_err(failed)
    };
    let run = read("handoffRun")?;
    if run.is_object() {
        return Ok(text_opt(&run, "source").filter(|source| WORKFLOW_RUN_SOURCES.contains(&source.as_str())));
    }
    Ok(read("handoffSolo")?.is_object().then(|| "manual".to_owned()))
}

/// `quietRunForDelivery(deliveryId)`.
fn quiet_run_for_delivery(host: &Arc<AgentHost>, delivery_id: &str) -> AgentResult<bool> {
    let run = match run_for_delivery(host, delivery_id)? {
        Some(run) => Some(run),
        None => linked_run_for_delivery(host, delivery_id)?,
    };
    match run {
        Some(run) => Ok(codebot_runtime::quiet_runs::quiet_routine_run(run.get("kind").and_then(Value::as_str), run.get("source").and_then(Value::as_str))),
        None => Ok(workflow_run_source(host, delivery_id)?.is_some()),
    }
}

/// `retriesAfterRestart(deliveryId)`: a missed run that the next start puts in the mailbox again.
fn retries_after_restart(host: &Arc<AgentHost>, delivery_id: &str) -> AgentResult<bool> {
    let Some(run) = run_for_delivery(host, delivery_id)? else { return Ok(false) };
    if text(&run, "kind") != "scheduled"
        || run.get("source").is_some_and(|source| !source.is_null())
        || !matches!(text(&run, "status"), "queued" | "running" | "needs-attention")
    {
        return Ok(false);
    }
    let (owner, routine_id) = (text(&run, "ownerId").to_owned(), text(&run, "routineId").to_owned());
    let Some(routine) = routines(host, |store| store.get_record(&owner, &routine_id))? else { return Ok(false) };
    let date = |value: &Value, key: &str| codebot_workflows::schedule::parse_js_date(text(value, key));
    let trigger = &routine["trigger"];
    if text(&routine, "missedPolicy") != "run-once"
        || text(trigger, "kind") != "schedule"
        || Some(text(trigger, "id")) != run.get("triggerId").and_then(Value::as_str)
        || date(&routine, "updatedAt") > date(&run, "createdAt")
    {
        return Ok(false);
    }
    if text(&trigger["schedule"], "kind") == "once" {
        return Ok(true);
    }
    if !routine.get("active").and_then(Value::as_bool).unwrap_or(false)
        || date(trigger, "nextRunAt").is_none_or(|due| due <= codebot_workflows::timer::system_clock())
    {
        return Ok(false);
    }
    let later = routines(host, |store| store.list_runs(&owner, &routine_id, 50, true))?
        .iter()
        .any(|other| text(other, "kind") == "scheduled" && text(other, "scheduledFor") > text(&run, "scheduledFor"));
    Ok(!later)
}

/// `routineAnswered(agentId, deliveryId, answer)`: the answer of a routine run goes into the chat as a digest.
async fn routine_answered(host: &Arc<AgentHost>, agent_id: &str, delivery_id: &str, answer: &str) -> AgentResult<()> {
    let Some(agent) = host.store()?.get(agent_id) else { return Ok(()) };
    let Some(run) = run_for_delivery(host, delivery_id)? else { return Ok(()) };
    let thread = crate::threads::tasks::thread_of_routine(host, agent_id, text(&run, "routineId"))?;
    let task_of_delivery = host.mailbox().with(|mailbox| mailbox.task_id_for_delivery(delivery_id));
    let routine_thread = thread.filter(|thread| Some(&thread.task_id) == task_of_delivery.as_ref()).map(|thread| thread.thread_id);
    let params = json!({ "agent": agent, "routineName": text(&run, "routineName"), "answer": answer, "routineThreadId": routine_thread });
    if let Err(error) = crate::engine_routes::thread_calls::request(host, "addRoutineDigest", params).await {
        host.emit_error("routine_digest_failed", &crate::host::ReportedError::error(&error.message, None), Some(agent_id), None, None);
    }
    Ok(())
}

/// Registers the answers of the routine ports (`drain` `routines.*`, `hooks.retriesAfterRestart`, `hooks.quietRoutineDelivery`,
/// `hooks.routineAnswered`).
pub fn register_ports(host: &Arc<AgentHost>) {
    use crate::ports::{Answer, PortResult};
    let ports = host.ports();
    let weak = Arc::downgrade(host);
    let now = |weak: &Weak<AgentHost>, work: fn(&Arc<AgentHost>, &str) -> AgentResult<Value>| {
        let weak = weak.clone();
        move |request: &mut crate::ports::PortRequest<'_>| -> PortResult {
            let host = weak.upgrade().ok_or_else(|| AgentError::text("error.app.notReady").message)?;
            let id = request.arg(0).as_str().unwrap_or_default().to_owned();
            work(&host, &id).map_err(|error| error.message)
        }
    };
    ports.answer("drain", "routines.runForDelivery", now(&weak, |host, id| Ok(run_for_delivery(host, id)?.map_or(Value::Null, |run| ts_run(&run)))));
    ports.answer(
        "drain",
        "routines.linkedRunForDelivery",
        now(&weak, |host, id| Ok(linked_run_for_delivery(host, id)?.map_or(Value::Null, |run| ts_run(&run)))),
    );
    ports.answer("drain", "routines.workflowRunSource", now(&weak, |host, id| Ok(json!(workflow_run_source(host, id)?))));
    ports.answer("drain", "routines.wokenWaits", now(&weak, |host, id| Ok(Value::Array(crate::waits::woken_by(host, id)?))));
    ports.answer("drain", "routines.continuesWait", now(&weak, |host, id| Ok(json!(continues_wait(host, id)?))));
    ports.answer("drain", "routines.timezoneForDelivery", now(&weak, |host, id| Ok(json!(timezone_for_delivery(host, id)?))));
    ports.answer("drain", "routines.runsTooFarApartForLongCache", now(&weak, |host, id| Ok(json!(runs_too_far_apart(host, id)?))));
    let skipped_host = weak.clone();
    ports.answer("drain", "routines.skippedBefore", move |request| {
        let host = skipped_host.upgrade().ok_or_else(|| AgentError::text("error.app.notReady").message)?;
        skipped_before(&host, request.arg(0)).map_err(|error| error.message)
    });
    ports.answer("boot", "hooks.retriesAfterRestart", now(&weak, |host, id| Ok(json!(retries_after_restart(host, id)?))));
    for scope in ["turns", "boot"] {
        ports.answer(scope, "hooks.quietRoutineDelivery", now(&weak, |host, id| Ok(json!(quiet_run_for_delivery(host, id)?))));
    }
    let answered_host = weak;
    ports.answer_async("turns", "hooks.routineAnswered", move |request| {
        let Some(host) = answered_host.upgrade() else { return Answer::Now(Err(AgentError::text("error.app.notReady").message)) };
        let (agent_id, delivery_id, answer) =
            (request.arg(0).as_str().unwrap_or_default().to_owned(), request.arg(1).as_str().unwrap_or_default().to_owned(), request.arg(2).as_str().unwrap_or_default().to_owned());
        Answer::Later(Box::pin(async move {
            routine_answered(&host, &agent_id, &delivery_id, &answer).await.map_err(|error| error.message)?;
            Ok(Value::Null)
        }))
    });
}
