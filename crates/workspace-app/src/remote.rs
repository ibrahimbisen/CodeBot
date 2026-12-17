//! The folder channels for another server (the `remote` branches of `agent-folder-handlers.ts` and
//! `channel-folder-handlers.ts`): the server must have the capability, then the request goes to its team API as a
//! POST, and the answer must pass the contract's check (`remote-agent-decoding.ts`; a refused answer fails with
//! `error.remote.unsafeData`, `RemoteServers::request_decoded`).
use crate::inputs::{PATH_LIMIT, js_length};
use codebot_app_services::{AppServices, Decoder, RemoteRequestInit, ServiceError};
use serde_json::{Map, Value};

/// `AGENT_FOLDERS_CAPABILITY` and `AGENT_FOLDERS_ROUTES` (`team-protocol/agent-folders-v1.ts`).
pub const AGENT_FOLDERS_CAPABILITY: &str = "agent-folders-v1";
pub const AGENT_FOLDERS_READ: &str = "/v1/admin/agents/folders";
pub const AGENT_FOLDERS_ADD: &str = "/v1/admin/agents/folders/add";
pub const AGENT_FOLDERS_REMOVE: &str = "/v1/admin/agents/folders/remove";
pub const AGENT_FOLDERS_EXCLUDE: &str = "/v1/admin/agents/folders/exclude";
pub const AGENT_FOLDERS_INCLUDE: &str = "/v1/admin/agents/folders/include";
pub const AGENT_FOLDERS_BROWSE: &str = "/v1/admin/agents/folders/browse";
/// `AGENT_FOLDER_CREATE_CAPABILITY` and `AGENT_FOLDER_CREATE_ROUTE`.
pub const AGENT_FOLDER_CREATE_CAPABILITY: &str = "agent-folder-create-v1";
pub const AGENT_FOLDER_CREATE: &str = "/v1/admin/agents/folders/create";

/// `CHANNEL_FOLDERS_CAPABILITY` and `CHANNEL_FOLDERS_ROUTES` (`team-protocol/channel-folders-v1.ts`).
pub const CHANNEL_FOLDERS_CAPABILITY: &str = "channel-folders-v1";
pub const CHANNEL_FOLDERS_READ: &str = "/v1/admin/channels/folders";
pub const CHANNEL_FOLDERS_ADD: &str = "/v1/admin/channels/folders/add";
pub const CHANNEL_FOLDERS_REMOVE: &str = "/v1/admin/channels/folders/remove";
pub const CHANNEL_FOLDERS_BROWSE: &str = "/v1/admin/channels/folders/browse";

/// `AGENT_FOLDER_LIMIT`, `CHANNEL_FOLDER_LIMIT`, `AGENT_FOLDER_BROWSE_LIMIT`, `AGENT_FOLDER_VOLUME_LIMIT`.
pub const AGENT_FOLDER_LIMIT: usize = 32;
pub const CHANNEL_FOLDER_LIMIT: usize = 8;
pub const BROWSE_LIMIT: usize = 500;
pub const VOLUME_LIMIT: usize = 32;

const COVERAGE_REASONS: [&str; 4] = ["already-added", "in-workspace", "in-shared", "in-folder"];
const AGENT_FOLDER_REFUSALS: [&str; 3] = ["protected", "missing", "limit"];
const AGENT_EXCLUSION_REFUSALS: [&str; 4] = ["outside", "root", "missing", "limit"];
const CHANNEL_FOLDER_REFUSALS: [&str; 3] = ["protected", "missing", "limit"];

/// `remote(serverId, path, decoder, body)` of the handlers.
pub async fn request(
    services: &AppServices,
    server_id: &str,
    capability: &str,
    unsupported: &str,
    route: &str,
    body: Value,
    decode: Decoder,
) -> Result<Value, ServiceError> {
    let servers = services.servers();
    if !servers.supports_capability(server_id, capability).await {
        return Err(ServiceError::new(unsupported));
    }
    servers.request_decoded(server_id, route, RemoteRequestInit::post(body), decode).await
}

fn record(value: &Value) -> Option<&Map<String, Value>> {
    value.as_object()
}

