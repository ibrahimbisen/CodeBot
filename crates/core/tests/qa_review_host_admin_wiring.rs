//! REVIEW-PORT checks of the `hostAdmin` group as the core registers it (`channels/host_admin.rs`). The bugs are in
//! `69bec9a41:docs/rust-migration/status/review-port.md`.
use codebot_bridge::server::{ServerConfig, serve};
use codebot_core::{Services, ServicesConfig};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

/// RP-012: the voice model of this computer (`host-admin:get-voice-model` for the local server) must answer as the
/// voice group does. Electron: `voiceModel.snapshot()` of `HostVoiceModelService`, over the same voice service that
/// answers `voice:*`. The core registers the voice group, but it never gives `HostAdmin` its voice models
/// (`set_voice` is not called), so the default `VoiceModels` answers "not ready", and the server settings page shows
/// an error in place of the voice model.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rp012_the_local_voice_model_answers() {
    codebot_core::channels::use_test_keys(None);
    let data = tempfile::tempdir().unwrap();
    let config = ServicesConfig::with_shared_folders(vec![]).with_user_data(data.path().to_path_buf());
    let services = Services::register_with(config);
    let background = services.background.clone();
    let (client, server_side) = tokio::io::duplex(1 << 16);
    let (sr, sw) = tokio::io::split(server_side);
    tokio::spawn(serve(BufReader::new(sr), sw, services.registry, ServerConfig::default(), CancellationToken::new()));
    let (cr, mut write) = tokio::io::split(client);
    let mut lines = BufReader::new(cr).lines();
    let request = json!({ "id": 1, "method": "host-admin:get-voice-model", "params": { "serverId": "local" } });
    write.write_all(format!("{request}\n").as_bytes()).await.unwrap();
    let answer = loop {
        let line = tokio::time::timeout(Duration::from_secs(10), lines.next_line()).await.unwrap().unwrap().unwrap();
        let message: Value = serde_json::from_str(&line).unwrap();
        if message["id"] == 1 {
            break message;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), background.shutdown()).await.expect("the background stops");
    assert!(answer.get("error").is_none(), "the local voice model did not answer: {answer}");
    assert!(answer["result"].is_object(), "{answer}");
}
