//! State-machine tests of `ConversationRuntime` with an in-memory store (hand-written expectations from the TS rules;
//! not yet replayed against a recording, see status/p4-runtime.md).
use codebot_runtime::conversation_runtime::*;
use codebot_runtime::snapshot_cache::{DEFAULT_LIMITS, Limits};
use codebot_runtime::turn_lifecycle::TextPiece;
use serde_json::{Value, json};
use std::collections::HashMap;

#[derive(Default)]
struct Store {
    thread: Option<String>,
    pages: HashMap<String, Vec<Value>>,
    persisted: Vec<Value>,
    streamed: Vec<Value>,
    reads: usize,
    deleted: Vec<String>,
    stored_sigs: HashMap<String, String>,
    revision: i64,
    tx: bool,
    tx_log: Vec<&'static str>,
    before: Vec<(String, usize)>,
}

impl ConversationStore for Store {
    fn messages_before(&mut self, _agent: &str, t: &str, id: &str, count: usize) -> Res<Option<Vec<Value>>> {
        self.before.push((id.to_string(), count));
        let stored = self.pages.get(t).cloned().unwrap_or_default();
        let Some(at) = stored.iter().position(|m| m["id"] == id) else { return Ok(None) };
        Ok(Some(stored[at.saturating_sub(count)..at].to_vec()))
    }
    fn agent(&mut self, _id: &str) -> Option<AgentThreadInfo> {
        Some(AgentThreadInfo { thread_id: self.thread.clone(), updated_at: "t0".into() })
    }
    fn owns_thread(&mut self, t: &str) -> bool {
        self.thread.as_deref() == Some(t)
    }
    fn ensure_thread_id_now(&mut self, _id: &str) -> Res<String> {
        Ok(self.thread.get_or_insert_with(|| "th-1".into()).clone())
    }
    fn restore_thread_identity(&mut self, _id: &str, t: Option<&str>, _u: &str) -> Res<()> {
        self.thread = t.map(str::to_string);
        Ok(())
    }
    fn read_conversation_page_latest(&mut self, agent: &str, t: Option<&str>, _l: usize) -> Res<Value> {
        self.reads += 1;
        let msgs = t.and_then(|t| self.pages.get(t)).cloned().unwrap_or_default();
        Ok(json!({"agentId": agent, "threadId": t, "activeTurnId": null, "revision": self.revision, "messages": msgs}))
    }
    fn deleted_conversation_message_ids(&mut self, _t: &str) -> Res<Vec<String>> {
        Ok(self.deleted.clone())
    }
    fn changed_conversation_messages(&mut self, _t: &str, ms: &[Value]) -> Res<Vec<Value>> {
        Ok(ms.iter().filter(|m| self.stored_sigs.get(m["id"].as_str().unwrap()).map(String::as_str) != Some(&m.to_string())).cloned().collect())
    }
    fn persist_conversation_changes(&mut self, input: &Value) -> Res<i64> {
        self.revision += 1;
        for m in input["changedMessages"].as_array().unwrap() {
            self.stored_sigs.insert(m["id"].as_str().unwrap().into(), m.to_string());
        }
        self.persisted.push(input.clone());
        Ok(self.revision)
    }
    fn persist_streaming_message(&mut self, input: &Value) -> Res<i64> {
        self.revision += 1;
        self.streamed.push(input.clone());
        Ok(self.revision)
    }
    fn in_transaction(&mut self) -> bool {
        self.tx
    }
    fn begin_transaction(&mut self, nested: bool) -> Res<()> {
        if nested {
            return Ok(());
        }
        self.tx = true;
        self.tx_log.push("begin");
        Ok(())
    }
    fn commit_transaction(&mut self, nested: bool) -> Res<()> {
        if nested {
            return Ok(());
        }
        self.tx = false;
        self.tx_log.push("commit");
        Ok(())
    }
    fn rollback_transaction(&mut self, nested: bool) {
        if nested {
            return;
        }
        self.tx = false;
        self.tx_log.push("rollback");
    }
}

fn msg(id: &str, text: &str) -> Value {
    json!({"id": id, "role": "assistant", "text": text, "createdAt": "2026-01-01T00:00:00.000Z", "status": "completed"})
}

