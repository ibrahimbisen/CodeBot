//! Port of `packages/contracts/src/ui-blocks.ts`: the UI blocks an agent shows in a chat (confirm, quick replies,
//! choice, form), how they are read from untrusted JSON, how an answer is checked, and the plain-question fallback.
//!
//! Every function works on `serde_json` values shaped like the TS objects. A normalized value has the key order of the
//! TS object it mirrors (JS order: array-index keys first, see [`js::insert`]), so it serializes to the same JSON text.
//! "Absent" in the JSON is `undefined` in the TS; a JSON `null` is a present value (and fails where the TS checks a
//! type). Checked against fixtures recorded from the TS functions (`tools/record-ui-blocks.ts`, `tests/ui_blocks.rs`).
//!
//! Known differences: `Date.parse` is read for the ISO forms only (see [`js::date_parses`]); a slice that cuts a
//! surrogate pair gives U+FFFD; an answer id that names an `Object.prototype` member ("toString") is not special.
pub mod js;

use serde_json::{Map, Value, json};

pub const UI_BLOCK_VERSION: u64 = 1;

/// `UI_BLOCK_LIMITS`.
pub mod limits {
    pub const SPEC_JSON: usize = 64_000;
    pub const RESPONSE_JSON: usize = 16_000;
    pub const ID: usize = 64;
    pub const TITLE: usize = 200;
    pub const LABEL: usize = 120;
    pub const META: usize = 60;
    pub const TEXT: usize = 2_000;
    pub const PREVIEW: usize = 8_000;
    pub const FIELD_VALUE: usize = 8_000;
    pub const OUTCOME: usize = 300;
    pub const ACTIONS: usize = 4;
    pub const QUICK_REPLIES: usize = 8;
    pub const CHOICE_OPTIONS: usize = 20;
    pub const CONFIRM_FIELDS: usize = 8;
    pub const FORM_FIELDS: usize = 20;
    pub const SELECT_OPTIONS: usize = 50;
    pub const SEGMENTED_OPTIONS: usize = 6;
    pub const HOLD_MIN_MS: f64 = 400.0;
    pub const HOLD_MAX_MS: f64 = 3_000.0;
    pub const TIMESTAMP: usize = 160;
}

/// The `INPUT_LIMITS` the contract reads.
pub mod input_limits {
    pub const IDENTIFIER: usize = 128;
    pub const ACCOUNT_NAME: usize = 120;
    pub const PROMPT_OPTIONS: usize = 5;
    pub const PROMPT_HEADER: usize = 120;
    pub const PROMPT_QUESTION: usize = 2_000;
    pub const PROMPT_OPTION_LABEL: usize = 120;
    pub const PROMPT_OPTION_DESCRIPTION: usize = 2_000;
}

pub const UI_BLOCK_SUBMIT_ACTION_ID: &str = "submit";
pub const UI_BLOCK_TEXT_ACTION_ID: &str = "_text";
pub const UI_CHOICE_VALUES_KEY: &str = "selected";
pub const UI_CONFIRM_ACTION_QUESTION_ID: &str = "action";
pub const UI_QUICK_REPLIES_QUESTION_ID: &str = "reply";
pub const UI_CHOICE_QUESTION_ID: &str = "choice";
pub const UI_CONFIRM_EDIT_ACTION_ID: &str = "edit_preview";
pub const UI_CONFIRM_PREVIEW_ANSWER_ID: &str = "_preview";
pub const UI_API_KEY_SCOPE_FIELD_ID: &str = "scope";
pub const UI_LOCATION_FIELD_ID: &str = "location";

const LEGACY_KEY_IDS: [&str; 4] = ["botId", "recipientBotId", "recipientBotIds", "senderBotId"];

pub const UI_ACTION_STYLES: [&str; 4] = ["primary", "secondary", "ghost", "danger"];
pub const UI_BLOCK_TYPES: [&str; 4] = ["confirm", "quick_replies", "choice", "form"];
pub const UI_BLOCK_STATUSES: [&str; 4] = ["pending", "answered", "expired", "closed"];
pub const UI_VAULT_REQUEST_KINDS: [&str; 3] = ["login", "card", "contact"];
pub const UI_VAULT_SECRET_FIELDS: [&str; 3] = ["password", "number", "securityCode"];
/// `VAULT_CARD_BRANDS` of `ipc-vault.ts`.
pub const VAULT_CARD_BRANDS: [&str; 4] = ["visa", "mastercard", "amex", "discover"];
/// `VAULT_TEXT_LIMIT` of `ipc-vault.ts`.
pub const VAULT_TEXT_LIMIT: usize = 512;

/// `UI_VAULT_REQUEST_FIELDS[kind]`.
pub fn ui_vault_request_fields(kind: &str) -> &'static [&'static str] {
    match kind {
        "login" => &["website", "username", "password"],
        "card" => &["label", "nameOnCard", "number", "expiry", "securityCode"],
        "contact" => &[
            "label",
            "fullName",
            "address",
            "address2",
            "city",
            "region",
            "postalCode",
            "country",
            "phone",
            "email",
        ],
        _ => &[],
    }
}

/// `isUiBlockType(value)`.
pub fn is_ui_block_type(value: &Value) -> bool {
    value.as_str().is_some_and(|s| UI_BLOCK_TYPES.contains(&s))
}

fn is_id_text(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= limits::ID
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'-'))
        && !text.starts_with('_')
        && !LEGACY_KEY_IDS.contains(&text)
}

/// `isUiBlockId(value)`.
pub fn is_ui_block_id(value: &Value) -> bool {
    value.as_str().is_some_and(is_id_text)
}

/// The failure of a read: every one ends as `null` (the TS `InvalidUiBlock`).
struct Invalid;
type Read<T> = Result<T, Invalid>;

fn check(condition: bool) -> Read<()> {
    if condition { Ok(()) } else { Err(Invalid) }
}

/// `record.key`, `None` when absent (`undefined`).
fn field<'a>(record: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    record.get(key)
}

fn read_record(value: Option<&Value>) -> Read<&Map<String, Value>> {
    value.and_then(Value::as_object).ok_or(Invalid)
}

fn is_bounded_string(value: Option<&Value>, max: usize) -> bool {
    value
        .and_then(Value::as_str)
        .is_some_and(|s| js::len(s) <= max)
}

fn is_identifier(value: Option<&Value>) -> bool {
    value
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty() && js::len(s) <= input_limits::IDENTIFIER)
}

