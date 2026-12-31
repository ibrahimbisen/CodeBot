//! `HostBorrowService` (`src/main/host-borrow-service.ts`): the sharing rule of this computer. Members of the team
//! may run their agents here while the rule allows it; each member's own provider accounts are theirs.
//!
//! The parts of other streams come from the shared services ([`AppServices`], read at each call): the agent service
//! (`listAgents`, `personAccountRows`, `updateAgent`, `removeProviderAccount`, `workingAgentIds`, `stopTurns`,
//! `peopleChanged`) and the host (`teamStore`: the server id and the members; `agentAccess.levels`). The idle time
//! of the computer and the clock are given by the app (`idleSeconds`, `now`).
//!
//! The person account source of the agent service (`PersonAccountsSource`, `setPersonAccountsSource` in
//! `src/backend/agent/person-accounts.ts`) is the set of methods `owner_of`, `pending_owner`, `claim_new`,
//! `person_of`, `fallback`, `has_own_account`, `pool_on`, `rule` and `may_start` here; the agent service of the app
//! reads them from this service while it is loaded ([`HostBorrowService::source_active`]).
use super::contract::{self, Settings};
use super::file::{HostBorrowFile, Store};
use crate::error::{Failure, Outcome};
use crate::js;
use crate::texts::text;
use chrono::{DateTime, FixedOffset, Timelike};
use codebot_app_services::{AppServices, ServiceError};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

/// `CHECK_INTERVAL_MS`.
pub const CHECK_INTERVAL: Duration = Duration::from_millis(30_000);
/// `SIGN_IN_CLAIM_MS`.
pub const SIGN_IN_CLAIM_MS: i64 = 15 * 60_000;
/// `STOP_PAUSE_MS`.
pub const STOP_PAUSE_MS: i64 = 60 * 60_000;

/// The clock (`now: () => Date`): the time and the local time zone of this computer.
pub type Clock = Arc<dyn Fn() -> DateTime<FixedOffset> + Send + Sync>;
/// `idleSeconds: () => number | null`.
pub type IdleSeconds = Arc<dyn Fn() -> Option<f64> + Send + Sync>;

/// The clock of this computer (`new Date()`).
pub fn system_clock() -> Clock {
    Arc::new(|| chrono::Local::now().fixed_offset())
}

/// `Pick<TeamMemberSummary, "id" | "role">`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub id: String,
    pub role: String,
}

impl Member {
    pub fn new(id: impl Into<String>, role: impl Into<String>) -> Self {
        Self { id: id.into(), role: role.into() }
    }
}

/// `BorrowState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BorrowState {
    pub borrowable: bool,
    pub reason: &'static str,
}

impl BorrowState {
    const ALLOWED: Self = Self { borrowable: true, reason: "allowed" };

    fn refused(reason: &'static str) -> Self {
        Self { borrowable: false, reason }
    }
}

struct Pending {
    provider: String,
    member_id: String,
    until: i64,
}

#[derive(Default)]
struct Runtime {
    pending: Option<Pending>,
    paused_until: Option<i64>,
    last_borrowable: Option<bool>,
    claimed: HashMap<String, String>,
    timer: Option<tokio::task::JoinHandle<()>>,
    loaded: bool,
}

/// What the service needs from the app.
pub struct HostBorrowConfig {
    /// `join(userData, HOST_BORROW_PREFERENCE_FILE)`.
    pub path: PathBuf,
    pub services: AppServices,
    pub idle_seconds: IdleSeconds,
    /// `now` (default: [`system_clock`]).
    pub now: Option<Clock>,
}

/// `HostBorrowService`.
pub struct HostBorrowService {
    services: AppServices,
    store: Store,
    now: Clock,
    idle_seconds: IdleSeconds,
    runtime: Mutex<Runtime>,
    me: Weak<HostBorrowService>,
}

fn service_failure(error: ServiceError) -> Failure {
    Failure::Referenced { message: error.message, reference: error.reference }
}

fn string_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

