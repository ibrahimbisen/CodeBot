use std::collections::BTreeSet;
use std::sync::{Arc, Weak};

use codebot_agent_host::background_processes::agent_process_marker;
use codebot_agent_host::providers::host_context::HostContext;
use codebot_agent_host::providers::{AgentGitConfig, EmptyContext, ProviderContext};

const PROVIDERS: &str = include_str!("../src/providers/mod.rs");
const HOST: &str = include_str!("../src/providers/host_context.rs");
const ACCOUNTS: &str = include_str!("../src/providers/runtime/accounts.rs");
const CLIENT: &str = include_str!("../src/providers/client.rs");
const ENGINE: &str = include_str!("../../runtime/src/agent_client.rs");
const SERVICE: &str = include_str!("../../app-services/src/agents.rs");
const HOST_SERVICE: &str = include_str!("../src/service.rs");

fn block<'a>(source: &'a str, start: &str) -> &'a str {
    let from = source.find(start).unwrap_or_else(|| panic!("The source has no \"{start}\"."));
    let mut depth = 0usize;
    for (at, c) in source[from..].char_indices() {
        match c {
            '{' => depth += 1,
            '}' if depth == 1 => return &source[from..from + at],
            '}' => depth -= 1,
            _ => {}
        }
    }
    panic!("\"{start}\" has no end.");
}

fn methods(block: &str) -> BTreeSet<&str> {
    block
        .lines()
        .filter_map(|line| line.strip_prefix("    fn ").or_else(|| line.strip_prefix("    async fn ")))
        .filter_map(|line| line.split(['(', '<']).next())
        .collect()
}

#[test]
fn every_wrapper_of_the_provider_context_passes_every_value_on() {
    let asked = methods(block(PROVIDERS, "pub trait ProviderContext"));
    assert!(asked.contains("claude_user_mcp") && asked.len() > 30, "{asked:?}");
    let wrappers = [
        ("ConfinedContext", block(PROVIDERS, "impl ProviderContext for ConfinedContext")),
        ("HostContext", block(HOST, "impl ProviderContext for HostContext")),
        ("AccountContext", block(ACCOUNTS, "impl ProviderContext for AccountContext")),
    ];
    for (name, body) in wrappers {
        let answered = methods(body);
        let missing: Vec<&&str> = asked.difference(&answered).collect();
        assert!(missing.is_empty(), "{name} does not pass on {missing:?}");
    }
}

#[test]
fn the_engines_get_every_answer_of_the_provider_client() {
    let asked = methods(block(ENGINE, "pub trait AgentClient"));
    assert!(asked.contains("catalog_as_mcp_tools") && asked.len() > 25, "{asked:?}");
    let answered = methods(block(CLIENT, "impl engine::AgentClient for EngineClient"));
    let missing: Vec<&&str> = asked.difference(&answered).filter(|name| **name != "read_usage_text").collect();
    assert!(missing.is_empty(), "the engine client does not pass on {missing:?}");
}

#[test]
fn the_app_gets_a_real_answer_from_every_method_of_the_agent_service() {
    let asked = methods(block(SERVICE, "pub trait AgentService"));
    assert!(asked.contains("agent_chat") && asked.len() > 200, "{asked:?}");
    let answered = methods(block(HOST_SERVICE, "impl AgentService for AgentHost"));
    let missing: Vec<&&str> = asked.difference(&answered).collect();
    assert!(missing.is_empty(), "the agent host has no answer for {missing:?}");
}

#[test]
fn every_agent_process_has_the_mark_that_finds_it_after_the_app_ended() {
    let context = HostContext::new(Arc::new(EmptyContext), Weak::new());
    assert!(context.agent_environment().contains(&agent_process_marker()));
    assert!(context.agent_environment_reader(AgentGitConfig::Count)().contains(&agent_process_marker()));
}
