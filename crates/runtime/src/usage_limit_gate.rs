//! `UsageLimitGate` of `usage-limit-gate.ts` as a synchronous state machine with an injected clock.
//!
//! TS keeps the state in maps and arms real timers (`setTimeout`), starts usage reads in forked fibers and calls hooks
//! (`emit`, `emitRuntimeSnapshot`, `scheduleDrain`, `readUsage`, `held`, `released`). Here:
//! - time is `set_now(ms)` / `advance_to(ms)`; timers are entries of the gate and fire in `(due, creation order)` order;
//! - every hook call is an [`Effect`] returned by the method, in the order TS makes them; the caller applies them;
//! - `Effect::ReadUsage { id, .. }` starts a read; the caller answers with `read_done(id, usage)` (null = failed or none).
//!   Reads of the return hold have a 10 s timeout inside the gate, like `Effect.timeoutOrElse` in TS;
//! - the store is the `agents` list given with `set_agents` (TS calls `store.list()` at each use).
//!
//! Assumptions (same as the recorder): the hooks `held` and `released` finish at once; a read hook that fails counts as `null`.
//! Maps keep insertion order like JS `Map` (`limitedModels` / `failedModels` expose it).
//! Replayed against 55 random traces recorded from the real class under a fake clock (`tests/usage_gate.rs`).
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

const USAGE_LIMIT_RECHECK_MS: f64 = 15.0 * 60_000.0;
const RESET_GRACE_MS: f64 = 30_000.0;
const PROVIDER_FAILURE_HOLD_MS: f64 = 10.0 * 60_000.0;
const REFUSED_CREDENTIAL_HOLD_MAX_MS: f64 = 60.0 * 60_000.0;
const MAX_TIMER_MS: f64 = 2_147_483_647.0;
const RETURN_READ_TIMEOUT_MS: f64 = 10_000.0;
/// `INPUT_LIMITS.agents`.
const AGENTS_LIMIT: usize = 100;

#[derive(Debug, Clone, PartialEq)]
pub struct Agent {
    pub id: String,
    pub provider: String,
    /// `agentProviderAccount`: `None` for no account or the default account.
    pub account_id: Option<String>,
    pub model: String,
    /// `usageLimitReturn`: `(provider, model)`.
    pub usage_limit_return: Option<(String, String)>,
}

