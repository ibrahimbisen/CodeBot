#![cfg(unix)]

use async_trait::async_trait;
use codebot_claude::agent::{AgentEvent, ClaudeAgentClient, ClaudeCli, ClaudeHost, CliSource, IdleRelease};
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

struct Host {
    home: PathBuf,
}

#[async_trait]
impl ClaudeHost for Host {
    fn process_environment(&self) -> Vec<(String, String)> {
        vec![
            ("HOME".into(), self.home.to_string_lossy().into_owned()),
            ("PATH".into(), std::env::var("PATH").unwrap_or_default()),
            ("CLAUDE_CONFIG_DIR".into(), self.home.join(".claude").to_string_lossy().into_owned()),
        ]
    }
    fn os_home(&self) -> PathBuf {
        self.home.clone()
    }
}

async fn turn(client: &ClaudeAgentClient, events: &mut mpsc::UnboundedReceiver<AgentEvent>, thread: &str, text: &str) {
    let params = json!({"threadId": thread, "input": [{"type": "text", "text": text}]});
    client.request("turn/start", params, None).await.expect("turn/start");
    let waits = async {
        while let Some(event) = events.recv().await {
            if matches!(event, AgentEvent::Notification { ref method, .. } if method == "turn/completed") {
                return;
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(30), waits).await.expect("turn/completed");
}

async fn start(client: &ClaudeAgentClient, cwd: &std::path::Path) -> String {
    let params = json!({"cwd": cwd.to_string_lossy(), "model": "haiku"});
    let result: Value = client.request("thread/start", params, None).await.expect("thread/start");
    result["thread"]["id"].as_str().expect("thread id").to_string()
}

fn runs(client: &ClaudeAgentClient, thread: &str) -> bool {
    client.thread_processes().iter().any(|(id, _)| id == thread)
}

async fn released(client: &ClaudeAgentClient, thread: &str) -> bool {
    let started = Instant::now();
    while runs(client, thread) && started.elapsed() < Duration::from_secs(10) {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    !runs(client, thread)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn releases_an_idle_process_and_keeps_one_with_background_work() {
    let folder = tempfile::tempdir().expect("folder");
    let home = folder.path().join("home");
    std::fs::create_dir_all(home.join(".claude")).expect("home");
    let fake = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../e2e/fixtures/fake-claude.cjs");
    let launcher = folder.path().join("claude");
    std::fs::write(&launcher, format!("#!/bin/sh\nexec node \"{}\" \"$@\"\n", fake.display())).expect("launcher");
    std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o755)).expect("executable");
    let cli = ClaudeCli { executable: launcher.to_string_lossy().into_owned(), version: "2.1.263".into(), source: CliSource::System, ..ClaudeCli::default() };
    let (client, mut events) = ClaudeAgentClient::new(std::sync::Arc::new(Host { home }), cli);
    let quick = Duration::from_millis(300);
    client.set_idle_release(IdleRelease {
        after_turn: quick,
        own_turn: quick,
        beyond_limit: quick,
        check_every: Duration::from_millis(100),
    });
    client.start();

    let plain = start(&client, folder.path()).await;
    turn(&client, &mut events, &plain, "hello").await;
    assert!(released(&client, &plain).await, "an idle process is released");
    turn(&client, &mut events, &plain, "again").await;
    assert!(released(&client, &plain).await, "the resumed process is released again");

    let busy = start(&client, folder.path()).await;
    turn(&client, &mut events, &busy, "[claude background]").await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(runs(&client, &busy), "a process with background work stays");

    client.stop().await;
}