fn read_string(value: Option<&Value>, max: usize, non_blank: bool) -> Read<String> {
    let text = value.and_then(Value::as_str).ok_or(Invalid)?;
    check(js::len(text) <= max && (!non_blank || !js::trim(text).is_empty()))?;
    Ok(text.to_string())
}

fn read_optional_string(value: Option<&Value>, max: usize) -> Read<Option<String>> {
    match value {
        None => Ok(None),
        some => read_string(some, max, true).map(Some),
    }
}

fn read_id(value: Option<&Value>) -> Read<String> {
    match value {
        Some(Value::String(s)) if is_id_text(s) => Ok(s.clone()),
        _ => Err(Invalid),
    }
}

fn read_optional_boolean(value: Option<&Value>) -> Read<Option<bool>> {
    match value {
        None => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(Invalid),
    }
}

fn read_number(value: Option<&Value>, min: f64, max: f64, integer: bool) -> Read<f64> {
    let n = value.and_then(Value::as_f64).ok_or(Invalid)?;
    check(n.is_finite() && n >= min && n <= max)?;
    check(!integer || n.fract() == 0.0)?;
    Ok(n)
}

fn read_array(value: Option<&Value>, max: usize, min: usize) -> Read<&Vec<Value>> {
    let items = value.and_then(Value::as_array).ok_or(Invalid)?;
    check(items.len() >= min && items.len() <= max)?;
    Ok(items)
}

fn read_one_of(values: &[&str], value: Option<&Value>) -> Read<String> {
    match value.and_then(Value::as_str) {
        Some(s) if values.contains(&s) => Ok(s.to_string()),
        _ => Err(Invalid),
    }
}

fn read_optional_one_of(values: &[&str], value: Option<&Value>) -> Read<Option<String>> {
    match value {
        None => Ok(None),
        some => read_one_of(values, some).map(Some),
    }
}

fn check_unique<T: PartialEq>(values: &[T]) -> Read<()> {
    for (i, value) in values.iter().enumerate() {
        check(!values[..i].contains(value))?;
    }
    Ok(())
}

fn folded(text: &str) -> String {
    js::lower(js::trim(text))
}

fn obj(entries: Vec<(&str, Value)>) -> Map<String, Value> {
    let mut map = Map::new();
    for (key, value) in entries {
        js::insert(&mut map, key, value);
    }
    map
}

fn read_action(value: &Value) -> Read<Value> {
    let record = read_record(Some(value))?;
    let mut action = obj(vec![
        ("id", json!(read_id(field(record, "id"))?)),
        (
            "label",
            json!(read_string(field(record, "label"), limits::LABEL, true)?),
        ),
    ]);
    if let Some(style) = read_optional_one_of(&UI_ACTION_STYLES, field(record, "style"))? {
        action.insert("style".into(), json!(style));
    }
    if let Some(confirm) = read_optional_boolean(field(record, "confirm"))? {
        action.insert("confirm".into(), json!(confirm));
    }
    Ok(Value::Object(action))
}

fn read_actions(value: Option<&Value>, min: usize) -> Read<Vec<Value>> {
    let actions = read_array(value, limits::ACTIONS, min)?
        .iter()
        .map(read_action)
        .collect::<Read<Vec<_>>>()?;
    check_unique(&actions.iter().map(|a| str_at(a, "id")).collect::<Vec<_>>())?;
    Ok(actions)
}

fn read_option(record: &Map<String, Value>) -> Read<Map<String, Value>> {
    Ok(obj(vec![
        ("id", json!(read_id(field(record, "id"))?)),
        (
            "label",
            json!(read_string(field(record, "label"), limits::LABEL, true)?),
        ),
    ]))
}

fn check_unique_options(options: &[Value]) -> Read<()> {
    check_unique(&options.iter().map(|o| str_at(o, "id")).collect::<Vec<_>>())?;
    check_unique(
        &options
            .iter()
            .map(|o| folded(str_at(o, "label")))
            .collect::<Vec<_>>(),
    )
}

fn read_string_options(value: Option<&Value>, max: usize) -> Read<Vec<String>> {
    let options = read_array(value, max, 1)?
        .iter()
        .map(|o| read_string(Some(o), limits::LABEL, true))
        .collect::<Read<Vec<_>>>()?;
    check_unique(&options.iter().map(|o| folded(o)).collect::<Vec<_>>())?;
    Ok(options)
}

fn read_confirm_field(value: &Value) -> Read<Value> {
    let record = read_record(Some(value))?;
    let label = read_string(field(record, "label"), limits::LABEL, true)?;
    if field(record, "select").is_some() {
        let select = read_id(field(record, "select"))?;
        check(select != UI_CONFIRM_ACTION_QUESTION_ID)?;
        let options = read_string_options(field(record, "options"), limits::SELECT_OPTIONS)?;
        return Ok(Value::Object(obj(vec![
            ("label", json!(label)),
            ("select", json!(select)),
            ("options", json!(options)),
        ])));
    }
    let value = read_string(field(record, "value"), limits::TEXT, false)?;
    Ok(Value::Object(obj(vec![
        ("label", json!(label)),
        ("value", json!(value)),
    ])))
}

fn read_confirm(record: &Map<String, Value>) -> Read<Value> {
    let title = read_string(field(record, "title"), limits::TITLE, true)?;
    let actions = read_actions(field(record, "actions"), 1)?;
    let mut block = obj(vec![
        ("type", json!("confirm")),
        ("title", json!(title)),
        ("actions", Value::Array(actions.clone())),
    ]);
    if let Some(danger) = read_optional_boolean(field(record, "danger"))? {
        block.insert("danger".into(), json!(danger));
    }
    if field(record, "confirmHold").is_some() {
        let hold = read_number(
            field(record, "confirmHold"),
            limits::HOLD_MIN_MS,
            limits::HOLD_MAX_MS,
            true,
        )?;
        block.insert("confirmHold".into(), js::number_value(hold));
    }
    if field(record, "fields").is_some() {
        let fields = read_array(field(record, "fields"), limits::CONFIRM_FIELDS, 0)?
            .iter()
            .map(read_confirm_field)
            .collect::<Read<Vec<_>>>()?;
        check_unique(
            &fields
                .iter()
                .filter_map(|f| f.get("select").and_then(Value::as_str))
                .collect::<Vec<_>>(),
        )?;
        block.insert("fields".into(), Value::Array(fields));
    }
    if let Some(preview) = read_optional_string(field(record, "preview"), limits::PREVIEW)? {
        block.insert("preview".into(), json!(preview));
    }
    check_unique(
        &actions
            .iter()
            .map(|a| folded(str_at(a, "label")))
            .collect::<Vec<_>>(),
    )?;
    Ok(Value::Object(block))
}

