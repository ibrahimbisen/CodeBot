//! The decoders of the account service's answers (`central-auth-records.ts` and the contract decoders it uses), with
//! the same error texts and the same key order of the decoded objects (the renderer and the session file get them).
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::errors::AuthError;
use crate::js::{self, record, required_string};

pub type Decoded = Result<Value, AuthError>;

/// `isAvatarColor`: `/^#[0-9a-f]{6}$/`.
pub fn is_avatar_color(value: &Value) -> bool {
    value.as_str().is_some_and(|text| {
        text.len() == 7 && text.starts_with('#') && text[1..].chars().all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
    })
}

/// `decodeVoid`: no data (an empty answer or JSON `null`).
pub fn decode_void(value: &Value) -> Decoded {
    match value {
        Value::Null => Ok(Value::Null),
        _ => Err(AuthError::message("The account service returned data.")),
    }
}

/// `decodeRecordHealth`.
pub fn decode_health(value: &Value) -> Decoded {
    record(value, "health response").map(|_| value.clone())
}

/// `decodeCentralAuthUser`: `{ id, email, name, avatarUrl, analyticsEnabled, chatColor? }`.
pub fn decode_user(value: &Value) -> Decoded {
    let user = record(value, "account user")?;
    let name = user.get("name");
    let avatar = user.get("avatarUrl");
    if !matches!(name, Some(Value::Null | Value::String(_))) {
        return Err(AuthError::message("Invalid account name."));
    }
    if !matches!(avatar, Some(Value::Null | Value::String(_))) {
        return Err(AuthError::message("Invalid account avatar."));
    }
    let analytics = match user.get("analyticsEnabled") {
        None | Some(Value::Null) => Value::Null,
        Some(Value::Bool(on)) => Value::Bool(*on),
        Some(_) => return Err(AuthError::message("Invalid account analytics answer.")),
    };
    let mut out = Map::new();
    out.insert("id".to_owned(), json!(required_string(user, "id")?));
    out.insert("email".to_owned(), json!(required_string(user, "email")?));
    out.insert("name".to_owned(), name.cloned().unwrap_or(Value::Null));
    out.insert("avatarUrl".to_owned(), avatar.cloned().unwrap_or(Value::Null));
    out.insert("analyticsEnabled".to_owned(), analytics);
    if let Some(color) = user.get("chatColor") {
        out.insert("chatColor".to_owned(), if is_avatar_color(color) { color.clone() } else { Value::Null });
    }
    Ok(Value::Object(out))
}

/// `decodeSessionResponse`: `{ sessionToken, user }`.
pub fn decode_session(value: &Value) -> Decoded {
    let session = record(value, "session")?;
    let token = required_string(session, "sessionToken")?;
    let user = decode_user(session.get("user").unwrap_or(&Value::Null))?;
    Ok(json!({ "sessionToken": token, "user": user }))
}

/// `decodeTicketResponse`: `{ ticket, expiresAt }`.
/// `parseServerClaim`: `{ claim, expiresAt }`, the claim 16 to 128 characters of `[A-Za-z0-9_-]`.
pub fn decode_server_claim(value: &Value) -> Decoded {
    let invalid = || AuthError::message("The account service returned an invalid server claim.");
    let claim = record(value, "server claim")?;
    let text = claim.get("claim").and_then(Value::as_str).ok_or_else(invalid)?;
    if !(16..=128).contains(&text.len()) || !text.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-') {
        return Err(invalid());
    }
    let expires = match claim.get("expiresAt") {
        Some(number @ Value::Number(_)) => number.clone(),
        _ => return Err(invalid()),
    };
    Ok(json!({ "claim": text, "expiresAt": expires }))
}

pub fn decode_ticket(value: &Value) -> Decoded {
    let ticket = record(value, "team ticket")?;
    let expires = match ticket.get("expiresAt") {
        Some(number @ Value::Number(_)) => number.clone(),
        _ => return Err(AuthError::message("Invalid team ticket expiration.")),
    };
    Ok(json!({ "ticket": required_string(ticket, "ticket")?, "expiresAt": expires }))
}