impl HostBorrowService {
    pub fn new(config: HostBorrowConfig) -> Arc<Self> {
        Arc::new_cyclic(|me| Self {
            services: config.services,
            store: Store::new(config.path),
            now: config.now.unwrap_or_else(system_clock),
            idle_seconds: config.idle_seconds,
            runtime: Mutex::new(Runtime::default()),
            me: me.clone(),
        })
    }

    fn runtime(&self) -> std::sync::MutexGuard<'_, Runtime> {
        self.runtime.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn now_ms(&self) -> i64 {
        (self.now)().timestamp_millis()
    }

    /// The stored file as it is now (`#store.get()`).
    pub fn file(&self) -> HostBorrowFile {
        self.store.get()
    }

    /// `load()`: reads the file, then (as `setPersonAccountsSource(this.source())`) makes this the person account
    /// source and checks the rule every 30 seconds. Must run inside a tokio runtime.
    pub fn load(&self) -> Outcome<()> {
        self.store.load()?;
        let me = self.me.clone();
        let timer = tokio::spawn(async move {
            let mut interval = tokio::time::interval_at(tokio::time::Instant::now() + CHECK_INTERVAL, CHECK_INTERVAL);
            loop {
                interval.tick().await;
                let Some(service) = me.upgrade() else { return };
                service.tick().await;
            }
        });
        let mut runtime = self.runtime();
        if let Some(previous) = runtime.timer.replace(timer) {
            previous.abort();
        }
        runtime.loaded = true;
        Ok(())
    }

    /// `close()`: no more checks, and the agent service has no person account source (`NO_PEOPLE`).
    pub fn close(&self) {
        let mut runtime = self.runtime();
        if let Some(timer) = runtime.timer.take() {
            timer.abort();
        }
        runtime.loaded = false;
    }

    pub fn owners_known(&self) -> bool {
        self.store.readable()
    }

    /// True between [`Self::load`] and [`Self::close`]: the agent service reads the person account source here.
    /// Else it uses `NO_PEOPLE` of `person-accounts.ts`.
    pub fn source_active(&self) -> bool {
        self.runtime().loaded
    }

    // `source()`: the person account source.

    /// `ownerOf(accountId)` (`#ownerOf`).
    pub fn owner_of(&self, account_id: &str) -> Option<String> {
        if let Some(owner) = self.runtime().claimed.get(account_id) {
            return Some(owner.clone());
        }
        self.store.get().owners.get(account_id).and_then(Value::as_str).map(str::to_string)
    }

    /// `pendingOwner(provider)`.
    pub fn pending_owner(&self, provider: &str) -> Option<String> {
        let now = self.now_ms();
        let runtime = self.runtime();
        let pending = runtime.pending.as_ref()?;
        (pending.provider == provider && pending.until > now).then(|| pending.member_id.clone())
    }

    /// `claimNew(provider, accountId, owner)`: the new account is the owner's now; the file is saved in the
    /// background (a failed save is only logged).
    pub fn claim_new(&self, provider: &str, account_id: &str, owner: &str) {
        {
            let mut runtime = self.runtime();
            if runtime.pending.as_ref().is_some_and(|pending| pending.provider == provider && pending.member_id == owner)
            {
                runtime.pending = None;
            }
            runtime.claimed.insert(account_id.to_string(), owner.to_string());
        }
        let Some(me) = self.me.upgrade() else { return };
        let (account_id, owner) = (account_id.to_string(), owner.to_string());
        tokio::spawn(async move {
            let saved = me
                .store
                .update(|mut file| {
                    js::set_key(&mut file.owners, &account_id, Value::String(owner));
                    file
                })
                .await;
            if let Err(error) = saved {
                tracing::warn!(error = %error, "The sharing settings did not save.");
            }
        });
    }

