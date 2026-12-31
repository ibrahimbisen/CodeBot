//! The whole `AttentionRegistry` (`src/backend/agent/attention-registry.ts`): the prompt half (dynamic-tool
//! questions, user input, MCP elicitation, UI blocks with their auto-answer, detach and expire timers, the API-key,
//! location and Vault forms), the browser takeovers (`takeovers.rs`), the Vault tools (`vault.rs`), and the approval
//! half ([`ApprovalRegistry`], held inside). The queries combine the three maps like the TS class.
//!
//! Built against [`AttentionPorts`] (one method per TS call, in the same order). The registry owns its clock: timers
//! are due times, and [`AttentionRegistry::advance_to`] fires them in due order, then creation order (a fake
//! `setTimeout`). `Date.now()` is the registry clock.
//!
//! Async in the TS, synchronous here: the Vault and API-key saves are port calls that return at once (a real port may
//! block; the caller runs the registry off the async threads). The secure input of the browser and the password manager
//! reads of a takeover are too, unless [`AttentionPorts::defers_secret_work`] is true: then the caller runs them outside
//! the step and gives the result to [`AttentionRegistry::finish_secret_work`]. So the TS guards against a second answer while a save runs (`saving`) never trigger here; they stay in the
//! code for the state they leave. A browser takeover waits for the user: [`TakeoverAnswer::Waiting`] names the call,
//! and its result comes from [`AttentionRegistry::take_takeover_results`]. The TS `ensuring` step of a takeover call runs
//! after the operation that ended the call ([`AttentionRegistry`] drains them before it returns).
//!
//! Not ported: the log lines (`logger.warn`/`info`), and `cardVault().secret`/`.approved` (plain Vault calls the
//! caller makes itself).
use super::takeovers::{AfterSecret, SecretWork};
use super::{
    ApprovalFailure, ApprovalPorts, ApprovalRegistry, AttentionFailure, AwaitOptions, Decision,
    Responder, ToolAnswer,
};
use crate::attention_prompts::{
    API_KEY_FIELD_ID, API_KEY_SCOPE_FIELD_ID, api_key_prompt_result, api_key_scope_agent,
    compact_runtime_question, declined_mcp_elicitation_text, decode_shared_location_answer,
    detached_prompt_result, dynamic_prompt_result, edited_preview_questions, expired_prompt_result,
    get_string, late_answer_text, limit, location_prompt_result, mcp_elicitation_questions,
    mcp_elicitation_result, mcp_tool_call_consent, mcp_tool_consent_allow_once, prompt_questions,
    prompt_questions_problem, prompt_resolution, question_prompt_text, text as source_text,
    text_with, ui_block_prompt_result, user_message_prompt_result, valid_prompt_questions,
    vault_late_answer_text, vault_prompt_result,
};
use crate::js_text::{js_trim, utf16_head};
use crate::routine_timer::iso_ms;
use codebot_contracts::ui_blocks as ui;
use serde_json::{Map, Value, json};

/// `USER_ANSWER_LIMIT_MS`: how long a question or a takeover waits for the user.
pub const USER_ANSWER_LIMIT_MS: f64 = 10.0 * 60_000.0;
pub(super) const MESSAGING_QUESTION_REFUSED: &str = "This conversation is in an external chat, where nobody can answer a question card. Ask the question in your answer: the person replies in the conversation.";
pub(super) const MESSAGING_REQUEST_CARD_REFUSED: &str = "This request came from an external chat (Slack, Discord, Telegram or WhatsApp) through another agent, and nobody can answer a card here. Decide on your own and continue. When only the CodeBot user can unblock you, such as a sign-in, a key or a password, stop and say in your answer exactly what the CodeBot user must do in CodeBot.";
const AGENT_WELCOME_ITEM_TYPE: &str = "agent_welcome";

/// A failure of a port that the TS wraps (`PasswordVaultError`, `AgentApiKeyFailed`, ...): the message of its cause,
/// whether that cause is a plain `Error` (one without a `code`), and the extra fields of a password manager read.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PortError {
    pub message: String,
    pub plain: bool,
    pub sources: Option<Vec<String>>,
    /// Boxed: a failure travels in every `Result` of the ports, and a JSON value is large.
    pub logins: Option<Box<Value>>,
}

impl PortError {
    pub fn plain(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            plain: true,
            ..Self::default()
        }
    }
}

/// `PreparedBrowserSecret`: the secure input the browser host prepared. `handle` names it for the port calls.
#[derive(Debug, Clone, PartialEq)]
pub struct PreparedSecret {
    pub handle: String,
    /// `BrowserSecretRequest`: `{ method, origin, digits, requiresReload? }`.
    pub request: Value,
    /// `agentScriptedOrigin !== false`: an agent script may still run in the site (the shared fill is refused).
    pub agent_scripted_origin: bool,
    /// `vaultFillable === true`.
    pub vault_fillable: bool,
    pub with_code: bool,
}

/// What the registry asks of the rest of the runtime, beyond the approval half.
pub trait AttentionPorts: ApprovalPorts {
    // ---- conversation ----
    /// `conversation.ensureSnapshot(agentId, threadId)`: the chat snapshot (`{ messages, ... }`).
    fn ensure_snapshot(&mut self, agent_id: &str, thread_id: &str) -> Value;
    /// `conversation.emitConversation(snapshot, reason?, details?)`. The port stores the changed snapshot first (the
    /// TS edits the live object), then emits; an error is what the emit threw.
    fn emit_conversation(
        &mut self,
        agent_id: &str,
        thread_id: &str,
        snapshot: &Value,
        reason: Option<&str>,
        details: Option<&Value>,
    ) -> Result<(), String>;
    /// `messagingThread(threadId)`.
    fn messaging_thread(&mut self, thread_id: &str) -> bool;
    /// `messagingRequestTurn(agentId, turnId)`.
    fn messaging_request_turn(&mut self, agent_id: &str, turn_id: &str) -> bool;
    /// `routines.runsTurn(turnId)`.
    fn runs_turn(&mut self, turn_id: &str) -> bool;
    /// `codexSubagentParent(childThreadId)`: `{ agentId, threadId, turnId }`.
    fn codex_subagent_parent(&mut self, child_thread_id: &str) -> Option<Value>;
    /// `lateAnswerTarget(agentId, publicThreadId)`: `{ taskId? }`.
    fn late_answer_target(&mut self, agent_id: &str, public_thread_id: &str) -> Option<Value>;
    /// `sendLateAnswer(agentId, target, text, sender)`.
    fn send_late_answer(
        &mut self,
        agent_id: &str,
        target: &Value,
        text: &str,
        sender: Option<&Value>,
    );
    /// `agentName(agentId)`.
    fn agent_name(&mut self, agent_id: &str) -> Option<String>;
    /// `noteVaultChange(agentId, threadId, turnId, text)`.
    fn note_vault_change(&mut self, agent_id: &str, thread_id: &str, turn_id: &str, text: &str);

    // ---- clients ----
    /// `client.userInputNote`.
    fn client_user_input_note(&mut self, client: &str) -> bool;
    /// `client.provider`.
    fn client_provider(&mut self, client: &str) -> String;

    // ---- text ----
    /// `redactText(text)` of the logging module.
    fn redact_text(&mut self, text: &str) -> String;
    /// `registerSecretValue(value)` of the logging module.
    fn register_secret_value(&mut self, value: &str);
    /// `normalizeTwoStepKey(text) !== null`.
    fn two_step_key_valid(&mut self, text: &str) -> bool;
    /// `twoStepKeySecret(text)`.
    fn two_step_key_secret(&mut self, text: &str) -> Option<String>;

    // ---- API keys (`apiKeys`) ----
    /// `apiKeys.save(agent, name, value)`: the saved key `{ name, path, source? }`.
    fn api_keys_save(&mut self, agent: &Value, name: &str, value: &str)
    -> Result<Value, PortError>;
    /// `apiKeys.remove(agentId, name)`.
    fn api_keys_remove(&mut self, agent_id: &str, name: &str) -> Result<(), PortError>;
    /// `apiKeys.list(agentId)`.
    fn api_keys_list(&mut self, agent_id: &str) -> Result<Vec<Value>, PortError>;

    // ---- Vault (`vaultItems`) ----
    /// `vaultItems.ready()`.
    fn vault_ready(&mut self) -> bool;
    /// `vaultItems.status()`.
    fn vault_status(&mut self) -> String;
    /// `vaultItems.saveApiKey(apiKey, agent, only)`: `{ id, kind, name, created }`.
    fn vault_save_api_key(
        &mut self,
        api_key: &Value,
        agent: &Value,
        only: bool,
    ) -> Result<Value, PortError>;
    /// `vaultItems.addEntered(item, agent)`: `{ id, kind, name }`.
    fn vault_add_entered(&mut self, item: &Value, agent: &Value) -> Result<Value, PortError>;
    /// `vaultItems.listForAgent(agentId)`: `{ logins, cards, contacts }`; an error is a throw.
    fn vault_list_for_agent(&mut self, agent_id: &str) -> Result<Value, String>;
    /// `vaultItems.save(change, agent)`.
    fn vault_save(&mut self, change: &Value, agent: &Value) -> Result<Value, PortError>;
    /// `vaultItems.saveLogin(login, agent)`.
    fn vault_save_login(&mut self, login: &Value, agent: &Value) -> Result<Value, PortError>;
    /// `vaultItems.delete(id, agentId)`.
    fn vault_delete(&mut self, id: &str, agent_id: &str) -> Result<Option<Value>, PortError>;
    /// `vaultItems.approveCardFill(cardId, page, frames)`.
    fn vault_approve_card_fill(
        &mut self,
        card_id: &str,
        page: &str,
        frames: &[String],
    ) -> Result<(), PortError>;

    // ---- password manager (`passwordVault`) ----
    /// `passwordVault.connected()`.
    fn password_vault_connected(&mut self) -> bool;
    /// `passwordVault.loginsFor(origin, agentId)`.
    fn logins_for(
        &mut self,
        origin: &str,
        agent_id: Option<&str>,
    ) -> Result<Option<Vec<Value>>, PortError>;
    /// `passwordVault.secretFor(loginId, origin, kind, agentId)`.
    fn secret_for(
        &mut self,
        login_id: &str,
        origin: &str,
        kind: &str,
        agent_id: Option<&str>,
    ) -> Result<Option<String>, PortError>;

