//! What the tool router reaches outside itself: the members of `CodeBotToolRouterOptions` and
//! `CodeBotToolRouterHooks` (`src/backend/agent/codebot-tool-router.ts`), one method for each call the TypeScript makes,
//! with its TypeScript name. Values are the JSON of the TypeScript objects (`AgentSummary`, `ConversationSnapshot`,
//! `DeliveryContext`, ...), keys in the TypeScript order.
//!
//! Each method has a default that fails as a not-ready app ([`gap`]): a part of the app that the Rust host does not
//! have yet. The host's environment ([`super::host_env::HostEnv`]) overrides what it has; the parity tests use a fake
//! that answers every method from the recorded state and logs each side effect.
//!
//! Errors: `Err` is what the TypeScript throws or fails with (the router words it for a correctable tool, else it
//! escapes as a JSON-RPC error).
use super::client::{LocalFuture, ToolClient};
use super::request::ToolRequest;
use codebot_app_services::host::SharedChat;
use codebot_runtime::tool_catalog::Gate;
use codebot_runtime::tools::ToolError;
use codebot_runtime::tools::net::browser::router::BrowserPrimer;
use codebot_runtime::tools::net::{ApprovalOptions, Decision, NetOutcome};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

pub type Res<T> = Result<T, ToolError>;
pub type Fut<'a, T> = LocalFuture<'a, Res<T>>;

/// The text of a part that the app does not have yet: the answer of a not-ready app (`error.app.notReady`). The part
/// is logged once per call, so the gap can be found.
pub fn not_ready(part: &str) -> ToolError {
    tracing::warn!(part, "A tool reached a part of the agent service that the Rust host does not have yet.");
    ToolError::Failed(crate::texts::text("error.app.notReady"))
}

/// The default of a method whose part the host does not have.
pub fn gap<T>(part: &str) -> Res<T> {
    Err(not_ready(part))
}

/// A boxed ready future.
pub fn ready<'a, T: 'a>(value: Res<T>) -> Fut<'a, T> {
    Box::pin(std::future::ready(value))
}

/// The answer of `awaitPhoneFeedbackApproval`: the decision and the phone facts of an accepted phone report.
#[derive(Debug, Clone, PartialEq)]
pub struct PhoneAnswer {
    pub decision: Decision,
    pub phone: Option<Value>,
}

/// The services of the router. Every method has the default of a not-ready part.
#[allow(unused_variables)]
pub trait ToolEnv {
    // ------------------------------------------------------------------ the app
    /// `Date.now()`.
    fn now_ms(&self) -> f64;
    /// `randomUUID()`.
    fn random_uuid(&self) -> String;
    /// The advanced-feature switches (`toolHiddenByAdvancedFeature`, the tool catalog).
    fn gate(&self) -> Gate;
    fn gate_for(&self, _agent_id: &str) -> Gate {
        self.gate()
    }
    /// `browserAllowed()`.
    fn browser_allowed(&self) -> bool {
        false
    }
    /// `hooks.emitError(code, error, agentId)`, with the text of the error (`String(error)` reaches the event).
    fn emit_error(&self, code: &str, error: &ToolError, agent_id: Option<&str>);
    /// `logger.warn(message, fields)`.
    fn log_warn(&self, message: &str, fields: Value) {
        tracing::warn!(%fields, "{message}");
    }
    /// `redactText(text)` of the logging package.
    fn redact_text(&self, text: &str) -> String;
    /// `hooks.redactMcp(text)`.
    fn redact_mcp(&self, text: &str) -> String;
    /// `hooks.redactMcpForAgent(text)`.
    fn redact_mcp_for_agent(&self, text: &str) -> Res<String> {
        gap("hooks.redactMcpForAgent")
    }
    /// `registerSecretValue(value)`.
    fn register_secret_value(&self, value: &str) {}

    fn member_tool_check(&self, agent_id: &str, params: &Value) -> Res<Value> {
        Ok(params.clone())
    }
    /// The files that an agent sends to another chat, as the app may open them.
    fn sent_files<'a>(&'a self, agent_id: &'a str, paths: Vec<String>) -> Fut<'a, Vec<String>> {
        Box::pin(async move { Ok(paths) })
    }

