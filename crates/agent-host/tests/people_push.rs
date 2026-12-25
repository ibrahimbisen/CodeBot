//! Phone pushes of messages of people: a direct message and a message of a group chat go to the away phones of the
//! people who get the message, on the host that holds the message. No push to the sender, to an open phone, to a muted
//! chat or server, and none from the member's own computer for a message of a remote server (no double push).
use codebot_agent_host::push_notifications::{DIRECT_PUSH_EVENT, Later, PushNotifications, PushPorts, Sent, Viewer};
use codebot_agent_host::reply_notifications::content::Levels;
use codebot_agent_host::{AgentHost, AgentHostConfig};
use codebot_app_services::AppServices;
use codebot_db::endpoints::MainDb;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Default)]
struct Ports {
    sent: Mutex<Vec<Value>>,
    levels: Mutex<HashMap<String, (Option<String>, Levels)>>,
}

impl PushPorts for Ports {
    fn member_active(&self, _: &str) -> bool {
        true
    }
    fn hidden_agents(&self, _: &str, _: i64, _: &[Value]) -> HashSet<String> {
        HashSet::new()
    }
    fn member_levels(&self, member_id: &str) -> (Option<String>, Levels) {
        self.levels.lock().unwrap().get(member_id).cloned().unwrap_or_default()
    }
    fn last_use_elsewhere(&self, _: &str, _: &str) -> Option<u64> {
        None
    }
    fn at_host_computer<'a>(&'a self, _: &'a str, _: Option<&'a Value>) -> Later<'a, bool> {
        Box::pin(async { false })
    }
    fn workflow_detail<'a>(&'a self, _: &'a str) -> Later<'a, Option<(Value, String)>> {
        Box::pin(async { None })
    }
    fn workflow_allows(&self, _: &str, _: i64, _: &[Value], _: &Value, _: &str) -> bool {
        false
    }
    fn send(&self, request: Value) -> Sent<'_> {
        let android = request["platform"] == "android";
        self.sent.lock().unwrap().push(request);
        Box::pin(async move { Ok(if android { "unavailable" } else { "sent" }) })
    }
    fn member_name(&self, member_id: &str) -> Option<String> {
        Some(member_id.to_uppercase())
    }
}

struct Setup {
    _folder: tempfile::TempDir,
    host: Arc<AgentHost>,
    ports: Arc<Ports>,
    push: Arc<PushNotifications>,
}

async fn setup() -> Setup {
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
    let ports = Arc::new(Ports::default());
    let push = PushNotifications::new(&host, tokio::runtime::Handle::current(), ports.clone(), &folder.path().join("userData"));
    push.start();
    Setup { _folder: folder, host, ports, push }
}

fn phone(setup: &Setup, session: &str, member: &str, away: bool, token: &str) {
    let value = json!({
        "serverId": "server-1",
        "token": token,
        "environment": "production",
        "secret": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
        "locale": "en",
        "away": away,
        "level": "all",
        "mutedUntil": null,
        "preview": true,
        "sound": "default",
        "liveActivityStartedAt": null,
    });
    let viewer = Viewer { member_id: member.into(), protocol: 10, capabilities: vec![] };
    setup.push.register(session, viewer, false, &value).unwrap();
}

fn direct(setup: &Setup, sender: &str, recipient: &str) {
    let message = json!({ "id": "m1", "threadId": "t1", "senderMemberId": sender, "recipientMemberId": recipient, "text": "hello" });
    let event = json!({ "type": "team-direct-message", "message": message, "memberIds": [sender, recipient] });
    setup.host.services().host_events().publish(DIRECT_PUSH_EVENT, &json!([event]));
}

async fn sent_after(setup: &Setup, count: usize) -> Vec<String> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while setup.ports.sent.lock().unwrap().len() < count && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    sent_to(setup).await
}

