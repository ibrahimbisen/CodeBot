//! The conversation messages of a provider's history: `messagesFromThreadItems`, `threadTurnBaseTime`,
//! `promptMessage`, `incomingAgentExchange`, `teammateMessage` and `mergeProviderHistoryMessages` (with the Claude
//! reconcile) of `src/backend/conversation-snapshots.ts`, over JSON thread items and messages.
//!
//! The delivery lookups are callbacks (`findDelivery(deliveryId)` and `findMessageDelivery(messageId)` give a
//! `DeliveryContext` `{delivery, channelId?, senderTaskId?}` or `None`), called in the TypeScript order. A field that
//! TypeScript leaves `undefined` is left out. Replayed against the TypeScript functions in `tests/history_import.rs`.
//!
//! Owner: AGENT-ENGINES.
use codebot_runtime::display_references::{DisplayOptions, display_message_references};
use codebot_runtime::js_text::{js_trim, js_trim_end, utf16_len};
use codebot_runtime::prompts::teammate_prompts;
use codebot_runtime::quiet_runs::ROUTINE_QUIET_ANSWER_ITEM_TYPE;
use codebot_runtime::redaction::Redactor;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

/// `AGENT_EXCHANGE_ITEM_TYPE` of `@codebot/contracts/ipc`.
pub const AGENT_EXCHANGE_ITEM_TYPE: &str = "agent-exchange";
const REALTIME_DELEGATION: &str = "<realtime_delegation>";
const LOST_BACKGROUND_WORK_TAG: &str = "codebot_lost_background_work";

/// A delivery lookup: the `DeliveryContext` of an id, or `None`.
pub type FindDelivery<'a> = dyn FnMut(&str) -> Option<Value> + 'a;

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// `value ?? fallback` for a field: a missing or null field is nullish.
fn present<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.get(key).filter(|value| !value.is_null())
}

/// JavaScript truthiness of a field.
fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|n| n != 0.0 && !n.is_nan()),
        Some(Value::String(text)) => !text.is_empty(),
        Some(_) => true,
    }
}

/// Sets `key` unless `value` is `undefined` (`None`).
fn put(record: &mut Map<String, Value>, key: &str, value: Option<Value>) {
    if let Some(value) = value {
        record.insert(key.into(), value);
    }
}

/// `new Date(ms).toISOString()` (the time value is cut to whole milliseconds, as `TimeClip` does).
fn iso(ms: f64) -> String {
    codebot_db::schema::iso_from_millis(ms.trunc() as i64)
}

/// `normalizeCompletionStatus(status)`.
pub fn normalize_completion_status(status: &str) -> &'static str {
    match status {
        "failed" => "failed",
        "interrupted" => "interrupted",
        _ => "completed",
    }
}

/// `threadTurnBaseTime(turn, items, findDelivery)`: the time of the turn's first delivery, else the turn's start (in
/// seconds), else `now_ms` (`Date.now()`).
pub fn thread_turn_base_time(turn: &Value, items: &[Value], find_delivery: &mut FindDelivery<'_>, now_ms: f64) -> f64 {
    let first = items.iter().find(|item| text(item, "type") == Some("userMessage") && item.get("clientId").is_some_and(Value::is_string));
    let delivery_time = first
        .and_then(|item| text(item, "clientId"))
        .filter(|id| !id.is_empty())
        .and_then(&mut *find_delivery)
        .and_then(|context| context.get("delivery").and_then(|delivery| text(delivery, "createdAt")).map(parse_date))
        .unwrap_or(f64::NAN);
    if delivery_time.is_finite() {
        return delivery_time;
    }
    let started = turn.get("startedAt").and_then(Value::as_f64).map_or(f64::NAN, |seconds| seconds * 1_000.0);
    if started.is_finite() { started } else { now_ms }
}

/// `Date.parse(text)` (`NaN` for a text that is no date).
fn parse_date(text: &str) -> f64 {
    codebot_runtime::turn_lifecycle::util::date_parse(text).map_or(f64::NAN, |ms| ms as f64)
}

