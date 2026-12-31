//! Wire codec of the server audit log route (`server-audit-v1.ts` on top of `admin-wire.ts`).
//! A decoder rebuilds the value from its known fields (extra keys are dropped), like the TypeScript one.

use serde_json::{Map, Value};

use crate::error::ProtocolError;
use crate::js::{as_number, is_safe_integer, utf16_len};

type Result<T> = std::result::Result<T, ProtocolError>;

fn fail(message: &str) -> ProtocolError {
    ProtocolError::new(message)
}

#[derive(Clone)]
enum Dec {
    /// A text up to this many UTF-16 units (may be empty).
    Text(usize),
    /// A text of 1 to 128 units.
    Id,
    Bool,
    Count,
    OneOf(&'static [&'static str]),
    /// The `kind` of a known change: one fixed text.
    Kind(&'static str),
    Nullable(Box<Dec>),
    /// `{ id, name }`.
    Name,
}

const MEMBER_ROLE: &[&str] = &["admin", "member"];
const LEVEL: &[&str] = &["none", "view", "chat", "manage"];
const SHARE_LEVEL: &[&str] = &["view", "chat", "manage"];
const SHARE_CHATS: &[&str] = &["all", "picked"];

fn run(dec: &Dec, value: Option<&Value>) -> Result<Value> {
    match dec {
        Dec::Text(max) => match value.and_then(Value::as_str) {
            Some(text) if utf16_len(text) <= *max => Ok(text.into()),
            _ => Err(fail("Invalid admin text.")),
        },
        Dec::Id => match value.and_then(Value::as_str) {
            Some(text) if utf16_len(text) >= 1 && utf16_len(text) <= 128 => Ok(text.into()),
            _ => Err(fail("Invalid admin identifier.")),
        },
        Dec::Bool => match value {
            Some(Value::Bool(flag)) => Ok((*flag).into()),
            _ => Err(fail("Invalid admin flag.")),
        },
        Dec::Count => match value.and_then(as_number) {
            Some(count) if is_safe_integer(count) && count >= 0.0 => Ok((count as u64).into()),
            _ => Err(fail("Invalid admin count.")),
        },
        Dec::OneOf(choices) => match value.and_then(Value::as_str) {
            Some(text) if choices.contains(&text) => Ok(text.into()),
            _ => Err(fail("Invalid admin value.")),
        },
        Dec::Kind(expected) => match value.and_then(Value::as_str) {
            Some(text) if text == *expected => Ok(text.into()),
            _ => Err(fail("Invalid admin value.")),
        },
        Dec::Nullable(inner) => match value {
            Some(Value::Null) => Ok(Value::Null),
            other => run(inner, other),
        },
        Dec::Name => fields(value, &[("id", Dec::Id), ("name", Dec::Text(200))], &[]),
    }
}

/// `fields(required, optional)`: the value must be an object; required keys are decoded, optional ones only when present.
fn fields(value: Option<&Value>, required: &[(&str, Dec)], optional: &[(&str, Dec)]) -> Result<Value> {
    let Some(map) = value.and_then(Value::as_object) else { return Err(fail("Invalid admin record.")) };
    let mut out = Map::new();
    for (key, dec) in required {
        out.insert((*key).to_string(), run(dec, map.get(*key))?);
    }
    for (key, dec) in optional {
        if let Some(item) = map.get(*key) {
            out.insert((*key).to_string(), run(dec, Some(item))?);
        }
    }
    Ok(Value::Object(out))
}

fn kind(value: &'static str) -> Dec {
    Dec::Kind(value)
}

