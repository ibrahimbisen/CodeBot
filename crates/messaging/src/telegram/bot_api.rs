//! Direct mode: the Telegram Bot API with the bot token on this computer, no relay.
//!
//! [`BotApiGateway`] answers the relay-style calls of the adapter (`TelegramCallParams`) with Bot API requests,
//! and [`TelegramPoller`] reads `getUpdates` and hands each update to the transport like the relay would.
//! `api_origin` is `https://api.telegram.org` in production and a local mock server in the tests.
use super::gateway::{TELEGRAM_CALL_METHODS, TelegramCallResult, TelegramGateway};
use crate::http::{
    FileFetch, HttpBody, HttpClient, HttpError, HttpRequest, Method, MultipartFile, multipart,
};
use crate::types::{AdapterError, AdapterResult, IngressDelivery, MessagingTransport};
use async_trait::async_trait;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;
use crate::backoff::{Backoff, ClientEnd};

pub const TELEGRAM_API_ORIGIN: &str = "https://api.telegram.org";
const CALL_TIMEOUT: Duration = Duration::from_secs(20);
const FILE_TIMEOUT: Duration = Duration::from_secs(120);
const TICKET_LIMIT: usize = 256;
const REFUSED_UPDATE_TIME: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, Clone)]
struct FileTicket {
    path: String,
}

#[derive(Debug, Clone)]
struct UploadTicket {
    params: Map<String, Value>,
}

/// `getUpdates` options.
#[derive(Debug, Clone)]
pub struct PollOptions {
    /// Seconds Telegram holds the request while there are no updates.
    pub long_poll_seconds: u64,
    /// The first wait after a failed poll. It doubles after each failure, up to `max_retry_delay`.
    pub retry_delay: Duration,
    pub max_retry_delay: Duration,
}

impl Default for PollOptions {
    fn default() -> Self {
        Self {
            long_poll_seconds: 25,
            retry_delay: Duration::from_secs(2),
            max_retry_delay: crate::backoff::DEFAULT_MAX_DELAY,
        }
    }
}

/// What the poller tells its owner about the connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PollState {
    /// A poll answered.
    Online,
    /// A poll failed; the next try waits with backoff.
    Retrying,
    /// Telegram asked to wait until this time (RFC 3339).
    RateLimited(String),
    /// Telegram answered 409: a webhook is set for this bot, or another program reads its updates.
    Conflict,
}

pub type PollReport = Arc<dyn Fn(PollState) + Send + Sync>;

pub struct BotApiGateway {
    origin: String,
    token: String,
    http: HttpClient,
    files: Mutex<HashMap<String, FileTicket>>,
    uploads: Mutex<HashMap<String, UploadTicket>>,
}

impl BotApiGateway {
    pub fn new(origin: &str, token: &str) -> Self {
        Self {
            origin: origin.trim_end_matches('/').to_string(),
            token: token.to_string(),
            http: HttpClient::new(),
            files: Mutex::new(HashMap::new()),
            uploads: Mutex::new(HashMap::new()),
        }
    }

    /// The numeric bot id: the part of the token before the colon.
    pub fn bot_id(&self) -> String {
        self.token.split(':').next().unwrap_or("").to_string()
    }

    fn method_url(&self, method: &str) -> String {
        format!("{}/bot{}/{method}", self.origin, self.token)
    }

    async fn request(
        &self,
        method: &str,
        body: HttpBody,
        timeout: Duration,
    ) -> AdapterResult<Value> {
        let request = HttpRequest::new(Method::Post, self.method_url(method))
            .body(body)
            .timeout(timeout);
        let response = self.http.send(request).await.map_err(unreachable)?;
        answer(response.status, response.json())
    }

    async fn api(&self, method: &str, params: Value) -> AdapterResult<Value> {
        self.request(method, HttpBody::Json(params), CALL_TIMEOUT)
            .await
    }

    /// `getUpdates`: the updates after `offset`, as JSON objects.
    pub async fn get_updates(&self, offset: i64, seconds: u64) -> AdapterResult<Vec<Value>> {
        let params = json!({ "offset": offset, "timeout": seconds, "allowed_updates": ["message", "callback_query", "my_chat_member"] });
        let timeout = Duration::from_secs(seconds) + CALL_TIMEOUT;
        match self
            .request("getUpdates", HttpBody::Json(params), timeout)
            .await?
        {
            Value::Array(updates) => Ok(updates),
            _ => Ok(Vec::new()),
        }
    }

    fn keep_ticket<T>(map: &Mutex<HashMap<String, T>>, ticket: T) -> String {
        let token = uuid::Uuid::new_v4().simple().to_string();
        let mut map = map.lock().unwrap();
        if map.len() >= TICKET_LIMIT {
            map.clear();
        }
        map.insert(token.clone(), ticket);
        token
    }
}