    // ---- browser ----
    /// `browser.listTabs()`.
    fn list_tabs(&mut self) -> Vec<Value>;
    /// `browser.toolCanUseTab(params, tabId)`.
    fn tool_can_use_tab(&mut self, params: &Value, tab_id: &str) -> bool;
    /// `browser.beginTakeover(tabId)`; an error carries the message of an `Error` cause.
    fn begin_takeover(&mut self, tab_id: &str) -> Result<(), Option<String>>;
    /// `browser.endTakeover(tabId, completed)`.
    fn end_takeover(&mut self, tab_id: &str, completed: bool);
    /// `browser.takeoverSignInArrived?.(tabId)` (`None`: the host has no such method).
    fn takeover_sign_in_arrived(&mut self, tab_id: &str) -> Option<bool>;
    /// `browser.prepareSecret(params)` (only called when [`AttentionOptions::can_prepare_secret`]).
    fn prepare_secret(&mut self, params: &Value) -> Result<PreparedSecret, Option<String>>;
    /// `secret.cancel()`.
    fn secret_cancel(&mut self, handle: &str);
    /// `secret.submit(secret, vault, code)`: `"submitted"` or `"takeover"`; an error is the `secureInputFailure` reason.
    fn secret_submit(
        &mut self,
        handle: &str,
        secret: &str,
        vault: bool,
        code: Option<&str>,
    ) -> Result<String, String>;
    fn defers_secret_work(&mut self) -> bool {
        false
    }
    /// `parseBrowserToolCall(tool, args)`: `{ tool, args }`; an error is the message of the throw.
    fn parse_browser_tool_call(&mut self, tool: &str, args: &Value) -> Result<Value, String>;
    /// `repairBrowserToolInput(tool, args).value`.
    fn repair_browser_tool_input(&mut self, tool: &str, args: &Value) -> Value;
}

/// The constructor options of the TS class that are not functions.
#[derive(Debug, Clone, Copy)]
pub struct AttentionOptions {
    pub user_answer_limit_ms: f64,
    /// `apiKeys` is set.
    pub has_api_keys: bool,
    /// `vaultItems` is set.
    pub has_vault_items: bool,
    /// `passwordVault` is set.
    pub has_password_vault: bool,
    /// `browser.prepareSecret` exists.
    pub can_prepare_secret: bool,
}

impl Default for AttentionOptions {
    fn default() -> Self {
        Self {
            user_answer_limit_ms: USER_ANSWER_LIMIT_MS,
            has_api_keys: false,
            has_vault_items: false,
            has_password_vault: false,
            can_prepare_secret: false,
        }
    }
}

/// `SurfacedUiBlock`.
#[derive(Debug, Clone, PartialEq)]
pub struct SurfacedUiBlock {
    pub block_id: String,
    pub spec: Value,
    /// `apiKey: { name, vault? }`.
    pub api_key: Option<(String, bool)>,
    /// `vault: { kind }`.
    pub vault_kind: Option<String>,
    pub location: bool,
}

/// `PromptResponder`: `sender` is a `ConversationMessageSender`.
#[derive(Debug, Clone, Default)]
pub struct PromptResponder {
    pub sender: Option<Value>,
    pub privileged: bool,
    pub automatic: bool,
}

/// The answer of a takeover call: the result at once, or a wait whose result comes from
/// [`AttentionRegistry::take_takeover_results`].
#[derive(Debug, Clone, PartialEq)]
pub enum TakeoverAnswer {
    Done(Value),
    Waiting(u64),
}

#[derive(Debug, Clone)]
pub(super) enum TimerKind {
    AutoAnswer(Value),
    PromptDetach(Value, u64),
    PromptExpire(Value, u64),
    TakeoverDetach(Value, u64),
    TakeoverRelease(Value, u64),
}

#[derive(Debug, Clone)]
pub(super) struct Timer {
    pub id: u64,
    pub due: f64,
    pub kind: TimerKind,
}

pub(super) struct PendingPrompt {
    pub oid: u64,
    pub client: String,
    pub id: Value,
    pub response_kind: &'static str,
    pub params: Value,
    pub agent_id: String,
    pub public_thread_id: String,
    pub turn_id: String,
    pub message_id: String,
    pub questions: Vec<Value>,
    pub ui_block: Option<SurfacedUiBlock>,
    pub saving: bool,
    /// `autoAnswer: { state, timer }`.
    pub auto_answer: Option<(Value, u64)>,
    /// `detach: { target, timer }`.
    pub detach: Option<(Value, Option<u64>)>,
    pub detached: Option<Value>,
    pub expire_timer: Option<u64>,
    pub subagent: bool,
    pub handle: Option<String>,
}

impl PendingPrompt {
    fn outlives_turn(&self) -> bool {
        self.detached.is_some() || self.subagent
    }
    fn has_secret(&self) -> bool {
        self.questions
            .iter()
            .any(|q| q.get("isSecret") == Some(&json!(true)))
    }
}

/// Who a takeover call answers: the waiting tool call, a holder for a detached call, nobody, or the expired answer.
#[derive(Debug, Clone)]
pub(super) enum Resolver {
    Call(u64),
    Hold {
        tab_id: String,
        thread_id: String,
        turn_id: String,
        held: bool,
    },
    Noop,
    Expired(u64),
}

pub(super) struct PendingTakeover {
    pub oid: u64,
    pub client: String,
    pub provider_request_id: Value,
    pub secret: Option<PreparedSecret>,
    pub submitting: bool,
    pub vault_login_id: Option<String>,
    pub vault_skipped: Option<String>,
    pub person_completed: bool,
    pub member_completed: bool,
    pub person_cancelled: bool,
    pub vault_not_saved: bool,
    pub secure_input_failed: Option<String>,
    pub params: Value,
    /// `BrowserTakeoverRequest`.
    pub request: Value,
    pub resolve: Resolver,
    pub release_at: f64,
    pub detached: bool,
    pub released: Option<Value>,
    pub subagent: bool,
    pub handle: Option<String>,
    pub shown: bool,
}

pub(super) struct HeldTakeoverResult {
    pub tab_id: String,
    pub thread_id: String,
    pub turn_id: String,
    pub result: Value,
}

pub(super) struct TakeoverCall {
    pub id: u64,
    pub request_id: Value,
    pub oid: u64,
    pub detach_timer: Option<u64>,
    pub release_timer: Option<u64>,
    pub done: bool,
    pub interrupted: bool,
}

/// The whole registry.
pub struct AttentionRegistry {
    pub approvals: ApprovalRegistry,
    pub(super) options: AttentionOptions,
    pub(super) prompts: Vec<PendingPrompt>,
    pub(super) takeovers: Vec<(Value, PendingTakeover)>,
    pub(super) held_results: Vec<(String, HeldTakeoverResult)>,
    pub(super) timers: Vec<Timer>,
    pub(super) calls: Vec<TakeoverCall>,
    pub(super) results: Vec<(u64, Value)>,
    pub(super) finalizers: Vec<u64>,
    pub(super) secret_work: Vec<(u64, SecretWork)>,
    pub(super) secret_waits: Vec<(u64, AfterSecret)>,
    pub(super) next_id: u64,
    pub(super) now_ms: f64,
}

pub(super) fn str_of<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

/// `String(requestId)`.
pub(super) fn id_text(id: &Value) -> String {
    ui::js::string_of(id)
}

pub(super) fn tool_failure(text: &str) -> Value {
    json!({ "success": false, "contentItems": [{ "type": "inputText", "text": text }] })
}

/// `getString(params, key)` that is not empty (the TS tests the result for truth).
fn truthy<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    get_string(value, key).filter(|s| !s.is_empty())
}

/// `localQuestionNeedsCodeBot(question)`.
fn local_question_needs_codebot(ports: &mut dyn AttentionPorts, question: &Value) -> bool {
    if question.get("isSecret") == Some(&json!(true)) {
        return true;
    }
    let id = str_of(question, "id");
    if ports.redact_text(id) != id {
        return true;
    }
    question
        .get("options")
        .and_then(Value::as_array)
        .is_some_and(|options| {
            options.iter().any(|option| {
                let label = str_of(option, "label");
                ports.redact_text(label) != label
            })
        })
}

/// `welcomeAnswerText(questions, resolution)`.
fn welcome_answer_text(questions: &[Value], resolution: &Value) -> String {
    let [question] = questions else {
        return String::new();
    };
    if question.get("isSecret") == Some(&json!(true)) || str_of(resolution, "status") != "answered"
    {
        return String::new();
    }
    let response = &resolution["responses"][str_of(question, "id")];
    match response.get("answers").and_then(Value::as_array) {
        Some(answers) if str_of(response, "status") == "answered" => js_trim(
            &answers
                .iter()
                .map(ui::js::string_of)
                .collect::<Vec<_>>()
                .join(", "),
        )
        .to_string(),
        _ => String::new(),
    }
}

/// `uiBlockAnswer(spec, answers, responder)`.
pub(super) fn ui_block_answer(
    spec: &Value,
    answers: &Value,
    responder: Option<&PromptResponder>,
) -> Result<Option<Value>, AttentionFailure> {
    let Some(read) = ui::ui_block_response_from_answers(spec, answers) else {
        return Ok(None);
    };
    let Some(response) = ui::validate_ui_block_response(spec, &read) else {
        return Err(ApprovalFailure::Failed(source_text(
            "error.backend.uiBlockAnswerInvalid",
        )));
    };
    let action_id = str_of(&response, "actionId");
    let privileged = if action_id == ui::UI_BLOCK_TEXT_ACTION_ID {
        ui::ui_block_has_privileged_action(spec)
    } else {
        ui::ui_block_action_is_privileged(spec, action_id)
    };
    if responder.is_some_and(|r| !r.privileged) && privileged {
        return Err(ApprovalFailure::Forbidden(source_text(
            "error.backend.uiBlockActionNotAllowed",
        )));
    }
    Ok(Some(response))
}

/// `#vaultAgent(agentId)`: `{ id, name }`.
pub(super) fn vault_agent(ports: &mut dyn AttentionPorts, agent_id: &str) -> Value {
    let mut agent = Map::new();
    agent.insert("id".into(), json!(agent_id));
    if let Some(name) = ports.agent_name(agent_id) {
        agent.insert("name".into(), json!(name));
    }
    Value::Object(agent)
}

/// What the API-key save left for the answer step.
struct SavedKey {
    oid: u64,
    key: Value,
    created: Option<bool>,
}

/// What the Vault save left for the answer step.
struct SavedItem {
    oid: u64,
    item: Value,
    saved: Value,
}

impl AttentionRegistry {
    /// The options, for a part that the app gives after the registry was made (the Vault).
    pub fn options_mut(&mut self) -> &mut AttentionOptions {
        &mut self.options
    }

    pub fn new(options: AttentionOptions) -> Self {
        Self {
            approvals: ApprovalRegistry::new(),
            options,
            prompts: Vec::new(),
            takeovers: Vec::new(),
            held_results: Vec::new(),
            timers: Vec::new(),
            calls: Vec::new(),
            results: Vec::new(),
            finalizers: Vec::new(),
            secret_work: Vec::new(),
            secret_waits: Vec::new(),
            next_id: 0,
            now_ms: 0.0,
        }
    }

    /// The registry clock (`Date.now()`), in ms since the epoch.
    pub fn now_ms(&self) -> f64 {
        self.now_ms
    }

    /// Sets the clock without firing timers (for a fresh registry).
    pub fn set_now(&mut self, now_ms: f64) {
        self.now_ms = now_ms;
    }

