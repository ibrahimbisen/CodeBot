//! The context compaction runner: a tokio service that is the Rust equivalent of `src/backend/agent/context-compaction.ts`
//! (`ContextCompaction`). The decisions are `ContextBudget` (already ported); this file owns what the TS class kept next to
//! it: the UI display, the deadline and grace timers (`#armDeadline`, `#stop`), the refusal holds, the usage-change delay,
//! the cache-expiry timer, the holds that name a provider client, and the provider requests (`thread/compact/start`,
//! `turn/interrupt`) through the [`ProviderRequest`] trait.
//!
//! How it differs from the TS class (behavior is the same, replayed from `tests/fixtures/compaction.json`):
//! - All state sits behind one `std::sync::Mutex` that is never held across an `await` and never held while a host hook runs.
//!   Each operation changes the state, collects the hook calls (`Fx`) and runs them after it unlocks, in the order TS makes
//!   them. A hook may call the runner again.
//! - `Effect.runFork` becomes a task of the runner's `JoinSet` (the stop request); `Effect.onInterrupt` of `request` becomes a
//!   drop guard: dropping or aborting the `request` future runs the same clean up.
//! - Timers are entries of a [`TimerQueue`] on the injected [`Clock`]. [`CompactionRunner::run`] is the pump (a service for the
//!   `Supervisor`). Tests drive the timers by hand with [`CompactionRunner::fire_one_due`].
//! - Host hooks that are read while the state is locked (`is_stopping`, `new_compaction_id`, `cache_expiry_enabled`,
//!   `rotates_session`, `working_directory`) must be quick and must not call the runner.
//! - Known differences: `heldThreads` order is not insertion order (the budget keeps a hash map; callers use it as a set), and
//!   when two timers of different kinds are due at the same millisecond the cache-expiry timer fires after the others.
use crate::agent_client::{ClientError, ContextCompaction as Mode};
use crate::cache_expiry::{CacheExpiryCompaction, CacheExpiryPorts};
use crate::context_budget::{
    CONTEXT_COMPACTION_RETRY_FACTOR, CONTEXT_COMPACTION_RUN_FACTOR, CONTEXT_COMPACTION_TIMEOUT_MS,
    ClientCaps, CompactionMode, CompactionStatus, ContextBudget, DeadlineAction, Phase,
    TokenComparison, USAGE_CHANGE_DELAY_MS, UsageDisplay, compacts_in_session, compacts_on_request,
};
use crate::provider_request::{
    BoxFuture, ClientId, ProviderDirectory, ProviderRequest, client_error_text,
};
use crate::service_clock::{
    Clock, OrderedMap, PumpOwner, TimerId, TimerQueue, run_pump, timer_delay_ms,
};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::Notify;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

/// `sourceText("error.backend.contextCompactionIneffective", { percent })`.
pub const TEXT_INEFFECTIVE: &str = "Compaction does not make this chat smaller: after two compactions it still uses {percent}% of the model's context window, so CodeBot stops compacting it. Tools and instructions use most of the window. Turn off the MCP servers or computer use that this agent does not need, or select a model with a larger window. Then start a new chat.";
/// `sourceText("error.backend.contextCompactionStopped")`.
pub const TEXT_STOPPED: &str = "Two compactions of this chat failed in a row, so CodeBot stops compacting it automatically. Each try sends the whole chat to the model and uses your plan limit. Select Compact now to try again, or start a new chat.";
/// `sourceText("error.backend.contextCompactionRetrying")`.
pub const TEXT_RETRYING: &str = "The provider could not compact this chat and tries again. New messages in this chat wait until the compaction ends. If it does not end soon, CodeBot stops it and sends your messages.";
/// `sourceText("error.backend.contextCompactionFailed")`.
pub const TEXT_FAILED: &str =
    "Compacting this chat failed. The chat did not change. Messages that wait go to the agent now.";
/// `sourceText("error.backend.contextCompactionTimedOut")`.
pub const TEXT_TIMED_OUT: &str = "Compacting this chat timed out, so CodeBot stopped it. The chat did not change. Messages that wait go to the agent now.";

/// `FailureContext` of the TS `emitError` call: only the members the compaction code sets.
#[derive(Debug, Clone, PartialEq)]
pub struct FailureContext {
    pub provider: Option<String>,
    pub turn_id: Option<String>,
    /// `"warning"` or `"error"`.
    pub severity: Option<String>,
}

/// One `emitError(code, error, agentId, context)` call. `text` is the English source text of the error (or the message of
/// the cause of a provider failure); the host translates by `code`.
#[derive(Debug, Clone, PartialEq)]
pub struct CompactionNotice {
    pub code: String,
    pub text: String,
    pub agent_id: Option<String>,
    pub context: Option<FailureContext>,
}

/// What the runner needs from the app (`ContextCompactionOptions` of TS minus `store`, `providers` and `budget`).
/// Hooks run after the runner's state lock is released, except the ones listed in the module doc.
pub trait CompactionHost: Send + Sync {
    /// `emitError`.
    fn emit_error(&self, notice: CompactionNotice);
    /// `scheduleDrain(agentId)`.
    fn schedule_drain(&self, agent_id: &str);
    /// `changed()`: the display for the UI changed; read it with [`CompactionRunner::context_state`].
    fn changed(&self) {}
    /// `compacted(threadId)`.
    fn compacted(&self, _thread_id: &str) {}
    /// `compactBeforeCacheExpiry(agentId, threadId)`.
    fn compact_before_cache_expiry(&self, _agent_id: &str, _thread_id: &str) {}
    /// `cacheExpiryEnabled()`.
    fn cache_expiry_enabled(&self) -> bool {
        true
    }
    /// `isStopping()`.
    fn is_stopping(&self) -> bool;
    /// `rotatesSession(agentId, threadId)`.
    fn rotates_session(&self, agent_id: &str, thread_id: &str) -> bool;
    /// `agentWorkingDirectory(agent)`.
    fn working_directory(&self, agent_id: &str) -> Option<String>;
    /// `randomUUID()` for a new compaction display id.
    fn new_compaction_id(&self) -> String;
    /// `loadSession(agentId, client, threadId)`: `Err` is the cause text of a `ThreadOperationFailed`.
    fn load_session<'a>(
        &'a self,
        agent_id: &'a str,
        client: &'a dyn ProviderRequest,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<bool, String>>;
    /// `rotateSession(agentId, client, threadId)`: the new thread id, or `None` when nothing rotated.
    fn rotate_session<'a>(
        &'a self,
        agent_id: &'a str,
        client: &'a dyn ProviderRequest,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, String>>;
}

#[derive(Debug, Clone, Default)]
pub struct CompactionOptions {
    /// `timeoutMs` (default 120 s). The run timeout is 10 times and the retry timeout 5 times this; the grace is a quarter.
    pub timeout_ms: Option<f64>,
    /// `cacheExpiryDelayMs` (test hook of the cache-expiry timer).
    pub cache_expiry_delay_ms: Option<f64>,
    pub usage_change_delay_ms: Option<f64>,
}

/// `AgentContextState["usage"]`.
#[derive(Debug, Clone, PartialEq)]
pub struct UsageShown {
    pub used_tokens: f64,
    pub window_tokens: f64,
    pub native_managed: bool,
    pub auto_compact_at: Option<f64>,
    pub estimated: bool,
    pub categories: Option<Value>,
}