fn read_quick_replies(record: &Map<String, Value>) -> Read<Value> {
    let options = read_array(field(record, "options"), limits::QUICK_REPLIES, 1)?
        .iter()
        .map(|o| {
            read_record(Some(o))
                .and_then(read_option)
                .map(Value::Object)
        })
        .collect::<Read<Vec<_>>>()?;
    check_unique_options(&options)?;
    let mut block = obj(vec![
        ("type", json!("quick_replies")),
        ("options", Value::Array(options)),
    ]);
    if let Some(title) = read_optional_string(field(record, "title"), limits::TITLE)? {
        block.insert("title".into(), json!(title));
    }
    if let Some(allow) = read_optional_boolean(field(record, "allowText"))? {
        block.insert("allowText".into(), json!(allow));
    }
    Ok(Value::Object(block))
}

fn read_choice_option(value: &Value) -> Read<Value> {
    let record = read_record(Some(value))?;
    let mut option = read_option(record)?;
    if let Some(meta) = read_optional_string(field(record, "meta"), limits::META)? {
        option.insert("meta".into(), json!(meta));
    }
    if let Some(selected) = read_optional_boolean(field(record, "selected"))? {
        option.insert("selected".into(), json!(selected));
    }
    Ok(Value::Object(option))
}

fn read_choice(record: &Map<String, Value>) -> Read<Value> {
    let options = read_array(field(record, "options"), limits::CHOICE_OPTIONS, 1)?
        .iter()
        .map(read_choice_option)
        .collect::<Read<Vec<_>>>()?;
    check_unique_options(&options)?;
    let title = read_string(field(record, "title"), limits::TITLE, true)?;
    let selected = options
        .iter()
        .filter(|o| o.get("selected") == Some(&json!(true)))
        .count();
    let mut block = obj(vec![
        ("type", json!("choice")),
        ("title", json!(title)),
        ("options", Value::Array(options)),
    ]);
    let multiple = read_optional_boolean(field(record, "multiple"))?;
    if let Some(multiple) = multiple {
        block.insert("multiple".into(), json!(multiple));
    }
    check(multiple == Some(true) || selected <= 1)?;
    if let Some(submit) = read_optional_string(field(record, "submit"), limits::LABEL)? {
        block.insert("submit".into(), json!(submit));
    }
    Ok(Value::Object(block))
}

/// `isSecretFormField(field)`.
pub fn is_secret_form_field(field: &Value) -> bool {
    field.get("kind").and_then(Value::as_str) == Some("text")
        && field.get("secret") == Some(&json!(true))
}

/// `isUiDate(value)`.
fn is_ui_date(value: Option<&Value>) -> bool {
    value
        .and_then(Value::as_str)
        .is_some_and(js::is_calendar_date)
}

fn read_form_field(value: &Value) -> Read<Value> {
    let record = read_record(Some(value))?;
    let id = read_id(field(record, "id"))?;
    let kind = read_one_of(
        &["text", "textarea", "select", "segmented", "date"],
        field(record, "kind"),
    )?;
    let required = read_optional_boolean(field(record, "required"))?;
    let mut out;
    if kind == "select" || kind == "segmented" {
        let max = if kind == "select" {
            limits::SELECT_OPTIONS
        } else {
            limits::SEGMENTED_OPTIONS
        };
        let options = read_string_options(field(record, "options"), max)?;
        out = obj(vec![
            ("id", json!(id)),
            ("kind", json!(kind)),
            ("options", json!(options)),
        ]);
        if let Some(label) = read_optional_string(field(record, "label"), limits::LABEL)? {
            out.insert("label".into(), json!(label));
        }
        if let Some(value) = field(record, "value") {
            check(
                value
                    .as_str()
                    .is_some_and(|v| options.iter().any(|o| o == v)),
            )?;
            out.insert("value".into(), value.clone());
        }
    } else if kind == "date" {
        let label = read_string(field(record, "label"), limits::LABEL, true)?;
        out = obj(vec![
            ("id", json!(id)),
            ("kind", json!(kind)),
            ("label", json!(label)),
        ]);
        if let Some(value) = field(record, "value") {
            check(is_ui_date(Some(value)))?;
            out.insert("value".into(), value.clone());
        }
    } else {
        let label = read_string(field(record, "label"), limits::LABEL, true)?;
        out = obj(vec![
            ("id", json!(id)),
            ("kind", json!(kind)),
            ("label", json!(label)),
        ]);
        if let Some(placeholder) =
            read_optional_string(field(record, "placeholder"), limits::LABEL)?
        {
            out.insert("placeholder".into(), json!(placeholder));
        }
        let mut has_value = false;
        if field(record, "value").is_some() {
            let value = read_string(field(record, "value"), limits::FIELD_VALUE, false)?;
            out.insert("value".into(), json!(value));
            has_value = true;
        }
        let secret = read_optional_boolean(field(record, "secret"))?;
        if secret == Some(true) {
            check(kind == "text" && !has_value)?;
        }
        if let Some(secret) = secret {
            out.insert("secret".into(), json!(secret));
        }
    }
    if let Some(required) = required {
        out.insert("required".into(), json!(required));
    }
    Ok(Value::Object(out))
}

fn read_form(record: &Map<String, Value>) -> Read<Value> {
    let fields = read_array(field(record, "fields"), limits::FORM_FIELDS, 1)?
        .iter()
        .map(read_form_field)
        .collect::<Read<Vec<_>>>()?;
    check_unique(&fields.iter().map(|f| str_at(f, "id")).collect::<Vec<_>>())?;
    let title = read_string(field(record, "title"), limits::TITLE, true)?;
    let mut block = obj(vec![
        ("type", json!("form")),
        ("title", json!(title)),
        ("fields", Value::Array(fields)),
    ]);
    if let Some(submit) = read_optional_string(field(record, "submit"), limits::LABEL)? {
        block.insert("submit".into(), json!(submit));
    }
    Ok(Value::Object(block))
}

fn read_spec(value: Option<&Value>) -> Read<Value> {
    // `JSON.stringify(undefined)` is undefined: an absent spec counts as too long.
    let value = value.ok_or(Invalid)?;
    check(js::json_length(value) <= limits::SPEC_JSON)?;
    let record = read_record(Some(value))?;
    match read_one_of(&UI_BLOCK_TYPES, field(record, "type"))?.as_str() {
        "confirm" => read_confirm(record),
        "quick_replies" => read_quick_replies(record),
        "choice" => read_choice(record),
        _ => read_form(record),
    }
}

