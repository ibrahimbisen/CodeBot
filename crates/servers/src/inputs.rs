//! The payload checks of the `servers` handlers (`src/main/ipc/server-inputs.ts`, `validation.ts`,
//! `agent-inputs.ts`), with the same error texts. Lengths are JavaScript lengths (UTF-16 code units) and "blank" is
//! JavaScript `trim` whitespace, so the same payload passes or fails on both sides. A refused payload is a plain
//! `Error` (no reference).
use crate::error::{Failure, Outcome};
use serde_json::{Map, Value, json};

/// `INPUT_LIMITS.identifier`.
pub const IDENTIFIER: usize = 128;
/// `INPUT_LIMITS.email`.
pub const EMAIL: usize = 254;
/// `INPUT_LIMITS.inviteUrl`.
pub const INVITE_URL: usize = 4_096;
/// `INPUT_LIMITS.directMessageText`.
pub const DIRECT_MESSAGE_TEXT: usize = 20_000;
/// `SERVER_MUTE_DURATIONS_MS`.
pub const SERVER_MUTE_DURATIONS_MS: [f64; 5] =
    [15.0 * 60_000.0, 60.0 * 60_000.0, 3.0 * 60.0 * 60_000.0, 8.0 * 60.0 * 60_000.0, 24.0 * 60.0 * 60_000.0];
/// `SERVER_NOTIFICATION_LEVELS`.
pub const SERVER_NOTIFICATION_LEVELS: [&str; 3] = ["all", "needs-me", "nothing"];
/// `Number.MAX_SAFE_INTEGER`.
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

fn refuse<T>(message: impl Into<String>) -> Outcome<T> {
    Err(Failure::plain(message))
}

fn js_length(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `isObject`: a plain object.
fn object(value: &Value) -> Option<&Map<String, Value>> {
    value.as_object()
}

/// `requireString(value, field, maxLength)`.
pub fn require_string(value: Option<&Value>, field: &str, max: usize) -> Outcome<String> {
    let text = match value {
        Some(Value::String(text)) if !codebot_team::js::js_trim(text).is_empty() => text,
        _ => return refuse(format!("{field} is required.")),
    };
    if js_length(text) > max {
        return refuse(format!("{field} is too long."));
    }
    Ok(text.clone())
}

/// `stringPayload(field, maxLength)`.
pub fn string_payload(value: &Value, field: &str, max: usize) -> Outcome<String> {
    require_string(Some(value), field, max)
}

/// `parseAgentRequest` + `agentRequest(decode)`: the server, then the decoded payload.
pub fn agent_request<T>(value: &Value, decode: impl FnOnce(&Value) -> Outcome<T>) -> Outcome<(String, T)> {
    let Some(record) = object(value) else { return refuse("Invalid agent request.") };
    let server_id = require_string(record.get("serverId"), "serverId", IDENTIFIER)?;
    let payload = record.get("payload").unwrap_or(&Value::Null);
    Ok((server_id, decode(payload)?))
}

/// `agentScope`.
pub fn agent_scope(value: &Value) -> Outcome<String> {
    agent_request(value, |_| Ok(())).map(|(server_id, ())| server_id)
}

fn number(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64)
}

fn is_integer(value: f64) -> bool {
    value.is_finite() && value.fract() == 0.0
}

/// `parseSetServerMuted`: `(serverId, muted, durationMs)`.
pub fn set_server_muted(value: &Value) -> Outcome<(String, bool, Option<f64>)> {
    let Some(record) = object(value) else { return refuse("Invalid server mute setting.") };
    let Some(muted) = record.get("muted").and_then(Value::as_bool) else {
        return refuse("Invalid server mute setting.");
    };
    let server_id = require_string(record.get("serverId"), "serverId", IDENTIFIER)?;
    let Some(duration) = record.get("durationMs") else { return Ok((server_id, muted, None)) };
    match number(Some(duration)) {
        Some(duration) if muted && SERVER_MUTE_DURATIONS_MS.contains(&duration) => Ok((server_id, true, Some(duration))),
        _ => refuse("Invalid server mute duration."),
    }
}

