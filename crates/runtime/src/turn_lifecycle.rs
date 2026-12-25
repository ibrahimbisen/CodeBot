//! The turn loop of the agent runtime: a port of `TurnLifecycle` (`src/backend/agent/turn-lifecycle.ts`).
//!
//! Shape. [`TurnLifecycle`] holds the per-turn state (running turns, errors, held provider failures, traces, notices,
//! subagent counts, quiet-end and compaction timers). Everything outside that state is reached through one trait,
//! [`TurnPorts`]: `call(name, args)` is one call to one of the TS dependencies (`mailbox.markTerminal`,
//! `conversation.emitConversation`, `hooks.emit`, ...), named and shaped exactly as the whole-turn recorder logs it
//! (`tools/record-whole-turn.ts`). A production implementation maps the names to the db, provider and UI crates; the
//! replay test (`tests/turn_lifecycle.rs`) answers them from the recorded log and fails at the first call that differs
//! in name, arguments or order. Snapshots are JSON values: a call site reads one with `conversation.ensureSnapshot`,
//! edits its copy, and writes it back with [`TurnPorts::put_snapshot`] (the TS code edits the cached object in place).
//!
//! Ports that are not TS dependencies, named `<module>.<function>` or `<object>.<method>`:
//! - `client.<method>` with the client as `{"$client": id}` first: `request` (`turn/interrupt`, `thread/revert`; the
//!   revert has a fourth argument, its time limit in ms), `contextWindow`, `wakesAfterBackgroundWork`,
//!   `wakeAfterLostWork`. A failed `client.request` is a [`PortError`].
//! - `handoffToolSteps.readCapturedSteps(client, threadId, turnId)` (2 s limit in TS; the host keeps it) answers
//!   `{turnId: steps}`; `skillLoads.skillLoadTokens(load, place)`; `workspaceSandbox.codexSandboxMode(agent)`;
//!   `usage.collect(agent {id, model}, session, method, params)` for `collectProviderUsage`.
//! - `timers.set(ms)` answers a handle (any JSON); `timers.clear(handle)`. When a timer is due the host calls
//!   [`TurnLifecycle::fire_timer`] with the handle. These are the `setTimeout` calls of the quiet-end check and the
//!   provider compaction deadline.
//!
//! The finish check. TS races `hooks.checkFinish` against an abort poll (every 250 ms) and a 30 s deadline in the
//! middle of `#completeTurn`. Here the completion stops at that point: `hooks.checkFinish(agentId, input)` asks the
//! host to start the check (its answer is not read), the first poll runs at once, and the host then calls
//! [`TurnLifecycle::poll_finish_check`] every 250 ms and [`TurnLifecycle::finish_check_done`] with the check's result
//! (or `None` after the deadline or a failure). The completion then goes on with the snapshot that
//! [`TurnPorts::current_snapshot`] gives (the TS code keeps editing the same cached object).
//!
//! Effect forks that start at once (the started turn's delivery association, skill-load recording, the
//! `Effect.runFork` of an interrupt) run in order here, which is how the recorded logs read.
pub mod answer_files;
pub mod causes;
pub mod children;
pub mod complete;
pub mod errors;
pub mod file_history;
pub mod notify;
pub mod quiet;
pub mod settle;
pub mod subagents;
pub mod texts;
pub mod util;

use crate::agent_client::Notification;
use crate::js_text::js_trim;
use crate::redaction::Redactor;
use crate::thread_registry::OrderedMap;
use crate::turn_traces::{TraceEvent, TurnTraces};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
pub use settle::After;
use subagents::BackgroundProcesses;
use util::{gs, iso, messages, messages_mut, new_assistant_message, set, some_text};

/// A failed call to a dependency (a `TurnOperationFailed` or a thrown error in TS).
#[derive(Debug, Clone, PartialEq)]
pub struct PortError(pub String);

pub type PortResult = Result<Value, PortError>;

#[derive(Debug, Clone, PartialEq)]
pub enum TurnError {
    Port(String),
    /// The event needs a branch that the Rust loop does not have. Nothing was changed for it. No branch of the turn
    /// loop returns this any more; the variant stays for callers that match on it.
    Unsupported(&'static str),
}

impl From<PortError> for TurnError {
    fn from(e: PortError) -> Self {
        TurnError::Port(e.0)
    }
}

pub type Res<T> = Result<T, TurnError>;

/// Everything outside the lifecycle's own state.
pub trait TurnPorts {
    /// One call to a dependency. `name` is `dep.method`; `args` are the JSON of the TS arguments (clients as
    /// `{"$client": id}`, snapshots as their JSON). The answer is the JSON of the TS return value (`null` for none).
    fn call(&mut self, name: &str, args: &[Value]) -> PortResult;
    /// [`TurnPorts::call`] of a dependency that the TS awaits: when the answer is not there at once, the ports run
    /// `on_wait` before they wait, so that the caller lets other operations of its engine run meanwhile. Ports that
    /// answer at once never run it.
    fn call_waiting(&mut self, name: &str, args: &[Value], on_wait: &mut dyn FnMut()) -> PortResult {
        let _ = on_wait;
        self.call(name, args)
    }
    /// A call whose answer the loop does not need: a fork of the TS, or the last wait of a turn. The app goes on with it
    /// alone, because the loop runs the events of all agents one after the other. A recording sees a plain call.
    fn call_forked(&mut self, name: &str, args: &[Value]) {
        let _ = self.call(name, args);
    }
    /// Runs `wait`, which blocks until another operation of the engine ended. Ports that hold the engine give it back
    /// meanwhile.
    fn wait_for_others(&mut self, wait: &mut dyn FnMut()) {
        wait();
    }
    /// Store the working copy of a conversation snapshot after the loop edited it. Not a TS call.
    fn put_snapshot(&mut self, agent_id: &str, thread_id: &str, snapshot: &Value);
    /// The cached snapshot as it is now, without a TS call: the finish check reads it again when the completion goes
    /// on (TS keeps editing the same object). `None` keeps the copy the completion had.
    fn current_snapshot(&mut self, agent_id: &str, thread_id: &str) -> Option<Value> {
        let _ = (agent_id, thread_id);
        None
    }
    /// Adds a piece of streamed text to its message in the cached snapshot itself ([`append_text`]), so that a long
    /// chat is not copied for each piece. `None`: the loop edits its copy, as the TS edits the cached object.
    fn append_text(&mut self, agent_id: &str, thread_id: &str, piece: &TextPiece<'_>) -> Option<StreamedMessage> {
        let _ = (agent_id, thread_id, piece);
        None
    }
}

/// A piece of the text that a provider streams.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextPiece<'a> {
    pub message_id: &'a str,
    pub text: &'a str,
    /// `item/reasoning/*`: only a commentary takes it.
    pub reasoning: bool,
    /// `item/reasoning/summaryPartAdded`: a message without a text takes nothing.
    pub new_part: bool,
}

