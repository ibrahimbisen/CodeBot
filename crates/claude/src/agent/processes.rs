use codebot_runtime::js_text::{js_trim, utf16_head, utf16_tail};
use codebot_runtime::redaction::redact_text;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::sync::OnceLock;

pub(crate) const BACKGROUND_PROCESS_UPDATED_METHOD: &str = "codebot/background-process";

const SUBAGENT_TASK_TYPE: &str = "local_agent";
const COMMAND_TOOLS: [&str; 2] = ["Bash", "Monitor"];
const PENDING_LIMIT: usize = 50;
const FINISHED_LIMIT: usize = 20;
const KIND_LIMIT: usize = 80;
const TITLE_LIMIT: usize = 300;
const COMMAND_LIMIT: usize = 1_000;
const SUMMARY_LIMIT: usize = 500;
const OUTPUT_LIMIT: usize = 1_000;
const TIME_LIMIT: usize = 160;

#[derive(Debug, Clone)]
struct ProcessStart {
    kind: String,
    title: String,
    command: Option<String>,
}

#[derive(Debug, Default)]
pub(crate) struct ProcessState {
    processes: Vec<(String, Value)>,
    pending: Vec<(String, ProcessStart)>,
    commands: Vec<(String, String)>,
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn keep_bounded<V>(list: &mut Vec<(String, V)>, key: &str, value: V, limit: usize) {
    list.retain(|(known, _)| known != key);
    list.push((key.to_string(), value));
    if list.len() > limit {
        let extra = list.len() - limit;
        list.drain(0..extra);
    }
}

fn is_process_task(task: &Value) -> bool {
    text(task, "task_type").is_some_and(|kind| kind != SUBAGENT_TASK_TYPE)
        && task.get("ambient") != Some(&json!(true))
        && task.get("skip_transcript") != Some(&json!(true))
}

fn is_running(process: &Value) -> bool {
    text(process, "status") == Some("running")
}

fn ended_status(value: Option<&Value>) -> Option<&'static str> {
    match value.and_then(Value::as_str) {
        Some("completed") => Some("completed"),
        Some("failed") => Some("failed"),
        Some("stopped" | "killed") => Some("stopped"),
        _ => None,
    }
}

fn exit_code_of(summary: &str) -> Value {
    static EXIT_CODE: OnceLock<Regex> = OnceLock::new();
    let pattern = EXIT_CODE.get_or_init(|| Regex::new(r"\bexit code (-?\d+)").expect("valid pattern"));
    pattern
        .captures(summary)
        .and_then(|found| found.get(1))
        .and_then(|code| code.as_str().parse::<i64>().ok())
        .map_or(Value::Null, |code| json!(code))
}

fn end_process(process: &mut Value, status: &str, now: &str, summary: Option<&str>) -> bool {
    if !is_running(process) {
        return false;
    }
    process["status"] = json!(status);
    process["endedAt"] = json!(now);
    if let Some(summary) = summary.filter(|summary| !summary.is_empty()) {
        process["summary"] = json!(summary);
        process["exitCode"] = exit_code_of(summary);
    }
    true
}

impl ProcessState {
    pub(crate) fn note_command(&mut self, id: &str, name: &str, input: &Value) {
        let Some(command) = text(input, "command").filter(|_| COMMAND_TOOLS.contains(&name)) else { return };
        keep_bounded(&mut self.commands, id, command.to_string(), PENDING_LIMIT);
    }

    fn start_of(&self, task: &Value) -> ProcessStart {
        let command = text(task, "tool_use_id")
            .and_then(|tool| self.commands.iter().find(|(id, _)| id == tool))
            .map(|(_, command)| command.clone());
        ProcessStart {
            kind: text(task, "task_type").unwrap_or_default().to_string(),
            title: text(task, "description").unwrap_or_default().to_string(),
            command,
        }
    }

    pub(crate) fn has_running(&self) -> bool {
        self.processes.iter().any(|(_, process)| is_running(process))
    }

    pub(crate) fn has_task(&self, task_id: &str) -> bool {
        self.processes.iter().any(|(id, _)| id == task_id)
    }

    fn process_mut(&mut self, task_id: &str) -> Option<&mut Value> {
        self.processes.iter_mut().find(|(id, _)| id == task_id).map(|(_, process)| process)
    }

