//! The thread (task) routes of an agent: `route-agent-tasks.ts`, `route-agent-queue-task.ts`,
//! `route-agent-thread-requests.ts`, `route-agent-thread-queue.ts` and `route-agent-threads.ts` (rename and delete,
//! reads, files, replies, branches, archived threads, older pages), over the app's `agent:tasks:*` channels.
//!
//! Each route needs an agent that the member sees (404) and that the host lists; a change needs `chat` access. A new
//! thread, a message and a reply have the member as sender; the reads and the branches are the member's.
use std::collections::HashSet;
use std::sync::Arc;

use codebot_host_admin::project_shares::Chat;
use codebot_team::error::HttpError;
use codebot_team::host::string_field;
use serde_json::{Map, Value, json};

use super::agent_view::AgentView;
use super::agents::{Caller, TeamAgentApi, require_listed};
use super::{RouteAnswer, RouteRequest, ServiceFailure};
use crate::texts::{Param, text, text_with};

pub const TASKS_CAPABILITY: &str = "agent-tasks-v1";
pub const QUEUE_TASK_CAPABILITY: &str = "agent-queue-task-v1";
pub const THREAD_REQUESTS_CAPABILITY: &str = "agent-thread-requests-v1";
pub const THREAD_QUEUE_CAPABILITY: &str = "agent-thread-queue-v1";
pub const THREADS_CAPABILITY: &str = "agent-threads-v1";
pub const THREAD_READS_CAPABILITY: &str = "agent-thread-reads-v1";
pub const THREAD_FILES_CAPABILITY: &str = "agent-thread-files-v1";
pub const THREAD_REPLIES_CAPABILITY: &str = "agent-thread-replies-v1";
pub const THREAD_BRANCHES_CAPABILITY: &str = "agent-thread-branches-v1";
pub const ARCHIVED_THREADS_CAPABILITY: &str = "agent-archived-threads-v1";
pub const THREAD_PAGES_CAPABILITY: &str = "agent-thread-pages-v1";

/// The capabilities of these routes.
pub const CAPABILITIES: &[&str] = &[
    TASKS_CAPABILITY,
    QUEUE_TASK_CAPABILITY,
    THREAD_REQUESTS_CAPABILITY,
    THREAD_QUEUE_CAPABILITY,
    THREADS_CAPABILITY,
    THREAD_READS_CAPABILITY,
    THREAD_FILES_CAPABILITY,
    THREAD_REPLIES_CAPABILITY,
    THREAD_BRANCHES_CAPABILITY,
    ARCHIVED_THREADS_CAPABILITY,
    THREAD_PAGES_CAPABILITY,
];

/// `QUEUE_HOLD_SIGN_IN_CAPABILITY`.
const QUEUE_HOLD_SIGN_IN: &str = "queue-hold-sign-in-v1";
/// `AGENT_TASK_LIMIT_MAX`.
const TASK_LIMIT_MAX: i64 = 4;
/// `AGENT_THREAD_REQUESTS_LIMIT`, `AGENT_THREAD_BRANCHES_LIMIT`, `AGENT_THREAD_QUEUE_LIMIT`.
const REQUESTS_LIMIT: usize = 50;
const BRANCHES_LIMIT: usize = 50;
const THREAD_QUEUE_LIMIT: usize = 100;
/// `INPUT_LIMITS.messageText`.
const MESSAGE_TEXT_LIMIT: usize = 100_000;
/// `INPUT_LIMITS.agentTasks`.
const AGENT_TASKS_LIMIT: usize = 50;
/// `WEBRTC_FRAME_BODY_BUDGET`.
pub const BODY_BUDGET: usize = codebot_team::framing::MAX_JSON_FRAME_BYTES * 3 / 4;

/// What each route needs: its capability, the text when it is missing, and whether a change needs `chat`.
struct Route {
    capability: &'static str,
    unsupported: &'static str,
}

