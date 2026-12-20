//! Address checks of `src/backend/network-address.ts` and the sign-in address helpers of `@codebot/contracts`
//! (`mcp-accounts.ts`, `ipc-mcp-servers.ts`).
use crate::{BoxFuture, Failure};
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

/// `MCP_SIGN_IN_TIMEOUT_MS`.
pub const MCP_SIGN_IN_TIMEOUT: Duration = Duration::from_millis(5 * 60 * 1000);

/// `AddressLookup`: the addresses of a host name.
pub type AddressLookup = Arc<dyn Fn(String) -> BoxFuture<'static, Result<Vec<String>, Failure>> + Send + Sync>;

/// `systemAddressLookup` (`dns.lookup(host, { all: true, verbatim: true })`).
pub fn system_address_lookup() -> AddressLookup {
    Arc::new(|host: String| {
        Box::pin(async move {
            match tokio::net::lookup_host((host.as_str(), 0)).await {
                Ok(found) => {
                    let mut addresses: Vec<String> = Vec::new();
                    for address in found {
                        let text = address.ip().to_string();
                        if !addresses.contains(&text) {
                            addresses.push(text);
                        }
                    }
                    Ok(addresses)
                }
                Err(_) => Err(Failure::system("ENOTFOUND", format!("getaddrinfo ENOTFOUND {host}"))),
            }
        })
    })
}

/// `isIP(text) !== 0` of Node (an IPv6 zone of letters, digits, `-`, `.` and `:` allowed).
pub fn is_ip(text: &str) -> bool {
    parse_ip(text).is_some()
}

fn parse_ip(text: &str) -> Option<IpAddr> {
    match text.split_once('%') {
        Some((address, zone))
            if address.contains(':')
                && !zone.is_empty()
                && zone.bytes().all(|b| b.is_ascii_alphanumeric() || b"-.:".contains(&b)) =>
        {
            address.parse::<std::net::Ipv6Addr>().ok().map(IpAddr::V6)
        }
        Some(_) => None,
        None => text.parse::<IpAddr>().ok(),
    }
}

/// `isPublicAddress(address)`: false for this computer, private and shared networks, link-local, multicast, reserved
/// and unique-local addresses, the IPv6 forms that carry such an IPv4 address, and anything that is not an address.
pub fn is_public_address(address: &str) -> bool {
    let bare = address.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')).unwrap_or(address);
    match parse_ip(bare) {
        Some(IpAddr::V4(v4)) => {
            let [a, b, ..] = v4.octets();
            public_v4(a, b)
        }
        Some(IpAddr::V6(v6)) => public_v6(v6.segments()),
        None => false,
    }
}

fn public_v4(a: u8, b: u8) -> bool {
    if a == 0 || a == 10 || a == 127 {
        return false;
    }
    if a == 100 && (64..=127).contains(&b) {
        return false;
    }
    if a == 169 && b == 254 {
        return false;
    }
    if a == 172 && (16..=31).contains(&b) {
        return false;
    }
    if a == 192 && b == 168 {
        return false;
    }
    a < 224
}

fn public_v4_of(group: u16) -> bool {
    let [a, b] = group.to_be_bytes();
    public_v4(a, b)
}

fn public_v6(groups: [u16; 8]) -> bool {
    let zero = |range: std::ops::Range<usize>| groups[range].iter().all(|group| *group == 0);
    let first = groups[0];
    if zero(0..7) && groups[7] <= 1 {
        return false;
    }
    if zero(0..5) && groups[5] == 0xffff {
        return public_v4_of(groups[6]);
    }
    if zero(0..4) {
        return false;
    }
    if first == 0x64 && groups[1] == 0xff9b {
        if groups[2] == 1 || !zero(2..6) {
            return false;
        }
        return public_v4_of(groups[6]);
    }
    if first == 0x2002 {
        return public_v4_of(groups[1]);
    }
    if first & 0xfe00 == 0xfc00 || first & 0xffc0 == 0xfe80 {
        return false;
    }
    first & 0xff00 != 0xff00
}

/// `url.hostname` of the WHATWG URL (IPv6 in brackets).
pub fn hostname(url: &url::Url) -> String {
    match url.host() {
        Some(url::Host::Ipv6(address)) => format!("[{address}]"),
        Some(host) => host.to_string(),
        None => String::new(),
    }
}

