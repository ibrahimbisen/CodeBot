//! The channel shapes of `packages/contracts/src/ipc-chat-channels.ts` (and `ipc-channel-folders.ts`): the checks
//! (`isChannel`, `isChannelDraft`, `isChannelTask`, `isChannelMessage`), `decodeChannel` with the read-side repairs of a
//! stored channel (`normalizeSavedChannel`), `withBrowserMember`, and `decodeAssignment` of `channel-store.ts`.
//!
//! JSON objects keep the TS key order (`serde_json` keeps insertion order): a repaired key stays where it was, as a
//! spread does.
use codebot_runtime::js_text::{js_trim, utf16_len};
use serde_json::{Map, Value, json};

/// `INPUT_LIMITS.identifier`.
pub const IDENTIFIER_LIMIT: usize = 128;
/// `INPUT_LIMITS.accountName`.
const ACCOUNT_NAME_LIMIT: usize = 120;
/// `INPUT_LIMITS.agentName`.
pub const AGENT_NAME_LIMIT: usize = 80;
/// `INPUT_LIMITS.agentTitle`.
const AGENT_TITLE_LIMIT: usize = 120;
/// `INPUT_LIMITS.agentDescription`.
pub const AGENT_DESCRIPTION_LIMIT: usize = 2_000;
/// `INPUT_LIMITS.storedChannelInstructions`.
pub const STORED_CHANNEL_INSTRUCTIONS_LIMIT: usize = 32_000;
/// `INPUT_LIMITS.messageText`.
const MESSAGE_TEXT_LIMIT: usize = 100_000;
/// `INPUT_LIMITS.path`.
const PATH_LIMIT: usize = 4_096;
/// `INPUT_LIMITS.agents`.
const AGENTS_LIMIT: usize = 100;
/// `CHANNEL_FOLDER_LIMIT`.
const CHANNEL_FOLDER_LIMIT: usize = 8;
/// `CHANNEL_PREVIEW_LIMIT`.
pub const CHANNEL_PREVIEW_LIMIT: usize = 160;
/// `SIGNED_OUT_CHANNEL_MEMBER_ID`.
pub const SIGNED_OUT_CHANNEL_MEMBER_ID: &str = "local";
/// `CHANNEL_PARALLEL_LIMIT`.
pub const CHANNEL_PARALLEL_LIMIT: usize = 2;
/// `CHANNEL_ROUTING_EVENT_ITEM_TYPE_PREFIX`.
pub const CHANNEL_ROUTING_EVENT_ITEM_TYPE_PREFIX: &str = "channel-routing-event:";
/// `MCP_SIGN_IN_ITEM_TYPE_PREFIX`.
pub const MCP_SIGN_IN_ITEM_TYPE_PREFIX: &str = "mcp-sign-in:";
/// `SETTING_LINK_ITEM_TYPE_PREFIX`.
pub const SETTING_LINK_ITEM_TYPE_PREFIX: &str = "setting-link:";
/// `CONTEXT_RESET_ITEM_TYPE`.
pub const CONTEXT_RESET_ITEM_TYPE: &str = "context-reset";

/// `isBoundedString(value, maximum)`: a string of at most `maximum` UTF-16 units.
pub fn is_bounded(value: Option<&Value>, maximum: usize) -> bool {
    value.and_then(Value::as_str).is_some_and(|text| utf16_len(text) <= maximum)
}

/// `isIdentifier`: a non-empty string of at most 128 UTF-16 units.
pub fn is_identifier(value: Option<&Value>) -> bool {
    value.and_then(Value::as_str).is_some_and(|text| !text.is_empty() && utf16_len(text) <= IDENTIFIER_LIMIT)
}

/// `sequence(value)`: a safe integer, zero or more.
pub fn is_sequence(value: Option<&Value>) -> bool {
    const MAX_SAFE: f64 = 9_007_199_254_740_991.0;
    value.and_then(Value::as_f64).is_some_and(|number| number.fract() == 0.0 && (0.0..=MAX_SAFE).contains(&number))
}

fn is_null(value: Option<&Value>) -> bool {
    matches!(value, Some(Value::Null))
}

