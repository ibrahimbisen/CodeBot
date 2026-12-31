//! The task methods of `AgentService` (`src/backend/agent-service.ts`: `listTasks`, `listArchivedTasks`, `readTask`,
//! `readTaskPage`, `readTaskAround`, `startTask`, `runQueuedMessageAsTask`, `branchTask`, `stopTask`, `closeTask`,
//! `reopenTask`, `renameTask`, `deleteTask`, `listTaskReads`, `markTaskRead`, `compactTaskContext`) and of
//! `HostService` (`branchAgentTask`, `listAgentTaskReads`, `markAgentTaskRead`: the reader of this app).
//!
//! A failure is the error that the IPC handler throws: `runCauseEffect` throws the cause of an `AgentLifecycleFailed`
//! (the original error), so the renderer sees the same text and reference.
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::threads::deps;
use crate::threads::store::ThreadListPosition;
use crate::threads::tasks::{self, BranchInput, sha256_hex};
use codebot_db::store::CodeBotDb;
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::sync::oneshot;

/// `TASK_STOP_WAIT_MS`: how long `closeTask` waits for the running turn of the task to end.
const TASK_STOP_WAIT_MS: u64 = 15_000;

/// `AGENT_THREAD_READS_LIMIT`.
const AGENT_THREAD_READS_LIMIT: usize = 1000;

