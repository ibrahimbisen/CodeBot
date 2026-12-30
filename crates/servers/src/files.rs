//! The file and transfer helpers of `RemoteServerManager` that other channel groups call: attachment uploads and
//! downloads (with the attachment caches and the stop of a download), shared and workspace files, agent import
//! staging (whole and in parts) and instance transfers.
//!
//! They use `RemoteServerClient.fetch` (here [`Inner::client_fetch`]): the session token, the protocol, app version
//! and capability headers, and the error envelope of an answer that is not 2xx (`throwRemoteResponseError`). A
//! failure of the call is a connection error of the server unless the call says otherwise; a failure of the body
//! read after it is not.
//!
//! Over HTTP the counted read of an attachment download reports progress (as the hub event `attachmentDownload`
//! `[{ serverId, attachmentId, received, total }]`, at most every 100 ms). A `webrtc-v2` server answers through the
//! WebRTC transport (files on its `files` channel), which reports the progress of a download and of an upload
//! (`attachmentImportProgress`, `[{ serverId, requestId, sent, total }]`).
use crate::attachments::{self, Attachment, AttachmentCache};
use crate::error::{Failure, Outcome, ProtocolCode};
use crate::http::{self, BodyRead, FileResponse, RawRequest};
use crate::js;
use crate::manager::{Inner, RemoteServerManager, lock};
use crate::pictures::{Picture, PictureKey};
use crate::store::{StoredServer, io_failure_at};
use crate::texts::{format_text, text};
use crate::urls;
use codebot_team_webrtc::files::Progress;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// `AGENT_IMPORT_UPLOAD_TIMEOUT_MS` (`TEAM_WEBRTC_REMOTE_REQUEST_TIMEOUT_MILLISECONDS`).
pub const AGENT_IMPORT_UPLOAD_TIMEOUT_MS: u64 = 10 * 60_000 + 30_000;
/// `INSTANCE_TRANSFER_PART_TIMEOUT_MS`.
pub const INSTANCE_TRANSFER_PART_TIMEOUT_MS: u64 = 3 * 60_000;
/// `AGENT_IMPORT_V2_CHUNK_BYTES`.
pub const AGENT_IMPORT_V2_CHUNK_BYTES: u64 = 8 * 1024 * 1024;
/// `ATTACHMENT_PROGRESS_INTERVAL_MS`.
const ATTACHMENT_PROGRESS_INTERVAL_MS: f64 = 100.0;
/// `AttachmentDownloadStopped`'s message.
pub const ATTACHMENT_DOWNLOAD_STOPPED: &str = "The download was stopped.";
/// The reference of `AttachmentDownloadStopped` (`errorReference` of an error named so).
pub const ATTACHMENT_DOWNLOAD_STOPPED_REFERENCE: &str = "error/AttachmentDownloadStopped";
/// `ATTACHMENT_PREVIEW_CAPABILITY`.
pub const ATTACHMENT_PREVIEW_CAPABILITY: &str = "attachment-preview-v1";
/// `WORKSPACE_FILE_EXACT_PATH_QUERY`.
const WORKSPACE_FILE_EXACT_PATH_QUERY: &str = "exact";

/// `CHANNEL_PICTURE_CAPABILITY`.
pub const CHANNEL_PICTURE_CAPABILITY: &str = "channel-picture-v1";

const ACCOUNT_LOGO_WAITS: [Duration; 2] = [Duration::from_secs(2), Duration::from_secs(4)];

const PICTURE_TYPES: [&str; 4] = ["image/png", "image/jpeg", "image/webp", "image/gif"];
const ATTACHMENTS_ROUTE: &str = "/v1/attachments";
/// `BROWSER_VIEW_FILES_ROUTES.send`.
const VIEW_FILES_ROUTE: &str = "/v1/browser/view/files";
const CHANNEL_IMAGE_ROUTE: &str = "/v1/channels/image";
const TEAM_LOGO_ROUTE: &str = "/v1/team/logo";
const SHARED_FILES_ROUTE: &str = "/v1/shared-files";
const WORKSPACE_FILES_ROUTE: &str = "/v1/workspace-files";
const AGENT_IMPORT_STAGE_ROUTE: &str = "/v1/agent-import/stage";
const AGENT_IMPORT_V2_OPEN_ROUTE: &str = "/v1/agent-import/v2/open";
const AGENT_IMPORT_V2_CHUNK_ROUTE: &str = "/v1/agent-import/v2/chunk";
const AGENT_IMPORT_V2_STAGE_ROUTE: &str = "/v1/agent-import/v2/stage";
const INSTANCE_TRANSFER_STAGE_ROUTE: &str = "/v1/instance-transfer/stage";
const INSTANCE_TRANSFER_EXPORT_ROUTE: &str = "/v1/instance-transfer/export";
const INSTANCE_TRANSFER_UPLOAD_CHUNK_ROUTE: &str = "/v1/instance-transfer-chunks/upload/chunk";
const INSTANCE_TRANSFER_EXPORT_CHUNK_ROUTE: &str = "/v1/instance-transfer-chunks/export/chunk";

/// The file state of the manager: the attachment caches and the stops of the running downloads.
pub(crate) struct FileState {
    attachments: AttachmentCache,
    previews: AttachmentCache,
    stops: Mutex<HashMap<String, (u64, Arc<tokio::sync::Notify>)>>,
    next_stop: AtomicU64,
}

impl Default for FileState {
    fn default() -> Self {
        Self {
            attachments: AttachmentCache::new(attachments::FILE_LIMITS),
            previews: AttachmentCache::new(attachments::PREVIEW_LIMITS),
            stops: Mutex::new(HashMap::new()),
            next_stop: AtomicU64::new(0),
        }
    }
}

#[cfg(test)]
impl FileState {
    pub(crate) async fn keep_for_test(&self, server_id: &str, attachment_id: &str) {
        let file = Attachment { bytes: Arc::new(vec![1, 2, 3]), name: "a".into(), mime_type: "text/plain".into() };
        self.attachments.get(server_id, attachment_id, || async move { Ok(file) }, false, false).await.unwrap();
    }

    pub(crate) fn kept_for_test(&self) -> Vec<String> {
        self.attachments.cached()
    }
}

impl FileState {
    /// `#attachments.forget(serverId)` and `#attachmentPreviews.forget(serverId)`.
    pub(crate) fn forget(&self, server_id: &str) {
        self.attachments.forget(server_id);
        self.previews.forget(server_id);
    }

    /// `#attachments.clear()` and `#attachmentPreviews.clear()`.
    pub(crate) fn clear(&self) {
        self.attachments.clear();
        self.previews.clear();
    }
}

/// The method, content type and body of a [`Inner::client_fetch`] call.
pub(crate) struct FetchInit {
    pub method: &'static str,
    pub content_type: Option<&'static str>,
    pub body: Option<Vec<u8>>,
    pub upload_progress: Option<Progress>,
}

