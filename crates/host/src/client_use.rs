//! `client-use.ts` and the session use of `team-api-server.ts` (`#recordClientUse`, `lastMemberUseElsewhere`): when a
//! member last used the Team API from one of its sessions. A request that only reads or reports (the passive routes, and
//! each `GET`) is no use. The push notifications do not reach a phone while its member uses another client.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

/// `SESSION_USE_LIMIT`, `SESSION_USE_MAX_AGE_MS`.
const SESSION_USE_LIMIT: usize = 200;
const SESSION_USE_MAX_AGE_MS: u64 = 60 * 60 * 1000;

/// `PASSIVE_ROUTES` (sorted).
const PASSIVE_ROUTES: &[&str] = &[
    "/v1/admin/agents/backup-models",
    "/v1/admin/agents/browser-profile",
    "/v1/admin/agents/builtin-memory",
    "/v1/admin/agents/defaults",
    "/v1/admin/agents/folders",
    "/v1/admin/agents/folders/browse",
    "/v1/admin/agents/host-settings",
    "/v1/admin/agents/new-chat",
    "/v1/admin/agents/plan-card",
    "/v1/admin/agents/settings",
    "/v1/admin/agents/task-limit",
    "/v1/admin/agents/template-preview",
    "/v1/admin/background-processes/list",
    "/v1/admin/browser-profiles",
    "/v1/admin/channels/folders",
    "/v1/admin/channels/folders/browse",
    "/v1/admin/connectors/bitwarden/status",
    "/v1/admin/connectors/discord/access",
    "/v1/admin/connectors/github/repositories",
    "/v1/admin/connectors/github/status",
    "/v1/admin/connectors/messaging/overview",
    "/v1/admin/connectors/onepassword/status",
    "/v1/admin/connectors/whatsapp/link/state",
    "/v1/admin/connectors/whatsapp/overview",
    "/v1/admin/connectors/whatsapp/read-only",
    "/v1/admin/connectors/whatsapp/status-reactions",
    "/v1/admin/connectors/whatsapp/working-message",
    "/v1/admin/custom-agents/list",
    "/v1/admin/events/activity",
    "/v1/admin/events/routines/list",
    "/v1/admin/events/status",
    "/v1/admin/host/agent-memory-limit",
    "/v1/admin/host/audit",
    "/v1/admin/host/browsing-memory",
    "/v1/admin/host/cache-expiry-compaction",
    "/v1/admin/host/claude-compact-window",
    "/v1/admin/host/default-provider",
    "/v1/admin/host/local-servers",
    "/v1/admin/host/machine/alerts",
    "/v1/admin/host/machine/metrics",
    "/v1/admin/host/memory-review",
    "/v1/admin/host/model-names",
    "/v1/admin/host/model-visibility",
    "/v1/admin/host/project-scaffold",
    "/v1/admin/host/prompt-cache-ttl",
    "/v1/admin/host/provider-environment",
    "/v1/admin/host/provider-instance",
    "/v1/admin/host/signal-home",
    "/v1/admin/host/skill-learning",
    "/v1/admin/host/timezone",
    "/v1/admin/host/turn-limits",
    "/v1/admin/host/update/status",
    "/v1/admin/host/voice-model",
    "/v1/admin/mcp-servers/sign-in/status",
    "/v1/admin/mcp-servers/sign-ins",
    "/v1/admin/password-managers/list",
    "/v1/admin/provider-use/list",
    "/v1/admin/providers/accounts/list",
    "/v1/admin/providers/accounts/live-voice",
    "/v1/admin/providers/accounts/models",
    "/v1/admin/providers/accounts/pool",
    "/v1/admin/providers/accounts/sign-in/status",
    "/v1/admin/providers/accounts/usage",
    "/v1/admin/providers/api-key/state",
    "/v1/admin/providers/custom-edit/list",
    "/v1/admin/providers/custom-harness-choice/list",
    "/v1/admin/providers/custom-harness/list",
    "/v1/admin/providers/custom/list",
    "/v1/admin/providers/runtimes/status",
    "/v1/admin/providers/v2/runtimes/status",
    "/v1/admin/routine-recovery/routines/list",
    "/v1/admin/routine-recovery/runs",
    "/v1/admin/routine-results/destination",
    "/v1/admin/routine-results/options",
    "/v1/admin/shared-tables/list",
    "/v1/admin/skills/list",
    "/v1/admin/vault/list",
    "/v1/admin/vault/v2/list",
    "/v1/admin/vault/v3/codes",
    "/v1/admin/vault/v3/list",
    "/v1/admin/vault/v4/codes",
    "/v1/admin/vault/v4/list",
    "/v1/agent-access",
    "/v1/agent-active-queues/list",
    "/v1/agent-approvals/read",
    "/v1/agent-colors",
    "/v1/agent-fast-mode",
    "/v1/agent-fast-mode/models",
    "/v1/agent-memories/page",
    "/v1/agent-memories/selection",
    "/v1/agent-notification-levels",
    "/v1/agent-prompts/list",
    "/v1/agent-speed",
    "/v1/agent-speed/models",
    "/v1/agent-tasks/list",
    "/v1/agent-tasks/read",
    "/v1/agent-thread-queue/list",
    "/v1/agent-thread-requests/list",
    "/v1/agent-threads/branches",
    "/v1/agent-threads/read",
    "/v1/agent-threads/reads",
    "/v1/agent-usage-limit/list",
    "/v1/agent-waits/list",
    "/v1/browser/http-sign-in",
    "/v1/browser/page-state",
    "/v1/browser/permissions",
    "/v1/browser/preview",
    "/v1/browser/tab-profiles",
    "/v1/browser/user-control",
    "/v1/browser/visible",
    "/v1/channels/context/compact-availability",
    "/v1/channels/memories",
    "/v1/channels/read",
    "/v1/channels/routines",
    "/v1/channels/routines/runs",
    "/v1/chat-colors",
    "/v1/client/activity",
    "/v1/client/focus",
    "/v1/crm/activity",
    "/v1/crm/customers",
    "/v1/crm/overview",
    "/v1/crm/payments",
    "/v1/crm/settings",
    "/v1/dev-servers/list",
    "/v1/dev-servers/logs",
    "/v1/dev-servers/scripts",
    "/v1/hidden-agents",
    "/v1/host/advanced-features",
    "/v1/host/agent-thread-opening",
    "/v1/host/browser-switch",
    "/v1/host/browser-tab-limit",
    "/v1/host/machine/load",
    "/v1/host/machine/usage",
    "/v1/host/personality",
    "/v1/host/release/status",
    "/v1/host/update/status",
    "/v1/host/working-style",
    "/v1/library-folders",
    "/v1/live-activity/computer",
    "/v1/live-activity/registration",
    "/v1/live-activity/registration/remove",
    "/v1/message-pins/list",
    "/v1/model-steering/list",
    "/v1/model-visibility/kept",
    "/v1/model-visibility/listing",
    "/v1/providers/model-sources",
    "/v1/push-notifications/android-registration",
    "/v1/push-notifications/android-registration/remove",
    "/v1/push-notifications/registration",
    "/v1/push-notifications/registration/remove",
    "/v1/push-notifications/threads",
    "/v1/routine-pause-reasons",
    "/v1/routine-run-places",
    "/v1/routines-once/list",
    "/v1/sidebar-archive",
    "/v1/sidebar-folders",
    "/v1/sidebar-pins",
    "/v1/sidebar-placements",
    "/v1/storage/channel-files",
    "/v1/storage/disk",
    "/v1/storage/usage",
    "/v1/storage/user-files",
    "/v1/team/people",
    "/v1/terminals/list",
    "/v1/terminals/output",
    "/v1/usage-credits/list",
    "/v1/workflow-folders",
    "/v1/workflows/get",
    "/v1/workflows/github/catalog",
    "/v1/workflows/github/history",
    "/v1/workflows/github/options",
    "/v1/workflows/list",
    "/v1/workflows/media/catalog",
    "/v1/workflows/media/credits",
    "/v1/workflows/media/higgsfield/credits",
    "/v1/workflows/media/higgsfield/providers",
    "/v1/workflows/media/price",
    "/v1/workflows/media/providers",
    "/v1/workflows/media/service-accounts",
    "/v1/workflows/media/service-credits",
    "/v1/workflows/media/v2/catalog",
    "/v1/workflows/media/v2/price",
    "/v1/workflows/run",
    "/v1/workflows/runs",
    "/v1/workflows/step-settings",
    "/v1/workflows/version-graph",
    "/v1/workflows/versions",
];

