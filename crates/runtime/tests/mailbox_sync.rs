//! Replays `tests/fixtures/mailbox-sync.json`: the real `MailboxSync` (syncDeliveryMessage, syncMailboxMessages,
//! refreshQueuePositions, reconcilePersistedMailboxMessages, queueSnapshot, emitQueue, retryDeliveryReconciliation) with
//! logging fakes. The fake ports answer from the recorded calls in order and the whole call log, the edited snapshots
//! and the world the fakes hold afterwards must equal the TS ones.
use codebot_runtime::mailbox_sync::{MailboxSync, MailboxSyncPorts};
use codebot_runtime::redaction::Redactor;
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};

struct Fake {
    returns: HashMap<String, VecDeque<Value>>,
    /// The ids of the `getDelivery` calls that are recorded. The TS did not ask for an open message that its list does
    /// not have; the answer to such a question is that the mailbox does not have it, and the log does not get it.
    asked: VecDeque<String>,
    log: Vec<Value>,
    world: Vec<(String, Value)>,
}

impl Fake {
    fn pop(&mut self, kind: &str) -> Value {
        self.returns
            .get_mut(kind)
            .and_then(VecDeque::pop_front)
            .unwrap_or_else(|| panic!("unexpected call {kind}"))
    }
    /// A call the TS recorded with its return value: pops the recorded one and logs the call.
    fn call(&mut self, kind: &str, mut fields: Value) -> Value {
        let ret = self.pop(kind);
        fields["k"] = json!(kind);
        fields["ret"] = ret.clone();
        self.log.push(fields);
        ret
    }
    fn note(&mut self, kind: &str, mut fields: Value) {
        fields["k"] = json!(kind);
        self.log.push(fields);
    }
    fn live(&mut self, kind: &str, agent_id: &str) -> Option<Value> {
        let recorded = self.call(kind, json!({ "agentId": agent_id }));
        if recorded.is_null() {
            return None;
        }
        let held = self
            .world
            .iter()
            .find(|(id, _)| id == agent_id)
            .map(|(_, s)| s.clone());
        assert_eq!(
            held.as_ref(),
            Some(&recorded),
            "{kind}: the world snapshot is the recorded one"
        );
        held
    }
    fn put(&mut self, snapshot: &Value) {
        let agent = snapshot["agentId"].as_str().unwrap_or("").to_string();
        if let Some(entry) = self.world.iter_mut().find(|(id, _)| *id == agent) {
            entry.1 = snapshot.clone();
        }
    }
}

fn strings(v: Value) -> Vec<String> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|s| s.as_str().unwrap().to_string())
        .collect()
}

fn list(v: Value) -> Vec<Value> {
    v.as_array().unwrap().clone()
}

