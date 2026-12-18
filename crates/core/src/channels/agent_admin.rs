//! `agentAdmin` (`IPC_ENDPOINTS.agentAdmin`), owner PREFS. Electron: `src/main/ipc/agent-admin-handlers.ts`.
//! The handlers and stores are in `crate::prefs`.
//!
//! How to add a channel: `crates/tauri-shell/tools/tauri-ipc.md`, "How to add a channel".
use super::{Context, Group};
use codebot_bridge::server::Registry;

pub const GROUP: Group = Group {
    name: "agentAdmin",
    requests: &[
        "agent:admin:get-host-settings",
        "agent:admin:update-host-settings",
        "agent:admin:get-backup-models",
        "agent:admin:update-backup-models",
        "agent:admin:get-new-chat",
        "agent:admin:update-new-chat",
        "agent:admin:get-plan-card",
        "agent:admin:update-plan-card",
        "agent:admin:get-builtin-memory",
        "agent:admin:update-builtin-memory",
        "agent:admin:get-fast-mode",
        "agent:admin:update-fast-mode",
        "agent:admin:get-agent-defaults",
        "agent:admin:update-agent-defaults",
        "agent:admin:set-agent-default-choice",
        "agent:admin:list-browser-profiles",
        "agent:admin:create-browser-profile",
        "agent:admin:edit-browser-profile",
        "agent:admin:clear-browser-data",
        "agent:admin:delete-browser-profile",
        "agent:admin:get-browser-profile",
        "agent:admin:update-browser-profile",
        "agent:admin:list-browser-proxies",
        "agent:admin:save-browser-proxy",
        "agent:admin:delete-browser-proxy",
        "agent:admin:set-browser-profile-proxy",
        "agent:admin:list-browser-tab-profiles",
        "agent:admin:get-browser-computer-sharing",
        "agent:admin:set-browser-computer-sharing",
        "agent:admin:get-settings",
        "agent:admin:update-settings",
        "agent:admin:list-skills",
        "agent:admin:install-skill",
        "agent:admin:uninstall-skill",
        "agent:admin:set-skill-enabled",
        "agent:admin:read-github-skills",
        "agent:admin:add-marketplace-agent",
        "agent:admin:add-template-agent",
        "agent:admin:preview-template",
        "agent:admin:publish-template",
        "agent:admin:unpublish-template",
    ],
    // The channels whose Electron handler routes another server (`remote` branch, `crate::prefs::remote`).
    remote: crate::prefs::remote::AGENT_ADMIN,
    // The approval listener of src/main/index.ts (`app:approval-automation`) after `update-settings` changed a grant.
    events: &["app:approval-automation"],
    register,
};

fn register(registry: &mut Registry, context: &Context) {
    crate::prefs::register(registry, &crate::prefs::Prefs::shared(context), GROUP.requests);
}