/// `AgentContextState["compaction"]`.
#[derive(Debug, Clone, PartialEq)]
pub struct CompactionShown {
    pub id: String,
    pub started_at: f64,
    pub status: CompactionStatus,
    pub before_tokens: Option<f64>,
    pub after_tokens: Option<f64>,
    pub expected_ms: Option<f64>,
    pub reason: Option<String>,
}

/// One `AgentContextState` (what the UI shows for a thread).
#[derive(Debug, Clone, PartialEq)]
pub struct ContextState {
    pub agent_id: String,
    pub thread_id: String,
    pub usage: Option<UsageShown>,
    pub compaction: Option<CompactionShown>,
}

fn num(v: f64) -> Value {
    if v.is_finite() && v.fract() == 0.0 && v.abs() < 9_007_199_254_740_992.0 {
        json!(v as i64)
    } else {
        json!(v)
    }
}

fn status_text(status: CompactionStatus) -> &'static str {
    match status {
        CompactionStatus::Running => "running",
        CompactionStatus::Completed => "completed",
        CompactionStatus::Failed => "failed",
    }
}

impl UsageShown {
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("usedTokens".into(), num(self.used_tokens));
        m.insert("windowTokens".into(), num(self.window_tokens));
        m.insert(
            "autoCompactAt".into(),
            self.auto_compact_at.map_or(Value::Null, num),
        );
        m.insert("nativeManaged".into(), json!(self.native_managed));
        m.insert("estimated".into(), json!(self.estimated));
        if let Some(categories) = &self.categories {
            m.insert("categories".into(), categories.clone());
        }
        Value::Object(m)
    }
}

impl CompactionShown {
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("id".into(), json!(self.id));
        m.insert("startedAt".into(), num(self.started_at));
        m.insert("status".into(), json!(status_text(self.status)));
        if let Some(v) = self.before_tokens {
            m.insert("beforeTokens".into(), num(v));
        }
        if let Some(v) = self.after_tokens {
            m.insert("afterTokens".into(), num(v));
        }
        if let Some(v) = self.expected_ms {
            m.insert("expectedMs".into(), num(v));
        }
        if let Some(v) = &self.reason {
            m.insert("reason".into(), json!(v));
        }
        Value::Object(m)
    }
}

impl ContextState {
    /// The `AgentContextState` JSON.
    pub fn to_json(&self) -> Value {
        json!({
            "agentId": self.agent_id,
            "threadId": self.thread_id,
            "usage": self.usage.as_ref().map_or(Value::Null, UsageShown::to_json),
            "compaction": self.compaction.as_ref().map_or(Value::Null, CompactionShown::to_json),
        })
    }
}

#[derive(Debug, Clone, Default)]
struct Shown {
    usage: Option<UsageShown>,
    compaction: Option<CompactionShown>,
}

fn mode_of(client: &dyn ProviderRequest) -> CompactionMode {
    match client.context_compaction() {
        Some(Mode::Events) => CompactionMode::Events,
        Some(Mode::Request) => CompactionMode::Request,
        Some(Mode::Native) => CompactionMode::Native,
        Some(Mode::Handoff) => CompactionMode::Handoff,
        Some(Mode::Unsupported) | None => CompactionMode::None,
    }
}

fn caps_of(client: &dyn ProviderRequest) -> ClientCaps {
    ClientCaps {
        mode: mode_of(client),
        compacts_on_demand: client.compacts_on_demand(),
    }
}

/// `compactsWhenAsked(client)` of a reserved compaction: a provider that compacts on demand is reserved only for a
/// person ([`CompactionRunner::reserve_manual`]) or for the prompt cache.
fn compacts_when_asked(caps: ClientCaps) -> bool {
    compacts_on_request(caps.mode) || caps.compacts_on_demand
}

/// `decodeRecordResponse`: the answer must be a JSON object.
fn record_response(answer: Result<Value, ClientError>) -> Result<(), String> {
    match answer {
        Ok(value) if value.is_object() => Ok(()),
        Ok(_) => Err("The provider answer is not a record.".to_string()),
        Err(error) => Err(client_error_text(&error)),
    }
}

fn finite(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64).filter(|v| v.is_finite())
}

struct Hold {
    seq: u64,
    agent_id: String,
    client: Option<Arc<dyn ProviderRequest>>,
    turn_id: Option<String>,
}

struct Refusal {
    agent_id: String,
    client: ClientId,
    timer: TimerId,
}

enum TimerKind {
    Deadline {
        agent_id: String,
        thread_id: String,
        client: Arc<dyn ProviderRequest>,
    },
    Grace {
        agent_id: String,
        thread_id: String,
    },
    Refusal {
        thread_id: String,
    },
    UsageChange,
}

/// A host hook call collected while the state was locked.
enum Fx {
    Emit(CompactionNotice),
    Drain(String),
    Changed,
    Compacted(String),
    CacheStart(String, String),
    /// The `turn/interrupt` request of `#stop` (a forked fiber in TS).
    Interrupt {
        agent_id: String,
        thread_id: String,
        client: Arc<dyn ProviderRequest>,
        turn_id: String,
        generation: u64,
    },
}

struct Config {
    run_timeout_ms: f64,
    retry_timeout_ms: f64,
    grace_ms: f64,
    timeout_ms: f64,
    usage_change_delay_ms: f64,
}

struct State {
    now: f64,
    host: Arc<dyn CompactionHost>,
    config: Arc<Config>,
    fx: Vec<Fx>,
    budget: ContextBudget,
    holds: OrderedMap<Hold>,
    hold_seq: u64,
    refusals: OrderedMap<Refusal>,
    display: HashMap<String, Shown>,
    awaiting_post: HashSet<String>,
    usage_while_compacting: HashMap<String, UsageShown>,
    durations: HashMap<String, f64>,
    retried_threads: HashSet<String>,
    reasons: HashMap<String, String>,
    deadlines: HashMap<String, f64>,
    thread_timers: HashMap<String, TimerId>,
    timers: TimerQueue<TimerKind>,
    usage_timer: Option<TimerId>,
    cache: CacheExpiryCompaction,
}

struct CachePorts<'a> {
    display: &'a HashMap<String, Shown>,
    host: &'a dyn CompactionHost,
    starts: Vec<(String, String)>,
}

impl CacheExpiryPorts for CachePorts<'_> {
    fn used_tokens(&mut self, thread_id: &str) -> Option<f64> {
        self.display
            .get(thread_id)
            .and_then(|d| d.usage.as_ref())
            .map(|u| u.used_tokens)
    }
    fn start(&mut self, agent_id: &str, thread_id: &str) {
        self.starts
            .push((agent_id.to_string(), thread_id.to_string()));
    }
    fn enabled(&mut self) -> bool {
        self.host.cache_expiry_enabled()
    }
}

