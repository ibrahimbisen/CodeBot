//! `#handleCodeBotTool(client, request, params)`: every `codebot` tool that `handle` does not answer before it. The
//! chain keeps the TS order and its gates (who may call a tool, where it works); the work of each tool family is the
//! family's own ([`super::env::ToolEnv::codebot_tool`], whose default fails as a not-ready app). The last step is
//! `send_message` (`#sendMessage`), which also answers an unknown tool.
//!
//! The sidebar, Velm and data tools are not in the chain: the Rust tools engine answers them before it
//! ([`super::engine`]).
use super::call::param;
use super::dispatch::Cx;
use super::env::Res;
use super::names::{
    AGENT_MEMORY_TOOLS, CHANNEL_AGENT_TOOL_NAMES, CRM_TOOL_NAMES, LOCAL_SKILL_TOOLS, ROUTINE_FLOW_TOOLS,
    ROUTINE_NO_UPDATE_TOOL, ROUTINE_REPORT_FAILURE_TOOL, ROUTINE_TOOLS, TASK_TOOLS, WAIT_TOOLS, WORKFLOW_ANSWER_TOOL,
    WORKFLOW_CHANGE_TOOL_NAMES, WORKFLOW_TOOL_NAMES,
};
use super::request::ToolRequest;
use super::schema::{Z, boolean, text, trimmed};
use super::state::{RoutineRunTurn, RunEnd};
use super::{errors, share, turn};
use codebot_runtime::tools::net::messaging::is_outbound_call;
use codebot_runtime::tools::{ToolError, failure_text, tool_call_idempotency_key, tool_failure, tool_result, tool_text};
use serde_json::{Map, Value, json};

/// `"The sending CodeBot agent is unknown."`
pub const SENDER_UNKNOWN: &str = "The sending CodeBot agent is unknown.";
/// `CHANNEL_AGENT_TOOL_NEEDS_LOCAL_PERSON`.
pub const CHANNEL_AGENT_TOOL_NEEDS_LOCAL_PERSON: &str = "In a channel task, create_channel and update_channel work only when this computer's user made the request that started the task. This task started from a routine run, an agent, a member reply or a team member. Ask the user to request it in your own chat.";
/// `QUIET_NOTE`.
pub const QUIET_NOTE: &str = "This turn ends without a message or a notification. End your turn now.";
/// `ROUTINE_NO_UPDATE_MARKER` (`routine-quiet-runs.ts`).
pub const ROUTINE_NO_UPDATE_MARKER: &str = "[[no-update]]";
/// `LISTED_DESCRIPTION_LENGTH`.
const LISTED_DESCRIPTION_LENGTH: usize = 300;
/// `INPUT_LIMITS`.
const IDENTIFIER: usize = 128;
const MESSAGE_TEXT: usize = 100_000;
const ATTACHMENTS: usize = 10;
const PATH: usize = 4_096;
const AGENTS: usize = 100;

/// `listedDescription(description)`: at most 300 characters, cut with an ellipsis.
pub fn listed_description(description: &str) -> String {
    let characters: Vec<char> = description.chars().collect();
    if characters.len() <= LISTED_DESCRIPTION_LENGTH {
        return description.to_string();
    }
    let kept: String = characters[..LISTED_DESCRIPTION_LENGTH - 1].iter().collect();
    format!("{}…", kept.trim_end())
}

/// `listChannelsToolSchema`.
fn list_channels_schema() -> Z {
    Z::object(vec![("archived", boolean().opt())])
}

/// `sendToChannelToolSchema`.
fn send_to_channel_schema() -> Z {
    Z::strict(vec![
        ("channelId", text(1, IDENTIFIER)),
        ("text", trimmed(1, MESSAGE_TEXT)),
        ("recipientAgentIds", Z::array(text(1, IDENTIFIER), None, Some(AGENTS)).opt()),
        ("paths", Z::array(text(1, PATH), None, Some(ATTACHMENTS)).opt()),
    ])
}