impl MailboxSyncPorts for Fake {
    fn get_delivery(&mut self, id: &str) -> Option<Value> {
        self.asked.pop_front_if(|asked| asked == id)?;
        Some(self.call("getDelivery", json!({ "id": id }))).filter(|v| !v.is_null())
    }
    fn conversation_messages(
        &mut self,
        agent_id: &str,
        from_created_at: Option<&str>,
    ) -> Vec<Value> {
        list(self.call(
            "conversationMessages",
            json!({ "agentId": agent_id, "fromCreatedAt": from_created_at }),
        ))
    }
    fn reactions_for(&mut self, agent_id: &str) -> Value {
        self.call("reactionsFor", json!({ "agentId": agent_id }))
    }
    fn outgoing_request_status(&mut self, delivery: &Value, expects_reply: bool) -> String {
        self.call(
            "outgoingRequestStatus",
            json!({ "delivery": delivery, "expectsReply": expects_reply }),
        )
        .as_str()
        .unwrap()
        .to_string()
    }
    fn queued_positions(&mut self) -> Value {
        self.call("queuedPositions", json!({}))
    }
    fn awaited_thread_requests(&mut self) -> Vec<Value> {
        list(self.call("awaitedThreadRequests", json!({})))
    }
    fn list_queue(&mut self, agent_id: &str) -> Value {
        self.call("listQueue", json!({ "agentId": agent_id }))
    }
    fn task_routine_deliveries(&mut self, agent_id: &str) -> Vec<Value> {
        list(self.call("taskRoutineDeliveries", json!({ "agentId": agent_id })))
    }
    fn sender_agent_ids_for_recipient(&mut self, agent_id: &str) -> Vec<String> {
        strings(self.call("senderAgentIdsForRecipient", json!({ "agentId": agent_id })))
    }
    fn mark_running(&mut self, delivery_id: &str, turn_id: &str) -> Result<(), String> {
        match self
            .call(
                "markRunning",
                json!({ "deliveryId": delivery_id, "turnId": turn_id }),
            )
            .as_str()
        {
            Some("ok") => Ok(()),
            _ => Err("mark failed".to_string()),
        }
    }
    fn deleted_conversation_message_ids(&mut self, thread_id: &str) -> Vec<String> {
        strings(self.call("deleted", json!({ "threadId": thread_id })))
    }
    fn read_conversation_page(&mut self, agent_id: &str, thread_id: &str) -> Value {
        self.call("readConversationPage", json!({ "agentId": agent_id, "threadId": thread_id, "cursor": { "type": "latest" }, "limit": 100 }))
    }
    fn changed_conversation_messages(&mut self, thread_id: &str, messages: &[Value]) -> Vec<Value> {
        list(self.call(
            "changedConversationMessages",
            json!({ "threadId": thread_id, "messages": messages }),
        ))
    }
    fn persist_conversation_changes(&mut self, input: &Value) {
        self.note("persist", json!({ "input": input }));
    }
    fn is_execution_thread(&mut self, thread_id: Option<&str>) -> bool {
        self.call("isExecutionThread", json!({ "threadId": thread_id }))
            .as_bool()
            .unwrap()
    }
    fn snapshot(&mut self, agent_id: &str) -> Option<Value> {
        self.live("snapshot", agent_id)
    }
    fn store_snapshot(&mut self, _agent_id: &str, snapshot: Value) {
        self.put(&snapshot);
    }
    fn snapshot_to_update(&mut self, agent_id: &str) -> Option<Value> {
        self.live("snapshotToUpdate", agent_id)
    }
    fn emit_conversation(&mut self, snapshot: &Value) {
        self.note("emitConversation", json!({ "snapshot": snapshot }));
        self.put(snapshot);
    }
    fn has_published_conversation(&mut self, agent_id: &str) -> bool {
        self.call("hasPublished", json!({ "agentId": agent_id }))
            .as_bool()
            .unwrap()
    }
    fn publish_conversation(&mut self, snapshot: &Value, signature: &str) {
        self.note("publishConversation", json!({ "snapshot": snapshot, "signature": if signature.is_empty() { "" } else { "<sig>" } }));
        self.put(snapshot);
    }
    fn has_snapshot_with_turn(&mut self, agent_id: &str, turn_id: &str) -> bool {
        self.call(
            "snapshotWithTurn",
            json!({ "agentId": agent_id, "turnId": turn_id }),
        )
        .as_bool()
        .unwrap()
    }
    fn reconcile_delivery(&mut self, delivery: &Value) -> bool {
        self.call("reconcileDelivery", json!({ "delivery": delivery }))
            .as_bool()
            .unwrap()
    }
    fn state_changed(&mut self, agent_id: &str) {
        self.note("stateChanged", json!({ "agentId": agent_id }));
    }
    fn emit(&mut self, event: &Value) {
        self.note("emit", json!({ "event": event }));
    }
    fn emit_error(&mut self, code: &str, error: &str, agent_id: Option<&str>) {
        self.note(
            "emitError",
            json!({ "code": code, "error": error, "agentId": agent_id }),
        );
    }
    fn queue_hold(&mut self, agent_id: &str) -> Option<Value> {
        Some(self.call("queueHold", json!({ "agentId": agent_id }))).filter(|v| !v.is_null())
    }
    fn thread_requests_changed(&mut self, agent_id: &str) {
        self.note("threadRequestsChanged", json!({ "agentId": agent_id }));
    }
}

#[test]
fn an_old_message_that_the_chat_still_shows_as_running_gets_its_present_state() {
    let answers = [
        ("isExecutionThread", json!(false)),
        ("conversationMessages", json!([])),
        ("deleted", json!([])),
        ("getDelivery", json!({ "delivery": { "id": "old", "status": "completed", "position": null, "text": "hello" } })),
        ("reactionsFor", json!({})),
    ];
    let returns = answers.map(|(call, answer)| (call.to_string(), VecDeque::from([answer])));
    let mut fake = Fake { returns: HashMap::from(returns), asked: VecDeque::from(["old".to_string()]), log: vec![], world: vec![] };
    let message = |id: &str, status: &str| {
        json!({ "id": id, "author": "user", "text": "hello", "createdAt": "2026-01-01T00:00:00.000Z", "delivery": { "id": id, "status": status, "position": null } })
    };
    let mut snapshot = json!({ "agentId": "ag", "threadId": "th-1", "messages": [message("old", "running"), message("other", "completed")] });
    MailboxSync::new().sync_mailbox_messages(&mut fake, &Redactor::new(), &mut snapshot, None);
    let marks: Vec<&Value> = snapshot["messages"].as_array().unwrap().iter().map(|m| &m["delivery"]).collect();
    assert_eq!(marks, [&json!({ "id": "old", "status": "completed", "position": null }), &json!({ "id": "other", "status": "completed", "position": null })]);
}

