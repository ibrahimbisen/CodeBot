use crate::engine_routes::{drain, thread_calls};
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::reads::message_deletion::Access;
use crate::request::{IDENTIFIER_LIMIT, object, require_string};
use codebot_db::schema::now_iso;
use codebot_db::thread_misc::ProviderSessions;
use codebot_db::thread_rewinds::{self, NewRewind, Rewind, RewindRow};
use codebot_runtime::turn_lifecycle::subagents::CONVERSATION_SUBAGENTS_ITEM_TYPE;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const BACKGROUND_RESULT_METHOD: &str = "codebot/background-result";
pub const NOT_FOUND: &str = "error.backend.chatRewindNotFound";
pub const FORBIDDEN: &str = "error.backend.chatRewindForbidden";
pub const BUSY: &str = "error.backend.chatRewindBusy";
pub const UNDO_ENDED: &str = "error.backend.chatRewindUndoEnded";

const STOP_WAIT: Duration = Duration::from_secs(30);
const STOP_POLL: Duration = Duration::from_millis(50);
const RESULT_LIMIT: usize = 20_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadInput {
    pub agent_id: String,
    pub message_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RewindInput {
    pub agent_id: String,
    pub message_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoInput {
    pub agent_id: String,
    pub rewind_id: String,
}

fn invalid() -> AgentError {
    AgentError::invalid("Invalid chat rewind request.")
}

pub fn parse_read(value: &Value) -> AgentResult<ReadInput> {
    let value = object(value).ok_or_else(invalid)?;
    let message_id = match value.get("messageId") {
        None => None,
        Some(id) => Some(require_string(Some(id), "messageId", IDENTIFIER_LIMIT)?),
    };
    Ok(ReadInput { agent_id: require_string(value.get("agentId"), "agentId", IDENTIFIER_LIMIT)?, message_id })
}

pub fn parse_rewind(value: &Value) -> AgentResult<RewindInput> {
    let value = object(value).ok_or_else(invalid)?;
    Ok(RewindInput {
        agent_id: require_string(value.get("agentId"), "agentId", IDENTIFIER_LIMIT)?,
        message_id: require_string(value.get("messageId"), "messageId", IDENTIFIER_LIMIT)?,
    })
}

pub fn parse_undo(value: &Value) -> AgentResult<UndoInput> {
    let value = object(value).ok_or_else(invalid)?;
    Ok(UndoInput {
        agent_id: require_string(value.get("agentId"), "agentId", IDENTIFIER_LIMIT)?,
        rewind_id: require_string(value.get("rewindId"), "rewindId", IDENTIFIER_LIMIT)?,
    })
}

fn field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str).filter(|text| !text.is_empty())
}

fn database<R>(host: &Arc<AgentHost>, work: impl FnOnce(&codebot_db::store::CodeBotDb) -> Result<R, codebot_db::schema::DbError>) -> AgentResult<R> {
    host.with_db(work)?.map_err(crate::store::db_failure)
}

struct Chat {
    agent: Value,
    agent_id: String,
    thread_id: String,
}

