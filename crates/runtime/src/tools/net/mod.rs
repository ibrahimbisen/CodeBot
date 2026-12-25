//! The network tools of the CodeBot tool router (stream RT-NET): the `codebot` tools whose work goes over the network
//! or to a long-running service, ported from `agent/codebot-tool-router.ts` and the files it calls.
//!
//! | Tools | Module | TypeScript |
//! |---|---|---|
//! | `web_search`, `read_video` | [`web`] | `#handleCodeBotTool`, `AgentService.#searchWeb`, `#readVideo`, `video-reader.ts` |
//! | `list_mcp_servers`, `save_mcp_server`, `test_mcp_server`, `set_mcp_server_enabled`, `remove_mcp_server`, the user MCP tool call (`tool_call` on antigravity), the sign-in hints of `tool_search` | [`mcp`] | `mcp-tools.ts`, `#mcpServerTool`, `#userMcpTool`, `#keysFromPerson`, `#searchSignIns` |
//! | `send_feedback`, `withdraw_feedback` | [`feedback`] (tool), [`feedback_http`] (the account service client) | `#sendFeedback`, `#withdrawFeedback`, `#recentErrors`, `#rememberToolFailure`, `contracts/feedback.ts`, `main/feedback.ts` |
//! | `messaging_list_places`, `messaging_post`, `messaging_history`, `messaging_remember`, `messaging_forget_memory` | [`messaging`] | `MessagingThreads.outboundTool` / `.tool`, `messaging-tools.ts` |
//! | `suggest_marketplace_app` | [`marketplace`] | `#handleCodeBotTool`, `marketplaceAppStatus` |
//! | the `codebot_browser` namespace (browser, Vault and takeover tools) | [`browser`] (its own router, [`browser::router::BrowserRouter`]) | the `codebot_browser` branch of `handle`, `browser-tools.ts`, `browser-tool-input.ts`, `client-browser-tools.ts`, `browser-screenshot-file.ts` |
//! | `velm_*` (Velm boards, only while `CODEBOT_VELM` is on) | [`velm`] | the Velm block of `#handleCodeBotTool`, `velm-tool-guard.ts`, `velm-tools.ts` |
//!
//! Network work is async, and several calls run at once (a web search can take a minute while other tools answer), so
//! these handlers are not [`super::Handler`]s: they take `&self`, return a boxed future and live in a [`NetRouter`]
//! that is shared (`Arc`). The caller (the turn lifecycle, once wired) asks the [`NetRouter`] first, then the sync
//! [`super::Router`], then keeps the TypeScript path for what neither owns. Every service the tools reach (the provider
//! side session, the MCP gateway, the attention registry, the messaging service, the account service) is a port trait.
//!
//! Cancellation follows the runtime pattern: the request's [`CancellationToken`] is raced only where the TypeScript
//! races `requestAborted` (`web_search`, `read_video`, the user MCP tool call); other tools run to the end, and the
//! approvals they wait for are ended by the attention registry, as in TypeScript.

pub mod browser;
pub mod feedback;
pub mod feedback_http;
pub mod marketplace;
pub mod mcp;
pub mod messaging;
pub mod validate;
pub mod velm;
pub mod web;

use super::zod::{self, Code, Issue};
use super::{HandlerResult, ToolCall, ToolError, tool_failure};
use crate::tool_catalog::{Gate, tool_hidden};
use serde_json::{Map, Value};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use tokio_util::sync::CancellationToken;

/// A boxed, sendable future: what a port or handler returns.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub(crate) const SENDER_UNKNOWN: &str = "The sending CodeBot agent is unknown.";

fn texts() -> &'static Map<String, Value> {
    static TEXTS: OnceLock<Map<String, Value>> = OnceLock::new();
    TEXTS.get_or_init(|| {
        serde_json::from_str(include_str!("../../data/net-text.json")).expect("net-text data")
    })
}

/// `sourceText(key, values)`: the English text of the message catalog, with `{name}` placeholders filled like
/// `interpolate` does (a placeholder without a value stays as it is).
pub fn source_text(key: &str, values: &[(&str, &str)]) -> String {
    let template = texts()
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("no net text {key}"));
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let name_len = after
            .char_indices()
            .find(|(_, c)| !(c.is_ascii_alphanumeric() || *c == '_'))
            .map_or(after.len(), |(i, _)| i);
        if name_len > 0 && after[name_len..].starts_with('}') {
            let name = &after[..name_len];
            match values.iter().find(|(k, _)| *k == name) {
                Some((_, value)) => out.push_str(value),
                None => out.push_str(&rest[open..open + name_len + 2]),
            }
            rest = &after[name_len + 1..];
        } else {
            out.push('{');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// `ToolApprovalDecision`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Accept,
    Decline,
    Cancel,
}

