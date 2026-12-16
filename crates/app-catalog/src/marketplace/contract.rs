//! The agent marketplace contract: the payload decoders of `app-inputs.ts` and `validation.ts`, the answer decoders of
//! `packages/contracts/src/ipc-marketplace-agents.ts` and `agent-marketplace-service.ts`, and
//! `marketplaceQueryParams` (`ipc-skills.ts`).
use serde_json::{Map, Value, json};

use crate::error::ChannelError;
use crate::js::{IDENTIFIER_LIMIT, js_len, js_slice_to, js_trim, number_value};

/// `SKILL_CATEGORIES`.
pub const SKILL_CATEGORIES: &[&str] =
    &["productivity", "documents", "design", "research", "data-analytics", "automation", "coding", "other"];
/// `AVATAR_HUES`.
const AVATAR_HUES: &[f64] = &[0.0, 30.0, 55.0, 100.0, 150.0, 185.0, 215.0, 245.0, 280.0, 320.0];

fn bad(message: &str) -> ChannelError {
    ChannelError::plain(message)
}

/// `isSkillCategory(value)`.
pub fn is_skill_category(value: Option<&Value>) -> bool {
    value.and_then(Value::as_str).is_some_and(|text| SKILL_CATEGORIES.contains(&text))
}

/// `isAvatarSeed(value)`: `/^[a-z0-9:-]{1,128}$/`.
pub fn is_avatar_seed(value: Option<&Value>) -> bool {
    value.and_then(Value::as_str).is_some_and(|text| {
        (1..=128).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b':' || b == b'-')
    })
}

/// `isAvatarHue(value)`.
pub fn is_avatar_hue(value: Option<&Value>) -> bool {
    value.and_then(Value::as_f64).is_some_and(|hue| AVATAR_HUES.contains(&hue))
}

/// `isReleasedRoutineSchedule(value)`.
pub fn is_released_schedule(value: Option<&Value>) -> bool {
    value.is_some_and(codebot_catalog::agents::is_released_routine_schedule)
}

fn is_string(value: Option<&Value>) -> bool {
    value.is_some_and(Value::is_string)
}

fn is_number(value: Option<&Value>) -> bool {
    value.is_some_and(Value::is_number)
}

fn is_boolean(value: Option<&Value>) -> bool {
    value.is_some_and(Value::is_boolean)
}

fn is_null(value: Option<&Value>) -> bool {
    matches!(value, Some(Value::Null))
}

fn nullable_string(value: Option<&Value>) -> bool {
    is_null(value) || is_string(value)
}

/// `requireString(value, field, maxLength)` of validation.ts.
pub fn require_string(value: Option<&Value>, field: &str, maximum: usize) -> Result<String, ChannelError> {
    match value.and_then(Value::as_str) {
        Some(text) if !js_trim(text).is_empty() => {
            if js_len(text) > maximum {
                Err(ChannelError::plain(format!("{field} is too long.")))
            } else {
                Ok(text.to_owned())
            }
        }
        _ => Err(ChannelError::plain(format!("{field} is required."))),
    }
}

/// `optionalBoolean(value, field)`.
fn optional_boolean(value: Option<&Value>, field: &str) -> Result<Option<bool>, ChannelError> {
    match value {
        None => Ok(None),
        Some(Value::Bool(flag)) => Ok(Some(*flag)),
        Some(_) => Err(ChannelError::plain(format!("{field} must be a boolean."))),
    }
}

/// `nullishPayload(parseMarketplaceAgentQuery)`: `None` for `null` or no argument (the service's `query = {}`).
pub fn parse_query(value: Option<&Value>) -> Result<Map<String, Value>, ChannelError> {
    let input = match value {
        None | Some(Value::Null) => return Ok(Map::new()),
        Some(Value::Object(input)) => input,
        Some(_) => return Err(bad("Invalid agent marketplace query.")),
    };
    let category = input.get("category");
    if category.is_some() && !is_skill_category(category) {
        return Err(bad("Unknown agent category."));
    }
    let verified = input.get("verified");
    if verified.is_some() && !is_boolean(verified) {
        return Err(bad("Invalid agent source filter."));
    }
    let mut query = Map::new();
    if let Some(text) = input.get("query").and_then(Value::as_str) {
        query.insert("query".to_owned(), json!(js_slice_to(text, 100)));
    }
    if input.get("featured") == Some(&Value::Bool(true)) {
        query.insert("featured".to_owned(), json!(true));
    }
    if let Some(cursor) = input.get("cursor").filter(|cursor| cursor.is_string()) {
        query.insert("cursor".to_owned(), cursor.clone());
    }
    if let Some(limit) = input.get("limit").filter(|limit| limit.is_number()) {
        query.insert("limit".to_owned(), limit.clone());
    }
    match input.get("sort") {
        None => {}
        Some(Value::String(sort)) if sort == "installs" => {
            query.insert("sort".to_owned(), json!(sort));
        }
        Some(_) => return Err(bad("Unknown agent sort order.")),
    }
    if let Some(category) = category.filter(|category| category.as_str().is_some_and(|text| !text.is_empty())) {
        query.insert("category".to_owned(), category.clone());
    }
    if let Some(verified) = verified {
        query.insert("verified".to_owned(), verified.clone());
    }
    Ok(query)
}

