//! `AgentTasks` (`src/backend/agent-tasks/agent-tasks.ts`): the open-thread rules, the public task list
//! (`snapshot`, `publicTask`), the thread lifecycle (create, park, close, reopen, delete), branches, the agent's task
//! tools (`start_task`, `message_task`, `close_task`), the task reports, and the stage of `#emit` (`tasks.event`).
//!
//! The pure helpers (`taskTitle`, `branchTitle`, `publicHold`, the tool answers, ...) are `codebot_runtime::tasks`.
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::texts::{Param, text, text_with};
use crate::threads::deps::{self, TaskWork};
use crate::threads::store::{AGENT_TASKS_LIMIT, NewBranch, NewThread, ThreadListPosition, ThreadRecord, ThreadStore};
use codebot_runtime::js_text::{js_trim, utf16_head, utf16_len};
use codebot_runtime::tasks as pure;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::oneshot;

/// `PROGRESS_PUBLISH_MS`.
const PROGRESS_PUBLISH_MS: u64 = 150;
/// `AGENT_STARTED_UNFINISHED_TASKS`.
const AGENT_STARTED_UNFINISHED_TASKS: usize = 8;
/// `AGENT_STARTED_FINISHED_KEPT`.
const AGENT_STARTED_FINISHED_KEPT: usize = 8;
/// `TASK_REPORT_RUNNING_LIMIT`.
const TASK_REPORT_RUNNING_LIMIT: usize = 8;
/// `INPUT_LIMITS.agentTaskTitle`.
pub const AGENT_TASK_TITLE_LIMIT: usize = 120;
/// `INPUT_LIMITS.agentTaskError`.
const AGENT_TASK_ERROR_LIMIT: usize = 2_000;
/// `INPUT_LIMITS.agentTaskProgress`.
const AGENT_TASK_PROGRESS_LIMIT: usize = 500;
/// `INPUT_LIMITS.messageText`.
const MESSAGE_TEXT_LIMIT: usize = 100_000;
/// `INPUT_LIMITS.identifier`.
const IDENTIFIER_LIMIT: usize = 128;
/// `AGENT_TASK_QUEUED_PREVIEW`.
const AGENT_TASK_QUEUED_PREVIEW: usize = 500;

pub const START_TASK_TOOL: &str = "start_task";
pub const MESSAGE_TASK_TOOL: &str = "message_task";
pub const CLOSE_TASK_TOOL: &str = "close_task";

/// The private state of `AgentTasks`.
#[derive(Default)]
pub struct TaskState {
    /// `#progress`: the last progress line of a running task.
    progress: HashMap<String, String>,
    /// `#stoppedTurns`: the turn that a stop ended, by task.
    stopped_turns: HashMap<String, String>,
    /// `#userStops`: the turn that the user stopped, by task.
    user_stops: HashMap<String, String>,
    /// `#progressPublish`: the timer of the next list with progress, by agent (its number, and its cancel signal:
    /// removing the entry is `clearTimeout`).
    progress_publish: HashMap<String, (u64, oneshot::Sender<()>)>,
    next_timer: u64,
    /// `#turnEndWaiters`, by task: each waiter's number and its signal.
    turn_end_waiters: HashMap<String, Vec<(u64, oneshot::Sender<()>)>>,
    next_waiter: u64,
    /// `#pendingReports`: the reports that are queued and not yet sent, by task.
    pending_reports: HashMap<String, u32>,
}

fn threads(host: &AgentHost) -> &crate::threads::Threads {
    host.threads()
}

pub(crate) fn store(host: &AgentHost) -> ThreadStore<'_> {
    ThreadStore::new(host, &threads(host).clock)
}

fn conversation<R>(
    host: &Arc<AgentHost>,
    work: impl FnOnce(&mut codebot_runtime::conversation_runtime::ConversationRuntime<crate::conversation::HostConversationStore>) -> R,
) -> AgentResult<R> {
    host.conversation().with(host, work).map_err(AgentError::new)
}

/// `#conversation.registerTaskThread(agentId, threadId)`.
pub(crate) fn register_task_thread(host: &Arc<AgentHost>, agent_id: &str, thread_id: &str) -> AgentResult<()> {
    conversation(host, |runtime| runtime.register_task_thread(agent_id, thread_id))?.map_err(AgentError::new)
}

/// `#conversation.loadedExecutionSnapshot(threadId)?.activeTurnId ?? null`.
pub(crate) fn loaded_active_turn(host: &Arc<AgentHost>, thread_id: &str) -> AgentResult<Option<String>> {
    conversation(host, |runtime| {
        runtime
            .loaded_execution_snapshot(thread_id)
            .and_then(|snapshot| snapshot.get("activeTurnId"))
            .and_then(Value::as_str)
            .map(str::to_string)
    })
}

/// The `turnActive` hook: `#store.database.readActiveTurnId(agentId, threadId) !== null`.
pub(crate) fn turn_active(host: &Arc<AgentHost>, agent_id: &str, thread_id: &str) -> AgentResult<bool> {
    crate::conversation::turn_active(host, agent_id, Some(thread_id))
}

/// `visualReplyMessageId(threadId, turnId, callId)` of delivery-content.ts.
pub fn visual_reply_message_id(thread_id: &str, turn_id: &str, call_id: &str) -> String {
    let digest = sha256_hex(&format!("{thread_id}\0{turn_id}\0{call_id}"));
    format!("visual-reply:{}", &digest[..32])
}

fn agent(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<Option<Map<String, Value>>> {
    Ok(host.store()?.get(agent_id))
}

fn field<'a>(agent: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    agent.get(key).and_then(Value::as_str)
}

fn concurrent_turns(agent: &Map<String, Value>) -> bool {
    codebot_runtime::thread_lifecycle::provider::descriptor(field(agent, "provider").unwrap_or_default()).concurrent_turns
}

/// `agentTaskLimit(agent, hostDefault)`.
fn agent_task_limit(agent: &Map<String, Value>, host_default: u32) -> u32 {
    if !concurrent_turns(agent) {
        return 1;
    }
    match agent.get("taskLimit").and_then(Value::as_f64) {
        Some(limit) => limit as u32,
        None => host_default,
    }
}

/// `INPUT_LIMITS.agentTasks` open threads.
fn limit_text() -> String {
    text_with("error.backend.threadOpenLimitReached", &[("count", Param::Number(AGENT_TASKS_LIMIT as f64))])
}

