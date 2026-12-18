//! `history_search` and `history_read` (the `codebot` namespace): the scope of the calling client, the thread that the
//! call reads (its own chat, a task chat, or the thread of a cursor), and the history service (`HistoryTools`).
use super::call::param;
use super::dispatch::Cx;
use super::env::Res;
use super::request::ToolRequest;
use super::share;
use crate::texts::{Param, text, text_with};
use codebot_runtime::tools::{ToolError, tool_failure};
use serde_json::{Map, Value, json};

/// `MAIN_CHAT_TASK_ID`.
pub const MAIN_CHAT_TASK_ID: &str = "main";

/// `isHistoryBrowse(tool, args)`.
pub fn is_history_browse(tool: &str, args: Option<&Value>) -> bool {
    if tool != "history_search" {
        return false;
    }
    match args {
        None | Some(Value::Null) => true,
        Some(Value::Object(object)) => !object.contains_key("query") && !object.contains_key("taskId"),
        // `typeof args === "object"` holds for an array too.
        Some(Value::Array(_)) => true,
        Some(_) => false,
    }
}

fn unavailable() -> Value {
    tool_failure(&text("error.agent.historyUnavailable"))
}

/// The history branch of `handle`.
pub async fn handle(cx: &Cx<'_>, request: &ToolRequest, params: &Value) -> Res<()> {
    let env = cx.env;
    let client = cx.client;
    let thread_id = param(params, "threadId");
    let tool = param(params, "tool");
    let scope = env.history_scope(thread_id, client)?;
    let Some((agent_id, scope_thread)) = scope else {
        client.respond(&request.id, unavailable());
        return Ok(());
    };
    if env.channel_for_thread(&scope_thread)?.is_some() {
        client.respond(&request.id, unavailable());
        return Ok(());
    }
    let main_thread_id = env
        .store_list()?
        .into_iter()
        .find(|agent| agent.get("id").and_then(Value::as_str) == Some(agent_id.as_str()))
        .and_then(|agent| agent.get("threadId").and_then(Value::as_str).map(str::to_string));
    let owns_thread = |thread: &str| -> Res<bool> {
        if main_thread_id.as_deref() == Some(thread) {
            return Ok(true);
        }
        match env.task_for_thread(thread)? {
            Some(task) => env.task_has(&agent_id, &task),
            None => Ok(false),
        }
    };
    let own_conversation = owns_thread(&scope_thread)?;
    let limited = env.sharing_limited_members(&agent_id)?;
    let audience =
        if limited.is_empty() { Vec::new() } else { share::audience(env, &agent_id, thread_id, param(params, "turnId"))? };
    let restricted = audience.iter().any(|member| limited.contains(member));
    let audience_reads = |thread: &str| -> bool {
        !restricted || thread == scope_thread || share::thread_readable(env, &audience, &agent_id, thread).unwrap_or(false)
    };
    let readable: Option<&dyn Fn(&str) -> bool> = if restricted { Some(&audience_reads) } else { None };
    let mut left_out = false;
    let arguments = params.get("arguments");
    let record = arguments.and_then(Value::as_object);
    let task_id = record.and_then(|args| args.get("taskId"));
    let cursor_thread = match (task_id, own_conversation, record) {
        (None, true, Some(args)) => {
            let cursor = if tool == "history_read" { args.get("before") } else { args.get("cursor") };
            env.history_cursor_thread(cursor)?
        }
        _ => None,
    };
    let cursor_target = match cursor_thread {
        Some(thread) if owns_thread(&thread)? && audience_reads(&thread) => Some(thread),
        _ => None,
    };
    let target_thread = match task_id {
        None => Some(cursor_target.unwrap_or_else(|| scope_thread.clone())),
        Some(_) if !own_conversation => None,
        Some(Value::String(task)) if task == MAIN_CHAT_TASK_ID => main_thread_id.clone(),
        Some(Value::String(task)) if env.task_has(&agent_id, task)? => {
            let task = env.task_require(&agent_id, task)?;
            task.get("threadId").and_then(Value::as_str).map(str::to_string)
        }
        Some(_) => None,
    };
    let target_thread = match target_thread {
        Some(thread) if task_id.is_some() && !audience_reads(&thread) => {
            left_out = true;
            None
        }
        other => other,
    };
    let browse = is_history_browse(tool, arguments);
    if browse && !own_conversation {
        client.respond(&request.id, unavailable());
        return Ok(());
    }
    if !browse && target_thread.is_none() {
        let message = text("error.backend.threadNotFound");
        let message = if left_out { format!("{message} {}", share::LEFT_OUT_LINE) } else { message };
        client.respond(&request.id, tool_failure(&message));
        return Ok(());
    }
    let search_all = own_conversation
        && tool == "history_search"
        && task_id.is_none()
        && record.is_some_and(|args| !args.contains_key("cursor"));
    let reads_one = tool == "history_search"
        && task_id.is_some()
        && record.is_some_and(|args| !args.contains_key("query") && !args.contains_key("cursor"));
    let target = target_thread.unwrap_or_else(|| scope_thread.clone());
    let null = Value::Null;
    let arguments = arguments.unwrap_or(&null);
    let history = if browse {
        env.history_threads(&agent_id, &scope_thread, arguments, readable).await
    } else if search_all {
        env.history_search_all(&agent_id, &scope_thread, arguments, readable).await
    } else if reads_one {
        let mut read = Map::new();
        if let Some(limit) = record.and_then(|args| args.get("limit")).filter(|limit| limit.is_number()) {
            read.insert("limit".into(), limit.clone());
        }
        env.history_call(&agent_id, &target, "history_read", &Value::Object(read)).await
    } else {
        env.history_call(&agent_id, &target, tool, arguments).await
    };
    let result = match history {
        Ok(result) => result,
        Err(ToolError::Invalid(issues)) => {
            let detail: Vec<String> = issues
                .iter()
                .map(|issue| {
                    let path = issue.path_text();
                    format!("{}: {}", if path.is_empty() { "arguments" } else { path.as_str() }, issue.message)
                })
                .collect();
            let detail = detail.join(" ");
            tool_failure(&text_with("error.agent.historyArgumentsInvalid", &[("detail", Param::Text(&detail))]))
        }
        Err(error) => {
            env.log_warn("An CodeBot history tool failed.", json!({ "tool": tool, "error": error.message() }));
            unavailable()
        }
    };
    let current = env.history_scope(thread_id, client)?;
    if !request.aborted() && client.running() {
        let same = current.is_some_and(|(_, thread)| thread == scope_thread);
        client.respond(&request.id, if same { result } else { unavailable() });
    }
    Ok(())
}
