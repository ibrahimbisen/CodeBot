//! The tickets of remote sessions (`verifyRemoteSessionTicket`): an ES256 JWT of the account service, checked as jose's
//! `jwtVerify(ticket, createLocalJWKSet(jwks), { audience: "codebot-remote", algorithms: ["ES256"] })`, with jose's
//! error texts.
use base64::Engine;
use base64::engine::{GeneralPurpose, GeneralPurposeConfig};
use ring::signature::{ECDSA_P256_SHA256_FIXED, UnparsedPublicKey};
use serde_json::{Map, Value, json};

use crate::errors::AuthError;
use crate::records::{zod_error, zod_invalid_type};

/// `REMOTE_TICKET_AUDIENCE`.
pub const REMOTE_TICKET_AUDIENCE: &str = "codebot-remote";
/// jose's `JWKSNoMatchingKey` code: the key set is read again once.
pub const NO_MATCHING_KEY: &str = "ERR_JWKS_NO_MATCHING_KEY";
/// jose's `JWTExpired` code: the key set is read again once, because its answer has the time of the service.
pub const EXPIRED: &str = "ERR_JWT_EXPIRED";

/// A jose error: its `code` and message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JoseError {
    pub code: &'static str,
    pub message: String,
}

impl JoseError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }

    fn jws(message: impl Into<String>) -> Self {
        Self::new("ERR_JWS_INVALID", message)
    }

    fn claim(message: impl Into<String>) -> Self {
        Self::new("ERR_JWT_CLAIM_VALIDATION_FAILED", message)
    }
}

impl From<JoseError> for AuthError {
    fn from(error: JoseError) -> Self {
        AuthError::Message(error.message)
    }
}

/// `remoteTicketJwksSchema` (zod 4): `{ keys: [{ kty: string, ... }, ...] }` with at least one key.
pub fn decode_jwks(value: &Value) -> Result<Value, AuthError> {
    let Some(root) = value.as_object() else {
        return Err(zod_error(&[zod_invalid_type("object", Some(value), &[])]));
    };
    let keys = match root.get("keys") {
        Some(Value::Array(keys)) => keys,
        other => return Err(zod_error(&[zod_invalid_type("array", other, &[json!("keys")])])),
    };
    let mut issues = Vec::new();
    for (index, key) in keys.iter().enumerate() {
        match key.as_object() {
            None => issues.push(zod_invalid_type("object", Some(key), &[json!("keys"), json!(index)])),
            Some(object) if !object.get("kty").is_some_and(Value::is_string) => {
                issues.push(zod_invalid_type("string", object.get("kty"), &[json!("keys"), json!(index), json!("kty")]));
            }
            Some(_) => {}
        }
    }
    if issues.is_empty() && keys.is_empty() {
        issues.push(json!({
            "origin": "array",
            "code": "too_small",
            "minimum": 1,
            "inclusive": true,
            "path": ["keys"],
            "message": "Too small: expected array to have >=1 items",
        }));
    }
    if issues.is_empty() { Ok(json!({ "keys": keys })) } else { Err(zod_error(&issues)) }
}

/// jose's base64url `decode` (the `atob` path of Node 24): the URL alphabet, padding optional, ASCII white space
/// ignored.
fn base64url(text: &str) -> Option<Vec<u8>> {
    if text.contains(['+', '/']) {
        return None;
    }
    let mut standard: String =
        text.chars().filter(|c| !matches!(c, ' ' | '\t' | '\n' | '\x0c' | '\r')).map(|c| match c {
            '-' => '+',
            '_' => '/',
            other => other,
        }).collect();
    let unpadded = standard.trim_end_matches('=').len();
    if standard.len() - unpadded > 2 || (!standard.len().is_multiple_of(4) && standard.len() != unpadded) {
        return None;
    }
    standard.truncate(unpadded);
    if standard.len() % 4 == 1 {
        return None;
    }
    while !standard.len().is_multiple_of(4) {
        standard.push('=');
    }
    GeneralPurpose::new(&base64::alphabet::STANDARD, GeneralPurposeConfig::new().with_decode_allow_trailing_bits(true)).decode(standard).ok()
}

