//! The read side of `MailboxStore`: lanes, tasks, teammates, the drain's next delivery, the conversation items, the
//! turn lookups and the stored files. Each method gives what its TypeScript namesake gives (the same order, the same
//! keys in the same order); a record that TypeScript throws for (a delivery whose message is missing) is an error.
use super::names::to_attachment_summary;
use super::state::{
    compare_queue_order, held_task_id, is_active, is_answer, is_chat_message_from_person, js_keys, js_truthy,
    message_files, no_reply, plan_turn_ids, previous_turn_ids, reply_to, s, sender_agent, sender_kind, status, str_of,
    strings_of, truthy, truthy_str, waits_for_plan,
};
use super::store::{
    AUTO_RESULT_KEY_PREFIX, FAILED_REQUEST_KEY_PREFIX, MAILBOX_CONVERSATION_MESSAGE_LIMIT, MESSAGING_LANE, MailboxStore,
    Msgs, Positions, channel_lane, lane_channel_id, summaries,
};
use crate::error::AgentResult;
use codebot_runtime::js_text::utf16_head;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

const WELCOME_PENDING: [&str; 3] = ["queued", "starting", "running"];
const AGENT_EXCHANGE_ITEM_TYPE: &str = "agent-exchange";
const AGENT_WELCOME_ITEM_TYPE: &str = "agent_welcome";
const AGENT_RUNTIME_TEXT_LIMIT: usize = 240;
const AGENT_RUNTIME_WORKING_ITEMS_LIMIT: usize = 3;
const AGENT_RUNTIME_ATTENTION_LIMIT: usize = 4;
const MAX_RUNS: u32 = 16;

/// `#requestHolders()`: `<agentId>:<requestId>` -> the tasks that hold the request (in insertion order).
pub type Holders = HashMap<String, Vec<String>>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Chat {
    Lane(Option<String>),
    AnyChannel,
}

/// A request that a task waits for (`awaitedThreadRequests`).
#[derive(Debug, Clone, PartialEq)]
pub struct AwaitedRequest {
    pub delivery_id: String,
    pub sender_agent_id: String,
    pub task_id: String,
    pub message_id: String,
    pub recipient_agent_id: String,
    pub status: String,
}

impl AwaitedRequest {
    pub fn to_value(&self) -> Value {
        json!({
            "deliveryId": self.delivery_id,
            "senderAgentId": self.sender_agent_id,
            "taskId": self.task_id,
            "messageId": self.message_id,
            "recipientAgentId": self.recipient_agent_id,
            "status": self.status,
        })
    }
}

/// An unfinished task delivery (`unfinishedTaskDeliveries`).
#[derive(Debug, Clone, PartialEq)]
pub struct TaskDelivery {
    pub agent_id: String,
    pub delivery_id: String,
    pub task_id: String,
    pub queued: bool,
}

/// One open delivery for the access end: who asked for it and where it goes.
#[derive(Debug, Clone, PartialEq)]
pub struct EndDelivery {
    pub id: String,
    pub agent_id: String,
    pub queued: bool,
    pub turn_id: Option<String>,
    /// The thread (task) of the delivery; `None` is the main chat.
    pub task_id: Option<String>,
    /// The members who asked for it. Empty: nobody who can lose access (the owner, a routine, a delivery with no sender).
    pub people: Vec<String>,
}

/// One chat that has a stored file: the main chat (no task, no thread), a task, or the thread that made a generated file.
#[derive(Debug, Clone, PartialEq)]
pub struct FileChat {
    pub agent_id: String,
    pub task_id: Option<String>,
    pub thread_id: Option<String>,
}

/// `TaskWork`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TaskWork {
    /// `{ deliveryId, text, createdAt }`.
    pub queued_messages: Vec<Value>,
    pub queue: Vec<Value>,
    pub active: bool,
}

/// `delivery.turnId === null`.
fn turn_is_null(delivery: &Value) -> bool {
    delivery.get("turnId") == Some(&Value::Null)
}

/// JavaScript's `<` of two strings (UTF-16 units).
fn js_less(left: &str, right: &str) -> bool {
    left.encode_utf16().lt(right.encode_utf16())
}

/// `runIdOrigins(id)` (`message-run-ids.ts`).
pub fn run_id_origins(id: &str) -> Vec<String> {
    let units: Vec<u16> = id.encode_utf16().collect();
    let tail = &units[units.len().saturating_sub(8)..];
    let hex = tail.len() == 8 && tail.iter().all(|u| (*u as u8 as u16 == *u) && (*u as u8).is_ascii_hexdigit());
    if !hex {
        return vec![id.to_string()];
    }
    let split = id.len() - 8;
    let (head, tail) = id.split_at(split);
    let value = u32::from_str_radix(tail, 16).unwrap_or(0);
    let mut origins = vec![id.to_string()];
    for run in 1..=MAX_RUNS {
        origins.push(format!("{head}{:08x}", value ^ run));
    }
    origins
}

impl MailboxStore {
    // ---------- message lookups ----------

    /// `messagingOrigin(deliveryId)`.
    pub fn messaging_origin(&self, delivery_id: &str) -> Option<Value> {
        let delivery = self.delivery(delivery_id)?;
        let message = self.message(s(delivery, "messageId"))?;
        message.get("messaging").filter(|v| js_truthy(Some(v))).cloned()
    }

    /// `answerReturn(requestIds, recipients)`.
    pub fn answer_return(&self, request_ids: &[String], recipients: &[String]) -> Option<Value> {
        if recipients.len() != 1 {
            return None;
        }
        let origins: Vec<Option<&Value>> = request_ids
            .iter()
            .map(|request_id| {
                let request = self.message(request_id)?;
                (sender_agent(request) == Some(recipients[0].as_str()))
                    .then(|| request.get("messagingReturn"))
                    .flatten()
            })
            .collect();
        let origin = origins.first().copied().flatten().filter(|v| js_truthy(Some(v)))?;
        let same = |candidate: &Option<&Value>| {
            candidate.is_some_and(|c| {
                c.get("linkId") == origin.get("linkId") && c.get("platformMessageId") == origin.get("platformMessageId")
            })
        };
        if origins.iter().any(|candidate| !same(candidate)) {
            return None;
        }
        Some(origin.clone())
    }

    /// `answerTaskId(senderAgentId, replyToMessageId, recipientAgentIds)`.
    pub fn answer_task_id(&self, sender_agent_id: &str, reply_to_message_id: &str, recipients: &[String]) -> Option<String> {
        if recipients.len() != 1 {
            return None;
        }
        let request = self.message(reply_to_message_id)?;
        let sender_task = truthy_str(request, "senderTaskId")?;
        if sender_agent(request) != Some(recipients[0].as_str()) {
            return None;
        }
        let received = self
            .state
            .deliveries
            .iter()
            .any(|d| s(d, "messageId") == s(request, "id") && s(d, "recipientAgentId") == sender_agent_id);
        received.then(|| sender_task.to_string())
    }

    /// `sideThreadWaitsFor(agentId, messageId)`.
    pub fn side_thread_waits_for(&self, agent_id: &str, message_id: &str) -> bool {
        let Some(message) = self.message(message_id) else { return false };
        let (Some(task), Some(sender)) = (truthy_str(message, "senderTaskId"), sender_agent(message)) else { return false };
        self.state.messages.iter().any(|request| {
            str_of(request, "senderTaskId") == Some(task)
                && sender_agent(request) == Some(sender)
                && !no_reply(request)
                && self
                    .state
                    .deliveries
                    .iter()
                    .any(|d| s(d, "messageId") == s(request, "id") && s(d, "recipientAgentId") == agent_id)
                && !self.state.messages.iter().any(|answer| {
                    is_answer(answer) && sender_agent(answer) == Some(agent_id) && reply_to(answer) == Some(s(request, "id"))
                })
        })
    }

    /// `pendingMessagingReturns(linkId)`.
    pub fn pending_messaging_returns(&self, link_id: &str) -> usize {
        let ids: HashSet<&str> = self
            .state
            .messages
            .iter()
            .filter(|m| m.get("messagingReturn").and_then(|r| r.get("linkId")).and_then(Value::as_str) == Some(link_id))
            .map(|m| s(m, "id"))
            .collect();
        self.state.deliveries.iter().filter(|d| ids.contains(s(d, "messageId")) && is_active(d)).count()
    }

    /// `unresolvedMessagingDeliveries(linkId)`.
    pub fn unresolved_messaging_deliveries(&self, link_id: &str) -> AgentResult<Vec<Value>> {
        let ids: HashSet<&str> = self
            .state
            .messages
            .iter()
            .filter(|m| m.get("messaging").and_then(|r| r.get("linkId")).and_then(Value::as_str) == Some(link_id))
            .map(|m| s(m, "id"))
            .collect();
        let mut deliveries: Vec<&Value> =
            self.state.deliveries.iter().filter(|d| ids.contains(s(d, "messageId")) && is_active(d)).collect();
        deliveries.sort_by(|a, b| compare_queue_order(a, b));
        self.contexts(&deliveries)
    }

    // ---------- queues ----------

    /// `#executionMessageIds()`: the messages of channels, messaging, tasks and welcomes.
    fn execution_message_ids(&self) -> HashSet<&str> {
        self.state
            .messages
            .iter()
            .filter(|m| truthy(m, "channelId") || truthy(m, "messaging") || truthy(m, "taskId") || truthy(m, "welcome"))
            .map(|m| s(m, "id"))
            .collect()
    }

    /// `listQueue(agentId)`: a `QueueSnapshot`.
    pub fn list_queue(&self, agent_id: &str) -> AgentResult<Value> {
        let execution = self.execution_message_ids();
        let positions = self.queued_positions();
        let msgs = self.msgs();
        let welcome = self.state.deliveries.iter().any(|d| {
            s(d, "recipientAgentId") == agent_id
                && WELCOME_PENDING.contains(&status(d))
                && msgs.get(s(d, "messageId")).is_some_and(|m| m.get("welcome") == Some(&Value::Bool(true)))
        });
        let mut deliveries: Vec<&Value> = self
            .state
            .deliveries
            .iter()
            .filter(|d| s(d, "recipientAgentId") == agent_id && !execution.contains(s(d, "messageId")))
            .collect();
        deliveries.sort_by(|a, b| compare_queue_order(a, b));
        let mut items = Vec::new();
        for delivery in deliveries {
            let message = self.require_message(s(delivery, "messageId"), Some(&msgs))?;
            items.push(self.public_delivery(delivery, Some(&positions), message));
        }
        let mut snapshot = Map::new();
        snapshot.insert("agentId".into(), json!(agent_id));
        if welcome {
            snapshot.insert("welcome".into(), json!(true));
        }
        snapshot.insert("deliveries".into(), Value::Array(items));
        Ok(Value::Object(snapshot))
    }

