//! The `host:*` app channels (`IPC_ENDPOINTS.host`, `host:` part of `src/main/ipc/team-handlers.ts`): the payload
//! decoders of `src/main/ipc/server-inputs.ts` (same texts) and the call of [`HostService`] each handler makes.
use std::sync::Arc;

use base64::Engine;
use codebot_team::auth::TeamRole;
use codebot_team::js::js_trim;
use codebot_team::store::{AvatarImage, is_valid_avatar_image};
use serde_json::{Map, Value};

use crate::error::HostError;
use crate::remote_control::REMOTE_CONTROL_ACCESS;
use crate::service::HostService;

/// The request channels of the group, in the order of the contract.
pub const REQUESTS: [&str; 21] = [
    "host:get-status",
    "host:configure",
    "host:update-identity",
    "host:rotate-identity-key",
    "host:get-presence",
    "host:start",
    "host:stop",
    "host:recheck-screen-recording",
    "host:list-members",
    "host:create-invite",
    "host:list-invites",
    "host:revoke-invite",
    "host:update-member",
    "host:remove-member",
    "host:list-sessions",
    "host:revoke-session",
    "host:get-remote-control-policy",
    "host:set-remote-control-policy",
    "host:stop-remote-control",
    "host:get-locked-screen-access",
    "host:set-locked-screen-access",
];

/// The event of the group: the new `HostStatus` (`forwardHostStatus`).
pub const EVENT: &str = "host:event";

/// `INPUT_LIMITS` of `packages/contracts/src/input-limits.ts`.
pub const IDENTIFIER_LIMIT: usize = 128;
pub const SERVER_NAME_LIMIT: usize = 32;
pub const SERVER_NAME_MIN: usize = 6;
pub const EMAIL_LIMIT: usize = 254;

fn fail(message: impl Into<String>) -> HostError {
    HostError::plain(message)
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `isObject(value)` (`isDynamicRecord`: an object that is not an array, not null).
fn record(value: &Value) -> Option<&Map<String, Value>> {
    value.as_object()
}

/// `requireString(value, field, maxLength)`.
pub fn require_string(value: Option<&Value>, field: &str, max_length: usize) -> Result<String, HostError> {
    let Some(text) = value.and_then(Value::as_str).filter(|text| !js_trim(text).is_empty()) else {
        return Err(fail(format!("{field} is required.")));
    };
    if utf16_len(text) > max_length {
        return Err(fail(format!("{field} is too long.")));
    }
    Ok(text.to_string())
}

/// A `Uint8Array` as it crosses the shell: `{"0":137,"1":80,...}` (`JSON.stringify` of a typed array), a list of
/// numbers, or `{"$bytes":"<base64>"}`.
pub fn bytes_of(value: &Value) -> Option<Vec<u8>> {
    let byte = |item: &Value| item.as_u64().filter(|n| *n <= 255).map(|n| n as u8);
    match value {
        Value::Array(items) => items.iter().map(byte).collect(),
        Value::Object(map) => {
            if let Some(Value::String(encoded)) = map.get("$bytes") {
                return base64::engine::general_purpose::STANDARD.decode(encoded).ok();
            }
            (0..map.len()).map(|index| map.get(&index.to_string()).and_then(byte)).collect()
        }
        _ => None,
    }
}

/// `parseAvatarImage(value)`: `None` removes the logo.
pub fn parse_avatar_image(value: &Value) -> Result<Option<AvatarImage>, HostError> {
    if value.is_null() {
        return Ok(None);
    }
    let mime_type = record(value).and_then(|value| value.get("mimeType")).and_then(Value::as_str);
    let bytes = value.get("bytes").and_then(bytes_of);
    match (mime_type, bytes) {
        (Some(mime_type), Some(bytes)) if is_valid_avatar_image(mime_type, &bytes) => {
            Ok(Some(AvatarImage { mime_type: mime_type.to_string(), bytes }))
        }
        _ => Err(HostError::text("error.team.logoInvalid")),
    }
}

/// `SERVER_APPEARANCE_SHAPES`.
const SERVER_APPEARANCE_SHAPES: [&str; 10] =
    ["squircle", "cercle", "galet", "capsule", "carre", "losange", "triangle", "pentagone", "hexagone", "nuage"];

/// `serverAppearanceOrNull(value)`.
pub fn server_appearance_or_null(value: &Value) -> Option<Value> {
    let record = record(value)?;
    let shape = record.get("shape").and_then(Value::as_str).filter(|shape| SERVER_APPEARANCE_SHAPES.contains(shape))?;
    let color = record.get("color");
    let color = match color {
        Some(Value::Null) => Value::Null,
        Some(Value::String(color))
            if color.len() == 7
                && color.starts_with('#')
                && color[1..].bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) =>
        {
            Value::String(color.clone())
        }
        _ => return None,
    };
    let mut appearance = Map::new();
    appearance.insert("shape".into(), Value::String(shape.to_string()));
    appearance.insert("color".into(), color);
    Some(Value::Object(appearance))
}

