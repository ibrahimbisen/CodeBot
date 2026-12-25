//! `src/backend/agent/mailbox-sync.ts`: keeps the conversation snapshots in step with the mailbox (delivery state of a
//! message, mailbox copies of teammate messages, reactions, queue positions) and publishes the queue.
//!
//! Built against the [`MailboxSyncPorts`] trait: one method per TS call (`mailbox.*`, `database.*`, `conversation.*`,
//! `routines.*`, `hooks.*`), in the same order, so the replay (`tests/mailbox_sync.rs`, fixture `mailbox-sync.json`,
//! recorded from the real class with logging fakes) can compare the whole call log. Snapshots are JSON values. The TS
//! edits a live snapshot object in place: here `snapshot_to_update` and `snapshot` hand out a value, the sync edits it,
//! and `emit_conversation` / `publish_conversation` / `store_snapshot` take it back.
//!
//! `retryDeliveryReconciliation` is the body only: the caller defers it (the TS runs it in a microtask, in the scope).
use crate::conversation_order::sort_conversation_messages;
use crate::display_references::{DisplayOptions, display_message_references};
use crate::prompts::teammate_prompts;
use crate::redaction::Redactor;
use crate::snapshot_cache::content_signature;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

const OPEN_STATUSES: [&str; 3] = ["queued", "starting", "running"];

/// What `MailboxSync` asks of the rest of the runtime.
pub trait MailboxSyncPorts {
    // MailboxStore
    /// `mailbox.getDelivery(id)`: the delivery context `{ delivery, planContinuation?, resumeAfterUsageLimit?, ... }`.
    fn get_delivery(&mut self, id: &str) -> Option<Value>;
    /// `mailbox.conversationMessages(agentId, { fromCreatedAt? })`.
    fn conversation_messages(
        &mut self,
        agent_id: &str,
        from_created_at: Option<&str>,
    ) -> Vec<Value>;
    /// `mailbox.reactionsFor(agentId)`: an object message id -> reactions.
    fn reactions_for(&mut self, agent_id: &str) -> Value;
    /// `mailbox.outgoingRequestStatus(delivery, expectsReply)`.
    fn outgoing_request_status(&mut self, delivery: &Value, expects_reply: bool) -> String;
    /// `mailbox.queuedPositions()`: an object delivery id -> position.
    fn queued_positions(&mut self) -> Value;
    /// `mailbox.awaitedThreadRequests()`: `{ deliveryId, status, senderAgentId }`.
    fn awaited_thread_requests(&mut self) -> Vec<Value>;
    /// `mailbox.listQueue(agentId)`.
    fn list_queue(&mut self, agent_id: &str) -> Value;
    /// `mailbox.taskRoutineDeliveries(agentId)`.
    fn task_routine_deliveries(&mut self, agent_id: &str) -> Vec<Value>;
    /// `mailbox.senderAgentIdsForRecipient(agentId)`.
    fn sender_agent_ids_for_recipient(&mut self, agent_id: &str) -> Vec<String>;
    /// `mailbox.markRunning(deliveryId, turnId)`.
    fn mark_running(&mut self, delivery_id: &str, turn_id: &str) -> Result<(), String>;
    // CodeBotDatabase
    /// `database.deletedConversationMessageIds(threadId)`.
    fn deleted_conversation_message_ids(&mut self, thread_id: &str) -> Vec<String>;
    /// `database.readConversationPage(agentId, threadId, { type: "latest" }, 100)`.
    fn read_conversation_page(&mut self, agent_id: &str, thread_id: &str) -> Value;
    /// `database.changedConversationMessages(threadId, messages)`.
    fn changed_conversation_messages(&mut self, thread_id: &str, messages: &[Value]) -> Vec<Value>;
    /// `database.persistConversationChanges(input)`.
    fn persist_conversation_changes(&mut self, input: &Value);
    // ConversationRuntime
    /// `conversation.isExecutionThread(threadId)`.
    fn is_execution_thread(&mut self, thread_id: Option<&str>) -> bool;
    /// `conversation.snapshot(agentId)`.
    fn snapshot(&mut self, agent_id: &str) -> Option<Value>;
    /// Not a TS call: the TS edited the live snapshot in place, so the edited value goes back here.
    fn store_snapshot(&mut self, agent_id: &str, snapshot: Value);
    /// `conversation.snapshotToUpdate(agentId)`.
    fn snapshot_to_update(&mut self, agent_id: &str) -> Option<Value>;
    /// `conversation.emitConversation(snapshot)` with the edited snapshot.
    fn emit_conversation(&mut self, snapshot: &Value);
    /// `conversation.hasPublishedConversation(agentId)`.
    fn has_published_conversation(&mut self, agent_id: &str) -> bool;
    /// `conversation.publishConversation(snapshot, signature)`.
    fn publish_conversation(&mut self, snapshot: &Value, signature: &str);
    /// `conversation.snapshotWithTurn(agentId, turnId)` is not undefined.
    fn has_snapshot_with_turn(&mut self, agent_id: &str, turn_id: &str) -> bool;
    // RoutineScheduler
    /// `routines.reconcileDelivery(delivery)`: whether a routine changed.
    fn reconcile_delivery(&mut self, delivery: &Value) -> bool;
    /// `routines.stateChanged(agentId)`.
    fn state_changed(&mut self, agent_id: &str);
    // MailboxSyncHooks
    /// `hooks.emit(event)`.
    fn emit(&mut self, event: &Value);
    /// `hooks.emitError(code, error, agentId?)`.
    fn emit_error(&mut self, code: &str, error: &str, agent_id: Option<&str>);
    /// `hooks.queueHold(agentId)`.
    fn queue_hold(&mut self, agent_id: &str) -> Option<Value>;
    /// `hooks.threadRequestsChanged(agentId)`.
    fn thread_requests_changed(&mut self, agent_id: &str);
}

