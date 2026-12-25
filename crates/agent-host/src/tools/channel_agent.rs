//! The channel tools of an agent outside a channel task: `create_channel` and `update_channel`
//! (`handleChannelAgentTool`, channel-agent-tools.ts), `list_channels`' targets and `send_to_channel`'s handoff
//! (`ChannelService.handoffTargets`, `handoff`, `agentSave`, `agentActor`).
use super::env::Res;
use super::host_env::HostEnv;
use super::schema::{Z, boolean, one_of, trimmed};
use crate::channels::commands::{committed, member_name, serialize};
use crate::channels::store::store;
use crate::contracts::{IDENTIFIER_LIMIT, PATH_LIMIT, is_avatar_hue};
use crate::error::AgentError;
use crate::host::AgentHost;
use crate::lifecycle::inputs::AvatarImage;
use codebot_runtime::tools::zod::S;
use codebot_runtime::tools::{ToolError, tool_call_idempotency_key, tool_result};
use serde_json::{Value, json};
use std::sync::Arc;

const AGENT_NAME: usize = 80;
const AGENT_TITLE: usize = 120;
const AGENT_DESCRIPTION: usize = 2_000;
const AGENTS: usize = 100;
const CHANNEL_ICON_NAMES: &[&str] = &[
    "megaphone", "chart", "lifebuoy", "search", "briefcase", "code", "globe", "mail", "calendar", "gift", "palette",
    "brain", "book", "sparkles", "star", "zap", "shield", "store", "workflow", "card",
];
const UNKNOWN_CHANNEL: &str = "No channel has that channelId. Call codebot.list_channels.";
const OWN_CHANNEL_IN_TASK: &str = "update_channel does not change the channel of your current task. For this channel, use channel_add_member, channel_remove_member and channel_set_instructions.";
pub(crate) const HANDOFF_AUTHOR_PREFIX: &str = "agent:";

fn failed(message: impl Into<String>) -> ToolError {
    ToolError::Failed(message.into())
}

fn agent_failed(error: AgentError) -> ToolError {
    ToolError::Failed(error.message)
}

fn s<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn trimmed_max(max: usize) -> Z {
    Z::S(S::Str { trim: true, min: None, max: Some(max), pattern: None })
}

fn agent_ids() -> Z {
    Z::array(trimmed(1, IDENTIFIER_LIMIT), None, Some(AGENTS)).refine(
        |ids| {
            let list = ids.as_array().cloned().unwrap_or_default();
            list.iter().enumerate().all(|(index, id)| !list[..index].contains(id))
        },
        "Pass each agent id once.",
    )
}

fn icon() -> Z {
    Z::strict(vec![
        ("name", one_of(CHANNEL_ICON_NAMES)),
        ("hue", Z::S(S::Num { int: true, gt: None, gte: None, max: None }).refine(|v| is_avatar_hue(Some(v)), "Invalid hue.")),
    ])
}

fn create_schema() -> Z {
    Z::strict(vec![
        ("name", trimmed(1, AGENT_NAME)),
        ("title", trimmed_max(AGENT_TITLE).opt()),
        ("instructions", trimmed_max(AGENT_DESCRIPTION).opt()),
        ("memberAgentIds", Z::array(trimmed(1, IDENTIFIER_LIMIT), Some(1), Some(AGENTS)).refine(
            |ids| {
                let list = ids.as_array().cloned().unwrap_or_default();
                list.iter().enumerate().all(|(index, id)| !list[..index].contains(id))
            },
            "Pass each agent id once.",
        )),
        ("leadAgentId", trimmed(1, IDENTIFIER_LIMIT).opt()),
        ("isolated", boolean().opt()),
        ("icon", icon().opt()),
        ("imagePath", trimmed(1, PATH_LIMIT).opt()),
    ])
    .refine(|args| args.get("icon").is_none() || args.get("imagePath").is_none(), "Use icon or imagePath, not both.")
}

