//! The team WebRTC transport of the app (`src/main/team-webrtc-*.ts`), behind `CODEBOT_RUST_TEAM_WEBRTC` (off).
//! Plan and status: `69bec9a41:docs/rust-migration/status/team-rtc.md`.
pub mod bridge;
pub mod caps;
pub mod codec;
mod drops;
pub mod error;
pub mod files;
pub mod hooks;
pub mod host_gateway;
pub mod host_peer;
pub mod js;
pub mod messages;
pub mod page;
pub mod relay;
pub mod signal_socket;
pub mod texts;
pub mod web_link;
pub mod web_path;

/// `CODEBOT_RUST_TEAM_WEBRTC=1`: the Rust app uses this transport (off by default).
pub fn enabled() -> bool {
    std::env::var("CODEBOT_RUST_TEAM_WEBRTC").is_ok_and(|value| value == "1")
}

/// The bridge of the process (the Tauri shell sets it at its start, before the core opens the host; a server on this
/// computer: [`relay::install_server_bridge`]): the host's WebRTC gateway uses it. `None` in tests.
static APP_BRIDGE: std::sync::OnceLock<bridge::Bridge> = std::sync::OnceLock::new();

/// Sets the bridge of the process (once; a second call does nothing).
pub fn set_app_bridge(bridge: bridge::Bridge) {
    let _ = APP_BRIDGE.set(bridge);
}

/// The bridge of the process, if it has one.
pub fn app_bridge() -> Option<bridge::Bridge> {
    APP_BRIDGE.get().cloned()
}

/// What the app does when the host starts or stops to serve on its Signal service (the shell keeps the app out of
/// App Nap and the computer out of idle sleep while the host serves). A server on this computer tells the app.
type ServingListener = Box<dyn Fn(bool) + Send + Sync>;
static SERVING_LISTENER: std::sync::OnceLock<ServingListener> = std::sync::OnceLock::new();

/// Sets the serving listener of the app process (once; a second call does nothing).
pub fn set_serving_listener(listener: impl Fn(bool) + Send + Sync + 'static) {
    let _ = SERVING_LISTENER.set(Box::new(listener));
}

#[derive(Default)]
pub(crate) struct Serving(std::sync::atomic::AtomicBool);

static SERVING: std::sync::Mutex<usize> = std::sync::Mutex::new(0);

impl Serving {
    pub(crate) fn set(&self, on: bool) {
        let mut serving = SERVING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.0.swap(on, std::sync::atomic::Ordering::SeqCst) != on {
            *serving = if on { *serving + 1 } else { serving.saturating_sub(1) };
        }
        if let Some(listener) = SERVING_LISTENER.get() {
            listener(*serving > 0);
        }
    }
}

impl Drop for Serving {
    fn drop(&mut self) {
        self.set(false);
    }
}