fn truthy_text(query: &Map<String, Value>, key: &str) -> Option<String> {
    query.get(key).and_then(Value::as_str).filter(|text| !text.is_empty()).map(str::to_owned)
}

/// `marketplaceQueryParams(query).toString()` (`URLSearchParams`).
pub fn query_params(query: &Map<String, Value>) -> String {
    let mut params = url::form_urlencoded::Serializer::new(String::new());
    if let Some(text) = truthy_text(query, "query") {
        params.append_pair("query", &text);
    }
    if let Some(category) = truthy_text(query, "category") {
        params.append_pair("category", &category);
    }
    if query.get("featured").is_some_and(crate::leftover::model::truthy) {
        params.append_pair("featured", "true");
    }
    if let Some(verified) = query.get("verified") {
        params.append_pair("verified", &js_string(verified));
    }
    if let Some(sort) = truthy_text(query, "sort") {
        params.append_pair("sort", &sort);
    }
    if let Some(cursor) = truthy_text(query, "cursor") {
        params.append_pair("cursor", &cursor);
    }
    if let Some(limit) = query.get("limit").filter(|limit| crate::leftover::model::truthy(limit)) {
        params.append_pair("limit", &js_string(limit));
    }
    params.finish()
}

/// `String(value)` of a JSON value.
pub fn js_string(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.as_f64().map_or_else(|| number.to_string(), codebot_services::js::number_text),
        other => other.to_string(),
    }
}

/// `stringPayload("agentId")`.
pub fn parse_agent_id(value: Option<&Value>) -> Result<String, ChannelError> {
    require_string(value, "agentId", IDENTIFIER_LIMIT)
}

/// `SubmitMarketplaceAgentInput`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Submission {
    pub agent_id: String,
    pub listing_id: Option<String>,
    pub category: Option<String>,
    pub show_creator_avatar: Option<bool>,
}

/// `parseSubmitMarketplaceAgent(input)`.
pub fn parse_submission(value: Option<&Value>) -> Result<Submission, ChannelError> {
    let Some(Value::Object(input)) = value else { return Err(bad("Invalid agent submission.")) };
    let category = input.get("category");
    if category.is_some() && !is_skill_category(category) {
        return Err(bad("Unknown agent category."));
    }
    let agent_id = require_string(input.get("agentId"), "agentId", IDENTIFIER_LIMIT)?;
    let listing_id = match input.get("listingId") {
        None => None,
        Some(listing) => Some(require_string(Some(listing), "listingId", IDENTIFIER_LIMIT)?),
    };
    let category = category.and_then(Value::as_str).filter(|text| !text.is_empty()).map(str::to_owned);
    let show_creator_avatar = optional_boolean(input.get("showCreatorAvatar"), "showCreatorAvatar")?;
    Ok(Submission { agent_id, listing_id, category, show_creator_avatar })
}

/// `InstallMarketplaceAgentInput`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installation {
    pub listing_id: String,
    pub agent_id: Option<String>,
    pub timezone: String,
    pub receipt_id: String,
    /// The ids of the community skills whose file changes the user saw and confirmed.
    pub accept_skill_updates: Vec<String>,
}

/// `parseInstallMarketplaceAgent(input)`.
pub fn parse_installation(value: Option<&Value>) -> Result<Installation, ChannelError> {
    let Some(Value::Object(input)) = value else { return Err(bad("Invalid agent installation.")) };
    let listing_id = require_string(input.get("listingId"), "listingId", IDENTIFIER_LIMIT)?;
    let agent_id = match input.get("agentId") {
        None => None,
        Some(agent) => Some(require_string(Some(agent), "agentId", IDENTIFIER_LIMIT)?),
    };
    let timezone = require_string(input.get("timezone"), "timezone", 255)?;
    let receipt_id = require_string(input.get("receiptId"), "receiptId", IDENTIFIER_LIMIT)?;
    let accept_skill_updates = match input.get("acceptSkillUpdates") {
        None => Vec::new(),
        Some(Value::Array(ids)) => ids.iter().filter_map(Value::as_str).map(str::to_owned).collect(),
        Some(_) => return Err(bad("Invalid agent installation.")),
    };
    Ok(Installation { listing_id, agent_id, timezone, receipt_id, accept_skill_updates })
}

