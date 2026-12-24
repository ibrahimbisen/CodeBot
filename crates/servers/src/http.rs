//! `remote-server-http.ts`: one JSON request to a host over HTTP (`requestJson`), with the team protocol codecs, the
//! protocol and capability headers, the error envelope and the answer decoder.
//!
//! `fetch` runs on the blocking pool with `ureq` (as the other crates of this app do). Its failures are those of
//! Node's `fetch`: a host that cannot be reached is a `TypeError` (`fetch failed`), the timeout (15 seconds unless
//! the call gives another) is the `DOMException` named `TimeoutError`.
use crate::error::{Failure, Outcome, ProtocolCode};
use crate::js;
use crate::texts::{format_text, text};
use codebot_team::side::{SideOptions, team_side_route_codec};
use codebot_team::webrtc_adapter::{HttpCodecOptions, team_http_codec};
use serde_json::{Map, Value};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

/// `REMOTE_REQUEST_TIMEOUT_MS`.
pub const REQUEST_TIMEOUT_MS: u64 = 15_000;

/// `SKILL_LEARNING_CAPABILITY`.
pub const SKILL_LEARNING_CAPABILITY: &str = "skill-learning-v1";
/// `TEAM_PROMPT_DETAIL_CAPABILITY`.
pub const PROMPT_DETAIL_CAPABILITY: &str = "prompt-detail-v1";

/// A decoder of a host's answer (`ResponseDecoder<T>`); its error text is not shown (the failure is
/// `error.remote.unsafeData`).
pub type Decoder = Arc<dyn Fn(Value) -> Result<Value, String> + Send + Sync>;

/// The decoder that keeps the value.
pub fn keep() -> Decoder {
    Arc::new(Ok)
}

/// `RemoteJsonRequestOptions`.
#[derive(Debug, Clone, Default)]
pub struct JsonRequest {
    pub method: Option<String>,
    pub body: Option<Value>,
    pub token: Option<String>,
    pub protocol: Option<i64>,
    pub app_version: Option<String>,
    pub capabilities: Option<Vec<String>>,
    pub preserve_semantic_tags: Option<bool>,
    pub agent_create_model: Option<bool>,
    pub timeout_ms: Option<u64>,
}

/// A raw HTTP answer. `body` is `None` when the body could not be read (`response.json()` rejects).
#[derive(Debug, Clone)]
pub struct RawResponse {
    pub status: u16,
    pub content_type: Option<String>,
    pub body: Option<Vec<u8>>,
}

/// One HTTP request, as `fetch` makes it.
#[derive(Debug, Clone)]
pub struct RawRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub timeout: Duration,
}

fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        let config = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .tls_config(codebot_tls::for_ureq())
            .max_redirects(20)
            .user_agent("node")
            .build();
        ureq::Agent::new_with_config(config)
    })
}

fn run<S: ureq::AsSendBody>(request: ureq::http::Request<S>, timeout: Duration) -> Result<ureq::http::Response<ureq::Body>, ureq::Error> {
    agent().run(agent().configure_request(request).timeout_global(Some(timeout)).build())
}

fn send_blocking(request: RawRequest) -> Outcome<RawResponse> {
    let mut builder = ureq::http::Request::builder().method(request.method.as_str()).uri(request.url.as_str());
    for (name, value) in &request.headers {
        builder = builder.header(name.as_str(), value.as_str());
    }
    let invalid = |_| Failure::Type("fetch failed".into());
    let result = match request.body {
        Some(body) => run(builder.body(body).map_err(invalid)?, request.timeout),
        None => run(builder.body(()).map_err(invalid)?, request.timeout),
    };
    let mut response = result.map_err(transport_failure)?;
    let status = response.status().as_u16();
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let body = response.body_mut().with_config().limit(u64::MAX).read_to_vec().ok();
    Ok(RawResponse { status, content_type, body })
}

fn transport_failure(error: ureq::Error) -> Failure {
    match error {
        ureq::Error::Timeout(_) => Failure::Timeout,
        _ => Failure::Type("fetch failed".into()),
    }
}

/// `fetch(url, init)` with `AbortSignal.timeout(timeoutMs)`.
pub async fn fetch(request: RawRequest) -> Outcome<RawResponse> {
    tokio::task::spawn_blocking(move || send_blocking(request))
        .await
        .map_err(|_| Failure::Type("fetch failed".into()))?
}