    // ------------------------------------------------------------------ conversation (`ConversationRuntime`)
    fn agent_for_thread(&self, thread_id: &str) -> Res<Option<String>> {
        gap("conversation.agentForThread")
    }
    fn public_thread_id(&self, agent_id: &str, thread_id: &str) -> Res<String> {
        gap("conversation.publicThreadId")
    }
    /// `historyScope(threadId, client)`: `(agentId, threadId)` when the client is the open client of the thread.
    fn history_scope(&self, thread_id: &str, client: &dyn ToolClient) -> Res<Option<(String, String)>> {
        gap("conversation.historyScope")
    }
    fn is_execution_thread(&self, thread_id: &str) -> Res<bool> {
        gap("conversation.isExecutionThread")
    }
    fn is_task_thread(&self, thread_id: &str) -> Res<bool> {
        gap("conversation.isTaskThread")
    }
    fn ensure_snapshot(&self, agent_id: &str, thread_id: &str) -> Res<Value> {
        gap("conversation.ensureSnapshot")
    }
    fn set_snapshot(&self, agent_id: &str, snapshot: &Value) -> Res<()> {
        gap("conversation.setSnapshot")
    }
    fn publish_conversation(&self, snapshot: &Value) -> Res<()> {
        gap("conversation.publishConversation")
    }
    fn emit_conversation(&self, snapshot: &Value) -> Res<()> {
        gap("conversation.emitConversation")
    }
    fn require_known_agent(&self, agent_id: &str) -> Res<Value> {
        gap("conversation.requireKnownAgent")
    }
    fn working_snapshot(&self, agent_id: &str) -> Res<Option<Value>> {
        gap("conversation.workingSnapshot")
    }
    fn working_channel_snapshots(&self, agent_id: &str) -> Res<Vec<Value>> {
        gap("conversation.workingChannelSnapshots")
    }
    fn snapshot_with_turn(&self, agent_id: &str, turn_id: &str) -> Res<Option<Value>> {
        gap("conversation.snapshotWithTurn")
    }
    fn snapshot(&self, agent_id: &str) -> Res<Option<Value>> {
        gap("conversation.snapshot")
    }
    /// `codexSubagentParent(childThreadId)`: `{ agentId, threadId, turnId }`.
    fn codex_subagent_parent(&self, child_thread_id: &str) -> Res<Option<Value>> {
        Ok(None)
    }

