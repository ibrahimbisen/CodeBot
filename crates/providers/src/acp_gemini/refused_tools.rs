//! `refusedMcpTools`: the tools of MCP servers whose input format Google does not take. One such tool stops every turn of
//! its session. Google names the tool, or only the refused fields; then the files in which the CLI keeps the format of
//! each tool tell which one it is.
use super::{LOG_RECENT, TurnFacts, last_prompt_log, terminated};
use codebot_runtime::js_text::{is_match, js_regex};
use fancy_regex::Regex;
use serde_json::Value;
use std::path::Path;
use std::sync::OnceLock;
use std::time::SystemTime;

patterns! {
    refused_tool(false) = r#"\bbuilding toolbox: tool "(mcp_[^"]+)" advertises an invalid parameter schema\b|\bUnable to submit request because `(mcp_[^`]+)` functionDeclaration\b"#;
    refused_field(false) = r"\bGenerateContentRequest\.tools\[(\d+\]\.function_declarations\[\d+)\]\.parameters((?:\.\w+(?:\[[^\]]*\])?)*): (missing field|cannot be empty|field predicate failed: \$type == Type\.\w+)";
    field_step(false) = r"\.(\w+)(?:\[([^\]]*)\])?";
}

const TYPE_REFUSED: &str = "field predicate failed: $type == Type.";

/// A place in the input format of a tool, and why Google refused it.
struct Refused {
    steps: Vec<Step>,
    reason: String,
}

#[derive(Clone)]
struct Step {
    key: String,
    index: Option<String>,
}

impl TurnFacts {
    /// The refused tools (`mcp_<server>_<tool>`) that the answer names, or that the log and the saved formats show.
    pub fn refused_tools(&self, answer: &str, session: &str) -> Vec<String> {
        let named = named_tools(answer);
        if !named.is_empty() {
            return named;
        }
        let Some(app_data) = &self.app_data else { return Vec::new() };
        let formats = app_data.join("mcp");
        let found = tools_with_refused_fields(answer, &formats);
        if !found.is_empty() || !is_match(terminated(), answer) {
            return found;
        }
        let since = SystemTime::now().checked_sub(LOG_RECENT).unwrap_or(SystemTime::UNIX_EPOCH);
        let Some(log) = last_prompt_log(&app_data.join("log"), session, since) else { return Vec::new() };
        let named = named_tools(&log);
        if named.is_empty() { tools_with_refused_fields(&log, &formats) } else { named }
    }
}

fn named_tools(text: &str) -> Vec<String> {
    let matches = refused_tool().captures_iter(text).filter_map(Result::ok);
    matches.filter_map(|found| Some(found.get(1).or_else(|| found.get(2))?.as_str().to_string())).collect()
}

/// `googleRefusedMcpTools(log, folder)`: each tool that has all the refused fields of one declaration.
fn tools_with_refused_fields(text: &str, formats: &Path) -> Vec<String> {
    let mut declarations: Vec<(String, Vec<Refused>)> = Vec::new();
    for found in refused_field().captures_iter(text).filter_map(Result::ok) {
        let group = |number: usize| found.get(number).map_or("", |group| group.as_str());
        let refused = Refused { steps: steps(group(2)), reason: group(3).to_string() };
        match declarations.iter_mut().find(|(place, _)| place == group(1)) {
            Some((_, fields)) => fields.push(refused),
            None => declarations.push((group(1).to_string(), vec![refused])),
        }
    }
    if declarations.is_empty() {
        return Vec::new();
    }
    let mut tools = Vec::new();
    for server in names(formats) {
        let folder = formats.join(&server);
        for file in names(&folder).into_iter().filter(|file| file.ends_with(".json")) {
            let format = std::fs::read(folder.join(&file)).ok().and_then(|text| serde_json::from_slice::<Value>(&text).ok());
            let Some(format) = format else { continue };
            let parameters = format.get("parameters").unwrap_or(&Value::Null);
            if declarations.iter().any(|(_, fields)| fields.iter().all(|field| field.is_in(parameters))) {
                let name = format.get("name").and_then(Value::as_str).unwrap_or(file.trim_end_matches(".json"));
                tools.push(format!("mcp_{server}_{name}"));
            }
        }
    }
    tools
}

