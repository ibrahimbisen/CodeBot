//! The access end of project sharing: when a member loses the right to write in a chat (an unshare, a lower level, an
//! unticked chat, a deleted or archived project, a moved agent, a removed or disabled member), the work that this member
//! started stops and the queued messages of this member go.
//!
//! The sweep is stateless. It reads the open deliveries of the mailbox, asks the host whether each asking member may
//! still write in the chat of the delivery, and acts on the rest. A turn stops only when every delivery of the turn was
//! asked for by members who lost access. A turn with a delivery of the owner, of a routine, or of a member who still
//! has access runs on. The same sweep runs at start-up and after every change of access.
use crate::host::AgentHost;
use crate::mailbox::queries::EndDelivery;
use codebot_app_services::host::{HostService, SharedChat};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

/// How many times one sweep looks again, because a queued message may start while the sweep runs.
const ROUNDS: usize = 4;

/// How long a turn that the sweep asked to stop is left alone, while it ends.
const STOP_GRACE: std::time::Duration = std::time::Duration::from_secs(20);

/// The most time that one stop gets in a sweep.
const STOP_LIMIT: std::time::Duration = std::time::Duration::from_secs(3);

static ASKED: Mutex<Option<HashMap<String, std::time::Instant>>> = Mutex::new(None);

/// True once for a turn in each grace time: a second sweep does not ask a turn to stop that is already stopping.
fn first_ask(host: &Arc<AgentHost>, agent_id: &str, turn_id: &str) -> bool {
    let mut asked = ASKED.lock().unwrap_or_else(PoisonError::into_inner);
    let asked = asked.get_or_insert_with(HashMap::new);
    let now = std::time::Instant::now();
    asked.retain(|_, at| now.duration_since(*at) < STOP_GRACE);
    asked.insert(format!("{:p}\u{0}{agent_id}\u{0}{turn_id}", Arc::as_ptr(host)), now).is_none()
}

/// A stop that failed may be asked again at once.
fn forget_ask(host: &Arc<AgentHost>, agent_id: &str, turn_id: &str) {
    if let Some(asked) = ASKED.lock().unwrap_or_else(PoisonError::into_inner).as_mut() {
        asked.remove(&format!("{:p}\u{0}{agent_id}\u{0}{turn_id}", Arc::as_ptr(host)));
    }
}

/// The waits before a new sweep after a sweep that could not stop or remove some work. After the last one the sweep
/// gives up until the next change of access.
const RETRY_WAITS: [std::time::Duration; 5] = [
    std::time::Duration::from_secs(2),
    std::time::Duration::from_secs(5),
    std::time::Duration::from_secs(10),
    std::time::Duration::from_secs(20),
    std::time::Duration::from_secs(30),
];

const STARTING_WAIT: std::time::Duration = std::time::Duration::from_millis(500);

/// What one sweep did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Outcome {
    pub removed: usize,
    pub stopped: usize,
    pub failed: usize,
    pub starting: usize,
}

fn chat_of(task: &Option<String>) -> SharedChat<'_> {
    match task {
        Some(task) => SharedChat::Task(task),
        None => SharedChat::Main,
    }
}

/// True when every member who asked for the delivery is a remote member who may no longer write in its chat.
fn ended(service: &dyn HostService, row: &EndDelivery) -> bool {
    !row.people.is_empty()
        && row.people.iter().all(|person| !person.starts_with("local-user:") && service.channel_person_is_remote(person) && !service.sharing_can_write(person, &row.agent_id, chat_of(&row.task_id)))
}

pub fn holds_queue(host: &Arc<AgentHost>, agent_id: &str) -> bool {
    let rows = host.mailbox().with(|mailbox| mailbox.access_end_deliveries());
    holds(host, rows.iter().filter(|row| row.queued && row.agent_id == agent_id))
}

pub fn holds_delivery(host: &Arc<AgentHost>, delivery_id: &str) -> bool {
    let rows = host.mailbox().with(|mailbox| mailbox.access_end_deliveries());
    holds(host, rows.iter().filter(|row| row.id == delivery_id))
}

fn holds<'a>(host: &Arc<AgentHost>, mut rows: impl Iterator<Item = &'a EndDelivery>) -> bool {
    let service = host.services().host();
    let held = service.sharing_ready() && rows.any(|row| ended(service.as_ref(), row));
    if held {
        schedule(host);
    }
    held
}

async fn stop_turn(host: &Arc<AgentHost>, agent_id: &str, turn_id: &str, task_id: Option<&str>) -> bool {
    let stopped = match task_id {
        Some(task_id) => match crate::threads::tasks::require(host, agent_id, task_id) {
            Ok(task) => {
                crate::threads::tasks::mark_stopped(host, task_id, turn_id, true);
                crate::threads::deps::stop_task_turn(host, agent_id, task_id, turn_id, &task.thread_id).await
            }
            Err(error) => Err(error),
        },
        None => crate::delivery::interrupt(host, agent_id, turn_id).await,
    };
    stopped.is_ok()
}

async fn stop_channel_turn(host: &Arc<AgentHost>, agent_id: &str, turn_id: &str) -> bool {
    let snapshot = host.conversation().with(host, |runtime| runtime.snapshot_with_turn(agent_id, turn_id));
    let thread = snapshot.ok().flatten().and_then(|snapshot| snapshot.get("threadId").and_then(Value::as_str).map(str::to_string));
    crate::delivery::interrupt_execution(host, agent_id, turn_id, thread.as_deref()).await.is_ok()
}

