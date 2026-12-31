//! The production [`AttentionPorts`] of the host: what `AgentService` gives its `AttentionRegistry`
//! (`src/backend/agent-service.ts`, `new AttentionRegistry({...})`).
//!
//! Events are kept in order and sent after the registry step ([`Effects`]): an event listener or the runtime snapshot
//! may read the registry again, and the registry is borrowed while the step runs. The step and its events run in one
//! job of the agent thread, so nothing else runs between them, and the renderer gets the same events in the same order.
//! The chat changes of a step (`emitConversation`) go out in the same order: in the step, the registry reads its own
//! changed chats back (`ensureSnapshot`), and after the step each change is written into the live snapshot and
//! emitted. The differences from the TypeScript:
//! - A runtime snapshot that the TypeScript emits in the middle of a step shows the attention state at the end of
//!   the step.
//! - A chat change that fails to persist (a database failure) is logged after the step; the TypeScript step would
//!   fail at that point instead.
//!
//! The parts that other owners have not given yet are stand-ins, each in one function of [`stand_in`], with the answer
//! of the TypeScript app when that part has nothing (listed in `69bec9a41:docs/rust-migration/status/agent-host.md`).
use crate::host::AgentHost;
use crate::ports::snapshots::merge_snapshot;
use codebot_app_services::browser::AgentBrowser;
use codebot_runtime::agent_client::RequestId;
use codebot_runtime::attention_approvals::registry::{AttentionPorts, PortError, PreparedSecret};
use codebot_runtime::attention_approvals::takeovers::SecretPorts;
use codebot_runtime::attention_approvals::{ApprovalPorts, Decision};
use codebot_runtime::conversation_runtime::{ConversationRuntime, Target};
use codebot_runtime::tools::net::browser::attention::CardFills;
use codebot_runtime::tools::net::browser::schema::{parse_browser_tool_call_json, repair_browser_tool_input_json};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;

/// One event of a step, sent after the step.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    /// `emit(event)`.
    Emit(Value),
    /// `emitError(code, error, agentId)`.
    Error { code: String, message: String, agent_id: Option<String> },
    /// `emitRuntimeSnapshot()`.
    RuntimeSnapshot,
    VaultNote { agent_id: String, thread_id: String, turn_id: String, text: String },
    /// `sendLateAnswer(agentId, target, text, sender)`: the TypeScript forks the send, so it runs after the step.
    LateAnswer { agent_id: String, target: Value, text: String, sender: Option<Value> },
    /// `conversation.emitConversation(snapshot, reason, details)` of the chat that the registry changed from `base`
    /// to `snapshot`.
    Conversation {
        agent_id: String,
        thread_id: String,
        base: Value,
        snapshot: Value,
        reason: Option<String>,
        details: Option<Value>,
    },
}

/// The events of one step, in order.
#[derive(Debug, Default)]
pub struct Effects(pub Vec<Effect>);

/// The ports of one registry step.
pub struct HostPorts<'a> {
    host: &'a Arc<AgentHost>,
    fills: &'a CardFills,
    effects: &'a mut Effects,
    /// The chats that the registry read or changed in this step, by agent and thread.
    chats: HashMap<(String, String), Value>,
    secret_work_deferred: bool,
}

impl<'a> HostPorts<'a> {
    pub fn new(host: &'a Arc<AgentHost>, fills: &'a CardFills, effects: &'a mut Effects) -> Self {
        Self { host, fills, effects, chats: HashMap::new(), secret_work_deferred: false }
    }

    pub fn defer_secret_work(&mut self, deferred: bool) {
        self.secret_work_deferred = deferred;
    }
}

pub struct SecretWorker {
    browser: Arc<dyn AgentBrowser>,
    vault: Option<Arc<dyn crate::attention::vault::AgentVault>>,
}

impl SecretWorker {
    pub fn new(host: &Arc<AgentHost>) -> Self {
        Self { browser: host.services().browser(), vault: host.attention().vault() }
    }
}