fn unreachable(error: HttpError) -> AdapterError {
    AdapterError::other(match error {
        HttpError::Timeout => "telegram_timeout".to_string(),
        HttpError::Transport(_) => "telegram_unreachable".to_string(),
    })
}

/// Turns a Bot API answer into a result value or a `Telegram` error.
fn answer(status: u16, body: Option<Value>) -> AdapterResult<Value> {
    let Some(body) = body else {
        return Err(AdapterError::Telegram {
            error_code: i64::from(status),
            description: format!("http_{status}"),
            retry_after: None,
        });
    };
    if body.get("ok") == Some(&Value::Bool(true)) {
        return Ok(body.get("result").cloned().unwrap_or(Value::Null));
    }
    Err(AdapterError::Telegram {
        error_code: body
            .get("error_code")
            .and_then(Value::as_i64)
            .unwrap_or_else(|| i64::from(status)),
        description: body
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("telegram_failed")
            .to_string(),
        retry_after: body
            .pointer("/parameters/retry_after")
            .and_then(Value::as_u64),
    })
}

fn message_id_of(result: &Value) -> Option<i64> {
    result.get("message_id").and_then(Value::as_i64)
}

#[async_trait]
impl TelegramGateway for BotApiGateway {
    fn available(&self) -> bool {
        true
    }

    async fn call(
        &self,
        _bot_id: &str,
        method: &str,
        params: Value,
    ) -> AdapterResult<TelegramCallResult> {
        if !TELEGRAM_CALL_METHODS.contains(&method) {
            return Err(AdapterError::other(format!("unknown_method:{method}")));
        }
        match method {
            "getMe" => {
                let me = self.api("getMe", json!({})).await?;
                Ok(TelegramCallResult {
                    bot_id: me.get("id").map(|id| id.to_string()),
                    username: me
                        .get("username")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    ..TelegramCallResult::default()
                })
            }
            "sendMessage" => {
                let result = self.api("sendMessage", params).await?;
                Ok(TelegramCallResult {
                    message_id: message_id_of(&result),
                    ..TelegramCallResult::default()
                })
            }
            "getFile" => {
                let file_id = params.get("file_id").cloned().unwrap_or(Value::Null);
                let file = self.api("getFile", json!({ "file_id": file_id })).await?;
                let Some(path) = file.get("file_path").and_then(Value::as_str) else {
                    return Err(AdapterError::other("no_file_path"));
                };
                let token = Self::keep_ticket(
                    &self.files,
                    FileTicket {
                        path: path.to_string(),
                    },
                );
                Ok(TelegramCallResult {
                    file_token: Some(token),
                    file_size: file.get("file_size").and_then(Value::as_u64),
                    ..TelegramCallResult::default()
                })
            }
            "sendDocument" => {
                let stored = params.as_object().cloned().unwrap_or_default();
                let token = Self::keep_ticket(&self.uploads, UploadTicket { params: stored });
                Ok(TelegramCallResult {
                    upload_token: Some(token),
                    ..TelegramCallResult::default()
                })
            }
            other => {
                self.api(other, params).await?;
                Ok(TelegramCallResult::default())
            }
        }
    }

    async fn download(
        &self,
        file_token: &str,
        destination: &Path,
        max_bytes: u64,
    ) -> AdapterResult<()> {
        let ticket = self.files.lock().unwrap().remove(file_token);
        let Some(ticket) = ticket else {
            return Err(AdapterError::other("unknown_file_token"));
        };
        let url = format!("{}/file/bot{}/{}", self.origin, self.token, ticket.path);
        match self
            .http
            .fetch_to_file(&url, Vec::new(), destination, max_bytes, FILE_TIMEOUT)
            .await
        {
            Ok(FileFetch::Done) => Ok(()),
            Ok(FileFetch::TooLarge) => Err(AdapterError::other("file_too_large")),
            Ok(FileFetch::Status(status)) => Err(AdapterError::other(format!("http_{status}"))),
            Ok(FileFetch::Redirect(_)) => Err(AdapterError::other("redirect")),
            Err(error) => Err(unreachable(error)),
        }
    }

    async fn upload(&self, upload_token: &str, path: &Path) -> AdapterResult<i64> {
        let ticket = self.uploads.lock().unwrap().remove(upload_token);
        let Some(ticket) = ticket else {
            return Err(AdapterError::other("unknown_upload_token"));
        };
        let bytes = tokio::fs::read(path)
            .await
            .map_err(|error| AdapterError::other(error.to_string()))?;
        let name = ticket
            .params
            .get("file_name")
            .and_then(Value::as_str)
            .unwrap_or("file")
            .to_string();
        let mut fields: Vec<(String, String)> = Vec::new();
        for (key, value) in &ticket.params {
            if key == "file_name" {
                continue;
            }
            // Nested values (reply_parameters) are JSON strings in a multipart form.
            fields.push((
                key.clone(),
                value
                    .as_str()
                    .map_or_else(|| value.to_string(), str::to_string),
            ));
        }
        let field_refs: Vec<(&str, &str)> = fields
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let (content_type, body) = multipart(
            &field_refs,
            Some(MultipartFile {
                field: "document",
                name: &name,
                mime_type: "application/octet-stream",
                bytes: &bytes,
            }),
        );
        let result = self
            .request(
                "sendDocument",
                HttpBody::Bytes {
                    data: body,
                    content_type,
                },
                FILE_TIMEOUT,
            )
            .await?;
        message_id_of(&result).ok_or_else(|| AdapterError::other("no_message_id"))
    }
}

