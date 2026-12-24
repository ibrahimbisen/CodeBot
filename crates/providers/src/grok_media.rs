//! The picture and video tools of Grok (`src/backend/grok-media.ts`): a call of them shows as the generated file, not
//! as a tool step.
use codebot_runtime::js_text::{js_trim, utf16_head, utf16_len};
use serde_json::{Map, Value, json};

/// The longest text of a failure and of a resolution name, in UTF-16 units.
const ERROR_LIMIT: usize = 500;
const RESOLUTION_LIMIT: usize = 40;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Media {
    Image,
    Video,
}

fn string<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// `grokMediaToolKind(update)`: the tool name in `_meta`, else the title. A one-shot turn that makes a file may run
/// only these tools.
pub fn tool_kind(update: &Value) -> Option<Media> {
    let named = update.get("_meta").and_then(|meta| meta.get("x.ai/tool")).and_then(|tool| string(tool, "name"));
    match named.or_else(|| string(update, "title"))? {
        "image_gen" | "image_edit" => Some(Media::Image),
        "image_to_video" | "reference_to_video" => Some(Media::Video),
        _ => None,
    }
}

/// `grokMediaKind(update)`: Grok also names the kind in the input and the result of the call.
pub fn kind(update: &Value) -> Option<Media> {
    tool_kind(update).or_else(|| {
        ["rawOutput", "rawInput"].into_iter().filter_map(|key| update.get(key)).find_map(|value| {
            match string(value, "type").or_else(|| string(value, "variant"))? {
                "ImageGen" | "ImageEdit" => Some(Media::Image),
                "ImageToVideo" | "ReferenceToVideo" => Some(Media::Video),
                _ => None,
            }
        })
    })
}

fn aspect_ratio(value: &str) -> Option<&'static str> {
    match value {
        "1:1" => Some("square"),
        "16:9" | "3:2" | "4:3" => Some("landscape"),
        "9:16" | "2:3" | "3:4" => Some("portrait"),
        _ => None,
    }
}

fn content_text(content: Option<&Value>) -> Option<String> {
    let texts: Vec<&str> = content?
        .as_array()?
        .iter()
        .map(|block| block.get("content").filter(|inner| inner.is_object()).unwrap_or(block))
        .filter(|inner| string(inner, "type") == Some("text"))
        .filter_map(|inner| string(inner, "text"))
        .collect();
    let joined = texts.join("\n");
    Some(utf16_head(js_trim(&joined), ERROR_LIMIT)).filter(|shown| !shown.is_empty())
}

/// `grokMediaItem(kind, call, content)`: the item of the generated file for the tool item `call`. A completed call
/// without a file failed.
pub fn item(kind: Media, call: &Map<String, Value>, content: Option<&Value>) -> Value {
    let empty = json!({});
    let part = |key: &str| call.get(key).filter(|value| value.is_object()).unwrap_or(&empty);
    let (input, output) = (part("arguments"), part("result"));
    let path = string(output, "path").filter(|path| !path.is_empty());
    let status = match call.get("status").and_then(Value::as_str) {
        Some(status @ ("completed" | "failed")) => status,
        _ => "in_progress",
    };
    let missing = status == "failed" || (status == "completed" && path.is_none());
    let error = missing.then(|| content_text(content)).flatten();
    let mut item = Map::new();
    item.insert("id".into(), call.get("id").cloned().unwrap_or(Value::Null));
    item.insert("type".into(), json!(if kind == Media::Video { "videoGeneration" } else { "imageGeneration" }));
    item.insert("status".into(), json!(if error.is_some() { "failed" } else { status }));
    if let Some(prompt) = string(input, "prompt").filter(|prompt| !prompt.is_empty()) {
        item.insert("prompt".into(), json!(prompt));
    }
    if let Some(ratio) = string(input, "aspect_ratio").and_then(aspect_ratio) {
        item.insert("aspect_ratio".into(), json!(ratio));
    }
    if kind == Media::Video {
        if let Some(name) = string(input, "resolution_name").filter(|name| !name.is_empty() && utf16_len(name) <= RESOLUTION_LIMIT) {
            item.insert("resolution".into(), json!(name));
        }
        if let Some(duration) = input.get("duration").filter(|value| value.as_f64().is_some_and(|seconds| seconds > 0.0)) {
            item.insert("duration".into(), duration.clone());
        }
    }
    if let Some(path) = path {
        item.insert("saved_path".into(), json!(path));
    }
    if let Some(error) = error {
        item.insert("error".into(), json!(error));
    }
    Value::Object(item)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(fields: Value) -> Map<String, Value> {
        fields.as_object().cloned().unwrap()
    }

    #[test]
    fn the_media_tools_are_known_by_name_title_and_result() {
        let named = |name: &str| json!({ "title": "Image", "_meta": { "x.ai/tool": { "name": name } } });
        assert_eq!(kind(&named("image_edit")), Some(Media::Image));
        assert_eq!(kind(&named("reference_to_video")), Some(Media::Video));
        assert_eq!(kind(&named("read_file")), None);
        assert_eq!(kind(&json!({ "title": "image_to_video" })), Some(Media::Video));
        assert_eq!(kind(&json!({ "title": "Make a picture", "rawInput": { "variant": "ImageGen" } })), Some(Media::Image));
        let by_result = json!({ "title": "Video", "rawOutput": { "type": "ImageToVideo" } });
        assert_eq!((kind(&by_result), tool_kind(&by_result)), (Some(Media::Video), None));
        assert_eq!(kind(&json!({ "title": "ls" })), None);
    }

    #[test]
    fn a_call_shows_as_its_file_or_its_failure() {
        let started = call(json!({ "id": "t1", "type": "toolCall", "arguments": { "prompt": "An apple", "aspect_ratio": "1:1" } }));
        let shown = json!({ "id": "t1", "type": "imageGeneration", "status": "in_progress", "prompt": "An apple", "aspect_ratio": "square" });
        assert_eq!(item(Media::Image, &started, None), shown);
        let video = call(json!({
            "id": "t2", "status": "completed", "arguments": { "resolution_name": "720p", "duration": 6, "aspect_ratio": "7:1" },
            "result": { "path": "/files/1.mp4" },
        }));
        assert_eq!(
            item(Media::Video, &video, None),
            json!({ "id": "t2", "type": "videoGeneration", "status": "completed", "resolution": "720p", "duration": 6, "saved_path": "/files/1.mp4" })
        );
        let refused = call(json!({ "id": "t3", "status": "completed", "result": {} }));
        let words = json!([{ "type": "content", "content": { "type": "text", "text": " The request was refused. " } }]);
        assert_eq!(
            item(Media::Image, &refused, Some(&words)),
            json!({ "id": "t3", "type": "imageGeneration", "status": "failed", "error": "The request was refused." })
        );
    }
}
