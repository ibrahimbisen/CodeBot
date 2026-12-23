//! A stored agent (`StoredAgent` of `src/backend/agent-store.ts`) as the JSON object that the TypeScript store keeps,
//! with JavaScript's key order: a set key keeps its place, a new key goes last, a deleted key loses its place. The
//! database keeps `JSON.stringify(agent)`, so the same steps give the same text.
//!
//! The readers of the stored profiles: `readStoredAgent` (the database rows, with field repairs), `isStoredAgent` and
//! `isLegacyStoredAgent` (the legacy `bots.json`), `normalizeStoredAgent`, `migrateLegacyAgent`, and the avatar URL.
use crate::contracts::{self as c, record, string};
use codebot_runtime::js_text::utf16_len;
use serde_json::{Map, Value, json};

/// One stored agent: the JSON object in JavaScript key order.
pub type Agent = Map<String, Value>;

pub const NEW_AGENT_PREVIEW: &str = "No messages yet";
pub const AGENT_PREVIEW_MAX_LENGTH: usize = 180;
pub const DEFAULT_AGENT_MODEL: &str = "gpt-6-luna";
pub const DEFAULT_AGENT_PROVIDER: &str = "codex";
pub const DEFAULT_REASONING_EFFORT: &str = "low";

const LEGACY_AVATAR_VARIANTS: &[&str] = &["blob", "pebble", "squircle", "tablet", "wedge", "hex", "cloud", "teardrop"];
const LEGACY_AVATAR_COLORS: &[&str] =
    &["black", "brown", "red", "orange", "yellow", "green", "cyan", "blue", "violet", "magenta", "gray"];

// ---------- JavaScript object steps ----------

/// `agent.key = value`: an existing key keeps its place.
pub fn set(agent: &mut Agent, key: &str, value: Value) {
    agent.insert(key.to_string(), value);
}

/// `delete agent.key`.
pub fn delete(agent: &mut Agent, key: &str) {
    agent.shift_remove(key);
}

/// `Object.assign(target, source)`: every key of `source` in its order.
pub fn assign(target: &mut Agent, source: &Agent) {
    for (key, value) in source {
        target.insert(key.clone(), value.clone());
    }
}

pub fn text<'a>(agent: &'a Agent, key: &str) -> Option<&'a str> {
    agent.get(key).and_then(Value::as_str)
}

pub fn id(agent: &Agent) -> &str {
    text(agent, "id").unwrap_or_default()
}

/// A JSON value as `JSON.parse` gives it to JavaScript: in an object the array-index keys come first (ascending),
/// and a number with no fraction is an integer (`JSON.stringify` writes `1`, not `1.0`).
pub fn js_value(value: Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(js_object(map)),
        Value::Array(items) => Value::Array(items.into_iter().map(js_value).collect()),
        Value::Number(number) if !number.is_i64() && !number.is_u64() => match number.as_f64() {
            Some(float) if float.is_finite() && float.trunc() == float && float.abs() < 9.007_199_254_740_992e15 => {
                Value::from(float as i64)
            }
            _ => Value::Number(number),
        },
        other => other,
    }
}

fn js_object(map: Map<String, Value>) -> Map<String, Value> {
    let mut indices: Vec<(u64, String, Value)> = Vec::new();
    let mut rest: Vec<(String, Value)> = Vec::new();
    for (key, value) in map {
        match array_index(&key) {
            Some(index) => indices.push((index, key, js_value(value))),
            None => rest.push((key, js_value(value))),
        }
    }
    indices.sort_by_key(|(index, _, _)| *index);
    indices.into_iter().map(|(_, key, value)| (key, value)).chain(rest).collect()
}

/// An array index key: `0`, or a decimal integer with no leading zero, at most 2^32 - 2.
fn array_index(key: &str) -> Option<u64> {
    if key.is_empty() || key.len() > 10 || !key.bytes().all(|b| b.is_ascii_digit()) || (key.len() > 1 && key.starts_with('0'))
    {
        return None;
    }
    key.parse::<u64>().ok().filter(|index| *index <= 4_294_967_294)
}

