//! The payload checks of the `auth:*` channels (`validation.ts`, `app-inputs.ts`, `avatar-inputs.ts` and the parsers
//! of `account-handlers.ts`), with the same error texts.
use std::sync::LazyLock;

use base64::Engine;
use regex::Regex;
use serde_json::{Map, Value, json};
use unicode_normalization::UnicodeNormalization;
use unicode_segmentation::UnicodeSegmentation;

use crate::errors::AuthError;
use crate::js;
use crate::texts;

pub const IDENTIFIER_LIMIT: usize = 128;
pub const BROWSER_URL_LIMIT: usize = 8_192;
pub const HOSTNAME_LIMIT: usize = 253;
const ACCOUNT_NAME_LIMIT: usize = 120;
const PROFILE_NAME_MIN: usize = 3;
const PROFILE_NAME_MAX: usize = 20;
const COMPANY_SIGN_IN_FIELD: usize = 1_024;
const COMPANY_SIGN_IN_DOMAINS: usize = 20;
const AVATAR_STORED_BYTES: usize = 512 * 1024;
const EMAIL_LIMIT: usize = 254;
const PASSWORD_LIMIT: usize = 256;

static UNSAFE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\p{Cc}\p{Zl}\p{Zp}]").unwrap());
static FORMAT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\p{Cf}$").unwrap());
static JOINER_NEIGHBOR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[\p{L}\p{M}\p{N}\p{S}]$").unwrap());
static SPACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\p{Zs}+").unwrap());

fn fail(text: impl Into<String>) -> AuthError {
    AuthError::Message(text.into())
}

/// `requireString(value, field, maxLength)`.
pub fn require_string(value: &Value, field: &str, max: usize) -> Result<String, AuthError> {
    let Some(text) = value.as_str().filter(|text| !js::trim(text).is_empty()) else {
        return Err(fail(format!("{field} is required.")));
    };
    if js::utf16_len(text) > max {
        return Err(fail(format!("{field} is too long.")));
    }
    Ok(text.to_owned())
}

pub fn parse_password_sign_in(input: &Value) -> Result<crate::central_auth::PasswordSignIn, AuthError> {
    if !input.is_object() {
        return Err(fail("Invalid sign-in input."));
    }
    let email = require_string(&input["email"], "email", EMAIL_LIMIT)?;
    let password = require_string(&input["password"], "password", PASSWORD_LIMIT)?;
    let name = match &input["name"] {
        Value::Null => None,
        Value::String(name) if js::utf16_len(name) <= ACCOUNT_NAME_LIMIT => Some(name.clone()),
        _ => return Err(fail("name is too long.")),
    };
    let create_account = input["createAccount"].as_bool().unwrap_or(false);
    Ok(crate::central_auth::PasswordSignIn { email, password, name, create_account })
}

/// `normalizeAccountName(value)`.
pub fn normalize_account_name(value: &str) -> String {
    let composed: String = value.nfc().collect();
    js::trim(&SPACES.replace_all(&composed, " ")).to_owned()
}

/// `hasUnsafeAccountNameCharacters(value)`.
fn has_unsafe_characters(value: &str) -> bool {
    if UNSAFE.is_match(value) {
        return true;
    }
    let characters: Vec<char> = value.chars().collect();
    characters.iter().enumerate().any(|(index, character)| {
        let mut buffer = [0u8; 4];
        if !FORMAT.is_match(character.encode_utf8(&mut buffer)) {
            return false;
        }
        if !matches!(character, '\u{200c}' | '\u{200d}') {
            return true;
        }
        let neighbor = |at: Option<&char>| at.is_some_and(|c| JOINER_NEIGHBOR.is_match(c.encode_utf8(&mut [0u8; 4])));
        index == 0 || !neighbor(characters.get(index - 1)) || !neighbor(characters.get(index + 1))
    })
}

/// `parseProfileName(input)`.
pub fn parse_profile_name(input: &Value) -> Result<String, AuthError> {
    let value = require_string(input, "name", ACCOUNT_NAME_LIMIT)?;
    let name = normalize_account_name(&value);
    let length = name.graphemes(true).count();
    let invalid = has_unsafe_characters(&value)
        || !(PROFILE_NAME_MIN..=PROFILE_NAME_MAX).contains(&length)
        || js::utf16_len(&name) > ACCOUNT_NAME_LIMIT;
    if invalid {
        return Err(fail(format!("name must contain {PROFILE_NAME_MIN} to {PROFILE_NAME_MAX} safe characters.")));
    }
    Ok(name)
}

/// `parseChatColor(input)`.
pub fn parse_chat_color(input: &Value) -> Result<Option<String>, AuthError> {
    match input {
        Value::Null => Ok(None),
        value if crate::records::is_avatar_color(value) => Ok(value.as_str().map(str::to_owned)),
        _ => Err(fail("chatColor must be null or a lower-case #rrggbb color.")),
    }
}

