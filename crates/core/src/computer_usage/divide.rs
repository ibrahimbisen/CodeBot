use codebot_host::api_routes::machine_usage::UsedBy;
use codebot_os::process_use::ProcessUse;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

pub const SMOOTHING_SECONDS: f64 = 6.0;
const START_TOLERANCE_MS: u64 = 2_000;
const SMALLEST_SHARE: f64 = 0.000_05;

pub type Shares = BTreeMap<UsedBy, f64>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TooMuch {
    RaisesUsed,
    Shrinks,
}

pub fn spent_nanos(before: &[ProcessUse], before_ms: u64, now: &[ProcessUse]) -> HashMap<u32, u64> {
    let earlier: HashMap<(u32, u64), &ProcessUse> = before.iter().map(|process| (process.key(), process)).collect();
    let earlier_by_pid: HashMap<u32, &ProcessUse> = before.iter().map(|process| (process.pid, process)).collect();
    let living: HashSet<(u32, u64)> = now.iter().map(ProcessUse::key).collect();
    let mut counted: HashMap<u32, u64> = HashMap::new();
    for ended in before.iter().filter(|process| !living.contains(&process.key())) {
        let mut parent = ended.parent;
        for _ in 0..before.len() {
            match earlier_by_pid.get(&parent) {
                Some(process) if living.contains(&process.key()) => {
                    *counted.entry(parent).or_default() += ended.cpu_nanos + ended.ended_children_nanos;
                    break;
                }
                Some(process) => parent = process.parent,
                None => break,
            }
        }
    }
    now.iter()
        .map(|process| {
            let spent = match earlier.get(&process.key()) {
                Some(earlier) => {
                    let children = process.ended_children_nanos.saturating_sub(earlier.ended_children_nanos);
                    let known = counted.get(&process.pid).copied().unwrap_or(0);
                    process.cpu_nanos.saturating_sub(earlier.cpu_nanos) + children.saturating_sub(known)
                }
                None if process.started + START_TOLERANCE_MS >= before_ms => {
                    process.cpu_nanos + process.ended_children_nanos
                }
                None => 0,
            };
            (process.pid, spent)
        })
        .collect()
}

pub fn share_of_all_cores(nanos: u64, elapsed: Duration, cores: f64) -> f64 {
    let capacity = elapsed.as_secs_f64() * 1e9 * cores;
    if capacity > 0.0 { nanos as f64 / capacity } else { 0.0 }
}

pub fn divide(known: Shares, others: f64, used: f64, too_much: TooMuch) -> Shares {
    let total = known.values().sum::<f64>() + others;
    let used = if too_much == TooMuch::RaisesUsed { used.max(total) } else { used }.clamp(0.0, 1.0);
    let fit = if total > used { used / total } else { 1.0 };
    let mut parts: Shares = known.into_iter().map(|(part, share)| (part, share * fit)).collect();
    let rest = (used - parts.values().sum::<f64>()).max(0.0);
    *parts.entry(UsedBy::Rest).or_default() += rest;
    parts.insert(UsedBy::Free, 1.0 - used);
    parts
}

/// Smooths each part with an exponential moving average: a new sample counts for `1 - e^(-seconds / 6)`, so for 57%
/// after 5 seconds. Every part gets the same weight, so parts that make 100% still make 100%.
pub fn smooth<K: Ord + Clone>(last: &BTreeMap<K, f64>, now: &BTreeMap<K, f64>, elapsed: Duration) -> BTreeMap<K, f64> {
    let weight = 1.0 - (-elapsed.as_secs_f64() / SMOOTHING_SECONDS).exp();
    let share = |shares: &BTreeMap<K, f64>, part: &K| shares.get(part).copied().unwrap_or(0.0);
    let parts: std::collections::BTreeSet<&K> = last.keys().chain(now.keys()).collect();
    parts
        .into_iter()
        .map(|part| (part.clone(), share(last, part) + (share(now, part) - share(last, part)) * weight))
        .collect()
}

