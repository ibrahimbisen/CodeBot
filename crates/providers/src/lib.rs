//! codebot-providers: Rust clients for provider CLIs (WP3).
//!
//! - [`rpc`]: newline-delimited JSON-RPC peer over any async reader/writer.
//! - [`process`]: CLI spawn targets (Windows launcher scripts), environment, supervision, tree kill.
//! - [`codex`]: client for `codex app-server`.
//! - [`pipe`]: raw line pipe to a CLI process (the app keeps the ACP facade).
//! - [`acp`]: Agent Client Protocol client (stdio JSON-RPC).
//! - [`releases`]: runtime release digest verification and the version blocklist.

pub mod acp;
pub mod acp_background;
pub mod acp_callbacks;
pub mod acp_config;
pub mod acp_context;
pub mod acp_facade;
pub mod acp_failure;
pub mod acp_flavor;
pub mod acp_gemini;
pub mod acp_history;
pub mod acp_mcp;
pub mod acp_opencode;
pub mod acp_prompt;
pub mod acp_sign_in;
pub mod acp_slash;
pub mod acp_steering;
pub mod acp_subagents;
pub mod acp_turn;
pub mod antigravity_usage;
pub mod cli_env;
pub mod cline_models;
pub mod codex;
pub mod cursor_usage;
pub mod grok_account;
pub mod grok_media;
pub mod kimi;
pub mod models;
pub mod opencode_config;
pub mod opencode_remote;
pub mod opencode_server;
pub mod opencode_usage;
pub mod pi;
pub mod pipe;
pub mod process;
pub mod releases;
pub mod rpc;
pub mod usage_groups;
pub mod usage_http;
pub mod v8_json;
