//! `QueueControls` (`src/backend/agent/queue-controls.ts`) in the host: the runtime's [`QueueControls`] with its ports
//! ([`HostQueuePorts`]) on the mailbox, the mailbox sync, the conversation runtime and the hooks of the other parts.
//!
//! The runtime's controls are synchronous, so the file work of `discardDraft` and `updateQueuedMessage` runs at once
//! ([`Io::Inline`]): the agent thread waits for the copy of the drafts (local files, at most ten). TypeScript would let
//! other handlers run during that wait; each outcome here is one that TypeScript can also have (the one where nothing
//! else ran meanwhile).
//!
//! The edit-hold wakes are timers on the runtime's clock: [`wake_due`] runs the due ones, and a host timer calls it
//! when the next one is due.
use super::sync;
use super::{Io, TextProbe, block_on_inline};
use crate::host::AgentHost;
use codebot_runtime::conversation_runtime::Target;
use codebot_runtime::queue_controls::{QueueControls, QueueControlsPorts, QueueFailure};
use serde_json::Value;
use std::sync::{Arc, Mutex, PoisonError, RwLock};

/// `drain.scheduleDrain(agentId)` (AGENT-ENGINES).
pub type ScheduleDrain = Arc<dyn Fn(&Arc<AgentHost>, &str) + Send + Sync>;

/// The controls of the host and the hooks that other parts set.
#[derive(Default)]
pub struct QueueState {
    controls: Mutex<QueueControls>,
    /// `hooks.channelAssignment(deliveryId) !== null` (AGENT-TASKS).
    channel_assignment: RwLock<Option<TextProbe>>,
    schedule_drain: RwLock<Option<ScheduleDrain>>,
}

impl QueueState {
    /// Sets `hooks.channelAssignment(deliveryId) !== null` (AGENT-TASKS: the channel store).
    pub fn set_channel_assignment(&self, probe: TextProbe) {
        *self.channel_assignment.write().unwrap_or_else(PoisonError::into_inner) = Some(probe);
    }

    /// Sets `drain.scheduleDrain(agentId)` (AGENT-ENGINES).
    pub fn set_schedule_drain(&self, schedule: ScheduleDrain) {
        *self.schedule_drain.write().unwrap_or_else(PoisonError::into_inner) = Some(schedule);
    }

    fn has_channel_assignment(&self, delivery_id: &str) -> bool {
        let probe = self.channel_assignment.read().unwrap_or_else(PoisonError::into_inner).clone();
        probe.is_some_and(|probe| probe(delivery_id))
    }

    fn schedule_drain(&self, host: &Arc<AgentHost>, agent_id: &str) {
        let schedule = self.schedule_drain.read().unwrap_or_else(PoisonError::into_inner).clone();
        if let Some(schedule) = schedule {
            schedule(host, agent_id);
        }
    }
}

/// The ports of [`QueueControls`] in the host.
pub struct HostQueuePorts<'a> {
    pub(crate) host: &'a Arc<AgentHost>,
}

impl<'a> HostQueuePorts<'a> {
    /// The ports on `host` (for the steer's ports, which extend these).
    pub fn new(host: &'a Arc<AgentHost>) -> Self {
        Self { host }
    }
}

fn message(error: crate::error::AgentError) -> String {
    error.message
}

