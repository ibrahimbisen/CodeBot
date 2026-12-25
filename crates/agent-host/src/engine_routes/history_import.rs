//! `importProviderHistory` of `src/backend/provider-history-import.ts`: the staged import of one provider session's
//! history into the conversation of its thread.
//!
//! The import is synchronous between the reads, as in TypeScript, so it is a state machine around the read:
//! [`Import::begin`] (`ensureProviderHistoryImport` and the resume key) gives the history request; the caller reads
//! the history and gives each fragment to [`Import::consume`]; [`Import::read_failed`] marks a failed read (also a
//! failed `consume`, which fails the TypeScript read); [`Import::finish`] sets the final state.
//!
//! Every dependency is one [`ImportPorts::call`], named as the TypeScript call: `database.<method>` of
//! `ProviderHistoryImportDatabase`, `mailbox.q` (`mailboxRow`/`mailboxRows`: `[op, args]`), and the input callbacks
//! (`findDelivery`, `findMessageDelivery`, `quietRoutineDelivery`, `continuesQuietRun`, `requestAnswered`,
//! `followsUpOwnAnswer`). Replayed against the TypeScript function in `tests/history_import.rs`.
//!
//! Owner: AGENT-ENGINES.
use super::history_messages::{FindDelivery, merge_provider_history_messages, messages_from_thread_items, thread_turn_base_time};
use codebot_runtime::js_text::utf16_len;
use codebot_runtime::quiet_runs::{
    QuietNarration, ROUTINE_QUIET_ANSWER_ITEM_TYPE, is_no_update_answer, is_no_update_tool_call, is_text_answer, kept_quiet_answer,
    quiet_teammate_delivery, teammate_request,
};
use codebot_runtime::redaction::Redactor;
use serde_json::{Map, Value, json};
use std::cell::RefCell;
use std::collections::HashSet;

/// The dependencies of an import.
pub trait ImportPorts {
    fn call(&mut self, name: &str, args: &[Value]) -> Result<Value, String>;
}

/// `ProviderHistoryImportInput` without the database, the reader and the callbacks (they are ports).
#[derive(Clone, Debug, Default)]
pub struct ImportInput {
    pub session_id: String,
    pub provider: String,
    pub external_session_id: String,
    pub agent_id: String,
    pub public_thread_id: String,
    pub cwd: Option<String>,
    pub retired: bool,
    /// `quietTeammateThread`.
    pub quiet_teammate_thread: bool,
    /// `Date.now()` for a turn with no delivery time and no start time.
    pub now_ms: f64,
}

impl ImportInput {
    /// The input as the JSON of the replay fixture (`tests/fixtures/history-import.json`).
    pub fn from_json(value: &Value) -> Self {
        let text = |key: &str| value.get(key).and_then(Value::as_str).unwrap_or_default().to_string();
        Self {
            session_id: text("sessionId"),
            provider: text("provider"),
            external_session_id: text("externalSessionId"),
            agent_id: text("agentId"),
            public_thread_id: text("publicThreadId"),
            cwd: value.get("cwd").and_then(Value::as_str).map(str::to_string),
            retired: value.get("retired").and_then(Value::as_bool) == Some(true),
            quiet_teammate_thread: value.get("quietTeammateThread").and_then(Value::as_bool) == Some(true),
            now_ms: value.get("nowMs").and_then(Value::as_f64).unwrap_or(0.0),
        }
    }
}

/// One import of a provider session.
pub struct Import {
    input: ImportInput,
    current: Value,
    turns: i64,
    messages: i64,
    provider_covered: bool,
    turn_waits: bool,
    seen_turns: HashSet<String>,
    rewritten_turns: HashSet<String>,
}

const PAGE: usize = 50;

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn flag(value: &Value, key: &str) -> bool {
    match value.get(key) {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Number(number)) => number.as_f64().is_some_and(|n| n != 0.0),
        Some(_) => true,
    }
}

fn is_true(value: &Value) -> bool {
    value.as_bool() == Some(true)
}