fn server_name(value: Option<&Value>) -> Result<String, HostError> {
    let name = require_string(value, "serverName", SERVER_NAME_LIMIT)?;
    if utf16_len(js_trim(&name)) < SERVER_NAME_MIN {
        return Err(fail(format!("Server name must contain at least {SERVER_NAME_MIN} characters.")));
    }
    Ok(name)
}

/// `ConfigureHostInput`.
#[derive(Debug, Clone, PartialEq)]
pub struct ConfigureInput {
    pub server_name: String,
    /// `None`: no `logo` field; `Some(None)`: `logo: null`.
    pub logo: Option<Option<AvatarImage>>,
}

/// `parseHostConfig(value)`.
pub fn parse_host_config(value: &Value) -> Result<ConfigureInput, HostError> {
    let Some(input) = record(value) else { return Err(fail("Host configuration is required.")) };
    let server_name = server_name(input.get("serverName"))?;
    let logo = input.get("logo").map(parse_avatar_image).transpose()?;
    Ok(ConfigureInput { server_name, logo })
}

/// `UpdateHostIdentityInput`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct IdentityInput {
    pub server_name: Option<String>,
    pub logo: Option<Option<AvatarImage>>,
    pub appearance: Option<Option<Value>>,
}

/// `parseHostIdentity(value)`.
pub fn parse_host_identity(value: &Value) -> Result<IdentityInput, HostError> {
    let Some(input) = record(value) else { return Err(fail("Host identity is required.")) };
    let (name, logo, appearance) = (input.get("serverName"), input.get("logo"), input.get("appearance"));
    if name.is_none() && logo.is_none() && appearance.is_none() {
        return Err(fail("A host identity change is required."));
    }
    let server_name = name.map(|name| server_name(Some(name))).transpose()?;
    let logo = logo.map(parse_avatar_image).transpose()?;
    let appearance = appearance
        .map(|value| match value {
            Value::Null => Ok(None),
            value => server_appearance_or_null(value).map(Some).ok_or_else(|| fail("Invalid server appearance.")),
        })
        .transpose()?;
    Ok(IdentityInput { server_name, logo, appearance })
}

/// `CreateTeamInviteInput`.
#[derive(Debug, Clone, PartialEq)]
pub struct InviteInput {
    pub role: TeamRole,
    pub email: Option<String>,
    pub permanent: Option<bool>,
}

/// `parseCreateTeamInvite(value)`.
pub fn parse_create_team_invite(value: &Value) -> Result<InviteInput, HostError> {
    let Some(input) = record(value) else { return Err(fail("Invitation details are required.")) };
    let role = match input.get("role").and_then(Value::as_str) {
        Some("admin") => TeamRole::Admin,
        Some("member") => TeamRole::Member,
        _ => return Err(fail("Unknown team role.")),
    };
    let email = match input.get("email") {
        None => None,
        Some(Value::String(email)) => Some(email.as_str()),
        Some(_) => return Err(fail("Invalid invitation email.")),
    };
    if email.is_some_and(|email| utf16_len(email) > EMAIL_LIMIT) {
        return Err(fail("Invitation email is too long."));
    }
    let permanent = match input.get("permanent") {
        None => None,
        Some(Value::Bool(permanent)) => Some(*permanent),
        Some(_) => return Err(fail("Invalid permanent invitation flag.")),
    };
    let email = email.map(js_trim).filter(|email| !email.is_empty()).map(str::to_string);
    Ok(InviteInput { role, email, permanent: permanent.filter(|permanent| *permanent) })
}

/// `UpdateTeamMemberInput`.
#[derive(Debug, Clone, PartialEq)]
pub struct MemberUpdate {
    pub member_id: String,
    pub role: Option<TeamRole>,
    pub disabled: Option<bool>,
}

