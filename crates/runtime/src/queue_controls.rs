//! `src/backend/agent/queue-controls.ts`: cancel, edit (begin, retain-attachments, save, cancel), update and reorder of
//! queued messages, and the timer that wakes the drain when an edit hold ends.
//!
//! Built against the [`QueueControlsPorts`] trait: one method per TS call, in the same order, so the replay
//! (`tests/queue_controls.rs`, fixture `queue-controls.json`, recorded from the real class with logging fakes) can
//! compare the whole call log. A failing port is a `Result<_, String>` (the message of the cause); the controls wrap it
//! in [`QueueFailure`] like `toQueueOperationFailed` does.
//!
//! The live snapshot is reached by agent id (`snapshot_to_update`, `sync_mailbox_messages`, `emit_conversation`): the TS
//! edits one live object, and `emitQueue` edits the same object in between, so the owner of the snapshot must do it.
//!
//! `steer` is in [`steer`] (its own ports, [`steer::SteerPorts`]); `steerNoteFor` is in `queues.rs`.
use crate::attention_prompts::text as source_text;

pub mod steer;
use serde_json::Value;

/// `QUEUE_EDIT_HOLD_MS` (mailbox-store.ts): ten minutes. The replay checks the delay of the timer against the TS.
pub const QUEUE_EDIT_HOLD_MS: u64 = 10 * 60_000;

/// `QueueOperationFailed`: the message of the cause, and whether the cause was a `QueueEditRejectedError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueFailure {
    pub message: String,
    pub rejected: bool,
}

const REJECTED: &str = "Queue edit rejected: ";

impl QueueFailure {
    /// A failure of the mailbox. It says with the prefix that it rejects the edit.
    fn failed(message: impl Into<String>) -> Self {
        let message = message.into();
        QueueFailure {
            rejected: message.starts_with(REJECTED),
            message,
        }
    }
    /// `new QueueEditRejectedError(message)`: the message gets the prefix.
    fn rejected(message: &str) -> Self {
        QueueFailure {
            message: format!("{REJECTED}{message}"),
            rejected: true,
        }
    }
}

fn wrap<T>(result: Result<T, String>) -> Result<T, QueueFailure> {
    result.map_err(QueueFailure::failed)
}

