//! The decoders of the remote host answers (`central-auth-records.ts`, `remote-control-plane.ts` and the decoders of
//! `central-auth-manager.ts`), with the same error texts and key order.
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::errors::AuthError;
use crate::js::{self, record, required_string};
use crate::records::{Decoded, is_avatar_color};

/// `PERMANENT_INVITE_EXPIRES_AT_MS`.
const PERMANENT_INVITE_EXPIRES_AT_MS: f64 = 8_640_000_000_000_000.0;
/// `HOST_KEY_HANDOVER_LIMIT`.
const HOST_KEY_HANDOVER_LIMIT: usize = 32;
const MAX_PUBLIC_KEY_LENGTH: usize = 512;

static SIGNATURE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-]{86}$").unwrap());
static SIGNAL_HOME_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z0-9-]{1,32}$").unwrap());
static GITHUB_REPOSITORY_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9-]{0,38}/[A-Za-z0-9._-]{1,100}$").unwrap());
static TELEGRAM_BOT_USERNAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_]{5,32}$").unwrap());
static TELEGRAM_LINK_CODE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-]{32,64}$").unwrap());
static SERVER_APPEARANCE_COLOR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^#[0-9a-f]{6}$").unwrap());
const SERVER_APPEARANCE_SHAPES: [&str; 10] =
    ["squircle", "cercle", "galet", "capsule", "carre", "losange", "triangle", "pentagone", "hexagone", "nuage"];

fn fail(text: &str) -> AuthError {
    AuthError::message(text)
}

fn is_number(value: Option<&Value>) -> bool {
    matches!(value, Some(Value::Number(_)))
}

fn is_string(value: Option<&Value>) -> bool {
    matches!(value, Some(Value::String(_)))
}

fn is_null(value: Option<&Value>) -> bool {
    matches!(value, Some(Value::Null))
}

fn field(record: &Map<String, Value>, name: &str) -> Value {
    record.get(name).cloned().unwrap_or(Value::Null)
}

/// A safe integer of at least `minimum`.
fn is_counted(value: Option<&Value>, minimum: f64) -> bool {
    value.is_some_and(|value| js::is_safe_integer(value) && value.as_f64().is_some_and(|n| n >= minimum))
}

/// `isPermanentInvite(permanent, expiresAt)` for a numeric `expiresAt`.
fn is_permanent_invite(permanent: Option<&Value>, expires_at: &Value) -> bool {
    permanent == Some(&Value::Bool(true)) || expires_at.as_f64().is_some_and(|at| at >= PERMANENT_INVITE_EXPIRES_AT_MS)
}

/// `inviteUseCount(value)`.
fn invite_use_count(value: Option<&Value>) -> Value {
    match value {
        Some(count) if is_counted(Some(count), 0.0) => count.clone(),
        _ => json!(0),
    }
}

/// `optionalChatColor(value)`: `None` when the field is absent.
fn optional_chat_color(value: Option<&Value>) -> Option<Value> {
    value.map(|color| if is_avatar_color(color) { color.clone() } else { Value::Null })
}

/// `serverAppearanceOrNull(value)`.
fn server_appearance(value: &Value) -> Option<Value> {
    let appearance = value.as_object()?;
    let shape = appearance.get("shape").and_then(Value::as_str).filter(|shape| SERVER_APPEARANCE_SHAPES.contains(shape))?;
    let color = appearance.get("color");
    let valid_color = is_null(color) || color.and_then(Value::as_str).is_some_and(|color| SERVER_APPEARANCE_COLOR.is_match(color));
    valid_color.then(|| json!({ "shape": shape, "color": color.cloned().unwrap_or(Value::Null) }))
}

/// `optionalServerAppearanceField(value)`: `None` when the field is left out.
fn optional_server_appearance(value: Option<&Value>) -> Option<Value> {
    match value {
        Some(Value::Null) => Some(Value::Null),
        Some(value) => server_appearance(value),
        None => None,
    }
}

