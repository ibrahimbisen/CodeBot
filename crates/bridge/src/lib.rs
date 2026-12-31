//! codebot-bridge: the stdio JSON-RPC server behind the `codebot-core` sidecar.
//!
//! Modules:
//! - `protocol`: message types and error codes.
//! - `framing`: newline-delimited frames with a size limit.
//! - `line_json`: lenient reading of lines that JavaScript wrote (lone UTF-16 surrogates, the request id of a bad line).
//! - `runtime`: the tokio runtime pattern (see `69bec9a41:docs/rust-migration/runtime-pattern.md`).
//! - `server`: request routing, cancellation, backpressure, shutdown.
//! - `sidecar`: the process main loop shared by the `codebot-core` binary (crate `codebot-core`).
//! - `handlers`: built-in `ping`, `echo` and debug endpoints.
//! - `process`: child programs without a console window on Windows (Node's `windowsHide`).
//! - `stub` and `conformance`: fixture replay (see `tests/conformance`).
pub mod app_image;
pub mod conformance;
pub mod files;
pub mod framing;
pub mod handlers;
/// Lenient reading of lines that JavaScript wrote (crate `codebot-line-json`).
pub use codebot_line_json as line_json;
pub mod node_path;
pub mod paths;
pub mod process;
pub mod process_tree;
pub mod protocol;
pub mod runtime;
pub mod server;
pub mod sidecar;
pub mod stub;