impl State {
    fn new(
        host: Arc<dyn CompactionHost>,
        config: Arc<Config>,
        options: &CompactionOptions,
    ) -> Self {
        State {
            now: 0.0,
            host,
            config,
            fx: Vec::new(),
            budget: ContextBudget::new(),
            holds: OrderedMap::default(),
            hold_seq: 0,
            refusals: OrderedMap::default(),
            display: HashMap::new(),
            awaiting_post: HashSet::new(),
            usage_while_compacting: HashMap::new(),
            durations: HashMap::new(),
            retried_threads: HashSet::new(),
            reasons: HashMap::new(),
            deadlines: HashMap::new(),
            thread_timers: HashMap::new(),
            timers: TimerQueue::default(),
            usage_timer: None,
            cache: CacheExpiryCompaction::new(options.cache_expiry_delay_ms),
        }
    }

    fn generation(&self, thread_id: &str) -> u64 {
        self.budget.budget(thread_id).map_or(0, |b| b.generation)
    }

    fn emit(
        &mut self,
        code: &str,
        text: String,
        agent_id: Option<&str>,
        context: Option<FailureContext>,
    ) {
        self.fx.push(Fx::Emit(CompactionNotice {
            code: code.to_string(),
            text,
            agent_id: agent_id.map(str::to_string),
            context,
        }));
    }

    /// `#budgeted`: run a budget call and emit the error codes it reports, in order.
    fn budgeted<R>(
        &mut self,
        agent_id: Option<&str>,
        thread_id: &str,
        change: impl FnOnce(&mut ContextBudget) -> R,
    ) -> R {
        let result = change(&mut self.budget);
        for code in self.budget.take_errors() {
            self.emit_code(&code, agent_id, thread_id);
        }
        result
    }

    fn emit_code(&mut self, code: &str, agent_id: Option<&str>, thread_id: &str) {
        let text = match code {
            "context_compaction_ineffective" => TEXT_INEFFECTIVE.replace(
                "{percent}",
                &self.budget.used_percent(thread_id).unwrap_or(0).to_string(),
            ),
            "context_compaction_stopped" => TEXT_STOPPED.to_string(),
            "context_compaction_failed" => TEXT_FAILED.to_string(),
            "context_compaction_timeout" => TEXT_TIMED_OUT.to_string(),
            _ => return,
        };
        self.emit(code, text, agent_id, None);
    }

