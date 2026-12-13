//! `replaySignInCallback` (src/main/sign-in-relay-host.ts): the host of a relayed sign-in gets the answer of the page
//! from the member's device and sends it to its own loopback listener (the CLI's sign-in server), as the browser of the
//! host would. The code and the token are registered as secrets first, so no log shows them.
use crate::http::{HttpClient, Request};
use std::time::Duration;

const REPLAY_TIMEOUT: Duration = Duration::from_secs(10);
const SUCCESS_PAGE_TIMEOUT: Duration = Duration::from_secs(3);
const LOOPBACK_HOSTS: [&str; 2] = ["127.0.0.1", "localhost"];

/// `loopbackCallback(pageUrl)`: `(port, path, state)` when the page's `redirect_uri` is an `http` loopback address
/// with a port.
pub fn loopback_callback(page_url: &str) -> Option<(u16, String, Option<String>)> {
    let page = url::Url::parse(page_url).ok()?;
    let redirect = param(&page, "redirect_uri")?;
    let target = url::Url::parse(&redirect).ok()?;
    if target.scheme() != "http" || !target.host_str().is_some_and(|host| LOOPBACK_HOSTS.contains(&host)) {
        return None;
    }
    let port = target.port()?;
    Some((port, target.path().to_owned(), param(&page, "state")))
}

fn param(url: &url::Url, name: &str) -> Option<String> {
    url.query_pairs().find(|(key, _)| key == name).map(|(_, value)| value.into_owned())
}

/// `load(address, timeout)`: `(delivered, next)`, or `None` when the address did not answer in time.
async fn load(address: &url::Url, timeout: Duration) -> Option<(bool, Option<url::Url>)> {
    let request = Request { url: address.to_string(), timeout: Some(timeout), manual_redirect: true, ..Request::default() };
    let response = tokio::time::timeout(timeout, HttpClient::new(None).fetch(request)).await.ok()?.ok()?;
    let status = response.status;
    let location = (300..400)
        .contains(&status)
        .then(|| response.headers.get(reqwest::header::LOCATION).and_then(|value| value.to_str().ok()).map(str::to_owned))
        .flatten();
    let next = location.and_then(|location| address.join(&location).ok());
    Some((status < 400, next))
}

/// `replaySignInCallback(query, pageUrl)`: true when the host's loopback listener took the answer.
pub async fn replay_sign_in_callback(query: &str, page_url: &str) -> bool {
    if loopback_callback(page_url).is_none() {
        return false;
    }
    let pairs: Vec<(String, String)> = url::form_urlencoded::parse(query.trim_start_matches('?').as_bytes()).into_owned().collect();
    if let Some((_, code)) = pairs.iter().find(|(key, _)| key == "code")
        && !code.is_empty()
    {
        crate::secrets::register(code);
    }
    let Some(redirect) = url::Url::parse(page_url).ok().and_then(|page| param(&page, "redirect_uri")) else { return false };
    let Ok(mut address) = url::Url::parse(&redirect) else { return false };
    address.set_fragment(None);
    if pairs.is_empty() {
        address.set_query(None);
    } else {
        address.query_pairs_mut().clear().extend_pairs(pairs.iter());
    }
    let Some((delivered, next)) = load(&address, REPLAY_TIMEOUT).await else { return false };
    if !delivered {
        return false;
    }
    if let Some(next) = next.filter(|next| next.origin() == address.origin()) {
        if let Some(token) = param(&next, "id_token")
            && !token.is_empty()
        {
            crate::secrets::register(&token);
        }
        let _ = load(&next, SUCCESS_PAGE_TIMEOUT).await;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_loopback_callback_of_a_page() {
        let page = "https://auth.example/authorize?redirect_uri=http%3A%2F%2Flocalhost%3A1455%2Fauth%2Fcallback&state=abc";
        assert_eq!(loopback_callback(page), Some((1455, "/auth/callback".to_owned(), Some("abc".to_owned()))));
        assert_eq!(loopback_callback("https://auth.example/authorize?redirect_uri=https%3A%2F%2Fx.example%2Fcb"), None);
        assert_eq!(loopback_callback("https://auth.example/authorize"), None);
    }
}
