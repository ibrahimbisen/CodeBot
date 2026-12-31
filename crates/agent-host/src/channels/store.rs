//! `ChannelStore` (`src/backend/channel-store.ts`) over the SQL of `codebot_db::channels` (the `db:channels.q`
//! statement catalogue and the `channel_writes` endpoints, the same ones the TS store calls when the channels area runs
//! on Rust).
//!
//! Ported: the reads, the pages, the contexts (`context` makes one), `acceptContext`, `resetContextsForSession`,
//! `clearAgentContexts`, the summaries, the reads of members (`markRead`, `adoptReads`) and `delete`; the change writes
//! are in `channels/writes.rs`. `list` is in `channels/list.rs` over `channels/markdown`. Not yet: `memberFolders` and `rebuild`.
//!
//! The TS store keeps caches of the unread and task counts and of the member folders; they only save reads, so this
//! store reads each time. Every function runs on the agent thread (the TS store is synchronous).
use crate::channels::contract::{CONTEXT_RESET_ITEM_TYPE, decode_assignment, decode_channel, is_channel_message, is_channel_task};
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use codebot_db::store::CodeBotDb;
use codebot_db::unreadable_messages::{StoredMessage, log_unreadable};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

/// `Number.MAX_SAFE_INTEGER` (the default `before` of `messages`).
const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

/// `ChannelAssignment["state"]` values that hold a turn (`ACTIVE_ASSIGNMENT_STATES` of `channel-service.ts`).
pub const ACTIVE_ASSIGNMENT_STATES: &[&str] = &["starting", "running", "queued"];

/// `ChannelContext`.
#[derive(Debug, Clone, PartialEq)]
pub struct ChannelContext {
    pub thread_id: String,
    pub session_id: Option<String>,
    pub through_sequence: i64,
    pub summary_version: i64,
}

impl ChannelContext {
    pub fn to_json(&self) -> Value {
        json!({
            "threadId": self.thread_id,
            "sessionId": self.session_id,
            "throughSequence": self.through_sequence,
            "summaryVersion": self.summary_version,
        })
    }
}

/// `ChannelHistorySummary`.
#[derive(Debug, Clone, PartialEq)]
pub struct ChannelSummaryText {
    pub version: i64,
    pub through_sequence: i64,
    pub text: String,
}

/// One row of `executionThreads()`: `{ id: agentId, threadId, channelId }`.
#[derive(Debug, Clone, PartialEq)]
pub struct ExecutionThread {
    pub agent_id: String,
    pub thread_id: String,
    pub channel_id: String,
}

/// The store of one host (it keeps no state of its own: `Channels::writes` of the host keeps the completed-change counts
/// and the member-folder hook).
pub struct ChannelStore<'h> {
    pub(super) host: &'h AgentHost,
}

/// `channelStore` of the host.
pub fn store(host: &AgentHost) -> ChannelStore<'_> {
    ChannelStore { host }
}

fn failure(message: impl Into<String>) -> AgentError {
    AgentError::new(message)
}

fn required_string(row: &Value, column: &str) -> AgentResult<String> {
    row.get(column)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| failure(format!("Expected string column {column}.")))
}

fn required_number(row: &Value, column: &str) -> AgentResult<i64> {
    row.get(column)
        .and_then(Value::as_f64)
        .map(|number| number as i64)
        .ok_or_else(|| failure(format!("Expected number column {column}.")))
}

fn parse_column(row: &Value, column: &str) -> AgentResult<Value> {
    let text = required_string(row, column)?;
    crate::files::js_json_parse(&text).map_err(|error| failure(error.to_string()))
}