    // ---- display -------------------------------------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    fn show_usage(
        &mut self,
        thread_id: &str,
        used: f64,
        window: f64,
        native_managed: bool,
        auto_compact_at: Option<f64>,
        estimated: bool,
        categories: Option<Value>,
    ) -> bool {
        if !used.is_finite() || used < 0.0 || !window.is_finite() || window <= 0.0 {
            return false;
        }
        let mut shown = self.display.remove(thread_id).unwrap_or_default();
        let previous = shown.usage.take();
        let usage = UsageShown {
            used_tokens: used,
            window_tokens: window,
            native_managed,
            auto_compact_at,
            estimated,
            categories,
        };
        if shown
            .compaction
            .as_ref()
            .is_some_and(|c| c.status == CompactionStatus::Running)
        {
            self.usage_while_compacting
                .insert(thread_id.to_string(), usage.clone());
        }
        let after = shown
            .compaction
            .as_ref()
            .is_some_and(|c| c.status == CompactionStatus::Completed)
            && self.awaiting_post.remove(thread_id);
        if after && let Some(c) = shown.compaction.as_mut() {
            c.after_tokens = Some(used);
        }
        let changed = after || previous.as_ref() != Some(&usage);
        shown.usage = Some(usage);
        self.display.insert(thread_id.to_string(), shown);
        if changed {
            self.schedule_usage_change();
        }
        true
    }

    fn schedule_usage_change(&mut self) {
        if self.host.is_stopping() || self.usage_timer.is_some() {
            return;
        }
        let due = self.now + timer_delay_ms(self.config.usage_change_delay_ms);
        self.usage_timer = Some(self.timers.add(due, TimerKind::UsageChange));
    }

    /// `#emitChanged`.
    fn emit_changed(&mut self) {
        if let Some(id) = self.usage_timer.take() {
            self.timers.cancel(id);
        }
        self.fx.push(Fx::Changed);
    }

    /// `#showCompaction`: the display part of `observeCompaction`.
    fn show_compaction(
        &mut self,
        thread_id: &str,
        status: CompactionStatus,
        comparison: TokenComparison,
    ) {
        let mut shown = self.display.remove(thread_id).unwrap_or_default();
        if status == CompactionStatus::Running
            && shown
                .compaction
                .as_ref()
                .is_some_and(|c| c.status == CompactionStatus::Running)
        {
            self.display.insert(thread_id.to_string(), shown);
            return;
        }
        if status != CompactionStatus::Completed {
            self.usage_while_compacting.remove(thread_id);
        }
        let previous = if status == CompactionStatus::Running {
            shown
                .compaction
                .clone()
                .filter(|c| c.status == CompactionStatus::Running)
        } else {
            shown.compaction.clone()
        };
        // TS builds `{ id, startedAt, status, expectedMs?, reason?, ...previous }`: the previous object wins for every key it has,
        // and `expectedMs` still comes from the last duration when the previous object has none.
        let expected_ms = previous
            .as_ref()
            .and_then(|p| p.expected_ms)
            .or_else(|| self.durations.get(thread_id).copied());
        let mut compaction = match &previous {
            Some(p) => CompactionShown {
                expected_ms,
                ..p.clone()
            },
            None => CompactionShown {
                id: self.host.new_compaction_id(),
                started_at: self.now,
                status,
                before_tokens: None,
                after_tokens: None,
                expected_ms,
                reason: self.reasons.get(thread_id).cloned(),
            },
        };
        compaction.status = status;
        let before = match &previous {
            Some(p) => p.before_tokens,
            None => shown.usage.as_ref().map(|u| u.used_tokens),
        };
        if comparison == TokenComparison::None {
            compaction.before_tokens = None;
            compaction.after_tokens = None;
        } else if before.is_some() {
            compaction.before_tokens = before;
        }
        self.awaiting_post.remove(thread_id);
        if comparison == TokenComparison::Context
            && status == CompactionStatus::Completed
            && compaction.after_tokens.is_none()
        {
            self.awaiting_post.insert(thread_id.to_string());
        }
        if status == CompactionStatus::Completed
            && previous
                .as_ref()
                .is_some_and(|p| p.status == CompactionStatus::Running)
        {
            self.durations.insert(
                thread_id.to_string(),
                (self.now - compaction.started_at).max(1.0),
            );
        }
        shown.compaction = Some(compaction);
        self.display.insert(thread_id.to_string(), shown);
        self.emit_changed();
        if status == CompactionStatus::Completed {
            self.fx.push(Fx::Compacted(thread_id.to_string()));
        }
    }

    // ---- budget calls with their display part --------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    fn observe_usage(
        &mut self,
        thread_id: &str,
        used: f64,
        window: f64,
        native_managed: bool,
        auto_compact_at: Option<f64>,
        estimated: bool,
        categories: Option<Value>,
    ) {
        if self.show_usage(
            thread_id,
            used,
            window,
            native_managed,
            auto_compact_at,
            estimated,
            categories,
        ) {
            let usage = UsageDisplay {
                used_tokens: used,
                window_tokens: window,
                native_managed,
                auto_compact_at,
                estimated,
            };
            self.budgeted(None, thread_id, |b| b.observe_usage(thread_id, usage));
        }
    }

    fn observe_compaction(
        &mut self,
        thread_id: &str,
        status: CompactionStatus,
        comparison: TokenComparison,
    ) {
        self.show_compaction(thread_id, status, comparison);
        self.budgeted(None, thread_id, |b| {
            b.observe_compaction(thread_id, status, comparison)
        });
    }

    fn replay_usage_while_compacting(&mut self, thread_id: &str) {
        if let Some(u) = self.usage_while_compacting.remove(thread_id) {
            self.observe_usage(
                thread_id,
                u.used_tokens,
                u.window_tokens,
                u.native_managed,
                u.auto_compact_at,
                u.estimated,
                u.categories,
            );
        }
    }

    fn finish(&mut self, agent_id: &str, thread_id: &str, completed: bool) {
        self.budgeted(Some(agent_id), thread_id, |b| {
            b.finish(agent_id, thread_id, completed)
        });
        self.show_compaction(
            thread_id,
            if completed {
                CompactionStatus::Completed
            } else {
                CompactionStatus::Failed
            },
            TokenComparison::Context,
        );
        self.release_local(agent_id, thread_id);
        self.fx.push(Fx::Drain(agent_id.to_string()));
    }

    // ---- timers and holds ----------------------------------------------------------------------------------------

    fn clear_timer(&mut self, thread_id: &str) {
        if let Some(id) = self.thread_timers.remove(thread_id) {
            self.timers.cancel(id);
        }
        self.deadlines.remove(thread_id);
    }

    /// `#armDeadline`.
    fn arm_deadline(
        &mut self,
        agent_id: &str,
        thread_id: &str,
        client: Arc<dyn ProviderRequest>,
        ms: f64,
    ) {
        self.clear_timer(thread_id);
        let id = self.timers.add(
            self.now + timer_delay_ms(ms),
            TimerKind::Deadline {
                agent_id: agent_id.to_string(),
                thread_id: thread_id.to_string(),
                client,
            },
        );
        self.thread_timers.insert(thread_id.to_string(), id);
        self.deadlines.insert(thread_id.to_string(), self.now + ms);
    }

    /// `#deadlineExpired`.
    fn deadline_expired(
        &mut self,
        agent_id: &str,
        thread_id: &str,
        client: Arc<dyn ProviderRequest>,
    ) {
        match self.budgeted(Some(agent_id), thread_id, |b| {
            b.deadline_expired(agent_id, thread_id)
        }) {
            DeadlineAction::Stop { turn_id } => self.stop(agent_id, thread_id, client, turn_id),
            DeadlineAction::Abandon => self.abandon(agent_id, thread_id),
        }
    }

    /// `#stop`: ask the provider to interrupt the compaction turn and give it the grace time.
    fn stop(
        &mut self,
        agent_id: &str,
        thread_id: &str,
        client: Arc<dyn ProviderRequest>,
        turn_id: String,
    ) {
        let generation = self.generation(thread_id);
        if generation == 0 {
            return;
        }
        let due = self.now + timer_delay_ms(self.config.grace_ms);
        let id = self.timers.add(
            due,
            TimerKind::Grace {
                agent_id: agent_id.to_string(),
                thread_id: thread_id.to_string(),
            },
        );
        self.thread_timers.insert(thread_id.to_string(), id);
        self.fx.push(Fx::Interrupt {
            agent_id: agent_id.to_string(),
            thread_id: thread_id.to_string(),
            client,
            turn_id,
            generation,
        });
    }

    /// `#abandon`.
    fn abandon(&mut self, agent_id: &str, thread_id: &str) {
        self.show_compaction(
            thread_id,
            CompactionStatus::Failed,
            TokenComparison::Context,
        );
        self.budgeted(Some(agent_id), thread_id, |b| {
            b.abandon(agent_id, thread_id)
        });
        self.release_local(agent_id, thread_id);
        self.fx.push(Fx::Drain(agent_id.to_string()));
    }

    /// `#release`.
    fn release(&mut self, agent_id: &str, thread_id: &str) {
        self.budgeted(Some(agent_id), thread_id, |b| {
            b.release(agent_id, thread_id)
        });
        self.release_local(agent_id, thread_id);
    }

    /// `#releaseLocal`: timers, retry mark, reason, the hold that names the client.
    fn release_local(&mut self, agent_id: &str, thread_id: &str) {
        self.clear_timer(thread_id);
        self.retried_threads.remove(thread_id);
        self.reasons.remove(thread_id);
        if self
            .holds
            .get(thread_id)
            .is_some_and(|h| h.agent_id == agent_id)
        {
            self.holds.remove(thread_id);
        }
    }

    /// `#endRefusal`.
    fn end_refusal(&mut self, thread_id: &str, drain: bool) {
        if let Some(hold) = self.refusals.remove(thread_id) {
            self.timers.cancel(hold.timer);
            if drain {
                self.fx.push(Fx::Drain(hold.agent_id));
            }
        }
    }

    /// `#forgetThreadLocal`.
    fn forget_thread_local(&mut self, thread_id: &str) {
        let displayed = self.display.remove(thread_id).is_some();
        self.durations.remove(thread_id);
        self.awaiting_post.remove(thread_id);
        self.usage_while_compacting.remove(thread_id);
        self.retried_threads.remove(thread_id);
        self.cache.cancel(thread_id);
        if displayed {
            self.emit_changed();
        }
        self.clear_timer(thread_id);
    }

    /// The catch branch of `request`: the load or the compact request failed.
    fn request_failed(&mut self, agent_id: &str, thread_id: &str, hold_seq: u64, cause: String) {
        let phase = self.budget.phase(thread_id);
        if matches!(phase, Some(Phase::Running | Phase::Stopping)) {
            return;
        }
        if self.holds.get(thread_id).is_some_and(|h| h.seq != hold_seq) {
            return;
        }
        self.budgeted(Some(agent_id), thread_id, |b| b.remember_used(thread_id));
        self.emit("context_compaction_failed", cause, Some(agent_id), None);
        if phase == Some(Phase::Requested) {
            self.budgeted(Some(agent_id), thread_id, |b| b.count_failure(thread_id));
        }
        self.observe_compaction(
            thread_id,
            CompactionStatus::Failed,
            TokenComparison::Context,
        );
        self.release(agent_id, thread_id);
        self.fx.push(Fx::Drain(agent_id.to_string()));
    }

    /// `Effect.onInterrupt` of `request`.
    fn request_interrupted(&mut self, agent_id: &str, thread_id: &str) {
        self.observe_compaction(
            thread_id,
            CompactionStatus::Failed,
            TokenComparison::Context,
        );
        self.release(agent_id, thread_id);
        self.fx.push(Fx::Drain(agent_id.to_string()));
    }
}

struct Shared {
    host: Arc<dyn CompactionHost>,
    providers: Arc<dyn ProviderDirectory>,
    clock: Arc<dyn Clock>,
    config: Arc<Config>,
    state: Mutex<State>,
    wake: Notify,
    tasks: Mutex<JoinSet<()>>,
    handle: tokio::runtime::Handle,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Lock, run `change`, unlock, run the collected hook calls in order.
    fn with<R>(self: &Arc<Self>, change: impl FnOnce(&mut State) -> R) -> R {
        let (result, fx) = {
            let mut state = self.lock();
            state.now = self.clock.now_ms();
            let result = change(&mut state);
            (result, std::mem::take(&mut state.fx))
        };
        self.run(fx);
        self.wake.notify_one();
        result
    }