    /// `personOf(agentId)`: the member whose agent this is, when that member is not an owner or admin.
    pub async fn person_of(&self, agent_id: &str) -> Option<String> {
        let host = self.services.host();
        let server_id = host.team_server_id().await?;
        let levels = host.agent_access_levels(&server_id).await;
        if levels.as_str() == Some("closed") {
            return None;
        }
        let member_id = levels.get("owners").and_then(|owners| owners.get(agent_id)).and_then(Value::as_str)?;
        if member_id.is_empty() {
            return None;
        }
        let member = self.member(member_id).await;
        match member {
            Some(member) if string_field(&member, "role").is_some_and(contract::can_administer_server) => None,
            _ => Some(member_id.to_string()),
        }
    }

    /// `fallback(memberId)`.
    pub fn fallback(&self, member_id: &str) -> bool {
        self.store.get().settings.fallback.iter().any(|id| id == member_id)
    }

    /// `hasOwnAccount(memberId, provider)`.
    pub async fn has_own_account(&self, member_id: &str, provider: &str) -> Outcome<bool> {
        let accounts = self.accounts_of(member_id).await?;
        Ok(accounts.iter().any(|account| {
            string_field(account, "provider") == Some(provider) && string_field(account, "state") == Some("connected")
        }))
    }

    /// `poolOn(memberId, provider)`.
    pub fn pool_on(&self, member_id: &str, provider: &str) -> bool {
        let file = self.store.get();
        file.pool(member_id, provider).and_then(|pool| pool.get("enabled")) == Some(&Value::Bool(true))
    }

    /// `rule(person, provider)`: the host's rule for the owner's agents (`person` is `None`), else the member's.
    pub fn rule(&self, person: Option<&str>, provider: &str) -> Value {
        let file = self.store.get();
        match person {
            None => file.host_rules.get(provider).cloned().unwrap_or(Value::Null),
            Some(person) => file.pool(person, provider).and_then(|pool| pool.get("rule")).cloned().unwrap_or(Value::Null),
        }
    }

    /// `mayStart(agentId)`.
    pub async fn may_start(&self, agent_id: &str) -> bool {
        self.person_of(agent_id).await.is_none() || self.state().borrowable
    }

    /// `state()`.
    pub fn state(&self) -> BorrowState {
        let settings = self.store.get().settings;
        if settings.mode == "never" {
            return BorrowState::refused("never");
        }
        let now = (self.now)();
        if self.runtime().paused_until.is_some_and(|until| until > now.timestamp_millis()) {
            return BorrowState::refused("paused");
        }
        if let Some(hours) = settings.hours
            && !contract::minutes_in_hours(hours, i64::from(now.hour() * 60 + now.minute()))
        {
            return BorrowState::refused("outside-hours");
        }
        if settings.mode == "idle"
            && let Some(idle) = (self.idle_seconds)()
            && idle < (settings.idle_minutes * 60) as f64
        {
            return BorrowState::refused("owner-active");
        }
        BorrowState::ALLOWED
    }

    /// `borrowableFor(memberId)`.
    pub async fn borrowable_for(&self, member_id: &str) -> BorrowState {
        let member = self.member(member_id).await;
        if member.is_some_and(|member| string_field(&member, "role").is_some_and(contract::can_administer_server)) {
            return BorrowState::ALLOWED;
        }
        self.state()
    }

    /// `isBorrowableFor(memberId)`.
    pub async fn is_borrowable_for(&self, member_id: &str) -> bool {
        self.borrowable_for(member_id).await.borrowable
    }