fn runtime() -> ConversationRuntime<Store> {
    let mut store = Store { thread: Some("th-1".into()), ..Default::default() };
    store.pages.insert("th-1".into(), vec![msg("a", "one")]);
    ConversationRuntime::new(store, DEFAULT_LIMITS)
}

#[test]
fn ensure_snapshot_reads_once_then_uses_cache() {
    let mut rt = runtime();
    let s = rt.ensure_snapshot("ag", Some("th-1")).unwrap();
    assert_eq!(s["messages"].as_array().unwrap().len(), 1);
    rt.ensure_snapshot("ag", Some("th-1")).unwrap();
    assert_eq!(rt.store.reads, 1);
}

#[test]
fn a_save_of_streamed_text_copies_only_its_own_message() {
    let mut rt = runtime();
    let whole = rt.ensure_snapshot("ag", Some("th-1")).unwrap();
    let target = Target::Agent("ag".into());
    rt.edit_snapshot(&target, |snapshot| snapshot["messages"].as_array_mut().unwrap().push(msg("b", "two")));
    let part = rt.snapshot_of_message("ag", "th-1", "b").unwrap();
    assert_eq!(part["messages"], json!([msg("b", "two")]));
    for key in ["agentId", "threadId", "activeTurnId", "revision"] {
        assert_eq!(part[key], whole[key]);
    }
    assert_eq!(rt.ensure_snapshot("ag", Some("th-1")).unwrap()["messages"].as_array().unwrap().len(), 2);
    assert_eq!(rt.store.reads, 1);
    let mut empty = runtime();
    assert_eq!(empty.snapshot_of_message("ag", "th-1", "a").unwrap()["messages"], json!([msg("a", "one")]));
}

#[test]
fn emit_persists_only_changed_messages_and_skips_unchanged_chat() {
    let mut rt = runtime();
    rt.ensure_snapshot("ag", Some("th-1")).unwrap();
    let t = Target::Agent("ag".into());
    rt.edit_snapshot(&t, |s| s["messages"].as_array_mut().unwrap().push(msg("b", "two")));
    rt.emit_conversation(&t, None, None).unwrap();
    let changed: Vec<&str> = rt.store.persisted[0]["changedMessages"].as_array().unwrap().iter().map(|m| m["id"].as_str().unwrap()).collect();
    assert!(changed.contains(&"b"));
    assert_eq!(rt.take_events().len(), 1);
    rt.emit_conversation(&t, None, None).unwrap();
    assert_eq!(rt.store.persisted.len(), 1, "unchanged chat is not written again");
    assert!(rt.take_events().is_empty(), "unchanged chat is not published again");
    rt.edit_snapshot(&t, |s| s["messages"].as_array_mut().unwrap().retain(|m| m["id"] != "a"));
    rt.emit_conversation(&t, None, None).unwrap();
    assert_eq!(rt.store.persisted[1]["removedMessageIds"], json!(["a"]));
}

/// The messages of the events since the last call, as ids.
fn sent(rt: &mut ConversationRuntime<Store>) -> Vec<Vec<String>> {
    let events = rt.take_events();
    events.iter().map(|event| ids(&event["snapshot"]["messages"]).into_iter().map(str::to_string).collect()).collect()
}

#[test]
fn a_chat_goes_out_whole_or_with_as_many_messages_as_the_limit() {
    let mut rt = runtime();
    let limit = DEFAULT_LIMITS.message_limit;
    let stored: Vec<Value> = (0..limit + 20).map(|n| msg(&format!("m{n:03}"), "text")).collect();
    rt.store.pages.insert("th-1".into(), stored.clone());
    rt.set_snapshot("ag", &json!({"agentId": "ag", "threadId": "th-1", "activeTurnId": null, "revision": 1, "messages": &stored[limit + 17..]}));
    let t = Target::Agent("ag".into());

    rt.edit_snapshot(&t, |s| s["messages"].as_array_mut().unwrap().push(msg("new", "a new one")));
    rt.emit_conversation(&t, None, None).unwrap();
    let out = sent(&mut rt);
    assert_eq!(out.len(), 1);
    assert_eq!((out[0].len(), out[0][0].as_str(), out[0][limit - 1].as_str()), (limit, "m021", "new"));
    assert_eq!(ids(&rt.store.persisted[0]["changedMessages"]), ["new"], "the older messages are not saved again");
    assert_eq!(rt.store.persisted[0]["removedMessageIds"], json!([]));

    rt.store.pages.insert("th-1".into(), stored[..3].to_vec());
    rt.set_snapshot("ag", &json!({"agentId": "ag", "threadId": "th-1", "activeTurnId": null, "revision": 2, "messages": &stored[..3]}));
    rt.store.before.clear();
    for n in 0..3 {
        rt.edit_snapshot(&t, |s| s["messages"].as_array_mut().unwrap().push(msg(&format!("more-{n}"), "more")));
        rt.emit_conversation(&t, None, None).unwrap();
    }
    assert_eq!(sent(&mut rt).last().unwrap().len(), 6);
    assert_eq!(rt.store.before.len(), 1, "a short chat that is whole is looked up one time");
}

