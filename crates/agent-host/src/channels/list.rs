//! `ChannelStore.list(memberId, signedOutMessagesAreTheirs)` (`src/backend/channel-store.ts`): the channel summaries of
//! the sidebar. The unread and task counts are read each time (the TS caches only save reads).
use super::contract::{
    CHANNEL_PREVIEW_LIMIT, CHANNEL_ROUTING_EVENT_ITEM_TYPE_PREFIX, MCP_SIGN_IN_ITEM_TYPE_PREFIX, SETTING_LINK_ITEM_TYPE_PREFIX,
    decode_channel, is_channel_message,
};
use super::markdown::preview_text_safe;
use super::store::ChannelStore;
use crate::error::{AgentError, AgentResult};
use codebot_runtime::js_text::{utf16_head, utf16_len};
use serde_json::{Map, Value, json};

/// `SIGNED_OUT_CHANNEL_MEMBER_ID`.
const SIGNED_OUT_CHANNEL_MEMBER_ID: &str = "local";
/// `CHANNEL_PREVIEW_SOURCE_LIMIT`.
const PREVIEW_SOURCE_LIMIT: usize = CHANNEL_PREVIEW_LIMIT * 16;

fn failure(message: impl Into<String>) -> AgentError {
    AgentError::new(message)
}

/// `previewText(entry)`.
fn preview(entry: &Value) -> String {
    let message = &entry["message"];
    let source = utf16_head(message["text"].as_str().unwrap_or(""), PREVIEW_SOURCE_LIMIT);
    let text = preview_text_safe(&source);
    if utf16_len(&text) > 0 {
        return utf16_head(&text, CHANNEL_PREVIEW_LIMIT);
    }
    let truthy = |value: &Value| !(value.is_null() || value == &json!(false) || value == &json!("") || value == &json!(0));
    if truthy(&message["questionPrompt"]) {
        "Asked a question".into()
    } else if message["attachments"].as_array().is_some_and(|items| !items.is_empty()) {
        "Sent an attachment".into()
    } else {
        "Sent a message".into()
    }
}

impl ChannelStore<'_> {
    /// `list(memberId, signedOutMessagesAreTheirs)`.
    pub fn list(&self, member_id: &str, signed_out_are_theirs: bool) -> AgentResult<Vec<Value>> {
        self.list_for(&[member_id.to_string()], signed_out_are_theirs)
    }

    /// `list` for a person who has more than one id (the owner of this app: see `identity::local_person_ids`). The first
    /// id is the reader of the channels that have no people; a chat of people uses the id that it names.
    pub fn list_for(&self, ids: &[String], signed_out_are_theirs: bool) -> AgentResult<Vec<Value>> {
        let default_id = ids.first().cloned().unwrap_or_default();
        let excluded = if signed_out_are_theirs { SIGNED_OUT_CHANNEL_MEMBER_ID } else { default_id.as_str() };
        let rows = self.all_rows("chSummaryRows", vec![])?;
        let mut threads: std::collections::HashMap<String, Vec<Value>> = std::collections::HashMap::new();
        for row in self.all_rows("chThreads", vec![])? {
            let text = |column: &str| row[column].as_str().map(str::to_string).ok_or_else(|| failure(format!("Expected string column {column}.")));
            threads.entry(text("channel_id")?).or_default().push(json!({ "agentId": text("agent_id")?, "threadId": text("thread_id")? }));
        }
        let mut summaries = Vec::new();
        for row in rows {
            let raw = row["channel_json"].as_str().ok_or_else(|| failure("Expected string column channel_json."))?;
            let parsed: Value = serde_json::from_str(raw).map_err(|error| failure(error.to_string()))?;
            let channel = decode_channel(&parsed).map_err(failure)?;
            let channel = match self.adopt_owner_alias(&channel)? {
                Some(adopted) => decode_channel(&adopted).map_err(failure)?,
                None => channel,
            };
            // A chat of people is listed only for its people (the owner and the admins included), from `since` on.
            let member_id = super::people::resolve(&channel, ids);
            let member_id = if super::people::people(&channel).is_empty() { default_id.as_str() } else { member_id.as_str() };
            let since = match super::people::access(&channel, member_id) {
                super::people::Access::Denied => continue,
                super::people::Access::Everyone => 0,
                super::people::Access::Since(since) => since,
            };
            let latest_text = if since > 0 {
                self.get_row("chLatestFrom", vec![channel["id"].clone(), json!(since)])?
                .and_then(|row| row["latest_json"].as_str().map(str::to_string))
            } else {
                row["latest_json"].as_str().map(str::to_string)
            };
            let latest = match latest_text.as_deref().filter(|text| !text.is_empty()) {
                Some(text) => {
                    let value: Value = serde_json::from_str(text).map_err(|error| failure(error.to_string()))?;
                    if !is_channel_message(&value) {
                        return Err(failure("Invalid stored channel message."));
                    }
                    Some(value)
                }
                None => None,
            };
            let id = channel["id"].as_str().unwrap_or_default().to_string();
            let counts = self.get_row("chTaskCounts", vec![json!(id)])?;
            let number = |value: Option<&Value>| value.and_then(Value::as_f64).unwrap_or(0.0);
            let mut unread_args = vec![
                json!(id),
                json!(id),
                json!(member_id),
                json!(member_id),
                json!(excluded),
                json!(format!("{CHANNEL_ROUTING_EVENT_ITEM_TYPE_PREFIX}%")),
                json!(format!("{MCP_SIGN_IN_ITEM_TYPE_PREFIX}%")),
                json!(format!("{SETTING_LINK_ITEM_TYPE_PREFIX}%")),
            ];
            let unread = if since > 0 {
                unread_args.push(json!(since));
                self.get_row("chUnreadCountFrom", unread_args)?
            } else {
                self.get_row("chUnreadCount", unread_args)?
            };
            let members = channel["members"].as_array().cloned().unwrap_or_default();
            let kept: Vec<Value> = threads
                .get(&id)
                .into_iter()
                .flatten()
                .filter(|thread| members.iter().any(|member| member["agentId"] == thread["agentId"]))
                .cloned()
                .collect();
            let mut summary: Map<String, Value> = channel.as_object().cloned().unwrap_or_default();
            summary.insert("unreadCount".into(), json!(number(unread.as_ref().and_then(|row| row.get("unread"))) as i64));
            summary.insert("activeTasks".into(), json!(number(counts.as_ref().and_then(|row| row.get("running"))) as i64));
            summary.insert("openTasks".into(), json!(number(counts.as_ref().and_then(|row| row.get("open"))) as i64));
            summary.insert(
                "lastMessage".into(),
                latest.map_or(Value::Null, |entry| {
                    let mut last = json!({
                        "authorName": entry["author"]["name"],
                        "author": { "kind": entry["author"]["kind"], "id": entry["author"]["id"] },
                        "status": entry["message"]["status"],
                        "text": preview(&entry),
                        "at": entry["message"]["createdAt"],
                    });
                    if super::people::mentions_reader(&entry, member_id) {
                        last["mentionsReader"] = json!(true);
                    }
                    last
                }),
            );
            summary.insert("threads".into(), Value::Array(kept));
            summaries.push(Value::Object(summary));
        }
        Ok(summaries)
    }
}
