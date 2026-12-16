use crate::js;
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

pub const IDENTIFIER_LIMIT: usize = 128;

pub fn require_string(value: Option<&Value>, field: &str, max_length: usize) -> Result<String, String> {
    let text = match value {
        Some(Value::String(text)) if !js::trim(text).is_empty() => text,
        _ => return Err(format!("{field} is required.")),
    };
    if js::length(text) > max_length {
        return Err(format!("{field} is too long."));
    }
    Ok(text.clone())
}

pub fn object(value: &Value, failure: &str) -> Result<serde_json::Map<String, Value>, String> {
    value.as_object().cloned().ok_or_else(|| failure.to_owned())
}

pub fn cloud_sync_connect(value: &Value) -> Result<String, String> {
    let input = object(value, "Invalid Cloud Sync connect input.")?;
    require_string(input.get("serverUrl"), "serverUrl", 2048)
}

const SHARE_INPUT: &str = "Invalid live page share input.";
static SHARE_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9]{1,20}$").expect("pattern"));

fn unsafe_text(path: &str) -> bool {
    path.chars().any(|character| character.is_control() || character == '\\')
}

fn share_path(input: &serde_json::Map<String, Value>) -> Result<String, String> {
    let path = require_string(input.get("path"), "path", 4096)?;
    let mut parts = path.split('/');
    let root = parts.next().unwrap_or_default();
    let safe = root.is_empty() && parts.all(|name| !name.is_empty() && name != "." && name != "..");
    if !safe || unsafe_text(&path) || !path.to_lowercase().ends_with(".live") {
        return Err("path must be the absolute path of a live page.".to_owned());
    }
    Ok(path)
}

fn share_id(input: &serde_json::Map<String, Value>) -> Result<String, String> {
    let id = require_string(input.get("shareId"), "shareId", IDENTIFIER_LIMIT)?;
    if !SHARE_ID.is_match(&id) {
        return Err("shareId must be a number.".to_owned());
    }
    Ok(id)
}

fn can_edit(input: &serde_json::Map<String, Value>) -> Result<bool, String> {
    input.get("canEdit").and_then(Value::as_bool).ok_or_else(|| "canEdit must be a boolean.".to_owned())
}

pub fn shares_input(value: &Value) -> Result<String, String> {
    share_path(&object(value, SHARE_INPUT)?)
}

pub fn people_input(value: &Value) -> Result<(String, String), String> {
    let input = object(value, SHARE_INPUT)?;
    let query = js::trim(&require_string(input.get("query"), "query", 100)?).to_owned();
    if js::length(&query) < 2 {
        return Err("query is too short.".to_owned());
    }
    Ok((share_path(&input)?, query))
}

pub struct ShareAdd {
    pub path: String,
    pub target: &'static str,
    pub id: String,
    pub can_edit: bool,
}

pub fn share_add_input(value: &Value) -> Result<ShareAdd, String> {
    let input = object(value, SHARE_INPUT)?;
    let target = match input.get("target").and_then(Value::as_str) {
        Some("user") => "user",
        Some("group") => "group",
        _ => return Err("target must be a user or a group.".to_owned()),
    };
    let path = share_path(&input)?;
    let id = require_string(input.get("id"), "id", 255)?;
    Ok(ShareAdd { path, target, id, can_edit: can_edit(&input)? })
}

pub fn share_change_input(value: &Value) -> Result<(String, String, bool), String> {
    let input = object(value, SHARE_INPUT)?;
    let path = share_path(&input)?;
    let id = share_id(&input)?;
    Ok((path, id, can_edit(&input)?))
}

pub fn share_remove_input(value: &Value) -> Result<(String, String), String> {
    let input = object(value, SHARE_INPUT)?;
    let path = share_path(&input)?;
    Ok((path, share_id(&input)?))
}

const MAX_PATH_LENGTH: usize = 4096;
const MAX_FILE_ID_LENGTH: usize = 200;
const MAX_VERSION_LENGTH: usize = 1024;
const MAX_COORDINATE: f64 = 100_000.0;

/// `decodeOpenInput` of `live-pages-handlers.ts`.
pub fn live_page_open_input(value: &Value) -> Result<String, String> {
    let input = object(value, "Invalid live page input.")?;
    require_string(input.get("path"), "path", MAX_PATH_LENGTH)
}

