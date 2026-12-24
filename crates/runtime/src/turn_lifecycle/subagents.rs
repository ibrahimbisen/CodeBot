//! The pure parts of plans, subagent cards, background processes and generated media that the turn loop uses:
//! `plan-updates.ts` (`planFromNotification`), `ipc-conversation-plan.ts` (`clampConversationPlan`,
//! `conversationPlanText`), `ipc-conversation-subagents.ts` (`isConversationSubagents`, `clampConversationSubagents`,
//! `conversationSubagentsText`), the Codex folds of `subagent-updates.ts`, `backgroundProcessFromNotification` and
//! `AgentBackgroundProcesses` of `background-processes.ts`, and `markIncompleteMediaGeneration` of
//! `image-generation.ts`. Values stay JSON, shaped as the TS objects.
use super::texts::source_text;
use super::util::{ga, gs};
use crate::js_text::{js_regex, js_trim, utf16_head, utf16_len};
use fancy_regex::Regex;
use serde_json::{Map, Value, json};
use std::sync::OnceLock;

pub const PLAN_UPDATED_METHOD: &str = "turn/plan/updated";
pub const SUBAGENTS_UPDATED_METHOD: &str = "turn/subagents/updated";
pub const BACKGROUND_PROCESS_UPDATED_METHOD: &str = "codebot/background-process";
pub const CONVERSATION_PLAN_ITEM_TYPE: &str = "plan";
pub const CONVERSATION_SUBAGENTS_ITEM_TYPE: &str = "subagents";

const IDENTIFIER_LIMIT: usize = 128;
const PLAN_STEP_LIMIT: usize = 100;
const PLAN_TEXT_LIMIT: usize = 2_000;
const SUBAGENT_LIMIT: usize = 24;
const SUBAGENT_STEP_LIMIT: usize = 40;
const SUBAGENT_TITLE_LIMIT: usize = 300;
const AGENT_TYPE_LIMIT: usize = 80;
const MODEL_LIMIT: usize = 80;
const EFFORT_LIMIT: usize = 20;
const PROMPT_LIMIT: usize = 2_000;
const STEP_TEXT_LIMIT: usize = 500;
const ERROR_LIMIT: usize = 500;
const TIME_LIMIT: usize = 160;
const STEP_KINDS: [&str; 8] = ["thinking", "text", "search", "read", "edit", "command", "web", "tool"];
const SUBAGENT_STATUSES: [&str; 4] = ["running", "completed", "failed", "stopped"];

fn one_line(text: &str) -> String {
    static SPACE: OnceLock<Regex> = OnceLock::new();
    SPACE.get_or_init(|| js_regex(r"\s+", true, false)).replace_all(text, " ").to_string()
}

fn bounded(value: Option<&Value>, limit: usize) -> bool {
    value.and_then(Value::as_str).is_some_and(|s| utf16_len(s) <= limit)
}

fn nullable_bounded(value: Option<&Value>, limit: usize) -> bool {
    matches!(value, Some(Value::Null)) || bounded(value, limit)
}

/// `isIdentifier`.
pub fn is_identifier(value: Option<&Value>) -> bool {
    value.and_then(Value::as_str).is_some_and(|s| !s.is_empty() && utf16_len(s) <= IDENTIFIER_LIMIT)
}

fn one_of(value: Option<&Value>, options: &[&str]) -> bool {
    value.and_then(Value::as_str).is_some_and(|s| options.contains(&s))
}

// ---------------------------------------------------------------------- plans

fn clamp_plan_text(value: &str) -> String {
    utf16_head(js_trim(&one_line(value)), PLAN_TEXT_LIMIT)
}

fn plan_step_status(value: Option<&Value>) -> &'static str {
    match value.and_then(Value::as_str) {
        Some("completed") => "completed",
        Some("inProgress" | "in_progress") => "inProgress",
        _ => "pending",
    }
}