    /// `status(member)`: `HostBorrowStatus`.
    pub async fn status(&self, member: &Member) -> Outcome<Value> {
        let file = self.store.get();
        let person = (!contract::can_administer_server(&member.role)).then_some(member.id.as_str());
        let state = if person.is_none() { BorrowState::ALLOWED } else { self.state() };
        let settings = &file.settings;
        let (fallback, accounts, pools) = match person {
            None => (true, Vec::new(), Vec::new()),
            Some(person) => {
                let own = file.pools.get(person).and_then(Value::as_object).cloned().unwrap_or_default();
                let pools = own
                    .iter()
                    .map(|(provider, setting)| {
                        json!({
                            "provider": provider,
                            "enabled": setting.get("enabled").cloned().unwrap_or(Value::Null),
                            "rule": setting.get("rule").cloned().unwrap_or(Value::Null),
                        })
                    })
                    .collect();
                (settings.fallback.iter().any(|id| id == person), self.accounts_of(person).await?, pools)
            }
        };
        Ok(json!({
            "borrowable": state.borrowable,
            "reason": state.reason,
            "mode": settings.mode,
            "idleMinutes": settings.idle_minutes,
            "hours": settings.hours.map_or(Value::Null, contract::Hours::to_value),
            "fallback": fallback,
            "accounts": accounts,
            "pools": pools,
        }))
    }

    /// `beginSignIn(memberId, provider)`: the next new account of the provider is this member's for 15 minutes.
    pub fn begin_sign_in(&self, member_id: &str, provider: &str) {
        let until = self.now_ms() + SIGN_IN_CLAIM_MS;
        self.runtime().pending =
            Some(Pending { provider: provider.to_string(), member_id: member_id.to_string(), until });
    }

    /// `endSignIn(memberId)`.
    pub fn end_sign_in(&self, member_id: &str) {
        let mut runtime = self.runtime();
        if runtime.pending.as_ref().is_some_and(|pending| pending.member_id == member_id) {
            runtime.pending = None;
        }
    }

    /// `setPool(member, input)`: an owner or admin sets the host's rule of the provider (no rule removes it), a member
    /// sets the pool of their own accounts.
    pub async fn set_pool(&self, member: &Member, input: &contract::PoolInput) -> Outcome<Value> {
        if contract::can_administer_server(&member.role) {
            self.store
                .update(|mut file| {
                    file.host_rules.shift_remove(&input.provider);
                    if !input.rule.is_null() {
                        js::set_key(&mut file.host_rules, &input.provider, input.rule.clone());
                    }
                    file
                })
                .await?;
        } else {
            self.store
                .update(|mut file| {
                    let mut own = file.pools.get(&member.id).and_then(Value::as_object).cloned().unwrap_or_default();
                    js::set_key(&mut own, &input.provider, json!({ "enabled": input.enabled, "rule": input.rule }));
                    js::set_key(&mut file.pools, &member.id, Value::Object(own));
                    file
                })
                .await?;
        }
        self.people_changed().await;
        self.status(member).await
    }

    /// `removeAccount(member, provider, accountId)`: only the account's owner, an owner or an admin removes it.
    pub async fn remove_account(&self, member: &Member, provider: &str, account_id: &str) -> Outcome<Value> {
        let owner = self.owner_of(account_id);
        let allowed = owner
            .as_deref()
            .filter(|owner| !owner.is_empty())
            .is_some_and(|owner| owner == member.id || contract::can_administer_server(&member.role));
        if !allowed {
            return Err(Failure::plain(text("error.host.borrowAccountNotYours")));
        }
        if !self.owners_known() {
            return Err(Failure::plain(text("error.host.borrowOwnersUnknown")));
        }
        self.services.agents().remove_provider_account(provider, account_id).await.map_err(service_failure)?;
        self.store
            .update(|mut file| {
                file.owners.shift_remove(account_id);
                file
            })
            .await?;
        self.runtime().claimed.remove(account_id);
        self.status(member).await
    }

