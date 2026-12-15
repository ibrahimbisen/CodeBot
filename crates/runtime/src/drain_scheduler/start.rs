//! The delivery start of the drain scheduler: the rest of `#drainLane` once a lane has a queued delivery (plan-continuation
//! claim, the compaction reserve), `startDelivery`, its start-error branches, the busy-session retries, the unconfirmed
//! starts with `#settleUnstarted`, `#retryRoutineStart` and `endPlanContinuation`. Replayed against
//! `tests/fixtures/start-delivery.json` (`tools/record-start-delivery.ts`).
//!
//! A start error crosses the port as a [`PortError`] whose text is the JSON of the error (`{kind, message, providerName?,
//! method?, code?, data?}`, `kind` = the TS error class); a plain text is an `Error` with that message.
//! The TS module functions that need the machine are ports: `workspace.*`, `sessionSettings.sessionSettingsOverrides`,
//! `projectContext.chatRuntimeOverride`, `projectProviderUse.block`, `personAccounts.accountBlock`, `crypto.randomUUID`,
//! `deliveryContent.deliveryPromptInput`, `userErrors.classifyUserError`, `i18n.matchingSourceKeys` and
//! `i18n.isFixedSourceText`. The release functions of `memory.reserveTurn` and `threads.holdRuntimeRefresh` are the ports
//! `memory.releaseTurn [handle]` and `threads.releaseRuntimeRefresh [handle]`. Effect sleeps are `timers.set [ms]` (answers
//! a handle) and `timers.clear [handle]`; the host calls [`super::DrainScheduler::fire_timer`].
use super::{Ctx, Lane, MESSAGING_LANE, Res, lane_channel_id, truthy};
use crate::js_text::utf16_len;
use crate::prompts::{combined_prompt_input, restarted_result_input};
use crate::provider_errors::{is_codex_compaction_refusal, is_codex_thread_in_use, is_missing_provider_session_error, is_request_timeout};
use crate::thread_lifecycle::handoff_history::handoff_has_history;
use crate::turn_lifecycle::TurnError;
use crate::turn_lifecycle::causes::is_plan_limit_diagnostic;
use crate::turn_lifecycle::texts::{provider_name, provider_reset_delay_ms, source_text};
use crate::turn_lifecycle::util::{ga, gr, gs};
use crate::turn_slots::TurnSlots;
use serde_json::{Map, Value, json};

const CHANNEL_START_FAILED: &str = "The provider could not start this assignment. Resume to try again.";
const CURRENT_MESSAGE_SEPARATOR: &str = crate::prompts::CURRENT_MESSAGE_SEPARATOR;
const RESTATED_HEADER: &str = "CodeBot note, not a message from the user. This session started while you worked on the request below, so it is given again. It is the original request, not a new one, and it is not finished.";
pub(super) const TURN_START_GRACE_MS: i64 = 5 * 60_000;
const PROVIDER_SESSION_BUSY_RETRY_MS: i64 = 15_000;
const PROVIDER_SESSION_BUSY_RETRY_MAX_MS: i64 = 2 * 60_000;
const SESSION_RESUME_TIMEOUT_RETRIES: u32 = 3;
const START_RETRY_DELAYS_MS: [i64; 3] = [5 * 60_000, 15 * 60_000, 30 * 60_000];
const PROVIDER_MISSING_KEYS: [&str; 10] = [
    "error.provider.codexMissing",
    "error.provider.claudeMissing",
    "error.provider.grokMissing",
    "error.provider.opencodeMissing",
    "error.provider.antigravityMissing",
    "error.provider.cursorMissing",
    "error.provider.clineMissing",
    "error.provider.kimiMissing",
    "error.provider.hermesMissing",
    "error.provider.nativeMissing",
];

/// A timer of the scheduler, by the handle that `timers.set` answered.
#[derive(Debug, Clone)]
pub(super) enum Timer {
    /// `#retryBusySession`: the entry generation it belongs to.
    BusyRetry { agent_id: String, generation: u64 },
    /// The grace of an unconfirmed `turn/start`.
    Unconfirmed(Unconfirmed),
    /// The routine start retry of one delivery (`RoutineStartRetry`), due at `due`.
    StartRetry { delivery_id: String, agent_id: String, provider: String, due: f64 },
}

/// One unconfirmed start: what `#settleUnstarted` needs.
#[derive(Debug, Clone)]
pub(super) struct Unconfirmed {
    pub token: u64,
    pub agent_id: String,
    pub ids: Vec<String>,
    pub reservation: Value,
    pub routine_thread: Option<String>,
}

/// `#busyRetries` entry.
#[derive(Debug, Clone, Default)]
pub(super) struct SessionRetry {
    pub generation: u64,
    pub refusals: u32,
    pub waiting: bool,
    /// Insertion-ordered like a JS `Map`.
    pub resume_timeouts: Vec<(String, u32)>,
}

/// The wait before the next start of a busy provider session, after `refusals` refusals in a row (1 or more):
/// `Math.min(PROVIDER_SESSION_BUSY_RETRY_MS * 2 ** (refusals - 1), PROVIDER_SESSION_BUSY_RETRY_MAX_MS)`. The TS maths is
/// in floats, where a large power is a large number or `Infinity` and the minimum is the cap, so the wait is 15 s, 30 s,
/// 60 s, then 2 minutes for ever. In integers the product leaves i64 from the 51st refusal; it is the cap here.
fn busy_retry_delay_ms(refusals: u32) -> i64 {
    2_i64
        .checked_pow(refusals.saturating_sub(1))
        .and_then(|factor| PROVIDER_SESSION_BUSY_RETRY_MS.checked_mul(factor))
        .map_or(PROVIDER_SESSION_BUSY_RETRY_MAX_MS, |delay| delay.min(PROVIDER_SESSION_BUSY_RETRY_MAX_MS))
}

/// A start error, the JSON of the TS error.
struct StartError(Value);

impl StartError {
    fn of(error: &TurnError) -> Self {
        let text = match error {
            TurnError::Port(text) => text.as_str(),
            TurnError::Unsupported(why) => why,
        };
        match serde_json::from_str::<Value>(text) {
            Ok(value) if value.get("kind").is_some_and(Value::is_string) => Self(value),
            _ => Self(json!({ "kind": "Error", "message": text })),
        }
    }

    fn kind(&self) -> &str {
        gs(&self.0, "kind").unwrap_or("Error")
    }

    fn message(&self) -> &str {
        gs(&self.0, "message").unwrap_or("")
    }

    fn provider_name(&self) -> &str {
        gs(&self.0, "providerName").unwrap_or("")
    }

    /// The error as `hooks.emitError` gets it (`{"$error": message}`).
    fn shown(&self) -> Value {
        json!({ "$error": self.message() })
    }

    fn turn_active(&self) -> bool {
        matches!(self.kind(), "ProviderTurnActiveError" | "ProviderSessionBusyError")
    }
}

/// A port error: catches it as a start error, the rest goes through.
fn caught<T>(out: Res<T>) -> Result<Res<T>, TurnError> {
    match out {
        Err(TurnError::Port(text)) => Ok(Err(TurnError::Port(text))),
        other => Ok(other),
    }
}

fn delivery(context: &Value) -> &Value {
    context.get("delivery").unwrap_or(&Value::Null)
}

fn id_of(context: &Value) -> String {
    gs(delivery(context), "id").unwrap_or("").to_string()
}

fn sender_kind(context: &Value) -> &str {
    gs(gr(delivery(context), "sender").unwrap_or(&Value::Null), "kind").unwrap_or("")
}

fn opt(value: Option<&str>) -> Value {
    value.map_or(Value::Null, |v| json!(v))
}

/// A JS number: integral values as integers (as `JSON.stringify` writes them).
fn number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9.0e15 { json!(value as i64) } else { json!(value) }
}

/// What one start keeps between its steps (the `let`s of `startDelivery`).
struct Start {
    context: Value,
    plan_note: Option<String>,
    agent_id: String,
    delivery_id: String,
    channel_delivery: bool,
    messaging_delivery: bool,
    task_id: Option<String>,
    lane_id: Option<String>,
    drain_calls_at_start: u64,
    own_session: bool,
    companions: Vec<Value>,
    batch: Vec<Value>,
    confirmed: Option<String>,
    routine_thread: Option<String>,
    refresh_hold: Option<Value>,
    reservation: Value,
    turn_may_run: bool,
    provider_start_failed: bool,
    requested_model: Option<String>,
}