impl Import {
    /// `ensureProviderHistoryImport` and the resume key; gives the import and the history request
    /// (`{threadId, cwd?, items: "full", providerOnly: true, resumeKey?}`).
    pub fn begin(ports: &mut dyn ImportPorts, input: ImportInput) -> Result<(Self, Value), String> {
        let current = ports.call(
            "database.ensureProviderHistoryImport",
            &[json!({
                "sessionId": input.session_id,
                "threadId": input.public_thread_id,
                "provider": input.provider,
                "externalSessionId": input.external_session_id,
            })],
        )?;
        let resume_key = if text(&current, "state") != Some("complete") {
            None
        } else {
            let waiting = ports.call("mailbox.q", &[json!("turnWaiting"), json!([input.session_id])])?;
            if waiting.is_object() {
                None
            } else {
                Some(format!("{}:{}", input.session_id, json_string(current.get("createdAt"))))
            }
        };
        let mut request = Map::new();
        request.insert("threadId".into(), json!(input.external_session_id));
        if let Some(cwd) = &input.cwd {
            request.insert("cwd".into(), json!(cwd));
        }
        request.insert("items".into(), json!("full"));
        request.insert("providerOnly".into(), json!(true));
        if let Some(key) = resume_key {
            request.insert("resumeKey".into(), json!(key));
        }
        let import = Self {
            input,
            current,
            turns: 0,
            messages: 0,
            provider_covered: false,
            turn_waits: false,
            seen_turns: HashSet::new(),
            rewritten_turns: HashSet::new(),
        };
        Ok((import, Value::Object(request)))
    }

    /// The consumer of the read: one fragment (`ProviderHistoryFragment`); true to read on (always, as TypeScript).
    pub fn consume(&mut self, ports: &mut dyn ImportPorts, redactor: &Redactor, fragment: &Value) -> Result<bool, String> {
        let session = self.input.session_id.clone();
        let turn_id = text(fragment, "turnId").unwrap_or_default().to_string();
        let staged = ports.call("database.stageProviderHistoryFragment", &[json!({ "sessionId": session, "fragment": fragment })])?;
        if self.seen_turns.insert(turn_id.clone()) && flag(&staged, "rewroteItems") {
            self.rewritten_turns.insert(turn_id.clone());
        }
        if !flag(fragment, "complete") {
            return Ok(true);
        }
        self.provider_covered = true;
        if flag(&staged, "turnImported") {
            return Ok(true);
        }
        if flag(&staged, "compactedItems") {
            if !self.rewritten_turns.contains(&turn_id) {
                self.turn_waits = true;
                return Ok(true);
            }
            ports.call("database.dropCompactedProviderHistoryItems", &[json!(session), json!(turn_id)])?;
        }
        if flag(fragment, "recordsOnly") {
            ports.call(
                "database.importProviderHistoryMessages",
                &[json!({
                    "sessionId": session,
                    "turnId": turn_id,
                    "agentId": self.input.agent_id,
                    "threadId": self.input.public_thread_id,
                    "messages": [],
                    "complete": true,
                    "detail": {
                        "provider": self.input.provider,
                        "externalSessionId": self.input.external_session_id,
                        "turnId": turn_id,
                        "recordsOnly": true,
                    },
                })],
            )?;
            self.turns += 1;
            return Ok(true);
        }
        let imported = self.import_completed_turn(ports, redactor, fragment)?;
        self.turns += 1;
        self.messages += imported;
        Ok(true)
    }

    /// The read failed (`tapError`): the import is marked failed. A failure of the mark itself is dropped.
    pub fn read_failed(&self, ports: &mut dyn ImportPorts) {
        if let Err(error) = ports.call("database.markProviderHistoryImportState", &[json!(self.input.session_id), json!("failed")]) {
            tracing::warn!(error = %error, "Could not mark a failed provider history import.");
        }
    }