fn is_undefined(value: Option<&Value>) -> bool {
    value.is_none()
}

/// `identifiers(value)`: at most 100 unique identifiers.
fn identifiers(value: Option<&Value>) -> bool {
    let Some(items) = value.and_then(Value::as_array) else { return false };
    if items.len() > AGENTS_LIMIT || !items.iter().all(|item| is_identifier(Some(item))) {
        return false;
    }
    let mut seen = std::collections::HashSet::new();
    items.iter().all(|item| seen.insert(item.as_str().unwrap_or_default()))
}

/// `isChannelMember`.
fn is_member(value: &Value) -> bool {
    value.is_object() && is_identifier(value.get("agentId"))
}

fn member_ids(members: &[Value]) -> Vec<&str> {
    members.iter().filter(|member| is_member(member)).filter_map(|member| member["agentId"].as_str()).collect()
}

/// `isChannelBrowser`.
pub fn is_channel_browser(value: Option<&Value>) -> bool {
    let Some(object) = value.and_then(Value::as_object) else { return false };
    match object.get("kind").and_then(Value::as_str) {
        Some("members" | "none") => object.len() == 1,
        Some("member") => is_identifier(object.get("agentId")) && object.len() == 2,
        _ => false,
    }
}

/// `browserIsMember(browser, members)`.
fn browser_is_member(browser: Option<&Value>, members: &[&str]) -> bool {
    if !is_channel_browser(browser) {
        return true;
    }
    let browser = browser.unwrap_or(&Value::Null);
    browser["kind"] != "member" || members.contains(&browser["agentId"].as_str().unwrap_or_default())
}

/// `isChannelIcon`: a name like `megaphone` and a whole hue below 360.
pub fn is_channel_icon(value: Option<&Value>) -> bool {
    let Some(object) = value.and_then(Value::as_object) else { return false };
    let name_ok = object.get("name").and_then(Value::as_str).is_some_and(|name| {
        let mut chars = name.chars();
        chars.next().is_some_and(|first| first.is_ascii_lowercase())
            && name.chars().count() <= 40
            && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    });
    let hue_ok = object.get("hue").and_then(Value::as_f64).is_some_and(|hue| hue.fract() == 0.0 && (0.0..360.0).contains(&hue));
    name_ok && hue_ok
}

/// `isChannelFolderPaths`.
pub fn is_channel_folder_paths(value: Option<&Value>) -> bool {
    let Some(items) = value.and_then(Value::as_array) else { return false };
    items.len() <= CHANNEL_FOLDER_LIMIT
        && items.iter().all(|path| is_bounded(Some(path), PATH_LIMIT) && path.as_str().is_some_and(|path| !path.is_empty()))
}

/// `isChannelDraft(value, instructionsLimit)`.
pub fn is_channel_draft(value: &Value, instructions_limit: usize) -> bool {
    let Some(object) = value.as_object() else { return false };
    let name_ok = is_bounded(object.get("name"), AGENT_NAME_LIMIT)
        && object.get("name").and_then(Value::as_str).is_some_and(|name| !js_trim(name).is_empty());
    if !name_ok
        || !is_bounded(object.get("title"), AGENT_TITLE_LIMIT)
        || !is_bounded(object.get("instructions"), instructions_limit)
        || !(is_undefined(object.get("isolated")) || object.get("isolated").is_some_and(Value::is_boolean))
        || !(is_undefined(object.get("browser")) || is_channel_browser(object.get("browser")))
        || !(is_undefined(object.get("people")) || super::people::is_people(object.get("people"), false))
        || !(is_undefined(object.get("talk")) || matches!(object.get("talk").and_then(Value::as_str), Some("agents" | "people")))
        || !(is_undefined(object.get("agentsAnswer")) || matches!(object.get("agentsAnswer").and_then(Value::as_str), Some("auto" | "mention")))
    {
        return false;
    }
    let Some(members) = object.get("members").and_then(Value::as_array) else { return false };
    if members.len() > AGENTS_LIMIT || !members.iter().all(is_member) {
        return false;
    }
    let ids = member_ids(members);
    let unique: std::collections::HashSet<&str> = ids.iter().copied().collect();
    if unique.len() != members.len() {
        return false;
    }
    let lead = object.get("leadAgentId");
    let lead_ok = is_null(lead) || (is_identifier(lead) && ids.contains(&lead.and_then(Value::as_str).unwrap_or_default()));
    let icon = object.get("icon");
    lead_ok
        && (is_undefined(icon) || is_null(icon) || is_channel_icon(icon))
        && browser_is_member(object.get("browser"), &ids)
}