/// `webSearchToolSchema`.
fn web_search_schema() -> Z {
    Z::strict(vec![("query", trimmed(1, 1_000))])
}

/// `routineReportFailureToolSchema`.
fn routine_report_failure_schema() -> Z {
    Z::object(vec![("reason", trimmed(1, 500))])
}

/// `schema.parse(params.arguments ?? {}, { reportInput })`.
fn parse(schema: &Z, arguments: Option<&Value>, report_input: bool) -> Res<Value> {
    let empty = Value::Object(Map::new());
    let value = match arguments {
        None | Some(Value::Null) => &empty,
        Some(value) => value,
    };
    let parsed = if report_input { schema.safe_parse_reporting(Some(value)) } else { schema.safe_parse(Some(value)) };
    parsed.map_err(|issues| errors::invalid(issues, report_input))
}

fn string<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// `#handleCodeBotTool`: the answer for the provider, or the failure that `handle` words for the model or lets escape.
pub async fn handle_codebot_tool(cx: &Cx<'_>, request: &ToolRequest, params: &Value) -> Res<Value> {
    let env = cx.env;
    let tool = param(params, "tool");
    let thread_id = param(params, "threadId");
    let turn_id = param(params, "turnId");
    let call_id = param(params, "callId");
    let arguments = params.get("arguments");
    let Some(sender) = env.agent_for_thread(thread_id)? else {
        return Err(ToolError::failed(SENDER_UNKNOWN));
    };
    let sender = sender.as_str();
    let family = || env.codebot_tool(cx.client, request, params, sender);

    if LOCAL_SKILL_TOOLS.contains(&tool) {
        // `runLocalSkillTool` with its own failure answer (the redacted message, no JSON).
        if !env.has_local_skill_tools() {
            return Ok(failure_text(&env.redact_text("Local skill tools are unavailable.")));
        }
        return Ok(match family().await {
            Ok(answer) => answer,
            Err(error) => failure_text(&env.redact_text(&error.message())),
        });
    }

    if super::dev_server_tools::owns(tool) {
        return family().await;
    }

    let execution = env.public_thread_id(sender, thread_id)?;
    if is_outbound_call(tool, arguments)
        || (tool == "messaging_history"
            && env.link_for_thread(&execution)?.is_none()
            && !env.turn_serves_external_chat(sender, turn_id)?)
    {
        return family().await;
    }
    if tool.starts_with("messaging_") {
        let link = env.link_for_thread(&execution)?;
        if link.as_ref().and_then(|link| string(link, "agentId")) != Some(sender) {
            return Ok(tool_failure("Messaging tools work only in a turn that answers an external chat message."));
        }
        return family().await;
    }
    let channel_id = env.channel_for_thread(&execution)?;
    if let Some(channel) = &channel_id
        && (tool.starts_with("channel_") || tool == "send_message")
    {
        if tool == "send_message" {
            return Err(ToolError::failed("Use channel_assign or channel_transfer for channel work."));
        }
        let answer = env
            .channel_tool(channel, sender, turn_id, call_id, tool, arguments.unwrap_or(&Value::Null))
            .await?;
        return Ok(tool_result(&answer));
    }
    if tool.starts_with("channel_") {
        return Ok(failure_text(
            "This chat has no active channel assignment. Channel tools work only inside a channel task. To give work to a channel from this chat, use codebot.list_channels and codebot.send_to_channel. Use codebot.send_message for direct teammate work.",
        ));
    }
    if tool == "list_channels" {
        let args = parse(&list_channels_schema(), arguments, true)?;
        // A chat of people is not a target of an agent: only its people and the agents they ask work in it.
        let mut targets = Vec::new();
        for channel in env.handoff_targets(args.get("archived") == Some(&Value::Bool(true)))? {
            let of_people = match string(&channel, "id") {
                Some(id) if env.channel_exists(id)? => !crate::channels::people::people(&env.channel_get(id)?).is_empty(),
                _ => false,
            };
            if !of_people {
                targets.push(channel);
            }
        }
        let channels: Vec<Value> = targets
            .into_iter()
            .map(|mut channel| {
                let listed = listed_description(string(&channel, "instructions").unwrap_or_default());
                if let Some(object) = channel.as_object_mut() {
                    object.insert("instructions".into(), Value::String(listed));
                }
                channel
            })
            .collect();
        return Ok(tool_result(&json!({ "channels": channels })));
    }
    if CHANNEL_AGENT_TOOL_NAMES.contains(&tool) {
        if let Some(channel) = &channel_id {
            if !env.requested_by_local_person(channel, sender, turn_id).await? {
                return Ok(tool_failure(CHANNEL_AGENT_TOOL_NEEDS_LOCAL_PERSON));
            }
        } else if !turn::requested_by_person(cx, sender, turn_id, &execution)? {
            return Ok(tool_failure(
                "Only a person's message, in your CodeBot chat or a thread they opened, can create or change a channel. Ask the user to request it there.",
            ));
        }
        return family().await;
    }
    if tool == "send_to_channel" {
        if channel_id.is_some() {
            return Ok(tool_failure("Use channel_assign or channel_transfer for channel work."));
        }
        if env.link_for_thread(&execution)?.is_some() || env.answers_messaging_request(sender, turn_id)? {
            return Ok(tool_failure(
                "This request came from an external chat, and a channel result cannot go back to it. Ask the channel members with send_message instead, then answer the one who asked.",
            ));
        }
        let args = send_to_channel_schema().safe_parse_reporting(arguments).map_err(|issues| errors::invalid(issues, true))?;
        let sender_task = env.task_for_thread(&execution)?;
        let mut input = Map::new();
        input.insert("operationId".into(), json!(tool_call_idempotency_key(thread_id, turn_id, call_id)));
        input.insert("channelId".into(), args["channelId"].clone());
        input.insert("senderAgentId".into(), json!(sender));
        if let Some(task) = sender_task.filter(|task| !task.is_empty()) {
            input.insert("senderTaskId".into(), json!(task));
        }
        input.insert("text".into(), args["text"].clone());
        input.insert("recipientAgentIds".into(), args.get("recipientAgentIds").cloned().unwrap_or(json!([])));
        let paths = args.get("paths").and_then(Value::as_array).into_iter().flatten();
        let paths = paths.filter_map(Value::as_str).map(str::to_string).collect();
        input.insert("sourcePaths".into(), json!(env.sent_files(sender, paths).await?));
        let channel = env.channel_handoff(&Value::Object(input)).await?;
        return Ok(tool_result(&json!({
            "status": "posted",
            "channel": { "id": channel["id"], "name": channel["name"] },
            "next": "The channel members work on it in the channel, and each member that takes it sends its result back here in a later turn. Do not do the work here and do not wait: tell the user where it went, then end your turn.",
        })));
    }
    if tool == "web_search" {
        let args = parse(&web_search_schema(), arguments, true)?;
        let answer = env.search_web(sender, string(&args, "query").unwrap_or_default()).await?;
        return Ok(tool_text(&answer));
    }
    if tool == "attach_files_to_response" {
        let Some(paths) = arguments.and_then(Value::as_object).and_then(|args| args.get("paths")).and_then(Value::as_array)
        else {
            return Err(ToolError::failed("paths must be an array of local files."));
        };
        let valid = |path: &Value| {
            path.as_str().is_some_and(|path| {
                !super::schema::js_trim(path).is_empty() && codebot_runtime::js_text::utf16_len(path) <= PATH
            })
        };
        if paths.is_empty() || paths.len() > ATTACHMENTS || !paths.iter().all(valid) {
            return Err(ToolError::failed(format!(
                "paths must contain between 1 and {ATTACHMENTS} valid local file paths."
            )));
        }
        if arguments.and_then(|args| args.get("folder")).is_some_and(|folder| !folder.is_string()) {
            return Err(ToolError::failed("folder must be a string."));
        }
        return family().await;
    }
    if tool == "list_agents" {
        return super::agents::list_agents(cx, sender, thread_id, turn_id).await;
    }
    if tool == "start_new_chat" {
        let agent = env.store_list()?.into_iter().find(|agent| string(agent, "id") == Some(sender));
        let defaults = env.agent_defaults()?;
        let allowed = agent.as_ref().is_some_and(|agent| {
            agent
                .get("allowNewChat")
                .and_then(Value::as_bool)
                .unwrap_or_else(|| defaults.get("allowNewChat") == Some(&Value::Bool(true)))
        });
        let Some(agent) = agent.filter(|_| allowed) else {
            return Ok(tool_failure(
                "The user has not allowed you to start a new chat. Ask the user to allow it in your settings, or to start a new chat there.",
            ));
        };
        if string(&agent, "threadId") != Some(execution.as_str()) {
            return Ok(tool_failure("You can start a new chat only from your own chat, not from a task or a channel."));
        }
        env.request_new_chat(sender)?;
        return Ok(tool_result(&json!({
            "status": "requested",
            "note": "The new chat starts when this turn ends, your background subagents and commands finish, and your queue is empty. A queued message that runs first ends the request. When only routine runs wait and no background work runs, the new chat starts before them; otherwise a routine run also ends the request. Finish your answer now.",
        })));
    }
    if tool == ROUTINE_NO_UPDATE_TOOL {
        return routine_no_update(cx, params, sender, &execution, channel_id.as_deref()).await;
    }
    if tool == ROUTINE_REPORT_FAILURE_TOOL {
        let args = parse(&routine_report_failure_schema(), arguments, false)?;
        let reason = string(&args, "reason").unwrap_or_default();
        let channel_run = match &channel_id {
            Some(channel) => env.routine_run_part(channel, sender, turn_id).await.unwrap_or(None),
            None => None,
        };
        let part = channel_run.as_ref().and_then(|run| string(run, "part"));
        if part == Some("member") {
            return Ok(tool_failure(
                "In a channel routine run, only the owner of the request can end the run as failed. Say in your result that the task could not be done, and why.",
            ));
        }
        if !env.report_routine_failure(sender, turn_id, reason, part == Some("owner")).await? {
            return Ok(tool_failure("Use this tool only in a routine run."));
        }
        let results = turn::end_routine_run_turn(cx, params, RunEnd::Failed)?;
        let note = if results.iter().any(|result| result == "failed") {
            "This run ends as failed. CodeBot could not turn the routine on again, so it stays paused. Tell the user that the routine is paused and that they can turn it on again."
        } else if results.iter().any(|result| result == "resumed") {
            "This run ends as failed. A failed run does not stop its routine, so the routine is on again. Give your answer as usual."
        } else {
            "This run ends as failed. Give your answer as usual."
        };
        return Ok(tool_result(&json!({ "status": "failed", "note": note })));
    }

    // The routine tools, with the pause of a run's own routine.
    let run_pause = turn::run_routine_pause(cx, params, sender)?;
    let run_turn = cx.state.routine_run_turn(turn_id);
    if run_pause.is_some()
        && let Some(ended) = run_turn.as_ref().and_then(|turn| turn.ended)
    {
        return Ok(tool_failure(match ended {
            RunEnd::Failed => "This run reported that the task could not be done. A failure is not a stop condition, so this routine stays on. Give your answer as usual.",
            RunEnd::Quiet => "This run ended with nothing to report. Nothing to report is not a stop condition, so this routine stays on. This is not a failure: do not report one. End your turn now.",
        }));
    }
    let routine_result = if ROUTINE_TOOLS.contains(&tool) {
        let requested = || turn::requested_by_person(cx, sender, turn_id, &execution);
        env.routines_handle_tool(params, sender, &requested).await?
    } else {
        None
    };
    if let Some(pause) = &run_pause
        && routine_result.as_ref().is_some_and(|result| result.get("success") == Some(&Value::Bool(true)))
        && let Some(paused) = env
            .routines_list_for(&pause.agent_id)?
            .into_iter()
            .find(|routine| string(routine, "id") == Some(pause.routine_id.as_str()))
    {
        let mut kept = run_turn.map(|turn| turn.paused).unwrap_or_default();
        kept.push(turn::run_pause(pause, string(&paused, "updatedAt").unwrap_or_default()));
        cx.state.note_routine_run_turn(turn_id, RoutineRunTurn { ended: None, paused: kept });
        if paused.get("active") != Some(&Value::Bool(true)) {
            env.note_paused_by_run(&pause.agent_id, &pause.routine_id, &pause.scheduled_for)?;
        }
    }
    if let Some(result) = routine_result {
        return Ok(result);
    }
    if ROUTINE_FLOW_TOOLS.contains(&tool)
        && let Some(result) = env.routine_flow_tool(params, sender).await?
    {
        return Ok(result);
    }

    if CRM_TOOL_NAMES.contains(&tool) {
        if turn::from_remote_member(cx, sender, turn_id)? {
            return Ok(tool_failure("A team member's message cannot use the CRM. Ask the member to use the CRM page."));
        }
        if env.crm_agent_visible_to_members(sender)? {
            return Ok(tool_failure(
                "Team members can see this agent, so it cannot use the CRM. Ask an owner or admin to set this agent to No access for Everyone and for each role, in the server's Roles settings.",
            ));
        }
        if env.link_for_thread(&execution)?.is_some() || env.channel_for_thread(&execution)?.is_some() {
            return Ok(tool_failure(
                "The CRM does not work in an external chat or a channel. Use it in your own CodeBot chat.",
            ));
        }
        return family().await;
    }
    if tool == WORKFLOW_ANSWER_TOOL {
        return family().await;
    }
    if WORKFLOW_CHANGE_TOOL_NAMES.contains(&tool) && !turn::requested_by_person(cx, sender, turn_id, &execution)? {
        return Ok(tool_failure(if turn::from_remote_member(cx, sender, turn_id)? {
            "Only a person's message, in your CodeBot chat or a thread they opened, can change, delete or run a workflow. A team member's message cannot. Do not retry: ask the member to use Workflows."
        } else {
            "Only a person's message, in your CodeBot chat or a thread they opened, can change, delete or run a workflow. This turn did not start with one, and an answer to ask_user or ask_ui does not change that. Do not retry in this turn: ask the user to send the request there as a new message."
        }));
    }
    if WORKFLOW_TOOL_NAMES.contains(&tool) {
        if turn::from_remote_member(cx, sender, turn_id)? {
            return Ok(tool_failure("A team member's message cannot read workflows. Ask the member to use Workflows."));
        }
        return family().await;
    }

    if tool == "remember"
        && let Some(channel) = &channel_id
        && env.channel_exists(channel)?
        && (env.channel_get(channel)?.get("isolated") == Some(&Value::Bool(true))
            || !crate::channels::people::people(&env.channel_get(channel)?).is_empty())
    {
        let args = arguments.filter(|args| args.is_object()).cloned().unwrap_or_else(|| json!({}));
        if args.get("memoryId").is_some() {
            return Ok(tool_failure(
                "This channel is isolated, so a memory from it cannot change your own memories. Save the corrected fact without memoryId: it becomes a channel memory.",
            ));
        }
        let mut remember = Map::new();
        if let Some(text) = args.get("text") {
            remember.insert("text".into(), text.clone());
        }
        let result = env.channel_tool(channel, sender, turn_id, call_id, "channel_remember", &Value::Object(remember)).await?;
        return Ok(tool_result(&if result.get("accepted") == Some(&Value::Bool(true)) {
            json!({
                "status": "saved",
                "savedAs": "channel memory",
                "note": "This channel is isolated: the members of this channel see the memory here, and your other chats do not.",
            })
        } else {
            result
        }));
    }
    if AGENT_MEMORY_TOOLS.contains(&tool) {
        let agent = env.list_agents()?.into_iter().find(|agent| string(agent, "id") == Some(sender));
        if agent.is_some_and(|agent| agent.get("memory") == Some(&Value::Bool(false))) {
            return Ok(tool_failure(
                "CodeBot memory is off for you, so this tool does not work. Use a connected memory app instead, or tell the user that they can turn on CodeBot memory in your settings.",
            ));
        }
    }
    if AGENT_MEMORY_TOOLS.contains(&tool)
        && let Some(result) = env.memories_handle_tool(params, sender, env.turn_unfinished(turn_id)?)?
    {
        return Ok(result);
    }
    if !WAIT_TOOLS.contains(&tool) && !TASK_TOOLS.contains(&tool) {
        // The tools after the waits and the tasks (the data tools are the Rust tools engine's).
        return match tool {
            "react_to_user_message" => super::messages::react(cx, params, sender).await,
            "pin_message" => super::messages::pin(cx, params, sender).await,
            "send_message" => super::send::send_message(cx, params, sender).await,
            "interrupt_agent" => super::interrupt::handle(cx, params, sender).await,
            _ => family().await,
        };
    }

    let caller_task = env.task_for_thread(&execution)?;
    let routine_task = match &caller_task {
        Some(task) => env.is_routine_thread(task)?,
        None => false,
    };
    let in_execution = env.is_execution_thread(&execution)? && !routine_task;
    let caller = json!({
        "agentId": sender,
        "inExecutionThread": in_execution,
        "requesterIds": turn::member_requesters(cx, sender, turn_id)?,
    });
    let side_task = match &caller_task {
        Some(task) if in_execution => env.is_side_thread(sender, task)?,
        _ => false,
    };
    let wait_caller = json!({ "agentId": sender, "inExecutionThread": in_execution && !side_task });
    if tool == "list_waits" {
        let audience = share::audience(env, sender, thread_id, turn_id)?;
        if share::limited_turn(env, sender, &audience)? {
            return list_own_waits(cx, params, &wait_caller, sender, caller_task.as_deref());
        }
    }
    if WAIT_TOOLS.contains(&tool)
        && let Some(result) = env.waits_handle_tool(params, &wait_caller)?
    {
        return Ok(result);
    }
    if TASK_TOOLS.contains(&tool)
        && let Some(result) = env.tasks_handle_tool(params, &caller).await?
    {
        if result.get("success") == Some(&Value::Bool(true)) {
            env.started_task(turn_id)?;
        }
        return Ok(result);
    }
    family().await
}