impl QueueControlsPorts for HostQueuePorts<'_> {
    fn has_channel_assignment(&mut self, delivery_id: &str) -> bool {
        self.host.mailbox().queue_state().has_channel_assignment(delivery_id)
    }

    fn get_delivery(&mut self, id: &str) -> Option<Value> {
        self.host.mailbox().with(|m| m.get_delivery(id)).ok().flatten()
    }

    fn cancel(&mut self, agent_id: &str, delivery_id: &str) -> Result<(), String> {
        if self.host.peers().is_sending(delivery_id) {
            return Err(crate::texts::text("error.backend.cancelQueuedOnly"));
        }
        self.host.mailbox().with(|m| m.cancel_now(agent_id, delivery_id)).map_err(message)
    }

    fn emit_queue(&mut self, agent_id: &str) {
        sync::emit_queue(self.host, agent_id);
    }

    fn queue_snapshot(&mut self, agent_id: &str) -> Value {
        sync::queue_snapshot(self.host, agent_id)
    }

    fn schedule_drain(&mut self, agent_id: &str) {
        self.host.mailbox().queue_state().schedule_drain(self.host, agent_id);
    }

    fn finished_queue_edit_action(&mut self, agent_id: &str, delivery_id: &str, edit_id: &str) -> Result<Option<String>, String> {
        Ok(self.host.mailbox().with(|m| m.finished_queue_edit_action(agent_id, delivery_id, edit_id)))
    }

    fn discard_draft(&mut self, id: &str) -> Result<(), String> {
        block_on_inline(self.host.mailbox().discard_draft(id, Io::Inline)).map_err(message)
    }

    fn matches_finished_queue_save(
        &mut self,
        agent_id: &str,
        delivery_id: &str,
        edit_id: &str,
        text: &str,
        keep: &[String],
        drafts: &[String],
    ) -> bool {
        self.host.mailbox().with(|m| m.matches_finished_queue_save(agent_id, delivery_id, edit_id, text, keep, drafts))
    }

    fn begin_queue_edit(&mut self, agent_id: &str, delivery_id: &str, edit_id: &str) -> Result<(), String> {
        self.host.mailbox().with(|m| m.begin_queue_edit(agent_id, delivery_id, edit_id)).map_err(message)
    }

    fn retain_queue_edit_attachments(
        &mut self,
        agent_id: &str,
        delivery_id: &str,
        edit_id: &str,
        drafts: &[String],
    ) -> Result<(), String> {
        self.host.mailbox().with(|m| m.retain_queue_edit_attachments(agent_id, delivery_id, edit_id, drafts)).map_err(message)
    }

    fn update_queued_message(
        &mut self,
        agent_id: &str,
        delivery_id: &str,
        text: &str,
        keep: &[String],
        drafts: &[String],
        edit_id: Option<&str>,
        sender: Option<&Value>,
    ) -> Result<(), String> {
        let update = self.host.mailbox().update_queued_message(
            agent_id,
            delivery_id,
            text,
            keep,
            drafts,
            edit_id,
            sender.cloned(),
            Io::Inline,
        );
        block_on_inline(update).map_err(message)
    }

    fn finish_queue_edit(&mut self, agent_id: &str, delivery_id: &str, edit_id: &str) -> Result<(), String> {
        self.host.mailbox().with(|m| m.finish_queue_edit(agent_id, delivery_id, edit_id)).map_err(message)
    }

    fn has_snapshot_to_update(&mut self, agent_id: &str) -> bool {
        self.host
            .conversation()
            .with(self.host, |runtime| runtime.snapshot(agent_id).ok().flatten().is_some())
            .unwrap_or(false)
    }

    fn sync_mailbox_messages(&mut self, agent_id: &str) {
        let target = Target::Agent(agent_id.to_string());
        if let Err(error) = sync::edit_live(self.host, &target, sync::sync_mailbox_messages) {
            tracing::warn!(error = %error, "The queue could not sync the mailbox messages of the conversation.");
        }
    }

    fn emit_conversation_updated(&mut self, agent_id: &str) {
        let target = Target::Agent(agent_id.to_string());
        let emitted = self
            .host
            .conversation()
            .with(self.host, |runtime| runtime.emit_conversation(&target, Some("queue.message-updated"), None));
        match emitted {
            Ok(Ok(())) => {}
            Ok(Err(error)) | Err(error) => tracing::warn!(error = %error, "The queue could not emit the conversation."),
        }
    }

    fn list_queue(&mut self, agent_id: &str) -> Value {
        self.host.mailbox().with(|m| m.list_queue(agent_id)).unwrap_or_default()
    }

    fn lane_queued_ids(&mut self, agent_id: &str, task_id: Option<&str>) -> Vec<String> {
        self.host.mailbox().with(|m| m.lane_queued_ids(agent_id, task_id))
    }

    fn queued_delivery_ids(&mut self, agent_id: &str) -> Vec<String> {
        self.host.mailbox().with(|m| m.queued_delivery_ids(agent_id))
    }

    fn queued_execution_delivery_ids(&mut self, agent_id: &str) -> Vec<String> {
        self.host.mailbox().with(|m| m.queued_execution_delivery_ids(agent_id))
    }

    fn reorder_queue(&mut self, agent_id: &str, order: &[String]) -> Result<(), String> {
        self.host.mailbox().with(|m| m.reorder_queue(agent_id, order)).map_err(message)
    }
}

