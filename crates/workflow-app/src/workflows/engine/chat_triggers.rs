use std::sync::Arc;

use codebot_workflows::events::workflow_webhook_payload;
use serde_json::{Value, json};

use super::super::outputs::{discord_trigger_message, slack_trigger_message, telegram_trigger_message};
use super::super::runs::Run;
use super::super::service::Workflows;
use super::{Origin, store_failure};
use crate::fail::Outcome;
use crate::js;

const TRIGGER_EVENT: &str = "mention";
const NOTHING_LISTENS: &str = "none";
const STARTED: &str = "started";
const SKIPPED: &str = "skipped";

#[derive(Clone)]
struct Mention {
    platform: &'static str,
    value: Value,
}

impl Mention {
    fn of(value: &Value) -> Option<Self> {
        let platform = ["discord", "telegram", "slack"].into_iter().find(|platform| value["platform"] == *platform)?;
        Some(Self { platform, value: value.clone() })
    }

    fn text(&self, key: &str) -> &str {
        self.value[key].as_str().unwrap_or_default()
    }

    fn matches(&self, node: &Value) -> bool {
        let fields = &node["fields"];
        let field = |key: &str| js::trim(fields[key].as_str().unwrap_or_default());
        if node["kind"] != "trigger" || fields["trigger"] != self.platform || fields["event"] != TRIGGER_EVENT {
            return false;
        }
        let telegram = self.platform == "telegram";
        let (connection_id, place_id) = (field("connectionId"), field("placeId"));
        if connection_id != self.text("connectionId") && !(telegram && connection_id.is_empty()) {
            return false;
        }
        if !telegram && !place_id.is_empty() && place_id != self.text("channelId") {
            return false;
        }
        let mut roles = field("roles").split('\n').map(js::trim).filter(|role| !role.is_empty()).peekable();
        if self.platform == "discord" && roles.peek().is_some() {
            let held: Vec<&str> = self.value["authorRoleIds"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            if !roles.any(|role| held.contains(&role)) {
                return false;
            }
        }
        js::lower(self.text("text")).contains(&js::lower(field("text")))
    }

    fn started(&self, run: &Run) -> bool {
        if run.source != self.platform {
            return false;
        }
        let payload = run.payload.as_deref();
        let message = match self.platform {
            "discord" => discord_trigger_message(payload),
            "telegram" => telegram_trigger_message(payload).filter(|message| message.connection_id == self.text("connectionId")),
            _ => slack_trigger_message(payload).filter(|message| message.channel_id == self.text("channelId")),
        };
        message.is_some_and(|message| message.message_id == self.text("messageId"))
    }

    fn idempotency_key(&self, node_id: &str) -> String {
        let message_id = self.text("messageId");
        match self.platform {
            "discord" => format!("discord:{node_id}:{message_id}"),
            "telegram" => format!("telegram:{node_id}:{}:{message_id}", self.text("connectionId")),
            _ => format!("slack:{node_id}:{}:{message_id}", self.text("channelId")),
        }
    }

    fn payload(&self, node_id: &str) -> String {
        let mention = &self.value;
        let files = mention["files"].as_array().into_iter().flatten();
        let data = match self.platform {
            "discord" => json!({
                "connectionId": mention["connectionId"],
                "server": mention["serverName"],
                "channelId": mention["channelId"],
                "channel": mention["channelName"],
                "messageId": mention["messageId"],
                "authorId": mention["authorId"],
                "author": mention["authorName"],
                "text": mention["text"],
                "attachments": files
                    .map(|file| json!({ "name": file["name"], "contentType": file["mimeType"], "size": file["size"], "url": file["url"] }))
                    .collect::<Vec<_>>(),
            }),
            "telegram" => json!({
                "connectionId": mention["connectionId"],
                "chat": mention["chatName"],
                "chatId": mention["chatId"],
                "threadKey": mention["threadKey"],
                "messageId": mention["messageId"],
                "authorId": mention["authorId"],
                "author": mention["authorName"],
                "text": mention["text"],
            }),
            _ => json!({
                "connectionId": mention["connectionId"],
                "workspace": mention["workspaceName"],
                "channelId": mention["channelId"],
                "channel": mention["channelName"],
                "messageId": mention["messageId"],
                "threadId": mention["threadId"],
                "authorId": mention["authorId"],
                "author": mention["authorName"],
                "text": mention["text"],
                "attachments": files
                    .map(|file| json!({ "name": file["name"], "contentType": file["mimeType"], "size": file["size"] }))
                    .collect::<Vec<_>>(),
            }),
        };
        workflow_webhook_payload(&js::stringify(&json!({
            "version": 1,
            "id": mention["messageId"],
            "triggerId": node_id,
            "type": format!("{}.mention", self.platform),
            "receivedAt": mention["receivedAt"],
            "data": data,
        })))
    }
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

impl Workflows {
    pub async fn receive_mention(self: &Arc<Self>, mention: &Value) -> Outcome<&'static str> {
        let Some(mention) = Mention::of(mention) else { return Ok(NOTHING_LISTENS) };
        let _turn = self.lock.lock().await;
        let listed = self.list_with_graphs().await?;
        let listening = listed.iter().filter(|item| item["summary"]["paused"] != true && item["needsNewerApp"] != true);
        let triggers: Vec<(String, Value)> = listening
            .flat_map(|item| {
                let nodes = item["graph"]["nodes"].as_array().into_iter().flatten();
                nodes.filter(|node| mention.matches(node)).map(|node| (text(&item["summary"]["id"]), node.clone()))
            })
            .collect();
        if triggers.is_empty() {
            return Ok(NOTHING_LISTENS);
        }
        let mut started = false;
        for (workflow_id, node) in triggers {
            let (id, probe) = (workflow_id.clone(), mention.clone());
            let (open, known, detail) = self
                .blocking(move |this, db| {
                    let runs = Self::runs(db).open_runs()?;
                    let mut open = runs.iter().filter(|run| run.workflow_id == id).peekable();
                    let any = open.peek().is_some();
                    let known = open.any(|run| probe.started(run));
                    Ok((any, known, this.with_store(db, |store| store.detail(&id))?))
                })
                .await?;
            if open {
                started |= known;
                continue;
            }
            let Some(detail) = detail else { continue };
            let node_id = text(&node["id"]);
            let origin = Origin {
                source: mention.platform,
                scheduled_for: None,
                idempotency_key: mention.idempotency_key(&node_id),
                payload: Some(mention.payload(&node_id)),
            };
            match self.begin(detail, Some(node), origin, Box::new(|_, _| Vec::new())).await {
                Ok(_) => started = true,
                Err(failure) if started || store_failure(&failure) => tracing::warn!(
                    platform = mention.platform,
                    workflow_id = %workflow_id,
                    node_id = %node_id,
                    cause = %failure.message,
                    "A chat app message did not start a workflow run.",
                ),
                Err(failure) => return Err(failure),
            }
        }
        Ok(if started { STARTED } else { SKIPPED })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trigger(platform: &str, fields: Value) -> Value {
        let mut node = json!({ "id": "n1", "kind": "trigger", "fields": { "trigger": platform, "event": "mention" } });
        for (key, value) in fields.as_object().into_iter().flatten() {
            node["fields"][key] = value.clone();
        }
        node
    }

    fn mention(platform: &str) -> Mention {
        Mention::of(&json!({
            "platform": platform, "connectionId": "c1", "serverName": "Harbor", "workspaceName": "Harbor", "chatName": "Harbor",
            "channelId": "ch1", "channelName": "ideas", "chatId": "ch1", "threadKey": "t1", "threadId": "t1", "messageId": "42",
            "authorId": "u1", "authorName": "Maya", "authorRoleIds": ["r2"], "text": "Please Deploy the site",
            "files": [{ "name": "a.png", "mimeType": "image/png", "size": 3, "url": "https://files.test/a.png" }],
            "receivedAt": "2026-01-01T00:00:00.000Z",
        }))
        .unwrap()
    }

    fn run(source: &str, payload: &str) -> Run {
        Run {
            id: "r1".into(),
            workflow_id: "w1".into(),
            number: 1.0,
            trigger_node_id: Some("n1".into()),
            from_node_id: None,
            source: source.into(),
            status: "running".into(),
            error: None,
            started_at: "2026-01-01T00:00:00.000Z".into(),
            ended_at: None,
            scheduled_for: None,
            payload: Some(payload.into()),
            graph: Value::Null,
        }
    }

    #[test]
    fn a_trigger_listens_to_its_own_place_roles_and_words() {
        let discord = mention("discord");
        assert!(discord.matches(&trigger("discord", json!({ "connectionId": "c1" }))));
        assert!(discord.matches(&trigger("discord", json!({ "connectionId": "c1", "placeId": "ch1", "roles": "r1\n r2 ", "text": "deploy" }))));
        assert!(!discord.matches(&trigger("discord", json!({}))));
        assert!(!discord.matches(&trigger("discord", json!({ "connectionId": "c1", "placeId": "ch2" }))));
        assert!(!discord.matches(&trigger("discord", json!({ "connectionId": "c1", "roles": "r1" }))));
        assert!(!discord.matches(&trigger("discord", json!({ "connectionId": "c1", "text": "release" }))));
        assert!(!discord.matches(&trigger("slack", json!({ "connectionId": "c1" }))));
        let telegram = mention("telegram");
        assert!(telegram.matches(&trigger("telegram", json!({}))));
        assert!(!telegram.matches(&trigger("telegram", json!({ "connectionId": "c2" }))));
        assert!(Mention::of(&json!({ "platform": "whatsapp" })).is_none());
    }

    #[test]
    fn the_payload_carries_the_message_to_the_output_steps() {
        for platform in ["discord", "telegram", "slack"] {
            let mention = mention(platform);
            let payload = mention.payload("n1");
            let run = run(platform, &payload);
            assert!(mention.started(&run), "{platform}: {payload}");
            let mut other = mention.clone();
            other.value["messageId"] = json!("43");
            assert!(!other.started(&run));
        }
        assert_eq!(mention("discord").idempotency_key("n1"), "discord:n1:42");
        assert_eq!(mention("telegram").idempotency_key("n1"), "telegram:n1:c1:42");
        assert_eq!(mention("slack").idempotency_key("n1"), "slack:n1:ch1:42");
    }
}