    fn run(self: &Arc<Self>, fx: Vec<Fx>) {
        for effect in fx {
            match effect {
                Fx::Emit(notice) => self.host.emit_error(notice),
                Fx::Drain(agent_id) => self.host.schedule_drain(&agent_id),
                Fx::Changed => self.host.changed(),
                Fx::Compacted(thread_id) => self.host.compacted(&thread_id),
                Fx::CacheStart(agent_id, thread_id) => {
                    self.host.compact_before_cache_expiry(&agent_id, &thread_id)
                }
                Fx::Interrupt {
                    agent_id,
                    thread_id,
                    client,
                    turn_id,
                    generation,
                } => {
                    let shared = self.clone();
                    self.spawn(async move {
                        let answer = client
                            .request(
                                "turn/interrupt",
                                json!({ "threadId": thread_id, "turnId": turn_id }),
                                None,
                            )
                            .await;
                        if record_response(answer).is_err() {
                            shared.with(|st| {
                                if st.generation(&thread_id) == generation
                                    && st.budget.phase(&thread_id) == Some(Phase::Stopping)
                                    && st.budget.is_compaction_turn(&thread_id, &turn_id)
                                {
                                    st.abandon(&agent_id, &thread_id);
                                }
                            });
                        }
                    });
                }
            }
        }
    }

    /// `Effect.runFork`: a task owned by the runner.
    fn spawn(&self, future: impl std::future::Future<Output = ()> + Send + 'static) {
        let mut tasks = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        while tasks.try_join_next().is_some() {}
        tasks.spawn_on(future, &self.handle);
    }

    fn earliest_due(&self) -> Option<f64> {
        let state = self.lock();
        [state.timers.next_due(), state.cache.next_due()]
            .into_iter()
            .flatten()
            .fold(None, |m, d| Some(m.map_or(d, |m: f64| m.min(d))))
    }

    /// Fire the one timer that is due first. `true` when something fired.
    fn fire_one_due(self: &Arc<Self>) -> bool {
        self.with(|st| {
            let now = st.now;
            let own = st.timers.next_due().filter(|due| *due <= now);
            let cache = st.cache.next_due().filter(|due| *due <= now);
            match (own, cache) {
                (None, None) => false,
                (Some(own_due), Some(cache_due)) if cache_due < own_due => st.fire_cache(now),
                (Some(_), _) => st.fire_own(now),
                (None, Some(_)) => st.fire_cache(now),
            }
        })
    }

    async fn rotate(
        self: &Arc<Self>,
        agent_id: &str,
        thread_id: &str,
        client: Arc<dyn ProviderRequest>,
    ) {
        let (compaction, compacted_tokens) = {
            let state = self.lock();
            (
                state
                    .display
                    .get(thread_id)
                    .and_then(|d| d.compaction.clone()),
                state.budget.budget(thread_id).map(|b| b.used_tokens),
            )
        };
        let rotated = self
            .host
            .rotate_session(agent_id, &*client, thread_id)
            .await;
        self.with(|st| {
            let next = match rotated {
                Ok(next) => next,
                Err(cause) => {
                    st.emit("context_compaction_failed", cause, Some(agent_id), None);
                    st.budgeted(Some(agent_id), thread_id, |b| b.count_failure(thread_id));
                    None
                }
            };
            if let (Some(next), Some(c)) = (&next, &compaction) {
                let shown = CompactionShown {
                    id: c.id.clone(),
                    started_at: c.started_at,
                    status: CompactionStatus::Completed,
                    before_tokens: None,
                    after_tokens: None,
                    expected_ms: c.expected_ms,
                    reason: None,
                };
                st.display.insert(
                    next.clone(),
                    Shown {
                        usage: None,
                        compaction: Some(shown),
                    },
                );
            }
            if let Some(next) = &next {
                st.budgeted(Some(agent_id), next, |b| {
                    b.rotated(thread_id, next, compacted_tokens)
                });
            }
            if st.budget.phase(thread_id).is_some() {
                st.budgeted(Some(agent_id), thread_id, |b| b.remember_used(thread_id));
                st.observe_compaction(
                    thread_id,
                    CompactionStatus::Failed,
                    TokenComparison::Context,
                );
            }
            st.release(agent_id, thread_id);
            st.emit_changed();
            st.fx.push(Fx::Drain(agent_id.to_string()));
        });
    }
}

impl State {
    fn fire_own(&mut self, now: f64) -> bool {
        let Some((_, _, kind)) = self.timers.pop_due(now) else {
            return false;
        };
        match kind {
            TimerKind::Deadline {
                agent_id,
                thread_id,
                client,
            } => self.deadline_expired(&agent_id, &thread_id, client),
            TimerKind::Grace {
                agent_id,
                thread_id,
            } => self.abandon(&agent_id, &thread_id),
            TimerKind::Refusal { thread_id } => self.end_refusal(&thread_id, true),
            TimerKind::UsageChange => {
                self.usage_timer = None;
                self.fx.push(Fx::Changed);
            }
        }
        true
    }

    fn fire_cache(&mut self, now: f64) -> bool {
        let State {
            cache,
            display,
            host,
            fx,
            ..
        } = self;
        let mut ports = CachePorts {
            display,
            host: &**host,
            starts: Vec::new(),
        };
        cache.fire_due(&mut ports, now);
        for (agent_id, thread_id) in ports.starts {
            fx.push(Fx::CacheStart(agent_id, thread_id));
        }
        true
    }
}

/// The pump's view of the shared state (it needs the `Arc` to fire timers).
struct PumpHandle(Arc<Shared>);

impl PumpOwner for PumpHandle {
    fn next_due(&self) -> Option<f64> {
        self.0.earliest_due()
    }

    fn fire_due(&self) {
        while self.0.fire_one_due() {}
    }

    fn clock(&self) -> &dyn Clock {
        &*self.0.clock
    }

    fn wake(&self) -> &Notify {
        &self.0.wake
    }
}

/// Runs the clean up of `Effect.onInterrupt` when the `request` future is dropped before it ends.
struct InterruptGuard {
    shared: Arc<Shared>,
    agent_id: String,
    thread_id: String,
    armed: bool,
}

impl Drop for InterruptGuard {
    fn drop(&mut self) {
        if self.armed {
            self.shared
                .with(|st| st.request_interrupted(&self.agent_id, &self.thread_id));
        }
    }
}

/// The compaction runner. Cheap to clone; all clones share one state.
#[derive(Clone)]
pub struct CompactionRunner(Arc<Shared>);

