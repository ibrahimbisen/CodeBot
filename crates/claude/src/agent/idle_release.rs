use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use crate::cloud_config::{Need, SetupFile};
use super::closing::{End, close_runtime};
use super::{Inner, Runtime, State, now_ms};

#[derive(Clone, Copy, Debug)]
pub struct IdleRelease {
    pub after_turn: Duration,
    pub own_turn: Duration,
    pub check_every: Duration,
}

impl Default for IdleRelease {
    fn default() -> Self {
        Self {
            after_turn: Duration::from_secs(15 * 60),
            own_turn: Duration::from_secs(15 * 60),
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
    if runtime.cloud_files_arrived && runtime.idle_since > 0 {
        return true;
    }
    let quiet = Duration::from_millis(now_ms().saturating_sub(runtime.idle_since.max(runtime.last_output_at)));
    let wait = if runtime.idle_since > 0 && !runtime.takes_own_turns { times.after_turn } else { times.own_turn };
    quiet >= wait
}

fn release(inner: &Inner, state: &mut State, thread_id: &str) {
    if let Some(runtime) = state.threads.get_mut(thread_id) {
        runtime.unreported_tasks.clear();
    }
    close_runtime(inner, state, thread_id, End::Closed, true, "idle");
    tracing::info!(thread_id, "Released an idle Claude process.");
}

pub(crate) fn release_idle(inner: &Inner) {
    let mut state = inner.lock();
    let idle = state.threads.values().filter(|runtime| runtime.idle_since > 0 && releasable(&state, runtime));
    let ids: Vec<String> = idle.map(|runtime| runtime.id.clone()).collect();
    for id in ids {
        release(inner, &mut state, &id);
    }
}

pub(crate) async fn watch_cloud_files(inner: Arc<Inner>, thread_id: String, serial: u64, skipped: Vec<PathBuf>) {
    let cloud = inner.host.cloud_files();
    let mut missing: Vec<SetupFile> = skipped.into_iter().map(|path| SetupFile { path, need: Need::Optional }).collect();
    while !missing.is_empty() {
        let pause = inner.idle_release.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).check_every;
        tokio::time::sleep(pause).await;
        if inner.lock().threads.get(&thread_id).is_none_or(|runtime| runtime.serial != serial) {
            return;
        }
        missing = cloud.still_missing(missing).await;
    }
    if let Some(runtime) = inner.lock().threads.get_mut(&thread_id).filter(|runtime| runtime.serial == serial) {
        runtime.cloud_files_arrived = true;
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