fn chat(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<Option<Chat>> {
    let Some(agent) = host.store()?.get(agent_id).map(Value::Object) else { return Ok(None) };
    let thread = field(&agent, "threadId").map(str::to_string);
    Ok(thread.map(|thread_id| Chat { agent_id: agent_id.to_string(), thread_id, agent }))
}

fn rows_from(host: &Arc<AgentHost>, chat: &Chat, message_id: &str) -> AgentResult<Vec<RewindRow>> {
    let mut rows = database(host, |db| thread_rewinds::messages_around(db.connection(), &chat.thread_id, message_id))?;
    host.mailbox().with(|mailbox| -> AgentResult<()> {
        for row in rows.iter_mut().filter(|row| row.removed && is_request(&row.message)) {
            let Some(id) = delivery_id(&row.message).map(str::to_string) else { continue };
            let Some(context) = mailbox.get_delivery(&id)? else { continue };
            let sender = field(&context["delivery"], "messageId").and_then(|message| mailbox.sender_member(message));
            with_mailbox_state(&mut row.message, &context["delivery"], sender);
        }
        Ok(())
    })?;
    Ok(rows)
}

fn with_mailbox_state(message: &mut Value, delivery: &Value, sender: Option<Value>) {
    if message["delivery"].is_object() {
        message["delivery"]["status"] = delivery["status"].clone();
    }
    if let Some(sender) = sender.filter(|_| message.get("senderMember").is_none_or(Value::is_null)) {
        message["senderMember"] = sender;
    }
}

fn is_request(message: &Value) -> bool {
    field(message, "author") == Some("user") && field(message, "source") != Some("routine")
}

fn waits(message: &Value) -> bool {
    message.get("delivery").is_some_and(|delivery| matches!(field(delivery, "status"), Some("queued" | "starting")))
}

fn delivery_id(message: &Value) -> Option<&str> {
    message.get("delivery").and_then(|delivery| field(delivery, "id")).or_else(|| field(message, "id"))
}

fn counts(message: &Value) -> bool {
    matches!(field(message, "author"), Some("user" | "agent")) || crate::conversation::is_answer(message)
}

fn may_rewind(rows: &[RewindRow], target: &str, access: Access<'_>) -> AgentResult<()> {
    let removed: Vec<&Value> = rows.iter().filter(|row| row.removed).map(|row| &row.message).collect();
    let chosen = removed.iter().find(|message| field(message, "id") == Some(target)).ok_or_else(|| AgentError::text(NOT_FOUND))?;
    if !is_request(chosen) {
        return Err(AgentError::text(NOT_FOUND));
    }
    let own = |message: &Value| message.get("senderMember").and_then(|member| field(member, "id")) == access.member_id;
    if !access.delete_any && removed.iter().any(|message| is_request(message) && !own(message)) {
        return Err(AgentError::text(FORBIDDEN));
    }
    if waits(chosen) {
        return Err(AgentError::text(BUSY));
    }
    Ok(())
}

fn active_turn(host: &Arc<AgentHost>, chat: &Chat) -> AgentResult<Option<String>> {
    let snapshot = host
        .conversation()
        .with(host, |runtime| runtime.ensure_snapshot(&chat.agent_id, Some(&chat.thread_id)))
        .and_then(|snapshot| snapshot)
        .map_err(AgentError::new)?;
    if let Some(turn) = field(&snapshot, "activeTurnId") {
        return Ok(Some(turn.to_string()));
    }
    let turns = host.mailbox().with(|mailbox| mailbox.turns_of_the_main_chat(&chat.agent_id));
    Ok(turns.into_iter().find(|turn| !host.turns().is_over(turn)))
}

struct Helpers {
    tasks: i64,
    spared: bool,
}

async fn claude_helpers(host: &Arc<AgentHost>, chat: &Chat) -> AgentResult<Helpers> {
    let none = Helpers { tasks: 0, spared: true };
    let Some(agent) = chat.agent.as_object() else { return Ok(none) };
    let Some(session) = crate::delivery::running_session(host, agent, Some(&chat.thread_id))? else { return Ok(none) };
    let Some(client) = host.providers().client_for_agent(&chat.agent) else { return Ok(none) };
    let state = crate::delivery::provider_request(host, &client, "codebot/session/background", json!({ "threadId": session })).await?;
    Ok(Helpers {
        tasks: state.get("tasks").and_then(Value::as_i64).unwrap_or(0),
        spared: state.get("sparesOnStop") == Some(&json!(true)),
    })
}

fn working_subagents<'a>(messages: impl Iterator<Item = &'a Value>) -> i64 {
    messages.map(|message| subagents_at_work(message) as i64).sum()
}

