//! The task dispatch of `ChannelService` (`src/backend/channel-service.ts`): `wake`, the per-channel `pump`, and what
//! they keep (`#pumps`, `#wakeAgain`, `#queuePlaces`, `#heldBehind`, `#waitingForAgents`, `#tryTasks`, `#stopped`).
//! `interruptTasks` and `complete` are in [`super::interrupt`] and [`super::complete`]; the routing turn of a task
//! without an owner is in [`super::routing`].
//!
//! - `wake` is synchronous (TypeScript only reads and forks): the pump of a channel is a job on the agent thread that
//!   is inserted into `#pumps` before it runs (`startImmediately: false`). Its end is signalled to [`await_pump`]
//!   (`Fiber.await(pump)`) after its cleanup (`#pumps.delete`, `#wakeHeldBehind`, the `#wakeAgain` wake).
//! - The pump never goes through `#serialize` (delete waits for it while it holds the queue).
//! - Known differences are listed in [`super::dispatch_hooks`].
use super::commands::{eligible_members, publish};
use super::contract::CHANNEL_PARALLEL_LIMIT;
use super::dispatch_hooks::{DispatchHooks, ServiceDispatchHooks};
use super::service::is_reply_task;
use super::store::{active_assignment, store};
use super::writes::ChannelChange;
use crate::error::AgentResult;
use crate::host::AgentHost;
use crate::mailbox::{EnqueueInput, Io};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use tokio::sync::watch;

/// The private fields of `ChannelService` that the dispatch keeps.
#[derive(Default)]
pub struct DispatchState {
    /// `#pumps`: the end signal of each running pump.
    pumps: Mutex<HashMap<String, watch::Receiver<bool>>>,
    /// `#wakeAgain`.
    wake_again: Mutex<HashSet<String>>,
    /// `#queuePlaces` (insertion order) and `#nextQueuePlace`.
    queue_places: Mutex<Vec<(String, i64)>>,
    next_place: AtomicI64,
    /// `#heldBehind` (insertion order): the waiter, and the channels held behind it.
    held_behind: Mutex<Vec<(String, Vec<String>)>>,
    /// `#waitingForAgents`.
    waiting_for_agents: Mutex<HashSet<String>>,
    /// `#tryTasks`.
    try_tasks: Mutex<HashSet<String>>,
    corrections: Mutex<Vec<String>>,
    /// `#stopped`.
    stopped: AtomicBool,
    /// `#assignmentTerminalWaiters`.
    terminal_waiters: Mutex<HashMap<String, Vec<tokio::sync::oneshot::Sender<()>>>>,
    /// The hooks a test installed ([`set_hooks`]); none: [`ServiceDispatchHooks`].
    hooks: Mutex<Option<Arc<dyn DispatchHooks>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl DispatchState {
    /// `#tryTasks.add(taskId)`.
    pub fn try_task(&self, task_id: &str) {
        lock(&self.try_tasks).insert(task_id.to_string());
    }
    /// `#tryTasks.delete(taskId)`: whether it was there.
    pub fn forget_try_task(&self, task_id: &str) -> bool {
        lock(&self.try_tasks).remove(task_id)
    }
    /// `#tryTasks.has(taskId)`.
    pub fn has_try_task(&self, task_id: &str) -> bool {
        lock(&self.try_tasks).contains(task_id)
    }
    pub(super) fn correct(&self, assignment_id: &str) -> CorrectionInFlight<'_> {
        lock(&self.corrections).push(assignment_id.to_string());
        CorrectionInFlight { state: self, assignment_id: assignment_id.to_string() }
    }
    pub(super) fn is_corrected(&self, assignment_id: &str) -> bool {
        lock(&self.corrections).iter().any(|id| id == assignment_id)
    }
    /// `#wakeAgain.add(channelId)`.
    pub fn wake_again(&self, channel_id: &str) {
        lock(&self.wake_again).insert(channel_id.to_string());
    }
    /// `#wakeAgain.delete(channelId)`.
    pub fn clear_wake_again(&self, channel_id: &str) -> bool {
        lock(&self.wake_again).remove(channel_id)
    }
    /// `#waitingForAgents.delete(channelId)`.
    pub fn clear_waiting_for_agents(&self, channel_id: &str) {
        lock(&self.waiting_for_agents).remove(channel_id);
    }
    /// `#waitingForAgents`: the channels that wait for an agent.
    pub fn waiting_for_agents(&self) -> Vec<String> {
        lock(&self.waiting_for_agents).iter().cloned().collect()
    }
    /// `#pumps.delete`, `#wakeAgain.delete` and `#waitingForAgents.delete` of a deleted channel.
    pub fn forget_pump_state(&self, channel_id: &str) {
        lock(&self.pumps).remove(channel_id);
        lock(&self.wake_again).remove(channel_id);
        lock(&self.waiting_for_agents).remove(channel_id);
    }
    /// `#stopped = true` (`stop`).
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
    }
    fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }
    fn hold_place(&self, task_id: &str) {
        let mut places = lock(&self.queue_places);
        if !places.iter().any(|(id, _)| id == task_id) {
            let place = self.next_place.fetch_add(1, Ordering::SeqCst);
            places.push((task_id.to_string(), place));
        }
    }
    fn release_place(&self, task_id: &str) {
        lock(&self.queue_places).retain(|(id, _)| id != task_id);
    }
    /// `resolveAssignmentTerminal(assignmentId)`.
    pub fn resolve_assignment_terminal(&self, assignment_id: &str) {
        let waiters = lock(&self.terminal_waiters).remove(assignment_id).unwrap_or_default();
        for waiter in waiters {
            let _ = waiter.send(());
        }
    }
    /// A waiter of `waitForAssignmentTerminal` (it ends when [`Self::resolve_assignment_terminal`] runs).
    pub(super) fn terminal_waiter(&self, assignment_id: &str) -> tokio::sync::oneshot::Receiver<()> {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        lock(&self.terminal_waiters).entry(assignment_id.to_string()).or_default().push(sender);
        receiver
    }
}

