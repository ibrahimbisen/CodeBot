//! The ports of the runtime's browser router ([`codebot_runtime::tools::net::browser::router::BrowserRouter`]) on the
//! Rust host: the reads of the router's dependencies ([`HostBrowserTools`]) and the browser itself ([`AppBrowserPort`],
//! the app's [`codebot_app_services::AgentBrowser`], read at each call, so a browser installed later counts).
//!
//! Not here yet: user control waits (the browser answers a held tab itself), uploads (`BrowserUploads`), the person's
//! own Chrome and the Vault items (the attention registry answers that the Vault is not available).
use super::env::ToolEnv;
use super::host_env::HostEnv;
use crate::host::AgentHost;
use codebot_app_services::{AgentBrowserCall, StepParser};
use codebot_runtime::tools::ToolError;
use codebot_runtime::tools::net::BoxFuture;
use codebot_runtime::tools::net::browser::js::Js;
use codebot_runtime::tools::net::browser::router::{
    BrowserHostPort, BrowserToolsHost, ChannelBrowser, DynamicToolHooks, KnownAgent, TurnDelivery,
};
use codebot_runtime::tools::net::browser::schema::{
    parse_browser_step, parse_browser_tool_call_json, repair_browser_tool_input_json,
};
use serde_json::{Value, json};
use std::sync::Arc;

/// The text of uploads, which the Rust host does not have yet.
const NO_UPLOADS: &str = "File uploads are not available in the browser of this app yet.";

/// The reads of the router's dependencies, from the host's parts.
pub struct HostBrowserTools {
    host: Arc<AgentHost>,
}

impl HostBrowserTools {
    pub fn new(host: &Arc<AgentHost>) -> Self {
        Self { host: Arc::clone(host) }
    }

    fn env(&self) -> HostEnv {
        HostEnv::detached(&self.host)
    }
}

impl BrowserToolsHost for HostBrowserTools {
    fn browser_allowed(&self) -> bool {
        self.env().browser_allowed()
    }

    fn agent_for_thread(&self, thread_id: &str) -> Option<String> {
        self.env().agent_for_thread(thread_id).ok().flatten()
    }

    fn public_thread_id(&self, agent_id: &str, thread_id: &str) -> String {
        self.env().public_thread_id(agent_id, thread_id).unwrap_or_else(|_| thread_id.to_string())
    }

    fn known_agent(&self, agent_id: &str) -> Option<KnownAgent> {
        let agents = self.env().store_list().ok()?;
        let agent = agents.iter().find(|agent| agent.get("id").and_then(Value::as_str) == Some(agent_id))?;
        Some(KnownAgent {
            name: agent.get("name").and_then(Value::as_str).unwrap_or_default().to_string(),
            workspace_path: agent.get("workspacePath").and_then(Value::as_str).unwrap_or_default().to_string(),
        })
    }

    fn is_execution_thread(&self, thread_id: &str) -> bool {
        self.env().is_execution_thread(thread_id).unwrap_or(false)
    }

    fn is_person_thread(&self, agent_id: &str, thread_id: &str) -> bool {
        self.env().is_person_thread(agent_id, thread_id).unwrap_or(false)
    }

    fn messaging_link_for_thread(&self, thread_id: &str) -> bool {
        self.env().link_for_thread(thread_id).ok().flatten().is_some()
    }

    fn channel_for_thread(&self, thread_id: &str) -> Option<String> {
        self.env().channel_for_thread(thread_id).ok().flatten()
    }

    fn channel_browser(&self, channel_id: &str) -> Option<ChannelBrowser> {
        let env = self.env();
        if !env.channel_exists(channel_id).unwrap_or(false) {
            return None;
        }
        let channel = env.channel_get(channel_id).ok()?;
        let browser = channel.get("browser").filter(|browser| !browser.is_null());
        Some(match browser.and_then(|browser| browser.get("kind")).and_then(Value::as_str) {
            None | Some("members") => ChannelBrowser::Members,
            Some("member") => match browser.and_then(|browser| browser.get("agentId")).and_then(Value::as_str) {
                Some(agent) => ChannelBrowser::Member(agent.to_string()),
                None => ChannelBrowser::None,
            },
            Some(_) => ChannelBrowser::None,
        })
    }

    fn channel_agent_name(&self, agent_id: &str) -> Option<String> {
        let agents = self.env().channel_agents().ok()?;
        agents
            .iter()
            .find(|agent| agent.get("id").and_then(Value::as_str) == Some(agent_id))
            .and_then(|agent| agent.get("name").and_then(Value::as_str))
            .map(str::to_string)
    }

