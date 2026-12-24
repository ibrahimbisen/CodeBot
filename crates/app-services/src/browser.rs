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

/// A prepared secure input (`PreparedBrowserSecret`): what the registry needs to show the card or to fill a saved login.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentSecretPrepared {
    pub handle: String,
    /// `password`, `otp` or `authenticator`.
    pub method: String,
    pub origin: String,
    pub digits: u64,
    /// Agent code ran in this page: a saved login is not filled.
    pub agent_scripted_origin: bool,
    /// The fields take a saved login.
    pub vault_fillable: bool,
    pub with_code: bool,
}

pub struct AgentCard {
    pub number: String,
    pub security_code: String,
    pub exp_month: u32,
    pub exp_year: u32,
    pub name_on_card: String,
}

#[async_trait]
pub trait AgentCards: Send + Sync {
    fn card(&self, card_id: &str) -> Option<AgentCard>;
    fn approved(&self, card_id: &str, page: &str, frames: &[String]) -> bool;
    async fn approve(&self, card_id: &str, page: &str, frames: &[String]) -> Result<bool, ServiceError>;
}

pub type SiteMemories = Arc<dyn Fn(&str) -> Vec<Value> + Send + Sync>;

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
    pub cards: Option<Arc<dyn AgentCards>>,
    pub site_memories: Option<SiteMemories>,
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

    /// `listTabs()`: every tab of the browser, as the app lists them (`id`, `url`, `ownerAgentId`, `userControl`, ...).
    fn list_tabs(&self) -> Vec<Value> {
        Vec::new()
    }

    /// `toolCanUseTab(params, tabId)`: the chat (and agent) may use the tab.
    fn tool_can_use_tab(&self, thread_id: &str, owner_agent_id: Option<&str>, tab_id: &str) -> bool {
        false
    }

    fn tagged_tab(&self, tab_id: &str, agent_id: &str, thread_id: Option<&str>) -> Option<(String, String)> {
        None
    }

    fn unshare_thread(&self, thread_id: &str) {}

    /// `beginTakeover(tabId)`: the person takes the tab. An error is the text for the agent.
    fn begin_takeover(&self, tab_id: &str) -> Result<(), String> {
        Err("The browser tab is not available.".to_string())
    }

    /// `endTakeover(tabId, completed)`: `completed` is false when the person did not say that the work in the tab is done.
    fn end_takeover(&self, tab_id: &str, completed: bool) {}

    /// `takeoverSignInArrived(tabId)`: a sign-in came into the tab in this takeover (`None` without a browser).
    fn takeover_sign_in_arrived(&self, tab_id: &str) -> Option<bool> {
        None
    }

    /// `userControlTabFor(params)`: the tab of this call that the person controls now.
    fn user_control_tab_for(&self, tool: &str, args: &Value, thread_id: &str, owner_agent_id: Option<&str>) -> Option<String> {
        None
    }

    /// `awaitUserControlRelease(tabId)`: ends when the person gives the tab back.
    async fn await_user_control_release(&self, tab_id: &str) {}

    /// `prepareSecret(params)`: checks the fields of a secure sign-in form. Waits for the browser (the caller is a
    /// worker thread, not an async task). An error is the text for the agent.
    fn prepare_secret(&self, thread_id: &str, owner_agent_id: Option<&str>, args: &Value) -> Result<AgentSecretPrepared, Option<String>> {
        Err(Some("Secure authentication is unavailable.".to_string()))
    }

    /// `secret.cancel()`.
    fn cancel_secret(&self, handle: &str) {}

    /// `secret.submit(secret, vault, code)`: `"submitted"` or `"takeover"`. Waits for the browser. An error is the
    /// reason of the failed step, or an empty text.
    fn submit_secret(&self, handle: &str, secret: &str, vault: bool, code: Option<&str>) -> Result<String, String> {
        Err(String::new())
    }

    /// `close(tabId)`: closes one tab. A tab that is not there is not an error.
    async fn close_tab(&self, tab_id: &str) -> Result<(), ServiceError> {
        Err(ServiceError::not_ready())
    }

    /// `clearAgentSession(agentId)`: the cookies, sign-ins and site data of the agent's own browser profile go.
    async fn clear_agent_session(&self, agent_id: &str) -> Result<(), ServiceError> {
        Ok(())
    }
}

/// No browser in this process.
pub struct NoAgentBrowser;

impl AgentBrowser for NoAgentBrowser {}
