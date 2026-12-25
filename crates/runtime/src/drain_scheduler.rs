//! Drain scheduler (`src/backend/agent/drain-scheduler.ts`), scheduling and holds: which lane (own chat, messaging, task,
//! channel) may start its next delivery now, why a queued message waits, the machine turn slots and the idle part of
//! `drainLane`. Covered: `mayDrain`, `ownChatHold`, `taskHold`, `channelTurnLimit`, `channelTurnFull`, `messagingTurnActive`,
//! `awaitsEndpointReload`, `scheduleDrain(s)`, `retrySlotWaiters`, `holdSessionSettings`, `forgetAgent`, `drainAgent` up to the
//! point where a queued delivery exists. The delivery start (`startDelivery`, its start errors, busy-session retries,
//! unconfirmed starts and `settleUnstarted`) is in [`start`].
//!
//! The TS code forks effects and queues microtasks. Here, a lane that passed its holds goes to a FIFO queue
//! ([`DrainScheduler::run_scheduled`] runs it, like the microtask would), and an effect that the TS code forks
//! (`staleTurnSettlement`, `orphanedDeliveryRecovery`) becomes an [`Action`] for the host; the host reports the end with
//! [`DrainScheduler::finish_settling_turn`] and [`DrainScheduler::finish_recovery`].
//!
//! Everything outside this state goes through [`TurnPorts::call`], named `dep.method` as the recorder
//! (`tools/record-drain-scheduler.ts`) logs it. A port failure during a turn-slot question (which cannot return an error)
//! is kept and reported when the question ends.
//!
//! In TypeScript each lane is a fiber of its own, so a start that waits for its provider holds back no other agent.
//! With a [`StateLease`] the scheduler gives its state to the other operations while a port waits, and the host runs
//! the lanes of [`DrainScheduler::take_ready`] beside each other with [`DrainScheduler::run_lane`].
use crate::start_retry::RoutineStartRetry;
use crate::turn_lifecycle::util::{ga, gr, gs};
use crate::turn_lifecycle::{TurnError, TurnPorts};
use crate::turn_slots::{Head, TurnSlotPorts, TurnSlots};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet, VecDeque};

pub type Res<T> = Result<T, TurnError>;

mod start;
use start::{SessionRetry, Timer};

pub const MESSAGING_LANE: &str = "\u{1}messaging";
const CHANNEL_LANE_PREFIX: &str = "\u{1}channel:";
const AGENT_PROVIDERS: [&str; 18] = [
    "codex", "claude", "grok", "opencode", "antigravity", "cursor", "cline", "pi", "muse", "inception", "deepseek", "openrouter", "hermes", "acp", "kimi", "devin", "copilot", "mistral",
];

/// `channelLane(channelId)`.
pub fn channel_lane(channel_id: &str) -> String {
    format!("{CHANNEL_LANE_PREFIX}{channel_id}")
}

/// `laneChannelId(lane)`.
pub fn lane_channel_id(lane: Option<&str>) -> Option<&str> {
    lane.and_then(|l| l.strip_prefix(CHANNEL_LANE_PREFIX))
}

/// A lane of one agent: its own chat (`task_id` none), the messaging lane, a channel lane or a task.
#[derive(Debug, Clone, PartialEq)]
pub struct Lane {
    pub agent_id: String,
    pub task_id: Option<String>,
}

impl Lane {
    pub fn main(agent_id: &str) -> Self {
        Self { agent_id: agent_id.to_string(), task_id: None }
    }

    pub fn new(agent_id: &str, task_id: &str) -> Self {
        Self { agent_id: agent_id.to_string(), task_id: Some(task_id.to_string()) }
    }

    /// `laneKey(lane)`.
    pub fn key(&self) -> String {
        match &self.task_id {
            None => self.agent_id.clone(),
            Some(task) => format!("{}\u{0}{task}", self.agent_id),
        }
    }

    /// `laneOf(key)`.
    pub fn of_key(key: &str) -> Self {
        match key.split_once('\u{0}') {
            None => Self::main(key),
            Some((agent, task)) => Self::new(agent, task),
        }
    }

    fn task_value(&self) -> Value {
        self.task_id.as_deref().map_or(Value::Null, |t| json!(t))
    }

    fn task(&self) -> Option<&str> {
        self.task_id.as_deref()
    }

    /// `laneTaskId(lane)`: the task of a task lane (not the messaging or a channel lane).
    fn task_lane_id(&self) -> Option<&str> {
        self.task().filter(|t| *t != MESSAGING_LANE && lane_channel_id(Some(t)).is_none())
    }
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::String(s) => !s.is_empty(),
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        _ => true,
    }
}

/// A fork of the TS code that the host runs.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// `hooks.staleTurnSettlement(...)` returned an effect for this turn.
    SettleStaleTurn { agent_id: String, thread_id: String, turn_id: String, channel_lane: Option<String> },
    /// `hooks.orphanedDeliveryRecovery(agentId)` returned an effect.
    RecoverOrphans { agent_id: String },
}

/// What a call of `holdSessionSettings` gives back; releasing it twice does nothing.
#[derive(Debug, Clone, PartialEq)]
pub struct SettingsHold {
    agent_id: String,
    id: u64,
}

/// What the scheduler keeps between its operations.
#[derive(Clone, Default)]
pub struct DrainState {
    draining: HashSet<String>,
    requeued_at_limit: HashSet<String>,
    settings_holds: HashMap<String, u32>,
    released_holds: HashSet<u64>,
    next_hold: u64,
    provider_turn_holds: HashSet<String>,
    drain_calls: HashMap<String, u64>,
    reported_holds: HashMap<String, String>,
    scheduled: HashSet<String>,
    settling_turns: HashSet<String>,
    recovering: HashSet<String>,
    slot_waiters: Vec<String>,
    waking: bool,
    ready: VecDeque<Lane>,
    actions: Vec<Action>,
    start_retry: RoutineStartRetry,
    /// The host's clock (ms), set with [`DrainScheduler::set_now`].
    now: i64,
    starting_deliveries: HashMap<String, i64>,
    busy_retries: HashMap<String, SessionRetry>,
    /// `#turnModels`: lane key, turn, model.
    turn_models: Vec<(String, String, String)>,
    next_token: u64,
    /// `#unconfirmedStarts`: delivery id and the token of its start.
    unconfirmed: Vec<(String, u64)>,
    /// The timers this scheduler set, by handle.
    timers: Vec<(Value, Timer)>,
    /// Sleeps of forked effects that start when the current fiber ends.
    forks: Vec<(i64, Timer)>,
    retry_attempts: HashMap<String, usize>,
}

