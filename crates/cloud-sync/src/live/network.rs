use std::net::IpAddr;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestKind {
    Inline,
    Network,
    Other,
}

pub fn request_kind(address: &str) -> RequestKind {
    let Ok(url) = url::Url::parse(address) else { return RequestKind::Other };
    match url.scheme() {
        "data" | "blob" => RequestKind::Inline,
        "http" | "https" | "ws" | "wss" => RequestKind::Network,
        _ => RequestKind::Other,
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

fn public_v6(groups: [u16; 8]) -> bool {
    let first = groups[0];
    let high_v4 = |high: u16| public_v4((high >> 8) as u8, (high & 0xff) as u8);
    if groups[..7].iter().all(|group| *group == 0) && groups[7] <= 1 {
        return false;
    }
    if groups[..5].iter().all(|group| *group == 0) && groups[5] == 0xffff {
        return high_v4(groups[6]);
    }
    if groups[..4].iter().all(|group| *group == 0) {
        return false;
    }
    if first == 0x64 && groups[1] == 0xff9b {
        if groups[2] == 1 {
            return false;
        }
        if !groups[2..6].iter().all(|group| *group == 0) {
            return false;
        }
        return high_v4(groups[6]);
    }
    if first == 0x2002 {
        return high_v4(groups[1]);
    }
    if first & 0xfe00 == 0xfc00 || first & 0xffc0 == 0xfe80 {
        return false;
    }
    first & 0xff00 != 0xff00
}

pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            public_v4(a, b)
        }
        IpAddr::V6(v6) => public_v6(v6.segments()),
    }
}

pub fn is_public_address(address: &str) -> bool {
    let bare = address.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')).unwrap_or(address);
    let text = match bare.split_once('%') {
        Some((address, zone))
            if address.contains(':')
                && !zone.is_empty()
                && zone.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"-.:".contains(&byte)) =>
        {
            address
        }
        Some(_) => return false,
        None => bare,
    };
    text.parse::<IpAddr>().is_ok_and(is_public_ip)
}

pub async fn system_lookup(host: String) -> Result<Vec<String>, std::io::Error> {
    Ok(tokio::net::lookup_host((host.as_str(), 0)).await?.map(|socket| socket.ip().to_string()).collect())
}

fn host_name(address: &str) -> Option<String> {
    let host = url::Url::parse(address).ok()?.host_str()?.to_lowercase();
    let host = host.strip_suffix('.').unwrap_or(&host).to_owned();
    (!host.is_empty()).then_some(host)
}

fn is_local_name(host: &str) -> bool {
    host == "localhost" || host.ends_with(".localhost") || host.ends_with(".local")
}

fn is_ip_literal(host: &str) -> bool {
    host.starts_with('[') || host.bytes().all(|byte| byte.is_ascii_digit() || byte == b'.')
}

pub fn names_public_host(address: &str) -> bool {
    host_name(address).is_some_and(|host| !is_local_name(&host) && (!is_ip_literal(&host) || is_public_address(&host)))
}

pub async fn reaches_public_network(address: &str) -> bool {
    reaches_public_network_with(address, system_lookup).await
}

pub async fn reaches_public_network_with<F, Fut>(address: &str, lookup: F) -> bool
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = Result<Vec<String>, std::io::Error>>,
{
    let Some(host) = host_name(address).filter(|host| !is_local_name(host)) else { return false };
    let addresses = if is_ip_literal(&host) { vec![host] } else { lookup(host).await.unwrap_or_default() };
    !addresses.is_empty() && addresses.iter().all(|address| is_public_address(address))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_kinds_follow_the_protocol() {
        assert_eq!(request_kind("data:text/plain,a"), RequestKind::Inline);
        assert_eq!(request_kind("blob:https://a/1"), RequestKind::Inline);
        assert_eq!(request_kind("https://example.com/"), RequestKind::Network);
        assert_eq!(request_kind("wss://example.com/"), RequestKind::Network);
        assert_eq!(request_kind("file:///etc/passwd"), RequestKind::Other);
        assert_eq!(request_kind("not a url"), RequestKind::Other);
    }

    async fn fake(host: String) -> Result<Vec<String>, std::io::Error> {
        let answers: &[&str] = match host.as_str() {
            "public.example" => &["93.184.216.34"],
            "private.example" => &["192.168.1.5"],
            "mixed.example" => &["93.184.216.34", "10.0.0.1"],
            _ => return Err(std::io::Error::other("No answer.")),
        };
        Ok(answers.iter().map(|answer| (*answer).to_owned()).collect())
    }

    #[test]
    fn other_addresses_are_other() {
        for address in ["codebot-app://app/", "codebot-attachment://a/b", "ftp://a.example"] {
            assert_eq!(request_kind(address), RequestKind::Other, "{address}");
        }
        assert_eq!(request_kind("blob:codebot-live://x/1"), RequestKind::Inline);
    }

    #[tokio::test]
    async fn local_and_private_hosts_are_refused() {
        for address in [
            "http://127.0.0.1:8080/",
            "http://2130706433/",
            "http://0x7f.1/",
            "http://localhost/",
            "http://localhost./",
            "http://app.localhost/",
            "http://printer.local/",
            "http://[::1]/",
            "http://[::ffff:127.0.0.1]/",
            "http://[fe80::1]/",
            "http://[fd00::1]/",
            "http://169.254.169.254/latest/meta-data/",
            "http://10.1.2.3/",
            "http://172.16.0.1/",
            "http://192.168.0.1/",
            "http://100.64.0.1/",
            "wss://192.168.0.1/",
            "https://private.example/",
            "https://mixed.example/",
            "https://unknown.example/",
        ] {
            assert!(!reaches_public_network_with(address, fake).await, "{address}");
        }
        for address in ["https://public.example/a", "https://93.184.216.34/", "https://[2606:4700::1111]/"] {
            assert!(reaches_public_network_with(address, fake).await, "{address}");
        }
    }
}