/// `parseSetServerHidden`.
pub fn set_server_hidden(value: &Value) -> Outcome<(String, bool)> {
    let Some(record) = object(value) else { return refuse("Invalid server hidden setting.") };
    let Some(hidden) = record.get("hidden").and_then(Value::as_bool) else {
        return refuse("Invalid server hidden setting.");
    };
    Ok((require_string(record.get("serverId"), "serverId", IDENTIFIER)?, hidden))
}

pub fn set_server_usage_handoff(value: &Value) -> Outcome<(String, bool)> {
    let Some(record) = object(value) else { return refuse("Invalid usage handoff setting.") };
    let Some(on) = record.get("on").and_then(Value::as_bool) else {
        return refuse("Invalid usage handoff setting.");
    };
    Ok((require_string(record.get("serverId"), "serverId", IDENTIFIER)?, on))
}

/// `parseSetServerNotificationLevel`.
pub fn set_server_notification_level(value: &Value) -> Outcome<(String, String)> {
    let level = object(value)
        .and_then(|record| record.get("level"))
        .and_then(Value::as_str)
        .filter(|level| SERVER_NOTIFICATION_LEVELS.contains(level));
    let (Some(record), Some(level)) = (object(value), level) else {
        return refuse("Invalid server notification level.");
    };
    Ok((require_string(record.get("serverId"), "serverId", IDENTIFIER)?, level.to_string()))
}

/// `parseReorderServers`.
pub fn reorder_servers(value: &Value) -> Outcome<Vec<String>> {
    let Some(ids) = object(value).and_then(|record| record.get("serverIds")).and_then(Value::as_array) else {
        return refuse("Invalid server order.");
    };
    let mut server_ids = Vec::with_capacity(ids.len());
    for id in ids {
        server_ids.push(require_string(Some(id), "serverId", IDENTIFIER)?);
    }
    let unique: std::collections::HashSet<&String> = server_ids.iter().collect();
    if unique.len() != server_ids.len() {
        return refuse("Duplicate server ids.");
    }
    Ok(server_ids)
}

/// `parseJoinServer`: the invite link.
pub fn join_server(value: &Value) -> Outcome<String> {
    let Some(record) = object(value) else { return refuse("Invitation details are required.") };
    require_string(record.get("inviteUrl"), "inviteUrl", INVITE_URL)
}

/// `parseLoginServer`: the server.
pub fn login_server(value: &Value) -> Outcome<String> {
    let Some(record) = object(value) else { return refuse("Login details are required.") };
    require_string(record.get("serverId"), "serverId", IDENTIFIER)
}

/// `CreateTeamInviteInput`.
#[derive(Debug, Clone, PartialEq)]
pub struct CreateInvite {
    pub role: String,
    pub email: Option<String>,
    pub permanent: bool,
}

impl CreateInvite {
    /// `{ role, email?, permanent? }` (the request body of the host).
    pub fn to_value(&self) -> Value {
        let mut out = Map::new();
        out.insert("role".into(), json!(self.role));
        if let Some(email) = &self.email {
            out.insert("email".into(), json!(email));
        }
        if self.permanent {
            out.insert("permanent".into(), json!(true));
        }
        Value::Object(out)
    }
}

/// `parseCreateTeamInvite`.
pub fn create_team_invite(value: &Value) -> Outcome<CreateInvite> {
    let Some(record) = object(value) else { return refuse("Invitation details are required.") };
    let role = match record.get("role").and_then(Value::as_str) {
        Some(role @ ("admin" | "member")) => role.to_string(),
        _ => return refuse("Unknown team role."),
    };
    let email = match record.get("email") {
        None => None,
        Some(Value::String(email)) => Some(email),
        Some(_) => return refuse("Invalid invitation email."),
    };
    if email.is_some_and(|email| js_length(email) > EMAIL) {
        return refuse("Invitation email is too long.");
    }
    let permanent = match record.get("permanent") {
        None => false,
        Some(Value::Bool(permanent)) => *permanent,
        Some(_) => return refuse("Invalid permanent invitation flag."),
    };
    let email = email.map(|email| codebot_team::js::js_trim(email).to_string()).filter(|email| !email.is_empty());
    Ok(CreateInvite { role, email, permanent })
}

