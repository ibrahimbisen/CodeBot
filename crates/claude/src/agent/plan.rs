//! The task list of Claude as the plan of the chat: `foldClaudePlanCall`, `foldClaudePlanResult` and
//! `startClaudePlanTurn` of `plan-updates.ts`.
use regex::Regex;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::LazyLock;

pub(crate) const PLAN_UPDATED_METHOD: &str = "turn/plan/updated";

static TASK_NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"#(\d+)").expect("task number"));

#[derive(Debug, Clone, PartialEq)]
struct Step {
    text: String,
    status: &'static str,
    active_text: Option<String>,
}

/// The steps by task id, in the order of their first call.
#[derive(Debug, Default)]
pub(crate) struct Plan {
    steps: Vec<(String, Step)>,
    /// The `TaskCreate` calls whose result will name the id of the task.
    creates: HashSet<String>,
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn status_of(value: Option<&Value>) -> &'static str {
    match value.and_then(Value::as_str) {
        Some("completed") => "completed",
        Some("inProgress" | "in_progress") => "inProgress",
        _ => "pending",
    }
}

impl Plan {
    fn set(&mut self, id: &str, step: Step) {
        match self.steps.iter_mut().find(|(known, _)| known == id) {
            Some(slot) => slot.1 = step,
            None => self.steps.push((id.to_string(), step)),
        }
    }

    fn shown(&self) -> Value {
        let step = |(_, step): &(String, Step)| {
            let mut shown = json!({"step": step.text, "status": step.status});
            if let Some(active) = &step.active_text {
                shown["activeText"] = json!(active);
            }
            shown
        };
        self.steps.iter().map(step).collect()
    }

    /// The finished steps of the turns before do not come back.
    pub(crate) fn start_turn(&mut self) {
        self.steps.retain(|(_, step)| step.status != "completed");
    }

    /// The plan after a tool call that changes it.
    pub(crate) fn fold_call(&mut self, id: &str, name: &str, input: &Value) -> Option<Value> {
        let active_text = text(input, "activeForm").map(str::to_string);
        match name {
            "TodoWrite" => {
                let todos = input.get("todos").and_then(Value::as_array)?;
                self.creates.clear();
                let steps = todos.iter().enumerate().filter_map(|(index, todo)| {
                    let step = Step {
                        text: text(todo, "content")?.to_string(),
                        status: status_of(todo.get("status")),
                        active_text: text(todo, "activeForm").map(str::to_string),
                    };
                    Some((format!("todo-{index}"), step))
                });
                self.steps = steps.collect();
            }
            "TaskCreate" => {
                let subject = text(input, "subject")?.to_string();
                self.set(id, Step { text: subject, status: "pending", active_text });
                self.creates.insert(id.to_string());
            }
            "TaskUpdate" => {
                let task = text(input, "taskId")?;
                let subject = text(input, "subject").map(str::to_string);
                let known = self.steps.iter().find(|(id, _)| id == task).map(|(_, step)| step.clone());
                let new = || subject.clone().map(|text| Step { text, status: "pending", active_text: None });
                let mut step = known.or_else(new)?;
                if text(input, "status") == Some("deleted") {
                    self.steps.retain(|(id, _)| id != task);
                    return Some(self.shown());
                }
                step.text = subject.unwrap_or(step.text);
                step.status = input.get("status").map_or(step.status, |status| status_of(Some(status)));
                step.active_text = active_text.or(step.active_text);
                self.set(task, step);
            }
            _ => return None,
        }
        Some(self.shown())
    }

    /// The result of a `TaskCreate` names the id that the next calls use.
    pub(crate) fn fold_result(&mut self, id: &str, result: Option<&Value>, output: &str) {
        if !self.creates.remove(id) {
            return;
        }
        let named = result.and_then(|result| result.pointer("/task/id")).and_then(Value::as_str);
        let numbered = || TASK_NUMBER.captures(output).and_then(|found| found.get(1)).map(|number| number.as_str());
        let Some(task) = named.or_else(numbered).filter(|task| !task.is_empty() && *task != id) else { return };
        self.steps.retain(|(known, _)| known != task);
        if let Some(slot) = self.steps.iter_mut().find(|(known, _)| known == id) {
            slot.0 = task.to_string();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn steps(plan: Option<Value>) -> Vec<(String, String)> {
        let field = |step: &Value, key: &str| step[key].as_str().unwrap_or_default().to_string();
        let plan = plan.expect("a plan");
        plan.as_array().expect("steps").iter().map(|step| (field(step, "step"), field(step, "status"))).collect()
    }

    fn step(text: &str, status: &str) -> (String, String) {
        (text.to_string(), status.to_string())
    }

    #[test]
    fn a_new_list_replaces_the_plan() {
        let mut plan = Plan::default();
        plan.fold_call("call-0", "TaskCreate", &json!({"subject": "Old"}));
        let todos = json!([
            {"content": "Read the log", "status": "completed", "activeForm": "Reading the log"},
            {"content": "Fix the bug", "status": "in_progress"},
            {"status": "pending"},
        ]);
        let shown = plan.fold_call("call-1", "TodoWrite", &json!({"todos": todos})).expect("a plan");
        assert_eq!(shown[0], json!({"step": "Read the log", "status": "completed", "activeText": "Reading the log"}));
        assert_eq!(steps(Some(shown)), [step("Read the log", "completed"), step("Fix the bug", "inProgress")]);
        assert!(plan.fold_call("call-2", "TodoWrite", &json!({})).is_none());
        assert!(plan.fold_call("call-3", "Bash", &json!({"command": "ls"})).is_none());
    }

    #[test]
    fn a_task_keeps_its_place_when_it_changes() {
        let mut plan = Plan::default();
        plan.fold_call("call-1", "TaskCreate", &json!({"subject": "Read the log", "activeForm": "Reading the log"}));
        plan.fold_call("call-2", "TaskCreate", &json!({"subject": "Fix the bug"}));
        plan.fold_result("call-1", Some(&json!({"task": {"id": "7"}})), "");
        plan.fold_result("call-2", None, "Task #8 created successfully: Fix the bug");
        plan.fold_result("call-2", None, "Task #9 created");

        let shown = plan.fold_call("call-3", "TaskUpdate", &json!({"taskId": "7", "status": "in_progress"})).expect("a plan");
        assert_eq!(shown[0], json!({"step": "Read the log", "status": "inProgress", "activeText": "Reading the log"}));
        let renamed = plan.fold_call("call-4", "TaskUpdate", &json!({"taskId": "8", "subject": "Fix both bugs"}));
        assert_eq!(steps(renamed), [step("Read the log", "inProgress"), step("Fix both bugs", "pending")]);
        assert!(plan.fold_call("call-5", "TaskUpdate", &json!({"taskId": "20", "status": "completed"})).is_none());
        let gone = plan.fold_call("call-6", "TaskUpdate", &json!({"taskId": "8", "status": "deleted"}));
        assert_eq!(steps(gone), [step("Read the log", "inProgress")]);
    }

    #[test]
    fn a_new_turn_drops_the_finished_steps() {
        let mut plan = Plan::default();
        let todos = json!([{"content": "One", "status": "completed"}, {"content": "Two", "status": "pending"}]);
        plan.fold_call("call-1", "TodoWrite", &json!({"todos": todos}));
        plan.start_turn();
        assert_eq!(steps(plan.fold_call("call-2", "TaskCreate", &json!({"subject": "Three"}))), [step("Two", "pending"), step("Three", "pending")]);
    }
}