impl Agent {
    /// From the JSON of an agent record (`providerAccountId` "default" counts as no account).
    pub fn from_json(v: &Value) -> Agent {
        let text = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        let account = v.get("providerAccountId").and_then(Value::as_str).filter(|a| !a.is_empty() && *a != "default");
        let ret = v.get("usageLimitReturn").filter(|r| !r.is_null()).map(|r| {
            (r.get("provider").and_then(Value::as_str).unwrap_or("").to_string(), r.get("model").and_then(Value::as_str).unwrap_or("").to_string())
        });
        Agent { id: text("id"), provider: text("provider"), account_id: account.map(str::to_string), model: text("model"), usage_limit_return: ret }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct LimitKey {
    pub provider: String,
    pub account_id: Option<String>,
    pub model: String,
}

impl LimitKey {
    pub fn new(provider: &str, account_id: Option<&str>, model: &str) -> Self {
        LimitKey { provider: provider.into(), account_id: account_id.map(str::to_string), model: model.into() }
    }
    pub fn from_json(v: &Value) -> LimitKey {
        LimitKey {
            provider: v.get("provider").and_then(Value::as_str).unwrap_or("").into(),
            account_id: v.get("accountId").and_then(Value::as_str).map(str::to_string),
            model: v.get("model").and_then(Value::as_str).unwrap_or("").into(),
        }
    }
    pub fn key(&self) -> String {
        limit_key(&self.provider, self.account_id.as_deref(), &self.model)
    }
}

/// `limitKey`.
pub fn limit_key(provider: &str, account_id: Option<&str>, model: &str) -> String {
    format!("{provider}\u{0}{}\u{0}{model}", account_id.unwrap_or(""))
}

/// One hook call of the TS gate, in call order.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    EmitRuntimeSnapshot,
    ScheduleDrain(String),
    Held(Vec<String>),
    Released(LimitKey),
    /// `emit({ type: "usage-limit-reached", ... })`.
    UsageLimitReached { agent_id: String, provider: String, resets_at: Option<f64>, agent_count: usize },
    /// `readUsage(provider, model, accountId)`: answer with `read_done(id, ...)`.
    ReadUsage { id: u64, limit: LimitKey },
}

pub fn num(v: f64) -> Value {
    if v.is_finite() && v.fract() == 0.0 && v.abs() < 9_007_199_254_740_992.0 { json!(v as i64) } else { json!(v) }
}

impl Effect {
    /// The JSON shape used by the recorder (`h` = hook).
    pub fn to_json(&self) -> Value {
        match self {
            Effect::EmitRuntimeSnapshot => json!({ "h": "snapshot" }),
            Effect::ScheduleDrain(id) => json!({ "h": "drain", "agentId": id }),
            Effect::Held(ids) => json!({ "h": "held", "agentIds": ids }),
            Effect::Released(k) => json!({ "h": "released", "provider": k.provider, "accountId": k.account_id, "model": k.model }),
            Effect::UsageLimitReached { agent_id, provider, resets_at, agent_count } => json!({
                "h": "emit",
                "event": { "type": "usage-limit-reached", "agentId": agent_id, "provider": provider, "resetsAt": resets_at.map_or(Value::Null, num), "agentCount": agent_count }
            }),
            Effect::ReadUsage { id, limit } => json!({ "h": "read", "id": id, "provider": limit.provider, "model": limit.model, "accountId": limit.account_id }),
        }
    }
}

/// Insertion-ordered map (JS `Map`): `set` on an existing key keeps its place, `delete` then `set` moves to the end.
#[derive(Debug, Clone)]
struct OMap<V>(Vec<(String, V)>);

impl<V> OMap<V> {
    fn new() -> Self {
        OMap(Vec::new())
    }
    fn get(&self, k: &str) -> Option<&V> {
        self.0.iter().find(|(key, _)| key == k).map(|(_, v)| v)
    }
    fn get_mut(&mut self, k: &str) -> Option<&mut V> {
        self.0.iter_mut().find(|(key, _)| key == k).map(|(_, v)| v)
    }
    fn has(&self, k: &str) -> bool {
        self.get(k).is_some()
    }
    fn set(&mut self, k: &str, v: V) {
        match self.get_mut(k) {
            Some(slot) => *slot = v,
            None => self.0.push((k.to_string(), v)),
        }
    }
    fn remove(&mut self, k: &str) -> Option<V> {
        let i = self.0.iter().position(|(key, _)| key == k)?;
        Some(self.0.remove(i).1)
    }
    fn keys(&self) -> Vec<String> {
        self.0.iter().map(|(k, _)| k.clone()).collect()
    }
    fn clear(&mut self) {
        self.0.clear();
    }
}

type TimerId = u64;

#[derive(Debug, Clone)]
enum TimerKind {
    /// `#arm`: fire the limit with this identity.
    Limit { key: String, limit_id: u64 },
    /// `#armFailure`.
    Failure { key: String },
    /// the return hold's re-read.
    Hold { key: String, limit: LimitKey, hold_id: u64 },
    /// `Effect.timeoutOrElse` of a return read.
    ReadTimeout { read_id: u64 },
}

#[derive(Debug, Clone)]
struct Timer {
    id: TimerId,
    due: f64,
    kind: TimerKind,
}

#[derive(Debug, Clone)]
struct Limit {
    id: u64,
    key: LimitKey,
    resets_at: Option<f64>,
    reset_from_usage: bool,
    read_blind: bool,
    timer: Option<TimerId>,
}

#[derive(Debug, Clone)]
struct Failure {
    key: LimitKey,
    ends_at: f64,
    spent: bool,
    refused: bool,
    not_offered: bool,
    timer: TimerId,
}

#[derive(Debug, Clone)]
struct Refusal {
    count: i32,
    ends_at: f64,
}

#[derive(Debug, Clone)]
struct ReturnHold {
    id: u64,
    spent: bool,
    resets_at: Option<f64>,
    timer: Option<TimerId>,
}

#[derive(Debug, Clone)]
enum ReadKind {
    /// started by `reached`: afterwards announce if the limit is still the same.
    Reached { agent_id: String, limit_id: u64, key: String, named: Option<f64> },
    /// started by a limit timer.
    Fire { limit_id: u64, key: String, known: Option<f64>, named: Option<f64> },
    /// `confirmReturn`.
    Return { key: String, limit: LimitKey, hold_id: u64, timeout: TimerId },
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Reset {
    Num(f64),
    Null,
    Undefined,
}

pub struct UsageLimitGate {
    now: f64,
    agents: Vec<Agent>,
    limits: OMap<Limit>,
    announced: HashSet<String>,
    failures: OMap<Failure>,
    refusals: OMap<Refusal>,
    tries: HashMap<String, String>,
    read_released: OMap<f64>,
    seen: HashSet<String>,
    return_holds: OMap<ReturnHold>,
    timers: Vec<Timer>,
    next_timer: TimerId,
    next_object: u64,
    next_read: u64,
    reads: Vec<(u64, ReadKind)>,
    out: Vec<Effect>,
}

impl Default for UsageLimitGate {
    fn default() -> Self {
        Self::new()
    }
}

impl UsageLimitGate {
    pub fn new() -> Self {
        UsageLimitGate {
            now: 0.0,
            agents: Vec::new(),
            limits: OMap::new(),
            announced: HashSet::new(),
            failures: OMap::new(),
            refusals: OMap::new(),
            tries: HashMap::new(),
            read_released: OMap::new(),
            seen: HashSet::new(),
            return_holds: OMap::new(),
            timers: Vec::new(),
            next_timer: 0,
            next_object: 0,
            next_read: 0,
            reads: Vec::new(),
            out: Vec::new(),
        }
    }

    pub fn set_now(&mut self, ms: f64) {
        self.now = ms;
    }

    pub fn now(&self) -> f64 {
        self.now
    }

    /// What `store.list()` answers from now on.
    pub fn set_agents(&mut self, agents: Vec<Agent>) {
        self.agents = agents;
    }

