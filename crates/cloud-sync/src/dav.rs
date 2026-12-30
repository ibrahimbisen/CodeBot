use crate::http::{CLIENT_NAME, Fetch, Request, basic_authorization, header_value};
use crate::js;
use crate::multistatus::{self, DAV_NAMESPACE, Entry, OWNCLOUD_NAMESPACE};
use crate::service::CloudSync;
use crate::store::Record;
use crate::texts;
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

const HEAD_TIMEOUT: Duration = Duration::from_secs(15);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const REFUSED_RETRY_MS: i64 = 5 * 60_000;
pub const MAX_FILE_BYTES: usize = 64 * 1024 * 1024;
const MAX_HEAD_BYTES: usize = 256 * 1024;
const MAX_SEARCH_BYTES: usize = 32 * 1024 * 1024;
const SEARCH_PAGE_SIZE: usize = 500;
const MAX_SEARCH_PAGES: usize = 40;
const EXTENSION: &str = ".live";
/// The file of the Live Pages folders, in the root of the Cloud Sync account.
pub const FOLDERS_PATH: &str = "/.codebot-live-page-folders.json";
pub const MAX_FOLDERS_BYTES: usize = 512 * 1024;
const PROPFIND_BODY: &str = concat!(
    r#"<?xml version="1.0" encoding="UTF-8"?><d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns"><d:prop>"#,
    "<d:getetag/><d:resourcetype/><oc:permissions/><oc:fileid/></d:prop></d:propfind>"
);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    SignedOut,
    Unauthorized,
    Forbidden,
    NotFound,
    Precondition,
    Unreachable,
    TooLarge,
    Unexpected,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub reason: Reason,
    pub message: String,
}

fn failure(reason: Reason, message: &str) -> Failure {
    Failure { reason, message: message.to_owned() }
}

fn unreachable() -> Failure {
    failure(Reason::Unreachable, texts::CLOUD_SYNC_UNREACHABLE)
}

fn unexpected() -> Failure {
    failure(Reason::Unexpected, texts::CLOUD_SYNC_UNEXPECTED_ANSWER)
}

fn too_large() -> Failure {
    failure(Reason::TooLarge, "The server answer is too large.")
}

pub fn status_failure(status: u16) -> Failure {
    Failure { reason: status_reason(status), message: format!("HTTP {status}") }
}

fn status_reason(status: u16) -> Reason {
    match status {
        401 => Reason::Unauthorized,
        403 => Reason::Forbidden,
        404 => Reason::NotFound,
        412 => Reason::Precondition,
        413 => Reason::TooLarge,
        423 | 429 | 502 | 503 | 504 => Reason::Unreachable,
        _ => Reason::Unexpected,
    }
}

pub fn phase_of_failure(reason: Reason, unsaved: bool) -> &'static str {
    match reason {
        Reason::SignedOut | Reason::Unauthorized => "signed-out",
        Reason::Forbidden => "read-only",
        Reason::NotFound => "missing",
        Reason::TooLarge => "too-large",
        _ if unsaved => "offline-changes",
        _ => "offline",
    }
}

pub fn is_plain_segment(segment: &str) -> bool {
    !segment.is_empty() && segment != "." && segment != ".." && !segment.contains('/') && !segment.contains('\0')
}

pub fn is_live_path(path: &str) -> bool {
    let lower = path.to_lowercase();
    path.starts_with('/')
        && path[1..].split('/').all(is_plain_segment)
        && lower.ends_with(EXTENSION)
        && !lower.ends_with(&format!("/{EXTENSION}"))
}

pub fn encode_segment(segment: &str) -> String {
    js::encode_uri_component(segment)
        .replace('!', "%21")
        .replace('\'', "%27")
        .replace('(', "%28")
        .replace(')', "%29")
        .replace('*', "%2A")
}

fn file_path(record: &Record, path: &str) -> String {
    let mut parts = vec!["/remote.php/dav/files".to_owned(), encode_segment(&record.user_id)];
    parts.extend(path[1..].split('/').map(encode_segment));
    parts.join("/")
}