fn subagents_at_work(message: &Value) -> usize {
    if field(message, "itemType") != Some(CONVERSATION_SUBAGENTS_ITEM_TYPE) {
        return 0;
    }
    let working = |subagent: &&Value| matches!(field(subagent, "status"), Some("running" | "starting" | "queued"));
    message.get("subagents").and_then(Value::as_array).map_or(0, |subagents| subagents.iter().filter(working).count())
}

async fn stopping_helpers(host: &Arc<AgentHost>, chat: &Chat, rows: &[RewindRow], turn: Option<&str>) -> AgentResult<i64> {
    if field(&chat.agent, "provider") != Some("claude") {
        return Ok(working_subagents(rows.iter().map(|row| &row.message)));
    }
    let Some(turn) = turn else { return Ok(0) };
    let helpers = claude_helpers(host, chat).await?;
    let of_turn = working_subagents(rows.iter().map(|row| &row.message).filter(|message| field(message, "turnId") == Some(turn)));
    let waited_for = (of_turn - helpers.tasks).max(0);
    Ok(if helpers.spared { waited_for } else { waited_for + helpers.tasks })
}

pub async fn read(host: &Arc<AgentHost>, input: &ReadInput, access: Access<'_>) -> AgentResult<Value> {
    let Some(chat) = chat(host, &input.agent_id)? else { return Ok(json!({ "offer": null, "undo": null })) };
    let undo = open_undo(host, &chat)?.map(|rewind| json!({ "rewindId": rewind.id, "messageCount": rewind.message_count }));
    let Some(message_id) = &input.message_id else { return Ok(json!({ "offer": null, "undo": undo })) };
    let rows = rows_from(host, &chat, message_id)?;
    may_rewind(&rows, message_id, access)?;
    let turn = active_turn(host, &chat)?;
    let later = rows
        .iter()
        .filter(|row| row.removed && counts(&row.message) && field(&row.message, "id") != Some(message_id.as_str()))
        .count();
    let stopping = stopping_helpers(host, &chat, &rows, turn.as_deref()).await?;
    Ok(json!({
        "offer": { "laterMessages": later, "stoppingHelpers": stopping, "working": turn.is_some(), "pausesWork": works_alone(host, &chat.agent_id) },
        "undo": undo,
    }))
}

fn works_alone(host: &AgentHost, agent_id: &str) -> bool {
    let goal = crate::goals::goal(host, agent_id).is_some_and(|goal| goal.is_active());
    goal || crate::checkers::running(host, agent_id)
}

fn open_undo(host: &Arc<AgentHost>, chat: &Chat) -> AgentResult<Option<Rewind>> {
    let open = database(host, |db| {
        let conn = db.connection();
        let Some(rewind) = thread_rewinds::newest_open(conn, &chat.thread_id)? else { return Ok(None) };
        Ok(if thread_rewinds::has_newer_request(conn, &rewind)? { None } else { Some(rewind) })
    })?;
    if open.is_none() {
        return Ok(None);
    }
    let (_, busy) = crate::lifecycle::context::turn_or_delivery(host, &chat.agent_id, &[])?;
    Ok(open.filter(|_| !busy))
}

async fn held<T>(host: &Arc<AgentHost>, agent_id: &str, work: impl Future<Output = AgentResult<T>>) -> AgentResult<T> {
    let hold = drain::hold_session_settings(host, agent_id).await?;
    let done = work.await;
    if let Err(error) = drain::release_session_settings(host, hold).await {
        tracing::warn!(error = %error.message, "The queue hold of a chat rewind was not released.");
    }
    done
}

fn without_new_waiting(mut rows: Vec<RewindRow>, known: &HashSet<String>) -> Vec<RewindRow> {
    rows.retain(|row| !waits(&row.message) || field(&row.message, "id").is_some_and(|id| known.contains(id)));
    rows
}

