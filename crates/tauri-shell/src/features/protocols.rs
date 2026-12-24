//! The app's own URL schemes (Electron's `src/main/session-configuration.ts`, `configureAttachmentProtocol` and
//! `configureServerLogoProtocols`): the renderer shows files, pictures and logos at `codebot-*://` addresses.
//!
//! | Scheme | Answer |
//! | --- | --- |
//! | `codebot-attachment://file/<id>` | the mailbox file (`resolveAttachment`), with `Range` |
//! | `codebot-attachment://explorer/agent/<id>/<name>?path=` | a file of the agent's explorer roots, with `Range` |
//! | `codebot-remote-attachment://<server>/<id>?preview=1&size=&open=1` | a server's file (`downloadAttachment`) |
//! | `codebot-avatar://agent/<id>?v=` and `channel/<id>?v=` | the picture file when its version matches |
//! | `codebot-remote-avatar://<server>/<id>?v=` and `<server>/channel/<id>?v=` | a server's picture |
//! | `codebot-server-logo://local/?v=` | the team logo of this computer |
//! | `codebot-remote-server-logo://<server>/logo?v=` | a server's logo |
//! | `codebot-visual://file/<id>` | an HTML mailbox file as a chat page (`chatVisualDocument`) |
//! | `codebot-visual://preview/<uuid>` and `/<path>` | a file preview page (`FilePreviewPages`), its pictures and styles |
//! | `codebot-remote-visual://<server>/<id>` | a server's HTML file as a chat page |
//!
//! The headers are Electron's: `Cache-Control` (`no-store` for files, a year for versioned pictures), `nosniff`, the
//! CORS answer for the app's own page, `Content-Security-Policy: sandbox` for documents, `Content-Disposition` inline
//! with the file name, and byte ranges (206, 416) for local files and playable remote media.
//!
//! Not served (404 as for an unknown file): `codebot-video`; `codebot-app` (the Tauri app serves its page itself).
//!
//! On Windows WebView2 serves a custom scheme at `http://<scheme>.localhost/<host>/...` only. The page writes that form
//! there (`web/src/app-schemes.ts`), and wry hands it on as `<scheme>://localhost/<host>/...` ([`Asked::of`]).
use std::path::Path;

use base64::Engine;
use serde_json::Value;
use tauri::http::{Request, Response, StatusCode};

use codebot_app_services::AppServices;
use codebot_core::agent_groups::chat_visual;
use codebot_core::agent_groups::preview_pages::{FilePreviewPages, is_chat_visual_mime_type};
use codebot_core::channels::agent_attachments::preview_pages;

/// The schemes this module serves.
pub const SCHEMES: &[&str] = &[
    "codebot-attachment",
    "codebot-remote-attachment",
    "codebot-avatar",
    "codebot-remote-avatar",
    "codebot-server-logo",
    "codebot-remote-server-logo",
    "codebot-visual",
    "codebot-remote-visual",
];

/// `LOCAL_SERVER_ID` (`packages/contracts/src/ipc-team-host.ts`).
const LOCAL_SERVER_ID: &str = "local";
/// `REMOTE_ATTACHMENT_CACHE_MEDIA_BYTES`.
const REMOTE_MEDIA_RANGE_BYTES: usize = 64 * 1024 * 1024;
const PICTURE_CACHE: &str = "private, max-age=31536000, immutable";
const DOCUMENT_MIME_TYPES: &[&str] = &["text/html", "application/xhtml+xml", "image/svg+xml"];
const VISUAL_POLICY: &str = "sandbox allow-scripts allow-forms";

/// One answer before it becomes an HTTP response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Answer {
    fn not_found() -> Self {
        Self { status: 404, headers: Vec::new(), body: b"Not found".to_vec() }
    }

    #[cfg(test)]
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
    }

    pub fn into_response(self) -> Response<Vec<u8>> {
        let mut builder = Response::builder().status(StatusCode::from_u16(self.status).unwrap_or(StatusCode::NOT_FOUND));
        for (name, value) in &self.headers {
            builder = builder.header(name.as_str(), value.as_str());
        }
        builder.body(self.body).unwrap_or_else(|_| Response::new(b"Not found".to_vec()))
    }
}

