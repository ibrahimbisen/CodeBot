use super::processes::{BACKGROUND_PROCESS_UPDATED_METHOD, process_for_notification, read_output_tail};
use super::query::QueryOutput;
use super::subagent_cards::{RESUME_SUBAGENT_TOOL, SUBAGENTS_UPDATED_METHOD, SubagentCards, SubagentChange};
use super::subagent_transcript;
use super::closing::{End, close_runtime, end_failed_query};
use super::host_wait::HostWait;
use super::plan::PLAN_UPDATED_METHOD;
use super::texts::source_text;
use super::{
    ActiveTurn, BackgroundTask, Emitter, Inner, Runtime, State, UsageLimit, is_uuid, new_uuid, now_ms, prompt_uuid, take_prompt,
};
use crate::client::ControlCall;
use crate::history;
use codebot_runtime::js_text::{utf16_head, utf16_len, utf16_tail};
use codebot_runtime::provider_errors::classify_failure_text;
use codebot_runtime::redaction::redact_text;
use codebot_runtime::tool_catalog::claude_bridged_tool_name;
use codebot_runtime::turn_lifecycle::causes::{is_balance_diagnostic, is_plan_limit_diagnostic};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::cell::OnceCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

const TRANSCRIPT_FLUSH: Duration = Duration::from_secs(1);
const MESSAGE_TEXT_LIMIT: usize = 100_000;
const IDENTIFIER_LIMIT: usize = 128;
const TOOL_DESCRIPTION_LIMIT: usize = 120;
const LABELLED_TOOLS: [&str; 3] = ["Bash", "Task", "Agent"];
const STOP_HOOK_FEEDBACK: &str = "Stop hook feedback:\n";
const USAGE_LIMIT_METHOD: &str = "codebot/usageLimit";
const STOP_CONFIRM: Duration = Duration::from_secs(10);
const CACHE_TTL_SHORT_MS: u64 = 5 * 60_000;
const CACHE_TTL_LONG_MS: u64 = 60 * 60_000;
const CONTEXT_USAGE_TIMEOUT: Duration = Duration::from_secs(2);
const STDERR_TAIL_CHARS: usize = 2_048;
const LOST_TASK_LABEL_LENGTH: usize = 160;

fn now_iso() -> String {
    codebot_runtime::turn_lifecycle::util::iso(now_ms() as i64)
}

fn emit_subagents(em: &Emitter, thread_id: &str, changes: impl IntoIterator<Item = SubagentChange>) {
    for change in changes {
        em.notify(SUBAGENTS_UPDATED_METHOD, change.params(thread_id));
    }
}

fn emit_processes(em: &Emitter, thread_id: &str, processes: Vec<Value>) {
    for process in processes {
        em.notify(BACKGROUND_PROCESS_UPDATED_METHOD, json!({"threadId": thread_id, "process": process_for_notification(&process)}));
    }
}

/// `#readProcessOutput`: the output of a command that ended follows its last status.
fn read_process_output(inner: &Arc<Inner>, thread_id: &str, process: Value, file: PathBuf) {
    let (inner, thread_id) = (Arc::clone(inner), thread_id.to_string());
    tokio::task::spawn_blocking(move || {
        let output = read_output_tail(&file);
        let mut state = inner.lock();
        let Some(commands) = state.processes.get_mut(&thread_id) else { return };
        let updated = commands.set_output(s(&process, "id").unwrap_or_default(), &process["endedAt"], &output);
        emit_processes(&inner.emitter, &thread_id, updated.into_iter().collect());
    });
}

pub(crate) fn stop_background_cards(em: &Emitter, state: &mut State, thread_id: &str) {
    let now = now_iso();
    if let Some(cards) = state.subagent_cards.get_mut(thread_id) {
        emit_subagents(em, thread_id, cards.stop(&now));
    }
    if let Some(processes) = state.processes.get_mut(thread_id) {
        emit_processes(em, thread_id, processes.stop(&now));
    }
}