/// `isChannel`.
pub fn is_channel(value: &Value) -> bool {
    let Some(object) = value.as_object() else { return false };
    let image = object.get("imageUrl");
    let folders = object.get("folders");
    is_channel_draft(value, STORED_CHANNEL_INSTRUCTIONS_LIMIT)
        && is_identifier(object.get("id"))
        && object.get("archived").is_some_and(Value::is_boolean)
        && is_sequence(object.get("revision"))
        && is_bounded(object.get("createdAt"), 80)
        && (is_undefined(image) || is_null(image) || is_bounded(image, 2048))
        && (is_undefined(folders) || is_channel_folder_paths(folders))
        && (is_undefined(object.get("people")) || super::people::is_people(object.get("people"), true))
        && (is_undefined(object.get("projectId")) || is_identifier(object.get("projectId")))
}

/// `isChannelTask`.
pub fn is_channel_task(value: &Value) -> bool {
    let Some(object) = value.as_object() else { return false };
    let get = |key: &str| object.get(key);
    let resources_ok = get("resources").and_then(Value::as_array).is_some_and(|items| {
        items.len() <= 64 && items.iter().all(|resource| is_bounded(Some(resource), PATH_LIMIT))
    });
    let state_ok = get("state").and_then(Value::as_str).is_some_and(|state| {
        matches!(state, "queued" | "running" | "waiting" | "paused" | "completed" | "failed" | "cancelled")
    });
    is_identifier(get("id"))
        && is_identifier(get("channelId"))
        && is_identifier(get("rootTaskId"))
        && (is_null(get("parentTaskId")) || is_identifier(get("parentTaskId")))
        && (is_null(get("ownerAgentId")) || is_identifier(get("ownerAgentId")))
        && is_identifier(get("requestMessageId"))
        && identifiers(get("attachmentDraftIds"))
        && is_bounded(get("instruction"), MESSAGE_TEXT_LIMIT)
        && is_bounded(get("expectedResult"), MESSAGE_TEXT_LIMIT)
        && identifiers(get("sourceMessageIds"))
        && identifiers(get("dependencies"))
        && resources_ok
        && state_ok
        && is_sequence(get("revision"))
        && is_sequence(get("assignmentCount"))
        && (is_null(get("error")) || is_bounded(get("error"), MESSAGE_TEXT_LIMIT))
        && (is_undefined(get("seenDependencies")) || identifiers(get("seenDependencies")))
}

/// `isChannelMessage`.
pub fn is_channel_message(value: &Value) -> bool {
    let Some(object) = value.as_object() else { return false };
    let get = |key: &str| object.get(key);
    let author_ok = get("author").and_then(Value::as_object).is_some_and(|author| {
        author.get("kind").and_then(Value::as_str).is_some_and(|kind| matches!(kind, "member" | "agent" | "coordinator"))
            && is_identifier(author.get("id"))
            && is_bounded(author.get("name"), ACCOUNT_NAME_LIMIT)
    });
    is_identifier(get("id"))
        && is_identifier(get("channelId"))
        && is_sequence(get("sequence"))
        && author_ok
        && (is_null(get("taskId")) || is_identifier(get("taskId")))
        && get("superseded").is_some_and(Value::is_boolean)
        && get("message").is_some_and(codebot_db::validators::is_conversation_message)
}

/// `isDeletedChannelMessage`.
pub fn is_deleted_message(entry: &Value) -> bool {
    entry.get("deleted") == Some(&Value::Bool(true))
}

