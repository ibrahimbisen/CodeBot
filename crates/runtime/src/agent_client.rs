//! The provider client seam of the agent runtime: a Rust mirror of `src/backend/agent-client.ts` (`AgentClient`).
//!
//! The runtime (turn lifecycle, compaction, thread lifecycle) is written against this trait only. The providers and claude
//! crates write thin adapters from their own APIs (`ClaudeSession::next_event`, `rpc::Incoming`) later; the replay tests use a
//! fake that feeds recorded event streams. Params and results are JSON values, as on the wire. Nothing here does I/O.
use serde_json::Value;

/// JSON-RPC request id (`RequestId = string | number`).
#[derive(Debug, Clone, PartialEq)]
pub enum RequestId {
    Str(String),
    Num(i64),
}

#[derive(Debug, Clone, PartialEq)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    pub data: Option<Value>,
}

/// `AppServerNotification`.
#[derive(Debug, Clone, PartialEq)]
pub struct Notification {
    pub method: String,
    pub params: Value,
}

/// `AppServerRequest`: a request the provider sends to the app (approval, user input, dynamic tool call).
#[derive(Debug, Clone, PartialEq)]
pub struct ServerRequest {
    pub method: String,
    pub id: RequestId,
    pub params: Value,
    pub detach_after_ms: Option<u64>,
    pub subagent: bool,
    pub answer_before_ms: Option<u64>,
}

/// `DiagnosticOrigin`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct DiagnosticOrigin {
    pub during_stop: bool,
    pub stderr: bool,
}

/// `ProviderClientOperationError` plus the named TS errors the runtime tells apart.
#[derive(Debug, Clone, PartialEq)]
pub enum ClientError {
    /// `RequestTimeoutError`.
    Timeout { provider: String, method: String },
    /// `ProviderStoppedError`.
    Stopped { provider: String, message: String },
    /// `ProviderTurnActiveError` / `ProviderSessionBusyError`.
    TurnActive { provider: String },
    /// Any other failure; the message is what TS would show.
    Other(String),
    /// A JSON-RPC error answer.
    Rpc(i64, String),
}

/// One item of the single ordered stream a client delivers (TS: the `notification`, `request`, `diagnostic` and `exit`
/// listeners, in the order the provider produced them).
#[derive(Debug, Clone, PartialEq)]
pub enum ClientEvent {
    Notification(Notification),
    Request(ServerRequest),
    Diagnostic { message: String, origin: Option<DiagnosticOrigin> },
    /// `exit`: delivered once; nothing follows.
    Exit { error: String },
}

/// `contextCompaction` of a client.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ContextCompaction {
    Events,
    Request,
    Native,
    Handoff,
    Unsupported,
}

/// The plain capability members of `AgentClient`. Function-valued members (per thread) are trait methods below.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Capabilities {
    pub provider: String,
    pub context_compaction: Option<ContextCompaction>,
    pub compacts_on_demand: bool,
    pub compacts_itself: bool,
    pub provisional_answers: bool,
    pub turn_context: bool,
    pub user_input_note: bool,
    pub model_address_variable: Option<String>,
    pub structured_output: bool,
}

/// The optional members of a client that callers test by presence (`typeof client.x === "function"`), where a
/// defaulted method cannot tell an absent member from its "absent" answer.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ClientMembers {
    /// `contextWindow`.
    pub context_window: bool,
    /// `wakesAfterBackgroundWork`.
    pub wakes_after_background_work: bool,
    /// `wakeAfterLostWork`.
    pub wake_after_lost_work: bool,
    /// `readHistory`.
    pub read_history: bool,
    /// `releaseThread`.
    pub release_thread: bool,
    /// `nameThread`.
    pub name_thread: bool,
    /// `holdsBackgroundWork`.
    pub holds_background_work: bool,
    /// `mcpToolsFixedAtStart`.
    pub mcp_tools_fixed_at_start: bool,
    /// `archiveThread`.
    pub archive_thread: bool,
    /// `newestTurnId`.
    pub newest_turn_id: bool,
    /// `catalogAsMcpTools`.
    pub catalog_as_mcp_tools: bool,
    /// `sessionMcpServerName`.
    pub session_mcp_server_name: bool,
}

/// `AgentClient`. All methods are blocking from the runtime's point of view; an adapter may run them on its own executor.
pub trait AgentClient {
    fn capabilities(&self) -> &Capabilities;
    /// Which optional members the client has.
    fn members(&self) -> ClientMembers {
        ClientMembers::default()
    }
    /// `running`.
    fn running(&self) -> bool;
    fn start(&mut self);
    fn stop(&mut self) -> Result<(), ClientError>;
    /// `request(method, params, decoder, timeoutMs)`: the decoder stays on the caller side.
    fn request(&mut self, method: &str, params: Value, timeout_ms: Option<u64>) -> Result<Value, ClientError>;
    fn notify(&mut self, method: &str, params: Option<Value>);
    fn respond(&mut self, id: &RequestId, result: Value);
    fn respond_error(&mut self, id: &RequestId, error: RpcError);
    /// The next event of the ordered stream, or `None` when nothing is pending right now.
    fn next_event(&mut self) -> Option<ClientEvent>;

    // Per-thread capability members (optional in TS: the default is the TS "member absent" answer).
    fn prompt_cache_ttl_ms(&self, _external_thread_id: &str) -> Option<u64> {
        None
    }
    fn context_window(&self, _external_thread_id: &str) -> Option<u64> {
        None
    }
    fn deferred_mcp_tools(&self, _external_thread_id: &str) -> bool {
        false
    }
    fn mcp_tools_fixed_at_start(&self, _external_thread_id: &str) -> bool {
        false
    }
    fn image_input(&self, _external_thread_id: &str) -> bool {
        false
    }
    fn catalog_as_mcp_tools(&self, _model: &str) -> bool {
        false
    }
    /// `sessionMcpServerName?(config, cwd)`; `None` when the client does not implement it.
    fn session_mcp_server_name(&self, _config: &Value, _workspace: Option<&str>) -> Option<String> {
        None
    }
    fn can_release_process(&self) -> bool {
        false
    }
    fn runs_background_work(&self) -> bool {
        false
    }
    /// The process ids of the provider processes that run only this thread (empty when the process is shared or
    /// unknown). The idle release looks at their process groups: programs that an agent started there end with it.
    fn thread_process_ids(&self, _external_thread_id: &str) -> Vec<u32> {
        Vec::new()
    }
    /// `runsTurn?(externalThreadId, turnId)`; `None` when the client does not implement it.
    fn runs_turn(&self, _external_thread_id: &str, _turn_id: &str) -> Option<bool> {
        None
    }
    fn release_thread(&mut self, _external_thread_id: &str, _resumes: bool) -> Result<(), ClientError> {
        Ok(())
    }
    fn archive_thread(&mut self, _external_thread_id: &str) -> Result<(), ClientError> {
        Ok(())
    }
    fn newest_turn_id(&mut self, _external_thread_id: &str) -> Result<Option<String>, ClientError> {
        Ok(None)
    }
    fn name_thread(&mut self, _external_thread_id: &str, _name: &str) -> Result<(), ClientError> {
        Ok(())
    }
    fn read_usage_text(&mut self, _model: &str, _prompt: &str) -> Result<Option<String>, ClientError> {
        Ok(None)
    }
    fn holds_background_work(&mut self, _external_thread_id: &str) -> Result<bool, ClientError> {
        Ok(false)
    }
    fn wakes_after_background_work(&mut self, _external_thread_id: &str) -> Result<bool, ClientError> {
        Ok(false)
    }
}
