//! `approvedEditSweep`: after the person allows a file change, the CLI makes it under a second tool call id. At the end
//! of the turn it says that the allowed one failed, although the change was made.
use codebot_runtime::js_text::{is_match, js_regex};
use fancy_regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

patterns! {
    never_made(false) = r"^\s*Tool call was approved but never executed\.?\s*$";
}

/// The file changes of one turn that the person allowed, each with its files.
#[derive(Default)]
pub(crate) struct ApprovedEdits {
    waiting: Vec<(String, Vec<String>)>,
    /// The tool call that makes a change, with the id that the person allowed.
    runs: Vec<(String, String)>,
    made: Vec<String>,
}

impl ApprovedEdits {
    pub fn allowed(&mut self, id: &str, files: Vec<String>) {
        self.waiting.push((id.to_string(), files));
    }

    /// `claimApprovedEdit`: the change of another tool call is an allowed one when both name the same file, or when only
    /// one waits and one of the two names no file.
    pub fn started(&mut self, id: &str, files: &[String]) {
        if self.runs.iter().any(|(run, _)| run == id) || self.waiting.iter().any(|(allowed, _)| allowed == id) {
            return;
        }
        let same = self.waiting.iter().position(|(_, allowed)| allowed.iter().any(|file| files.contains(file)));
        let only = || (self.waiting.len() == 1 && (files.is_empty() || self.waiting[0].1.is_empty())).then_some(0);
        if let Some(at) = same.or_else(only) {
            let (allowed, _) = self.waiting.remove(at);
            self.runs.push((id.to_string(), allowed));
        }
    }

    pub fn completed(&mut self, id: &str) {
        if let Some((_, allowed)) = self.runs.iter().find(|(run, _)| run == id) {
            self.made.push(allowed.clone());
        }
        self.waiting.retain(|(allowed, _)| allowed != id);
    }

    /// The change that the CLI reports as failed was made under another id.
    pub fn was_made(&self, id: &str, output: Option<&Value>) -> bool {
        self.made.iter().any(|allowed| allowed == id) && is_match(never_made(), output_text(output))
    }
}

/// `toolCallPaths`: the files that a tool call names, in one way of writing.
pub(crate) fn files(locations: Option<&Value>, inputs: &[Option<&Value>]) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let located = locations.and_then(Value::as_array).into_iter().flatten().filter_map(|location| location.get("path"));
    let named = inputs.iter().flatten().flat_map(|input| ["TargetFile", "file_path", "path"].map(|key| input.get(key))).flatten();
    for file in located.chain(named).filter_map(Value::as_str) {
        let file = file.replace('\\', "/").to_lowercase();
        if !found.contains(&file) {
            found.push(file);
        }
    }
    found
}

fn output_text(output: Option<&Value>) -> &str {
    let Some(output) = output else { return "" };
    output.as_str().or_else(|| output.get("output").and_then(Value::as_str)).unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const SWEPT: &str = "Tool call was approved but never executed.";

    fn of(file: &str) -> Vec<String> {
        files(Some(&json!([{"path": file}])), &[])
    }

    #[test]
    fn a_change_that_ran_under_another_id_was_made() {
        let mut edits = ApprovedEdits::default();
        edits.allowed("a", of("/w/a.md"));
        edits.allowed("b", of("/w/b.md"));
        edits.started("run", &files(None, &[None, Some(&json!({"TargetFile": "\\W\\b.md"}))]));
        assert!(!edits.was_made("b", Some(&json!(SWEPT))), "the change is not ready yet");
        edits.completed("run");
        assert!(edits.was_made("b", Some(&json!({"output": SWEPT}))));
        assert!(!edits.was_made("b", Some(&json!("The disk is full."))));
        assert!(!edits.was_made("a", Some(&json!(SWEPT))), "nobody made this one");
    }

    #[test]
    fn a_change_without_a_file_belongs_to_the_only_one_that_waits() {
        let mut edits = ApprovedEdits::default();
        edits.allowed("a", of("/w/a.md"));
        edits.allowed("b", of("/w/b.md"));
        edits.started("run", &[]);
        edits.completed("run");
        assert!(!edits.was_made("a", Some(&json!(SWEPT))) && !edits.was_made("b", Some(&json!(SWEPT))), "two wait");
        edits.completed("b");
        edits.started("other", &of("/w/c.md"));
        edits.started("last", &[]);
        edits.completed("other");
        assert!(!edits.was_made("a", Some(&json!(SWEPT))), "the other one changed another file");
        edits.completed("last");
        assert!(edits.was_made("a", Some(&json!(SWEPT))));
    }
}