/// `parseUpdateTeamMember(value)`.
pub fn parse_update_team_member(value: &Value) -> Result<MemberUpdate, HostError> {
    let Some(input) = record(value) else { return Err(fail("Invalid team member update.")) };
    let role = match input.get("role") {
        None => None,
        Some(Value::String(role)) if role == "admin" => Some(TeamRole::Admin),
        Some(Value::String(role)) if role == "member" => Some(TeamRole::Member),
        Some(_) => return Err(fail("Invalid team member role.")),
    };
    let disabled = match input.get("disabled") {
        None => None,
        Some(Value::Bool(disabled)) => Some(*disabled),
        Some(_) => return Err(fail("Invalid team member state.")),
    };
    let member_id = require_string(input.get("memberId"), "memberId", IDENTIFIER_LIMIT)?;
    Ok(MemberUpdate { member_id, role, disabled })
}

/// `parseRemoteControlPolicy(value)`.
pub fn parse_remote_control_policy(value: &Value) -> Result<Map<String, Value>, HostError> {
    let invalid = || fail("Invalid remote control policy.");
    let input = record(value).ok_or_else(invalid)?;
    let access =
        input.get("access").and_then(Value::as_str).filter(|access| REMOTE_CONTROL_ACCESS.contains(access)).ok_or_else(invalid)?;
    let ask = input.get("askOnHost").and_then(Value::as_bool).ok_or_else(invalid)?;
    let mut policy = Map::new();
    policy.insert("access".into(), Value::String(access.to_string()));
    policy.insert("askOnHost".into(), Value::Bool(ask));
    Ok(policy)
}

/// `parseSetLockedScreenAccess(value)`.
pub fn parse_set_locked_screen_access(value: &Value) -> Result<bool, HostError> {
    record(value)
        .and_then(|input| input.get("enabled"))
        .and_then(Value::as_bool)
        .ok_or_else(|| fail("Invalid locked screen access change."))
}

