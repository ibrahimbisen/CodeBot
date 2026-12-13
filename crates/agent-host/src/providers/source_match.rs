//! `matchingSourceKeys(text)` of `packages/i18n/src/source-matcher.ts` over the host's English catalog
//! (`src/source_texts.json`): the keys whose text, with any placeholder values, is exactly `text`. The provider runtime
//! uses it to tell a readable message (one of the app's texts) from raw provider output.
use regex::Regex;
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::sync::OnceLock;

const PRODUCT_NAME: &str = "CodeBot";
/// The product name before the rename to CodeBot, which older hosts still send.
const FORMER_PRODUCT_NAME: &str = "OpenBot Code";
const BUCKET_LENGTH: usize = 4;

struct Template {
    key: String,
    pattern: Regex,
}

struct Matcher {
    by_prefix: HashMap<String, Vec<Template>>,
    unbucketed: Vec<Template>,
}

fn catalog() -> Map<String, Value> {
    serde_json::from_str(include_str!("../source_texts.json")).unwrap_or_default()
}

fn forms(message: &Value) -> Vec<String> {
    match message {
        Value::String(text) => vec![text.clone()],
        Value::Object(forms) => ["zero", "one", "two", "few", "many", "other"]
            .iter()
            .filter_map(|name| forms.get(*name).and_then(Value::as_str).map(str::to_owned))
            .collect(),
        _ => Vec::new(),
    }
}

fn product_pattern(escaped: &str) -> String {
    escaped
        .split(&regex::escape(PRODUCT_NAME))
        .collect::<Vec<_>>()
        .join(&format!("(?:{}|{})", regex::escape(PRODUCT_NAME), regex::escape(FORMER_PRODUCT_NAME)))
}

fn placeholder_pattern(name: &str) -> &'static str {
    match name {
        "count" => r"(-?[0-9]+(?:\.[0-9]+)?)",
        "reason" | "detail" => r"([\s\S]+?)",
        _ => r"([^\n]+?)",
    }
}

fn compile(key: &str, text: &str) -> Option<Template> {
    static PLACEHOLDER: OnceLock<Regex> = OnceLock::new();
    let placeholder = PLACEHOLDER.get_or_init(|| Regex::new(r"\{(\w+)\}").expect("placeholder pattern"));
    let mut pattern = String::from("^");
    let mut last = 0;
    for found in placeholder.captures_iter(text) {
        let whole = found.get(0)?;
        pattern.push_str(&product_pattern(&regex::escape(&text[last..whole.start()])));
        pattern.push_str(placeholder_pattern(&found[1]));
        last = whole.end();
    }
    pattern.push_str(&product_pattern(&regex::escape(&text[last..])));
    pattern.push('$');
    Some(Template { key: key.to_owned(), pattern: Regex::new(&pattern).ok()? })
}

fn utf16_prefix(text: &str, units: usize) -> String {
    let encoded: Vec<u16> = text.encode_utf16().take(units).collect();
    String::from_utf16_lossy(&encoded)
}

fn matcher() -> &'static Matcher {
    static MATCHER: OnceLock<Matcher> = OnceLock::new();
    MATCHER.get_or_init(|| {
        let mut by_prefix: HashMap<String, Vec<Template>> = HashMap::new();
        let mut unbucketed = Vec::new();
        for (key, message) in &catalog() {
            for text in forms(message) {
                let Some(template) = compile(key, &text) else { continue };
                let prefix = text.find('{').map_or(text.as_str(), |brace| &text[..brace]);
                if prefix.encode_utf16().count() < BUCKET_LENGTH {
                    unbucketed.push(template);
                    continue;
                }
                by_prefix.entry(utf16_prefix(prefix, BUCKET_LENGTH)).or_default().push(template);
            }
        }
        Matcher { by_prefix, unbucketed }
    })
}

/// `matchingSourceKeys(text)`.
pub fn matching_source_keys(text: &str) -> Vec<String> {
    let matcher = matcher();
    let renamed =
        text.strip_prefix(FORMER_PRODUCT_NAME).map_or_else(|| text.to_owned(), |rest| format!("{PRODUCT_NAME}{rest}"));
    let bucket = utf16_prefix(text, BUCKET_LENGTH);
    let renamed_bucket = utf16_prefix(&renamed, BUCKET_LENGTH);
    let mut candidates: Vec<&Template> =
        matcher.by_prefix.get(&bucket).map(|list| list.iter().collect()).unwrap_or_default();
    if renamed_bucket != bucket {
        candidates.extend(matcher.by_prefix.get(&renamed_bucket).into_iter().flatten());
    }
    candidates.extend(matcher.unbucketed.iter());
    candidates.into_iter().filter(|template| template.pattern.is_match(text)).map(|template| template.key.clone()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::texts::{Param, text_with};

    #[test]
    fn a_filled_text_matches_its_key_and_raw_output_matches_none() {
        let filled = text_with("error.provider.cliTimedOut", &[("provider", Param::Text("Codex"))]);
        assert!(matching_source_keys(&filled).contains(&"error.provider.cliTimedOut".to_string()));
        assert!(matching_source_keys("thread 'main' panicked at src/main.rs").is_empty());
    }
}