/// Runs `work` with the controls (taken out, so the ports may run the controls' hooks) at the clock of now.
fn run<R>(host: &Arc<AgentHost>, work: impl FnOnce(&mut QueueControls, &mut HostQueuePorts<'_>) -> R) -> R {
    let state = host.mailbox().queue_state();
    let mut controls = std::mem::take(&mut *state.controls.lock().unwrap_or_else(PoisonError::into_inner));
    let mut ports = HostQueuePorts { host };
    controls.advance_to(&mut ports, now_ms());
    let waking = controls.pending_wakes();
    let result = work(&mut controls, &mut ports);
    let added = controls.pending_wakes() > waking;
    *state.controls.lock().unwrap_or_else(PoisonError::into_inner) = controls;
    if added {
        wake_later(host);
    }
    result
}

fn now_ms() -> u64 {
    u64::try_from(codebot_db::schema::now_millis()).unwrap_or(0)
}

/// A host timer for the newest edit-hold wake (`setTimeout(..., QUEUE_EDIT_HOLD_MS + 1000)`).
fn wake_later(host: &Arc<AgentHost>) {
    let weak = Arc::downgrade(host);
    host.spawn(move |_| async move {
        tokio::time::sleep(std::time::Duration::from_millis(codebot_runtime::queue_controls::QUEUE_EDIT_HOLD_MS + 1_000))
            .await;
        if let Some(host) = weak.upgrade() {
            wake_due(&host);
        }
    });
}

/// Runs the edit-hold wakes that are due.
pub fn wake_due(host: &Arc<AgentHost>) {
    run(host, |_, _| ());
}

/// `queue.wakeAfterEditHold(agentId)`: a drain once the agent's edit hold ends (plus a second). On providers ready,
/// TypeScript runs it for each of `mailbox.agentsWithEditHolds()`.
pub fn wake_after_edit_hold(host: &Arc<AgentHost>, agent_id: &str) {
    run(host, |controls, _| controls.wake_after_edit_hold(agent_id));
}

/// `queue.cancel(agentId, deliveryId)`.
pub fn cancel(host: &Arc<AgentHost>, agent_id: &str, delivery_id: &str) -> Result<(), QueueFailure> {
    run(host, |controls, ports| controls.cancel(ports, agent_id, delivery_id))
}

pub fn queue_again(host: &Arc<AgentHost>, agent_id: &str, delivery_ids: &[String]) {
    if delivery_ids.is_empty() {
        return;
    }
    for id in delivery_ids {
        if let Err(error) = host.mailbox().with(|mailbox| mailbox.requeue_cancelled(agent_id, id)) {
            tracing::warn!(error = %error.message, "A message that was taken back did not go into the queue again.");
        }
    }
    sync::emit_queue(host, agent_id);
    crate::access_end::schedule(host);
    host.mailbox().queue_state().schedule_drain(host, agent_id);
}

/// `queue.edit(agentId, input, sender)`: the queue snapshot after the edit.
pub fn edit(host: &Arc<AgentHost>, agent_id: &str, input: &Value, sender: Option<&Value>) -> Result<Value, QueueFailure> {
    let answer = run(host, |controls, ports| controls.edit(ports, agent_id, input, sender));
    // The editor of a waiting message is its asker now.
    crate::access_end::schedule(host);
    answer
}

/// `queue.update(input, sender)`.
pub fn update(host: &Arc<AgentHost>, input: &Value, sender: Option<&Value>) -> Result<(), QueueFailure> {
    let answer = run(host, |controls, ports| controls.update(ports, input, sender));
    crate::access_end::schedule(host);
    answer
}

/// `queue.reorder(input)`.
pub fn reorder(host: &Arc<AgentHost>, input: &Value) -> Result<(), QueueFailure> {
    run(host, |controls, ports| controls.reorder(ports, input))
}

/// `queue.dispose()`.
pub fn dispose(host: &Arc<AgentHost>) {
    host.mailbox().queue_state().controls.lock().unwrap_or_else(PoisonError::into_inner).dispose();
}