fn route_of(path: &str) -> Option<Route> {
    let thread = |capability| Route { capability, unsupported: "error.backend.threadRemoteUnsupported" };
    Some(match path {
        "/v1/agent-tasks/list" | "/v1/agent-tasks/read" | "/v1/agent-tasks/start" | "/v1/agent-tasks/send"
        | "/v1/agent-tasks/stop" | "/v1/agent-tasks/close" | "/v1/agent-tasks/reopen" => thread(TASKS_CAPABILITY),
        "/v1/agent-tasks/from-queued-message" => {
            Route { capability: QUEUE_TASK_CAPABILITY, unsupported: "error.team.queuedMessageThreadUnsupported" }
        }
        "/v1/agent-thread-requests/list" => {
            Route { capability: THREAD_REQUESTS_CAPABILITY, unsupported: "error.team.threadRequestsUnsupported" }
        }
        "/v1/agent-thread-queue/list" | "/v1/agent-thread-queue/reorder" => {
            Route { capability: THREAD_QUEUE_CAPABILITY, unsupported: "error.team.threadQueueUnsupported" }
        }
        "/v1/agent-threads/rename" | "/v1/agent-threads/delete" => thread(THREADS_CAPABILITY),
        "/v1/agent-threads/reads" | "/v1/agent-threads/read" => thread(THREAD_READS_CAPABILITY),
        "/v1/agent-threads/start-with-files" | "/v1/agent-threads/send-with-files" => thread(THREAD_FILES_CAPABILITY),
        "/v1/agent-threads/send-reply" => thread(THREAD_REPLIES_CAPABILITY),
        "/v1/agent-threads/branch" | "/v1/agent-threads/branches" => thread(THREAD_BRANCHES_CAPABILITY),
        "/v1/agent-threads/list-archived" => thread(ARCHIVED_THREADS_CAPABILITY),
        "/v1/agent-threads/read-older" => thread(THREAD_PAGES_CAPABILITY),
        _ => return None,
    })
}

/// The routes that read only (no `chat` access needed).
const READ_ONLY: &[&str] = &[
    "/v1/agent-tasks/list",
    "/v1/agent-tasks/read",
    "/v1/agent-threads/branches",
    "/v1/agent-threads/list-archived",
    "/v1/agent-threads/read-older",
    "/v1/agent-threads/reads",
    "/v1/agent-threads/read",
    "/v1/agent-thread-queue/list",
    "/v1/agent-thread-requests/list",
];

fn http(failure: ServiceFailure) -> HttpError {
    failure.into_http()
}

