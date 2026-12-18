//! REVIEW-PORT checks of the secrets that the app catalog keeps. The bugs are in
//! `69bec9a41:docs/rust-migration/status/review-port.md`.
#![cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;

use codebot_app_catalog::custom_agents::{self, CustomAgents, CustomAgentsOptions, check, command};
use codebot_app_services::AppServices;
use codebot_services::FakeCipher;
use serde_json::json;

/// RP-017 (CATALOG): Electron's `CustomAgentStore` gives every saved environment value of a custom agent to the log
/// and transcript redaction (`registerSecretValues` in `save`, `registerSecretValue` when it reads the values, and for
/// every value of the file at load: src/main/custom-agent-store.ts:163, :189, :266, :278). The Rust store never does,
/// so an agent token in a custom agent's environment stays readable in the diagnostic log and in browser text, which
/// the Tauri shell redacts with the same registry (`features/logs.rs`, `browser.rs`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rp017_custom_agent_environment_values_are_redacted() {
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().canonicalize().unwrap();
    let program = folder.join("agent-ok");
    std::fs::write(&program, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let search = vec![folder.display().to_string()];
    let agents = CustomAgents::new(CustomAgentsOptions {
        path: folder.join("custom-agents.json"),
        cipher: Box::new(FakeCipher { persist: true }),
        services: AppServices::not_ready(),
        resolve: Arc::new(move |name| command::resolve_agent_command_in(name, Some(&search)).ok().flatten()),
        launch_path: Arc::new(|| None),
        check_timeout: check::CHECK_TIMEOUT,
    });
    let token = "qa-review-agent-token-5Rt8Wq";
    let payload = json!({
        "id": "my-agent",
        "name": "My Agent",
        "command": program.display().to_string(),
        "args": ["--acp"],
        "env": [{ "name": "AGENT_TOKEN", "value": token }],
        "usagePrompt": null,
    });
    let saved = custom_agents::call(&agents, "custom-agents:save", json!({ "serverId": "local", "payload": payload })).await;
    assert!(saved.is_ok(), "the save failed: {:?}", saved.err().map(|error| error.message));
    let shown = codebot_runtime::redaction::redact_text(&format!("the agent printed {token}"));
    assert!(!shown.contains(token), "the custom agent's environment value is not redacted: {shown}");
}