pub(super) struct CorrectionInFlight<'a> {
    state: &'a DispatchState,
    assignment_id: String,
}

impl Drop for CorrectionInFlight<'_> {
    fn drop(&mut self) {
        let mut corrections = lock(&self.state.corrections);
        if let Some(at) = corrections.iter().position(|id| *id == self.assignment_id) {
            corrections.swap_remove(at);
        }
    }
}

fn state(host: &AgentHost) -> &DispatchState {
    &host.channels().dispatch
}

/// The dispatch hooks: a test's own ([`set_hooks`]), else those of `AgentService`.
pub fn dispatch_hooks(host: &AgentHost) -> Arc<dyn DispatchHooks> {
    if let Some(hooks) = lock(&state(host).hooks).clone() {
        return hooks;
    }
    Arc::new(ServiceDispatchHooks::of(host))
}

/// Puts `hooks` in place of those of `AgentService` (tests).
pub fn set_hooks(host: &AgentHost, hooks: Arc<dyn DispatchHooks>) {
    *lock(&state(host).hooks) = Some(hooks);
}

fn report(host: &AgentHost, error: &crate::error::AgentError) {
    super::hooks(host).error(&error.message);
}

// ---------- helpers of channel-service.ts ----------

/// `settled(task, state)`.
pub fn settled(task: &Value, state: &str) -> bool {
    state == "completed" || (state == "failed" && is_reply_task(task))
}

fn text(value: &Value, key: &str) -> String {
    value[key].as_str().unwrap_or_default().to_string()
}

fn texts(value: &Value) -> Vec<&str> {
    value.as_array().into_iter().flatten().filter_map(Value::as_str).collect()
}

/// `reserves(resource)`.
fn reserves(resource: &str) -> bool {
    resource == "browser" || resource.starts_with("workspace:")
}

/// `resourcesConflict(left, right)`.
pub fn resources_conflict(left: &Value, right: &Value) -> bool {
    let sep = std::path::MAIN_SEPARATOR;
    let right = texts(right);
    texts(left).into_iter().any(|resource| {
        reserves(resource)
            && right.iter().any(|other| {
                resource == *other
                    || (resource.starts_with("workspace:")
                        && other.starts_with("workspace:")
                        && (resource.starts_with(&format!("{other}{sep}")) || other.starts_with(&format!("{resource}{sep}"))))
            })
    })
}