/// `normalizeUiBlockSpec(value)`.
pub fn normalize_ui_block_spec(value: &Value) -> Option<Value> {
    read_spec(Some(value)).ok()
}

/// `isUiBlockSpec(value)`.
pub fn is_ui_block_spec(value: &Value) -> bool {
    normalize_ui_block_spec(value).is_some()
}

fn str_at<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

fn spec_type(spec: &Value) -> &str {
    str_at(spec, "type")
}

fn list_at<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn actions_of(spec: &Value) -> &[Value] {
    if spec_type(spec) == "confirm" {
        list_at(spec, "actions")
    } else {
        &[]
    }
}

/// The select fields of a confirm block: `(select, options)`.
fn confirm_selects(spec: &Value) -> Vec<(&str, Vec<&str>)> {
    list_at(spec, "fields")
        .iter()
        .filter_map(|f| {
            let select = f.get("select")?.as_str()?;
            let options = list_at(f, "options")
                .iter()
                .filter_map(Value::as_str)
                .collect();
            Some((select, options))
        })
        .collect()
}

fn read_values(value: Option<&Value>, max: usize) -> Read<Vec<(String, Value)>> {
    let record = read_record(value)?;
    let entries = js::entries(record);
    check(entries.len() <= max)?;
    entries
        .into_iter()
        .map(|(key, entry)| {
            check(is_id_text(key))?;
            Ok((key.clone(), entry.clone()))
        })
        .collect()
}

fn one_of_strings(options: &[&str], value: &Value) -> bool {
    value.as_str().is_some_and(|v| options.contains(&v))
}

fn read_response_values(
    spec: &Value,
    record: &Map<String, Value>,
    action_id: &str,
    stored: bool,
) -> Read<Option<Map<String, Value>>> {
    let raw_values = field(record, "values");
    if action_id == UI_BLOCK_TEXT_ACTION_ID {
        check(raw_values.is_none())?;
        return Ok(None);
    }
    match spec_type(spec) {
        "confirm" => {
            if raw_values.is_none() {
                return Ok(None);
            }
            let selects = confirm_selects(spec);
            // `new Map(...)`: a repeated select keeps the last options (normalized specs have none).
            let distinct: Vec<&str> =
                selects
                    .iter()
                    .map(|(s, _)| *s)
                    .fold(Vec::new(), |mut acc, s| {
                        if !acc.contains(&s) {
                            acc.push(s);
                        }
                        acc
                    });
            let raw = read_values(raw_values, distinct.len())?;
            let mut values = Map::new();
            for (key, entry) in raw {
                let options = selects
                    .iter()
                    .rev()
                    .find(|(s, _)| *s == key)
                    .map(|(_, o)| o);
                check(options.is_some_and(|o| one_of_strings(o, &entry)))?;
                js::insert(&mut values, &key, entry);
            }
            Ok(Some(values))
        }
        "choice" => {
            let raw = read_values(raw_values, 1)?;
            let selected = raw
                .iter()
                .find(|(k, _)| k == UI_CHOICE_VALUES_KEY)
                .map(|(_, v)| v);
            let ids: Vec<&str> = list_at(spec, "options")
                .iter()
                .map(|o| str_at(o, "id"))
                .collect();
            let multiple = spec.get("multiple") == Some(&json!(true));
            let chosen = read_array(selected, if multiple { ids.len() } else { 1 }, 1)?
                .iter()
                .map(|id| {
                    check(one_of_strings(&ids, id))?;
                    Ok(id.as_str().unwrap_or("").to_string())
                })
                .collect::<Read<Vec<_>>>()?;
            check_unique(&chosen)?;
            Ok(Some(obj(vec![(UI_CHOICE_VALUES_KEY, json!(chosen))])))
        }
        "form" => {
            let fields = list_at(spec, "fields");
            let raw = match raw_values {
                None => Vec::new(),
                some => read_values(some, fields.len())?,
            };
            for (key, _) in &raw {
                check(fields.iter().any(|f| str_at(f, "id") == key))?;
            }
            let mut values = Map::new();
            for f in fields {
                let id = str_at(f, "id");
                let secret = is_secret_form_field(f);
                let entry = if stored && secret {
                    None
                } else {
                    raw.iter().find(|(k, _)| k == id).map(|(_, v)| v)
                };
                let empty = entry == Some(&json!(""));
                if entry.is_none() || empty {
                    check(f.get("required") != Some(&json!(true)) || (stored && secret))?;
                    if empty {
                        js::insert(&mut values, id, json!(""));
                    }
                    continue;
                }
                let entry = entry.unwrap_or(&Value::Null);
                match str_at(f, "kind") {
                    "select" | "segmented" => {
                        let options: Vec<&str> = list_at(f, "options")
                            .iter()
                            .filter_map(Value::as_str)
                            .collect();
                        check(one_of_strings(&options, entry))?;
                        js::insert(&mut values, id, entry.clone());
                    }
                    "date" => {
                        check(is_ui_date(Some(entry)))?;
                        js::insert(&mut values, id, entry.clone());
                    }
                    _ => {
                        let text = read_string(Some(entry), limits::FIELD_VALUE, false)?;
                        js::insert(&mut values, id, json!(text));
                    }
                }
            }
            Ok(Some(values))
        }
        _ => {
            check(raw_values.is_none())?;
            Ok(None)
        }
    }
}

fn check_action_id(spec: &Value, action_id: &str) -> Read<()> {
    if action_id == UI_BLOCK_TEXT_ACTION_ID {
        return Ok(());
    }
    match spec_type(spec) {
        "quick_replies" => check(
            list_at(spec, "options")
                .iter()
                .any(|o| o.get("id").and_then(Value::as_str) == Some(action_id)),
        ),
        "choice" | "form" => check(action_id == UI_BLOCK_SUBMIT_ACTION_ID),
        _ => check(
            list_at(spec, "actions")
                .iter()
                .any(|a| a.get("id").and_then(Value::as_str) == Some(action_id)),
        ),
    }
}