fn rx(cell: &'static OnceLock<Regex>, pattern: &str, fold: bool) -> &'static Regex {
    cell.get_or_init(|| Regex::new(&format!("{}{pattern}", if fold { "(?i)" } else { "" })).expect("valid pattern"))
}

fn is_match(re: &Regex, text: &str) -> bool {
    re.is_match(text)
}

pub(crate) fn sandbox_unavailable(text: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    is_match(rx(&R, r"Sandbox required but unavailable: ([\s\S]+?)\.? Set sandbox\.failIfUnavailable=false", false), text)
}

fn sandbox_blocked(text: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    let pattern = r"(?m)^(?:apply-seccomp: (?:unshare\(|write /proc/self/(?:setgroups|uid_map|gid_map)\b)|bwrap: (?:Failed to make / slave|setting up uid map|No permissions to creat(?:e a new|ing new) namespace|Creating new namespace failed|pivot_root\b|loopback: Failed RTM_NEW(?:ADDR|LINK)|Can't mount proc on (?:/newroot)?/proc: (?:Operation not permitted|Permission denied|Invalid argument)))";
    is_match(rx(&R, pattern, false), text)
}

fn api_credit_empty(text: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    is_match(rx(&R, r"\bcredit balance (?:is )?too low\b", true), text)
}

fn payment_required(text: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    is_match(rx(&R, r"\bAPI Error: 402\b", false), text)
}

fn not_logged_in(text: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    is_match(rx(&R, r"\bnot logged in\b\s*·\s*please run /login\b", true), text)
}

fn cloudflare_block(text: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    let pattern = r"\b403\b[\s\S]*(?:attention required!? \| cloudflare|sorry, you have been blocked|cf-browser-verification|__cf_chl|cdn-cgi/challenge-platform)";
    is_match(rx(&R, pattern, true), text)
}

fn process_exit_text(text: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    is_match(rx(&R, r"^Claude Code process (?:exited with code|terminated by signal) [^.]*$", false), text)
}

fn is_spent_balance(text: &str) -> bool {
    is_balance_diagnostic(text) && !is_plan_limit_diagnostic(text)
}

pub(crate) fn limit_refusal(text: &str) -> Option<String> {
    let reason = classify_failure_text(text);
    ((reason == "rate_limit" || reason == "usage_limit") && !is_plan_limit_diagnostic(text)).then(|| text.to_string())
}

fn s<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn num(x: f64) -> Value {
    if x.is_finite() && x.fract() == 0.0 && x.abs() < 9.0e15 { json!(x as i64) } else { json!(x) }
}

fn text_ends(text: &str) -> String {
    let half = MESSAGE_TEXT_LIMIT / 2;
    if utf16_len(text) <= MESSAGE_TEXT_LIMIT { text.to_string() } else { format!("{}\n…\n{}", utf16_head(text, half), utf16_tail(text, half)) }
}

fn message_thinking_blocks(message: &Value) -> Vec<String> {
    let Some(blocks) = message.get("content").and_then(Value::as_array) else { return Vec::new() };
    blocks
        .iter()
        .filter(|block| block.is_object() && block.get("type") == Some(&json!("thinking")))
        .map(|block| s(block, "thinking").unwrap_or("").to_string())
        .collect()
}

fn message_tool_calls(message: &Value) -> Vec<(String, String, Value)> {
    let Some(blocks) = message.get("content").and_then(Value::as_array) else { return Vec::new() };
    blocks
        .iter()
        .filter(|block| block.get("type") == Some(&json!("tool_use")))
        .filter_map(|block| match (s(block, "id"), s(block, "name")) {
            (Some(id), Some(name)) if !id.is_empty() && !name.is_empty() => {
                Some((id.to_string(), name.to_string(), block.get("input").cloned().unwrap_or(Value::Null)))
            }
            _ => None,
        })
        .collect()
}

fn message_tool_results(message: &Value) -> Vec<(String, String, bool)> {
    let Some(blocks) = message.get("content").and_then(Value::as_array) else { return Vec::new() };
    blocks
        .iter()
        .filter(|block| block.is_object())
        .filter_map(|block| {
            let id = s(block, "tool_use_id").filter(|id| !id.is_empty())?;
            if block.get("type") != Some(&json!("tool_result")) {
                return None;
            }
            let text = match block.get("content") {
                Some(Value::String(text)) => text.clone(),
                Some(Value::Array(parts)) => {
                    parts.iter().filter(|part| part.is_object()).map(|part| s(part, "text").unwrap_or("")).collect::<Vec<_>>().join("\n")
                }
                _ => String::new(),
            };
            Some((id.to_string(), text, block.get("is_error") == Some(&json!(true))))
        })
        .collect()
}

fn taken_message_ids(message: &Value) -> Vec<String> {
    let listed: Vec<String> = message
        .get("user_message_uuids")
        .and_then(Value::as_array)
        .map(|ids| ids.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default();
    if !listed.is_empty() {
        return listed;
    }
    s(message, "user_message_uuid").filter(|id| !id.is_empty()).map(|id| vec![id.to_string()]).unwrap_or_default()
}

fn is_other_turn_result(message: &Value, ids: &std::collections::HashSet<String>) -> bool {
    let taken = taken_message_ids(message);
    if !taken.is_empty() {
        return !taken.iter().any(|id| ids.contains(id));
    }
    message.get("origin").and_then(|o| o.get("kind")) == Some(&json!("task-notification"))
        && message.get("num_turns") == Some(&json!(0))
        && s(message, "subtype") == Some("success")
        && message.get("is_error") != Some(&json!(true))
        && !message.get("result").is_some_and(truthy)
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(text) => !text.is_empty(),
        _ => true,
    }
}

fn reset_seconds(value: Option<&Value>) -> Option<Value> {
    let x = value?.as_f64().filter(|x| x.is_finite() && *x > 0.0)?;
    Some(if x > 100_000_000_000.0 { num(x / 1_000.0) } else { value?.clone() })
}

fn usage_limit_refusal(message: &Value) -> Option<Option<Value>> {
    let params = message.get("api_error_params").filter(|p| p.is_object());
    let info = params.and_then(|p| p.get("rate_limit_info")).filter(|i| i.is_object());
    if s(message, "api_error") != Some("usage_limit_reached") && info.and_then(|i| i.get("status")) != Some(&json!("rejected")) {
        return None;
    }
    Some(reset_seconds(info.and_then(|i| i.get("resetsAt"))))
}

fn pushed_window(value: Option<&Value>, minutes: i64) -> Option<Value> {
    let value = value.filter(|v| v.is_object())?;
    let utilization = value.get("utilization").and_then(Value::as_f64).filter(|x| x.is_finite())?;
    if utilization < 0.0 {
        return None;
    }
    Some(json!({
        "usedPercent": num(utilization * 100.0),
        "windowDurationMins": minutes,
        "resetsAt": reset_seconds(value.get("resetsAt")).unwrap_or(Value::Null),
    }))
}

fn pushed_windows(info: &Value, weekly_key: &str) -> Option<Map<String, Value>> {
    let windows = match (info.get("unifiedWindows").filter(|w| w.is_object()), s(info, "rateLimitType")) {
        (Some(windows), _) => windows.clone(),
        (None, Some(kind)) => json!({ kind: info }),
        _ => json!({}),
    };
    let primary = pushed_window(windows.get("five_hour"), 300);
    let secondary = pushed_window(windows.get(weekly_key), 10_080);
    if primary.is_none() && secondary.is_none() {
        return None;
    }
    let mut out = Map::new();
    if let Some(primary) = primary {
        out.insert("primary".into(), primary);
    }
    if let Some(secondary) = secondary {
        out.insert("secondary".into(), secondary);
    }
    Some(out)
}

fn cache_write_ttl_ms(message: &Value) -> Option<u64> {
    let written = message.get("usage").and_then(|u| u.get("cache_creation")).filter(|w| w.is_object());
    let tokens = |key: &str| written.and_then(|w| w.get(key)).and_then(Value::as_f64).filter(|x| x.is_finite()).unwrap_or(0.0);
    if tokens("ephemeral_5m_input_tokens") > 0.0 {
        return Some(CACHE_TTL_SHORT_MS);
    }
    if tokens("ephemeral_1h_input_tokens") > 0.0 {
        return Some(CACHE_TTL_LONG_MS);
    }
    None
}

fn turn_model_usage(requests: &[(String, String, Value)]) -> Value {
    let mut models: Vec<(String, [Option<f64>; 5])> = Vec::new();
    for (_, model, usage) in requests {
        if !usage.is_object() {
            continue;
        }
        let index = match models.iter().position(|(name, _)| name == model) {
            Some(index) => index,
            None => {
                models.push((model.clone(), [Some(0.0), Some(0.0), Some(0.0), Some(0.0), Some(f64::INFINITY)]));
                models.len() - 1
            }
        };
        let total = &mut models[index].1;
        let mut prompt: Option<f64> = Some(0.0);
        for (slot, field) in
            [(0, "input_tokens"), (1, "cache_read_input_tokens"), (2, "cache_creation_input_tokens"), (3, "output_tokens")]
        {
            let value = match usage.get(field) {
                None | Some(Value::Null) => Some(0.0),
                Some(Value::Number(n)) => n.as_f64(),
                Some(_) => None,
            };
            total[slot] = match (value, total[slot]) {
                (Some(value), Some(sum)) => Some(sum + value),
                _ => None,
            };
            if slot != 3 {
                prompt = match (value, prompt) {
                    (Some(value), Some(prompt)) => Some(prompt + value),
                    _ => None,
                };
            }
        }
        total[4] = match (total[4], prompt) {
            (Some(smallest), Some(prompt)) => Some(smallest.min(prompt)),
            _ => None,
        };
    }
    let mut out = Map::new();
    for (model, total) in models {
        let value = |x: Option<f64>| match x {
            Some(x) if x.is_finite() => num(x),
            _ => Value::Null,
        };
        out.insert(
            model,
            json!({
                "inputTokens": value(total[0]),
                "cacheReadInputTokens": value(total[1]),
                "cacheCreationInputTokens": value(total[2]),
                "outputTokens": value(total[3]),
                "smallestRequestInputTokens": value(total[4]),
            }),
        );
    }
    Value::Object(out)
}

fn step_target(name: &str, input: &Value) -> Vec<(&'static str, String)> {
    if !input.is_object() {
        return Vec::new();
    }
    let text = |key: &str| s(input, key).map(|t| utf16_head(t, IDENTIFIER_LIMIT)).filter(|t| !t.is_empty());
    let mut out = Vec::new();
    if name == "Read"
        && let Some(path) = text("file_path")
    {
        out.push(("path", path));
    }
    if (name == "Grep" || name == "Glob")
        && let Some(pattern) = text("pattern")
    {
        out.push(("pattern", pattern));
    }
    if name == "WebSearch"
        && let Some(query) = text("query")
    {
        out.push(("query", query));
    }
    if name == "WebFetch"
        && let Some(url) = text("url")
    {
        out.push(("url", url));
    }
    out
}

fn completed_tool_input(input: &Value) -> Value {
    let mut kept = Map::new();
    for key in ["skill", "command", "file_path", "path"] {
        if let Some(text) = s(input, key) {
            kept.insert(key.into(), json!(text));
        }
    }
    Value::Object(kept)
}

pub(crate) fn publish_slash_commands(em: &Emitter, rt: &mut Runtime) {
    if let Some(report) = rt.slash_commands.report(&rt.id, rt.host_plugins)
        && let Ok(params) = serde_json::to_value(&report)
    {
        em.notify("codebot/slashCommands/updated", params);
    }
}

pub(crate) fn begin_turn(em: &Emitter, rt: &mut Runtime, turn_id: &str, unprompted: bool) {
    let turn = ActiveTurn {
        compaction_request: false,
        compaction_error: None,
        id: turn_id.to_string(),
        item_id: format!("{turn_id}:assistant"),
        reasoning_item_id: format!("{turn_id}:reasoning"),
        unprompted,
        last_activity_at: now_ms(),
        ..ActiveTurn::default()
    };
    let continues: Vec<String> = if unprompted && !rt.ended_task_turns.iter().any(Option::is_none) {
        rt.ended_task_turns.iter().flatten().cloned().collect()
    } else {
        Vec::new()
    };
    rt.ended_task_turns.clear();
    if !unprompted {
        rt.subagent_limit = None;
    }
    if unprompted {
        rt.takes_own_turns = true;
    }
    rt.active_turn = Some(turn);
    rt.next_turn_id = None;
    rt.awaits_result_turn = false;
    rt.unreported_tasks.clear();
    rt.unread_results.clear();
    rt.plan.start_turn();
    let mut params = json!({"threadId": rt.id, "turn": {"id": turn_id, "status": "inProgress"}});
    if unprompted {
        params["unprompted"] = json!(true);
    }
    if !continues.is_empty() {
        params["continues"] = json!(continues);
    }
    em.notify("turn/started", params);
}

fn output_turn(em: &Emitter, rt: &mut Runtime) {
    if rt.active_turn.is_none() {
        let id = rt.next_turn_id.clone().unwrap_or_else(new_uuid);
        begin_turn(em, rt, &id, true);
    }
}

fn emit_turn_progress(em: &Emitter, rt: &Runtime, detail: String) {
    if let Some(turn) = &rt.active_turn {
        em.notify("codebot/turn-progress", json!({"threadId": rt.id, "turnId": turn.id, "detail": detail}));
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_tool_call(
    em: &Emitter,
    rt: &Runtime,
    id: &str,
    name: &str,
    completed: bool,
    input: Option<&Value>,
    failure: Option<&str>,
    output: Option<&str>,
    result: Option<&Value>,
) {
    let Some(turn) = &rt.active_turn else { return };
    let input_object = input.filter(|i| i.is_object());
    let bridged = name == "mcp__codebot__tool_call" && input_object.is_some_and(|i| s(i, "name") == Some("codebot.send_message"));
    let message = if name == "mcp__codebot__send_message" {
        input
    } else if bridged {
        input.and_then(|i| i.get("arguments"))
    } else {
        None
    };
    let recipients =
        message.filter(|m| m.is_object()).and_then(|m| m.get("recipientAgentIds")).filter(|r| r.is_array()).map(|r| json!({"recipientAgentIds": r}));
    let mut params = Map::new();
    params.insert("threadId".into(), json!(rt.id));
    params.insert("turnId".into(), json!(turn.id));
    if ["Read", "Write", "Edit", "MultiEdit"].contains(&name)
        && let Some(path) = input_object.and_then(|i| s(i, "file_path"))
    {
        params.insert("filePaths".into(), json!([path]));
    }
    if completed
        && failure.is_none()
        && ["Glob", "Grep", "LS"].contains(&name)
        && let Some(input) = input_object
    {
        let paths: Vec<&str> = s(input, "path").into_iter().collect();
        params.insert("folderPaths".into(), json!(paths));
    }
    let mut item = Map::new();
    item.insert("id".into(), json!(id));
    item.insert("type".into(), json!("toolCall"));
    item.insert("name".into(), json!(name));
    item.insert("status".into(), json!(if completed { if failure.is_none() { "completed" } else { "failed" } } else { "in_progress" }));
    if completed && let Some(failure) = failure.filter(|f| !f.is_empty()) {
        item.insert("error".into(), json!(text_ends(failure)));
    }
    if completed
        && failure.is_none_or(str::is_empty)
        && let Some(output) = output.filter(|o| !o.is_empty())
    {
        item.insert("output".into(), json!(text_ends(output)));
    }
    if name == "Skill"
        && let Some(skill) = input_object.and_then(|i| s(i, "skill"))
    {
        item.insert("skill".into(), json!(utf16_head(skill, IDENTIFIER_LIMIT)));
    }
    if !completed
        && LABELLED_TOOLS.contains(&name)
        && let Some(description) = input_object.and_then(|i| s(i, "description"))
    {
        item.insert("description".into(), json!(utf16_head(description, TOOL_DESCRIPTION_LIMIT)));
    }
    if !completed {
        for (key, value) in step_target(name, input.unwrap_or(&Value::Null)) {
            item.insert(key.into(), json!(value));
        }
        if let Some(input) = input {
            item.insert("detailInput".into(), input.clone());
        }
    }
    if completed && let Some(result) = result {
        item.insert("detailResult".into(), result.clone());
    }
    if name == "Bash"
        && let Some(command) = input_object.and_then(|i| s(i, "command"))
    {
        item.insert("command".into(), json!(utf16_head(command, MESSAGE_TEXT_LIMIT)));
    }
    if let Some(recipients) = recipients {
        item.insert(
            "arguments".into(),
            if bridged { json!({"name": "codebot.send_message", "arguments": recipients}) } else { recipients },
        );
    }
    params.insert("item".into(), Value::Object(item));
    em.notify(if completed { "item/completed" } else { "item/started" }, Value::Object(params));
}

/// The tool calls that still run end with their turn.
pub(crate) fn end_tool_calls(em: &Emitter, rt: &mut Runtime) {
    let calls = rt.active_turn.as_mut().map(|turn| std::mem::take(&mut turn.tool_calls)).unwrap_or_default();
    for (id, name, _) in calls {
        emit_tool_call(em, rt, &id, &name, true, None, None, None, None);
    }
}

fn stream_thinking_block(rt: &mut Runtime, index: Option<i64>, starts: bool) -> String {
    let position = index.unwrap_or(-1);
    if let Some((_, known)) = rt.stream_thinking_blocks.iter().find(|(p, _)| *p == position)
        && !starts
    {
        return known.clone();
    }
    let id = rt.stream_message_id.get_or_insert_with(new_uuid).clone();
    let key = format!("{id}:thinking:{}", rt.stream_thinking_blocks.len());
    match rt.stream_thinking_blocks.iter_mut().find(|(p, _)| *p == position) {
        Some(slot) => slot.1 = key.clone(),
        None => rt.stream_thinking_blocks.push((position, key.clone())),
    }
    key
}

fn thinking_block<'a>(turn: &'a ActiveTurn, key: &str) -> Option<&'a String> {
    turn.thinking_blocks.iter().find(|(k, _)| k == key).map(|(_, text)| text)
}

fn append_thinking(em: &Emitter, rt: &mut Runtime, key: &str, delta: &str) {
    let Some(turn) = rt.active_turn.as_mut() else { return };
    if delta.is_empty() {
        return;
    }
    let previous = thinking_block(turn, key).cloned();
    if let Some(previous) = previous.as_ref().filter(|p| !p.is_empty())
        && turn.thinking_tail.as_deref() == Some(key)
    {
        let joined = format!("{previous}{delta}");
        if let Some(slot) = turn.thinking_blocks.iter_mut().find(|(k, _)| k == key) {
            slot.1 = joined;
        }
        emit_thinking(em, rt, delta);
        return;
    }
    set_thinking_block(em, rt, key, &format!("{}{delta}", previous.unwrap_or_default()), true);
}

fn set_thinking_block(em: &Emitter, rt: &mut Runtime, key: &str, text: &str, streamed: bool) {
    let Some(turn) = rt.active_turn.as_ref() else { return };
    if text.is_empty() || thinking_block(turn, key).map(String::as_str) == Some(text) {
        return;
    }
    let begins = thinking_block(turn, key).is_none();
    if streamed && begins {
        flush_narration(em, rt);
    }
    let Some(turn) = rt.active_turn.as_mut() else { return };
    match turn.thinking_blocks.iter_mut().find(|(k, _)| k == key) {
        Some(slot) => slot.1 = text.to_string(),
        None => turn.thinking_blocks.push((key.to_string(), text.to_string())),
    }
    if begins {
        turn.thinking_tail = Some(key.to_string());
    }
    let thinking = turn.thinking_blocks.iter().map(|(_, t)| t.as_str()).collect::<Vec<_>>().join("\n");
    if let Some(delta) = thinking.strip_prefix(turn.thinking.as_str()) {
        let delta = delta.to_string();
        emit_thinking(em, rt, &delta);
        return;
    }
    turn.thinking = thinking;
}

fn emit_thinking(em: &Emitter, rt: &mut Runtime, delta: &str) {
    let thread_id = rt.id.clone();
    let Some(turn) = rt.active_turn.as_mut() else { return };
    if delta.is_empty() {
        return;
    }
    if !turn.thinking_started {
        turn.thinking_started = true;
        em.notify(
            "item/started",
            json!({"threadId": thread_id, "turnId": turn.id, "item": {"id": turn.reasoning_item_id, "type": "agentMessage", "phase": "commentary"}}),
        );
    }
    turn.thinking.push_str(delta);
    em.notify("item/agentMessage/delta", json!({"threadId": thread_id, "turnId": turn.id, "itemId": turn.reasoning_item_id, "delta": delta}));
}

fn buffer_text(rt: &mut Runtime, delta: &str) {
    let Some(turn) = rt.active_turn.as_mut() else { return };
    if delta.is_empty() {
        return;
    }
    turn.text.push_str(delta);
    turn.seen_text.push_str(delta);
}

fn reconcile_text(em: &Emitter, rt: &mut Runtime, complete: &str) {
    let Some(turn) = rt.active_turn.as_mut() else { return };
    if let Some(rest) = complete.strip_prefix(turn.seen_text.as_str()) {
        let rest = rest.to_string();
        buffer_text(rt, &rest);
        return;
    }
    if complete.is_empty() {
        return;
    }
    if let Some(rest) = complete.strip_prefix(turn.published_text.as_str()) {
        turn.text = rest.to_string();
        turn.seen_text = complete.to_string();
        return;
    }
    correct_narration(em, rt, complete);
}

fn correct_narration(em: &Emitter, rt: &mut Runtime, complete: &str) {
    let thread_id = rt.id.clone();
    let Some(turn) = rt.active_turn.as_mut() else { return };
    let Some((last_id, last_text)) = turn.last_narration.clone() else { return };
    let prefix_len = turn.published_text.len().saturating_sub(last_text.len());
    let prefix = turn.published_text[..prefix_len].to_string();
    if !complete.starts_with(&prefix) {
        return;
    }
    let held_back = if !turn.text.is_empty() && complete.ends_with(turn.text.as_str()) { turn.text.len() } else { 0 };
    let end = complete.len().saturating_sub(held_back).max(prefix.len());
    let corrected = complete[prefix.len()..end].to_string();
    if corrected.is_empty() || corrected == last_text {
        return;
    }
    turn.last_narration = Some((last_id.clone(), corrected.clone()));
    turn.published_text = format!("{prefix}{corrected}");
    turn.text = complete[prefix.len() + corrected.len()..].to_string();
    turn.seen_text = complete.to_string();
    em.notify(
        "item/completed",
        json!({"threadId": thread_id, "turnId": turn.id, "item": {"id": last_id, "type": "agentMessage", "phase": "commentary", "text": corrected}}),
    );
}

fn close_blocked_reply(em: &Emitter, rt: &mut Runtime) {
    let Some(turn) = rt.active_turn.as_mut() else { return };
    if !turn.stop_hook_blocked {
        return;
    }
    turn.stop_hook_blocked = false;
    let text = turn.assistant_text();
    reconcile_text(em, rt, &text);
    flush_narration(em, rt);
}

fn flush_narration(em: &Emitter, rt: &mut Runtime) {
    let thread_id = rt.id.clone();
    let Some(turn) = rt.active_turn.as_mut() else { return };
    if turn.text.is_empty() {
        return;
    }
    let text = std::mem::take(&mut turn.text);
    let id = format!("{}:narration:{}", turn.id, turn.narration_count);
    em.notify(
        "item/completed",
        json!({"threadId": thread_id, "turnId": turn.id, "item": {"id": id, "type": "agentMessage", "phase": "commentary", "text": text}}),
    );
    turn.narration_count += 1;
    turn.published_text.push_str(&text);
    turn.last_narration = Some((id, text));
}

fn emit_context_usage(em: &Emitter, rt: &Runtime, used: Option<&Value>, window: Option<&Value>, categories: Option<Vec<Value>>) {
    let used_number = used.and_then(Value::as_f64).filter(|x| x.is_finite() && *x >= 0.0);
    let window_number = window.and_then(Value::as_f64).filter(|x| x.is_finite() && *x > 0.0);
    let (Some(_), Some(model_window)) = (used_number, window_number) else { return };
    let shown_window = rt.context_limit.map_or(model_window, |limit| limit.min(model_window));
    let mut usage = json!({"last": {"totalTokens": used}, "modelContextWindow": num(shown_window), "estimated": true});
    if let Some(categories) = categories {
        usage["categories"] = json!(categories);
    }
    em.notify("thread/tokenUsage/updated", json!({"threadId": rt.id, "tokenUsage": usage}));
}

fn hold_subagent_limit(rt: &mut Runtime, message: &Value) {
    let text = history::message_text(message.get("message").unwrap_or(&Value::Null));
    let refusal = usage_limit_refusal(message);
    if is_spent_balance(&text) || (refusal.is_none() && !is_plan_limit_diagnostic(&text)) {
        return;
    }
    if rt.active_turn.as_ref().is_some_and(|turn| !turn.unprompted) {
        return;
    }
    rt.subagent_limit = Some(UsageLimit {
        resets_at: refusal.flatten(),
        text: Some(if text.is_empty() { source_text("error.provider.usageLimitReached", &[]) } else { text }),
    });
}

fn claude_background_task(task: &Value) -> Option<BackgroundTask> {
    let id = s(task, "id").or_else(|| s(task, "task_id"))?;
    let description = s(task, "description").unwrap_or("").split_whitespace().collect::<Vec<_>>().join(" ");
    Some(BackgroundTask {
        id: id.to_string(),
        kind: s(task, "task_type").unwrap_or("").to_string(),
        description: description.chars().take(LOST_TASK_LABEL_LENGTH).collect(),
    })
}

fn note_ended_task(em: &Emitter, rt: &mut Runtime, message: &Value, task_id: &str, origin: Option<String>) {
    match rt.active_turn.as_ref() {
        None => {
            rt.ended_task_turns.push(origin);
            if let Some(run_id) = s(message, "run_id") {
                let session = s(message, "session_id").unwrap_or(&rt.id).to_string();
                rt.next_turn_id = Some(history::claude_task_turn_id(&session, task_id, run_id));
            }
        }
        Some(turn) if turn.unprompted && origin.as_deref() != Some(turn.id.as_str()) => {
            em.notify("codebot/turn-continues", json!({"threadId": rt.id, "turnId": turn.id, "continues": origin}));
        }
        _ => {}
    }
}

fn prompt_lifecycle(inner: &Inner, state: &mut State, thread_id: &str, uuid: Option<&str>, lifecycle: Option<&str>) {
    let Some(rt) = state.threads.get_mut(thread_id) else { return };
    let prompt_ids = rt.prompt_ids.clone();
    let Some(turn) = rt.active_turn.as_mut() else { return };
    let Some(prompt) = turn.prompt.as_mut() else { return };
    if uuid.is_none() || uuid != prompt.message.get("uuid").and_then(Value::as_str) {
        return;
    }
    if lifecycle == Some("started") {
        turn.prompt_started = true;
    }
    if lifecycle != Some("completed") || turn.prompt_started {
        return;
    }
    if prompt.retries >= super::SKIPPED_PROMPT_RETRIES {
        tracing::warn!(thread_id, retries = prompt.retries, "Claude skipped a message with each new id.");
        let text = source_text("error.provider.acpNoAnswer", &[("provider", "Claude".to_string())]);
        complete_turn(inner, state, thread_id, "failed", Some(text), false);
        return;
    }
    let requested = prompt.requested_id.clone().unwrap_or_else(|| turn.id.clone());
    let retry_id = prompt_uuid(&prompt_ids, Some(&requested));
    take_prompt(&prompt_ids, &retry_id);
    prompt.message["uuid"] = json!(retry_id);
    prompt.retries += 1;
    let message = prompt.message.clone();
    turn.message_ids.insert(retry_id);
    let _ = rt.query.push(message);
}

pub(crate) fn complete_turn(inner: &Inner, state: &mut State, thread_id: &str, status: &str, error: Option<String>, process_ends: bool) {
    let api_key = inner.uses_api_key(state);
    let claude_account = status == "failed" && inner.on_claude_account();
    let em = &inner.emitter;
    let Some(rt) = state.threads.get_mut(thread_id) else { return };
    let Some(turn) = rt.active_turn.as_ref() else { return };
    if rt.compacting && status != "completed" {
        rt.compacting = false;
        em.notify("codebot/context-compaction", json!({"threadId": rt.id, "status": "failed"}));
    }
    if turn.thinking_started {
        em.notify(
            "item/completed",
            json!({"threadId": rt.id, "turnId": turn.id, "item": {"id": turn.reasoning_item_id, "type": "agentMessage", "phase": "commentary", "text": turn.thinking}}),
        );
    }
    em.notify(
        "item/completed",
        json!({"threadId": rt.id, "turnId": turn.id, "item": {"id": turn.item_id, "type": "agentMessage", "text": turn.text}}),
    );
    if status == "failed"
        && let Some(error) = error.filter(|e| !e.is_empty())
    {
        let blocked = cloudflare_block(&error);
        if blocked {
            tracing::warn!(error = %redact_text(&error), "Cloudflare blocked a Claude request.");
        }
        let sign_in_failed = !blocked && (turn.authentication_failed || not_logged_in(&error));
        let billing = turn.billing_failed || (turn.balance_spent && is_balance_diagnostic(&error));
        let folder = codebot_runtime::folder_access::text_block(&error);
        let home = folder.and_then(|_| codebot_runtime::folder_access::home_dir());
        let message = match (&rt.custom_api_host, folder) {
            (_, Some(block)) => codebot_runtime::folder_access::folder_message(&rt.config.cwd, block, home.as_deref()),
            (Some(host), None) if billing || payment_required(&error) => source_text(
                "error.provider.claudeCustomEndpointBilling",
                &[("host", host.clone()), ("detail", error.clone())],
            ),
            _ => turn_error(&error, api_key, !api_key && rt.first_party_api && claude_account),
        };
        let crashed = message == error && process_exit_text(error.split(". stderr: ").next().unwrap_or("")) && classify_failure_text(&message) == "unknown";
        let mut params = json!({"threadId": rt.id, "turnId": turn.id, "message": message});
        let cause = if let Some(block) = folder {
            // Not `provider_exited`: the CLI stops again at each start in a refused folder, so the turn must not continue.
            Some(if block == codebot_runtime::folder_access::FolderBlock::Missing { "not_found" } else { "permission" })
        } else if blocked {
            Some("provider_unavailable")
        } else if sign_in_failed {
            Some("authentication")
        } else if billing {
            Some("billing")
        } else if turn.model_not_found {
            Some("model_not_found")
        } else if turn.stalled {
            Some("stalled")
        } else if crashed {
            Some("provider_exited")
        } else {
            None
        };
        if let Some(cause) = cause {
            params["causeCode"] = json!(cause);
        }
        em.notify("error", params);
    }
    let ended_turn = turn.id.clone();
    let ended = state.subagent_cards.get_mut(thread_id).and_then(|cards| cards.end_turn(&ended_turn, &now_iso()));
    emit_subagents(em, thread_id, ended);
    let Some(rt) = state.threads.get_mut(thread_id) else { return };
    let Some(turn) = rt.active_turn.as_ref() else { return };
    let mut turn_value = json!({"id": turn.id, "status": status});
    if process_ends && !turn.stop_requested {
        let turn_id = turn.id.clone();
        let unread: Vec<String> = rt.unread_steers.iter().filter(|(_, _, owner)| *owner == turn_id).map(|(_, delivery, _)| delivery.clone()).collect();
        rt.unread_steers.retain(|(_, _, owner)| *owner != turn_id);
        if !unread.is_empty() {
            turn_value["unreadSteers"] = json!(unread);
        }
    }
    em.notify("turn/completed", json!({"threadId": rt.id, "turn": turn_value}));
    rt.active_turn = None;
    if rt.unread_steers.is_empty() {
        rt.idle_since = now_ms();
    } else {
        rt.idle_since = 0;
    }
}

fn turn_error(error: &str, api_key: bool, claude_account: bool) -> String {
    if api_key && api_credit_empty(error) {
        return source_text("error.provider.claudeApiKeyNoCredit", &[]);
    }
    if claude_account && api_credit_empty(error) {
        return source_text("error.provider.claudeAccountNoCredit", &[]);
    }
    if cloudflare_block(error) {
        return source_text("error.provider.claudeServiceBlocked", &[]);
    }
    if !api_key && not_logged_in(error) {
        return source_text("error.provider.signInExpired", &[("provider", "Claude".to_string())]);
    }
    if sandbox_unavailable(error) { source_text("error.agent.claudeNoSandbox", &[]) } else { error.to_string() }
}

fn fast_mode_warning(reason: &str) -> Option<String> {
    let key = match reason {
        "extra_usage_disabled" => "status.provider.claudeFastModeNeedsUsageCredits",
        "free" => "status.provider.claudeFastModeNotOnPlan",
        "not_first_party" => "status.provider.claudeFastModeNotFirstParty",
        "model_not_allowed" => "status.provider.claudeFastModeModelNotAllowed",
        "disabled_by_env" | "preference" => "status.provider.claudeFastModeTurnedOff",
        "pending" | "sdk_opt_in_required" => return None,
        _ => "status.provider.claudeFastModeUnavailable",
    };
    Some(source_text(key, &[]))
}

fn is_current(state: &State, thread_id: &str, serial: u64) -> bool {
    state.threads.get(thread_id).is_some_and(|rt| rt.serial == serial)
}

pub(crate) async fn consume(inner: Arc<Inner>, thread_id: String, serial: u64, mut outputs: mpsc::UnboundedReceiver<QueryOutput>) {
    loop {
        let Some(output) = outputs.recv().await else { break };
        match output {
            QueryOutput::Message(message) => {
                let mut state = inner.lock();
                if !is_current(&state, &thread_id, serial) {
                    return;
                }
                handle_message(&inner, &mut state, &thread_id, &message);
            }
            QueryOutput::Control(call) => handle_control(&inner, &thread_id, serial, call),
            QueryOutput::ControlCancelled(id) => cancel_control(&inner, &id),
            QueryOutput::Diagnostic(message) => {
                let _ = inner.emitter.0.send(super::AgentEvent::Diagnostic { message });
            }
            QueryOutput::Done => return end_process(&inner, &thread_id, serial, "Claude Code process exited with code 0"),
            QueryOutput::Failed(error) => return end_process(&inner, &thread_id, serial, &error),
        }
    }
}

/// The process of a chat ended, and the app did not close it.
fn end_process(inner: &Inner, thread_id: &str, serial: u64, error: &str) {
    let mut state = inner.lock();
    if !state.running {
        return;
    }
    let Some(rt) = state.threads.get(thread_id).filter(|rt| rt.serial == serial) else { return };
    let error = with_stderr(error, &rt.query.stderr());
    end_failed_query(inner, &mut state, thread_id, error);
}

fn with_stderr(error: &str, stderr: &str) -> String {
    if !process_exit_text(error) {
        return error.to_string();
    }
    let redacted = redact_text(stderr);
    let tail = codebot_runtime::js_text::js_trim(&utf16_tail(&redacted, STDERR_TAIL_CHARS)).to_string();
    if tail.is_empty() { error.to_string() } else { format!("{error}. stderr: {tail}") }
}

/// Whether the failure means that no chat can start (Claude can't be run at all), not just this chat.
pub(crate) fn provider_unusable(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    lower.contains("failed to spawn") || lower.contains("no such file or directory") || lower.contains("not found")
}

pub(crate) fn handle_message(inner: &Arc<Inner>, state: &mut State, thread_id: &str, message: &Value) {
    let em = &inner.emitter;
    let weekly_key = state.weekly_limit_key.clone();
    let State { threads, cache_ttls, turn_context, subagent_cards, processes, .. } = state;
    let Some(rt) = threads.get_mut(thread_id) else { return };
    let kind = s(message, "type").unwrap_or("");
    let subtype = s(message, "subtype");
    let parent = message.get("parent_tool_use_id").filter(|p| truthy(p));
    let parent_is_null = message.get("parent_tool_use_id") == Some(&Value::Null);
    rt.last_output_at = now_ms();
    if let Some(turn) = rt.active_turn.as_mut() {
        turn.last_activity_at = rt.last_output_at;
    }
    rt.answered = true;
    if parent.is_none() {
        for uuid in taken_message_ids(message) {
            rt.unread_steers.retain(|(id, _, _)| *id != uuid);
        }
    }
    if kind == "command_lifecycle" {
        let command = s(message, "command_uuid");
        if s(message, "state") == Some("started")
            && let Some(command) = command
        {
            rt.unread_steers.retain(|(id, _, _)| id != command);
        }
        let command = command.map(str::to_string);
        let lifecycle = s(message, "state").map(str::to_string);
        prompt_lifecycle(inner, state, thread_id, command.as_deref(), lifecycle.as_deref());
        return;
    }
    if parent.is_some() || kind == "user" || kind == "result" || subtype.is_some_and(|subtype| subtype.starts_with("task_")) {
        fill_subagent_efforts(inner, subagent_cards, thread_id, &rt.config.cwd);
    }
    if parent_is_null
        && (kind == "stream_event" || kind == "assistant")
        && let Some(turn) = rt.active_turn.as_mut()
    {
        turn.prompt_started = true;
    }
    if kind == "assistant" {
        let body = message.get("message").unwrap_or(&Value::Null);
        if rt.resumed_usage
            && let (Some(id), Some(model)) = (s(body, "id").filter(|t| !t.is_empty()), s(body, "model").filter(|t| !t.is_empty()))
            && body.is_object()
        {
            let usage = body.get("usage").cloned().unwrap_or(Value::Null);
            match rt.request_usage.iter_mut().find(|(request, _, _)| request == id) {
                Some(slot) => {
                    slot.1 = model.to_string();
                    slot.2 = usage;
                }
                None => rt.request_usage.push((id.to_string(), model.to_string(), usage)),
            }
        }
        if parent.is_none()
            && let Some(ttl) = cache_write_ttl_ms(body)
        {
            cache_ttls.insert(rt.id.clone(), ttl);
        }
    }
    super::rewind::keep_unread_result(rt, message);
    if super::rewind::detached_message(inner, rt, message) {
        return;
    }
    if kind == "system" && subtype == Some("init") {
        let refetch = rt.slash_commands.fold_init_message(message);
        publish_slash_commands(em, rt);
        if refetch {
            tracing::debug!(thread_id, "Claude lists commands that its initialize answer did not list.");
        }
        super::mcp_servers::report_failed(inner, &rt.query, message);
    }
    if kind == "system" && subtype == Some("commands_changed") {
        rt.slash_commands.fold_command_list(message.get("commands").unwrap_or(&Value::Null));
        publish_slash_commands(em, rt);
        return;
    }
    if kind == "conversation_reset" && s(message, "new_conversation_id").is_some() {
        return;
    }
    if kind == "system" && subtype == Some("status") {
        let status = if s(message, "status") == Some("compacting") {
            Some("running")
        } else {
            match s(message, "compact_result") {
                Some("success") => Some("completed"),
                Some("failed") => Some("failed"),
                _ => None,
            }
        };
        if let Some(status) = status {
            rt.compacting = status == "running";
            // Claude ends the turn of a failed `/compact` with a success result; the app must not call it done.
            if status == "failed"
                && let Some(turn) = rt.active_turn.as_mut().filter(|turn| turn.compaction_request)
            {
                let reason = s(message, "compact_error").filter(|reason| !reason.is_empty());
                turn.compaction_error = Some(reason.unwrap_or("Claude could not compact the context.").to_string());
            }
            em.notify("codebot/context-compaction", json!({"threadId": rt.id, "status": status}));
        }
        return;
    }
    if kind == "system" && subtype == Some("api_retry") {
        let (Some(attempt), Some(max)) = (message.get("attempt").filter(|a| a.is_number()), message.get("max_retries").filter(|m| m.is_number()))
        else {
            return;
        };
        let Some(turn) = rt.active_turn.as_mut() else { return };
        turn.retrying = true;
        let key = if message.get("error_status") == Some(&Value::Null) && !message.get("no_response").is_some_and(truthy) {
            "status.provider.retryUnreachable"
        } else {
            "status.provider.retryServerError"
        };
        let detail = source_text(key, &[("provider", "Claude".into()), ("attempt", attempt.to_string()), ("maxAttempts", max.to_string())]);
        emit_turn_progress(em, rt, detail);
        return;
    }
    if (kind == "stream_event" || kind == "assistant")
        && !message.get("error").is_some_and(truthy)
        && rt.active_turn.as_ref().is_some_and(|turn| turn.retrying)
    {
        if let Some(turn) = rt.active_turn.as_mut() {
            turn.retrying = false;
        }
        emit_turn_progress(em, rt, source_text("status.provider.retryRecovered", &[("provider", "Claude".into())]));
    }
    if kind == "system" && (subtype == Some("background_tasks_changed") || subtype.is_some_and(|s| s.starts_with("task_"))) {
        let commands = processes.entry(thread_id.to_string()).or_default();
        let folded = commands.fold(message, &now_iso());
        for process in folded.iter().filter(|process| s(process, "status") != Some("running")) {
            if let Some(file) = s(process, "id").and_then(|id| commands.take_output_file(id)) {
                read_process_output(inner, thread_id, process.clone(), file);
            }
        }
        emit_processes(em, thread_id, folded);
    }
    if kind == "system" && subtype == Some("background_tasks_changed") {
        if let Some(listed) = message.get("tasks").and_then(Value::as_array) {
            let ended = subagent_cards.entry(thread_id.to_string()).or_default().end_missing_tasks(listed, &now_iso());
            emit_subagents(em, thread_id, ended);
        }
        let before = rt.background_tasks;
        let listed = message.get("tasks").and_then(Value::as_array);
        let tasks: Vec<&Value> =
            listed.map(|tasks| tasks.iter().filter(|task| task.get("ambient") != Some(&json!(true))).collect()).unwrap_or_default();
        rt.background_tasks = tasks.len();
        if !tasks.is_empty() {
            rt.takes_own_turns = true;
        }
        let roster: Vec<BackgroundTask> = tasks.iter().filter_map(|task| claude_background_task(task)).collect();
        if rt.active_turn.is_none() {
            let gone: Vec<BackgroundTask> =
                rt.background_roster.iter().filter(|task| !roster.iter().any(|now| now.id == task.id)).cloned().collect();
            rt.unreported_tasks.extend(gone);
        }
        rt.background_roster = roster;
        if (before > 0) != (rt.background_tasks > 0) || rt.background_tasks > before {
            em.notify("codebot/background-work", json!({"threadId": rt.id, "running": rt.background_tasks > 0}));
        }
        if rt.active_turn.is_none() && before > 0 && rt.background_tasks == 0 {
            rt.awaits_result_turn = true;
            rt.idle_since = 0;
        }
        super::rewind::close_when_done(inner, rt);
        return;
    }
    if kind == "system"
        && let Some(subtype) = subtype.filter(|s| s.starts_with("task_"))
    {
        if let Some(task_id) = s(message, "task_id") {
            if subtype == "task_started" {
                let origin = if message.get("owned_by_subagent") == Some(&json!(true)) {
                    Some(None)
                } else {
                    let parent_origin = s(message, "parent_task_id").and_then(|p| rt.task_turns.get(p).cloned());
                    parent_origin.or_else(|| rt.active_turn.as_ref().map(|turn| Some(turn.id.clone())))
                };
                if let Some(origin) = origin {
                    rt.task_turns.insert(task_id.to_string(), origin);
                }
            } else if subtype == "task_notification" {
                let owner = rt.task_turns.remove(task_id);
                match owner {
                    Some(None) => {}
                    Some(Some(turn)) => note_ended_task(em, rt, message, task_id, Some(turn)),
                    None => note_ended_task(em, rt, message, task_id, None),
                }
            }
        }
        let resume_turn = rt.active_turn.as_ref().filter(|turn| {
            s(message, "tool_use_id").and_then(|id| turn.tool_call(id)).is_some_and(|(_, name, _)| name == RESUME_SUBAGENT_TOOL)
        });
        let resume_turn_id = resume_turn.map(|turn| turn.id.clone());
        let change = subagent_cards.entry(thread_id.to_string()).or_default().fold_task(message, &now_iso(), resume_turn_id.as_deref());
        emit_subagents(em, thread_id, change);
        return;
    }
    if kind == "system" && subtype == Some("compact_boundary") {
        rt.compacting = false;
        turn_context.resend(&rt.id);
        em.notify("codebot/context-compaction", json!({"threadId": rt.id, "status": "completed"}));
        return;
    }
    if let Some(usage) = message.get("context_usage").filter(|u| u.is_object())
        && parent.is_none()
    {
        emit_context_usage(em, rt, usage.get("total_tokens"), usage.get("raw_max_tokens"), None);
    }
    if kind == "rate_limit_event" {
        let Some(info) = message.get("rate_limit_info").filter(|i| i.is_object()) else { return };
        if info.get("status") == Some(&json!("rejected"))
            && let Some(turn) = rt.active_turn.as_mut()
        {
            let text = turn.usage_limit.as_ref().and_then(|limit| limit.text.clone());
            turn.usage_limit = Some(UsageLimit { resets_at: reset_seconds(info.get("resetsAt")), text });
        }
        if let Some(windows) = pushed_windows(info, &weekly_key) {
            let mut limits = Map::new();
            limits.insert("limitId".into(), json!("claude"));
            limits.extend(windows);
            em.notify("account/rateLimits/updated", json!({"rateLimits": Value::Object(limits)}));
        }
        return;
    }
    if (kind == "stream_event" || kind == "assistant")
        && rt.active_turn.is_none()
        && parent_is_null
        && let Some(uuid) = s(message, "user_message_uuid").filter(|u| is_uuid(u))
        && !message.get("resume_reason").is_some_and(truthy)
    {
        rt.next_turn_id = Some(uuid.to_string());
    }
    if kind == "stream_event" && parent_is_null {
        let event = message.get("event").unwrap_or(&Value::Null);
        let event_type = s(event, "type");
        let block_type = event.get("content_block").and_then(|b| s(b, "type"));
        let index = event.get("index").and_then(Value::as_f64).map(|i| i as i64);
        if event_type == Some("message_start") {
            close_blocked_reply(em, rt);
            rt.stream_message_id = event.get("message").and_then(|m| s(m, "id")).map(str::to_string);
            rt.stream_thinking_blocks.clear();
        } else if event_type == Some("content_block_start") && block_type == Some("thinking") {
            stream_thinking_block(rt, index, true);
        } else if event_type == Some("content_block_start") && matches!(block_type, Some("tool_use" | "server_tool_use" | "mcp_tool_use")) {
            flush_narration(em, rt);
        } else if event_type == Some("content_block_delta")
            && let Some(delta) = event.get("delta").filter(|d| d.is_object())
        {
            if s(delta, "type") == Some("text_delta")
                && let Some(text) = s(delta, "text")
            {
                output_turn(em, rt);
                buffer_text(rt, text);
            } else if s(delta, "type") == Some("thinking_delta")
                && let Some(thinking) = s(delta, "thinking")
            {
                output_turn(em, rt);
                let key = stream_thinking_block(rt, index, false);
                append_thinking(em, rt, &key, thinking);
            }
        }
        return;
    }
    if kind == "assistant" && parent.is_some() && s(message, "uuid").is_some_and(|u| !u.is_empty()) {
        if s(message, "error") == Some("rate_limit") {
            hold_subagent_limit(rt, message);
        }
        if let (Some(parent), Some(uuid)) = (parent.and_then(Value::as_str), s(message, "uuid")) {
            let body = message.get("message").unwrap_or(&Value::Null);
            if let Some(cards) = subagent_cards.get_mut(thread_id)
                && let Some(change) = cards.fold_message(parent, uuid, body, &now_iso())
            {
                let (now, later) = cards.pace_steps(change, Instant::now());
                emit_subagents(em, thread_id, now);
                if let Some(wait) = later {
                    send_subagent_steps_later(inner.clone(), thread_id.to_string(), wait);
                }
            }
            if subagent_cards.get(thread_id).is_some_and(|cards| cards.lacks_effort()) {
                fill_subagent_efforts_soon(inner.clone(), thread_id.to_string());
            }
        }
        return;
    }
    if kind == "assistant" {
        let body = message.get("message").unwrap_or(&Value::Null);
        let Some(uuid) = s(message, "uuid").filter(|u| !u.is_empty()).map(str::to_string) else { return };
        if !parent_is_null || history::is_no_response_placeholder(body) {
            return;
        }
        output_turn(em, rt);
        let text = history::message_text(body);
        let error = s(message, "error");
        if error == Some("rate_limit") {
            let refusal = usage_limit_refusal(message);
            let Some(turn) = rt.active_turn.as_mut() else { return };
            if is_spent_balance(&text) {
                turn.usage_limit = None;
                turn.balance_spent = true;
            } else if turn.usage_limit.is_some() || refusal.is_some() || is_plan_limit_diagnostic(&text) {
                let resets_at = refusal.flatten().or_else(|| turn.usage_limit.as_ref().and_then(|l| l.resets_at.clone()));
                turn.usage_limit = Some(UsageLimit { resets_at, text: (!text.is_empty()).then(|| text.clone()) });
                return;
            }
        }
        if let Some(turn) = rt.active_turn.as_mut() {
            match error {
                Some("authentication_failed") => turn.authentication_failed = true,
                Some("billing_error") => turn.billing_failed = true,
                Some("model_not_found") => turn.model_not_found = true,
                _ => {}
            }
        }
        if error.is_some_and(|e| !e.is_empty() && e != "max_output_tokens") {
            return;
        }
        close_blocked_reply(em, rt);
        let thinking = history::message_thinking(body);
        if !thinking.is_empty() {
            let before = history::text_before_thinking(body);
            if !before.is_empty() {
                set_assistant_message(rt, &uuid, &before);
                let up_to = rt.active_turn.as_ref().map(ActiveTurn::assistant_text).unwrap_or_default();
                reconcile_text(em, rt, &up_to);
                flush_narration(em, rt);
            }
        }
        let fresh = rt.active_turn.as_mut().is_some_and(|turn| turn.thinking_snapshots.insert(uuid.clone()));
        if fresh {
            let message_id = s(body, "id").filter(|i| !i.is_empty()).unwrap_or(&uuid).to_string();
            for block in message_thinking_blocks(body) {
                let Some(turn) = rt.active_turn.as_mut() else { break };
                let ordinal = turn.thinking_snapshot_counts.get(&message_id).copied().unwrap_or(0);
                turn.thinking_snapshot_counts.insert(message_id.clone(), ordinal + 1);
                if !block.is_empty() {
                    set_thinking_block(em, rt, &format!("{message_id}:thinking:{ordinal}"), &block, false);
                }
            }
        }
        if !text.is_empty() {
            set_assistant_message(rt, &uuid, &text);
            let all = rt.active_turn.as_ref().map(ActiveTurn::assistant_text).unwrap_or_default();
            reconcile_text(em, rt, &all);
        }
        let calls = message_tool_calls(body);
        if !calls.is_empty() {
            if let Some(turn) = rt.active_turn.as_mut() {
                turn.ran_tools = true;
            }
            flush_narration(em, rt);
        }
        for (id, name, input) in calls {
            let Some(turn) = rt.active_turn.as_mut() else { break };
            if turn.tool_call(&id).is_some() {
                continue;
            }
            let raw_name = name;
            let name = claude_bridged_tool_name(&raw_name, &input);
            turn.tool_calls.push((id.clone(), name.clone(), completed_tool_input(&input)));
            let turn_id = turn.id.clone();
            processes.entry(thread_id.to_string()).or_default().note_command(&id, &raw_name, &input);
            emit_tool_call(em, rt, &id, &name, false, Some(&input), None, None, None);
            if let Some(plan) = rt.plan.fold_call(&id, &raw_name, &input) {
                em.notify(PLAN_UPDATED_METHOD, json!({"threadId": thread_id, "turnId": turn_id, "explanation": null, "plan": plan}));
            }
            let change = subagent_cards.entry(thread_id.to_string()).or_default().fold_call(&turn_id, &id, &raw_name, &input, &now_iso());
            emit_subagents(em, thread_id, change);
        }
        return;
    }
    if kind == "user" {
        let Some(turn) = rt.active_turn.as_mut() else { return };
        let body = message.get("message").unwrap_or(&Value::Null);
        if parent.is_none() && history::message_text(body).starts_with(STOP_HOOK_FEEDBACK) {
            turn.stop_hook_blocked = true;
        }
        for (id, text, is_error) in message_tool_results(body) {
            let result = message.get("tool_use_result");
            if parent.is_none() {
                rt.plan.fold_result(&id, result, &text);
            }
            let change = subagent_cards.get_mut(thread_id).and_then(|cards| cards.fold_result(&id, result, is_error, &text, &now_iso()));
            emit_subagents(em, thread_id, change);
            let Some(turn) = rt.active_turn.as_mut() else { break };
            let Some(index) = turn.tool_calls.iter().position(|(call, _, _)| *call == id) else { continue };
            let (_, name, input) = turn.tool_calls.remove(index);
            let result = message.get("tool_use_result").filter(|_| !is_error);
            emit_tool_call(
                em,
                rt,
                &id,
                &name,
                true,
                Some(&input),
                is_error.then_some(text.as_str()),
                (!is_error).then_some(text.as_str()),
                result,
            );
            let workspace_only = rt.config.workspace_only;
            let Some(turn) = rt.active_turn.as_mut() else { break };
            if is_error && name == "Bash" && workspace_only && !turn.sandbox_blocked_warned && sandbox_blocked(&text) {
                turn.sandbox_blocked_warned = true;
                tracing::warn!("The Claude sandbox cannot start the agent's commands.");
                em.notify(
                    "warning",
                    json!({"threadId": rt.id, "turnId": turn.id, "message": source_text("error.agent.claudeSandboxBlocked", &[])}),
                );
            }
        }
        return;
    }
    if kind != "result" {
        return;
    }
    handle_result(inner, state, thread_id, message);
}

fn set_assistant_message(rt: &mut Runtime, uuid: &str, text: &str) {
    let Some(turn) = rt.active_turn.as_mut() else { return };
    match turn.assistant_messages.iter_mut().find(|(id, _)| id == uuid) {
        Some(slot) => slot.1 = text.to_string(),
        None => turn.assistant_messages.push((uuid.to_string(), text.to_string())),
    }
}

fn handle_result(inner: &Arc<Inner>, state: &mut State, thread_id: &str, message: &Value) {
    let em = &inner.emitter;
    let Some(rt) = state.threads.get_mut(thread_id) else { return };
    rt.next_turn_id = None;
    let subtype = s(message, "subtype");
    let fast_reason = s(message, "fast_mode_disabled_reason").filter(|_| rt.applied_fast_mode == Some(true)).map(str::to_string);
    match &fast_reason {
        Some(reason) if Some(reason) != rt.fast_mode_disabled_reason.as_ref() => {
            tracing::warn!(reason = %reason, "Claude ran a fast mode turn at the standard speed.");
            if let (Some(warning), Some(turn)) = (fast_mode_warning(reason), rt.active_turn.as_ref()) {
                em.notify("warning", json!({"threadId": rt.id, "turnId": turn.id, "message": warning}));
                rt.fast_mode_disabled_reason = Some(reason.clone());
            }
        }
        _ => rt.fast_mode_disabled_reason = fast_reason.clone(),
    }
    let cost = message.get("total_cost_usd").and_then(Value::as_f64);
    if subtype == Some("success")
        && let Some(cost) = cost
        && cost < rt.usage_cost
    {
        rt.usage_counter_id = new_uuid();
    }
    if subtype == Some("success") || cost.unwrap_or(0.0) > rt.usage_cost {
        rt.usage_cost = cost.unwrap_or(rt.usage_cost);
    }
    if let (Some(turn), Some(model_usage)) = (rt.active_turn.as_ref(), message.get("modelUsage").filter(|u| truthy(u))) {
        let mut params = json!({"threadId": rt.id, "turnId": turn.id, "counterId": rt.usage_counter_id, "modelUsage": model_usage});
        if rt.resumed_usage {
            params["turnModelUsage"] = turn_model_usage(&rt.request_usage);
        }
        em.notify("codebot/usage", params);
        rt.resumed_usage = false;
        rt.request_usage.clear();
    }
    let fallback = if subtype == Some("success") { s(message, "result").unwrap_or("").to_string() } else { String::new() };
    let errors: Vec<String> =
        message.get("errors").and_then(Value::as_array).map(|e| e.iter().map(|x| x.as_str().map_or_else(|| x.to_string(), str::to_string)).collect()).unwrap_or_default();
    static INTERRUPT: OnceLock<Regex> = OnceLock::new();
    let interrupt_rx = rx(&INTERRUPT, "interrupt|abort", true);
    let interrupted = matches!(s(message, "terminal_reason"), Some("aborted_streaming" | "aborted_tools"))
        || errors.iter().any(|error| is_match(interrupt_rx, error));
    let taken = taken_message_ids(message);
    if let Some(turn) = rt.active_turn.as_ref()
        && turn.prompt.is_some()
        && !interrupted
        && is_other_turn_result(message, &turn.message_ids)
    {
        tracing::info!(thread_id, "Claude ended a turn of its own before the message's turn.");
        return;
    }
    if let Some(turn) = rt.active_turn.as_mut() {
        for uuid in &taken {
            turn.untaken_steer_ids.remove(uuid);
        }
    }
    if let Some(turn) = rt.active_turn.as_ref()
        && interrupted
        && !turn.stop_requested
        && !turn.untaken_steer_ids.is_empty()
    {
        let turn_id = turn.id.clone();
        end_tool_calls(em, rt);
        super::codebot_tools::cancel_tool_calls(inner, thread_id, &turn_id);
        tracing::info!(thread_id, "Claude stopped its running tools to take a steered message.");
        return;
    }
    let stop_requested = rt.active_turn.as_ref().is_some_and(|turn| turn.stop_requested);
    let unprompted = rt.active_turn.as_ref().is_some_and(|turn| turn.unprompted);
    if stop_requested || (!unprompted && taken.is_empty()) {
        rt.unread_steers.clear();
    }
    let api_error = subtype == Some("success") && message.get("is_error") == Some(&json!(true));
    if rt.active_turn.is_some() {
        end_tool_calls(em, rt);
        let status_code = message.get("api_error_status");
        let limit_error = api_error && (status_code.is_none_or(Value::is_null) || status_code == Some(&json!(429)));
        let held = if unprompted { rt.subagent_limit.take() } else { None };
        let now_seconds = now_ms() as f64 / 1_000.0;
        let Some(turn) = rt.active_turn.as_mut() else { return };
        let subagent_limit = held.filter(|held| {
            held.resets_at.as_ref().and_then(Value::as_f64).unwrap_or(f64::INFINITY) > now_seconds
                && turn.usage_limit.as_ref().and_then(|l| l.text.as_ref()).is_none()
                && turn.seen_text.is_empty()
                && fallback.is_empty()
                && !turn.ran_tools
                && !turn.balance_spent
                && !turn.billing_failed
                && !turn.authentication_failed
                && subtype == Some("success")
                && (!api_error || limit_error)
        });
        let limit = match subagent_limit {
            Some(held) => Some(UsageLimit {
                resets_at: held.resets_at.clone().or_else(|| turn.usage_limit.as_ref().and_then(|l| l.resets_at.clone())),
                text: held.text,
            }),
            None => turn.usage_limit.clone(),
        };
        if let Some(limit) = limit
            && !interrupted
            && (limit.text.is_some() || limit_error)
            && !is_spent_balance(&limit.text.clone().unwrap_or_else(|| format!("{}\n{fallback}", errors.join("\n"))))
        {
            em.notify(USAGE_LIMIT_METHOD, json!({"threadId": rt.id, "turnId": turn.id, "resetsAt": limit.resets_at}));
            let all = turn.assistant_text();
            reconcile_text(em, rt, &all);
            let text = limit.text.clone().unwrap_or_else(|| {
                let joined = errors.join("\n");
                if !joined.is_empty() {
                    joined
                } else if !fallback.is_empty() {
                    fallback.clone()
                } else {
                    source_text("error.provider.usageLimitReached", &[])
                }
            });
            complete_turn(inner, state, thread_id, "failed", Some(text), false);
            return;
        }
        let all = turn.assistant_text();
        reconcile_text(em, rt, &all);
        let structured = if rt.config.output_schema.is_some() && subtype == Some("success") {
            message.get("structured_output").map(Value::to_string)
        } else {
            None
        };
        let seen = rt.active_turn.as_ref().is_some_and(|turn| !turn.seen_text.is_empty());
        match structured {
            Some(structured) if !api_error => buffer_text(rt, &structured),
            _ if !seen && !fallback.is_empty() && fallback != history::NO_RESPONSE_TEXT && !api_error => buffer_text(rt, &fallback),
            _ => {}
        }
    }
    let compaction_error = rt.active_turn.as_ref().and_then(|turn| turn.compaction_error.clone());
    let status = if interrupted {
        "interrupted"
    } else if subtype == Some("success") && !api_error && compaction_error.is_none() {
        "completed"
    } else {
        "failed"
    };
    let error = if !errors.is_empty() {
        Some(errors.join("\n"))
    } else if api_error {
        Some(fallback.clone())
    } else {
        compaction_error
    };
    complete_turn(inner, state, thread_id, status, error, false);
    let Some(rt) = state.threads.get_mut(thread_id) else { return };
    rt.context_request += 1;
    let request = rt.context_request;
    let serial = rt.serial;
    let query = rt.query.clone();
    let id = thread_id.to_string();
    let shared = inner.clone();
    tokio::spawn(async move {
        let body = json!({"subtype": "get_context_usage", "detail": "summary"});
        let Ok(Ok(usage)) = tokio::time::timeout(CONTEXT_USAGE_TIMEOUT, query.control(body, CONTEXT_USAGE_TIMEOUT)).await else {
            return;
        };
        let state = shared.lock();
        let Some(rt) = state.threads.get(&id).filter(|rt| rt.serial == serial) else { return };
        if rt.context_request != request || rt.active_turn.is_some() || !usage.is_object() {
            return;
        }
        let categories = crate::slash::claude_context_categories(&usage);
        emit_context_usage(&shared.emitter, rt, usage.get("totalTokens"), usage.get("rawMaxTokens"), categories);
    });
}

/// The tools that Claude has built in, and that the host knows. Every other name is closed in a turn with a limited asker:
/// the tools of other MCP servers (`mcp__<server>__<tool>`), the tools that list and read MCP resources, and any tool that a
/// later CLI adds.
const KNOWN_TOOLS: [&str; 31] = [
    "Bash", "BashOutput", "KillShell", "KillBash", "Read", "Write", "Edit", "MultiEdit", "NotebookEdit", "NotebookRead", "Glob", "Grep",
    "LS", "WebFetch", "WebSearch", "Task", "Agent", "TaskOutput", "TaskStop", "TaskCreate", "TaskGet", "TaskList", "TaskUpdate",
    "TodoWrite", "ExitPlanMode", "EnterPlanMode", "AskUserQuestion", "Skill", "SlashCommand", "ToolSearch", "Workflow",
];

/// A tool of the app's own servers: `mcp__codebot__<tool>` or `mcp__codebot_browser__<tool>`, with no further `__` in the
/// tool name (a server of the owner that is named "codebot: files" gives `mcp__codebot__files__<tool>`).
fn is_own_tool(tool: &str) -> bool {
    ["mcp__codebot__", "mcp__codebot_browser__"]
        .iter()
        .any(|prefix| tool.strip_prefix(prefix).is_some_and(|rest| !rest.is_empty() && !rest.contains("__")))
}

/// A tool that the host does not know as its own or as a built-in one of Claude.
fn is_external_tool(tool: &str) -> bool {
    if is_own_tool(tool) {
        return false;
    }
    let name = tool.split('(').next().unwrap_or(tool);
    !KNOWN_TOOLS.contains(&name)
}

const HOOK_CHECK_WITHIN: Duration = Duration::from_secs(30);

/// The host's check of a tool of another server, away from the task that reads the requests of the chat: it reads the
/// app's state, and the hooks of the chat and of its subagents wait behind that task. No answer in time refuses.
async fn external_refusal(inner: Arc<Inner>, thread_id: String, turn_id: String) -> Option<String> {
    let check = tokio::task::spawn_blocking(move || inner.host.external_tool_refusal(&thread_id, &turn_id));
    match tokio::time::timeout(HOOK_CHECK_WITHIN, check).await {
        Ok(Ok(refusal)) => refusal,
        _ => {
            tracing::error!("The check before a tool call gave no answer in time.");
            Some(source_text("error.lock.hookTimedOut", &[]))
        }
    }
}

fn answer_external_hook(inner: Arc<Inner>, thread_id: String, turn_id: String, query: Arc<super::query::Query>, request_id: String) {
    tokio::spawn(async move {
        let asked = std::time::Instant::now();
        let answer = match external_refusal(inner, thread_id, turn_id).await {
            Some(text) => json!({
                "hookSpecificOutput": { "hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": text }
            }),
            None => json!({}),
        };
        record_hook_time(asked);
        query.respond(&request_id, Ok(answer));
    });
}

/// `can_use_tool` of a tool of another server: `allow` only after the host's check.
fn answer_external_permission(
    inner: Arc<Inner>,
    thread_id: String,
    turn_id: String,
    query: Arc<super::query::Query>,
    request_id: String,
    allow: Value,
    tool_use_id: Value,
) {
    tokio::spawn(async move {
        let answer = match external_refusal(inner, thread_id, turn_id).await {
            Some(text) => json!({"behavior": "deny", "message": text, "toolUseID": tool_use_id}),
            None => allow,
        };
        query.respond(&request_id, Ok(answer));
    });
}

fn answer_memory_hook(inner: Arc<Inner>, thread_id: String, turn_id: Option<String>, query: Arc<super::query::Query>, request_id: String) {
    tokio::spawn(async move {
        // The turn is not silent while its command waits for memory.
        let wait = HostWait::new(&inner, &thread_id, turn_id.as_deref(), false);
        let refusal = super::memory_hold::hold(&inner).await;
        drop(wait);
        let answer = match refusal {
            Some(text) => json!({
                "hookSpecificOutput": { "hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": text }
            }),
            None => json!({}),
        };
        query.respond(&request_id, Ok(answer));
    });
}

fn record_hook_time(asked: std::time::Instant) {
    super::LONGEST_HOOK_MS.fetch_max(asked.elapsed().as_millis() as u64, std::sync::atomic::Ordering::Relaxed);
}

fn handle_control(inner: &Arc<Inner>, thread_id: &str, serial: u64, call: ControlCall) {
    let state = inner.lock();
    let Some(rt) = state.threads.get(thread_id).filter(|rt| rt.serial == serial) else { return };
    let query = rt.query.clone();
    let config = rt.config.clone();
    let gate = rt.lock_gate.clone();
    let command_time = rt.command_time;
    let turn_id = rt.active_turn.as_ref().map(|turn| turn.id.clone());
    drop(state);
    let request = &call.request;
    let answer = match call.subtype.as_str() {
        "can_use_tool" if !config.profile_generation && s(request, "tool_name") == Some("ExitPlanMode") => {
            let inner = inner.clone();
            let thread_id = thread_id.to_string();
            let request_id = call.request_id.clone();
            let request = request.clone();
            tokio::spawn(async move {
                let wait = HostWait::new(&inner, &thread_id, turn_id.as_deref(), true);
                let answer = plan_approval(&inner, &thread_id, &request_id, &request, &query).await;
                drop(wait);
                query.respond(&request_id, Ok(answer));
            });
            return;
        }
        "can_use_tool" if !config.profile_generation && s(request, "tool_name") == Some("AskUserQuestion") => {
            let inner = inner.clone();
            let thread_id = thread_id.to_string();
            let request_id = call.request_id.clone();
            let input = request.get("input").cloned().unwrap_or(Value::Null);
            let tool_use_id = request.get("tool_use_id").cloned().unwrap_or(Value::Null);
            let item_id = tool_use_id.as_str().map(str::to_string).unwrap_or_else(super::new_uuid);
            tokio::spawn(async move {
                let wait = HostWait::new(&inner, &thread_id, turn_id.as_deref(), true);
                let questions = user_questions(&input);
                let answer = super::codebot_tools::ask_user(&inner, &thread_id, &request_id, item_id, questions).await;
                drop(wait);
                query.respond(&request_id, Ok(user_questions_answer(&input, answer.as_ref(), &tool_use_id)));
            });
            return;
        }
        "can_use_tool" => {
            let tool_use_id = request.get("tool_use_id").cloned().unwrap_or(Value::Null);
            let tool = s(request, "tool_name").unwrap_or("").to_string();
            let input = request.get("input").cloned().unwrap_or(Value::Null);
            let allow = json!({"behavior": "allow", "updatedInput": input, "toolUseID": tool_use_id});
            let refuse = |message: String| json!({"behavior": "deny", "message": message, "toolUseID": tool_use_id});
            let item_id = tool_use_id.as_str().map(str::to_string).unwrap_or_else(super::new_uuid);
            let turn = turn_id.clone().unwrap_or_else(super::new_uuid);
            let mut approval: Option<(&str, Value, &str)> = None;
            if config.profile_generation {
                query.respond(&call.request_id, Ok(refuse("Profile generation has no tools.".into())));
                return;
            }
            if is_external_tool(&tool) {
                answer_external_permission(inner.clone(), thread_id.to_string(), turn, query.clone(), call.request_id, allow, tool_use_id);
                return;
            }
            if gate.as_ref().is_some_and(|gate| gate.shell == super::lock_gate::Shell::Ask) && super::lock_gate::is_shell_tool(&tool) {
                let command = input.get("command").and_then(Value::as_str).map_or(Value::Null, |command| json!(command));
                approval = Some((
                    "item/commandExecution/requestApproval",
                    json!({"threadId": thread_id, "turnId": turn, "itemId": item_id, "command": command, "reason": source_text("error.lock.commandAsk", &[])}),
                    "The user did not allow this command.",
                ));
            } else if config.workspace_only {
                if let Some(path) = super::options::write_in_excluded(&tool, &input, &config.cwd, &config.excluded_folders) {
                    query.respond(&call.request_id, Ok(refuse(super::lock_gate::excluded_write_message(&path))));
                    return;
                }
                if let Some(path) = super::options::write_outside_roots(&tool, &input, &config.cwd, &config.additional_directories) {
                    approval = Some((
                        "item/fileChange/requestApproval",
                        json!({"threadId": thread_id, "turnId": turn, "itemId": item_id, "reason": source_text("status.agent.claudeWriteOutside", &[("path", path)])}),
                        "The user did not allow this write outside the workspace.",
                    ));
                }
            }
            let Some((method, params, refused)) = approval else {
                query.respond(&call.request_id, Ok(allow));
                return;
            };
            let refused = refuse(refused.to_string());
            let inner = inner.clone();
            let thread_id = thread_id.to_string();
            let request_id = call.request_id.clone();
            let method = method.to_string();
            tokio::spawn(async move {
                let wait = HostWait::new(&inner, &thread_id, turn_id.as_deref(), true);
                let answer = super::codebot_tools::ask_app(&inner, &request_id, &method, params).await;
                drop(wait);
                let accepted = answer.as_ref().is_ok_and(|result| result.get("decision").and_then(Value::as_str) == Some("accept"));
                query.respond(&request_id, Ok(if accepted { allow } else { refused }));
            });
            return;
        }
        "hook_callback" => {
            let input = request.get("input").cloned().unwrap_or(Value::Null);
            match (s(request, "callback_id").unwrap_or(""), &gate) {
                (super::command_time::HOOK, _) => Ok(command_time.hook(&input)),
                (super::lock_gate::LOCK_HOOK, Some(gate)) => {
                    let asked = std::time::Instant::now();
                    let answer = gate.hook(&input);
                    record_hook_time(asked);
                    Ok(answer)
                }
                (super::lock_gate::EXTERNAL_HOOK, _) => {
                    let tool = s(&input, "tool_name").unwrap_or("");
                    if is_external_tool(tool) {
                        answer_external_hook(inner.clone(), thread_id.to_string(), turn_id.unwrap_or_default(), query.clone(), call.request_id);
                        return;
                    }
                    // This hook runs for every tool, also of subagents.
                    if super::memory_hold::starts_work(tool) {
                        answer_memory_hook(inner.clone(), thread_id.to_string(), turn_id, query.clone(), call.request_id);
                        return;
                    }
                    Ok(json!({}))
                }
                (super::lock_gate::WORKSPACE_HOOK, _) => Ok(super::lock_gate::workspace_hook(&config, &input)),
                (other, _) => Err(format!("No hook callback found for ID: {}", if other.is_empty() { "undefined" } else { other })),
            }
        }
        "elicitation" if !config.profile_generation => {
            let inner = inner.clone();
            let thread_id = thread_id.to_string();
            let request_id = call.request_id.clone();
            let request = request.clone();
            tokio::spawn(async move {
                let wait = HostWait::new(&inner, &thread_id, turn_id.as_deref(), true);
                let answer = super::mcp_servers::elicit(&inner, &thread_id, turn_id.as_deref(), &request_id, &request).await;
                drop(wait);
                query.respond(&request_id, Ok(answer));
            });
            return;
        }
        "elicitation" => Ok(json!({"action": "decline"})),
        "mcp_message" => {
            let config = inner.lock().threads.get(thread_id).map(|rt| rt.config.clone());
            let Some(config) = config else { return };
            let server = s(request, "server_name").unwrap_or("").to_string();
            let message = request.get("message").cloned().unwrap_or(Value::Null);
            let inner = inner.clone();
            let thread_id = thread_id.to_string();
            let request_id = call.request_id.clone();
            tokio::spawn(async move {
                let answer = super::codebot_tools::handle(&inner, &thread_id, &config, &request_id, &server, &message).await;
                query.respond(&request_id, answer.map(|reply| json!({"mcp_response": reply})));
            });
            return;
        }
        other => Err(format!("Unsupported control request subtype: {other}")),
    };
    query.respond(&call.request_id, answer);
}

/// `#requestUserInputEffect`: the `AskUserQuestion` input as the questions of a question card.
fn user_questions(input: &Value) -> Value {
    let list = input.get("questions").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    let questions = list.iter().filter(|question| question.is_object()).enumerate().map(|(index, question)| {
        let mut card = json!({
            "id": format!("question-{index}"),
            "header": question.get("header").and_then(Value::as_str).unwrap_or("Question"),
            "question": question.get("question").and_then(Value::as_str).unwrap_or("Claude needs more information."),
        });
        if let Some(options) = question.get("options").filter(|options| options.is_array()) {
            card["options"] = options.clone();
        }
        if question.get("multiSelect") == Some(&Value::Bool(true)) {
            card["multiSelect"] = json!(true);
        }
        card
    });
    Value::Array(questions.collect())
}

/// The permission answer to `AskUserQuestion`: the tool input with the user's answers by question text.
fn user_questions_answer(input: &Value, result: Option<&Value>, tool_use_id: &Value) -> Value {
    let Some(result) = result.filter(|result| result.is_object()) else {
        return json!({
            "behavior": "deny",
            "message": "The user did not answer the questions. Wait for the user's next message.",
            "toolUseID": tool_use_id,
        });
    };
    let note = result.get("note").and_then(Value::as_str).unwrap_or("");
    let mut answers = Map::new();
    for card in user_questions(input).as_array().into_iter().flatten() {
        let id = card["id"].as_str().unwrap_or("");
        let values = result.get("answers").and_then(|answers| answers.get(id)).and_then(|entry| entry.get("answers")).and_then(Value::as_array);
        let joined = values.map(|values| values.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")).unwrap_or_default();
        let text = card["question"].as_str().unwrap_or("").to_string();
        answers.insert(text, json!(if joined.is_empty() { note } else { joined.as_str() }));
    }
    let questions = input.get("questions").cloned().unwrap_or_else(|| json!([]));
    json!({"behavior": "allow", "updatedInput": {"questions": questions, "answers": answers}, "toolUseID": tool_use_id})
}

async fn plan_approval(inner: &Arc<Inner>, thread_id: &str, control_id: &str, request: &Value, query: &Arc<super::query::Query>) -> Value {
    use codebot_runtime::attention_prompts::{plan_approval_question, plan_approve, plan_stop};
    let tool_use_id = request.get("tool_use_id").cloned().unwrap_or(Value::Null);
    let input = request.get("input").cloned().unwrap_or(Value::Null);
    let mut question = plan_approval_question(input.get("plan").unwrap_or(&Value::Null));
    if let Some(object) = question.as_object_mut() {
        object.insert("id".into(), json!("plan"));
        object.insert("isSecret".into(), json!(false));
    }
    let answer = super::codebot_tools::ask_user(inner, thread_id, control_id, super::new_uuid(), json!([question])).await;
    let chosen = answer
        .as_ref()
        .and_then(|answer| answer.get("answers"))
        .and_then(|answers| answers.get("plan"))
        .and_then(|plan| plan.get("answers"))
        .and_then(Value::as_array)
        .and_then(|list| list.iter().filter_map(Value::as_str).map(str::trim).find(|text| !text.is_empty()))
        .map(str::to_string);
    let note = answer.as_ref().and_then(|answer| s(answer, "note")).filter(|note| !note.is_empty());
    let unanswered = match note {
        Some(note) => format!("The plan is not approved yet. {note}"),
        None => "The user did not answer the plan approval. Do not edit files yet. Show the plan to the user and wait for their reply.".into(),
    };
    let set_mode = |mode: &str| {
        if let Some(rt) = inner.lock().threads.get_mut(thread_id) {
            rt.permission_mode = mode.to_string();
        }
    };
    match chosen {
        Some(choice) if choice == plan_approve() => {
            set_mode("default");
            json!({"behavior": "allow", "updatedInput": input, "toolUseID": tool_use_id})
        }
        Some(choice) if choice == plan_stop() => {
            let _ = query.control(json!({"subtype": "set_permission_mode", "mode": "default"}), Duration::from_secs(30)).await;
            set_mode("default");
            json!({"behavior": "deny", "message": "The user stopped planning. Do not build the plan. Wait for the user's next message.", "interrupt": true, "toolUseID": tool_use_id})
        }
        Some(feedback) => json!({
            "behavior": "deny",
            "message": format!("The user did not approve the plan and asks for changes: {feedback}\nStay in plan mode, change the plan, and call ExitPlanMode again."),
            "toolUseID": tool_use_id,
        }),
        None => json!({
            "behavior": "deny",
            "message": unanswered,
            "toolUseID": tool_use_id,
        }),
    }
}

fn cancel_control(inner: &Inner, id: &str) {
    super::codebot_tools::cancel(inner, id);
}

pub(crate) fn resolve_server_request(inner: &Inner, id: &str, result: Result<Value, (i64, String)>) {
    super::codebot_tools::resolve(inner, id, result);
}

fn fill_subagent_efforts(inner: &Inner, subagent_cards: &mut HashMap<String, SubagentCards>, thread_id: &str, cwd: &str) {
    let Some(cards) = subagent_cards.get_mut(thread_id) else { return };
    let session = OnceCell::new();
    let filled = cards.fill_efforts(|task_id| {
        let session = session.get_or_init(|| {
            crate::history_scan::find_transcript(thread_id, Some(cwd), Some(&inner.config_directory()), None)
        });
        subagent_transcript::first_reply(&subagent_transcript::path_of(session.as_deref()?, task_id)?)
    });
    emit_subagents(&inner.emitter, thread_id, filled);
}

fn send_subagent_steps_later(inner: Arc<Inner>, thread_id: String, wait: Duration) {
    tokio::spawn(async move {
        tokio::time::sleep(wait).await;
        let mut state = inner.lock();
        let Some(cards) = state.subagent_cards.get_mut(&thread_id) else { return };
        emit_subagents(&inner.emitter, &thread_id, cards.unsent_steps(Instant::now()));
    });
}

fn fill_subagent_efforts_soon(inner: Arc<Inner>, thread_id: String) {
    tokio::spawn(async move {
        tokio::time::sleep(TRANSCRIPT_FLUSH).await;
        let mut state = inner.lock();
        let State { threads, subagent_cards, .. } = &mut *state;
        let Some(rt) = threads.get(&thread_id) else { return };
        fill_subagent_efforts(&inner, subagent_cards, &thread_id, &rt.config.cwd);
    });
}

pub(crate) fn close_if_stop_ignored(inner: Arc<Inner>, thread_id: String, serial: u64, turn_id: String) {
    tokio::spawn(async move {
        tokio::time::sleep(STOP_CONFIRM).await;
        let mut state = inner.lock();
        let Some(rt) = state.threads.get(&thread_id).filter(|rt| rt.serial == serial) else { return };
        if rt.active_turn.as_ref().is_none_or(|turn| turn.id != turn_id) {
            return;
        }
        tracing::warn!(thread_id, "Closed a Claude query that did not end its turn after a stop.");
        close_runtime(&inner, &mut state, &thread_id, End::Closed, true, "stop not confirmed");
    });
}

#[cfg(test)]
mod ask_user_question_tests {
    use super::{user_questions, user_questions_answer};
    use serde_json::json;

    fn input() -> serde_json::Value {
        json!({"questions": [
            {"question": "Which color?", "header": "Color", "options": [{"label": "Red", "description": "r"}, {"label": "Blue", "description": "b"}], "multiSelect": false},
            {"question": "Which sizes?", "header": "Size", "options": [{"label": "S", "description": "s"}, {"label": "M", "description": "m"}], "multiSelect": true}
        ]})
    }

    #[test]
    fn asks_each_question_on_a_card() {
        let cards = user_questions(&input());
        assert_eq!(cards[0]["id"], "question-0");
        assert_eq!(cards[0]["question"], "Which color?");
        assert_eq!(cards[0]["options"][1]["label"], "Blue");
        assert!(cards[0].get("multiSelect").is_none());
        assert_eq!(cards[1]["id"], "question-1");
        assert_eq!(cards[1]["multiSelect"], true);
    }

    #[test]
    fn gives_claude_the_answers_by_question_text() {
        let result = json!({"answers": {"question-0": {"answers": ["Blue"]}, "question-1": {"answers": ["S", "M"]}}});
        let answer = user_questions_answer(&input(), Some(&result), &json!("toolu_1"));
        assert_eq!(answer["behavior"], "allow");
        assert_eq!(answer["toolUseID"], "toolu_1");
        assert_eq!(answer["updatedInput"]["answers"]["Which color?"], "Blue");
        assert_eq!(answer["updatedInput"]["answers"]["Which sizes?"], "S, M");
        assert_eq!(answer["updatedInput"]["questions"], input()["questions"]);
    }

    #[test]
    fn uses_the_note_for_a_question_without_a_choice() {
        let result = json!({"answers": {}, "note": "Something else"});
        let answer = user_questions_answer(&input(), Some(&result), &json!("toolu_1"));
        assert_eq!(answer["updatedInput"]["answers"]["Which color?"], "Something else");
    }

    #[test]
    fn refuses_when_the_card_closed_without_an_answer() {
        let answer = user_questions_answer(&input(), None, &json!("toolu_1"));
        assert_eq!(answer["behavior"], "deny");
    }
}

#[cfg(test)]
mod external_tool_tests {
    use super::is_external_tool;

    #[test]
    fn only_the_tools_of_other_servers_go_to_the_per_call_gate() {
        for tool in ["mcp__crm__find", "mcp__claude-in-chrome__navigate", "mcp__computer-use__click"] {
            assert!(is_external_tool(tool), "{tool}");
        }
        for tool in ["mcp__codebot__send_message", "mcp__codebot_browser__open", "Bash", "Write", "WebFetch", "Agent(claude)"] {
            assert!(!is_external_tool(tool), "{tool}");
        }
    }
    /// The CLI's own tools that list and read the resources of every connected MCP server have no `mcp__` name.
    #[test]
    fn the_tools_that_read_the_resources_of_other_servers_are_external() {
        for tool in ["ListMcpResourcesTool", "ReadMcpResourceTool"] {
            let closed = is_external_tool(tool)
                || super::super::options::CLAUDE_HOST_TOOLS.contains(&tool)
                || super::super::options::CLAUDE_DUPLICATE_TOOLS.contains(&tool);
            assert!(closed, "{tool} passes the gate and is not disallowed");
        }
    }

    /// The name of the owner's server "codebot: files" for the CLI is `codebot__files`.
    #[test]
    fn a_server_whose_name_starts_like_the_apps_own_server_is_external() {
        assert!(is_external_tool("mcp__codebot__files__read_file"));
    }
}

#[cfg(test)]
mod isolation_tests {
    use super::provider_unusable;

    #[test]
    fn only_a_missing_claude_takes_the_provider_down() {
        assert!(provider_unusable("Failed to spawn Claude Code process: x"));
        assert!(!provider_unusable("control request timed out"));
        assert!(!provider_unusable("Claude Code process exited with code 1. stderr: No conversation found with session ID: a"));
    }
}
