//! The decoders of the hosts' answers that the manager and the handlers use (`remote-team-decoding.ts`,
//! `remote-conversation-decoding.ts`, `remote-desktop-setup-decoding.ts`, `remote-device-decoding.ts`, the guards
//! of `packages/contracts`). Each gives the value with the key order of the TypeScript object it builds. A decoder
//! error becomes `error.remote.unsafeData` in [`crate::http::request_json`], so its text is only for tests.
use crate::http::Decoder;
use serde_json::{Map, Value, json};
use std::sync::Arc;

type Record = Map<String, Value>;
type Res<T = Value> = Result<T, String>;

/// `decodeRecord(value, label)`.
pub fn record<'a>(value: &'a Value, label: &str) -> Res<&'a Record> {
    value.as_object().ok_or_else(|| format!("Invalid {label}."))
}

/// `requiredString(record, field)`.
pub fn required_string(record: &Record, field: &str) -> Res<String> {
    record.get(field).and_then(Value::as_str).map(str::to_string).ok_or_else(|| format!("Invalid {field}."))
}

/// `requiredNumber(record, field)`.
pub fn required_number(record: &Record, field: &str) -> Res<Value> {
    record.get(field).filter(|value| value.is_number()).cloned().ok_or_else(|| format!("Invalid {field}."))
}

/// `requiredBoolean(record, field)`.
pub fn required_boolean(record: &Record, field: &str) -> Res<bool> {
    record.get(field).and_then(Value::as_bool).ok_or_else(|| format!("Invalid {field}."))
}

/// `nullableString(record, field)` (an absent field is `undefined`, which fails).
pub fn nullable_string(record: &Record, field: &str) -> Res<Value> {
    match record.get(field) {
        Some(Value::Null) => Ok(Value::Null),
        Some(Value::String(text)) => Ok(Value::String(text.clone())),
        _ => Err(format!("Invalid {field}.")),
    }
}

const PERMANENT_INVITE_EXPIRES_AT_MS: f64 = 8_640_000_000_000_000.0;

/// `isPermanentInvite(permanent, expiresAt)` for an ISO date.
pub fn is_permanent_invite(permanent: Option<&Value>, expires_at: &str) -> bool {
    permanent == Some(&Value::Bool(true))
        || codebot_team::jsdate::parse(expires_at).is_some_and(|ms| ms.is_finite() && ms >= PERMANENT_INVITE_EXPIRES_AT_MS)
}

/// `inviteUseCount(value)`.
pub fn invite_use_count(value: Option<&Value>) -> Value {
    match value.and_then(Value::as_f64) {
        Some(count) if codebot_team::js::is_safe_integer(count) && count >= 0.0 => value.cloned().unwrap_or(json!(0)),
        _ => json!(0),
    }
}

fn role_of(record: &Record, allowed: &[&str], message: &str) -> Res<String> {
    let role = required_string(record, "role")?;
    if allowed.contains(&role.as_str()) { Ok(role) } else { Err(message.into()) }
}

/// `decodeJoinResult`: `{ member: { role }, sessionToken }`.
pub fn join_result(value: &Value) -> Res<(String, String)> {
    let record = record(value, "join response")?;
    let member = self::record(record.get("member").unwrap_or(&Value::Null), "member")?;
    let role = member
        .get("role")
        .and_then(Value::as_str)
        .filter(|role| ["owner", "admin", "member"].contains(role))
        .ok_or("Invalid member role.")?;
    Ok((role.to_string(), required_string(record, "sessionToken")?))
}

/// `decodeIdentityProof`.
#[derive(Debug, Clone, PartialEq)]
pub struct IdentityProof {
    pub server_id: String,
    pub public_key: String,
    pub server_name: String,
    pub fingerprint: String,
    pub challenge: String,
    pub signature: String,
    pub logo_version: Option<String>,
}

pub fn identity_proof(value: &Value) -> Res<IdentityProof> {
    let record = record(value, "server identity")?;
    Ok(IdentityProof {
        server_id: required_string(record, "serverId")?,
        public_key: required_string(record, "publicKey")?,
        server_name: required_string(record, "serverName")?,
        fingerprint: required_string(record, "fingerprint")?,
        challenge: required_string(record, "challenge")?,
        signature: required_string(record, "signature")?,
        logo_version: match record.get("logoVersion") {
            None => None,
            Some(_) => nullable_string(record, "logoVersion")?.as_str().map(str::to_string),
        },
    })
}