pub fn normalize_etag(value: Option<&str>) -> String {
    let trimmed = js::trim(value.unwrap_or_default());
    let unweak = trimmed.strip_prefix("W/").unwrap_or(trimmed);
    let etag = unweak.trim_start_matches('"').trim_end_matches('"');
    if etag.bytes().all(|byte| byte == 0x21 || (0x23..=0x7e).contains(&byte)) { etag.to_owned() } else { String::new() }
}

fn etag_of(headers: &[(String, String)]) -> String {
    normalize_etag(header_value(headers, "OC-ETag").or_else(|| header_value(headers, "ETag")).as_deref())
}

fn can_write(entry: &Entry) -> bool {
    let permissions = entry.prop(OWNCLOUD_NAMESPACE, "permissions");
    permissions.is_empty() || permissions.contains('W')
}

fn xml_text(value: &str) -> String {
    value.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn search_body(user_id: &str, first: usize) -> String {
    format!(
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?><d:searchrequest xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns" "#,
            r#"xmlns:s="https://github.com/icewind1991/SearchDAV/ns"><d:basicsearch><d:select><d:prop><oc:fileid/>"#,
            "<d:getlastmodified/><d:getetag/><oc:owner-id/><oc:owner-display-name/><oc:permissions/><d:resourcetype/></d:prop></d:select>",
            "<d:from><d:scope><d:href>/files/{user}</d:href><d:depth>infinity</d:depth></d:scope></d:from>",
            "<d:where><d:like><d:prop><d:displayname/></d:prop><d:literal>%{extension}</d:literal></d:like></d:where>",
            "<d:orderby><d:order><d:prop><d:displayname/></d:prop><d:ascending/></d:order>",
            "<d:order><d:prop><d:getlastmodified/></d:prop><d:ascending/></d:order></d:orderby>",
            "<d:limit><d:nresults>{size}</d:nresults><s:firstresult>{first}</s:firstresult></d:limit>",
            "</d:basicsearch></d:searchrequest>"
        ),
        user = xml_text(user_id),
        extension = EXTENSION,
        size = SEARCH_PAGE_SIZE,
        first = first,
    )
}

fn path_of_href(record: &Record, href: &str) -> Option<String> {
    let base = url::Url::parse(&record.server_url).ok()?;
    let root = format!("{}/remote.php/dav/files/", base.path().trim_end_matches('/'));
    let lower = href.to_ascii_lowercase();
    let pathname = if lower.starts_with("http://") || lower.starts_with("https://") {
        url::Url::parse(href).ok()?.path().to_owned()
    } else {
        href.to_owned()
    };
    let decoded_root: Vec<String> = root.split('/').map(js::decode_uri_component).collect::<Option<_>>()?;
    let segments: Vec<String> = pathname.split('/').map(js::decode_uri_component).collect::<Option<_>>()?;
    let owner = decoded_root.len() - 1;
    if decoded_root[..owner].iter().enumerate().any(|(index, segment)| segments.get(index) != Some(segment)) {
        return None;
    }
    if segments.get(owner) != Some(&record.user_id) {
        return None;
    }
    let path = &segments[owner + 1..];
    (!path.is_empty() && path.iter().all(|segment| is_plain_segment(segment))).then(|| format!("/{}", path.join("/")))
}

#[derive(Debug, Clone, PartialEq)]
pub struct LivePage {
    pub path: String,
    pub file_id: String,
    pub name: String,
    pub owner_id: String,
    pub owner_name: String,
    pub mine: bool,
    pub can_edit: bool,
    pub modified_at: i64,
    pub version: String,
}

impl LivePage {
    pub fn json(&self) -> Value {
        json!({
            "path": self.path,
            "fileId": self.file_id,
            "name": self.name,
            "ownerId": self.owner_id,
            "ownerName": self.owner_name,
            "mine": self.mine,
            "canEdit": self.can_edit,
            "modifiedAt": self.modified_at,
            "version": self.version,
        })
    }
}

fn page_name(path: &str) -> String {
    let name = &path[path.rfind('/').map_or(0, |slash| slash + 1)..];
    let units: Vec<u16> = name.encode_utf16().collect();
    String::from_utf16_lossy(&units[..units.len().saturating_sub(EXTENSION.len())])
}