/// Reads `getUpdates` and hands every update to a transport until cancelled.
pub struct TelegramPoller {
    gateway: Arc<BotApiGateway>,
    transport: Arc<dyn MessagingTransport>,
    options: PollOptions,
    report: PollReport,
}

impl TelegramPoller {
    pub fn new(
        gateway: Arc<BotApiGateway>,
        transport: Arc<dyn MessagingTransport>,
        options: PollOptions,
    ) -> Self {
        Self {
            gateway,
            transport,
            options,
            report: Arc::new(|_| {}),
        }
    }

    /// Gets the state changes of the poll (online, retrying, rate limited, conflict).
    pub fn with_report(mut self, report: PollReport) -> Self {
        self.report = report;
        self
    }

    /// Runs until `cancel` fires, or until Telegram refuses the token (401 or 404 on `getUpdates`).
    /// The caller owns the task (see `69bec9a41:docs/rust-migration/runtime-pattern.md`).
    pub async fn run(self, cancel: CancellationToken) -> ClientEnd {
        let mut offset = 0i64;
        let mut taken: HashSet<i64> = HashSet::new();
        let mut refused: HashMap<i64, Instant> = HashMap::new();
        let bot_id = self.gateway.bot_id();
        let mut backoff = Backoff::new(self.options.retry_delay, self.options.max_retry_delay);
        let mut last: Option<PollState> = None;
        let mut report = |state: PollState| {
            if last.as_ref() != Some(&state) {
                last = Some(state.clone());
                (self.report)(state);
            }
        };
        loop {
            let polled = tokio::select! {
                () = cancel.cancelled() => return ClientEnd::Cancelled,
                polled = self.gateway.get_updates(offset, self.options.long_poll_seconds) => polled,
            };
            match polled {
                Ok(updates) => {
                    backoff.reset();
                    report(PollState::Online);
                    let mut next = offset;
                    let mut first_refused: Option<i64> = None;
                    for update in updates {
                        let id = update.get("update_id").and_then(Value::as_i64);
                        if let Some(id) = id {
                            next = next.max(id + 1);
                            if taken.contains(&id) {
                                continue;
                            }
                        }
                        let body = serde_json::to_vec(&update).unwrap_or_default();
                        let answer = self.transport
                            .deliver(IngressDelivery::Telegram {
                                bot_id: bot_id.clone(),
                                body,
                                linked: true,
                            })
                            .await;
                        let Some(id) = id else { continue };
                        let since = *refused.entry(id).or_insert_with(Instant::now);
                        if answer.status < 500 {
                            taken.insert(id);
                        } else if since.elapsed() >= REFUSED_UPDATE_TIME {
                            tracing::warn!("A Telegram update was not taken in time and is skipped.");
                            taken.insert(id);
                        } else {
                            first_refused = Some(first_refused.map_or(id, |first| first.min(id)));
                        }
                    }
                    offset = first_refused.unwrap_or(next);
                    taken.retain(|id| *id >= offset);
                    refused.retain(|id, _| *id >= offset);
                    if first_refused.is_some() {
                        tokio::select! {
                            () = cancel.cancelled() => return ClientEnd::Cancelled,
                            () = tokio::time::sleep(self.options.retry_delay) => {}
                        }
                    }
                }
                Err(error) => {
                    tracing::warn!(error = %error, "The Telegram poll failed.");
                    let wait = match &error {
                        AdapterError::Telegram { error_code: 401 | 404, .. } => return ClientEnd::Refused,
                        AdapterError::Telegram { error_code: 429, retry_after, .. } => {
                            let seconds = retry_after.unwrap_or(5).max(1);
                            report(PollState::RateLimited(crate::js::iso_from_ms(crate::js::now_ms() + (seconds as i64) * 1000)));
                            Duration::from_secs(seconds)
                        }
                        AdapterError::Telegram { error_code: 409, .. } => {
                            report(PollState::Conflict);
                            backoff.next_delay()
                        }
                        _ => {
                            report(PollState::Retrying);
                            backoff.next_delay()
                        }
                    };
                    tokio::select! {
                        () = cancel.cancelled() => return ClientEnd::Cancelled,
                        () = tokio::time::sleep(wait) => {}
                    }
                }
            }
        }
    }
}
