//! `src/backend/agent/handoff-tool-steps.ts`: the work steps (commands, file changes, tool calls) of the turns in the
//! history of a provider session. The session that takes over gets them: after a change of the provider, or when a turn
//! goes on after a usage limit.
use crate::providers::client::{ClientFailure, NO_HISTORY_READER, RuntimeClient};
use codebot_runtime::js_text::{js_trim, utf16_head, utf16_len, utf16_tail};
use codebot_runtime::redaction::redact_text;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::VecDeque;
use std::sync::LazyLock;
use std::time::Duration;

static REASONING_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r":(?:reasoning|thought(?::[0-9]+)?)$").expect("reasoning id"));

const STEP_LIMIT: usize = 1_000;
const OUTPUT_TAIL: usize = 600;
const TURN_LIMIT: usize = 4_000;
const CAPTURED_TURNS: usize = 60;

fn field(item: &Value, key: &str) -> Option<String> {
    item.get(key).and_then(Value::as_str).map(redact_text)
}

fn filled(item: &Value, key: &str) -> Option<String> {
    field(item, key).filter(|text| !text.is_empty())
}

fn clip(text: &str, limit: usize) -> String {
    if utf16_len(text) > limit { format!("{}…", utf16_head(text, limit - 1)) } else { text.to_string() }
}

fn render_step(item: &Value) -> Option<String> {
    let status = field(item, "status").unwrap_or_else(|| "unknown".into());
    match item.get("type").and_then(Value::as_str)? {
        "commandExecution" => {
            let command = filled(item, "command")?;
            let result = match item.get("exitCode").filter(|code| code.is_number()) {
                Some(code) => format!("exit {code}"),
                None => status,
            };
            let line = format!("$ {} ({result})", clip(&command, STEP_LIMIT - OUTPUT_TAIL));
            let output = field(item, "aggregatedOutput").map(|output| js_trim(&output).to_string()).unwrap_or_default();
            Some(match utf16_len(&output) {
                0 => line,
                length if length > OUTPUT_TAIL => format!("{line}\n…{}", utf16_tail(&output, OUTPUT_TAIL)),
                _ => format!("{line}\n{output}"),
            })
        }
        "fileChange" => {
            let changes: Vec<String> = item
                .get("changes")
                .and_then(Value::as_array)?
                .iter()
                .filter_map(|change| {
                    let path = filled(change, "path")?;
                    let kind = change.get("kind").and_then(|kind| field(kind, "type")).unwrap_or_else(|| "change".into());
                    Some(format!("{kind} {path}"))
                })
                .collect();
            (!changes.is_empty()).then(|| format!("files ({status}): {}", clip(&changes.join(", "), STEP_LIMIT)))
        }
        "mcpToolCall" => {
            let tool = filled(item, "tool")?;
            Some(format!("tool {}/{tool} ({status})", field(item, "server").unwrap_or_else(|| "mcp".into())))
        }
        "dynamicToolCall" => {
            let tool = filled(item, "tool")?;
            let namespace = filled(item, "namespace").map(|namespace| format!("{namespace}/")).unwrap_or_default();
            Some(format!("tool {namespace}{tool} ({status})"))
        }
        "toolCall" => Some(format!("tool {} ({status})", clip(&filled(item, "name")?, STEP_LIMIT))),
        "webSearch" => Some(format!("searched: {}", clip(&filled(item, "query")?, STEP_LIMIT))),
        "agentMessage" => {
            let id = item.get("id").and_then(Value::as_str).unwrap_or_default();
            if item.get("phase").and_then(Value::as_str) != Some("commentary") || REASONING_ID.is_match(id) {
                return None;
            }
            let text = field(item, "text")?;
            let text = js_trim(&text);
            (!text.is_empty()).then(|| format!("note: {}", clip(text, STEP_LIMIT)))
        }
        _ => None,
    }
}

/// Folds the fragments of a history, newest turn first, to the text of each turn.
struct Capture {
    turn_id: Option<String>,
    captured: Map<String, Value>,
    kept: VecDeque<String>,
    size: usize,
    omitted: usize,
}

impl Capture {
    fn new(turn_id: Option<String>) -> Self {
        Self { turn_id, captured: Map::new(), kept: VecDeque::new(), size: 0, omitted: 0 }
    }

