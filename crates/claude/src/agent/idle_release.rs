use std::sync::Arc;
use std::time::Duration;

use super::{Inner, Runtime, State, now_ms, turn};

#[derive(Clone, Copy, Debug)]
pub struct IdleRelease {
    pub after_turn: Duration,
    pub own_turn: Duration,
    pub beyond_limit: Duration,
    pub check_every: Duration,
}

impl Default for IdleRelease {
    fn default() -> Self {
        Self {
            after_turn: Duration::from_secs(60),
            own_turn: Duration::from_secs(5 * 60),
            beyond_limit: Duration::from_secs(5),
            check_every: Duration::from_secs(5),
        }
    }
}

fn releasable(state: &State, runtime: &Runtime) -> bool {
    runtime.config.persist_session
        && runtime.active_turn.is_none()
        && runtime.background_tasks == 0
        && !runtime.compacting
        && !state.starting_turns.contains(&runtime.id)
        && !state.processes.get(&runtime.id).is_some_and(|processes| processes.has_running())
}

fn due(state: &State, runtime: &Runtime, times: IdleRelease) -> bool {
    if !releasable(state, runtime) {
        return false;
    }
    let quiet = Duration::from_millis(now_ms().saturating_sub(runtime.idle_since.max(runtime.last_output_at)));
    let after_turn = runtime.idle_since > 0;
    let wait = if after_turn && !runtime.takes_own_turns { times.after_turn } else { times.own_turn };
    if quiet >= wait {
        return true;
    }
    after_turn
        && quiet >= times.beyond_limit
        && state.threads.values().any(|other| other.idle_since > runtime.idle_since && releasable(state, other))
}

fn release(inner: &Inner, state: &mut State, thread_id: &str) {
    turn::stop_background_cards(&inner.emitter, state, thread_id);
    if let Some(runtime) = state.threads.remove(thread_id) {
        runtime.query.close();
        state.released.insert(thread_id.to_string(), runtime.config);
        tracing::info!(thread_id, "Released an idle Claude process.");
    }
}

pub(crate) async fn watch(inner: Arc<Inner>, thread_id: String, serial: u64) {
    loop {
        let times = *inner.idle_release.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        tokio::time::sleep(times.check_every).await;
        let mut state = inner.lock();
        let Some(runtime) = state.threads.get(&thread_id).filter(|runtime| runtime.serial == serial) else { return };
        if due(&state, runtime, times) {
            release(&inner, &mut state, &thread_id);
            return;
        }
    }
}
