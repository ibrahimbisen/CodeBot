use std::collections::{HashMap, VecDeque};

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::js::stringify;

pub const CONVERSATION_CHANGES_CAPABILITY: &str = "conversation-changes-v1";
pub const CONVERSATION_CHANGES_EVENT: &str = "conversation-changes";
const AGENT_LIST_EVENT: &str = "agents-changed";

const SENT_CHATS_LIMIT: usize = 48;
const SENT_BYTES_LIMIT: usize = 8 * 1024 * 1024;
const RECEIVED_CHATS_LIMIT: usize = 64;
const STATE_LENGTH: usize = 32;

type Hash = [u8; 32];

struct SentChat {
    chat: String,
    state: String,
    messages: Vec<Hash>,
    bytes: usize,
}

#[derive(Default)]
pub struct SentConversations {
    chats: VecDeque<SentChat>,
}

#[derive(Default)]
pub struct ReceivedConversations {
    chats: VecDeque<(String, Vec<Value>)>,
}

#[derive(Debug, PartialEq)]
pub enum Received {
    Other,
    Event(Value),
    Lost,
}

pub fn carries_conversation(event: &Value) -> bool {
    chat_of(event).is_some()
}

fn list_of(event: &Value) -> Option<&Vec<Value>> {
    let owner = if event.get("type")? == AGENT_LIST_EVENT { event.get("agents") } else { event.get("snapshot")?.get("messages") };
    owner?.as_array()
}

fn list_mut(event: &mut Value) -> Option<&mut Value> {
    if event.get("type")? == AGENT_LIST_EVENT {
        event.get_mut("agents")
    } else {
        event.get_mut("snapshot")?.get_mut("messages")
    }
}

fn chat_of(event: &Value) -> Option<String> {
    list_of(event)?;
    if event.get("type")? == AGENT_LIST_EVENT {
        return Some(AGENT_LIST_EVENT.to_string());
    }
    let snapshot = event.get("snapshot")?;
    let owner = match event.get("type")?.as_str()? {
        "conversation" => snapshot.get("agentId").or_else(|| snapshot.get("botId"))?.as_str()?,
        "agent-task-conversation" => event.get("taskId")?.as_str()?,
        _ => return None,
    };
    Some(format!("{}\0{owner}", event["type"].as_str().unwrap_or_default()))
}

fn hex(hash: &[u8]) -> String {
    hash.iter().map(|byte| format!("{byte:02x}")).collect()
}

impl SentConversations {
    pub fn clear(&mut self) {
        self.chats.clear();
    }

    pub fn changes(&mut self, event: &Value) -> Option<Value> {
        let chat = chat_of(event)?;
        let messages = list_of(event)?;
        let mut bytes = 0;
        let hashes: Vec<Hash> = messages
            .iter()
            .map(|message| {
                let text = stringify(message);
                bytes += text.len();
                Sha256::digest(text.as_bytes()).into()
            })
            .collect();
        let mut head = event.clone();
        *list_mut(&mut head)? = json!([]);
        let mut state = Sha256::new();
        state.update(stringify(&head).as_bytes());
        for hash in &hashes {
            state.update(hash);
        }
        let mut state = hex(&state.finalize());
        state.truncate(STATE_LENGTH);

        let before = self.chats.iter().position(|sent| sent.chat == chat).and_then(|at| self.chats.remove(at));
        let known: HashMap<Hash, usize> =
            before.iter().flat_map(|sent| sent.messages.iter().enumerate()).map(|(at, hash)| (*hash, at)).collect();
        let mut parts: Vec<Value> = Vec::new();
        let mut run: Option<(usize, usize)> = None;
        for (message, hash) in messages.iter().zip(&hashes) {
            match (known.get(hash).copied(), run) {
                (Some(at), Some((from, count))) if at == from + count => run = Some((from, count + 1)),
                (Some(at), earlier) => {
                    parts.extend(earlier.map(|(from, count)| json!([from, count])));
                    run = Some((at, 1));
                }
                (None, earlier) => {
                    parts.extend(earlier.map(|(from, count)| json!([from, count])));
                    run = None;
                    parts.push(message.clone());
                }
            }
        }
        parts.extend(run.map(|(from, count)| json!([from, count])));

        self.chats.push_back(SentChat { chat, state: state.clone(), messages: hashes, bytes });
        let mut forget = Vec::new();
        while self.chats.len() > 1
            && (self.chats.len() > SENT_CHATS_LIMIT || self.chats.iter().map(|sent| sent.bytes).sum::<usize>() > SENT_BYTES_LIMIT)
        {
            forget.extend(self.chats.pop_front().map(|sent| sent.state));
        }
        let mut changes = Map::new();
        changes.insert("type".into(), json!(CONVERSATION_CHANGES_EVENT));
        changes.insert("base".into(), json!(before.map(|sent| sent.state)));
        changes.insert("state".into(), json!(state));
        if !forget.is_empty() {
            changes.insert("forget".into(), json!(forget));
        }
        changes.insert("event".into(), head);
        changes.insert("messages".into(), Value::Array(parts));
        Some(Value::Object(changes))
    }
}