fn update_schema() -> Z {
    Z::strict(vec![
        ("channelId", trimmed(1, IDENTIFIER_LIMIT)),
        ("name", trimmed(1, AGENT_NAME).opt()),
        ("title", trimmed_max(AGENT_TITLE).opt()),
        ("instructions", trimmed_max(AGENT_DESCRIPTION).opt()),
        ("addMemberAgentIds", agent_ids().opt()),
        ("removeMemberAgentIds", agent_ids().opt()),
        ("leadAgentId", trimmed(1, IDENTIFIER_LIMIT).nullable().opt()),
        ("isolated", boolean().opt()),
        ("icon", icon().nullable().opt()),
        ("imagePath", trimmed(1, PATH_LIMIT).nullable().opt()),
        ("archived", boolean().opt()),
    ])
    .refine(
        |args| matches!(args.get("icon"), None | Some(Value::Null)) || args.get("imagePath").is_none(),
        "Use icon or imagePath, not both.",
    )
    .refine(
        |args| args.as_object().is_some_and(|object| object.keys().any(|key| key != "channelId")),
        "At least one channel change is required.",
    )
}

fn parse(schema: &Z, params: &Value) -> Res<Value> {
    schema.safe_parse_reporting(params.get("arguments")).map_err(|issues| super::errors::invalid(issues, true))
}

/// `agentActor(agentId)`.
pub fn agent_actor(host: &AgentHost, agent_id: &str) -> Value {
    json!({ "id": format!("{HANDOFF_AUTHOR_PREFIX}{agent_id}"), "name": member_name(host, agent_id) })
}

/// `ChannelService.handoff(input)`: the channel.
pub async fn handoff(host: &Arc<AgentHost>, input: &Value) -> Result<Value, AgentError> {
    let mut recipients: Vec<Value> = Vec::new();
    for id in input["recipientAgentIds"].as_array().into_iter().flatten() {
        if !recipients.contains(id) {
            recipients.push(id.clone());
        }
    }
    let mut command = json!({
        "type": "handoff",
        "operationId": input["operationId"],
        "channelId": input["channelId"],
        "text": input["text"],
        "recipientAgentIds": recipients,
        "sourcePaths": input.get("sourcePaths").cloned().unwrap_or(json!([])),
        "senderAgentId": input["senderAgentId"],
    });
    if let Some(task) = input.get("senderTaskId").and_then(Value::as_str).filter(|task| !task.is_empty()) {
        command["senderTaskId"] = json!(task);
    }
    let actor = agent_actor(host, s(input, "senderAgentId"));
    let channel_id = s(input, "channelId").to_string();
    if !store(host).exists(&channel_id)? || !crate::channels::people::people(&store(host).channel(&channel_id)?).is_empty() {
        return Err(AgentError::new(UNKNOWN_CHANNEL));
    }
    serialize(host, &channel_id, move |host| async move {
        crate::channels::apply::apply(&host, command, actor, Vec::new()).await
    })
    .await
}

/// `agentSave(input, draftOf)`.
async fn agent_save(
    host: &Arc<AgentHost>,
    channel_id: &str,
    operation_id: &str,
    agent_id: &str,
    create: bool,
    draft_of: impl FnOnce(&Arc<AgentHost>, Option<&Value>) -> Result<Value, String> + Send + 'static,
) -> Res<Value> {
    let (channel, operation, agent) = (channel_id.to_string(), operation_id.to_string(), agent_id.to_string());
    let outcome = serialize(host, channel_id, move |host| async move {
        let channels = store(&host);
        let stored = if channels.exists(&channel)? { Some(channels.channel(&channel)?) } else { None };
        let actor = agent_actor(&host, &agent);
        let done = committed(&host, s(&actor, "id"), &operation)?;
        let draft = match (&stored, done) {
            (Some(stored), true) => stored.clone(),
            _ => match draft_of(&host, stored.as_ref()) {
                Ok(draft) => draft,
                Err(message) => return Ok(Err(message)),
            },
        };
        let mut command = json!({ "type": "save", "operationId": operation, "channelId": channel, "draft": draft });
        if !create {
            command["update"] = json!(true);
        }
        crate::channels::apply::apply(&host, command, actor, Vec::new()).await.map(Ok)
    })
    .await
    .map_err(agent_failed)?;
    outcome.map_err(failed)
}

fn agents(host: &AgentHost) -> Vec<Value> {
    crate::channels::hooks(host).agents()
}

fn require_available(agents: &[Value], id: &str) -> Result<(), String> {
    if agents.iter().any(|agent| s(agent, "id") == id) {
        Ok(())
    } else {
        Err(super::agents::unknown_agent_message(id, agents))
    }
}

fn strings(value: Option<&Value>) -> Vec<String> {
    value.and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect()
}

fn with_icon(draft: &mut Value, args: &Value) {
    if let Some(icon) = args.get("icon") {
        draft["icon"] = icon.clone();
    }
    if let Some(isolated) = args.get("isolated") {
        draft["isolated"] = isolated.clone();
    }
}