fn read_response(spec: &Value, value: Option<&Value>, stored: bool) -> Read<Value> {
    let value = value.ok_or(Invalid)?;
    check(js::json_length(value) <= limits::RESPONSE_JSON)?;
    let record = read_record(Some(value))?;
    let action_id = field(record, "actionId")
        .and_then(Value::as_str)
        .ok_or(Invalid)?
        .to_string();
    check_action_id(spec, &action_id)?;
    let mut response = obj(vec![("actionId", json!(action_id))]);
    if let Some(values) = read_response_values(spec, record, &action_id, stored)? {
        response.insert("values".into(), Value::Object(values));
    }
    if action_id == UI_BLOCK_TEXT_ACTION_ID {
        let text = read_string(field(record, "text"), limits::FIELD_VALUE, true)?;
        response.insert("text".into(), json!(text));
    } else {
        check(field(record, "text").is_none())?;
    }
    Ok(Value::Object(response))
}

/// `validateUiBlockResponse(spec, value)`; `spec` must be normalized.
pub fn validate_ui_block_response(spec: &Value, value: &Value) -> Option<Value> {
    read_response(spec, Some(value), false).ok()
}

/// `isUiBlockResponseFor(spec, value)`.
pub fn is_ui_block_response_for(spec: &Value, value: &Value) -> bool {
    validate_ui_block_response(spec, value).is_some()
}

/// `uiBlockActionIsPrivileged(spec, actionId)`.
pub fn ui_block_action_is_privileged(spec: &Value, action_id: &str) -> bool {
    let Some(action) = actions_of(spec)
        .iter()
        .find(|a| a.get("id").and_then(Value::as_str) == Some(action_id))
    else {
        return false;
    };
    let style = action.get("style").and_then(Value::as_str);
    if style == Some("danger") || action.get("confirm") == Some(&json!(true)) {
        return true;
    }
    spec_type(spec) == "confirm"
        && spec.get("danger") == Some(&json!(true))
        && style == Some("primary")
}

/// `uiBlockHasPrivilegedAction(spec)`.
pub fn ui_block_has_privileged_action(spec: &Value) -> bool {
    actions_of(spec)
        .iter()
        .any(|a| ui_block_action_is_privileged(spec, str_at(a, "id")))
}

fn read_sender(value: Option<&Value>) -> Read<Value> {
    let record = read_record(value)?;
    check(
        is_identifier(field(record, "id"))
            && is_bounded_string(field(record, "name"), input_limits::ACCOUNT_NAME),
    )?;
    Ok(Value::Object(obj(vec![
        ("id", record["id"].clone()),
        ("name", record["name"].clone()),
    ])))
}

fn read_auto_answer(spec: &Value, value: Option<&Value>) -> Read<Value> {
    let record = read_record(value)?;
    let action_id = read_id(field(record, "actionId"))?;
    check(
        actions_of(spec)
            .iter()
            .any(|a| str_at(a, "id") == action_id),
    )?;
    let at = read_string(field(record, "at"), limits::TIMESTAMP, true)?;
    check(js::date_parses(&at))?;
    let mut auto = obj(vec![("actionId", json!(action_id)), ("at", json!(at))]);
    if let Some(done) = read_optional_boolean(field(record, "done"))? {
        auto.insert("done".into(), json!(done));
    }
    Ok(Value::Object(auto))
}

fn read_state(spec: &Value, value: Option<&Value>) -> Read<Value> {
    let record = read_record(value)?;
    let status = read_one_of(&UI_BLOCK_STATUSES, field(record, "status"))?;
    let mut state = obj(vec![("status", json!(status))]);
    if field(record, "response").is_some() {
        state.insert(
            "response".into(),
            read_response(spec, field(record, "response"), true)?,
        );
    }
    check(status != "answered" || state.contains_key("response"))?;
    if field(record, "respondedBy").is_some() {
        state.insert(
            "respondedBy".into(),
            read_sender(field(record, "respondedBy"))?,
        );
    }
    if let Some(at) = read_optional_string(field(record, "respondedAt"), limits::TIMESTAMP)? {
        state.insert("respondedAt".into(), json!(at));
    }
    if let Some(outcome) = read_optional_string(field(record, "outcome"), limits::OUTCOME)? {
        state.insert("outcome".into(), json!(outcome));
    }
    if field(record, "autoAnswer").is_some() {
        state.insert(
            "autoAnswer".into(),
            read_auto_answer(spec, field(record, "autoAnswer"))?,
        );
    }
    Ok(Value::Object(state))
}

fn read_vault_request(spec: &Value, value: Option<&Value>) -> Read<Value> {
    let record = read_record(value)?;
    check(spec_type(spec) == "form")?;
    let kind = read_one_of(&UI_VAULT_REQUEST_KINDS, field(record, "kind"))?;
    let mut request = obj(vec![("kind", json!(kind))]);
    if field(record, "saved").is_none() {
        return Ok(Value::Object(request));
    }
    let saved = read_record(field(record, "saved"))?;
    check(is_identifier(field(saved, "id")))?;
    let name = read_string(field(saved, "name"), VAULT_TEXT_LIMIT, false)?;
    let mut item = obj(vec![("id", saved["id"].clone()), ("name", json!(name))]);
    if field(saved, "brand").is_some() {
        item.insert(
            "brand".into(),
            json!(read_one_of(&VAULT_CARD_BRANDS, field(saved, "brand"))?),
        );
    }
    if let Some(last4) = field(saved, "last4") {
        check(
            last4
                .as_str()
                .is_some_and(|s| s.len() == 4 && s.bytes().all(|b| b.is_ascii_digit())),
        )?;
        item.insert("last4".into(), last4.clone());
    }
    request.insert("saved".into(), Value::Object(item));
    Ok(Value::Object(request))
}

fn read_conversation_ui_block(value: &Value) -> Read<Value> {
    let record = read_record(Some(value))?;
    check(field(record, "version").and_then(Value::as_f64) == Some(UI_BLOCK_VERSION as f64))?;
    let spec = read_spec(field(record, "spec"))?;
    let block_id = read_id(field(record, "blockId"))?;
    let state = read_state(&spec, field(record, "state"))?;
    let form = spec_type(&spec) == "form";
    let mut block = obj(vec![
        ("version", json!(UI_BLOCK_VERSION)),
        ("blockId", json!(block_id)),
        ("spec", spec.clone()),
        ("state", state),
    ]);
    if field(record, "vault").is_some() {
        block.insert(
            "vault".into(),
            read_vault_request(&spec, field(record, "vault"))?,
        );
    }
    if field(record, "apiKey") == Some(&json!(true)) && form {
        block.insert("apiKey".into(), json!(true));
    }
    if field(record, "location") == Some(&json!(true)) && form {
        block.insert("location".into(), json!(true));
    }
    Ok(Value::Object(block))
}