fn bounded(value: Option<&Value>) -> bool {
    value.and_then(Value::as_str).is_some_and(|text| js_length(text) <= PATH_LIMIT)
}

fn one_of(value: Option<&Value>, names: &[&str]) -> bool {
    value.and_then(Value::as_str).is_some_and(|name| names.contains(&name))
}

fn list_of(value: Option<&Value>, limit: usize, each: impl Fn(&Value) -> bool) -> bool {
    value.and_then(Value::as_array).is_some_and(|items| items.len() <= limit && items.iter().all(each))
}

fn is_folder(value: &Value) -> bool {
    record(value)
        .is_some_and(|folder| bounded(folder.get("path")) && folder.get("found").is_some_and(Value::is_boolean))
}

fn folder_paths(value: Option<&Value>, limit: usize) -> bool {
    list_of(value, limit, |path| bounded(Some(path)))
}

/// `isAgentFolderList`.
pub fn is_agent_folder_list(value: &Value) -> bool {
    record(value).is_some_and(|list| {
        bounded(list.get("workspace"))
            && bounded(list.get("shared"))
            && list_of(list.get("folders"), AGENT_FOLDER_LIMIT, is_folder)
            && folder_paths(list.get("excluded"), AGENT_FOLDER_LIMIT)
    })
}

/// `isAgentFolderChange` (after `isDynamicRecord`).
pub fn is_agent_folder_change(value: &Value) -> bool {
    let Some(change) = record(value) else { return false };
    if !change.get("list").is_some_and(is_agent_folder_list) {
        return false;
    }
    let outcome = change.get("outcome").and_then(Value::as_str);
    if outcome == Some("cancelled") {
        return true;
    }
    if !bounded(change.get("path")) {
        return false;
    }
    match outcome {
        Some("added") => folder_paths(change.get("replaced"), AGENT_FOLDER_LIMIT),
        Some("replaced" | "removed") => true,
        Some("covered") => change.get("coverage").and_then(record).is_some_and(|coverage| {
            one_of(coverage.get("reason"), &COVERAGE_REASONS) && bounded(coverage.get("folder"))
        }),
        Some("refused") => one_of(change.get("refusal"), &AGENT_FOLDER_REFUSALS),
        _ => false,
    }
}

/// `isAgentExclusionChange` (after `isDynamicRecord`).
pub fn is_agent_exclusion_change(value: &Value) -> bool {
    let Some(change) = record(value) else { return false };
    if !change.get("list").is_some_and(is_agent_folder_list) {
        return false;
    }
    let outcome = change.get("outcome").and_then(Value::as_str);
    if outcome == Some("cancelled") {
        return true;
    }
    if !bounded(change.get("path")) {
        return false;
    }
    match outcome {
        Some("excluded") => folder_paths(change.get("replaced"), AGENT_FOLDER_LIMIT),
        Some("included") => true,
        Some("covered") => bounded(change.get("folder")),
        Some("refused") => one_of(change.get("refusal"), &AGENT_EXCLUSION_REFUSALS),
        _ => false,
    }
}

fn is_browse_entry(value: &Value) -> bool {
    record(value).is_some_and(|entry| bounded(entry.get("name")) && bounded(entry.get("path")))
}

/// `isAgentFolderBrowse`.
pub fn is_agent_folder_browse(value: &Value) -> bool {
    record(value).is_some_and(|browse| {
        bounded(browse.get("path"))
            && (browse.get("parentPath").is_some_and(Value::is_null) || bounded(browse.get("parentPath")))
            && list_of(browse.get("entries"), BROWSE_LIMIT, is_browse_entry)
            && browse.get("truncated").is_some_and(Value::is_boolean)
            && bounded(browse.get("home"))
            && list_of(browse.get("volumes"), VOLUME_LIMIT, is_browse_entry)
    })
}

/// `isChannelFolderList`.
pub fn is_channel_folder_list(value: &Value) -> bool {
    record(value).is_some_and(|list| list_of(list.get("folders"), CHANNEL_FOLDER_LIMIT, is_folder))
}