/// `list_waits` in a limited turn: only the waits of this agent that belong to the chat of the caller.
fn list_own_waits(cx: &Cx<'_>, params: &Value, caller: &Value, sender: &str, own_task: Option<&str>) -> Res<Value> {
    let env = cx.env;
    let other = params
        .get("arguments")
        .and_then(|a| a.get("agentId"))
        .and_then(Value::as_str)
        .is_some_and(|id| id != sender);
    if other {
        return Ok(tool_failure(share::CLOSED_TEXT));
    }
    let Some(mut result) = env.waits_handle_tool(params, caller)? else { return Ok(tool_failure(share::CLOSED_TEXT)) };
    let Some(text) = result.get("contentItems").and_then(|items| items.get(0)).and_then(|item| item.get("text")).and_then(Value::as_str) else {
        return Ok(result);
    };
    let Ok(mut listed) = serde_json::from_str::<Value>(text) else { return Ok(result) };
    let waits = listed.get("waits").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut kept = Vec::new();
    for wait in waits {
        let request = wait.get("requestMessageId").and_then(Value::as_str).unwrap_or_default();
        let task = if request.is_empty() { None } else { env.task_id_for_delivery(request)? };
        if task.as_deref() == own_task {
            kept.push(wait);
        }
    }
    listed["waits"] = Value::Array(kept);
    if let Some(item) = result.get_mut("contentItems").and_then(|items| items.get_mut(0)) {
        item["text"] = Value::String(listed.to_string());
    }
    Ok(result)
}