fn take_back_waiting(host: &Arc<AgentHost>, chat: &Chat, rows: &[RewindRow]) -> Vec<String> {
    let mut taken = Vec::new();
    for row in rows.iter().filter(|row| row.removed && is_request(&row.message)) {
        let queued = row.message.get("delivery").is_some_and(|delivery| field(delivery, "status") == Some("queued"));
        let Some(id) = delivery_id(&row.message).filter(|_| queued) else { continue };
        match crate::mailbox::queue_controls::cancel(host, &chat.agent_id, id) {
            Ok(()) => taken.push(id.to_string()),
            Err(error) => tracing::info!(?error, "A waiting message was not taken back for a chat rewind."),
        }
    }
    taken
}

async fn stop_and_leave(host: &Arc<AgentHost>, chat: &Chat) -> AgentResult<i64> {
    let deadline = Instant::now() + STOP_WAIT;
    let mut asked: HashSet<String> = HashSet::new();
    loop {
        if let Some(turn) = active_turn(host, chat)? {
            if asked.insert(turn.clone()) {
                crate::delivery::stop_main_turn_only(host, &chat.agent_id, &chat.thread_id, &turn).await?;
            }
        } else if !thread_calls::main_context_busy(host, &chat.agent).await? {
            match thread_calls::leave_thread_context(host, &chat.thread_id).await {
                Ok(tasks) => return Ok(tasks),
                Err(error) => tracing::info!(error = %error.message, "The provider session could not be left yet."),
            }
        }
        if Instant::now() >= deadline {
            return Err(AgentError::text(BUSY));
        }
        tokio::time::sleep(STOP_POLL).await;
    }
}

fn source_of(host: &Arc<AgentHost>, chat: &Chat, rows: &[RewindRow], target: usize) -> AgentResult<Option<(String, Value)>> {
    let sessions = database(host, |db| ProviderSessions::new(db).list(&chat.thread_id))?;
    let known = |id: &str| sessions.iter().find(|session| field(session, "id") == Some(id));
    let of_row = |row: &RewindRow| row.provider_session_id.as_deref().and_then(known);
    let session = of_row(&rows[target])
        .or_else(|| rows[..target].iter().rev().find_map(of_row))
        .or_else(|| sessions.iter().find(|session| field(session, "state") == Some("active")));
    Ok(session.and_then(|session| Some((field(session, "id")?.to_string(), session.clone()))))
}

fn pending_of(
    host: &Arc<AgentHost>,
    chat: &Chat,
    rows: &[RewindRow],
    target_id: &str,
    rewind_id: &str,
    helpers: bool,
) -> AgentResult<Value> {
    let target = rows.iter().position(|row| field(&row.message, "id") == Some(target_id)).ok_or_else(|| AgentError::text(NOT_FOUND))?;
    let Some((session_id, session)) = source_of(host, chat, rows, target)? else {
        return Ok(json!({ "rewindId": rewind_id, "provider": null, "source": null, "helpers": helpers }));
    };
    let kept_turns: HashSet<&str> = rows.iter().filter(|row| !row.removed).filter_map(|row| field(&row.message, "turnId")).collect();
    let mut before: Vec<String> = Vec::new();
    let mut add = |id: Option<&str>| {
        if let Some(id) = id
            && !before.iter().any(|known| known == id)
        {
            before.push(id.to_string());
        }
    };
    for row in rows.iter().filter(|row| row.removed && field(&row.message, "author") != Some("assistant")) {
        add(field(&row.message, "id"));
        add(row.message.get("delivery").and_then(|delivery| field(delivery, "id")));
        add(field(&row.message, "turnId").filter(|turn| !kept_turns.contains(turn)));
    }
    let answered = rows.iter().any(|row| row.removed && field(&row.message, "author") == Some("assistant"));
    let last_turn = rows[..target]
        .iter()
        .rev()
        .find(|row| row.provider_session_id.as_deref() == Some(session_id.as_str()))
        .and_then(|row| field(&row.message, "turnId"))
        .filter(|turn| field(&rows[target].message, "turnId") != Some(*turn));
    Ok(json!({
        "rewindId": rewind_id,
        "provider": field(&session, "provider"),
        "source": field(&session, "externalSessionId"),
        "beforeIds": before,
        "allowWhole": !answered,
        "lastTurnId": last_turn,
        "helpers": helpers,
    }))
}