    /// The read and its end: `fragments` are the fragments read (newest turn first), `failure` the failure of the read
    /// after them. Each fragment is consumed; a failed consume or read marks the import failed and is the error; else
    /// the final state is set. Gives `{turns, messages}`.
    pub fn consume_read(mut self, ports: &mut dyn ImportPorts, redactor: &Redactor, fragments: &[Value], failure: Option<String>) -> Result<Value, String> {
        for fragment in fragments {
            match self.consume(ports, redactor, fragment) {
                Ok(true) => {}
                Ok(false) => break,
                Err(error) => {
                    self.read_failed(ports);
                    return Err(error);
                }
            }
        }
        if let Some(error) = failure {
            self.read_failed(ports);
            return Err(error);
        }
        self.finish(ports)
    }

    /// The end of a read that worked: the final state; gives `{turns, messages}`.
    pub fn finish(self, ports: &mut dyn ImportPorts) -> Result<Value, String> {
        if self.provider_covered || self.input.retired || text(&self.current, "state") == Some("complete") {
            let state = if self.turn_waits { "active" } else { "complete" };
            ports.call("database.markProviderHistoryImportState", &[json!(self.input.session_id), json!(state)])?;
        }
        Ok(json!({ "turns": self.turns, "messages": self.messages }))
    }

    /// `importCompletedTurn(input, fragment)`: the staged items of the turn in pages of 50, as conversation messages.
    fn import_completed_turn(&self, ports: &mut dyn ImportPorts, redactor: &Redactor, fragment: &Value) -> Result<i64, String> {
        let input = &self.input;
        let turn_id = text(fragment, "turnId").unwrap_or_default().to_string();
        let status = fragment.get("status");
        let routine = if status.is_none() || status.and_then(Value::as_str) == Some("completed") {
            routine_turn_answers(ports, input, &turn_id)?
        } else {
            Routine::None
        };
        let mut keep = match routine {
            Routine::None => None,
            other => Some(KeptRoutineMessage { routine: other, narration: QuietNarration::new(Some(input.provider.as_str())) }),
        };
        let live_turn_id = match fragment.get("liveTurnId").filter(|id| !id.is_null()) {
            Some(id) => json_string(Some(id)),
            None => {
                let stored = if input.provider == "claude" { stored_prompt_turn_id(ports, &input.public_thread_id, &turn_id)? } else { None };
                stored.unwrap_or_else(|| turn_id.clone())
            }
        };
        let to_live_turn = |mut message: Value| {
            if live_turn_id != turn_id && text(&message, "turnId") == Some(turn_id.as_str()) {
                message["turnId"] = json!(live_turn_id);
            }
            message
        };
        let mut turn = Map::new();
        turn.insert("id".into(), json!(turn_id));
        if let Some(status) = status {
            turn.insert("status".into(), status.clone());
        }
        if let Some(started) = fragment.get("startedAt") {
            turn.insert("startedAt".into(), started.clone());
        }
        let turn = Value::Object(turn);
        let (mut imported_count, mut after_index, mut complete, mut base_time) = (0_i64, -1_i64, false, None::<f64>);
        // The delivery lookups are ports; the builders call them through these. A failed lookup fails the import
        // after the builder returns (TypeScript throws out of the builder).
        let ports_cell = RefCell::new(ports);
        let lookup_failure: RefCell<Option<String>> = RefCell::new(None);
        let lookup = |name: &'static str| {
            let (ports_cell, lookup_failure) = (&ports_cell, &lookup_failure);
            move |id: &str| -> Option<Value> {
                match ports_cell.borrow_mut().call(name, &[json!(id)]) {
                    Ok(answer) => Some(answer).filter(Value::is_object),
                    Err(error) => {
                        lookup_failure.borrow_mut().get_or_insert(error);
                        None
                    }
                }
            }
        };
        while !complete {
            let page = ports_cell.borrow_mut().call(
                "database.stagedProviderHistoryItems",
                &[json!({ "sessionId": input.session_id, "turnId": turn_id, "afterIndex": after_index, "limit": PAGE })],
            )?;
            let page = page.as_array().cloned().unwrap_or_default();
            let last_index = page.last().and_then(|last| last.get("itemIndex")).and_then(Value::as_i64);
            complete = page.len() < PAGE;
            if !page.is_empty() && last_index.is_none_or(|last| last <= after_index) {
                return Err("Provider history staging returned a repeated item index.".into());
            }
            let items: Vec<Value> = page.iter().map(|entry| entry.get("item").cloned().unwrap_or(Value::Null)).collect();
            let mut find_delivery = lookup("findDelivery");
            let mut find_message_delivery = lookup("findMessageDelivery");
            let base = match base_time {
                Some(base) => base,
                None => {
                    let base = thread_turn_base_time(&turn, &items, &mut find_delivery as &mut FindDelivery<'_>, input.now_ms);
                    base_time = Some(base);
                    base
                }
            };
            let mut with_base = turn.clone();
            with_base["baseTime"] = json!(base);
            let offset = page.first().and_then(|first| first.get("itemIndex")).and_then(Value::as_i64).unwrap_or(after_index + 1);
            let messages = messages_from_thread_items(
                redactor,
                &input.agent_id,
                &with_base,
                &items,
                offset,
                &mut find_delivery as &mut FindDelivery<'_>,
                &mut find_message_delivery as &mut FindDelivery<'_>,
                input.now_ms,
            );
            if let Some(error) = lookup_failure.borrow_mut().take() {
                return Err(error);
            }
            let page_messages: Vec<Value> = match keep.as_mut() {
                None => messages,
                Some(keep) => messages.into_iter().flat_map(|message| keep.apply(message)).collect(),
            };
            let page_messages: Vec<Value> = page_messages.into_iter().map(&to_live_turn).collect();
            let reconciled = if input.provider == "claude" {
                let stored = read_stored_turn_messages(&mut **ports_cell.borrow_mut(), &input.public_thread_id, &live_turn_id, &page_messages)?;
                merge_provider_history_messages(&stored, &page_messages, Some(input.provider.as_str()))
            } else {
                page_messages
            };
            let count = reconciled.len() as i64;
            let mut record = Map::new();
            record.insert("sessionId".into(), json!(input.session_id));
            record.insert("turnId".into(), json!(turn_id));
            record.insert("agentId".into(), json!(input.agent_id));
            record.insert("threadId".into(), json!(input.public_thread_id));
            record.insert("messages".into(), Value::Array(reconciled));
            if let Some(last) = page.last() {
                record.insert("throughItemIndex".into(), last.get("itemIndex").cloned().unwrap_or(Value::Null));
            }
            record.insert("complete".into(), json!(complete));
            record.insert("compact".into(), json!(input.provider == "codex" || input.provider == "claude"));
            record.insert(
                "detail".into(),
                json!({ "provider": input.provider, "externalSessionId": input.external_session_id, "turnId": turn_id }),
            );
            ports_cell.borrow_mut().call("database.importProviderHistoryMessages", &[Value::Object(record)])?;
            imported_count += count;
            if let Some(last) = last_index {
                after_index = last;
            }
            if page.is_empty() {
                complete = true;
            }
        }
        Ok(imported_count)
    }
}