impl SecretPorts for SecretWorker {
    fn prepare_secret(&mut self, params: &Value) -> Result<PreparedSecret, Option<String>> {
        let tool = "submit_secret";
        let arguments = repair_browser_tool_input_json(tool, params.get("arguments").unwrap_or(&Value::Null));
        let call = parse_browser_tool_call_json(tool, &arguments).map_err(Some)?;
        let args = call.get("args").cloned().unwrap_or(Value::Null);
        let thread_id = params.get("threadId").and_then(Value::as_str).unwrap_or_default();
        let owner = params.get("ownerAgentId").and_then(Value::as_str);
        let prepared = self.browser.prepare_secret(thread_id, owner, &args)?;
        Ok(PreparedSecret {
            handle: prepared.handle,
            request: json!({ "method": prepared.method, "origin": prepared.origin, "digits": prepared.digits }),
            agent_scripted_origin: prepared.agent_scripted_origin,
            vault_fillable: prepared.vault_fillable,
            with_code: prepared.with_code,
        })
    }

    fn secret_submit(&mut self, handle: &str, secret: &str, vault: bool, code: Option<&str>) -> Result<String, String> {
        self.browser.submit_secret(handle, secret, vault, code)
    }

    fn logins_for(&mut self, origin: &str, agent_id: Option<&str>) -> Result<Option<Vec<Value>>, PortError> {
        self.vault.as_ref().map_or(Ok(None), |vault| vault.logins_for(origin, agent_id))
    }

    fn secret_for(&mut self, login_id: &str, origin: &str, kind: &str, agent_id: Option<&str>) -> Result<Option<String>, PortError> {
        self.vault.as_ref().map_or(Ok(None), |vault| vault.secret_for(login_id, origin, kind, agent_id))
    }
}

/// `RequestId` of a JSON request id (`string | number`).
pub fn request_id(value: &Value) -> RequestId {
    match value {
        Value::String(text) => RequestId::Str(text.clone()),
        Value::Number(number) => match number.as_i64() {
            Some(integer) => RequestId::Num(integer),
            None => RequestId::Str(number.to_string()),
        },
        other => RequestId::Str(other.to_string()),
    }
}

impl ApprovalPorts for HostPorts<'_> {
    fn agent_for_thread(&mut self, thread_id: &str) -> Option<String> {
        crate::conversation::agent_for_thread(self.host, thread_id)
    }

    fn subagent_parent(&mut self, child_thread_id: &str) -> Option<Value> {
        stand_in::codex_subagent_parent(self.host, child_thread_id)
    }

    fn public_thread_id(&mut self, agent_id: &str, thread_id: &str) -> String {
        stand_in::public_thread_id(self.host, agent_id, thread_id)
    }

    fn approval_chat_thread(&mut self, agent_id: &str, thread_id: &str) -> String {
        stand_in::approval_chat_thread(self.host, agent_id, thread_id)
    }

    fn workspace_sandboxed(&mut self, agent_id: &str) -> bool {
        stand_in::workspace_sandboxed(self.host, agent_id)
    }

    fn confined_writes_allowed(&mut self, agent_id: &str, paths: &[String]) -> bool {
        stand_in::confined_writes_allowed(self.host, agent_id, paths)
    }

    fn auto_approves(&mut self, agent_id: &str) -> bool {
        stand_in::auto_approves(self.host, agent_id)
    }

    fn mark_needs_attention(&mut self, turn_id: &str) {
        stand_in::mark_needs_attention(self.host, turn_id);
    }

    fn mark_running_for_turn(&mut self, turn_id: Option<&str>) {
        stand_in::mark_running_for_turn(self.host, turn_id);
    }

    fn emit(&mut self, event: &Value) {
        // A newly held approval with the request id of a held card fill replaces it (`#approvals.set`).
        self.fills.emitted(event);
        self.effects.0.push(Effect::Emit(event.clone()));
    }

    fn emit_error(&mut self, code: &str, error: &str, agent_id: Option<&str>) {
        self.effects.0.push(Effect::Error {
            code: code.to_string(),
            message: error.to_string(),
            agent_id: agent_id.map(str::to_string),
        });
    }

    fn emit_runtime_snapshot(&mut self) {
        self.effects.0.push(Effect::RuntimeSnapshot);
    }

    fn client_respond(&mut self, client: &str, request_id_value: &Value, reply: &Value) -> Result<(), String> {
        if let Some(client) = self.host.ports().client_of_id(client) {
            let mut client = client.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            client.respond(&request_id(request_id_value), reply.clone());
        }
        Ok(())
    }

    fn client_running(&mut self, client: &str) -> bool {
        self.host
            .ports()
            .client_of_id(client)
            .is_some_and(|client| client.lock().unwrap_or_else(std::sync::PoisonError::into_inner).running())
    }

    fn new_handle(&mut self) -> String {
        uuid::Uuid::new_v4().to_string()
    }

    fn tool_decided(&mut self, decision: &Decision) {
        self.fills.decided(decision);
    }
}

