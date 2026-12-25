//! `context.agentEnvironment(inherited, gitConfig)` (`application-services.ts`: the display variables and the GitHub
//! connector's) against TS. The fixture `fixtures/agent-environment.cases.json` is recorded from the real TS parts
//! (`agentDisplayEnvironment`, `GitHubConnectorService.agentEnvironment`) by `tests/ts/record-agent-environment.ts`:
//!   bun --preload ./crates/connectors/tests/ts/electron-stub.ts crates/connectors/tests/ts/record-agent-environment.ts
//! Cases without a connection (no record, or no GitHub App) run through `Connectors::agent_environment_on`, so the
//! "agent may use GitHub" gate is the real one; connected cases build the GitHub part from the tool files folder.
mod common;

use codebot_connectors::agent_environment::{self, Env};
use codebot_connectors::github::GitHubParts;
use codebot_connectors::github::tools::{GitConfigForm, ToolFiles};
use codebot_connectors::{Connectors, ConnectorsConfig};
use codebot_services::connectors::GitHubAppConfig;
use common::use_test_keys;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;

fn fixture() -> Vec<Value> {
    let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/agent-environment.cases.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

fn map(value: &Value) -> BTreeMap<String, String> {
    value.as_object().unwrap().iter().map(|(key, value)| (key.clone(), value.as_str().unwrap().to_owned())).collect()
}

fn ordered(value: &Value) -> Env {
    value.as_object().unwrap().iter().map(|(key, value)| (key.clone(), value.as_str().unwrap().to_owned())).collect()
}

fn form(value: &Value) -> GitConfigForm {
    if value == "count" { GitConfigForm::Count } else { GitConfigForm::Parameters }
}

fn not_connected(folder: &std::path::Path, app: bool) -> std::sync::Arc<Connectors> {
    use_test_keys();
    let mut config = ConnectorsConfig::new(folder.join("data"));
    let mut parts = GitHubParts::system("http://api.test".to_owned());
    parts.app = app.then(|| GitHubAppConfig { client_id: "Iv1.test".into(), slug: "codebot-test".into() });
    parts.proxy = false;
    config.github_parts = Some(parts);
    Connectors::new(config)
}

#[cfg_attr(windows, ignore = "the recording has POSIX paths")]
#[test]
fn agent_environment_matches_typescript() {
    let cases = fixture();
    assert_eq!(cases.len(), 12);
    let folder = tempfile::tempdir().unwrap();
    for case in &cases {
        let name = case["name"].as_str().unwrap();
        let tool_directory = case["toolDirectory"].as_str().unwrap();
        if cfg!(windows) && tool_directory.contains('\\') {
            continue; // recorded with POSIX `path.join`; Windows joins with `\` in both apps
        }
        let platform = case["platform"].as_str().unwrap();
        let environment = map(&case["environment"]);
        let inherited = map(&case["inherited"]);
        let form = form(&case["gitConfig"]);
        let actual = if case["connected"] == true && case["app"] == true {
            let github = ToolFiles::new(PathBuf::from(tool_directory)).agent_environment(&inherited, form);
            agent_environment::merge([agent_environment::display_environment(platform, &environment), github])
        } else {
            let connectors = not_connected(&folder.path().join(name.replace(' ', "-")), case["app"] == true);
            connectors.agent_environment_on(platform, &environment, &inherited, form)
        };
        assert_eq!(actual, ordered(&case["expected"]), "{name}");
    }
}

#[test]
fn display_helpers_follow_agent_display_ts() {
    let display = BTreeMap::from([("CODEBOT_AGENT_DISPLAY".to_owned(), ":7".to_owned())]);
    assert!(agent_environment::has_separate_display("linux", &display));
    assert!(!agent_environment::has_separate_display("darwin", &display));
    assert!(!agent_environment::has_separate_display("linux", &BTreeMap::new()));
    let merged = agent_environment::merge([
        vec![("A".to_owned(), "1".to_owned()), ("B".to_owned(), "2".to_owned())],
        vec![("C".to_owned(), "3".to_owned()), ("A".to_owned(), "4".to_owned())],
    ]);
    assert_eq!(merged, vec![("A".to_owned(), "4".to_owned()), ("B".to_owned(), "2".to_owned()), ("C".to_owned(), "3".to_owned())]);
}

#[test]
fn agent_environment_of_this_process_has_no_github_part_without_a_connection() {
    let folder = tempfile::tempdir().unwrap();
    let connectors = not_connected(folder.path(), true);
    let environment = connectors.agent_environment(None, GitConfigForm::Parameters);
    assert!(environment.iter().all(|(key, _)| key == "DISPLAY"), "{environment:?}");
}