/// The message of a row. A message that cannot be read keeps the parts that can, and a line stands in for its text; one
/// without its id or its place is left out.
pub(super) fn shown_message(channel_id: &str, row: &Value, column: &str) -> AgentResult<Option<Value>> {
    let stored = parse_column(row, column)?;
    if is_channel_message(&stored) {
        return Ok(Some(stored));
    }
    let id = stored["id"].as_str().unwrap_or_default();
    log_unreadable("group chat message", channel_id, id);
    let message = &stored["message"];
    let line = StoredMessage {
        thread_id: channel_id.to_string(),
        id: message["id"].as_str().unwrap_or(id).to_string(),
        turn_id: message["turnId"].as_str().map(str::to_string),
        created_at: message["createdAt"].as_str().unwrap_or_default().to_string(),
        json: message.to_string(),
    };
    let mut shown = json!({
        "id": id,
        "channelId": channel_id,
        "sequence": stored["sequence"],
        "author": { "kind": "coordinator", "id": "coordinator", "name": "CodeBot" },
        "taskId": null,
        "superseded": false,
        "message": line.shown(),
    });
    for part in ["author", "taskId", "superseded"] {
        let default = std::mem::replace(&mut shown[part], stored[part].clone());
        if !is_channel_message(&shown) {
            shown[part] = default;
        }
    }
    Ok(is_channel_message(&shown).then_some(shown))
}

/// The rows that can be read. A damaged row stays as it is and does not stop the others.
fn readable<T>(kind: &str, owner: &str, rows: &[Value], read: impl Fn(&Value) -> AgentResult<T>) -> Vec<T> {
    let id = |row: &Value| {
        let columns = row.as_object().into_iter().flat_map(|row| row.values()).filter_map(Value::as_str);
        columns.filter_map(|text| crate::files::js_json_parse(text).ok()).find_map(|value| value["id"].as_str().map(str::to_string))
    };
    let mut kept = Vec::with_capacity(rows.len());
    for row in rows {
        match read(row) {
            Ok(value) => kept.push(value),
            Err(_) => log_unreadable(kind, owner, &id(row).unwrap_or_default()),
        }
    }
    kept
}

fn stored_task(row: &Value) -> AgentResult<Value> {
    let value = parse_column(row, "task_json")?;
    if !is_channel_task(&value) {
        return Err(failure("Invalid stored channel task."));
    }
    Ok(value)
}

fn stored_assignment(row: &Value) -> AgentResult<Value> {
    decode_assignment(&parse_column(row, "assignment_json")?).map_err(failure)
}

pub(super) fn stored_channel(row: &Value) -> AgentResult<Value> {
    decode_channel(&parse_column(row, "channel_json")?).map_err(failure)
}

fn texts(states: &[&str]) -> Vec<Value> {
    states.iter().map(|state| json!(state)).collect()
}