    /// Due time of the next timer, if any (a driver with a real clock sleeps until then and calls `advance_to`).
    pub fn next_due(&self) -> Option<f64> {
        self.timers.iter().map(|t| t.due).fold(None, |a, d| Some(a.map_or(d, |a: f64| a.min(d))))
    }

    fn take(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.out)
    }

    fn agent(&self, id: &str) -> Option<&Agent> {
        self.agents.iter().find(|a| a.id == id)
    }

    fn agent_key(&self, id: &str, model: Option<&str>) -> Option<(String, LimitKey)> {
        let a = self.agent(id)?;
        let k = LimitKey { provider: a.provider.clone(), account_id: a.account_id.clone(), model: model.unwrap_or(&a.model).to_string() };
        Some((k.key(), k))
    }

    // ---- timers -----------------------------------------------------------------------------------------------
    fn set_timeout(&mut self, delay: f64, kind: TimerKind) -> TimerId {
        let delay = if (1.0..=MAX_TIMER_MS).contains(&delay) { delay } else { 1.0 };
        self.next_timer += 1;
        let id = self.next_timer;
        self.timers.push(Timer { id, due: self.now + delay, kind });
        id
    }

    fn clear_timeout(&mut self, id: Option<TimerId>) {
        if let Some(id) = id {
            self.timers.retain(|t| t.id != id);
        }
    }

    /// Move the clock to `to`, firing the timers that are due in order; returns all effects.
    pub fn advance_to(&mut self, to: f64) -> Vec<Effect> {
        loop {
            let next = self
                .timers
                .iter()
                .filter(|t| t.due <= to)
                .min_by(|a, b| a.due.partial_cmp(&b.due).unwrap_or(std::cmp::Ordering::Equal).then(a.id.cmp(&b.id)))
                .cloned();
            let Some(timer) = next else { break };
            self.timers.retain(|t| t.id != timer.id);
            self.now = self.now.max(timer.due);
            self.fire_timer(timer.kind);
        }
        self.now = to;
        self.take()
    }

    fn fire_timer(&mut self, kind: TimerKind) {
        match kind {
            TimerKind::Limit { key, limit_id } => self.fire(&key, limit_id),
            TimerKind::Failure { key } => {
                let again = self.failures.get(&key).filter(|f| f.ends_at > self.now).map(|f| f.ends_at);
                match again {
                    Some(ends_at) => {
                        let timer = self.arm_failure(&key, ends_at);
                        if let Some(f) = self.failures.get_mut(&key) {
                            f.timer = timer;
                        }
                    }
                    None => self.release_failure(&key),
                }
            }
            TimerKind::Hold { key, limit, hold_id } => self.read_return(&key, &limit, hold_id),
            TimerKind::ReadTimeout { read_id } => {
                if let Some(i) = self.reads.iter().position(|(id, _)| *id == read_id) {
                    let (_, kind) = self.reads.remove(i);
                    self.read_finished(kind, None);
                }
            }
        }
    }

    // ---- simple reads -------------------------------------------------------------------------------------------
    pub fn may_drain(&self, agent_id: &str) -> bool {
        match self.agent_key(agent_id, None) {
            None => true,
            Some((key, _)) => !self.limits.has(&key),
        }
    }

    pub fn retry(&mut self, agent_id: &str) {
        let Some((key, _)) = self.agent_key(agent_id, None) else { return };
        if self.limits.has(&key) {
            self.tries.insert(agent_id.to_string(), key);
        }
    }

    pub fn chosen(&mut self, agent_id: &str, limit: &LimitKey) {
        let key = limit.key();
        if self.failures.has(&key) && !self.limits.has(&key) {
            self.tries.insert(agent_id.to_string(), key);
        }
    }

    pub fn passes_over(&self, agent_id: &str) -> bool {
        match self.agent_key(agent_id, None) {
            None => false,
            Some((key, _)) => self.failures.has(&key) && self.tries.get(agent_id) != Some(&key),
        }
    }

    pub fn may_try(&self, agent_id: &str) -> bool {
        match self.agent_key(agent_id, None) {
            None => false,
            Some((key, _)) => self.tries.get(agent_id) == Some(&key),
        }
    }

    pub fn try_started(&mut self, agent_id: &str) {
        match self.agent_key(agent_id, None) {
            None => {
                self.tries.remove(agent_id);
            }
            Some((key, _)) => {
                if self.tries.get(agent_id) == Some(&key) {
                    self.tries.remove(agent_id);
                }
            }
        }
    }

    pub fn is_limited(&self, limit: &LimitKey) -> bool {
        let key = limit.key();
        self.limits.has(&key) || self.return_holds.get(&key).is_some_and(|h| h.spent)
    }

    /// When the reached limit of this model starts new (seconds), when it is held and the time is known.
    pub fn limit_reset(&self, limit: &LimitKey) -> Option<f64> {
        self.limits.get(&limit.key()).and_then(|held| held.resets_at)
    }

    pub fn return_pending(&self, limit: &LimitKey) -> bool {
        self.return_holds.get(&limit.key()).is_some_and(|h| !h.spent)
    }

