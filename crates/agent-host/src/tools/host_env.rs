//! [`HostEnv`]: the router's services on the Rust host. Each method answers from the part of the host that has it; the
//! parts the host does not have yet keep the not-ready default of [`ToolEnv`] (`agent-host.md` lists them).
use super::client::ToolClient;
use super::engine::RustOutcome;
use super::env::{Fut, Res, ToolEnv};
use super::request::ToolRequest;
use crate::host::{AgentHost, ReportedError};
use crate::ports::SharedClient;
use codebot_app_services::host::SharedChat;
use codebot_runtime::attention_approvals::registry::SurfacedUiBlock;
use codebot_runtime::conversation_runtime::ConversationRuntime;
use codebot_runtime::tool_catalog::Gate;
use codebot_runtime::tools::ToolError;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio_util::sync::CancellationToken;

/// The services of one request: the host and the provider client of the request (none for the ports of the Rust tools
/// engine, which read only what needs no client).
pub struct HostEnv {
    pub(super) host: Arc<AgentHost>,
    pub(super) client: Option<SharedClient>,
}

impl HostEnv {
    pub(crate) fn without_client(host: &Arc<AgentHost>) -> Self {
        Self { host: Arc::clone(host), client: None }
    }

    pub fn new(host: &Arc<AgentHost>, client: &SharedClient) -> Self {
        Self { host: Arc::clone(host), client: Some(SharedClient::clone(client)) }
    }

    /// The services without a client (the engine's ports).
    pub fn detached(host: &Arc<AgentHost>) -> Self {
        Self { host: Arc::clone(host), client: None }
    }

    /// The host (the profile tools, [`super::profile`]).
    pub(super) fn host(&self) -> &Arc<AgentHost> {
        &self.host
    }

    pub(super) fn shared_client(&self) -> Res<&SharedClient> {
        self.client.as_ref().ok_or_else(|| ToolError::Failed("No client for the tool request.".to_string()))
    }

    pub(super) fn mailbox<T>(&self, work: impl FnOnce(&mut crate::mailbox::store::MailboxStore) -> T) -> T {
        self.host.mailbox().with(work)
    }

    fn conversation<R>(
        &self,
        work: impl FnOnce(&mut ConversationRuntime<crate::conversation::HostConversationStore>) -> R,
    ) -> Res<R> {
        self.host.conversation().with(&self.host, work).map_err(ToolError::Failed)
    }

    /// The client of the request (the project tools' approval card).
    pub(super) fn client(&self) -> Res<&SharedClient> {
        self.shared_client()
    }

    fn client_id(&self) -> String {
        self.client.as_ref().map(|client| self.host.ports().client_id(client)).unwrap_or_default()
    }
}

/// A failure of the attention registry: the text of what the TS threw.
fn thrown(message: String) -> ToolError {
    ToolError::Failed(message)
}

/// A failure of a host part: its message, as the TS error.
/// `decodeLink(row)` of `messaging-store.ts`: `None` for no row; a row without a required column fails.
pub(crate) fn decode_link(row: &Value) -> Result<Option<Value>, String> {
    if row.is_null() {
        return Ok(None);
    }
    let text = |column: &str| {
        row.get(column).and_then(Value::as_str).map(str::to_string).ok_or_else(|| format!("Invalid SQLite column {column}."))
    };
    let is_direct = row.get("is_direct").and_then(Value::as_f64).ok_or_else(|| "Invalid SQLite column is_direct.".to_string())?;
    Ok(Some(json!({
        "linkId": text("link_id")?,
        "connectionId": text("connection_id")?,
        "agentId": text("agent_id")?,
        "platformChannelId": text("platform_channel_id")?,
        "threadKey": text("thread_key")?,
        "isDirect": is_direct == 1.0,
        "threadId": text("thread_id")?,
        "title": text("title")?,
        "historyCursor": row.get("history_cursor").and_then(Value::as_str),
        "updatedAt": text("updated_at")?,
    })))
}

pub(super) fn failed(error: crate::error::AgentError) -> ToolError {
    ToolError::Failed(error.message)
}

