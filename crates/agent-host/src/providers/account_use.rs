use crate::engine_routes::limits::{run_exclusive, runtime_handover_busy};
use crate::error::{AgentError, AgentResult};
use crate::host::{AgentHost, ReportedError};
use crate::providers::account_store::{AccountUse, DEFAULT_ACCOUNT};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

const RECHECK: Duration = Duration::from_secs(2);
const ATTEMPTS: u8 = 3;

static FAILURES: Mutex<Option<HashMap<String, u8>>> = Mutex::new(None);

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

pub(crate) fn account_of(agent: &Map<String, Value>) -> String {
    agent
        .get("providerAccountId")
        .and_then(Value::as_str)
        .filter(|account| !account.is_empty())
        .unwrap_or(DEFAULT_ACCOUNT)
        .to_string()
}

fn provider_of(agent: &Map<String, Value>) -> &str {
    agent.get("provider").and_then(Value::as_str).unwrap_or("codex")
}

fn account_value(account: &str) -> Value {
    if account == DEFAULT_ACCOUNT { Value::Null } else { json!(account) }
}

fn may_use(agent: &Map<String, Value>, provider: &str, account: &str) -> bool {
    let id = crate::store::agent::id(agent);
    super::person_accounts::account_allowed(Some(id), Some(account))
        && !super::person_accounts::owned_by_person(&account_of(agent))
        && super::project_use::account_on(id, provider, account)
}

fn on_account(choice: &Map<String, Value>, account: &str) -> Value {
    let mut moved = choice.clone();
    match account_value(account) {
        Value::Null => moved.remove("providerAccountId"),
        value => moved.insert("providerAccountId".into(), value),
    };
    Value::Object(moved)
}

fn move_saved_choices(host: &AgentHost, agent: &Map<String, Value>, provider: &str, account: &str) -> AgentResult<bool> {
    let mut input = Map::new();
    for key in ["pendingRuntime", "usageLimitReturn"] {
        let Some(Value::Object(choice)) = agent.get(key) else { continue };
        if choice.get("provider").and_then(Value::as_str) == Some(provider) && account_of(choice) != account {
            input.insert(key.into(), on_account(choice, account));
        }
    }
    if input.is_empty() {
        return Ok(false);
    }
    input.insert("agentId".into(), json!(crate::store::agent::id(agent)));
    host.store()?.update_agent(&input, None)?;
    Ok(true)
}

pub async fn use_provider_account(host: &AgentHost, provider: &str, account_id: &str, accept_cost: bool) -> AgentResult<Value> {
    let (provider, account) = (provider.to_string(), account_id.to_string());
    let _endpoints = host.endpoints_exclusive().await;
    crate::providers::service::on_agent_thread(host, move |host| async move {
        let runtime = Arc::clone(host.providers());
        if account != DEFAULT_ACCOUNT && !runtime.has_provider_account(&provider, &account) {
            return Err(AgentError::new(crate::providers::runtime::with_provider("error.provider.accountNotFound", &provider)));
        }
        match runtime.account_block(&provider, &account) {
            Some(("limit", _)) => return Err(AgentError::new(crate::providers::runtime::with_provider("error.provider.accountAtLimit", &provider))),
            Some(("signed-out", _)) => return Err(AgentError::new(crate::providers::runtime::with_provider("error.provider.accountSignedOut", &provider))),
            Some(_) => return Err(AgentError::text("error.provider.accountNotReady")),
            None => {}
        }
        if runtime.account_needs_cost_consent(&provider, &account) && !accept_cost {
            return Err(AgentError::text("error.provider.accountCostsMoney"));
        }
        let pooled = runtime.account_pool(&provider).is_some();
        runtime.use_account_in_pool(&provider, &account)?;
        let store = host.store()?;
        let mut waiting = BTreeMap::new();
        let mut fixed = 0;
        let mut changed = false;
        for agent in store.list() {
            if !may_use(&agent, &provider, &account) {
                continue;
            }
            changed |= move_saved_choices(&host, &agent, &provider, &account)?;
            let current = account_of(&agent);
            if provider_of(&agent) != provider || current == account {
                continue;
            }
            let pinned = agent.get("pinnedAccountId").is_some_and(|pin| !pin.is_null());
            if pinned || (!pooled && current != DEFAULT_ACCOUNT) {
                fixed += 1;
            }
            waiting.insert(crate::store::agent::id(&agent).to_string(), current);
        }
        let moved = u32::try_from(waiting.len()).unwrap_or(u32::MAX);
        let agents: Vec<String> = waiting.keys().cloned().collect();
        runtime.set_account_use(&provider, Some(AccountUse { account: account.clone(), waiting, moved, fixed }));
        FAILURES.lock().unwrap_or_else(PoisonError::into_inner).take();
        for agent_id in &agents {
            advance_locked(&host, agent_id).await;
        }
        if changed {
            crate::lifecycle::emit_agents_changed(&host)?;
        }
        super::failover::pool_changed(&host, &provider, pooled);
        runtime.touch_status();
        Ok(runtime.status())
    })
    .await
}

