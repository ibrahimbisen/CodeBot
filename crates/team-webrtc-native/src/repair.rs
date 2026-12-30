use std::time::{Duration, Instant};

const DELAYS_MS: [u64; 5] = [1_500, 5_000, 8_000, 12_000, 15_000];
const SPREAD: f64 = 0.1;
const LIMIT: Duration = Duration::from_secs(60);
const FIRST_PATH_LIMIT: Duration = Duration::from_secs(15);
pub const OFFER_GAP: Duration = Duration::from_millis(4_500);
const ANSWERED_LIMIT: u32 = 2;
const ANSWERED_WAIT: Duration = Duration::from_secs(6);
const STABLE_PATH: Duration = Duration::from_secs(60);
const MAXIMUM_RESTARTS: u32 = 20;
const MAXIMUM_RESTARTS_IN_ALL: u32 = 30;
pub const LOST_CLIENT_LIMIT: Duration = Duration::from_secs(60);
const HELD_CLIENT_LIMIT: Duration = Duration::from_secs(10 * 60);
const MAXIMUM_HELD_CLIENTS: usize = 8;

#[derive(Debug, PartialEq, Eq)]
pub enum Next {
    Try,
    Wait(Duration),
    GiveUp,
}

pub struct Repair {
    started_at: Instant,
    limit: Duration,
    step: usize,
    answers: u32,
    answered_at: Option<Instant>,
}

impl Repair {
    pub fn new(now: Instant, was_connected: bool) -> Self {
        let limit = if was_connected { LIMIT } else { FIRST_PATH_LIMIT };
        Self { started_at: now, limit, step: 0, answers: 0, answered_at: None }
    }

    pub fn start_again(&mut self, now: Instant) {
        self.started_at = now;
        self.step = 1;
        self.answers = 0;
    }

    pub fn answered(&mut self, now: Instant) {
        self.answers += 1;
        self.answered_at = Some(now);
    }

    pub fn is_first_try(&self) -> bool {
        self.step == 1
    }

    pub fn delay(&self, now: Instant, random: f64) -> Duration {
        let left = (self.started_at + self.limit).saturating_duration_since(now);
        match DELAYS_MS.get(self.step) {
            Some(delay) => Duration::from_millis(*delay).mul_f64(1.0 - SPREAD + random * 2.0 * SPREAD).min(left),
            None => left,
        }
    }

    pub fn next(&mut self, now: Instant, offered_at: Option<Instant>) -> Next {
        let unhelpful = self.answers >= ANSWERED_LIMIT
            && self.answered_at.is_some_and(|at| now.saturating_duration_since(at) >= ANSWERED_WAIT);
        if unhelpful || now.saturating_duration_since(self.started_at) >= self.limit {
            return Next::GiveUp;
        }
        let offer_age = offered_at.map_or(OFFER_GAP, |at| now.saturating_duration_since(at));
        if offer_age < OFFER_GAP {
            return Next::Wait(OFFER_GAP - offer_age);
        }
        self.step += 1;
        Next::Try
    }
}

#[derive(Default)]
pub struct Restarts {
    since_stable: u32,
    in_all: u32,
    last_at: Option<Instant>,
}

impl Restarts {
    pub fn last_at(&self) -> Option<Instant> {
        self.last_at
    }

    pub fn settle(&mut self, now: Instant, connected_at: Option<Instant>) {
        let Some(connected_at) = connected_at else { return };
        let since = self.last_at.map_or(connected_at, |last_at| last_at.max(connected_at));
        if now.saturating_duration_since(since) >= STABLE_PATH {
            self.since_stable = 0;
        }
    }

    pub fn count(&mut self, now: Instant, connected_at: Option<Instant>) -> bool {
        self.settle(now, connected_at);
        self.last_at = Some(now);
        self.since_stable += 1;
        self.in_all += 1;
        self.since_stable <= MAXIMUM_RESTARTS && (connected_at.is_some() || self.in_all <= MAXIMUM_RESTARTS_IN_ALL)
    }
}

pub fn time_to_hold(lost_for: Duration) -> Option<Duration> {
    HELD_CLIENT_LIMIT.checked_sub(lost_for).filter(|left| !left.is_zero())
}

