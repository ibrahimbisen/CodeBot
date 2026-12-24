//! The MCP servers of the agents for the app without a TypeScript main process. Ports of `src/backend/mcp-*.ts` and
//! `src/backend/local-mcp-bridge.ts`: the server shapes that the providers get (`mcp-provider-shapes.ts`), the MCP
//! client over stdio and HTTP with the probe and tool calls (`mcp-probe.ts`), OAuth sign-ins (`mcp-oauth-provider.ts`),
//! the sign-in proxy (`mcp-oauth-proxy.ts`), the stdio relay (`mcp-stdio-relay.ts`) and the redaction
//! (`mcp-redaction.ts`). Owner: AGENT-ATTN.
//!
//! The agent host (`codebot-agent-host`, module `mcp`) holds the gateway (`agent/mcp-gateway.ts`), the server store and
//! the AgentService methods on top of this crate.
//!
//! The MCP client is a port of the parts of `@modelcontextprotocol/sdk` 1.32.1 that the app uses (the protocol, the
//! stdio and streamable HTTP transports, OAuth `auth()`), with the SDK's error texts.
use std::future::Future;
use std::pin::Pin;

pub mod client;
pub mod fetch;
pub mod gateway;
pub mod http;
pub mod js;
pub mod media;
pub mod modern;
pub mod net;
pub mod oauth;
pub mod oauth_discovery;
pub mod oauth_proxy;
pub mod probe;
pub mod redaction;
pub mod schema;
pub mod shapes;
pub mod sse;
pub mod stdio;
#[cfg(feature = "stdio-relay")]
pub mod stdio_relay;
pub mod store;
pub mod texts;

/// A boxed future that can move between threads.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// `error.code`: a number (`McpError`, `StreamableHTTPError`) or a text (`ECONNREFUSED`).
#[derive(Debug, Clone, PartialEq)]
pub enum Code {
    Number(f64),
    Text(String),
}

/// What a failure carries besides its text.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum Detail {
    #[default]
    None,
    /// `McpTimeout.timeoutMs`.
    Timeout(u64),
    /// `McpServerExit`: the server's error output (kept tail) and whether it was cut.
    Exit { output: String, cut: bool },
    /// `McpError.data`, or the body of an OAuth error answer.
    Data(serde_json::Value),
}

/// A thrown JavaScript error as the TypeScript code reads it: its class (for `instanceof`), `name`, `message`, `code`
/// and `cause`.
#[derive(Debug, Clone, PartialEq)]
pub struct Failure {
    /// The TypeScript class: `Error`, `TypeError`, `McpError`, `StreamableHTTPError`, `UnauthorizedError`,
    /// `McpTimeout`, `McpServerExit`, `ZodError`, `AbortError`, the OAuth error classes, ...
    pub class: &'static str,
    pub name: String,
    pub message: String,
    pub code: Option<Code>,
    pub cause: Option<Box<Failure>>,
    /// Boxed: a `Failure` stays small (`clippy::result_large_err`).
    pub detail: Box<Detail>,
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Failure {}

impl Failure {
    /// `new Error(message)`.
    pub fn error(message: impl Into<String>) -> Self {
        Self::of("Error", "Error", message)
    }

    /// An error of a class with its own name.
    pub fn of(class: &'static str, name: &str, message: impl Into<String>) -> Self {
        Self { class, name: name.to_owned(), message: message.into(), code: None, cause: None, detail: Box::default() }
    }

    /// `new TypeError(message)`.
    pub fn type_error(message: impl Into<String>) -> Self {
        Self::of("TypeError", "TypeError", message)
    }

    /// `new McpError(code, message, data)`: the text is `MCP error <code>: <message>`.
    pub fn mcp(code: i64, message: &str, data: Option<serde_json::Value>) -> Self {
        Self {
            code: Some(Code::Number(code as f64)),
            detail: Box::new(data.map_or(Detail::None, Detail::Data)),
            ..Self::of("McpError", "McpError", format!("MCP error {code}: {message}"))
        }
    }

    /// `new StreamableHTTPError(code, message)`: the text is `Streamable HTTP error: <message>`.
    pub fn streamable_http(code: i64, message: &str) -> Self {
        Self {
            code: Some(Code::Number(code as f64)),
            ..Self::of("StreamableHTTPError", "Error", format!("Streamable HTTP error: {message}"))
        }
    }

    /// `new UnauthorizedError(message)` (`message ?? "Unauthorized"`).
    pub fn unauthorized(message: Option<&str>) -> Self {
        Self::of("UnauthorizedError", "UnauthorizedError", message.unwrap_or("Unauthorized"))
    }

    /// An error with a system code (`error.code`), as Node's network errors.
    pub fn system(code: &str, message: impl Into<String>) -> Self {
        Self { code: Some(Code::Text(code.to_owned())), ..Self::error(message) }
    }

    /// The `AbortError` (`DOMException`) of an aborted fetch or signal.
    pub fn aborted() -> Self {
        Self::of("AbortError", "AbortError", "This operation was aborted")
    }

    pub fn with_cause(mut self, cause: Failure) -> Self {
        self.cause = Some(Box::new(cause));
        self
    }

    pub fn with_detail(mut self, detail: Detail) -> Self {
        self.detail = Box::new(detail);
        self
    }

    pub fn is(&self, class: &str) -> bool {
        self.class == class
    }

    /// `error.code` as a number.
    pub fn number_code(&self) -> Option<f64> {
        match &self.code {
            Some(Code::Number(number)) => Some(*number),
            _ => None,
        }
    }

    /// `error.code` as a text.
    pub fn text_code(&self) -> Option<&str> {
        match &self.code {
            Some(Code::Text(text)) => Some(text),
            _ => None,
        }
    }

    /// The error and its causes, at most 4 (`causeChain` of the probe).
    pub fn chain(&self) -> Vec<&Failure> {
        let mut chain = Vec::new();
        let mut current = Some(self);
        while let Some(failure) = current {
            if chain.len() == 4 {
                break;
            }
            chain.push(failure);
            current = failure.cause.as_deref();
        }
        chain
    }

    /// `String(error)`: `<name>: <message>` (only the name when the text is empty).
    pub fn to_js_string(&self) -> String {
        if self.message.is_empty() { self.name.clone() } else { format!("{}: {}", self.name, self.message) }
    }
}