impl FetchInit {
    fn get() -> Self {
        Self { method: "GET", content_type: None, body: None, upload_progress: None }
    }

    fn post(content_type: &'static str, body: Vec<u8>) -> Self {
        Self { method: "POST", content_type: Some(content_type), body: Some(body), upload_progress: None }
    }
}

fn at_most_every_interval(report: impl Fn(u64, u64) + Send + 'static) -> Box<dyn FnMut(u64, u64) + Send> {
    let mut reported_at = 0.0;
    Box::new(move |done, total| {
        let now = js::now_ms();
        if done < total && now - reported_at < ATTACHMENT_PROGRESS_INTERVAL_MS {
            return;
        }
        reported_at = now;
        report(done, total);
    })
}

fn pathname(url: &str) -> String {
    url::Url::parse(url).map(|url| url.path().to_string()).unwrap_or_default()
}

/// `new URL(route, server.apiUrl)` with `url.searchParams.set(name, value)` for each pair.
fn route_url(server: &StoredServer, route: &str, params: &[(&str, &str)]) -> Outcome<String> {
    let mut url = url::Url::parse(&http::resolve_url(server.api_url(), route)?)
        .map_err(|_| Failure::Type("Invalid URL".into()))?;
    for (name, value) in params {
        let kept: Vec<(String, String)> =
            url.query_pairs().filter(|(key, _)| key != name).map(|(key, value)| (key.into_owned(), value.into_owned())).collect();
        let mut pairs = url.query_pairs_mut();
        pairs.clear();
        for (key, value) in &kept {
            pairs.append_pair(key, value);
        }
        pairs.append_pair(name, value);
    }
    Ok(url.to_string())
}

/// The text of `response.json()` (UTF-8 with the BOM taken off).
fn body_text(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    text.strip_prefix('\u{feff}').unwrap_or(&text).to_string()
}

/// `response.json()`: a body that is not JSON is the `SyntaxError` of `JSON.parse`.
fn response_json(response: &FileResponse) -> Outcome<Value> {
    let bytes = response.body.as_ref().map_err(Clone::clone)?;
    let text = body_text(bytes);
    js::parse(&text).ok_or_else(|| Failure::Syntax(codebot_account::json_errors::v8_json_error(&text)))
}

/// `throwRemoteResponseError(response, method, path)`.
fn response_error(response: &FileResponse, method: &str, path: &str) -> Failure {
    let unsafe_data = || Failure::protocol(ProtocolCode::ProtocolError, text("error.remote.unsafeData"));
    let parsed = response.body.as_ref().ok().and_then(|bytes| js::parse(&body_text(bytes)));
    let Some(body) = parsed else {
        let json = response.content_type.as_deref().is_some_and(|value| value.to_lowercase().contains("json"));
        return if json {
            unsafe_data()
        } else {
            Failure::request(
                response.status,
                format_text("error.remote.requestFailedStatus", &[("status", &response.status.to_string())]),
                None,
            )
        };
    };
    let Ok(value) = codebot_team::v1_adapter::decode_response(method, path, response.status, &body) else {
        return unsafe_data();
    };
    let Some(message) = value.get("error").and_then(Value::as_str) else { return unsafe_data() };
    let code = value.get("code").and_then(Value::as_str).map(str::to_string);
    Failure::request(response.status, message, code)
}

/// `contentDispositionFileName(disposition, fallback)`.
pub fn content_disposition_file_name(disposition: Option<&str>, fallback: &str) -> String {
    static PATTERN: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let pattern = PATTERN.get_or_init(|| regex::Regex::new(r"(?i)filename\*=UTF-8''([^;]+)").unwrap_or_else(|_| unreachable!()));
    let Some(encoded) = disposition.and_then(|value| pattern.captures(value)).and_then(|captures| captures.get(1)) else {
        return fallback.to_string();
    };
    urls::decode_uri_component(encoded.as_str()).unwrap_or_else(|| fallback.to_string())
}

/// `basename(path)` of Node's `path` (POSIX).
fn basename(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return String::new();
    }
    trimmed.rsplit('/').next().unwrap_or(trimmed).to_string()
}

fn invalid(label: &str) -> String {
    format!("Invalid {label}.")
}

fn js_length(value: &str) -> usize {
    value.encode_utf16().count()
}

fn bounded(value: Option<&Value>, maximum: usize) -> bool {
    value.and_then(Value::as_str).is_some_and(|text| js_length(text) <= maximum)
}

fn nullable_bounded(value: Option<&Value>, maximum: usize) -> bool {
    matches!(value, Some(Value::Null)) || bounded(value, maximum)
}

fn identifier(value: Option<&Value>) -> bool {
    bounded(value, 128) && value.and_then(Value::as_str).is_some_and(|text| !text.is_empty())
}

/// `isAgentImportKey(value)`.
fn import_key(value: Option<&Value>) -> bool {
    static PATTERN: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let pattern = PATTERN.get_or_init(|| regex::Regex::new(r"^[a-z0-9](?:[a-z0-9-]*[a-z0-9])?$").unwrap_or_else(|_| unreachable!()));
    bounded(value, 64) && value.and_then(Value::as_str).is_some_and(|text| pattern.is_match(text))
}

/// `count(value, label)`: a safe non-negative integer.
fn count(value: Option<&Value>, label: &str) -> Result<Value, String> {
    let number = value.filter(|value| value.is_number()).and_then(Value::as_f64);
    match number {
        Some(number) if number.fract() == 0.0 && (0.0..=9_007_199_254_740_991.0).contains(&number) => {
            Ok(value.cloned().unwrap_or(Value::Null))
        }
        _ => Err(invalid(label)),
    }
}

/// `messages(value, label)` of the import and transfer contracts.
fn messages(value: Option<&Value>, label: &str) -> Result<Value, String> {
    match value.and_then(Value::as_array) {
        Some(items) if items.len() <= 200 && items.iter().all(|item| bounded(Some(item), 500)) => {
            Ok(Value::Array(items.clone()))
        }
        _ => Err(invalid(label)),
    }
}

fn record<'a>(value: &'a Value, label: &str) -> Result<&'a Map<String, Value>, String> {
    value.as_object().ok_or_else(|| invalid(label))
}

/// `isKeyList(value, maximum)`.
fn key_list(value: Option<&Value>, maximum: usize) -> Option<&Vec<Value>> {
    let items = value.and_then(Value::as_array)?;
    let unique: std::collections::HashSet<&str> = items.iter().filter_map(Value::as_str).collect();
    (items.len() <= maximum && items.iter().all(|item| import_key(Some(item))) && unique.len() == items.len())
        .then_some(items)
}

