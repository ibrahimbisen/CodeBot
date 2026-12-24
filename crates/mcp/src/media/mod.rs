//! Pictures and videos that a media service makes on its credits, over the service's MCP server and the person's
//! sign-in there (src/backend/workflows/mcp-media.ts, sunra-media.ts, higgsfield-media.ts, media-catalog.ts).
mod catalog;
mod higgsfield;
mod higgsfield_catalog;
mod sunra;

#[cfg(test)]
mod tests;

pub use catalog::{MediaCatalog, ServiceModels};

use crate::client::{Client, RequestOptions};
use crate::fetch::{FetchRequest, FetchResponse, Redirect, SharedFetch};
use crate::http::HttpTransport;
use crate::js::JsRecord;
use crate::{BoxFuture, Failure};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

pub const SUNRA_MCP_HOST: &str = "mcp.sunra.ai";
pub const HIGGSFIELD_MCP_HOST: &str = "mcp.higgsfield.ai";

/// `ATTACHMENT_LIMITS.fileBytes`.
const FILE_BYTES: usize = 100 * 1024 * 1024;
const REASON_LIMIT: usize = 300;
const DOWNLOAD_REDIRECTS: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Service {
    Sunra,
    Higgsfield,
}

impl Service {
    pub const ALL: [Service; 2] = [Service::Sunra, Service::Higgsfield];

    pub fn id(self) -> &'static str {
        match self {
            Service::Sunra => "sunra",
            Service::Higgsfield => "higgsfield",
        }
    }

    pub fn of(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|service| service.id() == id)
    }

    pub fn host(self) -> &'static str {
        match self {
            Service::Sunra => SUNRA_MCP_HOST,
            Service::Higgsfield => HIGGSFIELD_MCP_HOST,
        }
    }

    fn not_signed_in(self) -> MediaError {
        MediaError::of(match self {
            Service::Sunra => "error.workflow.sunraSignIn",
            Service::Higgsfield => "error.workflow.higgsfieldSignIn",
        })
    }

    fn timed_out(self) -> MediaError {
        MediaError::of(match self {
            Service::Sunra => "error.workflow.sunraTimeout",
            Service::Higgsfield => "error.workflow.higgsfieldTimeout",
        })
    }
}

/// A failure as the key of its text; `reason` is the service's own message (the `{reason}` of the text).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaError {
    pub key: &'static str,
    pub reason: Option<String>,
}

impl MediaError {
    pub fn of(key: &'static str) -> Self {
        Self { key, reason: None }
    }

    fn with(key: &'static str, reason: String) -> Self {
        Self { key, reason: Some(reason) }
    }
}

fn failed() -> MediaError {
    MediaError::of("error.workflow.mediaFailed")
}

type Token = Arc<dyn Fn() -> BoxFuture<'static, Result<Option<String>, Failure>> + Send + Sync>;
type Refresh = Arc<dyn Fn(String) -> BoxFuture<'static, Result<Option<String>, Failure>> + Send + Sync>;

/// One signed-in account of a media service (`McpServiceSignIn`).
#[derive(Clone)]
pub struct SignIn {
    pub id: String,
    pub name: Option<String>,
    pub url: String,
    pub token: Token,
    pub refresh: Refresh,
}

/// How the services are reached: `service` for the MCP server, `files` for uploads and downloads (public hosts only).
#[derive(Clone)]
pub struct Network {
    pub service: SharedFetch,
    pub files: SharedFetch,
}

impl Network {
    pub fn system() -> Self {
        Self { service: crate::fetch::global(), files: crate::fetch::public_only() }
    }
}

/// An input file of a media step; `role` is `first`, `last`, `reference` or `file` (a video or sound).
#[derive(Debug, Clone)]
pub struct InputFile {
    pub role: String,
    pub path: String,
    pub mime_type: String,
}

/// What a media step asks for. `specs` is `WorkflowMediaSpecs`.
#[derive(Debug, Clone)]
pub struct MediaRequest {
    pub video: bool,
    pub model: String,
    /// The catalog id (`sunra-...`, `higgsfield-...`).
    pub catalog_id: String,
    pub prompt: String,
    pub specs: Value,
    pub files: Vec<InputFile>,
}

