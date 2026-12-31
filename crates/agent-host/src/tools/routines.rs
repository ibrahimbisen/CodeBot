//! The routine tools of an agent (`RoutineScheduler.handleTool` of `routine-scheduler.ts`): `list_routines`,
//! `create_routine`, `update_routine`, `delete_routine`, `test_routine`, `create_webhook_routine` and
//! `update_webhook_routine`. The checks of the arguments are the TS ones; the work is the host's routine store
//! ([`crate::routine_crud`]). A webhook routine is saved through the app's host events (`events:save-routine`).
use super::env::ToolEnv;
use super::host_env::HostEnv;
use crate::host::AgentHost;
use crate::routine_crud;
use codebot_runtime::js_text::{js_trim, utf16_len};
use codebot_runtime::routine_tools::{data, list_instruction, webhook_result};
use codebot_runtime::tools::{tool_failure, tool_result};
use codebot_workflows::schedule::{IntervalUnit, MINIMUM_INTERVAL_MINUTES, Schedule, TimeSelection, normalize_schedule};
use serde_json::{Map, Value, json};
use std::sync::Arc;

const SKIPPED_WHILE_CLOSED: &str = "Skipped: CodeBot was closed at the scheduled time.";

/// A refusal that the model reads (`RoutineInputError`).
pub(super) struct Input(pub(super) String);

pub(super) type T<V> = Result<V, Input>;

pub(super) fn input<V>(message: impl Into<String>) -> T<V> {
    Err(Input(message.into()))
}

impl From<crate::error::AgentError> for Input {
    fn from(error: crate::error::AgentError) -> Self {
        Input(error.message)
    }
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

pub(super) fn limit(key: &str) -> usize {
    data()["limits"][key].as_u64().unwrap_or(128) as usize
}

fn names(key: &str) -> Vec<&'static str> {
    data()[key].as_array().map(|list| list.iter().filter_map(Value::as_str).collect()).unwrap_or_default()
}

/// `routineToolArguments(value, allowedKeys)`.
pub(super) fn arguments<'a>(value: &'a Value, allowed: &[&str]) -> T<&'a Map<String, Value>> {
    let Some(map) = value.as_object() else { return input("Routine tool arguments are required.") };
    if let Some(bad) = map.keys().find(|key| !allowed.contains(&key.as_str())) {
        return input(format!("Unexpected routine argument: {bad}."));
    }
    Ok(map)
}

/// `routineToolString(value, field, limit, requiredMessage)`.
pub(super) fn tool_string(value: Option<&Value>, field: &str, max: usize, required: &str) -> T<String> {
    let Some(value) = value.and_then(Value::as_str).filter(|value| !js_trim(value).is_empty()) else { return input(required) };
    if utf16_len(value) > max {
        return input(format!("{field} is too long."));
    }
    Ok(value.to_string())
}

/// `#toolAgentId(args, senderAgentId)`.
fn agent_arg(host: &Arc<AgentHost>, args: &Map<String, Value>, sender: &str) -> T<String> {
    let id = match args.get("agentId") {
        None => sender.to_string(),
        some => tool_string(some, "agentId", limit("identifier"), "agentId is required.")?,
    };
    host.store()?.existing(&id)?;
    Ok(id)
}

/// `routineToolPolicies(args)`.
pub(super) fn policies(args: &Map<String, Value>) -> T<Map<String, Value>> {
    let mut out = Map::new();
    for (key, list) in [("limitPolicy", "limitPolicies"), ("missedPolicy", "missedPolicies")] {
        if let Some(value) = args.get(key) {
            let allowed = names(list);
            if !value.as_str().is_some_and(|value| allowed.contains(&value)) {
                return input(format!("{key} must be one of: {}.", allowed.join(", ")));
            }
            out.insert(key.into(), value.clone());
        }
    }
    Ok(out)
}

/// `routineToolRunPlace(args)`.
fn run_place(args: &Map<String, Value>) -> T<Map<String, Value>> {
    let mut out = Map::new();
    if let Some(value) = args.get("runIn") {
        let allowed = names("runPlaces");
        if !value.as_str().is_some_and(|value| allowed.contains(&value)) {
            return input(format!("runIn must be one of: {}.", allowed.join(", ")));
        }
        out.insert("runIn".into(), value.clone());
    }
    Ok(out)
}

