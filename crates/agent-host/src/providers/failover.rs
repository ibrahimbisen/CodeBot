//! The model failover of `AgentService` (`src/backend/agent-service.ts`): the backup models of an agent at a usage
//! limit (`#usageLimitBackup`, `#readyBackup`, `#backupReadyAt`, `#backupsAtLimit`, `#mayContinueStoppedWork`), the
//! account pool checks (`#poolBackup`, `#poolHasOtherAccount`, `#pooled`) and the model readiness they share
//! (`#usageLimitReady`, `#modelChoiceReady`). The turn engine asks them through the `hooks.*` ports of
//! [`super::ports::register_ports`].
//!
//! Sources that other modules keep: the usage-limit gate (`host.usage_limits()`), the person accounts
//! (`personPoolOn`), the provider account pools ([`super::accounts`]) and the folder lock of the agent or its project
//! ([`crate::engine_routes::workspace::lock_enforced`]).
//!
//! Each function runs on the agent thread.
use crate::host::AgentHost;
use codebot_runtime::usage_limit_gate::LimitKey;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// `POOL_READ_INTERVAL_MS`.
pub const POOL_READ_INTERVAL_MS: f64 = 4.0 * 60_000.0;

/// `MODEL_SWITCH_ITEM_TYPES["haiku-skipped"]`.
pub const HAIKU_SKIPPED_ITEM_TYPE: &str = "model-switch:haiku-skipped";

/// The private fields of `AgentService` that the failover keeps (held by the provider runtime of the host).
#[derive(Debug, Default)]
pub struct FailoverState {
    /// `#poolReads`: when the usage of each pool was last read (`Date.now()`).
    pool_reads: HashMap<String, f64>,
    /// `#poolReading`: the pools whose usage is being read.
    pool_reading: HashSet<String>,
    /// `#haikuSkipped`: `JSON.stringify([agentId, provider, model])` of the agents that were told that only Haiku
    /// backups are left.
    haiku_skipped: HashSet<String>,
}

/// `DEFAULT_PROVIDER_ACCOUNT_ID`.
pub const DEFAULT_PROVIDER_ACCOUNT_ID: &str = "default";
/// `CLAUDE_API_KEY_ACCOUNT_ID`.
pub const CLAUDE_API_KEY_ACCOUNT_ID: &str = "a0000000000000001";

/// The host's usage-limit gate.
fn gate(host: &AgentHost) -> &crate::usage_limits::UsageLimits {
    host.usage_limits()
}

fn text<'a>(record: &'a Value, key: &str) -> Option<&'a str> {
    record.get(key).and_then(Value::as_str)
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|n| n != 0.0 && !n.is_nan()),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(_) | Value::Object(_)) => true,
    }
}

/// `store.get(agentId)`.
fn agent_of(host: &AgentHost, agent_id: &str) -> Option<Value> {
    host.store().ok()?.get(agent_id).map(Value::Object)
}

/// `agentModelChoice(agent)`: `{ provider, model, providerAccountId? }` (the account only when it is set).
pub fn agent_model_choice(agent: &Value) -> Value {
    let mut choice = Map::new();
    choice.insert("provider".into(), agent.get("provider").cloned().unwrap_or(Value::Null));
    choice.insert("model".into(), agent.get("model").cloned().unwrap_or(Value::Null));
    if let Some(account) = agent.get("providerAccountId").filter(|account| truthy(Some(account))) {
        choice.insert("providerAccountId".into(), account.clone());
    }
    Value::Object(choice)
}

/// `choice.providerAccountId ?? DEFAULT_PROVIDER_ACCOUNT_ID`.
fn account_or_default(choice: &Value) -> String {
    match choice.get("providerAccountId") {
        None | Some(Value::Null) => DEFAULT_PROVIDER_ACCOUNT_ID.to_string(),
        Some(Value::String(account)) => account.clone(),
        Some(other) => other.to_string(),
    }
}

/// `agentProviderAccount(choice)`: the account, unless it is empty or the default one.
fn provider_account(choice: &Value) -> Option<String> {
    text(choice, "providerAccountId").filter(|account| !account.is_empty() && *account != DEFAULT_PROVIDER_ACCOUNT_ID).map(str::to_string)
}

/// `sameAgentModelChoice(left, right)`.
pub fn same_model_choice(left: &Value, right: &Value) -> bool {
    left.get("provider") == right.get("provider")
        && left.get("model") == right.get("model")
        && account_or_default(left) == account_or_default(right)
}

