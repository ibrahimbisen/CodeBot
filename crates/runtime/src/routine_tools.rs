//! `RoutineScheduler.handleTool`: the routine tools of an agent (`list_routines`, `create_routine`, `update_routine`,
//! `delete_routine`, `test_routine`, `create_webhook_routine`, `update_webhook_routine`): argument checks, the calls
//! into the scheduler, and the JSON result the model reads. Replayed against the real `RoutineScheduler`
//! (`tests/routine_scheduler.rs`). The schedule check (`routineToolSchedule`, with its zod messages) is a port
//! (`tool_schedule`); every other check is here.
//!
//! Errors: a failure of the TS class `RoutineInputError` becomes a failure tool response; any other failure is returned
//! as `Err`. A port reports an input error by prefixing its message with [`INPUT_ERROR`].

use crate::js_text::{js_trim, utf16_len};
use crate::routine_extras::{DeleteOptions, delete_routine, test_routine};
use crate::routine_ops::{MutationOptions, create, mutate_with_conversation, require_known_agent, update};
use crate::routine_scheduler::{Res, RoutinePorts, queued_run_reason, skipped_runs, text};
use serde_json::{Map, Value, json};
use std::sync::OnceLock;

/// Marks the message of a `RoutineInputError` that a port returns.
pub const INPUT_ERROR: &str = "\u{1}input\u{1}";

const SKIPPED_WHILE_CLOSED: &str = "Skipped: CodeBot was closed at the scheduled time.";
const LIST_PREVIEW: usize = 1_000;

pub fn data() -> &'static Value {
    static DATA: OnceLock<Value> = OnceLock::new();
    DATA.get_or_init(|| serde_json::from_str(include_str!("data/routine-tools.json")).expect("routine tools data"))
}

enum E {
    Input(String),
    Op(String),
}
type T<V> = Result<V, E>;

impl From<String> for E {
    fn from(message: String) -> E {
        match message.strip_prefix(INPUT_ERROR) {
            Some(rest) => E::Input(rest.to_string()),
            None => E::Op(message),
        }
    }
}

/// Messages that the scheduler functions raise as `RoutineInputError` (`routineGone`, `routineWaitForAgent`, `routineDeletionBusy`).
fn op<V>(result: Res<V>) -> T<V> {
    result.map_err(|message| {
        let known = ["error.backend.routineGone", "error.backend.routineWaitForAgent", "error.backend.routineDeletionBusy"];
        if known.iter().any(|k| crate::routine_ops::data_text(k) == message) { E::Input(message) } else { E::from(message) }
    })
}

fn input<V>(message: impl Into<String>) -> T<V> {
    Err(E::Input(message.into()))
}

fn limit(key: &str) -> usize {
    data()["limits"][key].as_u64().unwrap() as usize
}

fn names(key: &str) -> Vec<&'static str> {
    data()[key].as_array().unwrap().iter().filter_map(Value::as_str).collect()
}

/// `routineToolArguments(value, allowedKeys)`.
fn arguments<'a>(value: &'a Value, allowed: &[&str]) -> T<&'a Map<String, Value>> {
    let Some(map) = value.as_object() else { return input("Routine tool arguments are required.") };
    if let Some(bad) = map.keys().find(|k| !allowed.contains(&k.as_str())) {
        return input(format!("Unexpected routine argument: {bad}."));
    }
    Ok(map)
}

/// `routineToolString(value, field, limit, requiredMessage)`: `undefined` is a missing key.
fn tool_string(value: Option<&Value>, field: &str, max: usize, required: &str) -> T<String> {
    let Some(s) = value.and_then(Value::as_str).filter(|s| !js_trim(s).is_empty()) else { return input(required) };
    if utf16_len(s) > max {
        return input(format!("{field} is too long."));
    }
    Ok(s.to_string())
}

