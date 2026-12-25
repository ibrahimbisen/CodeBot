//! The agent settings in a transfer file (`src/main/instance-transfer-preferences.ts`): `readPreferences` for the
//! export and `applyPreferences` for the import, with the same calls in the same order and the same warnings.
use codebot_agent_host::contracts::is_agent_backup_models;
use codebot_app_catalog::agent_text::source_text;
use codebot_app_catalog::js::js_slice_to;
use serde_json::{Map, Value, json};

use crate::ports::{Failure, Outcome, TransferPreferenceAgents, TransferPreferencePort};

const API_KEY_NAMES: usize = 64;
const SERVER_NOTIFICATION_LEVELS: [&str; 3] = ["all", "needs-me", "nothing"];

fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|number| number != 0.0),
        Some(Value::String(text)) => !text.is_empty(),
        Some(_) => true,
    }
}

fn is_level(value: Option<&Value>) -> Option<&str> {
    value.and_then(Value::as_str).filter(|level| SERVER_NOTIFICATION_LEVELS.contains(level))
}

/// `readPreferences(agent, port)`: `agent` is the `AgentSummary`.
pub async fn read_preferences(agent: &Value, port: &dyn TransferPreferencePort) -> Value {
    let id = agent["id"].as_str().unwrap_or("");
    let level = port.notification_level(id);
    let api_key_names = port.api_key_names(id).await.unwrap_or_default();
    let mut out = Map::new();
    let mut set = |key: &str, value: Value| {
        out.insert(key.to_owned(), value);
    };
    if truthy(agent.get("access")) {
        set("access", agent["access"].clone());
    }
    for key in ["computerUse", "allowAutomation", "allowNewChat", "quickAcknowledgement"] {
        if let Some(value) = agent.get(key) {
            set(key, value.clone());
        }
    }
    if agent.get("memory") == Some(&Value::Bool(false)) {
        set("memory", json!(false));
    }
    if let Some(value) = agent.get("fastMode") {
        set("fastMode", value.clone());
    }
    if truthy(agent.get("ultrafast")) {
        set("ultrafast", json!(true));
    }
    if truthy(agent.get("backupModels")) {
        set("backupModels", agent["backupModels"].clone());
    }
    if truthy(agent.get("hiddenAt")) {
        set("hidden", json!(true));
        set("hiddenWorks", json!(true));
    }
    if let Some(level) = level.filter(|level| !level.is_empty()) {
        set("notificationLevel", json!(level));
    }
    if port.pinned(id) {
        set("pinned", json!(true));
    }
    set("autoApprove", json!(port.auto_approves(id)));
    if !api_key_names.is_empty() {
        set("apiKeyNames", json!(api_key_names[..api_key_names.len().min(API_KEY_NAMES)]));
    }
    if let Some(count) = agent.get("additionalFolders").and_then(Value::as_array).map(Vec::len).filter(|count| *count > 0) {
        set("folderCount", json!(count));
    }
    Value::Object(out)
}

/// `hiddenAgentWasStopped(value)`.
pub fn hidden_agent_was_stopped(value: &Value) -> bool {
    value.is_object() && value.get("hidden") == Some(&Value::Bool(true)) && value.get("hiddenWorks") != Some(&Value::Bool(true))
}

/// `reason(error)`: the text of a failed step, at most 500 UTF-16 units.
pub fn reason(failure: &Failure) -> String {
    match failure {
        Some(text) => js_slice_to(text, 500).to_owned(),
        None => source_text("error.import.transferStepFailed", &[]),
    }
}

/// `applyPreferences(agent, value, agents, port, owner, warnings)`.
pub async fn apply_preferences(
    agent: &Value,
    value: &Value,
    agents: &dyn TransferPreferenceAgents,
    port: Option<&dyn TransferPreferencePort>,
    owner: bool,
    warnings: &mut Vec<String>,
) {
    let Some(value) = value.as_object() else { return };
    let id = agent["id"].as_str().unwrap_or("");
    let name = agent["name"].as_str().unwrap_or("");
    let step = |result: Outcome<Value>, warnings: &mut Vec<String>| {
        if let Err(failure) = result {
            let reason = reason(&failure);
            warnings.push(source_text("error.import.transferAgentSettingSkipped", &[("name", name), ("reason", &reason)]));
        }
    };
    let warn = |key: &str, warnings: &mut Vec<String>| warnings.push(source_text(key, &[("name", name)]));
    let flag = |key: &str| value.get(key).and_then(Value::as_bool);
    let mut update = Map::new();
    update.insert("agentId".to_owned(), json!(id));
    if flag("computerUse") == Some(false) {
        update.insert("computerUse".to_owned(), json!(false));
    }
    if let Some(quick) = flag("quickAcknowledgement") {
        update.insert("quickAcknowledgement".to_owned(), json!(quick));
    }
    if flag("memory") == Some(false) {
        update.insert("memory".to_owned(), json!(false));
    }
    if let Some(fast) = flag("fastMode") {
        update.insert("fastMode".to_owned(), json!(fast));
    }
    if flag("fastMode") == Some(true) && flag("ultrafast") == Some(true) {
        update.insert("ultrafast".to_owned(), json!(true));
    }
    match flag("allowAutomation") {
        Some(false) => {
            update.insert("allowAutomation".to_owned(), json!(false));
        }
        Some(true) => warn("error.import.transferLocalScripts", warnings),
        None => {}
    }
    match flag("allowNewChat") {
        Some(false) => {
            update.insert("allowNewChat".to_owned(), json!(false));
        }
        Some(true) => warn("error.import.transferAgentNewChats", warnings),
        None => {}
    }
    if is_agent_backup_models(value.get("backupModels")) {
        update.insert("backupModels".to_owned(), value["backupModels"].clone());
    }
    if update.len() > 1 {
        step(agents.update_agent(Value::Object(update)).await, warnings);
    }
    if value.get("access").and_then(Value::as_str) == Some("workspace") {
        step(agents.update_agent(json!({ "agentId": id, "access": "workspace" })).await, warnings);
    }
    if flag("hidden") == Some(true) {
        step(agents.set_agent_hidden(json!({ "agentId": id, "hidden": true })).await, warnings);
    }
    if let Some(port) = port
        && owner
    {
        if let Some(level) = is_level(value.get("notificationLevel")) {
            step(port.set_notification_level(id, level).await, warnings);
        }
        if flag("pinned") == Some(true) {
            step(port.pin(id).await, warnings);
        }
    }
    if let Some(port) = port
        && flag("autoApprove") == Some(false)
        && port.auto_approves(id)
    {
        step(port.set_auto_approve(id, false).await, warnings);
    }
    if flag("autoApprove") == Some(true) && !port.is_some_and(|port| port.auto_approves(id)) {
        warn("error.import.transferAlwaysAllow", warnings);
    }
    let names: Vec<&str> = value
        .get("apiKeyNames")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).take(API_KEY_NAMES).collect())
        .unwrap_or_default();
    if !names.is_empty() {
        let names = names.join(", ");
        warnings.push(source_text("error.import.transferAgentEnv", &[("name", name), ("names", &names)]));
    }
    if let Some(count) = value.get("folderCount").and_then(Value::as_f64)
        && count.fract() == 0.0
        && count > 0.0
        && count <= 9_007_199_254_740_991.0
    {
        let number = codebot_services::js::number_text(count);
        warnings.push(source_text("error.import.transferFolders", &[("name", name), ("count", &number)]));
    }
}
