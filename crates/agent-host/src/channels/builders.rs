//! The small builders and parsers of `ChannelService` that `apply` and the routing turn share: `newTask`, `dispatch`
//! (the lead's "Assigned to ..." line), `descendants`, `sameRequest`, `requireMember`, `#recipients`, `#typedAddress`
//! and `leadingAddress` (`packages/contracts/src/chat-tag-references.ts`).
use super::commands::{member_name, message};
use super::contract::CHANNEL_ROUTING_EVENT_ITEM_TYPE_PREFIX;
use super::store::store;
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use codebot_runtime::display_references::{ChatTagReference, chat_tag_references};
use codebot_runtime::js_text::{is_js_space, js_regex};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::OnceLock;

/// `TASK_EXPECTED_RESULT`.
pub const TASK_EXPECTED_RESULT: &str = "Complete the requested work and report the result.";

/// `newTask(channelId, messageId, instruction, ownerAgentId)`.
pub fn new_task(host: &AgentHost, channel_id: &str, message_id: &str, instruction: &str, owner: Option<&str>) -> Value {
    let id = store(host).uuid();
    json!({
        "id": id,
        "channelId": channel_id,
        "parentTaskId": null,
        "rootTaskId": id,
        "ownerAgentId": owner,
        "requestMessageId": message_id,
        "instruction": instruction,
        "attachmentDraftIds": [],
        "expectedResult": TASK_EXPECTED_RESULT,
        "sourceMessageIds": [message_id],
        "dependencies": [],
        "resources": [],
        "state": "queued",
        "revision": 0,
        "assignmentCount": 0,
        "error": null,
    })
}

/// `dispatch(channelId, taskId, lead, action, targetAgentId)`: the lead's line that says who takes the task.
pub fn dispatch_message(host: &AgentHost, channel_id: &str, task_id: &str, lead: &Value, action: &str, target: &str) -> Value {
    let name = member_name(host, target);
    let text = if action == "assigned" { format!("Assigned to {name}.") } else { format!("Continuing existing work with {name}.") };
    let author = json!({ "kind": "agent", "id": lead["id"], "name": lead["name"] });
    let id = store(host).uuid();
    let item_type = format!("{CHANNEL_ROUTING_EVENT_ITEM_TYPE_PREFIX}{action}:{target}");
    message(host, channel_id, Some(task_id), author, &text, Some(id), Some(&item_type))
}

fn terminal(task: &Value) -> bool {
    super::commands::terminal(task)
}

