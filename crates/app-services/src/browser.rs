//! The agents' browser of this app (`BrowserHost.handleDynamicTool` of `src/backend/browser-host.ts`), as the agent
//! service's browser tools use it.
//!
//! Owner: the app shell (`crates/tauri-shell/src/browser.rs`, over `codebot_browser::app::BrowserApp`). The agent
//! host (`crates/agent-host`, the `codebot_browser` namespace) reads it at each tool call. Not ready (no browser in
//! this process, for example the local server child): every tool call fails with [`ServiceError::not_ready`].
use crate::ServiceError;
use async_trait::async_trait;
use serde_json::Value;
use std::sync::Arc;

/// `parseBrowserStep(value)` of the tool schemas: a `run_script` step, or the text of the error. The caller gives it,
/// because the tool schemas live in the agent runtime.
pub type StepParser = Arc<dyn Fn(&Value) -> Result<Value, String> + Send + Sync>;

/// One browser tool call of an agent.
#[derive(Clone)]
pub struct AgentBrowserCall {
    /// The tool name (`open`, `snapshot`, `run_script`, ...).
    pub tool: String,
    /// The arguments, already checked with the tool schema (`parseBrowserToolCall(...).args`).
    pub args: Value,
    /// `params.threadId`: the thread that owns the tabs of the call.
    pub thread_id: String,
    /// `params.turnId`.
    pub turn_id: String,
    /// `params.ownerAgentId`.
    pub owner_agent_id: Option<String>,
    pub parse_step: StepParser,
}

#[async_trait]
#[allow(unused_variables)]
pub trait AgentBrowser: Send + Sync {
    /// `handleDynamicTool(params)`: the `DynamicToolResult` (`{ success, contentItems }`). A failure of the browser
    /// operation is a result with `success: false`, as in the TS host.
    async fn handle_dynamic_tool(&self, call: AgentBrowserCall) -> Result<Value, ServiceError> {
        Err(ServiceError::not_ready())
    }

    /// `endControl(threadId, turnId)`: the turn stopped; its browser control ends.
    fn end_control(&self, thread_id: &str, turn_id: &str) {}
}

/// No browser in this process.
pub struct NoAgentBrowser;

impl AgentBrowser for NoAgentBrowser {}