fn agent_arg<P: RoutinePorts>(ports: &mut P, args: &Map<String, Value>, sender: &str) -> T<String> {
    let id = match args.get("agentId") {
        None => sender.to_string(),
        some => tool_string(some, "agentId", limit("identifier"), "agentId is required.")?,
    };
    // `#toolAgentId`: an unknown agent is an input error
    if let Err(message) = require_known_agent(ports, &id) {
        return input(message);
    }
    Ok(id)
}

fn is_bool(v: &Value) -> bool {
    v.is_boolean()
}

/// `routineToolPolicies(args)`.
fn policies(args: &Map<String, Value>) -> T<Map<String, Value>> {
    let mut out = Map::new();
    for (key, list_key, label) in [("limitPolicy", "limitPolicies", "limitPolicy"), ("missedPolicy", "missedPolicies", "missedPolicy")] {
        if let Some(v) = args.get(key) {
            let allowed = names(list_key);
            if !v.as_str().is_some_and(|s| allowed.contains(&s)) {
                return input(format!("{label} must be one of: {}.", allowed.join(", ")));
            }
            out.insert(key.into(), v.clone());
        }
    }
    Ok(out)
}

/// `routineToolRunPlace(args)`.
fn run_place(args: &Map<String, Value>) -> T<Map<String, Value>> {
    let mut out = Map::new();
    if let Some(v) = args.get("runIn") {
        let allowed = names("runPlaces");
        if !v.as_str().is_some_and(|s| allowed.contains(&s)) {
            return input(format!("runIn must be one of: {}.", allowed.join(", ")));
        }
        out.insert("runIn".into(), v.clone());
    }
    Ok(out)
}

fn is_event_filter(v: &Value) -> bool {
    let Some(o) = v.as_object() else { return false };
    let pointer_ok = o.get("pointer").and_then(Value::as_str).is_some_and(|p| {
        utf16_len(p) <= 2048 && (p.is_empty() || (p.starts_with('/') && !has_bad_tilde(p)))
    });
    let scalar = o.get("value").is_some_and(|x| x.is_null() || x.is_string() || x.is_boolean() || x.is_number());
    pointer_ok && scalar
}

/// `/~(?![01])/u`: a `~` that is not followed by 0 or 1.
fn has_bad_tilde(p: &str) -> bool {
    let chars: Vec<char> = p.chars().collect();
    chars.iter().enumerate().any(|(i, c)| *c == '~' && !matches!(chars.get(i + 1), Some('0' | '1')))
}

/// `webhookToolTrigger(args, current)`: `(eventType, filters)`.
fn webhook_trigger(args: &Map<String, Value>, current: Option<&Value>) -> T<(Value, Value)> {
    let event_type = args.get("eventType").cloned().unwrap_or_else(|| current.and_then(|c| c.get("eventType")).cloned().unwrap_or(Value::Null));
    let filters = args.get("filters").cloned().unwrap_or_else(|| current.and_then(|c| c.get("filters")).cloned().unwrap_or_else(|| json!([])));
    if !event_type.is_null() && !event_type.as_str().is_some_and(|s| !js_trim(s).is_empty()) {
        return input("eventType must be a non-empty string or null.");
    }
    if !filters.as_array().is_some_and(|l| l.iter().all(is_event_filter)) {
        return input("filters must be a list of { \"pointer\": JSON Pointer, \"value\": scalar }.");
    }
    let event_type = event_type.as_str().map_or(Value::Null, |s| json!(js_trim(s)));
    Ok((event_type, filters))
}

/// `routineListInstruction(instruction)`: entries to add to the routine object.
pub fn list_instruction(instruction: &str) -> Vec<(&'static str, Value)> {
    if utf16_len(instruction) <= LIST_PREVIEW {
        return vec![("instruction", json!(instruction))];
    }
    let units: Vec<u16> = instruction.encode_utf16().collect();
    let high_surrogate = (0xD800..=0xDBFF).contains(&units[LIST_PREVIEW - 1]);
    let end = if high_surrogate { LIST_PREVIEW - 1 } else { LIST_PREVIEW };
    vec![("instruction", json!(String::from_utf16_lossy(&units[..end]))), ("instructionTruncated", json!(true)), ("instructionLength", json!(units.len()))]
}

