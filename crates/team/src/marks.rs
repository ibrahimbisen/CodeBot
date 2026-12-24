//! The features that the v7 and v8 adapters put back on the projected (frozen) shapes: `history-extent-v1.ts`,
//! `ui-blocks-v1.ts` (+ `normalizeConversationUiBlock` of `ui-blocks.ts`), `subagents-v1.ts`,
//! `prompt-multi-select-v1.ts`, `video-generation-v1.ts`, `memory-changes-v1.ts`, `usage-tertiary-v1.ts`,
//! `usage-groups-v1.ts`, `usage-read-failed-v1.ts`, `agent-pending-runtime-v1.ts`, `queue-hold-v1.ts`.

use std::sync::OnceLock;

use regex::Regex;
use serde_json::Value;

use crate::ipc::*;
use crate::js::{is_safe_integer, stringify, utf16_len};
use crate::jsdate;
use crate::wire::js_space;

fn failed<T>() -> Result<T, ()> {
    Err(())
}

fn parse(text: &str) -> Value {
    serde_json::from_str(text).expect("JSON.stringify output")
}

fn set(map: &mut Obj, key: &str, value: Value) {
    map.insert(key.into(), value);
}

/// `JS ===` for the values that matter here (identifiers and numbers).
fn same(left: Option<&Value>, right: Option<&Value>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(Value::String(a)), Some(Value::String(b))) => a == b,
        (Some(Value::Bool(a)), Some(Value::Bool(b))) => a == b,
        (Some(Value::Null), Some(Value::Null)) => true,
        (Some(Value::Number(_)), Some(Value::Number(_))) => num(left) == num(right),
        _ => false,
    }
}

// ---- messages of a conversation -----------------------------------------------------------------------------------

fn from_messages(source: &Obj) -> Vec<&Value> {
    source.get("messages").and_then(Value::as_array).map(|m| m.iter().collect()).unwrap_or_default()
}

fn from_references(source: &Obj) -> Vec<&Value> {
    source.get("references").and_then(Value::as_object).map(|r| r.values().collect()).unwrap_or_default()
}

/// Applies `transform` to the `messages` and `references` of a projected conversation.
fn map_messages(projected: &Obj, mut transform: impl FnMut(&Value) -> Value) -> Value {
    let mut result = projected.clone();
    if let Some(Value::Array(messages)) = result.get("messages") {
        let mapped = messages.iter().map(&mut transform).collect();
        result.insert("messages".into(), Value::Array(mapped));
    }
    if let Some(Value::Object(references)) = result.get("references") {
        let mapped: Obj = references.iter().map(|(id, message)| (id.clone(), transform(message))).collect();
        result.insert("references".into(), Value::Object(mapped));
    }
    Value::Object(result)
}

fn put_by_id(projected: &Obj, key: &str, values: &[(String, Value)]) -> Value {
    map_messages(projected, |message| {
        let Some(fields) = message.as_object() else { return message.clone() };
        let Some(id) = fields.get("id").and_then(Value::as_str) else { return message.clone() };
        let Some((_, value)) = values.iter().find(|(known, _)| known == id) else { return message.clone() };
        let mut copy = fields.clone();
        copy.insert(key.into(), value.clone());
        Value::Object(copy)
    })
}

/// The shared shape of `withConversationUiBlocks`, `withConversationSubagents`, `withConversationVideoGeneration` and
/// `withConversationMemoryChanges`: newest messages first, a size budget, the first candidate of an id wins.
fn with_budgeted(projected: &Value, source: &Value, key: &str, budget: usize, extract: impl Fn(&Value) -> Res<Value>) -> Res {
    let (Some(projected_map), Some(source_map)) = (projected.as_object(), source.as_object()) else { return Ok(projected.clone()) };
    let mut ordered: Vec<&Value> = from_messages(source_map);
    ordered.reverse();
    ordered.extend(from_references(source_map));
    let mut candidates: Vec<(String, Value, usize)> = Vec::new();
    for message in ordered {
        let Some(fields) = message.as_object() else { continue };
        if fields.get(key).is_none() {
            continue;
        }
        let json = stringify(&extract(&fields[key])?);
        if let Some(id) = fields.get("id").and_then(Value::as_str) {
            candidates.push((id.to_string(), parse(&json), utf16_len(&json)));
        }
    }
    if candidates.is_empty() {
        return Ok(projected.clone());
    }
    let mut values: Vec<(String, Value)> = Vec::new();
    let mut used = 0;
    for (id, value, size) in candidates {
        if values.iter().any(|(known, _)| *known == id) || used + size > budget {
            continue;
        }
        values.push((id, value));
        used += size;
    }
    Ok(put_by_id(projected_map, key, &values))
}

// ---- history-extent-v1.ts ---------------------------------------------------------------------------------------------

/// `isHistoryExtentRoute`.
pub fn is_history_extent_route(method: &str, path: &str) -> bool {
    static CONVERSATION: OnceLock<Regex> = OnceLock::new();
    static DIRECT: OnceLock<Regex> = OnceLock::new();
    if method != "GET" {
        return false;
    }
    let name = crate::v1_http::pathname(path);
    CONVERSATION.get_or_init(|| Regex::new(r"^/v1/agents/[^/]+/conversation-page$").expect("static")).is_match(&name)
        || DIRECT.get_or_init(|| Regex::new(r"^/v1/direct/conversations/[^/]+/page$").expect("static")).is_match(&name)
}

/// `withPageHistoryExtent`.
pub fn with_page_history_extent(projected: &Value, source: &Value) -> Res {
    let Some(page_info) = projected.get("pageInfo").and_then(Value::as_object) else { return Ok(projected.clone()) };
    let (Some(projected_map), Some(source_map)) = (projected.as_object(), source.as_object()) else { return Ok(projected.clone()) };
    let mut extent = Obj::new();
    if let Some(info) = source_map.get("pageInfo").and_then(Value::as_object) {
        let count = info.get("olderCount");
        if count.is_some() && !num(count).is_some_and(|n| is_safe_integer(n) && n >= 0.0) {
            return err("Invalid history olderCount.");
        }
        let at = info.get("oldestAt");
        if at.is_some() && !bounded(at, 64) {
            return err("Invalid history oldestAt.");
        }
        if let Some(count) = count {
            set(&mut extent, "olderCount", count.clone());
        }
        if let Some(at) = at {
            set(&mut extent, "oldestAt", at.clone());
        }
    }
    if extent.is_empty() {
        return Ok(projected.clone());
    }
    let mut info = page_info.clone();
    info.extend(extent);
    let mut result = projected_map.clone();
    result.insert("pageInfo".into(), Value::Object(info));
    Ok(Value::Object(result))
}