/// `normalizeConversationUiBlock(value)`.
pub fn normalize_conversation_ui_block(value: &Value) -> Option<Value> {
    read_conversation_ui_block(value).ok()
}

/// `isConversationUiBlock(value)`.
pub fn is_conversation_ui_block(value: &Value) -> bool {
    normalize_conversation_ui_block(value).is_some()
}

/// `clip(text, max)`: the text, or its first `max - 1` units and "…".
pub fn clip(text: &str, max: usize) -> String {
    if js::len(text) <= max {
        text.to_string()
    } else {
        format!("{}…", js::head(text, max.saturating_sub(1)))
    }
}

/// An `AgentPromptQuestion`: `{ id, header, question, isSecret, options }`.
fn question(
    id: &str,
    header: &str,
    body: &str,
    options: Option<Vec<(String, String)>>,
    is_secret: bool,
) -> Value {
    let options = match options {
        None => Value::Null,
        Some(list) => Value::Array(
            list.into_iter()
                .map(|(label, description)| {
                    json!({
                        "label": clip(&label, input_limits::PROMPT_OPTION_LABEL),
                        "description": clip(&description, input_limits::PROMPT_OPTION_DESCRIPTION),
                    })
                })
                .collect(),
        ),
    };
    Value::Object(obj(vec![
        ("id", json!(id)),
        ("header", json!(clip(header, input_limits::PROMPT_HEADER))),
        ("question", json!(clip(body, input_limits::PROMPT_QUESTION))),
        ("isSecret", json!(is_secret)),
        ("options", options),
    ]))
}

fn fitting_options(labels: &[String]) -> Option<Vec<(String, String)>> {
    (labels.len() <= input_limits::PROMPT_OPTIONS)
        .then(|| labels.iter().map(|l| (l.clone(), String::new())).collect())
}

fn list_text(labels: &[String]) -> String {
    labels
        .iter()
        .map(|l| format!("- {l}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn strings_at(value: &Value, key: &str) -> Vec<String> {
    list_at(value, key).iter().map(js::string_of).collect()
}

fn confirm_field_line(field: &Value) -> String {
    if field.get("select").is_some() {
        let first = list_at(field, "options")
            .first()
            .map(js::string_of)
            .unwrap_or_default();
        format!("{}: {first}", str_at(field, "label"))
    } else {
        format!("{}: {}", str_at(field, "label"), str_at(field, "value"))
    }
}

/// `uiBlockFallbackQuestions(spec)`: the plain questions for a client that cannot show the block.
pub fn ui_block_fallback_questions(spec: &Value) -> Vec<Value> {
    match spec_type(spec) {
        "confirm" => {
            let fields = list_at(spec, "fields");
            let details = fields
                .iter()
                .map(confirm_field_line)
                .collect::<Vec<_>>()
                .join("\n");
            let title = str_at(spec, "title");
            let preview = str_at(spec, "preview");
            let body = [title, details.as_str(), preview]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join("\n\n");
            let actions = list_at(spec, "actions")
                .iter()
                .map(|a| (str_at(a, "label").to_string(), String::new()))
                .collect();
            let mut questions = vec![question(
                UI_CONFIRM_ACTION_QUESTION_ID,
                title,
                &body,
                Some(actions),
                false,
            )];
            for field in fields {
                let Some(select) = field.get("select").and_then(Value::as_str) else {
                    continue;
                };
                let labels = strings_at(field, "options");
                let label = str_at(field, "label");
                let options = fitting_options(&labels);
                let body = if options.is_some() {
                    label.to_string()
                } else {
                    format!("{label}\n\n{}", list_text(&labels))
                };
                questions.push(question(select, label, &body, options, false));
            }
            questions
        }
        "quick_replies" => {
            let labels: Vec<String> = list_at(spec, "options")
                .iter()
                .map(|o| str_at(o, "label").to_string())
                .collect();
            let options = fitting_options(&labels);
            let title = spec
                .get("title")
                .and_then(Value::as_str)
                .map_or_else(|| labels.join(" / "), str::to_string);
            let body = if options.is_some() {
                title.clone()
            } else {
                format!("{title}\n\n{}", list_text(&labels))
            };
            vec![question(
                UI_QUICK_REPLIES_QUESTION_ID,
                &title,
                &body,
                options,
                false,
            )]
        }
        "choice" => {
            let options = list_at(spec, "options");
            let title = str_at(spec, "title");
            let labels: Vec<String> = options
                .iter()
                .map(|o| match o.get("meta").and_then(Value::as_str) {
                    None => str_at(o, "label").to_string(),
                    Some(meta) => format!("{} ({meta})", str_at(o, "label")),
                })
                .collect();
            let multiple = spec.get("multiple") == Some(&json!(true));
            let plain: Vec<String> = options
                .iter()
                .map(|o| str_at(o, "label").to_string())
                .collect();
            if !multiple && fitting_options(&plain).is_some() {
                let described = options
                    .iter()
                    .map(|o| {
                        (
                            str_at(o, "label").to_string(),
                            str_at(o, "meta").to_string(),
                        )
                    })
                    .collect();
                return vec![question(
                    UI_CHOICE_QUESTION_ID,
                    title,
                    title,
                    Some(described),
                    false,
                )];
            }
            vec![question(
                UI_CHOICE_QUESTION_ID,
                title,
                &format!("{title}\n\n{}", list_text(&labels)),
                None,
                false,
            )]
        }
        "form" => list_at(spec, "fields")
            .iter()
            .enumerate()
            .map(|(index, field)| {
                let id = str_at(field, "id");
                let label = field.get("label").and_then(Value::as_str).unwrap_or(id);
                let title = str_at(spec, "title");
                let titled = |body: String| {
                    if index == 0 && title != body {
                        format!("{title}\n\n{body}")
                    } else {
                        body
                    }
                };
                match str_at(field, "kind") {
                    "select" | "segmented" => {
                        let labels = strings_at(field, "options");
                        let options = fitting_options(&labels);
                        let body = if options.is_some() {
                            label.to_string()
                        } else {
                            format!("{label}\n\n{}", list_text(&labels))
                        };
                        question(id, label, &titled(body), options, false)
                    }
                    "date" => question(
                        id,
                        label,
                        &titled(format!("{label} (YYYY-MM-DD)")),
                        None,
                        false,
                    ),
                    _ => question(
                        id,
                        label,
                        &titled(label.to_string()),
                        None,
                        is_secret_form_field(field),
                    ),
                }
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// `answers[id] ?? []` as strings.
fn answers_for<'a>(answers: &'a Value, id: &str) -> Vec<&'a str> {
    answers
        .get(id)
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

fn match_label<'a>(items: &'a [Value], answer: &str) -> Option<&'a Value> {
    let text = js::trim(answer);
    let lower = js::lower(text);
    items
        .iter()
        .find(|i| str_at(i, "label") == text)
        .or_else(|| items.iter().find(|i| folded(str_at(i, "label")) == lower))
        .or_else(|| items.iter().find(|i| str_at(i, "id") == text))
}

fn match_option<'a>(options: &[&'a str], answer: &str) -> Option<&'a str> {
    let text = js::lower(js::trim(answer));
    options.iter().copied().find(|o| folded(o) == text)
}

