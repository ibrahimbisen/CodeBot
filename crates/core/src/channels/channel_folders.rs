//! `channelFolders` (`IPC_ENDPOINTS.channelFolders`), owner WS. Electron: `src/main/ipc/channel-folder-handlers.ts` on
//! `createChannelFolders` (`src/main/channel-folders.ts`). Rust: `codebot_workspace_app::channel_folders`, with the
//! parity tests of `crates/workspace-app/tests/folder_groups.rs` (recorded from the Electron handlers).
//!
//! The channels come from the channel service (`context.services.agents()`: `get_channel`, `set_channel_folders`);
//! the folder dialog is the app's one at a time (the `FolderPicker` shared with `agentFolders`). A scoped channel for
//! another server goes to that server itself (`remote`).
//!
//! How to add a channel: `docs/rust-migration/status/tauri-ipc.md`, "How to add a channel".
use super::{Context, Group};
use codebot_bridge::server::Registry;
use codebot_workspace_app::channel_folders::{ChannelFolders, ChannelFoldersConfig};
use codebot_workspace_app::ports::FolderPicker;

pub const GROUP: Group = Group {
    name: "channelFolders",
    requests: &[
        "agent:channel-folders:list",
        "agent:channel-folders:choose",
        "agent:channel-folders:add",
        "agent:channel-folders:remove",
        "agent:channel-folders:browse",
    ],
    remote: &[
        "agent:channel-folders:list",
        "agent:channel-folders:add",
        "agent:channel-folders:remove",
        "agent:channel-folders:browse",
    ],
    events: &[],
    register,
};

/// The one channel folder service of the app.
pub fn channel_folders(context: &Context) -> std::sync::Arc<ChannelFolders> {
    context.shared(|context| {
        ChannelFolders::build(ChannelFoldersConfig {
            services: context.services.clone(),
            user_data: context.user_data.to_string_lossy().into_owned(),
            picker: context.shared(|_| FolderPicker::default()),
        })
    })
}

fn register(registry: &mut Registry, context: &Context) {
    let folders = channel_folders(context);
    codebot_workspace_app::channel_folders::register(registry, &folders);
}