    pub fn failure_key(&self, agent_id: &str, model: Option<&str>) -> Option<String> {
        self.agent_key(agent_id, model).map(|(k, _)| k)
    }

    pub fn is_failed(&self, limit: &LimitKey) -> bool {
        self.failures.has(&limit.key())
    }

    pub fn is_spent(&self, limit: &LimitKey) -> bool {
        self.failures.get(&limit.key()).is_some_and(|f| f.spent)
    }

    /// `backupWaitEnd`: seconds, or `None`.
    pub fn backup_wait_end(&self, backups: &[LimitKey]) -> Option<f64> {
        let now = self.now;
        let mut ends = Vec::new();
        for limit in backups {
            let key = limit.key();
            let reached = self.limits.get(&key);
            let failure = self.failures.get(&key);
            if reached.is_none() && failure.is_none() {
                continue;
            }
            let from_failure = failure.map_or(0.0, |f| f.ends_at);
            let from_limit = reached.map_or(0.0, |l| l.resets_at.unwrap_or(f64::INFINITY) * 1_000.0);
            let ends_at = from_failure.max(from_limit);
            if ends_at > now {
                ends.push(ends_at);
            }
        }
        if ends.is_empty() {
            return None;
        }
        let min = ends.into_iter().fold(now + PROVIDER_FAILURE_HOLD_MS, f64::min);
        Some((min / 1_000.0).ceil())
    }

    /// `limitedAgents`: `(agentId, resetsAt)`.
    pub fn limited_agents(&self) -> Vec<(String, Option<f64>)> {
        self.agents.iter().filter_map(|a| self.limits.get(&limit_key(&a.provider, a.account_id.as_deref(), &a.model)).map(|l| (a.id.clone(), l.resets_at))).collect()
    }

    pub fn limited_models(&self) -> Vec<LimitKey> {
        self.limits.0.iter().take(AGENTS_LIMIT).map(|(_, l)| l.key.clone()).collect()
    }

    pub fn failed_models(&self) -> Vec<LimitKey> {
        self.failures.0.iter().take(AGENTS_LIMIT).map(|(_, f)| f.key.clone()).collect()
    }

    // ---- return holds ---------------------------------------------------------------------------------------------
    /// `returnConfirmed`: true when the return was seen; otherwise starts the first read and answers false.
    pub fn return_confirmed(&mut self, limit: &LimitKey) -> (bool, Vec<Effect>) {
        let key = limit.key();
        if self.seen.contains(&key) {
            return (true, self.take());
        }
        if !self.return_holds.has(&key) {
            self.next_object += 1;
            let hold_id = self.next_object;
            self.return_holds.set(&key, ReturnHold { id: hold_id, spent: false, resets_at: None, timer: None });
            self.read_return(&key, limit, hold_id);
        }
        (false, self.take())
    }

    fn forget_return_hold(&mut self, key: &str) -> bool {
        self.seen.insert(key.to_string());
        let Some(hold) = self.return_holds.remove(key) else { return false };
        self.clear_timeout(hold.timer);
        true
    }

    fn wake_returning(&mut self, provider: &str, model: &str) {
        let ids: Vec<String> = self
            .agents
            .iter()
            .filter(|a| a.usage_limit_return.as_ref().is_some_and(|(p, m)| p == provider && m == model))
            .map(|a| a.id.clone())
            .collect();
        for id in ids {
            self.out.push(Effect::ScheduleDrain(id));
        }
    }

    fn held_agents(&self, limit: &LimitKey) -> Vec<String> {
        self.agents.iter().filter(|a| a.provider == limit.provider && a.account_id == limit.account_id && a.model == limit.model).map(|a| a.id.clone()).collect()
    }

    /// `#readReturn`: start `confirmReturn` (hold.timer = null, then the read with its 10 s timeout).
    fn read_return(&mut self, key: &str, limit: &LimitKey, hold_id: u64) {
        if let Some(h) = self.return_holds.get_mut(key).filter(|h| h.id == hold_id) {
            h.timer = None;
        }
        self.next_read += 1;
        let read_id = self.next_read;
        self.out.push(Effect::ReadUsage { id: read_id, limit: limit.clone() });
        let timeout = self.set_timeout(RETURN_READ_TIMEOUT_MS, TimerKind::ReadTimeout { read_id });
        self.reads.push((read_id, ReadKind::Return { key: key.to_string(), limit: limit.clone(), hold_id, timeout }));
    }

    // ---- failures -------------------------------------------------------------------------------------------------
    fn arm_failure(&mut self, key: &str, ends_at: f64) -> TimerId {
        let delay = MAX_TIMER_MS.min(ends_at - self.now);
        self.set_timeout(delay, TimerKind::Failure { key: key.to_string() })
    }

