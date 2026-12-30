use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_millis() as u64)
}

fn cause(code: &str) -> &'static str {
    match code {
        "no-path" => "the network path did not come back",
        "ice-restarts" => "the network path failed too many times",
        "signal-replaced" => "another connection took its place",
        "signal-refused" => "the connection service ended it",
        "signal-protocol" => "the connection service sent a message that is not valid",
        "other-side" => "the other computer ended it",
        "channel-closed" => "the other computer closed its channel",
        "bad-data" => "the other computer sent data that is not valid",
        "identity-changed" => "the other computer answered with another key",
        "private-network" => "the private network setting changed",
        "new-session" => "the other computer connected again",
        "frame-timeout" => "a message of the connection service took too long",
        "connection-closed" => "the web view closed it",
        "this-side" => "this computer ended it",
        "page-lost" => "the connection page stopped",
        _ => "the reason is not known",
    }
}

fn seconds(ms: u64) -> String {
    format!("{}.{} s", ms / 1000, ms % 1000 / 100)
}

pub(crate) fn stalled(ms: Option<f64>) -> String {
    ms.map_or_else(String::new, |ms| {
        format!(" Just before, this computer slept or was too busy for {}.", seconds(ms as u64))
    })
}

pub(crate) fn interrupted(ms: Option<f64>) -> String {
    ms.map_or_else(String::new, |ms| format!(" The path was away for {}.", seconds(ms as u64)))
}

#[derive(Default)]
struct Computer {
    number: usize,
    up_since: Option<u64>,
    down_since: Option<u64>,
    lost_since: Option<u64>,
    was_up: bool,
    has_input_lane: bool,
    last_path: Option<String>,
}

fn path_text(relay: bool, route: &str) -> String {
    if !relay {
        return "p2p".to_string();
    }
    let (local, remote) = route.split_once(" -> ").unwrap_or_default();
    match local.strip_prefix("relay/") {
        Some("udp") => "relay over UDP".to_string(),
        Some("tcp") => "relay over TCP".to_string(),
        Some("tls") => "relay over TLS".to_string(),
        Some(_) => "relay".to_string(),
        None if remote.starts_with("relay/") => "relay of the other side".to_string(),
        None => "relay".to_string(),
    }
}

fn name(side: &str, computer: &Computer) -> String {
    let device = match (side, computer.has_input_lane, computer.was_up) {
        ("host", true, _) => " (computer)",
        ("host", false, true) => " (phone or web app)",
        _ => "",
    };
    format!("{side} connection {}{device}", computer.number)
}

#[derive(Default)]
pub(crate) struct Drops {
    computers: HashMap<String, Computer>,
    sessions: HashMap<String, String>,
}

impl Drops {
    pub(crate) fn incoming(&mut self, peer_id: &str, session_id: &str) {
        self.sessions.insert(peer_id.to_string(), session_id.to_string());
    }

    pub(crate) fn connected(&mut self, peer_id: &str, now: u64) -> Option<String> {
        let (side, computer) = self.computer(peer_id);
        computer.lost_since = None;
        if computer.up_since.is_some() {
            return None;
        }
        computer.up_since = Some(now);
        computer.was_up = true;
        let away = computer.down_since.take()?;
        Some(format!("{} is up again after {}.", name(side, computer), seconds(now.saturating_sub(away))))
    }

    pub(crate) fn path(&mut self, peer_id: &str, relay: bool, route: &str) -> String {
        let (side, computer) = self.computer(peer_id);
        let path = path_text(relay, route);
        let line = format!("{} uses {path}", name(side, computer));
        computer.last_path = Some(path);
        line
    }

    pub(crate) fn has_input_lane(&mut self, peer_id: &str) {
        if let Some(computer) = self.known(peer_id) {
            computer.has_input_lane = true;
        }
    }

    pub(crate) fn path_lost(&mut self, peer_id: &str, now: u64) {
        if let Some(computer) = self.known(peer_id) {
            computer.lost_since.get_or_insert(now);
        }
    }

    pub(crate) fn path_restored(&mut self, peer_id: &str) {
        if let Some(computer) = self.known(peer_id) {
            computer.lost_since = None;
        }
    }

    pub(crate) fn dropped(&mut self, peer_id: &str, code: &str, stalled_ms: Option<f64>, now: u64) -> Option<String> {
        let (side, key) = self.side_and_key(peer_id);
        self.sessions.remove(peer_id);
        let computer = self.computers.get_mut(&key)?;
        let up = computer.up_since.take()?;
        computer.down_since = Some(now);
        let lost = computer.lost_since.take().map_or_else(String::new, |since| {
            format!(" The path counted as lost for {}.", seconds(now.saturating_sub(since)))
        });
        let path = computer.last_path.as_ref().map_or_else(String::new, |path| format!(" The last path was {path}."));
        Some(format!(
            "{} dropped: {}. It was up for {}.{lost}{path}{}",
            name(side, computer),
            cause(code),
            seconds(now.saturating_sub(up)),
            stalled(stalled_ms)
        ))
    }