/// How [`fetch_file`] reads the body of a successful answer (2xx). The body of any other answer is read whole.
pub enum BodyRead {
    /// `response.arrayBuffer()`.
    All,
    /// `fileResponseBytes(response, maxBytes)`: a `content-length` above `max`, or more bytes than `max`, fails with
    /// `error.attachment.previewTooLarge`.
    AtMost(u64),
    /// `countedResponseBytes(response, progress, signal)`: `on_progress(received, total)` first with 0, then after
    /// each part. The total is the `content-length` when it is a positive integer, else `size`. The read ends with a
    /// failure when `stopped` is set.
    Counted { size: u64, on_progress: Box<dyn FnMut(u64, u64) + Send>, stopped: Arc<std::sync::atomic::AtomicBool> },
}

/// An answer of [`fetch_file`]. `body` is the failure of the body read when it failed (outside `fetch`, as the TS
/// reads the body after `RemoteServerClient.fetch`).
#[derive(Debug, Clone)]
pub struct FileResponse {
    pub status: u16,
    pub content_type: Option<String>,
    pub content_disposition: Option<String>,
    pub body: Outcome<Vec<u8>>,
}

impl FileResponse {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

/// `Number(text)` of a header (`Number(null)` is 0, a text that is not a number is `NaN`).
fn header_number(value: Option<&str>) -> f64 {
    match value.map(str::trim) {
        None | Some("") => 0.0,
        Some(text) => text.parse::<f64>().unwrap_or(f64::NAN),
    }
}

fn read_body(reader: &mut dyn std::io::Read, read: BodyRead, content_length: f64) -> Outcome<Vec<u8>> {
    use std::sync::atomic::Ordering;
    let terminated = |_| Failure::Type("terminated".into());
    match read {
        BodyRead::All => {
            let mut bytes = Vec::new();
            reader.read_to_end(&mut bytes).map_err(terminated)?;
            Ok(bytes)
        }
        BodyRead::AtMost(max) => {
            if content_length > max as f64 {
                return Err(Failure::text("error.attachment.previewTooLarge"));
            }
            let mut bytes = Vec::new();
            reader.read_to_end(&mut bytes).map_err(terminated)?;
            if bytes.len() as u64 > max {
                return Err(Failure::text("error.attachment.previewTooLarge"));
            }
            Ok(bytes)
        }
        BodyRead::Counted { size, mut on_progress, stopped } => {
            const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;
            let total = if content_length.fract() == 0.0 && content_length > 0.0 && content_length <= MAX_SAFE_INTEGER {
                content_length as u64
            } else {
                size
            };
            let mut bytes = Vec::new();
            let mut part = vec![0_u8; 64 * 1024];
            on_progress(0, total);
            loop {
                if stopped.load(Ordering::SeqCst) {
                    return Err(Failure::Type("terminated".into()));
                }
                let read = match reader.read(&mut part) {
                    Ok(0) => break,
                    Ok(read) => read,
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(error) => return Err(terminated(error)),
                };
                bytes.extend_from_slice(&part[..read]);
                on_progress((bytes.len() as u64).min(total), total);
            }
            Ok(bytes)
        }
    }
}

fn send_file_blocking(request: RawRequest, read: BodyRead) -> Outcome<FileResponse> {
    let mut builder = ureq::http::Request::builder().method(request.method.as_str()).uri(request.url.as_str());
    for (name, value) in &request.headers {
        builder = builder.header(name.as_str(), value.as_str());
    }
    let invalid = |_| Failure::Type("fetch failed".into());
    let result = match request.body {
        Some(body) => run(builder.body(body).map_err(invalid)?, request.timeout),
        None => run(builder.body(()).map_err(invalid)?, request.timeout),
    };
    let mut response = result.map_err(transport_failure)?;
    let status = response.status().as_u16();
    let header = |name: &str| response.headers().get(name).and_then(|value| value.to_str().ok()).map(str::to_string);
    let content_type = header("content-type");
    let content_disposition = header("content-disposition");
    let content_length = header_number(header("content-length").as_deref());
    let mut reader = response.body_mut().as_reader();
    let read = if (200..300).contains(&status) { read } else { BodyRead::All };
    let body = read_body(&mut reader, read, content_length);
    Ok(FileResponse { status, content_type, content_disposition, body })
}

/// `fetch(url, init)` of a file or an upload (`RemoteServerClient.fetch` over HTTP), with the body read as `read`
/// says. A failed read of a 2xx body is the `TypeError` `terminated` of Node's `fetch`.
pub async fn fetch_file(request: RawRequest, read: BodyRead) -> Outcome<FileResponse> {
    tokio::task::spawn_blocking(move || send_file_blocking(request, read))
        .await
        .map_err(|_| Failure::Type("fetch failed".into()))?
}

/// `isJsonContentType(contentType)`.
pub fn is_json_content_type(content_type: Option<&str>) -> bool {
    let mime = content_type.map(|value| value.split(';').next().unwrap_or_default().trim().to_ascii_lowercase());
    matches!(mime.as_deref(), Some("application/json")) || mime.is_some_and(|mime| mime.ends_with("+json"))
}

/// `new URL(path, apiUrl).toString()`.
pub fn resolve_url(api_url: &str, path: &str) -> Outcome<String> {
    url::Url::parse(api_url)
        .and_then(|base| base.join(path))
        .map(|url| url.to_string())
        .map_err(|_| Failure::Type("Invalid URL".into()))
}

pub(crate) fn side_options() -> SideOptions {
    SideOptions {
        history_extent: true,
        channel_attention: true,
        agent_task_ui_blocks: true,
        channel_isolation: true,
        channel_picture: true,
        channel_browser: true,
        channel_seen_subtasks: true,
        channel_task_waits: true,
        mcp_many_servers: true,
        provider_many_accounts: true,
        provider_account_usage_details: true,
        routine_results_whatsapp: true,
        storage_workflow_files: true,
        group_chat: true,
    }
}

pub(crate) fn request_side_options() -> SideOptions {
    SideOptions {
        channel_isolation: true,
        channel_picture: true,
        channel_browser: true,
        provider_many_accounts: true,
        group_chat: true,
        ..SideOptions::default()
    }
}

fn unsafe_data() -> Failure {
    Failure::protocol(ProtocolCode::ProtocolError, text("error.remote.unsafeData"))
}

/// `requestJson(apiUrl, path, decoder, options)`.
pub async fn request_json(api_url: &str, path: &str, decoder: &Decoder, options: &JsonRequest) -> Outcome<Value> {
    let method = options.method.clone().unwrap_or_else(|| if options.body.is_none() { "GET" } else { "POST" }.into());
    let side = team_side_route_codec(path);
    let codec = team_http_codec(options.protocol);
    let body: Option<String> = match &options.body {
        None => None,
        Some(value) => match side {
            Some(side) => Some(js::stringify(&side.request(path, value, &request_side_options()).map_err(|error| Failure::plain(error.0))?)),
            None => {
                let mut codec_options = HttpCodecOptions::default();
                codec_options.response.preserve_semantic_tags = options.preserve_semantic_tags.unwrap_or(false);
                codec_options.agent_create_model = options.agent_create_model.unwrap_or(false);
                Some(codec.encode_request(&method, path, value, &codec_options).map_err(|error| Failure::plain(error.0))?)
            }
        },
    };
    let mut headers = vec![("Accept".to_string(), "application/json".to_string())];
    if options.body.is_some() {
        headers.push(("Content-Type".into(), "application/json".into()));
    }
    if let Some(token) = options.token.as_deref().filter(|token| !token.is_empty()) {
        headers.push(("Authorization".into(), format!("Bearer {token}")));
    }
    if let Some(protocol) = options.protocol.filter(|protocol| *protocol != 0) {
        headers.push((codebot_team::capabilities::TEAM_PROTOCOL_VERSION_HEADER.into(), protocol.to_string()));
    }
    if let Some(version) = options.app_version.as_deref().filter(|version| !version.is_empty()) {
        headers.push((codebot_team::capabilities::TEAM_APP_VERSION_HEADER.into(), version.to_string()));
    }
    if let Some(capabilities) = &options.capabilities {
        headers.extend(codebot_team::support::capability_headers(options.protocol, capabilities));
    }
    let response = fetch(RawRequest {
        method: method.clone(),
        url: resolve_url(api_url, path)?,
        headers,
        body: body.map(String::into_bytes),
        timeout: Duration::from_millis(options.timeout_ms.unwrap_or(REQUEST_TIMEOUT_MS)),
    })
    .await?;
    let ok = (200..300).contains(&response.status);
    let mut value: Option<Value> = None;
    if response.status != 204 {
        let text_body = response.body.as_deref().map(String::from_utf8_lossy);
        let parsed = text_body.as_deref().and_then(|text| js::parse(text.strip_prefix('\u{feff}').unwrap_or(text)));
        match parsed {
            Some(parsed) => value = Some(parsed),
            None if ok => {
                return Err(if is_json_content_type(response.content_type.as_deref()) {
                    Failure::protocol(ProtocolCode::ProtocolError, text("error.remote.invalidData"))
                } else {
                    Failure::Type("The reply did not come from the host.".into())
                });
            }
            None => {}
        }
    }
    if let Some(input) = value.take() {
        let decoded = match side {
            Some(side) => side.response(path, response.status, &input, &side_options()),
            None => codec.decode_response(&method, path, response.status, &input),
        };
        let mut decoded = decoded.map_err(|_| unsafe_data())?;
        let capabilities = options.capabilities.as_deref().unwrap_or_default();
        if capabilities.iter().any(|capability| capability == SKILL_LEARNING_CAPABILITY) {
            add_skill_suggestion_names(&mut decoded, &input);
        }
        if capabilities.iter().any(|capability| capability == PROMPT_DETAIL_CAPABILITY) {
            add_prompt_question_details(&mut decoded, &input);
        }
        value = Some(decoded);
    }
    if !ok {
        let record = value.as_ref().and_then(Value::as_object);
        let message = record
            .and_then(|record| record.get("error"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format_text("error.remote.requestFailedStatus", &[("status", &response.status.to_string())]));
        let code = record.and_then(|record| record.get("code")).and_then(Value::as_str).map(str::to_string);
        return Err(Failure::request(response.status, message, code));
    }
    // `decoder(undefined)` for a 204: decoders of empty answers accept it; the others fail.
    decoder(value.unwrap_or(Value::Null)).map_err(|_| unsafe_data())
}

/// `decodeVoid`: an empty answer (`undefined` or `null`).
pub fn decode_void() -> Decoder {
    Arc::new(|value| if value.is_null() { Ok(Value::Null) } else { Err("The remote server returned data.".into()) })
}

/// `acceptEmpty`.
pub fn accept_empty() -> Decoder {
    Arc::new(|_| Ok(Value::Null))
}

const MAXIMUM_DEPTH: usize = 12;

fn skill_question_id(value: &Map<String, Value>) -> Option<String> {
    let id = value.get("id")?.as_str()?;
    let item_type = value.get("itemType")?.as_str()?;
    item_type.starts_with("skill-suggestion:").then(|| id.to_string())
}

fn is_skill_suggestion(value: &Value) -> Option<&str> {
    let name = value.as_object()?.get("name")?.as_str()?;
    (js::utf16_len(name) <= 200 && !codebot_team::js::js_trim(name).is_empty()).then_some(name)
}

fn collect_skill_names(value: &Value, into: &mut Vec<(String, String)>, depth: usize) {
    if depth > MAXIMUM_DEPTH {
        return;
    }
    match value {
        Value::Array(items) => items.iter().for_each(|item| collect_skill_names(item, into, depth + 1)),
        Value::Object(record) => {
            if let Some(id) = skill_question_id(record)
                && let Some(name) = record.get("skillSuggestion").and_then(is_skill_suggestion)
            {
                into.retain(|(known, _)| *known != id);
                into.push((id, name.to_string()));
            }
            record.values().for_each(|item| collect_skill_names(item, into, depth + 1));
        }
        _ => {}
    }
}

fn apply_skill_names(value: &mut Value, names: &[(String, String)], depth: usize) {
    if depth > MAXIMUM_DEPTH {
        return;
    }
    match value {
        Value::Array(items) => items.iter_mut().for_each(|item| apply_skill_names(item, names, depth + 1)),
        Value::Object(record) => {
            if let Some(id) = skill_question_id(record)
                && let Some((_, name)) = names.iter().find(|(known, _)| *known == id)
            {
                record.insert("skillSuggestion".into(), serde_json::json!({ "name": name }));
            }
            record.values_mut().for_each(|item| apply_skill_names(item, names, depth + 1));
        }
        _ => {}
    }
}

/// `addSkillSuggestionNames(target, source)`.
pub fn add_skill_suggestion_names(target: &mut Value, source: &Value) {
    let mut names = Vec::new();
    collect_skill_names(source, &mut names, 0);
    if !names.is_empty() {
        apply_skill_names(target, &names, 0);
    }
}

fn prompt_prefix(prompt: &Map<String, Value>) -> Option<Vec<Value>> {
    let request_id = prompt.get("requestId").filter(|id| id.is_string() || id.is_number())?;
    let agent_id = prompt
        .get("agentId")
        .filter(|id| id.is_string())
        .or_else(|| prompt.get("botId").filter(|id| id.is_string()))
        .cloned()
        .unwrap_or(Value::Null);
    let field = |key: &str| prompt.get(key).cloned().unwrap_or(Value::Null);
    Some(vec![Value::String("prompt".into()), agent_id, field("threadId"), field("turnId"), request_id.clone()])
}

fn question_key(prefix: &[Value], id: &str) -> String {
    let mut parts = prefix.to_vec();
    parts.push(Value::String(id.to_string()));
    js::stringify(&Value::Array(parts))
}

fn each_question(value: &mut Value, visit: &mut dyn FnMut(&str, &mut Map<String, Value>), depth: usize) {
    if depth > MAXIMUM_DEPTH {
        return;
    }
    match value {
        Value::Array(items) => items.iter_mut().for_each(|item| each_question(item, visit, depth + 1)),
        Value::Object(record) => {
            let message_prompt = record.get("id").and_then(Value::as_str).map(str::to_string).filter(|_| {
                record.get("questionPrompt").is_some_and(Value::is_object)
            });
            let mut visit_list = |prefix: Vec<Value>, questions: &mut Value| {
                if let Value::Array(items) = questions {
                    for question in items {
                        if let Value::Object(question) = question
                            && let Some(id) = question.get("id").and_then(Value::as_str).map(str::to_string)
                        {
                            visit(&question_key(&prefix, &id), question);
                        }
                    }
                }
            };
            if let Some(message_id) = &message_prompt {
                if let Some(Value::Object(prompt)) = record.get_mut("questionPrompt")
                    && let Some(questions) = prompt.get_mut("questions")
                {
                    visit_list(vec![Value::String("message".into()), Value::String(message_id.clone())], questions);
                }
            } else if record.get("questions").is_some_and(Value::is_array)
                && let Some(prefix) = prompt_prefix(record)
                && let Some(questions) = record.get_mut("questions")
            {
                visit_list(prefix, questions);
            }
            for (key, child) in record.iter_mut() {
                if message_prompt.is_some() && key == "questionPrompt" {
                    continue;
                }
                each_question(child, visit, depth + 1);
            }
        }
        _ => {}
    }
}

/// `addPromptQuestionDetails(target, source)`.
pub fn add_prompt_question_details(target: &mut Value, source: &Value) {
    let mut details: Vec<(String, String)> = Vec::new();
    let mut source = source.clone();
    each_question(
        &mut source,
        &mut |key, question| {
            if let Some(detail) = question.get("detail").and_then(Value::as_str)
                && !detail.is_empty()
                && js::utf16_len(detail) <= 2_000
            {
                details.retain(|(known, _)| known != key);
                details.push((key.to_string(), detail.to_string()));
            }
        },
        0,
    );
    if details.is_empty() {
        return;
    }
    each_question(
        target,
        &mut |key, question| {
            if let Some((_, detail)) = details.iter().find(|(known, _)| known == key) {
                question.insert("detail".into(), Value::String(detail.clone()));
            }
        },
        0,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn json_content_types() {
        assert!(is_json_content_type(Some("application/json; charset=utf-8")));
        assert!(is_json_content_type(Some("application/problem+json")));
        assert!(!is_json_content_type(Some("text/html")));
        assert!(!is_json_content_type(None));
    }

    #[test]
    fn skill_names_and_prompt_details_are_copied() {
        let source = json!({"items": [{"id": "q1", "itemType": "skill-suggestion:create", "skillSuggestion": {"name": "Deploy"}},
            {"requestId": 3, "agentId": "a", "questions": [{"id": "x", "detail": "More"}]}]});
        let mut target = json!({"items": [{"id": "q1", "itemType": "skill-suggestion:create"},
            {"requestId": 3, "agentId": "a", "questions": [{"id": "x"}]}]});
        add_skill_suggestion_names(&mut target, &source);
        add_prompt_question_details(&mut target, &source);
        assert_eq!(target["items"][0]["skillSuggestion"], json!({"name": "Deploy"}));
        assert_eq!(target["items"][1]["questions"][0]["detail"], "More");
    }
}
