//! The shell channels of WS's groups (owner WS; CORE3's answer of 2026-12-10 02:20): `hidden-reload:answer` (group
//! `hiddenReload`) and `shell:process-memory` (the `memoryMb` of the page that calls; the shim's
//! `process.getProcessMemoryInfo`). `main.rs` (CORE3) routes them with three lines: `mod ws_groups;`, before
//! `native::handles`: `if ws_groups::handles(&channel) { return ws_groups::call(&app, webview.label(), &channel,
//! &args).await; }`, and `ws_groups::start(handle)` in `start`.
//!
//! The window-free part of the hidden reload (policy, watch, answer check) is
//! `codebot_core::channels::hidden_reload::watch` (`codebot_workspace_app::hidden_reload`), with its parity tests.
mod computer_use;
mod hidden_reload;
pub(crate) mod process_memory;

use serde_json::Value;
use tauri::AppHandle;

/// The channels answered here (the coverage tool reads this list).
pub const CHANNELS: &[&str] = &[
    hidden_reload::ANSWER_CHANNEL,
    process_memory::CHANNEL,
    // `computerUse` (owner WS-B, `computer_use/`); string literals for the coverage tool.
    "computer-use:open-permission-pane",
    "computer-use:close-permission-help",
    "computer-use:get-permission-app",
    "computer-use:start-permission-app-drag",
    "computer-use:reveal-permission-app",
];

pub fn handles(channel: &str) -> bool {
    CHANNELS.contains(&channel)
}

/// Answers a channel of [`CHANNELS`] for the web view `label`.
pub async fn call(app: &AppHandle, label: &str, channel: &str, args: &[Value]) -> Result<Value, String> {
    let first = args.first().unwrap_or(&Value::Null);
    match channel {
        hidden_reload::ANSWER_CHANNEL => hidden_reload::answer(app, label, first),
        process_memory::CHANNEL => process_memory::answer(app, label).await,
        channel if channel.starts_with("computer-use:") => computer_use::call(app, label, channel, first).await,
        _ => Err(format!("{}{channel}", crate::ipc_log::NOT_IMPLEMENTED)),
    }
}

/// Starts the watch of the main window (when the policy is on) and the Computer Use highlight.
pub fn start(app: &AppHandle) {
    hidden_reload::start(app);
    computer_use::start(app);
    process_memory::track(app);
}