/// `routineToolSchedule(value)`. An interval without a start is right here: the store starts it now.
pub(super) fn tool_schedule(value: Option<&Value>) -> T<Value> {
    let read = |value: &Value| Schedule::from_value(&normalize_schedule(value, crate::routine_crud::now_ms()));
    let Some((value, schedule)) = value.and_then(|value| Some((value, read(value)?))) else {
        return input(match super::routine_schedule::problem(value) {
            Some(detail) => crate::texts::text_with(
                "error.agent.routineScheduleArgumentsInvalid",
                &[("detail", crate::texts::Param::Text(&detail))],
            ),
            None => crate::texts::text("error.backend.routineScheduleInvalid"),
        });
    };
    let too_short = |amount: i64, unit: IntervalUnit| {
        let minutes = match unit {
            IntervalUnit::Minutes => amount,
            IntervalUnit::Hours => amount * 60,
            IntervalUnit::Days => amount * 1440,
        };
        minutes < MINIMUM_INTERVAL_MINUTES
    };
    let too_long = |amount: i64, unit: IntervalUnit| match unit {
        IntervalUnit::Minutes => amount > 59,
        IntervalUnit::Hours => amount > 23,
        IntervalUnit::Days => false,
    };
    if let Schedule::Advanced { time: TimeSelection::Every { amount, unit }, .. } = schedule
        && too_long(amount, unit)
    {
        return input(
            "In an advanced schedule, time.amount can be 59 minutes or 23 hours at most. For a longer step, use the interval kind with amount, unit and anchorAt.",
        );
    }
    let instead = match schedule {
        Schedule::Interval { amount, unit, .. } if too_short(amount, unit) => "a daily, weekly, or cron schedule",
        Schedule::Advanced { time: TimeSelection::Every { amount, unit }, .. } if too_short(amount, unit) => "a fixed time",
        _ => return Ok(value.clone()),
    };
    input(format!(
        "Routine intervals must be at least {MINIMUM_INTERVAL_MINUTES} minutes. Use {MINIMUM_INTERVAL_MINUTES} minutes or more, or {instead}."
    ))
}

fn active_arg(args: &Map<String, Value>, default: Value) -> T<Value> {
    let active = args.get("active").cloned().unwrap_or(default);
    if !active.is_boolean() {
        return input("active must be a boolean.");
    }
    Ok(active)
}

fn record(host: &Arc<AgentHost>, agent_id: &str, routine_id: &str) -> T<Option<Value>> {
    Ok(crate::routines::routines(host, |store| store.get_record(agent_id, routine_id))?)
}

fn records(host: &Arc<AgentHost>, agent_id: &str) -> T<Vec<Value>> {
    Ok(routine_crud::list_records(host, agent_id)?)
}

/// `#requireToolRoutine(agentId, routineId)`.
fn require_tool_routine(host: &Arc<AgentHost>, agent_id: &str, routine_id: &str) -> T<Value> {
    if let Some(found) = record(host, agent_id, routine_id)? {
        return Ok(found);
    }
    let owner = routine_crud::list(host, agent_id)?.into_iter().find(|routine| routine.pointer("/trigger/id").and_then(Value::as_str) == Some(routine_id));
    match owner {
        Some(owner) => input(format!(
            "{routine_id} is the trigger.id of routine \"{}\", not a routineId. Use its routineId {}.",
            text(&owner, "name"),
            text(&owner, "id")
        )),
        None => input(format!(
            "No routine of agent {agent_id} has routineId {routine_id}. Call list_routines and use the id of the routine, not its trigger.id."
        )),
    }
}

fn is_webhook(routine: &Value) -> bool {
    routine.pointer("/trigger/kind").and_then(Value::as_str) == Some("webhook")
}

/// `#requireFreeRoutineName(agentId, name)`.
fn require_free_name(host: &Arc<AgentHost>, agent_id: &str, name: &str) -> T<()> {
    let key = js_trim(name).to_lowercase();
    match records(host, agent_id)?.into_iter().find(|routine| js_trim(text(routine, "name")).to_lowercase() == key) {
        Some(existing) => input(format!(
            "Routine \"{}\" already exists with routineId {}. Choose another name.",
            text(&existing, "name"),
            text(&existing, "id")
        )),
        None => Ok(()),
    }
}