/// The made file.
#[derive(Debug, Clone)]
pub struct MadeFile {
    pub bytes: Vec<u8>,
    pub mime_type: String,
    pub extension: String,
}

fn media_reason(value: &Value) -> Option<String> {
    let text = value.as_str()?.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() {
        return None;
    }
    Some(if text.chars().count() > REASON_LIMIT { format!("{}…", text.chars().take(REASON_LIMIT - 1).collect::<String>()) } else { text })
}

fn media_text(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !text.is_empty())
}

fn credit_count(value: &Value) -> Option<u64> {
    value.as_f64().filter(|count| count.is_finite() && *count >= 0.0).map(|count| count.floor() as u64)
}

fn is_https(value: &str) -> bool {
    url::Url::parse(value).is_ok_and(|url| url.scheme() == "https" && url.username().is_empty() && url.password().is_none())
}

const MEDIA_TYPES: [(&str, &str); 6] = [
    ("image/png", "png"),
    ("image/jpeg", "jpg"),
    ("image/webp", "webp"),
    ("video/mp4", "mp4"),
    ("video/webm", "webm"),
    ("video/quicktime", "mov"),
];

const AUDIO_TYPES: [(&str, &str); 7] = [
    ("audio/mpeg", "mp3"),
    ("audio/mp3", "mp3"),
    ("audio/wav", "wav"),
    ("audio/x-wav", "wav"),
    ("audio/mp4", "m4a"),
    ("audio/x-m4a", "m4a"),
    ("audio/ogg", "ogg"),
];

fn extension_of(mime_type: &str) -> String {
    MEDIA_TYPES
        .iter()
        .chain(AUDIO_TYPES.iter())
        .find(|(known, _)| *known == mime_type)
        .map(|(_, extension)| (*extension).to_owned())
        .unwrap_or_else(|| mime_type.split('/').nth(1).unwrap_or("png").to_owned())
}

/// The answer of a tool: its JSON value, or the text of its error.
fn tool_value(result: &Value) -> Result<Value, Option<String>> {
    let text = result["content"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|block| block["type"] == "text")
        .and_then(|block| block["text"].as_str());
    let parsed = if result["structuredContent"].is_object() {
        Some(result["structuredContent"].clone())
    } else {
        text.and_then(|text| serde_json::from_str::<Value>(text).ok()).filter(Value::is_object)
    };
    if result["isError"] == true {
        let reason = match &parsed {
            Some(parsed) => ["error_hint", "message", "error"].iter().map(|key| &parsed[*key]).find(|value| !value.is_null()).and_then(media_reason),
            None => text.and_then(|text| media_reason(&json!(text))),
        };
        return Err(reason);
    }
    Ok(parsed.unwrap_or(Value::Null))
}

/// A connected MCP client of a service.
struct Session {
    client: Client,
    service: Service,
}

const CALL_TIMEOUT: Duration = Duration::from_secs(120);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

fn unauthorized(failure: &Failure) -> bool {
    failure.class == "UnauthorizedError" || format!("{:?}", failure.code).contains("401")
}

async fn connect_with(network: &Network, url: &str, token: &str) -> Result<Client, Failure> {
    let mut headers = JsRecord::new();
    headers.set("Authorization", &format!("Bearer {token}"));
    let transport = Arc::new(HttpTransport::new(url, headers, Arc::clone(&network.service), None));
    let client = Client::new("codebot", "1");
    match tokio::time::timeout(CONNECT_TIMEOUT, client.connect(transport, None)).await {
        Ok(Ok(())) => Ok(client),
        Ok(Err(failure)) => Err(failure),
        Err(_) => Err(Failure::type_error("fetch failed")),
    }
}

/// `connectSignedIn`: a refused token is refreshed once.
async fn connect(network: &Network, service: Service, sign_in: &SignIn) -> Result<Session, MediaError> {
    let token = (sign_in.token)().await.ok().flatten().ok_or_else(|| service.not_signed_in())?;
    let client = match connect_with(network, &sign_in.url, &token).await {
        Ok(client) => client,
        Err(failure) if unauthorized(&failure) => {
            let next = (sign_in.refresh)(token).await.ok().flatten().ok_or_else(|| service.not_signed_in())?;
            connect_with(network, &sign_in.url, &next).await.map_err(|_| service.not_signed_in())?
        }
        Err(failure) => {
            tracing::warn!(service = service.id(), cause = %failure.message, "A media service did not connect.");
            return Err(failed());
        }
    };
    Ok(Session { client, service })
}

