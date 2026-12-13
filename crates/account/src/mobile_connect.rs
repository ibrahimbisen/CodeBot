//! Mobile Connect (`@codebot/contracts/mobile-connect` and `mobile-connect-host.ts`): the host binding, the
//! `codebot://mobile-connect` address and the publish step of the host before a ticket or link.
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Value, json};
use url::Url;

use crate::errors::AuthError;
use crate::js;
use crate::ports::{AccountHost, HostStartStatus};
use crate::texts;

static HOST_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new("^[A-Za-z0-9-]{1,128}$").unwrap());
static FINGERPRINT: LazyLock<Regex> = LazyLock::new(|| Regex::new("^[A-Za-z0-9_-]{43}$").unwrap());
pub static LINK_TOKEN: LazyLock<Regex> = LazyLock::new(|| Regex::new("^[A-Za-z0-9_-]{32,128}$").unwrap());

/// `MobileConnectHostBinding`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostBinding {
    pub host_id: String,
    pub fingerprint: String,
}

impl HostBinding {
    /// `isMobileConnectHostBinding(value)`.
    pub fn from_value(value: &Value) -> Option<Self> {
        let host_id = value.get("hostId")?.as_str()?;
        let fingerprint = value.get("fingerprint")?.as_str()?;
        (HOST_ID.is_match(host_id) && FINGERPRINT.is_match(fingerprint))
            .then(|| Self { host_id: host_id.to_owned(), fingerprint: fingerprint.to_owned() })
    }

    pub fn is_valid(&self) -> bool {
        HOST_ID.is_match(&self.host_id) && FINGERPRINT.is_match(&self.fingerprint)
    }

    pub fn to_value(&self) -> Value {
        json!({ "hostId": self.host_id, "fingerprint": self.fingerprint })
    }
}

/// `isMobileConnectDevelopmentHost(hostname)`.
pub(crate) fn is_development_host(hostname: &str) -> bool {
    if hostname == "127.0.0.1" || hostname == "localhost" {
        return true;
    }
    let octets: Vec<&str> = hostname.split('.').collect();
    if octets.len() != 4 || octets.iter().any(|octet| octet.is_empty() || octet.len() > 3 || !octet.bytes().all(|b| b.is_ascii_digit())) {
        return false;
    }
    let values: Vec<u32> = octets.iter().filter_map(|octet| octet.parse().ok()).collect();
    if values.iter().any(|value| *value > 255) {
        return false;
    }
    values[0] == 10 || (values[0] == 172 && (16..=31).contains(&values[1])) || (values[0] == 192 && values[1] == 168)
}

fn normalize_api_url(value: &str) -> Option<String> {
    let url = Url::parse(value).ok()?;
    let secure = url.scheme() == "https" || (url.scheme() == "http" && is_development_host(url.host_str().unwrap_or_default()));
    let empty = |part: Option<&str>| part.is_none_or(str::is_empty);
    (secure && url.path() == "/" && empty(url.query()) && empty(url.fragment())).then(|| url.origin().ascii_serialization())
}

/// `createMobileConnectUrl({ apiUrl, ticket, host })`.
pub fn create_url(api_url: &str, ticket: &str, host: Option<&HostBinding>) -> Result<String, AuthError> {
    let api = normalize_api_url(api_url);
    let ticket = js::trim(ticket);
    let (Some(api), true) = (api, LINK_TOKEN.is_match(ticket)) else {
        return Err(AuthError::message("Invalid Mobile Connect payload."));
    };
    let mut url = Url::parse("codebot://mobile-connect").map_err(|_| AuthError::message("Invalid Mobile Connect payload."))?;
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("api", &api).append_pair("ticket", ticket);
        if let Some(host) = host {
            if !host.is_valid() {
                return Err(AuthError::message("Invalid Mobile Connect host."));
            }
            query.append_pair("host", &host.host_id).append_pair("fingerprint", &host.fingerprint);
        }
    }
    Ok(url.to_string())
}

/// `serverClockOffsetMs(dateHeader, requestedAt, receivedAt)`: how far the service's clock is ahead (whole seconds).
pub fn server_clock_offset_ms(date_header: Option<&str>, requested_at: f64, received_at: f64) -> f64 {
    let second_start = date_header.map_or(f64::NAN, js::parse_http_date);
    if !second_start.is_finite() {
        return 0.0;
    }
    if second_start > received_at {
        return second_start - received_at;
    }
    let second_end = second_start + 1_000.0;
    if second_end < requested_at {
        return second_end - requested_at;
    }
    0.0
}

