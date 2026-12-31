//! The `MailboxStore` changes that wait for files (the Effects of `mailbox-store.ts` with a file call): each one
//! checks under the lock, lets go of the lock for the file work ([`Io`]), then takes it again to check the delivery
//! gate and change the state, as TypeScript checks, awaits and continues. Other jobs of the agent thread may run while
//! the files are copied ([`Io::Spawn`]), as other handlers run while TypeScript awaits: a recipient that is deleted
//! meanwhile fails the send (`error.backend.recipientDeleting`), a draft that is used meanwhile is gone.
//!
//! With no file work the change runs at once, without a wait, as the TypeScript Effect then does.
use super::files::{AttachmentData, AttachmentFiles, GeneratedInput, GeneratedSource, ResolvedFile, rm};
use super::names::{rewrite_attachment_references, to_attachment_summary};
use super::state::{
    StoredState, delete, has, is_active, js_json_text, message_files, normalize_stored_state, read_legacy_state,
    read_stored_mailbox_state, reaction_row_key, s, sender_agent, sender_kind, set, status, str_of, strings_of,
    stored_sender, truthy, truthy_str,
};
use super::store::{
    DRAFT_ATTACHMENTS_LIMIT, FAILED_REQUEST_KEY_PREFIX, FAILED_REQUEST_REASON_LIMIT, IDENTIFIER_LIMIT, MAX_ATTACHMENTS,
    MESSAGE_RECIPIENTS_LIMIT, MESSAGE_TEXT_LIMIT, MailboxStore, dedupe, draft_gone, queue_save_hash,
    record_finished_queue_edit,
};
use super::{Io, Mailbox};
use crate::error::{AgentError, AgentResult};
use crate::files::random_uuid;
use crate::texts::{Param, text_with};
use codebot_db::mailbox_projection;
use codebot_runtime::js_text::{js_trim, utf16_head, utf16_len};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// `EnqueueInput`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EnqueueInput {
    pub channel_id: Option<String>,
    pub messaging: Option<Value>,
    pub messaging_return: Option<Value>,
    pub task_id: Option<String>,
    pub sender_task_id: Option<String>,
    /// `{ id, title }` of the chat of the same agent that sent the message (`id` is `main` or a task id).
    pub sender_chat: Option<Value>,
    pub held_request_ids: Option<Vec<String>>,
    /// `{ kind: "user" }`, `{ kind: "agent", agentId }` or a routine sender.
    pub sender: Value,
    pub sender_member: Option<Value>,
    pub requester_ids: Option<Vec<String>>,
    /// The carried audience of project sharing. `Some` (an empty list too) is recorded in memory for an agent message.
    /// It is never stored with the message.
    pub audience_ids: Option<Vec<String>>,
    pub recipient_agent_ids: Vec<String>,
    pub text: String,
    /// `None`: undefined or null.
    pub reply_to_message_id: Option<String>,
    pub expects_reply: Option<bool>,
    pub welcome: bool,
    pub agent_setup: bool,
    pub draft_ids: Option<Vec<String>>,
    pub voice_recording_draft_id: Option<String>,
    pub source_paths: Option<Vec<String>>,
    pub idempotency_key: Option<String>,
    pub message_id: Option<String>,
    pub peers: Option<Value>,
    pub peer_hop: Option<u64>,
}

fn opt_text(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_string)
}

fn opt_list(value: &Value, key: &str) -> Option<Vec<String>> {
    value.get(key).filter(|v| v.is_array()).map(|_| strings_of(value, key))
}

fn present(value: &Value, key: &str) -> Option<Value> {
    value.get(key).filter(|v| !v.is_null()).cloned()
}

impl EnqueueInput {
    /// The input as an engine sends it (a JSON `EnqueueInput`; `null` is `undefined`).
    pub fn from_value(value: &Value) -> Self {
        Self {
            channel_id: opt_text(value, "channelId"),
            messaging: present(value, "messaging"),
            messaging_return: present(value, "messagingReturn"),
            task_id: opt_text(value, "taskId"),
            sender_task_id: opt_text(value, "senderTaskId"),
            sender_chat: present(value, "senderChat"),
            held_request_ids: opt_list(value, "heldRequestIds"),
            sender: value.get("sender").cloned().unwrap_or(Value::Null),
            sender_member: present(value, "senderMember"),
            requester_ids: opt_list(value, "requesterIds"),
            audience_ids: opt_list(value, "audienceIds"),
            recipient_agent_ids: strings_of(value, "recipientAgentIds"),
            text: opt_text(value, "text").unwrap_or_default(),
            reply_to_message_id: opt_text(value, "replyToMessageId"),
            expects_reply: value.get("expectsReply").and_then(Value::as_bool),
            welcome: super::state::js_truthy(value.get("welcome")),
            agent_setup: super::state::js_truthy(value.get("agentSetup")),
            draft_ids: opt_list(value, "draftIds"),
            voice_recording_draft_id: opt_text(value, "voiceRecordingDraftId"),
            source_paths: opt_list(value, "sourcePaths"),
            idempotency_key: opt_text(value, "idempotencyKey"),
            message_id: None,
            peers: present(value, "peers"),
            peer_hop: value.get("peerHop").and_then(Value::as_u64),
        }
    }
}

/// The checked send of [`MailboxStore::enqueue_begin`], for [`MailboxStore::enqueue_finish`].
pub struct EnqueuePlan {
    input: EnqueueInput,
    recipients: Vec<String>,
    gate: super::gate::PreparedDelivery,
    text: String,
    drafts: Vec<Value>,
    voice_draft: Option<Value>,
    source_paths: Vec<String>,
    created_at: String,
    message_id: String,
}

pub enum EnqueueStep {
    /// The receipt of an earlier send with the same idempotency key.
    Done(Value),
    Plan(Box<EnqueuePlan>),
}

/// The committed files of a channel message (`CommittedChannelAttachments`): [`Mailbox::accept_channel_attachments`]
/// and [`Mailbox::revert_channel_attachments`] are its `accept` and `revert`.
#[derive(Debug, Clone, PartialEq)]
pub struct CommittedChannelAttachments {
    pub text: String,
    pub attachments: Vec<Value>,
    pub message_id: String,
    drafts: Vec<Value>,
}

/// `commitChannelAttachments` input.
pub struct ChannelAttachmentsInput {
    pub channel_id: String,
    pub message_id: String,
    pub text: String,
    pub draft_ids: Vec<String>,
    pub source_paths: Option<Vec<String>>,
    pub sender: Option<Value>,
    /// `assertOpen`: runs after the copy; an error ends the commit.
    pub assert_open: Option<Box<dyn FnOnce() -> AgentResult<()>>>,
}

/// The note of `answerFailedRequest` before its two outside checks.
#[derive(Debug, Clone, PartialEq)]
pub struct FailedRequestNote {
    pub requester: String,
    pub answer_task_id: Option<String>,
    pub input: EnqueueInput,
}

/// `keepDraft` result.
#[derive(Debug, Clone, PartialEq)]
pub enum KeptDraft {
    Kept(Value),
    Missing,
    Type,
}

const UNFINISHED_TRANSFER_AGE: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

fn voice_transfer_id(message_id: &str) -> String {
    format!("voice-{message_id}")
}

fn paths_of(records: &[Value]) -> Vec<String> {
    records.iter().map(|r| s(r, "path").to_string()).collect()
}

/// The unique paths of the files that are not deleted, in order.
fn live_paths<'a>(files: impl IntoIterator<Item = &'a Value>) -> Vec<String> {
    dedupe(files.into_iter().filter(|f| !truthy(f, "deletedAt")).map(|f| s(f, "path").to_string()))
}

/// The managed files of `paths` that no live record keeps (`deletions` of the delete Effects).
fn unused_managed(store: &MailboxStore, paths: &[String], managed: &HashMap<String, Option<String>>) -> Vec<String> {
    let in_use: HashSet<&str> =
        store.file_records().into_iter().filter(|r| !truthy(r, "deletedAt")).map(|r| s(r, "path")).collect();
    paths
        .iter()
        .filter(|path| !in_use.contains(path.as_str()))
        .filter_map(|path| managed.get(path).cloned().flatten())
        .collect()
}

impl MailboxStore {
    /// The first part of `enqueue`: the idempotent receipt, or the checked send.
    pub fn enqueue_begin(&self, input: EnqueueInput) -> AgentResult<EnqueueStep> {
        if let Some(key) = input.idempotency_key.as_deref().filter(|k| !k.is_empty())
            && let Some(existing) = self.state.idempotency_get(key).filter(|id| !id.is_empty())
        {
            return self.receipt(existing).map(EnqueueStep::Done);
        }
        let recipients = dedupe(input.recipient_agent_ids.iter().cloned());
        let gate = self.prepare_delivery(&recipients)?;
        if recipients.is_empty() {
            return Err(AgentError::text("error.backend.recipientRequired"));
        }
        if input.task_id.is_some() && recipients.len() != 1 {
            return Err(AgentError::new("A task message has one recipient."));
        }
        if recipients.len() > MESSAGE_RECIPIENTS_LIMIT {
            return Err(AgentError::new(text_with(
                "error.backend.recipientLimit",
                &[("limit", Param::Number(MESSAGE_RECIPIENTS_LIMIT as f64))],
            )));
        }
        if recipients.iter().any(|id| id.is_empty() || utf16_len(id) > IDENTIFIER_LIMIT) {
            return Err(AgentError::new("A message recipient is invalid."));
        }
        if input.idempotency_key.as_deref().is_some_and(|key| utf16_len(key) > IDENTIFIER_LIMIT) {
            return Err(AgentError::new("The idempotency key is too long."));
        }
        let text = js_trim(&input.text).to_string();
        if utf16_len(&text) > MESSAGE_TEXT_LIMIT {
            return Err(AgentError::text("error.agent.messageTooLong"));
        }
        let draft_ids = input.draft_ids.clone().unwrap_or_default();
        let mut drafts = Vec::new();
        for id in &draft_ids {
            let Some(index) = self.draft_index(id) else { return Err(draft_gone(id)) };
            let draft = &self.state.drafts[index];
            if truthy(draft, "ownerEditId") {
                return Err(AgentError::text("error.backend.attachmentInQueueEdit"));
            }
            drafts.push(draft.clone());
        }
        if drafts.len() != draft_ids.iter().collect::<HashSet<_>>().len() {
            return Err(AgentError::new("Duplicate attachment draft."));
        }
        let voice_draft = input
            .voice_recording_draft_id
            .as_deref()
            .and_then(|id| self.draft_index(id))
            .map(|i| self.state.drafts[i].clone());
        if input.voice_recording_draft_id.is_some() {
            let valid = voice_draft.as_ref().is_some_and(|voice| {
                !truthy(voice, "ownerEditId")
                    && s(&input.sender, "kind") == "user"
                    && !drafts.iter().any(|d| s(d, "id") == s(voice, "id"))
                    && super::names::playable_media_kind(s(voice, "mimeType")) == Some("audio")
            });
            if !valid {
                return Err(AgentError::new("Invalid voice recording draft."));
            }
        }
        let mut source_paths = paths_of(&drafts);
        source_paths.extend(input.source_paths.clone().unwrap_or_default());
        if text.is_empty() && source_paths.is_empty() {
            return Err(AgentError::text("error.backend.messageEmpty"));
        }
        if source_paths.len() > MAX_ATTACHMENTS {
            return Err(AgentError::new(text_with("error.backend.attachLimit", &[("limit", Param::Number(MAX_ATTACHMENTS as f64))])));
        }
        let message_id = input.message_id.clone().unwrap_or_else(random_uuid);
        if self.message(&message_id).is_some() {
            return Err(AgentError::new("A message with this id exists already."));
        }
        Ok(EnqueueStep::Plan(Box::new(EnqueuePlan {
            input,
            recipients,
            gate,
            text,
            drafts,
            voice_draft,
            source_paths,
            created_at: self.now_iso(),
            message_id,
        })))
    }

