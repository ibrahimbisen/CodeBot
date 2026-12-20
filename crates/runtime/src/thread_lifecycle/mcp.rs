//! The MCP server shapes of a session (`src/backend/mcp-provider-shapes.ts`), the Codex MCP registration
//! (`readCodexMcpConfig`, `codex-mcp-config.ts`) and the Codex prompt settings (`codexPromptSettings`).
//!
//! `usableMcpServers` itself is a port (`mcpShapes.usableMcpServers [configs, toolRuntimes, withEndpoint, agentId]`): it
//! looks up commands on the machine and asks the MCP endpoint source. Each resolved stdio server in its answer has
//! `environment` (`mcpLaunchEnvironment(server)`, which reads the process environment); [`codex_mcp_servers`] uses it.
use super::ctx::{Client, Res, effect, failure, get_array, get_record, get_string, gs, js_order, js_sort, sha256_hex, truthy};
use crate::tools::net::mcp::{is_own_mcp_server_key, is_reserved_mcp_server_name};
use crate::turn_lifecycle::TurnPorts;
use serde_json::{Map, Value, json};

pub const COMPUTER_USE_ID: &str = "codebot-computer-use";
pub const COMPUTER_USE_NAME: &str = "computer_use";
pub const GITHUB_ID: &str = "codebot-github";
pub const PLACEHOLDER_COMMAND: &str = "codebot-mcp";
pub const PLACEHOLDER_URL: &str = "http://127.0.0.1:1";
const NAME_CONFLICT: &str = "Another MCP server has the same name for this provider.";

fn id(config: &Value) -> &str {
    gs(config, "id").unwrap_or("")
}

fn name(config: &Value) -> &str {
    gs(config, "name").unwrap_or("")
}

fn enabled(config: &Value) -> bool {
    truthy(config.get("enabled"))
}

/// `agentMcpServers(configs, computerUse)`.
pub fn agent_mcp_servers(configs: Vec<Value>, computer_use: bool) -> Vec<Value> {
    if computer_use { configs } else { configs.into_iter().filter(|c| id(c) != COMPUTER_USE_ID).collect() }
}

/// `providerMcpServerName(name)`: each code point outside `[A-Za-z0-9_-]` becomes `_`.
pub fn provider_mcp_server_name(name: &str) -> String {
    name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).collect()
}

/// `codexOwnTransports(configured)`: the user's own Codex servers (not CodeBot placeholders) and their transport.
pub fn codex_own_transports(configured: Option<&Value>) -> Map<String, Value> {
    let mut out = Map::new();
    if let Some(entries) = configured.and_then(Value::as_object) {
        for (key, entry) in entries {
            if !entry.is_object() {
                continue;
            }
            if gs(entry, "command").is_some_and(|c| c != PLACEHOLDER_COMMAND) {
                out.insert(key.clone(), json!("stdio"));
            } else if gs(entry, "url").is_some_and(|u| u != PLACEHOLDER_URL) {
                out.insert(key.clone(), json!("http"));
            }
        }
    }
    js_order(out)
}

/// `codexMcpServerKey(config, own)`.
pub fn codex_mcp_server_key(config: &Value, own: &Map<String, Value>) -> String {
    let plain = provider_mcp_server_name(name(config));
    if id(config) == COMPUTER_USE_ID {
        return plain;
    }
    let renamed = format!("codebot_{plain}");
    let renamed_taken = own.contains_key(&renamed) || is_own_mcp_server_key(&renamed);
    if renamed_taken && (!own.contains_key(&plain) || own.get(&plain).and_then(Value::as_str) == gs(config, "transport")) { plain } else { renamed }
}

fn codex_mcp_server_key_taken(key: &str, config: &Value, own: &Map<String, Value>, record: &Map<String, Value>) -> bool {
    if record.contains_key(key) {
        return true;
    }
    if key == provider_mcp_server_name(name(config)) {
        return false;
    }
    own.contains_key(key) || is_own_mcp_server_key(key)
}