/// The text of a JSON value as `${value}` writes it (a string as is).
fn json_string(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Null) => "null".into(),
        None => "undefined".into(),
        Some(other) => other.to_string(),
    }
}

/// `RoutineTurnAnswers`.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Routine {
    None,
    Answered,
    Image,
    Quiet,
}

/// `keptRoutineMessage(routine, provider)`: the closure with its narration set.
struct KeptRoutineMessage<'a> {
    routine: Routine,
    narration: QuietNarration<'a>,
}

impl KeptRoutineMessage<'_> {
    fn apply(&mut self, message: Value) -> Vec<Value> {
        if text(&message, "author") != Some("assistant") {
            return vec![message];
        }
        match self.routine {
            Routine::Quiet => {
                if kept_quiet_answer(&message) || self.narration.is_narration(&message) {
                    let mut message = message;
                    message["itemType"] = json!(ROUTINE_QUIET_ANSWER_ITEM_TYPE);
                    vec![message]
                } else {
                    Vec::new()
                }
            }
            Routine::Image => {
                if is_text_answer(&message) {
                    Vec::new()
                } else {
                    vec![message]
                }
            }
            _ => {
                if text(&message, "itemType") == Some("commentary") || !is_no_update_answer(text(&message, "text").unwrap_or_default()) {
                    vec![message]
                } else {
                    Vec::new()
                }
            }
        }
    }
}

