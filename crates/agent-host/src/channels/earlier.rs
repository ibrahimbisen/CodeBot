use super::people::{is_people_chat, people, person_ids, since_of};
use super::store::{ChannelStore, store};
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::Arc;

const MEMORY_MARK: &str = "channel-memory-floor";

#[derive(Default)]
pub struct Earlier {
    since: i64,
    hidden: HashSet<String>,
}

fn s<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

fn request_ids(task: &Value) -> impl Iterator<Item = &str> {
    task["sourceMessageIds"].as_array().into_iter().flatten().filter_map(Value::as_str).chain(task["requestMessageId"].as_str())
}

fn written_by_person(entry: &Value) -> bool {
    entry["author"]["kind"] == "member" && !s(&entry["author"], "id").starts_with("agent:")
}

impl Earlier {
    pub fn has(&self, id: &str) -> bool {
        self.hidden.contains(id)
    }

    pub fn shows(&self, entry: &Value) -> bool {
        entry["sequence"].as_i64().unwrap_or(0) >= self.since && (written_by_person(entry) || !(self.has(s(entry, "id")) || self.has(s(entry, "taskId"))))
    }

    pub(super) fn ids(&self) -> Value {
        json!(json!(self.hidden).to_string())
    }
}

impl ChannelStore<'_> {
    pub fn earlier(&self, channel_id: &str, since: i64) -> AgentResult<Earlier> {
        if since <= 0 {
            return Ok(Earlier::default());
        }
        let tasks = self.tasks(channel_id)?;
        let asked: HashSet<&str> = tasks.iter().flat_map(request_ids).collect();
        let old: HashSet<String> = self
            .all_rows("chMessagesBefore", vec![json!(channel_id), json!(since), json!(json!(asked).to_string())])?
            .iter()
            .map(|row| s(row, "message_id").to_string())
            .collect();
        let roots: HashSet<&str> = tasks.iter().filter(|task| request_ids(task).any(|id| old.contains(id))).map(|task| s(task, "rootTaskId")).collect();
        let mut hidden: HashSet<String> = tasks.iter().filter(|task| roots.contains(s(task, "rootTaskId"))).map(|task| s(task, "id").to_string()).collect();
        for row in self.all_rows("chAgentReplies", vec![json!(channel_id), json!(since)])? {
            if row["reply_sequence"].as_i64().unwrap_or(0) < since || hidden.contains(s(&row, "reply_id")) {
                hidden.insert(s(&row, "message_id").to_string());
            }
        }
        Ok(Earlier { since, hidden })
    }

    pub fn above(&self, channel_id: &str, floor: i64) -> AgentResult<Earlier> {
        self.earlier(channel_id, if floor > 0 { floor + 1 } else { 0 })
    }

    pub(super) fn keep_memories_above(&self, channel_id: &str, floor: i64, memories: &mut Vec<Value>) -> AgentResult<()> {
        if floor <= 0 || memories.iter().all(|memory| memory["origin"] == "manual") {
            return Ok(());
        }
        let earlier = self.above(channel_id, floor)?;
        let assignments = self.assignments(channel_id)?;
        let shown: HashSet<&str> = assignments.iter().filter(|item| !earlier.has(s(item, "taskId"))).filter_map(|item| item["turnId"].as_str()).collect();
        memories.retain(|memory| memory["origin"] == "manual" || shown.contains(s(memory, "sourceTurnId")));
        Ok(())
    }

    fn floor_where(&self, channel: &Value, visible: impl Fn(&Earlier) -> bool) -> AgentResult<i64> {
        let mut starts: Vec<i64> = people(channel).iter().map(since_of).filter(|since| *since > 0).collect();
        starts.sort_unstable_by(|left, right| right.cmp(left));
        starts.dedup();
        for since in starts {
            if visible(&self.earlier(s(channel, "id"), since)?) {
                return Ok(since - 1);
            }
        }
        Ok(0)
    }

    pub fn task_floor(&self, channel: &Value, task_id: &str) -> AgentResult<i64> {
        self.floor_where(channel, |earlier| !earlier.has(task_id))
    }

    pub fn entry_floor(&self, channel: &Value, entry: &Value) -> AgentResult<i64> {
        self.floor_where(channel, |earlier| earlier.shows(entry))
    }

    pub fn entry_readers(&self, channel: &Value, message_id: &str) -> AgentResult<Vec<String>> {
        let Some(entry) = self.message(s(channel, "id"), message_id)? else { return Ok(Vec::new()) };
        let mut readers = Vec::new();
        for person in people(channel) {
            if self.earlier(s(channel, "id"), since_of(person))?.shows(&entry) {
                readers.push(s(person, "memberId").to_string());
            }
        }
        Ok(readers)
    }

    fn memory_floor(&self, thread_id: &str) -> AgentResult<i64> {
        let row = self.get_row("chThreadMemory", vec![json!(thread_id)])?;
        Ok(row.filter(|row| row["session_id"] == MEMORY_MARK).and_then(|row| row["through_sequence"].as_i64()).unwrap_or(0))
    }

    pub(super) fn set_memory_floor(&self, channel_id: &str, agent_id: &str, floor: i64) -> AgentResult<()> {
        self.accept_context(channel_id, agent_id, MEMORY_MARK, floor, 0)
    }

    pub fn thread_readers(&self, channel: &Value, thread_id: &str) -> AgentResult<Vec<String>> {
        if people(channel).iter().all(|person| since_of(person) <= 1) {
            return Ok(person_ids(channel));
        }
        let floor = self.memory_floor(thread_id)?;
        Ok(people(channel).iter().filter(|person| since_of(person) - 1 <= floor).map(|person| s(person, "memberId").to_string()).collect())
    }
}

pub(super) async fn forget(host: &Arc<AgentHost>, channel_id: &str, agent_id: &str, thread_id: &str, floor: i64) -> AgentResult<()> {
    let channels = store(host);
    crate::lifecycle::removal::forget_execution_thread(host, thread_id).await?;
    channels.clear_context_thread(agent_id, thread_id)?;
    host.conversation().with(host, |runtime| runtime.reuse_execution_thread(thread_id)).map_err(AgentError::new)?;
    channels.set_memory_floor(channel_id, agent_id, floor)
}

pub(super) async fn prepare_memory(host: &Arc<AgentHost>, channel: &Value, task: &Value, agent_id: &str) -> AgentResult<bool> {
    if !is_people_chat(channel) {
        return Ok(true);
    }
    let channels = store(host);
    let channel_id = s(channel, "id");
    let floor = channels.task_floor(channel, s(task, "id"))?;
    let thread_id = channels.context(channel_id, agent_id)?.thread_id;
    let memory = channels.memory_floor(&thread_id)?;
    if memory >= floor {
        if memory > floor {
            channels.set_memory_floor(channel_id, agent_id, floor)?;
        }
        return Ok(true);
    }
    if super::history::channel_session_busy(host, agent_id, &thread_id)? {
        return Ok(false);
    }
    forget(host, channel_id, agent_id, &thread_id, floor).await?;
    Ok(true)
}

pub(super) fn require_visible_task(host: &AgentHost, channel: &Value, actor_id: &str, task_id: &str) -> AgentResult<()> {
    let since = super::people::require_reader(channel, actor_id)?;
    if store(host).earlier(s(channel, "id"), since)?.has(task_id) {
        return Err(AgentError::text("error.backend.channelTaskNotFound"));
    }
    Ok(())
}
