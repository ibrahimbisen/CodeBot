//! The HTTP client for velmd's `/api/v1` routes (Velm `crates/velmd/src/serve.rs`).
//!
//! Blocking (ureq): every caller already runs off the async workers (`spawn_blocking` in the core, the same in a
//! runtime adapter). Every route except `/health` wants `Authorization: Bearer <token>`.

use std::io::Read;
use std::time::Duration;

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::Value;

use crate::answer::Failure;
use crate::endpoint::{Endpoint, NOT_RUNNING};

/// velmd's cap on a sync or import body (`sync::MAX_BODY`).
pub const MAX_SYNC_BODY: usize = 8 * 1024 * 1024;
/// velmd's cap on one picture (`blobs.rs`).
pub const MAX_BLOB: usize = 64 * 1024 * 1024;
/// The largest board snapshot this client reads.
const MAX_SNAPSHOT: u64 = 512 * 1024 * 1024;
/// The largest JSON answer this client reads.
const MAX_JSON: u64 = 16 * 1024 * 1024;
/// The largest export this client reads.
const MAX_EXPORT: u64 = 256 * 1024 * 1024;

/// What a path segment keeps unescaped. Board ids are file stems with spaces and any other character in them.
const SEGMENT: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.').remove(b'~');

/// One row of `GET /api/v1/boards`.
#[derive(Debug, Clone, PartialEq)]
pub struct BoardRow {
    pub id: String,
    pub title: String,
    pub items: u64,
    /// Milliseconds since the epoch, 0 when unknown.
    pub modified: u64,
}

/// A reply that is not 2xx: the status and the server's one-line reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    pub status: u16,
    pub reason: String,
}

/// A request that failed: either velmd answered with an error status, or it could not be reached at all.
#[derive(Debug, Clone, PartialEq)]
pub enum CallError {
    Refused(Refused),
    Unreachable(String),
}

impl CallError {
    pub fn status(&self) -> Option<u16> {
        match self {
            CallError::Refused(refused) => Some(refused.status),
            CallError::Unreachable(_) => None,
        }
    }

    /// The general wording for failures a caller does not treat specially.
    pub fn into_failure(self) -> Failure {
        match self {
            CallError::Unreachable(_) => Failure::new(NOT_RUNNING),
            CallError::Refused(Refused { status: 401 | 403, .. }) => Failure::new(
                "Velm refused the connection key CodeBot gave it. Restart Velm from CodeBot, then try again.",
            ),
            CallError::Refused(Refused { status: 503, .. }) => {
                Failure::new("Velm is busy. Wait a few seconds, then try again.")
            }
            CallError::Refused(Refused { status, reason }) if status >= 500 => Failure::new(format!(
                "Velm failed while answering ({}). Try again; if it keeps failing, restart Velm from CodeBot.",
                if reason.is_empty() { format!("status {status}") } else { reason }
            )),
            CallError::Refused(Refused { status, reason }) => Failure::new(if reason.is_empty() {
                format!("Velm refused the request (status {status}).")
            } else {
                format!("Velm refused the request: {reason}.")
            }),
        }
    }
}

type CallResult<T> = Result<T, CallError>;

/// A velmd at one endpoint.
pub struct Velmd {
    base: String,
    token: Option<String>,
    agent: ureq::Agent,
}