/// `releasedParent(tasks, task, state)`.
pub fn released_parent(tasks: &[Value], task: &Value, state: &str) -> Vec<Value> {
    let Some(parent_id) = task["parentTaskId"].as_str() else { return Vec::new() };
    let Some(parent) = tasks.iter().find(|item| item["id"] == parent_id) else { return Vec::new() };
    if parent["state"] != "waiting" {
        return Vec::new();
    }
    let dependencies = texts(&parent["dependencies"]);
    let all = tasks
        .iter()
        .filter(|item| item["id"].as_str().is_some_and(|id| dependencies.contains(&id)))
        .all(|item| if item["id"] == task["id"] { settled(task, state) } else { settled(item, item["state"].as_str().unwrap_or_default()) });
    if !all {
        return Vec::new();
    }
    let mut released = parent.clone();
    released["state"] = json!("queued");
    released["revision"] = json!(parent["revision"].as_i64().unwrap_or(0) + 1);
    vec![released]
}

/// `requestPerson(request)`: `{ id, name }` of the person who made the request, else none.
pub fn request_person(request: Option<&Value>) -> Option<Value> {
    let author = &request?["author"];
    let id = author["id"].as_str().unwrap_or_default();
    if author["kind"] != "member" || id.starts_with("routine:") || id.starts_with("agent:") {
        return None;
    }
    Some(json!({ "id": author["id"], "name": author["name"] }))
}

/// `#scheduling()`: every task by id, and the active assignments of every channel.
fn scheduling(host: &AgentHost) -> AgentResult<(HashMap<String, Value>, Vec<Value>)> {
    let channels = store(host);
    let mut tasks = HashMap::new();
    let mut assignments = Vec::new();
    for id in channels.ids()? {
        for task in channels.tasks(&id)? {
            tasks.insert(text(&task, "id"), task);
        }
        assignments.extend(channels.assignments(&id)?.into_iter().filter(active_assignment));
    }
    Ok((tasks, assignments))
}

fn channel_turn_limit(dispatch: &dyn DispatchHooks, agent_id: &str) -> i64 {
    dispatch.channel_turn_limit(agent_id).unwrap_or(1)
}

/// `#agentAtChannelLimit(agentId, assignments)`.
fn agent_at_channel_limit(dispatch: &dyn DispatchHooks, agent_id: &str, assignments: &[Value]) -> bool {
    let channel_ids: HashSet<&str> = assignments
        .iter()
        .filter(|assignment| assignment["agentId"].as_str() == Some(agent_id))
        .filter_map(|assignment| assignment["channelId"].as_str())
        .collect();
    i64::try_from(channel_ids.len()).unwrap_or(i64::MAX) >= channel_turn_limit(dispatch, agent_id)
}

/// `#waitsForWork(task, tasks, assignments)`.
fn waits_for_work(dispatch: &dyn DispatchHooks, task: &Value, tasks: &HashMap<String, Value>, assignments: &[Value]) -> bool {
    if let Some(root) = task["rootTaskId"].as_str().and_then(|id| tasks.get(id))
        && matches!(root["state"].as_str(), Some("paused" | "failed" | "cancelled"))
    {
        return true;
    }
    let owner = task["ownerAgentId"].as_str();
    assignments.iter().any(|assignment| {
        assignment["taskId"] == task["id"]
            || (owner.is_some() && assignment["agentId"].as_str() == owner && assignment["channelId"] == task["channelId"])
    }) || owner.is_some_and(|owner| agent_at_channel_limit(dispatch, owner, assignments))
        || assignments.iter().filter(|assignment| assignment["channelId"] == task["channelId"]).count() >= CHANNEL_PARALLEL_LIMIT
        || texts(&task["dependencies"]).into_iter().any(|id| tasks.get(id).is_none_or(|dependency| !settled(dependency, dependency["state"].as_str().unwrap_or_default())))
}

/// `#waiterReady(waiter, tasks, assignments)`.
fn waiter_ready(host: &AgentHost, dispatch: &dyn DispatchHooks, waiter: &Value, tasks: &HashMap<String, Value>, assignments: &[Value]) -> AgentResult<bool> {
    let channel_id = text(waiter, "channelId");
    let Some(owner) = waiter["ownerAgentId"].as_str().filter(|owner| !owner.is_empty()) else { return Ok(false) };
    if waiter["state"] != "queued" || host.channels().commands.is_deleted(&channel_id) {
        return Ok(false);
    }
    if waits_for_work(dispatch, waiter, tasks, assignments) || dispatch.busy(owner, &channel_id) || dispatch.usage_limited(owner) {
        return Ok(false);
    }
    let channel = store(host).channel(&channel_id)?;
    let live = super::hooks(host).agents();
    Ok(channel["archived"] != true
        && channel["members"].as_array().into_iter().flatten().any(|member| member["agentId"].as_str() == Some(owner))
        && live.iter().any(|agent| agent["id"].as_str() == Some(owner)))
}