    /// The last part of `enqueue`, after the files were copied. `Err((error, remove))`: the transfer folders to remove
    /// before the error is given.
    fn enqueue_finish(
        &mut self,
        plan: &EnqueuePlan,
        attachments: Vec<Value>,
        voice: Option<Value>,
    ) -> Result<Vec<String>, AgentError> {
        self.validate_delivery(&plan.gate)?;
        let input = &plan.input;
        let message_id = plan.message_id.as_str();
        let committed: HashMap<&str, &Value> =
            plan.drafts.iter().zip(attachments.iter()).map(|(draft, attachment)| (s(draft, "id"), attachment)).collect();
        let messaging = match input.messaging.clone().filter(|v| super::state::js_truthy(Some(v))) {
            Some(messaging) => Some(messaging),
            None => self.answer_return_of(input, &plan.recipients),
        };
        let mut message = Map::new();
        if let Some(channel) = &input.channel_id {
            message.insert("channelId".into(), json!(channel));
        }
        if let Some(messaging) = messaging {
            message.insert("messaging".into(), messaging);
        }
        if let Some(origin) = input.messaging_return.clone().filter(|v| super::state::js_truthy(Some(v))) {
            message.insert("messagingReturn".into(), origin);
        }
        let task = input.task_id.as_deref().filter(|t| !t.is_empty());
        let sender_task = input.sender_task_id.as_deref().filter(|t| !t.is_empty());
        if let Some(task) = task {
            message.insert("taskId".into(), json!(task));
        }
        if let Some(task) = sender_task {
            message.insert("senderTaskId".into(), json!(task));
        }
        if let Some(chat) = &input.sender_chat {
            message.insert("senderChat".into(), chat.clone());
        }
        if (task.is_some() || sender_task.is_some())
            && let Some(held) = input.held_request_ids.as_ref().filter(|h| !h.is_empty())
        {
            message.insert("heldRequestIds".into(), json!(held));
        }
        message.insert("id".into(), json!(message_id));
        message.insert("sender".into(), stored_sender(&input.sender));
        if s(&input.sender, "kind") == "user"
            && let Some(member) = input.sender_member.clone().filter(|v| super::state::js_truthy(Some(v)))
        {
            message.insert("senderMember".into(), member);
        }
        if matches!(s(&input.sender, "kind"), "agent" | "routine")
            && let Some(ids) = input.requester_ids.as_ref().filter(|ids| !ids.is_empty())
        {
            message.insert("requesterIds".into(), json!(ids));
        }
        let text = rewrite_attachment_references(&plan.text, |reference| {
            committed.get(reference).map(|a| (s(a, "id").to_string(), s(a, "name").to_string()))
        });
        message.insert("text".into(), json!(text));
        message.insert("attachments".into(), Value::Array(attachments.clone()));
        if let Some(voice) = voice {
            message.insert("voiceRecording".into(), voice);
        }
        message.insert(
            "replyToMessageId".into(),
            input.reply_to_message_id.as_ref().map_or(Value::Null, |id| json!(id)),
        );
        if input.expects_reply == Some(false) {
            message.insert("expectsReply".into(), json!(false));
        }
        if let Some(peers) = input.peers.clone().or_else(|| self.peers_of_reply(input)) {
            message.insert("peers".into(), peers);
        }
        if let Some(hop) = input.peer_hop.filter(|hop| *hop > 0) {
            message.insert("peerHop".into(), json!(hop));
        }
        if input.welcome {
            message.insert("welcome".into(), json!(true));
        }
        if input.agent_setup {
            message.insert("agentSetup".into(), json!(true));
        }
        message.insert("createdAt".into(), json!(plan.created_at));
        let deliveries: Vec<Value> = plan
            .recipients
            .iter()
            .map(|recipient| {
                json!({
                    "id": random_uuid(),
                    "messageId": message_id,
                    "recipientAgentId": recipient,
                    "queueOrder": crate::files::json_number(self.next_queue_order(recipient)),
                    "status": "queued",
                    "turnId": null,
                    "error": null,
                    "createdAt": plan.created_at,
                })
            })
            .collect();
        let delivery_ids: Vec<String> = deliveries.iter().map(|d| s(d, "id").to_string()).collect();
        self.state.messages.push(Value::Object(message));
        super::record_restart_activity();
        self.state.deliveries.extend(deliveries);
        self.note_audience(message_id, input);
        let key = input.idempotency_key.as_deref().filter(|k| !k.is_empty());
        if let Some(key) = key {
            self.remember_idempotency_key(key, message_id);
        }
        let mut used: Vec<Value> = plan.drafts.clone();
        if let Some(voice) = &plan.voice_draft {
            used.push(voice.clone());
        }
        let used_ids: HashSet<&str> = used.iter().map(|d| s(d, "id")).collect();
        self.state.drafts.retain(|draft| !used_ids.contains(s(draft, "id")));
        self.changes.message_ids.add(message_id);
        for id in &delivery_ids {
            self.changes.delivery_ids.add(id);
        }
        for draft in &used {
            self.changes.draft_ids.add(s(draft, "id"));
        }
        if let Err(error) = self.persist_event("mailbox.updated") {
            let ids: HashSet<&String> = delivery_ids.iter().collect();
            self.state.messages.retain(|m| s(m, "id") != message_id);
            self.state.deliveries.retain(|d| !ids.contains(&s(d, "id").to_string()));
            self.audience.remove(message_id);
            if let Some(key) = key
                && self.state.idempotency_get(key) == Some(message_id)
            {
                self.forget_idempotency_key(key);
            }
            for draft in &used {
                if self.draft_index(s(draft, "id")).is_none() {
                    self.state.drafts.push(draft.clone());
                }
            }
            return Err(error);
        }
        Ok(paths_of(&used))
    }

    /// Keeps the carried audience of an agent message, and drops the records of messages that no delivery waits for.
    fn note_audience(&mut self, message_id: &str, input: &EnqueueInput) {
        if s(&input.sender, "kind") == "agent"
            && let Some(ids) = &input.audience_ids
        {
            self.audience.insert(message_id.to_string(), ids.clone());
        }
        if self.audience.is_empty() {
            return;
        }
        let open: HashSet<&str> =
            self.state.deliveries.iter().filter(|delivery| super::state::is_active(delivery)).map(|d| s(d, "messageId")).collect();
        self.audience.retain(|id, _| open.contains(id.as_str()));
    }

    /// `#answerReturn(input, recipients)`.
    fn answer_return_of(&self, input: &EnqueueInput, recipients: &[String]) -> Option<Value> {
        if s(&input.sender, "kind") != "agent" {
            return None;
        }
        let reply = input.reply_to_message_id.as_deref().filter(|r| !r.is_empty())?;
        self.answer_return(&[reply.to_string()], recipients)
    }

    /// `enqueue(input)` of a send without files (an agent's message, a note): no wait.
    pub fn enqueue_now(&mut self, input: EnqueueInput) -> AgentResult<Value> {
        match self.enqueue_begin(input)? {
            EnqueueStep::Done(receipt) => Ok(receipt),
            EnqueueStep::Plan(plan) => {
                if !plan.source_paths.is_empty() || plan.voice_draft.is_some() {
                    return Err(AgentError::new("A send with files needs the mailbox's file step."));
                }
                self.enqueue_finish(&plan, Vec::new(), None)?;
                self.receipt(&plan.message_id)
            }
        }
    }

    /// `moveToTask(agentId, deliveryId, taskId)`.
    pub fn move_to_task(&mut self, agent_id: &str, delivery_id: &str, task_id: &str) -> AgentResult<()> {
        let index = self.agent_delivery_index(agent_id, delivery_id);
        let usable = index.is_some_and(|i| {
            let d = &self.state.deliveries[i];
            status(d) == "queued" && !truthy(d, "editId") && !self.queue_updates.contains(delivery_id)
        });
        let Some(index) = index.filter(|_| usable) else {
            return Err(AgentError::text("error.backend.queuedMessageUnavailable"));
        };
        let message_id = s(&self.state.deliveries[index], "messageId").to_string();
        let message = self.require_message(&message_id, None)?;
        let recipients = self.state.deliveries.iter().filter(|d| s(d, "messageId") == message_id).count();
        if sender_kind(message) != "user"
            || truthy(message, "channelId")
            || truthy(message, "messaging")
            || truthy(message, "taskId")
            || recipients != 1
        {
            return Err(AgentError::text("error.backend.threadMoveRefused"));
        }
        let Some(position) = self.state.messages.iter().position(|m| s(m, "id") == message_id) else {
            return Err(AgentError::new(format!("Mailbox message is missing: {message_id}")));
        };
        let previous = self.state.messages[position].clone();
        set(&mut self.state.messages[position], "taskId", json!(task_id));
        self.changes.message_ids.add(&message_id);
        if let Err(error) = self.persist("mailbox.task-assigned", Some(format!("mailbox:task-assigned:{delivery_id}")), &[], false) {
            self.state.messages[position] = previous;
            return Err(error);
        }
        Ok(())
    }

