//! The skill contract: the payload decoders of `app-inputs.ts`, `avatar-inputs.ts`, `local-skill-inputs.ts` and
//! `validation.ts`, and the answer decoders of `packages/contracts/src/ipc-skills.ts` and
//! `skill-marketplace-service.ts`.
use codebot_runtime::tools::zod::{self, Pattern, S};
use serde_json::{Map, Value, json};

use crate::agent_text::text;
use crate::error::{ChannelError, Thrown};
use crate::js::{IDENTIFIER_LIMIT, js_slice_to};
use crate::marketplace::contract::{is_skill_category, require_string};

/// `GITHUB_SKILL_ID_MAX_LENGTH`.
pub const GITHUB_SKILL_ID_MAX_LENGTH: usize = 256;
/// `INPUT_LIMITS.path`.
const PATH_LIMIT: usize = 4_096;
/// `AVATAR_IMAGE_LIMITS.storedBytes`.
const AVATAR_STORED_BYTES: usize = 512 * 1024;
const SKILL_SORTS: &[&str] = &["installs", "updated", "name"];
const REVIEW_STATUSES: &[&str] = &["pending", "approved", "rejected"];

fn bad(message: &str) -> ChannelError {
    ChannelError::plain(message)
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

/// `optionalBoolean(value, field)`.
fn optional_boolean(value: Option<&Value>, field: &str) -> Result<Option<bool>, ChannelError> {
    match value {
        None => Ok(None),
        Some(Value::Bool(flag)) => Ok(Some(*flag)),
        Some(_) => Err(ChannelError::plain(format!("{field} must be a boolean."))),
    }
}

/// `nullishPayload(parseMarketplaceSkillQuery)`: an empty query for `null` or no argument (the service's
/// `query = {}`). The query string comes from `marketplace::contract::query_params`.
pub fn parse_query(value: Option<&Value>) -> Result<Map<String, Value>, ChannelError> {
    let input = match value {
        None | Some(Value::Null) => return Ok(Map::new()),
        Some(Value::Object(input)) => input,
        Some(_) => return Err(bad("Invalid marketplace query.")),
    };
    let category = input.get("category");
    if category.is_some() && !is_skill_category(category) {
        return Err(bad("Unknown skill category."));
    }
    let verified = input.get("verified");
    if verified.is_some() && !is_boolean(verified) {
        return Err(bad("Invalid skill source filter."));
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
        Some(Value::String(sort)) if SKILL_SORTS.contains(&sort.as_str()) => {
            query.insert("sort".to_owned(), json!(sort));
        }
        Some(_) => return Err(bad("Unknown skill sort order.")),
    }
    if let Some(verified) = verified {
        query.insert("verified".to_owned(), verified.clone());
    }
    if let Some(category) = category.filter(|category| category.as_str().is_some_and(|text| !text.is_empty())) {
        query.insert("category".to_owned(), category.clone());
    }
    Ok(query)
}

/// `requireSkillId(value)`.
pub fn require_skill_id(value: Option<&Value>) -> Result<String, ChannelError> {
    require_string(value, "skillId", GITHUB_SKILL_ID_MAX_LENGTH)
}

/// `stringPayload(field)`.
pub fn string_payload(value: Option<&Value>, field: &str) -> Result<String, ChannelError> {
    require_string(value, field, IDENTIFIER_LIMIT)
}

/// The picture of a submission (`AvatarImageInput`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Icon {
    pub mime_type: String,
    pub bytes: Vec<u8>,
}

/// `SubmitSkillInput`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Submission {
    pub draft_id: String,
    pub show_creator_avatar: Option<bool>,
    pub category: String,
    pub icon: Option<Icon>,
    pub skill_id: Option<String>,
}

