//! `MailboxStore` (`src/backend/mailbox-store.ts`): the state, its write to the database (`#persist`), the records
//! that callers get (`#context`, `#publicDelivery`, `#receipt`) and the synchronous changes (turn marks, queue edits,
//! steering, reactions). The queries are in [`super::queries`]; the changes that wait for files in [`super::ops`].
//!
//! A change that fails to persist is undone where TypeScript undoes it, and stays where TypeScript keeps it (an
//! `#updateDeliveryEffect` keeps its change in memory). The unsaved row ids stay in `changes` until a write that this
//! store owns (no outer transaction) succeeds, as in TypeScript.
use super::files::AttachmentFiles;
use super::gate::MailboxDeliveryGate;
use super::names::to_attachment_summary;
use super::state::{
    StoredState, assign, compare_queue_order, delete, has, js_keys, js_truthy, locale_compare,
    normalize_stored_state, read_stored_mailbox_state, reaction_row_key, s, sender_agent, set,
    status, str_of, truthy, truthy_str, waits_for_plan,
};
use crate::error::{AgentError, AgentResult};
use crate::files::random_uuid;
use crate::store::StoreDb;
use crate::texts::{Param, text, text_with};
use codebot_db::mailbox_projection;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

pub const MAILBOX_CONVERSATION_MESSAGE_LIMIT: usize = 100;
pub const QUEUE_EDIT_HOLD_MS: i64 = 10 * 60_000;
pub const MAX_ATTACHMENTS: usize = 10;
pub const DRAFT_ATTACHMENTS_LIMIT: usize = 50;
pub const MESSAGE_RECIPIENTS_LIMIT: usize = 32;
pub const IDENTIFIER_LIMIT: usize = 128;
pub const MESSAGE_TEXT_LIMIT: usize = 100_000;
pub const FAILED_REQUEST_REASON_LIMIT: usize = 2_000;
pub const FAILED_REQUEST_KEY_PREFIX: &str = "failed-request:";
pub const AUTO_RESULT_KEY_PREFIX: &str = "auto-result:";
pub const RESTARTED_RESULT_KEY_PREFIX: &str = "restarted-result:";
pub const RESTARTED_TURN_KEY_PREFIX: &str = "restarted-turn:";
const CHANNEL_LANE_PREFIX: &str = "\u{1}channel:";
pub const MESSAGING_LANE: &str = "\u{1}messaging";

/// `channelLane(channelId)`.
pub fn channel_lane(channel_id: &str) -> String {
    format!("{CHANNEL_LANE_PREFIX}{channel_id}")
}

/// `laneChannelId(lane)`.
pub fn lane_channel_id(lane: Option<&str>) -> Option<&str> {
    lane.and_then(|lane| lane.strip_prefix(CHANNEL_LANE_PREFIX))
}

/// `new QueueEditRejectedError(message)`.
pub fn queue_edit_rejected(message: &str) -> AgentError {
    AgentError::new(format!("Queue edit rejected: {message}"))
}

/// A `Set<string>` of row ids, in insertion order.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct KeySet {
    items: Vec<String>,
    seen: HashSet<String>,
}

impl KeySet {
    pub fn add(&mut self, key: &str) {
        if self.seen.insert(key.to_string()) {
            self.items.push(key.to_string());
        }
    }

    pub fn remove(&mut self, key: &str) {
        if self.seen.remove(key) {
            self.items.retain(|item| item != key);
        }
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.seen.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn contains(&self, key: &str) -> bool {
        self.seen.contains(key)
    }

    fn to_value(&self) -> Value {
        Value::Array(self.items.iter().cloned().map(Value::String).collect())
    }
}

/// `#changes`: the rows to write at the next persist.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Changes {
    pub message_ids: KeySet,
    pub delivery_ids: KeySet,
    pub draft_ids: KeySet,
    pub generated_attachment_ids: KeySet,
    pub reaction_keys: KeySet,
}

impl Changes {
    pub fn to_value(&self) -> Value {
        json!({
            "messageIds": self.message_ids.to_value(),
            "deliveryIds": self.delivery_ids.to_value(),
            "draftIds": self.draft_ids.to_value(),
            "generatedAttachmentIds": self.generated_attachment_ids.to_value(),
            "reactionKeys": self.reaction_keys.to_value(),
        })
    }

    pub fn clear(&mut self) {
        self.message_ids.clear();
        self.delivery_ids.clear();
        self.draft_ids.clear();
        self.generated_attachment_ids.clear();
        self.reaction_keys.clear();
    }

    pub fn any(&self) -> bool {
        !(self.message_ids.is_empty()
            && self.delivery_ids.is_empty()
            && self.draft_ids.is_empty()
            && self.generated_attachment_ids.is_empty()
            && self.reaction_keys.is_empty())
    }
}

/// A probe that the service sets (`useMessagingLane`, `useTaskRunsInProvider`). It runs while the mailbox is held:
/// it must not call the mailbox.
pub type Probe = Arc<dyn Fn(&str, &str) -> bool + Send + Sync>;
/// `Date.now()` (a test may give its own).
pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// `redactText` of the app (the secrets that the app registered).
pub type Redact = Arc<dyn Fn(&str) -> String + Send + Sync>;

#[derive(Debug, Clone, PartialEq)]
pub struct EditHold {
    pub edit_id: String,
    pub started_at: i64,
}

/// The queued positions of `#queuedPositions` (delivery id -> position).
pub type Positions = HashMap<String, usize>;
/// `#messagesById()`: a later message with the same id wins, as in a `Map`.
pub type Msgs<'a> = HashMap<&'a str, &'a Value>;

pub struct MailboxStore {
    pub(super) state: StoredState,
    pub(super) changes: Changes,
    pub(super) queue_updates: HashSet<String>,
    pub(super) edit_holds: HashMap<String, EditHold>,
    pub(super) gate: MailboxDeliveryGate,
    /// `#stagedGeneratedAttachments`, in insertion order.
    pub(super) staged_generated: Vec<Value>,
    pub(super) files: AttachmentFiles,
    pub(super) state_path: std::path::PathBuf,
    pub(super) initialized: bool,
    /// The carried audience of project sharing: `messageId -> member ids`, for the agent messages that have an open
    /// delivery. In memory only, never in the stored state or in an event.
    pub(super) audience: HashMap<String, Vec<String>>,
    uses_messaging_lane: Probe,
    task_runs_in_provider: Probe,
    redact: Redact,
    /// The identity of the idempotency object (a new object: a new identity) and `#idempotencyRevision`.
    idempotency_identity: u64,
    idempotency_revision: u64,
    saved_idempotency: Option<(u64, u64)>,
    db: StoreDb,
    clock: Clock,
}

fn missing_message(id: &str) -> AgentError {
    AgentError::new(format!("Mailbox message is missing: {id}"))
}

/// `[...new Set(items)]`.
pub fn dedupe(items: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    items.into_iter().filter(|item| seen.insert(item.clone())).collect()
}