pub(crate) fn account_in_place_of(host: &AgentHost, agent_id: &str) -> Option<String> {
    waiting_use(host, agent_id).map(|(_, used)| used.account)
}

pub(crate) fn with_account_of_new_agents(
    host: &AgentHost,
    agent: &Map<String, Value>,
    input: &Map<String, Value>,
    update: Option<Map<String, Value>>,
) -> Option<Map<String, Value>> {
    if input.contains_key("providerAccountId") {
        return update;
    }
    let provider = update.as_ref().and_then(|update| update.get("provider")).and_then(Value::as_str);
    let provider = provider.unwrap_or_else(|| provider_of(agent)).to_string();
    let runtime = host.providers();
    let Some(used) = runtime.account_use(&provider) else { return update };
    if used.account == DEFAULT_ACCOUNT
        || (runtime.account_pool(&provider).is_some() && !runtime.account_needs_cost_consent(&provider, &used.account))
        || !may_use(agent, &provider, &used.account)
    {
        return update;
    }
    let mut update = update.unwrap_or_else(|| {
        Map::from_iter([("agentId".to_string(), agent.get("id").cloned().unwrap_or(Value::Null))])
    });
    update.insert("providerAccountId".into(), json!(used.account));
    Some(update)
}

fn waiting_use(host: &AgentHost, agent_id: &str) -> Option<(String, AccountUse)> {
    host.providers().account_uses().into_iter().find(|(_, used)| used.waiting.contains_key(agent_id))
}

fn done_waiting(host: &AgentHost, provider: &str, agent_id: &str) {
    let runtime = host.providers();
    let Some(mut used) = runtime.account_use(provider) else { return };
    if used.waiting.remove(agent_id).is_some() {
        runtime.set_account_use(provider, Some(used));
    }
}

fn is_working(host: &Arc<AgentHost>, agent_id: &str) -> bool {
    runtime_handover_busy(host, agent_id) || host.turns().background_agent_ids().contains(agent_id)
}

