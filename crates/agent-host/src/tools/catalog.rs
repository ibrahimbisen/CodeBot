//! The deferred tools of the `codebot` namespace: `tool_search` and `tool_describe` (the catalog, the browser schema
//! mark, the MCP sign-in hints and the deferred MCP note), and `tool_call` (the resolution of the called tool, the user
//! MCP tool of Antigravity, and the refusals).
use super::call::param;
use super::dispatch::Cx;
use super::env::Res;
use super::request::ToolRequest;
use crate::texts::text;
use codebot_runtime::thread_lifecycle::mcp::{codex_deferred_mcp_servers, open_code_mcp_servers};
use codebot_runtime::tool_catalog::{
    deferred_call_arguments_error, deferred_null_value_error, discover_tools, gives_browser_schemas, may_name_mcp_tool,
    resolve_deferred_tool,
};
use codebot_runtime::tools::{ToolError, tool_failure, tool_result};
use serde_json::Value;

/// `DEFERRED_MCP_NOTE`.
pub const DEFERRED_MCP_NOTE: &str = "The tools of the MCP servers in <mcp_servers> are not in this catalog. Load them with the separate tool named exactly tool_search, then call them directly by their mcp__ names.";
/// `CODEX_DEFERRED_MCP_NOTE`.
pub const CODEX_DEFERRED_MCP_NOTE: &str = "The tools of your MCP servers are not in this catalog. Find them with the separate tool named exactly tool_search. When you have exec instead, read ALL_TOOLS in an exec cell, where MCP tool names start with mcp__, and call the tool on tools.";
/// `OPENCODE_DEFERRED_MCP_NOTE`.
pub const OPENCODE_DEFERRED_MCP_NOTE: &str = "The tools of your MCP servers are not in this catalog. They are in execute: when one is not listed there, find it with search(...) inside execute and call the path that it returns.";
/// `ANTIGRAVITY_DEFERRED_MCP_NOTE`.
pub const ANTIGRAVITY_DEFERRED_MCP_NOTE: &str = "The tools of your MCP servers are not in this catalog. When one is not in your tool list, read its schema in <appDataDir>/mcp/<server>/<tool>.json and run it with codebot.tool_call: {\"name\":\"<server>.<tool>\",\"arguments\":{...}}.";

/// `"The calling CodeBot agent is unknown."`
pub const CALLING_AGENT_UNKNOWN: &str = "The calling CodeBot agent is unknown.";

