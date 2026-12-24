//! `ImageGenRuntime` of the agent service (`src/backend/agent/image-gen-runtime.ts`, with the helpers of
//! `image-generation.ts` and `image-size.ts`): the image and video generation items of a turn become conversation
//! messages, and a finished image or video is kept as a generated attachment of the mailbox.
//!
//! `handleItem` changes the message at once (as the TypeScript fiber that starts at once); the store of the file runs
//! in a task on the agent thread, and `waitForOperations` waits for the tasks of a turn.
//!
//! Owner: RT-WIRE3.
use crate::host::AgentHost;
use crate::mailbox::Io;
use crate::mailbox::files::GeneratedInput;
use codebot_runtime::turn_lifecycle::util::{messages_mut, new_assistant_message};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use tokio::sync::watch;
use unicode_normalization::UnicodeNormalization;

/// `ATTACHMENT_LIMITS.fileBytes`.
const FILE_BYTES: usize = 100 * 1024 * 1024;
/// `HEADER_BYTES` of `image-size.ts`.
const HEADER_BYTES: usize = 256 * 1024;
const VIDEO_NAME_WORDS: usize = 6;
const VIDEO_NAME_LENGTH: usize = 48;

/// `GeneratedMediaKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Image,
    Video,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Kind::Image => "image",
            Kind::Video => "video",
        }
    }

    /// The key of the message's media info (`imageGeneration` or `videoGeneration`).
    fn info_key(self) -> &'static str {
        match self {
            Kind::Image => "imageGeneration",
            Kind::Video => "videoGeneration",
        }
    }

    /// `generationInterruptedText(kind)`.
    fn interrupted_text(self) -> &'static str {
        match self {
            Kind::Image => "Image generation was interrupted.",
            Kind::Video => "Video generation was interrupted.",
        }
    }

    fn failed_text(self) -> &'static str {
        match self {
            Kind::Image => "Image generation failed.",
            Kind::Video => "Video generation failed.",
        }
    }

    fn no_file_text(self) -> &'static str {
        match self {
            Kind::Image => "Image generation did not return an image.",
            Kind::Video => "Video generation did not return a video.",
        }
    }
}

/// `getString(record, key)`.
fn get_string<'a>(record: &'a Value, key: &str) -> Option<&'a str> {
    record.as_object()?.get(key)?.as_str()
}

/// A value that is not `null` or `undefined` (the left side of `??`).
fn present(value: Option<&Value>) -> Option<&Value> {
    value.filter(|value| !value.is_null())
}

/// `generatedMediaKind(item)`.
pub fn media_kind(item: &Value) -> Option<Kind> {
    match item.get("type").and_then(Value::as_str) {
        Some("image_generation_call" | "imageGeneration") => Some(Kind::Image),
        Some("videoGeneration") => Some(Kind::Video),
        _ => None,
    }
}

/// `imageGenerationAspectRatio(item)`: `item.aspectRatio ?? item.aspect_ratio`, when it is a known ratio.
fn item_aspect_ratio(item: &Value) -> Option<&str> {
    let value = present(item.get("aspectRatio")).or_else(|| item.get("aspect_ratio"))?;
    value.as_str().filter(|ratio| matches!(*ratio, "square" | "portrait" | "landscape"))
}

/// `imageGenerationUsageLimited(item)`.
pub fn usage_limited(item: &Value) -> bool {
    item.get("failure").and_then(|failure| get_string(failure, "type")) == Some("usageLimitExceeded")
}

/// `imageGenerationFailure(item)`.
pub fn item_failure(item: &Value) -> Option<String> {
    let failure = item.get("failure").filter(|failure| failure.is_object());
    failure
        .and_then(|failure| get_string(failure, "message"))
        .or_else(|| get_string(item, "error"))
        .or_else(|| get_string(item, "failure"))
        .map(str::to_string)
}

/// `generatedMediaInfo(message)`: the kind of a media message that has its info object.
fn media_of(message: &Map<String, Value>) -> Option<Kind> {
    let truthy = |key: &str| message.get(key).is_some_and(|info| info.is_object() || info.is_array());
    match message.get("itemType").and_then(Value::as_str) {
        Some("image_generation") if truthy("imageGeneration") => Some(Kind::Image),
        Some("video_generation") if truthy("videoGeneration") => Some(Kind::Video),
        _ => None,
    }
}

/// `info.error ??= text`.
fn default_error(info: &mut Value, text: &str) {
    if let Some(info) = info.as_object_mut()
        && present(info.get("error")).is_none()
    {
        info.insert("error".into(), json!(text));
    }
}