/// One sweep. It never fails: a stop or a removal that fails is counted and logged with no name and no text.
pub async fn sweep(host: &Arc<AgentHost>) -> Outcome {
    crate::startup::ready(host).await;
    let service = host.services().host();
    let mut total = Outcome::default();
    if !service.sharing_ready() {
        return total;
    }
    let mut tried: HashSet<String> = HashSet::new();
    for _ in 0..ROUNDS {
        let rows = host.mailbox().with(|mailbox| mailbox.access_end_deliveries());
        // A row is out when its people lost access, or when a limited person asks a provider that runs connected tools
        // by itself ([`crate::external_tools`]).
        let tools: HashSet<String> = rows
            .iter()
            .filter(|row| !row.people.is_empty() && crate::external_tools::refuses(host, &row.agent_id, &row.people))
            .map(|row| row.id.clone())
            .collect();
        let out = |row: &EndDelivery| ended(service.as_ref(), row) || tools.contains(&row.id);
        let lost: Vec<&EndDelivery> = rows.iter().filter(|row| out(row)).collect();
        let mut acted = false;
        for row in lost.iter().filter(|row| row.queued) {
            if !tried.insert(format!("cancel:{}", row.id)) {
                continue;
            }
            acted = true;
            match crate::mailbox::queue_controls::cancel(host, &row.agent_id, &row.id) {
                Ok(()) => total.removed += 1,
                Err(_) => total.failed += 1,
            }
        }
        // A turn stops when every delivery of it lost access, or when one delivery of it has a limited asker and
        // connected tools that cannot be held back.
        let mut turns: HashMap<(&str, &str), (bool, bool, Option<&str>)> = HashMap::new();
        for row in rows.iter().filter(|row| !row.queued) {
            let Some(turn) = row.turn_id.as_deref() else { continue };
            let entry = turns.entry((row.agent_id.as_str(), turn)).or_insert((true, false, row.task_id.as_deref()));
            entry.0 &= ended(service.as_ref(), row);
            entry.1 |= tools.contains(&row.id);
        }
        let channels = crate::external_tools::channel_work(host);
        let mut stops = Vec::new();
        for ((agent_id, turn_id), (all_ended, with_tools, task_id)) in turns {
            if all_ended || with_tools {
                stops.push((agent_id, turn_id, task_id, false));
            }
        }
        stops.extend(channels.iter().filter_map(|row| Some((row.agent_id.as_str(), row.turn_id.as_deref()?, None, true))));
        stops.retain(|(agent_id, turn_id, ..)| tried.insert(format!("stop:{agent_id}:{turn_id}")) && first_ask(host, agent_id, turn_id));
        acted |= !stops.is_empty();
        // One stop that fails or is slow must not delay the others.
        let stops = stops.into_iter().map(|(agent_id, turn_id, task_id, channel)| async move {
            let stop = async {
                if channel { stop_channel_turn(host, agent_id, turn_id).await } else { stop_turn(host, agent_id, turn_id, task_id).await }
            };
            (agent_id, turn_id, tokio::time::timeout(STOP_LIMIT, stop).await.unwrap_or(false))
        });
        for (agent_id, turn_id, done) in futures_util::future::join_all(stops).await {
            if done {
                total.stopped += 1;
            } else {
                total.failed += 1;
                forget_ask(host, agent_id, turn_id);
            }
        }
        total.starting = rows.iter().filter(|row| !row.queued && row.turn_id.is_none() && ended(service.as_ref(), row)).count();
        if !acted {
            break;
        }
    }
    if total.failed > 0 {
        tracing::warn!(failed = total.failed, "The access end could not stop or remove some work.");
    }
    total
}

static RUNNING: Mutex<Option<HashMap<usize, bool>>> = Mutex::new(None);

/// Wakes the wait of a sweep that tries again, when a new change comes.
static WAKE: Mutex<Option<HashMap<usize, Arc<tokio::sync::Notify>>>> = Mutex::new(None);

fn wake_of(key: usize) -> Arc<tokio::sync::Notify> {
    Arc::clone(WAKE.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert_with(HashMap::new).entry(key).or_default())
}

/// Runs a sweep on the agent thread without waiting. Calls that arrive while one runs make it run once more.
pub fn schedule(host: &Arc<AgentHost>) {
    let key = Arc::as_ptr(host) as usize;
    {
        let mut running = RUNNING.lock().unwrap_or_else(PoisonError::into_inner);
        let map = running.get_or_insert_with(HashMap::new);
        if let Some(dirty) = map.get_mut(&key) {
            *dirty = true;
            drop(running);
            wake_of(key).notify_one();
            return;
        }
        map.insert(key, false);
    }
    let started = host.spawn(move |host| async move {
        let mut retries = 0;
        loop {
            let outcome = sweep(&host).await;
            if outcome.failed == 0 && outcome.starting > 0 {
                tokio::time::sleep(STARTING_WAIT).await;
                continue;
            }
            if outcome.failed == 0 {
                retries = 0;
            } else if let Some(wait) = RETRY_WAITS.get(retries) {
                retries += 1;
                // A new change ends the wait: other people must not wait for a stop that fails.
                let wake = wake_of(key);
                tokio::select! {
                    () = tokio::time::sleep(*wait) => {}
                    () = wake.notified() => { retries = 0; }
                }
                continue;
            } else {
                retries = 0;
                tracing::warn!(failed = outcome.failed, "The access end gave up after several tries.");
            }
            let mut running = RUNNING.lock().unwrap_or_else(PoisonError::into_inner);
            let map = running.get_or_insert_with(HashMap::new);
            match map.get_mut(&key) {
                Some(dirty) if *dirty => *dirty = false,
                _ => {
                    map.remove(&key);
                    break;
                }
            }
        }
    });
    if !started {
        RUNNING.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert_with(HashMap::new).remove(&key);
    }
}
