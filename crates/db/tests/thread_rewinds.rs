use codebot_db::conversation_writer::{delete_thread_history, persist_conversation_changes};
use codebot_db::store::CodeBotDb;
use codebot_db::thread_messages as tm;
use codebot_db::thread_misc::ProviderSessions;
use codebot_db::thread_rewinds::{self as rewinds, NewRewind};
use serde_json::{Value, json};
use std::path::PathBuf;

const NOW: &str = "2026-12-24T18:00:00.000Z";

struct Fixture {
    db: CodeBotDb,
    path: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn row(id: &str, turn: &str, author: &str, second: u32) -> Value {
    json!({
        "id": id, "turnId": turn, "author": author, "source": author,
        "text": format!("text of {id}"), "status": "completed", "createdAt": format!("2026-12-24T17:00:{second:02}.000Z"),
    })
}

fn fixture() -> Fixture {
    let path = std::env::temp_dir().join(format!("codebot-rewinds-{}-{:?}", std::process::id(), std::thread::current().id()));
    let _ = std::fs::remove_dir_all(&path);
    let db = CodeBotDb::open(&path).unwrap();
    let agent = json!({ "id": "a1", "name": "Ada", "provider": "claude", "model": "haiku", "threadId": "t1" });
    let conn = db.connection();
    conn.execute(
        "INSERT INTO projection_agents (agent_id, thread_id, model, updated_at, sort_order, agent_json, last_event_sequence) VALUES ('a1', 't1', 'haiku', ?, 0, ?, 0)",
        [NOW, &agent.to_string()],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO projection_threads (thread_id, agent_id, title, created_at, updated_at, last_event_sequence) VALUES ('t1', 'a1', '', ?, ?, 0)",
        [NOW, NOW],
    )
    .unwrap();
    let session = json!({
        "id": "s1", "threadId": "t1", "provider": "claude", "externalSessionId": "ext-1", "model": "haiku", "effort": "low",
        "state": "active", "createdAt": NOW, "updatedAt": NOW,
    });
    ProviderSessions::new(&db).bind(&session, &session.to_string()).unwrap();
    let mut second = row("u2", "turn-2", "user", 3);
    second["attachments"] = json!([{ "id": "file-1", "name": "plan.txt", "kind": "file", "size": 3, "mimeType": "text/plain", "previewKind": "text", "previewUrl": null }]);
    let messages = json!([
        row("u1", "turn-1", "user", 1), row("r1", "turn-1", "assistant", 2),
        second, row("r2", "turn-2", "assistant", 4),
        row("u3", "turn-3", "user", 5), row("r3", "turn-3", "assistant", 6),
    ]);
    let input = json!({
        "agentId": "a1", "threadId": "t1", "activeTurnId": null, "changedMessages": messages, "eventType": "test.messages",
        "commandId": "seed", "activityId": "seed", "now": NOW,
    });
    persist_conversation_changes(&db, &input).unwrap();
    for (member, through) in [("", "r3"), ("m1", "r1")] {
        db.connection()
            .execute("INSERT INTO projection_thread_reads (thread_id, member_id, through_message_id, updated_at) VALUES ('t1', ?, ?, ?)", [member, through, NOW])
            .unwrap();
    }
    tm::pin_thread_message(db.connection(), "t1", "r2", NOW, &json!({ "kind": "person" })).unwrap();
    Fixture { db, path }
}

fn shown(db: &CodeBotDb) -> Vec<String> {
    let page = codebot_db::conversation_queries::read_conversation(db.connection(), "a1", Some("t1")).unwrap();
    page["messages"].as_array().unwrap().iter().map(|message| message["id"].as_str().unwrap().to_string()).collect()
}

fn reads(db: &CodeBotDb) -> Vec<(String, Option<String>)> {
    let mut statement = db.connection().prepare("SELECT member_id, through_message_id FROM projection_thread_reads ORDER BY member_id").unwrap();
    statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?))).unwrap().map(Result::unwrap).collect()
}

fn count(db: &CodeBotDb, table: &str) -> i64 {
    db.connection().query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| row.get(0)).unwrap()
}