impl DrainState {
    /// The host's clock (ms).
    pub fn set_now(&mut self, now: i64) {
        self.now = now;
    }

    /// The lanes that passed their holds and did not start yet, in their order.
    pub fn take_ready(&mut self) -> Vec<Lane> {
        std::mem::take(&mut self.ready).into()
    }
}

/// Where the state of the scheduler goes while an operation waits for a port. Other operations change it meanwhile, as
/// other fibers change the one TypeScript object at a `yield*`.
pub trait StateLease: Send {
    /// Before the wait: the others get `state`.
    fn lend(&mut self, state: &mut DrainState);
    /// After the wait: `state` is the operation's own again.
    fn regain(&mut self, state: &mut DrainState);
}

#[derive(Default)]
pub struct DrainScheduler {
    slots: TurnSlots,
    state: DrainState,
    lease: Option<Box<dyn StateLease>>,
}

/// A copy has no lease: what it changes stays its own.
impl Clone for DrainScheduler {
    fn clone(&self) -> Self {
        Self { slots: self.slots.clone(), state: self.state.clone(), lease: None }
    }
}

/// One operation: the scheduler state, the ports and the first port failure of a turn-slot question.
struct Ctx<'a> {
    state: &'a mut DrainState,
    lease: &'a mut Option<Box<dyn StateLease>>,
    ports: &'a mut dyn TurnPorts,
    failure: Option<TurnError>,
}

impl DrainScheduler {
    pub fn new() -> Self {
        Self::default()
    }

    /// A scheduler that works on `state` and lends it while it waits.
    pub fn leased(state: DrainState, lease: Box<dyn StateLease>) -> Self {
        Self { slots: TurnSlots::default(), state, lease: Some(lease) }
    }

    pub fn state_mut(&mut self) -> &mut DrainState {
        &mut self.state
    }

