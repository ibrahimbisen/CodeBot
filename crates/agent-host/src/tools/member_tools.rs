use super::env::{Res, ToolEnv};
use super::host_env::HostEnv;
use crate::host::AgentHost;
use crate::mailbox::files::GeneratedSource;
use crate::texts::text;
use codebot_runtime::tools::ToolError;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

const STAGED_FOLDER: &str = "member-agent-files";
const STAGED_FOR: Duration = Duration::from_secs(60 * 60);

pub const MEMBER_TOOLS: [&str; 61] = [
    "tool_search",
    "tool_describe",
    "tool_call",
    "ask_user",
    "ask_ui",
    "acknowledge_request",
    "request_location",
    "request_api_key",
    "list_api_keys",
    "remove_api_key",
    "history_search",
    "history_read",
    "html_preview",
    "html_render",
    "web_search",
    "read_video",
    "read_image",
    "attach_files_to_response",
    "send_message",
    "interrupt_agent",
    "list_agents",
    "list_models",
    "read_agent",
    "create_agent",
    "update_profile",
    "update_agents",
    "list_routines",
    "create_routine",
    "update_routine",
    "delete_routine",
    "test_routine",
    "routine_no_update",
    "routine_report_failure",
    "await_event",
    "close_wait",
    "list_waits",
    "start_task",
    "message_task",
    "close_task",
    "search_memories",
    "list_memories",
    "set_memory_inclusion",
    "remember",
    "forget_memory",
    "react_to_user_message",
    "pin_message",
    "start_new_chat",
    "show_setting",
    "suggest_marketplace_app",
    "list_mcp_servers",
    "save_mcp_server",
    "test_mcp_server",
    "set_mcp_server_enabled",
    "remove_mcp_server",
    "channel_history",
    "channel_assign",
    "channel_transfer",
    "channel_result",
    "channel_reply",
    "channel_cancel",
    "workflow_answer",
];

const OWN_AGENT_FIELDS: [&str; 2] = ["agentId", "agentIds"];
const FILE_FIELDS: [&str; 3] = ["avatarPath", "imagePath", "sourcePath"];
const NOT_FOR_MEMBER_REQUESTS: [&str; 26] = [
    "dev_server_start",
    "dev_server_restart",
    "dev_server_stop",
    "capture_screen",
    "list_capture_sources",
    "create_skill",
    "revise_skill",
    "install_local_skill",
    "set_skill_enabled",
    "uninstall_skill",
    "save_api_key",
    "remove_api_key",
    "set_backdrop",
    "create_agent",
    "delete_agent",
    "create_project",
    "update_project",
    "add_agent_to_project",
    "remove_agent_from_project",
    "create_webhook_routine",
    "update_webhook_routine",
    "connect_routine_agents",
    "disconnect_routine_agents",
    "set_commit_co_author",
    "set_browser_profile",
    "delete_table",
];
const CHANGES_AN_AGENT: [&str; 6] =
    ["update_profile", "update_agents", "create_routine", "update_routine", "delete_routine", "test_routine"];

fn refused(key: &str) -> ToolError {
    ToolError::Failed(text(key))
}

fn own_agent(host: &AgentHost, member: &str, agent_id: &str) -> bool {
    host.member_of_agent(agent_id).as_deref() == Some(member)
}

fn named_agents(arguments: &Value) -> Vec<&str> {
    OWN_AGENT_FIELDS
        .iter()
        .filter_map(|field| arguments.get(*field))
        .flat_map(|value| match value {
            Value::Array(items) => items.iter().filter_map(Value::as_str).collect(),
            other => other.as_str().into_iter().collect::<Vec<_>>(),
        })
        .collect()
}