fn tool_result(value: &Value) -> Value {
    json!({ "success": true, "contentItems": [{ "type": "inputText", "text": serde_json::to_string(value).unwrap() }] })
}

fn tool_failure(message: &str) -> Value {
    json!({ "success": false, "contentItems": [{ "type": "inputText", "text": serde_json::to_string(&json!({ "error": message })).unwrap() }] })
}

/// `#lastRun`.
fn last_run<P: RoutinePorts>(ports: &mut P, agent_id: &str, routine_id: &str) -> T<Value> {
    let Some(run) = ports.latest_run(agent_id, routine_id)?.into_iter().next() else { return Ok(Value::Null) };
    let error = run.get("error").and_then(Value::as_str).filter(|e| !e.is_empty());
    let missed = run.get("missed").filter(|m| !m.is_null());
    let reason: Option<String> = if let Some(e) = error {
        Some(ports.redact_text(e))
    } else if missed.is_some() {
        Some(SKIPPED_WHILE_CLOSED.to_string())
    } else if text(&run, "status") == "queued"
        && let Some(delivery_id) = run.get("deliveryId").and_then(Value::as_str).filter(|d| !d.is_empty())
        && ports.delivery(delivery_id).is_some_and(|d| d.status == "queued")
    {
        ports.queue_hold(agent_id, delivery_id).map(|h| queued_run_reason(&h))
    } else {
        None
    };
    let mut o = Map::new();
    o.insert("status".into(), run["status"].clone());
    o.insert("at".into(), run["updatedAt"].clone());
    if let Some(m) = missed {
        o.insert("skipped".into(), skipped_runs(text(&run, "scheduledFor"), m));
    }
    if let Some(r) = reason.filter(|r| !r.is_empty()) {
        o.insert("reason".into(), json!(r));
    }
    Ok(Value::Object(o))
}

/// `#requireToolRoutine`.
fn require_tool_routine<P: RoutinePorts>(ports: &mut P, agent_id: &str, routine_id: &str) -> T<Value> {
    if let Some(r) = ports.get_record(agent_id, routine_id)? {
        return Ok(r);
    }
    let owner = ports.list_routines(agent_id)?.into_iter().find(|c| c.get("trigger").is_some_and(|t| text(t, "id") == routine_id));
    match owner {
        Some(o) => input(format!("{routine_id} is the trigger.id of routine \"{}\", not a routineId. Use its routineId {}.", text(&o, "name"), text(&o, "id"))),
        None => input(format!("No routine of agent {agent_id} has routineId {routine_id}. Call list_routines and use the id of the routine, not its trigger.id.")),
    }
}

fn require_free_name<P: RoutinePorts>(ports: &mut P, agent_id: &str, name: &str) -> T<()> {
    let key = js_trim(name).to_lowercase();
    let existing = ports.list_records(agent_id)?.into_iter().find(|r| js_trim(text(r, "name")).to_lowercase() == key);
    match existing {
        Some(e) => input(format!("Routine \"{}\" already exists with routineId {}. Choose another name.", text(&e, "name"), text(&e, "id"))),
        None => Ok(()),
    }
}

fn webhook_tool<P: RoutinePorts>(ports: &mut P, by_person: bool) -> T<()> {
    if !ports.has_webhook_writer() {
        return input("This server cannot create webhook routines.");
    }
    if !by_person {
        return input("Only a person's message, in your CodeBot chat or a thread they opened, can create, change or delete a webhook routine. Ask the user to request it there.");
    }
    Ok(())
}