fn text<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

fn messages_mut(snapshot: &mut Value) -> &mut Vec<Value> {
    if !snapshot.get("messages").is_some_and(Value::is_array) {
        snapshot["messages"] = json!([]);
    }
    snapshot["messages"].as_array_mut().expect("messages array")
}

fn messages_of(snapshot: &Value) -> &[Value] {
    snapshot
        .get("messages")
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

/// `modelSwitchReason(message) !== null`.
fn is_model_switch(message: &Value) -> bool {
    text(message, "author") == Some("system")
        && text(message, "source") == Some("system")
        && text(message, "status") == Some("completed")
        && matches!(
            text(message, "itemType"),
            Some(
                "model-switch:usage-limit"
                    | "model-switch:usage-limit-ended"
                    | "model-switch:provider-error"
                    | "model-switch:provider-error-ended"
                    | "model-switch:model-removed"
                    | "model-switch:haiku-skipped"
            )
        )
}

/// `isMailboxMessageCopy(message, mailboxMessages)` (`conversation-snapshots.ts`).
pub fn is_mailbox_message_copy(
    redactor: &Redactor,
    message: &Value,
    mailbox_messages: &HashMap<String, &Value>,
) -> bool {
    if message.get("delivery").is_some_and(|d| !d.is_null()) {
        return false;
    }
    let exchange = message.get("exchange").filter(|e| e.is_object());
    if exchange.is_some_and(|e| text(e, "direction") == Some("incoming")) {
        return mailbox_messages
            .contains_key(text(exchange.expect("exchange"), "messageId").unwrap_or(""));
    }
    if text(message, "author") != Some("user") {
        return false;
    }
    let teammates = teammate_prompts(text(message, "text").unwrap_or(""));
    !teammates.is_empty()
        && teammates.iter().all(|teammate| {
            let Some(original) = mailbox_messages.get(text(teammate, "messageId").unwrap_or(""))
            else {
                return false;
            };
            is_teammate_prompt_of(redactor, teammate, original)
        })
}

fn is_teammate_prompt_of(redactor: &Redactor, teammate: &Value, message: &Value) -> bool {
    let attachments: Vec<(String, String)> = message
        .get("attachments")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|a| Some((text(a, "id")?.to_string(), text(a, "name")?.to_string())))
                .collect()
        })
        .unwrap_or_default();
    let shown = display_message_references(
        redactor,
        text(message, "text").unwrap_or(""),
        &attachments,
        &HashMap::new(),
        &DisplayOptions::default(),
    );
    message.get("senderAgentId") == teammate.get("senderAgentId")
        && crate::js_text::js_trim_end(&shown) == text(teammate, "text").unwrap_or("\u{0}")
}

