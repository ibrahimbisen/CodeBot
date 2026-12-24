//! A small HTTP client for the connectors. It wraps `ureq` (blocking) and runs each call in `spawn_blocking`,
//! so it works on any tokio runtime. Redirects are never followed: the connectors check every hop themselves
//! (a redirect may lead to a host that must not get the bot token).
use serde_json::Value;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);
const DEFAULT_RESPONSE_LIMIT: u64 = 16 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    Put,
    Delete,
    Patch,
}

#[derive(Debug, Clone)]
pub enum HttpBody {
    Empty,
    Bytes { data: Vec<u8>, content_type: String },
    Form(Vec<(String, String)>),
    Json(Value),
}

#[derive(Debug, Clone)]
pub struct HttpRequest {
    pub method: Method,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: HttpBody,
    pub timeout: Duration,
    pub response_limit: u64,
}

impl HttpRequest {
    pub fn new(method: Method, url: impl Into<String>) -> Self {
        Self {
            method,
            url: url.into(),
            headers: Vec::new(),
            body: HttpBody::Empty,
            timeout: DEFAULT_TIMEOUT,
            response_limit: DEFAULT_RESPONSE_LIMIT,
        }
    }
    pub fn header(mut self, name: &str, value: impl Into<String>) -> Self {
        self.headers.push((name.to_string(), value.into()));
        self
    }
    pub fn body(mut self, body: HttpBody) -> Self {
        self.body = body;
        self
    }
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
    pub fn json(&self) -> Option<Value> {
        serde_json::from_slice(&self.body).ok()
    }
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HttpError {
    #[error("the request failed: {0}")]
    Transport(String),
    #[error("the request timed out")]
    Timeout,
}

#[derive(Clone)]
pub struct HttpClient {
    agent: Arc<ureq::Agent>,
}

impl Default for HttpClient {
    fn default() -> Self {
        Self::new()
    }
}

fn map_error(error: ureq::Error) -> HttpError {
    match error {
        ureq::Error::Timeout(_) => HttpError::Timeout,
        other => HttpError::Transport(other.to_string()),
    }
}

impl HttpClient {
    pub fn new() -> Self {
        let config = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .tls_config(codebot_tls::for_ureq())
            .max_redirects(0)
            .timeout_global(Some(DEFAULT_TIMEOUT))
            .user_agent("CodeBot")
            .build();
        Self {
            agent: Arc::new(ureq::Agent::new_with_config(config)),
        }
    }

    pub async fn send(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        let agent = Arc::clone(&self.agent);
        tokio::task::spawn_blocking(move || send_blocking(&agent, request))
            .await
            .map_err(|error| HttpError::Transport(error.to_string()))?
    }

