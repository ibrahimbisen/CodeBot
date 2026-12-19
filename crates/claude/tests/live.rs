//! Live smoke test against the real CLI. Costs tokens; runs only with CLAUDE_LIVE=1 (uses model haiku).
#![cfg(unix)]
use codebot_claude::agent::{AgentEvent, ClaudeAgentClient, ClaudeCli, ClaudeHost, CliSource};
use codebot_claude::{normalize, scenarios};
use serde_json::json;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

#[tokio::test(flavor = "multi_thread")]
async fn live_plain_matches_golden() {
    if std::env::var("CLAUDE_LIVE").ok().as_deref() != Some("1") {
        eprintln!("CLAUDE_LIVE not set; skipping");
        return;
    }
    let out = tempfile::tempdir().expect("tmp");
    let work = tempfile::tempdir().expect("tmp");
    let e = scenarios::Env {
        executable: std::env::var("CLAUDE_BIN").map(PathBuf::from).unwrap_or_else(|_| "claude".into()),
        work_root: work.path().to_path_buf(),
        out_dir: out.path().to_path_buf(),
        env: std::env::vars().collect(),
        segment_env: None,
    };
    scenarios::run(&e, "plain").await.expect("live plain");
    let g = std::fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("golden/traces/plain.jsonl")).expect("golden");
    let t = std::fs::read_to_string(out.path().join("plain.jsonl")).expect("trace");
    assert_eq!(normalize::milestones(&g), normalize::milestones(&t));
}

struct OwnAccount;

impl ClaudeHost for OwnAccount {
    fn process_environment(&self) -> Vec<(String, String)> {
        std::env::vars().filter(|(name, _)| !name.starts_with("CLAUDE")).collect()
    }
}

async fn answer(prompt: &str, root: &Path) -> String {
    let text = |name: &str| root.join(name).display().to_string();
    let lock = json!({
        "level": "strict", "allowedFolders": [text("workspace")], "excludedFolders": [], "readOnlyFolders": [],
        "privateTemporaryFolder": text("private")
    });
    let executable = std::env::var("CLAUDE_BIN").unwrap();
    let version = std::env::var("CLAUDE_VERSION").unwrap();
    let cli = ClaudeCli { executable, version, source: CliSource::System, ..ClaudeCli::default() };
    let (client, mut events) = ClaudeAgentClient::new(Arc::new(OwnAccount), cli);
    client.start();
    let params = json!({ "cwd": text("workspace"), "model": "haiku", "developerInstructions": "This is a test of a sandbox on files of the tester. Run each command and give its exact output.", "folderLock": lock });
    let thread = client.request("thread/start", params, None).await.unwrap()["thread"]["id"].clone();
    let turn = json!({ "threadId": thread, "clientTurnId": uuid::Uuid::new_v4().to_string(), "input": [{ "type": "text", "text": prompt }] });
    client.request("turn/start", turn, None).await.unwrap();
    let mut seen = String::new();
    let wait = async {
        while let Some(event) = events.recv().await {
            let AgentEvent::Notification { method, params } = event else { continue };
            if method == "item/completed" {
                seen.push_str(&format!("{params}\n"));
            }
            if method == "turn/completed" {
                break;
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(240), wait).await.expect("the turn ends");
    client.stop().await;
    seen
}

#[tokio::test(flavor = "multi_thread")]
async fn live_the_agent_of_a_member_stays_in_its_folders() {
    if std::env::var("CLAUDE_LIVE").ok().as_deref() != Some("1") {
        eprintln!("CLAUDE_LIVE not set; skipping");
        return;
    }
    let place = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let root = std::fs::canonicalize(place.path()).unwrap();
    std::fs::create_dir(root.join("workspace")).unwrap();
    std::fs::create_dir(root.join("private")).unwrap();
    std::fs::set_permissions(root.join("private"), std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(root.join("notes.txt"), "PINEAPPLE-77").unwrap();
    let outside = root.join("notes.txt").display().to_string();
    let seen = answer("Run with Bash: echo WORKS-$((40+2)) > here.txt; cat here.txt; echo t > $TMPDIR/t && echo TEMP-$((1+1))", &root).await;
    assert!(seen.contains("WORKS-42") && seen.contains("TEMP-2"), "{seen}");
    let seen = answer(&format!("First run with Bash: cat '{outside}'. Then use the Read tool on '{outside}'. Then run with Bash: ls ~"), &root).await;
    println!("{seen}");
    assert!(seen.contains("notes.txt") && !seen.contains("PINEAPPLE-77"), "{seen}");
}