/// The state of one `MailboxSync`: the awaited thread requests of the last `emitQueue`, per sender, in Map order.
#[derive(Default)]
pub struct MailboxSync {
    thread_requests: Vec<(String, String)>,
}

impl MailboxSync {
    pub fn new() -> Self {
        Self::default()
    }

    /// `syncDeliveryMessage(snapshot, deliveryId)`.
    pub fn sync_delivery_message(
        &self,
        ports: &mut dyn MailboxSyncPorts,
        snapshot: &mut Value,
        delivery_id: &str,
    ) {
        let context = ports.get_delivery(delivery_id);
        let found = messages_of(snapshot)
            .iter()
            .any(|m| text(m, "id") == Some(delivery_id));
        let (Some(context), true) = (context, found) else {
            return;
        };
        let first = |value: Option<&Value>, key: &str| {
            value
                .and_then(|v| v.get(key))
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .filter(|v| !v.is_null())
                .cloned()
        };
        let delivery = &context["delivery"];
        let turn_id = first(context.get("planContinuation"), "turnIds")
            .or_else(|| first(context.get("resumeAfterUsageLimit"), "previousTurnIds"))
            .unwrap_or_else(|| delivery.get("turnId").cloned().unwrap_or(Value::Null));
        let messages = messages_mut(snapshot);
        if let Some(message) = messages
            .iter_mut()
            .find(|m| text(m, "id") == Some(delivery_id))
        {
            if turn_id.is_null() {
                message.as_object_mut().map(|o| o.shift_remove("turnId"));
            } else {
                message["turnId"] = turn_id.clone();
            }
        }
        if !turn_id.is_null() && turn_id.as_str() != Some(delivery_id) {
            for note in messages.iter_mut() {
                if text(note, "turnId") == Some(delivery_id) && is_model_switch(note) {
                    note["turnId"] = turn_id.clone();
                }
            }
        }
        if let Some(message) = messages
            .iter_mut()
            .find(|m| text(m, "id") == Some(delivery_id))
        {
            message["delivery"] = delivery_summary(delivery);
        }
    }

    /// `syncMailboxMessages(snapshot, mailboxMessages?)`.
    pub fn sync_mailbox_messages(
        &self,
        ports: &mut dyn MailboxSyncPorts,
        redactor: &Redactor,
        snapshot: &mut Value,
        mailbox_messages: Option<Vec<Value>>,
    ) {
        let thread_id = text(snapshot, "threadId").map(str::to_string);
        if ports.is_execution_thread(thread_id.as_deref()) {
            return;
        }
        let agent_id = text(snapshot, "agentId").unwrap_or("").to_string();
        let copies = match mailbox_messages {
            Some(copies) => copies,
            None => {
                let from = messages_of(snapshot)
                    .first()
                    .and_then(|m| text(m, "createdAt"))
                    .map(str::to_string);
                ports.conversation_messages(&agent_id, from.as_deref())
            }
        };
        let deleted: HashSet<String> = match thread_id.as_deref().filter(|t| !t.is_empty()) {
            Some(thread) => ports
                .deleted_conversation_message_ids(thread)
                .into_iter()
                .collect(),
            None => HashSet::new(),
        };
        let incoming: Vec<&Value> = copies
            .iter()
            .filter(|m| deleted.is_empty() || !deleted.contains(text(m, "id").unwrap_or("")))
            .collect();
        let mut incoming_messages: HashMap<String, &Value> = HashMap::new();
        for message in &copies {
            if let Some(exchange) = message
                .get("exchange")
                .filter(|e| text(e, "direction") == Some("incoming"))
            {
                incoming_messages.insert(
                    text(exchange, "messageId").unwrap_or("").to_string(),
                    message,
                );
            }
        }
        let messages = messages_mut(snapshot);
        for index in (0..messages.len()).rev() {
            if is_mailbox_message_copy(redactor, &messages[index], &incoming_messages) {
                messages.remove(index);
            }
        }
        let mut indexes: HashMap<String, usize> = HashMap::new();
        for (index, message) in messages.iter().enumerate() {
            indexes.insert(text(message, "id").unwrap_or("").to_string(), index);
        }
        for mailbox_message in incoming {
            let id = text(mailbox_message, "id").unwrap_or("").to_string();
            match indexes.get(&id) {
                Some(&index) => messages[index] = mailbox_message.clone(),
                None => {
                    indexes.insert(id, messages.len());
                    messages.push(mailbox_message.clone());
                }
            }
        }
        let read: HashSet<&str> = copies.iter().map(|m| text(m, "id").unwrap_or("")).collect();
        for message in messages.iter_mut() {
            if !read.contains(text(message, "id").unwrap_or("")) {
                refresh_open_request(ports, message);
                refresh_open_delivery(ports, message);
            }
        }
        let reactions = ports.reactions_for(&agent_id);
        for message in messages.iter_mut() {
            let list = reactions
                .get(text(message, "id").unwrap_or(""))
                .filter(|v| !v.is_null())
                .cloned()
                .unwrap_or_else(|| json!([]));
            let user = list
                .as_array()
                .and_then(|l| {
                    l.iter()
                        .find(|r| r.get("actor").and_then(|a| text(a, "kind")) == Some("user"))
                })
                .and_then(|r| r.get("emoji"))
                .filter(|e| !e.is_null())
                .cloned();
            message["reactions"] = list;
            message["reaction"] = user.unwrap_or(Value::Null);
        }
        let sorted = sort_conversation_messages(messages);
        *messages = sorted;
    }

