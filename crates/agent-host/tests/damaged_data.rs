//! Damaged rows in the database: the service starts, the other chats work, and the row stays as it is.
mod support;

use codebot_agent_host::channels::apply::apply;
use codebot_agent_host::channels::service::page_as;
use codebot_agent_host::channels::store::store;
use codebot_agent_host::delivery::{SendMessageInput, send_message};
use codebot_agent_host::{AgentHost, conversation, startup, threads::tasks};
use codebot_db::unreadable_messages::{UNREADABLE_MESSAGE_ITEM_TYPE, is_unreadable_line};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use support::host_with_fake_codex;
use tempfile::TempDir;

/// A folder with the data of two agents that both answered, and a group chat of two persons.
struct World {
    folder: TempDir,
    ada: String,
    ben: String,
}

async fn started(folder: &Path) -> Arc<AgentHost> {
    let (host, _) = host_with_fake_codex(folder);
    let result = host.run(|host| async move { startup::start(&host).await }).await.unwrap();
    result.unwrap_or_else(|error| panic!("the service did not start: {}", error.message));
    host
}

async fn stopped(host: Arc<AgentHost>) {
    host.run(|host| async move { startup::stop(&host).await }).await.unwrap();
}

async fn ask(host: &Arc<AgentHost>, agent: &str, words: &str) -> Value {
    let input = SendMessageInput { agent_id: agent.into(), text: words.into(), ..SendMessageInput::default() };
    let sent = host.run(move |host| async move { send_message(&host, input, None, None, false).await }).await.unwrap();
    sent.unwrap_or_else(|error| panic!("{words}: {}", error.message));
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let chat = shown(host, agent).await;
        let messages = chat["messages"].as_array().unwrap();
        let asked = messages.iter().position(|message| message["text"] == words);
        let answered = asked.is_some_and(|at| messages[at..].iter().any(|message| message["author"] == "assistant" && message["status"] == "completed"));
        if answered && chat["activeTurnId"].is_null() {
            return chat;
        }
        assert!(Instant::now() < deadline, "no answer to {words}: {chat}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn shown(host: &Arc<AgentHost>, agent: &str) -> Value {
    let agent = agent.to_string();
    host.run(move |host| async move { conversation::read(&host, &agent) }).await.unwrap().unwrap()
}

fn texts(chat: &Value) -> Vec<String> {
    chat["messages"].as_array().unwrap().iter().filter(|message| message["author"] != "system").map(|message| message["text"].as_str().unwrap().to_string()).collect()
}

fn database(folder: &Path) -> Connection {
    let files = std::fs::read_dir(folder.join("userData")).unwrap().flatten();
    let file = files.map(|entry| entry.path()).find(|path| path.extension().is_some_and(|end| end == "sqlite" || end == "db")).expect("the database");
    Connection::open(file).unwrap()
}

async fn world() -> World {
    let folder = tempfile::tempdir().unwrap();
    let host = started(folder.path()).await;
    let mut ids = Vec::new();
    for name in ["Ada", "Ben"] {
        let input = json!({ "projectId": "project-1", "name": name, "role": "Reviewer", "avatarSeed": "seed-1" });
        ids.push(host.services().agents().create_project_agent(input).await.expect("an agent")["id"].as_str().unwrap().to_owned());
    }
    let [ada, ben] = <[String; 2]>::try_from(ids).unwrap();
    for agent in [&ada, &ben] {
        ask(&host, agent, "one").await;
        ask(&host, agent, "two").await;
    }
    let owner = ada.clone();
    host.run(move |host| async move { tasks::create(&host, &owner, "Look at the plan", "user") }).await.unwrap().unwrap();
    let people = json!([{ "memberId": "pat", "since": "start" }, { "memberId": "sam", "since": "start" }]);
    let draft = json!({ "name": "room", "title": "Room", "instructions": "", "members": [], "leadAgentId": null, "people": people, "talk": "people" });
    let person = json!({ "kind": "member", "id": "pat", "name": "PAT" });
    for channel in ["c1", "c2"] {
        let save = json!({ "type": "save", "operationId": format!("save-{channel}"), "channelId": channel, "draft": draft });
        apply(&host, save, person.clone(), vec![]).await.unwrap();
        for text in ["first", "second"] {
            let send = json!({
                "type": "send", "operationId": format!("{channel}-{text}"), "channelId": channel, "text": text, "recipientAgentId": null,
                "replyToMessageId": null, "attachmentDraftIds": [],
            });
            apply(&host, send, person.clone(), vec![]).await.unwrap();
        }
    }
    stopped(host).await;
    World { folder, ada, ben }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_damaged_message_stops_neither_the_start_nor_its_chat() {
    let World { folder, ada, ben } = world().await;
    let (thread, id, damaged): (String, String, String) = {
        let conn = database(folder.path());
        let row = conn
            .query_row(
                "SELECT thread_id, message_id, json_set(message_json, '$.source', 'nobody') FROM projection_thread_messages
                 WHERE thread_id = (SELECT thread_id FROM projection_agents WHERE agent_id = ?) AND author = 'assistant' ORDER BY ordinal DESC LIMIT 1",
                [&ada],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        conn.execute("UPDATE projection_thread_messages SET message_json = ?, status = 'streaming' WHERE message_id = ?", [&row.2, &row.1]).unwrap();
        conn.execute("UPDATE projection_threads SET active_turn_id = 'turn-cut' WHERE thread_id = ?", [&row.0]).unwrap();
        row
    };
    let host = started(folder.path()).await;
    assert_eq!(texts(&shown(&host, &ben).await), ["one", "hello", "two", "hello"]);
    let chat = shown(&host, &ada).await;
    let line = chat["messages"].as_array().unwrap().iter().find(|message| message["id"] == json!(id)).cloned().unwrap();
    assert!(is_unreadable_line(&line), "{line}");
    assert_eq!(texts(&chat), ["one", "hello", "two"]);
    assert_eq!(chat["activeTurnId"], Value::Null);
    assert_eq!(texts(&ask(&host, &ben, "three").await).len(), 6);
    let chat = ask(&host, &ada, "three").await;
    assert_eq!(texts(&chat), ["one", "hello", "two", "three", "hello"]);
    stopped(host).await;
    let kept: String = database(folder.path())
        .query_row("SELECT message_json FROM projection_thread_messages WHERE thread_id = ? AND message_id = ?", [&thread, &id], |row| row.get(0))
        .unwrap();
    assert_eq!(kept, damaged);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_damaged_question_keeps_the_words_that_the_queue_knows() {
    let World { folder, ben, .. } = world().await;
    let question = "thread_id = (SELECT thread_id FROM projection_agents WHERE agent_id = ?) AND author = 'user'";
    let conn = database(folder.path());
    assert_eq!(conn.execute(&format!("UPDATE projection_thread_messages SET message_json = '{{}}' WHERE {question}"), [&ben]).unwrap(), 2);
    drop(conn);
    let host = started(folder.path()).await;
    assert_eq!(texts(&shown(&host, &ben).await), ["one", "hello", "two", "hello"]);
    assert_eq!(texts(&ask(&host, &ben, "three").await), ["one", "hello", "two", "hello", "three", "hello"]);
    stopped(host).await;
    let kept = format!("SELECT COUNT(*) FROM projection_thread_messages WHERE message_json = '{{}}' AND {question}");
    assert_eq!(database(folder.path()).query_row(&kept, [&ben], |row| row.get::<_, i64>(0)).unwrap(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_damaged_agent_record_comes_back() {
    let World { folder, ada, .. } = world().await;
    let events = "UPDATE orchestration_events SET payload_json = '{}' WHERE aggregate_type = 'agents'";
    // Without a copy of the record the agent keeps what the columns know, and it gets the smallest access.
    let cases = [("[]", "", "Ada", "full"), ("{}", events, "Ada", "workspace"), (r#"{"name":"Eda","threadId":7,"access":"full"}"#, events, "Eda", "full")];
    let mut model = Value::Null;
    for (record, more, name, access) in cases {
        let conn = database(folder.path());
        conn.execute("UPDATE projection_agents SET agent_json = ? WHERE agent_id = ?", [record, &ada]).unwrap();
        conn.execute_batch(more).unwrap();
        drop(conn);
        let host = started(folder.path()).await;
        let agents = host.services().agents().list_agents().await.unwrap();
        assert_eq!(agents.len(), 2, "{agents:?}");
        let agent = agents.iter().find(|agent| agent["id"] == json!(ada)).expect("the agent");
        assert_eq!((&agent["name"], &agent["access"]), (&json!(name), &json!(access)), "{agent}");
        assert!(model.is_null() || model == agent["model"], "{agent}");
        model = agent["model"].clone();
        assert!(texts(&shown(&host, &ada).await).starts_with(&["one".into(), "hello".into()]));
        ask(&host, &ada, "again").await;
        stopped(host).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_damaged_group_chat_row_hides_no_other_group_chat() {
    let World { folder, .. } = world().await;
    let conn = database(folder.path());
    let second = "message_id = (SELECT message_id FROM projection_channel_messages WHERE channel_id = 'c1' ORDER BY sequence DESC LIMIT 1)";
    conn.execute(&format!("UPDATE projection_channel_messages SET message_json = json_set(message_json, '$.message.source', 'nobody') WHERE {second}"), []).unwrap();
    drop(conn);
    let host = started(folder.path()).await;
    let list = store(&host).list("pat", false).unwrap();
    assert_eq!(list.len(), 2);
    let page = page_as(&host, "c1", None, Some("pat")).unwrap();
    let entries = page["messages"].as_array().unwrap();
    assert_eq!(entries[0]["message"]["text"], "first");
    assert_eq!(entries[1]["message"]["itemType"], UNREADABLE_MESSAGE_ITEM_TYPE);
    assert_eq!(entries[1]["author"]["id"], "pat");
    stopped(host).await;

    let conn = database(folder.path());
    conn.execute("UPDATE projection_channels SET channel_json = '{}' WHERE channel_id = 'c1'", []).unwrap();
    drop(conn);
    let host = started(folder.path()).await;
    let list = store(&host).list("pat", false).unwrap();
    assert_eq!(list.iter().map(|channel| channel["id"].clone()).collect::<Vec<_>>(), [json!("c2")]);
    assert!(codebot_agent_host::lifecycle::sidebar_chat_ids(&host).unwrap().contains(&"c1".to_string()));
    stopped(host).await;
}

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap().flatten() {
        let target = to.join(entry.file_name());
        let kind = entry.file_type().unwrap();
        if kind.is_dir() {
            copy(&entry.path(), &target);
        } else if kind.is_file() {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_damaged_row_of_any_table_stops_the_start() {
    let World { folder, .. } = world().await;
    let columns: Vec<(String, String)> = {
        let conn = database(folder.path());
        let mut statement = conn
            .prepare(
                "SELECT m.name, p.name FROM sqlite_master AS m JOIN pragma_table_info(m.name) AS p
                 WHERE m.type = 'table' AND p.name LIKE '%_json' ORDER BY m.name, p.name",
            )
            .unwrap();
        let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?))).unwrap();
        let all: Vec<(String, String)> = rows.map(Result::unwrap).collect();
        all.into_iter().filter(|(table, _)| conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| row.get::<_, i64>(0)).unwrap() > 0).collect()
    };
    let mut failed = Vec::new();
    for (table, column) in &columns {
        for value in ["{}", "[]", "7"] {
            let place = tempfile::tempdir().unwrap();
            copy(folder.path(), place.path());
            let conn = database(place.path());
            let sql = format!("UPDATE {table} SET {column} = ? WHERE rowid = (SELECT MAX(rowid) FROM {table} WHERE {column} IS NOT NULL)");
            conn.execute(&sql, [value]).unwrap();
            drop(conn);
            let (host, _) = host_with_fake_codex(place.path());
            let result = host.run(|host| async move { startup::start(&host).await }).await.unwrap();
            if let Err(error) = result {
                failed.push(format!("{table}.{column} = {value}: {}", error.message));
                continue;
            }
            let agents = host.services().agents().list_agents().await.map(|agents| agents.len());
            let lists = store(&host).list("pat", false).map(|list| list.len());
            println!("{table}.{column} = {value}: agents {agents:?}, group chats {lists:?}");
            stopped(host).await;
        }
    }
    println!("{columns:?}");
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}