/// `messagesFromThreadItems(agentId, turn, items, itemOffset, findDelivery, findMessageDelivery)`; `turn` is
/// `{id, status?, startedAt?, baseTime?}`.
#[allow(clippy::too_many_arguments)]
pub fn messages_from_thread_items(
    redactor: &Redactor,
    agent_id: &str,
    turn: &Value,
    items: &[Value],
    item_offset: i64,
    find_delivery: &mut FindDelivery<'_>,
    find_message_delivery: &mut FindDelivery<'_>,
    now_ms: f64,
) -> Vec<Value> {
    let base_time = match turn.get("baseTime").and_then(Value::as_f64) {
        Some(base) => base,
        None => thread_turn_base_time(turn, items, find_delivery, now_ms),
    };
    let turn_id = turn.get("id").cloned().unwrap_or(Value::Null);
    let turn_status = text(turn, "status");
    let mut messages = Vec::new();
    for (page_index, item) in items.iter().enumerate() {
        let item_index = item_offset + page_index as i64;
        let created_at = iso(base_time + item_index as f64);
        let kind = text(item, "type");
        let id = text(item, "id");
        if kind == Some("userMessage")
            && let Some(id) = id
        {
            let parts: Vec<&str> = item
                .get("content")
                .and_then(Value::as_array)
                .map(|parts| {
                    parts.iter().filter(|part| text(part, "type") == Some("text")).filter_map(|part| text(part, "text")).collect()
                })
                .unwrap_or_default();
            let joined = parts.join("\n");
            let client = item.get("clientId").filter(|id| truthy(Some(id))).and_then(Value::as_str);
            let delivery = client.and_then(&mut *find_delivery);
            if !joined.is_empty() {
                let row = json!({ "id": id, "turnId": turn_id, "text": joined, "createdAt": created_at });
                if let Some(delivery) = delivery {
                    messages.push(prompt_message(Some(&delivery), &row));
                } else if !joined.trim_start_matches(codebot_runtime::js_text::is_js_space).starts_with(REALTIME_DELEGATION) {
                    let teammates: Vec<(Value, Option<Value>)> = teammate_prompts(&joined)
                        .into_iter()
                        .map(|teammate| {
                            let found = find_message_delivery(text(&teammate, "messageId").unwrap_or_default());
                            (teammate, found)
                        })
                        .collect();
                    let from_teammates = !teammates.is_empty()
                        && teammates.iter().all(|(teammate, found)| match found {
                            None => true,
                            Some(found) => is_teammate_prompt_of(redactor, teammate, &prompt_message(Some(found), &row)),
                        });
                    if !from_teammates {
                        messages.push(prompt_message(None, &row));
                    } else {
                        for (index, (teammate, found)) in teammates.iter().enumerate() {
                            messages.push(match found {
                                Some(found) => prompt_message(Some(found), &row),
                                None => {
                                    let message_id = text(teammate, "messageId").unwrap_or_default();
                                    let id = if index == 0 { id.to_string() } else { format!("{id}:{message_id}") };
                                    teammate_message(agent_id, teammate, &json!({ "id": id, "turnId": turn_id, "createdAt": created_at }))
                                }
                            });
                        }
                    }
                }
            }
        }
        if kind == Some("agentMessage")
            && let Some(id) = id
            && truthy(item.get("text"))
        {
            messages.push(json!({
                "id": id,
                "turnId": turn_id,
                "author": "assistant",
                "text": item["text"],
                "createdAt": created_at,
                "status": normalize_completion_status(turn_status.unwrap_or("completed")),
                "itemType": text(item, "phase").unwrap_or("agentMessage"),
            }));
        }
        if matches!(kind, Some("image_generation_call" | "imageGeneration"))
            && let Some(id) = id
        {
            let provider_status = text(item, "status").or(turn_status);
            let failure = image_generation_failure(item);
            let mut info = Map::new();
            let prompt = text(item, "revisedPrompt").or_else(|| text(item, "revised_prompt")).or_else(|| text(item, "prompt"));
            put(&mut info, "prompt", prompt.map(|prompt| json!(prompt)));
            info.insert("resolution".into(), json!(text(item, "resolution").unwrap_or_default()));
            info.insert("aspectRatio".into(), json!(image_generation_aspect_ratio(item).unwrap_or("square")));
            put(&mut info, "error", failure.filter(|failure| !failure.is_empty()).map(Value::String));
            messages.push(json!({
                "id": id,
                "turnId": turn_id,
                "author": "assistant",
                "text": "",
                "createdAt": created_at,
                "status": media_status(provider_status),
                "itemType": "image_generation",
                "imageGeneration": info,
            }));
        }
        if kind == Some("videoGeneration")
            && let Some(id) = id
        {
            let provider_status = text(item, "status").or(turn_status);
            let failure = image_generation_failure(item);
            let mut info = Map::new();
            put(&mut info, "prompt", text(item, "prompt").map(|prompt| json!(prompt)));
            info.insert("aspectRatio".into(), json!(image_generation_aspect_ratio(item).unwrap_or("landscape")));
            put(&mut info, "durationSeconds", item.get("duration").filter(|d| d.as_f64().is_some_and(|d| d > 0.0)).cloned());
            put(&mut info, "resolution", text(item, "resolution").filter(|r| utf16_len(r) <= 40).map(|r| json!(r)));
            put(&mut info, "error", failure.filter(|failure| !failure.is_empty()).map(Value::String));
            messages.push(json!({
                "id": id,
                "turnId": turn_id,
                "author": "assistant",
                "text": "",
                "createdAt": created_at,
                "status": media_status(provider_status),
                "itemType": "video_generation",
                "videoGeneration": info,
            }));
        }
    }
    messages
}