/// `isValidAvatarImage(mimeType, bytes)` (`avatar-images.ts`).
pub fn is_valid_avatar_image(mime_type: &str, bytes: &[u8]) -> bool {
    if bytes.is_empty() || bytes.len() > AVATAR_STORED_BYTES {
        return false;
    }
    match mime_type {
        "image/png" => bytes.starts_with(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
        "image/jpeg" => bytes.starts_with(&[0xff, 0xd8, 0xff]),
        "image/webp" => bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP".as_slice()),
        _ => false,
    }
}

/// `parseAvatarImage(value)`: `None` for `null`; anything that is not a valid picture (`undefined` too) fails with
/// `error.team.logoInvalid`.
pub fn parse_avatar_image(value: Option<&Value>) -> Result<Option<Icon>, ChannelError> {
    if is_null(value) {
        return Ok(None);
    }
    let record = value.and_then(Value::as_object);
    let mime_type = record.and_then(|record| record.get("mimeType")).and_then(Value::as_str);
    let bytes = record.and_then(|record| crate::bytes::decode(record.get("bytes")));
    match (mime_type, bytes) {
        (Some(mime_type), Some(bytes)) if is_valid_avatar_image(mime_type, &bytes) => {
            Ok(Some(Icon { mime_type: mime_type.to_owned(), bytes }))
        }
        _ => Err(ChannelError::plain(text("error.team.logoInvalid"))),
    }
}

/// `parseSubmitSkill(input)`.
pub fn parse_submission(value: Option<&Value>) -> Result<Submission, ChannelError> {
    let Some(Value::Object(input)) = value else { return Err(bad("Invalid skill submission.")) };
    if !is_skill_category(input.get("category")) {
        return Err(bad("Invalid skill submission."));
    }
    let draft_id = require_string(input.get("draftId"), "draftId", IDENTIFIER_LIMIT)?;
    let show_creator_avatar = optional_boolean(input.get("showCreatorAvatar"), "showCreatorAvatar")?;
    let category = input.get("category").and_then(Value::as_str).unwrap_or_default().to_owned();
    let icon = parse_avatar_image(input.get("icon"))?;
    let skill_id = match input.get("skillId") {
        None => None,
        Some(skill_id) => Some(require_string(Some(skill_id), "skillId", IDENTIFIER_LIMIT)?),
    };
    Ok(Submission { draft_id, show_creator_avatar, category, icon, skill_id })
}

/// `InstallSkillInput`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installation {
    pub agent_id: String,
    pub skill_id: String,
    pub version_id: Option<String>,
    pub replace_modified: bool,
    pub accept_update: bool,
}

/// `parseInstallSkill(input)`.
pub fn parse_installation(value: Option<&Value>) -> Result<Installation, ChannelError> {
    let Some(Value::Object(input)) = value else { return Err(bad("Invalid skill installation.")) };
    let agent_id = require_string(input.get("agentId"), "agentId", IDENTIFIER_LIMIT)?;
    let skill_id = require_skill_id(input.get("skillId"))?;
    let version_id = match input.get("versionId") {
        None => None,
        Some(version_id) => Some(require_string(Some(version_id), "versionId", IDENTIFIER_LIMIT)?),
    };
    let replace_modified = input.get("replaceModified") == Some(&Value::Bool(true));
    let accept_update = input.get("acceptUpdate") == Some(&Value::Bool(true));
    Ok(Installation { agent_id, skill_id, version_id, replace_modified, accept_update })
}

/// `UninstallSkillInput`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Removal {
    pub agent_id: String,
    pub skill_id: String,
    pub remove_modified: bool,
}

/// `parseUninstallSkill(input)`.
pub fn parse_removal(value: Option<&Value>) -> Result<Removal, ChannelError> {
    let Some(Value::Object(input)) = value else { return Err(bad("Invalid skill removal.")) };
    let agent_id = require_string(input.get("agentId"), "agentId", IDENTIFIER_LIMIT)?;
    let skill_id = require_skill_id(input.get("skillId"))?;
    let remove_modified = input.get("removeModified") == Some(&Value::Bool(true));
    Ok(Removal { agent_id, skill_id, remove_modified })
}

/// `SetEnabledSkillInput`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Enablement {
    pub agent_id: String,
    pub skill_id: String,
    pub enabled: bool,
}

