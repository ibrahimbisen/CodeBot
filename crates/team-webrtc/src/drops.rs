use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_millis() as u64)
}

fn cause(code: &str) -> &'static str {
    match code {
        "no-path" => "the network path did not come back in 15 s",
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
        let (side, key) = self.side_and_key(peer_id);
        let number = self.computers.len() + 1;
        let computer = self.computers.entry(key).or_insert(Computer { number, ..Computer::default() });
        if computer.up_since.is_some() {
            return None;
        }
        computer.up_since = Some(now);
        let away = computer.down_since.take()?;
        Some(format!("{side} connection {} is up again after {}.", computer.number, seconds(now.saturating_sub(away))))
    }

    pub(crate) fn dropped(&mut self, peer_id: &str, code: &str, stalled_ms: Option<f64>, now: u64) -> Option<String> {
        let (side, key) = self.side_and_key(peer_id);
        self.sessions.remove(peer_id);
        let computer = self.computers.get_mut(&key)?;
        let up = computer.up_since.take()?;
        computer.down_since = Some(now);
        Some(format!(
            "{side} connection {} dropped: {}. It was up for {}.{}",
            computer.number,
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
            "client connection 1 dropped: the network path did not come back in 15 s. It was up for 60.5 s. Just before, \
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
            "host connection 2 dropped: the other computer ended it. It was up for 5.0 s."
        );
        drops.incoming("peer-2", "session");
        assert_eq!(drops.connected("peer-2", 8_000).unwrap(), "host connection 2 is up again after 3.0 s.");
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
                "host connection 2 dropped: the connection page stopped. It was up for 1.0 s.",
            ]
        );
        assert!(drops.all_dropped("page-lost", 2_000).is_empty());
    }
}