fn headers(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())).collect()
}

/// `byteRange(header, size)`: `None` for no (or an ignored) range, `Err(())` for one that cannot be answered.
pub fn byte_range(header: Option<&str>, size: u64) -> Result<Option<(u64, u64)>, ()> {
    let Some(spec) = header.and_then(|header| header.strip_prefix("bytes=")) else { return Ok(None) };
    let Some((first, last)) = spec.split_once('-') else { return Ok(None) };
    let digits = |text: &str| text.chars().all(|c| c.is_ascii_digit());
    if !digits(first) || !digits(last) || (first.is_empty() && last.is_empty()) {
        return Ok(None);
    }
    // `Number(...)` of a long digit run is a float; very large values only make the range unsatisfiable.
    let number = |text: &str| text.parse::<u64>().unwrap_or(u64::MAX);
    if !first.is_empty() && !last.is_empty() && number(last) < number(first) {
        return Ok(None);
    }
    let start = if first.is_empty() { size.saturating_sub(number(last)) } else { number(first) };
    let end = if first.is_empty() || last.is_empty() { size.wrapping_sub(1) } else { number(last).min(size.wrapping_sub(1)) };
    if size == 0 || start > end {
        return Err(());
    }
    Ok(Some((start, end)))
}

/// `bytesResponse` and `fileResponse` over bytes already read: `range` is `None` when ranges are not offered.
pub fn bytes_answer(bytes: &[u8], mut base: Vec<(String, String)>, range: Option<Option<&str>>) -> Answer {
    let Some(range) = range else { return Answer { status: 200, headers: base, body: bytes.to_vec() } };
    let size = bytes.len() as u64;
    base.push(("Accept-Ranges".into(), "bytes".into()));
    match byte_range(range, size) {
        Err(()) => {
            base.push(("Content-Range".into(), format!("bytes */{size}")));
            Answer { status: 416, headers: base, body: Vec::new() }
        }
        Ok(requested) => {
            let (start, end) = requested.unwrap_or((0, size.saturating_sub(1)));
            let body = if size == 0 { Vec::new() } else { bytes[start as usize..=end as usize].to_vec() };
            base.push(("Content-Length".into(), body.len().to_string()));
            if requested.is_some() {
                base.push(("Content-Range".into(), format!("bytes {start}-{end}/{size}")));
            }
            Answer { status: if requested.is_some() { 206 } else { 200 }, headers: base, body }
        }
    }
}

/// `fileResponse(path, headers, range)`: a regular file, with byte ranges when the request may have one.
fn file_answer(path: &Path, base: Vec<(String, String)>, range: Option<Option<&str>>) -> Answer {
    match std::fs::metadata(path) {
        Ok(metadata) if metadata.is_file() => {}
        _ => return Answer::not_found(),
    }
    match std::fs::read(path) {
        Ok(bytes) => {
            let mut answer = bytes_answer(&bytes, base, range);
            // `fileResponse` always sends the length.
            if range.is_none() {
                answer.headers.push(("Content-Length".into(), answer.body.len().to_string()));
            }
            answer
        }
        Err(_) => Answer::not_found(),
    }
}

/// `inlineContentDisposition(name)`: `encodeURIComponent` plus `'()*`.
pub fn inline_content_disposition(name: &str) -> String {
    if name.is_empty() {
        return "inline".into();
    }
    let mut encoded = String::new();
    for byte in name.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'!' | b'~' => encoded.push(byte as char),
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    format!("inline; filename*=UTF-8''{encoded}")
}

/// `attachmentCorsHeaders(origin)`: the app's own page may read the bytes.
fn cors_headers(origin: Option<&str>) -> Vec<(String, String)> {
    let trusted = origin.and_then(|origin| url::Url::parse(origin).ok()).is_some_and(|url| trusted_origin(&url));
    match origin {
        Some(origin) if trusted => headers(&[("Access-Control-Allow-Origin", origin), ("Vary", "Origin")]),
        _ => headers(&[("Vary", "Origin")]),
    }
}

