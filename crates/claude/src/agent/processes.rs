use codebot_runtime::js_text::{js_trim, utf16_head, utf16_tail};
use codebot_runtime::redaction::redact_text;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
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
/// How much of the end of an output file is read.
const OUTPUT_TAIL_BYTES: u64 = 4_096;
const OUTPUT_FILE_SUFFIX: &str = ".output";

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
    output_files: Vec<(String, String)>,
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
                if let Some(file) = text(message, "output_file").filter(|file| !file.is_empty() && self.has_task(task_id)) {
                    keep_bounded(&mut self.output_files, task_id, file.to_string(), FINISHED_LIMIT);
                }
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
        self.output_files.retain(|(id, _)| id != task_id);
        self.prune_finished();
        Some(process)
    }

    /// `takeProcessOutputFile`: where Claude wrote the output of a command that ended.
    pub(crate) fn take_output_file(&mut self, task_id: &str) -> Option<PathBuf> {
        let at = self.output_files.iter().position(|(id, _)| id == task_id)?;
        let file = self.output_files.remove(at).1;
        Some(PathBuf::from(&file)).filter(|path| path.is_absolute() && file.ends_with(OUTPUT_FILE_SUFFIX))
    }

    /// `setProcessOutput`: `None` when the command runs again, or wrote nothing.
    pub(crate) fn set_output(&mut self, task_id: &str, ended_at: &Value, output: &str) -> Option<Value> {
        let process = self.process_mut(task_id).filter(|process| process["endedAt"] == *ended_at && !js_trim(output).is_empty())?;
        process["output"] = json!(output);
        Some(process.clone())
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

/// `readProcessOutputTail`: the last part of the file, empty when it is not readable.
pub(crate) fn read_output_tail(path: &Path) -> String {
    let read = || -> std::io::Result<Vec<u8>> {
        let mut file = std::fs::File::open(path)?;
        let size = file.metadata()?.len();
        file.seek(SeekFrom::Start(size.saturating_sub(OUTPUT_TAIL_BYTES)))?;
        let mut bytes = Vec::new();
        file.take(OUTPUT_TAIL_BYTES).read_to_end(&mut bytes)?;
        Ok(bytes)
    };
    let bytes = read().unwrap_or_default();
    String::from_utf8_lossy(&bytes).trim_start_matches('\u{FFFD}').to_string()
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
    fn a_command_that_ended_shows_the_end_of_its_output() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("b1.output");
        std::fs::write(&file, format!("{}\nAll tests passed.\n", "é".repeat(5_000))).unwrap();
        let mut state = ProcessState::default();
        let started = json!({ "type": "system", "subtype": "task_started", "task_id": "b1", "task_type": "local_bash" });
        let ended = json!({ "type": "system", "subtype": "task_notification", "task_id": "b1", "status": "completed", "output_file": file });
        state.fold(&started, "t0");
        let ended_at = state.fold(&ended, "t1")[0]["endedAt"].clone();
        let path = state.take_output_file("b1").expect("the file of the command");
        assert_eq!(state.take_output_file("b1"), None);
        let output = read_output_tail(&path);
        assert!(output.len() <= 4_096 && output.ends_with("All tests passed.\n") && !output.contains('\u{FFFD}'), "{output}");
        assert_eq!(state.set_output("b1", &json!("t0"), &output), None);
        assert_eq!(state.set_output("b1", &ended_at, &output).unwrap()["output"], json!(output));

        state.fold(&started, "t2");
        let elsewhere = json!({ "type": "system", "subtype": "task_notification", "task_id": "b1", "output_file": "/etc/hosts" });
        state.fold(&elsewhere, "t3");
        assert_eq!(state.take_output_file("b1"), None);
        assert_eq!(read_output_tail(&folder.path().join("missing.output")), "");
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
