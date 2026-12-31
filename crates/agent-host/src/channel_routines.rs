//! The routines of a channel: `ChannelRoutineScheduler` (`src/backend/channel-routine-scheduler.ts`) and
//! `ChannelRoutineStore` (`channel-routine-store.ts`) on the agent host.
//!
//! A channel routine makes a run, and the run becomes a `request` command of the channel (the routine is the author
//! `routine:<id>`). The channel's tasks then say how the run went ([`reconcile`]). The timer and the due check are the
//! core's (`codebot_core::routine_scheduler`, owner kind `channel`); it sends a thin run and [`enqueue_run`] issues it.
//!
//! The store is `codebot_db::routines::RoutineStore` on the channel tables. A stored run has `ownerId` (the channel)
//! and `handleId` (the request message); the contract names are `channelId` and `requestMessageId` ([`ts_run`]).
use crate::channels::commands::committed;
use crate::channels::store::store;
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::routines::failed;
use crate::routine_crud::{assert_once_ahead, changes_instruction, delivery_to_receive, event_run, limit_policy_for, now_ms, record_to_save, validate_fields, validate_schedule, with_askers, with_owner, AGENT_ROUTINE_LIMIT};
use codebot_db::routines::RoutineStore;
use codebot_workflows::schedule::{self, to_iso};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::Arc;

/// `INPUT_LIMITS.routineRunsPage`.
const RUNS_PAGE: i64 = 100;

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn handle(run: &Value) -> Option<&str> {
    run.get("handleId").and_then(Value::as_str).filter(|id| !id.is_empty())
}