impl Ctx<'_> {
    // ------------------------------------------------------------------ the rest of #drainLane

    /// `#drainLane` after `nextQueued` answered `context`.
    pub(super) fn drain_queued(&mut self, slots: &mut TurnSlots, lane: &Lane, context: Value) -> Res<()> {
        let agent_id = lane.agent_id.clone();
        let task = lane.task_value();
        let queued_plan = context.get("planContinuation").and_then(|p| p.get("queued")).is_some_and(truthy);
        let plan_note = if queued_plan {
            let later = self.call("mailbox.laneQueuedIds", &[json!(agent_id), task.clone()])?.as_array().is_some_and(|a| !a.is_empty());
            let note = self.call("planContinuation.claim", &[json!(agent_id), task.clone(), json!(id_of(&context)), json!(later)])?;
            note.as_str().map(str::to_string)
        } else {
            None
        };
        if queued_plan && plan_note.is_none() {
            return self.end_plan_continuation(&agent_id, lane.task());
        }
        if lane.task_lane_id().is_none() {
            let agent = self.agent_of(&agent_id)?;
            let delivery_id = json!(id_of(&context));
            let assignment = self.call("channels.store.assignmentForDelivery", std::slice::from_ref(&delivery_id))?;
            let public_thread = if truthy(&assignment) {
                let channel_context = self.call("channels.store.context", &[assignment["channelId"].clone(), assignment["agentId"].clone()])?;
                channel_context.get("threadId").cloned().unwrap_or(Value::Null)
            } else {
                let thread = self.call("messaging.threadForDelivery", std::slice::from_ref(&delivery_id))?;
                if thread.is_null() { agent.as_ref().and_then(|a| a.get("threadId").cloned()).unwrap_or(Value::Null) } else { thread }
            };
            if truthy(&assignment) && truthy(&public_thread) {
                self.call("conversation.registerChannelThread", &[json!(agent_id), public_thread.clone(), assignment["channelId"].clone()])?;
            }
            let own_session = self.runs_in_own_session(&context)?;
            if let Some(agent) = agent.as_ref().filter(|a| a.get("threadId").unwrap_or(&Value::Null) == &public_thread) {
                let _ = agent;
                let queued = self.call("mailbox.laneQueuedIds", &[json!(agent_id), Value::Null])?;
                if own_session {
                    let mut all_own = true;
                    for id in queued.as_array().cloned().unwrap_or_default() {
                        let queued_context = self.call("mailbox.getDelivery", &[id])?;
                        if queued_context.is_null() || !self.runs_in_own_session(&queued_context)? {
                            all_own = false;
                            break;
                        }
                    }
                    if all_own {
                        self.call("hooks.startRequestedNewChat", &[json!(agent_id), queued.clone()])?;
                    }
                }
                self.call("hooks.dropRequestedNewChat", &[json!(agent_id)])?;
            }
            let session = match agent.as_ref() {
                Some(agent) if truthy(&public_thread) && !own_session => self.call("store.database.activeProviderSession", &[public_thread.clone(), agent["provider"].clone()])?,
                _ => Value::Null,
            };
            if truthy(&session) {
                let external = session["externalSessionId"].clone();
                let length = utf16_len(gs(delivery(&context), "text").unwrap_or(""));
                self.call("compaction.expectInput", &[external.clone(), json!(length)])?;
                if self.call_bool("compaction.reserve", &[json!(agent_id), external.clone()])? {
                    self.call("compaction.request", &[json!(agent_id), external])?;
                    return Ok(());
                }
            }
        }
        self.call("usageLimits.tryStarted", &[json!(agent_id)])?;
        self.start_delivery(slots, context, plan_note)
    }

    /// `endPlanContinuation(agentId, taskId)`; a failure of the mailbox becomes a `delivery_reconciliation_pending` error.
    pub(super) fn end_plan_continuation(&mut self, agent_id: &str, task_id: Option<&str>) -> Res<()> {
        let settled = match caught((|| {
            self.call("planContinuation.cancel", &[json!(agent_id), opt(task_id)])?;
            self.call("mailbox.settlePlanContinuations", &[json!(agent_id), opt(task_id)])
        })())? {
            Ok(settled) => settled,
            Err(error) => {
                let error = StartError::of(&error);
                self.call("hooks.emitError", &[json!("delivery_reconciliation_pending"), error.shown(), json!(agent_id)])?;
                return Ok(());
            }
        };
        let settled = settled.as_array().cloned().unwrap_or_default();
        if settled.is_empty() {
            return Ok(());
        }
        for id in settled {
            let task = self.call("mailbox.taskIdForDelivery", std::slice::from_ref(&id))?;
            let thread = if task.is_null() { Value::Null } else { self.call("tasks.threadId", std::slice::from_ref(&task))? };
            let snapshot = if task.is_null() {
                self.call("conversation.loadedSnapshot", &[json!(agent_id)])?
            } else if truthy(&thread) {
                self.call("conversation.executionSnapshot", &[thread])?
            } else {
                Value::Null
            };
            if snapshot.is_null() {
                continue;
            }
            let snapshot = self.synced(snapshot, &id)?;
            self.call("conversation.emitConversation", &[snapshot])?;
        }
        self.call("mailboxSync.emitQueue", &[json!(agent_id)])?;
        Ok(())
    }

    /// `mailboxSync.syncDeliveryMessage(snapshot, id)`: the port answers the edited snapshot, or null when it did not change it.
    fn synced(&mut self, snapshot: Value, id: &Value) -> Res<Value> {
        let edited = self.call("mailboxSync.syncDeliveryMessage", &[snapshot.clone(), id.clone()])?;
        if edited.is_object() {
            self.put_snapshot(&edited);
            return Ok(edited);
        }
        Ok(snapshot)
    }

    fn put_snapshot(&mut self, snapshot: &Value) {
        let agent = gs(snapshot, "agentId").unwrap_or("").to_string();
        let thread = gs(snapshot, "threadId").unwrap_or("").to_string();
        self.ports.put_snapshot(&agent, &thread, snapshot);
    }

    /// `#runsInOwnSession(context)`.
    fn runs_in_own_session(&mut self, context: &Value) -> Res<bool> {
        if sender_kind(context) != "routine" {
            return Ok(false);
        }
        let id = json!(id_of(context));
        let task = self.call("mailbox.taskIdForDelivery", std::slice::from_ref(&id))?;
        if !task.is_null() {
            return self.call_bool("tasks.isRoutineThread", &[task]);
        }
        if self.call_bool("channels.store.assignmentForDelivery", std::slice::from_ref(&id))? {
            return Ok(false);
        }
        Ok(!self.call_bool("messaging.ownsDelivery", &[id])?)
    }

    // ------------------------------------------------------------------ startDelivery

    /// `startDelivery(context, planNote)`.
    pub(super) fn start_delivery(&mut self, slots: &mut TurnSlots, context: Value, plan_note: Option<String>) -> Res<()> {
        let d = delivery(&context).clone();
        let delivery_id = id_of(&context);
        let agent_id = gs(&d, "recipientAgentId").unwrap_or("").to_string();
        let id = json!(delivery_id);
        let channel_delivery = self.call_bool("channels.store.assignmentForDelivery", std::slice::from_ref(&id))?;
        let messaging_delivery = self.call("messaging.ownsDelivery", std::slice::from_ref(&id))? == json!(true);
        let task_id = self.call("mailbox.taskIdForDelivery", std::slice::from_ref(&id))?.as_str().map(str::to_string);
        let lane_id = self.call("mailbox.laneIdForDelivery", std::slice::from_ref(&id))?.as_str().map(str::to_string);
        let drain_calls_at_start = self.state.drain_calls.get(&agent_id).copied().unwrap_or(0);
        let own_session = self.runs_in_own_session(&context)?;
        let replies = if plan_note.is_some() || channel_delivery || own_session || sender_kind(&context) != "agent" {
            Vec::new()
        } else {
            self.call("mailbox.repliesToStartWith", std::slice::from_ref(&id))?.as_array().cloned().unwrap_or_default()
        };
        let later = if plan_note.is_some() {
            self.call("mailbox.planContinuationsToStartWith", std::slice::from_ref(&id))?.as_array().cloned().unwrap_or_default()
        } else if channel_delivery || own_session || messaging_delivery {
            Vec::new()
        } else {
            self.call("mailbox.userMessagesToStartWith", std::slice::from_ref(&id))?.as_array().cloned().unwrap_or_default()
        };
        let companions: Vec<Value> = replies.iter().chain(later.iter()).cloned().collect();
        let mut batch = vec![context.clone()];
        batch.extend(if plan_note.is_some() || sender_kind(&context) == "user" { later } else { replies });
        let claimed = self.delivery_providers(&agent_id)?;
        for provider in &claimed {
            *self.state.starting_deliveries.entry(provider.clone()).or_insert(0) += 1;
        }
        let reservation = self.call("memory.reserveTurn", &[])?;
        let mut start = Start {
            context,
            plan_note,
            agent_id,
            delivery_id,
            channel_delivery,
            messaging_delivery,
            task_id,
            lane_id,
            drain_calls_at_start,
            own_session,
            companions,
            batch,
            confirmed: None,
            routine_thread: None,
            refresh_hold: None,
            reservation,
            turn_may_run: false,
            provider_start_failed: false,
            requested_model: None,
        };
        let picked_at = self.state.now;
        let outcome = match caught(self.run_start(slots, &mut start, picked_at))? {
            Ok(()) => Ok(()),
            Err(error) => self.start_failed(slots, &mut start, &StartError::of(&error)),
        };
        // `Effect.ensuring`
        let ensured = (|| -> Res<()> {
            if let Some(thread) = start.routine_thread.as_ref().filter(|_| start.confirmed.is_none() && !start.turn_may_run) {
                self.call("threads.closeRoutineThread", &[json!(thread)])?;
            }
            if let Some(hold) = start.refresh_hold.take() {
                self.call("threads.releaseRuntimeRefresh", &[hold])?;
            }
            if start.confirmed.is_none() && !start.turn_may_run {
                self.call("memory.releaseTurn", &[start.reservation.clone()])?;
            }
            Ok(())
        })();
        for provider in &claimed {
            *self.state.starting_deliveries.entry(provider.clone()).or_insert(0) -= 1;
        }
        outcome.and(ensured)
    }

    /// `#deliveryProviders(agentId)`.
    fn delivery_providers(&mut self, agent_id: &str) -> Res<Vec<String>> {
        Ok(match self.agent_of(agent_id)? {
            Some(agent) => vec![gs(&agent, "provider").unwrap_or("").to_string()],
            None => super::AGENT_PROVIDERS.iter().map(|p| p.to_string()).collect(),
        })
    }

    fn batch_ids(start: &Start) -> Vec<Value> {
        start.batch.iter().map(|c| json!(id_of(c))).collect()
    }

    fn restore_batch(&mut self, start: &Start) -> Res<()> {
        for id in Self::batch_ids(start) {
            self.call("mailbox.restoreQueued", &[id])?;
        }
        Ok(())
    }

    /// The `Effect.gen` body of `startDelivery`.
    fn run_start(&mut self, slots: &mut TurnSlots, start: &mut Start, picked_at: i64) -> Res<()> {
        let _ = slots;
        let recipient = start.agent_id.clone();
        for id in Self::batch_ids(start) {
            self.call("mailbox.markStarting", &[id])?;
        }
        self.call("mailboxSync.emitQueue", &[json!(recipient)])?;
        self.call("mailbox.verifyDeliveryAttachments", &[json!(start.delivery_id)])?;
        let mut failed: Vec<String> = Vec::new();
        for companion in start.companions.clone() {
            let companion_id = id_of(&companion);
            if let Err(error) = caught(self.call("mailbox.verifyDeliveryAttachments", &[json!(companion_id)]))? {
                let reason = self.call("hooks.redactMcp", &[json!(StartError::of(&error).message())])?;
                self.call("mailbox.markTerminal", &[json!(companion_id), json!("failed"), reason])?;
                failed.push(companion_id);
            }
        }
        if !failed.is_empty() {
            start.batch.retain(|c| !failed.contains(&id_of(c)));
            self.call("mailboxSync.emitQueue", &[json!(recipient)])?;
        }
        let agent = self.call("store.getOrCreate", &[json!(recipient)])?;
        self.call("workspace.checkAgentFolders", std::slice::from_ref(&agent))?;
        let agent_id = gs(&agent, "id").unwrap_or("").to_string();
        let provider = gs(&agent, "provider").unwrap_or("").to_string();
        let chat_runtime = match &start.task_id {
            Some(task) => self.call("projectContext.chatRuntimeOverride", &[json!(agent_id), json!(task)])?,
            None => Value::Null,
        };
        let turn_model = chat_runtime.get("model").filter(|m| !m.is_null()).cloned().unwrap_or_else(|| agent.get("model").cloned().unwrap_or(Value::Null));
        let turn_effort = chat_runtime.get("reasoningEffort").filter(|m| !m.is_null()).cloned().unwrap_or_else(|| agent.get("reasoningEffort").cloned().unwrap_or(Value::Null));
        start.requested_model = turn_model.as_str().map(str::to_string);
        self.require_served_model(&turn_model, &provider, Value::Null)?;
        let account = agent.get("providerAccountId").cloned().unwrap_or(Value::Null);
        let mut blocked = self.call("projectProviderUse.block", &[json!(agent_id), json!(provider), account.clone()])?;
        if blocked.is_null() {
            blocked = self.call("personAccounts.accountBlock", &[json!(agent_id), json!(provider), account])?;
        }
        if let Some(block) = blocked.as_str().filter(|b| !b.is_empty()) {
            return Err(TurnError::Port(block.to_string()));
        }
        let batch_ids = Value::Array(Self::batch_ids(start));
        self.call("threads.applyPendingRuntimeRefresh", &[agent.clone(), batch_ids.clone()])?;
        let side = start.lane_id.as_deref().is_some_and(|l| l != MESSAGING_LANE);
        start.refresh_hold = Some(self.call("threads.holdRuntimeRefresh", &[json!(agent_id), json!(side)])?);
        let provider_running = self.call_bool("providers.agentClientRunning", std::slice::from_ref(&agent))?;
        let client = match self.call("providers.ensureAgentClient", std::slice::from_ref(&agent)) {
            Ok(client) => client,
            Err(error) => {
                start.provider_start_failed = true;
                return Err(error);
            }
        };
        // the client: its id, or `{id, provider}` (the provider is the agent's when the answer is the id only)
        let client_id = drain_client(&client);
        let client_provider = gs(&client, "provider").unwrap_or(&provider).to_string();
        self.call("hooks.deliveriesStarting", &[batch_ids, json!({ "pickedAt": picked_at, "providerStartMs": if provider_running { Value::Null } else { json!(self.state.now - picked_at) } })])?;
        let task_thread = match &start.task_id {
            Some(task) => self.call("tasks.threadId", &[json!(task)])?.as_str().map(str::to_string),
            None => None,
        };
        let execution = if start.task_id.is_some() {
            task_thread.as_ref().map_or(Value::Null, |t| json!({ "threadId": t }))
        } else if start.messaging_delivery {
            self.call("messaging.prepare", std::slice::from_ref(&start.context))?
        } else {
            self.call("channels.prepare", std::slice::from_ref(&start.context))?
        };
        if (start.channel_delivery || start.messaging_delivery || start.task_id.is_some()) && !truthy(&execution) {
            for id in Self::batch_ids(start) {
                let current = self.call("mailbox.getDelivery", std::slice::from_ref(&id))?;
                if gs(delivery(&current), "status") == Some("starting") {
                    let reason = if start.task_id.is_some() {
                        source_text("error.backend.threadArchived", &[])
                    } else if start.channel_delivery {
                        "The channel was deleted before starting.".to_string()
                    } else {
                        "The messaging thread was removed before starting.".to_string()
                    };
                    self.call("mailbox.markTerminal", &[id, json!("interrupted"), json!(reason)])?;
                }
            }
            self.retry_forget(&start.delivery_id)?;
            self.call("mailboxSync.emitQueue", &[json!(agent_id)])?;
            return Ok(());
        }
        let execution_thread = execution.get("threadId").cloned().unwrap_or(Value::Null);
        if let Some(thread) = &task_thread {
            self.call("conversation.registerTaskThread", &[json!(agent_id), json!(thread)])?;
        }
        if let Some(channel) = lane_channel_id(start.lane_id.as_deref()).filter(|_| start.channel_delivery && truthy(&execution)) {
            self.call("conversation.registerChannelThread", &[json!(agent_id), execution_thread.clone(), json!(channel)])?;
        }
        if start.own_session {
            let public_thread = if execution_thread.is_null() { self.call("store.ensureThreadId", &[json!(agent_id)])? } else { execution_thread.clone() };
            let snapshot = self.call("conversation.ensureSnapshot", &[json!(agent_id), public_thread])?;
            if truthy(snapshot.get("activeTurnId").unwrap_or(&Value::Null)) {
                self.restore_batch(start)?;
                self.call("mailboxSync.emitQueue", &[json!(agent_id)])?;
                return Ok(());
            }
            let short_cache = self.call("routines.runsTooFarApartForLongCache", &[json!(agent_id)])?;
            let thread = self.call("threads.startRoutineThread", &[agent.clone(), client_id.clone(), execution_thread.clone(), short_cache])?;
            start.routine_thread = thread.as_str().map(str::to_string);
        }
        let mut thread_id = match &start.routine_thread {
            Some(thread) => thread.clone(),
            None => self.call("threads.ensureThread", &[agent.clone(), client_id.clone(), execution_thread.clone()])?.as_str().unwrap_or("").to_string(),
        };
        self.retry_forget(&start.delivery_id)?;
        let mut snapshot = self.call("conversation.ensureSnapshot", &[json!(agent_id), json!(thread_id)])?;
        if truthy(snapshot.get("activeTurnId").unwrap_or(&Value::Null)) {
            self.restore_batch(start)?;
            self.call("mailboxSync.emitQueue", &[json!(agent_id)])?;
            return Ok(());
        }
        let agents = self.call("store.list", &[])?;
        let names: Map<String, Value> = agents.as_array().map(|a| a.iter().map(|x| (gs(x, "id").unwrap_or("").to_string(), x.get("name").cloned().unwrap_or(Value::Null))).collect()).unwrap_or_default();
        let names = Value::Object(names);
        let public_thread = self.call("conversation.publicThreadId", &[json!(agent_id), json!(thread_id)])?;
        let tags = self.call("hooks.tagReferences", &[json!(agent_id), public_thread])?;
        let mut request_ids: Vec<String> = Vec::new();
        for item in &start.batch {
            let d = delivery(item);
            if sender_kind(item) == "agent"
                && let Some(reply) = gs(d, "replyToMessageId").filter(|r| !r.is_empty())
                    && !request_ids.iter().any(|r| r == reply) {
                        request_ids.push(reply.to_string());
                    }
        }
        let mut still_working: Vec<String> = Vec::new();
        for request in &request_ids {
            for recipient in self.call("mailbox.stillWorkingRecipients", &[json!(agent_id), json!(request)])?.as_array().cloned().unwrap_or_default() {
                let recipient = recipient.as_str().unwrap_or("").to_string();
                if !still_working.contains(&recipient) {
                    still_working.push(recipient);
                }
            }
        }
        let mut unanswered: Vec<String> = Vec::new();
        for request in &request_ids {
            for recipient in self.call("mailbox.unansweredRecipients", &[json!(request)])?.as_array().cloned().unwrap_or_default() {
                let recipient = recipient.as_str().unwrap_or("").to_string();
                if !still_working.contains(&recipient) && !unanswered.contains(&recipient) {
                    unanswered.push(recipient);
                }
            }
        }
        let prompt = Prompt { names: names.clone(), tags, unanswered, still_working };
        let execution_text = execution.get("text").and_then(Value::as_str).map(str::to_string);
        let complete_input = match &start.plan_note {
            None => self.prompt_input(start, &snapshot, &prompt, execution_text.as_deref())?,
            Some(note) => json!([{ "type": "text", "text": note }]),
        };
        let shortened = if start.channel_delivery { Some("channels") } else if start.messaging_delivery { Some("messaging") } else { None };
        let delta = match shortened {
            Some(owner) => self.call(&format!("{owner}.delta"), &[json!(start.delivery_id)])?,
            None => Value::Null,
        };
        let delta_input = if truthy(&delta) { Some(self.prompt_input(start, &snapshot, &prompt, gs(&delta, "text"))?) } else { None };
        // the messages of the batch
        for item in &start.batch {
            let d = delivery(item);
            let item_id = gs(d, "id").unwrap_or("");
            if crate::turn_lifecycle::util::messages(&snapshot).iter().any(|m| gs(m, "id") == Some(item_id)) {
                continue;
            }
            let message = self.batch_message(item, start.channel_delivery)?;
            if let Some(list) = snapshot.get_mut("messages").and_then(Value::as_array_mut) {
                list.push(message);
            }
        }
        self.put_snapshot(&snapshot);
        self.call("conversation.emitConversation", &[snapshot.clone()])?;
        let mut sent_handoffs: Vec<(String, String)> = Vec::new();
        let turn = TurnParams { agent: agent.clone(), client_id: client_id.clone(), client_provider: client_provider.clone(), provider: provider.clone(), turn_model, turn_effort, delta_input, complete_input, execution_text, prompt };
        self.call("hooks.turnRestarting", &[json!(start.delivery_id)])?;
        let response = match caught(self.start_turn(start, &turn, &thread_id, &snapshot, &mut sent_handoffs))? {
            Ok(response) => response,
            Err(error) => {
                let failure = StartError::of(&error);
                if start.routine_thread.is_none() && is_codex_compaction_refusal(&failure.as_value()) {
                    self.restore_batch(start)?;
                    self.call("compaction.holdForRefusal", &[json!(agent_id), json!(thread_id), client_id.clone()])?;
                    self.call("mailboxSync.emitQueue", &[json!(agent_id)])?;
                    return Ok(());
                }
                if start.routine_thread.is_some() || !is_missing_provider_session_error(&failure.as_value(), &client_provider) {
                    return Err(error);
                }
                let unavailable = thread_id.clone();
                if same_client_answer(&self.call("conversation.loadedClientFor", &[json!(unavailable)])?, &client_id) {
                    self.call("conversation.unloadThread", &[json!(unavailable)])?;
                }
                thread_id = self.call("threads.ensureThread", &[agent.clone(), client_id.clone(), execution_thread.clone()])?.as_str().unwrap_or("").to_string();
                let response = self.start_turn(start, &turn, &thread_id, &snapshot, &mut sent_handoffs)?;
                if thread_id == unavailable {
                    self.call("threads.logRecovery", &[json!(agent_id), json!(client_provider), json!("resumed")])?;
                }
                response
            }
        };
        let turn_id = response.get("turn").and_then(|t| t.get("id")).cloned().unwrap_or(Value::Null);
        if !self.call_bool("hooks.turnEnded", std::slice::from_ref(&turn_id))? {
            snapshot["activeTurnId"] = turn_id.clone();
            self.put_snapshot(&snapshot);
        }
        start.confirmed = turn_id.as_str().map(str::to_string);
        self.state.busy_retries.remove(&agent_id);
        let lane_key = Lane { agent_id: agent_id.clone(), task_id: start.lane_id.clone() }.key();
        self.state.turn_models.retain(|(key, _, _)| key != &lane_key);
        self.state.turn_models.push((lane_key, turn_id.as_str().unwrap_or("").to_string(), start.requested_model.clone().unwrap_or_default()));
        for id in Self::batch_ids(start) {
            self.call("mailbox.markRunning", &[id, turn_id.clone()])?;
        }
        self.call("channels.accepted", &[json!(start.delivery_id), json!(thread_id), turn_id.clone()])?;
        if start.messaging_delivery {
            self.call("messaging.accepted", &[json!(start.delivery_id), json!(thread_id)])?;
        }
        if self.call_bool("hooks.turnEnded", std::slice::from_ref(&turn_id))? {
            for id in Self::batch_ids(start) {
                let current = self.call("mailbox.getDelivery", std::slice::from_ref(&id))?;
                let current = delivery(&current);
                if gs(current, "status") != Some("running") || current.get("turnId") != Some(&turn_id) {
                    continue;
                }
                self.call("mailbox.markTerminal", &[id.clone(), json!("interrupted"), Value::Null])?;
                if start.channel_delivery {
                    self.call("channels.deliveryFailed", &[id.clone(), json!(CHANNEL_START_FAILED)])?;
                }
                self.call("messaging.deliverySettled", &[id, json!("interrupted")])?;
            }
            let mut live = self.call("conversation.ensureSnapshot", &[json!(agent_id), json!(thread_id)])?;
            let same = gs(&live, "agentId") == gs(&snapshot, "agentId") && gs(&live, "threadId") == gs(&snapshot, "threadId");
            if same {
                live = snapshot.clone();
            } else if snapshot.get("activeTurnId") == Some(&turn_id) {
                snapshot["activeTurnId"] = Value::Null;
                self.put_snapshot(&snapshot);
            }
            if live.get("activeTurnId") == Some(&turn_id) {
                live["activeTurnId"] = Value::Null;
            }
            self.put_snapshot(&live);
            for id in Self::batch_ids(start) {
                live = self.synced(live, &id)?;
            }
            self.call("mailboxSync.emitQueue", &[json!(agent_id)])?;
            self.call("conversation.emitConversation", &[live])?;
        } else {
            let current = self.call("mailbox.getDelivery", &[json!(start.delivery_id)])?;
            let current = delivery(&current);
            if gs(current, "status") == Some("running") && current.get("turnId") == Some(&turn_id) {
                for id in Self::batch_ids(start) {
                    snapshot = self.synced(snapshot, &id)?;
                }
                self.call("mailboxSync.emitQueue", &[json!(agent_id)])?;
                self.call("conversation.emitConversation", &[snapshot.clone()])?;
            }
        }
        let sent = sent_handoffs.iter().find(|(t, _)| *t == thread_id).map(|(_, h)| json!(h)).unwrap_or(Value::Null);
        if let Err(error) = caught(self.call("threads.deletePendingHandoff", &[json!(thread_id), sent]))? {
            self.call("hooks.emitError", &[json!("history_handoff_cleanup_failed"), StartError::of(&error).shown(), json!(agent_id)])?;
        }
        Ok(())
    }

    /// `requireServedModel(configRevision)`.
    fn require_served_model(&mut self, model: &Value, provider: &str, revision: Value) -> Res<()> {
        if !self.call_bool("hooks.servesModel", &[model.clone(), json!(provider), revision])? {
            return Err(TurnError::Port(source_text("error.agent.endpointRemoved", &[])));
        }
        Ok(())
    }

    /// The snapshot message of one batch item.
    fn batch_message(&mut self, item: &Value, channel_delivery: bool) -> Res<Value> {
        let d = delivery(item);
        let kind = sender_kind(item);
        let item_id = gs(d, "id").unwrap_or("").to_string();
        let mut message = Map::new();
        message.insert("id".into(), json!(item_id));
        message.insert("author".into(), json!(if kind == "agent" { "agent" } else { "user" }));
        message.insert("source".into(), json!(match kind {
            "agent" => "agent",
            "routine" => "routine",
            _ => "user",
        }));
        let sender = gr(d, "sender").cloned().unwrap_or(Value::Null);
        if kind == "agent"
            && let Some(agent) = sender.get("agentId") {
                message.insert("senderAgentId".into(), agent.clone());
            }
        for key in ["replyToMessageId", "attachments"] {
            if let Some(value) = d.get(key) {
                message.insert(key.into(), value.clone());
            }
        }
        message.insert("delivery".into(), json!({ "id": item_id, "status": "starting", "position": null }));
        for key in ["text", "createdAt"] {
            if let Some(value) = d.get(key) {
                message.insert(key.into(), value.clone());
            }
        }
        message.insert("status".into(), json!("completed"));
        if kind == "agent" {
            message.insert("itemType".into(), json!("agent-exchange"));
            let mut exchange = Map::new();
            exchange.insert("direction".into(), json!("incoming"));
            if let Some(m) = d.get("messageId") {
                exchange.insert("messageId".into(), m.clone());
            }
            exchange.insert("senderAgentId".into(), sender.get("agentId").cloned().unwrap_or(Value::Null));
            exchange.insert("recipientAgentIds".into(), json!([d.get("recipientAgentId").cloned().unwrap_or(Value::Null)]));
            if let Some(reply) = d.get("replyToMessageId") {
                exchange.insert("replyToMessageId".into(), reply.clone());
            }
            exchange.insert("deliveries".into(), json!([]));
            if d.get("expectsReply") == Some(&json!(false)) {
                exchange.insert("expectsReply".into(), json!(false));
            }
            if let Some(task) = gs(item, "senderTaskId").filter(|t| !t.is_empty()) {
                exchange.insert("senderTaskId".into(), json!(task));
            }
            message.insert("exchange".into(), Value::Object(exchange));
        } else if self.call_bool("mailbox.isWelcomeDelivery", &[json!(item_id)])? {
            message.insert("itemType".into(), json!("agent_welcome"));
        } else if channel_delivery && self.call_bool("channels.resumesAfterSubtasks", &[json!(item_id)])? {
            message.insert("itemType".into(), json!("channel_resume"));
        }
        if kind == "routine" {
            message.insert("itemType".into(), json!("routine"));
            let mut routine = Map::new();
            for (to, from) in [("routineId", "routineId"), ("runId", "runId"), ("name", "routineName"), ("scheduledFor", "scheduledFor")] {
                if let Some(value) = sender.get(from) {
                    routine.insert(to.into(), value.clone());
                }
            }
            message.insert("routine".into(), Value::Object(routine));
        }
        Ok(Value::Object(message))
    }

    /// `promptInput(executionText)` of `startDelivery`.
    fn prompt_input(&mut self, start: &Start, snapshot: &Value, prompt: &Prompt, execution_text: Option<&str>) -> Res<Value> {
        let mut continued: Vec<String> = Vec::new();
        let mut inputs: Vec<Value> = Vec::new();
        for item in &start.batch {
            let d = delivery(item);
            let item_id = json!(gs(d, "id").unwrap_or(""));
            let resume = item.get("resumeAfterUsageLimit").filter(|r| !r.is_null());
            let resumed_turn = resume.and_then(|r| gs(r, "turnId")).unwrap_or("").to_string();
            let repeated = resume.is_some() && continued.contains(&resumed_turn);
            if resume.is_some() {
                continued.push(resumed_turn);
            }
            let routine = sender_kind(item) == "routine";
            let run = if routine { self.call("routines.runForDelivery", std::slice::from_ref(&item_id))? } else { Value::Null };
            let mut options = Map::new();
            options.insert("agentNames".into(), prompt.names.clone());
            options.insert("snapshot".into(), snapshot.clone());
            let routine_run = if run.is_null() { self.call("routines.linkedRunForDelivery", std::slice::from_ref(&item_id))? } else { run.clone() };
            options.insert("routineRun".into(), routine_run);
            let skipped = if truthy(&run) { self.call("routines.skippedBefore", std::slice::from_ref(&run))? } else { Value::Null };
            options.insert("skippedRoutineRuns".into(), skipped);
            let workflow = if routine { self.call("routines.workflowRunSource", std::slice::from_ref(&item_id))? } else { Value::Null };
            options.insert("workflowRunSource".into(), workflow);
            let woken = if routine { self.call("routines.wokenWaits", std::slice::from_ref(&item_id))? } else { json!([]) };
            options.insert("wokenWaits".into(), woken);
            let continues = routine && self.call_bool("routines.continuesWait", std::slice::from_ref(&item_id))?;
            options.insert("continuesWait".into(), json!(continues));
            let timezone = if routine { self.call("routines.timezoneForDelivery", std::slice::from_ref(&item_id))? } else { Value::Null };
            options.insert("routineTimezone".into(), timezone);
            let answered = self.answered_routine(d)?;
            options.insert("answeredRoutine".into(), answered);
            let follows = self.call("mailbox.followsUpOwnAnswer", std::slice::from_ref(d))?;
            options.insert("followsUpOwnAnswer".into(), follows);
            let report = self.task_report(item)?;
            options.insert("taskReport".into(), report);
            let waiting = self.task_report_waiting(item)?;
            options.insert("taskReportWaiting".into(), Value::Array(waiting.into_iter().map(Value::String).collect()));
            options.insert("tags".into(), prompt.tags.clone());
            let voice = self.call("hooks.liveVoiceRelayed", std::slice::from_ref(&item_id))?;
            options.insert("liveVoice".into(), voice);
            let chrome = self.call("hooks.fromChrome", std::slice::from_ref(&item_id))?;
            options.insert("fromChrome".into(), chrome);
            let external = self.call("messaging.ownsDelivery", &[item_id])? == json!(true);
            options.insert("externalChat".into(), json!(external));
            if let Some(text) = execution_text {
                options.insert("executionText".into(), json!(text));
            }
            let mut given = item.clone();
            if repeated
                && let Some(map) = given.as_object_mut() {
                    map.remove("resumeAfterUsageLimit");
                }
            inputs.push(self.call("deliveryContent.deliveryPromptInput", &[given, Value::Object(options)])?);
        }
        let input = combined_prompt_input(&Value::Array(inputs), &prompt.unanswered, &prompt.names, &prompt.still_working);
        let restarted: Vec<&Value> = start.batch.iter().filter(|c| c.get("restartedResult").is_some_and(truthy)).collect();
        let mut empty_answer = !start.batch.is_empty();
        for item in &start.batch {
            if !empty_answer {
                break;
            }
            let id = item.get("delivery").and_then(|d| d.get("id")).cloned().unwrap_or(Value::Null);
            empty_answer = !item.get("restartedResult").is_some_and(truthy)
                && !item.get("resumeAfterUsageLimit").is_some_and(truthy)
                && !item.get("planContinuation").is_some_and(truthy)
                && self.call_bool("hooks.runsAgainAfterEmptyAnswer", &[id])?;
        }
        if restarted.is_empty() && !empty_answer {
            return Ok(input);
        }
        Ok(restarted_result_input(&input, restarted.iter().any(|c| sender_kind(c) == "routine"), restarted.iter().any(|c| sender_kind(c) != "routine"), empty_answer))
    }

    /// `answeredRoutine(delivery)`.
    fn answered_routine(&mut self, d: &Value) -> Res<Value> {
        let kind = gs(gr(d, "sender").unwrap_or(&Value::Null), "kind");
        let Some(reply) = gs(d, "replyToMessageId").filter(|r| !r.is_empty() && kind == Some("agent")) else { return Ok(Value::Null) };
        let run = self.call("mailbox.routineDeliveryOfRequest", &[d.get("recipientAgentId").cloned().unwrap_or(Value::Null), json!(reply)])?;
        if sender_kind(&run) != "routine" || !self.runs_in_own_session(&run)? {
            return Ok(Value::Null);
        }
        let run_delivery = delivery(&run);
        Ok(json!({ "routineName": gr(run_delivery, "sender").and_then(|s| s.get("routineName")).cloned().unwrap_or(Value::Null), "task": run_delivery.get("text").cloned().unwrap_or(Value::Null) }))
    }

    fn own_task(context: &Value) -> bool {
        let d = delivery(context);
        sender_kind(context) == "agent" && gr(d, "sender").and_then(|s| gs(s, "agentId")) == gs(d, "recipientAgentId")
    }

    /// `taskReport(context)`.
    fn task_report(&mut self, context: &Value) -> Res<Value> {
        match gs(context, "senderTaskId").filter(|t| !t.is_empty()) {
            Some(task) if Self::own_task(context) => self.call("tasks.taskReport", &[json!(task)]),
            _ => Ok(Value::Null),
        }
    }

    /// `taskReportWaiting(context)`.
    fn task_report_waiting(&mut self, context: &Value) -> Res<Vec<String>> {
        let d = delivery(context);
        let Some(task) = gs(context, "senderTaskId").filter(|t| !t.is_empty()) else { return Ok(Vec::new()) };
        if !Self::own_task(context) {
            return Ok(Vec::new());
        }
        let recipient = d.get("recipientAgentId").cloned().unwrap_or(Value::Null);
        if self.call_bool("mailbox.taskBusy", &[recipient.clone(), json!(task)])?
            || self.call_bool("mailbox.taskRunsInProvider", &[recipient.clone(), json!(task)])?
            || self.call_bool("mailbox.taskAwaitsTeammate", &[recipient.clone(), json!(task)])?
        {
            return Ok(Vec::new());
        }
        let mut out: Vec<String> = Vec::new();
        for request in self.call("mailbox.heldRequestIdsOf", &[d.get("messageId").cloned().unwrap_or(Value::Null)])?.as_array().cloned().unwrap_or_default() {
            if self.call_bool("mailbox.hasReplyFrom", &[recipient.clone(), request.clone()])? || self.call_bool("mailbox.heldByTask", &[recipient.clone(), request.clone(), json!([task])])? {
                continue;
            }
            if let Some(sender) = self.call("mailbox.requestSenderAgentId", &[request])?.as_str()
                && !out.iter().any(|s| s == sender) {
                    out.push(sender.to_string());
                }
        }
        Ok(out)
    }

    /// `startTurn(providerThreadId)`.
    fn start_turn(&mut self, start: &Start, turn: &TurnParams, thread_id: &str, snapshot: &Value, sent: &mut Vec<(String, String)>) -> Res<Value> {
        let revision = self.call("providers.configRevision", std::slice::from_ref(&turn.client_id))?;
        self.require_served_model(&turn.turn_model, &turn.provider, revision)?;
        // `Effect.forkDetach(refreshAgentFileMap(agent))`: the project file map, written beside the turn start.
        self.call("scaffold.refreshAgentFileMap", std::slice::from_ref(&turn.agent))?;
        let agent_id = gs(&turn.agent, "id").unwrap_or("").to_string();
        let d = delivery(&start.context).clone();
        let mut params = Map::new();
        params.insert("threadId".into(), json!(thread_id));
        params.insert("model".into(), turn.turn_model.clone());
        params.insert("effort".into(), turn.turn_effort.clone());
        let current = self.agent_of(&agent_id)?.unwrap_or_else(|| turn.agent.clone());
        params.insert("sessionSettings".into(), self.call("sessionSettings.sessionSettingsOverrides", &[current])?);
        params.insert("clientUserMessageId".into(), json!(start.delivery_id));
        let resumes = start.context.get("resumeAfterUsageLimit").is_some_and(truthy);
        if (resumes || start.plan_note.is_some()) && turn.client_provider != "codex" {
            params.insert("clientTurnId".into(), self.call("crypto.randomUUID", &[])?);
        }
        let reply = gs(&d, "replyToMessageId").filter(|r| !r.is_empty());
        let optional = sender_kind(&start.context) == "agent" && d.get("expectsReply") == Some(&json!(false)) && (reply.is_none() || self.call_bool("mailbox.followsUpOwnAnswer", std::slice::from_ref(&d))?);
        params.insert("answerOptional".into(), json!(optional));
        let own_chat = self.in_own_chat(start, &agent_id, thread_id)?;
        params.insert("wakeAfterCommands".into(), json!(own_chat));
        params.insert("input".into(), self.input_for_thread(start, turn, thread_id, snapshot, sent)?);
        params.insert("cwd".into(), self.call("workspace.agentWorkingDirectory", std::slice::from_ref(&turn.agent))?);
        let shared = self.call("store.sharedRoot", &[])?;
        params.insert("runtimeWorkspaceRoots".into(), self.call("workspace.workspaceWritableRoots", &[turn.agent.clone(), shared])?);
        params.insert("approvalPolicy".into(), self.call("threads.approvalPolicy", std::slice::from_ref(&turn.agent))?);
        params.insert("approvalsReviewer".into(), json!("user"));
        let shared = self.call("store.sharedRoot", &[])?;
        params.insert("sandboxPolicy".into(), self.call("workspace.codexSandboxPolicy", &[turn.agent.clone(), shared])?);
        if (turn.client_provider == "codex" || turn.client_provider == "claude")
            && let Some(tier) = self.service_tier(&turn.agent, &turn.client_provider)? {
                params.insert("serviceTier".into(), tier);
            }
        self.call("threads.requestWithArchivedThreadRecovery", &[turn.agent.clone(), turn.client_id.clone(), json!("turn/start"), Value::Object(params)])
    }

    /// `inOwnChat(providerThreadId)`.
    fn in_own_chat(&mut self, start: &Start, agent_id: &str, thread_id: &str) -> Res<bool> {
        if start.plan_note.is_some() || start.task_id.is_some() || start.own_session || start.channel_delivery || start.messaging_delivery || !start.batch.iter().all(|c| sender_kind(c) == "user") {
            return Ok(false);
        }
        let public = self.call("conversation.publicThreadId", &[json!(agent_id), json!(thread_id)])?;
        let agent = self.call("store.get", &[json!(agent_id)])?;
        Ok(public == agent.get("threadId").cloned().unwrap_or(Value::Null))
    }

    /// `inputForThread(providerThreadId)`.
    fn input_for_thread(&mut self, start: &Start, turn: &TurnParams, thread_id: &str, snapshot: &Value, sent: &mut Vec<(String, String)>) -> Res<Value> {
        let handoff = self.call("threads.consumePendingHandoff", &[json!(thread_id)])?.as_str().map(str::to_string);
        let sends_delta = match (&turn.delta_input, start.channel_delivery, start.messaging_delivery) {
            (Some(_), true, _) => self.call_bool("channels.sendsDelta", &[json!(start.delivery_id), json!(thread_id)])?,
            (Some(_), false, true) => self.call_bool("messaging.sendsDelta", &[json!(start.delivery_id), json!(thread_id)])?,
            _ => false,
        };
        let input = if sends_delta {
            turn.delta_input.clone().unwrap_or(Value::Null)
        } else if let (Some(note), Some(handoff)) = (&start.plan_note, handoff.as_ref().filter(|h| handoff_has_history(h))) {
            let _ = handoff;
            let request = self.prompt_input(start, snapshot, &turn.prompt, turn.execution_text.as_deref())?;
            restated_continuation_input(&request, note)
        } else {
            turn.complete_input.clone()
        };
        let Some(handoff) = handoff else { return Ok(input) };
        sent.retain(|(t, _)| t != thread_id);
        sent.push((thread_id.to_string(), handoff.clone()));
        Ok(Value::Array(
            input
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .enumerate()
                .map(|(index, mut item)| {
                    if index == 0 && gs(&item, "type") == Some("text") {
                        let text = format!("{handoff}{CURRENT_MESSAGE_SEPARATOR}{}", gs(&item, "text").unwrap_or(""));
                        item["text"] = json!(text);
                    }
                    item
                })
                .collect(),
        ))
    }

    /// `#serviceTier(agent, provider)`: `None` = no `serviceTier` key.
    fn service_tier(&mut self, agent: &Value, provider: &str) -> Res<Option<Value>> {
        let agent_id = gs(agent, "id").unwrap_or("").to_string();
        let current = self.agent_of(&agent_id)?.unwrap_or_else(|| agent.clone());
        let mut models = self.call("providers.accountModels", &[json!(provider), current.get("providerAccountId").cloned().unwrap_or(Value::Null)])?.as_array().cloned().unwrap_or_default();
        models.extend(self.call("providers.listModels", &[])?.as_array().cloned().unwrap_or_default());
        let fast = current.get("fastMode");
        if fast == Some(&json!(false)) {
            return Ok(Some(Value::Null));
        }
        let Some(model) = models.iter().find(|m| gs(m, "provider") == Some(provider) && m.get("id") == current.get("model")) else { return Ok(None) };
        let tier = |key: &str| model.get(key).filter(|v| !v.is_null()).cloned();
        if fast.is_none_or(Value::is_null) {
            return Ok((provider == "codex" && tier("fastServiceTier").is_some_and(|t| truthy(&t))).then_some(Value::Null));
        }
        if current.get("ultrafast").is_some_and(truthy) {
            return Ok(Some(tier("ultrafastServiceTier").or_else(|| tier("fastServiceTier")).unwrap_or(Value::Null)));
        }
        Ok(Some(tier("fastServiceTier").unwrap_or(Value::Null)))
    }

    // ------------------------------------------------------------------ start errors

    /// The `Effect.catch` of `startDelivery`.
    fn start_failed(&mut self, slots: &mut TurnSlots, start: &mut Start, error: &StartError) -> Res<()> {
        let recipient_id = start.agent_id.clone();
        let d = delivery(&start.context).clone();
        let id = json!(start.delivery_id);
        if let Some(turn) = &start.confirmed {
            self.call("hooks.emitError", &[json!("delivery_reconciliation_pending"), error.shown(), json!(recipient_id)])?;
            self.call("mailboxSync.retryDeliveryReconciliation", &[json!(recipient_id), json!(turn), Value::Array(Self::batch_ids(start))])?;
            return Ok(());
        }
        let recipient = self.agent_of(&recipient_id)?;
        let value = error.as_value();
        let provider_stopped = error.kind() == "ProviderStoppedError";
        let settings_conflict = error.kind() == "ProviderSettingsConflictError";
        let lane_key = Lane { agent_id: recipient_id.clone(), task_id: start.lane_id.clone() }.key();
        let resume_timed_out = (provider_stopped || settings_conflict || is_request_timeout(&value, "thread/resume")) && self.may_retry_resume(&recipient_id, &lane_key);
        let waits = error.turn_active()
            || resume_timed_out
            || match &recipient {
                Some(agent) => self.call_bool("providers.signInRequired", &[agent["provider"].clone()])? && self.waits_for_sign_in(&d)?,
                None => false,
            };
        if waits {
            if (error.turn_active() || resume_timed_out) && self.state.drain_calls.get(&recipient_id).copied().unwrap_or(0) == start.drain_calls_at_start {
                self.state.provider_turn_holds.insert(lane_key.clone());
            }
            self.restore_batch(start)?;
            self.call("mailboxSync.emitQueue", &[json!(recipient_id)])?;
            if error.kind() == "ProviderSessionBusyError" || resume_timed_out {
                self.retry_busy_session(&recipient_id)?;
            }
            return Ok(());
        }
        let model_limited = error.kind() == "ProviderModelLimitedError";
        if (error.kind() == "ProviderModelNotOfferedError" || model_limited) && !start.channel_delivery && !start.messaging_delivery && self.call_bool("hooks.mayFailOver", &[json!(recipient_id)])? {
            if model_limited {
                self.call("hooks.redactMcp", &[json!(error.message())])?;
                let delay = provider_reset_delay_ms(error.message(), self.state.now).map_or(Value::Null, number);
                self.call("usageLimits.failed", &[json!(recipient_id), opt(start.requested_model.as_deref()), delay])?;
            } else {
                self.call("usageLimits.notOffered", &[json!(recipient_id), opt(start.requested_model.as_deref())])?;
            }
            self.restore_batch(start)?;
            self.call("mailboxSync.emitQueue", &[json!(recipient_id)])?;
            if !self.call_bool("hooks.followUsageLimit", &[json!(recipient_id)])? {
                self.state.provider_turn_holds.insert(lane_key);
            }
            return Ok(());
        }
        let session_start_timed_out = is_request_timeout(&value, "thread/start");
        if (start.provider_start_failed || session_start_timed_out) && start.batch.len() == 1
            && let Some(agent) = recipient.as_ref()
                && self.may_retry_start(&start.context, error, start.lane_id.as_deref())? {
                    let provider = gs(agent, "provider").unwrap_or("").to_string();
                    if self.retry_schedule(&start.delivery_id, &recipient_id, &provider, false)? {
                        self.restore_batch(start)?;
                        self.call("mailboxSync.emitQueue", &[json!(recipient_id)])?;
                        self.call("hooks.redactMcp", &[json!(error.message())])?;
                        return Ok(());
                    }
                }
        self.retry_forget(&start.delivery_id)?;
        if is_request_timeout(&value, "turn/start") {
            start.turn_may_run = true;
            self.call("channels.deliveryUncertain", std::slice::from_ref(&id))?;
            let text = source_text("error.backend.turnStartUnconfirmed", &[("provider", error.provider_name())]);
            self.call("hooks.emitError", &[json!("delivery_start_unconfirmed"), json!(text), json!(recipient_id)])?;
            self.state.next_token += 1;
            let pending = Unconfirmed { token: self.state.next_token, agent_id: recipient_id.clone(), ids: Self::batch_ids(start).iter().map(|v| v.as_str().unwrap_or("").to_string()).collect(), reservation: start.reservation.clone(), routine_thread: start.routine_thread.clone() };
            for id in &pending.ids {
                self.state.unconfirmed.retain(|(d, _)| d != id);
                self.state.unconfirmed.push((id.clone(), pending.token));
            }
            // `Effect.forkDetach`: the sleep starts when the lane's fiber has ended
            self.state.forks.push((TURN_START_GRACE_MS, Timer::Unconfirmed(pending)));
            return Ok(());
        }
        let detail = self.call("hooks.redactMcp", &[json!(error.message())])?.as_str().unwrap_or("").to_string();
        let thread_in_use = is_codex_thread_in_use(&value);
        let stopped_key = if provider_stopped {
            Some("error.provider.stoppedBeforeStart")
        } else if session_start_timed_out {
            Some("error.provider.sessionStartTimedOut")
        } else if is_request_timeout(&value, "thread/resume") {
            Some("error.provider.sessionResumeTimedOut")
        } else {
            None
        };
        let stopped_reason = match (stopped_key, recipient.as_ref()) {
            (Some(key), Some(agent)) => Some(source_text(key, &[("provider", provider_name(gs(agent, "provider").unwrap_or("")))])),
            _ => None,
        };
        let reason = if thread_in_use { source_text("error.provider.codexThreadInUse", &[]) } else { stopped_reason.clone().unwrap_or_else(|| detail.clone()) };
        if !start.messaging_delivery && is_plan_limit_diagnostic(&reason) {
            let reached = [json!(recipient_id), Value::Null, opt(start.requested_model.as_deref())];
            if !start.channel_delivery {
                self.restore_batch(start)?;
                self.call("mailboxSync.emitQueue", &[json!(recipient_id)])?;
                self.call("usageLimits.reached", &reached)?;
                return Ok(());
            }
            self.call("usageLimits.reached", &reached)?;
            let resumes = start.context.get("resumeAfterUsageLimit").is_some_and(truthy);
            if resumes && self.call_bool("hooks.mayContinueOnBackup", &[json!(recipient_id)])? && self.call_bool("hooks.requeueChannelDelivery", &[id.clone(), json!(true)])? {
                self.call("mailbox.restoreQueued", std::slice::from_ref(&id))?;
                self.call("mailboxSync.emitQueue", &[json!(recipient_id)])?;
                self.state.requeued_at_limit.insert(recipient_id);
                return Ok(());
            }
            if self.call_bool("hooks.requeueChannelDelivery", std::slice::from_ref(&id))? {
                self.call("mailbox.markTerminal", &[id.clone(), json!("interrupted"), Value::Null])?;
                self.call("mailboxSync.emitQueue", &[json!(recipient_id)])?;
                self.state.requeued_at_limit.insert(recipient_id);
                return Ok(());
            }
        }
        self.call("mailbox.markTerminal", &[id.clone(), json!("failed"), json!(reason)])?;
        for companion in Self::batch_ids(start) {
            if companion != id {
                self.call("mailbox.restoreQueued", &[companion])?;
            }
        }
        self.call("mailboxSync.emitQueue", &[json!(recipient_id)])?;
        match caught(self.call("mailbox.answerFailedRequest", std::slice::from_ref(&id)))? {
            Ok(requester) => {
                if truthy(&requester) {
                    self.call("mailboxSync.emitQueue", &[requester])?;
                }
            }
            Err(failure) => {
                self.call("hooks.emitError", &[json!("failed_request_answer_failed"), StartError::of(&failure).shown(), json!(recipient_id)])?;
            }
        }
        let start_reason = self.start_reason(recipient.as_ref(), error)?;
        self.call("channels.deliveryFailed", &[id.clone(), json!(start_reason.clone().unwrap_or_else(|| CHANNEL_START_FAILED.to_string()))])?;
        self.call("messaging.deliveryFailed", &[id.clone(), opt(start_reason.as_deref())])?;
        let shown = if thread_in_use || stopped_reason.is_some() { json!(reason) } else { error.shown() };
        self.call("hooks.emitError", &[json!("delivery_start_failed"), shown, json!(recipient_id)])?;
        self.schedule_drain(slots, &recipient_id, true)?;
        if sender_kind(&start.context) == "agent"
            && let Some(sender) = gr(&d, "sender").and_then(|s| gs(s, "agentId")) {
                let sender = sender.to_string();
                self.schedule_drain(slots, &sender, true)?;
            }
        Ok(())
    }

    /// `#mayRetryStart(context, error, laneId)`.
    fn may_retry_start(&mut self, context: &Value, error: &StartError, lane: Option<&str>) -> Res<bool> {
        if sender_kind(context) != "routine" || crate::folder_access::is_blocked_folder_text(error.message()) {
            return Ok(false);
        }
        let id = json!(id_of(context));
        if self.call_bool("channels.store.assignmentForDelivery", std::slice::from_ref(&id))? || self.call_bool("messaging.ownsDelivery", &[id])? || error.kind() == "ProviderSignInError" {
            return Ok(false);
        }
        if self.call("userErrors.classifyUserError", &[error.shown()])?.as_str() == Some("auth") {
            return Ok(false);
        }
        let agent = gs(delivery(context), "recipientAgentId").unwrap_or("").to_string();
        self.only_routine_runs_queued(&agent, lane)
    }

    /// `#startReason(recipient, error)`.
    fn start_reason(&mut self, recipient: Option<&Value>, error: &StartError) -> Res<Option<String>> {
        if is_codex_thread_in_use(&error.as_value()) {
            return Ok(Some(source_text("error.provider.codexThreadInUse", &[])));
        }
        let Some(recipient) = recipient else { return Ok(None) };
        let provider = gs(recipient, "provider").unwrap_or("").to_string();
        let status = self.call("providers.status", &[])?;
        let status_text = ga(&status, "providers").iter().find(|s| gs(s, "id") == Some(provider.as_str())).and_then(|s| gs(s, "message")) == Some(error.message());
        if status_text {
            let keys = self.call("i18n.matchingSourceKeys", &[json!(error.message())])?;
            if keys.as_array().is_some_and(|k| k.iter().any(|k| PROVIDER_MISSING_KEYS.contains(&k.as_str().unwrap_or("")))) {
                return Ok(Some(error.message().to_string()));
            }
        }
        let sign_in = error.kind() == "ProviderSignInError" || (self.call_bool("providers.signInRequired", &[json!(provider)])? && status_text);
        if sign_in && self.call_bool("i18n.isFixedSourceText", &[json!(error.message())])? {
            return Ok(Some(error.message().to_string()));
        }
        if sign_in || self.call("userErrors.classifyUserError", &[error.shown()])?.as_str() == Some("auth") {
            return Ok(Some(source_text("error.provider.signInExpired", &[("provider", provider_name(&provider))])));
        }
        Ok(None)
    }

    // ------------------------------------------------------------------ retries

    /// Starts the sleeps of the effects that the last fiber forked (`timers.set`), in fork order.
    pub(super) fn start_forks(&mut self) -> Res<()> {
        while !self.state.forks.is_empty() {
            let (delay, timer) = self.state.forks.remove(0);
            let handle = self.call("timers.set", &[json!(delay)])?;
            self.state.timers.push((handle, timer));
        }
        Ok(())
    }

    fn busy_entry(&mut self, agent_id: &str) -> &mut SessionRetry {
        if !self.state.busy_retries.contains_key(agent_id) {
            self.state.next_token += 1;
            let generation = self.state.next_token;
            self.state.busy_retries.insert(agent_id.to_string(), SessionRetry { generation, ..SessionRetry::default() });
        }
        self.state.busy_retries.get_mut(agent_id).expect("entry")
    }

    /// `#retryBusySession(agentId)`.
    fn retry_busy_session(&mut self, agent_id: &str) -> Res<()> {
        let entry = self.busy_entry(agent_id);
        if entry.waiting {
            return Ok(());
        }
        entry.waiting = true;
        // A JS number counts on far past any real run; the wait is the cap long before `u32::MAX`.
        entry.refusals = entry.refusals.saturating_add(1);
        let generation = entry.generation;
        let delay = busy_retry_delay_ms(entry.refusals);
        // `Effect.forkDetach(retry.pipe(Effect.delay(delay)))`: the sleep starts when the lane's fiber has ended
        self.state.forks.push((delay, Timer::BusyRetry { agent_id: agent_id.to_string(), generation }));
        Ok(())
    }

    /// `#mayRetryResume(agentId, lane)`.
    fn may_retry_resume(&mut self, agent_id: &str, lane: &str) -> bool {
        let entry = self.busy_entry(agent_id);
        let tries = entry.resume_timeouts.iter().find(|(l, _)| l == lane).map_or(0, |(_, t)| *t);
        if tries >= SESSION_RESUME_TIMEOUT_RETRIES {
            entry.resume_timeouts.retain(|(l, _)| l != lane);
            if entry.resume_timeouts.is_empty() && !entry.waiting {
                self.state.busy_retries.remove(agent_id);
            }
            return false;
        }
        match entry.resume_timeouts.iter_mut().find(|(l, _)| l == lane) {
            Some((_, t)) => *t = tries + 1,
            None => entry.resume_timeouts.push((lane.to_string(), tries + 1)),
        }
        true
    }

    /// `#startRetry.schedule(...)` with its timer as a port.
    pub(super) fn retry_schedule(&mut self, delivery_id: &str, agent_id: &str, provider: &str, repeat_last: bool) -> Res<bool> {
        if let Some(at) = self.state.timers.iter().position(|(_, t)| matches!(t, Timer::StartRetry { delivery_id: d, .. } if d == delivery_id)) {
            let (handle, _) = self.state.timers.remove(at);
            self.call("timers.clear", &[handle])?;
        }
        let attempts = self.state.retry_attempts.get(delivery_id).copied().unwrap_or(0);
        let now = self.state.now as f64;
        self.state.start_retry.set_now(now);
        if !self.state.start_retry.schedule(delivery_id, agent_id, provider, repeat_last) {
            return Ok(false);
        }
        let delay = START_RETRY_DELAYS_MS.get(attempts).copied().unwrap_or(START_RETRY_DELAYS_MS[2]);
        self.state.retry_attempts.insert(delivery_id.to_string(), attempts + 1);
        let handle = self.call("timers.set", &[json!(delay)])?;
        self.state.timers.push((handle, Timer::StartRetry { delivery_id: delivery_id.to_string(), agent_id: agent_id.to_string(), provider: provider.to_string(), due: now + delay as f64 }));
        Ok(true)
    }

    /// `#startRetry.forget(deliveryId)` with its timer as a port.
    pub(super) fn retry_forget(&mut self, delivery_id: &str) -> Res<()> {
        if let Some(at) = self.state.timers.iter().position(|(_, t)| matches!(t, Timer::StartRetry { delivery_id: d, .. } if d == delivery_id)) {
            let (handle, _) = self.state.timers.remove(at);
            self.call("timers.clear", &[handle])?;
        }
        self.state.retry_attempts.remove(delivery_id);
        self.state.start_retry.forget(delivery_id);
        Ok(())
    }

    /// `#retryRoutineStart(deliveryId, agentId, provider)`.
    pub(super) fn retry_routine_start(&mut self, slots: &mut TurnSlots, delivery_id: &str, agent_id: &str, provider: &str) -> Res<()> {
        if self.call_bool("hooks.isStopping", &[])? {
            return Ok(());
        }
        let current = self.call("mailbox.getDelivery", &[json!(delivery_id)])?;
        if gs(delivery(&current), "status") != Some("queued") {
            return self.retry_forget(delivery_id);
        }
        let agent = self.agent_of(agent_id)?;
        if agent.as_ref().is_none_or(|a| gs(a, "provider") != Some(provider)) {
            self.retry_forget(delivery_id)?;
            return self.schedule_drain(slots, agent_id, true);
        }
        let _ = caught(self.call("providers.refreshProvider", &[json!(provider)]))?;
        let status = self.call("providers.status", &[])?;
        let available = ga(&status, "providers").iter().any(|row| gs(row, "id") == Some(provider) && gs(row, "state") == Some("available"));
        if !available {
            let ready = self.call_bool("providers.isReady", &[])?;
            if self.retry_schedule(delivery_id, agent_id, provider, !ready)? {
                return Ok(());
            }
        }
        self.schedule_drain(slots, agent_id, true)
    }

    // ------------------------------------------------------------------ unconfirmed starts

    /// `#settleUnstarted(agentId, deliveryIds, releaseReservation, routineThreadId, resumed)` and the `ensuring` after it.
    pub(super) fn settle_unstarted(&mut self, slots: &mut TurnSlots, pending: &Unconfirmed, resumed: bool) -> Res<()> {
        let out = match caught(self.settle_unstarted_body(slots, pending, resumed))? {
            Ok(()) => Ok(()),
            Err(error) => self.call("hooks.emitError", &[json!("delivery_start_unconfirmed"), StartError::of(&error).shown()]).map(|_| ()),
        };
        self.state.unconfirmed.retain(|(_, token)| *token != pending.token);
        out
    }

    fn settle_unstarted_body(&mut self, slots: &mut TurnSlots, pending: &Unconfirmed, resumed: bool) -> Res<()> {
        if self.call_bool("hooks.isStopping", &[])? {
            return Ok(());
        }
        let mut settled = false;
        for id in &pending.ids {
            let current = self.call("mailbox.getDelivery", &[json!(id)])?;
            let current = delivery(&current);
            if gs(current, "status") != Some("starting") || current.get("turnId").is_some_and(truthy) {
                continue;
            }
            self.call("mailbox.markTerminal", &[json!(id), json!("interrupted"), json!(source_text("error.backend.turnNotStarted", &[]))])?;
            if self.call_bool("channels.store.assignmentForDelivery", &[json!(id)])? {
                self.call("channels.deliveryFailed", &[json!(id), json!(CHANNEL_START_FAILED)])?;
            }
            self.call("messaging.deliverySettled", &[json!(id), json!("interrupted")])?;
            settled = true;
        }
        if !settled {
            return Ok(());
        }
        if let Some(thread) = &pending.routine_thread {
            self.call("threads.closeRoutineThread", &[json!(thread)])?;
        }
        self.call("memory.releaseTurn", std::slice::from_ref(&pending.reservation))?;
        self.call("mailboxSync.emitQueue", &[json!(pending.agent_id)])?;
        if !resumed {
            self.call("hooks.emitError", &[json!("delivery_start_unconfirmed"), json!(source_text("error.backend.turnStartAbandoned", &[])), json!(pending.agent_id)])?;
        }
        self.schedule_drain(slots, &pending.agent_id, true)
    }
}