/// `decodeAgentImportPreviewAgent(value)`.
fn import_preview_agent(value: &Value) -> Result<Value, String> {
    let label = "imported agent";
    let agent = record(value, label)?;
    let avatar = agent.get("avatarUrl");
    let avatar_ok = matches!(avatar, Some(Value::Null))
        || avatar.and_then(Value::as_str).is_some_and(|url| url.starts_with("data:image/"));
    if !import_key(agent.get("key"))
        || !bounded(agent.get("name"), 80)
        || !bounded(agent.get("title"), 120)
        || !bounded(agent.get("description"), 2_000)
        || !avatar_ok
        || !agent.get("nameExists").is_some_and(Value::is_boolean)
    {
        return Err(invalid(label));
    }
    Ok(json!({
        "key": agent["key"],
        "name": agent["name"],
        "title": agent["title"],
        "description": agent["description"],
        "avatarUrl": agent["avatarUrl"],
        "skillCount": count(agent.get("skillCount"), label)?,
        "routineCount": count(agent.get("routineCount"), label)?,
        "memoryCount": count(agent.get("memoryCount"), label)?,
        "fileCount": count(agent.get("fileCount"), label)?,
        "fileBytes": count(agent.get("fileBytes"), label)?,
        "nameExists": agent["nameExists"],
    }))
}

/// `decodePreviewChannel(value)`.
fn import_preview_channel(value: &Value) -> Result<Value, String> {
    let label = "imported channel";
    let channel = record(value, label)?;
    let members = key_list(channel.get("memberKeys"), 100);
    let lead = channel.get("leadKey");
    let lead_ok = matches!(lead, Some(Value::Null))
        || lead.and_then(Value::as_str).is_some_and(|lead| {
            members.is_some_and(|members| members.iter().any(|member| member.as_str() == Some(lead)))
        });
    if !import_key(channel.get("key"))
        || !bounded(channel.get("name"), 80)
        || !bounded(channel.get("title"), 120)
        || members.is_none()
        || !lead_ok
    {
        return Err(invalid(label));
    }
    Ok(json!({
        "key": channel["key"],
        "name": channel["name"],
        "title": channel["title"],
        "memberKeys": channel["memberKeys"],
        "leadKey": channel["leadKey"],
        "memoryCount": count(channel.get("memoryCount"), label)?,
        "routineCount": count(channel.get("routineCount"), label)?,
    }))
}

/// The agents of a host's preview with `avatarUrl: null` (a host's pictures are not data URLs).
fn agents_without_pictures(preview: &Map<String, Value>, label: &str, agent_label: &str) -> Result<Vec<Value>, String> {
    let agents = preview.get("agents").and_then(Value::as_array).ok_or_else(|| invalid(label))?;
    agents
        .iter()
        .map(|agent| {
            let mut agent = record(agent, agent_label)?.clone();
            agent.insert("avatarUrl".into(), Value::Null);
            Ok(Value::Object(agent))
        })
        .collect()
}

/// `decodeRemoteAgentImportPreview(value)` (`decodeAgentImportPreview` over the agents without pictures).
pub fn remote_agent_import_preview(value: &Value) -> Result<Value, String> {
    let label = "import preview";
    let preview = record(value, label)?;
    let agents = agents_without_pictures(preview, label, "imported agent")?;
    let channels = preview.get("channels").and_then(Value::as_array);
    if !identifier(preview.get("token"))
        || !bounded(preview.get("sourceApp"), 64)
        || !nullable_bounded(preview.get("exportedAt"), 64)
        || agents.len() > 100
        || !channels.is_some_and(|channels| channels.len() <= 100)
    {
        return Err(invalid(label));
    }
    Ok(json!({
        "token": preview["token"],
        "sourceApp": preview["sourceApp"],
        "exportedAt": preview["exportedAt"],
        "agents": agents.iter().map(import_preview_agent).collect::<Result<Vec<_>, _>>()?,
        "channels": channels.into_iter().flatten().map(import_preview_channel).collect::<Result<Vec<_>, _>>()?,
        "warnings": messages(preview.get("warnings"), "import warnings")?,
    }))
}

/// `decodeRemoteInstanceTransferPreview(value)` (`decodeInstanceTransferPreview` over the agents without pictures).
pub fn remote_instance_transfer_preview(value: &Value) -> Result<Value, String> {
    let label = "transfer preview";
    let preview = record(value, label)?;
    let agents = agents_without_pictures(preview, label, "transfer agent")?;
    if !identifier(preview.get("token"))
        || !bounded(preview.get("appVersion"), 64)
        || !nullable_bounded(preview.get("exportedAt"), 64)
        || agents.len() > 100
        || !preview.get("hasSettings").is_some_and(Value::is_boolean)
    {
        return Err(invalid(label));
    }
    let mut decoded = Map::new();
    decoded.insert("token".into(), preview["token"].clone());
    decoded.insert("appVersion".into(), preview["appVersion"].clone());
    decoded.insert("exportedAt".into(), preview["exportedAt"].clone());
    decoded.insert("agents".into(), Value::Array(agents.iter().map(import_preview_agent).collect::<Result<_, _>>()?));
    decoded.insert("hasSettings".into(), preview["hasSettings"].clone());
    if let Some(value @ Value::Bool(_)) = preview.get("hasServerPreferences") {
        decoded.insert("hasServerPreferences".into(), value.clone());
    }
    decoded.insert("warnings".into(), messages(preview.get("warnings"), "transfer warnings")?);
    Ok(Value::Object(decoded))
}

/// `isAttachmentSummary(value)`.
fn is_attachment_summary(value: &Value) -> bool {
    let Some(item) = value.as_object() else { return false };
    let size = item.get("size").filter(|value| value.is_number()).and_then(Value::as_f64);
    identifier(item.get("id"))
        && bounded(item.get("name"), 255)
        && size.is_some_and(|size| size >= 0.0)
        && matches!(item.get("kind").and_then(Value::as_str), Some("image" | "file"))
        && bounded(item.get("mimeType"), 255)
        && matches!(item.get("previewKind").and_then(Value::as_str), Some("image" | "pdf" | "text" | "none"))
        && (matches!(item.get("previewUrl"), Some(Value::Null)) || bounded(item.get("previewUrl"), 2_048))
}

/// `decodeDraftAttachment(value)`.
pub fn draft_attachment(value: &Value) -> Result<Value, String> {
    if !is_attachment_summary(value) {
        return Err("Invalid attachment.".into());
    }
    Ok(json!({
        "id": value["id"],
        "name": value["name"],
        "size": value["size"],
        "kind": value["kind"],
        "mimeType": value["mimeType"],
        "previewKind": value["previewKind"],
        "previewUrl": value["previewUrl"],
    }))
}

/// A remote attachment as the shared service gives it: `{ bytes: <base64>, name, mimeType }`.
pub fn attachment_value(attachment: &Attachment) -> Value {
    use base64::Engine;
    json!({
        "bytes": base64::engine::general_purpose::STANDARD.encode(attachment.bytes.as_slice()),
        "name": attachment.name,
        "mimeType": attachment.mime_type,
    })
}