/// `#olderWaiter(task, tasks, assignments)`.
fn older_waiter(host: &AgentHost, dispatch: &dyn DispatchHooks, task: &Value, tasks: &HashMap<String, Value>, assignments: &[Value]) -> AgentResult<Option<Value>> {
    let task_id = text(task, "id");
    let places = lock(&state(host).queue_places).clone();
    let place = places.iter().find(|(id, _)| *id == task_id).map(|(_, place)| *place);
    for (id, other_place) in places {
        let waiter = tasks.get(&id);
        let Some(waiter) = waiter.filter(|waiter| waiter["state"] == "queued") else {
            state(host).release_place(&id);
            continue;
        };
        if id == task_id || place.is_some_and(|place| other_place > place) {
            continue;
        }
        if resources_conflict(&task["resources"], &waiter["resources"]) && waiter_ready(host, dispatch, waiter, tasks, assignments)? {
            return Ok(Some(waiter.clone()));
        }
    }
    Ok(None)
}

/// `#wakeHeldBehind()`.
fn wake_held_behind(host: &Arc<AgentHost>) -> AgentResult<()> {
    if lock(&state(host).held_behind).is_empty() {
        return Ok(());
    }
    let dispatch = dispatch_hooks(host);
    let (tasks, assignments) = scheduling(host)?;
    let held = lock(&state(host).held_behind).clone();
    for (waiter_id, channel_ids) in held {
        if let Some(waiter) = tasks.get(&waiter_id)
            && waiter_ready(host, dispatch.as_ref(), waiter, &tasks, &assignments)?
        {
            continue;
        }
        lock(&state(host).held_behind).retain(|(id, _)| *id != waiter_id);
        for channel_id in channel_ids {
            wake(host, Some(&channel_id))?;
        }
    }
    Ok(())
}

/// `#releaseHeldAgents(agentIds)`: `wake()`, then `schedule` for each agent.
pub fn release_held_agents(host: &Arc<AgentHost>, agent_ids: &[String]) -> AgentResult<()> {
    wake(host, None)?;
    let hooks = super::hooks(host);
    let mut seen = HashSet::new();
    for agent_id in agent_ids {
        if seen.insert(agent_id) {
            hooks.schedule(agent_id);
        }
    }
    Ok(())
}

/// `#heldByLimit(channelId, task, agentId)`.
pub(super) fn held_by_limit(host: &Arc<AgentHost>, channel_id: &str, task: &Value, agent_id: &str) -> AgentResult<()> {
    let dispatch = dispatch_hooks(host);
    if dispatch.usage_limit_backup(agent_id) {
        super::hooks(host).schedule(agent_id);
        return Ok(());
    }
    if !dispatch.skip_at_limit(task) {
        return Ok(());
    }
    let channels = store(host);
    let skipped = skipped_tasks(host, task)?;
    channels.update(&channels.channel(channel_id)?, ChannelChange { tasks: skipped, ..ChannelChange::default() }, None)?;
    publish(host, channel_id)
}

/// `#skippedTasks(task)`: the task and the queued or waiting tasks of its request without an active assignment, cancelled.
pub(super) fn skipped_tasks(host: &AgentHost, task: &Value) -> AgentResult<Vec<Value>> {
    let channels = store(host);
    let assigned: Vec<String> = channels.assignments(&text(task, "channelId"))?.iter().filter(|a| active_assignment(a)).map(|a| text(a, "taskId")).collect();
    Ok(channels
        .tasks(&text(task, "channelId"))?
        .into_iter()
        .filter(|item| {
            item["id"] == task["id"]
                || (item["requestMessageId"] == task["requestMessageId"]
                    && matches!(item["state"].as_str(), Some("queued" | "waiting"))
                    && !assigned.contains(&text(item, "id")))
        })
        .map(|mut item| {
            item["state"] = json!("cancelled");
            item["revision"] = json!(item["revision"].as_i64().unwrap_or(0) + 1);
            item["error"] = Value::Null;
            item
        })
        .collect())
}