    /// `overview()`: `HostBorrowOverview`.
    pub async fn overview(&self) -> Outcome<Value> {
        let HostBorrowFile { settings, rule_chosen, .. } = self.store.get();
        let agents = self.services.agents();
        let working = agents.working_agent_ids().await.map_err(service_failure)?;
        let list = agents.list_agents().await.map_err(service_failure)?;
        let mut people: Map<String, Value> = Map::new();
        for agent in &list {
            let Some(id) = string_field(agent, "id") else { continue };
            let Some(person) = self.person_of(id).await else { continue };
            let mut running = people.get(&person).and_then(Value::as_array).cloned().unwrap_or_default();
            if working.iter().any(|working| working == id) {
                running.push(Value::String(id.to_string()));
            }
            people.insert(person, Value::Array(running));
        }
        for row in agents.person_account_rows().await.map_err(service_failure)? {
            if let Some(member_id) = string_field(&row, "id").and_then(|id| self.owner_of(id))
                && !member_id.is_empty()
                && !people.contains_key(&member_id)
            {
                people.insert(member_id, json!([]));
            }
        }
        for member in self.members().await {
            if string_field(&member, "role") == Some("member")
                && let Some(id) = string_field(&member, "id")
                && !people.contains_key(id)
            {
                people.insert(id.to_string(), json!([]));
            }
        }
        let idle = (self.idle_seconds)();
        let now = self.now_ms();
        let paused_until = self.runtime().paused_until.filter(|until| *until > now);
        let state = self.state();
        let mut members = Vec::with_capacity(people.len());
        for (member_id, running) in people {
            let member = self.member(&member_id).await;
            let name = member
                .as_ref()
                .and_then(|member| {
                    [string_field(member, "name"), string_field(member, "username")]
                        .into_iter()
                        .flatten()
                        .find(|name| !name.is_empty())
                })
                .unwrap_or(&member_id);
            members.push(json!({
                "memberId": member_id,
                "name": utf16_prefix(name, contract::NAME_LIMIT),
                "fallback": settings.fallback.contains(&member_id),
                "accounts": self.accounts_of(&member_id).await?,
                "runningAgentIds": running,
            }));
        }
        Ok(json!({
            "settings": settings.to_value(),
            "ruleChosen": rule_chosen,
            "borrowable": state.borrowable,
            "reason": state.reason,
            "idleSeconds": idle.map_or(Value::Null, |idle| Value::from(idle.floor().max(0.0) as i64)),
            "pausedUntil": paused_until.map_or(Value::Null, Value::from),
            "members": members,
        }))
    }

    /// `setSettings(settings)`: the owner chose a rule; a new mode ends a pause.
    pub async fn set_settings(&self, settings: Settings) -> Outcome<Value> {
        let previous = self.store.get().settings.mode;
        let mode = settings.mode.clone();
        self.store
            .update(|mut file| {
                file.settings = settings;
                file.rule_chosen = true;
                file
            })
            .await?;
        if mode != previous {
            self.runtime().paused_until = None;
        }
        self.tick().await;
        self.overview().await
    }

    /// `stopAll()`: stops the turns of the members' agents and pauses sharing for an hour.
    pub async fn stop_all(&self) -> Outcome<Value> {
        let paused = self.now_ms() + STOP_PAUSE_MS;
        self.runtime().paused_until = Some(paused);
        let agents = self.services.agents();
        let mut borrowed: Vec<String> = Vec::new();
        for agent in agents.list_agents().await.map_err(service_failure)? {
            if let Some(id) = string_field(&agent, "id")
                && self.person_of(id).await.is_some()
                && !borrowed.iter().any(|known| known == id)
            {
                borrowed.push(id.to_string());
            }
        }
        let stopped = agents.stop_turns(borrowed).await.map_err(service_failure)?
            + agents.stop_member_turns().await.map_err(service_failure)?;
        tracing::info!(stopped, "The owner stopped the work of members on this computer.");
        self.tick().await;
        Ok(json!({ "stopped": stopped }))
    }

    /// `tick()`: tells the agent service when the rule starts or stops allowing work, then moves members' agents to
    /// their own accounts.
    pub async fn tick(&self) {
        let borrowable = self.state().borrowable;
        let changed = {
            let mut runtime = self.runtime();
            let changed = runtime.last_borrowable != Some(borrowable);
            if changed {
                runtime.last_borrowable = Some(borrowable);
            }
            changed
        };
        if changed {
            self.people_changed().await;
        }
        self.reconcile().await;
    }