/// `decodeMobileConnectLinkResponse`: `{ link, createdAt }`.
pub fn decode_mobile_connect_link(value: &Value) -> Decoded {
    let link = record(value, "Mobile Connect link")?;
    let created = match link.get("createdAt") {
        Some(number @ Value::Number(_)) => number.clone(),
        _ => return Err(AuthError::message("Invalid Mobile Connect link date.")),
    };
    Ok(json!({ "link": required_string(link, "link")?, "createdAt": created }))
}

/// `decodeMobileConnectedDevices(...).devices`.
pub fn decode_mobile_devices(value: &Value) -> Decoded {
    let list = record(value, "mobile devices")?;
    let Some(Value::Array(devices)) = list.get("devices") else {
        return Err(AuthError::message("Invalid mobile device list."));
    };
    devices.iter().map(decode_mobile_device).collect::<Result<Vec<_>, _>>().map(Value::Array)
}

fn decode_mobile_device(value: &Value) -> Decoded {
    let device = record(value, "mobile device")?;
    let (Some(connected @ Value::Number(_)), Some(active @ Value::Number(_))) =
        (device.get("connectedAt"), device.get("lastActiveAt"))
    else {
        return Err(AuthError::message("Invalid mobile device timestamps."));
    };
    let platform = match device.get("platform").and_then(Value::as_str) {
        Some(platform @ ("ios" | "android" | "unknown")) => platform,
        _ => return Err(AuthError::message("Invalid mobile device platform.")),
    };
    let via = if device.get("via").and_then(Value::as_str) == Some("link") { "link" } else { "code" };
    Ok(json!({
        "sessionId": required_string(device, "sessionId")?,
        "name": required_string(device, "name")?,
        "platform": platform,
        "connectedAt": connected,
        "lastActiveAt": active,
        "via": via,
    }))
}

/// `decodeCompanySignInSettings`.
pub fn decode_company_sign_in_settings(value: &Value) -> Decoded {
    let settings = record(value, "company sign-in settings")?;
    let domain_record = record(settings.get("domainRecord").unwrap_or(&Value::Null), "company sign-in domain record")?;
    let redirect_uri = required_string(settings, "redirectUri")?;
    let scim_url = required_string(settings, "scimUrl")?;
    let name = required_string(domain_record, "name")?;
    let record_value = required_string(domain_record, "value")?;
    let domain_check = js::required_boolean(settings, "domainCheck")?;
    let connection = match settings.get("connection") {
        Some(Value::Null) => Value::Null,
        other => decode_company_sign_in_connection(other.unwrap_or(&Value::Null))?,
    };
    Ok(json!({
        "redirectUri": redirect_uri,
        "scimUrl": scim_url,
        "domainRecord": { "name": name, "value": record_value },
        "domainCheck": domain_check,
        "connection": connection,
    }))
}

fn decode_company_sign_in_connection(value: &Value) -> Decoded {
    let connection = record(value, "company sign-in connection")?;
    let domains = match connection.get("domains") {
        Some(Value::Array(domains)) if domains.iter().all(Value::is_string) => domains.clone(),
        _ => return Err(AuthError::message("Invalid company sign-in domains.")),
    };
    Ok(json!({
        "issuer": required_string(connection, "issuer")?,
        "clientId": required_string(connection, "clientId")?,
        "domains": domains,
        "enabled": js::required_boolean(connection, "enabled")?,
        "testedAt": js::required_number(connection, "testedAt")?,
        "scimTokenCreatedAt": js::nullable_number(connection, "scimTokenCreatedAt")?,
    }))
}

/// `decodeCompanySignInScimToken`.
pub fn decode_scim_token(value: &Value) -> Decoded {
    let token = record(value, "SCIM token")?;
    Ok(json!({ "token": required_string(token, "token")?, "createdAt": js::required_number(token, "createdAt")? }))
}