    pub(crate) fn all_dropped(&mut self, code: &str, now: u64) -> Vec<String> {
        let mut peers: Vec<String> = self.sessions.keys().cloned().collect();
        let on_host: Vec<&String> = self.sessions.values().collect();
        peers.extend(self.computers.keys().filter(|key| !on_host.contains(key)).cloned());
        peers.iter().filter_map(|peer| self.dropped(peer, code, None, now)).collect()
    }

    fn computer(&mut self, peer_id: &str) -> (&'static str, &mut Computer) {
        let (side, key) = self.side_and_key(peer_id);
        let number = self.computers.len() + 1;
        (side, self.computers.entry(key).or_insert_with(|| Computer { number, ..Computer::default() }))
    }

    fn known(&mut self, peer_id: &str) -> Option<&mut Computer> {
        let (_, key) = self.side_and_key(peer_id);
        self.computers.get_mut(&key)
    }

    fn side_and_key(&self, peer_id: &str) -> (&'static str, String) {
        match self.sessions.get(peer_id) {
            Some(session) => ("host", session.clone()),
            None => ("client", peer_id.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_drop_says_why_and_how_long() {
        let mut drops = Drops::default();
        assert_eq!(drops.connected("server-secret", 1_000), None, "the first connection is no news");
        assert_eq!(drops.connected("server-secret", 2_000), None, "one of its other channels");
        assert_eq!(
            drops.dropped("server-secret", "no-path", Some(16_700.0), 61_500).unwrap(),
            "client connection 1 dropped: the network path did not come back. It was up for 60.5 s. Just before, \
             this computer slept or was too busy for 16.7 s."
        );
        assert_eq!(drops.dropped("server-secret", "this-side", None, 62_000), None, "it is down already");
        assert_eq!(drops.connected("server-secret", 73_600).unwrap(), "client connection 1 is up again after 12.1 s.");
    }

    #[test]
    fn a_client_that_comes_back_to_the_host_keeps_its_number() {
        let mut drops = Drops::default();
        drops.connected("a-server", 0);
        drops.incoming("peer-1", "session");
        drops.connected("peer-1", 0);
        assert_eq!(
            drops.dropped("peer-1", "other-side", None, 5_000).unwrap(),
            "host connection 2 (phone or web app) dropped: the other computer ended it. It was up for 5.0 s."
        );
        drops.incoming("peer-2", "session");
        assert_eq!(
            drops.connected("peer-2", 8_000).unwrap(),
            "host connection 2 (phone or web app) is up again after 3.0 s."
        );
    }

    #[test]
    fn a_path_line_and_its_drop_line_have_the_same_number_and_relay() {
        let mut drops = Drops::default();
        drops.incoming("peer-1", "session-secret");
        assert_eq!(drops.path("peer-1", true, "relay/udp -> relay/udp"), "host connection 1 uses relay over UDP");
        drops.connected("peer-1", 1_000);
        drops.has_input_lane("peer-1");
        assert_eq!(drops.path("peer-1", true, "relay/tls -> prflx/udp"), "host connection 1 (computer) uses relay over TLS");
        drops.path_lost("peer-1", 31_200);
        drops.path_lost("peer-1", 40_000);
        assert_eq!(
            drops.dropped("peer-1", "no-path", None, 91_200).unwrap(),
            "host connection 1 (computer) dropped: the network path did not come back. It was up for 90.2 s. The path \
             counted as lost for 60.0 s. The last path was relay over TLS."
        );
    }

    #[test]
    fn a_path_that_came_back_does_not_count_as_lost_at_a_later_drop() {
        let mut drops = Drops::default();
        drops.connected("a-server", 0);
        drops.path_lost("a-server", 1_000);
        drops.path_restored("a-server");
        assert_eq!(
            drops.dropped("a-server", "this-side", None, 9_000).unwrap(),
            "client connection 1 dropped: this computer ended it. It was up for 9.0 s."
        );
    }

    #[test]
    fn a_path_text_has_only_known_words() {
        assert_eq!(path_text(false, "host/udp -> host/udp"), "p2p");
        assert_eq!(path_text(true, "relay/tcp -> srflx/udp"), "relay over TCP");
        assert_eq!(path_text(true, "srflx/udp -> relay/udp"), "relay of the other side");
        assert_eq!(path_text(true, "relay/secret -> host/udp"), "relay");
        assert_eq!(path_text(true, "unknown"), "relay");
    }

    #[test]
    fn an_unknown_code_does_not_get_into_the_log() {
        let mut drops = Drops::default();
        drops.connected("peer", 0);
        let line = drops.dropped("peer", "10.0.0.7 hello", None, 0).unwrap();
        assert_eq!(line, "client connection 1 dropped: the reason is not known. It was up for 0.0 s.");
    }

    #[test]
    fn a_lost_page_drops_every_connection_once() {
        let mut drops = Drops::default();
        drops.connected("a-server", 0);
        drops.incoming("peer-1", "session");
        drops.connected("peer-1", 0);
        let mut lines = drops.all_dropped("page-lost", 1_000);
        lines.sort();
        assert_eq!(
            lines,
            [
                "client connection 1 dropped: the connection page stopped. It was up for 1.0 s.",
                "host connection 2 (phone or web app) dropped: the connection page stopped. It was up for 1.0 s.",
            ]
        );
        assert!(drops.all_dropped("page-lost", 2_000).is_empty());
    }
}
