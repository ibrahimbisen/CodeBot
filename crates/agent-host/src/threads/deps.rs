//! The calls of the task, wait and channel parts into the parts of other owners, in one place.
//!
//! Each function keeps the TS name and says its owner. A function whose owner has not landed its Rust part yet answers
//! as that part answers with no stored data (a read of an empty mailbox: no deliveries) or fails with
//! `error.app.notReady` (a write). When the owner lands it, only this file changes.
//!
//! The mailbox (AGENT-MAILBOX: `MailboxStore`, `QueueControls`, `MailboxSync`) has landed: its calls here go to
//! `crate::mailbox`, except `enqueue` (the replay of `tests/agent_tasks.rs` has no drain on its TS side yet).
//! `#interruptTurn` and `#steerAfterFailedStop` go to `crate::delivery`, the compaction to `host.compaction()`, the
//! reader to `crate::reads`, `#sendMessage` to `crate::delivery::send_message` (2026-12-15). Not landed: attention
//! (`expireDetached`), the memory review and the browser (`threadClosed`, `forgetThread`, `unshareThread`).
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::sync::Arc;

// ---- the mailbox (AGENT-MAILBOX, landed: `crate::mailbox`) ----

/// `TaskWork` of `mailbox-store.ts`.
pub use crate::mailbox::queries::TaskWork;

