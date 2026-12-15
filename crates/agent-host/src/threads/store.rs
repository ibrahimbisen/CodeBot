//! `AgentThreadStore` (`src/backend/agent-threads/agent-thread-store.ts`): the task threads of the agents, over the SQL
//! of `codebot_db::agent_threads` (table `projection_agent_threads`). TypeScript keeps the ids and the clock; so does
//! this file ([`crate::threads::Clock`]).
//!
//! Every function runs on the agent thread (the TS store is synchronous: better-sqlite3). A database error is the
//! error that `CodeBotDatabase` throws ([`crate::store::db_failure`]).
use crate::error::AgentResult;
use crate::host::AgentHost;
use crate::threads::Clock;
use codebot_db::agent_threads::AgentThreadStore;
use serde_json::{Value, json};

/// `INPUT_LIMITS.agentTasks`.
pub const AGENT_TASKS_LIMIT: usize = 50;

/// `AgentThreadBranch`.
#[derive(Debug, Clone, PartialEq)]
pub struct ThreadBranch {
    pub source_thread_id: String,
    pub source_message_id: String,
    pub through_message_id: String,
}

/// `AgentThreadRecord`.
#[derive(Debug, Clone, PartialEq)]
pub struct ThreadRecord {
    pub task_id: String,
    pub agent_id: String,
    pub thread_id: String,
    /// `user` or `agent`.
    pub origin: String,
    pub title: String,
    /// `auto`, `agent` or `user`.
    pub title_source: String,
    /// `completed`, `failed` or `interrupted`.
    pub outcome: Option<String>,
    pub error: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub closed_at: Option<String>,
    pub branch: Option<ThreadBranch>,
    pub routine_id: Option<String>,
}

fn text(value: &Value, key: &str) -> String {
    value.get(key).and_then(Value::as_str).unwrap_or_default().to_string()
}

fn optional(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_string)
}

impl ThreadRecord {
    /// The record of the database's JSON (the TS `AgentThreadRecord`, checked by `decodeThread`).
    pub fn from_json(value: &Value) -> Self {
        let branch = value.get("branch").filter(|branch| branch.is_object()).map(|branch| ThreadBranch {
            source_thread_id: text(branch, "sourceThreadId"),
            source_message_id: text(branch, "sourceMessageId"),
            through_message_id: text(branch, "throughMessageId"),
        });
        Self {
            task_id: text(value, "taskId"),
            agent_id: text(value, "agentId"),
            thread_id: text(value, "threadId"),
            origin: text(value, "origin"),
            title: text(value, "title"),
            title_source: text(value, "titleSource"),
            outcome: optional(value, "outcome"),
            error: optional(value, "error"),
            created_at: text(value, "createdAt"),
            updated_at: text(value, "updatedAt"),
            closed_at: optional(value, "closedAt"),
            branch,
            routine_id: optional(value, "routineId"),
        }
    }

    /// The TS record as JSON, keys in the TS order.
    pub fn to_json(&self) -> Value {
        json!({
            "taskId": self.task_id,
            "agentId": self.agent_id,
            "threadId": self.thread_id,
            "origin": self.origin,
            "title": self.title,
            "titleSource": self.title_source,
            "outcome": self.outcome,
            "error": self.error,
            "createdAt": self.created_at,
            "updatedAt": self.updated_at,
            "closedAt": self.closed_at,
            "branch": self.branch.as_ref().map(|branch| json!({
                "sourceThreadId": branch.source_thread_id,
                "sourceMessageId": branch.source_message_id,
                "throughMessageId": branch.through_message_id,
            })),
            "routineId": self.routine_id,
        })
    }

    pub fn is_open(&self) -> bool {
        self.closed_at.is_none()
    }
}

/// `ThreadListPosition`.
#[derive(Debug, Clone, PartialEq)]
pub struct ThreadListPosition {
    pub updated_at: String,
    pub thread_id: String,
}

/// `AgentThreadInput`.
pub struct NewThread<'a> {
    pub agent_id: &'a str,
    pub origin: &'a str,
    pub title: &'a str,
    pub title_source: &'a str,
    pub routine_id: Option<&'a str>,
}