/// `#dispatchOrder(channelId, tasks)`: the tasks that answer a person first, unless one runs for a person already.
fn dispatch_order(host: &AgentHost, channel_id: &str, tasks: Vec<Value>) -> AgentResult<Vec<Value>> {
    let channels = store(host);
    let answers_person = |task: &Value| -> AgentResult<bool> {
        let request = channels.message(channel_id, task["requestMessageId"].as_str().unwrap_or_default())?;
        let owns = request.as_ref().is_some_and(|request| request["taskId"] == task["id"]);
        Ok((task["parentTaskId"].is_null() || owns) && request_person(request.as_ref()).is_some())
    };
    let running: HashSet<String> = channels.assignments(channel_id)?.iter().filter(|a| active_assignment(a)).map(|a| text(a, "taskId")).collect();
    let (mut first, mut rest) = (Vec::new(), Vec::new());
    for task in &tasks {
        let answers = answers_person(task)?;
        if running.contains(&text(task, "id")) && answers {
            return Ok(tasks);
        }
        if task["state"] == "queued" && answers { first.push(task.clone()) } else { rest.push(task.clone()) }
    }
    first.extend(rest);
    Ok(first)
}

// ---------- wake ----------

/// `wake(channelId?)`: a pump runs for each channel (or the given one) that is not archived or deleted; one that runs
/// already runs again when it ends.
pub fn wake(host: &Arc<AgentHost>, channel_id: Option<&str>) -> AgentResult<()> {
    let dispatch = state(host);
    if dispatch.is_stopped() {
        return Ok(());
    }
    let channels = store(host);
    let archived = channels.archived_ids()?;
    for id in channels.ids()? {
        if host.channels().commands.is_deleted(&id) || archived.contains(&id) || channel_id.is_some_and(|only| only != id) {
            continue;
        }
        let (done, signal) = watch::channel(false);
        {
            let mut pumps = lock(&dispatch.pumps);
            if pumps.contains_key(&id) {
                drop(pumps);
                dispatch.wake_again(&id);
                continue;
            }
            pumps.insert(id.clone(), signal);
        }
        let pump_id = id.clone();
        if !host.spawn(move |host| async move { run_pump(host, pump_id, done).await }) {
            lock(&dispatch.pumps).remove(&id);
        }
    }
    Ok(())
}

/// The fiber of `wake`: the pump, then its `Effect.ensuring`.
async fn run_pump(host: Arc<AgentHost>, id: String, done: watch::Sender<bool>) {
    if let Err(error) = pump(&host, &id).await {
        report(&host, &error);
    }
    lock(&state(&host).pumps).remove(&id);
    if let Err(error) = wake_held_behind(&host) {
        report(&host, &error);
    }
    if state(&host).clear_wake_again(&id)
        && let Err(error) = wake(&host, Some(&id))
    {
        report(&host, &error);
    }
    let _ = done.send(true);
}

/// `Fiber.await(pump)` of the pump of the channel, when one runs.
pub async fn await_pump(host: &AgentHost, channel_id: &str) {
    let signal = lock(&state(host).pumps).get(channel_id).cloned();
    if let Some(mut signal) = signal {
        let _ = signal.wait_for(|done| *done).await;
    }
}

/// The pump of a channel is running now (`#pumps.has(channelId)`).
pub fn has_pump(host: &AgentHost, channel_id: &str) -> bool {
    lock(&state(host).pumps).contains_key(channel_id)
}

/// Waits until no pump runs and none is due (a test's settle step).
pub async fn idle(host: &AgentHost) {
    loop {
        let signals: Vec<_> = lock(&state(host).pumps).values().cloned().collect();
        if signals.is_empty() {
            return;
        }
        for mut signal in signals {
            let _ = signal.wait_for(|done| *done).await;
        }
        tokio::task::yield_now().await;
    }
}

/// What the routing of a task decided.
pub(super) enum Routed {
    /// `continue`: the next task.
    Next,
    /// `return`: the channel was deleted meanwhile.
    Stop,
    /// The task has an owner now.
    Owned(Value, Value),
}

/// What the assignment of a task decided.
enum Flow {
    Next,
    Stop,
}