impl CompactionRunner {
    /// Create the runner. Call it inside a tokio runtime (it keeps the runtime handle for its tasks).
    pub fn new(
        host: Arc<dyn CompactionHost>,
        providers: Arc<dyn ProviderDirectory>,
        clock: Arc<dyn Clock>,
        options: CompactionOptions,
    ) -> Self {
        let timeout_ms = options
            .timeout_ms
            .unwrap_or(CONTEXT_COMPACTION_TIMEOUT_MS as f64);
        let config = Arc::new(Config {
            timeout_ms,
            run_timeout_ms: timeout_ms * CONTEXT_COMPACTION_RUN_FACTOR as f64,
            retry_timeout_ms: timeout_ms * CONTEXT_COMPACTION_RETRY_FACTOR as f64,
            grace_ms: (timeout_ms / 4.0).ceil(),
            usage_change_delay_ms: options.usage_change_delay_ms.unwrap_or(USAGE_CHANGE_DELAY_MS as f64),
        });
        let state = State::new(host.clone(), config.clone(), &options);
        CompactionRunner(Arc::new(Shared {
            host,
            providers,
            clock,
            config,
            state: Mutex::new(state),
            wake: Notify::new(),
            tasks: Mutex::new(JoinSet::new()),
            handle: tokio::runtime::Handle::current(),
        }))
    }

    /// The service body for `Supervisor::spawn_service`: the timer pump. When `cancel` fires the runner aborts its tasks
    /// (a running `request` runs its interrupt clean up) and returns.
    pub async fn run(&self, cancel: CancellationToken) {
        run_pump(Arc::new(PumpHandle(self.0.clone())), cancel).await;
        self.shutdown();
    }

    /// Abort the tasks of the runner. The timers stay (call [`CompactionRunner::dispose`] to clear them).
    pub fn shutdown(&self) {
        let mut tasks =
            std::mem::take(&mut *self.0.tasks.lock().unwrap_or_else(|e| e.into_inner()));
        tasks.abort_all();
        drop(tasks);
    }

    /// `runTimeoutMs`.
    pub fn run_timeout_ms(&self) -> f64 {
        self.0.config.run_timeout_ms
    }

    /// `timeoutMs`.
    pub fn timeout_ms(&self) -> f64 {
        self.0.config.timeout_ms
    }

    // ---- timers (tests drive them by hand) -------------------------------------------------------------------------

    /// Earliest due time over all timers (deadlines, grace, refusal, usage delay, cache expiry).
    pub fn next_due(&self) -> Option<f64> {
        self.0.earliest_due()
    }

    /// Fire the timer that is due first (by the injected clock). `true` when one fired.
    pub fn fire_one_due(&self) -> bool {
        self.0.fire_one_due()
    }

    /// Due times of the runner's own timers, sorted.
    pub fn timer_dues(&self) -> Vec<f64> {
        self.0.lock().timers.dues()
    }

    /// Due time of the earliest cache-expiry timer.
    pub fn cache_next_due(&self) -> Option<f64> {
        self.0.lock().cache.next_due()
    }

    // ---- synchronous reads -----------------------------------------------------------------------------------------

    pub fn requested(&self, thread_id: &str) -> bool {
        self.0.lock().budget.requested(thread_id)
    }

    pub fn may_drain(&self, agent_id: &str) -> bool {
        self.held_threads(agent_id).is_empty()
    }

    /// Threads of the agent that block draining: compactions it holds plus refusal holds. Sorted (a set in TS).
    pub fn held_threads(&self, agent_id: &str) -> Vec<String> {
        let state = self.0.lock();
        let mut held: Vec<String> = state.budget.held_threads(agent_id);
        for (thread_id, hold) in state.refusals.iter() {
            if hold.agent_id == agent_id && !held.contains(thread_id) {
                held.push(thread_id.clone());
            }
        }
        held.sort();
        held
    }

    pub fn is_compaction_turn(&self, thread_id: &str, turn_id: &str) -> bool {
        self.0.lock().budget.is_compaction_turn(thread_id, turn_id)
    }

    pub fn used_percent(&self, thread_id: &str) -> Option<i64> {
        self.0.lock().budget.used_percent(thread_id)
    }

    pub fn context_input_characters(&self, thread_id: &str) -> f64 {
        self.0.lock().budget.context_input_characters(thread_id)
    }

    /// `#display.get(externalThreadId)` as it is (no handoff change): `None` when the thread shows nothing. The host
    /// builds `snapshot()` from it, with the app's thread id in place of the external one.
    pub fn display(&self, external_thread_id: &str) -> Option<(Option<UsageShown>, Option<CompactionShown>)> {
        let state = self.0.lock();
        state.display.get(external_thread_id).map(|shown| (shown.usage.clone(), shown.compaction.clone()))
    }

    /// `#display.size === 0`.
    pub fn displays_nothing(&self) -> bool {
        self.0.lock().display.is_empty()
    }

    /// One entry of `threadSnapshot`: `thread_id` is the external session id of the agent's active session.
    pub fn context_state(&self, agent_id: &str, thread_id: &str) -> Option<ContextState> {
        let handoff = self
            .0
            .providers
            .client_for_agent(agent_id)
            .is_some_and(|c| c.context_compaction() == Some(Mode::Handoff));
        let state = self.0.lock();
        let shown = state.display.get(thread_id)?;
        let usage = shown.usage.clone().map(|u| {
            if handoff {
                UsageShown {
                    auto_compact_at: None,
                    ..u
                }
            } else {
                u
            }
        });
        Some(ContextState {
            agent_id: agent_id.to_string(),
            thread_id: thread_id.to_string(),
            usage,
            compaction: shown.compaction.clone(),
        })
    }

    // ---- budget and display calls ----------------------------------------------------------------------------------

    /// `observeUsage`.
    #[allow(clippy::too_many_arguments)]
    pub fn observe_usage(
        &self,
        thread_id: &str,
        used: f64,
        window: f64,
        native_managed: bool,
        auto_compact_at: Option<f64>,
        estimated: bool,
        categories: Option<Value>,
    ) {
        self.0.with(|st| {
            st.observe_usage(
                thread_id,
                used,
                window,
                native_managed,
                auto_compact_at,
                estimated,
                categories,
            )
        });
    }

    /// `observeCompaction`.
    pub fn observe_compaction(
        &self,
        thread_id: &str,
        status: CompactionStatus,
        comparison: TokenComparison,
    ) {
        self.0
            .with(|st| st.observe_compaction(thread_id, status, comparison));
    }

    /// `abandonCompaction`: a running compaction on display fails.
    pub fn abandon_compaction(&self, thread_id: &str) {
        self.0.with(|st| {
            if st
                .display
                .get(thread_id)
                .and_then(|d| d.compaction.as_ref())
                .is_some_and(|c| c.status == CompactionStatus::Running)
            {
                st.observe_compaction(
                    thread_id,
                    CompactionStatus::Failed,
                    TokenComparison::Context,
                );
            }
        });
    }

    /// `beginTurn`.
    pub fn begin_turn(&self, thread_id: &str) {
        self.0.with(|st| {
            st.awaiting_post.remove(thread_id);
            st.cache.cancel(thread_id);
            st.budgeted(None, thread_id, |b| b.begin_turn(thread_id));
        });
    }

    /// `threadIdle`: arm the cache-expiry timer.
    pub fn thread_idle(&self, agent_id: &str, thread_id: &str, client: &dyn ProviderRequest) {
        let caps = caps_of(client);
        self.0.with(|st| {
            if !compacts_in_session(caps) || st.budget.requested(thread_id) {
                return;
            }
            let ttl = client.prompt_cache_ttl_ms(thread_id).map(|v| v as f64);
            let now = st.now;
            let State {
                cache,
                display,
                host,
                ..
            } = st;
            let mut ports = CachePorts {
                display,
                host: &**host,
                starts: Vec::new(),
            };
            cache.idle(&mut ports, now, agent_id, thread_id, ttl);
        });
    }