/// `decodeHostKeyHandover(value)`.
fn decode_host_key_handover(value: &Value) -> Decoded {
    let handover = record(value, "host key handover")?;
    let text = |name: &str, maximum: usize| -> Result<Value, AuthError> {
        match handover.get(name).and_then(Value::as_str) {
            Some(text) if !text.is_empty() && js::utf16_len(text) <= maximum => Ok(json!(text)),
            _ => Err(AuthError::message(format!("Invalid host key handover {name}."))),
        }
    };
    let signature = |name: &str| -> Result<Value, AuthError> {
        match handover.get(name).and_then(Value::as_str) {
            Some(text) if SIGNATURE.is_match(text) => Ok(json!(text)),
            _ => Err(AuthError::message(format!("Invalid host key handover {name}."))),
        }
    };
    let host_id = text("hostId", 128)?;
    let issued_at = match handover.get("issuedAt") {
        Some(value) if is_counted(Some(value), 0.0) => value.clone(),
        _ => return Err(fail("Invalid host key handover issuedAt.")),
    };
    Ok(json!({
        "hostId": host_id,
        "issuedAt": issued_at,
        "previousPublicKey": text("previousPublicKey", MAX_PUBLIC_KEY_LENGTH)?,
        "publicKey": text("publicKey", MAX_PUBLIC_KEY_LENGTH)?,
        "previousSignature": signature("previousSignature")?,
        "signature": signature("signature")?,
    }))
}

/// `optionalHostKeyHandovers(value)`: a bad list is an empty list.
fn optional_host_key_handovers(value: Option<&Value>) -> Value {
    let Some(Value::Array(items)) = value else { return json!([]) };
    if items.len() > HOST_KEY_HANDOVER_LIMIT {
        return json!([]);
    }
    items.iter().map(decode_host_key_handover).collect::<Result<Vec<_>, _>>().map_or_else(|_| json!([]), Value::Array)
}

/// `decodeRegisteredRemoteHost`.
pub fn decode_registered_remote_host(value: &Value) -> Decoded {
    let host = record(value, "remote host registration")?;
    if !is_counted(host.get("authEpoch"), 1.0) {
        return Err(fail("Invalid remote host auth epoch."));
    }
    let host_id = required_string(host, "hostId")?;
    let name = required_string(host, "name")?;
    let membership_id = required_string(host, "membershipId")?;
    let machine_token = if is_null(host.get("machineToken")) { Value::Null } else { json!(required_string(host, "machineToken")?) };
    Ok(json!({
        "hostId": host_id,
        "name": name,
        "membershipId": membership_id,
        "authEpoch": field(host, "authEpoch"),
        "machineToken": machine_token,
    }))
}

/// `decodeRemoteHosts`.
pub fn decode_remote_hosts(value: &Value) -> Result<Vec<Value>, AuthError> {
    let list = record(value, "remote hosts")?;
    let Some(Value::Array(hosts)) = list.get("hosts") else { return Err(fail("Invalid remote host list.")) };
    hosts.iter().map(decode_remote_host).collect()
}

