use std::net::{IpAddr, Ipv4Addr};

use webrtc::ice_transport::ice_candidate::RTCIceCandidate;

const HOME_ROUND_TRIP_SECONDS: f64 = 0.05;

pub fn is_private_address(address: &str) -> bool {
    let name = address.to_ascii_lowercase();
    if name.ends_with(".local") {
        return true;
    }
    match name.parse::<IpAddr>() {
        Ok(IpAddr::V6(address)) => address.segments()[0] & 0xfe00 == 0xfc00,
        Ok(IpAddr::V4(address)) => is_lan(address) || (address.octets()[0] == 100 && (64..=127).contains(&address.octets()[1])),
        Err(_) => false,
    }
}

fn is_lan(address: Ipv4Addr) -> bool {
    address.is_private()
}

pub fn is_usable_local_address(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => !address.is_link_local(),
        IpAddr::V6(address) => address.segments()[0] & 0xffc0 != 0xfe80,
    }
}

pub fn is_private_candidate(candidate: &str) -> bool {
    let fields: Vec<&str> = candidate.trim().trim_start_matches("a=").split_whitespace().collect();
    fields.get(6) == Some(&"typ")
        && fields.get(7) == Some(&"host")
        && fields.get(4).is_some_and(|address| is_private_address(address))
}

pub fn private_sdp(sdp: &str) -> String {
    sdp.split("\r\n")
        .filter(|line| !line.starts_with("a=candidate:") || is_private_candidate(line))
        .collect::<Vec<_>>()
        .join("\r\n")
}

fn is_home_candidate(candidate: &RTCIceCandidate) -> bool {
    let kind = candidate.typ.to_string();
    if kind != "host" && kind != "prflx" {
        return false;
    }
    let address = candidate.address.as_str();
    address.is_empty() || address.ends_with(".local") || address.parse::<Ipv4Addr>().is_ok_and(is_lan)
}

pub fn is_home_path(local: &RTCIceCandidate, remote: &RTCIceCandidate, round_trip_seconds: Option<f64>) -> bool {
    round_trip_seconds.is_some_and(|seconds| seconds <= HOME_ROUND_TRIP_SECONDS)
        && is_home_candidate(local)
        && is_home_candidate(remote)
}

pub fn route(local: Option<&RTCIceCandidate>, remote: Option<&RTCIceCandidate>) -> String {
    let side = |candidate: Option<&RTCIceCandidate>| match candidate {
        Some(candidate) => format!("{}/{}", candidate.typ, candidate.protocol),
        None => "unknown/unknown".to_string(),
    };
    format!("{} -> {}", side(local), side(remote))
}

fn sdp_value<'a>(sdp: &'a str, attribute: &str) -> Option<&'a str> {
    sdp.lines().find_map(|line| line.trim_end().strip_prefix(attribute))
}

pub fn fingerprint(sdp: &str) -> Option<String> {
    sdp_value(sdp, "a=fingerprint:sha-256 ").map(|value| value.trim().to_ascii_uppercase())
}

pub fn ice_ufrag(sdp: &str) -> Option<&str> {
    sdp_value(sdp, "a=ice-ufrag:")
}

pub fn max_message_size(sdp: &str) -> usize {
    sdp_value(sdp, "a=max-message-size:")
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(64 * 1024)
}