/// `isTrustedRendererUrl` for the Tauri page (`tauri://localhost`, `http(s)://tauri.localhost`, the dev server).
fn trusted_origin(url: &url::Url) -> bool {
    match url.scheme() {
        "tauri" => url.host_str() == Some("localhost"),
        "http" | "https" => {
            url.host_str() == Some("tauri.localhost")
                || (cfg!(debug_assertions) && matches!(url.host_str(), Some("localhost" | "127.0.0.1")))
        }
        _ => false,
    }
}

/// `attachmentDocumentHeaders(mimeType)`.
fn document_headers(mime_type: &str) -> Vec<(String, String)> {
    let base = mime_type.split(';').next().unwrap_or("").trim().to_lowercase();
    if DOCUMENT_MIME_TYPES.contains(&base.as_str()) {
        headers(&[("Content-Security-Policy", "sandbox")])
    } else {
        Vec::new()
    }
}

fn file_headers(mime_type: &str, name: &str, origin: Option<&str>) -> Vec<(String, String)> {
    let mut all = headers(&[("Content-Type", mime_type), ("Cache-Control", "no-store")]);
    all.extend(cors_headers(origin));
    all.extend(document_headers(mime_type));
    all.push(("X-Content-Type-Options".into(), "nosniff".into()));
    all.push(("Content-Disposition".into(), inline_content_disposition(name)));
    all
}

fn page_headers(mime_type: &str) -> Vec<(String, String)> {
    headers(&[("Content-Type", mime_type), ("Cache-Control", "no-store"), ("X-Content-Type-Options", "nosniff")])
}

fn visual_answer(page: String) -> Answer {
    let mut headers = page_headers("text/html; charset=utf-8");
    headers.push(("Content-Security-Policy".into(), VISUAL_POLICY.into()));
    Answer { status: 200, headers, body: page.into_bytes() }
}

fn preview_page(pages: &FilePreviewPages, url: &url::Url) -> Option<Answer> {
    if let Some(page) = pages.page(url) {
        if page.pdf {
            return Some(Answer { status: 200, headers: page_headers("application/pdf"), body: page.bytes });
        }
        let base = page.base(&frame_address(url)).unwrap_or_default();
        return chat_visual::page(&page.bytes, &base).map(visual_answer);
    }
    let (bytes, mime_type) = pages.read_asset(url)?;
    let mut headers = page_headers(mime_type);
    headers.extend(document_headers(mime_type));
    Some(Answer { status: 200, headers, body: bytes })
}

fn frame_address(url: &url::Url) -> String {
    let (scheme, host, path) = (url.scheme(), url.host_str().unwrap_or_default(), url.path());
    if cfg!(windows) { format!("http://{scheme}.localhost/{host}{path}") } else { format!("{scheme}://{host}{path}") }
}

fn picture_headers(mime_type: &str) -> Vec<(String, String)> {
    headers(&[("Content-Type", mime_type), ("Cache-Control", PICTURE_CACHE), ("X-Content-Type-Options", "nosniff")])
}

/// The request as the handlers read it.
pub struct Asked<'a> {
    pub url: url::Url,
    pub origin: Option<&'a str>,
    pub range: Option<&'a str>,
}

impl<'a> Asked<'a> {
    /// The URL of a request; on Windows (`http://<scheme>.localhost/<host>/...`, which wry gives as
    /// `<scheme>://localhost/<host>/...`) it becomes the `codebot-*://<host>/...` form. No address of the app has the
    /// host `localhost`.
    pub fn of(scheme: &str, request: &'a Request<Vec<u8>>) -> Option<Self> {
        let header = |name: &str| request.headers().get(name).and_then(|value| value.to_str().ok());
        let mut url = url::Url::parse(&request.uri().to_string()).ok()?;
        if url.scheme() != scheme || url.host_str() == Some("localhost") {
            let rest = url.path().trim_start_matches('/');
            let query = url.query().map(|query| format!("?{query}")).unwrap_or_default();
            url = url::Url::parse(&format!("{scheme}://{rest}{query}")).ok()?;
        }
        Some(Self { url, origin: header("origin"), range: header("range") })
    }

    fn query(&self, name: &str) -> Option<String> {
        self.url.query_pairs().find(|(key, _)| key == name).map(|(_, value)| value.into_owned())
    }

    fn host(&self) -> String {
        percent_encoding::percent_decode_str(self.url.host_str().unwrap_or("")).decode_utf8_lossy().into_owned()
    }