fn choice_options_in<'a>(options: &'a [Value], answer: &str) -> Option<Vec<&'a Value>> {
    if js::trim(answer).is_empty() {
        return Some(Vec::new());
    }
    if let Some(whole) = match_label(options, answer) {
        return Some(vec![whole]);
    }
    let mut found = Vec::new();
    for line in answer.split('\n') {
        if js::trim(line).is_empty() {
            continue;
        }
        if let Some(option) = match_label(options, line) {
            found.push(option);
            continue;
        }
        for token in line.split([',', ';']) {
            if js::trim(token).is_empty() {
                continue;
            }
            found.push(match_label(options, token)?);
        }
    }
    Some(found)
}

fn answers_text(questions: &[Value], answers: &Value) -> String {
    questions
        .iter()
        .filter(|q| q.get("isSecret") != Some(&json!(true)))
        .filter_map(|q| {
            let given: Vec<&str> = answers_for(answers, str_at(q, "id"))
                .into_iter()
                .filter(|a| !js::trim(a).is_empty())
                .collect();
            (!given.is_empty()).then(|| format!("{}: {}", str_at(q, "header"), given.join(", ")))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn first_answer<'a>(answers: &'a Value, id: &str) -> Option<&'a str> {
    answers_for(answers, id)
        .into_iter()
        .find(|a| !js::trim(a).is_empty())
}

fn structured_response(spec: &Value, answers: &Value) -> Option<Value> {
    match spec_type(spec) {
        "confirm" => {
            let answer = first_answer(answers, UI_CONFIRM_ACTION_QUESTION_ID)?;
            let action = match_label(list_at(spec, "actions"), answer)?;
            let mut values = Map::new();
            for (select, options) in confirm_selects(spec) {
                let Some(given) = first_answer(answers, select) else {
                    continue;
                };
                let option = match_option(&options, given)?;
                js::insert(&mut values, select, json!(option));
            }
            let id = str_at(action, "id");
            Some(if values.is_empty() {
                json!({ "actionId": id })
            } else {
                json!({ "actionId": id, "values": values })
            })
        }
        "quick_replies" => {
            let answer = first_answer(answers, UI_QUICK_REPLIES_QUESTION_ID)?;
            let option = match_label(list_at(spec, "options"), answer)?;
            Some(json!({ "actionId": str_at(option, "id") }))
        }
        "choice" => {
            let options = list_at(spec, "options");
            let mut ids: Vec<String> = Vec::new();
            for answer in answers_for(answers, UI_CHOICE_QUESTION_ID) {
                for option in choice_options_in(options, answer)? {
                    let id = str_at(option, "id").to_string();
                    if !ids.contains(&id) {
                        ids.push(id);
                    }
                }
            }
            Some(
                json!({ "actionId": UI_BLOCK_SUBMIT_ACTION_ID, "values": { (UI_CHOICE_VALUES_KEY): ids } }),
            )
        }
        "form" => {
            let mut values = Map::new();
            for field in list_at(spec, "fields") {
                let id = str_at(field, "id");
                let Some(given) = first_answer(answers, id) else {
                    continue;
                };
                match str_at(field, "kind") {
                    "select" | "segmented" => {
                        let options: Vec<&str> = list_at(field, "options")
                            .iter()
                            .filter_map(Value::as_str)
                            .collect();
                        let option = match_option(&options, given)?;
                        js::insert(&mut values, id, json!(option));
                    }
                    "date" => js::insert(&mut values, id, json!(js::trim(given))),
                    _ => js::insert(&mut values, id, json!(given)),
                }
            }
            Some(json!({ "actionId": UI_BLOCK_SUBMIT_ACTION_ID, "values": values }))
        }
        _ => None,
    }
}

/// `uiBlockResponseFromAnswers(spec, answers)`: the block answer read from plain question answers
/// (`answers` is `Record<string, string[]>`). A structured answer when it fits the block, else a text answer.
pub fn ui_block_response_from_answers(spec: &Value, answers: &Value) -> Option<Value> {
    let questions = ui_block_fallback_questions(spec);
    let text = answers_text(&questions, answers);
    let secret_given = questions.iter().any(|q| {
        q.get("isSecret") == Some(&json!(true))
            && answers_for(answers, str_at(q, "id"))
                .iter()
                .any(|a| !js::trim(a).is_empty())
    });
    if text.is_empty() && !secret_given {
        return None;
    }
    if let Some(structured) = structured_response(spec, answers)
        && let Some(valid) = validate_ui_block_response(spec, &structured)
    {
        return Some(valid);
    }
    let single = match questions.as_slice() {
        [only] if only.get("isSecret") != Some(&json!(true)) => {
            js::trim(&answers_for(answers, str_at(only, "id")).join("\n")).to_string()
        }
        _ => String::new(),
    };
    let chosen = if single.is_empty() { text } else { single };
    Some(json!({ "actionId": UI_BLOCK_TEXT_ACTION_ID, "text": clip(&chosen, limits::FIELD_VALUE) }))
}

/// `uiConfirmPreviewEditable(spec)`.
pub fn ui_confirm_preview_editable(spec: &Value) -> bool {
    spec_type(spec) == "confirm"
        && spec.get("preview").is_some()
        && list_at(spec, "actions")
            .iter()
            .any(|a| str_at(a, "id") == UI_CONFIRM_EDIT_ACTION_ID)
}

/// The result of `uiConfirmPreviewEdit`: the answers without the preview answer, and the edited preview.
#[derive(Debug, Clone, PartialEq)]
pub struct PreviewEdit {
    pub answers: Value,
    pub preview: Option<String>,
}

/// `uiConfirmPreviewEdit(spec, answers)`: takes the edited preview (answer `_preview`) out of the answers; `None`
/// when the edit is not allowed or not a usable text.
pub fn ui_confirm_preview_edit(spec: &Value, answers: &Value) -> Option<PreviewEdit> {
    let mut rest = Map::new();
    let mut edit = None;
    for (key, value) in answers.as_object().map(js::entries).unwrap_or_default() {
        if key == UI_CONFIRM_PREVIEW_ANSWER_ID {
            edit = Some(value);
        } else {
            rest.insert(key.clone(), value.clone());
        }
    }
    let rest = Value::Object(rest);
    let Some(edit) = edit else {
        return Some(PreviewEdit {
            answers: rest,
            preview: None,
        });
    };
    let list = edit.as_array().map(Vec::as_slice).unwrap_or(&[]);
    if spec_type(spec) != "confirm" || !ui_confirm_preview_editable(spec) || list.len() > 1 {
        return None;
    }
    let text = list.first().and_then(Value::as_str)?;
    if js::len(text) > limits::PREVIEW || js::trim(text).is_empty() {
        return None;
    }
    let preview =
        (Some(text) != spec.get("preview").and_then(Value::as_str)).then(|| text.to_string());
    Some(PreviewEdit {
        answers: rest,
        preview,
    })
}

/// `uiConfirmAnswersWithPreview(spec, response, preview)`.
pub fn ui_confirm_answers_with_preview(
    spec: &Value,
    response: &Value,
    preview: Option<&str>,
) -> Value {
    let mut answers = ui_block_answers_from_response(spec, response);
    let changed = preview.is_some_and(|p| {
        spec_type(spec) == "confirm" && Some(p) != spec.get("preview").and_then(Value::as_str)
    });
    if changed && let Some(map) = answers.as_object_mut() {
        js::insert(
            map,
            UI_CONFIRM_PREVIEW_ANSWER_ID,
            json!([preview.unwrap_or("")]),
        );
    }
    answers
}

fn label_for<'a>(items: &'a [Value], id: &'a Value) -> String {
    items
        .iter()
        .find(|i| i.get("id") == Some(id))
        .and_then(|i| i.get("label"))
        .map_or_else(|| js::string_of(id), js::string_of)
}

