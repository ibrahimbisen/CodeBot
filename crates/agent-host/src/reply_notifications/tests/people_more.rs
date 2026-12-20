use super::*;
use codebot_app_services::HostService;
use std::time::Duration;

fn chat(author: &str, at: i64, unread: i64, text: &str) -> Value {
    json!({ "id": "c1", "name": "Trip", "unreadCount": unread, "archived": false,
        "lastMessage": { "authorName": "Bob", "author": { "kind": "member", "id": author }, "status": "completed", "at": at, "text": text } })
}

#[derive(Default)]
struct Remote {
    lists: Mutex<Vec<Vec<Value>>>,
    capabilities: Vec<&'static str>,
    me: Option<&'static str>,
    levels: Value,
    threads: Mutex<Vec<Value>>,
}

struct Fake(Arc<Remote>);

impl std::ops::Deref for Fake {
    type Target = Remote;
    fn deref(&self) -> &Remote {
        &self.0
    }
}

#[async_trait]
impl RemoteServers for Fake {
    async fn list(&self) -> Vec<Value> {
        vec![
            json!({ "id": "local", "name": "Mine", "notificationLevel": "all", "notificationsMuted": false }),
            json!({ "id": "s2", "name": "Studio", "hidden": true, "notificationLevel": "all", "notificationsMuted": false }),
        ]
    }
    async fn supports_capability(&self, _server_id: &str, capability: &str) -> bool {
        self.capabilities.contains(&capability)
    }
    async fn request(&self, _server_id: &str, path: &str, _init: codebot_app_services::RemoteRequestInit) -> Result<Value, ServiceError> {
        match path {
            "/v1/channels" => {
                let mut reads = self.lists.lock().unwrap();
                Ok(Value::Array(if reads.len() > 1 { reads.remove(0) } else { reads.first().cloned().unwrap_or_default() }))
            }
            "/v1/me" => self.me.map(|id| json!({ "id": id })).ok_or_else(|| ServiceError::new("closed")),
            "/v1/direct/threads" => Ok(Value::Array(self.threads.lock().unwrap().clone())),
            "/v1/team/people" => Ok(json!({ "people": [{ "memberId": "m2", "name": "Bob" }] })),
            _ => Ok(json!([])),
        }
    }
    async fn notification_levels(&self, _server_id: &str) -> Result<Value, ServiceError> {
        Ok(self.levels.clone())
    }
}

#[async_trait]
impl HostService for Fake {
    async fn list_direct_threads(&self) -> Result<Value, ServiceError> {
        Ok(Value::Array(self.threads.lock().unwrap().clone()))
    }
    async fn team_members(&self) -> Vec<Value> {
        vec![json!({ "id": "m1", "name": "Me" }), json!({ "id": "m2", "name": "Bob" })]
    }
}

fn world(remote: Remote) -> (Arc<Remote>, AppServices) {
    let remote = Arc::new(remote);
    let services = AppServices::not_ready();
    services.install_servers(Arc::new(Fake(Arc::clone(&remote))));
    services.install_host(Arc::new(Fake(Arc::clone(&remote))));
    (remote, services)
}

fn quick(focused: bool, preview: bool) -> (Arc<Pipeline>, Arc<Shown>) {
    let shown = Arc::new(Shown::default());
    let on_show = Arc::clone(&shown);
    let ports = Ports {
        preference: Arc::new(move || Box::pin(async move { Preference { desktop_notifications: true, message_preview: preview } })),
        language: Arc::new(|| "system".to_owned()),
        app_focused: Arc::new(move || focused),
        show: Arc::new(move |reply| {
            let mut replies = on_show.replies.lock().unwrap();
            replies.push(reply);
            replies.len() as u64
        }),
        close: Arc::new(|_| {}),
    };
    (Pipeline::with_waits(ports, Duration::from_millis(30), Duration::from_millis(60)), shown)
}

async fn remote_replies(remote: Remote, focused: bool) -> Vec<Reply> {
    let reads = remote.lists.lock().unwrap().len();
    let (_remote, services) = world(remote);
    let (pipeline, shown) = quick(focused, true);
    for _ in 0..reads {
        pipeline.refresh_channels(&services, None, "s2").await;
    }
    shown.replies.lock().unwrap().clone()
}

fn guest(lists: Vec<Vec<Value>>) -> Remote {
    Remote { lists: Mutex::new(lists), capabilities: vec!["chat-guest-view-v1"], me: Some("g1"), levels: json!({ "agents": [] }), ..Remote::default() }
}