    /// `listActiveQueues(agentIds, failedTurns)` (`failedTurns`: agent id -> its failed turn).
    pub fn list_active_queues(&self, agent_ids: &[String], failed_turns: &HashMap<String, String>) -> AgentResult<Vec<Value>> {
        let mut targets: Vec<&str> = Vec::new();
        for id in agent_ids {
            if !targets.contains(&id.as_str()) {
                targets.push(id);
            }
        }
        let execution = self.execution_message_ids();
        let msgs = self.msgs();
        let mut welcomes: HashSet<&str> = HashSet::new();
        let mut open: Vec<(&str, Vec<&Value>)> = Vec::new();
        for delivery in &self.state.deliveries {
            let agent_id = s(delivery, "recipientAgentId");
            if !targets.contains(&agent_id) {
                continue;
            }
            if WELCOME_PENDING.contains(&status(delivery))
                && msgs.get(s(delivery, "messageId")).is_some_and(|m| m.get("welcome") == Some(&Value::Bool(true)))
            {
                welcomes.insert(agent_id);
            }
            if execution.contains(s(delivery, "messageId")) {
                continue;
            }
            let failed = status(delivery) == "failed" && same_failed_turn(delivery, failed_turns.get(agent_id));
            if !is_active(delivery) && !failed {
                continue;
            }
            match open.iter_mut().find(|(id, _)| *id == agent_id) {
                Some((_, list)) => list.push(delivery),
                None => open.push((agent_id, vec![delivery])),
            }
        }
        let positions = if open.is_empty() { Positions::new() } else { self.queued_positions() };
        let mut snapshots = Vec::new();
        for agent_id in targets {
            let mut list = open.iter().find(|(id, _)| *id == agent_id).map(|(_, list)| list.clone()).unwrap_or_default();
            list.sort_by(|a, b| compare_queue_order(a, b));
            let mut items = Vec::new();
            for delivery in list {
                let message = self.require_message(s(delivery, "messageId"), Some(&msgs))?;
                items.push(self.public_delivery(delivery, Some(&positions), message));
            }
            let mut snapshot = Map::new();
            snapshot.insert("agentId".into(), json!(agent_id));
            if welcomes.contains(agent_id) {
                snapshot.insert("welcome".into(), json!(true));
            }
            snapshot.insert("deliveries".into(), Value::Array(items));
            snapshots.push(Value::Object(snapshot));
        }
        Ok(snapshots)
    }

    /// `queuedExecutionDeliveryIds(agentId)`.
    pub fn queued_execution_delivery_ids(&self, agent_id: &str) -> Vec<String> {
        let execution = self.execution_message_ids();
        let mut deliveries: Vec<&Value> = self
            .state
            .deliveries
            .iter()
            .filter(|d| {
                s(d, "recipientAgentId") == agent_id
                    && status(d) == "queued"
                    && !waits_for_plan(d)
                    && execution.contains(s(d, "messageId"))
            })
            .collect();
        deliveries.sort_by(|a, b| compare_queue_order(a, b));
        deliveries.iter().map(|d| s(d, "id").to_string()).collect()
    }

    /// `taskRoutineDeliveries(agentId)`.
    pub fn task_routine_deliveries(&self, agent_id: &str) -> AgentResult<Vec<Value>> {
        let msgs = self.msgs();
        let deliveries: Vec<&Value> = self
            .state
            .deliveries
            .iter()
            .filter(|d| {
                s(d, "recipientAgentId") == agent_id
                    && msgs.get(s(d, "messageId")).is_some_and(|m| truthy(m, "taskId") && sender_kind(m) == "routine")
            })
            .collect();
        if deliveries.is_empty() {
            return Ok(Vec::new());
        }
        let positions = self.queued_positions();
        deliveries
            .into_iter()
            .map(|d| Ok(self.public_delivery(d, Some(&positions), self.require_message(s(d, "messageId"), Some(&msgs))?)))
            .collect()
    }

    /// `awaitedThreadRequests()`.
    pub fn awaited_thread_requests(&self) -> Vec<AwaitedRequest> {
        let mut msgs: Option<Msgs<'_>> = None;
        let mut answered: Option<HashSet<String>> = None;
        let mut holders: Option<Holders> = None;
        let mut result = Vec::new();
        for delivery in &self.state.deliveries {
            let completed = status(delivery) == "completed";
            let current = if completed {
                "running"
            } else if WELCOME_PENDING.contains(&status(delivery)) {
                status(delivery)
            } else {
                continue;
            };
            let msgs = msgs.get_or_insert_with(|| self.msgs());
            let Some(message) = msgs.get(s(delivery, "messageId")).copied() else { continue };
            let (Some(task), Some(sender)) = (truthy_str(message, "senderTaskId"), sender_agent(message)) else { continue };
            if no_reply(message) {
                continue;
            }
            let answered = answered.get_or_insert_with(|| self.answered_keys());
            let recipient = s(delivery, "recipientAgentId");
            if answered.contains(&format!("{}:{recipient}", s(message, "id"))) {
                continue;
            }
            if completed {
                let holders = holders.get_or_insert_with(|| self.request_holders());
                if !self.held_by_own_work(recipient, s(message, "id"), holders) {
                    continue;
                }
            }
            result.push(AwaitedRequest {
                delivery_id: s(delivery, "id").to_string(),
                sender_agent_id: sender.to_string(),
                task_id: task.to_string(),
                message_id: s(message, "id").to_string(),
                recipient_agent_id: recipient.to_string(),
                status: current.to_string(),
            });
        }
        result
    }

    // ---------- lanes ----------

    fn message_of<'s>(&'s self, delivery: &Value, msgs: Option<&Msgs<'s>>) -> Option<&'s Value> {
        match msgs {
            Some(msgs) => msgs.get(s(delivery, "messageId")).copied(),
            None => self.message(s(delivery, "messageId")),
        }
    }

    /// `#taskIdOf(delivery, messages)`.
    pub(super) fn task_id_of(&self, delivery: &Value, msgs: Option<&Msgs<'_>>) -> Option<String> {
        self.message_of(delivery, msgs).and_then(|m| str_of(m, "taskId")).map(str::to_string)
    }

    /// `#laneOf(delivery, messages)`.
    pub(super) fn lane_of(&self, delivery: &Value, msgs: Option<&Msgs<'_>>) -> Option<String> {
        let message = self.message_of(delivery, msgs)?;
        if let Some(task) = truthy_str(message, "taskId") {
            return Some(task.to_string());
        }
        if let Some(channel) = truthy_str(message, "channelId") {
            return Some(channel_lane(channel));
        }
        let messaging = message.get("messaging").filter(|v| js_truthy(Some(v)))?;
        self.in_messaging_lane(s(delivery, "recipientAgentId"), s(messaging, "linkId")).then(|| MESSAGING_LANE.to_string())
    }

    /// `taskIdForDelivery(deliveryId)`.
    pub fn task_id_for_delivery(&self, delivery_id: &str) -> Option<String> {
        self.delivery(delivery_id).and_then(|d| self.task_id_of(d, None))
    }

    fn message_of_delivery(&self, delivery_id: &str) -> Option<&Value> {
        self.delivery(delivery_id).and_then(|d| self.message(s(d, "messageId")))
    }

    /// `isWelcomeDelivery(deliveryId)`.
    pub fn is_welcome_delivery(&self, delivery_id: &str) -> bool {
        self.message_of_delivery(delivery_id).is_some_and(|m| m.get("welcome") == Some(&Value::Bool(true)))
    }

    /// `isAgentSetupDelivery(deliveryId)`.
    pub fn is_agent_setup_delivery(&self, delivery_id: &str) -> bool {
        self.message_of_delivery(delivery_id).is_some_and(|m| m.get("agentSetup") == Some(&Value::Bool(true)))
    }

    /// `laneIdForDelivery(deliveryId)`.
    pub fn lane_id_for_delivery(&self, delivery_id: &str) -> Option<String> {
        self.delivery(delivery_id).and_then(|d| self.lane_of(d, None))
    }

    /// `channelLanes(agentId, queuedOnly)`.
    pub fn channel_lanes(&self, agent_id: &str, queued_only: bool) -> Vec<String> {
        self.lanes_with_work(agent_id, queued_only).into_iter().filter(|lane| lane_channel_id(Some(lane)).is_some()).collect()
    }

    /// `sideLanes(agentId, queuedOnly)`.
    pub fn side_lanes(&self, agent_id: &str, queued_only: bool) -> Vec<String> {
        self.lanes_with_work(agent_id, queued_only)
            .into_iter()
            .filter(|lane| lane == MESSAGING_LANE || lane_channel_id(Some(lane)).is_some())
            .collect()
    }

    fn lanes_with_work(&self, agent_id: &str, queued_only: bool) -> Vec<String> {
        let deliveries: Vec<&Value> = if queued_only {
            self.queued_for(agent_id)
        } else {
            self.deliveries_for(agent_id).into_iter().filter(|d| is_active(d)).collect()
        };
        if deliveries.is_empty() {
            return Vec::new();
        }
        let msgs = self.msgs();
        let mut lanes: Vec<String> = Vec::new();
        for delivery in deliveries {
            if let Some(lane) = self.lane_of(delivery, Some(&msgs))
                && !lanes.contains(&lane)
            {
                lanes.push(lane);
            }
        }
        lanes
    }

    /// `#deliveriesFor(agentId)`.
    pub(super) fn deliveries_for(&self, agent_id: &str) -> Vec<&Value> {
        self.state.deliveries.iter().filter(|d| s(d, "recipientAgentId") == agent_id).collect()
    }

    pub fn queued_work(&self) -> Vec<(String, String, String)> {
        let text = |delivery: &Value, key: &str| s(delivery, key).to_string();
        let queued = self.state.deliveries.iter().filter(|delivery| status(delivery) == "queued");
        queued.map(|delivery| (text(delivery, "recipientAgentId"), text(delivery, "id"), text(delivery, "messageId"))).collect()
    }

    /// `#queuedFor(agentId)`: queued, in queue order.
    pub(super) fn queued_for(&self, agent_id: &str) -> Vec<&Value> {
        let mut queued: Vec<&Value> = self.deliveries_for(agent_id).into_iter().filter(|d| status(d) == "queued").collect();
        queued.sort_by(|a, b| compare_queue_order(a, b));
        queued
    }

    // ---------- tasks ----------

    /// `queuedTaskIds(agentId)`.
    pub fn queued_task_ids(&self, agent_id: &str) -> Vec<String> {
        let msgs = self.msgs();
        let mut ids: Vec<String> = Vec::new();
        for delivery in self.queued_for(agent_id) {
            if let Some(task) = self.task_id_of(delivery, Some(&msgs)).filter(|t| !t.is_empty())
                && !ids.contains(&task)
            {
                ids.push(task);
            }
        }
        ids
    }

    /// `queuedTaskMessages(agentId, taskId, { teammateAnswers })`.
    pub fn queued_task_messages(&self, agent_id: &str, task_id: &str, teammate_answers: Option<bool>) -> AgentResult<Vec<Value>> {
        let mut items = Vec::new();
        for delivery in self.queued_for(agent_id) {
            if waits_for_plan(delivery) {
                continue;
            }
            let message = self.require_message(s(delivery, "messageId"), None)?;
            if str_of(message, "taskId") != Some(task_id) {
                continue;
            }
            if teammate_answers == Some(false) && sender_agent(message).is_some_and(|sender| sender != agent_id) {
                continue;
            }
            items.push(json!({ "deliveryId": s(delivery, "id"), "text": message.get("text"), "createdAt": message.get("createdAt") }));
        }
        Ok(items)
    }