/// `uiBlockAnswersFromResponse(spec, response)`: the plain question answers that a block answer stands for.
pub fn ui_block_answers_from_response(spec: &Value, response: &Value) -> Value {
    let action_id = str_at(response, "actionId");
    if action_id == UI_BLOCK_TEXT_ACTION_ID {
        let mut answers = Map::new();
        if let Some(first) = ui_block_fallback_questions(spec).first() {
            let text = response.get("text").and_then(Value::as_str).unwrap_or("");
            js::insert(&mut answers, str_at(first, "id"), json!([text]));
        }
        return Value::Object(answers);
    }
    let empty = Map::new();
    let values = response
        .get("values")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let mut answers = Map::new();
    match spec_type(spec) {
        "confirm" => {
            let label = label_for(list_at(spec, "actions"), &response["actionId"]);
            js::insert(&mut answers, UI_CONFIRM_ACTION_QUESTION_ID, json!([label]));
            for (key, value) in js::entries(values) {
                js::insert(&mut answers, key, json!([js::string_of(value)]));
            }
        }
        "quick_replies" => {
            let label = label_for(list_at(spec, "options"), &response["actionId"]);
            js::insert(&mut answers, UI_QUICK_REPLIES_QUESTION_ID, json!([label]));
        }
        "choice" => {
            let options = list_at(spec, "options");
            let ids = values
                .get(UI_CHOICE_VALUES_KEY)
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let labels: Vec<String> = ids.iter().map(|id| label_for(options, id)).collect();
            let value = if spec.get("multiple") == Some(&json!(true)) {
                json!([labels.join("\n")])
            } else {
                json!(labels)
            };
            js::insert(&mut answers, UI_CHOICE_QUESTION_ID, value);
        }
        "form" => {
            for field in list_at(spec, "fields") {
                let id = str_at(field, "id");
                match values.get(id) {
                    None => {}
                    Some(Value::String(s)) if s.is_empty() => {}
                    Some(value) => js::insert(&mut answers, id, json!([js::string_of(value)])),
                }
            }
        }
        _ => {}
    }
    Value::Object(answers)
}

/// `items.join(", ")`, the default list of [`ui_block_outcome_text_with`].
pub fn comma_list(items: &[String]) -> String {
    items.join(", ")
}

/// `uiBlockOutcomeText(spec, response)` with the default list.
pub fn ui_block_outcome_text(spec: &Value, response: &Value) -> String {
    ui_block_outcome_text_with(spec, response, &comma_list)
}

/// `uiBlockOutcomeText(spec, response, list)`: the one-line summary of an answer, as the chat shows it.
pub fn ui_block_outcome_text_with(
    spec: &Value,
    response: &Value,
    list: &dyn Fn(&[String]) -> String,
) -> String {
    if str_at(response, "actionId") == UI_BLOCK_TEXT_ACTION_ID {
        let text = response.get("text").and_then(Value::as_str).unwrap_or("");
        return clip(text, limits::OUTCOME);
    }
    let empty = Map::new();
    let values = response
        .get("values")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let text = match spec_type(spec) {
        "quick_replies" => label_for(list_at(spec, "options"), &response["actionId"]),
        "choice" => {
            let options = list_at(spec, "options");
            let ids = values
                .get(UI_CHOICE_VALUES_KEY)
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            list(
                &ids.iter()
                    .map(|id| label_for(options, id))
                    .collect::<Vec<_>>(),
            )
        }
        "form" => list(
            &list_at(spec, "fields")
                .iter()
                .filter_map(|field| {
                    let id = str_at(field, "id");
                    let value = values.get(id)?;
                    if is_secret_form_field(field) || value == &json!("") {
                        return None;
                    }
                    let label = field.get("label").and_then(Value::as_str).unwrap_or(id);
                    Some(format!("{label}: {}", js::string_of(value)))
                })
                .collect::<Vec<_>>(),
        ),
        _ => {
            let label = label_for(list_at(spec, "actions"), &response["actionId"]);
            let details = list(
                &js::entries(values)
                    .into_iter()
                    .map(|(_, value)| match value {
                        Value::Array(items) => {
                            list(&items.iter().map(js::string_of).collect::<Vec<_>>())
                        }
                        other => js::string_of(other),
                    })
                    .collect::<Vec<_>>(),
            );
            if details.is_empty() {
                label
            } else {
                format!("{label} · {details}")
            }
        }
    };
    clip(&text, limits::OUTCOME)
}