    /// `requested`.
    pub fn is_requested(&self, thread_id: &str) -> bool {
        self.requested(thread_id)
    }

    /// `updateBudget(threadId, params, agentId)`: `params` is the provider's token-usage payload.
    pub fn update_budget(&self, thread_id: &str, params: &Value, agent_id: Option<&str>) {
        let usage = params.get("tokenUsage").filter(|v| v.is_object());
        let last = usage.and_then(|u| u.get("last")).filter(|v| v.is_object());
        let used = finite(last.and_then(|l| l.get("totalTokens")));
        let window = finite(usage.and_then(|u| u.get("modelContextWindow")));
        let (Some(used), Some(window)) = (used, window) else {
            return;
        };
        if used < 0.0 || window <= 0.0 {
            return;
        }
        self.0.with(|st| {
            st.budgeted(agent_id, thread_id, |b| {
                b.update_budget(thread_id, Some(used), Some(window))
            })
        });
    }

    /// `retrying`.
    pub fn retrying(&self, thread_id: &str) -> bool {
        self.0
            .with(|st| st.budgeted(None, thread_id, |b| b.retrying(thread_id)))
    }

    /// `expectInput`.
    pub fn expect_input(&self, thread_id: &str, characters: f64) {
        self.0
            .with(|st| st.budgeted(None, thread_id, |b| b.expect_input(thread_id, characters)));
    }

    /// `repeatsCompaction`.
    pub fn repeats_compaction(&self, thread_id: &str) -> bool {
        self.0
            .with(|st| st.budgeted(None, thread_id, |b| b.repeats_compaction(thread_id)))
    }

    /// The reservation of a compaction that a person asked for. It also takes a provider that manages its own
    /// compaction (`Native`, Claude), which [`CompactionRunner::reserve`] refuses without a cause.
    pub fn reserve_manual(&self, agent_id: &str, thread_id: &str) -> bool {
        self.reserve_as(agent_id, thread_id, true, None, None, true)
    }

    /// `reserve(agentId, threadId, manual, turnId, reason)`.
    pub fn reserve(
        &self,
        agent_id: &str,
        thread_id: &str,
        manual: bool,
        turn_id: Option<&str>,
        reason: Option<&str>,
    ) -> bool {
        self.reserve_as(agent_id, thread_id, manual, turn_id, reason, false)
    }

    fn reserve_as(
        &self,
        agent_id: &str,
        thread_id: &str,
        manual: bool,
        turn_id: Option<&str>,
        reason: Option<&str>,
        asked: bool,
    ) -> bool {
        let client = self.0.providers.client_for_agent(agent_id);
        let caps = client.as_deref().map(caps_of);
        self.0.with(|st| {
            let rotates = match caps {
                Some(c) if c.mode == CompactionMode::Handoff => {
                    st.host.rotates_session(agent_id, thread_id)
                }
                _ => false,
            };
            let reserved = st.budgeted(Some(agent_id), thread_id, |b| {
                b.reserve(
                    agent_id,
                    thread_id,
                    manual,
                    turn_id,
                    asked || reason.is_some(),
                    caps,
                    rotates,
                )
            });
            if !reserved {
                return false;
            }
            st.hold_seq += 1;
            let seq = st.hold_seq;
            st.holds.set(
                thread_id,
                Hold {
                    seq,
                    agent_id: agent_id.to_string(),
                    client: None,
                    turn_id: turn_id.map(str::to_string),
                },
            );
            if let Some(reason) = reason {
                st.reasons.insert(thread_id.to_string(), reason.to_string());
            }
            st.show_compaction(
                thread_id,
                CompactionStatus::Running,
                TokenComparison::Context,
            );
            true
        })
    }

    /// `dropReservation`.
    pub fn drop_reservation(&self, agent_id: &str, thread_id: &str, turn_id: &str) {
        self.0.with(|st| {
            if st
                .holds
                .get(thread_id)
                .is_some_and(|h| h.turn_id.as_deref() == Some(turn_id) && h.agent_id == agent_id)
            {
                st.abandon(agent_id, thread_id);
            }
        });
    }

    /// `claimTurn`.
    pub fn claim_turn(&self, agent_id: &str, thread_id: &str, turn_id: &str) -> bool {
        self.0.with(|st| {
            if !st.budgeted(Some(agent_id), thread_id, |b| {
                b.claim_turn(agent_id, thread_id, turn_id)
            }) {
                return false;
            }
            if let Some(client) = st.holds.get(thread_id).and_then(|h| h.client.clone()) {
                let ms = st.config.run_timeout_ms;
                st.arm_deadline(agent_id, thread_id, client, ms);
            }
            true
        })
    }

    /// `providerRetried`: `true` when the turn is the compaction turn.
    pub fn provider_retried(&self, agent_id: &str, thread_id: &str, turn_id: &str) -> bool {
        self.0.with(|st| {
            if !st.budget.is_compaction_turn(thread_id, turn_id) {
                return false;
            }
            let hold_client = st
                .holds
                .get(thread_id)
                .filter(|h| h.agent_id == agent_id)
                .and_then(|h| h.client.clone());
            let Some(client) = hold_client else {
                return true;
            };
            if st.budget.phase(thread_id) != Some(Phase::Running)
                || st.retried_threads.contains(thread_id)
            {
                return true;
            }
            st.retried_threads.insert(thread_id.to_string());
            let retry_ms = st.config.retry_timeout_ms;
            if st
                .deadlines
                .get(thread_id)
                .is_none_or(|deadline| deadline - st.now > retry_ms)
            {
                st.arm_deadline(agent_id, thread_id, client.clone(), retry_ms);
            }
            let context = FailureContext {
                provider: Some(client.provider().to_string()),
                turn_id: Some(turn_id.to_string()),
                severity: Some("warning".to_string()),
            };
            st.emit(
                "context_compaction_retrying",
                TEXT_RETRYING.to_string(),
                Some(agent_id),
                Some(context),
            );
            true
        })
    }

    /// `markCompacted`.
    pub fn mark_compacted(&self, thread_id: &str) {
        self.0
            .with(|st| st.budgeted(None, thread_id, |b| b.mark_compacted(thread_id)));
    }

    /// `finish(agentId, threadId, status)`: `completed` is `status === "completed"`.
    pub fn finish(&self, agent_id: &str, thread_id: &str, completed: bool) {
        self.0.with(|st| st.finish(agent_id, thread_id, completed));
    }

    /// `forgetThread`.
    pub fn forget_thread(&self, thread_id: &str) {
        self.0.with(|st| {
            st.forget_thread_local(thread_id);
            st.budgeted(None, thread_id, |b| b.forget_thread(thread_id));
        });
    }

    /// `endThread`.
    pub fn end_thread(&self, thread_id: &str) {
        self.0.with(|st| {
            let compaction = st.holds.remove(thread_id);
            st.forget_thread_local(thread_id);
            st.end_refusal(thread_id, true);
            if let Some(hold) = compaction {
                st.fx.push(Fx::Drain(hold.agent_id));
            }
            st.budgeted(None, thread_id, |b| b.end_thread(thread_id));
        });
    }