    /// `taskWork(agentId)`: task id -> its work, in the order the tasks were met.
    pub fn task_work(&self, agent_id: &str) -> Vec<(String, TaskWork)> {
        let mut works: Vec<(String, TaskWork)> = Vec::new();
        fn work_of<'w>(works: &'w mut Vec<(String, TaskWork)>, task: &str) -> &'w mut TaskWork {
            let index = match works.iter().position(|(id, _)| id == task) {
                Some(index) => index,
                None => {
                    works.push((task.to_string(), TaskWork::default()));
                    works.len() - 1
                }
            };
            &mut works[index].1
        }
        let mut queued: Vec<&Value> = Vec::new();
        let mut active: Vec<&Value> = Vec::new();
        for delivery in self.state.deliveries.iter().filter(|d| s(d, "recipientAgentId") == agent_id) {
            match status(delivery) {
                "queued" if !waits_for_plan(delivery) => queued.push(delivery),
                "starting" | "running" => active.push(delivery),
                _ => {}
            }
        }
        if queued.is_empty() && active.is_empty() {
            return works;
        }
        let msgs = self.msgs();
        for delivery in active {
            if let Some(task) = self.task_id_of(delivery, Some(&msgs)).filter(|t| !t.is_empty()) {
                work_of(&mut works, &task).active = true;
            }
        }
        queued.sort_by(|a, b| compare_queue_order(a, b));
        let mut by_task: Vec<(String, Vec<(&Value, &Value)>)> = Vec::new();
        for delivery in queued {
            let Some(message) = msgs.get(s(delivery, "messageId")).copied() else { continue };
            let Some(task) = truthy_str(message, "taskId") else { continue };
            match by_task.iter_mut().find(|(id, _)| id == task) {
                Some((_, items)) => items.push((delivery, message)),
                None => by_task.push((task.to_string(), vec![(delivery, message)])),
            }
        }
        for (task, items) in by_task {
            let positions: Positions = items.iter().enumerate().map(|(i, (d, _))| (s(d, "id").to_string(), i + 1)).collect();
            let work = work_of(&mut works, &task);
            for (delivery, message) in items {
                work.queued_messages.push(
                    json!({ "deliveryId": s(delivery, "id"), "text": message.get("text"), "createdAt": message.get("createdAt") }),
                );
                work.queue.push(self.public_delivery(delivery, Some(&positions), message));
            }
        }
        works
    }

    /// `laneActive(agentId, taskId)`.
    pub fn lane_active(&self, agent_id: &str, lane: Option<&str>) -> bool {
        let msgs = self.msgs();
        self.deliveries_for(agent_id)
            .into_iter()
            .any(|d| matches!(status(d), "starting" | "running") && self.lane_of(d, Some(&msgs)).as_deref() == lane)
    }

    /// `laneQueuedIds(agentId, taskId)`.
    pub fn lane_queued_ids(&self, agent_id: &str, lane: Option<&str>) -> Vec<String> {
        let msgs = self.msgs();
        self.queued_for(agent_id)
            .into_iter()
            .filter(|d| !waits_for_plan(d) && self.lane_of(d, Some(&msgs)).as_deref() == lane)
            .map(|d| s(d, "id").to_string())
            .collect()
    }

    /// `taskBusy(agentId, taskId)`.
    pub fn task_busy(&self, agent_id: &str, task_id: &str) -> bool {
        let msgs = self.msgs();
        self.deliveries_for(agent_id)
            .into_iter()
            .any(|d| is_active(d) && self.task_id_of(d, Some(&msgs)).as_deref() == Some(task_id))
    }

    /// `taskAwaitsAgent(agentId, taskId)`.
    pub fn task_awaits_agent(&self, agent_id: &str, task_id: &str) -> bool {
        let msgs = self.msgs();
        self.deliveries_for(agent_id).into_iter().any(|d| {
            is_active(d)
                && msgs
                    .get(s(d, "messageId"))
                    .is_some_and(|m| str_of(m, "taskId") == Some(task_id) && sender_kind(m) == "agent")
        })
    }

    /// `awaitsTeammate(agentId, taskId, turnIds)`.
    pub fn awaits_teammate(&self, agent_id: &str, task_id: Option<&str>, turn_ids: Option<&HashSet<String>>) -> bool {
        let msgs = self.msgs();
        let source = self.source_turn_ids();
        self.state.deliveries.iter().any(|d| {
            self.awaits_teammate_delivery(agent_id, task_id, d, &msgs)
                && turn_ids.is_none_or(|turns| {
                    turns.contains(source.get(s(d, "messageId")).cloned().flatten().as_deref().unwrap_or(""))
                })
        })
    }

    /// `teammateStillWorks(agentId, taskId)`.
    pub fn teammate_still_works(&self, agent_id: &str, task_id: Option<&str>) -> bool {
        let msgs = self.msgs();
        self.state.deliveries.iter().any(|d| {
            status(d) != "queued"
                && self.awaits_teammate_delivery(agent_id, task_id, d, &msgs)
                && !self.has_reply_from(s(d, "recipientAgentId"), s(d, "messageId"))
        })
    }

    fn awaits_teammate_delivery(&self, agent_id: &str, task_id: Option<&str>, delivery: &Value, msgs: &Msgs<'_>) -> bool {
        let held = status(delivery) == "completed";
        if (!held && !is_active(delivery)) || s(delivery, "recipientAgentId") == agent_id {
            return false;
        }
        let Some(request) = msgs.get(s(delivery, "messageId")) else { return false };
        sender_agent(request) == Some(agent_id)
            && !no_reply(request)
            && str_of(request, "senderTaskId") == task_id
            && (!held || self.held_by_task(s(delivery, "recipientAgentId"), s(request, "id"), &HashSet::new(), None))
    }

    /// `taskRequesterIds(taskId)`.
    pub fn task_requester_ids(&self, task_id: &str) -> Vec<String> {
        let mut ids: Vec<String> = Vec::new();
        for message in &self.state.messages {
            if str_of(message, "taskId") == Some(task_id) && sender_kind(message) == "agent" {
                for id in strings_of(message, "requesterIds") {
                    if !ids.contains(&id) {
                        ids.push(id);
                    }
                }
            }
        }
        ids
    }

    /// `openTeammateRequestIds(agentId, turnId)`.
    pub fn open_teammate_request_ids(&self, agent_id: &str, turn_id: &str) -> AgentResult<Vec<String>> {
        let mut ids = Vec::new();
        for context in self.find_deliveries_by_turn(agent_id, turn_id)? {
            let delivery = &context["delivery"];
            let message_id = s(delivery, "messageId");
            let sender = delivery.get("sender").unwrap_or(&Value::Null);
            if s(sender, "kind") == "agent"
                && s(sender, "agentId") != agent_id
                && context.get("channelId").is_none()
                && delivery.get("replyToMessageId") == Some(&Value::Null)
                && self.expects_reply(message_id)
                && !self.has_reply_from(agent_id, message_id)
            {
                ids.push(message_id.to_string());
            }
        }
        Ok(ids)
    }

    /// `requestsHeldByTask(agentId, taskId)`.
    pub fn requests_held_by_task(&self, agent_id: &str, task_id: &str) -> Vec<String> {
        let mut ids: Vec<String> = Vec::new();
        for message in &self.state.messages {
            if held_task_id(message) == Some(task_id) && sender_agent(message) == Some(agent_id) {
                for id in strings_of(message, "heldRequestIds") {
                    if !ids.contains(&id) {
                        ids.push(id);
                    }
                }
            }
        }
        ids
    }

    /// `openRequestsHeldByTask(agentId, taskId)`.
    pub fn open_requests_held_by_task(&self, agent_id: &str, task_id: &str) -> Vec<String> {
        self.requests_held_by_task(agent_id, task_id).into_iter().filter(|id| !self.has_reply_from(agent_id, id)).collect()
    }

    /// `requestsLeftByTask(agentId, taskId)`.
    pub fn requests_left_by_task(&self, agent_id: &str, task_id: &str) -> Vec<String> {
        if self.task_has_own_work(agent_id, task_id) {
            return Vec::new();
        }
        let holders = self.request_holders();
        let except: HashSet<String> = [task_id.to_string()].into();
        self.open_requests_held_by_task(agent_id, task_id)
            .into_iter()
            .filter(|request| {
                !self.held_by_task(agent_id, request, &except, Some(&holders))
                    && !self.answered_in_report_turn(agent_id, task_id, request)
            })
            .collect()
    }

    fn answered_in_report_turn(&self, agent_id: &str, task_id: &str, request_id: &str) -> bool {
        let Some(requester) = self.request_sender_agent_id(request_id) else { return false };
        let msgs = self.msgs();
        self.state.deliveries.iter().any(|delivery| {
            let Some(turn) = delivery.get("turnId").filter(|t| !t.is_null()) else { return false };
            if s(delivery, "recipientAgentId") != agent_id || status(delivery) != "completed" {
                return false;
            }
            let Some(report) = msgs.get(s(delivery, "messageId")) else { return false };
            if str_of(report, "senderTaskId") != Some(task_id) || !strings_of(report, "heldRequestIds").iter().any(|id| id == request_id) {
                return false;
            }
            let turn = turn.as_str().unwrap_or("");
            let turn_requests: HashSet<String> = self
                .state
                .deliveries
                .iter()
                .filter(|c| s(c, "recipientAgentId") == agent_id && c.get("turnId").and_then(Value::as_str) == Some(turn))
                .map(|c| s(c, "messageId").to_string())
                .collect();
            self.has_agent_message_from_turn_to(agent_id, turn, &requester, &turn_requests)
        })
    }

    /// `heldRequestIdsOf(messageId)`.
    pub fn held_request_ids_of(&self, message_id: &str) -> Vec<String> {
        self.msgs().get(message_id).map(|m| strings_of(m, "heldRequestIds")).unwrap_or_default()
    }

    /// `requestSenderAgentId(requestId)`.
    pub fn request_sender_agent_id(&self, request_id: &str) -> Option<String> {
        self.message(request_id).and_then(sender_agent).map(str::to_string)
    }

    /// `heldByTask(agentId, requestId, exceptTaskIds, holders)`.
    pub fn held_by_task(&self, agent_id: &str, request_id: &str, except: &HashSet<String>, holders: Option<&Holders>) -> bool {
        let computed;
        let holders = match holders {
            Some(holders) => holders,
            None => {
                computed = self.request_holders();
                &computed
            }
        };
        let tasks: Vec<&String> = holders
            .get(&format!("{agent_id}:{request_id}"))
            .map(|tasks| tasks.iter().filter(|task| !except.contains(*task)).collect())
            .unwrap_or_default();
        !tasks.is_empty() && !self.has_reply_from(agent_id, request_id) && tasks.iter().any(|task| self.task_still_works(agent_id, task))
    }

    /// `#requestHolders()`.
    pub(super) fn request_holders(&self) -> Holders {
        let mut holders = Holders::new();
        for message in &self.state.messages {
            let (Some(task), Some(sender)) = (held_task_id(message).filter(|t| !t.is_empty()), sender_agent(message)) else {
                continue;
            };
            if !truthy(message, "heldRequestIds") {
                continue;
            }
            for request in strings_of(message, "heldRequestIds") {
                let tasks = holders.entry(format!("{sender}:{request}")).or_default();
                if !tasks.iter().any(|t| t == task) {
                    tasks.push(task.to_string());
                }
            }
        }
        holders
    }

    /// `taskStillWorks(agentId, taskId)`.
    pub fn task_still_works(&self, agent_id: &str, task_id: &str) -> bool {
        self.task_works_itself(agent_id, task_id) || self.task_awaits_teammate(agent_id, task_id)
    }

    /// `taskAwaitsTeammate(agentId, taskId)`.
    pub fn task_awaits_teammate(&self, agent_id: &str, task_id: &str) -> bool {
        self.awaited_thread_requests().iter().any(|r| r.task_id == task_id && r.sender_agent_id == agent_id)
    }

    fn task_has_own_work(&self, agent_id: &str, task_id: &str) -> bool {
        let msgs = self.msgs();
        self.deliveries_for(agent_id).into_iter().any(|d| {
            is_active(d)
                && msgs.get(s(d, "messageId")).is_some_and(|m| {
                    str_of(m, "taskId") == Some(task_id)
                        || (str_of(m, "senderTaskId") == Some(task_id) && sender_agent(m) == Some(agent_id))
                })
        })
    }

    fn task_works_itself(&self, agent_id: &str, task_id: &str) -> bool {
        self.task_has_own_work(agent_id, task_id) || self.task_runs_in_provider(agent_id, task_id)
    }

    fn held_by_own_work(&self, agent_id: &str, request_id: &str, holders: &Holders) -> bool {
        holders
            .get(&format!("{agent_id}:{request_id}"))
            .is_some_and(|tasks| tasks.iter().any(|task| self.task_works_itself(agent_id, task)))
    }

    /// `unfinishedTaskDeliveries()`.
    pub fn unfinished_task_deliveries(&self) -> Vec<TaskDelivery> {
        let msgs = self.msgs();
        self.state
            .deliveries
            .iter()
            .filter(|d| is_active(d))
            .filter_map(|d| {
                let task = self.task_id_of(d, Some(&msgs)).filter(|t| !t.is_empty())?;
                Some(TaskDelivery {
                    agent_id: s(d, "recipientAgentId").to_string(),
                    delivery_id: s(d, "id").to_string(),
                    task_id: task,
                    queued: status(d) == "queued",
                })
            })
            .collect()
    }

    /// `listRuntimeWork(agentIds, failedTurns)`.
    pub fn list_runtime_work(&self, agent_ids: &[String], failed_turns: &HashMap<String, String>) -> AgentResult<Vec<Value>> {
        let targets: HashSet<&str> = agent_ids.iter().map(String::as_str).collect();
        let mut candidates: Vec<(&Value, bool)> = Vec::new();
        for delivery in &self.state.deliveries {
            let agent = s(delivery, "recipientAgentId");
            if !targets.contains(agent) {
                continue;
            }
            let working = matches!(status(delivery), "starting" | "running");
            let current_failure = status(delivery) == "failed" && same_failed_turn(delivery, failed_turns.get(agent));
            if working || current_failure {
                candidates.push((delivery, current_failure));
            }
        }
        if candidates.is_empty() {
            return Ok(Vec::new());
        }
        let ids: HashSet<&str> = candidates.iter().map(|(d, _)| s(d, "messageId")).collect();
        let msgs: Msgs<'_> =
            self.state.messages.iter().filter(|m| ids.contains(s(m, "id"))).map(|m| (s(m, "id"), m)).collect();
        let (mut working, mut failed): (Vec<&Value>, Vec<&Value>) = (Vec::new(), Vec::new());
        let (mut working_agents, mut failed_agents): (HashSet<&str>, HashSet<&str>) = (HashSet::new(), HashSet::new());
        for (delivery, current_failure) in candidates {
            if msgs.get(s(delivery, "messageId")).is_some_and(|m| truthy(m, "welcome")) {
                continue;
            }
            let seen = if current_failure { &mut failed_agents } else { &mut working_agents };
            if !seen.insert(s(delivery, "recipientAgentId")) {
                continue;
            }
            if current_failure { failed.push(delivery) } else { working.push(delivery) }
        }
        let selected = failed
            .into_iter()
            .take(AGENT_RUNTIME_ATTENTION_LIMIT)
            .chain(working.into_iter().take(AGENT_RUNTIME_WORKING_ITEMS_LIMIT));
        let mut items = Vec::new();
        for delivery in selected {
            let message_id = s(delivery, "messageId");
            let Some(message) = msgs.get(message_id) else {
                return Err(crate::error::AgentError::new(format!("Mailbox message is missing: {message_id}")));
            };
            items.push(json!({
                "id": delivery.get("id"),
                "agentId": delivery.get("recipientAgentId"),
                "turnId": delivery.get("turnId"),
                "status": delivery.get("status"),
                "text": utf16_head(s(message, "text"), AGENT_RUNTIME_TEXT_LIMIT),
                "error": str_of(delivery, "error").map(|e| utf16_head(e, AGENT_RUNTIME_TEXT_LIMIT)),
            }));
        }
        Ok(items)
    }

    // ---------- the conversation ----------

    /// `conversationMessages(agentId, { fromCreatedAt, limit })`: the conversation items of the mailbox, oldest first.
    pub fn conversation_messages(&self, agent_id: &str, from_created_at: Option<&str>, limit: Option<f64>) -> AgentResult<Vec<Value>> {
        let limit = js_max(1.0, js_min(limit.unwrap_or(MAILBOX_CONVERSATION_MESSAGE_LIMIT as f64), MAILBOX_CONVERSATION_MESSAGE_LIMIT as f64));
        let positions = self.queued_positions();
        let turn_ids = self.source_turn_ids();
        let mut by_message: HashMap<&str, Vec<&Value>> = HashMap::new();
        for delivery in &self.state.deliveries {
            by_message.entry(s(delivery, "messageId")).or_default().push(delivery);
        }
        let empty: Vec<&Value> = Vec::new();
        let mut selected: Vec<&Value> = Vec::new();
        let mut completed = 0usize;
        for message in self.state.messages.iter().rev() {
            if truthy(message, "channelId") || truthy(message, "messaging") {
                continue;
            }
            let own = sender_agent(message) == Some(agent_id);
            let deliveries = by_message.get(s(message, "id")).unwrap_or(&empty);
            if truthy(message, "taskId") && (!own || !deliveries.iter().any(|d| s(d, "recipientAgentId") != agent_id)) {
                continue;
            }
            if (truthy(message, "messagingReturn") || truthy(message, "senderTaskId")) && own {
                continue;
            }
            let counted: Vec<&Value> = if own {
                deliveries.clone()
            } else {
                deliveries.iter().copied().filter(|d| s(d, "recipientAgentId") == agent_id).collect()
            };
            if !own && counted.is_empty() {
                continue;
            }
            let active = counted.iter().any(|d| is_active(d));
            if !active && let Some(from) = from_created_at.filter(|from| !from.is_empty()) {
                let time = if own {
                    s(message, "createdAt")
                } else {
                    counted.first().and_then(|d| str_of(d, "steeredAt")).unwrap_or_else(|| s(message, "createdAt"))
                };
                if js_less(time, from) {
                    continue;
                }
            }
            if !active && limit <= completed as f64 {
                continue;
            }
            selected.push(message);
            if !active {
                completed += 1;
            }
        }
        selected.reverse();
        let holders = self.request_holders();
        let mut items = Vec::new();
        for message in selected {
            let id = s(message, "id");
            let deliveries = by_message.get(id).unwrap_or(&empty);
            let only_to_self = !deliveries.is_empty() && deliveries.iter().all(|d| s(d, "recipientAgentId") == agent_id);
            let recipients: Vec<Value> = deliveries.iter().map(|d| json!(s(d, "recipientAgentId"))).collect();
            let expects = !no_reply(message);
            if sender_agent(message) == Some(agent_id) && !only_to_self {
                let mut exchange_deliveries = Vec::new();
                for item in deliveries {
                    let delivery = self.public_delivery(item, Some(&positions), message);
                    exchange_deliveries.push(json!({
                        "id": delivery.get("id"),
                        "recipientAgentId": delivery.get("recipientAgentId"),
                        "status": self.outgoing_request_status(&delivery, expects, Some(&holders)),
                        "position": delivery.get("position"),
                        "error": delivery.get("error"),
                    }));
                }
                let mut exchange = Map::new();
                exchange.insert("direction".into(), json!("outgoing"));
                exchange.insert("messageId".into(), json!(id));
                exchange.insert("senderAgentId".into(), json!(agent_id));
                exchange.insert("recipientAgentIds".into(), Value::Array(recipients.clone()));
                exchange.insert("replyToMessageId".into(), message.get("replyToMessageId").cloned().unwrap_or(Value::Null));
                if !expects {
                    exchange.insert("expectsReply".into(), json!(false));
                }
                exchange.insert("deliveries".into(), Value::Array(exchange_deliveries));
                if let Some(peers) = message.get("peers") {
                    exchange.insert("peers".into(), peers.clone());
                }
                let mut item = Map::new();
                item.insert("id".into(), json!(format!("outbox-{id}")));
                if let Some(turn) = turn_ids.get(id).cloned().flatten() {
                    item.insert("turnId".into(), json!(turn));
                }
                item.insert("author".into(), json!("system"));
                item.insert("source".into(), json!("system"));
                item.insert("text".into(), message.get("text").cloned().unwrap_or(Value::Null));
                item.insert("attachments".into(), summaries(message));
                item.insert("replyToMessageId".into(), message.get("replyToMessageId").cloned().unwrap_or(Value::Null));
                item.insert("exchange".into(), Value::Object(exchange));
                item.insert("createdAt".into(), message.get("createdAt").cloned().unwrap_or(Value::Null));
                item.insert("status".into(), json!("completed"));
                item.insert("itemType".into(), json!(AGENT_EXCHANGE_ITEM_TYPE));
                items.push(Value::Object(item));
            }
            for stored in deliveries.iter().filter(|d| s(d, "recipientAgentId") == agent_id) {
                let delivery = self.public_delivery(stored, Some(&positions), message);
                let kind = sender_kind(message);
                let mut item = Map::new();
                item.insert("id".into(), delivery.get("id").cloned().unwrap_or(Value::Null));
                let turn = plan_turn_ids(stored)
                    .first()
                    .cloned()
                    .or_else(|| previous_turn_ids(stored).first().cloned())
                    .or_else(|| str_of(stored, "turnId").map(str::to_string));
                if let Some(turn) = turn {
                    item.insert("turnId".into(), json!(turn));
                }
                if id.starts_with(crate::restart_resume::MESSAGE_PREFIX) {
                    item.insert("author".into(), json!("system"));
                    item.insert("source".into(), json!("system"));
                    item.insert("itemType".into(), json!("plan-continuation"));
                    item.insert("status".into(), json!("completed"));
                    item.insert("text".into(), message.get("text").cloned().unwrap_or(Value::Null));
                    item.insert("createdAt".into(), message.get("createdAt").cloned().unwrap_or(Value::Null));
                    item.insert(
                        "delivery".into(),
                        json!({ "id": delivery.get("id"), "status": delivery.get("status"), "position": delivery.get("position") }),
                    );
                    items.push(Value::Object(item));
                    continue;
                }
                item.insert("author".into(), json!(if kind == "agent" { "agent" } else { "user" }));
                item.insert(
                    "source".into(),
                    json!(match kind {
                        "agent" => "agent",
                        "routine" => "routine",
                        _ => "user",
                    }),
                );
                item.insert("text".into(), message.get("text").cloned().unwrap_or(Value::Null));
                if let Some(sender) = sender_agent(message) {
                    item.insert("senderAgentId".into(), json!(sender));
                }
                if let Some(member) = message.get("senderMember").filter(|v| js_truthy(Some(v))) {
                    item.insert("senderMember".into(), member.clone());
                }
                item.insert("attachments".into(), summaries(message));
                if let Some(voice) = message.get("voiceRecording").filter(|v| js_truthy(Some(v)) && !truthy(v, "deletedAt")) {
                    item.insert("voiceRecording".into(), to_attachment_summary(voice));
                }
                item.insert("replyToMessageId".into(), message.get("replyToMessageId").cloned().unwrap_or(Value::Null));
                item.insert(
                    "delivery".into(),
                    json!({ "id": delivery.get("id"), "status": delivery.get("status"), "position": delivery.get("position") }),
                );
                if let Some(sender) = sender_agent(message) {
                    let mut exchange = Map::new();
                    exchange.insert("direction".into(), json!("incoming"));
                    exchange.insert("messageId".into(), json!(id));
                    exchange.insert("senderAgentId".into(), json!(sender));
                    exchange.insert("recipientAgentIds".into(), Value::Array(recipients.clone()));
                    exchange.insert("replyToMessageId".into(), message.get("replyToMessageId").cloned().unwrap_or(Value::Null));
                    if !expects {
                        exchange.insert("expectsReply".into(), json!(false));
                    }
                    if let Some(task) = message.get("senderTaskId").filter(|v| js_truthy(Some(v))) {
                        exchange.insert("senderTaskId".into(), task.clone());
                    }
                    if let Some(chat) = message.get("senderChat").filter(|v| js_truthy(Some(v))) {
                        exchange.insert("senderChat".into(), chat.clone());
                    }
                    if let Some(peers) = message.get("peers") {
                        exchange.insert("peers".into(), peers.clone());
                    }
                    let list: Vec<Value> = deliveries
                        .iter()
                        .map(|other| {
                            let public = self.public_delivery(other, Some(&positions), message);
                            json!({
                                "id": public.get("id"),
                                "recipientAgentId": public.get("recipientAgentId"),
                                "status": public.get("status"),
                                "position": public.get("position"),
                                "error": public.get("error"),
                            })
                        })
                        .collect();
                    exchange.insert("deliveries".into(), Value::Array(list));
                    item.insert("exchange".into(), Value::Object(exchange));
                }
                if kind == "routine" {
                    let sender = message.get("sender").unwrap_or(&Value::Null);
                    item.insert(
                        "routine".into(),
                        json!({
                            "routineId": sender.get("routineId"),
                            "runId": sender.get("runId"),
                            "name": sender.get("routineName"),
                            "scheduledFor": sender.get("scheduledFor"),
                        }),
                    );
                }
                let steered_at = stored.get("steeredAt");
                item.insert("createdAt".into(), steered_at.cloned().unwrap_or_else(|| message.get("createdAt").cloned().unwrap_or(Value::Null)));
                if steered_at.is_some() {
                    item.insert("steered".into(), json!(true));
                }
                item.insert(
                    "status".into(),
                    json!(if delivery.get("status").and_then(Value::as_str) == Some("failed") { "failed" } else { "completed" }),
                );
                let item_type = match kind {
                    "agent" => Some(AGENT_EXCHANGE_ITEM_TYPE),
                    "routine" => Some("routine"),
                    _ if truthy(message, "welcome") => Some(AGENT_WELCOME_ITEM_TYPE),
                    _ => None,
                };
                if let Some(item_type) = item_type {
                    item.insert("itemType".into(), json!(item_type));
                }
                items.push(Value::Object(item));
            }
        }
        Ok(items)
    }

    /// `outgoingRequestStatus(delivery, expectsReply, holders)` of a public delivery.
    pub fn outgoing_request_status(&self, delivery: &Value, expects_reply: bool, holders: Option<&Holders>) -> String {
        let current = s(delivery, "status");
        if !expects_reply {
            return current.to_string();
        }
        if current == "completed" {
            let held = self.held_by_task(s(delivery, "recipientAgentId"), s(delivery, "messageId"), &HashSet::new(), holders);
            return if held { "running" } else { "completed" }.to_string();
        }
        let working = matches!(current, "starting" | "running");
        if working && self.answered_request(s(delivery, "id")) { "completed".to_string() } else { current.to_string() }
    }

    /// `senderAgentIdsForRecipient(agentId)`.
    pub fn sender_agent_ids_for_recipient(&self, agent_id: &str) -> AgentResult<Vec<String>> {
        let msgs = self.msgs();
        let mut result: Vec<String> = Vec::new();
        for delivery in self.state.deliveries.iter().filter(|d| s(d, "recipientAgentId") == agent_id) {
            let message = self.require_message(s(delivery, "messageId"), Some(&msgs))?;
            if let Some(sender) = sender_agent(message)
                && !result.iter().any(|known| known == sender)
            {
                result.push(sender.to_string());
            }
        }
        Ok(result)
    }

    // ---------- the drain ----------

    /// `nextQueued(agentId, taskId)`.
    pub fn next_queued(&self, agent_id: &str, lane: Option<&str>) -> AgentResult<Option<Value>> {
        if super::peers::is_address(agent_id) || self.lane_active(agent_id, lane) {
            return Ok(None);
        }
        let msgs = self.msgs();
        let mut found = None;
        for candidate in self.queued_for(agent_id) {
            if self.lane_of(candidate, Some(&msgs)).as_deref() == lane && !self.is_held_reply(candidate, Some(&msgs))? {
                found = Some(candidate);
                break;
            }
        }
        match found {
            Some(delivery) if self.may_start(delivery) => self.context(delivery, None, Some(&msgs)).map(Some),
            _ => Ok(None),
        }
    }

    /// `repliesToStartWith(deliveryId)`.
    pub fn replies_to_start_with(&self, delivery_id: &str) -> AgentResult<Vec<Value>> {
        let Some(next) = self.delivery(delivery_id) else { return Ok(Vec::new()) };
        let message = self.require_message(s(next, "messageId"), None)?;
        let Some(request) = is_answer(message).then(|| reply_to(message)).flatten().filter(|r| !r.is_empty()) else {
            return Ok(Vec::new());
        };
        let msgs = self.msgs();
        let lane = self.lane_of(next, Some(&msgs));
        let mut run = Vec::new();
        for candidate in self.queued_for(s(next, "recipientAgentId")) {
            if s(candidate, "id") == s(next, "id") || !self.may_start(candidate) || self.lane_of(candidate, Some(&msgs)) != lane {
                continue;
            }
            let reply = self.require_message(s(candidate, "messageId"), Some(&msgs))?;
            if is_answer(reply) && reply_to(reply) == Some(request) {
                run.push(candidate);
            }
        }
        self.contexts(&run)
    }

    /// `userMessagesToStartWith(deliveryId)`.
    pub fn user_messages_to_start_with(&self, delivery_id: &str) -> AgentResult<Vec<Value>> {
        let Some(next) = self.delivery(delivery_id) else { return Ok(Vec::new()) };
        let msgs = self.msgs();
        let first = self.require_message(s(next, "messageId"), Some(&msgs))?;
        if !is_chat_message_from_person(first) {
            return Ok(Vec::new());
        }
        let lane = self.lane_of(next, Some(&msgs));
        let mut queued = Vec::new();
        for candidate in self.queued_for(s(next, "recipientAgentId")) {
            if self.lane_of(candidate, Some(&msgs)) == lane && !self.is_held_reply(candidate, Some(&msgs))? {
                queued.push(candidate);
            }
        }
        let Some(start) = queued.iter().position(|c| s(c, "id") == s(next, "id")) else { return Ok(Vec::new()) };
        let resume_turn = |d: &Value| d.get("resumeAfterUsageLimit").and_then(|r| r.get("turnId")).cloned();
        let member_id = |m: &Value| m.get("senderMember").and_then(|member| member.get("id")).cloned();
        let mut run = Vec::new();
        for candidate in &queued[start + 1..] {
            let message = self.require_message(s(candidate, "messageId"), Some(&msgs))?;
            if !self.may_start(candidate)
                || resume_turn(candidate) != resume_turn(next)
                || !is_chat_message_from_person(message)
                || member_id(message) != member_id(first)
            {
                break;
            }
            run.push(*candidate);
        }
        self.contexts(&run)
    }

    /// `planContinuationsToStartWith(deliveryId)`.
    pub fn plan_continuations_to_start_with(&self, delivery_id: &str) -> AgentResult<Vec<Value>> {
        let Some(next) = self.delivery(delivery_id).filter(|d| waits_for_plan(d)) else { return Ok(Vec::new()) };
        let msgs = self.msgs();
        let lane = self.lane_of(next, Some(&msgs));
        let run: Vec<&Value> = self
            .queued_for(s(next, "recipientAgentId"))
            .into_iter()
            .filter(|c| s(c, "id") != s(next, "id") && waits_for_plan(c) && self.lane_of(c, Some(&msgs)) == lane)
            .collect();
        self.contexts(&run)
    }

    /// `unansweredRecipients(requestId)`.
    pub fn unanswered_recipients(&self, request_id: &str) -> Vec<String> {
        self.state
            .deliveries
            .iter()
            .filter(|d| {
                s(d, "messageId") == request_id
                    && matches!(status(d), "failed" | "interrupted" | "cancelled")
                    && !self.has_answered(request_id, s(d, "recipientAgentId"))
            })
            .map(|d| s(d, "recipientAgentId").to_string())
            .collect()
    }

    fn has_answered(&self, request_id: &str, agent_id: &str) -> bool {
        self.state
            .messages
            .iter()
            .any(|m| is_answer(m) && sender_agent(m) == Some(agent_id) && reply_to(m) == Some(request_id))
    }

    /// `#mayStart(delivery)`.
    pub(super) fn may_start(&self, delivery: &Value) -> bool {
        !self.is_held_by_edit(delivery) && !self.queue_updates.contains(s(delivery, "id"))
    }

    /// `agentsWithEditHolds()`.
    pub fn agents_with_edit_holds(&self) -> Vec<String> {
        let mut agents: Vec<String> = Vec::new();
        for delivery in &self.state.deliveries {
            if status(delivery) == "queued" && self.is_held_by_edit(delivery) {
                let agent = s(delivery, "recipientAgentId").to_string();
                if !agents.contains(&agent) {
                    agents.push(agent);
                }
            }
        }
        agents
    }

    /// `#isHeldReply(delivery, messages)`.
    fn is_held_reply(&self, delivery: &Value, msgs: Option<&Msgs<'_>>) -> AgentResult<bool> {
        let reply = self.require_message(s(delivery, "messageId"), msgs)?;
        if !is_answer(reply) {
            return Ok(false);
        }
        let Some(request) = self.answered_request_of(s(delivery, "recipientAgentId"), reply_to(reply).unwrap_or("")) else {
            return Ok(false);
        };
        let answered_by = sender_agent(reply).unwrap_or("");
        let request_id = s(request, "id");
        Ok(self.state.deliveries.iter().any(|c| {
            s(c, "messageId") == request_id && s(c, "recipientAgentId") != answered_by && self.still_works_on(c, request_id)
        }) && !self.turn_after_request_ended(delivery, request, msgs))
    }

    fn still_works_on(&self, delivery: &Value, request_id: &str) -> bool {
        is_active(delivery)
            || (status(delivery) == "completed"
                && self.held_by_task(s(delivery, "recipientAgentId"), request_id, &HashSet::new(), None))
    }

    fn turn_after_request_ended(&self, held: &Value, request: &Value, msgs: Option<&Msgs<'_>>) -> bool {
        let lane = self.lane_of(held, msgs);
        self.state.deliveries.iter().any(|c| {
            s(c, "recipientAgentId") == s(held, "recipientAgentId")
                && !turn_is_null(c)
                && c.get("steeredAt").is_none()
                && !is_active(c)
                && js_less(s(request, "createdAt"), s(c, "createdAt"))
                && self.lane_of(c, msgs) == lane
        })
    }

    /// `stillWorkingRecipients(agentId, requestId)`.
    pub fn still_working_recipients(&self, agent_id: &str, request_id: &str) -> Vec<String> {
        if self.answered_request_of(agent_id, request_id).is_none() {
            return Vec::new();
        }
        self.state
            .deliveries
            .iter()
            .filter(|d| {
                s(d, "messageId") == request_id
                    && self.still_works_on(d, request_id)
                    && !self.has_answered(request_id, s(d, "recipientAgentId"))
            })
            .map(|d| s(d, "recipientAgentId").to_string())
            .collect()
    }

    /// `joinsRunningTurn(deliveryId)`.
    pub fn joins_running_turn(&self, delivery_id: &str) -> AgentResult<bool> {
        let Some(delivery) = self.delivery(delivery_id).filter(|d| status(d) == "queued") else { return Ok(false) };
        let message = self.require_message(s(delivery, "messageId"), None)?;
        if truthy(message, "channelId") || truthy(message, "messaging") {
            return Ok(false);
        }
        if message.get("replyToMessageId") != Some(&Value::Null) && !no_reply(message) {
            return Ok(false);
        }
        let reply = message.get("replyToMessageId").cloned().unwrap_or(Value::Null);
        Ok(!is_answer(message)
            || self.state.deliveries.iter().filter(|c| c.get("messageId") == Some(&reply)).count() < 2)
    }

    /// `queuedDeliveryIds(agentId)`.
    pub fn queued_delivery_ids(&self, agent_id: &str) -> Vec<String> {
        self.queued_for(agent_id).iter().map(|d| s(d, "id").to_string()).collect()
    }

    // ---------- delivery lookups ----------

    /// `getDelivery(deliveryId)`.
    pub fn get_delivery(&self, delivery_id: &str) -> AgentResult<Option<Value>> {
        self.delivery(delivery_id).map(|d| self.context(d, None, None)).transpose()
    }

    /// `deliveryForProviderMessage(agentId, messageId)`.
    pub fn delivery_for_provider_message(&self, agent_id: &str, message_id: &str) -> AgentResult<Option<Value>> {
        let found = self.state.deliveries.iter().find(|c| {
            s(c, "recipientAgentId") == agent_id
                && (s(c, "id") == message_id
                    || (c.get("resumeAfterUsageLimit").is_some()
                        && (str_of(c, "turnId") == Some(message_id) || previous_turn_ids(c).iter().any(|t| t == message_id)))
                    || plan_turn_ids(c).iter().any(|t| t == message_id))
        });
        if let Some(delivery) = found {
            return self.context(delivery, None, None).map(Some);
        }
        for origin in run_id_origins(message_id).into_iter().skip(1) {
            if let Some(run) = self.state.deliveries.iter().find(|c| s(c, "recipientAgentId") == agent_id && s(c, "id") == origin) {
                return self.context(run, None, None).map(Some);
            }
        }
        Ok(None)
    }

    /// `deliveryForMessage(messageId, recipientAgentId)`.
    pub fn delivery_for_message(&self, message_id: &str, recipient: &str) -> AgentResult<Option<Value>> {
        self.state
            .deliveries
            .iter()
            .find(|c| s(c, "messageId") == message_id && s(c, "recipientAgentId") == recipient)
            .map(|d| self.context(d, None, None))
            .transpose()
    }

    /// `steeredIntoOtherWork(deliveryId)`.
    pub fn steered_into_other_work(&self, delivery_id: &str) -> bool {
        self.delivery(delivery_id)
            .is_some_and(|d| d.get("steeredAt").is_some() && d.get("turnId").and_then(Value::as_str) != Some(s(d, "id")))
    }

    /// `findDeliveryByTurn(turnId)`.
    pub fn find_delivery_by_turn(&self, turn_id: &str) -> AgentResult<Option<Value>> {
        self.state
            .deliveries
            .iter()
            .find(|c| str_of(c, "turnId") == Some(turn_id))
            .map(|d| self.context(d, None, None))
            .transpose()
    }

    /// `answersMessagingRequest(agentId, turnId)`.
    pub fn answers_messaging_request(&self, agent_id: &str, turn_id: &str) -> bool {
        self.messaging_request_origin(agent_id, turn_id).is_some()
    }

    /// `messagingRequestOrigin(agentId, turnId)`.
    pub fn messaging_request_origin(&self, agent_id: &str, turn_id: &str) -> Option<Value> {
        for delivery in &self.state.deliveries {
            if s(delivery, "recipientAgentId") != agent_id
                || str_of(delivery, "turnId") != Some(turn_id)
                || delivery.get("steeredAt").is_some()
                || !matches!(status(delivery), "starting" | "running")
            {
                continue;
            }
            if let Some(origin) =
                self.message(s(delivery, "messageId")).and_then(|m| m.get("messagingReturn")).filter(|v| js_truthy(Some(v)))
            {
                return Some(origin.clone());
            }
        }
        None
    }

    /// `turnServesExternalChat(agentId, turnId)`.
    pub fn turn_serves_external_chat(&self, agent_id: &str, turn_id: &str) -> bool {
        let source = self.source_turn_ids();
        let msgs = self.msgs();
        let mut seen: HashSet<String> = HashSet::new();
        self.serves(agent_id, turn_id, true, &source, &msgs, &mut seen)
    }

    fn serves(
        &self,
        agent: &str,
        turn: &str,
        active_only: bool,
        source: &HashMap<String, Option<String>>,
        msgs: &Msgs<'_>,
        seen: &mut HashSet<String>,
    ) -> bool {
        if !seen.insert(format!("{agent}:{turn}")) {
            return false;
        }
        for delivery in &self.state.deliveries {
            if s(delivery, "recipientAgentId") != agent {
                continue;
            }
            if active_only {
                if str_of(delivery, "turnId") != Some(turn) || !matches!(status(delivery), "starting" | "running") {
                    continue;
                }
            } else if str_of(delivery, "turnId") != Some(turn)
                && !previous_turn_ids(delivery).iter().any(|t| t == turn)
                && !plan_turn_ids(delivery).iter().any(|t| t == turn)
            {
                continue;
            }
            let Some(message) = msgs.get(s(delivery, "messageId")) else { continue };
            if truthy(message, "messaging") || truthy(message, "messagingReturn") {
                return true;
            }
            if let (Some(sender), Some(source_turn)) = (sender_agent(message), source.get(s(message, "id")).cloned().flatten())
                && self.serves(sender, &source_turn, false, source, msgs, seen)
            {
                return true;
            }
        }
        false
    }

    /// `findDeliveriesByTurn(agentId, turnId)`.
    pub fn find_deliveries_by_turn(&self, agent_id: &str, turn_id: &str) -> AgentResult<Vec<Value>> {
        let found: Vec<&Value> = self
            .state
            .deliveries
            .iter()
            .filter(|d| {
                s(d, "recipientAgentId") == agent_id
                    && str_of(d, "turnId") == Some(turn_id)
                    && matches!(status(d), "starting" | "running")
            })
            .collect();
        self.contexts(&found)
    }

    pub fn turns_of_the_main_chat(&self, agent_id: &str) -> Vec<String> {
        let msgs = self.msgs();
        let running = self.state.deliveries.iter().filter(|d| s(d, "recipientAgentId") == agent_id && status(d) == "running");
        let of_main_chat = running.filter(|d| self.lane_of(d, Some(&msgs)).is_none());
        let mut turns: Vec<String> = Vec::new();
        for turn in of_main_chat.filter_map(|d| str_of(d, "turnId")).filter(|turn| !turn.is_empty()) {
            if !turns.iter().any(|known| known == turn) {
                turns.push(turn.to_string());
            }
        }
        turns
    }

    pub fn every_delivery_of_turn(&self, agent_id: &str, turn_id: &str) -> AgentResult<Vec<Value>> {
        let of_turn = |delivery: &Value| {
            str_of(delivery, "turnId") == Some(turn_id)
                || previous_turn_ids(delivery).iter().any(|turn| turn == turn_id)
                || plan_turn_ids(delivery).iter().any(|turn| turn == turn_id)
        };
        let found: Vec<&Value> =
            self.state.deliveries.iter().filter(|d| s(d, "recipientAgentId") == agent_id && of_turn(d)).collect();
        self.contexts(&found)
    }

    pub fn last_turn_in(&self, agent_id: &str, chat: &Chat, not_turn: &str) -> Option<String> {
        let messages = self.msgs();
        let in_chat = |delivery: &Value| {
            let Some(message) = messages.get(s(delivery, "messageId")) else { return false };
            match chat {
                Chat::Lane(lane) => self.lane_of(delivery, Some(&messages)) == *lane,
                Chat::AnyChannel => truthy(message, "channelId"),
            }
        };
        self.state.deliveries.iter().rev().filter(|delivery| s(delivery, "recipientAgentId") == agent_id).find_map(|delivery| {
            let turn = str_of(delivery, "turnId").filter(|turn| !turn.is_empty() && *turn != not_turn)?;
            in_chat(delivery).then(|| turn.to_string())
        })
    }

    pub fn a_delivery_of_each_asker(&self, agent_id: &str) -> AgentResult<Vec<Value>> {
        let messages = self.msgs();
        let mut people: HashSet<String> = HashSet::new();
        let mut group_work = 0;
        let mut found: Vec<&Value> = Vec::new();
        for delivery in self.state.deliveries.iter().rev().filter(|d| s(d, "recipientAgentId") == agent_id) {
            let Some(message) = messages.get(s(delivery, "messageId")) else { continue };
            let mut ids = strings_of(message, "requesterIds");
            ids.extend(message.get("senderMember").and_then(|member| str_of(member, "id")).map(str::to_string));
            ids.extend(sender_agent(message).map(|id| format!("agent:{id}")));
            let adds_person = ids.into_iter().fold(false, |added, id| people.insert(id) || added);
            let in_group = truthy(message, "channelId") && group_work < 20;
            group_work += usize::from(in_group);
            if adds_person || in_group {
                found.push(delivery);
            }
        }
        self.contexts(&found)
    }

    /// `completedDeliveriesOfTurn(agentId, turnId)`.
    pub fn completed_deliveries_of_turn(&self, agent_id: &str, turn_id: &str) -> AgentResult<Vec<Value>> {
        let found: Vec<&Value> = self
            .state
            .deliveries
            .iter()
            .filter(|d| s(d, "recipientAgentId") == agent_id && str_of(d, "turnId") == Some(turn_id) && status(d) == "completed")
            .collect();
        self.contexts(&found)
    }

    /// `startingDeliveryForAgent(agentId, taskId)` (`None`: `taskId` undefined).
    pub fn starting_delivery_for_agent(&self, agent_id: &str, lane: Option<Option<&str>>) -> AgentResult<Option<Value>> {
        self.state
            .deliveries
            .iter()
            .find(|d| self.starting_in(d, agent_id, lane))
            .map(|d| self.context(d, None, None))
            .transpose()
    }

    /// `startingDeliveriesForAgent(agentId, taskId)`.
    pub fn starting_deliveries_for_agent(&self, agent_id: &str, lane: Option<Option<&str>>) -> AgentResult<Vec<Value>> {
        let found: Vec<&Value> = self.state.deliveries.iter().filter(|d| self.starting_in(d, agent_id, lane)).collect();
        self.contexts(&found)
    }

    fn starting_in(&self, delivery: &Value, agent_id: &str, lane: Option<Option<&str>>) -> bool {
        s(delivery, "recipientAgentId") == agent_id
            && status(delivery) == "starting"
            && turn_is_null(delivery)
            && lane.is_none_or(|lane| self.lane_of(delivery, None).as_deref() == lane)
    }

    // ---------- requests and answers ----------

    /// `chainOriginAgentId(messageId)`.
    pub fn chain_origin_agent_id(&self, message_id: &str) -> Option<String> {
        let mut visited: HashSet<&str> = HashSet::new();
        let mut message = self.message(message_id);
        while let Some(current) = message {
            if !visited.insert(s(current, "id")) {
                break;
            }
            let parent = reply_to(current).filter(|r| !r.is_empty()).and_then(|r| self.message(r));
            match parent {
                None => return sender_agent(current).map(str::to_string),
                Some(parent) => message = Some(parent),
            }
        }
        None
    }

    /// `replyReferenceMessageId(id)`.
    pub fn reply_reference_message_id(&self, id: &str) -> Option<String> {
        if self.message(id).is_some() {
            return Some(id.to_string());
        }
        self.delivery(id).map(|d| s(d, "messageId").to_string())
    }

    /// `#answeredRequestOf(agentId, { replyToMessageId })`.
    fn answered_request_of(&self, agent_id: &str, reply_to_message_id: &str) -> Option<&Value> {
        self.message(reply_to_message_id).filter(|request| sender_agent(request) == Some(agent_id) && !no_reply(request))
    }

    /// `answersRequestOf(agentId, messageId)`.
    pub fn answers_request_of(&self, agent_id: &str, message_id: &str) -> bool {
        self.message(message_id).is_some_and(|reply| {
            is_answer(reply) && self.answered_request_of(agent_id, reply_to(reply).unwrap_or("")).is_some()
        })
    }

    /// `followsUpOwnAnswer(delivery)` of a `QueueDelivery`.
    pub fn follows_up_own_answer(&self, delivery: &Value) -> bool {
        let sender = delivery.get("sender").unwrap_or(&Value::Null);
        let Some(replied_id) = truthy_str(delivery, "replyToMessageId") else { return false };
        if s(sender, "kind") != "agent" || delivery.get("expectsReply") != Some(&Value::Bool(false)) {
            return false;
        }
        self.message(replied_id)
            .is_some_and(|replied| is_answer(replied) && sender_agent(replied) == str_of(delivery, "recipientAgentId"))
    }

    /// `expectsReply(messageId)`.
    pub fn expects_reply(&self, message_id: &str) -> bool {
        !self.message(message_id).is_some_and(no_reply)
    }

    /// `senderMember(messageId)`.
    pub fn sender_member(&self, message_id: &str) -> Option<Value> {
        self.message(message_id).and_then(|m| m.get("senderMember")).cloned()
    }

    /// `requesterIds(messageId)`.
    pub fn requester_ids(&self, message_id: &str) -> Vec<String> {
        self.message(message_id).map(|m| strings_of(m, "requesterIds")).unwrap_or_default()
    }

    /// The carried audience of an agent message (`None`: no record, as after a restart).
    pub fn audience_ids(&self, message_id: &str) -> Option<Vec<String>> {
        self.audience.get(message_id).cloned()
    }

    /// Forgets the carried audience of one message, as a restart does for all of them.
    pub fn forget_audience(&mut self, message_id: &str) {
        self.audience.remove(message_id);
    }

    /// The carried audience of the agent messages of a task: the union of their records. `None` when the task has no
    /// agent message, or one of them has no record.
    pub fn task_audience_ids(&self, task_id: &str) -> Option<Vec<String>> {
        let mut ids: Vec<String> = Vec::new();
        let mut found = false;
        for message in &self.state.messages {
            if str_of(message, "taskId") != Some(task_id) || sender_kind(message) != "agent" {
                continue;
            }
            found = true;
            for id in self.audience.get(s(message, "id"))? {
                if !ids.contains(id) {
                    ids.push(id.clone());
                }
            }
        }
        found.then_some(ids)
    }

    /// `hasReplyFrom(agentId, messageId)`.
    pub fn has_reply_from(&self, agent_id: &str, message_id: &str) -> bool {
        self.state.messages.iter().any(|m| sender_agent(m) == Some(agent_id) && reply_to(m) == Some(message_id))
    }

    /// `hasOwnReplyFrom(deliveryId)`.
    pub fn has_own_reply_from(&self, delivery_id: &str) -> bool {
        let Some(delivery) = self.delivery(delivery_id) else { return false };
        let Some(turn) = truthy_str(delivery, "turnId") else { return false };
        let replies: HashSet<&str> = self
            .state
            .messages
            .iter()
            .filter(|m| sender_agent(m) == Some(s(delivery, "recipientAgentId")) && reply_to(m) == Some(s(delivery, "messageId")))
            .map(|m| s(m, "id"))
            .collect();
        if replies.is_empty() {
            return false;
        }
        let mut turns: HashSet<String> = previous_turn_ids(delivery).into_iter().collect();
        turns.insert(turn.to_string());
        self.state.idempotency_entries().into_iter().any(|(key, message_id)| {
            let parts: Vec<&str> = key.split(':').collect();
            let second_last = if parts.len() >= 2 { parts[parts.len() - 2] } else { "" };
            replies.contains(message_id)
                && !key.starts_with(AUTO_RESULT_KEY_PREFIX)
                && !key.starts_with(FAILED_REQUEST_KEY_PREFIX)
                && turns.contains(second_last)
        })
    }

    /// `answersHandledRequest(deliveryId)`.
    pub fn answers_handled_request(&self, delivery_id: &str) -> bool {
        let Some(delivery) = self.delivery(delivery_id) else { return false };
        let msgs = self.msgs();
        let Some(reply) = msgs.get(s(delivery, "messageId")).copied().filter(|r| is_answer(r)) else { return false };
        let deliveries = self.deliveries_for(s(delivery, "recipientAgentId"));
        let Some(position) = deliveries.iter().position(|d| std::ptr::eq(*d, delivery)) else { return false };
        if position == 0 {
            return false;
        }
        let notes = self.failed_request_note_ids();
        deliveries[..position].iter().any(|earlier| {
            if status(earlier) != "completed" || turn_is_null(earlier) || earlier.get("turnId") == delivery.get("turnId") {
                return false;
            }
            msgs.get(s(earlier, "messageId")).is_some_and(|answer| {
                is_answer(answer)
                    && !notes.contains(s(answer, "id"))
                    && sender_agent(answer) == sender_agent(reply)
                    && answer.get("replyToMessageId") == reply.get("replyToMessageId")
            })
        })
    }

    fn failed_request_note_ids(&self) -> HashSet<String> {
        self.state
            .idempotency_entries()
            .into_iter()
            .filter(|(key, _)| key.starts_with(FAILED_REQUEST_KEY_PREFIX))
            .map(|(_, id)| id.to_string())
            .collect()
    }

    /// `hasSentResultFor(deliveryId)`.
    pub fn has_sent_result_for(&self, delivery_id: &str) -> bool {
        let Some(delivery) = self.delivery(delivery_id) else { return false };
        let Some(turn) = truthy_str(delivery, "turnId") else { return false };
        std::iter::once(turn.to_string()).chain(previous_turn_ids(delivery)).any(|turn| {
            self.idempotency_has(&format!("{AUTO_RESULT_KEY_PREFIX}{turn}:{}", s(delivery, "messageId")))
        })
    }

    /// `hasAgentMessageFromTurnTo(agentId, turnId, recipientAgentId, turnRequestIds)`.
    pub fn has_agent_message_from_turn_to(&self, agent_id: &str, turn_id: &str, recipient: &str, turn_requests: &HashSet<String>) -> bool {
        self.agent_message_from_turn_to(agent_id, turn_id, recipient, turn_requests, |_| true)
    }

    /// `hasAgentReplyOrRequestFromTurnTo(agentId, turnId, recipientAgentId, turnRequestIds)`.
    pub fn has_agent_reply_or_request_from_turn_to(
        &self,
        agent_id: &str,
        turn_id: &str,
        recipient: &str,
        turn_requests: &HashSet<String>,
    ) -> bool {
        self.agent_message_from_turn_to(agent_id, turn_id, recipient, turn_requests, |m| {
            m.get("replyToMessageId") != Some(&Value::Null) || !no_reply(m)
        })
    }

    fn agent_message_from_turn_to(
        &self,
        agent_id: &str,
        turn_id: &str,
        recipient: &str,
        turn_requests: &HashSet<String>,
        counts: impl Fn(&Value) -> bool,
    ) -> bool {
        let turns = self.source_turn_ids();
        self.state.messages.iter().any(|message| {
            if sender_agent(message) != Some(agent_id) {
                return false;
            }
            if turns.get(s(message, "id")).cloned().flatten().as_deref() != Some(turn_id) || !counts(message) {
                return false;
            }
            if reply_to(message).is_some_and(|r| turn_requests.contains(r)) {
                return false;
            }
            self.state.deliveries.iter().any(|d| s(d, "messageId") == s(message, "id") && s(d, "recipientAgentId") == recipient)
        })
    }

    /// `hasRequestFromTurn(agentId, turnId)`.
    pub fn has_request_from_turn(&self, agent_id: &str, turn_id: &str) -> bool {
        let turns = self.source_turn_ids();
        self.state.messages.iter().any(|m| {
            sender_agent(m) == Some(agent_id)
                && !no_reply(m)
                && turns.get(s(m, "id")).cloned().flatten().as_deref() == Some(turn_id)
        })
    }

    /// `routineDeliveryOfRequest(agentId, requestMessageId)`.
    pub fn routine_delivery_of_request(&self, agent_id: &str, request_id: &str) -> AgentResult<Option<Value>> {
        let Some(request) = self.message(request_id).filter(|r| sender_agent(r) == Some(agent_id)) else { return Ok(None) };
        let Some(turn) = self.source_turn_ids().get(s(request, "id")).cloned().flatten().filter(|t| !t.is_empty()) else {
            return Ok(None);
        };
        self.state
            .deliveries
            .iter()
            .find(|c| {
                s(c, "recipientAgentId") == agent_id
                    && (str_of(c, "turnId") == Some(turn.as_str()) || previous_turn_ids(c).contains(&turn))
                    && self.message(s(c, "messageId")).is_some_and(|m| sender_kind(m) == "routine")
            })
            .map(|d| self.context(d, None, None))
            .transpose()
    }

    /// `routineRunTurns(deliveryId)`: `{ turnIds, waiting }`.
    pub fn routine_run_turns(&self, delivery_id: &str) -> Option<(Vec<String>, bool)> {
        let start = self.delivery(delivery_id)?;
        let start_turn = truthy_str(start, "turnId")?;
        let agent_id = s(start, "recipientAgentId");
        let source = self.source_turn_ids();
        let turn_of = |id: &str| source.get(id).cloned().flatten();
        let mut deliveries_of: HashMap<&str, Vec<&Value>> = HashMap::new();
        for delivery in &self.state.deliveries {
            deliveries_of.entry(s(delivery, "messageId")).or_default().push(delivery);
        }
        let mut answers_to: HashMap<&str, Vec<&Value>> = HashMap::new();
        let mut updates_from: HashMap<String, Vec<&Value>> = HashMap::new();
        for message in &self.state.messages {
            if is_answer(message) {
                answers_to.entry(reply_to(message).unwrap_or("")).or_default().push(message);
            }
            if let (Some(sender), Some(turn)) = (sender_agent(message), turn_of(s(message, "id")).filter(|t| !t.is_empty()))
                && no_reply(message)
            {
                updates_from.entry(format!("{sender}:{turn}")).or_default().push(message);
            }
        }
        let mut read: Vec<(String, String)> = Vec::new();
        let mut turns: HashSet<String> = std::iter::once(start_turn.to_string()).chain(previous_turn_ids(start)).collect();
        let mut checked: HashSet<&str> = HashSet::new();
        let mut waiting = false;
        let mut found = true;
        let empty: Vec<&Value> = Vec::new();
        while found {
            found = false;
            for request in &self.state.messages {
                if checked.contains(s(request, "id")) || sender_agent(request) != Some(agent_id) {
                    continue;
                }
                if no_reply(request) || !turns.contains(turn_of(s(request, "id")).as_deref().unwrap_or("")) {
                    continue;
                }
                checked.insert(s(request, "id"));
                found = true;
                for sent in deliveries_of.get(s(request, "id")).unwrap_or(&empty) {
                    if s(sent, "recipientAgentId") == agent_id {
                        continue;
                    }
                    let teammate = s(sent, "recipientAgentId");
                    let teammate_turns: Vec<String> = match truthy_str(sent, "turnId") {
                        Some(turn) => std::iter::once(turn.to_string()).chain(previous_turn_ids(sent)).collect(),
                        None => Vec::new(),
                    };
                    let mut answers: Vec<&Value> = Vec::new();
                    for answer in answers_to.get(s(request, "id")).unwrap_or(&empty) {
                        if sender_agent(answer) == Some(teammate) {
                            add_unique(&mut answers, answer);
                        }
                    }
                    for turn in &teammate_turns {
                        for update in updates_from.get(&format!("{teammate}:{turn}")).unwrap_or(&empty) {
                            if deliveries_of.get(s(update, "id")).is_some_and(|ds| ds.iter().any(|d| s(d, "recipientAgentId") == agent_id)) {
                                add_unique(&mut answers, update);
                            }
                        }
                    }
                    if answers.is_empty() && (is_active(sent) || status(sent) == "completed") {
                        waiting = true;
                    }
                    for answer in answers {
                        for delivery in deliveries_of.get(s(answer, "id")).unwrap_or(&empty) {
                            if s(delivery, "recipientAgentId") != agent_id {
                                continue;
                            }
                            if is_active(delivery) {
                                waiting = true;
                            }
                            let Some(turn) = truthy_str(delivery, "turnId") else { continue };
                            if status(delivery) != "completed" || turns.contains(turn) || delivery.get("steeredAt").is_some() {
                                continue;
                            }
                            turns.insert(turn.to_string());
                            for previous in previous_turn_ids(delivery) {
                                turns.insert(previous);
                            }
                            read.push((turn.to_string(), s(delivery, "createdAt").to_string()));
                        }
                    }
                }
            }
        }
        read.sort_by(|first, second| super::state::locale_compare(&second.1, &first.1));
        let mut turn_ids: Vec<String> = read.into_iter().map(|(turn, _)| turn).collect();
        turn_ids.push(start_turn.to_string());
        Some((turn_ids, waiting))
    }

    // ---------- unfinished work ----------

    /// `hasUnfinishedDelivery(agentId)`.
    pub fn has_unfinished_delivery(&self, agent_id: &str) -> bool {
        self.state.deliveries.iter().any(|d| s(d, "recipientAgentId") == agent_id && is_active(d))
    }

    /// `hasUnfinishedDeliveryOutsideTasks(agentId, includeChannels, exceptQueued, includeMessaging)`.
    pub fn has_unfinished_delivery_outside_tasks(
        &self,
        agent_id: &str,
        include_channels: bool,
        except_queued: &[String],
        include_messaging: bool,
    ) -> bool {
        let msgs = self.msgs();
        self.state.deliveries.iter().any(|d| {
            if s(d, "recipientAgentId") != agent_id || !is_active(d) {
                return false;
            }
            if status(d) == "queued" && except_queued.iter().any(|id| id == s(d, "id")) {
                return false;
            }
            let lane = self.lane_of(d, Some(&msgs));
            lane.is_none()
                || (include_messaging && lane.as_deref() == Some(MESSAGING_LANE))
                || (include_channels && lane_channel_id(lane.as_deref()).is_some())
        })
    }

    /// The open deliveries (queued, starting, running) of the chats of people, for the access end of project sharing:
    /// which member or members asked for each. Deliveries of channels, chat apps and routines are left out.
    pub fn access_end_deliveries(&self) -> Vec<EndDelivery> {
        let mut rows = Vec::new();
        let open: Vec<&Value> = self.state.deliveries.iter().filter(|d| matches!(status(d), "queued" | "starting" | "running")).collect();
        if open.is_empty() {
            return rows;
        }
        let msgs = self.msgs();
        for delivery in open {
            let Some(message) = self.message_of(delivery, Some(&msgs)) else { continue };
            if truthy(message, "channelId") || truthy(message, "messaging") {
                continue;
            }
            let people: Vec<String> = match sender_kind(message) {
                "user" => message
                    .get("senderMember")
                    .and_then(|member| member.get("id"))
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty())
                    .map(|id| vec![id.to_string()])
                    .unwrap_or_default(),
                "agent" => strings_of(message, "requesterIds"),
                _ => Vec::new(),
            };
            rows.push(EndDelivery {
                id: s(delivery, "id").to_string(),
                agent_id: s(delivery, "recipientAgentId").to_string(),
                queued: status(delivery) == "queued",
                turn_id: str_of(delivery, "turnId").filter(|turn| !turn.is_empty()).map(str::to_string),
                task_id: truthy_str(message, "taskId").map(str::to_string),
                people,
            });
        }
        rows
    }

    pub fn channel_deliveries(&self) -> Vec<EndDelivery> {
        let msgs = self.msgs();
        self.state
            .deliveries
            .iter()
            .filter(|delivery| matches!(status(delivery), "starting" | "running"))
            .filter(|delivery| self.message_of(delivery, Some(&msgs)).is_some_and(|message| truthy(message, "channelId")))
            .map(|delivery| EndDelivery {
                id: s(delivery, "id").to_string(),
                agent_id: s(delivery, "recipientAgentId").to_string(),
                queued: false,
                turn_id: str_of(delivery, "turnId").filter(|turn| !turn.is_empty()).map(str::to_string),
                task_id: None,
                people: Vec::new(),
            })
            .collect()
    }

    /// `hasQueuedDelivery(agentId)`.
    pub fn has_queued_delivery(&self, agent_id: &str) -> bool {
        self.state.deliveries.iter().any(|d| s(d, "recipientAgentId") == agent_id && status(d) == "queued")
    }

    pub fn has_queued_restart_work(&self, agent_id: &str) -> bool {
        self.state.deliveries.iter().any(|d| {
            s(d, "recipientAgentId") == agent_id
                && status(d) == "queued"
                && (s(d, "messageId").starts_with(crate::restart_resume::MESSAGE_PREFIX)
                    || self.state.idempotency_get(&format!("{}{}", super::store::RESTARTED_RESULT_KEY_PREFIX, s(d, "id"))).is_some())
        })
    }

    /// `hasStartedDelivery(agentId)`.
    pub fn has_started_delivery(&self, agent_id: &str) -> bool {
        self.state
            .deliveries
            .iter()
            .any(|d| s(d, "recipientAgentId") == agent_id && matches!(status(d), "starting" | "running"))
    }

    /// `unresolvedDeliveries()`.
    pub fn unresolved_deliveries(&self) -> AgentResult<Vec<Value>> {
        let found: Vec<&Value> = self.state.deliveries.iter().filter(|d| matches!(status(d), "starting" | "running")).collect();
        self.contexts(&found)
    }

    // ---------- stored files ----------

    /// `#fileRecords()`: every message file, then the generated files.
    pub(super) fn file_records(&self) -> Vec<&Value> {
        let mut records: Vec<&Value> = self.state.messages.iter().flat_map(message_files).collect();
        records.extend(self.state.generated_attachments.iter());
        records
    }

    /// `attachmentOwners(id)`: the agents and the channels whose chats have the file. The file of a channel counts for
    /// its sender and the channel; the agents that only received it there are reached through the channel.
    pub fn attachment_owners(&self, id: &str) -> (Vec<String>, Vec<String>) {
        let (mut agents, mut channels): (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
        let add = |list: &mut Vec<String>, id: &str| {
            if !id.is_empty() && !list.iter().any(|known| known == id) {
                list.push(id.to_string());
            }
        };
        for message in self.state.messages.iter().filter(|message| message_files(message).iter().any(|file| s(file, "id") == id)) {
            let sender = sender_agent(message);
            if let Some(agent) = sender {
                add(&mut agents, agent);
            }
            match message.get("channelId").and_then(Value::as_str) {
                // The channel does not show the message of an agent that the member cannot see.
                Some(channel) if sender.is_none() => add(&mut channels, channel),
                Some(_) => {}
                None => {
                    for delivery in self.state.deliveries.iter().filter(|d| s(d, "messageId") == s(message, "id")) {
                        add(&mut agents, s(delivery, "recipientAgentId"));
                    }
                }
            }
        }
        for file in self.state.generated_attachments.iter().filter(|file| s(file, "id") == id) {
            add(&mut agents, s(file, "ownerAgentId"));
        }
        (agents, channels)
    }

    /// The chats that have the file, for the access of a member who reads only some chats. A message that a person sent
    /// counts for the chat of each recipient (its thread, or the main chat); a generated file counts for the thread that
    /// made it. A file of an agent message, a channel or a chat app has no entry: it stays closed for a limited member.
    pub fn attachment_chats(&self, id: &str) -> Vec<FileChat> {
        let mut chats: Vec<FileChat> = Vec::new();
        for message in self.state.messages.iter().filter(|message| message_files(message).iter().any(|file| s(file, "id") == id)) {
            if sender_kind(message) != "user" || truthy(message, "channelId") || truthy(message, "messaging") {
                continue;
            }
            for delivery in self.state.deliveries.iter().filter(|d| s(d, "messageId") == s(message, "id")) {
                chats.push(FileChat {
                    agent_id: s(delivery, "recipientAgentId").to_string(),
                    task_id: truthy_str(message, "taskId").map(str::to_string),
                    thread_id: None,
                });
            }
        }
        for file in self.state.generated_attachments.iter().filter(|file| s(file, "id") == id) {
            if let Some(thread) = truthy_str(file, "ownerThreadId") {
                chats.push(FileChat { agent_id: s(file, "ownerAgentId").to_string(), task_id: None, thread_id: Some(thread.to_string()) });
            }
        }
        chats
    }

    /// The channel messages `(channelId, messageId)` that hold the file, whoever sent them (the people of a chat read
    /// their files, nobody else does).
    pub fn attachment_channel_messages(&self, id: &str) -> Vec<(String, String)> {
        self.state
            .messages
            .iter()
            .filter(|message| message_files(message).iter().any(|file| s(file, "id") == id))
            .filter_map(|message| Some((message.get("channelId").and_then(Value::as_str)?.to_string(), s(message, "id").to_string())))
            .collect()
    }

    /// `listStoredFiles()`.
    pub fn list_stored_files(&self) -> Vec<Value> {
        let mut first_recipient: HashMap<&str, &str> = HashMap::new();
        for delivery in &self.state.deliveries {
            first_recipient.entry(s(delivery, "messageId")).or_insert(s(delivery, "recipientAgentId"));
        }
        let mut files = Vec::new();
        for message in &self.state.messages {
            let agent = sender_agent(message).or_else(|| first_recipient.get(s(message, "id")).copied());
            for attachment in message_files(message) {
                if truthy(attachment, "deletedAt") {
                    continue;
                }
                files.push(json!({
                    "attachment": to_attachment_summary(attachment),
                    "path": attachment.get("path"),
                    "source": "attachment",
                    "messageId": s(message, "id"),
                    "agentId": agent,
                    "createdAt": message.get("createdAt"),
                }));
            }
        }
        for attachment in &self.state.generated_attachments {
            if truthy(attachment, "deletedAt") {
                continue;
            }
            files.push(json!({
                "attachment": to_attachment_summary(attachment),
                "path": attachment.get("path"),
                "source": "generated",
                "messageId": null,
                "agentId": attachment.get("ownerAgentId").cloned().unwrap_or(Value::Null),
                "createdAt": null,
            }));
        }
        files
    }

    fn staged(&self, id: &str) -> Option<&Value> {
        self.staged_generated.iter().find(|a| s(a, "id") == id)
    }

    /// `attachmentSha256(attachmentId)`.
    pub fn attachment_sha256(&self, attachment_id: &str) -> Option<String> {
        self.attachment_field(attachment_id, "sha256")
    }

    /// `attachmentPath(attachmentId)`.
    pub fn attachment_path(&self, attachment_id: &str) -> Option<String> {
        self.attachment_field(attachment_id, "path")
    }

    fn attachment_field(&self, attachment_id: &str, key: &str) -> Option<String> {
        if let Some(staged) = self.staged(attachment_id) {
            return str_of(staged, key).map(str::to_string);
        }
        self.file_records()
            .into_iter()
            .find(|r| s(r, "id") == attachment_id && !truthy(r, "deletedAt"))
            .and_then(|r| str_of(r, key))
            .map(str::to_string)
    }

    /// The keys of the idempotency entries in JavaScript's order (tests).
    pub fn idempotency_keys(&self) -> Vec<String> {
        js_keys(&self.state.idempotency).into_iter().cloned().collect()
    }
}

/// `delivery.turnId === failedTurns.get(agentId)` (`undefined` when the agent has no failed turn).
fn same_failed_turn(delivery: &Value, failed: Option<&String>) -> bool {
    match (delivery.get("turnId"), failed) {
        (None, None) => true,
        (Some(Value::String(turn)), Some(failed)) => turn == failed,
        _ => false,
    }
}

fn js_min(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() { f64::NAN } else { a.min(b) }
}

fn js_max(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() { f64::NAN } else { a.max(b) }
}

/// Adds `message` to `answers` once (the same object).
fn add_unique<'a>(answers: &mut Vec<&'a Value>, message: &'a Value) {
    if !answers.iter().any(|known| std::ptr::eq(*known, message)) {
        answers.push(message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_origins_flip_the_last_eight_hex_digits() {
        assert_eq!(run_id_origins("abc"), vec!["abc".to_string()]);
        let origins = run_id_origins("x-0000000f");
        assert_eq!(origins.len(), 17);
        assert_eq!(origins[1], "x-0000000e");
        assert_eq!(origins[16], "x-0000001f");
    }
}
