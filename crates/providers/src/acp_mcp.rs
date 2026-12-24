//! MCP servers for ACP sessions, ported from `acpMcpServers` in `src/backend/mcp-provider-shapes.ts`.
//! The app resolves each configured server first (command lookup, endpoint proxy, tokens): its
//! result arrives here in the shape of the TS `UsableMcpServer`. Conformance:
//! `tests/acp_mcp.rs` against `tests/fixtures/acp-mcp.cases.json` (recorded from the TS code).

use serde_json::{Map, Value, json};

const WORKING_DIRECTORY_UNSUPPORTED: &str = "This provider cannot start a server in a working directory.";
const NAME_CONFLICT: &str = "Another MCP server has the same name for this provider.";
const PROVIDER_LIMIT: &str =
    "This agent can use only a limited number of MCP servers. To use this server, turn off an MCP server that the agent does not need.";
const COMPUTER_USE_ID: &str = "codebot-computer-use";
const RESERVED: [&str; 2] = ["codebot", "codebot_browser"];

/// `isReservedMcpServerName`.
pub fn is_reserved_name(name: &str) -> bool {
    let lower = crate::acp_config::js_trim(name).to_lowercase();
    RESERVED.contains(&lower.as_str())
}

/// `providerMcpServerName`: anything outside `[A-Za-z0-9_-]` becomes `_`.
pub fn provider_name(name: &str) -> String {
    name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).collect()
}

/// `grokMcpServerName`.
pub fn grok_name(name: &str) -> String {
    let mut joined = String::new();
    let mut underscores = 0usize;
    for c in name.chars() {
        if c == '_' {
            underscores += 1;
            continue;
        }
        if underscores > 0 {
            joined.push('_');
            underscores = 0;
        }
        joined.push(c);
    }
    // A run of underscores at the end is dropped.
    if joined.is_empty() {
        return "server".into();
    }
    if joined.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') { joined } else { format!("_{joined}") }
}

/// What a flavor decides for MCP handoff.
#[derive(Debug, Clone, Copy, Default)]
pub struct McpForm {
    pub grok_names: bool,
    pub relays_stdio: bool,
    pub limit: Option<usize>,
}

fn form(options: &McpForm, name: &str) -> String {
    if options.grok_names { grok_name(name) } else { name.to_string() }
}

/// `acpMcpServerName(config, own, form)`: the name of a server in a session, which is not the name of one of the
/// agent's `own` servers.
pub fn acp_mcp_server_name(config: &Value, own: &[String], options: &McpForm) -> String {
    let config_name = config.get("name").and_then(Value::as_str).unwrap_or("");
    let name = form(options, &provider_name(config_name));
    let computer = config.get("id").and_then(Value::as_str) == Some(COMPUTER_USE_ID);
    if computer || !own.contains(&name) {
        return name;
    }
    let renamed = form(options, &format!("codebot_{name}"));
    if own.contains(&renamed) || is_reserved_name(&renamed) { name } else { renamed }
}

fn pairs(value: Option<&Value>) -> Vec<(String, String)> {
    value
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .map(|p| (p["key"].as_str().unwrap_or("").to_string(), p["value"].as_str().unwrap_or("").to_string()))
                .collect()
        })
        .unwrap_or_default()
}

fn set(map: &mut Vec<(String, String)>, key: String, value: String) {
    if let Some(slot) = map.iter_mut().find(|(k, _)| *k == key) {
        slot.1 = value;
    } else {
        map.push((key, value));
    }
}

/// `mcpLaunchEnvironment`: passthrough variables from the process, the configured pairs, then PATH.
fn launch_environment(server: &Value, lookup: &dyn Fn(&str) -> Option<String>) -> Vec<(String, String)> {
    let config = &server["config"];
    let mut env = Vec::new();
    for name in config.get("envPassthrough").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
        if let Some(value) = lookup(name) {
            set(&mut env, name.to_string(), value);
        }
    }
    for (key, value) in pairs(config.get("env")) {
        set(&mut env, key, value);
    }
    if let Some(path) = server.get("path").and_then(Value::as_str).filter(|p| !p.is_empty()) {
        set(&mut env, "PATH".into(), path.to_string());
    }
    env
}

/// `mcpHandoffHeaders`.
fn handoff_headers(server: &Value) -> Vec<(String, String)> {
    let authorization = server.get("authorization").and_then(Value::as_str).filter(|a| !a.is_empty());
    if server.get("proxied").and_then(Value::as_bool) == Some(true) {
        return authorization.map(|a| vec![("Authorization".to_string(), format!("Bearer {a}"))]).unwrap_or_default();
    }
    let mut headers = Vec::new();
    for (key, value) in pairs(server["config"].get("headers")) {
        set(&mut headers, key, value);
    }
    let named = headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("authorization"));
    if let Some(a) = authorization
        && !named
    {
        set(&mut headers, "Authorization".into(), format!("Bearer {a}"));
    }
    headers
}

fn name_values(list: Vec<(String, String)>) -> Value {
    Value::Array(list.into_iter().map(|(name, value)| json!({"name": name, "value": value})).collect())
}

fn drop_entry(name: &str, reason: &str, detail: &str) -> Value {
    json!({"name": name, "reason": reason, "detail": detail})
}