    // Kept as written (no behaviour change): `!(a < b)` is true when a side is NaN, `a >= b` is not.
    #[allow(clippy::neg_cmp_op_on_partial_ord)]
    fn refused_hold(&mut self, key: &str, held: bool) -> f64 {
        let now = self.now;
        let last = self.refusals.get(key).cloned();
        let count = match &last {
            Some(l) if !(l.ends_at + REFUSED_CREDENTIAL_HOLD_MAX_MS < now) => {
                if held {
                    l.count
                } else {
                    l.count + 1
                }
            }
            _ => 1,
        };
        let hold = REFUSED_CREDENTIAL_HOLD_MAX_MS.min(PROVIDER_FAILURE_HOLD_MS * 2f64.powi(count - 1));
        self.refusals.set(key, Refusal { count, ends_at: last.map_or(0.0, |l| l.ends_at).max(now + hold) });
        hold
    }

    /// `failed(agentId, model, resetDelayMs, spent, refused, notOffered)`.
    pub fn failed(&mut self, agent_id: &str, model: Option<&str>, reset_delay_ms: Option<f64>, spent: bool, refused: bool, not_offered: bool) -> Vec<Effect> {
        let Some((key, limit)) = self.agent_key(agent_id, model) else { return self.take() };
        let dropped = self.forget_return_hold(&key);
        if self.tries.get(agent_id) == Some(&key) {
            self.tries.remove(agent_id);
        }
        let previous = self.failures.get(&key).cloned();
        if let Some(p) = &previous {
            self.clear_timeout(Some(p.timer));
        }
        let base = if refused {
            let held = previous.as_ref().is_some_and(|p| p.refused && p.ends_at > self.now);
            self.refused_hold(&key, held)
        } else {
            PROVIDER_FAILURE_HOLD_MS
        };
        let hold = base.max(reset_delay_ms.unwrap_or(0.0) + RESET_GRACE_MS);
        let ends_at = if not_offered { f64::INFINITY } else { previous.as_ref().map_or(0.0, |p| p.ends_at).max(self.now + hold) };
        let timer = self.arm_failure(&key, ends_at);
        self.failures.set(
            &key,
            Failure {
                key: limit.clone(),
                ends_at,
                spent: spent || previous.as_ref().is_some_and(|p| p.spent),
                refused: refused || previous.as_ref().is_some_and(|p| p.refused),
                not_offered: not_offered || previous.as_ref().is_some_and(|p| p.not_offered),
                timer,
            },
        );
        if dropped {
            self.wake_returning(&limit.provider, &limit.model);
        }
        self.out.push(Effect::EmitRuntimeSnapshot);
        self.take()
    }

    pub fn not_offered(&mut self, agent_id: &str, model: Option<&str>) -> Vec<Effect> {
        self.failed(agent_id, model, None, false, false, true)
    }

    fn release_failure(&mut self, key: &str) {
        let Some(failure) = self.failures.remove(key) else { return };
        self.clear_timeout(Some(failure.timer));
        if !self.limits.has(key) {
            self.tries.retain(|_, v| v != key);
        }
        self.out.push(Effect::EmitRuntimeSnapshot);
        self.out.push(Effect::Released(failure.key));
    }

    // ---- limits ---------------------------------------------------------------------------------------------------
    /// `reached(agentId, resetsAt, model)`; `resets_at` in seconds.
    pub fn reached(&mut self, agent_id: &str, resets_at: Option<f64>, model: Option<&str>) -> Vec<Effect> {
        let Some((key, lk)) = self.agent_key(agent_id, model) else { return self.take() };
        let now = self.now;
        let dropped = self.forget_return_hold(&key);
        let mut limit = match self.limits.get(&key) {
            Some(l) => l.clone(),
            None => {
                self.next_object += 1;
                Limit { id: self.next_object, key: lk.clone(), resets_at: None, reset_from_usage: false, read_blind: false, timer: None }
            }
        };
        let future = |v: Option<f64>| v.filter(|v| v * 1_000.0 > now);
        let named = future(resets_at);
        limit.resets_at = named.or(future(limit.resets_at));
        if named.is_some() {
            limit.reset_from_usage = false;
        }
        let read_released = self.read_released.remove(&key);
        if named.is_some() && read_released.is_some_and(|r| r * 1_000.0 > now) {
            limit.read_blind = true;
        } else if limit.resets_at.is_none() {
            limit.read_blind = false;
        }
        self.limits.set(&key, limit);
        self.arm(&key);
        if dropped {
            self.wake_returning(&lk.provider, &lk.model);
        }
        let held = self.held_agents(&lk);
        self.out.push(Effect::Held(held));
        self.out.push(Effect::EmitRuntimeSnapshot);
        let limit = self.limits.get(&key).cloned().expect("just set");
        if limit.resets_at.is_some() {
            self.announce(agent_id, &limit);
            return self.take();
        }
        self.read_reset(&key, ReadAfter::Reached { agent_id: agent_id.to_string() });
        self.take()
    }

    fn announce(&mut self, agent_id: &str, limit: &Limit) {
        if self.announced.contains(&limit.key.provider) {
            return;
        }
        self.announced.insert(limit.key.provider.clone());
        let agent_count = self.held_agents(&limit.key).len();
        self.out.push(Effect::UsageLimitReached { agent_id: agent_id.to_string(), provider: limit.key.provider.clone(), resets_at: limit.resets_at, agent_count });
    }

