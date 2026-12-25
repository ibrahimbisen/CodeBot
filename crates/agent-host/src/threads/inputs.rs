//! The payload decoders of the task channels (`src/main/ipc/agent-inputs.ts`): the same checks in the same order, and
//! the same error texts.
use crate::error::{AgentError, AgentResult};
use crate::request::{IDENTIFIER_LIMIT, require_string};
use crate::texts::text;
use crate::threads::service::StartTaskInput;
use crate::threads::store::ThreadListPosition;
use crate::threads::tasks::{AGENT_TASK_TITLE_LIMIT, BranchInput};
use codebot_runtime::js_text::{js_trim, utf16_len};
use serde_json::{Map, Value};

/// `INPUT_LIMITS.attachments`.
const ATTACHMENTS_LIMIT: usize = 10;
/// `INPUT_LIMITS.messageText`.
const MESSAGE_TEXT_LIMIT: usize = 100_000;

fn object<'a>(value: &'a Value, message: &str) -> AgentResult<&'a Map<String, Value>> {
    value.as_object().ok_or_else(|| AgentError::invalid(message))
}

fn required(object: &Map<String, Value>, field: &str) -> AgentResult<String> {
    require_string(object.get(field), field, IDENTIFIER_LIMIT)
}

/// `AgentTaskInput`.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskInput {
    pub agent_id: String,
    pub task_id: String,
}

/// `parseAgentTask(value)`.
pub fn agent_task(value: &Value) -> AgentResult<TaskInput> {
    let object = object(value, "Invalid task request.")?;
    Ok(TaskInput { agent_id: required(object, "agentId")?, task_id: required(object, "taskId")? })
}

/// `parseRunQueuedMessageAsTask(value)`: the agent and the delivery.
pub fn run_queued_message(value: &Value) -> AgentResult<(String, String)> {
    let object = object(value, "Invalid task request.")?;
    Ok((required(object, "agentId")?, required(object, "deliveryId")?))
}

/// `isArchivedAgentTasksCursor(value)`.
fn archived_cursor(value: &Value) -> Option<ThreadListPosition> {
    let object = value.as_object()?;
    let updated_at = object.get("updatedAt")?.as_str().filter(|text| utf16_len(text) <= 160)?;
    let thread_id =
        object.get("threadId")?.as_str().filter(|text| !text.is_empty() && utf16_len(text) <= IDENTIFIER_LIMIT)?;
    Some(ThreadListPosition { updated_at: updated_at.to_string(), thread_id: thread_id.to_string() })
}

/// `parseListArchivedAgentTasks(value)`: the agent and the place before which the page starts.
pub fn list_archived(value: &Value) -> AgentResult<(String, Option<ThreadListPosition>)> {
    let object = object(value, "Invalid task request.")?;
    let before = match object.get("before") {
        Some(Value::Null) => None,
        before => Some(
            before.and_then(archived_cursor).ok_or_else(|| AgentError::invalid("Invalid archived thread place."))?,
        ),
    };
    Ok((required(object, "agentId")?, before))
}

/// `parsePageLimit(value)`.
fn page_limit(value: Option<&Value>) -> AgentResult<i64> {
    let Some(value) = value else {
        return Ok(50);
    };
    match value.as_f64() {
        Some(limit) if limit.fract() == 0.0 && (1.0..=100.0).contains(&limit) => Ok(limit as i64),
        _ => Err(AgentError::invalid("The conversation page limit must be between 1 and 100.")),
    }
}

/// `ReadAgentTaskPageInput`.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskPageInput {
    pub agent_id: String,
    pub task_id: String,
    pub before_message_id: String,
    pub limit: i64,
}

/// `parseReadAgentTaskPage(value)`.
pub fn read_page(value: &Value) -> AgentResult<TaskPageInput> {
    let object = object(value, "Invalid task request.")?;
    let agent_id = required(object, "agentId")?;
    let task_id = required(object, "taskId")?;
    let before_message_id = required(object, "beforeMessageId")?;
    let limit = match object.get("limit") {
        Some(limit) if limit.as_f64() == Some(0.0) => 0,
        limit => page_limit(limit)?,
    };
    Ok(TaskPageInput { agent_id, task_id, before_message_id, limit })
}

/// `ReadAgentTaskAroundInput`.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskAroundInput {
    pub agent_id: String,
    pub task_id: String,
    pub message_id: String,
    pub limit: i64,
}

/// `parseReadAgentTaskAround(value)`.
pub fn read_around(value: &Value) -> AgentResult<TaskAroundInput> {
    let object = object(value, "Invalid task request.")?;
    Ok(TaskAroundInput {
        agent_id: required(object, "agentId")?,
        task_id: required(object, "taskId")?,
        message_id: required(object, "messageId")?,
        limit: page_limit(object.get("limit"))?,
    })
}

/// `parseBranchAgentTask(value)`.
pub fn branch(value: &Value) -> AgentResult<BranchInput> {
    let object = object(value, "Invalid branch request.")?;
    let agent_id = required(object, "agentId")?;
    let task_id = match object.get("taskId") {
        Some(Value::Null) => None,
        _ => Some(required(object, "taskId")?),
    };
    Ok(BranchInput { agent_id, task_id, message_id: required(object, "messageId")?, request_id: required(object, "requestId")? })
}