/// A `Uint8Array` as it crosses the shell: `{"$bytes":"<base64>"}` (`crates/tauri-shell/web/src/ipc-bytes.ts`). Electron
/// checks `instanceof Uint8Array`, so any other form (a list of numbers, an object with index keys) is not bytes.
pub fn bytes_of(value: &Value) -> Option<Vec<u8>> {
    match value.as_object()?.get("$bytes")? {
        Value::String(encoded) if value.as_object()?.len() == 1 => base64::engine::general_purpose::STANDARD.decode(encoded).ok(),
        _ => None,
    }
}

fn has_bytes(bytes: &[u8], expected: &[u8], offset: usize) -> bool {
    bytes.get(offset..offset + expected.len()) == Some(expected)
}

/// `isValidAvatarImage(mimeType, bytes)`.
pub fn is_valid_avatar_image(mime_type: &str, bytes: &[u8]) -> bool {
    if bytes.is_empty() || bytes.len() > AVATAR_STORED_BYTES {
        return false;
    }
    match mime_type {
        "image/png" => has_bytes(bytes, &[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a], 0),
        "image/jpeg" => has_bytes(bytes, &[0xff, 0xd8, 0xff], 0),
        "image/webp" => has_bytes(bytes, &[0x52, 0x49, 0x46, 0x46], 0) && has_bytes(bytes, &[0x57, 0x45, 0x42, 0x50], 8),
        _ => false,
    }
}

/// `parseAvatarImage(value)`: `(mimeType, bytes)`, or `None` to remove the picture.
pub fn parse_avatar_image(value: &Value) -> Result<Option<(String, Vec<u8>)>, AuthError> {
    if value.is_null() {
        return Ok(None);
    }
    let mime_type = value.get("mimeType").and_then(Value::as_str).filter(|_| value.is_object());
    let bytes = value.get("bytes").and_then(bytes_of);
    match (mime_type, bytes) {
        (Some(mime_type), Some(bytes)) if is_valid_avatar_image(mime_type, &bytes) => Ok(Some((mime_type.to_owned(), bytes))),
        _ => Err(fail(texts::TEAM_LOGO_INVALID)),
    }
}

/// `parseTestCompanySignIn(input)`: the server id and the body fields in the order Electron sends them.
pub fn parse_test_company_sign_in(input: &Value) -> Result<(String, Value), AuthError> {
    let Some(record) = input.as_object() else { return Err(fail("Company sign-in details are required.")) };
    let secret = record.get("clientSecret").and_then(Value::as_str).filter(|secret| js::utf16_len(secret) <= COMPANY_SIGN_IN_FIELD);
    let Some(secret) = secret else { return Err(fail("clientSecret must be a string.")) };
    let Some(domains) = record.get("domains").and_then(Value::as_array).filter(|domains| domains.len() <= COMPANY_SIGN_IN_DOMAINS) else {
        return Err(fail("domains must be a list of at most 20 domains."));
    };
    let null = Value::Null;
    let field = |name: &str| record.get(name).unwrap_or(&null);
    let server_id = require_string(field("serverId"), "serverId", IDENTIFIER_LIMIT)?;
    let issuer = require_string(field("issuer"), "issuer", BROWSER_URL_LIMIT)?;
    let client_id = require_string(field("clientId"), "clientId", COMPANY_SIGN_IN_FIELD)?;
    let domains = domains.iter().map(|domain| require_string(domain, "domain", HOSTNAME_LIMIT)).collect::<Result<Vec<_>, _>>()?;
    let mut body = Map::new();
    body.insert("issuer".to_owned(), json!(issuer));
    body.insert("clientId".to_owned(), json!(client_id));
    body.insert("clientSecret".to_owned(), json!(secret));
    body.insert("domains".to_owned(), json!(domains));
    Ok((server_id, Value::Object(body)))
}