/// What `QueueControls` asks of the rest of the runtime.
pub trait QueueControlsPorts {
    /// `hooks.channelAssignment(deliveryId)` is not null.
    fn has_channel_assignment(&mut self, delivery_id: &str) -> bool;
    /// `mailbox.getDelivery(id)`.
    fn get_delivery(&mut self, id: &str) -> Option<Value>;
    /// `mailbox.cancel(agentId, deliveryId)`.
    fn cancel(&mut self, agent_id: &str, delivery_id: &str) -> Result<(), String>;
    /// `mailboxSync.emitQueue(agentId)`.
    fn emit_queue(&mut self, agent_id: &str);
    /// `mailboxSync.queueSnapshot(agentId)`.
    fn queue_snapshot(&mut self, agent_id: &str) -> Value;
    /// `drain.scheduleDrain(agentId)`.
    fn schedule_drain(&mut self, agent_id: &str);
    /// `mailbox.finishedQueueEditAction(agentId, deliveryId, editId)`: the action the edit finished with.
    fn finished_queue_edit_action(
        &mut self,
        agent_id: &str,
        delivery_id: &str,
        edit_id: &str,
    ) -> Result<Option<String>, String>;
    /// `mailbox.discardDraft(id)`.
    fn discard_draft(&mut self, id: &str) -> Result<(), String>;
    /// `mailbox.matchesFinishedQueueSave(agentId, deliveryId, editId, text, keepAttachmentIds, attachmentDraftIds)`.
    fn matches_finished_queue_save(
        &mut self,
        agent_id: &str,
        delivery_id: &str,
        edit_id: &str,
        text: &str,
        keep: &[String],
        drafts: &[String],
    ) -> bool;
    /// `mailbox.beginQueueEdit(agentId, deliveryId, editId)`.
    fn begin_queue_edit(
        &mut self,
        agent_id: &str,
        delivery_id: &str,
        edit_id: &str,
    ) -> Result<(), String>;
    /// `mailbox.retainQueueEditAttachments(agentId, deliveryId, editId, attachmentDraftIds)`.
    fn retain_queue_edit_attachments(
        &mut self,
        agent_id: &str,
        delivery_id: &str,
        edit_id: &str,
        drafts: &[String],
    ) -> Result<(), String>;
    /// `mailbox.updateQueuedMessage(agentId, deliveryId, text, keepAttachmentIds, attachmentDraftIds, editId, sender)`.
    #[allow(clippy::too_many_arguments)]
    fn update_queued_message(
        &mut self,
        agent_id: &str,
        delivery_id: &str,
        text: &str,
        keep: &[String],
        drafts: &[String],
        edit_id: Option<&str>,
        sender: Option<&Value>,
    ) -> Result<(), String>;
    /// `mailbox.finishQueueEdit(agentId, deliveryId, editId)`.
    fn finish_queue_edit(
        &mut self,
        agent_id: &str,
        delivery_id: &str,
        edit_id: &str,
    ) -> Result<(), String>;
    /// `conversation.snapshotToUpdate(agentId)` is not undefined.
    fn has_snapshot_to_update(&mut self, agent_id: &str) -> bool;
    /// `mailboxSync.syncMailboxMessages(snapshot)` on the live snapshot of the agent.
    fn sync_mailbox_messages(&mut self, agent_id: &str);
    /// `conversation.emitConversation(snapshot, "queue.message-updated")` on the live snapshot of the agent.
    fn emit_conversation_updated(&mut self, agent_id: &str);
    /// `mailbox.listQueue(agentId)`.
    fn list_queue(&mut self, agent_id: &str) -> Value;
    /// `mailbox.laneQueuedIds(agentId, taskId)`.
    fn lane_queued_ids(&mut self, agent_id: &str, task_id: Option<&str>) -> Vec<String>;
    /// `mailbox.queuedDeliveryIds(agentId)`.
    fn queued_delivery_ids(&mut self, agent_id: &str) -> Vec<String>;
    /// `mailbox.queuedExecutionDeliveryIds(agentId)`.
    fn queued_execution_delivery_ids(&mut self, agent_id: &str) -> Vec<String>;
    /// `mailbox.reorderQueue(agentId, order)`.
    fn reorder_queue(&mut self, agent_id: &str, order: &[String]) -> Result<(), String>;
}

fn text(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_string)
}

