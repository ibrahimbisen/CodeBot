use super::closing::{End, close_runtime};
use super::processes::read_output_tail;
use super::{ClaudeAgentClient, ClaudeFailure, Emitter, Inner, Runtime, is_uuid, options, other};
use codebot_runtime::redaction::redact_text;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

pub const BACKGROUND_RESULT_METHOD: &str = "codebot/background-result";
const SPARES_BACKGROUND_WORK_SINCE: [u32; 3] = [2, 1, 358];
const CLOSE_AFTER_LAST_RESULT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Opening {
    New,
    Resume,
    Fork { source: String, at: Option<String> },
}

impl Opening {
    pub(crate) fn has_history(&self) -> bool {
        *self != Opening::New
    }
}

#[derive(Debug, Default)]
pub(crate) struct Detached {
    stops_own_turn: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ForkRequest {
    source: String,
    before: HashSet<String>,
    allow_whole: bool,
}

fn fork_request(params: &Value) -> Option<ForkRequest> {
    let fork = params.get("forkFrom")?;
    let source = options::str_param(fork, "threadId").filter(|id| is_uuid(id))?.to_string();
    let before = fork.get("beforeIds")?.as_array()?.iter().filter_map(Value::as_str).map(str::to_string).collect();
    Some(ForkRequest { source, before, allow_whole: fork.get("allowWhole") == Some(&Value::Bool(true)) })
}

#[derive(Deserialize)]
struct AttachmentRow {
    source_uuid: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TranscriptRow {
    uuid: Option<String>,
    parent_uuid: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    #[serde(default)]
    is_sidechain: bool,
    attachment: Option<AttachmentRow>,
}

#[derive(Debug, PartialEq, Eq)]
enum Cut {
    After(String),
    Whole,
    None,
}

fn find_cut(transcript: impl BufRead, request: &ForkRequest) -> Cut {
    let mut rows: HashMap<String, (Option<String>, bool)> = HashMap::new();
    for line in transcript.lines().map_while(Result::ok) {
        let Ok(row) = serde_json::from_str::<TranscriptRow>(&line) else { continue };
        let Some(uuid) = row.uuid.filter(|_| !row.is_sidechain) else { continue };
        let sent = row.attachment.and_then(|attachment| attachment.source_uuid);
        if request.before.contains(&uuid) || sent.is_some_and(|sent| request.before.contains(&sent)) {
            let mut parent = row.parent_uuid;
            for _ in 0..=rows.len() {
                let Some(id) = parent else { return Cut::None };
                let Some((next, message)) = rows.get(&id) else { return Cut::None };
                if *message {
                    return Cut::After(id);
                }
                parent = next.clone();
            }
            return Cut::None;
        }
        let message = matches!(row.kind.as_deref(), Some("user" | "assistant"));
        rows.insert(uuid, (row.parent_uuid, message));
    }
    if request.allow_whole && rows.values().any(|(_, message)| *message) { Cut::Whole } else { Cut::None }
}

fn opening_of(request: ForkRequest, cwd: &str, config_directory: &Path) -> Option<Opening> {
    let file = crate::history_scan::find_transcript(&request.source, Some(cwd), Some(config_directory), None)?;
    let transcript = BufReader::new(std::fs::File::open(file).ok()?);
    match find_cut(transcript, &request) {
        Cut::After(at) => Some(Opening::Fork { source: request.source, at: Some(at) }),
        Cut::Whole => Some(Opening::Fork { source: request.source, at: None }),
        Cut::None => None,
    }
}

pub(crate) fn spares_background_work(version: &str) -> bool {
    let mut parts = version.split('.').map(|part| part.parse::<u32>().unwrap_or(0));
    let own = [parts.next().unwrap_or(0), parts.next().unwrap_or(0), parts.next().unwrap_or(0)];
    own >= SPARES_BACKGROUND_WORK_SINCE
}

fn is_result(message: &Value) -> bool {
    message.get("subtype") == Some(&json!("task_notification"))
        && message.get("owned_by_subagent") != Some(&Value::Bool(true))
        && (message.get("summary_is_report") == Some(&Value::Bool(true)) || options::str_param(message, "output_file").is_some_and(|file| !file.is_empty()))
}

pub(crate) fn keep_unread_result(runtime: &mut Runtime, message: &Value) {
    if runtime.active_turn.is_none() && is_result(message) {
        runtime.unread_results.push(message.clone());
    }
}

fn send_result(emitter: &Emitter, thread_id: &str, message: &Value) {
    let text = |key: &str| options::str_param(message, key).unwrap_or_default().to_string();
    let report = message.get("summary_is_report") == Some(&Value::Bool(true));
    let output = (!report).then(|| PathBuf::from(text("output_file")));
    let result = json!({
        "threadId": thread_id,
        "taskId": text("task_id"),
        "status": text("status"),
        "report": report,
        "text": redact_text(&text("summary")),
    });
    let emitter = emitter.clone();
    tokio::task::spawn_blocking(move || {
        let mut result = result;
        if let Some(output) = output {
            result["output"] = json!(redact_text(&read_output_tail(&output)));
        }
        emitter.notify(BACKGROUND_RESULT_METHOD, result);
    });
}

pub(crate) fn detached_message(inner: &Arc<Inner>, runtime: &mut Runtime, message: &Value) -> bool {
    let Some(detached) = runtime.detached.as_mut() else { return false };
    let kind = options::str_param(message, "type").unwrap_or_default();
    if message.get("parent_tool_use_id").is_some_and(|parent| !parent.is_null()) {
        return false;
    }
    if is_result(message) {
        send_result(&inner.emitter, &runtime.id, message);
        return false;
    }
    match kind {
        "result" => detached.stops_own_turn = false,
        "assistant" | "stream_event" if !detached.stops_own_turn && spares_background_work(&inner.cli.version) => {
            detached.stops_own_turn = true;
            let query = runtime.query.clone();
            tokio::spawn(async move {
                let _ = query.interrupt(true).await;
            });
        }
        _ => {}
    }
    matches!(kind, "result" | "assistant" | "stream_event" | "user")
}

pub(crate) fn close_when_done(inner: &Arc<Inner>, runtime: &mut Runtime) {
    if runtime.detached.is_none() || runtime.background_tasks > 0 {
        return;
    }
    runtime.awaits_result_turn = false;
    let (inner, thread_id, serial) = (inner.clone(), runtime.id.clone(), runtime.serial);
    tokio::spawn(async move {
        tokio::time::sleep(CLOSE_AFTER_LAST_RESULT).await;
        let mut state = inner.lock();
        let done = |runtime: &&Runtime| runtime.serial == serial && runtime.detached.is_some() && runtime.background_tasks == 0;
        if state.threads.get(&thread_id).filter(done).is_some() {
            close_runtime(&inner, &mut state, &thread_id, End::Closed, false, "left chat done");
        }
    });
}

impl ClaudeAgentClient {
    pub(super) async fn fork_opening(&self, params: &Value, cwd: &str) -> Option<Opening> {
        let request = fork_request(params)?;
        let config_directory = self.inner.config_directory();
        let cwd = cwd.to_string();
        tokio::task::spawn_blocking(move || opening_of(request, &cwd, &config_directory)).await.ok().flatten()
    }

