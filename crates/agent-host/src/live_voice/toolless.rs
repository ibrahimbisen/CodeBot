//! Owner: VOICE-B. The tool-less Codex session helpers of `src/backend/agent/profile-generation.ts` that live voice
//! uses: `startToolless`, `stopToolless`, `toollessConfig` (the `text` mode), `makeToollessDirectory` and
//! `removeToollessDirectory`. Profile generation and the side generations (`generateTextWithoutTools`) may use them too.
use crate::providers::client::{ClientFailure, RuntimeClient};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

/// `decodeRecordResponse`: a JSON object, else `Invalid response.`.
pub fn record_response(value: Value) -> Result<Value, String> {
    if value.is_object() { Ok(value) } else { Err("Invalid response.".into()) }
}

/// `client.request(method, params, decodeRecordResponse)` with the failure as its message.
pub async fn request_record(client: &dyn RuntimeClient, method: &str, params: Value) -> Result<Value, String> {
    client.request(method, params, None).await.map_err(|failure: ClientFailure| failure.message()).and_then(record_response)
}

/// `startToolless(client)`: start, `initialize`, `initialized`.
pub async fn start_toolless(client: &dyn RuntimeClient) -> Result<(), String> {
    client.start()?;
    request_record(
        client,
        "initialize",
        json!({
            "clientInfo": { "name": "codebot-profile", "title": "CodeBot profile generation", "version": "0.1.0" },
            "capabilities": { "experimentalApi": true },
        }),
    )
    .await?;
    client.notify("initialized", None);
    Ok(())
}

/// `stopToolless(client)`.
pub async fn stop_toolless(client: &dyn RuntimeClient) {
    client.stop().await;
}

const NO_TOOL_FEATURES: [&str; 27] = [
    "shell_tool",
    "unified_exec",
    "apply_patch_freeform",
    "apps",
    "plugins",
    "hooks",
    "codex_hooks",
    "multi_agent",
    "js_repl",
    "browser_use",
    "computer_use",
    "image_generation",
    "memories",
    "memory_tool",
    "view_image",
    "code_mode",
    "code_mode_host",
    "in_app_browser",
    "in_app_local_automation",
    "remote_plugin",
    "collab",
    "multi_agent_v2",
    "goals",
    "tool_search",
    "tool_suggest",
    "search_tool",
    "sleep_tool",
];

/// `TOOLLESS_FEATURES`: every tool feature off, web search too.
fn toolless_features() -> Value {
    let mut features: Map<String, Value> = NO_TOOL_FEATURES.iter().map(|name| ((*name).to_owned(), json!(false))).collect();
    features.insert("web_search".into(), json!(false));
    features.insert("standalone_web_search".into(), json!(false));
    Value::Object(features)
}

/// `toollessConfig(client, "text")`: Codex reads its config (`config/read`) so that each configured MCP server is
/// turned off.
pub async fn toolless_config(client: &dyn RuntimeClient) -> Result<Value, String> {
    let provider_config = if client.provider() == "codex" {
        request_record(client, "config/read", json!({ "includeLayers": false })).await?
    } else {
        json!({})
    };
    let servers: Map<String, Value> = provider_config
        .get("config")
        .filter(|config| config.is_object())
        .and_then(|config| config.get("mcp_servers"))
        .and_then(Value::as_object)
        .map(|servers| servers.keys().map(|name| (name.clone(), json!({ "enabled": false }))).collect())
        .unwrap_or_default();
    Ok(json!({
        "web_search": "disabled",
        "mcp_servers": servers,
        "features": toolless_features(),
        "agents": { "enabled": false },
    }))
}

/// `makeToollessDirectory()`: `mkdtemp(join(tmpdir(), "codebot-profile-"))`.
pub fn make_toolless_directory() -> Result<PathBuf, String> {
    const LETTERS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let base = std::env::temp_dir();
    let mut last_error = String::new();
    for _ in 0..100 {
        let random = uuid::Uuid::new_v4();
        let suffix: String = random.as_bytes()[..6].iter().map(|byte| LETTERS[*byte as usize % LETTERS.len()] as char).collect();
        let path = base.join(format!("codebot-profile-{suffix}"));
        match std::fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => last_error = error.to_string(),
            Err(error) => return Err(error.to_string()),
        }
    }
    Err(last_error)
}

/// `removeToollessDirectory(cwd)`: `rm(cwd, { recursive: true, force: true })`.
fn remove(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

const REMOVE_AGAIN_AFTER_SECONDS: [u64; 5] = [1, 2, 5, 15, 60];

pub fn discard_toolless_directory(path: PathBuf) {
    let Err(error) = remove(&path) else { return };
    if !codebot_bridge::files::held_by_another_program(&error) {
        tracing::warn!(%error, "A temporary folder without tools was not removed.");
        return;
    }
    tokio::spawn(async move {
        let mut last = error;
        for seconds in REMOVE_AGAIN_AFTER_SECONDS {
            tokio::time::sleep(std::time::Duration::from_secs(seconds)).await;
            match remove(&path) {
                Ok(()) => return,
                Err(error) => last = error,
            }
        }
        tracing::warn!(error = %last, "A temporary folder without tools was not removed.");
    });
}