/// `listTasks(agentId)`.
pub fn list_tasks(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<Value> {
    tasks::snapshot(host, agent_id)
}

/// `listArchivedTasks({ agentId, before })`.
pub fn list_archived_tasks(host: &Arc<AgentHost>, agent_id: &str, before: Option<&ThreadListPosition>) -> AgentResult<Value> {
    tasks::archived_page(host, agent_id, before)
}

/// `readTask(agentId, taskId)`.
pub fn read_task(host: &Arc<AgentHost>, agent_id: &str, task_id: &str) -> AgentResult<Value> {
    tasks::read(host, agent_id, task_id)
}

fn db<T>(host: &Arc<AgentHost>, work: impl FnOnce(&CodeBotDb) -> codebot_db::schema::Result<T>) -> AgentResult<T> {
    host.store()?.database().with(work)
}

fn page_conversation(agent_id: &str, thread_id: &str, page: &Value) -> Value {
    json!({
        "agentId": agent_id,
        "threadId": thread_id,
        "activeTurnId": page.get("activeTurnId").cloned().unwrap_or(Value::Null),
        "revision": page.get("revision").cloned().unwrap_or(json!(0)),
        "messages": page.get("messages").cloned().unwrap_or_else(|| json!([])),
    })
}

fn has_older(page: &Value) -> bool {
    page.get("pageInfo").and_then(|info| info.get("hasOlder")).and_then(Value::as_bool).unwrap_or(false)
}

/// `readTaskPage({ agentId, taskId, beforeMessageId, limit }, exclusions)`.
pub fn read_task_page(
    host: &Arc<AgentHost>,
    agent_id: &str,
    task_id: &str,
    before_message_id: &str,
    limit: i64,
    exclusions: &Value,
) -> AgentResult<Value> {
    let thread_id = tasks::require(host, agent_id, task_id)?.thread_id;
    host.deltas().save_agent(host, agent_id);
    let none = |has_older: bool| {
        json!({
            "conversation": { "agentId": agent_id, "threadId": thread_id, "activeTurnId": null, "revision": 0, "messages": [] },
            "hasOlder": has_older,
        })
    };
    if limit == 0 {
        let count = db(host, |conn| {
            codebot_db::conversation_queries::conversation_count_before(conn.connection(), &thread_id, before_message_id, exclusions)
        })?;
        return Ok(none(count > 0));
    }
    let Some(cursor) =
        db(host, |conn| codebot_db::conversation_queries::conversation_cursor_at(conn.connection(), &thread_id, before_message_id))?
    else {
        return Ok(none(false));
    };
    let anchor = json!({ "type": "before", "cursor": cursor });
    let page = db(host, |conn| {
        codebot_db::conversation_queries::read_conversation_page(conn.connection(), agent_id, Some(&thread_id), &anchor, limit, exclusions)
    })?;
    Ok(json!({ "conversation": page_conversation(agent_id, &thread_id, &page), "hasOlder": has_older(&page) }))
}

/// `readTaskAround({ agentId, taskId, messageId, limit }, exclusions)`.
pub fn read_task_around(
    host: &Arc<AgentHost>,
    agent_id: &str,
    task_id: &str,
    message_id: &str,
    limit: i64,
    exclusions: &Value,
) -> AgentResult<Value> {
    let thread_id = tasks::require(host, agent_id, task_id)?.thread_id;
    host.deltas().save_agent(host, agent_id);
    let anchor = json!({ "type": "around", "messageId": message_id });
    let page = db(host, |conn| {
        codebot_db::conversation_queries::read_conversation_page(conn.connection(), agent_id, Some(&thread_id), &anchor, limit, exclusions)
    })?;
    let last = page
        .get("messages")
        .and_then(Value::as_array)
        .and_then(|messages| messages.last())
        .and_then(|message| message.get("id"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let has_newer = match last {
        Some(last) => db(host, |conn| {
            codebot_db::conversation_queries::conversation_has_after(conn.connection(), &thread_id, &last, exclusions)
        })?,
        None => false,
    };
    Ok(json!({
        "conversation": page_conversation(agent_id, &thread_id, &page),
        "hasOlder": has_older(&page),
        "hasNewer": has_newer,
    }))
}

/// `StartAgentTaskInput`.
#[derive(Debug, Clone, PartialEq)]
pub struct StartTaskInput {
    pub agent_id: String,
    pub text: String,
    pub attachment_draft_ids: Option<Vec<String>>,
    pub client_message_id: Option<String>,
    pub from_other_device: bool,
}

/// `userSendKey(sender, agentId, clientMessageId)`.
fn user_send_key(sender: &Value, agent_id: &str, client_message_id: &str) -> String {
    let sender_id = sender.get("id").cloned().filter(|id| !id.is_null()).unwrap_or(Value::Null);
    let text = serde_json::to_string(&json!([sender_id, agent_id, client_message_id])).unwrap_or_default();
    format!("user-send:{}", sha256_hex(&text))
}

/// `startTask(input, sender, timezone, fromChrome)`: a new thread with the person's first message. A second call with
/// the same client message id gives the same task.
pub async fn start_task(
    host: &Arc<AgentHost>,
    input: StartTaskInput,
    sender: Value,
    timezone: Option<String>,
    from_chrome: bool,
) -> AgentResult<Value> {
    let Some(client_message_id) = input.client_message_id.clone() else {
        return start_new_task(host, &input, sender, timezone, from_chrome).await;
    };
    let key = user_send_key(&sender, &input.agent_id, &client_message_id);
    let waiting = {
        let mut starts = pending_starts(host);
        starts.get_mut(&key).map(|waiters| {
            let (sender, receiver) = oneshot::channel();
            waiters.push(sender);
            receiver
        })
    };
    if let Some(receiver) = waiting {
        return receiver.await.unwrap_or_else(|_| Err(AgentError::text("error.app.notReady")));
    }
    if let Some(started_task_id) = deps::task_id_for_key(host, &key)? {
        if tasks::has(host, &input.agent_id, &started_task_id)? {
            return tasks::public_task(host, &tasks::require(host, &input.agent_id, &started_task_id)?);
        }
        deps::forget_idempotency_key(host, &key)?;
    }
    pending_starts(host).insert(key.clone(), Vec::new());
    let mut in_flight = StartInFlight { host: Arc::clone(host), key, result: None };
    let result = start_new_task(host, &input, sender, timezone, from_chrome).await;
    in_flight.result = Some(result.clone());
    result
}

struct StartInFlight {
    host: Arc<AgentHost>,
    key: String,
    result: Option<AgentResult<Value>>,
}

impl Drop for StartInFlight {
    fn drop(&mut self) {
        let waiters = pending_starts(&self.host).remove(&self.key).unwrap_or_default();
        let Some(result) = &self.result else { return };
        for waiter in waiters {
            let _ = waiter.send(result.clone());
        }
    }
}

/// `#pendingTaskStarts`.
fn pending_starts(host: &Arc<AgentHost>) -> std::sync::MutexGuard<'_, crate::threads::PendingStarts> {
    host.threads().pending_starts()
}

async fn start_new_task(
    host: &Arc<AgentHost>,
    input: &StartTaskInput,
    sender: Value,
    timezone: Option<String>,
    from_chrome: bool,
) -> AgentResult<Value> {
    if !deps::visible_agent_ids(host)?.contains(&input.agent_id) {
        return Err(AgentError::new(crate::texts::text_with(
            "error.agent.unknown",
            &[("id", crate::texts::Param::Text(&input.agent_id))],
        )));
    }
    if crate::delivery::clear_command(&input.text, input.attachment_draft_ids.as_ref().is_some_and(|ids| !ids.is_empty())) {
        return Err(AgentError::text("error.agent.clearNewThread"));
    }
    let first_draft = input.attachment_draft_ids.as_ref().and_then(|ids| ids.first());
    let trimmed = codebot_runtime::js_text::js_trim(&input.text);
    let title_text = if !trimmed.is_empty() {
        trimmed.to_string()
    } else if let Some(draft) = first_draft {
        deps::draft_name(host, draft)?.unwrap_or_default()
    } else {
        String::new()
    };
    let task = tasks::create(host, &input.agent_id, &title_text, "user")?;
    tasks::changed(host, &task.agent_id)?;
    let mut message = serde_json::Map::new();
    message.insert("agentId".into(), json!(task.agent_id));
    message.insert("taskId".into(), json!(task.task_id));
    message.insert("text".into(), json!(input.text));
    if let Some(ids) = &input.attachment_draft_ids {
        message.insert("attachmentDraftIds".into(), json!(ids));
    }
    if let Some(id) = &input.client_message_id {
        message.insert("clientMessageId".into(), json!(id));
    }
    if let Err(error) = deps::send_message(host, Value::Object(message), sender, timezone, from_chrome, input.from_other_device).await {
        tasks::discard(host, &task)?;
        tasks::changed(host, &task.agent_id)?;
        return Err(error);
    }
    tasks::public_task(host, &task)
}

/// `runQueuedMessageAsTask({ agentId, deliveryId })`: a queued message of the main chat runs in a new thread.
pub async fn run_queued_message_as_task(host: &Arc<AgentHost>, agent_id: &str, delivery_id: &str) -> AgentResult<Value> {
    if deps::channel_assignment_for_delivery(host, delivery_id)?.is_some() {
        return Err(AgentError::text("error.backend.useChannelTaskControls"));
    }
    let context = deps::get_delivery(host, delivery_id)?.filter(|context| {
        let delivery = context.get("delivery");
        let field = |key: &str| delivery.and_then(|delivery| delivery.get(key)).and_then(Value::as_str);
        field("recipientAgentId") == Some(agent_id) && field("status") == Some("queued")
    });
    let Some(context) = context else {
        return Err(AgentError::text("error.backend.queuedMessageUnavailable"));
    };
    let text = context.get("delivery").and_then(|delivery| delivery.get("text")).and_then(Value::as_str).unwrap_or_default();
    let task = tasks::create(host, agent_id, text, "user")?;
    if let Err(error) = deps::move_to_task(host, agent_id, delivery_id, &task.task_id).await {
        tasks::discard(host, &task)?;
        return Err(error);
    }
    if let Some(agent) = host.store()?.get(agent_id) {
        let thread_id = agent.get("threadId").and_then(Value::as_str).map(str::to_string);
        host.conversation()
            .with(host, |runtime| {
                runtime.ensure_snapshot(agent_id, thread_id.as_deref())?;
                let target = codebot_runtime::conversation_runtime::Target::Agent(agent_id.to_string());
                runtime.edit_snapshot(&target, |snapshot| {
                    if let Some(messages) = snapshot.get_mut("messages").and_then(Value::as_array_mut) {
                        messages.retain(|message| message.get("id").and_then(Value::as_str) != Some(delivery_id));
                    }
                });
                runtime.emit_conversation(&target, Some("queue.message-moved-to-task"), Some(json!({ "deliveryId": delivery_id })))
            })
            .map_err(AgentError::new)?
            .map_err(AgentError::new)?;
    }
    deps::emit_queue(host, agent_id);
    tasks::changed(host, agent_id)?;
    deps::schedule_drain(host, agent_id);
    tasks::public_task(host, &task)
}

/// `branchTask(input, readerId)` (`HostService.branchAgentTask` gives the reader of this app).
pub async fn branch_task(host: &Arc<AgentHost>, input: &BranchInput, reader_id: &str) -> AgentResult<Value> {
    if !deps::visible_agent_ids(host)?.contains(&input.agent_id) {
        return Err(AgentError::new(crate::texts::text_with(
            "error.agent.unknown",
            &[("id", crate::texts::Param::Text(&input.agent_id))],
        )));
    }
    let task = tasks::branch(host, input).await.map_err(|failure| failure.cause)?;
    if let Some(through) = task.branch.as_ref().map(|branch| branch.through_message_id.clone()) {
        deps::mark_thread_read(host, reader_id, &task.thread_id, &through, &json!({}))?;
    }
    tasks::changed(host, &task.agent_id)?;
    tasks::public_task(host, &task)
}

/// `#returnTaskAnswers(task)`.
async fn return_task_answers(host: &Arc<AgentHost>, agent_id: &str, task_id: &str) -> AgentResult<()> {
    let moved = deps::return_task_answers(host, agent_id, task_id).await?;
    if moved > 0 {
        deps::emit_queue(host, agent_id);
        deps::schedule_drain(host, agent_id);
    }
    Ok(())
}

/// `stopTask({ agentId, taskId })`: the person stops the task.
pub async fn stop_task(host: &Arc<AgentHost>, agent_id: &str, task_id: &str) -> AgentResult<()> {
    stop_task_by(host, agent_id, task_id, true).await
}

async fn stop_task_by(host: &Arc<AgentHost>, agent_id: &str, task_id: &str, by_user: bool) -> AgentResult<()> {
    let task = tasks::require(host, agent_id, task_id)?;
    deps::end_plan_continuation(host, &task.agent_id, Some(&task.task_id))?;
    for message in deps::queued_task_messages(host, &task.agent_id, &task.task_id, false)? {
        let delivery_id = message.get("deliveryId").and_then(Value::as_str).unwrap_or_default();
        deps::cancel_queued_message(host, &task.agent_id, delivery_id).await?;
    }
    let turn_id = tasks::loaded_active_turn(host, &task.thread_id)?.filter(|turn| !turn.is_empty());
    if let Some(turn_id) = turn_id {
        tasks::mark_stopped(host, &task.task_id, &turn_id, by_user);
        deps::stop_task_turn(host, &task.agent_id, &task.task_id, &turn_id, &task.thread_id).await?;
    } else if by_user {
        tasks::release_after_lost_work(host, &task.task_id).await?;
    }
    tasks::changed(host, &task.agent_id)
}

/// `closeTask({ agentId, taskId })`: stops the task, waits up to 15 s for its turn to end, then closes it.
pub async fn close_task(host: &Arc<AgentHost>, agent_id: &str, task_id: &str) -> AgentResult<()> {
    let found = tasks::require(host, agent_id, task_id)?;
    let running = match tasks::loaded_active_turn(host, &found.thread_id)? {
        Some(turn) if !turn.is_empty() => Some(tasks::turn_end(host, &found.task_id)),
        _ => None,
    };
    return_task_answers(host, agent_id, task_id).await?;
    stop_task_by(host, agent_id, task_id, false).await?;
    if let Some(running) = running {
        let _ = host.threads().clock.timeout(TASK_STOP_WAIT_MS, running.wait()).await;
    }
    return_task_answers(host, agent_id, task_id).await?;
    let task = tasks::require(host, agent_id, task_id)?;
    if deps::task_busy(host, &task.agent_id, &task.task_id)? {
        return Err(AgentError::text("error.backend.threadStillRunning"));
    }
    tasks::close(host, &task)?;
    tasks::release_held_requests(host, &task).await?;
    deps::expire_detached(host, &task.agent_id, &task.thread_id);
    deps::memory_thread_closed(host, &task.agent_id, &task.thread_id).await?;
    deps::schedule_drain(host, &task.agent_id);
    Ok(())
}

/// `reopenTask({ agentId, taskId })`.
pub fn reopen_task(host: &Arc<AgentHost>, agent_id: &str, task_id: &str) -> AgentResult<()> {
    tasks::reopen(host, &tasks::require(host, agent_id, task_id)?)?;
    deps::schedule_drain(host, agent_id);
    Ok(())
}

/// `renameTask({ agentId, taskId }, title)`.
pub fn rename_task(host: &Arc<AgentHost>, agent_id: &str, task_id: &str, title: &str) -> AgentResult<()> {
    tasks::rename(host, &tasks::require(host, agent_id, task_id)?, title)
}

/// `deleteTask({ agentId, taskId })`.
pub async fn delete_task(host: &Arc<AgentHost>, agent_id: &str, task_id: &str) -> AgentResult<()> {
    let found = tasks::require(host, agent_id, task_id)?;
    if tasks::loaded_active_turn(host, &found.thread_id)?.is_some_and(|turn| !turn.is_empty()) {
        return Err(AgentError::text("error.backend.threadStillRunning"));
    }
    let was_open = found.is_open();
    if was_open {
        tasks::close(host, &found)?;
    }
    let task = found;
    deps::expire_detached(host, &task.agent_id, &task.thread_id);
    deps::memory_forget_thread(host, &task.agent_id, &task.thread_id).await?;
    return_task_answers(host, &task.agent_id, &task.task_id).await?;
    for message in deps::queued_task_messages(host, &task.agent_id, &task.task_id, true)? {
        let delivery_id = message.get("deliveryId").and_then(Value::as_str).unwrap_or_default();
        deps::cancel_queued_message(host, &task.agent_id, delivery_id).await?;
    }
    if deps::task_busy(host, &task.agent_id, &task.task_id)? {
        if was_open {
            tasks::reopen(host, &task)?;
        }
        return Err(AgentError::text("error.backend.threadStillRunning"));
    }
    tasks::release_held_requests(host, &task).await?;
    deps::delete_task_messages(host, &task.agent_id, &task.task_id).await?;
    if deps::task_busy(host, &task.agent_id, &task.task_id)? {
        return Err(AgentError::text("error.backend.threadStillRunning"));
    }
    deps::forget_execution_thread(host, &task.thread_id).await?;
    if deps::task_busy(host, &task.agent_id, &task.task_id)? {
        return Err(AgentError::text("error.backend.threadStillRunning"));
    }
    tasks::delete(host, &task)?;
    deps::pins_messages_deleted(host, &task.agent_id);
    deps::unshare_browser_thread(host, &task.thread_id);
    deps::schedule_drain(host, &task.agent_id);
    Ok(())
}

/// `listTaskReads(agentId, memberId, options)`: the read state of each open task (at most 1000).
pub fn list_task_reads(host: &Arc<AgentHost>, agent_id: &str, member_id: &str, options: &Value) -> AgentResult<Value> {
    let snapshot = tasks::snapshot(host, agent_id)?;
    let mut reads = Vec::new();
    for task in snapshot.get("tasks").and_then(Value::as_array).into_iter().flatten() {
        if task.get("state").and_then(Value::as_str) == Some("closed") {
            continue;
        }
        if reads.len() == AGENT_THREAD_READS_LIMIT {
            break;
        }
        let thread_id = task.get("threadId").and_then(Value::as_str).unwrap_or_default();
        let mut read = serde_json::Map::new();
        read.insert("taskId".into(), task.get("id").cloned().unwrap_or(Value::Null));
        read.extend(deps::read_thread(host, member_id, thread_id, options)?);
        reads.push(Value::Object(read));
    }
    Ok(Value::Array(reads))
}

/// `markTaskRead({ agentId, taskId, throughMessageId }, memberId, options)`: also the service event `taskRead`.
pub fn mark_task_read(
    host: &Arc<AgentHost>,
    agent_id: &str,
    task_id: &str,
    through_message_id: &str,
    member_id: &str,
    options: &Value,
) -> AgentResult<Value> {
    let task = tasks::require(host, agent_id, task_id)?;
    let mut state = serde_json::Map::new();
    state.insert("taskId".into(), json!(task.task_id));
    state.extend(deps::mark_thread_read(host, member_id, &task.thread_id, through_message_id, options)?);
    let unread = state.get("unreadCount").cloned().unwrap_or(Value::Null);
    host.services().agent_events().publish("taskRead", &json!([task.agent_id, task.task_id, unread]));
    Ok(Value::Object(state))
}

/// `HostService.listAgentTaskReads(agentId)`.
pub async fn list_agent_task_reads(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<Value> {
    let reader = deps::current_reader_id(host).await?;
    list_task_reads(host, agent_id, &reader, &json!({}))
}

/// `HostService.markAgentTaskRead(input)`.
pub async fn mark_agent_task_read(host: &Arc<AgentHost>, agent_id: &str, task_id: &str, through_message_id: &str) -> AgentResult<Value> {
    let reader = deps::current_reader_id(host).await?;
    mark_task_read(host, agent_id, task_id, through_message_id, &reader, &json!({}))
}

/// `HostService.branchAgentTask(input)`.
pub async fn branch_agent_task(host: &Arc<AgentHost>, input: &BranchInput) -> AgentResult<Value> {
    let reader = deps::current_reader_id(host).await?;
    branch_task(host, input, &reader).await
}

/// `compactTaskContext({ agentId, taskId })`.
pub async fn compact_task_context(host: &Arc<AgentHost>, agent_id: &str, task_id: &str) -> AgentResult<()> {
    deps::compact_task_context(host, agent_id, task_id).await
}

// ---- the `AgentService` trait of `codebot_app_services` (the other channel groups) ----

/// The text when the host has stopped.
const STOPPED: &str = "The agent service has stopped.";

/// Runs `work` on the agent thread of `host`.
async fn on_agent_thread<T, F, Fut>(host: &AgentHost, work: F) -> AgentResult<T>
where
    T: Send + 'static,
    F: FnOnce(Arc<AgentHost>) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = AgentResult<T>> + 'static,
{
    let host = host.arc().ok_or_else(|| AgentError::new(STOPPED))?;
    host.run(work).await?
}

fn text_field(input: &Value, key: &str) -> String {
    input.get(key).and_then(Value::as_str).unwrap_or_default().to_string()
}

/// `AgentTaskInput` as the service gets it (the caller checked it).
fn task_input(input: &Value) -> (String, String) {
    (text_field(input, "agentId"), text_field(input, "taskId"))
}

/// `AgentService.listTasks(agentId)`.
pub async fn service_list_tasks(host: &AgentHost, agent_id: &str) -> AgentResult<Value> {
    let agent_id = agent_id.to_string();
    on_agent_thread(host, move |host| async move { list_tasks(&host, &agent_id) }).await
}

/// `AgentService.startTask(input, sender, timezone)`.
pub async fn service_start_task(host: &AgentHost, input: Value, sender: Value, timezone: Option<&str>) -> AgentResult<Value> {
    let timezone = timezone.map(str::to_string);
    let input = StartTaskInput {
        agent_id: text_field(&input, "agentId"),
        text: text_field(&input, "text"),
        attachment_draft_ids: input.get("attachmentDraftIds").and_then(Value::as_array).map(|ids| {
            ids.iter().filter_map(|id| id.as_str().map(str::to_string)).collect()
        }),
        client_message_id: input.get("clientMessageId").and_then(Value::as_str).map(str::to_string),
        from_other_device: false,
    };
    on_agent_thread(host, move |host| async move { start_task(&host, input, sender, timezone, false).await }).await
}

/// `AgentService.closeTask(input)`.
pub async fn service_close_task(host: &AgentHost, input: Value) -> AgentResult<()> {
    let (agent_id, task_id) = task_input(&input);
    on_agent_thread(host, move |host| async move { close_task(&host, &agent_id, &task_id).await }).await
}

/// `AgentService.reopenTask(input)`.
pub async fn service_reopen_task(host: &AgentHost, input: Value) -> AgentResult<()> {
    let (agent_id, task_id) = task_input(&input);
    on_agent_thread(host, move |host| async move { reopen_task(&host, &agent_id, &task_id) }).await
}

/// `AgentService.readTask(agentId, taskId)`.
pub async fn service_read_task(host: &AgentHost, agent_id: &str, task_id: &str) -> AgentResult<Value> {
    let (agent_id, task_id) = (agent_id.to_string(), task_id.to_string());
    on_agent_thread(host, move |host| async move { read_task(&host, &agent_id, &task_id) }).await
}

/// `AgentService.branchTask(input, readerId)`.
pub async fn service_branch_task(host: &AgentHost, input: Value, reader_id: &str) -> AgentResult<Value> {
    let reader_id = reader_id.to_string();
    let input = BranchInput {
        agent_id: text_field(&input, "agentId"),
        task_id: input.get("taskId").and_then(Value::as_str).map(str::to_string),
        message_id: text_field(&input, "messageId"),
        request_id: text_field(&input, "requestId"),
    };
    on_agent_thread(host, move |host| async move { branch_task(&host, &input, &reader_id).await }).await
}

/// `AgentService.listTaskReads(agentId, memberId, options)`.
pub async fn service_list_task_reads(
    host: &AgentHost,
    agent_id: &str,
    member_id: &str,
    options: Value,
) -> AgentResult<Vec<Value>> {
    let (agent_id, member_id) = (agent_id.to_string(), member_id.to_string());
    let reads = on_agent_thread(host, move |host| async move { list_task_reads(&host, &agent_id, &member_id, &options) })
        .await?;
    Ok(reads.as_array().cloned().unwrap_or_default())
}

/// `AgentService.markTaskRead(input, memberId, options)`.
pub async fn service_mark_task_read(host: &AgentHost, input: Value, member_id: &str, options: Value) -> AgentResult<Value> {
    let (agent_id, task_id) = task_input(&input);
    let through = text_field(&input, "throughMessageId");
    let member_id = member_id.to_string();
    on_agent_thread(host, move |host| async move {
        mark_task_read(&host, &agent_id, &task_id, &through, &member_id, &options)
    })
    .await
}