/// `isUsableJWK(jwk, ES256, alg, kid)`.
fn usable(jwk: &Map<String, Value>, alg: &str, kid: Option<&Value>) -> bool {
    let ext = jwk.get("ext").is_none_or(Value::is_boolean);
    let key_ops = match jwk.get("key_ops") {
        None => true,
        Some(Value::Array(ops)) => {
            let names: Vec<&str> = ops.iter().filter_map(Value::as_str).collect();
            names.len() == ops.len()
                && names.iter().enumerate().all(|(index, name)| names.iter().position(|other| other == name) == Some(index))
                && names.contains(&"verify")
        }
        Some(_) => false,
    };
    let kty = jwk.get("kty").and_then(Value::as_str) == Some("EC");
    let kid = match kid {
        None => true,
        Some(Value::String(kid)) => jwk.get("kid").and_then(Value::as_str) == Some(kid),
        Some(_) => false,
    };
    let algorithm = match jwk.get("alg") {
        None => true,
        Some(value) => value.as_str() == Some(alg),
    };
    let usage = match jwk.get("use") {
        None => true,
        Some(value) => value.as_str() == Some("sig"),
    };
    let curve = jwk.get("crv").and_then(Value::as_str) == Some("P-256");
    ext && key_ops && kty && kid && algorithm && usage && curve
}

/// The uncompressed P-256 point of an EC JWK, or the error of its import.
fn public_point(jwk: &Map<String, Value>) -> Result<Vec<u8>, JoseError> {
    if jwk.contains_key("d") {
        return Err(JoseError::new("ERR_JWKS_INVALID", "JSON Web Key Set members must be public keys"));
    }
    let coordinate = |name: &str| jwk.get(name).and_then(Value::as_str).and_then(base64url).filter(|bytes| bytes.len() == 32);
    match (coordinate("x"), coordinate("y")) {
        (Some(x), Some(y)) => Ok([vec![0x04], x, y].concat()),
        _ => Err(JoseError::new("ERR_JOSE_GENERIC", "Invalid key data")),
    }
}

