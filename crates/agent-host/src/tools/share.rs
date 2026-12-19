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

/// The answer of `send_message` to another chat of the same agent, in a turn that has a limited asker.
pub const OWN_CHAT_CLOSED_LINE: &str = "A message to another chat of this agent is closed in this chat, because the chat is shared with people who cannot read the other chats.";
pub const LEFT_OUT_LINE: &str = "Some chats are left out because this chat is shared with people who cannot read them. The owner can ask in a chat that is not shared.";
pub const REPORT_WITHHELD: &str = "A thread finished. Its result is not shared in this chat.";
/// The answer to a call of the browser of the owner or of a connected tool in a limited turn.
pub const OWNER_TOOLS_TEXT: &str = "This chat is shared with a person who can read only some chats. In this turn you cannot use the browser of the owner or the connected tools. Tell the person that the owner can do this work.";
pub const CLOSED_TEXT: &str = "This tool is closed in a chat that is shared with people who can read only some chats. The owner can use it in a chat that is not shared.";

/// What a tool may do in a turn whose audience has a limited member.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// As before.
    Today,
    /// Filtered by the audience.
    Audience,
    /// Refused.
    Closed,
    /// Refused, except in the work of a channel or a chat app, where it runs as before.
    ClosedOutsideChannels,
}

/// One group of tools of one namespace with one decision.
pub struct Group {
    pub namespace: &'static str,
    pub tools: &'static [&'static str],
    pub decision: Decision,
}

const fn group(namespace: &'static str, tools: &'static [&'static str], decision: Decision) -> Group {
    Group { namespace, tools, decision }
}

/// The table of decisions. Each tool is in exactly one group. A tool that is in no group is closed in a limited turn.
/// To switch a group, change its decision here: for the browser page tools, change `BROWSER_PAGES`.
pub const TABLE: &[Group] = &[
    group("codebot", CODEBOT_AUDIENCE, Decision::Audience),
    group("codebot", CODEBOT_MEMORY_FILES_AND_PROJECT_LIST, Decision::Today),
    group("codebot", CODEBOT_CHANNEL_READS, Decision::Today),
    group("codebot", CODEBOT_OWN_TURN, Decision::Today),
    group("codebot", CODEBOT_OPEN_REFERENCE, Decision::Today),
    group("codebot", CLOSED_OWNER_SERVER, Decision::Closed),
    group("codebot", CLOSED_ROUTINES, Decision::Closed),
    group("codebot", CLOSED_API_KEYS, Decision::Closed),
    group("codebot", CLOSED_AGENTS_AND_PROJECTS, Decision::Closed),
    group("codebot", CLOSED_SHARED_DATA, Decision::Closed),
    group("codebot", CLOSED_WORKFLOWS, Decision::Closed),
    group("codebot", CLOSED_SETTINGS, Decision::Closed),
    group("codebot", CLOSED_DEV_SERVERS, Decision::Closed),
    group("codebot", CLOSED_SCREEN, Decision::Closed),
    group("codebot", CLOSED_CHANNEL_WRITES, Decision::ClosedOutsideChannels),
    group("codebot_browser", BROWSER_SIGN_INS, Decision::Closed),
    group("codebot_browser", BROWSER_PAGES, Decision::Closed),
];

/// The decision for one tool, `None` when nobody decided it.
pub fn decision(namespace: &str, tool: &str) -> Option<Decision> {
    TABLE.iter().find(|group| group.namespace == namespace && group.tools.contains(&tool)).map(|group| group.decision)
}

pub const CODEBOT_AUDIENCE: &[&str] = &[
    "history_search",
    "history_read",
    "list_agents",
    "send_message",
    "start_task",
    "message_task",
    "close_task",
];

/// The plan keeps these as before (`01-design.md` 4.5 and 6.2).
pub const CODEBOT_MEMORY_FILES_AND_PROJECT_LIST: &[&str] = &[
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
    "list_projects",
    "tool_search",
    "tool_describe",
    "tool_call",
    "web_search",
];

/// Known limits of `agent-access-v1` that stay (`01-design.md` 6.4): the reads of channels.
pub const CODEBOT_CHANNEL_READS: &[&str] = &[
    "channel_list_routines",
    "list_channels",
];

/// Tools that act on the own turn of the caller.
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
    "interrupt_agent",
    "routine_no_update",
    "routine_report_failure",
    "await_event",
    "close_wait",
    "list_waits",
    "workflow_answer",
];

/// Reference reads that show no data of the owner: the model list and the local skill texts.
pub const CODEBOT_OPEN_REFERENCE: &[&str] = &[
    "list_models",
    "list_local_skills",
    "read_local_skill",
];

/// Reads of the owner's server and settings, and changes to them: servers, skills, sections, flows, tables, workflows, boards, dev servers and scripts.
pub const CLOSED_OWNER_SERVER: &[&str] = &[
    "read_agent",
    "list_routine_flows",
    "list_tables",
    "create_skill",
    "revise_skill",
    "install_local_skill",
    "set_skill_enabled",
    "uninstall_skill",
    "read_workflow",
    "read_workflow_runs",
    "crm_customer",
    "crm_payments",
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
    "dev_server_list",
    "dev_server_logs",
    "project_scripts",
];

