//! `agentTemplates` (`IPC_ENDPOINTS.agentTemplates`), owner CATALOG-B. Electron:
//! `src/main/ipc/agent-template-handlers.ts`. The template service is `codebot_app_catalog::templates`. The shell
//! answers `agent-templates:take-pending-link` (`features/deep_links.rs`, the one deep link slot of every kind) and
//! sends the event `agent-templates:open-link`.
//!
//! How to add a channel: `crates/tauri-shell/tools/tauri-ipc.md`, "How to add a channel".
use super::{Context, Group};
use codebot_bridge::server::Registry;

pub const GROUP: Group = Group {
    name: "agentTemplates",
    requests: &[
        "agent-templates:preview",
        "agent-templates:publish",
        "agent-templates:unpublish",
        "agent-templates:get",
        "agent-templates:install",
    ],
    remote: &[],
    events: &[],
    register,
};

fn register(registry: &mut Registry, context: &Context) {
    codebot_app_catalog::templates::register(registry, &context.services);
}
