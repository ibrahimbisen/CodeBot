use crate::http::{CLIENT_NAME, Fetch, Request, Response, basic_authorization};
use crate::js;
use crate::texts;
use serde_json::Value;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
pub const LOGIN_LIFETIME_MS: i64 = 20 * 60_000;
const MAX_ANSWER_CHARACTERS: usize = 256 * 1024;
const TIMEOUT_TEXT: &str = "The operation was aborted due to timeout";
const ABORTED_TEXT: &str = "This operation was aborted";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure(pub String);

impl Failure {
    pub fn text(text: &str) -> Self {
        Self(text.to_owned())
    }
}

fn unexpected() -> Failure {
    Failure::text(texts::CLOUD_SYNC_UNEXPECTED_ANSWER)
}

fn unreachable() -> Failure {
    Failure::text(texts::CLOUD_SYNC_UNREACHABLE)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Credentials {
    pub login_name: String,
    pub app_password: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Login {
    pub login_url: String,
    pub endpoint: String,
    pub token: String,
    pub expires_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum User {
    Known(String),
    Refused,
}

pub fn normalize_url(value: &str) -> Result<String, Failure> {
    let invalid = || Failure::text(texts::CLOUD_SYNC_ADDRESS_INVALID);
    let trimmed = js::trim(value);
    let has_scheme = {
        let letters = trimmed.bytes().take_while(u8::is_ascii_alphabetic).count();
        letters > 0 && trimmed[letters..].starts_with("://")
    };
    let source = if has_scheme { trimmed.to_owned() } else { format!("https://{trimmed}") };
    let url = url::Url::parse(&source).map_err(|_| invalid())?;
    let host = url.host_str().unwrap_or_default();
    let loopback = host == "127.0.0.1" || host == "localhost" || host == "[::1]";
    let secure = url.scheme() == "https" || (url.scheme() == "http" && loopback);
    let has_search = url.query().is_some_and(|query| !query.is_empty());
    let has_hash = url.fragment().is_some_and(|fragment| !fragment.is_empty());
    let has_user = !url.username().is_empty() || url.password().is_some_and(|password| !password.is_empty());
    if !secure || has_search || has_hash || has_user {
        return Err(invalid());
    }
    Ok(format!("{}{}", url.origin().ascii_serialization(), url.path().trim_end_matches('/')))
}

fn same_origin(candidate: &str, server_url: &str) -> Result<String, Failure> {
    let url = url::Url::parse(candidate).map_err(|_| unexpected())?;
    let server = url::Url::parse(server_url).map_err(|_| unexpected())?;
    if url.origin().ascii_serialization() != server.origin().ascii_serialization() {
        return Err(unexpected());
    }
    Ok(url.to_string())
}

pub async fn send(
    fetch: &dyn Fetch,
    request: Request,
    signal: Option<&CancellationToken>,
) -> Result<Response, Failure> {
    let mut request = request;
    let extra = std::mem::take(&mut request.headers);
    request = request.header("Accept", "application/json").header("User-Agent", CLIENT_NAME);
    for (name, value) in extra {
        request = request.header(&name, value);
    }
    let call = fetch.fetch(request);
    let answer = match signal {
        Some(signal) => tokio::select! {
            biased;
            () = signal.cancelled() => return Err(unreachable()),
            answer = tokio::time::timeout(REQUEST_TIMEOUT, call) => answer,
        },
        None => tokio::time::timeout(REQUEST_TIMEOUT, call).await,
    };
    match answer {
        Ok(Ok(response)) => Ok(response),
        _ => Err(unreachable()),
    }
}

async fn answer_text(response: Response, signal: Option<&CancellationToken>, started: tokio::time::Instant) -> Result<String, Failure> {
    let left = REQUEST_TIMEOUT.saturating_sub(started.elapsed());
    let read = tokio::time::timeout(left, response.text());
    let text = match signal {
        Some(signal) => tokio::select! {
            biased;
            () = signal.cancelled() => return Err(Failure::text(ABORTED_TEXT)),
            text = read => text,
        },
        None => read.await,
    };
    match text {
        Ok(Ok(text)) => Ok(text),
        Ok(Err(error)) => Err(Failure(error)),
        Err(_) => Err(Failure::text(TIMEOUT_TEXT)),
    }
}

async fn answer<T>(
    response: Response,
    signal: Option<&CancellationToken>,
    started: tokio::time::Instant,
    decode: impl FnOnce(&Value) -> Option<T>,
) -> Result<T, Failure> {
    let text = answer_text(response, signal, started).await?;
    if js::length(&text) > MAX_ANSWER_CHARACTERS {
        return Err(unexpected());
    }
    let value: Value = serde_json::from_str(&text).map_err(|_| unexpected())?;
    decode(&value).ok_or_else(unexpected)
}

fn non_empty<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str).filter(|text| !text.is_empty())
}

fn record(value: &Value) -> Option<&Value> {
    value.is_object().then_some(value)
}

pub async fn start_login(fetch: &dyn Fetch, server_url: &str, signal: &CancellationToken) -> Result<Login, Failure> {
    let started = tokio::time::Instant::now();
    let response = send(fetch, Request::new("POST", format!("{server_url}/index.php/login/v2")), Some(signal)).await?;
    if !response.ok() {
        return Err(unexpected());
    }
    let start = answer(response, Some(signal), started, |value| {
        let value = record(value)?;
        let login = non_empty(value, "login")?;
        let poll = record(value.get("poll")?)?;
        Some((login.to_owned(), non_empty(poll, "endpoint")?.to_owned(), non_empty(poll, "token")?.to_owned()))
    })
    .await?;
    Ok(Login {
        login_url: same_origin(&start.0, server_url)?,
        endpoint: same_origin(&start.1, server_url)?,
        token: start.2,
        expires_at: js::now_ms() + LOGIN_LIFETIME_MS,
    })
}

pub async fn poll_login(fetch: &dyn Fetch, login: &Login, signal: &CancellationToken) -> Result<Option<Credentials>, Failure> {
    let started = tokio::time::Instant::now();
    let request = Request::new("POST", login.endpoint.clone())
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(js::form_encode(&[("token", &login.token)]));
    let response = send(fetch, request, Some(signal)).await?;
    if response.status == 404 {
        return Ok(None);
    }
    if response.status >= 500 {
        // A server error can pass: the sign-in retries it, like a network error.
        return Err(unreachable());
    }
    if !response.ok() {
        return Err(unexpected());
    }
    answer(response, Some(signal), started, |value| {
        let value = record(value)?;
        Some(Credentials {
            login_name: non_empty(value, "loginName")?.to_owned(),
            app_password: non_empty(value, "appPassword")?.to_owned(),
        })
    })
    .await
    .map(Some)
}

pub async fn read_user(fetch: &dyn Fetch, server_url: &str, credentials: &Credentials) -> Result<User, Failure> {
    let started = tokio::time::Instant::now();
    let request = Request::new("GET", format!("{server_url}/ocs/v2.php/cloud/user?format=json"))
        .header("Authorization", basic_authorization(&credentials.login_name, &credentials.app_password))
        .header("OCS-APIRequest", "true");
    let response = send(fetch, request, None).await?;
    if response.status == 401 {
        return Ok(User::Refused);
    }
    if !response.ok() {
        return Err(unexpected());
    }
    answer(response, None, started, |value| {
        let id = non_empty(record(record(record(value)?.get("ocs")?)?.get("data")?)?, "id")?;
        Some(User::Known(id.to_owned()))
    })
    .await
}

pub async fn revoke_password(fetch: &dyn Fetch, server_url: &str, credentials: &Credentials) -> Result<(), Failure> {
    let request = Request::new("DELETE", format!("{server_url}/ocs/v2.php/core/apppassword"))
        .header("Authorization", basic_authorization(&credentials.login_name, &credentials.app_password))
        .header("OCS-APIRequest", "true");
    let response = send(fetch, request, None).await?;
    if !response.ok() && response.status != 401 {
        return Err(unexpected());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_are_normalized_like_the_app() {
        assert_eq!(normalize_url(" cloud.example.com/ ").unwrap(), "https://cloud.example.com");
        assert_eq!(normalize_url("https://cloud.example.com/nc//").unwrap(), "https://cloud.example.com/nc");
        assert_eq!(normalize_url("http://localhost:8080/").unwrap(), "http://localhost:8080");
        assert_eq!(normalize_url("http://[::1]:9/x").unwrap(), "http://[::1]:9/x");
        assert_eq!(normalize_url("https://c.example?").unwrap(), "https://c.example");
        assert!(normalize_url("http://cloud.example.com").is_err());
        assert!(normalize_url("https://u:p@cloud.example.com").is_err());
        assert!(normalize_url("https://cloud.example.com/?a=1").is_err());
        assert!(normalize_url("").is_err());
    }
}
