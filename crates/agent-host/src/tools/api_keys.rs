//! The API keys of an agent (`AgentApiKeys` of `agent-api-keys.ts`, without a Vault) and the API key tools of the
//! router (`#apiKeyTool`): `list_api_keys`, `request_api_key`, `save_api_key` and `remove_api_key`.
//!
//! A key is a private file `<userData>/agent-api-keys/<agentId>/<NAME>` that the agent reads; the Vault copies of the
//! TS app (`agent-api-keys/.vault/<agentId>/<NAME>`) are listed with `source: "vault"`. A key value is never logged and
//! never part of an answer: only its name and path are.
use super::call::param;
use super::env::{Res, ToolEnv};
use super::host_env::HostEnv;
use super::request::ToolRequest;
use crate::host::AgentHost;
use codebot_runtime::tools::{ToolError, tool_failure, tool_result};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};

const VAULT_FOLDER: &str = ".vault";
const WRITTEN_KEYS_FILE: &str = ".codebot-keys";
const KEY_LIMIT: usize = 8_192;
const NOTES_LIMIT: usize = 4_096;
const TITLE_LIMIT: usize = 200;
const LABEL_LIMIT: usize = 120;

/// `API_KEY_NAME_PATTERN`: `^[A-Z][A-Z0-9_]{0,63}$`.
pub fn valid_name(name: &str) -> bool {
    let mut characters = name.chars();
    characters.next().is_some_and(|first| first.is_ascii_uppercase())
        && name.len() <= 64
        && characters.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

/// `AGENT_ID_PATTERN`.
fn valid_agent(agent_id: &str) -> bool {
    let mut characters = agent_id.chars();
    characters.next().is_some_and(|first| first.is_ascii_alphanumeric())
        && agent_id.len() <= 128
        && characters.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn root(host: &AgentHost) -> PathBuf {
    host.user_data().join("agent-api-keys")
}

fn failed() -> String {
    crate::texts::text("error.backend.apiKeySaveFailed")
}

fn written_keys(folder: &Path) -> HashSet<String> {
    std::fs::read_to_string(folder.join(WRITTEN_KEYS_FILE))
        .map(|text| text.lines().filter(|name| valid_name(name)).map(str::to_string).collect())
        .unwrap_or_default()
}

fn key_files(folder: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(folder) else { return Vec::new() };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file() || kind.is_symlink()))
        .filter_map(|entry| entry.file_name().to_str().map(str::to_string))
        .filter(|name| valid_name(name))
        .collect();
    names.sort();
    names
}

/// `AgentApiKeys.list(agentId)`: the agent's own keys, then the Vault copies that it has no own key for.
pub fn list(host: &AgentHost, agent_id: &str) -> Result<Vec<Value>, String> {
    if !valid_agent(agent_id) {
        return Err(failed());
    }
    let folder = root(host).join(agent_id);
    let copies = written_keys(&folder);
    let mut keys: Vec<(String, Value)> = key_files(&folder)
        .into_iter()
        .filter(|name| !copies.contains(name))
        .map(|name| {
            let path = folder.join(&name).display().to_string();
            (name.clone(), json!({ "name": name, "path": path }))
        })
        .collect();
    let vault = root(host).join(VAULT_FOLDER).join(agent_id);
    let shared = if host.member_of_agent(agent_id).is_some() { Vec::new() } else { key_files(&vault) };
    for name in shared {
        if keys.iter().any(|(own, _)| *own == name) {
            continue;
        }
        let path = vault.join(&name).display().to_string();
        keys.push((name.clone(), json!({ "name": name, "path": path, "source": "vault" })));
    }
    keys.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(keys.into_iter().map(|(_, key)| key).collect())
}

fn write_private(path: &Path, value: &str) -> std::io::Result<()> {
    let folder = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(folder)?;
    let temporary = folder.join(format!(".{}.{}.tmp", path.file_name().and_then(|n| n.to_str()).unwrap_or("key"), uuid::Uuid::new_v4()));
    let written = (|| {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        // Windows: the file inherits the ACL of the user's folder, which only this user can read.
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&temporary)?;
        file.write_all(value.as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&temporary, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    written
}

/// `AgentApiKeys.save(agent, name, value)` without a Vault: the agent's own key file.
pub fn save(host: &AgentHost, agent_id: &str, name: &str, value: &str) -> Result<Value, String> {
    if !valid_agent(agent_id) || !valid_name(name) {
        return Err(failed());
    }
    host.parts().register_secret_value(value);
    let folder = root(host).join(agent_id);
    let copies = written_keys(&folder);
    if copies.contains(name) {
        let mut kept: Vec<&String> = copies.iter().filter(|copy| copy.as_str() != name).collect();
        kept.sort();
        let record: String = kept.iter().map(|copy| format!("{copy}\n")).collect();
        write_private(&folder.join(WRITTEN_KEYS_FILE), &record).map_err(|error| {
            tracing::warn!(error = %error.kind(), "The record of the copied API keys could not be written.");
            failed()
        })?;
    }
    let path = folder.join(name);
    if std::fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
        let _ = std::fs::remove_file(&path);
    }
    write_private(&path, value).map_err(|error| {
        tracing::warn!(error = %error.kind(), "An API key could not be saved.");
        failed()
    })?;
    Ok(json!({ "name": name, "path": path.display().to_string() }))
}

/// `AgentApiKeys.has(agentId, name)`: the agent has an own key of this name (not a copy of the Vault).
pub fn has(host: &AgentHost, agent_id: &str, name: &str) -> bool {
    if !valid_agent(agent_id) || !valid_name(name) {
        return false;
    }
    let folder = root(host).join(agent_id);
    !written_keys(&folder).contains(name) && key_files(&folder).iter().any(|key| key == name)
}

/// `AgentApiKeys.remove(agentId, name)`: whether an own key was removed.
pub fn remove(host: &AgentHost, agent_id: &str, name: &str) -> Result<bool, String> {
    if !valid_agent(agent_id) || !valid_name(name) {
        return Err(failed());
    }
    let folder = root(host).join(agent_id);
    if written_keys(&folder).contains(name) {
        return Ok(false);
    }
    match std::fs::remove_file(folder.join(name)) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => {
            tracing::warn!(error = %error.kind(), "An API key could not be removed.");
            Err(failed())
        }
    }
}