/// `codexThreadMcpServers(disabled, servers)`.
pub fn codex_thread_mcp_servers(disabled: &Map<String, Value>, servers: &Map<String, Value>) -> Map<String, Value> {
    let mut record = disabled.clone();
    for (key, server) in servers {
        record.insert(key.clone(), server.clone());
    }
    for (key, server) in servers {
        let mut merged = Map::new();
        if let Some(Value::Object(before)) = disabled.get(key) {
            for (k, v) in before {
                merged.insert(k.clone(), v.clone());
            }
        }
        if let Some(o) = server.as_object() {
            for (k, v) in o {
                merged.insert(k.clone(), v.clone());
            }
        }
        merged.insert("enabled".into(), json!(true));
        record.insert(key.clone(), Value::Object(merged));
    }
    js_order(record)
}

/// `codexDirectMcpNamespaces(servers)`.
pub fn codex_direct_mcp_namespaces(servers: &Map<String, Value>) -> Vec<String> {
    if servers.contains_key(COMPUTER_USE_NAME) { vec![format!("mcp__{COMPUTER_USE_NAME}")] } else { Vec::new() }
}

/// `codexDeferredMcpServers(configs)`.
pub fn codex_deferred_mcp_servers(configs: &[Value]) -> Vec<&Value> {
    configs.iter().filter(|c| enabled(c) && id(c) != COMPUTER_USE_ID).collect()
}

/// `openCodeMcpServers(configs)`.
pub fn open_code_mcp_servers(configs: &[Value]) -> Vec<&Value> {
    configs.iter().filter(|c| enabled(c) && !is_reserved_mcp_server_name(name(c))).collect()
}

/// `mcpFallbackRunsServer(config, agent)`.
pub fn mcp_fallback_runs_server(config: &Value, agent: &Value) -> bool {
    gs(config, "transport") == Some("http") || !super::provider::workspace_access_enforced(agent)
}

/// `mcpHandoffHeaders(server)`.
pub fn mcp_handoff_headers(server: &Value) -> Map<String, Value> {
    let authorization = gs(server, "authorization").filter(|a| !a.is_empty());
    let mut headers = Map::new();
    if truthy(server.get("proxied")) {
        if let Some(token) = authorization {
            headers.insert("Authorization".into(), json!(format!("Bearer {token}")));
        }
        return headers;
    }
    if let Some(pairs) = server.get("config").and_then(|c| c.get("headers")).and_then(Value::as_array) {
        for pair in pairs {
            headers.insert(gs(pair, "key").unwrap_or("").to_string(), pair.get("value").cloned().unwrap_or(Value::Null));
        }
    }
    let mut headers = js_order(headers);
    let named = headers.keys().any(|k| k.to_lowercase() == "authorization");
    if let Some(token) = authorization.filter(|_| !named) {
        headers.insert("Authorization".into(), json!(format!("Bearer {token}")));
    }
    headers
}

/// `codexMcpServers(servers, own)`: the Codex `mcp_servers` entries and the servers that were left out.
pub fn codex_mcp_servers(usable: &[Value], own: &Map<String, Value>) -> (Map<String, Value>, Vec<Value>) {
    let mut record = Map::new();
    let mut dropped = Vec::new();
    for server in usable {
        let config = server.get("config").cloned().unwrap_or(Value::Null);
        if let Some(error) = server.get("error") {
            dropped.push(json!({ "name": name(&config), "reason": server.get("reason").cloned().unwrap_or(Value::Null), "detail": error }));
            continue;
        }
        let key = codex_mcp_server_key(&config, own);
        if codex_mcp_server_key_taken(&key, &config, own, &record) {
            dropped.push(json!({ "name": name(&config), "reason": "name_conflict", "detail": NAME_CONFLICT }));
            continue;
        }
        let entry = if gs(&config, "transport") == Some("stdio") {
            let mut entry = Map::new();
            entry.insert("command".into(), server.get("command").cloned().unwrap_or(Value::Null));
            entry.insert("args".into(), server.get("args").cloned().unwrap_or(Value::Null));
            entry.insert("env".into(), server.get("environment").cloned().unwrap_or_else(|| json!({})));
            if let Some(cwd) = gs(server, "workingDirectory").filter(|w| !w.is_empty()) {
                entry.insert("cwd".into(), json!(cwd));
            }
            Value::Object(entry)
        } else {
            json!({ "url": server.get("url").cloned().unwrap_or(Value::Null), "http_headers": Value::Object(mcp_handoff_headers(server)) })
        };
        record.insert(key, entry);
    }
    (js_order(record), dropped)
}