impl AttentionPorts for HostPorts<'_> {
    fn ensure_snapshot(&mut self, agent_id: &str, thread_id: &str) -> Value {
        let key = (agent_id.to_string(), thread_id.to_string());
        if let Some(snapshot) = self.chats.get(&key) {
            return snapshot.clone();
        }
        let snapshot = ensure_snapshot(self.host, agent_id, thread_id);
        self.chats.insert(key, snapshot.clone());
        snapshot
    }

    fn emit_conversation(
        &mut self,
        agent_id: &str,
        thread_id: &str,
        snapshot: &Value,
        reason: Option<&str>,
        details: Option<&Value>,
    ) -> Result<(), String> {
        let key = (agent_id.to_string(), thread_id.to_string());
        let base = match self.chats.insert(key, snapshot.clone()) {
            Some(base) => base,
            None => ensure_snapshot(self.host, agent_id, thread_id),
        };
        self.effects.0.push(Effect::Conversation {
            agent_id: agent_id.to_string(),
            thread_id: thread_id.to_string(),
            base,
            snapshot: snapshot.clone(),
            reason: reason.map(str::to_string),
            details: details.cloned(),
        });
        Ok(())
    }

    fn messaging_thread(&mut self, thread_id: &str) -> bool {
        stand_in::messaging_thread(self.host, thread_id)
    }

    fn messaging_request_turn(&mut self, agent_id: &str, turn_id: &str) -> bool {
        stand_in::messaging_request_turn(self.host, agent_id, turn_id)
    }

    fn runs_turn(&mut self, turn_id: &str) -> bool {
        stand_in::routine_runs_turn(self.host, turn_id)
    }

    fn codex_subagent_parent(&mut self, child_thread_id: &str) -> Option<Value> {
        stand_in::codex_subagent_parent(self.host, child_thread_id)
    }

    fn late_answer_target(&mut self, agent_id: &str, public_thread_id: &str) -> Option<Value> {
        stand_in::late_answer_target(self.host, agent_id, public_thread_id)
    }

    fn send_late_answer(&mut self, agent_id: &str, target: &Value, text: &str, sender: Option<&Value>) {
        self.effects.0.push(Effect::LateAnswer {
            agent_id: agent_id.to_string(),
            target: target.clone(),
            text: text.to_string(),
            sender: sender.cloned(),
        });
    }

    fn agent_name(&mut self, agent_id: &str) -> Option<String> {
        stand_in::agent_name(self.host, agent_id)
    }

    fn note_vault_change(&mut self, agent_id: &str, thread_id: &str, turn_id: &str, text: &str) {
        self.effects.0.push(Effect::VaultNote {
            agent_id: agent_id.to_string(),
            thread_id: thread_id.to_string(),
            turn_id: turn_id.to_string(),
            text: text.to_string(),
        });
    }

    fn client_user_input_note(&mut self, client: &str) -> bool {
        self.host.ports().client_of_id(client).is_some_and(|client| {
            client.lock().unwrap_or_else(std::sync::PoisonError::into_inner).capabilities().user_input_note
        })
    }

    fn client_provider(&mut self, client: &str) -> String {
        self.host
            .ports()
            .client_of_id(client)
            .map(|client| client.lock().unwrap_or_else(std::sync::PoisonError::into_inner).capabilities().provider.clone())
            .unwrap_or_default()
    }

    fn redact_text(&mut self, text: &str) -> String {
        self.host.parts().redact_text(text)
    }

    fn register_secret_value(&mut self, value: &str) {
        self.host.parts().register_secret_value(value);
    }

    fn two_step_key_valid(&mut self, text: &str) -> bool {
        stand_in::two_step_key_secret(text).is_some()
    }

    fn two_step_key_secret(&mut self, text: &str) -> Option<String> {
        stand_in::two_step_key_secret(text)
    }

    fn api_keys_save(&mut self, agent: &Value, name: &str, value: &str) -> Result<Value, PortError> {
        let agent_id = agent.get("id").and_then(Value::as_str).unwrap_or_default();
        crate::tools::api_keys::save(&self.host, agent_id, name, value).map_err(PortError::plain)
    }

    fn api_keys_remove(&mut self, agent_id: &str, name: &str) -> Result<(), PortError> {
        crate::tools::api_keys::remove(&self.host, agent_id, name).map(drop).map_err(PortError::plain)
    }

    fn api_keys_list(&mut self, agent_id: &str) -> Result<Vec<Value>, PortError> {
        crate::tools::api_keys::list(&self.host, agent_id).map_err(PortError::plain)
    }

    fn vault_ready(&mut self) -> bool {
        self.host.attention().vault().is_some_and(|vault| vault.ready())
    }

    fn vault_status(&mut self) -> String {
        self.host.attention().vault().map_or_else(|| "unavailable".to_string(), |vault| vault.status())
    }

    fn vault_save_api_key(&mut self, api_key: &Value, agent: &Value, only: bool) -> Result<Value, PortError> {
        stand_in::vault(self.host)?.save_api_key(api_key, agent, only)
    }

    fn vault_add_entered(&mut self, item: &Value, agent: &Value) -> Result<Value, PortError> {
        stand_in::vault(self.host)?.add_entered(item, agent)
    }

    fn vault_list_for_agent(&mut self, agent_id: &str) -> Result<Value, String> {
        match self.host.attention().vault() {
            Some(vault) => vault.list_for_agent(agent_id),
            None => Err(stand_in::unavailable("vaultItems").message),
        }
    }

    fn vault_save(&mut self, change: &Value, agent: &Value) -> Result<Value, PortError> {
        stand_in::vault(self.host)?.save(change, agent)
    }

    fn vault_save_login(&mut self, login: &Value, agent: &Value) -> Result<Value, PortError> {
        stand_in::vault(self.host)?.save_login(login, agent)
    }

    fn vault_delete(&mut self, id: &str, agent_id: &str) -> Result<Option<Value>, PortError> {
        stand_in::vault(self.host)?.delete(id, agent_id)
    }

    fn vault_approve_card_fill(&mut self, card_id: &str, page: &str, frames: &[String]) -> Result<(), PortError> {
        stand_in::vault(self.host)?.approve_card_fill(card_id, page, frames)
    }

    fn password_vault_connected(&mut self) -> bool {
        self.host.attention().vault().is_some_and(|vault| vault.password_connected())
    }

    fn defers_secret_work(&mut self) -> bool {
        self.secret_work_deferred
    }

    fn logins_for(&mut self, origin: &str, agent_id: Option<&str>) -> Result<Option<Vec<Value>>, PortError> {
        SecretWorker::new(self.host).logins_for(origin, agent_id)
    }

    fn secret_for(
        &mut self,
        login_id: &str,
        origin: &str,
        kind: &str,
        agent_id: Option<&str>,
    ) -> Result<Option<String>, PortError> {
        SecretWorker::new(self.host).secret_for(login_id, origin, kind, agent_id)
    }

    fn list_tabs(&mut self) -> Vec<Value> {
        stand_in::list_tabs(self.host)
    }

    fn tool_can_use_tab(&mut self, params: &Value, tab_id: &str) -> bool {
        stand_in::tool_can_use_tab(self.host, params, tab_id)
    }

    fn begin_takeover(&mut self, tab_id: &str) -> Result<(), Option<String>> {
        stand_in::begin_takeover(self.host, tab_id)
    }

    fn end_takeover(&mut self, tab_id: &str, completed: bool) {
        stand_in::end_takeover(self.host, tab_id, completed);
    }

    fn takeover_sign_in_arrived(&mut self, tab_id: &str) -> Option<bool> {
        self.host.services().browser().takeover_sign_in_arrived(tab_id)
    }

    fn prepare_secret(&mut self, params: &Value) -> Result<PreparedSecret, Option<String>> {
        SecretWorker::new(self.host).prepare_secret(params)
    }

    fn secret_cancel(&mut self, handle: &str) {
        self.host.services().browser().cancel_secret(handle);
    }

    fn secret_submit(&mut self, handle: &str, secret: &str, vault: bool, code: Option<&str>) -> Result<String, String> {
        SecretWorker::new(self.host).secret_submit(handle, secret, vault, code)
    }

    fn parse_browser_tool_call(&mut self, tool: &str, args: &Value) -> Result<Value, String> {
        parse_browser_tool_call_json(tool, args)
    }

    fn repair_browser_tool_input(&mut self, tool: &str, args: &Value) -> Value {
        repair_browser_tool_input_json(tool, args)
    }
}