fn live_page_of(record: &Record, entry: &Entry) -> Option<LivePage> {
    let listed = !entry.collection && entry.status.is_none_or(|status| status < 400);
    let path = if listed { path_of_href(record, &entry.href)? } else { return None };
    if !is_live_path(&path) {
        return None;
    }
    let owner_id = entry.prop(OWNCLOUD_NAMESPACE, "owner-id");
    let modified_at = crate::dates::parse(&entry.prop(DAV_NAMESPACE, "getlastmodified")).unwrap_or(0);
    let etag = normalize_etag(Some(&entry.prop(DAV_NAMESPACE, "getetag")));
    Some(LivePage {
        name: page_name(&path),
        file_id: entry.prop(OWNCLOUD_NAMESPACE, "fileid"),
        mine: owner_id.is_empty() || owner_id.to_lowercase() == record.user_id.to_lowercase(),
        owner_name: entry.prop(OWNCLOUD_NAMESPACE, "owner-display-name"),
        owner_id,
        can_edit: can_write(entry),
        modified_at,
        version: if etag.is_empty() { format!("time-{modified_at}") } else { etag },
        path,
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct List {
    pub pages: Vec<LivePage>,
    pub complete: bool,
}

impl List {
    pub fn json(&self) -> Value {
        json!({ "pages": self.pages.iter().map(LivePage::json).collect::<Vec<_>>(), "complete": self.complete })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveFile {
    pub bytes: Vec<u8>,
    pub etag: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Head {
    pub etag: String,
    pub can_edit: bool,
    pub file_id: String,
}

struct DavRequest {
    method: &'static str,
    path: String,
    headers: Vec<(&'static str, String)>,
    body: Option<Vec<u8>>,
    accept: &'static [u16],
    timeout: Duration,
    max_bytes: usize,
}

struct Answer {
    headers: Vec<(String, String)>,
    bytes: Vec<u8>,
}

pub struct Dav {
    cloud_sync: Arc<CloudSync>,
    fetch: Arc<dyn Fetch>,
    refused: Mutex<Option<(Arc<Record>, i64)>>,
}

impl Dav {
    pub fn new(cloud_sync: Arc<CloudSync>) -> Self {
        let fetch = cloud_sync.fetch();
        Self { cloud_sync, fetch, refused: Mutex::new(None) }
    }

    pub async fn search(&self) -> Result<List, Failure> {
        let record = self.record()?;
        let mut pages: Vec<LivePage> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut paths = std::collections::HashSet::new();
        let mut received = 0;
        let mut bytes = 0;
        for index in 0..MAX_SEARCH_PAGES {
            let page = match self.search_page(&record, received, MAX_SEARCH_BYTES - bytes).await {
                Ok(page) => page,
                Err(error) if error.reason == Reason::TooLarge && index > 0 => return Ok(List { pages, complete: false }),
                Err(error) => return Err(error),
            };
            let (entries, size) = page;
            bytes += size;
            received += entries.len();
            let mut fresh = false;
            for entry in &entries {
                let file_id = entry.prop(OWNCLOUD_NAMESPACE, "fileid");
                let key = if file_id.is_empty() { entry.href.clone() } else { file_id };
                if !seen.insert(key) {
                    continue;
                }
                fresh = true;
                let Some(found) = live_page_of(&record, entry) else { continue };
                if !paths.insert(found.path.clone()) {
                    continue;
                }
                pages.push(found);
            }
            if entries.len() < SEARCH_PAGE_SIZE {
                return Ok(List { pages, complete: true });
            }
            if !fresh {
                return Ok(List { pages, complete: false });
            }
            if entries.len() > SEARCH_PAGE_SIZE {
                return Ok(List { pages, complete: true });
            }
        }
        Ok(List { pages, complete: false })
    }

    pub async fn get(&self, path: &str, max_bytes: usize) -> Result<LiveFile, Failure> {
        require_live_path(path)?;
        let record = self.record()?;
        let first = self.read(&record, path, max_bytes).await?;
        if !first.etag.is_empty() {
            return Ok(first);
        }
        let Head { etag, .. } = self.stat(&record, path).await?;
        let second = self.read(&record, path, max_bytes).await?;
        Ok(if second.etag.is_empty() { LiveFile { bytes: second.bytes, etag } } else { second })
    }

    pub async fn head(&self, path: &str) -> Result<Head, Failure> {
        require_live_path(path)?;
        let record = self.record()?;
        self.stat(&record, path).await
    }

    pub async fn put(&self, path: &str, text: &str, if_match: Option<&str>) -> Result<String, Failure> {
        require_live_path(path)?;
        let record = self.record()?;
        let body = text.as_bytes().to_vec();
        if body.len() > MAX_FILE_BYTES {
            return Err(failure(Reason::TooLarge, "The page is too large to save."));
        }
        let etag = normalize_etag(if_match);
        let condition = if etag.is_empty() { ("If-None-Match", "*".to_owned()) } else { ("If-Match", format!("\"{etag}\"")) };
        let answer = self
            .send(
                &record,
                DavRequest {
                    method: "PUT",
                    path: file_path(&record, path),
                    headers: vec![("Content-Type", "text/html; charset=utf-8".to_owned()), condition],
                    body: Some(body),
                    accept: &[200, 201, 204],
                    timeout: REQUEST_TIMEOUT,
                    max_bytes: MAX_HEAD_BYTES,
                },
            )
            .await?;
        Ok(etag_of(&answer.headers))
    }

    /// The text and the ETag of the folders file; `None` when the account has none yet.
    pub async fn read_folders(&self) -> Result<Option<LiveFile>, Failure> {
        let record = self.record()?;
        match self.read(&record, FOLDERS_PATH, MAX_FOLDERS_BYTES).await {
            Ok(file) => Ok(Some(file)),
            Err(error) if error.reason == Reason::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Writes the folders file when its ETag is still `if_match` (none: the file must not exist yet). Answers the new
    /// ETag.
    pub async fn write_folders(&self, text: &str, if_match: Option<&str>) -> Result<String, Failure> {
        let record = self.record()?;
        if text.len() > MAX_FOLDERS_BYTES {
            return Err(failure(Reason::TooLarge, "The folders are too large to save."));
        }
        let etag = normalize_etag(if_match);
        let condition = if etag.is_empty() { ("If-None-Match", "*".to_owned()) } else { ("If-Match", format!("\"{etag}\"")) };
        let answer = self
            .send(
                &record,
                DavRequest {
                    method: "PUT",
                    path: file_path(&record, FOLDERS_PATH),
                    headers: vec![("Content-Type", "application/json; charset=utf-8".to_owned()), condition],
                    body: Some(text.as_bytes().to_vec()),
                    accept: &[200, 201, 204],
                    timeout: REQUEST_TIMEOUT,
                    max_bytes: MAX_HEAD_BYTES,
                },
            )
            .await?;
        Ok(etag_of(&answer.headers))
    }

    fn record(&self) -> Result<Arc<Record>, Failure> {
        let record = self.cloud_sync.record().ok_or_else(|| failure(Reason::SignedOut, "Cloud Sync is signed out."))?;
        let refused = self.refused.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if let Some((refused, at)) = refused
            && refused.same_account(&record)
            && js::now_ms() - at < REFUSED_RETRY_MS
        {
            return Err(status_failure(401));
        }
        Ok(record)
    }

    async fn read(&self, record: &Arc<Record>, path: &str, max_bytes: usize) -> Result<LiveFile, Failure> {
        let answer = self
            .send(
                record,
                DavRequest {
                    method: "GET",
                    path: file_path(record, path),
                    headers: Vec::new(),
                    body: None,
                    accept: &[200],
                    timeout: REQUEST_TIMEOUT,
                    max_bytes,
                },
            )
            .await?;
        Ok(LiveFile { etag: etag_of(&answer.headers), bytes: answer.bytes })
    }

    async fn stat(&self, record: &Arc<Record>, path: &str) -> Result<Head, Failure> {
        let answer = self
            .send(
                record,
                DavRequest {
                    method: "PROPFIND",
                    path: file_path(record, path),
                    headers: vec![("Depth", "0".to_owned()), ("Content-Type", "application/xml; charset=utf-8".to_owned())],
                    body: Some(PROPFIND_BODY.as_bytes().to_vec()),
                    accept: &[207],
                    timeout: HEAD_TIMEOUT,
                    max_bytes: MAX_HEAD_BYTES,
                },
            )
            .await?;
        let entries = multistatus::parse(&answer.bytes).map_err(|_| unexpected())?;
        let entry = entries.first().filter(|entry| !entry.collection).ok_or_else(unexpected)?;
        if let Some(status) = entry.status.filter(|status| *status >= 400) {
            return Err(status_failure(status));
        }
        let etag = normalize_etag(Some(&entry.prop(DAV_NAMESPACE, "getetag")));
        if etag.is_empty() {
            return Err(unexpected());
        }
        Ok(Head { etag, can_edit: can_write(entry), file_id: entry.prop(OWNCLOUD_NAMESPACE, "fileid") })
    }

    async fn search_page(&self, record: &Arc<Record>, first: usize, max_bytes: usize) -> Result<(Vec<Entry>, usize), Failure> {
        let answer = self
            .send(
                record,
                DavRequest {
                    method: "SEARCH",
                    path: "/remote.php/dav/".to_owned(),
                    headers: vec![("Content-Type", "text/xml; charset=utf-8".to_owned())],
                    body: Some(search_body(&record.user_id, first).into_bytes()),
                    accept: &[207],
                    timeout: REQUEST_TIMEOUT,
                    max_bytes,
                },
            )
            .await?;
        let entries = multistatus::parse(&answer.bytes).map_err(|_| unexpected())?;
        Ok((entries, answer.bytes.len()))
    }

    async fn send(&self, record: &Arc<Record>, request: DavRequest) -> Result<Answer, Failure> {
        let mut http = Request::new(request.method, format!("{}{}", record.server_url, request.path))
            .header("Authorization", basic_authorization(&record.login_name, &record.app_password))
            .header("OCS-APIRequest", "true")
            .header("User-Agent", CLIENT_NAME);
        for (name, value) in request.headers {
            http = http.header(name, value);
        }
        if let Some(body) = request.body {
            http = http.body(body);
        }
        let fetch = Arc::clone(&self.fetch);
        let accept = request.accept;
        let max_bytes = request.max_bytes;
        let sent = tokio::time::timeout(request.timeout, async move {
            let response = fetch.fetch(http).await.map_err(|_| unreachable())?;
            if !accept.contains(&response.status) {
                return Err(status_failure(response.status));
            }
            let declared = response.header("Content-Length");
            let encoded = response.header("Content-Encoding").is_some_and(|value| !value.is_empty());
            let expected = declared.filter(|_| !encoded).map(|declared| js::to_number(&declared));
            if expected.is_some_and(|expected| expected > max_bytes as f64) {
                return Err(too_large());
            }
            let headers = response.headers.clone();
            let mut body = response.body;
            let mut bytes = Vec::new();
            while let Some(chunk) = body.next().await {
                bytes.extend_from_slice(&chunk.map_err(|_| unreachable())?);
                if bytes.len() > max_bytes {
                    return Err(too_large());
                }
            }
            if expected.is_some_and(|expected| bytes.len() as f64 != expected) {
                return Err(unreachable());
            }
            Ok(Answer { headers, bytes })
        })
        .await;
        match sent {
            Ok(Ok(answer)) => Ok(answer),
            Ok(Err(error)) => {
                if error.reason == Reason::Unauthorized && error.message == "HTTP 401" {
                    self.refuse(record);
                }
                Err(error)
            }
            Err(_) => Err(unreachable()),
        }
    }

    fn refuse(&self, record: &Arc<Record>) {
        *self.refused.lock().unwrap_or_else(PoisonError::into_inner) = Some((Arc::clone(record), js::now_ms()));
        let current = self.cloud_sync.record();
        if current.as_ref().is_some_and(|current| current.same_account(record)) {
            self.cloud_sync.report_unauthorized(current.as_ref());
        }
    }
}

fn require_live_path(path: &str) -> Result<(), Failure> {
    if is_live_path(path) { Ok(()) } else { Err(failure(Reason::Unexpected, "The path is not a live page.")) }
}