/// `generatedImageName(savedPath)`.
pub fn generated_image_name(saved_path: &str) -> String {
    static EXTENSION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\.(png|jpe?g|webp|gif|avif)$").unwrap());
    let extension = EXTENSION.captures(saved_path).map_or_else(|| "png".to_string(), |c| c[1].to_lowercase());
    format!("generated-image.{extension}")
}

/// The first `units` UTF-16 code units of `text` (`String.prototype.slice(0, units)`; a split pair is left out).
fn utf16_head(text: &str, units: usize) -> &str {
    let mut used = 0;
    for (at, character) in text.char_indices() {
        used += character.len_utf16();
        if used > units {
            return &text[..at];
        }
    }
    text
}

/// `generatedVideoName(savedPath, prompt)`: the first words of the prompt.
pub fn generated_video_name(saved_path: &str, prompt: Option<&str>) -> String {
    static EXTENSION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\.(mp4|webm|mov)$").unwrap());
    static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\p{L}\p{M}\p{N}]+").unwrap());
    let extension = EXTENSION.captures(saved_path).map_or_else(|| "mp4".to_string(), |c| c[1].to_lowercase());
    let text: String = prompt.unwrap_or_default().nfkc().collect::<String>().to_lowercase();
    let words: Vec<&str> = WORD.find_iter(&text).take(VIDEO_NAME_WORDS).map(|word| word.as_str()).collect();
    let joined = words.join("-");
    let stem = utf16_head(&joined, VIDEO_NAME_LENGTH).trim_end_matches('-');
    format!("{}.{extension}", if stem.is_empty() { "generated-video" } else { stem })
}

/// The base64 value of one character (`None`: not base64).
fn base64_value(byte: u8) -> Option<u32> {
    match byte {
        b'A'..=b'Z' => Some(u32::from(byte - b'A')),
        b'a'..=b'z' => Some(u32::from(byte - b'a') + 26),
        b'0'..=b'9' => Some(u32::from(byte - b'0') + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// `Buffer.from(payload, "base64")` of a checked payload: the padding is optional, an unfinished last character is
/// dropped and the unused low bits are ignored, as Node does.
fn node_base64(payload: &str) -> Vec<u8> {
    let digits: Vec<u32> = payload.bytes().filter_map(base64_value).collect();
    let mut bytes = Vec::with_capacity(digits.len() * 3 / 4);
    for group in digits.chunks(4) {
        let mut bits = 0u32;
        for (at, digit) in group.iter().enumerate() {
            bits |= digit << (18 - 6 * at);
        }
        let take = match group.len() {
            4 => 3,
            3 => 2,
            2 => 1,
            _ => 0,
        };
        bytes.extend_from_slice(&bits.to_be_bytes()[1..1 + take]);
    }
    bytes
}

/// `decodeGeneratedImage(value)`: the bytes of a base64 image or `data:` URL.
pub fn decode_generated_image(value: &str) -> Result<Vec<u8>, String> {
    static DATA_URL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)^data:[^,]+,(.*)$").unwrap());
    static BASE64: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9+/]*={0,2}$").unwrap());
    let payload = DATA_URL.captures(value).and_then(|c| c.get(1)).map_or(value, |m| m.as_str());
    let max_encoded = (FILE_BYTES * 4).div_ceil(3) + 8;
    let length = payload.encode_utf16().count();
    if length > max_encoded || length % 4 == 1 {
        return Err("Generated image exceeds the 100 MB limit.".into());
    }
    if !BASE64.is_match(payload) {
        return Err("Generated image data is invalid.".into());
    }
    let bytes = node_base64(payload);
    if bytes.is_empty() || bytes.len() > FILE_BYTES {
        return Err("Generated image data is invalid or too large.".into());
    }
    Ok(bytes)
}

/// `ImageSize`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageSize {
    pub width: u32,
    pub height: u32,
}

impl ImageSize {
    /// `imagePixelSizeText(size)`.
    pub fn text(self) -> String {
        format!("{} \u{d7} {}", self.width, self.height)
    }

    /// `imageAspectRatioOf(size)`.
    pub fn aspect_ratio(self) -> &'static str {
        let ratio = f64::from(self.width) / f64::from(self.height);
        if ratio > 1.05 {
            "landscape"
        } else if ratio < 1.0 / 1.05 {
            "portrait"
        } else {
            "square"
        }
    }
}

fn u16_be(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from(u16::from_be_bytes(data.get(at..at + 2)?.try_into().ok()?)))
}

fn u16_le(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from(u16::from_le_bytes(data.get(at..at + 2)?.try_into().ok()?)))
}

fn u24_le(data: &[u8], at: usize) -> Option<u32> {
    let bytes = data.get(at..at + 3)?;
    Some(u32::from(bytes[0]) | (u32::from(bytes[1]) << 8) | (u32::from(bytes[2]) << 16))
}