/// `#webhookTool(requestedByPerson)`.
fn webhook_tool(host: &Arc<AgentHost>, by_person: &dyn Fn() -> super::env::Res<bool>) -> T<()> {
    if !super::app::has(host, "events:save-routine") {
        return input("This server cannot create webhook routines.");
    }
    if !by_person().unwrap_or(false) {
        return input(
            "Only a person's message, in your CodeBot chat or a thread they opened, can create, change or delete a webhook routine. Ask the user to request it there.",
        );
    }
    Ok(())
}

/// `#toolMutationOptions(agentId, senderAgentId, params)`.
fn mutation_options(env: &HostEnv, agent_id: &str, sender: &str, params: &Value) -> Value {
    if agent_id != sender {
        return json!({});
    }
    let host = env.host();
    let public = host
        .conversation()
        .with(host, |runtime| runtime.public_thread_id(agent_id, text(params, "threadId")))
        .unwrap_or_default();
    let task = host.conversation().with(host, |runtime| runtime.is_task_thread(Some(&public))).unwrap_or(false);
    if task { json!({ "turnId": text(params, "turnId"), "sideThreadId": public }) } else { json!({ "turnId": text(params, "turnId") }) }
}

fn askers(env: &HostEnv, sender: &str, turn_id: &str) -> T<Vec<String>> {
    let mut people = super::turn::member_requesters_in(env, sender, turn_id).map_err(|_| Input("The people of this turn could not be read.".into()))?;
    people.extend(env.host().member_of_agent(sender));
    Ok(people)
}

fn note_webhook_askers(host: &Arc<AgentHost>, routine: &Value, askers: Vec<String>) -> T<()> {
    let askers: Vec<String> = askers.into_iter().filter(|person| host.has_smaller_rights(person)).collect();
    if askers.is_empty() {
        return Ok(());
    }
    let suffix = crate::files::random_uuid();
    crate::routines::routines(host, |store| store.note_askers(text(routine, "id"), &askers, &suffix))?;
    Ok(())
}

/// `#lastRun(agentId, routineId)`.
fn last_run(host: &Arc<AgentHost>, agent_id: &str, routine_id: &str) -> T<Value> {
    let runs = crate::routines::routines(host, |store| store.list_runs(agent_id, routine_id, 1, true))?;
    let Some(run) = runs.into_iter().next() else { return Ok(Value::Null) };
    let error = run.get("error").and_then(Value::as_str).filter(|error| !error.is_empty());
    let missed = run.get("missed").filter(|missed| !missed.is_null());
    let reason = match (error, missed) {
        (Some(error), _) => Some(host.parts().redact_text(error)),
        (None, Some(_)) => Some(SKIPPED_WHILE_CLOSED.to_string()),
        _ => None,
    };
    let mut out = Map::new();
    out.insert("status".into(), run["status"].clone());
    out.insert("at".into(), run["updatedAt"].clone());
    if let Some(missed) = missed {
        out.insert("skipped".into(), codebot_runtime::routine_scheduler::skipped_runs(text(&run, "scheduledFor"), missed));
    }
    if let Some(reason) = reason.filter(|reason| !reason.is_empty()) {
        out.insert("reason".into(), json!(reason));
    }
    Ok(Value::Object(out))
}

fn assign(target: &mut Map<String, Value>, extra: Map<String, Value>) {
    target.extend(extra);
}

/// `webhookToolTrigger(args, current)`: `(eventType, filters)`.
fn webhook_trigger(args: &Map<String, Value>, current: Option<&Value>) -> T<(Value, Value)> {
    let event_type = args
        .get("eventType")
        .cloned()
        .unwrap_or_else(|| current.and_then(|current| current.get("eventType")).cloned().unwrap_or(Value::Null));
    let filters = args
        .get("filters")
        .cloned()
        .unwrap_or_else(|| current.and_then(|current| current.get("filters")).cloned().unwrap_or_else(|| json!([])));
    if !event_type.is_null() && !event_type.as_str().is_some_and(|value| !js_trim(value).is_empty()) {
        return input("eventType must be a non-empty string or null.");
    }
    let valid_filter = |filter: &Value| {
        let pointer = filter.get("pointer").and_then(Value::as_str);
        let scalar = filter.get("value").is_some_and(|value| value.is_null() || value.is_string() || value.is_boolean() || value.is_number());
        pointer.is_some_and(|pointer| utf16_len(pointer) <= 2048 && (pointer.is_empty() || pointer.starts_with('/'))) && scalar
    };
    if !filters.as_array().is_some_and(|list| list.iter().all(valid_filter)) {
        return input("filters must be a list of { \"pointer\": JSON Pointer, \"value\": scalar }.");
    }
    Ok((event_type.as_str().map_or(Value::Null, |value| json!(js_trim(value))), filters))
}