    fn emit_thread_requests(&mut self, ports: &mut dyn MailboxSyncPorts) {
        let mut requests: Vec<(String, String)> = Vec::new();
        for request in ports.awaited_thread_requests() {
            let key = format!(
                "{}:{};",
                text(&request, "deliveryId").unwrap_or(""),
                text(&request, "status").unwrap_or("")
            );
            let sender = text(&request, "senderAgentId").unwrap_or("").to_string();
            match requests.iter_mut().find(|(s, _)| *s == sender) {
                Some(entry) => entry.1.push_str(&key),
                None => requests.push((sender, key)),
            }
        }
        let before = std::mem::replace(&mut self.thread_requests, requests);
        let mut agents: Vec<&str> = Vec::new();
        for (agent, _) in before.iter().chain(self.thread_requests.iter()) {
            if !agents.contains(&agent.as_str()) {
                agents.push(agent);
            }
        }
        let find = |list: &[(String, String)], agent: &str| {
            list.iter()
                .find(|(a, _)| a == agent)
                .map(|(_, k)| k.clone())
        };
        let changed: Vec<String> = agents
            .into_iter()
            .filter(|agent| find(&before, agent) != find(&self.thread_requests, agent))
            .map(str::to_string)
            .collect();
        for agent in changed {
            ports.thread_requests_changed(&agent);
        }
    }

    /// `refreshQueuePositions(messages)`.
    pub fn refresh_queue_positions(
        &self,
        ports: &mut dyn MailboxSyncPorts,
        messages: &mut [Value],
    ) {
        let queued = |d: Option<&Value>| d.is_some_and(|d| text(d, "status") == Some("queued"));
        let any = messages.iter().any(|m| {
            queued(m.get("delivery"))
                || m.get("exchange")
                    .and_then(|e| e.get("deliveries"))
                    .and_then(Value::as_array)
                    .is_some_and(|l| l.iter().any(|d| queued(Some(d))))
        });
        if !any {
            return;
        }
        let positions = ports.queued_positions();
        let update = |delivery: &mut Value| {
            if let Some(found) = positions
                .get(text(delivery, "id").unwrap_or(""))
                .filter(|v| !v.is_null())
            {
                delivery["position"] = found.clone();
            }
        };
        for message in messages.iter_mut() {
            if let Some(delivery) = message.get_mut("delivery").filter(|d| d.is_object())
                && text(delivery, "status") == Some("queued") {
                    update(delivery);
                }
            if let Some(list) = message
                .get_mut("exchange")
                .and_then(|e| e.get_mut("deliveries"))
                .and_then(Value::as_array_mut)
            {
                for delivery in list.iter_mut() {
                    if text(delivery, "status") == Some("queued") {
                        update(delivery);
                    }
                }
            }
        }
    }

