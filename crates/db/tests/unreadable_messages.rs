//! A stored message that this version cannot read stays in its row, and the rest of the chat works.
use codebot_db::agent_threads::AgentThreadStore;
use codebot_db::conversation_queries as queries;
use codebot_db::conversation_writer as writer;
use codebot_db::store::CodeBotDb;
use codebot_db::thread_messages as tm;
use codebot_db::thread_misc::read_agent_history;
use codebot_db::thread_replay::compact_next;
use codebot_db::thread_rewinds::{self as rewinds, NewRewind};
use codebot_db::unreadable_messages::{UNREADABLE_MESSAGE_ITEM_TYPE, is_unreadable_line};
use codebot_db::validators::is_conversation_message;
use serde_json::{Value, json};

const NOW: &str = "2026-12-24T18:00:00.000Z";
const DAMAGED: [&str; 3] = [r#"{"id":"r2","author":"assistant","source":"nobody","text":"text of r2"}"#, "{}", "[]"];

struct Chat {
    db: CodeBotDb,
    _folder: tempfile::TempDir,
}

fn message(id: &str, turn: &str, author: &str, second: u32) -> Value {
    json!({
        "id": id, "turnId": turn, "author": author, "source": author, "text": format!("text of {id}"), "status": "completed",
        "createdAt": format!("2026-12-24T17:00:{second:02}.000Z"),
    })
}

fn change(db: &CodeBotDb, thread: &str, messages: &[Value], name: &str) {
    let input = json!({
        "agentId": if thread == "t1" { "a1" } else { "a2" }, "threadId": thread, "activeTurnId": null, "changedMessages": messages,
        "eventType": "conversation.snapshot-updated", "commandId": format!("{thread}:{name}"), "activityId": format!("{thread}:{name}"),
        "now": NOW,
    });
    writer::persist_conversation_changes(db, &input).unwrap();
}

fn chat() -> Chat {
    let folder = tempfile::tempdir().unwrap();
    let db = CodeBotDb::open(folder.path()).unwrap();
    for (index, (agent, thread)) in [("a1", "t1"), ("a2", "t2")].into_iter().enumerate() {
        let record = json!({ "id": agent, "name": "Ada", "provider": "claude", "model": "haiku", "threadId": thread });
        let conn = db.connection();
        conn.execute(
            "INSERT INTO projection_agents (agent_id, thread_id, model, updated_at, sort_order, agent_json, last_event_sequence) VALUES (?, ?, 'haiku', ?, ?, ?, 0)",
            rusqlite::params![agent, thread, NOW, index as i64, record.to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO projection_threads (thread_id, agent_id, title, created_at, updated_at, last_event_sequence) VALUES (?, ?, '', ?, ?, 0)",
            [thread, agent, NOW, NOW],
        )
        .unwrap();
        let mut reply = message("u3", "turn-3", "user", 5);
        reply["replyToMessageId"] = json!("r2");
        let messages = [
            message("u1", "turn-1", "user", 1), message("r1", "turn-1", "assistant", 2),
            message("u2", "turn-2", "user", 3), message("r2", "turn-2", "assistant", 4),
            reply, message("r3", "turn-3", "assistant", 6),
        ];
        change(&db, thread, &messages, "seed");
    }
    Chat { db, _folder: folder }
}

fn damage(db: &CodeBotDb, id: &str, json: &str) {
    let changed = db.connection().execute("UPDATE projection_thread_messages SET message_json = ? WHERE thread_id = 't1' AND message_id = ?", [json, id]);
    assert_eq!(changed.unwrap(), 1);
}

type Row = (Option<String>, String, String, i64, String);

fn row(db: &CodeBotDb, id: &str) -> Option<Row> {
    let sql = "SELECT turn_id, author, status, ordinal, message_json FROM projection_thread_messages WHERE thread_id = 't1' AND message_id = ?";
    db.connection().prepare(sql).unwrap().query_map([id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?))).unwrap().next().map(Result::unwrap)
}

fn page(db: &CodeBotDb, limit: i64) -> Value {
    queries::read_conversation_page(db.connection(), "a1", Some("t1"), &json!({ "type": "latest" }), limit, &json!({})).unwrap()
}

fn ids(messages: &Value) -> Vec<&str> {
    messages.as_array().unwrap().iter().map(|message| message["id"].as_str().unwrap()).collect()
}

#[test]
fn the_chat_shows_a_line_in_the_place_of_the_message() {
    for json in DAMAGED {
        let chat = chat();
        let db = &chat.db;
        let good = page(db, 50);
        damage(db, "r2", json);
        let whole = queries::read_conversation(db.connection(), "a1", Some("t1")).unwrap();
        for messages in [&page(db, 50)["messages"], &whole["messages"]] {
            assert_eq!(ids(messages), ["u1", "r1", "u2", "r2", "u3", "r3"]);
            for (index, message) in messages.as_array().unwrap().iter().enumerate() {
                assert!(is_conversation_message(message), "{message}");
                assert_eq!(is_unreadable_line(message), index == 3);
                if index != 3 {
                    assert_eq!(message, &good["messages"][index]);
                }
            }
            let line = &messages[3];
            assert_eq!(line["itemType"], UNREADABLE_MESSAGE_ITEM_TYPE);
            assert_eq!((&line["turnId"], &line["createdAt"]), (&json!("turn-2"), &json!("2026-12-24T17:00:04.000Z")));
        }
        assert!(is_unreadable_line(&page(db, 2)["references"]["r2"]));

        tm::pin_thread_message(db.connection(), "t1", "r2", NOW, &json!({ "kind": "person" })).unwrap();
        let pins = tm::pinned_thread_messages(db.connection(), &["t1".into()], 10).unwrap();
        assert!(is_unreadable_line(&pins[0]["message"]));
        let one = queries::read_conversation_messages(db.connection(), "a1", Some("t1"), &["r2".into()]).unwrap();
        assert!(is_unreadable_line(&one[0]));
    }
}

#[test]
fn the_other_reads_leave_the_message_out() {
    let chat = chat();
    let db = &chat.db;
    let conn = db.connection();
    let latest = |id: &str| {
        let runtime = queries::read_conversation_runtime(conn, "a1", Some("t1")).unwrap();
        assert_eq!(runtime["latestMessage"]["id"].as_str().unwrap_or(""), id);
    };
    latest("r3");
    damage(db, "r3", r#"{"id":"r3","author":"assistant","source":"nobody","text":"text of r3"}"#);
    latest("r2");
    damage(db, "r2", r#"{"id":"r2","author":"assistant","text":"text of r2"}"#);
    latest("r1");

    let search = queries::search_conversation_messages(conn, "text of", Some("a1"), None, 3, false).unwrap();
    assert_eq!(search["results"].as_array().unwrap().iter().map(|hit| hit["message"]["id"].as_str().unwrap()).collect::<Vec<_>>(), ["u3"]);
    let next = search["nextCursor"].as_str();
    let search = queries::search_conversation_messages(conn, "text of", Some("a1"), next, 10, false).unwrap();
    assert_eq!(search["results"].as_array().unwrap().iter().map(|hit| hit["message"]["id"].as_str().unwrap()).collect::<Vec<_>>(), ["u2", "r1", "u1"]);
    assert_eq!(search["nextCursor"], Value::Null);
    let of = |agents: &[&str]| {
        let agents: Vec<String> = agents.iter().map(|id| id.to_string()).collect();
        queries::search_messages_of_agents(conn, "text of", None, Some(&agents), None, 1, false).unwrap()
    };
    assert_eq!(of(&["a1", "a2"])["total"], queries::search_conversation_messages(conn, "text of", None, None, 1, false).unwrap()["total"]);
    let second = of(&["a2"]);
    assert_eq!((&second["total"], &second["results"][0]["agentId"]), (&json!(6), &json!("a2")));
    assert_eq!(of(&["a1"])["total"], queries::search_conversation_messages(conn, "text of", Some("a1"), None, 1, false).unwrap()["total"]);
    assert_eq!(of(&["a3"]), json!({ "results": [], "total": 0, "nextCursor": null }));
    assert_eq!(of(&[]), json!({ "results": [], "total": 0, "nextCursor": null }));
    let files = queries::search_files_of_agents(conn, "", Some(&["a2".to_string()]), None, 1).unwrap();
    assert_eq!(files, json!({ "results": [], "nextCursor": null }));

    let found = tm::thread_messages_containing(conn, "t1", "text of r", 10).unwrap();
    assert_eq!(ids(&json!(found)), ["r1"]);
    let history = read_agent_history(conn, "a1", "t1", &json!({ "limit": 10 })).unwrap();
    assert_eq!(history["messages"].as_array().unwrap().len(), 4);
    let copy = AgentThreadStore::new(db).branch_source("t1", "r3").unwrap().unwrap();
    assert_eq!(ids(&json!(copy)), ["u1", "r1", "u2", "u3"]);

    conn.execute("UPDATE projection_thread_messages SET status = 'streaming' WHERE message_id IN ('r1', 'r2') AND thread_id = 't1'", []).unwrap();
    for (turn, expected) in [("turn-1", 1), ("turn-2", 0)] {
        let sql = "INSERT INTO projection_turns (turn_id, thread_id, status, started_at, last_event_sequence) VALUES (?, 't1', 'running', ?, 0)";
        conn.execute(sql, [turn, NOW]).unwrap();
        assert_eq!(queries::read_recovery_messages(conn, "a1", Some("t1"), Some(turn)).unwrap().len(), expected);
        assert_eq!(queries::read_turn_assistant_messages(conn, "a1", turn).unwrap().len(), expected);
    }
}

#[test]
fn no_write_changes_the_row() {
    for json in DAMAGED {
        let chat = chat();
        let db = &chat.db;
        damage(db, "r2", json);
        let before = row(db, "r2");
        let whole = queries::read_conversation(db.connection(), "a1", Some("t1")).unwrap();
        let messages = whole["messages"].as_array().unwrap();

        assert_eq!(writer::changed_conversation_messages(db, "t1", messages).unwrap(), Vec::<Value>::new());
        change(db, "t1", messages, "all");
        for (name, snapshot) in [("with the line", whole.clone()), ("without it", {
            let mut snapshot = whole.clone();
            snapshot["messages"].as_array_mut().unwrap().remove(3);
            snapshot
        })] {
            let input = json!({ "snapshot": snapshot, "eventType": "test", "payload": {}, "commandId": name, "activityId": name, "now": NOW });
            writer::persist_conversation(db, &input).unwrap();
            assert_eq!(ids(&page(db, 50)["messages"]), ["u1", "r1", "u2", "r2", "u3", "r3"]);
        }
        let input = json!({ "snapshot": whole, "messageId": "r2", "eventType": "test.stream", "commandId": "stream", "now": NOW });
        writer::persist_streaming_message(db, &input).unwrap();
        let after = row(db, "r2");
        assert_eq!(after, before);
        let lines: i64 = db
            .connection()
            .query_row("SELECT COUNT(*) FROM orchestration_events WHERE instr(payload_json, ?) > 0", [UNREADABLE_MESSAGE_ITEM_TYPE], |row| row.get(0))
            .unwrap();
        assert_eq!(lines, 0);

        change(db, "t1", &[message("r2", "turn-2", "assistant", 4)], "again");
        assert_eq!(page(db, 50)["messages"][3]["text"], "text of r2");
    }
}

#[test]
fn a_rewind_and_its_undo_keep_the_row() {
    for json in DAMAGED {
        let chat = chat();
        let db = &chat.db;
        damage(db, "r2", json);
        let before = row(db, "r2").unwrap();
        let removed: Vec<String> = rewinds::messages_around(db.connection(), "t1", "u2")
            .unwrap()
            .iter()
            .filter(|row| row.removed)
            .map(|row| row.message["id"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(removed, ["u2", "r2", "u3", "r3"]);
        let new = NewRewind { id: "w1", agent_id: "a1", thread_id: "t1", target_message_id: "u2", message_ids: &removed, detail: json!({}), now: NOW };
        rewinds::rewind(db, &new).unwrap();
        assert_eq!(ids(&page(db, 50)["messages"]), ["u1", "r1"]);
        let open = rewinds::newest_open(db.connection(), "t1").unwrap().unwrap();
        rewinds::undo(db, &open, NOW).unwrap();
        assert_eq!(row(db, "r2").unwrap().4, before.4);
        assert_eq!(page(db, 50)["messages"].as_array().unwrap().iter().filter(|message| is_unreadable_line(message)).count(), 1);
        assert_eq!(page(db, 50)["messages"].as_array().unwrap().len(), 6);
    }
}

#[test]
fn the_clean_up_of_old_events_keeps_what_it_cannot_read() {
    let chat = chat();
    let db = &chat.db;
    let update = |thread: &str, count: usize| {
        for index in 0..count {
            let mut answer = message("r3", "turn-3", "assistant", 6);
            answer["text"] = json!(format!("part {index}"));
            let input = json!({
                "agentId": if thread == "t1" { "a1" } else { "a2" }, "threadId": thread, "activeTurnId": null, "changedMessages": [answer],
                "eventType": "conversation.snapshot-updated", "detail": { "part": index }, "now": NOW, "commandIdGiven": true,
                "commandId": format!("conversation:conversation.snapshot-updated:{:08x}-0000-4000-8000-{:012x}", index, thread.len() + usize::from(thread == "t2")),
            });
            writer::persist_conversation_changes(db, &input).unwrap();
        }
    };
    update("t1", 3);
    update("t2", 3);
    let bad = json!({ "changedMessages": [{ "id": "r3", "author": "nobody" }, message("r1", "turn-1", "assistant", 2)], "removedMessageIds": [], "activeTurnId": null, "detail": {} });
    let conn = db.connection();
    let damaged: i64 = conn.query_row("SELECT MIN(sequence) + 1 FROM orchestration_events WHERE aggregate_id = 't1'", [], |row| row.get(0)).unwrap();
    let damaged: i64 = conn.query_row("SELECT MIN(sequence) FROM orchestration_events WHERE aggregate_id = 't1' AND sequence >= ?", [damaged], |row| row.get(0)).unwrap();
    conn.execute("UPDATE orchestration_events SET payload_json = ? WHERE sequence = ?", rusqlite::params![bad.to_string(), damaged]).unwrap();
    damage(db, "r2", DAMAGED[0]);
    let before = row(db, "r2");

    let mut failed = Vec::new();
    let mut threads = 0;
    loop {
        let batch = compact_next(db, &json!({ "now": NOW })).unwrap();
        if batch["done"] == true {
            break;
        }
        threads += usize::from(batch["completedThread"] == true);
        failed.extend(batch["failedThread"].as_str().map(str::to_string));
    }
    assert_eq!((threads, failed), (2, Vec::new()));
    let kept: String = conn.query_row("SELECT payload_json FROM orchestration_events WHERE sequence = ?", [damaged], |row| row.get(0)).unwrap();
    let kept: Value = serde_json::from_str(&kept).unwrap();
    assert_eq!(kept["changedMessages"][0], json!({ "id": "r3", "author": "nobody" }));
    assert_eq!(row(db, "r2"), before);
    assert_eq!(page(db, 50)["messages"][5]["text"], "part 2");
}

#[test]
fn text_that_was_cut_inside_an_emoji_is_read_and_the_chat_can_be_written() {
    let chat = chat();
    let db = &chat.db;
    let cut = message("r2", "turn-2", "assistant", 4).to_string().replace("text of r2", r"cut \ud83d");
    damage(db, "r2", &cut);
    let conn = db.connection();
    conn.execute("UPDATE projection_agents SET agent_json = replace(agent_json, 'Ada', 'Ada \\ud83d') WHERE agent_id = 'a1'", []).unwrap();
    conn.execute("UPDATE orchestration_events SET payload_json = replace(payload_json, 'text of r2', 'cut \\ud83d') WHERE aggregate_id = 't1'", []).unwrap();
    let shown = page(db, 50);
    assert_eq!(shown["messages"][3]["text"], "cut \u{FFFD}");
    assert_eq!(shown["messages"][3]["author"], "assistant");
    change(db, "t1", &[message("u4", "turn-4", "user", 7)], "next");
    assert_eq!(page(db, 50)["messages"].as_array().unwrap().len(), 7);
    let delete = json!({
        "agentId": "a1", "threadId": "t1", "activeTurnId": null, "changedMessages": [], "deletedMessageIds": ["r2"],
        "eventType": "conversation.message-deleted", "commandId": "delete", "activityId": "delete", "now": NOW,
    });
    writer::persist_conversation_changes(db, &delete).unwrap();
    assert_eq!(page(db, 50)["messages"].as_array().unwrap().len(), 6);
}
