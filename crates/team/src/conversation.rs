//! The conversation snapshot codec of `agent-tasks-v1.ts` (`conversation`), the thread search page of
//! `thread-message-search-v1.ts` (`page`) and the released schedule check of `routines-once-v1.ts`.
//! They run the provider-aware projections (`v1_http.rs`) plus the marks re-attached by
//! `conversation-exchange-v7.ts`, `conversation-plan-v4.ts` and `conversation-sender-v5.ts`.

use serde_json::{Map, Value};

use crate::error::ProtocolError;
use crate::v1_adapter::{to_current_agent_keys, to_wire_agent_keys};
use crate::v1_http::{bounded, conversation_search, conversation_snapshot, ident, project_conversation, project_conversation_search};

type Obj = Map<String, Value>;
type Res = Result<Value, ProtocolError>;

fn err(message: &str) -> ProtocolError {
    ProtocolError::new(message)
}

/// The messages of the source in the order of the TypeScript spread: `messages`, then the values of `references`.
fn source_messages(source: &Obj) -> Vec<&Value> {
    let mut all: Vec<&Value> = Vec::new();
    if let Some(Value::Array(messages)) = source.get("messages") {
        all.extend(messages.iter());
    }
    if let Some(Value::Object(references)) = source.get("references") {
        all.extend(references.values());
    }
    all
}

/// Applies `transform` to every message of the projected conversation (`messages` and `references`).
fn map_messages(projected: &Obj, transform: impl Fn(&Value) -> Value) -> Value {
    let mut result = projected.clone();
    if let Some(Value::Array(messages)) = result.get("messages") {
        let mapped = messages.iter().map(&transform).collect();
        result.insert("messages".into(), Value::Array(mapped));
    }
    if let Some(Value::Object(references)) = result.get("references") {
        let mapped: Obj = references.iter().map(|(id, message)| (id.clone(), transform(message))).collect();
        result.insert("references".into(), Value::Object(mapped));
    }
    Value::Object(result)
}

/// `withExchangeExpectsReply`.
pub(crate) fn with_exchange_expects_reply(projected: &Value, source: &Value) -> Result<Value, ProtocolError> {
    let (Value::Object(projected_map), Value::Object(source_map)) = (projected, source) else { return Ok(projected.clone()) };
    let mut marks: Vec<(String, Value)> = Vec::new();
    for message in source_messages(source_map) {
        let Some(exchange) = message.get("exchange").filter(|e| e.is_object()) else { continue };
        if !message.is_object() {
            continue;
        }
        let Some(mark) = exchange.get("expectsReply") else { continue };
        if !mark.is_boolean() {
            return Err(err("Invalid exchange reply mark."));
        }
        if let Some(id) = message.get("id").and_then(Value::as_str) {
            set_mark(&mut marks, id, mark.clone());
        }
    }
    if marks.is_empty() {
        return Ok(projected.clone());
    }
    Ok(map_messages(projected_map, |message| {
        let Value::Object(fields) = message else { return message.clone() };
        let Some(id) = fields.get("id").and_then(Value::as_str) else { return message.clone() };
        let Some(Value::Object(exchange)) = fields.get("exchange") else { return message.clone() };
        let Some((_, mark)) = marks.iter().find(|(known, _)| known == id) else { return message.clone() };
        let mut exchange = exchange.clone();
        exchange.insert("expectsReply".into(), mark.clone());
        let mut copy = fields.clone();
        copy.insert("exchange".into(), Value::Object(exchange));
        Value::Object(copy)
    }))
}

fn set_mark(marks: &mut Vec<(String, Value)>, id: &str, mark: Value) {
    match marks.iter_mut().find(|(known, _)| known == id) {
        Some(entry) => entry.1 = mark,
        None => marks.push((id.to_string(), mark)),
    }
}

/// `isConversationPlan` of `ipc-conversation-plan.ts`.
pub(crate) fn is_conversation_plan(value: &Value) -> bool {
    let Value::Object(plan) = value else { return false };
    let explanation_ok = match plan.get("explanation") {
        Some(Value::Null) => true,
        other => bounded(other, 2_000),
    };
    explanation_ok
        && matches!(plan.get("steps"), Some(Value::Array(steps)) if steps.len() <= 100 && steps.iter().all(|step| {
            let Value::Object(step) = step else { return false };
            ident(step.get("id"))
                && bounded(step.get("text"), 2_000)
                && (step.get("activeText").is_none() || bounded(step.get("activeText"), 2_000))
                && matches!(step.get("status").and_then(Value::as_str), Some("pending" | "inProgress" | "completed"))
        }))
}

/// `withConversationPlans`.
pub(crate) fn with_conversation_plans(projected: &Value, source: &Value) -> Result<Value, ProtocolError> {
    let (Value::Object(projected_map), Value::Object(source_map)) = (projected, source) else { return Ok(projected.clone()) };
    let mut plans: Vec<(String, Value)> = Vec::new();
    for message in source_messages(source_map) {
        let Value::Object(fields) = message else { continue };
        let Some(plan) = fields.get("plan") else { continue };
        if !is_conversation_plan(plan) {
            return Err(err("Invalid conversation plan."));
        }
        if let Some(id) = fields.get("id").and_then(Value::as_str) {
            set_mark(&mut plans, id, plan.clone());
        }
    }
    if plans.is_empty() {
        return Ok(projected.clone());
    }
    Ok(map_messages(projected_map, |message| {
        let Value::Object(fields) = message else { return message.clone() };
        let Some(id) = fields.get("id").and_then(Value::as_str) else { return message.clone() };
        let Some((_, plan)) = plans.iter().find(|(known, _)| known == id) else { return message.clone() };
        let mut copy = fields.clone();
        copy.insert("plan".into(), plan.clone());
        Value::Object(copy)
    }))
}

