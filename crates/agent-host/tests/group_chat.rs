//! Group chats between people (plan 020, A1R): no agent without a name, the cut of a new person, privacy on the read
//! paths, the old fields, the end of access, the push, and the typing. A real store, fake hooks: no model is called.
use codebot_agent_host::channels::apply::apply;
use codebot_agent_host::channels::hooks::ChannelHooks;
use codebot_agent_host::channels::people;
use codebot_agent_host::channels::service::page_as;
use codebot_agent_host::channels::store::store;
use codebot_agent_host::{AgentHost, AgentHostConfig};
use codebot_app_services::AppServices;
use codebot_db::endpoints::MainDb;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

struct Hooks(Arc<Mutex<Vec<String>>>);
impl ChannelHooks for Hooks {
    fn agents(&self) -> Vec<Value> {
        vec![]
    }
    fn schedule(&self, agent_id: &str) {
        self.0.lock().unwrap().push(format!("schedule:{agent_id}"));
    }
    fn changed(&self, _: &str, _: i64, _: bool) {}
    fn queue_hold_changed(&self) {}
    fn error(&self, message: &str) {
        self.0.lock().unwrap().push(format!("error:{message}"));
    }
}

fn person(id: &str) -> Value {
    json!({ "kind": "member", "id": id, "name": id.to_uppercase() })
}

async fn new_host() -> (tempfile::TempDir, Arc<AgentHost>, Arc<Mutex<Vec<String>>>) {
    let folder = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(folder.path().join("userData")).unwrap();
    std::fs::create_dir_all(folder.path().join("home")).unwrap();
    let host = AgentHost::new(AgentHostConfig {
        user_data: folder.path().join("userData"),
        home: folder.path().join("home"),
        app_version: "0.0.0".into(),
        db: Arc::new(MainDb::new(None)),
        services: AppServices::not_ready(),
    });
    let log = Arc::new(Mutex::new(Vec::new()));
    codebot_agent_host::channels::set_hooks(&host, Arc::new(Hooks(Arc::clone(&log))));
    (folder, host, log)
}

fn save(op: &str, people: Option<Value>, update: bool) -> Value {
    let mut draft = json!({ "name": "room", "title": "Room", "instructions": "", "members": [], "leadAgentId": null });
    if let Some(people) = people {
        draft["people"] = people;
        draft["talk"] = json!("people");
    }
    let mut command = json!({ "type": "save", "operationId": op, "channelId": "c1", "draft": draft });
    if update {
        command["update"] = json!(true);
    }
    command
}

fn send(op: &str, text: &str) -> Value {
    json!({ "type": "send", "operationId": op, "channelId": "c1", "text": text, "recipientAgentId": null, "replyToMessageId": null, "attachmentDraftIds": [] })
}

fn texts(page: &Value) -> Vec<String> {
    page["messages"].as_array().unwrap().iter().filter_map(|entry| entry["message"]["text"].as_str().map(str::to_string)).collect()
}