/// `parseSetEnabledSkill(input)`: `enabled` is checked first.
pub fn parse_enablement(value: Option<&Value>) -> Result<Enablement, ChannelError> {
    let Some(Value::Object(input)) = value else { return Err(bad("Invalid skill enablement.")) };
    let Some(enabled) = optional_boolean(input.get("enabled"), "enabled")? else {
        return Err(bad("Invalid skill enablement."));
    };
    let agent_id = require_string(input.get("agentId"), "agentId", IDENTIFIER_LIMIT)?;
    let skill_id = require_skill_id(input.get("skillId"))?;
    Ok(Enablement { agent_id, skill_id, enabled })
}

// ---- local skill inputs (zod) --------------------------------------------------------------------------------------

/// `/^local-skill-[\da-f-]{36}$/u`.
pub fn is_local_skill_id(text: &str) -> bool {
    text.strip_prefix("local-skill-").is_some_and(|rest| {
        rest.chars().count() == 36 && rest.chars().all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c) || c == '-')
    })
}

const SKILL_ID_PATTERN: Pattern = Pattern { matches: is_local_skill_id, source: "/^local-skill-[\\da-f-]{36}$/u" };

/// `const agentId = z.string().min(1).max(INPUT_LIMITS.identifier)` of local-skill-inputs.ts.
fn agent_id() -> S {
    S::bounded(1, IDENTIFIER_LIMIT)
}

fn source_path() -> S {
    S::bounded(1, PATH_LIMIT)
}

/// `schema.parse(input)`: the parsed object, or the `ZodError` (its message is the issues as pretty JSON).
fn zod_parse(schema: S, value: Option<&Value>) -> Result<Map<String, Value>, ChannelError> {
    match schema.safe_parse(value) {
        Ok(Value::Object(parsed)) => Ok(parsed),
        Ok(_) => Ok(Map::new()),
        Err(issues) => {
            let message = zod::error_message(&issues);
            Err(ChannelError::thrown(&Thrown { message: &message, name: Some("ZodError"), ..Thrown::default() }))
        }
    }
}

/// `parseCreateLocalSkill(input)`: `createSkillSchema.extend({ agentId })`.
pub fn parse_create_local(value: Option<&Value>) -> Result<Map<String, Value>, ChannelError> {
    zod_parse(S::strict(vec![("sourcePath", source_path()), ("agentId", agent_id())]), value)
}

/// `parseReviseLocalSkill(input)`: `reviseSkillSchema.extend({ agentId })`.
pub fn parse_revise_local(value: Option<&Value>) -> Result<Map<String, Value>, ChannelError> {
    let schema = S::strict(vec![
        ("skillId", S::pattern(SKILL_ID_PATTERN)),
        ("expectedRevision", S::revision()),
        ("sourcePath", source_path()),
        ("agentId", agent_id()),
    ]);
    zod_parse(schema, value)
}

/// `parseReadLocalSkill(input)`: `{ skillId }` or `{ skillId, revision }`.
pub fn parse_read_local(value: Option<&Value>) -> Result<Map<String, Value>, ChannelError> {
    zod_parse(S::strict(vec![("skillId", S::pattern(SKILL_ID_PATTERN)), ("revision", S::revision().opt())]), value)
}

/// `parseInstallLocalSkill(input)`: `installLocalSkillSchema.extend({ agentId })` (the key keeps its first place).
pub fn parse_install_local(value: Option<&Value>) -> Result<Map<String, Value>, ChannelError> {
    let schema = S::strict(vec![
        ("agentId", agent_id()),
        ("skillId", S::pattern(SKILL_ID_PATTERN)),
        ("revision", S::revision()),
    ]);
    zod_parse(schema, value)
}

// ---- answers ---------------------------------------------------------------------------------------------------

/// `isMarketplaceSkillSummary(value)`.
fn is_summary(value: &Map<String, Value>) -> bool {
    let creator_avatar = value.get("creatorAvatarUrl");
    is_string(value.get("id"))
        && is_string(value.get("slug"))
        && is_string(value.get("name"))
        && is_string(value.get("description"))
        && is_skill_category(value.get("category"))
        && is_string(value.get("creatorName"))
        && (creator_avatar.is_none() || is_null(creator_avatar) || is_string(creator_avatar))
        && is_number(value.get("version"))
        && is_number(value.get("installs"))
        && is_boolean(value.get("featured"))
        && (is_null(value.get("iconUrl")) || is_string(value.get("iconUrl")))
        && is_string(value.get("updatedAt"))
}