fn strings(v: &Value, key: &str) -> Vec<String> {
    v.get(key)
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|s| s.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// JS truthiness of a JSON value (`delivery.editing`).
fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

/// The hold-wake timers (`#holdWakes`) with an injected clock: `now_ms` moves with [`QueueControls::advance_to`].
#[derive(Default)]
pub struct QueueControls {
    now_ms: u64,
    next_seq: u64,
    /// (due, sequence, agent id): fires in due order, then creation order, like timers.
    wakes: Vec<(u64, u64, String)>,
}

impl QueueControls {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn now(&self) -> u64 {
        self.now_ms
    }

    /// How many hold wakes are waiting.
    pub fn pending_wakes(&self) -> usize {
        self.wakes.len()
    }

    /// `wakeAfterEditHold(agentId)`: a drain after the edit hold ends (plus a second).
    pub fn wake_after_edit_hold(&mut self, agent_id: &str) {
        self.next_seq += 1;
        self.wakes.push((
            self.now_ms + QUEUE_EDIT_HOLD_MS + 1_000,
            self.next_seq,
            agent_id.to_string(),
        ));
    }

    /// Moves the clock to `now_ms` and runs the wakes that are due, in order.
    pub fn advance_to(&mut self, ports: &mut dyn QueueControlsPorts, now_ms: u64) {
        loop {
            let next = self
                .wakes
                .iter()
                .enumerate()
                .filter(|(_, (due, _, _))| *due <= now_ms)
                .min_by_key(|(_, (due, seq, _))| (*due, *seq))
                .map(|(i, _)| i);
            let Some(index) = next else { break };
            let (due, _, agent) = self.wakes.remove(index);
            self.now_ms = self.now_ms.max(due);
            ports.schedule_drain(&agent);
        }
        self.now_ms = self.now_ms.max(now_ms);
    }

    /// `dispose()`.
    pub fn dispose(&mut self) {
        self.wakes.clear();
    }

    /// `cancel(agentId, deliveryId)`.
    pub fn cancel(
        &self,
        ports: &mut dyn QueueControlsPorts,
        agent_id: &str,
        delivery_id: &str,
    ) -> Result<(), QueueFailure> {
        if ports.has_channel_assignment(delivery_id) {
            return Err(QueueFailure::failed(source_text(
                "error.backend.useChannelTaskControls",
            )));
        }
        let sender = ports
            .get_delivery(delivery_id)
            .and_then(|c| c.get("delivery").and_then(|d| d.get("sender")).cloned());
        wrap(ports.cancel(agent_id, delivery_id))?;
        ports.emit_queue(agent_id);
        ports.schedule_drain(agent_id);
        if let Some(sender) =
            sender.filter(|s| s.get("kind").and_then(Value::as_str) == Some("agent"))
        {
            ports.schedule_drain(sender.get("agentId").and_then(Value::as_str).unwrap_or(""));
        }
        Ok(())
    }

    /// `edit(agentId, input, sender?)`: the queue snapshot after the edit.
    pub fn edit(
        &mut self,
        ports: &mut dyn QueueControlsPorts,
        agent_id: &str,
        input: &Value,
        sender: Option<&Value>,
    ) -> Result<Value, QueueFailure> {
        let action = text(input, "action").unwrap_or_default();
        let delivery_id = text(input, "deliveryId").unwrap_or_default();
        let edit_id = text(input, "editId").unwrap_or_default();
        let drafts = strings(input, "attachmentDraftIds");
        let finished = wrap(ports.finished_queue_edit_action(agent_id, &delivery_id, &edit_id))?;
        if let Some(finished) = finished {
            if action == "begin" || action == "retain-attachments" {
                return Err(QueueFailure::rejected(&source_text(
                    "error.backend.editFinished",
                )));
            }
            if action == "save" {
                for id in &drafts {
                    wrap(ports.discard_draft(id))?;
                }
            }
            if action != finished {
                let key = if finished == "cancel" {
                    "error.backend.editCancelled"
                } else {
                    "error.backend.editSaved"
                };
                return Err(QueueFailure::rejected(&source_text(key)));
            }
            if action == "save"
                && !ports.matches_finished_queue_save(
                    agent_id,
                    &delivery_id,
                    &edit_id,
                    &text(input, "text").unwrap_or_default(),
                    &strings(input, "keepAttachmentIds"),
                    &drafts,
                )
            {
                return Err(QueueFailure::rejected(&source_text(
                    "error.backend.editSavedDifferent",
                )));
            }
            ports.schedule_drain(agent_id);
            ports.emit_queue(agent_id);
            return Ok(ports.queue_snapshot(agent_id));
        }
        if ports.has_channel_assignment(&delivery_id) {
            return Err(QueueFailure::failed(source_text(
                "error.backend.useChannelTaskControls",
            )));
        }
        if action == "begin" {
            wrap(ports.begin_queue_edit(agent_id, &delivery_id, &edit_id))?;
            self.wake_after_edit_hold(agent_id);
        } else {
            if action == "retain-attachments" {
                wrap(ports.retain_queue_edit_attachments(
                    agent_id,
                    &delivery_id,
                    &edit_id,
                    &drafts,
                ))?;
            }
            if action == "save" {
                wrap(ports.update_queued_message(
                    agent_id,
                    &delivery_id,
                    &text(input, "text").unwrap_or_default(),
                    &strings(input, "keepAttachmentIds"),
                    &drafts,
                    Some(&edit_id),
                    sender,
                ))?;
                if ports.has_snapshot_to_update(agent_id) {
                    ports.sync_mailbox_messages(agent_id);
                    ports.emit_conversation_updated(agent_id);
                }
            }
            if action == "cancel" {
                wrap(ports.finish_queue_edit(agent_id, &delivery_id, &edit_id))?;
            }
            ports.schedule_drain(agent_id);
        }
        ports.emit_queue(agent_id);
        Ok(ports.list_queue(agent_id))
    }

    /// `update(input, sender?)`; `input` is `{ agentId, deliveryId, text, keepAttachmentIds, attachmentDraftIds }`.
    pub fn update(
        &self,
        ports: &mut dyn QueueControlsPorts,
        input: &Value,
        sender: Option<&Value>,
    ) -> Result<(), QueueFailure> {
        let agent_id = text(input, "agentId").unwrap_or_default();
        let delivery_id = text(input, "deliveryId").unwrap_or_default();
        if ports.has_channel_assignment(&delivery_id) {
            return Err(QueueFailure::failed(source_text(
                "error.backend.useChannelTaskControls",
            )));
        }
        wrap(ports.update_queued_message(
            &agent_id,
            &delivery_id,
            &text(input, "text").unwrap_or_default(),
            &strings(input, "keepAttachmentIds"),
            &strings(input, "attachmentDraftIds"),
            None,
            sender,
        ))?;
        let has_snapshot = ports.has_snapshot_to_update(&agent_id);
        if has_snapshot {
            ports.sync_mailbox_messages(&agent_id);
        }
        ports.emit_queue(&agent_id);
        if has_snapshot {
            ports.emit_conversation_updated(&agent_id);
        }
        ports.schedule_drain(&agent_id);
        Ok(())
    }

    /// `reorder(input)`; `input` is `{ agentId, deliveryIds, taskId? }`.
    pub fn reorder(
        &self,
        ports: &mut dyn QueueControlsPorts,
        input: &Value,
    ) -> Result<(), QueueFailure> {
        let agent_id = text(input, "agentId").unwrap_or_default();
        let delivery_ids = strings(input, "deliveryIds");
        for id in &delivery_ids {
            if ports.has_channel_assignment(id) {
                return Err(QueueFailure::failed(source_text(
                    "error.backend.useChannelTaskControlsWork",
                )));
            }
        }
        if let Some(task) = input.get("taskId") {
            let mut thread: Vec<String> = Vec::new();
            for id in ports.lane_queued_ids(&agent_id, task.as_str()) {
                if !thread.contains(&id) {
                    thread.push(id);
                }
            }
            let left: Vec<&String> = thread
                .iter()
                .filter(|id| !delivery_ids.contains(id))
                .collect();
            let mut stale = delivery_ids.iter().any(|id| !thread.contains(id));
            if !stale {
                for id in left {
                    let editing = ports
                        .get_delivery(id)
                        .and_then(|c| c.get("delivery").and_then(|d| d.get("editing")).cloned());
                    if !truthy(editing.as_ref()) {
                        stale = true;
                        break;
                    }
                }
            }
            if stale {
                return Err(QueueFailure::failed(source_text(
                    "error.backend.queueOrderStale",
                )));
            }
            let mut next = 0;
            let order: Vec<String> = ports
                .queued_delivery_ids(&agent_id)
                .into_iter()
                .map(|id| {
                    if !delivery_ids.contains(&id) {
                        return id;
                    }
                    let pick = delivery_ids.get(next).cloned().unwrap_or(id);
                    next += 1;
                    pick
                })
                .collect();
            wrap(ports.reorder_queue(&agent_id, &order))?;
            ports.emit_queue(&agent_id);
            return Ok(());
        }
        let mut order = ports.queued_execution_delivery_ids(&agent_id);
        order.extend(delivery_ids);
        wrap(ports.reorder_queue(&agent_id, &order))?;
        ports.emit_queue(&agent_id);
        Ok(())
    }
}