/// `webhooks.save(input)` (`agentWebhookRoutineWriter`): the saved routine.
async fn webhook_save(host: &Arc<AgentHost>, body: Map<String, Value>) -> T<Value> {
    let mut routine = body;
    let agent_id = routine.remove("agentId").unwrap_or(Value::Null);
    let event_type = routine.remove("eventType").unwrap_or(Value::Null);
    let filters = routine.remove("filters").unwrap_or_else(|| json!([]));
    if let Some(id) = routine.remove("routineId") {
        routine.insert("id".into(), id);
    }
    routine.insert("owner".into(), json!({ "kind": "agent", "id": agent_id }));
    routine.insert("trigger".into(), json!({ "kind": "webhook", "eventType": event_type, "filters": filters }));
    let saved = super::app::call_local(host, "events:save-routine", Value::Object(routine)).await.map_err(Input)?;
    Ok(saved.get("routine").cloned().unwrap_or(saved))
}

/// `#recordWebhookEvent(agentId, action, routine, turnId)`: false when the chat event could not be kept.
fn record_webhook_event(host: &Arc<AgentHost>, agent_id: &str, action: &str, routine: &Value, turn_id: Option<&str>) -> bool {
    match routine_crud::record_tool_event(host, agent_id, action, routine, turn_id) {
        Ok(()) => true,
        Err(error) => {
            host.emit_error("routine_event_record_failed", &crate::host::ReportedError::error(error.message, None), Some(agent_id), None, None);
            false
        }
    }
}

/// `turnSenderTimezone(senderAgentId, turnId) ?? timezone()`: the zone of the person who asks, else of this computer.
fn new_routine_timezone(env: &HostEnv, sender: &str, turn_id: &str) -> String {
    env.turn_sender_timezone(sender, turn_id).ok().flatten().unwrap_or_else(|| env.host().tools().timezone())
}