/// `hostAddresses(url, resolve)`: the address itself, or the looked-up addresses of the host name.
pub async fn host_addresses(url: &url::Url, resolve: &AddressLookup) -> Result<Vec<String>, Failure> {
    let host = hostname(url);
    let host = host.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')).map_or(host.clone(), str::to_owned);
    if is_ip(&host) {
        return Ok(vec![host]);
    }
    resolve(host).await
}

pub fn is_local_name(host: &str) -> bool {
    let name = host.trim_end_matches('.').to_ascii_lowercase();
    if name.is_empty() || is_ip(&name) {
        return false;
    }
    const LOCAL_ENDS: [&str; 7] = ["localhost", "local", "internal", "lan", "home", "home.arpa", "localdomain"];
    !name.contains('.') || LOCAL_ENDS.iter().any(|end| name == *end || name.ends_with(&format!(".{end}")))
}

pub fn names_public_host(address: &str) -> bool {
    let Ok(url) = url::Url::parse(address) else { return false };
    let host = hostname(&url);
    let bare = host.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')).unwrap_or(&host);
    if bare.is_empty() || is_local_name(bare) {
        return false;
    }
    !is_ip(bare) || is_public_address(bare)
}

pub async fn reaches_only_public_addresses(address: &str, resolve: &AddressLookup) -> bool {
    if !names_public_host(address) {
        return false;
    }
    let Ok(url) = url::Url::parse(address) else { return false };
    match host_addresses(&url, resolve).await {
        Ok(found) => found.iter().all(|found| is_public_address(found)),
        Err(_) => true,
    }
}

/// `isLoopback(hostname)` of `mcp-oauth-provider.ts`.
pub fn is_loopback(hostname: &str) -> bool {
    matches!(hostname, "localhost" | "127.0.0.1" | "[::1]")
}

/// `url.origin` of the WHATWG URL (`null` for an opaque origin).
pub fn origin(url: &url::Url) -> String {
    url.origin().ascii_serialization()
}

/// `mcpAccountFragment(url)`: the `#account-<id>` part of a server address.
pub fn mcp_account_fragment(url: &str) -> Option<String> {
    let index = url.find('#')?;
    let fragment = codebot_runtime::js_text::js_trim(&url[index..]);
    let id = fragment.strip_prefix("#account-")?;
    let valid = !id.is_empty() && crate::js::utf16_len(id) <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    valid.then(|| fragment.to_owned())
}

/// `withoutMcpAccountFragment(url)`.
pub fn without_mcp_account_fragment(url: &str) -> String {
    match mcp_account_fragment(url) {
        Some(_) => url[..url.find('#').unwrap_or(url.len())].to_owned(),
        None => url.to_owned(),
    }
}

/// `searchParams.get(name)` of a URL.
pub fn query_param(url: &url::Url, name: &str) -> Option<String> {
    url.query_pairs().find(|(key, _)| key == name).map(|(_, value)| value.into_owned())
}

/// `searchParams.has(name)`.
pub fn has_query_param(url: &url::Url, name: &str) -> bool {
    url.query_pairs().any(|(key, _)| key == name)
}

/// `relayCallbackQuery(address, state)`: the query of a pasted callback address (`code` or `error`, and the same
/// `state` as the page when one is given).
pub fn relay_callback_query(address: &str, state: Option<&str>) -> Option<String> {
    let url = url::Url::parse(codebot_runtime::js_text::js_trim(address)).ok()?;
    if !has_query_param(&url, "code") && !has_query_param(&url, "error") {
        return None;
    }
    if let Some(state) = state
        && query_param(&url, "state").as_deref() != Some(state)
    {
        return None;
    }
    Some(url.query().unwrap_or_default().to_owned())
}

/// `loopbackCallback(pageUrl)`: where a sign-in page sends its answer on this computer (`port`, `path`, `state`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopbackCallback {
    pub port: u16,
    pub path: String,
    pub state: Option<String>,
}

