//! The agent-to-client requests of the ACP facade, as pure functions: tool permission requests
//! (`session/request_permission`) and elicitation forms (`elicitation/create`), ported from
//! `#requestPermission`, `#createElicitation`, `#requestUserInput` of `src/backend/acp-client.ts`
//! and the helpers in `src/backend/agent/prompts.ts`.
//! Conformance: `tests/acp_callbacks.rs` against `tests/fixtures/acp-updates.cases.json`.
//!
//! Files and terminals: the TS client declares `fs.readTextFile = false`, `fs.writeTextFile = false`
//! and `terminal = false` in its client capabilities (see `acp.rs` `initialize`), so agents never
//! call them; there is nothing to port. Auto-allow of CodeBot's own bridge tools and confined
//! commands needs the thread's tool list and stays with the caller (`permission_step` of the facade).

use std::collections::HashSet;

use serde_json::{Map, Value, json};

use crate::acp_config::js_trim;
use crate::acp_turn::ToolFacts;

const PROMPT_OPTIONS: usize = 5;
const PROMPT_HEADER: usize = 120;
const PROMPT_QUESTION: usize = 2_000;
const PROMPT_OPTION_LABEL: usize = 120;
const PROMPT_OPTION_DESCRIPTION: usize = 2_000;
const MORE_OPTIONS: &str = "More choices: {options}. To select one, type it as your answer.";

/// JS `text.slice(0, limit)` on UTF-16 units (a split surrogate pair is dropped).
fn slice16(text: &str, limit: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        used += c.len_utf16();
        if used > limit {
            break;
        }
        out.push(c);
    }
    out
}

/// `printableInput`: strings as they are, other values as JSON, nothing as None.
pub fn printable_input(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        other => Some(other.to_string()),
    }
}

/// Lexical `path.resolve(cwd, path)` for posix style and `C:\` style absolute paths.
fn resolve_path(cwd: &str, path: &str) -> String {
    let is_abs = |p: &str| p.starts_with('/') || p.as_bytes().get(1) == Some(&b':') && p.len() > 2;
    let joined = if is_abs(path) { path.to_string() } else { format!("{}/{}", cwd.trim_end_matches('/'), path) };
    let windows = joined.as_bytes().get(1) == Some(&b':');
    let (prefix, rest) = if windows { (&joined[..2], &joined[2..]) } else { ("", joined.as_str()) };
    let mut parts: Vec<&str> = Vec::new();
    for part in rest.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    let sep = if windows { "\\" } else { "/" };
    format!("{prefix}{sep}{}", parts.join(sep))
}

/// `permissionFilePaths`: the files a permission request touches, unique, resolved against `cwd`.
pub fn permission_file_paths(tool_call: &Value, cwd: Option<&str>) -> Vec<String> {
    let mut paths: Vec<String> = Vec::new();
    if let Some(locations) = tool_call.get("locations").and_then(Value::as_array) {
        paths.extend(locations.iter().filter_map(|l| l.get("path").and_then(Value::as_str)).map(str::to_string));
    }
    if let Some(content) = tool_call.get("content").and_then(Value::as_array) {
        paths.extend(
            content
                .iter()
                .filter(|c| c.get("type").and_then(Value::as_str) == Some("diff"))
                .filter_map(|c| c.get("path").and_then(Value::as_str))
                .map(str::to_string),
        );
    }
    let mut seen = HashSet::new();
    paths
        .into_iter()
        .map(|p| match cwd.filter(|c| !c.is_empty()) {
            Some(cwd) => resolve_path(cwd, &p),
            None => p,
        })
        .filter(|p| seen.insert(p.clone()))
        .collect()
}

/// The approval question to put to the user for a `session/request_permission`.
#[derive(Debug, Clone, PartialEq)]
pub struct ApprovalRequest {
    /// `item/commandExecution|fileChange|permissions/requestApproval`.
    pub method: &'static str,
    pub params: Value,
}

/// Inputs from the app for a permission request.
pub struct PermissionContext<'a> {
    pub turn_id: &'a str,
    /// The turn's knowledge of the tool call (kind, title, locations, input).
    pub facts: ToolFacts,
    /// The thread's working folder.
    pub cwd: Option<&'a str>,
    /// Commands run confined (adds `confinedWritePaths`).
    pub confine: bool,
}