/// `parseUpdateTeamMember`: `{ memberId, role?, disabled? }`.
pub fn update_team_member(value: &Value) -> Outcome<Value> {
    let Some(record) = object(value) else { return refuse("Invalid team member update.") };
    let role = match record.get("role") {
        None => None,
        Some(Value::String(role)) if role == "admin" || role == "member" => Some(role.clone()),
        Some(_) => return refuse("Invalid team member role."),
    };
    let disabled = match record.get("disabled") {
        None => None,
        Some(Value::Bool(disabled)) => Some(*disabled),
        Some(_) => return refuse("Invalid team member state."),
    };
    let mut out = Map::new();
    out.insert("memberId".into(), json!(require_string(record.get("memberId"), "memberId", IDENTIFIER)?));
    if let Some(role) = role {
        out.insert("role".into(), json!(role));
    }
    if let Some(disabled) = disabled {
        out.insert("disabled".into(), json!(disabled));
    }
    Ok(Value::Object(out))
}

/// `parseSetTeamTyping`: `{ agentId, typing }`.
pub fn set_team_typing(value: &Value) -> Outcome<Value> {
    let Some(record) = object(value) else { return refuse("Invalid typing state.") };
    let Some(typing) = record.get("typing").and_then(Value::as_bool) else { return refuse("Invalid typing state.") };
    let agent = record.get("agentId");
    if !matches!(agent, Some(Value::Null | Value::String(_))) {
        return refuse("Invalid typing agent.");
    }
    let empty = match agent {
        Some(Value::String(text)) => text.is_empty(),
        _ => true,
    };
    if typing && empty {
        return refuse("A typing agent is required.");
    }
    let agent_id = match agent {
        Some(Value::Null) => Value::Null,
        other => json!(require_string(other, "agentId", IDENTIFIER)?),
    };
    Ok(json!({ "agentId": agent_id, "typing": typing }))
}

/// `parseReadDirectConversationPage`: `(memberId, anchor, limit)`.
pub fn read_direct_conversation_page(value: &Value) -> Outcome<(String, Value, u32)> {
    let Some(record) = object(value) else { return refuse("Invalid direct-message page request.") };
    let mut anchor = json!({ "type": "latest" });
    if let Some(given) = record.get("anchor") {
        let Some(kind) = given.as_object().and_then(|anchor| anchor.get("type")).and_then(Value::as_str) else {
            return refuse("Invalid direct-message page anchor.");
        };
        match kind {
            "before" => anchor = json!({ "type": "before", "cursor": require_string(given.get("cursor"), "cursor", 2048)? }),
            "around" => {
                anchor = json!({
                    "type": "around",
                    "messageId": require_string(given.get("messageId"), "messageId", IDENTIFIER)?,
                });
            }
            "latest" => {}
            _ => return refuse("Invalid direct-message page anchor."),
        }
    }
    let limit = match record.get("limit") {
        None | Some(Value::Null) => Some(50.0),
        Some(other) => other.as_f64(),
    };
    let Some(limit) = limit.filter(|limit| is_integer(*limit) && (1.0..=100.0).contains(limit)) else {
        return refuse("The direct-message page limit must be between 1 and 100.");
    };
    let member_id = require_string(record.get("memberId"), "memberId", IDENTIFIER)?;
    Ok((member_id, anchor, limit as u32))
}

/// `parseSendDirectMessage`: `{ memberId, text, clientMessageId }`.
pub fn send_direct_message(value: &Value) -> Outcome<Value> {
    let Some(record) = object(value) else { return refuse("Direct message details are required.") };
    Ok(json!({
        "memberId": require_string(record.get("memberId"), "memberId", IDENTIFIER)?,
        "text": require_string(record.get("text"), "text", DIRECT_MESSAGE_TEXT)?,
        "clientMessageId": require_string(record.get("clientMessageId"), "clientMessageId", IDENTIFIER)?,
    }))
}

/// `parseMarkDirectRead`: `{ memberId, throughSequence }`.
pub fn mark_direct_read(value: &Value) -> Outcome<Value> {
    let Some(record) = object(value) else { return refuse("Invalid direct-message read request.") };
    let Some(through) = record.get("throughSequence").filter(|value| value.is_number()) else {
        return refuse("Invalid direct-message read request.");
    };
    let sequence = through.as_f64().unwrap_or(f64::NAN);
    if !is_integer(sequence) || sequence.abs() > MAX_SAFE_INTEGER || sequence < 0.0 {
        return refuse("Invalid direct-message read boundary.");
    }
    Ok(json!({
        "memberId": require_string(record.get("memberId"), "memberId", IDENTIFIER)?,
        "throughSequence": through,
    }))
}

