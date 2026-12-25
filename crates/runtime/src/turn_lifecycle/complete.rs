//! `turn/completed`, `#holdNoAnswer` and `#completeTurn` of the turn lifecycle (`src/backend/agent/turn-lifecycle.ts`).
//!
//! `#completeTurn` runs in two parts. Part A runs up to the finish check; when the check has to wait for the model, the
//! state of the completion is kept as a [`Completion`] and part B runs when the check ends (see the module docs of
//! `turn_lifecycle`). Otherwise both parts run at once.
use super::answer_files::answer_file_paths;
use super::causes::classify_failure;
use super::errors::{CONTINUE_CAUSES, failure_signal, js_number};
use super::notify::sync_call;
use super::subagents::{CONVERSATION_PLAN_ITEM_TYPE, mark_incomplete_media_generation, normalize_completion_status, stop_running_subagents};
use super::texts::{is_refused_gemini_token, no_answer_checked, no_result_note, provider_descriptor, provider_name, source_text};
use super::util::{ga, gr, gs, iso, latest_turn_answer, messages, messages_mut, parse_any_iso, set, some_text, text_of};
use super::{After, HeldError, LastResult, PendingCheck, Res, RunningTurn, SourceInfo, TurnError, TurnLifecycle, TurnPorts, call, call_bool, call_str, strings_of};
use crate::finish_check::finish_check_gap;
use crate::js_text::{js_regex, js_trim, utf16_head, utf16_tail};
use crate::memory::agent_memories::MemoryChange;
use crate::memory::changes::memory_changes_message;
use crate::plan_continuation::{promises_work, waits_for_user};
use crate::provider_errors::refused_session_failure;
use crate::quiet_runs::{answered_request_id, is_no_update_answer, quiet_run_steps_message, settle_quiet_channel_turn, settle_quiet_routine_turn, teammate_request, writes_no_answer};
use crate::thread_registry::OrderedMap;
use crate::turn_traces::{ToolOutcome, trace_message};
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::sync::OnceLock;

const TURN_USAGE_MARGIN_MS: i64 = 3_600_000;
const ENDED_TASK_REPORT_REASON_LIMIT: usize = 2_000;
const AUTO_RESULT_KEY_PREFIX: &str = "auto-result:";
const TEMPORARY_REQUEST_CAUSES: [&str; 6] = ["stalled", "timeout", "network", "provider_unavailable", "rate_limit", "empty_answer"];
const FINISH_CHECK_CONTEXT_MESSAGES: usize = 6;
const INSTRUCTIONS_FILE_LIMIT: usize = 32_000;
pub(crate) const WORK_STEPS_LIMIT: usize = 6_000;
const NO_ANSWER_NOTICE_ITEM_TYPE: &str = "no-answer-notice";
const PLAN_CONTINUATION_ITEM_TYPE: &str = "plan-continuation";
const SIGN_IN_FAILURE_ITEM_TYPE_PREFIX: &str = "sign-in-failure:";
const INSTRUCTIONS_CHANGE_ITEM_TYPE: &str = "instructions-change";

// ---------------------------------------------------------------------- small readers of a delivery context

pub(crate) fn delivery_of(context: &Value) -> &Value {
    context.get("delivery").unwrap_or(&Value::Null)
}

fn slash_command_of(deliveries: &[Value]) -> Option<String> {
    let [only] = deliveries else { return None };
    slash_command_invocation(gs(delivery_of(only), "text").unwrap_or(""))
}

pub fn slash_command_invocation(text: &str) -> Option<String> {
    let rest = js_trim(text).strip_prefix('/')?;
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    let name = &rest[..end];
    (!name.is_empty() && !name.contains('/')).then(|| format!("/{name}"))
}

pub(crate) fn delivery_id(context: &Value) -> &str {
    gs(delivery_of(context), "id").unwrap_or("")
}

pub(crate) fn sender_kind(delivery: &Value) -> &str {
    gs(gr(delivery, "sender").unwrap_or(&Value::Null), "kind").unwrap_or("")
}

pub(crate) fn sender_agent(delivery: &Value) -> Option<&str> {
    gs(gr(delivery, "sender").unwrap_or(&Value::Null), "agentId")
}

pub(crate) fn has_channel(context: &Value) -> bool {
    context.get("channelId").is_some_and(|v| !v.is_null())
}

fn present(value: Option<&Value>) -> bool {
    value.is_some_and(|v| !v.is_null())
}

fn opt(value: Option<&str>) -> Value {
    value.map_or(Value::Null, |v| json!(v))
}

fn keep_newest(turns: &mut Vec<String>, turn_id: &str) {
    if !turns.iter().any(|t| t == turn_id) {
        turns.push(turn_id.to_string());
    }
    if turns.len() > super::ENDED_TURN_LIMIT {
        turns.remove(0);
    }
}

/// `[...new Set(list)]`.
pub(crate) fn unique(list: Vec<Value>) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    for v in list {
        if !out.contains(&v) {
            out.push(v);
        }
    }
    out
}

/// `[a, b].filter(Boolean).join("\n\n").slice(-6000)`.
pub(crate) fn join_steps(parts: &[Option<&str>]) -> String {
    let kept: Vec<&str> = parts.iter().flatten().copied().filter(|p| !p.is_empty()).collect();
    utf16_tail(&kept.join("\n\n"), WORK_STEPS_LIMIT)
}

/// `isEmptyAttemptText(message, turnId)`.
pub(crate) fn is_empty_attempt_text(message: &Value, turn_id: &str) -> bool {
    gs(message, "author") == Some("assistant")
        && gs(message, "turnId") == Some(turn_id)
        && matches!(gs(message, "itemType"), Some("agentMessage" | "commentary"))
        && js_trim(text_of(message)).is_empty()
        && !message.get("attachments").and_then(Value::as_array).is_some_and(|a| !a.is_empty())
        && !present(message.get("imageGeneration"))
        && !present(message.get("videoGeneration"))
}

/// `showsOutput(message)`.
fn shows_output(message: &Value) -> bool {
    gs(message, "author") != Some("user")
        && gs(message, "itemType") != Some("commentary")
        && (!js_trim(text_of(message)).is_empty()
            || message.get("attachments").and_then(Value::as_array).is_some_and(|a| !a.is_empty())
            || message.get("imageGeneration").is_some()
            || message.get("videoGeneration").is_some()
            || message.get("questionPrompt").is_some()
            || message.get("uiBlock").is_some())
}

/// `replaysStartedResult(context)`.
fn replays_started_result(context: &Value) -> bool {
    context.get("restartedResult") == Some(&json!(true)) && context.get("restartedTurnId").is_some() && answered_request_id(delivery_of(context)).is_some()
}

/// Which teammate requests count as answered in `#quietRoutineTurn`.
pub(crate) enum Answered<'a> {
    No,
    Always,
    Ask(&'a ResultAsk<'a>),
}

/// What a quiet-routine check asks of a teammate request: has its result been sent by this turn?
pub(crate) struct ResultAsk<'a> {
    turn_id: &'a str,
    thread: Option<&'a str>,
    deliveries: &'a [Value],
    answer: Option<&'a str>,
}

/// The state of a completion that waits for its finish check.
#[derive(Clone)]
pub struct Completion {
    agent_id: String,
    thread_id: String,
    turn_id: String,
    status: String,
    running: Option<RunningTurn>,
    trace: Option<Value>,
    no_update_steps: HashSet<String>,
    no_update_called: bool,
    reported_failure: Option<String>,
    failure_cause: Option<String>,
    refused: bool,
    limited: bool,
    token_refused: bool,
    failure: Option<String>,
    memory_changes: Vec<MemoryChange>,
    instructions_change: Value,
    routine_session: bool,
    should_compact: bool,
    public: String,
    snapshot: Value,
    deliveries: Vec<Value>,
    task_turn: bool,
    channel_turn: bool,
    lane_task: Option<String>,
    compaction_continuation: Value,
    outcome: String,
    own_lane: bool,
    answer_text: Option<String>,
    latest: Option<Value>,
    marker_answer: bool,
    quiet: bool,
    quiet_turn: bool,
    awaits_earlier: bool,
    proposed: Value,
}

impl TurnLifecycle {
    // ------------------------------------------------------------------ turn/completed

    pub(crate) fn turn_completed_event(&mut self, ports: &mut dyn TurnPorts, params: &Value, thread_id: Option<String>, agent_id: Option<String>, source: &SourceInfo) -> Res<()> {
        let turn_value = gr(params, "turn").unwrap_or(&Value::Null);
        if let (Some(thread), None) = (&thread_id, &agent_id) {
            let id = gs(turn_value, "id");
            if self.codex_child_turns.get(thread).is_some_and(|(t, _)| Some(t.as_str()) == id) {
                self.codex_child_turns.delete(thread);
                self.end_codex_child_turn(ports, thread, gs(turn_value, "status"))?;
            }
            return Ok(());
        }
        let (Some(thread_id), Some(agent_id)) = (thread_id, agent_id) else { return Ok(()) };
        let Some(turn_id) = some_text(gs(turn_value, "id")).map(str::to_string) else { return Ok(()) };
        let reported = gs(turn_value, "status").unwrap_or("completed").to_string();
        let no_answer = reported == "completed" && turn_value.get("handledCommand") != Some(&json!(true)) && self.hold_no_answer(ports, &agent_id, &thread_id, &turn_id, source)?;
        let quiet_ends = (reported == "failed" && self.quiet_empty_answers.contains(&turn_id)) || (reported == "interrupted" && self.quiet_stops.contains(&turn_id));
        let status = if quiet_ends && !self.turn_errors.has(&turn_id) {
            "completed".to_string()
        } else {
            let held_stop = reported == "interrupted" && (self.compaction_failures.get(&turn_id).is_some_and(|h| h.stalled) || self.failover_turns.get(&turn_id).is_some_and(|f| f.moves_to_backup));
            let fails_here = if held_stop {
                let task = self.task_for_thread(ports, &agent_id, &thread_id)?;
                !call_bool(ports, "hooks.turnStopped", &[json!(agent_id), opt(task.as_deref()), json!(turn_id)])?
            } else {
                false
            };
            if fails_here || no_answer { "failed".to_string() } else { reported }
        };
        if status != "failed" {
            self.drop_capacity_hand_off(&turn_id);
        }
        if status == "failed" && !self.turn_errors.has(&turn_id) {
            let model = self.turn_model(ports, &agent_id, &turn_id)?;
            let cause = classify_failure(gr(turn_value, "error"), "");
            call(ports, "hooks.emitFailure", &[json!({ "code": "agent_error", "agentId": agent_id, "turnId": turn_id, "provider": source.provider, "model": model, "causeCode": cause })])?;
        }
        call(ports, "attention.clearForTurn", &[json!(thread_id), json!(turn_id), json!(status == "completed")])?;
        if self.observed_compactions.get(&thread_id).map(String::as_str) == Some(turn_id.as_str()) {
            self.observed_compactions.delete(&thread_id);
            self.clear_compaction_deadline(ports, &thread_id)?;
            call(ports, "compaction.observeCompaction", &[json!(thread_id), json!(if status == "completed" { "completed" } else { "failed" })])?;
        }
        call(ports, "compaction.threadTurnEnded", &[json!(thread_id)])?;
        if call_bool(ports, "compaction.isCompactionTurn", &[json!(thread_id), json!(turn_id)])? {
            call(ports, "compaction.finish", &[json!(agent_id), json!(thread_id), json!(status)])?;
            return Ok(());
        }
        call(ports, "compaction.threadIdle", &[json!(agent_id), json!(thread_id), source.arg()])?;
        self.requeue_unread_steers(ports, &agent_id, &thread_id, &turn_id, &strings_of(ga(turn_value, "unreadSteers")))?;
        let result = self.complete_turn(ports, &agent_id, &thread_id, &turn_id, &status);
        self.report_completion_failure(ports, &agent_id, result)
    }