async fn sent_to(setup: &Setup) -> Vec<String> {
    tokio::time::sleep(Duration::from_millis(300)).await;
    let sent = setup.ports.sent.lock().unwrap();
    sent.iter().map(|request| request["push"]["sessionId"].as_str().unwrap_or_default().to_string()).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_direct_message_goes_to_the_away_phone_of_the_recipient_only() {
    let setup = setup().await;
    phone(&setup, "brother-phone", "brother", true, "token-b");
    phone(&setup, "owner-phone", "owner", true, "token-o");
    direct(&setup, "owner", "brother");
    assert_eq!(sent_after(&setup, 1).await, vec!["brother-phone"], "the recipient gets it, the sender does not");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_direct_message_does_not_go_to_an_open_phone() {
    let setup = setup().await;
    phone(&setup, "brother-phone", "brother", false, "token-b");
    direct(&setup, "owner", "brother");
    assert!(sent_to(&setup).await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_direct_message_does_not_go_when_the_chat_or_the_server_is_muted() {
    let setup = setup().await;
    phone(&setup, "brother-phone", "brother", true, "token-b");
    setup.ports.levels.lock().unwrap().insert("brother".into(), (None, [("owner".to_string(), "nothing".to_string())].into()));
    direct(&setup, "owner", "brother");
    assert!(sent_to(&setup).await.is_empty(), "the chat with the sender is muted");
    setup.ports.levels.lock().unwrap().insert("brother".into(), (Some("nothing".into()), Levels::default()));
    direct(&setup, "owner", "brother");
    assert!(sent_to(&setup).await.is_empty(), "the server is muted");
    setup.ports.levels.lock().unwrap().insert("brother".into(), (Some("all".into()), Levels::default()));
    direct(&setup, "owner", "brother");
    assert_eq!(sent_after(&setup, 1).await, vec!["brother-phone"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_group_chat_message_of_a_person_goes_to_the_away_people_not_to_the_sender() {
    let setup = setup().await;
    phone(&setup, "brother-phone", "brother", true, "token-b");
    phone(&setup, "owner-phone", "owner", true, "token-o");
    phone(&setup, "guest-phone", "guest", true, "token-g");
    let message = json!({
        "channelId": "c1", "channelName": "Family", "messageId": "x1", "senderId": "owner", "senderName": "Owner",
        "text": "dinner?", "people": ["owner", "brother"], "mentions": [],
    });
    setup.host.services().agent_events().publish(codebot_agent_host::channels::people::CHAT_PUSH_EVENT, &json!([message]));
    assert_eq!(sent_after(&setup, 1).await, vec!["brother-phone"], "not the sender, not a person outside the chat");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_remote_message_on_the_member_computer_sends_no_second_push() {
    // The member's own computer gets the message of a remote server as a server event. The remote host owns the push
    // (the phone registers with it), so this computer sends none.
    let setup = setup().await;
    phone(&setup, "brother-phone", "owner", true, "token-b");
    let message = json!({ "id": "m1", "threadId": "t1", "senderMemberId": "other", "recipientMemberId": "owner", "text": "hi" });
    let event = json!({ "type": "team-direct-message", "message": message, "memberIds": ["other", "owner"] });
    setup.host.services().server_events().publish("directMessage", &json!(["remote-1", event]));
    assert!(sent_to(&setup).await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn one_phone_gets_one_push_for_one_message() {
    let setup = setup().await;
    // The same phone (token) registers again with a new session: the old registration goes.
    phone(&setup, "phone-old", "brother", true, "token-b");
    phone(&setup, "phone-new", "brother", true, "token-b");
    direct(&setup, "owner", "brother");
    assert_eq!(sent_after(&setup, 1).await, vec!["phone-new"]);
}

/// Sends nothing to Android, as an account service without a Firebase key.
#[tokio::test(flavor = "multi_thread")]
async fn a_service_without_android_push_still_sends_to_iphones() {
    let setup = setup().await;
    phone(&setup, "brother-iphone", "brother", true, "token-b");
    let android = json!({
        "serverId": "server-1", "token": "token-a", "secret": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
        "locale": "en", "away": true, "level": "all", "mutedUntil": null, "preview": true, "sound": "default",
    });
    let viewer = Viewer { member_id: "brother".into(), protocol: 10, capabilities: vec![] };
    setup.push.register("brother-android", viewer, true, &android).unwrap();
    direct(&setup, "owner", "brother");
    sent_after(&setup, 2).await;
    setup.ports.sent.lock().unwrap().clear();
    let message = json!({ "id": "m2", "threadId": "t1", "senderMemberId": "owner", "recipientMemberId": "brother", "text": "again" });
    let event = json!({ "type": "team-direct-message", "message": message, "memberIds": ["owner", "brother"] });
    setup.host.services().host_events().publish(DIRECT_PUSH_EVENT, &json!([event]));
    assert_eq!(sent_after(&setup, 1).await, vec!["brother-iphone"], "the Android pause must not stop the iPhone");
}
