//! The usage limits that count for a model: `usageGroupForModel` of `packages/contracts/src/agent-providers.ts`.

use serde_json::Value;

/// `modelWords(text)`.
fn model_words(text: &str) -> Vec<String> {
    let lower = text.to_lowercase();
    let words = lower.split(|letter: char| !(letter.is_ascii_lowercase() || letter.is_ascii_digit() || letter == '.'));
    words.filter(|word| !word.is_empty()).map(str::to_string).collect()
}

/// The models that a group of limits names.
pub fn models_of_group(group: &Value) -> impl Iterator<Item = &str> {
    group.get("models").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str)
}

/// `usageGroupForModel(groups, model)`: the group with the longest model name whose words are all in the model id.
pub fn group_for_model<'a>(groups: &'a [Value], model: &str) -> Option<&'a Value> {
    let asked = model_words(model);
    let mut best: Option<(&Value, usize)> = None;
    for group in groups {
        for listed in models_of_group(group) {
            let words = model_words(listed);
            if words.len() > best.map_or(0, |(_, length)| length) && words.iter().all(|word| asked.contains(word)) {
                best = Some((group, words.len()));
            }
        }
    }
    best.map(|(group, _)| group)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_longest_name_that_fits_the_model_wins() {
        let groups = [
            json!({ "name": "all", "models": ["Gemini"] }),
            json!({ "name": "pro", "models": ["Gemini 3 Pro", "Gemini 3.1 Pro"] }),
            json!({ "name": "none", "models": [] }),
        ];
        let name = |model: &str| group_for_model(&groups, model).map(|group| group["name"].clone());
        assert_eq!(name("gemini-3.1-pro-high"), Some(json!("pro")));
        assert_eq!(name("gemini-3-flash"), Some(json!("all")));
        assert_eq!(name("claude-opus"), None);
    }
}