impl Velmd {
    pub fn new(endpoint: &Endpoint) -> Self {
        let config = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            // velmd is on this machine: a proxy from the environment must not be asked for it.
            .proxy(None)
            .timeout_connect(Some(Duration::from_secs(5)))
            .timeout_global(Some(Duration::from_secs(120)))
            .user_agent("CodeBot")
            .build();
        Self { base: endpoint.url.clone(), token: endpoint.token.clone(), agent: ureq::Agent::new_with_config(config) }
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    /// Names this start of velmd: its address and its token, which is new at every start (as a hash, so the token is
    /// not kept anywhere else). A board copy is kept per start, so after a restart, which may reuse the port but can
    /// serve another data folder, every board is loaded afresh.
    pub fn start_key(&self) -> String {
        let mut hasher = blake3::Hasher::new();
        hasher.update(self.base.as_bytes());
        hasher.update(b"\n");
        hasher.update(self.token.as_deref().unwrap_or_default().as_bytes());
        hasher.finalize().to_hex().to_string()
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    fn board_path(id: &str, rest: &str) -> String {
        format!("/api/v1/boards/{}{rest}", utf8_percent_encode(id, SEGMENT))
    }

    fn authorization(&self) -> Option<String> {
        self.token.as_ref().map(|token| format!("Bearer {token}"))
    }

    fn get(&self, path: &str, limit: u64) -> CallResult<(Vec<u8>, Option<String>)> {
        let mut request = self.agent.get(self.url(path));
        if let Some(auth) = self.authorization() {
            request = request.header("Authorization", auth);
        }
        finish(request.call(), limit)
    }

    fn post(&self, path: &str, content_type: &str, body: &[u8], limit: u64) -> CallResult<(Vec<u8>, Option<String>)> {
        let mut request = self.agent.post(self.url(path)).header("Content-Type", content_type);
        if let Some(auth) = self.authorization() {
            request = request.header("Authorization", auth);
        }
        finish(request.send(body), limit)
    }

    /// `GET /api/v1/health`.
    pub fn health(&self) -> CallResult<Value> {
        let (body, _) = self.get("/api/v1/health", MAX_JSON)?;
        json(&body)
    }

    /// `GET /api/v1/boards`.
    pub fn boards(&self) -> CallResult<Vec<BoardRow>> {
        let (body, _) = self.get("/api/v1/boards", MAX_JSON)?;
        let rows = json(&body)?;
        let Some(rows) = rows.as_array() else {
            return Err(bad_reply("the board list is not a JSON array"));
        };
        Ok(rows
            .iter()
            .filter_map(|row| {
                Some(BoardRow {
                    id: row.get("id")?.as_str()?.to_owned(),
                    title: row.get("title").and_then(Value::as_str).unwrap_or_default().to_owned(),
                    items: row.get("items").and_then(Value::as_u64).unwrap_or(0),
                    modified: row.get("modified").and_then(Value::as_u64).unwrap_or(0),
                })
            })
            .collect())
    }

    /// `GET /api/v1/library`: `{boards: [{id, title, items, modified, starred, space, trashed}], spaces}`. Newer
    /// velmd builds only; an older one answers 404 and the caller falls back to [`Self::boards`].
    pub fn library(&self) -> CallResult<Value> {
        let (body, _) = self.get("/api/v1/library", MAX_JSON)?;
        json(&body)
    }

    /// `GET /api/v1/blobs/{hash}`: a stored picture.
    pub fn blob(&self, hash: &str) -> CallResult<Vec<u8>> {
        self.get(&format!("/api/v1/blobs/{hash}"), MAX_BLOB as u64).map(|(body, _)| body)
    }

    /// `POST /api/v1/boards` with the name as the body: makes an empty board, answers `{id, title}`.
    pub fn create_board(&self, name: &str) -> CallResult<(String, String)> {
        let (body, _) = self.post("/api/v1/boards", "text/plain; charset=utf-8", name.as_bytes(), MAX_JSON)?;
        let made = json(&body)?;
        let id = made.get("id").and_then(Value::as_str).ok_or_else(|| bad_reply("no id for the new board"))?;
        let title = made.get("title").and_then(Value::as_str).unwrap_or(name);
        Ok((id.to_owned(), title.to_owned()))
    }

    /// `GET /api/v1/boards/{id}/snapshot`: the whole board as a Loro snapshot.
    pub fn snapshot(&self, id: &str) -> CallResult<Vec<u8>> {
        self.get(&Self::board_path(id, "/snapshot"), MAX_SNAPSHOT).map(|(body, _)| body)
    }

    /// `POST /api/v1/boards/{id}/sync`. Sends `[u32 LE length][version vector][delta]` and returns the server's
    /// version vector and the updates this client lacks.
    pub fn sync(&self, id: &str, version: &[u8], delta: &[u8]) -> CallResult<(Vec<u8>, Vec<u8>)> {
        let length = u32::try_from(version.len()).map_err(|_| bad_reply("a version vector this large cannot be sent"))?;
        let mut body = Vec::with_capacity(4 + version.len() + delta.len());
        body.extend_from_slice(&length.to_le_bytes());
        body.extend_from_slice(version);
        body.extend_from_slice(delta);
        let (reply, _) =
            self.post(&Self::board_path(id, "/sync"), "application/octet-stream", &body, MAX_SNAPSHOT)?;
        split_frame(&reply).ok_or_else(|| bad_reply("the sync reply is not a version and updates"))
    }

    /// `POST /api/v1/import?title=…` with Miro's clipboard HTML. Answers velmd's summary object.
    pub fn import_miro(&self, title: Option<&str>, html: &str) -> CallResult<Value> {
        let path = match title {
            Some(title) => format!("/api/v1/import?title={}", utf8_percent_encode(title, SEGMENT)),
            None => "/api/v1/import".to_owned(),
        };
        let (body, _) = self.post(&path, "text/html; charset=utf-8", html.as_bytes(), MAX_JSON)?;
        json(&body)
    }

    /// `POST /api/v1/blobs/missing`: which of these hashes the server does not hold yet.
    pub fn missing_blobs(&self, hashes: &[String]) -> CallResult<Vec<String>> {
        let request = serde_json::to_vec(hashes).map_err(|e| bad_reply(&e.to_string()))?;
        let (body, _) = self.post("/api/v1/blobs/missing", "application/json", &request, MAX_JSON)?;
        let missing = json(&body)?;
        Ok(missing.as_array().map(|a| a.iter().filter_map(|h| h.as_str().map(str::to_owned)).collect()).unwrap_or_default())
    }

    /// `POST /api/v1/blobs/{hash}`: stores a picture under the BLAKE3 of its bytes (velmd checks it).
    pub fn put_blob(&self, hash: &str, bytes: &[u8]) -> CallResult<()> {
        self.post(&format!("/api/v1/blobs/{hash}"), "application/octet-stream", bytes, MAX_JSON).map(|_| ())
    }

    /// `GET /api/v1/boards/{id}/export?format=…` (requested from VB; see `69bec9a41:docs/rust-migration/status/velm-tools.md`).
    /// Answers the bytes and their content type.
    pub fn export(&self, id: &str, format: &str, frame: Option<&str>, scale: Option<f64>) -> CallResult<(Vec<u8>, Option<String>)> {
        let mut path = Self::board_path(id, &format!("/export?format={format}"));
        if let Some(frame) = frame {
            path.push_str(&format!("&frame={}", utf8_percent_encode(frame, SEGMENT)));
        }
        if let Some(scale) = scale {
            path.push_str(&format!("&scale={scale}"));
        }
        self.get(&path, MAX_EXPORT)
    }
}

fn finish(
    response: Result<ureq::http::Response<ureq::Body>, ureq::Error>,
    limit: u64,
) -> CallResult<(Vec<u8>, Option<String>)> {
    let mut response = response.map_err(|error| CallError::Unreachable(error.to_string()))?;
    let status = response.status().as_u16();
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    if !(200..300).contains(&status) {
        // A refusal is one short line of text; read at most a little of it.
        let mut reason = String::new();
        let _ = response.body_mut().as_reader().take(2048).read_to_string(&mut reason);
        let reason = reason.lines().next().unwrap_or_default().trim().trim_end_matches('.').to_owned();
        return Err(CallError::Refused(Refused { status, reason }));
    }
    let body = response
        .body_mut()
        .with_config()
        .limit(limit)
        .read_to_vec()
        .map_err(|error| CallError::Unreachable(error.to_string()))?;
    Ok((body, content_type))
}

fn json(body: &[u8]) -> CallResult<Value> {
    serde_json::from_slice(body).map_err(|e| bad_reply(&format!("the answer is not JSON ({e})")))
}

fn bad_reply(what: &str) -> CallError {
    CallError::Refused(Refused { status: 502, reason: format!("velmd sent a reply this client cannot read: {what}") })
}

/// `[u32 LE length][version][rest]`, every read bounds-checked.
pub fn split_frame(body: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    let header: [u8; 4] = body.get(..4)?.try_into().ok()?;
    let declared = usize::try_from(u32::from_le_bytes(header)).ok()?;
    let rest = body.get(4..)?;
    Some((rest.get(..declared)?.to_vec(), rest.get(declared..)?.to_vec()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_splits_and_refuses_a_lie_about_its_length() {
        let mut body = 3u32.to_le_bytes().to_vec();
        body.extend_from_slice(b"abcdef");
        assert_eq!(split_frame(&body), Some((b"abc".to_vec(), b"def".to_vec())));
        let mut lying = u32::MAX.to_le_bytes().to_vec();
        lying.extend_from_slice(b"ab");
        assert_eq!(split_frame(&lying), None);
        assert_eq!(split_frame(b"ab"), None);
    }

    #[test]
    fn each_start_of_velmd_has_its_own_key() {
        let at = |url: &str, token: Option<&str>| Velmd::new(&Endpoint::new(url, token.map(str::to_owned))).start_key();
        let first = at("http://127.0.0.1:9000", Some("a".repeat(64).as_str()));
        assert_eq!(first, at("http://127.0.0.1:9000/", Some("a".repeat(64).as_str())), "the same start");
        assert_ne!(first, at("http://127.0.0.1:9000", Some("b".repeat(64).as_str())), "a restart on the same port");
        assert_ne!(first, at("http://127.0.0.1:9001", Some("a".repeat(64).as_str())));
        assert_ne!(first, at("http://127.0.0.1:9000", None));
        assert!(!first.contains(&"a".repeat(8)), "the key is not in it");
    }

    #[test]
    fn a_board_id_is_one_escaped_path_segment() {
        assert_eq!(Velmd::board_path("BMW 2020 530i g30", "/snapshot"), "/api/v1/boards/BMW%202020%20530i%20g30/snapshot");
        assert_eq!(Velmd::board_path("a/../b?c#d", ""), "/api/v1/boards/a%2F..%2Fb%3Fc%23d");
    }
}