/// `pump(channelId)`.
async fn pump(host: &Arc<AgentHost>, channel_id: &str) -> AgentResult<()> {
    let channels = store(host);
    let hooks = super::hooks(host);
    let dispatch = dispatch_hooks(host);
    let listed = channels.tasks(channel_id)?;
    for candidate in dispatch_order(host, channel_id, listed)? {
        if state(host).is_stopped() || host.channels().commands.is_deleted(channel_id) {
            return Ok(());
        }
        let Some(mut task) = channels.task(channel_id, &text(&candidate, "id"))?.filter(|task| task["state"] == "queued") else { continue };
        let mut channel = channels.channel(channel_id)?;
        if channel["archived"] == true {
            return Ok(());
        }
        if let Some(root) = channels.task(channel_id, &text(&task, "rootTaskId"))?
            && matches!(root["state"].as_str(), Some("paused" | "failed" | "cancelled"))
        {
            continue;
        }
        let owned = |task: &Value| task["ownerAgentId"].as_str().is_some_and(|owner| !owner.is_empty());
        if !owned(&task) {
            let eligible = eligible_members(host, &channel);
            if let [only] = eligible.as_slice() {
                task["ownerAgentId"] = json!(only);
                channels.update(&channel, ChannelChange { tasks: vec![task.clone()], ..ChannelChange::default() }, None)?;
                channel = channels.channel(channel_id)?;
            }
        }
        if !owned(&task) {
            match super::routing::route(host, &dispatch, channel, task.clone()).await? {
                Routed::Next => continue,
                Routed::Stop => return Ok(()),
                Routed::Owned(routed, refreshed) => {
                    task = routed;
                    channel = refreshed;
                }
            }
        }
        let Some(owner) = task["ownerAgentId"].as_str().filter(|owner| !owner.is_empty()).map(str::to_string) else { continue };
        if state(host).forget_try_task(&text(&task, "id")) {
            dispatch.retry(&owner);
        }
        if dispatch.usage_limited(&owner) {
            held_by_limit(host, channel_id, &task, &owner)?;
            continue;
        }
        if dispatch.busy(&owner, channel_id) {
            lock(&state(host).waiting_for_agents).insert(channel_id.to_string());
            continue;
        }
        let member = channel["members"].as_array().into_iter().flatten().any(|member| member["agentId"].as_str() == Some(owner.as_str()));
        if !member || !hooks.agents().iter().any(|agent| agent["id"].as_str() == Some(owner.as_str())) {
            task["state"] = json!("paused");
            task["error"] = json!(crate::texts::text("error.backend.channelAssigneeReassign"));
            channels.update(&channel, ChannelChange { tasks: vec![task.clone()], ..ChannelChange::default() }, None)?;
            publish(host, channel_id)?;
            continue;
        }
        let (all_tasks, all_assignments) = scheduling(host)?;
        if waits_for_work(dispatch.as_ref(), &task, &all_tasks, &all_assignments) {
            continue;
        }
        if all_assignments.iter().any(|assignment| resources_conflict(&task["resources"], &assignment["resources"])) {
            state(host).hold_place(&text(&task, "id"));
            continue;
        }
        if let Some(older) = older_waiter(host, dispatch.as_ref(), &task, &all_tasks, &all_assignments)? {
            state(host).hold_place(&text(&task, "id"));
            let waiter_id = text(&older, "id");
            let mut held = lock(&state(host).held_behind);
            match held.iter_mut().find(|(id, _)| *id == waiter_id) {
                Some((_, channel_ids)) => {
                    if !channel_ids.iter().any(|id| id == channel_id) {
                        channel_ids.push(channel_id.to_string());
                    }
                }
                None => held.push((waiter_id, vec![channel_id.to_string()])),
            }
            continue;
        }
        state(host).release_place(&text(&task, "id"));
        match assign(host, &dispatch, channel_id, &channel, &task, &owner).await? {
            Flow::Next => continue,
            Flow::Stop => return Ok(()),
        }
    }
    Ok(())
}

