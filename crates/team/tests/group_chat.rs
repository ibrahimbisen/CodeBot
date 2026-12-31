use codebot_team::audit::decode_audit_response;
use codebot_team::capabilities::registry;
use codebot_team::events::optional_team_event;
use codebot_team::side::{SideOptions, team_side_route_codec};
use codebot_team::wire::route_codec;
use serde_json::{Value, json};

const COMMAND: &str = "/v1/channels/commands";
const LIST: &str = "/v1/channels";

fn channel() -> Value {
    json!({
        "id": "chat-1", "name": "Team", "title": "", "instructions": "", "members": [], "leadAgentId": null,
        "archived": false, "revision": 3, "createdAt": "2026-12-17T10:00:00.000Z",
        "people": [{ "memberId": "m1", "since": "start" }, { "memberId": "m2", "since": 41 }],
        "talk": "people", "projectId": "project-1", "agentsAnswer": "auto"
    })
}

fn plain(mut value: Value, keys: &[&str]) -> Value {
    for key in keys {
        value.as_object_mut().unwrap().remove(*key);
    }
    value
}

fn on() -> SideOptions {
    SideOptions { group_chat: true, ..SideOptions::default() }
}

#[test]
fn the_capabilities_are_registered_last() {
    let placements = &registry().placements;
    let last: Vec<_> = placements[placements.len() - 21..].iter().map(|item| (item.name.as_str(), item.since, item.bootstrap)).collect();
    assert_eq!(last, vec![("group-chat-v1", 10, false), ("chat-email-invites-v1", 10, false), ("chat-guests-v1", 10, false), ("chat-guest-view-v1", 10, false), ("chat-invitations-v1", 10, false), ("visiting-agents-v1", 10, false), ("project-sharing-v1", 10, false), ("chat-commands-v1", 10, false), ("peer-agents-v1", 10, false), ("agent-checker-v1", 10, false), ("provider-account-order-v1", 10, false), ("chat-rewind-v1", 10, false), ("browser-view-files-v1", 10, false), ("provider-account-use-v1", 10, false), ("agent-background-stop-v1", 10, false), ("voice-server-v1", 10, false), ("remote-terminals-v1", 10, false), ("remote-dev-servers-v1", 10, false), ("conversation-changes-v1", 10, false), ("agent-thread-opening-v1", 10, false), ("machine-usage-v1", 10, false)]);
}

#[test]
fn a_channel_keeps_its_group_chat_fields_only_with_the_capability() {
    let codec = team_side_route_codec(COMMAND).unwrap();
    let source = channel();
    let without = codec.response(COMMAND, 200, &source, &SideOptions::default()).unwrap();
    assert_eq!(without, plain(source.clone(), &["people", "talk", "projectId", "agentsAnswer"]));
    assert_eq!(codec.response(COMMAND, 200, &source, &on()).unwrap(), source);
    let mut bad = source.clone();
    bad["people"] = json!([{ "memberId": "m1" }]);
    assert!(codec.response(COMMAND, 200, &bad, &on()).is_err());
    bad["people"] = json!([{ "memberId": "m1", "since": 1 }, { "memberId": "m1", "since": 2 }]);
    assert!(codec.response(COMMAND, 200, &bad, &on()).is_err());
    bad = source.clone();
    bad["talk"] = json!("robots");
    assert!(codec.response(COMMAND, 200, &bad, &on()).is_err());
    bad = source.clone();
    bad["agentsAnswer"] = json!("always");
    assert!(codec.response(COMMAND, 200, &bad, &on()).is_err());
    assert_eq!(codec.response(COMMAND, 200, &plain(source.clone(), &["agentsAnswer"]), &on()).unwrap(), plain(source.clone(), &["agentsAnswer"]), "a host before the field");
    let list = team_side_route_codec(LIST).unwrap();
    let summary = {
        let mut item = source.clone();
        item["unreadCount"] = json!(0);
        item["activeTasks"] = json!(0);
        item["lastMessage"] = Value::Null;
        item
    };
    assert_eq!(list.response(LIST, 200, &json!([summary]), &on()).unwrap(), json!([summary]));
}

