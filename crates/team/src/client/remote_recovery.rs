//! The parts of `remote-recovery.ts` that the main process uses: `isSafeConnectionError`,
//! `remoteWorkspaceReadTimeout` and the request deadline of `startRemoteRequestDeadline`. The English texts come from
//! `data/client-texts.json`, which `tests/ts/record-client.ts` writes from the i18n catalog.

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;

/// `REMOTE_REQUEST_MAX_WAIT_MILLISECONDS`.
pub const REMOTE_REQUEST_MAX_WAIT_MILLISECONDS: f64 = 60_000.0;
/// `REMOTE_RETRY_INTERVAL_MS`, `REMOTE_RETRY_LIMIT`, `REMOTE_RETRY_COOLDOWN_MS`.
pub const REMOTE_RETRY_INTERVAL_MS: f64 = 2_000.0;
pub const REMOTE_RETRY_LIMIT: u32 = 5;
pub const REMOTE_RETRY_COOLDOWN_MS: f64 = 30_000.0;
/// The read timeout of the workspace reads (`REMOTE_WORKSPACE_READ_TIMEOUT_MS`), counted from the last answer of the
/// host. 15 s was too short for a busy host with many agents; the total wait stays at most 60 s.
pub const WORKSPACE_READ_TIMEOUT_MS: f64 = 30_000.0;

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Texts {
    safe: Vec<String>,
    safe_number: Vec<(String, String)>,
}

struct SafeErrors {
    exact: HashSet<String>,
    numbers: Vec<Regex>,
}

static SAFE: LazyLock<SafeErrors> = LazyLock::new(|| {
    let texts: Texts =
        serde_json::from_str(include_str!("../../data/client-texts.json")).expect("client-texts.json is valid");
    SafeErrors {
        exact: texts.safe.into_iter().collect(),
        numbers: texts
            .safe_number
            .iter()
            .map(|(before, after)| {
                Regex::new(&format!("^{}[0-9]{{1,6}}{}$", regex::escape(before), regex::escape(after)))
                    .expect("number template")
            })
            .collect(),
    }
});

/// `isSafeConnectionError(message)`: one of the known connection texts, so it can be shown as the reason.
pub fn is_safe_connection_error(message: &str) -> bool {
    SAFE.exact.contains(message) || SAFE.numbers.iter().any(|pattern| pattern.is_match(message))
}

static CONVERSATION_ROUTE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^/v1/agents/[^/]+/(?:conversation(?:-page)?|queue)$").expect("conversation route pattern")
});

/// `remoteWorkspaceReadTimeout(method, path)`: 30 s for the reads a workspace needs first, else `None`.
pub fn remote_workspace_read_timeout(method: &str, path: &str) -> Option<f64> {
    let route = path.split('?').next().unwrap_or("");
    if method == "POST" && route == "/v1/sidebar-folders" {
        return Some(WORKSPACE_READ_TIMEOUT_MS);
    }
    if method != "GET" {
        return None;
    }
    let listed = matches!(
        route,
        "/v1/compatibility"
            | "/v1/agents"
            | "/v1/agents/status"
            | "/v1/agents/models"
            | "/v1/sidebar-layout"
            | "/v1/browser/tabs"
            | "/v1/agents/conversation-reads"
    );
    (listed || CONVERSATION_ROUTE.is_match(route)).then_some(WORKSPACE_READ_TIMEOUT_MS)
}

/// What a deadline check decides.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DeadlineCheck {
    /// The request waited too long without an answer: expire it.
    Expire,
    /// Check again after this many milliseconds.
    Rearm(f64),
}

/// `startRemoteRequestDeadline(timeoutMs, lastAnswerAt, expire, rearm)` without the timers: the first check runs
/// [`RequestDeadline::first_check_after`] after the send; each check gives the next step. A request expires
/// `timeout_ms` after the send or its last answer, and at the latest `max(timeout_ms, 60 s)` after the send.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RequestDeadline {
    sent_at: f64,
    timeout_ms: f64,
    limit_at: f64,
}

impl RequestDeadline {
    /// `sent_at` is the monotonic time of the send (`performance.now()`), in milliseconds.
    pub fn start(sent_at: f64, timeout_ms: f64) -> Self {
        Self { sent_at, timeout_ms, limit_at: sent_at + timeout_ms.max(REMOTE_REQUEST_MAX_WAIT_MILLISECONDS) }
    }

    pub fn first_check_after(&self) -> f64 {
        self.timeout_ms
    }

    /// `check()` at `now`, with the time of the last answer (or the send).
    pub fn check(&self, now: f64, last_answer_at: f64) -> DeadlineCheck {
        let next = (self.sent_at.max(last_answer_at) + self.timeout_ms).min(self.limit_at);
        if now >= next { DeadlineCheck::Expire } else { DeadlineCheck::Rearm(next - now) }
    }
}
