//! Pure ACP configuration helpers, ported from `src/backend/acp-configuration.ts`:
//! model discovery from a session setup response, reasoning effort names, and the
//! "additional settings" snapshot. Conformance: `tests/acp_helpers.rs` against
//! `tests/fixtures/acp-helpers.cases.json` (recorded from the TS code).

use std::collections::HashSet;
use std::sync::OnceLock;

use regex::Regex;
use serde::Serialize;
use serde_json::{json, Map, Value};

/// `thought_level` is the only effort category unless a flavor lists more.
pub const EFFORT_CATEGORIES: &[&str] = &["thought_level"];
const DEFAULT_DESCRIPTION: &str = "Model discovered from ACP CLI through ACP.";
const REASONING_EFFORTS: [&str; 8] = ["none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra"];

/// One model offered by an ACP agent. Serialises like the TS `AcpModel`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpModel {
    pub id: String,
    pub name: String,
    pub description: String,
    pub default_reasoning_effort: String,
    pub supported_reasoning_efforts: Vec<String>,
    pub reasoning_effort_configurable: bool,
    /// Normalised effort name to the value the agent wants on the wire (insertion ordered).
    pub reasoning_effort_wire_values: Vec<(String, String)>,
    pub uses_model_reasoning_effort: Option<bool>,
}

pub fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}'
    )
}

pub fn js_trim(text: &str) -> &str {
    text.trim_matches(is_js_space)
}

/// `String.prototype.trimStart`.
pub fn js_trim_start(text: &str) -> &str {
    text.trim_start_matches(is_js_space)
}

fn str_of<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn is_reasoning_effort(value: &str) -> bool {
    REASONING_EFFORTS.contains(&value)
}

/// `normalizeEffort`: the app's effort name for an agent's value, or None.
pub fn normalize_effort(value: &str) -> Option<String> {
    let normalized = value.to_lowercase().replace('-', "_");
    if is_reasoning_effort(&normalized) {
        return Some(normalized);
    }
    match normalized.as_str() {
        "off" => Some("none".into()),
        "thinking" | "on" => Some("high".into()),
        "extra_high" | "very_high" => Some("xhigh".into()),
        _ => None,
    }
}

/// `reasoningEffortWireValues`: normalised name to the agent's own spelling, first spelling wins
/// unless a later one is the plain lower case name.
pub fn reasoning_effort_wire_values(values: &[String]) -> Vec<(String, String)> {
    let mut result: Vec<(String, String)> = Vec::new();
    for value in values {
        let Some(normalized) = normalize_effort(value) else { continue };
        match result.iter().position(|(key, _)| *key == normalized) {
            None => result.push((normalized, value.clone())),
            Some(at) => {
                let held = &result[at].1;
                if *held != normalized && value.to_lowercase() == normalized {
                    result[at].1 = value.clone();
                }
            }
        }
    }
    result
}

fn listed_effort(effort: &str, listed: impl Fn(&str) -> bool) -> Option<String> {
    if listed(effort) {
        return Some(effort.to_string());
    }
    if effort == "low" {
        return ["minimal", "none"].into_iter().find(|level| listed(level)).map(str::to_string);
    }
    None
}

/// `effortWireValue`: the agent's spelling for an app effort, falling back to minimal/none for low.
pub fn effort_wire_value(values: &[String], effort: &str) -> Option<String> {
    let wire = reasoning_effort_wire_values(values);
    let listed = listed_effort(effort, |level| wire.iter().any(|(key, _)| key == level))?;
    wire.into_iter().find(|(key, _)| *key == listed).map(|(_, value)| value)
}

struct Choice<'a> {
    value: &'a str,
    name: &'a str,
    description: Option<&'a str>,
}

fn choice(value: &Value) -> Choice<'_> {
    Choice {
        value: str_of(value, "value").unwrap_or(""),
        name: str_of(value, "name").unwrap_or(""),
        description: str_of(value, "description"),
    }
}