    pub(super) fn next(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    pub(super) fn set_timer(&mut self, ms: f64, kind: TimerKind) -> u64 {
        let id = self.next();
        // Node sets a delay below 1 ms, above 2^31 - 1 ms, or NaN, to 1 ms.
        let delay = if (1.0..=2_147_483_647.0).contains(&ms) {
            ms
        } else {
            1.0
        };
        self.timers.push(Timer {
            id,
            due: self.now_ms + delay,
            kind,
        });
        id
    }

    pub(super) fn clear_timer(&mut self, id: Option<u64>) {
        if let Some(id) = id {
            self.timers.retain(|t| t.id != id);
        }
    }

    /// When the next timer is due, if any.
    pub fn next_due(&self) -> Option<f64> {
        self.timers.iter().map(|t| t.due).reduce(f64::min)
    }

    /// Moves the clock to `now_ms` and fires every timer that is due, in due order, then creation order.
    pub fn advance_to(&mut self, ports: &mut dyn AttentionPorts, now_ms: f64) {
        while let Some(index) = self
            .timers
            .iter()
            .enumerate()
            .filter(|(_, t)| t.due <= now_ms)
            .min_by(|(_, a), (_, b)| a.due.total_cmp(&b.due).then(a.id.cmp(&b.id)))
            .map(|(i, _)| i)
        {
            let timer = self.timers.remove(index);
            self.now_ms = self.now_ms.max(timer.due);
            match timer.kind {
                TimerKind::AutoAnswer(request_id) => self.answer_automatically(ports, &request_id),
                TimerKind::PromptDetach(request_id, oid) => {
                    self.detach_prompt(ports, &request_id, oid, None);
                }
                TimerKind::PromptExpire(request_id, oid) => {
                    self.expire_unanswered(ports, &request_id, oid)
                }
                TimerKind::TakeoverDetach(request_id, oid) => {
                    self.detach_browser_takeover(ports, &request_id, oid)
                }
                TimerKind::TakeoverRelease(request_id, oid) => {
                    self.release_browser_takeover(ports, &request_id, oid)
                }
            }
            self.run_finalizers(ports);
        }
        self.now_ms = self.now_ms.max(now_ms);
    }

    fn now_iso(&self) -> String {
        iso_ms(self.now_ms)
    }

    pub(super) fn prompt_index(&self, request_id: &Value) -> Option<usize> {
        self.prompts.iter().position(|p| &p.id == request_id)
    }

    fn prompt_oid(&self, request_id: &Value) -> Option<u64> {
        self.prompt_index(request_id).map(|i| self.prompts[i].oid)
    }

    fn set_prompt(&mut self, pending: PendingPrompt) {
        match self.prompt_index(&pending.id) {
            Some(index) => self.prompts[index] = pending,
            None => self.prompts.push(pending),
        }
    }

    // ---- queries ----

    /// `agentIdForRequest(requestId)`.
    pub fn agent_id_for_request(&self, request_id: &Value) -> Option<String> {
        if let Some(index) = self.prompt_index(request_id) {
            return Some(self.prompts[index].agent_id.clone());
        }
        if let Some(agent) = self.approvals.agent_id_for_request(request_id) {
            return Some(agent);
        }
        self.takeover_index(request_id)
            .map(|i| str_of(&self.takeovers[i].1.request, "agentId").to_string())
    }

    /// The agent and the turn of an open question card.
    pub fn turn_for_prompt(&self, request_id: &Value) -> Option<(String, String)> {
        let prompt = &self.prompts[self.prompt_index(request_id)?];
        Some((prompt.agent_id.clone(), get_string(&prompt.params, "turnId")?.to_string()))
    }

    pub fn thread_id_for_request(&self, request_id: &Value) -> Option<String> {
        if let Some(index) = self.prompt_index(request_id) {
            return Some(self.prompts[index].public_thread_id.clone());
        }
        if let Some(approval) = self.approvals.pending_approval(request_id) {
            return Some(str_of(&approval, "threadId").to_string());
        }
        self.takeover_index(request_id).map(|i| str_of(&self.takeovers[i].1.request, "threadId").to_string())
    }

    /// `pendingApproval(requestId)`.
    pub fn pending_approval(&self, request_id: &Value) -> Option<Value> {
        self.approvals.pending_approval(request_id)
    }

    /// `approvalExecutionThreadId(requestId)`.
    pub fn approval_execution_thread_id(&self, request_id: &Value) -> Option<String> {
        self.approvals.approval_execution_thread_id(request_id)
    }

    /// Only the owner may answer this request.
    pub fn approval_owner_only(&self, request_id: &Value) -> bool {
        self.approvals.approval_owner_only(request_id)
    }

    /// `hasAttentionFor(agentId)`.
    pub fn has_attention_for(&self, agent_id: &str) -> bool {
        self.prompts.iter().any(|p| p.agent_id == agent_id)
            || self.approvals.has_attention_for(agent_id)
            || self
                .takeovers
                .iter()
                .any(|(_, t)| str_of(&t.request, "agentId") == agent_id)
    }

    /// `waitsFor(agentId)`: `approval`, `answer`, `browser`.
    pub fn waits_for(&self, agent_id: &str) -> Vec<&'static str> {
        let mut kinds = self.approvals.waits_for(agent_id);
        if self
            .prompts
            .iter()
            .any(|p| p.agent_id == agent_id && p.detached.is_none())
        {
            kinds.push("answer");
        }
        if self
            .takeovers
            .iter()
            .any(|(_, t)| str_of(&t.request, "agentId") == agent_id)
        {
            kinds.push("browser");
        }
        kinds
    }

    /// `hasAttentionForTurn(threadId, turnId)`.
    pub fn has_attention_for_turn(&self, thread_id: &str, turn_id: &str) -> bool {
        self.prompts.iter().any(|p| {
            p.detached.is_none()
                && get_string(&p.params, "threadId") == Some(thread_id)
                && get_string(&p.params, "turnId") == Some(turn_id)
        }) || self.approvals.has_attention_for_turn(thread_id, turn_id)
            || self.takeovers.iter().any(|(_, t)| {
                t.released.is_none()
                    && t.params.get("threadId") == Some(&json!(thread_id))
                    && t.params.get("turnId") == Some(&json!(turn_id))
            })
    }

    /// `localAttention(agentId)`.
    pub fn local_attention(&mut self, ports: &mut dyn AttentionPorts, agent_id: &str) -> Value {
        let mut prompts = Vec::new();
        for index in 0..self.prompts.len() {
            if self.prompts[index].agent_id != agent_id {
                continue;
            }
            if self.prompts[index].handle.is_none() {
                self.prompts[index].handle = Some(ports.new_handle());
            }
            let questions = self.prompts[index].questions.clone();
            let requires = questions
                .iter()
                .any(|q| local_question_needs_codebot(ports, q));
            let pending = &self.prompts[index];
            prompts.push(json!({
                "requestId": pending.handle,
                "questions": questions,
                "requiresCodeBot": requires,
            }));
        }
        let approvals = self.approvals.local_approvals(ports, agent_id);
        let mut takeovers = Vec::new();
        for index in 0..self.takeovers.len() {
            let takeover = &self.takeovers[index].1;
            if !takeover.shown || str_of(&takeover.request, "agentId") != agent_id {
                continue;
            }
            if self.takeovers[index].1.handle.is_none() {
                self.takeovers[index].1.handle = Some(ports.new_handle());
            }
            takeovers.push(
                json!({ "requestId": self.takeovers[index].1.handle, "requiresCodeBot": true }),
            );
        }
        json!({ "prompts": prompts, "approvals": approvals, "browserTakeovers": takeovers })
    }

    /// `respondToLocalAttention(agentId, input)`: `input` is `{ kind: "prompt", requestId, answers }` or
    /// `{ kind: "approval", requestId, decision }`, where `requestId` is a local handle.
    pub fn respond_to_local_attention(
        &mut self,
        ports: &mut dyn AttentionPorts,
        agent_id: &str,
        input: &Value,
    ) -> Result<(), AttentionFailure> {
        let handle = str_of(input, "requestId");
        if str_of(input, "kind") == "prompt" {
            let found = self
                .prompts
                .iter()
                .position(|p| p.agent_id == agent_id && p.handle.as_deref() == Some(handle));
            let needs = match found {
                Some(index) => {
                    let questions = self.prompts[index].questions.clone();
                    questions
                        .iter()
                        .any(|q| local_question_needs_codebot(ports, q))
                }
                None => true,
            };
            let Some(index) = found.filter(|_| !needs) else {
                return Err(ApprovalFailure::Inactive(source_text(
                    "error.backend.promptInactive",
                )));
            };
            let id = self.prompts[index].id.clone();
            let result = self.respond_to_prompt(
                ports,
                &id,
                &input["answers"],
                Some(&PromptResponder {
                    privileged: false,
                    ..PromptResponder::default()
                }),
            );
            self.run_finalizers(ports);
            return result;
        }
        let result = self.approvals.respond_to_local_approval(
            ports,
            agent_id,
            handle,
            str_of(input, "decision"),
        );
        self.run_finalizers(ports);
        result
    }

    /// `pendingPrompts()`.
    pub fn pending_prompts(&self) -> Vec<Value> {
        self.prompts
            .iter()
            .map(|p| {
                let mut entry = json!({
                    "requestId": p.id,
                    "agentId": p.agent_id,
                    "threadId": p.public_thread_id,
                    "turnId": p.turn_id,
                    "questions": p.questions.iter().map(compact_runtime_question).collect::<Vec<_>>(),
                });
                if p.outlives_turn() {
                    entry["detached"] = json!(true);
                }
                entry
            })
            .collect()
    }

    /// `runtimeAttention()`.
    pub fn runtime_attention(&self) -> Value {
        let max = limit("runtimeAttention");
        let shown = || self.takeovers.iter().filter(|(_, t)| t.shown);
        let complete = self.prompts.len() + self.approvals.len() + shown().count() <= max;
        let prompts: Vec<Value> = self.pending_prompts().into_iter().take(max).collect();
        let mut remaining = max - prompts.len();
        let approvals = self.approvals.compact_approvals(remaining);
        remaining -= approvals.len();
        let takeovers: Vec<Value> = shown()
            .take(remaining)
            .map(|(_, t)| t.request.clone())
            .collect();
        json!({ "attentionComplete": complete, "pendingPrompts": prompts, "pendingApprovals": approvals, "pendingBrowserTakeovers": takeovers })
    }

    // ---- the approval half ----

    /// `surfaceApproval(client, request, kind)`.
    pub fn surface_approval(
        &mut self,
        ports: &mut dyn AttentionPorts,
        client: &str,
        request: &Value,
        kind: &str,
    ) -> Result<(), String> {
        self.approvals
            .surface_approval(ports, client, request, kind)
    }

    /// `surfaceLegacyApproval(client, request)`.
    pub fn surface_legacy_approval(
        &mut self,
        ports: &mut dyn AttentionPorts,
        client: &str,
        request: &Value,
    ) -> Result<(), String> {
        self.approvals
            .surface_legacy_approval(ports, client, request)
    }

    /// `awaitToolApproval` / `awaitPhoneFeedbackApproval` (see [`ApprovalRegistry::await_tool_answer`]).
    pub fn await_tool_answer(
        &mut self,
        ports: &mut dyn AttentionPorts,
        client: &str,
        request: &Value,
        aborted: bool,
        approval: &Value,
        options: AwaitOptions,
    ) -> ToolAnswer {
        self.approvals
            .await_tool_answer(ports, client, request, aborted, approval, options)
    }

