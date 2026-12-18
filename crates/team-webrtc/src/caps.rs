//! The capability names that the WebRTC transport reads (printed from the TS by `tests/ts/print-capabilities.ts`).
pub use crate::codec::{
    SKILL_LEARNING_CAPABILITY, TEAM_PROMPT_DETAIL_CAPABILITY, TEAM_UI_BLOCK_AUTO_ANSWER_CAPABILITY,
    TEAM_UI_BLOCK_LOCATION_CAPABILITY, TEAM_UI_BLOCK_VAULT_CAPABILITY,
};
pub use codebot_team::capabilities::{TEAM_CAPABILITY_BASELINE_CAPABILITY, TEAM_LONG_CAPABILITY_LISTS_CAPABILITY};

pub const AGENT_BACKGROUND_WORK_CAPABILITY: &str = "agent-background-work-v1";
pub const AGENT_ERROR_LINK_CAPABILITY: &str = "agent-error-link-v1";
pub const AGENT_PENDING_RUNTIME_CAPABILITY: &str = "agent-pending-runtime-v1";
pub const AGENT_SUBAGENT_TURNS_CAPABILITY: &str = "agent-subagent-turns-v1";
pub const AGENT_TASK_UI_BLOCKS_CAPABILITY: &str = "agent-task-ui-blocks-v1";
pub const BROWSER_SECRET_HANDOFF_CAPABILITY: &str = "browser-secret-handoff";
pub const BROWSER_SIGN_IN_CAPABILITY: &str = "browser-sign-in";
pub const BROWSER_VAULT_SKIP_CAPABILITY: &str = "browser-vault-skip-v1";
pub const CHANNEL_BROWSER_CAPABILITY: &str = "channel-browser-v1";
pub const CHANNEL_ISOLATION_CAPABILITY: &str = "channel-isolation-v1";
pub const CHANNEL_PICTURE_CAPABILITY: &str = "channel-picture-v1";
pub const GROUP_CHAT_CAPABILITY: &str = "group-chat-v1";
pub const CHANNEL_SEEN_SUBTASKS_CAPABILITY: &str = "channel-seen-subtasks-v1";
pub const CHANNEL_TASK_WAITS_CAPABILITY: &str = "channel-task-waits-v1";
pub const MCP_MANY_SERVERS_CAPABILITY: &str = "mcp-many-servers-v1";
pub const OPENCODE_CAPABILITY: &str = "opencode";
pub const PROVIDER_ACCOUNT_USAGE_DETAILS_CAPABILITY: &str = "provider-account-usage-details-v1";
pub const PROVIDER_MANY_ACCOUNTS_CAPABILITY: &str = "provider-many-accounts-v1";
pub const QUEUE_HOLD_CAPABILITY: &str = "queue-hold-v1";
pub const QUEUE_HOLD_SIGN_IN_CAPABILITY: &str = "queue-hold-sign-in-v1";
pub const ROUTINE_RESULTS_WHATSAPP_CAPABILITY: &str = "routine-results-whatsapp-v1";
pub const STORAGE_WORKFLOW_FILES_CAPABILITY: &str = "storage-workflow-files-v1";
pub const TEAM_AGENT_CREATE_MODEL_CAPABILITY: &str = "agent-create-model";
pub const TEAM_CHANNEL_ATTENTION_CAPABILITY: &str = "channel-attention-v1";
pub const TEAM_CONTEXT_USAGE_CAPABILITY: &str = "context-usage-v1";
pub const TEAM_CURSOR_CLINE_CAPABILITY: &str = "local-providers-v2";
pub const TEAM_HISTORY_EXTENT_CAPABILITY: &str = "history-extent-v1";
pub const TEAM_LOCAL_PROVIDERS_CAPABILITY: &str = "local-providers";
pub const TEAM_MEMORY_CHANGES_CAPABILITY: &str = "memory-changes-v1";
pub const TEAM_OPEN_PROVIDERS_CAPABILITY: &str = "open-providers-v1";
pub const TEAM_PI_MUSE_CAPABILITY: &str = "local-providers-v3";
pub const TEAM_PROMPT_MULTI_SELECT_CAPABILITY: &str = "prompt-multi-select-v1";
pub const TEAM_SEMANTIC_TAGS_CAPABILITY: &str = "installed-skills";
pub const TEAM_SUBAGENTS_CAPABILITY: &str = "subagents-v1";
pub const TEAM_UI_BLOCKS_CAPABILITY: &str = "ui-blocks-v1";
pub const TEAM_USAGE_GROUPS_CAPABILITY: &str = "usage-groups-v1";
pub const TEAM_USAGE_READ_FAILED_CAPABILITY: &str = "usage-read-failed-v1";
pub const TEAM_USAGE_TERTIARY_CAPABILITY: &str = "usage-tertiary-v1";
pub const TEAM_VIDEO_GENERATION_CAPABILITY: &str = "video-generation-v1";

/// `TEAM_PROTOCOL_CAPABILITY_LIMITS[protocol]`.
pub fn capability_limit(protocol: u32) -> usize {
    match protocol {
        0..=6 => 64,
        7 | 8 => 128,
        _ => 256,
    }
}

/// `TEAM_PROTOCOL_V10_ABSENT_LIMIT`.
pub const TEAM_PROTOCOL_V10_ABSENT_LIMIT: usize = 256;