// ---- ui-blocks.ts: normalizeConversationUiBlock -----------------------------------------------------------------------------

type Ok2<T> = Result<T, ()>;

fn ui_id(value: Option<&Value>) -> bool {
    static P: OnceLock<Regex> = OnceLock::new();
    let re = P.get_or_init(|| Regex::new(r"^[A-Za-z0-9_.:-]{1,64}$").expect("static"));
    string(value).is_some_and(|s| re.is_match(s) && !s.starts_with('_') && !["botId", "recipientBotId", "recipientBotIds", "senderBotId"].contains(&s))
}

fn read_record(value: Option<&Value>) -> Ok2<&Obj> {
    rec(value).ok_or(())
}

fn read_string(value: Option<&Value>, max: usize, non_blank: bool) -> Ok2<Value> {
    if bounded(value, max) && (!non_blank || string(value).is_some_and(has_text)) { Ok(value.cloned().unwrap_or_default()) } else { failed() }
}

fn read_optional_string(map: &Obj, key: &str, max: usize) -> Ok2<Option<Value>> {
    map.get(key).map(|v| read_string(Some(v), max, true)).transpose()
}

fn read_id(value: Option<&Value>) -> Ok2<Value> {
    if ui_id(value) { Ok(value.cloned().unwrap_or_default()) } else { failed() }
}

fn read_optional_bool(map: &Obj, key: &str) -> Ok2<Option<Value>> {
    match map.get(key) {
        None => Ok(None),
        Some(v @ Value::Bool(_)) => Ok(Some(v.clone())),
        Some(_) => failed(),
    }
}

fn read_array(value: Option<&Value>, max: usize, min: usize) -> Ok2<&Vec<Value>> {
    match value {
        Some(Value::Array(items)) if items.len() >= min && items.len() <= max => Ok(items),
        _ => failed(),
    }
}

fn read_one_of(values: &[&str], value: Option<&Value>) -> Ok2<Value> {
    if one_of(values, value) { Ok(value.cloned().unwrap_or_default()) } else { failed() }
}

fn check(condition: bool) -> Ok2<()> {
    if condition { Ok(()) } else { failed() }
}

fn unique(values: &[String]) -> bool {
    values.iter().enumerate().all(|(i, v)| !values[..i].contains(v))
}

fn lowered(value: &Value) -> String {
    js_trim(value.as_str().unwrap_or("")).to_lowercase()
}

fn text_of(value: &Value) -> String {
    value.as_str().unwrap_or("").to_string()
}

fn read_action(value: &Value) -> Ok2<Value> {
    let record = read_record(Some(value))?;
    let mut action = Obj::new();
    set(&mut action, "id", read_id(record.get("id"))?);
    set(&mut action, "label", read_string(record.get("label"), 120, true)?);
    if let Some(style) = record.get("style") {
        set(&mut action, "style", read_one_of(&["primary", "secondary", "ghost", "danger"], Some(style))?);
    }
    if let Some(confirm) = read_optional_bool(record, "confirm")? {
        set(&mut action, "confirm", confirm);
    }
    Ok(Value::Object(action))
}

fn read_actions(value: Option<&Value>, min: usize) -> Ok2<Vec<Value>> {
    let actions = read_array(value, 4, min)?.iter().map(read_action).collect::<Ok2<Vec<_>>>()?;
    check(unique(&actions.iter().map(|a| text_of(&a["id"])).collect::<Vec<_>>()))?;
    Ok(actions)
}

fn read_option(value: &Value) -> Ok2<Obj> {
    let record = read_record(Some(value))?;
    let mut option = Obj::new();
    set(&mut option, "id", read_id(record.get("id"))?);
    set(&mut option, "label", read_string(record.get("label"), 120, true)?);
    Ok(option)
}

fn check_unique_options(options: &[Obj]) -> Ok2<()> {
    check(unique(&options.iter().map(|o| text_of(&o["id"])).collect::<Vec<_>>()))?;
    check(unique(&options.iter().map(|o| lowered(&o["label"])).collect::<Vec<_>>()))
}

fn read_string_options(value: Option<&Value>, max: usize) -> Ok2<Vec<Value>> {
    let options = read_array(value, max, 1)?.iter().map(|o| read_string(Some(o), 120, true)).collect::<Ok2<Vec<_>>>()?;
    check(unique(&options.iter().map(lowered).collect::<Vec<_>>()))?;
    Ok(options)
}

fn read_confirm_field(value: &Value) -> Ok2<Value> {
    let record = read_record(Some(value))?;
    let label = read_string(record.get("label"), 120, true)?;
    let mut field = Obj::new();
    set(&mut field, "label", label);
    if let Some(select) = record.get("select") {
        let select = read_id(Some(select))?;
        check(select.as_str() != Some("action"))?;
        set(&mut field, "select", select);
        set(&mut field, "options", Value::Array(read_string_options(record.get("options"), 50)?));
    } else {
        set(&mut field, "value", read_string(record.get("value"), 2_000, false)?);
    }
    Ok(Value::Object(field))
}

fn read_confirm(record: &Obj) -> Ok2<Obj> {
    let mut block = Obj::new();
    set(&mut block, "type", Value::String("confirm".into()));
    set(&mut block, "title", read_string(record.get("title"), 200, true)?);
    let actions = read_actions(record.get("actions"), 1)?;
    set(&mut block, "actions", Value::Array(actions.clone()));
    if let Some(danger) = read_optional_bool(record, "danger")? {
        set(&mut block, "danger", danger);
    }
    if let Some(hold) = record.get("confirmHold") {
        let n = num(Some(hold)).filter(|n| n.is_finite() && (400.0..=3_000.0).contains(n) && n.fract() == 0.0);
        check(n.is_some())?;
        set(&mut block, "confirmHold", hold.clone());
    }
    if let Some(fields) = record.get("fields") {
        let fields = read_array(Some(fields), 8, 0)?.iter().map(read_confirm_field).collect::<Ok2<Vec<_>>>()?;
        check(unique(&fields.iter().filter_map(|f| f.get("select").map(text_of)).collect::<Vec<_>>()))?;
        set(&mut block, "fields", Value::Array(fields));
    }
    if let Some(preview) = read_optional_string(record, "preview", 8_000)? {
        set(&mut block, "preview", preview);
    }
    check(unique(&actions.iter().map(|a| lowered(&a["label"])).collect::<Vec<_>>()))?;
    Ok(block)
}