/// Sends the events of a step, in order (after the registry is free again).
pub fn flush(host: &Arc<AgentHost>, effects: Effects) {
    for effect in effects.0 {
        match effect {
            Effect::Emit(event) => {
                host.emit(event);
            }
            Effect::Error { code, message, agent_id } => stand_in::emit_error(host, &code, &message, agent_id.as_deref()),
            Effect::RuntimeSnapshot => stand_in::emit_runtime_snapshot(host),
            Effect::VaultNote { agent_id, thread_id, turn_id, text } => {
                stand_in::note_vault_change(host, &agent_id, &thread_id, &turn_id, &text);
            }
            Effect::LateAnswer { agent_id, target, text, sender } => {
                stand_in::send_late_answer(host, &agent_id, &target, &text, sender.as_ref());
            }
            Effect::Conversation { agent_id, thread_id, base, snapshot, reason, details } => {
                if let Err(error) = write_conversation(host, &agent_id, &thread_id, &base, &snapshot, reason.as_deref(), details) {
                    tracing::warn!(%error, agent_id, "The attention registry could not write a chat change.");
                }
            }
        }
    }
}

/// Where `ensureSnapshot(agentId, threadId)` finds its snapshot: the execution snapshot of the public thread, else the
/// agent's own.
fn live_target(
    runtime: &ConversationRuntime<crate::conversation::HostConversationStore>,
    agent_id: &str,
    thread_id: &str,
) -> Target {
    let public = runtime.registry.public_thread_for(thread_id).unwrap_or(thread_id);
    if runtime.cache().has_execution(public) {
        Target::Execution(public.to_string())
    } else {
        Target::Agent(agent_id.to_string())
    }
}

