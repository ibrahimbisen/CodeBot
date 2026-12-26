use super::Inner;
use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug)]
pub struct MemoryHoldLimits {
    pub below_percent: u64,
    pub wait: Duration,
    pub check_every: Duration,
    pub at_most: Duration,
}

impl Default for MemoryHoldLimits {
    fn default() -> Self {
        Self {
            below_percent: 8,
            wait: Duration::from_secs(30),
            check_every: Duration::from_secs(5),
            at_most: Duration::from_secs(10 * 60),
        }
    }
}

const READ_WITHIN: Duration = Duration::from_secs(8);
const EPISODE_ENDS_AFTER: Duration = Duration::from_secs(30 * 60);

#[derive(Default)]
pub(crate) struct MemoryHold {
    pub limits: MemoryHoldLimits,
    low: Option<(Instant, Instant)>,
}

impl MemoryHold {
    fn holds(&mut self, now: Instant) -> bool {
        let since = match self.low {
            Some((since, last)) if now.duration_since(last) < EPISODE_ENDS_AFTER => since,
            _ => now,
        };
        self.low = Some((since, now));
        now.duration_since(since) < self.limits.at_most
    }
}

pub(crate) fn starts_work(tool: &str) -> bool {
    matches!(tool, "Bash" | "PowerShell" | "Agent" | "Task" | "Workflow")
}

pub async fn system_free_memory_percent() -> Option<u64> {
    let memory = codebot_os::machine::read_memory().await?;
    (memory.total_bytes > 0).then(|| memory.available_bytes.saturating_mul(100) / memory.total_bytes)
}

pub(crate) async fn hold(inner: &Arc<Inner>) -> Option<String> {
    let asked = Instant::now();
    loop {
        let free = tokio::time::timeout(READ_WITHIN, inner.host.free_memory_percent()).await.ok().flatten();
        let limits = {
            let mut hold = inner.memory_hold.lock().unwrap_or_else(PoisonError::into_inner);
            let limits = hold.limits;
            match free {
                Some(free) if free < limits.below_percent => {
                    if !hold.holds(Instant::now()) {
                        return None;
                    }
                }
                Some(_) => {
                    hold.low = None;
                    return None;
                }
                None => return None,
            }
            limits
        };
        if asked.elapsed() >= limits.wait {
            let free = free.unwrap_or_default();
            tracing::warn!(free_percent = free, "Held back a new command or subagent: the computer is almost out of memory.");
            return Some(format!(
                "This computer is almost out of memory ({free}% free), so CodeBot did not start this. Commands and subagents that run now go on. Wait some minutes, stop background work that you no longer need (TaskStop), and try again. Start fewer at the same time."
            ));
        }
        tokio::time::sleep(limits.check_every).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn low_memory_that_stays_stops_holding_after_a_while_and_a_new_time_holds_again() {
        let mut hold = MemoryHold::default();
        let start = Instant::now();
        let minutes = |count: u64| start + Duration::from_secs(count * 60);
        for minute in 0..10 {
            assert!(hold.holds(minutes(minute)), "minute {minute}");
        }
        assert!(!hold.holds(minutes(10)));
        assert!(!hold.holds(minutes(11)));
        assert!(hold.holds(minutes(50)), "no low reading for half an hour: a new time");
    }

    #[test]
    fn a_command_that_is_tried_again_after_some_minutes_is_not_held_for_ever() {
        let mut hold = MemoryHold::default();
        let start = Instant::now();
        let held: Vec<bool> = [0, 6, 12, 18].map(|minute| hold.holds(start + Duration::from_secs(minute * 60))).to_vec();
        assert_eq!(held, [true, true, false, false]);
    }
}