fn media_status(provider_status: Option<&str>) -> &'static str {
    match provider_status {
        Some("failed") => "failed",
        Some("interrupted") => "interrupted",
        _ => "completed",
    }
}

/// `imageGenerationAspectRatio(item)`: `item.aspectRatio ?? item.aspect_ratio` when it is a known ratio.
fn image_generation_aspect_ratio(item: &Value) -> Option<&str> {
    let value = present(item, "aspectRatio").or_else(|| item.get("aspect_ratio"))?;
    value.as_str().filter(|ratio| matches!(*ratio, "square" | "portrait" | "landscape"))
}

/// `imageGenerationFailure(item)`: `failure.message ?? error ?? failure` (texts only).
fn image_generation_failure(item: &Value) -> Option<String> {
    let failure = item.get("failure").filter(|failure| failure.is_object());
    failure
        .and_then(|failure| text(failure, "message"))
        .or_else(|| text(item, "error"))
        .or_else(|| text(item, "failure"))
        .map(str::to_string)
}

/// `promptMessage(context, row)`: the message of a prompt (`row` is `{id, turnId, text, createdAt}`), from its delivery
/// when there is one.
pub fn prompt_message(context: Option<&Value>, row: &Value) -> Value {
    let delivery = context.and_then(|context| context.get("delivery")).filter(|delivery| delivery.is_object());
    let sender = delivery.and_then(|delivery| delivery.get("sender"));
    let agent_sender = sender.and_then(|sender| text(sender, "kind")) == Some("agent");
    let from = |key: &str| delivery.and_then(|delivery| delivery.get(key)).cloned();
    let mut message = Map::new();
    message.insert("id".into(), delivery.and_then(|delivery| present(delivery, "id")).or_else(|| row.get("id")).cloned().unwrap_or(Value::Null));
    message.insert("turnId".into(), row.get("turnId").cloned().unwrap_or(Value::Null));
    let author = if agent_sender { "agent" } else { "user" };
    message.insert("author".into(), json!(author));
    message.insert("source".into(), json!(author));
    if agent_sender {
        put(&mut message, "senderAgentId", sender.and_then(|sender| sender.get("agentId")).cloned());
    }
    put(&mut message, "replyToMessageId", from("replyToMessageId"));
    put(&mut message, "attachments", from("attachments"));
    if let Some(delivery) = delivery {
        let mut summary = Map::new();
        for key in ["id", "status", "position"] {
            put(&mut summary, key, delivery.get(key).cloned());
        }
        message.insert("delivery".into(), Value::Object(summary));
    }
    message.insert("text".into(), delivery.and_then(|delivery| present(delivery, "text")).or_else(|| row.get("text")).cloned().unwrap_or(Value::Null));
    message.insert(
        "createdAt".into(),
        delivery.and_then(|delivery| present(delivery, "createdAt")).or_else(|| row.get("createdAt")).cloned().unwrap_or(Value::Null),
    );
    message.insert("status".into(), json!("completed"));
    if agent_sender && let Some(delivery) = delivery {
        let sender_agent = sender.and_then(|sender| text(sender, "agentId")).unwrap_or_default();
        let sender_task = context.and_then(|context| text(context, "senderTaskId"));
        message.insert("itemType".into(), json!(AGENT_EXCHANGE_ITEM_TYPE));
        message.insert("exchange".into(), incoming_agent_exchange(delivery, sender_agent, sender_task));
    }
    Value::Object(message)
}