/// `conversation.ensureSnapshot(agentId, threadId)` (a chat that cannot be read is an empty one, logged).
fn ensure_snapshot(host: &Arc<AgentHost>, agent_id: &str, thread_id: &str) -> Value {
    match host.conversation().with(host, |runtime| runtime.ensure_snapshot(agent_id, Some(thread_id))) {
        Ok(Ok(snapshot)) => snapshot,
        Ok(Err(error)) | Err(error) => {
            tracing::warn!(%error, agent_id, "The attention registry could not read a chat.");
            stand_in::empty_snapshot(agent_id, thread_id)
        }
    }
}

/// Writes the registry's change of a chat (`base` to `snapshot`) into the live snapshot, then emits it
/// (`emitConversation(snapshot, reason, details)`).
fn write_conversation(
    host: &Arc<AgentHost>,
    agent_id: &str,
    thread_id: &str,
    base: &Value,
    snapshot: &Value,
    reason: Option<&str>,
    details: Option<Value>,
) -> Result<(), String> {
    host.conversation().with(host, |runtime| {
        runtime.ensure_snapshot(agent_id, Some(thread_id))?;
        let target = live_target(runtime, agent_id, thread_id);
        let (Some(base), Some(copy)) = (base.as_object(), snapshot.as_object()) else { return Ok(()) };
        runtime.edit_snapshot(&target, |live| {
            if let Some(live) = live.as_object_mut() {
                merge_snapshot(live, base, copy);
            }
        });
        runtime.emit_conversation(&target, reason, details)
    })?
}

/// The parts of `AgentService` that the registry reaches, one function each. The ones whose owner has not given the
/// part yet are stand-ins: they give the answer of the TypeScript app when that part has nothing, and become a
/// direct call when the owner lands it (the list is in `69bec9a41:docs/rust-migration/status/agent-host.md`, "Attention").
pub mod stand_in {
    use super::*;

    /// The Vault is open to the agent for reading; saving and deleting an item for an agent is not built yet.
    pub fn vault_write_unavailable() -> PortError {
        PortError::plain("The Vault is not available. Ask the user to use Server settings > Vault.")
    }

    /// The Vault that the app gave the host (a write with no Vault fails).
    pub fn vault(host: &Arc<AgentHost>) -> Result<Arc<dyn crate::attention::vault::AgentVault>, PortError> {
        host.attention().vault().ok_or_else(vault_write_unavailable)
    }

    /// A port of an optional dependency that the app does not have (never called: the registry options say so).
    pub fn unavailable(part: &str) -> PortError {
        PortError::plain(format!("The app has no {part}."))
    }

    /// `conversation.publicThreadId(agentId, threadId)`.
    pub fn public_thread_id(host: &Arc<AgentHost>, agent_id: &str, thread_id: &str) -> String {
        host.conversation()
            .with(host, |runtime| runtime.public_thread_id(agent_id, thread_id))
            .unwrap_or_else(|_| thread_id.to_string())
    }