impl ReceivedConversations {
    pub fn read(&mut self, payload: &Value) -> Received {
        if payload.get("type").and_then(Value::as_str) != Some(CONVERSATION_CHANGES_EVENT) {
            return Received::Other;
        }
        self.whole(payload).map_or(Received::Lost, Received::Event)
    }

    fn whole(&mut self, payload: &Value) -> Option<Value> {
        let state = payload.get("state")?.as_str()?;
        let known = match payload.get("base")? {
            Value::Null => Vec::new(),
            base => self.take(base.as_str()?)?,
        };
        let mut messages = Vec::new();
        for part in payload.get("messages")?.as_array()? {
            match part {
                Value::Array(range) => {
                    let [from, count] = range.as_slice() else { return None };
                    let from = usize::try_from(from.as_u64()?).ok()?;
                    let count = usize::try_from(count.as_u64()?).ok()?;
                    messages.extend_from_slice(known.get(from..from.checked_add(count)?)?);
                }
                Value::Object(_) => messages.push(part.clone()),
                _ => return None,
            }
        }
        for forgotten in payload.get("forget").and_then(Value::as_array).into_iter().flatten() {
            let _ = self.take(forgotten.as_str()?);
        }
        let mut event = payload.get("event")?.clone();
        *list_mut(&mut event)? = Value::Array(messages.clone());
        if !carries_conversation(&event) {
            return None;
        }
        self.chats.push_back((state.to_string(), messages));
        while self.chats.len() > RECEIVED_CHATS_LIMIT {
            self.chats.pop_front();
        }
        Some(event)
    }