    /// `#arm`.
    // Kept as written (clippy cleanup, no behaviour change): for a NaN delay `min(..).max(0.0)` gives the maximum, while
    // `clamp` would give NaN.
    #[allow(clippy::manual_clamp)]
    fn arm(&mut self, key: &str) {
        let Some(limit) = self.limits.get(key).cloned() else { return };
        self.clear_timeout(limit.timer);
        let until_reset = match limit.resets_at {
            None => USAGE_LIMIT_RECHECK_MS,
            Some(r) => r * 1_000.0 - self.now + RESET_GRACE_MS,
        };
        let delay = if limit.read_blind { until_reset } else { until_reset.min(USAGE_LIMIT_RECHECK_MS) };
        let timer = self.set_timeout(delay.min(MAX_TIMER_MS).max(0.0), TimerKind::Limit { key: key.to_string(), limit_id: limit.id });
        if let Some(l) = self.limits.get_mut(key) {
            l.timer = Some(timer);
        }
    }

    /// `#fire`.
    fn fire(&mut self, key: &str, limit_id: u64) {
        let Some(limit) = self.limits.get_mut(key).filter(|l| l.id == limit_id) else { return };
        limit.timer = None;
        let limit = limit.clone();
        if limit.resets_at.is_some_and(|r| r * 1_000.0 + RESET_GRACE_MS <= self.now) {
            self.release(key, true);
            return;
        }
        if limit.read_blind {
            self.arm(key);
            return;
        }
        let known = limit.resets_at;
        let named = if limit.reset_from_usage { None } else { known };
        self.read_reset(key, ReadAfter::Fire { known, named });
    }

    /// `#readReset`, first half: ask for the read.
    fn read_reset(&mut self, key: &str, after: ReadAfter) {
        let Some(limit) = self.limits.get(key).cloned() else { return };
        let named = if limit.reset_from_usage { None } else { limit.resets_at };
        self.next_read += 1;
        let id = self.next_read;
        self.out.push(Effect::ReadUsage { id, limit: limit.key.clone() });
        let kind = match after {
            ReadAfter::Reached { agent_id } => ReadKind::Reached { agent_id, limit_id: limit.id, key: key.to_string(), named },
            ReadAfter::Fire { known, named: n } => {
                let _ = n;
                ReadKind::Fire { limit_id: limit.id, key: key.to_string(), known, named }
            }
        };
        self.reads.push((id, kind));
    }

    /// `#readReset`, second half.
    fn read_reset_done(&mut self, key: &str, limit_id: u64, named: Option<f64>, usage: Option<&Value>) -> Reset {
        let Some(limit) = self.limits.get(key).filter(|l| l.id == limit_id).cloned() else { return Reset::Null };
        if limit.resets_at.is_some() && !limit.reset_from_usage && limit.resets_at != named {
            return Reset::Num(limit.resets_at.unwrap_or(0.0));
        }
        if !usage_has_window(usage) {
            return Reset::Undefined;
        }
        let Some(resets_at) = spent_window_reset(usage, self.now) else { return Reset::Null };
        if let Some(named) = named {
            self.arm(key);
            return Reset::Num(named);
        }
        let changed = limit.resets_at != Some(resets_at);
        if let Some(l) = self.limits.get_mut(key) {
            l.resets_at = Some(resets_at);
            l.reset_from_usage = true;
        }
        self.arm(key);
        if changed {
            self.out.push(Effect::EmitRuntimeSnapshot);
        }
        Reset::Num(resets_at)
    }

    fn release(&mut self, key: &str, reset: bool) {
        let Some(limit) = self.limits.remove(key) else { return };
        self.clear_timeout(limit.timer);
        self.tries.retain(|_, v| v != key);
        if reset && !self.limits.0.iter().any(|(_, o)| o.key.provider == limit.key.provider) {
            self.announced.remove(&limit.key.provider);
        }
        self.out.push(Effect::EmitRuntimeSnapshot);
        for id in self.held_agents(&limit.key) {
            self.out.push(Effect::ScheduleDrain(id));
        }
        self.out.push(Effect::Released(limit.key));
    }

    /// The answer of a read started by an `Effect::ReadUsage`. `usage` is the `AccountUsage` JSON, or `None` (null / failed).
    /// A read that was cancelled (dispose, timeout) is ignored.
    pub fn read_done(&mut self, id: u64, usage: Option<&Value>) -> Vec<Effect> {
        if let Some(i) = self.reads.iter().position(|(rid, _)| *rid == id) {
            let (_, kind) = self.reads.remove(i);
            if let ReadKind::Return { timeout, .. } = &kind {
                let timeout = *timeout;
                self.clear_timeout(Some(timeout));
            }
            self.read_finished(kind, usage);
        }
        self.take()
    }

