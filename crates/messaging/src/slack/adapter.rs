//! The Slack adapter (`SlackAdapter` in `slack-driver.ts`), directly over the Web API with the bot token.
use super::events::{
    SLACK_ACTION_ACCEPT, SLACK_ACTION_DECLINE, SLACK_ACTION_STOP, plain_text, slack_mention_ids,
};
use super::render::{slack_chunks, slack_mrkdwn};
use super::web_api::{SlackWebApi, slack_error};
use crate::js::iso_from_ms;
use crate::mentions::{NameCache, mention_names, with_mention_names};
use crate::types::*;
use async_trait::async_trait;
use serde_json::{Map, Value, json};
use std::path::Path;
use std::sync::{Arc, Mutex};

const UPLOAD_BYTES: u64 = 100 * 1024 * 1024;
const HISTORY_LIMIT: usize = 100;
const RECENT_THREAD_LIMIT: usize = 200;
const RECENT_THREAD_PAGES: usize = 5;
const RECENT_SUBTYPES: [&str; 4] = [
    "file_share",
    "bot_message",
    "thread_broadcast",
    "me_message",
];
const CHANNEL_PAGE_LIMIT: usize = 200;
const PLACES_LIMIT: usize = 500;
const TEMPORARY_SLACK_ERRORS: [&str; 5] = [
    "ratelimited",
    "internal_error",
    "fatal_error",
    "service_unavailable",
    "request_timeout",
];

fn reaction_name(reaction: StatusReaction) -> &'static str {
    match reaction {
        StatusReaction::Received => "eyes",
        StatusReaction::Done => "white_check_mark",
        StatusReaction::Failed => "x",
        StatusReaction::Stopped => "black_square_for_stop",
    }
}

/// A lookup that failed for a reason that may pass is not cached.
fn is_temporary(error: &AdapterError) -> bool {
    match error {
        AdapterError::Connection(_) => false,
        AdapterError::Slack { code, .. } => {
            code.starts_with("http_") || TEMPORARY_SLACK_ERRORS.contains(&code.as_str())
        }
        _ => true,
    }
}

fn is_slack(error: &AdapterError, codes: &[&str]) -> bool {
    matches!(error, AdapterError::Slack { code, .. } if codes.contains(&code.as_str()))
}

fn text_of<'a>(map: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    map.get(key).and_then(Value::as_str)
}

fn records(value: Option<&Value>) -> Vec<Map<String, Value>> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_object().cloned())
        .collect()
}

fn next_cursor(page: &Map<String, Value>) -> Option<String> {
    page.get("response_metadata")
        .and_then(|m| m.get("next_cursor"))
        .and_then(Value::as_str)
        .filter(|c| !c.is_empty())
        .map(str::to_string)
}

fn number(text: &str) -> f64 {
    text.trim().parse::<f64>().unwrap_or(f64::NAN)
}

pub struct SlackAdapter {
    api: Arc<SlackWebApi>,
    names: Arc<NameCache>,
    places: Arc<NameCache>,
    bot_user_id: Mutex<String>,
}

impl SlackAdapter {
    pub fn new(api: SlackWebApi) -> Self {
        Self {
            api: Arc::new(api),
            names: Arc::new(NameCache::default()),
            places: Arc::new(NameCache::default()),
            bot_user_id: Mutex::new(String::new()),
        }
    }

    fn bot(&self) -> String {
        self.bot_user_id.lock().unwrap().clone()
    }

    fn status_text(text: &str) -> String {
        slack_mrkdwn(text, false)
            .replace("\u{E000}@", "<@")
            .replace('\u{E000}', ">")
    }

    fn content(body: &MessageBody) -> Value {
        let text = Self::status_text(&body.text);
        let Some(buttons) = body.buttons.as_ref().filter(|b| !b.is_empty()) else {
            return json!({"text": text, "blocks": []});
        };
        let elements: Vec<Value> = buttons
            .iter()
            .map(|button| {
                let mut element = json!({
                    "type": "button",
                    "action_id": match button.action {
                        ButtonAction::Accept => SLACK_ACTION_ACCEPT,
                        ButtonAction::Decline => SLACK_ACTION_DECLINE,
                        ButtonAction::Stop => SLACK_ACTION_STOP,
                    },
                    "text": {"type": "plain_text", "text": button.label},
                    "value": button.token,
                });
                if let Some(style) = button.style {
                    element["style"] = json!(match style {
                        ButtonStyle::Primary => "primary",
                        ButtonStyle::Danger => "danger",
                    });
                }
                element
            })
            .collect();
        json!({
            "text": text,
            "blocks": [
                {"type": "section", "text": {"type": "mrkdwn", "text": text}},
                {"type": "actions", "elements": elements},
            ],
        })
    }