/// `jwtVerify(ticket, createLocalJWKSet(jwks), { audience, algorithms: ["ES256"] })` at `now` (seconds): the claims.
pub fn verify(ticket: &str, jwks: &Value, now_seconds: i64) -> Result<Map<String, Value>, JoseError> {
    let parts: Vec<&str> = ticket.split('.').collect();
    let [encoded_header, encoded_payload, encoded_signature] = parts.as_slice() else {
        return Err(JoseError::jws("Invalid Compact JWS"));
    };
    let header_invalid = || JoseError::jws("JWS Protected Header is invalid");
    let header_bytes = base64url(encoded_header).ok_or_else(header_invalid)?;
    let header_text = String::from_utf8(header_bytes).map_err(|_| header_invalid())?;
    let header: Value = serde_json::from_str(&header_text).map_err(|_| header_invalid())?;
    let Some(header) = header.as_object() else { return Err(header_invalid()) };
    let mut b64 = true;
    if let Some(crit) = header.get("crit") {
        let names = crit.as_array().filter(|names| !names.is_empty() && names.iter().all(|name| name.as_str().is_some_and(|name| !name.is_empty())));
        let Some(names) = names else {
            return Err(JoseError::jws("\"crit\" (Critical) Header Parameter MUST be an array of non-empty strings when present"));
        };
        for name in names.iter().filter_map(Value::as_str) {
            if name != "b64" {
                return Err(JoseError::new("ERR_JOSE_NOT_SUPPORTED", format!("Extension Header Parameter \"{name}\" is not recognized")));
            }
            match header.get("b64") {
                None | Some(Value::Null) => return Err(JoseError::jws("Extension Header Parameter \"b64\" is missing")),
                Some(Value::Bool(value)) => b64 = *value,
                Some(_) => return Err(JoseError::jws("The \"b64\" (base64url-encode payload) Header Parameter must be a boolean")),
            }
        }
    }
    let alg = match header.get("alg") {
        Some(Value::String(alg)) if !alg.is_empty() => alg.as_str(),
        _ => return Err(JoseError::jws("JWS \"alg\" (Algorithm) Header Parameter missing or invalid")),
    };
    if alg != "ES256" {
        return Err(JoseError::new("ERR_JOSE_ALG_NOT_ALLOWED", "\"alg\" (Algorithm) Header Parameter value not allowed"));
    }
    let keys: Vec<&Map<String, Value>> = jwks.get("keys").and_then(Value::as_array).map(|keys| keys.iter().filter_map(Value::as_object).collect()).unwrap_or_default();
    let candidates: Vec<&Map<String, Value>> = keys.into_iter().filter(|jwk| usable(jwk, alg, header.get("kid"))).collect();
    let jwk = match candidates.as_slice() {
        [] => return Err(JoseError::new(NO_MATCHING_KEY, "no applicable key found in the JSON Web Key Set")),
        [jwk] => *jwk,
        _ => return Err(JoseError::new("ERR_JWKS_MULTIPLE_MATCHING_KEYS", "multiple matching keys found in the JSON Web Key Set")),
    };
    let point = public_point(jwk)?;
    if !encoded_payload.is_ascii() {
        return Err(JoseError::jws("The payload is not a valid base64url string"));
    }
    let signature = base64url(encoded_signature).ok_or_else(|| JoseError::jws("Failed to base64url decode the signature"))?;
    let signing_input = format!("{encoded_header}.{encoded_payload}");
    UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, &point)
        .verify(signing_input.as_bytes(), &signature)
        .map_err(|_| JoseError::new("ERR_JWS_SIGNATURE_VERIFICATION_FAILED", "signature verification failed"))?;
    let payload = base64url(encoded_payload).ok_or_else(|| JoseError::jws("Failed to base64url decode the payload"))?;
    if !b64 {
        return Err(JoseError::new("ERR_JWT_INVALID", "JWTs MUST NOT use unencoded payload"));
    }
    let not_object = || JoseError::new("ERR_JWT_INVALID", "JWT Claims Set must be a top-level JSON object");
    let text = String::from_utf8(payload).map_err(|_| not_object())?;
    let claims: Value = serde_json::from_str(&text).map_err(|_| not_object())?;
    let Value::Object(claims) = claims else { return Err(not_object()) };
    let Some(audience) = claims.get("aud") else { return Err(JoseError::claim("missing required \"aud\" claim")) };
    let audience_ok = match audience {
        Value::String(audience) => audience == REMOTE_TICKET_AUDIENCE,
        Value::Array(list) => list.iter().any(|entry| entry.as_str() == Some(REMOTE_TICKET_AUDIENCE)),
        _ => false,
    };
    if !audience_ok {
        return Err(JoseError::claim("unexpected \"aud\" claim value"));
    }
    let numeric = |name: &str| -> Result<Option<f64>, JoseError> {
        match claims.get(name) {
            None => Ok(None),
            Some(Value::Number(number)) => Ok(number.as_f64()),
            Some(_) => Err(JoseError::claim(format!("\"{name}\" claim must be a number"))),
        }
    };
    numeric("iat")?;
    let now = now_seconds as f64;
    if numeric("nbf")?.is_some_and(|nbf| nbf > now) {
        return Err(JoseError::claim("\"nbf\" claim timestamp check failed"));
    }
    if numeric("exp")?.is_some_and(|exp| exp <= now) {
        return Err(JoseError::new(EXPIRED, "\"exp\" claim timestamp check failed"));
    }
    Ok(claims)
}