#[test]
fn older_messages_go_out_within_the_byte_limit_and_the_event_says_when_some_are_missing() {
    let stored = ["a", "b", "c"].map(|id| msg(id, &"x".repeat(1_000)));
    let sent_with = |snapshot_bytes: usize| {
        let mut store = Store { thread: Some("th-1".into()), ..Default::default() };
        store.pages.insert("th-1".into(), stored.to_vec());
        let mut rt = ConversationRuntime::new(store, Limits { snapshot_bytes, ..DEFAULT_LIMITS });
        rt.set_snapshot("ag", &json!({"agentId": "ag", "threadId": "th-1", "activeTurnId": null, "revision": 1, "messages": [stored[2]]}));
        for n in 0..2 {
            let new = msg(&format!("new-{n}"), "short");
            rt.edit_snapshot(&Target::Agent("ag".into()), |s| s["messages"].as_array_mut().unwrap().push(new));
            rt.emit_conversation(&Target::Agent("ag".into()), None, None).unwrap();
        }
        let snapshot = rt.take_events().pop().unwrap()["snapshot"].take();
        (ids(&snapshot["messages"]).join(" "), snapshot["hasOlder"].as_bool(), rt.store.before.len())
    };

    assert_eq!(sent_with(100_000), ("a b c new-0 new-1".to_string(), None, 2));
    assert_eq!(sent_with(3_000), ("b c new-0 new-1".to_string(), Some(true), 2));
    assert_eq!(sent_with(2_000), ("c new-0 new-1".to_string(), Some(true), 1));
}

#[test]
fn an_old_message_that_still_waits_does_not_hide_the_missing_messages_after_it() {
    let names = |from: usize, to: usize| (from..to).map(|n| format!("m{n:03}")).chain(["new-0".into(), "new-1".into()]).collect::<Vec<String>>();
    let sent_with = |stored: usize, snapshot_bytes: usize| {
        let mut chat: Vec<Value> = (0..stored).map(|n| msg(&format!("m{n:03}"), &"x".repeat(1_000))).collect();
        chat[10]["exchange"] = json!({ "direction": "outgoing", "deliveries": [{ "status": "queued" }] });
        let mut store = Store { thread: Some("th-1".into()), ..Default::default() };
        store.pages.insert("th-1".into(), chat.clone());
        chat[10]["text"] = json!("changed");
        let mut rt = ConversationRuntime::new(store, Limits { snapshot_bytes, ..DEFAULT_LIMITS });
        let live = [&chat[10..11], &chat[stored - 40..]].concat();
        rt.set_snapshot("ag", &json!({"agentId": "ag", "threadId": "th-1", "activeTurnId": null, "revision": 1, "messages": live}));
        for n in 0..2 {
            let new = msg(&format!("new-{n}"), "short");
            rt.edit_snapshot(&Target::Agent("ag".into()), |s| s["messages"].as_array_mut().unwrap().push(new));
            rt.emit_conversation(&Target::Agent("ag".into()), None, None).unwrap();
        }
        let snapshot = rt.take_events().pop().unwrap()["snapshot"].take();
        let sent: Vec<String> = ids(&snapshot["messages"]).into_iter().map(str::to_string).collect();
        (sent, snapshot, rt.store.before.len())
    };

    let (sent, snapshot, _) = sent_with(90, 1_000_000);
    assert_eq!((sent, snapshot["hasOlder"].as_bool()), (names(0, 90), None), "a short chat goes out whole");
    assert_eq!(snapshot["messages"][10]["text"], "changed");
    let (sent, ..) = sent_with(300, 1_000_000);
    assert_eq!(sent, [vec!["m010".to_string()], names(202, 300)].concat(), "the newest hundred have no gap");
    let (sent, snapshot, _) = sent_with(300, 50_000);
    assert_eq!((sent, snapshot["hasOlder"].as_bool()), (names(256, 300), Some(true)), "some of the large messages fit");
    let (sent, snapshot, lookups) = sent_with(300, 45_000);
    assert_eq!((sent, snapshot["hasOlder"].as_bool(), lookups), (names(260, 300), Some(true), 1), "no large message fits");
}