/// `mcpFingerprintValues(configs)`.
pub fn mcp_fingerprint_values(configs: &[Value]) -> Vec<String> {
    let strings = |config: &Value, key: &str| -> Vec<String> {
        config.get(key).and_then(Value::as_array).map(|l| l.iter().map(|v| join_string(Some(v))).collect()).unwrap_or_default()
    };
    let keys = |config: &Value, key: &str| -> Vec<String> {
        config.get(key).and_then(Value::as_array).map(|l| l.iter().map(|p| join_string(p.get("key"))).collect()).unwrap_or_default()
    };
    let mut values: Vec<String> = configs
        .iter()
        .filter(|c| enabled(c) && !is_reserved_mcp_server_name(name(c)))
        .map(|config| {
            [
                join_string(config.get("name")),
                join_string(config.get("transport")),
                join_string(config.get("command")),
                strings(config, "args").join("\u{0}"),
                strings(config, "envPassthrough").join("\u{0}"),
                keys(config, "env").join("\u{0}"),
                join_string(config.get("workingDirectory")),
                join_string(config.get("url")),
                keys(config, "headers").join("\u{0}"),
                secret_digest(config),
            ]
            .join("\u{1}")
        })
        .collect();
    js_sort(&mut values);
    values
}

/// An element of `Array.prototype.join`: `undefined` and `null` are empty.
fn join_string(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(v) => js_string(v),
    }
}

/// `String(value)` of the plain JSON values in an MCP config.
fn js_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "null".into(),
        Value::Number(n) => codebot_contracts::ui_blocks::js::json_number_text(n),
        other => other.to_string(),
    }
}

fn secret_digest(config: &Value) -> String {
    let pairs = ["env", "headers"]
        .iter()
        .flat_map(|key| config.get(*key).and_then(Value::as_array).cloned().unwrap_or_default())
        .map(|pair| format!("{}={}", pair.get("key").map_or_else(|| "undefined".into(), js_string), pair.get("value").map_or_else(|| "undefined".into(), js_string)))
        .collect::<Vec<_>>()
        .join("\u{0}");
    sha256_hex(&pairs)
}

// ---------------------------------------------------------------- the Codex configuration

/// `codexDisabledServers` over a `config/read` answer: `{disabled, transports, read}`.
pub fn codex_disabled_servers(config: &Value) -> Value {
    let configured = get_record(get_record(Some(config), "config"), "mcp_servers");
    let mut disabled = Map::new();
    if let Some(entries) = configured.and_then(Value::as_object) {
        for key in entries.keys() {
            let tools = get_record(get_record(configured, key), "tools");
            let mut entry = Map::new();
            entry.insert("enabled".into(), json!(false));
            if let Some(tools) = tools {
                entry.insert("tools".into(), tools.clone());
            }
            disabled.insert(key.clone(), Value::Object(entry));
        }
    }
    json!({ "disabled": Value::Object(js_order(disabled)), "transports": Value::Object(codex_own_transports(configured)), "read": config })
}

/// `NO_CODEX_OWN_SERVERS`.
pub fn no_codex_own_servers() -> Value {
    json!({ "disabled": {}, "transports": {}, "read": null })
}

/// `decodeRecordResponse(value)`.
pub fn decode_record(value: Value) -> Res<Value> {
    if value.is_object() { Ok(value) } else { Err(failure("Error", "Invalid response.", &[])) }
}

fn request_record(ports: &mut dyn TurnPorts, client: &Client, method: &str, params: Value) -> Res<Value> {
    decode_record(effect(ports, "client.request", &[client.arg(), json!(method), params])?)
}