fn read_quick_replies(record: &Obj) -> Ok2<Obj> {
    let options = read_array(record.get("options"), 8, 1)?.iter().map(read_option).collect::<Ok2<Vec<_>>>()?;
    check_unique_options(&options)?;
    let mut block = Obj::new();
    set(&mut block, "type", Value::String("quick_replies".into()));
    set(&mut block, "options", Value::Array(options.into_iter().map(Value::Object).collect()));
    if let Some(title) = read_optional_string(record, "title", 200)? {
        set(&mut block, "title", title);
    }
    if let Some(allow) = read_optional_bool(record, "allowText")? {
        set(&mut block, "allowText", allow);
    }
    Ok(block)
}

fn read_choice(record: &Obj) -> Ok2<Obj> {
    let mut options = Vec::new();
    for item in read_array(record.get("options"), 20, 1)? {
        let item_record = read_record(Some(item))?;
        let mut option = read_option(item)?;
        if let Some(meta) = read_optional_string(item_record, "meta", 60)? {
            set(&mut option, "meta", meta);
        }
        if let Some(selected) = read_optional_bool(item_record, "selected")? {
            set(&mut option, "selected", selected);
        }
        options.push(option);
    }
    check_unique_options(&options)?;
    let mut block = Obj::new();
    set(&mut block, "type", Value::String("choice".into()));
    set(&mut block, "title", read_string(record.get("title"), 200, true)?);
    let selected = options.iter().filter(|o| o.get("selected") == Some(&Value::Bool(true))).count();
    set(&mut block, "options", Value::Array(options.into_iter().map(Value::Object).collect()));
    let multiple = read_optional_bool(record, "multiple")?;
    if let Some(multiple) = &multiple {
        set(&mut block, "multiple", multiple.clone());
    }
    check(multiple == Some(Value::Bool(true)) || selected <= 1)?;
    if let Some(submit) = read_optional_string(record, "submit", 120)? {
        set(&mut block, "submit", submit);
    }
    Ok(block)
}

/// `isUiDate`.
fn is_ui_date(value: Option<&Value>) -> bool {
    let Some(text) = string(value) else { return false };
    let b = text.as_bytes();
    if !(b.len() == 10 && b.iter().enumerate().all(|(i, c)| if i == 4 || i == 7 { *c == b'-' } else { c.is_ascii_digit() })) {
        return false;
    }
    jsdate::parse(&format!("{text}T00:00:00Z")).is_some_and(|ms| iso_day(ms) == text)
}