/// `mailbox.taskWork(agentId)`.
pub fn task_work(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<HashMap<String, TaskWork>> {
    Ok(host.mailbox().with(|mailbox| mailbox.task_work(agent_id)).into_iter().collect())
}

/// `mailbox.awaitedThreadRequests()`: `[{ deliveryId, senderAgentId, taskId, messageId, recipientAgentId, status }]`.
pub fn awaited_thread_requests(host: &Arc<AgentHost>) -> AgentResult<Vec<Value>> {
    let requests = host.mailbox().with(|mailbox| mailbox.awaited_thread_requests());
    Ok(requests.iter().map(crate::mailbox::queries::AwaitedRequest::to_value).collect())
}

/// `mailbox.laneActive(agentId, taskId)`.
pub fn lane_active(host: &Arc<AgentHost>, agent_id: &str, task_id: &str) -> AgentResult<bool> {
    Ok(host.mailbox().with(|mailbox| mailbox.lane_active(agent_id, Some(task_id))))
}

/// `mailbox.taskBusy(agentId, taskId)`.
pub fn task_busy(host: &Arc<AgentHost>, agent_id: &str, task_id: &str) -> AgentResult<bool> {
    Ok(host.mailbox().with(|mailbox| mailbox.task_busy(agent_id, task_id)))
}

/// `mailbox.taskIdForDelivery(deliveryId)`.
pub fn task_id_for_delivery(host: &Arc<AgentHost>, delivery_id: &str) -> AgentResult<Option<String>> {
    Ok(host.mailbox().with(|mailbox| mailbox.task_id_for_delivery(delivery_id)))
}

/// `mailbox.deliveryForKey(key)`: the delivery context `{ message, delivery }`.
pub fn delivery_for_key(host: &Arc<AgentHost>, key: &str) -> AgentResult<Option<Value>> {
    host.mailbox().with(|mailbox| mailbox.delivery_for_key(key))
}

/// `mailbox.taskIdForKey(key)`.
pub fn task_id_for_key(host: &Arc<AgentHost>, key: &str) -> AgentResult<Option<String>> {
    Ok(host.mailbox().with(|mailbox| mailbox.task_id_for_key(key)))
}

/// `mailbox.forgetIdempotencyKey(key)`.
pub fn forget_idempotency_key(host: &Arc<AgentHost>, key: &str) -> AgentResult<()> {
    host.mailbox().with(|mailbox| mailbox.forget_idempotency_key(key));
    Ok(())
}

/// `mailbox.getDelivery(deliveryId)`: the delivery context `{ message, delivery }`.
pub fn get_delivery(host: &Arc<AgentHost>, delivery_id: &str) -> AgentResult<Option<Value>> {
    host.mailbox().with(|mailbox| mailbox.get_delivery(delivery_id))
}

/// `mailbox.findDeliveriesByTurn(agentId, turnId)`: delivery contexts.
pub fn find_deliveries_by_turn(host: &Arc<AgentHost>, agent_id: &str, turn_id: &str) -> AgentResult<Vec<Value>> {
    host.mailbox().with(|mailbox| mailbox.find_deliveries_by_turn(agent_id, turn_id))
}

/// `mailbox.openTeammateRequestIds(agentId, turnId)`.
pub fn open_teammate_request_ids(host: &Arc<AgentHost>, agent_id: &str, turn_id: &str) -> AgentResult<Vec<String>> {
    host.mailbox().with(|mailbox| mailbox.open_teammate_request_ids(agent_id, turn_id))
}

/// `mailbox.openRequestsHeldByTask(agentId, taskId)`.
pub fn open_requests_held_by_task(host: &Arc<AgentHost>, agent_id: &str, task_id: &str) -> AgentResult<Vec<String>> {
    Ok(host.mailbox().with(|mailbox| mailbox.open_requests_held_by_task(agent_id, task_id)))
}

/// `mailbox.requestSenderAgentId(requestId)`.
pub fn request_sender_agent_id(host: &Arc<AgentHost>, request_id: &str) -> AgentResult<Option<String>> {
    Ok(host.mailbox().with(|mailbox| mailbox.request_sender_agent_id(request_id)))
}

/// `mailbox.taskRequesterIds(taskId)`.
pub fn task_requester_ids(host: &Arc<AgentHost>, task_id: &str) -> AgentResult<Vec<String>> {
    Ok(host.mailbox().with(|mailbox| mailbox.task_requester_ids(task_id)))
}

/// The carried audience of the agent messages of a task (`None`: no record, as after a restart).
pub fn task_audience_ids(host: &Arc<AgentHost>, task_id: &str) -> Option<Vec<String>> {
    host.mailbox().with(|mailbox| mailbox.task_audience_ids(task_id))
}

/// `mailbox.requestsLeftByTask(agentId, taskId)`.
pub fn requests_left_by_task(host: &Arc<AgentHost>, agent_id: &str, task_id: &str) -> AgentResult<Vec<String>> {
    Ok(host.mailbox().with(|mailbox| mailbox.requests_left_by_task(agent_id, task_id)))
}

/// `mailbox.taskAwaitsTeammate(agentId, taskId)`.
pub fn task_awaits_teammate(host: &Arc<AgentHost>, agent_id: &str, task_id: &str) -> AgentResult<bool> {
    Ok(host.mailbox().with(|mailbox| mailbox.task_awaits_teammate(agent_id, task_id)))
}

/// `mailbox.taskAwaitsAgent(agentId, taskId)`.
pub fn task_awaits_agent(host: &Arc<AgentHost>, agent_id: &str, task_id: &str) -> AgentResult<bool> {
    Ok(host.mailbox().with(|mailbox| mailbox.task_awaits_agent(agent_id, task_id)))
}

/// `mailbox.unfinishedTaskDeliveries()`: `[{ agentId, deliveryId, taskId, queued }]`.
pub fn unfinished_task_deliveries(host: &Arc<AgentHost>) -> AgentResult<Vec<Value>> {
    let works = host.mailbox().with(|mailbox| mailbox.unfinished_task_deliveries());
    Ok(works
        .into_iter()
        .map(|work| {
            serde_json::json!({
                "agentId": work.agent_id,
                "deliveryId": work.delivery_id,
                "taskId": work.task_id,
                "queued": work.queued,
            })
        })
        .collect())
}

/// `mailbox.queuedTaskMessages(agentId, taskId, { teammateAnswers })`: `[{ deliveryId, ... }]`.
pub fn queued_task_messages(
    host: &Arc<AgentHost>,
    agent_id: &str,
    task_id: &str,
    teammate_answers: bool,
) -> AgentResult<Vec<Value>> {
    host.mailbox().with(|mailbox| mailbox.queued_task_messages(agent_id, task_id, Some(teammate_answers)))
}

/// `mailbox.draftName(draftId)`.
pub fn draft_name(host: &Arc<AgentHost>, draft_id: &str) -> AgentResult<Option<String>> {
    Ok(host.mailbox().with(|mailbox| mailbox.draft_name(draft_id)))
}

/// `mailbox.enqueue(input)` (an Effect that fails with `MailboxOperationFailed`): the receipt of the message. The
/// caller then runs `#queued` (the queue sync events and the drain).
pub async fn enqueue(host: &Arc<AgentHost>, input: Value) -> AgentResult<Value> {
    host.mailbox().enqueue(crate::mailbox::EnqueueInput::from_value(&input), crate::mailbox::Io::Spawn).await
}

/// `mailbox.cancelNow(agentId, deliveryId)` (`storedSync`).
pub fn cancel_now(host: &Arc<AgentHost>, agent_id: &str, delivery_id: &str) -> AgentResult<()> {
    host.mailbox().with(|mailbox| mailbox.cancel_now(agent_id, delivery_id))
}

/// `mailbox.markTerminal(deliveryId, status, error)`.
pub async fn mark_terminal(host: &Arc<AgentHost>, delivery_id: &str, status: &str, error: &str) -> AgentResult<()> {
    host.mailbox().with(|mailbox| mailbox.mark_terminal(delivery_id, status, Some(error)))
}

/// `mailbox.moveToTask(agentId, deliveryId, taskId)`.
pub async fn move_to_task(host: &Arc<AgentHost>, agent_id: &str, delivery_id: &str, task_id: &str) -> AgentResult<()> {
    host.mailbox().with(|mailbox| mailbox.move_to_task(agent_id, delivery_id, task_id))
}

/// `mailbox.returnTaskAnswers(agentId, taskId)`: how many answers moved back to the main chat.
pub async fn return_task_answers(host: &Arc<AgentHost>, agent_id: &str, task_id: &str) -> AgentResult<usize> {
    host.mailbox().with(|mailbox| mailbox.return_task_answers(agent_id, task_id))
}

/// `mailbox.deleteTaskMessages(agentId, taskId)`.
pub async fn delete_task_messages(host: &Arc<AgentHost>, agent_id: &str, task_id: &str) -> AgentResult<()> {
    host.mailbox().delete_task_messages(agent_id, task_id, crate::mailbox::Io::Spawn).await
}

/// `mailbox.resolveAttachment(attachmentId)`: `{ path, name, mimeType }` of a stored file.
pub async fn resolve_attachment(host: &Arc<AgentHost>, attachment_id: &str) -> AgentResult<Option<Value>> {
    let file = host.mailbox().resolve_attachment(attachment_id, crate::mailbox::Io::Spawn).await?;
    Ok(file.map(|file| file.to_value()))
}

/// `mailbox.stageGeneratedCopy({ sourcePath, name, mimeType, ownerAgentId, ownerThreadId })`: the staged attachment
/// summary.
pub async fn stage_generated_copy(host: &Arc<AgentHost>, input: Value) -> AgentResult<Value> {
    let text = |key: &str| input.get(key).and_then(Value::as_str).map(str::to_string);
    let copy = crate::mailbox::files::GeneratedInput {
        source_path: text("sourcePath"),
        name: text("name"),
        mime_type: text("mimeType"),
        owner_agent_id: text("ownerAgentId"),
        owner_thread_id: input.get("ownerThreadId").map(|_| text("ownerThreadId")),
        ..Default::default()
    };
    host.mailbox().stage_generated_file(copy, crate::mailbox::Io::Spawn).await
}

/// `mailbox.persistGeneratedAttachmentsWith(staged, eventType, write)`: runs `write` in the transaction that stores the
/// staged files.
pub fn persist_generated_attachments_with<T>(
    host: &Arc<AgentHost>,
    staged: &[String],
    event_type: &str,
    write: impl FnOnce(&codebot_db::store::CodeBotDb) -> codebot_db::schema::Result<T>,
) -> AgentResult<T> {
    host.mailbox().with(|mailbox| mailbox.persist_generated_attachments_with(staged, event_type, write))
}

/// `mailbox.persistGeneratedAttachmentsWithConversation(chat, eventType, detail, staged)`: the stored conversation.
pub fn persist_generated_attachments_with_conversation(
    host: &Arc<AgentHost>,
    chat: &Value,
    event_type: &str,
    detail: &Value,
    staged: &[String],
) -> AgentResult<Value> {
    host.mailbox()
        .with(|mailbox| mailbox.persist_generated_attachments_with_conversation(chat, event_type, detail, staged))
}

/// `mailbox.discardStagedGeneratedAttachments(staged)` (its failure is ignored by the callers).
pub async fn discard_staged_generated_attachments(host: &Arc<AgentHost>, staged: &[String]) -> AgentResult<()> {
    host.mailbox().discard_staged_generated_attachments(staged, crate::mailbox::Io::Spawn).await
}

/// `AgentService.cancelQueuedMessage(agentId, deliveryId)`: `queue.cancel` (`AgentLifecycleFailed` with the cause).
pub async fn cancel_queued_message(host: &Arc<AgentHost>, agent_id: &str, delivery_id: &str) -> AgentResult<()> {
    crate::mailbox::queue_controls::cancel(host, agent_id, delivery_id).map_err(|failure| AgentError::new(failure.message))
}

/// `MailboxSync.emitQueue(agentId)`: sends the queue events of the agent (`crate::mailbox::sync::emit_queue`).
pub fn emit_queue(host: &Arc<AgentHost>, agent_id: &str) {
    crate::mailbox::sync::emit_queue(host, agent_id);
}

// ---- the drain (AGENT-ENGINES) ----

/// `#drain.scheduleDrain(agentId)` (fire and forget).
pub fn schedule_drain(host: &Arc<AgentHost>, agent_id: &str) {
    host.schedule_drain(agent_id);
}

/// `#drain.endPlanContinuation(agentId, taskId)`. TypeScript runs it at once (nothing in it waits), so it runs at once
/// here too, on the agent thread, and not as a request of the drain queue (which would let the calls sent meanwhile run
/// first: the "races" replay of `tests/agent_tasks.rs`, a rename and a reopen beside a close). It is the drain
/// scheduler's own `endPlanContinuation` on the state of [`Engines::drain_read`] (it changes no scheduler state, only
/// calls ports): the plan ports are answered by the runtime service, as in a drain request, the others by the host's
/// port table.
///
/// [`Engines::drain_read`]: codebot_runtime::host_ports::engines::Engines::drain_read
pub fn end_plan_continuation(host: &Arc<AgentHost>, agent_id: &str, task_id: Option<&str>) -> AgentResult<()> {
    let engines = host.engines()?;
    let mut ports = PlanPorts {
        plan: codebot_runtime::host_ports::native::NativePorts::new(Arc::clone(engines.service())),
        host: crate::engine_routes::InlinePorts { host, scope: "drain" },
    };
    engines
        .drain_read(None, &mut ports, |drain, ports| drain.end_plan_continuation(ports, agent_id, task_id))
        .map_err(|error| match error {
            codebot_runtime::turn_lifecycle::TurnError::Port(message) => AgentError::new(message),
            codebot_runtime::turn_lifecycle::TurnError::Unsupported(why) => AgentError::new(why),
        })
}

/// The ports of [`end_plan_continuation`]: `planContinuation.*` from the runtime service, the rest from the host.
struct PlanPorts<'a> {
    plan: codebot_runtime::host_ports::native::NativePorts,
    host: crate::engine_routes::InlinePorts<'a>,
}