/// `#requestPermission` up to the question: which approval method and params the user is asked.
pub fn approval_request(params: &Value, ctx: &PermissionContext) -> ApprovalRequest {
    let call = params.get("toolCall").cloned().unwrap_or(Value::Null);
    let non_null = |key: &str| call.get(key).filter(|v| !v.is_null()).cloned();
    let tool_kind = non_null("kind").and_then(|v| v.as_str().map(str::to_string)).or_else(|| ctx.facts.kind.clone());
    let mut tool_call = call.as_object().cloned().unwrap_or_default();
    let locations = non_null("locations").or_else(|| ctx.facts.locations.clone()).unwrap_or(Value::Null);
    tool_call.insert("locations".into(), locations);
    match non_null("rawInput").or_else(|| ctx.facts.raw_input.clone()) {
        Some(input) => tool_call.insert("rawInput".into(), input),
        None => tool_call.remove("rawInput"),
    };
    let tool_call = Value::Object(tool_call);
    let kind = match tool_kind.as_deref() {
        Some("execute") => "command",
        Some("edit" | "delete" | "move") => "file-change",
        _ => "permissions",
    };
    let permissions = (kind == "permissions").then(|| {
        let key = non_null("kind").and_then(|v| v.as_str().map(str::to_string)).unwrap_or_else(|| "file-system".into());
        json!({ key: true })
    });
    let file_paths = if kind == "file-change" { permission_file_paths(&tool_call, ctx.cwd) } else { Vec::new() };
    let title = non_null("title");
    let mut request = Map::new();
    request.insert("threadId".into(), params.get("sessionId").cloned().unwrap_or(Value::Null));
    request.insert("turnId".into(), json!(ctx.turn_id));
    request.insert(
        "command".into(),
        if tool_kind.as_deref() == Some("execute") {
            json!(printable_input(tool_call.get("rawInput")))
        } else {
            Value::Null
        },
    );
    request.insert("reason".into(), title.unwrap_or(Value::Null));
    request.insert("permissions".into(), permissions.unwrap_or(Value::Null));
    request.insert("grantRoot".into(), if file_paths.len() == 1 { json!(file_paths[0]) } else { Value::Null });
    if ctx.confine && tool_kind.as_deref() != Some("move") {
        request.insert("confinedWritePaths".into(), json!(file_paths));
    }
    let method = match kind {
        "command" => "item/commandExecution/requestApproval",
        "file-change" => "item/fileChange/requestApproval",
        _ => "item/permissions/requestApproval",
    };
    ApprovalRequest { method, params: Value::Object(request) }
}

/// The reply of the app to an approval question counts as a yes.
pub fn approval_accepted(result: Option<&Value>) -> bool {
    let Some(result) = result.filter(|r| r.is_object()) else { return false };
    matches!(result.get("decision").and_then(Value::as_str), Some("accept" | "approved"))
        || result.get("permissions").and_then(Value::as_object).is_some_and(|p| !p.is_empty())
}

/// `bestPermissionOption`: the first allow (or reject) option, `*_once` before `*_always`.
pub fn best_permission_option(options: &[Value], accepted: bool) -> Option<&Value> {
    let kinds = if accepted { ["allow_once", "allow_always"] } else { ["reject_once", "reject_always"] };
    kinds.iter().find_map(|kind| options.iter().find(|o| o.get("kind").and_then(Value::as_str) == Some(kind)))
}

/// The `RequestPermissionResponse` for the user's answer (`None`: the question was not answered).
pub fn permission_outcome(options: &Value, result: Option<&Value>) -> Value {
    let list = options.as_array().map(Vec::as_slice).unwrap_or(&[]);
    match best_permission_option(list, approval_accepted(result)).and_then(|o| o.get("optionId")) {
        Some(id) => json!({"outcome": {"outcome": "selected", "optionId": id}}),
        None => json!({"outcome": {"outcome": "cancelled"}}),
    }
}