pub fn without_traces(mut parts: Shares) -> Shares {
    let kept = |part: &UsedBy, share: f64| matches!(part, UsedBy::Rest | UsedBy::Free) || share >= SMALLEST_SHARE;
    let traces: f64 = parts.iter().filter(|(part, share)| !kept(part, **share)).map(|(_, share)| *share).sum();
    parts.retain(|part, share| kept(part, *share));
    *parts.entry(UsedBy::Rest).or_default() += traces;
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: u64 = 1_000_000_000;

    fn process(pid: u32, parent: u32, own: u64, children: u64) -> ProcessUse {
        ProcessUse {
            pid,
            parent,
            started: 1_000,
            name: format!("p{pid}"),
            cpu_nanos: own * SECOND,
            ended_children_nanos: children * SECOND,
            bytes: 0,
        }
    }

    fn agent(id: &str) -> UsedBy {
        UsedBy::Agent(id.into())
    }

    fn whole(parts: &Shares) -> bool {
        (parts.values().sum::<f64>() - 1.0).abs() < 1e-9 && parts.values().all(|share| *share >= 0.0)
    }

    #[test]
    fn a_process_counts_only_what_it_used_since_the_last_sample() {
        let before = [process(10, 1, 100, 7)];
        let mut started = process(11, 10, 3, 0);
        started.started = 60_000;
        let mut late = process(12, 1, 500, 0);
        late.started = 2_000;
        let spent = spent_nanos(&before, 60_000, &[process(10, 1, 104, 7), started, late]);
        assert_eq!(spent, HashMap::from([(10, 4 * SECOND), (11, 3 * SECOND), (12, 0)]));
    }

    #[test]
    fn a_child_that_ended_between_two_samples_counts_once_and_for_its_parent() {
        let before = [process(10, 1, 0, 0), process(11, 10, 40, 5)];
        let spent = spent_nanos(&before, 60_000, &[process(10, 1, 0, 48)]);
        assert_eq!(spent, HashMap::from([(10, 3 * SECOND)]), "45 of the 48 seconds were counted before");
        let unseen = spent_nanos(&[process(10, 1, 0, 0)], 60_000, &[process(10, 1, 0, 2)]);
        assert_eq!(unseen, HashMap::from([(10, 2 * SECOND)]), "a child that no sample saw");
    }

    #[test]
    fn a_whole_branch_that_ended_counts_for_the_nearest_living_process() {
        let before = [process(10, 1, 0, 0), process(11, 10, 4, 0), process(12, 11, 6, 0)];
        let spent = spent_nanos(&before, 60_000, &[process(10, 1, 0, 13)]);
        assert_eq!(spent, HashMap::from([(10, 3 * SECOND)]));
    }

    #[test]
    fn a_process_number_that_is_used_again_starts_at_zero() {
        let mut again = process(10, 1, 2, 0);
        again.started = 61_000;
        assert_eq!(spent_nanos(&[process(10, 1, 90, 0)], 60_000, &[again]), HashMap::from([(10, 2 * SECOND)]));
    }

    #[test]
    fn one_full_core_is_one_eighth_of_a_computer_with_eight_cores() {
        let elapsed = Duration::from_secs(5);
        assert!((share_of_all_cores(5 * SECOND, elapsed, 8.0) - 0.125).abs() < 1e-9);
        assert!((share_of_all_cores(40 * SECOND, elapsed, 8.0) - 1.0).abs() < 1e-9);
        assert!((share_of_all_cores(5 * SECOND, elapsed, 1.0) - 1.0).abs() < 1e-9);
        assert_eq!(share_of_all_cores(5, Duration::ZERO, 8.0), 0.0);
    }

    #[test]
    fn the_parts_always_make_the_whole_computer() {
        let known = || Shares::from([(agent("a"), 0.5), (UsedBy::App, 0.05)]);
        let parts = divide(known(), 0.1, 0.75, TooMuch::RaisesUsed);
        assert!(whole(&parts));
        assert!((parts[&UsedBy::Rest] - 0.2).abs() < 1e-9 && (parts[&UsedBy::Free] - 0.25).abs() < 1e-9);
        let raised = divide(known(), 0.1, 0.3, TooMuch::RaisesUsed);
        assert!(whole(&raised));
        assert!((raised[&agent("a")] - 0.5).abs() < 1e-9 && (raised[&UsedBy::Free] - 0.35).abs() < 1e-9);
        let shrunk = divide(known(), 0.65, 0.6, TooMuch::Shrinks);
        assert!(whole(&shrunk));
        assert!((shrunk[&agent("a")] - 0.25).abs() < 1e-9 && (shrunk[&UsedBy::Free] - 0.4).abs() < 1e-9);
        let over = divide(Shares::from([(agent("a"), 1.4)]), 0.0, 1.0, TooMuch::RaisesUsed);
        assert!(whole(&over));
        assert!((over[&agent("a")] - 1.0).abs() < 1e-9);
        assert!(whole(&divide(Shares::new(), 0.0, 0.0, TooMuch::Shrinks)));
    }

    #[test]
    fn smoothed_parts_still_make_the_whole_and_reach_the_new_value() {
        let idle = Shares::from([(UsedBy::Rest, 0.1), (UsedBy::Free, 0.9)]);
        let busy = Shares::from([(agent("a"), 0.8), (UsedBy::Rest, 0.1), (UsedBy::Free, 0.1)]);
        let first = smooth(&idle, &busy, Duration::from_secs(5));
        assert!(whole(&first));
        assert!((0.4..0.5).contains(&first[&agent("a")]), "{first:?}");
        let mut shown = idle;
        for _ in 0..8 {
            shown = smooth(&shown, &busy, Duration::from_secs(5));
        }
        assert!((shown[&agent("a")] - 0.8).abs() < 0.01);
        for _ in 0..20 {
            shown = without_traces(smooth(&shown, &Shares::from([(UsedBy::Free, 1.0)]), Duration::from_secs(5)));
            assert!(whole(&shown));
        }
        assert!(!shown.contains_key(&agent("a")));
    }
}