    /// `forgetAgent`.
    pub fn forget_agent(&self, agent_id: &str) {
        self.0.with(|st| {
            st.cache.forget_agent(agent_id);
            st.holds.retain(|_, hold| hold.agent_id != agent_id);
            let refused: Vec<String> = st
                .refusals
                .iter()
                .filter(|(_, r)| r.agent_id == agent_id)
                .map(|(t, _)| t.clone())
                .collect();
            for thread_id in refused {
                st.end_refusal(&thread_id, false);
            }
            st.budget.forget_agent(agent_id);
        });
    }

    /// `holdForRefusal`: the provider refused a turn; hold the queue for the grace time.
    pub fn hold_for_refusal(&self, agent_id: &str, thread_id: &str, client: &dyn ProviderRequest) {
        let client_id = client.client_id();
        self.0.with(|st| {
            st.end_refusal(thread_id, false);
            let due = st.now + timer_delay_ms(st.config.grace_ms);
            let timer = st.timers.add(
                due,
                TimerKind::Refusal {
                    thread_id: thread_id.to_string(),
                },
            );
            st.refusals.set(
                thread_id,
                Refusal {
                    agent_id: agent_id.to_string(),
                    client: client_id,
                    timer,
                },
            );
        });
    }

    /// `threadTurnEnded`.
    pub fn thread_turn_ended(&self, thread_id: &str) {
        self.0.with(|st| st.end_refusal(thread_id, true));
    }

    /// `clientEnded`: the client of these holds is gone.
    pub fn client_ended(&self, client: ClientId) {
        self.0.with(|st| {
            let ended: Vec<(String, String)> = st
                .holds
                .iter()
                .filter(|(_, h)| h.client.as_ref().is_some_and(|c| c.client_id() == client))
                .map(|(t, h)| (t.clone(), h.agent_id.clone()))
                .collect();
            for (thread_id, agent_id) in ended {
                st.abandon(&agent_id, &thread_id);
            }
            let refused: Vec<String> = st
                .refusals
                .iter()
                .filter(|(_, r)| r.client == client)
                .map(|(t, _)| t.clone())
                .collect();
            for thread_id in refused {
                st.end_refusal(&thread_id, true);
            }
        });
    }

    /// `dispose`: clear everything, cancel every timer.
    pub fn dispose(&self) {
        self.0.with(|st| {
            st.cache.dispose();
            st.reasons.clear();
            st.usage_timer = None;
            st.timers.clear();
            st.thread_timers.clear();
            st.deadlines.clear();
            st.retried_threads.clear();
            st.holds.clear();
            st.refusals.clear();
            st.display.clear();
            st.durations.clear();
            st.awaiting_post.clear();
            st.usage_while_compacting.clear();
            st.budget = ContextBudget::new();
        });
    }

    // ---- the compaction request ------------------------------------------------------------------------------------

    /// `request(agentId, threadId)`: run the compaction the reservation asked for. Dropping the future (or aborting its
    /// task) is the interrupt: the display fails, the budget is released and the queue drains.
    pub async fn request(&self, agent_id: &str, thread_id: &str) {
        enum Start {
            Done,
            Handoff(Arc<dyn ProviderRequest>),
            Go {
                client: Arc<dyn ProviderRequest>,
                seq: u64,
                generation: u64,
            },
        }
        let shared = &self.0;
        let client = shared.providers.client_for_agent(agent_id);
        let ready = shared.providers.is_ready();
        let start = shared.with(|st| {
            let phase = st.budget.phase(thread_id);
            let generation = st.generation(thread_id);
            if let Some(hold) = st.holds.get_mut(thread_id) {
                hold.turn_id = None;
            }
            st.budgeted(Some(agent_id), thread_id, |b| b.clear_hold_turn(thread_id));
            let usable = phase == Some(Phase::Requested)
                && client.as_deref().is_some_and(|c| {
                    compacts_when_asked(caps_of(c))
                })
                && ready;
            let Some(client) = client.clone().filter(|_| usable) else {
                if phase == Some(Phase::Requested) {
                    st.observe_compaction(
                        thread_id,
                        CompactionStatus::Failed,
                        TokenComparison::Context,
                    );
                }
                st.release(agent_id, thread_id);
                return Start::Done;
            };
            if client.context_compaction() == Some(Mode::Handoff) {
                return Start::Handoff(client);
            }
            st.hold_seq += 1;
            let seq = st.hold_seq;
            st.holds.set(
                thread_id,
                Hold {
                    seq,
                    agent_id: agent_id.to_string(),
                    client: Some(client.clone()),
                    turn_id: None,
                },
            );
            Start::Go {
                client,
                seq,
                generation,
            }
        });
        let (client, seq, generation) = match start {
            Start::Done => return,
            Start::Handoff(client) => return shared.rotate(agent_id, thread_id, client).await,
            Start::Go {
                client,
                seq,
                generation,
            } => (client, seq, generation),
        };
        let runs_in_request = client.context_compaction() == Some(Mode::Request);
        let mut guard = InterruptGuard {
            shared: shared.clone(),
            agent_id: agent_id.to_string(),
            thread_id: thread_id.to_string(),
            armed: true,
        };
        let outcome: Result<bool, String> = async {
            let loaded = shared
                .host
                .load_session(agent_id, &*client, thread_id)
                .await?;
            let go = shared.with(|st| {
                let replaced = st.holds.get(thread_id).map(|h| h.seq) != Some(seq)
                    || st.generation(thread_id) != generation;
                if replaced {
                    return false;
                }
                if !loaded {
                    st.budgeted(Some(agent_id), thread_id, |b| b.remember_used(thread_id));
                    st.observe_compaction(
                        thread_id,
                        CompactionStatus::Failed,
                        TokenComparison::Context,
                    );
                    st.release(agent_id, thread_id);
                    st.fx.push(Fx::Drain(agent_id.to_string()));
                    return false;
                }
                let ms = if runs_in_request {
                    st.config.run_timeout_ms
                } else {
                    st.config.timeout_ms
                };
                st.arm_deadline(agent_id, thread_id, client.clone(), ms);
                true
            });
            if !go {
                return Ok(false);
            }
            let (params, timeout) = if runs_in_request {
                let cwd = shared.host.working_directory(agent_id);
                (
                    json!({ "threadId": thread_id, "cwd": cwd }),
                    Some(std::time::Duration::from_millis(
                        shared.config.run_timeout_ms as u64,
                    )),
                )
            } else {
                (json!({ "threadId": thread_id }), None)
            };
            record_response(
                client
                    .request("thread/compact/start", params, timeout)
                    .await,
            )?;
            Ok(true)
        }
        .await;
        match outcome {
            Ok(started) => {
                if started && runs_in_request {
                    shared.with(|st| {
                        if st.budget.phase(thread_id) == Some(Phase::Requested) {
                            st.budgeted(None, thread_id, |b| b.mark_compacted(thread_id));
                            st.finish(agent_id, thread_id, true);
                            st.replay_usage_while_compacting(thread_id);
                        }
                    });
                }
            }
            Err(cause) => shared.with(|st| st.request_failed(agent_id, thread_id, seq, cause)),
        }
        guard.armed = false;
    }
}