pub(super) fn check(env: &HostEnv, agent_id: &str, params: &Value) -> Res<Value> {
    let host = env.host();
    let tool = params.get("tool").and_then(Value::as_str).unwrap_or_default();
    let Some(member) = host.member_of_agent(agent_id) else {
        let turn_id = params.get("turnId").and_then(Value::as_str).unwrap_or_default();
        let members = crate::member_rules::members_who_limit_turn(host, env, agent_id, turn_id)?;
        return check_request(env, &members, agent_id, tool, params).map(|()| params.clone());
    };
    if !MEMBER_TOOLS.contains(&tool) {
        let unknown = member.starts_with(crate::member_rules::UNKNOWN_OWNER);
        return Err(refused(if unknown { "error.agent.ownerNotKnown" } else { "error.agent.toolNotForMembers" }));
    }
    let arguments = params.get("arguments").unwrap_or(&Value::Null);
    if tool == "list_agents" {
        return Ok(params.clone());
    }
    if named_agents(arguments).into_iter().any(|named| named != agent_id && !own_agent(host, &member, named)) {
        return Err(refused("error.agent.agentNotOfMember"));
    }
    let computer_use = arguments.get("computerUse").is_some_and(|value| value != &Value::Bool(false));
    if computer_use || FILE_FIELDS.iter().any(|field| arguments.get(*field).is_some_and(|value| !value.is_null())) {
        return Err(refused("error.agent.toolNotForMembers"));
    }
    let paths: Vec<String> =
        arguments.get("paths").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
    if tool != "send_message" || paths.is_empty() {
        return Ok(params.clone());
    }
    let mut params = params.clone();
    let sources = super::attachments::open_sources(host, agent_id, &paths).map_err(ToolError::Failed)?;
    params["arguments"]["paths"] = json!(stage(host, sources).map_err(ToolError::Failed)?);
    Ok(params)
}

fn check_request(env: &HostEnv, members: &[String], agent_id: &str, tool: &str, params: &Value) -> Res<()> {
    if members.is_empty() || tool == "list_agents" {
        return Ok(());
    }
    if NOT_FOR_MEMBER_REQUESTS.contains(&tool) {
        return Err(refused("error.agent.toolNotForMemberRequest"));
    }
    let arguments = params.get("arguments").unwrap_or(&Value::Null);
    let mut named = named_agents(arguments);
    if named.is_empty() && CHANGES_AN_AGENT.contains(&tool) {
        named.push(agent_id);
    }
    let levels: &[&str] = if CHANGES_AN_AGENT.contains(&tool) { &["manage"] } else { &["chat", "manage"] };
    for target in named.into_iter().filter(|target| *target != agent_id || CHANGES_AN_AGENT.contains(&tool)) {
        for member in members {
            if !levels.contains(&env.person_agent_level(member, target)?.as_str()) {
                return Err(refused("error.agent.agentNotOfMember"));
            }
        }
    }
    Ok(())
}

/// Copies of files that were checked and opened for an agent, so that nobody can change them for others before the app
/// sends them.
pub(super) fn stage(host: &Arc<AgentHost>, sources: Vec<GeneratedSource>) -> Result<Vec<String>, String> {
    let root = host.user_data().join(STAGED_FOLDER);
    forget_old(&root);
    let mut staged = Vec::new();
    for source in sources {
        let folder: PathBuf = root.join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
        let name = std::path::Path::new(&source.path).file_name().ok_or("The file has no name.")?.to_owned();
        let target = folder.join(name);
        let mut from = source.file;
        let mut to = std::fs::OpenOptions::new().write(true).create_new(true).open(&target).map_err(|error| error.to_string())?;
        std::io::copy(&mut from, &mut to).map_err(|error| error.to_string())?;
        staged.push(target.display().to_string());
    }
    Ok(staged)
}

fn forget_old(root: &std::path::Path) {
    for entry in std::fs::read_dir(root).into_iter().flatten().flatten() {
        let made = entry.metadata().and_then(|metadata| metadata.modified());
        let old = made.is_ok_and(|made| SystemTime::now().duration_since(made).is_ok_and(|age| age > STAGED_FOR));
        if old {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}