impl Session {
    async fn call(&self, name: &str, arguments: Value) -> Result<Value, MediaError> {
        let options = RequestOptions { timeout: Some(CALL_TIMEOUT), ..RequestOptions::default() };
        let result = self.client.call_tool(name, &arguments, options).await.map_err(|_| failed())?;
        let answer = match tool_value(&result) {
            Ok(answer) => answer,
            Err(reason) => return Err(self.refusal(reason, &Value::Null)),
        };
        if !answer.is_object() {
            return Err(failed());
        }
        // Higgsfield says in a good answer that it did not do the work (no credits, a plan is needed).
        if self.service == Service::Higgsfield
            && ["error", "upgrade_url", "recovery_tool", "unlim_choice"].iter().any(|key| !answer[*key].is_null())
        {
            return Err(self.refusal(media_reason(&answer["error"]), &answer));
        }
        Ok(answer)
    }

    fn refusal(&self, reason: Option<String>, answer: &Value) -> MediaError {
        match self.service {
            Service::Sunra => sunra::failure(reason),
            Service::Higgsfield => higgsfield::failure(reason, answer),
        }
    }

    async fn close(self) {
        self.client.close().await;
    }
}

async fn read_file(path: &str) -> Result<Vec<u8>, MediaError> {
    tokio::fs::read(path).await.map_err(|_| failed())
}

/// `uploadToService`: an HTTPS address of a public host, no redirect.
async fn upload(network: &Network, url: &str, method: &str, headers: Vec<(String, String)>, body: Vec<u8>, service: Service) -> Result<(), MediaError> {
    if !is_https(url) {
        return Err(failed());
    }
    let request = FetchRequest { url: url.to_owned(), method: method.to_owned(), headers, body: Some(body), redirect: Redirect::Manual, signal: None };
    let response = tokio::time::timeout(Duration::from_secs(120), network.files.fetch(request))
        .await
        .map_err(|_| service.timed_out())?
        .map_err(|_| failed())?;
    if response.ok() { Ok(()) } else { Err(failed()) }
}

async fn read_body(response: &mut FetchResponse, too_large: MediaError) -> Result<Vec<u8>, MediaError> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| failed())? {
        if bytes.len() + chunk.len() > FILE_BYTES {
            return Err(too_large);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// `downloadMedia`: only from the service's own file hosts, also after each redirect.
async fn download(network: &Network, url: &str, video: bool, service: Service, allowed: fn(&str) -> bool) -> Result<MadeFile, MediaError> {
    let too_large = MediaError::of(if video { "error.backend.generatedVideoTooLarge" } else { "error.backend.generatedImageTooLarge" });
    let work = async {
        let mut address = url.to_owned();
        for _ in 0..=DOWNLOAD_REDIRECTS {
            if !is_https(&address) || !allowed(&address) {
                return Err(failed());
            }
            let request = FetchRequest { redirect: Redirect::Manual, ..FetchRequest::get(&address) };
            let mut response = network.files.fetch(request).await.map_err(|_| failed())?;
            let location = (300..400).contains(&response.status).then(|| response.header("location")).flatten();
            if let Some(location) = location {
                address = url::Url::parse(&address).and_then(|base| base.join(&location)).map(|url| url.to_string()).map_err(|_| failed())?;
                continue;
            }
            if !response.ok() {
                return Err(failed());
            }
            let header = response.header("content-type").unwrap_or_default();
            let header = header.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
            let bytes = read_body(&mut response, too_large).await?;
            if bytes.is_empty() {
                return Err(failed());
            }
            let known = MEDIA_TYPES.iter().any(|(mime, _)| *mime == header);
            let mime_type = if known { header } else if video { "video/mp4".into() } else { "image/png".into() };
            let extension = extension_of(&mime_type);
            return Ok(MadeFile { bytes, mime_type, extension });
        }
        Err(failed())
    };
    tokio::time::timeout(Duration::from_secs(300), work).await.map_err(|_| service.timed_out())?
}