/// `decodeAuthorizationUrl`: an http(s) page, as `new URL(...).toString()` writes it.
pub fn decode_authorization_url(value: &Value) -> Result<String, AuthError> {
    let page = record(value, "company sign-in page")?;
    let text = required_string(page, "authorizationUrl")?;
    let url = url::Url::parse(&text).map_err(|_| AuthError::message("Invalid URL"))?;
    if url.scheme() != "https" && url.scheme() != "http" {
        return Err(AuthError::message("Invalid company sign-in page."));
    }
    Ok(url.to_string())
}

fn owner_text(value: Option<&Value>) -> Result<Value, AuthError> {
    match value {
        Some(Value::String(text)) if !text.is_empty() => Ok(json!(text)),
        _ => Err(AuthError::message("Invalid ownership transfer.")),
    }
}

fn owner_time(value: Option<&Value>) -> Result<Value, AuthError> {
    match value {
        Some(number @ Value::Number(_)) => Ok(number.clone()),
        _ => Err(AuthError::message("Invalid ownership transfer.")),
    }
}

/// `decodeOwnerTransfer`.
pub fn decode_owner_transfer(value: &Value) -> Decoded {
    let transfer = record(value, "ownership transfer")?;
    let from_name = transfer.get("fromName");
    if !matches!(from_name, Some(Value::Null | Value::String(_))) {
        return Err(AuthError::message("Invalid ownership transfer."));
    }
    Ok(json!({
        "transferId": owner_text(transfer.get("transferId"))?,
        "hostId": owner_text(transfer.get("hostId"))?,
        "hostName": owner_text(transfer.get("hostName"))?,
        "fromEmail": owner_text(transfer.get("fromEmail"))?,
        "fromName": from_name.cloned().unwrap_or(Value::Null),
        "toEmail": owner_text(transfer.get("toEmail"))?,
        "createdAt": owner_time(transfer.get("createdAt"))?,
        "expiresAt": owner_time(transfer.get("expiresAt"))?,
    }))
}

/// `decodePendingOwnerTransfer`.
pub fn decode_pending_owner_transfer(value: &Value) -> Decoded {
    let pending = record(value, "pending ownership transfer")?;
    match pending.get("transfer") {
        Some(Value::Null) => Ok(Value::Null),
        other => decode_owner_transfer(other.unwrap_or(&Value::Null)),
    }
}

/// `decodeIncomingOwnerTransfers`.
pub fn decode_incoming_owner_transfers(value: &Value) -> Decoded {
    let list = record(value, "ownership transfers")?;
    let Some(Value::Array(transfers)) = list.get("transfers") else {
        return Err(AuthError::message("Invalid ownership transfers."));
    };
    transfers.iter().map(decode_owner_transfer).collect::<Result<Vec<_>, _>>().map(Value::Array)
}

/// `decodeAcceptedOwnerTransfer`.
pub fn decode_accepted_owner_transfer(value: &Value) -> Decoded {
    let accepted = record(value, "accepted ownership transfer")?;
    Ok(json!({ "hostId": owner_text(accepted.get("hostId"))?, "hostName": owner_text(accepted.get("hostName"))? }))
}

static UUID: LazyLock<Regex> = LazyLock::new(|| Regex::new(ZOD_UUID_PATTERN).unwrap());
const ZOD_UUID_PATTERN: &str = "^([0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[1-8][0-9a-fA-F]{3}-[89abAB][0-9a-fA-F]{3}-[0-9a-fA-F]{12}|00000000-0000-0000-0000-000000000000|ffffffff-ffff-ffff-ffff-ffffffffffff)$";

/// zod's `parsedType(input)` for JSON values (`undefined` when the key is missing).
fn zod_type(value: Option<&Value>) -> &'static str {
    match value {
        None => "undefined",
        Some(Value::Null) => "null",
        Some(Value::Array(_)) => "array",
        Some(Value::Object(_)) => "object",
        Some(Value::Number(_)) => "number",
        Some(Value::String(_)) => "string",
        Some(Value::Bool(_)) => "boolean",
    }
}

pub(crate) fn zod_invalid_type(expected: &str, input: Option<&Value>, path: &[Value]) -> Value {
    json!({
        "expected": expected,
        "code": "invalid_type",
        "path": path,
        "message": format!("Invalid input: expected {expected}, received {}", zod_type(input)),
    })
}