/// `incomingAgentExchange(delivery, senderAgentId, senderTaskId)`.
pub fn incoming_agent_exchange(delivery: &Value, sender_agent_id: &str, sender_task_id: Option<&str>) -> Value {
    let mut exchange = Map::new();
    exchange.insert("direction".into(), json!("incoming"));
    put(&mut exchange, "messageId", delivery.get("messageId").cloned());
    exchange.insert("senderAgentId".into(), json!(sender_agent_id));
    exchange.insert("recipientAgentIds".into(), json!([delivery.get("recipientAgentId").cloned().unwrap_or(Value::Null)]));
    put(&mut exchange, "replyToMessageId", delivery.get("replyToMessageId").cloned());
    exchange.insert("deliveries".into(), json!([]));
    if delivery.get("expectsReply") == Some(&Value::Bool(false)) {
        exchange.insert("expectsReply".into(), json!(false));
    }
    if let Some(task) = sender_task_id.filter(|task| !task.is_empty()) {
        exchange.insert("senderTaskId".into(), json!(task));
    }
    put(&mut exchange, "peers", delivery.get("peers").cloned());
    Value::Object(exchange)
}

/// `teammateMessage(recipientAgentId, teammate, row)`: a teammate's message found in a prompt with no delivery (`row` is
/// `{id, turnId, createdAt}`).
fn teammate_message(recipient_agent_id: &str, teammate: &Value, row: &Value) -> Value {
    let mut exchange = Map::new();
    exchange.insert("direction".into(), json!("incoming"));
    put(&mut exchange, "messageId", teammate.get("messageId").cloned());
    put(&mut exchange, "senderAgentId", teammate.get("senderAgentId").cloned());
    exchange.insert("recipientAgentIds".into(), json!([recipient_agent_id]));
    put(&mut exchange, "replyToMessageId", teammate.get("replyToMessageId").cloned());
    exchange.insert("deliveries".into(), json!([]));
    if !truthy(teammate.get("expectsReply")) {
        exchange.insert("expectsReply".into(), json!(false));
    }
    let mut message = row.as_object().cloned().unwrap_or_default();
    message.insert("author".into(), json!("agent"));
    message.insert("source".into(), json!("agent"));
    put(&mut message, "senderAgentId", teammate.get("senderAgentId").cloned());
    put(&mut message, "replyToMessageId", teammate.get("replyToMessageId").cloned());
    message.insert("exchange".into(), Value::Object(exchange));
    message.insert("text".into(), teammate.get("text").cloned().unwrap_or(Value::Null));
    message.insert("status".into(), json!("completed"));
    message.insert("itemType".into(), json!(AGENT_EXCHANGE_ITEM_TYPE));
    Value::Object(message)
}