/// `agentThreadTitle(value)`: the trimmed title, at most `INPUT_LIMITS.agentTaskTitle`, without control characters or
/// line and paragraph separators (`/[\p{Cc}\p{Zl}\p{Zp}]/u`).
pub fn agent_thread_title(value: &Value) -> Option<String> {
    let title = js_trim(value.as_str()?);
    let refused = |character: char| character.is_control() || character == '\u{2028}' || character == '\u{2029}';
    (!title.is_empty() && utf16_len(title) <= AGENT_TASK_TITLE_LIMIT && !title.chars().any(refused))
        .then(|| title.to_string())
}

/// `parseRenameAgentTask(value)`: the task and its new title.
pub fn rename(value: &Value) -> AgentResult<(TaskInput, String)> {
    let task = agent_task(value)?;
    let title = value.get("title").and_then(agent_thread_title).ok_or_else(|| AgentError::invalid("Invalid title."))?;
    Ok((task, title))
}

/// `parseMarkAgentTaskRead(value)`: the task and the last message read.
pub fn mark_read(value: &Value) -> AgentResult<(TaskInput, String)> {
    let task = agent_task(value)?;
    let through = require_string(value.get("throughMessageId"), "throughMessageId", IDENTIFIER_LIMIT)?;
    Ok((task, through))
}

/// A string of at most `max` UTF-16 units, not empty.
fn identifier(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !text.is_empty() && utf16_len(text) <= IDENTIFIER_LIMIT)
}

/// `parseStartAgentTask(value)` (the checks of `parseSendMessage`, in their order).
pub fn start(value: &Value) -> AgentResult<StartTaskInput> {
    let object = object(value, "Invalid send message request.")?;
    let drafts = match object.get("attachmentDraftIds") {
        None | Some(Value::Null) => Some(Vec::new()),
        Some(Value::Array(items)) if items.len() <= ATTACHMENTS_LIMIT => items
            .iter()
            .map(|item| item.as_str().filter(|text| utf16_len(text) <= IDENTIFIER_LIMIT).map(str::to_string))
            .collect::<Option<Vec<String>>>(),
        Some(_) => None,
    };
    let drafts = drafts.ok_or_else(|| AgentError::invalid("Invalid attachment drafts."))?;
    let message = object.get("text").and_then(Value::as_str).ok_or_else(|| AgentError::invalid("text is required."))?;
    if utf16_len(message) > MESSAGE_TEXT_LIMIT {
        return Err(AgentError::invalid(text("error.agent.messageTooLong")));
    }
    if js_trim(message).is_empty() && drafts.is_empty() {
        return Err(AgentError::invalid(text("error.agent.messageOrAttachmentRequired")));
    }
    match object.get("replyToMessageId") {
        None | Some(Value::Null) => {}
        Some(reply) if reply.as_str().is_some_and(|text| utf16_len(text) <= IDENTIFIER_LIMIT) => {}
        Some(_) => return Err(AgentError::invalid("Invalid reply target.")),
    }
    let client_message_id = match object.get("clientMessageId") {
        None => None,
        Some(id) => Some(identifier(id).ok_or_else(|| AgentError::invalid("Invalid client message id."))?.to_string()),
    };
    if object.get("taskId").is_some_and(|id| identifier(id).is_none()) {
        return Err(AgentError::invalid("Invalid task id."));
    }
    if object
        .get("voiceRecordingDraftId")
        .is_some_and(|id| identifier(id).is_none_or(|id| drafts.iter().any(|draft| draft == id)))
    {
        return Err(AgentError::invalid("Invalid voice recording draft."));
    }
    Ok(StartTaskInput {
        agent_id: required(object, "agentId")?,
        text: message.to_string(),
        attachment_draft_ids: Some(drafts),
        client_message_id,
        from_other_device: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn start_checks_in_the_ts_order() {
        let error = start(&json!({ "text": 3 })).unwrap_err();
        assert_eq!(error.message, "text is required.");
        let error = start(&json!({ "text": "hi", "clientMessageId": null })).unwrap_err();
        assert_eq!(error.message, "Invalid client message id.");
        let error = start(&json!({ "text": "hi" })).unwrap_err();
        assert_eq!(error.message, "agentId is required.");
        let input = start(&json!({ "agentId": "a", "text": "hi", "clientMessageId": "c" })).unwrap();
        assert_eq!(input.attachment_draft_ids, Some(Vec::new()));
        assert_eq!(input.client_message_id.as_deref(), Some("c"));
    }

    #[test]
    fn page_limits() {
        let page = read_page(&json!({ "agentId": "a", "taskId": "t", "beforeMessageId": "m", "limit": 0 })).unwrap();
        assert_eq!(page.limit, 0);
        let page = read_page(&json!({ "agentId": "a", "taskId": "t", "beforeMessageId": "m" })).unwrap();
        assert_eq!(page.limit, 50);
        assert!(read_around(&json!({ "agentId": "a", "taskId": "t", "messageId": "m", "limit": 101 })).is_err());
        assert!(read_around(&json!({ "agentId": "a", "taskId": "t", "messageId": "m", "limit": null })).is_err());
    }

    #[test]
    fn titles_and_cursors() {
        assert_eq!(agent_thread_title(&json!("  A title ")), Some("A title".into()));
        assert_eq!(agent_thread_title(&json!("a\u{2028}b")), None);
        assert_eq!(agent_thread_title(&json!("a\tb")), None);
        let error = list_archived(&json!({ "agentId": "a" })).unwrap_err();
        assert_eq!(error.message, "Invalid archived thread place.");
        let (_, before) = list_archived(&json!({ "agentId": "a", "before": { "updatedAt": "", "threadId": "t" } })).unwrap();
        assert_eq!(before, Some(ThreadListPosition { updated_at: String::new(), thread_id: "t".into() }));
    }
}