fn two_reads() -> Vec<Vec<Value>> {
    vec![vec![chat("m2", 1, 0, "Hello")], vec![chat("m2", 2, 1, "See you at 8")]]
}

#[tokio::test]
async fn an_invited_guest_gets_the_message_of_the_chat_with_the_server_in_the_click() {
    let replies = remote_replies(guest(two_reads()), false).await;
    assert_eq!(replies.len(), 1);
    assert_eq!((replies[0].title.as_str(), replies[0].body.as_str()), ("Bob in Trip", "See you at 8"));
    assert_eq!(replies[0].opened_payload(), json!({ "serverId": "s2", "agentId": "c1", "threadId": null, "channelId": "c1" }));
}

#[tokio::test]
async fn a_joined_server_without_the_channel_list_stays_silent() {
    assert!(remote_replies(Remote { capabilities: vec![], ..guest(two_reads()) }, false).await.is_empty());
    assert_eq!(remote_replies(Remote { capabilities: vec!["channel-attention-v1"], ..guest(two_reads()) }, false).await.len(), 1);
}

#[tokio::test]
async fn the_own_message_from_another_device_is_silent_also_with_unread_messages() {
    let own = vec![vec![chat("m2", 1, 2, "Hello")], vec![chat("g1", 2, 3, "My answer")]];
    assert!(remote_replies(guest(own.clone()), false).await.is_empty());
    assert!(remote_replies(Remote { me: None, ..guest(vec![vec![chat("m2", 1, 2, "Hello")], vec![chat("g1", 2, 2, "My answer")]]) }, false).await.is_empty());
    assert_eq!(remote_replies(Remote { me: None, ..guest(own) }, false).await.len(), 1, "without the own id, a higher unread count is a message of another person");
}

#[tokio::test]
async fn a_muted_chat_and_mentions_only_keep_a_message_silent() {
    for level in ["nothing", "needs-me"] {
        let levels = json!({ "agents": [{ "agentId": "c1", "level": level }] });
        assert!(remote_replies(Remote { levels, ..guest(two_reads()) }, false).await.is_empty(), "{level}");
    }
    let other = json!({ "agents": [{ "agentId": "c9", "level": "nothing" }, { "agentId": "c1", "level": "all" }] });
    assert_eq!(remote_replies(Remote { levels: other, ..guest(two_reads()) }, false).await.len(), 1);
}

#[tokio::test]
async fn a_message_that_is_read_in_the_focused_app_is_silent_and_an_unread_one_notifies() {
    let mut read = two_reads();
    read.push(vec![chat("m2", 2, 0, "See you at 8")]);
    assert!(remote_replies(guest(read), true).await.is_empty(), "the open chat marks it read");
    let mut unread = two_reads();
    unread.push(unread[1].clone());
    let replies = remote_replies(guest(unread), true).await;
    assert_eq!(replies.len(), 1, "another chat is open: the message stays unread");
    assert_eq!(replies[0].body, "See you at 8");
}

#[tokio::test]
async fn fast_messages_of_one_chat_make_one_more_notification() {
    let mut lists = two_reads();
    lists.push(vec![chat("m2", 3, 2, "Second")]);
    lists.push(vec![chat("m2", 4, 3, "Third")]);
    lists.push(vec![chat("m2", 4, 3, "Third")]);
    let replies = remote_replies(guest(lists), false).await;
    let bodies: Vec<&str> = replies.iter().map(|reply| reply.body.as_str()).collect();
    assert_eq!(bodies, ["See you at 8", "Third (and 1 more message)"]);
}

#[test]
fn the_grouped_text_follows_the_preview_switch() {
    let t = Translator::for_locale("en");
    let plain = |text: &str| text.to_owned();
    assert_eq!(people_messages::body(&t, "a", 3, Some(&plain)), "a (and 2 more messages)");
    assert_eq!(people_messages::body(&t, "a", 3, None), "Sent 3 messages.");
    assert_eq!(people_messages::body(&t, "a", 1, None), "Sent a message.");
    assert_eq!(people_messages::chat_title(&t, "", "Trip"), "Trip");
    assert_eq!(people_messages::chat_title(&t, "", ""), "New message");
}