#[test]
fn turn_end_event_publishes_even_when_unchanged() {
    let mut rt = runtime();
    rt.ensure_snapshot("ag", Some("th-1")).unwrap();
    let t = Target::Agent("ag".into());
    rt.emit_conversation(&t, None, None).unwrap();
    rt.take_events();
    rt.emit_conversation(&t, Some("turn.completed"), None).unwrap();
    assert_eq!(rt.take_events().len(), 1);
}

#[test]
fn forget_deleted_message_removes_it_and_keeps_it_out() {
    let mut rt = runtime();
    rt.ensure_snapshot("ag", Some("th-1")).unwrap();
    let s = rt.forget_deleted_message("ag", "th-1", "a", 9).unwrap().unwrap();
    assert!(s["messages"].as_array().unwrap().is_empty());
    assert_eq!(s["revision"], 9);
}

#[test]
fn forget_agent_drops_state_and_reload_reads_storage() {
    let mut rt = runtime();
    rt.ensure_snapshot("ag", Some("th-1")).unwrap();
    rt.forget_agent("ag");
    assert!(rt.loaded_snapshot("ag").is_none());
    rt.ensure_snapshot("ag", Some("th-1")).unwrap();
    assert_eq!(rt.store.reads, 2);
}

#[test]
fn forgotten_thread_is_never_registered_or_emitted() {
    let mut rt = runtime();
    rt.register_execution_thread("ag", "side-1").unwrap();
    assert!(rt.is_execution_thread(Some("side-1")));
    rt.forget_execution_thread("side-1");
    rt.register_execution_thread("ag", "side-1").unwrap();
    assert!(!rt.is_execution_thread(Some("side-1")));
    let mut snap = json!({"agentId": "ag", "threadId": "side-1", "activeTurnId": null, "revision": 0, "messages": []});
    rt.emit_detached(&mut snap, None, None).unwrap();
    assert!(rt.take_events().is_empty());
}

#[test]
fn transaction_commit_and_rollback() {
    let mut rt = runtime();
    let tx = rt.begin_transaction("ag", None).unwrap();
    assert_eq!(tx.thread_id, "th-1");
    rt.end_transaction(tx, true).unwrap();
    assert_eq!(rt.store.tx_log, ["begin", "commit"]);
    assert_eq!(rt.take_events().len(), 1);
    let tx = rt.begin_transaction("ag", None).unwrap();
    rt.end_transaction(tx, false).unwrap();
    assert_eq!(rt.store.tx_log, ["begin", "commit", "begin", "rollback"]);
    assert!(rt.take_events().is_empty());
}

#[test]
fn work_that_stops_in_the_middle_leaves_no_open_transaction() {
    let mut rt = runtime();
    let outer = rt.begin_transaction("ag", None).unwrap();
    let inner = rt.begin_transaction("ag", None).unwrap();
    drop((outer, inner));
    rt.roll_back_open_transactions();
    assert_eq!(rt.store.tx_log, ["begin", "rollback"]);
    let tx = rt.begin_transaction("ag", None).unwrap();
    rt.end_transaction(tx, true).unwrap();
    assert_eq!(rt.store.tx_log, ["begin", "rollback", "begin", "commit"]);
}

fn ids(messages: &Value) -> Vec<&str> {
    messages.as_array().unwrap().iter().map(|m| m["id"].as_str().unwrap()).collect()
}