/// `decodeTeamMember`.
pub fn team_member(value: &Value) -> Res {
    let record = record(value, "team member")?;
    let role = role_of(record, &["owner", "admin", "member"], "Invalid team member role.")?;
    Ok(json!({
        "id": required_string(record, "id")?,
        "username": required_string(record, "username")?,
        "email": nullable_string(record, "email")?,
        "name": nullable_string(record, "name")?,
        "avatarUrl": nullable_string(record, "avatarUrl")?,
        "role": role,
        "createdAt": required_string(record, "createdAt")?,
        "disabled": required_boolean(record, "disabled")?,
    }))
}

/// `decodeTeamMembers`.
pub fn team_members(value: &Value) -> Res {
    let items = value.as_array().ok_or("Invalid team members response.")?;
    items.iter().map(team_member).collect::<Res<Vec<Value>>>().map(Value::Array)
}

fn team_invite(value: &Value) -> Res<Record> {
    let record = record(value, "team invitation")?;
    let role = role_of(record, &["admin", "member"], "Invalid invitation role.")?;
    let expires_at = required_string(record, "expiresAt")?;
    let out = json!({
        "id": required_string(record, "id")?,
        "role": role,
        "expiresAt": expires_at,
        "usedAt": nullable_string(record, "usedAt")?,
        "email": nullable_string(record, "email")?,
        "permanent": is_permanent_invite(record.get("permanent"), &expires_at),
        "useCount": invite_use_count(record.get("useCount")),
    });
    Ok(out.as_object().cloned().unwrap_or_default())
}

/// `decodeTeamInvites`.
pub fn team_invites(value: &Value) -> Res {
    let items = value.as_array().ok_or("Invalid team invitations response.")?;
    items.iter().map(|item| team_invite(item).map(Value::Object)).collect::<Res<Vec<Value>>>().map(Value::Array)
}

/// `decodeInviteSummary`.
pub fn invite_summary(value: &Value) -> Res {
    let record = record(value, "invitation")?;
    let mut invite = team_invite(value)?;
    invite.insert("inviteUrl".into(), json!(required_string(record, "inviteUrl")?));
    Ok(Value::Object(invite))
}

/// `decodeInvitePreview`: `{ role, expiresAt, emailBound, permanent }`.
pub fn invite_preview(value: &Value) -> Res<Record> {
    let record = record(value, "invitation preview")?;
    let role = role_of(record, &["admin", "member"], "Invalid invitation preview response.")?;
    let expires_at = required_string(record, "expiresAt")?;
    let out = json!({
        "role": role,
        "expiresAt": expires_at,
        "emailBound": required_boolean(record, "emailBound")?,
        "permanent": is_permanent_invite(record.get("permanent"), &expires_at),
    });
    Ok(out.as_object().cloned().unwrap_or_default())
}

/// `decodeTeamPresenceSnapshot`: the snapshot of a valid `team-presence` event, unchanged.
pub fn presence_snapshot(value: &Value) -> Res {
    let event = json!({ "type": "team-presence", "snapshot": value });
    if codebot_team::agent_events::is_team_realtime_event(&event) {
        Ok(value.clone())
    } else {
        Err("Invalid team presence response.".into())
    }
}

/// `decodeDirectMessage`.
pub fn direct_message(value: &Value) -> Res {
    let record = record(value, "direct message")?;
    Ok(json!({
        "id": required_string(record, "id")?,
        "threadId": required_string(record, "threadId")?,
        "senderMemberId": required_string(record, "senderMemberId")?,
        "recipientMemberId": required_string(record, "recipientMemberId")?,
        "text": required_string(record, "text")?,
        "createdAt": required_string(record, "createdAt")?,
        "sequence": required_number(record, "sequence")?,
    }))
}

fn direct_messages(value: Option<&Value>) -> Res {
    let items = value.and_then(Value::as_array).ok_or("Invalid direct-message list.")?;
    items.iter().map(direct_message).collect::<Res<Vec<Value>>>().map(Value::Array)
}

/// `decodeDirectThreadSummaries`.
pub fn direct_thread_summaries(value: &Value) -> Res {
    let items = value.as_array().ok_or("Invalid direct thread response.")?;
    items
        .iter()
        .map(|item| {
            let record = record(item, "direct thread")?;
            Ok(json!({
                "threadId": required_string(record, "threadId")?,
                "otherMemberId": required_string(record, "otherMemberId")?,
                "lastMessage": direct_message(record.get("lastMessage").unwrap_or(&Value::Null))?,
                "unreadCount": required_number(record, "unreadCount")?,
                "updatedAt": required_string(record, "updatedAt")?,
            }))
        })
        .collect::<Res<Vec<Value>>>()
        .map(Value::Array)
}

