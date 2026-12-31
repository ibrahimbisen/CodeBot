//! The request envelope of the scoped channels and the payload decoders of this module, with Electron's error texts:
//! `parseAgentRequest` and `requireString` (src/main/ipc/agent-inputs.ts, validation.ts) and the `parse*` decoders of
//! packages/contracts (`ipc-agent-admin.ts`, `ipc-browser-profiles.ts`, `ipc-browser-proxies.ts`,
//! `ipc-agent-instructions.ts`, `ipc-replies.ts`, `ipc-working-style.ts`).
//!
//! Electron decodes the payload before it routes the call (`agentRequest(decode)`), so a decoder error comes first.
//! Then [`scoped`] answers only the local server: a call for another server takes the remote branch (`remote.rs`, the
//! same decoders) when the channel has one here, and is refused otherwise (as the Tauri shell refuses it before the
//! core, `require_local_server`).
use codebot_runtime::js_text::{js_trim, utf16_len};
use serde_json::{Map, Value, json};

use super::fail::{Failure, Outcome};
use crate::app_prefs::{AGENT_PROVIDERS, BUSY_MESSAGE_MODES, is_agent_model};

/// `INPUT_LIMITS.identifier`.
pub const IDENTIFIER_LIMIT: usize = 128;
/// `LOCAL_SERVER_ID`.
pub const LOCAL_SERVER_ID: &str = "local";
/// The refusal of another server (the Tauri shell's `text::REMOTE_SERVER_NOT_FOUND`).
pub const REMOTE_SERVER_NOT_FOUND: &str = "Remote server not found.";
/// `AGENT_BACKUP_MODEL_LIMIT`.
pub const AGENT_BACKUP_MODEL_LIMIT: usize = 8;
/// `AGENT_DEFAULTS_MAX_AGENTS` (team-protocol/agent-defaults-v1.ts).
pub const AGENT_DEFAULTS_MAX_AGENTS: usize = 1_000;
/// `AGENT_DEFAULT_KEYS`.
pub const AGENT_DEFAULT_KEYS: [&str; 3] = ["allowAutomation", "allowNewChat", "quickAcknowledgement"];
/// `AGENT_DEFAULT_SETTING_KEYS`.
pub const AGENT_DEFAULT_SETTING_KEYS: [&str; 4] =
    ["allowAutomation", "allowNewChat", "quickAcknowledgement", "busyMessageMode"];
/// `AGENT_DEFAULT_CHOICES`.
pub const AGENT_DEFAULT_CHOICES: [&str; 3] = ["default", "on", "off"];
/// `AGENT_ACCESS_MODES`.
pub const AGENT_ACCESS_MODES: [&str; 2] = ["full", "workspace"];
/// `AGENT_REASONING_EFFORTS`.
pub const AGENT_REASONING_EFFORTS: [&str; 8] = ["none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra"];
/// `PROJECT_LIMITS.replyRule`.
pub const REPLY_RULE_LIMIT: usize = 2_000;
/// `WORKING_STYLE_LIMIT`.
pub const WORKING_STYLE_LIMIT: usize = 8_000;
pub const THREADS_WHEN_ASKED: &str = "when-asked";
pub const THREADS_WHEN_HELPFUL: &str = "when-helpful";
pub const THREAD_OPENINGS: &[&str] = &[THREADS_WHEN_ASKED, THREADS_WHEN_HELPFUL];
/// `INPUT_LIMITS.agentInstructionsFile`.
pub const AGENT_INSTRUCTIONS_FILE_LIMIT: usize = 32_000;
/// `AGENT_INSTRUCTIONS_READ_LIMIT`: `INPUT_LIMITS.agentInstructionsFile * 8`.
pub const AGENT_INSTRUCTIONS_READ_LIMIT: usize = AGENT_INSTRUCTIONS_FILE_LIMIT * 8;

/// `isDynamicRecord`: a plain object (not an array, not null).
pub fn record(value: &Value) -> Option<&Map<String, Value>> {
    value.as_object()
}