    /// The decided tool approvals (see [`ApprovalRegistry::take_decisions`]).
    pub fn take_decisions(&mut self) -> Vec<Decision> {
        self.approvals.take_decisions()
    }

    /// `respondToApproval(input, responder?)`.
    pub fn respond_to_approval(
        &mut self,
        ports: &mut dyn AttentionPorts,
        request_id: &Value,
        decision: &str,
        responder: Option<&Responder>,
    ) -> Result<(), AttentionFailure> {
        self.approvals
            .respond_to_approval(ports, request_id, decision, responder)
    }

    /// `clearApprovals(client?)`.
    pub fn clear_approvals(&mut self, ports: &mut dyn AttentionPorts, client: Option<&str>) {
        self.approvals.clear_approvals(ports, client);
    }

    /// `answerGrantedRequests()`: the approvals, then the MCP tool consents of agents that approve on their own.
    pub fn answer_granted_requests(&mut self, ports: &mut dyn AttentionPorts) {
        self.approvals.answer_granted_requests(ports);
        // The TS iterates a copy of the values: an entry answered meanwhile is still visited.
        let held: Vec<(Value, String, Value)> = self
            .prompts
            .iter()
            .filter(|p| p.response_kind == "mcp-elicitation")
            .map(|p| (p.id.clone(), p.agent_id.clone(), p.params.clone()))
            .collect();
        for (id, agent_id, params) in held {
            if !self.answers_mcp_tool_consent(ports, &params, &agent_id) {
                continue;
            }
            if let Err(failure) =
                self.respond_to_prompt(ports, &id, &mcp_tool_consent_allow_once(), None)
            {
                ports.emit_error("auto_approval_failed", failure.message(), Some(&agent_id));
            }
        }
        self.run_finalizers(ports);
    }

    fn answers_for_agent(&self, ports: &mut dyn AttentionPorts, agent_id: &str) -> bool {
        !ports.workspace_sandboxed(agent_id) && ports.auto_approves(agent_id)
    }

    fn answers_mcp_tool_consent(
        &self,
        ports: &mut dyn AttentionPorts,
        params: &Value,
        agent_id: &str,
    ) -> bool {
        mcp_tool_call_consent(params) && self.answers_for_agent(ports, agent_id)
    }

    // ---- surfacing prompts ----

    #[allow(clippy::too_many_arguments)]
    fn emit_prompt(
        &self,
        ports: &mut dyn AttentionPorts,
        request: &Value,
        agent_id: &str,
        public_thread_id: &str,
        turn_id: &str,
        questions: &[Value],
        mark_subagent: bool,
    ) {
        let mut event = Map::new();
        event.insert("type".into(), json!("prompt"));
        event.insert("requestId".into(), request["id"].clone());
        event.insert("agentId".into(), json!(agent_id));
        event.insert("threadId".into(), json!(public_thread_id));
        event.insert("turnId".into(), json!(turn_id));
        if mark_subagent && request.get("subagent") == Some(&json!(true)) {
            event.insert("detached".into(), json!(true));
        }
        event.insert("questions".into(), json!(questions));
        ports.emit(&Value::Object(event));
    }

    #[allow(clippy::too_many_arguments)]
    fn new_prompt(
        &mut self,
        client: &str,
        request: &Value,
        response_kind: &'static str,
        params: Value,
        owner: (&str, &str, &str),
        message_id: String,
        questions: Vec<Value>,
    ) -> PendingPrompt {
        PendingPrompt {
            oid: self.next(),
            client: client.to_string(),
            id: request["id"].clone(),
            response_kind,
            params,
            agent_id: owner.0.to_string(),
            public_thread_id: owner.1.to_string(),
            turn_id: owner.2.to_string(),
            message_id,
            questions,
            ui_block: None,
            saving: false,
            auto_answer: None,
            detach: None,
            detached: None,
            expire_timer: None,
            subagent: false,
            handle: None,
        }
    }

    /// `surfaceDynamicPrompt(client, request)`: the `request_user_input` style tool of CodeBot.
    pub fn surface_dynamic_prompt(
        &mut self,
        ports: &mut dyn AttentionPorts,
        client: &str,
        request: &Value,
    ) -> Result<(), String> {
        let params = &request["params"];
        let thread_id = truthy(params, "threadId").map(str::to_string);
        let turn_id = truthy(params, "turnId").map(str::to_string);
        let agent_id = match &thread_id {
            Some(thread) => ports.agent_for_thread(thread).filter(|a| !a.is_empty()),
            None => None,
        };
        let public = match (&thread_id, &agent_id) {
            (Some(thread), Some(agent)) => {
                Some(ports.public_thread_id(agent, thread)).filter(|p| !p.is_empty())
            }
            _ => None,
        };
        let args = params
            .get("arguments")
            .filter(|a| a.is_object())
            .cloned()
            .unwrap_or(Value::Null);
        let mut new_id = || ports.new_handle();
        let questions = prompt_questions(&args, &mut new_id);
        let problem = prompt_questions_problem(&questions);
        let (Some(_), Some(turn_id), Some(agent_id), Some(public), None) =
            (&thread_id, turn_id, agent_id, public, &problem)
        else {
            let text = match &problem {
                Some(problem) => format!(
                    "CodeBot could not create a user question: {problem} Correct the arguments and retry."
                ),
                None => "CodeBot could not create a user question.".to_string(),
            };
            return ports.client_respond(client, &request["id"], &tool_failure(&text));
        };
        if ports.messaging_thread(&public) {
            return ports.client_respond(
                client,
                &request["id"],
                &tool_failure(MESSAGING_QUESTION_REFUSED),
            );
        }
        if ports.messaging_request_turn(&agent_id, &turn_id) {
            return ports.client_respond(
                client,
                &request["id"],
                &tool_failure(MESSAGING_REQUEST_CARD_REFUSED),
            );
        }
        let message_id = self.persist_question_prompt(
            ports,
            &agent_id,
            &public,
            &turn_id,
            &request["id"],
            &questions,
            None,
        )?;
        self.expire_detached_in_chat(ports, &agent_id, &public, &turn_id);
        let mut pending = self.new_prompt(
            client,
            request,
            "dynamic-tool",
            params.clone(),
            (&agent_id, &public, &turn_id),
            message_id,
            questions.clone(),
        );
        pending.subagent = request.get("subagent") == Some(&json!(true));
        self.limit_question(ports, request, &mut pending);
        self.set_prompt(pending);
        ports.mark_needs_attention(&turn_id);
        self.emit_prompt(
            ports, request, &agent_id, &public, &turn_id, &questions, true,
        );
        Ok(())
    }

    /// `surfaceUiBlock(client, request, block, autoAnswer?)`; `auto_answer` is `(actionId, afterMs)`.
    pub fn surface_ui_block(
        &mut self,
        ports: &mut dyn AttentionPorts,
        client: &str,
        request: &Value,
        block: SurfacedUiBlock,
        auto_answer: Option<(&str, f64)>,
    ) -> Result<(), String> {
        let params = &request["params"];
        let thread_id = truthy(params, "threadId").map(str::to_string);
        let turn_id = truthy(params, "turnId").map(str::to_string);
        let agent_id = match &thread_id {
            Some(thread) => ports.agent_for_thread(thread).filter(|a| !a.is_empty()),
            None => None,
        };
        let public = match (&thread_id, &agent_id) {
            (Some(thread), Some(agent)) => {
                Some(ports.public_thread_id(agent, thread)).filter(|p| !p.is_empty())
            }
            _ => None,
        };
        let questions = ui::ui_block_fallback_questions(&block.spec);
        let auto = auto_answer.map(|(action_id, after_ms)| {
            json!({ "actionId": action_id, "at": iso_ms(self.now_ms + after_ms) })
        });
        let mut raw = Map::new();
        raw.insert("version".into(), json!(ui::UI_BLOCK_VERSION));
        raw.insert("blockId".into(), json!(block.block_id));
        raw.insert("spec".into(), block.spec.clone());
        raw.insert(
            "state".into(),
            match &auto {
                Some(auto) => json!({ "status": "pending", "autoAnswer": auto }),
                None => json!({ "status": "pending" }),
            },
        );
        if let Some(kind) = &block.vault_kind {
            raw.insert("vault".into(), json!({ "kind": kind }));
        }
        if block.api_key.as_ref().is_some_and(|(_, vault)| *vault) {
            raw.insert("apiKey".into(), json!(true));
        }
        if block.location {
            raw.insert("location".into(), json!(true));
        }
        let ui_block = ui::normalize_conversation_ui_block(&Value::Object(raw));
        let (Some(_), Some(turn_id), Some(agent_id), Some(public), Some(ui_block), true) = (
            &thread_id,
            turn_id,
            agent_id,
            public,
            ui_block,
            valid_prompt_questions(&questions),
        ) else {
            return ports.client_respond(
                client,
                &request["id"],
                &tool_failure("CodeBot could not show this block."),
            );
        };
        if ports.messaging_thread(&public) {
            return ports.client_respond(
                client,
                &request["id"],
                &tool_failure(MESSAGING_QUESTION_REFUSED),
            );
        }
        if auto.is_none() && ports.messaging_request_turn(&agent_id, &turn_id) {
            return ports.client_respond(
                client,
                &request["id"],
                &tool_failure(MESSAGING_REQUEST_CARD_REFUSED),
            );
        }
        let message_id = self.persist_question_prompt(
            ports,
            &agent_id,
            &public,
            &turn_id,
            &request["id"],
            &questions,
            Some(&ui_block),
        )?;
        self.expire_detached_in_chat(ports, &agent_id, &public, &turn_id);
        let auto_timer = match (&auto, auto_answer) {
            (Some(state), Some((_, after_ms))) => {
                let timer = self.set_timer(after_ms, TimerKind::AutoAnswer(request["id"].clone()));
                Some((state.clone(), timer))
            }
            _ => None,
        };
        let plain = block.vault_kind.is_none()
            && block.api_key.is_none()
            && !block.location
            && auto.is_none()
            && !questions
                .iter()
                .any(|q| q.get("isSecret") == Some(&json!(true)));
        let provider_stops_call =
            request.get("detachAfterMs").is_some() || request.get("answerBeforeMs").is_some();
        let schedule = block.vault_kind.is_some() || (plain && provider_stops_call);
        let mut pending = self.new_prompt(
            client,
            request,
            "ui-block",
            params.clone(),
            (&agent_id, &public, &turn_id),
            message_id,
            questions.clone(),
        );
        pending.ui_block = Some(block);
        pending.auto_answer = auto_timer;
        pending.subagent = request.get("subagent") == Some(&json!(true));
        if schedule {
            self.schedule_detach(ports, request, &mut pending);
        }
        self.set_prompt(pending);
        ports.mark_needs_attention(&turn_id);
        self.emit_prompt(
            ports, request, &agent_id, &public, &turn_id, &questions, true,
        );
        Ok(())
    }