impl Decision {
    pub fn as_str(self) -> &'static str {
        match self {
            Decision::Accept => "accept",
            Decision::Decline => "decline",
            Decision::Cancel => "cancel",
        }
    }

    pub fn parse(text: &str) -> Option<Decision> {
        match text {
            "accept" => Some(Decision::Accept),
            "decline" => Some(Decision::Decline),
            "cancel" => Some(Decision::Cancel),
            _ => None,
        }
    }
}

/// The `AgentApproval` that a tool asks the attention registry for. `kind` is always `permissions`, and `grantRoot`
/// and `permissions` are always null for these tools; `requestId` is the id of the provider request the host answers.
#[derive(Debug, Clone, PartialEq)]
pub struct Approval {
    pub agent_id: String,
    pub thread_id: String,
    pub turn_id: String,
    pub command: Option<String>,
    pub cwd: Option<String>,
    pub reason: String,
}

impl Approval {
    pub fn to_json(&self) -> Value {
        serde_json::json!({
            "agentId": self.agent_id,
            "threadId": self.thread_id,
            "turnId": self.turn_id,
            "kind": "permissions",
            "command": self.command,
            "cwd": self.cwd,
            "reason": self.reason,
            "grantRoot": null,
            "permissions": null,
        })
    }
}

/// The options of `awaitToolApproval`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ApprovalOptions {
    pub always_ask: bool,
    pub owner_only: bool,
}

/// What a handler gets for one call.
pub struct NetCtx<'a> {
    pub call: &'a ToolCall,
    /// The agent of the calling thread. Always set on the [`Route::CodeBot`] route.
    pub sender: Option<&'a str>,
    /// The provider request's token: cancelled when the provider stops waiting.
    pub cancel: &'a CancellationToken,
}

impl NetCtx<'_> {
    pub fn sender(&self) -> &str {
        self.sender.unwrap_or_default()
    }
}

/// Where the TypeScript handles a tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// Inside `#handleCodeBotTool`: the sender must be known, a failure of a correctable tool is worded for the model,
    /// and every answer that is not a success is remembered for feedback.
    CodeBot,
    /// Before `#handleCodeBotTool` (the MCP server tools): the handler answers an unknown sender itself, nothing is
    /// remembered, and an error escapes.
    Direct,
}

/// One group of network tools.
pub trait NetHandler: Send + Sync {
    fn tools(&self) -> Vec<&'static str>;
    /// Whether the handler takes a call of this tool name (its [`NetHandler::tools`] by default).
    fn claims(&self, tool: &str) -> bool {
        self.tools().contains(&tool)
    }
    fn route(&self, _tool: &str) -> Route {
        Route::CodeBot
    }
    /// Tools whose failures the router words for the model (`correctableTool`).
    fn correctable(&self, _tool: &str) -> bool {
        false
    }
    /// Tools whose arguments the TypeScript parses with `{ reportInput: true }` before a correctable failure is worded.
    fn reports_input(&self, _tool: &str) -> bool {
        false
    }
    /// Tools that the TypeScript races against `requestAborted` (no answer once the provider stopped waiting).
    fn races_abort(&self, _tool: &str) -> bool {
        false
    }
    /// `Ok(None)`: not this handler's call.
    fn handle<'a>(&'a self, ctx: NetCtx<'a>) -> BoxFuture<'a, HandlerResult>;
}

/// What the router needs from the app.
pub trait NetRouterHost: Send + Sync {
    /// `conversation.agentForThread(threadId)`.
    fn agent_for_thread(&self, thread_id: &str) -> Option<String>;
    /// The advanced-feature switches (`toolHiddenByAdvancedFeature`).
    fn gate(&self) -> Gate;
    /// `hooks.redactMcp`.
    fn redact_mcp(&self, text: &str) -> String;
    /// `#rememberToolFailure(threadId, tool, result)` (see [`feedback::ToolFailures`]).
    fn remember_tool_failure(&self, thread_id: &str, tool: &str, answer: &Value);
}

/// The result of a call.
#[derive(Debug, Clone, PartialEq)]
pub enum NetOutcome {
    /// No network handler owns the tool: ask the sync router, then the TypeScript.
    NotHandled,
    /// The answer for the provider.
    Answer(Value),
    /// A failure that escapes: the provider gets a JSON-RPC error (`-32603`) with this message.
    Error(String),
    /// The provider stopped waiting before the answer: send nothing (the TypeScript returns without a response).
    Cancelled,
}

/// The router for the network tools.
pub struct NetRouter {
    host: Arc<dyn NetRouterHost>,
    handlers: Vec<Arc<dyn NetHandler>>,
}

impl NetRouter {
    pub fn new(host: Arc<dyn NetRouterHost>, handlers: Vec<Arc<dyn NetHandler>>) -> Self {
        Self { host, handlers }
    }

