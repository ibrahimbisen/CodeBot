//! The files with secrets of a Claude process: `writeClaudeFlagSettings`, `writeClaudeMcpConfig` and
//! `removeClaudeQueryFile` of the TypeScript client.
#![cfg(unix)]

mod support;

use serde_json::{Value, json};
use std::path::Path;
use support::World;

const TOKEN: &str = "example-gateway-token";
const OTHER: &str = "example-team-token";

/// The settings of a person who uses Claude through a cloud, with a value that has nothing to do with the sign-in.
fn world_with_sign_in() -> World {
    let world = World::new();
    let settings = json!({
        "apiKeyHelper": "/usr/local/bin/key-helper",
        "model": "opus",
        "env": {"CLAUDE_CODE_USE_BEDROCK": "1", "ANTHROPIC_AUTH_TOKEN": TOKEN, "TEAM_TOKEN": OTHER},
    });
    std::fs::write(world.config_directory().join("settings.json"), settings.to_string()).expect("settings");
    world
}

fn file_of(world: &World, launch: usize, option: &str) -> (String, Value) {
    let entry = &world.launches()[launch];
    let file = &entry[option];
    assert_eq!(file["mode"], "600", "{file}");
    assert!(!entry["args"].to_string().contains("example-"), "a secret is on the command line: {}", entry["args"]);
    (file["path"].as_str().expect("path").to_string(), file["body"].clone())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chat_signs_in_with_the_settings_of_the_user() {
    let world = world_with_sign_in();
    let thread = world.start(json!({"codebotAgentId": "agent"})).await;

    let (path, body) = file_of(&world, 0, "settings");
    assert_eq!(body["apiKeyHelper"], "/usr/local/bin/key-helper");
    assert_eq!(body["env"]["CLAUDE_CODE_USE_BEDROCK"], "1");
    assert_eq!(body["env"]["ANTHROPIC_AUTH_TOKEN"], TOKEN);
    assert_eq!(body["env"]["TEAM_TOKEN"], OTHER);
    assert_eq!(body["disableRemoteControl"], true, "the app's own settings stay");
    assert!(body.get("model").is_none(), "{body}");
    assert!(Path::new(&path).exists(), "the CLI can read its settings again");

    world.client.release_thread(&thread, true);
    assert!(!Path::new(&path).exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_one_shot_turn_signs_in_with_the_settings_of_the_user() {
    let world = world_with_sign_in();
    world.start(json!({"profileGeneration": true, "persistSession": false})).await;

    let (_, body) = file_of(&world, 0, "settings");
    assert_eq!(body["apiKeyHelper"], "/usr/local/bin/key-helper");
    assert_eq!(body["env"]["ANTHROPIC_AUTH_TOKEN"], TOKEN);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_workspace_only_chat_keeps_its_sandbox_in_the_same_file() {
    let world = world_with_sign_in();
    world.start(json!({"workspaceOnly": true})).await;

    let (_, body) = file_of(&world, 0, "settings");
    assert_eq!(body["apiKeyHelper"], "/usr/local/bin/key-helper");
    assert_eq!(body["sandbox"]["enabled"], true);
    assert_eq!(body["sandbox"]["allowUnsandboxedCommands"], false);
}

/// The agent of another person signs in with the owner's account, and gets nothing else of the owner's settings.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_agent_of_another_person_gets_only_the_sign_in() {
    let world = world_with_sign_in();
    let private = world.folder.path().join("private");
    std::fs::create_dir_all(&private).expect("private");
    let lock = json!({
        "level": "strict",
        "allowedFolders": [world.cwd()],
        "excludedFolders": [],
        "readOnlyFolders": [],
        "privateTemporaryFolder": private,
    });
    world.start(json!({"folderLock": lock})).await;

    let launch = world.launches().len() - 1;
    let (_, body) = file_of(&world, launch, "settings");
    assert_eq!(body["env"]["CLAUDE_CODE_USE_BEDROCK"], "1");
    assert_eq!(body["env"]["ANTHROPIC_AUTH_TOKEN"], TOKEN);
    assert!(body["env"].get("TEAM_TOKEN").is_none(), "{body}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_servers_of_a_chat_stay_in_a_file_only_until_claude_has_read_them() {
    let world = World::new();
    let server = json!({"type": "http", "url": "https://mcp.example.com", "headers": {"Authorization": TOKEN}});
    world.host.servers.lock().unwrap().push(("tickets".into(), server.clone()));
    let first = world.start(json!({"codebotAgentId": "agent"})).await;
    let second = world.start(json!({"codebotAgentId": "agent"})).await;

    let (path, body) = file_of(&world, 0, "mcpConfig");
    let (other, _) = file_of(&world, 1, "mcpConfig");
    assert_eq!(body, json!({"mcpServers": {"tickets": server}}));
    assert_ne!(path, other);
    world.until("removed", || !Path::new(&path).exists() && !Path::new(&other).exists()).await;
    assert!(world.runs(&first) && world.runs(&second));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_checks_of_the_provider_keep_the_sign_in_off_the_command_line() {
    let world = world_with_sign_in();
    for (launch, method) in ["model/list", "codebot/slashCommands/probe"].into_iter().enumerate() {
        world.request(method, json!({})).await.unwrap_or_else(|error| panic!("{method}: {error}"));
        let (path, body) = file_of(&world, launch, "settings");
        assert_eq!(body["env"]["ANTHROPIC_AUTH_TOKEN"], TOKEN, "{method}");
        assert!(!Path::new(&path).exists(), "{method}");
    }
}