/// `String(value)` of a JSON value of a transfer part.
fn js_string(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.as_f64().map(codebot_team::js::format_number).unwrap_or_default(),
        Value::Null => "null".into(),
        Value::Bool(flag) => flag.to_string(),
        Value::Array(_) | Value::Object(_) => codebot_team::js::stringify(value),
    }
}

impl Inner {
    /// `RemoteServerClient.fetch(server, url, init, affectsConnection, timeoutMs)`, over HTTP or over the WebRTC
    /// transport of a `webrtc-v2` server.
    pub(crate) async fn client_fetch(
        self: &Arc<Self>,
        server: &StoredServer,
        url: &str,
        init: FetchInit,
        affects_connection: bool,
        timeout_ms: Option<u64>,
        read: BodyRead,
    ) -> Outcome<FileResponse> {
        let result = async {
            if server.is_webrtc() {
                return self.webrtc_fetch(server, url, init, timeout_ms, read).await;
            }
            let compatibility = self.ensure_compatibility(server, false).await?;
            let mut headers = Vec::new();
            if let Some(content_type) = init.content_type {
                headers.push(("Content-Type".to_string(), content_type.to_string()));
            }
            headers.push(("Authorization".into(), format!("Bearer {}", self.token(server)?)));
            let protocol = compatibility.negotiated_protocol;
            headers.push((
                codebot_team::capabilities::TEAM_PROTOCOL_VERSION_HEADER.into(),
                protocol.map_or_else(|| "null".to_string(), |protocol| protocol.to_string()),
            ));
            if let Some(version) = self.config.app_version.as_deref().filter(|version| !version.is_empty()) {
                headers.push((codebot_team::capabilities::TEAM_APP_VERSION_HEADER.into(), version.to_string()));
                let capabilities = codebot_team::capabilities::registry().for_protocol(protocol);
                headers.extend(codebot_team::support::capability_headers(protocol, &capabilities));
            }
            let response = http::fetch_file(
                RawRequest {
                    method: init.method.to_string(),
                    url: url.to_string(),
                    headers,
                    body: init.body,
                    timeout: Duration::from_millis(timeout_ms.unwrap_or(http::REQUEST_TIMEOUT_MS)),
                },
                read,
            )
            .await?;
            if !response.ok() {
                return Err(response_error(&response, init.method, &pathname(url)));
            }
            Ok(response)
        }
        .await;
        if let Err(failure) = &result
            && affects_connection
        {
            self.report_request_error(server, &pathname(url), failure);
        }
        result
    }

    /// The `webrtc-v2` branch of `RemoteServerClient.fetch`: a JSON body goes as the request value, any other body as
    /// a file; a file answer comes back with its type and name.
    async fn webrtc_fetch(
        self: &Arc<Self>,
        server: &StoredServer,
        url: &str,
        init: FetchInit,
        timeout_ms: Option<u64>,
        read: BodyRead,
    ) -> Outcome<FileResponse> {
        let compatibility = self.ensure_compatibility(server, false).await?;
        let parsed = url::Url::parse(url).map_err(|_| Failure::Type("Invalid URL".into()))?;
        let path = match parsed.query() {
            Some(query) => format!("{}?{query}", parsed.path()),
            None => parsed.path().to_string(),
        };
        let mut options = crate::webrtc::RequestOptions {
            method: Some(init.method.to_string()),
            content_type: init.content_type.map(str::to_string),
            timeout_ms,
            preserve_semantic_tags: Some(crate::client::supports_semantic_tags(&compatibility.capabilities)),
            upload_progress: init.upload_progress,
            ..Default::default()
        };
        let max_bytes = if let BodyRead::AtMost(max) = &read { Some(*max) } else { None };
        if let BodyRead::Counted { size, on_progress, .. } = read {
            let report = Mutex::new(on_progress);
            options.download_progress = Some((size, Arc::new(move |received, total| (lock(&report))(received, total))));
        }
        if let Some(body) = init.body {
            let json = http::is_json_content_type(init.content_type)
                .then(|| serde_json::from_slice::<Value>(&body).ok())
                .flatten();
            match json {
                Some(value) => options.body = Some(value),
                None => options.binary = Some(body),
            }
        }
        if !self.webrtc.available() {
            return Err(Failure::text("error.remote.webRtcUnavailable"));
        }
        let response = self.webrtc.request_response(server.id(), &path, options).await?;
        let ok = (200..300).contains(&response.status);
        let (content_type, content_disposition, bytes) = match response.file {
            Some((bytes, name, mime_type)) => {
                let disposition = format!("attachment; filename*=UTF-8''{}", urls::encode_uri_component(&name));
                (Some(mime_type), Some(disposition), bytes)
            }
            None => {
                let bytes = if response.status == 204 { Vec::new() } else { codebot_team::js::stringify(&response.body).into_bytes() };
                (Some("application/json".to_string()), None, bytes)
            }
        };
        let body = match max_bytes {
            Some(max) if ok && bytes.len() as u64 > max => Err(Failure::text("error.attachment.previewTooLarge")),
            _ => Ok(bytes),
        };
        let response = FileResponse { status: response.status, content_type, content_disposition, body };
        if !response.ok() {
            return Err(response_error(&response, init.method, &pathname(url)));
        }
        Ok(response)
    }

    /// `#attachmentProgress(serverId, attachmentId, size)`: the hub event `attachmentDownload`, at most every
    /// 100 ms until the last part.
    fn attachment_progress(self: &Arc<Self>, server_id: &str, attachment_id: &str) -> Box<dyn FnMut(u64, u64) + Send> {
        let hub = Arc::clone(&self.hub);
        let (server_id, attachment_id) = (server_id.to_string(), attachment_id.to_string());
        at_most_every_interval(move |received, total| {
            hub.publish(
                "attachmentDownload",
                &json!([{ "serverId": server_id, "attachmentId": attachment_id, "received": received, "total": total }]),
            );
        })
    }

    fn import_progress(self: &Arc<Self>, server_id: &str, request_id: &str) -> Progress {
        let hub = Arc::clone(&self.hub);
        let (server_id, request_id) = (server_id.to_string(), request_id.to_string());
        let report = Mutex::new(at_most_every_interval(move |sent, total| {
            hub.publish(
                "attachmentImportProgress",
                &json!([{ "serverId": server_id, "requestId": request_id, "sent": sent, "total": total }]),
            );
        }));
        Arc::new(move |sent, total| (lock(&report))(sent, total))
    }