fn iso_day(ms: f64) -> String {
    let days = (ms / 86_400_000.0).floor() as i64;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

fn read_form_field(value: &Value) -> Ok2<Value> {
    let record = read_record(Some(value))?;
    let id = read_id(record.get("id"))?;
    let kind = read_one_of(&["text", "textarea", "select", "segmented", "date"], record.get("kind"))?;
    let required = read_optional_bool(record, "required")?;
    let mut field = Obj::new();
    set(&mut field, "id", id);
    set(&mut field, "kind", kind.clone());
    match kind.as_str().unwrap_or("") {
        name @ ("select" | "segmented") => {
            let options = read_string_options(record.get("options"), if name == "select" { 50 } else { 6 })?;
            set(&mut field, "options", Value::Array(options.clone()));
            if let Some(label) = read_optional_string(record, "label", 120)? {
                set(&mut field, "label", label);
            }
            if let Some(value) = record.get("value") {
                check(options.iter().any(|o| o == value))?;
                set(&mut field, "value", value.clone());
            }
        }
        "date" => {
            set(&mut field, "label", read_string(record.get("label"), 120, true)?);
            if let Some(value) = record.get("value") {
                check(is_ui_date(Some(value)))?;
                set(&mut field, "value", value.clone());
            }
        }
        name => {
            set(&mut field, "label", read_string(record.get("label"), 120, true)?);
            if let Some(placeholder) = read_optional_string(record, "placeholder", 120)? {
                set(&mut field, "placeholder", placeholder);
            }
            if let Some(value) = record.get("value") {
                set(&mut field, "value", read_string(Some(value), 8_000, false)?);
            }
            let secret = read_optional_bool(record, "secret")?;
            if secret == Some(Value::Bool(true)) {
                check(name == "text" && field.get("value").is_none())?;
            }
            if let Some(secret) = secret {
                set(&mut field, "secret", secret);
            }
        }
    }
    if let Some(required) = required {
        set(&mut field, "required", required);
    }
    Ok(Value::Object(field))
}

fn read_form(record: &Obj) -> Ok2<Obj> {
    let fields = read_array(record.get("fields"), 20, 1)?.iter().map(read_form_field).collect::<Ok2<Vec<_>>>()?;
    check(unique(&fields.iter().map(|f| text_of(&f["id"])).collect::<Vec<_>>()))?;
    let mut block = Obj::new();
    set(&mut block, "type", Value::String("form".into()));
    set(&mut block, "title", read_string(record.get("title"), 200, true)?);
    set(&mut block, "fields", Value::Array(fields));
    if let Some(submit) = read_optional_string(record, "submit", 120)? {
        set(&mut block, "submit", submit);
    }
    Ok(block)
}

fn json_length(value: &Value) -> usize {
    utf16_len(&stringify(value))
}

fn read_spec(value: Option<&Value>) -> Ok2<Obj> {
    check(value.is_some_and(|v| json_length(v) <= 64_000))?;
    let record = read_record(value)?;
    match string(Some(&read_one_of(&["confirm", "quick_replies", "choice", "form"], record.get("type"))?)).unwrap_or("") {
        "confirm" => read_confirm(record),
        "quick_replies" => read_quick_replies(record),
        "choice" => read_choice(record),
        _ => read_form(record),
    }
}

fn spec_type(spec: &Obj) -> &str {
    spec.get("type").and_then(Value::as_str).unwrap_or("")
}

fn spec_actions(spec: &Obj) -> Vec<Value> {
    if spec_type(spec) == "confirm" { spec["actions"].as_array().cloned().unwrap_or_default() } else { Vec::new() }
}

fn read_values(value: Option<&Value>, max: usize) -> Ok2<Vec<(&String, &Value)>> {
    let map = read_record(value)?;
    check(map.len() <= max)?;
    for key in map.keys() {
        check(ui_id(Some(&Value::String(key.clone()))))?;
    }
    Ok(map.iter().collect())
}

fn is_secret_field(field: &Value) -> bool {
    field.get("kind").and_then(Value::as_str) == Some("text") && field.get("secret") == Some(&Value::Bool(true))
}

fn read_response_values(spec: &Obj, record: &Obj, action_id: &str, stored: bool) -> Ok2<Option<Value>> {
    if action_id == "_text" {
        check(record.get("values").is_none())?;
        return Ok(None);
    }
    match spec_type(spec) {
        "confirm" => {
            let Some(values) = record.get("values") else { return Ok(None) };
            let selects: Vec<(String, Vec<Value>)> = spec
                .get("fields")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|f| f.get("select").is_some())
                .map(|f| (text_of(&f["select"]), f["options"].as_array().cloned().unwrap_or_default()))
                .collect();
            let mut out = Obj::new();
            for (key, entry) in read_values(Some(values), selects.len())? {
                let options = selects.iter().find(|(known, _)| known == key).map(|(_, o)| o);
                check(options.is_some_and(|o| o.iter().any(|v| v == entry)))?;
                out.insert(key.clone(), entry.clone());
            }
            Ok(Some(Value::Object(out)))
        }
        "choice" => {
            let raw = read_values(record.get("values"), 1)?;
            let selected = raw.iter().find(|(k, _)| k.as_str() == "selected").map(|(_, v)| *v);
            let ids: Vec<Value> = spec["options"].as_array().into_iter().flatten().map(|o| o["id"].clone()).collect();
            let multiple = spec.get("multiple") == Some(&Value::Bool(true));
            let chosen = read_array(selected, if multiple { ids.len() } else { 1 }, 1)?;
            for id in chosen {
                check(ids.contains(id))?;
            }
            check(unique(&chosen.iter().map(stringify).collect::<Vec<_>>()))?;
            let mut out = Obj::new();
            out.insert("selected".into(), Value::Array(chosen.clone()));
            Ok(Some(Value::Object(out)))
        }
        "form" => {
            let fields = spec["fields"].as_array().cloned().unwrap_or_default();
            let raw: Vec<(&String, &Value)> = match record.get("values") {
                None => Vec::new(),
                values => read_values(values, fields.len())?,
            };
            for (key, _) in &raw {
                check(fields.iter().any(|f| f["id"].as_str() == Some(key.as_str())))?;
            }
            let mut out = Obj::new();
            for field in &fields {
                let id = text_of(&field["id"]);
                let secret = is_secret_field(field);
                let entry = if stored && secret { None } else { raw.iter().find(|(k, _)| **k == id).map(|(_, v)| *v) };
                if entry.is_none() || entry == Some(&Value::String(String::new())) {
                    check(field.get("required") != Some(&Value::Bool(true)) || (stored && secret))?;
                    if entry.is_some() {
                        out.insert(id, Value::String(String::new()));
                    }
                    continue;
                }
                let entry = entry.expect("checked");
                match field["kind"].as_str().unwrap_or("") {
                    "select" | "segmented" => {
                        check(field["options"].as_array().is_some_and(|o| o.contains(entry)))?;
                        out.insert(id, entry.clone());
                    }
                    "date" => {
                        check(is_ui_date(Some(entry)))?;
                        out.insert(id, entry.clone());
                    }
                    _ => {
                        out.insert(id, read_string(Some(entry), 8_000, false)?);
                    }
                }
            }
            Ok(Some(Value::Object(out)))
        }
        _ => {
            check(record.get("values").is_none())?;
            Ok(None)
        }
    }
}

fn read_response(spec: &Obj, value: Option<&Value>, stored: bool) -> Ok2<Value> {
    check(value.is_some_and(|v| json_length(v) <= 16_000))?;
    let record = read_record(value)?;
    check(matches!(record.get("actionId"), Some(Value::String(_))))?;
    let action_id = text_of(&record["actionId"]);
    // checkActionId
    if action_id != "_text" {
        match spec_type(spec) {
            "quick_replies" => check(spec["options"].as_array().is_some_and(|o| o.iter().any(|o| o["id"].as_str() == Some(&action_id))))?,
            "choice" | "form" => check(action_id == "submit")?,
            _ => check(spec_actions(spec).iter().any(|a| a["id"].as_str() == Some(&action_id)))?,
        }
    }
    let mut response = Obj::new();
    set(&mut response, "actionId", record["actionId"].clone());
    if let Some(values) = read_response_values(spec, record, &action_id, stored)? {
        set(&mut response, "values", values);
    }
    if action_id == "_text" {
        set(&mut response, "text", read_string(record.get("text"), 8_000, true)?);
    } else {
        check(record.get("text").is_none())?;
    }
    Ok(Value::Object(response))
}

fn read_sender(value: &Value) -> Ok2<Value> {
    let record = read_record(Some(value))?;
    check(ident(record.get("id")) && bounded(record.get("name"), 120))?;
    let mut out = Obj::new();
    set(&mut out, "id", record["id"].clone());
    set(&mut out, "name", record["name"].clone());
    Ok(Value::Object(out))
}

fn read_auto_answer(spec: &Obj, value: &Value) -> Ok2<Value> {
    let record = read_record(Some(value))?;
    let action_id = read_id(record.get("actionId"))?;
    check(spec_actions(spec).iter().any(|a| a["id"] == action_id))?;
    let at = read_string(record.get("at"), 160, true)?;
    check(jsdate::parse(at.as_str().unwrap_or("")).is_some_and(f64::is_finite))?;
    let mut out = Obj::new();
    set(&mut out, "actionId", action_id);
    set(&mut out, "at", at);
    if let Some(done) = read_optional_bool(record, "done")? {
        set(&mut out, "done", done);
    }
    Ok(Value::Object(out))
}

