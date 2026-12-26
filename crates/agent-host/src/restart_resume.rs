//! Restart after a crash or freeze, the side of the agent host ([`codebot_restart_guard`]):
//! - while the app runs, the list of the agents that work is on disk ([`tick`], every few seconds);
//! - after an unclean end, each of them gets one automatic message that tells it to go on, a few at a time.
//!
//! The message is in the mailbox with the agent itself as its sender and an id that starts with [`MESSAGE_PREFIX`]. So
//! it never counts as words or an approval of a person, the chat shows it as a line of CodeBot, and it is sent once.
use std::time::Duration;
use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};

use codebot_restart_guard::plan::{self, Item, Unit, Working};
use serde_json::{Value, json};

use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::mailbox::{EnqueueInput, Io};

pub use codebot_runtime::delivery::AUTOMATIC_RESTART_PREFIX as MESSAGE_PREFIX;

/// How many agents start at once, and the time to the next ones.
const BATCH: usize = 2;
const BATCH_EVERY_MS: u64 = 20_000;
/// No agent starts while less of the memory is free (percent).
/// An end that is older than this is only shown.
const TOO_OLD_MS: u64 = 24 * 60 * 60 * 1000;

#[derive(Default)]
pub struct State {
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    /// Turns that somebody stopped: they are not work to go on with.
    stopped: HashSet<String>,
    written: Option<Working>,
    next_send_ms: u64,
}

impl State {
    fn inner(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn note_stopped(&self, turn_id: &str) {
        self.inner().stopped.insert(turn_id.to_string());
    }
}

fn agent_of(host: &AgentHost, agent_id: &str) -> Option<serde_json::Map<String, Value>> {
    let agent = host.store().ok()?.get(agent_id)?;
    // A hidden agent is archived.
    agent.get("hiddenAt").is_none_or(Value::is_null).then_some(agent)
}

fn waits(host: &Arc<AgentHost>, agent_id: &str) -> bool {
    crate::goals::waiting_for_user(host, agent_id).is_some()
}

/// The turns that the mailbox shows as started.
fn delivery_units(host: &Arc<AgentHost>) -> AgentResult<Vec<Unit>> {
    let stopped = host.restart().inner().stopped.clone();
    let contexts = host.mailbox().with(|mailbox| mailbox.unresolved_deliveries())?;
    let mut units = Vec::new();
    for context in contexts {
        let delivery = &context["delivery"];
        let (Some(id), Some(agent_id)) = (delivery["id"].as_str(), delivery["recipientAgentId"].as_str()) else { continue };
        if delivery["turnId"].as_str().is_some_and(|turn| stopped.contains(turn)) {
            continue;
        }
        units.push(Unit {
            agent_id: agent_id.to_string(),
            task_id: host.mailbox().with(|mailbox| mailbox.task_id_for_delivery(id)),
            channel: !context["channelId"].is_null(),
            waiting: false,
        });
    }
    Ok(units)
}

/// The agents that work now: a running turn, a started message, or background work of an ended turn.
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
        units.push(Unit { agent_id, task_id, channel: false, waiting: false });
    }
    for agent_id in host.turns().background_agent_ids() {
        if units.iter().all(|unit| unit.agent_id != agent_id) {
            units.push(Unit { agent_id, task_id: None, channel: false, waiting: false });
        }
    }
    units.retain(|unit| agent_of(host, &unit.agent_id).is_some());
    for unit in &mut units {
        unit.waiting = waits(host, &unit.agent_id);
    }
    units.sort_by(|a, b| (&a.agent_id, a.channel, &a.task_id).cmp(&(&b.agent_id, b.channel, &b.task_id)));
    units.dedup();
    Ok(Working { units })
}

/// Before the recovery of the last run's turns: adds the started turns that the list on disk does not have yet (they
/// began after its last write).
pub fn before_recovery(host: &Arc<AgentHost>) {
    let data = host.user_data();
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

/// Whether the agent's main chat gets the message, or waits for it.
pub fn will_continue(host: &Arc<AgentHost>, agent_id: &str) -> bool {
    let now = codebot_restart_guard::now_ms();
    plan::resume(host.user_data())
        .items
        .iter()
        .any(|item| item.unit.agent_id == agent_id && now.saturating_sub(item.ended_at) <= TOO_OLD_MS)
}

/// Writes the list of the agents that work, then sends the next messages. `now`: Unix time in ms;
/// `free_memory_percent`: `None` when not known.
pub async fn tick(host: &Arc<AgentHost>, now: u64, free_memory_percent: Option<u64>) {
    if host.is_stopping() {
        return;
    }
    // The sign of life for the watcher comes from here: it needs the async runtime and the thread of the agents.
    codebot_restart_guard::app::beat(host.user_data());
    // Before the service started, the state of the last run is still to read.
    if !*host.initialization().lock().await {
        return;
    }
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
    send_next(host, now, free_memory_percent).await;
}

fn done(host: &Arc<AgentHost>, item: &Item) {
    let mut resume = plan::resume(host.user_data());
    resume.items.retain(|known| known != item);
    if let Err(error) = plan::save_resume(host.user_data(), &resume) {
        tracing::warn!(%error, "The list of agents to go on with was not saved.");
    }
}

/// Sends the next few messages.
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

/// False when the agent gets none: it is gone or archived, waits for the person, or goes on already.
async fn send(host: &Arc<AgentHost>, item: &Item) -> AgentResult<bool> {
    let agent_id = item.unit.agent_id.clone();
    let Some(agent) = agent_of(host, &agent_id) else { return Ok(false) };
    if waits(host, &agent_id) || host.mailbox().with(|mailbox| mailbox.has_queued_restart_work(&agent_id)) {
        return Ok(false);
    }
    // A side thread that was closed since: nothing to go on with there.
    if let Some(task_id) = &item.unit.task_id
        && crate::threads::tasks::require_open(host, &agent_id, task_id).is_err()
    {
        return Ok(false);
    }
    let id = format!("{MESSAGE_PREFIX}{}-{agent_id}", item.ended_at);
    let provider = crate::providers::runtime::provider_for_agent(&Value::Object(agent));
    // A provider that hangs at its start must not stop the sign of life. The drain of the queue starts it too.
    match tokio::time::timeout(Duration::from_secs(30), host.providers().ensure_provider(&provider)).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => tracing::warn!(provider, error = %error.message(), "The provider of an agent did not start."),
        Err(_) => tracing::warn!(provider, "The provider of an agent is slow to start."),
    }
    host.mailbox()
        .enqueue(
            EnqueueInput {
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