/// `decodeDirectConversationReadState`.
pub fn direct_read_state(value: &Value) -> Res {
    let record = record(value, "direct read state")?;
    let first = record.get("firstUnreadMessageId").cloned().unwrap_or(Value::Null);
    if !first.is_null() && !first.is_string() {
        return Err("Invalid first unread message.".into());
    }
    if !record.contains_key("firstUnreadMessageId") {
        return Err("Invalid first unread message.".into());
    }
    Ok(json!({
        "unreadCount": required_number(record, "unreadCount")?,
        "firstUnreadMessageId": first,
        "throughSequence": required_number(record, "throughSequence")?,
    }))
}

fn with_read_state(mut out: Value, record: &Record) -> Res {
    if let Some(read_state) = record.get("readState") {
        out["readState"] = direct_read_state(read_state)?;
    }
    Ok(out)
}

/// `decodeDirectConversationSnapshot`.
pub fn direct_conversation_snapshot(value: &Value) -> Res {
    let record = record(value, "direct conversation")?;
    let out = json!({
        "threadId": required_string(record, "threadId")?,
        "otherMemberId": required_string(record, "otherMemberId")?,
        "messages": direct_messages(record.get("messages"))?,
        "revision": required_number(record, "revision")?,
    });
    with_read_state(out, record)
}

fn page_info(value: Option<&Value>) -> Res {
    let record = record(value.unwrap_or(&Value::Null), "conversation page info")?;
    let mut out = json!({
        "hasOlder": required_boolean(record, "hasOlder")?,
        "olderCursor": nullable_string(record, "olderCursor")?,
    });
    // `optionalHistoryExtent`.
    if let Some(count) = record.get("olderCount") {
        if !count.as_f64().is_some_and(|n| codebot_team::js::is_safe_integer(n) && n >= 0.0) {
            return Err("Invalid olderCount.".into());
        }
        out["olderCount"] = count.clone();
    }
    if let Some(oldest) = record.get("oldestAt") {
        if !oldest.is_string() {
            return Err("Invalid oldestAt.".into());
        }
        out["oldestAt"] = oldest.clone();
    }
    Ok(out)
}

/// `decodeDirectConversationPage`.
pub fn direct_conversation_page(value: &Value) -> Res {
    let record = record(value, "direct conversation page")?;
    let out = json!({
        "threadId": required_string(record, "threadId")?,
        "otherMemberId": required_string(record, "otherMemberId")?,
        "messages": direct_messages(record.get("messages"))?,
        "revision": required_number(record, "revision")?,
        "pageInfo": page_info(record.get("pageInfo"))?,
    });
    with_read_state(out, record)
}

const CHECK_STATES: [&str; 6] = ["not-checked", "checking", "allowed", "blocked", "unavailable", "failed"];
const PLATFORMS: [&str; 3] = ["darwin", "win32", "linux"];

fn bounded_text(value: Option<&Value>, maximum: usize) -> bool {
    value.and_then(Value::as_str).is_some_and(|text| codebot_team::js::utf16_len(text) <= maximum)
}

/// `isRemoteDesktopSetupStatus`; the decoder keeps the value (`{ ...value }`).
pub fn remote_desktop_setup(value: &Value) -> Res {
    let record = record(value, "remote desktop setup response")?;
    let checked_at = record.get("checkedAt");
    let valid = record.get("platform").and_then(Value::as_str).is_some_and(|platform| PLATFORMS.contains(&platform))
        && bounded_text(record.get("hostName"), 255)
        && bounded_text(record.get("username"), 255)
        && (checked_at == Some(&Value::Null)
            || checked_at.and_then(Value::as_str).is_some_and(|text| {
                codebot_team::js::utf16_len(text) <= 40 && codebot_team::jsdate::parse(text).is_some_and(f64::is_finite)
            }))
        && ["screenRecording", "accessibility", "service", "displays", "guiSession"]
            .iter()
            .all(|key| record.get(*key).and_then(Value::as_str).is_some_and(|state| CHECK_STATES.contains(&state)))
        && record.get("restartRequired").is_some_and(Value::is_boolean)
        && record.get("activeSessions").and_then(Value::as_f64).is_some_and(|n| codebot_team::js::is_safe_integer(n) && n >= 0.0)
        && (record.get("message") == Some(&Value::Null) || bounded_text(record.get("message"), 1000));
    if valid { Ok(value.clone()) } else { Err("Invalid remote desktop setup response.".into()) }
}

