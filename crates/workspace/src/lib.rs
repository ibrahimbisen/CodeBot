//! codebot-workspace: leaf domain services (plan section 3, row S5a).
//!
//! - `files`, `paths`, `text`, `kinds`: the file explorer (`explorer:*` endpoints).
//! - `git`: git status, log, commit files and diff by running `git` like the TypeScript code.
//! - `watch`: file watching with `notify` (`explorer:watch`, `explorer:changed` events).
//! - `file_map`: the project file map (`.claude/docs/file-map.md`).
//! - `local_server`: registry file, child process protocol, restart rule and port helpers of local servers.
//! - `children`: the processes of local servers that the TypeScript `LocalServers` starts through Rust.
//! - `channel_folders`: the channel folders of each agent (`ChannelStore.memberFolders`), for the explorer scope.
//! - `checkpoints`: file checkpoints of an agent's project folder under hidden Git refs.
//! - `handlers`: registers all endpoints in a `codebot_bridge::server::Registry`.
pub mod channel_folders;
pub mod checkpoints;
pub mod children;
pub mod desktop;
pub mod error;
pub mod file_map;
pub mod files;
pub mod git;
pub mod handlers;
pub mod kinds;
pub mod limits;
pub mod local_server;
pub mod paths;
#[cfg(all(test, unix))]
#[path = "../../bridge/tests/support/executable.rs"]
mod test_executable;
pub mod text;
pub mod watch;

pub use handlers::{Workspace, WorkspaceConfig, register};
