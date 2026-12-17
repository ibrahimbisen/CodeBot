//! The payload decoders of these channels, with the rules and texts of the TypeScript ones (`agent-inputs.ts`,
//! `validation.ts`, `ipc-agent-folders.ts`, `ipc-channel-folders.ts`, `app-inputs.ts`). Lengths are JavaScript lengths
//! (UTF-16 code units). A missing field is JavaScript's `undefined`; JSON `null` is a value.
use crate::texts;
use codebot_app_services::ServiceError;
use serde_json::{Map, Value};

/// `INPUT_LIMITS.identifier`.
pub const IDENTIFIER_LIMIT: usize = 128;
/// `INPUT_LIMITS.path`.
pub const PATH_LIMIT: usize = 4_096;

/// The length of a JavaScript string.
pub fn js_length(text: &str) -> usize {
    text.encode_utf16().count()
}

/// The white space of `String.prototype.trim` (ECMAScript WhiteSpace and LineTerminator).
pub fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\u{9}' | '\u{a}' | '\u{b}' | '\u{c}' | '\u{d}' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}'
    )
}

fn invalid(text: &str) -> ServiceError {
    ServiceError::new(text)
}

/// `isDynamicRecord`: an object (not `null`, not an array).
fn record(value: &Value) -> Option<&Map<String, Value>> {
    value.as_object()
}

/// `isBoundedString(value, maximum)`.
fn bounded(value: Option<&Value>, maximum: usize) -> Option<&str> {
    value.and_then(Value::as_str).filter(|text| js_length(text) <= maximum)
}

/// `isIdentifier`: a string of 1 to 128.
fn identifier(value: Option<&Value>) -> Option<&str> {
    bounded(value, IDENTIFIER_LIMIT).filter(|text| !text.is_empty())
}

/// `requireString(value, field, maxLength)`: `<field> is required.` for a non-string or a blank one, then
/// `<field> is too long.`.
pub fn require_string(value: Option<&Value>, field: &str, maximum: usize) -> Result<String, ServiceError> {
    let text = value.and_then(Value::as_str).filter(|text| !text.trim_matches(is_js_space).is_empty());
    let Some(text) = text else {
        return Err(ServiceError::new(format!("{field} is required.")));
    };
    if js_length(text) > maximum {
        return Err(ServiceError::new(format!("{field} is too long.")));
    }
    Ok(text.to_owned())
}

/// `parseAgentRequest`: the `{ serverId, payload }` of a scoped channel. The payload may be missing (`None`).
pub fn agent_request(params: &Value) -> Result<(String, Option<&Value>), ServiceError> {
    let Some(request) = record(params) else {
        return Err(invalid(texts::INVALID_AGENT_REQUEST));
    };
    let server_id = require_string(request.get("serverId"), "serverId", IDENTIFIER_LIMIT)?;
    Ok((server_id, request.get("payload")))
}

/// `parseAgentId`.
pub fn agent_id(value: Option<&Value>) -> Result<String, ServiceError> {
    require_string(value, "agentId", IDENTIFIER_LIMIT)
}

/// `parseChannelId`.
pub fn channel_id(value: Option<&Value>) -> Result<String, ServiceError> {
    require_string(value, "channelId", IDENTIFIER_LIMIT)
}

/// `ChooseAgentFolderInput`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChooseAgentFolder {
    pub agent_id: String,
    pub replace: Option<String>,
}

/// `replace` of `parseChooseAgentFolderInput` and `parseAddAgentFolderInput`: absent, or a string up to 4096 (also
/// empty); anything else (`null` too) is refused.
fn replace_of(input: &Map<String, Value>) -> Result<Option<String>, ServiceError> {
    match input.get("replace") {
        None => Ok(None),
        Some(value) => match bounded(Some(value), PATH_LIMIT) {
            Some(text) => Ok(Some(text.to_owned())),
            None => Err(invalid(texts::INVALID_AGENT_FOLDER_INPUT)),
        },
    }
}

/// `parseChooseAgentFolderInput`.
pub fn choose_agent_folder(value: Option<&Value>) -> Result<ChooseAgentFolder, ServiceError> {
    let input = value.and_then(record).ok_or_else(|| invalid(texts::INVALID_AGENT_FOLDER_INPUT))?;
    let agent_id = identifier(input.get("agentId")).ok_or_else(|| invalid(texts::INVALID_AGENT_FOLDER_INPUT))?;
    Ok(ChooseAgentFolder { agent_id: agent_id.to_owned(), replace: replace_of(input)? })
}

