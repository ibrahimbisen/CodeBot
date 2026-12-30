//! `ice-diagnostics.ts`: the ICE details that a WebRTC connection may log or report, with host names and addresses
//! hidden.

use std::sync::LazyLock;

use regex::Regex;

use crate::js::js_trim;

/// `ICE_SERVER_URL` (`iu`). `\d` is ASCII in JavaScript.
static ICE_SERVER_URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(stun|turns?):([a-z0-9.-]{1,253})((?::[0-9]{1,5})?(?:\?transport=(?:udp|tcp))?)$")
        .expect("ICE server URL pattern")
});

/// `ADDRESS` (`giu`). `\b` and `\d` are ASCII in JavaScript.
static ADDRESS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?-u:\b)[0-9]{1,3}(?:\.[0-9]{1,3}){3}(?-u:\b)|\[?(?-u:\b)[0-9a-f]{0,4}(?::[0-9a-f]{0,4}){2,7}(?-u:\b)\]?",
    )
    .expect("address pattern")
});

/// `ICE_ROUTE` (`u`).
static ICE_ROUTE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z]{1,8}/[a-z]{1,8} -> [a-z]{1,8}/[a-z]{1,8}$").expect("ICE route pattern"));

fn is_service_host(name: &str) -> bool {
    name == "codebot.example" || name.ends_with(".codebot.example")
}

/// `text.slice(0, count)` in UTF-16 code units. A surrogate pair cut in half is dropped (JavaScript keeps half).
fn slice_utf16(text: &str, count: usize) -> &str {
    let mut units = 0;
    for (index, character) in text.char_indices() {
        units += character.len_utf16();
        if units > count {
            return &text[..index];
        }
    }
    text
}

const OTHER_ADAPTER_ERROR: &str = "Address not associated with the desired network interface";

pub fn is_other_adapter_error(error_text: &str) -> bool {
    error_text.starts_with(OTHER_ADAPTER_ERROR)
}

/// `iceServerErrorDetail(url, errorCode, errorText)`: `<scheme>:<service host or [host]><port and transport>
/// <code> <text>`, the text with addresses replaced, trimmed and cut to 120 characters.
pub fn ice_server_error_detail(url: &str, error_code: f64, error_text: &str) -> String {
    let server = match ICE_SERVER_URL.captures(url) {
        Some(parts) => {
            let name = parts[2].to_lowercase();
            let host = if is_service_host(&name) { name.as_str() } else { "[host]" };
            format!("{}:{host}{}", &parts[1], &parts[3])
        }
        None => "unknown server".to_string(),
    };
    let replaced = ADDRESS.replace_all(error_text, "[address]");
    let text = slice_utf16(js_trim(&replaced), 120);
    let code = crate::js::format_number(error_code);
    if text.is_empty() { format!("{server} {code}") } else { format!("{server} {code} {text}") }
}

/// The fields of an `RTCIceCandidateStats` that the route uses.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IceCandidateStats {
    pub candidate_type: Option<String>,
    pub protocol: Option<String>,
    pub relay_protocol: Option<String>,
}

fn candidate_protocol(candidate: Option<&IceCandidateStats>) -> &str {
    let relayed = candidate
        .filter(|candidate| candidate.candidate_type.as_deref() == Some("relay"))
        .and_then(|candidate| candidate.relay_protocol.as_deref());
    relayed.or_else(|| candidate.and_then(|candidate| candidate.protocol.as_deref())).unwrap_or("unknown")
}

fn candidate_route(candidate: Option<&IceCandidateStats>) -> String {
    let kind = candidate.and_then(|candidate| candidate.candidate_type.as_deref()).unwrap_or("unknown");
    format!("{kind}/{}", candidate_protocol(candidate))
}

/// `iceCandidateRoute(local, remote)`: `<type>/<protocol> -> <type>/<protocol>`.
pub fn ice_candidate_route(local: Option<&IceCandidateStats>, remote: Option<&IceCandidateStats>) -> String {
    format!("{} -> {}", candidate_route(local), candidate_route(remote))
}

/// `knownIceCandidateRoute(route)`: the route when it has the expected form, else `unknown`.
pub fn known_ice_candidate_route(route: Option<&str>) -> &str {
    match route {
        Some(route) if !route.is_empty() && ICE_ROUTE.is_match(route) => route,
        _ => "unknown",
    }
}