impl StartError {
    fn as_value(&self) -> Value {
        self.0.clone()
    }
}

/// `restatedContinuationInput(request, note)`.
fn restated_continuation_input(request: &Value, note: &str) -> Value {
    Value::Array(
        request
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .enumerate()
            .map(|(index, mut item)| {
                if index == 0 && gs(&item, "type") == Some("text") {
                    let text = format!("{RESTATED_HEADER}{CURRENT_MESSAGE_SEPARATOR}{}\n\n{note}", gs(&item, "text").unwrap_or(""));
                    item["text"] = json!(text);
                }
                item
            })
            .collect(),
    )
}

/// The prompt pieces that every `promptInput` of one start shares.
struct Prompt {
    names: Value,
    tags: Value,
    unanswered: Vec<String>,
    still_working: Vec<String>,
}

/// The values of `startTurn` that do not change between its two tries.
struct TurnParams {
    agent: Value,
    client_id: Value,
    client_provider: String,
    provider: String,
    turn_model: Value,
    turn_effort: Value,
    delta_input: Option<Value>,
    complete_input: Value,
    execution_text: Option<String>,
    prompt: Prompt,
}

/// The client that the drain passes on from the answer of `providers.ensureAgentClient`: an id (text), a client of the
/// host's port table (`{$client, provider, ...}`, passed whole: the ports and the thread lifecycle decode it), or
/// `{id, provider}` (its id).
fn drain_client(answer: &Value) -> Value {
    if answer.is_string() || answer.get("$client").is_some() {
        return answer.clone();
    }
    answer.get("id").cloned().unwrap_or(Value::Null)
}