    pub fn owns(&self, tool: &str) -> bool {
        self.handler(tool).is_some()
    }

    fn handler(&self, tool: &str) -> Option<&Arc<dyn NetHandler>> {
        self.handlers.iter().find(|h| h.claims(tool))
    }

    /// Run a dynamic tool call of the `codebot` namespace (`item/tool/call`, after `tool_call` was resolved).
    pub async fn call(&self, call: &ToolCall, cancel: &CancellationToken) -> NetOutcome {
        if call.namespace.as_deref() != Some("codebot") {
            return NetOutcome::NotHandled;
        }
        let Some(handler) = self.handler(&call.tool) else {
            return NetOutcome::NotHandled;
        };
        if tool_hidden(&call.tool, &self.host.gate()) {
            return NetOutcome::Answer(tool_failure(&source_text(
                "error.advanced.featureOff",
                &[],
            )));
        }
        let tool = call.tool.as_str();
        let route = handler.route(tool);
        let sender = self.host.agent_for_thread(&call.thread_id);
        if route == Route::CodeBot && sender.is_none() {
            return self.finish(
                call,
                handler.as_ref(),
                Err(ToolError::failed(SENDER_UNKNOWN)),
            );
        }
        let ctx = NetCtx {
            call,
            sender: sender.as_deref(),
            cancel,
        };
        let run = handler.handle(ctx);
        let result = if handler.races_abort(tool) {
            if cancel.is_cancelled() {
                return NetOutcome::Cancelled;
            }
            tokio::select! {
                biased;
                () = cancel.cancelled() => return NetOutcome::Cancelled,
                result = run => result,
            }
        } else {
            run.await
        };
        if route == Route::Direct {
            // `#mcpServerTool` answers only while the provider still waits.
            if cancel.is_cancelled() {
                return NetOutcome::Cancelled;
            }
            return match result {
                Ok(None) => NetOutcome::NotHandled,
                Ok(Some(answer)) => NetOutcome::Answer(answer),
                Err(error) => NetOutcome::Error(error.display_text()),
            };
        }
        self.finish(call, handler.as_ref(), result)
    }

    fn finish(
        &self,
        call: &ToolCall,
        handler: &dyn NetHandler,
        result: HandlerResult,
    ) -> NetOutcome {
        match result {
            Ok(None) => NetOutcome::NotHandled,
            Ok(Some(answer)) => {
                if answer.get("success").and_then(Value::as_bool) != Some(true) {
                    self.host
                        .remember_tool_failure(&call.thread_id, &call.tool, &answer);
                }
                NetOutcome::Answer(answer)
            }
            Err(error) if handler.correctable(&call.tool) => {
                let message = self.host.redact_mcp(&agent_tool_error_message(
                    &error,
                    handler.reports_input(&call.tool),
                ));
                let answer = tool_failure(&message);
                self.host
                    .remember_tool_failure(&call.thread_id, &call.tool, &answer);
                NetOutcome::Answer(answer)
            }
            Err(error) => NetOutcome::Error(error.display_text()),
        }
    }
}

/// `profileAgentToolErrorMessage(tool, error)` for the network tools (none has a field list of its own).
pub fn agent_tool_error_message(error: &ToolError, report_input: bool) -> String {
    match error {
        ToolError::Failed(message) | ToolError::Other(message) => message.clone(),
        ToolError::Invalid(issues) => profile_tool_error_message(issues, report_input),
    }
}

/// `profileToolErrorMessage(error)`. `report_input` is true when the schema was parsed with `{ reportInput: true }`: zod
/// then puts `input` into its issues, and a string that is too long gets the "must have at most N characters; received
/// M" wording (M is the UTF-16 length, as JavaScript counts it).
pub fn profile_tool_error_message(issues: &[Issue], report_input: bool) -> String {
    if !report_input {
        return zod::profile_tool_error_message(issues);
    }
    let details: Vec<String> = issues
        .iter()
        .map(|issue| {
            if issue.code == Code::UnrecognizedKeys {
                return issue.unsupported_fields();
            }
            let field = match issue.path_text() {
                p if p.is_empty() => "arguments".to_string(),
                p => p,
            };
            match issue.string_too_big {
                Some((maximum, length)) => format!(
                    "{field} must have at most {maximum} characters; received {length}. Shorten it and retry."
                ),
                None => format!("{field}: {}", issue.message),
            }
        })
        .collect();
    format!("{} Correct the arguments and retry.", details.join(" "))
}

/// `params.arguments ?? {}`.
pub(crate) fn args_or_empty(call: &ToolCall) -> Value {
    match &call.arguments {
        None | Some(Value::Null) => Value::Object(Map::new()),
        Some(value) => value.clone(),
    }
}

/// `JSON.stringify` of a value, as the tool texts carry it.
pub(crate) fn json_text(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_default()
}