    fn segments(&self) -> Vec<String> {
        self.url
            .path()
            .split('/')
            .filter(|segment| !segment.is_empty())
            .map(|segment| percent_encoding::percent_decode_str(segment).decode_utf8_lossy().into_owned())
            .collect()
    }
}

fn text(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}

/// `{ bytes: <base64>, mimeType, name? }` of the remote downloads.
fn remote_bytes(value: &Value) -> Option<(Vec<u8>, String, String)> {
    let bytes = base64::engine::general_purpose::STANDARD.decode(value.get("bytes")?.as_str()?).ok()?;
    Some((bytes, text(value, "mimeType")?, text(value, "name").unwrap_or_default()))
}

/// Answers one request of a scheme in [`SCHEMES`].
pub async fn answer(services: &AppServices, scheme: &str, asked: &Asked<'_>) -> Answer {
    match scheme {
        "codebot-attachment" => attachment(services, asked).await,
        "codebot-remote-attachment" => remote_attachment(services, asked).await,
        "codebot-avatar" => avatar(services, asked).await,
        "codebot-remote-avatar" => remote_avatar(services, asked).await,
        "codebot-server-logo" => server_logo(services, asked).await,
        "codebot-remote-server-logo" => remote_server_logo(services, asked).await,
        "codebot-visual" => visual(services, asked).await,
        "codebot-remote-visual" => remote_visual(services, asked).await,
        _ => None,
    }
    .unwrap_or_else(Answer::not_found)
}

/// `explorerFileResponse(request)`: `codebot-attachment://explorer/agent/<agentId>/<name>?path=<path>`, a file inside
/// the agent's explorer roots (`explorer:stat` refuses a path outside them) with a preview type.
async fn explorer_file(core: &std::sync::Arc<crate::core::Core>, asked: &Asked<'_>) -> Option<Answer> {
    let segments = asked.segments();
    let (Some("agent"), Some(agent_id)) = (segments.first().map(String::as_str), segments.get(1)) else { return None };
    let path = asked.query("path").filter(|path| !path.is_empty())?;
    if !asked.url.username().is_empty() || asked.url.password().is_some() || agent_id.is_empty() {
        return None;
    }
    let input = serde_json::json!({ "serverId": "local", "payload": { "scope": { "agentId": agent_id }, "path": path } });
    let entry = core.request("explorer:stat", input).await.ok()?;
    if entry.get("kind").and_then(Value::as_str) != Some("file") {
        return None;
    }
    let shown = text(&entry, "path")?;
    let mime_type = codebot_workspace::kinds::preview_type_for_name(&shown)?.mime;
    let name = Path::new(&shown).file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    Some(file_answer(Path::new(&shown), file_headers(mime_type, &name, asked.origin), Some(asked.range)))
}

async fn attachment(services: &AppServices, asked: &Asked<'_>) -> Option<Answer> {
    let id = asked.url.path().split('/').rfind(|segment| !segment.is_empty())?.to_owned();
    let file = services.agents().resolve_attachment(&id).await.ok()??;
    let (path, mime_type) = (text(&file, "path")?, text(&file, "mimeType")?);
    let name = text(&file, "name").unwrap_or_default();
    Some(file_answer(Path::new(&path), file_headers(&mime_type, &name, asked.origin), Some(asked.range)))
}

async fn visual(services: &AppServices, asked: &Asked<'_>) -> Option<Answer> {
    if asked.url.host_str() != Some("file") {
        return None;
    }
    let id = asked.url.path().split('/').rfind(|segment| !segment.is_empty())?.to_owned();
    let file = services.agents().resolve_attachment(&id).await.ok()??;
    if !is_chat_visual_mime_type(&text(&file, "mimeType")?) {
        return None;
    }
    chat_visual::page_of_file(Path::new(&text(&file, "path")?)).map(visual_answer)
}

