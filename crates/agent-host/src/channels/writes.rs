//! The change writes of `ChannelStore` (`src/backend/channel-store.ts`) on the `channel_writes` endpoints of
//! `codebot_db::channels` (the same calls the TS store makes when the channels area runs on Rust): `commit`,
//! `update`, `captureMessage`, `deleteMessage`, `deleteHistory`, with what `#planMessages` and `#projectEffects`
//! decide before the write (the model-content flags, the completed-change count, the member folders).
use crate::channels::contract::{
    decode_channel, is_channel_folder_paths, is_channel_message, is_channel_task, is_deleted_message, with_browser_member,
};
use crate::channels::store::{ChannelStore, ChannelSummaryText};
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use codebot_db::unreadable_messages::is_unreadable_line;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

/// `ChannelChange`.
#[derive(Debug, Clone, Default)]
pub struct ChannelChange {
    pub channel: Value,
    pub messages: Vec<Value>,
    pub tasks: Vec<Value>,
    pub assignments: Vec<Value>,
}

impl ChannelChange {
    pub fn of(channel: Value) -> Self {
        Self { channel, ..Self::default() }
    }

    fn to_json(&self) -> Value {
        json!({ "channel": self.channel, "messages": self.messages, "tasks": self.tasks, "assignments": self.assignments })
    }
}

struct ReadyCommit {
    channel: Value,
    channel_id: String,
    completed: i64,
    input: Value,
}

/// `memberFoldersChanged(agentIds)` of the store's owner.
pub type FoldersChanged = Arc<dyn Fn(&[String]) + Send + Sync>;

/// The state of the store that the TS object keeps: `#completedMessageChanges` and the member-folder hook.
#[derive(Default)]
pub struct WriteState {
    completed: Mutex<HashMap<String, i64>>,
    folders_changed: Mutex<Option<FoldersChanged>>,
}

impl WriteState {
    /// `completedMessageChanges(channelId)`.
    pub fn completed_message_changes(&self, channel_id: &str) -> i64 {
        self.completed.lock().unwrap_or_else(PoisonError::into_inner).get(channel_id).copied().unwrap_or(0)
    }

    fn count_completed(&self, channel_id: &str, count: i64) {
        if count > 0 {
            *self.completed.lock().unwrap_or_else(PoisonError::into_inner).entry(channel_id.to_string()).or_insert(0) += count;
        }
    }

    /// Sets `memberFoldersChanged` (`hooks.memberFoldersChanged` of `ChannelService`).
    pub fn set_folders_changed(&self, hook: FoldersChanged) {
        *self.folders_changed.lock().unwrap_or_else(PoisonError::into_inner) = Some(hook);
    }

    fn folders_changed(&self, agent_ids: &[String]) {
        let hook = self.folders_changed.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if let Some(hook) = hook {
            hook(agent_ids);
        }
    }
}

/// `render([message])` of `channel-history.ts` for one message: the JSON text of what the model reads.
fn rendered(message: &Value, sequence: &Value) -> String {
    let inner = &message["message"];
    let mut out = Map::new();
    let mut put = |key: &str, value: Option<&Value>| {
        if let Some(value) = value {
            out.insert(key.into(), value.clone());
        }
    };
    put("id", message.get("id"));
    put("sequence", Some(sequence));
    put("author", message.get("author"));
    put("taskId", message.get("taskId"));
    put("superseded", Some(&Value::Bool(false)));
    put("replyToMessageId", inner.get("replyToMessageId"));
    put("text", inner.get("text"));
    put("attachments", inner.get("attachments"));
    put("questionPrompt", inner.get("questionPrompt"));
    Value::Object(out).to_string()
}

/// `changesModelContent(before, after)`: the model would read the message differently.
pub fn changes_model_content(before: &Value, after: &Value) -> bool {
    let sequence = before.get("sequence").cloned().unwrap_or(Value::Null);
    rendered(before, &sequence) != rendered(after, &sequence)
}

/// `deletedChannelMessage(entry)`.
pub fn deleted_channel_message(entry: &Value) -> Value {
    let inner = &entry["message"];
    json!({
        "id": entry["id"],
        "channelId": entry["channelId"],
        "sequence": entry["sequence"],
        "author": entry["author"],
        "taskId": entry["taskId"],
        "superseded": entry["superseded"],
        "deleted": true,
        "message": {
            "id": inner["id"],
            "author": inner["author"],
            "text": "",
            "createdAt": inner["createdAt"],
            "status": "completed",
        },
    })
}

/// `memberFolderSource(folders, agentIds, archived)`: `(key, agentIds)`, or none for an archived channel or one
/// without folders.
fn member_folder_source(folders: Option<&Value>, agent_ids: Vec<String>, archived: bool) -> Option<(String, Vec<String>)> {
    let folders = folders.filter(|folders| folders.as_array().is_some_and(|items| !items.is_empty()))?;
    if archived {
        return None;
    }
    Some((json!([folders, agent_ids]).to_string(), agent_ids))
}