fn decode_remote_host(value: &Value) -> Decoded {
    let host = record(value, "remote host")?;
    if !is_counted(host.get("authEpoch"), 1.0) {
        return Err(fail("Invalid remote auth epoch."));
    }
    if !is_null(host.get("logoKey")) && !is_string(host.get("logoKey")) {
        return Err(fail("Invalid remote host logo."));
    }
    if !is_null(host.get("devicePublicKey")) && !is_string(host.get("devicePublicKey")) {
        return Err(fail("Invalid remote host key."));
    }
    let role = host.get("role").and_then(Value::as_str).filter(|role| matches!(*role, "owner" | "admin" | "member"));
    let Some(role) = role else { return Err(fail("Invalid remote host role.")) };
    let mut out = Map::new();
    out.insert("hostId".to_owned(), json!(required_string(host, "hostId")?));
    out.insert("name".to_owned(), json!(required_string(host, "name")?));
    out.insert("logoKey".to_owned(), field(host, "logoKey"));
    if let Some(appearance) = optional_server_appearance(host.get("appearance")) {
        out.insert("appearance".to_owned(), appearance);
    }
    out.insert("devicePublicKey".to_owned(), field(host, "devicePublicKey"));
    out.insert("keyHandovers".to_owned(), optional_host_key_handovers(host.get("keyHandovers")));
    out.insert("authEpoch".to_owned(), field(host, "authEpoch"));
    out.insert("membershipId".to_owned(), json!(required_string(host, "membershipId")?));
    out.insert("role".to_owned(), json!(role));
    if is_counted(host.get("memberLimit"), 1.0) {
        out.insert("memberLimit".to_owned(), field(host, "memberLimit"));
    }
    for flag in ["licenseRaisesMemberLimit", "hosted", "restartAvailable"] {
        if let Some(Value::Bool(on)) = host.get(flag) {
            out.insert(flag.to_owned(), json!(on));
        }
    }
    if is_counted(host.get("storageGb"), 1.0) {
        out.insert("storageGb".to_owned(), field(host, "storageGb"));
    }
    if host.get("hidden") == Some(&Value::Bool(true)) {
        out.insert("hidden".to_owned(), json!(true));
    }
    Ok(Value::Object(out))
}

/// `decodeCreatedRemoteInvite`.
pub fn decode_created_remote_invite(value: &Value) -> Decoded {
    let invite = record(value, "remote invitation")?;
    if !is_number(invite.get("expiresAt")) {
        return Err(fail("Invalid remote invitation expiration."));
    }
    let expires_at = field(invite, "expiresAt");
    Ok(json!({
        "inviteId": required_string(invite, "inviteId")?,
        "token": required_string(invite, "token")?,
        "expiresAt": expires_at,
        "permanent": is_permanent_invite(invite.get("permanent"), &expires_at),
        "useCount": invite_use_count(invite.get("useCount")),
    }))
}

fn invite_role(record: &Map<String, Value>, text: &str) -> Result<Value, AuthError> {
    match record.get("role").and_then(Value::as_str) {
        Some(role @ ("admin" | "member")) => Ok(json!(role)),
        _ => Err(fail(text)),
    }
}

fn decode_remote_invite(value: &Value) -> Decoded {
    let invite = record(value, "remote invitation")?;
    let role = invite_role(invite, "Invalid remote invitation role.")?;
    if !is_number(invite.get("expiresAt")) {
        return Err(fail("Invalid remote invitation expiration."));
    }
    if !is_null(invite.get("usedAt")) && !is_number(invite.get("usedAt")) {
        return Err(fail("Invalid remote invitation use time."));
    }
    if !is_null(invite.get("revokedAt")) && !is_number(invite.get("revokedAt")) {
        return Err(fail("Invalid remote invitation revocation time."));
    }
    if !is_null(invite.get("email")) && !is_string(invite.get("email")) {
        return Err(fail("Invalid remote invitation email."));
    }
    let expires_at = field(invite, "expiresAt");
    Ok(json!({
        "inviteId": required_string(invite, "inviteId")?,
        "email": field(invite, "email"),
        "role": role,
        "expiresAt": expires_at,
        "usedAt": field(invite, "usedAt"),
        "revokedAt": field(invite, "revokedAt"),
        "permanent": is_permanent_invite(invite.get("permanent"), &expires_at),
        "useCount": invite_use_count(invite.get("useCount")),
    }))
}

/// `decodeRemoteInvites`.
pub fn decode_remote_invites(value: &Value) -> Result<Vec<Value>, AuthError> {
    let list = record(value, "remote invitation list")?;
    let Some(Value::Array(invites)) = list.get("invites") else { return Err(fail("Invalid remote invitation list.")) };
    invites.iter().map(decode_remote_invite).collect()
}

