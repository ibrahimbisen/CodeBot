//! The team WebRTC transport of the app (`src/main/team-webrtc-*.ts`), behind `CODEBOT_RUST_TEAM_WEBRTC` (off).
//! Plan and status: `docs/rust-migration/status/team-rtc.md`.
pub mod bridge;
pub mod caps;
pub mod codec;
pub mod error;
pub mod files;
pub mod hooks;
pub mod host_gateway;
pub mod host_peer;
pub mod js;
pub mod messages;
pub mod page;
pub mod texts;

/// `CODEBOT_RUST_TEAM_WEBRTC=1`: the Rust app uses this transport (off by default).
pub fn enabled() -> bool {
    std::env::var("CODEBOT_RUST_TEAM_WEBRTC").is_ok_and(|value| value == "1")
}

/// The bridge of the app process (the Tauri shell sets it at its start, before the core opens the host): the host's
/// WebRTC gateway uses it. `None` in a process without the hidden page (tests, a local server child).
static APP_BRIDGE: std::sync::OnceLock<bridge::Bridge> = std::sync::OnceLock::new();

/// Sets the bridge of the app process (once; a second call does nothing).
pub fn set_app_bridge(bridge: bridge::Bridge) {
    let _ = APP_BRIDGE.set(bridge);
}

/// The bridge of the app process, if the shell set one.
pub fn app_bridge() -> Option<bridge::Bridge> {
    APP_BRIDGE.get().cloned()
}