/// `routineTurnAnswers(input, turnId)`: how a routine's (or a quiet teammate's) turn answered.
fn routine_turn_answers(ports: &mut dyn ImportPorts, input: &ImportInput, turn_id: &str) -> Result<Routine, String> {
    let mut routine: Option<bool> = None;
    let (mut requests_only, mut markers, mut reported, mut no_update_called) = (true, 0, false, false);
    let (mut failure_reported, mut image_generated, mut needs_no_update) = (false, false, false);
    let mut after_index = -1_i64;
    loop {
        let page = ports.call(
            "database.stagedProviderHistoryItems",
            &[json!({ "sessionId": input.session_id, "turnId": turn_id, "afterIndex": after_index, "limit": PAGE })],
        )?;
        let page = page.as_array().cloned().unwrap_or_default();
        for entry in &page {
            let item = entry.get("item").unwrap_or(&Value::Null);
            let kind = text(item, "type");
            if routine != Some(false)
                && kind == Some("userMessage")
                && let Some(client) = text(item, "clientId")
            {
                let delivery = ports.call("findDelivery", &[json!(client)])?;
                let delivery = delivery.get("delivery").filter(|delivery| delivery.is_object()).cloned();
                let continues_quiet_run = match &delivery {
                    Some(delivery) if input.quiet_teammate_thread => is_true(&ports.call("continuesQuietRun", std::slice::from_ref(delivery))?),
                    _ => false,
                };
                if continues_quiet_run {
                    needs_no_update = true;
                }
                routine = Some(match &delivery {
                    None => false,
                    Some(delivery) => {
                        (input.quiet_teammate_thread && quiet_teammate_turn(ports, delivery)?)
                            || (text(&delivery["sender"], "kind") == Some("routine")
                                && is_true(&ports.call("quietRoutineDelivery", &[delivery.get("id").cloned().unwrap_or(Value::Null)])?))
                            || continues_quiet_run
                    }
                });
                requests_only = requests_only && delivery.as_ref().is_some_and(teammate_request);
                if let Some(delivery) = &delivery
                    && text(delivery, "status") == Some("completed")
                    // `delivery.error !== null`: a missing error counts too.
                    && delivery.get("error") != Some(&Value::Null)
                {
                    failure_reported = true;
                }
            }
            if kind == Some("agentMessage")
                && let Some(answer) = text(item, "text").filter(|answer| !answer.is_empty())
                && text(item, "phase") != Some("commentary")
            {
                if is_no_update_answer(answer) {
                    markers += 1;
                } else {
                    reported = true;
                }
            }
            if matches!(kind, Some("image_generation_call" | "imageGeneration" | "videoGeneration")) {
                image_generated = true;
            }
            if is_no_update_tool_call(item) {
                no_update_called = true;
            }
        }
        if routine == Some(false) {
            return Ok(Routine::None);
        }
        let last = page.last().and_then(|last| last.get("itemIndex")).and_then(Value::as_i64);
        match last {
            Some(last) if page.len() >= PAGE && last > after_index => after_index = last,
            _ => break,
        }
    }
    if routine != Some(true) || (needs_no_update && !no_update_called) {
        return Ok(Routine::None);
    }
    if failure_reported {
        return Ok(Routine::Answered);
    }
    if no_update_called {
        return Ok(if image_generated { Routine::Image } else { Routine::Quiet });
    }
    if requests_only {
        let answered = image_generated || reported || stored_turn_report(ports, &input.public_thread_id, turn_id)?;
        return Ok(if answered { Routine::Answered } else { Routine::Quiet });
    }
    Ok(if markers > 0 && !reported && !image_generated { Routine::Quiet } else { Routine::Answered })
}

