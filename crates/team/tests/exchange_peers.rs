//! A chat of another computer keeps the names of the agents and servers of a message with a third one.
use codebot_team::conversation::agent_task_conversation;
use codebot_team::v1_adapter::{decode_response, encode_response};
use serde_json::{Value, json};

fn chat() -> Value {
    json!({
        "agentId": "chief",
        "threadId": null,
        "activeTurnId": null,
        "revision": 1,
        "readState": { "unreadCount": 0, "firstUnreadMessageId": null, "throughMessageId": null },
        "messages": [{
            "id": "m1",
            "author": "agent",
            "text": "Done.",
            "createdAt": "2026-01-02T09:00:00.000Z",
            "status": "completed",
            "exchange": {
                "direction": "incoming",
                "messageId": "m1",
                "senderAgentId": "nova@h-studio",
                "recipientAgentIds": ["chief"],
                "replyToMessageId": null,
                "deliveries": [],
                "peers": [{ "id": "nova@h-studio", "name": "Nova", "server": "Studio PC" }],
            },
        }],
    })
}

#[test]
fn the_peers_of_an_exchange_reach_the_other_computer() {
    let path = "/v1/agents/chief/conversation";
    let sent = encode_response("GET", path, 200, &chat(), true).expect("encoded");
    let read = decode_response("GET", path, 200, &serde_json::from_str(&sent).expect("json")).expect("decoded");
    assert_eq!(read["messages"][0]["exchange"]["peers"], chat()["messages"][0]["exchange"]["peers"], "{read}");
    assert_eq!(read["messages"][0]["exchange"]["senderAgentId"], "nova@h-studio", "{read}");

    let thread = agent_task_conversation(Some(&chat())).expect("thread");
    assert_eq!(thread["messages"][0]["exchange"]["peers"], chat()["messages"][0]["exchange"]["peers"], "{thread}");
}