/// A failure whose text is one of `refusals` is 409 (`if (REFUSALS().includes(error.message))`).
fn refused<'a>(refusals: &'a [&'a str]) -> impl Fn(ServiceFailure) -> HttpError + 'a {
    move |failure| match failure {
        ServiceFailure::Failed(message) | ServiceFailure::Input(message)
            if refusals.iter().any(|key| text(key) == message) =>
        {
            HttpError::new(409, message)
        }
        other => http(other),
    }
}

/// `agentTaskWire(task, capabilities)`.
fn task_wire(mut task: Value, capabilities: &HashSet<String>) -> Value {
    if task.get("hold").and_then(Value::as_str) == Some("sign-in")
        && !capabilities.contains(QUEUE_HOLD_SIGN_IN)
        && let Some(fields) = task.as_object_mut()
    {
        fields.insert("hold".into(), json!("agent-busy"));
    }
    task
}

/// `agentTasksWireSnapshot(snapshot, capabilities)`.
pub(crate) fn tasks_wire(mut snapshot: Value, capabilities: &HashSet<String>) -> Value {
    if let Some(tasks) = snapshot.get_mut("tasks").and_then(Value::as_array_mut) {
        for task in tasks.iter_mut() {
            *task = task_wire(std::mem::take(task), capabilities);
        }
    }
    if let Some(limit) = snapshot.get("limit").and_then(Value::as_i64) {
        snapshot["limit"] = json!(limit.min(TASK_LIMIT_MAX));
    }
    snapshot
}

fn tasks_of(snapshot: &Value) -> Vec<Value> {
    snapshot.get("tasks").and_then(Value::as_array).cloned().unwrap_or_default()
}

/// `{ clientMessageId }` when the body has a string.
fn copy_client_message_id(input: &mut Map<String, Value>, body: &Map<String, Value>) {
    if let Some(id) = body.get("clientMessageId").filter(|id| id.is_string()) {
        input.insert("clientMessageId".into(), id.clone());
    }
}

/// `stringArray(body, field)`.
fn string_array(body: &Map<String, Value>, field: &str, limit: usize) -> Result<Value, HttpError> {
    match body.get(field) {
        None => Ok(json!([])),
        Some(Value::Array(items)) if items.len() <= limit && items.iter().all(Value::is_string) => {
            Ok(Value::Array(items.clone()))
        }
        Some(_) => Err(HttpError::new(400, format!("{field} is invalid."))),
    }
}

fn byte_len(value: &Value) -> usize {
    codebot_team::js::stringify(value).len()
}

/// One page of archived chats, and how many raw pages a limited member's read looks at.
const ARCHIVED_PAGE: usize = 50;
const ARCHIVED_RAW_PAGES: usize = 100;

/// The thread routes; `None` when no route matches.
pub async fn route_threads(
    request: &RouteRequest<'_>,
    agents: Option<&Arc<dyn TeamAgentApi>>,
    view: &AgentView,
) -> Result<Option<RouteAnswer>, HttpError> {
    let path = request.path;
    if request.method != "POST" {
        return Ok(None);
    }
    let Some(route) = route_of(path) else { return Ok(None) };
    let Some(agents) = agents.filter(|_| request.has(route.capability)) else {
        return Err(HttpError::new(400, text(route.unsupported)));
    };
    let body = request.body()?;
    let agent_id = string_field(&body, "agentId", false, 128)?;
    if view.hidden.contains(&agent_id) {
        return Err(HttpError::new(404, text("error.team.agentNotFound")));
    }
    require_listed(view, &agent_id)?;
    if !READ_ONLY.contains(&path) {
        view.require_level(&agent_id, "chat")?;
    }
    let caller = Caller::of_request(request);
    let call = |channel: &'static str, payload: Value| async move { agents.call(channel, payload).await.map_err(http) };
    let call_as = |channel: &'static str, payload: Value| {
        let caller = &caller;
        async move { agents.call_as(channel, payload, caller).await.map_err(http) }
    };
    let task_id = || string_field(&body, "taskId", false, 128);
    let task = |task_id: String| json!({ "agentId": agent_id, "taskId": task_id });
    let message = |task_id: Option<String>, allow_empty: bool| -> Result<Map<String, Value>, HttpError> {
        let mut input = Map::new();
        input.insert("agentId".into(), json!(agent_id));
        input.insert("text".into(), json!(string_field(&body, "text", allow_empty, MESSAGE_TEXT_LIMIT)?));
        if let Some(task_id) = task_id {
            input.insert("taskId".into(), json!(task_id));
        }
        Ok(input)
    };
    let answer = match path {
        "/v1/agent-tasks/list" => {
            let snapshot = call("agent:tasks:list", json!(agent_id)).await?;
            RouteAnswer::Json(200, tasks_wire(snapshot, request.capabilities()))
        }
        "/v1/agent-tasks/read" => {
            let snapshot = call("agent:tasks:read", task(task_id()?)).await?;
            RouteAnswer::Json(200, super::markers::snapshot_for(snapshot, request.capabilities()))
        }
        "/v1/agent-tasks/start" => {
            let mut input = message(None, false)?;
            copy_client_message_id(&mut input, &body);
            let started = call_as("agent:tasks:start", Value::Object(input)).await?;
            RouteAnswer::Json(200, task_wire(started, request.capabilities()))
        }
        "/v1/agent-tasks/send" => {
            let mut input = message(Some(task_id()?), false)?;
            input.insert("attachmentDraftIds".into(), json!([]));
            input.insert("replyToMessageId".into(), Value::Null);
            copy_client_message_id(&mut input, &body);
            RouteAnswer::Json(202, call_as("agent:send-message", Value::Object(input)).await?)
        }
        "/v1/agent-tasks/stop" => {
            call("agent:tasks:stop", task(task_id()?)).await?;
            RouteAnswer::Json(200, json!({}))
        }
        "/v1/agent-tasks/close" => {
            call("agent:tasks:close", task(task_id()?)).await?;
            RouteAnswer::Json(200, json!({}))
        }
        "/v1/agent-tasks/reopen" => {
            call("agent:tasks:reopen", task(task_id()?)).await?;
            RouteAnswer::Json(200, json!({}))
        }
        "/v1/agent-tasks/from-queued-message" => {
            let delivery_id = string_field(&body, "deliveryId", false, 128)?;
            let input = json!({ "agentId": agent_id, "deliveryId": delivery_id });
            let refusals = ["error.backend.useChannelTaskControls", "error.backend.queuedMessageUnavailable"];
            let task = agents.call("agent:tasks:run-queued-message", input).await.map_err(refused(&refusals))?;
            RouteAnswer::Json(200, task)
        }
        "/v1/agent-thread-requests/list" => {
            let snapshot = call("agent:tasks:list", json!(agent_id)).await?;
            let threads: Vec<Value> = tasks_of(&snapshot)
                .iter()
                .filter_map(|task| {
                    let requests = task.get("awaitedReplies").and_then(Value::as_array).filter(|list| !list.is_empty())?;
                    let kept: Vec<Value> = requests.iter().take(REQUESTS_LIMIT).cloned().collect();
                    Some(json!({ "taskId": task.get("id").cloned().unwrap_or(Value::Null), "requests": kept }))
                })
                .take(REQUESTS_LIMIT)
                .collect();
            RouteAnswer::Json(200, json!({ "agentId": agent_id, "threads": threads }))
        }
        "/v1/agent-thread-queue/list" => {
            let snapshot = call("agent:tasks:list", json!(agent_id)).await?;
            let threads: Vec<(Value, Vec<Value>)> = tasks_of(&snapshot)
                .iter()
                .filter_map(|task| {
                    let queue = task.get("queue").and_then(Value::as_array).filter(|queue| !queue.is_empty())?;
                    let deliveries = queue
                        .iter()
                        .take(THREAD_QUEUE_LIMIT)
                        .map(|delivery| {
                            let mut delivery = delivery.clone();
                            if let Some(list) = delivery.get_mut("attachments").and_then(Value::as_array_mut) {
                                for attachment in list.iter_mut() {
                                    if let Some(fields) = attachment.as_object_mut() {
                                        fields.insert("previewUrl".into(), Value::Null);
                                    }
                                }
                            }
                            delivery
                        })
                        .collect();
                    Some((task.get("id").cloned().unwrap_or(Value::Null), deliveries))
                })
                .take(THREAD_QUEUE_LIMIT)
                .collect();
            RouteAnswer::Json(200, json!({ "agentId": agent_id, "threads": in_frame(&agent_id, threads) }))
        }
        "/v1/agent-thread-queue/reorder" => {
            let input = json!({
                "agentId": agent_id,
                "taskId": task_id()?,
                "deliveryIds": string_array(&body, "deliveryIds", THREAD_QUEUE_LIMIT)?,
            });
            let refusals = ["error.backend.queueOrderStale", "error.backend.useChannelTaskControlsWork"];
            agents.call("agent:reorder-queue", input).await.map_err(refused(&refusals))?;
            RouteAnswer::Json(200, json!({}))
        }
        "/v1/agent-threads/rename" => {
            let input = json!({ "agentId": agent_id, "taskId": task_id()?, "title": body.get("title").cloned().unwrap_or(Value::Null) });
            agents.call("agent:tasks:rename", input).await.map_err(|failure| match failure {
                ServiceFailure::Input(_) => HttpError::new(400, text("error.backend.threadTitleRequired")),
                other => http(other),
            })?;
            RouteAnswer::Json(200, json!({}))
        }
        "/v1/agent-threads/delete" => {
            call("agent:tasks:delete", task(task_id()?)).await?;
            RouteAnswer::Json(200, json!({}))
        }
        "/v1/agent-threads/reads" => {
            RouteAnswer::Json(200, json!({ "reads": call_as("agent:tasks:reads", json!({ "agentId": agent_id, "exclusions": super::markers::exclusions(request) })).await? }))
        }
        "/v1/agent-threads/read" => {
            let through = string_field(&body, "throughMessageId", false, 128)?;
            let input = json!({ "agentId": agent_id, "taskId": task_id()?, "throughMessageId": through, "exclusions": super::markers::exclusions(request) });
            RouteAnswer::Json(200, call_as("agent:tasks:mark-read", input).await?)
        }
        "/v1/agent-threads/start-with-files" | "/v1/agent-threads/send-with-files" | "/v1/agent-threads/send-reply" => {
            let start = path == "/v1/agent-threads/start-with-files";
            let mut input = message(if start { None } else { Some(task_id()?) }, true)?;
            input.insert("attachmentDraftIds".into(), string_array(&body, "attachmentDraftIds", 10)?);
            if path == "/v1/agent-threads/send-reply" {
                input.insert("replyToMessageId".into(), json!(string_field(&body, "replyToMessageId", false, 128)?));
            }
            copy_client_message_id(&mut input, &body);
            if start {
                let started = call_as("agent:tasks:start", Value::Object(input)).await?;
                RouteAnswer::Json(200, task_wire(started, request.capabilities()))
            } else {
                input.entry("replyToMessageId").or_insert(Value::Null);
                RouteAnswer::Json(202, call_as("agent:send-message", Value::Object(input)).await?)
            }
        }
        "/v1/agent-threads/branches" => {
            let snapshot = call("agent:tasks:list", json!(agent_id)).await?;
            let branches: Vec<Value> = tasks_of(&snapshot)
                .iter()
                .filter_map(|task| {
                    let branch = task.get("branch").and_then(Value::as_object)?;
                    let mut entry = Map::new();
                    entry.insert("taskId".into(), task.get("id").cloned().unwrap_or(Value::Null));
                    entry.extend(branch.clone());
                    Some(Value::Object(entry))
                })
                .take(BRANCHES_LIMIT)
                .collect();
            RouteAnswer::Json(200, json!({ "branches": branches }))
        }
        "/v1/agent-threads/branch" => {
            view.require_level(&agent_id, "chat")?;
            let task_id = if body.get("taskId") == Some(&Value::Null) { Value::Null } else { json!(task_id()?) };
            let input = json!({
                "agentId": agent_id,
                "taskId": task_id,
                "messageId": string_field(&body, "messageId", false, 128)?,
                "requestId": string_field(&body, "requestId", false, 128)?,
            });
            let branched = agents.call_as("agent:tasks:branch", input, &caller).await.map_err(branch_failure)?;
            RouteAnswer::Json(200, branched)
        }
        "/v1/agent-threads/list-archived" => {
            let before = match body.get("before") {
                Some(Value::Object(before)) => {
                    json!({
                        "updatedAt": string_field(before, "updatedAt", false, 160)?,
                        "threadId": string_field(before, "threadId", false, 128)?,
                    })
                }
                _ => Value::Null,
            };
            let Some(scope) = view.scoped.get(&agent_id) else {
                return Ok(Some(RouteAnswer::Json(
                    200,
                    call("agent:tasks:list-archived", json!({ "agentId": agent_id, "before": before })).await?,
                )));
            };
            // A limited member: read raw pages until a page of readable chats is full. `hasMore` is true only when a
            // readable chat is left, so it never tells that hidden chats exist.
            let mut tasks: Vec<Value> = Vec::new();
            let mut cursor = before;
            for _ in 0..ARCHIVED_RAW_PAGES {
                let page = call("agent:tasks:list-archived", json!({ "agentId": agent_id, "before": cursor })).await?;
                let rows = page.get("tasks").and_then(Value::as_array).cloned().unwrap_or_default();
                tasks.extend(rows.iter().filter(|task| task["id"].as_str().is_some_and(|id| scope.can_read(&Chat::Task(id)))).cloned());
                let more = page.get("hasMore").and_then(Value::as_bool).unwrap_or(false);
                let last = rows.last();
                if !more || last.is_none() {
                    break;
                }
                if tasks.len() > ARCHIVED_PAGE {
                    break;
                }
                cursor = json!({ "updatedAt": last.map(|row| row["updatedAt"].clone()), "threadId": last.map(|row| row["threadId"].clone()) });
            }
            let more = tasks.len() > ARCHIVED_PAGE;
            tasks.truncate(ARCHIVED_PAGE);
            RouteAnswer::Json(200, json!({ "tasks": tasks, "hasMore": more }))
        }
        "/v1/agent-threads/read-older" => {
            let task_id = task_id()?;
            let before = string_field(&body, "beforeMessageId", false, 128)?;
            let mut limit = body.get("limit").and_then(Value::as_f64).map_or(50, |limit| limit as i64);
            loop {
                let input = json!({ "agentId": agent_id, "taskId": task_id, "beforeMessageId": before, "limit": limit });
                let mut page = call("agent:tasks:read-page", input).await?;
                if let Some(conversation) = page.get_mut("conversation") {
                    *conversation = super::markers::snapshot_for(std::mem::take(conversation), request.capabilities());
                }
                if byte_len(&page) <= BODY_BUDGET {
                    break RouteAnswer::Json(200, page);
                }
                if limit <= 1 {
                    return Err(HttpError::new(413, text("error.team.conversationPageTooLarge")));
                }
                limit /= 2;
            }
        }
        _ => return Ok(None),
    };
    Ok(Some(answer))
}