/// `clampConversationPlan(plan)`: `steps` are `(id, text, activeText, status)`.
pub fn clamp_conversation_plan(explanation: Option<&str>, steps: &[(String, String, Option<String>, String)]) -> Option<Value> {
    let mut out: Vec<Value> = Vec::new();
    let mut ids: Vec<String> = Vec::new();
    for (id, text, active, status) in steps {
        if out.len() >= PLAN_STEP_LIMIT {
            break;
        }
        let text = clamp_plan_text(text);
        if text.is_empty() {
            continue;
        }
        let mut id = utf16_head(&clamp_plan_text(id), IDENTIFIER_LIMIT);
        if id.is_empty() {
            id = out.len().to_string();
        }
        if !is_identifier(Some(&json!(id))) || ids.contains(&id) {
            id = format!("step-{}", out.len());
        }
        ids.push(id.clone());
        let active = active.as_deref().map(clamp_plan_text).unwrap_or_default();
        let status = if ["pending", "inProgress", "completed"].contains(&status.as_str()) { status.as_str() } else { "pending" };
        let mut step = Map::new();
        step.insert("id".into(), json!(id));
        step.insert("text".into(), json!(text));
        if !active.is_empty() {
            step.insert("activeText".into(), json!(active));
        }
        step.insert("status".into(), json!(status));
        out.push(Value::Object(step));
    }
    if out.is_empty() {
        return None;
    }
    let explanation = explanation.map(clamp_plan_text).unwrap_or_default();
    Some(json!({ "explanation": if explanation.is_empty() { Value::Null } else { json!(explanation) }, "steps": out }))
}

/// `planFromNotification(params)`.
pub fn plan_from_notification(params: &Value) -> Option<Value> {
    let entries = params.as_object()?.get("plan")?.as_array()?;
    let steps: Vec<(String, String, Option<String>, String)> = entries
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| {
            let step = entry.as_object()?.get("step")?.as_str()?;
            let active = gs(entry, "activeText").filter(|a| !a.is_empty()).map(str::to_string);
            Some((index.to_string(), step.to_string(), active, plan_step_status(entry.get("status")).to_string()))
        })
        .collect();
    clamp_conversation_plan(gs(params, "explanation"), &steps)
}

/// `conversationPlanText(plan)`.
pub fn conversation_plan_text(plan: &Value) -> String {
    let lines: Vec<String> = ga(plan, "steps").iter().map(|s| format!("- [{}] {}", if gs(s, "status") == Some("completed") { "x" } else { " " }, gs(s, "text").unwrap_or(""))).collect();
    match gs(plan, "explanation").filter(|e| !e.is_empty()) {
        Some(explanation) => format!("{explanation}\n\n{}", lines.join("\n")),
        None => lines.join("\n"),
    }
}

// ---------------------------------------------------------------------- subagent cards

fn is_subagent_step(value: &Value) -> bool {
    value.is_object() && is_identifier(value.get("id")) && one_of(value.get("kind"), &STEP_KINDS) && bounded(value.get("text"), STEP_TEXT_LIMIT)
}

fn is_subagent(value: &Value) -> bool {
    value.is_object()
        && is_identifier(value.get("id"))
        && bounded(value.get("title"), SUBAGENT_TITLE_LIMIT)
        && nullable_bounded(value.get("agentType"), AGENT_TYPE_LIMIT)
        && nullable_bounded(value.get("prompt"), PROMPT_LIMIT)
        && one_of(value.get("status"), &SUBAGENT_STATUSES)
        && bounded(value.get("startedAt"), TIME_LIMIT)
        && nullable_bounded(value.get("endedAt"), TIME_LIMIT)
        && value.get("steps").and_then(Value::as_array).is_some_and(|s| s.len() <= SUBAGENT_STEP_LIMIT && s.iter().all(is_subagent_step))
        && nullable_bounded(value.get("error"), ERROR_LIMIT)
        && value.get("background").is_none_or(|b| b == &json!(true))
        && value.get("taskId").is_none_or(|t| is_identifier(Some(t)))
        && value.get("parentId").is_none_or(|t| is_identifier(Some(t)))
        && value.get("model").is_none_or(|m| bounded(Some(m), MODEL_LIMIT))
        && value.get("effort").is_none_or(|e| bounded(Some(e), EFFORT_LIMIT))
}

