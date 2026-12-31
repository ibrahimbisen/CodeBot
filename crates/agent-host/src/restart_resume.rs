use std::time::Duration;
use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};

use codebot_restart_guard::plan::{self, Item, Unit, Working};
use serde_json::{Value, json};

use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::mailbox::queries::Chat;
use crate::mailbox::{EnqueueInput, Io};
use crate::tools::host_env::HostEnv;

pub use codebot_runtime::delivery::AUTOMATIC_RESTART_PREFIX as MESSAGE_PREFIX;

const BATCH: usize = 2;
const BATCH_EVERY_MS: u64 = 20_000;
const TOO_OLD_MS: u64 = 24 * 60 * 60 * 1000;

#[derive(Default)]
pub struct State {
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    stopped: HashSet<String>,
    written: Option<Working>,
    next_send_ms: u64,
}

impl State {
    fn inner(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub fn note_stopped(host: &Arc<AgentHost>, turn_id: &str) {
    let listed = {
        let state = host.restart();
        let mut inner = state.inner();
        inner.stopped.insert(turn_id.to_string());
        inner.written.is_some()
    };
    if let Err(error) = plan::note_stopped_turn(host.user_data(), turn_id) {
        tracing::warn!(%error, "A stopped turn was not saved for a restart.");
    }
    if listed {
        write_working(host);
    }
}

fn write_working(host: &Arc<AgentHost>) {
    match working(host) {
        Ok(working) => {
            if host.restart().inner().written.as_ref() != Some(&working) {
                match plan::save_working(host.user_data(), &working) {
                    Ok(()) => host.restart().inner().written = Some(working),
                    Err(error) => tracing::warn!(%error, "The list of working agents was not saved."),
                }
            }
        }
        Err(error) => tracing::warn!(error = %error.message, "The working agents could not be read."),
    }
}

fn agent_of(host: &AgentHost, agent_id: &str) -> Option<serde_json::Map<String, Value>> {
    let agent = host.store().ok()?.get(agent_id)?;
    agent.get("hiddenAt").is_none_or(Value::is_null).then_some(agent)
}

fn waits(host: &Arc<AgentHost>, agent_id: &str) -> bool {
    crate::goals::waiting_for_user(host, agent_id).is_some()
}

fn people_of(host: &Arc<AgentHost>, agent_id: &str, turn_id: Option<&str>, delivery: Option<&Value>) -> Option<Vec<String>> {
    let mut deliveries: Vec<Value> = delivery.into_iter().cloned().collect();
    if let Some(turn_id) = turn_id {
        let asked = crate::turn_origins::asked_by_turn(host, agent_id, turn_id).ok()?;
        if !asked.complete {
            return None;
        }
        deliveries.extend(asked.deliveries);
    }
    let asked = crate::turn_origins::with_requests_of_waits(host, deliveries).ok()?;
    if !asked.complete {
        return None;
    }
    all_people(host, &asked.deliveries)
}

fn all_people(host: &Arc<AgentHost>, deliveries: &[Value]) -> Option<Vec<String>> {
    let mut people = crate::member_rules::people_behind_deliveries(host, &HostEnv::detached(host), deliveries).ok()?;
    people.sort();
    Some(people)
}

fn join_same_chats(mut units: Vec<Unit>) -> Vec<Unit> {
    units.sort_by(|a, b| (&a.agent_id, a.channel, &a.task_id).cmp(&(&b.agent_id, b.channel, &b.task_id)));
    units.dedup_by(|next, kept| {
        let same = kept.same_chat(next);
        if same {
            kept.also_for(next.people.take());
        }
        same
    });
    units
}

fn delivery_units(host: &Arc<AgentHost>) -> AgentResult<Vec<Unit>> {
    let stopped = host.restart().inner().stopped.clone();
    let handed_over = crate::usage_handoff::handed_over(host);
    let contexts = host.mailbox().with(|mailbox| mailbox.unresolved_deliveries())?;
    let mut units = Vec::new();
    for context in contexts {
        let delivery = &context["delivery"];
        let (Some(id), Some(agent_id)) = (delivery["id"].as_str(), delivery["recipientAgentId"].as_str()) else { continue };
        let was_stopped = stopped.contains(id) || delivery["turnId"].as_str().is_some_and(|turn| stopped.contains(turn));
        if was_stopped || handed_over.contains(id) {
            continue;
        }
        units.push(Unit {
            agent_id: agent_id.to_string(),
            task_id: host.mailbox().with(|mailbox| mailbox.task_id_for_delivery(id)),
            channel: !context["channelId"].is_null(),
            waiting: false,
            people: people_of(host, agent_id, delivery["turnId"].as_str(), Some(&context)),
        });
    }
    Ok(units)
}

pub fn working(host: &Arc<AgentHost>) -> AgentResult<Working> {
    let stopped = host.restart().inner().stopped.clone();
    let mut units = delivery_units(host)?;
    let active = host.conversation().with(host, |runtime| runtime.active_snapshots()).unwrap_or_default();
    for (agent_id, snapshot) in active {
        let Some(turn) = snapshot.get("activeTurnId").and_then(Value::as_str) else { continue };
        if stopped.contains(turn) {
            continue;
        }
        let Some(agent) = agent_of(host, &agent_id) else { continue };
        let thread = snapshot.get("threadId").and_then(Value::as_str);
        let task_id = match thread.filter(|thread| agent.get("threadId").and_then(Value::as_str) != Some(thread)) {
            Some(thread) => crate::threads::tasks::store(host).task_for_thread(thread)?.map(|task| task.task_id),
            None => None,
        };
        let people = people_of(host, &agent_id, Some(turn), None);
        units.push(Unit { agent_id, task_id, channel: false, waiting: false, people });
    }
    for agent_id in host.turns().background_agent_ids() {
        if units.iter().all(|unit| unit.agent_id != agent_id) {
            units.push(Unit { agent_id, task_id: None, channel: false, waiting: false, people: None });
        }
    }
    units.retain(|unit| agent_of(host, &unit.agent_id).is_some());
    for unit in &mut units {
        unit.waiting = waits(host, &unit.agent_id);
    }
    Ok(Working { units: join_same_chats(units) })
}

pub fn before_recovery(host: &Arc<AgentHost>) {
    let data = host.user_data();
    host.restart().inner().stopped.extend(plan::stopped_turns(data));
    let mut resume = plan::resume(data);
    let Some(end) = resume.open_end.take() else { return };
    match delivery_units(host) {
        Ok(units) => units.into_iter().for_each(|unit| resume.add(unit, end)),
        Err(error) => tracing::warn!(error = %error.message, "The turns of the last run could not be read."),
    }
    if let Err(error) = plan::save_resume(data, &resume) {
        tracing::warn!(%error, "The list of agents to go on with was not saved.");
    }
}

pub fn will_continue(host: &Arc<AgentHost>, agent_id: &str, task_id: Option<&str>) -> bool {
    let now = codebot_restart_guard::now_ms();
    plan::resume(host.user_data())
        .items
        .iter()
        .filter(|item| item.unit.agent_id == agent_id && item.unit.task_id.as_deref() == task_id)
        .any(|item| now.saturating_sub(item.ended_at) <= TOO_OLD_MS)
}

pub async fn tick(host: &Arc<AgentHost>, now: u64, free_memory_percent: Option<u64>) {
    if host.is_stopping() {
        return;
    }
    codebot_restart_guard::app::beat(host.user_data());
    if !*host.initialization().lock().await {
        return;
    }
    write_working(host);
    send_next(host, now, free_memory_percent).await;
}

fn done(host: &Arc<AgentHost>, item: &Item) {
    let mut resume = plan::resume(host.user_data());
    resume.items.retain(|known| known != item);
    if let Err(error) = plan::save_resume(host.user_data(), &resume) {
        tracing::warn!(%error, "The list of agents to go on with was not saved.");
    }
}

pub async fn send_next(host: &Arc<AgentHost>, now: u64, free_memory_percent: Option<u64>) {
    let resume = plan::resume(host.user_data());
    if resume.items.is_empty() || resume.open_end.is_some() {
        return;
    }
    let data = host.user_data();
    if !codebot_restart_guard::enabled(data) {
        let _ = plan::save_resume(data, &plan::Resume::default());
        return;
    }
    let mut sent = 0;
    for item in resume.items {
        if now.saturating_sub(item.ended_at) > TOO_OLD_MS {
            say_too_old(host, &item);
            done(host, &item);
            continue;
        }
        if sent >= BATCH || now < host.restart().inner().next_send_ms {
            break;
        }
        if free_memory_percent.is_some_and(|free| free < codebot_claude::agent::MemoryHoldLimits::default().below_percent) {
            host.restart().inner().next_send_ms = now + BATCH_EVERY_MS;
            break;
        }
        match send(host, &item).await {
            Ok(went) => {
                sent += usize::from(went);
                done(host, &item);
            }
            Err(error) => {
                tracing::warn!(agent_id = %item.unit.agent_id, error = %error.message, "An agent could not be told to go on.");
                host.restart().inner().next_send_ms = now + BATCH_EVERY_MS;
                break;
            }
        }
    }
    if sent > 0 {
        host.restart().inner().next_send_ms = now + BATCH_EVERY_MS;
    }
}

fn clock(at: u64, started: u64) -> String {
    let zoned = |ms: u64| {
        let time = jiff::Timestamp::from_millisecond(i64::try_from(ms).unwrap_or_default()).unwrap_or_default();
        jiff::tz::TimeZone::system().to_datetime(time)
    };
    let (at, started) = (zoned(at), zoned(started));
    let format = if at.date() == started.date() { "%H:%M" } else { "%H:%M on %-d %B" };
    at.strftime(format).to_string()
}

fn message(item: &Item) -> String {
    let group = if item.unit.channel { " Your work for a group chat also stopped; it shows as paused there." } else { "" };
    format!(
        "CodeBot stopped unexpectedly at {} and started again at {}. Please check what was finished, then continue the work you were doing. Background agents and commands from before have stopped; start them again if you still need them.{group}",
        clock(item.ended_at, item.started_at),
        clock(item.started_at, item.started_at),
    )
}

async fn send(host: &Arc<AgentHost>, item: &Item) -> AgentResult<bool> {
    let agent_id = item.unit.agent_id.clone();
    let Some(agent) = agent_of(host, &agent_id) else { return Ok(false) };
    if waits(host, &agent_id) || host.mailbox().with(|mailbox| mailbox.has_queued_restart_work(&agent_id)) {
        return Ok(false);
    }
    if let Some(task_id) = &item.unit.task_id
        && crate::threads::tasks::require_open(host, &agent_id, task_id).is_err()
    {
        return Ok(false);
    }
    let id = format!("{MESSAGE_PREFIX}{}-{agent_id}", item.ended_at);
    let provider = crate::providers::runtime::provider_for_agent(&Value::Object(agent));
    match tokio::time::timeout(Duration::from_secs(30), host.providers().ensure_provider(&provider)).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => tracing::warn!(provider, error = %error.message(), "The provider of an agent did not start."),
        Err(_) => tracing::warn!(provider, "The provider of an agent is slow to start."),
    }
    let mut people = match &item.unit.people {
        Some(people) => people.clone(),
        None => {
            let chat = match &item.unit.task_id {
                None if item.unit.channel => Chat::AnyChannel,
                task_id => Chat::Lane(task_id.clone()),
            };
            let deliveries = crate::turn_origins::last_known_askers(host, &agent_id, Some(&chat), "")?;
            all_people(host, &deliveries).ok_or_else(|| AgentError::new("The people of the stopped work could not be read."))?
        }
    };
    people.retain(|person| host.has_smaller_rights(person));
    host.mailbox()
        .enqueue(
            EnqueueInput {
                requester_ids: Some(people),
                sender: json!({ "kind": "agent", "agentId": agent_id }),
                recipient_agent_ids: vec![agent_id.clone()],
                task_id: item.unit.task_id.clone(),
                text: message(item),
                expects_reply: Some(false),
                message_id: Some(id.clone()),
                idempotency_key: Some(id),
                ..EnqueueInput::default()
            },
            Io::Spawn,
        )
        .await
        .map_err(|error| AgentError::new(error.message))?;
    crate::mailbox::sync::emit_queue(host, &agent_id);
    host.schedule_drain(&agent_id);
    tracing::info!(%agent_id, "An agent was told to go on after a restart.");
    Ok(true)
}

fn say_too_old(host: &Arc<AgentHost>, item: &Item) {
    let agent_id = &item.unit.agent_id;
    if item.unit.task_id.is_some() || agent_of(host, agent_id).is_none() {
        return;
    }
    let line = json!({
        "id": format!("{MESSAGE_PREFIX}{}-{agent_id}:old", item.ended_at),
        "author": "system",
        "source": "system",
        "status": "completed",
        "createdAt": codebot_db::schema::now_iso(),
        "itemType": "plan-continuation",
        "text": format!(
            "CodeBot stopped unexpectedly at {} while this agent worked. That is more than a day ago, so CodeBot did not tell it to continue.",
            clock(item.ended_at, item.started_at)
        ),
    });
    let _ = crate::conversation::append_system_message(host, agent_id, line, "restart.too-old");
}