/// A chat "c1" of pat and sam.
async fn chat(host: &Arc<AgentHost>) {
    let command = save("s1", Some(json!([{ "memberId": "pat", "since": "start" }, { "memberId": "sam", "since": "start" }])), false);
    apply(host, command, person("pat"), vec![]).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn t_chat_noagent_hundred_messages_between_people_start_no_agent() {
    let (_folder, host, log) = new_host().await;
    chat(&host).await;
    for index in 0..100 {
        let who = if index % 2 == 0 { "pat" } else { "sam" };
        apply(&host, send(&format!("m{index}"), &format!("hello {index}")), person(who), vec![]).await.unwrap();
    }
    let (tasks, messages) = host.run(|host| async move { (store(&host).tasks("c1").unwrap(), store(&host).messages("c1", None, None).unwrap()) }).await.unwrap();
    assert!(tasks.is_empty(), "no task: {tasks:?}");
    assert!(log.lock().unwrap().is_empty(), "no agent scheduled: {:?}", log.lock().unwrap());
    assert!(messages.iter().all(|entry| entry["author"]["kind"] == "member"), "no agent line");
    assert_eq!(messages.iter().filter(|entry| entry["message"]["text"].as_str().is_some_and(|text| text.starts_with("hello"))).count(), 100);
}

#[tokio::test(flavor = "multi_thread")]
async fn t_chat_since_a_new_person_reads_from_the_moment_they_join() {
    let (_folder, host, _log) = new_host().await;
    chat(&host).await;
    apply(&host, send("a", "before one"), person("pat"), vec![]).await.unwrap();
    apply(&host, send("b", "before two"), person("sam"), vec![]).await.unwrap();
    // lee joins without the old messages (the host sets the cut), kim joins with them.
    let channel = store(&host).channel("c1").unwrap();
    let revision = channel["revision"].as_i64().unwrap();
    people::set_people(
        &host,
        person("pat"),
        "c1",
        revision,
        json!([{ "memberId": "pat", "since": "start" }, { "memberId": "sam", "since": "start" }, { "memberId": "lee" }, { "memberId": "kim", "since": "start" }]),
        None,
    )
    .await
    .unwrap();
    apply(&host, send("c", "after join"), person("pat"), vec![]).await.unwrap();
    let stored = store(&host).channel("c1").unwrap();
    let since = |id: &str| stored["people"].as_array().unwrap().iter().find(|p| p["memberId"] == id).map(|p| p["since"].clone());
    assert_eq!(since("pat"), Some(json!("start")));
    assert_eq!(since("kim"), Some(json!("start")));
    assert!(since("lee").unwrap().as_i64().is_some(), "{:?}", since("lee"));
    assert_eq!(texts(&page_as(&host, "c1", None, Some("pat")).unwrap()), ["before one", "before two", "after join"]);
    assert_eq!(texts(&page_as(&host, "c1", None, Some("kim")).unwrap()), ["before one", "before two", "after join"]);
    assert_eq!(texts(&page_as(&host, "c1", None, Some("lee")).unwrap()), ["after join"]);
    // The unread count of lee counts from the cut.
    let unread = |id: &str| store(&host).list(id, false).unwrap().iter().find(|c| c["id"] == "c1").map(|c| c["unreadCount"].clone());
    assert_eq!(unread("lee"), Some(json!(1)));
}

#[tokio::test(flavor = "multi_thread")]
async fn t_chat_private_a_person_who_is_not_in_the_chat_reads_nothing() {
    let (_folder, host, _log) = new_host().await;
    chat(&host).await;
    apply(&host, send("a", "secret"), person("pat"), vec![]).await.unwrap();
    // The owner is not in the chat either.
    for outsider in ["owner", "admin"] {
        assert!(page_as(&host, "c1", None, Some(outsider)).is_err());
        assert!(store(&host).list(outsider, false).unwrap().iter().all(|c| c["id"] != "c1"), "{outsider}");
        assert!(apply(&host, send("x", "hi"), person(outsider), vec![]).await.is_err());
        assert!(apply(&host, save("y", Some(json!([{ "memberId": outsider, "since": "start" }])), true), person(outsider), vec![]).await.is_err());
        assert!(people::set_typing(&host, "c1", outsider, true).is_err());
        assert!(!people::is_typing(&host, "c1", outsider));
    }
    assert_eq!(texts(&page_as(&host, "c1", None, Some("sam")).unwrap()), ["secret"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn t_chat_oldfield_a_save_without_people_keeps_them_and_a_channel_as_before_stays_open() {
    let (_folder, host, _log) = new_host().await;
    chat(&host).await;
    apply(&host, save("u", None, true), person("pat"), vec![]).await.unwrap();
    let stored = store(&host).channel("c1").unwrap();
    assert_eq!(stored["people"].as_array().unwrap().len(), 2);
    assert_eq!(stored["talk"], "people");
    // A channel of agents without people: every viewer reads it as before.
    let command = json!({ "type": "save", "operationId": "o", "channelId": "c2", "draft": { "name": "old", "title": "Old", "instructions": "", "members": [], "leadAgentId": null } });
    apply(&host, command, person("owner"), vec![]).await.unwrap();
    let old = store(&host).channel("c2").unwrap();
    assert!(old.get("people").is_none() && old.get("talk").is_none(), "{old}");
    assert!(page_as(&host, "c2", None, Some("anyone")).is_ok());
    assert!(store(&host).list("anyone", false).unwrap().iter().any(|c| c["id"] == "c2"));
    assert!(store(&host).list("anyone", false).unwrap().iter().all(|c| c["id"] != "c1"));
}

#[tokio::test(flavor = "multi_thread")]
async fn t_chat_end_a_removed_person_loses_the_chat_and_the_typing_at_once() {
    let (_folder, host, _log) = new_host().await;
    chat(&host).await;
    people::set_typing(&host, "c1", "sam", true).unwrap();
    assert!(people::is_typing(&host, "c1", "sam"));
    let revision = store(&host).channel("c1").unwrap()["revision"].as_i64().unwrap();
    people::set_people(&host, person("pat"), "c1", revision, json!([{ "memberId": "pat", "since": "start" }]), None).await.unwrap();
    assert!(!people::is_typing(&host, "c1", "sam"));
    assert!(page_as(&host, "c1", None, Some("sam")).is_err());
    assert!(store(&host).list("sam", false).unwrap().iter().all(|c| c["id"] != "c1"));
    assert!(apply(&host, send("z", "hi"), person("sam"), vec![]).await.is_err());
    assert!(people::set_typing(&host, "c1", "sam", true).is_err());
    // A stale revision is refused.
    let stale = people::set_people(&host, person("pat"), "c1", revision, json!([{ "memberId": "pat", "since": "start" }]), None).await;
    assert!(stale.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn t_chat_push_a_message_of_a_person_goes_to_the_push_service_with_the_people_only() {
    let (_folder, host, _log) = new_host().await;
    let seen = Arc::new(Mutex::new(Vec::<Value>::new()));
    let sink = Arc::clone(&seen);
    let _subscription = host.services().agent_events().subscribe(move |name, args| {
        if name == people::CHAT_PUSH_EVENT {
            sink.lock().unwrap().push(args[0].clone());
        }
    });
    chat(&host).await;
    let mut command = send("m", "hello Sam");
    command["mentionMemberIds"] = json!(["sam"]);
    apply(&host, command, person("pat"), vec![]).await.unwrap();
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0]["senderId"], "pat");
    assert_eq!(seen[0]["people"], json!(["pat", "sam"]));
    assert_eq!(seen[0]["mentions"], json!(["sam"]));
    // A mention of someone outside the chat is refused.
    let mut bad = send("n", "hello");
    bad["mentionMemberIds"] = json!(["owner"]);
    assert!(apply(&host, bad, person("pat"), vec![]).await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn typing_ends_with_the_message_and_only_a_person_can_type() {
    let (_folder, host, _log) = new_host().await;
    chat(&host).await;
    people::set_typing(&host, "c1", "pat", true).unwrap();
    assert!(people::is_typing(&host, "c1", "pat"));
    apply(&host, send("a", "done"), person("pat"), vec![]).await.unwrap();
    assert!(!people::is_typing(&host, "c1", "pat"));
    assert!(people::set_typing(&host, "c1", "owner", true).is_err());
}