    /// `returnTaskAnswers(agentId, taskId)`.
    pub fn return_task_answers(&mut self, agent_id: &str, task_id: &str) -> AgentResult<usize> {
        let mut ids: Vec<String> = Vec::new();
        for delivery in self.queued_for(agent_id) {
            let message = self.require_message(s(delivery, "messageId"), None)?;
            if str_of(message, "taskId") == Some(task_id)
                && let Some(sender) = sender_agent(message)
                && (sender != agent_id || message.get("replyToMessageId") != Some(&Value::Null))
                && !ids.iter().any(|id| id == s(message, "id"))
            {
                ids.push(s(message, "id").to_string());
            }
        }
        if ids.is_empty() {
            return Ok(0);
        }
        let previous = self.state.messages.clone();
        for message in &mut self.state.messages {
            if ids.iter().any(|id| id == s(message, "id")) {
                delete(message, "taskId");
            }
        }
        for id in &ids {
            self.changes.message_ids.add(id);
        }
        let command = format!("mailbox:task-answers-returned:{task_id}:{}", random_uuid());
        if let Err(error) = self.persist("mailbox.task-answers-returned", Some(command), &[], false) {
            self.state.messages = previous;
            return Err(error);
        }
        Ok(ids.len())
    }

    /// The state change of `deleteAgentData(agentId, channelThreadIds)` (the files go by the outbox).
    pub fn delete_agent_data_now(&mut self, agent_id: &str, channel_thread_ids: &[String]) -> AgentResult<()> {
        let previous = self.state.clone();
        let threads: HashSet<&str> = channel_thread_ids.iter().map(String::as_str).collect();
        let removed_generated: Vec<Value> = self
            .state
            .generated_attachments
            .iter()
            .filter(|a| {
                str_of(a, "ownerAgentId") == Some(agent_id)
                    && !truthy_str(a, "ownerThreadId").is_some_and(|thread| threads.contains(thread))
            })
            .cloned()
            .collect();
        let mut roots: Vec<String> = Vec::new();
        let add_root = |roots: &mut Vec<String>, root: String| {
            if !roots.contains(&root) {
                roots.push(root);
            }
        };
        self.state.deliveries.retain(|d| s(d, "recipientAgentId") != agent_id);
        let remaining: HashSet<String> = self.state.deliveries.iter().map(|d| s(d, "messageId").to_string()).collect();
        let mut removed_messages: Vec<String> = Vec::new();
        let files = self.files.clone();
        self.state.messages.retain(|message| {
            let keep = remaining.contains(s(message, "id")) || has(message, "channelId");
            if !keep {
                if !removed_messages.iter().any(|id| id == s(message, "id")) {
                    removed_messages.push(s(message, "id").to_string());
                }
                for attachment in message_files(message) {
                    if let Some(root) = files.transfer_root_for_path(s(attachment, "path")) {
                        add_root(&mut roots, root);
                    }
                }
            }
            keep
        });
        for id in &removed_messages {
            add_root(&mut roots, files.transfer_root(id).display().to_string());
        }
        let removed: HashSet<String> = removed_messages.into_iter().collect();
        self.state.paused_agent_ids.retain(|id| id != agent_id);
        self.state.reactions.retain(|r| s(r, "agentId") != agent_id && !removed.contains(s(r, "messageId")));
        self.replace_idempotency(|_, message_id| !removed.contains(message_id));
        let generated_ids: HashSet<&str> = removed_generated.iter().map(|a| s(a, "id")).collect();
        self.state.generated_attachments.retain(|a| !generated_ids.contains(s(a, "id")));
        let mut deletions = roots;
        deletions.extend(removed_generated.iter().filter_map(|a| files.generated_root_for_path(s(a, "path"))));
        let command = format!("mailbox:hard-delete:{}", random_uuid());
        if let Err(error) = self.persist("mailbox.agent-data-deleted", Some(command), &deletions, true) {
            self.replace_state(previous);
            return Err(error);
        }
        Ok(())
    }

    /// The state change of `deleteChannelData(channelId, threadIds)`.
    pub fn delete_channel_data_now(&mut self, channel_id: &str, thread_ids: &[String]) -> AgentResult<()> {
        let previous = self.state.clone();
        let removed: HashSet<String> =
            self.state.messages.iter().filter(|m| str_of(m, "channelId") == Some(channel_id)).map(|m| s(m, "id").to_string()).collect();
        let threads: HashSet<&str> = thread_ids.iter().map(String::as_str).collect();
        let mut roots: Vec<String> = Vec::new();
        let add = |roots: &mut Vec<String>, root: String| {
            if !roots.contains(&root) {
                roots.push(root);
            }
        };
        for message in self.state.messages.iter().filter(|m| removed.contains(s(m, "id"))) {
            add(&mut roots, self.files.transfer_root(s(message, "id")).display().to_string());
            for attachment in message_files(message) {
                if let Some(root) = self.files.transfer_root_for_path(s(attachment, "path")) {
                    add(&mut roots, root);
                }
            }
        }
        let removed_generated: Vec<Value> = self
            .state
            .generated_attachments
            .iter()
            .filter(|a| str_of(a, "ownerThreadId").is_some_and(|thread| threads.contains(thread)))
            .cloned()
            .collect();
        self.state.messages.retain(|m| str_of(m, "channelId") != Some(channel_id));
        self.state.deliveries.retain(|d| !removed.contains(s(d, "messageId")));
        self.state.reactions.retain(|r| !removed.contains(s(r, "messageId")));
        self.replace_idempotency(|_, message_id| !removed.contains(message_id));
        let generated_ids: HashSet<&str> = removed_generated.iter().map(|a| s(a, "id")).collect();
        self.state.generated_attachments.retain(|a| !generated_ids.contains(s(a, "id")));
        for attachment in &removed_generated {
            if let Some(root) = self.files.generated_root_for_path(s(attachment, "path")) {
                add(&mut roots, root);
            }
        }
        let command = format!("mailbox:channel-delete:{}", random_uuid());
        if let Err(error) = self.persist("mailbox.channel-data-deleted", Some(command), &roots, true) {
            self.replace_state(previous);
            return Err(error);
        }
        Ok(())
    }

    /// The checks of `answerFailedRequest` that read only the mailbox: the note for the requester, before
    /// `agentExists(requester)` and `taskOpen(answerTaskId)` (which [`Mailbox::answer_failed_request`] asks outside the
    /// lock).
    pub fn failed_request_note(&self, delivery_id: &str, recovered: bool, temporary: bool) -> Option<FailedRequestNote> {
        let delivery = self.delivery(delivery_id)?;
        let request = self.message(s(delivery, "messageId"));
        let steered = status(delivery) == "interrupted" && self.steered_into_other_work(delivery_id);
        let outcome = match status(delivery) {
            "failed" => "failed",
            "interrupted" if steered || recovered => "interrupted",
            _ => return None,
        };
        let request = request?;
        let requester = sender_agent(request)?.to_string();
        if truthy(request, "channelId") {
            return None;
        }
        let teammate = s(delivery, "recipientAgentId").to_string();
        let request_id = s(request, "id").to_string();
        let origin = self.chain_origin_agent_id(&request_id);
        if requester == teammate
            || origin.as_deref().is_none_or(|origin| origin.is_empty() || origin == teammate)
            || super::state::no_reply(request)
            || self.has_reply_from(&teammate, &request_id)
        {
            return None;
        }
        let answer_task_id =
            self.answer_task_id(&teammate, &request_id, std::slice::from_ref(&requester)).filter(|task| !task.is_empty());
        let result = if outcome == "failed" {
            let reason = str_of(delivery, "error").unwrap_or("The provider gave no reason.");
            format!(
                "Result: CodeBot note, not written by this teammate: the request failed before the teammate answered. {}",
                utf16_head(reason, FAILED_REQUEST_REASON_LIMIT)
            )
        } else if steered {
            "Result: CodeBot note, not written by this teammate: the request went into a running turn of the teammate, and that turn ended before the teammate answered.".to_string()
        } else {
            "Result: CodeBot note, not written by this teammate: the teammate's turn stopped when CodeBot or its provider restarted, before the teammate answered. Part of the work can be done.".to_string()
        };
        let unblock = if outcome == "failed" && temporary {
            "Unblock: The failure can be temporary. Send the request again one time if you still need the result. If it fails again, tell the user."
        } else if outcome == "failed" {
            "Unblock: The user must fix the cause, then ask for the request again."
        } else if steered {
            "Unblock: Send the request again if you still need the result."
        } else {
            "Unblock: Check what the teammate already did, then send the request again if you still need the result."
        };
        let input = EnqueueInput {
            sender: json!({ "kind": "agent", "agentId": teammate }),
            requester_ids: request.get("requesterIds").filter(|v| v.is_array()).map(|_| strings_of(request, "requesterIds")),
            audience_ids: self.audience.get(&request_id).cloned(),
            recipient_agent_ids: vec![requester.clone()],
            text: ["Status: blocked", &result, "Evidence: none", unblock].join("\n"),
            reply_to_message_id: Some(request_id),
            expects_reply: Some(false),
            idempotency_key: Some(format!("{FAILED_REQUEST_KEY_PREFIX}{delivery_id}")),
            ..EnqueueInput::default()
        };
        Some(FailedRequestNote { requester, answer_task_id, input })
    }

