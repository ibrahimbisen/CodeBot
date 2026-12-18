//! The Pi client family in Rust (`src/backend/pi-client.ts` and the files it uses): one `pi --mode rpc` process per
//! thread, as the Codex-shaped client the agent host expects, for the agents pi, inception, deepseek and openrouter.
//!
//! Off by default: the host uses it only with `CODEBOT_RUST_PI=1` ([`enabled`]). The parts of the TS host that are not
//! in Rust yet (the local MCP bridge, the stdio MCP relay, the history store, the MCP server list) come in as ports
//! ([`PiBridge`], [`PiStdioRelay`], [`PiHistory`], [`PiMcpServers`]); without a port the client works without that
//! part. Owner: PI-CLIENT (`69bec9a41:docs/rust-migration/status/pi-client.md`).

pub mod client;
pub mod diagnostics;
pub mod extensions;
pub mod failure;
pub mod messages;
pub mod redaction;
pub mod rpc;
pub mod texts;
pub mod windows_shell;

pub use client::{PiClient, PiEvent, PiKeyProvider, PiOptions, PiTimers};

use serde_json::Value;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio_util::sync::CancellationToken;

/// The Rust Pi client is on (`CODEBOT_RUST_PI=1`).
pub fn enabled() -> bool {
    std::env::var("CODEBOT_RUST_PI").is_ok_and(|value| value == "1")
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A failed Pi call, with what the TS error classes tell apart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PiFailure {
    /// `RequestTimeoutError(providerName, method)`.
    Timeout { provider_name: String, method: String },
    /// `ProviderTurnActiveError`: the thread is in a turn that Pi started itself.
    TurnActive(String),
    /// `MissingPiSessionError`.
    MissingSession(String),
    /// `PiProcessClosedError`: the process ended.
    Closed(String),
    /// Any other `Error`.
    Other(String),
}

impl PiFailure {
    pub fn message(&self) -> String {
        match self {
            PiFailure::Timeout { provider_name, method } => format!("{provider_name} request timed out: {method}"),
            PiFailure::TurnActive(text)
            | PiFailure::MissingSession(text)
            | PiFailure::Closed(text)
            | PiFailure::Other(text) => text.clone(),
        }
    }

    /// `String(error)`: the class name (`Error`, or the name the class sets) and the message.
    pub fn js_string(&self) -> String {
        match self {
            PiFailure::MissingSession(text) => format!("MissingPiSessionError: {text}"),
            _ => format!("Error: {}", self.message()),
        }
    }
}

impl std::fmt::Display for PiFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for PiFailure {}

/// The `AbortSignal` of a bridge tool call: `abandon()` (the bridge closed the call) or `stop_waiting()` (the agent
/// stopped waiting: the reason is `PROVIDER_STOPPED_WAITING`).
#[derive(Clone, Default)]
pub struct PiSignal {
    token: CancellationToken,
    stopped_waiting: Arc<AtomicBool>,
}

impl PiSignal {
    pub fn abandon(&self) {
        self.token.cancel();
    }

    pub fn stop_waiting(&self) {
        if !self.token.is_cancelled() {
            self.stopped_waiting.store(true, Ordering::SeqCst);
        }
        self.token.cancel();
    }

    pub fn is_aborted(&self) -> bool {
        self.token.is_cancelled()
    }

    pub fn provider_stopped_waiting(&self) -> bool {
        self.stopped_waiting.load(Ordering::SeqCst)
    }

    pub async fn aborted(&self) {
        self.token.cancelled().await;
    }
}

/// The tool caller a bridge session uses (`(call, signal, detachAfterMs) => client.#callTool(...)`): the call is
/// `{ threadId, turnId, callId, namespace, tool, arguments }`, the answer a `DynamicToolResult` or the failure text.
pub type PiToolCaller = Arc<dyn Fn(Value, PiSignal, Option<u64>) -> BoxFuture<'static, Result<Value, String>> + Send + Sync>;

/// `() => thread?.turn?.id ?? null`.
pub type PiActiveTurn = Arc<dyn Fn() -> Option<String> + Send + Sync>;

/// The local MCP bridge (`LocalMcpBridge`): it serves the app's dynamic tools to Pi as MCP servers.
pub trait PiBridge: Send + Sync {
    /// `createSession(threadId, namespaces, activeTurnId, call)`.
    fn create_session(
        &self,
        thread_id: String,
        namespaces: Vec<Value>,
        active_turn: PiActiveTurn,
        call: PiToolCaller,
    ) -> BoxFuture<'static, Result<Arc<dyn PiMcpSession>, String>>;
    /// `close()`.
    fn close(&self) -> BoxFuture<'static, ()>;
}

/// One bridge session (`LocalMcpSession`).
pub trait PiMcpSession: Send + Sync {
    /// `servers`: `[{ type: "http", name, url, headers: [{ name, value }] }]`.
    fn servers(&self) -> Vec<Value>;
    fn set_thread_id(&self, thread_id: &str);
    fn close(&self);
}

/// A started stdio MCP relay (`StdioMcpRelay`).
pub struct PiRelay {
    pub url: String,
    pub token: String,
    pub close: Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>,
}

/// `startStdioMcpRelay({ command, args, env, cwd })`.
pub trait PiStdioRelay: Send + Sync {
    fn start(
        &self,
        command: String,
        args: Vec<String>,
        env: Vec<(String, String)>,
        cwd: String,
    ) -> BoxFuture<'static, Result<PiRelay, String>>;
}

/// The history store of the provider (`options.history`).
pub trait PiHistory: Send + Sync {
    /// `history.read && history.complete ? complete(request) : none`.
    fn complete(&self, _request: Value) -> Option<BoxFuture<'static, Result<bool, String>>> {
        None
    }
    /// `history.read(request, consume)`: every fragment, newest turn first.
    fn read(&self, _request: Value) -> BoxFuture<'static, Result<Vec<Value>, String>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    /// `history.append?.(threadId, fragment)`: `None` when the store does not append.
    fn append(&self, _thread_id: String, _fragment: Value) -> Option<BoxFuture<'static, Result<(), String>>> {
        None
    }
}

/// What `claudeMcpServers(usableMcpServers(...))` gives for a thread: the servers by name (`ClaudeMcpServer`, in
/// order) and the dropped ones.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PiMcpHandoff {
    pub servers: Vec<(String, Value)>,
    pub dropped: Value,
}

/// The MCP servers of a thread, from its `thread/start` params (`options.mcpServers` with the shape helpers).
pub type PiMcpServers = Arc<dyn Fn(Value) -> BoxFuture<'static, Result<PiMcpHandoff, String>> + Send + Sync>;