    /// `#stoppable(serverId, attachmentId, download)`: `stopAttachmentDownload` ends the download with
    /// `AttachmentDownloadStopped`.
    async fn stoppable<T>(&self, key: &str, download: impl Future<Output = Outcome<T>>) -> Outcome<T> {
        let id = self.files.next_stop.fetch_add(1, Ordering::SeqCst);
        let stop = Arc::new(tokio::sync::Notify::new());
        lock(&self.files.stops).insert(key.to_string(), (id, Arc::clone(&stop)));
        struct Forget<'a>(&'a FileState, &'a str, u64);
        impl Drop for Forget<'_> {
            fn drop(&mut self) {
                let mut stops = lock(&self.0.stops);
                if stops.get(self.1).is_some_and(|(id, _)| *id == self.2) {
                    stops.remove(self.1);
                }
            }
        }
        let _forget = Forget(&self.files, key, id);
        tokio::select! {
            result = download => result,
            () = stop.notified() => Err(Failure::Referenced {
                message: ATTACHMENT_DOWNLOAD_STOPPED.into(),
                reference: Some(ATTACHMENT_DOWNLOAD_STOPPED_REFERENCE.into()),
            }),
        }
    }

    /// The download of `downloadAttachment` (the cache's download function).
    async fn fetch_attachment(
        self: &Arc<Self>,
        server: &StoredServer,
        attachment_id: &str,
        size: Option<u64>,
        stopped: Arc<AtomicBool>,
    ) -> Outcome<Attachment> {
        let _operation = self.owned()?;
        let url = http::resolve_url(
            server.api_url(),
            &format!("{ATTACHMENTS_ROUTE}/{}", urls::encode_uri_component(attachment_id)),
        )?;
        let read = match size {
            Some(size) => BodyRead::Counted { size, on_progress: self.attachment_progress(server.id(), attachment_id), stopped },
            None => BodyRead::All,
        };
        let response = self.client_fetch(server, &url, FetchInit::get(), true, None, read).await?;
        let name = content_disposition_file_name(response.content_disposition.as_deref(), attachment_id);
        let mime_type = response.content_type.clone().unwrap_or_else(|| "application/octet-stream".into());
        Ok(Attachment { bytes: Arc::new(response.body?), name, mime_type })
    }

    /// `#savedPicture(serverId, kind, id, version, download)`: the saved picture of this version for the signed-in
    /// account, else the download, saved. No signed-in account: the download only.
    async fn saved_picture(
        self: &Arc<Self>,
        server_id: &str,
        kind: &'static str,
        id: &str,
        version: &str,
        download: impl Future<Output = Outcome<Picture>>,
    ) -> Outcome<Picture> {
        let account = crate::manager::account_email(&self.config.services).await.unwrap_or_default();
        if account.is_empty() {
            return download.await;
        }
        let key = PictureKey {
            account,
            server_id: server_id.to_string(),
            kind,
            id: id.to_string(),
            version: version.to_string(),
        };
        if let Some(saved) = self.pictures.read(&key).await {
            return Ok(saved);
        }
        let token = self.pictures.token(server_id);
        let picture = download.await?;
        self.pictures.write(&key, &picture, &token).await;
        Ok(picture)
    }

    /// One picture download: the bytes, and the content type without its parameters (`fallback` when empty).
    async fn fetch_picture(self: &Arc<Self>, server: &StoredServer, url: &str, fallback: &str) -> Outcome<Picture> {
        let response = self.client_fetch(server, url, FetchInit::get(), true, None, BodyRead::All).await?;
        let mime_type = picture_mime_type(response.content_type.as_deref());
        let mime_type = if mime_type.is_empty() { fallback.to_string() } else { mime_type };
        Ok(Picture { bytes: response.body?, mime_type })
    }

    async fn account_logo(&self, server_id: &str, version: &str) -> Outcome<Picture> {
        let account = self.config.services.account();
        let mut waits = ACCOUNT_LOGO_WAITS.iter();
        loop {
            match (account.download_remote_host_logo(server_id, version).await, waits.next()) {
                (Ok((bytes, mime_type)), _) => return Ok(Picture { bytes, mime_type }),
                (Err(_), Some(wait)) => tokio::time::sleep(*wait).await,
                (Err(error), None) => return Err(error.into()),
            }
        }
    }

    /// `post(route, contentType, body)` of `stageAgentImportInParts`: the answer's JSON.
    async fn post_json(self: &Arc<Self>, server: &StoredServer, route: &str, content_type: &'static str, body: Vec<u8>) -> Outcome<Value> {
        let url = http::resolve_url(server.api_url(), route)?;
        let response = self
            .client_fetch(
                server,
                &url,
                FetchInit::post(content_type, body),
                true,
                Some(AGENT_IMPORT_UPLOAD_TIMEOUT_MS),
                BodyRead::All,
            )
            .await?;
        response_json(&response)
    }
}

/// `contentType?.split(";", 1)[0]?.trim() ?? ""`.
fn picture_mime_type(content_type: Option<&str>) -> String {
    content_type.and_then(|value| value.split(';').next()).map(|value| codebot_team::js::js_trim(value).to_string()).unwrap_or_default()
}

/// Sets the flag when the download it guards ends or is dropped (the abort `signal` of `remoteCall`).
struct StopRead(Arc<AtomicBool>);

impl Drop for StopRead {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

fn decoded(result: Result<Value, String>) -> Outcome<Value> {
    result.map_err(Failure::plain)
}

impl RemoteServerManager {
    /// `forgetCachedAttachments(serverId)`.
    pub fn forget_cached_attachments(&self, server_id: &str) {
        self.0.files.forget(server_id);
    }

    /// `uploadAttachment(name, mimeType, bytes, serverId, requestId)`: the draft attachment. An image is kept in the
    /// attachment cache. (`requestId` names the progress of a WebRTC upload only.)
    pub async fn upload_attachment(
        &self,
        name: &str,
        mime_type: &str,
        bytes: Vec<u8>,
        server_id: &str,
        request_id: Option<&str>,
    ) -> Outcome<Value> {
        let inner = &self.0;
        let _operation = inner.owned()?;
        let server = lock(&inner.store).require(server_id)?;
        let generation = inner.files.attachments.hold_upload(server.id());
        let mime = if mime_type.is_empty() { "application/octet-stream" } else { mime_type };
        let url = route_url(&server, ATTACHMENTS_ROUTE, &[("name", name), ("mime", mime)])?;
        let kept = Arc::new(bytes);
        let mut init = FetchInit::post("application/octet-stream", kept.as_ref().clone());
        init.upload_progress = request_id.map(|request_id| inner.import_progress(server.id(), request_id));
        let response = inner.client_fetch(&server, &url, init, true, None, BodyRead::All).await?;
        let json = response_json(&response)?;
        let mut draft = codebot_team::v1_adapter::decode_response("POST", &pathname(&url), response.status, &json)
            .map_err(|error| Failure::plain(error.0))
            .and_then(|value| decoded(draft_attachment(&value)))?;
        urls::add_remote_preview_urls(&mut draft, server.id());
        if draft["kind"] == "image" {
            let attachment = Attachment {
                bytes: kept,
                name: draft["name"].as_str().unwrap_or_default().to_string(),
                mime_type: draft["mimeType"].as_str().unwrap_or_default().to_string(),
            };
            let id = draft["id"].as_str().unwrap_or_default().to_string();
            inner.files.attachments.keep_upload(server.id(), generation, &id, attachment);
        }
        Ok(draft)
    }