    fn read_finished(&mut self, kind: ReadKind, usage: Option<&Value>) {
        match kind {
            ReadKind::Reached { agent_id, limit_id, key, named } => {
                self.read_reset_done(&key, limit_id, named, usage);
                if let Some(limit) = self.limits.get(&key).filter(|l| l.id == limit_id).cloned() {
                    self.announce(&agent_id, &limit);
                }
            }
            ReadKind::Fire { limit_id, key, known, named } => {
                let result = self.read_reset_done(&key, limit_id, named, usage);
                let Some(limit) = self.limits.get(&key).filter(|l| l.id == limit_id) else { return };
                if limit.timer.is_some() || matches!(result, Reset::Num(_)) {
                    return;
                }
                if result == Reset::Null || known.is_none() {
                    if let Some(named) = named {
                        self.read_released.set(&key, named);
                    }
                    self.release(&key, false);
                } else {
                    self.arm(&key);
                }
            }
            ReadKind::Return { key, limit, hold_id, .. } => self.confirm_return_done(&key, &limit, hold_id, usage),
        }
    }

    // Kept as written, see `arm`.
    #[allow(clippy::manual_clamp)]
    fn confirm_return_done(&mut self, key: &str, limit: &LimitKey, hold_id: u64, usage: Option<&Value>) {
        let Some(hold) = self.return_holds.get(key).filter(|h| h.id == hold_id).cloned() else { return };
        let resets_at = if usage_has_window(usage) { spent_window_reset(usage, self.now) } else { hold.resets_at };
        if let Some(resets_at) = resets_at.filter(|r| r * 1_000.0 + RESET_GRACE_MS > self.now) {
            let waited = !hold.spent;
            let until_reset = resets_at * 1_000.0 - self.now + RESET_GRACE_MS;
            let timer = self.set_timeout(until_reset.min(USAGE_LIMIT_RECHECK_MS).max(0.0), TimerKind::Hold { key: key.to_string(), limit: limit.clone(), hold_id });
            if let Some(h) = self.return_holds.get_mut(key) {
                h.spent = true;
                h.resets_at = Some(resets_at);
                h.timer = Some(timer);
            }
            if waited {
                self.wake_returning(&limit.provider, &limit.model);
            }
            return;
        }
        self.forget_return_hold(key);
        self.out.push(Effect::Released(limit.clone()));
    }

    // ---- outcomes -------------------------------------------------------------------------------------------------
    pub fn completed(&mut self, agent_id: &str, model: Option<&str>) -> Vec<Effect> {
        let Some((key, lk)) = self.agent_key(agent_id, model) else { return self.take() };
        self.read_released.remove(&key);
        self.refusals.remove(&key);
        if self.forget_return_hold(&key) {
            self.out.push(Effect::Released(lk.clone()));
        }
        if self.limits.has(&key) {
            self.release(&key, false);
        }
        if self.failures.has(&key) {
            self.release_failure(&key);
        }
        if !self.limits.0.iter().any(|(_, l)| l.key.provider == lk.provider) {
            self.announced.remove(&lk.provider);
        }
        self.take()
    }

    pub fn account_reset(&mut self, provider: &str, account_id: Option<&str>) -> Vec<Effect> {
        let account = limit_key(provider, account_id, "");
        for key in self.read_released.keys() {
            if key.starts_with(&account) {
                self.read_released.remove(&key);
            }
        }
        for key in self.return_holds.keys() {
            if key.starts_with(&account) && self.forget_return_hold(&key) {
                self.out.push(Effect::Released(LimitKey { provider: provider.into(), account_id: account_id.map(str::to_string), model: key[account.len()..].to_string() }));
            }
        }
        let matching: Vec<String> = self.limits.0.iter().filter(|(_, l)| l.key.provider == provider && l.key.account_id.as_deref() == account_id).map(|(k, _)| k.clone()).collect();
        for key in matching {
            self.release(&key, true);
        }
        self.take()
    }

    pub fn credential_changed(&mut self, provider: &str, account_id: Option<&str>) -> Vec<Effect> {
        let account = limit_key(provider, account_id, "");
        for key in self.refusals.keys() {
            if key.starts_with(&account) {
                self.refusals.remove(&key);
            }
        }
        let matching: Vec<String> = self.failures.0.iter().filter(|(k, f)| (f.refused || f.not_offered) && k.starts_with(&account)).map(|(k, _)| k.clone()).collect();
        for key in matching {
            self.release_failure(&key);
        }
        self.take()
    }