/// `decodeRemoteInvitePreview`.
pub fn decode_remote_invite_preview(value: &Value) -> Decoded {
    let preview = record(value, "remote invitation preview")?;
    let role = invite_role(preview, "Invalid remote invitation role.")?;
    if !is_number(preview.get("expiresAt")) || !matches!(preview.get("emailBound"), Some(Value::Bool(_))) {
        return Err(fail("Invalid remote invitation preview."));
    }
    if !is_null(preview.get("devicePublicKey")) && !is_string(preview.get("devicePublicKey")) {
        return Err(fail("Invalid remote invitation host key."));
    }
    let expires_at = field(preview, "expiresAt");
    Ok(json!({
        "inviteId": required_string(preview, "inviteId")?,
        "hostId": required_string(preview, "hostId")?,
        "hostName": required_string(preview, "hostName")?,
        "role": role,
        "expiresAt": expires_at,
        "emailBound": field(preview, "emailBound"),
        "permanent": is_permanent_invite(preview.get("permanent"), &expires_at),
        "devicePublicKey": field(preview, "devicePublicKey"),
        "keyHandovers": optional_host_key_handovers(preview.get("keyHandovers")),
    }))
}

/// `decodeAcceptedRemoteInvite`.
pub fn decode_accepted_remote_invite(value: &Value) -> Decoded {
    let accepted = record(value, "accepted remote invitation")?;
    let role = invite_role(accepted, "Invalid remote membership role.")?;
    Ok(json!({
        "hostId": required_string(accepted, "hostId")?,
        "membershipId": required_string(accepted, "membershipId")?,
        "role": role,
    }))
}

fn decode_remote_member(value: &Value) -> Decoded {
    let member = record(value, "remote member")?;
    let role = member.get("role").and_then(Value::as_str).filter(|role| matches!(*role, "owner" | "admin" | "member"));
    let Some(role) = role else { return Err(fail("Invalid remote member role.")) };
    let status = member.get("status").and_then(Value::as_str).filter(|status| matches!(*status, "active" | "revoked"));
    let Some(status) = status else { return Err(fail("Invalid remote member status.")) };
    if !is_number(member.get("createdAt")) {
        return Err(fail("Invalid remote member creation time."));
    }
    if !is_null(member.get("name")) && !is_string(member.get("name")) {
        return Err(fail("Invalid remote member name."));
    }
    if !is_null(member.get("avatarUrl")) && !is_string(member.get("avatarUrl")) {
        return Err(fail("Invalid remote member avatar."));
    }
    let mut out = Map::new();
    out.insert("membershipId".to_owned(), json!(required_string(member, "membershipId")?));
    out.insert("email".to_owned(), json!(required_string(member, "email")?));
    out.insert("name".to_owned(), field(member, "name"));
    out.insert("avatarUrl".to_owned(), field(member, "avatarUrl"));
    if let Some(color) = optional_chat_color(member.get("chatColor")) {
        out.insert("chatColor".to_owned(), color);
    }
    out.insert("role".to_owned(), json!(role));
    out.insert("status".to_owned(), json!(status));
    out.insert("createdAt".to_owned(), field(member, "createdAt"));
    if is_number(member.get("rejoinedAt")) {
        out.insert("rejoinedAt".to_owned(), field(member, "rejoinedAt"));
    }
    Ok(Value::Object(out))
}

/// `decodeRemoteMembers`.
pub fn decode_remote_members(value: &Value) -> Result<Vec<Value>, AuthError> {
    let list = record(value, "remote member list")?;
    let Some(Value::Array(members)) = list.get("members") else { return Err(fail("Invalid remote member list.")) };
    members.iter().map(decode_remote_member).collect()
}