/// The `listAccountSessions` schema (zod 4): `{ sessions: [{ sessionId: uuid, name, kind: desktop|mobile, current,
/// connectedAt, lastActiveAt, hostedServer? }] }`. The answer has the schema's keys in its order; a failure is a
/// `ZodError` whose message is the issues as `JSON.stringify(issues, null, 2)`.
pub fn decode_account_sessions(value: &Value) -> Decoded {
    let mut issues = Vec::new();
    let Some(root) = value.as_object() else {
        issues.push(zod_invalid_type("object", Some(value), &[]));
        return Err(zod_error(&issues));
    };
    let sessions = match root.get("sessions") {
        Some(Value::Array(list)) => list,
        other => {
            issues.push(zod_invalid_type("array", other, &[json!("sessions")]));
            return Err(zod_error(&issues));
        }
    };
    let mut out = Vec::with_capacity(sessions.len());
    for (index, item) in sessions.iter().enumerate() {
        let base = [json!("sessions"), json!(index)];
        let at = |key: &str| -> Vec<Value> { base.iter().cloned().chain([json!(key)]).collect() };
        let Some(session) = item.as_object() else {
            issues.push(zod_invalid_type("object", Some(item), &base));
            continue;
        };
        let mut decoded = Map::new();
        match session.get("sessionId") {
            Some(Value::String(id)) if UUID.is_match(id) => {
                decoded.insert("sessionId".to_owned(), json!(id));
            }
            Some(Value::String(_)) => issues.push(json!({
                "origin": "string",
                "code": "invalid_format",
                "format": "uuid",
                "pattern": format!("/{ZOD_UUID_PATTERN}/"),
                "path": at("sessionId"),
                "message": "Invalid UUID",
            })),
            other => issues.push(zod_invalid_type("string", other, &at("sessionId"))),
        }
        match session.get("name") {
            Some(Value::String(name)) => {
                decoded.insert("name".to_owned(), json!(name));
            }
            other => issues.push(zod_invalid_type("string", other, &at("name"))),
        }
        match session.get("kind").and_then(Value::as_str) {
            Some(kind @ ("desktop" | "mobile")) => {
                decoded.insert("kind".to_owned(), json!(kind));
            }
            _ => issues.push(json!({
                "code": "invalid_value",
                "values": ["desktop", "mobile"],
                "path": at("kind"),
                "message": "Invalid option: expected one of \"desktop\"|\"mobile\"",
            })),
        }
        match session.get("current") {
            Some(Value::Bool(current)) => {
                decoded.insert("current".to_owned(), json!(current));
            }
            other => issues.push(zod_invalid_type("boolean", other, &at("current"))),
        }
        for key in ["connectedAt", "lastActiveAt"] {
            match session.get(key) {
                Some(number @ Value::Number(_)) => {
                    decoded.insert(key.to_owned(), number.clone());
                }
                other => issues.push(zod_invalid_type("number", other, &at(key))),
            }
        }
        match session.get("hostedServer") {
            None => {}
            Some(Value::Bool(hosted)) => {
                decoded.insert("hostedServer".to_owned(), json!(hosted));
            }
            other => issues.push(zod_invalid_type("boolean", other, &at("hostedServer"))),
        }
        out.push(Value::Object(decoded));
    }
    if issues.is_empty() { Ok(json!({ "sessions": out })) } else { Err(zod_error(&issues)) }
}