fn reload(host: &Arc<AgentHost>, chat: &Chat) -> AgentResult<()> {
    host.conversation()
        .with(host, |runtime| runtime.reload_main_chat(&chat.agent_id, &chat.thread_id))
        .and_then(|done| done)
        .map_err(AgentError::new)?;
    let last = host
        .conversation()
        .with(host, |runtime| runtime.loaded_snapshot(&chat.agent_id).cloned())
        .map_err(AgentError::new)?
        .and_then(|snapshot| snapshot.get("messages")?.as_array()?.iter().rev().find(|message| counts(message)).cloned());
    match last.as_ref().and_then(|message| field(message, "text")) {
        Some(text) => host.store()?.update_preview(&chat.agent_id, text)?,
        None => host.store()?.clear_preview(&chat.agent_id)?,
    }
    crate::lifecycle::emit_agents_changed(host)?;
    crate::pins::messages_deleted(host, &chat.agent_id);
    Ok(())
}

struct Done {
    rewind_id: String,
    removed: Vec<String>,
    pending: Value,
}

fn remove_rows(host: &Arc<AgentHost>, chat: &Chat, target_id: &str, tasks: i64, taken: &[String]) -> AgentResult<Done> {
    let mut rows = rows_from(host, chat, target_id)?;
    let claude = field(&chat.agent, "provider") == Some("claude");
    let taken_back = |message: &Value| delivery_id(message).is_some_and(|id| taken.iter().any(|taken| taken == id));
    for row in rows.iter_mut().filter(|row| row.removed) {
        let stays = waits(&row.message) && !taken_back(&row.message);
        row.removed = !stays && !(claude && tasks > 0 && subagents_at_work(&row.message) > 0);
    }
    let removed: Vec<String> =
        rows.iter().filter(|row| row.removed).filter_map(|row| field(&row.message, "id").map(str::to_string)).collect();
    let rewind_id = crate::files::random_uuid();
    let pending = pending_of(host, chat, &rows, target_id, &rewind_id, tasks > 0)?;
    let now = now_iso();
    database(host, |db| {
        thread_rewinds::rewind(
            db,
            &NewRewind {
                id: &rewind_id,
                agent_id: &chat.agent_id,
                thread_id: &chat.thread_id,
                target_message_id: target_id,
                message_ids: &removed,
                detail: json!({ "pending": pending, "takenBack": taken }),
                now: &now,
            },
        )
    })?;
    Ok(Done { rewind_id, removed, pending })
}

pub async fn rewind(host: &Arc<AgentHost>, input: &RewindInput, access: Access<'_>) -> AgentResult<Value> {
    let chat = chat(host, &input.agent_id)?.ok_or_else(|| AgentError::text(NOT_FOUND))?;
    let before = rows_from(host, &chat, &input.message_id)?;
    may_rewind(&before, &input.message_id, access)?;
    let known: HashSet<String> = before.iter().filter_map(|row| field(&row.message, "id").map(str::to_string)).collect();
    held(host, &input.agent_id, async {
        crate::goals::note_user_message(host, &chat.agent_id);
        crate::checkers::pause_all(host, &chat.agent_id, codebot_db::schema::now_millis());
        drain::end_plan_continuation(host, &chat.agent_id, None).await?;
        let tasks = stop_and_leave(host, &chat).await?;
        let rows = without_new_waiting(rows_from(host, &chat, &input.message_id)?, &known);
        may_rewind(&rows, &input.message_id, access)?;
        let taken = take_back_waiting(host, &chat, &rows);
        let Done { rewind_id, removed, pending } = match remove_rows(host, &chat, &input.message_id, tasks, &taken) {
            Ok(done) => done,
            Err(error) => {
                crate::mailbox::queue_controls::queue_again(host, &chat.agent_id, &taken);
                return Err(error);
            }
        };
        thread_calls::set_pending_rewind(host, &chat.thread_id, &pending).await?;
        let failed = host.turns().failed_turns().into_iter().find(|(agent, _)| *agent == chat.agent_id);
        if let Some((agent, turn)) = failed {
            host.turns().acknowledge_failed_turn(host, &agent, &turn);
        }
        reload(host, &chat)?;
        Ok(json!({ "rewindId": rewind_id, "messageCount": removed.len() }))
    })
    .await
}