/// `isString(value) && value.length <= maximum` (UTF-16 units).
pub fn bounded_string(value: Option<&Value>, maximum: usize) -> Option<&str> {
    value.and_then(Value::as_str).filter(|text| utf16_len(text) <= maximum)
}

/// `isNullableBoundedString`: `Some(None)` for null.
pub fn nullable_bounded_string(value: Option<&Value>, maximum: usize) -> Option<Option<&str>> {
    match value {
        Some(Value::Null) => Some(None),
        other => bounded_string(other, maximum).map(Some),
    }
}

/// `isIdentifier`: a string of 1 to 128 UTF-16 units.
pub fn identifier(value: Option<&Value>) -> Option<&str> {
    bounded_string(value, IDENTIFIER_LIMIT).filter(|text| !text.is_empty())
}

/// `isBoolean`.
pub fn boolean(value: Option<&Value>) -> Option<bool> {
    value.and_then(Value::as_bool)
}

/// `isOneOf(list, value)` for texts.
pub fn one_of<'a>(list: &[&str], value: Option<&'a Value>) -> Option<&'a str> {
    value.and_then(Value::as_str).filter(|text| list.contains(text))
}

/// `requireString(value, field, maxLength)`.
pub fn require_string(value: Option<&Value>, field: &str, max_length: usize) -> Outcome<String> {
    let Some(text) = value.and_then(Value::as_str).filter(|text| !js_trim(text).is_empty()) else {
        return Err(Failure::invalid(format!("{field} is required.")));
    };
    if utf16_len(text) > max_length {
        return Err(Failure::invalid(format!("{field} is too long.")));
    }
    Ok(text.to_owned())
}

/// `parseAgentRequest`: the server id and the payload (`undefined` is null).
pub fn envelope(params: &Value) -> Outcome<(String, Value)> {
    let Some(object) = record(params) else { return Err(Failure::invalid("Invalid agent request.")) };
    let server = require_string(object.get("serverId"), "serverId", IDENTIFIER_LIMIT)?;
    Ok((server, object.get("payload").cloned().unwrap_or(Value::Null)))
}

fn local_only(server: &str) -> Outcome<()> {
    if server == LOCAL_SERVER_ID { Ok(()) } else { Err(Failure::text(REMOTE_SERVER_NOT_FOUND)) }
}

/// `scopedHandler(decode, …)` up to its local branch: the envelope, the payload decoder, then the server.
pub fn scoped<T>(params: &Value, decode: impl FnOnce(&Value) -> Outcome<T>) -> Outcome<T> {
    let (server, payload) = envelope(params)?;
    let decoded = decode(&payload)?;
    local_only(&server)?;
    Ok(decoded)
}

/// `scopedQueryHandler(…)` up to its local branch (`agentScope`: the payload is not read).
pub fn scoped_query(params: &Value) -> Outcome<()> {
    let (server, _) = envelope(params)?;
    local_only(&server)
}

/// `requireString(value, "agentId")` / `parseAgentId`.
pub fn agent_id(payload: &Value) -> Outcome<String> {
    require_string(Some(payload), "agentId", IDENTIFIER_LIMIT)
}

fn invalid<T>(message: &str) -> Outcome<T> {
    Err(Failure::invalid(message))
}

/// `isAgentProvider`.
pub fn agent_provider(value: Option<&Value>) -> Option<&str> {
    one_of(&AGENT_PROVIDERS, value)
}