impl ChannelStore<'_> {
    pub(crate) fn db<T>(&self, work: impl FnOnce(&CodeBotDb) -> codebot_db::schema::Result<T>) -> AgentResult<T> {
        self.host.store()?.database().with(work)
    }

    /// One catalogue statement (`db:channels.q`), all rows.
    pub(super) fn all_rows(&self, op: &str, args: Vec<Value>) -> AgentResult<Vec<Value>> {
        self.all(op, args)
    }

    /// One catalogue statement (`db:channels.q`), all rows.
    fn all(&self, op: &str, args: Vec<Value>) -> AgentResult<Vec<Value>> {
        let rows = self.db(|db| codebot_db::channels::call(db, "q", &json!({ "op": op, "args": args })))?;
        Ok(rows.as_array().cloned().unwrap_or_default())
    }

    /// One catalogue statement (`db:channels.q`), the first row.
    pub(super) fn get_row(&self, op: &str, args: Vec<Value>) -> AgentResult<Option<Value>> {
        self.get(op, args)
    }

    /// One catalogue statement (`db:channels.q`), the first row.
    pub(super) fn get(&self, op: &str, args: Vec<Value>) -> AgentResult<Option<Value>> {
        let row = self.db(|db| codebot_db::channels::call(db, "q", &json!({ "op": op, "args": args })))?;
        Ok((!row.is_null()).then_some(row))
    }

    /// One write endpoint of `channel_writes` (`db:channels.<op>`).
    pub(super) fn write(&self, op: &str, input: Value) -> AgentResult<Value> {
        self.db(|db| codebot_db::channels::call(db, op, &input))
    }

    pub(super) fn now(&self) -> String {
        self.host.threads().clock.now_iso()
    }

    pub(super) fn uuid(&self) -> String {
        self.host.threads().clock.uuid()
    }

    /// `get(channelId)`: the channel, or `error.backend.channelNotFound`.
    pub fn channel(&self, channel_id: &str) -> AgentResult<Value> {
        let row = self.get("chGet", vec![json!(channel_id)])?.ok_or_else(|| AgentError::text("error.backend.channelNotFound"))?;
        stored_channel(&row)
    }

    /// `ids()`, in the order the channels were made. A channel whose record cannot be read is left out, so that a loop
    /// over the channels goes on: see [`ChannelStore::stored_ids`].
    pub fn ids(&self) -> AgentResult<Vec<String>> {
        let mut ids = self.stored_ids()?;
        ids.retain(|id| match self.channel(id) {
            Ok(_) => true,
            Err(_) => {
                log_unreadable("group chat", id, id);
                false
            }
        });
        Ok(ids)
    }

    /// Every channel that exists, also one whose record cannot be read.
    pub fn stored_ids(&self) -> AgentResult<Vec<String>> {
        self.all("chIds", vec![])?.iter().map(|row| required_string(row, "channel_id")).collect()
    }

    /// `archivedIds()`.
    pub fn archived_ids(&self) -> AgentResult<HashSet<String>> {
        self.all("chArchivedIds", vec![])?.iter().map(|row| required_string(row, "channel_id")).collect()
    }

    /// `create(channelId, draft)`: the new channel (not stored).
    pub fn create(&self, channel_id: &str, draft: &Value) -> Value {
        let mut channel = draft.clone();
        if let Some(object) = channel.as_object_mut() {
            object.insert("id".into(), json!(channel_id));
            object.insert("archived".into(), json!(false));
            object.insert("revision".into(), json!(0));
            object.insert("createdAt".into(), json!(self.now()));
        }
        channel
    }

    /// `exists(channelId)`.
    pub fn exists(&self, channel_id: &str) -> AgentResult<bool> {
        Ok(self.get("chExists", vec![json!(channel_id)])?.is_some())
    }

    pub fn made_by(&self, channel_id: &str, person_id: &str) -> AgentResult<bool> {
        let first = self.db(|db| db.first_command_of("channel", channel_id))?;
        Ok(first.is_some_and(|command| command.starts_with(&format!("channels:{person_id}:"))))
    }

    /// `messages(channelId, before, limit)`: the shown messages before `before`, oldest first, the newest `limit`.
    pub fn messages(&self, channel_id: &str, before: Option<i64>, limit: Option<i64>) -> AgentResult<Vec<Value>> {
        let args = vec![json!(channel_id), json!(before.unwrap_or(MAX_SAFE_INTEGER)), json!(limit.unwrap_or(-1))];
        self.shown_messages(channel_id, &self.all("chMessages", args)?)
    }

    fn shown_messages(&self, channel_id: &str, newest_first: &[Value]) -> AgentResult<Vec<Value>> {
        newest_first.iter().rev().filter_map(|row| shown_message(channel_id, row, "message_json").transpose()).collect()
    }

    /// Every shown message as it is stored, also one that cannot be read.
    pub fn stored_messages(&self, channel_id: &str) -> AgentResult<Vec<Value>> {
        self.all("chMessages", vec![json!(channel_id), json!(MAX_SAFE_INTEGER), json!(-1)])?
            .iter()
            .map(|row| parse_column(row, "message_json"))
            .collect()
    }

    /// [`ChannelStore::messages`] from `since` on: the messages of a person who joined later (0: all).
    pub fn messages_since(&self, channel_id: &str, before: Option<i64>, limit: Option<i64>, since: i64) -> AgentResult<Vec<Value>> {
        if since <= 0 {
            return self.messages(channel_id, before, limit);
        }
        let args = vec![json!(channel_id), json!(since), json!(before.unwrap_or(MAX_SAFE_INTEGER)), json!(limit.unwrap_or(-1))];
        self.shown_messages(channel_id, &self.all("chMessagesFrom", args)?)
    }

    /// `message(channelId, messageId)`: a shown message.
    pub fn message(&self, channel_id: &str, message_id: &str) -> AgentResult<Option<Value>> {
        let row = self.get("chMessage", vec![json!(channel_id), json!(message_id)])?;
        row.map_or(Ok(None), |row| shown_message(channel_id, &row, "message_json"))
    }

    /// `task(channelId, taskId)`.
    pub fn task(&self, channel_id: &str, task_id: &str) -> AgentResult<Option<Value>> {
        self.get("chTask", vec![json!(channel_id), json!(task_id)])?.as_ref().map(stored_task).transpose()
    }

    /// `tasks(channelId)`, in the order they were made.
    pub fn tasks(&self, channel_id: &str) -> AgentResult<Vec<Value>> {
        Ok(readable("group chat task", channel_id, &self.all("chTasks", vec![json!(channel_id)])?, stored_task))
    }

    /// `assignments(channelId)`.
    pub fn assignments(&self, channel_id: &str) -> AgentResult<Vec<Value>> {
        Ok(readable("group chat assignment", channel_id, &self.all("chAssignments", vec![json!(channel_id)])?, stored_assignment))
    }

    /// `agentAssignments(channelId, agentId)`.
    pub fn agent_assignments(&self, channel_id: &str, agent_id: &str) -> AgentResult<Vec<Value>> {
        let rows = self.all("chAgentAssignments", vec![json!(channel_id), json!(agent_id)])?;
        Ok(readable("group chat assignment of an agent", channel_id, &rows, stored_assignment))
    }

    /// `assignment(channelId, assignmentId)`.
    pub fn assignment(&self, channel_id: &str, assignment_id: &str) -> AgentResult<Option<Value>> {
        self.get("chAssignment", vec![json!(channel_id), json!(assignment_id)])?.as_ref().map(stored_assignment).transpose()
    }

    /// `assignmentsInStates(channelId, states)`.
    pub fn assignments_in_states(&self, channel_id: &str, states: &[&str]) -> AgentResult<Vec<Value>> {
        if states.is_empty() {
            return Ok(Vec::new());
        }
        let mut args = vec![json!(channel_id)];
        args.extend(texts(states));
        Ok(readable("open group chat assignment", channel_id, &self.all("chAssignmentsInStates", args)?, stored_assignment))
    }

    /// `hasAssignmentInState(states)`.
    pub fn has_assignment_in_state(&self, states: &[&str]) -> AgentResult<bool> {
        if states.is_empty() {
            return Ok(false);
        }
        Ok(self.get("chHasAssignmentInState", texts(states))?.is_some())
    }

    /// `hasAgentAssignmentInState(agentId, states)`.
    pub fn has_agent_assignment_in_state(&self, agent_id: &str, states: &[&str]) -> AgentResult<bool> {
        if states.is_empty() {
            return Ok(false);
        }
        let mut args = vec![json!(agent_id)];
        args.extend(texts(states));
        Ok(self.get("chHasAgentAssignmentInState", args)?.is_some())
    }

    /// `agentWork(agentId, states)`: `(assignment, channel)` of the agent in channels that are not archived, ranked by
    /// the order of `states`.
    pub fn agent_work(&self, agent_id: &str, states: &[&str]) -> AgentResult<Vec<(Value, Value)>> {
        if states.is_empty() {
            return Ok(Vec::new());
        }
        let mut args = vec![json!(agent_id)];
        args.extend(texts(states));
        args.extend(texts(states));
        let work = |row: &Value| Ok((stored_assignment(row)?, stored_channel(row)?));
        Ok(readable("group chat work of an agent", agent_id, &self.all("chAgentWork", args)?, work))
    }

    /// `assignmentForDelivery(deliveryId)`.
    pub fn assignment_for_delivery(&self, delivery_id: &str) -> AgentResult<Option<Value>> {
        self.get("chAssignmentForDelivery", vec![json!(delivery_id)])?.as_ref().map(stored_assignment).transpose()
    }

    /// `page(channelId, before, limit = 100)`: with the older extent when there are older messages.
    pub fn page(&self, channel_id: &str, before: Option<i64>, limit: i64) -> AgentResult<Value> {
        self.page_since(channel_id, before, limit, 0)
    }

    /// [`ChannelStore::page`] for a person who reads from `since` on: the messages, the tasks of those messages, the
    /// cursor and the older extent stop at `since`.
    pub fn page_since(&self, channel_id: &str, before: Option<i64>, limit: i64, since: i64) -> AgentResult<Value> {
        let mut page = self.page_without_extent_since(channel_id, before, limit, since)?;
        if let Some(cursor) = page["olderCursor"].as_i64() {
            let extent = self.older_extent_since(channel_id, cursor, since)?;
            if let (Some(page), Some(extent)) = (page.as_object_mut(), extent.as_object()) {
                for (key, value) in extent {
                    page.insert(key.clone(), value.clone());
                }
            }
        }
        Ok(page)
    }

    /// `pageWithoutExtent(channelId, before, limit = 100)`.
    pub fn page_without_extent(&self, channel_id: &str, before: Option<i64>, limit: i64) -> AgentResult<Value> {
        self.page_without_extent_since(channel_id, before, limit, 0)
    }

    fn page_without_extent_since(&self, channel_id: &str, before: Option<i64>, limit: i64, since: i64) -> AgentResult<Value> {
        let mut messages = self.messages_since(channel_id, before, Some(limit + 1), since)?;
        let has_older = usize::try_from(limit).is_ok_and(|limit| messages.len() > limit);
        if has_older {
            messages.remove(0);
        }
        let older_cursor = if has_older { messages.first().map_or(Value::Null, |message| message["sequence"].clone()) } else { Value::Null };
        let tasks = if since > 0 { self.tasks_since(channel_id, since)? } else { self.tasks(channel_id)? };
        Ok(json!({
            "channel": self.channel(channel_id)?,
            "tasks": tasks,
            "messages": messages,
            "olderCursor": older_cursor,
            "throughSequence": self.latest_sequence(channel_id)?,
        }))
    }

    fn latest_sequence(&self, channel_id: &str) -> AgentResult<i64> {
        Ok(self.messages(channel_id, None, Some(1))?.first().and_then(|message| message["sequence"].as_i64()).unwrap_or(0))
    }

    /// The tasks whose request message a person who reads from `since` on may read. A task carries the text of its
    /// request (`instruction`), so a task of an earlier message is not theirs.
    pub fn tasks_since(&self, channel_id: &str, since: i64) -> AgentResult<Vec<Value>> {
        let mut kept = Vec::new();
        for task in self.tasks(channel_id)? {
            let request = task["requestMessageId"].as_str().unwrap_or_default();
            let readable = match self.message(channel_id, request)? {
                Some(message) => message["sequence"].as_i64().unwrap_or(0) >= since,
                None => false,
            };
            if readable {
                kept.push(task);
            }
        }
        Ok(kept)
    }

    /// `storedSequence(channelId)`: the highest sequence, deleted messages too.
    pub fn stored_sequence(&self, channel_id: &str) -> AgentResult<i64> {
        let row = self.get("chStoredSequence", vec![json!(channel_id)])?;
        Ok(row.and_then(|row| row["sequence"].as_i64()).unwrap_or(0))
    }

    /// `withSeenDependencies(channelId, tasks)`: a waiting task names the dependencies its assignment already read.
    pub fn with_seen_dependencies(&self, channel_id: &str, tasks: Vec<Value>) -> AgentResult<Vec<Value>> {
        if !tasks.iter().any(|task| task["state"] == "waiting") {
            return Ok(tasks);
        }
        let mut started: HashMap<String, usize> = HashMap::new();
        let mut read_at: HashMap<String, HashMap<String, usize>> = HashMap::new();
        for (order, assignment) in self.assignments(channel_id)?.iter().enumerate() {
            let task_id = assignment["taskId"].as_str().unwrap_or_default().to_string();
            started.insert(task_id.clone(), order);
            let read = read_at.entry(task_id).or_default();
            for id in assignment["awaitedTaskIds"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                read.insert(id.to_string(), order);
            }
        }
        Ok(tasks
            .into_iter()
            .map(|task| {
                if task["state"] != "waiting" {
                    return task;
                }
                let task_id = task["id"].as_str().unwrap_or_default();
                let seen: Vec<Value> = task["dependencies"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|id| {
                        let id = id.as_str().unwrap_or_default();
                        read_at
                            .get(task_id)
                            .and_then(|read| read.get(id))
                            .is_some_and(|at| started.get(id).map_or(-1, |order| *order as i64) < *at as i64)
                    })
                    .cloned()
                    .collect();
                if seen.is_empty() {
                    return task;
                }
                let mut task = task;
                task["seenDependencies"] = Value::Array(seen);
                task
            })
            .collect())
    }

    /// `olderExtent(channelId, before)`: `{ olderCount, oldestAt? }`.
    pub fn older_extent(&self, channel_id: &str, before: i64) -> AgentResult<Value> {
        self.older_extent_since(channel_id, before, 0)
    }

    /// [`ChannelStore::older_extent`] from `since` on.
    pub fn older_extent_since(&self, channel_id: &str, before: i64, since: i64) -> AgentResult<Value> {
        let row = if since > 0 {
            self.get("chOlderExtentFrom", vec![json!(channel_id), json!(since), json!(channel_id), json!(since), json!(before)])?
        } else {
            self.get("chOlderExtent", vec![json!(channel_id), json!(channel_id), json!(before)])?
        };
        let older_count = match &row {
            Some(row) => required_number(row, "older_count")?,
            None => 0,
        };
        let mut extent = json!({ "olderCount": older_count });
        if let Some(oldest) = row.as_ref().and_then(|row| row["oldest_at"].as_str()).filter(|at| !at.is_empty()) {
            extent["oldestAt"] = json!(oldest);
        }
        Ok(extent)
    }

    /// `context(channelId, agentId)`: the agent's thread of the channel, made the first time.
    pub fn context(&self, channel_id: &str, agent_id: &str) -> AgentResult<ChannelContext> {
        if let Some(row) = self.get("chContext", vec![json!(channel_id), json!(agent_id)])? {
            return Ok(ChannelContext {
                thread_id: required_string(&row, "thread_id")?,
                session_id: row["session_id"].as_str().map(str::to_string),
                through_sequence: required_number(&row, "through_sequence")?,
                summary_version: required_number(&row, "summary_version")?,
            });
        }
        let thread_id = format!("codebot-thread-{}", self.uuid());
        let made = self.write(
            "createContext",
            json!({
                "commandId": format!("channel-context:{channel_id}:{agent_id}"),
                "channelId": channel_id,
                "agentId": agent_id,
                "threadId": thread_id,
                "now": self.now(),
            }),
        )?;
        Ok(ChannelContext {
            thread_id: made["threadId"].as_str().unwrap_or(&thread_id).to_string(),
            session_id: made["sessionId"].as_str().map(str::to_string),
            through_sequence: made["throughSequence"].as_i64().unwrap_or(0),
            summary_version: made["summaryVersion"].as_i64().unwrap_or(0),
        })
    }

    /// `executionThreads()`.
    pub fn execution_threads(&self) -> AgentResult<Vec<ExecutionThread>> {
        self.all("chExecutionThreads", vec![])?
            .iter()
            .map(|row| {
                Ok(ExecutionThread {
                    agent_id: required_string(row, "agent_id")?,
                    thread_id: required_string(row, "thread_id")?,
                    channel_id: required_string(row, "channel_id")?,
                })
            })
            .collect()
    }

    /// `contextThreads(channelId)`, by agent id.
    pub fn context_threads(&self, channel_id: &str) -> AgentResult<Vec<String>> {
        self.all("chContextThreads", vec![json!(channel_id)])?.iter().map(|row| required_string(row, "thread_id")).collect()
    }

    /// `contexts(channelId)`: `(agentId, threadId)` by agent id.
    pub fn contexts(&self, channel_id: &str) -> AgentResult<Vec<(String, String)>> {
        self.all("chContexts", vec![json!(channel_id)])?
            .iter()
            .map(|row| Ok((required_string(row, "agent_id")?, required_string(row, "thread_id")?)))
            .collect()
    }

    /// `contextResetSequence(channelId)`: the sequence of the newest shown context-reset marker, or 0.
    pub fn context_reset_sequence(&self, channel_id: &str) -> AgentResult<i64> {
        let row = self.get("chContextResetSequence", vec![json!(channel_id), json!(CONTEXT_RESET_ITEM_TYPE)])?;
        let reset = row.and_then(|row| row["sequence"].as_i64()).unwrap_or(0);
        Ok(reset.max(super::people::agent_floor(&self.channel(channel_id)?)))
    }

    pub fn clear_context_thread(&self, agent_id: &str, thread_id: &str) -> AgentResult<()> {
        self.write(
            "clearAgentContexts",
            json!({
                "commandId": format!("channel-context-cleared:{thread_id}:{}", self.uuid()),
                "agentId": agent_id,
                "threadIds": [thread_id],
                "now": self.now(),
            }),
        )?;
        Ok(())
    }

    /// `contextThreadsForAgent(agentId)`, by channel id.
    pub fn context_threads_for_agent(&self, agent_id: &str) -> AgentResult<Vec<String>> {
        self.all("chContextThreadsForAgent", vec![json!(agent_id)])?.iter().map(|row| required_string(row, "thread_id")).collect()
    }

    /// `clearAgentContexts(agentId)`: new, empty threads (same ids) for the agent in every channel.
    pub fn clear_agent_contexts(&self, agent_id: &str) -> AgentResult<()> {
        let thread_ids = self.context_threads_for_agent(agent_id)?;
        if thread_ids.is_empty() {
            return Ok(());
        }
        self.write(
            "clearAgentContexts",
            json!({
                "commandId": format!("channel-agent-contexts-cleared:{agent_id}:{}", self.uuid()),
                "agentId": agent_id,
                "threadIds": thread_ids,
                "now": self.now(),
            }),
        )?;
        Ok(())
    }

    /// `allContextThreads()`.
    pub fn all_context_threads(&self) -> AgentResult<Vec<String>> {
        self.all("chAllContextThreads", vec![])?.iter().map(|row| required_string(row, "thread_id")).collect()
    }

    /// `delete(channelId, operationId)`: the channel with its threads, memories and routines (`db:routines.deleteChannel`).
    pub fn delete(&self, channel_id: &str, operation_id: Option<&str>) -> AgentResult<()> {
        if !self.exists(channel_id)? {
            return Err(AgentError::text("error.backend.channelNotFound"));
        }
        let operation_id = operation_id.map_or_else(|| self.uuid(), str::to_string);
        let input = json!({ "channelId": channel_id, "operationId": operation_id, "now": self.now() });
        self.db(|db| codebot_db::routines::call(db, "deleteChannel", &input))?;
        Ok(())
    }

    /// `channelForThread(threadId)`.
    pub fn channel_for_thread(&self, thread_id: &str) -> AgentResult<Option<String>> {
        self.get("chChannelForThread", vec![json!(thread_id)])?.as_ref().map(|row| required_string(row, "channel_id")).transpose()
    }

    /// `acceptContext(channelId, agentId, sessionId, throughSequence, summaryVersion)`: a no-op when nothing changes.
    pub fn accept_context(
        &self,
        channel_id: &str,
        agent_id: &str,
        session_id: &str,
        through_sequence: i64,
        summary_version: i64,
    ) -> AgentResult<()> {
        let current = self.get("chContextAccepted", vec![json!(channel_id), json!(agent_id)])?;
        if current.as_ref().is_some_and(|row| {
            row["session_id"].as_str() == Some(session_id)
                && row["through_sequence"].as_i64() == Some(through_sequence)
                && row["summary_version"].as_i64() == Some(summary_version)
        }) {
            return Ok(());
        }
        self.write(
            "acceptContext",
            json!({
                "commandId": format!("channel-context-accepted:{}", self.uuid()),
                "channelId": channel_id,
                "agentId": agent_id,
                "sessionId": session_id,
                "throughSequence": through_sequence,
                "summaryVersion": summary_version,
                "now": self.now(),
            }),
        )?;
        Ok(())
    }

    /// `resetContextsForSession(sessionId)`.
    pub fn reset_contexts_for_session(&self, session_id: &str) -> AgentResult<()> {
        for row in self.all("chResetSessionRows", vec![json!(session_id)])? {
            self.accept_context(&required_string(&row, "channel_id")?, &required_string(&row, "agent_id")?, session_id, 0, 0)?;
        }
        Ok(())
    }

    /// `summary(channelId)`.
    pub fn summary(&self, channel_id: &str) -> AgentResult<ChannelSummaryText> {
        Ok(match self.get("chSummary", vec![json!(channel_id)])? {
            Some(row) => ChannelSummaryText {
                version: required_number(&row, "version")?,
                through_sequence: required_number(&row, "through_sequence")?,
                text: required_string(&row, "text")?,
            },
            None => ChannelSummaryText { version: 0, through_sequence: 0, text: String::new() },
        })
    }

    /// `saveSummary(channelId, summary)`.
    pub fn save_summary(&self, channel_id: &str, summary: &ChannelSummaryText) -> AgentResult<()> {
        self.write(
            "saveSummary",
            json!({
                "commandId": format!("channel-summary:{channel_id}:{}", summary.version),
                "channelId": channel_id,
                "summary": { "version": summary.version, "throughSequence": summary.through_sequence, "text": summary.text },
                "now": self.now(),
            }),
        )?;
        Ok(())
    }

    /// A chat of people that names the person at this app by an id of before the owner had a member id (`local` of a
    /// signed-out app, `local-user:<accountId>`) names the owner of the server now: a phone or a second computer of the
    /// owner reads the chat as the owner's member id. The `since` of the person stays, and so do their read places.
    /// `None` when the channel has no such person or the server has no owner.
    pub fn adopt_owner_alias(&self, channel: &Value) -> AgentResult<Option<Value>> {
        let Some(owner) = self.host.owner_member_id() else { return Ok(None) };
        let list = super::people::people(channel);
        let alias = |person: &Value| person["memberId"].as_str().is_some_and(|id| id == "local" || id.starts_with("local-user:"));
        if !list.iter().any(alias) {
            return Ok(None);
        }
        let mut next: Vec<Value> = Vec::new();
        let mut aliases: Vec<String> = Vec::new();
        for person in list {
            let mut person = person.clone();
            if alias(&person) {
                aliases.extend(person["memberId"].as_str().map(str::to_string));
                person["memberId"] = json!(owner);
            }
            match next.iter_mut().find(|kept| kept["memberId"] == person["memberId"]) {
                Some(kept) => {
                    // The same person twice: the earlier start wins.
                    if super::people::since_of(&person) < super::people::since_of(kept) {
                        kept["since"] = person["since"].clone();
                    }
                }
                None => next.push(person),
            }
        }
        let mut updated = channel.clone();
        updated["people"] = Value::Array(next);
        let id = channel["id"].as_str().unwrap_or_default().to_string();
        let result = self.update(&updated, super::writes::ChannelChange::default(), Some(&format!("adopt-owner:{id}:{}", self.uuid())))?;
        for source in aliases {
            self.adopt_reads(&source, &owner)?;
        }
        Ok(Some(result))
    }

    /// `adoptReads(sourceMemberId, targetMemberId)`: the read places of one member for another that has none.
    pub fn adopt_reads(&self, source_member_id: &str, target_member_id: &str) -> AgentResult<()> {
        if source_member_id == target_member_id {
            return Ok(());
        }
        for row in self.all("chReadsOfMember", vec![json!(source_member_id)])? {
            let channel_id = required_string(&row, "channel_id")?;
            if self.get("chReadCursor", vec![json!(channel_id), json!(target_member_id)])?.is_some() {
                continue;
            }
            let through = required_number(&row, "through_sequence")?;
            self.mark_read(&channel_id, target_member_id, through, &format!("adopt:{source_member_id}:{channel_id}"))?;
        }
        Ok(())
    }

    /// `markRead(channelId, memberId, requestedSequence, operationId)`: the channel after the read.
    pub fn mark_read(&self, channel_id: &str, member_id: &str, requested_sequence: i64, operation_id: &str) -> AgentResult<Value> {
        let through = requested_sequence.min(self.stored_sequence(channel_id)?);
        let channel = self.write(
            "markRead",
            json!({
                "commandId": format!("channel-read:{member_id}:{operation_id}"),
                "channelId": channel_id,
                "memberId": member_id,
                "throughSequence": through,
                "now": self.now(),
            }),
        )?;
        decode_channel(&channel).map_err(failure)
    }
}

/// `activeAssignment(assignment)`.
pub fn active_assignment(assignment: &Value) -> bool {
    assignment["state"].as_str().is_some_and(|state| ACTIVE_ASSIGNMENT_STATES.contains(&state))
}