/// `descendants(tasks, id)`: the task and what hangs below it, without the tasks that ended.
pub fn descendants(tasks: &[Value], id: &str) -> Vec<Value> {
    let mut selected: HashSet<String> = HashSet::from([id.to_string()]);
    loop {
        let mut changed = false;
        for task in tasks {
            let (Some(task_id), Some(parent)) = (task["id"].as_str(), task["parentTaskId"].as_str().filter(|parent| !parent.is_empty())) else { continue };
            if selected.contains(parent) && !selected.contains(task_id) {
                selected.insert(task_id.to_string());
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    tasks.iter().filter(|task| task["id"].as_str().is_some_and(|id| selected.contains(id)) && !terminal(task)).cloned().collect()
}

/// `sameRequest(task, other)`.
pub fn same_request(task: &Value, other: &Value) -> bool {
    let others = other["sourceMessageIds"].as_array().cloned().unwrap_or_default();
    task["sourceMessageIds"].as_array().into_iter().flatten().any(|id| others.contains(id))
}

/// `requireMember(channel, agentId)`.
pub fn require_member(host: &AgentHost, channel: &Value, agent_id: &str) -> AgentResult<()> {
    let member = channel["members"].as_array().into_iter().flatten().any(|member| member["agentId"].as_str() == Some(agent_id));
    let live = super::hooks(host).agents().iter().any(|agent| agent["id"].as_str() == Some(agent_id));
    if member && live { Ok(()) } else { Err(AgentError::text("error.backend.channelMemberRequired")) }
}

fn units(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

fn from_units(units: &[u16]) -> String {
    String::from_utf16_lossy(units)
}

/// `text.slice(from)` in UTF-16 units.
pub fn slice_from(text: &str, from: usize) -> String {
    let all = units(text);
    from_units(&all[from.min(all.len())..])
}

fn separators() -> &'static fancy_regex::Regex {
    static RE: OnceLock<fancy_regex::Regex> = OnceLock::new();
    RE.get_or_init(|| js_regex(r"^(?:[\s,]|and\b|&|@everyone(?![\p{L}\p{N}_'’-]))*", true, true))
}

/// `leadingAddress(value)`: the agents tagged at the start, whether `@everyone` is among them, and where the address ends.
pub fn leading_address(value: &str) -> (Vec<ChatTagReference>, bool, usize) {
    let all = units(value);
    let mut mentions = Vec::new();
    let (mut end, mut everyone) = (0usize, false);
    let references = chat_tag_references(value);
    for index in 0..=references.len() {
        let reference = references.get(index);
        let stop = reference.map_or(all.len(), |reference| reference.start).min(all.len());
        let gap = from_units(&all[end.min(stop)..stop]);
        let found = separators().find(&gap).ok().flatten().map(|found| found.as_str().to_string()).unwrap_or_default();
        everyone = everyone || found.to_lowercase().contains("@everyone");
        let Some(reference) = reference else { break };
        if !matches!(reference.kind.as_str(), "agent" | "quote") || found.encode_utf16().count() != gap.encode_utf16().count() {
            break;
        }
        if reference.kind == "agent" {
            mentions.push(reference.clone());
        }
        end = reference.end;
    }
    (mentions, everyone, end)
}

pub fn member_names(host: &AgentHost, eligible: &[String]) -> Vec<(String, String)> {
    super::hooks(host)
        .agents()
        .iter()
        .filter_map(|agent| {
            let id = agent["id"].as_str()?;
            let name = codebot_runtime::js_text::js_trim(agent["name"].as_str().unwrap_or_default()).to_string();
            (eligible.iter().any(|item| item == id) && !name.is_empty()).then(|| (id.to_string(), name))
        })
        .collect()
}

/// `#typedAddress(eligible, text)`: the members that the text names with `@name`, in order.
pub fn typed_address(host: &AgentHost, eligible: &[String], text: &str) -> Vec<String> {
    let mut members = member_names(host, eligible);
    let visiting: Vec<(String, String)> = super::visiting::names(host)
        .into_iter()
        .filter(|(_, name)| !members.iter().any(|(_, local)| local.to_lowercase() == name.to_lowercase()))
        .collect();
    let mut seen = HashSet::new();
    members.extend(visiting.into_iter().filter(|(_, name)| seen.insert(name.to_lowercase())));
    typed_names(&members, text).into_iter().filter(|id| eligible.contains(id)).collect()
}

pub fn typed_names(members: &[(String, String)], text: &str) -> Vec<String> {
    static AFTER: OnceLock<fancy_regex::Regex> = OnceLock::new();
    static LEAD: OnceLock<fancy_regex::Regex> = OnceLock::new();
    let after_name = AFTER.get_or_init(|| js_regex(r"^[\p{L}\p{N}_'’-]", true, false));
    let lead = LEAD.get_or_init(|| js_regex(r"^(?:[\s,&]|and\b)*", true, true));
    let mut found = Vec::new();
    let mut typed: String = text.trim_start_matches(is_js_space).to_string();
    while typed.starts_with('@') {
        let rest = units(&typed);
        let matches: Vec<&(String, String)> = members
            .iter()
            .filter(|(_, name)| {
                let length = name.encode_utf16().count();
                let head = from_units(&rest[1.min(rest.len())..(1 + length).min(rest.len())]);
                let after = from_units(&rest[(1 + length).min(rest.len())..]);
                head.to_lowercase() == name.to_lowercase() && !after_name.is_match(&after).unwrap_or(false)
            })
            .collect();
        let longest = matches.iter().map(|(_, name)| name.encode_utf16().count()).max().unwrap_or(0);
        let named: Vec<&&(String, String)> = matches.iter().filter(|(_, name)| name.encode_utf16().count() == longest).collect();
        let [only] = named.as_slice() else { break };
        found.push(only.0.clone());
        let remaining = from_units(&rest[(1 + longest).min(rest.len())..]);
        let cut = lead.find(&remaining).ok().flatten().map_or(0, |matched| matched.end());
        typed = remaining[cut..].to_string();
    }
    found
}

/// `#recipients(eligible, text, recipientAgentId)`.
pub fn recipients(host: &AgentHost, eligible: &[String], text: &str, recipient: Option<&str>) -> Vec<String> {
    let (mentions, everyone, end) = leading_address(text);
    let mentions: Vec<String> = mentions.into_iter().map(|mention| mention.id).filter(|id| eligible.contains(id)).collect();
    let mut out: Vec<String> = Vec::new();
    let mut add = |id: String| {
        if !out.contains(&id) {
            out.push(id);
        }
    };
    if let Some(recipient) = recipient.filter(|recipient| !recipient.is_empty()) {
        add(recipient.to_string());
    }
    let named = if !mentions.is_empty() || everyone { mentions } else { typed_address(host, eligible, &slice_from(text, end)) };
    named.into_iter().for_each(&mut add);
    if everyone {
        eligible.iter().cloned().for_each(&mut add);
    }
    out
}

/// `#requester(channelId, task, tasks)`: the person who asked for the work of the root task (none for a reply task).
pub fn requester(host: &AgentHost, channel_id: &str, task: &Value, tasks: &[Value]) -> AgentResult<Option<Value>> {
    if super::service::is_reply_task(task) {
        return Ok(None);
    }
    let Some(root) = tasks.iter().find(|item| item["id"] == task["rootTaskId"]) else { return Ok(None) };
    let request = store(host).message(channel_id, root["requestMessageId"].as_str().unwrap_or_default())?;
    Ok(super::dispatch::request_person(request.as_ref()))
}