fn strings_value(items: &[String]) -> Value {
    Value::Array(items.iter().cloned().map(Value::String).collect())
}

/// `queueSaveHash(text, keepAttachmentIds, attachmentDraftIds)`.
pub fn queue_save_hash(text: &str, keep: &[String], drafts: &[String]) -> String {
    use sha2::{Digest, Sha256};
    let body = json!([text, keep, drafts]).to_string();
    Sha256::digest(body.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

/// `recordFinishedQueueEdit(delivery, editId, outcome)`.
pub(super) fn record_finished_queue_edit(delivery: &mut Value, edit_id: &str, outcome: Value) {
    let mut outcomes = delivery.get("finishedEditOutcomes").and_then(Value::as_object).cloned().unwrap_or_default();
    outcomes.insert(edit_id.to_string(), outcome);
    set(delivery, "finishedEditOutcomes", Value::Object(outcomes));
}

/// The value of a key before a change, to put back on failure (`undefined`: the key goes).
fn put_back(record: &mut Value, key: &str, previous: Option<Value>) {
    match previous {
        Some(value) => set(record, key, value),
        None => delete(record, key),
    }
}

impl MailboxStore {
    pub fn new(files: AttachmentFiles, user_data: &std::path::Path, db: StoreDb) -> Self {
        Self {
            state: StoredState::default(),
            changes: Changes::default(),
            queue_updates: HashSet::new(),
            edit_holds: HashMap::new(),
            gate: MailboxDeliveryGate::default(),
            staged_generated: Vec::new(),
            files,
            state_path: user_data.join("mailbox.json"),
            initialized: false,
            audience: HashMap::new(),
            uses_messaging_lane: Arc::new(|_, _| true),
            task_runs_in_provider: Arc::new(|_, _| false),
            redact: Arc::new(codebot_runtime::redaction::redact_text),
            idempotency_identity: 0,
            idempotency_revision: 0,
            saved_idempotency: None,
            db,
            clock: Arc::new(codebot_db::schema::now_millis),
        }
    }

    /// A test clock for `Date.now()` and the ISO times.
    pub fn set_clock(&mut self, clock: Clock) {
        self.clock = clock;
    }

    pub(super) fn now_ms(&self) -> i64 {
        (self.clock)()
    }

    /// `new Date().toISOString()`.
    pub(super) fn now_iso(&self) -> String {
        codebot_db::schema::iso_from_millis(self.now_ms())
    }

    pub(super) fn db(&self) -> &StoreDb {
        &self.db
    }

    /// The state (read only; tests and the replays).
    pub fn state(&self) -> &StoredState {
        &self.state
    }

    pub fn changes(&self) -> &Changes {
        &self.changes
    }

    // ---------- the state as a whole ----------

    /// `this.#state = next` with a new idempotency object.
    pub(super) fn replace_state(&mut self, next: StoredState) {
        self.state = next;
        self.idempotency_identity += 1;
    }

    /// `this.#state.idempotency = Object.fromEntries(...)`.
    pub(super) fn replace_idempotency(&mut self, keep: impl Fn(&str, &str) -> bool) {
        let mut next = Map::new();
        for key in js_keys(&self.state.idempotency) {
            let value = &self.state.idempotency[key.as_str()];
            if keep(key, value.as_str().unwrap_or("")) {
                next.insert(key.clone(), value.clone());
            }
        }
        self.state.idempotency = next;
        self.idempotency_identity += 1;
    }

    /// `#idempotencyChanged()`.
    pub(super) fn idempotency_changed(&mut self) {
        self.idempotency_revision += 1;
    }

    /// `#rememberIdempotencyKey(key, messageId)`.
    pub(super) fn remember_idempotency_key(&mut self, key: &str, message_id: &str) {
        self.state.idempotency.insert(key.to_string(), json!(message_id));
        self.idempotency_changed();
    }

    /// `#forgetIdempotencyKeysOf(messageIds)`.
    pub(super) fn forget_idempotency_keys_of(&mut self, message_ids: &HashSet<String>) {
        self.state.idempotency.retain(|_, value| !value.as_str().is_some_and(|id| message_ids.contains(id)));
        self.idempotency_changed();
    }

    /// `#persist(eventType, commandId, fileDeletions, replaceAll)`.
    pub(super) fn persist(
        &mut self,
        event_type: &str,
        command_id: Option<String>,
        file_deletions: &[String],
        replace_all: bool,
    ) -> AgentResult<()> {
        let command_id = command_id.unwrap_or_else(|| format!("mailbox:{event_type}:{}", random_uuid()));
        let mark = (self.idempotency_identity, self.idempotency_revision);
        let write_idempotency = self.saved_idempotency != Some(mark);
        let input = json!({
            "commandId": command_id,
            "state": self.state.take_value(),
            "changes": self.changes.to_value(),
            "eventType": event_type,
            "fileDeletions": file_deletions,
            "outboxIds": file_deletions.iter().map(|_| random_uuid()).collect::<Vec<_>>(),
            "writeIdempotency": write_idempotency,
            "now": self.now_iso(),
        });
        let written = self.db.with(|db| {
            let owns_transaction = db.connection().is_autocommit();
            let wrote = if replace_all {
                mailbox_projection::replace_mailbox_state(db, &input)?
            } else {
                mailbox_projection::apply_mailbox_changes(db, &input)?
            };
            Ok((wrote, owns_transaction))
        });
        let Value::Object(mut input) = input else { unreachable!("an object") };
        self.state.restore(input.remove("state").unwrap_or(Value::Null));
        let (wrote, owns_transaction) = written?;
        if !wrote || !owns_transaction {
            return Ok(());
        }
        self.saved_idempotency = Some(mark);
        self.changes.clear();
        Ok(())
    }

    /// `this.#persist(eventType)`.
    pub(super) fn persist_event(&mut self, event_type: &str) -> AgentResult<()> {
        self.persist(event_type, None, &[], false)
    }

    /// True when no outer transaction is open (`!this.#database.connection.isTransaction`).
    fn outside_transaction(&self) -> AgentResult<bool> {
        self.db.with(|db| Ok(db.connection().is_autocommit()))
    }

    /// `restorePersistedState()`: the state of the database again (after a failed outer transaction).
    pub fn restore_persisted_state(&mut self) -> AgentResult<()> {
        let stored = self.db.with(|db| mailbox_projection::read_mailbox_state(db.connection()))?;
        let (state, _) = read_stored_mailbox_state(&stored)?;
        self.replace_state(normalize_stored_state(state));
        if self.outside_transaction()? {
            self.changes.clear();
        }
        Ok(())
    }

    // ---------- probes ----------

    /// `useMessagingLane(uses)`.
    pub fn use_messaging_lane(&mut self, uses: Probe) {
        self.uses_messaging_lane = uses;
    }

    /// `inMessagingLane(agentId, linkId)`.
    pub fn in_messaging_lane(&self, agent_id: &str, link_id: &str) -> bool {
        (self.uses_messaging_lane)(agent_id, link_id)
    }

    /// `useTaskRunsInProvider(probe)`.
    pub fn use_task_runs_in_provider(&mut self, probe: Probe) {
        self.task_runs_in_provider = probe;
    }

    /// The `redactText` of the app (the host's redaction registry). It must not call the mailbox.
    pub fn use_redactor(&mut self, redact: Redact) {
        self.redact = redact;
    }

    /// `taskRunsInProvider(agentId, taskId)`.
    pub fn task_runs_in_provider(&self, agent_id: &str, task_id: &str) -> bool {
        (self.task_runs_in_provider)(agent_id, task_id)
    }

    // ---------- lookups ----------

    pub(super) fn msgs(&self) -> Msgs<'_> {
        self.state.messages.iter().map(|message| (s(message, "id"), message)).collect()
    }

    /// `this.#state.messages.find((message) => message.id === id)`.
    pub(super) fn message(&self, id: &str) -> Option<&Value> {
        self.state.messages.iter().find(|message| s(message, "id") == id)
    }

    pub(super) fn delivery_index(&self, id: &str) -> Option<usize> {
        self.state.deliveries.iter().position(|delivery| s(delivery, "id") == id)
    }

    pub(super) fn delivery(&self, id: &str) -> Option<&Value> {
        self.state.deliveries.iter().find(|delivery| s(delivery, "id") == id)
    }

    /// The delivery `id` of `agentId`.
    pub(super) fn agent_delivery_index(&self, agent_id: &str, id: &str) -> Option<usize> {
        self.state
            .deliveries
            .iter()
            .position(|delivery| s(delivery, "id") == id && s(delivery, "recipientAgentId") == agent_id)
    }

    /// `#requireMessage(id, messages)`.
    pub(super) fn require_message<'a>(&'a self, id: &str, msgs: Option<&Msgs<'a>>) -> AgentResult<&'a Value> {
        match msgs {
            Some(msgs) => msgs.get(id).copied(),
            None => self.message(id),
        }
        .ok_or_else(|| missing_message(id))
    }

    pub(super) fn idempotency_has(&self, key: &str) -> bool {
        self.state.idempotency.contains_key(key)
    }

    // ---------- records for callers ----------

    /// `#queuedPositions()`.
    pub fn queued_positions(&self) -> Positions {
        let mut queued: Vec<&Value> =
            self.state.deliveries.iter().filter(|d| status(d) == "queued" && !waits_for_plan(d)).collect();
        queued.sort_by(|a, b| compare_queue_order(a, b));
        let mut counts: HashMap<&str, usize> = HashMap::new();
        let mut positions = Positions::new();
        for delivery in queued {
            let count = counts.entry(s(delivery, "recipientAgentId")).or_insert(0);
            *count += 1;
            positions.insert(s(delivery, "id").to_string(), *count);
        }
        positions
    }

    /// `#queuedPosition(delivery)`.
    fn queued_position(&self, delivery: &Value) -> usize {
        1 + self
            .state
            .deliveries
            .iter()
            .filter(|candidate| {
                status(candidate) == "queued"
                    && !waits_for_plan(candidate)
                    && s(candidate, "recipientAgentId") == s(delivery, "recipientAgentId")
                    && compare_queue_order(candidate, delivery).is_lt()
            })
            .count()
    }

    /// `#publicDelivery(delivery, positions, message)`.
    pub(super) fn public_delivery(&self, delivery: &Value, positions: Option<&Positions>, message: &Value) -> Value {
        let mut public = Map::new();
        for (key, value) in delivery.as_object().into_iter().flatten() {
            if !matches!(
                key.as_str(),
                "editId" | "finishedEditOutcomes" | "steeredAt" | "steerFallback" | "resumeAfterUsageLimit" | "planContinuation"
            ) {
                public.insert(key.clone(), value.clone());
            }
        }
        if waits_for_plan(delivery) {
            public.insert("status".into(), json!("running"));
            let last = delivery
                .get("planContinuation")
                .and_then(|plan| plan.get("turnIds"))
                .and_then(Value::as_array)
                .and_then(|ids| ids.last())
                .cloned()
                .unwrap_or(Value::Null);
            public.insert("turnId".into(), last);
        }
        let public_status = public.get("status").and_then(Value::as_str).unwrap_or("").to_string();
        if let Some(fallback) = delivery.get("steerFallback").filter(|v| js_truthy(Some(v)))
            && status(delivery) == "queued"
        {
            public.insert("steerFallback".into(), fallback.clone());
        }
        public.insert("sender".into(), message.get("sender").cloned().unwrap_or(Value::Null));
        public.insert("text".into(), message.get("text").cloned().unwrap_or(Value::Null));
        public.insert("attachments".into(), summaries(message));
        public.insert("replyToMessageId".into(), message.get("replyToMessageId").cloned().unwrap_or(Value::Null));
        if super::state::no_reply(message) {
            public.insert("expectsReply".into(), json!(false));
        }
        for key in ["peers", "peerHop"] {
            if let Some(value) = message.get(key) {
                public.insert(key.into(), value.clone());
            }
        }
        let position = if public_status == "queued" {
            match positions {
                Some(positions) => positions.get(s(delivery, "id")).map_or(Value::Null, |p| json!(p)),
                None => json!(self.queued_position(delivery)),
            }
        } else {
            Value::Null
        };
        public.insert("position".into(), position);
        public.insert("editing".into(), json!(truthy(delivery, "editId")));
        Value::Object(public)
    }

    /// `#publicDelivery(delivery, positions)` with the message looked up (it throws when the message is missing).
    pub(super) fn public_delivery_of(&self, delivery: &Value, positions: Option<&Positions>) -> AgentResult<Value> {
        let message = self.require_message(s(delivery, "messageId"), None)?;
        Ok(self.public_delivery(delivery, positions, message))
    }

    /// `#context(delivery, positions, messages)`: a `DeliveryContext`.
    pub(super) fn context(&self, delivery: &Value, positions: Option<&Positions>, msgs: Option<&Msgs<'_>>) -> AgentResult<Value> {
        let message = self.require_message(s(delivery, "messageId"), msgs)?;
        let id = s(delivery, "id");
        let restarted = self.idempotency_has(&format!("{RESTARTED_RESULT_KEY_PREFIX}{id}"))
            && !truthy(delivery, "resumeAfterUsageLimit")
            && !truthy(delivery, "planContinuation");
        let prefix = format!("{RESTARTED_TURN_KEY_PREFIX}{id}:");
        let restarted_turn_id = if restarted {
            js_keys(&self.state.idempotency)
                .into_iter()
                .find(|key| key.starts_with(&prefix))
                .map(|key| key[prefix.len()..].to_string())
        } else {
            None
        };
        let mut context = Map::new();
        context.insert("delivery".into(), self.public_delivery(delivery, positions, message));
        for key in ["resumeAfterUsageLimit", "planContinuation"] {
            if let Some(value) = delivery.get(key).filter(|v| js_truthy(Some(v))) {
                context.insert(key.into(), value.clone());
            }
        }
        for key in ["channelId", "senderTaskId", "senderChat"] {
            if let Some(value) = message.get(key).filter(|v| js_truthy(Some(v))) {
                context.insert(key.into(), value.clone());
            }
        }
        if restarted {
            context.insert("restartedResult".into(), json!(true));
        }
        if let Some(turn) = restarted_turn_id.filter(|turn| !turn.is_empty()) {
            context.insert("restartedTurnId".into(), json!(turn));
        }
        let managed: Vec<Value> = super::state::attachments_of(message)
            .iter()
            .map(|attachment| {
                let mut summary = to_attachment_summary(attachment);
                set(&mut summary, "path", attachment.get("path").cloned().unwrap_or(Value::Null));
                summary
            })
            .collect();
        context.insert("managedAttachments".into(), Value::Array(managed));
        Ok(Value::Object(context))
    }

    /// `#contexts(deliveries)`.
    pub(super) fn contexts(&self, deliveries: &[&Value]) -> AgentResult<Vec<Value>> {
        if deliveries.is_empty() {
            return Ok(Vec::new());
        }
        let positions =
            if deliveries.iter().any(|d| status(d) == "queued") { self.queued_positions() } else { Positions::new() };
        let msgs = self.msgs();
        deliveries.iter().map(|delivery| self.context(delivery, Some(&positions), Some(&msgs))).collect()
    }

    /// `#receipt(messageId)`: a `QueuedMessageReceipt`.
    pub(super) fn receipt(&self, message_id: &str) -> AgentResult<Value> {
        let positions = self.queued_positions();
        let mut deliveries = Vec::new();
        for delivery in self.state.deliveries.iter().filter(|d| s(d, "messageId") == message_id) {
            let item = self.public_delivery_of(delivery, Some(&positions))?;
            deliveries.push(json!({
                "id": item.get("id"),
                "recipientAgentId": item.get("recipientAgentId"),
                "status": item.get("status"),
                "position": item.get("position"),
            }));
        }
        Ok(json!({ "messageId": message_id, "deliveries": deliveries }))
    }

    // ---------- idempotency ----------

    /// `forgetIdempotencyKeys(prefix, createdBefore)` (`createdBefore.getTime()` in ms; NaN for an invalid date).
    pub fn forget_idempotency_keys(&mut self, prefix: &str, created_before_ms: f64) {
        let mut created: HashMap<String, Option<i64>> = HashMap::new();
        for message in &self.state.messages {
            created.insert(s(message, "id").to_string(), codebot_runtime::turn_lifecycle::util::date_parse(s(message, "createdAt")));
        }
        self.replace_idempotency(|key, message_id| {
            !key.starts_with(prefix)
                || match created.get(message_id) {
                    None => f64::NEG_INFINITY >= created_before_ms,
                    Some(None) => false,
                    Some(Some(time)) => *time as f64 >= created_before_ms,
                }
        });
        self.idempotency_changed();
    }

    /// `receiptForKey(key)`.
    pub fn receipt_for_key(&self, key: &str) -> AgentResult<Option<Value>> {
        match self.state.idempotency_get(key).filter(|id| !id.is_empty()) {
            Some(message_id) => self.receipt(message_id).map(Some),
            None => Ok(None),
        }
    }

    /// `forgetIdempotencyKey(key)`.
    pub fn forget_idempotency_key(&mut self, key: &str) {
        self.state.idempotency.shift_remove(key);
        self.idempotency_changed();
    }

    pub fn command_message_id(&self, key: &str, run_after_ms: f64) -> Option<String> {
        let (at, message_id) = self.state.idempotency_get(key)?.split_once(':')?;
        (at.parse::<f64>().ok()? >= run_after_ms).then(|| message_id.to_string())
    }

    pub fn note_command(&mut self, prefix: &str, key: &str, message_id: &str, now_ms: f64, run_after_ms: f64) -> AgentResult<()> {
        self.replace_idempotency(|key, value| {
            let at = value.split_once(':').and_then(|(at, _)| at.parse::<f64>().ok());
            !key.starts_with(prefix) || at.is_some_and(|at| at >= run_after_ms)
        });
        self.remember_idempotency_key(key, &format!("{now_ms}:{message_id}"));
        self.persist_event("mailbox.updated")
    }

    /// `taskIdForKey(key)`.
    pub fn task_id_for_key(&self, key: &str) -> Option<String> {
        let message_id = self.state.idempotency_get(key).filter(|id| !id.is_empty())?;
        self.message(message_id).and_then(|message| str_of(message, "taskId")).map(str::to_string)
    }

    /// `deliveryForKey(key)`.
    pub fn delivery_for_key(&self, key: &str) -> AgentResult<Option<Value>> {
        let message_id = self.state.idempotency_get(key);
        match self.state.deliveries.iter().find(|d| Some(s(d, "messageId")) == message_id) {
            Some(delivery) => self.context(delivery, None, None).map(Some),
            None => Ok(None),
        }
    }

    /// `#sourceTurnIds()`: the turn of each message that a turn sent (`<...>:<turnId>:<...>` keys); the first key wins.
    pub(super) fn source_turn_ids(&self) -> HashMap<String, Option<String>> {
        let mut turn_ids: HashMap<String, Option<String>> = HashMap::new();
        for (key, message_id) in self.state.idempotency_entries() {
            if turn_ids.contains_key(message_id) {
                continue;
            }
            let parts: Vec<&str> = key.split(':').collect();
            let turn = (parts.len() >= 3).then(|| parts[parts.len() - 2].to_string());
            turn_ids.insert(message_id.to_string(), turn);
        }
        turn_ids
    }

    // ---------- the delivery gate ----------

    /// `blockAgentDeliveries(agentId)`; [`MailboxStore::release_agent_deliveries`] is the release it returns.
    pub fn block_agent_deliveries(&mut self, agent_id: &str) {
        self.gate.block(agent_id);
    }

    pub fn release_agent_deliveries(&mut self, agent_id: &str) {
        self.gate.release(agent_id);
    }

    /// `prepareDelivery(agentIds)`; [`MailboxStore::validate_delivery`] is the check it returns.
    pub fn prepare_delivery(&self, agent_ids: &[String]) -> AgentResult<super::gate::PreparedDelivery> {
        self.gate.prepare(agent_ids)
    }

    pub fn validate_delivery(&self, prepared: &super::gate::PreparedDelivery) -> AgentResult<()> {
        self.gate.validate(prepared)
    }

    // ---------- delivery changes ----------

    /// `#updateDeliveryEffect(id, allowed, patch)`: the change stays in memory when the write fails.
    pub(super) fn update_delivery(&mut self, id: &str, allowed: &[&str], patch: Map<String, Value>) -> AgentResult<()> {
        let Some(index) = self.delivery_index(id) else {
            return Err(AgentError::new(format!("Unknown delivery: {id}")));
        };
        let delivery = &mut self.state.deliveries[index];
        if !allowed.contains(&status(delivery)) {
            return Ok(());
        }
        assign(delivery, &patch);
        if patch.get("status").and_then(Value::as_str) == Some("queued") {
            delete(delivery, "steeredAt");
        }
        let id = s(delivery, "id").to_string();
        self.changes.delivery_ids.add(&id);
        self.persist_event("delivery.updated")
    }

    /// `#clearSteerFallback(deliveryId)`.
    fn clear_steer_fallback(&mut self, delivery_id: &str) {
        let Some(index) = self.delivery_index(delivery_id) else { return };
        let delivery = &mut self.state.deliveries[index];
        if status(delivery) != "queued" {
            return;
        }
        delete(delivery, "steerFallback");
        let id = s(delivery, "id").to_string();
        self.changes.delivery_ids.add(&id);
    }

    /// `#assertQueueNotUpdating(deliveryId)`.
    pub(super) fn assert_queue_not_updating(&self, delivery_id: &str) -> AgentResult<()> {
        if self.queue_updates.contains(delivery_id) {
            return Err(AgentError::text("error.backend.messageBeingSaved"));
        }
        Ok(())
    }

    /// `#assertQueueNotEditing(deliveryId)`.
    fn assert_queue_not_editing(&self, delivery_id: &str) -> AgentResult<()> {
        self.assert_queue_not_updating(delivery_id)?;
        if self.delivery(delivery_id).is_some_and(|d| truthy(d, "editId")) {
            return Err(AgentError::text("error.backend.messageBeingEdited"));
        }
        Ok(())
    }

    /// `#isHeldByEdit(delivery)`.
    pub(super) fn is_held_by_edit(&self, delivery: &Value) -> bool {
        let Some(edit_id) = truthy_str(delivery, "editId") else { return false };
        self.edit_holds.get(s(delivery, "id")).is_some_and(|hold| {
            hold.edit_id == edit_id && self.now_ms() - hold.started_at < QUEUE_EDIT_HOLD_MS
        })
    }

    /// `#finishCancellation(delivery, cancelDelivery)`.
    pub(super) fn finish_cancellation(&mut self, index: usize, cancel_delivery: bool) -> AgentResult<()> {
        let delivery = &self.state.deliveries[index];
        let edit_id = str_of(delivery, "editId").map(str::to_string);
        let edit_value = delivery.get("editId").cloned();
        let previous_status = delivery.get("status").cloned();
        let previous_outcomes = delivery.get("finishedEditOutcomes").cloned();
        let released: Vec<usize> = match edit_value.as_ref().filter(|v| js_truthy(Some(v))) {
            Some(edit) => self
                .state
                .drafts
                .iter()
                .enumerate()
                .filter(|(_, draft)| draft.get("ownerEditId") == Some(edit))
                .map(|(i, _)| i)
                .collect(),
            None => Vec::new(),
        };
        let previous_retention: Vec<Option<Value>> =
            released.iter().map(|i| self.state.drafts[*i].get("preserveOnRestart").cloned()).collect();
        let delivery = &mut self.state.deliveries[index];
        if cancel_delivery {
            set(delivery, "status", json!("cancelled"));
        }
        if let Some(edit) = edit_id.as_deref().filter(|edit| !edit.is_empty()) {
            record_finished_queue_edit(delivery, edit, json!({ "action": "cancel" }));
        }
        delete(delivery, "editId");
        let delivery_id = s(delivery, "id").to_string();
        for i in &released {
            let draft = &mut self.state.drafts[*i];
            delete(draft, "ownerEditId");
            set(draft, "preserveOnRestart", json!(true));
            let id = s(draft, "id").to_string();
            self.changes.draft_ids.add(&id);
        }
        self.changes.delivery_ids.add(&delivery_id);
        let event = if cancel_delivery { "delivery.cancelled" } else { "delivery.edit-finished" };
        if let Err(error) = self.persist_event(event) {
            let delivery = &mut self.state.deliveries[index];
            put_back(delivery, "status", previous_status);
            put_back(delivery, "editId", edit_value.clone());
            put_back(delivery, "finishedEditOutcomes", previous_outcomes);
            for (position, i) in released.iter().enumerate() {
                let draft = &mut self.state.drafts[*i];
                if let Some(edit) = &edit_value {
                    set(draft, "ownerEditId", edit.clone());
                }
                put_back(draft, "preserveOnRestart", previous_retention[position].clone());
            }
            return Err(error);
        }
        self.edit_holds.remove(&delivery_id);
        Ok(())
    }

    /// `markStarting(deliveryId)`.
    pub fn mark_starting(&mut self, delivery_id: &str) -> AgentResult<()> {
        if let Some(index) = self.delivery_index(delivery_id) {
            let delivery = &self.state.deliveries[index];
            if status(delivery) == "queued" && truthy(delivery, "editId") && !self.is_held_by_edit(delivery) {
                self.finish_cancellation(index, false)?;
            }
        }
        self.assert_queue_not_editing(delivery_id)?;
        self.clear_steer_fallback(delivery_id);
        let patch = json!({ "status": "starting", "error": null });
        self.update_delivery(delivery_id, &["queued"], object(patch))
    }

    /// `markRunning(deliveryId, turnId)`.
    pub fn mark_running(&mut self, delivery_id: &str, turn_id: &str) -> AgentResult<()> {
        let stored = self.delivery(delivery_id);
        let continuation = stored.and_then(|d| d.get("resumeAfterUsageLimit")).filter(|v| js_truthy(Some(v))).cloned();
        let plan = stored.and_then(|d| d.get("planContinuation")).filter(|v| js_truthy(Some(v))).cloned();
        let mut patch = object(json!({ "status": "running", "turnId": turn_id, "error": null }));
        if let Some(mut continuation) = continuation {
            let mut ids = super::state::strings_of(&continuation, "previousTurnIds");
            ids.push(turn_id.to_string());
            set(&mut continuation, "previousTurnIds", strings_value(&dedupe(ids)));
            patch.insert("resumeAfterUsageLimit".into(), continuation);
        }
        if let Some(plan) = plan {
            let mut ids = super::state::strings_of(&plan, "turnIds");
            ids.push(turn_id.to_string());
            patch.insert("planContinuation".into(), json!({ "turnIds": dedupe(ids) }));
        }
        self.update_delivery(delivery_id, &["starting", "running"], patch)
    }

    /// `markTerminal(deliveryId, status, error)`.
    pub fn mark_terminal(&mut self, delivery_id: &str, next: &str, error: Option<&str>) -> AgentResult<()> {
        let answered = next != "completed" && self.answered_request(delivery_id);
        let error = match error {
            Some(error) if !answered => json!((self.redact)(error)),
            _ => Value::Null,
        };
        let patch = json!({ "status": if answered { "completed" } else { next }, "error": error });
        self.update_delivery(delivery_id, &["starting", "running"], object(patch))
    }

    /// `#answeredRequest(deliveryId)`.
    pub(super) fn answered_request(&self, delivery_id: &str) -> bool {
        let Some(delivery) = self.delivery(delivery_id) else { return false };
        let msgs = self.msgs();
        let Some(request) = msgs.get(s(delivery, "messageId")) else { return false };
        if sender_agent(request).is_none() || truthy(request, "channelId") {
            return false;
        }
        self.answered_keys().contains(&format!("{}:{}", s(request, "id"), s(delivery, "recipientAgentId")))
    }

    /// `#answeredKeys()`: `<requestId>:<agentId>` of each answer.
    pub(super) fn answered_keys(&self) -> HashSet<String> {
        self.state
            .messages
            .iter()
            .filter(|message| super::state::is_answer(message))
            .map(|answer| format!("{}:{}", s(answer, "replyToMessageId"), sender_agent(answer).unwrap_or("")))
            .collect()
    }

    /// `cancelNow(agentId, deliveryId)` (and `cancel`).
    pub fn cancel_now(&mut self, agent_id: &str, delivery_id: &str) -> AgentResult<()> {
        self.assert_queue_not_updating(delivery_id)?;
        let Some(index) = self.agent_delivery_index(agent_id, delivery_id) else {
            return Err(AgentError::text("error.backend.queuedMessageNotFound"));
        };
        if status(&self.state.deliveries[index]) != "queued" {
            return Err(AgentError::text("error.backend.cancelQueuedOnly"));
        }
        self.finish_cancellation(index, true)
    }

    // ---------- queue edits ----------

    /// `beginQueueEdit(agentId, deliveryId, editId)`.
    pub fn begin_queue_edit(&mut self, agent_id: &str, delivery_id: &str, edit_id: &str) -> AgentResult<()> {
        self.assert_queue_not_updating(delivery_id)?;
        let index = self.agent_delivery_index(agent_id, delivery_id);
        let Some(index) = index.filter(|i| status(&self.state.deliveries[*i]) == "queued") else {
            return Err(queue_edit_rejected(&text("error.backend.queuedMessageUnavailable")));
        };
        let delivery = &mut self.state.deliveries[index];
        if truthy_str(delivery, "editId").is_some_and(|current| current != edit_id) {
            return Err(queue_edit_rejected(&text("error.backend.editedOnOtherDevice")));
        }
        let previous = delivery.get("editId").cloned();
        set(delivery, "editId", json!(edit_id));
        let id = s(delivery, "id").to_string();
        self.changes.delivery_ids.add(&id);
        if let Err(error) = self.persist_event("delivery.edit-started") {
            put_back(&mut self.state.deliveries[index], "editId", previous);
            return Err(error);
        }
        let started_at = self.now_ms();
        self.edit_holds.insert(id, EditHold { edit_id: edit_id.to_string(), started_at });
        Ok(())
    }

    /// `retainQueueEditAttachments(agentId, deliveryId, editId, draftIds)`.
    pub fn retain_queue_edit_attachments(
        &mut self,
        agent_id: &str,
        delivery_id: &str,
        edit_id: &str,
        draft_ids: &[String],
    ) -> AgentResult<()> {
        self.assert_queue_not_updating(delivery_id)?;
        let usable = self.agent_delivery_index(agent_id, delivery_id).is_some_and(|i| {
            let delivery = &self.state.deliveries[i];
            status(delivery) == "queued" && str_of(delivery, "editId") == Some(edit_id)
        });
        if !usable {
            return Err(queue_edit_rejected(&text("error.backend.editUnavailable")));
        }
        if draft_ids.len() > MAX_ATTACHMENTS || draft_ids.iter().collect::<HashSet<_>>().len() != draft_ids.len() {
            return Err(AgentError::new("Invalid edit attachment count."));
        }
        let mut indexes = Vec::new();
        for id in draft_ids {
            let Some(index) = self.draft_index(id) else {
                return Err(draft_gone(id));
            };
            indexes.push(index);
        }
        if indexes.iter().any(|i| truthy_str(&self.state.drafts[*i], "ownerEditId").is_some_and(|owner| owner != edit_id)) {
            return Err(AgentError::text("error.backend.attachmentInOtherEdit"));
        }
        let previous: Vec<Option<Value>> = indexes.iter().map(|i| self.state.drafts[*i].get("ownerEditId").cloned()).collect();
        for i in &indexes {
            let draft = &mut self.state.drafts[*i];
            set(draft, "ownerEditId", json!(edit_id));
            let id = s(draft, "id").to_string();
            self.changes.draft_ids.add(&id);
        }
        if let Err(error) = self.persist_event("delivery.edit-attachments-retained") {
            for (position, i) in indexes.iter().enumerate() {
                put_back(&mut self.state.drafts[*i], "ownerEditId", previous[position].clone());
            }
            return Err(error);
        }
        Ok(())
    }

    fn finished_outcome(&self, agent_id: &str, delivery_id: &str, edit_id: &str) -> Option<&Value> {
        let index = self.agent_delivery_index(agent_id, delivery_id)?;
        self.state.deliveries[index].get("finishedEditOutcomes")?.get(edit_id)
    }

    /// `finishedQueueEditAction(agentId, deliveryId, editId)`.
    pub fn finished_queue_edit_action(&self, agent_id: &str, delivery_id: &str, edit_id: &str) -> Option<String> {
        self.finished_outcome(agent_id, delivery_id, edit_id).and_then(|o| str_of(o, "action")).map(str::to_string)
    }

    /// `matchesFinishedQueueSave(agentId, deliveryId, editId, text, keepAttachmentIds, attachmentDraftIds)`.
    pub fn matches_finished_queue_save(
        &self,
        agent_id: &str,
        delivery_id: &str,
        edit_id: &str,
        text: &str,
        keep: &[String],
        drafts: &[String],
    ) -> bool {
        self.finished_outcome(agent_id, delivery_id, edit_id).is_some_and(|outcome| {
            str_of(outcome, "action") == Some("save") && str_of(outcome, "saveHash") == Some(queue_save_hash(text, keep, drafts).as_str())
        })
    }

    /// `finishQueueEdit(agentId, deliveryId, editId)`.
    pub fn finish_queue_edit(&mut self, agent_id: &str, delivery_id: &str, edit_id: &str) -> AgentResult<()> {
        self.assert_queue_not_updating(delivery_id)?;
        let index = self
            .agent_delivery_index(agent_id, delivery_id)
            .filter(|i| str_of(&self.state.deliveries[*i], "editId") == Some(edit_id));
        let Some(index) = index else {
            return Err(queue_edit_rejected(&text("error.backend.editUnavailable")));
        };
        self.finish_cancellation(index, false)
    }

    /// `reorderQueue(agentId, deliveryIds)`.
    pub fn reorder_queue(&mut self, agent_id: &str, delivery_ids: &[String]) -> AgentResult<()> {
        let held = |d: &Value| truthy(d, "editId") || waits_for_plan(d);
        let all_queued: Vec<usize> = (0..self.state.deliveries.len())
            .filter(|i| {
                let d = &self.state.deliveries[*i];
                s(d, "recipientAgentId") == agent_id && status(d) == "queued"
            })
            .collect();
        let held_ids: HashSet<&str> =
            all_queued.iter().map(|i| &self.state.deliveries[*i]).filter(|d| held(d)).map(|d| s(d, "id")).collect();
        let requested: Vec<&String> = delivery_ids.iter().filter(|id| !held_ids.contains(id.as_str())).collect();
        let expected: HashSet<&str> =
            all_queued.iter().map(|i| &self.state.deliveries[*i]).filter(|d| !held(d)).map(|d| s(d, "id")).collect();
        let visible = all_queued.iter().filter(|i| !held(&self.state.deliveries[**i])).count();
        if requested.len() != visible
            || requested.iter().collect::<HashSet<_>>().len() != requested.len()
            || requested.iter().any(|id| !expected.contains(id.as_str()))
        {
            return Err(AgentError::text("error.backend.queueOrderStale"));
        }
        let mut sorted = all_queued.clone();
        sorted.sort_by(|a, b| compare_queue_order(&self.state.deliveries[*a], &self.state.deliveries[*b]));
        let mut next_visible = 0;
        let mut orders: HashMap<String, usize> = HashMap::new();
        for (order, i) in sorted.iter().enumerate() {
            let delivery = &self.state.deliveries[*i];
            let id = if held(delivery) {
                s(delivery, "id").to_string()
            } else {
                let id = requested[next_visible].clone();
                next_visible += 1;
                id
            };
            orders.insert(id, order);
        }
        for i in all_queued {
            let delivery = &mut self.state.deliveries[i];
            if let Some(order) = orders.get(s(delivery, "id")) {
                set(delivery, "queueOrder", json!(order));
            }
            let id = s(delivery, "id").to_string();
            self.changes.delivery_ids.add(&id);
        }
        self.persist_event("queue.reordered")
    }

    // ---------- steering and requeues ----------

    /// `markSteering(deliveryId, turnId)`.
    pub fn mark_steering(&mut self, delivery_id: &str, turn_id: &str) -> AgentResult<()> {
        self.assert_queue_not_editing(delivery_id)?;
        self.clear_steer_fallback(delivery_id);
        let patch = json!({ "status": "starting", "turnId": turn_id, "steeredAt": self.now_iso(), "error": null });
        self.update_delivery(delivery_id, &["queued"], object(patch))
    }

    /// `restoreUnsteered(deliveryId, turnId)`.
    pub fn restore_unsteered(&mut self, delivery_id: &str, turn_id: &str) -> AgentResult<()> {
        let Some(index) = self.delivery_index(delivery_id) else { return Ok(()) };
        let delivery = &mut self.state.deliveries[index];
        if str_of(delivery, "turnId") != Some(turn_id) || matches!(status(delivery), "queued" | "cancelled") {
            return Ok(());
        }
        assign(delivery, &object(json!({ "status": "queued", "turnId": null, "error": null })));
        delete(delivery, "steeredAt");
        let id = s(delivery, "id").to_string();
        self.changes.delivery_ids.add(&id);
        self.persist_event("delivery.updated")
    }

    /// `moveSteerToTurn(agentId, turnId)`.
    pub fn move_steer_to_turn(&mut self, agent_id: &str, turn_id: &str) -> AgentResult<bool> {
        let Some(index) = self.delivery_index(turn_id) else { return Ok(false) };
        let delivery = &mut self.state.deliveries[index];
        if s(delivery, "recipientAgentId") != agent_id
            || !has(delivery, "steeredAt")
            || delivery.get("turnId").is_none_or(Value::is_null)
            || str_of(delivery, "turnId") == Some(turn_id)
            || matches!(status(delivery), "queued" | "cancelled")
        {
            return Ok(false);
        }
        set(delivery, "turnId", json!(turn_id));
        let id = s(delivery, "id").to_string();
        self.changes.delivery_ids.add(&id);
        self.persist_event("delivery.updated")?;
        Ok(true)
    }

    /// `markSteerFallback(deliveryId, steerFallback)`.
    pub fn mark_steer_fallback(&mut self, delivery_id: &str, fallback: &str) -> AgentResult<()> {
        self.update_delivery(delivery_id, &["queued"], object(json!({ "steerFallback": fallback })))
    }

    /// `restoreQueued(deliveryId)`.
    pub fn restore_queued(&mut self, delivery_id: &str) -> AgentResult<()> {
        let patch = json!({ "status": "queued", "turnId": null, "error": null });
        self.update_delivery(delivery_id, &["starting"], object(patch))
    }

    pub fn requeue_cancelled(&mut self, agent_id: &str, delivery_id: &str) -> AgentResult<()> {
        if self.agent_delivery_index(agent_id, delivery_id).is_none() {
            return Err(AgentError::text("error.backend.queuedMessageNotFound"));
        }
        let patch = json!({ "status": "queued", "turnId": null, "error": null });
        self.update_delivery(delivery_id, &["cancelled"], object(patch))
    }

    /// `requeueRefused(deliveryId, resumeAfterUsageLimit, finished)`.
    pub fn requeue_refused(&mut self, delivery_id: &str, resume: Option<Value>, finished: bool) -> AgentResult<()> {
        let mut patch = object(json!({ "status": "queued", "turnId": null, "error": null }));
        if let Some(resume) = resume.filter(|v| js_truthy(Some(v))) {
            patch.insert("resumeAfterUsageLimit".into(), resume);
        }
        let allowed: &[&str] = if finished { &["completed"] } else { &["starting", "running"] };
        self.update_delivery(delivery_id, allowed, patch)
    }

    /// `requeueAfterRestart(deliveryId, routineRetry)`.
    pub fn requeue_after_restart(&mut self, delivery_id: &str, routine_retry: bool) -> AgentResult<bool> {
        let Some(delivery) = self.delivery(delivery_id) else { return Ok(false) };
        let Some(message) = self.message(s(delivery, "messageId")) else { return Ok(false) };
        let key = format!("{RESTARTED_RESULT_KEY_PREFIX}{delivery_id}");
        let teammate_result = sender_agent(message).is_some()
            && message.get("replyToMessageId").is_some_and(|v| !v.is_null())
            && super::state::no_reply(message)
            && !truthy(message, "channelId");
        let kind_ok = if routine_retry { super::state::sender_kind(message) == "routine" } else { teammate_result };
        if !matches!(status(delivery), "starting" | "running") || !kind_ok || self.idempotency_has(&key) {
            return Ok(false);
        }
        let message_id = s(message, "id").to_string();
        let running_turn = (status(delivery) == "running").then(|| truthy_str(delivery, "turnId").map(str::to_string)).flatten();
        self.remember_idempotency_key(&key, &message_id);
        if let Some(turn) = running_turn {
            self.remember_idempotency_key(&format!("{RESTARTED_TURN_KEY_PREFIX}{delivery_id}:{turn}"), &message_id);
        }
        self.requeue_refused(delivery_id, None, false)?;
        Ok(true)
    }

    /// `requeueForPlan(deliveryId, turnId)`.
    pub fn requeue_for_plan(&mut self, delivery_id: &str, turn_id: &str) -> AgentResult<()> {
        let mut ids = self
            .delivery(delivery_id)
            .and_then(|d| d.get("planContinuation"))
            .map(|plan| super::state::strings_of(plan, "turnIds"))
            .unwrap_or_default();
        ids.push(turn_id.to_string());
        let patch = json!({
            "status": "queued",
            "turnId": null,
            "error": null,
            "planContinuation": { "turnIds": dedupe(ids), "queued": true },
        });
        self.update_delivery(delivery_id, &["starting", "running"], object(patch))
    }

    /// `settlePlanContinuations(agentId, taskId)` (`None`: `taskId` undefined, every lane).
    pub fn settle_plan_continuations(&mut self, agent_id: &str, task_id: Option<Option<&str>>) -> AgentResult<Vec<String>> {
        let lanes: Vec<Option<String>> = {
            let msgs = self.msgs();
            self.state.deliveries.iter().map(|d| self.lane_of(d, Some(&msgs))).collect()
        };
        let mut settled = Vec::new();
        for (index, lane) in lanes.into_iter().enumerate() {
            let delivery = &mut self.state.deliveries[index];
            if s(delivery, "recipientAgentId") != agent_id
                || !waits_for_plan(delivery)
                || task_id.is_some_and(|task| lane.as_deref() != task)
            {
                continue;
            }
            let turn_ids = delivery.get("planContinuation").and_then(|plan| plan.get("turnIds")).cloned().unwrap_or(json!([]));
            let last = turn_ids.as_array().and_then(|ids| ids.last()).cloned().unwrap_or(Value::Null);
            assign(
                delivery,
                &object(json!({ "status": "completed", "turnId": last, "error": null, "planContinuation": { "turnIds": turn_ids } })),
            );
            let id = s(delivery, "id").to_string();
            self.changes.delivery_ids.add(&id);
            settled.push(id);
        }
        if !settled.is_empty() {
            self.persist_event("delivery.updated")?;
        }
        Ok(settled)
    }

    /// `recoverAsInterrupted(deliveryId, reason)`.
    pub fn recover_as_interrupted(&mut self, delivery_id: &str, reason: &str) -> AgentResult<()> {
        let patch = json!({ "status": "interrupted", "error": (self.redact)(reason) });
        self.update_delivery(delivery_id, &["starting", "running"], object(patch))
    }

    // ---------- reactions ----------

    fn reaction_index(&self, agent_id: &str, message_id: &str, actor: &Value) -> Option<usize> {
        self.state.reactions.iter().position(|reaction| {
            s(reaction, "agentId") == agent_id
                && s(reaction, "messageId") == message_id
                && reaction.get("actor").is_some_and(|stored| super::state::actors_equal(stored, actor))
        })
    }

    /// `reactionFor(agentId, messageId, actor)` (`None` actor: `{ kind: "user" }`).
    pub fn reaction_for(&self, agent_id: &str, message_id: &str, actor: Option<&Value>) -> Option<String> {
        let user = json!({ "kind": "user" });
        let actor = actor.unwrap_or(&user);
        let index = self.reaction_index(agent_id, message_id, actor)?;
        str_of(&self.state.reactions[index], "emoji").map(str::to_string)
    }

    /// `reactionsFor(agentId)`: message id -> `[{ emoji, actor }]`, people first, then agents by id.
    pub fn reactions_for(&self, agent_id: &str) -> Vec<(String, Vec<Value>)> {
        let mut result: Vec<(String, Vec<Value>)> = Vec::new();
        for reaction in self.state.reactions.iter().filter(|r| s(r, "agentId") == agent_id) {
            let item = json!({ "emoji": reaction.get("emoji"), "actor": reaction.get("actor") });
            let message_id = s(reaction, "messageId");
            match result.iter_mut().find(|(id, _)| id == message_id) {
                Some((_, items)) => items.push(item),
                None => result.push((message_id.to_string(), vec![item])),
            }
        }
        for (_, items) in &mut result {
            items.sort_by(compare_reaction_actors);
        }
        result
    }

    /// `setReaction(agentId, messageId, actor, emoji)`.
    pub fn set_reaction(&mut self, agent_id: &str, message_id: &str, actor: &Value, emoji: Option<&str>) -> AgentResult<()> {
        let index = self.reaction_index(agent_id, message_id, actor);
        match (emoji, index) {
            (None, None) => return Ok(()),
            (None, Some(index)) => {
                self.state.reactions.remove(index);
            }
            (Some(emoji), index) => {
                let reaction = json!({
                    "agentId": agent_id,
                    "messageId": message_id,
                    "emoji": emoji,
                    "actor": actor,
                    "updatedAt": self.now_iso(),
                });
                match index {
                    Some(index) => self.state.reactions[index] = reaction,
                    None => self.state.reactions.push(reaction),
                }
            }
        }
        self.changes.reaction_keys.add(&reaction_row_key(agent_id, message_id, actor));
        self.persist_event("reaction.updated")
    }

    // ---------- drafts ----------

    pub(super) fn draft_index(&self, id: &str) -> Option<usize> {
        self.state.drafts.iter().position(|draft| s(draft, "id") == id)
    }

    /// `draftName(draftId)`.
    pub fn draft_name(&self, draft_id: &str) -> Option<String> {
        self.draft_index(draft_id).and_then(|i| str_of(&self.state.drafts[i], "name")).map(str::to_string)
    }

    /// `#nextQueueOrder(agentId)`.
    pub(super) fn next_queue_order(&self, agent_id: &str) -> f64 {
        self.state
            .deliveries
            .iter()
            .filter(|d| s(d, "recipientAgentId") == agent_id)
            .fold(-1.0_f64, |max, d| js_max(max, super::state::queue_order(d)))
            + 1.0
    }

}

/// `Math.max(a, b)`: NaN when either is NaN.
fn js_max(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() { f64::NAN } else { a.max(b) }
}

/// `compareReactionActors(left, right)` of `{ emoji, actor }` items.
fn compare_reaction_actors(left: &Value, right: &Value) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let (l, r) = (left.get("actor").unwrap_or(&Value::Null), right.get("actor").unwrap_or(&Value::Null));
    let (lk, rk) = (s(l, "kind"), s(r, "kind"));
    if lk != rk {
        return if lk == "user" { Ordering::Less } else { Ordering::Greater };
    }
    if lk == "user" || rk == "user" {
        return Ordering::Equal;
    }
    locale_compare(s(l, "agentId"), s(r, "agentId"))
}

/// The summaries of a message's attachments.
pub(super) fn summaries(message: &Value) -> Value {
    Value::Array(super::state::attachments_of(message).iter().map(to_attachment_summary).collect())
}

pub(super) fn object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

/// `error.backend.attachmentDraftGone`.
pub(super) fn draft_gone(id: &str) -> AgentError {
    AgentError::new(text_with("error.backend.attachmentDraftGone", &[("id", Param::Text(id))]))
}