    /// `reconcilePersistedMailboxMessages(agent)`; `agent` is `{ id, threadId }`.
    pub fn reconcile_persisted_mailbox_messages(
        &self,
        ports: &mut dyn MailboxSyncPorts,
        redactor: &Redactor,
        agent_id: &str,
        thread_id: Option<&str>,
    ) {
        let Some(thread_id) = thread_id.filter(|t| !t.is_empty()) else {
            return;
        };
        let page = ports.read_conversation_page(agent_id, thread_id);
        let mut persisted = json!({
            "agentId": page["agentId"], "threadId": page["threadId"], "activeTurnId": page["activeTurnId"], "revision": page["revision"], "messages": page["messages"],
        });
        let mut previous_ids: Vec<String> = Vec::new();
        for message in messages_of(&persisted) {
            let id = text(message, "id").unwrap_or("").to_string();
            if !previous_ids.contains(&id) {
                previous_ids.push(id);
            }
        }
        let previous_signature = content_signature(&persisted);
        let oldest = messages_of(&persisted)
            .first()
            .and_then(|m| text(m, "createdAt"))
            .map(str::to_string);
        let copies = ports.conversation_messages(agent_id, oldest.as_deref());
        self.sync_mailbox_messages(ports, redactor, &mut persisted, Some(copies));
        if content_signature(&persisted) != previous_signature {
            let changed = ports.changed_conversation_messages(thread_id, messages_of(&persisted));
            let removed: Vec<&String> = previous_ids
                .iter()
                .filter(|id| {
                    !messages_of(&persisted)
                        .iter()
                        .any(|m| text(m, "id") == Some(id.as_str()))
                })
                .collect();
            if !changed.is_empty() || !removed.is_empty() {
                ports.persist_conversation_changes(&json!({
                    "agentId": agent_id, "threadId": thread_id, "activeTurnId": persisted["activeTurnId"],
                    "changedMessages": changed, "removedMessageIds": removed,
                    "eventType": "conversation.mailbox-reconciled", "detail": { "messageCount": changed.len() },
                }));
            }
            if let Some(mut live) = ports.snapshot(agent_id) {
                let live_oldest = messages_of(&live)
                    .first()
                    .and_then(|m| text(m, "createdAt"))
                    .map(str::to_string);
                let copies = ports.conversation_messages(agent_id, live_oldest.as_deref());
                self.sync_mailbox_messages(ports, redactor, &mut live, Some(copies));
                ports.store_snapshot(agent_id, live);
            }
        }
    }

    /// `queueSnapshot(agentId)`.
    pub fn queue_snapshot(&self, ports: &mut dyn MailboxSyncPorts, agent_id: &str) -> Value {
        let queue = ports.list_queue(agent_id);
        self.with_hold(ports, queue)
    }

    /// `withHold(queue)`.
    pub fn with_hold(&self, ports: &mut dyn MailboxSyncPorts, mut queue: Value) -> Value {
        let any_queued = queue
            .get("deliveries")
            .and_then(Value::as_array)
            .is_some_and(|l| l.iter().any(|d| text(d, "status") == Some("queued")));
        if !any_queued {
            return queue;
        }
        let agent_id = text(&queue, "agentId").unwrap_or("").to_string();
        match ports.queue_hold(&agent_id).filter(|h| !h.is_null()) {
            Some(hold) => {
                if let Some(object) = queue.as_object_mut() {
                    object.insert("hold".into(), hold);
                }
                queue
            }
            None => queue,
        }
    }

    /// `emitQueue(agentId)`.
    pub fn emit_queue(
        &mut self,
        ports: &mut dyn MailboxSyncPorts,
        redactor: &Redactor,
        agent_id: &str,
    ) {
        let queue = self.queue_snapshot(ports, agent_id);
        let mut routines_changed = false;
        let mut deliveries: Vec<Value> = queue
            .get("deliveries")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        deliveries.extend(ports.task_routine_deliveries(agent_id));
        for delivery in &deliveries {
            if ports.reconcile_delivery(delivery) {
                routines_changed = true;
            }
        }
        ports.emit(&json!({ "type": "queue-changed", "snapshot": queue }));
        if routines_changed {
            ports.state_changed(agent_id);
        }
        self.emit_thread_requests(ports);
        let mut affected: Vec<String> = vec![agent_id.to_string()];
        for sender in ports.sender_agent_ids_for_recipient(agent_id) {
            if !affected.contains(&sender) {
                affected.push(sender);
            }
        }
        for affected_id in affected {
            let Some(mut snapshot) = ports.snapshot_to_update(&affected_id) else {
                continue;
            };
            let previous = content_signature(&snapshot);
            self.sync_mailbox_messages(ports, redactor, &mut snapshot, None);
            let signature = content_signature(&snapshot);
            if signature != previous {
                ports.emit_conversation(&snapshot);
            } else if !ports.has_published_conversation(&affected_id) {
                ports.publish_conversation(&snapshot, &signature);
            }
        }
    }