/// `AgentFolderInput` (and `AddAgentFolderInput` with `replace`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentFolderInput {
    pub agent_id: String,
    pub path: String,
    pub replace: Option<String>,
}

impl AgentFolderInput {
    /// The input as the TypeScript decoder returns it (the body of the remote request): `{ agentId, path }`, then
    /// `replace` when there is one.
    pub fn to_value(&self) -> Value {
        let mut body = Map::new();
        body.insert("agentId".into(), Value::from(self.agent_id.clone()));
        body.insert("path".into(), Value::from(self.path.clone()));
        if let Some(replace) = &self.replace {
            body.insert("replace".into(), Value::from(replace.clone()));
        }
        Value::Object(body)
    }
}

/// `parseAgentFolderInput`.
pub fn agent_folder(value: Option<&Value>) -> Result<AgentFolderInput, ServiceError> {
    let refused = || invalid(texts::INVALID_AGENT_FOLDER_INPUT);
    let input = value.and_then(record).ok_or_else(refused)?;
    let agent_id = identifier(input.get("agentId")).ok_or_else(refused)?;
    let path = bounded(input.get("path"), PATH_LIMIT).ok_or_else(refused)?;
    if path.is_empty() {
        return Err(refused());
    }
    Ok(AgentFolderInput { agent_id: agent_id.to_owned(), path: path.to_owned(), replace: None })
}

/// `HOST_FOLDER_NAME_LIMIT`.
pub const FOLDER_NAME_LIMIT: usize = 255;

/// `CreateHostFolderInput`: the folder that gets the new folder, and the name of the new folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateHostFolder {
    pub agent_id: String,
    pub path: String,
    pub name: String,
}

/// `parseCreateHostFolderInput`.
pub fn create_host_folder(value: Option<&Value>) -> Result<CreateHostFolder, ServiceError> {
    let AgentFolderInput { agent_id, path, .. } = agent_folder(value)?;
    let name = bounded(value.and_then(|input| input.get("name")), FOLDER_NAME_LIMIT)
        .ok_or_else(|| invalid(texts::INVALID_AGENT_FOLDER_INPUT))?;
    Ok(CreateHostFolder { agent_id, path, name: name.to_owned() })
}

/// `parseAddAgentFolderInput`.
pub fn add_agent_folder(value: Option<&Value>) -> Result<AgentFolderInput, ServiceError> {
    let mut input = agent_folder(value)?;
    if let Some(record) = value.and_then(record) {
        input.replace = replace_of(record)?;
    }
    Ok(input)
}

/// `BrowseAgentFoldersInput` and `BrowseChannelFoldersInput`: the owner id and the folder (`null`: the home folder).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowseInput {
    pub id: String,
    pub path: Option<String>,
}

fn browse(value: Option<&Value>, id_field: &str, text: &str) -> Result<BrowseInput, ServiceError> {
    let refused = || invalid(text);
    let input = value.and_then(record).ok_or_else(refused)?;
    let id = identifier(input.get(id_field)).ok_or_else(refused)?;
    let path = match input.get("path") {
        Some(Value::Null) => None,
        other => match bounded(other, PATH_LIMIT) {
            Some(path) if !path.is_empty() => Some(path.to_owned()),
            _ => return Err(refused()),
        },
    };
    Ok(BrowseInput { id: id.to_owned(), path })
}

/// `parseBrowseAgentFoldersInput`.
pub fn browse_agent_folders(value: Option<&Value>) -> Result<BrowseInput, ServiceError> {
    browse(value, "agentId", texts::INVALID_AGENT_FOLDER_INPUT)
}

/// `parseBrowseChannelFoldersInput`.
pub fn browse_channel_folders(value: Option<&Value>) -> Result<BrowseInput, ServiceError> {
    browse(value, "channelId", texts::INVALID_CHANNEL_FOLDER_INPUT)
}

/// `ChannelFolderInput`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelFolderInput {
    pub channel_id: String,
    pub path: String,
}

/// `parseChannelFolderInput`.
pub fn channel_folder(value: Option<&Value>) -> Result<ChannelFolderInput, ServiceError> {
    let refused = || invalid(texts::INVALID_CHANNEL_FOLDER_INPUT);
    let input = value.and_then(record).ok_or_else(refused)?;
    let channel_id = identifier(input.get("channelId")).ok_or_else(refused)?;
    let path = bounded(input.get("path"), PATH_LIMIT).filter(|path| !path.is_empty()).ok_or_else(refused)?;
    Ok(ChannelFolderInput { channel_id: channel_id.to_owned(), path: path.to_owned() })
}