    pub fn dispose(&mut self) -> Vec<Effect> {
        self.limits.clear();
        self.failures.clear();
        self.refusals.clear();
        self.tries.clear();
        self.read_released.clear();
        self.return_holds.clear();
        self.seen.clear();
        self.announced.clear();
        // every timer of the gate is gone: limit, failure, hold timers, and the read timeouts of the interrupted fibers
        self.timers.clear();
        self.reads.clear();
        self.take()
    }
}

enum ReadAfter {
    Reached { agent_id: String },
    Fire { known: Option<f64>, named: Option<f64> },
}

fn usage_has_window(usage: Option<&Value>) -> bool {
    usage.and_then(|u| u.get("limits")).and_then(Value::as_array).is_some_and(|limits| {
        limits.iter().any(|l| ["primary", "secondary"].iter().any(|k| l.get(*k).is_some_and(|w| !w.is_null())))
    })
}

/// `spentWindowReset`: the latest reset (seconds) among windows that are spent and reset in the future.
fn spent_window_reset(usage: Option<&Value>, now_ms: f64) -> Option<f64> {
    let now = now_ms / 1_000.0;
    let mut latest: Option<f64> = None;
    for limit in usage?.get("limits")?.as_array()? {
        for name in ["primary", "secondary"] {
            let Some(window) = limit.get(name).filter(|w| !w.is_null()) else { continue };
            let used = window.get("usedPercent").and_then(Value::as_f64).unwrap_or(0.0);
            let Some(resets_at) = window.get("resetsAt").and_then(Value::as_f64) else { continue };
            if used < 100.0 || resets_at <= now {
                continue;
            }
            latest = Some(latest.unwrap_or(resets_at).max(resets_at));
        }
    }
    latest
}

/// `runtime:usageLimitGate.<name>`: one JSON entry for the gate owned by the service. Every call may carry `agents`
/// (what `store.list()` answers) and `now` (ms); the answer is `{ effects, result }` with the hook calls to apply.
/// Names: failed, notOffered, reached, completed, accountReset, credentialChanged, retry, chosen, tryStarted,
/// returnConfirmed, advance, readDone, dispose, and the reads mayDrain, passesOver, mayTry, isLimited, returnPending,
/// isFailed, isSpent, failureKey, backupWaitEnd, limitedAgents, limitedModels, failedModels.
pub fn call(gate: &mut UsageLimitGate, name: &str, p: &Value) -> Option<Result<Value, crate::service::ServiceError>> {
    if let Some(list) = p.get("agents").and_then(Value::as_array) {
        gate.set_agents(list.iter().map(Agent::from_json).collect());
    }
    if let Some(now) = p.get("now").and_then(Value::as_f64) {
        gate.set_now(now);
    }
    let agent = p.get("agentId").and_then(Value::as_str).unwrap_or("");
    let model = p.get("model").and_then(Value::as_str);
    let account = p.get("accountId").and_then(Value::as_str);
    let provider = p.get("provider").and_then(Value::as_str).unwrap_or("");
    let limit = || LimitKey::from_json(p.get("limit").unwrap_or(&Value::Null));
    let done = |effects: Vec<Effect>, result: Value| Some(Ok(json!({ "effects": effects.iter().map(Effect::to_json).collect::<Vec<_>>(), "result": result })));
    let read = |result: Value| Some(Ok(json!({ "effects": [], "result": result })));
    match name {
        "failed" => done(gate.failed(agent, model, p.get("resetDelayMs").and_then(Value::as_f64), p.get("spent").and_then(Value::as_bool).unwrap_or(false), p.get("refused").and_then(Value::as_bool).unwrap_or(false), p.get("notOffered").and_then(Value::as_bool).unwrap_or(false)), Value::Null),
        "notOffered" => done(gate.not_offered(agent, model), Value::Null),
        "reached" => done(gate.reached(agent, p.get("resetsAt").and_then(Value::as_f64), model), Value::Null),
        "completed" => done(gate.completed(agent, model), Value::Null),
        "accountReset" => done(gate.account_reset(provider, account), Value::Null),
        "credentialChanged" => done(gate.credential_changed(provider, account), Value::Null),
        "retry" => {
            gate.retry(agent);
            read(Value::Null)
        }
        "chosen" => {
            gate.chosen(agent, &limit());
            read(Value::Null)
        }
        "tryStarted" => {
            gate.try_started(agent);
            read(Value::Null)
        }
        "returnConfirmed" => {
            let (confirmed, effects) = gate.return_confirmed(&limit());
            done(effects, json!(confirmed))
        }
        "advance" => done(gate.advance_to(p.get("to").and_then(Value::as_f64).unwrap_or(gate.now())), Value::Null),
        "readDone" => {
            let usage = p.get("usage").filter(|u| !u.is_null());
            done(gate.read_done(p.get("id").and_then(Value::as_u64).unwrap_or(0), usage), Value::Null)
        }
        "dispose" => done(gate.dispose(), Value::Null),
        "mayDrain" => read(json!(gate.may_drain(agent))),
        "passesOver" => read(json!(gate.passes_over(agent))),
        "mayTry" => read(json!(gate.may_try(agent))),
        "isLimited" => read(json!(gate.is_limited(&limit()))),
        "returnPending" => read(json!(gate.return_pending(&limit()))),
        "isFailed" => read(json!(gate.is_failed(&limit()))),
        "isSpent" => read(json!(gate.is_spent(&limit()))),
        "failureKey" => read(json!(gate.failure_key(agent, model))),
        "backupWaitEnd" => {
            let list: Vec<LimitKey> = p.get("backups").and_then(Value::as_array).map(|a| a.iter().map(LimitKey::from_json).collect()).unwrap_or_default();
            read(gate.backup_wait_end(&list).map_or(Value::Null, num))
        }
        "limitedAgents" => read(Value::Array(gate.limited_agents().into_iter().map(|(id, at)| json!({ "agentId": id, "resetsAt": at.map_or(Value::Null, num) })).collect())),
        "limitedModels" | "failedModels" => {
            let list = if name == "limitedModels" { gate.limited_models() } else { gate.failed_models() };
            read(Value::Array(list.into_iter().map(|k| json!({ "provider": k.provider, "model": k.model, "accountId": k.account_id })).collect()))
        }
        _ => None,
    }
}