fn created_draft(args: &Value, agents: &[Value]) -> Result<Value, String> {
    let members = strings(args.get("memberAgentIds"));
    for id in &members {
        require_available(agents, id)?;
    }
    let lead = args.get("leadAgentId").and_then(Value::as_str).map(str::to_string).or_else(|| members.first().cloned());
    if let Some(lead) = &lead {
        if !members.contains(lead) {
            return Err("leadAgentId must be one of memberAgentIds.".into());
        }
    }
    let mut draft = json!({
        "name": args["name"],
        "title": args.get("title").cloned().unwrap_or(json!("")),
        "instructions": args.get("instructions").cloned().unwrap_or(json!("")),
        "members": members.iter().map(|id| json!({ "agentId": id })).collect::<Vec<_>>(),
        "leadAgentId": lead,
    });
    with_icon(&mut draft, args);
    Ok(draft)
}

fn updated_draft(stored: Option<&Value>, args: &Value, agents: &[Value]) -> Result<Value, String> {
    let Some(stored) = stored else {
        return Err(UNKNOWN_CHANNEL.into());
    };
    let removed = strings(args.get("removeMemberAgentIds"));
    let mut members: Vec<Value> = stored["members"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|member| !removed.iter().any(|id| id == s(member, "agentId")))
        .cloned()
        .collect();
    for id in strings(args.get("addMemberAgentIds")) {
        if removed.contains(&id) || members.iter().any(|member| s(member, "agentId") == id) {
            continue;
        }
        require_available(agents, &id)?;
        members.push(json!({ "agentId": id }));
    }
    if members.len() > AGENTS {
        return Err(format!("A channel has at most {AGENTS} members."));
    }
    let lead = match args.get("leadAgentId") {
        Some(lead) => lead.clone(),
        None => match stored["leadAgentId"].as_str() {
            Some(lead) if removed.iter().any(|id| id == lead) => Value::Null,
            _ => stored["leadAgentId"].clone(),
        },
    };
    if let Some(lead) = lead.as_str() {
        if !members.iter().any(|member| s(member, "agentId") == lead) {
            return Err("leadAgentId must be a member of the channel after this change.".into());
        }
    }
    let field = |key: &str| args.get(key).cloned().unwrap_or_else(|| stored[key].clone());
    let mut draft = json!({
        "name": field("name"),
        "title": field("title"),
        "instructions": field("instructions"),
        "members": members,
        "leadAgentId": lead,
    });
    with_icon(&mut draft, args);
    Ok(draft)
}

