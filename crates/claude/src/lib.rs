//! codebot-claude: drives the `claude` CLI over stream-json with the control protocol (no Node SDK).
//! See 69bec9a41:docs/rust-migration/claude-control-protocol.md.
pub mod agent;
pub mod agent_env;
pub mod client;
pub mod cloud_config;
pub mod history;
pub mod history_scan;
pub mod host;
pub mod launch;
pub mod container;
pub mod lock;
pub mod mcp;
pub mod normalize;
pub mod process;
pub mod protocol;
pub mod replay;
pub mod scenarios;
pub mod sessions;
pub mod slash;
pub mod spawn_plan;
pub mod trace;
pub mod user_mcp;

pub use client::{
    CanUseToolRequest, ClaudeSession, ControlCall, Event, Handler, HookRegistration, LaunchOptions, PermissionDecision,
};
pub use protocol::{Inbound, ProtocolError};