/// `isRemoteDesktopTestStatus`; the decoder keeps the value.
pub fn remote_desktop_test(value: &Value) -> Res {
    let record = record(value, "remote desktop test response")?;
    let code = record.get("code").and_then(Value::as_str);
    let valid = ["active", "mouse", "keyboard"].iter().all(|key| record.get(*key).is_some_and(Value::is_boolean))
        && code.is_some_and(|code| code.is_empty() || (code.len() == 4 && code.bytes().all(|b| b.is_ascii_digit())));
    if valid { Ok(value.clone()) } else { Err("Invalid remote desktop test response.".into()) }
}

fn remote_displays(value: Option<&Value>) -> Res {
    let items = value.and_then(Value::as_array).ok_or("Invalid remote display list.")?;
    items
        .iter()
        .map(|item| {
            let display = record(item, "remote display")?;
            Ok(json!({
                "id": required_string(display, "id")?,
                "label": required_string(display, "label")?,
                "width": required_number(display, "width")?,
                "height": required_number(display, "height")?,
                "primary": required_boolean(display, "primary")?,
            }))
        })
        .collect::<Res<Vec<Value>>>()
        .map(Value::Array)
}

/// `decodeRemoteDesktopCapabilities`.
pub fn remote_desktop_capabilities(value: &Value) -> Res {
    let record = record(value, "remote control capabilities")?;
    let platform = required_string(record, "platform")?;
    if !PLATFORMS.contains(&platform.as_str()) {
        return Err("Invalid remote platform.".into());
    }
    let ready = required_boolean(record, "ready")?;
    let unattended = required_boolean(record, "unattended")?;
    if required_string(record, "runtime")? != "sunshine-moonlight" {
        return Err("Invalid remote desktop runtime.".into());
    }
    if required_number(record, "protocolVersion")?.as_f64() != Some(2.0) {
        return Err("Remote desktop update required.".into());
    }
    Ok(json!({
        "ready": ready,
        "platform": platform,
        "unattended": unattended,
        "runtime": "sunshine-moonlight",
        "protocolVersion": 2,
        "displays": remote_displays(record.get("displays"))?,
        "selectedDisplayId": nullable_string(record, "selectedDisplayId")?,
        "activeSessions": required_number(record, "activeSessions")?,
        "maxSessions": required_number(record, "maxSessions")?,
    }))
}

/// `REMOTE_DESKTOP_ERROR_CODES`.
pub const REMOTE_DESKTOP_ERROR_CODES: [&str; 9] = [
    "host_unavailable",
    "control_declined",
    "control_not_allowed",
    "host_permissions_required",
    "session_capacity_reached",
    "session_expired",
    "session_revoked",
    "protocol_mismatch",
    "connection_failed",
];

/// `decodeRemoteDesktopSession`.
pub fn remote_desktop_session(value: &Value) -> Res {
    let record = record(value, "remote control session")?;
    let phase = required_string(record, "phase")?;
    let transport = required_string(record, "transport")?;
    let error_code = nullable_string(record, "errorCode")?;
    if !["starting_host", "connecting", "connected", "disconnecting", "error"].contains(&phase.as_str()) {
        return Err("Invalid remote control phase.".into());
    }
    if !["unknown", "p2p", "relay"].contains(&transport.as_str()) {
        return Err("Invalid remote transport.".into());
    }
    if let Some(code) = error_code.as_str()
        && !REMOTE_DESKTOP_ERROR_CODES.contains(&code)
    {
        return Err("Invalid remote control error.".into());
    }
    Ok(json!({
        "id": required_string(record, "id")?,
        "serverId": required_string(record, "serverId")?,
        "viewerUrl": required_string(record, "viewerUrl")?,
        "viewerGrant": required_string(record, "viewerGrant")?,
        "displays": remote_displays(record.get("displays"))?,
        "selectedDisplayId": nullable_string(record, "selectedDisplayId")?,
        "phase": phase,
        "transport": transport,
        "errorCode": error_code,
        "message": nullable_string(record, "message")?,
        "createdAt": required_string(record, "createdAt")?,
        "grantExpiresAt": required_string(record, "grantExpiresAt")?,
    }))
}

