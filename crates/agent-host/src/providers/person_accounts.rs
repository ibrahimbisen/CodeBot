//! `src/backend/agent/person-accounts.ts`: the provider accounts that a person (a member of this computer) owns.
//!
//! The source is set by the part of the app that lends this computer's providers to its members (the host borrow
//! service). Until it is set, nobody owns an account (`NO_PEOPLE`): every added account belongs to the host.
use super::runtime::with_provider;
use serde_json::Value;
use std::sync::{Arc, PoisonError, RwLock};

/// `PersonPoolRule`: an account of the pool fits when each usage window has more than `min_left_percent` left and
/// one of them resets within `reset_within_hours`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PersonPoolRule {
    pub min_left_percent: f64,
    pub reset_within_hours: f64,
}

/// `PersonAccountsSource`.
pub trait PersonAccountsSource: Send + Sync {
    fn owner_of(&self, account_id: &str) -> Option<String>;
    fn pending_owner(&self, provider: &str) -> Option<String>;
    fn claim_new(&self, provider: &str, account_id: &str, owner: &str);
    fn person_of(&self, agent_id: &str) -> Option<String>;
    fn fallback(&self, member_id: &str) -> bool;
    fn has_own_account(&self, member_id: &str, provider: &str) -> bool;
    fn pool_on(&self, member_id: &str, provider: &str) -> bool;
    fn rule(&self, person: Option<&str>, provider: &str) -> Option<PersonPoolRule>;
    fn may_start(&self, agent_id: &str) -> bool;
    fn owners_known(&self) -> bool {
        true
    }
}

const UNKNOWN_OWNER: &str = "unknown";

fn owner_in(source: &dyn PersonAccountsSource, account_id: &str) -> Option<String> {
    let hidden = || !source.owners_known() && account_id != super::failover::CLAUDE_API_KEY_ACCOUNT_ID;
    source.owner_of(account_id).or_else(|| hidden().then(|| UNKNOWN_OWNER.to_string()))
}

static SOURCE: RwLock<Option<Arc<dyn PersonAccountsSource>>> = RwLock::new(None);

/// `setPersonAccountsSource(next)`: `None` is `NO_PEOPLE`.
pub fn set_person_accounts_source(next: Option<Arc<dyn PersonAccountsSource>>) {
    *SOURCE.write().unwrap_or_else(PoisonError::into_inner) = next;
}

fn source() -> Option<Arc<dyn PersonAccountsSource>> {
    SOURCE.read().unwrap_or_else(PoisonError::into_inner).clone()
}

fn added(account_id: Option<&str>) -> Option<&str> {
    account_id.filter(|id| !id.is_empty() && *id != super::account_store::DEFAULT_ACCOUNT)
}

/// `ownerOf(accountId)`.
pub fn owner_of(account_id: &str) -> Option<String> {
    owner_in(source()?.as_ref(), account_id)
}

/// `pendingOwner(provider)`: the member whose sign-in adds the next account.
pub fn pending_owner(provider: &str) -> Option<String> {
    source()?.pending_owner(provider)
}

pub fn owners_known() -> bool {
    source().is_none_or(|source| source.owners_known())
}

/// `claimNew(provider, accountId, owner)`.
pub fn claim_new(provider: &str, account_id: &str, owner: &str) {
    if let Some(source) = source() {
        source.claim_new(provider, account_id, owner);
    }
}

/// `ownedByPerson(accountId)`.
pub fn owned_by_person(account_id: &str) -> bool {
    owner_of(account_id).is_some()
}

fn person_of_agent(agent_id: Option<&str>) -> Option<String> {
    source()?.person_of(agent_id?)
}

/// `mayStart(agentId)`.
pub fn may_start(agent_id: &str) -> bool {
    source().is_none_or(|source| source.may_start(agent_id))
}