/// A failure of the publish step or of the request after it (`CentralAuthOperationError | RemoteWorkflowError`).
fn is_host_mismatch(error: &AuthError) -> bool {
    error.api().is_some_and(|api| api.code == "mobile_host_mismatch")
}

fn is_published(status: &HostStartStatus) -> bool {
    if status.phase != "online" || !status.api_online {
        return false;
    }
    let Some(url) = status.api_url.as_deref().filter(|url| !url.is_empty()) else { return false };
    Url::parse(url).is_ok_and(|url| url.scheme() == "ws" || url.scheme() == "wss")
}

/// `publishMobileConnectHost(host)`.
async fn publish(host: &dyn AccountHost) -> Result<HostBinding, AuthError> {
    if !host.configured().await {
        host.configure("CodeBot").await?;
    }
    let status = host.start().await?;
    if !is_published(&status) {
        return Err(AuthError::Message(status.message.unwrap_or_else(|| texts::HOST_MOBILE_CONNECT_PUBLISH_FAILED.to_owned())));
    }
    match host.mobile_connect_host().await {
        Some(binding) if Some(&binding.host_id) == status.server_id.as_ref() => Ok(binding),
        _ => Err(AuthError::message(texts::HOST_MOBILE_CONNECT_HOST_CHANGED)),
    }
}

/// `withRegisteredHost(host, request)`: publish, request; on `mobile_host_mismatch` the registration is refreshed and
/// both run once more.
pub async fn with_registered_host<T, F, Fut>(host: &dyn AccountHost, request: F) -> Result<T, AuthError>
where
    F: Fn(HostBinding) -> Fut,
    Fut: Future<Output = Result<T, AuthError>>,
{
    let first = match publish(host).await {
        Ok(binding) => request(binding).await,
        Err(error) => Err(error),
    };
    match first {
        Err(error) if is_host_mismatch(&error) => {
            let again = async {
                host.refresh_registration().await?;
                let binding = publish(host).await?;
                request(binding).await
            };
            match again.await {
                Err(error) if is_host_mismatch(&error) => Err(AuthError::message(texts::HOST_MOBILE_CONNECT_HOST_MISMATCH)),
                other => other,
            }
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binding() -> HostBinding {
        HostBinding { host_id: "host-1".into(), fingerprint: "a".repeat(43) }
    }

    #[test]
    fn urls_are_built_like_the_contract() {
        let ticket = "t".repeat(32);
        assert_eq!(
            create_url("https://Api.Example.com", &ticket, Some(&binding())).unwrap(),
            format!("codebot://mobile-connect?api=https%3A%2F%2Fapi.example.com&ticket={ticket}&host=host-1&fingerprint={}", "a".repeat(43))
        );
        assert_eq!(create_url("http://192.168.1.4:8787", &ticket, None).unwrap(), format!("codebot://mobile-connect?api=http%3A%2F%2F192.168.1.4%3A8787&ticket={ticket}"));
        assert_eq!(create_url("http://a.example", &ticket, None).unwrap_err().text(), "Invalid Mobile Connect payload.");
        assert_eq!(create_url("https://a.example", "short", None).unwrap_err().text(), "Invalid Mobile Connect payload.");
    }

    #[test]
    fn the_clock_offset_uses_the_date_header() {
        assert_eq!(server_clock_offset_ms(None, 0.0, 10.0), 0.0);
        assert_eq!(server_clock_offset_ms(Some("Thu, 01 Jan 1970 00:00:10 GMT"), 1_000.0, 2_000.0), 8_000.0);
        assert_eq!(server_clock_offset_ms(Some("Thu, 01 Jan 1970 00:00:01 GMT"), 5_000.0, 6_000.0), -3_000.0);
        assert_eq!(server_clock_offset_ms(Some("Thu, 01 Jan 1970 00:00:01 GMT"), 1_500.0, 1_800.0), 0.0);
    }

    #[test]
    fn bindings_are_checked() {
        assert!(HostBinding::from_value(&json!({ "hostId": "h", "fingerprint": "a".repeat(43) })).is_some());
        assert!(HostBinding::from_value(&json!({ "hostId": "h h", "fingerprint": "a".repeat(43) })).is_none());
        assert!(HostBinding::from_value(&json!({ "hostId": "h", "fingerprint": "a" })).is_none());
    }
}