fn world_value(world: &[(String, Value)]) -> Value {
    Value::Array(world.iter().map(|(id, s)| json!([id, s])).collect())
}

#[test]
fn mailbox_sync_matches_ts() {
    let path = format!(
        "{}/tests/fixtures/mailbox-sync.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let all: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let redactor = Redactor::new();
    let mut seen: HashMap<String, usize> = HashMap::new();
    for (n, scenario) in all["scenarios"].as_array().unwrap().iter().enumerate() {
        let mut sync = MailboxSync::new();
        for (m, op) in scenario["ops"].as_array().unwrap().iter().enumerate() {
            let recorded = op["log"].as_array().unwrap();
            let mut returns: HashMap<String, VecDeque<Value>> = HashMap::new();
            for entry in recorded {
                if let Some(ret) = entry.get("ret") {
                    returns
                        .entry(entry["k"].as_str().unwrap().to_string())
                        .or_default()
                        .push_back(ret.clone());
                }
            }
            let asked = recorded.iter().filter(|entry| entry["k"] == "getDelivery").map(|entry| entry["id"].as_str().unwrap().to_string());
            let world = op["world"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| (e[0].as_str().unwrap().to_string(), e[1].clone()))
                .collect();
            let mut fake = Fake {
                returns,
                asked: asked.collect(),
                log: vec![],
                world,
            };
            let kind = op["kind"].as_str().unwrap();
            let input = &op["input"];
            let at = format!("scenario {n} op {m} ({kind})");
            let (after, result) = match kind {
                "syncDelivery" => {
                    let mut snapshot = input["snapshot"].clone();
                    sync.sync_delivery_message(
                        &mut fake,
                        &mut snapshot,
                        input["deliveryId"].as_str().unwrap(),
                    );
                    (snapshot, Value::Null)
                }
                "syncMessages" | "syncMessagesGiven" => {
                    let mut snapshot = input["snapshot"].clone();
                    let given = input["mailboxMessages"].as_array().cloned();
                    sync.sync_mailbox_messages(&mut fake, &redactor, &mut snapshot, given);
                    (snapshot, Value::Null)
                }
                "refreshPositions" => {
                    let mut messages = list(input["messages"].clone());
                    sync.refresh_queue_positions(&mut fake, &mut messages);
                    (Value::Array(messages), Value::Null)
                }
                "reconcile" => {
                    let agent = &input["agent"];
                    sync.reconcile_persisted_mailbox_messages(
                        &mut fake,
                        &redactor,
                        agent["id"].as_str().unwrap(),
                        agent["threadId"].as_str(),
                    );
                    (world_value(&fake.world), Value::Null)
                }
                "emitQueue" => {
                    sync.emit_queue(&mut fake, &redactor, input["agentId"].as_str().unwrap());
                    (world_value(&fake.world), Value::Null)
                }
                "queueSnapshot" => (
                    Value::Null,
                    sync.queue_snapshot(&mut fake, input["agentId"].as_str().unwrap()),
                ),
                "retry" => {
                    let ids = strings(input["deliveryIds"].clone());
                    sync.retry_delivery_reconciliation(
                        &mut fake,
                        &redactor,
                        input["agentId"].as_str().unwrap(),
                        input["turnId"].as_str(),
                        &ids,
                    );
                    (world_value(&fake.world), Value::Null)
                }
                other => panic!("unknown op {other}"),
            };
            assert_eq!(Value::Array(fake.log.clone()), op["log"], "{at}: calls");
            assert_eq!(after, op["after"], "{at}: edited state");
            assert_eq!(result, op["result"], "{at}: result");
            *seen.entry(kind.to_string()).or_default() += 1;
        }
    }
    for kind in [
        "syncDelivery",
        "syncMessages",
        "syncMessagesGiven",
        "refreshPositions",
        "reconcile",
        "emitQueue",
        "queueSnapshot",
        "retry",
    ] {
        assert!(
            seen.get(kind).copied().unwrap_or(0) > 5,
            "{kind} covered: {seen:?}"
        );
    }
}