pub async fn undo(host: &Arc<AgentHost>, input: &UndoInput, access: Access<'_>) -> AgentResult<()> {
    let chat = chat(host, &input.agent_id)?.ok_or_else(|| AgentError::text(UNDO_ENDED))?;
    held(host, &input.agent_id, async {
        let rewind = open_undo(host, &chat)?.filter(|rewind| rewind.id == input.rewind_id).ok_or_else(|| AgentError::text(UNDO_ENDED))?;
        let own = |message: &Value| message.get("senderMember").and_then(|member| field(member, "id")) == access.member_id;
        let messages = database(host, |db| thread_rewinds::rewound_messages(db.connection(), &rewind.id))?;
        if !access.delete_any && messages.iter().any(|message| is_request(message) && !own(message)) {
            return Err(AgentError::text(FORBIDDEN));
        }
        let previous = database(host, |db| {
            thread_rewinds::undo(db, &rewind, &now_iso())?;
            thread_rewinds::newest_open(db.connection(), &chat.thread_id)
        })?;
        let pending = previous.map_or(Value::Null, |previous| previous.detail["pending"].clone());
        let asked = thread_calls::set_pending_rewind(host, &chat.thread_id, &pending).await;
        let shown = reload(host, &chat);
        let taken: Vec<String> =
            rewind.detail["takenBack"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
        crate::mailbox::queue_controls::queue_again(host, &chat.agent_id, &taken);
        asked.and(shown)
    })
    .await
}

pub async fn recover(host: &Arc<AgentHost>) -> AgentResult<()> {
    for rewind in database(host, |db| thread_rewinds::open_rewinds(db.connection()))? {
        let mut pending = rewind.detail["pending"].clone();
        if pending.is_object() {
            pending["helpers"] = json!(false);
            thread_calls::set_pending_rewind(host, &rewind.thread_id, &pending).await?;
        }
    }
    Ok(())
}

pub fn context_cleared(host: &Arc<AgentHost>, thread_id: &str) -> AgentResult<()> {
    database(host, |db| thread_rewinds::close_open(db.connection(), thread_id, &now_iso()))
}

fn result_text(result: &Value) -> Option<String> {
    let text = field(result, "text").unwrap_or_default().trim();
    let output = field(result, "output").unwrap_or_default().trim();
    let body = match (text.is_empty(), output.is_empty()) {
        (true, true) => return None,
        (false, true) => text.to_string(),
        (true, false) => format!("```\n{output}\n```"),
        (false, false) => format!("{text}\n\n```\n{output}\n```"),
    };
    Some(body.chars().take(RESULT_LIMIT).collect())
}

pub fn take_background_result(host: &Arc<AgentHost>, result: &Value) {
    let Some(external) = field(result, "threadId") else { return };
    let owner = host.conversation().with(host, |runtime| {
        let agent = runtime.registry.agent_for_thread(external).map(str::to_string)?;
        let thread = runtime.registry.public_thread_for(external).map(str::to_string)?;
        Some((agent, thread))
    });
    let Ok(Some((agent_id, thread_id))) = owner else { return };
    let Some(body) = result_text(result) else { return };
    let intro = crate::texts::text("status.agent.earlierHelperResult");
    let message = json!({
        "id": format!("background-result:{external}:{}", field(result, "taskId").map_or_else(crate::files::random_uuid, str::to_string)),
        "author": "assistant",
        "source": "assistant",
        "text": format!("{intro}\n\n{body}"),
        "createdAt": now_iso(),
        "status": "completed",
    });
    let (own, side) = match host.store().ok().and_then(|store| store.get(&agent_id)).map(Value::Object) {
        Some(agent) => (agent.clone(), field(&agent, "threadId") != Some(thread_id.as_str())),
        None => return,
    };
    let event = "agent.background-result";
    let appended = if side {
        crate::conversation::append_side_thread_system_message(host, &agent_id, &thread_id, message, event)
    } else {
        crate::conversation::append_system_message(host, &agent_id, message, event)
    };
    if let Err(error) = appended {
        tracing::warn!(error = %error.message, "The result of an earlier helper could not go to its chat.");
    }
    host.spawn(move |host| async move {
        if let Err(error) = thread_calls::add_background_result(&host, &own, &thread_id, &body).await {
            tracing::warn!(error = %error.message, "The agent was not told the result of an earlier helper.");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(message: Value) -> RewindRow {
        RewindRow { message, removed: true, provider_session_id: None }
    }

    #[test]
    fn only_an_own_request_can_be_the_place_to_go_back_to() {
        let any = Access { member_id: None, delete_any: true };
        let guest = Access { member_id: Some("m1"), delete_any: false };
        let own = row(json!({ "id": "a", "author": "user", "source": "app", "senderMember": { "id": "m1" } }));
        let other = row(json!({ "id": "b", "author": "user", "source": "app", "senderMember": { "id": "m2" } }));
        let answer = row(json!({ "id": "c", "author": "assistant", "text": "hi" }));
        let routine = row(json!({ "id": "d", "author": "user", "source": "routine" }));
        assert!(may_rewind(&[own.clone(), answer.clone()], "a", guest).is_ok());
        assert!(may_rewind(&[own.clone(), other], "a", guest).is_err());
        assert!(may_rewind(&[answer], "c", any).is_err());
        assert!(may_rewind(&[routine], "d", any).is_err());
        assert!(may_rewind(&[], "a", any).is_err());
        let mut waiting = own;
        waiting.message["delivery"] = json!({ "id": "a", "status": "queued" });
        assert!(may_rewind(&[waiting], "a", any).is_err());
    }

    #[test]
    fn the_queue_tells_the_state_and_the_sender_of_a_message() {
        let guest = Access { member_id: Some("m1"), delete_any: false };
        let mut saved = json!({ "id": "a", "author": "user", "source": "user", "delivery": { "id": "a", "status": "starting" } });
        assert!(may_rewind(&[row(saved.clone())], "a", guest).is_err());
        with_mailbox_state(&mut saved, &json!({ "id": "a", "status": "running" }), Some(json!({ "id": "m1", "name": "Guest" })));
        assert!(may_rewind(&[row(saved.clone())], "a", guest).is_ok());
        with_mailbox_state(&mut saved, &json!({ "id": "a", "status": "queued" }), Some(json!({ "id": "m2", "name": "Other" })));
        assert_eq!(saved["senderMember"]["id"], "m1");
        assert!(waits(&saved));
    }

    #[test]
    fn a_result_shows_its_report_and_its_output() {
        assert_eq!(result_text(&json!({ "text": " done " })).as_deref(), Some("done"));
        assert_eq!(result_text(&json!({ "text": "ended", "output": "42\n" })).as_deref(), Some("ended\n\n```\n42\n```"));
        assert_eq!(result_text(&json!({ "text": "" })), None);
    }
}