/// The message that took a piece.
#[derive(Debug, Clone, PartialEq)]
pub struct StreamedMessage {
    pub commentary: bool,
    pub created_at: Value,
}

/// Adds `piece` to its message in `snapshot`. `None`, with no change: the message is not there, or the piece does more
/// than add its text (it makes the message a commentary, or it adds nothing).
pub fn append_text(snapshot: &mut Value, piece: &TextPiece<'_>) -> Option<StreamedMessage> {
    let at = util::find_message(snapshot, piece.message_id)?;
    let message = messages_mut(snapshot).get_mut(at)?;
    let commentary = gs(message, "itemType") == Some("commentary");
    if piece.reasoning && !commentary || piece.new_part && util::text_of(message).is_empty() {
        return None;
    }
    let created_at = message.get("createdAt").cloned().unwrap_or(Value::Null);
    match message.get_mut("text") {
        Some(Value::String(text)) => text.push_str(piece.text),
        _ => set(message, "text", json!(piece.text)),
    }
    if gs(message, "status") != Some("streaming") {
        set(message, "status", json!("streaming"));
    }
    Some(StreamedMessage { commentary, created_at })
}

/// The client that delivered an event (`AgentClient`): its identity and the plain members the loop reads.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SourceInfo {
    pub id: String,
    pub provider: String,
    /// `contextCompaction`: `events`, `request`, `native`, `handoff`, `unsupported`.
    pub context_compaction: Option<String>,
    pub compacts_on_demand: bool,
    pub compacts_itself: bool,
    /// `modelAddressVariable`.
    pub model_address_variable: Option<String>,
    /// Whether the client has `contextWindow`, `wakesAfterBackgroundWork`, `wakeAfterLostWork`.
    pub has_context_window: bool,
    pub wakes_after_background_work: bool,
    pub wakes_after_lost_work: bool,
}

impl SourceInfo {
    pub fn new(id: &str, provider: &str) -> Self {
        SourceInfo { id: id.to_string(), provider: provider.to_string(), ..SourceInfo::default() }
    }