/// The claims of a verified ticket that a remote session needs, or "The remote session ticket has invalid claims.".
pub fn session_claims(claims: &Map<String, Value>) -> Result<Value, AuthError> {
    let text = |name: &str| claims.get(name).filter(|value| value.is_string()).cloned();
    let integer = |name: &str| claims.get(name).filter(|value| value.as_f64().is_some_and(|n| n.fract() == 0.0)).cloned();
    let role = claims.get("role").and_then(Value::as_str).filter(|role| matches!(*role, "owner" | "admin" | "member"));
    let fields = (
        text("sessionId"),
        text("hostId"),
        text("userId"),
        text("membershipId"),
        role,
        integer("authEpoch"),
        integer("sessionExpiresAt"),
        text("clientPublicKey"),
    );
    let (Some(session_id), Some(host_id), Some(user_id), Some(membership_id), Some(role), Some(auth_epoch), Some(expires_at), Some(key)) =
        fields
    else {
        return Err(AuthError::message("The remote session ticket has invalid claims."));
    };
    Ok(json!({
        "sessionId": session_id,
        "hostId": host_id,
        "userId": user_id,
        "membershipId": membership_id,
        "role": role,
        "authEpoch": auth_epoch,
        "sessionExpiresAt": expires_at,
        "clientPublicKey": key,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use ring::rand::SystemRandom;
    use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};

    struct Signer {
        pair: EcdsaKeyPair,
        jwk: Value,
    }

    fn signer(kid: &str) -> Signer {
        let random = SystemRandom::new();
        let document = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &random).unwrap();
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, document.as_ref(), &random).unwrap();
        let point = pair.public_key().as_ref().to_vec();
        let jwk = json!({ "kty": "EC", "crv": "P-256", "kid": kid, "use": "sig", "alg": "ES256", "x": URL_SAFE_NO_PAD.encode(&point[1..33]), "y": URL_SAFE_NO_PAD.encode(&point[33..]) });
        Signer { pair, jwk }
    }

    fn sign(signer: &Signer, header: &Value, claims: &Value) -> String {
        let input = format!("{}.{}", URL_SAFE_NO_PAD.encode(header.to_string()), URL_SAFE_NO_PAD.encode(claims.to_string()));
        let signature = signer.pair.sign(&SystemRandom::new(), input.as_bytes()).unwrap();
        format!("{input}.{}", URL_SAFE_NO_PAD.encode(signature.as_ref()))
    }

    fn claims() -> Value {
        json!({
            "aud": "codebot-remote", "exp": 2_000, "sessionId": "s", "hostId": "h", "userId": "u", "membershipId": "m",
            "role": "member", "authEpoch": 3, "sessionExpiresAt": 5_000, "clientPublicKey": "k",
        })
    }

    #[test]
    fn a_ticket_of_the_service_is_verified() {
        let key = signer("one");
        let jwks = json!({ "keys": [key.jwk.clone(), signer("two").jwk] });
        let ticket = sign(&key, &json!({ "alg": "ES256", "kid": "one" }), &claims());
        let verified = verify(&ticket, &jwks, 1_000).unwrap();
        assert_eq!(
            session_claims(&verified).unwrap(),
            json!({ "sessionId": "s", "hostId": "h", "userId": "u", "membershipId": "m", "role": "member", "authEpoch": 3, "sessionExpiresAt": 5_000, "clientPublicKey": "k" })
        );
        let error = |ticket: &str, now: i64| verify(ticket, &jwks, now).unwrap_err().message;
        assert_eq!(error(&ticket, 2_000), "\"exp\" claim timestamp check failed");
        assert_eq!(error("a.b", 0), "Invalid Compact JWS");
        let other = sign(&key, &json!({ "alg": "ES256", "kid": "three" }), &claims());
        assert_eq!(verify(&other, &jwks, 0).unwrap_err().code, NO_MATCHING_KEY);
        let both = sign(&key, &json!({ "alg": "ES256" }), &claims());
        assert_eq!(error(&both, 0), "multiple matching keys found in the JSON Web Key Set");
        let hs = sign(&key, &json!({ "alg": "HS256", "kid": "one" }), &claims());
        assert_eq!(error(&hs, 0), "\"alg\" (Algorithm) Header Parameter value not allowed");
        let mut forged = claims();
        forged["role"] = json!("owner");
        let parts: Vec<&str> = ticket.split('.').collect();
        let tampered = format!("{}.{}.{}", parts[0], URL_SAFE_NO_PAD.encode(forged.to_string()), parts[2]);
        assert_eq!(error(&tampered, 0), "signature verification failed");
        let mut wrong = claims();
        wrong["aud"] = json!(["other"]);
        assert_eq!(error(&sign(&key, &json!({ "alg": "ES256", "kid": "one" }), &wrong), 0), "unexpected \"aud\" claim value");
        let mut role = claims();
        role["role"] = json!("guest");
        let bad = verify(&sign(&key, &json!({ "alg": "ES256", "kid": "one" }), &role), &jwks, 0).unwrap();
        assert_eq!(session_claims(&bad).unwrap_err().text(), "The remote session ticket has invalid claims.");
    }

    #[test]
    fn the_key_set_follows_the_schema() {
        assert!(decode_jwks(&json!({ "keys": [{ "kty": "EC", "x": "a" }], "other": 1 })).is_ok());
        let AuthError::Zod(text) = decode_jwks(&json!({ "keys": [] })).unwrap_err() else { panic!() };
        assert!(text.contains("\"code\": \"too_small\"") && text.contains("Too small: expected array to have >=1 items"), "{text}");
        let AuthError::Zod(text) = decode_jwks(&json!({ "keys": [{ "kty": 1 }] })).unwrap_err() else { panic!() };
        assert!(text.contains("Invalid input: expected string, received number"), "{text}");
    }

    #[test]
    fn base64url_is_read_like_atob() {
        assert_eq!(base64url("aGk").unwrap(), b"hi");
        assert_eq!(base64url("aGk=").unwrap(), b"hi");
        assert!(base64url("a+b/").is_none());
        assert!(base64url("a").is_none());
    }
}