#[test]
fn a_save_and_a_send_keep_their_group_chat_fields_only_with_the_capability() {
    let codec = team_side_route_codec(COMMAND).unwrap();
    let draft = json!({
        "name": "Team", "title": "", "instructions": "", "members": [], "leadAgentId": null,
        "people": [{ "memberId": "m1" }, { "memberId": "m2", "since": "start" }], "talk": "people", "agentsAnswer": "mention"
    });
    let save = json!({ "type": "save", "operationId": "op-1", "channelId": "chat-1", "draft": draft });
    assert_eq!(codec.request(COMMAND, &save, &on()).unwrap(), save);
    let mut stripped = save.clone();
    stripped["draft"] = plain(draft, &["people", "talk", "agentsAnswer"]);
    assert_eq!(codec.request(COMMAND, &save, &SideOptions::default()).unwrap(), stripped);
    let send = json!({
        "type": "send", "operationId": "op-2", "channelId": "chat-1", "text": "hello", "recipientAgentId": null,
        "replyToMessageId": null, "attachmentDraftIds": [], "mentionMemberIds": ["m2"], "askAgents": true
    });
    assert_eq!(codec.request(COMMAND, &send, &on()).unwrap(), send);
    assert_eq!(codec.request(COMMAND, &send, &SideOptions::default()).unwrap(), plain(send.clone(), &["mentionMemberIds", "askAgents"]));
    let mut twice = send.clone();
    twice["mentionMemberIds"] = json!(["m2", "m2"]);
    assert!(codec.request(COMMAND, &twice, &on()).is_err());
}

#[test]
fn the_routes_decode() {
    let set = route_codec("/v1/channels/people/set").expect("the people route has a codec");
    let request = json!({ "channelId": "chat-1", "revision": 3, "people": [{ "memberId": "m1" }, { "memberId": "m2", "since": "start" }], "talk": "people" });
    let mut later = request.clone();
    later["extra"] = json!(1);
    assert_eq!(set.decode_request(&later).unwrap(), request);
    let mut wrong = request.clone();
    wrong["people"] = json!([{ "memberId": "m1", "since": "later" }]);
    assert!(set.decode_request(&wrong).is_err());
    wrong = request.clone();
    wrong["revision"] = json!(-1);
    assert!(set.decode_request(&wrong).is_err());
    let answer = json!({ "channelId": "chat-1", "revision": 4 });
    assert_eq!(set.decode_response(200, &answer).unwrap(), answer);
    let typing = route_codec("/v1/channels/typing").unwrap();
    let body = json!({ "channelId": "chat-1", "typing": true });
    assert_eq!(typing.decode_request(&body).unwrap(), body);
    assert!(typing.decode_request(&json!({ "channelId": "chat-1" })).is_err());
    let people = route_codec("/v1/team/people").unwrap();
    let list = json!({ "people": [{ "memberId": "m1", "name": "Ann" }, { "memberId": "m2", "name": "Ben", "avatarUrl": null }] });
    assert_eq!(people.decode_response(200, &list).unwrap(), list);
    assert!(people.decode_response(200, &json!({ "people": [{ "memberId": "m1" }] })).is_err());
}

#[test]
fn the_events_decode() {
    let typed = json!({ "type": "channel-typing", "channelId": "chat-1", "memberId": "m1", "typing": true });
    let mut later = typed.clone();
    later["names"] = json!(["left out"]);
    assert_eq!(optional_team_event(&later, false).unwrap(), Some(typed.clone()));
    let mut wrong = typed.clone();
    wrong["typing"] = json!("yes");
    assert!(optional_team_event(&wrong, false).is_err());
    let changed = json!({ "type": "channel-people-changed", "channelId": "chat-1" });
    assert_eq!(optional_team_event(&changed, false).unwrap(), Some(changed));
    assert!(optional_team_event(&json!({ "type": "channel-people-changed" }), false).is_err());
}

#[test]
fn the_audit_kinds_decode() {
    let name = json!({ "id": "x", "name": "X" });
    let log = |change: &Value| json!({ "entries": [{ "id": "e", "at": "2026-12-17T10:00:00.000Z", "actor": null, "change": change }] });
    for kind in ["chat-person-added", "chat-person-removed"] {
        let change = json!({ "kind": kind, "channel": name, "member": name });
        assert_eq!(decode_audit_response(200, &log(&change)).unwrap(), log(&change));
    }
    assert!(decode_audit_response(200, &log(&json!({ "kind": "chat-person-added", "channel": name }))).is_err());
}