/// The text of a refused argument (`z.prettifyError` and the retry note).
fn refusal(message: &str, path: &str) -> Value {
    tool_failure(&format!("✖ {message}\n  → at {path}\nCorrect the arguments and retry."))
}

fn unknown_keys(arguments: &Value, allowed: &[&str]) -> Option<Value> {
    let object = arguments.as_object()?;
    let unknown: Vec<String> = object.keys().filter(|key| !allowed.contains(&key.as_str())).map(|key| format!("\"{key}\"")).collect();
    (!unknown.is_empty()).then(|| {
        tool_failure(&format!(
            "✖ Unrecognized key{}: {}\nCorrect the arguments and retry.",
            if unknown.len() == 1 { "" } else { "s" },
            unknown.join(", ")
        ))
    })
}

fn check_name(arguments: &Value) -> Result<String, Value> {
    match arguments.get("name").and_then(Value::as_str) {
        Some(name) if valid_name(name) => Ok(name.to_string()),
        Some(_) => Err(refusal("Invalid string: must match pattern /^[A-Z][A-Z0-9_]{0,63}$/u", "name")),
        None => Err(refusal("Invalid input: expected string, received undefined", "name")),
    }
}

fn optional_text(arguments: &Value, key: &str, min: usize, max: usize) -> Result<Option<String>, Value> {
    match arguments.get(key) {
        None => Ok(None),
        Some(Value::String(value)) => {
            let length = value.encode_utf16().count();
            if length < min {
                Err(refusal(&format!("Too small: expected string to have >={min} characters"), key))
            } else if length > max {
                Err(refusal(&format!("Too big: expected string to have <={max} characters"), key))
            } else {
                Ok(Some(value.clone()))
            }
        }
        Some(_) => Err(refusal("Invalid input: expected string", key)),
    }
}

fn object_arguments(params: &Value) -> Result<Value, Value> {
    match params.get("arguments") {
        Some(value @ Value::Object(_)) => Ok(value.clone()),
        _ => Err(tool_failure("✖ Invalid input: expected object\nCorrect the arguments and retry.")),
    }
}

