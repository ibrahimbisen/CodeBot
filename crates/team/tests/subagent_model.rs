//! The model and the parent of a subagent card go from the host to the client of a joined server. The test runs the
//! host encoder and then the client decoder of each path that carries a card.
use codebot_team::conversation::agent_task_conversation;
use codebot_team::event_adapter::{decode_current_event, encode_current_event, EventOptions, Version};
use codebot_team::v1_http::events::EventDecode;
use codebot_team::v1_http::V8_BASE;
use codebot_team::v4_adapter::{ResponseOptions, V8};
use serde_json::{json, Value};

const AT: &str = "2026-12-22T10:00:00.000Z";

fn card(id: &str, more: Value) -> Value {
    let mut card = json!({ "id": id, "title": "Look", "agentType": null, "prompt": null, "status": "running",
        "startedAt": AT, "endedAt": null, "steps": [{ "id": "p1", "kind": "command", "text": "ls" }], "error": null });
    card.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    card
}

fn snapshot(cards: Value) -> Value {
    json!({ "agentId": "a1", "threadId": "th1", "activeTurnId": null, "revision": 1,
        "readState": { "unreadCount": 0, "firstUnreadMessageId": null, "throughMessageId": null }, "messages": [{ "id": "m1",
        "turnId": "u1", "author": "assistant", "text": "", "createdAt": AT, "status": "completed",
        "itemType": "subagents", "subagents": cards }] })
}

fn host_cards() -> Value {
    json!([
        card("s1", json!({ "model": "claude-sonnet-5-6", "effort": "max", "taskId": "k1" })),
        card("s2", json!({ "model": "claude-haiku-5-5", "parentId": "s1" })),
        card("s3", json!({ "model": "  ", "effort": " " })),
        card("s4", json!({ "parentId": "s4" })),
    ])
}

/// What a client gets: no `taskId` (a joined server has no route for its controls), no empty model, no self parent.
fn client_cards() -> Value {
    json!([
        card("s1", json!({ "model": "claude-sonnet-5-6", "effort": "max" })),
        card("s2", json!({ "model": "claude-haiku-5-5", "parentId": "s1" })),
        card("s3", json!({})),
        card("s4", json!({})),
    ])
}

#[test]
fn the_conversation_response_keeps_the_model() {
    let path = "/v1/agents/a1/conversation";
    let options = ResponseOptions { subagents: true, ..Default::default() };
    let sent = V8.encode_response("GET", path, 200, &snapshot(host_cards()), &options).unwrap();
    let sent: Value = serde_json::from_str(&sent).unwrap();
    assert_eq!(sent["messages"][0]["subagents"], client_cards());
    let got = V8.decode_response("GET", path, 200, &sent).unwrap();
    assert_eq!(got["messages"][0]["subagents"], client_cards());
}

#[test]
fn the_conversation_event_keeps_the_model() {
    let event = json!({ "type": "conversation", "snapshot": snapshot(host_cards()) });
    let options = EventOptions { subagents: true, ..EventOptions::default() };
    let sent = encode_current_event(Version::V8, &V8_BASE, &event, &options).unwrap().unwrap();
    let sent: Value = serde_json::from_str(&sent).unwrap();
    assert_eq!(sent["snapshot"]["messages"][0]["subagents"], client_cards());
    let EventDecode::Known(got) = decode_current_event(Version::V8, &sent).unwrap() else { panic!("not known") };
    assert_eq!(got["snapshot"]["messages"][0]["subagents"], client_cards());
}

#[test]
fn the_thread_conversation_keeps_the_model() {
    let got = agent_task_conversation(Some(&snapshot(host_cards()))).unwrap();
    assert_eq!(got["messages"][0]["subagents"], client_cards());
}

/// The snapshot as a host puts it on the wire.
fn wire(cards: Value) -> Value {
    let mut wire = snapshot(cards);
    let agent = wire.as_object_mut().unwrap().remove("agentId").unwrap();
    wire["botId"] = agent;
    wire
}

/// A host before this change sends no model. The client shows no name then, and does not fail.
#[test]
fn a_card_of_an_older_host_has_no_model() {
    let old = json!([card("s1", json!({}))]);
    let got = V8.decode_response("GET", "/v1/agents/a1/conversation", 200, &wire(old.clone())).unwrap();
    assert_eq!(got["messages"][0]["subagents"], old);
}

/// A model in a shape that the card does not take is left out. It does not refuse the conversation.
#[test]
fn a_bad_model_is_left_out() {
    let sent = wire(json!([card("s1", json!({ "model": 5, "effort": 5, "parentId": 7 }))]));
    let got = V8.decode_response("GET", "/v1/agents/a1/conversation", 200, &sent).unwrap();
    assert_eq!(got["messages"][0]["subagents"], json!([card("s1", json!({}))]));
}
