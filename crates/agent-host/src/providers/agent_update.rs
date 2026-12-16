//! `AgentService.#applyAgentUpdate(input, initiatingAgentId, move, queueWhileBusy)` (`src/backend/agent-service.ts`)
//! with the parts it alone uses: `#settleStaleTaskTurns`, `#accountPin`, `#applyFieldsNow`,
//! `#returnWithChosenEffort`, `#appendModelSwitchMarker`, `#withAccountModel`, `#modelForAccount`,
//! `withoutRuntimeFields` and `standingProfileChanged`. It changes the model, the provider, the account or the other
//! settings of one agent, queues a model change while the agent works, and hands the provider sessions over.
//!
//! Sources that other owners keep, each read here through one function so that it is wired in one place:
//! - the mailbox (AGENT-MAILBOX, `host.mailbox()`);
//! - the channel tasks (`channels.store.contextThreadsForAgent`, `channels.noteModelSwitch`, `channels.wake`,
//!   AGENT-TASKS): no channel task exists yet, so they give nothing;
//! - the work steps of a replaced provider session (`#threads.readWorkSteps` / `saveWorkSteps` of the thread
//!   lifecycle, RT-WIRE3): not in the host yet, so no step is carried over.
//!
//! Every function runs on the agent thread.
use super::failover::{
    DEFAULT_PROVIDER_ACCOUNT_ID, agent_model_choice, agent_models, lock_enforced, pooled, same_model_choice,
    usage_limit_of,
};
use super::model_choice::{model_unavailable_error, new_agent_starting_model, preference};
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::store::agent::Agent;
use crate::texts::{Param, text, text_with};
use serde_json::{Map, Value, json};
use std::sync::Arc;

/// `RUNTIME_UPDATE_KEYS`.
const RUNTIME_UPDATE_KEYS: [&str; 6] = ["agentId", "provider", "model", "reasoningEffort", "providerAccountId", "leaveUsageLimit"];

/// `PROVIDER_BOUND_UPDATE_KEYS`.
const PROVIDER_BOUND_UPDATE_KEYS: [&str; 3] = ["access", "fastMode", "ultrafast"];

/// `MODEL_SWITCH_ITEM_TYPES[reason]`.
fn model_switch_item_type(reason: &str) -> String {
    format!("model-switch:{reason}")
}

/// `MODEL_SWITCH_TEXT[reason]`.
fn model_switch_text(reason: &str) -> &'static str {
    match reason {
        "usage-limit" => "status.agent.modelSwitchedForLimit",
        "usage-limit-ended" => "status.agent.modelReturnedAfterLimit",
        "provider-error" => "status.agent.modelSwitchedForError",
        _ => "status.agent.modelReturnedAfterError",
    }
}

fn text_of<'a>(record: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    record.get(key).and_then(Value::as_str)
}

/// A field that is set (`input.key !== undefined`).
fn has(record: &Map<String, Value>, key: &str) -> bool {
    record.get(key).is_some()
}

/// JavaScript truthiness of a field.
fn truthy(record: &Map<String, Value>, key: &str) -> bool {
    match record.get(key) {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Number(number)) => number.as_f64().is_some_and(|number| number != 0.0 && !number.is_nan()),
        Some(_) => true,
    }
}

/// A non-empty text field (`input.model` as a condition).
fn some_text<'a>(record: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    text_of(record, key).filter(|text| !text.is_empty())
}

/// `providerForAgent(agent)`.
fn provider_of(agent: &Map<String, Value>) -> String {
    text_of(agent, "provider").unwrap_or_default().to_string()
}

/// `agentProviderAccount(agent)`: the account unless it is empty or the default one.
fn provider_account(account: Option<&str>) -> Option<String> {
    account.filter(|account| !account.is_empty() && *account != DEFAULT_PROVIDER_ACCOUNT_ID).map(str::to_string)
}

fn label(provider: &str) -> &'static str {
    super::drivers::provider_name(provider)
}

