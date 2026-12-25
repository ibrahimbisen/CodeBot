//! The messages that the user sent in plan mode: Claude plans first and asks before it changes files. A message can wait
//! for a long time (a running turn, a used-up limit, a restart of the app), so the marks are kept in a file.
use crate::host::AgentHost;
use codebot_runtime::attention_prompts::plan_approve;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

const LIMIT: usize = 500;
const FILE: &str = "plan-mode-messages.json";
/// The question of the plan card (`plan_approval` of the Claude client).
const PLAN_QUESTION: &str = "plan";
/// What an agent without a plan mode of its own reads.
pub const NOTE: &str = "CodeBot note: The user sent this message in plan mode. Do not change files and do not run commands that change something. Read what you need, show your plan and end the turn. Start the work only after the user approves the plan.";

/// The ids of the messages, oldest first; `None` until the file was read.
#[derive(Default)]
pub struct PlanMode(Mutex<Option<VecDeque<String>>>);

fn path(host: &AgentHost) -> PathBuf {
    host.user_data().join(FILE)
}

fn read_file(host: &AgentHost) -> VecDeque<String> {
    let text = std::fs::read_to_string(path(host)).unwrap_or_default();
    serde_json::from_str(&text).unwrap_or_default()
}

fn write_file(host: &AgentHost, ids: &VecDeque<String>) {
    let path = path(host);
    let temporary = path.with_extension("json.tmp");
    let written = serde_json::to_vec(ids)
        .map_err(std::io::Error::other)
        .and_then(|bytes| std::fs::write(&temporary, bytes))
        .and_then(|()| std::fs::rename(&temporary, &path));
    if let Err(error) = written {
        tracing::warn!(%error, "The messages in plan mode were not saved.");
    }
}

fn change(host: &AgentHost, change: impl FnOnce(&mut VecDeque<String>)) {
    let mut state = host.plan_mode().0.lock().unwrap_or_else(PoisonError::into_inner);
    let ids = state.get_or_insert_with(|| read_file(host));
    let before = ids.clone();
    change(ids);
    if *ids != before {
        write_file(host, ids);
    }
}

pub fn mark(host: &AgentHost, delivery_ids: &[String]) {
    change(host, |ids| {
        for id in delivery_ids.iter().filter(|id| !id.is_empty()) {
            if !ids.contains(id) {
                ids.push_back(id.clone());
            }
        }
        while ids.len() > LIMIT {
            ids.pop_front();
        }
    });
}

pub fn is_marked(host: &AgentHost, delivery_id: &str) -> bool {
    let mut state = host.plan_mode().0.lock().unwrap_or_else(PoisonError::into_inner);
    state.get_or_insert_with(|| read_file(host)).iter().any(|id| id == delivery_id)
}

/// One turn takes these messages: with one of them in plan mode, the turn plans.
pub fn turn_starts(host: &AgentHost, delivery_ids: &[String]) {
    if delivery_ids.iter().any(|id| is_marked(host, id)) {
        mark(host, delivery_ids);
    }
}

fn messages_of_turn(host: &AgentHost, agent_id: &str, turn_id: &str) -> Vec<String> {
    let deliveries = host.mailbox().with(|mailbox| mailbox.find_deliveries_by_turn(agent_id, turn_id)).unwrap_or_default();
    deliveries.iter().filter_map(|context| context["delivery"]["id"].as_str()).map(str::to_string).collect()
}

/// A message in plan mode joined the running turn.
pub fn turn_joined(host: &AgentHost, agent_id: &str, turn_id: &str) {
    mark(host, &messages_of_turn(host, agent_id, turn_id));
}

/// The user answered a card. An approved plan ends the plan mode of its messages, also for the work that goes on after
/// this turn.
pub fn card_answered(host: &AgentHost, agent_id: &str, turn_id: &str, answers: &Value) {
    let answer = answers[PLAN_QUESTION].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::trim).find(|text| !text.is_empty());
    if answer != Some(plan_approve().as_str()) {
        return;
    }
    let approved = messages_of_turn(host, agent_id, turn_id);
    change(host, |ids| ids.retain(|id| !approved.contains(id)));
}

/// The start of a turn (`turn/start`): Claude gets its permission mode, another agent the note.
pub fn prepare_turn(host: &Arc<AgentHost>, provider: &str, params: &mut Value) {
    let plans = params["clientUserMessageId"].as_str().is_some_and(|id| is_marked(host, id));
    if provider == "claude" {
        params["permissionMode"] = json!(if plans { "plan" } else { "default" });
    } else if plans && let Some(input) = params["input"].as_array_mut() {
        input.push(json!({ "type": "text", "text": NOTE }));
    }
}