/// `usageLimitOf(choice)`.
pub fn usage_limit_of(choice: &Value) -> LimitKey {
    LimitKey::new(
        text(choice, "provider").unwrap_or_default(),
        provider_account(choice).as_deref(),
        text(choice, "model").unwrap_or_default(),
    )
}

/// `isHaikuModel(model)`: `/(?:^|[^a-z])haiku(?:[^a-z]|$)/i` on the id after the first `/`.
pub fn is_haiku_model(model: &str) -> bool {
    let id = match model.find('/') {
        Some(slash) => &model[slash + 1..],
        None => model,
    };
    let lower: Vec<char> = id.chars().map(|c| if c.is_ascii() { c.to_ascii_lowercase() } else { c }).collect();
    let word: Vec<char> = "haiku".chars().collect();
    (0..lower.len()).any(|start| {
        lower[start..].starts_with(&word)
            && (start == 0 || !lower[start - 1].is_ascii_lowercase())
            && lower.get(start + word.len()).is_none_or(|next| !next.is_ascii_lowercase())
    })
}

/// `workspaceOnlyUnavailable(provider)`: the provider needs a confined process and this computer cannot confine one.
pub fn workspace_only_unavailable(provider: &str) -> bool {
    crate::status::workspace_only_unavailable(provider)
}

/// The provider cannot hold the folder lock of the agent or its project on this computer.
fn cannot_hold_lock(host: &AgentHost, agent: &Value, choice: &Value) -> bool {
    crate::engine_routes::workspace::lock_enforced(host, agent)
        && workspace_only_unavailable(text(choice, "provider").unwrap_or_default())
}

/// `#agentModels(choice)`: the available models and the models of the choice's account.
pub fn agent_models(host: &AgentHost, choice: &Value) -> Vec<Value> {
    let mut models = crate::status::list_models(host);
    let provider = text(choice, "provider").unwrap_or_default();
    let own: Vec<Value> = host
        .providers()
        .account_models(provider, text(choice, "providerAccountId"))
        .into_iter()
        .filter(|option| {
            !models.iter().any(|model| model.get("provider") == option.get("provider") && model.get("id") == option.get("id"))
        })
        .collect();
    models.extend(own);
    models
}

/// `#modelChoiceReady(choice)`: the provider is on, available and signed in to the account, and lists the model.
pub fn model_choice_ready(host: &AgentHost, choice: &Value) -> bool {
    let provider = text(choice, "provider").unwrap_or_default();
    let account = account_or_default(choice);
    let status = host.providers().status();
    let Some(row) = status
        .get("providers")
        .and_then(Value::as_array)
        .and_then(|rows| rows.iter().find(|row| text(row, "id") == Some(provider)))
    else {
        return false;
    };
    if row.get("off") == Some(&Value::Bool(true)) || text(row, "state") != Some("available") {
        return false;
    }
    let signed_in = match row.get("accounts") {
        None => account == DEFAULT_PROVIDER_ACCOUNT_ID,
        Some(Value::Array(accounts)) => accounts
            .iter()
            .any(|entry| text(entry, "id") == Some(account.as_str()) && text(entry, "state") == Some("connected")),
        Some(_) => false,
    };
    signed_in
        && agent_models(host, choice)
            .iter()
            .any(|model| model.get("provider") == choice.get("provider") && model.get("id") == choice.get("model"))
}

/// `#usageLimitReady(choice)`.
pub fn usage_limit_ready(host: &AgentHost, choice: &Value) -> bool {
    let limit = usage_limit_of(choice);
    let gate = gate(host);
    model_choice_ready(host, choice) && !gate.is_limited(&limit) && !gate.is_failed(&limit)
}