/// `#apiKeyTool(client, request, params)`: the answer, or `None` when a form asks the user.
pub async fn api_key_tool(env: &HostEnv, client: &dyn super::client::ToolClient, request: &ToolRequest, params: &Value) -> Res<Option<Value>> {
    let host = env.host();
    let thread_id = param(params, "threadId");
    let Some(agent_id) = env.agent_for_thread(thread_id)? else {
        return Err(ToolError::failed("The calling CodeBot agent is unknown."));
    };
    let tool = param(params, "tool");
    if tool == "list_api_keys" {
        return Ok(Some(match list(host, &agent_id) {
            Ok(keys) => tool_result(&json!({ "keys": keys })),
            Err(_) => tool_failure(&crate::texts::text("error.backend.apiKeyListFailed")),
        }));
    }
    let arguments = match object_arguments(params) {
        Ok(arguments) => arguments,
        Err(refused) => return Ok(Some(refused)),
    };
    if tool == "remove_api_key" {
        if let Some(refused) = unknown_keys(&arguments, &["name"]) {
            return Ok(Some(refused));
        }
        let name = match check_name(&arguments) {
            Ok(name) => name,
            Err(refused) => return Ok(Some(refused)),
        };
        return Ok(Some(match remove(host, &agent_id, &name) {
            Ok(true) => tool_result(&json!({ "status": "removed", "name": name })),
            Ok(false) => {
                let in_vault = list(host, &agent_id)
                    .unwrap_or_default()
                    .iter()
                    .any(|key| key.get("name").and_then(Value::as_str) == Some(name.as_str()));
                if in_vault {
                    tool_failure(&format!(
                        "{name} is in the Vault, and other agents can use it. Only the user can delete it, in Server settings > Vault."
                    ))
                } else {
                    tool_result(&json!({ "status": "not_found", "name": name }))
                }
            }
            Err(error) => tool_failure(&error),
        }));
    }
    let public = env.public_thread_id(&agent_id, thread_id)?;
    if tool == "save_api_key" {
        if let Some(key) = arguments.get("key").and_then(Value::as_str) {
            env.register_secret_value(key.trim());
        }
        if let Some(refused) = unknown_keys(&arguments, &["name", "key", "notes"]) {
            return Ok(Some(refused));
        }
        let name = match check_name(&arguments) {
            Ok(name) => name,
            Err(refused) => return Ok(Some(refused)),
        };
        let key = arguments.get("key").and_then(Value::as_str).map(str::trim).unwrap_or_default().to_string();
        if key.is_empty() {
            return Ok(Some(refusal("Too small: expected string to have >=1 characters", "key")));
        }
        if key.encode_utf16().count() > KEY_LIMIT {
            return Ok(Some(refusal(&format!("Too big: expected string to have <={KEY_LIMIT} characters"), "key")));
        }
        if let Err(refused) = optional_text(&arguments, "notes", 0, NOTES_LIMIT) {
            return Ok(Some(refused));
        }
        if env.link_for_thread(&public)?.is_some() {
            return Ok(Some(tool_failure(
                "save_api_key does not work in an external chat. Ask the user to add the key in Server settings > Vault.",
            )));
        }
        let turn_id = param(params, "turnId");
        if let Some(channel) = env.channel_for_thread(&public)? {
            if !env.local_request_holds(&channel, &agent_id, turn_id, &key).await.unwrap_or(false) {
                return Ok(Some(tool_failure(
                    "In a channel, you can save only a key that this computer's user wrote in the request that started your task. Call request_api_key: the user types the key in a form.",
                )));
            }
            let existing = list(host, &agent_id);
            if existing.as_ref().map_or(true, |keys| keys.iter().any(|entry| entry.get("name").and_then(Value::as_str) == Some(name.as_str()))) {
                return Ok(Some(tool_failure(&format!(
                    "In a channel, you can only add a key with a new name, and {name} is saved already. Call request_api_key: the user types the new key in a form."
                ))));
            }
        } else if !super::turn::requested_by_person_in(env, &agent_id, turn_id, thread_id)? {
            return Ok(Some(tool_failure(
                "Only a person's message, in your CodeBot chat or a thread they opened, can save a key to the Vault. Ask the user to add it in Server settings > Vault.",
            )));
        }
        let existed = list(host, &agent_id)
            .unwrap_or_default()
            .iter()
            .any(|entry| entry.get("name").and_then(Value::as_str) == Some(name.as_str()) && entry.get("source").is_none());
        return Ok(Some(match save(host, &agent_id, &name, &key) {
            Ok(saved) => tool_result(&json!({ "status": if existed { "updated" } else { "added" }, "name": name, "path": saved["path"] })),
            Err(error) => tool_failure(&error),
        }));
    }
    if let Some(refused) = unknown_keys(&arguments, &["name", "title", "placeholder", "submit"]) {
        return Ok(Some(refused));
    }
    let name = match check_name(&arguments) {
        Ok(name) => name,
        Err(refused) => return Ok(Some(refused)),
    };
    let title = match optional_text(&arguments, "title", 1, TITLE_LIMIT) {
        Ok(Some(title)) => title,
        Ok(None) => return Ok(Some(refusal("Invalid input: expected string, received undefined", "title"))),
        Err(refused) => return Ok(Some(refused)),
    };
    let placeholder = match optional_text(&arguments, "placeholder", 1, LABEL_LIMIT) {
        Ok(value) => value,
        Err(refused) => return Ok(Some(refused)),
    };
    let submit = match optional_text(&arguments, "submit", 1, LABEL_LIMIT) {
        Ok(value) => value,
        Err(refused) => return Ok(Some(refused)),
    };
    if env.link_for_thread(&public)?.is_some() {
        let saved = list(host, &agent_id).unwrap_or_default().into_iter().find(|key| {
            key.get("name").and_then(Value::as_str) == Some(name.as_str()) && key.get("source").and_then(Value::as_str) == Some("vault")
        });
        if let Some(saved) = saved {
            let mut answer = json!({ "status": "saved" });
            if let (Some(answer), Some(saved)) = (answer.as_object_mut(), saved.as_object()) {
                answer.extend(saved.clone());
            }
            return Ok(Some(tool_result(&answer)));
        }
        return Ok(Some(tool_failure(
            "request_api_key does not work in an external chat. Ask the user to give you the key in CodeBot.",
        )));
    }
    let Some(spec) = codebot_runtime::attention_prompts::api_key_form_spec(&name, &title, placeholder.as_deref(), submit.as_deref(), false)
    else {
        return Ok(Some(tool_failure("CodeBot could not show this form. Use a shorter title and retry.")));
    };
    env.surface_ui_block(
        client,
        request,
        &json!({ "blockId": env.random_uuid(), "spec": spec, "apiKey": { "name": name, "vault": false } }),
        None,
    )?;
    Ok(None)
}