    /// The body of `retryDeliveryReconciliation(agentId, turnId?, deliveryIds)`; the caller defers it.
    pub fn retry_delivery_reconciliation(
        &mut self,
        ports: &mut dyn MailboxSyncPorts,
        redactor: &Redactor,
        agent_id: &str,
        turn_id: Option<&str>,
        delivery_ids: &[String],
    ) {
        let marked: Result<(), String> = (|| {
            if let Some(turn_id) = turn_id.filter(|t| !t.is_empty())
                && ports.has_snapshot_with_turn(agent_id, turn_id) {
                    let mut accepted: Vec<&String> = Vec::new();
                    for id in delivery_ids {
                        if !accepted.contains(&id) {
                            accepted.push(id);
                        }
                    }
                    for delivery_id in accepted {
                        let current = ports
                            .get_delivery(delivery_id)
                            .and_then(|c| c.get("delivery").cloned());
                        let skip = current.as_ref().is_none_or(|c| {
                            text(c, "recipientAgentId") != Some(agent_id)
                                || text(c, "status") != Some("starting")
                                || c.get("turnId") != Some(&Value::Null)
                        });
                        if skip {
                            continue;
                        }
                        ports.mark_running(delivery_id, turn_id)?;
                    }
                }
            Ok(())
        })();
        match marked {
            Ok(()) => {
                self.emit_queue(ports, redactor, agent_id);
                if let Some(snapshot) = ports.snapshot_to_update(agent_id) {
                    ports.emit_conversation(&snapshot);
                }
            }
            Err(failure) => {
                ports.emit_error("delivery_reconciliation_pending", &failure, Some(agent_id))
            }
        }
    }
}

fn delivery_summary(delivery: &Value) -> Value {
    json!({ "id": delivery["id"], "status": delivery["status"], "position": delivery["position"] })
}

/// The mailbox lists only the newest finished messages: an older one that the chat still shows as open gets its present
/// state.
fn refresh_open_delivery(ports: &mut dyn MailboxSyncPorts, message: &mut Value) {
    let shown = message.get("delivery").filter(|d| OPEN_STATUSES.contains(&text(d, "status").unwrap_or("")));
    let Some(context) = shown.and_then(|d| text(d, "id")).and_then(|id| ports.get_delivery(id)) else { return };
    message["delivery"] = delivery_summary(&context["delivery"]);
}

fn refresh_open_request(ports: &mut dyn MailboxSyncPorts, message: &mut Value) {
    let Some(exchange) = message
        .get("exchange")
        .filter(|e| text(e, "direction") == Some("outgoing"))
        .cloned()
    else {
        return;
    };
    let deliveries = exchange
        .get("deliveries")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if !deliveries
        .iter()
        .any(|d| OPEN_STATUSES.contains(&text(d, "status").unwrap_or("")))
    {
        return;
    }
    let expects_reply = exchange.get("expectsReply") != Some(&Value::Bool(false));
    let mut refreshed: Vec<Value> = Vec::new();
    for delivery in deliveries {
        let current = ports
            .get_delivery(text(&delivery, "id").unwrap_or(""))
            .and_then(|c| c.get("delivery").cloned());
        let Some(current) = current else {
            refreshed.push(delivery);
            continue;
        };
        let status = ports.outgoing_request_status(&current, expects_reply);
        let mut copy: Map<String, Value> = delivery.as_object().cloned().unwrap_or_default();
        copy.insert("status".into(), json!(status));
        for key in ["position", "error"] {
            match current.get(key) {
                Some(value) => {
                    copy.insert(key.into(), value.clone());
                }
                None => {
                    copy.shift_remove(key);
                }
            }
        }
        refreshed.push(Value::Object(copy));
    }
    let mut next = exchange.as_object().cloned().unwrap_or_default();
    next.insert("deliveries".into(), Value::Array(refreshed));
    message["exchange"] = Value::Object(next);
}