/// `isChannelFolderChange` (after `isDynamicRecord`).
pub fn is_channel_folder_change(value: &Value) -> bool {
    let Some(change) = record(value) else { return false };
    if !change.get("list").is_some_and(is_channel_folder_list) {
        return false;
    }
    let outcome = change.get("outcome").and_then(Value::as_str);
    if outcome == Some("cancelled") {
        return true;
    }
    if !bounded(change.get("path")) {
        return false;
    }
    match outcome {
        Some("added") => folder_paths(change.get("replaced"), CHANNEL_FOLDER_LIMIT),
        Some("removed") => true,
        Some("covered") => bounded(change.get("folder")),
        Some("refused") => one_of(change.get("refusal"), &CHANNEL_FOLDER_REFUSALS),
        _ => false,
    }
}

fn checked(value: &Value, check: fn(&Value) -> bool, label: &str) -> Result<Value, String> {
    if check(value) { Ok(value.clone()) } else { Err(format!("Invalid {label}.")) }
}

/// `decodeRemoteAgentFolderList`.
pub fn decode_agent_folder_list(value: &Value) -> Result<Value, String> {
    checked(value, is_agent_folder_list, "remote agent folders")
}

/// `decodeRemoteAgentFolderChange`.
pub fn decode_agent_folder_change(value: &Value) -> Result<Value, String> {
    checked(value, is_agent_folder_change, "remote agent folder change")
}

/// `decodeRemoteAgentExclusionChange`.
pub fn decode_agent_exclusion_change(value: &Value) -> Result<Value, String> {
    checked(value, is_agent_exclusion_change, "remote agent folder change")
}

/// `decodeRemoteAgentFolderBrowse`.
pub fn decode_agent_folder_browse(value: &Value) -> Result<Value, String> {
    checked(value, is_agent_folder_browse, "remote agent folder browse")
}

/// `decodeRemoteChannelFolderList`.
pub fn decode_channel_folder_list(value: &Value) -> Result<Value, String> {
    checked(value, is_channel_folder_list, "remote channel folders")
}

/// `decodeRemoteChannelFolderChange`.
pub fn decode_channel_folder_change(value: &Value) -> Result<Value, String> {
    checked(value, is_channel_folder_change, "remote channel folder change")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn list() -> Value {
        json!({ "workspace": "/w", "shared": "/s", "folders": [{ "path": "/p", "found": true }], "excluded": [] })
    }

    #[test]
    fn the_checks_of_the_contract() {
        assert!(is_agent_folder_list(&list()));
        assert!(!is_agent_folder_list(
            &json!({ "workspace": "/w", "shared": "/s", "folders": [{ "path": "/p" }], "excluded": [] })
        ));
        assert!(is_agent_folder_change(&json!({ "outcome": "cancelled", "list": list() })));
        assert!(is_agent_folder_change(
            &json!({ "outcome": "covered", "path": "/x", "coverage": { "reason": "in-shared", "folder": "/s" }, "list": list() })
        ));
        assert!(!is_agent_folder_change(
            &json!({ "outcome": "covered", "path": "/x", "coverage": { "reason": "nope", "folder": "/s" }, "list": list() })
        ));
        assert!(!is_agent_folder_change(
            &json!({ "outcome": "excluded", "path": "/x", "replaced": [], "list": list() })
        ));
        assert!(is_agent_exclusion_change(
            &json!({ "outcome": "excluded", "path": "/x", "replaced": [], "list": list() })
        ));
        assert!(is_agent_exclusion_change(
            &json!({ "outcome": "refused", "path": "/x", "refusal": "root", "list": list() })
        ));
        let browse =
            json!({ "path": "/", "parentPath": null, "entries": [], "truncated": false, "home": "/h", "volumes": [] });
        assert!(is_agent_folder_browse(&browse));
        let channel = json!({ "folders": [{ "path": "/p", "found": false }] });
        assert!(is_channel_folder_change(
            &json!({ "outcome": "added", "path": "/x", "replaced": [], "list": channel })
        ));
        assert!(!is_channel_folder_change(&json!({ "outcome": "replaced", "path": "/x", "list": channel })));
        assert_eq!(decode_channel_folder_list(&json!([])), Err("Invalid remote channel folders.".to_owned()));
    }
}