    /// `#answerAutomatically(requestId)`.
    fn answer_automatically(&mut self, ports: &mut dyn AttentionPorts, request_id: &Value) {
        let Some(index) = self.prompt_index(request_id) else {
            return;
        };
        let pending = &self.prompts[index];
        let (Some(block), Some((state, _))) = (&pending.ui_block, &pending.auto_answer) else {
            return;
        };
        let answers = ui::ui_block_answers_from_response(
            &block.spec,
            &json!({ "actionId": str_of(state, "actionId") }),
        );
        // The TS logs a failure and goes on.
        let _ = self.respond_to_prompt(
            ports,
            request_id,
            &answers,
            Some(&PromptResponder {
                sender: None,
                privileged: true,
                automatic: true,
            }),
        );
    }

    /// `surfacePrompt(client, request)`: `item/tool/requestUserInput` of Codex.
    pub fn surface_prompt(
        &mut self,
        ports: &mut dyn AttentionPorts,
        client: &str,
        request: &Value,
    ) -> Result<(), String> {
        let params = &request["params"];
        let empty = json!({ "answers": {} });
        let thread_id = truthy(params, "threadId").map(str::to_string);
        let turn_id = truthy(params, "turnId").map(str::to_string);
        let agent_id = match &thread_id {
            Some(thread) => ports.agent_for_thread(thread).filter(|a| !a.is_empty()),
            None => None,
        };
        let (Some(thread_id), Some(turn_id), Some(agent_id)) = (thread_id, turn_id, agent_id)
        else {
            return ports.client_respond(client, &request["id"], &empty);
        };
        let mut new_id = || ports.new_handle();
        let questions = prompt_questions(params, &mut new_id);
        if !valid_prompt_questions(&questions) {
            return ports.client_respond(client, &request["id"], &empty);
        }
        let public = ports.public_thread_id(&agent_id, &thread_id);
        if ports.messaging_thread(&public) || ports.messaging_request_turn(&agent_id, &turn_id) {
            return ports.client_respond(client, &request["id"], &empty);
        }
        let message_id = self.persist_question_prompt(
            ports,
            &agent_id,
            &public,
            &turn_id,
            &request["id"],
            &questions,
            None,
        )?;
        self.expire_detached_in_chat(ports, &agent_id, &public, &turn_id);
        let mut pending = self.new_prompt(
            client,
            request,
            "user-input",
            params.clone(),
            (&agent_id, &public, &turn_id),
            message_id,
            questions.clone(),
        );
        if ports.client_user_input_note(client) {
            self.limit_question(ports, request, &mut pending);
        }
        self.set_prompt(pending);
        ports.mark_needs_attention(&turn_id);
        self.emit_prompt(
            ports, request, &agent_id, &public, &turn_id, &questions, false,
        );
        Ok(())
    }

    /// `#requestOwner(params)`: the agent, chat thread and turn of a request, through the parent of a Codex subagent.
    fn request_owner(
        &mut self,
        ports: &mut dyn AttentionPorts,
        params: &Value,
    ) -> Option<(String, String, String, Value)> {
        let thread_id = truthy(params, "threadId")?.to_string();
        let turn_id = truthy(params, "turnId")?.to_string();
        if let Some(agent_id) = ports.agent_for_thread(&thread_id).filter(|a| !a.is_empty()) {
            let public = ports.public_thread_id(&agent_id, &thread_id);
            return Some((agent_id, public, turn_id, params.clone()));
        }
        let parent = ports.codex_subagent_parent(&thread_id)?;
        if !params.is_object() {
            return None;
        }
        let parent_agent = str_of(&parent, "agentId").to_string();
        let parent_thread = str_of(&parent, "threadId").to_string();
        let parent_turn = str_of(&parent, "turnId").to_string();
        if ports.agent_for_thread(&parent_thread).as_deref() != Some(parent_agent.as_str()) {
            return None;
        }
        let public = ports.public_thread_id(&parent_agent, &parent_thread);
        let mut owned = params.clone();
        owned["threadId"] = json!(parent_thread);
        owned["turnId"] = json!(parent_turn);
        Some((parent_agent, public, parent_turn, owned))
    }

    /// `surfaceMcpElicitation(client, request)`.
    pub fn surface_mcp_elicitation(
        &mut self,
        ports: &mut dyn AttentionPorts,
        client: &str,
        request: &Value,
    ) -> Result<(), String> {
        let owner = self.request_owner(ports, &request["params"]);
        let questions = mcp_elicitation_questions(&request["params"]);
        let (Some((agent_id, public, turn_id, params)), Some(questions)) =
            (owner.clone(), questions)
        else {
            ports.client_respond(
                client,
                &request["id"],
                &json!({ "action": "decline", "content": null, "_meta": null }),
            )?;
            ports.emit_error(
                "mcp_safety_handoff",
                &declined_mcp_elicitation_text(&request["params"]),
                owner.as_ref().map(|o| o.0.as_str()),
            );
            return Ok(());
        };
        if self.answers_mcp_tool_consent(ports, &request["params"], &agent_id) {
            return ports.client_respond(
                client,
                &request["id"],
                &json!({ "action": "accept", "content": {}, "_meta": null }),
            );
        }
        if ports.messaging_thread(&public) || ports.messaging_request_turn(&agent_id, &turn_id) {
            let reply = if mcp_tool_call_consent(&params) {
                json!({ "action": "cancel", "content": null, "_meta": { "codex_approval_cancellation_reason": "non_interactive" } })
            } else {
                json!({ "action": "cancel", "content": null, "_meta": null })
            };
            return ports.client_respond(client, &request["id"], &reply);
        }
        let message_id = self.persist_question_prompt(
            ports,
            &agent_id,
            &public,
            &turn_id,
            &request["id"],
            &questions,
            None,
        )?;
        self.expire_detached_in_chat(ports, &agent_id, &public, &turn_id);
        let pending = self.new_prompt(
            client,
            request,
            "mcp-elicitation",
            params,
            (&agent_id, &public, &turn_id),
            message_id,
            questions.clone(),
        );
        self.set_prompt(pending);
        ports.mark_needs_attention(&turn_id);
        self.emit_prompt(
            ports, request, &agent_id, &public, &turn_id, &questions, false,
        );
        Ok(())
    }

    // ---- answering prompts ----

    /// `#saveApiKeyAnswer(input, responder)`.
    fn save_api_key_answer(
        &mut self,
        ports: &mut dyn AttentionPorts,
        request_id: &Value,
        answers: &Value,
        responder: Option<&PromptResponder>,
    ) -> Result<Option<SavedKey>, AttentionFailure> {
        let Some(index) = self.prompt_index(request_id) else {
            return Ok(None);
        };
        let (spec, name, to_vault_block) = {
            let pending = &self.prompts[index];
            let Some(block) = &pending.ui_block else {
                return Ok(None);
            };
            let Some((name, vault)) = &block.api_key else {
                return Ok(None);
            };
            if pending.saving {
                return Err(ApprovalFailure::Failed(source_text(
                    "error.backend.apiKeySaving",
                )));
            }
            (block.spec.clone(), name.clone(), *vault)
        };
        let values =
            ui_block_answer(&spec, answers, responder)?.and_then(|r| r.get("values").cloned());
        let answered = values.as_ref().and_then(|v| v.get(API_KEY_FIELD_ID));
        let value = answered
            .and_then(Value::as_str)
            .map(|v| js_trim(v).to_string())
            .unwrap_or_default();
        let typed = !value.is_empty()
            || answers
                .get(API_KEY_FIELD_ID)
                .and_then(Value::as_array)
                .is_some_and(|list| {
                    list.iter()
                        .any(|a| !js_trim(a.as_str().unwrap_or("")).is_empty())
                });
        if !typed {
            return Ok(None);
        }
        if value.is_empty() {
            return Err(ApprovalFailure::Failed(source_text(
                "error.backend.apiKeyAnswerUnreadable",
            )));
        }
        if !self.options.has_api_keys {
            return Err(ApprovalFailure::Failed(source_text(
                "error.backend.apiKeySaveFailed",
            )));
        }
        let scope = values.as_ref().and_then(|v| v.get(API_KEY_SCOPE_FIELD_ID));
        let to_vault = to_vault_block && scope != Some(&json!(api_key_scope_agent()));
        if to_vault && !self.options.has_vault_items {
            return Err(ApprovalFailure::Failed(source_text(
                "error.vault.unavailable",
            )));
        }
        let oid = self.prompts[index].oid;
        let agent_id = self.prompts[index].agent_id.clone();
        self.prompts[index].saving = true;
        let saved = if to_vault {
            (|| {
                let agent = vault_agent(ports, &agent_id);
                let saved = ports
                    .vault_save_api_key(&json!({ "name": name, "key": value }), &agent, false)
                    .map_err(|e| e.message)?;
                ports
                    .api_keys_remove(&agent_id, &name)
                    .map_err(|e| e.message)?;
                let keys = ports.api_keys_list(&agent_id).map_err(|e| e.message)?;
                let key = keys
                    .into_iter()
                    .find(|k| str_of(k, "name") == name && str_of(k, "source") == "vault")
                    .ok_or_else(|| source_text("error.backend.apiKeySaveFailed"))?;
                Ok((key, saved.get("created").and_then(Value::as_bool)))
            })()
        } else {
            let agent = vault_agent(ports, &agent_id);
            ports
                .api_keys_save(&agent, &name, &value)
                .map(|key| (key, None))
                .map_err(|e| e.message)
        };
        if let Some(index) = self.prompts.iter().position(|p| p.oid == oid) {
            self.prompts[index].saving = false;
        }
        let (key, created) = saved.map_err(ApprovalFailure::Failed)?;
        Ok(Some(SavedKey { oid, key, created }))
    }

    /// `#saveVaultAnswer(input, responder)`.
    fn save_vault_answer(
        &mut self,
        ports: &mut dyn AttentionPorts,
        request_id: &Value,
        answers: &Value,
        responder: Option<&PromptResponder>,
    ) -> Result<Option<SavedItem>, AttentionFailure> {
        let Some(index) = self.prompt_index(request_id) else {
            return Ok(None);
        };
        let (spec, kind) = {
            let pending = &self.prompts[index];
            let Some(block) = &pending.ui_block else {
                return Ok(None);
            };
            let Some(kind) = &block.vault_kind else {
                return Ok(None);
            };
            if pending.saving {
                return Err(ApprovalFailure::Failed(source_text(
                    "error.backend.vaultItemSaving",
                )));
            }
            (block.spec.clone(), kind.clone())
        };
        let response = ui_block_answer(&spec, answers, responder)?;
        let item = response
            .as_ref()
            .and_then(|r| r.get("values"))
            .and_then(|values| super::vault::entered_vault_item(&kind, values));
        let Some(item) = item else {
            return Ok(None);
        };
        if !self.options.has_vault_items {
            return Err(ApprovalFailure::Failed(source_text(
                "error.vault.unavailable",
            )));
        }
        let oid = self.prompts[index].oid;
        let agent_id = self.prompts[index].agent_id.clone();
        self.prompts[index].saving = true;
        let agent = vault_agent(ports, &agent_id);
        let added = ports.vault_add_entered(&item, &agent);
        if let Some(index) = self.prompts.iter().position(|p| p.oid == oid) {
            self.prompts[index].saving = false;
        }
        let added = added.map_err(|e| ApprovalFailure::Failed(e.message))?;
        let digits: String = if str_of(&item, "kind") == "card" {
            str_of(&item, "number")
                .chars()
                .filter(char::is_ascii_digit)
                .collect()
        } else {
            String::new()
        };
        let mut saved = Map::new();
        saved.insert("id".into(), added.get("id").cloned().unwrap_or(Value::Null));
        saved.insert(
            "name".into(),
            added.get("name").cloned().unwrap_or(Value::Null),
        );
        if !digits.is_empty() {
            if let Some(brand) = super::vault::card_brand(&digits) {
                saved.insert("brand".into(), json!(brand));
            }
            saved.insert(
                "last4".into(),
                json!(crate::js_text::utf16_tail(&digits, 4)),
            );
        }
        Ok(Some(SavedItem {
            oid,
            item: added,
            saved: Value::Object(saved),
        }))
    }