    fn remote_person(&self, member_id: &str) -> bool {
        self.env().remote_person(member_id).unwrap_or(false)
    }

    fn deliveries_by_turn(&self, agent_id: &str, turn_id: &str) -> Vec<TurnDelivery> {
        let contexts = self.env().find_deliveries_by_turn(agent_id, turn_id).unwrap_or_default();
        contexts
            .iter()
            .filter_map(|context| {
                let delivery = context.get("delivery")?;
                Some(TurnDelivery {
                    id: delivery.get("id")?.as_str()?.to_string(),
                    message_id: delivery.get("messageId").and_then(Value::as_str).unwrap_or_default().to_string(),
                    from_user: delivery.pointer("/sender/kind").and_then(Value::as_str) == Some("user"),
                })
            })
            .collect()
    }

    fn sender_member(&self, message_id: &str) -> Option<String> {
        let member = self.env().sender_member(message_id).ok().flatten()?;
        member.get("id").and_then(Value::as_str).map(str::to_string)
    }

    fn delivery_from_chrome(&self, delivery_id: &str) -> bool {
        self.env().delivery_from_chrome(delivery_id).unwrap_or(false)
    }

    fn has_vault_items(&self) -> bool {
        false
    }

    fn reload_vault<'a>(&'a self) -> BoxFuture<'a, Result<(), ToolError>> {
        Box::pin(async { Ok(()) })
    }
}

/// The failed result of a browser tool (`{ success: false, contentItems: [text] }`).
fn failure(text: &str) -> Value {
    json!({ "success": false, "contentItems": [{ "type": "inputText", "text": codebot_runtime::redaction::redact_text(text) }] })
}

/// The browser of the app (`BrowserHost`), through [`codebot_app_services::AppServices::browser`].
pub struct AppBrowserPort {
    host: Arc<AgentHost>,
}

impl AppBrowserPort {
    pub fn new(host: &Arc<AgentHost>) -> Self {
        Self { host: Arc::clone(host) }
    }
}

/// `parseBrowserStep` as JSON, for the `run_script` sandbox of the browser.
fn step_parser() -> StepParser {
    Arc::new(|value: &Value| parse_browser_step(&Js::from_json(value)).map(|step| step.to_json().unwrap_or(Value::Null)))
}

impl BrowserHostPort for AppBrowserPort {
    fn user_control_tab_for(&self, _params: &Value) -> Option<String> {
        None
    }

    fn await_user_control_release<'a>(&'a self, _tab_id: &'a str) -> BoxFuture<'a, Result<(), ToolError>> {
        Box::pin(async { Ok(()) })
    }

    fn handle_dynamic_tool<'a>(
        &'a self,
        params: &'a Value,
        _hooks: DynamicToolHooks,
    ) -> BoxFuture<'a, Result<Value, ToolError>> {
        Box::pin(async move {
            let text = |key: &str| params.get(key).and_then(Value::as_str).unwrap_or_default().to_string();
            let tool = text("tool");
            let arguments = repair_browser_tool_input_json(&tool, params.get("arguments").unwrap_or(&Value::Null));
            // `parseBrowserToolCall` fails inside the operation: the TS host answers its error as a failed result.
            let parsed = match parse_browser_tool_call_json(&tool, &arguments) {
                Ok(parsed) => parsed,
                Err(message) => return Ok(failure(&message)),
            };
            let call = AgentBrowserCall {
                tool,
                args: parsed.get("args").cloned().unwrap_or(Value::Null),
                thread_id: text("threadId"),
                turn_id: text("turnId"),
                owner_agent_id: params.get("ownerAgentId").and_then(Value::as_str).map(str::to_string),
                parse_step: step_parser(),
            };
            let browser = self.host.services().browser();
            match browser.handle_dynamic_tool(call).await {
                Ok(result) => Ok(result),
                Err(error) => {
                    if error.is_not_ready() {
                        tracing::warn!("A browser tool ran before the app's browser was installed.");
                    }
                    Err(ToolError::Failed(error.message))
                }
            }
        })
    }

    fn end_control(&self, thread_id: &str, turn_id: &str) {
        self.host.services().browser().end_control(thread_id, turn_id);
    }

    fn upload_files<'a>(&'a self, _agent_id: &'a str, _params: &'a Value) -> BoxFuture<'a, Result<Value, ToolError>> {
        Box::pin(async { Ok(failure(NO_UPLOADS)) })
    }
}