    fn merge(base: Value, extra: Value) -> Value {
        let (Value::Object(mut base), Value::Object(extra)) = (base, extra) else {
            return Value::Null;
        };
        base.extend(extra);
        Value::Object(base)
    }

    async fn post_text(&self, target: &MessageTarget, text: &str) -> AdapterResult<String> {
        let response = self
            .api
            .call(
                "chat.postMessage",
                json!({
                    "channel": target.platform_channel_id,
                    "thread_ts": target.reply_thread_id,
                    "text": text,
                    "unfurl_links": false,
                    "unfurl_media": false,
                }),
                None,
            )
            .await?;
        text_of(&response, "ts")
            .map(str::to_string)
            .ok_or_else(|| slack_error("chat.postMessage", "no_ts"))
    }

    async fn author(&self, message: &Map<String, Value>) -> String {
        let user = text_of(message, "user");
        if user == Some(self.bot().as_str()) && user.is_some() {
            return "CodeBot".to_string();
        }
        let Some(user) = user.filter(|_| message.get("bot_id").is_none()) else {
            let profile = message
                .get("bot_profile")
                .and_then(|p| p.get("name"))
                .and_then(Value::as_str);
            let name = text_of(message, "username").or(profile).unwrap_or("a bot");
            return format!("{name} (bot)");
        };
        self.author_name(user)
            .await
            .unwrap_or_else(|_| user.to_string())
    }

    async fn entries(
        &self,
        messages: Vec<Map<String, Value>>,
        with_reply_counts: bool,
    ) -> Vec<ContextEntry> {
        let bot = self.bot();
        let raw: Vec<String> = messages
            .iter()
            .map(|m| text_of(m, "text").unwrap_or("").to_string())
            .collect();
        let ids: Vec<String> = raw
            .iter()
            .flat_map(|text| slack_mention_ids(text, &bot))
            .collect();
        let names = mention_names(
            ids,
            |user_id| async move { self.author_name(&user_id).await },
        )
        .await;
        let mut entries = Vec::new();
        for (index, message) in messages.iter().enumerate() {
            let ts = text_of(message, "ts").unwrap_or("").to_string();
            let replies = if with_reply_counts {
                message
                    .get("reply_count")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0)
            } else {
                0.0
            };
            let text = with_mention_names(&plain_text(&raw[index], &bot), &names);
            entries.push(ContextEntry {
                id: ts.clone(),
                author_name: self.author(message).await,
                text: if replies != 0.0 {
                    format!("{text} (thread with {replies} replies)")
                } else {
                    text
                },
                sent_at: iso_from_ms((number(&ts) * 1000.0).trunc() as i64),
                files: None,
            });
        }
        entries.sort_by(|a, b| {
            number(&a.id)
                .partial_cmp(&number(&b.id))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        entries
    }

    async fn thread_replies(
        &self,
        channel: &str,
        thread_key: &str,
        between: Option<(Option<&str>, &str)>,
    ) -> AdapterResult<Vec<Map<String, Value>>> {
        let (oldest, latest) = between.map_or((None, None), |(after, before)| (after, Some(before)));
        let inclusive = latest.map(|_| false);
        let retries = if latest.is_some() { None } else { Some(0) };
        let mut messages = Vec::new();
        let mut cursor: Option<String> = None;
        for page in 0..RECENT_THREAD_PAGES {
            let read = self
                .api
                .call(
                    "conversations.replies",
                    json!({
                        "channel": channel, "ts": thread_key, "limit": RECENT_THREAD_LIMIT, "cursor": cursor,
                        "oldest": oldest, "latest": latest, "inclusive": inclusive,
                    }),
                    retries,
                )
                .await;
            let response = match read {
                Ok(response) => response,
                Err(error) if page == 0 => return Err(error),
                Err(_) => break,
            };
            messages.extend(records(response.get("messages")));
            cursor = next_cursor(&response);
            if cursor.is_none() {
                break;
            }
        }
        Ok(messages)
    }
}

#[async_trait]
impl MessagingAdapter for SlackAdapter {
    fn platform(&self) -> Platform {
        Platform::Slack
    }