pub(crate) fn backup_order(agent: &Value) -> Vec<Value> {
    agent
        .get("backupModels")
        .and_then(|backups| backups.get("order"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn automatic(agent: &Value) -> bool {
    truthy(agent.get("backupModels").and_then(|backups| backups.get("automatic")))
}

/// `#readyBackup(agent, order)`.
pub(crate) fn ready_backup(host: &AgentHost, agent: &Value, order: &[Value]) -> Option<Value> {
    let current = agent_model_choice(agent);
    order
        .iter()
        .find(|choice| {
            !same_model_choice(choice, &current)
                && usage_limit_ready(host, choice)
                && !cannot_hold_lock(host, agent, choice)
        })
        .cloned()
}

/// `#usageLimitBackup(agentId, startedWork)`: the first ready backup model that is no Haiku model.
pub fn usage_limit_backup(host: &AgentHost, agent_id: &str, started_work: bool) -> Option<Value> {
    let agent = agent_of(host, agent_id)?;
    let backups = agent.get("backupModels").filter(|backups| truthy(Some(backups)))?;
    if !truthy(backups.get("automatic")) && !started_work {
        return None;
    }
    let order: Vec<Value> = backup_order(&agent)
        .into_iter()
        .filter(|choice| !is_haiku_model(text(choice, "model").unwrap_or_default()))
        .collect();
    ready_backup(host, &agent, &order)
}

fn person_pool_on(agent_id: &str, provider: &str) -> Option<bool> {
    crate::providers::person_accounts::person_pool_on(agent_of_id(agent_id), provider)
}

fn agent_of_id(agent_id: &str) -> Option<&str> {
    Some(agent_id).filter(|id| !id.is_empty())
}

/// `#pooled(choice, agentId)`: `personPoolOn(agentId, provider) ?? accountPool(provider) !== null`.
pub fn pooled(host: &AgentHost, choice: &Value, agent_id: &str) -> bool {
    let provider = text(choice, "provider").unwrap_or_default();
    if provider == "claude" && text(choice, "providerAccountId") == Some(CLAUDE_API_KEY_ACCOUNT_ID) {
        return false;
    }
    person_pool_on(agent_id, provider).unwrap_or_else(|| host.providers().account_pool(provider).is_some())
}

/// The accounts of the agent's pool, also those that are held at a limit, with the windows that count for the model.
fn pool_readings(host: &AgentHost, provider: &str, model: Option<&str>, agent_id: &str) -> Vec<(String, Option<Value>)> {
    let agent = agent_of_id(agent_id);
    let personal = person_pool_on(agent_id, provider) == Some(true);
    host.providers()
        .pool_readings(provider, model, personal)
        .into_iter()
        .filter(|(account, _)| crate::providers::person_accounts::account_allowed(agent, Some(account)))
        .filter(|(account, _)| agent.is_none_or(|agent| crate::providers::project_use::account_on(agent, provider, account)))
        .collect()
}

fn ready_pool_readings(host: &AgentHost, provider: &str, model: Option<&str>, agent_id: &str) -> Vec<(String, Option<Value>)> {
    pool_readings(host, provider, model, agent_id)
        .into_iter()
        .filter(|(account, _)| {
            let Some(model) = model else { return true };
            let mut choice = json!({ "provider": provider, "model": model });
            if account != DEFAULT_PROVIDER_ACCOUNT_ID {
                choice["providerAccountId"] = json!(account);
            }
            usage_limit_ready(host, &choice)
        })
        .collect()
}

fn ready_pool_members(host: &AgentHost, provider: &str, model: Option<&str>, agent_id: &str) -> Vec<String> {
    ready_pool_readings(host, provider, model, agent_id).into_iter().map(|(account, _)| account).collect()
}

const SHORT_WINDOW_MINUTES: f64 = 24.0 * 60.0;
const SAME_RESET_SECONDS: f64 = 10.0 * 60.0;

fn windows_of(reading: &Option<Value>) -> Vec<Value> {
    let Some(reading) = reading else { return Vec::new() };
    ["primary", "secondary"].iter().filter_map(|key| reading.get(*key).filter(|window| window.is_object()).cloned()).collect()
}

fn window_number(window: &Value, key: &str) -> Option<f64> {
    window.get(key).and_then(Value::as_f64)
}

fn buffer_percent(window: &Value) -> f64 {
    match window_number(window, "windowDurationMins") {
        None => 10.0,
        Some(minutes) if minutes <= SHORT_WINDOW_MINUTES => 15.0,
        Some(_) => 5.0,
    }
}

fn used_now(window: &Value, now: f64) -> f64 {
    match window_number(window, "resetsAt") {
        Some(resets) if resets <= now => 0.0,
        _ => window_number(window, "usedPercent").unwrap_or(0.0),
    }
}

fn usable(reading: &Option<Value>, now: f64) -> bool {
    windows_of(reading).iter().all(|window| used_now(window, now) < 100.0 - buffer_percent(window))
}

fn longest_reset(reading: &Option<Value>, now: f64) -> Option<f64> {
    let mut longest: Option<Value> = None;
    for window in windows_of(reading) {
        let Some(resets) = window_number(&window, "resetsAt") else { continue };
        if resets <= now {
            continue;
        }
        let duration = window_number(&window, "windowDurationMins").unwrap_or(0.0);
        if longest.as_ref().is_none_or(|best| duration > window_number(best, "windowDurationMins").unwrap_or(0.0)) {
            longest = Some(window);
        }
    }
    longest.and_then(|window| window_number(&window, "resetsAt"))
}

pub fn pick_pool_account(candidates: &[(String, Option<Value>)], current: Option<&str>, now: f64, open_only: bool) -> Option<String> {
    if candidates.is_empty() {
        return None;
    }
    let open: Vec<&(String, Option<Value>)> = candidates.iter().filter(|(_, reading)| usable(reading, now)).collect();
    if open.is_empty() {
        if open_only {
            return None;
        }
        let most_left = |reading: &Option<Value>| windows_of(reading).iter().map(|window| used_now(window, now)).fold(0.0, f64::max);
        let mut best = &candidates[0];
        for candidate in &candidates[1..] {
            let (left, right) = (most_left(&candidate.1), most_left(&best.1));
            if left < right || (left == right && Some(candidate.0.as_str()) == current) {
                best = candidate;
            }
        }
        return Some(best.0.clone());
    }
    let rank = |reading: &Option<Value>| longest_reset(reading, now).unwrap_or(f64::INFINITY);
    let mut best = open[0];
    for candidate in &open[1..] {
        let (candidate_rank, best_rank) = (rank(&candidate.1), rank(&best.1));
        let difference = candidate_rank - best_rank;
        if candidate_rank == best_rank || difference.abs() < SAME_RESET_SECONDS {
            if Some(candidate.0.as_str()) == current {
                best = candidate;
            }
            continue;
        }
        if difference < 0.0 {
            best = candidate;
        }
    }
    Some(best.0.clone())
}

/// The set order of the agent's pool. `None`: the pool keeps its rule without an order (no order is set, or the agent
/// pools the accounts of its own person, which have no order).
fn order_of(host: &AgentHost, provider: &str, agent_id: &str) -> Option<Vec<String>> {
    if person_pool_on(agent_id, provider) == Some(true) {
        return None;
    }
    host.providers().account_pool(provider)?;
    host.providers().pool_order(provider)
}

const ALL_MODELS_GROUP: &str = "All models";

/// The windows of a reading that count for `model`: those of all models and of the model's own group (Fable, for
/// example), else the windows of the limit.
fn windows_for(reading: &Value, model: Option<&str>) -> Vec<Value> {
    let lower = model.unwrap_or_default().to_lowercase();
    let applies = |group: &&Value| {
        let name = text(group, "name").unwrap_or_default();
        let listed = group.get("models").and_then(Value::as_array);
        name == ALL_MODELS_GROUP
            || model.is_some_and(|model| listed.is_some_and(|models| models.iter().any(|entry| entry.as_str() == Some(model))))
            || (listed.is_none_or(Vec::is_empty) && !name.is_empty() && lower.contains(&name.to_lowercase()))
    };
    let windows = |limit: &Value| {
        ["primary", "secondary"].iter().filter_map(|key| limit.get(*key).filter(|window| window.is_object()).cloned()).collect::<Vec<_>>()
    };
    let grouped: Vec<Value> =
        reading.get("groups").and_then(Value::as_array).into_iter().flatten().filter(applies).flat_map(windows).collect();
    if grouped.is_empty() { windows(reading) } else { grouped }
}

/// When the last used-up window of the reading starts new (seconds); `None` while nothing in it is used up. A limit
/// counts as used up at 100%: the turn that hits it goes on with the next account. A provider whose limit errors are
/// not always recognized keeps the room of the rule without an order, so that no turn ends there.
pub(crate) fn used_up_until(provider: &str, model: Option<&str>, reading: &Option<Value>, now: f64) -> Option<f64> {
    let reading = reading.as_ref()?;
    windows_for(reading, model)
        .iter()
        .filter(|window| {
            let room = if provider == "antigravity" { buffer_percent(window) } else { 0.0 };
            used_now(window, now) >= 100.0 - room
        })
        .map(|window| window_number(window, "resetsAt").unwrap_or(f64::INFINITY))
        .reduce(f64::max)
}

/// The first account in the order that still has room for the model. With none, the account in use (else the first in
/// the order) is tried, as a reading can be old; `open_only` gives `None` then.
pub fn pick_ordered_account(
    candidates: &[(String, Option<Value>)],
    order: &[String],
    provider: &str,
    model: Option<&str>,
    current: Option<&str>,
    now: f64,
    open_only: bool,
) -> Option<String> {
    let rank = |account: &str| order.iter().position(|listed| listed == account).unwrap_or(usize::MAX);
    let mut sorted: Vec<&(String, Option<Value>)> = candidates.iter().collect();
    sorted.sort_by_key(|(account, _)| rank(account));
    if let Some((account, _)) = sorted.iter().find(|(_, reading)| used_up_until(provider, model, reading, now).is_none()) {
        return Some(account.clone());
    }
    if open_only {
        return None;
    }
    let stays = sorted.iter().find(|(account, _)| Some(account.as_str()) == current);
    stays.or(sorted.first()).map(|(account, _)| account.clone())
}

/// The earliest time at which an account of the agent's ordered pool has room for its model again, while the agent is
/// held at a limit. `None` without an order, or when no account names a time.
pub fn first_pool_reset(host: &AgentHost, agent_id: &str) -> Option<f64> {
    let agent = agent_of(host, agent_id)?;
    if !moves_in_pool(host, &agent, agent_id) {
        return None;
    }
    let choice = agent_model_choice(&agent);
    let provider = text(&choice, "provider").unwrap_or_default();
    let model = text(&choice, "model");
    order_of(host, provider, agent_id)?;
    let now = codebot_db::schema::now_millis() as f64 / 1000.0;
    pool_readings(host, provider, model, agent_id)
        .iter()
        .filter_map(|(account, reading)| {
            let account = Some(account.as_str()).filter(|account| *account != DEFAULT_PROVIDER_ACCOUNT_ID);
            let limit = LimitKey::new(provider, account, model.unwrap_or_default());
            let held = gate(host).limit_reset(&limit);
            let read = used_up_until(provider, model, reading, now).filter(|resets| resets.is_finite());
            held.into_iter().chain(read).reduce(f64::max).filter(|resets| *resets > now)
        })
        .reduce(f64::min)
}

pub fn pool_pick(
    host: &AgentHost,
    provider: &str,
    model: Option<&str>,
    current: Option<&str>,
    open_only: bool,
    agent_id: &str,
) -> Option<String> {
    let now = codebot_db::schema::now_millis() as f64 / 1000.0;
    let members = crate::providers::person_accounts::rule_candidates(
        agent_of_id(agent_id),
        provider,
        &ready_pool_readings(host, provider, model, agent_id),
        now,
    );
    match order_of(host, provider, agent_id) {
        Some(order) => pick_ordered_account(&members, &order, provider, model, current, now, open_only),
        None => pick_pool_account(&members, current, now, open_only),
    }
}

/// The account of the pool on which an agent waits that would go on with a paid one: the person pays for each request of
/// its account and did not add it to the pool, and no account of the pool has room. The first one of the pool, also
/// when it is not connected: its turn then says what is wrong. `None` when the pool has no other account.
pub fn account_to_wait_on(host: &AgentHost, provider: &str, model: Option<&str>, current: &str, agent_id: &str) -> Option<String> {
    let runtime = host.providers();
    if !runtime.is_paid_and_not_in_pool(provider, current) {
        return None;
    }
    let order = order_of(host, provider, agent_id).unwrap_or_default();
    let place = |account: &String| order.iter().position(|listed| listed == account).unwrap_or(usize::MAX);
    let connected = pool_readings(host, provider, model, agent_id).into_iter().map(|(account, _)| account);
    connected.min_by_key(place).or_else(|| {
        if person_pool_on(agent_id, provider) == Some(true) {
            return None;
        }
        let agent = agent_of_id(agent_id);
        runtime.unready_pool_accounts(provider).into_iter().find(|account| {
            crate::providers::person_accounts::account_allowed(agent, Some(account))
                && agent.is_none_or(|agent| crate::providers::project_use::account_on(agent, provider, account))
        })
    })
}

/// `#keepsPinnedAccount(agent)`.
pub fn keeps_pinned_account(host: &AgentHost, agent: &Value) -> bool {
    let choice = agent_model_choice(agent);
    text(agent, "pinnedAccountId") == Some(account_or_default(&choice).as_str()) && usage_limit_ready(host, &choice)
}

/// `#movesInPool(agent)`.
pub fn moves_in_pool(host: &AgentHost, agent: &Value, agent_id: &str) -> bool {
    pooled(host, &agent_model_choice(agent), agent_id) && !keeps_pinned_account(host, agent)
}

/// `#poolBackup(agentId)`: another ready account of the agent's pool.
pub fn pool_backup(host: &AgentHost, agent_id: &str) -> bool {
    let Some(agent) = agent_of(host, agent_id) else { return false };
    if !moves_in_pool(host, &agent, agent_id) {
        return false;
    }
    let choice = agent_model_choice(&agent);
    let current = account_or_default(&choice);
    let provider = text(&choice, "provider").unwrap_or_default();
    let model = text(&choice, "model");
    if pool_pick(host, provider, model, Some(&current), false, agent_id).is_some_and(|pick| pick != current) {
        return true;
    }
    // With an order the pick can still be the account in use, whose last reading is older than the limit that the
    // running turn just hit. Another account with room takes that turn.
    let now = codebot_db::schema::now_millis() as f64 / 1000.0;
    order_of(host, provider, agent_id).is_some()
        && ready_pool_readings(host, provider, model, agent_id)
            .iter()
            .any(|(account, reading)| *account != current && used_up_until(provider, model, reading, now).is_none())
}

/// `#poolHasOtherAccount(agentId)`.
pub fn pool_has_other_account(host: &AgentHost, agent_id: &str) -> bool {
    let Some(agent) = agent_of(host, agent_id) else { return false };
    let choice = agent_model_choice(&agent);
    if !pooled(host, &choice, agent_id) {
        return false;
    }
    let current = account_or_default(&choice);
    let provider = text(&choice, "provider").unwrap_or_default();
    ready_pool_members(host, provider, text(&choice, "model"), agent_id).iter().any(|member| *member != current)
}

/// `#mayFailOver(agentId)`.
pub fn may_fail_over(host: &AgentHost, agent_id: &str) -> bool {
    usage_limit_backup(host, agent_id, false).is_some() || pool_backup(host, agent_id)
}

/// `#waitsForLimit(agentId)`.
pub fn waits_for_limit(host: &AgentHost, agent_id: &str) -> bool {
    !may_fail_over(host, agent_id)
}

/// `#backupReadyAt(agentId)`: when the first automatic backup (or the model to return to) is free again.
pub fn backup_ready_at(host: &AgentHost, agent_id: &str) -> Option<f64> {
    let agent = agent_of(host, agent_id)?;
    if !automatic(&agent) || may_fail_over(host, agent_id) {
        return None;
    }
    let current = agent_model_choice(&agent);
    let return_to = agent.get("usageLimitReturn").filter(|choice| truthy(Some(choice))).cloned();
    let mut order = backup_order(&agent);
    let return_index = return_to.map(|choice| {
        order.push(choice);
        order.len() - 1
    });
    let limits: Vec<LimitKey> = order
        .iter()
        .enumerate()
        .filter(|(index, choice)| {
            !same_model_choice(choice, &current)
                && (Some(*index) == return_index || !is_haiku_model(text(choice, "model").unwrap_or_default()))
                && model_choice_ready(host, choice)
                && !cannot_hold_lock(host, &agent, choice)
        })
        .map(|(_, choice)| usage_limit_of(choice))
        .collect();
    gate(host).backup_wait_end(&limits)
}

/// `#backupsAtLimit(agentId)`: `"limited"` when every backup is limited or failed, `"haiku"` when only Haiku backups
/// are left.
pub fn backups_at_limit(host: &AgentHost, agent_id: &str) -> Option<&'static str> {
    let agent = agent_of(host, agent_id)?;
    if !automatic(&agent) || may_fail_over(host, agent_id) {
        return None;
    }
    let current = agent_model_choice(&agent);
    let gate = gate(host);
    let backups: Vec<Value> = backup_order(&agent).into_iter().filter(|choice| !same_model_choice(choice, &current)).collect();
    let spent: Vec<bool> = backups
        .iter()
        .map(|choice| {
            let limit = usage_limit_of(choice);
            gate.is_limited(&limit) || gate.is_failed(&limit)
        })
        .collect();
    if backups.is_empty() {
        return None;
    }
    if spent.iter().all(|spent| *spent) {
        return Some("limited");
    }
    let haiku_or_spent = backups
        .iter()
        .zip(&spent)
        .all(|(choice, spent)| is_haiku_model(text(choice, "model").unwrap_or_default()) || *spent);
    haiku_or_spent.then_some("haiku")
}

/// `#returnTarget(returnTo, agentId)`: the model to return to, on another account of its pool when its own is not
/// ready.
pub fn return_target(host: &AgentHost, return_to: &Value, agent_id: &str) -> Value {
    if usage_limit_ready(host, return_to) || !pooled(host, return_to, agent_id) {
        return return_to.clone();
    }
    let provider = text(return_to, "provider").unwrap_or_default();
    if let Some(host) = host.arc() {
        read_pool_when_stale(&host, provider);
    }
    let Some(pick) = pool_pick(host, provider, text(return_to, "model"), None, true, agent_id) else {
        return return_to.clone();
    };
    let mut choice = return_to.as_object().cloned().unwrap_or_default();
    choice.remove("providerAccountId");
    if pick != DEFAULT_PROVIDER_ACCOUNT_ID {
        choice.insert("providerAccountId".into(), Value::String(pick));
    }
    Value::Object(choice)
}

/// `#mayContinueStoppedWork(agentId)` (the `mayContinueOnBackup` hook).
pub fn may_continue_stopped_work(host: &AgentHost, agent_id: &str) -> bool {
    let return_to = agent_of(host, agent_id).and_then(|agent| agent.get("usageLimitReturn").cloned());
    let returns = return_to
        .filter(|choice| truthy(Some(choice)))
        .is_some_and(|choice| usage_limit_ready(host, &return_target(host, &choice, agent_id)));
    returns || usage_limit_backup(host, agent_id, true).is_some() || pool_backup(host, agent_id)
}


/// `store.list()` as JSON records.
fn all_agents(host: &AgentHost) -> Vec<Value> {
    host.store().map(|store| store.list().into_iter().map(Value::Object).collect()).unwrap_or_default()
}

/// `#refreshPoolInUse(provider)`: the account that the agents of the pool use now.
pub fn refresh_pool_in_use(host: &AgentHost, provider: &str) {
    let runtime = host.providers();
    let Some(pool) = runtime.account_pool(provider) else { return };
    let agents = all_agents(host);
    let model = agents
        .iter()
        .find(|agent| text(&agent_model_choice(agent), "provider") == Some(provider))
        .and_then(|agent| text(agent, "model"))
        .map(str::to_string);
    let in_use = text(&pool, "inUse").map(str::to_string);
    let pick = pool_pick(host, provider, model.as_deref(), in_use.as_deref(), false, "");
    runtime.set_pool_in_use(provider, pick.as_deref());
}

/// `#emit`: a new reading of the usage can change the account that the agents of a pool use.
pub(crate) fn observe(host: &Arc<AgentHost>, event: &Value) {
    if event["type"] == "usage-changed" {
        // Later, because the sender of the event can hold the state of the providers.
        host.spawn(|host| async move {
            for provider in crate::contracts::AGENT_PROVIDERS {
                refresh_pool_in_use(&host, provider);
            }
        });
    }
}

/// `setProviderAccountPool`: the pool of the provider has other members now, whose usage is read at once.
pub(crate) fn pool_changed(host: &Arc<AgentHost>, provider: &str, enabled: bool) {
    host.providers().failover_state().pool_reads.remove(provider);
    refresh_pool_in_use(host, provider);
    if enabled {
        read_pool_when_stale(host, provider);
    }
}

/// `#readPoolWhenStale(provider)`: reads the usage of the pool when the last read is older than
/// [`POOL_READ_INTERVAL_MS`], then sets the account in use and wakes the agents of the provider that have work.
pub fn read_pool_when_stale(host: &Arc<AgentHost>, provider: &str) {
    let now = codebot_db::schema::now_millis() as f64;
    {
        let runtime = host.providers();
        let mut state = runtime.failover_state();
        let last = state.pool_reads.get(provider).copied().unwrap_or(0.0);
        if state.pool_reading.contains(provider) || now - last < POOL_READ_INTERVAL_MS {
            return;
        }
        state.pool_reads.insert(provider.to_string(), now);
        state.pool_reading.insert(provider.to_string());
    }
    let provider = provider.to_string();
    let _sent = host.spawn(move |host| async move {
        host.providers().read_pool_usage(&provider).await;
        host.providers().failover_state().pool_reading.remove(&provider);
        refresh_pool_in_use(&host, &provider);
        let agents = all_agents(&host);
        for agent in agents {
            let Some(agent_id) = text(&agent, "id") else { continue };
            if text(&agent_model_choice(&agent), "provider") == Some(provider.as_str()) && has_waiting_work(&host, agent_id) {
                crate::engine_routes::drain::schedule_drain(&host, agent_id);
            }
        }
    });
}

/// `#hasWaitingWork(agentId)`: a queued message of the agent (main lane, task lanes, side lanes) or channel work.
pub fn has_waiting_work(host: &AgentHost, agent_id: &str) -> bool {
    mailbox_has_waiting_work(host, agent_id) || channel_owns_waiting_work(host, agent_id)
}

fn mailbox_has_waiting_work(host: &AgentHost, agent_id: &str) -> bool {
    host.mailbox().with(|mailbox| {
        if mailbox.next_queued(agent_id, None).ok().flatten().is_some() {
            return true;
        }
        let mut lanes = mailbox.queued_task_ids(agent_id);
        lanes.extend(mailbox.side_lanes(agent_id, true));
        lanes.iter().any(|lane| mailbox.next_queued(agent_id, Some(lane)).ok().flatten().is_some())
    })
}

/// `channels.ownsWaitingWork(agentId)`: the channel tasks that wait for the agent.
fn channel_owns_waiting_work(host: &AgentHost, agent_id: &str) -> bool {
    crate::channels::owns_waiting_work(host, agent_id).unwrap_or_else(|error| {
        tracing::warn!(error = %error.message, agent_id, "The waiting channel work of the agent was not read.");
        false
    })
}

fn haiku_key(agent_id: &str, provider: Option<&str>, model: Option<&str>) -> String {
    json!([agent_id, provider, model]).to_string()
}

/// `#noteHaikuSkipped(agentId)`: once per agent and model, when the agent has work and only Haiku backups are left,
/// a note in its chat (and in its waiting channel tasks) says so.
pub fn note_haiku_skipped(host: &Arc<AgentHost>, agent_id: &str) {
    let Some(agent) = agent_of(host, agent_id) else { return };
    let key = haiku_key(agent_id, text(&agent, "provider"), text(&agent, "model"));
    let noted = host.providers().failover_state().haiku_skipped.contains(&key);
    if noted || !has_waiting_work(host, agent_id) {
        return;
    }
    if backups_at_limit(host, agent_id) != Some("haiku") {
        return;
    }
    host.providers().failover_state().haiku_skipped.insert(key);
    let note = crate::texts::text("error.agent.backupModelsOnlyHaiku");
    crate::channels::note_model_switch(host, agent_id, &note, HAIKU_SKIPPED_ITEM_TYPE);
    let message = json!({
        "id": format!("model-switch-{}", uuid::Uuid::new_v4()),
        "author": "system",
        "source": "system",
        "text": note,
        "createdAt": codebot_db::schema::iso_from_millis(codebot_db::schema::now_millis()),
        "status": "completed",
        "itemType": HAIKU_SKIPPED_ITEM_TYPE,
    });
    if let Err(error) = crate::conversation::append_system_message(host, agent_id, message, "thread.model-switched") {
        let reported = crate::host::ReportedError::error(error.message, None);
        host.emit_error("model_switch_marker_failed", &reported, Some(agent_id), None, None);
    }
}

/// `#forgetHaikuSkipped(limit)`: the agents on the model of `limit` may be told again.
pub fn forget_haiku_skipped(host: &AgentHost, provider: &str, model: &str) {
    let agents = all_agents(host);
    let runtime = host.providers();
    let mut state = runtime.failover_state();
    for agent in agents {
        if text(&agent, "provider") == Some(provider) && text(&agent, "model") == Some(model) {
            let agent_id = text(&agent, "id").unwrap_or_default();
            state.haiku_skipped.remove(&haiku_key(agent_id, Some(provider), Some(model)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn haiku_models_are_found_as_words() {
        assert!(is_haiku_model("claude-haiku-4-5"));
        assert!(is_haiku_model("anthropic/Haiku"));
        assert!(is_haiku_model("haiku"));
        assert!(!is_haiku_model("haikus"));
        assert!(!is_haiku_model("claude-sonnet"));
        assert!(!is_haiku_model("haiku/sonnet"));
    }

    #[test]
    fn model_choices_compare_with_the_default_account() {
        let agent = json!({ "provider": "codex", "model": "m", "providerAccountId": "" });
        assert_eq!(agent_model_choice(&agent), json!({ "provider": "codex", "model": "m" }));
        assert!(same_model_choice(
            &json!({ "provider": "codex", "model": "m" }),
            &json!({ "provider": "codex", "model": "m", "providerAccountId": "default" })
        ));
        assert!(!same_model_choice(
            &json!({ "provider": "codex", "model": "m" }),
            &json!({ "provider": "codex", "model": "m", "providerAccountId": "a1" })
        ));
        let limit = usage_limit_of(&json!({ "provider": "codex", "model": "m", "providerAccountId": "default" }));
        assert_eq!(limit, LimitKey::new("codex", None, "m"));
    }
}
