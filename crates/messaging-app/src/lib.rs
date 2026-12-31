//! Messaging for the app without a TypeScript main process (the Tauri shell): the TypeScript `MessagingService`
//! (src/backend/messaging/messaging-service.ts) and the `messaging` channels of src/main/ipc/messaging-handlers.ts, over
//! the Rust service loop, direct mode and relay of `codebot-messaging` and the WhatsApp connector of
//! `codebot-whatsapp`.
mod agent_removal;
mod app;
mod bindings;
pub mod connect;
pub mod credentials;
mod direct;
pub mod error;
mod flows;
pub mod github;
pub mod grant;
mod inputs;
mod ipc;
#[cfg(test)]
mod ipc_tests;
mod orchestrator;
mod ports;
pub mod queue_key;
mod relay;
mod remote;
#[cfg(test)]
mod start_tests;
mod telegram;
pub mod texts;
mod whatsapp;

use codebot_bridge::server::Registry;
use std::sync::Arc;

pub use app::{LOOP_STATUS_FILE, MessagingApp, MessagingAppConfig, SERVICE_STATUS_FILE};
pub use bindings::{Bindings, HOST_CREDENTIAL_UNAVAILABLE};
pub use flows::ConnectPage;
pub use ipc::{COMPLETE_INSTALL, FOR_ANOTHER_COMPUTER};

/// `TEARDOWN_ORDER.messaging` of src/main/application-services.ts.
pub const TEARDOWN_ORDER: f64 = 85.0;
/// `TEARDOWN_ORDER.signalIngress`: the relay socket closes after the connections.
pub const RELAY_TEARDOWN_ORDER: f64 = 86.0;

/// The renderer channels of the group (the 65 of `IPC_ENDPOINTS.messaging`), in the order of this crate's files.
pub fn renderer_methods() -> Vec<&'static str> {
    ipc::METHODS.iter().chain(whatsapp::METHODS).copied().collect()
}

/// The scoped channels that route another server themselves (`GROUP.remote` of the core).
pub fn remote_methods() -> Vec<&'static str> {
    ipc::REMOTE.iter().copied().chain(whatsapp::METHODS.iter().copied().filter(|name| name.starts_with("messaging:host-"))).collect()
}

/// Registers every channel of the group and the main-only methods ([`COMPLETE_INSTALL`], [`FOR_ANOTHER_COMPUTER`]).
pub fn register(registry: &mut Registry, app: &Arc<MessagingApp>) {
    ipc::register(registry, app);
    whatsapp::register(registry, app);
}