/// `normalizeChannelDraft`: a draft of an old app version (`purpose`) gets `title` and `instructions`.
pub fn normalize_channel_draft(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    if !object.contains_key("purpose") {
        return Some(value.clone());
    }
    let mut out = Map::new();
    out.insert("title".into(), json!(""));
    out.insert("instructions".into(), json!(object.get("purpose").and_then(Value::as_str).unwrap_or_default()));
    for (key, item) in object {
        if key != "purpose" {
            out.insert(key.clone(), item.clone());
        }
    }
    Some(Value::Object(out))
}

/// `readableBrowser`: a browser that is not a member becomes `{ kind: "none" }`.
fn readable_browser(mut channel: Value) -> Value {
    let Some(object) = channel.as_object_mut() else { return channel };
    let Some(browser) = object.get("browser") else { return channel };
    let members: Vec<Value> = object.get("members").and_then(Value::as_array).cloned().unwrap_or_default();
    let ids = member_ids(&members);
    if is_channel_browser(Some(browser)) && browser_is_member(Some(browser), &ids) {
        return channel;
    }
    object.insert("browser".into(), json!({ "kind": "none" }));
    channel
}

/// `readableLead`: a lead that is not a member becomes the first member (or null).
fn readable_lead(mut channel: Value) -> Value {
    let Some(object) = channel.as_object_mut() else { return channel };
    if !is_identifier(object.get("leadAgentId")) {
        return channel;
    }
    let Some(members) = object.get("members").and_then(Value::as_array).cloned() else { return channel };
    let ids = member_ids(&members);
    let lead = object.get("leadAgentId").and_then(Value::as_str).unwrap_or_default();
    if ids.contains(&lead) {
        return channel;
    }
    let first = ids.first().map_or(Value::Null, |id| json!(id));
    object.insert("leadAgentId".into(), first);
    channel
}

/// `normalizeSavedChannel`.
fn normalize_saved_channel(value: &Value) -> Option<Value> {
    let mut channel = readable_lead(readable_browser(normalize_channel_draft(value)?));
    let icon = channel.get("icon");
    if icon.is_none() || is_null(icon) || is_channel_icon(icon) {
        return Some(channel);
    }
    if let Some(object) = channel.as_object_mut() {
        object.shift_remove("icon");
    }
    Some(channel)
}

/// `decodeChannel`: the stored or sent channel, repaired, or `Invalid channel response.`.
///
/// A chat of people where messages between people start no agent always has `agentsAnswer`: a chat that was stored
/// before the field existed gets the default `"auto"` (the agents answer when a message is for them).
pub fn decode_channel(value: &Value) -> Result<Value, String> {
    match normalize_saved_channel(value) {
        Some(mut channel) if is_channel(&channel) => {
            if super::people::people_mode(&channel) && channel.get("agentsAnswer").is_none() {
                channel["agentsAnswer"] = json!("auto");
            }
            Ok(channel)
        }
        _ => Err("Invalid channel response.".into()),
    }
}

/// `withBrowserMember(channel)`: a browser agent that left the channel turns the browser off.
pub fn with_browser_member(channel: &Value) -> Value {
    let browser = &channel["browser"];
    if browser["kind"] != "member" {
        return channel.clone();
    }
    let agent = browser["agentId"].as_str().unwrap_or_default();
    let members = channel["members"].as_array().cloned().unwrap_or_default();
    if members.iter().any(|member| member["agentId"].as_str() == Some(agent)) {
        return channel.clone();
    }
    let mut out = channel.clone();
    out["browser"] = json!({ "kind": "none" });
    out
}

