//! The `item/tool/call` branch of `CodeBotToolRouter.handle`: the dynamic tool calls of a provider.
//!
//! Order (as the TypeScript): the request shape, the Codex subagent's parent, the deferred tools of the `codebot`
//! namespace (`tool_search`, `tool_describe`, `tool_call`), the advanced-feature gate, the history tools, the
//! `codebot_browser` namespace, then the `codebot` tools: the ones that answer before `#handleCodeBotTool` (`ask_user`,
//! `ask_ui`, `acknowledge_request`, the screen capture, `request_location`, the API keys, the MCP server tools), the
//! tools of the Rust tools engine, and `#handleCodeBotTool` with the correctable failures.
use super::client::ToolClient;
use super::dispatch::Cx;
use super::env::Res;
use super::names;
use super::request::ToolRequest;
use super::{browser, catalog, codebot, engine, errors, history, prelude, share};
use codebot_runtime::tool_catalog::tool_hidden;
use codebot_runtime::tools::{ToolError, answer_success, tool_failure};
use serde_json::{Map, Value};

/// `isDynamicToolCall(value)`.
pub fn is_dynamic_tool_call(value: &Value) -> bool {
    let Some(record) = value.as_object() else { return false };
    let text = |key: &str| record.get(key).is_some_and(Value::is_string);
    text("threadId")
        && text("turnId")
        && text("callId")
        && (text("namespace") || record.get("namespace").is_some_and(Value::is_null))
        && text("tool")
        && record.contains_key("arguments")
}

/// A string member of the params.
pub fn param<'a>(params: &'a Value, key: &str) -> &'a str {
    params.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// `params.arguments` (missing is `Null`).
pub fn arguments(params: &Value) -> &Value {
    params.get("arguments").unwrap_or(&Value::Null)
}

/// `{ ...params, key: value }` (an existing key keeps its place).
pub fn with_param(params: &Value, key: &str, value: Value) -> Value {
    let mut object = params.as_object().cloned().unwrap_or_default();
    object.insert(key.to_string(), value);
    Value::Object(object)
}

/// `#asSubagentParent(params)`: a call of a Codex subagent's thread runs as a call of its parent's thread and turn.
fn as_subagent_parent(cx: &Cx<'_>, params: &Value) -> Res<Value> {
    let thread_id = param(params, "threadId");
    if cx.env.agent_for_thread(thread_id)?.is_some() {
        return Ok(params.clone());
    }
    let Some(parent) = cx.env.codex_subagent_parent(thread_id)? else { return Ok(params.clone()) };
    let parent_thread = param(&parent, "threadId");
    if cx.env.agent_for_thread(parent_thread)?.as_deref() != parent.get("agentId").and_then(Value::as_str) {
        return Ok(params.clone());
    }
    let mut object: Map<String, Value> = params.as_object().cloned().unwrap_or_default();
    object.insert("threadId".into(), Value::String(parent_thread.to_string()));
    object.insert("turnId".into(), parent.get("turnId").cloned().unwrap_or(Value::Null));
    Ok(Value::Object(object))
}

/// The `item/tool/call` case.
pub async fn tool_call(cx: &Cx<'_>, request: &ToolRequest) -> Res<()> {
    if !is_dynamic_tool_call(&request.params) {
        return Err(ToolError::failed("Invalid dynamic tool request."));
    }
    let mut params = as_subagent_parent(cx, &request.params)?;
    let from_subagent = param(&params, "threadId") != param(&request.params, "threadId");
    let client = cx.client;
    if params.get("namespace").and_then(Value::as_str) == Some("codebot") {
        match param(&params, "tool") {
            "tool_search" | "tool_describe" => return catalog::discover(cx, request, &params).await,
            "tool_call" => match catalog::resolve(cx, request, &params).await? {
                Some(resolved) => params = resolved,
                None => return Ok(()),
            },
            _ => {}
        }
    }
    let namespace = params.get("namespace").and_then(Value::as_str).map(str::to_string);
    let tool = param(&params, "tool").to_string();
    if namespace.as_deref() == Some("codebot") && tool_hidden(&tool, &cx.env.gate()) {
        client.respond(&request.id, tool_failure(&crate::texts::text("error.advanced.featureOff")));
        return Ok(());
    }
    if closed_in_limited_turn(cx, &params, namespace.as_deref(), &tool)? {
        let text = if namespace.as_deref() == Some(names::CODEBOT_BROWSER_NAMESPACE) { share::OWNER_TOOLS_TEXT } else { share::CLOSED_TEXT };
        client.respond(&request.id, tool_failure(text));
        return Ok(());
    }
    if namespace.as_deref() == Some("codebot")
        && let Some(agent_id) = cx.env.agent_for_thread(param(&params, "threadId"))?
    {
        match cx.env.member_tool_check(&agent_id, &params) {
            Ok(checked) => params = checked,
            Err(error) => {
                client.respond(&request.id, tool_failure(&error.message()));
                return Ok(());
            }
        }
    }
    if namespace.as_deref() == Some("codebot") && (tool == "history_search" || tool == "history_read") {
        return history::handle(cx, request, &params).await;
    }
    let tool_request = request.with_params(params, from_subagent);
    if namespace.as_deref() == Some(names::CODEBOT_BROWSER_NAMESPACE) {
        return browser::handle(cx, &tool_request).await;
    }
    if namespace.as_deref() == Some("codebot") {
        return codebot_namespace(cx, &tool_request, &tool).await;
    }
    Err(ToolError::failed(format!(
        "Unsupported dynamic tool namespace: {}",
        namespace.as_deref().map_or_else(|| "null".to_string(), str::to_string)
    )))
}