fn is_secret_field(id: &str, property: Option<&Value>) -> bool {
    let get = |key: &str| property.and_then(|p| p.get(key)).and_then(Value::as_str);
    if property.and_then(|p| p.get("writeOnly")) == Some(&json!(true)) || get("format") == Some("password") {
        return true;
    }
    let text = format!("{id} {}", get("title").unwrap_or("")).to_lowercase();
    ["api_key", "api-key", "apikey", "secret", "token", "password", "passphrase", "credential"]
        .iter()
        .any(|word| text.contains(word))
}

fn option_label(text: &str) -> String {
    slice16(text, PROMPT_OPTION_LABEL)
}

fn is_option_answer(text: &str, answer: Option<&str>) -> bool {
    Some(text) == answer || Some(option_label(text).as_str()) == answer
}

fn elicitation_options(property: &Value) -> Option<Vec<Value>> {
    if let Some(list) = property.get("oneOf").and_then(Value::as_array) {
        return Some(
            list.iter()
                .filter(|o| o.is_object())
                .filter_map(|o| {
                    let value = o.get("const").and_then(Value::as_str).filter(|v| !v.is_empty())?;
                    let label = option_label(o.get("title").and_then(Value::as_str).unwrap_or(value));
                    let description = slice16(o.get("description").and_then(Value::as_str).unwrap_or(""), PROMPT_OPTION_DESCRIPTION);
                    Some(json!({"label": label, "description": description}))
                })
                .collect(),
        );
    }
    if let Some(list) = property.get("enum").and_then(Value::as_array) {
        return Some(
            list.iter()
                .filter_map(Value::as_str)
                .map(|v| json!({"label": option_label(v), "description": ""}))
                .collect(),
        );
    }
    (property.get("type").and_then(Value::as_str) == Some("boolean"))
        .then(|| vec![json!({"label": "Yes", "description": ""}), json!({"label": "No", "description": ""})])
}