impl ToolEnv for HostEnv {
    fn now_ms(&self) -> f64 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |elapsed| elapsed.as_millis() as f64)
    }

    fn random_uuid(&self) -> String {
        uuid::Uuid::new_v4().to_string()
    }

    fn gate(&self) -> Gate {
        self.host.tools().gate()
    }

    fn member_tool_check(&self, agent_id: &str, params: &Value) -> Res<Value> {
        super::member_tools::check(self, agent_id, params)
    }

    fn browser_allowed(&self) -> bool {
        self.gate().browser
    }

    /// The `codebot_browser` namespace: the runtime's browser router over the app's browser
    /// ([`super::browser_ports`]) and the attention registry's browser flows.
    fn browser_call<'a>(
        &'a self,
        _client: &'a dyn ToolClient,
        request: &'a ToolRequest,
        primer: &'a codebot_runtime::tools::net::browser::router::BrowserPrimer,
    ) -> Fut<'a, codebot_runtime::tools::net::NetOutcome> {
        Box::pin(async move {
            let router = codebot_runtime::tools::net::browser::router::BrowserRouter::new(
                Arc::new(super::browser_ports::HostBrowserTools::new(&self.host)),
                Arc::new(super::browser_ports::AppBrowserPort::new(&self.host)),
                crate::attention::browser(&self.host),
                self.host.client_browser(),
                primer.clone(),
            );
            Ok(router.call(&self.client_id(), &request.to_json(), &request.signal).await)
        })
    }

    fn emit_error(&self, code: &str, error: &ToolError, agent_id: Option<&str>) {
        let reported = match error {
            ToolError::Failed(message) => ReportedError::error(message.clone(), None),
            ToolError::Invalid(_) => ReportedError::error(error.message(), None),
            ToolError::Other(text) => ReportedError::text(text.clone()),
        };
        self.host.emit_error(code, &reported, agent_id, None, None);
    }

    fn redact_text(&self, text: &str) -> String {
        self.host.parts().redact_text(text)
    }

    fn redact_mcp(&self, text: &str) -> String {
        self.host.redact_mcp(text)
    }

    fn register_secret_value(&self, value: &str) {
        self.host.parts().register_secret_value(value);
    }

    fn agent_for_thread(&self, thread_id: &str) -> Res<Option<String>> {
        self.conversation(|runtime| runtime.registry.agent_for_thread(thread_id).map(str::to_string))
    }

    fn public_thread_id(&self, agent_id: &str, thread_id: &str) -> Res<String> {
        self.conversation(|runtime| runtime.public_thread_id(agent_id, thread_id))
    }

    fn history_scope(&self, thread_id: &str, _client: &dyn ToolClient) -> Res<Option<(String, String)>> {
        let client = self.client_id();
        self.conversation(|runtime| runtime.registry.history_scope(thread_id, &client))
    }

    // The history tools (`HistoryTools`): [`super::history_service`].
    fn history_cursor_thread(&self, cursor: Option<&Value>) -> Res<Option<String>> {
        Ok(super::history_service::history_cursor_thread(cursor))
    }

    fn history_threads<'a>(
        &'a self,
        agent_id: &'a str,
        thread_id: &'a str,
        args: &'a Value,
        readable: Option<&'a dyn Fn(&str) -> bool>,
    ) -> Fut<'a, Value> {
        Box::pin(async move { super::history_service::threads(&self.host, agent_id, thread_id, args, readable) })
    }

    fn history_search_all<'a>(
        &'a self,
        agent_id: &'a str,
        thread_id: &'a str,
        args: &'a Value,
        readable: Option<&'a dyn Fn(&str) -> bool>,
    ) -> Fut<'a, Value> {
        Box::pin(super::history_service::search_all(&self.host, agent_id, thread_id, args, readable))
    }

    fn history_call<'a>(&'a self, agent_id: &'a str, thread_id: &'a str, tool: &'a str, args: &'a Value) -> Fut<'a, Value> {
        Box::pin(super::history_service::call(&self.host, agent_id, thread_id, tool, args))
    }

    fn is_execution_thread(&self, thread_id: &str) -> Res<bool> {
        self.conversation(|runtime| runtime.is_execution_thread(Some(thread_id)))
    }

    fn is_task_thread(&self, thread_id: &str) -> Res<bool> {
        self.conversation(|runtime| runtime.is_task_thread(Some(thread_id)))
    }

    fn task_for_thread(&self, thread_id: &str) -> Res<Option<String>> {
        crate::threads::tasks::task_for_thread(&self.host, thread_id).map_err(failed)
    }

    fn task_has(&self, agent_id: &str, task_id: &str) -> Res<bool> {
        crate::threads::tasks::has(&self.host, agent_id, task_id).map_err(failed)
    }

    fn task_require(&self, agent_id: &str, task_id: &str) -> Res<Value> {
        crate::threads::tasks::require(&self.host, agent_id, task_id).map(|task| task.to_json()).map_err(failed)
    }

    fn task_thread_id(&self, task_id: &str) -> Res<Option<String>> {
        crate::threads::tasks::thread_id(&self.host, task_id).map_err(failed)
    }

    fn is_person_thread(&self, agent_id: &str, thread_id: &str) -> Res<bool> {
        crate::threads::tasks::is_person_thread(&self.host, agent_id, thread_id).map_err(failed)
    }

    fn is_side_thread(&self, agent_id: &str, task_id: &str) -> Res<bool> {
        crate::threads::tasks::is_side_thread(&self.host, agent_id, task_id).map_err(failed)
    }

    fn is_routine_thread(&self, task_id: &str) -> Res<bool> {
        crate::threads::tasks::is_routine_thread(&self.host, task_id).map_err(failed)
    }

    fn tasks_handle_tool<'a>(&'a self, params: &'a Value, caller: &'a Value) -> Fut<'a, Option<Value>> {
        Box::pin(async move {
            let agent_id = caller.get("agentId").and_then(Value::as_str).unwrap_or_default();
            let thread_id = params.get("threadId").and_then(Value::as_str).unwrap_or_default();
            let turn_id = params.get("turnId").and_then(Value::as_str).unwrap_or_default();
            let audience = super::share::audience(self, agent_id, thread_id, turn_id)?;
            let started_by = super::turn::message_senders_in(self, agent_id, turn_id)?;
            let caller = crate::threads::tasks::TaskCaller {
                agent_id: caller.get("agentId").and_then(Value::as_str).unwrap_or_default().to_string(),
                in_execution_thread: caller.get("inExecutionThread") == Some(&Value::Bool(true)),
                requester_ids: caller
                    .get("requesterIds")
                    .and_then(Value::as_array)
                    .map(|ids| ids.iter().filter_map(Value::as_str).map(str::to_string).collect())
                    .unwrap_or_default(),
                audience_ids: audience,
                started_by_members: started_by,
            };
            crate::threads::tasks::handle_tool(&self.host, params, &caller).await.map_err(failed)
        })
    }

    fn waits_for(&self, agent_id: &str) -> Res<Vec<Value>> {
        crate::attention::waits_for(&self.host, agent_id)
            .map(|kinds| kinds.into_iter().map(|kind| Value::String(kind.to_string())).collect())
            .map_err(failed)
    }

    fn has_local_skill_tools(&self) -> bool {
        // The app always gives `localSkillTools` ([`super::skills`]).
        true
    }

    fn store_list(&self) -> Res<Vec<Value>> {
        let store = self.host.store().map_err(|error| ToolError::Failed(error.message))?;
        Ok(store.list().into_iter().map(Value::Object).collect())
    }

    fn agent_working_folder(&self, agent_id: &str) -> Res<Option<String>> {
        let agents = self.store_list()?;
        let Some(agent) = agents.iter().find(|agent| agent.get("id").and_then(Value::as_str) == Some(agent_id)) else {
            return Ok(None);
        };
        let folder = crate::engine_routes::workspace::agent_working_directory(&self.host, agent);
        Ok(folder.as_str().filter(|folder| !folder.is_empty()).map(str::to_string))
    }

    fn surface_approval(&self, _client: &dyn ToolClient, request: &ToolRequest, kind: &str) -> Res<()> {
        crate::attention::surface_approval(&self.host, self.shared_client()?, &request.server_request(), kind).map_err(thrown)
    }

    fn surface_legacy_approval(&self, _client: &dyn ToolClient, request: &ToolRequest) -> Res<()> {
        crate::attention::surface_legacy_approval(&self.host, self.shared_client()?, &request.server_request()).map_err(thrown)
    }

    fn surface_prompt(&self, _client: &dyn ToolClient, request: &ToolRequest) -> Res<()> {
        crate::attention::surface_prompt(&self.host, self.shared_client()?, &request.server_request()).map_err(thrown)
    }

    fn surface_mcp_elicitation(&self, _client: &dyn ToolClient, request: &ToolRequest) -> Res<()> {
        crate::attention::surface_mcp_elicitation(&self.host, self.shared_client()?, &request.server_request()).map_err(thrown)
    }

    fn surface_dynamic_prompt(&self, _client: &dyn ToolClient, request: &ToolRequest) -> Res<()> {
        crate::attention::surface_dynamic_prompt(&self.host, self.shared_client()?, &request.server_request()).map_err(thrown)
    }

    fn surface_ui_block(
        &self,
        _client: &dyn ToolClient,
        request: &ToolRequest,
        block: &Value,
        auto_action: Option<&Value>,
    ) -> Res<()> {
        let surfaced = SurfacedUiBlock {
            block_id: block.get("blockId").and_then(Value::as_str).unwrap_or_default().to_string(),
            spec: block.get("spec").cloned().unwrap_or(Value::Null),
            api_key: block.get("apiKey").map(|key| {
                (
                    key.get("name").and_then(Value::as_str).unwrap_or_default().to_string(),
                    key.get("vault").and_then(Value::as_bool) == Some(true),
                )
            }),
            vault_kind: block.pointer("/vault/kind").and_then(Value::as_str).map(str::to_string),
            location: block.get("location").and_then(Value::as_bool) == Some(true),
        };
        let auto = auto_action.map(|auto| {
            (
                auto.get("actionId").and_then(Value::as_str).unwrap_or_default().to_string(),
                auto.get("afterMs").and_then(Value::as_f64).unwrap_or(0.0),
            )
        });
        let client = self.client_id();
        let request = request.to_json();
        crate::attention::step(&self.host, |registry, ports| {
            registry.surface_ui_block(ports, &client, &request, surfaced, auto.as_ref().map(|(id, ms)| (id.as_str(), *ms)))
        })
        .map_err(|error| ToolError::Failed(error.message))?
        .map_err(thrown)
    }

    fn search_web<'a>(&'a self, agent_id: &'a str, query: &'a str) -> Fut<'a, String> {
        Box::pin(async move { super::web_search::search(&self.host, agent_id, query).await })
    }

    fn handoff_targets(&self, archived: bool) -> Res<Vec<Value>> {
        crate::channels::commands::handoff_targets(&self.host, archived).map_err(failed)
    }

    fn channel_handoff<'a>(&'a self, input: &'a Value) -> Fut<'a, Value> {
        Box::pin(async move { super::channel_agent::handoff(&self.host, input).await.map_err(failed) })
    }

    fn requested_by_local_person<'a>(&'a self, channel_id: &'a str, agent_id: &'a str, turn_id: &'a str) -> Fut<'a, bool> {
        Box::pin(async move { super::channel_agent::requested_by_local_person(self, channel_id, agent_id, turn_id) })
    }

    fn local_request_holds<'a>(
        &'a self,
        channel_id: &'a str,
        agent_id: &'a str,
        turn_id: &'a str,
        value: &'a str,
    ) -> Fut<'a, bool> {
        Box::pin(async move { super::channel_agent::local_request_holds(self, channel_id, agent_id, turn_id, value) })
    }

    fn channel_tool<'a>(
        &'a self,
        channel_id: &'a str,
        agent_id: &'a str,
        turn_id: &'a str,
        call_id: &'a str,
        tool: &'a str,
        arguments: &'a Value,
    ) -> Fut<'a, Value> {
        Box::pin(super::channel_tasks::tool(self, channel_id, agent_id, turn_id, call_id, tool, arguments))
    }

    fn channel_exists(&self, channel_id: &str) -> Res<bool> {
        crate::channels::store::store(&self.host).exists(channel_id).map_err(failed)
    }

    fn channel_get(&self, channel_id: &str) -> Res<Value> {
        crate::channels::store::store(&self.host).channel(channel_id).map_err(failed)
    }

    fn channel_ids(&self) -> Res<Vec<String>> {
        crate::channels::store::store(&self.host).ids().map_err(failed)
    }

    fn channel_agents(&self) -> Res<Vec<Value>> {
        Ok(crate::channels::hooks(&self.host).agents())
    }

    fn routine_run_part<'a>(&'a self, channel_id: &'a str, agent_id: &'a str, turn_id: &'a str) -> Fut<'a, Option<Value>> {
        Box::pin(async move { super::channel_agent::routine_run_part(&self.host, channel_id, agent_id, turn_id) })
    }

    fn api_key_tool<'a>(&'a self, client: &'a dyn ToolClient, request: &'a ToolRequest, params: &'a Value) -> Fut<'a, Option<Value>> {
        Box::pin(super::api_keys::api_key_tool(self, client, request, params))
    }

    // ------------------------------------------------------------------ MCP servers ([`super::mcp_servers`])
    fn mcp_server_tool<'a>(&'a self, _client: &'a dyn ToolClient, request: &'a ToolRequest, params: &'a Value) -> Fut<'a, Value> {
        Box::pin(super::mcp_servers::mcp_server_tool(self, request, params))
    }

    fn search_sign_ins<'a>(&'a self, agent_id: &'a str, params: &'a Value) -> Fut<'a, Vec<Value>> {
        Box::pin(async move { Ok(super::mcp_servers::search_sign_ins(self, agent_id, params).await) })
    }

    fn user_mcp_tool<'a>(&'a self, _client: &'a dyn ToolClient, request: &'a ToolRequest, params: &'a Value) -> Fut<'a, Option<Value>> {
        Box::pin(super::mcp_servers::user_mcp_tool(self, request, params))
    }

    fn mcp_servers_list(&self) -> Res<Option<Vec<Value>>> {
        super::mcp_servers::list_json(&self.host).map(Some)
    }

    fn mcp_servers_for_agent(&self, agent_id: &str) -> Res<Option<Vec<Value>>> {
        Ok(Some(super::mcp_servers::for_agent_json(&self.host, agent_id)))
    }

    // ------------------------------------------------------------------ routines ([`super::routines`])
    fn routines_list_for(&self, agent_id: &str) -> Res<Vec<Value>> {
        Ok(super::routines::list_for(&self.host, agent_id))
    }

    fn routines_list(&self, agent_id: &str) -> Res<Vec<Value>> {
        crate::routine_crud::list(&self.host, agent_id).map_err(failed)
    }

    fn routines_handle_tool<'a>(
        &'a self,
        params: &'a Value,
        agent_id: &'a str,
        requested_by_person: &'a dyn Fn() -> Res<bool>,
    ) -> Fut<'a, Option<Value>> {
        Box::pin(async move { Ok(super::routines::handle_tool(self, params, agent_id, requested_by_person).await) })
    }

    fn routine_flow_tool<'a>(&'a self, params: &'a Value, agent_id: &'a str) -> Fut<'a, Option<Value>> {
        Box::pin(async move {
            let agent_ids: HashSet<String> = self
                .list_agents()?
                .iter()
                .filter_map(|agent| agent.get("id").and_then(Value::as_str).map(str::to_owned))
                .collect();
            super::routine_flows::handle_tool(self, params, agent_id, &agent_ids)
        })
    }

    fn resume_after_run_pause(&self, pause: &Value, params: &Value) -> Res<String> {
        Ok(super::routines::resume_after_run_pause(self, pause, params))
    }

    fn note_paused_by_run(&self, agent_id: &str, routine_id: &str, scheduled_for: &str) -> Res<()> {
        super::routines::note_paused_by_run(&self.host, agent_id, routine_id, scheduled_for);
        Ok(())
    }

    fn chosen_timezone(&self) -> Res<Option<String>> {
        Ok(self.host.tools().chosen_timezone())
    }

    fn turn_sender_timezone(&self, _agent_id: &str, _turn_id: &str) -> Res<Option<String>> {
        Ok(None)
    }

    // ------------------------------------------------------------------ the mailbox (AGENT-MAILBOX)
    fn find_deliveries_by_turn(&self, agent_id: &str, turn_id: &str) -> Res<Vec<Value>> {
        self.mailbox(|mailbox| mailbox.find_deliveries_by_turn(agent_id, turn_id)).map_err(failed)
    }

    fn sender_member(&self, message_id: &str) -> Res<Option<Value>> {
        Ok(self.mailbox(|mailbox| mailbox.sender_member(message_id)))
    }

    fn requester_ids(&self, message_id: &str) -> Res<Vec<String>> {
        Ok(self.mailbox(|mailbox| mailbox.requester_ids(message_id)))
    }

    fn open_teammate_request_ids(&self, agent_id: &str, turn_id: &str) -> Res<Vec<String>> {
        self.mailbox(|mailbox| mailbox.open_teammate_request_ids(agent_id, turn_id)).map_err(failed)
    }

    fn turn_serves_external_chat(&self, agent_id: &str, turn_id: &str) -> Res<bool> {
        Ok(self.mailbox(|mailbox| mailbox.turn_serves_external_chat(agent_id, turn_id)))
    }

    fn answers_messaging_request(&self, agent_id: &str, turn_id: &str) -> Res<bool> {
        Ok(self.mailbox(|mailbox| mailbox.answers_messaging_request(agent_id, turn_id)))
    }

    fn unresolved_deliveries(&self) -> Res<Vec<Value>> {
        self.mailbox(|mailbox| mailbox.unresolved_deliveries()).map_err(failed)
    }

    fn list_queue(&self, agent_id: &str) -> Res<Value> {
        self.mailbox(|mailbox| mailbox.list_queue(agent_id)).map_err(failed)
    }

    fn list_stored_files(&self) -> Res<Vec<Value>> {
        Ok(self.mailbox(|mailbox| mailbox.list_stored_files()))
    }

    fn set_reaction<'a>(&'a self, agent_id: &'a str, delivery_id: &'a str, actor: &'a Value, emoji: &'a str) -> Fut<'a, ()> {
        Box::pin(async move {
            self.mailbox(|mailbox| mailbox.set_reaction(agent_id, delivery_id, actor, Some(emoji))).map_err(failed)
        })
    }

    fn preferred_provider(&self) -> Res<String> {
        Ok(self.host.providers().preferred_provider())
    }

    fn messaging_origin(&self, delivery_id: &str) -> Res<Option<Value>> {
        Ok(self.mailbox(|mailbox| mailbox.messaging_origin(delivery_id)))
    }

    fn task_id_for_delivery(&self, delivery_id: &str) -> Res<Option<String>> {
        Ok(self.mailbox(|mailbox| mailbox.task_id_for_delivery(delivery_id)))
    }

    fn reply_reference_message_id(&self, reference: &str) -> Res<Option<String>> {
        Ok(self.mailbox(|mailbox| mailbox.reply_reference_message_id(reference)))
    }

    fn expects_reply(&self, message_id: &str) -> Res<bool> {
        Ok(self.mailbox(|mailbox| mailbox.expects_reply(message_id)))
    }

    fn side_thread_waits_for(&self, agent_id: &str, message_id: &str) -> Res<bool> {
        Ok(self.mailbox(|mailbox| mailbox.side_thread_waits_for(agent_id, message_id)))
    }

    fn answer_task_id(&self, agent_id: &str, request_id: &str, recipients: &[String]) -> Res<Option<String>> {
        Ok(self.mailbox(|mailbox| mailbox.answer_task_id(agent_id, request_id, recipients)))
    }

    fn answer_return(&self, answered: &[String], recipients: &[String]) -> Res<Option<Value>> {
        Ok(self.mailbox(|mailbox| mailbox.answer_return(answered, recipients)))
    }

    fn enqueue<'a>(&'a self, input: &'a Value) -> Fut<'a, Value> {
        Box::pin(self.enqueue_message(input))
    }

    fn peer_directory<'a>(&'a self) -> Fut<'a, Vec<Value>> {
        Box::pin(async move { Ok(crate::peers::directory(&self.host).await) })
    }

    fn peer_recipients<'a>(&'a self, addresses: &'a [String]) -> Fut<'a, Vec<Value>> {
        Box::pin(async move { crate::peers::recipients(&self.host, addresses).await.map_err(ToolError::Failed) })
    }

    fn peer_sent_count(&self, sender: &str) -> Res<usize> {
        Ok(crate::peers::sent_count(&self.host, sender))
    }

    fn steer_agent_message<'a>(&'a self, recipient_agent_id: &'a str, delivery_id: &'a str) -> Fut<'a, Option<String>> {
        Box::pin(self.steer_message(recipient_agent_id, delivery_id))
    }

    fn ensure_snapshot(&self, agent_id: &str, thread_id: &str) -> Res<Value> {
        self.sender_snapshot(agent_id, thread_id)
    }

    fn sync_mailbox_messages(&self, snapshot: &Value) -> Res<Value> {
        Ok(self.synced_snapshot(snapshot))
    }

    fn emit_conversation(&self, snapshot: &Value) -> Res<()> {
        self.emit_snapshot(snapshot)
    }

    fn interrupt_agent<'a>(
        &'a self,
        params: &'a Value,
        agent_id: &'a str,
        reason: Option<&'a str>,
        caller: &'a str,
        requester_ids: &'a [String],
        audience_ids: &'a [String],
    ) -> Fut<'a, Value> {
        Box::pin(self.interrupt_agent_tool(params, agent_id, reason, caller, requester_ids, audience_ids))
    }

    fn emit_queue(&self, agent_id: &str) -> Res<()> {
        crate::mailbox::sync::emit_queue(&self.host, agent_id);
        Ok(())
    }

    fn schedule_drain(&self, agent_id: &str) -> Res<()> {
        self.host.schedule_drain(agent_id);
        Ok(())
    }

    // ------------------------------------------------------------------ channels and messaging
    /// `channels.store.channelForThread(threadId)` (AGENT-TASKS's channel store).
    fn channel_for_thread(&self, thread_id: &str) -> Res<Option<String>> {
        crate::channels::store::store(&self.host).channel_for_thread(thread_id).map_err(failed)
    }

    /// `messaging.store.linkForThread(threadId)`: the stored link of the thread (`projection_messaging_threads`, the
    /// `linkForThread` statement of `codebot_db::messaging`), decoded as `decodeLink`. A failed read fails the tool.
    fn link_for_thread(&self, thread_id: &str) -> Res<Option<Value>> {
        let input = json!({ "op": "linkForThread", "args": [thread_id] });
        let row = self
            .host
            .with_db(|db| codebot_db::messaging::call(db, "q", &input).map_err(|error| error.to_string()))
            .map_err(failed)?
            .map_err(ToolError::Failed)?;
        decode_link(&row).map_err(ToolError::Failed)
    }

    /// `channels.hooks.remotePerson`: `HostService.channelPersonIsRemote` (SRV2).
    fn remote_person(&self, person_id: &str) -> Res<bool> {
        Ok(self.host.services().host().channel_person_is_remote(person_id))
    }

    /// `channels.hooks.personAgentLevel`: `HostService.channelPersonAgentLevel`.
    fn person_agent_level(&self, person_id: &str, agent_id: &str) -> Res<String> {
        Ok(self.host.services().host().channel_person_agent_level(person_id, agent_id))
    }

    fn channel_limited_askers(&self, agent_id: &str, delivery_id: &str) -> Res<Vec<String>> {
        crate::channels::askers::limited_askers(&self.host, agent_id, delivery_id).map_err(failed)
    }

    fn sharing_readers_of(&self, agent_id: &str, chat: SharedChat<'_>) -> Res<Vec<String>> {
        Ok(self.host.services().host().sharing_readers_of(agent_id, chat))
    }

    fn sharing_can_read(&self, member_id: &str, agent_id: &str, chat: SharedChat<'_>) -> Res<bool> {
        Ok(self.host.services().host().sharing_can_read(member_id, agent_id, chat))
    }

    fn sharing_limited_members(&self, agent_id: &str) -> Res<Vec<String>> {
        Ok(self.host.services().host().sharing_limited_members(agent_id))
    }

    fn sharing_add_started(&self, agent_id: &str, member_ids: &[String], task_id: &str) -> Res<()> {
        self.host.services().host().sharing_add_started(agent_id, member_ids, task_id);
        Ok(())
    }

    fn audience_ids(&self, message_id: &str) -> Res<Option<Vec<String>>> {
        Ok(self.mailbox(|mailbox| mailbox.audience_ids(message_id)))
    }

    /// `crmAgentVisibleToMembers`: `HostService.agentVisibleToMembers` (SRV2).
    fn crm_agent_visible_to_members(&self, agent_id: &str) -> Res<bool> {
        Ok(self.host.services().host().agent_visible_to_members(agent_id))
    }

    /// `personCanAdminister`: `HostService.personCanAdminister` (SRV2).
    fn person_can_administer(&self, person_id: &str) -> Res<bool> {
        Ok(self.host.services().host().person_can_administer(person_id))
    }

    // ------------------------------------------------------------------ waits, pins, memories (AGENT-TASKS, REV-BD)
    fn waits_handle_tool(&self, params: &Value, caller: &Value) -> Res<Option<Value>> {
        let agent_id = caller.get("agentId").and_then(Value::as_str).unwrap_or_default();
        let in_execution = caller.get("inExecutionThread") == Some(&Value::Bool(true));
        crate::waits::handle_tool(&self.host, params, agent_id, in_execution).map_err(failed)
    }

    fn waits_count_by_agent(&self) -> Res<Vec<(String, i64)>> {
        crate::waits::count_by_agent(&self.host).map_err(failed)
    }

    fn pins_find_by_quote(
        &self,
        agent_id: &str,
        thread_id: &str,
        quote: &str,
        exclude: &[String],
        pinned: bool,
    ) -> Res<Option<Value>> {
        let exclude: HashSet<String> = exclude.iter().cloned().collect();
        crate::pins::find_by_quote(&self.host, agent_id, thread_id, quote, &exclude, pinned).map_err(failed)
    }

    fn pins_set_by_agent<'a>(&'a self, input: &'a Value) -> Fut<'a, Value> {
        let text = |key: &str| input.get(key).and_then(Value::as_str).unwrap_or_default();
        let pinned = input.get("pinned") == Some(&Value::Bool(true));
        super::env::ready(
            crate::pins::set_by_agent(&self.host, text("agentId"), text("threadId"), text("messageId"), pinned)
                .map_err(failed),
        )
    }

    fn memories_handle_tool(&self, params: &Value, agent_id: &str, turn_unfinished: bool) -> Res<Option<Value>> {
        let Some(call) = codebot_runtime::tools::ToolCall::from_json(params) else {
            return Err(ToolError::Failed("Invalid dynamic tool request.".to_string()));
        };
        // The memories show and keep text only through the MCP redactor: without it they refuse (fail closed).
        self.redact_mcp_for_agent("")?;
        let redact =
            |text: &str| self.redact_mcp_for_agent(text).unwrap_or_else(|_| codebot_runtime::redaction::redact_secrets(text));
        Ok(self.host.memories().with(&self.host, |memories| memories.handle_tool(&call, agent_id, &redact, turn_unfinished)))
    }

    /// `#mcp.redactForAgent(text)`: `redactSecrets` of the text with the MCP gateway's values masked (AGENT-ATTN,
    /// `service_parts::mcp`).
    fn redact_mcp_for_agent(&self, text: &str) -> Res<String> {
        Ok(crate::service_parts::mcp::redact_for_agent(&self.host, text))
    }

    // ------------------------------------------------------------------ hooks (the turn route, the store)
    fn list_agents(&self) -> Res<Vec<Value>> {
        match crate::lifecycle::list_agents_value(&self.host).map_err(failed)? {
            Value::Array(agents) => Ok(agents),
            _ => Ok(Vec::new()),
        }
    }

    fn agent_defaults(&self) -> Res<Value> {
        let store = self.host.store().map_err(failed)?;
        Ok(store.agent_defaults())
    }

    fn runs_turn(&self, agent_id: &str) -> Res<bool> {
        crate::conversation::runs_turn(&self.host, agent_id).map_err(failed)
    }

    fn turn_activity(&self, agent_id: &str, turn_id: Option<&str>) -> Res<(Option<f64>, Option<f64>)> {
        let turns = self.host.turns();
        Ok((turn_id.and_then(|turn| turns.turn_started_at(turn)), turns.last_event_at(agent_id)))
    }

    fn turn_unfinished(&self, turn_id: &str) -> Res<bool> {
        let turns = self.host.turns();
        Ok(turns.turn_started_at(turn_id).is_some() || turns.is_completing(turn_id))
    }

    fn started_task(&self, turn_id: &str) -> Res<()> {
        self.host.turns().started_task(&self.host, turn_id);
        Ok(())
    }

    fn request_no_update<'a>(
        &'a self,
        agent_id: &'a str,
        thread_id: &'a str,
        turn_id: &'a str,
        channel_run: bool,
    ) -> Fut<'a, Option<String>> {
        Box::pin(async move {
            let outcome = self
                .host
                .turns()
                .request_no_update(&self.host, agent_id, thread_id, turn_id, channel_run)
                .await
                .map_err(ToolError::Failed)?;
            Ok(outcome.as_str().map(str::to_string))
        })
    }

    fn report_routine_failure<'a>(
        &'a self,
        agent_id: &'a str,
        turn_id: &'a str,
        reason: &'a str,
        channel_run: bool,
    ) -> Fut<'a, bool> {
        Box::pin(async move {
            self.host
                .turns()
                .report_routine_failure(&self.host, agent_id, turn_id, reason, channel_run)
                .await
                .map_err(ToolError::Failed)
        })
    }

    fn request_new_chat(&self, agent_id: &str) -> Res<()> {
        crate::engine_routes::limits::request_new_chat(&self.host, agent_id);
        Ok(())
    }

    fn codex_subagent_parent(&self, child_thread_id: &str) -> Res<Option<Value>> {
        Ok(self.host.turns().codex_subagent_parent(child_thread_id))
    }

    // ------------------------------------------------------------------ conversation snapshots
    fn snapshot(&self, agent_id: &str) -> Res<Option<Value>> {
        self.conversation(|runtime| runtime.snapshot(agent_id))?.map_err(ToolError::Failed)
    }

    fn working_snapshot(&self, agent_id: &str) -> Res<Option<Value>> {
        self.conversation(|runtime| runtime.working_snapshot(agent_id))
    }

    fn working_channel_snapshots(&self, agent_id: &str) -> Res<Vec<Value>> {
        self.conversation(|runtime| runtime.working_channel_snapshots(agent_id))
    }

    fn snapshot_with_turn(&self, agent_id: &str, turn_id: &str) -> Res<Option<Value>> {
        self.conversation(|runtime| runtime.snapshot_with_turn(agent_id, turn_id))
    }

    fn codebot_tool<'a>(
        &'a self,
        _client: &'a dyn ToolClient,
        request: &'a ToolRequest,
        params: &'a Value,
        sender: &'a str,
    ) -> Fut<'a, Value> {
        Box::pin(async move {
            match params.get("tool").and_then(Value::as_str) {
                Some("create_agent") => {
                    if let Some(refused) = super::profile::refused_model_choice(self, request, params, sender).await? {
                        return Ok(refused);
                    }
                    self.create_agent_tool(request, params, sender).await
                }
                Some(tool @ ("list_models" | "read_agent" | "update_profile" | "update_agents")) => {
                    super::profile::handle(self, request, params, sender, tool).await
                }
                Some(tool) if super::projects::is_project_tool(tool) => super::projects::handle(self, request, params, sender).await,
                Some("attach_files_to_response") => {
                    let args = params.get("arguments").cloned().unwrap_or(Value::Null);
                    let paths: Vec<String> = args
                        .get("paths")
                        .and_then(Value::as_array)
                        .map(|paths| paths.iter().filter_map(Value::as_str).map(str::to_string).collect())
                        .unwrap_or_default();
                    let folder = args.get("folder").and_then(Value::as_str);
                    super::attachments::attach_files(self, sender, params, &paths, folder).await
                }
                Some("show_setting") => {
                    let execution = self.public_thread_id(sender, params.get("threadId").and_then(Value::as_str).unwrap_or_default())?;
                    super::settings::show_setting(self, params, sender, &execution)
                }
                Some(tool @ ("html_render" | "set_backdrop")) => {
                    let execution = self.public_thread_id(sender, params.get("threadId").and_then(Value::as_str).unwrap_or_default())?;
                    if tool == "html_render" {
                        super::visuals::render(self, params, sender, &execution).await
                    } else {
                        super::visuals::set_backdrop(self, params, sender, &execution).await
                    }
                }
                Some("create_channel" | "update_channel") => {
                    let execution = self.public_thread_id(sender, params.get("threadId").and_then(Value::as_str).unwrap_or_default())?;
                    let task_channel = self.channel_for_thread(&execution)?;
                    super::channel_agent::handle(self, params, sender, task_channel.as_deref()).await
                }
                Some("send_feedback" | "withdraw_feedback") => super::feedback::handle(self, request, params, sender).await,
                Some(tool) if super::names::LOCAL_SKILL_TOOLS.contains(&tool) => super::skills::handle(self, params, sender).await,
                Some("read_image") => super::read_image::handle(self, params, sender).await,
                Some("read_video") => super::read_video::handle(self, request, params, sender).await,
                Some(tool) if tool.starts_with("messaging_") => super::messaging::handle(self, request, params, sender).await,
                Some("suggest_marketplace_app") => super::marketplace::handle(self, request, params, sender).await,
                Some("delete_agent") => super::delete_agents::handle(self, request, params, sender).await,
                Some("set_commit_co_author") => super::owner_settings::set_commit_co_author(self, request, params, sender).await,
                Some("set_browser_profile") => super::owner_settings::set_browser_profile(self, request, params, sender).await,
                Some("html_preview") => super::html_preview::handle(self, params).await,
                Some("list_library_folders") => {
                    Ok(super::library::list(self, sender, params.get("arguments").unwrap_or(&Value::Null)).await)
                }
                Some("organize_library") => {
                    Ok(super::library::organize(self, sender, params.get("arguments").unwrap_or(&Value::Null)).await)
                }
                Some(tool) if super::names::WORKFLOW_TOOL_NAMES.contains(&tool) => super::workflows::handle(self, request, params, sender).await,
                Some(super::names::WORKFLOW_ANSWER_TOOL) => super::workflows::answer(self, params, sender).await,
                Some(tool) if super::names::CRM_TOOL_NAMES.contains(&tool) => super::crm::handle(self, params, sender).await,
                _ => super::env::gap("codebotTool"),
            }
        })
    }

    fn screen_capture_tool<'a>(&'a self, _client: &'a dyn ToolClient, request: &'a ToolRequest, params: &'a Value) -> Fut<'a, Value> {
        Box::pin(super::screen_capture::handle(self, request, params))
    }

    fn rust_tool_owns<'a>(&'a self, tool: &'a str) -> Fut<'a, bool> {
        Box::pin(async move {
            let owned = self
                .host
                .tools()
                .engine_tools
                .get_or_try_init(|| async {
                    let reply = self.host.engine_call("runtime:tools.list", json!({})).await?;
                    let tools: HashSet<String> = reply
                        .get("tools")
                        .and_then(Value::as_array)
                        .map(|tools| tools.iter().filter_map(Value::as_str).map(str::to_string).collect())
                        .unwrap_or_default();
                    Ok::<_, codebot_runtime::host_ports::engines::EngineError>(tools)
                })
                .await;
            match owned {
                Ok(owned) => Ok(owned.contains(tool)),
                Err(error) => {
                    // `RustToolRoute` is `null` when the engine does not start: the TS keeps its own path.
                    tracing::warn!(error = %error.message, "The Rust tools engine did not list its tools.");
                    Ok(false)
                }
            }
        })
    }

    fn rust_tool_call<'a>(&'a self, params: &'a Value, signal: &'a CancellationToken) -> Fut<'a, RustOutcome> {
        Box::pin(async move {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let id = format!("tool-{}", SEQ.fetch_add(1, Ordering::Relaxed) + 1);
            let thread_id = params.get("threadId").and_then(Value::as_str).unwrap_or_default();
            let agent_id = self.agent_for_thread(thread_id)?;
            let gate = self.gate();
            let features: serde_json::Map<String, Value> =
                gate.features.iter().map(|(name, on)| (name.clone(), Value::Bool(*on))).collect();
            let request = json!({
                "id": id,
                "call": params,
                "agentId": agent_id,
                "gate": { "features": features, "browser": gate.browser },
                "sidebar": true,
                "tables": true,
            });
            let call = self.host.engine_call("runtime:tools.call", request);
            tokio::pin!(call);
            let reply = tokio::select! {
                reply = &mut call => reply,
                () = signal.cancelled() => {
                    if let Err(error) = self.host.engine_call("runtime:tools.cancel", json!({ "id": id })).await {
                        tracing::warn!(error = %error.message, "The Rust tools engine did not take a cancellation.");
                    }
                    call.await
                }
            };
            match reply {
                Ok(reply) => Ok(RustOutcome::from_reply(&reply)),
                Err(error) => {
                    let reason = error.message;
                    let tool = params.get("tool").and_then(Value::as_str).unwrap_or_default();
                    tracing::warn!(tool, error = %reason, "The Rust tool router did not answer a tool call.");
                    Ok(RustOutcome::Error(format!("Error: The Rust tool router did not answer: {reason}")))
                }
            }
        })
    }
}