/// `loadedClientFor(threadId) === client`: the same client id (TS compares the objects; here an id, a `$client` or an
/// `{id}` record name the client). No client is never the same.
fn same_client_answer(answer: &Value, client: &Value) -> bool {
    use crate::thread_lifecycle::ctx::client_id_of;
    client_id_of(client).is_some() && client_id_of(answer) == client_id_of(client)
}

#[cfg(test)]
mod tests {
    use super::super::{Ctx, DrainState};
    use super::*;
    use crate::turn_lifecycle::{PortResult, TurnPorts};

    /// `Math.min(15_000 * 2 ** (refusals - 1), 120_000)` in JS numbers (f64; `2 ** 1100` is `Infinity`).
    fn js_delay(refusals: u32) -> f64 {
        (15_000.0 * 2f64.powf(f64::from(refusals) - 1.0)).min(120_000.0)
    }

    #[test]
    fn busy_wait_is_the_js_float_maths_for_every_count() {
        let counts = (1..=2_000).chain([4_095, 4_096, u32::MAX / 2, u32::MAX - 1, u32::MAX]);
        for refusals in counts {
            assert_eq!(busy_retry_delay_ms(refusals) as f64, js_delay(refusals), "{refusals} refusals");
        }
        assert_eq!([1, 2, 3, 4, 5].map(busy_retry_delay_ms), [15_000, 30_000, 60_000, 120_000, 120_000]);
        // Around the old overflow (2^50 * 15 000 > i64::MAX) and the end of `checked_pow` (2^63).
        for refusals in [50, 51, 52, 63, 64, 65] {
            assert_eq!(busy_retry_delay_ms(refusals), 120_000, "{refusals} refusals");
        }
    }