/// `parseDirectTyping`: `{ memberId, typing }`.
pub fn direct_typing(value: &Value) -> Outcome<Value> {
    let Some(record) = object(value) else { return refuse("Invalid direct typing state.") };
    let Some(typing) = record.get("typing").and_then(Value::as_bool) else {
        return refuse("Invalid direct typing state.");
    };
    Ok(json!({ "memberId": require_string(record.get("memberId"), "memberId", IDENTIFIER)?, "typing": typing }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message<T: std::fmt::Debug>(outcome: Outcome<T>) -> String {
        outcome.unwrap_err().message()
    }

    #[test]
    fn the_checks_have_the_typescript_texts() {
        assert_eq!(message(string_payload(&json!(" "), "serverId", IDENTIFIER)), "serverId is required.");
        assert_eq!(message(string_payload(&json!("x".repeat(129)), "serverId", IDENTIFIER)), "serverId is too long.");
        assert_eq!(message(agent_scope(&json!([]))), "Invalid agent request.");
        assert_eq!(message(set_server_muted(&json!({"serverId": "a", "muted": false, "durationMs": 900000}))), "Invalid server mute duration.");
        assert_eq!(set_server_muted(&json!({"serverId": "a", "muted": true, "durationMs": 900000})).unwrap(), ("a".into(), true, Some(900000.0)));
        assert_eq!(message(set_server_muted(&json!({"serverId": "a", "muted": true, "durationMs": null}))), "Invalid server mute duration.");
        assert_eq!(message(set_server_notification_level(&json!({"serverId": "a", "level": "loud"}))), "Invalid server notification level.");
        assert_eq!(message(reorder_servers(&json!({"serverIds": ["a", "a"]}))), "Duplicate server ids.");
        assert_eq!(message(reorder_servers(&json!({"serverIds": ["a", 1]}))), "serverId is required.");
        assert_eq!(message(create_team_invite(&json!({"role": "owner"}))), "Unknown team role.");
        assert_eq!(create_team_invite(&json!({"role": "member", "email": "  "})).unwrap().to_value(), json!({"role": "member"}));
        assert_eq!(
            create_team_invite(&json!({"role": "admin", "email": " a@b.c ", "permanent": true})).unwrap().to_value(),
            json!({"role": "admin", "email": "a@b.c", "permanent": true})
        );
        assert_eq!(message(update_team_member(&json!({"memberId": "m", "role": null}))), "Invalid team member role.");
        assert_eq!(update_team_member(&json!({"disabled": false, "memberId": "m"})).unwrap(), json!({"memberId": "m", "disabled": false}));
        assert_eq!(message(set_team_typing(&json!({"typing": true}))), "Invalid typing agent.");
        assert_eq!(message(set_team_typing(&json!({"typing": true, "agentId": null}))), "A typing agent is required.");
        assert_eq!(set_team_typing(&json!({"typing": false, "agentId": null})).unwrap(), json!({"agentId": null, "typing": false}));
        assert_eq!(message(set_team_typing(&json!({"typing": false, "agentId": ""}))), "agentId is required.");
        assert_eq!(message(read_direct_conversation_page(&json!({"memberId": "m", "limit": 101}))), "The direct-message page limit must be between 1 and 100.");
        assert_eq!(message(read_direct_conversation_page(&json!({"memberId": "m", "anchor": {"type": "x"}}))), "Invalid direct-message page anchor.");
        assert_eq!(
            read_direct_conversation_page(&json!({"memberId": "m", "anchor": {"type": "around", "messageId": "x"}, "limit": 2.0})).unwrap(),
            ("m".into(), json!({"type": "around", "messageId": "x"}), 2)
        );
        assert_eq!(message(mark_direct_read(&json!({"memberId": "m", "throughSequence": -1}))), "Invalid direct-message read boundary.");
        assert_eq!(message(mark_direct_read(&json!({"memberId": "m", "throughSequence": "1"}))), "Invalid direct-message read request.");
        assert_eq!(message(direct_typing(&json!({"memberId": "m"}))), "Invalid direct typing state.");
        assert_eq!(message(send_direct_message(&json!({"memberId": "m", "text": "hi"}))), "clientMessageId is required.");
    }
}
