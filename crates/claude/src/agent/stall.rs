use super::closing::{End, close_runtime};
use super::{Inner, now_ms};
use std::sync::Arc;
use std::time::Duration;

/// How long a turn may send nothing before its process ends: `CLAUDE_TURN_STALL_MS`, and `CLAUDE_TOOL_STALL_MS` while a tool
/// or a compaction runs.
#[derive(Clone, Copy, Debug)]
pub struct StallLimits {
    pub turn: Duration,
    pub tool: Duration,
    pub check_every: Duration,
}

impl Default for StallLimits {
    fn default() -> Self {
        Self {
            turn: Duration::from_secs(15 * 60),
            tool: Duration::from_secs(60 * 60),
            check_every: Duration::from_secs(60),
        }
    }
}

/// `#watchStall(runtime)`. The time that the computer slept does not count.
pub(crate) async fn watch(inner: Arc<Inner>, thread_id: String, serial: u64) {
    loop {
        let limits = *inner.stall_limits.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let before = now_ms();
        tokio::time::sleep(limits.check_every).await;
        let mut state = inner.lock();
        let Some(runtime) = state.threads.get_mut(&thread_id).filter(|runtime| runtime.serial == serial) else { return };
        let compacting = runtime.compacting;
        let Some(turn) = runtime.active_turn.as_mut() else { continue };
        let now = now_ms();
        let every = limits.check_every.as_millis() as u64;
        let asleep = now.saturating_sub(before).saturating_sub(every);
        if asleep > every {
            turn.last_activity_at = now.min(turn.last_activity_at + asleep);
        }
        let silent = Duration::from_millis(now.saturating_sub(turn.last_activity_at));
        let limit = if turn.tool_calls.is_empty() && !compacting { limits.turn } else { limits.tool };
        if turn.host_requests > 0 || turn.stop_requested || silent < limit {
            continue;
        }
        tracing::warn!(
            thread_id,
            silent_minutes = silent.as_secs() / 60,
            open_tool_calls = turn.tool_calls.len(),
            "Closed a Claude query that sent nothing past the stall limit."
        );
        turn.stalled = true;
        close_runtime(&inner, &mut state, &thread_id, End::Closed, true, "no output past the stall limit");
        return;
    }
}
