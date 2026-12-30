//! The app's tool namespaces as in-process MCP servers of the CLI: TS `#createCodeBotServers` and `#callDynamicTool`.
//!
//! thread/start and thread/resume carry `dynamicTools` (the `codebot` namespace with `tool_search`, `tool_describe`,
//! `tool_call` and the direct tools, and `codebot_browser` when the browser is on). Each namespace becomes an SDK MCP
//! server (`sdkMcpServers` and their manifests in the initialize request). A `tools/call` of the CLI comes as an
//! `mcp_message` control request; it goes to the app as an `item/tool/call` server request, and the app's
//! `{ contentItems, success }` answer goes back as an MCP `CallToolResult`.
use super::host_wait::HostWait;
use super::options::{CLAUDE_TERMINAL_CHANNEL_TOOLS, CLAUDE_TERMINAL_NO_UPDATE_TOOL, ThreadConfig};
use super::{AgentEvent, Inner, new_uuid};
use crate::mcp::{SdkMcpServer, ToolDef, ToolHandler};
use async_trait::async_trait;
use codebot_runtime::tool_catalog::{Gate, claude_bridged_tool_name, with_channel_tools};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use tokio::sync::oneshot;

type Answer = Result<Value, (i64, String)>;

/// `BROWSER_PERSON_TOOLS`: the person at the app answers them.
const BROWSER_PERSON_TOOLS: [&str; 2] = ["mcp__codebot_browser__request_takeover", "mcp__codebot_browser__submit_secret"];
const TOOL_CALL_METHOD: &str = "item/tool/call";

/// A request to the app that a control request of the CLI waits for.
struct Waiting {
    sender: oneshot::Sender<Answer>,
    control_id: String,
    thread_id: String,
    turn_id: String,
    /// The server and the JSON-RPC id of an app tool call.
    call: Option<(String, Value)>,
}

/// The open requests to the app, by request id.
#[derive(Default)]
pub(crate) struct Pending(Mutex<HashMap<String, Waiting>>);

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
        with_channel_tools(&listed, &Gate::from_json(&json!({ "features": { "channels": true } })))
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
    rpc_id: Value,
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
        let turn_id = active_turn_id(&self.inner, &self.thread_id);
        let bridged = claude_bridged_tool_name(&format!("mcp__{}__{tool}", self.namespace), &arguments);
        let person = BROWSER_PERSON_TOOLS.contains(&bridged.as_str());
        let _wait = HostWait::new(&self.inner, &self.thread_id, Some(&turn_id), person);
        let params = json!({
            "threadId": self.thread_id,
            "turnId": turn_id,
            "callId": new_uuid(),
            "namespace": self.namespace,
            "tool": tool,
            "arguments": arguments,
        });
        let call = (self.namespace.clone(), self.rpc_id.clone());
        match request(&self.inner, &self.control_id, TOOL_CALL_METHOD, params, Some(call)).await {
            Some(Ok(result)) => {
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
            Some(Err((_, message))) => Err(message),
            None => Err("The tool call stopped before the app answered.".into()),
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
        rpc_id: message.get("id").cloned().unwrap_or(Value::Null),
    });
    if text(message, "method") == "notifications/cancelled" {
        let call = (name.clone(), message.pointer("/params/requestId").cloned().unwrap_or(Value::Null));
        cancel_where(inner, |waiting| waiting.thread_id == thread_id && waiting.call.as_ref() == Some(&call));
    }
    Ok(server(name, tools, handler).handle(message).await)
}

fn active_turn_id(inner: &Inner, thread_id: &str) -> String {
    let state = inner.lock();
    let turn = state.threads.get(thread_id).and_then(|rt| rt.active_turn.as_ref());
    turn.map_or_else(new_uuid, |turn| turn.id.clone())
}