fn change(value: Option<&Value>) -> Result<Value> {
    let variant_error = || fail("Invalid admin variant.");
    let map = value.and_then(Value::as_object).ok_or_else(variant_error)?;
    let kind_text = map.get("kind").and_then(Value::as_str).filter(|k| utf16_len(k) >= 1 && utf16_len(k) <= 64).ok_or_else(variant_error)?;
    let name = || Dec::Name;
    let spec: Option<Vec<(&str, Dec)>> = match kind_text {
        "member-joined" => Some(vec![("kind", kind("member-joined")), ("member", name()), ("role", Dec::OneOf(MEMBER_ROLE))]),
        "member-removed" => Some(vec![("kind", kind("member-removed")), ("member", name())]),
        "member-role" => Some(vec![
            ("kind", kind("member-role")),
            ("member", name()),
            ("from", Dec::OneOf(MEMBER_ROLE)),
            ("to", Dec::OneOf(MEMBER_ROLE)),
        ]),
        "role-created" => Some(vec![("kind", kind("role-created")), ("role", name())]),
        "role-renamed" => Some(vec![
            ("kind", kind("role-renamed")),
            ("roleId", Dec::Id),
            ("from", Dec::Text(200)),
            ("to", Dec::Text(200)),
        ]),
        "role-deleted" => Some(vec![("kind", kind("role-deleted")), ("role", name())]),
        "role-member" => Some(vec![("kind", kind("role-member")), ("role", name()), ("member", name()), ("added", Dec::Bool)]),
        "agent-level" => Some(vec![
            ("kind", kind("agent-level")),
            ("role", Dec::Nullable(Box::new(name()))),
            ("agent", name()),
            ("from", Dec::OneOf(LEVEL)),
            ("to", Dec::OneOf(LEVEL)),
        ]),
        "project-shared" => Some(vec![
            ("kind", kind("project-shared")),
            ("project", name()),
            ("member", Dec::Nullable(Box::new(name()))),
            ("level", Dec::OneOf(SHARE_LEVEL)),
            ("chats", Dec::OneOf(SHARE_CHATS)),
        ]),
        "project-share-level" => Some(vec![
            ("kind", kind("project-share-level")),
            ("project", name()),
            ("member", Dec::Nullable(Box::new(name()))),
            ("from", Dec::OneOf(SHARE_LEVEL)),
            ("to", Dec::OneOf(SHARE_LEVEL)),
        ]),
        "project-share-chats" => Some(vec![
            ("kind", kind("project-share-chats")),
            ("project", name()),
            ("member", Dec::Nullable(Box::new(name()))),
            ("chats", Dec::OneOf(SHARE_CHATS)),
            ("added", Dec::Count),
            ("removed", Dec::Count),
        ]),
        "project-unshared" => Some(vec![
            ("kind", kind("project-unshared")),
            ("project", name()),
            ("member", Dec::Nullable(Box::new(name()))),
        ]),
        "project-left" => Some(vec![("kind", kind("project-left")), ("project", name()), ("member", name())]),
        "project-trust" => Some(vec![("kind", kind("project-trust")), ("project", name())]),
        "chat-person-added" => Some(vec![("kind", kind("chat-person-added")), ("channel", name()), ("member", name())]),
        "chat-person-removed" => Some(vec![("kind", kind("chat-person-removed")), ("channel", name()), ("member", name())]),
        "terminal-opened" => Some(vec![("kind", kind("terminal-opened")), ("member", name())]),
        "terminal-closed" => Some(vec![("kind", kind("terminal-closed")), ("member", name())]),
        "dev-server-started" => Some(vec![("kind", kind("dev-server-started")), ("member", name())]),
        "dev-server-restarted" => Some(vec![("kind", kind("dev-server-restarted")), ("member", name())]),
        "project-scripts-saved" => Some(vec![("kind", kind("project-scripts-saved")), ("member", name())]),
        _ => None,
    };
    match spec {
        Some(spec) => fields(value, &spec, &[]),
        None => Ok(Value::Object(Map::from_iter([("kind".to_string(), kind_text.into())]))),
    }
}

fn entry(value: &Value) -> Result<Value> {
    let Some(map) = value.as_object() else { return Err(fail("Invalid admin record.")) };
    let mut out = Map::new();
    out.insert("id".into(), run(&Dec::Id, map.get("id"))?);
    out.insert("at".into(), run(&Dec::Text(40), map.get("at"))?);
    out.insert("actor".into(), run(&Dec::Nullable(Box::new(Dec::Name)), map.get("actor"))?);
    out.insert("change".into(), change(map.get("change"))?);
    Ok(Value::Object(out))
}

/// The request of `POST /v1/admin/host/audit`: an object with no fields (the body is dropped).
pub fn decode_audit_request(value: &Value) -> Result<Value> {
    fields(Some(value), &[], &[])
}

/// The response: `{ error, code? }` for a status of 400 and above, else `{ entries }` with at most 500 entries.
pub fn decode_audit_response(status: u16, value: &Value) -> Result<Value> {
    if status >= 400 {
        return fields(Some(value), &[("error", Dec::Text(100_000))], &[("code", Dec::Text(128))]);
    }
    let Some(map) = value.as_object() else { return Err(fail("Invalid admin record.")) };
    let items = map.get("entries").and_then(Value::as_array).filter(|items| items.len() <= 500).ok_or_else(|| fail("Invalid admin list."))?;
    let entries = items.iter().map(entry).collect::<Result<Vec<_>>>()?;
    Ok(Value::Object(Map::from_iter([("entries".to_string(), Value::Array(entries))])))
}
