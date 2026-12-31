#[cfg(unix)]
#[path = "../../bridge/tests/support/executable.rs"]
mod executable;
use std::path::{Path, PathBuf};
use std::time::Duration;

use codebot_providers::codex::{CodexClient, CodexConfig, Event};
use serde_json::{Value, json};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests")
}

fn has_node() -> bool {
    std::process::Command::new("node").arg("--version").output().is_ok_and(|o| o.status.success())
}

fn scratch_folder() -> PathBuf {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let folder = std::env::temp_dir().join(format!("ts-compare-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    folder
}

#[cfg(unix)]
fn executable_copy(script: &Path, folder: &Path) -> PathBuf {
    let target = folder.join(script.file_name().unwrap());
    executable::write(&target, std::fs::read(script).unwrap());
    target
}

fn json_lines(text: &str) -> Vec<Value> {
    text.lines().filter(|line| !line.trim().is_empty()).map(|line| serde_json::from_str(line).unwrap()).collect()
}

#[cfg(unix)]
#[tokio::test]
async fn cli_crash_matches_ts_events() {
    if !has_node() {
        eprintln!("node not found: skipped");
        return;
    }
    let folder = scratch_folder();
    let wire = folder.join("wire.jsonl");
    let tee = executable_copy(&root().join("ts/tee-cli.cjs"), &folder);
    let mut config = CodexConfig::new(tee.to_string_lossy());
    config.extra_env = vec![
        ("TEE_TARGET".into(), root().join("fixtures/fake-codex-ts.cjs").to_string_lossy().into()),
        ("TEE_OUT".into(), wire.to_string_lossy().into()),
        ("CODEBOT_BENCH_CODEX_LOG".into(), folder.join("fake.log").to_string_lossy().into()),
    ];
    let (client, mut events) = CodexClient::new(config);
    client.start().unwrap();
    client
        .request(
            "initialize",
            json!({ "clientInfo": { "name": "codebot", "title": "CodeBot", "version": "0.1.0" }, "capabilities": { "experimentalApi": true } }),
        )
        .await
        .unwrap();
    client.notify("initialized", json!({})).unwrap();
    let failure = client.request("debug/crash", json!({})).await.unwrap_err();
    let mut seen: Vec<Value> = Vec::new();
    while let Ok(Some(event)) = tokio::time::timeout(Duration::from_secs(3), events.recv()).await {
        let exit = matches!(event, Event::Exit { .. });
        seen.push(event.to_trace());
        if exit {
            break;
        }
    }
    let expected: Vec<Value> = serde_json::from_str(include_str!("fixtures/ts-crash.events.json")).unwrap();
    assert_eq!(Value::Array(seen), Value::Array(expected));
    assert_eq!(failure.to_string(), "Codex App Server exited with code 101.");
    let written = json_lines(&std::fs::read_to_string(&wire).unwrap());
    assert_eq!(written, json_lines(include_str!("fixtures/ts-crash.jsonl")));
    let _ = std::fs::remove_dir_all(folder);
}