    /// Sends a file for the page of a live view of the host and gives the word for it.
    pub(crate) async fn upload_view_file(&self, server_id: &str, session_id: &str, name: &str, bytes: Vec<u8>) -> Outcome<String> {
        let inner = &self.0;
        let _operation = inner.owned()?;
        let server = lock(&inner.store).require(server_id)?;
        let url = route_url(&server, VIEW_FILES_ROUTE, &[("session", session_id), ("name", name)])?;
        let init = FetchInit::post("application/octet-stream", bytes);
        let limit = Some(crate::webrtc::REMOTE_REQUEST_TIMEOUT_MS);
        let response = inner.client_fetch(&server, &url, init, true, limit, BodyRead::All).await?;
        let kept = response_json(&response)?;
        let word = kept.get("id").filter(|id| identifier(Some(id))).and_then(Value::as_str);
        word.map(str::to_string).ok_or_else(|| Failure::protocol(ProtocolCode::ProtocolError, text("error.remote.unsafeData")))
    }

    pub(crate) async fn exchange_bytes(
        &self,
        server_id: &str,
        path: &str,
        content_type: &'static str,
        body: Vec<u8>,
        timeout_ms: u64,
    ) -> Outcome<Vec<u8>> {
        let inner = &self.0;
        let _operation = inner.owned()?;
        let server = lock(&inner.store).require(server_id)?;
        let url = http::resolve_url(server.api_url(), path)?;
        let init = FetchInit::post(content_type, body);
        inner.client_fetch(&server, &url, init, true, Some(timeout_ms), BodyRead::All).await?.body
    }

    /// `setAgentAvatar` and `setChannelImage` for a joined computer: the picture goes to the host, or is removed.
    pub async fn set_picture(
        &self,
        server_id: &str,
        route: &str,
        params: &[(&str, &str)],
        image: Option<(String, Vec<u8>)>,
    ) -> Outcome<Value> {
        let inner = &self.0;
        let _operation = inner.owned()?;
        let server = lock(&inner.store).require(server_id)?;
        let url = route_url(&server, route, params)?;
        let init = match image {
            Some((mime, bytes)) => {
                let content_type = PICTURE_TYPES
                    .iter()
                    .find(|known| **known == mime)
                    .ok_or_else(|| Failure::text("error.team.avatarType"))?;
                FetchInit { method: "PUT", content_type: Some(content_type), body: Some(bytes), upload_progress: None }
            }
            None => FetchInit { method: "DELETE", content_type: None, body: None, upload_progress: None },
        };
        let method = init.method;
        let response = inner.client_fetch(&server, &url, init, true, None, BodyRead::All).await?;
        let mut json = response_json(&response)?;
        if route != CHANNEL_IMAGE_ROUTE {
            json = codebot_team::v1_adapter::decode_response(method, &pathname(&url), response.status, &json)
                .map_err(|error| Failure::plain(error.0))?;
        }
        urls::add_remote_preview_urls(&mut json, server.id());
        Ok(json)
    }

    /// `downloadAttachment(attachmentId, serverId, preview, size, queued)`. With a size (and not a preview) the
    /// download reports its progress and `stopAttachmentDownload` can stop it.
    pub async fn download_attachment(
        &self,
        attachment_id: &str,
        server_id: &str,
        preview: bool,
        size: Option<u64>,
        queued: bool,
    ) -> Outcome<Attachment> {
        let inner = &self.0;
        let _operation = inner.owned()?;
        let server = lock(&inner.store).require(server_id)?;
        let stoppable = size.is_some() && !preview;
        let key = attachments::key(server.id(), attachment_id);
        let download = || async {
            let stopped = Arc::new(AtomicBool::new(false));
            let _stop_read = StopRead(Arc::clone(&stopped));
            let fetch = inner.fetch_attachment(&server, attachment_id, size, stopped);
            if stoppable { inner.stoppable(&key, fetch).await } else { fetch.await }
        };
        let load = inner.files.attachments.get(server.id(), attachment_id, download, preview, queued);
        if stoppable { inner.stoppable(&key, load).await } else { load.await }
    }

    /// `downloadAttachmentPreview(attachmentId, serverId)`: the host's small preview (in its own cache), or the
    /// whole attachment as a preview download when the host has no previews or the preview fails.
    pub async fn download_attachment_preview(&self, attachment_id: &str, server_id: &str) -> Outcome<Attachment> {
        let inner = &self.0;
        let _operation = inner.owned()?;
        if !inner.supports_capability(server_id, ATTACHMENT_PREVIEW_CAPABILITY) {
            return self.download_attachment(attachment_id, server_id, true, None, true).await;
        }
        let server = lock(&inner.store).require(server_id)?;
        let download = || async {
            let _operation = inner.owned()?;
            let url = http::resolve_url(
                server.api_url(),
                &format!("{ATTACHMENTS_ROUTE}/{}/preview", urls::encode_uri_component(attachment_id)),
            )?;
            let response = inner.client_fetch(&server, &url, FetchInit::get(), true, None, BodyRead::All).await?;
            let mime_type = response.content_type.clone().unwrap_or_else(|| "application/octet-stream".into());
            Ok(Attachment { bytes: Arc::new(response.body?), name: attachment_id.to_string(), mime_type })
        };
        match inner.files.previews.get(server.id(), attachment_id, download, true, true).await {
            Ok(preview) => Ok(preview),
            Err(_) => self.download_attachment(attachment_id, server_id, true, None, true).await,
        }
    }

    /// `downloadAgentAvatar(agentId, serverId, version?)`: the agent's picture; with a version, saved for the account.
    pub async fn download_agent_avatar(&self, agent_id: &str, server_id: &str, version: Option<&str>) -> Outcome<Picture> {
        let inner = &self.0;
        let _operation = inner.owned()?;
        let server = lock(&inner.store).require(server_id)?;
        let version = version.filter(|version| !version.is_empty());
        let route = format!("/v1/agents/{}/avatar", urls::encode_uri_component(agent_id));
        let params: Vec<(&str, &str)> = version.map(|version| ("v", version)).into_iter().collect();
        let url = route_url(&server, &route, &params)?;
        let download = inner.fetch_picture(&server, &url, "application/octet-stream");
        match version {
            Some(version) => inner.saved_picture(server.id(), "agent", agent_id, version, download).await,
            None => download.await,
        }
    }

    /// `downloadChannelImage(channelId, serverId, version)`: the channel's picture, saved for the account.
    pub async fn download_channel_image(&self, channel_id: &str, server_id: &str, version: &str) -> Outcome<Picture> {
        let inner = &self.0;
        let _operation = inner.owned()?;
        if !inner.supports_capability(server_id, CHANNEL_PICTURE_CAPABILITY) {
            return Err(Failure::text("error.team.channelPictureUnsupported"));
        }
        let server = lock(&inner.store).require(server_id)?;
        let url = route_url(&server, CHANNEL_IMAGE_ROUTE, &[("channelId", channel_id), ("v", version)])?;
        let download = async {
            let picture = inner.fetch_picture(&server, &url, "").await?;
            if !codebot_account::inputs::is_valid_avatar_image(&picture.mime_type, &picture.bytes) {
                return Err(Failure::plain("Channel image response is invalid."));
            }
            Ok(picture)
        };
        inner.saved_picture(server.id(), "channel", channel_id, version, download).await
    }