fn text(record: &Map<String, Value>, name: &str) -> Result<Value, AuthError> {
    match record.get(name) {
        Some(value @ Value::String(_)) => Ok(value.clone()),
        _ => Err(AuthError::message(format!("Invalid {name}."))),
    }
}

fn timestamp(record: &Map<String, Value>, name: &str, label: &str) -> Result<Value, AuthError> {
    match record.get(name) {
        Some(value) if js::is_safe_integer(value) => Ok(value.clone()),
        _ => Err(AuthError::message(format!("Invalid {label}."))),
    }
}

/// `decodeRemoteSession` (`remote-control-plane.ts`).
pub fn decode_remote_session(value: &Value) -> Decoded {
    let session = record(value, "remote session")?;
    Ok(json!({
        "sessionId": text(session, "sessionId")?,
        "hostId": text(session, "hostId")?,
        "expiresAt": timestamp(session, "expiresAt", "remote session expiration")?,
    }))
}

/// `decodeRemoteSessionTicket` (`remote-control-plane.ts`): the Signal address is `wss:`, or `ws:` on a development
/// host.
pub fn decode_remote_session_ticket(value: &Value) -> Decoded {
    let ticket = record(value, "remote connection bootstrap")?;
    let signal_url = text(ticket, "signalUrl")?;
    let signal = url::Url::parse(signal_url.as_str().unwrap_or_default()).map_err(|_| fail("Invalid URL"))?;
    let development = signal.host_str().is_some_and(crate::mobile_connect::is_development_host);
    if signal.scheme() != "wss" && !(signal.scheme() == "ws" && development) {
        return Err(fail("Invalid Remote Signal URL."));
    }
    Ok(json!({
        "ticket": text(ticket, "ticket")?,
        "expiresAt": timestamp(ticket, "expiresAt", "remote ticket expiration")?,
        "signalUrl": signal_url,
    }))
}

/// `decodeRemoteSignalHomes`.
pub fn decode_remote_signal_homes(value: &Value) -> Result<Vec<Value>, AuthError> {
    let Some(Value::Array(homes)) = record(value, "Signal homes")?.get("homes") else {
        return Err(fail("Invalid Signal homes."));
    };
    homes
        .iter()
        .map(|home| {
            let entry = record(home, "Signal home")?;
            let id = required_string(entry, "id")?;
            let url = required_string(entry, "url")?;
            let websocket = url.starts_with("ws:") || url.starts_with("wss:");
            if !SIGNAL_HOME_ID.is_match(&id) || !websocket {
                return Err(fail("Invalid Signal home."));
            }
            Ok(json!({ "id": id, "url": url }))
        })
        .collect()
}

/// `decodeLinkedRoute(value, label, field)`: `{ ticket, ids }` (`ids` is `null` unless a list of strings).
pub fn decode_linked_route(value: &Value, label: &str, list: &str) -> Decoded {
    let route = record(value, label)?;
    let ids = match route.get(list) {
        Some(Value::Array(ids)) if ids.iter().all(Value::is_string) => Value::Array(ids.clone()),
        _ => Value::Null,
    };
    Ok(json!({ "ticket": required_string(route, "ticket")?, "ids": ids }))
}

