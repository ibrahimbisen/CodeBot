//! The saved transcript of one subagent: `<project>/<session>/subagents/agent-<task id>.jsonl` of Claude Code.
//! A card keeps only the last 40 steps; this file has all of them.
use super::subagent_cards::tool_step;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const STEP_LIMIT: usize = 400;
const STEP_TEXT_LIMIT: usize = 4_000;
const TASK_LIMIT: usize = 20_000;
const FILE_LIMIT: u64 = 16 * 1024 * 1024;
const SUBAGENT_TOOLS: [&str; 2] = ["Agent", "Task"];

/// A task id of the CLI is letters and digits. Any other text could leave the folder.
pub(crate) fn is_task_id(task_id: &str) -> bool {
    !task_id.is_empty() && task_id.len() <= 128 && task_id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// The file of a subagent next to the session file `session_file`.
pub(crate) fn path_of(session_file: &Path, task_id: &str) -> Option<PathBuf> {
    is_task_id(task_id).then(|| session_file.with_extension("").join("subagents").join(format!("agent-{task_id}.jsonl")))
}

/// The file of a subagent whose chat is not open: its card came from the saved messages of the app.
pub(crate) fn find(config_directory: &Path, task_id: &str) -> Option<PathBuf> {
    let folders = |path: PathBuf| {
        let entries = std::fs::read_dir(path).into_iter().flatten().flatten();
        entries.filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir())).map(|entry| entry.path())
    };
    let mut sessions = folders(config_directory.join("projects")).flat_map(folders);
    sessions.find_map(|session| path_of(&session, task_id).filter(|file| file.is_file()))
}

fn head(text: &str, limit: usize) -> String {
    text.trim().chars().take(limit).collect()
}

#[derive(Debug, PartialEq)]
pub(crate) struct FirstReply {
    pub effort: String,
    pub model: Option<String>,
}

pub(crate) fn first_reply(path: &Path) -> Option<FirstReply> {
    use std::io::{BufRead, BufReader};
    let mut rows = BufReader::new(std::fs::File::open(path).ok()?).lines().map_while(Result::ok);
    // The first reply of a model decides. A search of the later rows would read the whole file, which can be many
    // megabytes, at each message of a subagent whose model has no effort.
    let row = rows.find_map(|line| {
        let row = serde_json::from_str::<Value>(&line).ok()?;
        let model = row.pointer("/message/model").and_then(Value::as_str);
        (row.get("type").and_then(Value::as_str) == Some("assistant") && !model.is_some_and(|model| model.starts_with('<'))).then_some(row)
    })?;
    let effort = row.get("effort").and_then(Value::as_str).filter(|effort| !effort.is_empty())?;
    let model = row.pointer("/message/model").and_then(Value::as_str);
    Some(FirstReply { effort: effort.to_string(), model: model.map(str::to_string) })
}

pub(crate) fn read(path: &Path) -> std::io::Result<Value> {
    let length = std::fs::metadata(path)?.len();
    let bytes = if length > FILE_LIMIT {
        use std::io::{Read, Seek, SeekFrom};
        let mut file = std::fs::File::open(path)?;
        file.seek(SeekFrom::Start(length - FILE_LIMIT))?;
        let mut bytes = Vec::new();
        file.take(FILE_LIMIT).read_to_end(&mut bytes)?;
        bytes
    } else {
        std::fs::read(path)?
    };
    Ok(parse(&String::from_utf8_lossy(&bytes), length > FILE_LIMIT))
}

