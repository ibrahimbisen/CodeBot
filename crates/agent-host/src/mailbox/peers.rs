use super::EnqueueInput;
use super::state::{is_active, s, sender_agent, status};
use super::store::MailboxStore;
use crate::error::AgentResult;
use serde_json::{Value, json};

pub fn is_address(id: &str) -> bool {
    id.contains('@')
}

pub struct PeerDelivery {
    pub delivery_id: String,
    pub recipient: String,
    pub created_at: String,
    pub message: Value,
}

impl MailboxStore {
    pub(super) fn peers_of_reply(&self, input: &EnqueueInput) -> Option<Value> {
        let recipients: Vec<&String> = input.recipient_agent_ids.iter().filter(|id| is_address(id)).collect();
        if recipients.is_empty() {
            return None;
        }
        let answered = self.message(input.reply_to_message_id.as_deref()?)?;
        let known = answered.get("peers")?.as_array()?;
        let peers: Vec<Value> =
            known.iter().filter(|peer| recipients.iter().any(|id| id.as_str() == s(peer, "id"))).cloned().collect();
        (!peers.is_empty()).then_some(Value::Array(peers))
    }

    pub fn peer_deliveries(&self) -> Vec<PeerDelivery> {
        self.state
            .deliveries
            .iter()
            .filter(|delivery| status(delivery) == "queued" && is_address(s(delivery, "recipientAgentId")))
            .filter_map(|delivery| {
                Some(PeerDelivery {
                    delivery_id: s(delivery, "id").to_string(),
                    recipient: s(delivery, "recipientAgentId").to_string(),
                    created_at: s(delivery, "createdAt").to_string(),
                    message: self.message(s(delivery, "messageId"))?.clone(),
                })
            })
            .collect()
    }

    pub fn finish_peer_delivery(&mut self, delivery_id: &str, error: Option<&str>) -> AgentResult<()> {
        let outcome = if error.is_some() { "failed" } else { "completed" };
        let patch = json!({ "status": outcome, "error": error });
        let Some(fields) = patch.as_object() else { return Ok(()) };
        self.update_delivery(delivery_id, &["queued"], fields.clone())
    }

    pub fn known_message(&self, message_id: &str) -> Option<Value> {
        self.message(message_id).cloned()
    }

    pub fn peer_names(&self, address: &str) -> Option<Value> {
        self.state
            .messages
            .iter()
            .rev()
            .filter_map(|message| message.get("peers").and_then(Value::as_array))
            .flatten()
            .find(|peer| s(peer, "id") == address)
            .cloned()
    }

    pub fn peer_messages_since(&self, sender: &str, since: &str) -> usize {
        self.state
            .messages
            .iter()
            .rev()
            .filter(|message| s(message, "createdAt") >= since && sender_agent(message) == Some(sender))
            .filter(|message| {
                is_address(sender)
                    || self.state.deliveries.iter().any(|delivery| {
                        s(delivery, "messageId") == s(message, "id") && is_address(s(delivery, "recipientAgentId"))
                    })
            })
            .count()
    }

    pub fn awaited_peer_hosts(&self, since: &str) -> Vec<String> {
        let mut hosts = Vec::new();
        for delivery in &self.state.deliveries {
            let recipient = s(delivery, "recipientAgentId");
            let Some((_, host)) = recipient.split_once('@') else { continue };
            if is_active(delivery) || status(delivery) == "completed" {
                let message_id = s(delivery, "messageId");
                let awaited = self.message(message_id).is_some_and(|message| {
                    s(message, "createdAt") >= since && message.get("expectsReply") != Some(&Value::Bool(false))
                }) && !self.state.messages.iter().any(|answer| {
                    s(answer, "replyToMessageId") == message_id && sender_agent(answer) == Some(recipient)
                });
                if awaited && !hosts.iter().any(|known| known == host) {
                    hosts.push(host.to_string());
                }
            }
        }
        hosts
    }
}