    pub fn arg(&self) -> Value {
        json!({ "$client": self.id })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DeliveryStart {
    pub picked_at: i64,
    pub provider_start_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TurnTiming {
    pub queue_wait_ms: Option<i64>,
    pub start_ms: Option<i64>,
    pub provider_start_ms: Option<i64>,
    pub first_output_ms: Option<i64>,
}

const TURN_TIMING_LIMIT: usize = 64;
pub(crate) const ENDED_TURN_LIMIT: usize = 256;
const SELF_STARTED_ORIGIN_LIMIT: usize = 4096;
pub(crate) const REQUEST_SEARCH_TURN_LIMIT: usize = 64;
pub(crate) const AGENT_INPUT_LIMIT: usize = 100;

pub const MESSAGING_LANE: &str = "\u{1}messaging";
const CHANNEL_LANE_PREFIX: &str = "\u{1}channel:";

pub const STEP_DETAIL_CONTENT_KEY: &str = "detailContent";

pub fn channel_lane(channel_id: &str) -> String {
    format!("{CHANNEL_LANE_PREFIX}{channel_id}")
}

/// One running turn (`#runningTurns` value).
#[derive(Debug, Clone)]
pub struct RunningTurn {
    pub client: SourceInfo,
    pub agent_id: String,
    pub thread_id: String,
    pub started_at: i64,
    pub sent_at: Option<i64>,
    pub start: Option<DeliveryStart>,
    pub first_output_at: Option<i64>,
    pub produced: bool,
    pub acted: bool,
    pub carried_history: bool,
    pub worked_besides_reaction: bool,
    pub compacted: bool,
    pub started_background_work: bool,
    pub narration: Option<String>,
    pub narration_step_known: bool,
    pub narration_open_tools: HashSet<String>,
    pub open_tools: Vec<String>,
    pub failure_reports: Vec<String>,
    pub last_event_at: i64,
    pub unprompted: bool,
    pub reports: OrderedMap<String>,
    pub continues: Vec<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct StartEntry {
    pub(crate) start: DeliveryStart,
    pub(crate) token: u64,
}

#[derive(Debug, Clone)]
pub struct WaitingThread {
    pub agent_id: String,
    pub client: SourceInfo,
    pub since: i64,
}

/// `#lastResults` value.
#[derive(Debug, Clone)]
pub struct LastResult {
    pub turn_ids: Vec<String>,
    pub requests: Vec<Value>,
    pub interim: bool,
}

/// `HeldProviderError` (and the extra marks of a held compaction failure).
#[derive(Debug, Clone, PartialEq)]
pub struct HeldError {
    pub message: String,
    /// `FailureContext & { causeCode }` as its JSON.
    pub context: Value,
    pub quiet: bool,
    pub link: Option<String>,
    pub moves_to_backup: bool,
    pub stalled: bool,
    pub looped: bool,
    pub exited: bool,
}

impl HeldError {
    pub(crate) fn new(message: &str, context: Value) -> Self {
        HeldError { message: message.to_string(), context, quiet: false, link: None, moves_to_backup: false, stalled: false, looped: false, exited: false }
    }

    pub(crate) fn cause(&self) -> &str {
        gs(&self.context, "causeCode").unwrap_or("")
    }

    pub(crate) fn provider(&self) -> &str {
        gs(&self.context, "provider").unwrap_or("")
    }
}

/// `CodexSubagentParent`.
#[derive(Debug, Clone, PartialEq)]
pub struct CodexParent {
    pub agent_id: String,
    pub thread_id: String,
    pub turn_id: String,
}

/// What a `setTimeout` of the loop was for.
#[derive(Debug, Clone)]
pub(crate) enum TimerKind {
    QuietEnd { agent_id: String, turn_id: String, called_at: i64, quiet_for: i64, repeated: bool },
    CompactionDeadline { agent_id: String, thread_id: String, turn_id: String, client: SourceInfo, run_ms: i64 },
}

/// A completion that waits for its finish check (see the module docs).
#[derive(Clone)]
pub struct PendingCheck {
    pub(crate) rest: Box<complete::Completion>,
    pub(crate) deliveries: Vec<Value>,
    pub(crate) lane_task: Option<String>,
    pub(crate) after: After,
}

pub struct TurnLifecycle {
    pub(crate) home: String,
    pub(crate) redactor: Redactor,
    pub(crate) has_check_finish: bool,
    pub(crate) has_step_detail: bool,
    pub(crate) failed_turns: OrderedMap<String>,
    pub(crate) observed_compactions: OrderedMap<String>,
    pub(crate) item_turns: OrderedMap<String>,
    pub(crate) traces: TurnTraces,
    pub(crate) turn_errors: OrderedMap<String>,
    pub(crate) turn_causes: OrderedMap<String>,
    pub(crate) turn_retries: OrderedMap<i64>,
    pub(crate) capacity_notices: HashSet<String>,
    pub(crate) retry_notices: HashSet<String>,
    pub(crate) running_turns: OrderedMap<RunningTurn>,
    pub(crate) unread_reports: OrderedMap<OrderedMap<String>>,
    pub(crate) self_started_origins: OrderedMap<Vec<String>>,
    pub(crate) last_results: OrderedMap<LastResult>,
    pub(crate) delivery_starts: OrderedMap<StartEntry>,
    start_tokens: u64,
    pub(crate) turn_timings: OrderedMap<TurnTiming>,
    pub(crate) limited_turns: OrderedMap<Option<f64>>,
    pub(crate) failover_turns: OrderedMap<HeldError>,
    pub(crate) compaction_failures: OrderedMap<HeldError>,
    pub(crate) compaction_deadlines: OrderedMap<Value>,
    pub(crate) failover_retries: OrderedMap<Vec<String>>,
    /// `#emptyAnswerRetries`: deliveries whose next run answers an empty teammate-result turn.
    pub(crate) empty_answer_retries: HashSet<String>,
    pub(crate) refused_retries: HashSet<String>,
    pub(crate) safety_blocked_turns: HashSet<String>,
    pub(crate) session_failures: OrderedMap<i64>,
    pub(crate) no_update_turns: HashSet<String>,
    pub(crate) task_start_turns: HashSet<String>,
    pub(crate) no_update_steps: OrderedMap<Vec<String>>,
    pub(crate) quiet_turns: Vec<String>,
    pub(crate) follow_up_turns: Vec<String>,
    pub(crate) quiet_channel_turns: HashSet<String>,
    pub(crate) quiet_empty_answers: HashSet<String>,
    pub(crate) quiet_end_timers: OrderedMap<Value>,
    pub(crate) quiet_stops: HashSet<String>,
    pub(crate) quiet_repeats: HashSet<String>,
    pub(crate) reported_failures: OrderedMap<String>,
    pub(crate) channel_result_notes: OrderedMap<Vec<String>>,
    pub(crate) ended_turns: Vec<String>,
    pub(crate) completing_turns: HashSet<String>,
    pub(crate) last_event_at: OrderedMap<i64>,
    pub(crate) codex_children: OrderedMap<CodexParent>,
    pub(crate) codex_child_turns: OrderedMap<(String, SourceInfo)>,
    pub(crate) subagent_turns: OrderedMap<OrderedMap<SubagentTurn>>,
    pub(crate) background_processes: BackgroundProcesses,
    pub(crate) resumed_subagents: HashSet<String>,
    pub(crate) waiting_threads: OrderedMap<WaitingThread>,
    pub(crate) archivable_routine_sessions: HashSet<String>,
    pub(crate) timers: HashMap<String, TimerKind>,
    pub(crate) pending_checks: OrderedMap<PendingCheck>,
    /// The clock of the event being handled (`Date.now()`).
    pub(crate) now: i64,
}

#[derive(Clone, PartialEq)]
pub(crate) struct SubagentTurn {
    pub running: i64,
    pub since: i64,
    pub thread: Option<String>,
}

const SUBAGENT_THREAD_LIMIT: usize = 100;

pub(crate) fn keep_bounded<V>(map: &mut OrderedMap<V>, key: &str, value: V, limit: usize) {
    map.delete(key);
    map.set(key, value);
    while map.iter().count() > limit {
        let oldest = map.iter().next().map(|(k, _)| k.to_string());
        match oldest {
            Some(k) => map.delete(&k),
            None => break,
        }
    }
}

pub(crate) fn timer_key(handle: &Value) -> String {
    handle.to_string()
}

/// `isStreamingDelta`.
pub fn is_streaming_delta(method: &str) -> bool {
    crate::turn_core::is_streaming_delta(method)
}

impl TurnLifecycle {
    /// `has_check_finish` and `has_step_detail` say whether the optional hooks `checkFinish` and `recordStepDetail` exist.
    pub fn new(home: &str, has_check_finish: bool, has_step_detail: bool) -> Self {
        TurnLifecycle {
            home: home.to_string(),
            redactor: Redactor::new(),
            has_check_finish,
            has_step_detail,
            failed_turns: OrderedMap::default(),
            observed_compactions: OrderedMap::default(),
            item_turns: OrderedMap::default(),
            traces: TurnTraces::new(),
            turn_errors: OrderedMap::default(),
            turn_causes: OrderedMap::default(),
            turn_retries: OrderedMap::default(),
            capacity_notices: HashSet::new(),
            retry_notices: HashSet::new(),
            running_turns: OrderedMap::default(),
            unread_reports: OrderedMap::default(),
            self_started_origins: OrderedMap::default(),
            last_results: OrderedMap::default(),
            delivery_starts: OrderedMap::default(),
            start_tokens: 0,
            turn_timings: OrderedMap::default(),
            limited_turns: OrderedMap::default(),
            failover_turns: OrderedMap::default(),
            compaction_failures: OrderedMap::default(),
            compaction_deadlines: OrderedMap::default(),
            failover_retries: OrderedMap::default(),
            empty_answer_retries: HashSet::new(),
            refused_retries: HashSet::new(),
            safety_blocked_turns: HashSet::new(),
            session_failures: OrderedMap::default(),
            no_update_turns: HashSet::new(),
            task_start_turns: HashSet::new(),
            no_update_steps: OrderedMap::default(),
            quiet_turns: Vec::new(),
            follow_up_turns: Vec::new(),
            quiet_channel_turns: HashSet::new(),
            quiet_empty_answers: HashSet::new(),
            quiet_end_timers: OrderedMap::default(),
            quiet_stops: HashSet::new(),
            quiet_repeats: HashSet::new(),
            reported_failures: OrderedMap::default(),
            channel_result_notes: OrderedMap::default(),
            ended_turns: Vec::new(),
            completing_turns: HashSet::new(),
            last_event_at: OrderedMap::default(),
            codex_children: OrderedMap::default(),
            codex_child_turns: OrderedMap::default(),
            subagent_turns: OrderedMap::default(),
            background_processes: BackgroundProcesses::default(),
            resumed_subagents: HashSet::new(),
            waiting_threads: OrderedMap::default(),
            archivable_routine_sessions: HashSet::new(),
            timers: HashMap::new(),
            pending_checks: OrderedMap::default(),
            now: 0,
        }
    }

    /// The secret registry that redacts texts (`redactText` of the logging package). The MCP gateway tokens that
    /// `hooks.redactMcp` hides in TS must be registered here.
    pub fn redactor_mut(&mut self) -> &mut Redactor {
        &mut self.redactor
    }

    pub(crate) fn redact(&self, text: &str) -> String {
        self.redactor.redact_text(text)
    }

    pub fn failed_turns(&self) -> Vec<(String, String)> {
        self.failed_turns.iter().map(|(a, t)| (a.to_string(), t.clone())).collect()
    }

    /// `subagentTurns(agentIds)`.
    pub fn subagent_turns(&self, agent_ids: &[String]) -> Vec<Value> {
        let mut out = Vec::new();
        for (agent, counts) in self.subagent_turns.iter() {
            let Some(turn) = counts.iter().last().map(|(k, _)| k.to_string()) else { continue };
            if !agent_ids.iter().any(|a| a == agent) {
                continue;
            }
            let running: i64 = counts.iter().map(|(_, c)| c.running).sum();
            let since = counts.iter().map(|(_, c)| c.since).min().unwrap_or(0);
            let mut threads: OrderedMap<i64> = OrderedMap::default();
            for (_, count) in counts.iter() {
                let Some(thread) = count.thread.as_deref() else { continue };
                let sum = threads.get(thread).copied().unwrap_or(0) + count.running;
                threads.set(thread, sum);
            }
            let threads: Vec<Value> =
                threads.iter().take(SUBAGENT_THREAD_LIMIT).map(|(thread, running)| json!({ "threadId": thread, "running": running })).collect();
            out.push(json!({ "agentId": agent, "turnId": turn, "running": running, "since": since, "threads": threads }));
        }
        out
    }

    /// `backgroundProcesses(agentIds)`.
    pub fn background_processes(&self, agent_ids: &[String]) -> Vec<Value> {
        self.background_processes.list(agent_ids)
    }

    /// `backgroundWork(agentIds)`: `(agentId, taskId, since)`.
    pub fn background_work(&mut self, ports: &mut dyn TurnPorts, agent_ids: &[String]) -> Res<Vec<(String, Option<String>, i64)>> {
        let mut work = Vec::new();
        let waiting: Vec<(String, String, i64)> = self.waiting_threads.iter().map(|(t, w)| (t.to_string(), w.agent_id.clone(), w.since)).collect();
        for (thread, agent, since) in waiting {
            if !agent_ids.contains(&agent) {
                continue;
            }
            let task = self.task_for_thread(ports, &agent, &thread)?;
            let own_chat = if call_bool(ports, "conversation.isRoutineSession", &[json!(thread)])? {
                false
            } else {
                let public = self.public_thread_id(ports, &agent, &thread)?;
                let stored = call(ports, "store.get", &[json!(agent)])?;
                gs(&stored, "threadId") == Some(public.as_str())
            };
            if task.is_some() || own_chat {
                work.push((agent, task, since));
            }
        }
        let start = work.len().saturating_sub(AGENT_INPUT_LIMIT);
        Ok(work.split_off(start))
    }

    /// `forgetAgent(agentId)` (the file history is a port: `fileHistory.forgetAgent`).
    pub fn forget_agent(&mut self, ports: &mut dyn TurnPorts, agent_id: &str) -> Res<()> {
        call(ports, "fileHistory.forgetAgent", &[json!(agent_id)])?;
        self.failed_turns.delete(agent_id);
        self.subagent_turns.delete(agent_id);
        self.background_processes.forget(agent_id);
        let threads: Vec<String> = self.waiting_threads.iter().filter(|(_, w)| w.agent_id == agent_id).map(|(t, _)| t.to_string()).collect();
        for thread in threads {
            self.waiting_threads.delete(&thread);
        }
        self.last_event_at.delete(agent_id);
        let prefix = format!("{agent_id}\u{0}");
        let keys: Vec<String> = self.last_results.iter().filter(|(k, _)| k.starts_with(&prefix)).map(|(k, _)| k.to_string()).collect();
        for key in keys {
            self.last_results.delete(&key);
        }
        let children: Vec<String> = self.codex_children.iter().filter(|(_, p)| p.agent_id == agent_id).map(|(c, _)| c.to_string()).collect();
        for child in children {
            self.codex_children.delete(&child);
        }
        Ok(())
    }

    pub fn deliveries_starting(&mut self, delivery_ids: &[String], start: DeliveryStart) {
        self.start_tokens += 1;
        let token = self.start_tokens;
        for id in delivery_ids {
            keep_bounded(&mut self.delivery_starts, id, StartEntry { start: start.clone(), token }, TURN_TIMING_LIMIT);
        }
    }

    pub fn take_turn_timing(&mut self, turn_id: &str) -> Option<TurnTiming> {
        let timing = self.turn_timings.get(turn_id).cloned();
        self.turn_timings.delete(turn_id);
        timing
    }

    pub(crate) fn keep_turn_timing(&mut self, turn_id: &str, running: &RunningTurn) {
        let start = running.start.as_ref();
        let timing = TurnTiming {
            queue_wait_ms: match (start, running.sent_at) {
                (Some(s), Some(sent)) => Some((s.picked_at - sent).max(0)),
                _ => None,
            },
            start_ms: start.map(|s| (running.started_at - s.picked_at).max(0)),
            provider_start_ms: start.and_then(|s| s.provider_start_ms),
            first_output_ms: running.first_output_at.map(|f| f - running.started_at),
        };
        keep_bounded(&mut self.turn_timings, turn_id, timing, TURN_TIMING_LIMIT);
    }

    pub fn turn_started_at(&self, turn_id: &str) -> Option<i64> {
        self.running_turns.get(turn_id).map(|t| t.started_at)
    }

    pub fn started_task(&mut self, turn_id: &str) {
        if self.running_turns.has(turn_id) {
            self.task_start_turns.insert(turn_id.to_string());
        }
    }

    pub fn earliest_running_turn_started_at(&self) -> Option<i64> {
        self.running_turns.iter().map(|(_, t)| t.started_at).min()
    }

    pub fn last_event_at(&self, agent_id: &str) -> Option<i64> {
        self.last_event_at.get(agent_id).copied()
    }

    pub fn track_item(&mut self, item_id: &str, turn_id: &str) {
        self.item_turns.set(item_id, turn_id.to_string());
    }

    /// `continuesAfterProviderExit(agentId, turnId, deliveryIds)`.
    pub fn continues_after_provider_exit(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, turn_id: &str, delivery_ids: &[String]) -> Res<bool> {
        let mut contexts = Vec::new();
        for id in delivery_ids {
            let found = call(ports, "mailbox.getDelivery", &[json!(id)])?;
            if !found.is_null() {
                contexts.push(found);
            }
        }
        Ok(contexts.len() == delivery_ids.len() && self.plan_continues(ports, agent_id, None, turn_id, &contexts, None)? == "allowed")
    }

    pub fn mark_failed_turn(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, turn_id: &str) -> Res<()> {
        self.failed_turns.set(agent_id, turn_id.to_string());
        call(ports, "hooks.emitRuntimeSnapshot", &[])?;
        Ok(())
    }

    pub fn acknowledge_failed_turn(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, turn_id: &str) -> Res<()> {
        if self.failed_turns.get(agent_id).map(String::as_str) != Some(turn_id) {
            return Ok(());
        }
        self.failed_turns.delete(agent_id);
        call(ports, "hooks.emitRuntimeSnapshot", &[])?;
        Ok(())
    }

    pub fn has_ended(&self, turn_id: &str) -> bool {
        self.ended_turns.iter().any(|t| t == turn_id)
    }

    pub fn forget_ended(&mut self, turn_id: &str) {
        self.ended_turns.retain(|t| t != turn_id);
    }

    pub fn is_completing(&self, turn_id: &str) -> bool {
        self.completing_turns.contains(turn_id)
    }

    /// `#markEnded`: a `Set` add, so a known turn keeps its place.
    pub(crate) fn mark_ended(&mut self, turn_id: &str) {
        if !self.ended_turns.iter().any(|t| t == turn_id) {
            self.ended_turns.push(turn_id.to_string());
        }
        if self.ended_turns.len() > ENDED_TURN_LIMIT {
            self.ended_turns.remove(0);
        }
    }

    pub(crate) fn note_self_started_origins(&mut self, turn_id: &str, origins: &[String]) {
        self.self_started_origins.delete(turn_id);
        if origins.is_empty() {
            return;
        }
        self.self_started_origins.set(turn_id, origins.to_vec());
        while self.self_started_origins.iter().count() > SELF_STARTED_ORIGIN_LIMIT {
            let oldest = self.self_started_origins.iter().next().map(|(k, _)| k.to_string());
            match oldest {
                Some(k) => self.self_started_origins.delete(&k),
                None => break,
            }
        }
    }

    /// `runsAgainAfterEmptyAnswer(deliveryId)`.
    pub fn runs_again_after_empty_answer(&self, delivery_id: &str) -> bool {
        self.empty_answer_retries.contains(delivery_id)
    }

    /// `dispose()`: drops all turn state. Armed timers are cleared through `timers.clear`.
    pub fn dispose(&mut self, ports: &mut dyn TurnPorts) -> Res<()> {
        call(ports, "fileHistory.clear", &[])?;
        let quiet: Vec<Value> = self.quiet_end_timers.iter().map(|(_, h)| h.clone()).collect();
        let deadlines: Vec<Value> = self.compaction_deadlines.iter().map(|(_, h)| h.clone()).collect();
        for handle in quiet.iter().chain(deadlines.iter()) {
            call(ports, "timers.clear", std::slice::from_ref(handle))?;
        }
        let home = self.home.clone();
        let redactor = std::mem::replace(&mut self.redactor, Redactor::new());
        let (check, detail) = (self.has_check_finish, self.has_step_detail);
        let background = std::mem::take(&mut self.background_processes);
        let subagents = std::mem::take(&mut self.subagent_turns);
        let resumed = std::mem::take(&mut self.resumed_subagents);
        let timings = std::mem::take(&mut self.turn_timings);
        let starts = std::mem::take(&mut self.delivery_starts);
        let tokens = self.start_tokens;
        let completing = std::mem::take(&mut self.completing_turns);
        let archivable = std::mem::take(&mut self.archivable_routine_sessions);
        let pending = std::mem::take(&mut self.pending_checks);
        *self = TurnLifecycle::new(&home, check, detail);
        self.pending_checks = pending;
        self.redactor = redactor;
        self.background_processes = background;
        self.subagent_turns = subagents;
        self.resumed_subagents = resumed;
        self.turn_timings = timings;
        self.delivery_starts = starts;
        self.start_tokens = tokens;
        self.completing_turns = completing;
        self.archivable_routine_sessions = archivable;
        Ok(())
    }

    // ------------------------------------------------------------------ small readers of conversation and tasks

    pub(crate) fn public_thread_id(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, thread_id: &str) -> Res<String> {
        Ok(call(ports, "conversation.publicThreadId", &[json!(agent_id), json!(thread_id)])?.as_str().unwrap_or(thread_id).to_string())
    }

    /// `#taskForThread`.
    pub(crate) fn task_for_thread(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, external: &str) -> Res<Option<String>> {
        let thread = self.public_thread_id(ports, agent_id, external)?;
        if call_bool(ports, "conversation.isTaskThread", &[json!(thread)])? {
            Ok(call(ports, "hooks.taskForThread", &[json!(thread)])?.as_str().map(str::to_string))
        } else {
            Ok(None)
        }
    }

    /// `#laneForThread`.
    pub(crate) fn lane_for_thread(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, external: &str) -> Res<Option<String>> {
        if let Some(task) = self.task_for_thread(ports, agent_id, external)? {
            return Ok(Some(task));
        }
        let thread = self.public_thread_id(ports, agent_id, external)?;
        if let Some(channel) = call(ports, "conversation.channelForThread", &[json!(thread)])?.as_str() {
            return Ok(Some(channel_lane(channel)));
        }
        Ok(call_bool(ports, "hooks.inMessagingLane", &[json!(agent_id), json!(thread)])?.then(|| MESSAGING_LANE.to_string()))
    }

    /// `#taskRunsInProvider(agentId, taskId)`: the callback that the mailbox gets with `useTaskRunsInProvider`.
    pub fn task_runs_in_provider(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, task_id: &str) -> Res<bool> {
        if !call_bool(ports, "hooks.taskOpen", &[json!(task_id)])? {
            return Ok(false);
        }
        if call_bool(ports, "hooks.taskReporting", &[json!(task_id)])? {
            return Ok(true);
        }
        let mut threads: Vec<String> = self.waiting_threads.iter().filter(|(_, w)| w.agent_id == agent_id).map(|(t, _)| t.to_string()).collect();
        threads.extend(self.running_turns.iter().filter(|(_, t)| t.agent_id == agent_id).map(|(_, t)| t.thread_id.clone()));
        for thread in threads {
            if self.task_for_thread(ports, agent_id, &thread)?.as_deref() == Some(task_id) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// `#noteEvent`.
    pub(crate) fn note_event(&mut self, ports: &mut dyn TurnPorts, params: &Value) -> Res<(Option<String>, Option<String>)> {
        let thread_id = some_text(gs(params, "threadId")).map(str::to_string);
        let agent_id = match &thread_id {
            Some(t) => call(ports, "conversation.agentForThread", &[json!(t)])?.as_str().filter(|a| !a.is_empty()).map(str::to_string),
            None => None,
        };
        if let Some(agent) = &agent_id {
            self.last_event_at.set(agent, self.now);
        }
        let turn = gs(params, "turnId").unwrap_or("").to_string();
        let now = self.now;
        if let Some(running) = self.running_turns.get_mut(&turn) {
            running.last_event_at = now;
        }
        Ok((thread_id, agent_id))
    }

    /// `#markProduced(turnId, acted, streamed = acted, reaction = false)`.
    pub(crate) fn mark_produced(&mut self, turn_id: &str, acted: bool, streamed: bool, reaction: bool) {
        let now = self.now;
        let Some(running) = self.running_turns.get_mut(turn_id) else { return };
        running.produced = true;
        if acted {
            running.acted = true;
        }
        if acted && !reaction {
            running.worked_besides_reaction = true;
        }
        if streamed && running.first_output_at.is_none() {
            running.first_output_at = Some(now);
        }
    }

    pub(crate) fn emit_conversation(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, thread_id: &str, snapshot: &Value, event_type: Option<&str>, detail: Option<Value>) -> Res<()> {
        ports.put_snapshot(agent_id, thread_id, snapshot);
        call(ports, "conversation.emitConversation", &[snapshot.clone(), event_type.map_or(Value::Null, |t| json!(t)), detail.unwrap_or(Value::Null)])?;
        Ok(())
    }

    pub(crate) fn ensure_snapshot(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, thread_id: &str) -> Res<Value> {
        call(ports, "conversation.ensureSnapshot", &[json!(agent_id), json!(thread_id)])
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn emit_turn_progress(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, thread_id: &str, turn_id: &str, text: &str, activity: Option<&str>, error: Option<&str>) -> Res<()> {
        let running = self.running_turns.get(turn_id).is_some_and(|t| !t.open_tools.is_empty());
        let mut event = Map::new();
        event.insert("type".into(), json!("turn-progress"));
        event.insert("agentId".into(), json!(agent_id));
        event.insert("threadId".into(), json!(thread_id));
        event.insert("turnId".into(), json!(turn_id));
        event.insert("detail".into(), json!(text));
        if running {
            event.insert("running".into(), json!(true));
        }
        if let Some(a) = activity {
            event.insert("activity".into(), json!(a));
        }
        if let Some(e) = some_text(error) {
            event.insert("error".into(), json!(e));
        }
        call(ports, "hooks.emit", &[Value::Object(event)])?;
        Ok(())
    }

    // ------------------------------------------------------------------ timers

    /// `setTimeout(callback, ms)`: the handle answered by `timers.set` names the timer for [`TurnLifecycle::fire_timer`].
    pub(crate) fn set_timer(&mut self, ports: &mut dyn TurnPorts, ms: i64, kind: TimerKind) -> Res<Value> {
        let handle = call(ports, "timers.set", &[json!(ms)])?;
        self.timers.insert(timer_key(&handle), kind);
        Ok(handle)
    }

    pub(crate) fn clear_timer(&mut self, ports: &mut dyn TurnPorts, handle: &Value) -> Res<()> {
        self.timers.remove(&timer_key(handle));
        call(ports, "timers.clear", std::slice::from_ref(handle))?;
        Ok(())
    }

    /// A timer of the loop is due. `now` is `Date.now()`. An unknown or cleared handle does nothing.
    pub fn fire_timer(&mut self, ports: &mut dyn TurnPorts, handle: &Value, now: i64) -> Res<()> {
        self.now = now;
        let Some(kind) = self.timers.remove(&timer_key(handle)) else { return Ok(()) };
        match kind {
            TimerKind::QuietEnd { agent_id, turn_id, called_at, quiet_for, repeated } => self.quiet_end_check(ports, &agent_id, &turn_id, called_at, quiet_for, repeated),
            TimerKind::CompactionDeadline { agent_id, thread_id, turn_id, client, run_ms } => self.compaction_deadline_due(ports, &agent_id, &thread_id, &turn_id, &client, run_ms),
        }
    }

    // ------------------------------------------------------------------ streaming deltas

    /// `handleStreamingDelta`.
    pub fn handle_streaming_delta(&mut self, ports: &mut dyn TurnPorts, notification: &Notification, now: i64) -> Res<()> {
        self.now = now;
        let params = &notification.params;
        let (thread_id, agent_id) = self.note_event(ports, params)?;
        let (Some(thread_id), Some(agent_id)) = (thread_id, agent_id) else { return Ok(()) };
        let turn_id = some_text(gs(params, "turnId"));
        let item_id = some_text(gs(params, "itemId"));
        let delta = if notification.method == "item/reasoning/summaryPartAdded" { Some("\n\n") } else { gs(params, "delta") };
        let (Some(turn_id), Some(item_id), Some(delta)) = (turn_id, item_id, delta) else { return Ok(()) };
        if call_bool(ports, "compaction.isCompactionTurn", &[json!(thread_id), json!(turn_id)])? {
            return Ok(());
        }
        self.capacity_notices.remove(turn_id);
        self.retry_notices.remove(turn_id);
        self.item_turns.set(item_id, turn_id.to_string());
        let public = self.public_thread_id(ports, &agent_id, &thread_id)?;
        let now_iso = iso(self.now);
        let reasoning = notification.method.starts_with("item/reasoning/");
        let new_part = notification.method == "item/reasoning/summaryPartAdded";
        let observe = |this: &mut Self, commentary: bool| {
            let trimmed_empty = js_trim(delta).is_empty();
            this.mark_produced(turn_id, notification.method == "item/agentMessage/delta" && !trimmed_empty && !commentary, !trimmed_empty, false);
            let kind = if reasoning || commentary { "reasoning" } else { "message" };
            this.traces.observe(turn_id, item_id, kind, &TraceEvent { completed: false, ..TraceEvent::default() }, &now_iso, &this.redactor);
        };
        let buffer = |ports: &mut dyn TurnPorts, created_at: Value| {
            call(
                ports,
                "deltas.buffer",
                &[json!({ "agentId": agent_id, "externalThreadId": thread_id, "publicThreadId": public, "turnId": turn_id, "messageId": item_id, "text": delta, "createdAt": created_at })],
            )
        };
        if let Some(message) = ports.append_text(&agent_id, &public, &TextPiece { message_id: item_id, text: delta, reasoning, new_part }) {
            observe(self, message.commentary);
            buffer(ports, message.created_at)?;
            return Ok(());
        }
        let mut snapshot = self.ensure_snapshot(ports, &agent_id, &public)?;
        let at = match util::find_message(&snapshot, item_id) {
            Some(at) => at,
            None => {
                messages_mut(&mut snapshot).push(new_assistant_message(item_id, turn_id, &now_iso));
                messages(&snapshot).len() - 1
            }
        };
        let commentary = gs(&messages(&snapshot)[at], "itemType") == Some("commentary");
        observe(self, commentary);
        if reasoning {
            if !commentary {
                set(&mut messages_mut(&mut snapshot)[at], "itemType", json!("commentary"));
                self.emit_conversation(ports, &agent_id, &public, &snapshot, None, None)?;
            }
            if new_part && util::text_of(&messages(&snapshot)[at]).is_empty() {
                ports.put_snapshot(&agent_id, &public, &snapshot);
                return Ok(());
            }
        }
        let created_at = messages(&snapshot)[at].get("createdAt").cloned().unwrap_or(Value::Null);
        {
            let message = &mut messages_mut(&mut snapshot)[at];
            let text = format!("{}{}", util::text_of(message), delta);
            set(message, "text", json!(text));
            set(message, "status", json!("streaming"));
        }
        ports.put_snapshot(&agent_id, &public, &snapshot);
        buffer(ports, created_at)?;
        Ok(())
    }
}

// ---------------------------------------------------------------------- port call helpers

pub(crate) fn call(ports: &mut dyn TurnPorts, name: &str, args: &[Value]) -> Res<Value> {
    Ok(ports.call(name, args)?)
}

pub(crate) fn call_bool(ports: &mut dyn TurnPorts, name: &str, args: &[Value]) -> Res<bool> {
    Ok(call(ports, name, args)?.as_bool().unwrap_or(false))
}

/// A string answer of a port, or `None` for `null`.
pub(crate) fn call_str(ports: &mut dyn TurnPorts, name: &str, args: &[Value]) -> Res<Option<String>> {
    Ok(call(ports, name, args)?.as_str().map(str::to_string))
}

pub(crate) fn strings_of(values: &[Value]) -> Vec<String> {
    values.iter().filter_map(Value::as_str).map(str::to_string).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A host that adds streamed text to its live chat itself.
    struct Host {
        chat: Value,
        copies: usize,
        buffered: Vec<Value>,
    }

    impl TurnPorts for Host {
        fn call(&mut self, name: &str, args: &[Value]) -> PortResult {
            Ok(match name {
                "conversation.agentForThread" => json!("agent"),
                "conversation.publicThreadId" => json!("thread"),
                "conversation.ensureSnapshot" => {
                    self.copies += 1;
                    self.chat.clone()
                }
                "deltas.buffer" => {
                    self.buffered.push(args[0].clone());
                    Value::Null
                }
                _ => Value::Null,
            })
        }

        fn put_snapshot(&mut self, _agent_id: &str, _thread_id: &str, snapshot: &Value) {
            self.copies += 1;
            self.chat = snapshot.clone();
        }

        fn append_text(&mut self, _agent_id: &str, _thread_id: &str, piece: &TextPiece<'_>) -> Option<StreamedMessage> {
            append_text(&mut self.chat, piece)
        }
    }

    #[test]
    fn only_the_first_piece_of_a_message_copies_the_chat() {
        let chat = json!({ "agentId": "agent", "threadId": "thread", "activeTurnId": "turn", "messages": [] });
        let mut host = Host { chat, copies: 0, buffered: Vec::new() };
        let mut lifecycle = TurnLifecycle::new("/home", false, false);
        let mut piece = |method: &str, item: &str, delta: &str| {
            host.copies = 0;
            let params = json!({ "threadId": "provider-thread", "turnId": "turn", "itemId": item, "delta": delta });
            lifecycle.handle_streaming_delta(&mut host, &Notification { method: method.to_string(), params }, 1).unwrap();
            let message = host.chat["messages"].as_array().unwrap().iter().find(|m| m["id"] == item).cloned().unwrap();
            let buffered = host.buffered.last().cloned().unwrap_or(Value::Null);
            assert_eq!(buffered["createdAt"], message["createdAt"]);
            assert_eq!(message["status"], "streaming");
            (host.copies > 0, message["itemType"].clone(), message["text"].as_str().unwrap().to_string(), buffered["text"].clone())
        };
        let (answer, text) = ("item/agentMessage/delta", json!("agentMessage"));
        assert_eq!(piece(answer, "answer", "one"), (true, text.clone(), "one".into(), json!("one")));
        assert_eq!(piece(answer, "answer", " two"), (false, text, "one two".into(), json!(" two")));
        let (thought, part) = ("item/reasoning/summaryTextDelta", "item/reasoning/summaryPartAdded");
        assert_eq!(piece(thought, "thought", "first"), (true, json!("commentary"), "first".into(), json!("first")));
        assert_eq!(piece(part, "thought", ""), (false, json!("commentary"), "first\n\n".into(), json!("\n\n")));
        assert_eq!(piece(thought, "thought", "second"), (false, json!("commentary"), "first\n\nsecond".into(), json!("second")));
    }

    #[test]
    fn a_piece_that_does_more_than_add_text_is_left_to_the_loop() {
        let answer = json!({ "id": "answer", "text": "one", "createdAt": "t", "status": "completed" });
        let empty = json!({ "id": "empty", "itemType": "commentary", "text": "", "createdAt": "t", "status": "streaming" });
        let before = json!({ "messages": [answer, empty] });
        let mut chat = before.clone();
        let piece = TextPiece { message_id: "answer", text: "x", reasoning: false, new_part: false };
        assert_eq!(append_text(&mut chat, &TextPiece { message_id: "unknown", ..piece }), None);
        assert_eq!(append_text(&mut chat, &TextPiece { reasoning: true, ..piece }), None);
        assert_eq!(append_text(&mut chat, &TextPiece { message_id: "empty", reasoning: true, new_part: true, ..piece }), None);
        assert_eq!(chat, before);
    }
}