/// A tool that is closed, or that nobody decided, in a turn whose audience has a limited member
/// (`plans/019-project-sharing/01-design.md` 4.5). A tool with the decision "as today" or "by audience" is not asked.
fn closed_in_limited_turn(cx: &Cx<'_>, params: &Value, namespace: Option<&str>, tool: &str) -> Res<bool> {
    let namespace = namespace.unwrap_or_default();
    if namespace != "codebot" && namespace != names::CODEBOT_BROWSER_NAMESPACE {
        return Ok(false);
    }
    if matches!(share::decision(namespace, tool), Some(share::Decision::Today | share::Decision::Audience)) {
        return Ok(false);
    }
    let thread_id = param(params, "threadId");
    let Some(agent_id) = cx.env.agent_for_thread(thread_id)? else { return Ok(false) };
    if share::decision(namespace, tool) == Some(share::Decision::ClosedOutsideChannels) {
        let execution = cx.env.public_thread_id(&agent_id, thread_id)?;
        if share::chat_of(cx.env, &agent_id, &execution) == share::Chat::Outside {
            return Ok(false);
        }
    }
    // The browser of the owner closes for the askers of the turn only; the other closed tools also for the readers.
    let audience = if namespace == names::CODEBOT_BROWSER_NAMESPACE && share::BROWSER_PAGES.contains(&tool) {
        share::askers(cx.env, &agent_id, param(params, "turnId"))?
    } else {
        share::audience(cx.env, &agent_id, thread_id, param(params, "turnId"))?
    };
    share::limited_turn(cx.env, &agent_id, &audience)
}

/// The `codebot` namespace after the gates.
async fn codebot_namespace(cx: &Cx<'_>, request: &ToolRequest, tool: &str) -> Res<()> {
    let client = cx.client;
    let params = &request.params;
    match tool {
        "ask_user" => return cx.env.surface_dynamic_prompt(client, request),
        "ask_ui" => return prelude::ask_ui(cx, request, params),
        "acknowledge_request" => return prelude::acknowledge_request(cx, request, params),
        "capture_screen" | "list_capture_sources" => {
            let result = prelude::screen_capture_tool(cx, request, params).await?;
            if !request.aborted() && client.running() {
                client.respond(&request.id, result);
            }
            return Ok(());
        }
        "request_location" => {
            let result = prelude::location_tool(cx, request, params)?;
            if let Some(result) = result
                && !request.aborted()
                && client.running()
            {
                client.respond(&request.id, result);
            }
            return Ok(());
        }
        _ => {}
    }
    if names::API_KEY_TOOLS.contains(&tool) {
        let result = prelude::api_key_tool(cx, request, params).await?;
        if let Some(result) = result
            && !request.aborted()
            && client.running()
        {
            client.respond(&request.id, result);
        }
        return Ok(());
    }
    if names::is_mcp_server_tool(tool) {
        let result = prelude::mcp_server_tool(cx, request, params).await?;
        if !request.aborted() && client.running() {
            client.respond(&request.id, result);
        }
        return Ok(());
    }
    if engine::rust_tool(cx, request, tool).await? {
        return Ok(());
    }
    let response = codebot::handle_codebot_tool(cx, request, params);
    let finish = |result: Res<Value>| -> Res<()> {
        let result = match result {
            Ok(result) => result,
            Err(error) if correctable(tool, &error) => correctable_failure(cx, tool, &error),
            Err(error) => return Err(error),
        };
        if !answer_success(&result) {
            cx.state.failures.remember(param(params, "threadId"), tool, &result, cx.env.now_ms());
        }
        respond_if_waiting(client, request, result);
        Ok(())
    };
    if tool == "web_search" || tool == "read_video" {
        if request.aborted() {
            return Ok(());
        }
        tokio::select! {
            biased;
            () = request.signal.cancelled() => Ok(()),
            result = response => finish(result),
        }
    } else {
        // `attach_files_to_response`, `html_render` and `set_backdrop` run uninterruptible in the TypeScript; every
        // other tool also runs to its end here (only the raced tools above end early).
        finish(response.await)
    }
}

/// `correctable(cause)`.
fn correctable(tool: &str, error: &ToolError) -> bool {
    names::correctable_tool(tool)
        || ((names::WORKFLOW_TOOL_NAMES.contains(&tool) || names::CRM_TOOL_NAMES.contains(&tool))
            && matches!(error, ToolError::Invalid(_)))
}

/// `correctableFailure(error)`.
fn correctable_failure(cx: &Cx<'_>, tool: &str, error: &ToolError) -> Value {
    let message = cx.env.redact_mcp(&if names::CHANNEL_AGENT_TOOL_NAMES.contains(&tool) {
        errors::channel_agent_tool_error_message(tool, error)
    } else {
        errors::profile_agent_tool_error_message(tool, error)
    });
    if !matches!(error, ToolError::Invalid(_)) {
        cx.env.log_warn("An CodeBot tool failed.", serde_json::json!({ "tool": tool, "error": message }));
    }
    tool_failure(&message)
}

/// `client.respond` while the provider still waits (`!request.signal?.aborted && client.running`).
pub fn respond_if_waiting(client: &dyn ToolClient, request: &ToolRequest, result: Value) {
    if !request.aborted() && client.running() {
        client.respond(&request.id, result);
    }
}