    /// False when no older turn is needed.
    fn take(&mut self, fragment: &Value) -> bool {
        for step in fragment.get("items").and_then(Value::as_array).into_iter().flatten().filter_map(render_step) {
            self.size += utf16_len(&step) + 1;
            self.kept.push_back(step);
            while self.size > TURN_LIMIT - 100
                && let Some(oldest) = self.kept.pop_front()
            {
                self.size -= utf16_len(&oldest) + 1;
                self.omitted += 1;
            }
        }
        if fragment.get("complete") == Some(&Value::Bool(true)) {
            let turn_id = fragment.get("turnId").and_then(Value::as_str).unwrap_or_default();
            if !self.kept.is_empty() {
                let mut lines = vec!["[work steps]".to_string()];
                if self.omitted > 0 {
                    lines.push(format!("({} earlier steps left out)", self.omitted));
                }
                lines.extend(self.kept.drain(..));
                lines.push("[end work steps]".into());
                self.captured.insert(turn_id.to_string(), json!(lines.join("\n")));
            }
            (self.size, self.omitted) = (0, 0);
            if self.turn_id.as_deref() == Some(turn_id) {
                return false;
            }
        }
        self.captured.len() < CAPTURED_TURNS
    }
}

/// `readCapturedSteps(client, threadId, turnId?)`: the text of each turn with work steps, by turn id. With a turn id the
/// read ends at that turn.
pub async fn read_captured_steps(
    client: &dyn RuntimeClient,
    thread_id: &str,
    turn_id: Option<String>,
    limit: Duration,
) -> Result<Value, ClientFailure> {
    if !client.members().read_history {
        return Err(ClientFailure::Other(NO_HISTORY_READER.into()));
    }
    let mut capture = Capture::new(turn_id);
    let request = json!({ "threadId": thread_id, "items": "full" });
    let mut consume = |fragment: Value| capture.take(&fragment);
    match tokio::time::timeout(limit, client.consume_history(request, &mut consume)).await {
        Ok(result) => result?,
        Err(_) => return Err(ClientFailure::Other("The work steps could not be read in time.".into())),
    }
    Ok(Value::Object(capture.captured))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_step_shows_what_the_agent_did_and_how_it_ended() {
        let long = "x".repeat(700);
        let cases = [
            (json!({ "type": "commandExecution", "command": "bun test", "exitCode": 1, "aggregatedOutput": " 2 failed\n" }), Some("$ bun test (exit 1)\n2 failed".to_string())),
            (json!({ "type": "commandExecution", "command": "ls", "status": "inProgress" }), Some("$ ls (inProgress)".into())),
            (json!({ "type": "commandExecution", "command": "cat x", "exitCode": 0, "aggregatedOutput": long }), Some(format!("$ cat x (exit 0)\n…{}", "x".repeat(600)))),
            (json!({ "type": "fileChange", "status": "completed", "changes": [{ "path": "a.rs", "kind": { "type": "update" } }, { "path": "b.rs" }] }), Some("files (completed): update a.rs, change b.rs".into())),
            (json!({ "type": "mcpToolCall", "server": "linear", "tool": "list", "status": "completed" }), Some("tool linear/list (completed)".into())),
            (json!({ "type": "dynamicToolCall", "namespace": "codebot", "tool": "list_agents", "status": "completed" }), Some("tool codebot/list_agents (completed)".into())),
            (json!({ "type": "webSearch", "query": "tauri tray" }), Some("searched: tauri tray".into())),
            (json!({ "type": "agentMessage", "id": "m1", "phase": "commentary", "text": "I look at the log." }), Some("note: I look at the log.".into())),
            (json!({ "type": "agentMessage", "id": "m1:thought:2", "phase": "commentary", "text": "hidden" }), None),
            (json!({ "type": "agentMessage", "id": "m2", "phase": "final_answer", "text": "Done." }), None),
            (json!({ "type": "reasoning" }), None),
        ];
        for (item, expected) in cases {
            assert_eq!(render_step(&item), expected, "{item}");
        }
    }

    #[test]
    fn the_newest_steps_of_a_long_turn_stay_and_the_read_ends_at_the_turn() {
        let command = |number: usize| json!({ "type": "commandExecution", "command": format!("{number} {}", "y".repeat(300)), "exitCode": 0 });
        let mut capture = Capture::new(Some("wanted".into()));
        assert!(capture.take(&json!({ "turnId": "newer", "items": [{ "type": "userMessage" }], "complete": true })));
        assert!(capture.take(&json!({ "turnId": "wanted", "items": (0..10).map(command).collect::<Vec<_>>(), "complete": false })));
        assert!(!capture.take(&json!({ "turnId": "wanted", "items": (10..20).map(command).collect::<Vec<_>>(), "complete": true })));
        assert_eq!(capture.captured.keys().collect::<Vec<_>>(), ["wanted"]);
        let text = capture.captured["wanted"].as_str().unwrap();
        assert!(text.starts_with("[work steps]\n(8 earlier steps left out)\n$ 8 y"), "{text}");
        assert!(text.ends_with("(exit 0)\n[end work steps]"), "{text}");
        assert!(utf16_len(text) <= TURN_LIMIT);
    }
}