/// The part of `pump` from the new assignment on: the delivery of the task to its owner.
async fn assign(host: &Arc<AgentHost>, _dispatch: &Arc<dyn DispatchHooks>, channel_id: &str, channel: &Value, task: &Value, owner: &str) -> AgentResult<Flow> {
    let channels = store(host);
    let hooks = super::hooks(host);
    let mut assignment = json!({
        "id": channels.uuid(),
        "channelId": channel_id,
        "taskId": task["id"],
        "agentId": owner,
        "taskRevision": task["revision"],
        "requestMessageId": task["requestMessageId"],
        "resources": task["resources"].clone(),
        "deliveryId": null,
        "turnId": null,
        "state": "starting",
        "throughSequence": 0,
        "summaryVersion": 0,
        "awaitedTaskIds": task["dependencies"].clone(),
        "pendingRevision": null,
        "pendingOutcome": null,
    });
    channels.update(channel, ChannelChange { assignments: vec![assignment.clone()], ..ChannelChange::default() }, None)?;
    let request = channels.message(channel_id, &text(task, "requestMessageId"))?;
    let origin_id = task["sourceMessageIds"].get(0).and_then(Value::as_str).unwrap_or_default();
    let origin = if origin_id.is_empty() || origin_id == text(task, "requestMessageId") { request.clone() } else { channels.message(channel_id, origin_id)? };
    let owns_request = request.as_ref().is_some_and(|request| request["taskId"] == task["id"]);
    let draft_ids: Vec<String> = texts(&task["attachmentDraftIds"]).into_iter().map(str::to_string).collect();
    let committing = owns_request && !draft_ids.is_empty();
    let answers_request = owns_request || (request.is_some() && task["parentTaskId"].is_null());
    let attempt = async {
        let source_paths = if answers_request && !committing { request_attachment_paths(host, request.as_ref()).await? } else { Vec::new() };
        let receipt = host
            .mailbox()
            .enqueue(
                EnqueueInput {
                    sender: json!({ "kind": "user" }),
                    recipient_agent_ids: vec![owner.to_string()],
                    text: super::assignment::assignment_text(task, request.as_ref(), origin.as_ref()),
                    draft_ids: Some(draft_ids.clone()),
                    source_paths: Some(source_paths),
                    channel_id: Some(channel_id.to_string()),
                    idempotency_key: Some(format!("channel-assignment:{}", text(&assignment, "id"))),
                    ..EnqueueInput::default()
                },
                Io::Spawn,
            )
            .await?;
        if host.channels().commands.is_deleted(channel_id) {
            return Ok(Flow::Stop);
        }
        let Some(delivery_id) = receipt["deliveries"].get(0).and_then(|delivery| delivery["id"].as_str()).map(str::to_string) else {
            return Err(crate::error::AgentError::new(crate::texts::text("error.backend.channelDeliveryNotCreated")));
        };
        assignment["deliveryId"] = json!(delivery_id);
        let queued = host.mailbox().with(|mailbox| mailbox.queued_delivery_ids(owner));
        if queued.first() != Some(&delivery_id) {
            let mut order = vec![delivery_id.clone()];
            order.extend(queued.into_iter().filter(|id| *id != delivery_id));
            host.mailbox().with(|mailbox| mailbox.reorder_queue(owner, &order))?;
        }
        if host.channels().commands.is_deleted(channel_id) {
            return Ok(Flow::Stop);
        }
        let latest = channels.tasks(channel_id)?.into_iter().find(|item| item["id"] == task["id"]);
        let still = latest.as_ref().is_some_and(|latest| latest["revision"] == task["revision"] && latest["state"] == "queued")
            && channels.channel(channel_id)?["archived"] != true;
        let consumed = |latest: &Value| {
            let mut latest = latest.clone();
            latest["attachmentDraftIds"] = json!([]);
            latest
        };
        if !still {
            host.mailbox().with(|mailbox| mailbox.cancel_now(owner, &delivery_id))?;
            let context = host.mailbox().with(|mailbox| mailbox.get_delivery(&delivery_id))?;
            let restored = match (&request, &context) {
                (Some(request), Some(context)) if committing => {
                    let mut restored = request.clone();
                    restored["message"]["text"] = context["delivery"]["text"].clone();
                    restored["message"]["attachments"] = context["delivery"]["attachments"].clone();
                    vec![restored]
                }
                _ => Vec::new(),
            };
            let mut interrupted = assignment.clone();
            interrupted["state"] = json!("interrupted");
            channels.update(
                &channels.channel(channel_id)?,
                ChannelChange { assignments: vec![interrupted], tasks: latest.iter().map(consumed).collect(), messages: restored, ..ChannelChange::default() },
                None,
            )?;
            state(host).wake_again(channel_id);
            release_held_agents(host, &[owner.to_string()])?;
            return Ok(Flow::Next);
        }
        let latest = latest.unwrap_or_default();
        let context = host.mailbox().with(|mailbox| mailbox.get_delivery(&delivery_id))?;
        let restored = match (&request, &context) {
            (Some(request), Some(context)) if committing => {
                let mut restored = request.clone();
                restored["message"]["text"] = context["delivery"]["text"].clone();
                restored["message"]["attachments"] = context["delivery"]["attachments"].clone();
                vec![restored]
            }
            _ => Vec::new(),
        };
        channels.update(
            &channels.channel(channel_id)?,
            ChannelChange { assignments: vec![assignment.clone()], tasks: vec![consumed(&latest)], messages: restored, ..ChannelChange::default() },
            None,
        )?;
        publish(host, channel_id)?;
        hooks.schedule(owner);
        Ok(Flow::Next)
    };
    match attempt.await {
        Ok(flow) => Ok(flow),
        Err(_) => {
            fail_assignment(host, channel_id, task, &assignment, committing, request.as_ref())?;
            release_held_agents(host, &[owner.to_string()])?;
            Ok(Flow::Next)
        }
    }
}