fn read_state(spec: &Obj, value: Option<&Value>) -> Ok2<Obj> {
    let record = read_record(value)?;
    let mut state = Obj::new();
    set(&mut state, "status", read_one_of(&["pending", "answered", "expired", "closed"], record.get("status"))?);
    if let Some(response) = record.get("response") {
        set(&mut state, "response", read_response(spec, Some(response), true)?);
    }
    check(string(record.get("status")) != Some("answered") || state.contains_key("response"))?;
    if let Some(by) = record.get("respondedBy") {
        set(&mut state, "respondedBy", read_sender(by)?);
    }
    if let Some(at) = read_optional_string(record, "respondedAt", 160)? {
        set(&mut state, "respondedAt", at);
    }
    if let Some(outcome) = read_optional_string(record, "outcome", 300)? {
        set(&mut state, "outcome", outcome);
    }
    if let Some(auto) = record.get("autoAnswer") {
        set(&mut state, "autoAnswer", read_auto_answer(spec, auto)?);
    }
    Ok(state)
}

fn read_vault_request(spec: &Obj, value: &Value) -> Ok2<Value> {
    let record = read_record(Some(value))?;
    check(spec_type(spec) == "form")?;
    let mut request = Obj::new();
    set(&mut request, "kind", read_one_of(&["login", "card", "contact"], record.get("kind"))?);
    let Some(saved) = record.get("saved") else { return Ok(Value::Object(request)) };
    let saved = read_record(Some(saved))?;
    check(ident(saved.get("id")))?;
    let mut item = Obj::new();
    set(&mut item, "id", saved["id"].clone());
    set(&mut item, "name", read_string(saved.get("name"), 512, false)?);
    if let Some(brand) = saved.get("brand") {
        set(&mut item, "brand", read_one_of(&["visa", "mastercard", "amex", "discover"], Some(brand))?);
    }
    if let Some(last4) = saved.get("last4") {
        check(string(Some(last4)).is_some_and(|s| s.len() == 4 && s.bytes().all(|c| c.is_ascii_digit())))?;
        set(&mut item, "last4", last4.clone());
    }
    set(&mut request, "saved", Value::Object(item));
    Ok(Value::Object(request))
}

/// `normalizeConversationUiBlock`: `None` when the value is not a UI block.
pub fn normalize_ui_block(value: &Value) -> Option<Obj> {
    fn read(value: &Value) -> Ok2<Obj> {
        let record = read_record(Some(value))?;
        check(num(record.get("version")) == Some(1.0))?;
        let spec = read_spec(record.get("spec"))?;
        let mut block = Obj::new();
        set(&mut block, "version", Value::from(1));
        set(&mut block, "blockId", read_id(record.get("blockId"))?);
        set(&mut block, "spec", Value::Object(spec.clone()));
        set(&mut block, "state", Value::Object(read_state(&spec, record.get("state"))?));
        if let Some(vault) = record.get("vault") {
            set(&mut block, "vault", read_vault_request(&spec, vault)?);
        }
        if record.get("apiKey") == Some(&Value::Bool(true)) && spec_type(&spec) == "form" {
            set(&mut block, "apiKey", Value::Bool(true));
        }
        if record.get("location") == Some(&Value::Bool(true)) && spec_type(&spec) == "form" {
            set(&mut block, "location", Value::Bool(true));
        }
        Ok(block)
    }
    read(value).ok()
}

/// `withConversationUiBlocks`.
pub fn with_conversation_ui_blocks(projected: &Value, source: &Value) -> Res {
    with_budgeted(projected, source, "uiBlock", 1_000_000, |block| {
        let Some(normalized) = normalize_ui_block(block) else { return err("Invalid conversation UI block.") };
        let mut v1 = Obj::new();
        for (key, value) in normalized {
            if matches!(key.as_str(), "vault" | "apiKey" | "location") {
                continue;
            }
            if key == "state" {
                let mut state = value.as_object().cloned().unwrap_or_default();
                state.shift_remove("autoAnswer");
                v1.insert(key, Value::Object(state));
            } else {
                v1.insert(key, value);
            }
        }
        Ok(Value::Object(v1))
    })
}

// ---- subagents-v1.ts -----------------------------------------------------------------------------------------------------

fn nullable_bounded(value: Option<&Value>, max: usize) -> bool {
    matches!(value, Some(Value::Null)) || bounded(value, max)
}

fn is_subagent_step(value: &Value) -> bool {
    rec(Some(value)).is_some_and(|s| {
        ident(s.get("id")) && one_of(&["thinking", "text", "search", "read", "edit", "command", "web", "tool"], s.get("kind")) && bounded(s.get("text"), 500)
    })
}

pub(crate) fn is_subagent(value: &Value) -> bool {
    rec(Some(value)).is_some_and(|s| {
        ident(s.get("id"))
            && bounded(s.get("title"), 300)
            && nullable_bounded(s.get("agentType"), 80)
            && nullable_bounded(s.get("prompt"), 2_000)
            && one_of(&["running", "completed", "failed", "stopped"], s.get("status"))
            && bounded(s.get("startedAt"), 160)
            && nullable_bounded(s.get("endedAt"), 160)
            && matches!(s.get("steps"), Some(Value::Array(steps)) if steps.len() <= 40 && steps.iter().all(is_subagent_step))
            && nullable_bounded(s.get("error"), 500)
            && (s.get("background").is_none() || s.get("background") == Some(&Value::Bool(true)))
            && (s.get("taskId").is_none() || ident(s.get("taskId")))
    })
}

/// Cuts at `limit` UTF-16 units (a split surrogate pair drops the half).
fn slice_units(text: &str, limit: usize) -> String {
    let mut out = String::new();
    let mut units = 0;
    for c in text.chars() {
        units += c.len_utf16();
        if units > limit {
            break;
        }
        out.push(c);
    }
    out
}

fn clamp_text(value: &str, limit: usize, one_line: bool) -> String {
    let collapsed;
    let text = if one_line {
        let mut out = String::new();
        let mut in_space = false;
        for c in value.chars() {
            if js_space(c) {
                if !in_space {
                    out.push(' ');
                }
                in_space = true;
            } else {
                out.push(c);
                in_space = false;
            }
        }
        collapsed = out;
        collapsed.as_str()
    } else {
        value
    };
    slice_units(js_trim(text), limit)
}