    async fn identify(&self) -> AdapterResult<ConnectionIdentity> {
        let test = self.api.auth_test().await?;
        let (Some(workspace_id), Some(bot_user_id), Some(bot_id)) = (
            text_of(&test.payload, "team_id"),
            text_of(&test.payload, "user_id"),
            text_of(&test.payload, "bot_id"),
        ) else {
            return Err(slack_error("auth.test", "not_a_bot_token"));
        };
        let bot = self
            .api
            .call("bots.info", json!({"bot": bot_id}), None)
            .await?;
        let app_id = bot
            .get("bot")
            .and_then(|b| b.get("app_id"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        *self.bot_user_id.lock().unwrap() = bot_user_id.to_string();
        Ok(ConnectionIdentity {
            workspace_id: workspace_id.to_string(),
            workspace_name: text_of(&test.payload, "team")
                .unwrap_or(workspace_id)
                .to_string(),
            bot_user_id: bot_user_id.to_string(),
            app_id,
            missing_scopes: SLACK_BOT_SCOPES
                .iter()
                .filter(|scope| !test.scopes.iter().any(|have| have == *scope))
                .map(|s| s.to_string())
                .collect(),
        })
    }

    async fn post(&self, target: &MessageTarget, body: &MessageBody) -> AdapterResult<String> {
        let params = Self::merge(
            json!({"channel": target.platform_channel_id, "thread_ts": target.reply_thread_id}),
            Self::content(body),
        );
        let params = Self::merge(
            params,
            json!({"unfurl_links": false, "unfurl_media": false}),
        );
        let response = self.api.call("chat.postMessage", params, None).await?;
        text_of(&response, "ts")
            .map(str::to_string)
            .ok_or_else(|| slack_error("chat.postMessage", "no_ts"))
    }

    async fn edit(
        &self,
        target: &MessageTarget,
        message_id: &str,
        body: &MessageBody,
    ) -> AdapterResult<String> {
        let params = Self::merge(
            json!({"channel": target.platform_channel_id, "ts": message_id}),
            Self::content(body),
        );
        self.api.call("chat.update", params, None).await?;
        Ok(message_id.to_string())
    }

    fn can_remove(&self) -> bool {
        true
    }

    async fn remove(&self, target: &MessageTarget, message_id: &str) -> AdapterResult<()> {
        self.api
            .call(
                "chat.delete",
                json!({"channel": target.platform_channel_id, "ts": message_id}),
                None,
            )
            .await?;
        Ok(())
    }

    async fn post_private(
        &self,
        target: &MessageTarget,
        user_id: &str,
        text: &str,
        _reply_handle: Option<&str>,
    ) -> AdapterResult<()> {
        self.api
            .call(
                "chat.postEphemeral",
                json!({
                    "channel": target.platform_channel_id,
                    "thread_ts": target.reply_thread_id,
                    "user": user_id,
                    "text": Self::status_text(text),
                }),
                None,
            )
            .await?;
        Ok(())
    }

    async fn react(
        &self,
        target: &MessageTarget,
        message_id: &str,
        reaction: StatusReaction,
        on: bool,
    ) -> AdapterResult<()> {
        let method = if on {
            "reactions.add"
        } else {
            "reactions.remove"
        };
        let result = self
            .api
            .call(method, json!({"channel": target.platform_channel_id, "timestamp": message_id, "name": reaction_name(reaction)}), None)
            .await;
        match result {
            Err(error) if is_slack(&error, &["already_reacted", "no_reaction"]) => Ok(()),
            other => other.map(|_| ()),
        }
    }

    async fn add_emoji(
        &self,
        target: &MessageTarget,
        message_id: &str,
        emoji: &str,
    ) -> AdapterResult<()> {
        let result = self
            .api
            .call("reactions.add", json!({"channel": target.platform_channel_id, "timestamp": message_id, "name": emoji}), None)
            .await;
        match result {
            Err(error) if is_slack(&error, &["already_reacted"]) => Ok(()),
            other => other.map(|_| ()),
        }
    }

    async fn post_answer(
        &self,
        target: &MessageTarget,
        markdown: &str,
        replace_message_id: Option<&str>,
    ) -> AdapterResult<String> {
        let chunks = slack_chunks(&slack_mrkdwn(markdown, true), None);
        let mut chunks = chunks.iter();
        let first = chunks.next().map_or("", String::as_str);
        let first_id = match replace_message_id {
            Some(replace) => {
                let updated = self
                    .api
                    .call("chat.update", json!({"channel": target.platform_channel_id, "ts": replace, "text": first, "blocks": []}), None)
                    .await;
                if updated.is_ok() {
                    replace.to_string()
                } else {
                    let _ = self
                        .api
                        .call(
                            "chat.delete",
                            json!({"channel": target.platform_channel_id, "ts": replace}),
                            None,
                        )
                        .await;
                    self.post_text(target, first).await?
                }
            }
            None => self.post_text(target, first).await?,
        };
        for chunk in chunks {
            self.post_text(target, chunk).await?;
        }
        Ok(first_id)
    }

    async fn upload(
        &self,
        target: &MessageTarget,
        files: &[AnswerFile],
    ) -> AdapterResult<UploadResult> {
        let mut skipped = Vec::new();
        let mut uploaded: Vec<Value> = Vec::new();
        for file in files {
            let attempt: AdapterResult<Option<Value>> = async {
                let bytes = tokio::fs::read(&file.path)
                    .await
                    .map_err(|e| AdapterError::other(e.to_string()))?;
                if bytes.len() as u64 > UPLOAD_BYTES || bytes.is_empty() {
                    return Ok(None);
                }
                let ticket = self
                    .api
                    .call(
                        "files.getUploadURLExternal",
                        json!({"filename": file.name, "length": bytes.len().to_string()}),
                        None,
                    )
                    .await?;
                let (Some(url), Some(id)) =
                    (text_of(&ticket, "upload_url"), text_of(&ticket, "file_id"))
                else {
                    return Err(slack_error("files", "no_upload_url"));
                };
                self.api.upload_bytes(url, bytes, &file.mime_type).await?;
                Ok(Some(json!({"id": id, "title": file.name})))
            }
            .await;
            match attempt {
                Ok(Some(done)) => uploaded.push(done),
                _ => skipped.push(file.name.clone()),
            }
        }
        if !uploaded.is_empty() {
            self.api
                .call(
                    "files.completeUploadExternal",
                    json!({"files": uploaded, "channel_id": target.platform_channel_id, "thread_ts": target.reply_thread_id}),
                    None,
                )
                .await?;
        }
        Ok(UploadResult {
            skipped,
            first_id: None,
        })
    }

    async fn history(
        &self,
        platform_channel_id: &str,
        thread_key: &str,
        after_id: Option<&str>,
        before_id: &str,
    ) -> AdapterResult<Vec<ContextEntry>> {
        let after = after_id.filter(|a| !a.is_empty());
        let replies = self
            .thread_replies(platform_channel_id, thread_key, Some((after, before_id)))
            .await?;
        let bot = self.bot();
        let mut kept: Vec<_> = replies
            .into_iter()
            .filter(|message| {
                let (Some(ts), Some(user)) = (text_of(message, "ts"), text_of(message, "user"))
                else {
                    return false;
                };
                if user == bot || message.get("bot_id").is_some() {
                    return false;
                }
                number(ts) < number(before_id) && !after.is_some_and(|a| number(ts) <= number(a))
            })
            .collect();
        let newest = kept.split_off(kept.len().saturating_sub(HISTORY_LIMIT));
        Ok(self.entries(newest, false).await)
    }

    async fn recent(
        &self,
        platform_channel_id: &str,
        thread_key: Option<&str>,
        limit: usize,
        _filter: &HistoryFilter,
    ) -> AdapterResult<RecentMessages> {
        let messages = match thread_key.filter(|t| !t.is_empty()) {
            Some(thread) => self.thread_replies(platform_channel_id, thread, None).await?,
            None => records(
                self.api
                    .call(
                        "conversations.history",
                        json!({"channel": platform_channel_id, "limit": limit}),
                        Some(0),
                    )
                    .await?
                    .get("messages"),
            ),
        };
        let kept: Vec<_> = messages
            .into_iter()
            .filter(|m| {
                text_of(m, "ts").is_some()
                    && m.get("subtype")
                        .is_none_or(|s| s.as_str().is_some_and(|s| RECENT_SUBTYPES.contains(&s)))
                    && (text_of(m, "user").is_some() || m.get("bot_id").is_some())
            })
            .collect();
        let mut entries = self
            .entries(kept, thread_key.is_none_or(str::is_empty))
            .await;
        let skip = entries.len().saturating_sub(limit);
        entries = entries.split_off(skip);
        Ok(RecentMessages {
            messages: entries,
            note: None,
        })
    }

    async fn download(
        &self,
        file: &InboundFile,
        destination: &Path,
        max_bytes: u64,
    ) -> AdapterResult<()> {
        self.api.download(&file.url, destination, max_bytes).await
    }

    async fn author_name(&self, user_id: &str) -> AdapterResult<String> {
        let api = Arc::clone(&self.api);
        let id = user_id.to_string();
        Ok(self
            .names
            .get(user_id, move || async move {
                match api.call("users.info", json!({"user": id}), None).await {
                    Ok(response) => {
                        let user = response
                            .get("user")
                            .and_then(Value::as_object)
                            .cloned()
                            .unwrap_or_default();
                        let profile = user
                            .get("profile")
                            .and_then(Value::as_object)
                            .cloned()
                            .unwrap_or_default();
                        let candidates = [
                            text_of(&profile, "display_name"),
                            text_of(&profile, "real_name"),
                            text_of(&user, "real_name"),
                            text_of(&user, "name"),
                        ];
                        let name = candidates
                            .into_iter()
                            .flatten()
                            .map(crate::js::js_trim)
                            .find(|c| !c.is_empty())
                            .map_or_else(|| id.clone(), str::to_string);
                        (name, true)
                    }
                    Err(error) => (id, !is_temporary(&error)),
                }
            })
            .await)
    }

    async fn place_name(&self, platform_channel_id: &str) -> AdapterResult<String> {
        let api = Arc::clone(&self.api);
        let id = platform_channel_id.to_string();
        Ok(self
            .places
            .get(platform_channel_id, move || async move {
                match api
                    .call("conversations.info", json!({"channel": id}), None)
                    .await
                {
                    Ok(response) => {
                        let name = response
                            .get("channel")
                            .and_then(|c| c.get("name"))
                            .and_then(Value::as_str);
                        (name.map_or_else(|| id.clone(), |n| format!("#{n}")), true)
                    }
                    Err(error) => (id, !is_temporary(&error)),
                }
            })
            .await)
    }

    async fn places(&self) -> AdapterResult<MessagingPlaces> {
        let mut places: Vec<MessagingPlace> = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let page = self
                .api
                .call(
                    "users.conversations",
                    json!({"types": "public_channel,private_channel", "exclude_archived": true, "limit": CHANNEL_PAGE_LIMIT, "cursor": cursor}),
                    None,
                )
                .await?;
            for channel in records(page.get("channels")) {
                if let (Some(id), Some(name)) = (text_of(&channel, "id"), text_of(&channel, "name"))
                {
                    let private = channel
                        .get("is_private")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    places.push(MessagingPlace {
                        id: id.to_string(),
                        name: format!("#{name}"),
                        kind: if private {
                            PlaceKind::Private
                        } else {
                            PlaceKind::Channel
                        },
                        read_only: None,
                    });
                }
            }
            cursor = next_cursor(&page).filter(|_| places.len() < PLACES_LIMIT);
            if cursor.is_none() {
                break;
            }
        }
        places.truncate(PLACES_LIMIT);
        Ok(MessagingPlaces { places, note: None })
    }

    async fn join_public_places(&self) -> AdapterResult<()> {
        let mut cursor: Option<String> = None;
        loop {
            let page = self
                .api
                .call(
                    "conversations.list",
                    json!({"types": "public_channel", "exclude_archived": true, "limit": CHANNEL_PAGE_LIMIT, "cursor": cursor}),
                    None,
                )
                .await?;
            for channel in records(page.get("channels")) {
                if let Some(id) = text_of(&channel, "id")
                    && channel.get("is_member") != Some(&Value::Bool(true))
                {
                    self.join_place(id).await?;
                }
            }
            cursor = next_cursor(&page);
            if cursor.is_none() {
                return Ok(());
            }
        }
    }

    async fn join_place(&self, platform_channel_id: &str) -> AdapterResult<()> {
        match self
            .api
            .call(
                "conversations.join",
                json!({"channel": platform_channel_id}),
                None,
            )
            .await
        {
            Ok(_) => Ok(()),
            Err(AdapterError::Slack { .. }) => Ok(()),
            Err(other) => Err(other),
        }
    }

    fn mention(&self, user_id: &str) -> String {
        if !user_id.is_empty()
            && user_id
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        {
            format!("\u{E000}@{user_id}\u{E000}")
        } else {
            user_id.to_string()
        }
    }
}

/// `SLACK_BOT_SCOPES` of `@codebot/contracts/slack-app`.
pub const SLACK_BOT_SCOPES: &[&str] = &[
    "app_mentions:read",
    "channels:history",
    "channels:join",
    "channels:read",
    "chat:write",
    "files:read",
    "files:write",
    "groups:history",
    "groups:read",
    "im:history",
    "im:read",
    "im:write",
    "mpim:history",
    "reactions:write",
    "users:read",
];