fn u32_be(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

fn u32_le(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

fn webp_size(data: &[u8]) -> Option<ImageSize> {
    match data.get(12..16)? {
        b"VP8 " => Some(ImageSize { width: u16_le(data, 26)? & 0x3fff, height: u16_le(data, 28)? & 0x3fff }),
        b"VP8L" => {
            let bits = u32_le(data, 21)?;
            Some(ImageSize { width: (bits & 0x3fff) + 1, height: ((bits >> 14) & 0x3fff) + 1 })
        }
        b"VP8X" => Some(ImageSize { width: u24_le(data, 24)? + 1, height: u24_le(data, 27)? + 1 }),
        _ => None,
    }
}

fn jpeg_size(data: &[u8]) -> Option<ImageSize> {
    let mut offset = 2;
    while offset + 9 <= data.len() {
        if data[offset] != 0xff {
            return None;
        }
        let marker = data[offset + 1];
        if marker == 0xff {
            offset += 1;
        } else if marker == 0x01 || (0xd0..=0xd8).contains(&marker) {
            offset += 2;
        } else if (0xc0..=0xcf).contains(&marker) && !matches!(marker, 0xc4 | 0xc8 | 0xcc) {
            return Some(ImageSize { width: u16_be(data, offset + 7)?, height: u16_be(data, offset + 5)? });
        } else {
            offset += 2 + u16_be(data, offset + 2)? as usize;
        }
    }
    None
}

/// `imageSizeOfBytes(bytes)`: the size in the header of a PNG, WebP or JPEG image.
pub fn image_size_of_bytes(bytes: &[u8]) -> Option<ImageSize> {
    let data = &bytes[..bytes.len().min(HEADER_BYTES)];
    let size = if data.len() >= 24 && u32_be(data, 0) == Some(0x8950_4e47) && &data[12..16] == b"IHDR" {
        Some(ImageSize { width: u32_be(data, 16)?, height: u32_be(data, 20)? })
    } else if data.len() >= 30 && &data[0..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        webp_size(data)
    } else if data.len() >= 4 && data[0] == 0xff && data[1] == 0xd8 {
        jpeg_size(data)
    } else {
        None
    };
    size.filter(|size| size.width > 0 && size.height > 0)
}

/// `imageSize(path)`: `None` when the file cannot be read or has no known header.
async fn image_size(path: String) -> Option<ImageSize> {
    let read = tokio::task::spawn_blocking(move || -> std::io::Result<Vec<u8>> {
        use std::io::Read;
        let mut header = Vec::with_capacity(HEADER_BYTES);
        std::fs::File::open(path)?.take(HEADER_BYTES as u64).read_to_end(&mut header)?;
        Ok(header)
    });
    let header = read.await.ok()?.ok()?;
    image_size_of_bytes(&header)
}

/// The item's id as a template literal writes it (`${item.id}`).
fn key_text(value: Option<&Value>) -> String {
    match value {
        None => "undefined".into(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Object(_)) => "[object Object]".into(),
        Some(Value::Array(items)) => items.iter().map(|item| key_text(Some(item))).collect::<Vec<_>>().join(","),
        Some(other) => other.to_string(),
    }
}

/// What `#applyItem` does after the first change of the message.
#[derive(Debug, PartialEq)]
enum Next {
    /// The item is not complete, or the turn was interrupted.
    Done,
    /// The provider reports a failure: the message fails with this error.
    Failed(String),
    /// The file is kept as an attachment.
    Store { saved_path: Option<String>, result: Option<String>, prompt: Option<String> },
}

/// The first part of `#applyItem` on the live snapshot: the message of the item, its media info and status.
#[allow(clippy::too_many_arguments, reason = "the arguments of `#applyItem`, in its order")]
fn apply_to_snapshot(
    snapshot: &mut Value,
    kind: Kind,
    item_id: &str,
    turn_id: &str,
    item: &Value,
    completed: bool,
    interrupted: bool,
    now: &str,
) -> Next {
    if !snapshot.is_object() {
        return Next::Done;
    }
    let messages = messages_mut(snapshot);
    let index = match messages.iter().position(|message| message.get("id").and_then(Value::as_str) == Some(item_id)) {
        Some(index) => index,
        None => {
            messages.push(new_assistant_message(item_id, turn_id, now));
            messages.len() - 1
        }
    };
    let Some(message) = messages[index].as_object_mut() else { return Next::Done };

    let previous = (media_of(message) == Some(kind))
        .then(|| present(message.get("imageGeneration")).or_else(|| message.get("videoGeneration")).cloned())
        .flatten();
    let previous_field = |key: &str| previous.as_ref().and_then(|previous| present(previous.get(key))).cloned();
    let prompt = get_string(item, "revisedPrompt")
        .or_else(|| get_string(item, "revised_prompt"))
        .or_else(|| get_string(item, "prompt"))
        .map(|prompt| json!(prompt))
        .or_else(|| previous_field("prompt"));
    let aspect_ratio = item_aspect_ratio(item).map(|ratio| json!(ratio)).or_else(|| previous_field("aspectRatio")).unwrap_or_else(
        || json!(if kind == Kind::Video { "landscape" } else { "square" }),
    );
    let provider_status = get_string(item, "status");
    let failure = item_failure(item);
    let failure_shown = failure.as_deref().filter(|failure| !failure.is_empty());

    message.insert("text".into(), json!(""));
    let mut info = Map::new();
    if let Some(prompt) = &prompt {
        info.insert("prompt".into(), prompt.clone());
    }
    match kind {
        Kind::Video => {
            let stored = message.get("videoGeneration");
            let resolution =
                get_string(item, "resolution").map(|text| json!(text)).or_else(|| stored.and_then(|v| v.get("resolution")).cloned());
            let duration = item
                .get("duration")
                .filter(|duration| duration.as_f64().is_some_and(|duration| duration > 0.0))
                .cloned()
                .or_else(|| stored.and_then(|v| v.get("durationSeconds")).cloned());
            message.insert("itemType".into(), json!("video_generation"));
            message.shift_remove("imageGeneration");
            info.insert("aspectRatio".into(), aspect_ratio);
            if let Some(duration) = duration {
                info.insert("durationSeconds".into(), duration);
            }
            if let Some(resolution) = resolution {
                info.insert("resolution".into(), resolution);
            }
        }
        Kind::Image => {
            let stored = message.get("imageGeneration").and_then(|v| present(v.get("resolution"))).cloned();
            let resolution = get_string(item, "resolution")
                .or_else(|| get_string(item, "size"))
                .map(|text| json!(text))
                .or(stored)
                .unwrap_or_else(|| json!(""));
            message.insert("itemType".into(), json!("image_generation"));
            message.shift_remove("videoGeneration");
            info.insert("resolution".into(), resolution);
            info.insert("aspectRatio".into(), aspect_ratio);
        }
    }
    if let Some(failure) = failure_shown {
        info.insert("error".into(), json!(failure));
    }
    let status = if interrupted {
        "interrupted"
    } else if completed {
        "completed"
    } else {
        "streaming"
    };
    let mut info = Value::Object(info);
    if interrupted {
        default_error(&mut info, kind.interrupted_text());
    }
    message.insert(kind.info_key().into(), info);
    message.insert("status".into(), json!(status));

    if !completed || interrupted {
        return Next::Done;
    }
    if provider_status == Some("failed") || failure_shown.is_some() {
        return Next::Failed(failure.unwrap_or_else(|| kind.failed_text().to_string()));
    }
    Next::Store {
        saved_path: get_string(item, "saved_path").filter(|path| !path.is_empty()).map(str::to_string),
        result: (kind == Kind::Image)
            .then(|| get_string(item, "result").filter(|result| !result.is_empty()).map(str::to_string))
            .flatten(),
        prompt: prompt.as_ref().and_then(Value::as_str).map(str::to_string),
    }
}

/// Changes the media message `item_id` of the live snapshot and sends the conversation (`emitConversation`) when
/// `change` changed it. Nothing happens when the message is gone or is no media message.
fn change_message(
    host: &Arc<AgentHost>,
    agent_id: &str,
    thread_id: &str,
    item_id: &str,
    change: impl FnOnce(&mut Map<String, Value>, Kind),
) -> Result<(), String> {
    host.conversation()
        .with(host, |runtime| {
            runtime.ensure_snapshot(agent_id, Some(thread_id))?;
            let target = crate::conversation::live_target(runtime, agent_id, Some(thread_id));
            let changed = runtime.edit_snapshot(&target, |snapshot| {
                let Some(messages) = snapshot.get_mut("messages").and_then(Value::as_array_mut) else { return false };
                let Some(message) = messages
                    .iter_mut()
                    .filter_map(Value::as_object_mut)
                    .find(|message| message.get("id").and_then(Value::as_str) == Some(item_id))
                else {
                    return false;
                };
                let Some(kind) = media_of(message) else { return false };
                change(message, kind);
                true
            });
            if changed == Some(true) { runtime.emit_conversation(&target, None, None) } else { Ok(()) }
        })
        .and_then(|result| result)
}

/// `mailbox.storeGeneratedAttachment(input)`: the attachment summary, or the message of the failure.
async fn store_generated(host: &Arc<AgentHost>, input: GeneratedInput) -> Result<Value, String> {
    host.mailbox().store_generated_attachment(input, Io::Spawn).await.map_err(|error| error.message)
}

/// The file of a finished item, kept by the second part of `#applyItem`.
struct Store {
    kind: Kind,
    agent_id: String,
    thread_id: String,
    item_id: String,
    saved_path: Option<String>,
    result: Option<String>,
    prompt: Option<String>,
    interrupted: Arc<AtomicBool>,
}

impl Store {
    /// `storeBytes`: the image of `result`.
    async fn store_bytes(&self, host: &Arc<AgentHost>) -> Result<(Value, Option<ImageSize>), String> {
        let Some(result) = &self.result else { return Err(self.kind.no_file_text().into()) };
        let bytes = decode_generated_image(result)?;
        let size = image_size_of_bytes(&bytes);
        let input = GeneratedInput {
            bytes: Some(bytes),
            name: Some("generated-image.png".into()),
            mime_type: Some("image/png".into()),
            owner_agent_id: Some(self.agent_id.clone()),
            owner_thread_id: Some(Some(self.thread_id.clone())),
            ..GeneratedInput::default()
        };
        Ok((store_generated(host, input).await?, size))
    }

    /// The attachment of the file the provider saved, else of the returned image.
    async fn attachment(&self, host: &Arc<AgentHost>) -> Result<(Value, Option<ImageSize>), String> {
        let Some(saved_path) = &self.saved_path else { return self.store_bytes(host).await };
        let name = match self.kind {
            Kind::Video => generated_video_name(saved_path, self.prompt.as_deref()),
            Kind::Image => generated_image_name(saved_path),
        };
        let input = GeneratedInput {
            source_path: Some(saved_path.clone()),
            kind: Some(self.kind.as_str().to_string()),
            name: Some(name),
            owner_agent_id: Some(self.agent_id.clone()),
            owner_thread_id: Some(Some(self.thread_id.clone())),
            ..GeneratedInput::default()
        };
        match store_generated(host, input).await {
            Ok(attachment) => {
                let size = if self.kind == Kind::Image { image_size(saved_path.clone()).await } else { None };
                Ok((attachment, size))
            }
            Err(error) if self.result.is_none() => Err(error),
            Err(_) => self.store_bytes(host).await,
        }
    }

    async fn run(self, host: Arc<AgentHost>) {
        let kept = self.attachment(&host).await;
        let interrupted = self.interrupted.load(Ordering::SeqCst);
        let kind = self.kind;
        let changed = match kept {
            Ok(_) if interrupted => change_message(&host, &self.agent_id, &self.thread_id, &self.item_id, |message, media| {
                message.insert("status".into(), json!("interrupted"));
                if let Some(info) = message.get_mut(media.info_key()) {
                    default_error(info, kind.interrupted_text());
                }
            }),
            Ok((attachment, size)) => change_message(&host, &self.agent_id, &self.thread_id, &self.item_id, |message, media| {
                message.insert("attachments".into(), json!([attachment]));
                message.insert("status".into(), json!("completed"));
                if let Some(info) = message.get_mut(media.info_key()).and_then(Value::as_object_mut) {
                    info.shift_remove("error");
                }
                if let Some(size) = size
                    && let Some(image) = message.get_mut("imageGeneration").filter(|image| image.is_object())
                {
                    image["resolution"] = json!(size.text());
                    image["aspectRatio"] = json!(size.aspect_ratio());
                }
            }),
            Err(error) => change_message(&host, &self.agent_id, &self.thread_id, &self.item_id, |message, media| {
                message.insert("status".into(), json!("failed"));
                if let Some(info) = message.get_mut(media.info_key()).and_then(Value::as_object_mut) {
                    info.insert("error".into(), json!(error));
                }
            }),
        };
        if let Err(error) = changed {
            tracing::warn!(%error, item = self.item_id, "The generated media message could not be changed.");
        }
    }
}

/// `ImageGenerationOperation`: shared with its task, which reads `interrupted` when the file is kept.
struct Operation {
    interrupted: Arc<AtomicBool>,
    /// `true` when the task ended (`fiber`).
    done: Option<watch::Receiver<bool>>,
}

#[derive(Default)]
struct State {
    operations: HashMap<String, Operation>,
    interrupted_turns: HashSet<String>,
}

/// The image generation of one host.
#[derive(Default)]
pub struct Images {
    state: Mutex<State>,
}

async fn ended(mut done: watch::Receiver<bool>) {
    let _ = done.wait_for(|done| *done).await;
}

impl Images {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `handleItem(agentId, threadId, turnId, item, completed)`: `false` when the item is no image or video.
    pub fn handle_item(
        &self,
        host: &Arc<AgentHost>,
        agent_id: &str,
        thread_id: &str,
        turn_id: &str,
        item: &Value,
        completed: bool,
    ) -> bool {
        let Some(kind) = media_kind(item) else { return false };
        let turn_key = format!("{thread_id}:{turn_id}");
        let (send, done) = watch::channel(false);
        let interrupted = {
            let mut state = self.state();
            let turn_interrupted = state.interrupted_turns.contains(&turn_key);
            let operation = state
                .operations
                .entry(format!("{turn_key}:{}", key_text(item.get("id"))))
                .or_insert_with(|| Operation { interrupted: Arc::new(AtomicBool::new(turn_interrupted)), done: None });
            if turn_interrupted {
                operation.interrupted.store(true, Ordering::SeqCst);
            }
            operation.done = Some(done);
            Arc::clone(&operation.interrupted)
        };
        match self.apply_item(host, kind, agent_id, thread_id, turn_id, item, completed, interrupted) {
            Ok(Some(store)) => {
                let spawned = host.spawn(move |host| async move {
                    store.run(host).await;
                    let _ = send.send(true);
                });
                if !spawned {
                    tracing::warn!("The agent thread stopped: a generated file is not kept.");
                }
            }
            Ok(None) => {
                let _ = send.send(true);
            }
            Err(error) => {
                tracing::warn!(%error, "A generated media item could not be shown.");
                let _ = send.send(true);
            }
        }
        true
    }

    /// The first part of `#applyItem`; `Some` when the file is to be kept.
    #[allow(clippy::too_many_arguments)]
    fn apply_item(
        &self,
        host: &Arc<AgentHost>,
        kind: Kind,
        agent_id: &str,
        thread_id: &str,
        turn_id: &str,
        item: &Value,
        completed: bool,
        interrupted: Arc<AtomicBool>,
    ) -> Result<Option<Store>, String> {
        let Some(item_id) = item.get("id").and_then(Value::as_str) else { return Ok(None) };
        let now = codebot_db::schema::iso_from_millis(codebot_db::schema::now_millis());
        let was_interrupted = interrupted.load(Ordering::SeqCst);
        let next = host
            .conversation()
            .with(host, |runtime| {
                runtime.ensure_snapshot(agent_id, Some(thread_id))?;
                let target = crate::conversation::live_target(runtime, agent_id, Some(thread_id));
                Ok::<_, String>(
                    runtime
                        .edit_snapshot(&target, |snapshot| {
                            apply_to_snapshot(snapshot, kind, item_id, turn_id, item, completed, was_interrupted, &now)
                        })
                        .unwrap_or(Next::Done),
                )
            })
            .and_then(|result| result)?;
        // `hooks.trackItem` comes before the conversation is sent, as in TypeScript.
        host.turns().track_item(host, item_id, turn_id);
        host.conversation()
            .with(host, |runtime| {
                let target = crate::conversation::live_target(runtime, agent_id, Some(thread_id));
                runtime.emit_conversation(&target, None, None)
            })
            .and_then(|result| result)?;
        match next {
            Next::Done => Ok(None),
            Next::Failed(error) => {
                change_message(host, agent_id, thread_id, item_id, |message, media| {
                    message.insert("status".into(), json!("failed"));
                    if let Some(info) = message.get_mut(media.info_key()).and_then(Value::as_object_mut) {
                        info.insert("error".into(), json!(error));
                    }
                })?;
                Ok(None)
            }
            Next::Store { saved_path, result, prompt } => Ok(Some(Store {
                kind,
                agent_id: agent_id.to_string(),
                thread_id: thread_id.to_string(),
                item_id: item_id.to_string(),
                saved_path,
                result,
                prompt,
                interrupted,
            })),
        }
    }

    /// `interrupt(agentId, threadId, turnId)`: the open media messages of the turn stop as interrupted.
    pub fn interrupt(&self, host: &Arc<AgentHost>, agent_id: &str, thread_id: &str, turn_id: &str) {
        {
            let mut state = self.state();
            let turn_key = format!("{thread_id}:{turn_id}");
            let prefix = format!("{turn_key}:");
            for (key, operation) in &state.operations {
                if key.starts_with(&prefix) {
                    operation.interrupted.store(true, Ordering::SeqCst);
                }
            }
            state.interrupted_turns.insert(turn_key);
        }
        let sent = host
            .conversation()
            .with(host, |runtime| {
                runtime.ensure_snapshot(agent_id, Some(thread_id))?;
                let target = crate::conversation::live_target(runtime, agent_id, Some(thread_id));
                let changed = runtime.edit_snapshot(&target, |snapshot| interrupt_messages(snapshot, turn_id));
                if changed == Some(true) {
                    runtime.emit_conversation(&target, Some("image-generation.interrupted"), Some(json!({ "turnId": turn_id })))
                } else {
                    Ok(())
                }
            })
            .and_then(|result| result);
        if let Err(error) = sent {
            tracing::warn!(%error, "The generated media of an interrupted turn could not be changed.");
        }
    }

    /// `waitForOperations(threadId, turnId)`: waits for the tasks of the turn, then forgets them.
    pub async fn wait_for_operations(&self, thread_id: &str, turn_id: &str) {
        let turn_key = format!("{thread_id}:{turn_id}");
        let prefix = format!("{turn_key}:");
        let (keys, waits): (Vec<String>, Vec<Option<watch::Receiver<bool>>>) = self
            .state()
            .operations
            .iter()
            .filter(|(key, _)| key.starts_with(&prefix))
            .map(|(key, operation)| (key.clone(), operation.done.clone()))
            .unzip();
        for done in waits.into_iter().flatten() {
            ended(done).await;
        }
        let mut state = self.state();
        for key in keys {
            state.operations.remove(&key);
        }
        state.interrupted_turns.remove(&turn_key);
    }

    /// `pendingOperations()` and `dispose()`: waits for every task, then forgets the operations.
    pub async fn dispose(&self) {
        let waits: Vec<watch::Receiver<bool>> =
            self.state().operations.values().filter_map(|operation| operation.done.clone()).collect();
        for done in waits {
            ended(done).await;
        }
        let mut state = self.state();
        state.operations.clear();
        state.interrupted_turns.clear();
    }
}

/// The loop of `interrupt`: `true` when a message changed.
fn interrupt_messages(snapshot: &mut Value, turn_id: &str) -> bool {
    let Some(messages) = snapshot.get_mut("messages").and_then(Value::as_array_mut) else { return false };
    let mut changed = false;
    for message in messages.iter_mut().filter_map(Value::as_object_mut) {
        let Some(kind) = media_of(message) else { continue };
        let status = message.get("status").and_then(Value::as_str);
        if message.get("turnId").and_then(Value::as_str) != Some(turn_id)
            || matches!(status, Some("completed" | "failed" | "interrupted"))
        {
            continue;
        }
        message.insert("status".into(), json!("interrupted"));
        if let Some(info) = message.get_mut(kind.info_key()) {
            default_error(info, kind.interrupted_text());
        }
        changed = true;
    }
    changed
}

const STOPPED: &str = "The agent service has stopped.";

/// The `images.*` ports of the turn engine (`deps.images`).
pub fn register_ports(host: &Arc<AgentHost>, scope: &'static str) {
    let ports = host.ports();
    let weak = Arc::downgrade(host);
    let images = weak.clone();
    ports.answer(scope, "images.handleItem", move |request| {
        let host = images.upgrade().ok_or(STOPPED)?;
        let agent_id = request.str_arg(0)?.to_string();
        let thread_id = request.str_arg(1)?.to_string();
        let turn_id = request.str_arg(2)?.to_string();
        let item = request.arg(3).clone();
        let completed = request.arg(4).as_bool().unwrap_or(false);
        Ok(json!(host.images().handle_item(&host, &agent_id, &thread_id, &turn_id, &item, completed)))
    });
    ports.answer_async(scope, "images.waitForOperations", move |request| {
        let Some(host) = weak.upgrade() else { return crate::ports::Answer::Now(Err(STOPPED.into())) };
        let read = request.str_arg(0).and_then(|thread| Ok((thread.to_string(), request.str_arg(1)?.to_string())));
        let (thread_id, turn_id) = match read {
            Ok(read) => read,
            Err(error) => return crate::ports::Answer::Now(Err(error)),
        };
        crate::ports::Answer::Later(Box::pin(async move {
            host.images().wait_for_operations(&thread_id, &turn_id).await;
            Ok(Value::Null)
        }))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: &str = "2026-12-10T10:00:00.000Z";

    #[test]
    fn decodes_base64_as_node_does() {
        assert_eq!(decode_generated_image("QUJD").unwrap(), b"ABC");
        assert_eq!(decode_generated_image("data:image/png;base64,QUI=").unwrap(), b"AB");
        assert_eq!(decode_generated_image("QUI").unwrap(), b"AB");
        assert_eq!(decode_generated_image("QR==").unwrap(), b"A");
        assert_eq!(decode_generated_image("QUJDR").unwrap_err(), "Generated image exceeds the 100 MB limit.");
        assert_eq!(decode_generated_image("QU*D").unwrap_err(), "Generated image data is invalid.");
        assert_eq!(decode_generated_image("").unwrap_err(), "Generated image data is invalid or too large.");
        assert_eq!(decode_generated_image("==").unwrap_err(), "Generated image data is invalid or too large.");
    }

    #[test]
    fn names_generated_files() {
        assert_eq!(generated_image_name("/tmp/a.JPEG"), "generated-image.jpeg");
        assert_eq!(generated_image_name("/tmp/a.bmp"), "generated-image.png");
        assert_eq!(generated_video_name("/tmp/v.MOV", Some("A Cat, on the Moon! Dancing at night today")), "a-cat-on-the-moon-dancing.mov");
        assert_eq!(generated_video_name("/tmp/v", None), "generated-video.mp4");
        assert_eq!(generated_video_name("/tmp/v.webm", Some("ﬁne Ｃａｔ")), "fine-cat.webm");
        let long = "abcdefghijklmnopqrstuvwxyz abcdefghijklmnopqrstuvwxyz";
        assert_eq!(generated_video_name("v.mp4", Some(long)), "abcdefghijklmnopqrstuvwxyz-abcdefghijklmnopqrstu.mp4");
    }

    #[test]
    fn reads_image_headers() {
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13];
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&1024u32.to_be_bytes());
        png.extend_from_slice(&768u32.to_be_bytes());
        let size = image_size_of_bytes(&png).unwrap();
        assert_eq!(size, ImageSize { width: 1024, height: 768 });
        assert_eq!(size.text(), "1024 \u{d7} 768");
        assert_eq!(size.aspect_ratio(), "landscape");
        let jpeg = [0xff, 0xd8, 0xff, 0xe0, 0, 4, 0, 0, 0xff, 0xc0, 0, 17, 8, 0, 200, 1, 44, 3, 0, 0];
        assert_eq!(image_size_of_bytes(&jpeg), Some(ImageSize { width: 300, height: 200 }));
        assert_eq!(image_size_of_bytes(b"GIF89a"), None);
        assert_eq!(ImageSize { width: 100, height: 104 }.aspect_ratio(), "square");
        assert_eq!(ImageSize { width: 100, height: 106 }.aspect_ratio(), "portrait");
    }

    #[test]
    fn a_streaming_image_item_becomes_a_message() {
        let mut snapshot = json!({ "messages": [] });
        let item = json!({ "type": "imageGeneration", "id": "i1", "prompt": "a cat", "size": "1024x1024" });
        let next = apply_to_snapshot(&mut snapshot, Kind::Image, "i1", "t1", &item, false, false, NOW);
        assert_eq!(next, Next::Done);
        assert_eq!(
            snapshot["messages"][0],
            json!({
                "id": "i1", "turnId": "t1", "author": "assistant", "text": "", "createdAt": NOW, "status": "streaming",
                "itemType": "image_generation",
                "imageGeneration": { "prompt": "a cat", "resolution": "1024x1024", "aspectRatio": "square" }
            })
        );
        let done = json!({ "type": "imageGeneration", "id": "i1", "result": "QUJD", "saved_path": "" });
        let next = apply_to_snapshot(&mut snapshot, Kind::Image, "i1", "t1", &done, true, false, NOW);
        assert_eq!(next, Next::Store { saved_path: None, result: Some("QUJD".into()), prompt: Some("a cat".into()) });
        assert_eq!(snapshot["messages"][0]["imageGeneration"]["resolution"], "1024x1024");
        assert_eq!(snapshot["messages"][0]["status"], "completed");
    }

    #[test]
    fn failures_and_interrupts_end_the_message() {
        let mut snapshot = json!({ "messages": [] });
        let failed = json!({ "type": "videoGeneration", "id": "v1", "status": "failed", "duration": 4, "aspect_ratio": "portrait" });
        let next = apply_to_snapshot(&mut snapshot, Kind::Video, "v1", "t1", &failed, true, false, NOW);
        assert_eq!(next, Next::Failed("Video generation failed.".into()));
        assert_eq!(snapshot["messages"][0]["videoGeneration"], json!({ "aspectRatio": "portrait", "durationSeconds": 4 }));
        let refused = json!({ "type": "imageGeneration", "id": "i2", "failure": { "message": "Refused." } });
        let next = apply_to_snapshot(&mut snapshot, Kind::Image, "i2", "t1", &refused, true, false, NOW);
        assert_eq!(next, Next::Failed("Refused.".into()));
        assert_eq!(snapshot["messages"][1]["imageGeneration"]["error"], "Refused.");
        let open = json!({ "type": "imageGeneration", "id": "i3" });
        let next = apply_to_snapshot(&mut snapshot, Kind::Image, "i3", "t1", &open, true, true, NOW);
        assert_eq!(next, Next::Done);
        assert_eq!(snapshot["messages"][2]["status"], "interrupted");
        assert_eq!(snapshot["messages"][2]["imageGeneration"]["error"], "Image generation was interrupted.");
        snapshot["messages"][1]["status"] = json!("streaming");
        assert!(interrupt_messages(&mut snapshot, "t1"));
        assert_eq!(snapshot["messages"][1]["status"], "interrupted");
        assert_eq!(snapshot["messages"][1]["imageGeneration"]["error"], "Refused.");
        assert!(!interrupt_messages(&mut snapshot, "t1"));
    }
}