    /// Streams a response body into a file (mode 0600 on Unix). One request, no redirect following.
    /// The file is removed when the download fails or is too large.
    pub async fn fetch_to_file(
        &self,
        url: &str,
        headers: Vec<(String, String)>,
        destination: &Path,
        max_bytes: u64,
        timeout: Duration,
    ) -> Result<FileFetch, HttpError> {
        let agent = Arc::clone(&self.agent);
        let url = url.to_string();
        let destination = destination.to_path_buf();
        tokio::task::spawn_blocking(move || {
            fetch_blocking(&agent, &url, &headers, &destination, max_bytes, timeout)
        })
        .await
        .map_err(|error| HttpError::Transport(error.to_string()))?
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileFetch {
    Done,
    Redirect(String),
    Status(u16),
    TooLarge,
}

fn send_blocking(agent: &ureq::Agent, request: HttpRequest) -> Result<HttpResponse, HttpError> {
    let HttpRequest {
        method,
        url,
        headers,
        body,
        timeout,
        response_limit,
    } = request;
    let (content_type, payload): (Option<String>, Option<Vec<u8>>) = match body {
        HttpBody::Empty => (None, None),
        HttpBody::Bytes { data, content_type } => (Some(content_type), Some(data)),
        HttpBody::Form(pairs) => {
            let mut serializer = url::form_urlencoded::Serializer::new(String::new());
            for (key, value) in &pairs {
                serializer.append_pair(key, value);
            }
            (
                Some("application/x-www-form-urlencoded; charset=utf-8".to_string()),
                Some(serializer.finish().into_bytes()),
            )
        }
        HttpBody::Json(value) => (
            Some("application/json".to_string()),
            Some(
                serde_json::to_vec(&value)
                    .map_err(|error| HttpError::Transport(error.to_string()))?,
            ),
        ),
    };
    let result = match method {
        Method::Get | Method::Delete => {
            let mut builder = if method == Method::Get {
                agent.get(&url)
            } else {
                agent.delete(&url)
            };
            for (name, value) in &headers {
                builder = builder.header(name, value);
            }
            let mut builder = builder.config().timeout_global(Some(timeout)).build();
            if let Some(content_type) = &content_type {
                builder = builder.header("content-type", content_type);
            }
            builder.call()
        }
        Method::Post | Method::Put | Method::Patch => {
            let mut builder = match method {
                Method::Post => agent.post(&url),
                Method::Put => agent.put(&url),
                _ => agent.patch(&url),
            };
            for (name, value) in &headers {
                builder = builder.header(name, value);
            }
            if let Some(content_type) = &content_type {
                builder = builder.header("content-type", content_type);
            }
            builder
                .config()
                .timeout_global(Some(timeout))
                .build()
                .send(payload.unwrap_or_default())
        }
    };
    let mut response = result.map_err(map_error)?;
    let status = response.status().as_u16();
    let headers = response
        .headers()
        .iter()
        .filter_map(|(name, value)| {
            Some((name.as_str().to_string(), value.to_str().ok()?.to_string()))
        })
        .collect();
    let body = response
        .body_mut()
        .with_config()
        .limit(response_limit)
        .read_to_vec()
        .map_err(map_error)?;
    Ok(HttpResponse {
        status,
        headers,
        body,
    })
}

fn fetch_blocking(
    agent: &ureq::Agent,
    url: &str,
    headers: &[(String, String)],
    destination: &Path,
    max_bytes: u64,
    timeout: Duration,
) -> Result<FileFetch, HttpError> {
    let mut builder = agent.get(url);
    for (name, value) in headers {
        builder = builder.header(name, value);
    }
    let response = builder
        .config()
        .timeout_global(Some(timeout))
        .build()
        .call()
        .map_err(map_error)?;
    let status = response.status().as_u16();
    if (300..400).contains(&status) {
        return Ok(
            match response
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
            {
                Some(location) => FileFetch::Redirect(location.to_string()),
                None => FileFetch::Status(status),
            },
        );
    }
    if !(200..300).contains(&status) {
        return Ok(FileFetch::Status(status));
    }
    let announced = response
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    if announced > max_bytes {
        return Ok(FileFetch::TooLarge);
    }
    let mut reader = response
        .into_body()
        .into_with_config()
        .limit(max_bytes + 1)
        .reader();
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(destination)
        .map_err(|error| HttpError::Transport(error.to_string()))?;
    let outcome = (|| -> Result<FileFetch, HttpError> {
        let mut received = 0u64;
        let mut buffer = [0u8; 64 * 1024];
        loop {
            let read = reader
                .read(&mut buffer)
                .map_err(|error| HttpError::Transport(error.to_string()))?;
            if read == 0 {
                return Ok(FileFetch::Done);
            }
            received += read as u64;
            if received > max_bytes {
                return Ok(FileFetch::TooLarge);
            }
            file.write_all(&buffer[..read])
                .map_err(|error| HttpError::Transport(error.to_string()))?;
        }
    })();
    drop(file);
    if !matches!(outcome, Ok(FileFetch::Done)) {
        let _ = std::fs::remove_file(destination);
    }
    outcome
}

/// A `multipart/form-data` body. Returns the content type (with the boundary) and the bytes.
pub fn multipart(fields: &[(&str, &str)], file: Option<MultipartFile<'_>>) -> (String, Vec<u8>) {
    let boundary = format!("----codebot{}", uuid::Uuid::new_v4().simple());
    let mut body: Vec<u8> = Vec::new();
    for (name, value) in fields {
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{}\"\r\n\r\n",
                quote(name)
            )
            .as_bytes(),
        );
        body.extend_from_slice(value.as_bytes());
        body.extend_from_slice(b"\r\n");
    }
    if let Some(file) = file {
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{}\"; filename=\"{}\"\r\nContent-Type: {}\r\n\r\n",
                quote(file.field),
                quote(file.name),
                file.mime_type
            )
            .as_bytes(),
        );
        body.extend_from_slice(file.bytes);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

pub struct MultipartFile<'a> {
    pub field: &'a str,
    pub name: &'a str,
    pub mime_type: &'a str,
    pub bytes: &'a [u8],
}

fn quote(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace(['\r', '\n'], " ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multipart_has_fields_and_file() {
        let (content_type, body) = multipart(
            &[("chat_id", "5")],
            Some(MultipartFile {
                field: "document",
                name: "a\"b.txt",
                mime_type: "text/plain",
                bytes: b"hello",
            }),
        );
        let boundary = content_type.split("boundary=").nth(1).unwrap().to_string();
        let text = String::from_utf8(body).unwrap();
        assert!(text.contains("name=\"chat_id\"\r\n\r\n5\r\n"));
        assert!(text.contains("filename=\"a\\\"b.txt\""));
        assert!(text.ends_with(&format!("--{boundary}--\r\n")));
    }
}