/// `elicitationFieldQuestions`: one question per form field.
pub fn elicitation_field_questions(params: &Value, subject: &str) -> Vec<Value> {
    let Some(properties) = params.get("requestedSchema").and_then(|s| s.get("properties")).and_then(Value::as_object) else {
        return Vec::new();
    };
    let message = params.get("message").and_then(Value::as_str).map(js_trim).filter(|m| !m.is_empty());
    let mut out = Vec::new();
    for (index, (id, property)) in properties.iter().enumerate() {
        if !property.is_object() {
            continue;
        }
        let description = property.get("description").and_then(Value::as_str);
        let question = description.or(message).map(str::to_string).unwrap_or_else(|| format!("{subject} needs more information."));
        let options = elicitation_options(property);
        let hidden: Vec<String> = options
            .as_ref()
            .map(|o| o.iter().skip(PROMPT_OPTIONS).filter_map(|v| v["label"].as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        let first = (index == 0
            && description.is_some_and(|d| !d.is_empty())
            && message.is_some_and(|m| Some(m) != description))
        .then(|| message.unwrap_or("").to_string());
        let more = (!hidden.is_empty()).then(|| MORE_OPTIONS.replace("{options}", &hidden.join(", ")));
        let detail = [first, more].into_iter().flatten().filter(|d| !d.is_empty()).collect::<Vec<_>>().join(" ");
        let mut entry = Map::new();
        entry.insert("id".into(), json!(id));
        entry.insert(
            "header".into(),
            json!(slice16(property.get("title").and_then(Value::as_str).unwrap_or(id), PROMPT_HEADER)),
        );
        entry.insert("question".into(), json!(slice16(&question, PROMPT_QUESTION)));
        if !detail.is_empty() {
            entry.insert("detail".into(), json!(slice16(&detail, PROMPT_QUESTION)));
        }
        entry.insert("isSecret".into(), json!(is_secret_field(id, Some(property))));
        entry.insert(
            "options".into(),
            options.map(|o| Value::Array(o.into_iter().take(PROMPT_OPTIONS).collect())).unwrap_or(Value::Null),
        );
        out.push(Value::Object(entry));
    }
    out
}

/// `#createElicitation`, first half: the questions asked for an `elicitation/create` form.
pub fn elicitation_questions(params: &Value) -> Vec<Value> {
    let fields = elicitation_field_questions(params, "ACP");
    let choices: HashSet<String> = fields
        .iter()
        .filter(|f| f["options"].as_array().is_some_and(|o| !o.is_empty()))
        .filter_map(|f| f["id"].as_str().map(str::to_string))
        .collect();
    let required: HashSet<String> = params
        .get("requestedSchema")
        .and_then(|s| s.get("required"))
        .and_then(Value::as_array)
        .map(|r| r.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    let mut questions: Vec<Value> = fields
        .into_iter()
        .filter(|f| {
            let id = f["id"].as_str().unwrap_or("");
            required.contains(id) || !(id.ends_with("_custom") && choices.contains(&id[..id.len() - "_custom".len()]))
        })
        .collect();
    if questions.is_empty() {
        questions.push(json!({
            "id": "response",
            "header": "ACP",
            "question": params.get("message").and_then(Value::as_str).unwrap_or("ACP needs confirmation."),
            "isSecret": false,
            "options": null,
        }));
    }
    questions
}

/// The `item/tool/requestUserInput` params for an agent's input request (`#requestUserInput`
/// without flavor specific questions): the agent's params plus thread, turn and source method.
pub fn user_input_request(method: &str, params: &Value, session_id: Option<&str>, turn_id: &str) -> Value {
    let mut out = params.as_object().cloned().unwrap_or_default();
    out.insert("threadId".into(), session_id.map_or(Value::Null, |s| json!(s)));
    out.insert("turnId".into(), json!(turn_id));
    out.insert("sourceMethod".into(), json!(method));
    Value::Object(out)
}

/// `elicitationValue`: the typed form value for the user's answers to one field.
pub fn elicitation_value(property: Option<&Value>, answers: &[String]) -> Value {
    let first = answers.first().map(String::as_str);
    let Some(property) = property else { return json!(first.unwrap_or("")) };
    match property.get("type").and_then(Value::as_str) {
        Some("array") => return json!(answers),
        Some("boolean") => {
            let text = first.unwrap_or("").to_lowercase();
            return json!(matches!(text.as_str(), "yes" | "true" | "1"));
        }
        _ => {}
    }
    if let Some(list) = property.get("oneOf").and_then(Value::as_array) {
        let selected = list.iter().filter(|o| o.is_object()).find(|o| {
            let shown = o.get("title").and_then(Value::as_str).or_else(|| o.get("const").and_then(Value::as_str)).unwrap_or("");
            is_option_answer(shown, first)
        });
        if let Some(option) = selected {
            return json!(option.get("const").and_then(Value::as_str).or(first).unwrap_or(""));
        }
    }
    if let Some(list) = property.get("enum").and_then(Value::as_array)
        && let Some(value) = list.iter().filter_map(Value::as_str).find(|v| is_option_answer(v, first))
    {
        return json!(value);
    }
    if matches!(property.get("type").and_then(Value::as_str), Some("number" | "integer")) {
        let text = first.unwrap_or("");
        let trimmed = js_trim(text);
        let parsed = if trimmed.is_empty() { Some(0.0) } else { trimmed.parse::<f64>().ok() };
        return match parsed.filter(|n| n.is_finite()) {
            Some(n) if n.fract() == 0.0 && n.abs() < 9e15 => json!(n as i64),
            Some(n) => json!(n),
            None => json!(text),
        };
    }
    json!(first.unwrap_or(""))
}

/// `#createElicitation`, second half: the `CreateElicitationResponse` for the user's result.
pub fn elicitation_response(params: &Value, result: &Value) -> Value {
    let properties = params.get("requestedSchema").and_then(|s| s.get("properties")).and_then(Value::as_object);
    let Some(answers) = result.get("answers").and_then(Value::as_object) else { return json!({"action": "decline"}) };
    let mut content = Map::new();
    for (id, value) in answers {
        let list: Vec<String> = value
            .get("answers")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        if list.is_empty() {
            continue;
        }
        let property = properties.and_then(|p| p.get(id)).filter(|p| p.is_object());
        content.insert(id.clone(), elicitation_value(property, &list));
    }
    if content.is_empty() { json!({"action": "decline"}) } else { json!({"action": "accept", "content": content}) }
}