/// Runs `work` on the channel routine tables.
fn routines<T>(host: &AgentHost, work: impl FnOnce(&RoutineStore<'_>) -> codebot_db::schema::Result<T>) -> AgentResult<T> {
    host.with_db(|db| RoutineStore::new(db, "channel").and_then(|routines| work(&routines)))?.map_err(failed)
}

/// `toChannelRoutine`.
fn ts_routine(routine: &Value) -> Value {
    let mut out = routine.clone();
    if let Some(map) = out.as_object_mut()
        && let Some(owner) = map.remove("ownerId")
    {
        map.insert("channelId".into(), owner);
    }
    out
}

/// `toChannelRun`.
fn ts_run(run: &Value) -> Value {
    let mut out = run.clone();
    if let Some(map) = out.as_object_mut() {
        if let Some(owner) = map.remove("ownerId") {
            map.insert("channelId".into(), owner);
        }
        let request = map.remove("handleId").unwrap_or(Value::Null);
        map.insert("requestMessageId".into(), request);
    }
    out
}

/// `#requireChannel(channelId)`.
fn require_channel(host: &AgentHost, channel_id: &str) -> AgentResult<()> {
    if store(host).exists(channel_id)? { Ok(()) } else { Err(AgentError::text("error.backend.channelNotFound")) }
}

fn arm(host: &AgentHost) {
    if let Some(timer) = host.routine_timer() {
        timer.arm();
    }
}

/// `hooks.changed(channelId)`: the event, then the timer reads the next due time again.
pub fn changed(host: &AgentHost, channel_id: &str) {
    if let Some(host) = host.arc() {
        host.emit(json!({ "type": "channel-routines-changed", "channelId": channel_id }));
    }
    arm(host);
}

/// `hooks.usageLimited(channelId)`: the lead agent may not run now.
fn usage_limited(host: &AgentHost, channel_id: &str) -> bool {
    let Ok(channel) = store(host).channel(channel_id) else { return false };
    let lead = text(&channel, "leadAgentId");
    !lead.is_empty() && !host.usage_limits().may_drain(lead)
}

/// `quietRun(requestMessageId)`: the request comes from a run that reports only when it has news (a scheduled,
/// script or webhook run).
pub fn quiet_run(host: &AgentHost, request_message_id: &str) -> bool {
    match routines(host, |store| store.run_for_handle(request_message_id)) {
        Ok(Some(run)) => codebot_runtime::quiet_runs::quiet_routine_run(run.get("kind").and_then(Value::as_str), run.get("source").and_then(Value::as_str)),
        Ok(None) => false,
        Err(error) => {
            tracing::warn!(error = %error.message, "The run of a channel request was not read.");
            false
        }
    }
}

pub fn askers(host: &AgentHost, routine_id: &str) -> AgentResult<Vec<String>> {
    routines(host, |store| store.askers(routine_id))
}

pub fn list(host: &AgentHost, channel_id: &str) -> AgentResult<Vec<Value>> {
    require_channel(host, channel_id)?;
    Ok(routines(host, |store| store.list(channel_id))?.iter().map(ts_routine).collect())
}

fn require_room(host: &AgentHost, channel_id: &str) -> AgentResult<()> {
    if routines(host, |store| store.list_records(channel_id))?.len() >= AGENT_ROUTINE_LIMIT {
        return Err(failed(crate::texts::text_with("error.backend.channelRoutineLimit", &[("limit", crate::texts::Param::Number(AGENT_ROUTINE_LIMIT as f64))])));
    }
    Ok(())
}

pub fn create(host: &AgentHost, input: &Value, options: &Value) -> AgentResult<Value> {
    let channel_id = text(input, "channelId").to_owned();
    require_channel(host, &channel_id)?;
    let (name, instruction, timezone) = (text(input, "name"), text(input, "instruction"), text(input, "timezone"));
    validate_fields(name, instruction)?;
    let now = now_ms();
    let new_schedule = schedule::normalize_schedule(&input["schedule"], now);
    validate_schedule(&new_schedule, timezone, None)?;
    require_room(host, &channel_id)?;
    let active = input.get("active").and_then(Value::as_bool).unwrap_or(false);
    if active {
        assert_once_ahead(&new_schedule, timezone, now)?;
    }
    let kind = new_schedule.get("kind").and_then(Value::as_str).unwrap_or_default();
    let record = json!({
        "ownerId": channel_id,
        "routineId": crate::files::random_uuid(),
        "triggerId": crate::files::random_uuid(),
        "now": to_iso(now),
        "name": name,
        "instruction": instruction,
        "active": active,
        "timezone": timezone,
        "schedule": new_schedule,
        "limitPolicy": limit_policy_for(&new_schedule, input.get("limitPolicy").and_then(Value::as_str)),
        "missedPolicy": input.get("missedPolicy").and_then(Value::as_str).unwrap_or_else(|| codebot_workflows::routines::default_missed_policy(kind)),
        "runIn": input.get("runIn").and_then(Value::as_str).unwrap_or("chat"),
        "payload": with_askers(with_owner(input, &channel_id), options),
    });
    let created = routines(host, |store| store.create(&record))?;
    changed(host, &channel_id);
    Ok(ts_routine(&created))
}

pub fn update(host: &AgentHost, input: &Value, options: &Value) -> AgentResult<Value> {
    let channel_id = text(input, "channelId").to_owned();
    let routine_id = text(input, "routineId").to_owned();
    require_channel(host, &channel_id)?;
    let Some(current) = routines(host, |store| store.get(&channel_id, &routine_id))? else {
        return Err(AgentError::text("error.backend.routineGone"));
    };
    let name = input.get("name").and_then(Value::as_str).unwrap_or_else(|| text(&current, "name"));
    let instruction = input.get("instruction").and_then(Value::as_str).unwrap_or_else(|| text(&current, "instruction"));
    let timezone = text(&current, "timezone").to_owned();
    let now = now_ms();
    let stored_schedule = current.pointer("/trigger/schedule").cloned().unwrap_or(Value::Null);
    let new_schedule = schedule::normalize_schedule(input.get("schedule").unwrap_or(&stored_schedule), now);
    validate_fields(name, instruction)?;
    validate_schedule(&new_schedule, &timezone, Some(&stored_schedule))?;
    let was_active = current.get("active").and_then(Value::as_bool).unwrap_or(false);
    let active = input.get("active").and_then(Value::as_bool).unwrap_or(was_active);
    let limit_policy = limit_policy_for(
        &new_schedule,
        input.get("limitPolicy").and_then(Value::as_str).or_else(|| current.get("limitPolicy").and_then(Value::as_str)),
    );
    let missed_policy = input.get("missedPolicy").and_then(Value::as_str).or_else(|| current.get("missedPolicy").and_then(Value::as_str)).unwrap_or("skip");
    let reactivating = !was_active && active;
    let schedule_changed = input.get("schedule").is_some_and(|value| !value.is_null());
    if active && (schedule_changed || reactivating) {
        assert_once_ahead(&new_schedule, &timezone, now)?;
    }
    let mut payload = with_owner(input, &channel_id);
    if changes_instruction(&current, instruction) {
        payload = with_askers(payload, options);
    }
    let mut record = json!({
        "ownerId": channel_id,
        "routineId": routine_id,
        "now": to_iso(now),
        "commandSuffix": crate::files::random_uuid(),
        "triggerId": crate::files::random_uuid(),
        "name": name,
        "instruction": instruction,
        "active": active,
        "limitPolicy": limit_policy,
        "missedPolicy": missed_policy,
        "payload": payload,
    });
    if let Some(run_in) = input.get("runIn").and_then(Value::as_str).filter(|value| !value.is_empty()) {
        record["runIn"] = json!(run_in);
    }
    if schedule_changed {
        record["schedule"] = new_schedule;
    }
    if reactivating && !schedule_changed {
        record["reactivating"] = json!(true);
    }
    let updated = routines(host, |store| store.update(&record))?;
    changed(host, &channel_id);
    Ok(ts_routine(&updated))
}

pub fn list_runs(host: &AgentHost, input: &Value, with_skipped: bool) -> AgentResult<Vec<Value>> {
    let (channel_id, routine_id) = (text(input, "channelId"), text(input, "routineId"));
    require_channel(host, channel_id)?;
    let limit = input.get("limit").and_then(Value::as_i64).unwrap_or(50).clamp(1, RUNS_PAGE);
    Ok(routines(host, |store| store.list_runs(channel_id, routine_id, limit, with_skipped))?.iter().map(ts_run).collect())
}

pub fn list_records(host: &AgentHost, channel_id: &str) -> AgentResult<Vec<Value>> {
    require_channel(host, channel_id)?;
    routines(host, |store| store.list_records(channel_id))
}

pub fn get_record(host: &AgentHost, channel_id: &str, routine_id: &str) -> AgentResult<Option<Value>> {
    require_channel(host, channel_id)?;
    routines(host, |store| store.get_record(channel_id, routine_id))
}

pub fn owner_exists(host: &AgentHost, channel_id: &str) -> AgentResult<bool> {
    store(host).exists(channel_id)
}

pub fn list_record_runs(host: &AgentHost, channel_id: &str, routine_id: &str, limit: u32) -> AgentResult<Vec<Value>> {
    let input = json!({ "channelId": channel_id, "routineId": routine_id, "limit": limit });
    Ok(list_runs(host, &input, true)?.iter().map(|run| event_run(run, "requestMessageId")).collect())
}

pub fn save_record(host: &AgentHost, channel_id: &str, routine_id: Option<&str>, input: &Value) -> AgentResult<Value> {
    require_channel(host, channel_id)?;
    validate_fields(text(input, "name"), text(input, "instruction"))?;
    let current = match routine_id {
        Some(id) => Some(routines(host, |store| store.get_record(channel_id, id))?.ok_or_else(|| AgentError::text("error.backend.routineGone"))?),
        None => None,
    };
    if current.is_none() {
        require_room(host, channel_id)?;
    }
    let record = record_to_save(channel_id, current.as_ref(), input)?;
    let saved = routines(host, |store| store.save(&record))?;
    changed(host, channel_id);
    Ok(saved)
}

pub async fn receive_webhook(host: &Arc<AgentHost>, channel_id: &str, routine_id: &str, event: &Value) -> AgentResult<Value> {
    if !store(host).exists(channel_id)? || store(host).archived_ids()?.contains(channel_id) {
        return Ok(json!({ "kind": "unavailable" }));
    }
    let input = delivery_to_receive(channel_id, routine_id, event);
    let result = routines(host, |store| store.receive_webhook(&input))?;
    let run = match (text(&result, "kind"), result.get("run")) {
        ("started", Some(run)) => run,
        (kind, _) => {
            if kind == "ignored" {
                changed(host, channel_id);
            }
            return Ok(result);
        }
    };
    let skips = routines(host, |store| store.get_record(channel_id, routine_id))?.is_some_and(|record| text(&record, "limitPolicy") == "skip");
    if skips && usage_limited(host, channel_id) {
        settle(host, run, "cancelled", None)?;
    } else {
        issue_run(host, run).await?;
    }
    changed(host, channel_id);
    Ok(json!({ "kind": "started", "run": ts_run(run) }))
}

/// `delete(input, access)`: the queued requests of the routine's runs leave the channel, then the routine goes. Only the
/// host events (`webhook_access`) delete a webhook routine.
pub fn delete(host: &Arc<AgentHost>, input: &Value, webhook_access: bool) -> AgentResult<()> {
    let (channel_id, routine_id) = (text(input, "channelId").to_owned(), text(input, "routineId").to_owned());
    require_channel(host, &channel_id)?;
    if !webhook_access
        && routines(host, |store| store.get_record(&channel_id, &routine_id))?.is_some_and(|record| record.pointer("/trigger/kind").and_then(Value::as_str) == Some("webhook"))
    {
        return Err(AgentError::text("error.backend.routineGone"));
    }
    let requests: HashSet<String> = routines(host, |store| store.active_runs(&channel_id, &routine_id))?.iter().filter_map(|run| handle(run).map(str::to_owned)).collect();
    crate::channels::withdraw::withdraw_requests(host, &channel_id, &requests)?;
    let (now, suffix) = (codebot_db::schema::now_iso(), crate::files::random_uuid());
    routines(host, |store| store.delete(&channel_id, &routine_id, &suffix, &now))?;
    changed(host, &channel_id);
    Ok(())
}

/// `test(input, access)`: a manual run that starts now. Only the host events (`webhook_access`) run a webhook routine.
pub async fn test(host: &Arc<AgentHost>, input: &Value, webhook_access: bool) -> AgentResult<Value> {
    let (channel_id, routine_id) = (text(input, "channelId").to_owned(), text(input, "routineId").to_owned());
    require_channel(host, &channel_id)?;
    let record = routines(host, |store| store.get_record(&channel_id, &routine_id))?;
    let Some(record) = record.filter(|record| webhook_access || record.pointer("/trigger/kind").and_then(Value::as_str) != Some("webhook")) else {
        return Err(AgentError::text("error.backend.routineGone"));
    };
    let now = codebot_db::schema::now_iso();
    let source = json!({ "id": text(&record, "id"), "ownerId": channel_id, "name": text(&record, "name"), "instruction": text(&record, "instruction") });
    let run_id = crate::files::random_uuid();
    let run = routines(host, |store| store.create_run(&source, None, "test", &now, &run_id, &crate::files::random_uuid(), &now))?;
    let result = if text(&record, "limitPolicy") == "skip" && usage_limited(host, &channel_id) {
        settle(host, &run, "cancelled", None)?;
        routines(host, |store| store.run_by_id(&run_id))?.unwrap_or(run)
    } else {
        issue_run(host, &run).await?
    };
    changed(host, &channel_id);
    Ok(ts_run(&result))
}

/// `#settle(run, next)`: true when the run row changed.
fn settle(host: &AgentHost, run: &Value, status: &str, error: Option<&str>) -> AgentResult<bool> {
    let error = if status == "failed" { codebot_runtime::routine_ops::failed_run_reason(error, run) } else { error.map(str::to_owned) };
    if text(run, "status") == status && run.get("error").and_then(Value::as_str) == error.as_deref() {
        return Ok(false);
    }
    let (now, suffix) = (codebot_db::schema::now_iso(), crate::files::random_uuid());
    routines(host, |store| store.update_run_status(text(run, "id"), status, error.as_deref(), &suffix, &now))?;
    Ok(true)
}

/// `enqueueRun`: the due run that the core scheduler made. The run is read again from the database.
pub async fn enqueue_run(host: &Arc<AgentHost>, event: &Value) -> AgentResult<()> {
    let run_id = text(event, "id").to_owned();
    let Some(run) = routines(host, |store| store.run_by_id(&run_id))? else { return Err(failed("The routine run no longer exists.")) };
    let channel_id = text(&run, "ownerId").to_owned();
    let result = issue_run(host, &run).await;
    changed(host, &channel_id);
    result.map(drop)
}

/// `#fireEffect` after the run exists: the request id is attached once, then the request goes into the channel.
async fn issue_run(host: &Arc<AgentHost>, run: &Value) -> AgentResult<Value> {
    let run = if handle(run).is_some() {
        run.clone()
    } else {
        let (now, suffix) = (codebot_db::schema::now_iso(), crate::files::random_uuid());
        let request_id = crate::files::random_uuid();
        routines(host, |store| store.attach_handle(text(run, "id"), &request_id, &suffix, &now))?
    };
    issue(host, &run).await
}

fn actor(run: &Value) -> Value {
    json!({ "id": format!("routine:{}", text(run, "routineId")), "name": text(run, "routineName") })
}

fn operation_id(run: &Value) -> String {
    format!("channel-routine-run:{}", text(run, "id"))
}

/// `#issueEffect(run)`: the `request` command. A routine that is gone takes its request back; a failure marks the run.
async fn issue(host: &Arc<AgentHost>, run: &Value) -> AgentResult<Value> {
    let (channel_id, routine_id) = (text(run, "ownerId").to_owned(), text(run, "routineId").to_owned());
    let Some(request_id) = handle(run).map(str::to_owned) else { return Err(failed("The routine run has no request message.")) };
    let exists = |host: &Arc<AgentHost>| -> AgentResult<bool> { Ok(routines(host, |store| store.get_record(&channel_id, &routine_id))?.is_some()) };
    if !exists(host)? {
        return Ok(run.clone());
    }
    let command = json!({
        "type": "request",
        "operationId": operation_id(run),
        "channelId": channel_id,
        "text": text(run, "instruction"),
        "recipientAgentId": null,
        "requestMessageId": request_id,
        "origin": { "kind": "routine", "routineId": routine_id, "routineName": text(run, "routineName"), "runId": text(run, "id") },
    });
    let issued = crate::channels::apply::command(host, command, actor(run)).await;
    if !exists(host)? {
        crate::channels::withdraw::withdraw_requests(host, &channel_id, &HashSet::from([request_id]))?;
        return Ok(run.clone());
    }
    if let Err(error) = issued {
        settle(host, run, "failed", Some(&error.message))?;
        host.emit_error("channel_routine_fire_failed", &crate::host::ReportedError::error(&error.message, None), None, None, None);
        let latest = routines(host, |store| store.run_by_id(text(run, "id")))?;
        return Ok(latest.unwrap_or_else(|| run.clone()));
    }
    Ok(routines(host, |store| store.run_by_id(text(run, "id")))?.unwrap_or_else(|| run.clone()))
}

fn requested(host: &AgentHost, channel_id: &str, run: &Value) -> AgentResult<bool> {
    let Some(request_id) = handle(run) else { return Ok(false) };
    let actor_id = format!("routine:{}", text(run, "routineId"));
    Ok(committed(host, &actor_id, &operation_id(run))? || (store(host).exists(channel_id)? && store(host).message(channel_id, request_id)?.is_some()))
}

fn made_long_ago(run: &Value) -> bool {
    codebot_db::schema::parse_iso_millis(text(run, "createdAt")).is_some_and(|made| now_ms() - made > crate::channels::recover::LATE_START_MS)
}

/// `resumePendingRuns()`: runs that had no request when the app stopped go into their channels.
pub async fn resume_pending_runs(host: &Arc<AgentHost>) -> AgentResult<()> {
    for run in routines(host, |store| store.queued_runs())? {
        if let Err(error) = resume_run(host, &run).await {
            tracing::warn!(run_id = text(&run, "id"), error = %error.message, "A pending channel routine run could not be queued again.");
        }
    }
    Ok(())
}

async fn resume_run(host: &Arc<AgentHost>, run: &Value) -> AgentResult<()> {
    let channel_id = text(run, "ownerId").to_owned();
    if requested(host, &channel_id, run)? {
        return Ok(());
    }
    let excluded = store(host).archived_ids()?.contains(&channel_id);
    if excluded || !store(host).exists(&channel_id)? {
        settle(host, run, "cancelled", None)?;
        return Ok(());
    }
    if handle(run).is_some() && made_long_ago(run) {
        settle(host, run, "failed", Some(&crate::texts::text("error.backend.channelStartTooLate")))?;
        changed(host, &channel_id);
        return Ok(());
    }
    issue_run(host, run).await.map(|_| ())
}

/// `skipMissed(now, held)` of the channel routines at the start. `held` is the window of an update restart.
pub fn recover(host: &Arc<AgentHost>, held: Option<&(String, String)>) -> AgentResult<()> {
    let now = codebot_db::schema::now_iso();
    let run_ids: Vec<String> = (0..4096).map(|_| crate::files::random_uuid()).collect();
    routines(host, |store| store.skip_missed(&now, held.map(|(since, until)| (since.as_str(), until.as_str())), &run_ids))
}

/// `channelRunStatusForTasks(tasks, hasAssignment)`.
pub fn run_status_for_tasks(tasks: &[Value], has_assignment: bool) -> (&'static str, Option<String>) {
    let error_of = |task: &Value| task.get("error").and_then(Value::as_str).map(str::to_owned);
    if tasks.is_empty() {
        return ("cancelled", None);
    }
    if tasks.iter().any(|task| text(task, "state") == "running") {
        return ("running", None);
    }
    let open: Vec<&Value> = tasks.iter().filter(|task| matches!(text(task, "state"), "queued" | "waiting")).collect();
    if !open.is_empty() {
        let blocked: Vec<Option<&Value>> = open.iter().map(|task| stopped_blocker(tasks, task, &mut HashSet::new())).collect();
        if blocked.iter().any(Option::is_none) {
            return (if has_assignment { "running" } else { "queued" }, None);
        }
        let blocker = blocked.iter().flatten().find(|task| text(task, "state") == "failed").or_else(|| blocked.first().and_then(|task| task.as_ref()));
        if let Some(blocker) = blocker {
            return (if text(blocker, "state") == "failed" { "failed" } else { "needs-attention" }, error_of(blocker));
        }
    }
    if let Some(task) = tasks.iter().find(|task| text(task, "state") == "failed") {
        return ("failed", error_of(task));
    }
    if let Some(task) = tasks.iter().find(|task| text(task, "state") == "paused") {
        return ("needs-attention", error_of(task));
    }
    if tasks.iter().any(|task| task.get("parentTaskId").is_none_or(Value::is_null) && text(task, "state") == "cancelled") {
        return ("cancelled", None);
    }
    if let Some(task) = tasks.iter().find(|task| text(task, "state") == "completed" && error_of(task).is_some_and(|error| !error.is_empty())) {
        return ("failed", error_of(task));
    }
    ("succeeded", None)
}

/// `stoppedBlocker(tasks, task, seen)`.
fn stopped_blocker<'a>(tasks: &'a [Value], task: &Value, seen: &mut HashSet<String>) -> Option<&'a Value> {
    for id in task.get("dependencies").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
        if !seen.insert(id.to_owned()) {
            continue;
        }
        let Some(dependency) = tasks.iter().find(|item| text(item, "id") == id) else { continue };
        if matches!(text(dependency, "state"), "failed" | "paused") {
            return Some(dependency);
        }
        if let Some(deeper) = stopped_blocker(tasks, dependency, seen) {
            return Some(deeper);
        }
    }
    None
}