/// The branch refusals of `routeAgentThreadBranches` (their texts come from the agent service).
fn branch_failure(failure: ServiceFailure) -> HttpError {
    let message = match &failure {
        ServiceFailure::Failed(message) | ServiceFailure::Input(message) | ServiceFailure::Conflict(message) => message,
    };
    let limit = text_with("error.backend.threadOpenLimitReached", &[("count", Param::from(AGENT_TASKS_LIMIT))]);
    if *message == text("error.backend.threadNotFound") || *message == text("error.backend.branchMessageNotFound") {
        return HttpError::new(404, message.clone());
    }
    if *message == text("error.backend.branchSourceBusy") || *message == limit {
        return HttpError::new(409, message.clone());
    }
    http(failure)
}

/// `inFrame(agentId, threads)`: the threads and deliveries that fit in one WebRTC frame.
fn in_frame(agent_id: &str, threads: Vec<(Value, Vec<Value>)>) -> Vec<Value> {
    let mut bytes = byte_len(&json!({ "agentId": agent_id, "threads": [] }));
    let mut kept = Vec::new();
    for (task_id, deliveries) in threads {
        bytes += byte_len(&json!({ "taskId": task_id, "deliveries": [] })) + 1;
        if bytes > BODY_BUDGET {
            break;
        }
        let total = deliveries.len();
        let mut fitting = Vec::new();
        for delivery in deliveries {
            let next = bytes + byte_len(&delivery) + 1;
            if next > BODY_BUDGET {
                break;
            }
            bytes = next;
            fitting.push(delivery);
        }
        let short = fitting.len() < total;
        kept.push(json!({ "taskId": task_id, "deliveries": fitting }));
        if short {
            break;
        }
    }
    kept
}