#[test]
fn what_another_part_stores_between_a_change_and_its_emit_does_not_hide_the_change() {
    let t = Target::Agent("ag".into());
    let transaction = |rt: &mut ConversationRuntime<Store>| {
        let mut tx = rt.begin_transaction("ag", None).unwrap();
        tx.snapshot["messages"].as_array_mut().unwrap().push(msg("line", "a line of the app"));
        rt.end_transaction(tx, true).unwrap();
    };
    let same_snapshot = |rt: &mut ConversationRuntime<Store>| {
        let live = rt.loaded_snapshot("ag").cloned().unwrap();
        rt.set_snapshot("ag", &live);
    };
    let deleted = |rt: &mut ConversationRuntime<Store>| {
        rt.forget_deleted_message("ag", "th-1", "other", 9).unwrap();
    };
    let others: [&dyn Fn(&mut ConversationRuntime<Store>); 3] = [&transaction, &same_snapshot, &deleted];
    for other in others {
        let mut rt = runtime();
        rt.store.pages.insert("th-1".into(), vec![msg("a", "one"), msg("plan", "an old plan")]);
        rt.ensure_snapshot("ag", Some("th-1")).unwrap();
        rt.edit_snapshot(&t, |s| {
            s["activeTurnId"] = json!("turn-1");
            let messages = s["messages"].as_array_mut().unwrap();
            messages.retain(|m| m["id"] != "plan");
            messages.push(msg("b", "the answer"));
        });
        assert_eq!(rt.unsaved("ag"), Some(vec!["plan".to_string()]));
        other(&mut rt);
        assert_eq!(rt.unsaved("ag"), Some(vec!["plan".to_string()]));
        rt.emit_conversation(&t, None, None).unwrap();
        let saved = rt.store.persisted.last().expect("the change is saved");
        assert_eq!(ids(&saved["changedMessages"]), ["b"]);
        assert_eq!(saved["removedMessageIds"], json!(["plan"]));
        assert_eq!(saved["activeTurnId"], "turn-1");
        assert_eq!(rt.unsaved("ag"), None);
    }
}

#[test]
fn streamed_text_goes_into_the_live_chat_and_the_next_emit_saves_it() {
    let mut rt = runtime();
    let piece = |id, text| TextPiece { message_id: id, text, reasoning: false, new_part: false };
    assert_eq!(rt.append_text("ag", "th-1", &piece("a", " two")), None, "the chat is not loaded");
    rt.ensure_snapshot("ag", Some("th-1")).unwrap();
    assert_eq!(rt.append_text("ag", "another thread", &piece("a", " two")), None);
    let message = rt.append_text("ag", "th-1", &piece("a", " two")).unwrap();
    assert_eq!((message.commentary, message.created_at), (false, json!("2026-01-01T00:00:00.000Z")));
    rt.register_task_thread("ag", "task").unwrap();
    rt.edit_snapshot(&Target::Execution("task".into()), |s| s["messages"].as_array_mut().unwrap().push(msg("b", "in a task")));
    assert!(rt.append_text("ag", "task", &piece("b", " thread")).is_some());
    assert_eq!(rt.loaded_execution_snapshot("task").unwrap()["messages"][0]["text"], "in a task thread");
    assert_eq!(rt.unsaved("ag"), Some(vec![]));
    rt.emit_conversation(&Target::Agent("ag".into()), None, None).unwrap();
    let saved = &rt.store.persisted.last().unwrap()["changedMessages"];
    assert_eq!((&saved[0]["text"], &saved[0]["status"]), (&json!("one two"), &json!("streaming")));
}

