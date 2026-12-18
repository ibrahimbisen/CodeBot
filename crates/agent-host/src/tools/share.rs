//! Project sharing and the agent's own tools: the audience rule (`plans/019-project-sharing/01-design.md` 4.5).
//!
//! The audience of a turn is the members who read the chat of the call, the members who asked for the turn, and the
//! carried audience of each agent message that the turn answers. A tool may return only what every member of the
//! audience can read. Every tool has one decision in [`decision`]; a tool with no decision is closed in a turn that has
//! a limited member.
use super::env::{Res, ToolEnv};
use super::turn;
use codebot_app_services::host::SharedChat;
use serde_json::{Value, json};

pub const LEFT_OUT_LINE: &str = "Some chats are left out because this chat is shared with people who cannot read them. The owner can ask in a chat that is not shared.";
pub const REPORT_WITHHELD: &str = "A thread finished. Its result is not shared in this chat.";
pub const CLOSED_TEXT: &str = "This tool is closed in a chat that is shared with people who can read only some chats. The owner can use it in a chat that is not shared.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Today,
    Audience,
    Closed,
}

pub const CODEBOT_AUDIENCE: &[&str] = &["history_search", "history_read", "list_agents", "send_message", "start_task", "message_task", "close_task"];

pub const CODEBOT_CLOSED: &[&str] = &[
    "create_routine",
    "create_webhook_routine",
    "update_webhook_routine",
    "update_routine",
    "delete_routine",
    "test_routine",
    "connect_routine_agents",
    "disconnect_routine_agents",
    "channel_history",
    "messaging_history",
    "messaging_list_places",
];

pub const CODEBOT_PLAN_UNCHANGED: &[&str] = &[
    "search_memories",
    "list_memories",
    "set_memory_inclusion",
    "remember",
    "forget_memory",
    "attach_files_to_response",
    "list_library_folders",
    "organize_library",
    "read_image",
    "read_video",
    "html_preview",
    "html_render",
    "set_backdrop",
    "capture_screen",
    "list_capture_sources",
    "list_projects",
    "create_project",
    "update_project",
    "add_agent_to_project",
    "remove_agent_from_project",
    "tool_search",
    "tool_describe",
    "tool_call",
    "web_search",
];

pub const CODEBOT_KNOWN_LIMITS: &[&str] = &[
    "channel_assign",
    "channel_transfer",
    "channel_result",
    "channel_reply",
    "channel_cancel",
    "channel_remember",
    "channel_forget_memory",
    "channel_add_member",
    "channel_remove_member",
    "channel_set_instructions",
    "channel_list_routines",
    "channel_create_routine",
    "channel_update_routine",
    "channel_delete_routine",
    "list_channels",
    "send_to_channel",
    "create_channel",
    "update_channel",
    "messaging_remember",
    "messaging_forget_memory",
    "messaging_post",
];

pub const CODEBOT_OWN_TURN: &[&str] = &[
    "ask_user",
    "ask_ui",
    "acknowledge_request",
    "request_location",
    "react_to_user_message",
    "pin_message",
    "show_setting",
    "suggest_marketplace_app",
    "send_feedback",
    "withdraw_feedback",
    "start_new_chat",
    "interrupt_agent",
    "routine_no_update",
    "routine_report_failure",
    "await_event",
    "close_wait",
    "list_waits",
    "workflow_answer",
    "list_routines",
];

pub const CODEBOT_NO_CHAT_CONTENT: &[&str] = &[
    "list_routine_flows",
    "list_tables",
    "query_data",
    "execute_data",
    "delete_table",
    "create_skill",
    "revise_skill",
    "list_local_skills",
    "read_local_skill",
    "install_local_skill",
    "set_skill_enabled",
    "uninstall_skill",
    "list_workflows",
    "read_workflow",
    "edit_workflow",
    "delete_workflow",
    "run_workflow",
    "read_workflow_runs",
    "crm_find",
    "crm_customer",
    "crm_payments",
    "crm_propose",
    "list_mcp_servers",
    "save_mcp_server",
    "test_mcp_server",
    "set_mcp_server_enabled",
    "remove_mcp_server",
    "list_sections",
    "create_section",
    "rename_section",
    "delete_section",
    "assign_agent_section",
    "list_models",
    "read_agent",
    "create_agent",
    "update_profile",
    "update_agents",
    "set_browser_profile",
    "set_commit_co_author",
    "delete_agent",
    "request_api_key",
    "list_api_keys",
    "save_api_key",
    "remove_api_key",
    "velm_list_boards",
    "velm_read_board",
    "velm_open_board",
    "velm_create_board",
    "velm_add_items",
    "velm_update_items",
    "velm_delete_items",
    "velm_arrange_items",
    "velm_export_board",
    "velm_import_miro",
    "dev_server_start",
    "dev_server_list",
    "dev_server_logs",
    "dev_server_stop",
];