fn nullable_text(value: Option<&Value>, limit: usize, one_line: bool) -> Value {
    match value.and_then(Value::as_str) {
        None => Value::Null,
        Some(text) => {
            let clamped = clamp_text(text, limit, one_line);
            if clamped.is_empty() { Value::Null } else { Value::String(clamped) }
        }
    }
}

/// `clampConversationSubagents` followed by dropping `taskId` (the JSON of `withConversationSubagents`).
fn clamped_subagents(list: &[Value]) -> Value {
    let mut result: Vec<Value> = Vec::new();
    let mut ids: Vec<&str> = Vec::new();
    for subagent in list {
        if result.len() >= 24 {
            break;
        }
        let Some(fields) = subagent.as_object() else { continue };
        let id = fields.get("id").and_then(Value::as_str).unwrap_or("");
        if !ident(fields.get("id")) || ids.contains(&id) {
            continue;
        }
        ids.push(id);
        let steps: Vec<Value> = fields["steps"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|step| {
                let text = clamp_text(step["text"].as_str().unwrap_or(""), 500, true);
                if text.is_empty() || !ident(step.get("id")) {
                    return None;
                }
                let mut out = Obj::new();
                out.insert("id".into(), step["id"].clone());
                out.insert("kind".into(), step["kind"].clone());
                out.insert("text".into(), Value::String(text));
                Some(Value::Object(out))
            })
            .collect();
        let skip = steps.len().saturating_sub(40);
        let mut out = Obj::new();
        out.insert("id".into(), fields["id"].clone());
        out.insert("title".into(), Value::String(clamp_text(fields["title"].as_str().unwrap_or(""), 300, true)));
        out.insert("agentType".into(), nullable_text(fields.get("agentType"), 80, true));
        out.insert("prompt".into(), nullable_text(fields.get("prompt"), 2_000, false));
        out.insert("status".into(), fields["status"].clone());
        out.insert("startedAt".into(), Value::String(slice_units(fields["startedAt"].as_str().unwrap_or(""), 160)));
        out.insert("endedAt".into(), if fields["endedAt"].is_null() { Value::Null } else { Value::String(slice_units(fields["endedAt"].as_str().unwrap_or(""), 160)) });
        out.insert("steps".into(), Value::Array(steps.into_iter().skip(skip).collect()));
        out.insert("error".into(), nullable_text(fields.get("error"), 500, true));
        if fields.get("background") == Some(&Value::Bool(true)) {
            out.insert("background".into(), Value::Bool(true));
        }
        if ident(fields.get("parentId")) && fields["parentId"] != fields["id"] {
            out.insert("parentId".into(), fields["parentId"].clone());
        }
        let model = nullable_text(fields.get("model"), 80, true);
        if !model.is_null() {
            out.insert("model".into(), model);
        }
        let effort = nullable_text(fields.get("effort"), 20, true);
        if !effort.is_null() {
            out.insert("effort".into(), effort);
        }
        result.push(Value::Object(out));
    }
    Value::Array(result)
}

/// `withConversationSubagents`.
pub fn with_conversation_subagents(projected: &Value, source: &Value) -> Res {
    with_budgeted(projected, source, "subagents", 1_000_000, |value| match value.as_array() {
        Some(list) if list.len() <= 24 && list.iter().all(is_subagent) => Ok(clamped_subagents(list)),
        _ => err("Invalid conversation subagents."),
    })
}

// ---- memory-changes-v1.ts / video-generation-v1.ts ----------------------------------------------------------------------

/// `withConversationMemoryChanges`.
pub fn with_conversation_memory_changes(projected: &Value, source: &Value) -> Res {
    with_budgeted(projected, source, "memoryChanges", 1_000_000, |value| {
        let valid = value.as_array().is_some_and(|changes| {
            changes.len() <= 50
                && changes.iter().all(|c| {
                    rec(Some(c)).is_some_and(|c| {
                        ident(c.get("memoryId"))
                            && one_of(&["saved", "updated", "forgotten", "notChanged"], c.get("action"))
                            && bounded(c.get("text"), 500)
                            && (c.get("previousText").is_none() || bounded(c.get("previousText"), 500))
                    })
                })
        });
        if !valid {
            return err("Invalid conversation memory changes.");
        }
        let rows = value.as_array().into_iter().flatten().map(|change| {
            let mut out = Obj::new();
            for key in ["memoryId", "action", "text"] {
                out.insert(key.into(), change[key].clone());
            }
            if let Some(previous) = change.get("previousText") {
                out.insert("previousText".into(), previous.clone());
            }
            Value::Object(out)
        });
        Ok(Value::Array(rows.collect()))
    })
}

/// `withConversationVideoGeneration`.
pub fn with_conversation_video_generation(projected: &Value, source: &Value) -> Res {
    with_budgeted(projected, source, "videoGeneration", 1_000_000, |value| {
        let valid = rec(Some(value)).is_some_and(|v| {
            (v.get("prompt").is_none() || matches!(v.get("prompt"), Some(Value::String(_))))
                && one_of(&["square", "portrait", "landscape"], v.get("aspectRatio"))
                && (v.get("durationSeconds").is_none() || num(v.get("durationSeconds")).is_some_and(|n| n.is_finite() && n > 0.0))
                && (v.get("resolution").is_none() || bounded(v.get("resolution"), 40))
                && (v.get("error").is_none() || matches!(v.get("error"), Some(Value::String(_))))
        });
        if !valid {
            return err("Invalid conversation video generation.");
        }
        let v = value.as_object().expect("checked");
        let mut out = Obj::new();
        if let Some(prompt) = v.get("prompt") {
            out.insert("prompt".into(), prompt.clone());
        }
        out.insert("aspectRatio".into(), v["aspectRatio"].clone());
        for key in ["durationSeconds", "resolution", "error"] {
            if let Some(field) = v.get(key) {
                out.insert(key.into(), field.clone());
            }
        }
        Ok(Value::Object(out))
    })
}

// ---- prompt-multi-select-v1.ts ---------------------------------------------------------------------------------------------