    /// The `catchCause` of a caller of `#completeTurn`: a failed completion is shown as `turn_completion_failed`.
    pub(crate) fn report_completion_failure(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, result: Res<()>) -> Res<()> {
        match result {
            Err(TurnError::Port(message)) => {
                call(ports, "hooks.emitError", &[json!("turn_completion_failed"), json!({ "$error": message }), json!(agent_id)])?;
                Ok(())
            }
            other => other,
        }
    }

    /// `#holdNoAnswer`: whether a completed turn without an answer must show a failure.
    fn hold_no_answer(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, thread_id: &str, turn_id: &str, source: &SourceInfo) -> Res<bool> {
        let Some(running) = self.running_turns.get(turn_id).cloned() else { return Ok(false) };
        if (running.started_background_work && self.waiting_threads.has(thread_id)) || running.compacted || self.turn_errors.has(turn_id) || self.failover_turns.has(turn_id) || self.limited_turns.has(turn_id) {
            return Ok(false);
        }
        if call_bool(ports, "compaction.isCompactionTurn", &[json!(thread_id), json!(turn_id)])? {
            return Ok(false);
        }
        let task = self.task_for_thread(ports, agent_id, thread_id)?;
        if call_bool(ports, "hooks.turnStopped", &[json!(agent_id), opt(task.as_deref()), json!(turn_id)])? {
            return Ok(false);
        }
        let deliveries = self.deliveries_of_turn(ports, agent_id, turn_id)?;
        if deliveries.is_empty() || deliveries.iter().any(|d| present(d.get("planContinuation"))) {
            return Ok(false);
        }
        let mut every = true;
        for context in &deliveries {
            if !self.quiet_teammate_turn_delivery(ports, delivery_of(context))? {
                every = false;
                break;
            }
        }
        if every {
            return Ok(false);
        }
        if self.no_update_turns.contains(turn_id) && self.quiet_routine_turn(ports, agent_id, Some(thread_id), &deliveries, true, Answered::No)? {
            return Ok(false);
        }
        let public = self.public_thread_id(ports, agent_id, thread_id)?;
        let mut snapshot = self.ensure_snapshot(ports, agent_id, &public)?;
        let plan_id = format!("{turn_id}:plan");
        if messages(&snapshot).iter().any(|m| gs(m, "turnId") == Some(turn_id) && (gs(m, "id") == Some(plan_id.as_str()) || super::util::is_agent_answer(m))) {
            return Ok(false);
        }
        let snapshot_thread = gs(&snapshot, "threadId").map(str::to_string);
        if call(ports, "conversation.channelForThread", &[opt(snapshot_thread.as_deref())])?.is_null()
            && deliveries.iter().all(|d| !has_channel(d))
            && answer_with_narration(&mut snapshot, turn_id, running.narration.as_deref())
        {
            ports.put_snapshot(agent_id, &public, &snapshot);
            return Ok(false);
        }
        let ids: Vec<Value> = deliveries.iter().map(|d| json!(delivery_id(d))).collect();
        if call_bool(ports, "hooks.hasOpenWait", &[json!(agent_id), Value::Array(ids)])? {
            return Ok(false);
        }
        let teammate_results = deliveries.iter().all(|d| answered_request_id(delivery_of(d)).is_some());
        if teammate_results && self.awaits_teammate_in_own_lane(ports, agent_id, thread_id, snapshot_thread.as_deref())? {
            return Ok(false);
        }
        if !no_answer_checked(&source.provider) {
            return Ok(false);
        }
        let mut all_handled = true;
        for context in &deliveries {
            if !call_bool(ports, "mailbox.answersHandledRequest", &[json!(delivery_id(context))])? {
                all_handled = false;
                break;
            }
        }
        if all_handled {
            return Ok(false);
        }
        if deliveries.iter().all(replays_started_result) {
            return Ok(false);
        }
        if running.acted {
            self.note_no_answer_after_steps(ports, agent_id, thread_id, turn_id, source, &deliveries, &mut snapshot, running.worked_besides_reaction)?;
            ports.put_snapshot(agent_id, &public, &snapshot);
            return Ok(false);
        }
        let mut all_setup = true;
        for context in &deliveries {
            if !call_bool(ports, "mailbox.isAgentSetupDelivery", &[json!(delivery_id(context))])? {
                all_setup = false;
                break;
            }
        }
        if all_setup {
            return Ok(false);
        }
        let channel_task = self.channel_task(ports, snapshot_thread.as_deref(), &deliveries)?;
        let key = if channel_task {
            "error.provider.channelNoAnswer"
        } else if teammate_results {
            "error.provider.teammateResultsNoAnswer"
        } else {
            "error.provider.acpNoAnswer"
        };
        let provider = provider_descriptor(&source.provider).0;
        let command = if channel_task || teammate_results { None } else { slash_command_of(&deliveries) };
        let message = match command {
            Some(command) => source_text("error.provider.commandNoAnswer", &[("provider", provider), ("command", &command)]),
            None => source_text(key, &[("provider", provider)]),
        };
        let model = self.turn_model(ports, agent_id, turn_id)?;
        let context = json!({ "causeCode": "empty_answer", "provider": source.provider, "model": model, "turnId": turn_id, "severity": "error" });
        self.turn_errors.set(turn_id, message.clone());
        self.turn_causes.set(turn_id, "empty_answer".to_string());
        self.failover_turns.set(turn_id, HeldError::new(&message, context));
        Ok(true)
    }

    /// `#awaitsTeammateInOwnLane(agentId, threadId, publicThreadId)`.
    fn awaits_teammate_in_own_lane(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, thread_id: &str, public: Option<&str>) -> Res<bool> {
        let task = self.task_for_thread(ports, agent_id, thread_id)?;
        if task.is_none() && call_bool(ports, "conversation.isExecutionThread", &[opt(public)])? {
            return Ok(false);
        }
        call_bool(ports, "mailbox.teammateStillWorks", &[json!(agent_id), opt(task.as_deref())])
    }

    /// `#noteNoAnswerAfterSteps`.
    #[allow(clippy::too_many_arguments)]
    fn note_no_answer_after_steps(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, thread_id: &str, turn_id: &str, source: &SourceInfo, deliveries: &[Value], snapshot: &mut Value, worked_besides_reaction: bool) -> Res<()> {
        let public = self.public_thread_id(ports, agent_id, thread_id)?;
        if call_bool(ports, "conversation.isExecutionThread", &[json!(public)])? {
            return Ok(());
        }
        if !deliveries.iter().all(|d| sender_kind(delivery_of(d)) == "user" && !has_channel(d)) {
            return Ok(());
        }
        if messages(snapshot).iter().any(|m| gs(m, "turnId") == Some(turn_id) && shows_output(m)) {
            return Ok(());
        }
        if !worked_besides_reaction {
            for context in deliveries {
                if !call(ports, "mailbox.reactionFor", &[json!(agent_id), json!(delivery_id(context)), json!({ "kind": "agent", "agentId": agent_id })])?.is_null() {
                    return Ok(());
                }
            }
        }
        let notice = source_text("error.provider.noAnswerAfterSteps", &[("provider", provider_descriptor(&source.provider).0)]);
        messages_mut(snapshot).push(json!({
            "id": format!("{turn_id}:no-answer"),
            "author": "system",
            "source": "system",
            "status": "completed",
            "createdAt": iso(self.now),
            "itemType": NO_ANSWER_NOTICE_ITEM_TYPE,
            "text": notice,
        }));
        let model = self.turn_model(ports, agent_id, turn_id)?;
        call(
            ports,
            "hooks.emitError",
            &[json!("agent_error"), json!(notice), json!(agent_id), json!({ "causeCode": "empty_answer", "provider": source.provider, "model": model, "turnId": turn_id, "severity": "warning" })],
        )?;
        Ok(())
    }

    pub(crate) fn deliveries_of_turn(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, turn_id: &str) -> Res<Vec<Value>> {
        Ok(call(ports, "mailbox.findDeliveriesByTurn", &[json!(agent_id), json!(turn_id)])?.as_array().cloned().unwrap_or_default())
    }

    // ------------------------------------------------------------------ quiet runs and plan checks

    /// `#quietTeammateTurnDelivery(delivery)`.
    pub(crate) fn quiet_teammate_turn_delivery(&mut self, ports: &mut dyn TurnPorts, delivery: &Value) -> Res<bool> {
        if self.quiet_teammate_delivery(ports, delivery)? {
            return Ok(true);
        }
        if teammate_request(delivery) {
            return call_bool(ports, "mailbox.hasOwnReplyFrom", &[json!(gs(delivery, "id").unwrap_or(""))]);
        }
        Ok(false)
    }

    /// `quietTeammateDelivery(delivery, followsUpOwnAnswer)` with the lazy `followsUpOwnAnswer` call.
    pub(crate) fn quiet_teammate_delivery(&mut self, ports: &mut dyn TurnPorts, delivery: &Value) -> Res<bool> {
        let other_agent = sender_kind(delivery) == "agent" && sender_agent(delivery) != gs(delivery, "recipientAgentId");
        if !(other_agent && delivery.get("expectsReply") == Some(&json!(false))) {
            return Ok(false);
        }
        if some_text(gs(delivery, "replyToMessageId")).is_none() {
            return Ok(true);
        }
        call_bool(ports, "mailbox.followsUpOwnAnswer", std::slice::from_ref(delivery))
    }

    /// `#continuesQuietRun(delivery)`.
    pub(crate) fn continues_quiet_run(&mut self, ports: &mut dyn TurnPorts, delivery: &Value) -> Res<bool> {
        let Some(request) = answered_request_id(delivery) else { return Ok(false) };
        let run = call(ports, "mailbox.routineDeliveryOfRequest", &[json!(gs(delivery, "recipientAgentId").unwrap_or("")), json!(request)])?;
        if run.is_null() {
            return Ok(false);
        }
        call_bool(ports, "hooks.quietRoutineDelivery", &[json!(delivery_id(&run))])
    }