    fn ctx<'a>(
        state: &'a mut DrainState,
        lease: &'a mut Option<Box<dyn StateLease>>,
        ports: &'a mut dyn TurnPorts,
    ) -> Ctx<'a> {
        Ctx { state, lease, ports, failure: None }
    }

    /// The start-retry gate of routine runs (`#startRetry`); the host schedules and clears it.
    pub fn start_retry(&mut self) -> &mut RoutineStartRetry {
        &mut self.state.start_retry
    }

    /// The forks that the last operations asked for.
    pub fn take_actions(&mut self) -> Vec<Action> {
        std::mem::take(&mut self.state.actions)
    }

    pub fn finish_settling_turn(&mut self, turn_id: &str) {
        self.state.settling_turns.remove(turn_id);
    }

    pub fn finish_recovery(&mut self, agent_id: &str) {
        self.state.recovering.remove(agent_id);
    }

    /// `#requeuedAtLimit.add(agentId)` (set by the delivery start when a usage limit requeued a delivery).
    pub fn mark_requeued_at_limit(&mut self, agent_id: &str) {
        self.state.requeued_at_limit.insert(agent_id.to_string());
    }

    /// `#providerTurnHolds.add(key)` (set by the delivery start while a provider turn is open).
    pub fn hold_provider_turn(&mut self, lane: &Lane) {
        self.state.provider_turn_holds.insert(lane.key());
    }

    pub fn drain_calls(&self, agent_id: &str) -> u64 {
        self.state.drain_calls.get(agent_id).copied().unwrap_or(0)
    }

    pub fn may_drain(&mut self, ports: &mut dyn TurnPorts, agent_id: &str) -> Res<bool> {
        Ok(Self::ctx(&mut self.state, &mut self.lease, ports).held_by(&Lane::main(agent_id))?.is_none())
    }

    pub fn own_chat_hold(&mut self, ports: &mut dyn TurnPorts, agent_id: &str) -> Res<Option<&'static str>> {
        Self::ctx(&mut self.state, &mut self.lease, ports).held_by(&Lane::main(agent_id))
    }

    pub fn task_hold(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, task_id: &str) -> Res<Option<&'static str>> {
        Self::ctx(&mut self.state, &mut self.lease, ports).task_hold(agent_id, task_id)
    }

    pub fn channel_turn_limit(&mut self, ports: &mut dyn TurnPorts, agent_id: &str) -> Res<i64> {
        Self::ctx(&mut self.state, &mut self.lease, ports).channel_turn_limit(agent_id)
    }

    pub fn channel_turn_full(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, channel_id: &str) -> Res<bool> {
        Self::ctx(&mut self.state, &mut self.lease, ports).channel_turn_full(agent_id, channel_id)
    }

    pub fn messaging_turn_active(&mut self, ports: &mut dyn TurnPorts, agent_id: &str) -> Res<bool> {
        Ok(Self::ctx(&mut self.state, &mut self.lease, ports).own_thread_turn(agent_id, true)?.is_some())
    }

    pub fn awaits_endpoint_reload(&mut self, ports: &mut dyn TurnPorts, agent_id: &str) -> Res<bool> {
        Self::ctx(&mut self.state, &mut self.lease, ports).awaits_endpoint_reload(agent_id)
    }

    /// `scheduleDrain(agentId, followUsageLimit)`. The lanes that may start go to the queue of [`Self::run_scheduled`].
    pub fn schedule_drain(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, follow_usage_limit: bool) -> Res<()> {
        let mut ctx = Self::ctx(&mut self.state, &mut self.lease, ports);
        ctx.schedule_drain(&mut self.slots, agent_id, follow_usage_limit)
    }

    /// `scheduleDrains(agentIds)`: one turn-slot round for all agents.
    pub fn schedule_drains(&mut self, ports: &mut dyn TurnPorts, agent_ids: &[&str]) -> Res<()> {
        let mut ctx = Self::ctx(&mut self.state, &mut self.lease, ports);
        let out = self.slots.round(&mut ctx, |slots, ctx| {
            for agent in agent_ids {
                ctx.schedule_drain(slots, agent, true)?;
            }
            Ok(())
        });
        ctx.finish(out)
    }

    pub fn retry_slot_waiters(&mut self, ports: &mut dyn TurnPorts) -> Res<()> {
        let mut ctx = Self::ctx(&mut self.state, &mut self.lease, ports);
        ctx.retry_slot_waiters(&mut self.slots)
    }

    pub fn hold_session_settings(&mut self, agent_id: &str) -> SettingsHold {
        *self.state.settings_holds.entry(agent_id.to_string()).or_insert(0) += 1;
        self.state.next_hold += 1;
        SettingsHold { agent_id: agent_id.to_string(), id: self.state.next_hold }
    }

    pub fn holds_session_settings(&self, agent_id: &str) -> bool {
        self.state.settings_holds.contains_key(agent_id)
    }

    /// The release function of `holdSessionSettings`: the lane drains again.
    pub fn release_session_settings(&mut self, ports: &mut dyn TurnPorts, hold: &SettingsHold) -> Res<()> {
        if !self.state.released_holds.insert(hold.id) {
            return Ok(());
        }
        let remaining = self.state.settings_holds.get(&hold.agent_id).copied().unwrap_or(1) - 1;
        if remaining > 0 {
            self.state.settings_holds.insert(hold.agent_id.clone(), remaining);
        } else {
            self.state.settings_holds.remove(&hold.agent_id);
        }
        self.schedule_drain(ports, &hold.agent_id, true)
    }

    /// `forgetAgent(agentId)`.
    pub fn forget_agent(&mut self, ports: &mut dyn TurnPorts, agent_id: &str) -> Res<()> {
        let of_agent = |key: &String| Lane::of_key(key).agent_id == agent_id;
        let state = &mut self.state;
        state.draining.retain(|k| !of_agent(k));
        state.scheduled.retain(|k| !of_agent(k));
        state.slot_waiters.retain(|k| !of_agent(k));
        state.provider_turn_holds.retain(|k| !of_agent(k));
        state.reported_holds.retain(|k, _| !of_agent(k));
        state.requeued_at_limit.remove(agent_id);
        state.drain_calls.remove(agent_id);
        state.turn_models.retain(|(k, _, _)| !of_agent(k));
        state.busy_retries.remove(agent_id);
        let mut ctx = Self::ctx(&mut self.state, &mut self.lease, ports);
        let delivery_ids: Vec<String> = ctx.state.timers.iter().filter_map(|(_, t)| match t {
            Timer::StartRetry { delivery_id, agent_id: a, .. } if a == agent_id => Some(delivery_id.clone()),
            _ => None,
        }).collect();
        for id in delivery_ids {
            ctx.retry_forget(&id)?;
        }
        ctx.state.start_retry.forget_agent(agent_id);
        self.retry_slot_waiters(ports)
    }

    /// The host's clock (ms) for the next operations.
    pub fn set_now(&mut self, now: i64) {
        self.state.set_now(now);
    }

    /// `startDelivery(context, planNote)`.
    pub fn start_delivery(&mut self, ports: &mut dyn TurnPorts, context: Value, plan_note: Option<String>) -> Res<()> {
        let mut ctx = Self::ctx(&mut self.state, &mut self.lease, ports);
        let out = ctx.start_delivery(&mut self.slots, context, plan_note);
        out.and(ctx.start_forks())
    }

    /// `endPlanContinuation(agentId, taskId)`.
    pub fn end_plan_continuation(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, task_id: Option<&str>) -> Res<()> {
        Self::ctx(&mut self.state, &mut self.lease, ports).end_plan_continuation(agent_id, task_id)
    }

    /// A timer that `timers.set` answered with `handle` is due: a busy-session retry, the grace of an unconfirmed start or
    /// a routine start retry. An unknown or cleared handle does nothing.
    pub fn fire_timer(&mut self, ports: &mut dyn TurnPorts, handle: &Value) -> Res<()> {
        let Some(at) = self.state.timers.iter().position(|(h, _)| h == handle) else { return Ok(()) };
        let (_, timer) = self.state.timers.remove(at);
        let mut ctx = Self::ctx(&mut self.state, &mut self.lease, ports);
        let out = match timer {
            Timer::BusyRetry { agent_id, generation } => {
                match ctx.state.busy_retries.get_mut(&agent_id) {
                    Some(entry) if entry.generation == generation => entry.waiting = false,
                    _ => return Ok(()),
                }
                ctx.schedule_drain(&mut self.slots, &agent_id, true)
            }
            Timer::Unconfirmed(pending) => ctx.settle_unstarted(&mut self.slots, &pending, false),
            Timer::StartRetry { delivery_id, agent_id, provider, due } => {
                ctx.state.start_retry.advance_to(due);
                ctx.retry_routine_start(&mut self.slots, &delivery_id, &agent_id, &provider)
            }
        };
        out.and(ctx.start_forks())
    }

    /// `settleUnconfirmedStart(deliveryId)`: the provider confirmed the start late; the grace ends now.
    pub fn settle_unconfirmed_start(&mut self, ports: &mut dyn TurnPorts, delivery_id: &str) -> Res<()> {
        let Some(token) = self.state.unconfirmed.iter().find(|(d, _)| d == delivery_id).map(|(_, t)| *t) else { return Ok(()) };
        let Some(at) = self.state.timers.iter().position(|(_, t)| matches!(t, Timer::Unconfirmed(p) if p.token == token)) else { return Ok(()) };
        let (handle, timer) = self.state.timers.remove(at);
        let Timer::Unconfirmed(pending) = timer else { return Ok(()) };
        let mut ctx = Self::ctx(&mut self.state, &mut self.lease, ports);
        ctx.call("timers.clear", &[handle])?;
        let out = ctx.settle_unstarted(&mut self.slots, &pending, true);
        out.and(ctx.start_forks())
    }

    /// `providerResumed(provider)`: the routine start retries of the provider stop waiting.
    pub fn provider_resumed(&mut self, ports: &mut dyn TurnPorts, provider: &str) -> Res<()> {
        self.state.start_retry.provider_resumed(provider);
        let mut ctx = Self::ctx(&mut self.state, &mut self.lease, ports);
        while let Some(at) = ctx.state.timers.iter().position(|(_, t)| matches!(t, Timer::StartRetry { provider: p, .. } if p == provider)) {
            let (handle, _) = ctx.state.timers.remove(at);
            ctx.call("timers.clear", &[handle])?;
        }
        Ok(())
    }

    /// `modelForTurn(agentId, turnId)`.
    pub fn model_for_turn(&self, agent_id: &str, turn_id: &str) -> Option<String> {
        self.state.turn_models.iter().find(|(key, turn, _)| turn == turn_id && Lane::of_key(key).agent_id == agent_id).map(|(_, _, model)| model.clone())
    }

    /// `hasStartingDeliveries(provider)`.
    pub fn has_starting_deliveries(&self, provider: &str) -> bool {
        self.state.starting_deliveries.get(provider).copied().unwrap_or(0) > 0
    }

    /// `drainAgent(agentId)`: drain the own-chat lane now.
    pub fn drain_agent(&mut self, ports: &mut dyn TurnPorts, agent_id: &str) -> Res<()> {
        let mut ctx = Self::ctx(&mut self.state, &mut self.lease, ports);
        let out = ctx.drain_lane(&mut self.slots, &Lane::main(agent_id));
        out.and(ctx.start_forks())
    }

    /// Runs the lanes that passed their holds, in the order they were scheduled (the microtasks of the TS code), and the
    /// lanes that these runs schedule. Stops with `Unsupported` when a lane has a queued delivery to start.
    pub fn run_scheduled(&mut self, ports: &mut dyn TurnPorts) -> Res<()> {
        while let Some(lane) = self.state.ready.pop_front() {
            self.run_lane(ports, &lane)?;
        }
        Ok(())
    }

    /// Runs one scheduled lane (the microtask and the fiber of `#scheduleLane`).
    pub fn run_lane(&mut self, ports: &mut dyn TurnPorts, lane: &Lane) -> Res<()> {
        let mut ctx = Self::ctx(&mut self.state, &mut self.lease, ports);
        ctx.state.scheduled.remove(&lane.key());
        if ctx.call_bool("hooks.isStopping", &[])? {
            return Ok(());
        }
        let out = ctx.drain_lane(&mut self.slots, lane);
        out.and(ctx.start_forks())
    }
}