/// `isClientUse(method, pathname)`.
pub fn is_client_use(method: &str, path: &str) -> bool {
    if matches!(method, "GET" | "HEAD" | "OPTIONS") {
        return false;
    }
    if PASSIVE_ROUTES.binary_search(&path).is_ok() {
        return false;
    }
    !passive_pattern(path)
}

/// `PASSIVE_PATTERNS`: `/v1/agents/<id>/conversation/(read|unread)` and `/v1/direct/conversations/<id>/read`.
fn passive_pattern(path: &str) -> bool {
    let one_segment = |text: &str| !text.is_empty() && !text.contains('/');
    if let Some(rest) = path.strip_prefix("/v1/agents/") {
        for tail in ["/conversation/read", "/conversation/unread"] {
            if rest.strip_suffix(tail).is_some_and(one_segment) {
                return true;
            }
        }
    }
    path.strip_prefix("/v1/direct/conversations/").and_then(|rest| rest.strip_suffix("/read")).is_some_and(one_segment)
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_millis() as u64)
}

/// `#sessionUse`: the last use of each session, with its member.
#[derive(Default)]
pub struct SessionUse {
    uses: Mutex<HashMap<String, (String, u64)>>,
}

impl SessionUse {
    /// `#recordClientUse(sessionId, memberId)`.
    pub fn record(&self, session_id: &str, member_id: &str) {
        let now = now_ms();
        let mut uses = self.uses.lock().unwrap_or_else(PoisonError::into_inner);
        uses.insert(session_id.to_string(), (member_id.to_string(), now));
        if uses.len() > SESSION_USE_LIMIT {
            uses.retain(|_, (_, at)| now.saturating_sub(*at) <= SESSION_USE_MAX_AGE_MS);
        }
    }

    /// `lastMemberUseElsewhere(memberId, sessionId)`: the newest use (ms since the epoch) of the member's other
    /// sessions.
    pub fn last_elsewhere(&self, member_id: &str, session_id: &str) -> Option<u64> {
        let uses = self.uses.lock().unwrap_or_else(PoisonError::into_inner);
        uses.iter()
            .filter(|(other, (member, _))| other.as_str() != session_id && member == member_id)
            .map(|(_, (_, at))| *at)
            .max()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_passive_routes_are_sorted_and_reads_are_no_use() {
        assert!(PASSIVE_ROUTES.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(!is_client_use("GET", "/v1/agents"));
        assert!(!is_client_use("POST", "/v1/agents/a1/conversation/read"));
        assert!(!is_client_use("POST", "/v1/direct/conversations/d1/read"));
        assert!(!is_client_use("POST", "/v1/push-notifications/registration"));
        assert!(!is_client_use("POST", "/v1/live-activity/computer"));
        assert!(!is_client_use("POST", "/v1/team/people"));
        assert!(is_client_use("POST", "/v1/agents/a1/messages"));
    }
}
