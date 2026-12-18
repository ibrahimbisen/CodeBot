//! Velm inside CodeBot: this crate runs Velm's board server `velmd` as a local sidecar and serves the `velm:*`
//! methods. Off unless `CODEBOT_VELM=1`; macOS and Windows only (Linux reports "unsupported").
//!
//! How the parts fit (plan: 69bec9a41:docs/rust-migration/velm-embed-plan.md; Velm side: `docs/embed/` in the Velm repo):
//! - The app serves Velm's web bundle under its own origin (`/velm/`), in an iframe that is same-origin with the
//!   renderer. velmd is only the API, on `http://127.0.0.1:<port>`, gated by a random token.
//! - The supervisor ([`supervisor`]) starts velmd with a data folder in the app's data folder
//!   (`<app data>/velm`), reads its ready line, checks its health, restarts it with backoff when it fails, and stops
//!   it in order with the app. velmd also stops by itself when the app's end closes its stdin, or the app's process
//!   ends (`--parent-pid`).
//! - The renderer gets the port and the token from `velm:connect-info` and gives the token to the iframe by
//!   postMessage (Velm's `docs/embed/protocol.md`).
//! - The native Velm app on the same computer finds the running velmd through `<app data>/velm/runtime.json`.
//!
//! Wiring: [`rpc::register`] in the core's registry, [`host::VelmHost::shutdown`] at exit, [`host::RENDERER_METHODS`]
//! for the shell's allow-list (never [`host::MAIN_METHODS`]), [`host::VelmHost::connection`] for in-process users of
//! velmd's API (the agent tools). Before the app quits it calls `velm:stop` so the page can push its edits first.
pub mod error;
pub mod files;
pub mod host;
pub mod http;
pub mod locate;
pub mod process;
pub mod ready;
pub mod rpc;
pub mod settings;
pub mod supervisor;
pub mod token;

pub use error::{Code, Problem};
pub use host::{
    EVENT_CHANGED, EVENT_FLUSH_REQUESTED, EVENT_OPEN_REQUESTED, Flush, HostEvent, MAIN_METHODS, METHODS,
    RENDERER_METHODS, VelmHost,
};
pub use settings::{Configure, Settings, Timing};
pub use supervisor::{Connection, Snapshot, State, Supervisor, WAITING_FOR_APP};
