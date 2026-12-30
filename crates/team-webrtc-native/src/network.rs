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

fn is_tailscale_address(address: &str) -> bool {
    match address.parse::<IpAddr>() {
        Ok(IpAddr::V4(address)) => address.octets()[0] == 100 && (64..=127).contains(&address.octets()[1]),
        Ok(IpAddr::V6(address)) => address.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
        Err(_) => false,
    }
}

pub fn is_tailscale_path(local: &RTCIceCandidate, remote: &RTCIceCandidate) -> bool {
    let addresses = [local.address.as_str(), remote.address.as_str()];
    addresses.iter().any(|address| is_tailscale_address(address))
        && addresses.iter().all(|address| address.is_empty() || address.ends_with(".local") || is_tailscale_address(address))
}

fn relay_protocol(priority: u32) -> &'static str {
    match priority >> 8 {
        65_535 => "udp",
        64_535 => "tcp",
        63_535 => "tls",
        _ => "unknown",
    }
}

pub fn route(local: Option<&RTCIceCandidate>, remote: Option<&RTCIceCandidate>) -> String {
    let side = |candidate: Option<&RTCIceCandidate>| match candidate {
        Some(candidate) => format!("{}/{}", candidate.typ, candidate.protocol),
        None => "unknown/unknown".to_string(),
    };
    let own = match local {
        Some(candidate) if candidate.typ.to_string() == "relay" => format!("relay/{}", relay_protocol(candidate.priority)),
        _ => side(local),
    };
    format!("{own} -> {}", side(remote))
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

#[cfg(test)]
mod tests {
    use super::*;
    use webrtc::ice_transport::ice_candidate_type::RTCIceCandidateType;

    #[test]
    fn a_route_tells_how_this_side_reaches_its_relay() {
        let relay = |local_preference: u32| RTCIceCandidate {
            typ: RTCIceCandidateType::Relay,
            priority: (local_preference << 8) + 255,
            ..RTCIceCandidate::default()
        };
        for (local_preference, expected) in [(65_535, "udp"), (64_535, "tcp"), (63_535, "tls"), (1, "unknown")] {
            let route = route(Some(&relay(local_preference)), None);
            assert_eq!(route, format!("relay/{expected} -> unknown/unknown"));
        }
    }

    #[test]
    fn a_path_is_tailscale_only_when_no_side_shows_another_network() {
        let at = |address: &str| RTCIceCandidate { address: address.into(), ..RTCIceCandidate::default() };
        for (local, remote, expected) in [
            ("100.64.0.1", "100.127.255.254", true),
            ("", "100.100.1.2", true),
            ("a1b2.local", "100.100.1.2", true),
            ("fd7a:115c:a1e0::1", "fd7a:115c:a1e0:ab12::2", true),
            ("192.168.1.5", "192.168.1.6", false),
            ("100.100.1.2", "203.0.113.9", false),
            ("100.128.0.1", "100.63.0.1", false),
            ("fd00::1", "fd00::2", false),
            ("", "", false),
        ] {
            assert_eq!(is_tailscale_path(&at(local), &at(remote)), expected, "{local} -> {remote}");
        }
    }
}