impl codebot_runtime::turn_lifecycle::TurnPorts for PlanPorts<'_> {
    fn call(&mut self, name: &str, args: &[Value]) -> codebot_runtime::turn_lifecycle::PortResult {
        match self.plan.call(name, args) {
            Some(answer) => answer,
            None => self.host.call(name, args),
        }
    }

    fn put_snapshot(&mut self, agent_id: &str, thread_id: &str, snapshot: &Value) {
        self.host.put_snapshot(agent_id, thread_id, snapshot);
    }
}

/// `#drain.taskHold(agentId, taskId)`: the reason the queued work of a task waits.
pub fn task_hold(host: &Arc<AgentHost>, agent_id: &str, task_id: &str) -> AgentResult<Option<String>> {
    Ok(crate::engine_routes::drain::task_hold(host, agent_id, task_id)?.map(str::to_string))
}

// ---- delivery and turns (RT-WIRE3) ----

/// `#sendMessage(input, sender, timezone, fromChrome)`: the delivery of the main chat (`agent:send-message`), with the
/// `taskId` of the new thread. The first message of a new thread goes this way (`startTask`).
pub async fn send_message(
    host: &Arc<AgentHost>,
    input: Value,
    sender: Value,
    timezone: Option<String>,
    from_chrome: bool,
    from_other_device: bool,
) -> AgentResult<Value> {
    let input = crate::delivery::SendMessageInput { from_other_device, ..crate::delivery::SendMessageInput::from_value(&input) };
    let sender = (!sender.is_null()).then_some(sender);
    crate::delivery::send_message(host, input, sender, timezone, from_chrome).await
}