/// `isConversationMessageSender`.
fn is_sender(value: &Value) -> bool {
    value.is_object() && ident(value.get("id")) && bounded(value.get("name"), 120)
}

/// `withConversationSenders`.
pub(crate) fn with_conversation_senders(projected: &Value, source: &Value) -> Result<Value, ProtocolError> {
    let (Value::Object(projected_map), Value::Object(source_map)) = (projected, source) else { return Ok(projected.clone()) };
    let mut senders: Vec<(String, Value)> = Vec::new();
    for message in source_messages(source_map) {
        let Value::Object(fields) = message else { continue };
        let Some(sender) = fields.get("senderMember") else { continue };
        if !is_sender(sender) {
            return Err(err("Invalid conversation sender."));
        }
        if let Some(id) = fields.get("id").and_then(Value::as_str) {
            let mut member = Obj::new();
            member.insert("id".into(), sender["id"].clone());
            member.insert("name".into(), sender["name"].clone());
            set_mark(&mut senders, id, Value::Object(member));
        }
    }
    if senders.is_empty() {
        return Ok(projected.clone());
    }
    Ok(map_messages(projected_map, |message| {
        let Value::Object(fields) = message else { return message.clone() };
        let Some(id) = fields.get("id").and_then(Value::as_str) else { return message.clone() };
        let Some((_, sender)) = senders.iter().find(|(known, _)| known == id) else { return message.clone() };
        let mut copy = fields.clone();
        copy.insert("senderMember".into(), sender.clone());
        Value::Object(copy)
    }))
}

/// `conversation` of `agent-tasks-v1.ts` (also the `conversation` leaf of read-older and read-thread).
pub fn agent_task_conversation(value: Option<&Value>) -> Res {
    let bad = || err("Invalid agent task conversation.");
    let Some(input @ Value::Object(_)) = value else { return Err(bad()) };
    let wire = to_wire_agent_keys(input);
    if !conversation_snapshot(Some(&wire)) {
        return Err(bad());
    }
    let projected = project_conversation(&wire, false, false);
    let marked = with_exchange_expects_reply(&projected, &wire)?;
    let planned = with_conversation_plans(&marked, &wire)?;
    let sent = with_conversation_senders(&planned, &wire)?;
    let carded = crate::marks::with_conversation_subagents(&sent, &wire)?;
    Ok(to_current_agent_keys(&carded))
}

/// `page` of `thread-message-search-v1.ts`.
pub fn thread_search_page(value: Option<&Value>) -> Res {
    let bad = || err("Invalid thread message search page.");
    let Some(input @ Value::Object(map)) = value else { return Err(bad()) };
    let Some(Value::Array(results)) = map.get("results") else { return Err(bad()) };
    if results.len() > 100 {
        return Err(bad());
    }
    let mut task_ids: Vec<Value> = Vec::new();
    for result in results {
        let task_id = result.get("taskId");
        let is_null = matches!(task_id, Some(Value::Null));
        if !is_null && !ident(task_id) {
            return Err(err("Invalid thread message search task."));
        }
        task_ids.push(task_id.cloned().unwrap_or(Value::Null));
    }
    let wire = to_wire_agent_keys(input);
    if !conversation_search(Some(&wire)) {
        return Err(bad());
    }
    let Value::Object(mut projected) = project_conversation_search(&wire) else { return Err(bad()) };
    let rows: Vec<Value> = match projected.get("results") {
        Some(Value::Array(rows)) => rows
            .iter()
            .enumerate()
            .map(|(index, row)| match row {
                Value::Object(fields) => {
                    let mut copy = fields.clone();
                    copy.insert("taskId".into(), task_ids.get(index).cloned().unwrap_or(Value::Null));
                    Value::Object(copy)
                }
                other => other.clone(),
            })
            .collect(),
        _ => Vec::new(),
    };
    projected.insert("results".into(), Value::Array(rows));
    Ok(to_current_agent_keys(&Value::Object(projected)))
}

/// `releasedSchedule` of `routines-once-v1.ts`: the v1 request decoder runs on a fixed routine around the schedule.
pub fn released_schedule(value: Option<&Value>) -> Res {
    let mut body = Obj::new();
    body.insert("botId".into(), "channel".into());
    body.insert("name".into(), "routine".into());
    body.insert("instruction".into(), "routine".into());
    body.insert("active".into(), true.into());
    body.insert("timezone".into(), "UTC".into());
    if let Some(schedule) = value {
        body.insert("schedule".into(), schedule.clone());
    }
    let projected = crate::v1_http::decode_request("POST", "/v1/agents/channel/routines", &Value::Object(body))?;
    Ok(projected.get("schedule").cloned().unwrap_or(Value::Null))
}