pub fn client_to_end(lost: Vec<(String, Duration)>) -> Option<String> {
    let held: Vec<(String, Duration)> = lost.into_iter().filter(|(_, lost_for)| *lost_for >= LOST_CLIENT_LIMIT).collect();
    if held.len() <= MAXIMUM_HELD_CLIENTS {
        return None;
    }
    held.into_iter().max_by_key(|(_, lost_for)| *lost_for).map(|(client, _)| client)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tries_of(break_seconds: u64, answers: bool) -> (Vec<u64>, Option<u64>) {
        let start = Instant::now();
        let mut repair = Repair::new(start, true);
        let mut offered_at = None;
        let mut tries = Vec::new();
        let mut now = start + repair.delay(start, 0.5);
        while now < start + Duration::from_secs(break_seconds) {
            match repair.next(now, offered_at) {
                Next::GiveUp => return (tries, Some((now - start).as_millis() as u64)),
                Next::Wait(delay) => now += delay,
                Next::Try => {
                    tries.push((now - start).as_millis() as u64);
                    offered_at = Some(now);
                    if answers {
                        repair.answered(now);
                    }
                    now += repair.delay(now, 0.5);
                }
            }
        }
        (tries, None)
    }

    #[test]
    fn a_break_of_5_10_20_or_40_seconds_does_not_end_the_connection() {
        for (seconds, expected) in [
            (5, vec![1_500]),
            (10, vec![1_500, 6_500]),
            (20, vec![1_500, 6_500, 14_500]),
            (40, vec![1_500, 6_500, 14_500, 26_500]),
        ] {
            assert_eq!(tries_of(seconds, false), (expected, None), "{seconds} s");
        }
    }

    #[test]
    fn a_host_that_is_off_ends_the_repair_after_60_seconds_and_5_offers() {
        assert_eq!(tries_of(120, false), (vec![1_500, 6_500, 14_500, 26_500, 41_500], Some(60_000)));
    }

    #[test]
    fn a_host_that_answers_on_a_dead_path_gets_a_new_connection() {
        assert_eq!(tries_of(120, true), (vec![1_500, 6_500], Some(14_500)));
    }

    #[test]
    fn a_first_connection_gives_up_after_15_seconds() {
        let start = Instant::now();
        let mut repair = Repair::new(start, false);
        assert_eq!(repair.next(start + Duration::from_secs(14), None), Next::Try);
        assert_eq!(repair.delay(start + Duration::from_secs(14), 0.5), Duration::from_secs(1));
        assert_eq!(repair.next(start + Duration::from_secs(15), None), Next::GiveUp);
    }

    #[test]
    fn a_wake_gives_the_repair_its_full_time_again() {
        let start = Instant::now();
        let mut repair = Repair::new(start, true);
        let woke = start + Duration::from_secs(50);
        repair.start_again(woke);
        assert_eq!(repair.next(woke + Duration::from_secs(59), None), Next::Try);
        assert_eq!(repair.next(woke + Duration::from_secs(60), None), Next::GiveUp);
    }

    #[test]
    fn two_offers_keep_a_gap() {
        let start = Instant::now();
        let mut repair = Repair::new(start, true);
        let offered_at = start + Duration::from_secs(5);
        assert_eq!(repair.next(start + Duration::from_secs(6), Some(offered_at)), Next::Wait(Duration::from_millis(3_500)));
    }

    #[test]
    fn a_flapping_path_is_forgotten_after_a_stable_minute() {
        let start = Instant::now();
        let mut restarts = Restarts::default();
        for flap in 0..MAXIMUM_RESTARTS {
            assert!(restarts.count(start + Duration::from_secs(u64::from(flap)), None));
        }
        let restored = start + Duration::from_secs(30);
        restarts.settle(restored + Duration::from_secs(61), Some(restored));
        assert!(restarts.count(restored + Duration::from_secs(62), None));
        let mut flapping = Restarts::default();
        assert!((0..MAXIMUM_RESTARTS).all(|_| flapping.count(start, None)));
        assert!(!flapping.count(start, None), "too many restarts in a row still end the connection");
    }

    #[test]
    fn old_sockets_do_not_collect_without_a_limit() {
        let start = Instant::now();
        let mut restarts = Restarts::default();
        let mut counted = 0;
        for flap in 0..100_u64 {
            let at = start + Duration::from_secs(flap * 120);
            restarts.settle(at, Some(at - Duration::from_secs(100)));
            if !restarts.count(at, None) {
                break;
            }
            counted += 1;
        }
        assert_eq!(counted, MAXIMUM_RESTARTS_IN_ALL);
        assert!(restarts.count(start + Duration::from_secs(20_000), Some(start)), "a healthy path is never cut");
    }

    #[test]
    fn a_lost_client_is_held_for_10_minutes() {
        assert_eq!(time_to_hold(Duration::from_secs(60)), Some(Duration::from_secs(540)));
        assert_eq!(time_to_hold(Duration::from_secs(600)), None);
        assert_eq!(time_to_hold(Duration::from_secs(700)), None);
    }

    #[test]
    fn at_most_8_lost_clients_are_held_and_the_longest_lost_one_ends_first() {
        let lost = |count: u64| (0..count).map(|index| (format!("client-{index}"), Duration::from_secs(60 + index))).collect::<Vec<_>>();
        assert_eq!(client_to_end(lost(8)), None);
        assert_eq!(client_to_end(lost(9)), Some("client-8".to_string()));
        let mut with_a_new_loss = lost(8);
        with_a_new_loss.push(("client-new".to_string(), Duration::from_secs(59)));
        assert_eq!(client_to_end(with_a_new_loss), None, "each client keeps its first minute");
    }
}