/// `isConversationSubagents(value)`.
pub fn is_conversation_subagents(value: Option<&Value>) -> bool {
    value.and_then(Value::as_array).is_some_and(|list| list.len() <= SUBAGENT_LIMIT && list.iter().all(is_subagent))
}

fn clamp_text(value: &str, limit: usize, one: bool) -> String {
    let text = if one { one_line(value) } else { value.to_string() };
    utf16_head(js_trim(&text), limit)
}

fn nullable_text(value: Option<&Value>, limit: usize, one: bool) -> Value {
    match value.and_then(Value::as_str) {
        None => Value::Null,
        Some(text) => {
            let clamped = clamp_text(text, limit, one);
            if clamped.is_empty() { Value::Null } else { json!(clamped) }
        }
    }
}

/// `clampConversationSubagents(subagents)`.
pub fn clamp_conversation_subagents(subagents: &[Value]) -> Option<Vec<Value>> {
    let mut result: Vec<Value> = Vec::new();
    let mut ids: Vec<String> = Vec::new();
    for subagent in subagents {
        if result.len() >= SUBAGENT_LIMIT {
            break;
        }
        if !is_identifier(subagent.get("id")) {
            continue;
        }
        let id = gs(subagent, "id").unwrap_or("").to_string();
        if ids.contains(&id) {
            continue;
        }
        ids.push(id.clone());
        let steps: Vec<Value> = ga(subagent, "steps")
            .iter()
            .filter_map(|step| {
                let text = clamp_text(gs(step, "text").unwrap_or(""), STEP_TEXT_LIMIT, true);
                (!text.is_empty() && is_identifier(step.get("id"))).then(|| json!({ "id": step["id"], "kind": step.get("kind").cloned().unwrap_or(Value::Null), "text": text }))
            })
            .collect();
        let kept = &steps[steps.len().saturating_sub(SUBAGENT_STEP_LIMIT)..];
        let mut out = Map::new();
        out.insert("id".into(), json!(id));
        out.insert("title".into(), json!(clamp_text(gs(subagent, "title").unwrap_or(""), SUBAGENT_TITLE_LIMIT, true)));
        out.insert("agentType".into(), nullable_text(subagent.get("agentType"), AGENT_TYPE_LIMIT, true));
        out.insert("prompt".into(), nullable_text(subagent.get("prompt"), PROMPT_LIMIT, false));
        out.insert("status".into(), subagent.get("status").cloned().unwrap_or(Value::Null));
        out.insert("startedAt".into(), json!(utf16_head(gs(subagent, "startedAt").unwrap_or(""), TIME_LIMIT)));
        out.insert("endedAt".into(), gs(subagent, "endedAt").map_or(Value::Null, |e| json!(utf16_head(e, TIME_LIMIT))));
        out.insert("steps".into(), Value::Array(kept.to_vec()));
        out.insert("error".into(), nullable_text(subagent.get("error"), ERROR_LIMIT, true));
        if subagent.get("background").is_some_and(|b| b == &json!(true)) {
            out.insert("background".into(), json!(true));
        }
        if is_identifier(subagent.get("taskId")) {
            out.insert("taskId".into(), subagent["taskId"].clone());
        }
        if is_identifier(subagent.get("parentId")) && subagent.get("parentId") != subagent.get("id") {
            out.insert("parentId".into(), subagent["parentId"].clone());
        }
        if let Value::String(model) = nullable_text(subagent.get("model"), MODEL_LIMIT, true) {
            out.insert("model".into(), json!(model));
        }
        if let Value::String(effort) = nullable_text(subagent.get("effort"), EFFORT_LIMIT, true) {
            out.insert("effort".into(), json!(effort));
        }
        result.push(Value::Object(out));
    }
    (!result.is_empty()).then_some(result)
}