/// `parseSetCompanySignInEnabled(input)`.
pub fn parse_set_company_sign_in_enabled(input: &Value) -> Result<(String, bool), AuthError> {
    let Some(enabled) = input.as_object().and_then(|record| record.get("enabled")).and_then(Value::as_bool) else {
        return Err(fail("enabled must be a boolean."));
    };
    Ok((require_string(input.get("serverId").unwrap_or(&Value::Null), "serverId", IDENTIFIER_LIMIT)?, enabled))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strings_follow_require_string() {
        assert_eq!(require_string(&json!(" \u{feff} "), "url", 10).unwrap_err().text(), "url is required.");
        assert_eq!(require_string(&json!(1), "url", 10).unwrap_err().text(), "url is required.");
        assert_eq!(require_string(&json!("😀😀😀"), "x", 5).unwrap_err().text(), "x is too long.");
        assert_eq!(require_string(&json!(" a "), "x", 5).unwrap(), " a ");
    }

    #[test]
    fn profile_names_are_checked_and_normalized() {
        assert_eq!(parse_profile_name(&json!("  Ada\u{3000}\u{2003}Lovelace ")).unwrap(), "Ada Lovelace");
        let error = "name must contain 3 to 20 safe characters.";
        assert_eq!(parse_profile_name(&json!("ab")).unwrap_err().text(), error);
        assert_eq!(parse_profile_name(&json!("a".repeat(21))).unwrap_err().text(), error);
        assert_eq!(parse_profile_name(&json!("abc\n")).unwrap_err().text(), error);
        assert_eq!(parse_profile_name(&json!("ab\u{200b}c")).unwrap_err().text(), error);
        assert_eq!(parse_profile_name(&json!("Ada\u{200d}Lo")).unwrap(), "Ada\u{200d}Lo");
        assert_eq!(parse_profile_name(&json!("\u{200d}Ada")).unwrap_err().text(), error);
        assert_eq!(parse_profile_name(&json!("Ada \u{200d}Lo")).unwrap_err().text(), error);
        assert_eq!(parse_profile_name(&json!("👨‍👩‍👧👨‍👩‍👧👨‍👩‍👧")).unwrap(), "👨‍👩‍👧👨‍👩‍👧👨‍👩‍👧");
        assert_eq!(parse_profile_name(&json!("  ")).unwrap_err().text(), "name is required.");
    }

    #[test]
    fn avatars_and_colors() {
        let png = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0];
        // The shim's form of a `Uint8Array` (`ipc-bytes.ts`).
        let wire = json!({ "$bytes": base64::engine::general_purpose::STANDARD.encode(png) });
        assert_eq!(parse_avatar_image(&json!({ "mimeType": "image/png", "bytes": wire })).unwrap().unwrap().1, png.to_vec());
        // Electron: `bytes instanceof Uint8Array`, so a plain list or an object with index keys is refused.
        let typed: Value = Value::Object(png.iter().enumerate().map(|(i, b)| (i.to_string(), json!(b))).collect());
        assert_eq!(parse_avatar_image(&json!({ "mimeType": "image/png", "bytes": typed })).unwrap_err().text(), texts::TEAM_LOGO_INVALID);
        assert_eq!(parse_avatar_image(&json!({ "mimeType": "image/png", "bytes": png })).unwrap_err().text(), texts::TEAM_LOGO_INVALID);
        assert_eq!(parse_avatar_image(&json!({ "mimeType": "image/png", "bytes": "iVBORw0KGgoA" })).unwrap_err().text(), texts::TEAM_LOGO_INVALID);
        assert_eq!(parse_avatar_image(&json!({ "mimeType": "image/gif", "bytes": wire })).unwrap_err().text(), texts::TEAM_LOGO_INVALID);
        assert_eq!(parse_avatar_image(&json!({ "mimeType": "image/jpeg", "bytes": wire })).unwrap_err().text(), texts::TEAM_LOGO_INVALID);
        assert_eq!(parse_avatar_image(&Value::Null).unwrap(), None);
        assert_eq!(parse_chat_color(&json!("#00ff aa")).unwrap_err().text(), "chatColor must be null or a lower-case #rrggbb color.");
        assert_eq!(parse_chat_color(&json!("#00ffaa")).unwrap().as_deref(), Some("#00ffaa"));
        assert_eq!(parse_chat_color(&json!("#00FFAA")).unwrap_err().text(), "chatColor must be null or a lower-case #rrggbb color.");
    }

    #[test]
    fn company_sign_in_payloads() {
        let (server, body) = parse_test_company_sign_in(&json!({
            "domains": ["a.example"], "clientSecret": "s", "clientId": "c", "issuer": "https://i.example", "serverId": "local",
        }))
        .unwrap();
        assert_eq!(server, "local");
        assert_eq!(body.to_string(), r#"{"issuer":"https://i.example","clientId":"c","clientSecret":"s","domains":["a.example"]}"#);
        assert_eq!(parse_test_company_sign_in(&json!([])).unwrap_err().text(), "Company sign-in details are required.");
        assert_eq!(parse_test_company_sign_in(&json!({ "domains": [] })).unwrap_err().text(), "clientSecret must be a string.");
        assert_eq!(
            parse_test_company_sign_in(&json!({ "clientSecret": "", "domains": vec!["a"; 21] })).unwrap_err().text(),
            "domains must be a list of at most 20 domains."
        );
        assert_eq!(parse_test_company_sign_in(&json!({ "clientSecret": "", "domains": [] })).unwrap_err().text(), "serverId is required.");
        assert_eq!(parse_set_company_sign_in_enabled(&json!({ "serverId": "s" })).unwrap_err().text(), "enabled must be a boolean.");
        assert_eq!(parse_set_company_sign_in_enabled(&json!({ "serverId": "s", "enabled": true })).unwrap(), ("s".to_owned(), true));
    }
}