impl HostEnv {
    /// `codebot.create_agent`: an agent makes a new agent after the user accepts the card
    /// (`#createAgent` of the TS, with an owner approval before it).
    async fn create_agent_tool(&self, request: &ToolRequest, params: &Value, sender: &str) -> Res<Value> {
        use codebot_runtime::tools::{tool_failure, tool_result};
        let args = params.get("arguments").and_then(Value::as_object).cloned().unwrap_or_default();
        let text = |key: &str| args.get(key).and_then(Value::as_str).map(str::trim).filter(|value| !value.is_empty());
        let Some(name) = text("name") else {
            return Ok(tool_failure("Give the new agent a name (name) and its first task (initialMessage)."));
        };
        let Some(initial_message) = text("initialMessage") else {
            return Ok(tool_failure("Give the new agent its first task in initialMessage."));
        };
        let description = text("description").unwrap_or_default();
        let caller = self.list_agents()?.into_iter().find(|agent| agent.get("id").and_then(Value::as_str) == Some(sender));
        let mut input = serde_json::Map::new();
        input.insert("name".into(), json!(name));
        input.insert("description".into(), json!(description));
        input.insert("initialMessage".into(), json!(initial_message));
        input.insert(
            "avatarSeed".into(),
            args.get("avatarSeed").filter(|seed| seed.is_string()).cloned().unwrap_or_else(|| json!(self.random_uuid())),
        );
        input.insert("avatarHue".into(), args.get("avatarHue").filter(|hue| hue.is_number()).cloned().unwrap_or(Value::Null));
        if text("provider").is_some() || text("model").is_some() {
            for key in ["provider", "model", "reasoningEffort"] {
                if let Some(value) = text(key) {
                    input.insert(key.into(), json!(value));
                }
            }
        } else if let Some(caller) = &caller {
            for key in ["provider", "model", "reasoningEffort"] {
                if let Some(value) = caller.get(key).and_then(Value::as_str).filter(|value| !value.is_empty()) {
                    input.insert(key.into(), json!(value));
                }
            }
            if let Some(effort) = text("reasoningEffort") {
                input.insert("reasoningEffort".into(), json!(effort));
            }
        }
        let input = match crate::lifecycle::inputs::parse_create_agent(&Value::Object(input)) {
            Ok(input) => input,
            Err(error) => return Ok(tool_failure(&error.message)),
        };

        // The user accepts or denies the new agent on a card before anything is made.
        let thread_id = params.get("threadId").and_then(Value::as_str).unwrap_or_default();
        let caller_name = caller.as_ref().and_then(|agent| agent.get("name")).and_then(Value::as_str).unwrap_or("An agent");
        let mut reason = format!("{caller_name} wants to create a new agent \"{name}\".");
        if !description.is_empty() {
            reason.push_str(&format!(" Description: {description}"));
        }
        reason.push_str(&format!(" First task: {initial_message}"));
        let approval = json!({
            "requestId": request.id_json(),
            "agentId": sender,
            "threadId": self.public_thread_id(sender, thread_id)?,
            "turnId": params.get("turnId").cloned().unwrap_or(Value::Null),
            "kind": "permissions",
            "command": null,
            "cwd": null,
            "reason": reason,
            "grantRoot": null,
            "permissions": null,
        });
        let decision = crate::attention::await_tool_approval(
            &self.host,
            self.shared_client()?,
            &request.to_json(),
            request.signal.is_cancelled(),
            &approval,
            true,
            true,
        )
        .await
        .map_err(failed)?;
        if decision != "accept" && decision != "acceptForSession" {
            return Ok(tool_result(&if decision == "cancel" {
                json!({ "status": "cancelled", "next": "Nobody answered the card, so no agent was made." })
            } else {
                json!({ "status": "declined", "next": "The user selected Deny, so no agent was made. Do not try again for this request." })
            }));
        }

        let member = self.host.member_of_agent(sender);
        let configure = member.map(|member| crate::lifecycle::create::for_member(Arc::clone(&self.host), member));
        let created = crate::lifecycle::create::create_agent(&self.host, &input, configure, None, None, false).await.map_err(failed)?;
        let agent_id = crate::store::agent::id(&created).to_string();
        let mut agent = Value::Object(created);
        if let Some(title) = text("title") {
            let mut update = serde_json::Map::new();
            update.insert("agentId".into(), json!(agent_id));
            update.insert("title".into(), json!(title));
            if let Ok(updated) = self.host.store().and_then(|store| store.update_agent(&update, Some(sender))) {
                agent = Value::Object(updated);
            }
            let _ = crate::lifecycle::emit_agents_changed(&self.host);
        }
        Ok(tool_result(&agent))
    }
}