/// `hex(sha256(text))`.
pub(crate) fn sha256_hex(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

// ---- reads ----

/// `threadId(taskId)`: the thread of an open task.
pub fn thread_id(host: &Arc<AgentHost>, task_id: &str) -> AgentResult<Option<String>> {
    Ok(store(host).task(task_id)?.filter(ThreadRecord::is_open).map(|task| task.thread_id))
}

/// `reporting(taskId)`: a report of the task is queued and not yet sent.
pub fn reporting(host: &Arc<AgentHost>, task_id: &str) -> bool {
    threads(host).state().pending_reports.contains_key(task_id)
}

pub fn open_task_ids(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<Vec<String>> {
    store(host).open_task_ids(agent_id)
}

/// `limit(agentId)`: how many tasks of the agent may run at once.
pub fn limit(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<u32> {
    Ok(match agent(host, agent_id)? {
        Some(agent) => agent_task_limit(&agent, deps::default_task_limit(host)),
        None => 1,
    })
}

/// `oneTurnAtATime(agentId)`.
pub fn one_turn_at_a_time(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<bool> {
    Ok(agent(host, agent_id)?.is_some_and(|agent| !concurrent_turns(&agent)))
}

/// `failed(taskId, message)`: the error of the task's last turn.
pub fn failed(host: &Arc<AgentHost>, task_id: &str, message: &str) -> AgentResult<()> {
    let Some(task) = store(host).task(task_id)? else {
        return Ok(());
    };
    store(host).set_error(task_id, Some(&utf16_head(message, AGENT_TASK_ERROR_LIMIT)))?;
    changed(host, &task.agent_id)
}

/// `snapshot(agentId)`: `AgentTasksSnapshot`.
pub fn snapshot(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<Value> {
    let tasks = store(host).list(agent_id)?;
    let work = if tasks.iter().any(ThreadRecord::is_open) { deps::task_work(host, agent_id)? } else { HashMap::new() };
    let awaited = deps::awaited_thread_requests(host)?;
    let mut public = Vec::with_capacity(tasks.len());
    for task in &tasks {
        public.push(public_task_with(host, task, &work, &awaited)?);
    }
    Ok(json!({ "agentId": agent_id, "tasks": public, "limit": limit(host, agent_id)? }))
}

/// `archivedPage(agentId, before)`: `ArchivedAgentTasksPage`.
pub fn archived_page(host: &Arc<AgentHost>, agent_id: &str, before: Option<&ThreadListPosition>) -> AgentResult<Value> {
    let rows = store(host).archived_page(agent_id, before, AGENT_TASKS_LIMIT + 1)?;
    let awaited = deps::awaited_thread_requests(host)?;
    let mut tasks = Vec::new();
    for task in rows.iter().take(AGENT_TASKS_LIMIT) {
        tasks.push(public_task_with(host, task, &HashMap::new(), &awaited)?);
    }
    Ok(json!({ "tasks": tasks, "hasMore": rows.len() > AGENT_TASKS_LIMIT }))
}

/// `read(agentId, taskId)`: the live conversation of the task.
pub fn read(host: &Arc<AgentHost>, agent_id: &str, task_id: &str) -> AgentResult<Value> {
    let task = require(host, agent_id, task_id)?;
    conversation(host, |runtime| {
        runtime.register_task_thread(agent_id, &task.thread_id)?;
        runtime.ensure_snapshot(agent_id, Some(&task.thread_id))
    })?
    .map_err(AgentError::new)
}

/// `requireOpen(agentId, taskId)`.
pub fn require_open(host: &Arc<AgentHost>, agent_id: &str, task_id: &str) -> AgentResult<ThreadRecord> {
    let task = require(host, agent_id, task_id)?;
    if !task.is_open() {
        return Err(AgentError::text("error.backend.threadArchived"));
    }
    register_task_thread(host, agent_id, &task.thread_id)?;
    Ok(task)
}

/// `recent(agentId, after, limit, last)`.
pub fn recent(
    host: &Arc<AgentHost>,
    agent_id: &str,
    after: Option<&str>,
    limit: usize,
    last: Option<&ThreadListPosition>,
) -> AgentResult<Vec<ThreadRecord>> {
    store(host).recent(agent_id, after, limit, last)
}

/// `has(agentId, taskId)`.
pub fn has(host: &Arc<AgentHost>, agent_id: &str, task_id: &str) -> AgentResult<bool> {
    Ok(store(host).task(task_id)?.is_some_and(|task| task.agent_id == agent_id))
}

/// `require(agentId, taskId)`.
pub fn require(host: &Arc<AgentHost>, agent_id: &str, task_id: &str) -> AgentResult<ThreadRecord> {
    match store(host).task(task_id)? {
        Some(task) if task.agent_id == agent_id => Ok(task),
        _ => Err(AgentError::text("error.backend.threadNotFound")),
    }
}

/// `create(agentId, text, origin)`: a new open thread, titled from the first line of `text`.
pub fn create(host: &Arc<AgentHost>, agent_id: &str, text: &str, origin: &str) -> AgentResult<ThreadRecord> {
    let title = pure::task_title(text);
    if title.is_empty() {
        return Err(AgentError::text("error.backend.threadTitleRequired"));
    }
    require_room(host, agent_id)?;
    let task = store(host).create(&NewThread {
        agent_id,
        origin,
        title: &title,
        title_source: if origin == "agent" { "agent" } else { "auto" },
        routine_id: None,
    })?;
    register_task_thread(host, agent_id, &task.thread_id)?;
    Ok(task)
}

/// `#store.task(taskId)`: the record of any task, open or closed.
pub fn task(host: &Arc<AgentHost>, task_id: &str) -> AgentResult<Option<ThreadRecord>> {
    store(host).task(task_id)
}

/// `routineThread(agentId, routineId, routineName)`: the thread where the routine runs (opened again, or made).
pub fn routine_thread(
    host: &Arc<AgentHost>,
    agent_id: &str,
    routine_id: &str,
    routine_name: &str,
) -> AgentResult<Option<ThreadRecord>> {
    let existing = store(host).thread_for_routine(agent_id, routine_id)?;
    let title = pure::task_title(routine_name);
    if let Some(existing) = existing {
        return match open_with_room(host, agent_id, &existing)? {
            Some(opened) => follow_routine_name(host, opened, &title).map(Some),
            None => Ok(None),
        };
    }
    if store(host).open_task_ids(agent_id)?.len() >= AGENT_TASKS_LIMIT || title.is_empty() {
        return Ok(None);
    }
    let task = store(host).create(&NewThread {
        agent_id,
        origin: "agent",
        title: &title,
        title_source: "agent",
        routine_id: Some(routine_id),
    })?;
    register_task_thread(host, agent_id, &task.thread_id)?;
    changed(host, agent_id)?;
    Ok(Some(task))
}

/// `isSideThread(agentId, taskId)`: a thread the person started (not a routine's).
pub fn is_side_thread(host: &Arc<AgentHost>, agent_id: &str, task_id: &str) -> AgentResult<bool> {
    Ok(store(host)
        .task(task_id)?
        .is_some_and(|task| task.agent_id == agent_id && task.origin == "user" && task.routine_id.is_none()))
}

/// `waitThread(agentId, taskId)`: the side thread where a wait continues, opened again when it is closed.
pub fn wait_thread(host: &Arc<AgentHost>, agent_id: &str, task_id: &str) -> AgentResult<Option<ThreadRecord>> {
    let Some(task) = store(host).task(task_id)? else {
        return Ok(None);
    };
    if !is_side_thread(host, agent_id, task_id)? {
        return Ok(None);
    }
    open_with_room(host, agent_id, &task)
}

fn open_with_room(host: &Arc<AgentHost>, agent_id: &str, task: &ThreadRecord) -> AgentResult<Option<ThreadRecord>> {
    if task.is_open() {
        register_task_thread(host, agent_id, &task.thread_id)?;
        return Ok(Some(task.clone()));
    }
    if store(host).open_task_ids(agent_id)?.len() >= AGENT_TASKS_LIMIT {
        return Ok(None);
    }
    reopen(host, task)?;
    store(host).task(&task.task_id)
}

fn follow_routine_name(host: &Arc<AgentHost>, thread: ThreadRecord, title: &str) -> AgentResult<ThreadRecord> {
    if title.is_empty() || thread.title == title || thread.title_source == "user" {
        return Ok(thread);
    }
    store(host).retitle(&thread.thread_id, title)?;
    changed(host, &thread.agent_id)?;
    Ok(store(host).task(&thread.task_id)?.unwrap_or(thread))
}

/// `TaskReportState` of a task that the agent started.
pub fn task_report(host: &Arc<AgentHost>, task_id: &str) -> AgentResult<Option<Value>> {
    let Some(task) = store(host).task(task_id)? else {
        return Ok(None);
    };
    if !is_started_task(&task) {
        return Ok(None);
    }
    let mut still_running = Vec::new();
    for other_id in store(host).open_task_ids(&task.agent_id)? {
        let Some(other) = store(host).task(&other_id)? else {
            continue;
        };
        if other.task_id != task.task_id && is_started_task(&other) && !finished(host, &other)? {
            still_running.push(json!({ "taskId": other.task_id, "title": other.title }));
        }
    }
    still_running.truncate(TASK_REPORT_RUNNING_LIMIT);
    let user_stopped = threads(host).state().user_stops.contains_key(&task.task_id);
    let outcome = match task.outcome.as_deref() {
        Some("interrupted") if user_stopped => json!("stopped"),
        outcome => json!(outcome),
    };
    Ok(Some(json!({
        "taskId": task.task_id,
        "title": task.title,
        "outcome": outcome,
        "closed": !task.is_open(),
        "stillRunning": still_running,
    })))
}

/// `isRoutineThread(taskId)`.
pub fn is_routine_thread(host: &Arc<AgentHost>, task_id: &str) -> AgentResult<bool> {
    Ok(store(host).task(task_id)?.is_some_and(|task| task.routine_id.is_some()))
}

/// `threadOfRoutine(agentId, routineId)`.
pub fn thread_of_routine(host: &Arc<AgentHost>, agent_id: &str, routine_id: &str) -> AgentResult<Option<ThreadRecord>> {
    store(host).thread_for_routine(agent_id, routine_id)
}

/// `isStartedTask(task)`: a task that the agent started with `start_task`.
pub fn is_started_task(task: &ThreadRecord) -> bool {
    pure::is_started_task(&task.origin, task.routine_id.as_deref(), task.branch.is_some())
}

// ---- branches ----

/// `AgentTaskBranchFailed` (its `reason`): the error that the renderer sees is the cause.
#[derive(Debug, Clone, PartialEq)]
pub struct BranchFailed {
    pub reason: &'static str,
    pub cause: AgentError,
}

fn branch_step<T>(reason: &'static str, result: AgentResult<T>) -> Result<T, BranchFailed> {
    result.map_err(|cause| BranchFailed { reason, cause })
}

/// `BranchAgentTaskInput`.
#[derive(Debug, Clone, PartialEq)]
pub struct BranchInput {
    pub agent_id: String,
    pub task_id: Option<String>,
    pub message_id: String,
    pub request_id: String,
}

/// `branch(input)`: a new thread with the messages of a chat or task through one answer (one branch at a time).
pub async fn branch(host: &Arc<AgentHost>, input: &BranchInput) -> Result<ThreadRecord, BranchFailed> {
    let _permit = threads(host).branches.acquire().await;
    branch_now(host, input).await
}

async fn branch_now(host: &Arc<AgentHost>, input: &BranchInput) -> Result<ThreadRecord, BranchFailed> {
    let earlier = branch_step("storage", store(host).branch_for(&input.agent_id, &input.request_id))?;
    if let Some(earlier) = earlier {
        branch_step("storage", register_task_thread(host, &earlier.agent_id, &earlier.thread_id))?;
        return Ok(earlier);
    }
    let source = branch_step("source-not-found", branch_source(host, input))?;
    if source.running {
        return Err(BranchFailed { reason: "source-busy", cause: AgentError::text("error.backend.branchSourceBusy") });
    }
    branch_step("thread-limit", require_room(host, &input.agent_id))?;
    let messages = branch_step(
        "message-not-found",
        store(host).branch_source(&source.thread_id, &input.message_id).and_then(|rows| {
            rows.ok_or_else(|| AgentError::text("error.backend.branchMessageNotFound"))
        }),
    )?;
    let title = match &source.title {
        None => {
            let last_user = messages
                .iter()
                .rev()
                .find(|message| message.get("author").and_then(Value::as_str) == Some("user"))
                .and_then(|message| message.get("text").and_then(Value::as_str))
                .unwrap_or_default();
            let title = pure::task_title(last_user);
            if title.is_empty() { text("status.agent.branchTitle") } else { title }
        }
        Some(source_title) => {
            pure::branch_title(source_title, &branch_step("storage", store(host).titles(&input.agent_id))?)
        }
    };
    let thread_id = format!("codebot-thread-{}", threads(host).clock.uuid());
    let mut staged: Vec<String> = Vec::new();
    let stored = branch_copy(host, input, &source.thread_id, &thread_id, &title, &messages, &mut staged).await;
    let record = match stored {
        Ok(record) => record,
        Err(failure) => {
            let _ = deps::discard_staged_generated_attachments(host, &staged).await;
            return Err(failure);
        }
    };
    branch_step("storage", register_task_thread(host, &record.agent_id, &record.thread_id))?;
    Ok(record)
}

async fn branch_copy(
    host: &Arc<AgentHost>,
    input: &BranchInput,
    source_thread_id: &str,
    thread_id: &str,
    title: &str,
    messages: &[Value],
    staged: &mut Vec<String>,
) -> Result<ThreadRecord, BranchFailed> {
    let storage = |cause: AgentError| BranchFailed { reason: "storage", cause };
    let mut files: Vec<(String, Value)> = Vec::new();
    for attachment in pure::branch_files(messages) {
        let id = attachment.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
        if files.iter().any(|(known, _)| *known == id) {
            continue;
        }
        let Some(file) = deps::resolve_attachment(host, &id).await.map_err(storage)? else {
            continue;
        };
        let copy = deps::stage_generated_copy(
            host,
            json!({
                "sourcePath": file.get("path"),
                "name": file.get("name"),
                "mimeType": file.get("mimeType"),
                "ownerAgentId": input.agent_id,
                "ownerThreadId": thread_id,
            }),
        )
        .await
        .map_err(storage)?;
        if let Some(copy_id) = copy.get("id").and_then(Value::as_str) {
            staged.push(copy_id.to_string());
        }
        files.push((id, copy));
    }
    let copies = copy_branch_messages(&threads(host).clock, messages, &files);
    deps::persist_generated_attachments_with(host, staged, "attachment.branch-copied", |db| {
        store(host).branch_in(db, &NewBranch {
            agent_id: &input.agent_id,
            request_id: &input.request_id,
            thread_id,
            title,
            source_thread_id,
            source_message_id: &input.message_id,
            messages: &copies,
        })
    })
    .map_err(storage)
}

/// `copyBranchMessages(messages, files)` of agent-thread-store.ts: new message ids, without the delivery and the
/// reactions, the reply link moved to the new id of a copied message (dropped otherwise), with the staged copies of the
/// files.
pub fn copy_branch_messages(clock: &crate::threads::Clock, messages: &[Value], files: &[(String, Value)]) -> Vec<Value> {
    let ids: Vec<(String, String)> = messages
        .iter()
        .map(|message| (message.get("id").and_then(Value::as_str).unwrap_or_default().to_string(), clock.uuid()))
        .collect();
    let new_id = |id: &str| ids.iter().rev().find(|(old, _)| old == id).map(|(_, new)| new.clone());
    let file = |attachment: &Value| {
        let id = attachment.get("id").and_then(Value::as_str).unwrap_or_default();
        files.iter().find(|(known, _)| known == id).map_or_else(|| attachment.clone(), |(_, copy)| copy.clone())
    };
    messages
        .iter()
        .map(|message| {
            let Some(object) = message.as_object() else {
                return message.clone();
            };
            let mut copy = Map::new();
            for (key, value) in object {
                match key.as_str() {
                    "delivery" | "reaction" | "reactions" | "replyToMessageId" => {}
                    "id" => {
                        copy.insert(key.clone(), json!(new_id(value.as_str().unwrap_or_default())));
                    }
                    "attachments" => {
                        let list = value.as_array().map(|list| list.iter().map(file).collect::<Vec<_>>());
                        copy.insert(key.clone(), list.map_or_else(|| value.clone(), Value::Array));
                    }
                    "voiceRecording" if value.is_object() => {
                        copy.insert(key.clone(), file(value));
                    }
                    _ => {
                        copy.insert(key.clone(), value.clone());
                    }
                }
            }
            let reply_to = object.get("replyToMessageId").and_then(Value::as_str).filter(|id| !id.is_empty());
            if let Some(reply_to) = reply_to.and_then(new_id) {
                copy.insert("replyToMessageId".into(), json!(reply_to));
            }
            Value::Object(copy)
        })
        .collect()
}

struct BranchSource {
    thread_id: String,
    title: Option<String>,
    running: bool,
}

fn branch_source(host: &Arc<AgentHost>, input: &BranchInput) -> AgentResult<BranchSource> {
    let Some(task_id) = &input.task_id else {
        let thread_id = agent(host, &input.agent_id)?
            .and_then(|agent| field(&agent, "threadId").map(str::to_string))
            .filter(|thread| !thread.is_empty())
            .ok_or_else(|| AgentError::text("error.backend.threadNotFound"))?;
        let running = conversation(host, |runtime| {
            runtime.loaded_snapshot(&input.agent_id).is_some_and(|chat| {
                chat.get("threadId").and_then(Value::as_str) == Some(thread_id.as_str())
                    && chat.get("activeTurnId").is_some_and(|turn| !turn.is_null())
            })
        })?;
        return Ok(BranchSource { thread_id, title: None, running });
    };
    let task = require(host, &input.agent_id, task_id)?;
    let title = if task.branch.is_some() && task.title_source == "auto" {
        strip_branch_number(&task.title)
    } else {
        task.title.clone()
    };
    let running = loaded_active_turn(host, &task.thread_id)?.is_some_and(|turn| !turn.is_empty())
        || deps::lane_active(host, &task.agent_id, &task.task_id)?;
    Ok(BranchSource { thread_id: task.thread_id, title: Some(title), running })
}

/// `title.replace(/ #\d+$/, "")`.
fn strip_branch_number(title: &str) -> String {
    let Some(at) = title.rfind(" #") else {
        return title.to_string();
    };
    let digits = &title[at + 2..];
    if !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()) {
        title[..at].to_string()
    } else {
        title.to_string()
    }
}

// ---- room for open threads ----

/// `#requireRoom(agentId)`: parks the least recent idle chat of a project agent when the agent has the most open
/// threads; fails when none can be parked.
pub fn require_room(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<()> {
    if store(host).open_task_ids(agent_id)?.len() < AGENT_TASKS_LIMIT {
        return Ok(());
    }
    if !park_least_recent_idle_chat(host, agent_id)? {
        return Err(AgentError::new(limit_text()));
    }
    Ok(())
}

fn park_least_recent_idle_chat(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<bool> {
    if !agent(host, agent_id)?.is_some_and(|agent| agent.contains_key("projectId")) {
        return Ok(false);
    }
    let work = deps::task_work(host, agent_id)?;
    let awaited = deps::awaited_thread_requests(host)?;
    let open: Vec<ThreadRecord> =
        store(host).list(agent_id)?.into_iter().filter(|task| task.is_open() && task.routine_id.is_none()).collect();
    for task in open.iter().rev() {
        let public = public_task_with(host, task, &work, &awaited)?;
        if public.get("state").and_then(Value::as_str) != Some("idle") {
            continue;
        }
        if deps::task_busy(host, &task.agent_id, &task.task_id)? || !requests_left(host, task)?.is_empty() {
            continue;
        }
        if awaited.iter().any(|reply| reply.get("taskId").and_then(Value::as_str) == Some(task.task_id.as_str())) {
            continue;
        }
        store(host).park(&task.task_id)?;
        threads(host).state().progress.remove(&task.task_id);
        changed(host, agent_id)?;
        return Ok(true);
    }
    Ok(false)
}

// ---- lifecycle ----

/// `discard(task)`: removes a thread that never started (its first message failed).
pub fn discard(host: &Arc<AgentHost>, task: &ThreadRecord) -> AgentResult<()> {
    conversation(host, |runtime| runtime.forget_execution_thread(&task.thread_id))?;
    store(host).delete(&task.task_id)
}

/// `rename(task, title)`.
pub fn rename(host: &Arc<AgentHost>, task: &ThreadRecord, title: &str) -> AgentResult<()> {
    let trimmed = js_trim(title);
    if trimmed.is_empty() || utf16_len(trimmed) > AGENT_TASK_TITLE_LIMIT {
        return Err(AgentError::text("error.backend.threadTitleRequired"));
    }
    store(host).rename(&task.thread_id, trimmed)?;
    changed(host, &task.agent_id)
}

/// `delete(task)`.
pub fn delete(host: &Arc<AgentHost>, task: &ThreadRecord) -> AgentResult<()> {
    {
        let mut state = threads(host).state();
        state.progress.remove(&task.task_id);
        state.stopped_turns.remove(&task.task_id);
        state.user_stops.remove(&task.task_id);
        // The waiters stay unresolved, as the TS deferreds do when their set is dropped.
        if let Some(waiters) = state.turn_end_waiters.remove(&task.task_id) {
            std::mem::forget(waiters);
        }
    }
    store(host).delete(&task.task_id)?;
    changed(host, &task.agent_id)
}

/// `publicTask(task)`: `AgentTask`.
pub fn public_task(host: &Arc<AgentHost>, task: &ThreadRecord) -> AgentResult<Value> {
    let work = if task.is_open() { deps::task_work(host, &task.agent_id)? } else { HashMap::new() };
    let awaited = deps::awaited_thread_requests(host)?;
    public_task_with(host, task, &work, &awaited)
}

/// `close(task)`.
pub fn close(host: &Arc<AgentHost>, task: &ThreadRecord) -> AgentResult<()> {
    close_quietly(host, task)?;
    changed(host, &task.agent_id)
}

fn close_quietly(host: &Arc<AgentHost>, task: &ThreadRecord) -> AgentResult<()> {
    store(host).close(&task.task_id)?;
    let mut state = threads(host).state();
    state.progress.remove(&task.task_id);
    state.stopped_turns.remove(&task.task_id);
    state.user_stops.remove(&task.task_id);
    Ok(())
}

/// `reopen(task)`.
pub fn reopen(host: &Arc<AgentHost>, task: &ThreadRecord) -> AgentResult<()> {
    if !task.is_open() {
        require_room(host, &task.agent_id)?;
    }
    store(host).reopen(&task.task_id)?;
    register_task_thread(host, &task.agent_id, &task.thread_id)?;
    changed(host, &task.agent_id)
}

/// The end of a task's running turn (`turnEnd(taskId)`): registered at once, awaited later.
pub struct TurnEnd {
    host: Arc<AgentHost>,
    task_id: String,
    id: u64,
    ended: Option<oneshot::Receiver<()>>,
}

impl TurnEnd {
    /// Waits until the turn of the task completes. A waiter whose task was deleted waits for ever (a TS deferred that
    /// nobody resolves): the caller's time limit ends it.
    pub async fn wait(mut self) {
        if let Some(ended) = self.ended.take()
            && ended.await.is_err()
        {
            std::future::pending::<()>().await;
        }
    }
}

impl Drop for TurnEnd {
    fn drop(&mut self) {
        let mut state = threads(&self.host).state();
        if let Some(waiters) = state.turn_end_waiters.get_mut(&self.task_id) {
            waiters.retain(|(id, _)| *id != self.id);
            if waiters.is_empty() {
                state.turn_end_waiters.remove(&self.task_id);
            }
        }
    }
}

/// `turnEnd(taskId)`.
pub fn turn_end(host: &Arc<AgentHost>, task_id: &str) -> TurnEnd {
    let (sender, ended) = oneshot::channel();
    let mut state = threads(host).state();
    state.next_waiter += 1;
    let id = state.next_waiter;
    state.turn_end_waiters.entry(task_id.to_string()).or_default().push((id, sender));
    TurnEnd { host: Arc::clone(host), task_id: task_id.to_string(), id, ended: Some(ended) }
}

/// `markStopped(taskId, turnId, byUser)`.
pub fn mark_stopped(host: &Arc<AgentHost>, task_id: &str, turn_id: &str, by_user: bool) {
    let mut state = threads(host).state();
    state.stopped_turns.insert(task_id.to_string(), turn_id.to_string());
    if by_user {
        state.user_stops.insert(task_id.to_string(), turn_id.to_string());
    } else {
        state.user_stops.remove(task_id);
    }
}

/// `stoppedTurn(taskId)`.
pub fn stopped_turn(host: &Arc<AgentHost>, task_id: &str) -> Option<String> {
    threads(host).state().stopped_turns.get(task_id).cloned()
}

/// `executionThreads()`: `[{ id: agentId, threadId }]`.
pub fn execution_threads(host: &Arc<AgentHost>) -> AgentResult<Vec<Value>> {
    store(host).execution_threads()
}

/// `openExecutionThreads()`.
pub fn open_execution_threads(host: &Arc<AgentHost>) -> AgentResult<Vec<Value>> {
    store(host).open_execution_threads()
}

/// `threadForDelivery(deliveryId)`.
pub fn thread_for_delivery(host: &Arc<AgentHost>, delivery_id: &str) -> AgentResult<Option<String>> {
    let Some(task_id) = deps::task_id_for_delivery(host, delivery_id)? else {
        return Ok(None);
    };
    Ok(store(host).task(&task_id)?.map(|task| task.thread_id))
}

/// `deliveryTaskGone(deliveryId)`.
pub fn delivery_task_gone(host: &Arc<AgentHost>, delivery_id: &str) -> AgentResult<bool> {
    let Some(task_id) = deps::task_id_for_delivery(host, delivery_id)? else {
        return Ok(false);
    };
    Ok(store(host).task(&task_id)?.is_none())
}

/// `endWorkOfGoneTasks()`: ends the queued and running work of deleted tasks; gives the agents whose work ended, in
/// order.
pub async fn end_work_of_gone_tasks(host: &Arc<AgentHost>) -> AgentResult<Vec<String>> {
    let mut agent_ids: Vec<String> = Vec::new();
    for work in deps::unfinished_task_deliveries(host)? {
        let task_id = work.get("taskId").and_then(Value::as_str).unwrap_or_default();
        if store(host).task(task_id)?.is_some() {
            continue;
        }
        let agent_id = work.get("agentId").and_then(Value::as_str).unwrap_or_default().to_string();
        let delivery_id = work.get("deliveryId").and_then(Value::as_str).unwrap_or_default();
        if work.get("queued").and_then(Value::as_bool) == Some(true) {
            deps::cancel_now(host, &agent_id, delivery_id)?;
        } else {
            deps::mark_terminal(host, delivery_id, "interrupted", &text("error.backend.threadNotFound")).await?;
        }
        if !agent_ids.contains(&agent_id) {
            agent_ids.push(agent_id);
        }
    }
    Ok(agent_ids)
}

/// `isPersonThread(agentId, threadId)`.
pub fn is_person_thread(host: &Arc<AgentHost>, agent_id: &str, thread_id: &str) -> AgentResult<bool> {
    Ok(store(host)
        .task_for_thread(thread_id)?
        .is_some_and(|thread| thread.agent_id == agent_id && thread.origin == "user" && thread.routine_id.is_none()))
}

/// `isBranchThread(threadId)`.
pub fn is_branch_thread(host: &Arc<AgentHost>, thread_id: &str) -> AgentResult<bool> {
    Ok(store(host).task_for_thread(thread_id)?.is_some_and(|thread| thread.branch.is_some()))
}

/// `isRoutineThreadId(threadId)`.
pub fn is_routine_thread_id(host: &Arc<AgentHost>, thread_id: &str) -> AgentResult<bool> {
    Ok(store(host).task_for_thread(thread_id)?.is_some_and(|thread| thread.routine_id.is_some()))
}

/// `taskForThread(threadId)`.
pub fn task_for_thread(host: &Arc<AgentHost>, thread_id: &str) -> AgentResult<Option<String>> {
    Ok(store(host).task_for_thread(thread_id)?.map(|thread| thread.task_id))
}

/// `threadIdsForAgent(agentId)`.
pub fn thread_ids_for_agent(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<Vec<String>> {
    store(host).thread_ids_for_agent(agent_id)
}

/// `deleteForAgent(agentId)`.
pub fn delete_for_agent(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<()> {
    cancel_progress_publish(host, agent_id);
    let task_ids = store(host).task_ids_for_agent(agent_id)?;
    {
        let mut state = threads(host).state();
        for task_id in &task_ids {
            state.progress.remove(task_id);
            state.stopped_turns.remove(task_id);
            state.user_stops.remove(task_id);
        }
    }
    store(host).delete_for_agent(agent_id)
}

// ---- the agent's task tools ----

/// `AgentTaskCaller`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TaskCaller {
    pub agent_id: String,
    pub in_execution_thread: bool,
    pub requester_ids: Vec<String>,
    /// The audience of the calling turn (project sharing).
    pub audience_ids: Vec<String>,
    /// The members who sent a message of the calling turn.
    pub started_by_members: Vec<String>,
}

/// The tool services over the host, for the audience rule of project sharing.
fn share_env(host: &Arc<AgentHost>) -> crate::tools::host_env::HostEnv {
    crate::tools::host_env::HostEnv::detached(host)
}

/// A member of the audience cannot read the thread of the task. A failed lookup counts as a refusal.
fn hidden_from_audience(host: &Arc<AgentHost>, agent_id: &str, task_id: &str, audience: &[String]) -> bool {
    crate::tools::share::all_read(&share_env(host), audience, agent_id, &crate::tools::share::Chat::Task(task_id.to_string()))
        .map(|read| !read)
        .unwrap_or(true)
}

/// A member who reads the main chat, where a report lands, cannot read the thread of the task.
fn withheld_from_main_readers(host: &Arc<AgentHost>, agent_id: &str, task_id: &str) -> bool {
    use crate::tools::env::ToolEnv;
    use codebot_app_services::host::SharedChat;
    let env = share_env(host);
    let Ok(readers) = env.sharing_readers_of(agent_id, SharedChat::Main) else { return true };
    readers.iter().any(|reader| !env.sharing_can_read(reader, agent_id, SharedChat::Task(task_id)).unwrap_or(false))
}

/// The audience of a message that no tool call causes: the readers of the thread and the carried audience of its
/// messages. With no record, every limited member of the agent.
fn thread_audience_of(host: &Arc<AgentHost>, task: &ThreadRecord) -> Vec<String> {
    let env = share_env(host);
    let carried = deps::task_audience_ids(host, &task.task_id);
    match crate::tools::share::thread_audience(&env, &task.agent_id, &task.task_id, carried) {
        Ok(ids) => ids,
        Err(_) => {
            use crate::tools::env::ToolEnv;
            env.sharing_limited_members(&task.agent_id).unwrap_or_default()
        }
    }
}

/// `codeBotToolFailure(message)`.
pub fn tool_failure(message: &str) -> Value {
    json!({
        "success": false,
        "contentItems": [{ "type": "inputText", "text": serde_json::to_string(&json!({ "error": message })).unwrap_or_default() }],
    })
}

/// `codeBotToolResult(value)`.
pub fn tool_result(value: &Value) -> Value {
    json!({ "success": true, "contentItems": [{ "type": "inputText", "text": serde_json::to_string(value).unwrap_or_default() }] })
}

/// `z.string().trim().min(1).max(max)` of a field of a strict object: the trimmed text, or None.
fn trimmed_field(arguments: &Map<String, Value>, key: &str, max: usize) -> Option<String> {
    let text = js_trim(arguments.get(key)?.as_str()?);
    (!text.is_empty() && utf16_len(text) <= max).then(|| text.to_string())
}

/// `z.strictObject({...})` with these keys only.
fn strict_object<'a>(arguments: &'a Value, keys: &[&str]) -> Option<&'a Map<String, Value>> {
    let object = arguments.as_object()?;
    object.keys().all(|key| keys.contains(&key.as_str())).then_some(object)
}

/// `handleTool(params, caller)`: `start_task`, `message_task` and `close_task`; None for another tool.
pub async fn handle_tool(host: &Arc<AgentHost>, params: &Value, caller: &TaskCaller) -> AgentResult<Option<Value>> {
    let tool = params.get("tool").and_then(Value::as_str).unwrap_or_default();
    let arguments = params.get("arguments").unwrap_or(&Value::Null);
    match tool {
        MESSAGE_TASK_TOOL => {
            let parsed = strict_object(arguments, &["taskId", "text"]).and_then(|arguments| {
                Some((
                    trimmed_field(arguments, "taskId", IDENTIFIER_LIMIT)?,
                    trimmed_field(arguments, "text", MESSAGE_TEXT_LIMIT)?,
                ))
            });
            let Some((task_id, text)) = parsed else {
                return Ok(Some(tool_failure(&crate::texts::text("error.backend.taskControlInvalid"))));
            };
            if caller.in_execution_thread {
                return Ok(Some(tool_failure(&crate::texts::text("error.backend.taskOwnChatOnly"))));
            }
            let _permit = threads(host).starts.acquire().await;
            message_task(host, params, caller, &task_id, &text).await.map(Some)
        }
        CLOSE_TASK_TOOL => {
            let parsed = strict_object(arguments, &["taskId"])
                .and_then(|arguments| trimmed_field(arguments, "taskId", IDENTIFIER_LIMIT));
            let Some(task_id) = parsed else {
                return Ok(Some(tool_failure(&crate::texts::text("error.backend.taskControlInvalid"))));
            };
            if caller.in_execution_thread {
                return Ok(Some(tool_failure(&crate::texts::text("error.backend.taskOwnChatOnly"))));
            }
            close_task_tool(host, caller, &task_id).await.map(Some)
        }
        START_TASK_TOOL => {
            let parsed = strict_object(arguments, &["title", "brief"]).and_then(|arguments| {
                Some((
                    trimmed_field(arguments, "title", AGENT_TASK_TITLE_LIMIT)?,
                    trimmed_field(arguments, "brief", MESSAGE_TEXT_LIMIT)?,
                ))
            });
            let Some((title, brief)) = parsed else {
                return Ok(Some(tool_failure(&crate::texts::text("error.backend.taskToolInvalid"))));
            };
            if caller.in_execution_thread {
                return Ok(Some(tool_failure(&crate::texts::text("error.backend.taskOwnChatOnly"))));
            }
            let _permit = threads(host).starts.acquire().await;
            start_task_tool(host, params, caller, &title, &brief).await.map(Some)
        }
        _ => Ok(None),
    }
}

fn started_by(host: &Arc<AgentHost>, agent_id: &str, task_id: &str) -> AgentResult<Option<ThreadRecord>> {
    Ok(store(host).task(task_id)?.filter(|task| is_started_task(task) && task.agent_id == agent_id))
}

/// `JSON.stringify(values)` of strings.
fn json_text(values: &Value) -> String {
    serde_json::to_string(values).unwrap_or_default()
}

fn tool_key(prefix: &str, caller: &TaskCaller, params: &Value) -> String {
    let turn_id = params.get("turnId").cloned().unwrap_or(Value::Null);
    let call_id = params.get("callId").cloned().unwrap_or(Value::Null);
    format!("{prefix}:{}", sha256_hex(&json_text(&json!([caller.agent_id, turn_id, call_id]))))
}

/// `#queued` hook: the queue of the agent changed.
pub fn queued(host: &Arc<AgentHost>, agent_id: &str) {
    deps::emit_queue(host, agent_id);
    deps::schedule_drain(host, agent_id);
}

async fn enqueue_logged(host: &Arc<AgentHost>, input: Value, agent_id: &str, warning: &str) -> bool {
    match deps::enqueue(host, input).await {
        Ok(_) => true,
        Err(error) => {
            tracing::warn!(agent_id, error = %error.message, "{warning}");
            false
        }
    }
}

async fn message_task(
    host: &Arc<AgentHost>,
    params: &Value,
    caller: &TaskCaller,
    task_id: &str,
    text: &str,
) -> AgentResult<Value> {
    let Some(task) = started_by(host, &caller.agent_id, task_id)?
        .filter(|task| !hidden_from_audience(host, &caller.agent_id, &task.task_id, &caller.audience_ids))
    else {
        return Ok(tool_failure(&crate::texts::text("error.backend.taskNotFound")));
    };
    let key = tool_key("message-task", caller, params);
    if deps::delivery_for_key(host, &key)?.is_some() {
        return Ok(pure::messaged_task_result(&task.task_id, &task.title, false));
    }
    let running = task.is_open() && !finished(host, &task)?;
    if !running && unfinished_tasks(host, &caller.agent_id)? >= AGENT_STARTED_UNFINISHED_TASKS {
        return Ok(tool_failure(&text_with(
            "error.backend.taskUnfinishedLimit",
            &[("count", Param::Number(AGENT_STARTED_UNFINISHED_TASKS as f64))],
        )));
    }
    if !task.is_open() {
        if store(host).open_task_ids(&caller.agent_id)?.len() >= AGENT_TASKS_LIMIT {
            return Ok(tool_failure(&limit_text()));
        }
        reopen(host, &task)?;
    }
    let input = json!({
        "sender": { "kind": "agent", "agentId": caller.agent_id },
        "requesterIds": caller.requester_ids,
        "audienceIds": caller.audience_ids,
        "taskId": task.task_id,
        "recipientAgentIds": [caller.agent_id],
        "text": text,
        "replyToMessageId": null,
        "idempotencyKey": key,
    });
    if !enqueue_logged(host, input, &caller.agent_id, "Could not queue a message for a task.").await {
        return Ok(tool_failure(&crate::texts::text("error.backend.taskMessageFailed")));
    }
    changed(host, &caller.agent_id)?;
    queued(host, &caller.agent_id);
    Ok(pure::messaged_task_result(&task.task_id, &task.title, running))
}

async fn close_task_tool(host: &Arc<AgentHost>, caller: &TaskCaller, task_id: &str) -> AgentResult<Value> {
    let Some(task) = started_by(host, &caller.agent_id, task_id)?
        .filter(|task| !hidden_from_audience(host, &caller.agent_id, &task.task_id, &caller.audience_ids))
    else {
        return Ok(tool_failure(&crate::texts::text("error.backend.taskNotFound")));
    };
    if task.is_open() {
        let closed = crate::threads::service::close_task(host, &caller.agent_id, &task.task_id).await;
        if let Err(error) = closed {
            tracing::warn!(agent_id = caller.agent_id, error = %error.message, "Could not close a task for its agent.");
            return Ok(tool_failure(&crate::texts::text("error.backend.taskStillRunning")));
        }
    }
    Ok(tool_result(&json!({ "taskId": task.task_id, "title": task.title, "state": "closed" })))
}

async fn start_task_tool(
    host: &Arc<AgentHost>,
    params: &Value,
    caller: &TaskCaller,
    title: &str,
    brief: &str,
) -> AgentResult<Value> {
    let key = tool_key("start-task", caller, params);
    let started = deps::delivery_for_key(host, &key)?;
    let started_task_id = match started
        .as_ref()
        .and_then(|context| context.get("delivery"))
        .and_then(|delivery| delivery.get("id"))
        .and_then(Value::as_str)
    {
        Some(delivery_id) => deps::task_id_for_delivery(host, delivery_id)?,
        None => None,
    };
    if let Some(started_task_id) = started_task_id
        && let Some(started_task) = store(host).task(&started_task_id)?
    {
        return started_result(host, &started_task);
    }
    let mut open = Vec::new();
    for task_id in store(host).open_task_ids(&caller.agent_id)? {
        if let Some(task) = store(host).task(&task_id)? {
            open.push(task);
        }
    }
    let mut finished_tasks = Vec::new();
    for task in &open {
        if finished(host, task)? {
            finished_tasks.push(task.clone());
        }
    }
    if unfinished_tasks(host, &caller.agent_id)? >= AGENT_STARTED_UNFINISHED_TASKS {
        return Ok(tool_failure(&text_with(
            "error.backend.taskUnfinishedLimit",
            &[("count", Param::Number(AGENT_STARTED_UNFINISHED_TASKS as f64))],
        )));
    }
    let mut finished_by_agent: Vec<ThreadRecord> = finished_tasks.into_iter().filter(is_started_task).collect();
    // `right.updatedAt.localeCompare(left.updatedAt)`: the times are ISO strings of one form, so the order of their
    // bytes is the order of the collation.
    finished_by_agent.sort_by(|left, right| right.updated_at.cmp(&left.updated_at));
    let others = open.len() - finished_by_agent.len();
    let kept = AGENT_STARTED_FINISHED_KEPT.min((AGENT_TASKS_LIMIT - 1).saturating_sub(others));
    let archived: Vec<ThreadRecord> = finished_by_agent.into_iter().skip(kept).collect();
    if open.len() - archived.len() >= AGENT_TASKS_LIMIT {
        return Ok(tool_failure(&limit_text()));
    }
    for task in &archived {
        close_quietly(host, task)?;
    }
    let task = create(host, &caller.agent_id, title, "agent")?;
    if !archived.is_empty() {
        archived_hook(host, &caller.agent_id, &archived).await;
    }
    let input = json!({
        "sender": { "kind": "agent", "agentId": caller.agent_id },
        "requesterIds": caller.requester_ids,
        "audienceIds": caller.audience_ids,
        "taskId": task.task_id,
        "heldRequestIds": deps::open_teammate_request_ids(host, &caller.agent_id, params.get("turnId").and_then(Value::as_str).unwrap_or_default())?,
        "recipientAgentIds": [caller.agent_id],
        "text": brief,
        "replyToMessageId": null,
        "idempotencyKey": key,
    });
    let queued_ok = enqueue_logged(host, input, &caller.agent_id, "Could not queue the brief of a new task.").await;
    for archived_task in &archived {
        release_held_requests(host, archived_task).await?;
    }
    if !queued_ok {
        discard(host, &task)?;
        if !archived.is_empty() {
            changed(host, &caller.agent_id)?;
        }
        return Ok(tool_failure(&crate::texts::text("error.backend.taskStartFailed")));
    }
    if !caller.started_by_members.is_empty() {
        use crate::tools::env::ToolEnv;
        if let Err(error) = share_env(host).sharing_add_started(&caller.agent_id, &caller.started_by_members, &task.task_id) {
            tracing::warn!(agent_id = caller.agent_id, error = %error.message(), "A started thread was not recorded for its members.");
        }
    }
    changed(host, &caller.agent_id)?;
    queued(host, &caller.agent_id);
    started_result(host, &task)
}

/// The `archived` hook of `AgentService`: the plan continuations and memory reviews of the tasks that `start_task`
/// closed end, then the drain runs again.
async fn archived_hook(host: &Arc<AgentHost>, agent_id: &str, tasks: &[ThreadRecord]) {
    for task in tasks {
        crate::threads::log_failure(
            "The plan continuation of a closed task did not end.",
            deps::end_plan_continuation(host, agent_id, Some(&task.task_id)),
        );
        crate::threads::log_failure(
            "The memory review of a closed task did not run.",
            deps::memory_thread_closed(host, agent_id, &task.thread_id).await,
        );
    }
    deps::schedule_drain(host, agent_id);
}

fn started_result(host: &Arc<AgentHost>, task: &ThreadRecord) -> AgentResult<Value> {
    let mut senders: Vec<String> = Vec::new();
    for request_id in deps::open_requests_held_by_task(host, &task.agent_id, &task.task_id)? {
        if let Some(sender) = deps::request_sender_agent_id(host, &request_id)?
            && !senders.contains(&sender)
        {
            senders.push(sender);
        }
    }
    let mut waiting = Vec::with_capacity(senders.len());
    for sender in senders {
        let name = agent(host, &sender)?.and_then(|agent| field(&agent, "name").map(str::to_string));
        waiting.push(name.unwrap_or(sender));
    }
    Ok(pure::started_task_result(&task.task_id, &task.title, &waiting))
}

/// `releaseHeldRequests(task)`: the teammates' requests that the task held get the task's title as the answer.
pub async fn release_held_requests(host: &Arc<AgentHost>, task: &ThreadRecord) -> AgentResult<()> {
    let request_ids = requests_left(host, task)?;
    if request_ids.is_empty() {
        return Ok(());
    }
    let key = format!("task-release:{}", sha256_hex(&json_text(&json!([task.task_id, request_ids]))));
    let input = json!({
        "sender": { "kind": "agent", "agentId": task.agent_id },
        "requesterIds": deps::task_requester_ids(host, &task.task_id)?,
        "audienceIds": thread_audience_of(host, task),
        "senderTaskId": task.task_id,
        "heldRequestIds": request_ids,
        "recipientAgentIds": [task.agent_id],
        "text": if withheld_from_main_readers(host, &task.agent_id, &task.task_id) { crate::tools::share::REPORT_WITHHELD } else { task.title.as_str() },
        "replyToMessageId": null,
        "expectsReply": false,
        "idempotencyKey": key,
    });
    if enqueue_logged(host, input, &task.agent_id, "Could not queue the report of a closed task.").await {
        queued(host, &task.agent_id);
    }
    Ok(())
}

/// `releaseAfterLostWork(taskId)`.
pub async fn release_after_lost_work(host: &Arc<AgentHost>, task_id: &str) -> AgentResult<()> {
    let Some(task) = store(host).task(task_id)? else {
        return Ok(());
    };
    if !task.is_open()
        || deps::task_awaits_teammate(host, &task.agent_id, task_id)?
        || requests_left(host, &task)?.is_empty()
    {
        return Ok(());
    }
    store(host).set_outcome(task_id, "interrupted")?;
    changed(host, &task.agent_id)?;
    release_held_requests(host, &task).await
}

fn requests_left(host: &Arc<AgentHost>, task: &ThreadRecord) -> AgentResult<Vec<String>> {
    let mut left = Vec::new();
    for request_id in deps::requests_left_by_task(host, &task.agent_id, &task.task_id)? {
        let Some(requester) = deps::request_sender_agent_id(host, &request_id)? else {
            continue;
        };
        if agent(host, &requester)?.is_some() {
            left.push(request_id);
        }
    }
    Ok(left)
}

// ---- events ----

/// `changed(agentId)`: sends the task list of the agent (`agent-tasks-changed`).
pub fn changed(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<()> {
    cancel_progress_publish(host, agent_id);
    let snapshot = snapshot(host, agent_id)?;
    host.emit(json!({ "type": "agent-tasks-changed", "snapshot": snapshot }));
    Ok(())
}

/// `#progressChanged(agentId)`: the list with the new progress, at most once each `PROGRESS_PUBLISH_MS`.
fn progress_changed(host: &Arc<AgentHost>, agent_id: &str) {
    let (timer, cancelled) = {
        let mut state = threads(host).state();
        if state.progress_publish.contains_key(agent_id) {
            return;
        }
        state.next_timer += 1;
        let timer = state.next_timer;
        let (cancel, cancelled) = oneshot::channel();
        state.progress_publish.insert(agent_id.to_string(), (timer, cancel));
        (timer, cancelled)
    };
    let sleep = threads(host).clock.sleep(PROGRESS_PUBLISH_MS);
    let agent_id = agent_id.to_string();
    host.spawn(move |host| async move {
        tokio::select! {
            biased;
            _ = cancelled => return,
            () = sleep => {}
        }
        {
            let mut state = threads(&host).state();
            if state.progress_publish.get(&agent_id).map(|(number, _)| *number) != Some(timer) {
                return;
            }
            state.progress_publish.remove(&agent_id);
        }
        if let Err(error) = changed(&host, &agent_id) {
            tracing::warn!(agent_id, error = %error.message, "Could not send the task list with its progress.");
        }
    });
}

fn cancel_progress_publish(host: &Arc<AgentHost>, agent_id: &str) {
    threads(host).state().progress_publish.remove(agent_id);
}

/// `dispose()`: the progress timers stop.
pub fn dispose(host: &Arc<AgentHost>) {
    threads(host).state().progress_publish.clear();
}

/// `#taskOf(threadId)`. A failure to read is logged and the event is not a task's: the event goes on to the renderer.
fn task_of(host: &Arc<AgentHost>, thread_id: Option<&str>) -> AgentResult<Option<ThreadRecord>> {
    let Some(thread_id) = thread_id.filter(|thread| !thread.is_empty()) else {
        return Ok(None);
    };
    let found = conversation(host, |runtime| runtime.is_task_thread(Some(thread_id))).and_then(|task_thread| {
        if task_thread { store(host).task_for_thread(thread_id) } else { Ok(None) }
    });
    Ok(found.unwrap_or_else(|error| {
        tracing::warn!(thread_id, error = %error.message, "Could not read the task of an event.");
        None
    }))
}

/// `event(event)`, the stage of `#emit`: true when the event is the task's (it is sent as a task event instead).
pub fn event(host: &Arc<AgentHost>, event: &Value) -> bool {
    match event_now(host, event) {
        Ok(taken) => taken,
        Err(error) => {
            tracing::warn!(error = %error.message, "A task event failed.");
            true
        }
    }
}

fn str_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn event_now(host: &Arc<AgentHost>, event: &Value) -> AgentResult<bool> {
    match str_field(event, "type") {
        Some("conversation") => {
            let snapshot = event.get("snapshot").unwrap_or(&Value::Null);
            let Some(task) = task_of(host, str_field(snapshot, "threadId"))? else {
                return Ok(false);
            };
            host.emit(json!({ "type": "agent-task-conversation", "taskId": task.task_id, "snapshot": snapshot }));
            Ok(true)
        }
        Some("conversation-delta") => {
            let Some(task) = task_of(host, str_field(event, "threadId"))? else {
                return Ok(false);
            };
            let mut delta = event.as_object().cloned().unwrap_or_default();
            delta.insert("type".into(), json!("agent-task-conversation-delta"));
            delta.insert("taskId".into(), json!(task.task_id));
            host.emit(Value::Object(delta));
            Ok(true)
        }
        Some("turn-progress") => {
            let Some(task) = task_of(host, str_field(event, "threadId"))? else {
                return Ok(false);
            };
            let detail = utf16_head(str_field(event, "detail").unwrap_or_default(), AGENT_TASK_PROGRESS_LIMIT);
            threads(host).state().progress.insert(task.task_id.clone(), detail);
            progress_changed(host, &task.agent_id);
            Ok(true)
        }
        Some("turn-started") => {
            let Some(task) = task_of(host, str_field(event, "threadId"))? else {
                return Ok(false);
            };
            {
                let mut state = threads(host).state();
                state.progress.remove(&task.task_id);
                if state.user_stops.get(&task.task_id).map(String::as_str) != str_field(event, "turnId") {
                    state.user_stops.remove(&task.task_id);
                }
            }
            if task.error.is_some() {
                store(host).set_error(&task.task_id, None)?;
            }
            store(host).touch(&task.task_id)?;
            changed(host, &task.agent_id)?;
            Ok(true)
        }
        Some("turn-completed") => {
            let Some(task) = task_of(host, str_field(event, "threadId"))? else {
                return Ok(false);
            };
            let flag = |key: &str| event.get(key).is_some_and(truthy);
            let announced = !flag("quiet") && !flag("continues");
            let reports = announced && reports_turn(host, &task, event)?;
            threads(host).state().progress.remove(&task.task_id);
            let outcome = match str_field(event, "status") {
                Some("completed") => "completed",
                Some("failed") => "failed",
                _ => "interrupted",
            };
            store(host).set_outcome(&task.task_id, outcome)?;
            changed(host, &task.agent_id)?;
            let waiters = threads(host).state().turn_end_waiters.remove(&task.task_id);
            for (_, ended) in waiters.unwrap_or_default() {
                let _ = ended.send(());
            }
            if announced {
                host.emit(json!({
                    "type": "thread-turn-completed",
                    "taskId": task.task_id,
                    "routine": task.routine_id.is_some(),
                    "turn": event,
                }));
                if reports {
                    report_once(host, task, event.clone());
                }
            }
            Ok(true)
        }
        Some("queue-changed") => {
            let agent_id = event.get("snapshot").and_then(|snapshot| str_field(snapshot, "agentId")).unwrap_or_default();
            let listed = store(host)
                .open_task_ids(agent_id)
                .and_then(|open| if open.is_empty() { Ok(()) } else { changed(host, agent_id) });
            if let Err(error) = listed {
                tracing::warn!(agent_id, error = %error.message, "Could not send the task list after a queue change.");
            }
            Ok(false)
        }
        _ => Ok(false),
    }
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0 && !number.is_nan()),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

fn reports_turn(host: &Arc<AgentHost>, task: &ThreadRecord, event: &Value) -> AgentResult<bool> {
    if !is_started_task(task) || !task.is_open() {
        return Ok(false);
    }
    if str_field(event, "origin") == Some("user")
        && deps::open_requests_held_by_task(host, &task.agent_id, &task.task_id)?.is_empty()
    {
        return Ok(false);
    }
    if deps::task_awaits_agent(host, &task.agent_id, &task.task_id)? {
        return Ok(false);
    }
    let turn_id = str_field(event, "turnId");
    let state = threads(host).state();
    let stopped = state.stopped_turns.get(&task.task_id).map(String::as_str) == turn_id;
    Ok(!stopped || state.user_stops.get(&task.task_id).map(String::as_str) == turn_id)
}

/// `#reportOnce(task, event)`, forked: the report is pending until it is queued.
fn report_once(host: &Arc<AgentHost>, task: ThreadRecord, event: Value) {
    *threads(host).state().pending_reports.entry(task.task_id.clone()).or_insert(0) += 1;
    crate::threads::fork(host, move |host| async move {
        report(&host, &task, &event).await;
        let mut state = threads(&host).state();
        let left = state.pending_reports.get(&task.task_id).copied().unwrap_or(1).saturating_sub(1);
        if left > 0 {
            state.pending_reports.insert(task.task_id.clone(), left);
        } else {
            state.pending_reports.remove(&task.task_id);
        }
    });
}

async fn report(host: &Arc<AgentHost>, ended: &ThreadRecord, event: &Value) {
    let task = match store(host).task(&ended.task_id) {
        Ok(Some(task)) => task,
        Ok(None) => ended.clone(),
        Err(error) => {
            tracing::warn!(agent_id = ended.agent_id, error = %error.message, "Could not read a task for its report.");
            return;
        }
    };
    let status = str_field(event, "status").unwrap_or_default();
    let turn_id = str_field(event, "turnId").unwrap_or_default();
    if status == "completed"
        && !withheld_from_main_readers(host, &task.agent_id, &task.task_id)
        && let Err(error) = show_task_pages(host, &task, turn_id).await
    {
        tracing::warn!(agent_id = task.agent_id, error = %error.message, "Could not show task pages in the main chat.");
    }
    let queued_now = async {
        let answer = deps::turn_answer(host, &task.agent_id, &task.thread_id, turn_id)?;
        let answer = if withheld_from_main_readers(host, &task.agent_id, &task.task_id) {
            Some(crate::tools::share::REPORT_WITHHELD.to_string())
        } else {
            answer
        };
        let text = pure::task_report_text(&task.title, task.error.as_deref(), status, answer.as_deref());
        let input = json!({
            "sender": { "kind": "agent", "agentId": task.agent_id },
            "requesterIds": deps::task_requester_ids(host, &task.task_id)?,
            "audienceIds": thread_audience_of(host, &task),
            "senderTaskId": task.task_id,
            "heldRequestIds": deps::open_requests_held_by_task(host, &task.agent_id, &task.task_id)?,
            "recipientAgentIds": [task.agent_id],
            "text": text,
            "replyToMessageId": null,
            "expectsReply": false,
            "idempotencyKey": format!("task-report:{turn_id}"),
        });
        Ok::<bool, AgentError>(enqueue_logged(host, input, &task.agent_id, "Could not queue a task report.").await)
    };
    match queued_now.await {
        Ok(true) => queued(host, &task.agent_id),
        Ok(false) => {}
        Err(error) => tracing::warn!(agent_id = task.agent_id, error = %error.message, "A task report failed."),
    }
}

/// `#showTaskPages(task, turnId)`: the pages that the task's run made also show in the main chat.
async fn show_task_pages(host: &Arc<AgentHost>, task: &ThreadRecord, turn_id: &str) -> AgentResult<()> {
    let Some(main_thread) = agent(host, &task.agent_id)?.and_then(|agent| field(&agent, "threadId").map(str::to_string))
    else {
        return Ok(());
    };
    if main_thread.is_empty() {
        return Ok(());
    }
    let shown: Vec<String> = ensure_snapshot(host, &task.agent_id, &main_thread)?
        .get("messages")
        .and_then(Value::as_array)
        .map(|messages| messages.iter().filter_map(|message| str_field(message, "id").map(str::to_string)).collect())
        .unwrap_or_default();
    let mut staged: Vec<String> = Vec::new();
    let result = show_pages(host, task, turn_id, &main_thread, &shown, &mut staged).await;
    if result.is_err() {
        let _ = deps::discard_staged_generated_attachments(host, &staged).await;
    }
    result
}

fn ensure_snapshot(host: &Arc<AgentHost>, agent_id: &str, thread_id: &str) -> AgentResult<Value> {
    conversation(host, |runtime| runtime.ensure_snapshot(agent_id, Some(thread_id)))?.map_err(AgentError::new)
}

async fn show_pages(
    host: &Arc<AgentHost>,
    task: &ThreadRecord,
    turn_id: &str,
    main_thread: &str,
    shown: &[String],
    staged: &mut Vec<String>,
) -> AgentResult<()> {
    let task_messages = ensure_snapshot(host, &task.agent_id, &task.thread_id)?
        .get("messages")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut added: Vec<Value> = Vec::new();
    for page in pure::run_pages(&task_messages) {
        let page_id = str_field(&page, "id").unwrap_or_default();
        let id = visual_reply_message_id(main_thread, &task.thread_id, page_id);
        let attachment = page
            .get("attachments")
            .and_then(Value::as_array)
            .and_then(|list| list.first())
            .cloned()
            .unwrap_or(Value::Null);
        if shown.contains(&id) {
            continue;
        }
        let Some(file) = deps::resolve_attachment(host, str_field(&attachment, "id").unwrap_or_default()).await? else {
            continue;
        };
        let copy = deps::stage_generated_copy(
            host,
            json!({
                "sourcePath": file.get("path"),
                "name": file.get("name"),
                "mimeType": file.get("mimeType"),
                "ownerAgentId": task.agent_id,
                "ownerThreadId": main_thread,
            }),
        )
        .await?;
        if let Some(copy_id) = str_field(&copy, "id") {
            staged.push(copy_id.to_string());
        }
        added.push(json!({
            "id": id,
            "author": "assistant",
            "source": "assistant",
            "text": page.get("text"),
            "createdAt": threads(host).clock.now_iso(),
            "status": "completed",
            "itemType": page.get("itemType"),
            "attachments": [copy],
        }));
    }
    if added.is_empty() {
        return Ok(());
    }
    let mut chat = ensure_snapshot(host, &task.agent_id, main_thread)?;
    if let Some(messages) = chat.get_mut("messages").and_then(Value::as_array_mut) {
        messages.extend(added);
        *messages = codebot_runtime::conversation_order::sort_conversation_messages(messages);
    }
    let stored = deps::persist_generated_attachments_with_conversation(
        host,
        &chat,
        "attachment.task-pages-shown",
        &json!({ "taskId": task.task_id, "turnId": turn_id }),
        staged,
    )?;
    chat["revision"] = stored.get("revision").cloned().unwrap_or(Value::Null);
    conversation(host, |runtime| {
        let target = crate::conversation::live_target(runtime, &task.agent_id, Some(main_thread));
        let live = chat.clone();
        runtime.edit_snapshot(&target, |current| *current = live);
        runtime.publish_conversation(&mut chat, None)
    })?
    .map_err(AgentError::new)
}

fn unfinished_tasks(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<usize> {
    let mut count = 0;
    for task_id in store(host).open_task_ids(agent_id)? {
        let Some(task) = store(host).task(&task_id)? else {
            continue;
        };
        if task.routine_id.is_none() && !finished(host, &task)? {
            count += 1;
        }
    }
    Ok(count)
}

fn finished(host: &Arc<AgentHost>, task: &ThreadRecord) -> AgentResult<bool> {
    Ok(!loaded_active_turn(host, &task.thread_id)?.is_some_and(|turn| !turn.is_empty())
        && !turn_active(host, &task.agent_id, &task.thread_id)?
        && !deps::task_busy(host, &task.agent_id, &task.task_id)?)
}

fn public_task_with(
    host: &Arc<AgentHost>,
    task: &ThreadRecord,
    work: &HashMap<String, TaskWork>,
    awaited: &[Value],
) -> AgentResult<Value> {
    let open = task.is_open();
    let active_turn_id = if open {
        conversation(host, |runtime| {
            runtime.loaded_execution_snapshot(&task.thread_id).and_then(|snapshot| snapshot.get("activeTurnId")).cloned()
        })?
        .filter(|turn| !turn.is_null())
    } else {
        None
    };
    let task_work = if open { work.get(&task.task_id) } else { None };
    let queued_messages: Vec<Value> = task_work
        .map(|work| {
            work.queued_messages
                .iter()
                .map(|message| {
                    let text = pure::expand_attachment_references(str_field(message, "text").unwrap_or_default());
                    json!({
                        "deliveryId": message.get("deliveryId"),
                        "text": utf16_head(&text, AGENT_TASK_QUEUED_PREVIEW),
                        "createdAt": message.get("createdAt"),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let running = active_turn_id.is_some() || task_work.is_some_and(|work| work.active);
    let state = if !open {
        "closed"
    } else if running {
        "running"
    } else if !queued_messages.is_empty() {
        "queued"
    } else {
        "idle"
    };
    let hold = if state == "queued" {
        pure::public_hold(deps::task_hold(host, &task.agent_id, &task.task_id)?.as_deref())
    } else {
        None
    };
    let progress = match &active_turn_id {
        Some(turn) if truthy(turn) => threads(host).state().progress.get(&task.task_id).cloned(),
        _ => None,
    };
    let awaited_replies: Vec<Value> = if open {
        awaited
            .iter()
            .filter(|reply| str_field(reply, "taskId") == Some(task.task_id.as_str()))
            .map(|reply| {
                json!({
                    "messageId": reply.get("messageId"),
                    "recipientAgentId": reply.get("recipientAgentId"),
                    "status": reply.get("status"),
                })
            })
            .collect()
    } else {
        Vec::new()
    };
    Ok(json!({
        "id": task.task_id,
        "agentId": task.agent_id,
        "threadId": task.thread_id,
        "origin": task.origin,
        "title": pure::fit_agent_task_title(&task.title),
        "state": state,
        "outcome": task.outcome,
        "hold": hold,
        "activeTurnId": active_turn_id,
        "progress": progress,
        "error": if task.outcome.as_deref() == Some("failed") { json!(task.error) } else { Value::Null },
        "queuedMessages": queued_messages,
        "queue": task_work.map(|work| work.queue.clone()).unwrap_or_default(),
        "awaitedReplies": awaited_replies,
        "createdAt": task.created_at,
        "updatedAt": task.updated_at,
        "closedAt": task.closed_at,
        "branch": public_branch(host, task)?,
        "routineId": task.routine_id,
    }))
}

fn public_branch(host: &Arc<AgentHost>, task: &ThreadRecord) -> AgentResult<Value> {
    let Some(branch) = &task.branch else {
        return Ok(Value::Null);
    };
    let main_thread = agent(host, &task.agent_id)?.and_then(|agent| field(&agent, "threadId").map(str::to_string));
    if main_thread.as_deref() == Some(branch.source_thread_id.as_str()) {
        return Ok(json!({
            "sourceTaskId": null,
            "sourceTitle": null,
            "sourceMessageId": branch.source_message_id,
            "throughMessageId": branch.through_message_id,
        }));
    }
    let source = store(host).task_for_thread(&branch.source_thread_id)?;
    Ok(json!({
        "sourceTaskId": source.as_ref().map_or(branch.source_thread_id.clone(), |source| source.task_id.clone()),
        "sourceTitle": source.as_ref().map(|source| pure::fit_agent_task_title(&source.title)),
        "sourceMessageId": branch.source_message_id,
        "throughMessageId": branch.through_message_id,
    }))
}