    pub(super) fn background_state(&self, params: &Value) -> Result<Value, ClaudeFailure> {
        let thread_id = options::str_param(params, "threadId").ok_or_else(|| other("threadId is required."))?;
        let state = self.inner.lock();
        let tasks = state.threads.get(thread_id).map_or(0, |runtime| runtime.background_tasks);
        Ok(json!({ "tasks": tasks, "sparesOnStop": spares_background_work(&self.inner.cli.version) }))
    }

    pub(super) fn detach_session(&self, params: &Value) -> Result<Value, ClaudeFailure> {
        let thread_id = options::str_param(params, "threadId").ok_or_else(|| other("threadId is required."))?;
        let mut state = self.inner.lock();
        state.released.remove(thread_id);
        let Some(runtime) = state.threads.get_mut(thread_id) else { return Ok(json!({ "tasks": 0 })) };
        if runtime.active_turn.is_some() {
            return Err(ClaudeFailure::TurnActive);
        }
        for message in std::mem::take(&mut runtime.unread_results) {
            send_result(&self.inner.emitter, thread_id, &message);
        }
        let tasks = runtime.background_tasks;
        if tasks > 0 {
            runtime.detached = Some(Detached::default());
        } else {
            close_runtime(&self.inner, &mut state, thread_id, End::Closed, false, "chat left");
        }
        Ok(json!({ "tasks": tasks }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(before: &[&str], allow_whole: bool) -> ForkRequest {
        ForkRequest { source: "s".into(), before: before.iter().map(|id| (*id).to_string()).collect(), allow_whole }
    }

    const CHAT: &str = concat!(
        r#"{"type":"user","uuid":"u1","parentUuid":null}"#, "\n",
        r#"{"type":"assistant","uuid":"a1","parentUuid":"u1"}"#, "\n",
        "not json\n",
        r#"{"type":"attachment","uuid":"x1","parentUuid":"a1","attachment":{"type":"skill_listing"}}"#, "\n",
        r#"{"type":"assistant","uuid":"u2","parentUuid":"a1","isSidechain":true}"#, "\n",
        r#"{"type":"user","uuid":"u2","parentUuid":"x1"}"#, "\n",
        r#"{"type":"assistant","uuid":"a2","parentUuid":"u2"}"#, "\n",
        r#"{"type":"attachment","uuid":"x2","parentUuid":"a2","attachment":{"type":"queued_command","source_uuid":"steer"}}"#, "\n",
    );

    #[test]
    fn cuts_after_the_last_kept_message() {
        assert_eq!(find_cut(CHAT.as_bytes(), &request(&["u2", "u9"], false)), Cut::After("a1".into()));
        assert_eq!(find_cut(CHAT.as_bytes(), &request(&["steer"], false)), Cut::After("a2".into()));
        assert_eq!(find_cut(CHAT.as_bytes(), &request(&["u1"], true)), Cut::None);
        assert_eq!(find_cut(CHAT.as_bytes(), &request(&["unknown"], false)), Cut::None);
        assert_eq!(find_cut(CHAT.as_bytes(), &request(&["unknown"], true)), Cut::Whole);
    }

    #[test]
    fn only_known_versions_spare_background_work() {
        assert!(spares_background_work("2.1.358"));
        assert!(spares_background_work("2.2.0"));
        assert!(!spares_background_work("2.1.357"));
        assert!(!spares_background_work("unknown"));
    }

    #[test]
    fn steps_of_a_subagent_are_no_results() {
        let done = json!({"subtype": "task_notification", "output_file": "/tmp/x.output"});
        assert!(is_result(&done));
        assert!(is_result(&json!({"subtype": "task_notification", "summary_is_report": true})));
        assert!(!is_result(&json!({"subtype": "task_notification", "output_file": ""})));
        assert!(!is_result(&json!({"subtype": "task_notification", "output_file": "/tmp/x", "owned_by_subagent": true})));
    }
}