pub(crate) fn parse(text: &str, cut_at_start: bool) -> Value {
    let mut task: Option<String> = None;
    let mut steps: Vec<Value> = Vec::new();
    let mut answer: Option<String> = None;
    for (line_index, line) in text.lines().enumerate() {
        if cut_at_start && line_index == 0 {
            continue;
        }
        let Ok(row) = serde_json::from_str::<Value>(line) else { continue };
        let kind = row.get("type").and_then(Value::as_str);
        let uuid = row.get("uuid").and_then(Value::as_str).unwrap_or_default();
        let Some(message) = row.get("message").filter(|message| message.is_object()) else { continue };
        match (kind, message.get("content")) {
            (Some("user"), Some(Value::String(prompt))) if task.is_none() => task = Some(head(prompt, TASK_LIMIT)),
            (Some("assistant"), Some(Value::Array(blocks))) => {
                answer = None;
                for (index, block) in blocks.iter().enumerate() {
                    let id = format!("{uuid}:{index}");
                    let text_of = |key: &str| block.get(key).and_then(Value::as_str).map(|text| head(text, STEP_TEXT_LIMIT));
                    let step = match block.get("type").and_then(Value::as_str) {
                        Some("thinking") => text_of("thinking").map(|text| ("thinking", text)),
                        Some("text") => {
                            let text = text_of("text");
                            answer = block.get("text").and_then(Value::as_str).map(|text| head(text, STEP_TEXT_LIMIT));
                            text.map(|text| ("text", text))
                        }
                        Some("tool_use") => {
                            let name = block.get("name").and_then(Value::as_str).unwrap_or_default();
                            let input = block.get("input").unwrap_or(&Value::Null);
                            if SUBAGENT_TOOLS.contains(&name) {
                                let title = input.get("description").and_then(Value::as_str).unwrap_or(name);
                                Some(("tool", head(title, STEP_TEXT_LIMIT)))
                            } else {
                                let (kind, text) = tool_step(name, input);
                                Some((kind, head(&text, STEP_TEXT_LIMIT)))
                            }
                        }
                        _ => None,
                    };
                    if let Some((kind, text)) = step.filter(|(_, text)| !text.is_empty()) {
                        steps.push(json!({ "id": id, "kind": kind, "text": text }));
                    }
                }
            }
            _ => {}
        }
    }
    let omitted = steps.len().saturating_sub(STEP_LIMIT);
    steps.drain(0..omitted);
    json!({ "task": task, "steps": steps, "answer": answer, "omitted": omitted, "partial": cut_at_start })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_transcript_has_the_task_every_step_and_the_last_text_as_answer() {
        let rows = [
            json!({ "type": "user", "uuid": "u1", "message": { "role": "user", "content": "Run the tests" } }),
            json!({ "type": "attachment", "uuid": "x" }),
            json!({ "type": "assistant", "uuid": "a1", "message": { "content": [{ "type": "tool_use", "id": "t1", "name": "Bash", "input": { "command": "ls" } }] } }),
            json!({ "type": "user", "uuid": "u2", "message": { "content": [{ "type": "tool_result", "content": "a" }] } }),
            json!({ "type": "assistant", "uuid": "a2", "message": { "content": [{ "type": "text", "text": "PONG" }] } }),
        ];
        let text = rows.iter().map(Value::to_string).collect::<Vec<_>>().join("\n");
        let transcript = parse(&text, false);
        assert_eq!(transcript["task"], "Run the tests");
        assert_eq!(transcript["answer"], "PONG");
        assert_eq!(transcript["steps"].as_array().map(Vec::len), Some(2));
        assert_eq!(transcript["steps"][0]["kind"], "command");
        assert_eq!(transcript["omitted"], 0);
    }

    #[test]
    fn the_effort_and_model_are_those_of_the_first_reply_and_are_unknown_without_one() {
        let file = std::env::temp_dir().join(format!("codebot-effort-{}.jsonl", std::process::id()));
        let asked = json!({ "type": "user", "effort": "low", "message": { "content": "Run" } }).to_string();
        std::fs::write(&file, &asked).expect("write");
        assert_eq!(first_reply(&file), None);
        let reply = json!({ "type": "assistant", "effort": "xhigh", "message": { "model": "claude-haiku-5-5", "content": [] } });
        std::fs::write(&file, format!("{asked}\n{reply}\n")).expect("write");
        assert_eq!(first_reply(&file), Some(FirstReply { effort: "xhigh".into(), model: Some("claude-haiku-5-5".into()) }));
        std::fs::remove_file(&file).expect("remove");
        assert_eq!(first_reply(&file), None);
    }

    #[test]
    fn a_first_reply_without_effort_ends_the_search() {
        let file = std::env::temp_dir().join(format!("codebot-no-effort-{}.jsonl", std::process::id()));
        let row = |model: &str, effort: Option<&str>| json!({ "type": "assistant", "effort": effort, "message": { "model": model } });
        std::fs::write(&file, format!("{}\n{}\n", row("<synthetic>", None), row("m", Some("high")))).expect("write");
        assert_eq!(first_reply(&file).map(|reply| reply.effort).as_deref(), Some("high"));
        std::fs::write(&file, format!("{}\n{}\n", row("m", None), row("m", Some("high")))).expect("write");
        assert_eq!(first_reply(&file), None);
        std::fs::remove_file(&file).expect("remove");
    }

    #[test]
    fn a_task_id_cannot_leave_the_folder() {
        assert!(path_of(Path::new("/p/s.jsonl"), "../x").is_none());
        assert_eq!(path_of(Path::new("/p/s.jsonl"), "ab12").as_deref(), Some(Path::new("/p/s/subagents/agent-ab12.jsonl")));
    }
}