fn is_select(option: &Value) -> bool {
    str_of(option, "type") == Some("select")
}

/// Entries of a select option: groups are flattened (`(group name, choice)`).
fn select_choices(option: &Value) -> Vec<(Option<&str>, Choice<'_>)> {
    let Some(entries) = option.get("options").and_then(Value::as_array) else { return Vec::new() };
    let mut out = Vec::new();
    for entry in entries {
        if let Some(group) = entry.get("options").and_then(Value::as_array) {
            let name = str_of(entry, "name").unwrap_or("");
            out.extend(group.iter().map(|inner| (Some(name), choice(inner))));
        } else {
            out.push((None, choice(entry)));
        }
    }
    out
}

fn select_values(option: &Value) -> Vec<&str> {
    select_choices(option).into_iter().map(|(_, c)| c.value).collect()
}

fn category(option: &Value) -> Option<&str> {
    str_of(option, "category")
}

fn is_effort_option(option: &Value, categories: &[&str]) -> bool {
    if !is_select(option) {
        return false;
    }
    let Some(cat) = category(option) else { return false };
    if !categories.contains(&cat) {
        return false;
    }
    cat == "thought_level" || select_values(option).iter().all(|value| normalize_effort(value).is_some())
}

#[derive(Debug, Clone, PartialEq)]
pub struct Reasoning {
    pub default: String,
    pub supported: Vec<String>,
    pub configurable: bool,
    pub wire: Vec<(String, String)>,
}

pub fn reasoning_from_config(options: &[Value], categories: &[&str]) -> Reasoning {
    let thought = options.iter().find(|option| is_effort_option(option, categories));
    let raw: Vec<String> = match thought {
        Some(option) if is_select(option) => select_values(option).into_iter().map(str::to_string).collect(),
        _ => vec!["medium".to_string()],
    };
    let wire = reasoning_effort_wire_values(&raw);
    let supported: Vec<String> = wire.iter().map(|(key, _)| key.clone()).collect();
    let current = thought
        .filter(|option| is_select(option))
        .and_then(|option| str_of(option, "currentValue"))
        .and_then(normalize_effort)
        .unwrap_or_else(|| "medium".into());
    let default = if supported.contains(&current) {
        current
    } else {
        supported.first().cloned().unwrap_or_else(|| "medium".into())
    };
    let configurable = thought.is_some_and(is_select) && !supported.is_empty();
    Reasoning {
        default,
        configurable,
        wire: if wire.is_empty() { vec![("medium".into(), "medium".into())] } else { wire },
        supported: if supported.is_empty() { vec!["medium".into()] } else { supported },
    }
}

fn config_options(response: &Value) -> Vec<Value> {
    response.get("configOptions").and_then(Value::as_array).cloned().unwrap_or_default()
}

struct Listed {
    id: String,
    name: String,
    description: Option<String>,
    default_effort: Option<String>,
    supported: Option<Vec<String>>,
    wire: Option<Vec<(String, String)>>,
    uses_model_effort: Option<bool>,
}

fn non_blank(value: Option<&Value>) -> Option<String> {
    let text = js_trim(value?.as_str()?);
    (!text.is_empty()).then(|| text.to_string())
}