/// `MAC_AUTOMATION_TARGETS` (`packages/contracts/src/ipc-app-auth.ts`).
pub const MAC_AUTOMATION_TARGETS: [&str; 7] =
    ["calendar", "contacts", "mail", "notes", "reminders", "messages", "safari"];

/// `parseMacAutomationTargets`: an array of known targets, each once, in the order of their first place.
pub fn mac_automation_targets(value: Option<&Value>) -> Result<Vec<String>, ServiceError> {
    let refused = || invalid(texts::UNKNOWN_APPLE_APP);
    let list = value.and_then(Value::as_array).ok_or_else(refused)?;
    let mut targets: Vec<String> = Vec::with_capacity(list.len());
    for item in list {
        let target = item.as_str().filter(|text| MAC_AUTOMATION_TARGETS.contains(text)).ok_or_else(refused)?;
        if !targets.iter().any(|known| known == target) {
            targets.push(target.to_owned());
        }
    }
    Ok(targets)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn message<T: std::fmt::Debug>(result: Result<T, ServiceError>) -> String {
        result.expect_err("refused").message
    }

    #[test]
    fn require_string_trims_like_javascript() {
        assert_eq!(message(agent_id(Some(&json!("\u{feff}\u{2028} ")))), "agentId is required.");
        assert_eq!(agent_id(Some(&json!("\u{85}"))).unwrap(), "\u{85}");
        assert_eq!(message(agent_id(None)), "agentId is required.");
        assert_eq!(message(channel_id(Some(&json!(5)))), "channelId is required.");
        assert_eq!(message(agent_id(Some(&json!("😀".repeat(65))))), "agentId is too long.");
        assert!(agent_id(Some(&json!("😀".repeat(64)))).is_ok());
    }

    #[test]
    fn scoped_requests() {
        assert_eq!(message(agent_request(&json!([]))), texts::INVALID_AGENT_REQUEST);
        assert_eq!(message(agent_request(&json!(null))), texts::INVALID_AGENT_REQUEST);
        assert_eq!(message(agent_request(&json!({ "serverId": " " }))), "serverId is required.");
        let params = json!({ "serverId": "local" });
        assert_eq!(agent_request(&params).unwrap(), ("local".to_owned(), None));
    }

    #[test]
    fn agent_folder_inputs() {
        let bad = texts::INVALID_AGENT_FOLDER_INPUT;
        assert_eq!(message(choose_agent_folder(Some(&json!({ "agentId": "" })))), bad);
        assert_eq!(message(choose_agent_folder(Some(&json!({ "agentId": "a", "replace": null })))), bad);
        let choose = choose_agent_folder(Some(&json!({ "agentId": "a", "replace": "" }))).unwrap();
        assert_eq!(choose.replace.as_deref(), Some(""));
        assert_eq!(message(agent_folder(Some(&json!({ "agentId": "a", "path": "" })))), bad);
        assert_eq!(message(add_agent_folder(Some(&json!({ "agentId": "a", "path": "/x", "replace": 1 })))), bad);
        let add = add_agent_folder(Some(&json!({ "agentId": "a", "path": "/x", "replace": "/y" }))).unwrap();
        assert_eq!(add.to_value(), json!({ "agentId": "a", "path": "/x", "replace": "/y" }));
        assert_eq!(message(browse_agent_folders(Some(&json!({ "agentId": "a" })))), bad);
        assert_eq!(browse_agent_folders(Some(&json!({ "agentId": "a", "path": null }))).unwrap().path, None);
        assert_eq!(
            message(browse_channel_folders(Some(&json!({ "channelId": "c", "path": "" })))),
            texts::INVALID_CHANNEL_FOLDER_INPUT
        );
        assert_eq!(
            message(channel_folder(Some(&json!({ "channelId": "c", "path": "x".repeat(4097) })))),
            texts::INVALID_CHANNEL_FOLDER_INPUT
        );
    }

    #[test]
    fn mac_targets_keep_the_first_order() {
        let targets = mac_automation_targets(Some(&json!(["mail", "notes", "mail", "safari"]))).unwrap();
        assert_eq!(targets, ["mail", "notes", "safari"]);
        assert_eq!(message(mac_automation_targets(Some(&json!(["mail", "finder"])))), texts::UNKNOWN_APPLE_APP);
        assert_eq!(message(mac_automation_targets(Some(&json!("mail")))), texts::UNKNOWN_APPLE_APP);
        assert!(mac_automation_targets(Some(&json!([]))).unwrap().is_empty());
    }
}