async fn runs_background_work(host: &Arc<AgentHost>, agent: &Map<String, Value>) -> AgentResult<bool> {
    let providers = host.providers();
    let agent_id = crate::store::agent::id(agent);
    let value = Value::Object(agent.clone());
    let own_process_works = provider_of(agent) == "claude"
        && providers.runs_on_own_process(agent_id)
        && providers
            .client_for_agent(&value)
            .is_some_and(|client| client.lock().unwrap_or_else(PoisonError::into_inner).runs_background_work());
    if own_process_works {
        return Ok(true);
    }
    let mut threads: Vec<String> =
        agent.get("threadId").and_then(Value::as_str).filter(|thread| !thread.is_empty()).map(str::to_string).into_iter().collect();
    threads.extend(crate::threads::tasks::thread_ids_for_agent(host, agent_id)?);
    threads.extend(crate::channels::store::store(host).context_threads_for_agent(agent_id)?);
    let store = host.store()?;
    for thread_id in threads {
        let listed = store.database().with(|db| codebot_db::thread_misc::ProviderSessions::new(db).list(&thread_id))?;
        for session in listed.iter().filter(|session| text(session, "state") == Some("active")) {
            if let Some(external) = text(session, "externalSessionId")
                && providers.holds_background_work(&value, external).await
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

async fn advance_locked(host: &Arc<AgentHost>, agent_id: &str) -> bool {
    let Some((provider, used)) = waiting_use(host, agent_id) else { return false };
    let Ok(store) = host.store() else { return false };
    let agent = store.get(agent_id);
    let stays = agent.as_ref().is_some_and(|agent| {
        provider_of(agent) == provider && account_of(agent) != used.account && used.waiting.get(agent_id) == Some(&account_of(agent))
    });
    let Some(agent) = agent.filter(|_| stays && !host.lifecycle().deleting().contains(agent_id)) else {
        done_waiting(host, &provider, agent_id);
        return false;
    };
    if is_working(host, agent_id) || runs_background_work(host, &agent).await.unwrap_or(true) {
        return false;
    }
    let pending = agent.get("pendingRuntime").filter(|pending| pending.is_object());
    if pending.is_some_and(|pending| text(pending, "provider") != Some(provider.as_str())) {
        done_waiting(host, &provider, agent_id);
        return false;
    }
    let mut input = Map::new();
    input.insert("agentId".into(), json!(agent_id));
    input.insert("providerAccountId".into(), json!(used.account));
    input.insert("pinnedAccountId".into(), Value::Null);
    if let Some(pending) = pending {
        for key in ["provider", "model", "reasoningEffort"] {
            if let Some(value) = pending.get(key) {
                input.insert(key.into(), value.clone());
            }
        }
    }
    let moved = match super::agent_update::with_account_model(host, input) {
        Ok(input) => Box::pin(super::agent_update::apply_agent_update(host, input, None, Some("next-turn"), false)).await.map(drop),
        Err(error) => Err(error),
    };
    match moved {
        Ok(()) => {
            done_waiting(host, &provider, agent_id);
            crate::engine_routes::drain::schedule_drain(host, agent_id);
            true
        }
        Err(error) => {
            let gave_up = {
                let mut failures = FAILURES.lock().unwrap_or_else(PoisonError::into_inner);
                let count = failures.get_or_insert_default().entry(agent_id.to_string()).or_default();
                *count += 1;
                *count >= ATTEMPTS
            };
            if gave_up {
                done_waiting(host, &provider, agent_id);
                host.emit_error("account_switch_failed", &ReportedError::error(error.message, None), Some(agent_id), None, None);
            } else {
                tracing::warn!(agent_id, error = %error.message, "An agent did not change its account yet.");
            }
            false
        }
    }
}

pub fn switch_before_next_message(host: &Arc<AgentHost>, agent_id: &str) -> bool {
    if waiting_use(host, agent_id).is_none() || is_working(host, agent_id) {
        return false;
    }
    let agent_id = agent_id.to_string();
    host.spawn(move |host| async move {
        let moved = run_exclusive(&host, advance_locked(&host, &agent_id)).await;
        crate::engine_routes::drain::schedule_drain_following(&host, &agent_id, moved);
    });
    true
}

async fn advance_all(host: &Arc<AgentHost>) {
    let waiting: Vec<String> =
        host.providers().account_uses().into_iter().flat_map(|(_, used)| used.waiting.into_keys()).collect();
    for agent_id in waiting {
        if !is_working(host, &agent_id) {
            run_exclusive(host, advance_locked(host, &agent_id)).await;
        }
    }
}

pub(crate) fn install(host: &Arc<AgentHost>) {
    host.spawn(|host| {
        let weak = Arc::downgrade(&host);
        drop(host);
        async move {
            loop {
                tokio::time::sleep(RECHECK).await;
                let Some(host) = weak.upgrade() else { break };
                if host.providers().is_ready() {
                    advance_all(&host).await;
                }
            }
        }
    });
}