pub(crate) fn zod_error(issues: &[Value]) -> AuthError {
    AuthError::Zod(serde_json::to_string_pretty(issues).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn users_decode_in_the_contract_order() {
        let user = decode_user(&json!({ "email": "a@b.c", "id": "u1", "name": null, "avatarUrl": "/a.png", "chatColor": "#00aaff", "x": 1 })).unwrap();
        assert_eq!(
            serde_json::to_string(&user).unwrap(),
            r##"{"id":"u1","email":"a@b.c","name":null,"avatarUrl":"/a.png","analyticsEnabled":null,"chatColor":"#00aaff"}"##
        );
        let gray = decode_user(&json!({ "id": "u1", "email": "e", "name": "N", "avatarUrl": null, "chatColor": "red" })).unwrap();
        assert_eq!(gray["chatColor"], Value::Null);
        assert!(decode_user(&json!({ "id": "u1", "email": "e", "name": "N", "avatarUrl": null })).unwrap().get("chatColor").is_none());
        assert_eq!(decode_user(&json!({ "id": "u1", "email": "e", "avatarUrl": null })).unwrap_err().text(), "Invalid account name.");
        assert_eq!(decode_user(&json!({ "email": "e", "name": null, "avatarUrl": null })).unwrap_err().text(), "Invalid id.");
        assert_eq!(decode_user(&json!([])).unwrap_err().text(), "Invalid account user.");
        assert_eq!(
            decode_user(&json!({ "id": "u", "email": "e", "name": null, "avatarUrl": null, "analyticsEnabled": 1 })).unwrap_err().text(),
            "Invalid account analytics answer."
        );
    }

    #[test]
    fn account_sessions_follow_the_zod_schema() {
        let ok = decode_account_sessions(&json!({ "sessions": [{
            "lastActiveAt": 2, "connectedAt": 1, "current": true, "kind": "desktop", "name": "Mac",
            "sessionId": "123e4567-e89b-12d3-a456-426614174000", "extra": 1,
        }] }))
        .unwrap();
        assert_eq!(
            serde_json::to_string(&ok).unwrap(),
            r#"{"sessions":[{"sessionId":"123e4567-e89b-12d3-a456-426614174000","name":"Mac","kind":"desktop","current":true,"connectedAt":1,"lastActiveAt":2}]}"#
        );
        let error = decode_account_sessions(&json!({ "sessions": [{ "sessionId": "x", "name": 1, "kind": "tv", "current": true, "connectedAt": 1, "lastActiveAt": 2 }] })).unwrap_err();
        let AuthError::Zod(text) = &error else { panic!("{error:?}") };
        let issues: Value = serde_json::from_str(text).unwrap();
        assert_eq!(issues[0]["code"], "invalid_format");
        assert_eq!(issues[1]["message"], "Invalid input: expected string, received number");
        assert_eq!(issues[2]["message"], "Invalid option: expected one of \"desktop\"|\"mobile\"");
        assert!(text.starts_with("[\n  {\n    \"origin\": \"string\","));
        assert_eq!(error.error_reference().as_deref(), Some("error/ZodError"));
    }

    #[test]
    fn owner_transfers_and_devices_decode() {
        let transfer = json!({ "transferId": "t", "hostId": "h", "hostName": "H", "fromEmail": "f", "fromName": null, "toEmail": "t@x", "createdAt": 1, "expiresAt": 2 });
        assert_eq!(decode_incoming_owner_transfers(&json!({ "transfers": [transfer] })).unwrap()[0]["hostName"], "H");
        assert_eq!(decode_owner_transfer(&json!({ "transferId": "" })).unwrap_err().text(), "Invalid ownership transfer.");
        let devices = decode_mobile_devices(&json!({ "devices": [{ "sessionId": "s", "name": "n", "platform": "ios", "connectedAt": 1, "lastActiveAt": 2, "via": "x" }] })).unwrap();
        assert_eq!(devices[0]["via"], "code");
        assert_eq!(decode_mobile_devices(&json!({ "devices": [{ "platform": "ios" }] })).unwrap_err().text(), "Invalid mobile device timestamps.");
    }

    #[test]
    fn company_settings_decode() {
        let settings = json!({ "redirectUri": "r", "scimUrl": "s", "domainRecord": { "name": "n", "value": "v" }, "domainCheck": true, "connection": null });
        assert_eq!(decode_company_sign_in_settings(&settings).unwrap()["connection"], Value::Null);
        assert_eq!(decode_authorization_url(&json!({ "authorizationUrl": "https://x.example/a b" })).unwrap(), "https://x.example/a%20b");
        assert_eq!(decode_authorization_url(&json!({ "authorizationUrl": "ftp://x" })).unwrap_err().text(), "Invalid company sign-in page.");
    }
}