/// `isTeammatePromptOf(teammate, message)`.
fn is_teammate_prompt_of(redactor: &Redactor, teammate: &Value, message: &Value) -> bool {
    if message.get("senderAgentId").is_none() || message.get("senderAgentId") != teammate.get("senderAgentId") {
        return false;
    }
    let attachments: Vec<(String, String)> = message
        .get("attachments")
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(|a| Some((text(a, "id")?.to_string(), text(a, "name")?.to_string()))).collect())
        .unwrap_or_default();
    let shown = display_message_references(redactor, text(message, "text").unwrap_or_default(), &attachments, &HashMap::new(), &DisplayOptions::default());
    Some(js_trim_end(&shown)) == text(teammate, "text")
}

// ---------------------------------------------------------------- merging with the stored messages

/// `mergeProviderHistoryMessages(stored, imported, provider)`.
pub fn merge_provider_history_messages(stored: &[Value], imported: &[Value], provider: Option<&str>) -> Vec<Value> {
    if provider == Some("claude") {
        let kept: Vec<Value> = stored.iter().filter(|message| !is_stored_claude_notice(message)).cloned().collect();
        let reconciled = reconcile_claude_history_messages(&kept, imported);
        return merge_conversation_messages(&kept, &reconciled);
    }
    let imported_ids: HashSet<String> = imported.iter().map(id_key).collect();
    let imported_assistant: HashSet<String> =
        imported.iter().filter(|message| is_provider_assistant_message(message)).map(provider_message_identity).collect();
    let reconciled: Vec<Value> = stored
        .iter()
        .filter(|message| {
            imported_ids.contains(&id_key(message))
                || !is_provider_assistant_message(message)
                || !imported_assistant.contains(&provider_message_identity(message))
        })
        .cloned()
        .collect();
    merge_conversation_messages(&reconciled, imported)
}

/// `mergeConversationMessages(stored, live)`, through the host's `mergeConversationSnapshots`.
fn merge_conversation_messages(stored: &[Value], live: &[Value]) -> Vec<Value> {
    let merged = crate::conversation::merge_conversation_snapshots(&json!({ "messages": stored }), &json!({ "messages": live }));
    merged.get("messages").and_then(Value::as_array).cloned().unwrap_or_default()
}

/// The `Map` key of a message id.
fn id_key(message: &Value) -> String {
    match message.get("id") {
        Some(Value::String(id)) => id.clone(),
        Some(other) => other.to_string(),
        None => "undefined".into(),
    }
}

fn message_text(message: &Value) -> &str {
    text(message, "text").unwrap_or_default()
}

fn assistant(message: &Value) -> bool {
    text(message, "author") == Some("assistant")
}

fn is_claude_reasoning(message: &Value) -> bool {
    assistant(message) && text(message, "itemType") == Some("commentary") && text(message, "id").is_some_and(|id| id.ends_with(":reasoning"))
}

fn is_claude_narration(message: &Value) -> bool {
    assistant(message) && text(message, "itemType") == Some("commentary") && truthy(message.get("turnId")) && !is_claude_reasoning(message)
}

fn is_claude_answer(message: &Value) -> bool {
    assistant(message) && matches!(text(message, "itemType"), Some(kind) if kind == "agentMessage" || kind == ROUTINE_QUIET_ANSWER_ITEM_TYPE)
}

/// `isClaudeLocalCommand(text)`: `/^<(?:command-name|local-command-stdout|local-command-stderr)>/` after the leading
/// white space.
fn is_claude_local_command(text: &str) -> bool {
    let start = text.trim_start_matches(codebot_runtime::js_text::is_js_space);
    ["<command-name>", "<local-command-stdout>", "<local-command-stderr>"].iter().any(|tag| start.starts_with(tag))
}