    /// RT-WIRE3 item 9: the host answers `providers.ensureAgentClient` with an encoded client; the drain passes it on
    /// whole (its id was read as `id` and was null: "threads.ensureThread: invalid parameter client").
    #[test]
    fn an_encoded_client_goes_on_whole() {
        let encoded = json!({ "$client": "c1", "provider": "codex", "readsHistory": true });
        assert_eq!(drain_client(&encoded), encoded);
        assert_eq!(drain_client(&json!("c2")), json!("c2"));
        assert_eq!(drain_client(&json!({ "id": "c3", "provider": "claude" })), json!("c3"));
        assert_eq!(drain_client(&json!({})), Value::Null);
        assert!(same_client_answer(&json!({ "$client": "c1" }), &encoded));
        assert!(same_client_answer(&json!("c2"), &json!("c2")));
        assert!(!same_client_answer(&json!({ "$client": "c9" }), &encoded));
        assert!(!same_client_answer(&Value::Null, &Value::Null));
        assert!(!same_client_answer(&Value::Null, &encoded));
    }

    struct NoPorts;
    impl TurnPorts for NoPorts {
        fn call(&mut self, name: &str, _args: &[Value]) -> PortResult {
            panic!("no port call expected, got {name}")
        }
        fn put_snapshot(&mut self, _agent_id: &str, _thread_id: &str, _snapshot: &Value) {}
    }

    /// The refusal count stops at `u32::MAX` (a JS number keeps counting) and every wait there is still 2 minutes, never 0.
    #[test]
    fn refusal_count_saturates_and_the_wait_stays_two_minutes() {
        let mut state = DrainState::default();
        state.busy_retries.insert("a1".into(), SessionRetry { generation: 1, refusals: u32::MAX - 1, ..SessionRetry::default() });
        let mut ports = NoPorts;
        let mut ctx = Ctx { state: &mut state, ports: &mut ports, failure: None };
        for _ in 0..3 {
            ctx.retry_busy_session("a1").unwrap();
            // A second refusal while a retry waits changes nothing (`entry.waiting`).
            ctx.retry_busy_session("a1").unwrap();
            ctx.state.busy_retries.get_mut("a1").unwrap().waiting = false;
        }
        assert_eq!(ctx.state.busy_retries["a1"].refusals, u32::MAX);
        let delays: Vec<i64> = ctx.state.forks.iter().map(|(delay, _)| *delay).collect();
        assert_eq!(delays, [120_000, 120_000, 120_000]);
    }
}
