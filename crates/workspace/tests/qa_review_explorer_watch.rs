//! REVIEW-PORT checks of `explorer:watch` and `explorer:unwatch` as the Tauri shell calls them (one core client for
//! every app window). The bugs are in `69bec9a41:docs/rust-migration/status/review-port.md`.
use codebot_bridge::server::{Registry, ServerConfig, serve};
use codebot_workspace::{Workspace, WorkspaceConfig, register};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

/// RP-003: Electron keeps one watch per window (`subscriber(event.sender)`, `explorer.unwatch(String(event.sender.id),
/// ...)`) and sends `explorer:changed` to the window that watches. The Rust handler keeps one subscriber for every
/// caller (`WATCH_SUBSCRIBER = "main"`), so when a chat window and the main window show the same agent's files, the
/// window that closes its panel (`unwatch`) stops the other window's watch, and the last `watch` replaces the other
/// window's expanded folders. The shell must tell the core which window calls; this test names it `subscriber` (a
/// proposal: the shell would set it from the web view label, never the page).
#[tokio::test]
async fn rp003_one_window_unwatch_keeps_the_other_windows_watch() {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    std::fs::create_dir(root.join("sub")).unwrap();
    let config = WorkspaceConfig { coalesce: Duration::from_millis(60), ..WorkspaceConfig::default() };
    let workspace = Workspace::new(config);
    let mut registry = Registry::with_builtin();
    register(&mut registry, workspace.clone());
    let (client, server_side) = tokio::io::duplex(1 << 20);
    let (sr, sw) = tokio::io::split(server_side);
    tokio::spawn(serve(BufReader::new(sr), sw, registry, ServerConfig::default(), CancellationToken::new()));
    let (cr, mut write) = tokio::io::split(client);
    let mut lines = BufReader::new(cr).lines();
    let _ready = lines.next_line().await.unwrap().unwrap();
    let folders = json!([root.to_string_lossy()]);
    let scope = json!({ "agentId": "agent-1" });
    let sub = root.join("sub").to_string_lossy().into_owned();
    let calls = [
        ("explorer:watch", "main", json!({ "scope": scope, "expanded": [sub] })),
        ("explorer:watch", "chat-agent-1", json!({ "scope": scope, "expanded": [] })),
        ("explorer:unwatch", "chat-agent-1", scope.clone()),
    ];
    for (id, (method, window, payload)) in calls.into_iter().enumerate() {
        let params = json!({ "serverId": "local", "payload": payload, "folders": folders, "subscriber": window });
        let request = json!({ "id": id + 1, "method": method, "params": params });
        write.write_all(format!("{request}\n").as_bytes()).await.unwrap();
        loop {
            let line = tokio::time::timeout(Duration::from_secs(10), lines.next_line()).await.unwrap().unwrap().unwrap();
            let message: Value = serde_json::from_str(&line).unwrap();
            if message["id"] == json!(id + 1) {
                assert!(message.get("error").is_none(), "{method}: {message}");
                break;
            }
        }
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    std::fs::write(root.join("sub").join("new.txt"), "x").unwrap();
    let changed = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let line = lines.next_line().await.unwrap().unwrap();
            let message: Value = serde_json::from_str(&line).unwrap();
            if message["event"] == "explorer:changed" {
                return message;
            }
        }
    })
    .await;
    workspace.close().await;
    assert!(changed.is_ok(), "the main window's watch stopped when the chat window closed its file panel");
}
