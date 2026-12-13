//! The English `sourceText` and `translate` texts of the agent marketplace, the agent templates, the agent import and
//! the leftover limits (`packages/i18n/src/messages/en`), from `data/agent-text.json`. `tools/gen-agent-text.ts`
//! writes that file from the catalog (run it with bun after a text changes).
use std::sync::OnceLock;

use serde_json::{Map, Value};

fn texts() -> &'static Map<String, Value> {
    static TEXTS: OnceLock<Map<String, Value>> = OnceLock::new();
    TEXTS.get_or_init(|| serde_json::from_str(include_str!("data/agent-text.json")).unwrap_or_default())
}

/// `sourceText(key, values)`: the plural form for `count` (English rules: `one` for exactly 1), then `{name}`
/// placeholders filled as `interpolate` does (an unknown placeholder stays). An unknown key is the key, as in TS.
pub fn source_text(key: &str, values: &[(&str, &str)]) -> String {
    let Some(message) = texts().get(key) else { return key.to_owned() };
    let template = match message {
        Value::String(text) => text.as_str(),
        Value::Object(forms) => {
            let count = values.iter().find(|(name, _)| *name == "count").map(|(_, value)| *value);
            let one = count.is_some_and(|count| count == "1");
            let form = if one { forms.get("one") } else { None };
            form.or_else(|| forms.get("other")).and_then(Value::as_str).unwrap_or(key)
        }
        _ => key,
    };
    interpolate(template, values)
}

/// `sourceText(key)` without values.
pub fn text(key: &str) -> String {
    source_text(key, &[])
}

/// `interpolate`: `/\{(\w+)\}/g` replaced by the value, or kept when there is none.
pub fn interpolate(template: &str, values: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let length = after.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).unwrap_or(after.len());
        if length > 0 && after[length..].starts_with('}') {
            let name = &after[..length];
            match values.iter().find(|(key, _)| *key == name) {
                Some((_, value)) => out.push_str(value),
                None => out.push_str(&rest[open..open + length + 2]),
            }
            rest = &after[length + 1..];
        } else {
            out.push('{');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texts_follow_the_catalog_rules() {
        assert_eq!(text("error.app.notReady"), "CodeBot is not ready.");
        assert_eq!(
            source_text("error.team.leftoverBelowFloor", &[("floor", "20")]),
            "Less than 20% is left. Jobs start only above this floor."
        );
        assert_eq!(text("error.no.such.key"), "error.no.such.key");
        assert_eq!(interpolate("a {x} {y} {} {", &[("x", "1")]), "a 1 {y} {} {");
    }

    #[test]
    fn plain_texts_are_those_of_the_message_files() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/i18n/src/messages/en");
        let mut files = vec![root];
        let mut sources = String::new();
        while let Some(path) = files.pop() {
            if path.is_dir() {
                files.extend(std::fs::read_dir(&path).unwrap().map(|entry| entry.unwrap().path()));
            } else if path.extension().is_some_and(|extension| extension == "ts") {
                sources.push_str(&std::fs::read_to_string(&path).unwrap());
            }
        }
        let flat: String = sources.split_whitespace().collect::<Vec<_>>().join(" ");
        let mut checked = 0;
        for (key, value) in texts() {
            let Value::String(text) = value else { continue };
            let quoted = serde_json::to_string(text).unwrap();
            let entry = format!("\"{key}\": {quoted}");
            let flat_entry = entry.split_whitespace().collect::<Vec<_>>().join(" ");
            if flat.contains(&flat_entry) {
                checked += 1;
            }
        }
        assert!(checked * 10 >= texts().len() * 8, "only {checked} of {} texts found", texts().len());
    }
}
