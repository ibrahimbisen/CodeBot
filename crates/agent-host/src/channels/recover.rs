use super::commands::publish;
use super::complete::complete;
use super::dispatch::{release_held_agents, wake};
use super::store::{active_assignment, store};
use super::writes::ChannelChange;
use crate::error::AgentResult;
use crate::host::AgentHost;
use crate::texts;
use codebot_db::schema::parse_iso_millis;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::Arc;

pub(crate) const LATE_START_MS: i64 = 10 * 60 * 1000;

fn s<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

fn asked_long_ago(host: &AgentHost, channel_id: &str, task: &Value) -> AgentResult<bool> {
    let channels = store(host);
    let Some(request) = channels.message(channel_id, s(task, "requestMessageId"))? else { return Ok(false) };
    let person = request["author"]["kind"] == "member" && !s(&request["author"], "id").starts_with("agent:");
    let Some(asked) = parse_iso_millis(s(&request["message"], "createdAt")) else { return Ok(false) };
    let now = parse_iso_millis(&channels.now()).unwrap_or(asked);
    Ok(person && now - asked > LATE_START_MS)
}

fn pause(host: &Arc<AgentHost>, channel_id: &str, assignment: Option<&Value>, task: Option<&Value>, reason: &str) -> AgentResult<()> {
    let channels = store(host);
    let mut change = ChannelChange::default();
    if let Some(assignment) = assignment {
        let mut ended = assignment.clone();
        ended["state"] = json!("interrupted");
        change.assignments.push(ended);
    }
    if let Some(task) = task {
        let mut paused = task.clone();
        paused["state"] = json!("paused");
        paused["error"] = json!(reason);
        change.tasks.push(paused);
    }
    channels.update(&channels.channel(channel_id)?, change, None).map(drop)
}

fn settle_unrun(host: &Arc<AgentHost>, channel_id: &str, assignment: &Value, delivery: Option<&Value>, task: Option<&Value>) -> AgentResult<()> {
    let channels = store(host);
    let turn_id = delivery.map(|delivery| s(delivery, "turnId")).unwrap_or_default();
    let current = task.filter(|task| task["revision"] == assignment["taskRevision"] || task["revision"] == assignment["pendingRevision"]);
    if delivery.is_some_and(|delivery| delivery["status"] == "completed") && !turn_id.is_empty() && assignment["pendingRevision"].is_null() {
        let mut ended = assignment.clone();
        ended["turnId"] = json!(turn_id);
        let tasks = current
            .map(|task| {
                let mut running = task.clone();
                running["state"] = json!("running");
                vec![running]
            })
            .unwrap_or_default();
        channels.update(&channels.channel(channel_id)?, ChannelChange { assignments: vec![ended], tasks, ..ChannelChange::default() }, None)?;
        return complete(host, channel_id, turn_id, "completed");
    }
    pause(host, channel_id, Some(assignment), current, &texts::text("error.backend.channelTurnUnconfirmed"))
}

fn recover_channel(host: &Arc<AgentHost>, channel_id: &str, archived: bool) -> AgentResult<()> {
    let channels = store(host);
    let tasks = channels.tasks(channel_id)?;
    let late = texts::text("error.backend.channelStartTooLate");
    let mut held: HashSet<String> = HashSet::new();
    for mut assignment in channels.assignments(channel_id)?.into_iter().filter(active_assignment) {
        held.insert(s(&assignment, "taskId").to_string());
        let task = tasks.iter().find(|task| task["id"] == assignment["taskId"]);
        let context = match s(&assignment, "deliveryId") {
            "" => host.mailbox().with(|mailbox| mailbox.delivery_for_key(&format!("channel-assignment:{}", s(&assignment, "id"))))?,
            id => host.mailbox().with(|mailbox| mailbox.get_delivery(id))?,
        };
        let delivery = context.as_ref().map(|context| &context["delivery"]);
        if let Some(delivery) = delivery.filter(|_| s(&assignment, "deliveryId").is_empty()) {
            assignment["deliveryId"] = delivery["id"].clone();
            channels.update(&channels.channel(channel_id)?, ChannelChange { assignments: vec![assignment.clone()], ..ChannelChange::default() }, None)?;
        }
        let status = delivery.map(|delivery| s(delivery, "status")).unwrap_or_default();
        if matches!(status, "starting" | "running") {
            continue;
        }
        let waits = status == "queued" && !archived && task.is_some_and(|task| task["state"] == "queued" && task["revision"] == assignment["taskRevision"]);
        let too_late = waits && task.map_or(Ok(false), |task| asked_long_ago(host, channel_id, task))?;
        if waits && !too_late {
            continue;
        }
        if status == "queued" {
            host.mailbox().with(|mailbox| mailbox.cancel_now(s(&assignment, "agentId"), s(&assignment, "deliveryId")))?;
        }
        if too_late {
            pause(host, channel_id, Some(&assignment), task, &late)?;
        } else {
            settle_unrun(host, channel_id, &assignment, delivery, task)?;
        }
    }
    if !archived {
        for task in channels.tasks(channel_id)? {
            let unassigned = task["state"] == "queued" && !held.contains(s(&task, "id"));
            if unassigned && asked_long_ago(host, channel_id, &task)? {
                pause(host, channel_id, None, Some(&task), &late)?;
            } else if task["state"] == "paused" && s(&task, "error").is_empty() {
                pause(host, channel_id, None, Some(&task), &texts::text("error.backend.channelTaskStopped"))?;
            }
        }
    }
    publish(host, channel_id)
}

pub fn recover(host: &Arc<AgentHost>) -> AgentResult<()> {
    let channels = store(host);
    let archived = channels.archived_ids()?;
    for channel_id in channels.ids()? {
        let open = channels.tasks(&channel_id)?.iter().any(|task| !matches!(s(task, "state"), "completed" | "cancelled" | "failed"));
        if !open && channels.assignments_in_states(&channel_id, super::store::ACTIVE_ASSIGNMENT_STATES)?.is_empty() {
            continue;
        }
        if let Err(error) = recover_channel(host, &channel_id, archived.contains(&channel_id)) {
            super::hooks(host).error(&error.message);
        }
    }
    wake(host, None)
}

pub fn settle_agent_deliveries(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<()> {
    let settled = settle_ended(host, agent_id);
    release_held_agents(host, &[agent_id.to_string()])?;
    settled
}

fn settle_ended(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<()> {
    let channels = store(host);
    for channel_id in channels.ids()? {
        let open = channels.assignments_in_states(&channel_id, super::store::ACTIVE_ASSIGNMENT_STATES)?;
        let mut settled = false;
        for assignment in open.iter().filter(|assignment| s(assignment, "agentId") == agent_id && !s(assignment, "deliveryId").is_empty()) {
            let context = host.mailbox().with(|mailbox| mailbox.get_delivery(s(assignment, "deliveryId")))?;
            let Some(context) = context else { continue };
            let delivery = &context["delivery"];
            if matches!(s(delivery, "status"), "queued" | "starting" | "running") {
                continue;
            }
            let task = channels.tasks(&channel_id)?.into_iter().find(|task| task["id"] == assignment["taskId"]);
            settle_unrun(host, &channel_id, assignment, Some(delivery), task.as_ref())?;
            settled = true;
        }
        if settled {
            publish(host, &channel_id)?;
        }
    }
    Ok(())
}
