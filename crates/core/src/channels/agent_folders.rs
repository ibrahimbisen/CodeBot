//! `agentFolders` (`IPC_ENDPOINTS.agentFolders`), owner WS. Electron: `src/main/ipc/agent-folder-handlers.ts` on
//! `createAgentFolders` (`src/main/agent-folders.ts`). Rust: `codebot_workspace_app::agent_folders`, with the parity
//! tests of `crates/workspace-app/tests/folder_groups.rs` (recorded from the Electron handlers).
//!
//! The service reads the agents from `context.services.agents()`, the channel folders of an agent from the app
//! database, the agents' projects from the shared `ProjectContexts` (the projects set their source there) and opens
//! the folder dialog through `context.services.shell()`, one dialog at a time with the other folder choices of the app
//! (the shared `FolderPicker`). A scoped channel for another server goes to that server itself (`remote`).
//!
//! How to add a channel: `docs/rust-migration/status/tauri-ipc.md`, "How to add a channel".
use super::{Context, Group};
use codebot_app_services::ServiceError;
use codebot_bridge::protocol::RpcError;
use codebot_bridge::server::Registry;
use codebot_workspace_app::agent_folders::{AgentFolders, AgentFoldersConfig};
use codebot_workspace_app::ports::{FolderPicker, MemberFolders, ProjectContexts};
use serde_json::json;
use std::sync::Arc;

pub const GROUP: Group = Group {
    name: "agentFolders",
    requests: &[
        "agent:folders:list",
        "agent:folders:choose",
        "agent:folders:add",
        "agent:folders:remove",
        "agent:folders:exclusions:choose",
        "agent:folders:exclusions:add",
        "agent:folders:exclusions:remove",
        "agent:folders:browse",
        "agent:folders:create",
    ],
    remote: &[
        "agent:folders:list",
        "agent:folders:add",
        "agent:folders:remove",
        "agent:folders:exclusions:add",
        "agent:folders:exclusions:remove",
        "agent:folders:browse",
        "agent:folders:create",
    ],
    events: &[],
    register,
};

/// The one agent folder service of the app.
pub fn agent_folders(context: &Context) -> Arc<AgentFolders> {
    context.shared(|context| AgentFolders::build(config(context)))
}

fn register(registry: &mut Registry, context: &Context) {
    let folders = agent_folders(context);
    codebot_workspace_app::agent_folders::register(registry, &folders);
    install_remote_explorer(context);
}

/// The explorer's branch for another server (review RP-013): the scoped `explorer:*` calls whose `serverId` is not
/// `local` go to that server's team API (`codebot_workspace_app::explorer_remote`). The explorer has no group module
/// (its channels are in `domain_endpoints::RENDERER_METHODS`), so the folder group of the same owner installs it on the
/// core's workspace. The shell lets such a call through when `routes_remote` names the channel.
fn install_remote_explorer(context: &Context) {
    let services = context.services.clone();
    context.core.workspace.set_remote_explorer(Arc::new(move |method, params| {
        let services = services.clone();
        Box::pin(async move {
            codebot_workspace_app::explorer_remote::call(&services, &method, &params).await.map_err(RpcError::from)
        })
    }));
}

fn config(context: &Context) -> AgentFoldersConfig {
    let mut config = AgentFoldersConfig::new(context.services.clone(), context.user_data.to_string_lossy());
    config.member_folders = member_folders(context);
    config.projects = context.shared(|_| ProjectContexts::default());
    config.picker = context.shared(|_| FolderPicker::default());
    config
}

/// `ChannelStore.memberFolders(agentId)` (`setChannelFolderSource` of `channel-service.ts`): the folders of the
/// channels that the agent is a member of, read from the app database.
fn member_folders(context: &Context) -> MemberFolders {
    let db = Arc::clone(&context.db);
    Arc::new(move |agent_id| {
        db.call("db:init", &json!({})).map_err(|error| ServiceError::new(error.message))?;
        let read = db.with_db(|db| codebot_workspace::channel_folders::channel_member_folders(db.connection()));
        let mut folders = read
            .ok_or_else(|| ServiceError::new("The database is not open."))?
            .map_err(|error| ServiceError::new(error.to_string()))?;
        Ok(folders.remove(agent_id).unwrap_or_default())
    })
}