/// `accountAllowed(agentId, accountId)`: a person's agent uses the person's accounts (or the host's when the person
/// may fall back); another agent uses only the host's accounts.
pub fn account_allowed(agent_id: Option<&str>, account_id: Option<&str>) -> bool {
    let Some(source) = source() else { return true };
    let person = agent_id.and_then(|agent| source.person_of(agent));
    let owner = added(account_id).and_then(|account| owner_in(source.as_ref(), account));
    match (person, owner) {
        (None, owner) => owner.is_none(),
        (Some(person), Some(owner)) => owner == person,
        (Some(person), None) => source.fallback(&person),
    }
}

/// `accountBlock(agentId, provider, accountId)`: why the agent may not use the account, if it may not.
pub fn account_block(agent_id: &str, provider: &str, account_id: Option<&str>) -> Option<String> {
    if account_allowed(Some(agent_id), account_id) {
        return None;
    }
    let source = source()?;
    let person = source.person_of(agent_id);
    let owner = added(account_id).and_then(|account| owner_in(source.as_ref(), account));
    if owner.as_deref() == Some(UNKNOWN_OWNER) {
        return Some(crate::texts::text("error.host.borrowOwnersUnknown"));
    }
    if owner.is_some() && owner != person {
        return Some(with_provider("error.host.borrowOtherPersonAccount", provider));
    }
    if let Some(person) = &person
        && source.has_own_account(person, provider)
    {
        return Some(with_provider("error.host.borrowUseOwnAccount", provider));
    }
    Some(with_provider("error.host.borrowNoOwnAccount", provider))
}

/// `poolOn(memberId, provider)`: the member lets the own agents take turns between the own accounts.
pub fn pool_on(member_id: &str, provider: &str) -> bool {
    source().is_some_and(|source| source.pool_on(member_id, provider))
}

/// `personPoolOn(agentId, provider)`: `None` for an agent of nobody.
pub fn person_pool_on(agent_id: Option<&str>, provider: &str) -> Option<bool> {
    let source = source()?;
    let person = source.person_of(agent_id?)?;
    Some(source.pool_on(&person, provider))
}

fn windows_of(reading: Option<&Value>) -> Vec<&Value> {
    let Some(reading) = reading else { return Vec::new() };
    ["primary", "secondary"].iter().filter_map(|name| reading.get(*name).filter(|window| window.is_object())).collect()
}

fn fits_pool_rule(reading: Option<&Value>, rule: PersonPoolRule, now_seconds: f64) -> bool {
    let windows = windows_of(reading);
    if windows.is_empty() {
        return false;
    }
    let resets_at = |window: &Value| window.get("resetsAt").and_then(Value::as_f64);
    let left_enough = windows.iter().all(|window| {
        let used = match resets_at(window) {
            Some(at) if at <= now_seconds => 0.0,
            _ => window.get("usedPercent").and_then(Value::as_f64).unwrap_or(0.0),
        };
        100.0 - used > rule.min_left_percent
    });
    let resets_soon = windows.iter().any(|window| {
        resets_at(window).is_some_and(|at| at > now_seconds && at - now_seconds <= rule.reset_within_hours * 3600.0)
    });
    left_enough && resets_soon
}

/// `ruleCandidates(agentId, provider, candidates, nowSeconds)`: the pool accounts that fit the person's rule (all of
/// them when none fits or there is no rule).
pub fn rule_candidates(
    agent_id: Option<&str>,
    provider: &str,
    candidates: &[(String, Option<Value>)],
    now_seconds: f64,
) -> Vec<(String, Option<Value>)> {
    let Some(source) = source() else { return candidates.to_vec() };
    let person = person_of_agent(agent_id);
    let Some(rule) = source.rule(person.as_deref(), provider) else { return candidates.to_vec() };
    let fitting: Vec<_> =
        candidates.iter().filter(|(_, reading)| fits_pool_rule(reading.as_ref(), rule, now_seconds)).cloned().collect();
    if fitting.is_empty() { candidates.to_vec() } else { fitting }
}