/// `isMarketplaceSkillDetail(value)`.
fn is_detail(value: &Map<String, Value>) -> bool {
    let example = value.get("examplePrompt");
    let card = value.get("cardUrl");
    is_summary(value)
        && is_string(value.get("versionId"))
        && is_string(value.get("bundleSha256"))
        && is_string(value.get("instructions"))
        && (example.is_none() || example.and_then(Value::as_str).is_some_and(|text| crate::js::js_len(text) <= 1_000))
        && (card.is_none() || is_null(card) || is_string(card))
        && value.get("files").and_then(Value::as_array).is_some_and(|files| files.iter().all(Value::is_string))
}

/// `({ verified, ...skill }) => isBoolean(verified) ? { ...skill, verified } : skill`.
fn with_verified_last(mut skill: Map<String, Value>) -> Value {
    if let Some(Value::Bool(verified)) = skill.shift_remove("verified") {
        skill.insert("verified".to_owned(), Value::Bool(verified));
    }
    Value::Object(skill)
}

/// `decodeMarketplaceSkillPage(value)`.
pub fn decode_page(value: &Value) -> Result<Value, String> {
    let invalid = || "Invalid skill marketplace response.".to_owned();
    let page = value.as_object().ok_or_else(invalid)?;
    let skills = page.get("skills").and_then(Value::as_array).ok_or_else(invalid)?;
    if !skills.iter().all(|skill| skill.as_object().is_some_and(is_summary)) {
        return Err(invalid());
    }
    let next_cursor = page.get("nextCursor");
    if !is_null(next_cursor) && !is_string(next_cursor) {
        return Err(invalid());
    }
    let skills: Vec<Value> =
        skills.iter().filter_map(Value::as_object).map(|skill| with_verified_last(skill.clone())).collect();
    Ok(json!({ "skills": skills, "nextCursor": next_cursor.cloned().unwrap_or(Value::Null) }))
}

/// `decodeMarketplaceSkillDetail(value)`.
pub fn decode_detail(value: &Value) -> Result<Value, String> {
    match value.as_object() {
        Some(detail) if is_detail(detail) => Ok(with_verified_last(detail.clone())),
        _ => Err("Invalid skill detail response.".to_owned()),
    }
}

/// `isSkillSubmission(value)`.
fn is_submission(value: &Value) -> bool {
    let Some(value) = value.as_object() else { return false };
    let show = value.get("showCreatorAvatar");
    is_string(value.get("id"))
        && (show.is_none() || is_boolean(show))
        && is_string(value.get("skillId"))
        && is_string(value.get("slug"))
        && is_string(value.get("name"))
        && is_string(value.get("description"))
        && is_skill_category(value.get("category"))
        && is_number(value.get("version"))
        && value.get("status").and_then(Value::as_str).is_some_and(|status| REVIEW_STATUSES.contains(&status))
        && (is_null(value.get("rejectionNote")) || is_string(value.get("rejectionNote")))
        && (is_null(value.get("iconUrl")) || is_string(value.get("iconUrl")))
        && is_string(value.get("createdAt"))
}

/// `decodeSubmissions(value)`.
pub fn decode_submissions(value: &Value) -> Result<Value, String> {
    match value.as_array() {
        Some(list) if list.iter().all(is_submission) => Ok(value.clone()),
        _ => Err("Invalid skill submissions.".to_owned()),
    }
}

/// `decodeSubmission(value)`.
pub fn decode_submission(value: &Value) -> Result<Value, String> {
    if is_submission(value) { Ok(value.clone()) } else { Err("Invalid skill submission response.".to_owned()) }
}