    /// `approvalChatThread(agentId, threadId)`: the agent's own chat for a messaging-linked thread, else the thread.
    pub fn approval_chat_thread(host: &Arc<AgentHost>, agent_id: &str, thread_id: &str) -> String {
        if !messaging_thread(host, thread_id) {
            return thread_id.to_string();
        }
        stored_agent(host, agent_id)
            .and_then(|agent| agent.get("threadId").and_then(Value::as_str).map(str::to_string))
            .unwrap_or_else(|| thread_id.to_string())
    }

    /// `lockEnforced(store.get(agentId))`: the level of the agent's project when it has one, else
    /// `access === "workspace"`. An unknown agent is not sandboxed.
    pub fn workspace_sandboxed(host: &Arc<AgentHost>, agent_id: &str) -> bool {
        stored_agent(host, agent_id)
            .is_some_and(|agent| crate::engine_routes::workspace::lock_enforced(host, &Value::Object(agent)))
    }

    /// `store.get(agentId)` (none while the store is not ready).
    fn stored_agent(host: &Arc<AgentHost>, agent_id: &str) -> Option<crate::store::Agent> {
        host.store().ok()?.get(agent_id)
    }

    /// `confinedWritesAllowed(agent, sharedRoot, paths)`: the agent is in a locked workspace, and every path is
    /// absolute, inside a writable root of the workspace, and outside the excluded folders.
    pub fn confined_writes_allowed(host: &Arc<AgentHost>, agent_id: &str, paths: &[String]) -> bool {
        use crate::engine_routes::workspace as ws;
        use std::path::{Component, Path, PathBuf};
        // Lexical, as `path.relative` is: `.` and `..` are folded before the prefix test.
        let folded = |path: &Path| {
            let mut out = PathBuf::new();
            for part in path.components() {
                match part {
                    Component::ParentDir => {
                        out.pop();
                    }
                    Component::CurDir => {}
                    other => out.push(other.as_os_str()),
                }
            }
            out
        };
        let is_path_inside = |root: &Path, target: &Path| folded(target).starts_with(folded(root));
        let Some(agent) = stored_agent(host, agent_id).map(Value::Object) else { return false };
        if paths.is_empty() || !ws::lock_enforced(host, &agent) {
            return false;
        }
        let Ok(store) = host.store() else { return false };
        let shared = json!(store.shared_root().to_string_lossy());
        let roots = ws::workspace_writable_roots(host, &agent, &shared);
        let excluded = ws::workspace_excluded_folders(host, &agent);
        let inside = |folders: &[Value], path: &Path| folders.iter().filter_map(Value::as_str).any(|folder| is_path_inside(Path::new(folder), path));
        paths.iter().all(|path| {
            let path = Path::new(path);
            path.is_absolute() && inside(&roots, path) && !inside(&excluded, path)
        })
    }

    /// `approvalAutomation.autoApproves(agentId)`: the saved setting (the app's `autoApproves` option source).
    pub fn auto_approves(host: &Arc<AgentHost>, agent_id: &str) -> bool {
        crate::engine_routes::thread_ports::auto_approves(host, agent_id)
    }

    /// `routines.runsTurn(turnId)`: the run of the routine delivery of the turn, if there is one.
    fn routine_run_of_turn(host: &Arc<AgentHost>, turn_id: &str) -> Option<Value> {
        let context = host.mailbox().with(|mailbox| mailbox.find_delivery_by_turn(turn_id)).ok()??;
        let delivery = context.get("delivery")?;
        if delivery.pointer("/sender/kind").and_then(Value::as_str) != Some("routine") {
            return None;
        }
        let delivery_id = delivery.get("id").and_then(Value::as_str)?;
        crate::routines::run_for_delivery(host, delivery_id).ok().flatten()
    }

    /// `routines.markNeedsAttention(turnId)`: the run of the turn shows "needs you".
    pub fn mark_needs_attention(host: &Arc<AgentHost>, turn_id: &str) {
        move_routine_run(host, turn_id, "running", "needs-attention");
    }

    /// `routines.markRunningForTurn(turnId)`: the run of the turn shows "running" again.
    pub fn mark_running_for_turn(host: &Arc<AgentHost>, turn_id: Option<&str>) {
        if let Some(turn_id) = turn_id.filter(|id| !id.is_empty()) {
            move_routine_run(host, turn_id, "needs-attention", "running");
        }
    }

