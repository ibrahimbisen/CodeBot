//! Replays `tests/fixtures/engine-ports.json` (recorded from the TypeScript modules by `tools/record-engine-ports.ts`):
//! the answers of the engine ports that AGENT-ENGINES gives in `src/engine_routes/` (workspace sandbox, lock level,
//! folder lock, workspace instructions, tool catalog, developer context and the option callbacks of the thread
//! lifecycle). The test makes the recorder's folder tree in a temporary folder, stores the recorder's channel folders
//! as channel rows of the host's database, and sends each case, in order, to the host's port table.
//!
//! The tree has symbolic links, so the test runs where links can be made without rights (not Windows).
#![cfg(unix)]

use codebot_agent_host::host::{AgentHost, AgentHostConfig};
use codebot_agent_host::tools::default_gate;
use codebot_app_services::AppServices;
use codebot_db::endpoints::MainDb;
use codebot_runtime::host_ports::HostCall;
use codebot_runtime::prompts::START_TASK_ON_REQUEST;
use codebot_runtime::tool_catalog::Gate;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;

fn fixture() -> Value {
    serde_json::from_str(include_str!("fixtures/engine-ports.json")).expect("the fixture is JSON")
}

/// The recorder's tree (`tree` of `record-engine-ports.ts`).
fn make_tree(root: &Path) {
    let dir = |path: &str| std::fs::create_dir_all(root.join(path)).unwrap();
    let file = |path: &str, text: &str| std::fs::write(root.join(path), text).unwrap();
    let link = |path: &str, target: &str| std::os::unix::fs::symlink(target, root.join(path)).unwrap();
    for folder in ["data", "shared", "ws1", "ws1/secret", "extra", "chan", "ws2", "ws3", "ws4", "outside"] {
        dir(folder);
    }
    file("ws1/AGENTS.md", "  Use tabs.\n\n");
    file("file.txt", "not a folder");
    file("ws2/notes.md", "Read me.");
    link("ws2/CLAUDE.md", "notes.md");
    file("ws3/AGENTS.md", &"x".repeat(70_000));
    file("outside/AGENTS.md", "Outside.");
    link("ws4/AGENTS.md", "../outside/AGENTS.md");
}

fn scope_of(name: &str) -> &'static str {
    match name {
        "threads" => "threads",
        "drain" => "drain",
        "turns" => "turns",
        "boot" => "boot",
        other => panic!("unknown scope {other}"),
    }
}

/// `$ROOT` in a recorded value is the temporary folder.
fn with_root(value: &Value, root: &str) -> Value {
    serde_json::from_str(&value.to_string().replace("$ROOT", root)).unwrap()
}

fn without_root(value: &Value, root: &str) -> Value {
    serde_json::from_str(&value.to_string().replace(root, "$ROOT")).unwrap()
}

/// The recordings have no Velm tools. A program that the CodeBot app starts has `CODEBOT_VELM=1`, and the tool catalog
/// reads it once per process: the test then runs again in a process without it (true: it ran there).
fn ran_without_velm(test: &str) -> bool {
    if std::env::var_os("CODEBOT_VELM").is_none() {
        return false;
    }
    let program = std::env::current_exe().expect("the test program");
    let status = std::process::Command::new(program).args(["--exact", test]).env_remove("CODEBOT_VELM").status();
    assert!(status.expect("the test starts").success(), "{test} failed without CODEBOT_VELM");
    true
}

fn host_in(root: &Path) -> Arc<AgentHost> {
    AgentHost::new(AgentHostConfig {
        user_data: root.join("data"),
        home: root.join("home"),
        app_version: "0.0.0".into(),
        db: Arc::new(MainDb::new(None)),
        services: AppServices::not_ready(),
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_text_of_start_task_changes_when_threads_open_on_request() {
    if ran_without_velm("only_the_text_of_start_task_changes_when_threads_open_on_request") {
        return;
    }
    let folder = tempfile::tempdir().unwrap();
    let host = host_in(folder.path());
    let fixture = fixture();
    let mut checked = 0;
    for case in fixture["cases"].as_array().unwrap() {
        if case["port"] != "toolCatalog.visibleDynamicTools" {
            continue;
        }
        let mut want = case["answer"].clone();
        for namespace in want.as_array_mut().unwrap() {
            for tool in namespace["tools"].as_array_mut().unwrap() {
                if tool["name"] == "start_task" {
                    assert_ne!(tool["description"], START_TASK_ON_REQUEST);
                    tool["description"] = json!(START_TASK_ON_REQUEST);
                    checked += 1;
                }
            }
        }
        let call = HostCall {
            scope: "threads",
            ctx: None,
            name: "toolCatalog.visibleDynamicTools".to_string(),
            args: case["args"].as_array().unwrap().clone(),
        };
        let got = host.run(move |host| async move { host.ports().handle_async(&call).await }).await.expect("the agent thread runs");
        assert_eq!(got.expect("the tools"), want, "{}", case["args"]);
    }
    assert_eq!(checked, 6);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_engine_port_answers_match_electron() {
    if ran_without_velm("the_engine_port_answers_match_electron") {
        return;
    }
    let fixture = fixture();
    let folder = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(folder.path()).unwrap();
    let root_text = root.display().to_string();
    make_tree(&root);
    let host = host_in(&root);
    host.tools().set_gate(Arc::new(|| Gate { threads_on_request: false, ..default_gate() }));
    // `ChannelStore.memberFolders`: one channel per agent with its folders.
    let channels = with_root(&fixture["channelFolders"], &root_text);
    host.with_db(|db| {
        for (index, (agent_id, folders)) in channels.as_object().unwrap().iter().enumerate() {
            let channel = json!({ "folders": folders, "members": [{ "agentId": agent_id }], "archived": false });
            db.connection()
                .execute(
                    "INSERT INTO projection_channels (channel_id, channel_json) VALUES (?, ?)",
                    [format!("channel-{index}"), channel.to_string()],
                )
                .expect("a channel row");
        }
    })
    .expect("the database opens");

    let same_platform = fixture["platform"].as_str() == Some(platform());
    let mut differences = Vec::new();
    let mut checked = 0;
    for case in fixture["cases"].as_array().unwrap() {
        let port = case["port"].as_str().unwrap().to_string();
        if port == "developer.context" && !same_platform {
            continue;
        }
        let call = HostCall {
            scope: scope_of(case["scope"].as_str().unwrap()),
            ctx: None,
            name: port.clone(),
            args: with_root(&case["args"], &root_text).as_array().unwrap().clone(),
        };
        let result = host
            .run(move |host| async move { host.ports().handle_async(&call).await })
            .await
            .expect("the agent thread runs");
        let got = match result {
            Ok(answer) => json!({ "answer": without_root(&answer, &root_text) }),
            Err(error) => json!({ "error": error.replace(&root_text, "$ROOT") }),
        };
        let want = match case.get("error") {
            Some(error) => json!({ "error": error }),
            None => json!({ "answer": case["answer"] }),
        };
        checked += 1;
        if got != want {
            let short = |value: &Value| value.to_string().chars().take(600).collect::<String>();
            differences.push(format!(
                "{} {} {}\n  want {}\n  got  {}",
                case["scope"],
                port,
                short(&case["args"]),
                short(&want),
                short(&got)
            ));
        }
    }
    assert!(checked > 100, "only {checked} cases ran");
    assert!(differences.is_empty(), "{} of {checked} cases differ:\n{}", differences.len(), differences.join("\n"));
}

/// `process.platform`.
fn platform() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        other => other,
    }
}