/// Result of [`acp_mcp_servers`]: the `mcpServers` list for the session and what was left out.
#[derive(Debug, Clone, PartialEq)]
pub struct McpHandoff {
    pub servers: Vec<Value>,
    pub dropped: Vec<Value>,
    /// The name of each server in the list, with its name in the settings.
    pub names: Vec<(String, String)>,
}

/// `acpMcpServers`. `servers` are resolved servers (TS `UsableMcpServer` JSON); `own` the names the
/// app's own bridge servers use.
pub fn acp_mcp_servers(servers: &[Value], own: &[String], options: &McpForm) -> McpHandoff {
    acp_mcp_servers_with(servers, own, options, &|name| std::env::var(name).ok())
}

/// [`acp_mcp_servers`] with a custom lookup for `envPassthrough` variables.
pub fn acp_mcp_servers_with(
    servers: &[Value],
    own: &[String],
    options: &McpForm,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> McpHandoff {
    let mut entries: Vec<Value> = Vec::new();
    let mut dropped = Vec::new();
    let mut names = Vec::new();
    let configured: Vec<&str> = servers.iter().filter_map(|s| s["config"]["name"].as_str()).collect();
    let limit = options.limit.unwrap_or(usize::MAX);
    for server in servers {
        let config = &server["config"];
        let config_name = config["name"].as_str().unwrap_or("");
        if let Some(error) = server.get("error").and_then(Value::as_str) {
            dropped.push(drop_entry(config_name, server["reason"].as_str().unwrap_or("unusable"), error));
            continue;
        }
        if entries.len() >= limit {
            dropped.push(drop_entry(config_name, "provider_limit", PROVIDER_LIMIT));
            continue;
        }
        let name = acp_mcp_server_name(config, own, options);
        let taken = entries.iter().any(|e| e["name"].as_str() == Some(name.as_str()));
        if taken || (name != config_name && (configured.contains(&name.as_str()) || is_reserved_name(&name))) {
            dropped.push(drop_entry(config_name, "name_conflict", NAME_CONFLICT));
            continue;
        }
        let mut entry = Map::new();
        if config["transport"].as_str() == Some("stdio") {
            let working = config.get("workingDirectory").and_then(Value::as_str).is_some_and(|w| !w.is_empty());
            if working && !options.relays_stdio {
                dropped.push(drop_entry(config_name, "working_directory_unsupported", WORKING_DIRECTORY_UNSUPPORTED));
                continue;
            }
            entry.insert("name".into(), json!(name));
            entry.insert("command".into(), server["command"].clone());
            entry.insert("args".into(), server["args"].clone());
            entry.insert("env".into(), name_values(launch_environment(server, lookup)));
            if working {
                entry.insert("cwd".into(), server["workingDirectory"].clone());
            }
        } else {
            entry.insert("type".into(), json!("http"));
            entry.insert("name".into(), json!(name));
            entry.insert("url".into(), server["url"].clone());
            entry.insert("headers".into(), name_values(handoff_headers(server)));
        }
        entries.push(Value::Object(entry));
        names.push((name, config_name.to_string()));
    }
    McpHandoff { servers: entries, dropped, names }
}

/// `claudeMcpServers(servers, userAgent)`: the resolved servers by their configured name, in Claude's form (`{ type:
/// "stdio", command, args, env, cwd? }` or `{ type: "http", url, headers }`), which Claude and Pi take. A server with
/// an `error` is dropped. `user_agent` is added to the headers of a web server that does not name one.
pub fn claude_mcp_servers(servers: &[Value], user_agent: Option<&str>) -> (Vec<(String, Value)>, Vec<Value>) {
    let lookup = |name: &str| std::env::var(name).ok();
    let mut record: Vec<(String, Value)> = Vec::new();
    let mut dropped = Vec::new();
    for server in servers {
        let config = &server["config"];
        let name = config["name"].as_str().unwrap_or("").to_string();
        if let Some(error) = server.get("error").and_then(Value::as_str) {
            dropped.push(drop_entry(&name, server["reason"].as_str().unwrap_or("unusable"), error));
            continue;
        }
        let entry = if config["transport"].as_str() == Some("stdio") {
            let env: Map<String, Value> =
                launch_environment(server, &lookup).into_iter().map(|(key, value)| (key, json!(value))).collect();
            let mut entry = json!({ "type": "stdio", "command": server["command"], "args": server["args"], "env": env });
            if server.get("workingDirectory").and_then(Value::as_str).is_some_and(|w| !w.is_empty()) {
                entry["cwd"] = server["workingDirectory"].clone();
            }
            entry
        } else {
            let mut headers = handoff_headers(server);
            if let Some(agent) = user_agent
                && !headers.iter().any(|(key, _)| key.eq_ignore_ascii_case("user-agent"))
            {
                headers.push(("User-Agent".into(), agent.into()));
            }
            let headers: Map<String, Value> = headers.into_iter().map(|(key, value)| (key, json!(value))).collect();
            json!({ "type": "http", "url": server["url"], "headers": headers })
        };
        match record.iter_mut().find(|(known, _)| *known == name) {
            Some(slot) => slot.1 = entry,
            None => record.push((name, entry)),
        }
    }
    (record, dropped)
}