    /// `persistGeneratedAttachmentsWithConversation(snapshot, eventType, detail, attachmentIds)`: the staged files go
    /// into the state in the same transaction as the changed conversation messages; the saved snapshot.
    pub fn persist_generated_attachments_with_conversation(
        &mut self,
        snapshot: &Value,
        event_type: &str,
        detail: &Value,
        attachment_ids: &[String],
    ) -> AgentResult<Value> {
        let staged = self.staged_of(attachment_ids)?;
        let mut next = self.state.clone();
        next.generated_attachments.extend(staged.iter().cloned());
        let changed: Vec<Value> = snapshot
            .get("messages")
            .and_then(Value::as_array)
            .map(|messages| {
                messages
                    .iter()
                    .filter(|m| {
                        m.get("attachments").and_then(Value::as_array).is_some_and(|list| {
                            list.iter().any(|a| attachment_ids.iter().any(|id| Some(id.as_str()) == str_of(a, "id")))
                        })
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        for attachment in &staged {
            self.changes.generated_attachment_ids.add(s(attachment, "id"));
        }
        let now = self.now_iso();
        let mailbox = json!({
            "commandId": format!("mailbox:attachment.generated-batch:{}", random_uuid()),
            "state": next.to_value(),
            "changes": self.changes.to_value(),
            "eventType": "attachment.generated-batch",
            "fileDeletions": [],
            "outboxIds": [],
            "writeIdempotency": true,
            "now": now,
        });
        let thread_id = snapshot.get("threadId").and_then(Value::as_str).filter(|t| !t.is_empty()).map(str::to_string);
        let persisted = match thread_id {
            None => {
                self.db().with(|db| mailbox_projection::apply_mailbox_changes(db, &mailbox))?;
                snapshot.clone()
            }
            Some(thread_id) => {
                let conversation = json!({
                    "agentId": snapshot.get("agentId"),
                    "threadId": thread_id,
                    "activeTurnId": snapshot.get("activeTurnId"),
                    "changedMessages": changed,
                    "eventType": event_type,
                    "detail": detail,
                    "commandId": format!("conversation:{event_type}:{}", random_uuid()),
                    "commandIdGiven": true,
                    "activityId": random_uuid(),
                    "now": now,
                });
                let revision = self.db().with(|db| {
                    codebot_db::schema::with_transaction(db.connection(), || {
                        mailbox_projection::apply_mailbox_changes(db, &mailbox)?;
                        codebot_db::conversation_writer::persist_conversation_changes(db, &conversation)
                    })
                })?;
                let mut saved = snapshot.clone();
                set(&mut saved, "revision", json!(revision));
                saved
            }
        };
        self.state = next;
        self.changes.clear();
        self.staged_generated.retain(|a| !attachment_ids.iter().any(|id| id == s(a, "id")));
        Ok(persisted)
    }

    /// `persistGeneratedAttachmentsWith(attachmentIds, eventType, write)`: the staged files go into the state in the
    /// transaction of `write` (which must not call the mailbox).
    pub fn persist_generated_attachments_with<T>(
        &mut self,
        attachment_ids: &[String],
        event_type: &str,
        write: impl FnOnce(&codebot_db::store::CodeBotDb) -> Result<T, codebot_db::schema::DbError>,
    ) -> AgentResult<T> {
        if attachment_ids.is_empty() {
            return self.db().with(write);
        }
        let staged = self.staged_of(attachment_ids)?;
        let mut next = self.state.clone();
        next.generated_attachments.extend(staged.iter().cloned());
        for attachment in &staged {
            self.changes.generated_attachment_ids.add(s(attachment, "id"));
        }
        let mailbox = json!({
            "commandId": format!("mailbox:{event_type}:{}", random_uuid()),
            "state": next.to_value(),
            "changes": self.changes.to_value(),
            "eventType": event_type,
            "fileDeletions": [],
            "outboxIds": [],
            "writeIdempotency": true,
            "now": self.now_iso(),
        });
        let result = self.db().with(|db| {
            codebot_db::schema::with_transaction(db.connection(), || {
                mailbox_projection::apply_mailbox_changes(db, &mailbox)?;
                write(db)
            })
        });
        let result = match result {
            Ok(result) => result,
            Err(error) => {
                for attachment in &staged {
                    self.changes.generated_attachment_ids.remove(s(attachment, "id"));
                }
                return Err(error);
            }
        };
        self.state = next;
        self.changes.clear();
        self.staged_generated.retain(|a| !attachment_ids.iter().any(|id| id == s(a, "id")));
        Ok(result)
    }

    fn staged_of(&self, ids: &[String]) -> AgentResult<Vec<Value>> {
        ids.iter()
            .map(|id| {
                self.staged_generated
                    .iter()
                    .find(|a| s(a, "id") == id)
                    .cloned()
                    .ok_or_else(|| AgentError::new(format!("Staged generated attachment is missing: {id}")))
            })
            .collect()
    }

    /// `#stagedGeneratedAttachments.set(id, attachment)`.
    fn stage(&mut self, attachment: Value) {
        match self.staged_generated.iter_mut().find(|a| s(a, "id") == s(&attachment, "id")) {
            Some(slot) => *slot = attachment,
            None => self.staged_generated.push(attachment),
        }
    }

    /// The live records with id `file_id` (`#undeletedFileRecords`).
    fn undeleted_file_paths(&self, file_id: &str) -> AgentResult<Vec<String>> {
        let targets: Vec<&Value> =
            self.file_records().into_iter().filter(|r| s(r, "id") == file_id && !truthy(r, "deletedAt")).collect();
        if targets.is_empty() {
            return Err(AgentError::text("error.backend.fileGone"));
        }
        Ok(targets.into_iter().map(|t| s(t, "path").to_string()).collect())
    }
}

/// The task found by `deleteTaskMessages` (`found()`).
fn task_messages(store: &MailboxStore, agent_id: &str, task_id: &str) -> AgentResult<HashSet<String>> {
    let lane: Vec<&Value> = store.state.messages.iter().filter(|m| str_of(m, "taskId") == Some(task_id)).collect();
    let lane_ids: HashSet<&str> = lane.iter().map(|m| s(m, "id")).collect();
    if store
        .state
        .deliveries
        .iter()
        .any(|d| lane_ids.contains(s(d, "messageId")) && (s(d, "recipientAgentId") != agent_id || is_active(d)))
    {
        return Err(AgentError::text("error.backend.threadStillRunning"));
    }
    Ok(lane.into_iter().filter(|m| !teammate_answer(m, agent_id)).map(|m| s(m, "id").to_string()).collect())
}

fn teammate_answer(message: &Value, agent_id: &str) -> bool {
    sender_agent(message).is_some_and(|sender| sender != agent_id)
}

/// The shown messages of `deleteShownMessages` (`found()`): the deliveries, the person's deliveries and the messages
/// that lose their last delivery.
fn shown_messages(store: &MailboxStore, agent_id: &str, shown: &HashSet<String>) -> (bool, Vec<String>, Vec<String>) {
    let deliveries: Vec<&Value> =
        store.state.deliveries.iter().filter(|d| shown.contains(s(d, "id")) && s(d, "recipientAgentId") == agent_id).collect();
    let msgs = store.msgs();
    let personal: Vec<(&Value, &Value)> = deliveries
        .iter()
        .filter_map(|d| msgs.get(s(d, "messageId")).filter(|m| sender_kind(m) == "user").map(|m| (*d, *m)))
        .collect();
    let removed: HashSet<&str> = personal.iter().map(|(d, _)| s(d, "id")).collect();
    let kept: HashSet<&str> =
        store.state.deliveries.iter().filter(|d| !removed.contains(s(d, "id"))).map(|d| s(d, "messageId")).collect();
    let last_of = dedupe(personal.iter().filter(|(_, m)| !kept.contains(s(m, "id"))).map(|(_, m)| s(m, "id").to_string()));
    (
        deliveries.iter().any(|d| is_active(d)),
        personal.iter().map(|(d, _)| s(d, "id").to_string()).collect(),
        last_of,
    )
}

impl Mailbox {
    async fn managed_paths(&self, paths: Vec<String>, io: Io) -> HashMap<String, Option<String>> {
        if paths.is_empty() {
            return HashMap::new();
        }
        let files = self.files.clone();
        io.run(move || paths.into_iter().map(|path| (path.clone(), files.managed_transfer_file(&path))).collect()).await
    }

    async fn remove_directories(&self, paths: Vec<String>, io: Io) -> AgentResult<()> {
        if paths.is_empty() {
            return Ok(());
        }
        let files = self.files.clone();
        io.run(move || files.remove_attachment_directories(&paths)).await
    }

    async fn remove_paths(&self, paths: Vec<PathBuf>, io: Io) -> AgentResult<()> {
        io.run(move || paths.iter().try_for_each(|path| rm(path))).await
    }

    /// `initialize()`: the state of the database (or of the legacy `mailbox.json`), the drafts that a restart keeps,
    /// and the file deletions that an earlier run left.
    pub async fn initialize(&self, io: Io) -> AgentResult<()> {
        if self.with(|store| store.initialized) {
            return Ok(());
        }
        let (state_path, files) = self.with(|store| (store.state_path.clone(), self.files.clone()));
        let folder = state_path.parent().map(Path::to_path_buf).unwrap_or_default();
        io.run(move || {
            let made = crate::files::make_private_folder(&folder).map_err(|e| AgentError::new(e.to_string()));
            let initialized = files.initialize();
            made.and(initialized)
        })
        .await?;
        let stored = self.with(|store| store.db().with(|db| mailbox_projection::read_mailbox_state(db.connection())))?;
        let mut skipped_drafts: Vec<String> = Vec::new();
        if !stored.is_null() {
            let (state, skipped) = read_stored_mailbox_state(&stored)?;
            skipped_drafts.extend(skipped.iter().filter(|row| row.kind == "draft").filter_map(|row| row.id.clone()));
            let normalized = normalize_stored_state(state);
            self.with(|store| {
                store.replace_state(normalized);
                if !skipped.is_empty() {
                    tracing::warn!(?skipped, "Stored mailbox rows cannot be read. They stay as they are, and the rest is used without them.");
                    return Ok(());
                }
                if js_json_text(&store.state.to_value()) != js_json_text(&stored) {
                    store.persist("mailbox.normalized", None, &[], true)?;
                }
                Ok::<(), AgentError>(())
            })?;
        } else {
            let path = state_path.clone();
            let legacy = io.run(move || read_legacy_file(&path)).await?;
            self.with(|store| store.replace_state(normalize_stored_state(legacy)));
            let (path, backup) = (state_path.clone(), self.legacy_backup_root());
            io.run(move || backup_legacy_file(&path, &backup)).await?;
            self.with(|store| store.persist("mailbox.legacy-imported", Some("legacy-import:mailbox:v1".into()), &[], true))?;
        }
        let retained: Vec<String> = self.with(|store| {
            let started_at = store.now_ms();
            let holds: Vec<(String, String)> = store
                .state
                .deliveries
                .iter()
                .filter(|d| status(d) == "queued")
                .filter_map(|d| truthy_str(d, "editId").map(|edit| (s(d, "id").to_string(), edit.to_string())))
                .collect();
            for (id, edit_id) in holds {
                store.edit_holds.insert(id, super::store::EditHold { edit_id, started_at });
            }
            let active: HashSet<String> = store.edit_holds.values().map(|hold| hold.edit_id.clone()).collect();
            let retained: Vec<Value> = store
                .state
                .drafts
                .iter()
                .filter(|draft| {
                    truthy(draft, "preserveOnRestart") || truthy_str(draft, "ownerEditId").is_some_and(|edit| active.contains(edit))
                })
                .cloned()
                .collect();
            if retained.len() != store.state.drafts.len() {
                let ids: Vec<String> = store.state.drafts.iter().map(|d| s(d, "id").to_string()).collect();
                for id in ids {
                    store.changes.draft_ids.add(&id);
                }
                store.state.drafts = retained.clone();
                store.persist_event("mailbox.drafts-cleared")?;
            }
            Ok::<_, AgentError>(retained.iter().map(|d| s(d, "id").to_string()).collect())
        })?;
        let mut kept = retained;
        kept.extend(skipped_drafts);
        let files = self.files.clone();
        let reset = move || {
            files.remove_unfinished_transfers(UNFINISHED_TRANSFER_AGE);
            files.reset_drafts(&kept)
        };
        if let Err(error) = io.run(reset).await {
            tracing::warn!(error = %error.message, "The files of an old draft could not be removed.");
        }
        self.drain_file_deletion_outbox(io).await?;
        self.with(|store| store.initialized = true);
        Ok(())
    }

    fn legacy_backup_root(&self) -> PathBuf {
        self.with(|store| store.state_path.parent().map(|p| p.join("legacy-backup-v1")).unwrap_or_default())
    }

    /// `#drainFileDeletionOutboxEffect()`: each pending deletion is tried once more.
    pub async fn drain_file_deletion_outbox(&self, io: Io) -> AgentResult<()> {
        let pending = self.with(|store| store.db().with(|db| mailbox_projection::pending_file_deletions(db.connection())))?;
        for item in pending.as_array().cloned().unwrap_or_default() {
            let id = s(&item, "id").to_string();
            let path = PathBuf::from(s(&item, "path"));
            let files = self.files.clone();
            let removed = io.run(move || files.remove_managed_file(&path)).await;
            let removed = removed.and_then(|()| {
                self.with(|store| store.db().with(|db| mailbox_projection::complete_file_deletion(db.connection(), &id)))
            });
            if let Err(error) = removed {
                self.with(|store| {
                    store.db().with(|db| mailbox_projection::fail_file_deletion(db.connection(), &id, &error.message))
                })?;
            }
        }
        Ok(())
    }

    /// `answerFailedRequest(deliveryId, taskOpen, agentExists, recovered, temporary)`: the note that a teammate's
    /// request failed, sent to the requester; the requester. `task_open` and `agent_exists` run outside the mailbox
    /// lock, so they may read the mailbox.
    pub fn answer_failed_request(
        &self,
        delivery_id: &str,
        task_open: impl Fn(&str) -> bool,
        agent_exists: impl Fn(&str) -> bool,
        recovered: bool,
        temporary: bool,
    ) -> AgentResult<Option<String>> {
        let Some(note) = self.with(|store| store.failed_request_note(delivery_id, recovered, temporary)) else {
            return Ok(None);
        };
        if !agent_exists(&note.requester) {
            return Ok(None);
        }
        let FailedRequestNote { requester, answer_task_id, mut input } = note;
        input.task_id = answer_task_id.filter(|task| task_open(task));
        self.with(|store| store.enqueue_now(input))?;
        Ok(Some(requester))
    }

    /// `prepareAttachments(paths)`.
    pub async fn prepare_attachments(&self, paths: Vec<String>, io: Io) -> AgentResult<Vec<Value>> {
        self.prepare_imported_attachments(paths, Vec::new(), false, io).await
    }

    /// `prepareImportedAttachments(paths, data, { voiceRecording })`: drafts of the files.
    pub async fn prepare_imported_attachments(
        &self,
        paths: Vec<String>,
        data: Vec<AttachmentData>,
        voice_recording: bool,
        io: Io,
    ) -> AgentResult<Vec<Value>> {
        let count = paths.len() + data.len();
        if count == 0 {
            return Ok(Vec::new());
        }
        if count > MAX_ATTACHMENTS {
            return Err(AgentError::new(text_with("error.attachment.tooMany", &[("limit", Param::Number(MAX_ATTACHMENTS as f64))])));
        }
        if self.with(|store| store.state.drafts.len()) + count > DRAFT_ATTACHMENTS_LIMIT {
            return Err(AgentError::new(text_with(
                "error.backend.draftAttachmentLimit",
                &[("limit", Param::Number(DRAFT_ATTACHMENTS_LIMIT as f64))],
            )));
        }
        let files = self.files.clone();
        let prepared = io.run(move || files.prepare_drafts(&paths, &data, voice_recording)).await?;
        let persisted = self.with(|store| {
            store.state.drafts.extend(prepared.iter().cloned());
            for draft in &prepared {
                store.changes.draft_ids.add(s(draft, "id"));
            }
            let result = store.persist_event("attachments.prepared");
            if result.is_err() {
                let ids: HashSet<&str> = prepared.iter().map(|d| s(d, "id")).collect();
                store.state.drafts.retain(|d| !ids.contains(s(d, "id")));
            }
            result
        });
        if let Err(error) = persisted {
            self.remove_directories(paths_of(&prepared), io).await?;
            return Err(error);
        }
        Ok(prepared.iter().map(to_attachment_summary).collect())
    }

    /// `keepDraft(id, types)`: a draft of one of `types` becomes a generated file.
    pub async fn keep_draft(&self, id: &str, types: &HashSet<String>, io: Io) -> AgentResult<KeptDraft> {
        let Some(draft) = self.with(|store| store.draft_index(id).map(|i| store.state.drafts[i].clone())) else {
            return Ok(KeptDraft::Missing);
        };
        if !types.contains(s(&draft, "mimeType")) {
            return Ok(KeptDraft::Type);
        }
        let files = self.files.clone();
        let Some(source) = io.run(move || files.resolve_draft(&draft)).await else { return Ok(KeptDraft::Missing) };
        let kept = self
            .store_generated_attachment(
                GeneratedInput {
                    source_path: Some(source.path),
                    name: Some(source.name),
                    mime_type: Some(source.mime_type),
                    ..GeneratedInput::default()
                },
                io,
            )
            .await?;
        self.discard_draft(id, io).await?;
        Ok(KeptDraft::Kept(kept))
    }

    /// `discardDraft(id)`.
    pub async fn discard_draft(&self, id: &str, io: Io) -> AgentResult<()> {
        let removed = self.with(|store| {
            let Some(index) = store.draft_index(id) else { return Ok(None) };
            let draft = store.state.drafts.remove(index);
            store.changes.draft_ids.add(s(&draft, "id"));
            if let Err(error) = store.persist_event("attachment-draft.discarded") {
                store.state.drafts.insert(index, draft);
                return Err(error);
            }
            Ok(Some(draft))
        })?;
        match removed {
            Some(draft) => self.remove_directories(vec![s(&draft, "path").to_string()], io).await,
            None => Ok(()),
        }
    }

    /// `enqueue(input)`: the message and one delivery per recipient; the receipt.
    pub async fn enqueue(&self, input: EnqueueInput, io: Io) -> AgentResult<Value> {
        let plan = match self.with(|store| store.enqueue_begin(input))? {
            EnqueueStep::Done(receipt) => return Ok(receipt),
            EnqueueStep::Plan(plan) => plan,
        };
        let message_id = plan.message_id.clone();
        let transfer_roots = vec![self.files.transfer_root(&message_id), self.files.transfer_root(&voice_transfer_id(&message_id))];
        let attachments = if plan.source_paths.is_empty() {
            Vec::new()
        } else {
            let (files, sender, recipients, created, paths) = (
                self.files.clone(),
                plan.input.sender.clone(),
                plan.recipients.clone(),
                plan.created_at.clone(),
                plan.source_paths.clone(),
            );
            let id = message_id.clone();
            io.run(move || files.commit_message_transfer(&id, &sender, &recipients, &id, &created, &paths)).await?
        };
        let voice = match &plan.voice_draft {
            None => None,
            Some(voice) => {
                let (files, sender, recipients, created) =
                    (self.files.clone(), plan.input.sender.clone(), plan.recipients.clone(), plan.created_at.clone());
                let (id, transfer, path) = (message_id.clone(), voice_transfer_id(&message_id), s(voice, "path").to_string());
                match io.run(move || files.commit_message_transfer(&transfer, &sender, &recipients, &id, &created, &[path])).await {
                    Ok(committed) => committed.into_iter().next().map(|mut attachment| {
                        set(&mut attachment, "mimeType", voice.get("mimeType").cloned().unwrap_or(Value::Null));
                        attachment
                    }),
                    Err(error) => {
                        self.remove_paths(transfer_roots.clone(), io).await?;
                        return Err(error);
                    }
                }
            }
        };
        match self.with(|store| store.enqueue_finish(&plan, attachments, voice)) {
            Ok(used_paths) => {
                let _ = self.remove_directories(used_paths, io).await;
                self.with(|store| store.receipt(&message_id))
            }
            Err(error) => {
                self.remove_paths(transfer_roots, io).await?;
                Err(error)
            }
        }
    }

    /// `commitChannelAttachments(input)`: the files of a channel message, kept as a mailbox message.
    pub async fn commit_channel_attachments(&self, input: ChannelAttachmentsInput, io: Io) -> AgentResult<CommittedChannelAttachments> {
        let ChannelAttachmentsInput { channel_id, message_id, text, draft_ids, source_paths, sender, assert_open } = input;
        let (drafts, created_at) = self.with(|store| {
            if draft_ids.iter().collect::<HashSet<_>>().len() != draft_ids.len() {
                return Err(AgentError::new("Duplicate attachment drafts."));
            }
            let mut drafts = Vec::new();
            for id in &draft_ids {
                let Some(index) = store.draft_index(id) else { return Err(draft_gone(id)) };
                let draft = &store.state.drafts[index];
                if truthy(draft, "ownerEditId") {
                    return Err(AgentError::text("error.backend.attachmentInQueueEdit"));
                }
                drafts.push(draft.clone());
            }
            Ok((drafts, store.now_iso()))
        })?;
        let mut paths = paths_of(&drafts);
        paths.extend(source_paths.unwrap_or_default());
        if paths.len() > MAX_ATTACHMENTS {
            return Err(AgentError::new(text_with("error.backend.attachLimit", &[("limit", Param::Number(MAX_ATTACHMENTS as f64))])));
        }
        let sender = sender.unwrap_or_else(|| json!({ "kind": "user" }));
        let attachments = if paths.is_empty() {
            Vec::new()
        } else {
            let (files, sender, id, created) = (self.files.clone(), sender.clone(), message_id.clone(), created_at.clone());
            io.run(move || files.commit_message_transfer(&id, &sender, &[], &id, &created, &paths)).await?
        };
        if let Some(assert_open) = assert_open
            && let Err(refusal) = assert_open()
        {
            self.remove_paths(vec![self.files.transfer_root(&message_id)], io).await?;
            return Err(refusal);
        }
        let committed: HashMap<&str, &Value> =
            drafts.iter().zip(attachments.iter()).map(|(draft, attachment)| (s(draft, "id"), attachment)).collect();
        let message_text = rewrite_attachment_references(&text, |reference| {
            committed.get(reference).map(|a| (s(a, "id").to_string(), s(a, "name").to_string()))
        });
        let message = json!({
            "channelId": channel_id,
            "id": message_id,
            "sender": sender,
            "text": message_text,
            "attachments": attachments,
            "replyToMessageId": null,
            "createdAt": created_at,
        });
        let persisted = self.with(|store| {
            store.state.messages.push(message.clone());
            let ids: HashSet<&String> = draft_ids.iter().collect();
            store.state.drafts.retain(|d| !ids.contains(&s(d, "id").to_string()));
            store.changes.message_ids.add(&message_id);
            for id in &draft_ids {
                store.changes.draft_ids.add(id);
            }
            let command = format!("mailbox:channel-attachments:{message_id}");
            if let Err(error) = store.persist("channel.attachments-committed", Some(command), &[], false) {
                if let Some(position) = store.state.messages.iter().rposition(|m| *m == message) {
                    store.state.messages.remove(position);
                }
                for draft in &drafts {
                    if store.draft_index(s(draft, "id")).is_none() {
                        store.state.drafts.push(draft.clone());
                    }
                }
                return Err(error);
            }
            Ok(())
        });
        if let Err(error) = persisted {
            self.remove_paths(vec![self.files.transfer_root(&message_id)], io).await?;
            return Err(error);
        }
        Ok(CommittedChannelAttachments {
            text: message_text,
            attachments: attachments.iter().map(to_attachment_summary).collect(),
            message_id,
            drafts,
        })
    }

    /// `accept` of [`CommittedChannelAttachments`]: the used drafts' folders go (failures are ignored).
    pub async fn accept_channel_attachments(&self, committed: &CommittedChannelAttachments, io: Io) {
        let _ = self.remove_directories(paths_of(&committed.drafts), io).await;
    }

    /// `revert` of [`CommittedChannelAttachments`]: the message goes and its drafts come back.
    pub async fn revert_channel_attachments(&self, committed: &CommittedChannelAttachments, io: Io) -> AgentResult<()> {
        let message_id = committed.message_id.clone();
        self.with(|store| {
            let before = (store.state.messages.clone(), store.state.drafts.clone());
            store.state.messages.retain(|m| s(m, "id") != message_id);
            for draft in &committed.drafts {
                if !before.1.iter().any(|d| s(d, "id") == s(draft, "id")) {
                    store.state.drafts.push(draft.clone());
                }
            }
            store.changes.message_ids.add(&message_id);
            for draft in &committed.drafts {
                store.changes.draft_ids.add(s(draft, "id"));
            }
            let command = format!("mailbox:channel-attachments-reverted:{message_id}");
            if let Err(error) = store.persist("channel.attachments-reverted", Some(command), &[], false) {
                store.state.messages = before.0;
                store.state.drafts = before.1;
                return Err(error);
            }
            Ok(())
        })?;
        let _ = self.remove_paths(vec![self.files.transfer_root(&message_id)], io).await;
        Ok(())
    }

    /// `deleteTaskMessages(agentId, taskId)`.
    pub async fn delete_task_messages(&self, agent_id: &str, task_id: &str, io: Io) -> AgentResult<()> {
        let paths = self.with(|store| {
            if task_messages(store, agent_id, task_id)?.is_empty() {
                return Ok(None);
            }
            let files = store
                .state
                .messages
                .iter()
                .filter(|m| str_of(m, "taskId") == Some(task_id) && !teammate_answer(m, agent_id))
                .flat_map(message_files);
            Ok::<_, AgentError>(Some(live_paths(files)))
        })?;
        let Some(paths) = paths else { return Ok(()) };
        let managed = self.managed_paths(paths, io).await;
        self.with(|store| {
            let ids = task_messages(store, agent_id, task_id)?;
            let previous = store.state.clone();
            let files: Vec<Value> =
                store.state.messages.iter().filter(|m| ids.contains(s(m, "id"))).flat_map(message_files).cloned().collect();
            let deliveries: Vec<String> =
                store.state.deliveries.iter().filter(|d| ids.contains(s(d, "messageId"))).map(|d| s(d, "id").to_string()).collect();
            store.state.messages.retain(|m| !ids.contains(s(m, "id")));
            store.state.deliveries.retain(|d| !ids.contains(s(d, "messageId")));
            let reactions: Vec<Value> = store.state.reactions.iter().filter(|r| ids.contains(s(r, "messageId"))).cloned().collect();
            store.state.reactions.retain(|r| !ids.contains(s(r, "messageId")));
            store.forget_idempotency_keys_of(&ids);
            let ordered: Vec<String> = previous.messages.iter().map(|m| s(m, "id").to_string()).filter(|id| ids.contains(id)).collect();
            for id in &ordered {
                store.changes.message_ids.add(id);
            }
            for id in &deliveries {
                store.changes.delivery_ids.add(id);
            }
            for r in &reactions {
                store.changes.reaction_keys.add(&reaction_row_key(s(r, "agentId"), s(r, "messageId"), r.get("actor").unwrap_or(&Value::Null)));
            }
            let deletions = unused_managed(store, &live_paths(files.iter()), &managed);
            let command = format!("mailbox:thread-deleted:{task_id}:{}", random_uuid());
            if let Err(error) = store.persist("mailbox.thread-deleted", Some(command), &deletions, false) {
                store.replace_state(previous);
                return Err(error);
            }
            Ok::<(), AgentError>(())
        })?;
        self.drain_file_deletion_outbox(io).await
    }

    /// `deleteShownMessage(agentId, shownMessageId)`.
    pub async fn delete_shown_message(&self, agent_id: &str, shown_id: &str, io: Io) -> AgentResult<&'static str> {
        let prefix = format!("mailbox:message-deleted:{agent_id}:{shown_id}");
        self.delete_shown_messages(agent_id, &[shown_id.to_string()], Some(prefix), io).await
    }

    /// `deleteShownMessages(agentId, shownMessageIds, commandPrefix)`: `"busy"` or `"deleted"`.
    pub async fn delete_shown_messages(
        &self,
        agent_id: &str,
        shown_ids: &[String],
        command_prefix: Option<String>,
        io: Io,
    ) -> AgentResult<&'static str> {
        let prefix = command_prefix.unwrap_or_else(|| format!("mailbox:history-deleted:{agent_id}"));
        let shown: HashSet<String> = shown_ids.iter().cloned().collect();
        let paths = self.with(|store| {
            let (busy, _, last_of) = shown_messages(store, agent_id, &shown);
            if busy {
                return None;
            }
            let files = last_of.iter().filter_map(|id| store.message(id)).flat_map(message_files);
            Some(live_paths(files))
        });
        let Some(paths) = paths else { return Ok("busy") };
        let managed = self.managed_paths(paths, io).await;
        let deleted = self.with(|store| {
            let (busy, personal, last_of) = shown_messages(store, agent_id, &shown);
            if busy {
                return Ok("busy");
            }
            let removed_messages: HashSet<String> = last_of.iter().cloned().collect();
            let reactions: Vec<Value> = store
                .state
                .reactions
                .iter()
                .filter(|r| (s(r, "agentId") == agent_id && shown.contains(s(r, "messageId"))) || removed_messages.contains(s(r, "messageId")))
                .cloned()
                .collect();
            if personal.is_empty() && reactions.is_empty() {
                return Ok("deleted");
            }
            let previous = store.state.clone();
            let removed_deliveries: HashSet<&String> = personal.iter().collect();
            store.state.deliveries.retain(|d| !removed_deliveries.contains(&s(d, "id").to_string()));
            for id in &personal {
                store.changes.delivery_ids.add(id);
            }
            let mut deletions = Vec::new();
            if !removed_messages.is_empty() {
                let files: Vec<Value> =
                    last_of.iter().filter_map(|id| store.message(id)).flat_map(message_files).cloned().collect();
                store.state.messages.retain(|m| !removed_messages.contains(s(m, "id")));
                for id in &last_of {
                    store.changes.message_ids.add(id);
                }
                store.forget_idempotency_keys_of(&removed_messages);
                deletions = unused_managed(store, &live_paths(files.iter()), &managed);
            }
            store.state.reactions.retain(|r| !reactions.contains(r));
            for r in &reactions {
                store.changes.reaction_keys.add(&reaction_row_key(s(r, "agentId"), s(r, "messageId"), r.get("actor").unwrap_or(&Value::Null)));
            }
            let command = format!("{prefix}:{}", random_uuid());
            if let Err(error) = store.persist("mailbox.message-deleted", Some(command), &deletions, false) {
                store.replace_state(previous);
                return Err(error);
            }
            Ok("persisted")
        })?;
        if deleted != "persisted" {
            return Ok(deleted);
        }
        self.drain_file_deletion_outbox(io).await?;
        Ok("deleted")
    }

    /// `deleteChannelMessageCopy(channelId, messageId)`.
    pub async fn delete_channel_message_copy(&self, channel_id: &str, message_id: &str, io: Io) -> AgentResult<()> {
        let prefix = format!("mailbox:channel-message-deleted:{channel_id}:{message_id}");
        self.delete_channel_message_copies(channel_id, Some(&[message_id.to_string()]), Some(prefix), io).await
    }

    /// `deleteChannelMessageCopies(channelId, messageIds | "all", commandPrefix)` (`None` ids: `"all"`).
    pub async fn delete_channel_message_copies(
        &self,
        channel_id: &str,
        message_ids: Option<&[String]>,
        command_prefix: Option<String>,
        io: Io,
    ) -> AgentResult<()> {
        let prefix = command_prefix.unwrap_or_else(|| format!("mailbox:channel-history-deleted:{channel_id}"));
        let named: Option<HashSet<&str>> = message_ids.map(|ids| ids.iter().map(String::as_str).collect());
        let find = |store: &MailboxStore| -> Vec<String> {
            let delivered: HashSet<&str> = store.state.deliveries.iter().map(|d| s(d, "messageId")).collect();
            store
                .state
                .messages
                .iter()
                .filter(|m| {
                    str_of(m, "channelId") == Some(channel_id)
                        && named.as_ref().is_none_or(|named| named.contains(s(m, "id")))
                        && !delivered.contains(s(m, "id"))
                })
                .map(|m| s(m, "id").to_string())
                .collect()
        };
        let paths = self.with(|store| {
            let before = find(store);
            if before.is_empty() {
                return None;
            }
            let ids: HashSet<&String> = before.iter().collect();
            Some(live_paths(store.state.messages.iter().filter(|m| ids.contains(&s(m, "id").to_string())).flat_map(message_files)))
        });
        let Some(paths) = paths else { return Ok(()) };
        let managed = self.managed_paths(paths, io).await;
        let changed = self.with(|store| {
            let ids: HashSet<String> = find(store).into_iter().collect();
            if ids.is_empty() {
                return Ok(false);
            }
            let previous = store.state.clone();
            let files: Vec<Value> = store
                .state
                .messages
                .iter()
                .filter(|m| ids.contains(s(m, "id")) && str_of(m, "channelId") == Some(channel_id))
                .flat_map(message_files)
                .cloned()
                .collect();
            let ordered: Vec<String> = store.state.messages.iter().map(|m| s(m, "id").to_string()).filter(|id| ids.contains(id)).collect();
            store.state.messages.retain(|m| !(ids.contains(s(m, "id")) && str_of(m, "channelId") == Some(channel_id)));
            for id in dedupe(ordered) {
                store.changes.message_ids.add(&id);
            }
            let reactions: Vec<Value> = store.state.reactions.iter().filter(|r| ids.contains(s(r, "messageId"))).cloned().collect();
            store.state.reactions.retain(|r| !ids.contains(s(r, "messageId")));
            for r in &reactions {
                store.changes.reaction_keys.add(&reaction_row_key(s(r, "agentId"), s(r, "messageId"), r.get("actor").unwrap_or(&Value::Null)));
            }
            store.forget_idempotency_keys_of(&ids);
            let deletions = unused_managed(store, &live_paths(files.iter()), &managed);
            let command = format!("{prefix}:{}", random_uuid());
            if let Err(error) = store.persist("mailbox.channel-message-deleted", Some(command), &deletions, false) {
                store.replace_state(previous);
                return Err(error);
            }
            Ok(true)
        })?;
        if changed {
            self.drain_file_deletion_outbox(io).await?;
        }
        Ok(())
    }

    /// `deleteAgentData(agentId, channelThreadIds)`.
    pub async fn delete_agent_data(&self, agent_id: &str, channel_thread_ids: &[String], io: Io) -> AgentResult<()> {
        self.with(|store| store.delete_agent_data_now(agent_id, channel_thread_ids))?;
        self.drain_file_deletion_outbox(io).await
    }

    /// `deleteChannelData(channelId, threadIds)`.
    pub async fn delete_channel_data(&self, channel_id: &str, thread_ids: &[String], io: Io) -> AgentResult<()> {
        self.with(|store| store.delete_channel_data_now(channel_id, thread_ids))?;
        self.drain_file_deletion_outbox(io).await
    }

    /// `updateQueuedMessage(agentId, deliveryId, text, keepAttachmentIds, attachmentDraftIds, editId, sender)`.
    #[allow(clippy::too_many_arguments)]
    pub async fn update_queued_message(
        &self,
        agent_id: &str,
        delivery_id: &str,
        text: &str,
        keep_ids: &[String],
        draft_ids: &[String],
        edit_id: Option<&str>,
        sender: Option<Value>,
        io: Io,
    ) -> AgentResult<()> {
        self.with(|store| {
            store.assert_queue_not_updating(delivery_id)?;
            store.queue_updates.insert(delivery_id.to_string());
            Ok::<(), AgentError>(())
        })?;
        let result = self.update_queued_message_effect(agent_id, delivery_id, text, keep_ids, draft_ids, edit_id, sender, io).await;
        self.with(|store| store.queue_updates.remove(delivery_id));
        result
    }

    #[allow(clippy::too_many_arguments)]
    async fn update_queued_message_effect(
        &self,
        agent_id: &str,
        delivery_id: &str,
        text: &str,
        keep_ids: &[String],
        draft_ids: &[String],
        edit_id: Option<&str>,
        sender: Option<Value>,
        io: Io,
    ) -> AgentResult<()> {
        struct Checked {
            message_id: String,
            message_sender: Value,
            recipients: Vec<String>,
            drafts: Vec<Value>,
            old_paths: Vec<String>,
            normalized: String,
        }
        let checked = self.with(|store| {
            let Some(index) = store.agent_delivery_index(agent_id, delivery_id) else {
                return Err(AgentError::text("error.backend.queuedMessageNotFound"));
            };
            let delivery = &store.state.deliveries[index];
            if status(delivery) != "queued" {
                return Err(AgentError::text("error.backend.editQueuedOnly"));
            }
            if str_of(delivery, "editId") != edit_id {
                return Err(AgentError::text("error.backend.editedOnOtherDevice"));
            }
            let message = store.require_message(s(delivery, "messageId"), None)?;
            let keep: HashSet<&String> = keep_ids.iter().collect();
            if keep.len() != keep_ids.len() {
                return Err(AgentError::new("Duplicate attachments."));
            }
            let attachments = super::state::attachments_of(message);
            if keep_ids.iter().any(|id| !attachments.iter().any(|a| s(a, "id") == id)) {
                return Err(AgentError::text("error.backend.attachmentNotInMessage"));
            }
            if draft_ids.iter().collect::<HashSet<_>>().len() != draft_ids.len() {
                return Err(AgentError::new("Duplicate attachment drafts."));
            }
            let mut drafts = Vec::new();
            for id in draft_ids {
                let Some(i) = store.draft_index(id) else { return Err(draft_gone(id)) };
                let draft = &store.state.drafts[i];
                if truthy_str(draft, "ownerEditId").is_some_and(|owner| Some(owner) != edit_id) {
                    return Err(AgentError::text("error.backend.attachmentInOtherEdit"));
                }
                drafts.push(draft.clone());
            }
            if keep_ids.len() + drafts.len() > MAX_ATTACHMENTS {
                return Err(AgentError::new(text_with("error.backend.attachLimit", &[("limit", Param::Number(MAX_ATTACHMENTS as f64))])));
            }
            let normalized = js_trim(text).to_string();
            if normalized.is_empty() && keep_ids.is_empty() && drafts.is_empty() {
                return Err(AgentError::text("error.backend.messageEmpty"));
            }
            let message_id = s(message, "id").to_string();
            Ok(Checked {
                old_paths: attachments.iter().filter(|a| !keep.contains(&s(a, "id").to_string())).map(|a| s(a, "path").to_string()).collect(),
                recipients: store
                    .state
                    .deliveries
                    .iter()
                    .filter(|d| s(d, "messageId") == message_id)
                    .map(|d| s(d, "recipientAgentId").to_string())
                    .collect(),
                message_sender: message.get("sender").cloned().unwrap_or(Value::Null),
                message_id,
                drafts,
                normalized,
            })
        })?;
        let draft_paths = paths_of(&checked.drafts);
        let committed = if draft_paths.is_empty() {
            Ok(Vec::new())
        } else {
            let (files, sender_value, recipients, id, now) = (
                self.files.clone(),
                checked.message_sender.clone(),
                checked.recipients.clone(),
                checked.message_id.clone(),
                self.with(|store| store.now_iso()),
            );
            let transfer = format!("{id}-edit-{}", random_uuid());
            let paths = draft_paths.clone();
            io.run(move || files.commit_message_transfer(&transfer, &sender_value, &recipients, &id, &now, &paths)).await
        };
        // A failed copy leaves nothing to put back (TypeScript's undo then sets the same values again).
        let committed = committed?;
        let saved = self.with(|store| {
            let draft_set: HashSet<&String> = draft_ids.iter().collect();
            let message_index = store.state.messages.iter().position(|m| s(m, "id") == checked.message_id);
            let delivery_index = store.agent_delivery_index(agent_id, delivery_id);
            let previous_message = message_index.map(|i| store.state.messages[i].clone());
            let previous_outcomes = delivery_index.and_then(|i| store.state.deliveries[i].get("finishedEditOutcomes").cloned());
            let mut new_paths: Vec<String> = Vec::new();
            if let Some(i) = message_index {
                let message = &store.state.messages[i];
                let current = super::state::attachments_of(message).to_vec();
                let mut replacement: Vec<Value> =
                    keep_ids.iter().flat_map(|id| current.iter().filter(move |a| s(a, "id") == id).cloned()).collect();
                let kept_len = replacement.len();
                replacement.extend(committed.iter().cloned());
                let mut by_reference: HashMap<String, Value> = HashMap::new();
                for attachment in &replacement[..kept_len] {
                    by_reference.insert(s(attachment, "id").to_string(), attachment.clone());
                }
                for (draft, attachment) in checked.drafts.iter().zip(committed.iter()) {
                    by_reference.insert(s(draft, "id").to_string(), attachment.clone());
                }
                new_paths = replacement
                    .iter()
                    .filter(|a| !current.iter().any(|item| s(item, "id") == s(a, "id")))
                    .map(|a| s(a, "path").to_string())
                    .collect();
                let rewritten = rewrite_attachment_references(&checked.normalized, |reference| {
                    by_reference.get(reference).map(|a| (s(a, "id").to_string(), s(a, "name").to_string()))
                });
                let user = sender_kind(message) == "user";
                let message = &mut store.state.messages[i];
                set(message, "text", json!(rewritten));
                set(message, "attachments", Value::Array(replacement));
                if user {
                    match sender.clone().filter(|v| super::state::js_truthy(Some(v))) {
                        Some(member) => set(message, "senderMember", member),
                        None => delete(message, "senderMember"),
                    }
                }
            }
            if let (Some(edit), Some(i)) = (edit_id.filter(|e| !e.is_empty()), delivery_index) {
                let delivery = &mut store.state.deliveries[i];
                delete(delivery, "editId");
                let hash = queue_save_hash(text, keep_ids, draft_ids);
                record_finished_queue_edit(delivery, edit, json!({ "action": "save", "saveHash": hash }));
            }
            store.state.drafts.retain(|d| !draft_set.contains(&s(d, "id").to_string()));
            let mut released: Vec<String> = Vec::new();
            if let Some(edit) = edit_id.filter(|e| !e.is_empty()) {
                for draft in &mut store.state.drafts {
                    if str_of(draft, "ownerEditId") == Some(edit) {
                        delete(draft, "ownerEditId");
                        released.push(s(draft, "id").to_string());
                    }
                }
            }
            store.changes.message_ids.add(&checked.message_id);
            store.changes.delivery_ids.add(delivery_id);
            for id in draft_ids.iter().chain(released.iter()) {
                store.changes.draft_ids.add(id);
            }
            let command = format!("mailbox:message-updated:{delivery_id}:{}", random_uuid());
            match store.persist("message.updated", Some(command), &checked.old_paths, false) {
                Ok(()) => Ok(()),
                Err(error) => {
                    if let (Some(i), Some(previous)) = (message_index, previous_message) {
                        let message = &mut store.state.messages[i];
                        set(message, "text", previous.get("text").cloned().unwrap_or(Value::Null));
                        set(message, "attachments", previous.get("attachments").cloned().unwrap_or(Value::Null));
                        match previous.get("senderMember").filter(|v| super::state::js_truthy(Some(v))) {
                            Some(member) => set(message, "senderMember", member.clone()),
                            None => delete(message, "senderMember"),
                        }
                    }
                    if let Some(edit) = edit_id.filter(|e| !e.is_empty()) {
                        if let Some(i) = delivery_index {
                            let delivery = &mut store.state.deliveries[i];
                            set(delivery, "editId", json!(edit));
                            match previous_outcomes.filter(|v| super::state::js_truthy(Some(v))) {
                                Some(outcomes) => set(delivery, "finishedEditOutcomes", outcomes),
                                None => delete(delivery, "finishedEditOutcomes"),
                            }
                        }
                        for draft in &mut store.state.drafts {
                            if released.iter().any(|id| id == s(draft, "id")) {
                                set(draft, "ownerEditId", json!(edit));
                            }
                        }
                    }
                    for draft in &checked.drafts {
                        if store.draft_index(s(draft, "id")).is_none() {
                            store.state.drafts.push(draft.clone());
                        }
                    }
                    Err((error, new_paths))
                }
            }
        });
        if let Err((error, new_paths)) = saved {
            self.remove_directories(new_paths, io).await?;
            return Err(error);
        }
        self.remove_directories(draft_paths, io).await?;
        self.drain_file_deletion_outbox(io).await
    }

    /// `resolveAttachment(id)`: the checked file of a draft, a message file or a generated file.
    pub async fn resolve_attachment(&self, id: &str, io: Io) -> AgentResult<Option<ResolvedFile>> {
        enum Found {
            Draft(Value),
            Transfer(Value),
            Gone,
        }
        let found = self.with(|store| {
            if let Some(i) = store.draft_index(id) {
                return Found::Draft(store.state.drafts[i].clone());
            }
            for message in &store.state.messages {
                if let Some(attachment) = message_files(message).into_iter().find(|a| s(a, "id") == id) {
                    return if truthy(attachment, "deletedAt") { Found::Gone } else { Found::Transfer(attachment.clone()) };
                }
            }
            match store.state.generated_attachments.iter().find(|a| s(a, "id") == id) {
                Some(generated) if !truthy(generated, "deletedAt") => Found::Transfer(generated.clone()),
                _ => Found::Gone,
            }
        });
        let files = self.files.clone();
        Ok(match found {
            Found::Draft(draft) => io.run(move || files.resolve_draft(&draft)).await,
            Found::Transfer(attachment) => io.run(move || files.resolve_transfer(&attachment)).await,
            Found::Gone => None,
        })
    }

    /// `deleteStoredFile(fileId)`.
    pub async fn delete_stored_file(&self, file_id: &str, io: Io) -> AgentResult<()> {
        let paths = self.with(|store| store.undeleted_file_paths(file_id))?;
        let managed = self.managed_paths(dedupe(paths), io).await;
        self.with(|store| {
            let paths = store.undeleted_file_paths(file_id)?;
            let previous = store.state.clone();
            let deleted_at = store.now_iso();
            let mut changed_messages = Vec::new();
            for message in &mut store.state.messages {
                let mut touched = false;
                if let Some(Value::Array(attachments)) = message.get_mut("attachments") {
                    for attachment in attachments.iter_mut() {
                        if s(attachment, "id") == file_id && !truthy(attachment, "deletedAt") {
                            set(attachment, "deletedAt", json!(deleted_at));
                            touched = true;
                        }
                    }
                }
                if let Some(voice) = message.get_mut("voiceRecording").filter(|v| v.is_object())
                    && s(voice, "id") == file_id
                    && !truthy(voice, "deletedAt")
                {
                    set(voice, "deletedAt", json!(deleted_at));
                    touched = true;
                }
                if touched {
                    changed_messages.push(s(message, "id").to_string());
                }
            }
            let mut changed_generated = Vec::new();
            for attachment in &mut store.state.generated_attachments {
                if s(attachment, "id") == file_id && !truthy(attachment, "deletedAt") {
                    set(attachment, "deletedAt", json!(deleted_at));
                    changed_generated.push(s(attachment, "id").to_string());
                }
            }
            for id in &changed_messages {
                store.changes.message_ids.add(id);
            }
            for id in &changed_generated {
                store.changes.generated_attachment_ids.add(id);
            }
            let deletions = unused_managed(store, &dedupe(paths), &managed);
            let command = format!("mailbox:file-deleted:{}", random_uuid());
            if let Err(error) = store.persist("mailbox.file-deleted", Some(command), &deletions, false) {
                store.replace_state(previous);
                return Err(error);
            }
            Ok(())
        })?;
        self.drain_file_deletion_outbox(io).await
    }

    /// `verifyDeliveryAttachments(deliveryId)`: each file of the delivery's message is still the one that was sent.
    pub async fn verify_delivery_attachments(&self, delivery_id: &str, io: Io) -> AgentResult<()> {
        let attachments = self.with(|store| {
            let Some(delivery) = store.delivery(delivery_id) else {
                return Err(AgentError::new(format!("Unknown delivery: {delivery_id}")));
            };
            let message = store.require_message(s(delivery, "messageId"), None)?;
            Ok(super::state::attachments_of(message).to_vec())
        })?;
        for attachment in attachments {
            let files = self.files.clone();
            let probe = attachment.clone();
            if io.run(move || files.resolve_transfer(&probe)).await.is_none() {
                return Err(AgentError::new(text_with(
                    "error.backend.managedAttachmentChanged",
                    &[("name", Param::Text(s(&attachment, "name")))],
                )));
            }
        }
        Ok(())
    }

    /// `stageGeneratedAttachments({ sources, ownerAgentId, ownerThreadId })`.
    pub async fn stage_generated_attachments(
        &self,
        sources: Vec<GeneratedSource>,
        owner_agent_id: Option<String>,
        owner_thread_id: Option<Option<String>>,
        io: Io,
    ) -> AgentResult<Vec<Value>> {
        let files = self.files.clone();
        let attachments =
            io.run(move || files.stage_generated(sources, owner_agent_id.as_deref(), owner_thread_id.as_ref())).await?;
        self.with(|store| {
            for attachment in &attachments {
                store.stage(attachment.clone());
            }
        });
        Ok(attachments.iter().map(to_attachment_summary).collect())
    }

    /// `discardStagedGeneratedAttachments(attachmentIds)`.
    pub async fn discard_staged_generated_attachments(&self, attachment_ids: &[String], io: Io) -> AgentResult<()> {
        let removed = self.with(|store| {
            let removed: Vec<Value> = attachment_ids
                .iter()
                .filter_map(|id| store.staged_generated.iter().find(|a| s(a, "id") == id).cloned())
                .collect();
            if !removed.is_empty() {
                store.staged_generated.retain(|a| !attachment_ids.iter().any(|id| id == s(a, "id")));
            }
            removed
        });
        if removed.is_empty() {
            return Ok(());
        }
        let files = self.files.clone();
        io.run(move || files.discard_generated(&removed)).await;
        Ok(())
    }

    /// `storeGeneratedAttachment(input)`: a generated file kept in the state.
    pub async fn store_generated_attachment(&self, input: GeneratedInput, io: Io) -> AgentResult<Value> {
        let files = self.files.clone();
        let attachment = io.run(move || files.store_generated(&input)).await?;
        let persisted = self.with(|store| {
            store.state.generated_attachments.push(attachment.clone());
            store.changes.generated_attachment_ids.add(s(&attachment, "id"));
            let result = store.persist_event("attachment.generated");
            if result.is_err() {
                store.state.generated_attachments.retain(|a| s(a, "id") != s(&attachment, "id"));
            }
            result
        });
        if let Err(error) = persisted {
            self.remove_directories(vec![s(&attachment, "path").to_string()], io).await?;
            return Err(error);
        }
        Ok(to_attachment_summary(&attachment))
    }

    /// `stageGeneratedBytes(input)` and `stageGeneratedCopy(input)`: a generated file, staged.
    pub async fn stage_generated_file(&self, input: GeneratedInput, io: Io) -> AgentResult<Value> {
        let files = self.files.clone();
        let attachment = io.run(move || files.store_generated(&input)).await?;
        self.with(|store| store.stage(attachment.clone()));
        Ok(to_attachment_summary(&attachment))
    }

    /// `listExportAttachments()`: the files of an export archive.
    pub async fn list_export_attachments(&self, io: Io) -> Vec<Value> {
        let (messages, generated) = self.with(|store| {
            let messages: Vec<(String, usize, Vec<Value>)> = store
                .state
                .messages
                .iter()
                .enumerate()
                .map(|(index, m)| {
                    (s(m, "id").to_string(), index, message_files(m).into_iter().filter(|a| !truthy(a, "deletedAt")).cloned().collect())
                })
                .collect();
            let generated: Vec<Value> =
                store.state.generated_attachments.iter().filter(|a| !truthy(a, "deletedAt")).cloned().collect();
            (messages, generated)
        });
        let files: AttachmentFiles = self.files.clone();
        io.run(move || {
            let mut out = Vec::new();
            for (id, index, attachments) in &messages {
                for attachment in attachments {
                    out.extend(files.export_attachment(attachment, Some((id, *index))));
                }
            }
            for attachment in &generated {
                out.extend(files.export_attachment(attachment, None));
            }
            out
        })
        .await
    }
}

/// `#readStateEffect()`: the legacy `mailbox.json` (empty when it is missing or blank).
fn read_legacy_file(path: &Path) -> AgentResult<StoredState> {
    let contents = match std::fs::read(path) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(StoredState::default()),
        Err(error) => return Err(AgentError::new(crate::files::node_error(error, "open", Some(path), None).to_string())),
    };
    if crate::files::is_empty_stored_file(&contents) {
        return Ok(StoredState::default());
    }
    crate::files::parse_stored_json(path, &contents, |value| read_legacy_state(&value))
}

/// `DatabaseCore.backupLegacyFile(path)`: a private copy in `legacy-backup-v1/` (kept when one is there).
fn backup_legacy_file(path: &Path, backup_root: &Path) -> AgentResult<()> {
    if let Err(error) = std::fs::read(path) {
        if error.kind() == std::io::ErrorKind::NotFound {
            return Ok(());
        }
        return Err(crate::store::fsx::failure(error, "open", path));
    }
    crate::store::fsx::mkdir(backup_root)?;
    let target = backup_root.join(path.file_name().unwrap_or_default());
    if std::fs::symlink_metadata(&target).is_err() {
        crate::store::fsx::copy_file(path, &target)?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600))
            .map_err(|error| crate::store::fsx::failure(error, "chmod", &target))?;
    }
    Ok(())
}