/// `createdChannelId(params)`: a v4-shaped id from the call.
fn created_channel_id(params: &Value) -> String {
    use sha2::{Digest, Sha256};
    let key = tool_call_idempotency_key(s(params, "threadId"), s(params, "turnId"), s(params, "callId"));
    let hex: String = Sha256::digest(format!("create_channel:{key}").as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
    format!("{}-{}-8{}-a{}-{}", &hex[0..8], &hex[8..12], &hex[13..16], &hex[17..20], &hex[20..32])
}

fn channel_result(channel: &Value, agents: &[Value]) -> Value {
    let name = |id: &str| agents.iter().find(|agent| s(agent, "id") == id).map_or(id.to_string(), |agent| s(agent, "name").to_string());
    let members: Vec<Value> = channel["members"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|member| json!({ "agentId": member["agentId"], "name": name(s(member, "agentId")) }))
        .collect();
    json!({
        "id": channel["id"],
        "name": channel["name"],
        "title": channel["title"],
        "instructions": channel["instructions"],
        "members": members,
        "leadAgentId": channel["leadAgentId"],
        "isolated": channel["isolated"] == true,
        "icon": channel.get("icon").cloned().unwrap_or(Value::Null),
        "hasImage": !s(channel, "imageUrl").is_empty(),
        "archived": channel["archived"],
    })
}

async fn set_image(host: &Arc<AgentHost>, channel_id: &str, image: Option<AvatarImage>) -> Res<Value> {
    crate::channels::images::set_image(host, channel_id, image).await.map_err(agent_failed)
}

/// `handleChannelAgentTool(params, senderAgentId, { taskChannelId })`.
pub async fn handle(env: &HostEnv, params: &Value, sender: &str, task_channel_id: Option<&str>) -> Res<Value> {
    let host = env.host();
    let listed = agents(host);
    let Some(caller) = listed.iter().find(|agent| s(agent, "id") == sender) else {
        return Err(failed("The calling agent no longer exists."));
    };
    let workspace = s(caller, "workspacePath").to_string();
    let operation_id = tool_call_idempotency_key(s(params, "threadId"), s(params, "turnId"), s(params, "callId"));
    let picture = |path: Option<&Value>| -> Res<Option<Option<AvatarImage>>> {
        match path {
            None => Ok(None),
            Some(Value::Null) => Ok(Some(None)),
            Some(path) => super::profile::load_avatar(host, sender, path.as_str().unwrap_or_default(), &workspace)
                .map(|(mime_type, bytes)| Some(Some(AvatarImage { mime_type, bytes })))
                .map_err(failed),
        }
    };

    if s(params, "tool") == "create_channel" {
        let args = parse(&create_schema(), params)?;
        let image = picture(args.get("imagePath"))?.flatten();
        let channel_id = created_channel_id(params);
        let draft_args = args.clone();
        let mut channel = agent_save(host, &channel_id, &operation_id, sender, true, move |host, _| {
            created_draft(&draft_args, &agents(host))
        })
        .await?;
        if let Some(image) = image {
            channel = set_image(host, &channel_id, Some(image)).await.map_err(|_| {
                failed(format!(
                    "Channel {channel_id} was created, but its picture was not saved. To try again, call codebot.update_channel with that channelId and imagePath."
                ))
            })?;
        }
        return Ok(tool_result(&json!({ "status": "created", "channel": channel_result(&channel, &listed) })));
    }

    let args = parse(&update_schema(), params)?;
    let channel_id = s(&args, "channelId").to_string();
    if Some(channel_id.as_str()) == task_channel_id {
        return Err(failed(OWN_CHANNEL_IN_TASK));
    }
    let image = picture(args.get("imagePath"))?;
    let channels = store(host);
    if !channels.exists(&channel_id).map_err(agent_failed)?
        || !crate::channels::people::people(&channels.channel(&channel_id).map_err(agent_failed)?).is_empty()
    {
        return Err(failed(UNKNOWN_CHANNEL));
    }
    let actor = agent_actor(host, sender);
    let archived = args.get("archived").and_then(Value::as_bool);
    let changes_draft = args
        .as_object()
        .is_some_and(|object| object.keys().any(|key| !matches!(key.as_str(), "channelId" | "archived" | "imagePath")));
    let stored = channels.channel(&channel_id).map_err(agent_failed)?;
    if archived == Some(true)
        && stored["archived"] != true
        && channels.tasks(&channel_id).map_err(agent_failed)?.iter().any(|task| task["state"] == "running")
    {
        return Err(failed(crate::texts::text("error.backend.channelArchiveRunning")));
    }
    if archived == Some(false) && stored["archived"] == true {
        if changes_draft {
            updated_draft(Some(&stored), &args, &listed).map_err(failed)?;
        }
        let command = json!({ "type": "restore", "operationId": format!("{operation_id}:restore"), "channelId": channel_id });
        crate::channels::apply::command(host, command, actor.clone()).await.map_err(agent_failed)?;
    }
    let mut channel = if changes_draft {
        let draft_args = args.clone();
        agent_save(host, &channel_id, &operation_id, sender, false, move |host, stored| {
            updated_draft(stored, &draft_args, &agents(host))
        })
        .await?
    } else {
        channels.channel(&channel_id).map_err(agent_failed)?
    };
    match image {
        Some(Some(image)) => channel = set_image(host, &channel_id, Some(image)).await?,
        Some(None) => {
            if !s(&channel, "imageUrl").is_empty() {
                channel = set_image(host, &channel_id, None).await?;
            }
        }
        None if matches!(args.get("icon"), Some(icon) if !icon.is_null()) && !s(&channel, "imageUrl").is_empty() => {
            channel = set_image(host, &channel_id, None).await?;
        }
        None => {}
    }
    if archived == Some(true) && channel["archived"] != true {
        let command = json!({ "type": "archive", "operationId": format!("{operation_id}:archive"), "channelId": channel_id });
        channel = crate::channels::apply::command(host, command, actor).await.map_err(agent_failed)?;
    }
    Ok(tool_result(&json!({ "status": "updated", "channel": channel_result(&channel, &listed) })))
}

/// `#runningTask(channelId, agentId, turnId)`: `(task, tasks)` of the running assignment of the turn.
fn running_task(host: &AgentHost, channel_id: &str, agent_id: &str, turn_id: &str) -> Res<(Value, Vec<Value>)> {
    let channels = store(host);
    let channel = channels.channel(channel_id).map_err(agent_failed)?;
    crate::channels::builders::require_member(host, &channel, agent_id).map_err(agent_failed)?;
    let assignment = channels
        .assignments(channel_id)
        .map_err(agent_failed)?
        .into_iter()
        .find(|item| s(item, "agentId") == agent_id && s(item, "turnId") == turn_id && crate::channels::active_assignment(item));
    let Some(assignment) = assignment.filter(|_| channel["archived"] != true) else {
        return Err(failed("The channel assignment is no longer active."));
    };
    let tasks = channels.tasks(channel_id).map_err(agent_failed)?;
    match tasks.iter().find(|item| item["id"] == assignment["taskId"]) {
        Some(task) if task["revision"] == assignment["taskRevision"] && task["state"] == "running" => {
            Ok((task.clone(), tasks.clone()))
        }
        _ => Err(failed("The channel task has changed.")),
    }
}

fn local_requester(env: &HostEnv, channel_id: &str, task: &Value, tasks: &[Value]) -> Res<Option<Value>> {
    use super::env::ToolEnv;
    let person = crate::channels::builders::requester(env.host(), channel_id, task, tasks).map_err(agent_failed)?;
    match person {
        Some(person) if !env.remote_person(s(&person, "id"))? => Ok(Some(person)),
        _ => Ok(None),
    }
}

/// `requestedByLocalPerson(channelId, agentId, turnId)`.
pub fn requested_by_local_person(env: &HostEnv, channel_id: &str, agent_id: &str, turn_id: &str) -> Res<bool> {
    let (task, tasks) = running_task(env.host(), channel_id, agent_id, turn_id)?;
    Ok(local_requester(env, channel_id, &task, &tasks)?.is_some())
}

/// `holdsKeyToken(text, value)`.
fn holds_key_token(text: &str, value: &str) -> bool {
    let key_character = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '+' | '/' | '~' | '.');
    if value.encode_utf16().count() < 8 {
        return false;
    }
    let mut from = 0;
    while let Some(found) = text[from..].find(value) {
        let at = from + found;
        let before = text[..at].chars().next_back();
        let rest = &text[at + value.len()..];
        let mut after_chars = rest.chars();
        let after = match after_chars.next() {
            Some('.') => after_chars.next(),
            other => other,
        };
        if !before.is_some_and(key_character) && !after.is_some_and(key_character) {
            return true;
        }
        from = at + value.chars().next().map_or(1, char::len_utf8);
    }
    false
}