fn mutation_options<P: RoutinePorts>(ports: &mut P, agent_id: &str, sender: &str, params: &Value) -> MutationOptions {
    if agent_id != sender {
        return MutationOptions::default();
    }
    let public = ports.public_thread_id(agent_id, text(params, "threadId"));
    let turn = Some(text(params, "turnId").to_string());
    if ports.is_task_thread(&public) {
        MutationOptions { no_conversation_event: false, turn_id: turn, side_thread_id: Some(public) }
    } else {
        MutationOptions { no_conversation_event: false, turn_id: turn, side_thread_id: None }
    }
}

fn active_arg(args: &Map<String, Value>, default: Value) -> T<Value> {
    let active = args.get("active").cloned().unwrap_or(default);
    if !is_bool(&active) {
        return input("active must be a boolean.");
    }
    Ok(active)
}

/// `#recordWebhookEvent`: false when the chat event could not be recorded.
fn record_webhook_event<P: RoutinePorts>(ports: &mut P, agent_id: &str, action: &str, routine: &Value, turn_id: Option<&str>) -> bool {
    let options = MutationOptions { no_conversation_event: false, turn_id: turn_id.map(str::to_string), side_thread_id: None };
    match mutate_with_conversation(ports, agent_id, action, &options, |_| Ok(routine.clone())) {
        Ok(_) => true,
        Err(error) => {
            ports.emit_error("routine_event_record_failed", &error, Some(agent_id));
            false
        }
    }
}

pub fn webhook_result(routine: &Value, card_in_chat: bool, updated: bool) -> Value {
    let w = &data()["webhook"];
    let trigger = routine.get("trigger").filter(|t| text(t, "kind") == "webhook");
    let url = trigger.and_then(|t| t.get("url")).filter(|u| !u.is_null()).cloned();
    let key = format!("WEBHOOK_SECRET_{}", text(routine, "id").replace('-', "").to_uppercase());
    let mut o = Map::new();
    o.insert("routineId".into(), routine["id"].clone());
    o.insert("name".into(), routine["name"].clone());
    o.insert("active".into(), routine["active"].clone());
    o.insert("eventType".into(), trigger.and_then(|t| t.get("eventType")).cloned().unwrap_or(Value::Null));
    o.insert("filters".into(), trigger.and_then(|t| t.get("filters")).cloned().unwrap_or_else(|| json!([])));
    o.insert("url".into(), url.clone().unwrap_or(Value::Null));
    if url.as_ref().and_then(Value::as_str).is_none_or(str::is_empty) {
        o.insert("urlPending".into(), w["urlPending"].clone());
    }
    o.insert("request".into(), w["request"].clone());
    let secret = if updated { "secretUpdated" } else if card_in_chat { "secretCard" } else { "secretPlain" };
    o.insert("secret".into(), w[secret].clone());
    o.insert("secretKey".into(), json!(w["secretKeyTemplate"].as_str().unwrap().replace("{key}", &key)));
    Value::Object(o)
}

fn assign(target: &mut Map<String, Value>, extra: Map<String, Value>) {
    for (k, v) in extra {
        target.insert(k, v);
    }
}