    /// Moves the run of the routine turn from `from` to `to`; any other state stays.
    fn move_routine_run(host: &Arc<AgentHost>, turn_id: &str, from: &str, to: &str) {
        let Some(run) = routine_run_of_turn(host, turn_id) else { return };
        if run.get("status").and_then(Value::as_str) != Some(from) {
            return;
        }
        match crate::routines::transition_run(host, &run, to, None) {
            Ok(_) => crate::routines::state_changed(host, run.get("ownerId").and_then(Value::as_str).unwrap_or_default()),
            Err(error) => tracing::warn!(error = %error.message, turn_id, "A routine run did not change its state."),
        }
    }

    /// `routines.runsTurn(turnId)`.
    pub fn routine_runs_turn(host: &Arc<AgentHost>, turn_id: &str) -> bool {
        host.mailbox()
            .with(|mailbox| mailbox.find_delivery_by_turn(turn_id))
            .ok()
            .flatten()
            .and_then(|context| context.pointer("/delivery/sender/kind").and_then(Value::as_str).map(|kind| kind == "routine"))
            .unwrap_or(false)
    }

    /// The chat of an agent with no stored messages (`ensureSnapshot` of an empty page).
    pub fn empty_snapshot(agent_id: &str, thread_id: &str) -> Value {
        json!({ "agentId": agent_id, "threadId": thread_id, "activeTurnId": null, "revision": null, "messages": [] })
    }

    /// `messaging.store.linkForThread(threadId) !== null`.
    pub fn messaging_thread(host: &Arc<AgentHost>, thread_id: &str) -> bool {
        let input = json!({ "op": "linkForThread", "args": [thread_id] });
        host.with_db(|db| codebot_db::messaging::call(db, "q", &input).map_err(|error| error.to_string()))
            .ok()
            .and_then(Result::ok)
            .is_some_and(|row| !row.is_null())
    }

    /// `mailbox.answersMessagingRequest(agentId, turnId)`.
    pub fn messaging_request_turn(host: &Arc<AgentHost>, agent_id: &str, turn_id: &str) -> bool {
        host.mailbox().with(|mailbox| mailbox.answers_messaging_request(agent_id, turn_id))
    }

    /// `turn.codexSubagentParent(childThreadId)`: `{ agentId, threadId, turnId }` of the running Codex parent.
    pub fn codex_subagent_parent(host: &Arc<AgentHost>, child_thread_id: &str) -> Option<Value> {
        host.turns().codex_subagent_parent(child_thread_id)
    }

    /// `lateAnswerTarget(agentId, publicThreadId)`: `{}` for the agent's own chat, `{ taskId }` for a task thread
    /// that is not a routine thread.
    pub fn late_answer_target(host: &Arc<AgentHost>, agent_id: &str, public_thread_id: &str) -> Option<Value> {
        if stored_agent(host, agent_id).and_then(|agent| agent.get("threadId").and_then(Value::as_str).map(str::to_string)).as_deref()
            == Some(public_thread_id)
        {
            return Some(json!({}));
        }
        let task_id = crate::threads::tasks::task_for_thread(host, public_thread_id).ok().flatten()?;
        let routine = crate::threads::tasks::is_routine_thread(host, &task_id).unwrap_or(false);
        (!routine).then(|| json!({ "taskId": task_id }))
    }

    /// `#sendUserMessage(...)` of a late answer: the text goes to the chat as a new message of the person.
    pub fn send_late_answer(host: &Arc<AgentHost>, agent_id: &str, target: &Value, text: &str, sender: Option<&Value>) {
        let mut input = crate::delivery::SendMessageInput::from_value(&json!({ "agentId": agent_id, "text": text }));
        input.task_id = target.get("taskId").and_then(Value::as_str).map(str::to_string);
        input.late_answer = true;
        let (agent_id, sender) = (agent_id.to_string(), sender.cloned());
        host.spawn(move |host| async move {
            if let Err(error) = crate::delivery::send_message(&host, input, sender, None, false).await {
                stand_in::emit_error(&host, "late_answer_failed", &error.message, Some(&agent_id));
            }
        });
    }

    /// `store.get(agentId)?.name`.
    pub fn agent_name(host: &Arc<AgentHost>, agent_id: &str) -> Option<String> {
        stored_agent(host, agent_id)?.get("name").and_then(Value::as_str).map(str::to_string)
    }