/// Routine reads and writes, and the start of a new chat.
pub const CLOSED_ROUTINES: &[&str] = &[
    "list_routines",
    "start_new_chat",
    "create_routine",
    "create_webhook_routine",
    "update_webhook_routine",
    "update_routine",
    "delete_routine",
    "test_routine",
    "connect_routine_agents",
    "disconnect_routine_agents",
];

/// API keys.
pub const CLOSED_API_KEYS: &[&str] = &[
    "request_api_key",
    "list_api_keys",
    "save_api_key",
    "remove_api_key",
];

/// Make, change or delete an agent or a project.
pub const CLOSED_AGENTS_AND_PROJECTS: &[&str] = &[
    "create_agent",
    "update_profile",
    "update_agents",
    "delete_agent",
    "create_project",
    "update_project",
    "add_agent_to_project",
    "remove_agent_from_project",
];

/// Write or delete shared data, and the reads that search the owner's data outside the shared chats.
pub const CLOSED_SHARED_DATA: &[&str] = &[
    "query_data",
    "list_workflows",
    "crm_find",
    "execute_data",
    "delete_table",
    "crm_propose",
];

/// Workflow edits and runs.
pub const CLOSED_WORKFLOWS: &[&str] = &[
    "edit_workflow",
    "delete_workflow",
    "run_workflow",
];

/// Agent settings of the owner.
pub const CLOSED_SETTINGS: &[&str] = &[
    "set_browser_profile",
    "set_commit_co_author",
];

/// Dev servers.
pub const CLOSED_DEV_SERVERS: &[&str] = &[
    "dev_server_start",
    "dev_server_stop",
    "dev_server_restart",
];

/// Screen capture.
pub const CLOSED_SCREEN: &[&str] = &[
    "capture_screen",
    "list_capture_sources",
];

/// Channel and chat-app reads of history and all channel writes. Open only in channel work.
pub const CLOSED_CHANNEL_WRITES: &[&str] = &[
    "channel_history",
    "messaging_history",
    "messaging_list_places",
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
    "channel_create_routine",
    "channel_update_routine",
    "channel_delete_routine",
    "send_to_channel",
    "create_channel",
    "update_channel",
    "messaging_remember",
    "messaging_forget_memory",
    "messaging_post",
];

/// The saved sign-ins and cards of the owner.
pub const BROWSER_SIGN_INS: &[&str] = &[
    "submit_secret",
    "list_logins",
    "list_vault_items",
    "save_vault_item",
    "request_vault_item",
    "delete_vault_item",
    "fill_card",
];

/// The browser page tools. They use the signed-in browser of the owner, so they are closed in a limited turn.
pub const BROWSER_PAGES: &[&str] = &[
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

/// The askers of the turn of a call: the people whose messages the turn answers, and the people that another agent
/// passes on. People who can only read the chat are not askers. The browser of the owner and the connected tools close
/// for the askers only.
pub fn askers(env: &dyn ToolEnv, agent_id: &str, turn_id: &str) -> Res<Vec<String>> {
    let mut ids: Vec<String> = Vec::new();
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

/// The members of the audience who are limited on this agent, or who read nothing of it: a person who is no longer an
/// enabled member, or whose scope ended, counts as limited for the rest of the turn.
pub fn limited_ids(env: &dyn ToolEnv, agent_id: &str, audience: &[String]) -> Res<Vec<String>> {
    if audience.is_empty() {
        return Ok(Vec::new());
    }
    let limited = env.sharing_limited_members(agent_id)?;
    let mut out = Vec::new();
    for member in audience {
        if limited.contains(member) || !env.sharing_can_read(member, agent_id, SharedChat::Main)? {
            out.push(member.clone());
        }
    }
    Ok(out)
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
            Ok(limited_ids(env, agent_id, audience)?.is_empty())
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

/// The call of a thread whose turn has a limited asker (any tool, also one that no table names).
pub fn limited_call(env: &dyn ToolEnv, params: &Value) -> Res<bool> {
    let thread_id = params.get("threadId").and_then(Value::as_str).unwrap_or_default();
    let turn_id = params.get("turnId").and_then(Value::as_str).unwrap_or_default();
    // A thread of no known agent has no asker that the host can judge: it is closed.
    let Some(agent_id) = env.agent_for_thread(thread_id)? else { return Ok(true) };
    let askers = askers(env, &agent_id, turn_id)?;
    limited_turn(env, &agent_id, &askers)
}

/// A member of the audience is limited on this agent or on another one.
pub fn limited_turn(env: &dyn ToolEnv, agent_id: &str, audience: &[String]) -> Res<bool> {
    if audience.is_empty() {
        return Ok(false);
    }
    if !limited_ids(env, agent_id, audience)?.is_empty() {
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