fn available_models(response: &Value) -> Vec<Listed> {
    let Some(list) = response.get("models").and_then(|m| m.get("availableModels")).and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for value in list {
        let Some(id) = non_blank(value.get("modelId")) else { continue };
        if !value.is_object() || !seen.insert(id.clone()) {
            continue;
        }
        let metadata = value.get("_meta").filter(|m| m.is_object());
        let values: Option<Vec<String>> = metadata.and_then(|m| m.get("reasoningEfforts")).and_then(Value::as_array).map(|efforts| {
            efforts
                .iter()
                .filter(|e| e.is_object())
                .filter_map(|e| e.get("value").and_then(Value::as_str).map(str::to_string))
                .collect()
        });
        let wire = values.as_deref().map(reasoning_effort_wire_values);
        let supported: Option<Vec<String>> = wire.as_ref().map(|w| w.iter().map(|(k, _)| k.clone()).collect());
        let supports_flag = metadata.and_then(|m| m.get("supportsReasoningEffort")).and_then(Value::as_bool);
        let uses = if supports_flag == Some(false) {
            Some(false)
        } else if supports_flag == Some(true) || supported.as_ref().is_some_and(|s| !s.is_empty()) {
            Some(true)
        } else {
            None
        };
        out.push(Listed {
            name: non_blank(value.get("name")).unwrap_or_else(|| id.clone()),
            description: non_blank(value.get("description")),
            default_effort: metadata.and_then(|m| str_of(m, "reasoningEffort")).and_then(normalize_effort),
            supported: if supports_flag == Some(false) {
                Some(vec!["medium".into()])
            } else {
                supported.filter(|s| !s.is_empty())
            },
            wire,
            uses_model_effort: uses,
            id,
        });
    }
    out
}

fn model_selects(response: &Value) -> Vec<Value> {
    config_options(response)
        .into_iter()
        .filter(|option| category(option) == Some("model") && is_select(option))
        .collect()
}

/// A single model config option whose values are not just the listed models
/// (for example "provider/model" ids): then the config option is the source of truth.
fn grouped_model_option(response: &Value) -> Option<Value> {
    let options = model_selects(response);
    let listed = available_models(response);
    if options.len() != 1 || listed.is_empty() {
        return None;
    }
    if listed.iter().any(|m| m.supported.is_some() || m.uses_model_effort.is_some()) {
        return None;
    }
    let values: HashSet<&str> = select_values(&options[0]).into_iter().collect();
    let ids: HashSet<&str> = listed.iter().map(|m| m.id.as_str()).collect();
    if values.len() == ids.len() && values.iter().all(|v| ids.contains(v)) {
        None
    } else {
        Some(options[0].clone())
    }
}

fn models_from_config(options: &[Value], categories: &[&str]) -> Vec<AcpModel> {
    let Some(model) = options.iter().find(|o| category(o) == Some("model") && is_select(o)) else {
        return Vec::new();
    };
    let reasoning = reasoning_from_config(options, categories);
    select_choices(model)
        .into_iter()
        .map(|(_, c)| AcpModel {
            id: c.value.to_string(),
            name: c.name.to_string(),
            description: c.description.unwrap_or(DEFAULT_DESCRIPTION).to_string(),
            default_reasoning_effort: reasoning.default.clone(),
            supported_reasoning_efforts: reasoning.supported.clone(),
            reasoning_effort_configurable: reasoning.configurable,
            reasoning_effort_wire_values: reasoning.wire.clone(),
            uses_model_reasoning_effort: None,
        })
        .collect()
}

/// `modelsFromSessionSetup`: models from a `session/new|load|resume` response.
pub fn models_from_session_setup(response: &Value, categories: &[&str]) -> Vec<AcpModel> {
    let options = config_options(response);
    let discovered = available_models(response);
    if discovered.is_empty() || grouped_model_option(response).is_some() {
        return models_from_config(&options, categories);
    }
    let config = reasoning_from_config(&options, categories);
    discovered
        .into_iter()
        .map(|model| {
            let supported = model.supported.clone().unwrap_or_else(|| config.supported.clone());
            let default = match &model.default_effort {
                Some(d) if supported.contains(d) => d.clone(),
                _ if supported.contains(&config.default) => config.default.clone(),
                _ => supported.first().cloned().unwrap_or_else(|| "medium".into()),
            };
            AcpModel {
                description: model.description.clone().unwrap_or_else(|| DEFAULT_DESCRIPTION.into()),
                default_reasoning_effort: default,
                reasoning_effort_configurable: model
                    .uses_model_effort
                    .unwrap_or(if model.supported.is_some() { true } else { config.configurable }),
                reasoning_effort_wire_values: match &model.wire {
                    Some(wire) if !wire.is_empty() => wire.clone(),
                    _ => config.wire.clone(),
                },
                uses_model_reasoning_effort: model.uses_model_effort,
                supported_reasoning_efforts: supported,
                id: model.id,
                name: model.name,
            }
        })
        .collect()
}