async fn remote_visual(services: &AppServices, asked: &Asked<'_>) -> Option<Answer> {
    let server = asked.host();
    let id = asked.segments().into_iter().next().unwrap_or_default();
    if server.is_empty() || id.is_empty() {
        return None;
    }
    let downloaded = match services.servers().download_attachment(&id, &server, serde_json::json!({})).await {
        Ok(value) => value,
        Err(error) => {
            tracing::warn!(error = %error.message, "A remote visual reply could not be shown.");
            return None;
        }
    };
    let (bytes, mime_type, _) = remote_bytes(&downloaded)?;
    if !is_chat_visual_mime_type(&mime_type) {
        return None;
    }
    chat_visual::page(&bytes, "").map(visual_answer)
}

async fn remote_attachment(services: &AppServices, asked: &Asked<'_>) -> Option<Answer> {
    let server = asked.host();
    let id = asked.segments().into_iter().next().unwrap_or_default();
    if server.is_empty() || id.is_empty() {
        return None;
    }
    let servers = services.servers();
    let downloaded = if asked.query("preview").as_deref() == Some("1") {
        servers.download_attachment_preview(&id, &server).await
    } else {
        // `remoteAttachmentPreviewSize`: a positive whole number.
        let size = asked.query("size").and_then(|size| size.parse::<u64>().ok()).filter(|size| *size > 0);
        let queued = asked.query("open").as_deref() != Some("1");
        servers.download_attachment(&id, &server, serde_json::json!({ "preview": true, "size": size, "queued": queued })).await
    };
    let downloaded = match downloaded {
        Ok(value) => value,
        Err(error) => {
            tracing::warn!(error = %error.message, "A remote attachment could not be shown.");
            return None;
        }
    };
    let (bytes, mime_type, name) = remote_bytes(&downloaded)?;
    // `canAnswerRemoteRanges`: audio and video up to the cache size.
    let ranges = (mime_type.starts_with("audio/") || mime_type.starts_with("video/")) && bytes.len() <= REMOTE_MEDIA_RANGE_BYTES;
    Some(bytes_answer(&bytes, file_headers(&mime_type, &name, asked.origin), ranges.then_some(asked.range)))
}

async fn avatar(services: &AppServices, asked: &Asked<'_>) -> Option<Answer> {
    let kind = asked.url.host_str()?;
    let id = asked.segments().into_iter().next().filter(|id| !id.is_empty())?;
    let agents = services.agents();
    let picture = match kind {
        "agent" => agents.resolve_avatar(&id).await?,
        "channel" => agents.resolve_channel_image(&id).await?,
        _ => return None,
    };
    if text(&picture, "version") != asked.query("v") {
        return None;
    }
    let (path, mime_type) = (text(&picture, "path")?, text(&picture, "mimeType")?);
    Some(file_answer(Path::new(&path), picture_headers(&mime_type), None))
}

/// `parseRemoteAvatarUrl`.
fn remote_avatar_target(asked: &Asked<'_>) -> Option<(bool, String, String, String)> {
    let server = asked.host();
    let version = asked.query("v").unwrap_or_default();
    if server.is_empty() || version.is_empty() {
        return None;
    }
    match asked.segments().as_slice() {
        [id] if !id.is_empty() => Some((true, server, id.clone(), version)),
        [channel, id] if channel == "channel" && !id.is_empty() => Some((false, server, id.clone(), version)),
        _ => None,
    }
}

async fn remote_avatar(services: &AppServices, asked: &Asked<'_>) -> Option<Answer> {
    let (agent, server, id, version) = remote_avatar_target(asked)?;
    let servers = services.servers();
    let picture = if agent {
        servers.download_agent_avatar(&id, &server, Some(&version)).await
    } else {
        servers.download_channel_image(&id, &server, Some(&version)).await
    };
    let (bytes, mime_type, _) = remote_bytes(&picture.ok()?)?;
    Some(Answer { status: 200, headers: picture_headers(&mime_type), body: bytes })
}

async fn server_logo(services: &AppServices, asked: &Asked<'_>) -> Option<Answer> {
    if asked.url.host_str() != Some(LOCAL_SERVER_ID) {
        return None;
    }
    let logo = services.host().resolve_logo().await?;
    if text(&logo, "version") != asked.query("v") {
        return None;
    }
    let (path, mime_type) = (text(&logo, "path")?, text(&logo, "mimeType")?);
    Some(file_answer(Path::new(&path), picture_headers(&mime_type), None))
}

