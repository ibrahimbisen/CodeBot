use super::{CodexClient, State, notification_turn_key, str_at, turn_key};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::{Arc, Weak};
use std::time::Duration;
use tokio::time::Instant;

/// How long a turn may send nothing before it ends: `CODEX_TURN_STALL_MS`, and `CODEX_TOOL_STALL_MS` while a tool runs.
pub const TURN_STALL: Duration = Duration::from_secs(15 * 60);
pub const TOOL_STALL: Duration = Duration::from_secs(60 * 60);
const CHECK_EVERY: Duration = Duration::from_secs(60);
const OUTPUT_ITEM_TYPES: [&str; 4] = ["agentMessage", "reasoning", "userMessage", "plan"];
/// `error.agent.turnStalled`.
const STALLED_TEXT: &str =
    "ChatGPT stopped responding, so CodeBot ended this turn. Send the message again, or choose another model.";

/// `TurnClock`.
pub(super) struct TurnClock {
    thread_id: String,
    turn_id: String,
    last_activity: Instant,
    open_items: HashSet<String>,
}

/// A question to the app that waits for its answer (`#hostRequests`).
pub(super) struct HostRequest {
    thread_id: String,
    turn_key: String,
}

impl State {
    pub(super) fn host_asked(&mut self, id: &str, params: &Value) {
        if let (Some(turn_key), Some(thread_id)) = (notification_turn_key(params), str_at(params, "threadId")) {
            self.host_requests.insert(id.to_owned(), HostRequest { thread_id: thread_id.to_owned(), turn_key });
        }
    }

    pub(super) fn host_answered(&mut self, id: &str) {
        if let Some(request) = self.host_requests.remove(id) {
            self.note_turn_activity(&request.thread_id);
        }
    }

    /// `#noteTurnActivity`: a sign of a subagent counts for the turn that started it.
    fn note_turn_activity(&mut self, thread_id: &str) {
        let now = Instant::now();
        let mut clocks = std::mem::take(&mut self.turn_clocks);
        for clock in clocks.values_mut() {
            if CodexClient::is_subagent_of(self, thread_id, &clock.thread_id) {
                clock.last_activity = now;
            }
        }
        self.turn_clocks = clocks;
    }

    fn stalled(&self, key: &str, clock: &TurnClock, now: Instant) -> bool {
        let limit = if clock.open_items.is_empty() { TURN_STALL } else { TOOL_STALL };
        now.duration_since(clock.last_activity) >= limit
            && !self.subagent_parents.contains_key(&clock.thread_id)
            && !self.interrupted.contains(key)
            && !self
                .host_requests
                .values()
                .any(|request| CodexClient::is_subagent_of(self, &request.thread_id, &clock.thread_id))
    }

    pub(super) fn forget_clocks(&mut self) {
        self.turn_clocks.clear();
        self.host_requests.clear();
        if let Some(check) = self.stall_check.take() {
            check.abort();
        }
    }
}

impl CodexClient {
    /// `#observeTurnClock`.
    pub(super) fn observe_turn_clock(&self, state: &mut State, method: &str, params: &Value) {
        let Some(thread_id) = str_at(params, "threadId") else { return };
        let key = notification_turn_key(params);
        if method == "turn/completed" {
            if let Some(key) = key {
                state.turn_clocks.remove(&key);
                state.host_requests.retain(|_, request| request.turn_key != key);
            }
            return;
        }
        if method == "turn/started"
            && let Some(turn_id) = params.get("turn").and_then(|turn| str_at(turn, "id"))
        {
            let clock = TurnClock {
                thread_id: thread_id.to_owned(),
                turn_id: turn_id.to_owned(),
                last_activity: Instant::now(),
                open_items: HashSet::new(),
            };
            state.turn_clocks.insert(turn_key(thread_id, turn_id), clock);
            self.start_stall_check(state);
        }
        if let Some(clock) = key.and_then(|key| state.turn_clocks.get_mut(&key))
            && let Some(item) = params.get("item")
            && let Some(id) = str_at(item, "id")
            && !str_at(item, "type").is_some_and(|kind| OUTPUT_ITEM_TYPES.contains(&kind))
        {
            match method {
                "item/started" => {
                    clock.open_items.insert(id.to_owned());
                }
                "item/completed" => {
                    clock.open_items.remove(id);
                }
                _ => {}
            }
        }
        state.note_turn_activity(thread_id);
    }

    fn start_stall_check(&self, state: &mut State) {
        if state.stall_check.is_some() {
            return;
        }
        let inner = Arc::downgrade(&self.inner);
        state.stall_check = Some(tokio::spawn(async move {
            let mut at = Instant::now();
            loop {
                tokio::time::sleep(CHECK_EVERY).await;
                let Some(client) = Weak::upgrade(&inner).map(|inner| CodexClient { inner }) else { return };
                if !client.check_stalls(&mut at) {
                    return;
                }
            }
        }));
    }

    /// `#checkStalls`. The time that the computer slept does not count. False when no turn runs any more.
    fn check_stalls(&self, at: &mut Instant) -> bool {
        let now = Instant::now();
        let asleep = now.duration_since(*at).saturating_sub(CHECK_EVERY);
        *at = now;
        let (generation, stalled) = {
            let mut state = self.inner.state.lock().unwrap();
            if state.turn_clocks.is_empty() {
                state.stall_check = None;
                return false;
            }
            if asleep > CHECK_EVERY {
                for clock in state.turn_clocks.values_mut() {
                    clock.last_activity = now.min(clock.last_activity + asleep);
                }
            }
            let stalled: Vec<_> = state
                .turn_clocks
                .iter()
                .filter(|(key, clock)| state.stalled(key, clock, now))
                .map(|(_, clock)| {
                    let silent = now.duration_since(clock.last_activity);
                    (clock.thread_id.clone(), clock.turn_id.clone(), silent, clock.open_items.len())
                })
                .collect();
            (state.generation, stalled)
        };
        for (thread_id, turn_id, silent, open_items) in stalled {
            tracing::warn!(
                thread_id,
                silent_minutes = silent.as_secs() / 60,
                open_items,
                "Ended a Codex turn that sent nothing past the stall limit."
            );
            self.end_stalled_turn(generation, &thread_id, &turn_id);
        }
        true
    }

    /// `#endStalledTurn`: Codex gets a stop, and the turn ends here without its answer.
    fn end_stalled_turn(&self, generation: u64, thread_id: &str, turn_id: &str) {
        if let Ok(peer) = self.peer() {
            let _ = self.send(&peer, "turn/interrupt", &json!({ "threadId": thread_id, "turnId": turn_id }));
        }
        self.handle_notification(
            generation,
            "error".into(),
            json!({ "threadId": thread_id, "turnId": turn_id, "message": STALLED_TEXT, "causeCode": "stalled" }),
        );
        self.abandon_stopped_turn(generation, thread_id, turn_id, "failed");
    }
}