pub fn loopback_callback(page_url: &str) -> Option<LoopbackCallback> {
    let page = url::Url::parse(page_url).ok()?;
    let redirect = query_param(&page, "redirect_uri").filter(|redirect| !redirect.is_empty())?;
    let target = url::Url::parse(&redirect).ok()?;
    if target.scheme() != "http" || !matches!(target.host_str(), Some("127.0.0.1" | "localhost")) {
        return None;
    }
    let port = target.port()?;
    Some(LoopbackCallback { port, path: target.path().to_owned(), state: query_param(&page, "state") })
}

/// `hostOnlySignInPage(address)`.
pub fn host_only_sign_in_page(address: &str) -> bool {
    url::Url::parse(address)
        .is_ok_and(|page| page.scheme() == "http" && matches!(hostname(&page).as_str(), "127.0.0.1" | "localhost" | "[::1]"))
}

/// `relayableSignInLink(address)`.
pub fn relayable_sign_in_link(address: &str) -> Option<String> {
    let page = url::Url::parse(address).ok()?;
    if page.scheme() != "https" || query_param(&page, "state").is_none_or(|state| state.is_empty()) {
        return None;
    }
    loopback_callback(page.as_str()).map(|_| page.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_that_a_member_may_not_use() {
        for (address, public) in [
            ("https://mcp.example.com/mcp", true),
            ("https://8.8.8.8/mcp", true),
            ("http://localhost:3000/mcp", false),
            ("http://LOCALHOST./mcp", false),
            ("http://api.localhost/mcp", false),
            ("http://127.0.0.1:3000/mcp", false),
            ("http://2130706433/mcp", false),
            ("http://0x7f.1/mcp", false),
            ("http://[::1]/mcp", false),
            ("http://[::ffff:10.0.0.1]/mcp", false),
            ("http://192.168.1.10/mcp", false),
            ("http://169.254.169.254/", false),
            ("http://100.100.1.1/", false),
            ("http://printer.local/", false),
            ("http://nas/", false),
            ("http://router.lan/", false),
            ("not an address", false),
        ] {
            assert_eq!(names_public_host(address), public, "{address}");
        }
    }

    #[tokio::test]
    async fn a_name_that_points_to_a_private_address_is_not_public() {
        let lookup = |found: &'static [&'static str]| -> AddressLookup {
            Arc::new(move |_| Box::pin(async move { Ok(found.iter().map(|one| one.to_string()).collect()) }))
        };
        let address = "https://mcp.example.com/mcp";
        assert!(reaches_only_public_addresses(address, &lookup(&["93.184.216.34"])).await);
        assert!(!reaches_only_public_addresses(address, &lookup(&["93.184.216.34", "192.168.1.4"])).await);
        assert!(!reaches_only_public_addresses(address, &lookup(&["127.0.0.1"])).await);
        assert!(!reaches_only_public_addresses(address, &lookup(&["::1"])).await);
    }

    #[test]
    fn addresses() {
        for (address, public) in [
            ("8.8.8.8", true),
            ("10.1.2.3", false),
            ("[::1]", false),
            ("::ffff:192.168.1.1", false),
            ("::ffff:8.8.8.8", true),
            ("fe80::1%lo0", false),
            ("2606:4700::1", true),
            ("example.com", false),
            ("01.2.3.4", false),
        ] {
            assert_eq!(is_public_address(address), public, "{address}");
        }
    }

    #[test]
    fn sign_in_addresses() {
        assert_eq!(mcp_account_fragment("https://h/mcp#account-a1 ").as_deref(), Some("#account-a1"));
        assert_eq!(mcp_account_fragment("https://h/mcp#other"), None);
        assert_eq!(without_mcp_account_fragment("https://h/mcp#account-a1"), "https://h/mcp");
        assert_eq!(relay_callback_query(" http://localhost:1/cb?code=c&state=s ", Some("s")).as_deref(), Some("code=c&state=s"));
        assert_eq!(relay_callback_query("http://localhost:1/cb?state=s", None), None);
        let page = "https://as/authorize?state=s&redirect_uri=http%3A%2F%2F127.0.0.1%3A4567%2Fcallback";
        assert_eq!(
            loopback_callback(page),
            Some(LoopbackCallback { port: 4567, path: "/callback".into(), state: Some("s".into()) })
        );
        assert_eq!(relayable_sign_in_link(page).as_deref(), Some(page));
        assert!(host_only_sign_in_page("http://[::1]:3/x"));
    }
}