// ---------- agent ids ----------

/// `isValidAgentId`: `^[a-z0-9][a-z0-9-]{0,63}$` (such a name is its own `basename`).
pub fn is_valid_agent_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 64
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

/// `titleFromId(id)`: each `-` part with its first character in upper case, joined with spaces.
pub fn title_from_id(id: &str) -> String {
    id.split('-')
        .map(|part| {
            let mut characters = part.chars();
            match characters.next() {
                Some(first) => first.to_uppercase().chain(characters).collect::<String>(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

// ---------- the avatar URL ----------

/// `agentAvatarUrl(agentId, version, mimeType)`: `codebot-avatar://agent/<id>?v=<version>&type=<mime>` (the agent id
/// has only URL-safe characters; `URLSearchParams` writes `/` as `%2F`).
pub fn avatar_url(agent_id: &str, version: &str, mime_type: &str) -> String {
    format!("codebot-avatar://agent/{}?v={}&type={}", encode_component(agent_id), form_encode(version), form_encode(mime_type))
}

fn encode_component(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// The `application/x-www-form-urlencoded` byte rules of `URLSearchParams`.
fn form_encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"*-._".contains(&byte) {
            out.push(byte as char);
        } else if byte == b' ' {
            out.push('+');
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn percent_decode(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let hex = |at: usize| bytes.get(at).and_then(|b| (*b as char).to_digit(16));
        if bytes[index] == b'%'
            && let (Some(high), Some(low)) = (hex(index + 1), hex(index + 2))
        {
            out.push((high * 16 + low) as u8);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    out
}

/// `decodeURIComponent`: None for a malformed escape or bytes that are not UTF-8 (the `URIError`).
fn decode_component(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let valid = bytes.get(index + 1..index + 3).is_some_and(|pair| pair.iter().all(u8::is_ascii_hexdigit));
            if !valid {
                return None;
            }
            index += 3;
        } else {
            index += 1;
        }
    }
    String::from_utf8(percent_decode(text)).ok()
}

/// The first value of `name` in a query (`URLSearchParams.get`).
fn query_value(query: &str, name: &str) -> Option<String> {
    query.split('&').filter(|pair| !pair.is_empty()).find_map(|pair| {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let decode = |part: &str| String::from_utf8_lossy(&percent_decode(&part.replace('+', " "))).into_owned();
        (decode(key) == name).then(|| decode(value))
    })
}

/// `parseAgentAvatarUrl(value, expectedAgentId)`: the version and type of an avatar URL of this agent (the WHATWG URL
/// rules for the `codebot-avatar:` scheme: case of the scheme, user and port of the host, dot segments of the path,
/// form decoding of the query); None for any other value.
pub fn parse_avatar_url(value: &str, expected_agent_id: &str) -> Option<(String, String)> {
    let trimmed: String =
        value.trim_matches(|c: char| c <= ' ').chars().filter(|c| !matches!(c, '\t' | '\n' | '\r')).collect();
    let colon = trimmed.find(':')?;
    if !trimmed[..colon].eq_ignore_ascii_case("codebot-avatar") {
        return None;
    }
    let rest = trimmed[colon + 1..].strip_prefix("//")?;
    let rest = rest.split('#').next().unwrap_or_default();
    let (before_query, query) = rest.split_once('?').unwrap_or((rest, ""));
    let host_end = before_query.find('/').unwrap_or(before_query.len());
    let authority = &before_query[..host_end];
    let path = &before_query[host_end..];
    let host = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
    let host = host.rsplit_once(':').filter(|(_, port)| port.bytes().all(|b| b.is_ascii_digit())).map_or(host, |(h, _)| h);
    if host != "agent" {
        return None;
    }
    let mut segments: Vec<&str> = Vec::new();
    for segment in path.split('/').skip(1) {
        match segment.to_ascii_lowercase().as_str() {
            "." | "%2e" => {}
            ".." | ".%2e" | "%2e." | "%2e%2e" => {
                segments.pop();
            }
            _ => segments.push(segment),
        }
    }
    let first = segments.into_iter().find(|segment| !segment.is_empty()).unwrap_or_default();
    let agent_id = decode_component(first)?;
    let version = query_value(query, "v").unwrap_or_default();
    let mime_type = query_value(query, "type").unwrap_or_default();
    if agent_id != expected_agent_id || !c::is_uuid_v4(&version) || !c::is_avatar_mime_type(&mime_type) {
        return None;
    }
    Some((version, mime_type))
}

// ---------- the readers ----------

/// `isStoredAgentBase`.
fn is_stored_agent_base(value: &Map<String, Value>) -> bool {
    let field = |key: &str| value.get(key);
    string(field("id")).is_some_and(is_valid_agent_id)
        && c::is_string(field("name"))
        && c::is_string(field("title"))
        && c::is_string(field("description"))
        && c::is_boolean(field("notifications"))
        && c::is_agent_model(field("model"))
        && c::is_reasoning_effort(field("reasoningEffort"))
        && (c::is_string(field("threadId")) || field("threadId") == Some(&Value::Null))
        && c::is_string(field("workspacePath"))
        && c::is_string(field("preview"))
        && (c::is_string(field("updatedAt")) || field("updatedAt") == Some(&Value::Null))
}

fn optional(value: Option<&Value>, test: impl FnOnce(Option<&Value>) -> bool) -> bool {
    value.is_none() || test(value)
}

/// `isStoredAgent` (a profile of the legacy `bots.json`, version 2).
pub fn is_stored_agent(value: &Value) -> bool {
    let Some(agent) = value.as_object() else { return false };
    if !is_stored_agent_base(agent) {
        return false;
    }
    let field = |key: &str| agent.get(key);
    optional(field("provider"), c::is_agent_provider)
        && optional(field("sessionSettingOverrides"), c::is_agent_session_setting_overrides)
        && optional(field("sessionSettingResets"), c::is_agent_session_setting_resets)
        && optional(field("access"), c::is_agent_access)
        && optional(field("additionalFolders"), c::is_agent_additional_folders)
        && optional(field("excludedFolders"), c::is_agent_additional_folders)
        && optional(field("computerUse"), c::is_boolean)
        && optional(field("allowAutomation"), c::is_boolean)
        && optional(field("allowNewChat"), c::is_boolean)
        && optional(field("quickAcknowledgement"), c::is_boolean)
        && optional(field("memory"), |memory| memory == Some(&Value::Bool(false)))
        && optional(field("ownBrowserSession"), c::is_boolean)
        && optional(field("browserProfileId"), c::is_browser_profile_id)
        && optional(field("fastMode"), c::is_boolean)
        && optional(field("ultrafast"), c::is_boolean)
        && optional(field("busyMessageMode"), c::is_busy_message_mode)
        && optional(field("taskLimit"), c::is_agent_task_limit)
        && optional(field("providerAccountId"), c::is_provider_account_id)
        && optional(field("backupModels"), c::is_agent_backup_models)
        && optional(field("usageLimitReturn"), c::is_agent_usage_limit_return)
        && optional(field("pendingRuntime"), c::is_agent_pending_runtime)
        && optional(field("pinnedAccountId"), c::is_provider_account_id)
        && optional(field("hiddenAt"), c::is_hidden_at)
        && optional(field("projectId"), c::is_string)
        && c::is_avatar_seed(field("avatarSeed"))
        && (field("avatarHue") == Some(&Value::Null) || c::is_avatar_hue(field("avatarHue")))
        && optional(field("avatarColor"), c::is_avatar_color)
        && optional(field("chatColor"), c::is_avatar_color)
        && is_marketplace_source(field("marketplaceSource"))
}

/// `isLegacyStoredAgent` (version 1 of `bots.json`).
pub fn is_legacy_stored_agent(value: &Value) -> bool {
    let Some(agent) = value.as_object() else { return false };
    is_stored_agent_base(agent)
        && c::one_of(LEGACY_AVATAR_VARIANTS, agent.get("avatarShape"))
        && c::one_of(LEGACY_AVATAR_COLORS, agent.get("avatarColor"))
}

/// The store's own `isMarketplaceSource`: `undefined`, or a listing (or the old agent) id, a version id, a positive
/// integer version and lists of skill and routine ids.
fn is_marketplace_source(value: Option<&Value>) -> bool {
    let Some(value) = value else { return true };
    let Some(source) = value.as_object() else { return false };
    let strings = |key: &str| source.get(key).and_then(Value::as_array).is_some_and(|items| items.iter().all(Value::is_string));
    (c::is_string(source.get("listingId")) || c::is_string(source.get("agentId")))
        && c::is_string(source.get("versionId"))
        && c::is_integer(source.get("version"))
        && c::number(source.get("version")).is_some_and(|version| version > 0.0)
        && strings("skillIds")
        && strings("routineIds")
}

/// `normalizeMarketplaceSource`: `{ listingId, versionId, version, skillIds, routineIds }`.
fn normalize_marketplace_source(value: &Value) -> Result<Value, &'static str> {
    let Some(source) = value.as_object() else { return Err("The stored marketplace source is invalid.") };
    let listing_id = match source.get("listingId") {
        Some(Value::String(id)) => Some(Value::String(id.clone())),
        _ => source.get("agentId").cloned(),
    };
    let (Some(listing_id @ Value::String(_)), Some(version_id @ Value::String(_)), Some(version @ Value::Number(_))) =
        (listing_id, source.get("versionId").cloned(), source.get("version").cloned())
    else {
        return Err("The stored marketplace source has no listing id.");
    };
    let list = |key: &str| match source.get(key) {
        Some(Value::Array(items)) if items.iter().all(Value::is_string) => Ok(Value::Array(items.clone())),
        _ => Err("The stored marketplace source is invalid."),
    };
    let skill_ids = list("skillIds")?;
    let routine_ids = list("routineIds")?;
    Ok(json!({
        "listingId": listing_id,
        "versionId": version_id,
        "version": version,
        "skillIds": skill_ids,
        "routineIds": routine_ids,
    }))
}

/// The result of `readStoredAgent`.
#[derive(Debug, Clone, PartialEq)]
pub enum StoredRead {
    Read { agent: Agent, repaired: Vec<String> },
    /// The profile cannot be used: the field, and the id when it has one.
    Unreadable { field: &'static str, id: Option<String> },
}

/// `value === undefined || test(value) ? value : reset(key, fallback)` of `readStoredAgent`.
fn kept(
    stored: &Map<String, Value>,
    repaired: &mut Vec<String>,
    key: &str,
    test: fn(Option<&Value>) -> bool,
    fallback: Option<Value>,
) -> Option<Value> {
    let value = stored.get(key);
    if value.is_none() || test(value) {
        value.cloned()
    } else {
        repaired.push(key.to_string());
        fallback
    }
}

/// `readStoredAgent(value)`: a database profile, with each unreadable optional field reset (and named in
/// `repaired`). The id, workspace path and thread id cannot be repaired. Unknown fields are left out.
pub fn read_stored_agent(value: &Value, now: &str) -> StoredRead {
    let Some(stored) = value.as_object() else { return StoredRead::Unreadable { field: "profile", id: None } };
    let Some(id) = string(stored.get("id")).filter(|id| is_valid_agent_id(id)) else {
        return StoredRead::Unreadable { field: "id", id: None };
    };
    let unreadable = |field| StoredRead::Unreadable { field, id: Some(id.to_string()) };
    if !c::is_string(stored.get("workspacePath")) {
        return unreadable("workspacePath");
    }
    if stored.get("threadId") != Some(&Value::Null) && !c::is_string(stored.get("threadId")) {
        return unreadable("threadId");
    }
    let mut repaired: Vec<String> = Vec::new();
    let field = |key: &str| stored.get(key);
    let provider = kept(stored, &mut repaired, "provider", c::is_agent_provider, None);
    let model = if c::is_agent_model(field("model")) {
        field("model").cloned()
    } else {
        let fallback = match provider.as_ref().and_then(Value::as_str) {
            None => DEFAULT_AGENT_MODEL.to_string(),
            Some(provider) => repaired_provider_model(provider).to_string(),
        };
        Some(keep_reset(&mut repaired, "model", json!(fallback)))
    };
    let access = kept(stored, &mut repaired, "access", c::is_agent_access, Some(json!(c::DEFAULT_AGENT_ACCESS)));
    let additional_folders = folders(field("additionalFolders"), "additionalFolders", &mut repaired);
    let excluded_folders = folders(field("excludedFolders"), "excludedFolders", &mut repaired);
    let computer_use = kept(stored, &mut repaired, "computerUse", c::is_boolean, Some(json!(true)));
    let allow_automation = kept(stored, &mut repaired, "allowAutomation", c::is_boolean, None);
    let allow_new_chat = kept(stored, &mut repaired, "allowNewChat", c::is_boolean, None);
    let quick_acknowledgement = kept(stored, &mut repaired, "quickAcknowledgement", c::is_boolean, None);
    let memory = kept(stored, &mut repaired, "memory", |memory| memory == Some(&Value::Bool(false)), None);
    let own_browser_session = kept(stored, &mut repaired, "ownBrowserSession", c::is_boolean, None);
    let browser_profile_id = kept(stored, &mut repaired, "browserProfileId", c::is_browser_profile_id, None);
    let fast_mode = kept(stored, &mut repaired, "fastMode", c::is_boolean, None);
    let ultrafast = kept(stored, &mut repaired, "ultrafast", c::is_boolean, None);
    let busy_message_mode = kept(stored, &mut repaired, "busyMessageMode", c::is_busy_message_mode, None);
    let task_limit = kept(stored, &mut repaired, "taskLimit", c::is_agent_task_limit, None);
    let provider_account_id = kept(stored, &mut repaired, "providerAccountId", c::is_provider_account_id, None);
    let backup_models = kept(stored, &mut repaired, "backupModels", c::is_agent_backup_models, None);
    let usage_limit_return = kept(stored, &mut repaired, "usageLimitReturn", c::is_agent_usage_limit_return, None);
    let pending_runtime = kept(stored, &mut repaired, "pendingRuntime", c::is_agent_pending_runtime, None);
    let pinned_account_id = kept(stored, &mut repaired, "pinnedAccountId", c::is_provider_account_id, None);
    let hidden_at = kept(stored, &mut repaired, "hiddenAt", c::is_hidden_at, Some(json!(now)));
    let avatar_hue = if field("avatarHue") == Some(&Value::Null) || c::is_avatar_hue(field("avatarHue")) {
        field("avatarHue").cloned().unwrap_or(Value::Null)
    } else {
        keep_reset(&mut repaired, "avatarHue", Value::Null)
    };
    let avatar_color = kept(stored, &mut repaired, "avatarColor", c::is_avatar_color, None);
    let chat_color = kept(stored, &mut repaired, "chatColor", c::is_avatar_color, None);
    let marketplace_source = match field("marketplaceSource") {
        None => None,
        Some(source) if is_marketplace_source(Some(source)) => normalize_marketplace_source(source).ok(),
        Some(_) => {
            repaired.push("marketplaceSource".into());
            None
        }
    };
    let session_setting_resets = kept(stored, &mut repaired, "sessionSettingResets", c::is_agent_session_setting_resets, None);
    let session_setting_overrides = kept(stored, &mut repaired, "sessionSettingOverrides", c::is_agent_session_setting_overrides, None);

    let mut agent = Agent::new();
    let mut put = |key: &str, value: Value| {
        agent.insert(key.to_string(), value);
    };
    put("id", json!(id));
    let name = match field("name") {
        Some(name @ Value::String(_)) => name.clone(),
        _ => keep_reset(&mut repaired, "name", json!(title_from_id(id))),
    };
    put("name", name);
    let title = match field("title") {
        Some(title @ Value::String(_)) => title.clone(),
        _ => keep_reset(&mut repaired, "title", json!("")),
    };
    put("title", title);
    let description = match field("description") {
        Some(description @ Value::String(_)) => description.clone(),
        _ => keep_reset(&mut repaired, "description", json!("")),
    };
    put("description", description);
    let notifications = match field("notifications") {
        Some(notifications @ Value::Bool(_)) => notifications.clone(),
        _ => keep_reset(&mut repaired, "notifications", json!(true)),
    };
    put("notifications", notifications);
    put("model", model.unwrap_or(Value::Null));
    let effort = if c::is_reasoning_effort(field("reasoningEffort")) {
        field("reasoningEffort").cloned().unwrap_or(Value::Null)
    } else {
        keep_reset(&mut repaired, "reasoningEffort", json!(DEFAULT_REASONING_EFFORT))
    };
    put("reasoningEffort", effort);
    put("threadId", field("threadId").cloned().unwrap_or(Value::Null));
    put("workspacePath", field("workspacePath").cloned().unwrap_or(Value::Null));
    let preview = match field("preview") {
        Some(preview @ Value::String(_)) => preview.clone(),
        _ => keep_reset(&mut repaired, "preview", json!(NEW_AGENT_PREVIEW)),
    };
    put("preview", preview);
    let updated_at = match field("updatedAt") {
        Some(updated @ (Value::String(_) | Value::Null)) => updated.clone(),
        _ => keep_reset(&mut repaired, "updatedAt", Value::Null),
    };
    put("updatedAt", updated_at);
    let seed = if c::is_avatar_seed(field("avatarSeed")) {
        field("avatarSeed").cloned().unwrap_or(Value::Null)
    } else {
        keep_reset(&mut repaired, "avatarSeed", json!(id))
    };
    put("avatarSeed", seed);
    put("avatarHue", avatar_hue);
    let optional_fields: [(&str, Option<Value>); 2] = [("avatarColor", avatar_color), ("chatColor", chat_color)];
    for (key, value) in optional_fields {
        if let Some(value) = value {
            put(key, value);
        }
    }
    put("avatarUrl", match field("avatarUrl") {
        Some(url @ Value::String(_)) => url.clone(),
        _ => Value::Null,
    });
    let fast = fast_mode.clone();
    let ultrafast = match (&ultrafast, &fast) {
        (Some(Value::Bool(true)), Some(Value::Bool(true))) => ultrafast,
        _ => None,
    };
    let project_id = match field("projectId") {
        Some(Value::String(project)) if !project.is_empty() => Some(json!(project)),
        _ => None,
    };
    let rest: Vec<(&str, Option<Value>)> = vec![
        ("provider", provider),
        ("access", access),
        ("additionalFolders", additional_folders),
        ("excludedFolders", excluded_folders),
        ("computerUse", computer_use),
        ("allowAutomation", allow_automation),
        ("allowNewChat", allow_new_chat),
        ("quickAcknowledgement", quick_acknowledgement),
        ("memory", memory),
        ("ownBrowserSession", own_browser_session),
        ("browserProfileId", browser_profile_id),
        ("fastMode", fast_mode),
        ("ultrafast", ultrafast),
        ("busyMessageMode", busy_message_mode),
        ("taskLimit", task_limit),
        ("providerAccountId", provider_account_id),
        ("backupModels", backup_models),
        ("usageLimitReturn", usage_limit_return),
        ("pendingRuntime", pending_runtime),
        ("pinnedAccountId", pinned_account_id),
        ("hiddenAt", hidden_at),
        ("projectId", project_id),
        ("sessionSettingOverrides", session_setting_overrides),
        ("sessionSettingResets", session_setting_resets),
        ("marketplaceSource", marketplace_source),
    ];
    for (key, value) in rest {
        if let Some(value) = value {
            put(key, value);
        }
    }
    StoredRead::Read { agent, repaired }
}

fn keep_reset(repaired: &mut Vec<String>, field: &str, fallback: Value) -> Value {
    repaired.push(field.to_string());
    fallback
}

/// The folder lists: kept when readable, else `readableFolders` (the non-empty paths of at most 4096 units, at most
/// 32). An empty list is left out.
fn folders(value: Option<&Value>, key: &str, repaired: &mut Vec<String>) -> Option<Value> {
    let folders = match value {
        None => return None,
        Some(value) if c::is_agent_additional_folders(Some(value)) => value.clone(),
        Some(value) => {
            repaired.push(key.to_string());
            let readable: Vec<Value> = value
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter(|path| path.as_str().is_some_and(|path| !path.is_empty() && utf16_len(path) <= c::PATH_LIMIT))
                        .take(c::AGENT_FOLDER_LIMIT)
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            Value::Array(readable)
        }
    };
    folders.as_array().is_some_and(|items| !items.is_empty()).then_some(folders)
}

/// `repairedProviderModel(provider)`: the provider's new-agent model, else its default model.
fn repaired_provider_model(provider: &str) -> &'static str {
    c::provider_models(provider).map_or("", |descriptor| descriptor.new_agent_model.unwrap_or(descriptor.default_model))
}

/// `normalizeStoredAgent(agent)`: the provider (from the model for an old profile), the access, Computer Use and a
/// usable avatar URL; the marketplace source in its own form.
pub fn normalize_stored_agent(mut agent: Agent) -> Agent {
    let provider = match agent.get("provider") {
        Some(provider) if !provider.is_null() => provider.clone(),
        _ => json!(c::provider_for_legacy_model(text(&agent, "model").unwrap_or_default())),
    };
    set(&mut agent, "provider", provider);
    let access = match agent.get("access") {
        Some(access) if !access.is_null() => access.clone(),
        _ => json!(c::DEFAULT_AGENT_ACCESS),
    };
    set(&mut agent, "access", access);
    let computer_use = match agent.get("computerUse") {
        Some(flag) if !flag.is_null() => flag.clone(),
        _ => json!(true),
    };
    set(&mut agent, "computerUse", computer_use);
    let avatar_url = match text(&agent, "avatarUrl") {
        Some(url) if parse_avatar_url(url, id(&agent)).is_some() => json!(url),
        _ => Value::Null,
    };
    set(&mut agent, "avatarUrl", avatar_url);
    if let Some(source) = agent.get("marketplaceSource").cloned()
        && let Ok(normalized) = normalize_marketplace_source(&source)
    {
        set(&mut agent, "marketplaceSource", normalized);
    }
    agent
}

/// `migrateLegacyAgent(agent)`: a version 1 profile of `bots.json`.
pub fn migrate_legacy_agent(agent: &Map<String, Value>) -> Agent {
    let field = |key: &str| agent.get(key).cloned().unwrap_or(Value::Null);
    let model = string(agent.get("model")).unwrap_or_default();
    let mut migrated = Agent::new();
    for (key, value) in [
        ("id", field("id")),
        ("name", field("name")),
        ("title", field("title")),
        ("description", field("description")),
        ("notifications", field("notifications")),
        ("provider", json!(c::provider_for_legacy_model(model))),
        ("model", field("model")),
        ("reasoningEffort", field("reasoningEffort")),
        ("access", json!(c::DEFAULT_AGENT_ACCESS)),
        ("computerUse", json!(true)),
        ("threadId", field("threadId")),
        ("workspacePath", field("workspacePath")),
        ("preview", field("preview")),
        ("updatedAt", field("updatedAt")),
        ("avatarSeed", field("id")),
        ("avatarHue", Value::Null),
        ("avatarUrl", Value::Null),
    ] {
        migrated.insert(key.to_string(), value);
    }
    migrated
}

/// `applyAvatarColor(agent, hue, color, hueChanged)`: a color sets the nearest hue; else the hue, and the color is
/// dropped when it is cleared (`null`) or the hue changed.
pub fn apply_avatar_color(agent: &mut Agent, hue: &Value, color: Option<&Value>, hue_changed: bool) {
    if let Some(Value::String(color)) = color
        && !color.is_empty()
    {
        set(agent, "avatarColor", json!(color));
        set(agent, "avatarHue", c::nearest_avatar_hue(color).map_or(Value::Null, |hue| json!(hue)));
        return;
    }
    set(agent, "avatarHue", hue.clone());
    if color == Some(&Value::Null) || hue_changed {
        delete(agent, "avatarColor");
    }
}

/// `duplicationProfileSignature(agent)`: the profile without `preview`, `updatedAt` and `threadId`.
pub fn duplication_profile_signature(agent: &Agent) -> String {
    let mut copied = agent.clone();
    for key in ["preview", "updatedAt", "threadId"] {
        copied.shift_remove(key);
    }
    Value::Object(copied).to_string()
}

/// `record(value)` for a stored value that must be an object.
pub fn as_agent(value: &Value) -> Option<&Agent> {
    record(Some(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn javascript_order_and_numbers() {
        let parsed: Value = serde_json::from_str(r#"{"b":1.0,"10":2,"a":{"2":true,"x":-0.0},"1":3}"#).unwrap();
        assert_eq!(js_value(parsed).to_string(), r#"{"1":3,"10":2,"b":1,"a":{"2":true,"x":0}}"#);
        let mut agent = Agent::new();
        set(&mut agent, "a", json!(1));
        set(&mut agent, "b", json!(2));
        set(&mut agent, "a", json!(3));
        delete(&mut agent, "a");
        set(&mut agent, "a", json!(4));
        assert_eq!(Value::Object(agent).to_string(), r#"{"b":2,"a":4}"#);
    }

    #[test]
    fn avatar_urls() {
        let version = "0f8fad5b-d9cb-469f-a165-70867728950e";
        let url = avatar_url("agent-1", version, "image/png");
        assert_eq!(url, format!("codebot-avatar://agent/agent-1?v={version}&type=image%2Fpng"));
        assert_eq!(parse_avatar_url(&url, "agent-1"), Some((version.into(), "image/png".into())));
        assert_eq!(parse_avatar_url(&url, "agent-2"), None);
        let odd = format!("CODEBOT-AVATAR://u@agent:9/./agent-1/x?type=image/webp&v={version}#f");
        assert_eq!(parse_avatar_url(&odd, "agent-1"), Some((version.into(), "image/webp".into())));
        assert_eq!(parse_avatar_url("codebot-avatar://agent/%E0?v=x", "agent-1"), None);
        assert_eq!(parse_avatar_url("https://agent/agent-1", "agent-1"), None);
    }

    #[test]
    fn titles_and_ids() {
        assert_eq!(title_from_id("release-helper"), "Release Helper");
        assert_eq!(title_from_id("a--b"), "A  B");
        assert!(is_valid_agent_id("agent-1"));
        assert!(!is_valid_agent_id("-agent"));
        assert!(!is_valid_agent_id(&"a".repeat(65)));
    }

    #[test]
    fn repairs_keep_the_typescript_order() {
        let value = json!({
            "id": "a1", "workspacePath": "/w", "threadId": null, "model": "!", "provider": "claude",
            "notifications": "yes", "hiddenAt": "never", "extra": 1, "ultrafast": true, "fastMode": false,
            "additionalFolders": ["", "/x"], "avatarSeed": "a1", "avatarHue": 30, "projectId": ""
        });
        let StoredRead::Read { agent, repaired } = read_stored_agent(&value, "2026-01-01T00:00:00.000Z") else {
            panic!("readable")
        };
        assert_eq!(repaired, ["model", "additionalFolders", "hiddenAt", "name", "title", "description", "notifications", "reasoningEffort", "preview", "updatedAt"]);
        assert_eq!(
            Value::Object(agent).to_string(),
            r#"{"id":"a1","name":"A1","title":"","description":"","notifications":true,"model":"claude-opus-5-6","reasoningEffort":"low","threadId":null,"workspacePath":"/w","preview":"No messages yet","updatedAt":null,"avatarSeed":"a1","avatarHue":30,"avatarUrl":null,"provider":"claude","additionalFolders":["/x"],"fastMode":false,"hiddenAt":"2026-01-01T00:00:00.000Z"}"#
        );
        assert_eq!(
            read_stored_agent(&json!({ "id": "a1", "workspacePath": 3 }), ""),
            StoredRead::Unreadable { field: "workspacePath", id: Some("a1".into()) }
        );
        assert_eq!(read_stored_agent(&json!({ "id": "A" }), ""), StoredRead::Unreadable { field: "id", id: None });
    }
}
