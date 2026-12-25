//! The router: the part of `CodeBotToolRouter` that picks a handler for a `codebot` tool call and words a failure.
//!
//! Order of the TypeScript chain (`#handleCodeBotTool`) that matters for the ported tools: the local skill tools come
//! first (they have their own error report), then the sidebar tools, the memory tools (with their off switch), the
//! data tools. [`Router::new`] takes the handlers in that order; a caller that adds a tool group puts its handler
//! where the TypeScript has the group.

use super::zod;
use super::{HandlerResult, ToolCall, ToolError, failure_text, tool_failure};
use crate::tool_catalog::{Gate, tool_hidden};
use serde_json::Value;

const FEATURE_OFF: &str = "This tool is not available because the feature is off. The user can turn it on in Settings > Advanced features.";
const SENDER_UNKNOWN: &str = "The sending CodeBot agent is unknown.";

/// What the router resolves for a handler before it runs.
pub struct Ctx<'a> {
    pub sender_agent_id: &'a str,
    /// `redactMcp`.
    pub redact: &'a dyn Fn(&str) -> String,
    /// `redactMcpForAgent`.
    pub redact_for_agent: &'a dyn Fn(&str) -> String,
    /// `redactText` of `@codebot/logging` (the skill tools use it).
    pub redact_text: &'a dyn Fn(&str) -> String,
}

/// One group of tools.
pub trait Handler {
    /// The tools this handler may answer (the router skips the sender check for any other tool).
    fn tools(&self) -> Vec<String>;
    /// `Ok(None)` when the call is not for this handler (the next handler tries it).
    fn handle(&mut self, call: &ToolCall, ctx: &Ctx<'_>) -> HandlerResult;
}

/// What the router needs from the app.
pub trait RouterHost {
    /// `conversation.agentForThread(threadId)`.
    fn agent_for_thread(&mut self, thread_id: &str) -> Option<String>;
    /// The advanced-feature switches and the browser switch (`toolHiddenByAdvancedFeature`).
    fn gate(&self) -> Gate;
    fn redact_mcp(&self, text: &str) -> String;
    fn redact_mcp_for_agent(&self, text: &str) -> String;
    fn redact_text(&self, text: &str) -> String;
    /// `#rememberToolFailure(threadId, tool, result)`: called for an answer that is not a success.
    fn remember_tool_failure(&mut self, _thread_id: &str, _tool: &str, _answer: &Value) {}
}

/// The result of a call.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// No handler knows the tool: the caller keeps its own path.
    NotHandled,
    /// The answer for the provider.
    Answer(Value),
    /// A failure that the TypeScript lets escape: the provider gets a JSON-RPC error with this message.
    Error(String),
}

pub struct Router<H: RouterHost> {
    host: H,
    handlers: Vec<Box<dyn Handler>>,
}

/// Tools whose failures are worded for the model (`correctableTool` in the TypeScript, for the ported tools).
/// Other tools let the error escape.
pub fn correctable(tool: &str) -> bool {
    SIDEBAR_TOOLS.contains(&tool)
}

const SIDEBAR_TOOLS: [&str; 5] = [
    "list_sections",
    "create_section",
    "rename_section",
    "delete_section",
    "assign_agent_section",
];

/// `profileAgentToolErrorMessage(tool, error)` for the tools that have no field list of their own.
pub fn agent_tool_error_message(error: &ToolError) -> String {
    match error {
        ToolError::Failed(message) | ToolError::Other(message) => message.clone(),
        ToolError::Invalid(issues) => zod::profile_tool_error_message(issues),
    }
}

impl<H: RouterHost> Router<H> {
    pub fn new(host: H, handlers: Vec<Box<dyn Handler>>) -> Self {
        Self { host, handlers }
    }

    pub fn host(&mut self) -> &mut H {
        &mut self.host
    }

    /// Does any handler own this tool?
    pub fn owns(&self, tool: &str) -> bool {
        self.handlers
            .iter()
            .any(|h| h.tools().iter().any(|t| t == tool))
    }

    /// Run a `codebot` tool call.
    pub fn call(&mut self, call: &ToolCall) -> Outcome {
        if !self.owns(&call.tool) {
            return Outcome::NotHandled;
        }
        if call.namespace.as_deref() == Some("codebot")
            && tool_hidden(&call.tool, &self.host.gate())
        {
            return Outcome::Answer(tool_failure(FEATURE_OFF));
        }
        let Some(sender) = self.host.agent_for_thread(&call.thread_id) else {
            // `#handleCodeBotTool` throws; like any thrown error, the TypeScript words it for a correctable tool and
            // lets it escape for the others (the same rule as `NetRouter`).
            return self.finish(call, Err(ToolError::failed(SENDER_UNKNOWN)));
        };
        let redact_mcp = |text: &str| self.host.redact_mcp(text);
        let redact_for_agent = |text: &str| self.host.redact_mcp_for_agent(text);
        let redact_text = |text: &str| self.host.redact_text(text);
        let ctx = Ctx {
            sender_agent_id: &sender,
            redact: &redact_mcp,
            redact_for_agent: &redact_for_agent,
            redact_text: &redact_text,
        };
        let mut result: HandlerResult = Ok(None);
        for handler in &mut self.handlers {
            result = handler.handle(call, &ctx);
            if !matches!(result, Ok(None)) {
                break;
            }
        }
        self.finish(call, result)
    }

    /// The answer of a handler result: a failure is remembered; an error of a correctable tool is worded for the model.
    fn finish(&mut self, call: &ToolCall, result: HandlerResult) -> Outcome {
        match result {
            Ok(None) => Outcome::NotHandled,
            Ok(Some(answer)) => {
                if answer.get("success").and_then(Value::as_bool) != Some(true) {
                    self.host
                        .remember_tool_failure(&call.thread_id, &call.tool, &answer);
                }
                Outcome::Answer(answer)
            }
            Err(error) if correctable(&call.tool) => {
                let message = self.host.redact_mcp(&agent_tool_error_message(&error));
                let answer = tool_failure(&message);
                self.host
                    .remember_tool_failure(&call.thread_id, &call.tool, &answer);
                Outcome::Answer(answer)
            }
            Err(error) => Outcome::Error(error.display_text()),
        }
    }
}

/// `{ success: false, contentItems: [text] }` with the redacted text of an error (the skill tools' `reportFailure`).
pub fn redacted_failure(text: &str, redact: &dyn Fn(&str) -> String) -> Value {
    failure_text(&redact(text))
}
