//! The engine ports of the tasks, channels, messaging lanes and waits (AGENT-TASKS), by scope, and the direct hooks of
//! the turn route. The answers are the TS hooks of `AgentService` (`TurnLifecycleOptions.hooks`, the `tasks` of the
//! drain scheduler, the boot recovery hooks and the thread options) with the same arguments, results and error texts.
use crate::error::AgentError;
use crate::host::AgentHost;
use crate::ports::{Answer, PortRequest, PortResult};
use crate::threads::{deps, tasks};
use serde_json::{Value, json};
use std::sync::{Arc, Weak};

/// The answer of a port that needs the host: `error.app.notReady` when the host has gone.
fn alive(weak: &Weak<AgentHost>) -> Result<Arc<AgentHost>, String> {
    weak.upgrade().ok_or_else(|| AgentError::text("error.app.notReady").message)
}

fn failed(error: AgentError) -> String {
    error.message
}

/// The text arguments of a port, as the TS hooks read them (`null` and a missing argument are not text).
fn text_arg(request: &PortRequest<'_>, index: usize) -> Option<String> {
    request.arg(index).as_str().map(str::to_string)
}

type SyncPort = fn(&Arc<AgentHost>, &mut PortRequest<'_>) -> PortResult;

fn answer(host: &Arc<AgentHost>, scope: &'static str, name: &str, port: SyncPort) {
    let weak = Arc::downgrade(host);
    host.ports().answer(scope, name, move |request| port(&alive(&weak)?, request));
}

/// `this.#tasks.taskForThread(threadId)`.
fn task_for_thread(host: &Arc<AgentHost>, request: &mut PortRequest<'_>) -> PortResult {
    let Some(thread_id) = text_arg(request, 0) else {
        return Ok(Value::Null);
    };
    Ok(json!(tasks::task_for_thread(host, &thread_id).map_err(failed)?))
}

/// `this.#tasks.isRoutineThreadId(threadId)`.
fn is_routine_thread_id(host: &Arc<AgentHost>, request: &mut PortRequest<'_>) -> PortResult {
    let Some(thread_id) = text_arg(request, 0) else {
        return Ok(Value::Bool(false));
    };
    Ok(Value::Bool(tasks::is_routine_thread_id(host, &thread_id).map_err(failed)?))
}

/// `this.#tasks.threadId(taskId) !== null`.
fn task_open(host: &Arc<AgentHost>, request: &mut PortRequest<'_>) -> PortResult {
    let Some(task_id) = text_arg(request, 0) else {
        return Ok(Value::Bool(false));
    };
    Ok(Value::Bool(tasks::thread_id(host, &task_id).map_err(failed)?.is_some()))
}

/// `this.#tasks.reporting(taskId)`.
fn task_reporting(host: &Arc<AgentHost>, request: &mut PortRequest<'_>) -> PortResult {
    let task_id = text_arg(request, 0).unwrap_or_default();
    Ok(Value::Bool(tasks::reporting(host, &task_id)))
}

/// `this.#tasks.failed(taskId, this.#mcp.redact(message))`.
fn task_failed(host: &Arc<AgentHost>, request: &mut PortRequest<'_>) -> PortResult {
    let task_id = text_arg(request, 0).unwrap_or_default();
    let message = host.redact_mcp(request.arg(1).as_str().unwrap_or_default());
    tasks::failed(host, &task_id, &message).map_err(failed)?;
    Ok(Value::Null)
}

/// `Effect.runFork(this.#tasks.releaseAfterLostWork(taskId))`: the work goes on after the answer.
fn task_background_lost(host: &Arc<AgentHost>, request: &mut PortRequest<'_>) -> PortResult {
    let task_id = text_arg(request, 0).unwrap_or_default();
    crate::threads::fork(host, move |host| async move {
        if let Err(error) = tasks::release_after_lost_work(&host, &task_id).await {
            tracing::warn!(task_id, error = %error.message, "The held requests of a task with lost work were not released.");
        }
    });
    Ok(Value::Null)
}

/// `this.messaging.inMessagingLane(agentId, threadId)`.
fn in_messaging_lane(host: &Arc<AgentHost>, request: &mut PortRequest<'_>) -> PortResult {
    let agent_id = text_arg(request, 0).unwrap_or_default();
    let thread_id = text_arg(request, 1).unwrap_or_default();
    Ok(Value::Bool(deps::in_messaging_lane(host, &agent_id, &thread_id).map_err(failed)?))
}

/// `this.#waits.list(agentId).waits.some(...)`: a wait asked by one of the deliveries, or woken by one.
fn has_open_wait(host: &Arc<AgentHost>, request: &mut PortRequest<'_>) -> PortResult {
    let agent_id = text_arg(request, 0).unwrap_or_default();
    let delivery_ids: Vec<String> = request
        .arg(1)
        .as_array()
        .map(|ids| ids.iter().filter_map(|id| id.as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    Ok(Value::Bool(deps::has_open_wait(host, &agent_id, &delivery_ids).map_err(failed)?))
}

/// `this.channels.keepForRetry(deliveryId)`.
fn keep_channel_delivery(host: &Arc<AgentHost>, request: &mut PortRequest<'_>) -> PortResult {
    let delivery_id = text_arg(request, 0).unwrap_or_default();
    Ok(Value::Bool(deps::keep_channel_delivery(host, &delivery_id).map_err(failed)?))
}

/// `this.#requeueChannelDelivery(deliveryId, continueWork)` (`channels.requeueForLimit`), which waits.
fn requeue_channel_delivery(host: &Arc<AgentHost>, scope: &'static str) {
    let weak = Arc::downgrade(host);
    host.ports().answer_async(scope, "hooks.requeueChannelDelivery", move |request| {
        let host = match alive(&weak) {
            Ok(host) => host,
            Err(error) => return Answer::Now(Err(error)),
        };
        let delivery_id = text_arg(request, 0).unwrap_or_default();
        let continue_work = request.arg(1).as_bool().unwrap_or(false);
        Answer::Later(Box::pin(async move {
            let requeued = deps::requeue_channel_delivery(&host, &delivery_id, continue_work).await.map_err(failed)?;
            Ok(Value::Bool(requeued))
        }))
    });
}

/// `this.#tasks.executionThreads()`.
fn task_threads(host: &Arc<AgentHost>, _request: &mut PortRequest<'_>) -> PortResult {
    Ok(Value::Array(tasks::execution_threads(host).map_err(failed)?))
}

/// `this.#tasks.openTaskIds(agentId)`.
fn open_task_ids(host: &Arc<AgentHost>, request: &mut PortRequest<'_>) -> PortResult {
    let agent_id = text_arg(request, 0).unwrap_or_default();
    Ok(json!(tasks::open_task_ids(host, &agent_id).map_err(failed)?))
}

/// `this.#tasks.threadId(taskId)`.
fn thread_id(host: &Arc<AgentHost>, request: &mut PortRequest<'_>) -> PortResult {
    let Some(task_id) = text_arg(request, 0) else {
        return Ok(Value::Null);
    };
    Ok(json!(tasks::thread_id(host, &task_id).map_err(failed)?))
}

/// `this.#tasks.oneTurnAtATime(agentId)`.
fn one_turn_at_a_time(host: &Arc<AgentHost>, request: &mut PortRequest<'_>) -> PortResult {
    let agent_id = text_arg(request, 0).unwrap_or_default();
    Ok(Value::Bool(tasks::one_turn_at_a_time(host, &agent_id).map_err(failed)?))
}

/// `this.#tasks.limit(agentId)`.
fn limit(host: &Arc<AgentHost>, request: &mut PortRequest<'_>) -> PortResult {
    let agent_id = text_arg(request, 0).unwrap_or_default();
    Ok(json!(tasks::limit(host, &agent_id).map_err(failed)?))
}

/// `this.#tasks.isRoutineThread(taskId)`.
fn is_routine_task(host: &Arc<AgentHost>, request: &mut PortRequest<'_>) -> PortResult {
    let task_id = text_arg(request, 0).unwrap_or_default();
    Ok(Value::Bool(tasks::is_routine_thread(host, &task_id).map_err(failed)?))
}

/// `this.#tasks.taskReport(taskId)`.
fn task_report(host: &Arc<AgentHost>, request: &mut PortRequest<'_>) -> PortResult {
    let task_id = text_arg(request, 0).unwrap_or_default();
    Ok(tasks::task_report(host, &task_id).map_err(failed)?.unwrap_or(Value::Null))
}

/// `this.#tasks.isBranchThread(threadId)`.
fn branch_thread(host: &Arc<AgentHost>, request: &mut PortRequest<'_>) -> PortResult {
    let thread_id = text_arg(request, 0).unwrap_or_default();
    Ok(Value::Bool(tasks::is_branch_thread(host, &thread_id).map_err(failed)?))
}

/// `isPersonThread(agentId, threadId) && !messaging.store.linkForThread(threadId) && !channels.store.channelForThread(..)`.
fn person_thread(host: &Arc<AgentHost>, request: &mut PortRequest<'_>) -> PortResult {
    let agent_id = text_arg(request, 0).unwrap_or_default();
    let thread_id = text_arg(request, 1).unwrap_or_default();
    let person = tasks::is_person_thread(host, &agent_id, &thread_id).map_err(failed)?
        && !deps::lane_link_for_thread(host, &thread_id).map_err(failed)?
        && !deps::channel_for_thread(host, &thread_id).map_err(failed)?;
    Ok(Value::Bool(person))
}

/// `this.channels.store.channelForThread(threadId) !== null`.
fn channel_thread(host: &Arc<AgentHost>, request: &mut PortRequest<'_>) -> PortResult {
    let thread_id = text_arg(request, 0).unwrap_or_default();
    Ok(Value::Bool(deps::channel_for_thread(host, &thread_id).map_err(failed)?))
}

/// `this.channels.mayDrain(agentId)`: no channel assignment of the agent holds a turn.
fn channels_may_drain(host: &Arc<AgentHost>, request: &mut PortRequest<'_>) -> PortResult {
    let agent_id = text_arg(request, 0).unwrap_or_default();
    Ok(Value::Bool(crate::channels::may_drain(host, &agent_id).map_err(failed)?))
}

/// `this.channels.store.assignmentForDelivery(deliveryId)`.
fn channel_assignment_for_delivery(host: &Arc<AgentHost>, request: &mut PortRequest<'_>) -> PortResult {
    let delivery_id = text_arg(request, 0).unwrap_or_default();
    Ok(deps::channel_assignment_for_delivery(host, &delivery_id).map_err(failed)?.unwrap_or(Value::Null))
}

/// `this.channels.store.context(channelId, agentId)`: the agent's thread of the channel (made the first time).
fn channel_context(host: &Arc<AgentHost>, request: &mut PortRequest<'_>) -> PortResult {
    let channel_id = text_arg(request, 0).unwrap_or_default();
    let agent_id = text_arg(request, 1).unwrap_or_default();
    Ok(crate::channels::store::store(host).context(&channel_id, &agent_id).map_err(failed)?.to_json())
}

/// `this.messaging.threadForDelivery(deliveryId)`: the thread of the delivery's messaging link.
fn messaging_thread_for_delivery(host: &Arc<AgentHost>, request: &mut PortRequest<'_>) -> PortResult {
    let delivery_id = text_arg(request, 0).unwrap_or_default();
    Ok(json!(deps::lane_thread_for_delivery(host, &delivery_id).map_err(failed)?))
}

/// `this.messaging.ownsDelivery(deliveryId)`: the delivery came from a messaging app.
fn messaging_owns_delivery(host: &Arc<AgentHost>, request: &mut PortRequest<'_>) -> PortResult {
    let delivery_id = text_arg(request, 0).unwrap_or_default();
    Ok(Value::Bool(deps::lane_owns_delivery(host, &delivery_id).map_err(failed)?))
}

/// `[...this.channels.store.executionThreads(), ...this.messaging.store.executionThreads()]`.
fn execution_threads(host: &Arc<AgentHost>, _request: &mut PortRequest<'_>) -> PortResult {
    let mut threads: Vec<Value> = crate::channels::store::store(host)
        .execution_threads()
        .map_err(failed)?
        .into_iter()
        .map(|thread| json!({ "id": thread.agent_id, "threadId": thread.thread_id, "channelId": thread.channel_id }))
        .collect();
    threads.extend(deps::lane_execution_threads(host).map_err(failed)?);
    Ok(Value::Array(threads))
}

/// `#deliveryThreadId(deliveryId)`: the channel thread of the delivery's assignment, else its task thread, else its
/// messaging lane.
fn delivery_thread_id(host: &Arc<AgentHost>, request: &mut PortRequest<'_>) -> PortResult {
    let delivery_id = text_arg(request, 0).unwrap_or_default();
    if let Some(assignment) = deps::channel_assignment_for_delivery(host, &delivery_id).map_err(failed)? {
        let channel_id = assignment["channelId"].as_str().unwrap_or_default();
        let agent_id = assignment["agentId"].as_str().unwrap_or_default();
        let context = crate::channels::store::store(host).context(channel_id, agent_id).map_err(failed)?;
        return Ok(json!(context.thread_id));
    }
    if let Some(thread_id) = tasks::thread_for_delivery(host, &delivery_id).map_err(failed)? {
        return Ok(json!(thread_id));
    }
    Ok(json!(deps::lane_thread_for_delivery(host, &delivery_id).map_err(failed)?))
}

/// `this.messaging.deliverySettled(deliveryId, status)`.
fn delivery_settled(host: &Arc<AgentHost>, request: &mut PortRequest<'_>) -> PortResult {
    let delivery_id = text_arg(request, 0).unwrap_or_default();
    let status = text_arg(request, 1).unwrap_or_default();
    deps::lane_delivery_settled(host, &delivery_id, &status).map_err(failed)?;
    Ok(Value::Null)
}

/// The answers of AGENT-TASKS for one engine scope: "turns", "drain", "boot" or "threads".
pub fn register_ports(host: &Arc<AgentHost>, scope: &'static str) {
    match scope {
        "turns" => {
            answer(host, scope, "hooks.taskForThread", task_for_thread);
            answer(host, scope, "hooks.inMessagingLane", in_messaging_lane);
            answer(host, scope, "hooks.isRoutineThread", is_routine_thread_id);
            answer(host, scope, "hooks.taskOpen", task_open);
            answer(host, scope, "hooks.taskBackgroundLost", task_background_lost);
            answer(host, scope, "hooks.taskReporting", task_reporting);
            answer(host, scope, "hooks.taskFailed", task_failed);
            answer(host, scope, "hooks.hasOpenWait", has_open_wait);
            requeue_channel_delivery(host, scope);
            answer(host, scope, "hooks.keepChannelDelivery", keep_channel_delivery);
        }
        "drain" => {
            answer(host, scope, "tasks.openTaskIds", open_task_ids);
            answer(host, scope, "tasks.threadId", thread_id);
            answer(host, scope, "tasks.oneTurnAtATime", one_turn_at_a_time);
            answer(host, scope, "tasks.limit", limit);
            answer(host, scope, "tasks.isRoutineThread", is_routine_task);
            answer(host, scope, "tasks.taskReport", task_report);
            requeue_channel_delivery(host, scope);
            answer(host, scope, "channels.mayDrain", channels_may_drain);
            answer(host, scope, "channels.store.assignmentForDelivery", channel_assignment_for_delivery);
            answer(host, scope, "channels.store.context", channel_context);
            answer(host, scope, "messaging.inMessagingLane", in_messaging_lane);
            answer(host, scope, "messaging.threadForDelivery", messaging_thread_for_delivery);
            answer(host, scope, "messaging.ownsDelivery", messaging_owns_delivery);
        }
        "boot" => {
            answer(host, scope, "hooks.taskThreads", task_threads);
            answer(host, scope, "hooks.isRoutineThread", is_routine_thread_id);
            answer(host, scope, "hooks.taskOpen", task_open);
            answer(host, scope, "hooks.executionThreads", execution_threads);
            answer(host, scope, "hooks.deliveryThreadId", delivery_thread_id);
            answer(host, scope, "hooks.deliverySettled", delivery_settled);
        }
        "threads" => {
            answer(host, scope, "options.routineThread", is_routine_thread_id);
            answer(host, scope, "options.branchThread", branch_thread);
            answer(host, scope, "options.personThread", person_thread);
            answer(host, scope, "options.channelThread", channel_thread);
        }
        _ => {}
    }
}

/// The parts of AGENT-TASKS in `#emit`, the direct hooks of the turn route and the mailbox hooks (`taskOpen`,
/// `channelAssignment`, `threadRequestsChanged`). The TS order of the stages is `channels.event`, `messaging.event`,
/// `tasks.event`.
pub fn install(host: &Arc<AgentHost>) {
    host.intercept_events(tasks::event);
    host.turns().set_task_for_thread(Arc::new(|host, thread_id| match tasks::task_for_thread(host, thread_id) {
        Ok(task_id) => task_id,
        Err(error) => {
            tracing::warn!(thread_id, error = %error.message, "Could not read the task of a thread.");
            None
        }
    }));
    let weak = Arc::downgrade(host);
    host.mailbox().set_task_open(Arc::new(move |task_id| weak.upgrade().is_some_and(|host| is_task_open(&host, task_id))));
    let weak = Arc::downgrade(host);
    let runs = move |agent_id: &str, task_id: &str| weak.upgrade().is_some_and(|host| task_runs_in_provider(&host, agent_id, task_id));
    host.mailbox().with(|mailbox| mailbox.use_task_runs_in_provider(Arc::new(runs)));
    let weak = Arc::downgrade(host);
    host.mailbox()
        .queue_state()
        .set_channel_assignment(Arc::new(move |delivery_id| weak.upgrade().is_some_and(|host| has_channel_assignment(&host, delivery_id))));
    host.mailbox().sync_state().set_thread_requests_changed(Arc::new(thread_requests_changed));
}

/// `#taskRunsInProvider(agentId, taskId)`: the task works although it has no open delivery.
fn task_runs_in_provider(host: &Arc<AgentHost>, agent_id: &str, task_id: &str) -> bool {
    (tasks::reporting(host, task_id) || host.turns().runs_task(agent_id, task_id)) && is_task_open(host, task_id)
}

/// The mailbox hook `taskOpen: (taskId) => this.#tasks.threadId(taskId) !== null`.
pub fn is_task_open(host: &Arc<AgentHost>, task_id: &str) -> bool {
    match tasks::thread_id(host, task_id) {
        Ok(thread_id) => thread_id.is_some(),
        Err(error) => {
            tracing::warn!(task_id, error = %error.message, "Could not read the thread of a task.");
            false
        }
    }
}

/// The queue hook `channelAssignment: (deliveryId) => this.channels.store.assignmentForDelivery(deliveryId)`, asked
/// `!== null`.
pub fn has_channel_assignment(host: &Arc<AgentHost>, delivery_id: &str) -> bool {
    match deps::channel_assignment_for_delivery(host, delivery_id) {
        Ok(assignment) => assignment.is_some(),
        Err(error) => {
            tracing::warn!(delivery_id, error = %error.message, "Could not read the channel assignment.");
            false
        }
    }
}

/// The sync hook `threadRequestsChanged: (agentId) => this.#tasks.changed(agentId)`.
pub fn thread_requests_changed(host: &Arc<AgentHost>, agent_id: &str) {
    if let Err(error) = tasks::changed(host, agent_id) {
        tracing::warn!(agent_id, error = %error.message, "Could not publish the tasks of an agent.");
    }
}