fn direct(id: &str, sender: &str, text: &str, created_at: &str) -> Value {
    json!({ "type": "team-direct-message", "memberIds": [sender, "m1"],
        "message": { "id": id, "threadId": "d1", "senderMemberId": sender, "recipientMemberId": "m1", "text": text, "createdAt": created_at, "sequence": 1 } })
}

fn thread(unread: i64, sender: &str, text: &str) -> Value {
    json!({ "threadId": "d1", "otherMemberId": "m2", "unreadCount": unread, "lastMessage": { "senderMemberId": sender, "text": text } })
}

fn now() -> String {
    jiff::Timestamp::now().to_string()
}

fn direct_world(threads: Vec<Value>) -> (Arc<Remote>, AppServices) {
    world(Remote { threads: Mutex::new(threads), levels: json!({ "agents": [] }), ..Remote::default() })
}

#[tokio::test]
async fn a_direct_message_notifies_with_the_sender_and_opens_the_conversation() {
    let (_remote, services) = direct_world(vec![thread(1, "m2", "Lunch?")]);
    let (pipeline, shown) = quick(false, true);
    pipeline.direct_message(&services, "local", &direct("x1", "m2", "Lunch?", &now())).await;
    pipeline.direct_message(&services, "local", &direct("x1", "m2", "Lunch?", &now())).await;
    let replies = shown.replies.lock().unwrap().clone();
    assert_eq!(replies.len(), 1, "the same message after a reconnect is silent");
    assert_eq!((replies[0].title.as_str(), replies[0].body.as_str()), ("Bob", "Lunch?"));
    assert_eq!(replies[0].opened_payload(), json!({ "serverId": "local", "agentId": "m2", "threadId": null, "directMemberId": "m2" }));
    let (hidden, shown) = quick(false, false);
    hidden.direct_message(&services, "local", &direct("x2", "m2", "Lunch?", &now())).await;
    assert_eq!(shown.replies.lock().unwrap()[0].body, "Sent a message.");
}

#[tokio::test]
async fn the_own_an_old_a_read_and_a_muted_direct_message_are_silent() {
    let (_remote, services) = direct_world(vec![thread(1, "m2", "Lunch?")]);
    let (pipeline, shown) = quick(false, true);
    pipeline.direct_message(&services, "local", &direct("own", "m1", "Yes", &now())).await;
    pipeline.direct_message(&services, "local", &direct("old", "m2", "Lunch?", "2020-01-01T00:00:00Z")).await;
    assert!(shown.replies.lock().unwrap().is_empty());
    let (_remote, read) = direct_world(vec![thread(0, "m2", "Lunch?")]);
    let (focused, shown) = quick(true, true);
    focused.direct_message(&read, "local", &direct("x3", "m2", "Lunch?", &now())).await;
    assert!(shown.replies.lock().unwrap().is_empty(), "the open conversation marks it read");
    let (_remote, muted) = world(Remote {
        threads: Mutex::new(vec![thread(1, "m2", "Lunch?")]),
        levels: json!({ "agents": [{ "agentId": "m2", "level": "nothing" }] }),
        ..Remote::default()
    });
    let (pipeline, shown) = quick(false, true);
    pipeline.direct_message(&muted, "local", &direct("x4", "m2", "Lunch?", &now())).await;
    assert!(shown.replies.lock().unwrap().is_empty());
}

#[tokio::test]
async fn fast_direct_messages_group_and_a_joined_server_is_named() {
    let (remote, services) = world(Remote {
        threads: Mutex::new(vec![thread(1, "m2", "One")]),
        levels: json!({ "agents": [] }),
        ..Remote::default()
    });
    let (pipeline, shown) = quick(false, true);
    pipeline.direct_message(&services, "s2", &direct("y1", "m2", "One", &now())).await;
    *remote.threads.lock().unwrap() = vec![thread(3, "m2", "Three")];
    let (two, three) = (direct("y2", "m2", "Two", &now()), direct("y3", "m2", "Three", &now()));
    tokio::join!(pipeline.direct_message(&services, "s2", &two), pipeline.direct_message(&services, "s2", &three));
    let replies = shown.replies.lock().unwrap().clone();
    let texts: Vec<(&str, &str)> = replies.iter().map(|reply| (reply.title.as_str(), reply.body.as_str())).collect();
    assert_eq!(texts, [("Studio: Bob", "One"), ("Studio: Bob", "Three (and 1 more message)")]);
    assert_eq!(replies[0].server_id, "s2");
}