/// `#interruptTurn(agentId, turnId, threadId)` under `#steerAfterFailedStop(agentId, taskId, turnId, ..)`.
pub async fn stop_task_turn(
    host: &Arc<AgentHost>,
    agent_id: &str,
    task_id: &str,
    turn_id: &str,
    thread_id: &str,
) -> AgentResult<()> {
    let stop = crate::delivery::interrupt_turn_in(host, agent_id, turn_id, Some(thread_id));
    crate::delivery::steer_after_failed_stop(host, agent_id, Some(task_id), turn_id, stop).await.map(drop)
}

/// `#turnAnswer(agentId, turnId, threadId)`: the final answer of a turn.
pub fn turn_answer(host: &Arc<AgentHost>, agent_id: &str, thread_id: &str, turn_id: &str) -> AgentResult<Option<String>> {
    crate::conversation::turn_answer(host, agent_id, turn_id, Some(thread_id))
}

/// `compactTaskContext({ agentId, taskId })` (the compaction part: `#compaction.reserve`, `request`, `heldThreads`).
/// The task must be idle (no active turn, no busy delivery, its provider session not held by a compaction); then
/// its provider session is reserved by hand and compacted, as `compactAgentContext` does for the main chat.
pub async fn compact_task_context(host: &Arc<AgentHost>, agent_id: &str, task_id: &str) -> AgentResult<()> {
    let agent = crate::lifecycle::list_agents(host)?
        .into_iter()
        .find(|agent| crate::store::agent::id(agent) == agent_id)
        .ok_or_else(|| {
            AgentError::new(crate::texts::text_with("error.agent.unknown", &[("id", crate::texts::Param::Text(agent_id))]))
        })?;
    let task = crate::threads::tasks::require_open(host, agent_id, task_id)?;
    let provider = agent.get("provider").and_then(Value::as_str).unwrap_or_default().to_string();
    let session = host
        .store()?
        .database()
        .with(|db| codebot_db::thread_misc::ProviderSessions::new(db).active(&task.thread_id, &provider))?;
    let external = session
        .as_ref()
        .and_then(|session| session.get("externalSessionId"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let busy = crate::threads::tasks::loaded_active_turn(host, &task.thread_id)?.is_some_and(|turn| !turn.is_empty())
        || crate::threads::tasks::turn_active(host, agent_id, &task.thread_id)?
        || task_busy(host, agent_id, &task.task_id)?
        || external.as_ref().is_some_and(|thread| host.compaction().held_threads(agent_id).contains(thread));
    if busy {
        return Err(AgentError::text("error.agent.waitBeforeCompactContext"));
    }
    let runner = host.compaction().runner().cloned();
    let reserved = match (&external, &runner) {
        (Some(thread), Some(runner)) => runner.reserve_manual(agent_id, thread),
        _ => false,
    };
    let (Some(thread), Some(runner), true) = (external, runner, reserved) else {
        return Err(AgentError::text("error.agent.compactContextUnavailable"));
    };
    runner.request(agent_id, &thread).await;
    Ok(())
}

/// `this.channels.store.assignmentForDelivery(deliveryId)`.
pub fn channel_assignment_for_delivery(host: &Arc<AgentHost>, delivery_id: &str) -> AgentResult<Option<Value>> {
    crate::channels::store::store(host).assignment_for_delivery(delivery_id)
}

/// `#messagePins.messagesDeleted(agentId)`.
pub fn pins_messages_deleted(host: &Arc<AgentHost>, agent_id: &str) {
    crate::pins::messages_deleted(host, agent_id);
}

/// One statement of the messaging catalogue (`db:messaging.q`, the SQL of `MessagingStore`): the first row (null when
/// none) or all rows.
fn messaging_query(host: &Arc<AgentHost>, op: &str, args: Vec<Value>) -> AgentResult<Value> {
    let input = serde_json::json!({ "op": op, "args": args });
    host.store()?.database().with(|db| codebot_db::messaging::call(db, "q", &input))
}

/// `messaging.store.linkForThread(threadId)`: the link row of the thread.
fn link_for_thread(host: &Arc<AgentHost>, thread_id: &str) -> AgentResult<Option<Value>> {
    let row = messaging_query(host, "linkForThread", vec![Value::from(thread_id)])?;
    Ok((!row.is_null()).then_some(row))
}

/// The link of a delivery's messaging origin (`mailbox.messagingOrigin(deliveryId).linkId`).
fn origin_link_id(host: &Arc<AgentHost>, delivery_id: &str) -> Option<String> {
    let origin = host.mailbox().with(|store| store.messaging_origin(delivery_id))?;
    origin.get("linkId").and_then(Value::as_str).map(str::to_string)
}

/// `this.messaging.inMessagingLane(agentId, threadId)`.
pub fn in_messaging_lane(host: &Arc<AgentHost>, agent_id: &str, thread_id: &str) -> AgentResult<bool> {
    crate::messaging_threads::in_lane(host, agent_id, thread_id)
}

/// `this.messaging.threadForDelivery(deliveryId)`: the thread of the delivery's messaging link.
pub fn lane_thread_for_delivery(host: &Arc<AgentHost>, delivery_id: &str) -> AgentResult<Option<String>> {
    let Some(link_id) = origin_link_id(host, delivery_id) else { return Ok(None) };
    let row = messaging_query(host, "link", vec![Value::from(link_id)])?;
    Ok(row.get("thread_id").and_then(Value::as_str).map(str::to_string))
}

/// `#deliveryThreadId(deliveryId)`: the channel thread of the delivery's assignment, else its task thread, else its
/// messaging lane.
pub fn delivery_thread(host: &Arc<AgentHost>, delivery_id: &str) -> AgentResult<Option<String>> {
    if let Some(assignment) = channel_assignment_for_delivery(host, delivery_id)? {
        let id = |key: &str| assignment[key].as_str().unwrap_or_default();
        let context = crate::channels::store::store(host).context(id("channelId"), id("agentId"))?;
        return Ok(Some(context.thread_id));
    }
    match super::tasks::thread_for_delivery(host, delivery_id)? {
        Some(thread) => Ok(Some(thread)),
        None => lane_thread_for_delivery(host, delivery_id),
    }
}

/// `this.messaging.ownsDelivery(deliveryId)`: the delivery came from a messaging app.
pub fn lane_owns_delivery(host: &Arc<AgentHost>, delivery_id: &str) -> AgentResult<bool> {
    Ok(host.mailbox().with(|store| store.messaging_origin(delivery_id)).is_some())
}

/// `this.messaging.store.executionThreads()`: `{ id: agentId, threadId }` of each messaging link.
pub fn lane_execution_threads(host: &Arc<AgentHost>) -> AgentResult<Vec<Value>> {
    let rows = messaging_query(host, "executionThreads", Vec::new())?;
    Ok(rows
        .as_array()
        .into_iter()
        .flatten()
        .map(|row| serde_json::json!({ "id": row["agent_id"], "threadId": row["thread_id"] }))
        .collect())
}

/// `this.messaging.deliverySettled(deliveryId, status)`.
pub fn lane_delivery_settled(host: &Arc<AgentHost>, delivery_id: &str, status: &str) -> AgentResult<()> {
    crate::messaging_threads::settled(host, delivery_id, status, None);
    Ok(())
}

/// `this.messaging.store.linkForThread(threadId) !== null`.
pub fn lane_link_for_thread(host: &Arc<AgentHost>, thread_id: &str) -> AgentResult<bool> {
    Ok(link_for_thread(host, thread_id)?.is_some())
}

/// `this.channels.store.channelForThread(threadId) !== null`.
pub fn channel_for_thread(host: &Arc<AgentHost>, thread_id: &str) -> AgentResult<bool> {
    Ok(crate::channels::store::store(host).channel_for_thread(thread_id)?.is_some())
}

/// `this.channels.keepForRetry(deliveryId)`.
pub fn keep_channel_delivery(host: &Arc<AgentHost>, delivery_id: &str) -> AgentResult<bool> {
    crate::channels::limit::keep_for_retry(host, delivery_id)
}

/// `this.channels.requeueForLimit(deliveryId, continueWork)`.
pub async fn requeue_channel_delivery(host: &Arc<AgentHost>, delivery_id: &str, continue_work: bool) -> AgentResult<bool> {
    crate::channels::limit::requeue_for_limit(host, delivery_id, continue_work)
}

/// The `hasOpenWait` hook: a wait of the agent asked by one of the deliveries, or woken by one.
pub fn has_open_wait(host: &Arc<AgentHost>, agent_id: &str, delivery_ids: &[String]) -> AgentResult<bool> {
    crate::waits::has_open_wait(host, agent_id, delivery_ids)
}

// ---- the routines (REV-BD) ----

/// The parts of the `changed` hook of `ChannelService` before its event: `#channelRoutines.reconcile(channelId)`,
/// `#returnChannelResults(channelId)` and `#routineTimer.arm()`.
pub fn channel_changed(host: &Arc<AgentHost>, channel_id: &str) {
    crate::channel_routines::reconcile(host, channel_id);
    crate::channels::returns::reconcile(host, channel_id);
    if let Some(timer) = host.routine_timer() {
        timer.arm();
    }
}

/// `this.#routines.getRecord(agentId, routineId) !== null`.
pub fn owns_routine(host: &Arc<AgentHost>, agent_id: &str, routine_id: &str) -> bool {
    crate::routine_crud::get_record(host, agent_id, routine_id).is_ok_and(|record| record.is_some())
}

/// `this.#routines.listRecordsFor(agentId).length > 0`.
pub fn has_routine(host: &Arc<AgentHost>, agent_id: &str) -> bool {
    crate::routine_crud::list_records(host, agent_id).is_ok_and(|records| !records.is_empty())
}

/// `#forgetExecutionThread(threadId)`.
pub async fn forget_execution_thread(host: &Arc<AgentHost>, thread_id: &str) -> AgentResult<()> {
    host.conversation().with(host, |runtime| runtime.forget_execution_thread(thread_id)).map_err(AgentError::new)
}

// ---- the agent store (AGENT-STORE) ----

/// The ids of `listAgents()` (`#duplication.visibleAgents(store.list())`: without the agents that a duplication is
/// still making).
pub fn visible_agent_ids(host: &Arc<AgentHost>) -> AgentResult<Vec<String>> {
    Ok(host
        .store()?
        .list()
        .iter()
        .filter_map(|agent| agent.get("id").and_then(Value::as_str).map(str::to_string))
        .collect())
}

// ---- reads (AGENT-STORE) ----

/// `#reader.readThread(memberId, threadId, options)`: `{ unreadCount, ... }` (`ConversationReadState`).
pub fn read_thread(host: &Arc<AgentHost>, member_id: &str, thread_id: &str, options: &Value) -> AgentResult<Map<String, Value>> {
    crate::reads::read_thread(host, member_id, thread_id, options)
}

/// `#reader.markThreadRead(memberId, threadId, throughMessageId, options)`.
pub fn mark_thread_read(
    host: &Arc<AgentHost>,
    member_id: &str,
    thread_id: &str,
    through_message_id: &str,
    options: &Value,
) -> AgentResult<Map<String, Value>> {
    crate::reads::mark_thread_read(host, member_id, thread_id, through_message_id, options)
}

/// `HostService.#currentAgentReaderId()`.
pub async fn current_reader_id(host: &Arc<AgentHost>) -> AgentResult<String> {
    crate::identity::current_reader_id(host).await
}

/// `HostService.conversationSender()`: the sender of a message from this app.
pub fn conversation_sender(_host: &Arc<AgentHost>) -> AgentResult<Value> {
    Ok(Value::Null)
}

// ---- attention, memory review, browser ----

/// `#attention.expireDetached(agentId, threadId)` (AGENT-ATTN).
pub fn expire_detached(host: &Arc<AgentHost>, agent_id: &str, thread_id: &str) {
    let ended =
        crate::attention::step(host, |registry, ports| registry.expire_detached(ports, Some(agent_id), Some(thread_id)));
    if let Err(error) = ended {
        tracing::warn!(agent_id, thread_id, error = %error.message, "Could not end the questions of a closed thread.");
    }
}

/// `#memoryReview.threadClosed(agentId, threadId)`.
pub async fn memory_thread_closed(host: &Arc<AgentHost>, agent_id: &str, thread_id: &str) -> AgentResult<()> {
    crate::memory_review::thread_closed(host, agent_id, thread_id);
    Ok(())
}

/// `#memoryReview.forgetThread(agentId, threadId)`.
pub async fn memory_forget_thread(host: &Arc<AgentHost>, agent_id: &str, thread_id: &str) -> AgentResult<()> {
    crate::memory_review::forget_thread(host, agent_id, thread_id);
    Ok(())
}

/// `#browser.unshareThread(threadId)`.
pub fn unshare_browser_thread(host: &Arc<AgentHost>, thread_id: &str) {
    host.services().browser().unshare_thread(thread_id);
}

// ---- the host settings (HOSTADMIN) ----

/// `HOST_TURN_LIMITS_PREFERENCE_FILE`.
const HOST_TURN_LIMITS_FILE: &str = "codebot-host-turn-limits-v1.json";

/// `AGENT_TASK_LIMIT_DEFAULT`.
pub const AGENT_TASK_LIMIT_DEFAULT: u32 = 4;

/// `HOST_AGENT_TASK_LIMIT_MAX`.
const HOST_AGENT_TASK_LIMIT_MAX: f64 = 64.0;

/// `hostTurnLimits.agentTaskLimit()`: the saved limit of the host settings (`version: 1`, an integer 1 to 64), else
/// `AGENT_TASK_LIMIT_DEFAULT`. The preference store of the app keeps the file as it saved it, so the file is read.
pub fn default_task_limit(host: &Arc<AgentHost>) -> u32 {
    let path = host.user_data().join(HOST_TURN_LIMITS_FILE);
    let Ok(text) = std::fs::read_to_string(path) else {
        return AGENT_TASK_LIMIT_DEFAULT;
    };
    let Ok(parsed) = serde_json::from_str::<Value>(&text) else {
        return AGENT_TASK_LIMIT_DEFAULT;
    };
    if parsed.get("version").and_then(Value::as_f64) != Some(1.0) {
        return AGENT_TASK_LIMIT_DEFAULT;
    }
    match parsed.get("agentTaskLimit").and_then(Value::as_f64) {
        Some(limit) if limit.fract() == 0.0 && (1.0..=HOST_AGENT_TASK_LIMIT_MAX).contains(&limit) => limit as u32,
        _ => AGENT_TASK_LIMIT_DEFAULT,
    }
}