/// `quietTeammateTurnDelivery(delivery, (request) => requestAnswered(request.id), followsUpOwnAnswer)` with the
/// callbacks asked in the TypeScript order (only when the rule needs them).
fn quiet_teammate_turn(ports: &mut dyn ImportPorts, delivery: &Value) -> Result<bool, String> {
    let replies = delivery.get("replyToMessageId").is_some_and(flag_value);
    let follows = if quiet_teammate_delivery(delivery, true) && replies {
        is_true(&ports.call("followsUpOwnAnswer", std::slice::from_ref(delivery))?)
    } else {
        true
    };
    if quiet_teammate_delivery(delivery, follows) {
        return Ok(true);
    }
    if !teammate_request(delivery) {
        return Ok(false);
    }
    Ok(is_true(&ports.call("requestAnswered", &[delivery.get("id").cloned().unwrap_or(Value::Null)])?))
}

fn flag_value(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => false,
        Value::String(text) => !text.is_empty(),
        Value::Number(number) => number.as_f64().is_some_and(|n| n != 0.0),
        _ => true,
    }
}

/// `storedTurnReport(input, turnId)`.
fn stored_turn_report(ports: &mut dyn ImportPorts, thread_id: &str, turn_id: &str) -> Result<bool, String> {
    let row = ports.call("mailbox.q", &[json!("storedTurnReport"), json!([thread_id, turn_id])])?;
    Ok(!row.is_null())
}

/// `storedPromptTurnId(database, threadId, messageId)`.
fn stored_prompt_turn_id(ports: &mut dyn ImportPorts, thread_id: &str, message_id: &str) -> Result<Option<String>, String> {
    let row = ports.call("mailbox.q", &[json!("storedPromptTurnId"), json!([thread_id, message_id])])?;
    if !row.is_object() {
        return Ok(None);
    }
    required_string(&row, "turn_id").map(Some)
}

/// `requiredStringColumn(row, column)`.
fn required_string(row: &Value, column: &str) -> Result<String, String> {
    text(row, column).map(str::to_string).ok_or_else(|| format!("Expected SQLite column {column} to be a string."))
}

/// `readStoredTurnMessages(database, threadId, turnId, imported)`.
fn read_stored_turn_messages(ports: &mut dyn ImportPorts, thread_id: &str, turn_id: &str, imported: &[Value]) -> Result<Vec<Value>, String> {
    let prefix = format!("{turn_id}:narration:");
    let rows = ports.call("mailbox.q", &[json!("narrationIdentity"), json!([thread_id, turn_id, utf16_len(&prefix), prefix])])?;
    let mut identity_ids = Vec::new();
    for row in rows.as_array().into_iter().flatten() {
        if row.is_object() {
            identity_ids.push(required_string(row, "message_id")?);
        }
    }
    let mut ids: Vec<String> = Vec::new();
    let mut seen = HashSet::new();
    let imported_ids = imported.iter().filter_map(|message| text(message, "id").filter(|id| !id.is_empty()).map(str::to_string));
    for id in [format!("{turn_id}:assistant"), format!("{turn_id}:reasoning")].into_iter().chain(identity_ids).chain(imported_ids) {
        if seen.insert(id.clone()) {
            ids.push(id);
        }
    }
    let mut args = vec![json!(thread_id)];
    args.extend(ids.into_iter().map(Value::String));
    let rows = ports.call("mailbox.q", &[json!("storedTurnMessages"), Value::Array(args)])?;
    // A `Map` by id: a later row with the same id replaces the earlier one in its place.
    let mut order: Vec<String> = Vec::new();
    let mut messages: std::collections::HashMap<String, Value> = std::collections::HashMap::new();
    for row in rows.as_array().into_iter().flatten() {
        let Some(message) = decode_stored_message_row(row) else { continue };
        let id = json_string(message.get("id"));
        if !messages.contains_key(&id) {
            order.push(id.clone());
        }
        messages.insert(id, message);
    }
    Ok(order.into_iter().filter_map(|id| messages.remove(&id)).collect())
}

/// `decodeStoredMessageRow(row)`.
fn decode_stored_message_row(row: &Value) -> Option<Value> {
    let json = text(row, "message_json")?;
    let value = crate::files::js_json_parse(json).ok()?;
    codebot_db::thread_messages::current_conversation_message(&value)
}