/// `currentModelFromSessionSetup`: the model the session runs now.
pub fn current_model_from_session_setup(response: &Value) -> Option<String> {
    if let Some(option) = grouped_model_option(response)
        && let Some(current) = str_of(&option, "currentValue")
    {
        return Some(current.to_string());
    }
    non_blank(response.get("models").and_then(|m| m.get("currentModelId")))
}

fn restricted(text: &str) -> bool {
    static CAMEL: OnceLock<Regex> = OnceLock::new();
    static WORDS: OnceLock<Regex> = OnceLock::new();
    let camel = CAMEL.get_or_init(|| Regex::new("([a-z])([A-Z])").expect("regex"));
    let words = WORDS.get_or_init(|| {
        Regex::new(r"(?i)(?:permission|approv|access|sandbox|security|credential|password|secret|token|api.?key|auth|bypass|unrestricted|yolo|trust|auto.?execut|allow.?all|(?-u:\b)mode(?-u:\b))")
            .expect("regex")
    });
    let spaced = camel.replace_all(text, "$1 $2").replace(['_', '-'], " ");
    words.is_match(&spaced)
}

fn is_additional_setting(option: &Value, categories: &[&str]) -> bool {
    if is_effort_option(option, categories) {
        return false;
    }
    let cat = category(option).map(str::to_lowercase);
    let id = str_of(option, "id").unwrap_or("").to_lowercase();
    for value in [cat.as_deref(), Some(id.as_str())].into_iter().flatten() {
        if matches!(value, "model" | "thought_level" | "mode") {
            return false;
        }
    }
    let text = format!(
        "{} {} {} {}",
        str_of(option, "id").unwrap_or(""),
        str_of(option, "name").unwrap_or(""),
        str_of(option, "description").unwrap_or(""),
        cat.as_deref().unwrap_or("")
    );
    if restricted(&text) {
        return false;
    }
    if !is_select(option) {
        return true;
    }
    let Some(entries) = option.get("options").and_then(Value::as_array) else { return true };
    !entries.iter().any(|entry| {
        let check = |c: &Choice| restricted(&format!("{} {} {}", c.value, c.name, c.description.unwrap_or("")));
        if let Some(group) = entry.get("options").and_then(Value::as_array) {
            restricted(str_of(entry, "name").unwrap_or("")) || group.iter().any(|inner| check(&choice(inner)))
        } else {
            check(&choice(entry))
        }
    })
}

/// `sessionSettingsSnapshot`: the settings the UI may show besides model, effort and mode.
pub fn session_settings_snapshot(options: &[Value], categories: &[&str]) -> Value {
    let rows: Vec<Value> = options
        .iter()
        .filter(|option| is_additional_setting(option, categories))
        .map(|option| {
            let mut row = Map::new();
            for key in ["id", "name"] {
                row.insert(key.into(), option.get(key).cloned().unwrap_or(Value::Null));
            }
            for key in ["description", "category"] {
                if let Some(v) = option.get(key).filter(|v| !v.is_null()) {
                    row.insert(key.into(), v.clone());
                }
            }
            let current = option.get("currentValue").cloned().unwrap_or(Value::Null);
            row.insert("currentValue".into(), current);
            if is_select(option) {
                row.insert("type".into(), json!("select"));
                let choices: Vec<Value> = select_choices(option)
                    .into_iter()
                    .map(|(group, c)| {
                        let mut entry = Map::new();
                        entry.insert("value".into(), json!(c.value));
                        entry.insert("name".into(), json!(c.name));
                        if let Some(d) = c.description {
                            entry.insert("description".into(), json!(d));
                        }
                        if let Some(g) = group {
                            entry.insert("group".into(), json!(g));
                        }
                        Value::Object(entry)
                    })
                    .collect();
                row.insert("options".into(), Value::Array(choices));
            } else {
                row.insert("type".into(), json!("boolean"));
            }
            Value::Object(row)
        })
        .collect();
    json!({ "options": rows })
}