/// The `catch` of the assignment in `pump`: the queued delivery is cancelled and the assignment and the task fail.
fn fail_assignment(host: &Arc<AgentHost>, channel_id: &str, task: &Value, assignment: &Value, committing: bool, request: Option<&Value>) -> AgentResult<()> {
    let channels = store(host);
    let owner = text(assignment, "agentId");
    let delivery_id = assignment["deliveryId"].as_str().filter(|id| !id.is_empty()).map(str::to_string);
    if let Some(delivery_id) = &delivery_id {
        let queued = host.mailbox().with(|mailbox| mailbox.get_delivery(delivery_id)).ok().flatten().is_some_and(|context| context["delivery"]["status"] == "queued");
        if queued && let Err(error) = host.mailbox().with(|mailbox| mailbox.cancel_now(&owner, delivery_id)) {
            report(host, &error);
        }
    }
    let tasks = channels.tasks(channel_id)?;
    let latest = tasks.iter().find(|item| item["id"] == task["id"]).cloned();
    let current = latest.as_ref().is_some_and(|latest| latest["revision"] == task["revision"] && latest["state"] == "queued");
    let context = match &delivery_id {
        Some(id) => host.mailbox().with(|mailbox| mailbox.get_delivery(id))?,
        None => None,
    };
    let consumed = |mut item: Value| {
        if context.is_some() {
            item["attachmentDraftIds"] = json!([]);
        }
        item
    };
    let mut failed = assignment.clone();
    failed["state"] = json!("failed");
    let changed_tasks = match &latest {
        Some(latest) if current => {
            let mut item = consumed(latest.clone());
            item["state"] = json!("failed");
            item["error"] = json!("Could not queue this assignment. Resume to try again.");
            let mut changed = vec![item];
            changed.extend(released_parent(&tasks, latest, "failed"));
            changed
        }
        Some(latest) if context.is_some() => {
            let mut item = latest.clone();
            item["attachmentDraftIds"] = json!([]);
            vec![item]
        }
        _ => Vec::new(),
    };
    let messages = match (request, &context) {
        (Some(request), Some(context)) if committing => {
            let mut restored = request.clone();
            restored["message"]["text"] = context["delivery"]["text"].clone();
            restored["message"]["attachments"] = context["delivery"]["attachments"].clone();
            vec![restored]
        }
        _ => Vec::new(),
    };
    channels.update(&channels.channel(channel_id)?, ChannelChange { assignments: vec![failed], tasks: changed_tasks, messages, ..ChannelChange::default() }, None)?;
    publish(host, channel_id)
}

/// `#requestAttachmentPaths(request)`.
async fn request_attachment_paths(host: &Arc<AgentHost>, request: Option<&Value>) -> AgentResult<Vec<String>> {
    let mut paths = Vec::new();
    for attachment in request.map(|request| &request["message"]["attachments"]).and_then(Value::as_array).into_iter().flatten() {
        let id = attachment["id"].as_str().unwrap_or_default();
        if let Some(file) = host.mailbox().resolve_attachment(id, Io::Spawn).await? {
            paths.push(text(&file.to_value(), "path"));
        }
    }
    Ok(paths)
}