/// `isClaudeInterruptMarker(text)`: `/^\[Request interrupted by user[^\]]*\]$/` on the trimmed text.
fn is_claude_interrupt_marker(text: &str) -> bool {
    let trimmed = js_trim(text);
    trimmed
        .strip_prefix("[Request interrupted by user")
        .and_then(|rest| rest.strip_suffix(']'))
        .is_some_and(|middle| !middle.contains(']'))
}

/// `isStoredClaudeNotice(message)`.
fn is_stored_claude_notice(message: &Value) -> bool {
    let text = message_text(message);
    text_of_author(message) == Some("user")
        && !truthy(message.get("delivery"))
        && (text.starts_with("<task-notification>")
            || text.starts_with(&format!("<{LOST_BACKGROUND_WORK_TAG}>"))
            || is_claude_local_command(text)
            || is_claude_interrupt_marker(text)
            || text.starts_with("This session is being continued from a previous conversation that ran out of context."))
}

fn text_of_author(message: &Value) -> Option<&str> {
    text(message, "author")
}

/// `isProviderAssistantMessage(message)`.
fn is_provider_assistant_message(message: &Value) -> bool {
    assistant(message)
        && truthy(message.get("turnId"))
        && (truthy(message.get("text")) || truthy(message.get("imageGeneration")) || truthy(message.get("videoGeneration")))
}

/// `providerMessageIdentity(message)` (a JSON text; the keys of an object are in sorted order here).
fn provider_message_identity(message: &Value) -> String {
    let image = message.get("imageGeneration").filter(|image| truthy(Some(image))).map(|image| {
        let mut image = image.clone();
        if let Some(record) = image.as_object_mut() {
            record.insert("resolution".into(), Value::Null);
            record.insert("aspectRatio".into(), Value::Null);
        }
        image
    });
    let mut parts = vec![
        message.get("turnId").cloned().unwrap_or(Value::Null),
        message.get("itemType").cloned().unwrap_or(Value::Null),
        message.get("text").cloned().unwrap_or(Value::Null),
        image.unwrap_or(Value::Null),
    ];
    if let Some(video) = message.get("videoGeneration").filter(|video| truthy(Some(video))) {
        parts.push(video.clone());
    }
    Value::Array(parts).to_string()
}

/// `{ ...base, ...fields }` where a field of `None` is `undefined` (left out of the JSON).
fn spread(base: &Value, fields: &[(&str, Option<Value>)]) -> Value {
    let mut record = base.as_object().cloned().unwrap_or_default();
    for (key, value) in fields {
        match value {
            Some(value) => {
                record.insert((*key).to_string(), value.clone());
            }
            None => {
                record.remove(*key);
            }
        }
    }
    Value::Object(record)
}

/// Groups by turn id in the order of first sight (a JavaScript `Map`).
#[derive(Default)]
struct TurnGroups {
    order: Vec<String>,
    parts: HashMap<String, Vec<Value>>,
}

impl TurnGroups {
    fn push(&mut self, turn: &str, message: &Value) {
        if !self.parts.contains_key(turn) {
            self.order.push(turn.to_string());
        }
        self.parts.entry(turn.to_string()).or_default().push(message.clone());
    }

    fn get(&self, turn: &str) -> &[Value] {
        self.parts.get(turn).map_or(&[], Vec::as_slice)
    }

    fn has(&self, turn: &str) -> bool {
        self.parts.contains_key(turn)
    }

    fn iter(&self) -> impl Iterator<Item = (&str, &[Value])> {
        self.order.iter().map(|turn| (turn.as_str(), self.get(turn)))
    }
}

/// The turn id of a message when it is truthy.
fn turn_of(message: &Value) -> Option<&str> {
    text(message, "turnId").filter(|turn| !turn.is_empty())
}