/// `isProviderAccountId`: `^(?:default|a[0-9a-f]{16})$`.
pub fn is_provider_account_id(value: &Value) -> bool {
    value.as_str().is_some_and(|id| {
        id == "default"
            || (id.len() == 17
                && id.starts_with('a')
                && id[1..].bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
    })
}

/// `isAgentModelChoice`.
pub fn is_agent_model_choice(value: &Value) -> bool {
    record(value).is_some_and(|choice| {
        agent_provider(choice.get("provider")).is_some()
            && is_agent_model(choice.get("model"))
            && choice.get("providerAccountId").is_none_or(is_provider_account_id)
    })
}

/// `copyModelChoice`: `{provider, model, providerAccountId?}`.
pub fn copy_model_choice(choice: &Map<String, Value>) -> Value {
    let mut copy = Map::new();
    copy.insert("provider".into(), choice.get("provider").cloned().unwrap_or(Value::Null));
    copy.insert("model".into(), choice.get("model").cloned().unwrap_or(Value::Null));
    if let Some(account) = choice.get("providerAccountId") {
        copy.insert("providerAccountId".into(), account.clone());
    }
    Value::Object(copy)
}

/// `isAgentBackupModels`.
fn is_agent_backup_models(value: &Value) -> bool {
    record(value).is_some_and(|models| {
        boolean(models.get("automatic")).is_some()
            && models
                .get("order")
                .and_then(Value::as_array)
                .is_some_and(|order| order.len() <= AGENT_BACKUP_MODEL_LIMIT && order.iter().all(is_agent_model_choice))
    })
}

/// `decodeBackupModels`.
pub fn decode_backup_models(value: Option<&Value>) -> Outcome<Value> {
    let Some(value) = value else { return invalid("Invalid backup models.") };
    if value.is_null() {
        return Ok(Value::Null);
    }
    if !is_agent_backup_models(value) {
        return invalid("Invalid backup models.");
    }
    let order: Vec<Value> =
        value["order"].as_array().into_iter().flatten().filter_map(Value::as_object).map(copy_model_choice).collect();
    Ok(json!({ "automatic": value["automatic"], "order": order }))
}

/// `isBusyMessageMode`.
pub fn busy_message_mode(value: Option<&Value>) -> Option<&str> {
    one_of(&BUSY_MESSAGE_MODES, value)
}

/// `parseUpdateAgentAdminSettingsInput`.
pub fn update_agent_admin_settings(value: &Value) -> Outcome<Value> {
    const TEXT: &str = "Invalid agent settings update.";
    let Some(input) = record(value) else { return invalid(TEXT) };
    let Some(agent_id) = identifier(input.get("agentId")) else { return invalid(TEXT) };
    let access = input.get("access");
    let auto_approve = input.get("autoApprove");
    if access.is_some_and(|access| one_of(&AGENT_ACCESS_MODES, Some(access)).is_none())
        || auto_approve.is_some_and(|flag| !flag.is_boolean())
        || (access.is_none() && auto_approve.is_none())
    {
        return invalid(TEXT);
    }
    let mut out = Map::new();
    out.insert("agentId".into(), json!(agent_id));
    if let Some(access) = access {
        out.insert("access".into(), access.clone());
    }
    if let Some(flag) = auto_approve {
        out.insert("autoApprove".into(), flag.clone());
    }
    Ok(Value::Object(out))
}

/// `parseUpdateAgentHostSettingsInput`.
pub fn update_agent_host_settings(value: &Value) -> Outcome<Value> {
    const TEXT: &str = "Invalid agent settings update.";
    let Some(input) = record(value) else { return invalid(TEXT) };
    let Some(agent_id) = identifier(input.get("agentId")) else { return invalid(TEXT) };
    let computer_use = input.get("computerUse");
    let allow_automation = input.get("allowAutomation");
    let busy = input.get("busyMessageMode");
    if computer_use.is_some_and(|flag| !flag.is_boolean())
        || allow_automation.is_some_and(|flag| !flag.is_boolean())
        || busy.is_some_and(|mode| !mode.is_null() && busy_message_mode(Some(mode)).is_none())
        || (computer_use.is_none() && allow_automation.is_none() && busy.is_none())
    {
        return invalid(TEXT);
    }
    let mut out = Map::new();
    out.insert("agentId".into(), json!(agent_id));
    if let Some(flag) = computer_use {
        out.insert("computerUse".into(), flag.clone());
    }
    if let Some(flag) = allow_automation {
        out.insert("allowAutomation".into(), flag.clone());
    }
    if let Some(mode) = busy {
        out.insert("busyMessageMode".into(), mode.clone());
    }
    Ok(Value::Object(out))
}

/// `parseUpdateAgentBackupModelsInput`.
pub fn update_agent_backup_models(value: &Value) -> Outcome<Value> {
    let Some(input) = record(value) else { return invalid("Invalid backup models.") };
    let Some(agent_id) = identifier(input.get("agentId")) else { return invalid("Invalid backup models.") };
    Ok(json!({ "agentId": agent_id, "backupModels": decode_backup_models(input.get("backupModels"))? }))
}

/// The decoders of one agent id and one flag: `parseUpdateAgentNewChatInput`, `parseUpdateAgentPlanCardInput`,
/// `parseUpdateAgentBuiltinMemoryInput`.
fn agent_flag(value: &Value, flag: &str, text: &str) -> Outcome<Value> {
    let Some(input) = record(value) else { return invalid(text) };
    let (Some(agent_id), Some(on)) = (identifier(input.get("agentId")), boolean(input.get(flag))) else {
        return invalid(text);
    };
    let mut out = Map::new();
    out.insert("agentId".into(), json!(agent_id));
    out.insert(flag.into(), json!(on));
    Ok(Value::Object(out))
}

pub fn update_agent_new_chat(value: &Value) -> Outcome<Value> {
    agent_flag(value, "allowNewChat", "Invalid new chat setting.")
}

pub fn update_agent_plan_card(value: &Value) -> Outcome<Value> {
    agent_flag(value, "quickAcknowledgement", "Invalid plan card setting.")
}

pub fn update_agent_builtin_memory(value: &Value) -> Outcome<Value> {
    agent_flag(value, "memory", "Invalid memory setting.")
}

/// `parseUpdateAgentFastModeInput`.
pub fn update_agent_fast_mode(value: &Value) -> Outcome<Value> {
    const TEXT: &str = "Invalid fast mode setting.";
    let Some(input) = record(value) else { return invalid(TEXT) };
    let (Some(agent_id), Some(fast)) = (identifier(input.get("agentId")), boolean(input.get("fastMode"))) else {
        return invalid(TEXT);
    };
    let ultrafast = input.get("ultrafast");
    if ultrafast.is_some_and(|flag| !flag.is_boolean()) {
        return invalid(TEXT);
    }
    let mut out = Map::new();
    out.insert("agentId".into(), json!(agent_id));
    out.insert("fastMode".into(), json!(fast));
    if fast && ultrafast == Some(&Value::Bool(true)) {
        out.insert("ultrafast".into(), json!(true));
    }
    Ok(Value::Object(out))
}

/// `isPlanStartAfterMs`.
pub fn is_plan_start_after_ms(value: &Value) -> bool {
    value.is_null() || safe_integer(value).is_some_and(|ms| ms % 1_000 == 0 && (5_000..=2_147_483_647).contains(&ms))
}

/// `isAutomationRunsPerHour`.
pub fn is_automation_runs_per_hour(value: &Value) -> bool {
    safe_integer(value).is_some_and(|runs| (1..=10_000).contains(&runs))
}

/// `Number.isSafeInteger(value)`.
fn safe_integer(value: &Value) -> Option<i64> {
    let number = value.as_f64()?;
    (number.fract() == 0.0 && number.abs() <= 9_007_199_254_740_991.0).then_some(number as i64)
}

/// `parseUpdateAgentDefaultsInput`.
pub fn update_agent_defaults(value: &Value) -> Outcome<Value> {
    const TEXT: &str = "Invalid agent defaults.";
    let Some(input) = record(value) else { return invalid(TEXT) };
    let mut out = Map::new();
    for key in AGENT_DEFAULT_KEYS {
        match input.get(key) {
            None => {}
            Some(Value::Bool(flag)) => {
                out.insert(key.into(), json!(flag));
            }
            Some(_) => return invalid(TEXT),
        }
    }
    if let Some(ms) = input.get("planStartAfterMs") {
        if !is_plan_start_after_ms(ms) {
            return invalid(TEXT);
        }
        out.insert("planStartAfterMs".into(), safe_integer(ms).map_or(Value::Null, Value::from));
    }
    if let Some(runs) = input.get("automationRunsPerHour") {
        if !is_automation_runs_per_hour(runs) {
            return invalid(TEXT);
        }
        out.insert("automationRunsPerHour".into(), safe_integer(runs).map_or(Value::Null, Value::from));
    }
    if let Some(flag) = input.get("commitCoAuthor") {
        if !flag.is_boolean() {
            return invalid(TEXT);
        }
        out.insert("commitCoAuthor".into(), flag.clone());
    }
    if let Some(mode) = input.get("busyMessageMode") {
        if busy_message_mode(Some(mode)).is_none() {
            return invalid(TEXT);
        }
        out.insert("busyMessageMode".into(), mode.clone());
    }
    Ok(Value::Object(out))
}

/// `parseSetAgentDefaultChoiceInput`.
pub fn set_agent_default_choice(value: &Value) -> Outcome<Value> {
    const TEXT: &str = "Invalid agent default choice.";
    let Some(input) = record(value) else { return invalid(TEXT) };
    let Some(agent_ids) = input.get("agentIds").and_then(Value::as_array) else { return invalid(TEXT) };
    if agent_ids.len() > AGENT_DEFAULTS_MAX_AGENTS || !agent_ids.iter().all(|id| identifier(Some(id)).is_some()) {
        return invalid(TEXT);
    }
    let (Some(setting), Some(choice)) = (
        one_of(&AGENT_DEFAULT_SETTING_KEYS, input.get("setting")),
        one_of(&AGENT_DEFAULT_CHOICES, input.get("choice")),
    ) else {
        return invalid(TEXT);
    };
    Ok(json!({ "agentIds": agent_ids, "setting": setting, "choice": choice }))
}

/// `parseReplyRuleSettings` (reply-rule-preference-store.ts): `{rule}` with the text trimmed and cut at the limit.
pub fn reply_rule_settings(value: &Value) -> Outcome<Value> {
    let rule = record(value).and_then(|input| nullable_bounded_string(input.get("rule"), REPLY_RULE_LIMIT));
    match rule {
        None => invalid("A reply rule is a text or null."),
        Some(None) => Ok(json!({ "rule": null })),
        Some(Some(text)) => {
            let rule = codebot_runtime::js_text::utf16_head(js_trim(text), REPLY_RULE_LIMIT);
            Ok(json!({ "rule": codebot_runtime::thread_lifecycle::provider::stored_reply_rule(Some(rule.as_str())) }))
        }
    }
}

/// `parseWorkingStyleSettings` (working-style-preference-store.ts): `{style}` with the text trimmed.
pub fn working_style_settings(value: &Value) -> Outcome<Value> {
    let style = record(value).and_then(|input| nullable_bounded_string(input.get("style"), WORKING_STYLE_LIMIT));
    match style {
        None => invalid(super::texts::WORKING_STYLE_INVALID),
        Some(None) => Ok(json!({ "style": null })),
        Some(Some(text)) => Ok(json!({ "style": js_trim(text) })),
    }
}

pub fn thread_opening_settings(value: &Value) -> Outcome<Value> {
    match record(value).and_then(|input| one_of(THREAD_OPENINGS, input.get("opening"))) {
        None => invalid(super::texts::THREAD_OPENING_INVALID),
        Some(opening) => Ok(json!({ "opening": opening })),
    }
}

/// `parseTurnStepDetailsInput` (reply-handlers.ts).
pub fn turn_step_details(value: &Value) -> Outcome<(String, String)> {
    let Some(input) = record(value) else { return invalid("A turn is required.") };
    let agent_id = require_string(input.get("agentId"), "agentId", IDENTIFIER_LIMIT)?;
    let turn_id = require_string(input.get("turnId"), "turnId", IDENTIFIER_LIMIT)?;
    Ok((agent_id, turn_id))
}

/// `parseSaveAgentInstructionsInput`.
pub fn save_agent_instructions(value: &Value) -> Outcome<(String, String, String)> {
    const TEXT: &str = "Invalid agent instructions input.";
    let Some(input) = record(value) else { return invalid(TEXT) };
    let (Some(agent_id), Some(text), Some(expected)) = (
        identifier(input.get("agentId")),
        bounded_string(input.get("text"), AGENT_INSTRUCTIONS_FILE_LIMIT),
        bounded_string(input.get("expected"), AGENT_INSTRUCTIONS_READ_LIMIT),
    ) else {
        return invalid(TEXT);
    };
    Ok((agent_id.to_owned(), text.to_owned(), expected.to_owned()))
}

/// `decodeBrowserComputerSharing`.
pub fn browser_computer_sharing(value: &Value) -> Outcome<bool> {
    match record(value).and_then(|input| boolean(input.get("sharing"))) {
        Some(sharing) => Ok(sharing),
        None => invalid("Invalid computer sharing."),
    }
}

/// `isBrowserProfileId` / `isBrowserProxyId`: 32 lower-case hex digits.
pub fn hex_id(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .filter(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
}

/// `isAgentBrowserProfile` then `decodeAgentBrowserProfile`.
pub fn agent_browser_profile(value: Option<&Value>) -> Outcome<Value> {
    const TEXT: &str = "Invalid browser profile.";
    let Some(profile) = value.and_then(record) else { return invalid(TEXT) };
    match profile.get("kind").and_then(Value::as_str) {
        Some(kind @ ("shared" | "agent")) if profile.len() == 1 => Ok(json!({ "kind": kind })),
        Some("profile") if profile.len() == 2 => match hex_id(profile.get("profileId")) {
            Some(id) => Ok(json!({ "kind": "profile", "profileId": id })),
            None => invalid(TEXT),
        },
        _ => invalid(TEXT),
    }
}

/// `parseUpdateAgentBrowserProfileInput`.
pub fn update_agent_browser_profile(value: &Value) -> Outcome<Value> {
    let Some(input) = record(value) else { return invalid("Invalid browser profile.") };
    let Some(agent_id) = identifier(input.get("agentId")) else { return invalid("Invalid browser profile.") };
    Ok(json!({ "agentId": agent_id, "profile": agent_browser_profile(input.get("profile"))? }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_envelope_comes_first_then_the_payload_then_the_server() {
        let decode = |payload: &Value| agent_id(payload);
        assert_eq!(scoped(&json!("x"), decode).unwrap_err().message, "Invalid agent request.");
        assert_eq!(scoped(&json!({ "payload": "a" }), decode).unwrap_err().message, "serverId is required.");
        assert_eq!(
            scoped(&json!({ "serverId": "srv", "payload": 1 }), decode).unwrap_err().message,
            "agentId is required."
        );
        assert_eq!(
            scoped(&json!({ "serverId": "srv", "payload": "a" }), decode).unwrap_err().message,
            REMOTE_SERVER_NOT_FOUND
        );
        assert_eq!(scoped(&json!({ "serverId": "local", "payload": "a" }), decode).unwrap(), "a");
        assert!(scoped(&json!({ "serverId": "local", "payload": "a" }), decode).is_ok());
        assert_eq!(scoped_query(&json!({ "serverId": "local", "payload": 5 })), Ok(()));
    }

    #[test]
    fn provider_accounts() {
        assert!(is_provider_account_id(&json!("default")));
        assert!(is_provider_account_id(&json!("a0123456789abcdef")));
        assert!(!is_provider_account_id(&json!("a0123456789ABCDEF")));
        assert!(!is_provider_account_id(&json!("a0123456789abcde")));
        assert!(!is_provider_account_id(&json!(1)));
    }
}