/// How `session/new` setup answers need the model sweep (`modelReasoningEfforts` in TS): every model is
/// selected in turn on the probe session to read the effort options the agent offers for it.
#[derive(Debug, Clone, PartialEq)]
pub struct SweepPlan {
    /// The model config option to set.
    pub option_id: String,
    /// The value to restore afterwards.
    pub opening: String,
    /// Models are listed, but the agent offers no effort names for them.
    pub without_efforts: bool,
}

fn lists_models_without_efforts(response: &Value, option: &Value) -> bool {
    let listed = available_models(response);
    if listed.iter().any(|m| m.supported.is_some() || m.uses_model_effort.is_some()) {
        return false;
    }
    if config_options(response).iter().any(|o| category(o) == Some("thought_level") && is_select(o)) {
        return false;
    }
    let values: HashSet<&str> = select_values(option).into_iter().collect();
    listed.iter().all(|m| values.contains(m.id.as_str()))
}

/// `Some(plan)` when the probe `response` needs the sweep, `None` when `models_from_session_setup` is final.
pub fn sweep_plan(response: &Value, process_wide_model: bool) -> Option<SweepPlan> {
    let selects = config_options(response);
    let option = selects.iter().find(|o| category(o) == Some("model") && is_select(o))?;
    let grouped = grouped_model_option(response).is_some();
    let listed = !available_models(response).is_empty() && !grouped;
    let without_efforts = listed && !process_wide_model && lists_models_without_efforts(response, option);
    if listed && !without_efforts {
        return None;
    }
    let current = str_of(option, "currentValue").unwrap_or("");
    let listed_current = non_blank(response.get("models").and_then(|m| m.get("currentModelId")));
    let opening = if grouped { listed_current.unwrap_or_else(|| current.to_string()) } else { current.to_string() };
    Some(SweepPlan { option_id: str_of(option, "id").unwrap_or("").to_string(), opening, without_efforts })
}

/// `{...model, ...efforts}` for a model whose sweep answer (or an earlier answer) is `efforts`.
pub fn model_with_efforts(model: &AcpModel, efforts: Option<&Reasoning>, without_efforts: bool) -> AcpModel {
    let mut out = model.clone();
    match efforts {
        Some(r) => {
            out.default_reasoning_effort = r.default.clone();
            out.supported_reasoning_efforts = r.supported.clone();
            out.reasoning_effort_configurable = r.configurable;
            out.reasoning_effort_wire_values = r.wire.clone();
        }
        None if without_efforts => {}
        None => out.reasoning_effort_configurable = true,
    }
    out
}

/// The `configOptions` of a `session/set_config_option` answer.
pub fn answer_config_options(response: &Value) -> Vec<Value> {
    config_options(response)
}

/// `isEffortOption` for the facade's config writes.
pub fn is_effort_option_pub(option: &Value, categories: &[&str]) -> bool {
    is_effort_option(option, categories)
}

/// `listedEffort`.
pub fn listed_effort_pub(effort: &str, listed: impl Fn(&str) -> bool) -> Option<String> {
    listed_effort(effort, listed)
}

/// Values of a select option (groups flattened).
pub fn select_values_pub(option: &Value) -> Vec<&str> {
    select_values(option)
}

/// `isReasoningEffort`.
pub fn is_reasoning_effort_pub(value: &str) -> bool {
    is_reasoning_effort(value)
}
