//! The app's tool namespaces as in-process MCP servers of the CLI: TS `#createCodeBotServers` and `#callDynamicTool`.
//!
//! thread/start and thread/resume carry `dynamicTools` (the `codebot` namespace with `tool_search`, `tool_describe`,
//! `tool_call` and the direct tools, and `codebot_browser` when the browser is on). Each namespace becomes an SDK MCP
//! server (`sdkMcpServers` and their manifests in the initialize request). A `tools/call` of the CLI comes as an
//! `mcp_message` control request; it goes to the app as an `item/tool/call` server request, and the app's
//! `{ contentItems, success }` answer goes back as an MCP `CallToolResult`.
use super::options::{CLAUDE_TERMINAL_CHANNEL_TOOLS, CLAUDE_TERMINAL_NO_UPDATE_TOOL, ThreadConfig};
use super::{AgentEvent, Inner, new_uuid};
use crate::mcp::{SdkMcpServer, ToolDef, ToolHandler};
use async_trait::async_trait;
use codebot_runtime::tool_catalog::{Gate, with_channel_tools};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use tokio::sync::oneshot;

type Answer = Result<Value, (i64, String)>;

/// The open `item/tool/call` requests: request id to the waiting call, and the CLI control id to the request id.
#[derive(Default)]
pub(crate) struct Pending {
    waiting: Mutex<HashMap<String, oneshot::Sender<Answer>>>,
    by_control: Mutex<HashMap<String, String>>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

/// The namespaces of the thread with their tools. A channel thread also gets the terminal channel tools.
fn namespaces(config: &ThreadConfig) -> Vec<(String, Vec<ToolDef>)> {
    let listed: Vec<Value> = config
        .dynamic_tools
        .iter()
        .filter(|ns| {
            text(ns, "type") == "namespace"
                && !text(ns, "name").is_empty()
                && ns.get("tools").is_some_and(Value::is_array)
        })
        .cloned()
        .collect();
    let all = if config.channel_tools {
        with_channel_tools(&listed, &Gate::default())
    } else {
        listed.clone()
    };
    all.iter()
        .map(|ns| {
            let name = text(ns, "name").to_string();
            let before: Vec<String> = listed
                .iter()
                .filter(|old| text(old, "name") == name)
                .flat_map(|old| old["tools"].as_array().cloned().unwrap_or_default())
                .map(|tool| text(&tool, "name").to_string())
                .collect();
            let tools = ns["tools"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .iter()
                .filter(|tool| {
                    let tool_name = text(tool, "name");
                    // `claudeCodeBotTools`: no `ask_user` (Claude asks with AskUserQuestion); of the added channel
                    // tools only the terminal ones.
                    !tool_name.is_empty()
                        && tool_name != "ask_user"
                        && (before.iter().any(|known| known == tool_name)
                            || CLAUDE_TERMINAL_CHANNEL_TOOLS
                                .contains(&format!("mcp__{name}__{tool_name}").as_str()))
                })
                .map(|tool| ToolDef {
                    name: text(tool, "name").to_string(),
                    description: text(tool, "description").to_string(),
                    input_schema: tool
                        .get("inputSchema")
                        .filter(|schema| schema.is_object())
                        .cloned()
                        .unwrap_or_else(|| json!({"type": "object"})),
                })
                .collect();
            (name, tools)
        })
        .collect()
}

struct NoCall;

#[async_trait]
impl ToolHandler for NoCall {
    async fn call(&self, _tool: &str, _arguments: Value) -> Result<Value, String> {
        Err("The tool server is not open.".into())
    }
}

fn server(name: String, tools: Vec<ToolDef>, handler: Arc<dyn ToolHandler>) -> SdkMcpServer {
    SdkMcpServer {
        name,
        version: "0.1.0".into(),
        tools,
        handler,
    }
}

/// `sdkMcpServers` with their manifests for the initialize request.
pub(crate) fn manifests(config: &ThreadConfig) -> Vec<(String, Value)> {
    if config.profile_generation {
        return Vec::new();
    }
    namespaces(config)
        .into_iter()
        .map(|(name, tools)| {
            let server = server(name.clone(), tools, Arc::new(NoCall));
            (name, server.manifest())
        })
        .collect()
}

struct Forward {
    inner: Arc<Inner>,
    thread_id: String,
    namespace: String,
    control_id: String,
}

/// `dynamicContent(item)`.
fn dynamic_content(item: &Value) -> Option<Value> {
    match text(item, "type") {
        "inputText" => item
            .get("text")
            .and_then(Value::as_str)
            .map(|text| json!({"type": "text", "text": text})),
        "inputImage" => {
            let url = item.get("imageUrl").and_then(Value::as_str)?;
            let rest = url.strip_prefix("data:")?;
            let (mime, data) = rest.split_once(";base64,")?;
            Some(json!({"type": "image", "mimeType": mime, "data": data}))
        }
        _ => None,
    }
}

/// `terminalToolRefusal(namespace, name, content)`.
fn terminal_refusal(namespace: &str, tool: &str, content: &[Value]) -> bool {
    let qualified = format!("mcp__{namespace}__{tool}");
    if namespace != "codebot"
        || !(qualified == CLAUDE_TERMINAL_NO_UPDATE_TOOL
            || CLAUDE_TERMINAL_CHANNEL_TOOLS.contains(&qualified.as_str()))
    {
        return false;
    }
    let Some(first) = content.first().filter(|item| text(item, "type") == "text") else {
        return false;
    };
    let Ok(value) = serde_json::from_str::<Value>(text(first, "text")) else {
        return false;
    };
    if !value.is_object() {
        return false;
    }
    if qualified == CLAUDE_TERMINAL_NO_UPDATE_TOOL {
        value.get("status") != Some(&json!("quiet"))
    } else {
        value.get("accepted") == Some(&json!(false))
    }
}

#[async_trait]
impl ToolHandler for Forward {
    async fn call(&self, tool: &str, arguments: Value) -> Result<Value, String> {
        let id = new_uuid();
        let (sender, receiver) = oneshot::channel();
        let turn_id = {
            let state = self.inner.lock();
            state
                .threads
                .get(&self.thread_id)
                .and_then(|rt| rt.active_turn.as_ref())
                .map(|turn| turn.id.clone())
        }
        .unwrap_or_else(new_uuid);
        lock(&self.inner.server_requests.waiting).insert(id.clone(), sender);
        lock(&self.inner.server_requests.by_control).insert(self.control_id.clone(), id.clone());
        let params = json!({
            "threadId": self.thread_id,
            "turnId": turn_id,
            "callId": new_uuid(),
            "namespace": self.namespace,
            "tool": tool,
            "arguments": arguments,
        });
        let _ = self.inner.emitter.0.send(AgentEvent::Request {
            id: id.clone(),
            method: "item/tool/call".into(),
            params,
        });
        let answer = receiver.await;
        lock(&self.inner.server_requests.by_control).remove(&self.control_id);
        match answer {
            Ok(Ok(result)) => {
                let Some(record) = result.as_object() else {
                    let shown = match &result {
                        Value::String(text) => text.clone(),
                        other => other.to_string(),
                    };
                    return Ok(json!({"content": [{"type": "text", "text": shown}]}));
                };
                let content: Vec<Value> = record
                    .get("contentItems")
                    .and_then(Value::as_array)
                    .map(|items| items.iter().filter_map(dynamic_content).collect())
                    .unwrap_or_default();
                let failed = record.get("success") == Some(&Value::Bool(false))
                    || terminal_refusal(&self.namespace, tool, &content);
                Ok(json!({"content": content, "isError": failed}))
            }
            Ok(Err((_, message))) => Err(message),
            Err(_) => Err("The tool call stopped before the app answered.".into()),
        }
    }
}

/// An `mcp_message` of the CLI for one of the thread's servers.
pub(crate) async fn handle(
    inner: &Arc<Inner>,
    thread_id: &str,
    config: &ThreadConfig,
    control_id: &str,
    server_name: &str,
    message: &Value,
) -> Result<Value, String> {
    let Some((name, tools)) = namespaces(config)
        .into_iter()
        .find(|(name, _)| name == server_name)
    else {
        return Err(format!("unknown sdk MCP server {server_name}"));
    };
    let handler = Arc::new(Forward {
        inner: inner.clone(),
        thread_id: thread_id.to_string(),
        namespace: name.clone(),
        control_id: control_id.to_string(),
    });
    Ok(server(name, tools, handler).handle(message).await)
}

/// A server request of the thread to the app (an approval), which the CLI's control request `control_id` waits for.
/// The request is cancelled when the CLI stops waiting ([`cancel`]).
pub(crate) async fn ask_app(inner: &Arc<Inner>, control_id: &str, method: &str, params: Value) -> Answer {
    let id = new_uuid();
    let (sender, receiver) = oneshot::channel();
    lock(&inner.server_requests.waiting).insert(id.clone(), sender);
    lock(&inner.server_requests.by_control).insert(control_id.to_string(), id.clone());
    let _ = inner.emitter.0.send(AgentEvent::Request { id, method: method.to_string(), params });
    let answer = receiver.await;
    lock(&inner.server_requests.by_control).remove(control_id);
    answer.unwrap_or_else(|_| Err((-32000, "The request stopped before the app answered.".into())))
}

pub(crate) async fn ask_user(inner: &Arc<Inner>, thread_id: &str, control_id: &str, item_id: String, questions: Value) -> Option<Value> {
    let id = new_uuid();
    let (sender, receiver) = oneshot::channel();
    let turn_id = {
        let state = inner.lock();
        state.threads.get(thread_id).and_then(|rt| rt.active_turn.as_ref()).map(|turn| turn.id.clone())
    }
    .unwrap_or_else(new_uuid);
    lock(&inner.server_requests.waiting).insert(id.clone(), sender);
    lock(&inner.server_requests.by_control).insert(control_id.to_string(), id.clone());
    let params = json!({
        "threadId": thread_id,
        "turnId": turn_id,
        "itemId": item_id,
        "questions": questions,
    });
    let _ = inner.emitter.0.send(AgentEvent::Request { id, method: "item/tool/requestUserInput".into(), params });
    let answer = receiver.await;
    lock(&inner.server_requests.by_control).remove(control_id);
    answer.ok().and_then(Result::ok)
}

/// The app answered an `item/tool/call`.
pub(crate) fn resolve(inner: &Inner, id: &str, answer: Answer) {
    if let Some(sender) = lock(&inner.server_requests.waiting).remove(id) {
        let _ = sender.send(answer);
    }
}

/// The CLI stopped waiting for an `mcp_message`: the app's request is cancelled.
pub(crate) fn cancel(inner: &Inner, control_id: &str) {
    let Some(id) = lock(&inner.server_requests.by_control).remove(control_id) else {
        return;
    };
    if lock(&inner.server_requests.waiting).remove(&id).is_some() {
        let _ = inner.emitter.0.send(AgentEvent::RequestCancelled { id });
    }
}