pub const CODEBOT_NO_CHAT_CONTENT_MORE: &[&str] = &["dev_server_restart", "project_scripts"];

pub const BROWSER_CLOSED: &[&str] = &[
    "submit_secret",
    "list_logins",
    "list_vault_items",
    "save_vault_item",
    "request_vault_item",
    "delete_vault_item",
    "fill_card",
];

pub const BROWSER_TODAY: &[&str] = &[
    "open",
    "list_tabs",
    "status",
    "snapshot",
    "request_takeover",
    "navigate",
    "click",
    "type",
    "fill_fields",
    "press",
    "hover",
    "scroll",
    "select_option",
    "set_checked",
    "drag",
    "upload_files",
    "wait_for",
    "evaluate",
    "set_environment",
    "recording_start",
    "recording_stop",
    "act",
    "screenshot",
    "run_script",
    "handle_dialog",
    "close_tab",
];

/// The decision for one tool, `None` when nobody decided it.
pub fn decision(namespace: &str, tool: &str) -> Option<Decision> {
    match namespace {
        "codebot_browser" => {
            if BROWSER_CLOSED.contains(&tool) {
                Some(Decision::Closed)
            } else {
                BROWSER_TODAY.contains(&tool).then_some(Decision::Today)
            }
        }
        "codebot" => {
            if CODEBOT_AUDIENCE.contains(&tool) {
                Some(Decision::Audience)
            } else if CODEBOT_CLOSED.contains(&tool) {
                Some(Decision::Closed)
            } else if CODEBOT_PLAN_UNCHANGED.contains(&tool)
                || CODEBOT_KNOWN_LIMITS.contains(&tool)
                || CODEBOT_OWN_TURN.contains(&tool)
                || CODEBOT_NO_CHAT_CONTENT.contains(&tool)
                || CODEBOT_NO_CHAT_CONTENT_MORE.contains(&tool)
            {
                Some(Decision::Today)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// A chat of the agent that a call or a thread belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Chat {
    Main,
    Task(String),
    /// A channel thread or a chat-app thread: a project share does not cover it.
    Outside,
    Unknown,
}

impl Chat {
    pub fn shared(&self) -> Option<SharedChat<'_>> {
        match self {
            Chat::Main => Some(SharedChat::Main),
            Chat::Task(task) => Some(SharedChat::Task(task)),
            Chat::Outside | Chat::Unknown => None,
        }
    }
}

fn main_thread_of(env: &dyn ToolEnv, agent_id: &str) -> Option<String> {
    env.store_list()
        .ok()?
        .into_iter()
        .find(|agent| agent.get("id").and_then(Value::as_str) == Some(agent_id))
        .and_then(|agent| agent.get("threadId").and_then(Value::as_str).map(str::to_string))
}

/// The chat of an execution thread of the agent. A lookup that fails gives [`Chat::Unknown`].
pub fn chat_of(env: &dyn ToolEnv, agent_id: &str, thread_id: &str) -> Chat {
    if main_thread_of(env, agent_id).as_deref() == Some(thread_id) {
        return Chat::Main;
    }
    match env.task_for_thread(thread_id) {
        Ok(Some(task)) if !task.is_empty() => return Chat::Task(task),
        Ok(_) => {}
        Err(_) => return Chat::Unknown,
    }
    let outside = env.channel_for_thread(thread_id).map(|channel| channel.is_some()).unwrap_or(true)
        || env.link_for_thread(thread_id).map(|link| link.is_some()).unwrap_or(true);
    if outside { Chat::Outside } else { Chat::Unknown }
}

fn add_all(ids: &mut Vec<String>, more: impl IntoIterator<Item = String>) {
    for id in more {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
}

/// The audience of the turn of a call.
pub fn audience(env: &dyn ToolEnv, agent_id: &str, thread_id: &str, turn_id: &str) -> Res<Vec<String>> {
    let mut ids: Vec<String> = Vec::new();
    let execution = env.public_thread_id(agent_id, thread_id)?;
    match chat_of(env, agent_id, &execution) {
        Chat::Outside => {}
        Chat::Unknown => add_all(&mut ids, env.sharing_limited_members(agent_id)?),
        chat => {
            if let Some(shared) = chat.shared() {
                add_all(&mut ids, env.sharing_readers_of(agent_id, shared)?);
            }
        }
    }
    add_all(&mut ids, turn::member_requesters_in(env, agent_id, turn_id)?);
    for context in env.find_deliveries_by_turn(agent_id, turn_id)? {
        if context.pointer("/delivery/sender/kind").and_then(Value::as_str) != Some("agent") {
            continue;
        }
        let message_id = context.pointer("/delivery/messageId").and_then(Value::as_str).unwrap_or_default();
        match env.audience_ids(message_id)? {
            Some(carried) => add_all(&mut ids, carried),
            None => add_all(&mut ids, env.sharing_limited_members(agent_id)?),
        }
    }
    Ok(ids)
}

/// The audience for a message that no tool call causes (a thread report, the release of held requests): the readers of
/// the thread and the carried audience of the messages of the thread; with no record, every limited member of the agent.
pub fn thread_audience(env: &dyn ToolEnv, agent_id: &str, task_id: &str, carried: Option<Vec<String>>) -> Res<Vec<String>> {
    let mut ids: Vec<String> = Vec::new();
    add_all(&mut ids, env.sharing_readers_of(agent_id, SharedChat::Task(task_id))?);
    match carried {
        Some(carried) => add_all(&mut ids, carried),
        None => add_all(&mut ids, env.sharing_limited_members(agent_id)?),
    }
    Ok(ids)
}

/// Every member of the audience reads the chat. A chat that cannot be named is read only when no member of the audience
/// is limited on the agent.
pub fn all_read(env: &dyn ToolEnv, audience: &[String], agent_id: &str, chat: &Chat) -> Res<bool> {
    if audience.is_empty() {
        return Ok(true);
    }
    match chat.shared() {
        Some(shared) => {
            for member in audience {
                if !env.sharing_can_read(member, agent_id, shared)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        None => {
            let limited = env.sharing_limited_members(agent_id)?;
            Ok(!audience.iter().any(|member| limited.contains(member)))
        }
    }
}

/// Every member of the audience reads the thread.
pub fn thread_readable(env: &dyn ToolEnv, audience: &[String], agent_id: &str, thread_id: &str) -> Res<bool> {
    if audience.is_empty() {
        return Ok(true);
    }
    all_read(env, audience, agent_id, &chat_of(env, agent_id, thread_id))
}

/// A member of the audience is limited on this agent or on another one.
pub fn limited_turn(env: &dyn ToolEnv, agent_id: &str, audience: &[String]) -> Res<bool> {
    if audience.is_empty() {
        return Ok(false);
    }
    if env.sharing_limited_members(agent_id)?.iter().any(|member| audience.contains(member)) {
        return Ok(true);
    }
    for agent in env.list_agents()? {
        let Some(id) = agent.get("id").and_then(Value::as_str) else { continue };
        if id != agent_id && env.sharing_limited_members(id)?.iter().any(|member| audience.contains(member)) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Adds the left-out line to the end of a tool answer.
pub fn with_left_out(mut result: Value) -> Value {
    let Some(items) = result.get_mut("contentItems").and_then(Value::as_array_mut) else { return result };
    items.push(json!({ "type": "inputText", "text": LEFT_OUT_LINE }));
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tool_with_no_decision_is_not_known() {
        assert_eq!(decision("codebot", "history_search"), Some(Decision::Audience));
        assert_eq!(decision("codebot", "test_routine"), Some(Decision::Closed));
        assert_eq!(decision("codebot", "remember"), Some(Decision::Today));
        assert_eq!(decision("codebot", "a_new_tool"), None);
        assert_eq!(decision("codebot_browser", "a_new_tool"), None);
        assert_eq!(decision("other", "open"), None);
    }

    #[test]
    fn the_left_out_line_is_added_as_a_last_item() {
        let result = with_left_out(json!({ "success": true, "contentItems": [{ "type": "inputText", "text": "x" }] }));
        let items = result["contentItems"].as_array().expect("items");
        assert_eq!(items.len(), 2);
        assert_eq!(items[1]["text"], LEFT_OUT_LINE);
    }
}