/// The answer of `DELETE /v1/skills/<id>`: `{ removed: true }`.
pub fn decode_removed(value: &Value) -> Result<Value, String> {
    if value.get("removed") == Some(&Value::Bool(true)) {
        Ok(json!({ "removed": true }))
    } else {
        Err("Invalid skill removal response.".to_owned())
    }
}

/// `decodeInstalledReceipt(value)`.
pub fn decode_install_receipt(value: &Value) -> Result<Value, String> {
    if value.get("installed") == Some(&Value::Bool(true)) && value.is_object() {
        Ok(json!({ "installed": true }))
    } else {
        Err("Invalid install receipt response.".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary() -> Value {
        json!({
            "id": "s1", "slug": "one", "name": "One", "description": "d", "category": "coding",
            "creatorName": "c", "version": 2, "installs": 0, "featured": false, "verified": true,
            "iconUrl": null, "updatedAt": "2026-01-01T00:00:00.000Z", "extra": 1
        })
    }

    #[test]
    fn the_query_follows_parse_marketplace_skill_query() {
        assert_eq!(parse_query(None).unwrap(), Map::new());
        assert_eq!(parse_query(Some(&json!([]))).unwrap_err().message, "Invalid marketplace query.");
        assert_eq!(parse_query(Some(&json!({"category": "x"}))).unwrap_err().message, "Unknown skill category.");
        assert_eq!(parse_query(Some(&json!({"verified": 1}))).unwrap_err().message, "Invalid skill source filter.");
        assert_eq!(parse_query(Some(&json!({"sort": "new"}))).unwrap_err().message, "Unknown skill sort order.");
        let query = parse_query(Some(&json!({"query": "q", "sort": "name", "verified": false, "limit": 5}))).unwrap();
        assert_eq!(crate::marketplace::contract::query_params(&query), "query=q&verified=false&sort=name&limit=5");
    }

    #[test]
    fn inputs_follow_app_inputs() {
        assert_eq!(parse_enablement(Some(&json!({"agentId": "a"}))).unwrap_err().message, "Invalid skill enablement.");
        assert_eq!(
            parse_enablement(Some(&json!({"enabled": 1}))).unwrap_err().message,
            "enabled must be a boolean."
        );
        assert_eq!(parse_installation(Some(&json!({"agentId": "a"}))).unwrap_err().message, "skillId is required.");
        let long = "s".repeat(257);
        assert_eq!(
            parse_removal(Some(&json!({"agentId": "a", "skillId": long}))).unwrap_err().message,
            "skillId is too long."
        );
        let submission = json!({"draftId": "d", "category": "coding"});
        assert_eq!(
            parse_submission(Some(&submission)).unwrap_err().message,
            "Choose a valid PNG, JPEG, or WebP image up to 512 KB."
        );
        let png = json!({"draftId": "d", "category": "coding", "icon": {"mimeType": "image/png", "bytes": [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]}});
        assert_eq!(parse_submission(Some(&png)).unwrap().icon.unwrap().bytes.len(), 8);
    }

    #[test]
    fn answers_move_verified_to_the_end() {
        let page = decode_page(&json!({"skills": [summary()], "nextCursor": null, "other": 1})).unwrap();
        let keys: Vec<&String> = page["skills"][0].as_object().unwrap().keys().collect();
        assert_eq!(keys.last().map(|key| key.as_str()), Some("verified"));
        assert_eq!(page.as_object().unwrap().len(), 2);
        assert!(decode_page(&json!({"skills": [{"id": 1}], "nextCursor": null})).is_err());
        assert!(decode_detail(&summary()).is_err());
        assert!(decode_install_receipt(&json!({"installed": true})).is_ok());
    }

    #[test]
    fn local_inputs_are_zod_errors() {
        let error = parse_read_local(Some(&json!({"skillId": "x"}))).unwrap_err().message;
        assert!(error.starts_with("[\n  {"), "{error}");
        let parsed = parse_install_local(Some(&json!({"revision": 1, "skillId": format!("local-skill-{}", "a".repeat(36)), "agentId": "a"}))).unwrap();
        assert_eq!(parsed.keys().collect::<Vec<_>>(), ["agentId", "skillId", "revision"]);
    }
}
