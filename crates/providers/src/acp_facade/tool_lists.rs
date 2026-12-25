//! `mcpListLimit`: the Antigravity CLI waits five seconds for the tools of each MCP server. When those of CodeBot come
//! later, the agent works without them, and its turn still ends as a success.
use super::*;
use std::time::{SystemTime, UNIX_EPOCH};

/// `mcpListLimit.since`.
const LIMITS_SINCE: [u64; 3] = [1, 5, 11];
/// `mcpListLimit.ms` and `ACP_MCP_LIST_MARGIN_MS`.
const LIMIT_MS: i64 = 5_000 + 1_000;

/// `mcp.listedWithin(from, limitMs)` of a session: the agent read the tools of CodeBot in this time after `from` (ms).
#[derive(Clone)]
pub struct ToolLists(pub Arc<dyn Fn(&str, i64, i64) -> bool + Send + Sync>);

impl std::fmt::Debug for ToolLists {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ToolLists")
    }
}

/// When the session and the prompt of its last turn went to the agent, which reads the tools for both.
#[derive(Debug, Default)]
pub(super) struct Sent {
    opened_at: i64,
    opened_in: i64,
    prompt_at: i64,
    /// `promptedAgain`: more than one prompt belongs to the turn.
    again: bool,
    /// `mcpListed`: the tools came in time once.
    listed: bool,
}

impl Sent {
    pub(super) fn opened(at: i64) -> Self {
        Self { opened_at: at, opened_in: now_ms() - at, ..Self::default() }
    }

    pub(super) fn prompt(&mut self) {
        self.prompt_at = now_ms();
        self.again = false;
    }

    pub(super) fn prompt_again(&mut self) {
        self.again = true;
    }
}

pub(super) fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| i64::try_from(since.as_millis()).unwrap_or(i64::MAX))
}

impl AcpFacade {
    fn limits_tool_lists(&self) -> bool {
        self.inner.flavor == Flavor::Antigravity && self.agent_version().is_some_and(|version| is_release_since(&version, LIMITS_SINCE))
    }

    /// `#listedInTime`, for the session and for its last prompt.
    fn tools_listed(&self, session: &str, thread: &mut Thread) -> bool {
        let Some(ToolLists(listed)) = self.inner.options.tool_lists.as_ref().filter(|_| self.limits_tool_lists()) else { return true };
        let sent = &mut thread.sent;
        sent.listed |= thread.open.bridge_servers.is_empty()
            || listed(session, sent.opened_at, LIMIT_MS.max(sent.opened_in))
            || listed(session, sent.prompt_at, LIMIT_MS);
        sent.listed
    }

    /// The session of a chat opened again while the chat stays (`#resumeWithTurnSettings`).
    pub(super) fn note_opened_again(&self, session: &str, thread: &mut Thread, at: i64) {
        if !self.tools_listed(session, thread) {
            thread.sent = Sent { prompt_at: thread.sent.prompt_at, again: thread.sent.again, ..Sent::opened(at) };
        }
    }

    /// The turn that ends now ran without the tools of CodeBot.
    pub(super) fn ran_without_tools(&self, session: &str, thread: &mut Thread) -> bool {
        !self.tools_listed(session, thread) && !thread.sent.again
    }
}