/// `reconcile(channelId)`: the open runs of the channel take the state of their tasks.
pub fn reconcile(host: &Arc<AgentHost>, channel_id: &str) {
    let done = || -> AgentResult<bool> {
        let channels = store(host);
        let exists = channels.exists(channel_id)?;
        let tasks = if exists { channels.tasks(channel_id)? } else { Vec::new() };
        let assignments = if exists { channels.assignments(channel_id)? } else { Vec::new() };
        let mut live: Vec<String> = Vec::new();
        for task in tasks.iter().filter(|task| !matches!(text(task, "state"), "completed" | "cancelled")) {
            let request = text(task, "requestMessageId").to_owned();
            if !live.contains(&request) {
                live.push(request);
            }
        }
        let mut runs = routines(host, |store| store.open_runs(channel_id))?;
        runs.extend(routines(host, |store| store.failed_runs_for_handles(channel_id, &live))?);
        let mut changed = false;
        for run in runs {
            let Some(request_id) = handle(&run).map(str::to_owned) else { continue };
            let actor_id = format!("routine:{}", text(&run, "routineId"));
            if exists && !committed(host, &actor_id, &operation_id(&run))? {
                continue;
            }
            let owned: Vec<Value> = tasks.iter().filter(|task| text(task, "requestMessageId") == request_id).cloned().collect();
            let has_assignment = assignments.iter().any(|assignment| {
                owned.iter().any(|task| task["id"] == assignment["taskId"]) && matches!(text(assignment, "state"), "queued" | "starting" | "running")
            });
            let (status, error) = run_status_for_tasks(&owned, has_assignment);
            changed = settle(host, &run, status, error.as_deref())? || changed;
        }
        Ok(changed)
    };
    match done() {
        Ok(true) => changed(host, channel_id),
        Ok(false) => {}
        Err(error) => host.emit_error("channel_routine_reconcile_failed", &crate::host::ReportedError::error(&error.message, None), None, None, None),
    }
}

