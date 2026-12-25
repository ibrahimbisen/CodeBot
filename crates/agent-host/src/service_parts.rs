//! [`Parts`]: the state of the AgentService parts of AGENT-ATTN that are not channels of their own (the access to the
//! process redaction registry, and the state of the MCP probe and sign-ins).
//!
//! Owner: AGENT-ATTN. The host holds one ([`crate::AgentHost::parts`]).
use codebot_runtime::redaction::{self, Redactor};

pub mod mcp;
pub mod mcp_failures;
pub mod workflow_media;

/// The parts' state. Its state changes on the agent thread ([`crate::agent_thread`]); the locks are short and never
/// held across an `.await`.
#[derive(Default)]
pub struct Parts {
    /// The MCP gateway and the app's MCP sources ([`mcp`]).
    pub mcp: mcp::McpPart,
}

impl Parts {
    /// A copy of the secret registry of `@codebot/logging` (`codebot_runtime::redaction`, one per process as in
    /// Electron): a value registered after the copy is not in it.
    pub fn redactor(&self) -> Redactor {
        redaction::process_redactor()
    }

    /// `redactText(text)` with the secrets registered so far in the process.
    pub fn redact_text(&self, text: &str) -> String {
        redaction::redact_text(text)
    }

    /// `registerSecretValue(value)` for the process.
    pub fn register_secret_value(&self, value: &str) {
        redaction::register_secret_value(value, false);
    }
}