/// `decodeAssignment` of `channel-store.ts`: the stored assignment, or `Invalid stored channel assignment.`.
pub fn decode_assignment(value: &Value) -> Result<Value, String> {
    const INVALID: &str = "Invalid stored channel assignment.";
    let object = value.as_object().ok_or(INVALID)?;
    let get = |key: &str| object.get(key);
    let nullable_number = |key: &str| matches!(get(key), Some(Value::Null)) || get(key).is_some_and(Value::is_number);
    let nullable_string = |key: &str| matches!(get(key), Some(Value::Null)) || get(key).is_some_and(Value::is_string);
    let string = |key: &str| get(key).is_some_and(Value::is_string);
    let number = |key: &str| get(key).is_some_and(Value::is_number);
    let awaited_ok = get("awaitedTaskIds").and_then(Value::as_array).is_some_and(|ids| ids.iter().all(Value::is_string));
    let state_ok = get("state").and_then(Value::as_str).is_some_and(|state| {
        matches!(state, "queued" | "starting" | "running" | "completed" | "failed" | "interrupted")
    });
    if !(string("id")
        && string("channelId")
        && string("taskId")
        && string("agentId")
        && nullable_number("pendingRevision")
        && nullable_string("pendingOutcome")
        && awaited_ok
        && number("taskRevision")
        && number("throughSequence")
        && number("summaryVersion")
        && nullable_string("deliveryId")
        && nullable_string("turnId")
        && state_ok)
    {
        return Err(INVALID.into());
    }
    let resources = match get("resources").and_then(Value::as_array) {
        Some(items) if items.iter().all(Value::is_string) => Value::Array(items.clone()),
        _ => json!(["host"]),
    };
    let request = get("requestMessageId").filter(|id| id.is_string()).cloned().unwrap_or(Value::Null);
    Ok(json!({
        "id": get("id"),
        "channelId": get("channelId"),
        "taskId": get("taskId"),
        "agentId": get("agentId"),
        "taskRevision": get("taskRevision"),
        "requestMessageId": request,
        "resources": resources,
        "awaitedTaskIds": get("awaitedTaskIds"),
        "pendingRevision": get("pendingRevision"),
        "pendingOutcome": get("pendingOutcome"),
        "throughSequence": get("throughSequence"),
        "summaryVersion": get("summaryVersion"),
        "deliveryId": get("deliveryId"),
        "turnId": get("turnId"),
        "state": get("state"),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn channel() -> Value {
        json!({
            "name": "Launch",
            "title": "",
            "instructions": "",
            "members": [{ "agentId": "a1" }, { "agentId": "a2" }],
            "leadAgentId": "a1",
            "id": "c1",
            "archived": false,
            "revision": 0,
            "createdAt": "2025-12-06T05:46:40.000Z",
        })
    }

    #[test]
    fn a_stored_channel_is_repaired_as_the_contract_reads_it() {
        assert_eq!(decode_channel(&channel()), Ok(channel()));
        let mut old = channel();
        old.as_object_mut().unwrap().shift_remove("title");
        old.as_object_mut().unwrap().shift_remove("instructions");
        old["purpose"] = json!("Ship it");
        let decoded = decode_channel(&old).unwrap();
        assert_eq!(decoded["instructions"], "Ship it");
        assert_eq!(decoded.as_object().unwrap().keys().next().map(String::as_str), Some("title"));
        let mut lead = channel();
        lead["leadAgentId"] = json!("gone");
        assert_eq!(decode_channel(&lead).unwrap()["leadAgentId"], "a1");
        let mut browser = channel();
        browser["browser"] = json!({ "kind": "member", "agentId": "gone" });
        assert_eq!(decode_channel(&browser).unwrap()["browser"], json!({ "kind": "none" }));
        let mut icon = channel();
        icon["icon"] = json!({ "name": "Bad", "hue": 1 });
        assert!(decode_channel(&icon).unwrap().get("icon").is_none());
        let mut blank = channel();
        blank["name"] = json!("  ");
        assert_eq!(decode_channel(&blank), Err("Invalid channel response.".into()));
        assert_eq!(decode_channel(&json!(null)), Err("Invalid channel response.".into()));
    }

    #[test]
    fn an_assignment_gets_its_defaults() {
        let stored = json!({
            "id": "x", "channelId": "c", "taskId": "t", "agentId": "a", "taskRevision": 1, "awaitedTaskIds": [],
            "pendingRevision": null, "pendingOutcome": null, "throughSequence": 0, "summaryVersion": 0,
            "deliveryId": null, "turnId": null, "state": "queued",
        });
        let decoded = decode_assignment(&stored).unwrap();
        assert_eq!(decoded["resources"], json!(["host"]));
        assert_eq!(decoded["requestMessageId"], Value::Null);
        let mut bad = stored;
        bad["state"] = json!("paused");
        assert_eq!(decode_assignment(&bad), Err("Invalid stored channel assignment.".into()));
    }
}