pub(crate) fn with_questions_multi_select(projected: &[Value], source: Option<&Value>) -> Res<Vec<Value>> {
    let Some(Value::Array(source)) = source else { return Ok(projected.to_vec()) };
    let mut out = Vec::new();
    for (index, question) in projected.iter().enumerate() {
        let from = source.get(index);
        let (Some(fields), Some(from)) = (question.as_object(), from.and_then(Value::as_object)) else {
            out.push(question.clone());
            continue;
        };
        let Some(flag_value) = from.get("multiSelect") else {
            out.push(question.clone());
            continue;
        };
        let Value::Bool(multi) = flag_value else { return err("Invalid prompt multi-select flag.") };
        if *multi {
            let mut copy = fields.clone();
            copy.insert("multiSelect".into(), Value::Bool(true));
            out.push(Value::Object(copy));
        } else {
            out.push(question.clone());
        }
    }
    Ok(out)
}

/// `withConversationPromptMultiSelect`.
pub fn with_conversation_prompt_multi_select(projected: &Value, source: &Value) -> Res {
    let (Some(projected_map), Some(source_map)) = (projected.as_object(), source.as_object()) else { return Ok(projected.clone()) };
    let mut prompts: Vec<(String, Option<Value>)> = Vec::new();
    let mut all = from_messages(source_map);
    all.extend(from_references(source_map));
    for message in all {
        let Some(fields) = message.as_object() else { continue };
        let (Some(id), Some(prompt)) = (fields.get("id").and_then(Value::as_str), fields.get("questionPrompt").and_then(Value::as_object)) else { continue };
        let questions = prompt.get("questions").cloned();
        match prompts.iter_mut().find(|(known, _)| known == id) {
            Some(entry) => entry.1 = questions,
            None => prompts.push((id.to_string(), questions)),
        }
    }
    if prompts.is_empty() {
        return Ok(projected.clone());
    }
    let mut failure: Option<crate::error::ProtocolError> = None;
    let result = map_messages(projected_map, |message| {
        let Some(fields) = message.as_object() else { return message.clone() };
        let Some(id) = fields.get("id").and_then(Value::as_str) else { return message.clone() };
        let Some(prompt) = fields.get("questionPrompt").and_then(Value::as_object) else { return message.clone() };
        let Some(Value::Array(questions)) = prompt.get("questions") else { return message.clone() };
        let source_questions = prompts.iter().find(|(known, _)| known == id).and_then(|(_, q)| q.as_ref());
        match with_questions_multi_select(questions, source_questions) {
            Ok(mapped) => {
                let mut prompt = prompt.clone();
                prompt.insert("questions".into(), Value::Array(mapped));
                let mut copy = fields.clone();
                copy.insert("questionPrompt".into(), Value::Object(prompt));
                Value::Object(copy)
            }
            Err(error) => {
                failure.get_or_insert(error);
                message.clone()
            }
        }
    });
    match failure {
        Some(error) => Err(error),
        None => Ok(result),
    }
}

// ---- usage-*-v1.ts -------------------------------------------------------------------------------------------------------------

/// `isUsageRoute`.
pub fn is_usage_route(method: &str, path: &str) -> bool {
    (method == "GET" && crate::v1_http::pathname(path) == "/v1/agents/usage") || crate::v4_adapter::scoped_usage_route(method, path)
}

fn is_usage_window(value: Option<&Value>) -> bool {
    rec(value).is_some_and(|w| {
        num(w.get("usedPercent")).is_some_and(f64::is_finite)
            && (matches!(w.get("windowDurationMins"), Some(Value::Null)) || num(w.get("windowDurationMins")).is_some_and(|n| n.is_finite() && is_integer(n) && n >= 0.0))
            && (matches!(w.get("resetsAt"), Some(Value::Null)) || num(w.get("resetsAt")).is_some_and(f64::is_finite))
    })
}

fn v1_window(value: &Value) -> Value {
    if value.is_null() {
        return Value::Null;
    }
    let mut out = Obj::new();
    for key in ["usedPercent", "windowDurationMins", "resetsAt"] {
        out.insert(key.into(), value[key].clone());
    }
    Value::Object(out)
}

fn is_usage_group(value: &Value) -> bool {
    rec(Some(value)).is_some_and(|g| {
        bounded(g.get("name"), 128)
            && matches!(g.get("models"), Some(Value::Array(models)) if models.len() <= 16 && models.iter().all(|m| bounded(Some(m), 128)))
            && (matches!(g.get("primary"), Some(Value::Null)) || is_usage_window(g.get("primary")))
            && (matches!(g.get("secondary"), Some(Value::Null)) || is_usage_window(g.get("secondary")))
    })
}

fn v1_groups(value: Option<&Value>) -> Option<Value> {
    let Some(Value::Array(groups)) = value else { return None };
    if groups.len() > 16 || !groups.iter().all(is_usage_group) {
        return None;
    }
    Some(Value::Array(
        groups
            .iter()
            .map(|g| {
                let mut out = Obj::new();
                out.insert("name".into(), g["name"].clone());
                out.insert("models".into(), g["models"].clone());
                out.insert("primary".into(), v1_window(&g["primary"]));
                out.insert("secondary".into(), v1_window(&g["secondary"]));
                Value::Object(out)
            })
            .collect(),
    ))
}

/// The shared loop of the three usage helpers: for every projected limit whose source limit (same index and id) has
/// `field`, `build` answers the value to attach, `None` when the source value is invalid.
fn with_limit_field(
    projected: &Value,
    source: &Value,
    field: &str,
    sending: bool,
    message: &str,
    build: impl Fn(&Value, &Value) -> Option<Value>,
) -> Res {
    let (Some(projected_map), Some(Value::Array(limits))) = (projected.as_object(), projected.get("limits")) else { return Ok(projected.clone()) };
    let Some(Value::Array(source_limits)) = source.as_object().and_then(|m| m.get("limits")) else { return Ok(projected.clone()) };
    let mut out = Vec::new();
    for (index, limit) in limits.iter().enumerate() {
        let from = source_limits.get(index);
        let (Some(fields), Some(from_fields)) = (limit.as_object(), from.and_then(Value::as_object)) else {
            out.push(limit.clone());
            continue;
        };
        let Some(raw) = from_fields.get(field) else {
            out.push(limit.clone());
            continue;
        };
        if !same(from_fields.get("id"), fields.get("id")) {
            out.push(limit.clone());
            continue;
        }
        match build(limit, raw) {
            Some(value) => {
                let mut copy = fields.clone();
                copy.insert(field.into(), value);
                out.push(Value::Object(copy));
            }
            None if sending => out.push(limit.clone()),
            None => return err(message),
        }
    }
    let mut result = projected_map.clone();
    result.insert("limits".into(), Value::Array(out));
    Ok(Value::Object(result))
}