    fn take_pending(&mut self, task_id: &str) -> Option<ProcessStart> {
        let at = self.pending.iter().position(|(id, _)| id == task_id)?;
        Some(self.pending.remove(at).1)
    }

    pub(crate) fn fold(&mut self, message: &Value, now: &str) -> Vec<Value> {
        if text(message, "type") != Some("system") {
            return Vec::new();
        }
        let subtype = text(message, "subtype");
        if subtype == Some("background_tasks_changed") {
            return self.fold_live_tasks(message.get("tasks"), now);
        }
        let Some(task_id) = text(message, "task_id") else { return Vec::new() };
        match subtype {
            Some("task_started") => {
                if !is_process_task(message) {
                    return Vec::new();
                }
                let start = self.start_of(message);
                if message.get("is_backgrounded") == Some(&json!(false)) {
                    keep_bounded(&mut self.pending, task_id, start, PENDING_LIMIT);
                    return Vec::new();
                }
                self.start(task_id, start, now).into_iter().collect()
            }
            Some("task_updated") => {
                let patch = message.get("patch").filter(|patch| patch.is_object()).cloned().unwrap_or_else(|| json!({}));
                if patch.get("is_backgrounded") == Some(&json!(true))
                    && let Some(pending) = self.take_pending(task_id)
                {
                    return self.start(task_id, pending, now).into_iter().collect();
                }
                let Some(status) = ended_status(patch.get("status")) else { return Vec::new() };
                let Some(process) = self.process_mut(task_id) else { return Vec::new() };
                if end_process(process, status, now, text(&patch, "error")) { vec![process.clone()] } else { Vec::new() }
            }
            Some("task_notification") => {
                self.take_pending(task_id);
                let Some(process) = self.process_mut(task_id) else { return Vec::new() };
                let summary = text(message, "summary").filter(|summary| !summary.is_empty());
                let status = ended_status(message.get("status")).unwrap_or("completed");
                let ended = end_process(process, status, now, None);
                let summarized = summary.is_some_and(|summary| text(process, "summary") != Some(summary));
                if let Some(summary) = summary.filter(|_| summarized) {
                    process["summary"] = json!(summary);
                    process["exitCode"] = exit_code_of(summary);
                }
                if ended || summarized { vec![process.clone()] } else { Vec::new() }
            }
            _ => Vec::new(),
        }
    }

    fn fold_live_tasks(&mut self, tasks: Option<&Value>, now: &str) -> Vec<Value> {
        let Some(tasks) = tasks.and_then(Value::as_array) else { return Vec::new() };
        let live: Vec<&str> = tasks.iter().filter_map(|task| text(task, "task_id")).collect();
        let mut updates = Vec::new();
        for task in tasks {
            let Some(task_id) = text(task, "task_id").filter(|_| is_process_task(task)) else { continue };
            if self.processes.iter().any(|(id, _)| id == task_id) {
                continue;
            }
            let start = match self.take_pending(task_id) {
                Some(pending) => pending,
                None => self.start_of(task),
            };
            updates.extend(self.start(task_id, start, now));
        }
        for (id, process) in &mut self.processes {
            if !live.contains(&id.as_str()) && end_process(process, "stopped", now, None) {
                updates.push(process.clone());
            }
        }
        updates
    }

    fn start(&mut self, task_id: &str, start: ProcessStart, now: &str) -> Option<Value> {
        let known = self.processes.iter().position(|(id, _)| id == task_id);
        if let Some(at) = known
            && is_running(&self.processes[at].1)
        {
            let process = &mut self.processes[at].1;
            let command = text(process, "command").map(str::to_string).or(start.command);
            let title = text(process, "title").filter(|title| !title.is_empty()).map_or(start.title, str::to_string);
            if command.as_deref() == text(process, "command") && Some(title.as_str()) == text(process, "title") {
                return None;
            }
            process["command"] = command.map_or(Value::Null, Value::String);
            process["title"] = json!(title);
            return Some(process.clone());
        }
        let known = known.map(|at| self.processes.remove(at).1);
        let earlier = |key: &str| known.as_ref().and_then(|process| text(process, key)).unwrap_or_default().to_string();
        let kind = if start.kind.is_empty() { earlier("kind") } else { start.kind };
        let title = if start.title.is_empty() { earlier("title") } else { start.title };
        let command = start.command.or_else(|| known.as_ref().and_then(|process| text(process, "command")).map(str::to_string));
        let process = json!({
            "id": task_id,
            "kind": kind,
            "title": title,
            "command": command,
            "status": "running",
            "startedAt": now,
            "endedAt": null,
            "exitCode": null,
            "summary": null,
            "output": null,
        });
        self.processes.push((task_id.to_string(), process.clone()));
        self.prune_finished();
        Some(process)
    }

