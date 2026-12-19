use super::{Context, Group};
use codebot_bridge::protocol::RpcError;
use codebot_bridge::server::Registry;
use serde_json::{Value, json};

pub const GROUP: Group = Group {
    name: "chatInvitations",
    requests: &[
        "people:directory",
        "chat-invitations:list",
        "chat-invitations:seen",
        "chat-invitations:accept",
        "chat-invitations:decline",
        "chat-invitations:blocks",
        "chat-invitations:unblock",
    ],
    remote: &[],
    events: &["chat-invitations:changed"],
    register,
};

fn register(registry: &mut Registry, _context: &Context) {
    registry.register("people:directory", |_call| async { Ok(json!({ "scope": "none", "people": [], "truncated": false })) });
    registry.register("chat-invitations:list", |_call| async { Ok(json!({ "supported": false, "invitations": [] })) });
    registry.register("chat-invitations:seen", |_call| async { Ok(Value::Null) });
    registry.register("chat-invitations:accept", |_call| async {
        Err(RpcError::internal(codebot_agent_host::texts::text("error.chat.serverTooOld")))
    });
    registry.register("chat-invitations:decline", |_call| async { Ok(Value::Null) });
    registry.register("chat-invitations:blocks", |_call| async { Ok(json!({ "people": [] })) });
    registry.register("chat-invitations:unblock", |_call| async { Ok(Value::Null) });
}
