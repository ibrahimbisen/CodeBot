//! The state that `CodeBotToolRouter` keeps between calls: `#toolFailures` (the failed answers that feedback reports
//! read), `#feedbackSearched`, `#routineRunTurns` and `#browserSchemasGiven`.
use codebot_runtime::tools::net::browser::router::BrowserPrimer;
use codebot_runtime::tools::net::feedback::ToolFailures;
use serde_json::Value;
use std::sync::{Mutex, PoisonError};

/// `FEEDBACK_ERROR_THREADS`: the most turns `#feedbackSearched` keeps.
const FEEDBACK_ERROR_THREADS: usize = 200;
/// `ROUTINE_RUN_TURNS`.
const ROUTINE_RUN_TURNS: usize = 200;

/// A routine that a run paused (`{ agentId, routineId, updatedAt }`).
#[derive(Debug, Clone, PartialEq)]
pub struct RunPause {
    pub agent_id: String,
    pub routine_id: String,
    pub updated_at: String,
}

impl RunPause {
    pub fn to_json(&self) -> Value {
        serde_json::json!({ "agentId": self.agent_id, "routineId": self.routine_id, "updatedAt": self.updated_at })
    }
}

/// How a routine run turn ended (`"failed" | "quiet" | null`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunEnd {
    Failed,
    Quiet,
}

/// `RoutineRunTurn`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RoutineRunTurn {
    pub ended: Option<RunEnd>,
    pub paused: Vec<RunPause>,
}

#[derive(Default)]
pub struct RouterState {
    /// `#toolFailures`.
    pub failures: ToolFailures,
    /// `#browserSchemasGiven` with `#withBrowserPrimer`.
    pub primer: BrowserPrimer,
    /// `#feedbackSearched`, in insertion order.
    feedback_searched: std::sync::Arc<Mutex<Vec<String>>>,
    /// `#routineRunTurns`, in insertion order.
    routine_run_turns: Mutex<Vec<(String, RoutineRunTurn)>>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl RouterState {
    /// `#feedbackSearched.has(key)`.
    pub fn feedback_searched(&self, key: &str) -> bool {
        lock(&self.feedback_searched).iter().any(|known| known == key)
    }

    /// `#feedbackSearched` itself (the feedback tools of the runtime keep it).
    pub fn feedback_searched_keys(&self) -> std::sync::Arc<Mutex<Vec<String>>> {
        std::sync::Arc::clone(&self.feedback_searched)
    }

    /// `#feedbackSearched.add(key)`, then the oldest key leaves when more than 200 are kept.
    pub fn note_feedback_searched(&self, key: &str) {
        let mut searched = lock(&self.feedback_searched);
        if !searched.iter().any(|known| known == key) {
            searched.push(key.to_string());
        }
        if searched.len() > FEEDBACK_ERROR_THREADS {
            searched.remove(0);
        }
    }

    /// `#routineRunTurns.get(turnId)`.
    pub fn routine_run_turn(&self, turn_id: &str) -> Option<RoutineRunTurn> {
        lock(&self.routine_run_turns).iter().find(|(id, _)| id == turn_id).map(|(_, turn)| turn.clone())
    }

    /// `#noteRoutineRunTurn(turnId, state)`: the turn moves to the end; the oldest leaves past 200.
    pub fn note_routine_run_turn(&self, turn_id: &str, state: RoutineRunTurn) {
        let mut turns = lock(&self.routine_run_turns);
        turns.retain(|(id, _)| id != turn_id);
        turns.push((turn_id.to_string(), state));
        if turns.len() > ROUTINE_RUN_TURNS {
            turns.remove(0);
        }
    }
}