fn efforts(model: &Value) -> Vec<&str> {
    model
        .get("supportedReasoningEfforts")
        .and_then(Value::as_array)
        .map(|efforts| efforts.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

fn model_id(model: &Value) -> Option<&str> {
    model.get("id").and_then(Value::as_str)
}

/// `{ provider, model, providerAccountId? }`.
fn choice(provider: &str, model: &str, account: Option<&str>) -> Value {
    let mut record = Map::new();
    record.insert("provider".into(), json!(provider));
    record.insert("model".into(), json!(model));
    if let Some(account) = account {
        record.insert("providerAccountId".into(), json!(account));
    }
    Value::Object(record)
}

/// `this.#conversation.requireKnownAgent(agentId)`: a visible agent.
fn require_known_agent(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<()> {
    if crate::lifecycle::list_agents(host)?.iter().any(|agent| text_of(agent, "id") == Some(agent_id)) {
        return Ok(());
    }
    Err(AgentError::new(text_with("error.agent.unknown", &[("id", Param::Text(agent_id))])))
}

// ---------- the mailbox (AGENT-MAILBOX) ----------

fn has_unfinished_delivery(host: &Arc<AgentHost>, agent_id: &str) -> bool {
    host.mailbox().with(|mailbox| mailbox.has_unfinished_delivery(agent_id))
}

fn has_started_delivery(host: &Arc<AgentHost>, agent_id: &str) -> bool {
    host.mailbox().with(|mailbox| mailbox.has_started_delivery(agent_id))
}

/// `findDeliveriesByTurn(agentId, turnId).length > 0`.
fn turn_has_deliveries(host: &Arc<AgentHost>, agent_id: &str, turn_id: &str) -> AgentResult<bool> {
    host.mailbox().with(|mailbox| Ok(!mailbox.find_deliveries_by_turn(agent_id, turn_id)?.is_empty()))
}

/// `startingDeliveriesForAgent(agentId, taskId).length > 0` (`None`: any lane).
fn has_starting_deliveries(host: &Arc<AgentHost>, agent_id: &str, task_id: Option<&str>) -> AgentResult<bool> {
    let lane = task_id.map(Some);
    host.mailbox().with(|mailbox| Ok(!mailbox.starting_deliveries_for_agent(agent_id, lane)?.is_empty()))
}

/// The turn id of `mailbox.nextQueued(agentId)` for a model switch note: the delivery id unless the delivery resumes
/// after a usage limit or continues a plan.
fn next_queued_turn(host: &Arc<AgentHost>, agent_id: &str) -> Option<String> {
    let next = host.mailbox().with(|mailbox| mailbox.next_queued(agent_id, None)).ok().flatten()?;
    let flag = |key: &str| next.get(key).is_some_and(|value| value.as_bool().unwrap_or(!value.is_null()));
    if flag("resumeAfterUsageLimit") || flag("planContinuation") {
        return None;
    }
    next.get("delivery").and_then(|delivery| delivery.get("id")).and_then(Value::as_str).map(str::to_string)
}

// ---------- the channels and the thread lifecycle (other owners) ----------

/// `channels.store.contextThreadsForAgent(agentId)`: no channel task exists yet (AGENT-TASKS).
fn channel_context_threads(_host: &Arc<AgentHost>, _agent_id: &str) -> Vec<String> {
    Vec::new()
}

/// `channels.noteModelSwitch(agentId, text, itemType)`: no channel task exists yet (AGENT-TASKS).
fn note_channel_model_switch(_host: &Arc<AgentHost>, _agent_id: &str, _text: &str, _item_type: &str) {}

/// `channels.wake()`: no channel task exists yet (AGENT-TASKS).
async fn channels_wake(_host: &Arc<AgentHost>) -> AgentResult<()> {
    Ok(())
}

/// `#threads.readWorkSteps(session)` (`runtime:threads.readWorkSteps`): the work steps of the session that the
/// switch replaces, read from its provider while the provider has the thread loaded; `None` when it has not. The
/// thread lifecycle logs a failed read and gives `None`; a failed engine call (the engines did not start, a port that
/// is not answered yet: `handoffToolSteps.readCapturedSteps`, RT-WIRE3) is logged here too, and the switch goes on
/// without the steps.
async fn read_work_steps(host: &Arc<AgentHost>, session: &Value) -> AgentResult<Option<String>> {
    match crate::engine_routes::thread_calls::request(host, "readWorkSteps", json!({ "session": session })).await {
        Ok(Value::String(steps)) => Ok(Some(steps)),
        Ok(_) => Ok(None),
        Err(error) => {
            tracing::warn!(error = %error.message, "The work steps of a replaced provider session were not read.");
            Ok(None)
        }
    }
}

/// `#threads.saveWorkSteps(session, steps)` (`runtime:threads.saveWorkSteps`): a failure is only logged.
async fn save_work_steps(host: &Arc<AgentHost>, session: &Value, steps: &str) -> AgentResult<()> {
    let params = json!({ "session": session, "captured": steps });
    if let Err(error) = crate::engine_routes::thread_calls::request(host, "saveWorkSteps", params).await {
        tracing::warn!(error = %error.message, "The work steps of a replaced provider session were not saved.");
    }
    Ok(())
}

// ---------- the parts of #applyAgentUpdate ----------

/// `#settleStaleTaskTurns(agentId)`: a working task turn that no provider runs ends as interrupted.
async fn settle_stale_task_turns(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<()> {
    let snapshots =
        host.conversation().with(host, |runtime| runtime.working_task_snapshots(agent_id)).map_err(AgentError::new)?;
    let mut stale = Vec::new();
    for snapshot in snapshots {
        let turn_id = snapshot.get("activeTurnId").and_then(Value::as_str).filter(|id| !id.is_empty());
        let thread_id = snapshot.get("threadId").and_then(Value::as_str).filter(|id| !id.is_empty());
        let (Some(turn_id), Some(thread_id)) = (turn_id, thread_id) else { continue };
        if host.turns().turn_started_at(turn_id).is_some() || host.turns().is_completing(turn_id) {
            continue;
        }
        if turn_has_deliveries(host, agent_id, turn_id)? {
            continue;
        }
        let task_id = crate::threads::tasks::task_for_thread(host, thread_id)?;
        if has_starting_deliveries(host, agent_id, task_id.as_deref())? {
            continue;
        }
        stale.push((turn_id.to_string(), thread_id.to_string()));
    }
    for (turn_id, thread_id) in stale {
        tracing::warn!(agent_id, turn_id, "A task turn that no provider runs held the agent. It ends as interrupted.");
        host.turns().settle_orphaned_turn(host, agent_id, Some(&thread_id), &turn_id, "interrupted").await;
    }
    Ok(())
}

/// `#accountPin(input, move, initiatingAgentId, next)`: `Some(value)` sets `pinnedAccountId` (`null` clears it),
/// `None` leaves it.
fn account_pin(
    host: &AgentHost,
    input: &Map<String, Value>,
    move_: Option<&str>,
    initiating_agent_id: Option<&str>,
    next: Option<&Value>,
) -> Option<Value> {
    if move_.is_some() || truthy(input, "leaveUsageLimit") {
        return None;
    }
    if initiating_agent_id.is_none() {
        return (has(input, "provider") || has(input, "model") || has(input, "providerAccountId")).then_some(Value::Null);
    }
    if !has(input, "providerAccountId") {
        return None;
    }
    let agent_id = text_of(input, "agentId").unwrap_or_default();
    let Some(next) = next.filter(|next| pooled(host, next, agent_id)) else { return Some(Value::Null) };
    if let Some(account) = next.get("providerAccountId").and_then(Value::as_str).filter(|account| !account.is_empty()) {
        return Some(json!(account));
    }
    Some(if text_of(input, "providerAccountId") == Some(DEFAULT_PROVIDER_ACCOUNT_ID) {
        json!(DEFAULT_PROVIDER_ACCOUNT_ID)
    } else {
        Value::Null
    })
}

/// `withoutRuntimeFields(update)`.
fn without_runtime_fields(update: &Map<String, Value>) -> Map<String, Value> {
    let mut fields = update.clone();
    for key in RUNTIME_UPDATE_KEYS {
        if key != "agentId" {
            fields.shift_remove(key);
        }
    }
    fields
}

/// `#returnWithChosenEffort(agent, effort)`.
fn return_with_chosen_effort(host: &AgentHost, agent: Option<&Agent>, effort: Option<&str>) -> Option<Value> {
    let agent = agent?;
    let return_to = agent.get("usageLimitReturn").filter(|value| value.is_object())?;
    let effort = effort?;
    if Some(effort) == text_of(agent, "reasoningEffort") {
        return None;
    }
    let model = agent_models(host, return_to)
        .into_iter()
        .find(|option| option.get("provider") == return_to.get("provider") && option.get("id") == return_to.get("model"));
    if model.is_some_and(|model| !efforts(&model).contains(&effort)) {
        return None;
    }
    let mut next = return_to.as_object().cloned().unwrap_or_default();
    next.insert("reasoningEffort".into(), json!(effort));
    Some(Value::Object(next))
}

fn folders(agent: &Map<String, Value>, key: &str) -> String {
    agent
        .get(key)
        .and_then(Value::as_array)
        .map(|folders| folders.iter().map(js_string).collect::<Vec<_>>().join("\n"))
        .unwrap_or_default()
}

/// `String(value)` of a list item for `Array.prototype.join`.
fn js_string(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

fn not_false(agent: &Map<String, Value>, key: &str) -> bool {
    agent.get(key) != Some(&Value::Bool(false))
}

/// `agent[key] ?? defaults[key]`.
fn with_default(agent: &Map<String, Value>, key: &str, defaults: &Value) -> Value {
    match agent.get(key) {
        Some(value) if !value.is_null() => value.clone(),
        _ => defaults.get(key).cloned().unwrap_or(Value::Null),
    }
}

/// `standingProfileChanged(previous, agent, defaults)` (`profile-save.ts`).
pub fn standing_profile_changed(previous: Option<&Agent>, agent: &Agent, defaults: &Value) -> bool {
    let Some(previous) = previous else { return true };
    ["name", "title", "description", "workspacePath", "provider"].iter().any(|key| previous.get(*key) != agent.get(*key))
        || (text_of(previous, "access") == Some("workspace")) != (text_of(agent, "access") == Some("workspace"))
        || folders(previous, "additionalFolders") != folders(agent, "additionalFolders")
        || folders(previous, "excludedFolders") != folders(agent, "excludedFolders")
        || not_false(previous, "computerUse") != not_false(agent, "computerUse")
        || not_false(previous, "memory") != not_false(agent, "memory")
        || with_default(previous, "allowAutomation", defaults) != with_default(agent, "allowAutomation", defaults)
        || with_default(previous, "quickAcknowledgement", defaults)
            != with_default(agent, "quickAcknowledgement", defaults)
}

/// `agentBrowserProfile(agent)`, compared by `sameAgentBrowserProfile`.
fn browser_profile(agent: &Map<String, Value>) -> (String, Option<String>) {
    if let Some(profile) = agent.get("browserProfileId") {
        return ("profile".into(), Some(profile.to_string()));
    }
    if agent.get("ownBrowserSession") == Some(&Value::Bool(true)) {
        return ("agent".into(), None);
    }
    ("shared".into(), None)
}

/// `agentTaskLimit(agent, hostDefault)`.
fn agent_task_limit(host: &Arc<AgentHost>, agent: &Agent) -> u32 {
    let concurrent = codebot_runtime::thread_lifecycle::provider::descriptor(text_of(agent, "provider").unwrap_or_default())
        .concurrent_turns;
    if !concurrent {
        return 1;
    }
    match agent.get("taskLimit").and_then(Value::as_f64) {
        Some(limit) => limit as u32,
        None => crate::threads::deps::default_task_limit(host),
    }
}

/// `#appendModelSwitchMarker(agent, reason, left, spent)`: a note in the chat (and in the waiting channel tasks) that
/// the agent moved to another model.
pub fn append_model_switch_marker(host: &Arc<AgentHost>, agent: &Agent, reason: &str, left: Option<&Value>, spent: bool) {
    let agent_value = Value::Object(agent.clone());
    let joined = agent_model_choice(&agent_value);
    let account_only =
        left.is_some_and(|left| left.get("provider") == joined.get("provider") && left.get("model") == joined.get("model"));
    let status = crate::status::get_status(host);
    let visibility = host.providers().model_visibility();
    let name = |choice: &Value, email: bool| -> String {
        let provider = choice.get("provider").and_then(Value::as_str).unwrap_or_default();
        let model_id = choice.get("model").and_then(Value::as_str).unwrap_or_default();
        let model = visibility
            .model_name(provider, model_id)
            .or_else(|| {
                agent_models(host, choice)
                    .into_iter()
                    .find(|option| option.get("provider") == choice.get("provider") && option.get("id") == choice.get("model"))
                    .and_then(|option| option.get("name").and_then(Value::as_str).map(str::to_string))
            })
            .unwrap_or_else(|| model_id.to_string());
        if !account_only {
            return model;
        }
        let id = choice.get("providerAccountId").and_then(Value::as_str).unwrap_or(DEFAULT_PROVIDER_ACCOUNT_ID);
        let account = status
            .get("providers")
            .and_then(Value::as_array)
            .and_then(|rows| rows.iter().find(|row| row.get("id").and_then(Value::as_str) == Some(provider)))
            .and_then(|row| row.get("accounts"))
            .and_then(Value::as_array)
            .and_then(|accounts| accounts.iter().find(|account| account.get("id").and_then(Value::as_str) == Some(id)));
        let label = account.and_then(|account| account.get("label")).and_then(Value::as_str).filter(|label| !label.is_empty());
        let email = if email { account.and_then(|account| account.get("email")).and_then(Value::as_str) } else { None };
        match label.or(email).filter(|name| !name.is_empty()) {
            Some(account) => format!("{account} · {model}"),
            None => model,
        }
    };
    let note = |email: bool| -> String {
        let model = name(&joined, email);
        if spent && let Some(left) = left {
            let previous = name(left, email);
            return text_with(
                "status.agent.modelSwitchedForSpentBalance",
                &[("previous", Param::Text(&previous)), ("model", Param::Text(&model))],
            );
        }
        if reason == "model-removed" {
            let previous = name(left.unwrap_or(&joined), email);
            return text_with(
                "status.agent.modelSwitchedForRemovedModel",
                &[("previous", Param::Text(&previous)), ("model", Param::Text(&model))],
            );
        }
        text_with(model_switch_text(reason), &[("model", Param::Text(&model))])
    };
    let agent_id = text_of(agent, "id").unwrap_or_default().to_string();
    let item_type = model_switch_item_type(reason);
    let note_text = note(true);
    note_channel_model_switch(host, &agent_id, &note(false), &item_type);
    let mut message = Map::new();
    message.insert("id".into(), json!(format!("model-switch-{}", uuid::Uuid::new_v4())));
    if let Some(turn_id) = next_queued_turn(host, &agent_id) {
        message.insert("turnId".into(), json!(turn_id));
    }
    message.insert("author".into(), json!("system"));
    message.insert("source".into(), json!("system"));
    message.insert("text".into(), json!(note_text));
    message.insert("createdAt".into(), json!(codebot_db::schema::iso_from_millis(codebot_db::schema::now_millis())));
    message.insert("status".into(), json!("completed"));
    message.insert("itemType".into(), json!(item_type));
    if let Err(error) =
        crate::conversation::append_system_message(host, &agent_id, Value::Object(message), "thread.model-switched")
    {
        let reported = crate::host::ReportedError::error(error.message, None);
        host.emit_error("model_switch_marker_failed", &reported, Some(&agent_id), None, None);
    }
}

/// `#modelForAccount(choice, accountId)`: the model to use on another account when the account does not list the
/// agent's model.
pub(crate) fn model_for_account(host: &AgentHost, agent: &Agent, account_id: Option<&str>) -> Option<(String, String)> {
    let provider = provider_of(agent);
    let model = text_of(agent, "model").unwrap_or_default();
    let lists = |models: &[Value]| {
        models.iter().any(|option| option.get("provider").and_then(Value::as_str) == Some(provider.as_str()) && model_id(option) == Some(model))
    };
    let models = agent_models(host, &choice(&provider, "", account_id));
    let own = host.providers().account_models(&provider, text_of(agent, "providerAccountId"));
    if lists(&models) || !lists(&own) {
        return None;
    }
    let chosen = new_agent_starting_model(&provider, &models, &preference(host))?;
    let effort = text_of(agent, "reasoningEffort").unwrap_or_default();
    let effort = if efforts(chosen).contains(&effort) {
        effort.to_string()
    } else {
        chosen.get("defaultReasoningEffort").and_then(Value::as_str).unwrap_or_default().to_string()
    };
    Some((model_id(chosen).unwrap_or_default().to_string(), effort))
}

/// `#withAccountModel(input)`: a change of the account alone also moves to a model of the new account when the agent's
/// model is only on the old one.
pub fn with_account_model(host: &AgentHost, input: Map<String, Value>) -> AgentResult<Map<String, Value>> {
    if !has(&input, "providerAccountId") || has(&input, "model") || has(&input, "provider") {
        return Ok(input);
    }
    let agent_id = text_of(&input, "agentId").unwrap_or_default();
    let Some(agent) = host.store()?.get(agent_id) else { return Ok(input) };
    let Some((model, effort)) = model_for_account(host, &agent, text_of(&input, "providerAccountId")) else {
        return Ok(input);
    };
    let mut next = input;
    next.insert("model".into(), json!(model));
    next.insert("reasoningEffort".into(), json!(effort));
    Ok(next)
}

/// What the validation of the update found.
struct Validated {
    previous: Option<Agent>,
    requested_model: Option<Value>,
    requested_provider: Option<String>,
    previous_account: Option<String>,
    requested_account: Option<String>,
}

/// The refusal of a provider or account change while the agent works (`idleRefusal(previous)`).
fn idle_refusal(host: &Arc<AgentHost>, agent_id: &str, previous: &Agent, move_: Option<&str>) -> AgentResult<Option<String>> {
    let has_pending_work = if move_.is_none() && host.usage_limits().may_drain(agent_id) {
        has_unfinished_delivery(host, agent_id)
    } else {
        has_started_delivery(host, agent_id)
    };
    let (working, tasks) = host
        .conversation()
        .with(host, |runtime| {
            let working = runtime
                .any_working_snapshot(agent_id)
                .and_then(|snapshot| snapshot.get("activeTurnId").and_then(Value::as_str).map(str::to_string));
            (working, runtime.working_task_snapshots(agent_id).len())
        })
        .map_err(AgentError::new)?;
    let active_turn = match working {
        Some(turn) => Some(turn),
        None => match text_of(previous, "threadId").filter(|thread| !thread.is_empty()) {
            Some(thread) => {
                let store = host.store()?;
                store.database().with(|db| {
                    codebot_db::conversation_queries::read_active_turn_id(db.connection(), agent_id, Some(thread))
                })?
            }
            None => None,
        },
    };
    if tasks > 0 {
        return Ok(Some(text("error.agent.waitForTasksBeforeProviderChange")));
    }
    if has_pending_work || active_turn.is_some_and(|turn| !turn.is_empty()) {
        return Ok(Some(text("error.agent.waitBeforeProviderChange")));
    }
    Ok(None)
}

fn require_idle(host: &Arc<AgentHost>, agent_id: &str, previous: &Agent, move_: Option<&str>) -> AgentResult<()> {
    match idle_refusal(host, agent_id, previous, move_)? {
        Some(refusal) => Err(AgentError::new(refusal)),
        None => Ok(()),
    }
}

/// The `validate agent update` step.
fn validate(
    host: &Arc<AgentHost>,
    input: &Map<String, Value>,
    move_: Option<&str>,
    queue_while_busy: bool,
) -> AgentResult<Validated> {
    let agent_id = text_of(input, "agentId").unwrap_or_default();
    require_known_agent(host, agent_id)?;
    let runtime = host.providers();
    let previous = host.store()?.get(agent_id);
    let model_provider = text_of(input, "provider").map(str::to_string).or_else(|| previous.as_ref().map(provider_of));
    let requested_model = match some_text(input, "model") {
        Some(wanted) => {
            let listed = crate::status::list_models(host).into_iter().find(|model| {
                model_id(model) == Some(wanted)
                    && model_provider.as_deref().is_none_or(|provider| {
                        provider.is_empty() || model.get("provider").and_then(Value::as_str) == Some(provider)
                    })
            });
            listed.or_else(|| {
                let provider = model_provider.as_deref().filter(|provider| !provider.is_empty())?;
                let account = if has(input, "providerAccountId") {
                    text_of(input, "providerAccountId")
                } else {
                    previous.as_ref().and_then(|previous| text_of(previous, "providerAccountId"))
                };
                runtime.account_models(provider, account).into_iter().find(|model| model_id(model) == Some(wanted))
            })
        }
        None => None,
    };
    if let Some(wanted) = some_text(input, "model")
        && requested_model.is_none()
    {
        let providers = runtime.status().get("providers").and_then(Value::as_array).cloned().unwrap_or_default();
        return Err(model_unavailable_error(wanted, model_provider.as_deref(), &crate::status::list_models(host), &providers));
    }
    let requested_provider = text_of(input, "provider")
        .map(str::to_string)
        .or_else(|| requested_model.as_ref().and_then(|model| model.get("provider").and_then(Value::as_str)).map(str::to_string))
        .or_else(|| previous.as_ref().and_then(|previous| text_of(previous, "provider")).map(str::to_string));
    if let (Some(provider), Some(model)) = (some_text(input, "provider"), requested_model.as_ref())
        && model.get("provider").and_then(Value::as_str) != Some(provider)
    {
        return Err(AgentError::new(text("error.agent.modelProviderMismatch")));
    }
    let confined_provider = requested_provider.clone().or_else(|| previous.as_ref().map(provider_of));
    let provider_move = matches!(move_, None | Some("next-turn") | Some("pool"))
        && previous.as_ref().is_some_and(|previous| confined_provider.as_deref() != Some(provider_of(previous).as_str()));
    let access = match input.get("access") {
        Some(access) if !access.is_null() => access.as_str().map(str::to_string),
        _ if provider_move => previous.as_ref().and_then(|previous| text_of(previous, "access")).map(str::to_string),
        _ => None,
    };
    if access.as_deref() == Some("workspace")
        && let Some(provider) = confined_provider.as_deref()
        && super::failover::workspace_only_unavailable(provider)
    {
        let key = if crate::status::platform_can_confine_processes() { "error.agent.workspaceOnlyNotConfined" } else { "error.agent.workspaceOnlyMacOnly" };
        return Err(AgentError::new(text(key)));
    }
    if let (Some(provider), Some(previous)) = (requested_provider.as_deref(), previous.as_ref())
        && !provider.is_empty()
        && provider != provider_of(previous)
    {
        if some_text(input, "model").is_none() || some_text(input, "provider").is_none() {
            return Err(AgentError::new("Changing provider requires an atomic provider and model selection."));
        }
        if !queue_while_busy {
            require_idle(host, agent_id, previous, move_)?;
        }
    }
    let previous_account = previous.as_ref().and_then(|previous| provider_account(text_of(previous, "providerAccountId")));
    let requested_account = if has(input, "providerAccountId") {
        provider_account(text_of(input, "providerAccountId"))
    } else if previous.as_ref().is_some_and(|previous| requested_provider.as_deref() != Some(provider_of(previous).as_str())) {
        None
    } else {
        previous_account.clone()
    };
    if let Some(account) = requested_account.as_deref()
        && has(input, "providerAccountId")
        && requested_provider
            .as_deref()
            .filter(|provider| !provider.is_empty())
            .is_none_or(|provider| !runtime.has_provider_account(provider, account))
    {
        let provider = requested_provider.as_deref().filter(|provider| !provider.is_empty()).map(label).unwrap_or("");
        return Err(AgentError::new(text_with("error.provider.accountNotFound", &[("provider", Param::Text(provider))])));
    }
    if let Some(previous) = previous.as_ref()
        && requested_account != previous_account
        && !queue_while_busy
    {
        require_idle(host, agent_id, previous, move_)?;
    }
    Ok(Validated { previous, requested_model, requested_provider, previous_account, requested_account })
}

/// `#applyFieldsNow(input, initiatingAgentId)`: the settings of the update that are not about the model, now.
async fn apply_fields_now(
    host: &Arc<AgentHost>,
    input: &Map<String, Value>,
    initiating_agent_id: Option<&str>,
) -> AgentResult<Agent> {
    Box::pin(apply_agent_update(host, without_runtime_fields(input), initiating_agent_id, None, false)).await
}

/// `#applyAgentUpdate(input, initiatingAgentId, move, queueWhileBusy)`: `move` is the `ModelMove` (`"return"`,
/// `"provider-error"`, `"next-turn"`, `"pool"`, ...), `None` for a change of the user or of an agent.
pub async fn apply_agent_update(
    host: &Arc<AgentHost>,
    input: Map<String, Value>,
    initiating_agent_id: Option<&str>,
    move_: Option<&str>,
    queue_while_busy: bool,
) -> AgentResult<Agent> {
    let returning = move_ == Some("return");
    let failing_over = move_ == Some("provider-error");
    let agent_id = text_of(&input, "agentId").unwrap_or_default().to_string();
    let handed_over_threads = |previous: &Agent| -> AgentResult<Vec<String>> {
        let mut threads: Vec<String> =
            text_of(previous, "threadId").filter(|thread| !thread.is_empty()).map(str::to_string).into_iter().collect();
        threads.extend(crate::threads::tasks::thread_ids_for_agent(host, &agent_id)?);
        threads.extend(channel_context_threads(host, &agent_id));
        Ok(threads)
    };
    if has(&input, "provider") || has(&input, "model") || has(&input, "providerAccountId") {
        settle_stale_task_turns(host, &agent_id).await?;
    }
    let Validated { previous, requested_model, requested_provider, previous_account, requested_account } =
        validate(host, &input, move_, queue_while_busy)?;
    let runtime = Arc::clone(host.providers());
    let store = host.store()?;
    let account_changed = previous.is_some() && requested_account != previous_account;
    let next_model_id = requested_model
        .as_ref()
        .and_then(model_id)
        .map(str::to_string)
        .or_else(|| previous.as_ref().and_then(|previous| text_of(previous, "model")).map(str::to_string));
    let custom_agent_changed = previous.as_ref().is_some_and(|previous| {
        requested_provider.as_deref() == Some("acp")
            && provider_of(previous) == "acp"
            && next_model_id.as_deref().is_some_and(|next| {
                super::model_choice::custom_agent_id_of_model(next)
                    != super::model_choice::custom_agent_id_of_model(text_of(previous, "model").unwrap_or_default())
            })
    });
    let requested = requested_provider.as_deref().filter(|provider| !provider.is_empty());
    let handover_needed = previous.as_ref().is_some_and(|previous| {
        requested.is_some_and(|provider| provider != provider_of(previous) || account_changed || custom_agent_changed)
    });
    let runtime_fields =
        has(&input, "provider") || has(&input, "model") || has(&input, "reasoningEffort") || has(&input, "providerAccountId");
    let queueable = queue_while_busy && previous.is_some() && !truthy(&input, "leaveUsageLimit");
    let runtime_only = input.keys().all(|key| RUNTIME_UPDATE_KEYS.contains(&key.as_str()));
    let provider_bound = input.keys().any(|key| PROVIDER_BOUND_UPDATE_KEYS.contains(&key.as_str()));
    let next_choice = match (previous.as_ref(), requested) {
        (Some(previous), Some(provider)) => Some(choice(
            provider,
            next_model_id.as_deref().unwrap_or_else(|| text_of(previous, "model").unwrap_or_default()),
            requested_account.as_deref(),
        )),
        _ => None,
    };
    let pin = account_pin(host, &input, move_, initiating_agent_id, next_choice.as_ref());
    let queue = |pending_runtime: Value| -> AgentResult<Agent> {
        let mut update = Map::new();
        update.insert("agentId".into(), json!(agent_id));
        update.insert("pendingRuntime".into(), pending_runtime);
        if let Some(pin) = &pin {
            update.insert("pinnedAccountId".into(), pin.clone());
        }
        let agent = store.update_agent(&update, initiating_agent_id)?;
        crate::lifecycle::emit_agents_changed(host)?;
        crate::engine_routes::drain::schedule_drain(host, &agent_id);
        Ok(agent)
    };
    let queued_effort = |effort: &str, model: Option<&Value>| -> Value {
        match model {
            Some(model) if !efforts(model).contains(&effort) => model.get("defaultReasoningEffort").cloned().unwrap_or(Value::Null),
            _ => json!(effort),
        }
    };
    if queueable
        && !provider_bound
        && runtime_fields
        && handover_needed
        && let (Some(previous), Some(provider)) = (previous.as_ref(), requested)
        && idle_refusal(host, &agent_id, previous, move_)?.is_some()
    {
        runtime.ensure_provider(provider).await?;
        if has(&input, "provider") || has(&input, "model") {
            runtime.require_provider_on(provider)?;
        }
        if !runtime_only {
            apply_fields_now(host, &input, initiating_agent_id).await?;
        }
        let pending_effort = text_of(&input, "reasoningEffort")
            .or_else(|| previous.get("pendingRuntime").and_then(|pending| pending.get("reasoningEffort")).and_then(Value::as_str))
            .or_else(|| text_of(previous, "reasoningEffort"))
            .unwrap_or_default();
        let mut pending = Map::new();
        pending.insert("provider".into(), json!(provider));
        pending.insert("model".into(), json!(next_model_id));
        pending.insert("reasoningEffort".into(), queued_effort(pending_effort, requested_model.as_ref()));
        if let Some(account) = &requested_account {
            pending.insert("providerAccountId".into(), json!(account));
        }
        return queue(Value::Object(pending));
    }
    let queued = previous.as_ref().and_then(|previous| previous.get("pendingRuntime")).filter(|queued| queued.is_object()).cloned();
    if queueable
        && runtime_only
        && !handover_needed
        && !has(&input, "provider")
        && !has(&input, "providerAccountId")
        && let Some(queued) = queued.as_ref()
        && match requested_model.as_ref() {
            Some(model) => model.get("provider") == queued.get("provider"),
            None => has(&input, "reasoningEffort"),
        }
    {
        let queued_model = requested_model.clone().or_else(|| {
            agent_models(host, queued)
                .into_iter()
                .find(|model| model.get("provider") == queued.get("provider") && model.get("id") == queued.get("model"))
        });
        let mut pending = queued.as_object().cloned().unwrap_or_default();
        if let Some(model) = requested_model.as_ref() {
            pending.insert("model".into(), model.get("id").cloned().unwrap_or(Value::Null));
        }
        let effort = text_of(&input, "reasoningEffort")
            .or_else(|| queued.get("reasoningEffort").and_then(Value::as_str))
            .unwrap_or_default();
        pending.insert("reasoningEffort".into(), queued_effort(effort, queued_model.as_ref()));
        return queue(Value::Object(pending));
    }
    let limits = host.usage_limits();
    let was_held = !limits.may_drain(&agent_id);
    let mut captures: Vec<(Value, String)> = Vec::new();
    if handover_needed
        && let (Some(provider), Some(previous)) = (requested, previous.as_ref())
    {
        runtime.ensure_provider(provider).await?;
        let mut sessions = Vec::new();
        for thread_id in handed_over_threads(previous)? {
            let listed = store.database().with(|db| codebot_db::thread_misc::ProviderSessions::new(db).list(&thread_id))?;
            sessions.extend(listed);
        }
        for session in sessions.into_iter().filter(|session| session.get("state").and_then(Value::as_str) == Some("active")) {
            if let Some(steps) = read_work_steps(host, &session).await? {
                captures.push((session, steps));
            }
        }
        require_idle(host, &agent_id, previous, move_)?;
    }
    if let Some(provider) = requested
        && (some_text(&input, "provider").is_some() || some_text(&input, "model").is_some())
    {
        runtime.require_provider_on(provider)?;
    }
    let previous_choice = previous.as_ref().map(|previous| agent_model_choice(&Value::Object(previous.clone())));
    let moved = match (previous_choice.as_ref(), next_choice.as_ref()) {
        (Some(left), Some(right)) => !same_model_choice(left, right),
        _ => false,
    };
    let leaving = moved && truthy(&input, "leaveUsageLimit") && (was_held || failing_over);
    let spent_balance = failing_over && previous_choice.as_ref().is_some_and(|choice| limits.is_spent(&usage_limit_of(choice)));
    // `undefined` (no change), `null` (clear) or the choice to return to.
    let return_to: Option<Value> = match (leaving, previous.as_ref(), previous_choice.as_ref()) {
        (true, Some(previous), Some(previous_choice)) => {
            match previous.get("usageLimitReturn").filter(|value| !value.is_null()) {
                Some(saved) => Some(saved.clone()),
                None if spent_balance => Some(Value::Null),
                None => {
                    let mut target = previous_choice.as_object().cloned().unwrap_or_default();
                    target.insert("reasoningEffort".into(), previous.get("reasoningEffort").cloned().unwrap_or(Value::Null));
                    if failing_over {
                        target.insert("cause".into(), json!("provider-error"));
                    }
                    let fast = truthy(previous, "fastMode");
                    if fast {
                        target.insert("fastMode".into(), json!(true));
                    }
                    if fast && truthy(previous, "ultrafast") {
                        target.insert("ultrafast".into(), json!(true));
                    }
                    Some(Value::Object(target))
                }
            }
        }
        _ if move_ == Some("pool") => previous.as_ref().and_then(|previous| previous.get("usageLimitReturn").cloned()),
        _ => None,
    };
    let returns_to_next = match (return_to.as_ref().filter(|value| !value.is_null()), next_choice.as_ref()) {
        (Some(return_to), Some(next)) => same_model_choice(return_to, next),
        _ => false,
    };
    let usage_limit_return: Option<Value> = if returning || returns_to_next {
        Some(Value::Null)
    } else if return_to.is_some() || moved || truthy(&input, "leaveUsageLimit") {
        return_to.clone()
    } else {
        return_with_chosen_effort(host, previous.as_ref(), text_of(&input, "reasoningEffort"))
    };
    let mut update = input.clone();
    if let Some(model) = requested_model.as_ref()
        && some_text(&input, "provider").is_none()
    {
        update.insert("provider".into(), model.get("provider").cloned().unwrap_or(Value::Null));
    }
    if previous.is_some() && (account_changed || has(&input, "providerAccountId")) {
        update.insert("providerAccountId".into(), requested_account.clone().map_or(Value::Null, Value::String));
    }
    if let Some(usage_limit_return) = usage_limit_return {
        update.insert("usageLimitReturn".into(), usage_limit_return);
    }
    if runtime_fields && (queue_while_busy || handover_needed) {
        update.insert("pendingRuntime".into(), Value::Null);
    }
    if let Some(pin) = &pin {
        update.insert("pinnedAccountId".into(), pin.clone());
    }
    let agent = store.update_agent(&update, initiating_agent_id)?;
    if let Some(previous) = previous.as_ref()
        && browser_profile(previous) != browser_profile(&agent)
    {
        crate::lifecycle::close_browser_tabs(host, &agent).await;
    }
    if moved && (leaving || returning) {
        let reason = if leaving {
            if failing_over { "provider-error" } else { "usage-limit" }
        } else if previous
            .as_ref()
            .and_then(|previous| previous.get("usageLimitReturn"))
            .and_then(|saved| saved.get("cause"))
            .and_then(Value::as_str)
            == Some("provider-error")
        {
            "provider-error-ended"
        } else {
            "usage-limit-ended"
        };
        append_model_switch_marker(host, &agent, reason, previous_choice.as_ref(), leaving && spent_balance);
    }
    let profile_changed = standing_profile_changed(previous.as_ref(), &agent, &store.agent_defaults());
    let new_id = text_of(&agent, "id").unwrap_or_default().to_string();
    let active_session = store.active_provider_session(&new_id)?;
    let provider_changed = handover_needed;
    if let Some(previous) = previous.as_ref()
        && provider_changed
    {
        for thread_id in handed_over_threads(previous)? {
            store.database().with(|db| crate::ports::database::deactivate_provider_sessions(db, &thread_id))?;
        }
        for (session, steps) in &captures {
            save_work_steps(host, session, steps).await?;
        }
    } else if let Some(session) = active_session.as_ref()
        && (some_text(&input, "model").is_some() || some_text(&input, "reasoningEffort").is_some())
    {
        let session_id = session.get("id").and_then(Value::as_str).unwrap_or_default();
        let thread_id = session.get("threadId").and_then(Value::as_str).unwrap_or_default();
        let model = text_of(&agent, "model").unwrap_or_default();
        let effort = text_of(&agent, "reasoningEffort").unwrap_or_default();
        let now = codebot_db::schema::iso_from_millis(codebot_db::schema::now_millis());
        store.database().with(|db| {
            codebot_db::thread_misc::ProviderSessions::new(db).update_config(session_id, thread_id, model, effort, &now)
        })?;
    }
    let had_pending = previous.as_ref().and_then(|previous| previous.get("pendingRuntime")).is_some_and(truthy_value);
    if had_pending && !agent.get("pendingRuntime").is_some_and(truthy_value) {
        crate::engine_routes::drain::schedule_drain(host, &new_id);
    }
    if profile_changed {
        crate::memories::unload_agent_threads(host, &new_id);
    }
    if let Some(previous) = previous.as_ref()
        && lock_enforced(&Value::Object(previous.clone()))
        && !lock_enforced(&Value::Object(agent.clone()))
    {
        crate::attention::step(host, |registry, ports| registry.answer_granted_requests(ports))?;
    }
    crate::lifecycle::emit_agents_changed(host)?;
    if provider_changed
        || previous.as_ref().is_some_and(|previous| agent_task_limit(host, previous) != agent_task_limit(host, &agent))
    {
        crate::threads::tasks::changed(host, &new_id)?;
        crate::engine_routes::drain::schedule_drain(host, &new_id);
    }
    let is_held = !limits.may_drain(&new_id);
    if provider_changed || was_held != is_held {
        crate::status::emit_runtime_snapshot(host);
    }
    if was_held && !is_held {
        crate::engine_routes::drain::schedule_drain(host, &new_id);
        if let Err(error) = channels_wake(host).await {
            let reported = crate::host::ReportedError::error(error.message, None);
            host.emit_error("usage_limit_release_failed", &reported, Some(&new_id), None, None);
        }
    } else if !was_held && is_held {
        let ids = vec![new_id.clone()];
        let _sent = host.spawn(move |host| async move {
            if let Err(error) = crate::engine_routes::limits::settle_held_queues(&host, &ids).await {
                let reported = crate::host::ReportedError::error(error.message, None);
                host.emit_error("usage_limit_hold_failed", &reported, ids.first().map(String::as_str), None, None);
            }
        });
    } else if provider_changed && !is_held {
        crate::engine_routes::drain::schedule_drain(host, &new_id);
    } else if is_held && has(&input, "backupModels") {
        crate::engine_routes::drain::schedule_drain(host, &new_id);
        crate::status::emit_runtime_snapshot(host);
    }
    Ok(agent)
}

/// JavaScript truthiness of a value.
fn truthy_value(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::String(text) => !text.is_empty(),
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0 && !number.is_nan()),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(value: Value) -> Agent {
        value.as_object().cloned().unwrap_or_default()
    }

    #[test]
    fn runtime_fields_go_and_the_rest_stays() {
        let input = agent(json!({ "agentId": "a", "model": "m", "provider": "p", "access": "full", "leaveUsageLimit": true }));
        assert_eq!(Value::Object(without_runtime_fields(&input)), json!({ "agentId": "a", "access": "full" }));
    }

    #[test]
    fn a_standing_profile_change_is_seen() {
        let defaults = json!({ "allowAutomation": true, "quickAcknowledgement": false });
        let before = agent(json!({ "name": "A", "provider": "codex", "additionalFolders": ["/x"] }));
        assert!(standing_profile_changed(None, &before, &defaults));
        assert!(!standing_profile_changed(Some(&before), &before.clone(), &defaults));
        let explicit = agent(json!({ "name": "A", "provider": "codex", "additionalFolders": ["/x"], "allowAutomation": true }));
        assert!(!standing_profile_changed(Some(&before), &explicit, &defaults));
        let moved = agent(json!({ "name": "A", "provider": "claude", "additionalFolders": ["/x"] }));
        assert!(standing_profile_changed(Some(&before), &moved, &defaults));
        let memory = agent(json!({ "name": "A", "provider": "codex", "additionalFolders": ["/x"], "memory": false }));
        assert!(standing_profile_changed(Some(&before), &memory, &defaults));
    }

    #[test]
    fn browser_profiles_compare_by_kind_and_id() {
        assert_eq!(browser_profile(&agent(json!({}))), ("shared".into(), None));
        assert_eq!(browser_profile(&agent(json!({ "ownBrowserSession": true }))), ("agent".into(), None));
        assert_eq!(
            browser_profile(&agent(json!({ "ownBrowserSession": true, "browserProfileId": "p1" }))),
            ("profile".into(), Some("\"p1\"".into()))
        );
    }
}
