use super::subagent_transcript::FirstReply;
use codebot_runtime::turn_lifecycle::subagents::{
    clamp_conversation_subagents, end_subagent, push_subagent_report, push_subagent_step, subagents_from_notification,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::time::{Duration, Instant};

pub(crate) const SUBAGENTS_UPDATED_METHOD: &str = "turn/subagents/updated";
pub(crate) const RESUME_SUBAGENT_TOOL: &str = "SendMessage";

const SUBAGENT_TOOLS: [&str; 2] = ["Agent", "Task"];
const FINISHED_TURN_LIMIT: usize = 40;
/// The app saves and sends the whole chat for each card change, so the new steps of subagents go out at most this often.
const STEP_PACE: Duration = Duration::from_secs(1);

#[derive(Debug, Default)]
struct SubagentTurn {
    subagents: Vec<Value>,
    ended: bool,
}

#[derive(Debug, Default)]
pub(crate) struct SubagentCards {
    turns: Vec<(String, SubagentTurn)>,
    finished: Vec<(String, Vec<Value>)>,
    turn_of: HashMap<String, String>,
    aliases: HashMap<String, String>,
    runs: HashMap<String, String>,
    steps_sent: Option<Instant>,
    unsent: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SubagentChange {
    pub turn_id: String,
    pub subagents: Vec<Value>,
}

impl SubagentChange {
    pub(crate) fn params(&self, thread_id: &str) -> Value {
        json!({ "threadId": thread_id, "turnId": self.turn_id, "subagents": self.subagents })
    }
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn is_running(subagent: &Value) -> bool {
    text(subagent, "status") == Some("running")
}

fn in_background(subagent: &Value) -> bool {
    subagent.get("background") == Some(&json!(true))
}

pub(crate) fn tool_step(name: &str, input: &Value) -> (&'static str, String) {
    let field = |key: &str| text(input, key).unwrap_or_default().to_string();
    let either = |first: &str, second: &str| {
        let value = field(first);
        if value.is_empty() { field(second) } else { value }
    };
    match name {
        "Read" | "NotebookRead" => ("read", either("file_path", "notebook_path")),
        "Grep" | "Glob" => ("search", field("pattern")),
        "Edit" | "MultiEdit" | "Write" | "NotebookEdit" => ("edit", either("file_path", "notebook_path")),
        "Bash" => ("command", field("command")),
        "WebSearch" => ("web", field("query")),
        "WebFetch" => ("web", field("url")),
        _ => ("tool", name.to_string()),
    }
}

fn result_text(result: Option<&Value>) -> String {
    let Some(parts) = result.and_then(|result| result.get("content")).and_then(Value::as_array) else { return String::new() };
    parts.iter().filter(|part| part.is_object()).map(|part| text(part, "text").unwrap_or_default()).collect::<Vec<_>>().join("\n")
}

fn reopen(subagent: &mut Value, now: &str) {
    let id = text(subagent, "id").unwrap_or_default().to_string();
    let report_id = format!("{id}:result");
    let ended_at = text(subagent, "endedAt").unwrap_or(now).to_string();
    if let Some(steps) = subagent.get_mut("steps").and_then(Value::as_array_mut) {
        for step in steps.iter_mut().filter(|step| text(step, "id") == Some(report_id.as_str())) {
            step["id"] = json!(format!("{report_id}:{ended_at}"));
        }
    }
    subagent["status"] = json!("running");
    subagent["startedAt"] = json!(now);
    subagent["endedAt"] = Value::Null;
    subagent["error"] = Value::Null;
    subagent["background"] = json!(true);
}

impl SubagentCards {
    /// True when a card of this task is here: running, or finished in one of the last turns.
    pub(crate) fn has_task(&self, task_id: &str) -> bool {
        let running = self.turns.iter().flat_map(|(_, turn)| turn.subagents.iter());
        let finished = self.finished.iter().flat_map(|(_, subagents)| subagents.iter());
        running.chain(finished).any(|subagent| text(subagent, "taskId") == Some(task_id))
    }

    /// `restoreSubagentCards`: the finished cards that the app saved, so a subagent that Claude resumes after a restart goes
    /// on in its own card.
    pub(crate) fn restore(&mut self, cards: Option<&Value>) {
        let cards = cards.and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
        for card in &cards[cards.len().saturating_sub(FINISHED_TURN_LIMIT)..] {
            let (Some(turn_id), Some(subagents)) = (text(card, "turnId"), subagents_from_notification(card)) else { continue };
            if self.turn_at(turn_id).is_none() && self.finished.iter().all(|(known, _)| known != turn_id) {
                self.keep_finished(turn_id, subagents);
            }
        }
    }

    pub(crate) fn lacks_effort(&self) -> bool {
        let mut running = self.turns.iter().flat_map(|(_, turn)| turn.subagents.iter()).filter(|subagent| is_running(subagent));
        running.any(|subagent| subagent.get("effort").is_none())
    }

    pub(crate) fn fill_efforts(&mut self, first_reply: impl Fn(&str) -> Option<FirstReply>) -> Vec<SubagentChange> {
        let mut filled = Vec::new();
        for (turn_id, turn) in &mut self.turns {
            let mut changed = false;
            for subagent in turn.subagents.iter_mut().filter(|subagent| subagent.get("effort").is_none()) {
                if let Some(reply) = text(subagent, "taskId").and_then(&first_reply) {
                    subagent["effort"] = json!(reply.effort);
                    if let Some(model) = reply.model.filter(|_| subagent.get("model").is_none()) {
                        subagent["model"] = json!(model);
                    }
                    changed = true;
                }
            }
            if changed {
                filled.push(turn_id.clone());
            }
        }
        filled.iter().filter_map(|turn_id| self.change(Some(turn_id))).collect()
    }

    fn turn_at(&self, turn_id: &str) -> Option<usize> {
        self.turns.iter().position(|(id, _)| id == turn_id)
    }

    fn subagent_for(&mut self, id: Option<&str>) -> Option<&mut Value> {
        let id = id?;
        let turn_id = self.turn_of.get(id)?.clone();
        let at = self.turn_at(&turn_id)?;
        self.turns[at].1.subagents.iter_mut().find(|subagent| text(subagent, "id") == Some(id))
    }

    fn has_subagent(&mut self, id: Option<&str>) -> bool {
        self.subagent_for(id).is_some()
    }

    fn change(&mut self, turn_id: Option<&str>) -> Option<SubagentChange> {
        let turn_id = turn_id?.to_string();
        let at = self.turn_at(&turn_id)?;
        let turn = &self.turns[at].1;
        let subagents = clamp_conversation_subagents(&turn.subagents).unwrap_or_default();
        if turn.ended && !turn.subagents.iter().any(is_running) {
            let (_, turn) = self.turns.remove(at);
            if turn.subagents.iter().any(|subagent| text(subagent, "taskId").is_some()) {
                self.keep_finished(&turn_id, turn.subagents.clone());
            }
            for subagent in &turn.subagents {
                if let Some(id) = text(subagent, "id") {
                    self.turn_of.remove(id);
                }
            }
            let turn_of = &self.turn_of;
            self.aliases.retain(|_, id| turn_of.contains_key(id));
        }
        Some(SubagentChange { turn_id, subagents })
    }

    /// A change that has only new steps: it goes out now, or with the next [`Self::unsent_steps`]. The duration says when
    /// to call that, and comes once per wait.
    pub(crate) fn pace_steps(&mut self, change: SubagentChange, now: Instant) -> (Option<SubagentChange>, Option<Duration>) {
        let left = self.steps_sent.map_or(Duration::ZERO, |sent| STEP_PACE.saturating_sub(now.duration_since(sent)));
        // A turn that is gone has no later change, so this one must go out.
        if self.turn_at(&change.turn_id).is_none() || (left.is_zero() && self.unsent.is_empty()) {
            self.steps_sent = Some(now);
            return (Some(change), None);
        }
        let first = self.unsent.is_empty();
        if !self.unsent.contains(&change.turn_id) {
            self.unsent.push(change.turn_id);
        }
        (None, first.then_some(left))
    }

    /// The cards, as they are now, of the turns whose new steps waited.
    pub(crate) fn unsent_steps(&mut self, now: Instant) -> Vec<SubagentChange> {
        self.steps_sent = Some(now);
        std::mem::take(&mut self.unsent).iter().filter_map(|turn_id| self.change(Some(turn_id))).collect()
    }

    fn change_of(&mut self, id: &str) -> Option<SubagentChange> {
        let turn_id = self.turn_of.get(id).cloned();
        self.change(turn_id.as_deref())
    }

    fn keep_finished(&mut self, turn_id: &str, subagents: Vec<Value>) {
        self.finished.retain(|(id, _)| id != turn_id);
        self.finished.push((turn_id.to_string(), subagents));
        while self.finished.len() > FINISHED_TURN_LIMIT {
            let (_, oldest) = self.finished.remove(0);
            for task_id in oldest.iter().filter_map(|subagent| text(subagent, "taskId")) {
                self.runs.remove(task_id);
            }
        }
    }

    fn start(&mut self, turn_id: &str, subagent: Value) -> Option<SubagentChange> {
        let id = text(&subagent, "id").unwrap_or_default().to_string();
        match self.turn_at(turn_id) {
            Some(at) => self.turns[at].1.subagents.push(subagent),
            None => self.turns.push((turn_id.to_string(), SubagentTurn { subagents: vec![subagent], ended: false })),
        }
        self.turn_of.insert(id, turn_id.to_string());
        self.change(Some(turn_id))
    }

    pub(crate) fn fold_call(&mut self, turn_id: &str, id: &str, name: &str, input: &Value, now: &str) -> Option<SubagentChange> {
        if !SUBAGENT_TOOLS.contains(&name) || self.turn_of.contains_key(id) {
            return None;
        }
        let subagent = Self::new_card(id, input, now);
        self.start(turn_id, subagent)
    }

    /// A subagent message: its steps go on its card. A call of the Agent tool in it starts a card under it (`parentId`),
    /// to any depth. The model of the message is the model of the card.
    pub(crate) fn fold_message(&mut self, parent: &str, message_id: &str, message: &Value, now: &str) -> Option<SubagentChange> {
        let blocks = message.get("content").and_then(Value::as_array)?;
        let turn_id = self.turn_of.get(parent).cloned()?;
        let model = text(message, "model").filter(|model| !model.is_empty() && !model.starts_with('<')).map(str::to_string);
        let subagent = self.subagent_for(Some(parent))?;
        let mut changed = false;
        if let Some(model) = model
            && text(subagent, "model") != Some(model.as_str())
        {
            subagent["model"] = json!(model);
            changed = true;
        }
        let mut nested: Vec<(String, Value)> = Vec::new();
        for (index, block) in blocks.iter().enumerate().filter(|(_, block)| block.is_object()) {
            let id = format!("{message_id}:{index}");
            let step = match text(block, "type") {
                Some("thinking") => text(block, "thinking").map(|thinking| (id, "thinking", thinking.to_string())),
                Some("text") => text(block, "text").map(|text| (id, "text", text.to_string())),
                Some("tool_use") if text(block, "name").is_some_and(|name| SUBAGENT_TOOLS.contains(&name)) => {
                    if let Some(call) = text(block, "id") {
                        nested.push((call.to_string(), block.get("input").cloned().unwrap_or(Value::Null)));
                    }
                    None
                }
                Some("tool_use") => text(block, "name").map(|name| {
                    let (kind, step) = tool_step(name, block.get("input").unwrap_or(&Value::Null));
                    (text(block, "id").map_or(id, str::to_string), kind, step)
                }),
                _ => None,
            };
            if let Some((id, kind, step)) = step
                && push_subagent_step(subagent, &id, kind, &step)
            {
                changed = true;
            }
        }
        let mut started = false;
        for (call, input) in nested {
            if self.turn_of.contains_key(&call) {
                continue;
            }
            let Some(at) = self.turn_at(&turn_id) else { continue };
            let mut card = Self::new_card(&call, &input, now);
            card["parentId"] = json!(parent);
            self.turns[at].1.subagents.push(card);
            self.turn_of.insert(call, turn_id.clone());
            started = true;
        }
        if changed || started { self.change_of(parent) } else { None }
    }

    fn new_card(id: &str, input: &Value, now: &str) -> Value {
        let agent_type = text(input, "subagent_type").map(str::to_string);
        let title = text(input, "description").map(str::to_string).or_else(|| agent_type.clone()).unwrap_or_default();
        let mut subagent = json!({
            "id": id,
            "title": title,
            "agentType": agent_type,
            "prompt": text(input, "prompt"),
            "status": "running",
            "startedAt": now,
            "endedAt": null,
            "steps": [],
            "error": null,
        });
        if input.get("run_in_background") == Some(&json!(true)) {
            subagent["background"] = json!(true);
        }
        subagent
    }

    pub(crate) fn fold_result(
        &mut self,
        tool_use_id: &str,
        result: Option<&Value>,
        is_error: bool,
        result_text_of_call: &str,
        now: &str,
    ) -> Option<SubagentChange> {
        let subagent = self.subagent_for(Some(tool_use_id))?;
        if is_error {
            end_subagent(subagent, "failed", now, Some(result_text_of_call));
            return self.change_of(tool_use_id);
        }
        let launched = result
            .is_some_and(|result| result.get("isAsync") == Some(&json!(true)) || text(result, "status") == Some("async_launched"));
        if launched {
            subagent["background"] = json!(true);
            return None;
        }
        if in_background(subagent) {
            return None;
        }
        push_subagent_report(subagent, &result_text(result));
        end_subagent(subagent, "completed", now, None);
        self.change_of(tool_use_id)
    }

    pub(crate) fn fold_task(&mut self, message: &Value, now: &str, resume_turn_id: Option<&str>) -> Option<SubagentChange> {
        if text(message, "type") != Some("system") {
            return None;
        }
        let task_id = text(message, "task_id")?;
        let run_id = text(message, "run_id");
        if let (Some(run), Some(run_id)) = (self.runs.get(task_id), run_id)
            && run_id < run.as_str()
        {
            return None;
        }
        let subtype = text(message, "subtype");
        if subtype == Some("task_started") {
            return self.start_task(message, task_id, now, resume_turn_id);
        }
        let id = self.aliases.get(task_id).cloned().or_else(|| text(message, "tool_use_id").map(str::to_string))?;
        let subagent = self.subagent_for(Some(&id))?;
        match subtype {
            Some("task_updated") => {
                let backgrounded = message.get("patch").and_then(|patch| patch.get("is_backgrounded")) == Some(&json!(true));
                if !backgrounded || in_background(subagent) {
                    return None;
                }
                subagent["background"] = json!(true);
            }
            Some("task_notification") => {
                let summary = text(message, "summary").unwrap_or_default();
                match text(message, "status") {
                    Some("completed") => {
                        push_subagent_report(subagent, summary);
                        end_subagent(subagent, "completed", now, None);
                    }
                    Some("failed") => {
                        end_subagent(subagent, "failed", now, Some(summary));
                    }
                    _ => {
                        end_subagent(subagent, "stopped", now, Some(summary));
                    }
                }
            }
            _ => return None,
        }
        self.change_of(&id)
    }

    fn start_task(&mut self, message: &Value, task_id: &str, now: &str, resume_turn_id: Option<&str>) -> Option<SubagentChange> {
        let local = text(message, "task_type") == Some("local_agent") || message.get("task_type").is_none();
        let alias = self.aliases.get(task_id).cloned();
        let tool_use_id = text(message, "tool_use_id");
        let found = if self.has_subagent(alias.as_deref()) {
            alias
        } else if self.has_subagent(tool_use_id) {
            tool_use_id.map(str::to_string)
        } else if local {
            self.revive_finished(message, task_id, resume_turn_id.is_some())
        } else {
            None
        };
        let run_id = text(message, "run_id");
        let new_run = run_id.is_none_or(|run_id| self.runs.get(task_id).map(String::as_str) != Some(run_id));
        if let Some(run_id) = run_id
            && (found.is_some() || resume_turn_id.is_some())
        {
            self.runs.insert(task_id.to_string(), run_id.to_string());
        }
        let Some(id) = found else {
            return if local { self.start_resumed(message, task_id, now, resume_turn_id) } else { None };
        };
        self.aliases.insert(task_id.to_string(), id.clone());
        let subagent = self.subagent_for(Some(&id))?;
        let mut changed = false;
        if local && text(subagent, "taskId") != Some(task_id) {
            subagent["taskId"] = json!(task_id);
            changed = true;
        }
        if !is_running(subagent) && new_run {
            reopen(subagent, now);
            changed = true;
        }
        if message.get("is_backgrounded") == Some(&json!(true)) && !in_background(subagent) {
            subagent["background"] = json!(true);
            changed = true;
        }
        if changed { self.change_of(&id) } else { None }
    }

    fn revive_finished(&mut self, message: &Value, task_id: &str, match_title: bool) -> Option<String> {
        let title = text(message, "description").map(|title| title.split_whitespace().collect::<Vec<_>>().join(" ")).unwrap_or_default();
        let cards: Vec<(String, &Vec<Value>)> = self
            .finished
            .iter()
            .map(|(turn_id, subagents)| (turn_id.clone(), subagents))
            .chain(self.turns.iter().map(|(turn_id, turn)| (turn_id.clone(), &turn.subagents)))
            .collect();
        let find = |matches: &dyn Fn(&Value) -> bool| {
            cards.iter().rev().find_map(|(turn_id, subagents)| {
                subagents
                    .iter()
                    .find(|subagent| !is_running(subagent) && matches(subagent))
                    .map(|subagent| (turn_id.clone(), text(subagent, "id").unwrap_or_default().to_string()))
            })
        };
        let found = find(&|subagent| text(subagent, "taskId") == Some(task_id)).or_else(|| {
            (match_title && !title.is_empty())
                .then(|| find(&|subagent| text(subagent, "taskId").is_none() && text(subagent, "title") == Some(title.as_str())))
                .flatten()
        });
        let (turn_id, id) = found?;
        let Some(at) = self.finished.iter().position(|(finished, _)| *finished == turn_id) else { return Some(id) };
        let (_, subagents) = self.finished.remove(at);
        for subagent in &subagents {
            if let Some(subagent_id) = text(subagent, "id") {
                self.turn_of.insert(subagent_id.to_string(), turn_id.clone());
                if let Some(task) = text(subagent, "taskId") {
                    self.aliases.insert(task.to_string(), subagent_id.to_string());
                }
            }
        }
        self.turns.push((turn_id, SubagentTurn { subagents, ended: true }));
        Some(id)
    }

    fn start_resumed(&mut self, message: &Value, task_id: &str, now: &str, turn_id: Option<&str>) -> Option<SubagentChange> {
        let turn_id = turn_id?;
        let tool_use_id = text(message, "tool_use_id")?;
        self.aliases.insert(task_id.to_string(), tool_use_id.to_string());
        let agent_type = text(message, "subagent_type").map(str::to_string);
        let title = text(message, "description").map(str::to_string).or_else(|| agent_type.clone()).unwrap_or_default();
        self.start(
            turn_id,
            json!({
                "id": tool_use_id,
                "title": title,
                "agentType": agent_type,
                "prompt": text(message, "prompt"),
                "status": "running",
                "startedAt": now,
                "endedAt": null,
                "steps": [],
                "error": null,
                "background": true,
                "taskId": task_id,
            }),
        )
    }

    pub(crate) fn end_missing_tasks(&mut self, tasks: &[Value], now: &str) -> Vec<SubagentChange> {
        let live: Vec<&str> = tasks.iter().filter_map(|task| text(task, "task_id")).collect();
        let turn_ids: Vec<String> = self.turns.iter().map(|(id, _)| id.clone()).collect();
        let mut changes = Vec::new();
        for turn_id in turn_ids {
            let Some(at) = self.turn_at(&turn_id) else { continue };
            let mut changed = false;
            for subagent in &mut self.turns[at].1.subagents {
                let gone = text(subagent, "taskId").is_some_and(|task| !live.contains(&task));
                if in_background(subagent) && gone {
                    changed = end_subagent(subagent, "stopped", now, None) || changed;
                }
            }
            if changed && let Some(change) = self.change(Some(&turn_id)) {
                changes.push(change);
            }
        }
        changes
    }

    pub(crate) fn end_turn(&mut self, turn_id: &str, now: &str) -> Option<SubagentChange> {
        let at = self.turn_at(turn_id)?;
        let turn = &mut self.turns[at].1;
        turn.ended = true;
        let mut changed = false;
        for subagent in turn.subagents.iter_mut().filter(|subagent| !in_background(subagent)) {
            changed = end_subagent(subagent, "stopped", now, None) || changed;
        }
        let update = self.change(Some(turn_id));
        if changed { update } else { None }
    }

    pub(crate) fn stop(&mut self, now: &str) -> Vec<SubagentChange> {
        let turn_ids: Vec<String> = self.turns.iter().map(|(id, _)| id.clone()).collect();
        let mut changes = Vec::new();
        for turn_id in turn_ids {
            let Some(at) = self.turn_at(&turn_id) else { continue };
            let turn = &mut self.turns[at].1;
            turn.ended = true;
            let mut changed = false;
            for subagent in &mut turn.subagents {
                changed = end_subagent(subagent, "stopped", now, None) || changed;
            }
            if let Some(change) = self.change(Some(&turn_id)).filter(|_| changed) {
                changes.push(change);
            }
        }
        changes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn running(change: &SubagentChange) -> usize {
        change.subagents.iter().filter(|subagent| is_running(subagent)).count()
    }

    #[test]
    fn a_background_agent_call_keeps_running_after_its_turn_until_its_task_ends() {
        let mut cards = SubagentCards::default();
        let input = json!({ "description": "Read the logs", "subagent_type": "general-purpose", "prompt": "Read", "run_in_background": true });
        let started = cards.fold_call("turn-1", "call-1", "Agent", &input, "t0").expect("a card");
        assert_eq!((started.turn_id.as_str(), running(&started)), ("turn-1", 1));
        assert!(cards.fold_call("turn-1", "call-2", "Bash", &json!({ "command": "ls" }), "t0").is_none());
        let task = json!({ "type": "system", "subtype": "task_started", "task_id": "task-1", "tool_use_id": "call-1", "task_type": "local_agent" });
        assert_eq!(cards.fold_task(&task, "t0", None).map(|change| running(&change)), Some(1));
        assert!(cards.fold_result("call-1", Some(&json!({ "status": "async_launched" })), false, "", "t1").is_none());
        assert!(cards.end_turn("turn-1", "t1").is_none(), "a background subagent does not stop with its turn");
        let step = json!({ "content": [{ "type": "tool_use", "id": "use-1", "name": "Read", "input": { "file_path": "/tmp/log" } }] });
        assert_eq!(cards.fold_message("call-1", "m1", &step, "t1").map(|change| running(&change)), Some(1));
        let done = json!({ "type": "system", "subtype": "task_notification", "task_id": "task-1", "status": "completed", "summary": "Done" });
        let ended = cards.fold_task(&done, "t2", None).expect("the end");
        assert_eq!((running(&ended), text(&ended.subagents[0], "status")), (0, Some("completed")));
        assert!(cards.turns.is_empty(), "an ended turn with no running subagent is forgotten");
    }

    #[test]
    fn a_foreground_call_ends_with_its_result_or_its_turn() {
        let mut cards = SubagentCards::default();
        cards.fold_call("turn-1", "call-1", "Task", &json!({ "description": "One" }), "t0");
        cards.fold_call("turn-1", "call-2", "Task", &json!({ "description": "Two" }), "t0");
        let result = json!({ "content": [{ "type": "text", "text": "Found it" }] });
        let one = cards.fold_result("call-1", Some(&result), false, "", "t1").expect("the result");
        assert_eq!(running(&one), 1);
        let ended = cards.end_turn("turn-1", "t2").expect("the turn end");
        assert_eq!(running(&ended), 0);
        assert_eq!(text(&ended.subagents[1], "status"), Some("stopped"));
    }

    #[test]
    fn a_resumed_subagent_runs_again_in_the_turn_that_resumed_it() {
        let mut cards = SubagentCards::default();
        cards.fold_call("turn-1", "call-1", "Agent", &json!({ "description": "Helper", "run_in_background": true }), "t0");
        let task = json!({ "type": "system", "subtype": "task_started", "task_id": "task-1", "tool_use_id": "call-1", "run_id": "r1" });
        cards.fold_task(&task, "t0", None);
        let done = json!({ "type": "system", "subtype": "task_notification", "task_id": "task-1", "status": "completed", "run_id": "r1" });
        cards.end_turn("turn-1", "t1");
        cards.fold_task(&done, "t1", None);
        let again = json!({ "type": "system", "subtype": "task_started", "task_id": "task-1", "tool_use_id": "send-1", "run_id": "r2" });
        let revived = cards.fold_task(&again, "t2", Some("turn-2")).expect("the revived card");
        assert_eq!((revived.turn_id.as_str(), running(&revived)), ("turn-1", 1));
        assert_eq!(cards.stop("t3").len(), 1);
    }

    #[test]
    fn a_card_takes_the_effort_of_its_task_once_and_keeps_it_after_its_end() {
        let mut cards = SubagentCards::default();
        cards.fold_call("turn-1", "call-1", "Agent", &json!({ "run_in_background": true }), "t0");
        let reply = |effort: &str| Some(FirstReply { effort: effort.into(), model: Some("claude-haiku-5-5".into()) });
        assert!(cards.fill_efforts(|_| reply("low")).is_empty(), "no task yet");
        cards.fold_task(&json!({ "type": "system", "subtype": "task_started", "task_id": "task-1", "tool_use_id": "call-1" }), "t0", None);
        assert!(cards.fill_efforts(|_| None).is_empty());
        let filled = cards.fill_efforts(|task| reply("max").filter(|_| task == "task-1"));
        assert_eq!(text(&filled[0].subagents[0], "model"), Some("claude-haiku-5-5"));
        assert_eq!(text(&filled[0].subagents[0], "effort"), Some("max"));
        assert!(cards.fill_efforts(|_| reply("low")).is_empty());
        let done = json!({ "type": "system", "subtype": "task_notification", "task_id": "task-1", "status": "completed" });
        let ended = cards.fold_task(&done, "t1", None).expect("the end");
        assert_eq!(text(&ended.subagents[0], "effort"), Some("max"));
    }

    #[test]
    fn a_background_task_that_leaves_the_live_list_stops() {
        let mut cards = SubagentCards::default();
        cards.fold_call("turn-1", "call-1", "Agent", &json!({ "run_in_background": true }), "t0");
        cards.fold_task(&json!({ "type": "system", "subtype": "task_started", "task_id": "task-1", "tool_use_id": "call-1" }), "t0", None);
        assert!(cards.end_missing_tasks(&[json!({ "task_id": "task-1" })], "t1").is_empty());
        let stopped = cards.end_missing_tasks(&[], "t1");
        assert_eq!(stopped.len(), 1);
        assert_eq!(running(&stopped[0]), 0);
    }
}