/// `decodeGitHubRouteTicket`.
pub fn decode_github_route_ticket(value: &Value) -> Decoded {
    let route = record(value, "GitHub route")?;
    let Some(Value::Array(repositories)) = route.get("repositories") else {
        return Err(fail("The GitHub route has no repository list."));
    };
    let ticket = required_string(route, "ticket")?;
    let repositories = repositories
        .iter()
        .map(|repository| {
            let valid = repository.as_object().filter(|repository| {
                is_number(repository.get("id"))
                    && is_number(repository.get("installationId"))
                    && repository.get("fullName").and_then(Value::as_str).is_some_and(|name| GITHUB_REPOSITORY_NAME.is_match(name))
                    && matches!(repository.get("events"), Some(Value::Bool(_)))
            });
            let Some(repository) = valid else { return Err(fail("The GitHub route has an invalid repository.")) };
            Ok(json!({
                "id": field(repository, "id"),
                "installationId": field(repository, "installationId"),
                "fullName": field(repository, "fullName"),
                "events": field(repository, "events"),
            }))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(json!({ "ticket": ticket, "repositories": repositories }))
}

/// The Telegram link of `createTelegramLink`: `{ botUsername, code }`.
pub fn decode_telegram_link(value: &Value) -> Decoded {
    let link = record(value, "Telegram link")?;
    let bot_username = required_string(link, "botUsername")?;
    let code = required_string(link, "code")?;
    if !TELEGRAM_BOT_USERNAME.is_match(&bot_username) || !TELEGRAM_LINK_CODE.is_match(&code) {
        return Err(fail("The Telegram link is invalid."));
    }
    Ok(json!({ "botUsername": bot_username, "code": code }))
}

/// `requiredString(decodeRecord(value, label), name)`.
pub fn decode_field(value: &Value, label: &str, name: &str) -> Result<String, AuthError> {
    required_string(record(value, label)?, name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_keep_the_order_and_drop_bad_extras() {
        let host = json!({
            "hidden": true, "role": "owner", "membershipId": "m", "authEpoch": 2, "keyHandovers": [{ "hostId": "h" }],
            "devicePublicKey": null, "appearance": { "shape": "galet", "color": "#00aaff", "x": 1 }, "logoKey": "k",
            "name": "Home", "hostId": "h", "memberLimit": 0, "hosted": true, "storageGb": 5, "paymentRequired": true,
        });
        assert_eq!(
            serde_json::to_string(&decode_remote_hosts(&json!({ "hosts": [host] })).unwrap()).unwrap(),
            r##"[{"hostId":"h","name":"Home","logoKey":"k","appearance":{"shape":"galet","color":"#00aaff"},"devicePublicKey":null,"keyHandovers":[],"authEpoch":2,"membershipId":"m","role":"owner","hosted":true,"storageGb":5,"hidden":true}]"##
        );
        let bad = |patch: Value| {
            let mut host = json!({ "hostId": "h", "name": "n", "logoKey": null, "devicePublicKey": null, "authEpoch": 1, "membershipId": "m", "role": "admin" });
            for (key, value) in patch.as_object().unwrap() {
                host[key] = value.clone();
            }
            decode_remote_hosts(&json!({ "hosts": [host] })).unwrap_err().text()
        };
        assert_eq!(bad(json!({ "authEpoch": 0 })), "Invalid remote auth epoch.");
        assert_eq!(bad(json!({ "logoKey": 1 })), "Invalid remote host logo.");
        assert_eq!(bad(json!({ "devicePublicKey": 1 })), "Invalid remote host key.");
        assert_eq!(bad(json!({ "role": "x" })), "Invalid remote host role.");
        assert_eq!(bad(json!({ "membershipId": 1 })), "Invalid membershipId.");
        assert_eq!(decode_remote_hosts(&json!({ "hosts": {} })).unwrap_err().text(), "Invalid remote host list.");
        assert_eq!(decode_remote_hosts(&json!([])).unwrap_err().text(), "Invalid remote hosts.");
    }

    #[test]
    fn host_key_handovers_are_all_or_nothing() {
        let signature = "s".repeat(86);
        let good = json!({ "hostId": "h", "issuedAt": 5, "previousPublicKey": "a", "publicKey": "b", "previousSignature": signature, "signature": signature });
        assert_eq!(optional_host_key_handovers(Some(&json!([good.clone()]))), json!([good.clone()]));
        assert_eq!(optional_host_key_handovers(Some(&json!([good.clone(), { "hostId": "" }]))), json!([]));
        assert_eq!(optional_host_key_handovers(Some(&Value::Array(vec![good; 33]))), json!([]));
    }

    #[test]
    fn invites_members_and_sessions() {
        let invite = json!({ "inviteId": "i", "email": null, "role": "member", "expiresAt": 8_640_000_000_000_000u64, "usedAt": null, "revokedAt": 5, "useCount": -1 });
        assert_eq!(
            serde_json::to_string(&decode_remote_invites(&json!({ "invites": [invite] })).unwrap()).unwrap(),
            r#"[{"inviteId":"i","email":null,"role":"member","expiresAt":8640000000000000,"usedAt":null,"revokedAt":5,"permanent":true,"useCount":0}]"#
        );
        let created = decode_created_remote_invite(&json!({ "inviteId": "i", "token": "t", "expiresAt": 10, "permanent": false, "useCount": 3 })).unwrap();
        assert_eq!(created, json!({ "inviteId": "i", "token": "t", "expiresAt": 10, "permanent": false, "useCount": 3 }));
        let member = json!({ "membershipId": "m", "email": "e", "name": null, "avatarUrl": "/a.png", "chatColor": "red", "role": "owner", "status": "active", "createdAt": 1 });
        assert_eq!(
            serde_json::to_string(&decode_remote_members(&json!({ "members": [member] })).unwrap()).unwrap(),
            r#"[{"membershipId":"m","email":"e","name":null,"avatarUrl":"/a.png","chatColor":null,"role":"owner","status":"active","createdAt":1}]"#
        );
        assert_eq!(decode_accepted_remote_invite(&json!({ "role": "owner" })).unwrap_err().text(), "Invalid remote membership role.");
        let ticket = |url: &str| decode_remote_session_ticket(&json!({ "ticket": "t", "expiresAt": 1, "signalUrl": url }));
        assert_eq!(ticket("wss://signal.example.com/v1").unwrap()["signalUrl"], "wss://signal.example.com/v1");
        assert!(ticket("ws://192.168.1.4:8787").is_ok());
        assert_eq!(ticket("ws://signal.example.com").unwrap_err().text(), "Invalid Remote Signal URL.");
        assert_eq!(ticket("not a url").unwrap_err().text(), "Invalid URL");
        assert_eq!(decode_remote_session(&json!({ "sessionId": "s", "hostId": "h", "expiresAt": 1.5 })).unwrap_err().text(), "Invalid remote session expiration.");
    }

    #[test]
    fn routes_and_links() {
        assert_eq!(decode_linked_route(&json!({ "ticket": "t", "teams": ["a", 1] }), "Slack route", "teams").unwrap(), json!({ "ticket": "t", "ids": null }));
        assert_eq!(decode_linked_route(&json!({ "ticket": "t", "chats": ["a"] }), "Telegram route", "chats").unwrap(), json!({ "ticket": "t", "ids": ["a"] }));
        assert_eq!(decode_telegram_link(&json!({ "botUsername": "bot", "code": "c".repeat(32) })).unwrap_err().text(), "The Telegram link is invalid.");
        let repository = json!({ "id": 1, "installationId": 2, "fullName": "o/r", "events": true, "extra": 1 });
        assert_eq!(
            decode_github_route_ticket(&json!({ "ticket": "t", "repositories": [repository] })).unwrap(),
            json!({ "ticket": "t", "repositories": [{ "id": 1, "installationId": 2, "fullName": "o/r", "events": true }] })
        );
        assert_eq!(decode_github_route_ticket(&json!({ "ticket": "t" })).unwrap_err().text(), "The GitHub route has no repository list.");
        let homes = json!({ "homes": [{ "id": "eu-1", "url": "wss://eu.example.com" }] });
        assert_eq!(decode_remote_signal_homes(&homes).unwrap(), vec![json!({ "id": "eu-1", "url": "wss://eu.example.com" })]);
        assert_eq!(decode_remote_signal_homes(&json!({ "homes": [{ "id": "EU", "url": "wss://x" }] })).unwrap_err().text(), "Invalid Signal home.");
    }
}
