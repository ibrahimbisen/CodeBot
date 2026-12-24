//! ACP session steering (sending a message into a running turn), ported from
//! `src/backend/acp-session-steering.ts`: whether the agent supports it, the request, and the outcome.
//! Conformance: `tests/acp_steering.rs` against `tests/fixtures/acp-steering.cases.json`.

use serde_json::{Value, json};

/// The extension method of agents that steer.
pub const STEERING_METHOD: &str = "_session/steering";
/// `error.backend.steerTurnChanged`.
pub const STEER_TURN_CHANGED: &str = "The active turn changed before this message could be steered.";

/// `acpSessionSteers`: `initialize` answered `_meta.steering.supported === true`.
pub fn session_steers(initialization: &Value) -> bool {
    initialization
        .get("_meta")
        .filter(|m| m.is_object())
        .and_then(|m| m.get("steering"))
        .filter(|s| s.is_object())
        .and_then(|s| s.get("supported"))
        == Some(&json!(true))
}

/// The extension request that steers `session_id` with prompt `blocks` (`method`, `params`).
pub fn steer_request(session_id: &str, blocks: &Value) -> (&'static str, Value) {
    (STEERING_METHOD, json!({"sessionId": session_id, "prompt": blocks}))
}

/// `isVersion(version) && compareReleases(version, since) >= 0`, for a `since` of plain numbers.
pub fn is_release_since(version: &str, since: [u64; 3]) -> bool {
    let release = version.split('-').next().unwrap_or(version);
    let parts: Option<Vec<u64>> = release.split('.').map(|part| part.parse().ok()).collect();
    parts.is_some_and(|parts| parts.len() == 3 && parts.as_slice() >= since.as_slice())
}

/// The result of the steering request: `Err` when the agent says a new prompt is required.
pub fn steer_outcome(answer: &Value) -> Result<(), String> {
    if answer.get("outcome").and_then(Value::as_str) == Some("promptRequired") {
        Err(STEER_TURN_CHANGED.to_string())
    } else {
        Ok(())
    }
}