    /// `#quietRoutineTurn(agentId, threadId, deliveries, noUpdateCalled, answered)`.
    pub(crate) fn quiet_routine_turn(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, thread_id: Option<&str>, deliveries: &[Value], no_update_called: bool, answered: Answered) -> Res<bool> {
        let public = match thread_id {
            Some(thread) => Some(self.public_thread_id(ports, agent_id, thread)?),
            None => None,
        };
        if deliveries.is_empty() {
            return Ok(false);
        }
        let public_value = opt(public.as_deref());
        let execution = call_bool(ports, "conversation.isExecutionThread", std::slice::from_ref(&public_value))?;
        if execution && !(public.is_some() && call_bool(ports, "hooks.isRoutineThread", &[public_value])?) {
            return Ok(false);
        }
        for context in deliveries {
            let delivery = delivery_of(context);
            let mut quiet = false;
            if teammate_request(delivery) {
                quiet = match &answered {
                    Answered::No => false,
                    Answered::Always => true,
                    Answered::Ask(ask) => self.result_sent(ports, agent_id, delivery, ask)?,
                };
            }
            if !quiet {
                quiet = self.quiet_teammate_turn_delivery(ports, delivery)?;
            }
            if !quiet && sender_kind(delivery) == "routine" {
                quiet = call_bool(ports, "hooks.quietRoutineDelivery", &[json!(gs(delivery, "id").unwrap_or(""))])?;
            }
            if !quiet && no_update_called {
                quiet = self.continues_quiet_run(ports, delivery)?;
            }
            if !quiet {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// `resultSent(delivery)` of `#completeTurn`.
    fn result_sent(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, delivery: &Value, ask: &ResultAsk) -> Res<bool> {
        if call_bool(ports, "conversation.isExecutionThread", &[opt(ask.thread)])? {
            return Ok(false);
        }
        self.sends_result(ports, agent_id, ask.turn_id, delivery, ask.deliveries, ask.answer)
    }

    /// `#continuesQuietTurns(continues, deliveries)`.
    pub(crate) fn continues_quiet_turns(&self, continues: Option<&[String]>, deliveries: &[Value]) -> bool {
        deliveries.is_empty() && continues.is_some_and(|c| !c.is_empty() && c.iter().all(|t| self.quiet_turns.contains(t) || self.follow_up_turns.contains(t)))
    }

    /// `#mayContinue`.
    pub(crate) fn may_continue(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, task_id: Option<&str>, turn_id: &str, deliveries: &[Value]) -> Res<bool> {
        let task = opt(task_id);
        if call_bool(ports, "hooks.turnStopped", &[json!(agent_id), task.clone(), json!(turn_id)])? {
            return Ok(false);
        }
        let ids: Vec<Value> = deliveries.iter().map(|d| json!(delivery_id(d))).collect();
        if call_bool(ports, "hooks.hasOpenWait", &[json!(agent_id), Value::Array(ids)])? {
            return Ok(false);
        }
        if call_bool(ports, "attention.hasAttentionFor", &[json!(agent_id)])? {
            return Ok(false);
        }
        let queued = call(ports, "mailbox.laneQueuedIds", &[json!(agent_id), task])?;
        Ok(queued.as_array().is_none_or(Vec::is_empty))
    }

    /// `#planContinues`: `"no"`, `"only"` or `"allowed"`.
    pub(crate) fn plan_continues(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, task_id: Option<&str>, turn_id: &str, deliveries: &[Value], answer: Option<&str>) -> Res<&'static str> {
        if deliveries.is_empty() {
            return Ok("no");
        }
        let limit = call(ports, "planContinuation.limit", &[])?.as_f64().unwrap_or(0.0);
        if limit <= 0.0 {
            return Ok("no");
        }
        for context in deliveries {
            let delivery = delivery_of(context);
            let ok = !has_channel(context)
                && match sender_kind(delivery) {
                    "user" => true,
                    "agent" => sender_agent(delivery) == Some(agent_id) || call_bool(ports, "mailbox.answersRequestOf", &[json!(agent_id), json!(gs(delivery, "messageId").unwrap_or(""))])?,
                    _ => false,
                };
            if !ok {
                return Ok("no");
            }
        }
        if !self.may_continue(ports, agent_id, task_id, turn_id, deliveries)? {
            return Ok("no");
        }
        Ok(if waits_for_user(answer) { "only" } else { "allowed" })
    }

    /// `#teammateWorksInBackground`.
    fn teammate_works_in_background(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, task_id: Option<&str>) -> Res<bool> {
        let waiting: Vec<(String, String)> = self.waiting_threads.iter().map(|(thread, work)| (thread.to_string(), work.agent_id.clone())).collect();
        for (thread, work_agent) in waiting {
            let public = self.public_thread_id(ports, &work_agent, &thread)?;
            let Some(last) = self.last_results.get(&format!("{work_agent}\u{0}{public}")) else { continue };
            if last.interim
                && last.requests.iter().any(|context| {
                    let delivery = delivery_of(context);
                    sender_kind(delivery) == "agent" && sender_agent(delivery) == Some(agent_id) && context.get("senderTaskId").and_then(Value::as_str) == task_id
                })
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    // ------------------------------------------------------------------ results between teammates

    /// `#sendsResult`.
    fn sends_result(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, turn_id: &str, delivery: &Value, turn_deliveries: &[Value], text: Option<&str>) -> Res<bool> {
        if sender_kind(delivery) != "agent" {
            return Ok(false);
        }
        let message_id = gs(delivery, "messageId").unwrap_or("").to_string();
        let origin = call_str(ports, "mailbox.chainOriginAgentId", &[json!(message_id)])?;
        let recipient = sender_agent(delivery).unwrap_or("").to_string();
        if !call_bool(ports, "store.has", &[json!(recipient)])? {
            return Ok(false);
        }
        let mut request_ids: Vec<Value> = Vec::new();
        for other in turn_deliveries.iter().map(delivery_of) {
            if sender_kind(other) == "agent" && sender_agent(other) == Some(recipient.as_str()) && call_bool(ports, "mailbox.expectsReply", &[json!(gs(other, "messageId").unwrap_or(""))])? {
                let id = json!(gs(other, "messageId").unwrap_or(""));
                if !request_ids.contains(&id) {
                    request_ids.push(id);
                }
            }
        }
        let Some(origin) = origin.filter(|o| !o.is_empty()) else { return Ok(false) };
        if origin == agent_id {
            return Ok(false);
        }
        if !call_bool(ports, "mailbox.expectsReply", &[json!(message_id)])? {
            return Ok(false);
        }
        if call_bool(ports, "mailbox.hasReplyFrom", &[json!(agent_id), json!(message_id)])? || call_bool(ports, "mailbox.heldByTask", &[json!(agent_id), json!(message_id)])? {
            return Ok(false);
        }
        if call_bool(ports, "mailbox.hasAgentReplyOrRequestFromTurnTo", &[json!(agent_id), json!(turn_id), json!(recipient), Value::Array(request_ids)])? {
            return Ok(false);
        }
        if text.is_none() && call_bool(ports, "mailbox.hasRequestFromTurn", &[json!(agent_id), json!(turn_id)])? {
            return Ok(false);
        }
        Ok(!call_bool(ports, "mailbox.steeredIntoOtherWork", &[json!(gs(delivery, "id").unwrap_or(""))])?)
    }

    /// `#relayAgentResult`.
    #[allow(clippy::too_many_arguments)]
    fn relay_agent_result(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, turn_id: &str, context: &Value, turn_deliveries: &[Value], text: Option<&str>, no_result: &str) -> Res<bool> {
        let delivery = delivery_of(context);
        if !self.sends_result(ports, agent_id, turn_id, delivery, turn_deliveries, text)? || sender_kind(delivery) != "agent" {
            return Ok(false);
        }
        self.send_result(ports, agent_id, turn_id, gs(delivery, "messageId").unwrap_or(""), sender_agent(delivery).unwrap_or(""), text.unwrap_or(no_result))?;
        Ok(true)
    }

    /// `#relayLaterResult`.
    fn relay_later_result(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, turn_id: &str, context: &Value, text: &str) -> Res<bool> {
        let delivery = delivery_of(context);
        if sender_kind(delivery) != "agent" {
            return Ok(false);
        }
        let recipient = sender_agent(delivery).unwrap_or("");
        if !call_bool(ports, "store.has", &[json!(recipient)])? {
            return Ok(false);
        }
        if call_bool(ports, "mailbox.hasAgentMessageFromTurnTo", &[json!(agent_id), json!(turn_id), json!(recipient), json!([])])? {
            return Ok(false);
        }
        self.send_result(ports, agent_id, turn_id, gs(delivery, "messageId").unwrap_or(""), recipient, text)?;
        Ok(true)
    }

    /// `#relayTaskResults`: whether an answer went out.
    fn relay_task_results(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, turn_id: &str, deliveries: &[Value], text: &str) -> Res<bool> {
        let mut reported: Vec<String> = Vec::new();
        for context in deliveries {
            let delivery = delivery_of(context);
            if let Some(task) = some_text(context.get("senderTaskId").and_then(Value::as_str))
                && sender_kind(delivery) == "agent" && sender_agent(delivery) == Some(agent_id) && !reported.iter().any(|t| t == task) {
                    reported.push(task.to_string());
                }
        }
        let mut finished: Vec<String> = Vec::new();
        for task in &reported {
            if !call_bool(ports, "mailbox.taskStillWorks", &[json!(agent_id), json!(task)])? {
                finished.push(task.clone());
            }
        }
        let mut request_ids: Vec<String> = Vec::new();
        for task in &finished {
            let held = call(ports, "mailbox.requestsHeldByTask", &[json!(agent_id), json!(task)])?;
            for id in held.as_array().map(|a| a.as_slice()).unwrap_or(&[]).iter().filter_map(Value::as_str) {
                if !request_ids.iter().any(|r| r == id) {
                    request_ids.push(id.to_string());
                }
            }
        }
        let mut turn_request_ids: Vec<Value> = Vec::new();
        for context in deliveries {
            let id = json!(gs(delivery_of(context), "messageId").unwrap_or(""));
            if !turn_request_ids.contains(&id) {
                turn_request_ids.push(id);
            }
        }
        let mut sent = false;
        for request in request_ids {
            let Some(requester) = call_str(ports, "mailbox.requestSenderAgentId", &[json!(request)])?.filter(|r| !r.is_empty()) else { continue };
            if !call_bool(ports, "store.has", &[json!(requester)])?
                || call_bool(ports, "mailbox.hasReplyFrom", &[json!(agent_id), json!(request)])?
                || call_bool(ports, "mailbox.hasAgentMessageFromTurnTo", &[json!(agent_id), json!(turn_id), json!(requester), Value::Array(turn_request_ids.clone())])?
                || call_bool(ports, "mailbox.heldByTask", &[json!(agent_id), json!(request), json!(finished)])?
            {
                continue;
            }
            self.send_result(ports, agent_id, turn_id, &request, &requester, text)?;
            sent = true;
        }
        Ok(sent)
    }

    /// `#sendResult`.
    fn send_result(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, turn_id: &str, message_id: &str, recipient: &str, text: &str) -> Res<()> {
        let answer_task = call_str(ports, "mailbox.answerTaskId", &[json!(agent_id), json!(message_id), json!([recipient])])?.filter(|t| !t.is_empty());
        let task = match answer_task {
            Some(task) if call_bool(ports, "hooks.taskOpen", &[json!(task)])? => Some(task),
            _ => None,
        };
        let requesters = call(ports, "mailbox.requesterIds", &[json!(message_id)])?;
        let mut request = Map::new();
        request.insert("sender".into(), json!({ "kind": "agent", "agentId": agent_id }));
        request.insert("requesterIds".into(), requesters);
        request.insert("recipientAgentIds".into(), json!([recipient]));
        request.insert("text".into(), json!(text));
        request.insert("replyToMessageId".into(), json!(message_id));
        if let Some(task) = task {
            request.insert("taskId".into(), json!(task));
        }
        request.insert("expectsReply".into(), json!(false));
        request.insert("idempotencyKey".into(), json!(format!("{AUTO_RESULT_KEY_PREFIX}{turn_id}:{message_id}")));
        let receipt = call(ports, "mailbox.enqueue", &[Value::Object(request)])?;
        let mut sender = call(ports, "conversation.snapshotToUpdate", &[json!(agent_id)])?;
        if sender.is_object() {
            sync_call(ports, "mailboxSync.syncMailboxMessages", &mut sender, &[])?;
            call(ports, "conversation.emitConversation", &[sender, Value::Null, Value::Null])?;
        }
        for queued in ga(&receipt, "deliveries") {
            call(ports, "hooks.steerAgentMessage", &[json!(recipient), json!(gs(queued, "id").unwrap_or(""))])?;
        }
        call(ports, "mailboxSync.emitQueue", &[json!(recipient)])?;
        call(ports, "hooks.scheduleDrain", &[json!(recipient)])?;
        Ok(())
    }

    /// `#answerFailedRequest`.
    fn answer_failed_request(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, delivery_id: &str, temporary: bool) -> Res<()> {
        match ports.call("mailbox.answerFailedRequest", &[json!(delivery_id), Value::Null, Value::Null, json!(false), json!(temporary)]) {
            Ok(requester) => {
                if let Some(requester) = requester.as_str().filter(|r| !r.is_empty()) {
                    call(ports, "mailboxSync.emitQueue", &[json!(requester)])?;
                }
            }
            Err(failure) => {
                call(ports, "hooks.emitError", &[json!("failed_request_answer_failed"), json!({ "$error": failure.0 }), json!(agent_id)])?;
            }
        }
        Ok(())
    }

    /// `#attachTrace`: puts the trace (and the token totals of the turn) on the message that carries it.
    pub(crate) fn attach_trace(&mut self, ports: &mut dyn TurnPorts, snapshot: &mut Value, agent_id: &str, turn_id: &str, trace: &Value) -> Res<Option<usize>> {
        let Some(at) = trace_message(messages(snapshot), turn_id) else { return Ok(None) };
        let mut usage = Value::Null;
        if let Some(started) = gs(trace, "startedAt").and_then(parse_any_iso) {
            let since = iso(started - TURN_USAGE_MARGIN_MS);
            usage = ports.call("store.database.usage.readTurnTotals", &[json!(agent_id), json!(turn_id), json!(since)]).unwrap_or(Value::Null);
        }
        let mut merged = trace.clone();
        if usage.is_object() {
            for key in ["tokens", "cachedInput", "costUsd"] {
                set(&mut merged, key, usage.get(key).cloned().unwrap_or(Value::Null));
            }
        }
        set(&mut messages_mut(snapshot)[at], "trace", merged);
        Ok(Some(at))
    }

    // ------------------------------------------------------------------ #completeTurn

    /// `#completeTurn(agentId, threadId, turnId, status)` with its error and clean-up wrapper.
    pub(crate) fn complete_turn(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, thread_id: &str, turn_id: &str, status: &str) -> Res<()> {
        self.complete_turn_then(ports, agent_id, thread_id, turn_id, status, After::Nothing)
    }

    /// [`TurnLifecycle::complete_turn`]; `after` is what the caller does once the completion ended (only `interruptTurnsOf`
    /// has more to do), when the completion has to wait for its finish check.
    pub(crate) fn complete_turn_then(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, thread_id: &str, turn_id: &str, status: &str, after: After) -> Res<()> {
        match self.complete_part_a(ports, agent_id, thread_id, turn_id, status) {
            Ok(Some(completion)) => {
                let deliveries = completion.deliveries.clone();
                let lane_task = completion.lane_task.clone();
                self.pending_checks.set(turn_id, PendingCheck { rest: Box::new(completion), deliveries, lane_task, after });
                Ok(())
            }
            Ok(None) => self.end_completion(ports, agent_id, thread_id, turn_id, status, Ok(())),
            Err(e) => self.end_completion(ports, agent_id, thread_id, turn_id, status, Err(e)),
        }
    }

    /// The `onError` and `ensuring` parts of `#completeTurn`.
    pub(crate) fn end_completion(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, thread_id: &str, turn_id: &str, status: &str, result: Res<()>) -> Res<()> {
        if let Err(TurnError::Port(_)) = &result {
            let dropped = call(ports, "compaction.dropReservation", &[json!(agent_id), json!(thread_id), json!(turn_id)]);
            if dropped.is_ok() {
                let terminal = if status == "failed" { "failed" } else { "interrupted" };
                // A failure of the settle replaces nothing: the completion failure is what the caller reports.
                let _ = self.settle_orphaned_turn(ports, agent_id, Some(thread_id), turn_id, terminal, self.now);
            }
        }
        self.completing_turns.remove(turn_id);
        self.quiet_channel_turns.remove(turn_id);
        let archive = self.archivable_routine_sessions.remove(thread_id);
        let closed = call(ports, "hooks.closeRoutineSession", &[json!(thread_id), json!(archive)]);
        result.and(closed.map(|_| ()))
    }

    /// Part A of `#completeTurn`: up to the finish check. `Some` when the check has to wait.
    fn complete_part_a(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, thread_id: &str, turn_id: &str, status: &str) -> Res<Option<Completion>> {
        let running = self.running_turns.get(turn_id).cloned();
        self.running_turns.delete(turn_id);
        self.mark_ended(turn_id);
        self.completing_turns.insert(turn_id.to_string());
        let tool_outcomes = self.traces.tool_outcomes(turn_id);
        let trace = self.traces.take(turn_id, &iso(self.now));
        let no_update_steps: HashSet<String> = self.no_update_steps.get(turn_id).map(|s| s.iter().cloned().collect()).unwrap_or_default();
        self.no_update_steps.delete(turn_id);
        let no_update_called = self.no_update_turns.remove(turn_id);
        let task_started = self.task_start_turns.remove(turn_id);
        let quiet_channel_run = self.quiet_channel_turns.contains(turn_id);
        self.quiet_empty_answers.remove(turn_id);
        self.clear_quiet_end(ports, turn_id)?;
        let reported_failure = self.reported_failures.get(turn_id).cloned();
        self.reported_failures.delete(turn_id);
        if let Some(running) = &running {
            self.keep_turn_timing(turn_id, running);
            self.turn_model(ports, agent_id, turn_id)?;
        }
        let reported_error = self.turn_errors.get(turn_id).cloned();
        self.turn_errors.delete(turn_id);
        let failure_cause = self.turn_causes.get(turn_id).cloned();
        self.turn_causes.delete(turn_id);
        self.turn_retries.delete(turn_id);
        self.capacity_notices.remove(turn_id);
        self.retry_notices.remove(turn_id);
        let refused_failure = match (&running, status, &reported_error) {
            (Some(running), "failed", Some(error)) => {
                let window = if running.client.has_context_window { call(ports, "client.contextWindow", &[running.client.arg(), json!(thread_id)])?.as_f64() } else { None };
                refused_session_failure(&running.client.provider, error, window)
            }
            _ => None,
        };
        let refused = running.is_some() && refused_failure.is_some();
        let safety_block = if self.safety_blocked_turns.remove(turn_id) {
            let client = running.as_ref().filter(|r| !r.acted && !r.carried_history).map(|r| r.client.clone());
            Some(self.drop_safety_blocked_turn(ports, client.as_ref(), thread_id, turn_id, reported_error.as_deref().unwrap_or(""))?)
        } else {
            None
        };
        let limited = status == "failed" && self.limited_turns.has(turn_id);
        let resets_at = self.limited_turns.get(turn_id).copied().flatten();
        self.limited_turns.delete(turn_id);
        let failover = self.failover_turns.get(turn_id).cloned();
        self.failover_turns.delete(turn_id);
        let compaction_failure = self.compaction_failures.get(turn_id).cloned();
        self.compaction_failures.delete(turn_id);
        call(ports, "deltas.flushTurn", &[json!(turn_id)])?;
        call(ports, "images.waitForOperations", &[json!(thread_id), json!(turn_id)])?;
        let memory_answer = call(ports, "memories.finishTurn", &[json!(turn_id), json!(status)])?;
        let memory_changes: Vec<MemoryChange> = memory_answer.get(agent_id).and_then(|c| serde_json::from_value(c.clone()).ok()).unwrap_or_default();
        let agent = call(ports, "store.get", &[json!(agent_id)])?;
        let workspace = agent.get("workspacePath").filter(|w| !w.is_null()).cloned().unwrap_or(Value::Null);
        let instructions_change = call(ports, "instructions.finishTurn", &[json!(agent_id), json!(turn_id), workspace])?;
        let routine_session = call_bool(ports, "conversation.isRoutineSession", &[json!(thread_id)])?;
        let failed_on_provider = failover.is_some() && !limited && status == "failed" && running.is_some();
        let may_run_again = failed_on_provider && running.as_ref().is_some_and(|r| !r.acted);
        let token_refused = failover.as_ref().is_some_and(|f| is_refused_gemini_token(f.provider(), &f.message));
        let stopped_after_work = failed_on_provider && self.carries_work(ports, agent_id, turn_id, running.as_ref())?;
        let failover_cause = failover.as_ref().map(|f| f.cause().to_string()).unwrap_or_default();
        let spent_after_work = stopped_after_work && failover_cause == "usage_limit";
        let failed_after_work = stopped_after_work && CONTINUE_CAUSES.contains(&failover_cause.as_str());
        let may_continue = spent_after_work || failed_after_work;
        let failing_session = match &running {
            Some(r) if !refused => {
                let count = !limited && failover.as_ref().is_none_or(|f| f.cause() != "usage_limit") && compaction_failure.is_none() && !routine_session;
                self.count_session_failure(r, thread_id, status, count)
            }
            _ => false,
        };
        let should_compact = !refused
            && !failing_session
            && !limited
            && !may_run_again
            && !may_continue
            && !routine_session
            && call_bool(ports, "compaction.reserve", &[json!(agent_id), json!(thread_id), json!(false), json!(turn_id)])?;
        let public = self.public_thread_id(ports, agent_id, thread_id)?;
        call(ports, "browser.endControl", &[json!(public), json!(turn_id)])?;
        let mut snapshot = self.ensure_snapshot(ports, agent_id, &public)?;
        let active = gs(&snapshot, "activeTurnId").map(str::to_string);
        if active.as_deref() == Some(turn_id) || !self.running_turns.has(active.as_deref().unwrap_or("")) {
            set(&mut snapshot, "activeTurnId", Value::Null);
        }
        let snapshot_thread = gs(&snapshot, "threadId").map(str::to_string);
        let thread_arg = opt(snapshot_thread.as_deref());
        let deliveries = self.deliveries_of_turn(ports, agent_id, turn_id)?;
        let task_turn = call_bool(ports, "conversation.isTaskThread", std::slice::from_ref(&thread_arg))?;
        let retry = refused
            && running.as_ref().is_some_and(|r| !r.produced)
            && !deliveries.is_empty()
            && (task_turn || !call_bool(ports, "conversation.isExecutionThread", std::slice::from_ref(&thread_arg))?)
            && deliveries.iter().all(|d| !self.refused_retries.contains(delivery_id(d)));
        if retry {
            self.retry_refused_turn(ports, agent_id, thread_id, turn_id, &mut snapshot, &deliveries)?;
            ports.put_snapshot(agent_id, &public, &snapshot);
            return Ok(None);
        }
        let channel_turn = !task_turn && call_bool(ports, "conversation.isExecutionThread", std::slice::from_ref(&thread_arg))?;
        let lane_task = if task_turn { self.task_for_thread(ports, agent_id, thread_id)? } else { None };
        let plan_id = format!("{turn_id}:plan");
        let delivery_ids: Vec<Value> = deliveries.iter().map(|d| json!(delivery_id(d))).collect();
        let mut compaction_continuation = Value::Null;
        if let Some(held) = compaction_failure.as_ref().filter(|h| !h.looped)
            && failover.is_none()
                && status == "failed"
                && running.is_some()
                && !limited
                && !channel_turn
                && !routine_session
                && (!task_turn || lane_task.is_some())
                && self.plan_continues(ports, agent_id, lane_task.as_deref(), turn_id, &deliveries, None)? == "allowed"
            {
                let method = if held.exited { "planContinuation.afterProviderExit" } else { "planContinuation.afterFailedCompaction" };
                compaction_continuation = call(
                    ports,
                    method,
                    &[json!({ "agentId": agent_id, "taskId": opt(lane_task.as_deref()), "deliveryIds": delivery_ids, "plan": plan_of(&snapshot, &plan_id), "earlierPlan": earlier_plan_of(&snapshot, turn_id) })],
                )?;
            }
        let carries_work = self.carries_work(ports, agent_id, turn_id, running.as_ref())?;
        let waits_here = !channel_turn && deliveries.iter().all(|d| !has_channel(d));
        let mut continuing = limited && carries_work && !deliveries.is_empty() && (waits_here || call_bool(ports, "hooks.mayContinueOnBackup", &[json!(agent_id)])?);
        if continuing {
            for context in &deliveries {
                if has_channel(context) && !call_bool(ports, "hooks.requeueChannelDelivery", &[json!(delivery_id(context)), json!(true)])? {
                    continuing = false;
                    break;
                }
            }
        }
        let repeatable = limited && running.as_ref().is_some_and(|r| !r.acted || continuing) && !deliveries.is_empty();
        let requeue = repeatable && (!channel_turn || continuing);
        let resumed = match &running {
            Some(r) if limited && r.unprompted && deliveries.is_empty() && !channel_turn && !routine_session => self.resumed_background_work(ports, agent_id, turn_id, &snapshot, &r.reports)?,
            _ => None,
        };
        let model = self.turn_model(ports, agent_id, turn_id)?;
        let failed_key = call(ports, "usageLimits.failureKey", &[json!(agent_id), model.clone()])?.as_str().map(str::to_string);
        let channel_task = self.channel_task(ports, snapshot_thread.as_deref(), &deliveries)?;
        let unretried = |this: &Self, key: &str| deliveries.iter().all(|d| !this.failover_retries.get(delivery_id(d)).is_some_and(|keys| keys.iter().any(|k| k == key)));
        let backup_takes = |ports: &mut dyn TurnPorts| -> Res<bool> {
            if (may_run_again || failed_after_work) && call_bool(ports, "hooks.mayFailOver", &[json!(agent_id)])? {
                return Ok(true);
            }
            Ok(spent_after_work && call_bool(ports, "hooks.mayContinueOnBackup", &[json!(agent_id)])?)
        };
        let failed_over = match &failed_key {
            Some(key) if (may_run_again || may_continue) && !deliveries.is_empty() && !channel_task && unretried(self, key) => backup_takes(ports)?,
            _ => false,
        };
        let may_run_here = !failed_over && (may_run_again || (failed_on_provider && token_refused)) && failed_key.as_deref().is_some_and(|key| !deliveries.is_empty() && unretried(self, key));
        let channel_runs_again = may_run_here && channel_task && deliveries.len() == 1 && failover_cause == "empty_answer" && call_bool(ports, "hooks.keepChannelDelivery", &[json!(delivery_id(&deliveries[0]))])?;
        let runs_again_here = channel_runs_again
            || (may_run_here
                && call(ports, "conversation.channelForThread", std::slice::from_ref(&thread_arg))?.is_null()
                && (token_refused
                    || (failover_cause == "empty_answer" && deliveries.iter().all(|d| sender_kind(delivery_of(d)) == "agent" && some_text(gs(delivery_of(d), "replyToMessageId")).is_some()))));
        let subagents_id = format!("{turn_id}:subagents");
        let own_chat = !routine_session && {
            let stored = call(ports, "store.get", &[json!(agent_id)])?;
            snapshot_thread.as_deref() == gs(&stored, "threadId") && snapshot_thread.is_some()
        };
        let working: Vec<String> = if own_chat { self.working_children_of(turn_id).into_iter().map(|(t, _, _)| t).collect() } else { vec![] };
        let now_iso = iso(self.now);
        let subagents_at = messages(&snapshot).iter().position(|m| gs(m, "id") == Some(subagents_id.as_str()));
        if let Some(at) = subagents_at
            && let Some(list) = messages_mut(&mut snapshot)[at].get_mut("subagents").and_then(Value::as_array_mut) {
                stop_running_subagents(Some(list), &now_iso, false, &working);
            }
        let subagent_list: Option<Vec<Value>> = subagents_at.and_then(|at| messages(&snapshot)[at].get("subagents").and_then(Value::as_array).cloned());
        if self.track_subagents(agent_id, turn_id, snapshot_thread.as_deref(), subagent_list.as_deref()) {
            call(ports, "hooks.emitRuntimeSnapshot", &[])?;
        }
        if routine_session && !self.subagents_work(agent_id, turn_id) {
            self.archivable_routine_sessions.insert(thread_id.to_string());
        }
        let ended_children: Vec<String> = self.codex_children.iter().filter(|(c, p)| p.turn_id == turn_id && !working.iter().any(|w| w == c)).map(|(c, _)| c.to_string()).collect();
        for child in ended_children {
            self.codex_children.delete(&child);
        }
        let interrupted_messages = repeatable || resumed.is_some() || failed_over || runs_again_here || !compaction_continuation.is_null();
        let message_status = normalize_completion_status(if interrupted_messages { "interrupted" } else { status });
        for message in messages_mut(&mut snapshot).iter_mut() {
            let owned = gs(message, "id").is_some_and(|id| self.item_turns.get(id).map(String::as_str) == Some(turn_id));
            if !owned || gs(message, "status") != Some("streaming") {
                continue;
            }
            set(message, "status", json!(message_status));
            mark_incomplete_media_generation(message, message_status);
        }
        let owned: Vec<String> = self.item_turns.iter().filter(|(_, t)| t.as_str() == turn_id).map(|(k, _)| k.to_string()).collect();
        for id in owned {
            self.item_turns.delete(&id);
        }
        let resets_value = resets_at.map_or(Value::Null, super::errors::json_number);
        if let Some((resumed_deliveries, mut continuations)) = resumed {
            let steps = if running.as_ref().is_some_and(|r| r.acted) {
                let work = self.continued_work(ports, agent_id, thread_id, turn_id, running.as_ref(), trace.as_ref(), &mut snapshot)?;
                gs(&work, "workSteps").unwrap_or("").to_string()
            } else {
                String::new()
            };
            if !steps.is_empty() {
                for (_, continuation) in continuations.iter_mut() {
                    let joined = format!("{}\n\n{steps}", gs(continuation, "workSteps").unwrap_or(""));
                    continuation["workSteps"] = json!(utf16_tail(&joined, WORK_STEPS_LIMIT));
                }
            }
            self.requeue_turn(ports, agent_id, thread_id, turn_id, &mut snapshot, &resumed_deliveries, None, None, Some(&continuations))?;
            ports.put_snapshot(agent_id, &public, &snapshot);
            call(ports, "usageLimits.reached", &[json!(agent_id), resets_value, model])?;
            call(ports, "hooks.scheduleDrain", &[json!(agent_id)])?;
            return Ok(None);
        }
        if requeue {
            let work = if continuing { Some(self.continued_work(ports, agent_id, thread_id, turn_id, running.as_ref(), trace.as_ref(), &mut snapshot)?) } else { None };
            let reports = running.as_ref().map(|r| r.failure_reports.clone());
            self.requeue_turn(ports, agent_id, thread_id, turn_id, &mut snapshot, &deliveries, work.as_ref(), reports.as_deref(), None)?;
            ports.put_snapshot(agent_id, &public, &snapshot);
            call(ports, "usageLimits.reached", &[json!(agent_id), resets_value, model])?;
            call(ports, "hooks.scheduleDrain", &[json!(agent_id)])?;
            return Ok(None);
        }
        if let (Some(held), true, Some(key)) = (&failover, failed_over || runs_again_here, &failed_key) {
            if failed_over && self.shows_refused_credential(ports, agent_id, thread_id, held)? {
                call(ports, "hooks.emitError", &[json!("agent_error"), json!(held.message), json!(agent_id), held.context.clone(), opt(held.link.as_deref())])?;
            } else {
                call(ports, "hooks.emitFailure", &[failure_signal("agent_error", Some(agent_id), &held.context)])?;
            }
            for context in &deliveries {
                let id = delivery_id(context).to_string();
                let mut keys = self.failover_retries.get(&id).cloned().unwrap_or_default();
                if !keys.iter().any(|k| k == key) {
                    keys.push(key.clone());
                }
                self.failover_retries.set(&id, keys);
                if failover_cause == "empty_answer" && !channel_task && sender_kind(delivery_of(context)) == "agent" && some_text(gs(delivery_of(context), "replyToMessageId")).is_some() {
                    self.empty_answer_retries.insert(id);
                } else {
                    self.empty_answer_retries.remove(&id);
                }
            }
            let with_work = (failed_over && may_continue) || (runs_again_here && !may_run_again);
            let work = if with_work { Some(self.continued_work(ports, agent_id, thread_id, turn_id, running.as_ref(), trace.as_ref(), &mut snapshot)?) } else { None };
            let reports = running.as_ref().map(|r| r.failure_reports.clone());
            self.requeue_turn(ports, agent_id, thread_id, turn_id, &mut snapshot, &deliveries, work.as_ref(), reports.as_deref(), None)?;
            ports.put_snapshot(agent_id, &public, &snapshot);
            if failed_over || (channel_runs_again && backup_takes(ports)?) {
                self.mark_failed(ports, agent_id, &model, held)?;
            }
            if failing_session {
                call(ports, "hooks.dropRefusedSession", &[json!(agent_id), json!(thread_id)])?;
            }
            call(ports, "hooks.scheduleDrain", &[json!(agent_id)])?;
            return Ok(None);
        }
        if let (Some(held), Some(_)) = (&failover, &failed_key) {
            let marks = (may_run_again && task_turn && call_bool(ports, "hooks.mayFailOver", &[json!(agent_id)])?) || (channel_task && backup_takes(ports)?);
            if marks {
                self.mark_failed(ports, agent_id, &model, held)?;
            }
        }
        if let Some(held) = &failover {
            self.show_failover_error(ports, agent_id, thread_id, held, status == "failed" && !limited)?;
        }
        match &compaction_failure {
            Some(held) if !compaction_continuation.is_null() => {
                call(ports, "hooks.emitFailure", &[failure_signal("agent_error", Some(agent_id), &held.context)])?;
            }
            Some(held) if status == "failed" && failover.is_none() => {
                self.show_failover_error(ports, agent_id, thread_id, held, false)?;
            }
            _ => {}
        }
        if limited {
            call(ports, "usageLimits.reached", &[json!(agent_id), resets_value, model.clone()])?;
        } else if status == "completed" {
            call(ports, "usageLimits.completed", &[json!(agent_id), model.clone()])?;
        }
        let mut requeued = repeatable && channel_turn;
        if requeued {
            for context in &deliveries {
                if call_bool(ports, "hooks.requeueChannelDelivery", &[json!(delivery_id(context))])? {
                    continue;
                }
                requeued = false;
                break;
            }
        }
        let outcome = if requeued || !compaction_continuation.is_null() { "interrupted" } else { status }.to_string();
        let own_lane = !task_turn && call(ports, "conversation.channelForThread", std::slice::from_ref(&thread_arg))?.is_null();
        if own_lane && outcome == "failed" {
            self.failed_turns.set(agent_id, turn_id.to_string());
        } else if own_lane {
            self.failed_turns.delete(agent_id);
        }
        let failure = refused_failure.clone().or_else(|| safety_block.clone()).or_else(|| reported_error.clone());
        if refused {
            call(ports, "hooks.dropRefusedSession", &[json!(agent_id), json!(thread_id)])?;
        }
        if refused || safety_block.is_some() {
            let context = if safety_block.is_some() { Some(json!({ "causeCode": "content_blocked", "provider": "codex", "model": model, "turnId": turn_id })) } else { None };
            match (&lane_task, &failure) {
                (Some(task), Some(failure_text)) => {
                    let mut signal = json!({ "code": "agent_error", "agentId": agent_id, "causeCode": classify_failure(None, failure_text) });
                    for (k, v) in context.as_ref().and_then(Value::as_object).into_iter().flatten() {
                        signal[k] = v.clone();
                    }
                    call(ports, "hooks.emitFailure", &[signal])?;
                    call(ports, "hooks.taskFailed", &[json!(task), json!(failure_text)])?;
                }
                _ => {
                    call(ports, "hooks.emitError", &[json!("agent_error"), opt(failure.as_deref()), json!(agent_id), context.unwrap_or(Value::Null)])?;
                }
            }
        }
        if failing_session {
            call(ports, "hooks.dropRefusedSession", &[json!(agent_id), json!(thread_id)])?;
        }
        if deliveries.iter().any(|d| sender_kind(delivery_of(d)) == "agent") {
            drop_placeholder_answers(&mut snapshot, turn_id);
        }
        let answer_text: Option<String> = latest_turn_answer(messages(&snapshot), turn_id).map(|i| text_of(&messages(&snapshot)[i]).to_string());
        let settles = outcome == "completed" && reported_failure.is_none();
        let mut quiet_turn = false;
        if settles {
            quiet_turn = self.continues_quiet_turns(running.as_ref().map(|r| r.continues.as_slice()), &deliveries);
            if !quiet_turn {
                let ask = ResultAsk { turn_id, thread: snapshot_thread.as_deref(), deliveries: &deliveries, answer: answer_text.as_deref() };
                quiet_turn = self.quiet_routine_turn(ports, agent_id, snapshot_thread.as_deref(), &deliveries, no_update_called, Answered::Ask(&ask))?;
            }
        }
        let mut quiet = false;
        if settles {
            if quiet_turn {
                let answered_request = !deliveries.is_empty() && deliveries.iter().all(|d| teammate_request(delivery_of(d))) && writes_no_answer(&snapshot, turn_id);
                let provider = match &running {
                    Some(r) => Some(r.client.provider.clone()),
                    None => gs(&call(ports, "store.get", &[json!(agent_id)])?, "provider").map(str::to_string),
                };
                quiet = settle_quiet_routine_turn(&mut snapshot, turn_id, no_update_called || answered_request, provider.as_deref());
            } else {
                quiet = quiet_channel_run && settle_quiet_channel_turn(&mut snapshot, turn_id);
            }
        }
        if quiet && quiet_turn {
            keep_newest(&mut self.quiet_turns, turn_id);
        }
        if settles && running.as_ref().is_some_and(|r| r.unprompted && deliveries.is_empty() && !r.continues.is_empty()) {
            keep_newest(&mut self.follow_up_turns, turn_id);
        }
        if !quiet {
            self.quiet_channel_turns.remove(turn_id);
        }
        let latest: Option<Value> = latest_turn_answer(messages(&snapshot), turn_id).map(|i| messages(&snapshot)[i].clone());
        let latest_text: Option<String> = latest.as_ref().map(|m| text_of(m).to_string());
        let marker_answer = latest_text.as_deref().is_some_and(|t| deliveries.iter().any(|d| sender_kind(delivery_of(d)) == "routine") && is_no_update_answer(t));
        if let (true, Some(first), true, false, false, Some(text)) = (routine_session, deliveries.first(), outcome == "completed", quiet, marker_answer, latest_text.as_deref())
            && !delivery_id(first).is_empty() {
                call(ports, "hooks.routineAnswered", &[json!(agent_id), json!(delivery_id(first)), json!(text)])?;
            }
        let mut plan_mode = "no";
        if outcome == "completed" && reported_failure.is_none() && running.is_some() && !channel_turn && !routine_session && (!task_turn || lane_task.is_some()) {
            let mut ids: Vec<Value> = vec![json!(turn_id)];
            for context in &deliveries {
                if let Some(resume) = context.get("resumeAfterUsageLimit") {
                    ids.extend(ga(resume, "previousTurnIds").iter().cloned());
                }
                if let Some(plan) = context.get("planContinuation") {
                    ids.extend(ga(plan, "turnIds").iter().cloned());
                }
            }
            let ids = unique(ids);
            if !call_bool(ports, "mailbox.awaitsTeammate", &[json!(agent_id), opt(lane_task.as_deref()), Value::Array(ids)])? {
                plan_mode = self.plan_continues(ports, agent_id, lane_task.as_deref(), turn_id, &deliveries, latest_text.as_deref())?;
            }
        }
        let mut continue_mode = plan_mode;
        if plan_mode != "no" {
            let stops = task_started
                || match &running {
                    Some(r) if r.started_background_work => r.client.wakes_after_background_work && ports.call("client.wakesAfterBackgroundWork", &[r.client.arg(), json!(thread_id)]).ok().and_then(|v| v.as_bool()).unwrap_or(false),
                    _ => false,
                };
            if stops {
                continue_mode = "no";
            }
        }
        let awaits_earlier = continue_mode != "no" && (call_bool(ports, "mailbox.awaitsTeammate", &[json!(agent_id), opt(lane_task.as_deref()), Value::Null])? || self.teammate_works_in_background(ports, agent_id, lane_task.as_deref())?);
        let turn_plan = plan_of(&snapshot, &plan_id);
        let tool_steps: Vec<Value> = trace.as_ref().map(|t| ga(t, "steps").iter().filter(|s| gs(s, "kind") == Some("tool")).cloned().collect()).unwrap_or_default();
        let finish_check = if latest_text.is_none() || !self.has_check_finish || (tool_steps.is_empty() && !promises_work(latest_text.as_deref()) && !awaits_earlier) { "no" } else { continue_mode };
        let proposed = if continue_mode == "no" || (continue_mode == "only" && finish_check == "no") {
            Value::Null
        } else {
            call(
                ports,
                "planContinuation.consider",
                &[json!({
                    "agentId": agent_id,
                    "taskId": opt(lane_task.as_deref()),
                    "deliveryIds": delivery_ids,
                    "plan": turn_plan,
                    "earlierPlan": earlier_plan_of(&snapshot, turn_id),
                    "answer": opt(latest_text.as_deref()),
                    "finishCheck": finish_check,
                    "nextStep": !awaits_earlier,
                })],
            )?
        };
        let mut completion = Completion {
            agent_id: agent_id.to_string(),
            thread_id: thread_id.to_string(),
            turn_id: turn_id.to_string(),
            status: status.to_string(),
            running,
            trace,
            no_update_steps,
            no_update_called,
            reported_failure,
            failure_cause,
            refused,
            limited,
            token_refused,
            failure,
            memory_changes,
            instructions_change,
            routine_session,
            should_compact,
            public: public.clone(),
            snapshot,
            deliveries,
            task_turn,
            channel_turn,
            lane_task,
            compaction_continuation,
            outcome,
            own_lane,
            answer_text,
            latest,
            marker_answer,
            quiet,
            quiet_turn,
            awaits_earlier,
            proposed,
        };
        let checks = gs(&completion.proposed, "kind") == Some("check") && completion.latest.is_some();
        if !checks {
            self.complete_part_b(ports, &mut completion, None)?;
            return Ok(None);
        }
        match self.start_finish_check(ports, &completion, &tool_steps, &tool_outcomes, &turn_plan)? {
            CheckStart::Waiting => {
                ports.put_snapshot(agent_id, &public, &completion.snapshot);
                Ok(Some(completion))
            }
            CheckStart::Ready(gap) => {
                self.complete_part_b(ports, &mut completion, gap)?;
                Ok(None)
            }
        }
    }

    /// `#checkFinish(...)` up to its race: builds the input, asks the host to run the check and makes the first abort
    /// poll.
    fn start_finish_check(&mut self, ports: &mut dyn TurnPorts, c: &Completion, steps: &[Value], outcomes: &[(String, ToolOutcome)], plan: &Value) -> Res<CheckStart> {
        if !self.has_check_finish {
            return Ok(CheckStart::Ready(None));
        }
        let request: Vec<String> = c.deliveries.iter().map(|d| self.redact(gs(delivery_of(d), "text").unwrap_or(""))).filter(|t| !js_trim(t).is_empty()).collect();
        if request.is_empty() {
            return Ok(CheckStart::Ready(None));
        }
        let ids: Vec<&str> = c.deliveries.iter().map(delivery_id).collect();
        let list = messages(&c.snapshot);
        let request_index = list.iter().position(|m| m.get("delivery").and_then(|d| gs(d, "id")).is_some_and(|id| ids.contains(&id)));
        let before: &[Value] = match request_index {
            Some(at) => &list[..at],
            None => &[],
        };
        let kept: Vec<&Value> = before
            .iter()
            .filter(|m| !js_trim(text_of(m)).is_empty() && (gs(m, "author") == Some("user") || (gs(m, "author") == Some("assistant") && gs(m, "itemType") != Some("commentary"))))
            .collect();
        let context: Vec<Value> = kept[kept.len().saturating_sub(FINISH_CHECK_CONTEXT_MESSAGES)..]
            .iter()
            .map(|m| json!({ "author": m.get("author").cloned().unwrap_or(Value::Null), "text": self.redact(text_of(m)) }))
            .collect();
        let mut earlier_ids: Vec<String> = Vec::new();
        for d in &c.deliveries {
            if let Some(plan) = d.get("planContinuation") {
                for id in strings_of(ga(plan, "turnIds")) {
                    if id != c.turn_id && !earlier_ids.contains(&id) {
                        earlier_ids.push(id);
                    }
                }
            }
        }
        let mut earlier: Vec<usize> = earlier_ids.iter().filter_map(|id| latest_turn_answer(list, id)).filter(|i| !js_trim(text_of(&list[*i])).is_empty()).collect();
        earlier.sort_unstable();
        let earlier_answers: Vec<String> = earlier.iter().map(|i| self.redact(text_of(&list[*i]))).collect();
        let step_values: Vec<Value> = steps
            .iter()
            .map(|step| {
                let mut out = step.as_object().cloned().unwrap_or_default();
                for key in ["text", "command", "error"] {
                    if let Some(text) = step.get(key).and_then(Value::as_str) {
                        out.insert(key.into(), json!(self.redact(text)));
                    }
                }
                let outcome = gs(step, "id").and_then(|id| outcomes.iter().find(|(k, _)| k == id)).map(|(_, o)| o);
                if let Some(tool) = outcome.and_then(|o| o.tool.as_deref()).filter(|t| !t.is_empty()) {
                    out.insert("tool".into(), json!(tool));
                }
                if let Some(result) = outcome.and_then(|o| o.result.as_deref()).filter(|t| !t.is_empty()) {
                    out.insert("result".into(), json!(self.redact(result)));
                }
                Value::Object(out)
            })
            .collect();
        let plan_value = if plan.is_object() {
            let mut out = plan.as_object().cloned().unwrap_or_default();
            let steps: Vec<Value> = ga(plan, "steps")
                .iter()
                .map(|s| {
                    let mut step = s.clone();
                    step["text"] = json!(self.redact(gs(s, "text").unwrap_or("")));
                    step
                })
                .collect();
            out.insert("steps".into(), Value::Array(steps));
            Value::Object(out)
        } else {
            Value::Null
        };
        let mut input = Map::new();
        input.insert("request".into(), json!(request));
        input.insert("context".into(), Value::Array(context));
        input.insert("steps".into(), Value::Array(step_values));
        input.insert("plan".into(), plan_value);
        input.insert("answer".into(), json!(self.redact(c.latest.as_ref().map_or("", text_of))));
        if !earlier_answers.is_empty() {
            input.insert("earlierAnswers".into(), json!(earlier_answers));
        }
        let earlier_gaps = ga(&c.proposed, "earlierGaps");
        if !earlier_gaps.is_empty() {
            input.insert("earlierGaps".into(), Value::Array(earlier_gaps.to_vec()));
        }
        input.insert("continuations".into(), c.proposed.get("continuations").cloned().unwrap_or(Value::Null));
        if c.awaits_earlier {
            input.insert("awaitsTeammate".into(), json!(true));
        }
        if ports.call("hooks.checkFinish", &[json!(c.agent_id), Value::Object(input)]).is_err() {
            return Ok(CheckStart::Ready(None));
        }
        let deliveries = c.deliveries.clone();
        Ok(match self.check_poll(ports, &c.agent_id, c.lane_task.as_deref(), &c.turn_id, &deliveries) {
            Some(true) => CheckStart::Waiting,
            _ => CheckStart::Ready(None),
        })
    }

    /// One `mayContinue()` of the finish check: `Some(true)` when the check may go on, `Some(false)` when it must stop,
    /// `None` when a call failed (the race then ends with no gap).
    fn check_poll(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, task_id: Option<&str>, turn_id: &str, deliveries: &[Value]) -> Option<bool> {
        let waits = ports.call("planContinuation.waitsForCheck", &[json!(agent_id), opt(task_id)]).ok()?.as_bool().unwrap_or(false);
        if !waits {
            return Some(false);
        }
        self.may_continue(ports, agent_id, task_id, turn_id, deliveries).ok()
    }

    /// The host's 250 ms abort poll of a waiting finish check (`FINISH_CHECK_ABORT_POLL`). When the turn may not go on,
    /// the check is dropped and the completion ends at once.
    pub fn poll_finish_check(&mut self, ports: &mut dyn TurnPorts, turn_id: &str, now: i64) -> Res<()> {
        self.now = now;
        let Some((agent, task, deliveries)) = self.pending_check_of(turn_id) else { return Ok(()) };
        match self.check_poll(ports, &agent, task.as_deref(), turn_id, &deliveries) {
            Some(true) => Ok(()),
            _ => self.resume_completion(ports, turn_id, None),
        }
    }

    /// The finish check ended: `result` is its `FinishCheckResult` JSON, or `None` after the 30 s deadline or a failure.
    pub fn finish_check_done(&mut self, ports: &mut dyn TurnPorts, turn_id: &str, result: Option<Value>, now: i64) -> Res<()> {
        self.now = now;
        let Some((agent, task, deliveries)) = self.pending_check_of(turn_id) else { return Ok(()) };
        let Some(result) = result.filter(|r| !r.is_null()) else { return self.resume_completion(ports, turn_id, None) };
        let gap = match self.check_poll(ports, &agent, task.as_deref(), turn_id, &deliveries) {
            Some(true) => finish_check_gap(gs(&result, "verdict").unwrap_or(""), gs(&result, "missing")),
            _ => None,
        };
        self.resume_completion(ports, turn_id, gap)
    }

    /// The turns whose completion waits for a finish check.
    pub fn pending_finish_checks(&self) -> Vec<String> {
        self.pending_checks.iter().map(|(k, _)| k.to_string()).collect()
    }

    fn pending_check_of(&self, turn_id: &str) -> Option<(String, Option<String>, Vec<Value>)> {
        self.pending_checks.get(turn_id).map(|p| (p.rest.agent_id.clone(), p.lane_task.clone(), p.deliveries.clone()))
    }

    fn resume_completion(&mut self, ports: &mut dyn TurnPorts, turn_id: &str, gap: Option<String>) -> Res<()> {
        let Some(PendingCheck { rest, after, .. }) = self.pending_checks.get(turn_id).cloned() else { return Ok(()) };
        self.pending_checks.delete(turn_id);
        let mut completion = *rest;
        if let Some(current) = ports.current_snapshot(&completion.agent_id, &completion.public) {
            completion.snapshot = current;
        }
        let (agent, thread, status) = (completion.agent_id.clone(), completion.thread_id.clone(), completion.status.clone());
        let result = self.complete_part_b(ports, &mut completion, gap);
        let ended = self.end_completion(ports, &agent, &thread, turn_id, &status, result);
        let reported = self.report_completion_failure(ports, &agent, ended);
        let next = self.run_after(ports, after);
        reported.and(next)
    }

    /// Part B of `#completeTurn`: from the answer of the finish check to the end.
    fn complete_part_b(&mut self, ports: &mut dyn TurnPorts, c: &mut Completion, gap: Option<String>) -> Res<()> {
        let agent_id = c.agent_id.clone();
        let agent_id = agent_id.as_str();
        let thread_id = c.thread_id.clone();
        let thread_id = thread_id.as_str();
        let turn_id = c.turn_id.clone();
        let turn_id = turn_id.as_str();
        let lane_task = c.lane_task.clone();
        let proposed_kind = gs(&c.proposed, "kind").map(str::to_string);
        let considered = if proposed_kind.as_deref() != Some("check") {
            c.proposed.clone()
        } else {
            match &gap {
                None => Value::Null,
                Some(gap) => call(ports, "planContinuation.afterFinishCheck", &[json!(agent_id), opt(lane_task.as_deref()), json!(gap)])?,
            }
        };
        let considered_kind = gs(&considered, "kind").map(str::to_string);
        let continuation = if !c.compaction_continuation.is_null() {
            c.compaction_continuation.clone()
        } else if !considered.is_null() && !matches!(considered_kind.as_deref(), Some("stopped" | "limitReached")) {
            considered.clone()
        } else {
            Value::Null
        };
        let continues = !continuation.is_null();
        let plan_stopped = considered_kind.as_deref() == Some("stopped") && c.latest.is_none();
        let limit_reached = considered_kind.as_deref() == Some("limitReached");
        if !continues {
            let lane = match &lane_task {
                Some(task) => json!(task),
                None => {
                    let lane = self.lane_for_thread(ports, agent_id, thread_id)?;
                    if lane.as_deref() == Some(super::MESSAGING_LANE) { json!(super::MESSAGING_LANE) } else { Value::Null }
                }
            };
            call(ports, "planContinuation.cancel", &[json!(agent_id), lane])?;
        }
        let public = c.public.clone();
        let snapshot_thread = gs(&c.snapshot, "threadId").map(str::to_string);
        let thread_arg = opt(snapshot_thread.as_deref());
        let results_key = format!("{agent_id}\u{0}{public}");
        let deliveries = c.deliveries.clone();
        let outcome = c.outcome.clone();
        let latest_text: Option<String> = c.latest.as_ref().map(|m| text_of(m).to_string());
        let started_background = c.running.as_ref().is_some_and(|r| r.started_background_work);
        let mut sent = false;
        if !deliveries.is_empty() {
            let terminal = match outcome.as_str() {
                "failed" => "failed",
                "interrupted" => "interrupted",
                _ => "completed",
            };
            let mut resulted: Vec<Value> = Vec::new();
            for context in &deliveries {
                let id = delivery_id(context).to_string();
                self.refused_retries.remove(&id);
                self.failover_retries.delete(&id);
                self.empty_answer_retries.remove(&id);
                if continues {
                    call(ports, "mailbox.requeueForPlan", &[json!(id), json!(turn_id)])?;
                    continue;
                }
                let reason = if terminal == "failed" && c.failure.as_deref().is_some_and(|f| !f.is_empty()) {
                    c.failure.as_deref().map(|f| self.redact(f))
                } else if terminal == "completed" && c.reported_failure.is_some() && (sender_kind(delivery_of(context)) == "routine" || has_channel(context)) {
                    c.reported_failure.as_deref().map(|f| self.redact(f))
                } else {
                    None
                };
                call(ports, "mailbox.markTerminal", &[json!(id), json!(terminal), opt(reason.as_deref())])?;
                sync_call(ports, "mailboxSync.syncDeliveryMessage", &mut c.snapshot, &[json!(id)])?;
            }
            if deliveries.iter().any(|context| sender_kind(delivery_of(context)) == "agent") {
                ports.put_snapshot(agent_id, &public, &c.snapshot);
            }
            if !continues && !call_bool(ports, "conversation.isExecutionThread", std::slice::from_ref(&thread_arg))? && terminal == "completed" {
                let result_text: Option<String> = if c.quiet { c.answer_text.clone() } else { latest_text.clone() };
                let no_result = match &result_text {
                    Some(_) => String::new(),
                    None => {
                        let subagents_id = format!("{turn_id}:subagents");
                        let subagents: Option<Vec<Value>> = messages(&c.snapshot).iter().find(|m| gs(m, "id") == Some(subagents_id.as_str())).and_then(|m| m.get("subagents")).and_then(Value::as_array).cloned();
                        let redactor = &self.redactor;
                        no_result_note(messages(&c.snapshot), turn_id, c.trace.as_ref(), subagents.as_deref(), &|t: &str| redactor.redact_text(t))
                    }
                };
                for context in &deliveries {
                    if self.relay_agent_result(ports, agent_id, turn_id, context, &deliveries, result_text.as_deref(), &no_result)? {
                        resulted.push(context.clone());
                    }
                }
                let text = result_text.clone().unwrap_or(no_result);
                sent = self.relay_task_results(ports, agent_id, turn_id, &deliveries, &text)? || !resulted.is_empty();
            }
            if !resulted.is_empty() {
                keep_last_result(&mut self.last_results, &results_key, LastResult { turn_ids: vec![turn_id.to_string()], requests: resulted, interim: started_background });
            } else {
                self.last_results.delete(&results_key);
            }
            if !continues && (terminal == "failed" || terminal == "interrupted") {
                let temporary = !c.refused && !c.limited && (c.token_refused || c.failure_cause.as_deref().is_some_and(|cause| TEMPORARY_REQUEST_CAUSES.contains(&cause)));
                for context in &deliveries {
                    self.answer_failed_request(ports, agent_id, delivery_id(context), temporary)?;
                }
                let reason = if terminal == "failed" { c.failure.as_deref().filter(|f| !f.is_empty()).map(|f| self.redact(f)) } else { None };
                let note = ended_task_report_note(reason.as_deref(), if terminal == "failed" { "The provider gave no reason." } else { "The turn was stopped." });
                sent |= self.relay_task_results(ports, agent_id, turn_id, &deliveries, &note)?;
            }
            for context in &deliveries {
                let delivery = delivery_of(context);
                if sender_kind(delivery) == "agent"
                    && let Some(sender) = sender_agent(delivery) {
                        call(ports, "hooks.scheduleDrain", &[json!(sender)])?;
                    }
            }
        } else if let Some(running) = c.running.clone().filter(|r| r.unprompted)
            && outcome == "completed" && !continues && !c.no_update_called && c.answer_text.as_deref().is_some_and(|t| !js_trim(t).is_empty())
                && let Some(last) = self.last_results.get(&results_key).cloned()
                    && (running.continues.is_empty() || running.continues.iter().any(|id| last.turn_ids.contains(id))) {
                        let text = c.answer_text.clone().unwrap_or_default();
                        let mut kept: Vec<Value> = Vec::new();
                        ports.put_snapshot(agent_id, &public, &c.snapshot);
                        for request in &last.requests {
                            if self.relay_later_result(ports, agent_id, turn_id, request, &text)? {
                                kept.push(request.clone());
                            }
                        }
                        sent = !kept.is_empty();
                        if kept.is_empty() {
                            self.last_results.delete(&results_key);
                        } else {
                            let mut turn_ids = last.turn_ids.clone();
                            turn_ids.push(turn_id.to_string());
                            self.last_results.set(&results_key, LastResult { turn_ids, requests: kept, interim: running.started_background_work });
                        }
                    }
        // `#sendResult` put a marker of the answer into this chat.
        if sent && let Some(current) = ports.current_snapshot(agent_id, &public) {
            c.snapshot = current;
        }
        if let Some(text) = latest_text.as_deref() {
            if !c.marker_answer && !call_bool(ports, "conversation.isExecutionThread", std::slice::from_ref(&thread_arg))? {
                call(ports, "store.updatePreview", &[json!(agent_id), json!(text)])?;
                let agents = call(ports, "hooks.listAgents", &[])?;
                call(ports, "hooks.emit", &[json!({ "type": "agents-changed", "agents": agents })])?;
            }
            if outcome == "completed" && !c.quiet && !c.marker_answer {
                let paths = answer_file_paths(text);
                if !paths.is_empty() {
                    let latest_id = c.latest.as_ref().and_then(|m| gs(m, "id")).map(str::to_string);
                    let latest_message = latest_id.and_then(|id| messages(&c.snapshot).iter().find(|m| gs(m, "id") == Some(id.as_str())).cloned()).or_else(|| c.latest.clone()).unwrap_or(Value::Null);
                    ports.put_snapshot(agent_id, &public, &c.snapshot);
                    call(ports, "hooks.attachAnswerFiles", &[json!(agent_id), c.snapshot.clone(), latest_message, json!(paths)])?;
                    if let Some(current) = ports.current_snapshot(agent_id, &public) {
                        c.snapshot = current;
                    }
                }
            }
        }
        let has_routine = deliveries.iter().any(|d| sender_kind(delivery_of(d)) == "routine");
        if let (Some(trace), true) = (&c.trace, c.quiet && c.quiet_turn && has_routine && trace_message(messages(&c.snapshot), turn_id).is_none())
            && let Some(steps) = quiet_run_steps_message(turn_id, trace, &c.no_update_steps) {
                messages_mut(&mut c.snapshot).push(steps);
            }
        if let Some(trace) = c.trace.clone() {
            self.attach_trace(ports, &mut c.snapshot, agent_id, turn_id, &trace)?;
        }
        let redactor = &self.redactor;
        if let Some(line) = memory_changes_message(turn_id, &c.memory_changes, &|t: &str| redactor.redact_text(t), &iso(self.now)) {
            messages_mut(&mut c.snapshot).push(line);
        }
        if c.instructions_change.is_object() {
            let message = instructions_change_message(turn_id, &c.instructions_change, &iso(self.now));
            messages_mut(&mut c.snapshot).push(message);
        }
        if continues {
            let kind = gs(&continuation, "kind").unwrap_or("");
            if kind != "finishCheck" {
                let text = match kind {
                    "compaction" => source_text("status.agent.compactionContinues", &[]),
                    "providerExit" => source_text("status.agent.providerExitContinues", &[]),
                    _ => {
                        let current = js_number(continuation.get("current").unwrap_or(&Value::Null));
                        let limit = js_number(continuation.get("limit").unwrap_or(&Value::Null));
                        source_text(if kind == "plan" { "status.agent.planContinues" } else { "status.agent.nextStepContinues" }, &[("current", &current), ("limit", &limit)])
                    }
                };
                messages_mut(&mut c.snapshot).push(json!({
                    "id": format!("{turn_id}:plan-continuation"),
                    "author": "system",
                    "source": "system",
                    "status": "completed",
                    "createdAt": iso(self.now),
                    "itemType": PLAN_CONTINUATION_ITEM_TYPE,
                    "text": text,
                }));
            }
        } else if plan_stopped || limit_reached {
            messages_mut(&mut c.snapshot).push(json!({
                "id": format!("{turn_id}:plan-stopped"),
                "author": "system",
                "source": "system",
                "status": "completed",
                "createdAt": iso(self.now),
                "itemType": PLAN_CONTINUATION_ITEM_TYPE,
                "text": source_text(if plan_stopped { "status.agent.planStopped" } else { "status.agent.continuationLimitReached" }, &[]),
            }));
        }
        if c.own_lane && outcome == "failed" {
            let in_lane = call_bool(ports, "hooks.inMessagingLane", &[json!(agent_id), json!(public)])?;
            if let (false, Some(running)) = (in_lane, &c.running) {
                let provider = running.client.provider.clone();
                let expired = source_text("error.provider.signInExpired", &[("provider", provider_name(&provider))]);
                if c.failure.as_deref() == Some(expired.as_str()) {
                    messages_mut(&mut c.snapshot).push(json!({
                        "id": format!("{turn_id}:sign-in-failure"),
                        "author": "system",
                        "source": "system",
                        "status": "completed",
                        "createdAt": iso(self.now),
                        "itemType": format!("{SIGN_IN_FAILURE_ITEM_TYPE_PREFIX}{provider}"),
                        "text": expired,
                    }));
                }
            }
        }
        let snapshot = c.snapshot.clone();
        self.emit_conversation(ports, agent_id, &public, &snapshot, Some("turn.completed"), Some(json!({ "turnId": turn_id, "status": outcome })))?;
        if !deliveries.is_empty()
            && let Err(failure) = ports.call("mailboxSync.emitQueue", &[json!(agent_id)]) {
                call(ports, "hooks.emitError", &[json!("delivery_reconciliation_pending"), json!({ "$error": failure.0 }), json!(agent_id)])?;
                call(ports, "mailboxSync.retryDeliveryReconciliation", &[json!(agent_id)])?;
            }
        let origin = deliveries.first().map(|d| sender_kind(delivery_of(d)).to_string()).filter(|k| !k.is_empty()).unwrap_or_else(|| "unknown".to_string());
        let mut event = json!({ "type": "turn-completed", "agentId": agent_id, "threadId": public, "turnId": turn_id, "status": outcome, "origin": origin });
        if c.quiet {
            set(&mut event, "quiet", json!(true));
        }
        if continues {
            set(&mut event, "continues", json!(true));
        }
        call(ports, "hooks.emit", &[event])?;
        if proposed_kind.as_deref() == Some("check") {
            call(ports, "hooks.emitRuntimeSnapshot", &[])?;
        }
        if !c.channel_turn && !c.routine_session {
            let counts = outcome == "completed" && !c.quiet && !continues && deliveries.iter().all(|d| sender_kind(delivery_of(d)) != "routine");
            let memory_committed = c.memory_changes.iter().any(|change| change.action != "notChanged");
            let side_thread = if c.task_turn { thread_arg.clone() } else { Value::Null };
            call(ports, "hooks.conversationTurnEnded", &[json!(agent_id), side_thread, json!(counts), json!(memory_committed)])?;
        }
        if c.should_compact {
            call(ports, "compaction.request", &[json!(agent_id), json!(thread_id)])?;
        } else {
            call(ports, "hooks.scheduleDrain", &[json!(agent_id)])?;
        }
        Ok(())
    }

    /// The `continuedWork` effect of `#completeTurn`: the work steps of the stopped turn as a usage-limit continuation.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn continued_work(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, thread_id: &str, turn_id: &str, running: Option<&RunningTurn>, trace: Option<&Value>, snapshot: &mut Value) -> Res<Value> {
        let work_steps = match running {
            Some(r) => match ports.call("handoffToolSteps.readCapturedSteps", &[r.client.arg(), json!(thread_id), json!(turn_id)]) {
                Ok(steps) => gs(&steps, turn_id).unwrap_or("").to_string(),
                Err(_) => String::new(),
            },
            None => String::new(),
        };
        if let Some(trace) = trace {
            self.attach_trace(ports, snapshot, agent_id, turn_id, trace)?;
        }
        let trace_steps = trace
            .map(|t| {
                ga(t, "steps")
                    .iter()
                    .filter(|s| gs(s, "kind") == Some("tool"))
                    .map(|s| {
                        let state = if s.get("endedAt").is_none_or(Value::is_null) {
                            "interrupted"
                        } else if s.get("failed") == Some(&json!(true)) {
                            "failed"
                        } else {
                            "completed"
                        };
                        format!("{} ({state})", gs(s, "command").or_else(|| gs(s, "text")).unwrap_or("tool"))
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();
        let text = if !work_steps.is_empty() {
            work_steps
        } else if !trace_steps.is_empty() {
            format!("Full tool results are unavailable. Verify the saved work.\n{trace_steps}")
        } else {
            String::new()
        };
        Ok(json!({ "turnId": turn_id, "previousTurnIds": [turn_id], "workSteps": self.redact(&text) }))
    }
}

enum CheckStart {
    /// The check did not run, or its first poll stopped it; the gap is known.
    Ready(Option<String>),
    /// The check runs; the host polls and ends it.
    Waiting,
}

fn plan_of(snapshot: &Value, plan_id: &str) -> Value {
    messages(snapshot).iter().find(|m| gs(m, "id") == Some(plan_id)).and_then(|m| m.get("plan")).filter(|p| !p.is_null()).cloned().unwrap_or(Value::Null)
}

fn earlier_plan_of(snapshot: &Value, turn_id: &str) -> Value {
    messages(snapshot)
        .iter()
        .rev()
        .find(|m| gs(m, "itemType") == Some(CONVERSATION_PLAN_ITEM_TYPE) && gs(m, "turnId") != Some(turn_id))
        .and_then(|m| m.get("plan"))
        .filter(|p| !p.is_null())
        .cloned()
        .unwrap_or(Value::Null)
}

/// `#answerWithNarration(messages, turnId, narrationId)`.
fn answer_with_narration(snapshot: &mut Value, turn_id: &str, narration: Option<&str>) -> bool {
    let list = messages_mut(snapshot);
    let Some(at) = list.iter().position(|m| gs(m, "id").is_some_and(|id| Some(id) == narration) && gs(m, "turnId") == Some(turn_id)) else { return false };
    if gs(&list[at], "itemType") != Some("commentary") || js_trim(text_of(&list[at])).is_empty() {
        return false;
    }
    set(&mut list[at], "itemType", json!("final_answer"));
    let mut index = list.len();
    while index > 0 {
        index -= 1;
        let message = &list[index];
        let empty = if gs(message, "itemType") == Some("final_answer") {
            let mut row = message.clone();
            set(&mut row, "itemType", json!("agentMessage"));
            is_empty_attempt_text(&row, turn_id)
        } else {
            is_empty_attempt_text(message, turn_id)
        };
        if empty {
            list.remove(index);
        }
    }
    true
}

/// `instructionsChangeMessage(turnId, change)`.
fn instructions_change_message(turn_id: &str, change: &Value, now: &str) -> Value {
    let len = |key: &str| gs(change, key).map_or(0, crate::js_text::utf16_len);
    let undoable = len("before") <= INSTRUCTIONS_FILE_LIMIT && len("after") <= INSTRUCTIONS_FILE_LIMIT;
    let mut message = json!({
        "id": format!("{turn_id}:instructions-change"),
        "author": "system",
        "source": "system",
        "status": "completed",
        "createdAt": now,
        "itemType": INSTRUCTIONS_CHANGE_ITEM_TYPE,
        "text": source_text("status.agent.instructionsChanged", &[]),
    });
    if undoable {
        message["instructionsChange"] = change.clone();
    }
    message
}

/// `keepBounded(#lastResults, key, value)`.
pub(crate) fn keep_last_result(map: &mut OrderedMap<LastResult>, key: &str, value: LastResult) {
    super::keep_bounded(map, key, value, super::TURN_TIMING_LIMIT);
}

/// `endedTaskReportNote(reason, fallback)`.
pub fn ended_task_report_note(reason: Option<&str>, fallback: &str) -> String {
    let reason = reason.unwrap_or(fallback);
    [
        "Status: blocked".to_string(),
        format!(
            "Result: CodeBot note, not written by this teammate: the task for this request ended, but the teammate's turn that read its result ended before the teammate answered. {}",
            utf16_head(reason, ENDED_TASK_REPORT_REASON_LIMIT)
        ),
        "Evidence: none".to_string(),
        "Unblock: The teammate's chat has the task result. Send the request again if you still need the answer.".to_string(),
    ]
    .join("\n")
}

/// `dropPlaceholderAnswers(snapshot, turnId)`: removes answers of the turn that carry only symbols.
pub fn drop_placeholder_answers(snapshot: &mut Value, turn_id: &str) {
    static LETTER_OR_NUMBER: OnceLock<fancy_regex::Regex> = OnceLock::new();
    let letters = LETTER_OR_NUMBER.get_or_init(|| js_regex(r"[\p{L}\p{N}]", true, false));
    let list = messages_mut(snapshot);
    let mut index = list.len();
    while index > 0 {
        index -= 1;
        let message = &list[index];
        if gs(message, "author") != Some("assistant") || gs(message, "turnId") != Some(turn_id) {
            continue;
        }
        if matches!(gs(message, "itemType"), Some("commentary" | "question_prompt" | "plan" | "subagents")) {
            continue;
        }
        let has_attachments = message.get("attachments").and_then(Value::as_array).is_some_and(|a| !a.is_empty());
        let has_media = present(message.get("imageGeneration")) || present(message.get("videoGeneration"));
        if has_attachments || has_media {
            continue;
        }
        let text = text_of(message);
        if js_trim(text).is_empty() || letters.is_match(text).unwrap_or(false) {
            continue;
        }
        list.remove(index);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholder_answers_without_letters_are_dropped() {
        let mut snapshot = json!({"messages": [
            {"id": "a", "author": "assistant", "turnId": "t", "text": "..."},
            {"id": "b", "author": "assistant", "turnId": "t", "text": "Done"},
            {"id": "c", "author": "assistant", "turnId": "u", "text": "..."},
            {"id": "d", "author": "assistant", "turnId": "t", "text": "", "itemType": "agentMessage"},
        ]});
        drop_placeholder_answers(&mut snapshot, "t");
        let ids: Vec<&str> = messages(&snapshot).iter().filter_map(|m| gs(m, "id")).collect();
        assert_eq!(ids, vec!["b", "c", "d"]);
    }

    #[test]
    fn task_report_note_has_four_lines() {
        let note = ended_task_report_note(None, "The turn was stopped.");
        assert_eq!(note.lines().count(), 4);
        assert!(note.contains("The turn was stopped."));
    }

    #[test]
    fn narration_becomes_the_answer() {
        let mut snapshot = json!({"messages": [
            {"id": "n", "author": "assistant", "turnId": "t", "itemType": "commentary", "text": "Here it is"},
            {"id": "e", "author": "assistant", "turnId": "t", "itemType": "agentMessage", "text": " "},
        ]});
        assert!(answer_with_narration(&mut snapshot, "t", Some("n")));
        assert_eq!(messages(&snapshot).len(), 1);
        assert_eq!(messages(&snapshot)[0]["itemType"], json!("final_answer"));
    }
}