/// `reconcileAll()`: the channels that have open runs.
pub fn reconcile_all(host: &Arc<AgentHost>) {
    match routines(host, |store| store.owners_with_open_runs()) {
        Ok(channels) => channels.iter().for_each(|channel_id| reconcile(host, channel_id)),
        Err(error) => tracing::warn!(error = %error.message, "The open channel routine runs could not be listed."),
    }
}

/// What the timer reads about channels (`workflows:scheduler.state`): `excludedChannels`, `usageLimitedChannels` and
/// `liveChannelRuns` (a run whose request still has a task that is not finished: `#hasLiveRun`).
pub fn scheduler_state(host: &Arc<AgentHost>) -> AgentResult<Value> {
    let channels = store(host);
    let mut excluded: Vec<String> = channels.archived_ids()?.into_iter().collect();
    excluded.sort();
    let mut limited = Vec::new();
    for channel_id in channels.ids()? {
        if usage_limited(host, &channel_id) {
            limited.push(channel_id);
        }
    }
    let mut live = Vec::new();
    for channel_id in routines(host, |store| store.owners_with_open_runs())? {
        let tasks = channels.tasks(&channel_id)?;
        for run in routines(host, |store| store.open_runs(&channel_id))? {
            let Some(request_id) = handle(&run) else { continue };
            if tasks.iter().any(|task| text(task, "requestMessageId") == request_id && !matches!(text(task, "state"), "completed" | "cancelled")) {
                live.push(json!({ "channelId": channel_id, "routineId": text(&run, "routineId") }));
            }
        }
    }
    Ok(json!({ "excludedChannels": excluded, "usageLimitedChannels": limited, "liveChannelRuns": live }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(id: &str, state: &str) -> Value {
        json!({ "id": id, "state": state, "parentTaskId": null, "dependencies": [], "error": null, "requestMessageId": "r1" })
    }

    #[test]
    fn a_run_takes_the_state_of_its_tasks() {
        assert_eq!(run_status_for_tasks(&[], false), ("cancelled", None));
        assert_eq!(run_status_for_tasks(&[task("a", "completed")], false), ("succeeded", None));
        assert_eq!(run_status_for_tasks(&[task("a", "running"), task("b", "queued")], false), ("running", None));
        assert_eq!(run_status_for_tasks(&[task("a", "queued")], false), ("queued", None));
        assert_eq!(run_status_for_tasks(&[task("a", "queued")], true), ("running", None));
        let mut failed = task("a", "failed");
        failed["error"] = json!("It broke.");
        assert_eq!(run_status_for_tasks(&[failed], false), ("failed", Some("It broke.".to_owned())));
        assert_eq!(run_status_for_tasks(&[task("a", "paused")], false).0, "needs-attention");
        assert_eq!(run_status_for_tasks(&[task("a", "cancelled")], false), ("cancelled", None));
    }

    #[test]
    fn a_task_behind_a_stopped_task_does_not_wait() {
        let mut blocked = task("b", "queued");
        blocked["dependencies"] = json!(["a"]);
        let mut failed = task("a", "failed");
        failed["error"] = json!("No access.");
        assert_eq!(run_status_for_tasks(&[failed.clone(), blocked.clone()], false), ("failed", Some("No access.".to_owned())));
        let paused = task("a", "paused");
        assert_eq!(run_status_for_tasks(&[paused, blocked], false).0, "needs-attention");
    }

    #[test]
    fn stored_runs_get_the_contract_names() {
        let run = ts_run(&json!({ "id": "u1", "ownerId": "c1", "handleId": "m1", "status": "queued" }));
        assert_eq!((run["channelId"].clone(), run["requestMessageId"].clone()), (json!("c1"), json!("m1")));
        assert!(run.get("ownerId").is_none() && run.get("handleId").is_none());
        let routine = ts_routine(&json!({ "id": "r1", "ownerId": "c1" }));
        assert_eq!(routine["channelId"], "c1");
    }
}