async fn remote_server_logo(services: &AppServices, asked: &Asked<'_>) -> Option<Answer> {
    let server = asked.host();
    let version = asked.query("v")?;
    if server.is_empty() || version.is_empty() {
        return None;
    }
    let logo = services.servers().download_server_logo(&server, &version).await.ok()?;
    let (bytes, mime_type, _) = remote_bytes(&logo)?;
    Some(Answer { status: 200, headers: picture_headers(&mime_type), body: bytes })
}

/// `CODEBOT_TAURI_PROTOCOLS=1` turns the schemes on (off by default while the services behind them are ported).
pub fn enabled() -> bool {
    matches!(std::env::var("CODEBOT_TAURI_PROTOCOLS").ok().as_deref().map(str::trim), Some("1" | "true" | "on"))
}

/// Registers the schemes on the app's builder (one `main.rs` line, CORE3): each request is answered off the main
/// thread with the core's services; before the core runs every answer is 404.
pub fn register(mut builder: tauri::Builder<tauri::Wry>) -> tauri::Builder<tauri::Wry> {
    if !enabled() {
        return builder;
    }
    for scheme in SCHEMES {
        builder = builder.register_asynchronous_uri_scheme_protocol(*scheme, move |context, request, responder| {
            use tauri::Manager;
            let core = context.app_handle().try_state::<std::sync::Arc<crate::core::Core>>().map(|core| std::sync::Arc::clone(core.inner()));
            let get = request.method() == tauri::http::Method::GET;
            tauri::async_runtime::spawn(async move {
                let answer = match (core, Asked::of(scheme, &request)) {
                    (Some(core), Some(asked)) if *scheme == "codebot-attachment" && asked.url.host_str() == Some("explorer") => {
                        if get { explorer_file(&core, &asked).await } else { None }.unwrap_or_else(Answer::not_found)
                    }
                    (Some(core), Some(asked)) if *scheme == "codebot-visual" && asked.url.host_str() == Some("preview") => {
                        let pages = core.context().filter(|_| get).map(preview_pages);
                        pages.and_then(|pages| preview_page(&pages, &asked.url)).unwrap_or_else(Answer::not_found)
                    }
                    (Some(core), Some(asked)) => answer(&core.app_services(), scheme, &asked).await,
                    _ => Answer::not_found(),
                };
                responder.respond(answer.into_response());
            });
        });
    }
    builder
}