/// `queueWindow(snapshot)`: the active deliveries, then the newest others that fit in one frame (at most 100 completed).
pub fn queue_window(mut snapshot: Value) -> Value {
    const ACTIVE: [&str; 3] = ["queued", "starting", "running"];
    let status = |delivery: &Value| delivery.get("status").and_then(Value::as_str).unwrap_or_default().to_string();
    let deliveries = snapshot.get("deliveries").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut newest: Vec<(usize, &Value)> =
        deliveries.iter().enumerate().filter(|(_, delivery)| !ACTIVE.contains(&status(delivery).as_str())).collect();
    if newest.is_empty() {
        return snapshot;
    }
    let created = |delivery: &Value| delivery.get("createdAt").and_then(Value::as_str).unwrap_or_default().to_string();
    newest.sort_by(|(left_index, left), (right_index, right)| {
        created(right).cmp(&created(left)).then(right_index.cmp(left_index))
    });
    let active: Vec<Value> = deliveries.iter().filter(|delivery| ACTIVE.contains(&status(delivery).as_str())).cloned().collect();
    let mut base = snapshot.clone();
    base["deliveries"] = Value::Array(active);
    let mut bytes = byte_len(&base);
    let mut kept: HashSet<usize> = HashSet::new();
    let mut keep = |list: Vec<(usize, &Value)>| {
        for (index, delivery) in list {
            let next = bytes + byte_len(delivery) + 1;
            if next > BODY_BUDGET {
                return;
            }
            bytes = next;
            kept.insert(index);
        }
    };
    keep(newest.iter().filter(|(_, delivery)| status(delivery) != "completed").copied().collect());
    keep(newest.iter().filter(|(_, delivery)| status(delivery) == "completed").take(100).copied().collect());
    let shown: Vec<Value> = deliveries
        .iter()
        .enumerate()
        .filter(|(index, delivery)| ACTIVE.contains(&status(delivery).as_str()) || kept.contains(index))
        .map(|(_, delivery)| delivery.clone())
        .collect();
    snapshot["deliveries"] = Value::Array(shown);
    snapshot
}