    /// `reconcile()`: an agent of a member that uses an account that is not the member's moves to a connected account
    /// of the member for its provider. Each move runs in the background; a failed move is only logged.
    pub async fn reconcile(&self) {
        let agents = self.services.agents();
        let rows = match agents.person_account_rows().await {
            Ok(rows) => rows,
            Err(error) => return tracing::warn!(error = %error, "The provider accounts were not read."),
        };
        let list = match agents.list_agents().await {
            Ok(list) => list,
            Err(error) => return tracing::warn!(error = %error, "The agents were not read."),
        };
        for agent in list {
            let Some(agent_id) = string_field(&agent, "id") else { continue };
            let Some(person) = self.person_of(agent_id).await else { continue };
            let provider = string_field(&agent, "provider").unwrap_or_default();
            let current = string_field(&agent, "providerAccountId").unwrap_or(contract::DEFAULT_PROVIDER_ACCOUNT_ID);
            if self.owner_of(current).as_deref() == Some(person.as_str()) {
                continue;
            }
            let own = rows.iter().find(|row| {
                string_field(row, "provider") == Some(provider)
                    && string_field(row, "state") == Some("connected")
                    && string_field(row, "id").and_then(|id| self.owner_of(id)).as_deref() == Some(person.as_str())
            });
            let Some(own_id) = own.and_then(|row| string_field(row, "id")) else { continue };
            let input = json!({ "agentId": agent_id, "providerAccountId": own_id });
            let agents = Arc::clone(&agents);
            tokio::spawn(async move {
                if let Err(error) = agents.update_agent(input, None, false).await {
                    tracing::warn!(error = %error, "A member agent did not move to its own account.");
                }
            });
        }
    }

    async fn people_changed(&self) {
        if let Err(error) = self.services.agents().people_changed().await {
            tracing::warn!(error = %error, "The agent service did not take the change of people.");
        }
    }

    /// `#members()`: `teamStore.configured ? teamStore.listMembers() : []`.
    async fn members(&self) -> Vec<Value> {
        self.services.host().team_members().await
    }

    /// `#member(memberId)`: `getMember(memberId) ?? #members().find(...)`. A stored member is in `listMembers()` with
    /// the same summary, so the list is enough.
    async fn member(&self, member_id: &str) -> Option<Value> {
        self.members().await.into_iter().find(|member| string_field(member, "id") == Some(member_id))
    }

    /// `#accountsOf(memberId)`: `HostBorrowAccount[]`.
    async fn accounts_of(&self, member_id: &str) -> Outcome<Vec<Value>> {
        let rows = self.services.agents().person_account_rows().await.map_err(service_failure)?;
        Ok(rows
            .into_iter()
            .filter(|row| string_field(row, "id").and_then(|id| self.owner_of(id)).as_deref() == Some(member_id))
            .map(|row| {
                json!({
                    "provider": row.get("provider").cloned().unwrap_or(Value::Null),
                    "accountId": row.get("id").cloned().unwrap_or(Value::Null),
                    "label": row.get("label").cloned().unwrap_or(Value::Null),
                    "state": row.get("state").cloned().unwrap_or(Value::Null),
                })
            })
            .collect())
    }
}

impl Drop for HostBorrowService {
    fn drop(&mut self) {
        if let Some(timer) = self.runtime.get_mut().unwrap_or_else(PoisonError::into_inner).timer.take() {
            timer.abort();
        }
    }
}

/// `text.slice(0, maximum)` (UTF-16 code units). When the cut splits a surrogate pair, JavaScript keeps a lone
/// surrogate, which a Rust string cannot hold: it becomes U+FFFD, as the renderer shows it and as UTF-8 encodes it.
/// The length in UTF-16 code units stays the same.
pub fn utf16_prefix(text: &str, maximum: usize) -> String {
    let mut units = 0;
    let mut out = String::new();
    for character in text.chars() {
        units += character.len_utf16();
        if units > maximum {
            if units - 1 == maximum && character.len_utf16() == 2 {
                out.push(char::REPLACEMENT_CHARACTER);
            }
            break;
        }
        out.push(character);
    }
    out
}