fn run_tool<P: RoutinePorts>(ports: &mut P, params: &Value, sender: &str, by_person: bool) -> T<Option<Value>> {
    let tool = text(params, "tool");
    let raw_args = params.get("arguments").unwrap_or(&Value::Null);
    let turn_id = text(params, "turnId");
    match tool {
        "list_routines" => {
            let args = arguments(raw_args, &["agentId", "routineId"])?;
            let agent_id = agent_arg(ports, args, sender)?;
            let only = match args.get("routineId") {
                None => None,
                some => {
                    let id = tool_string(some, "routineId", limit("identifier"), "routineId is required.")?;
                    Some(text(&require_tool_routine(ports, &agent_id, &id)?, "id").to_string())
                }
            };
            let shown = |id: &str| only.as_deref().is_none_or(|o| o == id);
            require_known_agent(ports, &agent_id)?;
            let mut routines = vec![];
            for routine in ports.list_routines(&agent_id)? {
                if !shown(text(&routine, "id")) {
                    continue;
                }
                let mut o = routine.as_object().cloned().unwrap_or_default();
                if only.is_none() {
                    for (k, v) in list_instruction(text(&routine, "instruction")) {
                        o.insert(k.into(), v);
                    }
                }
                o.insert("lastRun".into(), last_run(ports, &agent_id, text(&routine, "id"))?);
                routines.push(Value::Object(o));
            }
            let mut out = Map::new();
            let truncated = routines.iter().any(|r| r.get("instructionTruncated").is_some());
            out.insert("routines".into(), Value::Array(routines));
            if truncated {
                out.insert("truncatedInstructions".into(), data()["truncationNote"].clone());
            }
            let mut hooks = vec![];
            for routine in ports.list_records(&agent_id)? {
                let trigger = routine.get("trigger").cloned().unwrap_or(Value::Null);
                if text(&trigger, "kind") != "webhook" || !shown(text(&routine, "id")) {
                    continue;
                }
                let mut o = Map::new();
                o.insert("routineId".into(), routine["id"].clone());
                o.insert("name".into(), routine["name"].clone());
                o.insert("active".into(), routine["active"].clone());
                o.insert("eventType".into(), trigger.get("eventType").cloned().unwrap_or(Value::Null));
                o.insert("filters".into(), trigger.get("filters").cloned().unwrap_or(Value::Null));
                o.insert("url".into(), trigger.get("url").cloned().unwrap_or(Value::Null));
                if only.is_some() {
                    o.insert("instruction".into(), routine["instruction"].clone());
                }
                o.insert("lastRun".into(), last_run(ports, &agent_id, text(&routine, "id"))?);
                hooks.push(Value::Object(o));
            }
            out.insert("webhookRoutines".into(), Value::Array(hooks));
            Ok(Some(tool_result(&Value::Object(out))))
        }
        "create_routine" => {
            let args = arguments(raw_args, &["agentId", "name", "instruction", "schedule", "active", "timezone", "limitPolicy", "missedPolicy", "runIn"])?;
            let agent_id = agent_arg(ports, args, sender)?;
            let active = active_arg(args, json!(true))?;
            let timezone = match args.get("timezone") {
                None => match ports.turn_sender_timezone(sender, turn_id) {
                    Some(t) => t,
                    None => ports.default_timezone(),
                },
                some => tool_string(some, "timezone", 128, "A routine timezone is required.")?,
            };
            let name = tool_string(args.get("name"), "name", limit("routineName"), "A routine name is required.")?;
            let key = js_trim(&name).to_lowercase();
            require_known_agent(ports, &agent_id)?;
            if let Some(existing) = ports.list_routines(&agent_id)?.into_iter().find(|r| js_trim(text(r, "name")).to_lowercase() == key) {
                return input(format!("Routine \"{}\" already exists with routineId {}. Call update_routine to change it instead of creating another.", text(&existing, "name"), text(&existing, "id")));
            }
            let mut body = Map::new();
            body.insert("agentId".into(), json!(agent_id));
            body.insert("name".into(), json!(name));
            body.insert("instruction".into(), json!(tool_string(args.get("instruction"), "instruction", limit("routineInstruction"), "A routine instruction is required.")?));
            body.insert("active".into(), active);
            body.insert("timezone".into(), json!(timezone));
            body.insert("schedule".into(), ports.tool_schedule(args.get("schedule"))?);
            assign(&mut body, policies(args)?);
            assign(&mut body, run_place(args)?);
            let options = mutation_options(ports, &agent_id, sender, params);
            Ok(Some(tool_result(&op(create(ports, &Value::Object(body), &options))?)))
        }
        "create_webhook_routine" => {
            let args = arguments(raw_args, &["agentId", "name", "instruction", "eventType", "filters", "active", "limitPolicy", "runIn"])?;
            let agent_id = agent_arg(ports, args, sender)?;
            webhook_tool(ports, by_person)?;
            let active = active_arg(args, json!(true))?;
            let timezone = match ports.turn_sender_timezone(sender, turn_id) {
                Some(t) => t,
                None => ports.default_timezone(),
            };
            let name = tool_string(args.get("name"), "name", limit("routineName"), "A routine name is required.")?;
            require_free_name(ports, &agent_id, &name)?;
            let mut pol = policies(args)?;
            pol.remove("missedPolicy");
            let mut body = Map::new();
            body.insert("agentId".into(), json!(agent_id));
            body.insert("name".into(), json!(name));
            body.insert("instruction".into(), json!(tool_string(args.get("instruction"), "instruction", limit("routineInstruction"), "A routine instruction is required.")?));
            body.insert("active".into(), active);
            body.insert("timezone".into(), json!(timezone));
            let (event_type, filters) = webhook_trigger(args, None)?;
            body.insert("eventType".into(), event_type);
            body.insert("filters".into(), filters);
            assign(&mut body, pol);
            assign(&mut body, run_place(args)?);
            let routine = ports.webhook_save(&Value::Object(body))?;
            let turn = (agent_id == sender).then_some(turn_id);
            let recorded = record_webhook_event(ports, &agent_id, "created", &routine, turn);
            Ok(Some(tool_result(&webhook_result(&routine, recorded && turn.is_some(), false))))
        }
        "update_webhook_routine" => {
            let args = arguments(raw_args, &["agentId", "routineId", "name", "instruction", "eventType", "filters", "active", "limitPolicy", "runIn"])?;
            let agent_id = agent_arg(ports, args, sender)?;
            webhook_tool(ports, by_person)?;
            let routine_id = tool_string(args.get("routineId"), "routineId", limit("identifier"), "routineId is required.")?;
            let current = ports.get_record(&agent_id, &routine_id)?;
            let Some(current) = current.filter(|c| c.get("trigger").is_some_and(|t| text(t, "kind") == "webhook")) else {
                return input(format!("No webhook routine has routineId {routine_id}. The webhookRoutines of list_routines show their ids."));
            };
            let active = active_arg(args, current["active"].clone())?;
            let name = match args.get("name") {
                None => text(&current, "name").to_string(),
                some => tool_string(some, "name", limit("routineName"), "A routine name is required.")?,
            };
            if js_trim(&name).to_lowercase() != js_trim(text(&current, "name")).to_lowercase() {
                require_free_name(ports, &agent_id, &name)?;
            }
            let mut pol = policies(args)?;
            pol.remove("missedPolicy");
            let mut body = Map::new();
            body.insert("routineId".into(), json!(routine_id));
            body.insert("agentId".into(), json!(agent_id));
            body.insert("name".into(), json!(name));
            let instruction = match args.get("instruction") {
                None => text(&current, "instruction").to_string(),
                some => tool_string(some, "instruction", limit("routineInstruction"), "A routine instruction is required.")?,
            };
            body.insert("instruction".into(), json!(instruction));
            body.insert("active".into(), active);
            body.insert("timezone".into(), current["timezone"].clone());
            let (event_type, filters) = webhook_trigger(args, current.get("trigger"))?;
            body.insert("eventType".into(), event_type);
            body.insert("filters".into(), filters);
            assign(&mut body, pol);
            assign(&mut body, run_place(args)?);
            let routine = ports.webhook_save(&Value::Object(body))?;
            let turn = (agent_id == sender).then_some(turn_id);
            let recorded = record_webhook_event(ports, &agent_id, "updated", &routine, turn);
            Ok(Some(tool_result(&webhook_result(&routine, recorded && turn.is_some(), true))))
        }
        "update_routine" => {
            let args = arguments(raw_args, &["agentId", "routineId", "name", "instruction", "schedule", "active", "limitPolicy", "missedPolicy", "runIn"])?;
            let mut pol = policies(args)?;
            assign(&mut pol, run_place(args)?);
            let agent_id = agent_arg(ports, args, sender)?;
            let routine_id = tool_string(args.get("routineId"), "routineId", limit("identifier"), "routineId is required.")?;
            let mut body = Map::new();
            body.insert("agentId".into(), json!(agent_id));
            body.insert("routineId".into(), json!(routine_id));
            let mut has_update = !pol.is_empty();
            assign(&mut body, pol);
            if args.contains_key("name") {
                body.insert("name".into(), json!(tool_string(args.get("name"), "name", limit("routineName"), "A routine name is required.")?));
                has_update = true;
            }
            if args.contains_key("instruction") {
                body.insert("instruction".into(), json!(tool_string(args.get("instruction"), "instruction", limit("routineInstruction"), "A routine instruction is required.")?));
                has_update = true;
            }
            if let Some(active) = args.get("active") {
                if !is_bool(active) {
                    return input("active must be a boolean.");
                }
                body.insert("active".into(), active.clone());
                has_update = true;
            }
            if args.contains_key("schedule") {
                body.insert("schedule".into(), ports.tool_schedule(args.get("schedule"))?);
                has_update = true;
            }
            if !has_update {
                return input("At least one routine update is required.");
            }
            let record = require_tool_routine(ports, &agent_id, &routine_id)?;
            if record.get("trigger").is_some_and(|t| text(t, "kind") == "webhook") {
                return input(format!("Routine {routine_id} is a webhook routine. Use update_webhook_routine."));
            }
            let options = mutation_options(ports, &agent_id, sender, params);
            Ok(Some(tool_result(&op(update(ports, &Value::Object(body), &options))?)))
        }
        "delete_routine" => {
            let args = arguments(raw_args, &["agentId", "routineId"])?;
            let agent_id = agent_arg(ports, args, sender)?;
            let routine_id = tool_string(args.get("routineId"), "routineId", limit("identifier"), "routineId is required.")?;
            if require_tool_routine(ports, &agent_id, &routine_id)?.get("trigger").is_some_and(|t| text(t, "kind") == "webhook") {
                webhook_tool(ports, by_person)?;
                ports.webhook_delete(&agent_id, &routine_id)?;
            } else {
                let options = DeleteOptions { no_conversation_event: false, turn_id: (agent_id == sender).then(|| turn_id.to_string()), webhook: false };
                op(delete_routine(ports, &agent_id, &routine_id, &options))?;
            }
            Ok(Some(tool_result(&json!({ "deleted": true, "agentId": agent_id, "routineId": routine_id }))))
        }
        "test_routine" => {
            let args = arguments(raw_args, &["agentId", "routineId"])?;
            let agent_id = agent_arg(ports, args, sender)?;
            let routine_id = tool_string(args.get("routineId"), "routineId", limit("identifier"), "routineId is required.")?;
            if require_tool_routine(ports, &agent_id, &routine_id)?.get("trigger").is_some_and(|t| text(t, "kind") == "webhook") {
                return input(format!("Routine {routine_id} is a webhook routine. Only the user tests it, in Routines settings. Tell the user to do it there."));
            }
            Ok(Some(tool_result(&op(test_routine(ports, &agent_id, &routine_id, false))?)))
        }
        _ => Ok(None),
    }
}

/// `handleTool(params, senderAgentId, requestedByPerson)`: `Ok(None)` for a tool that is not a routine tool.
pub fn handle_tool<P: RoutinePorts>(ports: &mut P, params: &Value, sender_agent_id: &str, requested_by_person: bool) -> Res<Option<Value>> {
    match run_tool(ports, params, sender_agent_id, requested_by_person) {
        Ok(v) => Ok(v),
        Err(E::Input(message)) => Ok(Some(tool_failure(&message))),
        Err(E::Op(message)) => Err(message),
    }
}