/// `readCodexMcpConfig(client, servers)`: the Codex configuration after the CodeBot servers are registered in the user
/// layer as disabled placeholders. `usable` is the `usableMcpServers` answer that `servers(own)` shapes.
pub fn read_codex_mcp_config(ports: &mut dyn TurnPorts, client: &Client, usable: &[Value]) -> Res<Value> {
    let register = !codex_mcp_servers(usable, &Map::new()).0.is_empty();
    let read_args = json!({ "includeLayers": true });
    let response = request_record(ports, client, "config/read", read_args.clone())?;
    let own = codex_own_transports(get_record(get_record(Some(&response), "config"), "mcp_servers"));
    let entries: Vec<(String, Value)> = if register { codex_mcp_servers(usable, &own).0.into_iter().collect() } else { Vec::new() };

    let user_layer = get_array(Some(&response), "layers").iter().filter(|l| l.is_object()).find(|layer| {
        let name = get_record(Some(layer), "name");
        name.and_then(|n| n.get("type")) == Some(&json!("user")) && !truthy(name.and_then(|n| n.get("profile")))
    });
    let version = get_string(user_layer, "version").filter(|v| !v.is_empty()).map(str::to_string);
    let file_path = get_string(get_record(user_layer, "name"), "file").filter(|f| !f.is_empty()).map(str::to_string);
    let (Some(version), Some(file_path)) = (version, file_path) else {
        if !register {
            return Ok(response);
        }
        return Err(failure("Error", super::provider::MCP_CONFIG, &[]));
    };
    let saved = get_record(get_record(user_layer, "config"), "mcp_servers").cloned();
    // `edits` is a Map: a later edit of the same name replaces the value in place.
    let mut edits: Vec<(String, Value)> = Vec::new();
    let mut edit = |name: &str, value: Value| {
        let entry = json!({ "keyPath": format!("mcp_servers.{name}"), "value": value, "mergeStrategy": "replace" });
        match edits.iter_mut().find(|(n, _)| n == name) {
            Some(slot) => slot.1 = entry,
            None => edits.push((name.to_string(), entry)),
        }
    };
    let placeholders = plain_key_placeholders(saved.as_ref(), &own);
    let removed: Vec<&str> = placeholders.iter().map(|(from, _)| from.as_str()).collect();
    let moves: Vec<&(String, String)> = placeholders.iter().filter(|(_, to)| saved.as_ref().is_none_or(|s| s.get(to).is_none())).collect();
    for name in &removed {
        edit(name, Value::Null);
    }
    for (from, to) in &moves {
        edit(to, get_record(saved.as_ref(), from).cloned().unwrap_or(Value::Null));
    }
    let mut current = Map::new();
    if let Some(entries) = saved.as_ref().and_then(Value::as_object) {
        for (name, value) in entries {
            if !removed.contains(&name.as_str()) {
                current.insert(name.clone(), value.clone());
            }
        }
    }
    for (from, to) in &moves {
        let value = saved.as_ref().and_then(|s| s.get(from)).cloned().unwrap_or(Value::Null);
        current.insert(to.clone(), value);
    }
    let current = js_order(current);
    for (name, server) in &entries {
        let stdio = server.get("command").is_some();
        let existing = current.get(name).filter(|v| v.is_object());
        let changed_transport = existing.is_some_and(|e| {
            e.get("enabled") == Some(&json!(false))
                && if stdio { e.get("url") == Some(&json!(PLACEHOLDER_URL)) } else { e.get("command") == Some(&json!(PLACEHOLDER_COMMAND)) }
        });
        if current.contains_key(name) && !changed_transport {
            continue;
        }
        let mut settings = Map::new();
        if let Some(Value::Object(e)) = existing {
            for (k, v) in e {
                if k != "command" && k != "url" {
                    settings.insert(k.clone(), v.clone());
                }
            }
        }
        if stdio {
            settings.insert("command".into(), json!(PLACEHOLDER_COMMAND));
        } else {
            settings.insert("url".into(), json!(PLACEHOLDER_URL));
        }
        settings.insert("enabled".into(), json!(false));
        edit(name, Value::Object(js_order(settings)));
    }
    if edits.is_empty() {
        return Ok(response);
    }
    let write = json!({ "edits": edits.into_iter().map(|(_, e)| e).collect::<Vec<_>>(), "filePath": file_path, "expectedVersion": version });
    match request_record(ports, client, "config/batchWrite", write) {
        Ok(_) => {}
        Err(e) if super::ctx::is_defect(&e) => return Err(e),
        Err(e) => {
            if !register {
                return Ok(response);
            }
            return Err(e);
        }
    }
    request_record(ports, client, "config/read", read_args)
}