    // ------------------------------------------------------------------ the history tools (`HistoryTools`)
    /// `historyCursorThread(cursor)`.
    fn history_cursor_thread(&self, cursor: Option<&Value>) -> Res<Option<String>> {
        gap("history.historyCursorThread")
    }
    /// `history.threads(agentId, threadId, args)`. `readable` (a thread id) keeps only the chats that the audience of
    /// the turn may read; the chat of the call itself is always kept. The answer ends with the left-out line when a chat
    /// was dropped.
    fn history_threads<'a>(
        &'a self,
        agent_id: &'a str,
        thread_id: &'a str,
        args: &'a Value,
        readable: Option<&'a dyn Fn(&str) -> bool>,
    ) -> Fut<'a, Value> {
        ready(gap("history.threads"))
    }
    /// `history.searchAll(agentId, threadId, args)`; `readable` as for [`ToolEnv::history_threads`].
    fn history_search_all<'a>(
        &'a self,
        agent_id: &'a str,
        thread_id: &'a str,
        args: &'a Value,
        readable: Option<&'a dyn Fn(&str) -> bool>,
    ) -> Fut<'a, Value> {
        ready(gap("history.searchAll"))
    }
    /// `history.call(agentId, threadId, tool, args)`.
    fn history_call<'a>(&'a self, agent_id: &'a str, thread_id: &'a str, tool: &'a str, args: &'a Value) -> Fut<'a, Value> {
        ready(gap("history.call"))
    }

    // ------------------------------------------------------------------ the tool families
    /// `#searchSignIns(agentId, params)`: the sign-in hints of the MCP servers that a `tool_search` names.
    fn search_sign_ins<'a>(&'a self, agent_id: &'a str, params: &'a Value) -> Fut<'a, Vec<Value>> {
        ready(gap("mcpServers.searchSignIns"))
    }
    /// `#userMcpTool(client, request, params)`.
    fn user_mcp_tool<'a>(&'a self, client: &'a dyn ToolClient, request: &'a ToolRequest, params: &'a Value) -> Fut<'a, Option<Value>> {
        ready(gap("mcpServers.userMcpTool"))
    }
    /// `rustTools?.owns(tool)`: the Rust tools engine answers the tool.
    fn rust_tool_owns<'a>(&'a self, tool: &'a str) -> Fut<'a, bool> {
        ready(Ok(false))
    }
    /// `rustTools.call(params, signal)`.
    fn rust_tool_call<'a>(&'a self, params: &'a Value, signal: &'a CancellationToken) -> Fut<'a, super::engine::RustOutcome> {
        ready(gap("rustTools.call"))
    }
    /// The `codebot_browser` namespace (`BrowserRouter::call`); `primer` is the router's browser primer.
    fn browser_call<'a>(&'a self, client: &'a dyn ToolClient, request: &'a ToolRequest, primer: &'a BrowserPrimer) -> Fut<'a, NetOutcome> {
        ready(gap("browser"))
    }
    /// `#screenCaptureTool(client, request, params)`.
    fn screen_capture_tool<'a>(&'a self, client: &'a dyn ToolClient, request: &'a ToolRequest, params: &'a Value) -> Fut<'a, Value> {
        ready(gap("screenCapture"))
    }
    /// `#apiKeyTool(client, request, params)`.
    fn api_key_tool<'a>(&'a self, client: &'a dyn ToolClient, request: &'a ToolRequest, params: &'a Value) -> Fut<'a, Option<Value>> {
        ready(gap("apiKeys"))
    }
    /// `#mcpServerTool(client, request, params)`.
    fn mcp_server_tool<'a>(&'a self, client: &'a dyn ToolClient, request: &'a ToolRequest, params: &'a Value) -> Fut<'a, Value> {
        ready(gap("mcpServers.tool"))
    }
    /// The steps of `#handleCodeBotTool` that are not ported to the Rust router yet.
    fn codebot_tool<'a>(
        &'a self,
        client: &'a dyn ToolClient,
        request: &'a ToolRequest,
        params: &'a Value,
        sender: &'a str,
    ) -> Fut<'a, Value> {
        ready(gap("codebotTool"))
    }

    // ------------------------------------------------------------------ the agent store
    /// `store.list()`.
    fn store_list(&self) -> Res<Vec<Value>> {
        gap("store.list")
    }
    fn agent_working_folder(&self, agent_id: &str) -> Res<Option<String>> {
        let _ = agent_id;
        Ok(None)
    }
    /// `store.agentDefaults()`.
    fn agent_defaults(&self) -> Res<Value> {
        gap("store.agentDefaults")
    }
    /// `store.database.persistConversationChanges(input)`: the new revision.
    fn persist_conversation_changes(&self, input: &Value) -> Res<Value> {
        gap("store.database.persistConversationChanges")
    }
    /// `store.updateAgent(input)`.
    fn store_update_agent<'a>(&'a self, input: &'a Value) -> Fut<'a, Value> {
        ready(gap("store.updateAgent"))
    }

    // ------------------------------------------------------------------ the mailbox
    /// `mailbox.findDeliveriesByTurn(agentId, turnId)`: the `DeliveryContext`s (`{ delivery, channelId? }`).
    fn find_deliveries_by_turn(&self, agent_id: &str, turn_id: &str) -> Res<Vec<Value>> {
        gap("mailbox.findDeliveriesByTurn")
    }
    fn origin_deliveries(&self, agent_id: &str, turn_id: &str) -> Res<Vec<Value>> {
        self.find_deliveries_by_turn(agent_id, turn_id)
    }
    fn asking_deliveries(&self, agent_id: &str, turn_id: &str) -> Res<Vec<Value>> {
        self.origin_deliveries(agent_id, turn_id)
    }
    fn sender_member(&self, message_id: &str) -> Res<Option<Value>> {
        gap("mailbox.senderMember")
    }
    fn requester_ids(&self, message_id: &str) -> Res<Vec<String>> {
        gap("mailbox.requesterIds")
    }
    fn open_teammate_request_ids(&self, agent_id: &str, turn_id: &str) -> Res<Vec<String>> {
        gap("mailbox.openTeammateRequestIds")
    }
    fn turn_serves_external_chat(&self, agent_id: &str, turn_id: &str) -> Res<bool> {
        gap("mailbox.turnServesExternalChat")
    }
    fn answers_messaging_request(&self, agent_id: &str, turn_id: &str) -> Res<bool> {
        gap("mailbox.answersMessagingRequest")
    }
    /// `mailbox.resolveAttachment(id)` then the file's text (the history tools' `pageText`).
    fn attachment_text<'a>(&'a self, attachment_id: &'a str) -> Fut<'a, Option<String>> {
        ready(gap("mailbox.resolveAttachment"))
    }
    fn unresolved_deliveries(&self) -> Res<Vec<Value>> {
        gap("mailbox.unresolvedDeliveries")
    }
    fn list_queue(&self, agent_id: &str) -> Res<Value> {
        gap("mailbox.listQueue")
    }
    fn list_stored_files(&self) -> Res<Vec<Value>> {
        gap("mailbox.listStoredFiles")
    }
    fn set_reaction<'a>(&'a self, agent_id: &'a str, delivery_id: &'a str, actor: &'a Value, emoji: &'a str) -> Fut<'a, ()> {
        ready(gap("mailbox.setReaction"))
    }
    fn messaging_origin(&self, delivery_id: &str) -> Res<Option<Value>> {
        gap("mailbox.messagingOrigin")
    }
    fn task_id_for_delivery(&self, delivery_id: &str) -> Res<Option<String>> {
        gap("mailbox.taskIdForDelivery")
    }
    fn reply_reference_message_id(&self, reference: &str) -> Res<Option<String>> {
        gap("mailbox.replyReferenceMessageId")
    }
    fn expects_reply(&self, message_id: &str) -> Res<bool> {
        gap("mailbox.expectsReply")
    }
    fn side_thread_waits_for(&self, agent_id: &str, message_id: &str) -> Res<bool> {
        gap("mailbox.sideThreadWaitsFor")
    }
    fn answer_task_id(&self, agent_id: &str, request_id: &str, recipients: &[String]) -> Res<Option<String>> {
        gap("mailbox.answerTaskId")
    }
    fn answer_return(&self, answered: &[String], recipients: &[String]) -> Res<Option<Value>> {
        gap("mailbox.answerReturn")
    }
    fn peer_directory<'a>(&'a self) -> Fut<'a, Vec<Value>> {
        ready(Ok(Vec::new()))
    }
    fn peer_recipients<'a>(&'a self, addresses: &'a [String]) -> Fut<'a, Vec<Value>> {
        ready(gap("peers.recipients"))
    }
    fn peer_sent_count(&self, sender: &str) -> Res<usize> {
        Ok(0)
    }
    /// `mailbox.enqueue(input)`: the `QueuedMessageReceipt`.
    fn enqueue<'a>(&'a self, input: &'a Value) -> Fut<'a, Value> {
        ready(gap("mailbox.enqueue"))
    }
    /// `mailbox.stageGeneratedBytes(file)`: the staged `StoredAttachment`.
    fn stage_generated_bytes<'a>(&'a self, file: &'a Value, bytes: &'a [u8]) -> Fut<'a, Value> {
        ready(gap("mailbox.stageGeneratedBytes"))
    }
    fn attachment_path(&self, attachment_id: &str) -> Res<String> {
        gap("mailbox.attachmentPath")
    }
    /// `mailbox.persistGeneratedAttachmentsWithConversation(snapshot, eventType, detail, ids)`: `{ revision }`.
    fn persist_generated_attachments_with_conversation(
        &self,
        snapshot: &Value,
        event_type: &str,
        detail: &Value,
        attachment_ids: &[String],
    ) -> Res<Value> {
        gap("mailbox.persistGeneratedAttachmentsWithConversation")
    }
    fn discard_staged_generated_attachments<'a>(&'a self, attachment_ids: &'a [String]) -> Fut<'a, ()> {
        ready(gap("mailbox.discardStagedGeneratedAttachments"))
    }
    /// `mailboxSync.syncMailboxMessages(snapshot)`: the snapshot after the sync (the TypeScript changes it in place).
    fn sync_mailbox_messages(&self, snapshot: &Value) -> Res<Value> {
        gap("mailboxSync.syncMailboxMessages")
    }
    fn emit_queue(&self, agent_id: &str) -> Res<()> {
        gap("mailboxSync.emitQueue")
    }
    /// `drain.scheduleDrain(agentId)`.
    fn schedule_drain(&self, agent_id: &str) -> Res<()> {
        gap("drain.scheduleDrain")
    }

    // ------------------------------------------------------------------ channels (`ChannelService`)
    fn channel_for_thread(&self, thread_id: &str) -> Res<Option<String>> {
        gap("channels.store.channelForThread")
    }
    fn channel_exists(&self, channel_id: &str) -> Res<bool> {
        gap("channels.store.exists")
    }
    /// `channels.store.get(channelId)`: the `Channel`.
    fn channel_get(&self, channel_id: &str) -> Res<Value> {
        gap("channels.store.get")
    }
    fn channel_ids(&self) -> Res<Vec<String>> {
        gap("channels.store.ids")
    }
    /// `channels.tool(channelId, agentId, turnId, callId, tool, arguments)`.
    fn channel_tool<'a>(
        &'a self,
        channel_id: &'a str,
        agent_id: &'a str,
        turn_id: &'a str,
        call_id: &'a str,
        tool: &'a str,
        arguments: &'a Value,
    ) -> Fut<'a, Value> {
        ready(gap("channels.tool"))
    }
    fn handoff_targets(&self, archived: bool) -> Res<Vec<Value>> {
        gap("channels.handoffTargets")
    }
    /// `channels.handoff(input)`: the channel.
    fn channel_handoff<'a>(&'a self, input: &'a Value) -> Fut<'a, Value> {
        ready(gap("channels.handoff"))
    }
    fn requested_by_local_person<'a>(&'a self, channel_id: &'a str, agent_id: &'a str, turn_id: &'a str) -> Fut<'a, bool> {
        ready(gap("channels.requestedByLocalPerson"))
    }
    fn local_request_holds<'a>(
        &'a self,
        channel_id: &'a str,
        agent_id: &'a str,
        turn_id: &'a str,
        value: &'a str,
    ) -> Fut<'a, bool> {
        ready(gap("channels.localRequestHolds"))
    }
    /// `channels.routineRunPart(channelId, agentId, turnId)`: `{ part, quiet }` or null.
    fn routine_run_part<'a>(&'a self, channel_id: &'a str, agent_id: &'a str, turn_id: &'a str) -> Fut<'a, Option<Value>> {
        ready(gap("channels.routineRunPart"))
    }
    /// `channels.hooks.remotePerson?.(personId) ?? false`.
    fn remote_person(&self, person_id: &str) -> Res<bool> {
        gap("channels.hooks.remotePerson")
    }
    fn limited_person(&self, person_id: &str) -> Res<bool> {
        self.remote_person(person_id)
    }
    /// `channels.hooks.agents()`.
    fn channel_agents(&self) -> Res<Vec<Value>> {
        gap("channels.hooks.agents")
    }
    /// `channels.hooks.personAgentLevel?.(personId, agentId) ?? "none"`.
    fn person_agent_level(&self, person_id: &str, agent_id: &str) -> Res<String> {
        gap("channels.hooks.personAgentLevel")
    }
    fn agent_member(&self, _agent_id: &str) -> Res<Option<String>> {
        Ok(None)
    }

    // ------------------------------------------------------------------ project sharing (`SharingAudiencePort`)
    /// `readersOf(agentId, chat)`. With no share store: none.
    fn sharing_readers_of(&self, agent_id: &str, chat: SharedChat<'_>) -> Res<Vec<String>> {
        Ok(Vec::new())
    }
    /// `canRead(memberId, agentId, chat)`. With no share store: true.
    fn sharing_can_read(&self, member_id: &str, agent_id: &str, chat: SharedChat<'_>) -> Res<bool> {
        Ok(true)
    }
    /// `limitedMembers(agentId)`. With no share store: none.
    fn sharing_limited_members(&self, agent_id: &str) -> Res<Vec<String>> {
        Ok(Vec::new())
    }
    /// `addStarted(agentId, memberIds, taskId)`.
    fn sharing_add_started(&self, agent_id: &str, member_ids: &[String], task_id: &str) -> Res<()> {
        Ok(())
    }
    fn channel_limited_askers(&self, agent_id: &str, delivery_id: &str) -> Res<Vec<String>> {
        Ok(Vec::new())
    }
    /// The carried audience of an agent message (`None`: no record, as after a restart).
    fn audience_ids(&self, message_id: &str) -> Res<Option<Vec<String>>> {
        Ok(None)
    }

    // ------------------------------------------------------------------ messaging (`MessagingThreads`)
    /// `messaging.store.linkForThread(threadId)`: the `MessagingLink`.
    fn link_for_thread(&self, thread_id: &str) -> Res<Option<Value>> {
        gap("messaging.store.linkForThread")
    }
    fn messaging_connections(&self) -> Res<Vec<Value>> {
        gap("messaging.store.connections")
    }
    fn messaging_keys_unreadable(&self, connection_id: &str) -> Res<bool> {
        gap("messaging.keysUnreadable")
    }

    // ------------------------------------------------------------------ tasks, waits, routines, memories, pins
    fn task_for_thread(&self, thread_id: &str) -> Res<Option<String>> {
        gap("tasks.taskForThread")
    }
    fn task_has(&self, agent_id: &str, task_id: &str) -> Res<bool> {
        gap("tasks.has")
    }
    /// `tasks.require(agentId, taskId)`: the task.
    fn task_require(&self, agent_id: &str, task_id: &str) -> Res<Value> {
        gap("tasks.require")
    }
    fn task_thread_id(&self, task_id: &str) -> Res<Option<String>> {
        gap("tasks.threadId")
    }
    fn is_person_thread(&self, agent_id: &str, thread_id: &str) -> Res<bool> {
        gap("tasks.isPersonThread")
    }
    fn is_side_thread(&self, agent_id: &str, task_id: &str) -> Res<bool> {
        gap("tasks.isSideThread")
    }
    fn is_routine_thread(&self, task_id: &str) -> Res<bool> {
        gap("tasks.isRoutineThread")
    }
    /// `tasks.handleTool(params, caller)`.
    fn tasks_handle_tool<'a>(&'a self, params: &'a Value, caller: &'a Value) -> Fut<'a, Option<Value>> {
        ready(gap("tasks.handleTool"))
    }
    /// `tasks.recent(agentId, after, limit, last)` (the history tools).
    fn recent_tasks<'a>(&'a self, agent_id: &'a str, after: &'a Value, limit: usize, last: bool) -> Fut<'a, Value> {
        ready(gap("tasks.recent"))
    }
    /// `waits.handleTool(params, caller)`.
    fn waits_handle_tool(&self, params: &Value, caller: &Value) -> Res<Option<Value>> {
        gap("waits.handleTool")
    }
    /// `waits.countByAgent()`.
    fn waits_count_by_agent(&self) -> Res<Vec<(String, i64)>> {
        gap("waits.countByAgent")
    }
    /// `routines.listFor(agentId)`.
    fn routines_list_for(&self, agent_id: &str) -> Res<Vec<Value>> {
        gap("routines.listFor")
    }
    /// `routines.list(agentId)`.
    fn routines_list(&self, agent_id: &str) -> Res<Vec<Value>> {
        gap("routines.list")
    }
    /// `routines.handleTool(params, agentId, requestedByPerson)` (`requestedByPerson` is read only when the tool needs
    /// it).
    fn routines_handle_tool<'a>(
        &'a self,
        params: &'a Value,
        agent_id: &'a str,
        requested_by_person: &'a dyn Fn() -> Res<bool>,
    ) -> Fut<'a, Option<Value>> {
        ready(gap("routines.handleTool"))
    }
    /// `routines.resumeAfterRunPause(pause, params)`: `"resumed" | "kept" | "failed"`.
    fn resume_after_run_pause(&self, pause: &Value, params: &Value) -> Res<String> {
        gap("routines.resumeAfterRunPause")
    }
    fn note_paused_by_run(&self, agent_id: &str, routine_id: &str, scheduled_for: &str) -> Res<()> {
        gap("routines.notePausedByRun")
    }
    fn turn_sender_timezone(&self, agent_id: &str, turn_id: &str) -> Res<Option<String>> {
        gap("routines.turnSenderTimezone")
    }
    /// `chosenTimezone?.()`; `None` when the app has no chosen zone.
    fn chosen_timezone(&self) -> Res<Option<String>> {
        Ok(None)
    }
    /// `memories.handleTool(params, agentId, redact, turnUnfinished)`.
    fn memories_handle_tool(&self, params: &Value, agent_id: &str, turn_unfinished: bool) -> Res<Option<Value>> {
        gap("memories.handleTool")
    }
    fn pins_find_by_quote(&self, agent_id: &str, thread_id: &str, quote: &str, exclude: &[String], pinned: bool) -> Res<Option<Value>> {
        gap("messagePins.findByQuote")
    }
    /// `messagePins.setByAgent(input)`: `{ refused?, snapshot }`.
    fn pins_set_by_agent<'a>(&'a self, input: &'a Value) -> Fut<'a, Value> {
        ready(gap("messagePins.setByAgent"))
    }

    // ------------------------------------------------------------------ attention (`AttentionRegistry`)
    fn surface_approval(&self, client: &dyn ToolClient, request: &ToolRequest, kind: &str) -> Res<()> {
        gap("attention.surfaceApproval")
    }
    fn surface_legacy_approval(&self, client: &dyn ToolClient, request: &ToolRequest) -> Res<()> {
        gap("attention.surfaceLegacyApproval")
    }
    fn surface_prompt(&self, client: &dyn ToolClient, request: &ToolRequest) -> Res<()> {
        gap("attention.surfacePrompt")
    }
    fn surface_mcp_elicitation(&self, client: &dyn ToolClient, request: &ToolRequest) -> Res<()> {
        gap("attention.surfaceMcpElicitation")
    }
    fn surface_dynamic_prompt(&self, client: &dyn ToolClient, request: &ToolRequest) -> Res<()> {
        gap("attention.surfaceDynamicPrompt")
    }
    /// `attention.surfaceUiBlock(client, request, block, autoAction?)`.
    fn surface_ui_block(&self, client: &dyn ToolClient, request: &ToolRequest, block: &Value, auto_action: Option<&Value>) -> Res<()> {
        gap("attention.surfaceUiBlock")
    }
    /// `attention.awaitToolApproval(client, request, approval, options)`.
    fn await_tool_approval<'a>(
        &'a self,
        client: &'a dyn ToolClient,
        request: &'a ToolRequest,
        approval: &'a Value,
        options: ApprovalOptions,
    ) -> Fut<'a, Decision> {
        ready(gap("attention.awaitToolApproval"))
    }
    /// `attention.awaitPhoneFeedbackApproval(client, request, approval)`.
    fn await_phone_feedback_approval<'a>(
        &'a self,
        client: &'a dyn ToolClient,
        request: &'a ToolRequest,
        approval: &'a Value,
    ) -> Fut<'a, PhoneAnswer> {
        ready(gap("attention.awaitPhoneFeedbackApproval"))
    }
    /// `attention.waitsFor(agentId)`.
    fn waits_for(&self, agent_id: &str) -> Res<Vec<Value>> {
        gap("attention.waitsFor")
    }

    // ------------------------------------------------------------------ hooks (`CodeBotToolRouterHooks`)
    /// `hooks.listAgents()`.
    fn list_agents(&self) -> Res<Vec<Value>> {
        gap("hooks.listAgents")
    }
    fn list_models(&self) -> Res<Vec<Value>> {
        gap("hooks.listModels")
    }
    /// `hooks.hiddenModels?.(provider)`.
    fn hidden_models(&self, provider: &str) -> Res<Option<Vec<String>>> {
        Ok(None)
    }
    /// `hooks.agentModels({ provider, providerAccountId })`.
    fn agent_models(&self, choice: &Value) -> Res<Vec<Value>> {
        gap("hooks.agentModels")
    }
    /// `hooks.providerAccounts` (the `ProviderAccountRows` as JSON).
    fn provider_accounts(&self) -> Res<Value> {
        gap("hooks.providerAccounts")
    }
    fn provider_statuses(&self) -> Res<Vec<Value>> {
        gap("hooks.providerStatuses")
    }
    fn custom_endpoints(&self) -> Res<Vec<Value>> {
        gap("hooks.customEndpoints")
    }
    fn preferred_provider(&self) -> Res<String> {
        gap("hooks.preferredProvider")
    }
    fn enabled_mcp_servers(&self, agent_id: Option<&str>) -> Res<Vec<Value>> {
        gap("hooks.enabledMcpServers")
    }
    /// `hooks.computerUseMissingPermissions?.() ?? []`.
    fn computer_use_missing_permissions(&self) -> Res<Vec<String>> {
        Ok(Vec::new())
    }
    fn runs_turn(&self, agent_id: &str) -> Res<bool> {
        gap("hooks.runsTurn")
    }
    /// `hooks.turnActivity(agentId, turnId)`: `{ startedAt, lastEventAt }` (ms or null).
    fn turn_activity(&self, agent_id: &str, turn_id: Option<&str>) -> Res<(Option<f64>, Option<f64>)> {
        gap("hooks.turnActivity")
    }
    fn turn_unfinished(&self, turn_id: &str) -> Res<bool> {
        gap("hooks.turnUnfinished")
    }
    fn started_task(&self, turn_id: &str) -> Res<()> {
        gap("hooks.startedTask")
    }
    /// `hooks.requestNoUpdate(agentId, threadId, turnId, channelRun)`: `"quiet" | "shown" | "unanswered" | null`.
    fn request_no_update<'a>(&'a self, agent_id: &'a str, thread_id: &'a str, turn_id: &'a str, channel_run: bool) -> Fut<'a, Option<String>> {
        ready(gap("hooks.requestNoUpdate"))
    }
    fn report_routine_failure<'a>(&'a self, agent_id: &'a str, turn_id: &'a str, reason: &'a str, channel_run: bool) -> Fut<'a, bool> {
        ready(gap("hooks.reportRoutineFailure"))
    }
    fn request_new_chat(&self, agent_id: &str) -> Res<()> {
        gap("hooks.requestNewChat")
    }
    /// `AgentInterruptTool.handle` after its argument checks: the queued messages of the caller are cancelled, and the
    /// turn that the target runs for the caller's messages stops.
    fn interrupt_agent<'a>(
        &'a self,
        params: &'a Value,
        agent_id: &'a str,
        reason: Option<&'a str>,
        caller: &'a str,
        requester_ids: &'a [String],
        audience_ids: &'a [String],
    ) -> Fut<'a, Value> {
        ready(gap("agentInterruptTool"))
    }
    /// `hooks.steerAgentMessage(recipientAgentId, deliveryId)`: the `AgentMessageSteer` (null is `None`).
    fn steer_agent_message<'a>(&'a self, recipient_agent_id: &'a str, delivery_id: &'a str) -> Fut<'a, Option<String>> {
        ready(gap("hooks.steerAgentMessage"))
    }
    fn provider_version(&self, provider: &str) -> Res<Option<String>> {
        gap("hooks.providerVersion")
    }
    /// `hooks.searchWeb(agentId, query)`: the answer text.
    fn search_web<'a>(&'a self, agent_id: &'a str, query: &'a str) -> Fut<'a, String> {
        ready(gap("hooks.searchWeb"))
    }
    /// `handleRoutineFlowTool(tool, args, agentId, routineFlowTools, agentIds)`: `None` for another tool.
    fn routine_flow_tool<'a>(&'a self, params: &'a Value, agent_id: &'a str) -> Fut<'a, Option<Value>> {
        ready(gap("routineFlowTools"))
    }

    // ------------------------------------------------------------------ the optional parts
    /// `localSkillTools !== undefined`.
    fn has_local_skill_tools(&self) -> bool {
        false
    }
    /// `this.#mcpServers?.list()`; `None` when the app has no MCP servers part.
    fn mcp_servers_list(&self) -> Res<Option<Vec<Value>>> {
        gap("mcpServers.list")
    }
    /// `this.#mcpServers?.forAgent(agentId)`.
    fn mcp_servers_for_agent(&self, agent_id: &str) -> Res<Option<Vec<Value>>> {
        gap("mcpServers.forAgent")
    }
    /// `crmAgentVisibleToMembers(agentId)` (default `true`).
    fn crm_agent_visible_to_members(&self, agent_id: &str) -> Res<bool> {
        gap("crmAgentVisibleToMembers")
    }
    /// `fromChrome(deliveryId)` (default `false`).
    fn delivery_from_chrome(&self, delivery_id: &str) -> Res<bool> {
        Ok(false)
    }
    /// `approvalAutomation.autoApproves(agentId)`.
    fn auto_approves(&self, agent_id: &str) -> Res<bool> {
        gap("approvalAutomation.autoApproves")
    }
    /// `personCanAdminister(personId)` (default `true`).
    fn person_can_administer(&self, person_id: &str) -> Res<bool> {
        gap("personCanAdminister")
    }
}
