//! `skills` (`IPC_ENDPOINTS.skills`), owner CATALOG. Electron: `src/main/ipc/skill-handlers.ts`. The service
//! (`SkillMarketplaceService` with its local library and GitHub source) and the handlers are in
//! `codebot_app_catalog::skills`.
//!
//! The app has one skill service: the group installs it as `services.skills()`, which the marketplace, the agent
//! templates, the agent import and `agentAdmin` call.
//!
//! How to add a channel: `crates/tauri-shell/tools/tauri-ipc.md`, "How to add a channel".
use super::{Context, Group};
use codebot_app_catalog::skills::{self, Skills, SkillsOptions};
use codebot_bridge::server::Registry;
use std::sync::Arc;

pub const GROUP: Group = Group {
    name: "skills",
    requests: skills::METHODS,
    remote: &[],
    events: &[],
    register,
};

/// The app's skill service (`skills` of application-services.ts), made once.
pub fn skill_service(context: &Context) -> Skills {
    struct Shared(Skills);
    context
        .shared::<Shared>(|context| Shared(Skills::new(SkillsOptions::app(&context.user_data, context.services.clone()))))
        .0
        .clone()
}

fn register(registry: &mut Registry, context: &Context) {
    let service = skill_service(context);
    context.services.install_skills(Arc::new(service.clone()));
    skills::register(registry, &service);
}