    /// `downloadServerLogo(serverId, version)`: the logo of the server's current logo version.
    pub async fn download_server_logo(&self, server_id: &str, version: &str) -> Outcome<Picture> {
        let inner = &self.0;
        let _operation = inner.owned()?;
        let server = lock(&inner.store).require(server_id)?;
        if server.logo_version().flatten() != Some(version) {
            return Err(Failure::plain("Server logo version is not current."));
        }
        let picture = if server.is_webrtc() {
            let download = inner.account_logo(server.id(), version);
            inner.saved_picture(server.id(), "server", server.id(), version, download).await?
        } else {
            let url = route_url(&server, TEAM_LOGO_ROUTE, &[("v", version)])?;
            inner.fetch_picture(&server, &url, "").await?
        };
        if !codebot_account::inputs::is_valid_avatar_image(&picture.mime_type, &picture.bytes) {
            return Err(Failure::plain("Server logo response is invalid."));
        }
        Ok(picture)
    }

    /// `forgetSavedPictures()`: every saved picture (at the sign-out).
    pub async fn forget_saved_pictures(&self) {
        self.0.pictures.clear().await;
    }

    /// `stopAttachmentDownload(attachmentId, serverId)`.
    pub fn stop_attachment_download(&self, attachment_id: &str, server_id: &str) {
        let stop = lock(&self.0.files.stops).get(&attachments::key(server_id, attachment_id)).map(|(_, stop)| Arc::clone(stop));
        if let Some(stop) = stop {
            stop.notify_one();
        }
    }

    /// `downloadSharedFile(sharedPath, serverId, maxBytes)`: the bytes and the file name.
    pub async fn download_shared_file(
        &self,
        shared_path: &str,
        server_id: &str,
        max_bytes: Option<u64>,
    ) -> Outcome<(Vec<u8>, String)> {
        let inner = &self.0;
        let _operation = inner.owned()?;
        let server = lock(&inner.store).require(server_id)?;
        let url = route_url(&server, SHARED_FILES_ROUTE, &[("path", shared_path)])?;
        let read = max_bytes.map_or(BodyRead::All, BodyRead::AtMost);
        let response = inner.client_fetch(&server, &url, FetchInit::get(), true, None, read).await?;
        let name = content_disposition_file_name(response.content_disposition.as_deref(), &basename(shared_path));
        Ok((response.body?, name))
    }

    /// `downloadWorkspaceFile(agentId, workspacePath, serverId, maxBytes, exactPath)`: the bytes and the file name.
    pub async fn download_workspace_file(
        &self,
        agent_id: &str,
        workspace_path: &str,
        server_id: &str,
        max_bytes: Option<u64>,
        exact_path: bool,
    ) -> Outcome<(Vec<u8>, String)> {
        let inner = &self.0;
        let _operation = inner.owned()?;
        let server = lock(&inner.store).require(server_id)?;
        let mut params = vec![("botId", agent_id), ("path", workspace_path)];
        if exact_path {
            params.push((WORKSPACE_FILE_EXACT_PATH_QUERY, "1"));
        }
        let url = route_url(&server, WORKSPACE_FILES_ROUTE, &params)?;
        let read = max_bytes.map_or(BodyRead::All, BodyRead::AtMost);
        let response = inner.client_fetch(&server, &url, FetchInit::get(), true, None, read).await?;
        let name = content_disposition_file_name(response.content_disposition.as_deref(), &basename(workspace_path));
        Ok((response.body?, name))
    }

    /// `stageAgentImport(serverId, bytes)`: the preview of an export staged on the host.
    pub async fn stage_agent_import(&self, server_id: &str, bytes: Vec<u8>) -> Outcome<Value> {
        let inner = &self.0;
        let _operation = inner.owned()?;
        let server = lock(&inner.store).require(server_id)?;
        let value = inner.post_json(&server, AGENT_IMPORT_STAGE_ROUTE, "application/zip", bytes).await?;
        decoded(remote_agent_import_preview(&value))
    }