    /// `respondToPrompt({ requestId, answers }, responder?)`; `answers` is `Record<string, string[]>`.
    pub fn respond_to_prompt(
        &mut self,
        ports: &mut dyn AttentionPorts,
        request_id: &Value,
        answers: &Value,
        responder: Option<&PromptResponder>,
    ) -> Result<(), AttentionFailure> {
        let result = self.respond_to_prompt_inner(ports, request_id, answers, responder);
        self.run_finalizers(ports);
        result
    }

    fn respond_to_prompt_inner(
        &mut self,
        ports: &mut dyn AttentionPorts,
        request_id: &Value,
        answers: &Value,
        responder: Option<&PromptResponder>,
    ) -> Result<(), AttentionFailure> {
        let saved = self.save_api_key_answer(ports, request_id, answers, responder)?;
        let saved_item = self.save_vault_answer(ports, request_id, answers, responder)?;
        let current = self.prompt_oid(request_id);
        if saved.as_ref().is_some_and(|s| Some(s.oid) != current)
            || saved_item.as_ref().is_some_and(|s| Some(s.oid) != current)
        {
            return Ok(());
        }
        let Some(index) = self.prompt_index(request_id) else {
            return Err(ApprovalFailure::Inactive(source_text(
                "error.backend.promptInactive",
            )));
        };
        let block = self.prompts[index].ui_block.clone();
        let edit = match &block {
            Some(block) => ui::ui_confirm_preview_edit(&block.spec, answers),
            None => Some(ui::PreviewEdit {
                answers: answers.clone(),
                preview: None,
            }),
        };
        let Some(edit) = edit else {
            return Err(ApprovalFailure::Failed(source_text(
                "error.backend.uiBlockAnswerInvalid",
            )));
        };
        let answers = edit.answers;
        {
            let pending = &self.prompts[index];
            let mismatch = answers.as_object().is_some_and(|map| {
                map.keys()
                    .any(|id| !pending.questions.iter().any(|q| str_of(q, "id") == id))
            });
            if mismatch {
                return Err(ApprovalFailure::Failed(source_text(
                    "error.backend.promptAnswerMismatch",
                )));
            }
        }
        let ui_response = match &block {
            Some(block) => ui_block_answer(&block.spec, &answers, responder)?,
            None => None,
        };
        let preview = if ui_response.is_some() {
            edit.preview
        } else {
            None
        };
        let turn = get_string(&self.prompts[index].params, "turnId").map(str::to_string);
        ports.mark_running_for_turn(turn.as_deref());
        let pending = &self.prompts[index];
        let result = match &block {
            Some(b) if b.api_key.is_some() => {
                api_key_prompt_result(&b.block_id, saved.as_ref().map(|s| &s.key))
            }
            Some(b) if b.vault_kind.is_some() => {
                vault_prompt_result(&b.block_id, saved_item.as_ref().map(|s| &s.item))
            }
            Some(b) if b.location => location_prompt_result(
                &b.block_id,
                ui_response.as_ref(),
                &decode_shared_location_answer,
            ),
            Some(b) => {
                let outcome = match &ui_response {
                    Some(response) => {
                        let mut outcome = json!({ "status": "answered", "blockId": b.block_id, "response": response });
                        if let Some(preview) = &preview {
                            outcome["preview"] = json!(preview);
                        }
                        outcome
                    }
                    None => json!({ "status": "skipped", "blockId": b.block_id }),
                };
                ui_block_prompt_result(&outcome)
            }
            None if pending.response_kind == "dynamic-tool" => dynamic_prompt_result(&answers),
            None if pending.response_kind == "mcp-elicitation" => {
                mcp_elicitation_result(&pending.params, &answers)
            }
            None => {
                let mut wrapped = Map::new();
                for (id, values) in answers.as_object().map(ui::js::entries).unwrap_or_default() {
                    ui::js::insert(&mut wrapped, id, json!({ "answers": values }));
                }
                json!({ "answers": wrapped })
            }
        };
        if pending.detached.is_none() {
            ports
                .client_respond(&pending.client, &pending.id, &result)
                .map_err(ApprovalFailure::Failed)?;
        }
        let pending = self.prompts.remove(index);
        self.clear_timer(pending.auto_answer.as_ref().map(|(_, t)| *t));
        self.clear_timer(pending.detach.as_ref().and_then(|(_, t)| *t));
        self.clear_timer(pending.expire_timer);
        self.emit_input_resolved(ports, request_id, &pending.agent_id);
        let persisted = (|| -> Result<(), String> {
            if let Some(block) = &block {
                let frozen = if block.vault_kind.is_some() && saved_item.is_none() {
                    None
                } else {
                    ui_response.clone()
                };
                let mut state = self.answered_ui_block_state(
                    &block.spec,
                    frozen.as_ref(),
                    responder,
                    pending.auto_answer.as_ref().map(|(s, _)| s),
                );
                let outcome_limit = ui::limits::OUTCOME;
                if let Some(item) = &saved_item {
                    let name = match str_of(&item.item, "name") {
                        "" => str_of(&block.spec, "title").to_string(),
                        name => name.to_string(),
                    };
                    state["outcome"] = json!(utf16_head(
                        &text_with("status.agent.vaultAdded", &[("name", &name)]),
                        outcome_limit
                    ));
                } else if block.location && ui_response.is_some() {
                    state["outcome"] = json!(utf16_head(
                        &source_text("status.agent.location.shared"),
                        outcome_limit
                    ));
                } else if let Some(SavedKey {
                    key,
                    created: Some(created),
                    ..
                }) = &saved
                {
                    let key_text = if *created {
                        "status.agent.vaultAdded"
                    } else {
                        "status.agent.vaultUpdated"
                    };
                    state["outcome"] = json!(utf16_head(
                        &text_with(key_text, &[("name", str_of(key, "name"))]),
                        outcome_limit
                    ));
                }
                let resolution = if frozen.is_some() {
                    prompt_resolution(&pending.questions, &answers)
                } else {
                    json!({ "status": "cancelled" })
                };
                self.resolve_persisted_prompt(
                    ports,
                    &pending,
                    &resolution,
                    Some(&state),
                    saved_item.as_ref().map(|s| &s.saved),
                    preview.as_deref(),
                )
            } else {
                let resolution = prompt_resolution(&pending.questions, &answers);
                self.resolve_persisted_prompt(ports, &pending, &resolution, None, None, None)?;
                self.show_welcome_answer(ports, &pending, &resolution, responder)
            }
        })();
        if let Err(error) = persisted {
            ports.emit_error("prompt_persistence_failed", &error, Some(&pending.agent_id));
        }
        if let Some(target) = &pending.detached {
            let late = match &block {
                Some(b) if b.vault_kind.is_some() => vault_late_answer_text(
                    str_of(&b.spec, "title"),
                    saved_item.as_ref().map(|s| str_of(&s.item, "name")),
                ),
                _ => late_answer_text(
                    &edited_preview_questions(
                        &pending.questions,
                        block.as_ref().map(|b| &b.spec),
                        preview.as_deref(),
                    ),
                    &answers,
                ),
            };
            if !late.is_empty() {
                ports.send_late_answer(
                    &pending.agent_id,
                    target,
                    &late,
                    responder.and_then(|r| r.sender.as_ref()),
                );
            }
        }
        ports.emit_runtime_snapshot();
        Ok(())
    }

    /// `answeredUiBlockState(spec, response, responder, autoAnswer)`.
    fn answered_ui_block_state(
        &self,
        spec: &Value,
        response: Option<&Value>,
        responder: Option<&PromptResponder>,
        auto_answer: Option<&Value>,
    ) -> Value {
        let mut state = match response {
            Some(response) => json!({ "status": "answered", "response": response }),
            None => json!({ "status": "closed" }),
        };
        let outcome = response
            .map(|r| ui::ui_block_outcome_text(spec, r))
            .unwrap_or_default();
        if !js_trim(&outcome).is_empty() {
            state["outcome"] = json!(outcome);
        }
        if let Some(auto) = auto_answer
            && responder.is_some_and(|r| r.automatic)
        {
            let mut done = auto.clone();
            done["done"] = json!(true);
            state["autoAnswer"] = done;
        }
        if let Some(sender) = responder.and_then(|r| r.sender.as_ref()) {
            state["respondedBy"] = sender.clone();
        }
        state["respondedAt"] = json!(self.now_iso());
        state
    }

    // ---- persistence ----

    /// `#persistQuestionPrompt(...)`: the question message of the chat; its id.
    #[allow(clippy::too_many_arguments)]
    fn persist_question_prompt(
        &mut self,
        ports: &mut dyn AttentionPorts,
        agent_id: &str,
        public_thread_id: &str,
        turn_id: &str,
        request_id: &Value,
        questions: &[Value],
        ui_block: Option<&Value>,
    ) -> Result<String, String> {
        let mut snapshot = ports.ensure_snapshot(agent_id, public_thread_id);
        let message_id = format!("question-prompt:{turn_id}:{}", id_text(request_id));
        let exists = snapshot["messages"]
            .as_array()
            .is_some_and(|list| list.iter().any(|m| str_of(m, "id") == message_id));
        if !exists {
            let mut message = json!({
                "id": message_id,
                "turnId": turn_id,
                "author": "assistant",
                "source": "assistant",
                "text": question_prompt_text(questions, None),
                "createdAt": self.now_iso(),
                "status": "completed",
                "itemType": "question_prompt",
                "questionPrompt": { "requestId": request_id, "questions": questions, "resolution": null },
            });
            if let Some(block) = ui_block {
                message["uiBlock"] = block.clone();
            }
            push_message(&mut snapshot, message);
            ports.emit_conversation(
                agent_id,
                public_thread_id,
                &snapshot,
                Some("prompt.requested"),
                Some(&json!({ "turnId": turn_id, "requestId": request_id })),
            )?;
        }
        Ok(message_id)
    }