/// `isMarketplaceAgentSummary(value)`.
fn is_summary(value: &Value) -> bool {
    let field = |key: &str| value.get(key);
    value.is_object()
        && is_string(field("id"))
        && is_string(field("name"))
        && is_string(field("title"))
        && is_string(field("description"))
        && is_string(field("creatorName"))
        && (field("creatorAvatarUrl").is_none() || nullable_string(field("creatorAvatarUrl")))
        && (field("category").is_none() || is_skill_category(field("category")))
        && is_number(field("version"))
        && is_number(field("installs"))
        && is_boolean(field("featured"))
        && (field("verified").is_none() || is_boolean(field("verified")))
        && is_avatar_seed(field("avatarSeed"))
        && (is_null(field("avatarHue")) || is_avatar_hue(field("avatarHue")))
        && nullable_string(field("avatarUrl"))
        && is_number(field("skillCount"))
        && is_number(field("routineCount"))
        && is_number(field("activeRoutineCount"))
        && is_string(field("updatedAt"))
}

/// `isSkill(value)` (a marketplace agent skill).
fn is_skill(value: &Value) -> bool {
    value.is_object()
        && is_string(value.get("skillId"))
        && is_string(value.get("versionId"))
        && is_string(value.get("slug"))
        && is_string(value.get("name"))
        && is_number(value.get("version"))
}

/// `isRoutine(value)` (a marketplace agent routine).
fn is_routine(value: &Value) -> bool {
    value.is_object()
        && is_string(value.get("name"))
        && is_string(value.get("instruction"))
        && is_boolean(value.get("active"))
        && is_released_schedule(value.get("schedule"))
}

/// `decodeMarketplaceAgentPage(value)`.
pub fn decode_page(value: &Value) -> Result<Value, String> {
    let agents = value.get("agents").and_then(Value::as_array);
    let valid = value.is_object()
        && agents.is_some_and(|agents| agents.iter().all(is_summary))
        && nullable_string(value.get("nextCursor"));
    if !valid {
        return Err("Invalid agent marketplace response.".to_owned());
    }
    Ok(json!({ "agents": value["agents"], "nextCursor": value["nextCursor"] }))
}

fn picked(value: &Value, keys: &[&str]) -> Value {
    let mut out = Map::new();
    for key in keys {
        if let Some(field) = value.get(*key) {
            out.insert((*key).to_owned(), field.clone());
        }
    }
    Value::Object(out)
}

/// `decodeMarketplaceAgentDetail(value)`: every field kept, the skills and routines with their known fields only.
pub fn decode_detail(value: &Value) -> Result<Value, String> {
    let invalid = || "Invalid marketplace agent detail.".to_owned();
    if !is_summary(value) {
        return Err(invalid());
    }
    let pending = value.get("pending");
    let card = value.get("cardUrl");
    let skills = value.get("skills").and_then(Value::as_array);
    let routines = value.get("routines").and_then(Value::as_array);
    let valid = is_string(value.get("versionId"))
        && (pending.is_none() || is_boolean(pending))
        && (card.is_none() || nullable_string(card))
        && skills.is_some_and(|skills| skills.iter().all(is_skill))
        && routines.is_some_and(|routines| routines.iter().all(is_routine));
    if !valid {
        return Err(invalid());
    }
    let mut detail = value.as_object().cloned().unwrap_or_default();
    let skills: Vec<Value> = skills
        .into_iter()
        .flatten()
        .map(|skill| picked(skill, &["skillId", "versionId", "slug", "name", "version"]))
        .collect();
    let routines: Vec<Value> = routines
        .into_iter()
        .flatten()
        .map(|routine| picked(routine, &["name", "instruction", "active", "schedule"]))
        .collect();
    detail.insert("skills".to_owned(), Value::Array(skills));
    detail.insert("routines".to_owned(), Value::Array(routines));
    Ok(Value::Object(detail))
}