    /// `stageAgentImportInParts(serverId, path, size)`: the export is sent in parts of 8 MiB, then staged.
    pub async fn stage_agent_import_in_parts(&self, server_id: &str, path: &str, size: u64) -> Outcome<Value> {
        let inner = &self.0;
        let _operation = inner.owned()?;
        let server = lock(&inner.store).require(server_id)?;
        let opened = inner
            .post_json(&server, AGENT_IMPORT_V2_OPEN_ROUTE, "application/json", json!({ "size": size }).to_string().into_bytes())
            .await?;
        let upload_id = opened
            .as_object()
            .and_then(|opened| opened.get("uploadId"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| Failure::plain("The server answered an invalid upload."))?;
        let file_path = path.to_string();
        let mut file = tokio::task::spawn_blocking(move || std::fs::File::open(&file_path))
            .await
            .map_err(|error| Failure::plain(error.to_string()))?
            .map_err(|error| io_failure_at(&error, "open", Some(path)))?;
        let mut offset = 0;
        while offset < size {
            let length = AGENT_IMPORT_V2_CHUNK_BYTES.min(size - offset) as usize;
            let (returned, part) = tokio::task::spawn_blocking(move || {
                use std::io::{Read, Seek, SeekFrom};
                let mut part = vec![0_u8; length];
                let read = file.seek(SeekFrom::Start(offset)).and_then(|_| file.read(&mut part)).map(|read| {
                    part.truncate(read);
                    part
                });
                (file, read)
            })
            .await
            .map_err(|error| Failure::plain(error.to_string()))?;
            file = returned;
            let part = part.map_err(|error| io_failure_at(&error, "read", None))?;
            if part.is_empty() {
                return Err(Failure::text("error.import.exportChanged"));
            }
            let read = part.len() as u64;
            let route = format!(
                "{AGENT_IMPORT_V2_CHUNK_ROUTE}?{}",
                url::form_urlencoded::Serializer::new(String::new())
                    .append_pair("upload", &upload_id)
                    .append_pair("offset", &offset.to_string())
                    .finish()
            );
            inner.post_json(&server, &route, "application/zip", part).await?;
            offset += read;
        }
        drop(file);
        let value = inner
            .post_json(
                &server,
                AGENT_IMPORT_V2_STAGE_ROUTE,
                "application/json",
                codebot_team::js::stringify(&json!({ "uploadId": upload_id })).into_bytes(),
            )
            .await?;
        decoded(remote_agent_import_preview(&value))
    }

    /// `stageInstanceTransfer(serverId, bytes)`: the preview of a transfer staged on the host.
    pub async fn stage_instance_transfer(&self, server_id: &str, bytes: Vec<u8>) -> Outcome<Value> {
        let inner = &self.0;
        let _operation = inner.owned()?;
        let server = lock(&inner.store).require(server_id)?;
        let value = inner.post_json(&server, INSTANCE_TRANSFER_STAGE_ROUTE, "application/zip", bytes).await?;
        decoded(remote_instance_transfer_preview(&value))
    }

    /// `downloadInstanceTransfer(serverId, input)`: the transfer archive of the host.
    pub async fn download_instance_transfer(&self, server_id: &str, input: &Value) -> Outcome<Vec<u8>> {
        let inner = &self.0;
        let _operation = inner.owned()?;
        let server = lock(&inner.store).require(server_id)?;
        let url = http::resolve_url(server.api_url(), INSTANCE_TRANSFER_EXPORT_ROUTE)?;
        let body = codebot_team::js::stringify(input).into_bytes();
        let response = inner
            .client_fetch(
                &server,
                &url,
                FetchInit::post("application/json", body),
                true,
                Some(AGENT_IMPORT_UPLOAD_TIMEOUT_MS),
                BodyRead::All,
            )
            .await?;
        response.body
    }

    /// `sendInstanceTransferPart(serverId, { uploadId, index, sha256 }, bytes)`.
    pub async fn send_instance_transfer_part(&self, server_id: &str, part: &Value, bytes: Vec<u8>) -> Outcome<()> {
        let inner = &self.0;
        let _operation = inner.owned()?;
        let server = lock(&inner.store).require(server_id)?;
        let field = |name: &str| js_string(part.get(name).unwrap_or(&Value::Null));
        let (upload_id, index, sha256) = (field("uploadId"), field("index"), field("sha256"));
        let url = route_url(&server, INSTANCE_TRANSFER_UPLOAD_CHUNK_ROUTE, &[
            ("uploadId", &upload_id),
            ("index", &index),
            ("sha256", &sha256),
        ])?;
        inner
            .client_fetch(
                &server,
                &url,
                FetchInit::post("application/octet-stream", bytes),
                true,
                Some(INSTANCE_TRANSFER_PART_TIMEOUT_MS),
                BodyRead::All,
            )
            .await?;
        Ok(())
    }

    /// `readInstanceTransferPart(serverId, { exportId, index })`: the bytes of one part of the host's archive.
    pub async fn read_instance_transfer_part(&self, server_id: &str, export_id: &str, index: u32) -> Outcome<Vec<u8>> {
        let inner = &self.0;
        let _operation = inner.owned()?;
        let server = lock(&inner.store).require(server_id)?;
        let url = http::resolve_url(server.api_url(), INSTANCE_TRANSFER_EXPORT_CHUNK_ROUTE)?;
        let body = codebot_team::js::stringify(&json!({ "exportId": export_id, "index": index })).into_bytes();
        let response = inner
            .client_fetch(
                &server,
                &url,
                FetchInit::post("application/json", body),
                true,
                Some(INSTANCE_TRANSFER_PART_TIMEOUT_MS),
                BodyRead::All,
            )
            .await?;
        response.body
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_names_come_from_the_content_disposition() {
        assert_eq!(content_disposition_file_name(Some("attachment; filename*=UTF-8''r%C3%A9sum%C3%A9.pdf"), "x"), "résumé.pdf");
        assert_eq!(content_disposition_file_name(Some("attachment; FILENAME*=utf-8''a%20b; size=3"), "x"), "a b");
        assert_eq!(content_disposition_file_name(Some("attachment; filename*=UTF-8''bad%E0"), "fallback"), "fallback");
        assert_eq!(content_disposition_file_name(Some("attachment; filename=\"plain.txt\""), "fallback"), "fallback");
        assert_eq!(content_disposition_file_name(None, "fallback"), "fallback");
        assert_eq!(basename("notes/today/"), "today");
        assert_eq!(basename("a.txt"), "a.txt");
    }

    #[test]
    fn previews_are_decoded_as_the_contract_decodes_them() {
        let agent = json!({ "key": "ada", "name": "Ada", "title": "", "description": "", "avatarUrl": "https://x",
            "skillCount": 1, "routineCount": 0, "memoryCount": 2, "fileCount": 3, "fileBytes": 4, "nameExists": false,
            "extra": true });
        let preview = json!({ "token": "t", "sourceApp": "grok", "exportedAt": null, "agents": [agent],
            "channels": [{ "key": "c", "name": "C", "title": "", "memberKeys": ["ada"], "leadKey": "ada",
                "memoryCount": 0, "routineCount": 0 }], "warnings": [] });
        let decoded = remote_agent_import_preview(&preview).unwrap();
        assert_eq!(decoded["agents"][0]["avatarUrl"], Value::Null);
        assert_eq!(decoded["agents"][0].get("extra"), None);
        let mut bad = preview.clone();
        bad["channels"][0]["leadKey"] = json!("bob");
        assert_eq!(remote_agent_import_preview(&bad), Err("Invalid imported channel.".into()));
        let mut bad = preview.clone();
        bad["agents"][0]["fileBytes"] = json!(-1);
        assert_eq!(remote_agent_import_preview(&bad), Err("Invalid imported agent.".into()));
        let transfer = json!({ "token": "t", "appVersion": "1.0.0", "exportedAt": "x", "agents": [preview["agents"][0]],
            "hasSettings": true, "hasServerPreferences": false, "warnings": ["w"] });
        let decoded = remote_instance_transfer_preview(&transfer).unwrap();
        assert_eq!(decoded["hasServerPreferences"], false);
        assert_eq!(remote_instance_transfer_preview(&json!({ "agents": 1 })), Err("Invalid transfer preview.".into()));
    }

    #[test]
    fn error_answers_become_request_failures() {
        let answer = |status: u16, content_type: &str, body: &str| FileResponse {
            status,
            content_type: Some(content_type.into()),
            content_disposition: None,
            body: Ok(body.as_bytes().to_vec()),
        };
        assert_eq!(
            response_error(&answer(404, "application/json", r#"{"error":"Gone."}"#), "GET", "/v1/attachments/a"),
            Failure::request(404, "Gone.", None)
        );
        assert_eq!(
            response_error(&answer(502, "text/html", "<html>"), "GET", "/v1/attachments/a"),
            Failure::request(502, "Remote server request failed (502).", None)
        );
        assert_eq!(
            response_error(&answer(502, "application/json; charset=utf-8", "<html>"), "GET", "/v1/attachments/a"),
            Failure::protocol(ProtocolCode::ProtocolError, text("error.remote.unsafeData"))
        );
        assert_eq!(
            response_error(&answer(400, "application/json", r#"{"error":"x","code":"nope"}"#), "GET", "/v1/a"),
            Failure::protocol(ProtocolCode::ProtocolError, text("error.remote.unsafeData"))
        );
    }
}