    /// `#resolvePersistedPrompt(pending, resolution, uiBlockState?, vaultSaved?, preview?)`.
    fn resolve_persisted_prompt(
        &self,
        ports: &mut dyn AttentionPorts,
        pending: &PendingPrompt,
        resolution: &Value,
        ui_block_state: Option<&Value>,
        vault_saved: Option<&Value>,
        preview: Option<&str>,
    ) -> Result<(), String> {
        let mut snapshot = ports.ensure_snapshot(&pending.agent_id, &pending.public_thread_id);
        let Some(message) = snapshot["messages"].as_array_mut().and_then(|list| {
            list.iter_mut()
                .find(|m| str_of(m, "id") == pending.message_id)
        }) else {
            return Ok(());
        };
        let Some(prompt) = message.get("questionPrompt").filter(|p| p.is_object()) else {
            return Ok(());
        };
        if prompt.get("resolution") != Some(&Value::Null) {
            return Ok(());
        }
        message["questionPrompt"]["resolution"] = resolution.clone();
        let block = message.get("uiBlock").filter(|b| b.is_object()).cloned();
        let edited = match (preview.filter(|p| !p.is_empty()), &block) {
            (Some(preview), Some(block)) if str_of(&block["spec"], "type") == "confirm" => {
                let mut changed = block.clone();
                changed["spec"]["preview"] = json!(preview);
                ui::normalize_conversation_ui_block(&changed)
            }
            _ => None,
        };
        if let Some(edited) = &edited {
            let questions = ui::ui_block_fallback_questions(&edited["spec"]);
            if valid_prompt_questions(&questions) {
                message["uiBlock"]["spec"] = edited["spec"].clone();
                message["questionPrompt"]["questions"] = json!(questions);
            }
        }
        let questions: Vec<Value> = message["questionPrompt"]["questions"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        message["text"] = json!(question_prompt_text(&questions, Some(resolution)));
        if let (Some(_), Some(state)) = (
            message.get("uiBlock").filter(|b| b.is_object()),
            ui_block_state,
        ) {
            let mut candidate = message["uiBlock"].clone();
            candidate["state"] = state.clone();
            if let (Some(vault), Some(saved)) = (
                message["uiBlock"].get("vault").filter(|v| v.is_object()),
                vault_saved,
            ) {
                let mut vault = vault.clone();
                vault["saved"] = saved.clone();
                candidate["vault"] = vault;
            }
            let frozen = ui::normalize_conversation_ui_block(&candidate);
            message["uiBlock"]["state"] = match &frozen {
                Some(frozen) => frozen["state"].clone(),
                None => {
                    let status = str_of(state, "status");
                    json!({ "status": if status == "answered" { "closed" } else { status } })
                }
            };
            if let Some(vault) = frozen.as_ref().and_then(|f| f.get("vault")) {
                message["uiBlock"]["vault"] = vault.clone();
            }
        }
        ports.emit_conversation(
            &pending.agent_id,
            &pending.public_thread_id,
            &snapshot,
            Some("prompt.resolved"),
            Some(&json!({
                "turnId": pending.turn_id,
                "requestId": pending.id,
                "status": resolution.get("status").cloned().unwrap_or(Value::Null),
            })),
        )
    }

    /// `#showWelcomeAnswer(pending, resolution, responder)`.
    fn show_welcome_answer(
        &self,
        ports: &mut dyn AttentionPorts,
        pending: &PendingPrompt,
        resolution: &Value,
        responder: Option<&PromptResponder>,
    ) -> Result<(), String> {
        if pending.detached.is_some()
            || pending.subagent
            || pending.response_kind == "mcp-elicitation"
            || responder.is_some_and(|r| r.automatic)
        {
            return Ok(());
        }
        let text = welcome_answer_text(&pending.questions, resolution);
        if text.is_empty() {
            return Ok(());
        }
        let mut snapshot = ports.ensure_snapshot(&pending.agent_id, &pending.public_thread_id);
        let id = format!(
            "welcome-answer:{}:{}",
            pending.turn_id,
            id_text(&pending.id)
        );
        {
            let messages = snapshot["messages"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let in_turn: Vec<&Value> = messages
                .iter()
                .filter(|m| m.get("turnId") == Some(&json!(pending.turn_id)))
                .collect();
            let welcome_turn = in_turn
                .iter()
                .any(|m| m.get("itemType") == Some(&json!(AGENT_WELCOME_ITEM_TYPE)));
            let first_question = in_turn
                .iter()
                .find(|m| m.get("questionPrompt").is_some_and(is_truthy))
                .and_then(|m| m.get("id"))
                == Some(&json!(pending.message_id));
            if !welcome_turn || !first_question || in_turn.iter().any(|m| str_of(m, "id") == id) {
                return Ok(());
            }
        }
        let mut message = Map::new();
        message.insert("id".into(), json!(id));
        message.insert("turnId".into(), json!(pending.turn_id));
        message.insert("author".into(), json!("user"));
        message.insert("source".into(), json!("user"));
        if let Some(sender) = responder.and_then(|r| r.sender.as_ref()) {
            message.insert("senderMember".into(), sender.clone());
        }
        message.insert("text".into(), json!(text));
        message.insert("createdAt".into(), json!(self.now_iso()));
        message.insert("status".into(), json!("completed"));
        push_message(&mut snapshot, Value::Object(message));
        ports.emit_conversation(
            &pending.agent_id,
            &pending.public_thread_id,
            &snapshot,
            None,
            None,
        )
    }

    // ---- closing prompts ----

    fn emit_input_resolved(
        &self,
        ports: &mut dyn AttentionPorts,
        request_id: &Value,
        agent_id: &str,
    ) {
        ports.emit(&json!({ "type": "agent-input-resolved", "kind": "prompt", "requestId": request_id, "agentId": agent_id }));
    }

    /// `clearForTurn(threadId, turnId, completed)`.
    pub fn clear_for_turn(
        &mut self,
        ports: &mut dyn AttentionPorts,
        thread_id: &str,
        turn_id: &str,
        completed: bool,
    ) {
        let entries: Vec<(Value, u64)> =
            self.prompts.iter().map(|p| (p.id.clone(), p.oid)).collect();
        for (id, oid) in entries {
            let Some(index) = self.prompts.iter().position(|p| p.oid == oid) else {
                continue;
            };
            let pending = &self.prompts[index];
            if get_string(&pending.params, "threadId") != Some(thread_id)
                || get_string(&pending.params, "turnId") != Some(turn_id)
                || (completed && pending.outlives_turn())
            {
                continue;
            }
            self.expire_prompt(ports, &id, oid);
        }
        self.approvals.clear_for_turn(ports, thread_id, turn_id);
        let entries: Vec<(Value, u64)> = self
            .takeovers
            .iter()
            .map(|(k, t)| (k.clone(), t.oid))
            .collect();
        for (key, oid) in entries {
            let Some(pending) = self.takeover_by_oid(oid) else {
                continue;
            };
            if pending.params.get("threadId") != Some(&json!(thread_id))
                || pending.params.get("turnId") != Some(&json!(turn_id))
            {
                continue;
            }
            if completed && (pending.released.is_some() || (pending.subagent && !pending.detached))
            {
                continue;
            }
            self.resolve_browser_takeover(ports, &key, oid, "cancel", None);
        }
        self.held_results
            .retain(|(_, held)| !(held.thread_id == thread_id && held.turn_id == turn_id));
        self.run_finalizers(ports);
    }

    /// `releaseForUserMessage(agentId, publicThreadId, turnId)`.
    pub fn release_for_user_message(
        &mut self,
        ports: &mut dyn AttentionPorts,
        agent_id: &str,
        public_thread_id: &str,
        turn_id: &str,
    ) {
        let mut changed = false;
        let entries: Vec<(Value, u64)> =
            self.prompts.iter().map(|p| (p.id.clone(), p.oid)).collect();
        for (id, oid) in entries {
            let Some(pending) = self.prompts.iter().find(|p| p.oid == oid) else {
                continue;
            };
            if pending.agent_id != agent_id
                || pending.public_thread_id != public_thread_id
                || pending.turn_id != turn_id
            {
                continue;
            }
            if pending.saving
                || pending.detached.is_some()
                || pending.response_kind == "mcp-elicitation"
            {
                continue;
            }
            ports.mark_running_for_turn(Some(turn_id));
            self.close_for_user_message(ports, &id, oid);
            changed = true;
        }
        if changed {
            ports.emit_runtime_snapshot();
        }
        self.run_finalizers(ports);
    }

    /// `closeDetachedForUserMessage(agentId, publicThreadId)`.
    pub fn close_detached_for_user_message(
        &mut self,
        ports: &mut dyn AttentionPorts,
        agent_id: &str,
        public_thread_id: &str,
    ) {
        let mut changed = false;
        let entries: Vec<(Value, u64)> =
            self.prompts.iter().map(|p| (p.id.clone(), p.oid)).collect();
        for (id, oid) in entries {
            let Some(pending) = self.prompts.iter().find(|p| p.oid == oid) else {
                continue;
            };
            if pending.detached.is_none() || pending.saving {
                continue;
            }
            if pending.agent_id != agent_id || pending.public_thread_id != public_thread_id {
                continue;
            }
            if self.close_for_user_message(ports, &id, oid) {
                changed = true;
            }
        }
        if changed {
            ports.emit_runtime_snapshot();
        }
        let entries: Vec<(Value, u64)> = self
            .takeovers
            .iter()
            .map(|(k, t)| (k.clone(), t.oid))
            .collect();
        for (key, oid) in entries {
            let Some(pending) = self.takeover_by_oid(oid) else {
                continue;
            };
            if pending.released.is_none() || pending.submitting {
                continue;
            }
            if str_of(&pending.request, "agentId") != agent_id
                || str_of(&pending.request, "threadId") != public_thread_id
            {
                continue;
            }
            self.resolve_browser_takeover(ports, &key, oid, "cancel", None);
        }
        self.run_finalizers(ports);
    }

    fn close_for_user_message(
        &mut self,
        ports: &mut dyn AttentionPorts,
        request_id: &Value,
        oid: u64,
    ) -> bool {
        let Some(pending) = self.prompts.iter().find(|p| p.oid == oid) else {
            return false;
        };
        if pending.response_kind == "mcp-elicitation" {
            return false;
        }
        let state = pending.ui_block.as_ref().map(|block| {
            let mut state = self.answered_ui_block_state(&block.spec, None, None, None);
            state["outcome"] = json!(source_text("status.agent.uiBlockClosedByMessage"));
            state
        });
        let note = ports.client_user_input_note(&pending.client.clone());
        let pending = self.prompts.iter().find(|p| p.oid == oid).expect("prompt");
        let result = user_message_prompt_result(
            pending.response_kind,
            pending.ui_block.as_ref().map(|b| b.block_id.as_str()),
            note,
        );
        self.close_prompt(
            ports,
            request_id,
            oid,
            &result,
            &json!({ "status": "cancelled" }),
            state.as_ref(),
        );
        true
    }

    /// `#expireDetachedInChat(agentId, publicThreadId, turnId)`.
    fn expire_detached_in_chat(
        &mut self,
        ports: &mut dyn AttentionPorts,
        agent_id: &str,
        public_thread_id: &str,
        turn_id: &str,
    ) {
        let routine_question = ports.runs_turn(turn_id);
        let mut changed = false;
        let entries: Vec<(Value, u64)> =
            self.prompts.iter().map(|p| (p.id.clone(), p.oid)).collect();
        for (id, oid) in entries {
            let Some(pending) = self.prompts.iter().find(|p| p.oid == oid) else {
                continue;
            };
            if pending.detached.is_none() || pending.saving {
                continue;
            }
            if pending.agent_id != agent_id || pending.public_thread_id != public_thread_id {
                continue;
            }
            let pending_turn = pending.turn_id.clone();
            if routine_question && !ports.runs_turn(&pending_turn) {
                continue;
            }
            self.expire_prompt(ports, &id, oid);
            changed = true;
        }
        if changed {
            ports.emit_runtime_snapshot();
        }
    }

    /// `expireDetached(agentId, publicThreadId)`.
    pub fn expire_detached(
        &mut self,
        ports: &mut dyn AttentionPorts,
        agent_id: Option<&str>,
        public_thread_id: Option<&str>,
    ) {
        let mut changed = false;
        let entries: Vec<(Value, u64)> =
            self.prompts.iter().map(|p| (p.id.clone(), p.oid)).collect();
        for (id, oid) in entries {
            let Some(pending) = self.prompts.iter().find(|p| p.oid == oid) else {
                continue;
            };
            if !pending.outlives_turn() {
                continue;
            }
            if agent_id.is_some_and(|a| pending.agent_id != a)
                || public_thread_id.is_some_and(|t| pending.public_thread_id != t)
            {
                continue;
            }
            self.expire_prompt(ports, &id, oid);
            changed = true;
        }
        if changed {
            ports.emit_runtime_snapshot();
        }
        let entries: Vec<(Value, u64)> = self
            .takeovers
            .iter()
            .map(|(k, t)| (k.clone(), t.oid))
            .collect();
        for (key, oid) in entries {
            let Some(pending) = self.takeover_by_oid(oid) else {
                continue;
            };
            if !pending.subagent && pending.released.is_none() {
                continue;
            }
            if agent_id.is_some_and(|a| str_of(&pending.request, "agentId") != a)
                || public_thread_id.is_some_and(|t| str_of(&pending.request, "threadId") != t)
            {
                continue;
            }
            self.resolve_browser_takeover(ports, &key, oid, "cancel", None);
        }
        self.run_finalizers(ports);
    }

    /// `clearPrompts(client?)`.
    pub fn clear_prompts(&mut self, ports: &mut dyn AttentionPorts, client: Option<&str>) {
        let entries: Vec<(Value, u64)> =
            self.prompts.iter().map(|p| (p.id.clone(), p.oid)).collect();
        for (id, oid) in entries {
            let Some(pending) = self.prompts.iter().find(|p| p.oid == oid) else {
                continue;
            };
            if client.is_some_and(|c| pending.client != c || pending.detached.is_some()) {
                continue;
            }
            self.expire_prompt(ports, &id, oid);
        }
        self.run_finalizers(ports);
    }

    /// `cancelRequest(client, requestId, providerStoppedWaiting)`.
    pub fn cancel_request(
        &mut self,
        ports: &mut dyn AttentionPorts,
        client: &str,
        request_id: &Value,
        provider_stopped_waiting: bool,
    ) {
        let mut changed = false;
        if let Some(index) = self.prompt_index(request_id) {
            let pending = &self.prompts[index];
            if pending.client == client && pending.detached.is_none() {
                let oid = pending.oid;
                let turn = pending.turn_id.clone();
                if !provider_stopped_waiting || !self.detach_for_late_answer(ports, request_id, oid)
                {
                    ports.mark_running_for_turn(Some(&turn));
                    self.expire_prompt(ports, request_id, oid);
                }
                changed = true;
            }
        }
        if self.approvals.cancel_request(ports, client, request_id) {
            changed = true;
        }
        let entries: Vec<(Value, u64)> = self
            .takeovers
            .iter()
            .map(|(k, t)| (k.clone(), t.oid))
            .collect();
        for (key, oid) in entries {
            let Some(pending) = self.takeover_by_oid(oid) else {
                continue;
            };
            if pending.client == client
                && &pending.provider_request_id == request_id
                && !pending.detached
                && pending.released.is_none()
            {
                if provider_stopped_waiting {
                    self.release_browser_takeover(ports, &key, oid);
                } else {
                    self.resolve_browser_takeover(ports, &key, oid, "cancel", None);
                }
            }
        }
        if changed {
            ports.emit_runtime_snapshot();
        }
        self.run_finalizers(ports);
    }

    /// `#scheduleDetach(request, pending)`.
    fn schedule_detach(
        &mut self,
        ports: &mut dyn AttentionPorts,
        request: &Value,
        pending: &mut PendingPrompt,
    ) {
        let Some(target) = ports.late_answer_target(&pending.agent_id, &pending.public_thread_id)
        else {
            return;
        };
        let mut delay = self.options.user_answer_limit_ms;
        for key in ["detachAfterMs", "answerBeforeMs"] {
            if let Some(ms) = request.get(key).and_then(Value::as_f64) {
                delay = delay.min(ms);
            }
        }
        let timer = self.set_timer(
            delay,
            TimerKind::PromptDetach(request["id"].clone(), pending.oid),
        );
        pending.detach = Some((target, Some(timer)));
    }

    /// `#limitQuestion(request, pending)`.
    fn limit_question(
        &mut self,
        ports: &mut dyn AttentionPorts,
        request: &Value,
        pending: &mut PendingPrompt,
    ) {
        if !pending.has_secret() {
            self.schedule_detach(ports, request, pending);
        }
        if pending.detach.is_some() {
            return;
        }
        let limit_ms = self.options.user_answer_limit_ms;
        pending.expire_timer = Some(self.set_timer(
            limit_ms,
            TimerKind::PromptExpire(request["id"].clone(), pending.oid),
        ));
    }

    /// `#expireUnanswered(requestId, pending)`.
    fn expire_unanswered(&mut self, ports: &mut dyn AttentionPorts, request_id: &Value, oid: u64) {
        if self.prompt_oid(request_id) != Some(oid) {
            return;
        }
        let Some(pending) = self.prompts.iter().find(|p| p.oid == oid) else {
            return;
        };
        if pending.saving {
            return;
        }
        let turn = pending.turn_id.clone();
        ports.mark_running_for_turn(Some(&turn));
        self.expire_prompt(ports, request_id, oid);
        ports.emit_runtime_snapshot();
    }

    /// `detachPromptsOf(provider)`.
    pub fn detach_prompts_of(&mut self, ports: &mut dyn AttentionPorts, provider: &str) {
        let entries: Vec<(Value, u64, String)> = self
            .prompts
            .iter()
            .map(|p| (p.id.clone(), p.oid, p.client.clone()))
            .collect();
        for (id, oid, client) in entries {
            let Some(pending) = self.prompts.iter().find(|p| p.oid == oid) else {
                continue;
            };
            let eligible = pending.detach.is_some() && !pending.saving;
            if ports.client_provider(&client) == provider && eligible {
                self.detach_prompt(ports, &id, oid, None);
            }
        }
        self.run_finalizers(ports);
    }

    /// `#detachForLateAnswer(requestId, pending)`.
    fn detach_for_late_answer(
        &mut self,
        ports: &mut dyn AttentionPorts,
        request_id: &Value,
        oid: u64,
    ) -> bool {
        let Some(pending) = self.prompts.iter().find(|p| p.oid == oid) else {
            return false;
        };
        if pending.saving || pending.has_secret() {
            return false;
        }
        let (agent, thread) = (pending.agent_id.clone(), pending.public_thread_id.clone());
        match ports.late_answer_target(&agent, &thread) {
            Some(target) => self.detach_prompt(ports, request_id, oid, Some(target)),
            None => false,
        }
    }

    /// `#detachPrompt(requestId, pending, target = pending.detach?.target)`.
    fn detach_prompt(
        &mut self,
        ports: &mut dyn AttentionPorts,
        request_id: &Value,
        oid: u64,
        target: Option<Value>,
    ) -> bool {
        let Some(index) = self
            .prompt_index(request_id)
            .filter(|i| self.prompts[*i].oid == oid)
        else {
            return false;
        };
        let target = target.or_else(|| self.prompts[index].detach.as_ref().map(|(t, _)| t.clone()));
        let Some(target) = target else {
            return false;
        };
        let timer = self.prompts[index].detach.take().and_then(|(_, t)| t);
        self.clear_timer(timer);
        let pending = &mut self.prompts[index];
        pending.detached = Some(target);
        let (turn, client, id, kind) = (
            pending.turn_id.clone(),
            pending.client.clone(),
            pending.id.clone(),
            pending.response_kind,
        );
        ports.mark_running_for_turn(Some(&turn));
        if ports.client_running(&client) {
            // The TS logs a failed answer and goes on.
            let _ = ports.client_respond(&client, &id, &detached_prompt_result(kind));
        }
        ports.emit_runtime_snapshot();
        true
    }

    /// `#expirePrompt(requestId, pending)`.
    fn expire_prompt(&mut self, ports: &mut dyn AttentionPorts, request_id: &Value, oid: u64) {
        let Some(pending) = self.prompts.iter().find(|p| p.oid == oid) else {
            return;
        };
        let result = match &pending.ui_block {
            Some(block) => {
                ui_block_prompt_result(&json!({ "status": "expired", "blockId": block.block_id }))
            }
            None => expired_prompt_result(pending.response_kind),
        };
        self.close_prompt(
            ports,
            request_id,
            oid,
            &result,
            &json!({ "status": "expired" }),
            Some(&json!({ "status": "expired" })),
        );
    }

    /// `#closePrompt(requestId, pending, result, resolution, uiBlockState)`.
    fn close_prompt(
        &mut self,
        ports: &mut dyn AttentionPorts,
        request_id: &Value,
        oid: u64,
        result: &Value,
        resolution: &Value,
        ui_block_state: Option<&Value>,
    ) {
        // The callers pass the key the prompt is stored under, so `#prompts.delete(requestId)` removes `pending`.
        let Some(index) = self.prompts.iter().position(|p| p.oid == oid) else {
            return;
        };
        let pending = self.prompts.remove(index);
        self.clear_timer(pending.auto_answer.as_ref().map(|(_, t)| *t));
        self.clear_timer(pending.detach.as_ref().and_then(|(_, t)| *t));
        self.clear_timer(pending.expire_timer);
        self.emit_input_resolved(ports, request_id, &pending.agent_id);
        if ports.client_running(&pending.client) && pending.detached.is_none() {
            // The TS logs a failed answer and goes on.
            let _ = ports.client_respond(&pending.client, &pending.id, result);
        }
        if let Err(error) =
            self.resolve_persisted_prompt(ports, &pending, resolution, ui_block_state, None, None)
        {
            ports.emit_error("prompt_persistence_failed", &error, Some(&pending.agent_id));
        }
    }
}

fn is_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

fn push_message(snapshot: &mut Value, message: Value) {
    if !snapshot["messages"].is_array() {
        snapshot["messages"] = json!([]);
    }
    if let Some(list) = snapshot["messages"].as_array_mut() {
        list.push(message);
    }
}
