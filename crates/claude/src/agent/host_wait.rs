use super::{ActiveTurn, Inner, now_ms};
use std::sync::Arc;

/// `#awaitHost` and `#awaitPerson`: while it lives, the turn waits for an answer of the app, or of the person at it. Such a turn
/// is not silent (`stall`), and a new message does not stop a tool that waits for the person. Not to be dropped while the state
/// is locked.
pub(crate) struct HostWait {
    inner: Arc<Inner>,
    thread_id: String,
    turn_id: Option<String>,
    person: bool,
}

impl HostWait {
    pub(crate) fn new(inner: &Arc<Inner>, thread_id: &str, turn_id: Option<&str>, person: bool) -> Self {
        let wait = Self { inner: inner.clone(), thread_id: thread_id.into(), turn_id: turn_id.map(str::to_string), person };
        wait.change(|turn| {
            turn.host_requests += 1;
            turn.person_requests += u64::from(person);
        });
        wait
    }

    fn change(&self, change: impl FnOnce(&mut ActiveTurn)) {
        let mut state = self.inner.lock();
        let turn = state.threads.get_mut(&self.thread_id).and_then(|rt| rt.active_turn.as_mut());
        if let Some(turn) = turn.filter(|turn| Some(&turn.id) == self.turn_id.as_ref()) {
            change(turn);
        }
    }
}

impl Drop for HostWait {
    fn drop(&mut self) {
        self.change(|turn| {
            turn.host_requests = turn.host_requests.saturating_sub(1);
            turn.person_requests = turn.person_requests.saturating_sub(u64::from(self.person));
            turn.last_activity_at = now_ms();
        });
    }
}