    fn take(&mut self, state: &str) -> Option<Vec<Value>> {
        let at = self.chats.iter().position(|(known, _)| known == state)?;
        self.chats.remove(at).map(|(_, messages)| messages)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(id: usize, text: &str) -> Value {
        json!({ "id": format!("m{id}"), "turnId": "t1", "author": "assistant", "text": text, "status": "completed" })
    }

    fn conversation(agent: &str, revision: usize, messages: Vec<Value>) -> Value {
        json!({ "type": "conversation", "snapshot": { "agentId": agent, "threadId": "th1", "activeTurnId": null,
            "revision": revision, "messages": messages } })
    }

    fn long(from: usize, to: usize) -> Vec<Value> {
        (from..to).map(|id| message(id, &"word ".repeat(300))).collect()
    }

    #[test]
    fn a_client_reads_the_same_conversations_from_the_changes() {
        let mut sent = SentConversations::default();
        let mut received = ReceivedConversations::default();
        let mut changed = long(1, 101);
        changed[99] = message(100, "done");
        let mut without = changed.clone();
        without.remove(40);
        let mut turned = without.clone();
        turned.swap(3, 60);
        let task = json!({ "type": "agent-task-conversation", "taskId": "a", "snapshot": { "agentId": "a", "messages": long(5, 9) } });
        for event in [
            conversation("a", 1, long(0, 100)),
            conversation("a", 2, long(1, 101)),
            conversation("b", 1, long(0, 3)),
            task.clone(),
            conversation("a", 3, changed),
            conversation("a", 4, without),
            conversation("a", 5, turned),
            conversation("a", 5, vec![]),
            task,
            conversation("a", 6, long(0, 100)),
        ] {
            let changes = sent.changes(&event).unwrap();
            assert_eq!(received.read(&changes), Received::Event(event));
        }
    }

    #[test]
    fn a_new_message_costs_only_that_message() {
        let mut sent = SentConversations::default();
        let first = stringify(&sent.changes(&conversation("a", 1, long(0, 100))).unwrap()).len();
        let next = sent.changes(&conversation("a", 2, long(1, 101))).unwrap();
        assert_eq!(next["messages"], json!([[1, 99], long(100, 101)[0]]));
        assert!(first > 150_000 && stringify(&next).len() < 2_200, "{first} {}", stringify(&next).len());
    }

    #[test]
    fn a_new_answer_sends_one_agent_and_not_the_whole_list() {
        let mut sent = SentConversations::default();
        let mut received = ReceivedConversations::default();
        let list = |preview: &str| {
            let agent = |id: usize| {
                let preview = if id == 7 { preview } else { "old" };
                json!({ "id": format!("a{id}"), "name": "Agent", "preview": preview, "instructions": "x".repeat(1_400) })
            };
            json!({ "type": "agents-changed", "agents": (0..30).map(agent).collect::<Vec<_>>() })
        };
        let mut sizes = Vec::new();
        for event in [list("one"), list("two"), list("two")] {
            let changes = sent.changes(&event).unwrap();
            sizes.push(stringify(&changes).len());
            assert_eq!(received.read(&changes), Received::Event(event));
        }
        assert!(sizes[0] > 40_000 && sizes[1] < 1_800 && sizes[2] < 200, "{sizes:?}");
    }

    #[test]
    fn a_client_that_missed_a_state_notices_it() {
        let mut sent = SentConversations::default();
        let mut received = ReceivedConversations::default();
        let first = sent.changes(&conversation("a", 1, long(0, 3))).unwrap();
        let missed = sent.changes(&conversation("a", 2, long(0, 4))).unwrap();
        let next = sent.changes(&conversation("a", 3, long(0, 5))).unwrap();
        assert!(matches!(received.read(&first), Received::Event(_)));
        assert_eq!(received.read(&next), Received::Lost);
        assert_eq!(ReceivedConversations::default().read(&missed), Received::Lost);
        sent.clear();
        let whole = conversation("a", 4, long(0, 6));
        assert_eq!(received.read(&sent.changes(&whole).unwrap()), Received::Event(whole));
    }

    #[test]
    fn both_sides_forget_the_oldest_chats() {
        let mut sent = SentConversations::default();
        let mut received = ReceivedConversations::default();
        for round in 0..3 {
            for agent in 0..SENT_CHATS_LIMIT + 10 {
                let event = conversation(&format!("a{agent}"), round, long(round, round + 2));
                assert_eq!(received.read(&sent.changes(&event).unwrap()), Received::Event(event));
                assert!(received.chats.len() <= SENT_CHATS_LIMIT);
            }
        }
        let large = |id| vec![message(id, &"x".repeat(SENT_BYTES_LIMIT))];
        assert!(matches!(received.read(&sent.changes(&conversation("b", 1, large(1))).unwrap()), Received::Event(_)));
        assert_eq!((sent.chats.len(), received.chats.len()), (1, 1));
    }

    #[test]
    fn other_events_and_bad_changes_are_told_apart() {
        let mut sent = SentConversations::default();
        let mut received = ReceivedConversations::default();
        let delta = json!({ "type": "conversation-delta", "agentId": "a", "delta": "x" });
        assert_eq!(sent.changes(&delta), None);
        assert_eq!(received.read(&delta), Received::Other);
        let mut far = sent.changes(&conversation("a", 1, long(0, 2))).unwrap();
        far["messages"] = json!([[0, 1]]);
        assert_eq!(received.read(&far), Received::Lost);
        far["messages"] = json!([[u64::MAX, u64::MAX]]);
        assert_eq!(received.read(&far), Received::Lost);
    }
}
