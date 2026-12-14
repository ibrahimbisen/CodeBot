//! The agents' browser tools (`codebot_browser` namespace of the agent host) on the browser service of this app:
//! [`AgentBrowser`] of the app services, installed at the start of the browser. Each call runs as its own task on the
//! app's runtime, as the renderer's browser calls do (see [`super::call`]).
use std::sync::Arc;

use async_trait::async_trait;
use codebot_app_services::{AgentBrowser, AgentBrowserCall, ServiceError};
use codebot_browser::app::agent::AgentToolCall;
use serde_json::Value;

use super::Browser;

pub(super) struct AgentPort(pub(super) Arc<Browser>);

#[async_trait]
impl AgentBrowser for AgentPort {
    async fn handle_dynamic_tool(&self, call: AgentBrowserCall) -> Result<Value, ServiceError> {
        let browser = Arc::clone(&self.0);
        let call = AgentToolCall {
            tool: call.tool,
            args: call.args,
            thread_id: call.thread_id,
            turn_id: call.turn_id,
            owner_agent_id: call.owner_agent_id,
            parse_step: call.parse_step,
        };
        let task = tauri::async_runtime::spawn(async move { browser.service().await.handle_agent_tool(call).await });
        task.await.map_err(|error| ServiceError::new(error.to_string()))
    }

    fn end_control(&self, thread_id: &str, turn_id: &str) {
        if let Some(service) = self.0.service.get() {
            service.end_agent_control(thread_id, turn_id);
        }
    }
}