impl Ctx<'_> {
    fn call(&mut self, name: &str, args: &[Value]) -> Res<Value> {
        let Some(lease) = self.lease.as_deref_mut() else { return Ok(self.ports.call(name, args)?) };
        let mut lent = false;
        let answer = self.ports.call_waiting(name, args, &mut || {
            if !std::mem::replace(&mut lent, true) {
                lease.lend(self.state);
            }
        });
        if lent {
            lease.regain(self.state);
        }
        Ok(answer?)
    }

    fn call_bool(&mut self, name: &str, args: &[Value]) -> Res<bool> {
        Ok(truthy(&self.call(name, args)?))
    }

    /// The result of a turn-slot question: the first port failure wins.
    fn finish<T>(&mut self, out: Res<T>) -> Res<T> {
        match self.failure.take() {
            Some(failure) => Err(failure),
            None => out,
        }
    }

    fn agent_of(&mut self, agent_id: &str) -> Res<Option<Value>> {
        let agents = self.call("store.list", &[])?;
        Ok(agents.as_array().and_then(|list| list.iter().find(|a| gs(a, "id") == Some(agent_id)).cloned()))
    }

    // ------------------------------------------------------------------ lanes

    fn lanes_of(&mut self, agent_id: &str) -> Res<Vec<Lane>> {
        let mut channels: Vec<String> = Vec::new();
        for lane in self.call("mailbox.channelLanes", &[json!(agent_id)])?.as_array().cloned().unwrap_or_default() {
            let lane = lane.as_str().unwrap_or("").to_string();
            if !channels.contains(&lane) {
                channels.push(lane);
            }
        }
        for snapshot in self.call("conversation.workingChannelSnapshots", &[json!(agent_id)])?.as_array().cloned().unwrap_or_default() {
            let channel = self.call("conversation.channelForThread", &[snapshot.get("threadId").cloned().unwrap_or(Value::Null)])?;
            if let Some(id) = channel.as_str().filter(|c| !c.is_empty()) {
                let lane = channel_lane(id);
                if !channels.contains(&lane) {
                    channels.push(lane);
                }
            }
        }
        let mut lanes = vec![Lane::main(agent_id), Lane::new(agent_id, MESSAGING_LANE)];
        for task in self.call("tasks.openTaskIds", &[json!(agent_id)])?.as_array().cloned().unwrap_or_default() {
            lanes.push(Lane::new(agent_id, task.as_str().unwrap_or("")));
        }
        lanes.extend(channels.iter().map(|c| Lane::new(agent_id, c)));
        Ok(lanes)
    }

    fn running_channel_turns(&mut self, agent_id: &str, except_lane: Option<&str>) -> Res<i64> {
        let mut count = 0;
        for other in self.lanes_of(agent_id)? {
            if other.task() != except_lane && lane_channel_id(other.task()).is_some() && self.lane_running(&other)? {
                count += 1;
            }
        }
        Ok(count)
    }

    fn running_tasks(&mut self, agent_id: &str, except_task: Option<&str>) -> Res<i64> {
        let mut count = 0;
        for other in self.call("tasks.openTaskIds", &[json!(agent_id)])?.as_array().cloned().unwrap_or_default() {
            let other = other.as_str().unwrap_or("");
            if Some(other) != except_task && self.lane_running(&Lane::new(agent_id, other))? {
                count += 1;
            }
        }
        Ok(count)
    }

    fn lane_running(&mut self, lane: &Lane) -> Res<bool> {
        Ok(self.state.draining.contains(&lane.key()) || self.lane_turn_active(lane)? || self.call_bool("mailbox.laneActive", &[json!(lane.agent_id), lane.task_value()])?)
    }

    fn lane_turn_active(&mut self, lane: &Lane) -> Res<bool> {
        let Some(task) = lane.task_lane_id().map(str::to_string) else { return Ok(self.held_turn_snapshot(lane)?.is_some()) };
        let thread = self.call("tasks.threadId", &[json!(task)])?;
        let snapshots = self.call("conversation.workingTaskSnapshots", &[json!(lane.agent_id)])?;
        Ok(ga(&json!({ "s": snapshots }), "s").iter().any(|s| s.get("threadId") == Some(&thread) && truthy(&s["activeTurnId"])))
    }

    /// `#ownThreadTurn(agentId, messaging)`. `activeSnapshots()` is the list of `[agentId, snapshot]` pairs (an agent
    /// can have several: its own and its execution snapshots).
    fn own_thread_turn(&mut self, agent_id: &str, messaging: bool) -> Res<Option<Value>> {
        let active = self.call("conversation.activeSnapshots", &[])?;
        let Some(entries) = active.as_array() else { return Ok(None) };
        for pair in entries {
            let (Some(id), Some(snapshot)) = (pair.get(0), pair.get(1)) else { continue };
            if id.as_str() != Some(agent_id) || !truthy(&snapshot["activeTurnId"]) {
                continue;
            }
            let thread = snapshot.get("threadId").cloned().unwrap_or(Value::Null);
            if self.call_bool("conversation.isSideThread", std::slice::from_ref(&thread))? {
                continue;
            }
            let in_messaging = !thread.is_null() && self.call_bool("conversation.isExecutionThread", std::slice::from_ref(&thread))? && self.call("messaging.inMessagingLane", &[json!(agent_id), thread])? == json!(true);
            if messaging == in_messaging {
                return Ok(Some(snapshot.clone()));
            }
        }
        Ok(None)
    }

    /// `#heldTurnSnapshot(lane)`.
    fn held_turn_snapshot(&mut self, lane: &Lane) -> Res<Option<Value>> {
        match lane.task() {
            None => self.own_thread_turn(&lane.agent_id, false),
            Some(MESSAGING_LANE) => self.own_thread_turn(&lane.agent_id, true),
            Some(task) => {
                let Some(channel) = lane_channel_id(Some(task)) else { return Ok(None) };
                for snapshot in self.call("conversation.workingChannelSnapshots", &[json!(lane.agent_id)])?.as_array().cloned().unwrap_or_default() {
                    let found = self.call("conversation.channelForThread", &[snapshot.get("threadId").cloned().unwrap_or(Value::Null)])?;
                    if found.as_str() == Some(channel) {
                        return Ok(Some(snapshot));
                    }
                }
                Ok(None)
            }
        }
    }

    fn settle_stale_turn(&mut self, lane: &Lane) -> Res<()> {
        let Some(snapshot) = self.held_turn_snapshot(lane)? else { return Ok(()) };
        let (thread, turn) = (snapshot["threadId"].clone(), snapshot["activeTurnId"].clone());
        if !truthy(&thread) || !truthy(&turn) || self.state.settling_turns.contains(turn.as_str().unwrap_or("")) {
            return Ok(());
        }
        let channel_lane = lane.task().filter(|t| lane_channel_id(Some(t)).is_some());
        let found = self.call_bool("hooks.staleTurnSettlement", &[json!(lane.agent_id), thread.clone(), turn.clone(), channel_lane.map_or(Value::Null, |c| json!(c))])?;
        if !found {
            return Ok(());
        }
        let turn_id = turn.as_str().unwrap_or("").to_string();
        self.state.settling_turns.insert(turn_id.clone());
        self.state.actions.push(Action::SettleStaleTurn { agent_id: lane.agent_id.clone(), thread_id: thread.as_str().unwrap_or("").to_string(), turn_id, channel_lane: channel_lane.map(str::to_string) });
        Ok(())
    }

    fn recover_idle_lane(&mut self, lane: &Lane) -> Res<()> {
        if lane.task().is_some() || self.state.recovering.contains(&lane.agent_id) || self.lane_turn_active(lane)? || !self.call_bool("mailbox.laneActive", &[json!(lane.agent_id), Value::Null])? {
            return Ok(());
        }
        if !self.call_bool("hooks.orphanedDeliveryRecovery", &[json!(lane.agent_id)])? {
            return Ok(());
        }
        self.state.recovering.insert(lane.agent_id.clone());
        self.state.actions.push(Action::RecoverOrphans { agent_id: lane.agent_id.clone() });
        Ok(())
    }

    fn compaction_holds(&mut self, lane: &Lane) -> Res<bool> {
        let channel = lane_channel_id(lane.task()).map(str::to_string);
        let task_thread = match lane.task_lane_id() {
            None => Value::Null,
            Some(task) => self.call("tasks.threadId", &[json!(task)])?,
        };
        let held = self.call("compaction.heldThreads", &[json!(lane.agent_id)])?;
        for external in held.as_array().cloned().unwrap_or_default() {
            let public = self.call("conversation.publicThreadId", &[json!(lane.agent_id), external])?;
            let thread_channel = self.call("conversation.channelForThread", std::slice::from_ref(&public))?;
            let holds = if !thread_channel.is_null() {
                thread_channel.as_str() == channel.as_deref()
            } else if self.call_bool("messaging.inMessagingLane", &[json!(lane.agent_id), public.clone()])? {
                lane.task() == Some(MESSAGING_LANE)
            } else if !self.call_bool("conversation.isTaskThread", std::slice::from_ref(&public))? {
                lane.task().is_none()
            } else {
                !task_thread.is_null() && public == task_thread
            };
            if holds {
                return Ok(true);
            }
        }
        Ok(false)
    }

    // ------------------------------------------------------------------ holds

    fn waits_for_sign_in(&mut self, delivery: &Value) -> Res<bool> {
        if delivery.is_null() {
            return Ok(true);
        }
        let id = delivery.get("id").cloned().unwrap_or(Value::Null);
        Ok(!(self.call_bool("channels.store.assignmentForDelivery", std::slice::from_ref(&id))? || self.call_bool("messaging.ownsDelivery", &[id])?))
    }

    fn only_routine_runs_queued(&mut self, agent_id: &str, lane: Option<&str>) -> Res<bool> {
        let ids = self.call("mailbox.laneQueuedIds", &[json!(agent_id), lane.map_or(Value::Null, |l| json!(l))])?;
        for id in ids.as_array().cloned().unwrap_or_default() {
            let found = self.call("mailbox.getDelivery", &[id])?;
            if gs(gr(&found, "delivery").and_then(|d| gr(d, "sender")).unwrap_or(&Value::Null), "kind") != Some("routine") {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// `#heldBy(lane)`: why the lane may not start now, or `None`.
    fn held_by(&mut self, lane: &Lane) -> Res<Option<&'static str>> {
        let agent_id = lane.agent_id.as_str();
        let task = lane.task();
        let agent_arg = json!(agent_id);
        if self.call_bool("hooks.isDeleting", std::slice::from_ref(&agent_arg))? {
            return Ok(Some("deleting"));
        }
        if !self.call_bool("personAccounts.mayStart", std::slice::from_ref(&agent_arg))? && !self.lane_turn_active(lane)? {
            return Ok(Some("borrow-wait"));
        }
        if self.state.settings_holds.contains_key(agent_id) {
            return Ok(Some("session-settings"));
        }
        if self.lane_turn_active(lane)? {
            return Ok(Some("active-turn"));
        }
        if self.state.provider_turn_holds.contains(&lane.key()) {
            return Ok(Some("provider-turn"));
        }
        if self.call_bool("tasks.oneTurnAtATime", std::slice::from_ref(&agent_arg))? && self.other_lane_running(lane)? {
            return Ok(Some("one-turn"));
        }
        if lane_channel_id(task).is_some() && self.running_channel_turns(agent_id, task)? >= self.channel_turn_limit(agent_id)? {
            return Ok(Some("channel-turn"));
        }
        if let Some(own) = lane.task_lane_id() {
            if self.call("tasks.threadId", &[json!(own)])?.is_null() {
                return Ok(Some("task-closed"));
            }
            let extra = (self.running_channel_turns(agent_id, None)? - 1).max(0);
            let running = self.running_tasks(agent_id, Some(own))?;
            let limit = self.call("tasks.limit", std::slice::from_ref(&agent_arg))?.as_i64().unwrap_or(0);
            if running + extra >= limit {
                return Ok(Some("task-limit"));
            }
        }
        let agent = self.agent_of(agent_id)?;
        if let Some(agent) = &agent
            && !self.call_bool("providers.agentClientCurrent", std::slice::from_ref(agent))? && self.other_lane_running(lane)? {
                return Ok(Some("agent-client-changing"));
            }
        if let Some(agent) = &agent {
            let provider = agent["provider"].as_str().unwrap_or("").to_string();
            if self.state.start_retry.agent_waits(agent_id) {
                let queued = self.call("mailbox.nextQueued", &[agent_arg.clone(), lane.task_value()])?;
                if let Some(head) = gr(&queued, "delivery").filter(|d| !d.is_null())
                    && self.state.start_retry.waiting(gs(head, "id").unwrap_or(""), &provider) && self.only_routine_runs_queued(agent_id, task)? {
                        return Ok(Some("provider-start"));
                    }
            }
            if self.call_bool("providers.signInRequired", &[json!(provider)])? {
                let queued = self.call("mailbox.nextQueued", &[agent_arg.clone(), lane.task_value()])?;
                let delivery = gr(&queued, "delivery").cloned().unwrap_or(Value::Null);
                if self.waits_for_sign_in(&delivery)? {
                    return Ok(Some("sign-in"));
                }
            }
        }
        if task.is_none() && self.call_bool("tasks.oneTurnAtATime", std::slice::from_ref(&agent_arg))? && !self.channels_may_drain(agent_id)? {
            return Ok(Some("channel"));
        }
        if !self.call_bool("profileSave.mayDrain", std::slice::from_ref(&agent_arg))? {
            return Ok(Some("profile-save"));
        }
        if !self.call_bool("duplication.mayDrain", std::slice::from_ref(&agent_arg))? {
            return Ok(Some("duplication"));
        }
        if self.compaction_holds(lane)? {
            return Ok(Some("compaction"));
        }
        if !self.call_bool("routines.mayDrain", std::slice::from_ref(&agent_arg))? {
            return Ok(Some("routine"));
        }
        if !self.call_bool("usageLimits.mayDrain", std::slice::from_ref(&agent_arg))? && !self.call_bool("usageLimits.mayTry", std::slice::from_ref(&agent_arg))? {
            return Ok(Some("usage-limit"));
        }
        if self.call_bool("hooks.pendingRuntimeWaits", &[agent_arg])? {
            return Ok(Some("pending-runtime"));
        }
        Ok(None)
    }

    fn channels_may_drain(&mut self, agent_id: &str) -> Res<bool> {
        Ok(self.call("channels.mayDrain", &[json!(agent_id)])?.as_bool().unwrap_or(true))
    }

    /// `lanesOf(agentId).some((other) => other.taskId !== taskId && laneRunning(other))`.
    fn other_lane_running(&mut self, lane: &Lane) -> Res<bool> {
        for other in self.lanes_of(&lane.agent_id)? {
            if other.task_id != lane.task_id && self.lane_running(&other)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn provider_hold(&mut self, agent_id: &str) -> Res<Option<&'static str>> {
        if !self.call_bool("providers.isReady", &[])? {
            return Ok(Some("providers-not-ready"));
        }
        let providers: Vec<String> = match self.agent_of(agent_id)? {
            Some(agent) => vec![agent["provider"].as_str().unwrap_or("").to_string()],
            None => AGENT_PROVIDERS.iter().map(|p| (*p).to_string()).collect(),
        };
        for provider in providers {
            if self.call_bool("providers.isReplacingCli", &[json!(provider)])? {
                return Ok(Some("provider-cli-replaced"));
            }
        }
        if self.awaits_endpoint_reload(agent_id)? {
            return Ok(Some("endpoint-reload"));
        }
        Ok(None)
    }

    fn awaits_endpoint_reload(&mut self, agent_id: &str) -> Res<bool> {
        let agent = self.call("store.get", &[json!(agent_id)])?;
        if agent.is_null() {
            return Ok(false);
        }
        let provider = agent["provider"].clone();
        if !self.call_bool("providers.reloadPending", std::slice::from_ref(&provider))? {
            return Ok(false);
        }
        let client = self.call("providers.runningAgentClient", std::slice::from_ref(&agent))?;
        if client.is_null() || !self.call_bool("hooks.servesModel", &[agent["model"].clone(), provider.clone(), Value::Null])? {
            return Ok(false);
        }
        let revision = self.call("providers.configRevision", &[client])?;
        Ok(!self.call_bool("hooks.servesModel", &[agent["model"].clone(), provider, revision])?)
    }

    fn channel_turn_limit(&mut self, agent_id: &str) -> Res<i64> {
        let limit = self.call("tasks.limit", &[json!(agent_id)])?.as_i64().unwrap_or(0);
        // The TS limit is 1 to 64; a port answer never makes the subtraction leave i64.
        Ok(limit.saturating_sub(self.running_tasks(agent_id, None)?).max(1))
    }

    fn channel_turn_full(&mut self, agent_id: &str, channel_id: &str) -> Res<bool> {
        let lanes: Vec<Lane> = self.lanes_of(agent_id)?.into_iter().filter(|l| lane_channel_id(l.task()).is_some()).collect();
        for lane in &lanes {
            if !self.call_bool("mailbox.laneActive", &[json!(agent_id), lane.task_value()])? {
                self.settle_stale_turn(lane)?;
            }
        }
        if lanes.iter().any(|l| lane_channel_id(l.task()) == Some(channel_id)) {
            return Ok(true);
        }
        Ok(lanes.len() as i64 >= self.channel_turn_limit(agent_id)?)
    }

    fn task_hold(&mut self, agent_id: &str, task_id: &str) -> Res<Option<&'static str>> {
        let lane = Lane::new(agent_id, task_id);
        if self.call("mailbox.nextQueued", &[json!(agent_id), json!(task_id)])?.is_null() {
            return Ok(None);
        }
        let by_machine = !self.call_bool("memory.mayDrain", &[json!(agent_id)])? || self.state.slot_waiters.contains(&lane.key());
        if let Some(hold) = self.held_by(&lane)? {
            return Ok(Some(hold));
        }
        if let Some(hold) = self.provider_hold(agent_id)? {
            return Ok(Some(hold));
        }
        Ok(by_machine.then_some("machine"))
    }

    fn report_hold(&mut self, lane: &Lane, reason: &str) -> Res<()> {
        let key = lane.key();
        if self.state.reported_holds.get(&key).map(String::as_str) == Some(reason) || self.call("mailbox.nextQueued", &[json!(lane.agent_id), lane.task_value()])?.is_null() {
            return Ok(());
        }
        self.state.reported_holds.insert(key, reason.to_string());
        if reason == "endpoint-reload" {
            self.call("mailboxSync.emitQueue", &[json!(lane.agent_id)])?;
        }
        if reason == "active-turn" && lane.task().is_none() {
            self.call("conversation.workingSnapshot", &[json!(lane.agent_id)])?;
        }
        if reason == "sign-in" {
            let agent = self.call("store.get", &[json!(lane.agent_id)])?;
            if let Some(provider) = agent.get("provider").filter(|p| !p.is_null()) {
                self.call("hooks.signInWait", &[json!(lane.agent_id), provider.clone()])?;
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------------ machine slots

    fn may_start_now(&mut self, lane: &Lane) -> Res<bool> {
        Ok(!self.call_bool("hooks.isStopping", &[])? && !self.state.draining.contains(&lane.key()) && self.provider_hold(&lane.agent_id)?.is_none() && self.held_by(lane)?.is_none())
    }

    fn held_by_machine(&mut self, slots: &mut TurnSlots, lane: &Lane) -> Res<bool> {
        if !self.call_bool("memory.mayDrain", &[json!(lane.agent_id)])? {
            if !self.call("mailbox.nextQueued", &[json!(lane.agent_id), lane.task_value()])?.is_null() {
                self.call("memory.held", &[json!(lane.agent_id)])?;
            }
            return Ok(true);
        }
        let key = lane.key();
        let may = slots.may_start(self, &key);
        self.finish(Ok(()))?;
        if may {
            return Ok(false);
        }
        if !self.state.slot_waiters.contains(&key) {
            self.state.slot_waiters.push(key);
        }
        Ok(true)
    }

    // ------------------------------------------------------------------ scheduling

    fn schedule_drain(&mut self, slots: &mut TurnSlots, agent_id: &str, follow_usage_limit: bool) -> Res<()> {
        *self.state.drain_calls.entry(agent_id.to_string()).or_insert(0) += 1;
        self.state.provider_turn_holds.retain(|key| Lane::of_key(key).agent_id != agent_id);
        if !self.schedule_lane(slots, &Lane::main(agent_id), follow_usage_limit)? {
            self.schedule_side_lanes(slots, agent_id)?;
        }
        self.retry_slot_waiters(slots)
    }

    fn schedule_side_lanes(&mut self, slots: &mut TurnSlots, agent_id: &str) -> Res<()> {
        let mut tasks = self.call("mailbox.queuedTaskIds", &[json!(agent_id)])?.as_array().cloned().unwrap_or_default();
        tasks.extend(self.call("mailbox.sideLanes", &[json!(agent_id), json!(true)])?.as_array().cloned().unwrap_or_default());
        for task in tasks {
            let task = task.as_str().unwrap_or("").to_string();
            if !self.call("mailbox.nextQueued", &[json!(agent_id), json!(task)])?.is_null() {
                self.schedule_lane(slots, &Lane::new(agent_id, &task), false)?;
            }
        }
        Ok(())
    }

    /// `#scheduleLane(lane, followUsageLimit)`: `true` when the usage-limit follow-up took the lane.
    fn schedule_lane(&mut self, slots: &mut TurnSlots, lane: &Lane, follow_usage_limit: bool) -> Res<bool> {
        let key = lane.key();
        if self.call_bool("hooks.isStopping", &[])? || self.state.scheduled.contains(&key) {
            return Ok(false);
        }
        let hold = self.first_hold(slots, lane, true)?;
        if let Some(hold) = hold {
            self.report_hold(lane, hold)?;
        }
        self.after_hold(lane, hold)?;
        if follow_usage_limit && hold == Some("sign-in") && self.call_bool("hooks.followPendingRuntime", &[json!(lane.agent_id)])? {
            return Ok(true);
        }
        if follow_usage_limit && matches!(hold, None | Some("usage-limit")) && self.call_bool("hooks.followUsageLimit", &[json!(lane.agent_id)])? {
            return Ok(true);
        }
        if hold.is_some() {
            return Ok(false);
        }
        self.state.scheduled.insert(key);
        self.state.ready.push_back(lane.clone());
        Ok(false)
    }

    /// The hold chain of `scheduleLane` (`with_ready`) and of `drainLane` (without the readiness test).
    fn first_hold(&mut self, slots: &mut TurnSlots, lane: &Lane, schedule: bool) -> Res<Option<&'static str>> {
        if schedule && !self.call_bool("providers.isReady", &[])? {
            return Ok(Some("providers-not-ready"));
        }
        if self.state.draining.contains(&lane.key()) {
            return Ok(Some("drain-running"));
        }
        if let Some(hold) = self.held_by(lane)? {
            return Ok(Some(hold));
        }
        if !schedule
            && let Some(hold) = self.provider_hold(&lane.agent_id)? {
                return Ok(Some(hold));
            }
        Ok(self.held_by_machine(slots, lane)?.then_some("machine"))
    }

    /// The reactions to a hold that `scheduleLane` and `drainLane` share.
    fn after_hold(&mut self, lane: &Lane, hold: Option<&str>) -> Res<()> {
        match hold {
            Some("active-turn") => self.settle_stale_turn(lane)?,
            Some("pending-runtime") => {
                self.call("hooks.settleStaleTaskTurns", &[json!(lane.agent_id)])?;
            }
            Some("machine") => self.recover_idle_lane(lane)?,
            _ => {}
        }
        Ok(())
    }

    fn retry_slot_waiters(&mut self, slots: &mut TurnSlots) -> Res<()> {
        if self.state.waking || self.state.slot_waiters.is_empty() {
            return Ok(());
        }
        self.state.waking = true;
        let waiters = std::mem::take(&mut self.state.slot_waiters);
        let out = slots.round(self, |slots, ctx| {
            for key in &waiters {
                ctx.schedule_lane(slots, &Lane::of_key(key), true)?;
            }
            Ok(())
        });
        self.state.waking = false;
        self.finish(out)
    }

    /// `#drainLane(lane)` without the delivery start.
    fn drain_lane(&mut self, slots: &mut TurnSlots, lane: &Lane) -> Res<()> {
        if self.call_bool("hooks.isStopping", &[])? {
            return Ok(());
        }
        let key = lane.key();
        let hold = self.first_hold(slots, lane, false)?;
        if let Some(hold) = hold {
            self.report_hold(lane, hold)?;
            return self.after_hold(lane, Some(hold));
        }
        self.state.reported_holds.remove(&key);
        self.state.draining.insert(key.clone());
        let body = (|| -> Res<()> {
            if self.lane_turn_active(lane)? {
                return Ok(());
            }
            let context = self.call("mailbox.nextQueued", &[json!(lane.agent_id), lane.task_value()])?;
            if context.is_null() {
                self.recover_idle_lane(lane)?;
                if lane.task().is_none() {
                    self.call("hooks.startRequestedNewChat", &[json!(lane.agent_id)])?;
                }
                return Ok(());
            }
            self.drain_queued(slots, lane, context)
        })();
        // `Effect.ensuring`
        self.state.draining.remove(&key);
        let tail = self.drain_tail(slots, lane);
        body.and(tail)
    }

    /// The `ensuring` of `#drainLane`.
    fn drain_tail(&mut self, slots: &mut TurnSlots, lane: &Lane) -> Res<()> {
        let agent = lane.agent_id.as_str();
        if self.state.requeued_at_limit.remove(agent) || !self.call("mailbox.nextQueued", &[json!(agent)])?.is_null() {
            self.schedule_lane(slots, &Lane::main(agent), true)?;
        }
        self.schedule_side_lanes(slots, agent)?;
        self.retry_slot_waiters(slots)
    }
}

impl TurnSlotPorts for Ctx<'_> {
    fn limit(&mut self) -> Option<i64> {
        let out = self.call("memory.turnLimit", &[]).map(|v| v.as_i64());
        self.keep(out).flatten()
    }

    fn lanes(&mut self) -> Vec<String> {
        let out = (|| -> Res<Vec<String>> {
            let agents = self.call("store.list", &[])?;
            let mut keys = Vec::new();
            for agent in agents.as_array().cloned().unwrap_or_default() {
                for lane in self.lanes_of(agent["id"].as_str().unwrap_or(""))? {
                    keys.push(lane.key());
                }
            }
            Ok(keys)
        })();
        self.keep(out).unwrap_or_default()
    }

    fn is_running(&mut self, key: &str) -> bool {
        let lane = Lane::of_key(key);
        let out = (|| -> Res<bool> { Ok(self.lane_running(&lane)? || self.compaction_holds(&lane)?) })();
        self.keep(out).unwrap_or(false)
    }

    fn is_waiting(&mut self, key: &str) -> bool {
        let lane = Lane::of_key(key);
        let out = (|| -> Res<bool> {
            Ok(self.may_start_now(&lane)? && self.call_bool("memory.mayDrain", &[json!(lane.agent_id)])? && !self.call("mailbox.nextQueued", &[json!(lane.agent_id), lane.task_value()])?.is_null())
        })();
        self.keep(out).unwrap_or(false)
    }

    fn head(&mut self, key: &str) -> Option<Head> {
        let lane = Lane::of_key(key);
        let out = self.call("mailbox.nextQueued", &[json!(lane.agent_id), lane.task_value()]);
        let queued = self.keep(out)?;
        let delivery = queued.get("delivery").filter(|d| !d.is_null())?;
        Some(Head { person: gs(&delivery["sender"], "kind") == Some("user"), created_at: gs(delivery, "createdAt").unwrap_or("").to_string() })
    }
}

impl Ctx<'_> {
    /// Keeps the first failure of a turn-slot question; the question itself answers with its default.
    fn keep<T>(&mut self, out: Res<T>) -> Option<T> {
        match out {
            Ok(value) if self.failure.is_none() => Some(value),
            Ok(_) => None,
            Err(error) => {
                self.failure.get_or_insert(error);
                None
            }
        }
    }
}