/// `#deferredMcpNote(client, threadId)`.
pub fn deferred_mcp_note(cx: &Cx<'_>, thread_id: &str) -> Res<Option<&'static str>> {
    if cx.client.deferred_mcp_tools(thread_id) {
        return Ok(Some(DEFERRED_MCP_NOTE));
    }
    let provider = cx.client.provider();
    let some = |found: bool, note: &'static str| if found { Some(note) } else { None };
    match provider.as_str() {
        "opencode" => {
            let list = cx.env.mcp_servers_list()?.unwrap_or_default();
            Ok(some(!open_code_mcp_servers(&list).is_empty(), OPENCODE_DEFERRED_MCP_NOTE))
        }
        "antigravity" => {
            let Some(agent_id) = cx.env.agent_for_thread(thread_id)? else { return Ok(None) };
            let count = cx.env.mcp_servers_for_agent(&agent_id)?.map_or(0, |servers| servers.len());
            Ok(some(count > 0, ANTIGRAVITY_DEFERRED_MCP_NOTE))
        }
        "codex" => {
            let list = cx.env.mcp_servers_list()?.unwrap_or_default();
            Ok(some(!codex_deferred_mcp_servers(&list).is_empty(), CODEX_DEFERRED_MCP_NOTE))
        }
        _ => Ok(None),
    }
}

/// `invalid(text)`: the text with the deferred MCP note.
fn invalid(cx: &Cx<'_>, thread_id: &str, message: Option<String>) -> Res<String> {
    let message = message.unwrap_or_else(|| text("error.agent.toolRequestInvalid"));
    Ok(match deferred_mcp_note(cx, thread_id)? {
        Some(note) => format!("{message} {note}"),
        None => message,
    })
}

/// `#requireAgent(agentId)`: the agent of `hooks.listAgents()`.
pub fn require_agent(cx: &Cx<'_>, agent_id: &str) -> Res<Value> {
    let agents = cx.env.list_agents()?;
    match agents.iter().find(|agent| agent.get("id").and_then(Value::as_str) == Some(agent_id)) {
        Some(agent) => Ok(agent.clone()),
        None => Err(ToolError::failed(super::agents::unknown_agent_message(agent_id, &agents))),
    }
}

/// `tool_search` and `tool_describe`.
pub async fn discover(cx: &Cx<'_>, request: &ToolRequest, params: &Value) -> Res<()> {
    let thread_id = param(params, "threadId");
    let Some(agent_id) = cx.env.agent_for_thread(thread_id)? else {
        return Err(ToolError::failed(CALLING_AGENT_UNKNOWN));
    };
    let provider = cx.client.provider();
    let found = match require_agent(cx, &agent_id) {
        Ok(_) => discover_tools(params, &provider, &cx.env.gate_for(&agent_id)).map_err(Some),
        Err(_) => Err(None),
    };
    let result = match found {
        Ok(result) => result,
        Err(error) => {
            let message = match error.and_then(|error| error.names.map(|names| (error.message, names))) {
                None => invalid(cx, thread_id, None)?,
                Some((message, names)) if may_name_mcp_tool(&names) => invalid(cx, thread_id, Some(message))?,
                Some((message, _)) => message,
            };
            cx.client.respond(&request.id, tool_failure(&message));
            return Ok(());
        }
    };
    if gives_browser_schemas(&result) {
        cx.state.primer.mark(thread_id);
    }
    let sign_ins = cx.env.search_sign_ins(&agent_id, params).await?;
    if request.aborted() || !cx.client.running() {
        return Ok(());
    }
    let names_mcp = result
        .get("notFound")
        .and_then(Value::as_array)
        .map(|names| names.iter().filter_map(Value::as_str).map(str::to_string).collect::<Vec<_>>())
        .is_some_and(|names| may_name_mcp_tool(&names));
    let deferred = if param(params, "tool") == "tool_search" || names_mcp {
        deferred_mcp_note(cx, thread_id)?
    } else {
        None
    };
    let mut found = result;
    if let (Some(note), Some(object)) = (deferred, found.as_object_mut()) {
        object.insert("mcpTools".into(), Value::String(note.to_string()));
    }
    if !sign_ins.is_empty()
        && let Some(object) = found.as_object_mut()
    {
        object.insert("mcpServers".into(), Value::Array(sign_ins));
    }
    cx.client.respond(&request.id, tool_result(&found));
    Ok(())
}

/// `tool_call`: the resolved params, or `None` when the call was answered here.
pub async fn resolve(cx: &Cx<'_>, request: &ToolRequest, params: &Value) -> Res<Option<Value>> {
    let thread_id = param(params, "threadId");
    let provider = cx.client.provider();
    let gate = cx.env.gate();
    let resolved = resolve_deferred_tool(params, &provider, &gate);
    if resolved.is_null() {
        if provider == "antigravity" && super::share::limited_call(cx.env, params)? {
            cx.client.respond(&request.id, tool_failure(super::share::OWNER_TOOLS_TEXT));
            return Ok(None);
        }
        let mcp_result = if provider == "antigravity" { cx.env.user_mcp_tool(cx.client, request, params).await? } else { None };
        if request.aborted() || !cx.client.running() {
            return Ok(None);
        }
        let answer = match mcp_result {
            Some(answer) => answer,
            None => tool_failure(&match arguments_error(cx, params, &provider, &gate)? {
                Some(message) => message,
                None => invalid(cx, thread_id, None)?,
            }),
        };
        cx.client.respond(&request.id, answer);
        return Ok(None);
    }
    if let Some(null_value) = deferred_null_value_error(&resolved, &provider, &gate) {
        cx.client.respond(&request.id, tool_failure(&null_value));
        return Ok(None);
    }
    Ok(Some(resolved))
}

/// `deferredCallArgumentsError(params, provider, () => this.#deferredMcpNote(client, threadId))`: the note is read only
/// when the text takes it.
fn arguments_error(
    cx: &Cx<'_>,
    params: &Value,
    provider: &str,
    gate: &codebot_runtime::tool_catalog::Gate,
) -> Res<Option<String>> {
    let arguments = params.get("arguments").unwrap_or(&Value::Null);
    let plain = deferred_call_arguments_error(arguments, provider, gate, None);
    if plain.is_none() || deferred_call_arguments_error(arguments, provider, gate, Some("\u{0}")) == plain {
        return Ok(plain);
    }
    let note = deferred_mcp_note(cx, param(params, "threadId"))?;
    Ok(deferred_call_arguments_error(arguments, provider, gate, note))
}