/// A request of the thread to the app, which the CLI's control request `control_id` waits for. `None` when nobody waits for the
/// answer any more: the CLI gave up ([`cancel`]), or its process ended ([`cancel_thread`]).
async fn request(inner: &Inner, control_id: &str, method: &str, params: Value, call: Option<(String, Value)>) -> Option<Answer> {
    let id = new_uuid();
    let (sender, receiver) = oneshot::channel();
    let thread_id = text(&params, "threadId").to_string();
    let turn_id = text(&params, "turnId").to_string();
    {
        let state = inner.lock();
        if !state.threads.contains_key(&thread_id) {
            return None;
        }
        let waiting = Waiting { sender, control_id: control_id.to_string(), thread_id, turn_id, call };
        lock(&inner.server_requests.0).insert(id.clone(), waiting);
    }
    let _ = inner.emitter.0.send(AgentEvent::Request { id, method: method.to_string(), params });
    receiver.await.ok()
}

/// An approval of the person at the app.
pub(crate) async fn ask_app(inner: &Arc<Inner>, control_id: &str, method: &str, params: Value) -> Answer {
    let answer = request(inner, control_id, method, params, None).await;
    answer.unwrap_or_else(|| Err((-32000, "The request stopped before the app answered.".into())))
}

pub(crate) async fn ask_user(inner: &Arc<Inner>, thread_id: &str, control_id: &str, item_id: String, questions: Value) -> Option<Value> {
    let params = json!({
        "threadId": thread_id,
        "turnId": active_turn_id(inner, thread_id),
        "itemId": item_id,
        "questions": questions,
    });
    request(inner, control_id, "item/tool/requestUserInput", params, None).await.and_then(Result::ok)
}

/// The app answered a request.
pub(crate) fn resolve(inner: &Inner, id: &str, answer: Answer) {
    let waiting = lock(&inner.server_requests.0).remove(id);
    if let Some(waiting) = waiting {
        let _ = waiting.sender.send(answer);
    }
}

fn cancel_where(inner: &Inner, pick: impl Fn(&Waiting) -> bool) {
    let mut open = lock(&inner.server_requests.0);
    let ids: Vec<String> = open.iter().filter(|(_, waiting)| pick(waiting)).map(|(id, _)| id.clone()).collect();
    for id in ids {
        open.remove(&id);
        let _ = inner.emitter.0.send(AgentEvent::RequestCancelled { id });
    }
}

/// The CLI stopped waiting for the answer to a control request.
pub(crate) fn cancel(inner: &Inner, control_id: &str) {
    cancel_where(inner, |waiting| waiting.control_id == control_id);
}

/// `turn.hostToolCalls`: Claude stopped the app tools of a turn to take a new message.
pub(crate) fn cancel_tool_calls(inner: &Inner, thread_id: &str, turn_id: &str) {
    cancel_where(inner, |waiting| waiting.call.is_some() && waiting.thread_id == thread_id && waiting.turn_id == turn_id);
}

/// The process of the thread ended.
pub(crate) fn cancel_thread(inner: &Inner, thread_id: &str) {
    cancel_where(inner, |waiting| waiting.thread_id == thread_id);
}

/// `serverRequests.rejectAll`: the client stopped.
pub(crate) fn drop_all(inner: &Inner) {
    lock(&inner.server_requests.0).clear();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::options::read_thread_config;

    fn tools(channel: bool) -> Vec<String> {
        let params = json!({
            "cwd": "/w",
            "channelTools": channel,
            "dynamicTools": [{ "type": "namespace", "name": "codebot", "tools": [{ "name": "tool_call" }, { "name": "ask_user" }] }],
        });
        let config = read_thread_config(&params, false).expect("the config");
        namespaces(&config).into_iter().flat_map(|(name, tools)| tools.into_iter().map(move |tool| format!("mcp__{name}__{}", tool.name))).collect()
    }

    #[test]
    fn a_channel_task_has_the_tools_that_end_it() {
        let channel = tools(true);
        for tool in CLAUDE_TERMINAL_CHANNEL_TOOLS {
            assert!(channel.iter().any(|name| name == tool), "{tool}: {channel:?}");
        }
        assert_eq!(channel.len(), 1 + CLAUDE_TERMINAL_CHANNEL_TOOLS.len());
        assert_eq!(tools(false), ["mcp__codebot__tool_call"]);
    }
}