/// `routine_no_update`.
async fn routine_no_update(
    cx: &Cx<'_>,
    params: &Value,
    sender: &str,
    execution: &str,
    channel_id: Option<&str>,
) -> Res<Value> {
    let env = cx.env;
    let turn_id = param(params, "turnId");
    let channel_run = match channel_id {
        Some(channel) => env.routine_run_part(channel, sender, turn_id).await.unwrap_or(None),
        None => None,
    };
    let part = channel_run.as_ref().and_then(|run| string(run, "part"));
    if part == Some("member") {
        return Ok(tool_failure(
            "In a channel routine run, only the owner of the request can end the run with nothing to report. Give your result as usual.",
        ));
    }
    let shown_to_owner =
        part == Some("owner") && channel_run.as_ref().and_then(|run| run.get("quiet")) != Some(&Value::Bool(true));
    let paused_turn = cx.state.routine_run_turn(turn_id);
    if !shown_to_owner
        && let Some(paused_turn) = paused_turn.filter(|turn| !turn.paused.is_empty())
    {
        let mut results = Vec::new();
        for pause in &paused_turn.paused {
            results.push(env.resume_after_run_pause(&pause.to_json(), params)?);
        }
        let mut still_paused = Vec::new();
        for pause in paused_turn.paused {
            let inactive = env.routines_list_for(&pause.agent_id)?.iter().any(|routine| {
                string(routine, "id") == Some(pause.routine_id.as_str()) && routine.get("active") != Some(&Value::Bool(true))
            });
            if inactive {
                still_paused.push(pause);
            }
        }
        let kept = !still_paused.is_empty();
        cx.state.note_routine_run_turn(turn_id, RoutineRunTurn { ended: paused_turn.ended, paused: still_paused });
        return Ok(tool_failure(&if kept {
            "You paused this routine, and it stays paused. Give a short report that says that the routine is paused, and that the user can turn it on again.".to_string()
        } else {
            format!(
                "Nothing to report is not a stop condition{}. When the task says to stop this routine now, pause it again and give a short report that says that it stopped and why. Otherwise call this tool again.",
                if results.iter().any(|result| result == "resumed") { ", so this routine is on again" } else { "" }
            )
        }));
    }
    let outcome = if shown_to_owner {
        Some("shown".to_string())
    } else {
        env.request_no_update(sender, execution, turn_id, part == Some("owner")).await?
    };
    let Some(outcome) = outcome else {
        return Ok(tool_failure(
            "Use this tool only in a routine run, for a teammate's message (an update that wants no answer, or a request after your reply to it), or when your background work wakes you again after your report. Give your answer as usual.",
        ));
    };
    if outcome == "unanswered" {
        return Ok(tool_failure(
            "Send your result to the teammate who asked with codebot.send_message first, then call this tool again.",
        ));
    }
    if outcome == "quiet"
        && env
            .find_deliveries_by_turn(sender, turn_id)?
            .iter()
            .any(|context| context.pointer("/delivery/sender/kind").and_then(Value::as_str) == Some("routine"))
    {
        turn::end_routine_run_turn(cx, params, RunEnd::Quiet)?;
    }
    Ok(tool_result(&if outcome == "quiet" {
        let note = if cx.client.provider() == "antigravity" && channel_run.is_none() {
            format!(
                "This turn ends without a message or a notification. End your turn now with only {ROUTINE_NO_UPDATE_MARKER} as your answer: no other text."
            )
        } else {
            QUIET_NOTE.to_string()
        };
        json!({ "status": "quiet", "note": note })
    } else {
        json!({ "status": "shown", "note": "Someone waits for this answer. Report the result as usual." })
    }))
}