    /// `tools.postVaultNote(agentId, threadId, turnId, text)`.
    pub fn note_vault_change(host: &Arc<AgentHost>, agent_id: &str, thread_id: &str, turn_id: &str, text: &str) {
        let thread = public_thread_id(host, agent_id, thread_id);
        let env = crate::tools::host_env::HostEnv::detached(host);
        let noted = crate::tools::cards::post_system_card(
            &env,
            agent_id,
            &thread,
            turn_id,
            "vault-change",
            text,
            "vault.changed",
            json!({}),
        );
        if let Err(error) = noted {
            tracing::warn!(agent_id, error = %error.message(), "The chat could not show a change of the Vault.");
        }
    }

    /// `twoStepKeySecret(text)` (`@codebot/contracts/two-step-code`).
    pub fn two_step_key_secret(text: &str) -> Option<String> {
        fn clean(text: &str) -> Option<String> {
            let stripped: String = text.chars().filter(|c| *c != '-' && !c.is_whitespace()).collect();
            let clean = stripped.trim_end_matches('=').to_uppercase();
            (clean.len() >= 16 && clean.bytes().all(|b| b.is_ascii_uppercase() || (b'2'..=b'7').contains(&b))).then_some(clean)
        }
        fn number(url: &url::Url, name: &str, fallback: u64, min: u64, max: u64) -> Option<()> {
            let Some((_, raw)) = url.query_pairs().find(|(key, _)| key == name) else { return Some(()) };
            let value: u64 = if raw.bytes().all(|b| b.is_ascii_digit()) && !raw.is_empty() { raw.parse().ok()? } else { return None };
            let _ = fallback;
            (min..=max).contains(&value).then_some(())
        }
        let trimmed = text.trim();
        if trimmed.is_empty() || trimmed.encode_utf16().count() > 1024 {
            return None;
        }
        if !trimmed.get(..10).is_some_and(|start| start.eq_ignore_ascii_case("otpauth://")) {
            return clean(trimmed);
        }
        let url = url::Url::parse(trimmed).ok()?;
        let host = match url.port() {
            Some(port) => format!("{}:{port}", url.host_str().unwrap_or_default()),
            None => url.host_str().unwrap_or_default().to_owned(),
        };
        if host.to_lowercase() != "totp" {
            return None;
        }
        let param = |name: &str| url.query_pairs().find(|(key, _)| key == name).map(|(_, value)| value.into_owned());
        let algorithm = param("algorithm").unwrap_or_else(|| "SHA1".to_owned()).to_uppercase();
        if !matches!(algorithm.as_str(), "SHA1" | "SHA256" | "SHA512") {
            return None;
        }
        number(&url, "digits", 6, 6, 8)?;
        number(&url, "period", 30, 10, 300)?;
        clean(&param("secret").unwrap_or_default())
    }

    /// `browser.listTabs()`: the tabs of the app's browser.
    pub fn list_tabs(host: &Arc<AgentHost>) -> Vec<Value> {
        host.services().browser().list_tabs()
    }

    /// `browser.toolCanUseTab(params, tabId)`.
    pub fn tool_can_use_tab(host: &Arc<AgentHost>, params: &Value, tab_id: &str) -> bool {
        let thread_id = params.get("threadId").and_then(Value::as_str).unwrap_or_default();
        let owner = params.get("ownerAgentId").and_then(Value::as_str);
        host.services().browser().tool_can_use_tab(thread_id, owner, tab_id)
    }

    /// `browser.beginTakeover(tabId)`: the tab goes to the person; an error is the text for the agent.
    pub fn begin_takeover(host: &Arc<AgentHost>, tab_id: &str) -> Result<(), Option<String>> {
        host.services().browser().begin_takeover(tab_id).map_err(Some)
    }

    /// `browser.endTakeover(tabId, completed)`.
    pub fn end_takeover(host: &Arc<AgentHost>, tab_id: &str, completed: bool) {
        host.services().browser().end_takeover(tab_id, completed);
    }

    /// `browser.endControl(threadId, turnId)` (the turn engine's port).
    pub fn end_control(host: &Arc<AgentHost>, thread_id: &str, turn_id: &str) {
        host.services().browser().end_control(thread_id, turn_id);
    }

    /// `#emitError(code, error, agentId)`: the registry passes the `Error` it caught.
    pub fn emit_error(host: &Arc<AgentHost>, code: &str, message: &str, agent_id: Option<&str>) {
        host.emit_error(code, &crate::host::ReportedError::error(message, None), agent_id, None, None);
    }

    /// `#emitRuntimeSnapshot()`.
    pub fn emit_runtime_snapshot(host: &Arc<AgentHost>) {
        crate::status::emit_runtime_snapshot(host);
    }
}