/// `AgentThreadBranchInput`.
pub struct NewBranch<'a> {
    pub agent_id: &'a str,
    pub request_id: &'a str,
    pub thread_id: &'a str,
    pub title: &'a str,
    pub source_thread_id: &'a str,
    pub source_message_id: &'a str,
    pub messages: &'a [Value],
}

/// The task thread store of a host.
pub struct ThreadStore<'h> {
    host: &'h AgentHost,
    clock: &'h Clock,
}

fn records(values: Vec<Value>) -> Vec<ThreadRecord> {
    values.iter().map(ThreadRecord::from_json).collect()
}

impl<'h> ThreadStore<'h> {
    pub fn new(host: &'h AgentHost, clock: &'h Clock) -> Self {
        Self { host, clock }
    }

    fn with<T>(&self, work: impl FnOnce(AgentThreadStore<'_>) -> codebot_db::schema::Result<T>) -> AgentResult<T> {
        let store = self.host.store()?;
        store.database().with(|db| work(AgentThreadStore::new(db)))
    }

    pub fn task(&self, task_id: &str) -> AgentResult<Option<ThreadRecord>> {
        Ok(self.with(|store| store.task(task_id))?.as_ref().map(ThreadRecord::from_json))
    }

    pub fn thread_for_routine(&self, agent_id: &str, routine_id: &str) -> AgentResult<Option<ThreadRecord>> {
        Ok(self.with(|store| store.thread_for_routine(agent_id, routine_id))?.as_ref().map(ThreadRecord::from_json))
    }

    pub fn task_for_thread(&self, thread_id: &str) -> AgentResult<Option<ThreadRecord>> {
        Ok(self.with(|store| store.task_for_thread(thread_id))?.as_ref().map(ThreadRecord::from_json))
    }

    /// `list(agentId)`: the open threads first, newest first, at most `INPUT_LIMITS.agentTasks`.
    pub fn list(&self, agent_id: &str) -> AgentResult<Vec<ThreadRecord>> {
        Ok(records(self.with(|store| store.list(agent_id, AGENT_TASKS_LIMIT as i64))?))
    }

    pub fn archived_page(
        &self,
        agent_id: &str,
        last: Option<&ThreadListPosition>,
        limit: usize,
    ) -> AgentResult<Vec<ThreadRecord>> {
        let last = last.map(|last| (last.updated_at.as_str(), last.thread_id.as_str()));
        Ok(records(self.with(|store| store.archived_page(agent_id, last, limit as i64))?))
    }

    pub fn recent(
        &self,
        agent_id: &str,
        after: Option<&str>,
        limit: usize,
        last: Option<&ThreadListPosition>,
    ) -> AgentResult<Vec<ThreadRecord>> {
        let last = last.map(|last| (last.updated_at.as_str(), last.thread_id.as_str()));
        Ok(records(self.with(|store| store.recent(agent_id, after, limit as i64, last))?))
    }

    /// `[{ id: agentId, threadId }]` of every thread.
    pub fn execution_threads(&self) -> AgentResult<Vec<Value>> {
        self.with(|store| store.execution_threads())
    }

    /// `[{ id: agentId, threadId }]` of the open threads, newest first.
    pub fn open_execution_threads(&self) -> AgentResult<Vec<Value>> {
        self.with(|store| store.open_execution_threads())
    }

    pub fn open_task_ids(&self, agent_id: &str) -> AgentResult<Vec<String>> {
        self.with(|store| store.open_task_ids(agent_id))
    }

    pub fn task_ids_for_agent(&self, agent_id: &str) -> AgentResult<Vec<String>> {
        self.with(|store| store.task_ids_for_agent(agent_id))
    }

    pub fn thread_ids_for_agent(&self, agent_id: &str) -> AgentResult<Vec<String>> {
        self.with(|store| store.thread_ids_for_agent(agent_id))
    }

    pub fn titles(&self, agent_id: &str) -> AgentResult<Vec<String>> {
        self.with(|store| store.titles(agent_id))
    }

    pub fn branch_for(&self, agent_id: &str, request_id: &str) -> AgentResult<Option<ThreadRecord>> {
        Ok(self.with(|store| store.branch_for(agent_id, request_id))?.as_ref().map(ThreadRecord::from_json))
    }

    /// The messages of a branch, through `messageId` (an answer of the agent that has ended), or None.
    pub fn branch_source(&self, thread_id: &str, message_id: &str) -> AgentResult<Option<Vec<Value>>> {
        self.with(|store| store.branch_source(thread_id, message_id))
    }

    pub fn branch(&self, input: &NewBranch<'_>) -> AgentResult<ThreadRecord> {
        self.host.store()?.database().with(|db| self.branch_in(db, input))
    }

    /// [`Self::branch`] on a database that the caller already holds (the transaction that stores the copied files of
    /// the branch: `mailbox.persistGeneratedAttachmentsWith`).
    pub fn branch_in(&self, db: &codebot_db::store::CodeBotDb, input: &NewBranch<'_>) -> codebot_db::schema::Result<ThreadRecord> {
        let now = self.clock.now_iso();
        let value = json!({
            "agentId": input.agent_id,
            "requestId": input.request_id,
            "threadId": input.thread_id,
            "title": input.title,
            "sourceThreadId": input.source_thread_id,
            "sourceMessageId": input.source_message_id,
            "messages": input.messages,
        });
        Ok(ThreadRecord::from_json(&AgentThreadStore::new(db).branch(&value, &now)?))
    }

    /// `create(input)`: a new thread `codebot-thread-<uuid>`.
    pub fn create(&self, input: &NewThread<'_>) -> AgentResult<ThreadRecord> {
        let thread_id = format!("codebot-thread-{}", self.clock.uuid());
        let now = self.clock.now_iso();
        let value = json!({
            "agentId": input.agent_id,
            "origin": input.origin,
            "title": input.title,
            "titleSource": input.title_source,
            "routineId": input.routine_id,
        });
        Ok(ThreadRecord::from_json(&self.with(|store| store.create(&value, &thread_id, &now))?))
    }

    /// `rename(threadId, title)`: the user's title.
    pub fn rename(&self, thread_id: &str, title: &str) -> AgentResult<()> {
        let command_id = format!("agent-thread-renamed:{thread_id}:{}", self.clock.uuid());
        let now = self.clock.now_iso();
        self.with(|store| store.rename(thread_id, title, &command_id, true, &now))
    }

    /// `retitle(threadId, title)`: an automatic title, only while the user has not named the thread.
    pub fn retitle(&self, thread_id: &str, title: &str) -> AgentResult<()> {
        let command_id = format!("agent-thread-retitled:{thread_id}:{}", self.clock.uuid());
        let now = self.clock.now_iso();
        self.with(|store| store.rename(thread_id, title, &command_id, false, &now))
    }

    pub fn set_outcome(&self, task_id: &str, outcome: &str) -> AgentResult<()> {
        let now = self.clock.now_iso();
        self.with(|store| store.set_outcome(task_id, outcome, &now))
    }

    pub fn set_error(&self, task_id: &str, error: Option<&str>) -> AgentResult<()> {
        self.with(|store| store.set_error(task_id, error))
    }

    pub fn touch(&self, task_id: &str) -> AgentResult<()> {
        let now = self.clock.now_iso();
        self.with(|store| store.touch(task_id, &now))
    }

    pub fn close(&self, task_id: &str) -> AgentResult<()> {
        let now = self.clock.now_iso();
        self.with(|store| store.close(task_id, &now))
    }

    pub fn park(&self, task_id: &str) -> AgentResult<()> {
        let now = self.clock.now_iso();
        self.with(|store| store.park(task_id, &now))
    }

    pub fn reopen(&self, task_id: &str) -> AgentResult<()> {
        let now = self.clock.now_iso();
        self.with(|store| store.reopen(task_id, &now))
    }

    /// `delete(taskId)`: nothing for an unknown task (the TS reads it first; the uuid is made only for a known one).
    pub fn delete(&self, task_id: &str) -> AgentResult<()> {
        let Some(thread) = self.task(task_id)? else {
            return Ok(());
        };
        let command_id = format!("agent-thread-deleted:{}:{}", thread.thread_id, self.clock.uuid());
        let now = self.clock.now_iso();
        self.with(|store| store.delete(task_id, &command_id, &now))
    }

    pub fn delete_for_agent(&self, agent_id: &str) -> AgentResult<()> {
        let command_id = format!("agent-threads-deleted:{agent_id}:{}", self.clock.uuid());
        let now = self.clock.now_iso();
        self.with(|store| store.delete_for_agent(agent_id, &command_id, &now))
    }
}