/// `isAgentSubmissionWire(value)`.
fn is_submission_wire(value: &Value) -> bool {
    let field = |key: &str| value.get(key);
    value.is_object()
        && is_string(field("id"))
        && is_string(field("agentId"))
        && (field("category").is_none() || is_skill_category(field("category")))
        && (field("showCreatorAvatar").is_none() || is_boolean(field("showCreatorAvatar")))
        && is_string(field("name"))
        && is_string(field("title"))
        && is_string(field("description"))
        && is_number(field("version"))
        && field("status").and_then(Value::as_str).is_some_and(|status| ["pending", "approved", "rejected"].contains(&status))
        && nullable_string(field("rejectionNote"))
        && is_avatar_seed(field("avatarSeed"))
        && (is_null(field("avatarHue")) || is_avatar_hue(field("avatarHue")))
        && nullable_string(field("avatarUrl"))
        && is_number(field("skillCount"))
        && is_number(field("routineCount"))
        && is_number(field("activeRoutineCount"))
        && is_string(field("createdAt"))
}

/// `toCurrentSubmission({ agentId, ...rest })`: `{ ...rest, listingId: agentId }`.
fn current_submission(value: &Value) -> Value {
    let mut submission = value.as_object().cloned().unwrap_or_default();
    let listing = submission.shift_remove("agentId").unwrap_or(Value::Null);
    submission.insert("listingId".to_owned(), listing);
    Value::Object(submission)
}

/// `decodeAgentSubmissions(value)`.
pub fn decode_submissions(value: &Value) -> Result<Value, String> {
    match value.as_array() {
        Some(items) if items.iter().all(is_submission_wire) => {
            Ok(Value::Array(items.iter().map(current_submission).collect()))
        }
        _ => Err("Invalid agent submissions.".to_owned()),
    }
}

/// `decodeAgentSubmission(value)`.
pub fn decode_submission(value: &Value) -> Result<Value, String> {
    if is_submission_wire(value) { Ok(current_submission(value)) } else { Err("Invalid agent submission.".to_owned()) }
}

/// `decodeInstallReceipt(value)`.
pub fn decode_install_receipt(value: &Value) -> Result<Value, String> {
    if value.get("installed") == Some(&Value::Bool(true)) {
        Ok(json!({ "installed": true }))
    } else {
        Err("Invalid agent install receipt.".to_owned())
    }
}

/// A whole number as JSON as JS keeps it.
pub fn js_number(value: f64) -> Value {
    number_value(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queries_and_inputs_decode_as_app_inputs_does() {
        assert!(parse_query(None).unwrap().is_empty());
        assert!(parse_query(Some(&Value::Null)).unwrap().is_empty());
        assert_eq!(parse_query(Some(&json!("x"))).unwrap_err().message, "Invalid agent marketplace query.");
        assert_eq!(parse_query(Some(&json!({ "category": "x" }))).unwrap_err().message, "Unknown agent category.");
        assert_eq!(parse_query(Some(&json!({ "verified": 1 }))).unwrap_err().message, "Invalid agent source filter.");
        assert_eq!(parse_query(Some(&json!({ "sort": "name" }))).unwrap_err().message, "Unknown agent sort order.");
        let query = parse_query(Some(&json!({ "query": "a b&c", "featured": true, "verified": false, "limit": 20,
            "sort": "installs", "category": "design", "cursor": "" })))
        .unwrap();
        assert_eq!(query_params(&query), "query=a+b%26c&category=design&featured=true&verified=false&sort=installs&limit=20");
        let submission = parse_submission(Some(&json!({ "agentId": "a", "listingId": "l", "showCreatorAvatar": true })));
        assert_eq!(submission.unwrap().listing_id.as_deref(), Some("l"));
        assert_eq!(
            parse_submission(Some(&json!({ "agentId": "a", "showCreatorAvatar": 1 }))).unwrap_err().message,
            "showCreatorAvatar must be a boolean."
        );
        assert_eq!(parse_submission(Some(&json!({ "agentId": " " }))).unwrap_err().message, "agentId is required.");
        assert_eq!(
            parse_installation(Some(&json!({ "listingId": "l", "timezone": "x".repeat(256) }))).unwrap_err().message,
            "timezone is too long."
        );
    }

    #[test]
    fn answers_decode_as_the_contract_does() {
        let wire = json!({ "id": "s", "agentId": "l", "name": "n", "title": "t", "description": "d", "version": 1,
            "status": "pending", "rejectionNote": null, "avatarSeed": "seed", "avatarHue": 30, "avatarUrl": null,
            "skillCount": 0, "routineCount": 0, "activeRoutineCount": 0, "createdAt": "c" });
        let submission = decode_submission(&wire).unwrap();
        assert_eq!(submission.as_object().unwrap().keys().next_back().map(String::as_str), Some("listingId"));
        assert!(submission.get("agentId").is_none());
        assert_eq!(decode_submission(&json!({})).unwrap_err(), "Invalid agent submission.");
        assert_eq!(decode_install_receipt(&json!({ "installed": true })).unwrap(), json!({ "installed": true }));
        assert!(decode_install_receipt(&Value::Null).is_err());
    }
}
