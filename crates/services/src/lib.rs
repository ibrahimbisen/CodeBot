//! codebot-services: Rust port of the remaining leaf services (plan section 3, row S5; 69bec9a41:docs/rust-migration/services-plan.md).
//!
//! - `skill_state`: skill learning preference, managed skill sync and listing, local skill library revisions.
//! - `skill_install`: reading the skills lock and the installed / modified / needs-repair state.
//! - `skill_lock`: lock writes (install, uninstall, enable, disable) and the chat tag listing.
//! - `custom_agents`: custom agent input checks, command forms, the `custom-agents.json` store, save-if-unchanged rules.
//! - `bitwarden`: the `bw` CLI session (argument building, output parsing, error states) over a runner trait.
//! - `bw_cli`: running, finding and installing the `bw` CLI (`runBitwardenCli`, `findCli`, `managedBitwardenCli`).
//! - `bw_host`: the Bitwarden connector as a long-lived host for the app (`services:bw.host.*`, with status events).
//! - `model_servers`: local model server (Ollama, LM Studio, vLLM) readings, GPU status, Prometheus text, host scan targets.
//! - `model_server_http`: the HTTP reader the app measures model servers with.
//! - `connectors`: GitHub app config, the encrypted connector record stores (GitHub, 1Password, Bitwarden).
//! - `secret_cipher`: the app's secret cipher (Electron `safeStorage` and the key file, `codebot_os::safe_storage`).
//! - `dispatch`: the `services:*` request methods: scenario methods for the conformance fixtures and real-path methods
//!   for the app (served by `codebot-core` and `services-probe`).
pub mod bitwarden;
pub mod bw_cli;
pub mod bw_host;
pub mod connectors;
pub mod custom_agents;
pub mod dispatch;
pub mod fsutil;
pub mod js;
pub mod model_server_http;
pub mod model_servers;
pub mod secret_cipher;
pub mod skill_install;
pub mod skill_lock;
#[cfg(all(test, unix))]
#[path = "../../bridge/tests/support/executable.rs"]
mod test_executable;
pub mod skill_source;
pub mod skill_state;

/// An error with a stable code (JSON-RPC style) and the English text the TypeScript code shows.
#[derive(Debug, Clone, PartialEq)]
pub struct ServiceError {
    pub code: i64,
    pub message: String,
}

pub const INVALID_PARAMS: i64 = -32602;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const FAILED: i64 = -32000;
/// The call did not run and nothing changed (the Rust secret cipher has no key, for example a denied Keychain
/// prompt): the app runs its TypeScript code, as for a method that does not exist.
pub const NOT_RUN: i64 = -32010;

impl ServiceError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }
    pub fn failed(message: impl Into<String>) -> Self {
        Self::new(FAILED, message)
    }
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(INVALID_PARAMS, message)
    }
}

impl std::fmt::Display for ServiceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for ServiceError {}

impl From<std::io::Error> for ServiceError {
    fn from(error: std::io::Error) -> Self {
        Self::failed(error.to_string())
    }
}

/// JavaScript `String.length`: UTF-16 code units. The TS limits are in these units.
pub fn js_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// Encrypts and decrypts connector and agent secrets. The app passes Electron `safeStorage` (or its Rust
/// replacement); tests pass a reversible fake. Implementations must never log the plain text.
pub trait Cipher: Send {
    /// False when the OS has no secure storage (secrets cannot be saved).
    fn can_persist(&self) -> bool;
    fn encrypt(&self, plain: &str) -> Result<Vec<u8>, ServiceError>;
    fn decrypt(&self, sealed: &[u8]) -> Result<String, ServiceError>;
}

/// A reversible fake for tests: bytes are the text reversed, prefixed with `enc:`.
pub struct FakeCipher {
    pub persist: bool,
}

impl Cipher for FakeCipher {
    fn can_persist(&self) -> bool {
        self.persist
    }
    fn encrypt(&self, plain: &str) -> Result<Vec<u8>, ServiceError> {
        let mut bytes = plain.as_bytes().to_vec();
        bytes.reverse();
        let mut out = b"enc:".to_vec();
        out.extend(bytes);
        Ok(out)
    }
    fn decrypt(&self, sealed: &[u8]) -> Result<String, ServiceError> {
        let rest = sealed.strip_prefix(b"enc:").ok_or_else(|| ServiceError::failed("Cannot decrypt."))?;
        let mut bytes = rest.to_vec();
        bytes.reverse();
        String::from_utf8(bytes).map_err(|_| ServiceError::failed("Cannot decrypt."))
    }
}