/// `withUsageTertiary`.
pub fn with_usage_tertiary(projected: &Value, source: &Value, sending: bool) -> Res {
    with_limit_field(projected, source, "tertiary", sending, "Invalid usage window.", |_, raw| is_usage_window(Some(raw)).then(|| v1_window(raw)))
}

/// `withUsageGroups`.
pub fn with_usage_groups(projected: &Value, source: &Value, sending: bool) -> Res {
    with_limit_field(projected, source, "groups", sending, "Invalid usage groups.", |_, raw| v1_groups(Some(raw)))
}

/// `withUsageReadFailed`.
pub fn with_usage_read_failed(projected: &Value, source: &Value, sending: bool) -> Res {
    with_limit_field(projected, source, "readFailed", sending, "Invalid usage read state.", |limit, raw| {
        (raw == &Value::Bool(true) && limit.get("primary") == Some(&Value::Null) && limit.get("secondary") == Some(&Value::Null)).then_some(Value::Bool(true))
    })
}

// ---- agent-pending-runtime-v1.ts -------------------------------------------------------------------------------------------

/// `isAgentListRoute`.
pub fn is_agent_list_route(method: &str, path: &str) -> bool {
    method == "GET" && crate::v1_http::pathname(path) == "/v1/agents"
}

/// The `runtime` decoder of the pending runtime (`fields(runtimeFields, account)` of `admin-wire.ts`).
fn decode_pending_runtime(value: &Value) -> Res {
    let Some(map) = value.as_object() else { return err("Invalid admin record.") };
    let invalid = || err("Invalid pending runtime.");
    let mut out = Obj::new();
    match map.get("provider") {
        Some(Value::String(s)) if is_open_provider(s) => out.insert("provider".into(), map["provider"].clone()),
        _ => return invalid(),
    };
    match map.get("model") {
        Some(Value::String(s)) if is_open_model(s) => out.insert("model".into(), map["model"].clone()),
        _ => return invalid(),
    };
    if !bounded(map.get("reasoningEffort"), 32) {
        return err("Invalid admin text.");
    }
    out.insert("reasoningEffort".into(), map["reasoningEffort"].clone());
    if let Some(account) = map.get("providerAccountId") {
        if !is_provider_account_id(Some(account)) {
            return invalid();
        }
        out.insert("providerAccountId".into(), account.clone());
    }
    Ok(Value::Object(out))
}

fn is_open_provider(text: &str) -> bool {
    let b = text.as_bytes();
    !b.is_empty() && b.len() <= 64 && b[0].is_ascii_lowercase() && b[1..].iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

fn is_open_model(text: &str) -> bool {
    let b = text.as_bytes();
    !b.is_empty() && b.len() <= 160 && b[0].is_ascii_alphanumeric() && b.iter().all(|c| c.is_ascii_alphanumeric() || b"._:/[],=-".contains(c))
}

/// `withAgentPendingRuntimes`.
pub fn with_agent_pending_runtimes(projected: &Value, source: &Value, sending: bool) -> Res {
    let (Value::Array(agents), Value::Array(sources)) = (projected, source) else { return Ok(projected.clone()) };
    let mut out = Vec::new();
    for (index, agent) in agents.iter().enumerate() {
        let from = sources.get(index);
        let (Some(fields), Some(from_fields)) = (agent.as_object(), from.and_then(Value::as_object)) else {
            out.push(agent.clone());
            continue;
        };
        if !same(from_fields.get("id"), fields.get("id")) {
            out.push(agent.clone());
            continue;
        }
        let Some(raw) = from_fields.get("pendingRuntime") else {
            out.push(agent.clone());
            continue;
        };
        let runtime = match decode_pending_runtime(raw) {
            Ok(runtime) => runtime,
            Err(_) if sending => {
                out.push(agent.clone());
                continue;
            }
            Err(error) => return Err(error),
        };
        if sending || is_agent_pending_runtime(Some(&runtime)) {
            let mut copy = fields.clone();
            copy.insert("pendingRuntime".into(), runtime);
            out.push(Value::Object(copy));
        } else {
            out.push(agent.clone());
        }
    }
    Ok(Value::Array(out))
}

// ---- queue-hold-v1.ts ---------------------------------------------------------------------------------------------------------

fn v1_hold(hold: &Value, sending: bool, sign_in: bool) -> Res<Option<Value>> {
    let reasons: &[&str] = if sign_in { &["provider-restart", "sign-in"] } else { &["provider-restart"] };
    let Some(map) = hold.as_object() else { return Ok(None) };
    let Some(reason) = map.get("reason").and_then(Value::as_str).filter(|r| reasons.contains(r)) else { return Ok(None) };
    if string(map.get("provider")).is_some_and(is_open_provider) {
        let mut out = Obj::new();
        out.insert("reason".into(), Value::String(reason.into()));
        out.insert("provider".into(), map["provider"].clone());
        return Ok(Some(Value::Object(out)));
    }
    if sending { Ok(None) } else { err("Invalid queue hold.") }
}

/// `withQueueHold`.
pub fn with_queue_hold(projected: &Value, source: &Value, sending: bool, sign_in: bool) -> Res {
    let (Some(projected_map), Some(Value::Array(_))) = (projected.as_object(), projected.get("deliveries")) else { return Ok(projected.clone()) };
    let Some(hold) = source.as_object().and_then(|m| m.get("hold")).filter(|h| !h.is_null()) else { return Ok(projected.clone()) };
    match v1_hold(hold, sending, sign_in)? {
        Some(hold) => {
            let mut result = projected_map.clone();
            result.insert("hold".into(), hold);
            Ok(Value::Object(result))
        }
        None => Ok(projected.clone()),
    }
}