/// `localRequestHolds(channelId, agentId, turnId, value)`.
pub fn local_request_holds(env: &HostEnv, channel_id: &str, agent_id: &str, turn_id: &str, value: &str) -> Res<bool> {
    let (task, tasks) = running_task(env.host(), channel_id, agent_id, turn_id)?;
    if local_requester(env, channel_id, &task, &tasks)?.is_none() {
        return Ok(false);
    }
    let Some(root) = tasks.iter().find(|item| item["id"] == task["rootTaskId"]) else {
        return Ok(false);
    };
    let request = store(env.host()).message(channel_id, s(root, "requestMessageId")).map_err(agent_failed)?;
    Ok(request.is_some_and(|request| holds_key_token(request["text"].as_str().or_else(|| request.pointer("/message/text").and_then(Value::as_str)).unwrap_or_default(), value)))
}

/// `routineRunPart(channelId, agentId, turnId)`.
pub fn routine_run_part(host: &AgentHost, channel_id: &str, agent_id: &str, turn_id: &str) -> Res<Option<Value>> {
    let (task, tasks) = running_task(host, channel_id, agent_id, turn_id)?;
    let Some(root) = tasks.iter().find(|item| item["id"] == task["rootTaskId"]) else {
        return Ok(None);
    };
    let request = store(host).message(channel_id, s(root, "requestMessageId")).map_err(agent_failed)?;
    let routine = request.as_ref().is_some_and(|request| {
        request.pointer("/author/kind") == Some(&json!("member"))
            && request.pointer("/author/id").and_then(Value::as_str).is_some_and(|id| id.starts_with("routine:"))
    });
    if !routine {
        return Ok(None);
    }
    let quiet = crate::channel_routines::quiet_run(host, s(root, "requestMessageId"));
    Ok(Some(json!({ "part": if task["parentTaskId"].is_null() { "owner" } else { "member" }, "quiet": quiet })))
}
