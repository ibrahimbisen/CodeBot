use super::mcp::gateway;
use crate::host::AgentHost;
use crate::providers::McpStartupFailure;
use codebot_mcp::gateway::GITHUB_CONNECTOR_MCP_SERVER_ID;
use codebot_providers::acp_mcp::grok_name;
use codebot_runtime::tools::net::mcp::{COMPUTER_USE_MCP_SERVER_ID, McpServerConfig, provider_mcp_server_name};

fn built_in(id: &str) -> bool {
    id == COMPUTER_USE_MCP_SERVER_ID || id == GITHUB_CONNECTOR_MCP_SERVER_ID
}

fn word_character(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn bounded(message: &str, text: &str, before: impl Fn(&str) -> bool, after: impl Fn(Option<char>) -> bool) -> bool {
    !text.is_empty()
        && message
            .match_indices(text)
            .any(|(at, found)| before(&message[..at]) && after(message[at + found.len()..].chars().next()))
}

fn names_host(message: &str, host: &str) -> bool {
    bounded(
        message,
        host,
        |before| before.ends_with("//") || before.ends_with('@'),
        |next| !next.is_some_and(|c| word_character(c) || c == '.' || c == '-'),
    )
}

fn names_word(message: &str, word: &str) -> bool {
    let part = |c: char| word_character(c) || c == '-';
    bounded(message, word, |before| !before.chars().next_back().is_some_and(part), |next| !next.is_some_and(part))
}

fn names_server(message: &str, name: &str) -> bool {
    let given = provider_mcp_server_name(name);
    names_word(message, name)
        || (given.contains(|c: char| c.is_ascii_alphanumeric())
            && (names_word(message, &given) || names_word(message, &grok_name(&given))))
}

fn address(config: &McpServerConfig) -> Option<(String, String)> {
    if config.transport != "http" {
        return None;
    }
    let url = url::Url::parse(&config.url).ok()?;
    let host = url.host_str().filter(|host| !host.is_empty())?;
    let host = url.port().map_or_else(|| host.to_owned(), |port| format!("{host}:{port}"));
    Some((host, url.path().to_owned()))
}

fn server_in(configs: &[McpServerConfig], handed_off: &[String], message: &str) -> Option<(String, bool)> {
    let mut by_host: Vec<(&McpServerConfig, String)> = configs
        .iter()
        .filter_map(|config| {
            let (host, path) = address(config)?;
            names_host(message, &host).then_some((config, path))
        })
        .collect();
    by_host.sort_by_key(|(_, path)| std::cmp::Reverse(path.len()));
    let by_address = by_host.iter().find(|(_, path)| path != "/" && message.contains(path.as_str())).or(by_host.first());
    if let Some((config, _)) = by_address {
        return Some((config.name.clone(), built_in(&config.id)));
    }
    if let Some(config) = configs.iter().find(|config| names_server(message, &config.name)) {
        return Some((config.name.clone(), built_in(&config.id)));
    }
    handed_off.iter().find(|name| names_server(message, name)).map(|name| (name.clone(), false))
}

pub fn server_in_diagnostic(host: &AgentHost, message: &str) -> Option<(String, bool)> {
    let gateway = gateway(host);
    let configs = gateway.enabled().unwrap_or_default();
    server_in(&configs, &gateway.handoff_names(), message)
}

fn server_of_key<'a>(configs: &'a [McpServerConfig], key: &str) -> Option<&'a McpServerConfig> {
    let own = |config: &&McpServerConfig| key == format!("codebot_{}", provider_mcp_server_name(&config.name));
    let given = |config: &&McpServerConfig| key == provider_mcp_server_name(&config.name);
    configs
        .iter()
        .find(own)
        .or_else(|| configs.iter().find(given))
        .or_else(|| configs.iter().find(|config| key == config.name))
}

fn failure_of(provider: &str, key: &str, config: &McpServerConfig) -> McpStartupFailure {
    let github_key = match provider {
        "codex" => format!("codebot_{}", provider_mcp_server_name(&config.name)),
        _ => config.name.clone(),
    };
    McpStartupFailure {
        id: config.id.clone(),
        server: (!built_in(&config.id)).then(|| config.name.clone()),
        github_tools: config.id == GITHUB_CONNECTOR_MCP_SERVER_ID && key == github_key,
    }
}

pub fn startup_failure(host: &AgentHost, provider: &str, key: &str) -> Option<McpStartupFailure> {
    let gateway = gateway(host);
    let configs = gateway.enabled().unwrap_or_default();
    let config = server_of_key(&configs, key)?;
    let failure = failure_of(provider, key, config);
    if failure.server.is_some() {
        gateway.record_failed_start(config);
    }
    Some(failure)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn server(id: &str, name: &str, url: &str) -> McpServerConfig {
        let transport = if url.is_empty() { "stdio" } else { "http" };
        McpServerConfig::from_json(&json!({
            "id": id, "name": name, "transport": transport, "enabled": true, "command": "c", "args": [], "env": [],
            "envPassthrough": [], "workingDirectory": "", "url": url, "headers": [],
        }))
        .expect("a server")
    }

    #[test]
    fn a_log_line_names_the_server_by_its_address_or_its_name() {
        let configs = [
            server("a", "Docs", "https://mcp.example.com/docs"),
            server("b", "Issues", "https://mcp.example.com/issues"),
            server("c", "my files", ""),
            server(GITHUB_CONNECTOR_MCP_SERVER_ID, "github", "http://127.0.0.1:4100/github"),
        ];
        let find = |message: &str| server_in(&configs, &["old-one".to_owned()], message);
        assert_eq!(find("error: https://mcp.example.com/issues answered 500"), Some(("Issues".into(), false)));
        assert_eq!(find("error: https://mcp.example.com.evil.test/docs answered 500"), None);
        assert_eq!(find("MCP client for `my_files` failed to start"), Some(("my files".into(), false)));
        assert_eq!(find("MCP client for my_files2 failed to start"), None);
        assert_eq!(find("error at http://127.0.0.1:4100/github"), Some(("github".into(), true)));
        assert_eq!(find("MCP server old-one stopped"), Some(("old-one".into(), false)));
        assert_eq!(find("something else failed"), None);
    }

    #[test]
    fn a_start_status_finds_its_server() {
        let configs = [
            server("a", "my files", ""),
            server(GITHUB_CONNECTOR_MCP_SERVER_ID, "github", "http://127.0.0.1:4100/"),
            server(COMPUTER_USE_MCP_SERVER_ID, "computer_use", ""),
        ];
        let of = |provider: &str, key: &str| server_of_key(&configs, key).map(|config| failure_of(provider, key, config));
        let files = McpStartupFailure { id: "a".into(), server: Some("my files".into()), github_tools: false };
        assert_eq!(of("codex", "codebot_my_files"), Some(files.clone()));
        assert_eq!(of("claude", "my_files"), Some(files));
        let github = of("codex", "codebot_github").expect("github");
        assert!(github.github_tools && github.server.is_none());
        assert!(!of("codex", "github").expect("the user's own github server").github_tools);
        assert!(of("claude", "github").expect("github").github_tools);
        assert_eq!(of("codex", "computer_use").expect("computer use").server, None);
        assert_eq!(of("codex", "unknown"), None);
    }
}
