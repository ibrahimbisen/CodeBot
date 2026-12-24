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

/// The lines of people only: a send in a chat of agents without a lead also leaves a notice of the host.
fn said(page: &Value) -> Vec<String> {
    texts(page).into_iter().filter(|text| !text.starts_with("Choose an available channel lead")).collect()
}

fn texts(page: &Value) -> Vec<String> {
    page["messages"].as_array().unwrap().iter().filter_map(|entry| entry["message"]["text"].as_str().map(str::to_string)).collect()
}

/// The revision of "c1" once the work that a send starts in a chat of agents has stopped changing it.
async fn settled_revision(host: &Arc<AgentHost>) -> i64 {
    let (mut last, mut same) = (-1, 0);
    for _ in 0..100 {
        let now = store(host).channel("c1").unwrap()["revision"].as_i64().unwrap();
        same = if now == last { same + 1 } else { 0 };
        if same == 5 {
            return now;
        }
        last = now;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    last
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
async fn t_chat_convert_a_chat_of_agents_becomes_a_chat_of_people_with_the_history_limit() {
    let (_folder, host, log) = new_host().await;
    apply(&host, save("a0", None, false), person("owner"), vec![]).await.unwrap();
    apply(&host, send("a", "old one"), person("owner"), vec![]).await.unwrap();
    apply(&host, send("b", "old two"), person("owner"), vec![]).await.unwrap();
    assert!(store(&host).channel("c1").unwrap().get("people").is_none(), "it starts as a chat of agents");
    let revision = settled_revision(&host).await;
    // The owner is not in the list (and so cannot lock themselves out); lee has no start point; kim asks for the history.
    people::set_people(&host, person("owner"), "c1", revision, json!([{ "memberId": "lee" }, { "memberId": "kim", "since": "start" }]), None)
        .await
        .unwrap();
    let stored = store(&host).channel("c1").unwrap();
    let since = |id: &str| stored["people"].as_array().unwrap().iter().find(|p| p["memberId"] == id).map(|p| p["since"].clone());
    assert_eq!(since("owner"), Some(json!("start")), "the owner stays and reads it all");
    assert_eq!(since("kim"), Some(json!("start")));
    let lee = since("lee").unwrap().as_i64().expect("lee reads from a sequence");
    assert_eq!(stored["talk"], "people", "messages then start no agent");
    // The agents forget what came before lee joined; they cannot pass it on.
    let floor = host.run(|host| async move { store(&host).context_reset_sequence("c1").unwrap() }).await.unwrap();
    assert_eq!(floor, lee - 1);
    apply(&host, send("c", "after join"), person("lee"), vec![]).await.unwrap();
    assert_eq!(said(&page_as(&host, "c1", None, Some("owner")).unwrap()), ["old one", "old two", "after join"]);
    assert_eq!(said(&page_as(&host, "c1", None, Some("kim")).unwrap()), ["old one", "old two", "after join"]);
    assert_eq!(said(&page_as(&host, "c1", None, Some("lee")).unwrap()), ["after join"]);
    assert!(page_as(&host, "c1", None, Some("bob")).is_err(), "a member who is not in the chat reads nothing");
    assert!(log.lock().unwrap().is_empty(), "a message of a person starts no agent: {:?}", log.lock().unwrap());
    // An owner who is in the list without a start point still reads it all.
    let (_folder, host, _log) = new_host().await;
    let command = json!({ "type": "save", "operationId": "o", "channelId": "c1", "draft": { "name": "room", "title": "", "instructions": "", "members": [], "leadAgentId": null } });
    apply(&host, command, person("owner"), vec![]).await.unwrap();
    apply(&host, send("a", "old"), person("owner"), vec![]).await.unwrap();
    let revision = settled_revision(&host).await;
    people::set_people(&host, person("owner"), "c1", revision, json!([{ "memberId": "owner" }, { "memberId": "lee" }]), None).await.unwrap();
    assert_eq!(said(&page_as(&host, "c1", None, Some("owner")).unwrap()), ["old"]);
    assert!(said(&page_as(&host, "c1", None, Some("lee")).unwrap()).is_empty());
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

// ---- review points 1 to 4 ----

use codebot_agent_host::identity;

fn ids(list: &[&str]) -> Vec<String> {
    list.iter().map(|id| id.to_string()).collect()
}

fn channel_of(people: &[&str]) -> Value {
    json!({ "id": "c1", "people": people.iter().map(|id| json!({ "memberId": id, "since": 0 })).collect::<Vec<_>>() })
}

#[test]
fn point1_the_owner_is_found_by_any_of_their_ids_and_only_when_a_chat_names_one() {
    use people::{Access, access_any, resolve};
    let owner = ids(&["owner-member", "local-user:acct", "local"]);
    // The chat names the owner's member id (the phone, a second computer, the team API).
    assert_eq!(resolve(&channel_of(&["owner-member", "sam"]), &owner), "owner-member");
    assert_eq!(access_any(&channel_of(&["owner-member"]), &owner), Access::Since(0));
    // The chat was made before the team existed: it names `local`.
    assert_eq!(resolve(&channel_of(&["local", "sam"]), &owner), "local");
    assert_eq!(access_any(&channel_of(&["local"]), &owner), Access::Since(0));
    // The chat names an account id.
    assert_eq!(access_any(&channel_of(&["local-user:acct"]), &owner), Access::Since(0));
    // A chat without the owner stays closed for the owner.
    assert_eq!(access_any(&channel_of(&["sam", "pat"]), &owner), Access::Denied);
    // A signed-in member who is not the owner has one id only: the owner's chat names no id of them.
    assert_eq!(access_any(&channel_of(&["owner-member", "local"]), &ids(&["member-7"])), Access::Denied);
    // A channel without people is open, with the first id.
    assert_eq!(access_any(&json!({ "id": "c2" }), &owner), Access::Everyone);
}

#[tokio::test(flavor = "multi_thread")]
async fn point1_a_local_server_without_account_is_local_and_reads_its_own_chat_only() {
    let (_folder, host, _log) = new_host().await;
    let ids = identity::local_person_ids(&host).await.unwrap();
    assert_eq!(ids, ["local"], "no account, no team: the person is `local`");
    let actor = identity::chat_actor(&host, None, true).await.unwrap();
    assert_eq!(actor["id"], "local");
    let draft = json!([{ "memberId": "local", "since": "start" }, { "memberId": "sam", "since": "start" }]);
    apply(&host, save("s1", Some(draft), false), actor.clone(), vec![]).await.unwrap();
    apply(&host, send("a", "hello"), actor, vec![]).await.unwrap();
    let again = identity::chat_actor(&host, Some("c1"), false).await.unwrap();
    assert_eq!(texts(&page_as(&host, "c1", None, Some(again["id"].as_str().unwrap())).unwrap()), ["hello"]);
    assert!(store(&host).list_for(&identity::reader_ids(&host).await.unwrap(), true).unwrap().iter().any(|c| c["id"] == "c1"));
    // A chat of sam and pat is not the local person's.
    let others = json!([{ "memberId": "sam", "since": "start" }, { "memberId": "pat", "since": "start" }]);
    let mut command = save("s2", Some(others), false);
    command["channelId"] = json!("c9");
    apply(&host, command, person("sam"), vec![]).await.unwrap();
    assert!(store(&host).list_for(&identity::reader_ids(&host).await.unwrap(), true).unwrap().iter().all(|c| c["id"] != "c9"));
    let actor = identity::chat_actor(&host, Some("c9"), false).await.unwrap();
    assert!(page_as(&host, "c9", None, Some(actor["id"].as_str().unwrap())).is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn point2_the_threads_of_a_chat_of_other_people_are_hidden_from_the_notices_and_the_snapshot() {
    let (_folder, host, _log) = new_host().await;
    // A chat of sam and pat, and a chat of the local person, each with a thread of an agent.
    let others = json!([{ "memberId": "sam", "since": "start" }, { "memberId": "pat", "since": "start" }]);
    apply(&host, save("s1", Some(others), false), person("sam"), vec![]).await.unwrap();
    let mut mine = save("s2", Some(json!([{ "memberId": "local", "since": "start" }])), false);
    mine["channelId"] = json!("c2");
    apply(&host, mine, json!({ "kind": "member", "id": "local", "name": "You" }), vec![]).await.unwrap();
    let (other_thread, my_thread) = host
        .run(|host| async move {
            let channels = store(&host);
            (channels.context("c1", "a1").unwrap().thread_id, channels.context("c2", "a1").unwrap().thread_id)
        })
        .await
        .unwrap();
    assert!(people::hidden_from_local(&host, &other_thread).await);
    assert!(!people::hidden_from_local(&host, &my_thread).await);
    assert!(!people::hidden_from_local(&host, "no-such-thread").await);
    // The runtime snapshot (phone, Live Activity) leaves out the entries of a chat of people.
    let mut snapshot = serde_json::Map::new();
    snapshot.insert(
        "pendingPrompts".into(),
        json!([{ "requestId": "r1", "threadId": other_thread, "questions": ["secret?"] }, { "requestId": "r2", "threadId": "plain" }]),
    );
    snapshot.insert("pendingApprovals".into(), json!([{ "requestId": "r3", "threadId": other_thread }]));
    let host2 = Arc::clone(&host);
    host.run(move |_| async move { codebot_agent_host::status::hide_people_chats(&host2, &mut snapshot) ; assert_eq!(snapshot["pendingPrompts"], json!([{ "requestId": "r2", "threadId": "plain" }])); assert_eq!(snapshot["pendingApprovals"], json!([])); }).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn point3_an_agent_tool_cannot_use_a_chat_of_people() {
    let (_folder, host, _log) = new_host().await;
    chat(&host).await;
    // `send_to_channel` (the handoff) answers as for a channel that does not exist.
    let input = json!({ "operationId": "h1", "channelId": "c1", "text": "hi", "recipientAgentIds": [], "senderAgentId": "a1" });
    assert!(codebot_agent_host::tools::channel_agent::handoff(&host, &input).await.is_err());
    // A command of an agent actor does not change who may read: the agents of the chat stay internal actors.
    assert!(people::is_internal_actor("agent:a1"));
}

#[tokio::test(flavor = "multi_thread")]
async fn point4_set_people_refuses_a_member_that_the_server_does_not_have() {
    let (_folder, host, _log) = new_host().await;
    let unknown = json!([{ "memberId": "ghost", "since": "start" }]);
    let error = identity::require_known_people(&host, "c", &unknown).await.unwrap_err();
    assert!(error.message.contains("error.chat.unknownPerson") || error.message.contains("member of this server"), "{}", error.message);
    // The person at this app is known, also with no account.
    assert!(identity::require_known_people(&host, "c", &json!([{ "memberId": "local", "since": "start" }])).await.is_ok());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_thread_events_of_a_chat_of_people_name_their_people() {
    let (_folder, host, _log) = new_host().await;
    chat(&host).await;
    let seen: Arc<Mutex<Vec<Value>>> = Arc::default();
    let sink = Arc::clone(&seen);
    host.services()
        .agent_events()
        .subscribe(move |name, args| {
            if name == "event" {
                sink.lock().unwrap().push(args[0].clone());
            }
        })
        .keep();
    let thread = host.run(|host| async move { store(&host).context("c1", "a1").unwrap().thread_id }).await.unwrap();
    for event in [
        json!({ "type": "conversation", "snapshot": { "agentId": "a1", "threadId": thread, "messages": [] } }),
        json!({ "type": "conversation-delta", "agentId": "a1", "threadId": thread, "delta": "secret" }),
        json!({ "type": "prompt", "requestId": "r", "agentId": "a1", "threadId": thread, "questions": [] }),
        json!({ "type": "approval", "approval": { "requestId": "r", "agentId": "a1", "threadId": thread } }),
        json!({ "type": "conversation-delta", "agentId": "a1", "threadId": "plain-thread", "delta": "open" }),
    ] {
        host.emit(event);
    }
    let seen = seen.lock().unwrap();
    let only: Vec<_> = seen.iter().map(|event| event.get("onlyToMembers").cloned()).collect();
    let people = Some(json!(["pat", "sam"]));
    assert_eq!(only, vec![people.clone(), people.clone(), people.clone(), people, None]);
}