fn go_back(db: &CodeBotDb, id: &str, target: &str) {
    let ids: Vec<String> = rewinds::messages_around(db.connection(), "t1", target)
        .unwrap()
        .into_iter()
        .filter(|row| row.removed)
        .map(|row| row.message["id"].as_str().unwrap().to_string())
        .collect();
    let new = NewRewind { id, agent_id: "a1", thread_id: "t1", target_message_id: target, message_ids: &ids, detail: json!({}), now: NOW };
    rewinds::rewind(db, &new).unwrap();
}

#[test]
fn a_rewind_takes_the_messages_out_and_undo_brings_all_back() {
    let fixture = fixture();
    let db = &fixture.db;
    let before = shown(db);
    let pins = tm::pinned_thread_message_count(db.connection(), "t1").unwrap();
    go_back(db, "w1", "u2");
    assert_eq!(shown(db), ["u1", "r1"]);
    assert_eq!(reads(db), [(String::new(), Some("r1".into())), ("m1".into(), Some("r1".into()))]);
    assert_eq!(tm::pinned_thread_message_count(db.connection(), "t1").unwrap(), 0);
    assert!(ProviderSessions::new(db).active("t1", "claude").unwrap().is_none());
    assert_eq!(count(db, "projection_attachments"), 0);
    assert!(tm::is_deleted_thread_message(db.connection(), "t1", "u3").unwrap());

    let open = rewinds::newest_open(db.connection(), "t1").unwrap().unwrap();
    assert_eq!((open.id.as_str(), open.message_count), ("w1", 4));
    let (_, restored) = rewinds::undo(db, &open, NOW).unwrap();
    assert_eq!(restored.len(), 4);
    assert_eq!(shown(db), before);
    assert_eq!(reads(db), [(String::new(), Some("r3".into())), ("m1".into(), Some("r1".into()))]);
    assert_eq!(tm::pinned_thread_message_count(db.connection(), "t1").unwrap(), pins);
    assert_eq!(ProviderSessions::new(db).active("t1", "claude").unwrap().unwrap()["externalSessionId"], "ext-1");
    assert_eq!(count(db, "projection_attachments"), 1);
    assert!(!tm::is_deleted_thread_message(db.connection(), "t1", "u3").unwrap());
    assert!(rewinds::newest_open(db.connection(), "t1").unwrap().is_none());
}

#[test]
fn a_second_rewind_can_be_undone_to_the_first_one() {
    let fixture = fixture();
    let db = &fixture.db;
    go_back(db, "w1", "u3");
    go_back(db, "w2", "u2");
    assert_eq!(shown(db), ["u1", "r1"]);
    assert_eq!(rewinds::open_rewinds(db.connection()).unwrap().len(), 1);
    let second = rewinds::newest_open(db.connection(), "t1").unwrap().unwrap();
    rewinds::undo(db, &second, NOW).unwrap();
    assert_eq!(shown(db), ["u1", "r1", "u2", "r2"]);
    assert!(ProviderSessions::new(db).active("t1", "claude").unwrap().is_none());
    let first = rewinds::newest_open(db.connection(), "t1").unwrap().unwrap();
    assert_eq!(first.id, "w1");
    rewinds::undo(db, &first, NOW).unwrap();
    assert_eq!(shown(db).len(), 6);
    assert!(ProviderSessions::new(db).active("t1", "claude").unwrap().is_some());
}

#[test]
fn removed_messages_do_not_come_back_and_go_with_the_history() {
    let fixture = fixture();
    let db = &fixture.db;
    go_back(db, "w1", "u2");
    let late = json!({
        "agentId": "a1", "threadId": "t1", "activeTurnId": null, "changedMessages": [row("r3", "turn-3", "assistant", 6)],
        "eventType": "test.late", "commandId": "late", "activityId": "late", "now": NOW,
    });
    persist_conversation_changes(db, &late).unwrap();
    assert_eq!(shown(db), ["u1", "r1"]);
    rewinds::mark_used(db.connection(), "w1", NOW).unwrap();
    assert!(rewinds::newest_open(db.connection(), "t1").unwrap().is_none());
    assert_eq!(count(db, "projection_rewound_messages"), 4);
    delete_thread_history(db, &json!({ "agentId": "a1", "threadId": "t1", "commandId": "gone", "now": NOW })).unwrap();
    assert_eq!(count(db, "projection_rewound_messages"), 0);
    assert_eq!(count(db, "projection_thread_rewinds"), 0);
}