async fn run_tool(env: &HostEnv, params: &Value, sender: &str, by_person: &dyn Fn() -> super::env::Res<bool>) -> T<Option<Value>> {
    let host = env.host();
    let tool = text(params, "tool");
    let raw = params.get("arguments").unwrap_or(&Value::Null);
    let turn_id = text(params, "turnId");
    let identifier = limit("identifier");
    match tool {
        "list_routines" => {
            let args = arguments(raw, &["agentId", "routineId"])?;
            let agent_id = agent_arg(host, args, sender)?;
            let only = match args.get("routineId") {
                None => None,
                some => {
                    let id = tool_string(some, "routineId", identifier, "routineId is required.")?;
                    Some(text(&require_tool_routine(host, &agent_id, &id)?, "id").to_string())
                }
            };
            let shown = |id: &str| only.as_deref().is_none_or(|only| only == id);
            let mut routines = Vec::new();
            for routine in routine_crud::list(host, &agent_id)? {
                if !shown(text(&routine, "id")) {
                    continue;
                }
                let mut out = routine.as_object().cloned().unwrap_or_default();
                if only.is_none() {
                    for (key, value) in list_instruction(text(&routine, "instruction")) {
                        out.insert(key.into(), value);
                    }
                }
                out.insert("lastRun".into(), last_run(host, &agent_id, text(&routine, "id"))?);
                routines.push(Value::Object(out));
            }
            let mut out = Map::new();
            let truncated = routines.iter().any(|routine| routine.get("instructionTruncated").is_some());
            out.insert("routines".into(), Value::Array(routines));
            if truncated {
                out.insert("truncatedInstructions".into(), data()["truncationNote"].clone());
            }
            let mut hooks = Vec::new();
            for routine in records(host, &agent_id)? {
                let trigger = routine.get("trigger").cloned().unwrap_or(Value::Null);
                if text(&trigger, "kind") != "webhook" || !shown(text(&routine, "id")) {
                    continue;
                }
                let mut hook = Map::new();
                hook.insert("routineId".into(), routine["id"].clone());
                hook.insert("name".into(), routine["name"].clone());
                hook.insert("active".into(), routine["active"].clone());
                hook.insert("eventType".into(), trigger.get("eventType").cloned().unwrap_or(Value::Null));
                hook.insert("filters".into(), trigger.get("filters").cloned().unwrap_or(Value::Null));
                hook.insert("url".into(), trigger.get("url").cloned().unwrap_or(Value::Null));
                if only.is_some() {
                    hook.insert("instruction".into(), routine["instruction"].clone());
                }
                hook.insert("lastRun".into(), last_run(host, &agent_id, text(&routine, "id"))?);
                hooks.push(Value::Object(hook));
            }
            out.insert("webhookRoutines".into(), Value::Array(hooks));
            Ok(Some(tool_result(&Value::Object(out))))
        }
        "create_routine" => {
            let args = arguments(
                raw,
                &["agentId", "name", "instruction", "schedule", "active", "timezone", "limitPolicy", "missedPolicy", "runIn"],
            )?;
            let agent_id = agent_arg(host, args, sender)?;
            let active = active_arg(args, json!(true))?;
            let timezone = match args.get("timezone") {
                None => new_routine_timezone(env, sender, turn_id),
                some => tool_string(some, "timezone", 128, "A routine timezone is required.")?,
            };
            let name = tool_string(args.get("name"), "name", limit("routineName"), "A routine name is required.")?;
            let key = js_trim(&name).to_lowercase();
            if let Some(existing) =
                routine_crud::list(host, &agent_id)?.into_iter().find(|routine| js_trim(text(routine, "name")).to_lowercase() == key)
            {
                return input(format!(
                    "Routine \"{}\" already exists with routineId {}. Call update_routine to change it instead of creating another.",
                    text(&existing, "name"),
                    text(&existing, "id")
                ));
            }
            let mut body = Map::new();
            body.insert("agentId".into(), json!(agent_id));
            body.insert("name".into(), json!(name));
            body.insert(
                "instruction".into(),
                json!(tool_string(args.get("instruction"), "instruction", limit("routineInstruction"), "A routine instruction is required.")?),
            );
            body.insert("active".into(), active);
            body.insert("timezone".into(), json!(timezone));
            body.insert("schedule".into(), tool_schedule(args.get("schedule"))?);
            assign(&mut body, policies(args)?);
            assign(&mut body, run_place(args)?);
            let options = routine_crud::options_for(host, mutation_options(env, &agent_id, sender, params), askers(env, sender, turn_id)?);
            Ok(Some(tool_result(&routine_crud::create(host, &Value::Object(body), &options)?)))
        }
        "create_webhook_routine" => {
            let args =
                arguments(raw, &["agentId", "name", "instruction", "eventType", "filters", "active", "limitPolicy", "runIn"])?;
            let agent_id = agent_arg(host, args, sender)?;
            webhook_tool(host, by_person)?;
            let active = active_arg(args, json!(true))?;
            let name = tool_string(args.get("name"), "name", limit("routineName"), "A routine name is required.")?;
            require_free_name(host, &agent_id, &name)?;
            let mut chosen = policies(args)?;
            chosen.remove("missedPolicy");
            let mut body = Map::new();
            body.insert("agentId".into(), json!(agent_id));
            body.insert("name".into(), json!(name));
            body.insert(
                "instruction".into(),
                json!(tool_string(args.get("instruction"), "instruction", limit("routineInstruction"), "A routine instruction is required.")?),
            );
            body.insert("active".into(), active);
            body.insert("timezone".into(), json!(new_routine_timezone(env, sender, turn_id)));
            let (event_type, filters) = webhook_trigger(args, None)?;
            body.insert("eventType".into(), event_type);
            body.insert("filters".into(), filters);
            assign(&mut body, chosen);
            assign(&mut body, run_place(args)?);
            let askers = askers(env, sender, turn_id)?;
            let routine = webhook_save(host, body).await?;
            note_webhook_askers(host, &routine, askers)?;
            let turn = (agent_id == sender).then_some(turn_id);
            let recorded = record_webhook_event(host, &agent_id, "created", &routine, turn);
            Ok(Some(tool_result(&webhook_result(&routine, recorded && turn.is_some(), false))))
        }
        "update_webhook_routine" => {
            let args = arguments(
                raw,
                &["agentId", "routineId", "name", "instruction", "eventType", "filters", "active", "limitPolicy", "runIn"],
            )?;
            let agent_id = agent_arg(host, args, sender)?;
            webhook_tool(host, by_person)?;
            let routine_id = tool_string(args.get("routineId"), "routineId", identifier, "routineId is required.")?;
            let Some(current) = record(host, &agent_id, &routine_id)?.filter(is_webhook) else {
                return input(format!(
                    "No webhook routine has routineId {routine_id}. The webhookRoutines of list_routines show their ids."
                ));
            };
            let active = active_arg(args, current["active"].clone())?;
            let name = match args.get("name") {
                None => text(&current, "name").to_string(),
                some => tool_string(some, "name", limit("routineName"), "A routine name is required.")?,
            };
            if js_trim(&name).to_lowercase() != js_trim(text(&current, "name")).to_lowercase() {
                require_free_name(host, &agent_id, &name)?;
            }
            let mut chosen = policies(args)?;
            chosen.remove("missedPolicy");
            let instruction = match args.get("instruction") {
                None => text(&current, "instruction").to_string(),
                some => tool_string(some, "instruction", limit("routineInstruction"), "A routine instruction is required.")?,
            };
            let mut body = Map::new();
            body.insert("routineId".into(), json!(routine_id));
            body.insert("agentId".into(), json!(agent_id));
            body.insert("name".into(), json!(name));
            body.insert("instruction".into(), json!(instruction));
            body.insert("active".into(), active);
            body.insert("timezone".into(), current["timezone"].clone());
            let (event_type, filters) = webhook_trigger(args, current.get("trigger"))?;
            body.insert("eventType".into(), event_type);
            body.insert("filters".into(), filters);
            assign(&mut body, chosen);
            assign(&mut body, run_place(args)?);
            let askers = askers(env, sender, turn_id)?;
            let changed = routine_crud::changes_instruction(&current, &instruction);
            let routine = webhook_save(host, body).await?;
            if changed {
                note_webhook_askers(host, &routine, askers)?;
            }
            let turn = (agent_id == sender).then_some(turn_id);
            let recorded = record_webhook_event(host, &agent_id, "updated", &routine, turn);
            Ok(Some(tool_result(&webhook_result(&routine, recorded && turn.is_some(), true))))
        }
        "update_routine" => {
            let args = arguments(
                raw,
                &["agentId", "routineId", "name", "instruction", "schedule", "active", "limitPolicy", "missedPolicy", "runIn"],
            )?;
            let mut chosen = policies(args)?;
            assign(&mut chosen, run_place(args)?);
            let agent_id = agent_arg(host, args, sender)?;
            let routine_id = tool_string(args.get("routineId"), "routineId", identifier, "routineId is required.")?;
            let mut body = Map::new();
            body.insert("agentId".into(), json!(agent_id));
            body.insert("routineId".into(), json!(routine_id));
            let mut has_update = !chosen.is_empty();
            assign(&mut body, chosen);
            if args.contains_key("name") {
                body.insert("name".into(), json!(tool_string(args.get("name"), "name", limit("routineName"), "A routine name is required.")?));
                has_update = true;
            }
            if args.contains_key("instruction") {
                body.insert(
                    "instruction".into(),
                    json!(tool_string(args.get("instruction"), "instruction", limit("routineInstruction"), "A routine instruction is required.")?),
                );
                has_update = true;
            }
            if let Some(active) = args.get("active") {
                if !active.is_boolean() {
                    return input("active must be a boolean.");
                }
                body.insert("active".into(), active.clone());
                has_update = true;
            }
            if args.contains_key("schedule") {
                body.insert("schedule".into(), tool_schedule(args.get("schedule"))?);
                has_update = true;
            }
            if !has_update {
                return input("At least one routine update is required.");
            }
            if is_webhook(&require_tool_routine(host, &agent_id, &routine_id)?) {
                return input(format!("Routine {routine_id} is a webhook routine. Use update_webhook_routine."));
            }
            let options = routine_crud::options_for(host, mutation_options(env, &agent_id, sender, params), askers(env, sender, turn_id)?);
            Ok(Some(tool_result(&routine_crud::update(host, &Value::Object(body), &options)?)))
        }
        "delete_routine" => {
            let args = arguments(raw, &["agentId", "routineId"])?;
            let agent_id = agent_arg(host, args, sender)?;
            let routine_id = tool_string(args.get("routineId"), "routineId", identifier, "routineId is required.")?;
            let target = json!({ "agentId": agent_id, "routineId": routine_id });
            if is_webhook(&require_tool_routine(host, &agent_id, &routine_id)?) {
                webhook_tool(host, by_person)?;
                super::app::call_local(host, "events:delete-routine", json!({ "owner": { "kind": "agent", "id": agent_id }, "id": routine_id }))
                    .await
                    .map_err(Input)?;
            } else {
                let options = if agent_id == sender { json!({ "turnId": turn_id }) } else { json!({}) };
                routine_crud::delete(host, &target, &options, false).await?;
            }
            Ok(Some(tool_result(&json!({ "deleted": true, "agentId": agent_id, "routineId": routine_id }))))
        }
        "test_routine" => {
            let args = arguments(raw, &["agentId", "routineId"])?;
            let agent_id = agent_arg(host, args, sender)?;
            let routine_id = tool_string(args.get("routineId"), "routineId", identifier, "routineId is required.")?;
            if is_webhook(&require_tool_routine(host, &agent_id, &routine_id)?) {
                return input(format!(
                    "Routine {routine_id} is a webhook routine. Only the user tests it, in Routines settings. Tell the user to do it there."
                ));
            }
            let target = json!({ "agentId": agent_id, "routineId": routine_id });
            Ok(Some(tool_result(&routine_crud::run_now(host, &target, "", "test", None, false).await?)))
        }
        _ => Ok(None),
    }
}