/// `reconcileClaudeHistoryMessages(stored, imported)`.
fn reconcile_claude_history_messages(stored: &[Value], imported: &[Value]) -> Vec<Value> {
    let mut stored_messages: HashMap<String, Value> = HashMap::new();
    for message in stored {
        stored_messages.insert(id_key(message), message.clone());
    }
    let mut stored_narration_turns: HashSet<String> = HashSet::new();
    for message in stored {
        let Some(turn) = turn_of(message) else { continue };
        let quiet_narration = text(message, "itemType") == Some(ROUTINE_QUIET_ANSWER_ITEM_TYPE)
            && text(message, "id").is_some_and(|id| id.starts_with(&format!("{turn}:narration:")));
        if is_claude_narration(message) || quiet_narration {
            stored_narration_turns.insert(turn.to_string());
        }
    }
    let mut stored_reasoning: HashMap<String, Value> = HashMap::new();
    for message in stored {
        if !is_claude_reasoning(message) {
            continue;
        }
        let Some(turn) = turn_of(message) else { continue };
        if text(message, "id") == Some(format!("{turn}:reasoning").as_str()) {
            stored_reasoning.insert(turn.to_string(), message.clone());
        }
    }
    let (mut imported_narration, mut imported_reasoning, mut turns) = (TurnGroups::default(), TurnGroups::default(), TurnGroups::default());
    for message in imported {
        if is_claude_reasoning(message)
            && let Some(turn) = turn_of(message)
        {
            imported_reasoning.push(turn, message);
            continue;
        }
        if !is_claude_narration(message) {
            continue;
        }
        let Some(turn) = turn_of(message) else { continue };
        imported_narration.push(turn, message);
    }
    for message in imported {
        if !is_claude_answer(message) {
            continue;
        }
        let Some(turn) = turn_of(message) else { continue };
        turns.push(turn, message);
    }
    let mut replacements: HashMap<String, Value> = HashMap::new();
    let mut omitted: HashSet<String> = HashSet::new();
    let mut appended: Vec<Value> = Vec::new();
    for (turn, parts) in imported_reasoning.iter() {
        let Some(existing) = stored_reasoning.get(turn) else { continue };
        let mut canonical_placed = false;
        for part in parts {
            if !message_text(existing).contains(message_text(part)) {
                continue;
            }
            if !canonical_placed {
                replacements.insert(id_key(part), existing.clone());
                canonical_placed = true;
            } else {
                omitted.insert(id_key(part));
            }
        }
        if !canonical_placed {
            appended.push(existing.clone());
        }
    }
    for (turn, parts) in turns.iter() {
        let Some(answer) = stored_messages.get(&format!("{turn}:assistant")) else { continue };
        if !is_claude_answer(answer) || text(answer, "turnId") != Some(turn) {
            continue;
        }
        let joined: String = parts.iter().map(message_text).collect();
        let narration = imported_narration.get(turn);
        let narration_text: String = narration.iter().map(message_text).collect();
        let aggregate = !narration.is_empty() && message_text(answer) == format!("{narration_text}{joined}");
        if parts.iter().any(|part| stored_messages.contains_key(&id_key(part))) {
            for part in parts {
                let Some(existing) = stored_messages.get(&id_key(part)) else { continue };
                if !(aggregate || text(existing, "itemType") == Some("commentary")) {
                    continue;
                }
                let mut merged = spread(existing, &[]);
                if let (Some(record), Some(part)) = (merged.as_object_mut(), part.as_object()) {
                    for (key, value) in part {
                        record.insert(key.clone(), value.clone());
                    }
                    record.insert("itemType".into(), json!("commentary"));
                }
                replacements.insert(id_key(part), merged);
            }
            if aggregate && !message_text(answer).is_empty() {
                appended.push(spread(answer, &[("text", Some(json!(joined)))]));
            }
            continue;
        }
        if message_text(answer).is_empty() || !(aggregate || joined.starts_with(message_text(answer))) {
            continue;
        }
        let (Some(first), Some(last)) = (parts.first(), parts.last()) else { continue };
        replacements.insert(id_key(first), spread(answer, &[("text", Some(json!(joined))), ("status", last.get("status").cloned())]));
        for part in &parts[1..] {
            omitted.insert(id_key(part));
        }
        if !stored_narration_turns.contains(turn) {
            continue;
        }
        for part in narration {
            if !stored_messages.contains_key(&id_key(part)) {
                omitted.insert(id_key(part));
            }
        }
    }
    for (turn, narration) in imported_narration.iter() {
        if turns.has(turn) {
            continue;
        }
        if stored_narration_turns.contains(turn) {
            for part in narration {
                if !stored_messages.contains_key(&id_key(part)) {
                    omitted.insert(id_key(part));
                }
            }
            continue;
        }
        let Some(answer) = stored_messages.get(&format!("{turn}:assistant")) else { continue };
        if text(answer, "author") != Some("assistant") || text(answer, "itemType") != Some("agentMessage") || text(answer, "turnId") != Some(turn) {
            continue;
        }
        if narration.iter().any(|part| stored_messages.contains_key(&id_key(part))) {
            continue;
        }
        let joined: String = narration.iter().map(message_text).collect();
        if message_text(answer).is_empty() || message_text(answer) != joined {
            continue;
        }
        let (Some(first), Some(last)) = (narration.first(), narration.last()) else { continue };
        replacements.insert(
            id_key(first),
            spread(answer, &[("itemType", Some(json!("commentary"))), ("text", Some(json!(joined))), ("status", last.get("status").cloned())]),
        );
        for part in &narration[1..] {
            omitted.insert(id_key(part));
        }
    }
    imported
        .iter()
        .filter(|message| !omitted.contains(&id_key(message)))
        .map(|message| replacements.get(&id_key(message)).cloned().unwrap_or_else(|| message.clone()))
        .chain(appended)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_notices_are_the_typescript_patterns() {
        assert!(is_claude_interrupt_marker("  [Request interrupted by user for tool use]\n"));
        assert!(is_claude_interrupt_marker("[Request interrupted by user]"));
        assert!(!is_claude_interrupt_marker("[Request interrupted by user] ]"));
        assert!(!is_claude_interrupt_marker("[Request interrupted by user"));
        assert!(is_claude_local_command("\n <local-command-stdout>ok"));
        assert!(!is_claude_local_command("x<command-name>"));
    }

    #[test]
    fn a_prompt_message_keeps_the_delivery_fields_that_are_set() {
        let row = json!({ "id": "i1", "turnId": "t1", "text": "hi", "createdAt": "2026-01-01T00:00:00.000Z" });
        assert_eq!(
            prompt_message(None, &row),
            json!({ "id": "i1", "turnId": "t1", "author": "user", "source": "user", "text": "hi", "createdAt": "2026-01-01T00:00:00.000Z", "status": "completed" })
        );
        let context = json!({ "delivery": {
            "id": "d1", "status": "completed", "messageId": "m1", "recipientAgentId": "a1", "replyToMessageId": null,
            "sender": { "kind": "agent", "agentId": "a2" }, "text": "from a2", "createdAt": "2026-01-02T00:00:00.000Z",
            "expectsReply": false
        }, "senderTaskId": "task1" });
        assert_eq!(
            prompt_message(Some(&context), &row),
            json!({
                "id": "d1", "turnId": "t1", "author": "agent", "source": "agent", "senderAgentId": "a2", "replyToMessageId": null,
                "delivery": { "id": "d1", "status": "completed" }, "text": "from a2", "createdAt": "2026-01-02T00:00:00.000Z",
                "status": "completed", "itemType": "agent-exchange",
                "exchange": { "direction": "incoming", "messageId": "m1", "senderAgentId": "a2", "recipientAgentIds": ["a1"],
                    "replyToMessageId": null, "deliveries": [], "expectsReply": false, "senderTaskId": "task1" }
            })
        );
    }
}