fn plain_key_placeholders(saved: Option<&Value>, own: &Map<String, Value>) -> Vec<(String, String)> {
    let Some(entries) = saved.and_then(Value::as_object) else { return Vec::new() };
    let mut out = Vec::new();
    for (name, entry) in entries {
        let placeholder = entry.is_object()
            && entry.get("enabled") == Some(&json!(false))
            && (entry.get("url") == Some(&json!(PLACEHOLDER_URL)) || entry.get("command") == Some(&json!(PLACEHOLDER_COMMAND)));
        let renamed = format!("codebot_{name}");
        if !placeholder || name.starts_with("codebot_") || name == COMPUTER_USE_NAME {
            continue;
        }
        if own.contains_key(&renamed) || is_own_mcp_server_key(&renamed) {
            continue;
        }
        out.push((name.clone(), renamed));
    }
    out
}

/// `CODEX_UNFIT_SKILLS`.
const CODEX_UNFIT_SKILLS: [&str; 5] = ["openai-docs", "plugin-management:plugin-management", "work-pets:create-pet", "work-pets:pets", "work-pets:update-pet"];

/// `codexPromptSettings(read)`: the settings that keep Codex's own prompt additions out, as config entries in order.
/// `windows` selects the `node:path` flavour of the skill paths.
pub fn codex_prompt_settings(read: Option<&Value>, windows: bool) -> Vec<(String, Value)> {
    let mut settings: Vec<(String, Value)> = vec![("features.tool_suggest".into(), json!(false)), ("features.recommended_plugins".into(), json!(false))];
    let Some(read) = read.filter(|r| !r.is_null()) else { return settings };
    let config = get_record(Some(read), "config");
    if get_string(config, "model_reasoning_summary").is_none() {
        settings.push(("model_reasoning_summary".into(), json!("auto")));
    }
    let own: Vec<&Value> = get_array(get_record(config, "skills"), "config").iter().filter(|e| e.is_object()).collect();
    let named: Vec<Option<&str>> = own.iter().map(|e| get_string(Some(e), "name")).collect();
    let folders: Vec<String> = own.iter().filter_map(|e| get_string(Some(e), "path")).map(|p| super::ctx::basename(windows, &super::ctx::dirname(windows, p))).collect();
    let added: Vec<Value> = CODEX_UNFIT_SKILLS
        .iter()
        .filter(|name| {
            let folder = &name[name.rfind(':').map_or(0, |i| i + 1)..];
            !named.contains(&Some(**name)) && !folders.iter().any(|f| f == folder)
        })
        .map(|name| json!({ "name": name, "enabled": false }))
        .collect();
    if !added.is_empty() {
        let mut list: Vec<Value> = own.into_iter().cloned().collect();
        list.extend(added);
        settings.push(("skills.config".into(), Value::Array(list)));
    }
    settings
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_names() {
        assert_eq!(provider_mcp_server_name("a b.c-d_é"), "a_b_c-d__");
        assert_eq!(provider_mcp_server_name("😀x"), "_x");
    }

    #[test]
    fn thread_servers_keep_the_disabled_position_of_enabled() {
        let disabled = json!({ "x": { "enabled": false, "tools": { "t": 1 } } });
        let servers = json!({ "x": { "command": "c", "args": [], "env": {} }, "y": { "url": "u", "http_headers": {} } });
        let record = codex_thread_mcp_servers(disabled.as_object().unwrap(), servers.as_object().unwrap());
        assert_eq!(
            Value::Object(record).to_string(),
            r#"{"x":{"enabled":true,"tools":{"t":1},"command":"c","args":[],"env":{}},"y":{"url":"u","http_headers":{},"enabled":true}}"#
        );
    }
}
