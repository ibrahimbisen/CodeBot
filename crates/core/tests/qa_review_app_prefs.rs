//! REVIEW-PORT checks of the app preference channels that the core answers for the Tauri shell (`app_prefs.rs`). The
//! bugs are in `69bec9a41:docs/rust-migration/status/review-port.md`.
use codebot_bridge::server::{ServerConfig, serve};
use codebot_core::{Services, ServicesConfig};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

/// RP-005: `app:set-remote-session-reuse` with `keepBetweenRuns: false` must also drop the saved remote sessions.
/// Electron: the handler runs `remoteSessionCache.setEnabled(saved.keepBetweenRuns)`; disabled, `#write` removes
/// `codebot-remote-sessions-v1.bin` (the encrypted session ids of the joined servers). The Rust handler only writes the
/// preference file, so the session file of the user's servers stays on disk after the user turned the reuse off.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rp005_turning_session_reuse_off_removes_the_saved_sessions() {
    codebot_core::channels::use_test_keys(None);
    let data = tempfile::tempdir().unwrap();
    let sessions = data.path().join("codebot-remote-sessions-v1.bin");
    std::fs::write(&sessions, "ZW5jcnlwdGVk").unwrap();
    let config = ServicesConfig::with_shared_folders(vec![]).with_user_data(data.path().to_path_buf());
    let services = Services::register_with(config);
    let background = services.background.clone();
    let (client, server_side) = tokio::io::duplex(1 << 16);
    let (sr, sw) = tokio::io::split(server_side);
    tokio::spawn(serve(BufReader::new(sr), sw, services.registry, ServerConfig::default(), CancellationToken::new()));
    let (cr, mut write) = tokio::io::split(client);
    let mut lines = BufReader::new(cr).lines();
    let request = json!({ "id": 1, "method": "app:set-remote-session-reuse", "params": { "keepBetweenRuns": false } });
    write.write_all(format!("{request}\n").as_bytes()).await.unwrap();
    let answer = loop {
        let line = tokio::time::timeout(Duration::from_secs(10), lines.next_line()).await.unwrap().unwrap().unwrap();
        let message: Value = serde_json::from_str(&line).unwrap();
        if message["id"] == 1 {
            break message;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), background.shutdown()).await.expect("the background stops");
    assert_eq!(answer["result"], json!({ "keepBetweenRuns": false }), "{answer}");
    assert!(!sessions.exists(), "the saved remote sessions stay after the reuse was turned off");
}
