use super::*;

fn chat(author_kind: &str, author: &str, at: i64, unread: i64, text: &str) -> Value {
    json!({ "id": "c1", "name": "Trip", "unreadCount": unread, "openTasks": 0, "archived": false,
        "people": [{ "memberId": "m1", "since": "start" }, { "memberId": "m2", "since": "start" }],
        "lastMessage": { "authorName": "Bob", "author": { "kind": author_kind, "id": author }, "status": "completed", "at": at, "text": text },
        "threads": [] })
}

struct Lists(Mutex<Vec<Vec<Value>>>);

#[async_trait(?Send)]
impl Local for Lists {
    fn channel_for_thread(&self, _thread_id: &str) -> Option<Channel> {
        None
    }
    async fn list_channels(&self) -> Option<Vec<Value>> {
        let mut reads = self.0.lock().unwrap();
        if reads.len() > 1 { Some(reads.remove(0)) } else { reads.first().cloned() }
    }
}

async fn shown_after(world: &World, lists: Vec<Vec<Value>>, desktop: bool, preview: bool) -> Vec<Reply> {
    let reads = lists.len();
    let local = Lists(Mutex::new(lists));
    let (pipeline, shown) = pipeline(desktop, preview, false);
    let services = services(world);
    for _ in 0..reads {
        pipeline.refresh_channels(&services, Some(&local), world.server_id).await;
    }
    shown.replies.lock().unwrap().clone()
}

fn before_and_after() -> Vec<Vec<Value>> {
    vec![vec![chat("member", "m2", 1, 0, "Hello")], vec![chat("member", "m2", 2, 1, "See you at 8")]]
}

#[tokio::test]
async fn a_message_of_a_person_in_a_chat_notifies_with_the_sender_and_the_chat() {
    let replies = shown_after(&WORLD, before_and_after(), true, true).await;
    assert_eq!(replies.len(), 1);
    assert_eq!((replies[0].title.as_str(), replies[0].body.as_str()), ("Bob in Trip", "See you at 8"));
    assert_eq!(replies[0].opened_payload(), json!({ "serverId": "local", "agentId": "c1", "threadId": null, "channelId": "c1" }));
}

#[tokio::test]
async fn the_text_of_a_message_is_hidden_when_previews_are_off() {
    let replies = shown_after(&WORLD, before_and_after(), true, false).await;
    assert_eq!(replies.len(), 1);
    assert_eq!((replies[0].title.as_str(), replies[0].body.as_str()), ("Bob in Trip", "Sent a message."));
}

#[tokio::test]
async fn a_message_notifies_once_also_when_the_list_is_read_again() {
    let mut lists = before_and_after();
    lists.push(lists[1].clone());
    lists.push(lists[1].clone());
    assert_eq!(shown_after(&WORLD, lists, true, true).await.len(), 1);
    assert!(shown_after(&WORLD, vec![before_and_after().remove(1)], true, true).await.is_empty(), "the first read only remembers");
}

#[tokio::test]
async fn the_own_message_and_a_read_message_do_not_notify() {
    let own = vec![vec![chat("member", "m2", 1, 0, "Hello")], vec![chat("member", "m1", 2, 0, "My answer")]];
    assert!(shown_after(&WORLD, own, true, true).await.is_empty());
}

#[tokio::test]
async fn the_switch_the_server_level_and_the_server_mute_keep_a_message_silent() {
    assert!(shown_after(&WORLD, before_and_after(), false, true).await.is_empty(), "desktop notifications off");
    assert!(shown_after(&World { muted: true, ..WORLD }, before_and_after(), true, true).await.is_empty(), "the server is muted");
    assert!(shown_after(&World { level: "nothing", ..WORLD }, before_and_after(), true, true).await.is_empty());
    assert_eq!(shown_after(&World { level: "needs-me", ..WORLD }, before_and_after(), true, true).await.len(), 1, "a person is not an agent reply");
}