/// `decodeFoldersSave`: `{ text, etag }`, the text of the folders file (at most `MAX_FOLDERS_BYTES`) and the ETag
/// that it replaces (`null` for a new file).
pub fn live_page_folders_save(value: &Value) -> Result<(String, Option<String>), String> {
    let invalid = || "Invalid Live Pages folders.".to_owned();
    let input = object(value, "Invalid Live Pages folders.")?;
    let text = input.get("text").and_then(Value::as_str).filter(|text| text.len() <= crate::dav::MAX_FOLDERS_BYTES).ok_or_else(invalid)?;
    if !serde_json::from_str::<Value>(text).is_ok_and(|parsed| parsed.is_object()) {
        return Err(invalid());
    }
    let etag = match input.get("etag") {
        Some(Value::Null) => None,
        Some(Value::String(etag)) if js::length(etag) <= 512 => Some(etag.clone()),
        _ => return Err(invalid()),
    };
    Ok((text.to_owned(), etag))
}

/// `decodePreviewInput`.
pub fn live_page_preview_input(value: &Value) -> Result<crate::live::previews::PreviewInput, String> {
    let file_id = value
        .as_object()
        .and_then(|input| input.get("fileId"))
        .and_then(Value::as_str)
        .filter(|file_id| js::length(file_id) <= MAX_FILE_ID_LENGTH)
        .ok_or_else(|| "Invalid live page preview input.".to_owned())?;
    let input = object(value, "Invalid live page preview input.")?;
    Ok(crate::live::previews::PreviewInput {
        path: require_string(input.get("path"), "path", MAX_PATH_LENGTH)?,
        file_id: file_id.to_owned(),
        version: require_string(input.get("version"), "version", MAX_VERSION_LENGTH)?,
        retry: input.get("retry").and_then(Value::as_bool).unwrap_or(false),
    })
}

fn coordinate(value: Option<&Value>) -> Result<f64, String> {
    value
        .and_then(Value::as_f64)
        .filter(|number| number.is_finite() && number.abs() <= MAX_COORDINATE)
        .ok_or_else(|| "Invalid live page bounds.".to_owned())
}

/// `decodePlacement`: the bounds of the page, `None` to hide it.
pub fn live_page_placement(value: &Value) -> Result<Option<crate::live::host::Bounds>, String> {
    let input = object(value, "Invalid live page placement.")?;
    match input.get("bounds") {
        Some(Value::Null) => Ok(None),
        Some(Value::Object(bounds)) => Ok(Some(crate::live::host::Bounds {
            x: coordinate(bounds.get("x"))?,
            y: coordinate(bounds.get("y"))?,
            width: coordinate(bounds.get("width"))?,
            height: coordinate(bounds.get("height"))?,
        })),
        _ => Err("Invalid live page bounds.".to_owned()),
    }
}

#[cfg(test)]
mod live_page_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_live_page_inputs_are_decoded_like_the_handlers() {
        assert_eq!(live_page_open_input(&json!({ "path": "/a.live" })), Ok("/a.live".to_owned()));
        assert_eq!(live_page_open_input(&json!([])), Err("Invalid live page input.".to_owned()));
        assert_eq!(live_page_open_input(&json!({ "path": "  " })), Err("path is required.".to_owned()));
        assert_eq!(live_page_open_input(&json!({ "path": "x".repeat(4097) })), Err("path is too long.".to_owned()));
        let preview = live_page_preview_input(&json!({ "path": "/a.live", "fileId": "", "version": "v" })).unwrap();
        assert_eq!((preview.path.as_str(), preview.file_id.as_str(), preview.version.as_str()), ("/a.live", "", "v"));
        assert!(!preview.retry);
        assert!(live_page_preview_input(&json!({ "path": "/a.live", "fileId": "", "version": "v", "retry": true })).unwrap().retry);
        for bad in [json!({ "path": "/a", "version": "v" }), json!({ "path": "/a", "fileId": "x".repeat(201), "version": "v" }), json!(null)] {
            assert_eq!(live_page_preview_input(&bad).err(), Some("Invalid live page preview input.".to_owned()));
        }
        assert_eq!(live_page_preview_input(&json!({ "fileId": "1", "version": "v" })).err(), Some("path is required.".to_owned()));
        assert_eq!(live_page_placement(&json!({ "bounds": null })), Ok(None));
        let placed = live_page_placement(&json!({ "bounds": { "x": 1, "y": -2.5, "width": 100000, "height": 3 } })).unwrap().unwrap();
        assert_eq!((placed.x, placed.y, placed.width, placed.height), (1.0, -2.5, 100_000.0, 3.0));
        for bad in [json!({}), json!({ "bounds": [] }), json!({ "bounds": { "x": 1, "y": 1, "width": 100001, "height": 1 } }), json!({ "bounds": { "x": "1", "y": 1, "width": 1, "height": 1 } })] {
            assert_eq!(live_page_placement(&bad), Err("Invalid live page bounds.".to_owned()));
        }
        assert_eq!(live_page_placement(&json!("x")), Err("Invalid live page placement.".to_owned()));
    }
}