/// Answers one `host:*` request with its payload (the first argument, `null` when there is none).
pub async fn handle(service: &Arc<HostService>, channel: &str, payload: &Value) -> Result<Value, HostError> {
    match channel {
        "host:get-status" => Ok(service.get_status().to_value()),
        "host:configure" => {
            let input = parse_host_config(payload)?;
            service.configure(&input.server_name, input.logo, false).await
        }
        "host:update-identity" => {
            let input = parse_host_identity(payload)?;
            service.update_identity(input.server_name, input.logo, input.appearance).await
        }
        "host:rotate-identity-key" => service.rotate_identity_key().await,
        "host:get-presence" => Ok(service.get_presence()),
        "host:start" => service.start(false).await,
        "host:stop" => service.stop(true).await,
        "host:recheck-screen-recording" => service.recheck_screen_recording().await,
        "host:list-members" => service.list_members().await,
        "host:update-member" => {
            let update = parse_update_team_member(payload)?;
            service.update_member(&update.member_id, update.role, update.disabled, None).await
        }
        "host:remove-member" => {
            let keep_guest_chats = payload.get("keepChats").and_then(Value::as_bool).unwrap_or(false);
            let named = payload.get("memberId").filter(|id| id.is_string() && payload.get("keepChats").is_some());
            let member_id = require_string(Some(named.unwrap_or(payload)), "memberId", IDENTIFIER_LIMIT)?;
            service.remove_member_with(&member_id, None, keep_guest_chats).await.map(|()| Value::Null)
        }
        "host:list-sessions" => service.list_sessions(),
        "host:revoke-session" => {
            let session_id = require_string(Some(payload), "sessionId", IDENTIFIER_LIMIT)?;
            service.revoke_session(&session_id).await.map(|()| Value::Null)
        }
        "host:get-remote-control-policy" => service.get_remote_control_policy(),
        "host:set-remote-control-policy" => {
            let policy = parse_remote_control_policy(payload)?;
            service.set_remote_control_policy(policy).await
        }
        "host:stop-remote-control" => service.stop_remote_control().await,
        "host:get-locked-screen-access" => service.get_locked_screen_access().await,
        "host:set-locked-screen-access" => {
            let enabled = parse_set_locked_screen_access(payload)?;
            match payload.get("beforeSignIn") {
                None => service.set_locked_screen_access(enabled).await,
                Some(Value::Bool(before)) => service.set_access_before_sign_in(*before).await,
                Some(_) => Err(fail("Invalid locked screen access change.")),
            }
        }
        "host:list-invites" => service.list_invites().await,
        "host:revoke-invite" => {
            let invite_id = require_string(Some(payload), "inviteId", IDENTIFIER_LIMIT)?;
            service.revoke_invite(&invite_id).await.map(|()| Value::Null)
        }
        "host:create-invite" => {
            let invite = parse_create_team_invite(payload)?;
            service.create_invite(invite.role, invite.email, invite.permanent).await
        }
        _ => Err(fail(format!("Unknown host channel: {channel}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn message<T: std::fmt::Debug>(result: Result<T, HostError>) -> String {
        result.unwrap_err().message
    }

    #[test]
    fn the_decoders_refuse_with_the_texts_of_typescript() {
        assert_eq!(message(parse_host_config(&json!(null))), "Host configuration is required.");
        assert_eq!(message(parse_host_config(&json!([]))), "Host configuration is required.");
        assert_eq!(message(parse_host_config(&json!({ "serverName": "  " }))), "serverName is required.");
        assert_eq!(message(parse_host_config(&json!({ "serverName": "x".repeat(33) }))), "serverName is too long.");
        assert_eq!(message(parse_host_config(&json!({ "serverName": " abcde " }))), "Server name must contain at least 6 characters.");
        assert_eq!(
            message(parse_host_config(&json!({ "serverName": "abcdef", "logo": { "mimeType": "image/png", "bytes": [1] } }))),
            "Choose a valid PNG, JPEG, or WebP image up to 512 KB."
        );
        let png = json!({ "0": 0x89, "1": 0x50, "2": 0x4e, "3": 0x47, "4": 0x0d, "5": 0x0a, "6": 0x1a, "7": 0x0a });
        let parsed = parse_host_config(&json!({ "serverName": "abcdef", "logo": { "mimeType": "image/png", "bytes": png } })).unwrap();
        assert_eq!(parsed.logo.unwrap().unwrap().bytes.len(), 8);
        assert_eq!(parse_host_config(&json!({ "serverName": "abcdef", "logo": null })).unwrap().logo, Some(None));
        assert_eq!(message(parse_host_identity(&json!({}))), "A host identity change is required.");
        assert_eq!(message(parse_host_identity(&json!(1))), "Host identity is required.");
        assert_eq!(message(parse_host_identity(&json!({ "serverName": null }))), "serverName is required.");
        assert_eq!(message(parse_host_identity(&json!({ "appearance": { "shape": "nuage" } }))), "Invalid server appearance.");
        assert_eq!(
            parse_host_identity(&json!({ "appearance": { "shape": "nuage", "color": "#00ff00" } })).unwrap().appearance,
            Some(Some(json!({ "shape": "nuage", "color": "#00ff00" })))
        );
        assert_eq!(message(parse_create_team_invite(&json!({ "role": "owner" }))), "Unknown team role.");
        assert_eq!(message(parse_create_team_invite(&json!({ "role": "admin", "email": 1 }))), "Invalid invitation email.");
        assert_eq!(
            message(parse_create_team_invite(&json!({ "role": "admin", "email": "a".repeat(255) }))),
            "Invitation email is too long."
        );
        assert_eq!(
            message(parse_create_team_invite(&json!({ "role": "admin", "permanent": "yes" }))),
            "Invalid permanent invitation flag."
        );
        assert_eq!(
            parse_create_team_invite(&json!({ "role": "member", "email": " a@b.c ", "permanent": false })).unwrap(),
            InviteInput { role: TeamRole::Member, email: Some("a@b.c".into()), permanent: None }
        );
        assert_eq!(message(parse_update_team_member(&json!(null))), "Invalid team member update.");
        assert_eq!(message(parse_update_team_member(&json!({ "role": "owner" }))), "Invalid team member role.");
        assert_eq!(message(parse_update_team_member(&json!({ "disabled": 1 }))), "Invalid team member state.");
        assert_eq!(message(parse_update_team_member(&json!({}))), "memberId is required.");
        assert_eq!(message(parse_remote_control_policy(&json!({ "access": "all", "askOnHost": true }))), "Invalid remote control policy.");
        assert_eq!(message(parse_set_locked_screen_access(&json!({ "enabled": "no" }))), "Invalid locked screen access change.");
        assert_eq!(message(require_string(Some(&json!("x".repeat(129))), "sessionId", IDENTIFIER_LIMIT)), "sessionId is too long.");
    }
}