    fn prune_finished(&mut self) {
        let mut finished = self.processes.iter().filter(|(_, process)| !is_running(process)).count();
        self.processes.retain(|(_, process)| {
            if finished <= FINISHED_LIMIT || is_running(process) {
                return true;
            }
            finished -= 1;
            false
        });
    }

    pub(crate) fn stop(&mut self, now: &str) -> Vec<Value> {
        self.pending.clear();
        self.processes
            .iter_mut()
            .filter_map(|(_, process)| end_process(process, "stopped", now, None).then(|| process.clone()))
            .collect()
    }
}

fn one_line(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn nullable(process: &Map<String, Value>, key: &str, clamp: impl Fn(&str) -> String) -> Value {
    process.get(key).and_then(Value::as_str).map_or(Value::Null, |value| json!(clamp(value)))
}

pub(crate) fn process_for_notification(process: &Value) -> Value {
    let Some(record) = process.as_object() else { return process.clone() };
    let mut out = record.clone();
    out.insert("kind".into(), json!(utf16_head(text(process, "kind").unwrap_or_default(), KIND_LIMIT)));
    out.insert("title".into(), json!(utf16_head(&one_line(&redact_text(text(process, "title").unwrap_or_default())), TITLE_LIMIT)));
    out.insert("command".into(), nullable(record, "command", |command| utf16_head(js_trim(&redact_text(command)), COMMAND_LIMIT)));
    out.insert("startedAt".into(), json!(utf16_head(text(process, "startedAt").unwrap_or_default(), TIME_LIMIT)));
    out.insert("endedAt".into(), nullable(record, "endedAt", |at| utf16_head(at, TIME_LIMIT)));
    out.insert("summary".into(), nullable(record, "summary", |summary| utf16_head(&one_line(&redact_text(summary)), SUMMARY_LIMIT)));
    out.insert("output".into(), nullable(record, "output", |output| utf16_tail(&redact_text(output), OUTPUT_LIMIT)));
    Value::Object(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_background_command_runs_until_its_task_ends() {
        let mut state = ProcessState::default();
        state.note_command("tool-1", "Bash", &json!({ "command": "npm run dev" }));
        let started = state.fold(
            &json!({ "type": "system", "subtype": "task_started", "task_id": "b1", "task_type": "local_bash", "tool_use_id": "tool-1", "description": "Dev server" }),
            "t0",
        );
        assert_eq!(started.len(), 1);
        assert_eq!((text(&started[0], "status"), text(&started[0], "command")), (Some("running"), Some("npm run dev")));
        let subagent = json!({ "type": "system", "subtype": "task_started", "task_id": "a1", "task_type": "local_agent" });
        assert!(state.fold(&subagent, "t0").is_empty(), "a subagent task is not a process");
        let ended = state.fold(
            &json!({ "type": "system", "subtype": "task_notification", "task_id": "b1", "status": "failed", "summary": "Failed with exit code 2" }),
            "t1",
        );
        assert_eq!((text(&ended[0], "status"), ended[0]["exitCode"].clone()), (Some("failed"), json!(2)));
    }

    #[test]
    fn a_task_that_leaves_the_live_list_stops() {
        let mut state = ProcessState::default();
        let live = json!({ "type": "system", "subtype": "background_tasks_changed", "tasks": [{ "task_id": "b1", "task_type": "local_bash", "description": "Watch" }] });
        assert_eq!(state.fold(&live, "t0").len(), 1);
        assert!(state.fold(&live, "t0").is_empty());
        let gone = state.fold(&json!({ "type": "system", "subtype": "background_tasks_changed", "tasks": [] }), "t1");
        assert_eq!(text(&gone[0], "status"), Some("stopped"));
        assert!(state.stop("t2").is_empty());
    }
}