pub fn forget_preview_pages(app: &tauri::AppHandle) {
    use tauri::Manager;
    if let Some(core) = app.try_state::<std::sync::Arc<crate::core::Core>>()
        && let Some(context) = core.context()
    {
        preview_pages(context).clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(path: &str) -> String {
        std::fs::read_to_string(format!("{}/../../{path}", env!("CARGO_MANIFEST_DIR"))).unwrap()
    }

    #[test]
    fn byte_ranges_are_electrons() {
        assert_eq!(byte_range(None, 10), Ok(None));
        assert_eq!(byte_range(Some("bytes=2-4"), 10), Ok(Some((2, 4))));
        assert_eq!(byte_range(Some("bytes=-3"), 10), Ok(Some((7, 9))));
        assert_eq!(byte_range(Some("bytes=8-"), 10), Ok(Some((8, 9))));
        assert_eq!(byte_range(Some("bytes=8-100"), 10), Ok(Some((8, 9))));
        assert_eq!(byte_range(Some("bytes=5-2"), 10), Ok(None));
        assert_eq!(byte_range(Some("bytes=-"), 10), Ok(None));
        assert_eq!(byte_range(Some("bytes=1-2,4-5"), 10), Ok(None));
        assert_eq!(byte_range(Some("bytes=12-"), 10), Err(()));
        assert_eq!(byte_range(Some("bytes=0-"), 0), Err(()));
        let ts = source("src/main/file-response.ts");
        assert!(ts.contains(r#"/^bytes=(\d*)-(\d*)$/u"#));
    }

    #[test]
    fn byte_answers_carry_the_range_headers() {
        let answer = bytes_answer(b"0123456789", headers(&[("Content-Type", "video/mp4")]), Some(Some("bytes=2-4")));
        assert_eq!((answer.status, answer.body.as_slice()), (206, b"234".as_slice()));
        assert_eq!(answer.header("Content-Range"), Some("bytes 2-4/10"));
        assert_eq!(answer.header("Content-Length"), Some("3"));
        assert_eq!(answer.header("Accept-Ranges"), Some("bytes"));
        let whole = bytes_answer(b"0123", Vec::new(), Some(None));
        assert_eq!((whole.status, whole.header("Content-Range")), (200, None));
        let refused = bytes_answer(b"0123", Vec::new(), Some(Some("bytes=9-")));
        assert_eq!((refused.status, refused.header("Content-Range")), (416, Some("bytes */4")));
        let plain = bytes_answer(b"0123", Vec::new(), None);
        assert_eq!((plain.status, plain.header("Accept-Ranges")), (200, None));
    }

    #[test]
    fn file_names_are_inline_and_encoded() {
        assert_eq!(inline_content_disposition(""), "inline");
        assert_eq!(inline_content_disposition("a b(1)*'.pdf"), "inline; filename*=UTF-8''a%20b%281%29%2A%27.pdf");
        assert_eq!(inline_content_disposition("ü.txt"), "inline; filename*=UTF-8''%C3%BC.txt");
    }

    #[test]
    fn documents_are_sandboxed_and_only_the_app_reads_across_origins() {
        let all = file_headers("text/html; charset=utf-8", "x.html", Some("tauri://localhost"));
        let answer = Answer { status: 200, headers: all, body: Vec::new() };
        assert_eq!(answer.header("Content-Security-Policy"), Some("sandbox"));
        assert_eq!(answer.header("Access-Control-Allow-Origin"), Some("tauri://localhost"));
        assert_eq!(answer.header("Cache-Control"), Some("no-store"));
        assert_eq!(answer.header("X-Content-Type-Options"), Some("nosniff"));
        let other = Answer { status: 200, headers: file_headers("image/png", "", Some("https://evil.example")), body: Vec::new() };
        assert_eq!((other.header("Access-Control-Allow-Origin"), other.header("Vary")), (None, Some("Origin")));
        assert_eq!(other.header("Content-Security-Policy"), None);
        let ts = source("src/main/chat-visual-protocol.ts");
        assert!(ts.contains(r#"new Set(["text/html", "application/xhtml+xml", "image/svg+xml"])"#));
        assert!(source("src/main/session-configuration.ts").contains(&format!("\"Cache-Control\": \"{PICTURE_CACHE}\"")));
    }

    #[test]
    fn a_preview_page_is_a_sandboxed_document_with_the_pictures_of_its_folder() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().canonicalize().unwrap();
        std::fs::write(folder.join("a.svg"), b"<svg/>").unwrap();
        let pages = FilePreviewPages::default();
        let page = pages.add("text/html", b"<h1>Report</h1><img src=a.svg>", 0, Some(folder)).unwrap();
        let url = |text: &str| url::Url::parse(text).unwrap();
        let shown = preview_page(&pages, &url(&format!("{page}#codebot-theme=x"))).unwrap();
        assert_eq!((shown.status, shown.header("Content-Type")), (200, Some("text/html; charset=utf-8")));
        assert_eq!(shown.header("Content-Security-Policy"), Some(VISUAL_POLICY));
        let html = String::from_utf8(shown.body).unwrap();
        assert!(html.contains("<h1>Report</h1>") && html.contains("codebotPage"), "{html}");
        let base = html.split("<base href=\"").nth(1).and_then(|rest| rest.split('"').next()).unwrap();
        assert_eq!(base, if cfg!(windows) { page.replace("codebot-visual://", "http://codebot-visual.localhost/") + "/" } else { format!("{page}/") });
        let picture = preview_page(&pages, &url(&format!("{page}/a.svg"))).unwrap();
        assert_eq!((picture.header("Content-Type"), picture.header("Content-Security-Policy")), (Some("image/svg+xml"), Some("sandbox")));
        assert!(preview_page(&pages, &url(&format!("{page}/../secret.svg"))).is_none());
        let pdf = pages.add("application/pdf", b"%PDF-1", 0, None).unwrap();
        let pdf = preview_page(&pages, &url(&pdf)).unwrap();
        assert_eq!((pdf.header("Content-Type"), pdf.body.as_slice()), (Some("application/pdf"), b"%PDF-1".as_slice()));
        assert!(source("packages/contracts/src/chat-visual.ts").contains(r#"CHAT_VISUAL_FRAME_SANDBOX = "allow-scripts allow-forms""#));
        assert!(source("src/main/chat-visual-protocol.ts").contains(r#""Content-Security-Policy": `sandbox ${CHAT_VISUAL_FRAME_SANDBOX}`"#));
    }

    #[test]
    fn local_files_answer_ranges_and_missing_ones_are_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clip.bin");
        std::fs::write(&path, b"abcdef").unwrap();
        let answer = file_answer(&path, Vec::new(), Some(Some("bytes=-2")));
        assert_eq!((answer.status, answer.body.as_slice()), (206, b"ef".as_slice()));
        let whole = file_answer(&path, Vec::new(), None);
        assert_eq!((whole.status, whole.header("Content-Length")), (200, Some("6")));
        assert_eq!(file_answer(&dir.path().join("gone"), Vec::new(), None).status, 404);
        assert_eq!(file_answer(dir.path(), Vec::new(), None).status, 404);
    }

    #[test]
    fn remote_avatar_addresses_are_parsed_as_in_electron() {
        let asked = |text: &str| Asked { url: url::Url::parse(text).unwrap(), origin: None, range: None };
        assert_eq!(
            remote_avatar_target(&asked("codebot-remote-avatar://srv%201/a%2Fb?v=3")),
            Some((true, "srv 1".into(), "a/b".into(), "3".into()))
        );
        assert_eq!(
            remote_avatar_target(&asked("codebot-remote-avatar://srv/channel/c1?v=3")),
            Some((false, "srv".into(), "c1".into(), "3".into()))
        );
        assert_eq!(remote_avatar_target(&asked("codebot-remote-avatar://srv/a")), None);
        assert_eq!(remote_avatar_target(&asked("codebot-remote-avatar://srv/x/y?v=1")), None);
    }

    #[test]
    fn windows_addresses_become_the_app_scheme() {
        // wry turns WebView2's `http://codebot-attachment.localhost/...` back into `codebot-attachment://localhost/...`.
        let of = |scheme: &'static str, uri: &str| {
            let request = Request::builder().uri(uri).header("Range", "bytes=0-1").body(Vec::new()).unwrap();
            let asked = Asked::of(scheme, &request).unwrap();
            assert_eq!(asked.range, Some("bytes=0-1"));
            asked.url.as_str().to_owned()
        };
        for uri in ["codebot-attachment://localhost/file/abc?x=1", "http://codebot-attachment.localhost/file/abc?x=1"] {
            assert_eq!(of("codebot-attachment", uri), "codebot-attachment://file/abc?x=1");
        }
        assert_eq!(
            of("codebot-remote-attachment", "codebot-remote-attachment://localhost/srv%201/a1?size=3"),
            "codebot-remote-attachment://srv%201/a1?size=3"
        );
        assert_eq!(of("codebot-server-logo", "codebot-server-logo://localhost/local/logo?v=1"), "codebot-server-logo://local/logo?v=1");
        assert_eq!(of("codebot-avatar", "codebot-avatar://agent/a1?v=2"), "codebot-avatar://agent/a1?v=2");
    }

    #[test]
    fn the_page_maps_the_same_schemes_on_windows() {
        let ts = source("crates/tauri-shell/web/src/app-schemes.ts");
        let listed: Vec<&str> = ts
            .split_once("APP_SCHEMES = [")
            .and_then(|(_, rest)| rest.split_once(']'))
            .map(|(list, _)| list.split(',').map(|item| item.trim().trim_matches('"')).filter(|item| !item.is_empty()).collect())
            .unwrap_or_default();
        assert_eq!(listed, SCHEMES);
    }

    #[test]
    fn every_scheme_is_registered_in_electron() {
        let index = source("src/main/index.ts");
        let session = source("src/main/session-configuration.ts");
        for scheme in SCHEMES {
            assert!(index.contains(&format!("scheme: \"{scheme}\"")), "{scheme}");
            assert!(session.contains(&format!("protocol.handle(\"{scheme}\"")), "{scheme}");
        }
    }
}