/// `routines.handleTool(params, agentId, requestedByPerson)`: `None` for a tool that is not a routine tool.
pub async fn handle_tool(
    env: &HostEnv,
    params: &Value,
    sender: &str,
    by_person: &dyn Fn() -> super::env::Res<bool>,
) -> Option<Value> {
    match run_tool(env, params, sender, by_person).await {
        Ok(value) => value,
        Err(Input(message)) => Some(tool_failure(&message)),
    }
}

/// `routines.listFor(agentId)`.
pub fn list_for(host: &Arc<AgentHost>, agent_id: &str) -> Vec<Value> {
    crate::routines::routines(host, |store| store.list(agent_id))
        .map(|list| {
            list.into_iter()
                .map(|mut routine| {
                    if let Some(map) = routine.as_object_mut()
                        && let Some(owner) = map.remove("ownerId")
                    {
                        map.insert("agentId".into(), owner);
                    }
                    routine
                })
                .collect()
        })
        .unwrap_or_default()
}

/// `routines.resumeAfterRunPause(pause, params)`.
pub fn resume_after_run_pause(env: &HostEnv, pause: &Value, params: &Value) -> String {
    let host = env.host();
    let (agent_id, routine_id) = (text(pause, "agentId"), text(pause, "routineId"));
    let current = crate::routines::routines(host, |store| store.get(agent_id, routine_id)).ok().flatten();
    let Some(current) = current else { return "kept".to_string() };
    if current.get("active") == Some(&Value::Bool(true)) || text(&current, "updatedAt") != text(pause, "updatedAt") {
        return "kept".to_string();
    }
    let options = mutation_options(env, agent_id, agent_id, params);
    match routine_crud::update(host, &json!({ "agentId": agent_id, "routineId": routine_id, "active": true }), &options) {
        Ok(_) => "resumed".to_string(),
        Err(error) => {
            tracing::warn!(error = %error.message, "A routine that a run paused could not be turned on again.");
            "failed".to_string()
        }
    }
}

/// `routines.notePausedByRun(agentId, routineId, scheduledFor)`.
pub fn note_paused_by_run(host: &Arc<AgentHost>, agent_id: &str, routine_id: &str, scheduled_for: &str) {
    let suffix = crate::files::random_uuid();
    if let Err(error) = crate::routines::routines(host, |store| store.mark_paused_by_run(routine_id, scheduled_for, &suffix)) {
        tracing::warn!(error = %error.message, "CodeBot could not keep why a run paused its routine.");
        return;
    }
    crate::routines::state_changed(host, agent_id);
}