fn is_identifier(value: Option<&Value>) -> bool {
    value.and_then(Value::as_str).is_some_and(|text| !text.is_empty() && codebot_team::js::utf16_len(text) <= 128)
}

/// `isAgentNotificationLevelsSnapshot`; the decoder keeps the value.
pub fn notification_levels(value: &Value) -> Res {
    let invalid = || "Invalid agent notification levels response.".to_string();
    let record = value.as_object().ok_or_else(invalid)?;
    let server = record.get("server");
    let server_ok = server == Some(&Value::Null)
        || server.and_then(Value::as_str).is_some_and(|level| crate::store::NOTIFICATION_LEVELS.contains(&level));
    let agents = record.get("agents").and_then(Value::as_array).ok_or_else(invalid)?;
    let entries_ok = agents.len() <= 1000
        && agents.iter().all(|entry| {
            entry.as_object().is_some_and(|entry| {
                entry.keys().all(|key| key == "agentId" || key == "level")
                    && is_identifier(entry.get("agentId"))
                    && entry
                        .get("level")
                        .and_then(Value::as_str)
                        .is_some_and(|level| crate::store::NOTIFICATION_LEVELS.contains(&level))
            })
        });
    let mut ids: Vec<&str> = agents.iter().filter_map(|entry| entry.get("agentId").and_then(Value::as_str)).collect();
    ids.sort_unstable();
    ids.dedup();
    if server_ok && entries_ok && ids.len() == agents.len() { Ok(value.clone()) } else { Err(invalid()) }
}

/// A [`Decoder`] from a decode function.
/// `decodeServerSafeModeReason`: `{ reason, appVersion, haltedAt }`.
pub fn server_safe_mode_reason(value: &Value) -> Res {
    const INVALID: &str = "Invalid server safe mode reason.";
    let record = value.as_object().ok_or(INVALID)?;
    let reason = record.get("reason").and_then(Value::as_str).filter(|reason| ["newer_database", "start_failed"].contains(reason));
    let app_version = record.get("appVersion").filter(|version| version.is_string());
    let halted_at = record.get("haltedAt").filter(|halted| halted.is_number());
    match (reason, app_version, halted_at) {
        (Some(reason), Some(app_version), Some(halted_at)) => {
            Ok(json!({ "reason": reason, "appVersion": app_version, "haltedAt": halted_at }))
        }
        _ => Err(INVALID.into()),
    }
}

/// `decodeTeamPeople`: `{ people: [{ memberId, name, avatarUrl? }] }`.
pub fn team_people(value: &Value) -> Res {
    const INVALID: &str = "Invalid team people response.";
    let items = value.get("people").and_then(Value::as_array).ok_or(INVALID)?;
    let people = items
        .iter()
        .map(|item| {
            let record = item.as_object().ok_or(INVALID)?;
            let id = record.get("memberId").and_then(Value::as_str).ok_or(INVALID)?;
            let name = record.get("name").and_then(Value::as_str).ok_or(INVALID)?;
            let mut person = json!({ "memberId": id, "name": name });
            if let Some(url) = record.get("avatarUrl").filter(|url| url.is_string() || url.is_null()) {
                person["avatarUrl"] = url.clone();
            }
            Ok(person)
        })
        .collect::<Res<Vec<Value>>>()?;
    Ok(json!({ "people": people }))
}

pub fn decoder(decode: fn(&Value) -> Res) -> Decoder {
    Arc::new(move |value| decode(&value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn team_members_have_the_typescript_shape() {
        let member = team_member(&json!({"role": "admin", "id": "m", "username": "u", "email": null, "name": "N",
            "avatarUrl": null, "createdAt": "2026-01-01T00:00:00.000Z", "disabled": false, "extra": 1}))
        .unwrap();
        assert_eq!(codebot_team::js::stringify(&member),
            r#"{"id":"m","username":"u","email":null,"name":"N","avatarUrl":null,"role":"admin","createdAt":"2026-01-01T00:00:00.000Z","disabled":false}"#);
        assert!(team_member(&json!({"role": "boss"})).is_err());
    }

    #[test]
    fn invites_read_permanence_and_use_count() {
        let invites = team_invites(&json!([{"id": "i", "role": "member", "expiresAt": "+275760-09-13T00:00:00.000Z",
            "usedAt": null, "email": null, "useCount": 2}]))
        .unwrap();
        assert_eq!(invites[0]["permanent"], true);
        assert_eq!(invites[0]["useCount"], 2);
    }
}