#[test]
fn the_working_chats_are_listed_without_their_messages() {
    let mut rt = runtime();
    rt.ensure_snapshot("ag", Some("th-1")).unwrap();
    assert_eq!(rt.any_working_snapshot("ag"), None);
    rt.register_task_thread("ag", "task").unwrap();
    rt.register_channel_thread("ag", "channel-thread", "channel").unwrap();
    for (target, turn) in [(Target::Agent("ag".into()), "main-turn"), (Target::Execution("task".into()), "task-turn"), (Target::Execution("channel-thread".into()), "channel-turn")] {
        rt.edit_snapshot(&target, |s| s["activeTurnId"] = json!(turn));
    }
    let heads = rt.active_snapshots();
    assert!(heads.iter().all(|(agent, head)| agent == "ag" && head.get("messages").is_none() && head.get("revision").is_some()), "{heads:?}");
    let place = |head: &Value| (head["threadId"].as_str().unwrap().to_string(), head["activeTurnId"].as_str().unwrap().to_string());
    let of = |thread: &str, turn: &str| (thread.to_string(), turn.to_string());
    assert_eq!(heads.iter().map(|(_, head)| place(head)).collect::<Vec<_>>(), [of("th-1", "main-turn"), of("task", "task-turn"), of("channel-thread", "channel-turn")]);
    assert_eq!(rt.working_snapshot("ag").as_ref().map(place), Some(of("th-1", "main-turn")));
    assert_eq!(rt.working_task_snapshots("ag").iter().map(place).collect::<Vec<_>>(), [of("task", "task-turn")]);
    assert_eq!(rt.working_channel_snapshots("ag").iter().map(place).collect::<Vec<_>>(), [of("channel-thread", "channel-turn")]);
    assert_eq!(rt.head_with_turn("ag", "task-turn").as_ref().map(place), Some(of("task", "task-turn")));
    assert_eq!((rt.working_snapshot("other"), rt.head_with_turn("ag", "old-turn")), (None, None));
    let whole = rt.snapshot_with_turn("ag", "main-turn").unwrap();
    assert_eq!(ids(&whole["messages"]), ["a"]);
}

#[test]
fn a_chat_with_unsaved_changes_is_not_read_again_from_the_store() {
    let mut rt = runtime();
    rt.ensure_snapshot("ag", Some("th-1")).unwrap();
    rt.edit_snapshot(&Target::Agent("ag".into()), |s| s["messages"].as_array_mut().unwrap().push(msg("b", "the answer")));
    let again = rt.ensure_snapshot("ag", Some("the thread of the provider")).unwrap();
    assert_eq!(ids(&again["messages"]), ["a", "b"]);
    assert_eq!(rt.store.reads, 1);
    rt.emit_conversation(&Target::Agent("ag".into()), None, None).unwrap();
    rt.ensure_snapshot("ag", Some("the thread of the provider")).unwrap();
    assert_eq!(rt.store.reads, 2);
}

#[test]
fn the_thread_of_the_provider_is_the_live_chat_with_the_messages_that_no_page_has() {
    let mut rt = runtime();
    rt.ensure_snapshot("ag", Some("th-1")).unwrap();
    rt.registry.bind_thread("the thread of the provider", "ag", Some("th-1"));
    rt.edit_snapshot(&Target::Agent("ag".into()), |s| s["messages"].as_array_mut().unwrap().push(msg("welcome", "hello")));
    rt.emit_conversation(&Target::Agent("ag".into()), None, None).unwrap();
    let again = rt.ensure_snapshot("ag", Some("the thread of the provider")).unwrap();
    assert_eq!(ids(&again["messages"]), ["a", "welcome"]);
    assert_eq!(rt.store.reads, 1);
    assert_eq!(rt.loaded_target("ag", "the thread of the provider"), Some(Target::Agent("ag".into())));
}

#[test]
fn nested_transaction_commit_effects_wait_for_the_outer_one() {
    let mut rt = runtime();
    let outer = rt.begin_transaction("ag", None).unwrap();
    let inner = rt.begin_transaction("ag", None).unwrap();
    rt.end_transaction(inner, true).unwrap();
    assert!(rt.take_events().is_empty(), "nothing is published before the outer commit");
    assert_eq!(rt.store.tx_log, ["begin"]);
    rt.end_transaction(outer, true).unwrap();
    assert_eq!(rt.store.tx_log, ["begin", "commit"]);
    assert_eq!(rt.take_events().len(), 2, "the queued inner publish, then the outer one");
}

#[test]
fn nested_commit_is_dropped_when_the_outer_transaction_rolls_back() {
    let mut rt = runtime();
    let outer = rt.begin_transaction("ag", None).unwrap();
    let inner = rt.begin_transaction("ag", None).unwrap();
    rt.end_transaction(inner, true).unwrap();
    rt.end_transaction(outer, false).unwrap();
    assert_eq!(rt.store.tx_log, ["begin", "rollback"]);
    assert!(rt.take_events().is_empty());
}