/// `subagentsFromNotification(params)`.
pub fn subagents_from_notification(params: &Value) -> Option<Vec<Value>> {
    let list = params.as_object()?.get("subagents");
    if !is_conversation_subagents(list) {
        return None;
    }
    clamp_conversation_subagents(list?.as_array()?)
}

/// `conversationSubagentsText(subagents)`.
pub fn conversation_subagents_text(subagents: &[Value]) -> String {
    subagents
        .iter()
        .map(|s| {
            let title = gs(s, "title").filter(|t| !t.is_empty()).or_else(|| gs(s, "agentType").filter(|t| !t.is_empty())).or_else(|| gs(s, "id")).unwrap_or("");
            format!("- {title}")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `endSubagent(subagent, status, endedAt, error)`.
pub fn end_subagent(subagent: &mut Value, status: &str, ended_at: &str, error: Option<&str>) -> bool {
    if gs(subagent, "status") != Some("running") {
        return false;
    }
    let Some(object) = subagent.as_object_mut() else { return false };
    object.insert("status".into(), json!(status));
    object.insert("endedAt".into(), json!(ended_at));
    if let Some(error) = error.filter(|e| !e.is_empty()) {
        object.insert("error".into(), json!(error));
    }
    true
}

/// `pushSubagentStep(subagent, step)`.
pub fn push_subagent_step(subagent: &mut Value, id: &str, kind: &str, text: &str) -> bool {
    let text = js_trim(text);
    if text.is_empty() {
        return false;
    }
    let Some(object) = subagent.as_object_mut() else { return false };
    let steps = object.entry("steps").or_insert_with(|| json!([]));
    let Some(list) = steps.as_array_mut() else { return false };
    let step = json!({ "id": id, "kind": kind, "text": text });
    match list.iter().position(|s| gs(s, "id") == Some(id)) {
        Some(at) => list[at] = step,
        None => list.push(step),
    }
    if list.len() > SUBAGENT_STEP_LIMIT {
        let extra = list.len() - SUBAGENT_STEP_LIMIT;
        list.drain(0..extra);
    }
    true
}

/// `pushSubagentReport(subagent, text)`.
pub fn push_subagent_report(subagent: &mut Value, text: &str) {
    let id = gs(subagent, "id").unwrap_or("").to_string();
    let result_id = format!("{id}:result");
    if let Some(last) = ga(subagent, "steps").last()
        && gs(last, "kind") == Some("text") && gs(last, "id") != Some(result_id.as_str()) && gs(last, "text") == Some(js_trim(text)) {
            return;
        }
    push_subagent_step(subagent, &result_id, "text", text);
}

fn codex_subagent_status(status: Option<&Value>) -> Option<&'static str> {
    match status.and_then(Value::as_str) {
        Some("completed") => Some("completed"),
        Some("errored" | "failed") => Some("failed"),
        Some("shutdown" | "notFound" | "interrupted") => Some("stopped"),
        _ => None,
    }
}

/// `foldCodexSubagentItem(current, item, now)`.
pub fn fold_codex_subagent_item(current: &[Value], item: &Value, now: &str) -> Option<Vec<Value>> {
    let mut subagents: Vec<Value> = current.to_vec();
    let mut changed = false;
    let receivers: Vec<String> = ga(item, "receiverThreadIds").iter().filter_map(Value::as_str).map(str::to_string).collect();
    if gs(item, "tool") == Some("spawnAgent") {
        let prompt = gs(item, "prompt");
        for receiver in &receivers {
            if subagents.iter().any(|s| gs(s, "id") == Some(receiver.as_str())) {
                continue;
            }
            let title = prompt.map(|p| js_trim(p).split('\n').next().unwrap_or("").to_string()).unwrap_or_default();
            subagents.push(json!({
                "id": receiver,
                "title": title,
                "agentType": gs(item, "model").map_or(Value::Null, |m| json!(m)),
                "prompt": prompt.map_or(Value::Null, |p| json!(p)),
                "status": "running",
                "startedAt": now,
                "endedAt": null,
                "steps": [],
                "error": null,
            }));
            changed = true;
        }
        if gs(item, "status") == Some("failed") {
            for subagent in subagents.iter_mut() {
                if receivers.iter().any(|r| gs(subagent, "id") == Some(r.as_str())) {
                    changed = end_subagent(subagent, "failed", now, None) || changed;
                }
            }
        }
    }
    let states = item.get("agentsStates").filter(|s| s.is_object()).cloned().unwrap_or_else(|| json!({}));
    for subagent in subagents.iter_mut() {
        let id = gs(subagent, "id").unwrap_or("").to_string();
        let Some(state) = states.get(&id).filter(|s| s.is_object()) else { continue };
        let message = gs(state, "message").unwrap_or("").to_string();
        match codex_subagent_status(state.get("status")) {
            Some("completed") => {
                push_subagent_report(subagent, &message);
                changed = end_subagent(subagent, "completed", now, None) || changed;
            }
            Some(status) => changed = end_subagent(subagent, status, now, Some(&message).filter(|m| !m.is_empty()).map(|m| m.as_str())) || changed,
            None => {}
        }
    }
    changed.then_some(subagents)
}

fn codex_child_step(item: &Value) -> Option<(String, &'static str, String)> {
    let id = gs(item, "id")?.to_string();
    let field = |record: Option<&Value>, key: &str| record.filter(|r| r.is_object()).and_then(|r| gs(r, key)).unwrap_or("").to_string();
    let lines = |value: Option<&Value>| value.and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("\n")).unwrap_or_default();
    let (kind, text) = match gs(item, "type") {
        Some("commandExecution") => ("command", field(Some(item), "command")),
        Some("fileChange") => ("edit", item.get("changes").and_then(Value::as_array).map(|c| c.iter().map(|ch| field(Some(ch), "path")).collect::<Vec<_>>().join(", ")).unwrap_or_default()),
        Some("webSearch") => {
            let query = field(Some(item), "query");
            ("web", if query.is_empty() { field(item.get("action"), "url") } else { query })
        }
        Some("imageView") => ("read", field(Some(item), "path")),
        Some("mcpToolCall" | "dynamicToolCall") => ("tool", field(Some(item), "tool")),
        Some("agentMessage") => ("text", field(Some(item), "text")),
        Some("reasoning") => {
            let summary = lines(item.get("summary"));
            ("thinking", if summary.is_empty() { lines(item.get("content")) } else { summary })
        }
        _ => return None,
    };
    Some((id, kind, text))
}

/// `foldCodexChildItem(current, childThreadId, item)`.
pub fn fold_codex_child_item(current: &[Value], child_thread_id: &str, item: &Value) -> Option<Vec<Value>> {
    let index = current.iter().position(|s| gs(s, "id") == Some(child_thread_id) && gs(s, "status") == Some("running"))?;
    let (id, kind, text) = codex_child_step(item)?;
    let mut subagents = current.to_vec();
    push_subagent_step(&mut subagents[index], &id, kind, &text).then_some(subagents)
}

/// `endCodexChild(current, childThreadId, turnStatus, now)`.
pub fn end_codex_child(current: &[Value], child_thread_id: &str, turn_status: Option<&str>, now: &str) -> Option<Vec<Value>> {
    let mut subagents = current.to_vec();
    let status = match turn_status {
        Some("failed") => "failed",
        Some("interrupted") => "stopped",
        _ => "completed",
    };
    let subagent = subagents.iter_mut().find(|s| gs(s, "id") == Some(child_thread_id))?;
    end_subagent(subagent, status, now, None).then_some(subagents)
}

/// `stopRunningSubagents(subagents, now, { background, keep })`.
pub fn stop_running_subagents(subagents: Option<&mut Vec<Value>>, now: &str, background: bool, keep: &[String]) -> bool {
    let mut changed = false;
    for subagent in subagents.into_iter().flatten() {
        let in_background = subagent.get("background").is_some_and(|b| b == &json!(true));
        if (background || !in_background) && !keep.iter().any(|k| gs(subagent, "id") == Some(k.as_str())) {
            changed = end_subagent(subagent, "stopped", now, None) || changed;
        }
    }
    changed
}

/// `subagentStates(subagents)`.
pub fn subagent_states(subagents: &[Value]) -> String {
    subagents.iter().map(|s| format!("{}:{}", gs(s, "id").unwrap_or(""), gs(s, "status").unwrap_or(""))).collect::<Vec<_>>().join("\n")
}

// ---------------------------------------------------------------------- background processes

const PROCESS_AGENT_LIMIT: usize = 10;
const PROCESS_LIMIT: usize = 100;

fn is_background_process(value: &Value) -> bool {
    value.is_object()
        && is_identifier(value.get("agentId"))
        && is_identifier(value.get("id"))
        && bounded(value.get("kind"), 80)
        && bounded(value.get("title"), 300)
        && nullable_bounded(value.get("command"), 1_000)
        && one_of(value.get("status"), &["running", "completed", "failed", "stopped"])
        && bounded(value.get("startedAt"), TIME_LIMIT)
        && nullable_bounded(value.get("endedAt"), TIME_LIMIT)
        && value.get("exitCode").is_some_and(|c| c.is_null() || c.as_i64().is_some_and(|n| n.unsigned_abs() <= 9_007_199_254_740_991) || c.as_f64().is_some_and(|f| f.fract() == 0.0 && f.abs() <= 9_007_199_254_740_991.0))
        && nullable_bounded(value.get("summary"), 500)
        && nullable_bounded(value.get("output"), 1_000)
}

/// `backgroundProcessFromNotification(agentId, params)`.
pub fn background_process_from_notification(agent_id: &str, params: &Value) -> Option<Value> {
    let process = params.as_object()?.get("process")?.as_object()?;
    let mut candidate = process.clone();
    candidate.insert("agentId".into(), json!(agent_id));
    let candidate = Value::Object(candidate);
    is_background_process(&candidate).then_some(candidate)
}

/// `AgentBackgroundProcesses`: the newest processes of each agent, running ones first kept.
#[derive(Debug, Clone, Default)]
pub struct BackgroundProcesses {
    by_agent: Vec<(String, Vec<Value>)>,
}

impl BackgroundProcesses {
    pub fn note(&mut self, process: Value) {
        let agent = gs(&process, "agentId").unwrap_or("").to_string();
        let id = gs(&process, "id").unwrap_or("").to_string();
        let running = |p: &Value| gs(p, "status") == Some("running");
        let current = self.by_agent.iter().find(|(a, _)| *a == agent).map(|(_, l)| l.clone()).unwrap_or_default();
        let mut next = vec![process];
        next.extend(current.into_iter().filter(|c| gs(c, "id") != Some(id.as_str())));
        let room = PROCESS_AGENT_LIMIT.saturating_sub(next.iter().filter(|p| running(p)).count());
        let mut finished_left = room;
        let kept: Vec<Value> = next
            .into_iter()
            .filter(|p| {
                if running(p) {
                    return true;
                }
                if finished_left > 0 {
                    finished_left -= 1;
                    return true;
                }
                false
            })
            .collect();
        match self.by_agent.iter_mut().find(|(a, _)| *a == agent) {
            Some(entry) => entry.1 = kept,
            None => self.by_agent.push((agent, kept)),
        }
    }

    pub fn list(&self, agent_ids: &[String]) -> Vec<Value> {
        let mut out: Vec<Value> = Vec::new();
        for (agent, list) in &self.by_agent {
            if agent_ids.contains(agent) {
                out.extend(list.iter().cloned());
            }
        }
        out.truncate(PROCESS_LIMIT);
        out
    }

    pub fn forget(&mut self, agent_id: &str) {
        self.by_agent.retain(|(a, _)| a != agent_id);
    }
}

// ---------------------------------------------------------------------- generated media

/// `markIncompleteMediaGeneration(message, status)`.
pub fn mark_incomplete_media_generation(message: &mut Value, status: &str) {
    let kind = match gs(message, "itemType") {
        Some("image_generation") if message.get("imageGeneration").is_some_and(|v| v.is_object()) => "image",
        Some("video_generation") if message.get("videoGeneration").is_some_and(|v| v.is_object()) => "video",
        _ => return,
    };
    let key = if kind == "image" { "imageGeneration" } else { "videoGeneration" };
    let has_error = message[key].get("error").is_some_and(|e| !e.is_null());
    if status == "interrupted" {
        if !has_error {
            let text = if kind == "video" { source_text("error.backend.videoGenerationInterrupted", &[]) } else { "Image generation was interrupted.".to_string() };
            message[key]["error"] = json!(text);
        }
        return;
    }
    if !message.get("attachments").and_then(Value::as_array).is_some_and(|a| !a.is_empty()) {
        if !has_error {
            let text = if kind == "video" { source_text("error.backend.videoGenerationNoVideo", &[]) } else { "Image generation did not return an image.".to_string() };
            message[key]["error"] = json!(text);
        }
        if status == "completed" {
            message["status"] = json!("failed");
        }
    }
}

/// `normalizeCompletionStatus(status)`.
pub fn normalize_completion_status(status: &str) -> &'static str {
    match status {
        "failed" => "failed",
        "interrupted" => "interrupted",
        _ => "completed",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plans_are_clamped_and_written_as_checklists() {
        let plan = plan_from_notification(&json!({ "explanation": "  Why  ", "plan": [{ "step": "One", "status": "completed" }, { "step": "  " }, { "step": "Two", "status": "in_progress" }] })).unwrap();
        assert_eq!(plan["steps"][1]["id"], json!("2"));
        assert_eq!(conversation_plan_text(&plan), "Why\n\n- [x] One\n- [ ] Two");
    }

    #[test]
    fn codex_spawn_starts_running_subagents() {
        let item = json!({ "tool": "spawnAgent", "receiverThreadIds": ["c1"], "prompt": "Look\nmore", "model": "m" });
        let list = fold_codex_subagent_item(&[], &item, "now").unwrap();
        assert_eq!(list[0]["title"], json!("Look"));
        let ended = end_codex_child(&list, "c1", Some("failed"), "later").unwrap();
        assert_eq!(ended[0]["status"], json!("failed"));
    }

    #[test]
    fn a_helper_keeps_its_parent_and_model_and_a_card_without_them_stays_as_it_was() {
        let card = |id: &str, extra: Value| {
            let mut card = json!({ "id": id, "title": "T", "agentType": null, "prompt": null, "status": "running", "startedAt": "t", "endedAt": null, "steps": [], "error": null });
            card.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            card
        };
        let list = vec![card("a", json!({})), card("b", json!({ "parentId": "a", "model": "claude-haiku-5-5" })), card("c", json!({ "parentId": "c" }))];
        assert!(is_conversation_subagents(Some(&Value::Array(list.clone()))));
        let clamped = clamp_conversation_subagents(&list).unwrap();
        assert_eq!(clamped[0].get("parentId"), None);
        assert_eq!((clamped[1]["parentId"].clone(), clamped[1]["model"].clone()), (json!("a"), json!("claude-haiku-5-5")));
        assert_eq!(clamped[2].get("parentId"), None, "a card is not its own parent");
    }
}