fn names(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> =
        std::fs::read_dir(folder).into_iter().flatten().flatten().map(|entry| entry.file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names
}

fn steps(path: &str) -> Vec<Step> {
    let steps = field_step().captures_iter(path).filter_map(Result::ok);
    steps.filter_map(|step| Some(Step { key: camel_case(step.get(1)?.as_str()), index: step.get(2).map(|index| index.as_str().to_string()) })).collect()
}

/// Google writes `any_of` for `anyOf`.
fn camel_case(name: &str) -> String {
    let mut out = String::new();
    let mut letters = name.chars().peekable();
    while let Some(letter) = letters.next() {
        match letters.peek() {
            Some(next) if letter == '_' && next.is_ascii_lowercase() => {
                out.push(next.to_ascii_uppercase());
                letters.next();
            }
            _ => out.push(letter),
        }
    }
    out
}

fn has_type(node: &Value, name: &str) -> bool {
    match node.get("type") {
        Some(Value::String(own)) => own == name,
        Some(Value::Array(all)) => all.iter().any(|own| own == name),
        _ => false,
    }
}

impl Refused {
    /// `hasRefusedField(parameters, path, reason)`: the input format has this fault.
    fn is_in(&self, parameters: &Value) -> bool {
        let Some((last, before)) = self.steps.split_last() else { return false };
        let kind = self.reason.strip_prefix(TYPE_REFUSED).map(str::to_lowercase);
        let missing = self.reason == "missing field";
        if missing || kind.is_some() {
            let Some(node) = walk(parameters, before).filter(|node| node.is_object() && last.index.is_none()) else { return false };
            let has = node.get(&last.key).is_some();
            return match kind {
                Some(kind) => has && !has_type(node, &kind),
                None => !has && (last.key != "items" || has_type(node, "array")),
            };
        }
        match walk(parameters, &self.steps) {
            Some(Value::Number(_) | Value::Bool(_)) => last.key == "enum",
            Some(Value::String(text)) => text.is_empty(),
            Some(Value::Array(all)) => all.is_empty(),
            _ => false,
        }
    }
}

fn walk<'a>(parameters: &'a Value, steps: &[Step]) -> Option<&'a Value> {
    steps.iter().try_fold(parameters, |node, step| {
        let value = node.as_object()?.get(&step.key)?;
        match &step.index {
            None => Some(value),
            Some(index) => match value {
                Value::Array(all) => all.get(index.parse::<usize>().ok()?),
                Value::Object(all) => all.get(index),
                _ => None,
            },
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    const SESSION: &str = "s-1";

    /// The folder of the CLI with the saved formats of its tools.
    fn cli(tools: &[(&str, &str, Value)]) -> (tempfile::TempDir, TurnFacts) {
        let folder = tempfile::tempdir().unwrap();
        for (server, name, properties) in tools {
            let own = folder.path().join("mcp").join(server);
            fs::create_dir_all(&own).unwrap();
            let format = json!({"name": name, "parameters": {"type": "object", "properties": properties}});
            fs::write(own.join(format!("{name}.json")), format.to_string()).unwrap();
        }
        let facts = TurnFacts { app_data: Some(folder.path().to_path_buf()), ..TurnFacts::default() };
        (folder, facts)
    }

    fn field(place: &str, path: &str, reason: &str) -> String {
        format!("* GenerateContentRequest.tools[{place}].function_declarations[0].parameters.{path}: {reason}")
    }

    #[test]
    fn the_answer_names_a_refused_tool() {
        let facts = TurnFacts::default();
        let toolbox = r#"⚠ agent executor error: building toolbox: tool "mcp_resend_get-contact" advertises an invalid parameter schema: x"#;
        assert_eq!(facts.refused_tools(toolbox, SESSION), ["mcp_resend_get-contact"]);
        let vertex = "Unable to submit request because `mcp_slides_restore_version` functionDeclaration `parameters.presentation` schema";
        assert_eq!(facts.refused_tools(vertex, SESSION), ["mcp_slides_restore_version"]);
        assert!(facts.refused_tools("The tool mcp_resend_get-contact is ready.", SESSION).is_empty());
    }

    #[test]
    fn the_saved_formats_show_the_tool_with_the_refused_fields() {
        let (_folder, facts) = cli(&[
            ("atlas", "search", json!({"tags": {"type": "string"}})),
            ("atlas", "receivables", json!({"states": {"type": "array", "items": {"type": "integer"}}})),
            ("atlas", "top", json!({"limit": {"type": "string", "enum": ["10", "50"]}})),
            ("bank", "receivables", json!({"states": {"type": "string", "enum": ["1"], "items": {"type": "integer"}}})),
            ("tasks", "list", json!({"tags": {"type": "array"}})),
            ("tasks", "get", json!({"state": {"type": "string", "enum": ["open", ""]}})),
            ("chain", "holders", json!({"limit": {"type": "number", "enum": [10, 50]}})),
        ]);
        let refused = |fields: &[String]| facts.refused_tools(&format!("Error 400, Message: {}, Status: INVALID_ARGUMENT", fields.join("\n")), SESSION);
        assert_eq!(refused(&[field("20", "properties[tags].items", "missing field")]), ["mcp_tasks_list"]);
        assert_eq!(refused(&[field("21", "properties[state].enum[1]", "cannot be empty")]), ["mcp_tasks_get"]);
        let number = [field("23", "properties[limit].enum[0]", "cannot be empty"), field("23", "properties[limit].enum[1]", "cannot be empty")];
        assert_eq!(refused(&number), ["mcp_chain_holders"]);
        assert_eq!(refused(&[field("20", "properties[states].items", "field predicate failed: $type == Type.ARRAY")]), ["mcp_bank_receivables"]);
        let both = [field("1", "properties[tags].items", "missing field"), field("1", "properties[state].items", "missing field")];
        assert!(refused(&both).is_empty(), "one tool must have all the refused fields");
        assert!(refused(&[field("1", "properties[state].any_of[0].items", "missing field")]).is_empty());
    }

    #[test]
    fn a_stopped_turn_has_the_refused_tool_in_the_log() {
        let (folder, facts) = cli(&[("tasks", "list", json!({"tags": {"type": "array"}}))]);
        fs::create_dir(folder.path().join("log")).unwrap();
        let log = |failure: &str| {
            let lines = format!("I1 Sending user message to conversation {SESSION} (items=1)\nE1 agent executor error: {failure}\n");
            fs::write(folder.path().join("log/a.log"), lines).unwrap();
        };
        let stopped = "\n⚠ Agent execution terminated due to error.\n";
        log(r#"building toolbox: tool "mcp_resend_get-contact" advertises an invalid parameter schema: x"#);
        assert_eq!(facts.refused_tools(stopped, SESSION), ["mcp_resend_get-contact"]);
        log(&field("4", "properties[tags].items", "missing field"));
        assert_eq!(facts.refused_tools(stopped, SESSION), ["mcp_tasks_list"]);
        assert!(facts.refused_tools(stopped, "s-2").is_empty());
        assert!(facts.refused_tools("Another failure.", SESSION).is_empty());
    }
}