/// `storedMemberFolderSource(row)` of a `chMemberFoldersOf` row (the columns are JSON texts).
fn stored_member_folder_source(row: &Value) -> Option<(String, Vec<String>)> {
    let parse = |column: &str| row[column].as_str().and_then(|text| serde_json::from_str::<Value>(text).ok());
    let folders = parse("folders").filter(|folders| is_channel_folder_paths(Some(folders)));
    let agent_ids = parse("members")
        .and_then(|members| members.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|member| member.get("agentId").and_then(Value::as_str).map(str::to_string))
        .collect();
    let archived = row["archived"] == Value::Bool(true) || row["archived"].as_i64() == Some(1);
    member_folder_source(folders.as_ref(), agent_ids, archived)
}

impl ChannelStore<'_> {
    /// `#projectEffects(channel)`: the member folders of the channel; `memberFoldersChanged` when they change.
    fn project_effects(&self, channel: &Value) -> AgentResult<()> {
        let channel_id = channel["id"].as_str().unwrap_or_default();
        let previous = self.get("chMemberFoldersOf", vec![json!(channel_id)])?.and_then(|row| stored_member_folder_source(&row));
        let agent_ids: Vec<String> = channel["members"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|member| member["agentId"].as_str().map(str::to_string))
            .collect();
        let next = member_folder_source(channel.get("folders"), agent_ids, channel["archived"] == Value::Bool(true));
        if previous.as_ref().map(|(key, _)| key) == next.as_ref().map(|(key, _)| key) {
            return Ok(());
        }
        let mut changed: Vec<String> = Vec::new();
        for id in previous.into_iter().chain(next).flat_map(|(_, ids)| ids) {
            if !changed.contains(&id) {
                changed.push(id);
            }
        }
        self.host.channels().writes.folders_changed(&changed);
        Ok(())
    }

    fn is_deleted_row(&self, channel_id: &str, message_id: &str) -> AgentResult<bool> {
        Ok(self.get("chDeletedMessage", vec![json!(channel_id), json!(message_id)])?.is_some())
    }

    /// `#planMessages(channelId, messages)`: per message, whether it replaces a stored row and changes its model
    /// content; and how many of those replaced a row that was not streaming.
    fn plan_messages(&self, channel_id: &str, messages: &[Value]) -> AgentResult<(Vec<bool>, i64)> {
        let mut flags = Vec::with_capacity(messages.len());
        let mut written: HashMap<String, Value> = HashMap::new();
        let mut completed = 0;
        for message in messages {
            let id = message["id"].as_str().unwrap_or_default().to_string();
            let (before, status, deleted) = match written.get(&id) {
                Some(earlier) => (Some(earlier.clone()), earlier["message"]["status"].clone(), is_deleted_message(earlier)),
                None => match self.get("chExistingMessage", vec![json!(channel_id), json!(id)])? {
                    Some(row) => {
                        let text = row["message_json"].as_str().unwrap_or("null");
                        let before = crate::files::js_json_parse(text).map_err(|error| AgentError::new(error.to_string()))?;
                        (Some(before), row["status"].clone(), row["deleted"].as_i64() == Some(1))
                    }
                    None => (None, Value::Null, false),
                },
            };
            if before.is_some() && deleted && !is_deleted_message(message) {
                flags.push(false);
                continue;
            }
            written.insert(id, message.clone());
            let changes = before.as_ref().is_some_and(|before| !is_channel_message(before) || changes_model_content(before, message));
            flags.push(changes);
            if changes && status != "streaming" {
                completed += 1;
            }
        }
        Ok((flags, completed))
    }

    /// `commit(operationId, change)`: one channel change (`channels:<operationId>`, replayed when the command ran).
    pub fn commit(&self, operation_id: &str, change: ChannelChange) -> AgentResult<Value> {
        self.commit_with(operation_id, change, None)
    }

    fn commit_with(&self, operation_id: &str, change: ChannelChange, supersede: Option<&str>) -> AgentResult<Value> {
        let command_id = format!("channels:{operation_id}");
        if let Some(previous) = self.db(|db| db.command_result(&command_id))? {
            return decode_channel(&previous).map_err(AgentError::new);
        }
        let ready = self.prepare_commit(&command_id, change, supersede)?;
        self.write("commit", ready.input)?;
        self.host.channels().writes.count_completed(&ready.channel_id, ready.completed);
        Ok(ready.channel)
    }

    fn prepare_commit(&self, command_id: &str, change: ChannelChange, supersede: Option<&str>) -> AgentResult<ReadyCommit> {
        if !change.tasks.iter().all(is_channel_task) {
            return Err(AgentError::new("Invalid channel task."));
        }
        let mut channel = with_browser_member(&change.channel);
        channel["revision"] = json!(change.channel["revision"].as_i64().unwrap_or(0) + 1);
        let channel_id = channel["id"].as_str().unwrap_or_default().to_string();
        let mut messages = Vec::with_capacity(change.messages.len());
        for message in change.messages {
            if is_deleted_message(&message)
                || !is_unreadable_line(&message["message"]) && !self.is_deleted_row(&channel_id, message["id"].as_str().unwrap_or_default())?
            {
                messages.push(message);
            }
        }
        let payload = ChannelChange { channel: channel.clone(), messages, tasks: change.tasks, assignments: change.assignments };
        let (flags, completed) = self.plan_messages(&channel_id, &payload.messages)?;
        self.project_effects(&channel)?;
        let mut input = json!({ "commandId": command_id, "payload": payload.to_json(), "flags": flags, "now": self.now() });
        if let Some(prefix) = supersede {
            input["supersede"] = json!({ "prefix": prefix });
        }
        Ok(ReadyCommit { channel, channel_id, completed, input })
    }

    pub fn import_messages(&self, host: &Arc<AgentHost>, channel_id: &str, messages: Vec<Value>, staged: &[String]) -> AgentResult<()> {
        let mut change = ChannelChange::of(self.channel(channel_id)?);
        change.messages = messages;
        let ready = self.prepare_commit(&format!("channels:{}", self.uuid()), change, None)?;
        crate::threads::deps::persist_generated_attachments_with(host, staged, "attachment.history-imported", |db| {
            codebot_db::channels::call(db, "commit", &ready.input)
        })?;
        self.host.channels().writes.count_completed(&ready.channel_id, ready.completed);
        Ok(())
    }

    /// `update(channel, changes, operationId)`.
    pub fn update(&self, channel: &Value, mut changes: ChannelChange, operation_id: Option<&str>) -> AgentResult<Value> {
        changes.channel = channel.clone();
        let operation_id = operation_id.map_or_else(|| self.uuid(), str::to_string);
        self.commit(&operation_id, changes)
    }

    /// `captureMessage(channel, message)`: a commit whose older captures of the same message are dropped.
    pub fn capture_message(&self, channel: &Value, message: Value) -> AgentResult<Value> {
        let message_id = serde_json::to_string(&message["id"]).unwrap_or_default();
        let operation_prefix = format!("capture:{}:{message_id}:", channel["id"].as_str().unwrap_or_default());
        let command_prefix = format!("channels:{operation_prefix}");
        let mut change = ChannelChange::of(channel.clone());
        change.messages.push(message);
        self.commit_with(&format!("{operation_prefix}{}", self.uuid()), change, Some(&command_prefix))
    }

    /// `deleteMessage(channel, entry)`: the message becomes a deleted entry everywhere (rows and events).
    pub fn delete_message(&self, channel: &Value, entry: &Value) -> AgentResult<Value> {
        let deleted = deleted_channel_message(entry);
        let mut updated = channel.clone();
        updated["revision"] = json!(channel["revision"].as_i64().unwrap_or(0) + 1);
        let channel_id = channel["id"].as_str().unwrap_or_default().to_string();
        let entry_id = entry["id"].as_str().unwrap_or_default().to_string();
        let mut payload = ChannelChange::of(updated.clone());
        payload.messages.push(deleted.clone());
        let (flags, completed) = self.plan_messages(&channel_id, &payload.messages)?;
        self.project_effects(&updated)?;
        self.write(
            "deleteMessage",
            json!({
                "commandId": format!("channels:message-deleted:{channel_id}:{entry_id}:{}", self.uuid()),
                "payload": payload.to_json(),
                "deleted": deleted,
                "entryId": entry_id,
                "flags": flags,
                "now": self.now(),
            }),
        )?;
        self.host.channels().writes.count_completed(&channel_id, completed);
        Ok(updated)
    }

    /// `deleteHistory(channel)`: every message of the channel becomes a deleted entry; false when there is none.
    pub fn delete_history(&self, channel: &Value) -> AgentResult<bool> {
        let channel_id = channel["id"].as_str().unwrap_or_default().to_string();
        let through_sequence = self.stored_sequence(&channel_id)?;
        if through_sequence == 0 {
            return Ok(false);
        }
        let mut updated = channel.clone();
        updated["revision"] = json!(channel["revision"].as_i64().unwrap_or(0) + 1);
        let change = ChannelChange::of(updated.clone());
        let summary = ChannelSummaryText { version: self.summary(&channel_id)?.version + 1, through_sequence, text: String::new() };
        self.project_effects(&updated)?;
        self.write(
            "deleteHistory",
            json!({
                "commandId": format!("channels:history-deleted:{channel_id}:{}", self.uuid()),
                "payload": change.to_json(),
                "summary": { "version": summary.version, "throughSequence": summary.through_sequence, "text": summary.text },
                "now": self.now(),
            }),
        )?;
        Ok(true)
    }
}
