#![cfg(target_os = "macos")]
use codebot_voice::host::HostKind;
use codebot_voice::hostproc::{HostClient, HostCommand};
use serde_json::Map;
use std::path::PathBuf;
use std::time::Duration;

#[tokio::test]
async fn the_voice_program_starts_without_the_cache_for_large_memory_blocks() {
    let script = r#"read -r question && printf '{"id":1,"text":"%s"}\n' "$MallocLargeCache" && read -r end"#;
    let command = HostCommand { program: PathBuf::from("/bin/sh"), arguments: vec!["-c".into(), script.into()] };
    let host = HostClient::new(HostKind::Transcription, command);
    let answer = host.ask(Map::new(), None, Duration::from_secs(10)).await.unwrap();
    assert_eq!(answer["text"], "0");
    host.shutdown();
}
